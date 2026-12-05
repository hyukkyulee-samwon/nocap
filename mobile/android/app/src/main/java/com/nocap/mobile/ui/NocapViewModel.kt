package com.nocap.mobile.ui

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import androidx.annotation.StringRes
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.viewModelScope
import com.nocap.mobile.R
import com.nocap.mobile.core.*
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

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
    /** Live threads that finished a turn while the user was elsewhere. Opening one clears it. */
    val unreadDoneIds: Set<String> = emptySet(),
    /** The inbox is on screen. True at launch; opening a chat or a transcript clears it, Back restores it. */
    val homeVisible: Boolean = true,
) {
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

internal data class TrackedCommand(
    val id: String, val message: WsClientMsg, val ack: CommandAckState? = null, val uncertain: Boolean = false,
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

internal fun HarnessThreadSummary.branchMessage(id: String, question: String? = null) =
    WsClientMsg.CreateThread(id, provider, cwd, settings = settings, initialPrompt = question,
        continueFrom = ContinueFrom(provider, threadId))

/** The live thread already running [recent], if any: reopening it would be refused as `thread_already_open`. */
internal fun List<HarnessThreadSummary>.liveThreadFor(recent: RemoteRecentSession): HarnessThreadSummary? {
    val provider = recent.providerKind ?: return null
    return liveThreadFor(provider, recent.resumeId) ?: liveThreadFor(provider, recent.id)
}

internal fun List<HarnessThreadSummary>.liveThreadFor(provider: Provider, sessionId: String): HarnessThreadSummary? =
    if (sessionId.isBlank()) null
    else firstOrNull { it.provider == provider && (it.nativeResumeId == sessionId || it.threadId == sessionId) }

internal val RemoteRecentSession.rowKey get() = "$provider:$id"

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
    private val createNavigation = CreateNavigation()
    private var readPositions: SharedPreferences? = null
    private var foreground = false
    internal var review by mutableStateOf(saved.get<String>(KEY_REVIEW)?.let { ThreadLink(it, saved[KEY_REVIEW_APPROVAL]) })
        private set
    internal var linkVersion by mutableStateOf(0)
        private set
    private val vault = KeystoreVault(application)
    // The pairing in use, kept so a reconnect or a transcript fetch does not depend on the Keystore answering again.
    private var device: PairingRecord? = null
    private val mutableState = MutableStateFlow(MobileUiState())
    val state = mutableState.asStateFlow()
    // The inbox comes first. Only a chat left open before process death is reopened in its place.
    private val sessionState = MutableStateFlow(SessionUi(homeVisible = saved.get<Boolean>(KEY_HOME) != false))
    val session = sessionState.asStateFlow()

    // JNI dispatch only signals. A single collector drains the latest full
    // snapshot, so heavy parsing cannot reorder or back up streaming deltas.
    private val wakes = Channel<Long>(Channel.CONFLATED)
    private fun createHandle() = NativeCore.nativeCreate { id, _ -> wakes.trySend(id) }
    private var handle = createHandle()
    // Native state exposes only its last ack. Keep one mutation in flight and
    // retain its result for the originating form across navigation and rotation.
    private val commands = mutableStateMapOf<String, TrackedCommand>()
    private var activeOwner by mutableStateOf<String?>(null)
    private var ackTimeout: Job? = null
    internal val commandPending get() = activeOwner != null
    internal var sideChat by mutableStateOf<SideChatSession?>(null)
        private set
    internal var submittedApproval by mutableStateOf<ApprovalRequest?>(null)
        private set
    // The banner text the user closed. The Mac can keep reporting the same
    // failure in its state, so the dismissal is remembered until something new happens.
    internal var dismissedProblem by mutableStateOf<String?>(null)
        private set
    private var nativeSignals = true
    private var networkSignal: Job? = null
    private var previewJob: Job? = null
    /** The inbox is on screen, so a reconnect must not pull the user into a chat. */
    private val home get() = sessionState.value.homeVisible
    /** Row key of the Mac session the last resume was sent for; its row shows the progress or the refusal. */
    internal var resumeTarget by mutableStateOf<String?>(null)
        private set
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

    init {
        viewModelScope.launch {
            for (id in wakes) {
                if (id != handle || id == 0L) continue
                val next = try {
                    withContext(Dispatchers.Default) {
                        WireJson.decodeFromString<MobileUiState>(NativeCore.nativeDrainState(id))
                    }
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Exception) {
                    if (id == handle) report(text(R.string.vm_state_unreadable))
                    continue
                }
                if (id != handle) continue
                val previous = mutableState.value
                mutableState.value = next
                // Survives process death, so the app reopens on the chat the user left.
                val side = sideChat
                if (side != null && side.returning && next.selectedThreadId == side.parent.threadId &&
                    next.activeSnapshot?.thread?.threadId == side.parent.threadId) sideChat = null
                (sideChat?.parent?.threadId ?: next.selectedThreadId)?.let { if (saved.get<String>(KEY_SELECTED) != it) saved[KEY_SELECTED] = it }
                val ack = next.lastCommandAck
                val connected = next.connection.status == "connected"
                if (next.lastError != previous.lastError || ack != previous.lastCommandAck) dismissedProblem = null
                if (connected) trackUnread(previous, next)
                if (next.connection.status == "auth_revoked") {
                    cancelNavigation()
                    closeSessionPreview()
                    markHome(true)
                }
                if (ack != null && ack != previous.lastCommandAck) {
                    val message = acknowledge(ack)
                    if (message is WsClientMsg.CreateThread && createNavigation.consume(ack) && connected && previous.epoch == next.epoch) {
                        if (ack.ok && ack.threadId != null) {
                            selectThread(ack.threadId)
                            continue
                        }
                        // The chat went live between the tap and the Mac's answer: open it instead of refusing.
                        val open = message.resumeId?.takeIf { ack.error == "thread_already_open" }
                            ?.let { next.threads.liveThreadFor(message.provider, it) }
                        if (open != null) {
                            resumeTarget = null
                            dismissError(ack.error)
                            selectThread(open.threadId)
                            continue
                        }
                    }
                    if (message is WsClientMsg.CreateThread && connected && previous.epoch == next.epoch) {
                        val created = sideChat?.created(ack, next.activeSnapshot)
                        if (created != null && ack.threadId != null) {
                            sideChat = created
                            displayThread(ack.threadId)
                            continue
                        }
                    }
                }
                if (!connected || previous.epoch != next.epoch) markUnconfirmed()
                // Land on a chat once per connection: the one the user left, else the first. After that the
                // selection is the user's, so the start screen stays reachable while chats exist.
                val hello = connected && (previous.connection.status != "connected" || previous.epoch != next.epoch)
                if (followThreadLink(next)) continue
                val sideId = sideChat?.takeUnless { it.returning }?.threadId
                if (connected && sideId != null) {
                    val exists = next.threads.any { it.threadId == sideId }
                    if (!exists && (hello || previous.threads.any { it.threadId == sideId })) {
                        dismissSideChat()
                        continue
                    }
                    if (hello && exists && next.selectedThreadId != sideId) {
                        displayThread(sideId)
                        continue
                    }
                }
                if (hello && !home && session.value.previewSource == null &&
                    next.threads.none { it.threadId == next.selectedThreadId }) {
                    val wanted = sideChat?.takeUnless { it.returning }?.threadId ?: saved.get<String>(KEY_SELECTED)
                    val left = next.threads.find { it.threadId == wanted }
                    // The chat the user left is gone: the inbox is where they choose the next one.
                    if (left != null) NativeCore.nativeSelectThread(id, left.threadId) else markHome(true)
                }
            }
        }
        viewModelScope.launch {
            try {
                val device = loadPairing()
                if (device != null) connect(device)
                if (handle == 0L) report(text(R.string.vm_core_failed))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report(text(R.string.vm_vault_failed))
            } finally {
                sessionState.update { it.copy(ready = true) }
            }
        }
    }

    // A Keystore that is busy right after boot or unlock usually answers a moment later.
    private suspend fun loadPairing(): PairingRecord? {
        repeat(2) {
            try {
                return withContext(Dispatchers.IO) { vault.load() }
            } catch (_: VaultUnavailableException) {
                delay(400)
            }
        }
        return withContext(Dispatchers.IO) { vault.load() }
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

    private fun followThreadLink(next: MobileUiState): Boolean {
        val id = saved.get<String>(KEY_LINK) ?: return false
        if (next.connection.status != "connected") return false
        if (next.threads.none { it.threadId == id }) return false
        if (home || session.value.previewSource != null || next.selectedThreadId != id) displayThread(id)
        val link = ThreadLink(id, saved[KEY_LINK_APPROVAL])
        val snapshot = link.readySnapshot(next) ?: return true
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
    fun onNetworkChanged() {
        // A revoked pairing, a moved Mac address or an outdated app cannot be fixed by retrying.
        if (!session.value.paired || networkSignal?.isActive == true ||
            state.value.connection.status in setOf("auth_revoked", "repair_required", "update_required")) return
        networkSignal = viewModelScope.launch {
            delay(250)
            if (!session.value.paired) return@launch
            // After an error the core's retry loop has exited, so there is nothing left to wake.
            if (state.value.connection.status == "error") reconnect() else signal { NativeCore.nativeNetworkChanged(it) }
        }
    }

    // These entry points are newer than the rest of the JNI surface. A core
    // library built before them has nothing registered, which must not crash the app.
    private inline fun signal(call: (Long) -> Unit) {
        val target = handle
        if (target == 0L || !nativeSignals) return
        try {
            call(target)
        } catch (_: UnsatisfiedLinkError) {
            nativeSignals = false
        }
    }

    private fun connect(device: PairingRecord) {
        check(handle != 0L)
        NativeCore.nativeConnect(handle, device.endpoint, device.bearerToken)
        this.device = device
        readPositions = getApplication<Application>().getSharedPreferences(
            UnreadRules.preferencesName(device.endpoint, device.deviceId), Context.MODE_PRIVATE,
        )
        sessionState.update { it.copy(paired = true, allowWrite = device.allowWrite, allowApprovals = device.allowApprovals) }
    }

    private fun retireHandle() {
        val old = handle
        handle = 0L
        if (old != 0L) NativeCore.nativeDestroy(old)
        ackTimeout?.cancel()
        activeOwner = null
        commands.clear()
        submittedApproval = null
        readPositions = null
        cancelNavigation()
        device = null
        resumeTarget = null
        closeSessionPreview()
        sessionState.update { if (it.unreadDoneIds.isEmpty()) it else it.copy(unreadDoneIds = emptySet()) }
        mutableState.value = MobileUiState()
    }

    fun pairAndConnect(endpoint: String, inviteCode: String, deviceName: String) {
        if (!session.value.ready || session.value.busy) return
        val address = try {
            PairingUriParser.validateEndpoint(endpoint)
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
                val reply = withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<PairReply>(NativeCore.nativePair(address, inviteCode.trim(), deviceName.trim()))
                }
                if (!reply.ok) {
                    report(reply.error ?: text(R.string.vm_pairing_declined))
                    return@launch
                }
                check(!reply.deviceId.isNullOrBlank() && !reply.bearerToken.isNullOrBlank())
                val device = PairingRecord(address, reply.bearerToken, reply.deviceId, reply.allowWrite, reply.allowApprovals)
                withContext(Dispatchers.IO) { vault.save(device) }
                if (session.value.paired) {
                    // A fresh store prevents cached transcripts crossing pairings to the same URL.
                    // The saved selection is kept: re-pairing with the same Mac lands on the same chat.
                    retireHandle()
                    sessionState.update { it.copy(paired = false, allowWrite = false, allowApprovals = false) }
                }
                if (handle == 0L) handle = createHandle()
                check(handle != 0L)
                connect(device)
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

    fun disconnect() = NativeCore.nativeDisconnect(handle)

    fun reconnect() {
        if (!session.value.paired || session.value.busy) return
        sessionState.update { it.copy(busy = true) }
        viewModelScope.launch {
            try {
                val device = this@NocapViewModel.device ?: loadPairing()
                if (device == null) {
                    retireHandle()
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
        disconnect()
        retireHandle()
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
        NativeCore.nativeSelectThread(handle, threadId)
    }

    /** Returns to the inbox, and keeps it across reconnects until a chat is opened. */
    fun showHome() {
        cancelNavigation()
        markHome(true)
        closeSessionPreview()
        NativeCore.nativeSelectThread(handle, "")
    }

    /** [persist] is off for a transcript preview, which cannot be reopened after process death. */
    private fun markHome(value: Boolean, persist: Boolean = true) {
        sessionState.update { if (it.homeVisible == value) it else it.copy(homeVisible = value) }
        if (persist && saved.get<Boolean>(KEY_HOME) != value) saved[KEY_HOME] = value
    }

    private fun forgetNavigation() {
        markHome(true)
        saved.remove<String>(KEY_SELECTED)
    }

    fun setForeground(visible: Boolean) {
        foreground = visible
        if (visible && state.value.connection.status == "connected") trackUnread(state.value, state.value)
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
        finish(owner, command.copy(ack = ack, uncertain = false))
        if (command.uncertain && session.value.error == command.ack?.error) clearError()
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
        finish(owner, pending.copy(ack = CommandAckState(pending.id, false, error), uncertain = true))
        report(error)
    }

    private fun submit(owner: String, build: (String) -> WsClientMsg): Boolean {
        if (commandPending) return false
        val prior = commands[owner]
        val id = if (prior?.uncertain == true && build(prior.id) == prior.message) prior.id else commandId()
        val message = build(id)
        val uiState = state.value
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
            commands[owner] = TrackedCommand(id, message, CommandAckState(id, false, error), uncertain = prior?.id == id)
            report(error)
            return false
        }
        clearError()
        dismissedProblem = null
        commands[owner] = TrackedCommand(id, message)
        activeOwner = owner
        if (owner == CREATE) createNavigation.commandId = id
        ackTimeout = viewModelScope.launch {
            delay(60_000)
            if (commands[owner]?.id == id && activeOwner == owner) markUnconfirmed()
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
     * Opens an archived Mac session. One that is already live is selected as it is, a
     * desktop-only one opens as a read-only transcript, and anything else is resumed
     * as a live thread whose ack selects it like any new thread. False means nothing
     * was opened or sent.
     */
    fun resumeSession(recent: RemoteRecentSession): Boolean {
        val provider = recent.providerKind ?: return false
        state.value.threads.liveThreadFor(recent)?.let {
            selectThread(it.threadId)
            return true
        }
        if (!recent.cliResumable) {
            openSessionPreview(recent)
            return true
        }
        if (commandPending) return false
        val sent = submit(CREATE) { WsClientMsg.CreateThread(it, provider, recent.cwd, resumeId = recent.resumeId) }
        // The row shows the progress, or the refusal, since the drawer covers the banner.
        resumeTarget = recent.rowKey
        return sent
    }

    /**
     * Shows a Mac session's transcript without opening a thread. Used for chats the
     * CLI cannot resume (the Antigravity desktop app's), which can then be continued
     * with [continueInCli].
     */
    fun openSessionPreview(recent: RemoteRecentSession) {
        val provider = recent.providerKind ?: return
        cancelNavigation()
        val paired = device
        previewJob?.cancel()
        sessionState.update { it.copy(previewSource = recent, previewTranscript = null, previewError = null, homeVisible = false) }
        previewJob = viewModelScope.launch {
            val reply = if (paired == null) null else try {
                withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<TranscriptReply>(
                        NativeCore.nativeFetchSessionTranscript(paired.endpoint, paired.bearerToken, provider.wireName, recent.id))
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                null
            } catch (_: UnsatisfiedLinkError) {
                // A core library built before transcript previews; continuing in the CLI still works.
                null
            }
            val transcript = reply?.transcript?.takeIf { reply.ok }
            val problem = if (transcript != null) null else reply?.error?.takeIf { it.isNotBlank() } ?: text(R.string.vm_state_unreadable)
            sessionState.update {
                // Closed, or replaced by another preview, while this one loaded.
                if (it.previewSource != recent) it else it.copy(previewTranscript = transcript, previewError = problem)
            }
        }
    }

    fun closeSessionPreview() {
        previewJob?.cancel()
        sessionState.update {
            if (it.previewSource == null) it else it.copy(previewSource = null, previewTranscript = null, previewError = null)
        }
    }

    /**
     * Starts a fresh CLI thread seeded with the recent turns of [transcript]'s session.
     * Only the ids travel; the Mac builds the context itself. The ack selects the new thread.
     */
    fun continueInCli(transcript: RemoteSessionTranscript): Boolean {
        val sent = submit(CREATE) {
            WsClientMsg.CreateThread(it, transcript.provider, transcript.cwd?.takeIf { cwd -> cwd.isNotBlank() },
                continueFrom = ContinueFrom(transcript.provider, transcript.id))
        }
        if (sent) resumeTarget = null
        return sent
    }

    internal fun forkThread(parent: HarnessThreadSummary) = submit(CREATE) { parent.branchMessage(it) }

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
        val sent = submit(SIDE_CREATE) { side.parent.branchMessage(it, question) }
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

    fun sendTurn(threadId: String, prompt: String, settings: ProviderSettings?) =
        submit("composer:$threadId") { WsClientMsg.SendTurn(it, threadId, prompt, settings) }

    fun steerTurn(threadId: String, expectedTurnId: String, prompt: String): Boolean {
        val state = mutableState.value
        val thread = state.threads.find { it.threadId == threadId } ?: return false
        val supportsSteer = state.capabilities.find { it.provider == thread.provider }?.supportsSteer == true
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

    override fun onCleared() {
        wakes.close()
        retireHandle()
        super.onCleared()
    }

    private fun commandId() = UUID.randomUUID().toString()

    private companion object {
        const val CREATE = "create"
        const val SIDE_CREATE = "side_create"
        const val CLOSE = "close"
        const val KEY_LINK = "link_thread"
        const val KEY_LINK_APPROVAL = "link_approval"
        const val KEY_REVIEW = "review_thread"
        const val KEY_REVIEW_APPROVAL = "review_approval"
        const val KEY_SELECTED = "selected_thread"
        const val KEY_HOME = "home"
    }
}

/** The provider's name on the wire, as the Mac's routes expect it. */
internal val Provider.wireName: String
    get() = when (this) {
        Provider.Codex -> "codex"
        Provider.Claude -> "claude"
        Provider.Antigravity -> "antigravity"
    }
