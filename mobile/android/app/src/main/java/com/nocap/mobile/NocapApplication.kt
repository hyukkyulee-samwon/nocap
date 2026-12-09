package com.nocap.mobile

import android.app.Application
import android.app.KeyguardManager
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.KeystoreVault
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.NativeCore
import com.nocap.mobile.core.PairingRecord
import com.nocap.mobile.core.VaultUnavailableException
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.NetworkRecovery
import com.nocap.mobile.ui.networkRecovery
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Process-scoped native connection owner so an active foreground notification service
 * continues receiving real-time completion, approval, and quota-reset events even if
 * [MainActivity] and its [androidx.lifecycle.ViewModel] are reclaimed while the screen is locked.
 */
internal class ProcessCoreRuntime(private val app: NocapApplication) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val wakes = Channel<Long>(Channel.CONFLATED)
    private val mutableState = MutableStateFlow(MobileUiState())
    val state = mutableState.asStateFlow()

    private val mutableUnreadable = MutableSharedFlow<Long>(extraBufferCapacity = 1)
    val unreadable = mutableUnreadable.asSharedFlow()

    var handle: Long = 0L
        private set
    var device: PairingRecord? = null
        private set
    var manualDisconnect: Boolean = false
        private set

    private var nativeSignals = true
    private var networkSignal: Job? = null
    private var activeForegroundThreadKey: String? = null

    init {
        scope.launch {
            for (id in wakes) {
                if (id != handle || id == 0L) continue
                val next = try {
                    withContext(Dispatchers.Default) {
                        WireJson.decodeFromString<MobileUiState>(NativeCore.nativeDrainState(id))
                    }
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Exception) {
                    if (id == handle) mutableUnreadable.tryEmit(id)
                    continue
                }
                if (id != handle) continue
                mutableState.value = next
                val paired = device
                if (paired != null) {
                    val keyguardLocked = app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == true
                    val visibleThread = if (keyguardLocked) null else activeForegroundThreadKey
                    app.alertNotifier.drain(
                        endpoint = paired.endpoint,
                        deviceId = paired.deviceId,
                        alertHead = next.alertHead,
                        recentAlerts = next.recentAlerts,
                        activeVisibleThreadKey = visibleThread,
                    )
                    val keepService = next.connection.status != "auth_revoked" &&
                        next.connection.status != "update_required" && !manualDisconnect
                    NocapConnectionService.syncServiceState(app, keepService, app.alertNotifier.settings)
                }
            }
        }
    }

    fun ensureHandle(): Long {
        if (handle == 0L) {
            handle = NativeCore.nativeCreate { id, _ -> wakes.trySend(id) }
        }
        return handle
    }

    fun updateActiveForegroundThread(epochAndThreadId: String?) {
        activeForegroundThreadKey = epochAndThreadId
    }

    fun connect(record: PairingRecord) {
        val target = ensureHandle()
        check(target != 0L)
        val alreadySameAndLive = device == record &&
            mutableState.value.endpoint == record.endpoint &&
            mutableState.value.connection.status in setOf("connected", "connecting", "reconnecting")
        device = record
        manualDisconnect = false
        if (!alreadySameAndLive) {
            NativeCore.nativeConnect(target, record.endpoint, record.bearerToken)
            mutableState.update { it.copy(endpoint = record.endpoint, connection = ConnectionStatus(status = "connecting")) }
        }
        NocapConnectionService.syncServiceState(app, true, app.alertNotifier.settings)
    }

    fun disconnect() {
        manualDisconnect = true
        if (handle != 0L) NativeCore.nativeDisconnect(handle)
        NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
    }

    fun retireHandle() {
        networkSignal?.cancel()
        networkSignal = null
        val old = handle
        handle = 0L
        if (old != 0L) NativeCore.nativeDestroy(old)
        device = null
        manualDisconnect = false
        activeForegroundThreadKey = null
        mutableState.value = MobileUiState()
        NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
    }

    fun signal(call: (Long) -> Unit) {
        val target = handle
        if (target == 0L || !nativeSignals) return
        try {
            call(target)
        } catch (_: UnsatisfiedLinkError) {
            nativeSignals = false
        }
    }

    fun onNetworkChanged() {
        val paired = device ?: return
        if (networkSignal?.isActive == true ||
            networkRecovery(mutableState.value.connection.status, manualDisconnect) == NetworkRecovery.Ignore
        ) return
        networkSignal = scope.launch {
            delay(250)
            val current = device ?: return@launch
            if (current != paired) return@launch
            when (networkRecovery(mutableState.value.connection.status, manualDisconnect)) {
                NetworkRecovery.Ignore -> Unit
                NetworkRecovery.Restart -> {
                    val target = ensureHandle()
                    if (target != 0L) {
                        NativeCore.nativeConnect(target, current.endpoint, current.bearerToken)
                        mutableState.update {
                            it.copy(endpoint = current.endpoint, connection = ConnectionStatus(status = "connecting"))
                        }
                    }
                }
                NetworkRecovery.Wake -> signal { NativeCore.nativeNetworkChanged(it) }
            }
        }
    }

    fun ensureConnectedFromVaultIfNeeded() {
        if (device != null || manualDisconnect) return
        scope.launch {
            val loaded = try {
                val vault = KeystoreVault(app)
                var record: PairingRecord? = null
                var fetched = false
                repeat(2) {
                    if (!fetched) {
                        try {
                            record = withContext(Dispatchers.IO) { vault.load() }
                            fetched = true
                        } catch (_: VaultUnavailableException) {
                            delay(350)
                        }
                    }
                }
                if (fetched) record else withContext(Dispatchers.IO) { vault.load() }
            } catch (_: Exception) {
                null
            }
            if (loaded != null && device == null && !manualDisconnect) {
                connect(loaded)
            }
        }
    }
}

class NocapApplication : Application() {
    val alertNotifier by lazy { MobileAlertNotifier(this) }
    internal val coreRuntime by lazy { ProcessCoreRuntime(this) }

    /** Invoked on the main thread. The owner clears the callback when it stops observing. */
    var onStopBackgroundRequested: (() -> Unit)? = null

    override fun onCreate() {
        super.onCreate()
        alertNotifier.createChannels()
    }
}
