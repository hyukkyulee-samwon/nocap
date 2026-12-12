@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.quotas

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.time.Duration
import java.time.Instant

private val mixerProviders = listOf(Provider.Codex, Provider.Claude, Provider.Antigravity)

@Composable
internal fun ThreeChannelMixerCard(
    ui: QuotasUiState,
    order: List<RemoteBurnRecommendation>,
    roster: List<Pair<String, Provider>>,
    byId: Map<String, RemoteAccountCard>,
    legacyActive: Set<String>,
    maskMap: Map<String, String>,
    now: Instant,
    write: Boolean,
    onActivate: (Provider, String) -> Unit,
    onStart5h: (String, String) -> Unit,
    onOpenAccount: (String) -> Unit,
) {
    val recommendations = remember(order) { order.associateBy { it.accountId } }
    val tokens = LocalInstrumentTokens.current
    val next = order.filter { (it.eligibleRemainingPct ?: 100.0) > 0.0 }.minByOrNull { it.rank }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        mixerProviders.forEachIndexed { index, provider ->
            val ids = roster.filter { it.second == provider }.map { it.first }
            val activeId = ids.firstOrNull { byId[it]?.isActiveLocal ?: (it in legacyActive) }
            // Each strip reads the highest-ranked account for that provider, never an average of unlike plans.
            val rec = order.firstOrNull { it.provider == provider }
            val id = rec?.accountId ?: activeId ?: ids.firstOrNull()
            val account = byId[id]
            val brand = provider.brand
            val reserve = ui.quotas.reserveFor(provider)
            val protected = protectedPercent(reserve, rec)
            val weekly = account?.windows?.firstOrNull(::isAggregateWeeklyWindow)
            val weeklyLeft = weekly?.remaining() ?: rec?.weeklyRemaining
            val session = account?.windows?.firstOrNull(::isPrimary5hWindow)
            val sessionLeft = session?.remaining() ?: rec?.sessionRemaining
            val weeklyOnly = account?.isWeeklyOnly() ?: (rec?.isWeeklyOnly() == true)
            var expanded by rememberSaveable(provider) { mutableStateOf(false) }
            val canExpand = ids.isNotEmpty() || reserve != null
            val toggle: (() -> Unit)? = if (canExpand) { { expanded = !expanded } } else null

            InstrumentModule(
                active = activeId != null, accent = brand, onClick = toggle,
                padding = PaddingValues(horizontal = 12.dp, vertical = 10.dp), spacing = 6.dp,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
                    InstrumentLabel("0${index + 1}", color = tokens.mutedInk)
                    HardwareLed(brand, lit = id != null)
                    InstrumentLabel(provider.name, Modifier.weight(1f))
                    if (ids.size > 1) InstrumentLabel("×${ids.size}", color = tokens.mutedInk)
                    if (next?.provider == provider) NextPointer()
                    if (canExpand) {
                        Icon(
                            if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                            if (expanded) tr("접기", "Collapse") else tr("계정 펼치기", "Expand accounts"),
                            Modifier.size(18.dp),
                        )
                    }
                }
                if (id != null) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        AccountDisplayName(account?.label ?: rec?.label.orEmpty(), ui.privacy, maskMap, Modifier.weight(1f), 13)
                        if (activeId != null) {
                            HardwareLed(StatusColors.Done)
                            InstrumentLabel(if (id == activeId) "Mac active" else tr("다른 계정 활성", "Other active"))
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                        Column(Modifier.weight(1.45f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            MeterReadout("7D", pct(weeklyLeft))
                            LedMeter(weeklyLeft, brand, pin = weekly?.pin(now), protectedPct = protected, compact = true)
                        }
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            MeterReadout("5H", if (weeklyOnly) tr("제한 없음", "No cap") else pct(sessionLeft))
                            if (!weeklyOnly) HorizontalVuBar(sessionLeft, brand)
                        }
                    }
                } else {
                    Text(
                        if (ui.loading) tr("불러오는 중…", "Loading…") else tr("연결된 계정 없음", "No account connected"),
                        style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk,
                    )
                }
                if (protected > 0) ProtectedBadge(protected, rec?.eligibleRemainingPct)
                AnimatedVisibility(visible = expanded && canExpand) {
                    InstrumentWell(spacing = 8.dp) {
                        if (protected > 0) {
                            reserve?.protectedUntil?.let {
                                Text(tr("보호 종료 ", "Protected until ") + humanTime(it, now), style = MaterialTheme.typography.bodySmall)
                            }
                            if (!ui.privacy) reserve?.note?.takeIf { it.isNotBlank() }?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall)
                            }
                        }
                        ids.forEachIndexed { i, accountId ->
                            if (i > 0) HorizontalDivider(color = tokens.border)
                            val row = byId[accountId]
                            val suggestion = recommendations[accountId]
                            val active = row?.isActiveLocal ?: (accountId in legacyActive)
                            Column(
                                Modifier.fillMaxWidth().clickable(role = Role.Button) { onOpenAccount(accountId) }
                                    .heightIn(min = 48.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp, Alignment.CenterVertically),
                            ) {
                                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                    if (active) HardwareLed(StatusColors.Done)
                                    AccountDisplayName(row?.label ?: suggestion?.label.orEmpty(), ui.privacy, maskMap, Modifier.weight(1f), 13)
                                    if (active) InstrumentLabel("Mac")
                                    if (accountId == next?.accountId) NextPointer()
                                    Text("›")
                                }
                                val week = row?.windows?.firstOrNull(::isAggregateWeeklyWindow)?.remaining() ?: suggestion?.weeklyRemaining
                                val five = row?.windows?.firstOrNull(::isPrimary5hWindow)?.remaining() ?: suggestion?.sessionRemaining
                                val only = row?.isWeeklyOnly() ?: (suggestion?.isWeeklyOnly() == true)
                                InstrumentLabel(listOfNotNull(
                                    QuotasFormatting.tierLabel(row, suggestion).ifBlank { null },
                                    "7D ${pct(week)}", if (only) null else "5H ${pct(five)}",
                                ).joinToString(" · "), color = tokens.mutedInk)
                                if (!ui.privacy) suggestion?.policyNote?.takeIf { it.isNotBlank() && it != reserve?.note }?.let {
                                    Text(it, style = MaterialTheme.typography.bodySmall)
                                }
                            }
                            if (row != null) AccountActions(row, ui, write, onActivate, onStart5h)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun MeterReadout(window: String, value: String) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
        InstrumentLabel(window, color = LocalInstrumentTokens.current.mutedInk)
        Text(value, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Bold)
    }
}

@Composable
private fun NextPointer() {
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

@Composable
internal fun AutoRedeemStatusCard(status: RemoteAutoRedeemStatus, now: Instant, privacy: Boolean) {
    val skip = status.nextSkipReason?.takeIf { it.isNotBlank() }
    val trigger = QuotasFormatting.instant(status.nextTriggerAt)
    val minutes = trigger?.let { Duration.between(now, it).seconds.coerceAtLeast(0) }
        ?.let { (it + 59) / 60 }
    val attempt = when {
        skip != null -> if (privacy) tr("다음 시도 건너뜀", "Skipping next attempt") else skip.replace('_', ' ')
        minutes == null -> null
        minutes == 0L -> tr("시도 예정", "Attempt due")
        else -> tr("${minutes}분 후 시도", "Next attempt in ${minutes}m")
    }
    InstrumentModule(padding = PaddingValues(12.dp), spacing = 5.dp) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
            HardwareLed(if (skip != null) StatusColors.NeedsYou else StatusColors.Done, lit = status.armedCount > 0)
            InstrumentLabel("AutoRedeem")
            status.nextProvider?.let { InstrumentLabel(it.name, color = LocalInstrumentTokens.current.mutedInk) }
        }
        Text(
            listOfNotNull(
                tr("대기 ×${status.armedCount}", "Armed ×${status.armedCount}"), attempt,
                status.lastAttemptOutcome?.takeIf { it.isNotBlank() }?.let { if (privacy) null else it.replace('_', ' ') },
                if (status.keepAwakeActive) tr("Mac 깨어 있음", "Mac awake") else null,
            ).joinToString(" · "),
            style = MaterialTheme.typography.bodyMedium,
        )
    }
}
