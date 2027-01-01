@file:OptIn(androidx.compose.foundation.layout.ExperimentalLayoutApi::class)

package com.nocap.mobile.ui.bots

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

private const val FOCUS_HIGHLIGHT_MS = 2_500L

/** The list position of the deep-linked card below [leadingItems] other rows, or null while it is not on the list. */
internal fun botsFocusIndex(ui: BotsUiState, leadingItems: Int): Int? {
    val row = when (ui.subTab) {
        BotsSubTab.NeedsYou -> ui.focusedNeedsYouId?.let { id ->
            (ui.pendingNeedsYou + ui.resolvedNeedsYou).indexOfFirst { it.id == id }
        }
        BotsSubTab.Bots -> ui.focusedBotId?.let { id -> ui.bots.indexOfFirst { it.id == id } }
    }
    return row?.takeIf { it >= 0 }?.let { it + leadingItems }
}

internal fun BotsUiState.detachedNoteIds(ids: Set<String>): List<String> {
    if (ids.isEmpty()) return emptyList()
    val pending = pendingNeedsYou.mapTo(HashSet()) { it.id }
    return ids.filter { it !in pending && it !in respondingItemIds }
}

/** Which bot asks and where it works. That is all that tells two decisions with the same wording apart. */
internal fun formatNeedsYouItemContext(item: RemoteNeedsYouItem, privacy: Boolean = false): String {
    val bot = item.botName.trim().ifEmpty { item.botId.trim() }
    val workspace = item.project?.trim().orEmpty()
    val shown = if (privacy && workspace.isNotEmpty()) QuotasFormatting.maskLabel(workspace, true) else workspace
    return listOf(bot, shown).filter(String::isNotEmpty).joinToString(" · ")
}

/** Finds cards by what is written on them. With privacy on, a match would give away the text that is hidden, so that is left out. */
internal object BotsSearchRules {
    fun filterBots(bots: List<RemoteBotSummary>, query: String, privacy: Boolean = false): List<RemoteBotSummary> =
        filter(bots, query) { bot ->
            listOf(bot.name, bot.id, bot.provider?.label, bot.provider?.name, bot.model, bot.status, bot.statusKind.name,
                bot.permissionMode, bot.scheduleSummary, bot.cronExpr) +
                listOf(bot.project, bot.description, bot.accountLabel).takeUnless { privacy }.orEmpty()
        }

    fun filterNeedsYou(items: List<RemoteNeedsYouItem>, query: String, privacy: Boolean = false): List<RemoteNeedsYouItem> =
        filter(items, query) { item ->
            listOf(item.botName, item.botId, item.provider.label, item.provider.name) +
                listOf(item.title, item.summary, item.project, item.worktreeBranch, item.diffPreview).takeUnless { privacy }.orEmpty()
        }

    private fun <T> filter(cards: List<T>, query: String, fields: (T) -> List<String?>): List<T> {
        val needle = GroupingText.fold(query)
        if (needle.isEmpty()) return cards
        return cards.filter { GroupingText.matches(needle, *fields(it).filterNotNull().toTypedArray()) }
    }
}

/** A ring that fades in and out. Pending cards already look active, so they need more than that to stand out. */
@Composable
private fun Modifier.focusRing(focused: Boolean): Modifier {
    val alpha by animateFloatAsState(if (focused) 1f else 0f, tween(300), label = "bots_focus_ring")
    if (alpha == 0f) return this
    return border(4.dp, LocalInstrumentTokens.current.signalOrange.copy(alpha = alpha), RoundedCornerShape(10.dp))
}

/**
 * Convenience entry point for `MainStudioScreen` (`home.tab == 3`).
 */
@Composable
fun BotsScreen(
    studio: NocapViewModel,
    state: MobileUiState,
    session: SessionUi,
    privacy: Boolean = false,
    controller: BotsController = rememberBotsController(studio, state, session),
    listState: LazyListState = rememberLazyListState(),
    modifier: Modifier = Modifier,
) {
    val online = state.connection.status == "connected"
    val permissions = remember(online, session.effectiveAllowWrite(state), session.effectiveAllowApprovals(state)) {
        BotPermissions(
            online = online,
            allowWrite = session.effectiveAllowWrite(state),
            allowApprovals = session.effectiveAllowApprovals(state),
        )
    }
    LaunchedEffect(controller, online) {
        if (online) controller.refreshForDecisionRevision(state.botDecisionRevision, openingTab = true)
    }
    BotsScreen(
        controller = controller,
        permissions = permissions,
        sourceIds = state.threads.filter { it.remoteShared }.mapTo(mutableSetOf()) { it.threadId },
        openSource = studio::selectThread,
        privacy = privacy,
        listState = listState,
        modifier = modifier,
    )
}

@Composable
fun BotsScreen(
    controller: BotsController,
    permissions: BotPermissions,
    privacy: Boolean = false,
    listState: LazyListState = rememberLazyListState(),
    modifier: Modifier = Modifier,
    sourceIds: Set<String> = emptySet(),
    openSource: (String) -> Unit = {},
) {
    val ui by controller.ui.collectAsStateWithLifecycle()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(controller, lifecycle) {
        val syncActive = {
            controller.setTabActive(lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
        }
        val observer = LifecycleEventObserver { _, _ -> syncActive() }
        syncActive()
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            controller.setTabActive(false)
        }
    }
    val strings = rememberBotsStrings()
    val tokens = LocalInstrumentTokens.current
    // Pending reviews can outlive the last active run, when polling stops.
    val now by produceState(remember { Instant.now() }, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                value = Instant.now()
                delay(15_000L)
            }
        }
    }

    val showScopeStrip = !permissions.online || permissions.scopeMode != BotScopeMode.FullAccess
    val showFeedback = ui.error != null || ui.notice != null
    // Keep drafts above the lazy cards, under the activity's per-device saved state.
    val notes = rememberSaveable(controller, saver = Saver<MutableMap<String, String>, HashMap<String, String>>(
        save = { HashMap(it) },
        restore = { saved -> controller.decisionNotes.apply { putAll(saved) } },
    )) { controller.decisionNotes }
    var searchQuery by rememberSaveable { mutableStateOf("") }
    val showSearchBar = !(ui.loading && ui.snapshot == null) &&
        (ui.bots.isNotEmpty() || ui.pendingNeedsYou.isNotEmpty() || ui.resolvedNeedsYou.isNotEmpty() || searchQuery.isNotEmpty())
    val shownBots = remember(ui.bots, searchQuery, privacy) { BotsSearchRules.filterBots(ui.bots, searchQuery, privacy) }
    val shownPending = remember(ui.pendingNeedsYou, searchQuery, privacy) {
        BotsSearchRules.filterNeedsYou(ui.pendingNeedsYou, searchQuery, privacy)
    }
    val shownResolved = remember(ui.resolvedNeedsYou, searchQuery, privacy) {
        BotsSearchRules.filterNeedsYou(ui.resolvedNeedsYou, searchQuery, privacy)
    }
    // A link opens one card, which an earlier search could be hiding.
    LaunchedEffect(ui.focusToken) {
        if (ui.focusedBotId != null || ui.focusedNeedsYouId != null) searchQuery = ""
    }
    val leadingItems = 1 + (if (showScopeStrip) 1 else 0) + (if (showFeedback) 1 else 0) + (if (showSearchBar) 1 else 0)
    // The index counts every card, so it is only right once no search is leaving any out.
    val focusIndex = if (searchQuery.isEmpty()) botsFocusIndex(ui, leadingItems) else null
    LaunchedEffect(ui.focusToken, focusIndex) {
        if (focusIndex == null) return@LaunchedEffect
        // The rows may have arrived in this same pass. The list has to lay them out before it can scroll there.
        withFrameNanos { }
        listState.animateScrollToItem(focusIndex)
    }
    // Apart from the scroll, so a row appearing above does not restart it. A sheet over the card holds it back.
    val focusVisible = focusIndex != null && ui.selectedSheetBot == null
    LaunchedEffect(ui.focusToken, focusVisible) {
        if (!focusVisible) return@LaunchedEffect
        delay(FOCUS_HIGHLIGHT_MS)
        controller.clearFocus(ui.focusToken)
    }

    Box(modifier.fillMaxSize()) {
        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            state = listState,
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 96.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            item(key = "bots_header") {
                BotsTelemetryHeader(
                    ui = ui,
                    permissions = permissions,
                    strings = strings,
                    onRefresh = { controller.refresh(force = true) },
                    onSelectSubTab = controller::selectSubTab,
                )
            }

            if (showScopeStrip) {
                item(key = "bots_scope_strip") {
                    BotsScopeLockBanner(permissions = permissions, strings = strings)
                }
            }

            if (showFeedback) {
                item(key = "bots_feedback") {
                    BotsFeedbackStrip(
                        error = ui.error?.let { strings.errorMessage(it, privacy) },
                        notice = ui.notice?.let { strings.noticeText(it, privacy) },
                        onDismiss = controller::dismissBanner,
                    )
                }
            }

            if (showSearchBar) {
                item(key = "bots_search") {
                    val onBots = ui.subTab == BotsSubTab.Bots
                    BotsSearchFilterBar(
                        query = searchQuery,
                        shown = if (onBots) shownBots.size else shownPending.size + shownResolved.size,
                        total = if (onBots) ui.bots.size else ui.pendingNeedsYou.size + ui.resolvedNeedsYou.size,
                        privacy = privacy,
                        korean = strings.korean,
                        onQueryChange = {
                            searchQuery = it
                            // Whoever starts a search is done with the card a link opened. Clearing it must not scroll back there.
                            if (focusIndex != null) controller.clearFocus(ui.focusToken)
                        },
                    )
                }
            }

            if (ui.loading && ui.snapshot == null) {
                item(key = "bots_loading") {
                    Box(Modifier.fillMaxWidth().padding(vertical = 36.dp), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(24.dp),
                            strokeWidth = 2.dp,
                            color = tokens.signalOrange,
                        )
                    }
                }
            } else when (ui.subTab) {
                BotsSubTab.Bots -> {
                    if (ui.bots.isEmpty()) {
                        item(key = "bots_empty") {
                            BotsEmptyModule(
                                title = strings.emptyBotsTitle,
                                body = strings.emptyBotsBody,
                            )
                        }
                    } else if (shownBots.isEmpty()) {
                        item(key = "bots_no_match") {
                            BotsNoMatchesModule(searchQuery, strings.korean) { searchQuery = "" }
                        }
                    } else {
                        items(shownBots, key = { "bot:${it.id}" }) { bot ->
                            val nextRunText = remember(bot.nextRunAt, now, strings.korean) {
                                formatRelativeTimestamp(bot.nextRunAt, now, strings.korean)
                            }
                            val lastRunText = remember(bot.lastOutcome, bot.lastRunAt, now, strings) {
                                bot.lastOutcomeKind?.let(strings::outcomeLabel)
                                    ?: formatRelativeTimestamp(bot.lastRunAt, now, strings.korean)
                            }
                            BotInstrumentCard(
                                bot = bot,
                                dryRun = ui.dryRunsByBotId[bot.id],
                                permissions = permissions,
                                strings = strings,
                                privacy = privacy,
                                nextRunText = nextRunText,
                                lastRunText = lastRunText,
                                highlighted = bot.id == ui.focusedBotId,
                                isTriggering =bot.id in ui.triggeringBotIds,
                                isToggling = bot.id in ui.togglingBotIds,
                                isDryRunning = bot.id in ui.dryRunningBotIds,
                                onDryRun = { controller.dryRunBot(bot.id, openSheet = true) },
                                onOpenRuns = { controller.openBotSheet(bot.id, BotSheetTab.Runs) },
                                onTriggerRun = { controller.triggerRun(bot.id, strings.runTriggeredNotice) },
                                onToggleEnabled = { nextEnabled ->
                                    val msg = if (nextEnabled) strings.botEnabledNotice else strings.botPausedNotice
                                    controller.toggleBot(bot.id, nextEnabled, msg)
                                },
                            )
                            val source = controller.sourceThreads[bot.id]
                            if (!privacy && source != null && source in sourceIds) {
                                TextButton(onClick = { openSource(source) }) {
                                    Text(tr("원래 대화 열기", "Open source chat"))
                                }
                            }
                        }
                    }
                }

                BotsSubTab.NeedsYou -> {
                    val drafts = ui.detachedNoteIds(notes.keys)
                    if (drafts.isEmpty() && ui.pendingNeedsYou.isEmpty() && ui.resolvedNeedsYou.isEmpty()) {
                        item(key = "needs_you_empty") {
                            BotsEmptyModule(
                                title = strings.emptyNeedsYouTitle,
                                body = strings.emptyNeedsYouBody,
                            )
                        }
                    } else if (drafts.isEmpty() && shownPending.isEmpty() && shownResolved.isEmpty()) {
                        item(key = "needs_you_no_match") {
                            BotsNoMatchesModule(searchQuery, strings.korean) { searchQuery = "" }
                        }
                    } else {
                        items(shownPending, key = { "ny:${it.id}" }) { item ->
                            val expiryText = remember(item.expiresAt, item.worktreeBranch, now, strings) {
                                formatExpiryBadge(item, now, strings)
                            }
                            NeedsYouDecisionCard(
                                item = item,
                                permissions = permissions,
                                strings = strings,
                                privacy = privacy,
                                expiryText = expiryText,
                                isResponding = item.id in ui.respondingItemIds,
                                highlighted = item.id == ui.focusedNeedsYouId,
                                note = notes[item.id].orEmpty(),
                                onNoteChange = { if (it.isEmpty()) notes.remove(item.id) else notes[item.id] = it },
                                onRespond = { actionId, note ->
                                    controller.respondNeedsYou(item.id, actionId, note)
                                },
                            )
                        }
                        if (shownResolved.isNotEmpty()) {
                            items(shownResolved, key = { "ny_done:${it.id}" }) { item ->
                                NeedsYouDecisionCard(
                                    item = item,
                                    permissions = permissions,
                                    strings = strings,
                                    privacy = privacy,
                                    expiryText = null,
                                    isResponding = false,
                                    highlighted = item.id == ui.focusedNeedsYouId,
                                    onRespond = { _, _ -> },
                                )
                            }
                        }
                        items(drafts, key = { "note:$it" }) { id ->
                            val note = notes[id] ?: return@items
                            InstrumentWell {
                                Text(strings.noteDraft, style = MaterialTheme.typography.labelLarge)
                                if (!privacy) Text(note, style = MaterialTheme.typography.bodySmall)
                                FlowRow {
                                    CopyButton(note)
                                    TextButton(onClick = { notes.remove(id) }) { Text(strings.discardNote) }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    val sheetBot = ui.selectedSheetBot
    if (sheetBot != null) {
        BotRunSheet(
            bot = sheetBot,
            selectedTab = ui.selectedSheetTab,
            dryRun = ui.dryRunsByBotId[sheetBot.id],
            runs = ui.runsByBotId[sheetBot.id],
            loadingDryRun = sheetBot.id in ui.dryRunningBotIds,
            loadingRuns = sheetBot.id in ui.loadingRunsBotIds,
            runsFailed = sheetBot.id in ui.failedRunsBotIds,
            triggeringRun = sheetBot.id in ui.triggeringBotIds,
            permissions = permissions,
            strings = strings,
            privacy = privacy,
            now = now,
            onSelectTab = controller::switchSheetTab,
            onSimulateGate = { controller.dryRunBot(sheetBot.id, openSheet = false) },
            onRefreshRuns = { controller.loadBotRuns(sheetBot.id) },
            onTriggerRun = { controller.triggerRun(sheetBot.id, strings.runTriggeredNotice) },
            onDismiss = controller::closeBotSheet,
        )
    }
}

@Composable
private fun BotsTelemetryHeader(
    ui: BotsUiState,
    permissions: BotPermissions,
    strings: BotsStrings,
    onRefresh: () -> Unit,
    onSelectSubTab: (BotsSubTab) -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val pendingCount = ui.pendingNeedsYouCount
    val runningCount = ui.activeRunCount
    val ledColor = when {
        pendingCount > 0 || runningCount > 0 -> tokens.signalOrange
        ui.armedBotCount > 0 -> StatusColors.Done
        else -> tokens.mutedInk
    }

    InstrumentModule(
        active = pendingCount > 0,
        accent = if (pendingCount > 0 || runningCount > 0) tokens.signalOrange else null,
        spacing = 10.dp,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            HardwareLed(
                color = ledColor,
                lit = permissions.online && (pendingCount > 0 || runningCount > 0 || ui.armedBotCount > 0),
                size = 9.dp,
            )
            InstrumentLabel(strings.deckTitle, modifier = Modifier.weight(1f), color = tokens.ink)
            InstrumentKey(
                onClick = onRefresh,
                enabled = permissions.canFetchBots && !ui.refreshing && !ui.loading,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
            ) {
                if (ui.refreshing) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(13.dp),
                        strokeWidth = 1.8.dp,
                        color = tokens.signalOrange,
                    )
                } else {
                    Icon(Icons.Default.Refresh, contentDescription = strings.refresh, modifier = Modifier.size(14.dp))
                }
                Spacer(Modifier.width(5.dp))
                Text(if (ui.refreshing) strings.refreshing else strings.refresh, maxLines = 1)
            }
        }

        InstrumentWell(padding = PaddingValues(horizontal = 10.dp, vertical = 8.dp), spacing = 4.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TelemetryCell(strings.statArmed, ui.armedBotCount.toString(), tokens.ink, Modifier.weight(1f))
                TelemetryCell(
                    strings.statRunning,
                    runningCount.toString(),
                    if (runningCount > 0) tokens.signalOrange else tokens.ink,
                    Modifier.weight(1f),
                )
                TelemetryCell(
                    strings.statGated,
                    ui.gatedBotCount.toString(),
                    if (ui.gatedBotCount > 0) StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark) else tokens.ink,
                    Modifier.weight(1f),
                )
                TelemetryCell(
                    strings.statNeedsYou,
                    pendingCount.toString(),
                    if (pendingCount > 0) tokens.signalOrange else tokens.ink,
                    Modifier.weight(1f),
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            InstrumentKey(
                onClick = { onSelectSubTab(BotsSubTab.Bots) },
                selected = ui.subTab == BotsSubTab.Bots,
                modifier = Modifier.weight(1f),
            ) {
                Text("${strings.tabBots} · ${ui.bots.size}", maxLines = 1)
            }
            InstrumentKey(
                onClick = { onSelectSubTab(BotsSubTab.NeedsYou) },
                selected = ui.subTab == BotsSubTab.NeedsYou,
                primary = pendingCount > 0 && ui.subTab != BotsSubTab.NeedsYou,
                modifier = Modifier.weight(1f),
            ) {
                Text(
                    if (pendingCount > 0) "${strings.tabNeedsYou} · $pendingCount" else strings.tabNeedsYou,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun TelemetryCell(label: String, value: String, valueColor: Color, modifier: Modifier = Modifier) {
    val tokens = LocalInstrumentTokens.current
    Column(modifier, horizontalAlignment = Alignment.Start) {
        InstrumentLabel(label, color = tokens.mutedInk)
        Text(
            value,
            style = MaterialTheme.typography.titleMedium.telemetry(),
            fontWeight = FontWeight.Bold,
            color = valueColor,
            maxLines = 1,
        )
    }
}

@Composable
private fun BotsScopeLockBanner(permissions: BotPermissions, strings: BotsStrings) {
    val tokens = LocalInstrumentTokens.current
    val warnInk = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
    val (badge, detail) = when {
        !permissions.online -> strings.offlineBadge to strings.offlineBanner
        permissions.scopeMode == BotScopeMode.ViewOnly -> strings.scopeViewOnlyBadge to strings.scopeViewOnlyHint
        permissions.scopeMode == BotScopeMode.WriteOnly -> strings.scopeWriteOnlyBadge to strings.scopeWriteOnlyHint
        else -> strings.scopeApprovalsOnlyBadge to strings.scopeApprovalsOnlyHint
    }

    InstrumentWell(padding = PaddingValues(horizontal = 11.dp, vertical = 9.dp), spacing = 4.dp) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Icon(Icons.Default.Lock, contentDescription = null, modifier = Modifier.size(14.dp), tint = warnInk)
            InstrumentLabel(badge, color = warnInk)
        }
        Text(
            detail,
            style = MaterialTheme.typography.bodySmall,
            color = tokens.mutedInk,
        )
    }
}

@Composable
private fun BotsFeedbackStrip(error: String?, notice: String?, onDismiss: () -> Unit) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    val isError = !error.isNullOrBlank()
    val container = if (isError) colors.errorContainer else tokens.well
    val content = if (isError) colors.onErrorContainer else tokens.ink

    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(8.dp),
        color = container,
        contentColor = content,
        border = BorderStroke(1.dp, if (isError) colors.error.copy(alpha = 0.45f) else tokens.border),
    ) {
        Row(
            modifier = Modifier.padding(start = 12.dp, end = 4.dp, top = 6.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            HardwareLed(
                color = if (isError) colors.error else StatusColors.Done,
                lit = true,
                size = 7.dp,
            )
            Spacer(Modifier.width(8.dp))
            Text(
                text = error ?: notice.orEmpty(),
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.bodySmall,
            )
            IconButton(onClick = onDismiss, modifier = Modifier.size(32.dp)) {
                Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(15.dp))
            }
        }
    }
}

@Composable
private fun BotsEmptyModule(title: String, body: String) {
    val tokens = LocalInstrumentTokens.current
    InstrumentModule(spacing = 6.dp) {
        Text(title, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold, color = tokens.ink)
        Text(body, style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk)
    }
}

/** Narrows the cards of either tab while the reader types. Its badge counts the cards that are left. */
@Composable
private fun BotsSearchFilterBar(
    query: String,
    shown: Int,
    total: Int,
    privacy: Boolean,
    korean: Boolean,
    onQueryChange: (String) -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val focusManager = LocalFocusManager.current
    // Workspaces are masked in privacy mode and cannot be searched for.
    val hint = when {
        korean -> if (privacy) "봇·모델 검색" else "봇·작업 공간·모델 검색"
        privacy -> "Search bots and models"
        else -> "Search bots, workspaces and models"
    }

    InstrumentWell(padding = PaddingValues(start = 10.dp, end = 6.dp, top = 2.dp, bottom = 2.dp), spacing = 0.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(Icons.Default.Search, contentDescription = null, modifier = Modifier.size(16.dp), tint = tokens.mutedInk)
            BasicTextField(
                value = query,
                onValueChange = onQueryChange,
                modifier = Modifier.weight(1f),
                singleLine = true,
                textStyle = MaterialTheme.typography.bodySmall.copy(color = tokens.ink),
                cursorBrush = SolidColor(tokens.signalOrange),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { focusManager.clearFocus() }),
                decorationBox = { field ->
                    Box(Modifier.heightIn(min = 40.dp), contentAlignment = Alignment.CenterStart) {
                        if (query.isEmpty()) {
                            Text(
                                hint,
                                style = MaterialTheme.typography.bodySmall,
                                color = tokens.mutedInk,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        field()
                    }
                },
            )
            ToneBadge(
                text = if (query.isBlank()) "$total" else "$shown/$total",
                ink = if (query.isBlank()) tokens.mutedInk else tokens.signalOrange,
            )
            if (query.isNotEmpty()) {
                IconButton(onClick = { onQueryChange("") }, modifier = Modifier.size(32.dp)) {
                    Icon(
                        Icons.Default.Close,
                        contentDescription = if (korean) "검색 지우기" else "Clear search",
                        modifier = Modifier.size(15.dp),
                        tint = tokens.mutedInk,
                    )
                }
            }
        }
    }
}

@Composable
private fun BotsNoMatchesModule(query: String, korean: Boolean, onClear: () -> Unit) {
    val tokens = LocalInstrumentTokens.current
    InstrumentModule(spacing = 8.dp) {
        Text(
            if (korean) "검색 결과 없음" else "No matches",
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold,
            color = tokens.ink,
        )
        Text(
            if (korean) "이 탭에 ‘${query.trim()}’ 검색어와 일치하는 카드가 없습니다." else "No card on this tab matches “${query.trim()}”.",
            style = MaterialTheme.typography.bodySmall,
            color = tokens.mutedInk,
        )
        InstrumentKey(onClick = onClear) {
            Text(if (korean) "검색 지우기" else "Clear search", maxLines = 1)
        }
    }
}

@Composable
private fun BotInstrumentCard(
    bot: RemoteBotSummary,
    dryRun: RemoteBotDryRunReport?,
    permissions: BotPermissions,
    strings: BotsStrings,
    privacy: Boolean,
    nextRunText: String,
    lastRunText: String,
    highlighted: Boolean,
    isTriggering: Boolean,
    isToggling: Boolean,
    isDryRunning: Boolean,
    onDryRun: () -> Unit,
    onOpenRuns: () -> Unit,
    onTriggerRun: () -> Unit,
    onToggleEnabled: (Boolean) -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    val statusKind = bot.statusKind
    val ledColor = botStatusColor(statusKind, tokens, colors)
    val lit = statusKind != BotStatusKind.Paused
    val projectName = remember(bot.project, privacy) {
        if (privacy && bot.project.isNotEmpty()) QuotasFormatting.maskLabel(bot.project, true) else bot.project
    }
    val effectiveDenial = dryRun?.takeIf { !it.admitted }?.denyReason ?: bot.lastGateDenial

    InstrumentModule(
        modifier = Modifier.focusRing(highlighted),
        active = statusKind == BotStatusKind.Running || statusKind == BotStatusKind.NeedsYou,
        accent = when (statusKind) {
            BotStatusKind.Running, BotStatusKind.NeedsYou -> tokens.signalOrange
            BotStatusKind.BlockedByGate -> StatusColors.NeedsYou
            BotStatusKind.Error -> colors.error
            else -> bot.provider?.brand
        },
        spacing = 10.dp,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            HardwareLed(color = ledColor, lit = lit, size = 8.dp)
            Text(
                bot.name,
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            ToneBadge(
                text = strings.statusLabel(statusKind),
                ink = botStatusInk(statusKind, tokens, colors),
            )
        }

        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            bot.provider?.let { provider ->
                ProviderBadge(provider = provider)
            }
            ToneBadge(
                text = strings.permissionLabel(bot.permissionKind),
                ink = if (bot.isWorktreeWrite) tokens.signalOrange else tokens.mutedInk,
            )
            if (projectName.isNotBlank()) {
                ProjectFolderBadge(folder = projectName)
            }
            if (bot.pendingNeedsYouCount > 0) {
                ToneBadge(
                    text = "${strings.tabNeedsYou} ${bot.pendingNeedsYouCount}",
                    ink = tokens.signalOrange,
                )
            }
        }

        if (!privacy && !bot.description.isNullOrBlank()) {
            Text(
                bot.description,
                style = MaterialTheme.typography.bodySmall,
                color = tokens.mutedInk,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }

        InstrumentWell(padding = PaddingValues(horizontal = 10.dp, vertical = 8.dp), spacing = 6.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = remember(bot, strings) { formatBotSchedule(bot, strings) },
                    style = MaterialTheme.typography.labelMedium.telemetry(),
                    color = tokens.ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Text(
                    text = "${strings.gateFloorLabel} +${bot.minSurplusPct.roundToInt()}%",
                    style = MaterialTheme.typography.labelSmall.telemetry(),
                    color = tokens.mutedInk,
                    maxLines = 1,
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                MiniReadout(
                    label = strings.nextRunLabel,
                    value = nextRunText,
                )
                MiniReadout(
                    label = strings.lastRunLabel,
                    value = lastRunText,
                )
                MiniReadout(
                    label = strings.runsTodayLabel,
                    value = "${bot.runsToday}/${bot.maxRunsPerDay}",
                )
            }

            if (!effectiveDenial.isNullOrBlank()) {
                val warnInk = StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
                HorizontalDivider(color = tokens.border)
                Text(
                    text = strings.gateDenyExplanation(effectiveDenial),
                    style = MaterialTheme.typography.bodySmall,
                    color = warnInk,
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            InstrumentKey(
                onClick = onDryRun,
                enabled = permissions.canDryRun && !isDryRunning,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 7.dp),
            ) {
                Text(if (isDryRunning) strings.actionSimulating else strings.actionDryRun, maxLines = 1)
            }
            InstrumentKey(
                onClick = onOpenRuns,
                enabled = permissions.canFetchRuns,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 7.dp),
            ) {
                Text(strings.actionRunsAndGate, maxLines = 1)
            }
            val canToggleBot = permissions.canToggleBot(bot)
            val canTriggerBot = permissions.canTriggerRun(bot)
            val scopeLocked = !permissions.allowWrite || (bot.isWorktreeWrite && !permissions.allowApprovals)
            val warnings = strings.botPauseWarnings(bot)
            var confirmPause by remember(bot.id, bot.enabled, warnings.isEmpty()) { mutableStateOf(false) }
            if (confirmPause) {
                AlertDialog(
                    onDismissRequest = { confirmPause = false },
                    title = { Text(strings.pauseTitle) },
                    text = { Text(warnings.joinToString("\n")) },
                    confirmButton = {
                        TextButton(enabled = canToggleBot && !isToggling, onClick = {
                            confirmPause = false
                            onToggleEnabled(false)
                        }) { Text(strings.actionPause) }
                    },
                    dismissButton = { TextButton(onClick = { confirmPause = false }) { Text(stringResource(R.string.cancel)) } },
                )
            }
            InstrumentKey(
                onClick = { if (warnings.isEmpty()) onToggleEnabled(!bot.enabled) else confirmPause = true },
                enabled = canToggleBot && !isToggling,
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 7.dp),
            ) {
                if (scopeLocked) {
                    Icon(Icons.Default.Lock, contentDescription = null, modifier = Modifier.size(12.dp))
                    Spacer(Modifier.width(4.dp))
                }
                Text(if (bot.enabled) strings.actionPause else strings.actionEnable, maxLines = 1)
            }
            InstrumentKey(
                onClick = onTriggerRun,
                enabled = canTriggerBot && !isTriggering && statusKind != BotStatusKind.Running,
                primary = canTriggerBot,
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 7.dp),
            ) {
                if (scopeLocked) {
                    Icon(Icons.Default.Lock, contentDescription = null, modifier = Modifier.size(12.dp))
                    Spacer(Modifier.width(4.dp))
                }
                Text(
                    if (isTriggering || statusKind == BotStatusKind.Running) strings.actionRunning else strings.actionRunNow,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun NeedsYouDecisionCard(
    item: RemoteNeedsYouItem,
    permissions: BotPermissions,
    strings: BotsStrings,
    privacy: Boolean = false,
    expiryText: String?,
    isResponding: Boolean,
    highlighted: Boolean,
    note: String = "",
    onNoteChange: (String) -> Unit = {},
    onRespond: (actionId: String, note: String) -> Unit,
) {
    val tokens = LocalInstrumentTokens.current
    val colors = MaterialTheme.colorScheme
    val pending = item.isPending
    val maskedProject = remember(item.project, privacy) {
        item.project?.takeIf { it.isNotBlank() }?.let { QuotasFormatting.maskLabel(it, privacy) }
    }
    val visibleBranch = if (privacy) null else item.worktreeBranch?.takeIf { it.isNotBlank() }
    val actions = remember(item.suggestedActions) {
        item.suggestedActions.ifEmpty {
            listOf(
                RemoteNeedsYouAction(id = "acknowledge", labelEn = "Acknowledge", labelKo = "확인", style = "primary"),
                RemoteNeedsYouAction(id = "dismiss", labelEn = "Dismiss", labelKo = "닫기", style = "secondary"),
            )
        }
    }

    InstrumentModule(
        modifier = Modifier.focusRing(highlighted),
        active = pending || highlighted,
        accent = if (pending) tokens.signalOrange else tokens.mutedInk,
        spacing = 10.dp,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            HardwareLed(
                color = if (pending) tokens.signalOrange else StatusColors.Done,
                lit = pending,
                size = 8.dp,
            )
            // The provider sits among the badges below, which leaves this line the width to be read in full.
            Text(
                remember(item, privacy) { formatNeedsYouItemContext(item, privacy) },
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                color = tokens.ink,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            if (expiryText != null && pending) {
                ToneBadge(
                    text = expiryText,
                    ink = if (expiryText == strings.expiredBadge) colors.error else tokens.signalOrange,
                )
            } else if (!pending) {
                ToneBadge(
                    text = strings.resolvedNeedsYouLabel(item),
                    ink = tokens.mutedInk,
                )
            }
        }

        Text(
            if (privacy) "${item.botName.ifBlank { item.botId }} — ${strings.tabNeedsYou}" else item.title,
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
            color = tokens.ink,
        )

        if (privacy) {
            if (item.summary.isNotBlank() || !item.diffPreview.isNullOrBlank() || !item.worktreeBranch.isNullOrBlank()) {
                Text(
                    strings.privacyMaskedNotice,
                    style = MaterialTheme.typography.bodySmall,
                    color = tokens.mutedInk,
                )
            }
        } else if (item.summary.isNotBlank()) {
            Text(
                item.summary,
                style = MaterialTheme.typography.bodySmall,
                color = tokens.ink.copy(alpha = 0.88f),
            )
        }

        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            ProviderBadge(provider = item.provider)
            maskedProject?.let { folder ->
                ProjectFolderBadge(folder = folder)
            }
            visibleBranch?.let { branch ->
                ToneBadge(text = "${strings.branchPrefix} $branch", ink = tokens.mutedInk)
            }
        }

        if (!privacy && !item.diffPreview.isNullOrBlank()) {
            InstrumentWell(padding = PaddingValues(10.dp), spacing = 4.dp) {
                InstrumentLabel(strings.diffPreviewLabel, color = tokens.mutedInk)
                RedactedDiffBlock(diff = item.diffPreview, maxLines = 16)
            }
        }

        if (pending) {
            var confirming by remember(item.id, privacy) { mutableStateOf<String?>(null) }
            val canRespond = permissions.canRespondNeedsYou && !isResponding
            if (privacy && actions.any { it.id == "merge_worktree" }) {
                Text(strings.privacyMergeBlockedHint, style = MaterialTheme.typography.bodySmall, color = tokens.mutedInk)
            }
            InstrumentWell(padding = PaddingValues(horizontal = 10.dp, vertical = 8.dp), spacing = 0.dp) {
                Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterStart) {
                    if (note.isEmpty()) {
                        Text(
                            strings.notePlaceholder,
                            style = MaterialTheme.typography.bodySmall,
                            color = tokens.mutedInk,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    BasicTextField(
                        value = note,
                        onValueChange = { if (it.length <= 500) onNoteChange(it) },
                        enabled = permissions.canRespondNeedsYou && !isResponding,
                        singleLine = true,
                        textStyle = MaterialTheme.typography.bodySmall.copy(color = tokens.ink),
                        cursorBrush = SolidColor(tokens.signalOrange),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (action in actions) {
                    val canAct = canRespond && !(privacy && action.id == "merge_worktree")
                    val needsConfirmation = item.needsConfirmation(action.id)
                    val deletesOnDismiss = needsConfirmation && action.id == "dismiss"
                    val label = if (deletesOnDismiss) strings.dismissAndDelete else action.localizedLabel(strings.korean)
                    InstrumentKey(
                        onClick = {
                            if (needsConfirmation) confirming = action.id else onRespond(action.id, note)
                        },
                        enabled = canAct,
                        primary = action.isPrimary && canAct,
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        if (!permissions.allowApprovals) {
                            Icon(Icons.Default.Lock, contentDescription = null, modifier = Modifier.size(12.dp))
                            Spacer(Modifier.width(4.dp))
                        }
                        Text(
                            text = label,
                            color = if ((action.isDanger || deletesOnDismiss) && canAct && !action.isPrimary) colors.error else Color.Unspecified,
                            maxLines = 1,
                        )
                    }
                    if (confirming == action.id && needsConfirmation) {
                        AlertDialog(
                            onDismissRequest = { confirming = null },
                            title = { Text(label) },
                            text = { Text(strings.decisionWarning(action.id)) },
                            confirmButton = {
                                TextButton(enabled = canAct, onClick = {
                                    confirming = null
                                    onRespond(action.id, note)
                                }) {
                                    Text(label, color = if (action.id == "merge_worktree") Color.Unspecified else colors.error)
                                }
                            },
                            dismissButton = { TextButton(onClick = { confirming = null }) { Text(stringResource(R.string.cancel)) } },
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun ProviderBadge(provider: Provider) {
    val tokens = LocalInstrumentTokens.current
    val accentInk = provider.accent()
    Surface(
        shape = RoundedCornerShape(5.dp),
        color = provider.brand.copy(alpha = if (tokens.dark) 0.18f else 0.12f),
        border = BorderStroke(1.dp, provider.brand.copy(alpha = 0.35f)),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            ProviderEmblem(provider = provider, size = 12.dp, dark = tokens.dark)
            Text(
                quotaServiceName(provider),
                style = MaterialTheme.typography.labelSmall.telemetry(),
                color = accentInk,
                maxLines = 1,
            )
        }
    }
}

@Composable
internal fun ProjectFolderBadge(folder: String) {
    val tokens = LocalInstrumentTokens.current
    Surface(
        shape = RoundedCornerShape(5.dp),
        color = tokens.well,
        border = BorderStroke(1.dp, tokens.border),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Icon(Icons.Outlined.Folder, contentDescription = null, modifier = Modifier.size(12.dp), tint = tokens.mutedInk)
            Text(
                folder,
                style = MaterialTheme.typography.labelSmall.telemetry(),
                color = tokens.ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
internal fun ToneBadge(text: String, ink: Color) {
    Surface(
        shape = RoundedCornerShape(5.dp),
        color = ink.copy(alpha = 0.13f),
        border = BorderStroke(1.dp, ink.copy(alpha = 0.32f)),
    ) {
        Text(
            text = text.uppercase(Locale.ROOT),
            modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
            style = NocapTypography.labelSmall,
            color = ink,
            maxLines = 1,
        )
    }
}

@Composable
private fun MiniReadout(label: String, value: String) {
    val tokens = LocalInstrumentTokens.current
    Column {
        InstrumentLabel(label, color = tokens.mutedInk)
        Text(
            value,
            style = MaterialTheme.typography.labelMedium.telemetry(),
            color = tokens.ink,
            maxLines = 1,
        )
    }
}

@Composable
internal fun RedactedDiffBlock(diff: String, maxLines: Int = 24) {
    val tokens = LocalInstrumentTokens.current
    val addColor = StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
    val delColor = MaterialTheme.colorScheme.error
    val (lines, truncated) = remember(diff, maxLines) {
        val head = diff.lineSequence().take(maxLines + 1).toList()
        head.take(maxLines) to (head.size > maxLines)
    }

    Column(
        modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(1.dp),
    ) {
        for (line in lines) {
            val lineColor = when {
                line.startsWith("+") && !line.startsWith("+++") -> addColor
                line.startsWith("-") && !line.startsWith("---") -> delColor
                line.startsWith("@@") -> tokens.signalOrange
                else -> tokens.ink.copy(alpha = 0.86f)
            }
            Text(
                text = line,
                fontFamily = FontFamily.Monospace,
                fontSize = 11.sp,
                lineHeight = 15.sp,
                color = lineColor,
                maxLines = 1,
            )
        }
        if (truncated) {
            Text(
                text = "…",
                fontFamily = FontFamily.Monospace,
                fontSize = 11.sp,
                color = tokens.mutedInk,
            )
        }
    }
}

internal fun botStatusColor(status: BotStatusKind, tokens: InstrumentTokens, colors: ColorScheme): Color = when (status) {
    BotStatusKind.Running, BotStatusKind.NeedsYou -> tokens.signalOrange
    BotStatusKind.Idle -> StatusColors.Done
    BotStatusKind.BlockedByGate -> StatusColors.NeedsYou
    BotStatusKind.Error -> colors.error
    BotStatusKind.Paused -> tokens.mutedInk
}

internal fun botStatusInk(status: BotStatusKind, tokens: InstrumentTokens, colors: ColorScheme): Color = when (status) {
    BotStatusKind.Running, BotStatusKind.NeedsYou -> tokens.signalOrange
    BotStatusKind.Idle -> StatusColors.ink(AgentInboxStatus.DoneUnread, tokens.dark)
    BotStatusKind.BlockedByGate -> StatusColors.ink(AgentInboxStatus.NeedsYou, tokens.dark)
    BotStatusKind.Error -> colors.error
    BotStatusKind.Paused -> tokens.mutedInk
}

private val englishIntervalSummaryRegex = Regex("""^every\s+(\d+)\s*([hm])$""", RegexOption.IGNORE_CASE)
private val englishCronSummaryRegex = Regex("""^cron\s+(.+)$""", RegexOption.IGNORE_CASE)

private fun formatIntervalMins(mins: Int, korean: Boolean): String =
    if (mins >= 60 && mins % 60 == 0) {
        val hrs = mins / 60
        if (korean) "${hrs}시간마다" else "EVERY ${hrs}H"
    } else {
        if (korean) "${mins}분마다" else "EVERY ${mins}M"
    }

internal fun formatBotSchedule(bot: RemoteBotSummary, strings: BotsStrings): String {
    val kind = bot.scheduleKind?.trim()?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() }
    val core = when (kind) {
        "cron" -> bot.cronExpr?.takeIf { it.isNotBlank() }?.let { "CRON $it" } ?: strings.scheduleManual
        "interval" -> bot.intervalMins?.takeIf { it > 0 }?.let { formatIntervalMins(it, strings.korean) }
            ?: strings.scheduleManual
        "manual_only", "manual" -> strings.scheduleManual
        else -> {
            val raw = bot.scheduleSummary?.trim()?.takeIf { it.isNotEmpty() }
            if (raw == null || raw.equals("manual", ignoreCase = true) || raw.equals("manual only", ignoreCase = true)) {
                strings.scheduleManual
            } else {
                val intervalMatch = englishIntervalSummaryRegex.matchEntire(raw)
                val cronMatch = englishCronSummaryRegex.matchEntire(raw)
                when {
                    intervalMatch != null -> {
                        val value = intervalMatch.groupValues[1].toIntOrNull() ?: 0
                        val unit = intervalMatch.groupValues[2].lowercase(Locale.ROOT)
                        val mins = if (unit == "h") value * 60 else value
                        if (mins > 0) formatIntervalMins(mins, strings.korean) else raw.uppercase(Locale.ROOT)
                    }
                    cronMatch != null -> "CRON ${cronMatch.groupValues[1].trim()}"
                    else -> raw.uppercase(Locale.ROOT)
                }
            }
        }
    }
    val startH = bot.activeHoursStart
    val endH = bot.activeHoursEnd
    if (startH != null && endH != null && kind != "manual_only" && core != strings.scheduleManual) {
        val activeSpan = String.format(Locale.US, "%02d:00–%02d:00", startH.coerceIn(0, 23), endH.coerceIn(0, 23))
        return "$core · $activeSpan"
    }
    return core
}

private val hhmmFormatter: DateTimeFormatter = DateTimeFormatter.ofPattern("MM-dd HH:mm", Locale.US)

internal fun formatRelativeTimestamp(iso: String?, now: Instant, korean: Boolean): String {
    val target = QuotasFormatting.instant(iso) ?: return "—"
    val diffSecs = Duration.between(now, target).seconds
    val absMins = abs(diffSecs) / 60
    if (abs(diffSecs) < 60) return if (korean) "방금" else "now"
    val span = when {
        absMins >= 1440 -> "${absMins / 1440}d"
        absMins >= 60 -> "${absMins / 60}h${absMins % 60}m"
        else -> "${absMins}m"
    }
    return if (diffSecs >= 0) {
        if (korean) "${span} 후" else "in $span"
    } else {
        if (korean) "${span} 전" else "$span ago"
    }
}

internal fun formatAbsoluteLocal(iso: String?): String {
    val target = QuotasFormatting.instant(iso) ?: return iso.orEmpty()
    return hhmmFormatter.format(target.atZone(ZoneId.systemDefault()))
}

internal fun formatExpiryBadge(item: RemoteNeedsYouItem, now: Instant, strings: BotsStrings): String? {
    val exp = QuotasFormatting.instant(item.expiresAt) ?: return null
    if (!exp.isAfter(now)) return strings.expiredBadge
    val mins = Duration.between(now, exp).toMinutes()
    val span = when {
        mins >= 60 -> "${mins / 60}h"
        mins > 0 -> "${mins}m"
        else -> "<1m"
    }
    val prefix = if (item.worktreeBranch.isNullOrBlank()) strings.expiresPrefix else strings.changesDeletedPrefix
    return "$prefix $span"
}
