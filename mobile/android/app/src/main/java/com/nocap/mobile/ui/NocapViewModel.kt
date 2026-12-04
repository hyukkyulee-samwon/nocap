package com.nocap.mobile.ui

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.nocap.mobile.core.*
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.Dispatchers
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
    val openPairing: Boolean = false,
    val invite: PairingInvite? = null,
    val error: String? = null,
)

@Serializable
private class PairReply(
    val ok: Boolean,
    val error: String? = null,
    @SerialName("device_id") val deviceId: String? = null,
    @SerialName("bearer_token") val bearerToken: String? = null,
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
    private var pendingCreate: String? = null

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
                    if (id == handle) report("Could not read the studio state from the Mac.")
                    continue
                }
                if (id != handle) continue
                mutableState.value = next
                val ack = next.lastCommandAck
                if (ack != null && ack.commandId == pendingCreate) {
                    pendingCreate = null
                    if (ack.ok && ack.threadId != null) selectThread(ack.threadId)
                } else if (next.selectedThreadId == null && next.threads.isNotEmpty()) {
                    selectThread(next.threads.first().threadId)
                }
            }
        }
        viewModelScope.launch {
            try {
                val device = withContext(Dispatchers.IO) { vault.load() }
                if (device != null) connect(device)
                if (handle == 0L) report("Could not start the mobile core. Reopen the app to retry.")
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report("Could not open the device vault. Pair this device again.")
            } finally {
                sessionState.update { it.copy(ready = true) }
            }
        }
    }

    fun openInvite(link: String) {
        val invite = try {
            PairingUriParser.parse(link)
        } catch (error: IllegalArgumentException) {
            sessionState.update { it.copy(openPairing = true, invite = null, error = error.message) }
            return
        }
        sessionState.update { it.copy(openPairing = true, invite = invite, error = null) }
    }

    fun closeInvite() = sessionState.update { it.copy(invite = null, openPairing = false, error = null) }
    fun clearError() = sessionState.update { it.copy(error = null) }
    private fun report(message: String) = sessionState.update { it.copy(error = message) }

    private fun connect(device: PairedDevice) {
        check(handle != 0L)
        NativeCore.nativeConnect(handle, device.endpoint, device.bearerToken)
        sessionState.update { it.copy(paired = true) }
    }

    private fun retireHandle() {
        val old = handle
        handle = 0L
        if (old != 0L) NativeCore.nativeDestroy(old)
        pendingCreate = null
        mutableState.value = MobileUiState()
    }

    fun pairAndConnect(endpoint: String, inviteCode: String, deviceName: String) {
        if (!session.value.ready || session.value.busy) return
        val address = try {
            PairingUriParser.validateEndpoint(endpoint)
        } catch (error: IllegalArgumentException) {
            report(error.message ?: "Invalid Mac endpoint")
            return
        }
        if (inviteCode.isBlank() || deviceName.isBlank()) {
            report("Enter the pairing code and a device name.")
            return
        }
        sessionState.update { it.copy(busy = true, error = null) }
        viewModelScope.launch {
            try {
                val reply = withContext(Dispatchers.IO) {
                    WireJson.decodeFromString<PairReply>(NativeCore.nativePair(address, inviteCode.trim(), deviceName.trim()))
                }
                if (!reply.ok) {
                    report(reply.error ?: "The Mac declined pairing.")
                    return@launch
                }
                check(!reply.deviceId.isNullOrBlank() && !reply.bearerToken.isNullOrBlank())
                val device = PairedDevice(address, reply.bearerToken, reply.deviceId)
                if (session.value.paired) {
                    // A fresh store prevents cached transcripts crossing pairings to the same URL.
                    retireHandle()
                    sessionState.update { it.copy(paired = false) }
                }
                if (handle == 0L) handle = createHandle()
                check(handle != 0L)
                withContext(Dispatchers.IO) { vault.save(device) }
                connect(device)
                closeInvite()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report("Could not finish secure pairing. Request a fresh code and try again.")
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
                    sessionState.update { it.copy(paired = false) }
                    report("Pair this device again to reconnect.")
                } else connect(device)
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                report("Could not reconnect using the device vault.")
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
                report("Device vault removal failed. Check device storage before pairing again.")
            } finally {
                sessionState.update { it.copy(busy = false) }
            }
        }
    }

    fun selectThread(threadId: String) = NativeCore.nativeSelectThread(handle, threadId)

    private fun submit(command: WsClientMsg): Boolean {
        val accepted = NativeCore.nativeSendCommand(handle, command.toWireJson())
        if (!accepted) report("The command could not be queued. Check the connection and retry.")
        return accepted
    }

    fun createThread(provider: Provider, cwd: String?, settings: ProviderSettings, initialPrompt: String?): Boolean {
        val id = commandId()
        return submit(WsClientMsg.CreateThread(id, provider, cwd, settings = settings, initialPrompt = initialPrompt))
            .also { if (it) pendingCreate = id }
    }

    fun sendTurn(threadId: String, prompt: String, settings: ProviderSettings?) =
        submit(WsClientMsg.SendTurn(commandId(), threadId, prompt, settings))

    fun steerTurn(threadId: String, expectedTurnId: String, prompt: String) =
        submit(WsClientMsg.SteerTurn(commandId(), threadId, expectedTurnId, prompt))

    fun interruptTurn(threadId: String, turnId: String?) =
        submit(WsClientMsg.InterruptTurn(commandId(), threadId, turnId))

    fun updateSettings(threadId: String, settings: ProviderSettings) =
        submit(WsClientMsg.UpdateSettings(commandId(), threadId, settings))

    fun resolveApproval(approvalId: String, decision: String, answers: Map<String, List<String>>?, revision: ULong) =
        submit(WsClientMsg.ResolveApproval(commandId(), approvalId, ApprovalResolution(decision, answers, revision = revision)))

    override fun onCleared() {
        wakes.close()
        retireHandle()
        super.onCleared()
    }

    private fun commandId() = UUID.randomUUID().toString()
}
