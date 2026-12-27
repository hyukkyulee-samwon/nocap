@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.quotas

import androidx.compose.animation.Crossfade
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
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
import java.text.NumberFormat
import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeParseException
import java.util.Locale
import kotlin.math.roundToInt

private val providerDisplayOrder = listOf(Provider.Codex, Provider.Claude, Provider.Antigravity)

internal data class QuotaChannel(
    val id: String,
    val provider: Provider,
    val account: RemoteAccountCard?,
    val recommendation: RemoteBurnRecommendation?,
    val rank: Int?,
    val slotLetter: String,
    val shortLabel: String,
    val isNext: Boolean,
    val isActiveMac: Boolean,
    val syncFailed: Boolean,
    val weekly: RemoteQuotaWindow?,
    val session: RemoteQuotaWindow?,
    val weeklyLeft: Double?,
    val sessionLeft: Double?,
    val weeklyOnly: Boolean,
    val sessionIdle: Boolean,
    val protectedPct: Double,
    val urgent: Boolean,
    val nearestCountdown: String,
)

/**
 * Builds deterministic spatial channels grouped by provider (Codex -> Claude -> Antigravity)
 * and sorted by stable account ID within each provider so columns and privacy slot letters
 * NEVER swap when burn scores change on live refresh.
 */
internal fun buildStableQuotaChannels(
    ui: QuotasUiState,
    order: List<RemoteBurnRecommendation>,
    roster: List<Pair<String, Provider>>,
    byId: Map<String, RemoteAccountCard>,
    legacyActive: Set<String>,
    now: Instant,
    sharedSlotLetters: Map<String, String> = emptyMap(),
): List<QuotaChannel> {
    val recById = order.associateBy { it.accountId }
    val nextId = order.nextEligible()?.accountId

    val basePairs: List<Pair<String, Provider>> = if (ui.quotas?.accounts?.isNotEmpty() == true) {
        ui.quotas.accounts.filter { it.enabled }.map { it.id to it.provider }
    } else {
        roster
    }
    val stablePairs = providerDisplayOrder.flatMap { provider ->
        basePairs.filter { it.second == provider }.sortedBy { it.first }
    }
    val slots = if (sharedSlotLetters.isNotEmpty()) sharedSlotLetters else VerticalQuotaFormatting.slotLetters(stablePairs)
    val shortLabelsById = HashMap<String, String>(stablePairs.size)
    for (provider in providerDisplayOrder) {
        val entries = stablePairs.filter { it.second == provider }.map { (id, _) ->
            val acc = byId[id]
            val rec = recById[id]
            Triple(id, acc?.label ?: rec?.label.orEmpty(), QuotasFormatting.tierLabel(acc, rec))
        }
        shortLabelsById.putAll(VerticalQuotaFormatting.assignProviderShortLabels(entries, slots, ui.privacy))
    }

    return stablePairs.map { (id, provider) ->
        val acc = byId[id]?.forQuotaDisplay()
        val rec = recById[id]
        val (session, weekly) = primaryWindows(acc, rec, now)
        val weeklyOnly = acc?.isWeeklyOnly() ?: (rec?.isWeeklyOnly() == true)
        val weeklyLeft = if (acc == null) rec?.weeklyRemaining else weekly?.remaining(now)
        val sessionLeft = if (weeklyOnly) null else if (acc == null) rec?.sessionRemaining else session?.remaining(now)
        val sessionIdle = !weeklyOnly && (session?.isIdle5h(now) == true)
        val reserve = ui.quotas.reserveFor(provider)
        val prot = protectedPercent(reserve, rec)
        val activeMac = acc?.isActiveLocal ?: (id in legacyActive)
        val syncFailed = acc?.syncFailed == true
        val tierLabel = QuotasFormatting.tierLabel(acc, rec)
        val slot = slots[id] ?: "A"
        val earliestBankedHours = rec?.earliestBankedExpiryHours
        val urgent = syncFailed ||
            (rec?.subscriptionCutoffRisk == true) ||
            (acc?.bankedResets?.any { it.cutoffBySubscription } == true) ||
            (earliestBankedHours != null && earliestBankedHours <= 72.0)

        val nearestIso = nearestResetIso(weekly, session, weeklyOnly, sessionIdle, sessionLeft)
        val bankedBadge = if (earliestBankedHours != null && earliestBankedHours <= 72.0 && (acc?.bankedResets?.isNotEmpty() == true)) {
            val day = earliestBankedDayBadge(acc, now)
            if (day != null) "+${acc.bankedResets.size} $day" else "+${acc.bankedResets.size}"
        } else null
        val footerText = when {
            acc?.subscriptionEnded() == true -> tr("종료", "Ended")
            syncFailed -> tr("동기화 오류", "Sync err")
            bankedBadge != null -> bankedBadge
            ui.privacy && tierLabel.isNotBlank() -> VerticalQuotaFormatting.compactTier(tierLabel)
            else -> VerticalQuotaFormatting.compactCountdown(nearestIso, now)
        }

        QuotaChannel(
            id = id,
            provider = provider,
            account = acc,
            recommendation = rec,
            rank = rec?.rank,
            slotLetter = slot,
            shortLabel = shortLabelsById[id] ?: slot,
            isNext = id == nextId,
            isActiveMac = activeMac,
            syncFailed = syncFailed,
            weekly = weekly,
            session = session,
            weeklyLeft = weeklyLeft,
            sessionLeft = sessionLeft,
            weeklyOnly = weeklyOnly,
            sessionIdle = sessionIdle,
            protectedPct = prot,
            urgent = urgent,
            nearestCountdown = footerText,
        )
    }
}

@Composable
internal fun VerticalQuotaConsole(
    channels: List<QuotaChannel>,
    selectedId: String?,
    onSelect: (String) -> Unit,
    ui: QuotasUiState,
    now: Instant,
) {
    val tokens = LocalInstrumentTokens.current
    val haptics = LocalHapticFeedback.current
    val fontScale = LocalDensity.current.fontScale

    if (channels.isEmpty()) {
        InstrumentModule(padding = PaddingValues(16.dp), spacing = 4.dp) {
            Text(
                if (ui.loading) tr("쿼터를 불러오는 중…", "Loading quotas…")
                else tr("연결된 계정이 없습니다.", "No accounts connected."),
                style = MaterialTheme.typography.bodyMedium,
                color = tokens.mutedInk,
            )
        }
        return
    }

    val colsPerRow = VerticalQuotaFormatting.consoleColumnsPerRow(channels.size, fontScale)
    val rows = remember(channels, colsPerRow) { channels.chunked(colsPerRow) }
    val multiRow = rows.size > 1
    val meterHeight = when {
        rows.size >= 2 -> 78.dp
        channels.size <= 3 -> 120.dp
        else -> 108.dp
    }
    val dense = colsPerRow >= 5

    InstrumentModule(padding = PaddingValues(horizontal = 10.dp, vertical = 10.dp), spacing = 8.dp) {
        rows.forEach { rowChannels ->
            val centeredNarrow = rows.size == 1 && rowChannels.size <= 2
            Row(
                Modifier.fillMaxWidth().height(IntrinsicSize.Min),
                horizontalArrangement = if (centeredNarrow) Arrangement.spacedBy(10.dp, Alignment.CenterHorizontally)
                else Arrangement.spacedBy(5.dp),
            ) {
                rowChannels.forEach { channel ->
                    val slotModifier = if (centeredNarrow) Modifier.widthIn(min = 112.dp, max = 148.dp).weight(1f, fill = false).fillMaxHeight()
                    else Modifier.weight(1f).fillMaxHeight()
                    VerticalChannelColumn(
                        channel = channel,
                        selected = channel.id == selectedId,
                        dense = dense,
                        multiRow = multiRow,
                        meterHeight = meterHeight,
                        privacy = ui.privacy,
                        now = now,
                        modifier = slotModifier,
                        onClick = {
                            if (channel.id != selectedId) {
                                haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                onSelect(channel.id)
                            }
                        },
                    )
                }
                if (!centeredNarrow && rowChannels.size < colsPerRow) {
                    repeat(colsPerRow - rowChannels.size) {
                        Spacer(Modifier.weight(1f))
                    }
                }
            }
        }

        // Single shared micro-legend below the entire console (zero per-column repetition)
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                tr("좌 7D · 우 5H 남은 한도", "Left 7D · Right 5H left"),
                style = MaterialTheme.typography.labelSmall,
                color = tokens.mutedInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(tr("▸ 시간기준", "▸ Pace"), style = MaterialTheme.typography.labelSmall, color = tokens.mutedInk)
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(3.dp)) {
                    HardwareLed(StatusColors.Done, size = 6.dp)
                    Text("Mac", style = MaterialTheme.typography.labelSmall, color = tokens.mutedInk)
                }
            }
        }
    }
}

@Composable
private fun VerticalChannelColumn(
    channel: QuotaChannel,
    selected: Boolean,
    dense: Boolean,
    multiRow: Boolean,
    meterHeight: Dp,
    privacy: Boolean,
    now: Instant,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val meterColor = providerMeterColor(channel.provider, tokens.dark)
    val dangerInk = MaterialTheme.colorScheme.error
    val sessionExhausted = !channel.weeklyOnly && channel.sessionLeft.isExhausted() && !channel.sessionIdle
    val weeklyExhausted = channel.weeklyLeft.isExhausted()
    val rawName = channel.account?.label ?: channel.recommendation?.label.orEmpty()
    val spokenName = if (privacy) {
        "${quotaServiceName(channel.provider)} ${channel.slotLetter}"
    } else {
        rawName.ifBlank { quotaServiceName(channel.provider) }
    }
    val a11y = listOfNotNull(
        spokenName,
        if (channel.account?.subscriptionEnded() == true) tr("구독 종료", "Ended") else null,
        if (channel.isNext) tr("1순위 추천", "Recommended next") else channel.rank?.let { "#$it" },
        if (channel.isActiveMac) tr("Mac 활성", "Active on Mac") else null,
        if (channel.syncFailed) tr("동기화 실패, 이전 캐시 값", "Sync failed, showing cached values") else null,
        "7D ${pct(channel.weeklyLeft)}",
        when {
            channel.weeklyOnly -> tr("5시간 제한 없음", "No 5h cap")
            channel.sessionIdle -> tr("5시간 대기", "5h ready")
            else -> "5H ${pct(channel.sessionLeft)}"
        },
        if (channel.protectedPct > 0.0) tr("보호 ${pct(channel.protectedPct)}", "Protected ${pct(channel.protectedPct)}") else null,
    ).joinToString(", ")

    val shape = RoundedCornerShape(8.dp)
    val bg = when {
        selected -> tokens.surface
        else -> tokens.well.copy(alpha = if (tokens.dark) 0.55f else 0.48f)
    }
    val border = when {
        selected -> BorderStroke(2.dp, tokens.ink)
        channel.isNext -> BorderStroke(1.5.dp, tokens.signalOrange.copy(alpha = 0.72f))
        else -> BorderStroke(1.dp, tokens.border)
    }
    // Use NEXT when top eligible account is not rank 1 so two columns can never both display "#1".
    val nextBadgeText = if (channel.rank == 1 || channel.rank == null) "#1" else "NEXT"

    Surface(
        modifier = modifier
            .clip(shape)
            .semantics(mergeDescendants = true) {
                contentDescription = a11y
                this.selected = selected
            }
            .clickable(role = Role.Tab, onClick = onClick),
        shape = shape,
        color = bg,
        border = border,
        shadowElevation = if (selected) 2.dp else 0.dp,
    ) {
        Column(
            Modifier.fillMaxWidth().padding(horizontal = if (dense) 3.dp else 6.dp, vertical = if (multiRow) 6.dp else 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(if (multiRow) 4.dp else 5.dp),
        ) {
            // 1. Reserved signifier lane (font-aware min height so all meter baselines stay aligned)
            Box(Modifier.heightIn(min = 18.dp), contentAlignment = Alignment.Center) {
                when {
                    channel.isNext -> Surface(
                        color = tokens.signalOrange,
                        contentColor = instrumentTokens(false).ink,
                        shape = RoundedCornerShape(3.dp),
                    ) {
                        Text(
                            nextBadgeText,
                            Modifier.padding(horizontal = 5.dp, vertical = 1.dp),
                            fontSize = 10.sp,
                            lineHeight = 12.sp,
                            fontWeight = FontWeight.ExtraBold,
                            style = MaterialTheme.typography.labelSmall.telemetry(),
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                    channel.urgent -> Surface(
                        color = StatusColors.NeedsYou.copy(alpha = 0.2f),
                        contentColor = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark),
                        shape = RoundedCornerShape(3.dp),
                    ) {
                        Text(
                            "!",
                            Modifier.padding(horizontal = 5.dp, vertical = 1.dp),
                            fontSize = 10.sp,
                            lineHeight = 12.sp,
                            fontWeight = FontWeight.Bold,
                            maxLines = 1,
                        )
                    }
                    channel.rank != null -> Text(
                        "#${channel.rank}",
                        fontSize = 10.5.sp,
                        lineHeight = 12.sp,
                        color = tokens.mutedInk,
                        style = MaterialTheme.typography.labelSmall.telemetry(),
                        maxLines = 1,
                    )
                    else -> Text(" ", fontSize = 10.sp, lineHeight = 12.sp)
                }
            }

            // 2. Primary 7D percentage readout
            Text(
                pct(channel.weeklyLeft),
                fontSize = if (dense) 13.sp else 15.sp,
                lineHeight = if (dense) 15.sp else 17.sp,
                fontWeight = FontWeight.Bold,
                color = when {
                    weeklyExhausted -> dangerInk
                    channel.weeklyLeft == null || channel.syncFailed -> tokens.mutedInk
                    else -> tokens.ink
                },
                maxLines = 1,
                softWrap = false,
                style = MaterialTheme.typography.labelLarge.telemetry(),
            )

            // 3. Asymmetric vertical segmented LED bars (7D primary + 5H slim VU)
            VerticalMeterPair(
                weeklyRemaining = channel.weeklyLeft,
                sessionRemaining = channel.sessionLeft,
                color = meterColor,
                height = meterHeight,
                primaryWidth = if (dense) 15.dp else 19.dp,
                secondaryWidth = if (dense) 7.dp else 9.dp,
                weeklyPin = channel.weekly?.pin(now),
                sessionPin = if (channel.sessionIdle) null else channel.session?.pin(now),
                protectedPct = channel.protectedPct,
                weeklyOnly = channel.weeklyOnly,
                sessionIdle = channel.sessionIdle,
                stale = channel.syncFailed,
                showPinGutter = true,
            )

            // 4. 5H readout (omit for weekly-only accounts while keeping baseline height aligned)
            val sessionLabel = when {
                channel.weeklyOnly -> "\u00A0"
                sessionExhausted -> "5h 0%"
                channel.sessionIdle -> if (dense) tr("대기", "RDY") else tr("5h 대기", "5h RDY")
                channel.sessionLeft == null -> "5h —"
                else -> "5h ${pct(channel.sessionLeft)}"
            }
            Text(
                sessionLabel,
                fontSize = 10.5.sp,
                lineHeight = 12.sp,
                fontWeight = if (sessionExhausted) FontWeight.Bold else FontWeight.Medium,
                color = if (sessionExhausted) dangerInk else tokens.mutedInk,
                maxLines = 1,
                softWrap = false,
                style = MaterialTheme.typography.labelSmall.telemetry(),
            )

            // 5. Provider emblem + Mac active LED + short readable identity + always-reserved timer line
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterHorizontally),
            ) {
                QuotaEmblem(channel.provider, size = 13.dp)
                if (channel.isActiveMac) {
                    HardwareLed(StatusColors.Done, size = 7.dp)
                }
            }
            Text(
                channel.shortLabel,
                fontSize = if (dense) 11.sp else 11.5.sp,
                lineHeight = 13.sp,
                fontWeight = FontWeight.SemiBold,
                color = tokens.ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                textAlign = TextAlign.Center,
            )
            Text(
                channel.nearestCountdown.ifBlank { "\u00A0" },
                fontSize = 10.sp,
                lineHeight = 12.sp,
                color = if (channel.urgent) StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark) else tokens.mutedInk,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.labelSmall.telemetry(),
            )
        }
    }
}

@Composable
internal fun SelectedChannelInspector(
    channels: List<QuotaChannel>,
    selectedIndex: Int,
    onSelect: (String) -> Unit,
    ui: QuotasUiState,
    maskMap: Map<String, String>,
    now: Instant,
    write: Boolean,
    onActivate: (Provider, String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onOpenAccount: (String) -> Unit,
) {
    val channel = channels.getOrNull(selectedIndex) ?: return
    val tokens = LocalInstrumentTokens.current
    val haptics = LocalHapticFeedback.current
    val dangerInk = MaterialTheme.colorScheme.error

    InstrumentModule(
        active = false,
        accent = providerMeterColor(channel.provider, tokens.dark),
        padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp),
        spacing = 7.dp,
    ) {
        // Header row: provider emblem + full account name + NEXT/Mac + ‹ › step buttons
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            QuotaEmblem(channel.provider, size = 18.dp)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (channel.isNext) NextPointer()
                    else channel.rank?.let {
                        Text("#$it", style = MaterialTheme.typography.labelSmall.telemetry(), color = tokens.mutedInk, fontWeight = FontWeight.Bold)
                    }
                    Text(
                        listOfNotNull(
                            quotaServiceName(channel.provider),
                            QuotasFormatting.tierLabel(channel.account, channel.recommendation).ifBlank { null },
                        ).joinToString(" · "),
                        style = MaterialTheme.typography.labelMedium,
                        color = tokens.mutedInk,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    if (channel.isActiveMac) {
                        HardwareLed(StatusColors.Done, size = 7.dp)
                        Text("Mac", style = MaterialTheme.typography.labelSmall, color = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark), fontWeight = FontWeight.SemiBold)
                    }
                    if (channel.syncFailed) {
                        Text(tr("동기화 실패", "Stale"), style = MaterialTheme.typography.labelSmall, color = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark), fontWeight = FontWeight.SemiBold)
                    }
                }
                val rawLabel = channel.account?.label ?: channel.recommendation?.label.orEmpty()
                if (ui.privacy) {
                    val masked = maskMap[rawLabel.trim()] ?: QuotasFormatting.maskLabel(rawLabel, true)
                    Text(
                        listOfNotNull("${quotaServiceName(channel.provider)} ${channel.slotLetter}", masked.ifBlank { null }).joinToString(" · "),
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                } else {
                    AccountDisplayName(
                        rawLabel = rawLabel,
                        privacy = false,
                        maskMap = maskMap,
                        fontSizeSp = 14,
                    )
                }
            }
            if (channels.size > 1) {
                Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
                    IconButton(
                        onClick = {
                            val prev = (selectedIndex - 1 + channels.size) % channels.size
                            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelect(channels[prev].id)
                        },
                        modifier = Modifier.size(36.dp),
                    ) {
                        Icon(Icons.AutoMirrored.Filled.KeyboardArrowLeft, tr("이전 계정", "Previous account"), Modifier.size(18.dp))
                    }
                    IconButton(
                        onClick = {
                            val nextIdx = (selectedIndex + 1) % channels.size
                            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelect(channels[nextIdx].id)
                        },
                        modifier = Modifier.size(36.dp),
                    ) {
                        Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, tr("다음 계정", "Next account"), Modifier.size(18.dp))
                    }
                }
            }
        }

        // Key Crossfade strictly on channel.id so live countdown ticks never re-fade the card!
        Crossfade(targetState = channel.id, animationSpec = tween(120), label = "inspector") { targetId ->
            val ch = channels.firstOrNull { it.id == targetId } ?: channel
            InstrumentWell(padding = PaddingValues(horizontal = 10.dp, vertical = 8.dp), spacing = 4.dp) {
                if (!ch.weeklyOnly) {
                    val sessionExhausted = ch.sessionLeft.isExhausted() && !ch.sessionIdle
                    val startLabel = if (write) ch.account?.start5hLabel(ch.session?.id) else null
                    val sessionVal = when {
                        ch.sessionIdle -> tr("100% 대기", "100% RDY")
                        sessionExhausted -> tr("0% 소진", "0% Exhausted")
                        else -> pct(ch.sessionLeft)
                    }
                    val sessionDetail = when {
                        ch.sessionIdle -> if (startLabel != null) tr("‘$startLabel’ 버튼을 누르세요", "Idle · Tap $startLabel")
                        else tr("5시간 타이머 미시작", "5h clock not started")
                        else -> ch.session?.resetsAt?.let {
                            humanTime(it, now) + " (" + VerticalQuotaFormatting.compactCountdown(it, now) + ")"
                        } ?: tr("5시간 세션 한도", "5h rolling window")
                    }
                    InspectorMetricRow(
                        tag = "5H",
                        value = sessionVal,
                        valueColor = if (sessionExhausted) dangerInk else tokens.ink,
                        detail = sessionDetail,
                        detailColor = if (sessionExhausted) dangerInk else tokens.mutedInk,
                    )
                }

                val weeklyPin = ch.weekly?.pin(now)
                val behindPace = weeklyPin != null && ch.weeklyLeft != null && ch.weeklyLeft.roundToInt() < weeklyPin - 4
                InspectorMetricRow(
                    tag = "7D",
                    value = pct(ch.weeklyLeft),
                    valueColor = if (ch.weeklyLeft.isExhausted()) dangerInk else tokens.ink,
                    detail = listOfNotNull(
                        if (ch.account?.subscriptionEnded() == true) tr("구독 종료", "Ended") else null,
                        if (ch.syncFailed) tr("이전 캐시", "Cached") else null,
                        ch.weekly?.resetsAt?.let { humanTime(it, now) + " (" + VerticalQuotaFormatting.compactCountdown(it, now) + ")" },
                        if (behindPace) tr("기준 $weeklyPin%", "pace $weeklyPin%") else null,
                    ).joinToString(" · ").ifBlank { tr("주간 리셋 정보 없음", "No weekly reset info") },
                    detailColor = if (behindPace || ch.syncFailed) StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark) else tokens.mutedInk,
                )

                // Always reserve this 3rd line so switching between channels never jumps height!
                val est = ch.account?.tokenEstimate
                val valueUsd = est?.totalAvailableValueUsd ?: ch.recommendation?.totalAvailableValueUsd
                val valueTok = est?.totalAvailableTokens ?: ch.recommendation?.totalAvailableTokens
                val usdText = valueUsd?.takeIf { it.isFinite() && it > 0.0 }?.let {
                    "$" + NumberFormat.getNumberInstance(Locale.US).apply {
                        maximumFractionDigits = if (it >= 100.0) 0 else 1
                        minimumFractionDigits = 0
                    }.format(it)
                }
                val tokText = valueTok?.takeIf { it > 0uL }?.let { "${QuotasFormatting.tokens(it)} tok" }
                val bankedCount = ch.account?.bankedResets?.size ?: ch.recommendation?.bankedCount ?: 0
                val bankedBadge = if (bankedCount > 0) {
                    val d = earliestBankedDayBadge(ch.account, now)?.let { " $it" }.orEmpty()
                    tr("리셋권 ${bankedCount}장$d", "$bankedCount resets$d")
                } else null
                val protBadge = if (ch.protectedPct > 0.0) {
                    val elig = ch.recommendation?.eligibleRemainingPct?.let { " · " + tr("가용 ${pct(it)}", "elig ${pct(it)}") }.orEmpty()
                    tr("보호 ${pct(ch.protectedPct)}$elig", "Protected ${pct(ch.protectedPct)}$elig")
                } else null
                val contextLine = listOfNotNull(usdText, tokText, bankedBadge, protBadge)
                    .joinToString(" · ")
                    .ifBlank { "\u00A0" }
                Text(
                    contextLine,
                    style = MaterialTheme.typography.labelSmall.telemetry(),
                    color = tokens.mutedInk,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        // Actions live OUTSIDE Crossfade so controls always bind immediately to the current channel!
        Row(
            Modifier.fillMaxWidth().heightIn(min = 40.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(Modifier.weight(1f)) {
                if (channel.account != null) {
                    AccountActions(channel.account, ui, write, onActivate, onStart5h)
                }
            }
            InstrumentKey(
                onClick = { onOpenAccount(channel.id) },
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(tr("상세 ›", "Details ›"))
            }
        }
    }
}

@Composable
private fun InspectorMetricRow(
    tag: String,
    value: String,
    valueColor: Color,
    detail: String,
    detailColor: Color,
) {
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        InstrumentLabel(tag, Modifier.widthIn(min = 24.dp), color = LocalInstrumentTokens.current.mutedInk)
        Text(
            value,
            style = MaterialTheme.typography.labelLarge.telemetry(),
            fontWeight = FontWeight.Bold,
            color = valueColor,
            maxLines = 1,
            softWrap = false,
        )
        Text(
            detail,
            Modifier.weight(1f),
            style = MaterialTheme.typography.bodySmall,
            color = detailColor,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            textAlign = TextAlign.End,
        )
    }
}

@Composable
internal fun NextPointer() {
    Surface(
        color = LocalInstrumentTokens.current.signalOrange, contentColor = instrumentTokens(false).ink,
        shape = RoundedCornerShape(3.dp),
    ) {
        InstrumentLabel("▶ NEXT", Modifier.padding(horizontal = 6.dp, vertical = 2.dp))
    }
}

@Composable
internal fun ProtectedBadge(protected: Double, eligible: Double?) {
    FlowRow(
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Surface(color = LocalInstrumentTokens.current.well, shape = RoundedCornerShape(4.dp)) {
            InstrumentLabel("PROTECTED ${pct(protected)}", Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                color = LocalInstrumentTokens.current.ink)
        }
        if (eligible != null) InstrumentLabel(tr("사용 가능 ${pct(eligible)}", "Eligible ${pct(eligible)}"),
            Modifier.padding(vertical = 2.dp), color = LocalInstrumentTokens.current.mutedInk)
    }
}

internal fun hasRecentAutoRedeemAttempt(status: RemoteAutoRedeemStatus, now: Instant): Boolean {
    if (status.lastAttemptOutcome.isNullOrBlank()) return false
    val at = try {
        Instant.parse(status.lastAttemptAt ?: return false)
    } catch (_: DateTimeParseException) {
        return false
    }
    return Duration.between(at, now) in Duration.ofMinutes(-5)..Duration.ofHours(6)
}

private fun autoRedeemOutcomeLabel(outcome: String): String = when (outcome) {
    "redeemed" -> tr("자동 사용 완료", "Redeemed")
    "failed" -> tr("자동 사용 실패", "Failed")
    "missed" -> tr("자동 사용 놓침", "Missed")
    "skipped" -> tr("자동 사용 건너뜀", "Skipped")
    "deferred" -> tr("재확인 대기", "Recheck")
    "retrying" -> tr("재시도 중", "Retrying")
    else -> tr("자동 사용 시도", "Auto-redeem attempt")
}

@Composable
internal fun AutoRedeemStatusCard(
    status: RemoteAutoRedeemStatus,
    now: Instant,
    privacy: Boolean,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val armed = status.armedCount > 0
    val outcome = status.lastAttemptOutcome?.takeIf { hasRecentAutoRedeemAttempt(status, now) }
    val outcomeLabel = outcome?.let(::autoRedeemOutcomeLabel)
    val skip = status.nextSkipReason?.takeIf { it.isNotBlank() }
    val ledColor = when {
        outcome == "failed" || outcome == "missed" -> MaterialTheme.colorScheme.error
        skip != null || outcome == "skipped" || outcome == "retrying" || outcome == "deferred" -> StatusColors.NeedsYou
        outcome == "redeemed" || armed -> StatusColors.Done
        else -> StatusColors.Idle
    }
    val trigger = QuotasFormatting.instant(status.nextTriggerAt)
    val shortWait = status.nextTriggerAt?.let { VerticalQuotaFormatting.compactCountdown(it, now) }?.takeIf { it.isNotBlank() }
    val nextAttempt = when {
        skip != null -> if (privacy) tr("건너뜀", "Skipped") else skip.replace('_', ' ')
        trigger == null || shortWait == null -> null
        !trigger.isAfter(now) -> tr("곧 시도", "Due")
        else -> tr("${shortWait} 후", "in $shortWait")
    }
    val schedule = listOfNotNull(
        if (armed) tr("대기 ×${status.armedCount}", "Armed ×${status.armedCount}") else null,
        if (armed) nextAttempt else null,
        if (status.keepAwakeActive) tr("Mac 깨어있음", "Awake") else null,
    ).joinToString(" · ")
    val summary = if (outcomeLabel != null && (!compact || !armed)) {
        listOfNotNull(
            if (compact) null else outcomeLabel,
            status.lastAttemptProvider?.label,
            status.lastAttemptDetail?.takeIf { it.isNotBlank() } ?: status.lastAttemptCreditLabel,
            if (privacy) null else status.lastAttemptAccountLabel,
        ).map { it.trim() }.filter { it.isNotEmpty() }.joinToString(" · ")
    } else ""

    InstrumentModule(
        modifier = modifier,
        padding = PaddingValues(if (compact) 10.dp else 12.dp),
        spacing = if (compact) 3.dp else 5.dp,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            HardwareLed(ledColor, lit = armed || skip != null || outcome != null, size = 7.dp)
            InstrumentLabel(if (compact && !armed && outcomeLabel != null) outcomeLabel else "AutoRedeem", Modifier.weight(1f))
            if (!compact) status.nextProvider?.let { InstrumentLabel(it.name, color = LocalInstrumentTokens.current.mutedInk) }
        }
        if (schedule.isNotEmpty() && (!compact || summary.isEmpty())) {
            Text(
                schedule,
                style = if (compact) MaterialTheme.typography.bodySmall else MaterialTheme.typography.bodyMedium,
                maxLines = if (compact) 1 else 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
        if (summary.isNotEmpty()) {
            Text(
                summary,
                style = MaterialTheme.typography.bodySmall,
                maxLines = if (compact) 1 else 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
