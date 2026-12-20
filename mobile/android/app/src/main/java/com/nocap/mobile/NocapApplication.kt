package com.nocap.mobile

import android.app.Application
import android.app.KeyguardManager
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.KeystoreVault
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.NativeCore
import com.nocap.mobile.core.PairingRecord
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
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal val VAULT_DELAYED_RETRY_BACKOFF_MS = longArrayOf(5_000L, 10_000L, 20_000L, 30_000L)

internal enum class VaultRestoreDisposition {
    Connect,
    StopNoPairing,
    StopUnavailableAfterRetries,
    Ignored,
}

internal fun resolveVaultRestoreDisposition(
    hasActiveDevice: Boolean,
    manualDisconnect: Boolean,
    loaded: PairingRecord?,
    unavailable: Boolean,
): VaultRestoreDisposition {
    if (hasActiveDevice || manualDisconnect) return VaultRestoreDisposition.Ignored
    if (loaded != null) return VaultRestoreDisposition.Connect
    return if (unavailable) {
        VaultRestoreDisposition.StopUnavailableAfterRetries
    } else {
        VaultRestoreDisposition.StopNoPairing
    }
}

/**
 * Process-scoped native connection owner so an active foreground notification service
 * continues receiving real-time completion, approval, and quota-reset events even if
 * [MainActivity] and its [androidx.lifecycle.ViewModel] are reclaimed while the screen is locked.
 */
internal class ProcessCoreRuntime(private val app: NocapApplication) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val vault = KeystoreVault(app)
    private val wakes = Channel<Long>(Channel.CONFLATED)
    private val endpointUpdates = Channel<PairingRecord>(Channel.CONFLATED)
    private val mutableState = MutableStateFlow(MobileUiState())
    val state = mutableState.asStateFlow()
    private val mutableDevice = MutableStateFlow<PairingRecord?>(null)
    val deviceState = mutableDevice.asStateFlow()

    private val mutableUnreadable = MutableSharedFlow<Long>(extraBufferCapacity = 1)
    val unreadable = mutableUnreadable.asSharedFlow()

    var handle: Long = 0L
        private set
    var device: PairingRecord?
        get() = mutableDevice.value
        private set(value) { mutableDevice.value = value }
    var manualDisconnect: Boolean = false
        private set

    private var nativeSignals = true
    private var networkSignal: Job? = null
    private var restoring: Job? = null
    private var vaultUnavailable: Boolean = false
    private var submittedEndpoints = emptySet<String>()
    private var activeForegroundThreadKey: String? = null

    init {
        // Serialize writes without delaying state drains or touching the Keystore on the main thread.
        scope.launch {
            for (record in endpointUpdates) {
                try {
                    vault.updateEndpoints(record)
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Exception) {
                    // A temporary storage failure must not tear down the live connection.
                }
            }
        }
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
                val previous = mutableState.value
                val paired = device
                val proven = next.connection.status == "connected"
                val activeEndpoint = if (proven) next.endpoint else null
                val advertisedChanged = next.advertisedEndpoints != previous.advertisedEndpoints
                val activePromotable = proven && activeEndpoint != null && activeEndpoint != paired?.endpoint
                if (paired != null && (advertisedChanged || activePromotable)) {
                    val updated = paired.withEndpoints(activeEndpoint, next.advertisedEndpoints)
                    if (updated != paired) {
                        device = updated
                        endpointUpdates.trySend(updated)
                    }
                    submittedEndpoints = submittedEndpoints + updated.endpoint
                }
                publish(next)
                if (paired != null) {
                    val keyguardLocked = app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == true
                    val visibleThread = if (keyguardLocked) null else activeForegroundThreadKey
                    app.alertNotifier.drain(
                        endpoint = paired.pairedEndpoint,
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

    private fun publish(next: MobileUiState) {
        val previousStatus = mutableState.value.connection.status
        mutableState.value = next
        val status = next.connection.status
        if (status == previousStatus) return
        NocapConnectionService.updateOngoingNotification(app, status)
        app.alertNotifier.connectionChanged(previousStatus, status)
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
        restoring?.cancel()
        restoring = null
        vaultUnavailable = false
        val target = ensureHandle()
        check(target != 0L)
        val alreadySameAndLive = !manualDisconnect && device == record &&
            mutableState.value.connection.status in setOf("connected", "connecting", "reconnecting")
        device = record
        manualDisconnect = false
        if (alreadySameAndLive) {
            notifyNetworkChanged()
        } else {
            val candidates = record.allEndpoints()
            check(candidates.isNotEmpty())
            submittedEndpoints = candidates.toSet()
            NativeCore.nativeConnect(target, candidates.joinToString("\n"), record.bearerToken)
            publish(mutableState.value.copy(
                endpoint = candidates.first(), advertisedEndpoints = emptyList(),
                connection = ConnectionStatus(status = "connecting"),
            ))
        }
        NocapConnectionService.syncServiceState(app, true, app.alertNotifier.settings)
    }

    fun disconnect() {
        manualDisconnect = true
        restoring?.cancel()
        restoring = null
        vaultUnavailable = false
        if (handle != 0L) NativeCore.nativeDisconnect(handle)
        NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
    }

    fun retireHandle() {
        restoring?.cancel()
        restoring = null
        vaultUnavailable = false
        submittedEndpoints = emptySet()
        networkSignal?.cancel()
        networkSignal = null
        val old = handle
        handle = 0L
        if (old != 0L) NativeCore.nativeDestroy(old)
        device = null
        manualDisconnect = false
        activeForegroundThreadKey = null
        publish(MobileUiState())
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

    private fun notifyNetworkChanged() = signal { NativeCore.nativeNetworkChanged(it) }

    private fun recovery(record: PairingRecord): NetworkRecovery {
        val status = mutableState.value.connection.status
        // A terminal repair status covers the entire candidate list given to the native loop.
        val untested = status == "repair_required" && record.allEndpoints().any { it !in submittedEndpoints }
        return networkRecovery(status, manualDisconnect, untested)
    }

    fun onNetworkChanged() {
        val paired = device
        if (paired == null) {
            if (!manualDisconnect && vaultUnavailable) {
                ensureConnectedFromVaultIfNeeded()
            }
            return
        }
        if (networkSignal?.isActive == true || recovery(paired) == NetworkRecovery.Ignore) return
        networkSignal = scope.launch {
            delay(250)
            val current = device ?: return@launch
            if (!current.samePairing(paired)) return@launch
            when (recovery(current)) {
                NetworkRecovery.Ignore -> Unit
                NetworkRecovery.Restart -> connect(current)
                NetworkRecovery.Wake -> notifyNetworkChanged()
            }
        }
    }

    fun ensureConnectedFromVaultIfNeeded() {
        if (device != null || manualDisconnect || restoring?.isActive == true) return
        restoring = scope.launch {
            var loaded: PairingRecord? = null
            var unavailable = false
            for (attempt in 0 until 3) {
                try {
                    loaded = vault.loadWithRetry()
                    unavailable = false
                    break
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (_: Exception) {
                    // Android Keystore can be briefly busy right after boot; retry before giving up.
                    unavailable = true
                    if (attempt < 2) delay(1_500L * (attempt + 1))
                }
            }
            if (unavailable && device == null && !manualDisconnect) {
                vaultUnavailable = true
                // Transition ongoing notification out of "connecting" while running bounded delayed retries.
                NocapConnectionService.updateOngoingNotification(app, "disconnected")
                for (backoffMs in VAULT_DELAYED_RETRY_BACKOFF_MS) {
                    delay(backoffMs)
                    if (device != null || manualDisconnect) break
                    try {
                        loaded = vault.loadWithRetry()
                        unavailable = false
                        break
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (_: Exception) {
                        unavailable = true
                    }
                }
            }
            when (resolveVaultRestoreDisposition(
                hasActiveDevice = device != null,
                manualDisconnect = manualDisconnect,
                loaded = loaded,
                unavailable = unavailable,
            )) {
                VaultRestoreDisposition.Connect -> {
                    vaultUnavailable = false
                    connect(loaded!!)
                }
                VaultRestoreDisposition.StopNoPairing -> {
                    vaultUnavailable = false
                    NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
                }
                VaultRestoreDisposition.StopUnavailableAfterRetries -> {
                    vaultUnavailable = true
                    publish(mutableState.value.copy(connection = ConnectionStatus(status = "disconnected")))
                    NocapConnectionService.updateOngoingNotification(app, "disconnected")
                    NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
                }
                VaultRestoreDisposition.Ignored -> Unit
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
