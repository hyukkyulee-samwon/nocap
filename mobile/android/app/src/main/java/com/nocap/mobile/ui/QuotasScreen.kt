@file:OptIn(
    androidx.compose.foundation.layout.ExperimentalLayoutApi::class,
    androidx.compose.foundation.ExperimentalFoundationApi::class,
)

package com.nocap.mobile.ui

import android.app.AlarmManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.content.res.Resources
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.nocap.mobile.BankedResetReminderRules
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.quotas.*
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
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.flow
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
    val switchNotice: String? = null,
    val notifySessionDone: Boolean = true,
    val notifyQuotaReset: Boolean = true,
    val backgroundKeepAlive: Boolean = false,
    val notificationPermissionGranted: Boolean = true,
    val togglingNotifications: Boolean = false,
    val notifyBankedResetReminder: Boolean = true,
    val bankedResetReminderMinutes: List<Int> = BankedResetReminderRules.DEFAULT_LEAD_MINUTES,
    val nextBankedResetReminderAtMs: Long? = null,
)

internal fun QuotasUiState.withoutPairing(confirmedRange: String, nextReminderAt: Long?) = copy(
    nextBankedResetReminderAtMs = nextReminderAt,
    loading = false,
    refreshingAll = false,
    refreshingAccountIds = emptySet(),
    starting5hKey = null,
    activatingAccountId = null,
    switchNotice = null,
    togglingNotifications = false,
    range = confirmedRange,
    quotas = null,
    fallbackCookOrder = emptyList(),
    error = null,
)

/** Legacy callers can ask for a swatch outside composition. Local JVM tests have no Android resources. */
internal fun quotaBrandColor(provider: Provider): Color {
    val dark = try {
        Resources.getSystem().configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    } catch (_: RuntimeException) {
        false
    }
    return providerAccent(provider, dark).accent
}

internal fun quotaBrandInk(provider: Provider, dark: Boolean): Color = providerAccent(provider, dark).accentInk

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
    fun acceptsSnapshot(current: RemoteQuotas?, incoming: RemoteQuotas, startedWith: String?): Boolean {
        // Only overlapping requests need ordering. The Mac clock may have been corrected.
        val latest = instant(current?.generatedAt) ?: return true
        val next = instant(incoming.generatedAt) ?: return false
        return current?.generatedAt == startedWith || !next.isBefore(latest)
    }

    fun accountPrivacyText(masked: Boolean, korean: Boolean = Locale.getDefault().language == "ko"): Pair<String, String> =
        if (masked) {
            if (korean) "계정 이름 가려짐" to "계정 이름 표시" else "Account names hidden" to "Show account names"
        } else {
            if (korean) "계정 이름 표시 중" to "계정 이름 가리기" else "Account names visible" to "Mask accounts"
        }

    fun masterAlertText(korean: Boolean = Locale.getDefault().language == "ko"): Pair<String, String> =
        if (korean) "nocap 알림 (Mac · 휴대폰 · 텔레그램)" to
            "끄면 이 휴대폰과 텔레그램의 쿼터·작업 완료 알림도 멈춥니다. 승인 요청과 봇 알림, 휴대폰 자체 리마인드는 계속 옵니다."
        else "nocap alerts (Mac, phone, Telegram)" to
            "Off also stops quota and completion alerts on this phone and in Telegram. Approval requests, bot alerts and the phone's own reminders keep coming."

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
        if (iso.length != 10) return offsetInstant(iso)
        return try {
            LocalDate.parse(iso).atStartOfDay(zone).toInstant()
        } catch (_: DateTimeException) {
            null
        }
    }

    // An offset timestamp names the same instant in every zone. Instant.MIN marks an unreadable one.
    private val offsetInstants = ConcurrentHashMap<String, Instant>()

    private fun offsetInstant(iso: String): Instant? {
        val cached = offsetInstants[iso]
        if (cached != null) return cached.takeIf { it != Instant.MIN }
        val parsed = try {
            OffsetDateTime.parse(iso).toInstant()
        } catch (_: DateTimeException) {
            null
        }
        if (offsetInstants.size >= 512) offsetInstants.clear()
        offsetInstants[iso] = parsed ?: Instant.MIN
        return parsed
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

internal fun tr(ko: String, en: String) = if (Locale.getDefault().language == "ko") ko else en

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

private val localFormatters = ConcurrentHashMap<Pair<String, Locale>, DateTimeFormatter>()

private fun localFormatter(pattern: String): DateTimeFormatter {
    val locale = Locale.getDefault()
    return localFormatters.getOrPut(pattern to locale) { DateTimeFormatter.ofPattern(pattern, locale) }
}

private fun formatHumanInstant(instant: Instant, now: Instant, zone: ZoneId = ZoneId.systemDefault()): String {
    val days = QuotasFormatting.calendarDays(now, instant, zone)
    val ko = Locale.getDefault().language == "ko"
    val pattern = when {
        days == 0L -> if (ko) "오늘 a h:mm" else "'Today' h:mm a"
        days == 1L -> if (ko) "내일 a h:mm" else "'Tomorrow' h:mm a"
        days in 2L..6L -> if (ko) "E a h:mm" else "EEE h:mm a"
        else -> if (ko) "M/d(E) a h:mm" else "MMM d (EEE) h:mm a"
    }
    return localFormatter(pattern).withZone(zone).format(instant)
}

/** Human-friendly Korean/English deadline formatting — zero raw GMT+09:00 strings! */
internal fun humanTime(iso: String?, now: Instant = Instant.now()): String {
    val zone = ZoneId.systemDefault()
    val instant = QuotasFormatting.instant(iso, zone) ?: return "—"
    if (iso?.length == 10) {
        val pattern = if (Locale.getDefault().language == "ko") "M월 d일 (E)" else "MMM d (EEE)"
        return localFormatter(pattern).withZone(zone).format(instant)
    }
    return formatHumanInstant(instant, now, zone)
}

internal fun humanTimeMillis(epochMs: Long?, now: Instant = Instant.now()): String =
    if (epochMs == null) "—" else formatHumanInstant(Instant.ofEpochMilli(epochMs), now)

private fun leadDuration(minutes: Int, korean: Boolean): String {
    val clamped = minutes.coerceAtLeast(1)
    val hours = clamped / 60
    val rest = clamped % 60
    return listOfNotNull(
        hours.takeIf { it > 0 }?.let { if (korean) "${it}시간" else "${it}h" },
        rest.takeIf { it > 0 || hours == 0 }?.let { if (korean) "${it}분" else "${it}m" },
    ).joinToString(" ")
}

/** One reminder interval, e.g. "1시간 30분 전" / "1h 30m before". */
internal fun formatReminderLeadMinute(
    minutes: Int,
    korean: Boolean = Locale.getDefault().language == "ko",
): String = leadDuration(minutes, korean) + if (korean) " 전" else " before"

/** All reminder intervals on one line, e.g. "60·30·15·3분 전" / "60·30·15·3m before". */
internal fun formatReminderLeadSummary(
    minutes: List<Int>,
    korean: Boolean = Locale.getDefault().language == "ko",
): String {
    val normalized = BankedResetReminderRules.normalizeLeadMinutes(minutes)
    if (normalized.isEmpty()) return if (korean) "간격 미선택" else "None"
    val joined = if (normalized.all { it < 120 }) {
        normalized.joinToString("·") + if (korean) "분" else "m"
    } else {
        normalized.joinToString(" · ") { leadDuration(it, korean) }
    }
    return joined + if (korean) " 전" else " before"
}

private fun humanBucketDate(key: String, granularity: String): String {
    if (granularity == "week") return tr("${key} 주간", "Week of $key")
    return try {
        val date = LocalDate.parse(key)
        val today = LocalDate.now()
        val ko = Locale.getDefault().language == "ko"
        val base = localFormatter(if (ko) "M/d (E)" else "MMM d (EEE)").format(date)
        if (date == today) "$base · " + tr("오늘", "Today") else base
    } catch (_: Exception) {
        key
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
        style = style.telemetry().copy(fontWeight = fontWeight),
    )
}

@Composable
private fun Caption(text: String, color: Color = colors.onSurfaceVariant, maxLines: Int = 2) {
    Text(text, color = color, style = type.bodySmall, maxLines = maxLines, overflow = TextOverflow.Ellipsis)
}

@Composable
internal fun QuotaEmblem(provider: Provider, size: Dp = 20.dp) {
    ProviderEmblem(provider, size = size, dark = LocalInstrumentTokens.current.dark)
}

@Composable
private fun EmblemWithActiveDot(provider: Provider, active: Boolean, compact: Boolean = false) {
    Box {
        Surface(
            shape = RoundedCornerShape(if (compact) 9.dp else 10.dp),
            color = provider.brand.copy(alpha = if (compact) 0.12f else 0.13f),
        ) {
            Box(Modifier.size(if (compact) 32.dp else 38.dp), contentAlignment = Alignment.Center) {
                QuotaEmblem(provider, size = if (compact) 18.dp else 22.dp)
            }
        }
        if (active) HardwareLed(StatusColors.Done, Modifier.align(Alignment.BottomEnd), size = if (compact) 9.dp else 10.dp)
    }
}

/** Consistent service badge (`[OpenAI]`, `[Claude]`, `[Antigravity]`). */
@Composable
private fun ProviderTag(provider: Provider, fullCodexName: Boolean = false) {
    val brand = provider.brand
    val ink = provider.accent()
    val text = if (fullCodexName && provider == Provider.Codex) "OpenAI Codex" else quotaServiceName(provider)
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = colors.surface,
        border = BorderStroke(1.dp, brand.copy(alpha = 0.40f)),
    ) {
        Row(
            Modifier.heightIn(min = 20.dp).padding(horizontal = 6.dp),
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
private fun StatusTag(text: String, status: AgentInboxStatus = AgentInboxStatus.Idle, dot: Boolean = false) {
    val tokens = LocalInstrumentTokens.current
    val ink = StatusColors.ink(status, tokens.dark)
    Surface(
        shape = RoundedCornerShape(5.dp), color = tokens.surface,
        border = BorderStroke(1.dp, if (status == AgentInboxStatus.Idle) tokens.border else ink.copy(alpha = .45f)),
    ) {
        Row(
            Modifier.heightIn(min = 20.dp).padding(horizontal = 7.dp, vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (dot) HardwareLed(StatusColors.of(status), size = 6.dp)
            InstrumentLabel(text, color = ink)
        }
    }
}

/**
 * Two-tone account name that NEVER truncates the `@domain`!
 * - Normalizes email case (`ALICE@gmail.com` -> `alice@gmail.com`) so identical Google accounts match.
 * - Only the local part shrinks with end-ellipsis if space is tight; `@acme.example` / `@gmail.com` stays 100% readable!
 */
@Composable
internal fun AccountDisplayName(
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

@Composable
private fun PillSelect(text: String, selected: Boolean, accent: Color? = null, onClick: () -> Unit) {
    InstrumentKey(onClick, selected = selected, contentPadding = PaddingValues(horizontal = 9.dp, vertical = 5.dp)) {
        if (selected && accent != null) {
            HardwareLed(accent, size = 6.dp)
            Spacer(Modifier.width(5.dp))
        }
        InstrumentLabel(text)
    }
}

internal fun QuotasUiState.overviewOrder(): List<RemoteBurnRecommendation> =
    (quotas?.recommendations ?: fallbackCookOrder.map {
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
    }).sortedBy { it.rank }

internal fun List<RemoteBurnRecommendation>.nextEligible() =
    filter { (it.eligibleRemainingPct ?: 100.0) > 0.0 }.minByOrNull { it.rank }

internal const val QUOTA_REFRESH_INTERVAL_MS = 30_000L

// Each STARTED collection checks immediately, even when keep-alive retained the connection.
internal fun quotaTicks(online: Boolean, pause: suspend (Long) -> Unit = { delay(it) }, checkFreshness: () -> Long) = flow {
    while (true) {
        val intervalMs = if (online) checkFreshness() else QUOTA_REFRESH_INTERVAL_MS
        emit(Instant.now())
        pause(intervalMs)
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
    onUpdateMobileAlertPrefs: (notifyDone: Boolean?, notifyReset: Boolean?, keepAlive: Boolean?) -> Unit,
    onRequestNotificationPermission: () -> Unit,
    modifier: Modifier = Modifier,
    onUpdateBankedResetReminder: (enabled: Boolean, minutes: List<Int>) -> Unit = { _, _ -> },
    onResetBankedReminderMinutes: () -> Unit = {},
    onSendTestBankedResetReminder: () -> Boolean = { false },
    onToggleBankedReminderMinute: ((Int) -> Unit)? = null,
    onAddBankedReminderMinute: ((Int) -> Unit)? = null,
    linkVersion: Int = 0,
    onCheckFreshness: () -> Long = { QUOTA_REFRESH_INTERVAL_MS },
) {
    val quotas = ui.quotas
    val lifecycleOwner = LocalLifecycleOwner.current
    val checkFreshness by rememberUpdatedState(onCheckFreshness)
    val now by produceState(Instant.now(), lifecycleOwner, online) {
        lifecycleOwner.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            quotaTicks(online) { checkFreshness() }.collect { value = it }
        }
    }
    val accounts = quotas?.accounts.orEmpty()
    val byId = remember(accounts) { accounts.associateBy { it.id } }
    val timeline = remember(quotas?.timeline, accounts) { quotas?.let(::timelineWithWindows).orEmpty() }
    val order = remember(quotas?.recommendations, ui.fallbackCookOrder) {
        ui.overviewOrder()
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
    // Single canonical slot-letter map across Overview + Value so "Codex A" always refers to the exact same account!
    val sharedSlotLetters = remember(accounts, order, quotas?.analytics?.byAccount) {
        val allPairs = LinkedHashMap<String, Provider>()
        accounts.forEach { allPairs.putIfAbsent(it.id, it.provider) }
        order.forEach { allPairs.putIfAbsent(it.accountId, it.provider) }
        quotas?.analytics?.byAccount.orEmpty().forEach { allPairs.putIfAbsent(it.accountId, it.provider) }
        VerticalQuotaFormatting.slotLetters(allPairs.entries.map { it.key to it.value })
    }

    val write = canWrite && online
    var showAlertSheet by rememberSaveable(linkVersion) { mutableStateOf(false) }
    var showPaceLegend by rememberSaveable(linkVersion) { mutableStateOf(false) }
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
        val koLocale = Locale.getDefault().language == "ko"
        val subTabs = listOf(
            tr("한눈에", "Overview") to if (koLocale) 1.0f else 1.05f,
            tr("계정 ${roster.size}", "Accounts ${roster.size}") to if (koLocale) 1.05f else 1.28f,
            tr("일정", "Deadlines") to if (koLocale) 0.78f else 1.15f,
            tr("본전 달성률", "Value") to if (koLocale) 1.42f else 0.78f,
        )
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(Modifier.weight(1f)) {
                subTabs.forEachIndexed { idx, (title, weight) ->
                    val selected = pagerState.currentPage == idx
                    val indicator = LocalInstrumentTokens.current.signalOrange
                    Box(
                        Modifier
                            .weight(weight)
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
            val (privacyState, privacyAction) = QuotasFormatting.accountPrivacyText(ui.privacy)
            IconToggleButton(
                checked = ui.privacy,
                onCheckedChange = { onTogglePrivacy() },
                modifier = Modifier.size(32.dp).semantics { stateDescription = privacyState },
            ) {
                Icon(
                    if (ui.privacy) Icons.Default.VisibilityOff else Icons.Default.Visibility,
                    privacyAction,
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

        ui.switchNotice?.let {
            Text(it, Modifier.padding(horizontal = 16.dp, vertical = 6.dp), style = type.bodySmall)
        }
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
                    timeline = timeline,
                    order = order,
                    byId = byId,
                    roster = roster,
                    sharedSlotLetters = sharedSlotLetters,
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
                    onStart5h = onStart5h,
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
                    expandedAccountId = expandedAccountId,
                    jumpRequestSeq = jumpRequestSeq,
                    onToggleExpand = { id ->
                        expandedAccountId = if (expandedAccountId == id) null else id
                    },
                    onShowPaceLegend = { showPaceLegend = true },
                    onRefreshAccount = onRefreshAccount,
                    onStart5h = onStart5h,
                    onActivateAccount = onActivateAccount,
                )
                2 -> DeadlinesPage(
                    quotas = quotas,
                    timeline = timeline,
                    maskMap = maskMap,
                    now = now,
                    privacy = ui.privacy,
                    onJumpToAccount = jumpToAccount,
                )
                else -> AnalyticsPage(
                    quotas = quotas,
                    ranks = ranks,
                    byId = byId,
                    sharedSlotLetters = sharedSlotLetters,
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
            updateReminder = onUpdateBankedResetReminder,
            resetReminderMinutes = onResetBankedReminderMinutes,
            close = { showAlertSheet = false },
            onSendTestBankedResetReminder = onSendTestBankedResetReminder,
            onToggleMinute = onToggleBankedReminderMinute,
            onAddMinute = onAddBankedReminderMinute,
        )
    }
    if (showPaceLegend) {
        val tokens = LocalInstrumentTokens.current
        AlertDialog(
            onDismissRequest = { showPaceLegend = false },
            title = { Text(tr("세로 한도 막대 안내", "Vertical quota bar guide"), fontWeight = FontWeight.Bold) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.Bottom,
                    ) {
                        Column(Modifier.weight(1f), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            VerticalLedMeter(
                                remaining = 78.0,
                                color = providerMeterColor(Provider.Antigravity, tokens.dark),
                                barWidth = 22.dp,
                                barHeight = 84.dp,
                                pin = 55,
                                showPinGutter = true,
                            )
                            Text(tr("여유 있음", "Ahead of pace"), style = type.labelSmall, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        Column(Modifier.weight(1f), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            VerticalLedMeter(
                                remaining = 42.0,
                                color = providerMeterColor(Provider.Claude, tokens.dark),
                                barWidth = 22.dp,
                                barHeight = 84.dp,
                                pin = 70,
                                protectedPct = 20.0,
                                showPinGutter = true,
                            )
                            Text(tr("빠른 소진 · 보호", "Fast · Protected"), style = type.labelSmall, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                    }
                    Text(
                        tr(
                            "막대는 아래(0%)에서 위(100%)로 채워지며, 높을수록 남은 한도가 많습니다.\n\n• 굵은 왼쪽 막대는 7일 주간 한도(7D), 얇은 오른쪽 막대는 5시간 한도(5H)입니다.\n• 삼각형(▸)은 리셋까지 남은 시간 비율입니다. 막대가 삼각형 아래에 있으면 남은 기간보다 빠르게 소진 중(주황 빗금)입니다.\n• 하단 반대 빗금 구간은 Mac에서 보호한 용량이며, 5H 0%는 빨간 바닥선, 대기 중은 빈 테두리, 무제한은 ∞로 표시됩니다.",
                            "Bars fill bottom-up (0% empty to 100% full) — taller means more quota left.\n\n• Wide left bar = 7d weekly quota (7D); slim right bar = 5h session (5H).\n• The triangle (▸) marks the share of time remaining until reset. Fill below the triangle means burning faster than an even pace (amber stripes).\n• Reverse stripes at the bottom mark capacity protected on Mac. Red base = 0% exhausted, hollow outline = idle 5h ready, ∞ = no 5h cap.",
                        ),
                        style = type.bodySmall,
                    )
                }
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
    timeline: List<RemoteTimelineEvent>,
    order: List<RemoteBurnRecommendation>,
    byId: Map<String, RemoteAccountCard>,
    roster: List<Pair<String, Provider>>,
    sharedSlotLetters: Map<String, String>,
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
    onStart5h: (String, String) -> Unit,
) {
    val quotas = ui.quotas
    val next = remember(timeline, byId, now) {
        deadlines(timeline, now, Horizon.Month)
            .firstOrNull { byId[it.event.accountId]?.enabled != false }
    }
    val recommendations = remember(order) { order.associateBy { it.accountId } }
    val exceptions = byId.values.filter { it.enabled }.mapNotNull { account ->
        val rec = recommendations[account.id]
        val issue = when {
            account.syncFailed -> tr("동기화 실패 · 계정 확인", "Sync failed · Review account")
            account.subscriptionEnded() -> tr("구독 종료", "Subscription ended")
            rec?.subscriptionCutoffRisk == true || account.bankedResets.any { it.cutoffBySubscription } ->
                tr("구독 종료 전 리셋권 확인", "Review resets before subscription ends")
            !account.autoRenew && (account.renewalDaysLeft ?: Long.MAX_VALUE) <= 14 ->
                tr("구독 종료일 확인", "Check subscription end date")
            (rec?.earliestBankedExpiryHours ?: Double.MAX_VALUE) <= 72 ->
                tr("만료 임박 리셋권 확인", "Review expiring resets")
            else -> null
        }
        issue?.let { account to it }
    }
    val channels = remember(ui.quotas, ui.privacy, order, roster, byId, legacyActive, sharedSlotLetters, now) {
        buildStableQuotaChannels(ui, order, roster, byId, legacyActive, now, sharedSlotLetters)
    }
    var selectedChannelId by rememberSaveable { mutableStateOf<String?>(null) }
    val defaultChannelId = remember(channels) {
        channels.firstOrNull { it.isNext }?.id
            ?: channels.firstOrNull { it.isActiveMac }?.id
            ?: channels.firstOrNull()?.id
    }
    val activeSelectedId = selectedChannelId?.takeIf { id -> channels.any { it.id == id } } ?: defaultChannelId
    val selectedIndex = channels.indexOfFirst { it.id == activeSelectedId }.coerceAtLeast(0)
    val autoRedeem = quotas?.autoRedeemStatus?.takeIf {
        it.armedCount > 0 || it.keepAwakeActive || hasRecentAutoRedeemAttempt(it, now)
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        state = listState,
        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item(key = "vertical_console") {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
            ) {
                InstrumentLabel(tr("남은 한도", "Remaining quota"), Modifier.semantics { heading() })
                HardwareLed(StatusColors.Done, lit = online, size = 7.dp)
                Text(
                    if (online) relativeSync(lastSynced, now) else tr("오프라인", "Offline"),
                    Modifier.weight(1f), style = type.bodySmall, color = if (online) colors.onSurfaceVariant else colors.error,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
                IconButton(onClick = onShowPaceLegend, modifier = Modifier.size(34.dp)) {
                    Icon(Icons.AutoMirrored.Filled.HelpOutline, tr("세로 막대 안내", "Bar guide"), Modifier.size(18.dp))
                }
            }
            VerticalQuotaConsole(
                channels = channels,
                selectedId = activeSelectedId,
                onSelect = { selectedChannelId = it },
                ui = ui,
                now = now,
            )
        }
        if (channels.isNotEmpty()) {
            item(key = "selected_inspector") {
                SelectedChannelInspector(
                    channels = channels,
                    selectedIndex = selectedIndex,
                    onSelect = { selectedChannelId = it },
                    ui = ui,
                    maskMap = maskMap,
                    now = now,
                    write = write,
                    onActivate = onActivateAccount,
                    onStart5h = onStart5h,
                    onOpenAccount = onJumpToAccount,
                )
            }
        }
        if (quotas != null) {
            item(key = "telemetry_strip") {
                if (autoRedeem != null) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        NextDeadlineCard(next, byId, ui.privacy, maskMap, now, onJumpToDeadlines, Modifier.weight(1.15f), compact = true)
                        AutoRedeemStatusCard(autoRedeem, now, ui.privacy, Modifier.weight(0.85f), compact = true)
                    }
                } else {
                    NextDeadlineCard(next, byId, ui.privacy, maskMap, now, onJumpToDeadlines, Modifier.fillMaxWidth(), compact = false)
                }
            }
        }
        if (exceptions.isNotEmpty()) {
            item(key = "exceptions") {
                InstrumentModule(padding = PaddingValues(12.dp), spacing = 4.dp) {
                    InstrumentLabel(tr("확인 필요", "Needs attention"), color = amber())
                    exceptions.forEach { (account, issue) ->
                        Row(
                            Modifier.fillMaxWidth().clickable { onJumpToAccount(account.id) }.heightIn(min = 44.dp),
                            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            HardwareLed(StatusColors.NeedsYou)
                            Column(Modifier.weight(1f)) {
                                AccountDisplayName(account.label, ui.privacy, maskMap, fontSizeSp = 13)
                                Caption(issue, maxLines = 1)
                            }
                            Text("›")
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun NextDeadlineCard(
    next: Deadline?,
    byId: Map<String, RemoteAccountCard>,
    privacy: Boolean,
    maskMap: Map<String, String>,
    now: Instant,
    onJumpToDeadlines: () -> Unit,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    InstrumentModule(
        modifier = modifier,
        onClick = onJumpToDeadlines,
        padding = PaddingValues(if (compact) 10.dp else 12.dp),
        spacing = if (compact) 3.dp else 5.dp,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            InstrumentLabel(tr("다음 일정", "Next deadline"), Modifier.weight(1f))
            if (!compact) next?.let { TnumText(humanTime(it.event.at, now), style = type.labelMedium) }
            Text("›")
        }
        if (next == null) {
            Caption(tr("30일 내 일정 없음", "No deadlines in 30d"), maxLines = 1)
        } else {
            val event = next.event
            val label = byId[event.accountId]?.label ?: event.accountLabel
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                HardwareLed(markerColor(event.kind), size = 7.dp)
                if (compact) {
                    val countdown = if (event.at.length == 10) QuotasFormatting.dayBadge(next.day)
                        else VerticalQuotaFormatting.compactCountdown(event.at, now)
                    Text(
                        "${eventLabel(event.kind)} · $countdown",
                        style = type.bodySmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else {
                    Text(eventLabel(event.kind), style = type.bodyMedium, maxLines = 1)
                    if (label.isNotBlank()) AccountDisplayName(label, privacy, maskMap, Modifier.weight(1f), 13)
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
                        PillSelect("${quotaServiceName(p)} $cnt", filter == p, p.brand) {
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
                    InstrumentModule(accent = rec.provider.brand, active = id in legacyActive) {
                        AccountCardHeader(rec.provider, rec.rank, rec.label, rec.tierLabel, ui.privacy, maskMap, id in legacyActive, expanded = false)
                        if (rec.provider == Provider.Claude && rec.isWeeklyOnly()) No5hCapBadge()
                        TnumText(formatRecommendationFallbackQuota(rec, stringResource(R.string.quota_weekly_only)))
                    }
                }
            } else {
                AccountAccordionCard(
                    acc = acc.forQuotaDisplay(),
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
    StatusTag(stringResource(R.string.quota_no_5h_cap), AgentInboxStatus.Idle)
}

@Composable
private fun PerksBadge(perks: List<RemotePerk>, tierLabel: String) {
    var open by rememberSaveable { mutableStateOf(false) }
    val tone = StatusColors.ink(AgentInboxStatus.DoneUnread, LocalInstrumentTokens.current.dark)
    val description = stringResource(R.string.quota_perks_open)
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = colors.surface,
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
                perk.requiresClaim && perk.claimed -> StatusTag(stringResource(R.string.quota_perk_claimed), AgentInboxStatus.DoneUnread)
                perk.requiresClaim -> StatusTag(stringResource(R.string.quota_perk_claim_needed), AgentInboxStatus.NeedsYou, dot = true)
                else -> StatusTag(stringResource(R.string.quota_perk_auto))
            }
            if (perk.resetsMonthly) StatusTag(stringResource(R.string.quota_perk_resets_monthly))
            if (perk.availability == "caveat") StatusTag(stringResource(R.string.quota_perk_caveat))
            perk.estimatedMonthlyUsd?.takeIf { it > 0 }?.let {
                StatusTag(stringResource(R.string.quota_perk_est_monthly, usd(it)))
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
    val dark = LocalInstrumentTokens.current.dark
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        EmblemWithActiveDot(provider, active)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                rank?.let {
                    TnumText("#$it", style = type.labelMedium, color = quotaBrandInk(provider, dark), fontWeight = FontWeight.Bold)
                }
                AccountDisplayName(rawLabel, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 15)
            }
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                ProviderTag(provider, fullCodexName = true)
                if (tierLabel.isNotBlank()) Caption(tierLabel, maxLines = 1)
                if (active) InstrumentLabel("Mac active", color = StatusColors.ink(AgentInboxStatus.DoneUnread, dark))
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
    var showBankedList by rememberSaveable(acc.id) { mutableStateOf(false) }

    val tokens = LocalInstrumentTokens.current
    val brand = providerMeterColor(acc.provider, tokens.dark)
    val recommendation = ui.quotas?.recommendations?.firstOrNull { it.accountId == acc.id }
    val nextAccountId = ui.quotas?.recommendations?.nextEligible()?.accountId
    val weeklyOnly = acc.isWeeklyOnly()
    val (session, weekly) = primaryWindows(acc, recommendation, now)
    val extra = acc.windows.filter { it !== session && it !== weekly }
    val estimate = acc.tokenEstimate
    val pace = estimate.burnPace

    val reserve = ui.quotas.reserveFor(acc.provider)
    val protected = protectedPercent(reserve, recommendation)
    val weeklyLeft = weekly?.remaining(now)
    val sessionLeft = if (weeklyOnly) null else session?.remaining(now)
    val sessionIdle = !weeklyOnly && (session?.isIdle5h(now) == true)
    val sessionExhausted = !weeklyOnly && sessionLeft.isExhausted() && !sessionIdle
    val isTopNext = acc.id == nextAccountId

    InstrumentModule(
        active = isTopNext && !expanded,
        accent = brand,
        onClick = onToggleExpand,
        padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp),
        spacing = 8.dp,
    ) {
        if (!expanded) {
            // Compact ~80dp row with miniature vertical twin meter on the left so 6-8 accounts fit at once!
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                VerticalMeterPair(
                    weeklyRemaining = weeklyLeft,
                    sessionRemaining = sessionLeft,
                    color = brand,
                    height = 54.dp,
                    primaryWidth = 12.dp,
                    secondaryWidth = 6.dp,
                    weeklyPin = weekly?.pin(now),
                    protectedPct = protected,
                    weeklyOnly = weeklyOnly,
                    sessionIdle = sessionIdle,
                    stale = acc.syncFailed,
                    compact = true,
                    showPinGutter = false,
                    modifier = Modifier.width(28.dp),
                )
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        if (isTopNext) NextPointer()
                        else rank?.let {
                            TnumText("#$it", style = type.labelSmall, color = quotaBrandInk(acc.provider, tokens.dark), fontWeight = FontWeight.Bold)
                        }
                        AccountDisplayName(acc.label, ui.privacy, maskMap, Modifier.weight(1f), fontSizeSp = 14)
                        if (acc.isActiveLocal) HardwareLed(StatusColors.Done, size = 7.dp)
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        QuotaEmblem(acc.provider, size = 12.dp)
                        Text(
                            listOfNotNull(
                                quotaServiceName(acc.provider),
                                acc.tierLabel.ifBlank { null },
                            ).joinToString(" · "),
                            style = type.bodySmall,
                            color = tokens.mutedInk,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (acc.bankedResets.isNotEmpty()) {
                            StatusTag(tr("리셋권 ${acc.bankedResets.size}", "+${acc.bankedResets.size}"))
                        }
                        if (acc.subscriptionEnded()) {
                            StatusTag(tr("구독 종료", "Ended"), AgentInboxStatus.NeedsYou)
                        } else if (!acc.autoRenew && (acc.renewalDaysLeft ?: Long.MAX_VALUE) <= 14) {
                            StatusTag(tr("종료 ", "Ends ") + QuotasFormatting.dayBadge(acc.renewalDaysLeft ?: 0), AgentInboxStatus.NeedsYou)
                        }
                        if (acc.syncFailed) StatusTag(tr("동기화 오류", "Stale"), AgentInboxStatus.NeedsYou)
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        TnumText("7D ${pct(weeklyLeft)}", style = type.labelMedium)
                        if (!weeklyOnly) {
                            Text(
                                when {
                                    sessionExhausted -> tr("5H 소진", "5H 0%")
                                    sessionIdle -> tr("5H 대기", "5H RDY")
                                    else -> "5H ${pct(sessionLeft)}"
                                },
                                style = type.labelMedium.telemetry(),
                                fontWeight = if (sessionExhausted) FontWeight.Bold else FontWeight.Medium,
                                color = if (sessionExhausted) colors.error else tokens.mutedInk,
                                maxLines = 1,
                            )
                        }
                        val nearestIso = nearestResetIso(weekly, session, weeklyOnly, sessionIdle, sessionLeft)
                        val cd = VerticalQuotaFormatting.compactCountdown(nearestIso, now)
                        if (cd.isNotBlank()) {
                            Text(cd, style = type.labelSmall.telemetry(), color = tokens.mutedInk, maxLines = 1)
                        }
                        if (extra.isNotEmpty()) {
                            Text(
                                tr("+${extra.size}창", "+${extra.size}"),
                                style = type.labelSmall.telemetry(),
                                color = quotaBrandInk(acc.provider, tokens.dark),
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                            )
                        }
                    }
                }
                Icon(Icons.Default.ExpandMore, tr("펼치기", "Expand"), tint = colors.onSurfaceVariant, modifier = Modifier.size(18.dp))
            }
        } else {
            AccountCardHeader(
                provider = acc.provider,
                rank = rank,
                rawLabel = acc.label,
                tierLabel = acc.tierLabel,
                privacy = ui.privacy,
                maskMap = maskMap,
                active = acc.isActiveLocal,
                expanded = true,
            )

            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (weeklyOnly && acc.provider == Provider.Claude) No5hCapBadge()
                val renewText = if (acc.subscriptionEnded()) tr("구독 종료", "Ended")
                else (if (acc.autoRenew) tr("자동 갱신", "Auto-renews") else tr("구독 종료", "Ends")) +
                    acc.renewalDaysLeft?.let { " ${QuotasFormatting.dayBadge(it)}" }.orEmpty()
                StatusTag(renewText, if (acc.autoRenew) AgentInboxStatus.Idle else AgentInboxStatus.NeedsYou)

                acc.extraCreditsBalance?.takeIf { it > 0 }?.let { bal ->
                    val credit = if (acc.provider == Provider.Claude) usd(bal) else number(bal, 0)
                    StatusTag((if (acc.extraCreditsIsPrepaid) tr("선불 ", "Prepaid ") else tr("크레딧 ", "Credits ")) + credit)
                }
                acc.manualPromoCreditsUsd?.takeIf { it > 0 }?.let {
                    StatusTag(tr("프로모션 ${usd(it)}", "Promo ${usd(it)}"))
                }
                acc.perks?.takeIf { it.isNotEmpty() }?.let { PerksBadge(it, acc.tierLabel) }
                if (acc.syncFailed) StatusTag(tr("동기화 실패", "Sync failed"), AgentInboxStatus.NeedsYou)
            }

            val canStart5h = write && acc.startableWindowIds.isNotEmpty() && !weeklyOnly
            if (acc.windows.isNotEmpty()) {
                VerticalAccountWindowRack(
                    acc = acc,
                    weekly = weekly,
                    session = session,
                    extra = extra,
                    weeklyOnly = weeklyOnly,
                    protectedPct = protected,
                    brand = brand,
                    canStart5h = canStart5h,
                    now = now,
                )
            } else {
                Caption(tr("아직 한도 창 데이터가 없습니다.", "No quota windows reported yet."))
            }
            if (protected > 0.0) {
                ProtectedBadge(protected, recommendation?.eligibleRemainingPct)
                reserve?.protectedUntil?.let { Caption(tr("보호 종료 ", "Protected until ") + humanTime(it, now), maxLines = 1) }
                if (!ui.privacy) {
                    reserve?.note?.takeIf { it.isNotBlank() }?.let { Caption(it, maxLines = 2) }
                    recommendation?.policyNote?.takeIf { it.isNotBlank() && it != reserve?.note }?.let { Caption(it, maxLines = 2) }
                }
            }
        }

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
                                        Text(QuotasFormatting.maskLabel(reset.label, ui.privacy), style = type.labelLarge, fontWeight = FontWeight.SemiBold)
                                        Caption(tr("유효 만료: ", "Expires: ") + humanTime(reset.effectiveExpiresAt ?: reset.expiresAt, now))
                                        policyText(if (reset.cutoffBySubscription) "forfeit_on_cancel" else reset.survivalPolicy)?.let { Caption(it) }
                                    }
                                }
                            }
                        }
                    }
                }

                AccountActions(acc, ui, write, onActivate, onStart5h, onRefresh)
            }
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

private enum class Horizon(val label: String, val hours: Int) {
    SixHours("6H", 6), Day("24H", 24), Week("7D", 7 * 24), Fortnight("14D", 14 * 24), Month("30D", 30 * 24);

    val short get() = hours <= 24
    fun end(now: Instant, zone: ZoneId): Instant = if (short) now.plusSeconds(hours * 3600L)
        else now.atZone(zone).plusDays(hours / 24L).toInstant()
}

private val sessionResetKinds = setOf("session_reset", "five_hour_reset")
private val resetKinds = sessionResetKinds + setOf("weekly_reset", "global_reset")

internal fun RemoteTimelineEvent.isRecovery() = kind in resetKinds && at.length > 10

private data class Deadline(val event: RemoteTimelineEvent, val time: Instant, val day: Long, val position: Float) {
    val guide get() = event.accountId == null || event.kind == "global_reset" || event.kind == "promo_expiry"
}

private fun deadlines(events: List<RemoteTimelineEvent>, now: Instant, horizon: Horizon): List<Deadline> {
    val zone = ZoneId.systemDefault()
    val end = horizon.end(now, zone)
    val span = Duration.between(now, end).toMillis().toFloat()
    return events.mapNotNull { event ->
        val at = QuotasFormatting.instant(event.at, zone) ?: return@mapNotNull null
        val day = QuotasFormatting.calendarDays(now, at, zone)
        if (at > end || (at < now && !(day == 0L && event.at.length == 10))) return@mapNotNull null
        Deadline(event, at, day, (Duration.between(now, at).toMillis() / span).coerceIn(0f, 1f))
    }.sortedBy { it.time }
}

// Older timelines omit session resets. Use only reset times actually reported by the Mac.
internal fun timelineWithWindows(quotas: RemoteQuotas): List<RemoteTimelineEvent> {
    val seen = mutableSetOf<Triple<String?, Boolean, Long>>()
    val cutoffs = mutableMapOf<String, Instant>()
    val ends = mutableMapOf<String, RemoteTimelineEvent>()
    for (event in quotas.timeline) {
        val id = event.accountId ?: continue
        if (event.kind != "subscription_end" || event.at.length <= 10) continue
        cutoffs[id] = QuotasFormatting.instant(event.at) ?: continue
        ends[id] = event
    }
    return buildList {
        for (event in quotas.timeline) {
            val id = event.accountId
            if (event.kind == "subscription_end" && id != null && id in ends) continue
            if (event.kind in resetKinds) {
                for (timestamp in listOfNotNull(event.at, event.nominalAt)) {
                    val time = QuotasFormatting.instant(timestamp) ?: continue
                    seen.add(Triple(event.accountId, event.kind in sessionResetKinds, time.epochSecond))
                }
            }
            if (event.kind == "weekly_reset") {
                val at = QuotasFormatting.instant(event.at)
                val end = id?.let(ends::get)
                if (id != null && end != null && at != null && at >= cutoffs.getValue(id)) {
                    // The Mac's end value already includes the weekly loss and any forfeited credits.
                    ends[id] = end.copy(
                        nominalAt = event.nominalAt ?: event.at,
                        valueUsd = end.valueUsd ?: event.valueUsd,
                        remainingPercent = event.remainingPercent,
                        policyTag = end.policyTag ?: event.policyTag,
                        policyNote = end.policyNote ?: event.policyNote,
                    )
                    continue
                }
                if (event.policyTag == "forfeit_on_cancel" || event.policyTag == "forfeited_on_cancel") {
                    if (id != null && at != null && event.at.length > 10) cutoffs.putIfAbsent(id, at)
                    add(event.copy(kind = "weekly_expiry"))
                    continue
                }
            }
            // The Mac sends the billing date at noon UTC. Date-only events stay visible all day.
            add(if (event.kind == "renewal") event.copy(at = event.at.substringBefore('T')) else event)
        }
        addAll(ends.values)
        for (account in quotas.accounts) {
            if (!account.enabled || account.subscriptionEnded()) continue
            val cutoff = cutoffs[account.id]
            for (window in account.windows) {
                val session = isPrimary5hWindow(window)
                if (session && account.isWeeklyOnly()) continue
                if (!session && !isAggregateWeeklyWindow(window)) continue
                val at = window.resetsAt ?: continue
                val time = QuotasFormatting.instant(at) ?: continue
                if (cutoff != null && time >= cutoff) continue
                if (at.length == 10 || !seen.add(Triple(account.id, session, time.epochSecond))) continue
                val kind = if (session) "session_reset" else "weekly_reset"
                add(RemoteTimelineEvent(
                    id = "window:${account.id}:${window.id}:$at", kind = kind, at = at, title = window.label,
                    provider = account.provider, accountId = account.id, accountLabel = account.label,
                    remainingPercent = window.remaining(),
                ))
            }
        }
    }
}

@Composable
private fun markerColor(kind: String): Color = when (kind) {
    "global_reset", "subscription_end" -> colors.error
    "weekly_expiry", "banked_expiry", "credit_expiry", "perk_credit_expiry", "promo_expiry" -> amber()
    "renewal" -> StatusColors.ink(AgentInboxStatus.Working, LocalInstrumentTokens.current.dark)
    "weekly_reset", "final_cycle" -> colors.onSurface
    else -> colors.onSurfaceVariant
}

private fun eventGlyph(kind: String): String = when (kind) {
    "global_reset", "subscription_end" -> "■"
    "weekly_expiry", "banked_expiry", "credit_expiry", "perk_credit_expiry", "promo_expiry" -> "◆"
    "renewal" -> "●"
    "final_cycle" -> "▲"
    else -> "○"
}

private fun markerPriority(kind: String): Int = when (kind) {
    "weekly_reset" -> 0
    "final_cycle" -> 4
    "renewal" -> 1
    "weekly_expiry", "banked_expiry", "credit_expiry", "perk_credit_expiry", "promo_expiry" -> 2
    "subscription_end", "global_reset" -> 3
    else -> 1
}

@Composable
private fun DeadlinesPage(
    quotas: RemoteQuotas?,
    timeline: List<RemoteTimelineEvent>,
    maskMap: Map<String, String>,
    now: Instant,
    privacy: Boolean,
    onJumpToAccount: (String) -> Unit,
) {
    var horizon by rememberSaveable { mutableStateOf(Horizon.Fortnight) }
    var playhead by rememberSaveable(horizon) { mutableFloatStateOf(0f) }
    var selectedId by rememberSaveable(horizon) { mutableStateOf<String?>(null) }
    var byDate by rememberSaveable { mutableStateOf(false) }
    var selectedLaneKey by rememberSaveable(horizon) { mutableStateOf<String?>(null) }
    var showFullAgenda by rememberSaveable { mutableStateOf(false) }

    if (quotas == null) {
        Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
            Caption(tr("일정을 불러오는 중…", "Loading deadlines…"))
        }
        return
    }

    val accounts = remember(quotas.accounts) { quotas.accounts.associateBy { it.id } }
    val events = remember(timeline, accounts, now, horizon) {
        deadlines(timeline, now, horizon)
            .filter { accounts[it.event.accountId]?.enabled != false }
    }
    val resets = remember(events) { events.filter { it.event.isRecovery() } }
    val haptics = LocalHapticFeedback.current
    fun scrub(position: Float) {
        val previous = playhead
        val next = position.coerceIn(0f, 1f)
        if (resets.any { (previous < it.position) != (next < it.position) }) {
            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
        }
        playhead = next
        selectedId = resets.lastOrNull { it.position <= next }?.event?.id
    }
    fun select(item: Deadline) {
        if (horizon.short) scrub(item.position)
        selectedId = item.event.id
        selectedLaneKey = if (item.guide) "guides" else "acc_${item.event.accountId}"
    }
    val guides = remember(events) { events.filter { it.guide } }
    val sorted = remember(events, accounts, byDate) {
        val lanes = events.filterNot { it.guide }.groupBy { it.event.accountId }
        if (byDate) {
            lanes.entries.sortedBy { it.value.first().time }
        } else {
            lanes.entries.sortedWith(
                compareByDescending<Map.Entry<String?, List<Deadline>>> { accounts[it.key]?.burnScore ?: 0.0 }
                    .thenByDescending { accounts[it.key]?.tokenEstimate?.burnPlan?.pressureUsdPerDay ?: 0.0 }
                    .thenBy { it.value.first().time }
            )
        }
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "deadlines_controls") {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    Horizon.entries.forEach { choice ->
                        InstrumentKey(
                            onClick = { horizon = choice }, modifier = Modifier.weight(1f),
                            selected = horizon == choice, contentPadding = PaddingValues(2.dp),
                        ) { InstrumentLabel(choice.label) }
                    }
                }
                if (horizon.short) {
                    ResetSequencer(now, horizon, resets, playhead, ::scrub)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    PillSelect(tr("소진 우선", "Burn priority"), !byDate) { byDate = false }
                    PillSelect(tr("마감일 순", "By date"), byDate) { byDate = true }
                }
                FlowRow(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    LegendItem("▲", eventLabel("final_cycle"), markerColor("final_cycle"))
                    LegendItem("○", tr("5시간·주간 리셋", "5h / weekly reset"), markerColor("weekly_reset"))
                    LegendItem("◆", tr("주간 한도·리셋권·크레딧 만료", "Expiry"), markerColor("banked_expiry"))
                    LegendItem("■", tr("구독 종료", "Ends"), markerColor("subscription_end"))
                    LegendItem("●", tr("재결제", "Renewal"), markerColor("renewal"))
                }
                // Shared axis ruler shown ONCE above all lanes!
                TimelineAxisHeader(horizon)
            }
        }

        if (events.isEmpty()) {
            item(key = "deadlines_empty") {
                InstrumentModule { Caption(tr("선택한 기간에 일정이 없습니다.", "No deadlines in this range.")) }
            }
        } else {
            if (guides.isNotEmpty()) {
                item(key = "lane_guides") {
                    InstrumentModule(active = selectedLaneKey == "guides", onClick = { selectedLaneKey = if (selectedLaneKey == "guides") null else "guides" }) {
                        DeadlineLaneTrack(
                            provider = null,
                            rawLabel = tr("공통 글로벌 일정", "Global schedule"),
                            tierLabel = "",
                            privacy = false,
                            maskMap = maskMap,
                            entries = guides,
                            guides = emptyList(),
                            expanded = selectedLaneKey == "guides",
                            selectedId = selectedId, onSelect = ::select, short = horizon.short,
                        )
                        if (selectedLaneKey == "guides") {
                            guides.forEach { EventDetailCard(it, null, privacy, maskMap, selectedId == it.event.id) }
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
                InstrumentModule(
                    accent = provider?.brand, active = isExpanded,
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
                        selectedId = selectedId, onSelect = ::select, short = horizon.short,
                    )
                    if (isExpanded) {
                        entries.forEach { EventDetailCard(it, account, privacy, maskMap, selectedId == it.event.id) }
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
                            EventDetailCard(d, accounts[d.event.accountId], privacy, maskMap, selectedId == d.event.id)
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
private fun TimelineAxisHeader(horizon: Horizon) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 4.dp), horizontalArrangement = Arrangement.SpaceBetween) {
        InstrumentLabel(tr("지금", "Now"))
        InstrumentLabel(if (horizon.short) "+${horizon.hours / 2}H" else "+${number(horizon.hours / 48.0)}D")
        InstrumentLabel("+${horizon.label}")
    }
}

private val clockFormatter = DateTimeFormatter.ofPattern("HH:mm", Locale.ROOT)
private fun clockTime(instant: Instant) = instant.atZone(ZoneId.systemDefault()).format(clockFormatter)

@Composable
private fun ResetSequencer(
    now: Instant,
    horizon: Horizon,
    resets: List<Deadline>,
    playhead: Float,
    onScrub: (Float) -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val scrub by rememberUpdatedState(onScrub)
    val recovered = resets.count { it.position <= playhead }
    val next = resets.getOrNull(recovered)
    val cursor = now.plusSeconds((horizon.hours * 3600L * playhead).roundToLong())
    val readout = tr("리셋 $recovered/${resets.size}", "Resets $recovered/${resets.size}")
    val detail = when {
        next != null -> listOfNotNull(
            tr("다음 회복", "Next recovery"), next.event.provider?.name, eventLabel(next.event.kind), humanTime(next.event.at, now),
        ).joinToString(" · ")
        resets.isEmpty() -> tr("예정된 리셋 없음", "No scheduled resets")
        else -> tr("마지막 리셋 ", "Last reset ") + humanTime(resets.last().event.at, now)
    }
    InstrumentWell(spacing = 2.dp) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            InstrumentLabel(tr("리셋 예상 시각", "Reset sequencer"))
            TnumText(clockTime(cursor) + " · " + readout)
        }
        Canvas(
            Modifier.fillMaxWidth().height(48.dp)
                .semantics {
                    contentDescription = "${clockTime(cursor)}, $readout, $detail"
                    progressBarRangeInfo = ProgressBarRangeInfo(playhead, 0f..1f)
                    setProgress { value ->
                        if (!value.isFinite() || value.coerceIn(0f, 1f) == playhead) false
                        else {
                            scrub(value)
                            true
                        }
                    }
                }
                .pointerInput(horizon) {
                    detectTapGestures { if (size.width > 0) scrub(it.x / size.width) }
                }
                .pointerInput(horizon) {
                    detectHorizontalDragGestures(onDragStart = { if (size.width > 0) scrub(it.x / size.width) }) { change, _ ->
                        change.consume()
                        if (size.width > 0) scrub(change.position.x / size.width)
                    }
                }
        ) {
            val y = center.y
            val x = playhead * size.width
            drawLine(tokens.border, Offset(0f, y), Offset(size.width, y), 4.dp.toPx())
            drawLine(tokens.ink, Offset(0f, y), Offset(x, y), 4.dp.toPx())
            for (step in 0..24) {
                val tick = size.width * step / 24f
                val height = if (step % 4 == 0) 8.dp.toPx() else 4.dp.toPx()
                drawLine(tokens.mutedInk, Offset(tick, y + 4.dp.toPx()), Offset(tick, y + height + 4.dp.toPx()), 1.dp.toPx())
            }
            resets.forEach {
                val at = it.position * size.width
                drawLine(if (it.position <= playhead) tokens.signalOrange else tokens.ink,
                    Offset(at, y - 13.dp.toPx()), Offset(at, y + 2.dp.toPx()), 2.dp.toPx())
            }
            drawLine(tokens.signalOrange, Offset(x, 0f), Offset(x, size.height), 2.dp.toPx())
            drawCircle(tokens.ink, 5.dp.toPx(), Offset(x, y))
            drawCircle(tokens.signalOrange, 3.dp.toPx(), Offset(x, y))
        }
        Caption(detail)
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
    selectedId: String?,
    onSelect: (Deadline) -> Unit,
    short: Boolean,
) {
    val brand = provider?.brand ?: colors.primary
    val track = colors.surfaceContainerHighest
    val surfaceBg = colors.surface
    val signal = LocalInstrumentTokens.current.signalOrange
    val marks = entries.sortedBy { if (it.event.id == selectedId) Int.MAX_VALUE else markerPriority(it.event.kind) }.map {
        Triple(it.position, it.event.kind, if (it.event.id == selectedId) signal else markerColor(it.event.kind))
    }
    val guideMarks = guides.map { it.position to markerColor(it.event.kind) }
    val weeklyStop = entries.firstOrNull {
        it.event.kind == "weekly_reset" || it.event.kind == "weekly_expiry" || it.event.kind == "final_cycle" ||
            (it.event.kind == "subscription_end" && it.event.nominalAt != null)
    } ?: entries.first()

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
            val inset = minOf(8.dp.toPx(), size.width / 2f)
            fun x(f: Float) = inset + f * (size.width - 2 * inset)
            val h = 6.dp.toPx()
            val top = center.y - h / 2f

            drawLine(track, Offset(x(0.5f), 2.dp.toPx()), Offset(x(0.5f), size.height - 2.dp.toPx()), 1.dp.toPx())
            drawRoundRect(track, Offset(0f, top), Size(size.width, h), CornerRadius(h / 2f))
            drawRoundRect(brand.copy(alpha = 0.35f), Offset(0f, top), Size(x(weeklyStop.position), h), CornerRadius(h / 2f))

            guideMarks.forEach { (f, c) ->
                drawLine(c.copy(alpha = 0.55f), Offset(x(f), 0f), Offset(x(f), size.height), 1.dp.toPx())
            }

            // Offset colliding event markers without moving the selected event off the track.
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
                    "weekly_expiry", "banked_expiry", "credit_expiry", "promo_expiry" -> {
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
                    "final_cycle" -> {
                        drawCircle(surfaceBg, r * 1.4f, Offset(cx, cy))
                        drawPath(Path().apply {
                            moveTo(cx, cy - r * 1.2f)
                            lineTo(cx - r, cy + r)
                            lineTo(cx + r, cy + r)
                            close()
                        }, c)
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
            entries.forEach { d ->
                val selected = selectedId == d.event.id
                val tone = if (selected) instrumentTokens(false).ink else markerColor(d.event.kind)
                Surface(
                    modifier = Modifier.clip(RoundedCornerShape(5.dp)).clickable(role = Role.Button) { onSelect(d) },
                    shape = RoundedCornerShape(5.dp), color = if (selected) signal else colors.surface,
                    contentColor = if (selected) tone else colors.onSurface,
                    border = BorderStroke(1.dp, if (selected) signal else colors.outlineVariant),
                ) {
                    Row(
                        Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(eventGlyph(d.event.kind), color = tone, fontSize = 10.sp, fontWeight = FontWeight.Bold)
                        Text(eventLabel(d.event.kind), style = type.labelSmall)
                        TnumText(
                            if (short && d.event.at.length > 10) clockTime(d.time) else QuotasFormatting.dayBadge(d.day),
                            style = type.labelSmall, color = tone,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun EventDetailCard(
    item: Deadline, account: RemoteAccountCard?, privacy: Boolean, maskMap: Map<String, String>, selected: Boolean,
) {
    val event = item.event
    val provider = account?.provider ?: event.provider
    val weekly = account?.tokenEstimate?.takeIf { event.kind == "weekly_reset" || event.kind == "weekly_expiry" }
    val signal = LocalInstrumentTokens.current.signalOrange
    val amount = valueSummary(event.valueUsd ?: weekly?.remainingWeeklyValueUsd, event.tokens ?: weekly?.remainingWeeklyTokens)
    Surface(
        shape = RoundedCornerShape(10.dp),
        color = colors.surfaceContainerLow,
        border = if (selected) BorderStroke(2.dp, signal) else BorderStroke(1.dp, colors.outlineVariant),
    ) {
        Column(Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(eventGlyph(event.kind), color = if (selected) signal else markerColor(event.kind), fontWeight = FontWeight.Bold)
                Text(eventLabel(event.kind), style = type.labelLarge, fontWeight = FontWeight.Bold)
                if (provider != null) ProviderTag(provider)
            }
            val label = account?.label ?: event.accountLabel
            if (label.isNotBlank()) AccountDisplayName(label, privacy, maskMap, fontSizeSp = 13)
            TnumText(humanTime(event.at) + "  ·  " + QuotasFormatting.dayBadge(item.day), style = type.labelMedium)
            if (amount != "—") {
                Caption(tr("기한 내 사용 가능 가치: ", "Value before deadline: ") + amount)
            }
            if (event.kind == "subscription_end" && event.nominalAt != null) Caption(eventLabel("weekly_expiry"))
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

private fun rangeName(range: String, korean: Boolean = Locale.getDefault().language == "ko") = when (range) {
    "7d", "14d", "30d", "90d" -> if (korean) "${range.dropLast(1)}일" else range
    "365d" -> if (korean) "1년" else "1y"
    "3y" -> if (korean) "3년" else "3y"
    else -> if (korean) "전체" else "All"
}

internal fun analyticsSessionCount(analytics: RemoteUsageAnalytics, korean: Boolean = Locale.getDefault().language == "ko"): String {
    val period = rangeName(analytics.range, korean)
    val count = analytics.totalSessions30d
    return if (korean) "$period 세션 ${count}개" else "$period: $count " + if (count == 1) "session" else "sessions"
}

@Composable
private fun AnalyticsPage(
    quotas: RemoteQuotas?,
    ranks: Map<String, Int>,
    byId: Map<String, RemoteAccountCard>,
    sharedSlotLetters: Map<String, String>,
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
            InstrumentModule {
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
                    InteractiveUsageBarChart(analytics, quotas?.generatedAt)

                    Caption(
                        listOfNotNull(
                            analyticsSessionCount(analytics),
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
                    val ceiling = VerticalQuotaFormatting.roiAxisCeiling(
                        sorted.mapNotNull { it.utilizationPct?.takeUnless { _ -> it.status == "measuring" } }.maxOrNull() ?: 100.0
                    )
                    if (sorted.isEmpty()) {
                        item { Caption(tr("이 기간에 계정 기록이 없습니다.", "No account data for this period.")) }
                    } else {
                        val shortById = HashMap<String, String>(sorted.size)
                        for (p in Provider.entries) {
                            val entries = sorted.filter { it.provider == p }.map { Triple(it.accountId, it.label, it.tierLabel) }
                            shortById.putAll(VerticalQuotaFormatting.assignProviderShortLabels(entries, sharedSlotLetters, privacy))
                        }
                        val roiCols = sorted.map { row ->
                            val util = row.utilizationPct?.takeUnless { row.status == "measuring" }
                            val slot = sharedSlotLetters[row.accountId] ?: "A"
                            val shownName = if (privacy) {
                                val alias = maskMap[row.label.trim()] ?: QuotasFormatting.maskLabel(row.label, true)
                                listOfNotNull("${quotaServiceName(row.provider)} $slot", alias.ifBlank { null }).joinToString(" · ")
                            } else row.label
                            RoiConsoleColumn(
                                key = "roi_acc_${row.accountId}",
                                provider = row.provider,
                                shortLabel = shortById[row.accountId] ?: slot,
                                fullTitle = shownName.ifBlank { quotaServiceName(row.provider) },
                                utilizationPct = util,
                                utilizedText = usd(row.utilizedUsd),
                                detailLeft = tr("${usd(row.utilizedUsd)} 활용 · ${usd(row.idleUsd)} 미사용", "${usd(row.utilizedUsd)} used · ${usd(row.idleUsd)} idle"),
                                detailRight = tr("구독 ${usd(row.periodSubscriptionUsd)} · 활동 ${row.activeDays}일", "Sub ${usd(row.periodSubscriptionUsd)} · ${row.activeDays}d"),
                                isActiveMac = byId[row.accountId]?.isActiveLocal == true,
                            )
                        }
                        item(key = "roi_console_accounts") {
                            VerticalRoiConsole(consoleId = "roi_accounts", columns = roiCols)
                        }
                    }
                    items(sorted, key = { "eff_acc_${it.accountId}" }) { row ->
                        EfficiencyAccountCard(
                            row = row,
                            rank = ranks[row.accountId],
                            slotLetter = sharedSlotLetters[row.accountId],
                            ceilingPct = ceiling,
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
                    val ceiling = VerticalQuotaFormatting.roiAxisCeiling(
                        sorted.mapNotNull { it.utilizationPct?.takeUnless { _ -> it.status == "measuring" } }.maxOrNull() ?: 100.0
                    )
                    if (sorted.isEmpty()) {
                        item { Caption(tr("이 기간에 서비스 기록이 없습니다.", "No service data for this period.")) }
                    } else {
                        val roiCols = sorted.map { row ->
                            val util = row.utilizationPct?.takeUnless { row.status == "measuring" }
                            RoiConsoleColumn(
                                key = "roi_srv_${row.provider.name}",
                                provider = row.provider,
                                shortLabel = quotaServiceName(row.provider),
                                fullTitle = if (row.provider == Provider.Codex) "OpenAI Codex" else quotaServiceName(row.provider),
                                utilizationPct = util,
                                utilizedText = usd(row.utilizedUsd),
                                detailLeft = tr("${usd(row.utilizedUsd)} 활용 · ${usd(row.idleUsd)} 미사용", "${usd(row.utilizedUsd)} used · ${usd(row.idleUsd)} idle"),
                                detailRight = tr("API ${usd(row.apiUsd)} · 세션 ${row.sessions}개", "API ${usd(row.apiUsd)} · ${row.sessions} sessions"),
                            )
                        }
                        item(key = "roi_console_services") {
                            VerticalRoiConsole(consoleId = "roi_services", columns = roiCols)
                        }
                    }
                    items(sorted, key = { "eff_srv_${it.provider.name}" }) { row ->
                        EfficiencyServiceCard(row, ceiling)
                    }
                }
                Breakdown.Model -> {
                    val sorted = analytics.topModels.sortedByDescending { it.apiUsd }
                    val maxUsd = sorted.maxOfOrNull { it.apiUsd }?.coerceAtLeast(0.01) ?: 1.0
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 모델 기록이 없습니다.", "No model data for this period.")) }
                    items(sorted, key = { "eff_mdl_${it.provider.name}_${it.model}_${it.speedTier.orEmpty()}" }) { row ->
                        SpendBreakdownCard(row.provider, row.model, row.apiUsd, row.tokens, (row.apiUsd / maxUsd * 100.0).coerceIn(4.0, 100.0), TextOverflow.Ellipsis) {
                            row.speedTier?.takeIf(String::isNotBlank)?.let { StatusTag(it) }
                        }
                    }
                }
                Breakdown.Project -> {
                    val sorted = analytics.topProjects.sortedByDescending { it.apiUsd }
                    val maxUsd = sorted.maxOfOrNull { it.apiUsd }?.coerceAtLeast(0.01) ?: 1.0
                    if (sorted.isEmpty()) item { Caption(tr("이 기간에 프로젝트 기록이 없습니다.", "No project data for this period.")) }
                    items(sorted, key = { "eff_prj_${it.provider.name}_${it.project}" }) { row ->
                        SpendBreakdownCard(
                            row.provider, QuotasFormatting.maskLabel(row.project, privacy), row.apiUsd, row.tokens,
                            (row.apiUsd / maxUsd * 100.0).coerceIn(4.0, 100.0), TextOverflow.MiddleEllipsis,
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
    sharePct: Double,
    titleOverflow: TextOverflow,
    badge: @Composable () -> Unit,
) {
    val tokensTheme = LocalInstrumentTokens.current
    val brand = providerMeterColor(provider, tokensTheme.dark)
    InstrumentModule(accent = brand, padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            VerticalLedMeter(
                remaining = sharePct,
                color = brand,
                barWidth = 10.dp,
                barHeight = 40.dp,
                segments = 8,
                showPinGutter = false,
            )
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

internal fun chartBreakEven(analytics: RemoteUsageAnalytics, generatedAt: String?, bucketDays: Double): Double {
    if (!analytics.periodSubscriptionUsd.isFinite() || analytics.periodSubscriptionUsd <= 0.0) return 0.0
    val periodDays = when (analytics.range) {
        "30d" -> 30.0
        "90d" -> 90.0
        "365d" -> 365.0
        else -> {
            // archiveDays counts populated dates only. Subscription costs accrue across gaps too.
            val start = QuotasFormatting.instant(analytics.archiveSince, ZoneOffset.UTC) ?: return 0.0
            val end = QuotasFormatting.instant(generatedAt, ZoneOffset.UTC) ?: return 0.0
            QuotasFormatting.calendarDays(start, end, ZoneOffset.UTC).coerceAtLeast(0L) + 1.0
        }
    }
    return analytics.periodSubscriptionUsd / periodDays * bucketDays
}

@Composable
private fun InteractiveUsageBarChart(analytics: RemoteUsageAnalytics, generatedAt: String?) {
    val buckets = analytics.chartBuckets
    if (buckets.isEmpty()) {
        Caption(tr("이 기간에 표시할 그래프 데이터가 없습니다.", "No chart buckets for this period."))
        return
    }
    var selectedKey by rememberSaveable(analytics.range) { mutableStateOf<String?>(null) }
    val index = buckets.indexOfFirst { it.key == selectedKey }.takeIf { it >= 0 } ?: buckets.lastIndex
    val bucket = buckets[index]

    val bucketDays = when (buckets.firstOrNull()?.granularity) {
        "month" -> 30.4375
        "week" -> 7.0
        else -> 1.0
    }
    val breakEvenPerBucket = chartBreakEven(analytics, generatedAt, bucketDays)
    val peak = remember(buckets, breakEvenPerBucket) {
        niceAxisCeiling(maxOf(buckets.maxOf { it.apiUsd }, breakEvenPerBucket * 1.15))
    }

    val barFill = LocalInstrumentTokens.current.ink
    val selectedFill = LocalInstrumentTokens.current.signalOrange
    val gridColor = colors.outlineVariant.copy(alpha = 0.55f)
    val breakEvenColor = amber()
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
                color = barFill,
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
                val barW = minOf(step * 0.70f, 18.dp.toPx()).coerceAtLeast(1f)

                for (g in 0..2) {
                    val y = baseline - chartH * (g / 2f)
                    drawLine(gridColor, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
                }

                buckets.forEachIndexed { i, b ->
                    val cx = (i + 0.5f) * step
                    val h = ((b.apiUsd / peak).coerceIn(0.0, 1.0) * chartH).toFloat()
                    if (i == index) {
                        drawRoundRect(
                            selectedFill.copy(alpha = 0.14f),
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
    slotLetter: String?,
    ceilingPct: Double,
    isActiveLocal: Boolean,
    privacy: Boolean,
    maskMap: Map<String, String>,
) {
    val dark = LocalInstrumentTokens.current.dark
    val brand = providerMeterColor(row.provider, dark)
    InstrumentModule(accent = brand, padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)) {
        RoiProgressBody(
            brand = brand,
            status = row.status,
            utilizationPct = row.utilizationPct,
            ceilingPct = ceilingPct,
            utilizedUsd = row.utilizedUsd,
            idleUsd = row.idleUsd,
            footer = tr("구독 ${usd(row.periodSubscriptionUsd)} · 활동 ${row.activeDays}일", "Sub ${usd(row.periodSubscriptionUsd)} · ${row.activeDays}d"),
            showMeasuringSpinner = true,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    rank?.let {
                        TnumText("#$it", style = type.labelSmall, color = quotaBrandInk(row.provider, dark), fontWeight = FontWeight.Bold)
                    }
                    if (privacy && slotLetter != null) {
                        TnumText(slotLetter, style = type.labelSmall, color = colors.onSurfaceVariant, fontWeight = FontWeight.Bold)
                    }
                    AccountDisplayName(row.label, privacy, maskMap, Modifier.weight(1f), fontSizeSp = 14)
                    if (isActiveLocal) HardwareLed(StatusColors.Done, size = 7.dp)
                }
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    QuotaEmblem(row.provider, size = 12.dp)
                    Text(
                        listOfNotNull(quotaServiceName(row.provider), row.tierLabel.ifBlank { null }).joinToString(" · "),
                        style = type.bodySmall,
                        color = colors.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun EfficiencyServiceCard(row: RemoteProviderSpend, ceilingPct: Double) {
    val brand = providerMeterColor(row.provider, LocalInstrumentTokens.current.dark)
    InstrumentModule(accent = brand, padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)) {
        RoiProgressBody(
            brand = brand,
            status = row.status,
            utilizationPct = row.utilizationPct,
            ceilingPct = ceilingPct,
            utilizedUsd = row.utilizedUsd,
            idleUsd = row.idleUsd,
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
    ceilingPct: Double,
    utilizedUsd: Double,
    idleUsd: Double,
    footer: String,
    showMeasuringSpinner: Boolean,
    header: @Composable RowScope.() -> Unit,
) {
    val utilization = utilizationPct?.takeUnless { status == "measuring" }
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        VerticalRoiMeter(
            utilizationPct = utilization,
            color = brand,
            ceilingPct = ceilingPct,
            barWidth = 14.dp,
            barHeight = 52.dp,
            segments = 8,
            showBreakEvenLine = true,
        )
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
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
                            StatusTag(tr("$multiple 본전", "$multiple ROI"), AgentInboxStatus.DoneUnread)
                        }
                        TnumText(pct(utilization), style = type.titleMedium, fontWeight = FontWeight.Bold)
                    }
                }
            }
            Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                TnumText(
                    tr("${usd(utilizedUsd)} 활용 · ${usd(idleUsd)} 미사용", "${usd(utilizedUsd)} used · ${usd(idleUsd)} idle"),
                    style = type.labelSmall,
                )
                Caption(footer, maxLines = 1)
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers & Alert Settings Dialog
// ─────────────────────────────────────────────────────────────────────────────

private fun eventLabel(kind: String): String = when (kind) {
    "session_reset", "five_hour_reset" -> tr("5시간 리셋", "5h reset")
    "weekly_reset" -> tr("주간 리셋", "Weekly reset")
    "weekly_expiry" -> tr("유료 요금제의 주간 한도 만료", "Paid weekly quota expires")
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
    prefs: (Boolean?, Boolean?, Boolean?) -> Unit,
    permission: () -> Unit,
    updateReminder: (Boolean, List<Int>) -> Unit,
    resetReminderMinutes: () -> Unit,
    close: () -> Unit,
    onSendTestBankedResetReminder: () -> Boolean = { false },
    onToggleMinute: ((Int) -> Unit)? = null,
    onAddMinute: ((Int) -> Unit)? = null,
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
                            InstrumentKey(permission, primary = true) { Text(tr("알림 권한 허용하기", "Allow notifications")) }
                        }
                    }
                }
                SettingSwitchRow(
                    tr("작업 완료 · 승인 요청 알림", "Task done & approval alerts"),
                    ui.notifySessionDone,
                    tr("원격 스레드 응답 완료 및 도구 승인 요청", "Turn completion and tool approval requests"),
                ) { prefs(it, null, null) }
                SettingSwitchRow(
                    tr("한도 및 계정 전환 알림", "Quota and account switching alerts"),
                    ui.notifyQuotaReset,
                    tr("5h/주간 리셋, 카운트다운, 리셋권 만료 (뉴스 제외)", "5h/weekly resets, countdowns, banked resets (no news)"),
                ) { prefs(null, it, null) }
                SettingSwitchRow(
                    tr("화면 잠금 중에도 실시간 알림 유지", "Keep live alerts while locked"),
                    ui.backgroundKeepAlive,
                    if (ui.backgroundKeepAlive) {
                        tr("켜짐 · 화면 잠금 중에도 저전력 연결을 유지합니다", "On · Keeps a low-power connection while locked")
                    } else {
                        tr("꺼짐 (배터리 절약 · 권장) · 앱을 닫으면 15초 후 연결을 종료합니다", "Off (battery saver · recommended) · Disconnects 15s after leaving the app")
                    },
                ) { prefs(null, null, it) }
                BatteryOptimizationButton(backgroundKeepAlive = ui.backgroundKeepAlive)
                HorizontalDivider(color = colors.outlineVariant)
                SettingSwitchRow(
                    tr("리셋권 Mac 오픈 리마인드 알람", "Banked reset Mac-open reminders"),
                    ui.notifyBankedResetReminder,
                    tr(
                        "Mac과 실시간 연결되어 있지 않거나 앱을 닫아두어도, 리셋권 자동 사용 시각 전에 휴대폰 자체 알람으로 \"Mac을 열어두세요\" 리마인드를 울려줍니다 (기본 1시간 · 30분 · 15분 · 3분 전).",
                        "Even when disconnected from Mac or closed, fires local phone alarms before a banked reset auto-redeems to remind you to open your Mac (1h · 30m · 15m · 3m before by default).",
                    ),
                    subtitleMaxLines = 6,
                ) { updateReminder(it, ui.bankedResetReminderMinutes) }
                AnimatedVisibility(visible = ui.notifyBankedResetReminder) {
                    BankedResetReminderConfigurator(
                        ui,
                        onUpdate = updateReminder,
                        onResetMinutes = resetReminderMinutes,
                        onSendTestBankedResetReminder = onSendTestBankedResetReminder,
                        onToggleMinute = onToggleMinute,
                        onAddMinute = onAddMinute,
                    )
                }
                HorizontalDivider(color = colors.outlineVariant)
                val (alertTitle, alertSubtitle) = QuotasFormatting.masterAlertText()
                SettingSwitchRow(
                    alertTitle,
                    ui.quotas?.notificationsEnabled == true,
                    alertSubtitle,
                    enabled = write && ui.quotas != null && !ui.togglingNotifications,
                    subtitleMaxLines = 6,
                    change = mac,
                )
            }
        },
        confirmButton = { TextButton(close) { Text(tr("닫기", "Close")) } },
    )
}

private fun canScheduleExactAlarms(context: Context): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
        runCatching { context.getSystemService(AlarmManager::class.java)?.canScheduleExactAlarms() }.getOrNull() == true

/**
 * Interval picker for the reminder alarms. The on/off switch belongs to the caller.
 * Without [onToggleMinute] or [onAddMinute], that edit goes to [onUpdate] as a whole list built from [ui].
 */
@Composable
internal fun BankedResetReminderConfigurator(
    ui: QuotasUiState,
    onUpdate: (enabled: Boolean, minutes: List<Int>) -> Unit,
    onResetMinutes: () -> Unit,
    modifier: Modifier = Modifier,
    onSendTestBankedResetReminder: () -> Boolean = { false },
    onToggleMinute: ((Int) -> Unit)? = null,
    onAddMinute: ((Int) -> Unit)? = null,
) {
    val tokens = LocalInstrumentTokens.current
    var testFeedback by remember { mutableStateOf<String?>(null) }
    var testFailed by remember { mutableStateOf(false) }
    var testFeedbackSeq by remember { mutableIntStateOf(0) }
    LaunchedEffect(testFeedbackSeq) {
        // A failure says what to fix, so it stays until the next tap or until the permission changes.
        if (testFeedback != null && !testFailed) {
            delay(3_500)
            testFeedback = null
        }
    }
    LaunchedEffect(ui.notificationPermissionGranted) {
        if (testFailed) testFeedback = null
    }
    val selected = remember(ui.bankedResetReminderMinutes) {
        BankedResetReminderRules.normalizeLeadMinutes(ui.bankedResetReminderMinutes)
    }
    val options = remember(selected) {
        BankedResetReminderRules.normalizeLeadMinutes(BankedResetReminderRules.PRESET_LEAD_MINUTES + selected)
    }
    var lastIntervalHint by remember(selected) { mutableStateOf(false) }
    Surface(
        modifier.fillMaxWidth(),
        shape = RoundedCornerShape(10.dp),
        color = tokens.surface,
        contentColor = tokens.ink,
        border = BorderStroke(1.dp, tokens.border),
    ) {
        Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            // First, because without it the times below are only approximate.
            ExactAlarmAssist()
            ui.nextBankedResetReminderAtMs?.takeIf { it > System.currentTimeMillis() }?.let { nextAt ->
                Row(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(Icons.Default.NotificationsActive, null, Modifier.size(16.dp))
                    Text(
                        tr("다음 예정 알람 · ${humanTimeMillis(nextAt)}", "Next reminder · ${humanTimeMillis(nextAt)}"),
                        Modifier.weight(1f),
                        style = type.bodySmall,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
            FlowRow(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                options.forEach { minutes ->
                    val on = minutes in selected
                    ReminderLeadChip(
                        label = formatReminderLeadMinute(minutes),
                        selected = on,
                        removable = minutes !in BankedResetReminderRules.PRESET_LEAD_MINUTES,
                    ) {
                        when {
                            // Removing it would turn reminders off and collapse this picker under the finger.
                            on && selected.size == 1 -> lastIntervalHint = true
                            onToggleMinute != null -> onToggleMinute(minutes)
                            else -> onUpdate(true, if (on) selected - minutes else selected + minutes)
                        }
                    }
                }
            }
            if (lastIntervalHint) {
                Box(Modifier.semantics { liveRegion = LiveRegionMode.Polite }) {
                    Caption(
                        tr(
                            "간격은 최소 1개 필요합니다. 알람을 끄려면 위 스위치를 사용하세요.",
                            "Keep at least one interval. Use the switch above to turn reminders off.",
                        ),
                        maxLines = 3,
                    )
                }
            }
            ReminderCustomMinuteInput { minutes ->
                if (onAddMinute != null) onAddMinute(minutes)
                else onUpdate(true, BankedResetReminderRules.normalizeLeadMinutes(selected + minutes))
            }
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                FlowRow(
                    Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (selected != BankedResetReminderRules.DEFAULT_LEAD_MINUTES) {
                        ReminderActionChip(Icons.Default.Refresh, tr("기본값 (60·30·15·3분)", "Default (60·30·15·3m)"), onResetMinutes)
                    }
                    ReminderActionChip(Icons.Default.Notifications, tr("테스트 리마인드 알림 보내기", "Send test reminder")) {
                        val sent = onSendTestBankedResetReminder()
                        testFailed = !sent
                        // Chosen at the tap, so granting the permission meanwhile does not rewrite the message.
                        testFeedback = when {
                            sent -> tr(
                                "테스트 알림을 보냈습니다. 상단 배너·알림창을 확인하세요.",
                                "Test reminder sent — check your notification shade.",
                            )
                            !ui.notificationPermissionGranted -> tr(
                                "알림 권한을 허용한 뒤 다시 눌러 주세요.",
                                "Allow notification permission first, then tap again.",
                            )
                            else -> tr(
                                "알림을 보내지 못했습니다. Android 설정에서 nocap 알림이 켜져 있는지 확인하세요.",
                                "Could not send it. Check that nocap notifications are on in Android settings.",
                            )
                        }
                        testFeedbackSeq++
                    }
                }
                testFeedback?.let { message ->
                    Box(Modifier.semantics { liveRegion = LiveRegionMode.Polite }) {
                        Caption(message, color = if (testFailed) colors.error else colors.onSurfaceVariant, maxLines = 3)
                    }
                }
            }
        }
    }
}

/** An action beside the interval chips. Long labels wrap inside the chip rather than clip in a narrow dialog. */
@Composable
private fun ReminderActionChip(icon: ImageVector, label: String, onClick: () -> Unit) {
    val tokens = LocalInstrumentTokens.current
    val shape = RoundedCornerShape(8.dp)
    Surface(
        Modifier.clip(shape).clickable(role = Role.Button, onClick = onClick),
        shape = shape,
        color = tokens.surface,
        contentColor = tokens.ink,
        border = BorderStroke(1.dp, tokens.border),
    ) {
        Row(
            Modifier.heightIn(min = 32.dp).padding(horizontal = 9.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(icon, null, Modifier.size(14.dp))
            Text(label, style = type.labelMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }
}

@Composable
private fun ReminderLeadChip(label: String, selected: Boolean, removable: Boolean, onToggle: () -> Unit) {
    val tokens = LocalInstrumentTokens.current
    val shape = RoundedCornerShape(8.dp)
    // A clickable Surface would reserve 48dp per chip. The pointer target still extends past these bounds.
    val action = if (removable) {
        Modifier.clickable(onClickLabel = tr("삭제", "Remove"), role = Role.Button, onClick = onToggle)
    } else {
        Modifier.toggleable(selected, role = Role.Checkbox) { onToggle() }
    }
    Surface(
        Modifier.clip(shape).then(action),
        shape = shape,
        color = if (selected) tokens.ink else tokens.surface,
        contentColor = if (selected) tokens.surface else tokens.ink,
        border = BorderStroke(1.dp, if (selected) tokens.ink else tokens.border),
    ) {
        Row(
            Modifier.heightIn(min = 32.dp).padding(horizontal = 9.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(label, style = type.labelMedium, maxLines = 1, softWrap = false)
            if (removable) Icon(Icons.Default.Close, null, Modifier.size(13.dp))
        }
    }
}

@Composable
private fun ReminderCustomMinuteInput(onAdd: (Int) -> Unit) {
    val tokens = LocalInstrumentTokens.current
    val focusManager = LocalFocusManager.current
    var input by rememberSaveable { mutableStateOf("") }
    val minutes = input.toIntOrNull()
        ?.takeIf { it in BankedResetReminderRules.MIN_LEAD_MINUTES..BankedResetReminderRules.MAX_LEAD_MINUTES }
    val invalid = input.isNotEmpty() && minutes == null
    val submit: () -> Unit = {
        if (minutes != null) {
            onAdd(minutes)
            input = ""
            focusManager.clearFocus()
        }
    }
    val fieldLabel = tr("알람 간격 직접 입력, 분 단위", "Custom reminder interval in minutes")
    val scope = rememberCoroutineScope()
    val bringIntoViewRequester = remember { BringIntoViewRequester() }
    var focused by remember { mutableStateOf(false) }
    LaunchedEffect(invalid) {
        // The caption appears after the focus scroll, so scroll again once it has been laid out.
        if (invalid && focused) {
            withFrameNanos {}
            bringIntoViewRequester.bringIntoView()
        }
    }
    Column(
        Modifier.bringIntoViewRequester(bringIntoViewRequester),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Surface(
                Modifier.weight(1f),
                shape = RoundedCornerShape(8.dp),
                color = tokens.well,
                contentColor = tokens.ink,
                border = BorderStroke(1.dp, if (invalid) colors.error else tokens.border),
            ) {
                BasicTextField(
                    value = input,
                    onValueChange = { typed -> input = typed.filter { it in '0'..'9' }.take(4) },
                    modifier = Modifier.fillMaxWidth()
                        .onFocusChanged { state ->
                            focused = state.isFocused
                            if (state.isFocused) scope.launch {
                                delay(180) // The keyboard is still resizing the dialog.
                                bringIntoViewRequester.bringIntoView()
                            }
                        }
                        .semantics { contentDescription = fieldLabel },
                    singleLine = true,
                    textStyle = type.bodySmall.copy(color = tokens.ink),
                    cursorBrush = SolidColor(tokens.ink),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions(
                        // With nothing typed, Done only closes the keyboard.
                        onDone = { if (input.isEmpty()) focusManager.clearFocus() else submit() },
                    ),
                    decorationBox = { field ->
                        Row(
                            Modifier.heightIn(min = 38.dp).padding(horizontal = 10.dp),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                                if (input.isEmpty()) {
                                    Text(
                                        tr("+ 직접 입력 (1~1440분)", "+ Custom (1–1440m)"),
                                        color = tokens.mutedInk,
                                        style = type.bodySmall,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                field()
                            }
                            if (input.isNotEmpty()) {
                                Text(tr("분 전", "m"), color = tokens.mutedInk, style = type.bodySmall, maxLines = 1, softWrap = false)
                            }
                        }
                    },
                )
            }
            val buttonShape = RoundedCornerShape(8.dp)
            val enabled = minutes != null
            Surface(
                Modifier.clip(buttonShape).clickable(enabled = enabled, role = Role.Button, onClick = submit),
                shape = buttonShape,
                color = if (enabled) tokens.ink else tokens.well,
                contentColor = if (enabled) tokens.surface else tokens.mutedInk,
                border = BorderStroke(1.dp, if (enabled) tokens.ink else tokens.border),
            ) {
                Row(
                    Modifier.heightIn(min = 38.dp).padding(horizontal = 14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(tr("추가", "Add"), style = type.labelMedium, softWrap = false, maxLines = 1)
                }
            }
        }
        if (invalid) {
            Caption(
                tr("1~1440분 사이로 입력하세요 (최대 24시간 전)", "Enter 1–1440 minutes (max 24h before)"),
                color = colors.error,
            )
        }
    }
}

/** Offers Android 12+'s exact alarm setting while it is off. Without it Android may hold a reminder for up to an hour. */
@Composable
internal fun ExactAlarmAssist() {
    val context = LocalContext.current
    var canScheduleExact by remember(context) { mutableStateOf(canScheduleExactAlarms(context)) }
    LifecycleResumeEffect(context) {
        canScheduleExact = canScheduleExactAlarms(context)
        onPauseOrDispose {}
    }
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && !canScheduleExact) {
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            AssistChip(
                onClick = {
                    val appUri = Uri.parse("package:${context.packageName}")
                    runCatching { context.startActivity(Intent(Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM, appUri)) }
                        .recoverCatching { context.startActivity(Intent(Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM)) }
                        .recoverCatching { context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, appUri)) }
                },
                leadingIcon = { Icon(Icons.Default.Schedule, null, Modifier.size(16.dp)) },
                label = { Text(tr("정확한 시각 알람 허용", "Allow exact alarm timing")) },
            )
            Caption(
                tr(
                    "지금은 알람이 최대 1시간가량 늦게 울려 리셋권 만료를 놓칠 수 있습니다. 제시간에 울리도록 허용해 주세요.",
                    "Reminders can arrive about an hour late right now and miss the expiry. Allow this so they fire on time.",
                ),
                maxLines = 4,
            )
        }
    }
}

@Composable
private fun SettingSwitchRow(
    label: String,
    checked: Boolean,
    subtitle: String? = null,
    enabled: Boolean = true,
    subtitleMaxLines: Int = 2,
    change: (Boolean) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = change).padding(vertical = 3.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(label, style = type.bodyMedium, fontWeight = FontWeight.Medium)
            subtitle?.let { Caption(it, maxLines = subtitleMaxLines) }
        }
        Switch(checked, null, enabled = enabled)
    }
}
