package com.nocap.mobile.ui

import android.Manifest
import android.annotation.SuppressLint
import android.app.Application
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.security.NetworkSecurityPolicy
import android.webkit.MimeTypeMap
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import androidx.annotation.StringRes
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.viewModelScope
import com.nocap.mobile.BankedResetReminderRules
import com.nocap.mobile.BankedResetReminderScheduler
import com.nocap.mobile.BankedResetReminderTarget
import com.nocap.mobile.MainActivity
import com.nocap.mobile.NocapApplication
import com.nocap.mobile.NocapConnectionService
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.bots.BotsController
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.util.Locale
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject

internal fun switchNotice(reply: RemoteActionReply): String {
    if (!reply.ok) {
        val uncertain = reply.error in setOf("mac_unreachable", "invalid_response", "response_too_large") || RecoveryRules.isUnconfirmed(reply.error)
        return if (uncertain) tr("전환 결과를 확인하지 못했어요. Mac에서 사용 중인 계정을 확인해 주세요.",
            "Switch unconfirmed. Check which account is in use on your Mac.")
        else tr("계정을 바꾸지 못했어요.", "Couldn’t switch accounts.")
    }
    // Older Macs send the localized sentence instead of the status code.
    val message = if (reply.message == "restart_failed") "restart_needed" else reply.message
    fun note(code: String, ko: String, en: String) = if (message == code || message == ko || message == en) tr(ko, en) else null
    val advice = note("restart_pending", "Codex가 백그라운드에서 다시 시작하고 있어요.", "Codex is still restarting in the background.")
        ?: note("restart_needed", "새 계정을 쓰려면 Codex 앱과 열려 있는 터미널을 다시 시작하세요.", "Restart the Codex app and open terminals to use the new account.")
        ?: note("reopen_claude", "새 계정을 쓰려면 열려 있는 Claude Code 세션을 다시 시작하세요.", "Restart open Claude Code sessions to use this account.")
        ?: note("reopen_antigravity", "Antigravity 앱이나 CLI를 다시 열어 주세요.", "Reopen the Antigravity app or CLI.")
        ?: note("backup_failed", "이전 계정을 저장하지 못했어요. 다시 로그인해야 할 수 있어요.", "Couldn’t save the previous login. You may need to sign in again.")
        ?: ""
    return (tr("계정을 바꿨어요.", "Account switched.") + " " + advice).trimEnd()
}

data class MacSessionWatch(
    val provider: Provider,
    val sessionId: String,
    val threadId: String? = null,
    val epoch: String? = null,
)

data class SessionUi(
    val ready: Boolean = false,
    val paired: Boolean = false,
    val busy: Boolean = false,
    val allowWrite: Boolean = false,
    val allowApprovals: Boolean = false,
    val openPairing: Boolean = false,
    val invite: PairingInvite? = null,
    val error: String? = null,
    /** The Mac session shown in the read-only transcript view; null while that view is closed. */
    val previewSource: RemoteRecentSession? = null,
    /** Its transcript once loaded. Null with no [previewError] means it is still loading. */
    val previewTranscript: RemoteSessionTranscript? = null,
    val previewError: String? = null,
    /** True when a Codex session is currently open in Codex Desktop/CLI on Mac (writer lock held). */
    val previewActiveWriter: Boolean = false,
    val previewQueueNotice: String? = null,
    val previewQueueError: String? = null,
    /** Synced Mac native transcript when viewing an idle HarnessThread whose Mac session is newer or active. */
    val syncedMacKey: MacSessionWatch? = null,
    val syncedMacTranscript: RemoteSessionTranscript? = null,
    /** Live threads that finished a turn while the user was elsewhere. Opening one clears it. */
    val unreadDoneIds: Set<String> = emptySet(),
    /** The inbox is on screen. True at launch; opening a chat or a transcript clears it, Back restores it. */
    val homeVisible: Boolean = true,
) {
    internal val desiredWatch: MacSessionWatch?
        get() = when {
            homeVisible -> null
            previewSource != null -> previewSource.providerKind?.let { MacSessionWatch(it, previewSource.id) }
            else -> syncedMacKey
        }

    // Older snapshots omit live grants; an explicit false still revokes the pairing grant.
    internal fun effectiveAllowWrite(uiState: MobileUiState) = uiState.allowWrite ?: allowWrite
    internal fun effectiveAllowApprovals(uiState: MobileUiState) = uiState.allowApprovals ?: allowApprovals
}

@Serializable
private class PairReply(
    val ok: Boolean,
    val error: String? = null,
    @SerialName("allow_write") val allowWrite: Boolean = false,
    @SerialName("allow_approvals") val allowApprovals: Boolean = false,
    @SerialName("device_id") val deviceId: String? = null,
    @SerialName("bearer_token") val bearerToken: String? = null,
)

@Serializable
private class QueuePromptReq(val prompt: String, @SerialName("command_id") val commandId: String)

internal fun isCodexActiveWriterError(error: String?): Boolean {
    val lower = error?.lowercase(Locale.ROOT) ?: return false
    return "already has an active writer" in lower ||
        "already has active writer" in lower ||
        "thread-store conflict" in lower ||
        "codex_active_writer" in lower
}

internal enum class NetworkRecovery { Ignore, Restart, Wake }

internal fun networkRecovery(
    status: String, manualDisconnect: Boolean, hasUntestedAlternates: Boolean = false,
): NetworkRecovery {
    if (manualDisconnect) return NetworkRecovery.Ignore
    return when (status) {
        "auth_revoked", "update_required" -> NetworkRecovery.Ignore
        "repair_required" -> if (hasUntestedAlternates) NetworkRecovery.Restart else NetworkRecovery.Ignore
        "error", "disconnected" -> NetworkRecovery.Restart
        else -> NetworkRecovery.Wake
    }
}

internal data class TrackedCommand(
    val id: String, val message: WsClientMsg, val ack: CommandAckState? = null, val uncertain: Boolean = false,
    val sentAtMs: Long = 0L,
    /** For a turn: the user messages the chat already had when it was first sent. */
    val knownItemIds: Set<String> = emptySet(),
    /** An unconfirmed turn that the chat's next snapshot will show to be delivered or lost. */
    val awaitingSnapshot: Boolean = false,
)

@Serializable
data class PendingAttachment(
    val localId: String,
    val name: String,
    val mime: String,
    val size: Long,
    val kind: String,
    val localPath: String,
    val remoteId: String? = null,
    val uploading: Boolean = true,
    val error: String? = null,
    /** The file the user picked. Android may stop letting the app read it once the app has been closed. */
    val sourceUri: String? = null,
    /** False after a failure that a second try cannot change. */
    val retryable: Boolean = true,
    val uploadedAtMs: Long = 0L,
) {
    val isReady: Boolean get() = !uploading && error == null && remoteId != null
    val canRetry: Boolean get() = error != null && retryable
    fun expired(nowMs: Long): Boolean = isReady && nowMs - uploadedAtMs > AttachmentRules.UPLOAD_LIFETIME_MS
    fun toRef(): AttachmentRef? = remoteId?.let { AttachmentRef(path = it, mime = mime) }
}

@Serializable
private class AttachmentUploadReply(
    val ok: Boolean = false,
    val id: String? = null,
    val name: String? = null,
    val mime: String? = null,
    val size: Long = 0L,
    val kind: String? = null,
    val error: String? = null,
)

@Serializable
private class AttachmentDownloadReply(
    val ok: Boolean = false,
    val path: String? = null,
    val size: Long = 0L,
    val error: String? = null,
)

/** The native client subscribes to one transcript at a time. Keep the parent mounted behind the sheet. */
internal data class SideChatSession(
    val parent: HarnessThreadSummary,
    val parentSnapshot: ThreadSnapshot?,
    val initialQuestion: String,
    val createId: String? = null,
    val threadId: String? = null,
    val returning: Boolean = false,
) {
    fun created(ack: CommandAckState, latest: ThreadSnapshot?): SideChatSession? {
        if (returning || threadId != null || !ack.ok || createId != ack.commandId || ack.threadId == null) return null
        val snapshot = latest?.takeIf { it.thread.threadId == parent.threadId } ?: parentSnapshot
        return copy(threadId = ack.threadId, parentSnapshot = snapshot)
    }
}

internal fun HarnessThreadSummary.branchMessage(id: String, allowApprovals: Boolean, question: String? = null) =
    WsClientMsg.CreateThread(id, provider, cwd,
        settings = SettingsRules.forApprovalScope(settings.withoutApiCredits(), allowApprovals),
        initialPrompt = question, continueFrom = ContinueFrom(provider, threadId))

/** The live thread already running [recent], if any: reopening it would be refused as `thread_already_open`. */
internal fun List<HarnessThreadSummary>.liveThreadFor(recent: RemoteRecentSession): HarnessThreadSummary? {
    val provider = recent.providerKind ?: return null
    return liveThreadFor(provider, recent.resumeId) ?: liveThreadFor(provider, recent.id)
}

internal fun List<HarnessThreadSummary>.liveThreadFor(provider: Provider, sessionId: String): HarnessThreadSummary? =
    if (sessionId.isBlank()) null
    else firstOrNull { it.provider == provider && (it.nativeResumeId == sessionId || it.threadId == sessionId) }

internal val RemoteRecentSession.rowKey get() = "${providerKind?.wireName ?: provider.lowercase()}:$id"

data class SessionSearchUiState(
    val query: String = "",
    val loading: Boolean = false,
    val allHits: List<RemoteSessionSearchHit> = emptyList(),
    val truncated: Boolean = false,
    val error: String? = null,
    val scopedProvider: Provider? = null,
    val scopedHits: List<RemoteSessionSearchHit> = emptyList(),
    val scopedLoading: Boolean = false,
    val scopedError: String? = null,
) {
    // A legacy provider-only result must never become an unfiltered result.
    constructor(
        query: String = "", provider: Provider? = null, loading: Boolean = false,
        hits: List<RemoteSessionSearchHit>, truncated: Boolean = false, error: String? = null,
    ) : this(
        query = query, truncated = truncated,
        allHits = if (provider == null) hits else emptyList(),
        loading = provider == null && loading, error = error.takeIf { provider == null },
        scopedProvider = provider, scopedHits = if (provider != null) hits else emptyList(),
        scopedLoading = provider != null && loading, scopedError = error.takeIf { provider != null },
    )

    val provider get() = scopedProvider
    val hits get() = hitsForQuery(query, scopedProvider)

    private fun matches(rawQuery: String) =
        SearchQueryRules.isDeepSearchable(rawQuery) && SearchQueryRules.normalized(rawQuery) == query

    /** Counts may include additional sessions beyond the first page of the unfiltered result. */
    fun allHitsForQuery(rawQuery: String): List<RemoteSessionSearchHit> {
        if (!matches(rawQuery)) return emptyList()
        if (scopedHits.isEmpty()) return allHits
        fun key(hit: RemoteSessionSearchHit) = hit.threadId?.let { "thread:${hit.provider.wireName}:$it" }
            ?: hit.sessionKey ?: hit.session?.rowKey
        val seen = allHits.mapNotNullTo(HashSet(), ::key)
        return allHits + scopedHits.filter { key(it)?.let(seen::add) == true }
    }

    fun hitsForQuery(rawQuery: String, providerFilter: Provider? = null): List<RemoteSessionSearchHit> {
        if (!matches(rawQuery)) return emptyList()
        if (providerFilter == null) return allHits
        if (providerFilter == scopedProvider && !scopedLoading && scopedError == null) return scopedHits
        return allHits.filter { it.provider == providerFilter }
    }

    fun isLoadingFor(rawQuery: String, providerFilter: Provider? = null): Boolean =
        matches(rawQuery) && (loading || (providerFilter != null && providerFilter == scopedProvider && scopedLoading))

    fun errorFor(rawQuery: String, providerFilter: Provider? = null): String? {
        if (!matches(rawQuery)) return null
        return scopedError?.takeIf { providerFilter != null && providerFilter == scopedProvider } ?: error
    }
}

internal data class ThreadLink(val threadId: String, val approvalId: String? = null) {
    /** A cached snapshot can predate both the thread index and the notification. */
    fun readySnapshot(state: MobileUiState): ThreadSnapshot? {
        if (state.selectedThreadId != threadId) return null
        val head = state.threads.find { it.threadId == threadId } ?: return null
        val snapshot = state.activeSnapshot ?: return null
        if (snapshot.thread.threadId != threadId || snapshot.epoch != head.epoch || snapshot.seq < head.lastSeq) return null
        if (approvalId != null && snapshot.pendingApprovals.none { it.approvalId == approvalId }) return null
        if (head.pendingApprovalCount > 0uL && snapshot.pendingApprovals.isEmpty()) return null
        return snapshot
    }

    companion object {
        fun parse(threadExtra: String?, approvalExtra: String?, viewUri: String?): ThreadLink? {
            val id = threadExtra?.takeIf(String::isNotBlank) ?: viewUri?.let { raw ->
                val uri = runCatching { java.net.URI(raw) }.getOrNull() ?: return null
                if (uri.scheme != "nocap" || uri.rawAuthority != "thread" ||
                    !uri.rawPath.matches(Regex("/[^/]+"))) return null
                uri.path.removePrefix("/").takeIf(String::isNotBlank)
            } ?: return null
            return ThreadLink(id, approvalExtra?.takeIf(String::isNotBlank))
        }
    }
}

/** Whether a cold start still reopens the chat that was on screen when the app was left. */
internal object LastScreenRules {
    const val MAX_AGE_MS = 4L * 60 * 60 * 1000

    /** [leftAtMs] is null if the state was saved before the time was recorded. A clock set back since then is no time passed. */
    fun isStale(leftAtMs: Long?, nowMs: Long): Boolean = leftAtMs != null && nowMs - leftAtMs > MAX_AGE_MS
}

/** Only the command whose originating screen is still current may navigate on acknowledgement. */
internal class CreateNavigation {
    var commandId: String? = null

    fun consume(ack: CommandAckState): Boolean {
        if (commandId != ack.commandId) return false
        commandId = null
        return true
    }
}

internal object UnreadRules {
    fun preferencesName(endpoint: String, deviceId: String) =
        "completed_" + UUID.nameUUIDFromBytes("$endpoint\u0000$deviceId".toByteArray())


    private fun key(thread: HarnessThreadSummary) = "${thread.epoch.length}:${thread.epoch}${thread.threadId}"

    fun advance(
        current: Set<String>, previous: List<HarnessThreadSummary>, next: List<HarnessThreadSummary>, openThreadId: String?,
        lastSeenCompletedSeq: (String) -> ULong? = { null }, rememberSeen: (String, ULong) -> Unit = { _, _ -> },
    ): Set<String> {
        val before = previous.associateBy { it.threadId }
        val unread = next.mapNotNullTo(LinkedHashSet()) { thread ->
            val id = thread.threadId
            val key = key(thread)
            val completed = thread.lastCompletedSeq
            val seen = lastSeenCompletedSeq(key)
            val prior = before[id]?.takeIf { it.epoch == thread.epoch }
            // Establish a baseline on first pairing, including zero before a thread's first turn.
            val baseline = seen ?: prior?.let { it.lastCompletedSeq ?: 0uL } ?: completed ?: 0uL
            val readThrough = if (id == openThreadId) maxOf(baseline, completed ?: 0uL) else baseline
            if (seen != readThrough) rememberSeen(key, readThrough)
            val finished = if (completed != null) completed > readThrough else
                (id in current && prior != null) || (prior?.status == "running" && thread.status == "idle")
            id.takeIf { finished && id != openThreadId }
        }
        return if (unread == current) current else unread
    }
}

class NocapViewModel(application: Application, private val saved: SavedStateHandle) : AndroidViewModel(application) {
    private val nocapApp get() = getApplication<Application>() as NocapApplication
    private val runtime get() = nocapApp.coreRuntime
    private val alertPrefs by lazy { application.getSharedPreferences("nocap_mobile_alerts", Context.MODE_PRIVATE) }
    private val voicePreferences = application.getSharedPreferences("nocap_voice", Context.MODE_PRIVATE)
    // The voice controller's existing auto_speak preference is exclusively for playback.
    internal var voiceAutoSend by mutableStateOf(voicePreferences.getBoolean("auto_send", false))
        private set

    internal fun changeVoiceAutoSend(enabled: Boolean) {
        voiceAutoSend = enabled
        voicePreferences.edit().putBoolean("auto_send", enabled).apply()
    }

    internal var lastSyncedAt by mutableStateOf<Long?>(null)
        private set

    // Keep operation labels only. The native state exposes a transcript for the selected thread alone.
    private val tapes = mutableStateMapOf<String, List<TapeStep>>()
    private val sessionTapes = mutableStateMapOf<String, List<TapeStep>>()
    // Retains historical search sessions opened/resumed outside the initial 90 bootstrap rows so live Mac sync stays wired.
    private val rememberedSearchSessions = mutableStateMapOf<String, RemoteRecentSession>()
    internal fun tapeFor(thread: HarnessThreadSummary) = tapes[thread.threadId].orEmpty()
    internal fun tapeFor(session: RemoteRecentSession) = sessionTapes[session.rowKey].orEmpty()

    private fun rememberSearchSession(recent: RemoteRecentSession) {
        if (rememberedSearchSessions.size >= 32 && recent.rowKey !in rememberedSearchSessions) {
            rememberedSearchSessions.keys.firstOrNull()?.let { rememberedSearchSessions.remove(it) }
        }
        rememberedSearchSessions[recent.rowKey] = recent
    }

    internal fun rememberedSessionFor(thread: HarnessThreadSummary): RemoteRecentSession? =
        rememberedSearchSessions.values.firstOrNull { listOf(thread).liveThreadFor(it) != null }

    internal fun rememberedSessionById(provider: Provider, sessionId: String): RemoteRecentSession? =
        rememberedSearchSessions.values.firstOrNull { it.providerKind == provider && it.id == sessionId }

    private fun recordSessionTape(transcript: RemoteSessionTranscript) {
        val key = "${transcript.provider.wireName}:${transcript.id}"
        val steps = TapeRules.steps(transcript.items)
        if (sessionTapes[key] != steps) sessionTapes[key] = steps
        lastSyncedAt = System.currentTimeMillis()
    }

    private val createNavigation = CreateNavigation()
    private var readPositions: SharedPreferences? = null
    private var foreground = false

    init {
        // Before anything below restores from the saved state. This only decides what is on screen; drafts are kept.
        if (LastScreenRules.isStale(saved.get<Bundle>(KEY_LEFT)?.getLong(KEY_LEFT_AT), System.currentTimeMillis())) {
            for (key in listOf(KEY_HOME, KEY_SELECTED, KEY_LINK, KEY_LINK_APPROVAL, KEY_REVIEW, KEY_REVIEW_APPROVAL)) {
                saved.remove<Any>(key)
            }
        }
        // Called when the system saves the app's state, which is as the user leaves it.
        saved.setSavedStateProvider(KEY_LEFT) { Bundle().apply { putLong(KEY_LEFT_AT, System.currentTimeMillis()) } }
    }

    internal var review by mutableStateOf(saved.get<String>(KEY_REVIEW)?.let { ThreadLink(it, saved[KEY_REVIEW_APPROVAL]) })
        private set
    internal var linkVersion by mutableStateOf(0)
        private set
    internal var requestedHomeTab by mutableStateOf(saved.get<Int>(KEY_HOME_TAB) ?: 0)
        private set
    internal var requestedHomeTabVersion by mutableStateOf(saved.get<Int>(KEY_HOME_TAB_VERSION) ?: 0)
        private set
    var onRequestNotificationPermission: (() -> Unit)? = null

    private val vault = KeystoreVault(application)
    // The pairing in use, kept so a reconnect or a transcript fetch does not depend on the Keystore answering again.
    private val device: PairingRecord? get() = runtime.device
    val state = runtime.state
    internal val deviceState = runtime.deviceState
    internal val configuredEndpoints: List<String> get() = device?.allEndpoints().orEmpty()

    /** The address the live connection runs over, or null while there is none. */
    private fun liveEndpoint(ui: MobileUiState = state.value): String? =
        if (ui.connection.status == "connected") PairingUriParser.validEndpointOrNull(ui.endpoint) else null

    // Capture the active URL and its matching credentials together before dispatching to IO.
    private fun restPairing(): PairingRecord? {
        val paired = device ?: return null
        return paired.at(liveEndpoint() ?: paired.endpoint)
    }

    /**
     * [restPairing] for the requests Android sends itself. Its network security config permits TLS only, so unlike the
     * native core these cannot use a live connection over plain HTTP to a Tailscale address.
     */
    private fun platformPairing(): PairingRecord? {
        val paired = device ?: return null
        val ui = state.value
        val live = liveEndpoint(ui)
        // With nothing reachable the request itself fails, and says that it needs HTTPS.
        return paired.at(PairedHttp.endpoint(live, ui.advertisedEndpoints, paired.allEndpoints(), ::platformMayReach)
            ?: live ?: paired.endpoint)
    }

    private fun PairingRecord.at(chosen: String) = if (chosen == endpoint) this else copy(endpoint = chosen)

    // The inbox comes first. Only a chat left open before process death is reopened in its place.
    private val sessionState = MutableStateFlow(SessionUi(homeVisible = saved.get<Boolean>(KEY_HOME) != false))
    val session = sessionState.asStateFlow()

    private val quotasState = MutableStateFlow(
        nocapApp.alertNotifier.settings.let { initialSettings ->
            QuotasUiState(
                privacy = alertPrefs.getBoolean("quotasPrivacy", false),
                fallbackCookOrder = runtime.state.value.cookOrder,
                notifySessionDone = initialSettings.notifySessionDone,
                notifyQuotaReset = initialSettings.notifyQuotaReset,
                backgroundKeepAlive = initialSettings.backgroundKeepAlive,
                notifyBankedResetReminder = initialSettings.notifyBankedResetReminder,
                bankedResetReminderMinutes = initialSettings.bankedResetReminderMinutes,
                nextBankedResetReminderAtMs = BankedResetReminderScheduler.nextScheduledReminderAtMs(application),
                notificationPermissionGranted = hasNotificationPermission(application),
            )
        }
    )
    val quotasUi = quotasState.asStateFlow()
    private var quotasFetchJob: Job? = null
    private var quotasAutoRefreshJob: Job? = null

    private val sessionSearch = SessionSearch()
    val sessionSearchUi = sessionSearch.ui
    private val switcherSearch = SessionSearch()
    val switcherSearchUi = switcherSearch.ui

    private var lastQuotasFetchedAtMs: Long = 0L
    private var confirmedQuotasRange = quotasState.value.range
    private var quotaGeneration: Long = 0L
    private var notificationsRevision = 0L

    private val handle: Long get() = runtime.handle
    // Native state exposes only its last ack. Keep one mutation in flight and
    // retain its result for the originating form across navigation and rotation.
    private val commands = mutableStateMapOf<String, TrackedCommand>()
    private val drafts = nocapApp.drafts
    private val uploadJobs = HashMap<String, Job>()
    /** Set by a new pairing, which may be with another Mac: drafts for chats it does not list are dropped. */
    private var draftsFromOldPairing = false
    private var activeOwner by mutableStateOf<String?>(null)
    private var ackTimeout: Job? = null
    private var snapshotTimeout: Job? = null
    /** Held here so a notification tap can aim it before the Bots tab is on screen. */
    internal val bots = BotsController(viewModelScope, onPendingNeedsYou = nocapApp.alertNotifier::retractResolvedNeedsYou)
    internal var relay by mutableStateOf<RelayHandoffState?>(null)
        private set
    private var relayJob: Job? = null
    private val recoveryStates = mutableStateMapOf<String, ThreadRecoveryState>()
    private val recoveryJobs = HashMap<String, Job>()
    private val recoveryMutating get() = recoveryStates.values.any { it.resuming || it.dismissing }
    internal val commandPending get() = activeOwner != null || relay?.executing == true || recoveryMutating
    internal var sideChat by mutableStateOf<SideChatSession?>(null)
        private set
    internal var submittedApproval by mutableStateOf<ApprovalRequest?>(null)
        private set
    // The banner text the user closed. The Mac can keep reporting the same
    // failure in its state, so the dismissal is remembered until something new happens.
    internal var dismissedProblem by mutableStateOf<String?>(null)
        private set
    private val manualDisconnect get() = runtime.manualDisconnect
    private var vaultLoadFailed = false
    private var appliedWatch: MacSessionWatch? = null
    private var transcriptJob: Job? = null
    /** The inbox is on screen, so a reconnect must not pull the user into a chat. */
    private val home get() = sessionState.value.homeVisible
    /** Row key of the Mac session the last resume was sent for; its row shows the progress or the refusal. */
    internal var resumeTarget by mutableStateOf<String?>(null)
        private set
    private var pendingResumeSession: RemoteRecentSession? = null
    /** A new, resumed or continued chat is waiting for the Mac to open it. */
    internal val opening get() = activeOwner == CREATE
    internal val createAck get() = commands[CREATE]?.ack
    /** The live thread a close request is in flight for. */
    internal val closingThread get() = (commands[CLOSE]?.takeIf { activeOwner == CLOSE }?.message as? WsClientMsg.CloseThread)?.threadId
    private fun text(@StringRes id: Int) = getApplication<Application>().getString(id)
    internal fun commandFor(owner: String) = commands[owner]
    internal fun consumeCommand(owner: String, id: String) {
        if (commands[owner]?.id == id && activeOwner != owner) commands.remove(owner)
    }

    private val stopBgCallback: () -> Unit = {
        quotasState.update { it.copy(backgroundKeepAlive = false) }
    }
    private val commandPendingProbe: () -> Boolean = { commandPending }

    init {
        runtime.screens.opened(this)
        runtime.ensureHandle()
        nocapApp.onStopBackgroundRequested = stopBgCallback
        runtime.commandPending = commandPendingProbe
        viewModelScope.launch {
            runtime.unreadable.collect { id ->
                if (id == handle) report(text(R.string.vm_state_unreadable))
            }
        }
        viewModelScope.launch {
            var previous = MobileUiState()
            runtime.state.collect { next ->
                val prior = previous
                previous = next
                quotasState.update {
                    if (it.fallbackCookOrder == next.cookOrder) it else it.copy(fallbackCookOrder = next.cookOrder)
                }
                syncActiveForegroundThread(next)
                // Survives process death, so the app reopens on the chat the user left.
                val side = sideChat
                if (side != null && side.returning && next.selectedThreadId == side.parent.threadId &&
                    next.activeSnapshot?.thread?.threadId == side.parent.threadId) sideChat = null
                (sideChat?.parent?.threadId ?: next.selectedThreadId)?.let { if (saved.get<String>(KEY_SELECTED) != it) saved[KEY_SELECTED] = it }
                val ack = next.lastCommandAck
                val connected = next.connection.status == "connected"
                if (next.lastError != prior.lastError || ack != prior.lastCommandAck) dismissedProblem = null
                if (connected) {
                    if (prior.connection.status != "connected" || prior.epoch != next.epoch ||
                        prior.threads != next.threads || prior.activeSnapshot != next.activeSnapshot ||
                        prior.recentSessions != next.recentSessions || prior.watchedSession != next.watchedSession ||
                        prior.lastCommandAck != next.lastCommandAck) lastSyncedAt = System.currentTimeMillis()
                    if (prior.epoch != next.epoch) {
                        tapes.clear()
                        sessionTapes.clear()
                        clearRecoveryState()
                    }
                    if (prior.recentSessions != next.recentSessions) {
                        sessionTapes.keys.retainAll(next.recentSessions.mapTo(mutableSetOf()) { it.rowKey })
                    }
                    next.watchedSession?.takeIf { it != prior.watchedSession }?.let(::recordSessionTape)
                    if (prior.threads != next.threads) {
                        val liveIds = next.threads.mapTo(mutableSetOf()) { it.threadId }
                        tapes.keys.retainAll(liveIds)
                        val activeInterruptedIds = next.threads.asSequence()
                            .filter { it.isInterrupted }
                            .mapTo(mutableSetOf()) { it.threadId }
                        val staleRecoveryIds = recoveryStates.keys.filter { it !in activeInterruptedIds }
                        for (staleId in staleRecoveryIds) {
                            recoveryJobs.remove(staleId)?.cancel()
                            recoveryStates.remove(staleId)
                        }
                    }
                    next.activeSnapshot?.takeIf { it != prior.activeSnapshot }?.let {
                        val steps = TapeRules.steps(it.items, it.thread.activeTurnId)
                        if (tapes[it.thread.threadId] != steps) tapes[it.thread.threadId] = steps
                        if (!it.thread.isInterrupted) {
                            recoveryJobs.remove(it.thread.threadId)?.cancel()
                            recoveryStates.remove(it.thread.threadId)
                        }
                    }
                    trackUnread(prior, next)
                }
                if (next.connection.status == "auth_revoked") {
                    clearAllBankedResetReminders()
                    resetQuotasState()
                    bots.syncEnvironment(BotPermissions(online = false, allowWrite = false, allowApprovals = false), null)
                    cancelNavigation()
                    markHome(true)
                }
                if (ack != null && ack != prior.lastCommandAck) {
                    val message = acknowledge(ack)
                    if (message is WsClientMsg.CreateThread && connected && prior.epoch == next.epoch) {
                        // Also if the user has gone elsewhere: the preview's row is hidden once its chat is live.
                        val resumed = pendingResumeSession?.takeIf { it.providerKind == message.provider && it.resumeId == message.resumeId }
                        val live = if (ack.ok) ack.threadId else message.resumeId?.takeIf { ack.error == "thread_already_open" }
                            ?.let { next.threads.liveThreadFor(message.provider, it)?.threadId }
                        if (resumed != null && live != null) movePreviewDraft(resumed, live)
                    }
                    if (message is WsClientMsg.CreateThread && createNavigation.consume(ack) && connected && prior.epoch == next.epoch) {
                        if (ack.ok && ack.threadId != null) {
                            pendingResumeSession = null
                            selectThread(ack.threadId)
                            return@collect
                        }
                        // The chat went live between the tap and the Mac's answer: open it instead of refusing.
                        val open = message.resumeId?.takeIf { ack.error == "thread_already_open" }
                            ?.let { next.threads.liveThreadFor(message.provider, it) }
                        if (open != null) {
                            pendingResumeSession = null
                            resumeTarget = null
                            dismissError(ack.error)
                            selectThread(open.threadId)
                            return@collect
                        }
                        // Codex Desktop or another CLI owns the thread's writer lock: fall back to live transcript + queue mode.
                        if (message.provider == Provider.Codex && message.resumeId != null && isCodexActiveWriterError(ack.error)) {
                            val matched = pendingResumeSession?.takeIf {
                                it.providerKind == Provider.Codex && (it.resumeId == message.resumeId || it.id == message.resumeId)
                            } ?: next.recentSessions.firstOrNull {
                                it.providerKind == Provider.Codex && (it.resumeId == message.resumeId || it.id == message.resumeId)
                            } ?: rememberedSessionById(Provider.Codex, message.resumeId)
                                ?: sessionState.value.previewSource?.takeIf {
                                    it.providerKind == Provider.Codex && (it.resumeId == message.resumeId || it.id == message.resumeId)
                                } ?: RemoteRecentSession(
                                    id = message.resumeId, provider = Provider.Codex.wireName,
                                    title = "Codex", cwd = message.cwd, resumeId = message.resumeId, cliResumable = true,
                                )
                            val alreadyPreviewing = sessionState.value.previewSource?.rowKey == matched.rowKey
                            pendingResumeSession = null
                            resumeTarget = null
                            dismissError(ack.error)
                            if (alreadyPreviewing) {
                                sessionState.update {
                                    it.copy(
                                        previewActiveWriter = true,
                                        previewQueueNotice = text(R.string.codex_active_writer_still_open),
                                        previewQueueError = null,
                                    )
                                }
                            } else {
                                openSessionPreview(matched, activeWriterOnMac = true)
                            }
                            return@collect
                        }
                        pendingResumeSession = null
                    }
                    if (message is WsClientMsg.CreateThread && connected && prior.epoch == next.epoch) {
                        val created = sideChat?.created(ack, next.activeSnapshot)
                        if (created != null && ack.threadId != null) {
                            sideChat = created
                            displayThread(ack.threadId)
                            return@collect
                        }
                    }
                }
                if (!connected || prior.epoch != next.epoch) markUnconfirmed()
                settleSentTurns(next)
                // Land on a chat once per connection: the one the user left, else the first. After that the
                // selection is the user's, so the start screen stays reachable while chats exist.
                val hello = connected && (prior.connection.status != "connected" || prior.epoch != next.epoch)
                if (hello && draftsFromOldPairing) {
                    draftsFromOldPairing = false
                    val chats = (next.threads.map { it.threadId } + next.recentSessions.map(::queueKey)).toSet()
                    drafts.retain { it in chats || it.startsWith("preview:") }
                }
                val latestQuotaAlert = next.recentAlerts.lastOrNull { it.category == MobileAlertCategory.QuotaReset }?.id
                val priorQuotaAlert = prior.recentAlerts.lastOrNull { it.category == MobileAlertCategory.QuotaReset }?.id
                val quotaAlertArrived = latestQuotaAlert != null && latestQuotaAlert != priorQuotaAlert
                val switched = next.activeSnapshot?.accountSwitched == true && prior.activeSnapshot?.accountSwitched != true
                if (connected && (hello || next.cookOrder != prior.cookOrder || quotaAlertArrived || switched)) {
                    scheduleQuotasAutoRefresh(followUpAfterResetSync = quotaAlertArrived)
                }
                if (followThreadLink(next)) return@collect
                val sideId = sideChat?.takeUnless { it.returning }?.threadId
                if (connected && sideId != null) {
                    val exists = next.threads.any { it.threadId == sideId }
                    if (!exists && (hello || prior.threads.any { it.threadId == sideId })) {
                        dismissSideChat()
                        return@collect
                    }
                    if (hello && exists && next.selectedThreadId != sideId) {
                        displayThread(sideId)
                        return@collect
                    }
                }
                if (hello && !home && session.value.previewSource == null &&
                    next.threads.none { it.threadId == next.selectedThreadId }) {
                    val wanted = sideChat?.takeUnless { it.returning }?.threadId ?: saved.get<String>(KEY_SELECTED)
                    val left = next.threads.find { it.threadId == wanted }
                    // The chat the user left is gone: the inbox is where they choose the next one.
                    if (left != null && handle != 0L) NativeCore.nativeSelectThread(handle, left.threadId) else markHome(true)
                }
            }
        }
        restorePairing()
    }

    private fun restorePairing() {
        val active = runtime.device
        if (active != null && runtime.handle != 0L && drafts.loaded) {
            attachPairing(active)
            resumeSentTurns()
            sessionState.update { it.copy(ready = true, busy = false) }
            return
        }
        sessionState.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                // Before any chat can be typed in, so that what is typed never competes with what was saved.
                loadDrafts()
                runtime.device?.takeIf { runtime.handle != 0L }?.let {
                    attachPairing(it)
                    return@launch
                }
                val device = try {
                    vault.loadWithRetry()
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Exception) {
                    vaultLoadFailed = true
                    report(text(R.string.vm_vault_failed))
                    return@launch
                }
                if (vaultLoadFailed && session.value.error == text(R.string.vm_vault_failed)) clearError()
                vaultLoadFailed = false
                // The service may have finished restoring while the UI was waiting for the vault.
                val restored = runtime.device
                when {
                    runtime.ensureHandle() == 0L -> report(text(R.string.vm_core_failed))
                    restored != null -> attachPairing(restored)
                    device != null -> connect(device)
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report(text(R.string.vm_core_failed))
            } finally {
                sessionState.update { it.copy(ready = true, busy = false) }
            }
        }
    }

    /** Opens the pairing screen over the current pairing, which stays in place until a new QR is accepted. */
    fun openPairing() = sessionState.update { it.copy(openPairing = true) }

    internal fun openThreadLink(link: ThreadLink) {
        cancelNavigation()
        linkVersion++
        saved[KEY_LINK] = link.threadId
        saved[KEY_LINK_APPROVAL] = link.approvalId
        if (session.value.paired) closeInvite()
        followThreadLink(state.value)
    }

    fun openHomeTab(tab: Int) {
        linkVersion++ // Closes dialogs left open over the inbox, as openThreadLink does.
        requestedHomeTab = tab
        requestedHomeTabVersion++
        saved[KEY_HOME_TAB] = tab
        saved[KEY_HOME_TAB_VERSION] = requestedHomeTabVersion
        if (session.value.paired) closeInvite()
        showHome()
        if (tab == 2) loadQuotas(force = true)
    }

    internal fun consumeRequestedHomeTab(version: Int) {
        if (requestedHomeTabVersion == version) {
            requestedHomeTabVersion = 0
            saved.remove<Int>(KEY_HOME_TAB)
            saved.remove<Int>(KEY_HOME_TAB_VERSION)
        }
    }

    private fun followThreadLink(next: MobileUiState): Boolean {
        val id = saved.get<String>(KEY_LINK) ?: return false
        if (next.connection.status != "connected") return false
        if (next.threads.none { it.threadId == id }) return false
        if (home || session.value.previewSource != null || next.selectedThreadId != id) displayThread(id)
        val link = ThreadLink(id, saved[KEY_LINK_APPROVAL])
        val snapshot = link.readySnapshot(next) ?: run {
            val head = next.threads.find { it.threadId == id }
            val resolvedAlready = head != null && next.selectedThreadId == id &&
                next.activeSnapshot?.let {
                    it.thread.threadId == id && it.epoch == head.epoch && it.seq >= head.lastSeq &&
                        head.pendingApprovalCount == 0uL
                } == true
            if (resolvedAlready) clearThreadLink()
            return true
        }
        if (snapshot.pendingApprovals.isNotEmpty()) updateReview(link)
        clearThreadLink()
        return true
    }

    private fun clearThreadLink() {
        saved.remove<String>(KEY_LINK)
        saved.remove<String>(KEY_LINK_APPROVAL)
    }

    private fun updateReview(link: ThreadLink?) {
        review = link
        saved[KEY_REVIEW] = link?.threadId
        saved[KEY_REVIEW_APPROVAL] = link?.approvalId
    }

    internal fun reviewThread(id: String) {
        selectThread(id)
        updateReview(ThreadLink(id))
    }

    internal fun leaveCreate() { createNavigation.commandId = null }

    private fun cancelNavigation() {
        dismissRelayHandoff()
        sideChat = null
        leaveCreate()
        clearThreadLink()
        closeApproval()
    }

    fun openInvite(link: String) {
        val invite = try {
            PairingUriParser.parse(link)
        } catch (failure: IllegalArgumentException) {
            sessionState.update { it.copy(openPairing = true, invite = null, error = text(pairingProblemRes(failure))) }
            return
        }
        sessionState.update { it.copy(openPairing = true, invite = invite, error = null) }
    }

    fun closeInvite() = sessionState.update { it.copy(invite = null, openPairing = false, error = null) }
    fun clearError() = sessionState.update { it.copy(error = null) }
    private fun report(message: String) {
        dismissedProblem = null
        sessionState.update { it.copy(error = message) }
    }

    /**
     * Closes the error banner. [shown] is the text on screen; it stays hidden
     * until the Mac reports something different, even when the core cannot
     * clear its own copy.
     */
    fun dismissError(shown: String? = null) {
        dismissedProblem = shown
        if (!opening) resumeTarget = null
        clearError()
        signal { NativeCore.nativeDismissError(it) }
    }

    /**
     * Tells the core the network changed or the app returned to the foreground,
     * so it reconnects now instead of waiting out a backoff sleep. Bursts (a
     * lost/available pair during a Wi-Fi to cellular handoff) collapse into one.
     */
    fun syncNetworkAvailability(available: Boolean, networkId: Long? = null) {
        runtime.syncNetworkAvailability(available, networkId)
    }

    fun onNetworkChanged(available: Boolean = true, networkId: Long? = null) {
        val current = session.value
        if (!current.paired) {
            runtime.syncNetworkAvailability(available, networkId)
            if (available && current.ready && !current.busy && vaultLoadFailed) restorePairing()
            return
        }
        runtime.onNetworkChanged(available, networkId)
    }

    private fun signal(call: (Long) -> Unit) = runtime.signal(call)

    private fun connect(device: PairingRecord) {
        runtime.connect(device)
        attachPairing(device)
    }

    private fun attachPairing(device: PairingRecord) {
        vaultLoadFailed = false
        readPositions = getApplication<Application>().getSharedPreferences(
            UnreadRules.preferencesName(device.pairedEndpoint, device.deviceId), Context.MODE_PRIVATE,
        )
        sessionState.update { it.copy(paired = true, allowWrite = device.allowWrite, allowApprovals = device.allowApprovals) }
        BankedResetReminderScheduler.rescheduleFromPrefs(nocapApp, nocapApp.alertNotifier.settings)
        val nextReminderAt = BankedResetReminderScheduler.nextScheduledReminderAtMs(nocapApp)
        quotasState.update { it.copy(nextBankedResetReminderAtMs = nextReminderAt) }
        syncBackgroundService()
    }

    /** Also removes the test reminder, whose tag the scheduler does not cancel. */
    private fun clearAllBankedResetReminders() {
        BankedResetReminderScheduler.clearAll(nocapApp)
        runCatching { NotificationManagerCompat.from(nocapApp).cancel(TEST_REMINDER_TAG, TEST_REMINDER_ID) }
    }

    private fun retireHandle() {
        tapes.clear()
        sessionTapes.clear()
        rememberedSearchSessions.clear()
        clearRecoveryState()
        lastSyncedAt = null
        // Reminders belong to the pairing being retired. Logging out also comes through here.
        clearAllBankedResetReminders()
        resetQuotasState()
        resetSessionSearchState()
        clearSessionWatches()
        runtime.retireHandle()
        ackTimeout?.cancel()
        snapshotTimeout?.cancel()
        activeOwner = null
        commands.clear()
        bots.syncEnvironment(BotPermissions(online = false, allowWrite = false, allowApprovals = false), null)
        submittedApproval = null
        readPositions = null
        cancelNavigation()
        resumeTarget = null
        sessionState.update { if (it.unreadDoneIds.isEmpty()) it else it.copy(unreadDoneIds = emptySet()) }
    }

    private fun resetQuotasState() {
        quotaGeneration++
        quotasFetchJob?.cancel()
        quotasAutoRefreshJob?.cancel()
        lastQuotasFetchedAtMs = 0L
        val nextReminderAt = BankedResetReminderScheduler.nextScheduledReminderAtMs(nocapApp)
        quotasState.update {
            it.copy(
                nextBankedResetReminderAtMs = nextReminderAt,
                loading = false,
                refreshingAll = false,
                refreshingAccountIds = emptySet(),
                starting5hKey = null,
                activatingAccountId = null,
                switchNotice = null,
                togglingNotifications = false,
                range = confirmedQuotasRange,
                quotas = null,
                fallbackCookOrder = emptyList(),
                error = null,
            )
        }
    }

    private fun resetSessionSearchState() {
        sessionSearch.reset()
        switcherSearch.reset()
    }

    fun updateSessionSearch(
        rawQuery: String,
        providerFilter: Provider? = null,
        immediate: Boolean = false,
        epoch: String? = state.value.epoch,
    ) = sessionSearch.update(rawQuery, providerFilter, immediate, epoch)

    fun retrySessionSearch(rawQuery: String, providerFilter: Provider? = null) =
        updateSessionSearch(rawQuery, providerFilter, immediate = true)

    fun updateSwitcherSearch(rawQuery: String, immediate: Boolean = false, epoch: String? = state.value.epoch) =
        switcherSearch.update(rawQuery, null, immediate, epoch)

    fun retrySwitcherSearch(rawQuery: String) = updateSwitcherSearch(rawQuery, immediate = true)

    /** Each surface owns its requests. Changing a pill cancels only the provider request. */
    private inner class SessionSearch {
        private val state = MutableStateFlow(SessionSearchUiState())
        val ui = state.asStateFlow()
        private var queryJob: Job? = null
        private var scopedJob: Job? = null
        private var fetchedEpoch: String? = null
        private var fetchedAtMs: Long = 0L

        fun reset() {
            queryJob?.cancel()
            scopedJob?.cancel()
            queryJob = null
            scopedJob = null
            fetchedEpoch = null
            fetchedAtMs = 0L
            state.value = SessionSearchUiState()
        }

        fun update(rawQuery: String, providerFilter: Provider?, immediate: Boolean, epoch: String?) {
            if (!SearchQueryRules.isDeepSearchable(rawQuery) || device == null) {
                reset()
                return
            }
            val query = SearchQueryRules.normalized(rawQuery)
            val current = state.value
            val sameQuery = query == current.query
            val sameScope = providerFilter == current.scopedProvider
            val now = System.currentTimeMillis()
            val stale = sameQuery && !current.loading && !current.scopedLoading &&
                (fetchedEpoch != epoch || now - fetchedAtMs >= SEARCH_CACHE_TTL_MS)
            if (sameQuery && sameScope && !immediate && !stale) return

            scopedJob?.cancel()
            scopedJob = null
            if (sameQuery && !immediate && !stale) {
                state.value = current.copy(
                    scopedProvider = providerFilter, scopedHits = emptyList(),
                    scopedLoading = providerFilter != null, scopedError = null,
                )
                if (providerFilter != null) {
                    scopedJob = viewModelScope.launch { fetch(query, providerFilter, epoch) }
                }
                return
            }

            queryJob?.cancel()
            state.value = SessionSearchUiState(
                query = query, loading = true,
                allHits = if (sameQuery) current.allHits else emptyList(),
                truncated = sameQuery && current.truncated,
                scopedProvider = providerFilter, scopedLoading = providerFilter != null,
                scopedHits = if (sameQuery && sameScope) current.scopedHits else emptyList(),
            )
            queryJob = viewModelScope.launch {
                if (!immediate && !stale) delay(220)
                // A tap during the debounce may already have started a different scoped request.
                if (providerFilter != null && state.value.scopedProvider == providerFilter && scopedJob == null) {
                    scopedJob = launch { fetch(query, providerFilter, epoch) }
                }
                fetch(query, null, epoch)
            }
        }

        private suspend fun CoroutineScope.fetch(query: String, provider: Provider?, epoch: String?) {
            val paired = restPairing() ?: return
            val reply = try {
                withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<SessionSearchEnvelope>(
                        NativeCore.nativeSearchSessions(paired.endpoint, paired.bearerToken, query, provider?.wireName.orEmpty(), "50")
                    )
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: UnsatisfiedLinkError) {
                SessionSearchEnvelope()
            } catch (_: Exception) {
                SessionSearchEnvelope()
            }
            if (!isActive) return
            val search = reply.search?.takeIf { reply.ok }
            val error = if (search != null) null else reply.error?.takeIf(String::isNotBlank) ?: text(R.string.vm_state_unreadable)
            if (search != null && provider == null) {
                fetchedEpoch = epoch
                fetchedAtMs = System.currentTimeMillis()
            }
            // Parent and child can finish in either order. Update only this request's fields.
            state.update { current ->
                if (provider == null) current.copy(
                    loading = false, allHits = search?.hits ?: current.allHits,
                    truncated = search?.truncated ?: current.truncated, error = error,
                ) else current.copy(
                    scopedLoading = false, scopedHits = search?.hits ?: current.scopedHits, scopedError = error,
                )
            }
        }
    }

    fun pairAndConnect(invite: PairingInvite, deviceName: String) {
        if (!session.value.ready || session.value.busy) return
        val inviteCode = invite.code
        val address = try {
            PairingUriParser.validateEndpoint(invite.endpoint)
        } catch (failure: IllegalArgumentException) {
            report(text(pairingProblemRes(failure)))
            return
        }
        if (inviteCode.isBlank() || deviceName.isBlank()) {
            report(text(R.string.vm_pairing_incomplete))
            return
        }
        sessionState.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            try {
                val existingBearer = this@NocapViewModel.device?.bearerToken
                    ?: (if (session.value.paired) runCatching { vault.loadWithRetry()?.bearerToken }.getOrNull() else null)
                val reply = withContext(Dispatchers.IO) {
                    val result = try {
                        NativeCore.nativePairReplacing(address, inviteCode.trim(), deviceName.trim(), existingBearer.orEmpty())
                    } catch (_: UnsatisfiedLinkError) {
                        NativeCore.nativePair(address, inviteCode.trim(), deviceName.trim())
                    }
                    WireJson.decodeFromString<PairReply>(result)
                }
                if (!reply.ok) {
                    report(reply.error ?: text(R.string.vm_pairing_declined))
                    return@launch
                }
                check(!reply.deviceId.isNullOrBlank() && !reply.bearerToken.isNullOrBlank())
                val device = PairingRecord(
                    address, reply.bearerToken, reply.deviceId, reply.allowWrite, reply.allowApprovals,
                    endpoints = invite.alternateEndpoints,
                )
                withContext(Dispatchers.IO) { vault.save(device) }
                if (session.value.paired) {
                    // A fresh store prevents cached transcripts crossing pairings to the same URL.
                    // The saved selection is kept: re-pairing with the same Mac lands on the same chat.
                    retireHandle()
                    sessionState.update { it.copy(paired = false, allowWrite = false, allowApprovals = false) }
                }
                // The Mac behind the new pairing may not have what was uploaded over the old one.
                cancelUploads()
                requireUpload { it.error == null }
                draftsFromOldPairing = true
                check(runtime.ensureHandle() != 0L)
                connect(device)
                resumeSentTurns()
                closeInvite()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report(text(R.string.vm_pairing_failed))
            } finally {
                sessionState.update { it.copy(busy = false) }
            }
        }
    }

    fun disconnect() {
        runtime.disconnect()
    }

    fun reconnect() {
        if (!session.value.paired || session.value.busy) return
        sessionState.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                val device = this@NocapViewModel.device ?: vault.loadWithRetry()
                if (device == null) {
                    retireHandle()
                    forgetDrafts()
                    sessionState.update { it.copy(paired = false, allowWrite = false, allowApprovals = false) }
                    report(text(R.string.vm_pair_again))
                } else connect(device)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report(text(R.string.vm_reconnect_failed))
            } finally {
                sessionState.update { it.copy(busy = false) }
            }
        }
    }

    fun logout() {
        if (session.value.busy) return
        clearAllBankedResetReminders()
        disconnect()
        retireHandle()
        forgetDrafts()
        forgetNavigation()
        sessionState.value = SessionUi(ready = true, busy = true)
        viewModelScope.launch {
            try {
                withContext(NonCancellable + Dispatchers.IO) { vault.clear() }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report(text(R.string.vm_vault_clear_failed))
            } finally {
                sessionState.update { it.copy(busy = false) }
            }
        }
    }

    /** Opens a live chat. This is the user's (or a new chat's) choice, so it also leaves the inbox and any preview, and reads the chat. */
    fun selectThread(threadId: String) {
        cancelNavigation()
        displayThread(threadId)
    }

    private fun displayThread(threadId: String) {
        if (threadId.isNotEmpty()) {
            markHome(false)
            trackUnread(state.value, state.value, threadId)
        }
        closeSessionPreview()
        if (handle != 0L) NativeCore.nativeSelectThread(handle, threadId)
        syncActiveForegroundThread()
    }

    /** Returns to the inbox, and keeps it across reconnects until a chat is opened. */
    fun showHome() {
        cancelNavigation()
        markHome(true)
        if (handle != 0L) NativeCore.nativeSelectThread(handle, "")
        syncActiveForegroundThread()
    }

    private fun markHome(value: Boolean) {
        sessionState.update { if (it.homeVisible == value) it else it.copy(homeVisible = value) }
        if (value) clearSessionWatches()
        if (saved.get<Boolean>(KEY_HOME) != value) saved[KEY_HOME] = value
        syncActiveForegroundThread()
    }

    private fun forgetNavigation() {
        markHome(true)
        requestedHomeTabVersion = 0
        saved.remove<Int>(KEY_HOME_TAB)
        saved.remove<Int>(KEY_HOME_TAB_VERSION)
        saved.remove<String>(KEY_SELECTED)
    }

    fun setForeground(visible: Boolean): Boolean {
        foreground = visible
        val reconnected = runtime.setAppForeground(this, visible)
        syncActiveForegroundThread()
        if (visible) {
            requireUpload { it.expired(System.currentTimeMillis()) }
            if (sessionState.value.desiredWatch != null && transcriptJob?.isActive != true) {
                applyDesiredWatch(retry = true)
            }
        } else {
            transcriptJob?.cancel()
            transcriptJob = null
        }
        if (visible && state.value.connection.status == "connected") {
            trackUnread(state.value, state.value)
            if (lastQuotasFetchedAtMs == 0L) scheduleQuotasAutoRefresh()
        }
        if (!visible && quotasAutoRefreshJob?.isActive == true) {
            quotasAutoRefreshJob?.cancel()
            lastQuotasFetchedAtMs = 0L
        }
        return reconnected
    }

    private fun syncActiveForegroundThread(ui: MobileUiState = state.value) {
        if (!foreground && runtime.appForeground) return // Another nocap screen is in front and reports its own chat.
        val openId = ui.selectedThreadId?.takeIf {
            foreground && !sessionState.value.homeVisible && sessionState.value.previewSource == null && it.isNotEmpty()
        }
        val epoch = openId?.let { id ->
            ui.threads.find { it.threadId == id }?.epoch ?: ui.activeSnapshot?.takeIf { it.thread.threadId == id }?.epoch
        }
        runtime.updateActiveForegroundThread(if (openId != null && epoch != null) "$epoch:$openId" else null)
    }

    private fun syncBackgroundService() {
        val paired = sessionState.value.paired && !manualDisconnect &&
            state.value.connection.status !in setOf("auth_revoked", "update_required")
        NocapConnectionService.syncServiceState(nocapApp, paired, nocapApp.alertNotifier.settings, fromForeground = foreground)
    }

    private fun trackUnread(previous: MobileUiState, next: MobileUiState, open: String? =
        next.selectedThreadId?.takeIf { foreground && !home && session.value.previewSource == null }) {
        val positions = readPositions ?: return
        var edits: SharedPreferences.Editor? = null
        val marks = UnreadRules.advance(session.value.unreadDoneIds, previous.threads, next.threads, open,
            lastSeenCompletedSeq = { positions.getString(it, null)?.toULongOrNull() },
            rememberSeen = { key, seq ->
                edits = (edits ?: positions.edit()).putString(key, seq.toString())
            })
        edits?.apply()
        sessionState.update { if (it.unreadDoneIds == marks) it else it.copy(unreadDoneIds = marks) }
    }

    private fun acknowledge(ack: CommandAckState): WsClientMsg? {
        val (owner, command) = commands.entries.find { it.value.id == ack.commandId } ?: return null
        val answered = command.copy(ack = ack, uncertain = false, awaitingSnapshot = false)
        finish(owner, answered)
        if (command.uncertain && session.value.error == command.ack?.error) clearError()
        settleDraft(owner, answered)
        return command.message
    }

    private fun finish(owner: String, result: TrackedCommand) {
        if (owner == activeOwner) {
            ackTimeout?.cancel()
            activeOwner = null
        }
        commands[owner] = result
        if (owner == CREATE && result.ack?.ok == true) resumeTarget = null
    }

    private fun markUnconfirmed() {
        val owner = activeOwner ?: return
        val pending = commands.getValue(owner)
        val error = text(R.string.vm_unconfirmed)
        finish(owner, pending.copy(
            ack = CommandAckState(pending.id, false, error), uncertain = true,
            awaitingSnapshot = pending.message.userTurn != null,
        ))
        report(error)
    }

    /**
     * Looks for unconfirmed turns in the transcript the Mac sent since. A delivered one counts as acknowledged.
     * One that is missing goes back to the composer, but stays unconfirmed in case it shows up later.
     */
    private fun settleSentTurns(ui: MobileUiState) {
        for ((owner, command) in commands.toMap()) {
            val turn = command.message.userTurn ?: continue
            if (!command.uncertain) continue
            val snapshot = SentTurnRules.currentSnapshot(ui, turn.threadId)
            if (snapshot == null) {
                if (command.awaitingSnapshot && canLoadSnapshot(ui, turn.threadId)) startSnapshotTimeout()
            } else if (SentTurnRules.wasDelivered(
                    snapshot.items, turn.prompt, turn.attachments, command.sentAtMs, command.knownItemIds,
                )) {
                settle(owner, command.copy(
                    ack = CommandAckState(command.id, true, threadId = turn.threadId),
                    uncertain = false, awaitingSnapshot = false,
                ))
                if (session.value.error == command.ack?.error) clearError()
            } else if (command.awaitingSnapshot) {
                settle(owner, command.copy(awaitingSnapshot = false))
            }
        }
    }

    private fun settle(owner: String, command: TrackedCommand) {
        commands[owner] = command
        settleDraft(owner, command)
    }

    /** Only the selected chat is streamed, so another one's snapshot will not come until it is opened. */
    private fun canLoadSnapshot(ui: MobileUiState, threadId: String) =
        ui.connection.status == "connected" && ui.selectedThreadId == threadId

    /** Gives the text back if the snapshot never comes, instead of holding on to it. */
    private fun startSnapshotTimeout() {
        if (snapshotTimeout?.isActive == true) return
        snapshotTimeout = viewModelScope.launch {
            delay(SNAPSHOT_TIMEOUT_MS)
            for ((owner, command) in commands.toMap()) {
                val turn = command.message.userTurn ?: continue
                if (command.awaitingSnapshot && canLoadSnapshot(state.value, turn.threadId)) {
                    settle(owner, command.copy(awaitingSnapshot = false))
                }
            }
        }
    }

    private fun submit(owner: String, build: (String) -> WsClientMsg): Boolean {
        val prior = commands[owner]
        if (commandPending || prior?.awaitingSnapshot == true) return false
        val id = if (prior?.uncertain == true && build(prior.id) == prior.message) prior.id else commandId()
        val message = build(id)
        val uiState = state.value
        // A retry under the same id may already have been delivered the first time, so it keeps that attempt's marks.
        val tracked = prior?.takeIf { it.id == id }?.copy(ack = null, uncertain = false) ?: TrackedCommand(
            id, message, sentAtMs = System.currentTimeMillis(),
            knownItemIds = message.userTurn?.let { SentTurnRules.userMessageIds(uiState, it.threadId) }.orEmpty(),
        )
        val pairing = session.value
        val effectiveAllowWrite = pairing.effectiveAllowWrite(uiState)
        val effectiveAllowApprovals = pairing.effectiveAllowApprovals(uiState)
        val allowed = if (message is WsClientMsg.ResolveApproval) effectiveAllowApprovals else effectiveAllowWrite
        val error = when {
            !allowed -> text(R.string.vm_not_allowed)
            uiState.connection.status != "connected" || !NativeCore.nativeSendCommand(handle, message.toWireJson()) ->
                text(R.string.vm_not_queued)
            else -> null
        }
        if (error != null) {
            commands[owner] = tracked.copy(ack = CommandAckState(id, false, error), uncertain = prior?.id == id)
            report(error)
            return false
        }
        clearError()
        dismissedProblem = null
        commands[owner] = tracked
        activeOwner = owner
        if (owner == CREATE) createNavigation.commandId = id
        ackTimeout = viewModelScope.launch {
            delay(60_000)
            if (commands[owner]?.id == id && activeOwner == owner) {
                markUnconfirmed()
                settleSentTurns(state.value)
            }
        }
        return true
    }

    /** [createWorktree] asks the Mac to cut a Git worktree of [cwd] and run the chat there; it needs a folder. */
    fun createThread(
        provider: Provider, cwd: String?, settings: ProviderSettings, initialPrompt: String?, createWorktree: Boolean = false,
    ): String? {
        if (commandPending) return null
        val sent = submit(CREATE) {
            WsClientMsg.CreateThread(it, provider, cwd, createWorktree = createWorktree && !cwd.isNullOrBlank(),
                settings = settings, initialPrompt = initialPrompt)
        }
        if (sent) resumeTarget = null
        return commands.getValue(CREATE).id
    }

    /**
     * Opens a Mac session directly in the same conversation (`resumeInCli`) whenever
     * `cliResumable` is true (never splitting into a `continue_from` copy!).
     * Active Codex sessions running on the Mac hold an exclusive writer lock, so open them
     * immediately in live-watch + queue mode instead of failing on `thread/resume`.
     */
    fun resumeSession(recent: RemoteRecentSession): Boolean {
        if (recent.providerKind == null) return false
        state.value.threads.liveThreadFor(recent)?.let {
            movePreviewDraft(recent, it.threadId)
            selectThread(it.threadId)
            return true
        }
        val activeWriter = recent.cliResumable && recent.providerKind == Provider.Codex && recent.isActive
        if (!recent.cliResumable || activeWriter || drafts.all[queueKey(recent)]?.queueing == true) {
            openSessionPreview(recent, activeWriterOnMac = activeWriter)
            return true
        }
        return resumeInCli(recent)
    }

    /** Explicitly resumes a CLI-resumable Mac session into a remote-controlled HarnessThread. */
    fun resumeInCli(recent: RemoteRecentSession): Boolean {
        val provider = recent.providerKind ?: return false
        rememberSearchSession(recent)
        state.value.threads.liveThreadFor(recent)?.let {
            movePreviewDraft(recent, it.threadId)
            selectThread(it.threadId)
            return true
        }
        if (!recent.cliResumable || commandPending || drafts.all[queueKey(recent)]?.queueing == true) return false
        val allowApprovals = sessionState.value.effectiveAllowApprovals(state.value)
        val settings = SettingsRules.forApprovalScope(provider.defaultSettings(), allowApprovals)
        val sent = submit(CREATE) { WsClientMsg.CreateThread(it, provider, recent.cwd, resumeId = recent.resumeId, settings = settings) }
        // The row shows the progress, or the refusal, since the drawer covers the banner.
        if (sent) {
            resumeTarget = recent.rowKey
            pendingResumeSession = recent
        }
        return sent
    }

    private suspend fun fetchSessionTranscriptOnce(
        paired: PairingRecord,
        provider: Provider,
        sessionId: String,
    ): TranscriptReply? = try {
        withContext(Dispatchers.IO) {
            WireJson.decodeFromString<TranscriptReply>(
                NativeCore.nativeFetchSessionTranscript(paired.endpoint, paired.bearerToken, provider.wireName, sessionId)
            )
        }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Exception) {
        null
    } catch (_: UnsatisfiedLinkError) {
        null
    }

    private fun hasLiveWatchedSession(provider: Provider, sessionId: String): Boolean {
        val ui = state.value
        val watched = ui.watchedSession ?: return false
        return !ui.watchedSessionEnded && ui.connection.status == "connected" &&
            watched.provider == provider && watched.id == sessionId
    }

    private fun applyDesiredWatch(retry: Boolean = false) {
        val target = sessionState.value.desiredWatch
        val previous = appliedWatch
        if (previous == target && !retry) return
        appliedWatch = target
        transcriptJob?.cancel()
        if (retry || previous?.provider != target?.provider || previous?.sessionId != target?.sessionId) {
            signal { NativeCore.nativeWatchSession(it, target?.provider?.wireName.orEmpty(), target?.sessionId.orEmpty()) }
        }
        if (target == null) return
        val preview = target.threadId == null
        transcriptJob = viewModelScope.launch {
            var firstFetch = true
            while (sessionState.value.desiredWatch == target) {
                val paired = restPairing()
                val liveWs = hasLiveWatchedSession(target.provider, target.sessionId)
                if (!liveWs && paired != null && (firstFetch || (foreground && state.value.connection.status == "connected"))) {
                    val reply = fetchSessionTranscriptOnce(paired, target.provider, target.sessionId)
                    val transcript = reply?.transcript?.takeIf { reply.ok && it.provider == target.provider && it.id == target.sessionId }
                    if (transcript != null && sessionState.value.desiredWatch == target) recordSessionTape(transcript)
                    sessionState.update { cur ->
                        if (cur.desiredWatch != target) return@update cur
                        val cached = if (preview) cur.previewTranscript else cur.syncedMacTranscript
                        val shown = transcript?.takeIf { cached == null || it.revision >= cached.revision } ?: cached
                        if (preview) {
                            cur.copy(previewTranscript = shown, previewError =
                                if (shown != null || hasLiveWatchedSession(target.provider, target.sessionId)) null
                                else reply?.error?.takeIf(String::isNotBlank) ?: text(R.string.vm_state_unreadable))
                        } else cur.copy(syncedMacTranscript = shown)
                    }
                    firstFetch = false
                } else if (liveWs) {
                    firstFetch = false
                }
                val ui = sessionState.value
                val row = state.value.recentSessions.firstOrNull { it.providerKind == target.provider && it.id == target.sessionId }
                    ?: rememberedSessionById(target.provider, target.sessionId)
                val active = resolveMacLiveness(row ?: ui.previewSource, if (preview) ui.previewTranscript else ui.syncedMacTranscript)
                delay(if (liveWs) 10_000L else if (active) 2_500L else if (preview) 6_000L else 8_000L)
            }
        }
    }

    /**
     * Shows a Mac session's transcript and streams live updates over WebSocket (`WatchSession`)
     * with an automatic HTTP fallback when the socket hasn't pushed a snapshot yet.
     */
    fun openSessionPreview(recent: RemoteRecentSession, activeWriterOnMac: Boolean = false) {
        if (recent.providerKind == null) return
        rememberSearchSession(recent)
        cancelNavigation()
        sessionState.update {
            it.copy(
                previewSource = recent, previewTranscript = null, previewError = null,
                previewActiveWriter = activeWriterOnMac,
                previewQueueNotice = null, previewQueueError = null, homeVisible = false,
            )
        }
        applyDesiredWatch(retry = true)
    }

    /** Queues a follow-up prompt into an active Codex Desktop/CLI thread without taking its writer lock. */
    fun queueSessionPrompt(rawPrompt: String) {
        val source = sessionState.value.previewSource ?: return
        val provider = source.providerKind ?: return
        val prompt = rawPrompt.trim()
        if (prompt.isEmpty()) return
        val ui = state.value
        if (!sessionState.value.effectiveAllowWrite(ui) || ui.connection.status != "connected") return
        val paired = platformPairing() ?: return
        val draft = queueDraft(source)
        // Not cancelled by leaving the preview, so a prompt that did arrive is never offered as unsent.
        viewModelScope.launch {
            val commandId = draft.beginQueue(prompt, ::commandId) ?: return@launch
            val error = try {
                drafts.save()
                sessionState.update { it.copy(previewQueueNotice = null, previewQueueError = null) }
                val reply = requestPairedHttpsJson(
                    paired, "POST", "/api/remote/sessions/${provider.wireName}/${encodedPathSegment(source.id)}/queue",
                    WireJson.encodeToString(QueuePromptReq(prompt, commandId)), connectTimeoutMs = 15_000, readTimeoutMs = 25_000,
                )
                if (reply.error == null) draft.queueAccepted(prompt, commandId)
                reply.error
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                "http_0"
            } finally {
                draft.endQueue()
            }
            if (sessionState.value.previewSource?.rowKey != source.rowKey || !paired.samePairing(device)) return@launch
            sessionState.update {
                it.copy(previewQueueNotice = text(R.string.codex_queue_sent).takeIf { error == null },
                    previewQueueError = when {
                        error == null -> null
                        error == "https_required" -> text(R.string.codex_queue_requires_https)
                        error.startsWith("http_") -> text(R.string.codex_queue_failed)
                        else -> error
                    })
            }
            if (error == null) applyDesiredWatch(retry = true)
        }
    }

    internal fun watchExternalMacSession(key: MacSessionWatch?) {
        sessionState.update {
            val linked = if (it.homeVisible) null else key
            if (it.syncedMacKey == linked) it else it.copy(syncedMacKey = linked, syncedMacTranscript = null)
        }
        applyDesiredWatch()
    }

    fun closeSessionPreview() {
        sessionState.update {
            it.copy(
                previewSource = null, previewTranscript = null, previewError = null,
                previewActiveWriter = false,
                previewQueueNotice = null, previewQueueError = null,
            )
        }
        applyDesiredWatch()
    }

    private fun clearSessionWatches() {
        sessionState.update {
            it.copy(
                previewSource = null, previewTranscript = null, previewError = null,
                previewActiveWriter = false,
                previewQueueNotice = null, previewQueueError = null,
                syncedMacKey = null, syncedMacTranscript = null,
            )
        }
        applyDesiredWatch()
    }

    internal fun forkThread(parent: HarnessThreadSummary) = submit(CREATE) {
        parent.branchMessage(it, session.value.effectiveAllowApprovals(state.value))
    }

    internal fun openSideChat(parent: HarnessThreadSummary, question: String = ""): Boolean {
        if (sideChat != null || parent.threadId != state.value.selectedThreadId) return false
        leaveCreate()
        val snapshot = state.value.activeSnapshot?.takeIf { it.thread.threadId == parent.threadId }
        sideChat = SideChatSession(parent, snapshot, question)
        if (question.isNotBlank()) sendSideQuestion(question)
        return true
    }

    internal fun sendSideQuestion(question: String): Boolean {
        val side = sideChat ?: return false
        if (side.returning || commandPending || question.isBlank()) return false
        val id = side.threadId
        if (id != null) return id == state.value.selectedThreadId && sendTurn(id, question, null)
        val sent = submit(SIDE_CREATE) {
            side.parent.branchMessage(it, session.value.effectiveAllowApprovals(state.value), question)
        }
        sideChat = side.copy(createId = commands.getValue(SIDE_CREATE).id)
        return sent
    }

    internal val sideCommand: TrackedCommand? get() = sideChat?.let { side ->
        side.threadId?.let { commands["composer:$it"] } ?: commands[SIDE_CREATE]?.takeIf { it.id == side.createId }
    }

    internal fun dismissSideChat() {
        val side = sideChat ?: return
        if (side.threadId == null) {
            sideChat = null
        } else if (state.value.threads.any { it.threadId == side.parent.threadId }) {
            sideChat = side.copy(createId = null, returning = true)
            displayThread(side.parent.threadId)
        } else showHome()
    }

    /** Closes a live thread on the Mac. Its session stays in the Mac's history and can be resumed later. */
    fun closeThread(threadId: String) = submit(CLOSE) { WsClientMsg.CloseThread(it, threadId) }

    fun sendTurn(
        threadId: String,
        prompt: String,
        settings: ProviderSettings?,
        attachments: List<AttachmentRef> = emptyList(),
    ) = submit("composer:$threadId") { WsClientMsg.SendTurn(it, threadId, prompt, settings, attachments) }

    private fun attachmentsDir(): File =
        File(getApplication<Application>().cacheDir, "attachments").apply { mkdirs() }

    /** Where to record a memo for [stageAndUploadFile]. */
    internal fun newRecordingFile() = File(attachmentsDir(), "$STAGED${UUID.randomUUID()}.m4a")

    /** What is not sent yet in a chat. */
    internal fun draft(threadId: String): Draft = drafts[threadId]

    /** What is not queued yet for a Mac session shown in the transcript view. */
    internal fun queueDraft(session: RemoteRecentSession): Draft = drafts[queueKey(session)]
    private fun queueKey(session: RemoteRecentSession) = "preview:" + session.rowKey

    /** Text typed below a preview follows it into its live chat once any queue request settles. */
    internal fun movePreviewDraft(recent: RemoteRecentSession, threadId: String) {
        drafts.moveText(queueKey(recent), threadId)
    }

    /** The composer's message is on its way. Its text and files wait in the draft until the Mac says how that went. */
    internal fun draftSent(threadId: String, text: String, attachments: List<PendingAttachment>) {
        val command = commands["composer:$threadId"] ?: return
        drafts[threadId].send(SentDraft(text, command.message, attachments, command.sentAtMs, command.knownItemIds))
        // Written at once: were the app killed now, the file would still offer the text as unsent.
        drafts.save()
    }

    /** Once it is known how the composer's message fared, its text goes back to the field or off this phone. */
    private fun settleDraft(owner: String, command: TrackedCommand) {
        val ack = command.ack ?: return
        val turn = command.message.userTurn ?: return
        // The side chat's sheet has a field of its own.
        if (command.awaitingSnapshot || turn.threadId == sideChat?.threadId) return
        val draft = drafts[turn.threadId]
        if (ack.ok) {
            draft.delivered(turn.attachments)
            consumeCommand(owner, command.id)
        } else if (command.uncertain) draft.restoreSent()
        else draft.refused(ack.error, turn.attachments, text(R.string.attachment_error_again))
    }

    /** Follows up messages whose confirmation was lost with the app or the pairing: the chat's next snapshot shows if they arrived. */
    private fun resumeSentTurns() {
        for ((threadId, draft) in drafts.all) {
            val sent = draft.sent ?: continue
            val id = when (val message = sent.message) {
                is WsClientMsg.SendTurn -> message.commandId
                is WsClientMsg.SteerTurn -> message.commandId
                else -> continue
            }
            val owner = "composer:$threadId"
            if (owner in commands) continue
            commands[owner] = TrackedCommand(id, sent.message, CommandAckState(id, false, text(R.string.vm_unconfirmed)),
                uncertain = true, sentAtMs = sent.sentAtMs, knownItemIds = sent.knownItemIds, awaitingSnapshot = true)
        }
        settleSentTurns(state.value)
    }

    private suspend fun loadDrafts() {
        if (drafts.load()) {
            requireUpload { it.uploading || it.expired(System.currentTimeMillis()) }
            val kept = drafts.all.values.flatMap { it.attachments + it.sent?.attachments.orEmpty() }.mapTo(HashSet()) { it.localPath }
            withContext(Dispatchers.IO) {
                attachmentsDir().listFiles { file -> file.name.startsWith(STAGED) && file.path !in kept }?.forEach(File::delete)
            }
        }
        resumeSentTurns()
    }

    internal fun flushDrafts() = drafts.flush(DRAFT_FLUSH_MS)

    /** For an unpaired phone: forgets every draft, and every file sent or received. */
    private fun forgetDrafts() {
        cancelUploads()
        drafts.clear()
        viewModelScope.launch {
            withContext(NonCancellable + Dispatchers.IO) { attachmentsDir().listFiles()?.forEach(File::delete) }
        }
    }

    private fun cancelUploads() {
        for (job in uploadJobs.values) job.cancel()
        uploadJobs.clear()
    }

    /** Leaves the files [which] picks on their message, to be uploaded once more. */
    private fun requireUpload(which: (PendingAttachment) -> Boolean) {
        for (draft in drafts.all.values) draft.updateAttachments {
            if (which(it)) it.copy(uploading = false, remoteId = null, error = text(R.string.attachment_error_again)) else it
        }
    }

    internal fun attachmentsFor(threadId: String): List<PendingAttachment> = drafts[threadId].attachments

    /** How many more files the next message in [threadId] can take. */
    internal fun attachmentRoom(threadId: String): Int =
        (AttachmentRules.MAX_ATTACHMENTS - attachmentsFor(threadId).size).coerceAtLeast(0)

    internal fun removePendingAttachment(threadId: String, localId: String) {
        val draft = drafts[threadId]
        val removed = draft.attachments.firstOrNull { it.localId == localId } ?: return
        draft.attachments = draft.attachments - removed
        // An upload still running deletes its own files once the native call returns.
        uploadJobs.remove(localId)?.cancel()
        if (removed.localPath.isNotEmpty()) viewModelScope.launch(Dispatchers.IO) { File(removed.localPath).delete() }
    }

    /** False once the user has taken the file off the message. */
    private fun updatePendingAttachment(
        threadId: String,
        localId: String,
        transform: (PendingAttachment) -> PendingAttachment,
    ): Boolean {
        val draft = drafts[threadId]
        if (draft.attachments.none { it.localId == localId }) return false
        draft.attachments = draft.attachments.map { if (it.localId == localId) transform(it) else it }
        return true
    }

    private fun resolveDisplayName(uri: Uri): String {
        val resolver = getApplication<Application>().contentResolver
        val queried = runCatching {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) cursor.getString(0)?.takeIf(String::isNotBlank) else null
            }
        }.getOrNull()
        if (queried != null) return queried
        val last = uri.lastPathSegment?.substringAfterLast('/')?.takeIf(String::isNotBlank)
        return last ?: "attachment"
    }

    private fun resolveMimeType(uri: Uri, displayName: String): String {
        val resolver = getApplication<Application>().contentResolver
        val fromResolver = runCatching { resolver.getType(uri) }.getOrNull()?.takeIf(String::isNotBlank)
        if (fromResolver != null) return fromResolver
        val ext = displayName.substringAfterLast('.', "").lowercase(Locale.US)
        if (ext.isNotEmpty()) {
            MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)?.takeIf(String::isNotBlank)?.let { return it }
        }
        return "application/octet-stream"
    }

    private fun mapAttachmentError(code: String?): String = when (code) {
        "attachment_too_large" -> text(R.string.attachment_error_too_large)
        "empty_file" -> text(R.string.attachment_error_empty)
        "read_failed" -> text(R.string.attachment_error_read)
        "auth_revoked" -> text(R.string.vm_pair_again)
        "write access required", "forbidden" -> text(R.string.vm_not_allowed)
        "mac_unreachable" -> text(R.string.pairing_error_unreachable)
        "tls_verification_failed" -> text(R.string.error_tls_verification_failed)
        else -> text(R.string.attachment_error_upload)
    }

    /** Attaches as many of [uris] as still fit. False if some did not. */
    internal fun stageAndUploadUris(threadId: String, uris: List<Uri>): Boolean {
        val fitting = uris.take(attachmentRoom(threadId))
        for (uri in fitting) {
            val name = resolveDisplayName(uri)
            val mime = resolveMimeType(uri, name)
            attach(threadId, PendingAttachment(UUID.randomUUID().toString(), name, mime, size = 0L,
                kind = AttachmentRules.inferKind(mime, name), localPath = "", sourceUri = uri.toString()))
        }
        return fitting.size == uris.size
    }

    /** Attaches a [newRecordingFile]. Deletes it and returns false if it does not fit. */
    internal fun stageAndUploadFile(threadId: String, file: File, displayName: String, mime: String): Boolean {
        if (attachmentRoom(threadId) == 0) {
            file.delete()
            return false
        }
        attach(threadId, PendingAttachment(UUID.randomUUID().toString(), displayName, mime, size = file.length(),
            kind = AttachmentRules.inferKind(mime, displayName), localPath = file.path))
        return true
    }

    internal fun retryAttachment(threadId: String, localId: String) {
        val item = attachmentsFor(threadId).firstOrNull { it.localId == localId && it.canRetry } ?: return
        updatePendingAttachment(threadId, localId) { it.copy(uploading = true, error = null) }
        startUpload(threadId, item)
    }

    private fun attach(threadId: String, item: PendingAttachment) {
        drafts[threadId].attachments += item
        startUpload(threadId, item)
    }

    private fun startUpload(threadId: String, item: PendingAttachment) {
        val id = item.localId
        uploadJobs[id] = viewModelScope.launch {
            val written = mutableListOf<File>()
            try {
                upload(threadId, item, written)
            } finally {
                if (uploadJobs[id] === coroutineContext.job) uploadJobs.remove(id)
                // Taken off the message while it was on its way.
                if (attachmentsFor(threadId).none { it.localId == id }) {
                    withContext(NonCancellable + Dispatchers.IO) { written.forEach(File::delete) }
                }
            }
        }
    }

    /** Copies the picked file if that is still to do, and uploads the copy. Every file it makes is added to [written] first. */
    private suspend fun upload(threadId: String, item: PendingAttachment, written: MutableList<File>) {
        val id = item.localId
        fun fail(code: String?) {
            // The same file would only be refused again.
            val final = code == "attachment_too_large" || code == "empty_file"
            updatePendingAttachment(threadId, id) { it.copy(uploading = false, error = mapAttachmentError(code), retryable = !final) }
        }
        val dir = withContext(Dispatchers.IO) { attachmentsDir() }
        val copied = File(item.localPath)
        val extension = item.name.substringAfterLast('.', "")
            .takeIf { it.isNotEmpty() && it.length <= 12 && it.all(Char::isLetterOrDigit) }
        val staged = if (withContext(Dispatchers.IO) { copied.isFile }) copied
            else File(dir, STAGED + id + extension?.let { ".$it" }.orEmpty())
        written += staged
        val problem = withContext(Dispatchers.IO) {
            try {
                if (staged != copied) copyPicked(item.sourceUri, staged)
                AttachmentRules.sizeProblem(staged.length())
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                "read_failed"
            }.also { if (it != null) staged.delete() }
        }
        if (problem != null) return fail(problem)
        val size = withContext(Dispatchers.IO) { staged.length() }
        if (!updatePendingAttachment(threadId, id) { it.copy(size = size, localPath = staged.path) }) return
        val paired = restPairing()
        if (paired == null) {
            updatePendingAttachment(threadId, id) { it.copy(uploading = false, error = text(R.string.connection_disconnected)) }
            return
        }
        val reply = try {
            withContext(Dispatchers.IO) {
                WireJson.decodeFromString<AttachmentUploadReply>(
                    NativeCore.nativeUploadAttachment(paired.endpoint, paired.bearerToken, staged.path, item.name, item.mime)
                )
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: UnsatisfiedLinkError) {
            AttachmentUploadReply(error = "upload_failed")
        } catch (_: Exception) {
            AttachmentUploadReply(error = "upload_failed")
        }
        val remoteId = reply.id?.takeIf { reply.ok && AttachmentRules.validId(it) } ?: return fail(reply.error)
        // Under its own id, the file is also the transcript's copy once the message is sent.
        val target = File(dir, remoteId)
        written += target
        val cached = withContext(Dispatchers.IO) {
            if (staged == target || staged.renameTo(target)) target else runCatching {
                staged.copyTo(target, overwrite = true)
                staged.delete()
                target
            }.getOrDefault(staged)
        }
        val name = reply.name?.takeIf(String::isNotBlank) ?: item.name
        val mime = reply.mime?.takeIf(String::isNotBlank) ?: item.mime
        updatePendingAttachment(threadId, id) {
            it.copy(
                name = name,
                mime = mime,
                size = if (reply.size > 0L) reply.size else size,
                kind = reply.kind?.takeIf(String::isNotBlank) ?: AttachmentRules.inferKind(mime, name),
                localPath = cached.path,
                remoteId = remoteId,
                uploading = false,
                error = null,
                uploadedAtMs = System.currentTimeMillis(),
            )
        }
    }

    private suspend fun copyPicked(source: String?, target: File) {
        val input = source?.let { getApplication<Application>().contentResolver.openInputStream(Uri.parse(it)) }
            ?: throw IOException("Nothing to read")
        input.use { from ->
            FileOutputStream(target).use { to ->
                val buffer = ByteArray(64 * 1024)
                var total = 0L
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val read = from.read(buffer)
                    if (read < 0) break
                    to.write(buffer, 0, read)
                    total += read
                    // Enough to tell that it is too large.
                    if (total > AttachmentRules.MAX_UPLOAD_BYTES) break
                }
            }
        }
    }

    /** The files of a chat's messages, for its transcript. */
    internal val attachmentFiles = AttachmentLoader(cached = ::cachedAttachment, download = ::ensureAttachmentCached)

    private suspend fun cachedAttachment(attachmentId: String): File? {
        if (!AttachmentRules.validId(attachmentId)) return null
        return withContext(Dispatchers.IO) { File(attachmentsDir(), attachmentId).takeIf { it.isFile && it.length() > 0L } }
    }

    suspend fun ensureAttachmentCached(attachmentId: String): File? {
        if (!AttachmentRules.validId(attachmentId)) return null
        cachedAttachment(attachmentId)?.let { return it }
        val paired = restPairing() ?: return null
        val reply = try {
            withContext(Dispatchers.IO) {
                WireJson.decodeFromString<AttachmentDownloadReply>(
                    NativeCore.nativeDownloadAttachment(
                        paired.endpoint,
                        paired.bearerToken,
                        attachmentId,
                        File(attachmentsDir(), attachmentId).absolutePath,
                    )
                )
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: UnsatisfiedLinkError) {
            return null
        } catch (_: Exception) {
            return null
        }
        return if (reply.ok) cachedAttachment(attachmentId) else null
    }

    fun steerTurn(threadId: String, expectedTurnId: String, prompt: String): Boolean {
        val currentState = state.value
        val thread = currentState.threads.find { it.threadId == threadId } ?: return false
        val supportsSteer = currentState.capabilities.find { it.provider == thread.provider }?.supportsSteer == true
        if (thread.activeTurnId != expectedTurnId || !ComposerRules.canSteer(thread.provider, thread.status, thread.activeTurnId, supportsSteer)) return false
        return submit("composer:$threadId") { WsClientMsg.SteerTurn(it, threadId, expectedTurnId, prompt) }
    }

    fun interruptTurn(threadId: String, turnId: String) =
        submit("interrupt") { WsClientMsg.InterruptTurn(it, threadId, turnId) }

    fun updateSettings(threadId: String, settings: ProviderSettings) =
        submit("settings") { WsClientMsg.UpdateSettings(it, threadId, settings) }

    internal fun resolveApproval(request: ApprovalRequest, decision: String, answers: Map<String, List<String>>?) {
        if (commandPending) return
        val snapshot = state.value.activeSnapshot ?: return
        if (snapshot.thread.threadId != request.threadId || snapshot.pendingApprovals.none {
                it.approvalId == request.approvalId && it.revision == request.revision
            }) return
        if (submittedApproval?.approvalId == request.approvalId && commands["approval"]?.ack?.ok == true) return
        submittedApproval = request
        submit("approval") {
            WsClientMsg.ResolveApproval(it, request.approvalId, ApprovalResolution(decision, answers, revision = request.revision))
        }
    }

    internal fun closeApproval() {
        updateReview(null)
        if (activeOwner == "approval") return
        submittedApproval = null
        commands["approval"]?.takeUnless { it.uncertain }?.let { consumeCommand("approval", it.id) }
    }

    internal fun dismissRelayHandoff() {
        relayJob?.cancel()
        relayJob = null
        relay = null
    }

    // Multiple input events can arrive before the sheet recomposes.
    internal fun editRelayDraft(edit: (RelayDraft) -> RelayDraft) {
        val current = relay ?: return
        val draft = current.draft ?: return
        if (!current.executing && !current.completed && current.preview != null) relay = current.copy(draft = edit(draft))
    }

    internal fun previewRelayHandoff(source: RemoteRelayPreviewReq) {
        if (commandPending) return
        val loading = relay?.takeIf { it.source == source }?.loadingPreview() ?: RelayHandoffState(source)
        requestRelay(loading, "/api/remote/relay/preview", WireJson.encodeToString(source)) { json ->
            val preview = WireJson.decodeFromJsonElement<RemoteRelayPreview>(json["preview"] ?: json)
            relay = loading.withPreview(preview)
        }
    }

    /** Launches the previewed handoff. A retry sends the same preview id, so the Mac does not start a second chat. */
    internal fun continueRelayHandoff(shown: RemoteRelayPreview) {
        if (commandPending) return
        val current = relay ?: return
        val request = current.launchRequest(shown) ?: return
        requestRelay(current.copy(executing = true, error = null), "/api/remote/relay/execute", WireJson.encodeToString(request)) { json ->
            val reply = WireJson.decodeFromJsonElement<RemoteRelayExecuteReply>(json)
            if (!reply.ok) {
                relay = current.copy(error = reply.message ?: text(R.string.command_declined))
            } else if (!reply.threadId.isNullOrBlank()) {
                // The index may arrive after the POST reply. Use the same deferred selection as a notification.
                openThreadLink(ThreadLink(reply.threadId))
            } else {
                relay = current.copy(completed = true, message = reply.message, error = null)
            }
        }
    }

    private data class PairedHttpsReply(
        val status: Int,
        val json: JsonObject?,
        val error: String? = null,
    )

    // NativeCore exposes fixed quota/transcript methods only. Use the paired base path and the
    // same bearer + JSON contract over HTTPS. Never follow a redirect with pairing credentials.
    private suspend fun requestPairedHttpsJson(
        paired: PairingRecord,
        method: String,
        path: String,
        body: String? = null,
        connectTimeoutMs: Int = 20_000,
        readTimeoutMs: Int = 45_000,
    ): PairedHttpsReply {
        val base = resolvePairedRestBase(paired.endpoint)?.takeIf(::platformMayReach)
            ?: return PairedHttpsReply(status = 0, json = null, error = "https_required")
        // Any other address than the live one may be dead, and is not worth the full wait.
        val connectTimeout = if (base == liveEndpoint()) connectTimeoutMs else minOf(connectTimeoutMs, FALLBACK_CONNECT_TIMEOUT_MS)
        return withContext(Dispatchers.IO) {
            val http = URL(base + path).openConnection() as HttpURLConnection
            try {
                http.instanceFollowRedirects = false
                http.connectTimeout = connectTimeout
                http.readTimeout = readTimeoutMs
                http.requestMethod = method
                http.useCaches = false
                http.setRequestProperty("Accept", "application/json")
                http.setRequestProperty("Authorization", "Bearer ${paired.bearerToken}")
                if (body != null) {
                    http.doOutput = true
                    http.setRequestProperty("Content-Type", "application/json")
                    val bytes = body.toByteArray(Charsets.UTF_8)
                    http.setFixedLengthStreamingMode(bytes.size)
                    http.outputStream.use { it.write(bytes) }
                }
                val code = http.responseCode
                val stream = if (code in 200..299) http.inputStream else http.errorStream
                val raw = PairedHttp.readBody(stream)
                val parsed = if (raw.isBlank()) JsonObject(emptyMap())
                else runCatching { WireJson.parseToJsonElement(raw).jsonObject }.getOrNull()
                val errCode = if (code !in 200..299 || parsed?.get("ok") == JsonPrimitive(false)) {
                    (parsed?.get("error") as? JsonPrimitive)?.content?.takeIf(String::isNotBlank)
                        ?: (parsed?.get("message") as? JsonPrimitive)?.content?.takeIf(String::isNotBlank)
                        ?: "http_$code"
                } else null
                PairedHttpsReply(status = code, json = parsed, error = errCode)
            } finally {
                http.disconnect()
            }
        }
    }

    private fun clearRecoveryState() {
        for (job in recoveryJobs.values) job.cancel()
        recoveryJobs.clear()
        recoveryStates.clear()
    }

    private fun findLiveThread(threadId: String): HarnessThreadSummary? {
        val ui = state.value
        return ui.activeSnapshot?.thread?.takeIf { it.threadId == threadId }
            ?: ui.threads.find { it.threadId == threadId }
    }

    private fun encodedPathSegment(raw: String): String =
        URLEncoder.encode(raw, Charsets.UTF_8.name()).replace("+", "%20")

    internal fun recoveryStateFor(
        thread: HarnessThreadSummary,
        allowWrite: Boolean,
        online: Boolean,
        privacy: Boolean,
    ): ThreadRecoveryState? {
        if (!thread.isInterrupted) return null
        val marker = RecoveryRules.markerFor(thread)
        val stored = recoveryStates[thread.threadId]
        val base = if (stored == null || (stored.dismissed && stored.dismissedMarker != null && stored.dismissedMarker != marker)) {
            ThreadRecoveryState(
                threadId = thread.threadId,
                provider = thread.provider,
                fallbackReason = thread.effectiveInterruptedReason,
            )
        } else {
            stored.copy(
                provider = thread.provider,
                fallbackReason = thread.effectiveInterruptedReason ?: stored.fallbackReason,
            )
        }
        return base.copy(
            allowWrite = allowWrite,
            offline = !online,
            privacy = privacy,
        )
    }

    /**
     * Read-only fetch of an interrupted thread's recovery summary (`GET /api/remote/threads/{id}/recovery`).
     * Works for `View only` pairings as well; NEVER triggers or auto-replays a turn.
     */
    fun loadThreadRecovery(threadId: String, force: Boolean = false) {
        val ui = state.value
        if (ui.connection.status != "connected") return
        val thread = findLiveThread(threadId)?.takeIf { it.isInterrupted } ?: return
        val paired = platformPairing() ?: return
        val marker = RecoveryRules.markerFor(thread)
        val current = recoveryStates[threadId]
        if (current?.resuming == true || current?.dismissing == true) return
        if (!force && current != null) {
            if (current.loading) return
            if (current.dismissed && current.dismissedMarker == marker) return
            if (current.context != null && current.loadedMarker == marker && current.error == null) return
        }
        recoveryJobs.remove(threadId)?.cancel()
        val loadingState = (current ?: ThreadRecoveryState(
            threadId = threadId,
            provider = thread.provider,
            fallbackReason = thread.effectiveInterruptedReason,
        )).copy(
            provider = thread.provider,
            fallbackReason = thread.effectiveInterruptedReason,
            loading = true,
            dismissed = false,
            dismissedMarker = null,
            error = null,
        )
        recoveryStates[threadId] = loadingState
        val encodedId = encodedPathSegment(threadId)
        recoveryJobs[threadId] = viewModelScope.launch {
            try {
                val reply = requestPairedHttpsJson(
                    paired = paired,
                    method = "GET",
                    path = "/api/remote/threads/$encodedId/recovery",
                    connectTimeoutMs = 15_000,
                    readTimeoutMs = 30_000,
                )
                if (!isActive) return@launch
                if (!paired.samePairing(device)) {
                    recoveryStates.remove(threadId)
                    return@launch
                }
                if (reply.error == "https_required") {
                    recoveryStates[threadId] = loadingState.copy(
                        loading = false,
                        error = text(R.string.recovery_requires_https),
                    )
                    return@launch
                }
                if (reply.error != null || reply.json == null) {
                    val err = reply.error?.let { code ->
                        if (code.startsWith("http_")) text(R.string.recovery_load_failed)
                        else RecoveryRules.errorResId(code)?.let(::text) ?: code
                    } ?: text(R.string.recovery_load_failed)
                    recoveryStates[threadId] = loadingState.copy(loading = false, error = err)
                    return@launch
                }
                val ctx = RecoveryRules.decodeContext(reply.json)
                recoveryStates[threadId] = loadingState.copy(
                    loading = false,
                    context = ctx,
                    loadedMarker = marker,
                    error = null,
                )
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (isActive) {
                    recoveryStates[threadId] = loadingState.copy(
                        loading = false,
                        error = text(R.string.recovery_load_failed),
                    )
                }
            } finally {
                recoveryJobs.remove(threadId, coroutineContext.job)
            }
        }
    }

    /**
     * Explicit 1-click user action (`POST /api/remote/threads/{id}/recover`).
     * NEVER called automatically; strictly gated on `canWrite`. Mints a fresh UUID `commandId`, except to repeat
     * a request whose answer was lost.
     */
    fun recoverThread(threadId: String, customPrompt: String? = null) {
        val ui = state.value
        val allowWrite = session.value.effectiveAllowWrite(ui)
        val canWriteNow = ui.connection.status == "connected" && allowWrite && !commandPending
        val thread = findLiveThread(threadId)?.takeIf { it.isInterrupted } ?: return
        val current = recoveryStates[threadId] ?: ThreadRecoveryState(
            threadId = threadId,
            provider = thread.provider,
            fallbackReason = thread.effectiveInterruptedReason,
        )
        val gatedState = current.copy(allowWrite = allowWrite, offline = ui.connection.status != "connected")
        if (!RecoveryRules.canResume(canWriteNow, gatedState)) {
            if (!allowWrite) {
                recoveryStates[threadId] = current.copy(error = text(R.string.vm_not_allowed))
            }
            return
        }
        val paired = platformPairing() ?: return
        val req = RecoveryRules.buildRecoverRequest(
            customPrompt = customPrompt,
            suggestedPrompt = current.context?.suggestedResumePrompt,
            commandId = RecoveryRules.retryCommandId(current, customPrompt) ?: commandId(),
        )
        recoveryJobs.remove(threadId)?.cancel()
        val executing = current.copy(
            loading = false,
            resuming = true,
            dismissing = false,
            lastCommandId = req.commandId,
            unconfirmedPrompt = null,
            error = null,
        )
        recoveryStates[threadId] = executing
        val marker = RecoveryRules.markerFor(thread)
        val encodedId = encodedPathSegment(threadId)
        val payload = WireJson.encodeToString(ThreadRecoverReq.serializer(), req)
        recoveryJobs[threadId] = viewModelScope.launch {
            try {
                val reply = requestPairedHttpsJson(
                    paired = paired,
                    method = "POST",
                    path = "/api/remote/threads/$encodedId/recover",
                    body = payload,
                )
                if (!isActive) return@launch
                if (!paired.samePairing(device)) {
                    recoveryStates.remove(threadId)
                    return@launch
                }
                if (reply.error == "https_required") {
                    // Nothing was sent, so an earlier lost request is still the one to repeat.
                    recoveryStates[threadId] = executing.copy(
                        resuming = false,
                        lastCommandId = current.lastCommandId,
                        unconfirmedPrompt = current.unconfirmedPrompt,
                        error = text(R.string.recovery_requires_https),
                    )
                    return@launch
                }
                val decoded = reply.json?.let { runCatching { RecoveryRules.decodeRecoverReply(it) }.getOrNull() }
                if (reply.error != null || decoded?.ok == false) {
                    val rawErr = decoded?.error ?: decoded?.message ?: reply.error
                    val lost = RecoveryRules.isUnconfirmed(rawErr)
                    val err = rawErr?.let { code ->
                        if (lost) text(R.string.vm_unconfirmed)
                        else if (code.startsWith("http_")) text(R.string.command_declined)
                        else RecoveryRules.errorResId(code)?.let(::text) ?: code
                    } ?: text(R.string.command_declined)
                    recoveryStates[threadId] = executing.copy(
                        resuming = false, unconfirmedPrompt = req.prompt.takeIf { lost }, error = err,
                    )
                    return@launch
                }
                clearError()
                dismissedProblem = null
                recoveryStates[threadId] = executing.copy(
                    resuming = false,
                    dismissed = true,
                    dismissedMarker = marker,
                    error = null,
                )
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (isActive) {
                    recoveryStates[threadId] = executing.copy(
                        resuming = false,
                        unconfirmedPrompt = req.prompt,
                        error = text(R.string.vm_unconfirmed),
                    )
                }
            } finally {
                recoveryJobs.remove(threadId, coroutineContext.job)
            }
        }
    }

    /**
     * Explicit user dismissal of an interrupted session card (`POST /api/remote/threads/{id}/recovery/dismiss`).
     * Strictly gated on `canWrite`.
     */
    fun dismissThreadRecovery(threadId: String) {
        val ui = state.value
        val allowWrite = session.value.effectiveAllowWrite(ui)
        val canWriteNow = ui.connection.status == "connected" && allowWrite && !commandPending
        val thread = findLiveThread(threadId)?.takeIf { it.isInterrupted } ?: return
        val current = recoveryStates[threadId] ?: ThreadRecoveryState(
            threadId = threadId,
            provider = thread.provider,
            fallbackReason = thread.effectiveInterruptedReason,
        )
        val gatedState = current.copy(allowWrite = allowWrite, offline = ui.connection.status != "connected")
        if (!RecoveryRules.canDismiss(canWriteNow, gatedState)) {
            if (!allowWrite) {
                recoveryStates[threadId] = current.copy(error = text(R.string.vm_not_allowed))
            }
            return
        }
        val paired = platformPairing() ?: return
        recoveryJobs.remove(threadId)?.cancel()
        val executing = current.copy(
            loading = false,
            resuming = false,
            dismissing = true,
            error = null,
        )
        recoveryStates[threadId] = executing
        val marker = RecoveryRules.markerFor(thread)
        val encodedId = encodedPathSegment(threadId)
        recoveryJobs[threadId] = viewModelScope.launch {
            try {
                val reply = requestPairedHttpsJson(
                    paired = paired,
                    method = "POST",
                    path = "/api/remote/threads/$encodedId/recovery/dismiss",
                    body = "{}",
                )
                if (!isActive) return@launch
                if (!paired.samePairing(device)) {
                    recoveryStates.remove(threadId)
                    return@launch
                }
                if (reply.error == "https_required") {
                    recoveryStates[threadId] = executing.copy(
                        dismissing = false,
                        error = text(R.string.recovery_requires_https),
                    )
                    return@launch
                }
                if (reply.error != null) {
                    val err = reply.error.let { code ->
                        if (code.startsWith("http_")) text(R.string.command_declined)
                        else RecoveryRules.errorResId(code)?.let(::text) ?: code
                    }
                    recoveryStates[threadId] = executing.copy(dismissing = false, error = err)
                    return@launch
                }
                clearError()
                dismissedProblem = null
                recoveryStates[threadId] = executing.copy(
                    dismissing = false,
                    dismissed = true,
                    dismissedMarker = marker,
                    error = null,
                )
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (isActive) {
                    recoveryStates[threadId] = executing.copy(
                        dismissing = false,
                        error = text(R.string.vm_unconfirmed),
                    )
                }
            } finally {
                recoveryJobs.remove(threadId, coroutineContext.job)
            }
        }
    }

    private fun requestRelay(loading: RelayHandoffState, path: String, body: String, accept: (JsonObject) -> Unit) {
        val paired = platformPairing() ?: return
        val ui = state.value
        if (!session.value.effectiveAllowWrite(ui) || ui.connection.status != "connected") return
        relayJob?.cancel()
        relay = loading
        relayJob = viewModelScope.launch {
            try {
                val reply = requestPairedHttpsJson(
                    paired = paired,
                    method = "POST",
                    path = path,
                    body = body,
                )
                if (!isActive) return@launch
                if (!paired.samePairing(device)) {
                    relay = null
                    return@launch
                }
                if (reply.error == "https_required") {
                    relay = loading.copy(executing = false, error = text(R.string.relay_requires_https))
                    return@launch
                }
                if (reply.error != null || reply.json == null) {
                    val formatted = reply.error?.let { code ->
                        if (code.startsWith("http_")) text(R.string.command_declined)
                        else RecoveryRules.errorResId(code)?.let(::text) ?: code
                    }
                    val stale = loading.executing && RelayHandoffState.isStalePreview(reply.error)
                    val lost = loading.executing && RecoveryRules.isUnconfirmed(reply.error)
                    relay = loading.copy(
                        executing = false, previewStale = stale, unconfirmed = loading.unconfirmed || lost,
                        // The Mac drops a preview once it has launched, so after a lost answer this likely means it did.
                        error = if (lost || (stale && loading.unconfirmed)) text(R.string.relay_unconfirmed)
                            else formatted ?: text(R.string.command_declined),
                    )
                } else accept(reply.json)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                if (isActive) relay = loading.copy(executing = false, unconfirmed = loading.unconfirmed || loading.executing,
                    error = text(if (loading.executing) R.string.relay_unconfirmed else R.string.relay_load_failed))
            }
        }
    }

    private fun currentLang(): String = if (Locale.getDefault().language == "ko") "ko" else "en"

    private fun scheduleQuotasAutoRefresh(followUpAfterResetSync: Boolean = false) {
        quotasAutoRefreshJob?.cancel()
        if (!foreground) {
            lastQuotasFetchedAtMs = 0L
            return
        }
        quotasAutoRefreshJob = viewModelScope.launch {
            delay(300)
            loadQuotas(force = true)
            if (followUpAfterResetSync) {
                delay(3500)
                loadQuotas(force = true)
            }
        }
    }

    fun onQuotasTabVisible() {
        val stale = System.currentTimeMillis() - lastQuotasFetchedAtMs > 30_000L
        if (quotasState.value.quotas == null || stale) {
            loadQuotas(force = true)
        }
    }

    /** Reschedules the phone's own alarms. Keep it out of `quotasState.update` lambdas, which may run more than once. */
    private fun syncBankedResetReminders(quotas: RemoteQuotas?): Long? {
        BankedResetReminderScheduler.syncFromQuotas(nocapApp, quotas, nocapApp.alertNotifier.settings)
        return BankedResetReminderScheduler.nextScheduledReminderAtMs(nocapApp)
    }

    fun loadQuotas(force: Boolean = false, rangeOverride: String? = null) {
        val paired = restPairing() ?: return
        val gen = quotaGeneration
        val revision = notificationsRevision
        val startedWith = quotasState.value.quotas?.generatedAt
        val targetRange = rangeOverride ?: quotasState.value.range
        if (!force && quotasFetchJob?.isActive == true) return
        quotasFetchJob?.cancel()
        quotasState.update {
            it.copy(loading = it.quotas == null || targetRange != it.range, range = targetRange, error = null)
        }
        quotasFetchJob = viewModelScope.launch {
            val reply = try {
                val lang = currentLang()
                withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<QuotasReply>(
                        NativeCore.nativeFetchQuotas(paired.endpoint, paired.bearerToken, lang, targetRange)
                    )
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: UnsatisfiedLinkError) {
                QuotasReply(error = text(R.string.vm_state_unreadable))
            } catch (_: Exception) {
                QuotasReply(error = text(R.string.vm_state_unreadable))
            }
            if (!isActive || gen != quotaGeneration || targetRange != quotasState.value.range) return@launch
            if (reply.ok && reply.quotas != null) {
                if (!QuotasFormatting.acceptsSnapshot(quotasState.value.quotas, reply.quotas, startedWith)) {
                    quotasState.update { it.copy(loading = false, range = it.quotas?.range ?: confirmedQuotasRange) }
                    return@launch
                }
                confirmedQuotasRange = targetRange
                if (foreground) lastQuotasFetchedAtMs = System.currentTimeMillis()
                val nextReminderAt = syncBankedResetReminders(reply.quotas)
                quotasState.update {
                    it.copy(
                        loading = false,
                        quotas = it.mergeQuotas(reply.quotas, revision),
                        nextBankedResetReminderAtMs = nextReminderAt,
                        error = null,
                    )
                }
            } else {
                lastQuotasFetchedAtMs = 0L
                val error = reply.error?.takeIf(String::isNotBlank) ?: text(R.string.vm_state_unreadable)
                quotasState.update { it.copy(loading = false, range = it.quotas?.range ?: confirmedQuotasRange, error = error) }
            }
        }
    }

    // A snapshot started before the toggle was acknowledged may arrive after the switch is enabled again.
    private fun QuotasUiState.mergeQuotas(fetched: RemoteQuotas, revision: Long): RemoteQuotas {
        val current = quotas?.notificationsEnabled
        return if (current != null && (togglingNotifications || revision != notificationsRevision)) {
            fetched.copy(notificationsEnabled = current)
        } else fetched
    }

    private fun runQuotaMutation(
        switching: Boolean = false,
        setBusy: QuotasUiState.(Boolean) -> QuotasUiState,
        action: (PairingRecord, String, String) -> String,
    ) {
        val paired = restPairing() ?: return
        val generation = quotaGeneration
        val revision = notificationsRevision
        val startedWith = quotasState.value.quotas?.generatedAt
        val range = quotasState.value.range
        val lang = currentLang()
        quotasState.update { it.setBusy(true).copy(error = null) }
        viewModelScope.launch {
            val reply = try {
                withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<RemoteActionReply>(action(paired, lang, range))
                }
            } catch (cancel: CancellationException) {
                if (generation == quotaGeneration) quotasState.update { it.setBusy(false) }
                throw cancel
            } catch (_: UnsatisfiedLinkError) {
                RemoteActionReply(error = text(R.string.vm_state_unreadable))
            } catch (_: Exception) {
                RemoteActionReply(error = text(R.string.vm_state_unreadable))
            }
            if (generation != quotaGeneration) return@launch

            val updated = reply.quotas?.takeIf {
                reply.ok && range == quotasState.value.range && QuotasFormatting.acceptsSnapshot(quotasState.value.quotas, it, startedWith)
            }
            val notice = if (switching) switchNotice(reply) else null
            val error = if (reply.ok || notice != null) null else reply.error ?: reply.message ?: text(R.string.command_declined)
            if (foreground && updated != null) lastQuotasFetchedAtMs = System.currentTimeMillis()
            val nextReminderAt = updated?.let(::syncBankedResetReminders)
            quotasState.update { cur ->
                cur.setBusy(false).copy(
                    quotas = updated?.let { cur.mergeQuotas(it, revision) } ?: cur.quotas,
                    nextBankedResetReminderAtMs = if (updated != null) nextReminderAt else cur.nextBankedResetReminderAtMs,
                    error = error,
                    switchNotice = notice ?: cur.switchNotice,
                )
            }
            if (updated == null && (switching || reply.ok)) loadQuotas(force = true)
            if (notice != null) {
                delay(8_000)
                if (generation == quotaGeneration) quotasState.update { if (it.switchNotice == notice) it.copy(switchNotice = null) else it }
            }
        }
    }

    fun refreshAllQuotas() {
        if (!sessionState.value.effectiveAllowWrite(state.value)) {
            loadQuotas(force = true)
            return
        }
        if (quotasState.value.refreshingAll) return
        runQuotaMutation(setBusy = { busy -> copy(refreshingAll = busy) }) { paired, lang, range ->
            NativeCore.nativeRefreshQuotas(paired.endpoint, paired.bearerToken, "", lang, range)
        }
    }

    fun refreshAccountQuota(accountId: String) {
        if (!sessionState.value.effectiveAllowWrite(state.value)) {
            loadQuotas(force = true)
            return
        }
        if (accountId.isBlank() || accountId in quotasState.value.refreshingAccountIds) return
        runQuotaMutation(setBusy = { busy ->
            copy(refreshingAccountIds = if (busy) refreshingAccountIds + accountId else refreshingAccountIds - accountId)
        }) { paired, lang, range ->
            NativeCore.nativeRefreshQuotas(paired.endpoint, paired.bearerToken, accountId, lang, range)
        }
    }

    fun start5hTimer(accountId: String, windowId: String) {
        if (quotasState.value.starting5hKey != null) return
        runQuotaMutation(setBusy = { busy ->
            copy(starting5hKey = if (busy) "$accountId:$windowId" else null)
        }) { paired, lang, range ->
            NativeCore.nativeStart5h(paired.endpoint, paired.bearerToken, accountId, windowId, lang, range)
        }
    }

    fun activateRemoteAccount(provider: Provider, accountId: String) {
        if (quotasState.value.activatingAccountId != null) return
        runQuotaMutation(switching = true, setBusy = { busy ->
            copy(activatingAccountId = if (busy) accountId else null)
        }) { paired, _, _ ->
            NativeCore.nativeActivateAccount(paired.endpoint, paired.bearerToken, provider.wireName, accountId)
        }
    }

    fun changeQuotasRange(newRange: String) {
        val ui = quotasState.value
        if (newRange == ui.range && ui.quotas != null && ui.error == null) return
        loadQuotas(force = true, rangeOverride = newRange)
    }

    fun toggleQuotasPrivacy() {
        val next = !quotasState.value.privacy
        alertPrefs.edit().putBoolean("quotasPrivacy", next).apply()
        if (next) BankedResetReminderScheduler.clearPosted(nocapApp)
        quotasState.update { it.copy(privacy = next) }
    }

    fun toggleMacNotifications(enabled: Boolean) {
        val ui = quotasState.value
        if (ui.togglingNotifications) return
        val paired = restPairing() ?: return
        val generation = quotaGeneration
        val previous = ui.quotas ?: return
        fun rollback(error: String?) {
            if (generation != quotaGeneration) return
            quotasState.update { cur ->
                cur.copy(
                    quotas = cur.quotas?.copy(notificationsEnabled = previous.notificationsEnabled),
                    togglingNotifications = false,
                    error = error ?: cur.error,
                )
            }
        }
        quotasState.update { cur ->
            cur.copy(quotas = cur.quotas?.copy(notificationsEnabled = enabled), togglingNotifications = true, error = null)
        }
        viewModelScope.launch {
            try {
                val reply = withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<RemoteActionReply>(
                        NativeCore.nativeToggleRemoteNotifications(paired.endpoint, paired.bearerToken, enabled)
                    )
                }
                if (generation != quotaGeneration) return@launch
                if (reply.ok) {
                    notificationsRevision++
                    quotasState.update { cur ->
                        val quotas = reply.quotas?.takeIf {
                            it.range == cur.range && QuotasFormatting.acceptsSnapshot(cur.quotas, it, previous.generatedAt)
                        } ?: cur.quotas
                        cur.copy(quotas = quotas?.copy(notificationsEnabled = enabled), togglingNotifications = false)
                    }
                    quotasState.value.quotas?.let { merged ->
                        val nextReminderAt = syncBankedResetReminders(merged)
                        quotasState.update { it.copy(nextBankedResetReminderAtMs = nextReminderAt) }
                    }
                } else {
                    rollback(reply.error ?: reply.message ?: text(R.string.command_declined))
                }
            } catch (cancel: CancellationException) {
                rollback(null)
                throw cancel
            } catch (_: UnsatisfiedLinkError) {
                rollback(text(R.string.vm_state_unreadable))
            } catch (_: Exception) {
                rollback(text(R.string.vm_state_unreadable))
            }
        }
    }

    fun updateMobileAlertPrefs(
        notifyDone: Boolean,
        notifyReset: Boolean,
        keepAlive: Boolean,
        notifyBankedReminder: Boolean = nocapApp.alertNotifier.settings.notifyBankedResetReminder,
        reminderMinutes: List<Int> = nocapApp.alertNotifier.settings.bankedResetReminderMinutes,
    ) {
        val previous = nocapApp.alertNotifier.settings
        val normalized = BankedResetReminderRules.normalizeLeadMinutes(reminderMinutes)
        val noIntervals = notifyBankedReminder && normalized.isEmpty()
        // Deselecting the last interval turns reminders off. Turning them back on restores the defaults.
        val effectiveEnabled = notifyBankedReminder && !(noIntervals && previous.notifyBankedResetReminder)
        val effectiveMinutes = if (noIntervals && effectiveEnabled) BankedResetReminderRules.DEFAULT_LEAD_MINUTES else normalized
        val newSettings = MobileAlertSettings(
            notifySessionDone = notifyDone,
            notifyQuotaReset = notifyReset,
            backgroundKeepAlive = keepAlive,
            notifyBankedResetReminder = effectiveEnabled,
            bankedResetReminderMinutes = effectiveMinutes,
        )
        nocapApp.alertNotifier.settings = newSettings
        BankedResetReminderScheduler.rescheduleFromPrefs(nocapApp, newSettings)
        val nextReminderAt = BankedResetReminderScheduler.nextScheduledReminderAtMs(nocapApp)
        quotasState.update {
            it.copy(
                notifySessionDone = notifyDone,
                notifyQuotaReset = notifyReset,
                backgroundKeepAlive = keepAlive,
                notifyBankedResetReminder = effectiveEnabled,
                bankedResetReminderMinutes = effectiveMinutes,
                nextBankedResetReminderAtMs = nextReminderAt,
            )
        }
        runtime.onKeepAliveChanged(keepAlive)
        if (effectiveEnabled && !previous.notifyBankedResetReminder && !hasNotificationPermission(nocapApp)) {
            requestNotificationPermission()
        }
    }

    fun updateBankedResetReminder(
        enabled: Boolean,
        minutes: List<Int> = quotasState.value.bankedResetReminderMinutes,
    ) {
        val current = nocapApp.alertNotifier.settings
        updateMobileAlertPrefs(
            notifyDone = current.notifySessionDone,
            notifyReset = current.notifyQuotaReset,
            keepAlive = current.backgroundKeepAlive,
            notifyBankedReminder = enabled,
            reminderMinutes = minutes,
        )
    }

    // The chip taps read the saved minutes, since the list a chip was composed with can lag behind quick taps.
    fun toggleBankedReminderMinute(minute: Int) {
        val current = nocapApp.alertNotifier.settings.bankedResetReminderMinutes
        updateBankedResetReminder(enabled = true, minutes = if (minute in current) current - minute else current + minute)
    }

    fun addBankedReminderMinute(minute: Int) {
        updateBankedResetReminder(enabled = true, minutes = nocapApp.alertNotifier.settings.bankedResetReminderMinutes + minute)
    }

    fun resetBankedReminderMinutesToDefault() {
        updateBankedResetReminder(
            enabled = true,
            minutes = BankedResetReminderRules.DEFAULT_LEAD_MINUTES,
        )
    }

    /**
     * Posts one sample reminder on the real reminder channel, leaving the scheduled alarms alone.
     * Returns false when Android would not show it, after asking for the permission if that is what is missing.
     */
    @SuppressLint("MissingPermission") // hasNotificationPermission checks it, and runCatching covers a late revocation.
    fun sendTestBankedResetReminder(): Boolean {
        if (!hasNotificationPermission(nocapApp)) {
            requestNotificationPermission()
            return false
        }
        nocapApp.alertNotifier.createChannels()
        val manager = NotificationManagerCompat.from(nocapApp)
        val channel = manager.getNotificationChannel(MobileAlertNotifier.CHANNEL_RESET_REMINDERS)
        // Android drops these silently, so notify() alone would look like a success.
        if (!manager.areNotificationsEnabled() || channel?.importance == NotificationManagerCompat.IMPORTANCE_NONE) return false

        val ui = quotasState.value
        val privacy = ui.privacy
        val nowMs = System.currentTimeMillis()
        val korean = Locale.getDefault().language == "ko"
        val sampleLead = BankedResetReminderRules.normalizeLeadMinutes(ui.bankedResetReminderMinutes).lastOrNull() ?: 15
        val target = BankedResetReminderRules.extractTargets(ui.quotas, nowMs).firstOrNull()?.let { real ->
            // buildNotificationCopy masks only the account. The credit label and skip reason are free text from the Mac.
            real.copy(
                accountLabel = QuotasFormatting.maskLabel(real.accountLabel, privacy),
                creditLabel = if (privacy) "" else real.creditLabel,
                skipReason = if (privacy) null else real.skipReason,
            )
        } ?: BankedResetReminderTarget(
            targetKey = "test/preview",
            providerName = "OpenAI",
            accountLabel = "",
            creditLabel = if (korean) "리셋권" else "Banked reset",
            expiresAtMs = nowMs + (sampleLead + 15) * 60_000L,
            triggerAtMs = nowMs + sampleLead * 60_000L,
            isAutoRedeemArmed = true,
        )
        // Preview the moment the real alarm would fire, so the title counts exactly sampleLead minutes.
        val previewNowMs = target.deadlineAtMs - sampleLead * 60_000L
        val (rawTitle, body) = BankedResetReminderRules.buildNotificationCopy(target, sampleLead, previewNowMs, korean, privacy)
        val title = (if (korean) "[테스트] " else "[Test] ") + rawTitle

        return runCatching {
            val tap = Intent(nocapApp, MainActivity::class.java).apply {
                action = MobileAlertNotifier.ACTION_OPEN_ALERT
                data = Uri.parse("nocap://banked-reset-reminder/test")
                putExtra(MobileAlertNotifier.EXTRA_TARGET_TAB, "quotas")
                addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            }
            val contentIntent = PendingIntent.getActivity(
                nocapApp, 0, tap, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val prefix = if (korean) "[테스트] " else "[Test] "
            val builder = NotificationCompat.Builder(nocapApp, MobileAlertNotifier.CHANNEL_RESET_REMINDERS)
                .setSmallIcon(R.drawable.ic_nocap)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_REMINDER)
                .setVisibility(
                    if (privacy) NotificationCompat.VISIBILITY_PUBLIC else NotificationCompat.VISIBILITY_PRIVATE,
                )
                .setAutoCancel(true)
                .setTimeoutAfter(15 * 60_000L)
                .setContentIntent(contentIntent)
            if (!privacy) {
                val publicTarget = target.copy(creditLabel = "", skipReason = null)
                val (pubRawTitle, pubBody) = BankedResetReminderRules.buildNotificationCopy(
                    publicTarget, sampleLead, previewNowMs, korean, privacy = true,
                )
                val publicNotification = NotificationCompat.Builder(nocapApp, MobileAlertNotifier.CHANNEL_RESET_REMINDERS)
                    .setSmallIcon(R.drawable.ic_nocap)
                    .setContentTitle(prefix + pubRawTitle)
                    .setContentText(pubBody)
                    .setStyle(NotificationCompat.BigTextStyle().bigText(pubBody))
                    .setCategory(NotificationCompat.CATEGORY_REMINDER)
                    .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                    .build()
                builder.setPublicVersion(publicNotification)
            }
            manager.notify(TEST_REMINDER_TAG, TEST_REMINDER_ID, builder.build())
        }.isSuccess
    }

    /** Runs whenever the app returns to the foreground, so changes made in Android Settings and fired alarms show up. */
    fun refreshNotificationPermission() {
        val granted = hasNotificationPermission(nocapApp)
        val settings = nocapApp.alertNotifier.settings
        // Android drops the alarms on Force Stop and when exact alarm access is revoked, so register them again.
        // The vault answers for a pairing that is still being restored.
        if (sessionState.value.paired || runCatching { vault.hasPairing() }.getOrDefault(false)) {
            BankedResetReminderScheduler.rescheduleFromPrefs(nocapApp, settings)
        }
        val nextReminderAt = BankedResetReminderScheduler.nextScheduledReminderAtMs(nocapApp)
        quotasState.update {
            it.copy(
                notificationPermissionGranted = granted,
                notifyBankedResetReminder = settings.notifyBankedResetReminder,
                bankedResetReminderMinutes = settings.bankedResetReminderMinutes,
                nextBankedResetReminderAtMs = nextReminderAt,
            )
        }
    }

    fun onNotificationPermissionChanged(granted: Boolean) {
        quotasState.update { it.copy(notificationPermissionGranted = granted) }
        syncBackgroundService()
        if (granted) NocapConnectionService.updateOngoingNotification(nocapApp, state.value.connection.status)
    }

    fun requestNotificationPermission() {
        onRequestNotificationPermission?.invoke()
    }

    override fun onCleared() {
        clearRecoveryState()
        clearSessionWatches()
        // Uploads end with this view model. The next one offers to try them again.
        cancelUploads()
        requireUpload { it.uploading }
        flushDrafts()
        val last = runtime.screens.closed(this)
        if (last) runtime.updateActiveForegroundThread(null)
        if (nocapApp.onStopBackgroundRequested === stopBgCallback) {
            nocapApp.onStopBackgroundRequested = null
        }
        if (runtime.commandPending === commandPendingProbe) runtime.commandPending = null
        val keepAliveActive = sessionState.value.paired && nocapApp.alertNotifier.settings.backgroundKeepAlive
        if (last && !keepAliveActive) {
            runtime.retireHandle()
        }
        super.onCleared()
    }

    private fun commandId() = UUID.randomUUID().toString()

    private companion object {
        /** Starts the name of a file that is not uploaded yet. */
        const val STAGED = "staged-"
        const val CREATE = "create"
        const val SIDE_CREATE = "side_create"
        const val CLOSE = "close"
        const val KEY_LINK = "link_thread"
        const val KEY_LINK_APPROVAL = "link_approval"
        const val KEY_REVIEW = "review_thread"
        const val KEY_REVIEW_APPROVAL = "review_approval"
        const val KEY_SELECTED = "selected_thread"
        const val KEY_LEFT = "left"
        const val KEY_LEFT_AT = "at"
        const val KEY_HOME = "home"
        const val KEY_HOME_TAB = "home_tab"
        const val KEY_HOME_TAB_VERSION = "home_tab_version"
        const val SNAPSHOT_TIMEOUT_MS = 10_000L
        const val FALLBACK_CONNECT_TIMEOUT_MS = 8_000
        const val DRAFT_FLUSH_MS = 500L
        const val SEARCH_CACHE_TTL_MS = 15_000L
        // Kept outside the "banked_reset_reminder/" tags, which BankedResetReminderScheduler cancels.
        const val TEST_REMINDER_TAG = "banked_reset_reminder_test"
        const val TEST_REMINDER_ID = 1002
    }
}

private fun hasNotificationPermission(context: Context): Boolean =
    Build.VERSION.SDK_INT < 33 || ContextCompat.checkSelfPermission(
        context, Manifest.permission.POST_NOTIFICATIONS,
    ) == PackageManager.PERMISSION_GRANTED

/**
 * Resolves a paired REST base URL using [PairingUriParser.validEndpointOrNull], permitting
 * `https://` endpoints as well as validated Tailscale (`http://100.64.0.0/10`), loopback, and
 * emulator private transports while rejecting any unencrypted non-private HTTP URL.
 */
internal fun resolvePairedRestBase(endpoint: String?): String? =
    PairingUriParser.validEndpointOrNull(endpoint)

/** Whether Android lets this app's own HTTP stack open [endpoint]: always over TLS, otherwise as the network security config says. */
private fun platformMayReach(endpoint: String): Boolean {
    val url = URL(endpoint)
    return url.protocol.equals("https", ignoreCase = true) ||
        NetworkSecurityPolicy.getInstance().isCleartextTrafficPermitted(url.host)
}

/** The provider's name on the wire, as the Mac's routes expect it. */
internal val Provider.wireName: String
    get() = when (this) {
        Provider.Codex -> "codex"
        Provider.Claude -> "claude"
        Provider.Antigravity -> "antigravity"
    }
