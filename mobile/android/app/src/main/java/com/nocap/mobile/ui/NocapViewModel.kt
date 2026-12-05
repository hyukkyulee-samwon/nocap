package com.nocap.mobile.ui

import android.app.Application
import androidx.annotation.StringRes
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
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

class NocapViewModel(application: Application) : AndroidViewModel(application) {
    private val vault = KeystoreVault(application)
    private val mutableState = MutableStateFlow(MobileUiState())
    val state = mutableState.asStateFlow()
    private val sessionState = MutableStateFlow(SessionUi())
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
    internal var submittedApproval by mutableStateOf<ApprovalRequest?>(null)
        private set
    // The banner text the user closed. The Mac can keep reporting the same
    // failure in its state, so the dismissal is remembered until something new happens.
    internal var dismissedProblem by mutableStateOf<String?>(null)
        private set
    private var nativeSignals = true
    private var networkSignal: Job? = null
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
                val ack = next.lastCommandAck
                if (next.lastError != previous.lastError || ack != previous.lastCommandAck) dismissedProblem = null
                if (ack != null && ack != previous.lastCommandAck) {
                    val message = acknowledge(ack)
                    if (ack.ok && message is WsClientMsg.CreateThread && ack.threadId != null &&
                        next.connection.status == "connected" && previous.epoch == next.epoch) {
                        selectThread(ack.threadId)
                        continue
                    }
                }
                if (next.connection.status != "connected" || previous.epoch != next.epoch) {
                    markUnconfirmed()
                }
                val hello = previous.connection.status != "connected" || previous.epoch != next.epoch
                if (next.connection.status == "connected" &&
                    (next.selectedThreadId == null || (hello && next.threads.none { it.threadId == next.selectedThreadId }))) {
                    val first = next.threads.firstOrNull()?.threadId
                    if (next.selectedThreadId != first) selectThread(first.orEmpty())
                }
            }
        }
        viewModelScope.launch {
            try {
                val device = withContext(Dispatchers.IO) { vault.load() }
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
        clearError()
        signal { NativeCore.nativeDismissError(it) }
    }

    /**
     * Tells the core the network changed or the app returned to the foreground,
     * so it reconnects now instead of waiting out a backoff sleep. Bursts (a
     * lost/available pair during a Wi-Fi to cellular handoff) collapse into one.
     */
    fun onNetworkChanged() {
        // A revoked pairing or an outdated app cannot be fixed by retrying.
        if (!session.value.paired || networkSignal?.isActive == true ||
            state.value.connection.status in setOf("auth_revoked", "update_required")) return
        networkSignal = viewModelScope.launch {
            delay(250)
            if (session.value.paired) signal { NativeCore.nativeNetworkChanged(it) }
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
                val device = withContext(Dispatchers.IO) { vault.load() }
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

    fun selectThread(threadId: String) = NativeCore.nativeSelectThread(handle, threadId)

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
        ackTimeout = viewModelScope.launch {
            delay(60_000)
            if (commands[owner]?.id == id && activeOwner == owner) markUnconfirmed()
        }
        return true
    }

    fun createThread(provider: Provider, cwd: String?, settings: ProviderSettings, initialPrompt: String?) =
        submit("create") { WsClientMsg.CreateThread(it, provider, cwd, settings = settings, initialPrompt = initialPrompt) }

    /** Reopens an archived Mac session as a live thread; the ack selects it like any new thread. */
    fun resumeSession(recent: RemoteRecentSession): Boolean {
        val provider = recent.providerKind ?: return false
        return submit("create") { WsClientMsg.CreateThread(it, provider, recent.cwd, resumeId = recent.resumeId) }
    }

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
        submittedApproval = request
        submit("approval") {
            WsClientMsg.ResolveApproval(it, request.approvalId, ApprovalResolution(decision, answers, revision = request.revision))
        }
    }

    internal fun closeApproval() {
        submittedApproval = null
        commands["approval"]?.takeUnless { it.uncertain }?.let { consumeCommand("approval", it.id) }
    }

    override fun onCleared() {
        wakes.close()
        retireHandle()
        super.onCleared()
    }

    private fun commandId() = UUID.randomUUID().toString()
}
