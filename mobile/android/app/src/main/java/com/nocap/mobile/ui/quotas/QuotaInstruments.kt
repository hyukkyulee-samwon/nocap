@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.quotas

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.roundToInt

internal fun RemoteAccountCard.subscriptionEnded() = !autoRenew && (renewalDaysLeft ?: 0L) < 0L

// Keep the original snapshot and banked inventory intact, including for surviving credits.
internal fun RemoteAccountCard.forQuotaDisplay() = if (!subscriptionEnded()) this else copy(
    windows = windows.map { it.copy(remainingPercent = 0.0, usedPercent = null, resetsAt = null) },
    startableWindowIds = emptyList(),
)

internal fun RemoteQuotaWindow.remaining(now: Instant = Instant.now()) =
    (remainingPercent ?: usedPercent?.let { 100.0 - it })?.takeIf {
        it in 0.0..100.0 && (it >= 99 || QuotasFormatting.instant(resetsAt)?.isAfter(now) != false)
    }

internal fun Double?.isExhausted() = this == 0.0

internal fun RemoteQuotaWindow.pin(now: Instant): Int? {
    val end = QuotasFormatting.instant(resetsAt) ?: return null
    val seconds = windowSeconds?.toDouble() ?: when {
        isAggregateWeeklyWindow(this) -> 604800.0
        isPrimary5hWindow(this) -> 18000.0
        else -> return null
    }
    return QuotasFormatting.pacePin(Duration.between(now, end).seconds.toDouble(), seconds)
}

internal fun RemoteQuotaWindow.isIdle5h(now: Instant): Boolean {
    val rem = remaining(now) ?: return false
    return rem >= 99.0 && QuotasFormatting.instant(resetsAt)?.isAfter(now) != true
}

internal fun primaryWindows(
    account: RemoteAccountCard?,
    recommendation: RemoteBurnRecommendation?,
    now: Instant = Instant.now(),
): Pair<RemoteQuotaWindow?, RemoteQuotaWindow?> {
    if (account == null) return null to null
    val rec5h = recommendation?.sessionRemaining
    val recWk = recommendation?.weeklyRemaining
    fun distance(w: RemoteQuotaWindow?, value: Double?): Double {
        if (value == null) return 0.0
        val left = w?.remaining(now) ?: return Double.POSITIVE_INFINITY
        return abs(left - value).takeIf { it <= 1.5 } ?: Double.POSITIVE_INFINITY
    }
    fun pick(windows: List<RemoteQuotaWindow>, value: Double?): RemoteQuotaWindow? {
        if (windows.size <= 1) return windows.firstOrNull()
        if (value != null) {
            windows.minByOrNull { distance(it, value) }?.takeIf { distance(it, value).isFinite() }?.let { return it }
        }
        return windows.maxByOrNull { it.remaining(now) ?: -1.0 }
    }
    fun primary() = pick(account.windows.filter(::isPrimary5hWindow), rec5h) to
        pick(account.windows.filter(::isAggregateWeeklyWindow), recWk)
    if (account.provider != Provider.Antigravity) return primary()

    val families = account.windows.groupBy { w ->
        val key = "${w.id} ${w.label}".lowercase(Locale.ROOT)
        when {
            "extra usage" in key -> null
            "gemini" in key -> "gemini"
            listOf("claude", "3p", "opus", "sonnet", "haiku", "fable").any { it in key } -> "claude"
            else -> null
        }
    }
    fun List<RemoteQuotaWindow>.tightest() = minByOrNull { it.remaining(now) ?: 101.0 }
    val pools = listOf("gemini", "claude").mapNotNull { family ->
        val windows = families[family] ?: return@mapNotNull null
        val session = if (account.isWeeklyOnly()) null else windows.filter(::has5hShape).tightest()
            ?: windows.filter { it.windowSeconds == null && !hasWeeklyShape(it) }.tightest()
        val weekly = windows.filter { !has5hShape(it) && hasWeeklyShape(it) }.tightest()
        if (session == null && weekly == null) null else session to weekly
    }
    // The Mac's recommendation identifies the selected pool when available.
    return pools.minWithOrNull(compareBy(
        { (s, wk) -> s?.remaining(now).isExhausted() || wk?.remaining(now).isExhausted() },
        { (s, wk) -> distance(s, rec5h) + distance(wk, recWk) },
        { (s, wk) ->
            val windows = listOfNotNull(s, wk)
            val known = windows.mapNotNull { it.remaining(now) }
            when {
                known.any { it.roundToInt() <= 1 } -> 2
                known.size < windows.size -> 1
                else -> 0
            }
        },
    )) ?: primary()
}

/** Shared nearest upcoming reset selector so Overview and Accounts countdowns always agree. */
internal fun nearestResetIso(
    weekly: RemoteQuotaWindow?,
    session: RemoteQuotaWindow?,
    weeklyOnly: Boolean,
    sessionIdle: Boolean,
    sessionLeft: Double?,
): String? {
    val sessionInstant = if (!weeklyOnly && !sessionIdle) QuotasFormatting.instant(session?.resetsAt) else null
    val weeklyInstant = QuotasFormatting.instant(weekly?.resetsAt)
    return when {
        !weeklyOnly && sessionLeft.isExhausted() && session?.resetsAt != null -> session.resetsAt
        sessionInstant != null && weeklyInstant != null ->
            if (sessionInstant.isBefore(weeklyInstant)) session?.resetsAt else weekly?.resetsAt
        sessionInstant != null -> session?.resetsAt
        else -> weekly?.resetsAt
    }
}

/** Earliest banked reset calendar day badge using the same local-calendar math everywhere. */
internal fun earliestBankedDayBadge(
    account: RemoteAccountCard?,
    now: Instant,
    zone: ZoneId = ZoneId.systemDefault(),
): String? {
    val earliest = account?.bankedResets.orEmpty()
        .mapNotNull { QuotasFormatting.instant(it.effectiveExpiresAt ?: it.expiresAt, zone) }
        .minOrNull() ?: return null
    return QuotasFormatting.dayBadge(QuotasFormatting.calendarDays(now, earliest, zone))
}

internal fun RemoteQuotas?.reserveFor(provider: Provider): RemoteProtectedCapacity? =
    this?.protectedCapacity?.firstOrNull { it.provider.equals(provider.name, ignoreCase = true) }

internal fun protectedPercent(reserve: RemoteProtectedCapacity?, recommendation: RemoteBurnRecommendation?): Double =
    (reserve?.protectedPct ?: recommendation?.protectedPct ?: 0.0).takeIf { it.isFinite() }?.coerceIn(0.0, 100.0) ?: 0.0

/** Contrast-safe meter fill color: deepens Claude terracotta on light Stone wells so contrast exceeds 4.5:1. */
internal fun providerMeterColor(provider: Provider, dark: Boolean): Color {
    val accent = providerAccent(provider, dark)
    return if (!dark && provider == Provider.Claude) accent.accentInk else accent.accent
}

private fun Double?.fraction(): Float =
    this?.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)?.div(100)?.toFloat() ?: 0f

private fun DrawScope.hatchBox(left: Float, top: Float, right: Float, bottom: Float, color: Color, reverse: Boolean) {
    if (right <= left || bottom <= top) return
    val width = right - left
    val height = bottom - top
    clipRect(left, top, right, bottom) {
        val step = 5.dp.toPx()
        var offset = -height
        while (offset < width + height) {
            val start = if (reverse) Offset(left + offset, top) else Offset(left + offset, bottom)
            val end = if (reverse) Offset(left + offset + height, bottom) else Offset(left + offset + height, top)
            drawLine(color, start, end, strokeWidth = 1.35.dp.toPx())
            offset += step
        }
    }
}

/** Pure vertical-console layout & naming helpers (unit-tested in QuotasFormattingTest). */
internal object VerticalQuotaFormatting {
    /**
     * Stable per-provider slot letters (A, B, C...) assigned in deterministic account-ID order
     * so live burn-score re-ranking never swaps column positions or privacy letters.
     */
    fun slotLetters(items: List<Pair<String, Provider>>): Map<String, String> {
        val sorted = items.sortedWith(compareBy<Pair<String, Provider>> { it.second.ordinal }.thenBy { it.first })
        val counts = HashMap<Provider, Int>()
        val out = LinkedHashMap<String, String>(sorted.size)
        for ((id, provider) in sorted) {
            val idx = counts[provider] ?: 0
            counts[provider] = idx + 1
            val letter = if (idx < 26) ('A' + idx).toString() else "A${idx + 1}"
            out[id] = letter
        }
        return out
    }

    /**
     * Adaptive column count:
     * - 1-4 accounts -> single baseline row
     * - 5 accounts -> single row at default scale; drops to 3+2 at fontScale >= 1.15 to prevent label clipping
     * - 6 accounts -> 3+3; 7-8 -> 4+3/4; fontScale >= 1.3 -> max 3 columns
     */
    fun consoleColumnsPerRow(count: Int, fontScale: Float = 1f): Int {
        if (count <= 1) return 1
        if (fontScale >= 1.3f) return minOf(count, 3)
        if (fontScale >= 1.15f && count == 5) return 3
        return when {
            count <= 5 -> count
            count == 6 -> 3
            else -> 4
        }
    }

    /** Assigns collision-free short labels across all sibling accounts in the same provider. */
    fun assignProviderShortLabels(
        entries: List<Triple<String, String, String>>, // (accountId, rawLabel, tierLabel)
        slotLetters: Map<String, String>,
        privacy: Boolean,
    ): Map<String, String> {
        if (entries.isEmpty()) return emptyMap()
        val siblings = entries.map { it.second }
        val initial = LinkedHashMap<String, String>(entries.size)
        for ((id, raw, tier) in entries) {
            initial[id] = channelShortLabel(
                rawLabel = raw,
                tierLabel = tier,
                slotLetter = slotLetters[id] ?: "A",
                sameProviderCount = entries.size,
                privacy = privacy,
                siblingRawLabels = siblings,
            )
        }
        if (privacy || entries.size <= 1) return initial
        // Post-pass collision guard: if any shortened labels still match (e.g. "abcdefgh" or "Work"),
        // disambiguate with the stable slot suffix so no two columns ever look identical.
        val counts = initial.values.groupingBy { it.lowercase(Locale.ROOT) }.eachCount()
        val out = LinkedHashMap<String, String>(entries.size)
        for ((id, label) in initial) {
            val slot = slotLetters[id] ?: "A"
            out[id] = if ((counts[label.lowercase(Locale.ROOT)] ?: 0) > 1) {
                "${label.take(5).trimEnd()} $slot"
            } else {
                label
            }
        }
        return out
    }

    /** Short label for one channel column (never leaks PII in privacy mode). */
    fun channelShortLabel(
        rawLabel: String,
        tierLabel: String,
        slotLetter: String,
        sameProviderCount: Int,
        privacy: Boolean,
        siblingRawLabels: List<String> = emptyList(),
    ): String {
        val tier = compactTier(tierLabel)
        if (privacy) return slotLetter
        if (sameProviderCount <= 1 && tier.isNotBlank()) return tier
        val trimmed = rawLabel.trim()
        if (trimmed.isEmpty()) return tier.ifBlank { slotLetter }
        val at = trimmed.indexOf('@')
        if (at > 0 && at < trimmed.lastIndex && ' ' !in trimmed) {
            val local = trimmed.substring(0, at)
            val sld = trimmed.substring(at + 1).substringBefore('.')
            val head = local.split('.', '_', '-', '+').firstOrNull { it.isNotBlank() } ?: local
            val sameHeadSiblings = siblingRawLabels.count { sibling ->
                val st = sibling.trim()
                val sat = st.indexOf('@')
                val sLocal = if (sat > 0) st.substring(0, sat) else st
                val sHead = sLocal.split('.', '_', '-', '+').firstOrNull { it.isNotBlank() } ?: sLocal
                sHead.equals(head, ignoreCase = true)
            }
            if (sameHeadSiblings > 1) {
                val sameDomainSiblings = siblingRawLabels.count { sibling ->
                    val st = sibling.trim()
                    val sat = st.indexOf('@')
                    sat > 0 && st.substring(sat + 1).substringBefore('.').equals(sld, ignoreCase = true)
                }
                return if (sameDomainSiblings <= 1 && sld.isNotBlank()) sld.take(8) else "${head.take(5)} $slotLetter"
            }
            return head.take(8)
        }
        val words = trimmed.split(whitespace).filter { it.isNotBlank() }
        val base = words.firstOrNull { it.length >= 2 } ?: trimmed
        return base.take(8)
    }

    private val whitespace = Regex("\\s+")
    private val tierPrice = Regex("\\s*\\$\\d+.*$")
    private val windowNoise = Regex("(?i)\\b(weekly|quota|limit|window|models?)\\b")

    fun compactTier(tierLabel: String): String {
        val clean = tierLabel.trim()
        if (clean.isEmpty()) return ""
        return clean
            .replace("OpenAI ", "", ignoreCase = true)
            .replace("Claude ", "", ignoreCase = true)
            .replace("Antigravity ", "", ignoreCase = true)
            .replace("Google ", "", ignoreCase = true)
            .replace("AI ", "", ignoreCase = true)
            .replace(tierPrice, "")
            .trim()
            .take(8)
    }

    fun compactCountdown(iso: String?, now: Instant): String {
        val end = QuotasFormatting.instant(iso) ?: return ""
        val minutes = Duration.between(now, end).toMinutes()
        if (end <= now || minutes < 1) return tr("곧", "now")
        val hours = minutes / 60
        return when {
            hours >= 24 -> "${hours / 24}d${hours % 24}h"
            hours >= 1 -> "${hours}h${String.format(Locale.US, "%02d", minutes % 60)}"
            else -> "${minutes}m"
        }
    }

    /** Short column tag for any quota window (7D, 5H, Spark 7D, Opus, Sonnet, Gem Pro, Claude, Review...). */
    fun compactWindowLabel(
        window: RemoteQuotaWindow,
        isWeeklyPrimary: Boolean = false,
        isSessionPrimary: Boolean = false,
    ): String {
        if (isWeeklyPrimary) return "7D"
        if (isSessionPrimary) return "5H"
        val raw = window.label.trim()
        val low = raw.lowercase(Locale.ROOT)
        val has5h = "5h" in low || "5 hour" in low || "session" in low
        val has7d = "7d" in low || "7 day" in low || "weekly" in low
        val cadence = if (has5h) " 5H" else if (has7d) " 7D" else ""
        return when {
            "spark" in low -> when {
                has5h -> "Spark 5H"
                has7d -> "Spark 7D"
                else -> "Spark"
            }
            "review" in low -> "Review"
            "opus" in low -> "Opus"
            "sonnet" in low -> "Sonnet"
            "haiku" in low -> "Haiku"
            "fable" in low -> "Fable"
            "flash" in low -> "Flash"
            "gemini" in low && ("pro" in low || "high" in low) -> "Gem Pro"
            "gemini" in low -> "Gemini$cadence"
            "claude" in low || "gpt-oss" in low || "3p" in low -> "Claude$cadence"
            has7d -> "7D"
            has5h -> "5H"
            else -> raw
                .replace(windowNoise, "")
                .replace(whitespace, " ")
                .trim()
                .ifBlank { window.id }
                .take(9)
        }
    }

    /** Continuous monotonic ceiling for vertical ROI bars so the 100% break-even line always has clean headroom. */
    fun roiAxisCeiling(maxPct: Double): Double {
        if (!maxPct.isFinite() || maxPct <= 100.0) return 125.0
        return (ceil(maxPct * 1.1 / 50.0) * 50.0).coerceAtLeast(150.0)
    }
}

/**
 * Bottom-up segmented vertical LED bar (0% bottom -> 100% top).
 * Renders distinct hardware states:
 * - Normal (> 0%): bottom-up discrete LED segments in provider color
 * - Stale (`stale == true`): dimmed fill + dashed outline frame so cached sync-failed readings never look fresh
 * - Exhausted (0%): empty well with crisp danger-red base bar
 * - Idle 5h (100% ready): hollow outlined column
 * - Missing/unavailable (null): dashed empty well (never masquerades as 0%)
 */
@Composable
internal fun VerticalLedMeter(
    remaining: Double?,
    color: Color,
    modifier: Modifier = Modifier,
    barWidth: Dp = 18.dp,
    barHeight: Dp = 112.dp,
    pin: Int? = null,
    protectedPct: Double = 0.0,
    idle: Boolean = false,
    stale: Boolean = false,
    exhaustedColor: Color = Color(0xFFDC2626),
    segments: Int = 14,
    showPinGutter: Boolean = false,
) {
    val tokens = LocalInstrumentTokens.current
    val fill = remaining.fraction()
    val reserve = protectedPct.fraction()
    val target = pin?.coerceIn(0, 100)?.div(100f)
    val gutter = if (showPinGutter) 7.dp else 0.dp
    val exhausted = remaining.isExhausted() && !idle
    val deficitHatchColor = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
    val activeFill = if (stale) color.copy(alpha = 0.42f) else color

    Canvas(modifier.width(barWidth + gutter).height(barHeight)) {
        if (size.width <= 0f || size.height <= 0f) return@Canvas
        val left = gutter.toPx()
        val w = (size.width - left).coerceAtLeast(2f)
        val h = size.height
        val stroke = 1.dp.toPx()

        // Unavailable / sync failed without cached value: dashed outline well
        if (remaining == null) {
            drawRect(
                color = tokens.well.copy(alpha = 0.55f),
                topLeft = Offset(left, 0f),
                size = Size(w, h),
            )
            drawRect(
                color = tokens.mutedInk.copy(alpha = 0.72f),
                topLeft = Offset(left + stroke / 2f, stroke / 2f),
                size = Size(w - stroke, h - stroke),
                style = Stroke(
                    width = stroke,
                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 3.dp.toPx())),
                ),
            )
            return@Canvas
        }

        // Idle 5h ready state: hollow crisp outline so user knows 100% is waiting to start
        if (idle) {
            drawRect(tokens.well.copy(alpha = 0.4f), Offset(left, 0f), Size(w, h))
            val border = 1.5.dp.toPx()
            drawRect(
                color = activeFill.copy(alpha = 0.9f),
                topLeft = Offset(left + border / 2f, border / 2f),
                size = Size(w - border, h - border),
                style = Stroke(
                    width = border,
                    pathEffect = if (stale) PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 3.dp.toPx())) else null,
                ),
            )
            return@Canvas
        }

        val count = segments.coerceIn(6, 20)
        val gap = minOf(1.8.dp.toPx(), h / count / 4f)
        val segH = (h - (count - 1) * gap) / count
        val fillTop = h * (1f - fill)
        val floorTop = h * (1f - reserve)
        val pinY = target?.let { h * (1f - it) }
        val outline = Stroke(stroke)
        val unlitOutline = tokens.mutedInk.copy(alpha = 0.28f)

        repeat(count) { idx ->
            val segBottom = h - idx * (segH + gap)
            val segTop = (segBottom - segH).coerceAtLeast(0f)
            val actualH = segBottom - segTop
            drawRect(tokens.well, Offset(left, segTop), Size(w, actualH))

            if (fillTop < segBottom) {
                val litTop = maxOf(segTop, fillTop)
                drawRect(activeFill, Offset(left, litTop), Size(w, segBottom - litTop))
            }

            if (pinY != null && fillTop > pinY) {
                val dTop = maxOf(segTop, pinY)
                val dBottom = minOf(segBottom, fillTop)
                if (dBottom > dTop) {
                    hatchBox(left, dTop, left + w, dBottom, deficitHatchColor, reverse = false)
                }
            }

            if (reserve > 0f && floorTop < segBottom) {
                val rTop = maxOf(segTop, floorTop)
                val litOverlapTop = maxOf(rTop, fillTop)
                if (segBottom > litOverlapTop) {
                    hatchBox(left, litOverlapTop, left + w, segBottom, tokens.surface.copy(alpha = 0.88f), reverse = true)
                }
                val emptyOverlapBottom = minOf(segBottom, fillTop)
                if (emptyOverlapBottom > rTop) {
                    hatchBox(left, rTop, left + w, emptyOverlapBottom, tokens.mutedInk, reverse = true)
                }
            }

            drawRect(
                color = if (fillTop < segBottom) activeFill else unlitOutline,
                topLeft = Offset(left + stroke / 2f, segTop + stroke / 2f),
                size = Size((w - stroke).coerceAtLeast(1f), (actualH - stroke).coerceAtLeast(1f)),
                style = outline,
            )
        }

        if (stale) {
            drawRect(
                color = deficitHatchColor,
                topLeft = Offset(left + stroke / 2f, stroke / 2f),
                size = Size((w - stroke).coerceAtLeast(1f), (h - stroke).coerceAtLeast(1f)),
                style = Stroke(
                    width = 1.2.dp.toPx(),
                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 3.dp.toPx())),
                ),
            )
        }

        if (reserve > 0f) {
            val fy = floorTop.coerceIn(1.dp.toPx(), h - 1.dp.toPx())
            drawLine(tokens.surface, Offset(left - 1.dp.toPx(), fy), Offset(left + w + 1.dp.toPx(), fy), 2.4.dp.toPx())
            drawLine(tokens.ink, Offset(left - 1.dp.toPx(), fy), Offset(left + w + 1.dp.toPx(), fy), 1.3.dp.toPx())
        }

        if (exhausted) {
            val baseH = 3.dp.toPx()
            drawRect(exhaustedColor, Offset(left, h - baseH), Size(w, baseH))
        }

        // Dual-contrast pace tick (surface halo + ink core) so it stays visible even on monochrome Codex fills!
        if (pinY != null) {
            val y = pinY.coerceIn(3.dp.toPx(), h - 3.dp.toPx())
            drawLine(tokens.surface, Offset(left, y), Offset(left + w, y), 2.8.dp.toPx())
            drawLine(tokens.ink, Offset(left, y), Offset(left + w, y), 1.3.dp.toPx())
            if (showPinGutter) {
                val r = 3.2.dp.toPx()
                val tipX = left - 0.5.dp.toPx()
                val tri = Path().apply {
                    moveTo(tipX, y)
                    lineTo(tipX - r * 1.4f, y - r)
                    lineTo(tipX - r * 1.4f, y + r)
                    close()
                }
                drawPath(tri, tokens.ink)
            }
        }
    }
}

/**
 * Asymmetric stereo vertical meter pair (7D primary wide column + 5H secondary slim column)
 * sharing one aligned baseline. Weekly-only accounts center a single 7D column.
 */
@Composable
internal fun VerticalMeterPair(
    weeklyRemaining: Double?,
    sessionRemaining: Double?,
    color: Color,
    modifier: Modifier = Modifier,
    height: Dp = 108.dp,
    primaryWidth: Dp = 18.dp,
    secondaryWidth: Dp = 8.dp,
    weeklyPin: Int? = null,
    sessionPin: Int? = null,
    protectedPct: Double = 0.0,
    weeklyOnly: Boolean = false,
    sessionIdle: Boolean = false,
    stale: Boolean = false,
    compact: Boolean = false,
    showPinGutter: Boolean = true,
) {
    val segs = if (compact) 8 else if (height < 88.dp) 10 else 14
    Row(
        modifier = modifier,
        horizontalArrangement = Arrangement.spacedBy(if (compact) 3.dp else 5.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.Bottom,
    ) {
        VerticalLedMeter(
            remaining = weeklyRemaining,
            color = color,
            barWidth = if (weeklyOnly && !compact) primaryWidth + 4.dp else primaryWidth,
            barHeight = height,
            pin = weeklyPin,
            protectedPct = protectedPct,
            stale = stale,
            segments = segs,
            showPinGutter = showPinGutter && !compact,
        )
        if (!weeklyOnly) {
            VerticalLedMeter(
                remaining = sessionRemaining,
                color = color.copy(alpha = 0.90f),
                barWidth = secondaryWidth,
                barHeight = height,
                pin = if (compact) null else sessionPin,
                idle = sessionIdle,
                stale = stale,
                segments = segs,
                showPinGutter = false,
            )
        }
    }
}

/**
 * Bottom-up segmented vertical ROI meter scaled from 0% to [ceilingPct] (at least 100%).
 * Draws a crisp horizontal 100% break-even threshold across the bar and highlights overflow above 100%.
 * Null [utilizationPct] renders a dashed empty well ("measuring").
 */
@Composable
internal fun VerticalRoiMeter(
    utilizationPct: Double?,
    color: Color,
    ceilingPct: Double = 125.0,
    modifier: Modifier = Modifier,
    barWidth: Dp = 20.dp,
    barHeight: Dp = 96.dp,
    segments: Int = 12,
    showBreakEvenLine: Boolean = true,
) {
    val tokens = LocalInstrumentTokens.current
    val ceil = ceilingPct.takeIf { it.isFinite() && it >= 100.0 } ?: 125.0
    val overflowAccent = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
    val breakEvenColor = if (tokens.dark) StatusColors.ink(AgentInboxStatus.NeedsYou, true) else tokens.ink
    val emptyOutline = tokens.mutedInk.copy(alpha = 0.28f)
    val fillFrac = utilizationPct?.takeIf { it.isFinite() }?.let { (it / ceil).coerceIn(0.0, 1.0).toFloat() }
    val breakEvenFrac = (100.0 / ceil).coerceIn(0.05, 0.95).toFloat()
    val description = utilizationPct?.let { tr("본전 달성률 ${pct(it)}", "Value ROI ${pct(it)}") } ?: tr("측정 중", "Measuring")

    Canvas(modifier.width(barWidth).height(barHeight).semantics { contentDescription = description }) {
        if (size.width <= 0f || size.height <= 0f) return@Canvas
        val w = size.width
        val h = size.height
        val stroke = 1.dp.toPx()

        if (fillFrac == null) {
            drawRect(tokens.well.copy(alpha = 0.55f), Offset.Zero, Size(w, h))
            drawRect(
                color = tokens.mutedInk.copy(alpha = 0.72f),
                topLeft = Offset(stroke / 2f, stroke / 2f),
                size = Size(w - stroke, h - stroke),
                style = Stroke(
                    width = stroke,
                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 3.dp.toPx())),
                ),
            )
            if (showBreakEvenLine) {
                val by = h * (1f - breakEvenFrac)
                drawLine(
                    breakEvenColor.copy(alpha = 0.65f),
                    Offset(0f, by),
                    Offset(w, by),
                    1.2.dp.toPx(),
                    pathEffect = PathEffect.dashPathEffect(floatArrayOf(3.dp.toPx(), 2.dp.toPx())),
                )
            }
            return@Canvas
        }

        val count = segments.coerceIn(6, 18)
        val gap = minOf(1.8.dp.toPx(), h / count / 4f)
        val segH = (h - (count - 1) * gap) / count
        val fillTop = h * (1f - fillFrac)
        val breakEvenY = h * (1f - breakEvenFrac)
        val outline = Stroke(stroke)

        repeat(count) { idx ->
            val segBottom = h - idx * (segH + gap)
            val segTop = (segBottom - segH).coerceAtLeast(0f)
            val actualH = segBottom - segTop
            val segCenter = (segTop + segBottom) * 0.5f
            drawRect(tokens.well, Offset(0f, segTop), Size(w, actualH))

            if (fillTop < segBottom) {
                val litTop = maxOf(segTop, fillTop)
                val aboveBreakEven = segCenter < breakEvenY && (utilizationPct ?: 0.0) > 100.0
                val segColor = if (aboveBreakEven) overflowAccent else color
                drawRect(segColor, Offset(0f, litTop), Size(w, segBottom - litTop))
                drawRect(
                    segColor,
                    Offset(stroke / 2f, segTop + stroke / 2f),
                    Size((w - stroke).coerceAtLeast(1f), (actualH - stroke).coerceAtLeast(1f)),
                    style = outline,
                )
            } else {
                drawRect(
                    emptyOutline,
                    Offset(stroke / 2f, segTop + stroke / 2f),
                    Size((w - stroke).coerceAtLeast(1f), (actualH - stroke).coerceAtLeast(1f)),
                    style = outline,
                )
            }
        }

        if (showBreakEvenLine) {
            val by = breakEvenY.coerceIn(2.dp.toPx(), h - 2.dp.toPx())
            drawLine(tokens.surface, Offset(0f, by), Offset(w, by), 2.8.dp.toPx())
            drawLine(
                breakEvenColor,
                Offset(0f, by),
                Offset(w, by),
                1.4.dp.toPx(),
                pathEffect = PathEffect.dashPathEffect(floatArrayOf(4.dp.toPx(), 2.5.dp.toPx())),
            )
        }
    }
}

internal data class AccountWindowSlot(
    val key: String,
    val window: RemoteQuotaWindow,
    val shortLabel: String,
    val fullLabel: String,
    val remaining: Double?,
    val pin: Int?,
    val protectedPct: Double,
    val idle: Boolean,
    val exhausted: Boolean,
)

/**
 * Expanded account vertical LED rack: displays 7D, 5H, and every extra model/pool window
 * as aligned bottom-up vertical LED bars with a tappable full-detail readout underneath.
 */
@Composable
internal fun VerticalAccountWindowRack(
    acc: RemoteAccountCard,
    weekly: RemoteQuotaWindow?,
    session: RemoteQuotaWindow?,
    extra: List<RemoteQuotaWindow>,
    weeklyOnly: Boolean,
    protectedPct: Double,
    brand: Color,
    canStart5h: Boolean,
    now: Instant,
) {
    val tokens = LocalInstrumentTokens.current
    val haptics = LocalHapticFeedback.current
    val fontScale = LocalDensity.current.fontScale
    val dangerInk = MaterialTheme.colorScheme.error

    val slots = remember(acc.id, weekly, session, extra, weeklyOnly, protectedPct, now) {
        val seenKeys = HashSet<String>()
        fun uniqueKey(rawId: String, fallback: String): String {
            val base = rawId.ifBlank { fallback }
            if (seenKeys.add(base)) return base
            var n = 2
            while (!seenKeys.add("$base#$n")) n++
            return "$base#$n"
        }
        buildList {
            if (!weeklyOnly && session != null) {
                val rem = session.remaining(now)
                val idle = session.isIdle5h(now)
                add(
                    AccountWindowSlot(
                        key = uniqueKey(session.id, "session"),
                        window = session,
                        shortLabel = VerticalQuotaFormatting.compactWindowLabel(session, isSessionPrimary = true),
                        fullLabel = if (idle) tr("5시간 타이머 대기", "5h timer idle") else tr("5시간 세션 한도", "5h session quota"),
                        remaining = rem,
                        pin = if (idle) null else session.pin(now),
                        protectedPct = 0.0,
                        idle = idle,
                        exhausted = !idle && rem.isExhausted(),
                    )
                )
            }
            weekly?.let { w ->
                val rem = w.remaining(now)
                add(
                    AccountWindowSlot(
                        key = uniqueKey(w.id, "weekly"),
                        window = w,
                        shortLabel = VerticalQuotaFormatting.compactWindowLabel(w, isWeeklyPrimary = true),
                        fullLabel = tr("7일 주간 한도", "7d weekly quota"),
                        remaining = rem,
                        pin = w.pin(now),
                        protectedPct = protectedPct,
                        idle = false,
                        exhausted = rem.isExhausted(),
                    )
                )
            }
            orderQuotaWindows(extra).forEachIndexed { idx, w ->
                val rem = w.remaining(now)
                val idle = isPrimary5hWindow(w) && w.isIdle5h(now)
                add(
                    AccountWindowSlot(
                        key = uniqueKey(w.id, "extra_$idx"),
                        window = w,
                        shortLabel = VerticalQuotaFormatting.compactWindowLabel(w),
                        fullLabel = w.label.ifBlank { w.id },
                        remaining = rem,
                        pin = if (idle) null else w.pin(now),
                        protectedPct = 0.0,
                        idle = idle,
                        exhausted = !idle && rem.isExhausted(),
                    )
                )
            }
        }
    }

    if (slots.isEmpty()) {
        Text(
            tr("아직 한도 창 데이터가 없습니다.", "No quota windows reported yet."),
            style = MaterialTheme.typography.bodySmall,
            color = tokens.mutedInk,
        )
        return
    }

    var selectedKey by rememberSaveable(acc.id) { mutableStateOf<String?>(null) }
    val activeSlot = slots.firstOrNull { it.key == selectedKey }
        ?: slots.firstOrNull { it.exhausted }
        ?: slots.firstOrNull { it.window === weekly }
        ?: slots.first()

    val colsPerRow = if (slots.size == 5) 3 else VerticalQuotaFormatting.consoleColumnsPerRow(slots.size, fontScale).coerceAtMost(4)
    val rows = remember(slots, colsPerRow) { slots.chunked(colsPerRow) }
    val multiRow = rows.size > 1
    val barHeight = if (multiRow) 72.dp else 92.dp
    val barWidth = when {
        colsPerRow >= 4 -> 18.dp
        colsPerRow == 3 -> 22.dp
        else -> 26.dp
    }

    InstrumentWell(padding = PaddingValues(10.dp), spacing = 8.dp) {
        rows.forEach { rowSlots ->
            val centeredNarrow = rows.size == 1 && rowSlots.size <= 2
            Row(
                Modifier.fillMaxWidth().height(IntrinsicSize.Min),
                horizontalArrangement = if (centeredNarrow) Arrangement.spacedBy(12.dp, Alignment.CenterHorizontally)
                else Arrangement.spacedBy(6.dp),
            ) {
                rowSlots.forEach { slot ->
                    val isSelected = slot.key == activeSlot.key
                    val slotShape = RoundedCornerShape(7.dp)
                    val colModifier = if (centeredNarrow) Modifier.widthIn(min = 108.dp, max = 148.dp).weight(1f, fill = false).fillMaxHeight()
                    else Modifier.weight(1f).fillMaxHeight()
                    val topValue = when {
                        slot.idle -> tr("대기", "RDY")
                        slot.remaining == null -> "—"
                        else -> pct(slot.remaining)
                    }
                    val cd = if (slot.idle) tr("대기", "idle") else VerticalQuotaFormatting.compactCountdown(slot.window.resetsAt, now)
                    Surface(
                        modifier = colModifier
                            .clip(slotShape)
                            .semantics(mergeDescendants = true) {
                                this.selected = isSelected
                                contentDescription = "${slot.fullLabel}, $topValue"
                            }
                            .clickable(role = Role.Tab) {
                                if (!isSelected) {
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    selectedKey = slot.key
                                }
                            },
                        shape = slotShape,
                        color = if (isSelected) tokens.surface else tokens.surface.copy(alpha = if (tokens.dark) 0.35f else 0.55f),
                        border = BorderStroke(if (isSelected) 1.5.dp else 1.dp, if (isSelected) tokens.ink else tokens.border),
                    ) {
                        Column(
                            Modifier.fillMaxWidth().padding(horizontal = 5.dp, vertical = 6.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Text(
                                topValue,
                                fontSize = 13.sp,
                                lineHeight = 15.sp,
                                fontWeight = FontWeight.Bold,
                                color = when {
                                    slot.exhausted -> dangerInk
                                    slot.remaining == null || acc.syncFailed -> tokens.mutedInk
                                    else -> tokens.ink
                                },
                                maxLines = 1,
                                softWrap = false,
                                style = MaterialTheme.typography.labelLarge.telemetry(),
                            )
                            VerticalLedMeter(
                                remaining = slot.remaining,
                                color = brand,
                                barWidth = barWidth,
                                barHeight = barHeight,
                                pin = slot.pin,
                                protectedPct = slot.protectedPct,
                                idle = slot.idle,
                                stale = acc.syncFailed,
                                segments = if (multiRow) 10 else 12,
                                showPinGutter = true,
                            )
                            Text(
                                slot.shortLabel,
                                fontSize = 11.sp,
                                lineHeight = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                cd.ifBlank { "\u00A0" },
                                fontSize = 10.sp,
                                lineHeight = 12.sp,
                                color = if (slot.exhausted) dangerInk else tokens.mutedInk,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = MaterialTheme.typography.labelSmall.telemetry(),
                            )
                        }
                    }
                }
                if (!centeredNarrow && rowSlots.size < colsPerRow) {
                    repeat(colsPerRow - rowSlots.size) { Spacer(Modifier.weight(1f)) }
                }
            }
        }

        // Fixed inline detail readout for the selected vertical window bar
        val behindPace = activeSlot.pin != null && activeSlot.remaining != null && activeSlot.remaining.roundToInt() < activeSlot.pin - 4
        val startLabel = if (canStart5h) acc.start5hLabel(activeSlot.window.id) else null
        val resetDetail = when {
            acc.subscriptionEnded() -> tr("구독 종료", "Ended")
            activeSlot.idle -> if (startLabel != null) {
                tr("아래에서 ‘$startLabel’ 버튼을 누르세요", "5h clock idle · Tap $startLabel below")
            } else {
                tr("5시간 타이머 미시작", "5h clock not started")
            }
            activeSlot.window.resetsAt != null -> tr("리셋 ", "Resets ") +
                VerticalQuotaFormatting.compactCountdown(activeSlot.window.resetsAt, now) +
                " · " + humanTime(activeSlot.window.resetsAt, now)
            else -> tr("리셋 시각 정보 없음", "No reset time reported")
        }
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(6.dp),
            color = tokens.surface,
            border = BorderStroke(1.dp, tokens.border),
        ) {
            Column(Modifier.fillMaxWidth().padding(horizontal = 9.dp, vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(
                        activeSlot.fullLabel,
                        Modifier.weight(1f),
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (behindPace) {
                        Text(
                            tr("기준 ${activeSlot.pin}%", "pace ${activeSlot.pin}%"),
                            style = MaterialTheme.typography.labelSmall.telemetry(),
                            color = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark),
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                        )
                    }
                    Text(
                        if (activeSlot.idle) tr("100% 대기", "100% RDY") else tr("${pct(activeSlot.remaining)} 남음", "${pct(activeSlot.remaining)} left"),
                        style = MaterialTheme.typography.labelMedium.telemetry(),
                        fontWeight = FontWeight.Bold,
                        color = if (activeSlot.exhausted) dangerInk else tokens.ink,
                        maxLines = 1,
                    )
                }
                Text(
                    resetDetail,
                    style = MaterialTheme.typography.bodySmall,
                    color = tokens.mutedInk,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

internal data class RoiConsoleColumn(
    val key: String,
    val provider: Provider,
    val shortLabel: String,
    val fullTitle: String,
    val utilizationPct: Double?,
    val utilizedText: String,
    val detailLeft: String,
    val detailRight: String,
    val isActiveMac: Boolean = false,
)

/**
 * Side-by-side vertical ROI comparison console for Value -> Accounts / Services,
 * showing every bar rising from 0% against a shared 100% break-even dashed line.
 */
@Composable
internal fun VerticalRoiConsole(
    consoleId: String,
    columns: List<RoiConsoleColumn>,
    modifier: Modifier = Modifier,
) {
    if (columns.isEmpty()) return
    val tokens = LocalInstrumentTokens.current
    val haptics = LocalHapticFeedback.current
    val fontScale = LocalDensity.current.fontScale
    val doneInk = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
    val breakEvenInk = if (tokens.dark) StatusColors.ink(AgentInboxStatus.NeedsYou, true) else tokens.ink

    var selectedKey by rememberSaveable(consoleId) { mutableStateOf<String?>(null) }
    val active = columns.firstOrNull { it.key == selectedKey } ?: columns.first()
    val maxPct = remember(columns) { columns.mapNotNull { it.utilizationPct }.maxOrNull() ?: 100.0 }
    val ceiling = remember(maxPct) { VerticalQuotaFormatting.roiAxisCeiling(maxPct) }
    val colsPerRow = if (columns.size == 5 && fontScale >= 1.1f) 3 else VerticalQuotaFormatting.consoleColumnsPerRow(columns.size, fontScale)
    val rows = remember(columns, colsPerRow) { columns.chunked(colsPerRow) }
    val multiRow = rows.size > 1
    val barHeight = when {
        multiRow -> 76.dp
        columns.size <= 3 -> 112.dp
        else -> 98.dp
    }
    val dense = colsPerRow >= 5

    InstrumentModule(modifier = modifier, padding = PaddingValues(10.dp), spacing = 8.dp) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            InstrumentLabel(tr("본전 비교", "Value ROI"))
            Text(
                tr("┄ 100% 본전 · 최대 ${ceiling.roundToInt()}%", "┄ 100% · max ${ceiling.roundToInt()}%"),
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.labelSmall.telemetry(),
                color = breakEvenInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                textAlign = TextAlign.End,
            )
        }

        rows.forEach { rowCols ->
            val centeredNarrow = rows.size == 1 && rowCols.size <= 2
            Row(
                Modifier.fillMaxWidth().height(IntrinsicSize.Min),
                horizontalArrangement = if (centeredNarrow) Arrangement.spacedBy(10.dp, Alignment.CenterHorizontally)
                else Arrangement.spacedBy(5.dp),
            ) {
                rowCols.forEach { col ->
                    val isSelected = col.key == active.key
                    val colShape = RoundedCornerShape(8.dp)
                    val meterColor = providerMeterColor(col.provider, tokens.dark)
                    val brokeEven = (col.utilizationPct ?: -1.0) >= 100.0
                    val colModifier = if (centeredNarrow) Modifier.widthIn(min = 112.dp, max = 148.dp).weight(1f, fill = false).fillMaxHeight()
                    else Modifier.weight(1f).fillMaxHeight()
                    Surface(
                        modifier = colModifier
                            .clip(colShape)
                            .semantics(mergeDescendants = true) {
                                this.selected = isSelected
                                contentDescription = "${col.fullTitle}, ${col.utilizationPct?.let(::pct) ?: tr("측정 중", "Measuring")}"
                            }
                            .clickable(role = Role.Tab) {
                                if (!isSelected) {
                                    haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    selectedKey = col.key
                                }
                            },
                        shape = colShape,
                        color = if (isSelected) tokens.surface else tokens.well.copy(alpha = if (tokens.dark) 0.55f else 0.48f),
                        border = BorderStroke(
                            if (isSelected) 2.dp else 1.dp,
                            if (isSelected) tokens.ink else if (brokeEven) doneInk.copy(alpha = 0.42f) else tokens.border,
                        ),
                    ) {
                        Column(
                            Modifier.fillMaxWidth().padding(horizontal = if (dense) 3.dp else 6.dp, vertical = if (multiRow) 6.dp else 8.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Box(Modifier.heightIn(min = 17.dp), contentAlignment = Alignment.Center) {
                                if (brokeEven && col.utilizationPct != null) {
                                    val mult = String.format(Locale.US, "%.1f×", col.utilizationPct / 100.0)
                                    Surface(
                                        shape = RoundedCornerShape(3.dp),
                                        color = if (tokens.dark) doneInk.copy(alpha = 0.18f) else tokens.surface,
                                        border = BorderStroke(1.dp, doneInk.copy(alpha = 0.45f)),
                                    ) {
                                        Text(
                                            mult,
                                            Modifier.padding(horizontal = 4.dp, vertical = 1.dp),
                                            fontSize = 9.5.sp,
                                            lineHeight = 11.sp,
                                            fontWeight = FontWeight.Bold,
                                            color = doneInk,
                                            style = MaterialTheme.typography.labelSmall.telemetry(),
                                            maxLines = 1,
                                        )
                                    }
                                } else {
                                    Text(" ", fontSize = 9.5.sp, lineHeight = 11.sp)
                                }
                            }
                            Text(
                                col.utilizationPct?.let(::pct) ?: tr("측정", "meas."),
                                fontSize = if (dense) 12.sp else 14.sp,
                                lineHeight = 16.sp,
                                fontWeight = FontWeight.Bold,
                                color = when {
                                    col.utilizationPct == null -> tokens.mutedInk
                                    brokeEven -> doneInk
                                    else -> tokens.ink
                                },
                                maxLines = 1,
                                softWrap = false,
                                style = MaterialTheme.typography.labelLarge.telemetry(),
                            )
                            VerticalRoiMeter(
                                utilizationPct = col.utilizationPct,
                                color = meterColor,
                                ceilingPct = ceiling,
                                barWidth = if (dense) 18.dp else 24.dp,
                                barHeight = barHeight,
                                segments = if (multiRow) 10 else 12,
                            )
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterHorizontally),
                            ) {
                                QuotaEmblem(col.provider, size = 12.dp)
                                if (col.isActiveMac) HardwareLed(StatusColors.Done, size = 6.dp)
                            }
                            Text(
                                col.shortLabel,
                                fontSize = if (dense) 10.5.sp else 11.5.sp,
                                lineHeight = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                textAlign = TextAlign.Center,
                            )
                            Text(
                                col.utilizedText,
                                fontSize = 10.sp,
                                lineHeight = 12.sp,
                                color = tokens.mutedInk,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                style = MaterialTheme.typography.labelSmall.telemetry(),
                            )
                        }
                    }
                }
                if (!centeredNarrow && rowCols.size < colsPerRow) {
                    repeat(colsPerRow - rowCols.size) { Spacer(Modifier.weight(1f)) }
                }
            }
        }

        // Compact inline ROI inspector for selected column
        InstrumentWell(padding = PaddingValues(horizontal = 10.dp, vertical = 7.dp), spacing = 3.dp) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                QuotaEmblem(active.provider, size = 14.dp)
                Text(
                    active.fullTitle,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    active.utilizationPct?.let(::pct) ?: tr("측정 중", "Measuring"),
                    style = MaterialTheme.typography.labelLarge.telemetry(),
                    fontWeight = FontWeight.Bold,
                    color = if ((active.utilizationPct ?: -1.0) >= 100.0) doneInk else tokens.ink,
                    maxLines = 1,
                )
            }
            Text(
                active.detailLeft,
                style = MaterialTheme.typography.labelSmall.telemetry(),
                color = tokens.ink.copy(alpha = 0.85f),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                active.detailRight,
                style = MaterialTheme.typography.labelSmall,
                color = tokens.mutedInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

internal fun RemoteAccountCard.start5hLabel(windowId: String?): String? {
    if (windowId.isNullOrBlank() || windowId !in startableWindowIds || isWeeklyOnly() || subscriptionEnded()) return null
    val start = tr("5h 시작", "Start 5h")
    if (provider != Provider.Antigravity && startableWindowIds.size == 1) return start
    val window = windows.firstOrNull { it.id == windowId }
    val pool = window?.let { VerticalQuotaFormatting.compactWindowLabel(it).removeSuffix(" 5H") }
    return "$start · ${pool?.takeUnless { it.isBlank() || it == "5H" } ?: windowId}"
}

internal class Start5hAction(val windowId: String, val label: String, val onClick: () -> Unit)

internal fun RemoteAccountCard.start5hActions(onStart5h: (String, String) -> Unit) =
    startableWindowIds.distinct().mapNotNull { windowId ->
        val label = start5hLabel(windowId) ?: return@mapNotNull null
        Start5hAction(windowId, label) { onStart5h(id, windowId) }
    }

@Composable
internal fun AccountActions(
    account: RemoteAccountCard,
    ui: QuotasUiState,
    write: Boolean,
    onActivate: (Provider, String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onRefresh: ((String) -> Unit)? = null,
) {
    val canSwitch = account.enabled && !account.isActiveLocal && account.hasCredentials
    val starts = account.start5hActions(onStart5h)
    if (!canSwitch && starts.isEmpty() && onRefresh == null) return
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (canSwitch) {
            ActionKey(tr("Mac 계정 전환", "Switch account on Mac"), write && ui.activatingAccountId == null,
                ui.activatingAccountId == account.id) { onActivate(account.provider, account.id) }
        }
        for (start in starts) {
            ActionKey(start.label, write && ui.starting5hKey == null,
                ui.starting5hKey == "${account.id}:${start.windowId}", start.onClick)
        }
        if (onRefresh != null) {
            ActionKey(tr("새로고침", "Refresh"), write && !ui.refreshingAll,
                account.id in ui.refreshingAccountIds) { onRefresh(account.id) }
        }
    }
}

@Composable
private fun ActionKey(label: String, enabled: Boolean, busy: Boolean, onClick: () -> Unit) {
    InstrumentKey(onClick, enabled = enabled && !busy) {
        if (busy) {
            CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = LocalContentColor.current)
            Spacer(Modifier.width(5.dp))
        }
        Text(label)
    }
}
