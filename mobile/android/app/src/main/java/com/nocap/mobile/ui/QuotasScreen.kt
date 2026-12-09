@file:OptIn(
    androidx.compose.foundation.layout.ExperimentalLayoutApi::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.nocap.mobile.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.text.NumberFormat
import java.time.DateTimeException
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.temporal.ChronoUnit
import java.util.Locale
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import kotlin.math.sin
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

data class QuotasUiState(
    val loading: Boolean = false,
    val refreshingAll: Boolean = false,
    val refreshingAccountIds: Set<String> = emptySet(),
    val starting5hKey: String? = null,
    val activatingAccountId: String? = null,
    val range: String = "30d",
    val privacy: Boolean = false,
    val quotas: RemoteQuotas? = null,
    val fallbackCookOrder: List<CookOrderProjection> = emptyList(),
    val error: String? = null,
    val notifySessionDone: Boolean = true,
    val notifyQuotaReset: Boolean = true,
    val backgroundKeepAlive: Boolean = true,
    val notificationPermissionGranted: Boolean = true,
    val togglingNotifications: Boolean = false,
)

/** Unmistakable brand colours exclusively for Quota & Analytics surfaces (leaves Chat skins untouched). */
internal fun quotaBrandColor(provider: Provider): Color = when (provider) {
    Provider.Codex -> Color(0xFF10A37F)       // OpenAI Emerald
    Provider.Claude -> Color(0xFFD97757)      // Claude Terracotta
    Provider.Antigravity -> Color(0xFF4285F4) // Google / Antigravity Blue
}

internal fun quotaBrandInk(provider: Provider, dark: Boolean): Color = when (provider) {
    Provider.Codex -> if (dark) Color(0xFF34D3A6) else Color(0xFF0B7A5F)
    Provider.Claude -> if (dark) Color(0xFFE5896B) else Color(0xFFA8502F)
    Provider.Antigravity -> if (dark) Color(0xFF7BAAF7) else Color(0xFF1A5FD0)
}

/** Consistent, instantly recognizable service names across every screen (no cryptic "AGY"!). */
internal fun quotaServiceName(provider: Provider): String = when (provider) {
    Provider.Codex -> "OpenAI"
    Provider.Claude -> "Claude"
    Provider.Antigravity -> "Antigravity"
}

/** Short disambiguating identity for the top header CookChip (e.g. "OpenAI (acme)" or nickname). */
internal fun quotaChipIdentity(provider: Provider, rawLabel: String, privacy: Boolean = false): String {
    val service = quotaServiceName(provider)
    if (privacy) return service
    val clean = rawLabel.trim()
    if (clean.isEmpty()) return service
    val at = clean.indexOf('@')
    if (at > 0 && at < clean.lastIndex && ' ' !in clean) {
        val local = clean.substring(0, at).lowercase(Locale.ROOT).take(6)
        val sld = clean.substring(at + 1).lowercase(Locale.ROOT).substringBefore('.').take(6)
        return if (local.isNotEmpty() && sld.isNotEmpty()) "$local@$sld" else service
    }
    return clean.take(10)
}

object QuotasFormatting {
    fun tierLabel(account: RemoteAccountCard?, recommendation: RemoteBurnRecommendation?): String =
        account?.tierLabel ?: recommendation?.tierLabel.orEmpty()

    /** Pin position as a percentage of the rail, while the window clock is running. */
    fun pacePin(remainingSeconds: Double, windowSeconds: Double): Int? {
        if (!remainingSeconds.isFinite() || !windowSeconds.isFinite() ||
            remainingSeconds <= 0 || remainingSeconds >= windowSeconds) return null
        return (remainingSeconds / windowSeconds * 100).roundToInt().coerceIn(3, 97)
    }

    fun instant(iso: String?, zone: ZoneId = ZoneId.systemDefault()): Instant? {
        if (iso.isNullOrBlank()) return null
        return try {
            if (iso.length == 10) LocalDate.parse(iso).atStartOfDay(zone).toInstant() else OffsetDateTime.parse(iso).toInstant()
        } catch (_: DateTimeException) {
            null
        }
    }

    fun calendarDays(now: Instant, deadline: Instant, zone: ZoneId): Long =
        ChronoUnit.DAYS.between(now.atZone(zone).toLocalDate(), deadline.atZone(zone).toLocalDate())

    fun dayBadge(days: Long): String = when {
        days == 0L -> "D-Day"
        days > 0 -> "D-$days"
        else -> "D+${days.toString().removePrefix("-")}"
    }

    fun heatLevel(burnScore: Double, urgent: Boolean): Int {
        val level = when {
            burnScore >= 65 -> 4
            burnScore >= 48 -> 3
            burnScore >= 32 -> 2
            burnScore >= 20 -> 1
            else -> 0
        }
        return if (urgent) maxOf(2, level) else level
    }

    fun tokens(value: ULong?): String = when {
        value == null -> "—"
        value >= 999_500_000uL -> String.format(Locale.US, "%.1fB", value.toDouble() / 1e9)
        value >= 999_500uL -> "${(value.toDouble() / 1e6).roundToLong()}M"
        value >= 1000uL -> "${(value.toDouble() / 1000).roundToLong()}K"
        else -> value.toString()
    }

    /** History from the gateway can omit inactive days. Keep each bar at its actual date. */
    fun sevenDayHistory(history: List<RemoteDailyTokenBucket>, through: LocalDate): List<RemoteDailyTokenBucket> {
        val byDate = history.associateBy { it.date }
        return (6 downTo 0).map { offset ->
            val date = through.minusDays(offset.toLong()).toString()
            byDate[date] ?: RemoteDailyTokenBucket(date, 0uL)
        }
    }

    fun nearestBucket(x: Float, width: Int, count: Int): Int? {
        if (count <= 0 || width <= 0 || !x.isFinite()) return null
        return (x / width * count).toInt().coerceIn(0, count - 1)
    }

    private val emailOnly = Regex("""[\p{L}\p{N}_+%.'!-]+@[\p{L}\p{N}-]+(?:\.[\p{L}\p{N}-]+)*""")
    private val publicWebmail = setOf("gmail", "googlemail", "naver", "daum", "kakao", "hanmail", "outlook", "hotmail", "icloud", "me", "yahoo", "proton", "protonmail")

    /** Use the studio email mask, and an opaque stable alias for names, paths and mixed labels. */
    fun maskLabel(text: String, privacy: Boolean): String {
        if (!privacy || text.isBlank()) return text
        if (emailOnly.matches(text)) return IdentityMask.mask(text)
        return "••• #${text.hashCode().toUInt().toString(36).uppercase(Locale.ROOT)}"
    }

    /**
     * Collision-free privacy mask map across a roster of account labels so two accounts
     * never collapse into identical masked strings.
     */
    fun disambiguatedMaskMap(labels: Iterable<String>): Map<String, String> {
        val distinct = labels.map { it.trim() }.filter { it.isNotEmpty() }.distinct()
        if (distinct.isEmpty()) return emptyMap()

        fun candidate(raw: String, prefixChars: Int): String {
            val trimmed = raw.trim()
            val at = trimmed.indexOf('@')
            if (at <= 0 || at >= trimmed.lastIndex || !emailOnly.matches(trimmed)) {
                return maskLabel(trimmed, true)
            }
            val local = trimmed.substring(0, at).lowercase(Locale.ROOT)
            val domainFull = trimmed.substring(at + 1).lowercase(Locale.ROOT)
            val sld = domainFull.substringBefore('.')
            val shownDomain = if (sld in publicWebmail) sld else "work"
            val head = local.take(prefixChars.coerceAtLeast(2))
            return "$head•••@$shownDomain"
        }

        val current = LinkedHashMap<String, String>()
        for (raw in distinct) current[raw] = candidate(raw, 2)

        for (width in 3..5) {
            val counts = current.values.groupingBy { it }.eachCount()
            val colliding = current.filter { counts[it.value]!! > 1 }.keys
            if (colliding.isEmpty()) break
            for (raw in colliding) current[raw] = candidate(raw, width)
        }

        val finalCounts = current.values.groupingBy { it }.eachCount()
        val seen = HashMap<String, Int>()
        for (raw in distinct) {
            val base = current.getValue(raw)
            if ((finalCounts[base] ?: 0) > 1) {
                val idx = (seen[base] ?: 0) + 1
                seen[base] = idx
                current[raw] = "$base · $idx"
            }
        }
        return current
    }
}

private fun tr(ko: String, en: String) = if (Locale.getDefault().language == "ko") ko else en

@Composable
private fun quotasErrorText(raw: String): String = when (raw.substringBefore(": ").trim().lowercase(Locale.ROOT)) {
    "mac_unreachable" -> tr("Mac 서버에 연결할 수 없습니다. 네트워크나 터널 상태를 확인하세요.", "Cannot reach Mac server. Check network or tunnel status.")
    "write access required", "forbidden" -> tr("이 작업에는 Mac의 쓰기 권한이 필요합니다.", "This action requires write access on the Mac.")
    "unauthorized" -> tr("Mac에서 이 기기를 인증할 수 없습니다. 페어링 상태를 확인하세요.", "The Mac could not authenticate this device. Check its pairing status.")
    "quota action failed" -> tr("Mac에서 쿼터 작업을 완료하지 못했습니다.", "The Mac could not complete the quota action.")
    "account not found" -> tr("Mac에서 해당 계정을 찾을 수 없습니다.", "The Mac could not find this account.")
    else -> errorText(raw)
}

private fun number(value: Double, decimals: Int = 1): String =
    NumberFormat.getNumberInstance(Locale.US).apply {
        maximumFractionDigits = if (value >= 100.0) 0 else decimals
        minimumFractionDigits = 0
    }.format(value)

private fun usd(value: Double?) = value?.takeIf { it.isFinite() }?.let { "$" + number(it) } ?: "—"

private fun axisUsd(value: Double): String = when {
    value <= 0.0 -> "$0"
    value >= 1000.0 -> {
        val k = value / 1000.0
        val fmt = if (abs(k - k.roundToInt()) < 0.05) "${k.roundToInt()}K" else String.format(Locale.US, "%.1fK", k)
        "$$fmt"
    }
    else -> "$${value.roundToInt()}"
}

private fun niceAxisCeiling(rawMax: Double): Double {
    if (!rawMax.isFinite() || rawMax <= 0.0) return 10.0
    val exp = floor(log10(rawMax))
    val base = 10.0.pow(exp)
    val frac = rawMax / base
    val niceFrac = when {
        frac <= 1.0 -> 1.0
        frac <= 2.0 -> 2.0
        frac <= 2.5 -> 2.5
        frac <= 4.0 -> 4.0
        frac <= 5.0 -> 5.0
        frac <= 8.0 -> 8.0
        else -> 10.0
    }
    return ceil(niceFrac * base)
}

private fun tok(value: ULong?) = "${QuotasFormatting.tokens(value)} tok"
private fun valueSummary(dollars: Double?, tokens: ULong?) = listOfNotNull(
    dollars?.takeIf { it.isFinite() }?.let(::usd),
    tokens?.let(::tok),
).joinToString(" · ").ifEmpty { "—" }

/** Human-friendly Korean/English deadline formatting — zero raw GMT+09:00 strings! */
private fun humanTime(iso: String?, now: Instant = Instant.now()): String {
    val zone = ZoneId.systemDefault()
    val instant = QuotasFormatting.instant(iso, zone) ?: return "—"
    if (iso?.length == 10) {
        val pattern = if (Locale.getDefault().language == "ko") "M월 d일 (E)" else "MMM d (EEE)"
        return DateTimeFormatter.ofPattern(pattern, Locale.getDefault()).withZone(zone).format(instant)
    }
    val days = QuotasFormatting.calendarDays(now, instant, zone)
    val ko = Locale.getDefault().language == "ko"
    val pattern = when {
        days == 0L -> if (ko) "오늘 a h:mm" else "'Today' h:mm a"
        days == 1L -> if (ko) "내일 a h:mm" else "'Tomorrow' h:mm a"
        days in 2L..6L -> if (ko) "E a h:mm" else "EEE h:mm a"
        else -> if (ko) "M/d(E) a h:mm" else "MMM d (EEE) h:mm a"
    }
    return DateTimeFormatter.ofPattern(pattern, Locale.getDefault()).withZone(zone).format(instant)
}

private fun humanBucketDate(key: String, granularity: String): String {
    if (granularity == "week") return tr("${key} 주간", "Week of $key")
    return try {
        val date = LocalDate.parse(key)
        val today = LocalDate.now()
        val ko = Locale.getDefault().language == "ko"
        val base = DateTimeFormatter.ofPattern(if (ko) "M/d (E)" else "MMM d (EEE)", Locale.getDefault()).format(date)
        if (date == today) "$base · " + tr("오늘", "Today") else base
    } catch (_: Exception) {
        key
    }
}

private fun countdown(iso: String?, now: Instant): String {
    val end = QuotasFormatting.instant(iso) ?: return "—"
    val minutes = Duration.between(now, end).toMinutes()
    val hours = minutes / 60
    return when {
        end <= now -> tr("곧 리셋", "Reset due")
        minutes < 1 -> tr("1분 미만", "<1m")
        hours >= 24 -> tr("${hours / 24}일 ${hours % 24}시간", "${hours / 24}d ${hours % 24}h")
        hours >= 1 -> tr("${hours}시간 ${minutes % 60}분", "${hours}h ${minutes % 60}m")
        else -> tr("${minutes}분", "${minutes}m")
    }
}

private fun relativeSync(at: Instant?, now: Instant): String {
    if (at == null) return tr("동기화 대기", "Pending sync")
    val mins = Duration.between(at, now).toMinutes()
    return when {
        mins < 1 -> tr("방금 동기화", "Synced just now")
        mins < 60 -> tr("${mins}분 전 동기화", "Synced ${mins}m ago")
        mins < 1440 -> tr("${mins / 60}시간 전 동기화", "Synced ${mins / 60}h ago")
        else -> tr("${mins / 1440}일 전 동기화", "Synced ${mins / 1440}d ago")
    }
}

private val cardShape = RoundedCornerShape(14.dp)
private val colors @Composable get() = MaterialTheme.colorScheme
private val type @Composable get() = MaterialTheme.typography

@Composable
private fun TnumText(
    value: String,
    modifier: Modifier = Modifier,
    style: TextStyle = type.labelLarge,
    color: Color = colors.onSurface,
    fontWeight: FontWeight = FontWeight.SemiBold,
) {
    Text(
        value,
        modifier = modifier,
        color = color,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        style = style.copy(fontFeatureSettings = "tnum, lnum", fontWeight = fontWeight),
    )
}

@Composable
private fun Caption(text: String, color: Color = colors.onSurfaceVariant, maxLines: Int = 2) {
    Text(text, color = color, style = type.bodySmall, maxLines = maxLines, overflow = TextOverflow.Ellipsis)
}

@Composable
private fun SectionTitle(text: String, trailing: (@Composable () -> Unit)? = null) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
        Text(text, Modifier.semantics { heading() }, style = type.titleSmall, fontWeight = FontWeight.Bold)
        trailing?.invoke()
    }
}

/** Quota-specific provider emblem (usable from MainStudioScreen CookChip too). */
@Composable
internal fun QuotaEmblem(provider: Provider, size: Dp = 20.dp) {
    val brand = quotaBrandColor(provider)
    Canvas(Modifier.size(size)) {
        when (provider) {
            Provider.Codex -> drawOpenAiBadge(brand)
            Provider.Claude -> drawClaudeSparkBadge(brand)
            Provider.Antigravity -> drawAntigravityBadge(brand)
        }
    }
}

private fun DrawScope.drawOpenAiBadge(emerald: Color) {
    val r = size.minDimension / 2f
    drawCircle(emerald, r)
    val apothem = r * 0.33f
    for (turn in 0 until 6) rotate(turn * 60f) {
        drawLine(
            Color.White,
            Offset(center.x - r * 0.19f, center.y - apothem),
            Offset(center.x + r * 0.56f, center.y - apothem),
            strokeWidth = r * 0.135f,
            cap = StrokeCap.Round,
        )
    }
}

private fun DrawScope.drawClaudeSparkBadge(terracotta: Color) {
    val r = size.minDimension / 2f
    val lengths = floatArrayOf(1f, 0.84f, 0.96f, 0.82f, 1f, 0.86f, 0.94f, 0.82f)
    for (ray in 0 until 8) rotate(ray * 45f) {
        val tip = r * lengths[ray] * 0.94f
        val p = Path().apply {
            moveTo(center.x - r * 0.06f, center.y)
            lineTo(center.x - r * 0.12f, center.y - tip + r * 0.05f)
            lineTo(center.x, center.y - tip)
            lineTo(center.x + r * 0.10f, center.y - tip + r * 0.04f)
            lineTo(center.x + r * 0.06f, center.y)
            close()
        }
        drawPath(p, terracotta)
    }
    drawCircle(terracotta, r * 0.15f)
}

private fun DrawScope.drawAntigravityBadge(blue: Color) {
    val r = size.minDimension / 2f * 0.95f
    val pinch = r * 0.24f
    val p = Path().apply {
        moveTo(center.x, center.y - r)
        for (corner in 1..4) {
            val angle = corner * PI / 2 - PI / 2
            val middle = angle - PI / 4
            quadraticTo(
                center.x + (pinch * cos(middle)).toFloat(),
                center.y + (pinch * sin(middle)).toFloat(),
                center.x + (r * cos(angle)).toFloat(),
                center.y + (r * sin(angle)).toFloat(),
            )
        }
        close()
    }
    drawPath(p, blue)
}

@Composable
private fun EmblemWithActiveDot(provider: Provider, active: Boolean, compact: Boolean = false) {
    Box {
        Surface(
            shape = RoundedCornerShape(if (compact) 9.dp else 10.dp),
            color = quotaBrandColor(provider).copy(alpha = if (compact) 0.12f else 0.13f),
        ) {
            Box(Modifier.size(if (compact) 32.dp else 38.dp), contentAlignment = Alignment.Center) {
                QuotaEmblem(provider, size = if (compact) 18.dp else 22.dp)
            }
        }
        if (active) {
            Surface(
                Modifier.align(Alignment.BottomEnd).size(if (compact) 9.dp else 10.dp),
                shape = CircleShape,
                color = StatusColors.Done,
                border = BorderStroke(1.5.dp, colors.surface),
            ) {}
        }
    }
}

/** Consistent service badge (`[OpenAI]`, `[Claude]`, `[Antigravity]`). */
@Composable
private fun ProviderTag(provider: Provider, fullCodexName: Boolean = false) {
    val dark = isSystemInDarkTheme()
    val brand = quotaBrandColor(provider)
    val ink = quotaBrandInk(provider, dark)
    val text = if (fullCodexName && provider == Provider.Codex) "OpenAI Codex" else quotaServiceName(provider)
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = brand.copy(alpha = if (dark) 0.16f else 0.11f),
        border = BorderStroke(1.dp, brand.copy(alpha = 0.40f)),
    ) {
        Row(
            Modifier.height(20.dp).padding(horizontal = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            QuotaEmblem(provider, size = 12.dp)
            Text(
                text,
                color = ink,
                fontSize = 11.sp,
                lineHeight = 13.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = 0.1.sp,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun StatusTag(text: String, tone: Color, dot: Boolean = false) {
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = tone.copy(alpha = 0.11f),
        border = BorderStroke(1.dp, tone.copy(alpha = 0.34f)),
    ) {
        Row(
            Modifier.heightIn(min = 20.dp).padding(horizontal = 7.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (dot) Surface(Modifier.size(5.dp), shape = CircleShape, color = tone) {}
            Text(text, color = tone, fontSize = 11.sp, lineHeight = 14.sp, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

/**
 * Two-tone account name that NEVER truncates the `@domain`!
 * - Normalizes email case (`ALICE@gmail.com` -> `alice@gmail.com`) so identical Google accounts match.
 * - Only the local part shrinks with end-ellipsis if space is tight; `@acme.example` / `@gmail.com` stays 100% readable!
 */
@Composable
private fun AccountDisplayName(
    rawLabel: String,
    privacy: Boolean,
    maskMap: Map<String, String>,
    modifier: Modifier = Modifier,
    fontSizeSp: Int = 15,
) {
    val trimmed = rawLabel.trim()
    val shown = if (privacy) {
        maskMap[trimmed] ?: QuotasFormatting.maskLabel(trimmed, true)
    } else if ('@' in trimmed && ' ' !in trimmed) {
        trimmed.lowercase(Locale.ROOT)
    } else {
        trimmed
    }

    val at = if (!privacy) shown.indexOf('@') else -1
    if (at > 0 && at < shown.lastIndex && ' ' !in shown) {
        val local = shown.substring(0, at)
        val domain = shown.substring(at) // "@gmail.com" or "@acme.example" — never truncated!
        Row(modifier, verticalAlignment = Alignment.Bottom) {
            Text(
                local,
                modifier = Modifier.weight(1f, fill = false).alignByBaseline(),
                color = colors.onSurface,
                fontSize = fontSizeSp.sp,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                domain,
                modifier = Modifier.alignByBaseline(),
                color = colors.onSurfaceVariant,
                fontSize = (fontSizeSp - 2).coerceAtLeast(11).sp,
                fontWeight = FontWeight.Normal,
                maxLines = 1,
                softWrap = false,
            )
        }
    } else {
        Text(
            shown.ifBlank { tr("이름 없는 계정", "Unnamed account") },
            modifier = modifier,
            color = colors.onSurface,
            fontSize = fontSizeSp.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/**
 * Bento container drawing its 4dp left brand stripe via `drawBehind` (NEVER `IntrinsicSize.Min`!),
 * so `AnimatedVisibility`, `FlowRow`, and action buttons always measure at full height and clip cleanly to rounded corners.
 */
@Composable
private fun BentoCard(
    stripeColor: Color? = null,
    onClick: (() -> Unit)? = null,
    padding: PaddingValues = PaddingValues(14.dp),
    content: @Composable ColumnScope.() -> Unit,
) {
    val baseMod = Modifier.fillMaxWidth().clip(cardShape)
    val clickableMod = if (onClick != null) baseMod.clickable(onClick = onClick) else baseMod
    Surface(clickableMod, shape = cardShape, color = colors.surface, border = BorderStroke(1.dp, colors.outlineVariant)) {
        Column(
            Modifier
                .fillMaxWidth()
                .drawBehind {
                    if (stripeColor != null) {
                        drawRect(stripeColor, Offset.Zero, Size(4.dp.toPx(), size.height))
                    }
                }
                .padding(start = if (stripeColor != null) 4.dp else 0.dp)
                .padding(padding),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            content = content,
        )
    }
}

@Composable
private fun PillSelect(text: String, selected: Boolean, accent: Color? = null, onClick: () -> Unit) {
    val dark = isSystemInDarkTheme()
    val bg = when {
        selected && accent != null -> accent.copy(alpha = if (dark) 0.22f else 0.14f)
        selected -> if (dark) Color(0xFF282E3D) else colors.secondaryContainer
        else -> Color.Transparent
    }
    val border = when {
        selected && accent != null -> accent.copy(alpha = 0.55f)
        selected -> colors.outline
        else -> colors.outlineVariant.copy(alpha = 0.7f)
    }
    val fg = when {
        selected && accent != null -> accent
        selected -> colors.onSurface
        else -> colors.onSurfaceVariant
    }
    Surface(onClick = onClick, shape = CircleShape, color = bg, border = BorderStroke(1.dp, border)) {
        Row(
            Modifier.height(30.dp).padding(horizontal = 11.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text,
                color = fg,
                style = type.labelMedium.copy(fontFeatureSettings = "tnum"),
                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                maxLines = 1,
            )
        }
    }
}

@Composable
private fun CompactButton(
    label: String,
    onClick: () -> Unit,
    enabled: Boolean = true,
    busy: Boolean = false,
    icon: ImageVector? = null,
    tonal: Boolean = false,
    brandColor: Color? = null,
) {
    val dark = isSystemInDarkTheme()
    val content: @Composable RowScope.() -> Unit = {
        if (busy) {
            CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = LocalContentColor.current)
            Spacer(Modifier.width(6.dp))
        } else if (icon != null) {
            Icon(icon, null, Modifier.size(15.dp))
            Spacer(Modifier.width(5.dp))
        }
        Text(label, style = type.labelMedium, fontWeight = FontWeight.SemiBold, maxLines = 1)
    }
    val pad = PaddingValues(horizontal = 12.dp, vertical = 6.dp)
    val btnShape = RoundedCornerShape(10.dp)
    if (tonal) {
        val container = brandColor?.copy(alpha = if (dark) 0.22f else 0.14f) ?: colors.secondaryContainer
        val fg = if (brandColor != null) (if (dark) Color.White else colors.onSurface) else colors.onSecondaryContainer
        FilledTonalButton(
            onClick = onClick,
            enabled = enabled && !busy,
            modifier = Modifier.defaultMinSize(minHeight = 36.dp),
            shape = btnShape,
            contentPadding = pad,
            colors = ButtonDefaults.filledTonalButtonColors(containerColor = container, contentColor = fg),
            content = content,
        )
    } else {
        OutlinedButton(
            onClick = onClick,
            enabled = enabled && !busy,
            modifier = Modifier.defaultMinSize(minHeight = 36.dp),
            shape = btnShape,
            contentPadding = pad,
            border = BorderStroke(1.dp, colors.outlineVariant),
            content = content,
        )
    }
}

@Composable
fun QuotasScreen(
    ui: QuotasUiState,
    online: Boolean,
    canWrite: Boolean,
    listState: LazyListState = rememberLazyListState(),
    onRefreshAll: () -> Unit,
    onRefreshAccount: (String) -> Unit,
    onStart5h: (accountId: String, windowId: String) -> Unit,
    onActivateAccount: (Provider, String) -> Unit,
    onChangeRange: (String) -> Unit,
    onTogglePrivacy: () -> Unit,
    onToggleMacNotifications: (Boolean) -> Unit,
    onUpdateMobileAlertPrefs: (notifyDone: Boolean, notifyReset: Boolean, keepAlive: Boolean) -> Unit,
    onRequestNotificationPermission: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val quotas = ui.quotas
    val now by produceState(Instant.now()) {
        while (true) {
            value = Instant.now()
            delay(30_000)
        }
    }
    val accounts = quotas?.accounts.orEmpty()
    val byId = remember(accounts) { accounts.associateBy { it.id } }
    val order = remember(quotas?.recommendations, ui.fallbackCookOrder) {
        quotas?.recommendations.orEmpty().ifEmpty {
            ui.fallbackCookOrder.map {
                RemoteBurnRecommendation(
                    rank = it.rank.toInt(),
                    accountId = it.accountId,
                    provider = it.provider,
                    providerName = quotaServiceName(it.provider),
                    label = it.label,
                    tierLabel = it.tierLabel,
                    weeklyRemaining = it.weeklyRemaining,
                    sessionRemaining = it.sessionRemaining,
                    session5hMode = it.session5hMode,
                )
            }
        }.sortedBy { it.rank }
    }
    val ranks = remember(order) { order.associate { it.accountId to it.rank } }
    val legacyActive = remember(ui.fallbackCookOrder) { ui.fallbackCookOrder.filter { it.isActiveLocal }.map { it.accountId }.toSet() }

    val maskMap = remember(accounts, order, quotas?.analytics?.byAccount, quotas?.timeline) {
        val allLabels = buildList {
            accounts.forEach { add(it.label) }
            order.forEach { add(it.label) }
            quotas?.analytics?.byAccount.orEmpty().forEach { add(it.label) }
            quotas?.timeline.orEmpty().forEach { if (it.accountLabel.isNotBlank()) add(it.accountLabel) }
        }
        QuotasFormatting.disambiguatedMaskMap(allLabels)
    }

    val roster = remember(accounts, order) {
        if (accounts.isEmpty()) order.map { it.accountId to it.provider }
        else accounts.sortedWith(compareBy<RemoteAccountCard> { ranks[it.id] ?: Int.MAX_VALUE }.thenByDescending { it.burnScore })
            .map { it.id to it.provider }
    }

    val write = canWrite && online
    var showAlertSheet by rememberSaveable { mutableStateOf(false) }
    var showPaceLegend by rememberSaveable { mutableStateOf(false) }
    var expandedAccountId by rememberSaveable { mutableStateOf<String?>(null) }
    var jumpRequestSeq by rememberSaveable { mutableIntStateOf(0) }
    var focusedAccountFilter by rememberSaveable { mutableStateOf<Provider?>(null) }

    val pagerState = rememberPagerState(initialPage = 0, pageCount = { 4 })
    val scope = rememberCoroutineScope()

    val jumpToAccount: (String) -> Unit = { targetId ->
        focusedAccountFilter = null
        expandedAccountId = targetId
        jumpRequestSeq++
        scope.launch { pagerState.animateScrollToPage(1) }
    }

    val lastSynced = remember(accounts) { accounts.mapNotNull { QuotasFormatting.instant(it.lastSyncedAt) }.maxOrNull() }

    Column(modifier.fillMaxSize().background(colors.background)) {
        // Distinct Underline Sub-Tabs (visually subordinate to the parent SegmentedTabs, saving ~52dp of fixed header!)
        val subTabs = listOf(
            tr("한눈에", "Overview"),
            tr("계정 ${roster.size}", "Accounts ${roster.size}"),
            tr("일정", "Deadlines"),
            tr("본전 달성률", "Value"),
        )
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(Modifier.weight(1f)) {
                subTabs.forEachIndexed { idx, title ->
                    val selected = pagerState.currentPage == idx
                    val indicator = colors.primary
                    Box(
                        Modifier
                            .weight(1f)
                            .clickable { scope.launch { pagerState.animateScrollToPage(idx) } }
                            .drawBehind {
                                if (selected) {
                                    val w = size.width * 0.62f
                                    val x = (size.width - w) / 2f
                                    drawRoundRect(
                                        indicator,
                                        Offset(x, size.height - 2.5.dp.toPx()),
                                        Size(w, 2.5.dp.toPx()),
                                        CornerRadius(2.dp.toPx()),
                                    )
                                }
                            }
                            .padding(vertical = 9.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            title,
                            style = type.labelMedium.copy(fontFeatureSettings = "tnum"),
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                            color = if (selected) colors.onSurface else colors.onSurfaceVariant,
                            maxLines = 1,
                            softWrap = false,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
            // Compact utility icons right inline on the sub-tab bar (zero extra header row!)
            IconButton(onClick = onRefreshAll, enabled = online && !ui.refreshingAll, modifier = Modifier.size(32.dp)) {
                if (ui.refreshingAll) {
                    CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 1.8.dp)
                } else {
                    Icon(Icons.Default.Refresh, tr("전체 새로고침", "Refresh all"), Modifier.size(17.dp), tint = colors.onSurfaceVariant)
                }
            }
            IconButton(onClick = onTogglePrivacy, modifier = Modifier.size(32.dp)) {
                Icon(
                    if (ui.privacy) Icons.Default.VisibilityOff else Icons.Default.Visibility,
                    tr("계정 가리기", "Mask accounts"),
                    Modifier.size(17.dp),
                    tint = if (ui.privacy) colors.primary else colors.onSurfaceVariant,
                )
            }
            IconButton(onClick = { showAlertSheet = true }, modifier = Modifier.size(32.dp)) {
                Icon(
                    Icons.Default.Notifications,
                    tr("알림 설정", "Alert settings"),
                    Modifier.size(17.dp),
                    tint = if (!ui.notificationPermissionGranted) colors.error else colors.onSurfaceVariant,
                )
            }
        }

        if (ui.loading) LinearProgressIndicator(Modifier.fillMaxWidth().height(2.dp))
        HorizontalDivider(color = colors.outlineVariant.copy(alpha = 0.6f))

        ui.error?.let {
            Surface(Modifier.fillMaxWidth(), color = colors.errorContainer.copy(alpha = 0.45f)) {
                Text(
                    if (ui.privacy) tr("쿼터를 불러오지 못했습니다.", "Could not load quotas.") else quotasErrorText(it),
                    Modifier.padding(horizontal = 16.dp, vertical = 6.dp),
                    color = colors.error,
                    style = type.labelSmall,
                )
            }
        }

        HorizontalPager(state = pagerState, modifier = Modifier.weight(1f).fillMaxWidth(), beyondViewportPageCount = 1) { page ->
            when (page) {
                0 -> OverviewPage(
                    ui = ui,
                    order = order,
                    byId = byId,
                    roster = roster,
                    ranks = ranks,
                    legacyActive = legacyActive,
                    maskMap = maskMap,
                    lastSynced = lastSynced,
                    online = online,
                    now = now,
                    write = write,
                    listState = listState,
                    onShowPaceLegend = { showPaceLegend = true },
                    onActivateAccount = onActivateAccount,
                    onJumpToAccount = jumpToAccount,
                    onJumpToDeadlines = { scope.launch { pagerState.animateScrollToPage(2) } },
                    onJumpToAnalytics = { scope.launch { pagerState.animateScrollToPage(3) } },
                )
                1 -> AccountsPage(
                    ui = ui,
                    roster = roster,
                    byId = byId,
                    order = order,
                    ranks = ranks,
                    legacyActive = legacyActive,
                    maskMap = maskMap,
                    now = now,
                    write = write,
                    filter = focusedAccountFilter,
                    onFilterChange = { focusedAccountFilter = it },
                    expandedAccountId = expandedAccountId ?: roster.firstOrNull()?.first,
                    jumpRequestSeq = jumpRequestSeq,
                    onToggleExpand = { id ->
                        val cur = expandedAccountId ?: roster.firstOrNull()?.first
                        expandedAccountId = if (cur == id) "" else id
                    },
                    onShowPaceLegend = { showPaceLegend = true },
                    onRefreshAccount = onRefreshAccount,
                    onStart5h = onStart5h,
                    onActivateAccount = onActivateAccount,
                )
                2 -> DeadlinesPage(
                    quotas = quotas,
                    maskMap = maskMap,
                    now = now,
                    privacy = ui.privacy,
                    onJumpToAccount = jumpToAccount,
                )
                else -> AnalyticsPage(
                    quotas = quotas,
                    ranks = ranks,
                    byId = byId,
                    range = ui.range,
                    privacy = ui.privacy,
                    maskMap = maskMap,
                    onChangeRange = onChangeRange,
                )
            }
        }
    }

    if (showAlertSheet) {
        AlertSettingsDialog(
            ui = ui,
            write = write,
            mac = onToggleMacNotifications,
            prefs = onUpdateMobileAlertPrefs,
            permission = onRequestNotificationPermission,
            close = { showAlertSheet = false },
        )
    }
    if (showPaceLegend) {
        AlertDialog(
            onDismissRequest = { showPaceLegend = false },
            title = { Text(tr("남은 시간 기준선 안내", "Remaining-time pace guide"), fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    tr(
                        "막대 위의 세로 눈금(│)은 리셋까지 남은 시간의 비율입니다.\n\n• 잔여 한도가 눈금보다 왼쪽에 있으면 남은 기간보다 빠르게 소진 중이며, 빗금 구간이 그 차이를 보여줍니다.\n• 잔여 한도가 눈금보다 오른쪽이면 여유 있게 사용 중입니다.",
                        "The vertical tick marks the share of time left until reset.\n\n• If remaining quota is left of the tick, you are burning faster than an even pace (shown by diagonal amber stripes).\n• Right of the tick means you are ahead of pace.",
                    )
                )
            },
            confirmButton = { TextButton({ showPaceLegend = false }) { Text(tr("확인", "Got it")) } },
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Page 0: 한눈에 (Overview)
// ─────────────────────────────────────────────────────────────────────────────

@Composable
private fun OverviewPage(
    ui: QuotasUiState,
    order: List<RemoteBurnRecommendation>,
    byId: Map<String, RemoteAccountCard>,
    roster: List<Pair<String, Provider>>,
    ranks: Map<String, Int>,
    legacyActive: Set<String>,
    maskMap: Map<String, String>,
    lastSynced: Instant?,
    online: Boolean,
    now: Instant,
    write: Boolean,
    listState: LazyListState,
    onShowPaceLegend: () -> Unit,
    onActivateAccount: (Provider, String) -> Unit,
    onJumpToAccount: (String) -> Unit,
    onJumpToDeadlines: () -> Unit,
    onJumpToAnalytics: () -> Unit,
) {
    val quotas = ui.quotas
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        state = listState,
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "overview_hero") {
            SpotlightHeroCard(order, byId, legacyActive, maskMap, lastSynced, online, ui, write, now, onShowPaceLegend, onActivateAccount)
        }

        if (roster.isNotEmpty()) {
            item(key = "overview_roster") {
                BentoCard(padding = PaddingValues(vertical = 12.dp, horizontal = 0.dp)) {
                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = 14.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            tr("연결된 전체 계정 (${roster.size})", "All Connected Accounts (${roster.size})"),
                            style = type.titleSmall,
                            fontWeight = FontWeight.Bold,
                        )
                        Caption(tr("탭하여 상세 제어", "Tap to manage"))
                    }
                    roster.forEachIndexed { idx, (id, provider) ->
                        if (idx > 0) HorizontalDivider(Modifier.padding(start = 14.dp), color = colors.outlineVariant.copy(alpha = 0.55f))
                        val acc = byId[id]
                        val rec = order.firstOrNull { it.accountId == id }
                        CompactAccountRow(
                            provider = provider,
                            rank = ranks[id],
                            rawLabel = acc?.label ?: rec?.label.orEmpty(),
                            tierLabel = QuotasFormatting.tierLabel(acc, rec),
                            isActiveLocal = acc?.isActiveLocal ?: (id in legacyActive),
                            autoRenew = acc?.autoRenew ?: rec?.autoRenew ?: true,
                            renewalDaysLeft = acc?.renewalDaysLeft ?: rec?.renewalDaysLeft,
                            weeklyOnly = acc?.isWeeklyOnly() ?: (rec?.isWeeklyOnly() == true),
                            sessionWindow = acc?.windows?.firstOrNull(::isPrimary5hWindow),
                            weeklyWindow = acc?.windows?.firstOrNull(::isAggregateWeeklyWindow),
                            fallbackSessionPct = rec?.sessionRemaining,
                            fallbackWeeklyPct = rec?.weeklyRemaining,
                            privacy = ui.privacy,
                            maskMap = maskMap,
                            now = now,
                            onClick = { onJumpToAccount(id) },
                        )
                    }
                }
            }
        }

        if (quotas != null) {
            item(key = "overview_pulse") {
                PortfolioPulseGrid(quotas, onJumpToAnalytics)
            }
            item(key = "overview_deadlines_preview") {
                UpcomingDeadlinesPreviewCard(quotas, maskMap, now, ui.privacy, onJumpToDeadlines)
            }
            quotas.analytics?.let { analytics ->
                item(key = "overview_graph_preview") {
                    MiniAnalyticsPreviewCard(analytics, onJumpToAnalytics)
                }
            }
        }
    }
}

@Composable
private fun SpotlightHeroCard(
    order: List<RemoteBurnRecommendation>,
    byId: Map<String, RemoteAccountCard>,
    legacyActive: Set<String>,
    maskMap: Map<String, String>,
    lastSynced: Instant?,
    online: Boolean,
    ui: QuotasUiState,
    write: Boolean,
    now: Instant,
    onShowPaceLegend: () -> Unit,
    activate: (Provider, String) -> Unit,
) {
    val first = order.firstOrNull()
    if (first == null) {
        BentoCard {
            SectionTitle(tr("🔥 지금 1순위 추천", "🔥 Cook First"))
            Caption(if (ui.loading) tr("계정 상태를 분석하는 중…", "Analyzing accounts…") else tr("연결된 계정이 없습니다.", "No accounts connected."))
        }
        return
    }
    val acc = byId[first.accountId]
    val provider = first.provider
    val brand = quotaBrandColor(provider)
    val dark = isSystemInDarkTheme()
    val weekly = acc?.windows?.firstOrNull(::isAggregateWeeklyWindow)
    val session = acc?.windows?.firstOrNull(::isPrimary5hWindow)
    val weeklyOnly = acc?.isWeeklyOnly() ?: first.isWeeklyOnly()
    val remaining = weekly?.remaining() ?: first.weeklyRemaining
    val sessionRem = first.sessionRemaining ?: session?.remaining()
    val pin = weekly?.pin(now)
    val isActive = acc?.isActiveLocal ?: (first.accountId in legacyActive)
    val tierText = QuotasFormatting.tierLabel(acc, first)

    Surface(
        Modifier.fillMaxWidth(),
        shape = cardShape,
        color = colors.surface,
        border = BorderStroke(1.2.dp, lerp(colors.outlineVariant, brand, 0.55f)),
    ) {
        Column {
            Row(
                Modifier.fillMaxWidth().background(brand.copy(alpha = if (dark) 0.14f else 0.09f)).padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(tr("🔥 지금 1순위로 쓸 계정", "🔥 #1 Account to Use Now"), style = type.labelLarge, fontWeight = FontWeight.Bold)
                Spacer(Modifier.weight(1f))
                Caption(
                    if (!online) tr("오프라인", "Offline") else relativeSync(lastSynced, now),
                    color = if (!online) colors.error else colors.onSurfaceVariant,
                    maxLines = 1,
                )
            }
            Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    EmblemWithActiveDot(provider, isActive)
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            AccountDisplayName(acc?.label ?: first.label, ui.privacy, maskMap, Modifier.weight(1f, fill = false), fontSizeSp = 15)
                            if (isActive) StatusTag(tr("Mac 활성", "Mac active"), StatusColors.Done, dot = true)
                        }
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            ProviderTag(provider, fullCodexName = true)
                            if (tierText.isNotBlank()) Caption(tierText, maxLines = 1)
                        }
                    }
                    if (write && acc != null && !acc.isActiveLocal && acc.hasCredentials) {
                        CompactButton(
                            label = tr("Mac 전환", "Switch"),
                            onClick = { activate(provider, acc.id) },
                            enabled = ui.activatingAccountId == null,
                            busy = ui.activatingAccountId == acc.id,
                            tonal = true,
                            brandColor = brand,
                        )
                    }
                }

                // Weekly Hero Metric + clickable Pace Status badge
                Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.SpaceBetween) {
                        Row(verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            TnumText(pct(remaining), Modifier.alignByBaseline(), style = type.headlineMedium, fontWeight = FontWeight.Bold)
                            Text(tr("주간 잔여", "weekly left"), Modifier.alignByBaseline(), color = colors.onSurfaceVariant, style = type.bodySmall)
                        }
                        Box(Modifier.clickable(onClick = onShowPaceLegend)) {
                            PaceStatusBadge(remaining, pin)
                        }
                    }
                    QuotaRail(remaining, pin, brand, 9.dp)
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        weekly?.resetsAt?.let {
                            Caption(tr("리셋 ", "Resets in ") + countdown(it, now) + " · " + humanTime(it, now), maxLines = 1)
                        } ?: Spacer(Modifier.width(1.dp))
                        if (weeklyOnly && provider == Provider.Claude) {
                            No5hCapBadge()
                        } else if (!weeklyOnly && (session != null || sessionRem != null)) {
                            Caption(sessionSummaryText(session, sessionRem, now), maxLines = 1)
                        }
                    }
                }

                // Concise reason tags
                val ending = !first.autoRenew || acc?.autoRenew == false
                val days = acc?.renewalDaysLeft ?: first.renewalDaysLeft
                val bankedCount = maxOf(first.bankedCount, acc?.bankedResets.orEmpty().size)
                if ((days != null && days <= 14) || bankedCount > 0) {
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        if (days != null && days <= (if (ending) 14 else 10)) {
                            val badge = QuotasFormatting.dayBadge(days.coerceAtLeast(0))
                            StatusTag(
                                if (ending) tr("구독 종료 $badge", "Ends $badge") else tr("$badge 재결제", "Renews $badge"),
                                if (ending) Color(0xFFFB7185) else colors.onSurfaceVariant,
                            )
                        }
                        if (bankedCount > 0) {
                            val forfeit = acc?.bankedResets.orEmpty().count { it.cutoffBySubscription }
                            val urgent = (first.earliestBankedExpiryHours ?: Double.MAX_VALUE) <= 120
                            val text = when {
                                forfeit > 0 -> tr("리셋권 ${forfeit}장 종료 시 소멸", "$forfeit resets forfeited at end")
                                urgent -> tr("리셋권 ${bankedCount}장 만료 임박", "$bankedCount resets expiring soon")
                                else -> tr("리셋권 ${bankedCount}장 보유", "$bankedCount banked resets")
                            }
                            StatusTag(text, if (forfeit > 0 || urgent) Color(0xFFFBBF24) else colors.onSurfaceVariant)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CompactAccountRow(
    provider: Provider,
    rank: Int?,
    rawLabel: String,
    tierLabel: String,
    isActiveLocal: Boolean,
    autoRenew: Boolean,
    renewalDaysLeft: Long?,
    weeklyOnly: Boolean,
    sessionWindow: RemoteQuotaWindow?,
    weeklyWindow: RemoteQuotaWindow?,
    fallbackSessionPct: Double?,
    fallbackWeeklyPct: Double?,
    privacy: Boolean,
    maskMap: Map<String, String>,
    now: Instant,
    onClick: () -> Unit,
) {
    val brand = quotaBrandColor(provider)
    val dark = isSystemInDarkTheme()
    val weeklyPct = weeklyWindow?.remaining() ?: fallbackWeeklyPct
    val sessionPct = sessionWindow?.remaining() ?: fallbackSessionPct
    val hasSession = !weeklyOnly && (sessionWindow != null || sessionPct != null)
    val sessionIdle = sessionWindow != null && (sessionPct ?: 0.0) >= 99.0 &&
        QuotasFormatting.instant(sessionWindow.resetsAt)?.isAfter(now) != true

    Row(
        Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .drawBehind { drawRect(brand, Offset.Zero, Size(4.dp.toPx(), size.height)) }
            .padding(start = 14.dp, end = 12.dp, top = 9.dp, bottom = 9.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        EmblemWithActiveDot(provider, isActiveLocal, compact = true)
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                rank?.let {
                    TnumText("#$it", style = type.labelSmall, color = quotaBrandInk(provider, dark), fontWeight = FontWeight.Bold)
                }
                AccountDisplayName(rawLabel, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 14)
            }
            if (weeklyOnly && provider == Provider.Claude) No5hCapBadge()
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                ProviderTag(provider)
                if (tierLabel.isNotBlank()) {
                    Caption(tierLabel, maxLines = 1)
                }
                if (!autoRenew && renewalDaysLeft != null && renewalDaysLeft <= 14) {
                    StatusTag(tr("종료 ${QuotasFormatting.dayBadge(renewalDaysLeft)}", "Ends ${QuotasFormatting.dayBadge(renewalDaysLeft)}"), Color(0xFFFB7185))
                }
            }
        }
        Spacer(Modifier.width(8.dp))
        Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(3.dp)) {
            TnumText(pct(weeklyPct), style = type.titleSmall, fontWeight = FontWeight.Bold)
            MiniDualRails(
                weeklyPct = weeklyPct,
                hasSession = hasSession,
                sessionPct = if (sessionIdle) null else sessionPct,
                sessionIdle = sessionIdle,
                brand = brand,
            )
        }
        Spacer(Modifier.width(4.dp))
        Icon(Icons.Default.ChevronRight, null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
    }
}

@Composable
private fun MiniDualRails(weeklyPct: Double?, hasSession: Boolean, sessionPct: Double?, sessionIdle: Boolean, brand: Color) {
    val track = colors.surfaceContainerHighest
    Column(verticalArrangement = Arrangement.spacedBy(2.dp), horizontalAlignment = Alignment.End) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("7d", fontSize = 9.sp, lineHeight = 10.sp, color = colors.onSurfaceVariant)
            Canvas(Modifier.size(48.dp, 4.dp)) {
                val r = CornerRadius(size.height / 2)
                drawRoundRect(track, Offset.Zero, size, r)
                val w = ((weeklyPct ?: 0.0) / 100.0).coerceIn(0.0, 1.0).toFloat() * size.width
                if (w > 0f) drawRoundRect(brand, Offset.Zero, Size(w, size.height), r)
            }
        }
        if (hasSession) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("5h", fontSize = 9.sp, lineHeight = 10.sp, color = colors.onSurfaceVariant)
                if (sessionIdle) {
                    Text(tr("대기", "idle"), fontSize = 9.sp, lineHeight = 10.sp, color = colors.onSurfaceVariant)
                } else {
                    Canvas(Modifier.size(48.dp, 3.dp)) {
                        val r = CornerRadius(size.height / 2)
                        drawRoundRect(track, Offset.Zero, size, r)
                        val w = ((sessionPct ?: 0.0) / 100.0).coerceIn(0.0, 1.0).toFloat() * size.width
                        if (w > 0f) drawRoundRect(brand.copy(alpha = 0.75f), Offset.Zero, Size(w, size.height), r)
                    }
                }
            }
        }
    }
}

@Composable
private fun PortfolioPulseGrid(quotas: RemoteQuotas, onOpenAnalytics: () -> Unit) {
    val s = quotas.summary
    val monthlyCost = listOfNotNull(
        s.monthlyCostKrw.takeIf { it > 0 }?.let { "₩${number(it, 0)}" },
        s.monthlyCostUsd.takeIf { it > 0 }?.let(::usd),
    ).joinToString(" + ").ifEmpty { "—" }
    val utilization = quotas.monthlyUtilizationPct
    val expiry = when {
        s.expiringBankedResets72h > 0 -> tr("72시간 내 ${s.expiringBankedResets72h}장 만료", "${s.expiringBankedResets72h} within 72h")
        s.expiringBankedResets7d > 0 -> tr("7일 내 ${s.expiringBankedResets7d}장 만료", "${s.expiringBankedResets7d} within 7d")
        else -> tr("임박 만료 없음", "None expiring soon")
    }
    val soon = s.endingSubscriptions7d > 0
    val ends = if (soon) s.endingSubscriptions7d else s.endingSubscriptions14d
    val days = if (soon) 7 else 14

    Surface(shape = cardShape, color = colors.surface, border = BorderStroke(1.dp, colors.outlineVariant)) {
        Column {
            Row(Modifier.height(IntrinsicSize.Min)) {
                val monthLabel = if (utilization != null) tr("본전 달성률 (30일)", "30d Value ROI") else tr("월 구독료", "Monthly cost")
                val measuredBaseCost = remember(utilization, quotas.monthlyUtilizedUsd, monthlyCost) {
                    val u = utilization
                    val used = quotas.monthlyUtilizedUsd
                    if (u != null && u > 0.5 && used != null && used > 0.0) usd(used / (u / 100.0)) else monthlyCost
                }
                PulseCell(
                    label = monthLabel,
                    value = if (utilization != null) pct(utilization) else monthlyCost,
                    detail = quotas.monthlyUtilizedUsd?.let { tr("${measuredBaseCost} 중 ${usd(it)} 활용", "${usd(it)} of $measuredBaseCost") }
                        ?: tr("플랜 ${s.totalAccounts}개", "${s.totalAccounts} plans"),
                    trailingArrow = true,
                    modifier = Modifier.weight(1f).fillMaxHeight().clickable(onClick = onOpenAnalytics),
                )
                VerticalDivider(color = colors.outlineVariant)
                PulseCell(
                    label = tr("리셋 전 남은 가치", "Available value"),
                    value = usd(s.totalAvailableValueUsd),
                    detail = tr("추정 잔여 ${QuotasFormatting.tokens(s.totalAvailableTokens)}", "${QuotasFormatting.tokens(s.totalAvailableTokens)} est."),
                    modifier = Modifier.weight(1f).fillMaxHeight(),
                )
            }
            HorizontalDivider(color = colors.outlineVariant)
            Row(Modifier.height(IntrinsicSize.Min)) {
                PulseCell(
                    label = tr("보유 리셋권", "Banked resets"),
                    value = tr("${s.totalBankedResets}장", "${s.totalBankedResets}"),
                    detail = expiry,
                    modifier = Modifier.weight(1f).fillMaxHeight(),
                    urgent = s.expiringBankedResets72h > 0 || s.expiringBankedResets7d > 0,
                )
                VerticalDivider(color = colors.outlineVariant)
                Column(Modifier.weight(1f).fillMaxHeight().padding(12.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Box(Modifier.height(18.dp), contentAlignment = Alignment.CenterStart) {
                        Caption(tr("구독 종료 · 재결제", "Ending · Renewals"), maxLines = 1)
                    }
                    TnumText("$ends / ${s.upcomingRenewals7d}", style = type.titleLarge, fontWeight = FontWeight.Bold)
                    val endDetail = buildAnnotatedString {
                        withStyle(SpanStyle(color = if (ends > 0) Color(0xFFFB7185) else colors.onSurfaceVariant)) {
                            append(tr("${days}일 내 종료 $ends", "$ends end in ${days}d"))
                        }
                        withStyle(SpanStyle(color = colors.onSurfaceVariant)) {
                            append(tr(" · 7일 내 갱신 ${s.upcomingRenewals7d}", " · ${s.upcomingRenewals7d} renew"))
                        }
                    }
                    Text(endDetail, style = type.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable
private fun PulseCell(
    label: String,
    value: String,
    detail: String,
    modifier: Modifier,
    urgent: Boolean = false,
    trailingArrow: Boolean = false,
) {
    Column(modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Row(Modifier.fillMaxWidth().height(18.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            Caption(label, maxLines = 1)
            if (trailingArrow) Icon(Icons.Default.ChevronRight, null, Modifier.size(14.dp), tint = colors.onSurfaceVariant)
        }
        TnumText(value, style = type.titleLarge, fontWeight = FontWeight.Bold)
        Caption(detail, if (urgent) Color(0xFFFB7185) else colors.onSurfaceVariant, maxLines = 1)
    }
}

@Composable
private fun UpcomingDeadlinesPreviewCard(
    quotas: RemoteQuotas,
    maskMap: Map<String, String>,
    now: Instant,
    privacy: Boolean,
    onOpenDeadlines: () -> Unit,
) {
    val accounts = remember(quotas.accounts) { quotas.accounts.associateBy { it.id } }
    val upcoming = remember(quotas.timeline, accounts, now) {
        deadlines(quotas.timeline, now, 14)
            .filter { accounts[it.event.accountId]?.enabled != false }
            .take(3)
    }
    BentoCard(onClick = onOpenDeadlines) {
        SectionTitle(tr("다가오는 주요 일정", "Upcoming Deadlines")) {
            Text(tr("전체 일정 ›", "All ›"), style = type.labelMedium, color = colors.primary, fontWeight = FontWeight.SemiBold)
        }
        if (upcoming.isEmpty()) {
            Caption(tr("14일 이내 예정된 주요 마감 일정이 없습니다.", "No deadlines within the next 14 days."))
        } else {
            upcoming.forEach { d ->
                val acc = accounts[d.event.accountId]
                val prov = acc?.provider ?: d.event.provider
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(eventGlyph(d.event.kind), color = markerColor(d.event.kind), fontSize = 12.sp, fontWeight = FontWeight.Bold)
                    Text(eventLabel(d.event.kind), style = type.labelMedium, fontWeight = FontWeight.SemiBold)
                    if (prov != null) ProviderTag(prov)
                    AccountDisplayName(
                        acc?.label ?: d.event.accountLabel,
                        privacy,
                        maskMap,
                        Modifier.weight(1f),
                        fontSizeSp = 13,
                    )
                    StatusTag(QuotasFormatting.dayBadge(d.day), markerColor(d.event.kind))
                }
            }
        }
    }
}

@Composable
private fun MiniAnalyticsPreviewCard(analytics: RemoteUsageAnalytics, onOpenAnalytics: () -> Unit) {
    val buckets = analytics.chartBuckets
    BentoCard(onClick = onOpenAnalytics) {
        SectionTitle(tr("본전 달성률 & 사용량 추이", "Value ROI & Usage")) {
            Text(tr("상세 그래프 ›", "Graph ›"), style = type.labelMedium, color = colors.primary, fontWeight = FontWeight.SemiBold)
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                TnumText(
                    analytics.overallUtilizationPct?.let { tr("본전 달성률 ${pct(it)}", "${pct(it)} ROI") } ?: tr("측정 중", "Measuring"),
                    style = type.titleMedium,
                    fontWeight = FontWeight.Bold,
                )
                Caption(
                    tr("API 환산 ${usd(analytics.apiEquivalentUsd30d)} · ${tok(analytics.totalTokens30d)}", "API eq. ${usd(analytics.apiEquivalentUsd30d)} · ${tok(analytics.totalTokens30d)}"),
                    maxLines = 1,
                )
            }
            if (buckets.isNotEmpty()) {
                val peak = buckets.maxOf { it.apiUsd }.coerceAtLeast(0.01)
                val barColor = Color(0xFF10A37F)
                val track = colors.surfaceContainerHighest
                Canvas(Modifier.size(120.dp, 34.dp)) {
                    val tail = buckets.takeLast(14)
                    val step = size.width / tail.size
                    tail.forEachIndexed { i, b ->
                        val h = ((b.apiUsd / peak).coerceIn(0.0, 1.0) * size.height).toFloat().coerceAtLeast(2.dp.toPx())
                        drawRoundRect(
                            if (b.apiUsd <= 0.0) track else barColor.copy(alpha = if (i == tail.lastIndex) 1f else 0.55f),
                            Offset(i * step + step * 0.12f, size.height - h),
                            Size(step * 0.72f, h),
                            CornerRadius(2.dp.toPx()),
                        )
                    }
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Page 1: 계정 (Accounts — Filter Row Always Visible + Crisp Accordion Cards)
// ─────────────────────────────────────────────────────────────────────────────

@Composable
private fun AccountsPage(
    ui: QuotasUiState,
    roster: List<Pair<String, Provider>>,
    byId: Map<String, RemoteAccountCard>,
    order: List<RemoteBurnRecommendation>,
    ranks: Map<String, Int>,
    legacyActive: Set<String>,
    maskMap: Map<String, String>,
    now: Instant,
    write: Boolean,
    filter: Provider?,
    onFilterChange: (Provider?) -> Unit,
    expandedAccountId: String?,
    jumpRequestSeq: Int,
    onToggleExpand: (String) -> Unit,
    onShowPaceLegend: () -> Unit,
    onRefreshAccount: (String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onActivateAccount: (Provider, String) -> Unit,
) {
    var byService by rememberSaveable { mutableStateOf(false) }
    val dark = isSystemInDarkTheme()
    val visible = remember(roster, filter, byService) {
        val filtered = roster.filter { filter == null || it.second == filter }
        if (byService) filtered.sortedBy { it.second.ordinal } else filtered
    }
    val accountsListState = rememberLazyListState()
    var handledJumpSeq by rememberSaveable { mutableIntStateOf(0) }

    // Scroll ONLY when the user explicitly tapped an account on Overview/Deadlines, keeping item 0 (filter row) visible when idx == 0!
    LaunchedEffect(jumpRequestSeq) {
        if (jumpRequestSeq == handledJumpSeq) return@LaunchedEffect
        val id = expandedAccountId?.takeIf { it.isNotEmpty() } ?: return@LaunchedEffect
        val idx = visible.indexOfFirst { it.first == id }
        handledJumpSeq = jumpRequestSeq
        if (idx <= 0) accountsListState.animateScrollToItem(0)
        else accountsListState.animateScrollToItem(idx + 1)
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        state = accountsListState,
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "accounts_controls") {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PillSelect(tr("전체", "All") + " ${roster.size}", filter == null) { onFilterChange(null) }
                    Provider.entries.forEach { p ->
                        val cnt = roster.count { it.second == p }
                        PillSelect("${quotaServiceName(p)} $cnt", filter == p, quotaBrandInk(p, dark)) {
                            onFilterChange(if (filter == p) null else p)
                        }
                    }
                }
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PillSelect(tr("우선순위순", "Priority"), !byService) { byService = false }
                    PillSelect(tr("서비스별", "By service"), byService) { byService = true }
                    Spacer(Modifier.weight(1f))
                    TextButton(onClick = onShowPaceLegend, contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp)) {
                        Icon(Icons.AutoMirrored.Filled.HelpOutline, null, Modifier.size(15.dp))
                        Spacer(Modifier.width(4.dp))
                        Text(tr("기준선이란?", "Pace guide"), style = type.labelMedium)
                    }
                }
                if (visible.isEmpty()) Caption(tr("선택한 서비스에 연결된 계정이 없습니다.", "No accounts for this service."))
            }
        }

        items(visible, key = { "acc_card_${it.first}" }) { (id, _) ->
            val acc = byId[id]
            val expanded = expandedAccountId == id
            if (acc == null) {
                order.firstOrNull { it.accountId == id }?.let { rec ->
                    BentoCard(stripeColor = quotaBrandColor(rec.provider)) {
                        AccountCardHeader(rec.provider, rec.rank, rec.label, rec.tierLabel, ui.privacy, maskMap, id in legacyActive, expanded = false)
                        if (rec.provider == Provider.Claude && rec.isWeeklyOnly()) No5hCapBadge()
                        TnumText(formatRecommendationFallbackQuota(rec, stringResource(R.string.quota_weekly_only)))
                    }
                }
            } else {
                AccountAccordionCard(
                    acc = acc,
                    rank = ranks[id],
                    expanded = expanded,
                    onToggleExpand = { onToggleExpand(id) },
                    ui = ui,
                    maskMap = maskMap,
                    now = now,
                    write = write,
                    onRefresh = onRefreshAccount,
                    onStart5h = onStart5h,
                    onActivate = onActivateAccount,
                )
            }
        }
    }
}

@Composable
private fun No5hCapBadge() {
    StatusTag(stringResource(R.string.quota_no_5h_cap), quotaBrandInk(Provider.Claude, isSystemInDarkTheme()))
}

@Composable
private fun PerksBadge(perks: List<RemotePerk>, tierLabel: String) {
    var open by rememberSaveable { mutableStateOf(false) }
    val tone = Color(0xFF34D399)
    val description = stringResource(R.string.quota_perks_open)
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = tone.copy(alpha = 0.11f),
        border = BorderStroke(1.dp, tone.copy(alpha = 0.34f)),
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .clickable(role = Role.Button) { open = true }
            .semantics { contentDescription = description },
    ) {
        Row(
            Modifier.heightIn(min = 20.dp).padding(horizontal = 7.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Icon(Icons.Default.CardGiftcard, contentDescription = null, tint = tone, modifier = Modifier.size(11.dp))
            Text(
                stringResource(R.string.quota_perks_badge, perks.size),
                color = tone, fontSize = 11.sp, lineHeight = 14.sp, fontWeight = FontWeight.SemiBold, maxLines = 1,
            )
        }
    }
    if (open) PerksDialog(perks, tierLabel) { open = false }
}

@Composable
private fun PerksDialog(perks: List<RemotePerk>, tierLabel: String, close: () -> Unit) {
    AlertDialog(
        onDismissRequest = close,
        title = {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(stringResource(R.string.quota_perks_title), fontWeight = FontWeight.Bold)
                if (tierLabel.isNotBlank()) Caption(tierLabel)
            }
        },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                perks.forEachIndexed { index, perk ->
                    if (index > 0) HorizontalDivider(color = colors.outlineVariant.copy(alpha = 0.6f))
                    PerkRow(perk)
                }
                Caption(stringResource(R.string.quota_perks_read_only))
            }
        },
        confirmButton = { TextButton(close) { Text(stringResource(R.string.quota_perks_close)) } },
    )
}

@Composable
private fun PerkRow(perk: RemotePerk) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(perk.title.ifBlank { perk.id }, style = type.titleSmall, fontWeight = FontWeight.SemiBold)
        if (perk.summary.isNotBlank()) Text(perk.summary, style = type.bodySmall, color = colors.onSurfaceVariant)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            when {
                perk.requiresClaim && perk.claimed -> StatusTag(stringResource(R.string.quota_perk_claimed), Color(0xFF34D399))
                perk.requiresClaim -> StatusTag(stringResource(R.string.quota_perk_claim_needed), Color(0xFFFBBF24), dot = true)
                else -> StatusTag(stringResource(R.string.quota_perk_auto), colors.onSurfaceVariant)
            }
            if (perk.resetsMonthly) StatusTag(stringResource(R.string.quota_perk_resets_monthly), colors.onSurfaceVariant)
            if (perk.availability == "caveat") StatusTag(stringResource(R.string.quota_perk_caveat), colors.onSurfaceVariant)
            perk.estimatedMonthlyUsd?.takeIf { it > 0 }?.let {
                StatusTag(stringResource(R.string.quota_perk_est_monthly, usd(it)), colors.onSurfaceVariant)
            }
        }
    }
}

@Composable
private fun AccountCardHeader(
    provider: Provider,
    rank: Int?,
    rawLabel: String,
    tierLabel: String,
    privacy: Boolean,
    maskMap: Map<String, String>,
    active: Boolean,
    expanded: Boolean,
) {
    val dark = isSystemInDarkTheme()
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        EmblemWithActiveDot(provider, active)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                rank?.let {
                    TnumText("#$it", style = type.labelMedium, color = quotaBrandInk(provider, dark), fontWeight = FontWeight.Bold)
                }
                AccountDisplayName(rawLabel, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 15)
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                ProviderTag(provider, fullCodexName = true)
                if (tierLabel.isNotBlank()) Caption(tierLabel, maxLines = 1)
                if (active) StatusTag(tr("Mac 활성", "Mac active"), StatusColors.Done)
            }
        }
        Icon(
            if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
            contentDescription = if (expanded) tr("접기", "Collapse") else tr("펼치기", "Expand"),
            tint = colors.onSurfaceVariant,
            modifier = Modifier.size(20.dp),
        )
    }
}

@Composable
private fun AccountAccordionCard(
    acc: RemoteAccountCard,
    rank: Int?,
    expanded: Boolean,
    onToggleExpand: () -> Unit,
    ui: QuotasUiState,
    maskMap: Map<String, String>,
    now: Instant,
    write: Boolean,
    onRefresh: (String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onActivate: (Provider, String) -> Unit,
) {
    var showExtraWindows by rememberSaveable(acc.id) { mutableStateOf(false) }
    var showBankedList by rememberSaveable(acc.id) { mutableStateOf(false) }

    val brand = quotaBrandColor(acc.provider)
    val weeklyOnly = acc.isWeeklyOnly()
    val session = acc.windows.firstOrNull(::isPrimary5hWindow)
    val weekly = acc.windows.firstOrNull(::isAggregateWeeklyWindow)
    val extra = acc.windows.filter { it !== session && it !== weekly }
    val estimate = acc.tokenEstimate
    val pace = estimate.burnPace

    BentoCard(stripeColor = brand, onClick = onToggleExpand) {
        AccountCardHeader(
            provider = acc.provider,
            rank = rank,
            rawLabel = acc.label,
            tierLabel = acc.tierLabel,
            privacy = ui.privacy,
            maskMap = maskMap,
            active = acc.isActiveLocal,
            expanded = expanded,
        )

        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (weeklyOnly && acc.provider == Provider.Claude) No5hCapBadge()
            val renewText = (if (acc.autoRenew) tr("자동 갱신", "Auto-renews") else tr("구독 종료", "Ends")) +
                acc.renewalDaysLeft?.let { " ${QuotasFormatting.dayBadge(it)}" }.orEmpty()
            StatusTag(renewText, if (acc.autoRenew) colors.onSurfaceVariant else Color(0xFFFB7185))

            acc.extraCreditsBalance?.takeIf { it > 0 }?.let { bal ->
                val credit = if (acc.provider == Provider.Claude) usd(bal) else number(bal, 0)
                StatusTag((if (acc.extraCreditsIsPrepaid) tr("선불 ", "Prepaid ") else tr("크레딧 ", "Credits ")) + credit, colors.onSurfaceVariant)
            }
            acc.manualPromoCreditsUsd?.takeIf { it > 0 }?.let {
                StatusTag(tr("프로모션 ${usd(it)}", "Promo ${usd(it)}"), colors.onSurfaceVariant)
            }
            acc.perks?.takeIf { it.isNotEmpty() }?.let { PerksBadge(it, acc.tierLabel) }
            if (acc.bankedResets.isNotEmpty() && !expanded) {
                StatusTag(tr("리셋권 ${acc.bankedResets.size}장", "${acc.bankedResets.size} resets"), colors.onSurfaceVariant)
            }
            if (acc.syncFailed) StatusTag(tr("동기화 실패", "Sync failed"), colors.error)
        }

        if (!weeklyOnly && session != null) {
            WindowRail(session, sessionSummaryText(session, session.remaining(), now, includePct = false), now, brand, 6.dp)
        }
        weekly?.let { WindowRail(it, tr("7일 주간 한도", "7d weekly quota"), now, brand, 8.dp) }
        if (acc.windows.isEmpty()) Caption(tr("아직 한도 창 데이터가 없습니다.", "No quota windows reported yet."))

        AnimatedVisibility(visible = expanded) {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp), modifier = Modifier.padding(top = 4.dp)) {
                HorizontalDivider(color = colors.outlineVariant.copy(alpha = 0.6f))

                if (weeklyOnly && acc.provider == Provider.Claude) Caption(stringResource(R.string.quota_no_5h_cap_detail))

                // Consistent remaining value + pace target based on actual days remaining until weekly reset!
                val daysLeft = weekly?.resetsAt?.let { QuotasFormatting.instant(it) }
                    ?.let { (Duration.between(now, it).toMinutes().toDouble() / 1440.0).coerceAtLeast(0.25) }
                val weeklyValUsd = estimate.remainingWeeklyValueUsd ?: estimate.totalAvailableValueUsd
                val weeklyValTok = estimate.remainingWeeklyTokens ?: estimate.totalAvailableTokens
                val consistentDailyUsd = if (daysLeft != null && weeklyValUsd != null) {
                    weeklyValUsd / daysLeft
                } else {
                    estimate.burnPlan?.pressureUsdPerDay ?: estimate.dailyBurnTargetUsd
                }
                val consistentDailyTok = if (daysLeft != null && weeklyValTok != null) {
                    (weeklyValTok.toDouble() / daysLeft).roundToLong().coerceAtLeast(0L).toULong()
                } else {
                    pace?.requiredDailyTokens
                }

                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Caption(tr("리셋 전 남은 추정 가치", "Estimated value left"))
                        TnumText(valueSummary(estimate.totalAvailableValueUsd, estimate.totalAvailableTokens), style = type.titleMedium, fontWeight = FontWeight.Bold)
                        Caption(
                            tr("일일 권장 소진 ", "Daily target ") + valueSummary(consistentDailyUsd, consistentDailyTok),
                            maxLines = 1,
                        )
                    }
                    if (pace != null && pace.dailyHistory.isNotEmpty()) {
                        val reportDate = (QuotasFormatting.instant(ui.quotas?.generatedAt) ?: now).atZone(ZoneOffset.UTC).toLocalDate()
                        BurnSparkline(pace.dailyHistory, reportDate, brand)
                    }
                }

                if (extra.isNotEmpty()) {
                    TextButton(onClick = { showExtraWindows = !showExtraWindows }, contentPadding = PaddingValues(0.dp)) {
                        Text(
                            if (showExtraWindows) tr("추가 한도 접기", "Hide extra windows")
                            else tr("추가 한도 ${extra.size}개 보기", "Show ${extra.size} extra windows"),
                            style = type.labelMedium,
                        )
                    }
                    if (showExtraWindows) {
                        extra.forEach { WindowRail(it, it.label, now, brand, 5.dp) }
                    }
                }

                // Lightweight, clean 1-line Banked Resets toggle
                if (acc.bankedResets.isNotEmpty()) {
                    val sortedResets = remember(acc.bankedResets) {
                        acc.bankedResets.sortedBy { QuotasFormatting.instant(it.effectiveExpiresAt ?: it.expiresAt) ?: Instant.MAX }
                    }
                    val earliest = sortedResets.firstOrNull()?.let { QuotasFormatting.instant(it.effectiveExpiresAt ?: it.expiresAt) }
                    val earliestBadge = earliest?.let {
                        " · " + tr("최단 만료 ", "Earliest ") + QuotasFormatting.dayBadge(QuotasFormatting.calendarDays(now, it, ZoneId.systemDefault()))
                    }.orEmpty()

                    Row(
                        Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { showBankedList = !showBankedList }
                            .padding(vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            tr("보유 리셋권 ${acc.bankedResets.size}장", "Banked resets (${acc.bankedResets.size})") + earliestBadge,
                            style = type.labelMedium,
                            color = colors.onSurfaceVariant,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Icon(if (showBankedList) Icons.Default.ExpandLess else Icons.Default.ExpandMore, null, Modifier.size(16.dp), tint = colors.onSurfaceVariant)
                    }
                    if (showBankedList) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            sortedResets.forEach { reset ->
                                Surface(shape = RoundedCornerShape(8.dp), color = colors.surfaceContainerLow, border = BorderStroke(1.dp, colors.outlineVariant)) {
                                    Column(Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                        Text(reset.label, style = type.labelLarge, fontWeight = FontWeight.SemiBold)
                                        Caption(tr("유효 만료: ", "Expires: ") + humanTime(reset.effectiveExpiresAt ?: reset.expiresAt, now))
                                        policyText(if (reset.cutoffBySubscription) "forfeit_on_cancel" else reset.survivalPolicy)?.let { Caption(it) }
                                    }
                                }
                            }
                        }
                    }
                }

                // Full-height Crisp Action Row
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (!acc.isActiveLocal && acc.hasCredentials) {
                        CompactButton(
                            label = tr("Mac에서 전환", "Switch on Mac"),
                            onClick = { onActivate(acc.provider, acc.id) },
                            enabled = write && ui.activatingAccountId == null,
                            busy = ui.activatingAccountId == acc.id,
                            tonal = true,
                            brandColor = brand,
                        )
                    }
                    val winId = acc.startableWindowIds.firstOrNull()
                    if (!weeklyOnly && winId != null) {
                        CompactButton(
                            label = tr("5h 타이머 시동", "Start 5h"),
                            onClick = { onStart5h(acc.id, winId) },
                            enabled = write && ui.starting5hKey == null,
                            busy = ui.starting5hKey == "${acc.id}:$winId",
                            tonal = true,
                        )
                    }
                    CompactButton(
                        label = tr("새로고침", "Refresh"),
                        onClick = { onRefresh(acc.id) },
                        enabled = write && !ui.refreshingAll,
                        busy = acc.id in ui.refreshingAccountIds,
                        icon = Icons.Default.Refresh,
                    )
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Quota Rails & Sparkline
// ─────────────────────────────────────────────────────────────────────────────

@Composable
private fun PaceStatusBadge(remaining: Double?, pin: Int?) {
    if (remaining == null || pin == null) return
    val diff = remaining.roundToInt() - pin
    if (diff < -2) {
        StatusTag(tr("기준보다 ${-diff}%p 빠름 ⓘ", "${-diff}%p faster ⓘ"), Color(0xFFF59E0B))
    } else {
        StatusTag(tr("페이스 여유 ⓘ", "On pace ⓘ"), Color(0xFF10B981))
    }
}

@Composable
private fun QuotaRail(remaining: Double?, pin: Int?, color: Color, thickness: Dp) {
    val track = colors.surfaceContainerHighest
    val ink = colors.onSurface
    val pinDesc = pin?.let { tr("남은 시간 기준선 $it%", "Time remaining pin $it%") }
    Canvas(
        Modifier.fillMaxWidth().height(thickness + if (pin != null) 6.dp else 0.dp).clipToBounds()
            .semantics { if (pinDesc != null) contentDescription = pinDesc }
    ) {
        val h = thickness.toPx()
        val y = (size.height - h) / 2f
        val radius = CornerRadius(h / 2f)
        val fill = ((remaining ?: 0.0) / 100.0).coerceIn(0.0, 1.0).toFloat() * size.width

        drawRoundRect(track, Offset(0f, y), Size(size.width, h), radius)

        if (pin != null && remaining != null) {
            val pinX = pin / 100f * size.width
            if (pinX > fill + 1f) {
                val amber = Color(0xFFF59E0B)
                drawRect(amber.copy(alpha = 0.16f), Offset(fill, y), Size(pinX - fill, h))
                clipRect(left = fill, top = y, right = pinX, bottom = y + h) {
                    val step = 6.dp.toPx()
                    var sx = fill - h
                    while (sx < pinX + h) {
                        drawLine(
                            amber.copy(alpha = 0.42f),
                            Offset(sx, y + h),
                            Offset(sx + h, y),
                            strokeWidth = 1.5.dp.toPx(),
                        )
                        sx += step
                    }
                }
            }
        }

        if (fill > 0f) {
            drawRoundRect(color, Offset(0f, y), Size(fill, h), radius)
        }

        if (pin != null) {
            val pad = 2.dp.toPx()
            val lo = pad.coerceAtMost(size.width * 0.5f)
            val hi = (size.width - pad).coerceAtLeast(lo)
            val x = (pin / 100f * size.width).coerceIn(lo, hi)
            drawLine(ink.copy(alpha = 0.85f), Offset(x, 0f), Offset(x, size.height), strokeWidth = 2.dp.toPx(), cap = StrokeCap.Round)
            drawCircle(ink, radius = 2.2.dp.toPx(), center = Offset(x, 2.2.dp.toPx()))
        }
    }
}

@Composable
private fun WindowRail(window: RemoteQuotaWindow, label: String, now: Instant, brand: Color, thickness: Dp) {
    val remaining = window.remaining()
    val pin = window.pin(now)
    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            Text(label, style = type.labelMedium, fontWeight = FontWeight.Medium)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (pin != null && remaining != null && remaining.roundToInt() < pin - 4) {
                    Text(
                        tr("기준 $pin%", "pin $pin%"),
                        fontSize = 10.sp,
                        color = Color(0xFFF59E0B),
                        fontWeight = FontWeight.Medium,
                    )
                }
                TnumText(tr("${pct(remaining)} 남음", "${pct(remaining)} left"), style = type.labelMedium)
            }
        }
        QuotaRail(remaining, pin, brand, thickness)
        window.resetsAt?.let {
            Caption(tr("리셋 ", "Resets in ") + countdown(it, now) + " · " + humanTime(it, now), maxLines = 1)
        }
    }
}

@Composable
private fun BurnSparkline(history: List<RemoteDailyTokenBucket>, through: LocalDate, brand: Color) {
    val days = remember(history, through) { QuotasFormatting.sevenDayHistory(history, through) }
    val total7d = days.fold(0uL) { acc, d -> acc + d.tokens }
    val max = days.maxOf { it.tokens }.toDouble().coerceAtLeast(1.0)
    val ink = colors.onSurface
    val muted = colors.onSurfaceVariant.copy(alpha = 0.35f)
    Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(3.dp)) {
        Canvas(Modifier.size(92.dp, 30.dp)) {
            val slot = size.width / 7f
            val barW = slot * 0.66f
            days.forEachIndexed { i, bucket ->
                val cx = (i + 0.5f) * slot
                if (bucket.tokens == 0uL) {
                    drawCircle(muted, radius = 1.6.dp.toPx(), center = Offset(cx, size.height - 2.dp.toPx()))
                } else {
                    val h = (bucket.tokens.toDouble() / max * (size.height - 3.dp.toPx())).toFloat().coerceAtLeast(4.dp.toPx())
                    val topLeft = Offset(cx - barW / 2f, size.height - h)
                    val barSize = Size(barW, h)
                    val r = CornerRadius(2.dp.toPx())
                    drawRoundRect(brand.copy(alpha = if (i == 6) 0.95f else 0.55f), topLeft, barSize, r)
                    if (i == 6) {
                        drawRoundRect(ink.copy(alpha = 0.7f), topLeft, barSize, r, style = Stroke(width = 1.dp.toPx()))
                    }
                }
            }
        }
        Caption(tr("7일 합계 ${QuotasFormatting.tokens(total7d)}", "7d ${QuotasFormatting.tokens(total7d)}"), maxLines = 1)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Page 2: 일정 (Deadlines & Reset Timeline — Full-Width Domains + Non-Overlapping Markers)
// ─────────────────────────────────────────────────────────────────────────────

private data class Deadline(val event: RemoteTimelineEvent, val time: Instant, val day: Long, val position: Float) {
    val guide get() = event.accountId == null || event.kind == "global_reset" || event.kind == "promo_expiry"
}

private fun deadlines(events: List<RemoteTimelineEvent>, now: Instant, horizon: Int): List<Deadline> {
    val zone = ZoneId.systemDefault()
    val end = now.atZone(zone).plusDays(horizon.toLong()).toInstant()
    val span = Duration.between(now, end).seconds.toFloat().coerceAtLeast(1f)
    return events.mapNotNull { event ->
        val at = QuotasFormatting.instant(event.at, zone) ?: return@mapNotNull null
        val day = QuotasFormatting.calendarDays(now, at, zone)
        if (at > end || (at < now && !(day == 0L && event.at.length == 10))) return@mapNotNull null
        Deadline(event, at, day, (Duration.between(now, at).seconds / span).coerceIn(0f, 1f))
    }.sortedBy { it.time }
}

@Composable
private fun markerColor(kind: String): Color = when (kind) {
    "global_reset", "subscription_end" -> Color(0xFFFB7185)
    "banked_expiry", "credit_expiry", "promo_expiry" -> Color(0xFFFBBF24)
    "renewal" -> Color(0xFFA78BFA)
    "weekly_reset", "final_cycle" -> colors.onSurface.copy(alpha = 0.88f)
    else -> colors.onSurfaceVariant
}

private fun eventGlyph(kind: String): String = when (kind) {
    "global_reset", "subscription_end" -> "■"
    "banked_expiry", "credit_expiry", "promo_expiry" -> "◆"
    "renewal" -> "●"
    else -> "○"
}

private fun markerPriority(kind: String): Int = when (kind) {
    "weekly_reset", "final_cycle" -> 0
    "renewal" -> 1
    "banked_expiry", "credit_expiry", "promo_expiry" -> 2
    "subscription_end", "global_reset" -> 3 // Always drawn on top!
    else -> 1
}

@Composable
private fun DeadlinesPage(
    quotas: RemoteQuotas?,
    maskMap: Map<String, String>,
    now: Instant,
    privacy: Boolean,
    onJumpToAccount: (String) -> Unit,
) {
    var horizon by rememberSaveable { mutableIntStateOf(14) }
    var byDate by rememberSaveable { mutableStateOf(false) }
    var selectedLaneKey by rememberSaveable { mutableStateOf<String?>(null) }
    var showFullAgenda by rememberSaveable { mutableStateOf(false) }

    if (quotas == null) {
        Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
            Caption(tr("일정을 불러오는 중…", "Loading deadlines…"))
        }
        return
    }

    val accounts = remember(quotas.accounts) { quotas.accounts.associateBy { it.id } }
    val events = remember(quotas.timeline, accounts, now, horizon) {
        deadlines(quotas.timeline, now, horizon).filter { accounts[it.event.accountId]?.enabled != false }
    }
    val guides = events.filter { it.guide }
    val lanes = events.filterNot { it.guide }.groupBy { it.event.accountId }
    val sorted = if (byDate) {
        lanes.entries.sortedBy { it.value.first().time }
    } else {
        lanes.entries.sortedWith(
            compareByDescending<Map.Entry<String?, List<Deadline>>> { accounts[it.key]?.burnScore ?: 0.0 }
                .thenByDescending { accounts[it.key]?.tokenEstimate?.burnPlan?.pressureUsdPerDay ?: 0.0 }
                .thenBy { it.value.first().time }
        )
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "deadlines_controls") {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        listOf(7, 14, 30).forEach { d ->
                            PillSelect(tr("${d}일", "${d}d"), horizon == d) { horizon = d }
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        PillSelect(tr("소진 우선", "Burn priority"), !byDate) { byDate = false }
                        PillSelect(tr("마감일 순", "By date"), byDate) { byDate = true }
                    }
                }
                FlowRow(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    LegendItem("○", tr("주간 리셋", "Weekly reset"), markerColor("weekly_reset"))
                    LegendItem("◆", tr("리셋권·크레딧 만료", "Expiry"), markerColor("banked_expiry"))
                    LegendItem("■", tr("구독 종료", "Ends"), markerColor("subscription_end"))
                    LegendItem("●", tr("재결제", "Renewal"), markerColor("renewal"))
                }
                // Shared axis ruler shown ONCE above all lanes!
                TimelineAxisHeader(horizon)
            }
        }

        if (events.isEmpty()) {
            item(key = "deadlines_empty") {
                BentoCard { Caption(tr("선택한 ${horizon}일 내에 예정된 일정이 없습니다.", "No deadlines within ${horizon} days.")) }
            }
        } else {
            if (guides.isNotEmpty()) {
                item(key = "lane_guides") {
                    BentoCard(onClick = { selectedLaneKey = if (selectedLaneKey == "guides") null else "guides" }) {
                        DeadlineLaneTrack(
                            provider = null,
                            rawLabel = tr("공통 글로벌 일정", "Global schedule"),
                            tierLabel = "",
                            privacy = false,
                            maskMap = maskMap,
                            entries = guides,
                            guides = emptyList(),
                            expanded = selectedLaneKey == "guides",
                        )
                        if (selectedLaneKey == "guides") {
                            guides.forEach { EventDetailCard(it, null, privacy, maskMap) }
                        }
                    }
                }
            }

            items(sorted, key = { "lane_${it.key}" }) { (id, entries) ->
                val account = accounts[id]
                val first = entries.first().event
                val provider = account?.provider ?: first.provider
                val key = "acc_$id"
                val isExpanded = selectedLaneKey == key
                BentoCard(
                    stripeColor = provider?.let(::quotaBrandColor),
                    onClick = { selectedLaneKey = if (isExpanded) null else key },
                ) {
                    DeadlineLaneTrack(
                        provider = provider,
                        rawLabel = account?.label ?: first.accountLabel,
                        tierLabel = account?.tierLabel.orEmpty(),
                        privacy = privacy,
                        maskMap = maskMap,
                        entries = entries,
                        guides = guides,
                        expanded = isExpanded,
                    )
                    if (isExpanded) {
                        entries.forEach { EventDetailCard(it, account, privacy, maskMap) }
                        if (id != null && id in accounts) {
                            TextButton(onClick = { onJumpToAccount(id) }, contentPadding = PaddingValues(0.dp)) {
                                Text(tr("이 계정 상세 열기 ›", "Open account card ›"), style = type.labelMedium)
                            }
                        }
                    }
                }
            }

            item(key = "deadlines_agenda_toggle") {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = { showFullAgenda = !showFullAgenda },
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(10.dp),
                    ) {
                        Text(if (showFullAgenda) tr("전체 일정 목록 접기", "Hide full agenda") else tr("시간순 전체 일정 목록 보기 (${events.size})", "Show chronological agenda (${events.size})"))
                    }
                    if (showFullAgenda) {
                        events.forEach { d ->
                            EventDetailCard(d, accounts[d.event.accountId], privacy, maskMap)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LegendItem(glyph: String, label: String, color: Color) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(glyph, color = color, fontSize = 11.sp, fontWeight = FontWeight.Bold)
        Caption(label, maxLines = 1)
    }
}

@Composable
private fun TimelineAxisHeader(horizon: Int) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), horizontalArrangement = Arrangement.SpaceBetween) {
        Caption(tr("오늘", "Today"))
        Caption("D-${horizon / 2}")
        Caption("D-$horizon")
    }
}

@Composable
private fun DeadlineLaneTrack(
    provider: Provider?,
    rawLabel: String,
    tierLabel: String,
    privacy: Boolean,
    maskMap: Map<String, String>,
    entries: List<Deadline>,
    guides: List<Deadline>,
    expanded: Boolean,
) {
    val brand = provider?.let(::quotaBrandColor) ?: colors.primary
    val track = colors.surfaceContainerHighest
    val surfaceBg = colors.surface
    val distinctEntries = remember(entries) {
        entries.distinctBy { it.event.kind to it.day }.sortedBy { markerPriority(it.event.kind) }
    }
    val marks = distinctEntries.map { Triple(it.position, it.event.kind, markerColor(it.event.kind)) }
    val guideMarks = guides.map { it.position to markerColor(it.event.kind) }
    val weeklyStop = entries.firstOrNull { it.event.kind == "weekly_reset" } ?: entries.first()

    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        // Line 1: Full-width account name (`alice@acme.example` NEVER loses its domain!) + Chevron
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            AccountDisplayName(rawLabel, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 15)
            Icon(
                if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                contentDescription = tr("일정 상세", "Details"),
                modifier = Modifier.size(18.dp),
                tint = colors.onSurfaceVariant,
            )
        }
        // Line 2: [ProviderTag] + Tier Label
        if (provider != null || tierLabel.isNotBlank()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (provider != null) ProviderTag(provider, fullCodexName = true)
                if (tierLabel.isNotBlank()) Caption(tierLabel, maxLines = 1)
            }
        }

        // Track with collision-offset shape markers so same-day events (e.g. D-5 ■ + D-5 ◆) are BOTH clearly visible!
        Canvas(Modifier.fillMaxWidth().height(24.dp)) {
            val inset = 8.dp.toPx()
            fun x(f: Float) = inset + f * (size.width - 2 * inset)
            val h = 6.dp.toPx()
            val top = center.y - h / 2f

            drawLine(track, Offset(x(0.5f), 2.dp.toPx()), Offset(x(0.5f), size.height - 2.dp.toPx()), 1.dp.toPx())
            drawRoundRect(track, Offset(0f, top), Size(size.width, h), CornerRadius(h / 2f))
            drawRoundRect(brand.copy(alpha = 0.35f), Offset(0f, top), Size(x(weeklyStop.position), h), CornerRadius(h / 2f))

            guideMarks.forEach { (f, c) ->
                drawLine(c.copy(alpha = 0.55f), Offset(x(f), 0f), Offset(x(f), size.height), 1.dp.toPx())
            }

            // Compute subtle horizontal spread when two distinct event types land on the exact same day/pixel
            val placedXs = ArrayList<Float>(marks.size)
            marks.forEach { (f, kind, c) ->
                var cx = x(f)
                val minGap = 9.dp.toPx()
                val nearby = placedXs.count { abs(it - cx) < minGap }
                if (nearby > 0) {
                    val shift = if (nearby % 2 == 1) minGap * 0.65f else -minGap * 0.65f
                    cx = (cx + shift).coerceIn(inset.coerceAtMost(size.width), (size.width - inset).coerceAtLeast(inset.coerceAtMost(size.width)))
                }
                placedXs.add(cx)

                val cy = center.y
                val r = 4.5.dp.toPx()
                when (kind) {
                    "global_reset", "subscription_end" -> {
                        drawRect(surfaceBg, Offset(cx - r - 1.dp.toPx(), cy - r - 1.dp.toPx()), Size((r + 1.dp.toPx()) * 2, (r + 1.dp.toPx()) * 2))
                        drawRect(c, Offset(cx - r * 0.8f, cy - r * 0.8f), Size(r * 1.6f, r * 1.6f))
                    }
                    "banked_expiry", "credit_expiry", "promo_expiry" -> {
                        val diamond = Path().apply {
                            moveTo(cx, cy - r * 1.15f)
                            lineTo(cx + r * 1.15f, cy)
                            lineTo(cx, cy + r * 1.15f)
                            lineTo(cx - r * 1.15f, cy)
                            close()
                        }
                        drawCircle(surfaceBg, r * 1.25f, Offset(cx, cy))
                        drawPath(diamond, c)
                    }
                    "renewal" -> {
                        drawCircle(surfaceBg, r * 1.15f, Offset(cx, cy))
                        drawCircle(c, r * 0.85f, Offset(cx, cy))
                    }
                    else -> {
                        drawCircle(surfaceBg, r * 1.15f, Offset(cx, cy))
                        drawCircle(c, r * 0.85f, Offset(cx, cy), style = Stroke(width = 2.dp.toPx()))
                    }
                }
            }
        }

        // All wrapped event chips (never clipped!)
        FlowRow(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            entries.distinctBy { it.event.kind to it.day }.forEach { d ->
                val tone = markerColor(d.event.kind)
                Surface(shape = RoundedCornerShape(6.dp), color = colors.surfaceContainerLow, border = BorderStroke(1.dp, colors.outlineVariant)) {
                    Row(
                        Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(eventGlyph(d.event.kind), color = tone, fontSize = 10.sp, fontWeight = FontWeight.Bold)
                        Text(eventLabel(d.event.kind), style = type.labelSmall)
                        TnumText(QuotasFormatting.dayBadge(d.day), style = type.labelSmall, color = tone)
                    }
                }
            }
        }
    }
}

@Composable
private fun EventDetailCard(item: Deadline, account: RemoteAccountCard?, privacy: Boolean, maskMap: Map<String, String>) {
    val event = item.event
    val provider = account?.provider ?: event.provider
    val weekly = account?.tokenEstimate?.takeIf { event.kind == "weekly_reset" }
    val amount = valueSummary(event.valueUsd ?: weekly?.remainingWeeklyValueUsd, event.tokens ?: weekly?.remainingWeeklyTokens)
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = colors.surfaceContainerLow,
        border = BorderStroke(1.dp, colors.outlineVariant),
    ) {
        Column(Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(eventGlyph(event.kind), color = markerColor(event.kind), fontWeight = FontWeight.Bold)
                Text(eventLabel(event.kind), style = type.labelLarge, fontWeight = FontWeight.Bold)
                if (provider != null) ProviderTag(provider)
            }
            AccountDisplayName(account?.label ?: event.accountLabel, privacy, maskMap, fontSizeSp = 13)
            TnumText(humanTime(event.at) + "  ·  " + QuotasFormatting.dayBadge(item.day), style = type.labelMedium)
            if (amount != "—") {
                Caption(tr("기한 내 사용 가능 가치: ", "Value before deadline: ") + amount)
            }
            val note = policyText(event.policyTag) ?: event.policyNote?.takeUnless { privacy }
            note?.let { Caption(it) }
            if (note == null && !privacy && event.detail.isNotBlank()) Caption(event.detail)
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Page 3: 본전 달성률 (Value ROI & Interactive Usage Graph + Breakdown)
// ─────────────────────────────────────────────────────────────────────────────

private enum class Breakdown { Account, Service, Model, Project }
private enum class ReportSort { Utilization, Idle, Spend }
private val ranges = listOf("30d", "90d", "365d", "all")

private fun rangeName(range: String) = when (range) {
    "30d" -> tr("30일", "30d")
    "90d" -> tr("90일", "90d")
    "365d" -> tr("1년", "1y")
    else -> tr("전체", "All")
}

@Composable
private fun AnalyticsPage(
    quotas: RemoteQuotas?,
    ranks: Map<String, Int>,
    byId: Map<String, RemoteAccountCard>,
    range: String,
    privacy: Boolean,
    maskMap: Map<String, String>,
    onChangeRange: (String) -> Unit,
) {
    val analytics = quotas?.analytics
    var breakdownTab by rememberSaveable { mutableStateOf(Breakdown.Account) }
    var sort by rememberSaveable { mutableStateOf(ReportSort.Utilization) }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item(key = "analytics_header_and_chart") {
            BentoCard {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
                    Text(
                        tr("본전 달성률 & 사용량", "Value ROI & Usage"), Modifier.weight(1f),
                        style = type.titleSmall, fontWeight = FontWeight.Bold,
                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                        ranges.forEach { r -> PillSelect(rangeName(r), range == r) { onChangeRange(r) } }
                    }
                }

                if (analytics == null) {
                    Caption(tr("사용량 데이터를 불러오는 중…", "Loading usage analytics…"))
                } else {
                    val util = analytics.overallUtilizationPct
                    val used = usd(analytics.totalUtilizedUsd)
                    val idle = usd(analytics.totalIdleUsd)
                    val ratio = analytics.roiMultiplier?.let { String.format(Locale.US, " (%.1f×)", it) }.orEmpty()
                    val measuringCount = analytics.byAccount.count { it.status == "measuring" }

                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.SpaceBetween) {
                        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Caption(tr("본전 달성률", "Value ROI"))
                            TnumText(util?.let(::pct) ?: tr("측정 중", "Measuring"), style = type.headlineSmall, fontWeight = FontWeight.Bold)
                        }
                        Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            TnumText(tr("$used 활용 · $idle 남김", "$used used · $idle idle"), style = type.labelLarge)
                            Caption(
                                tr("API 환산 ${usd(analytics.apiEquivalentUsd30d)}$ratio", "API eq. ${usd(analytics.apiEquivalentUsd30d)}$ratio") +
                                    if (measuringCount > 0) tr(" · 측정 중 ${measuringCount}개 제외", " · excl. $measuringCount measuring") else "",
                                maxLines = 1,
                            )
                        }
                    }

                    HorizontalDivider(color = colors.outlineVariant.copy(alpha = 0.6f))
                    InteractiveUsageBarChart(
                        buckets = analytics.chartBuckets,
                        periodSubscriptionUsd = analytics.periodSubscriptionUsd,
                        archiveDays = analytics.archiveDays,
                        range = analytics.range,
                    )

                    Caption(
                        listOfNotNull(
                            tr("최근 30일 세션 ${analytics.totalSessions30d}개", "30d: ${analytics.totalSessions30d} sessions"),
                            tok(analytics.totalTokens30d),
                            analytics.archiveDays?.let { tr("보관 ${it}일", "${it}d archive") },
                        ).joinToString(" · "),
                        maxLines = 1,
                    )
                }
            }
        }

        if (analytics != null) {
            stickyHeader(key = "analytics_breakdown_controls") {
                Column(
                    Modifier.fillMaxWidth().background(colors.background).padding(vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    val tabTitles = listOf(
                        tr("계정별 본전", "Accounts"),
                        tr("서비스별", "Services"),
                        tr("모델별", "Models"),
                        tr("프로젝트별", "Projects"),
                    )
                    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Breakdown.entries.forEach { b ->
                            PillSelect(tabTitles[b.ordinal], breakdownTab == b) { breakdownTab = b }
                        }
                    }
                    if (breakdownTab == Breakdown.Account || breakdownTab == Breakdown.Service) {
                        val sortLabels = listOf(
                            tr("잘 쓴 순", "Best used"),
                            tr("남긴 돈 큰 순", "Most idle"),
                            tr("구독료·API 순", "Highest spend"),
                        )
                        Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            ReportSort.entries.forEach { s ->
                                PillSelect(sortLabels[s.ordinal], sort == s) { sort = s }
                            }
                        }
                    }
                }
            }

            when (breakdownTab) {
                Breakdown.Account -> {
                    val sorted = analytics.byAccount.sortedByDescending {
                        when (sort) {
                            ReportSort.Utilization -> if (it.status == "measuring") -1.0 else (it.utilizationPct ?: -1.0)
                            ReportSort.Idle -> it.idleUsd
                            ReportSort.Spend -> it.monthlySubscriptionUsd
                        }
                    }
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 계정 기록이 없습니다.", "No account data for this period.")) }
                    items(sorted, key = { "eff_acc_${it.accountId}" }) { row ->
                        EfficiencyAccountCard(
                            row = row,
                            rank = ranks[row.accountId],
                            isActiveLocal = byId[row.accountId]?.isActiveLocal == true,
                            privacy = privacy,
                            maskMap = maskMap,
                        )
                    }
                }
                Breakdown.Service -> {
                    val sorted = analytics.byProvider.sortedByDescending {
                        when (sort) {
                            ReportSort.Utilization -> if (it.status == "measuring") -1.0 else (it.utilizationPct ?: -1.0)
                            ReportSort.Idle -> it.idleUsd
                            ReportSort.Spend -> it.apiUsd
                        }
                    }
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 서비스 기록이 없습니다.", "No service data for this period.")) }
                    items(sorted, key = { "eff_srv_${it.provider.name}" }) { row ->
                        EfficiencyServiceCard(row)
                    }
                }
                Breakdown.Model -> {
                    val sorted = analytics.topModels.sortedByDescending { it.apiUsd }
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 모델 기록이 없습니다.", "No model data for this period.")) }
                    items(sorted, key = { "eff_mdl_${it.provider.name}_${it.model}_${it.speedTier.orEmpty()}" }) { row ->
                        SpendBreakdownCard(row.provider, row.model, row.apiUsd, row.tokens, TextOverflow.Ellipsis) {
                            row.speedTier?.takeIf(String::isNotBlank)?.let { StatusTag(it, quotaBrandColor(row.provider)) }
                        }
                    }
                }
                Breakdown.Project -> {
                    val sorted = analytics.topProjects.sortedByDescending { it.apiUsd }
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 프로젝트 기록이 없습니다.", "No project data for this period.")) }
                    items(sorted, key = { "eff_prj_${it.provider.name}_${it.project}" }) { row ->
                        SpendBreakdownCard(
                            row.provider, QuotasFormatting.maskLabel(row.project, privacy), row.apiUsd, row.tokens,
                            TextOverflow.MiddleEllipsis,
                        ) {
                            Caption(tr("세션 ${row.sessions}개", "${row.sessions} sessions"), maxLines = 1)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SpendBreakdownCard(
    provider: Provider,
    title: String,
    apiUsd: Double,
    tokens: ULong,
    titleOverflow: TextOverflow,
    badge: @Composable () -> Unit,
) {
    BentoCard(stripeColor = quotaBrandColor(provider), padding = PaddingValues(12.dp)) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    ProviderTag(provider)
                    badge()
                }
                Text(title, style = type.titleSmall, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = titleOverflow)
            }
            Column(horizontalAlignment = Alignment.End) {
                TnumText(usd(apiUsd), style = type.titleMedium, fontWeight = FontWeight.Bold)
                Caption(tok(tokens), maxLines = 1)
            }
        }
    }
}

@Composable
private fun InteractiveUsageBarChart(
    buckets: List<RemoteChartBucket>,
    periodSubscriptionUsd: Double,
    archiveDays: Int?,
    range: String,
) {
    if (buckets.isEmpty()) {
        Caption(tr("이 기간에 표시할 그래프 데이터가 없습니다.", "No chart buckets for this period."))
        return
    }
    var selectedKey by rememberSaveable(range) { mutableStateOf<String?>(null) }
    val index = buckets.indexOfFirst { it.key == selectedKey }.takeIf { it >= 0 } ?: buckets.lastIndex
    val bucket = buckets[index]

    // Accurate daily/weekly break-even calculation based on true period length (never divided by sparse bucket count!)
    val periodDays = when (range) {
        "30d" -> 30.0
        "90d" -> 90.0
        "365d" -> 365.0
        else -> (archiveDays?.toDouble() ?: 30.0).coerceAtLeast(1.0)
    }
    val bucketDays = when (buckets.firstOrNull()?.granularity) {
        "month" -> 30.4375
        "week" -> 7.0
        else -> 1.0
    }
    val breakEvenPerBucket = if (periodSubscriptionUsd > 0.0) (periodSubscriptionUsd / periodDays) * bucketDays else 0.0
    val peak = remember(buckets, breakEvenPerBucket) {
        niceAxisCeiling(maxOf(buckets.maxOf { it.apiUsd }, breakEvenPerBucket * 1.15))
    }

    val barFill = Color(0xFF10A37F)
    val selectedFill = Color(0xFF34D3A6)
    val gridColor = colors.outlineVariant.copy(alpha = 0.55f)
    val ink = colors.onSurface
    val breakEvenColor = Color(0xFFFBBF24)
    val unitLabel = when {
        bucketDays >= 28.0 -> tr("/월", "/mo")
        bucketDays >= 7.0 -> tr("/주", "/wk")
        else -> tr("/일", "/d")
    }

    // Inline Selected Bucket Readout
    Surface(
        Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(9.dp),
        color = colors.surfaceContainerLow,
        border = BorderStroke(1.dp, colors.outlineVariant),
    ) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            TnumText(humanBucketDate(bucket.key, bucket.granularity), style = type.labelMedium, fontWeight = FontWeight.Bold)
            TnumText(
                "${tok(bucket.tokens)}  ·  " + tr("API 환산 ", "API eq. ") + usd(bucket.apiUsd),
                style = type.labelMedium,
                color = quotaBrandInk(Provider.Codex, isSystemInDarkTheme()),
            )
        }
    }

    if (breakEvenPerBucket > 0.0) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
            Text(
                tr("┄ 본전 기준 ${usd(breakEvenPerBucket)}$unitLabel", "┄ Break-even ${usd(breakEvenPerBucket)}$unitLabel"),
                fontSize = 11.sp,
                color = breakEvenColor,
                fontWeight = FontWeight.Medium,
            )
        }
    }

    fun selectAt(x: Float, width: Int) {
        QuotasFormatting.nearestBucket(x, width, buckets.size)?.let { selectedKey = buckets[it].key }
    }

    // Top-aligned Y-axis matching exact 168.dp Canvas height so $8K, $4K, $0 align pixel-perfectly with gridlines!
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Top, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Column(
            Modifier.height(168.dp).padding(top = 4.dp, bottom = 2.dp),
            verticalArrangement = Arrangement.SpaceBetween,
            horizontalAlignment = Alignment.End,
        ) {
            TnumText(axisUsd(peak), style = type.labelSmall, color = colors.onSurfaceVariant)
            TnumText(axisUsd(peak / 2.0), style = type.labelSmall, color = colors.onSurfaceVariant)
            TnumText("$0", style = type.labelSmall, color = colors.onSurfaceVariant)
        }

        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Canvas(
                Modifier.fillMaxWidth().height(168.dp)
                    .pointerInput(buckets) { detectTapGestures { selectAt(it.x, size.width) } }
                    .pointerInput(buckets) {
                        detectHorizontalDragGestures(onDragStart = { selectAt(it.x, size.width) }) { change, _ ->
                            change.consume()
                            selectAt(change.position.x, size.width)
                        }
                    }
            ) {
                val topPad = 6.dp.toPx()
                val baseline = size.height - 4.dp.toPx()
                val chartH = baseline - topPad
                val step = size.width / buckets.size
                val barW = minOf(step * 0.70f, 18.dp.toPx()).coerceAtLeast(3.dp.toPx())

                for (g in 0..2) {
                    val y = baseline - chartH * (g / 2f)
                    drawLine(gridColor, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
                }

                buckets.forEachIndexed { i, b ->
                    val cx = (i + 0.5f) * step
                    val h = ((b.apiUsd / peak).coerceIn(0.0, 1.0) * chartH).toFloat()
                    if (i == index) {
                        drawRoundRect(
                            ink.copy(alpha = 0.06f),
                            Offset(i * step, topPad),
                            Size(step, chartH),
                            CornerRadius(4.dp.toPx()),
                        )
                    }
                    if (h > 0.5f) {
                        val topLeft = Offset(cx - barW / 2f, baseline - h)
                        val barSize = Size(barW, h)
                        val r = CornerRadius(minOf(3.dp.toPx(), barW / 2f))
                        drawRoundRect(
                            if (i == index) selectedFill else barFill.copy(alpha = 0.62f),
                            topLeft,
                            barSize,
                            r,
                        )
                        if (i == index) {
                            drawRoundRect(ink.copy(alpha = 0.85f), topLeft, barSize, r, style = Stroke(1.3.dp.toPx()))
                        }
                    }
                }

                if (breakEvenPerBucket > 0.0 && breakEvenPerBucket <= peak) {
                    val by = (baseline - (breakEvenPerBucket / peak) * chartH).toFloat()
                    drawLine(
                        color = breakEvenColor.copy(alpha = 0.85f),
                        start = Offset(0f, by),
                        end = Offset(size.width, by),
                        strokeWidth = 1.5.dp.toPx(),
                        pathEffect = PathEffect.dashPathEffect(floatArrayOf(6.dp.toPx(), 4.dp.toPx()), 0f),
                    )
                }
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                Caption(buckets.first().label, maxLines = 1)
                if (buckets.size > 4) Caption(buckets[buckets.size / 2].label, maxLines = 1)
                if (buckets.size > 1) Caption(buckets.last().label, maxLines = 1)
            }
        }
    }
}

@Composable
private fun EfficiencyAccountCard(
    row: RemoteAccountEfficiency,
    rank: Int?,
    isActiveLocal: Boolean,
    privacy: Boolean,
    maskMap: Map<String, String>,
) {
    val brand = quotaBrandColor(row.provider)
    val dark = isSystemInDarkTheme()
    BentoCard(stripeColor = brand, padding = PaddingValues(12.dp)) {
        RoiProgressBody(
            brand, row.status, row.utilizationPct, row.utilizedUsd, row.idleUsd,
            footer = tr("구독 ${usd(row.periodSubscriptionUsd)} · 활동 ${row.activeDays}일", "Sub ${usd(row.periodSubscriptionUsd)} · ${row.activeDays}d"),
            showMeasuringSpinner = true,
        ) {
            EmblemWithActiveDot(row.provider, isActiveLocal, compact = true)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    rank?.let {
                        TnumText("#$it", style = type.labelSmall, color = quotaBrandInk(row.provider, dark), fontWeight = FontWeight.Bold)
                    }
                    AccountDisplayName(row.label, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 14)
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    ProviderTag(row.provider, fullCodexName = true)
                    if (row.tierLabel.isNotBlank()) Caption(row.tierLabel, maxLines = 1)
                    if (isActiveLocal) StatusTag(tr("Mac 활성", "Mac active"), StatusColors.Done, dot = true)
                }
            }
        }
    }
}

@Composable
private fun EfficiencyServiceCard(row: RemoteProviderSpend) {
    val brand = quotaBrandColor(row.provider)
    BentoCard(stripeColor = brand, padding = PaddingValues(12.dp)) {
        RoiProgressBody(
            brand, row.status, row.utilizationPct, row.utilizedUsd, row.idleUsd,
            footer = tr("API 환산 ${usd(row.apiUsd)} · ${tok(row.tokens)}", "API ${usd(row.apiUsd)} · ${tok(row.tokens)}"),
            showMeasuringSpinner = false,
        ) {
            Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                ProviderTag(row.provider, fullCodexName = true)
                Caption(tr("세션 ${row.sessions}개", "${row.sessions} sessions"), maxLines = 1)
            }
        }
    }
}

@Composable
private fun RoiProgressBody(
    brand: Color,
    status: String,
    utilizationPct: Double?,
    utilizedUsd: Double,
    idleUsd: Double,
    footer: String,
    showMeasuringSpinner: Boolean,
    header: @Composable RowScope.() -> Unit,
) {
    val utilization = utilizationPct?.takeUnless { status == "measuring" }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        header()
        if (utilization == null) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                if (showMeasuringSpinner) CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.6.dp, color = colors.onSurfaceVariant)
                Caption(tr("측정 중", "Measuring"), maxLines = 1)
            }
        } else {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                if (utilization >= 100.0) {
                    val multiple = String.format(Locale.US, "%.1f×", utilization / 100.0)
                    StatusTag(tr("$multiple 본전", "$multiple ROI"), Color(0xFF10B981))
                }
                TnumText(pct(utilization), style = type.titleMedium, fontWeight = FontWeight.Bold)
            }
        }
    }
    if (utilization != null) OverflowQuotaBar(utilization, brand)
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
        TnumText(tr("${usd(utilizedUsd)} 활용 · ${usd(idleUsd)} 미사용", "${usd(utilizedUsd)} used · ${usd(idleUsd)} idle"), style = type.labelMedium)
        Caption(footer, maxLines = 1)
    }
}

@Composable
private fun OverflowQuotaBar(utilizationPct: Double, brand: Color) {
    val track = colors.surfaceContainerHighest
    val ink = colors.onSurface
    Canvas(Modifier.fillMaxWidth().height(5.dp)) {
        val r = CornerRadius(size.height / 2f)
        drawRoundRect(track, Offset.Zero, size, r)
        val clamped = (utilizationPct / 100.0).coerceIn(0.0, 1.0).toFloat() * size.width
        if (clamped > 0f) drawRoundRect(brand, Offset.Zero, Size(clamped, size.height), r)
        if (utilizationPct > 100.0) {
            val markX = (100.0 / utilizationPct).toFloat().coerceIn(0.1f, 0.96f) * size.width
            drawLine(ink, Offset(markX, 0f), Offset(markX, size.height), strokeWidth = 2.dp.toPx())
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers & Alert Settings Dialog
// ─────────────────────────────────────────────────────────────────────────────

private fun RemoteQuotaWindow.remaining() = (remainingPercent ?: usedPercent?.let { 100 - it })?.coerceIn(0.0, 100.0)

private fun RemoteQuotaWindow.pin(now: Instant): Int? {
    val end = QuotasFormatting.instant(resetsAt) ?: return null
    val seconds = windowSeconds?.toDouble() ?: when {
        isAggregateWeeklyWindow(this) -> 604800.0
        isPrimary5hWindow(this) -> 18000.0
        else -> return null
    }
    return QuotasFormatting.pacePin(Duration.between(now, end).seconds.toDouble(), seconds)
}

private fun sessionSummaryText(window: RemoteQuotaWindow?, remaining: Double?, now: Instant, includePct: Boolean = true): String {
    val idle = window != null && (remaining ?: 0.0) >= 99 &&
        QuotasFormatting.instant(window.resetsAt)?.isAfter(now) != true
    if (idle) return tr("5h 타이머 대기", "5h timer idle")
    val base = tr("5h 세션", "5h session")
    return if (includePct) "$base ${pct(remaining)}" else base
}

private fun eventLabel(kind: String): String = when (kind) {
    "weekly_reset" -> tr("주간 리셋", "Weekly reset")
    "banked_expiry" -> tr("리셋권 만료", "Reset expiry")
    "subscription_end" -> tr("구독 종료", "Sub ends")
    "renewal" -> tr("재결제", "Renewal")
    "global_reset" -> tr("전체 리셋", "Global reset")
    "promo_expiry" -> tr("프로모션 종료", "Promo ends")
    "final_cycle" -> tr("마지막 충전", "Final refill")
    "credit_expiry" -> tr("크레딧 만료", "Credit expiry")
    else -> tr("일정", "Deadline")
}

private fun policyText(tag: String?): String? = when (tag) {
    "forfeited_on_cancel", "forfeit_on_cancel" -> tr("구독 종료 시 소멸합니다.", "Forfeited when the subscription ends.")
    "survives_on_resubscribe" -> tr("원래 만료일까지 유지되며 재구독 시 사용할 수 있습니다.", "Kept until original expiry if resubscribed.")
    "credits_locked", "locked_on_cancel" -> tr("구독 종료 시 잔액이 동결될 수 있습니다.", "Credits may lock when the plan ends.")
    "prepaid_at_risk" -> tr("기한 후 선불 잔액이 만료될 수 있습니다.", "Prepaid balance may expire after this date.")
    "auto_renew" -> tr("구독이 자동 갱신됩니다.", "Renews automatically.")
    else -> null
}

@Composable
private fun AlertSettingsDialog(
    ui: QuotasUiState,
    write: Boolean,
    mac: (Boolean) -> Unit,
    prefs: (Boolean, Boolean, Boolean) -> Unit,
    permission: () -> Unit,
    close: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = close,
        title = { Text(tr("모바일 & Mac 알림 설정", "Mobile & Mac Alerts"), fontWeight = FontWeight.Bold) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                if (!ui.notificationPermissionGranted) {
                    Surface(shape = RoundedCornerShape(10.dp), color = colors.errorContainer) {
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(tr("휴대폰 알림 권한이 꺼져 있습니다.", "Android notifications are disabled."), style = type.labelLarge)
                            CompactButton(tr("알림 권한 허용하기", "Allow notifications"), permission, tonal = true)
                        }
                    }
                }
                SettingSwitchRow(
                    tr("작업 완료 · 승인 요청 알림", "Task done & approval alerts"),
                    ui.notifySessionDone,
                    tr("원격 스레드 응답 완료 및 도구 승인 요청", "Turn completion and tool approval requests"),
                ) { prefs(it, ui.notifyQuotaReset, ui.backgroundKeepAlive) }
                SettingSwitchRow(
                    tr("쿼터 리셋 · 만료 알림", "Quota reset & expiry alerts"),
                    ui.notifyQuotaReset,
                    tr("5h/주간 리셋, 카운트다운, 리셋권 만료 (뉴스 제외)", "5h/weekly resets, countdowns, banked resets (no news)"),
                ) { prefs(ui.notifySessionDone, it, ui.backgroundKeepAlive) }
                SettingSwitchRow(
                    tr("화면 잠금 중에도 실시간 알림 유지", "Keep live alerts while locked"),
                    ui.backgroundKeepAlive,
                ) { prefs(ui.notifySessionDone, ui.notifyQuotaReset, it) }
                HorizontalDivider(color = colors.outlineVariant)
                SettingSwitchRow(
                    tr("Mac 데스크톱 팝업 알림", "Mac desktop popups"),
                    ui.quotas?.notificationsEnabled == true,
                    tr("꺼도 휴대폰 쿼터 알림은 정상 발송됩니다", "Phone alerts still work when Mac popups are off"),
                    enabled = write && ui.quotas != null && !ui.togglingNotifications,
                    change = mac,
                )
            }
        },
        confirmButton = { TextButton(close) { Text(tr("닫기", "Close")) } },
    )
}

@Composable
private fun SettingSwitchRow(
    label: String,
    checked: Boolean,
    subtitle: String? = null,
    enabled: Boolean = true,
    change: (Boolean) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = change).padding(vertical = 3.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(label, style = type.bodyMedium, fontWeight = FontWeight.Medium)
            subtitle?.let { Caption(it) }
        }
        Switch(checked, null, enabled = enabled)
    }
}
