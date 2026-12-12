@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.quotas

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.*
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import kotlin.math.abs

internal fun RemoteQuotaWindow.remaining() =
    (remainingPercent ?: usedPercent?.let { 100 - it })?.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)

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
    val rem = remaining() ?: return false
    return rem >= 99.0 && QuotasFormatting.instant(resetsAt)?.isAfter(now) != true
}

/**
 * Picks the primary weekly window, reconciling multi-pool providers (e.g. Antigravity Gemini vs Claude pools)
 * by preferring the pool matching the server recommendation or the highest remaining usable pool.
 */
internal fun primaryWeeklyWindow(
    account: RemoteAccountCard?,
    recommendation: RemoteBurnRecommendation?,
): RemoteQuotaWindow? {
    val candidates = account?.windows?.filter(::isAggregateWeeklyWindow).orEmpty()
    if (candidates.size <= 1) return candidates.firstOrNull()
    val recVal = recommendation?.weeklyRemaining
    if (recVal != null) {
        candidates.minByOrNull { w -> abs((w.remaining() ?: -1000.0) - recVal) }
            ?.takeIf { it.remaining() != null && abs(it.remaining()!! - recVal) <= 1.5 }
            ?.let { return it }
    }
    return candidates.maxByOrNull { it.remaining() ?: -1.0 }
}

/**
 * Picks the primary 5h session window, matching the server recommendation or highest usable pool
 * so dual-pool Antigravity accounts never display 0% when another pool has usable quota.
 */
internal fun primarySessionWindow(
    account: RemoteAccountCard?,
    recommendation: RemoteBurnRecommendation?,
): RemoteQuotaWindow? {
    val candidates = account?.windows?.filter(::isPrimary5hWindow).orEmpty()
    if (candidates.size <= 1) return candidates.firstOrNull()
    val recVal = recommendation?.sessionRemaining
    if (recVal != null) {
        candidates.minByOrNull { w -> abs((w.remaining() ?: -1000.0) - recVal) }
            ?.takeIf { it.remaining() != null && abs(it.remaining()!! - recVal) <= 1.5 }
            ?.let { return it }
    }
    return candidates.maxByOrNull { it.remaining() ?: -1.0 }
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
        !weeklyOnly && sessionLeft != null && sessionLeft <= 0.5 && session?.resetsAt != null -> session.resetsAt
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

private fun DrawScope.hatch(left: Float, right: Float, height: Float, color: Color, reverse: Boolean) {
    if (right <= left) return
    clipRect(left, 0f, right, height) {
        var x = left - height
        while (x < right) {
            drawLine(
                color, Offset(x, if (reverse) 0f else height), Offset(x + height, if (reverse) height else 0f),
                strokeWidth = 1.4.dp.toPx(),
            )
            x += 5.dp.toPx()
        }
    }
}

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
        val words = trimmed.split(Regex("\\s+")).filter { it.isNotBlank() }
        val base = words.firstOrNull { it.length >= 2 } ?: trimmed
        return base.take(8)
    }

    fun compactTier(tierLabel: String): String {
        val clean = tierLabel.trim()
        if (clean.isEmpty()) return ""
        return clean
            .replace("OpenAI ", "", ignoreCase = true)
            .replace("Claude ", "", ignoreCase = true)
            .replace("Antigravity ", "", ignoreCase = true)
            .replace("Google ", "", ignoreCase = true)
            .replace("AI ", "", ignoreCase = true)
            .replace(Regex("\\s*\\$\\d+.*$"), "")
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
    val exhausted = remaining != null && remaining <= 0.5 && !idle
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
                color = if (fillTop < segBottom) activeFill else tokens.border,
                topLeft = Offset(left + stroke / 2f, segTop + stroke / 2f),
                size = Size((w - stroke).coerceAtLeast(1f), (actualH - stroke).coerceAtLeast(1f)),
                style = Stroke(stroke),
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

/** The first protectedPct points are the floor. Keep both the amount left and the floor visible. */
@Composable
internal fun LedMeter(
    remaining: Double?,
    color: Color,
    modifier: Modifier = Modifier,
    pin: Int? = null,
    protectedPct: Double = 0.0,
    compact: Boolean = false,
) {
    val tokens = LocalInstrumentTokens.current
    val fill = remaining.fraction()
    val reserve = protectedPct.fraction()
    val target = pin?.coerceIn(0, 100)?.div(100f)
    val deficitHatchColor = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
    val description = listOfNotNull(
        pct(remaining),
        pin?.let { tr("남은 시간 $it%", "Time left $it%") },
        if (reserve > 0) tr("보호 ${pct(protectedPct)}", "Protected ${pct(protectedPct)}") else null,
    ).joinToString(", ")
    val barHeight = if (compact) 9.dp else 11.dp
    val foot = if (target != null || reserve > 0f) 7.dp else 0.dp
    Canvas(modifier.fillMaxWidth().height(barHeight + foot).semantics { contentDescription = description }) {
        if (size.width <= 0f) return@Canvas
        val count = if (compact || size.width < 200.dp.toPx()) 12 else 20
        val gap = minOf(2.dp.toPx(), size.width / count / 4)
        val segment = (size.width - (count - 1) * gap) / count
        val stroke = minOf(1.dp.toPx(), segment / 3)
        val h = barHeight.toPx()
        val end = fill * size.width
        val floor = reserve * size.width
        val pinX = target?.times(size.width)

        repeat(count) { i ->
            val left = (segment + gap) * i
            val right = left + segment
            drawRect(tokens.well, Offset(left, 0f), Size(segment, h))
            if (end > left) drawRect(color, Offset(left, 0f), Size(minOf(end, right) - left, h))
            if (pinX != null && remaining != null && end < pinX) {
                hatch(maxOf(left, end), minOf(right, pinX), h, deficitHatchColor, reverse = false)
            }
            hatch(left, minOf(right, floor, end), h, tokens.surface.copy(alpha = .86f), reverse = true)
            hatch(maxOf(left, end), minOf(right, floor), h, tokens.mutedInk, reverse = true)
            drawRect(
                if (left < end) color else tokens.border,
                Offset(left + stroke / 2, stroke / 2), Size(segment - stroke, h - stroke), style = Stroke(stroke),
            )
        }
        if (floor > 0f) {
            val y = h + 5.dp.toPx()
            val edge = minOf(floor / 2, 1.dp.toPx())
            val bracket = Path().apply {
                moveTo(edge, h + edge)
                lineTo(edge, y)
                lineTo(floor - edge, y)
                lineTo(floor - edge, h + edge)
            }
            drawPath(bracket, tokens.mutedInk, style = Stroke(1.3.dp.toPx()))
        }
        if (pinX != null) {
            val r = minOf(4.dp.toPx(), size.width / 2)
            val x = pinX.coerceIn(r, size.width - r)
            val triangle = Path().apply {
                moveTo(x, h)
                lineTo(x - r, size.height)
                lineTo(x + r, size.height)
                close()
            }
            drawPath(triangle, tokens.ink)
        }
    }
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
    val canSwitch = !account.isActiveLocal && account.hasCredentials
    val windowId = account.startableWindowIds.firstOrNull()?.takeUnless { account.isWeeklyOnly() }
    if (!canSwitch && windowId == null && onRefresh == null) return
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (canSwitch) {
            ActionKey(tr("Mac 전환", "Switch on Mac"), write && ui.activatingAccountId == null,
                ui.activatingAccountId == account.id) { onActivate(account.provider, account.id) }
        }
        if (windowId != null) {
            ActionKey(tr("5h 시작", "Start 5h"), write && ui.starting5hKey == null,
                ui.starting5hKey == "${account.id}:$windowId") { onStart5h(account.id, windowId) }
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
