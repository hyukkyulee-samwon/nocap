package com.nocap.mobile.ui.bots

import androidx.compose.runtime.*
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.compose.currentStateAsState
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.NocapViewModel
import com.nocap.mobile.ui.SessionUi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*

enum class BotsSubTab { Bots, NeedsYou }
enum class BotSheetTab { Gate, Runs }

/**
 * Abstraction over JNI `NativeCore` bot endpoints so `BotsController` can be deterministically
 * unit-tested across all 4 `(allowWrite, allowApprovals)` device scope combinations on the JVM.
 */
interface BotsTransport {
    fun createChatBot(endpoint: String, bearer: String, threadId: String, draft: String): String = """{"ok":false}"""
    fun fetchBots(endpoint: String, bearer: String): String
    fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String
    fun dryRunBot(endpoint: String, bearer: String, botId: String): String
    fun triggerBotRun(endpoint: String, bearer: String, botId: String): String
    fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String
    fun respondNeedsYou(endpoint: String, bearer: String, itemId: String, actionId: String, note: String): String
}

object NativeBotsTransport : BotsTransport {
    override fun createChatBot(endpoint: String, bearer: String, threadId: String, draft: String): String =
        NativeCore.nativeCreateChatBot(endpoint, bearer, threadId, draft)

    override fun fetchBots(endpoint: String, bearer: String): String =
        NativeCore.nativeFetchBots(endpoint, bearer)

    override fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String =
        NativeCore.nativeFetchBotRuns(endpoint, bearer, botId, limit)

    override fun dryRunBot(endpoint: String, bearer: String, botId: String): String =
        NativeCore.nativeDryRunBot(endpoint, bearer, botId)

    override fun triggerBotRun(endpoint: String, bearer: String, botId: String): String =
        NativeCore.nativeTriggerBotRun(endpoint, bearer, botId)

    override fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String =
        NativeCore.nativeToggleBot(endpoint, bearer, botId, enabled)

    override fun respondNeedsYou(
        endpoint: String,
        bearer: String,
        itemId: String,
        actionId: String,
        note: String,
    ): String = NativeCore.nativeRespondNeedsYou(endpoint, bearer, itemId, actionId, note)
}

data class BotsCredentials(
    val deviceId: String,
    val endpointCandidates: String,
    val bearerToken: String,
)

@Immutable
data class BotNotice(val message: String?, val actionId: String? = null)

@Immutable
data class BotsUiState(
    val loading: Boolean = false,
    val refreshing: Boolean = false,
    val snapshot: RemoteBotsSnapshot? = null,
    val subTab: BotsSubTab = BotsSubTab.Bots,
    val error: String? = null,
    val notice: BotNotice? = null,
    val triggeringBotIds: Set<String> = emptySet(),
    val togglingBotIds: Set<String> = emptySet(),
    val dryRunningBotIds: Set<String> = emptySet(),
    val respondingItemIds: Set<String> = emptySet(),
    val loadingRunsBotIds: Set<String> = emptySet(),
    val failedRunsBotIds: Set<String> = emptySet(),
    val dryRunsByBotId: Map<String, RemoteBotDryRunReport> = emptyMap(),
    val runsByBotId: Map<String, List<RemoteBotRunSummary>> = emptyMap(),
    val selectedSheetBotId: String? = null,
    val selectedSheetTab: BotSheetTab = BotSheetTab.Gate,
    val focusedNeedsYouId: String? = null,
    val focusedBotId: String? = null,
    /** Changes with every deep link, so following the same one again scrolls again. */
    val focusToken: Int = 0,
) {
    val bots: List<RemoteBotSummary> get() = snapshot?.bots.orEmpty()
    val pendingNeedsYou: List<RemoteNeedsYouItem> get() = snapshot?.pendingItems.orEmpty()
    val resolvedNeedsYou: List<RemoteNeedsYouItem>
        get() = snapshot?.needsYou?.filterNot { it.isPending }.orEmpty()
    val pendingNeedsYouCount: Int get() = snapshot?.effectivePendingNeedsYouCount ?: 0
    val activeRunCount: Int get() = snapshot?.effectiveActiveRunCount ?: 0
    val armedBotCount: Int get() = bots.count { it.enabled }
    val gatedBotCount: Int get() = bots.count { it.statusKind == BotStatusKind.BlockedByGate }
    val selectedSheetBot: RemoteBotSummary?
        get() = selectedSheetBotId?.let { id -> bots.firstOrNull { it.id == id } }
}

internal const val MAX_CACHED_RUN_BOTS = 8
internal const val ACTIVE_RUN_POLL_INTERVAL_MS = 5_000L
private const val MAX_DECISION_RETRIES = 2

internal fun putBoundedRunsCache(
    current: Map<String, List<RemoteBotRunSummary>>,
    botId: String,
    runs: List<RemoteBotRunSummary>,
    maxBots: Int = MAX_CACHED_RUN_BOTS,
): Map<String, List<RemoteBotRunSummary>> {
    val limit = maxBots.coerceAtLeast(1)
    val next = LinkedHashMap<String, List<RemoteBotRunSummary>>(minOf(current.size + 1, limit + 1))
    for ((k, v) in current) {
        if (k != botId) next[k] = v
    }
    next[botId] = runs
    while (next.size > limit) {
        val eldest = next.keys.firstOrNull() ?: break
        next.remove(eldest)
    }
    return next
}

internal fun touchBoundedRunsCache(
    current: Map<String, List<RemoteBotRunSummary>>,
    botId: String,
): Map<String, List<RemoteBotRunSummary>> {
    val existing = current[botId] ?: return current
    return putBoundedRunsCache(current, botId, existing)
}

/**
 * Whether a refused decision may mean the list is out of date. The native client drops the HTTP status, so a
 * 409 Conflict is recognised by elimination: anything but a scope, sign-in or connection failure.
 */
internal fun respondFailureNeedsRefresh(error: String?): Boolean = error !in setOf(
    "write access required", "approval access required", "access denied", "auth_revoked", "unauthorized",
    "mac_unreachable", "tls_verification_failed",
)

/** Keeps the previous instances of unchanged rows, so a poll that changed nothing recomposes no card. */
private fun <T : Any> reuseUnchanged(previous: List<T>?, next: List<T>, id: (T) -> String): List<T> {
    if (previous.isNullOrEmpty()) return next
    if (previous == next) return previous
    val previousById = previous.associateBy(id)
    return next.map { row -> previousById[id(row)]?.takeIf { it == row } ?: row }
}

class BotsController(
    private val scope: CoroutineScope,
    private val transport: BotsTransport = NativeBotsTransport,
    private val ioDispatcher: CoroutineDispatcher = Dispatchers.IO,
    private val activePollIntervalMs: Long = ACTIVE_RUN_POLL_INTERVAL_MS,
    /** Called with every complete list of pending decisions, and the time it was requested. */
    private val onPendingNeedsYou: (ids: Set<String>, asOfMs: Long) -> Unit = { _, _ -> },
) {
    private val mutableUi = MutableStateFlow(BotsUiState())
    val ui: StateFlow<BotsUiState> = mutableUi.asStateFlow()

    var permissions: BotPermissions = BotPermissions(online = false, allowWrite = false, allowApprovals = false)
        private set

    private var credentials: BotsCredentials? = null
    private var generation: Long = 0L
    private var fetchJob: Job? = null
    private var requestedRevision: ULong? = null
    private var syncedRevision: ULong? = null
    private var decisionRetries = 0
    private var tabActive: Boolean = false
    private var activePollJob: Job? = null
    /** Only one simulation per bot can be in flight. An enabled change invalidates it until completion. */
    private val validSimulations = mutableSetOf<String>()
    /** A sheet waiting for the Mac to be reachable or for an older history request to finish. */
    private var runsWantedForBotId: String? = null
    internal val decisionNotes = mutableStateMapOf<String, String>()

    fun setTabActive(active: Boolean) {
        if (tabActive == active) return
        tabActive = active
        syncActiveRunPolling()
    }

    private fun syncActiveRunPolling() {
        val shouldPoll = tabActive &&
            permissions.canFetchBots &&
            credentials != null &&
            mutableUi.value.activeRunCount > 0 &&
            activePollIntervalMs > 0L
        if (!shouldPoll) {
            activePollJob?.cancel()
            activePollJob = null
            return
        }
        if (activePollJob?.isActive == true) return
        val gen = generation
        activePollJob = scope.launch {
            while (isActive && gen == generation && tabActive && permissions.canFetchBots &&
                credentials != null && mutableUi.value.activeRunCount > 0
            ) {
                delay(activePollIntervalMs)
                if (!isActive || gen != generation || !tabActive || !permissions.canFetchBots ||
                    credentials == null || mutableUi.value.activeRunCount <= 0
                ) {
                    break
                }
                // Let the list and a possible running-to-idle transition request the same history read.
                val sheet = mutableUi.value
                val id = sheet.selectedSheetBotId
                if (id != null && sheet.selectedSheetTab == BotSheetTab.Runs && id !in sheet.loadingRunsBotIds) {
                    runsWantedForBotId = id
                }
                refresh(force = false)
            }
        }
    }

    fun syncEnvironment(newPermissions: BotPermissions, newCredentials: BotsCredentials?) {
        val prevCreds = credentials
        if (newPermissions == permissions && newCredentials == prevCreds) return
        val pairingChanged = prevCreds?.deviceId != newCredentials?.deviceId ||
            prevCreds?.bearerToken != newCredentials?.bearerToken
        if (!newPermissions.online || newCredentials != prevCreds) decisionRetries = 0
        permissions = newPermissions
        credentials = newCredentials
        if (pairingChanged) {
            generation++
            requestedRevision = null
            syncedRevision = null
            validSimulations.clear()
            fetchJob?.cancel()
            activePollJob?.cancel()
            activePollJob = null
            // The first pairing seen has nothing to clear, and a tapped notification may already have set the focus.
            if (prevCreds != null) {
                decisionNotes.clear()
                sourceThreads.clear()
                runsWantedForBotId = null
                mutableUi.value = BotsUiState()
            }
        }
        syncActiveRunPolling()
    }

    fun selectSubTab(tab: BotsSubTab) {
        mutableUi.update { it.copy(subTab = tab) }
    }

    /**
     * Points the screen at a decision, or at a bot and its runs. Works before the list has loaded: the focus
     * waits for the matching card, and is dropped once a loaded list turns out not to have it.
     */
    fun focusDeepLink(botId: String? = null, needsYouId: String? = null) {
        val decision = needsYouId?.takeIf { it.isNotBlank() }
        val bot = botId?.takeIf { it.isNotBlank() }
        if (decision == null && bot == null) return
        mutableUi.update {
            it.copy(
                subTab = if (decision != null) BotsSubTab.NeedsYou else BotsSubTab.Bots,
                focusedNeedsYouId = decision,
                focusedBotId = bot.takeIf { decision == null },
                focusToken = it.focusToken + 1,
                selectedSheetBotId = null,
            )
        }
        if (decision == null && bot != null) {
            openBotSheet(bot, BotSheetTab.Runs)
        } else {
            runsWantedForBotId = null
        }
        refresh(force = true)
    }

    /** Ends the highlight of the deep link numbered [token], unless a newer one has replaced it. */
    fun clearFocus(token: Int) {
        mutableUi.update {
            if (it.focusToken == token) it.copy(focusedNeedsYouId = null, focusedBotId = null) else it
        }
    }

    fun dismissBanner() {
        mutableUi.update { it.copy(error = null, notice = null) }
    }

    /** Opening the tab always asks again: a decision may have been made on the Mac a moment ago. */
    fun onTabVisible(): Boolean {
        decisionRetries = 0
        return refresh(force = false)
    }

    fun openBotSheet(botId: String, tab: BotSheetTab = BotSheetTab.Gate) {
        mutableUi.update {
            it.copy(
                selectedSheetBotId = botId,
                selectedSheetTab = tab,
                runsByBotId = if (tab == BotSheetTab.Runs) touchBoundedRunsCache(it.runsByBotId, botId) else it.runsByBotId,
                error = null,
            )
        }
        requestSheetData(botId, tab)
    }

    fun switchSheetTab(tab: BotSheetTab) {
        val botId = mutableUi.value.selectedSheetBotId ?: return
        mutableUi.update {
            it.copy(
                selectedSheetTab = tab,
                runsByBotId = if (tab == BotSheetTab.Runs) touchBoundedRunsCache(it.runsByBotId, botId) else it.runsByBotId,
            )
        }
        requestSheetData(botId, tab)
    }

    private fun requestSheetData(botId: String, tab: BotSheetTab) {
        runsWantedForBotId = botId.takeIf { tab == BotSheetTab.Runs }
        when (tab) {
            BotSheetTab.Gate -> if (botId !in mutableUi.value.dryRunsByBotId) dryRunBot(botId, openSheet = false)
            BotSheetTab.Runs -> loadWantedRuns()
        }
    }

    private fun loadWantedRuns() {
        val id = runsWantedForBotId ?: return
        val ui = mutableUi.value
        if (!permissions.canFetchRuns || credentials == null || id in ui.loadingRunsBotIds) return
        runsWantedForBotId = null
        if (ui.selectedSheetBotId == id && ui.selectedSheetTab == BotSheetTab.Runs) loadBotRuns(id)
    }

    fun closeBotSheet() {
        runsWantedForBotId = null
        mutableUi.update { it.copy(selectedSheetBotId = null) }
    }

    /** Runs in the foreground effect, so going offline or leaving the foreground stops retries. */
    internal suspend fun refreshForDecisionRevision(
        revision: ULong?,
        initialDelayMs: Long = 1_000L,
        openingTab: Boolean = false,
    ) {
        val gen = generation
        if (requestedRevision != revision) decisionRetries = 0
        requestedRevision = revision
        val started = if (openingTab) onTabVisible() else refresh()
        if (!started || revision == null) return
        // Foreground and alert changes still get one read, but share the same retry budget.
        fun outstanding() = gen == generation && permissions.canFetchBots &&
            (!openingTab || tabActive) &&
            requestedRevision == revision && syncedRevision != revision && decisionRetries < MAX_DECISION_RETRIES
        while (true) {
            fetchJob?.join()
            if (!outstanding()) return
            delay(initialDelayMs shl decisionRetries)
            if (!outstanding()) return
            if (refresh(force = false)) decisionRetries++
        }
    }

    /** [keepError] leaves the banner up when the refresh is itself the reaction to that error. */
    fun refresh(force: Boolean = true, keepError: Boolean = false): Boolean {
        if (!permissions.canFetchBots) return false
        val creds = credentials ?: return false
        if (!force && fetchJob?.isActive == true) return false
        val gen = generation
        val requestedAtMs = System.currentTimeMillis()
        fetchJob?.cancel()
        mutableUi.update {
            it.copy(
                loading = it.snapshot == null,
                refreshing = it.snapshot != null,
                error = it.error.takeIf { keepError },
            )
        }
        fetchJob = scope.launch {
            val reply = decodeCall(RemoteBotsReply(error = "invalid_response")) {
                val decoded = WireJson.decodeFromString<RemoteBotsReply>(
                    transport.fetchBots(creds.endpointCandidates, creds.bearerToken)
                )
                decoded.copy(snapshot = decoded.snapshot?.sanitized())
            }
            if (!isActive || gen != generation) return@launch
            if (reply.ok && reply.snapshot != null) {
                val previous = mutableUi.value.snapshot
                val sanitized = reply.snapshot.copy(
                    bots = reuseUnchanged(previous?.bots, reply.snapshot.bots) { it.id },
                    needsYou = reuseUnchanged(previous?.needsYou, reply.snapshot.needsYou) { it.id },
                )
                val changed = if (previous?.bots === sanitized.bots ||
                    (mutableUi.value.dryRunsByBotId.isEmpty() && validSimulations.isEmpty())
                ) emptyList() else {
                    val enabled = sanitized.bots.associate { it.id to it.enabled }
                    previous?.bots.orEmpty().filter { it.enabled != enabled[it.id] }.map { it.id }
                }
                validSimulations.removeAll(changed)
                mutableUi.update { cur ->
                    val autoTab = if (cur.snapshot == null && sanitized.effectivePendingNeedsYouCount > 0 && sanitized.bots.isEmpty()) {
                        BotsSubTab.NeedsYou
                    } else cur.subTab
                    cur.copy(
                        loading = false,
                        refreshing = false,
                        snapshot = sanitized,
                        dryRunsByBotId = if (changed.isEmpty()) cur.dryRunsByBotId else cur.dryRunsByBotId - changed,
                        subTab = autoTab,
                        error = cur.error.takeIf { keepError },
                        focusedNeedsYouId = cur.focusedNeedsYouId?.takeIf { id -> sanitized.needsYou.any { it.id == id } },
                        focusedBotId = cur.focusedBotId?.takeIf { id -> sanitized.bots.any { it.id == id } },
                    )
                }
                // The Mac may send fewer items than it counts. A missing one is only resolved if the list is whole.
                val pendingIds = sanitized.pendingItems.mapTo(HashSet()) { it.id }
                if (pendingIds.size >= sanitized.pendingNeedsYouCount) {
                    syncedRevision = requestedRevision
                    onPendingNeedsYou(pendingIds, requestedAtMs)
                }
                val sheet = mutableUi.value
                val bot = sheet.selectedSheetBot
                if (sheet.selectedSheetTab == BotSheetTab.Runs && bot != null && bot.statusKind != BotStatusKind.Running &&
                    previous?.bots?.any { it.id == bot.id && it.statusKind == BotStatusKind.Running } == true
                ) {
                    runsWantedForBotId = bot.id
                }
                loadWantedRuns()
            } else {
                if (tabActive && mutableUi.value.activeRunCount > 0) loadWantedRuns()
                mutableUi.update {
                    it.copy(
                        loading = false,
                        refreshing = false,
                        error = it.error.takeIf { keepError } ?: reply.error ?: "invalid_response",
                    )
                }
            }
            syncActiveRunPolling()
        }
        return true
    }

    fun loadBotRuns(botId: String, limit: Int = 20): Boolean {
        if (!permissions.canFetchRuns || botId.isBlank()) return false
        val creds = credentials ?: return false
        if (botId in mutableUi.value.loadingRunsBotIds) return false
        val gen = generation
        val clamped = limit.coerceIn(1, 50)
        mutableUi.update {
            it.copy(
                loadingRunsBotIds = it.loadingRunsBotIds + botId,
                failedRunsBotIds = it.failedRunsBotIds - botId,
                error = null,
            )
        }
        scope.launch {
            val reply = decodeCall(RemoteBotRunsReply(error = "invalid_response")) {
                val decoded = WireJson.decodeFromString<RemoteBotRunsReply>(
                    transport.fetchBotRuns(creds.endpointCandidates, creds.bearerToken, botId, clamped)
                )
                decoded.copy(runs = decoded.runs.map(RemoteBotRunSummary::sanitized))
            }
            if (gen != generation) return@launch
            if (reply.ok) {
                val cleanRuns = reuseUnchanged(mutableUi.value.runsByBotId[botId], reply.runs) { it.id }
                mutableUi.update {
                    it.copy(
                        loadingRunsBotIds = it.loadingRunsBotIds - botId,
                        runsByBotId = putBoundedRunsCache(it.runsByBotId, botId, cleanRuns),
                    )
                }
            } else {
                mutableUi.update {
                    it.copy(
                        loadingRunsBotIds = it.loadingRunsBotIds - botId,
                        failedRunsBotIds = it.failedRunsBotIds + botId,
                        error = reply.error ?: "invalid_response",
                    )
                }
            }
            loadWantedRuns()
        }
        return true
    }

    /**
     * Read-only Quota Gate dry-run simulation (`GET /api/remote/bots/{id}/dry-run`).
     * Permitted even for `View only` pairings when online.
     */
    fun dryRunBot(botId: String, openSheet: Boolean = true): Boolean {
        if (!permissions.canDryRun || botId.isBlank()) return false
        val creds = credentials ?: return false
        if (openSheet) {
            mutableUi.update { it.copy(selectedSheetBotId = botId, selectedSheetTab = BotSheetTab.Gate) }
        }
        if (botId in mutableUi.value.dryRunningBotIds) return false
        val gen = generation
        validSimulations.add(botId)
        val enabled = mutableUi.value.bots.firstOrNull { it.id == botId }?.enabled
        mutableUi.update { it.copy(dryRunningBotIds = it.dryRunningBotIds + botId, error = null) }
        scope.launch {
            val reply = decodeCall(RemoteBotDryRunReply(error = "invalid_response")) {
                WireJson.decodeFromString<RemoteBotDryRunReply>(
                    transport.dryRunBot(creds.endpointCandidates, creds.bearerToken, botId)
                )
            }
            if (gen != generation) return@launch
            if (!validSimulations.remove(botId)) {
                mutableUi.update { it.copy(dryRunningBotIds = it.dryRunningBotIds - botId) }
            } else if (reply.ok && reply.dryRun != null) {
                mutableUi.update {
                    // A simulation started before a toggle can finish after it.
                    val current = it.bots.firstOrNull { bot -> bot.id == botId }?.enabled
                    it.copy(
                        dryRunningBotIds = it.dryRunningBotIds - botId,
                        dryRunsByBotId = if (current == enabled) it.dryRunsByBotId + (botId to reply.dryRun)
                            else it.dryRunsByBotId,
                    )
                }
            } else {
                mutableUi.update {
                    it.copy(
                        dryRunningBotIds = it.dryRunningBotIds - botId,
                        error = reply.error ?: "invalid_response",
                    )
                }
            }
        }
        return true
    }

    /**
     * Triggers an immediate bot run (`POST /api/remote/bots/{id}/run`).
     * Strictly gated by `permissions.canTriggerRun(bot)` (`online && allowWrite && (!bot.isWorktreeWrite || allowApprovals)`).
     */
    fun triggerRun(botId: String, startedNotice: String? = null): Boolean {
        val knownBot = mutableUi.value.bots.firstOrNull { it.id == botId }
        val allowed = if (knownBot != null) permissions.canTriggerRun(knownBot) else permissions.canTriggerRun
        if (!allowed) {
            if (permissions.online) {
                val err = if (!permissions.allowWrite) "write access required" else "approval access required"
                mutableUi.update { it.copy(error = err) }
            }
            return false
        }
        if (botId.isBlank() || botId in mutableUi.value.triggeringBotIds) return false
        val creds = credentials ?: return false
        val gen = generation
        mutableUi.update { it.copy(triggeringBotIds = it.triggeringBotIds + botId, error = null, notice = null) }
        scope.launch {
            val reply = decodeCall(RemoteBotTriggerReply(error = "invalid_response")) {
                WireJson.decodeFromString<RemoteBotTriggerReply>(
                    transport.triggerBotRun(creds.endpointCandidates, creds.bearerToken, botId)
                )
            }
            if (gen != generation) return@launch
            val updatedDryRuns = reply.dryRun?.let { mutableUi.value.dryRunsByBotId + (botId to it) }
                ?: mutableUi.value.dryRunsByBotId
            if (reply.ok && reply.started) {
                mutableUi.update { cur ->
                    val updatedSnapshot = cur.snapshot?.let { snap ->
                        val nextBots = snap.bots.map { existing ->
                            when {
                                existing.id != botId -> existing
                                reply.bot != null -> reply.bot.sanitized()
                                else -> existing.copy(status = "running")
                            }
                        }
                        snap.copy(bots = nextBots, activeRunCount = maxOf(snap.activeRunCount, 1))
                    }
                    cur.copy(
                        triggeringBotIds = cur.triggeringBotIds - botId,
                        dryRunsByBotId = updatedDryRuns,
                        snapshot = updatedSnapshot,
                        notice = startedNotice?.let { BotNotice(it) },
                        error = null,
                    )
                }
                syncActiveRunPolling()
                refresh(force = true)
            } else {
                val reason = reply.denyReason ?: reply.error ?: "blocked_by_gate"
                val conflict = reply.error == "already_running" || reply.error == "concurrency_limited"
                val denied = reply.bot != null || reply.dryRun?.admitted == false ||
                    reply.denyReason != null || reply.error == "blocked_by_gate"
                // reuseUnchanged retains the row instance until a refresh or mutation changes this bot.
                val current = mutableUi.value.bots.firstOrNull { it.id == botId }
                val stale = current !== knownBot
                val deniedBot = reply.bot?.takeIf { it.id == botId && !stale && current != null }?.sanitized()
                if (deniedBot != null && deniedBot.enabled != current?.enabled) validSimulations.remove(botId)
                mutableUi.update { cur ->
                    cur.copy(
                        triggeringBotIds = cur.triggeringBotIds - botId,
                        dryRunsByBotId = if (stale) cur.dryRunsByBotId else updatedDryRuns,
                        snapshot = if (deniedBot == null) cur.snapshot else cur.snapshot?.copy(
                            bots = cur.bots.map { if (it.id == botId) deniedBot else it },
                        ),
                        error = reason,
                    )
                }
                syncActiveRunPolling()
                if (conflict || (denied && (deniedBot == null || fetchJob?.isActive == true))) {
                    if (!refresh(force = true, keepError = true)) {
                        // Going offline keeps the pairing, but the older list still has to be discarded.
                        fetchJob?.cancel()
                        mutableUi.update { it.copy(loading = false, refreshing = false) }
                    }
                }
            }
        }
        return true
    }

    internal val pairingGeneration get() = generation
    internal val sourceThreads = mutableStateMapOf<String, String>()

    internal suspend fun saveChatBot(form: ChatBotForm): ChatBotSave {
        val creds = credentials ?: return ChatBotSave.Rejected("offline")
        if (generation != form.generation) return ChatBotSave.Rejected("pairing_changed")
        if (!permissions.online) return ChatBotSave.Rejected("offline")
        if (!permissions.canCreateChatBot) return ChatBotSave.Rejected("insufficient_scope")
        if (!form.valid) return ChatBotSave.Rejected("invalid_bot_draft")
        val result = decodeCall<ChatBotSave>(ChatBotSave.Unknown) {
            val raw = transport.createChatBot(creds.endpointCandidates, creds.bearerToken, form.threadId, form.wire())
            chatBotSaveResult(WireJson.parseToJsonElement(raw).jsonObject)
        }
        if (generation != form.generation) return ChatBotSave.Unknown
        if (result is ChatBotSave.Saved) sourceThreads[result.botId] = form.threadId
        if (result !is ChatBotSave.Rejected) refresh(force = true)
        return result
    }

    /**
     * Enables or pauses a bot (`POST /api/remote/bots/{id}/toggle`).
     * Strictly gated by `permissions.canToggleBot(bot)` (`online && allowWrite && (!bot.isWorktreeWrite || allowApprovals)`).
     */
    fun toggleBot(botId: String, enabled: Boolean, toggledNotice: String? = null): Boolean {
        val knownBot = mutableUi.value.bots.firstOrNull { it.id == botId }
        val allowed = if (knownBot != null) permissions.canToggleBot(knownBot) else permissions.canToggleBot
        if (!allowed) {
            if (permissions.online) {
                val err = if (!permissions.allowWrite) "write access required" else "approval access required"
                mutableUi.update { it.copy(error = err) }
            }
            return false
        }
        if (botId.isBlank() || botId in mutableUi.value.togglingBotIds) return false
        val creds = credentials ?: return false
        val gen = generation
        mutableUi.update { it.copy(togglingBotIds = it.togglingBotIds + botId, error = null, notice = null) }
        scope.launch {
            val reply = decodeCall(RemoteBotToggleReply(error = "invalid_response")) {
                WireJson.decodeFromString<RemoteBotToggleReply>(
                    transport.toggleBot(creds.endpointCandidates, creds.bearerToken, botId, enabled)
                )
            }
            if (gen != generation) return@launch
            if (reply.ok) {
                val confirmed = reply.enabled ?: enabled
                validSimulations.remove(botId)
                mutableUi.update { cur ->
                    val updatedSnapshot = cur.snapshot?.let { snap ->
                        val nextBots = snap.bots.map { existing ->
                            when {
                                existing.id != botId -> existing
                                reply.bot != null -> reply.bot.sanitized()
                                else -> existing.copy(
                                    enabled = confirmed,
                                    status = if (confirmed) "idle" else "paused",
                                )
                            }
                        }
                        snap.copy(bots = nextBots)
                    }
                    cur.copy(
                        togglingBotIds = cur.togglingBotIds - botId,
                        snapshot = updatedSnapshot,
                        dryRunsByBotId = cur.dryRunsByBotId - botId,
                        notice = toggledNotice?.let { BotNotice(it) },
                        error = null,
                    )
                }
                refresh(force = true)
            } else {
                mutableUi.update {
                    it.copy(
                        togglingBotIds = it.togglingBotIds - botId,
                        error = reply.error ?: "invalid_response",
                    )
                }
            }
        }
        return true
    }

    /**
     * Resolves a pending `Needs You` item (`POST /api/remote/bots/needs-you/{item_id}/respond`).
     * Strictly gated by `permissions.canRespondNeedsYou` (`online && allowApprovals`).
     */
    fun respondNeedsYou(
        itemId: String,
        actionId: String,
        note: String = "",
    ): Boolean {
        if (!permissions.canRespondNeedsYou) {
            if (permissions.online && !permissions.allowApprovals) {
                mutableUi.update { it.copy(error = "approval access required") }
            }
            return false
        }
        if (itemId.isBlank() || actionId.isBlank() || itemId in mutableUi.value.respondingItemIds) return false
        val creds = credentials ?: return false
        val gen = generation
        mutableUi.update { it.copy(respondingItemIds = it.respondingItemIds + itemId, error = null, notice = null) }
        scope.launch {
            val reply = decodeCall(RemoteNeedsYouRespondReply(error = "invalid_response")) {
                WireJson.decodeFromString<RemoteNeedsYouRespondReply>(
                    transport.respondNeedsYou(creds.endpointCandidates, creds.bearerToken, itemId, actionId, note)
                )
            }
            if (gen != generation) return@launch
            if (reply.ok) {
                if (decisionNotes[itemId] == note) decisionNotes.remove(itemId)
                val updatedItem = reply.item?.sanitized()
                mutableUi.update { cur ->
                    val updatedSnapshot = cur.snapshot?.let { snap ->
                        val nextItems = snap.needsYou.map { existing ->
                            when {
                                existing.id != itemId -> existing
                                updatedItem != null -> updatedItem
                                else -> existing.copy(status = "resolved", resolvedAction = actionId)
                            }
                        }
                        val remainingPending = nextItems.count { it.isPending }
                        snap.copy(
                            needsYou = nextItems,
                            pendingNeedsYouCount = remainingPending,
                        )
                    }
                    cur.copy(
                        respondingItemIds = cur.respondingItemIds - itemId,
                        snapshot = updatedSnapshot,
                        notice = BotNotice(reply.message, actionId),
                        error = null,
                    )
                }
                refresh(force = true)
            } else {
                mutableUi.update {
                    it.copy(
                        respondingItemIds = it.respondingItemIds - itemId,
                        error = reply.error ?: "invalid_response",
                    )
                }
                if (respondFailureNeedsRefresh(reply.error)) refresh(force = true, keepError = true)
            }
        }
        return true
    }

    private suspend fun <T> decodeCall(fallback: T, block: () -> T): T = try {
        withContext(ioDispatcher) { block() }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: UnsatisfiedLinkError) {
        fallback
    } catch (_: Exception) {
        fallback
    }
}

internal fun botsCredentials(record: PairingRecord?, state: MobileUiState): BotsCredentials? {
    // Keep the cache through a network loss, but drop it along with the grant on revocation.
    if (record == null || state.connection.status == "auth_revoked") return null
    val active = if (state.connection.status == "connected") PairingUriParser.validEndpointOrNull(state.endpoint) else null
    val candidates = (listOfNotNull(active) + record.allEndpoints()).distinct()
    if (candidates.isEmpty()) return null
    return BotsCredentials(record.deviceId, candidates.joinToString("\n"), record.bearerToken)
}

internal val MobileUiState.botRefreshKey get() = alertHead to botDecisionRevision

/**
 * Keeps the view model's `BotsController` synchronized with the active paired Mac link
 * and live 3-way `(online, allowWrite, allowApprovals)` permissions, and refreshes it on returning to the foreground.
 */
@Composable
fun rememberBotsController(
    studio: NocapViewModel,
    state: MobileUiState,
    session: SessionUi,
): BotsController {
    val controller = studio.bots
    val paired by studio.deviceState.collectAsStateWithLifecycle()
    val online = state.connection.status == "connected"
    val allowWrite = session.effectiveAllowWrite(state)
    val allowApprovals = session.effectiveAllowApprovals(state)
    val permissions = remember(online, allowWrite, allowApprovals) {
        BotPermissions(online = online, allowWrite = allowWrite, allowApprovals = allowApprovals)
    }
    val credentials = remember(paired, state.endpoint, state.connection.status) {
        botsCredentials(paired, state)
    }
    val lifecycleState by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    val started = lifecycleState.isAtLeast(Lifecycle.State.STARTED)
    SideEffect {
        controller.syncEnvironment(permissions, credentials)
    }
    LaunchedEffect(online, started, credentials, state.botRefreshKey) {
        if (online && started && credentials != null) {
            controller.refreshForDecisionRevision(state.botDecisionRevision)
        }
    }
    return controller
}
