@file:OptIn(
    androidx.compose.material3.ExperimentalMaterial3Api::class,
    androidx.compose.foundation.layout.ExperimentalLayoutApi::class,
)

package com.nocap.mobile.ui.bots

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import com.nocap.mobile.ui.quotas.providerMeterColor
import java.time.Instant
import java.util.Locale
import kotlin.math.roundToInt

@Composable
fun BotRunSheet(
    bot: RemoteBotSummary,
    selectedTab: BotSheetTab,
    dryRun: RemoteBotDryRunReport?,
    runs: List<RemoteBotRunSummary>?,
    loadingDryRun: Boolean,
    loadingRuns: Boolean,
    runsFailed: Boolean,
    triggeringRun: Boolean,
    permissions: BotPermissions,
    strings: BotsStrings,
    privacy: Boolean,
    now: Instant,
    onSelectTab: (BotSheetTab) -> Unit,
    onSimulateGate: () -> Unit,
    onRefreshRuns: () -> Unit,
    onTriggerRun: () -> Unit,
    onDismiss: () -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val projectName = remember(bot.project, privacy) {
        if (privacy && bot.project.isNotEmpty()) QuotasFormatting.maskLabel(bot.project, true) else bot.project
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = tokens.surface,
        contentColor = tokens.ink,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .fillMaxHeight(0.88f)
                .navigationBarsPadding()
                .padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                HardwareLed(
                    color = botStatusColor(bot.statusKind, tokens, colors),
                    lit = bot.statusKind != BotStatusKind.Paused,
                    size = 9.dp,
                )
                Text(
                    bot.name,
                    modifier = Modifier.weight(1f),
                    style = MaterialTheme.typography.titleLarge,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                ToneBadge(
                    text = strings.statusLabel(bot.statusKind),
                    ink = botStatusInk(bot.statusKind, tokens, colors),
                )
            }

            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                bot.provider?.let { ProviderBadge(it) }
                ToneBadge(
                    text = strings.permissionLabel(bot.permissionKind),
                    ink = if (bot.isWorktreeWrite) tokens.signalOrange else tokens.mutedInk,
                )
                if (projectName.isNotBlank()) {
                    ProjectFolderBadge(projectName)
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                InstrumentKey(
                    onClick = { onSelectTab(BotSheetTab.Gate) },
                    selected = selectedTab == BotSheetTab.Gate,
                    modifier = Modifier.weight(1f),
                ) {
                    Text(strings.sheetTabGate, maxLines = 1)
                }
                InstrumentKey(
                    onClick = { onSelectTab(BotSheetTab.Runs) },
                    selected = selectedTab == BotSheetTab.Runs,
                    modifier = Modifier.weight(1f),
                ) {
                    val countSuffix = runs?.size?.let { " · $it" }.orEmpty()
                    Text(strings.sheetTabRuns + countSuffix, maxLines = 1)
                }
            }

            when (selectedTab) {
                BotSheetTab.Gate -> GateSimulatorContent(
                    bot = bot,
                    dryRun = dryRun,
                    loadingDryRun = loadingDryRun,
                    triggeringRun = triggeringRun,
                    permissions = permissions,
                    strings = strings,
                    privacy = privacy,
                    onSimulateGate = onSimulateGate,
                    onTriggerRun = onTriggerRun,
                    modifier = Modifier.weight(1f),
                )

                BotSheetTab.Runs -> RunHistoryContent(
                    runs = runs,
                    loadingRuns = loadingRuns,
                    runsFailed = runsFailed,
                    permissions = permissions,
                    strings = strings,
                    privacy = privacy,
                    now = now,
                    onRefreshRuns = onRefreshRuns,
                    modifier = Modifier.weight(1f),
                )
            }
        }
    }
}

@Composable
private fun GateSimulatorContent(
    bot: RemoteBotSummary,
    dryRun: RemoteBotDryRunReport?,
    loadingDryRun: Boolean,
    triggeringRun: Boolean,
    permissions: BotPermissions,
    strings: BotsStrings,
    privacy: Boolean,
    onSimulateGate: () -> Unit,
    onTriggerRun: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme

    LazyColumn(
        modifier = modifier.fillMaxWidth(),
        contentPadding = PaddingValues(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "gate_actions") {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                InstrumentKey(
                    onClick = onSimulateGate,
                    enabled = permissions.canDryRun && !loadingDryRun,
                    modifier = Modifier.weight(1f),
                ) {
                    if (loadingDryRun) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(13.dp),
                            strokeWidth = 1.8.dp,
                            color = tokens.signalOrange,
                        )
                    } else {
                        Icon(Icons.Default.Refresh, contentDescription = null, modifier = Modifier.size(14.dp))
                    }
                    Spacer(Modifier.width(5.dp))
                    Text(if (loadingDryRun) strings.actionSimulating else strings.simulateGateNow, maxLines = 1)
                }

                val canTriggerBot = permissions.canTriggerRun(bot)
                val scopeLocked = !permissions.allowWrite || (bot.isWorktreeWrite && !permissions.allowApprovals)
                InstrumentKey(
                    onClick = onTriggerRun,
                    enabled = canTriggerBot && !triggeringRun && bot.statusKind != BotStatusKind.Running,
                    primary = canTriggerBot,
                    modifier = Modifier.weight(1f),
                ) {
                    if (scopeLocked) {
                        Icon(Icons.Default.Lock, contentDescription = null, modifier = Modifier.size(13.dp))
                        Spacer(Modifier.width(5.dp))
                    }
                    Text(
                        if (triggeringRun || bot.statusKind == BotStatusKind.Running) strings.actionRunning else strings.actionRunNow,
                        maxLines = 1,
                    )
                }
            }
        }

        if (dryRun == null) {
            item(key = "gate_empty") {
                InstrumentWell(padding = PaddingValues(12.dp), spacing = 6.dp) {
                    Text(strings.noDryRunYet, style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk)
                }
            }
        } else {
            item(key = "gate_verdict") {
                val okInk = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
                val denyInk = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
                InstrumentModule(
                    active = !dryRun.admitted,
                    accent = if (dryRun.admitted) StatusColors.Done else StatusColors.NeedsYou,
                    spacing = 8.dp,
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        HardwareLed(
                            color = if (dryRun.admitted) StatusColors.Done else StatusColors.NeedsYou,
                            lit = true,
                            size = 9.dp,
                        )
                        Text(
                            text = if (dryRun.admitted) strings.gateAdmittedBadge else strings.gateDeniedBadge,
                            style = MaterialTheme.typography.labelLarge.telemetry(),
                            fontWeight = FontWeight.Bold,
                            color = if (dryRun.admitted) okInk else denyInk,
                            modifier = Modifier.weight(1f),
                        )
                        if (dryRun.evaluatedAt.isNotBlank()) {
                            Text(
                                formatAbsoluteLocal(dryRun.evaluatedAt),
                                style = MaterialTheme.typography.labelSmall.telemetry(),
                                color = tokens.mutedInk,
                            )
                        }
                    }

                    if (dryRun.admitted) {
                        val rawAccountLabel = dryRun.resolvedSelectedAccountLabel
                            ?: dryRun.selectedAccountId?.takeIf { it.isNotBlank() }
                        val accountLabel = rawAccountLabel?.let {
                            QuotasFormatting.maskLabel(it, privacy)
                        }.orEmpty()
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            InstrumentLabel(strings.selectedAccountLabel, color = tokens.mutedInk)
                            dryRun.selectedProvider?.let { ProviderBadge(it) }
                            if (accountLabel.isNotBlank()) {
                                Text(
                                    accountLabel,
                                    modifier = Modifier.weight(1f, fill = false),
                                    style = MaterialTheme.typography.labelMedium.telemetry(),
                                    fontWeight = FontWeight.SemiBold,
                                    color = tokens.ink,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    } else if (!dryRun.denyReason.isNullOrBlank()) {
                        Text(
                            text = strings.gateDenyExplanation(dryRun.denyReason),
                            style = MaterialTheme.typography.bodySmall,
                            color = if (dryRun.denyReasonKind == GateDenyReasonKind.QuotaDepletedOrBankedTrap) colors.error else denyInk,
                        )
                    }

                    if (dryRun.nextScheduledRuns.isNotEmpty()) {
                        InstrumentWell(padding = PaddingValues(8.dp), spacing = 4.dp) {
                            InstrumentLabel(strings.nextScheduledLabel, color = tokens.mutedInk)
                            Text(
                                text = dryRun.nextScheduledRuns.take(3).joinToString("  ·  ", transform = ::formatAbsoluteLocal),
                                style = MaterialTheme.typography.labelSmall.telemetry(),
                                color = tokens.ink,
                            )
                        }
                    }
                }
            }

            if (dryRun.candidates.isNotEmpty()) {
                item(key = "candidates_heading") {
                    InstrumentLabel("${strings.candidatePoolLabel} (${dryRun.candidates.size})", color = tokens.mutedInk)
                }
                items(dryRun.candidates, key = { "cand:${it.accountId}" }) { candidate ->
                    GateCandidateCard(
                        candidate = candidate,
                        selected = dryRun.admitted && dryRun.selectedAccountId == candidate.accountId,
                        strings = strings,
                        privacy = privacy,
                    )
                }
            }
        }
    }
}

@Composable
private fun GateCandidateCard(
    candidate: RemoteGateCandidateEval,
    selected: Boolean,
    strings: BotsStrings,
    privacy: Boolean,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    val okInk = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
    val warnInk = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
    val maskedLabel = remember(candidate.label, privacy) {
        QuotasFormatting.maskLabel(candidate.label, privacy)
    }

    InstrumentModule(
        active = selected,
        accent = if (candidate.admitted) providerMeterColor(candidate.provider, tokens.dark) else StatusColors.NeedsYou,
        padding = PaddingValues(12.dp),
        spacing = 8.dp,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            HardwareLed(
                color = if (candidate.admitted) StatusColors.Done else StatusColors.NeedsYou,
                lit = true,
                size = 7.dp,
            )
            ProviderBadge(candidate.provider)
            Text(
                maskedLabel,
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            ToneBadge(
                text = if (candidate.admitted) strings.gateAdmittedBadge else strings.candidateDeniedBadge,
                ink = if (candidate.admitted) okInk else warnInk,
            )
        }

        HorizontalSurplusLedBar(
            remainingPct = candidate.remainingPct,
            floorPct = candidate.effectiveFloorPct,
            fillColor = providerMeterColor(candidate.provider, tokens.dark),
        )

        FlowRow(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            CandidateMetric(
                label = strings.remainingQuotaLabel,
                value = candidate.remainingPct?.let { "${it.roundToInt()}%" } ?: "—",
            )
            CandidateMetric(
                label = strings.protectedFloorLabel,
                value = "${candidate.effectiveFloorPct.roundToInt()}%",
            )
            CandidateMetric(
                label = strings.surplusLabel,
                value = candidate.surplusPct?.let { s ->
                    val prefix = if (s > 0) "+" else ""
                    "$prefix${s.roundToInt()}%"
                } ?: "—",
                valueColor = when {
                    (candidate.surplusPct ?: -1.0) > 0.0 -> okInk
                    candidate.surplusPct != null -> colors.error
                    else -> tokens.mutedInk
                },
            )
            CandidateMetric(
                label = strings.session5hHeadroomLabel,
                value = candidate.session5hRemainingPct?.let { "${it.roundToInt()}%" } ?: "—",
            )
            CandidateMetric(
                label = strings.quotaAgeLabel,
                value = candidate.quotaAgeSecs?.let { secs ->
                    if (secs >= 60) "${secs / 60}m" else "${secs}s"
                } ?: "—",
            )
        }

        val reasonText = candidate.denyReason?.let(strings::gateDenyExplanation)?.takeIf { it.isNotBlank() }
            ?: when {
                privacy -> null
                strings.korean -> if (candidate.admitted) strings.admittedCandidateDetail(candidate.surplusPct) else null
                else -> candidate.detail.takeIf { it.isNotBlank() }
            }
        if (!reasonText.isNullOrBlank()) {
            Text(
                text = reasonText,
                style = MaterialTheme.typography.bodySmall,
                color = if (candidate.admitted) tokens.mutedInk else warnInk,
            )
        }
    }
}

@Composable
private fun CandidateMetric(
    label: String,
    value: String,
    valueColor: Color = LocalInstrumentTokens.current.ink,
) {
    val tokens = LocalInstrumentTokens.current
    Column {
        InstrumentLabel(label, color = tokens.mutedInk)
        Text(
            value,
            style = MaterialTheme.typography.labelMedium.telemetry(),
            fontWeight = FontWeight.SemiBold,
            color = valueColor,
            maxLines = 1,
        )
    }
}

/**
 * Horizontal segmented TE LED bar showing remaining quota vs `protected_pct + safety_margin_pct` floor.
 */
@Composable
private fun HorizontalSurplusLedBar(
    remainingPct: Double?,
    floorPct: Double,
    fillColor: Color,
    segments: Int = 20,
) {
    val tokens = LocalInstrumentTokens.current
    val remFrac = remainingPct?.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)?.div(100.0)?.toFloat()
    val floorFrac = floorPct.takeIf { it.isFinite() }?.coerceIn(0.0, 100.0)?.div(100.0)?.toFloat() ?: 0f

    Canvas(modifier = Modifier.fillMaxWidth().height(12.dp)) {
        if (size.width <= 0f || size.height <= 0f) return@Canvas
        val count = segments.coerceAtLeast(10)
        val gap = 2.dp.toPx()
        val segW = ((size.width - gap * (count - 1)) / count).coerceAtLeast(1f)
        val stroke = 1.dp.toPx()

        repeat(count) { idx ->
            val left = idx * (segW + gap)
            val segMid = (idx + 0.5f) / count
            drawRect(tokens.well, Offset(left, 0f), Size(segW, size.height))
            if (remFrac != null && segMid <= remFrac) {
                val color = if (segMid <= floorFrac) fillColor.copy(alpha = 0.45f) else fillColor
                drawRect(color, Offset(left, 0f), Size(segW, size.height))
            }
            drawRect(
                color = tokens.border,
                topLeft = Offset(left + stroke / 2f, stroke / 2f),
                size = Size((segW - stroke).coerceAtLeast(1f), (size.height - stroke).coerceAtLeast(1f)),
                style = Stroke(stroke),
            )
        }

        if (floorFrac > 0.01f) {
            val fx = (size.width * floorFrac).coerceIn(1.dp.toPx(), size.width - 1.dp.toPx())
            drawLine(tokens.surface, Offset(fx, -1.dp.toPx()), Offset(fx, size.height + 1.dp.toPx()), 3.dp.toPx())
            drawLine(tokens.signalOrange, Offset(fx, -1.dp.toPx()), Offset(fx, size.height + 1.dp.toPx()), 1.5.dp.toPx())
        }
    }
}

@Composable
private fun RunHistoryContent(
    runs: List<RemoteBotRunSummary>?,
    loadingRuns: Boolean,
    runsFailed: Boolean,
    permissions: BotPermissions,
    strings: BotsStrings,
    privacy: Boolean,
    now: Instant,
    onRefreshRuns: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val tokens = LocalInstrumentTokens.current

    LazyColumn(
        modifier = modifier.fillMaxWidth(),
        contentPadding = PaddingValues(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item(key = "runs_toolbar") {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                InstrumentKey(
                    onClick = onRefreshRuns,
                    enabled = permissions.canFetchRuns && !loadingRuns,
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    if (loadingRuns) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(13.dp),
                            strokeWidth = 1.8.dp,
                            color = tokens.signalOrange,
                        )
                    } else {
                        Icon(Icons.Default.Refresh, contentDescription = null, modifier = Modifier.size(14.dp))
                    }
                    Spacer(Modifier.width(5.dp))
                    val label = when {
                        loadingRuns -> strings.refreshing
                        runsFailed -> strings.retryRuns
                        else -> strings.refresh
                    }
                    Text(label, maxLines = 1)
                }
            }
        }

        if (loadingRuns && runs == null) {
            item(key = "runs_loading") {
                Box(Modifier.fillMaxWidth().padding(vertical = 28.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(22.dp),
                        strokeWidth = 2.dp,
                        color = tokens.signalOrange,
                    )
                }
            }
        }
        strings.runHistoryMessage(runs, loadingRuns, runsFailed)?.let { message ->
            item(key = "runs_message") {
                InstrumentWell(padding = PaddingValues(12.dp), spacing = 4.dp) {
                    Text(
                        message,
                        style = MaterialTheme.typography.bodySmall,
                        color = if (runsFailed) MaterialTheme.colorScheme.error else tokens.mutedInk,
                    )
                }
            }
        }
        if (!runs.isNullOrEmpty()) {
            items(runs, key = { "run:${it.id}" }) { run ->
                val startedText = remember(run.startedAt, now, strings.korean) {
                    formatRelativeTimestamp(run.startedAt, now, strings.korean)
                }
                BotRunRecordCard(
                    run = run,
                    strings = strings,
                    privacy = privacy,
                    startedText = startedText,
                )
            }
        }
    }
}

internal const val MAX_RENDERED_RUN_OUTPUT_CHARS = 16_384
internal const val MAX_RENDERED_RUN_OUTPUT_LINES = 200

internal data class BoundedRunOutput(
    val text: String,
    val omittedLines: Int,
)

internal fun capRunOutput(
    raw: String,
    maxChars: Int = MAX_RENDERED_RUN_OUTPUT_CHARS,
    maxLines: Int = MAX_RENDERED_RUN_OUTPUT_LINES,
): BoundedRunOutput {
    if (raw.isEmpty()) return BoundedRunOutput("", 0)
    val safeChars = maxChars.coerceAtLeast(1)
    val safeLines = maxLines.coerceAtLeast(1)
    val totalLines = raw.count { it == '\n' } + 1
    val charTruncated = raw.length > safeChars
    val sliced = if (charTruncated) raw.substring(0, safeChars) else raw
    val keptLines = sliced.lineSequence().take(safeLines).toList()
    val shownText = keptLines.joinToString("\n")
    val omitted = when {
        totalLines > keptLines.size -> totalLines - keptLines.size
        charTruncated -> maxOf(1, (raw.length - shownText.length + 79) / 80)
        else -> 0
    }
    return BoundedRunOutput(text = shownText, omittedLines = omitted)
}

@Composable
private fun BotRunRecordCard(
    run: RemoteBotRunSummary,
    strings: BotsStrings,
    privacy: Boolean,
    startedText: String,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    var expanded by rememberSaveable(run.id) { mutableStateOf(false) }
    val outcome = run.outcomeKind
    val outcomeInk = when (outcome) {
        BotRunOutcomeKind.Success -> StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
        BotRunOutcomeKind.NeedsYou -> tokens.signalOrange
        BotRunOutcomeKind.SkippedByGate -> StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
        BotRunOutcomeKind.Failed, BotRunOutcomeKind.TimedOut -> colors.error
        else -> tokens.mutedInk
    }
    val ledColor = when (outcome) {
        BotRunOutcomeKind.Success -> StatusColors.Done
        BotRunOutcomeKind.NeedsYou -> tokens.signalOrange
        BotRunOutcomeKind.SkippedByGate -> StatusColors.NeedsYou
        BotRunOutcomeKind.Failed, BotRunOutcomeKind.TimedOut -> colors.error
        else -> tokens.mutedInk
    }

    InstrumentModule(
        accent = ledColor,
        padding = PaddingValues(12.dp),
        spacing = 8.dp,
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable { expanded = !expanded },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            HardwareLed(color = ledColor, lit = true, size = 8.dp)
            ToneBadge(text = strings.outcomeLabel(outcome), ink = outcomeInk)
            ToneBadge(text = strings.triggerLabel(run.triggerKind), ink = tokens.mutedInk)
            Spacer(Modifier.weight(1f))
            Text(
                startedText,
                style =MaterialTheme.typography.labelSmall.telemetry(),
                color = tokens.mutedInk,
            )
            Icon(
                imageVector = if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                contentDescription = null,
                modifier = Modifier.size(18.dp),
                tint = tokens.mutedInk,
            )
        }

        if (!privacy && run.summary.isNotBlank()) {
            Text(
                run.summary,
                style = MaterialTheme.typography.bodySmall,
                color = tokens.ink,
                maxLines = if (expanded) 12 else 2,
                overflow = TextOverflow.Ellipsis,
            )
        }

        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            run.provider?.let { ProviderBadge(it) }
            run.accountLabel?.takeIf { it.isNotBlank() }?.let { label ->
                ToneBadge(text = QuotasFormatting.maskLabel(label, privacy), ink = tokens.mutedInk)
            }
            run.durationMs?.let { ms ->
                val dur = if (ms >= 1000L) String.format(Locale.US, "%.1fs", ms / 1000.0) else "${ms}ms"
                ToneBadge(text = dur, ink = tokens.mutedInk)
            }
            run.exitCode?.let { code ->
                ToneBadge(
                    text = "${strings.exitCodePrefix} $code",
                    ink = if (code == 0) tokens.mutedInk else colors.error,
                )
            }
            if (run.redactionsApplied > 0) {
                ToneBadge(
                    text = "${strings.redactionsPrefix} ×${run.redactionsApplied}",
                    ink = tokens.signalOrange,
                )
            }
            if (!privacy) {
                run.worktreeBranch?.takeIf { it.isNotBlank() }?.let { branch ->
                    ToneBadge(text = "${strings.branchPrefix} $branch", ink = tokens.mutedInk)
                }
            }
        }

        if (expanded) {
            if (privacy) {
                if (run.outputRedacted.isNotBlank() || !run.diffRedacted.isNullOrBlank() || run.summary.isNotBlank()) {
                    InstrumentWell(padding = PaddingValues(10.dp), spacing = 4.dp) {
                        Text(
                            text = strings.privacyMaskedNotice,
                            style = MaterialTheme.typography.bodySmall,
                            color = tokens.mutedInk,
                        )
                    }
                }
            } else {
                if (run.outputRedacted.isNotBlank()) {
                    val boundedOutput = remember(run.outputRedacted) { capRunOutput(run.outputRedacted) }
                    InstrumentWell(padding = PaddingValues(10.dp), spacing = 4.dp) {
                        InstrumentLabel(strings.outputHeading, color = tokens.mutedInk)
                        SelectionContainer {
                            Text(
                                text = boundedOutput.text,
                                fontFamily = FontFamily.Monospace,
                                fontSize = 11.sp,
                                lineHeight = 15.sp,
                                color = tokens.ink,
                                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                            )
                        }
                        if (boundedOutput.omittedLines > 0) {
                            Text(
                                text = strings.truncatedLinesFooter(boundedOutput.omittedLines),
                                fontFamily = FontFamily.Monospace,
                                fontSize = 11.sp,
                                color = tokens.mutedInk,
                            )
                        }
                    }
                }
                if (!run.diffRedacted.isNullOrBlank()) {
                    InstrumentWell(padding = PaddingValues(10.dp), spacing = 4.dp) {
                        InstrumentLabel(strings.diffHeading, color = tokens.mutedInk)
                        RedactedDiffBlock(diff = run.diffRedacted, maxLines = 80)
                    }
                }
            }
        }
    }
}
