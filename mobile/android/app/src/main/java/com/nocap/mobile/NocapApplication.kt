package com.nocap.mobile

import android.app.Application
import android.app.KeyguardManager
import android.os.SystemClock
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.KeystoreVault
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.NativeCore
import com.nocap.mobile.core.PairingRecord
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.core.reusing
import com.nocap.mobile.ui.DraftStore
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.NetworkRecovery
import com.nocap.mobile.ui.networkRecovery
import com.nocap.mobile.core.draftPath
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
internal const val BACKGROUND_SLEEP_GRACE_MS = 15_000L
internal const val BACKGROUND_COMMAND_RECHECK_MS = 1_000L
internal const val BACKGROUND_COMMAND_MAX_DEFER_MS = 60_000L
internal const val NETWORK_UNPARK_SUPPRESS_MS = 2_000L

/**
 * How long to wait before looking again at suspending the connection, or null to suspend now. A command the
 * Mac has not acknowledged holds it open past [graceMs], but never longer than [maxDeferMs] in the background.
 */
internal fun backgroundSuspendDelayMs(
    elapsedMs: Long,
    commandPending: Boolean,
    graceMs: Long = BACKGROUND_SLEEP_GRACE_MS,
    recheckMs: Long = BACKGROUND_COMMAND_RECHECK_MS,
    maxDeferMs: Long = BACKGROUND_COMMAND_MAX_DEFER_MS,
): Long? = when {
    elapsedMs < graceMs -> graceMs - elapsedMs
    !commandPending || elapsedMs >= maxDeferMs -> null
    else -> minOf(recheckMs, maxDeferMs - elapsedMs)
}

internal fun shouldSuppressNetworkCallbackAfterUnpark(
    nowMs: Long,
    suppressUntilMs: Long,
    status: String,
    suppressedNetworkId: Long?,
    incomingNetworkId: Long?,
): Boolean {
    if (nowMs >= suppressUntilMs) return false
    if (status != "connecting" && status != "disconnected") return false
    return incomingNetworkId == null || suppressedNetworkId == null || incomingNetworkId == suppressedNetworkId
}

internal enum class BackgroundDisposition {
    KeepAlive,
    ScheduleSleep,
    AlreadyManualDisconnect,
    NoDevice,
    TerminalStatus,
}

internal fun isTerminalConnectionStatus(status: String): Boolean =
    status == "auth_revoked" || status == "update_required" || status == "repair_required"

internal fun resolveBackgroundDisposition(
    foreground: Boolean,
    keepAlive: Boolean,
    manualDisconnect: Boolean,
    hasDevice: Boolean,
    terminalStatus: Boolean = false,
): BackgroundDisposition {
    if (terminalStatus) return BackgroundDisposition.TerminalStatus
    if (foreground || keepAlive) return BackgroundDisposition.KeepAlive
    if (manualDisconnect) return BackgroundDisposition.AlreadyManualDisconnect
    if (!hasDevice) return BackgroundDisposition.NoDevice
    return BackgroundDisposition.ScheduleSleep
}

internal fun shouldDeferConnectInBackground(foreground: Boolean, keepAlive: Boolean): Boolean =
    !foreground && !keepAlive

// Starting a second screen while another is visible does not trigger a foreground refresh.
internal fun canReuseForegroundRefresh(alreadyVisible: Boolean, previousNetworkId: Long?, networkId: Long?): Boolean =
    !alreadyVisible && networkId != null && previousNetworkId == networkId

/**
 * The nocap screens that share the connection. A link or an update can open a second one, and Android starts the new
 * screen before it stops and closes the old one, so a screen may only take down what no other one still needs.
 */
internal class OpenScreens {
    private class Observer(
        val commandPending: () -> Boolean,
        val keepAliveChanged: (Boolean) -> Unit,
        val pairingRetired: () -> Unit,
        val needsLiveSelection: () -> Boolean,
    )

    private val open = mutableMapOf<Any, Observer>()
    private val visible = mutableSetOf<Any>()
    @Volatile private var pairingGeneration = 0L
    val anyVisible: Boolean get() = visible.isNotEmpty()
    val commandPending: Boolean get() = open.values.any { it.commandPending() }
    val needsLiveSelection: Boolean get() = open.values.any { it.needsLiveSelection() }

    fun opened(
        screen: Any,
        commandPending: () -> Boolean = { false },
        keepAliveChanged: (Boolean) -> Unit = {},
        pairingRetired: () -> Unit = {},
        needsLiveSelection: () -> Boolean = { false },
    ) {
        open[screen] = Observer(commandPending, keepAliveChanged, pairingRetired, needsLiveSelection)
    }

    fun keepAliveChanged(enabled: Boolean) {
        open.values.forEach { it.keepAliveChanged(enabled) }
    }

    // Also checked by the IO thread holding the vault lock. A restore can change the device
    // without a retirement, and logout can take an initially empty runtime back to empty.
    fun pairingGuard(device: () -> PairingRecord?): () -> Boolean {
        val generation = pairingGeneration
        val original = device()
        return {
            val now = device()
            generation == pairingGeneration && original?.deviceId == now?.deviceId && original?.profile == now?.profile
        }
    }

    fun pairingRetiredBy(screen: Any) {
        pairingGeneration++
        open.forEach { (owner, observer) -> if (owner !== screen) observer.pairingRetired() }
    }

    fun show(screen: Any, shown: Boolean) {
        if (shown) visible += screen else visible -= screen
    }

    /** True once no screen is left. */
    fun closed(screen: Any): Boolean {
        visible -= screen
        open -= screen
        return open.isEmpty()
    }
}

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
    private var backgroundSleepJob: Job? = null
    val screens = OpenScreens()
    val appForeground: Boolean get() = screens.anyVisible
    private var backgroundSuspended: Boolean = false
    private var lastNetworkAvailable: Boolean = true
    private var lastNetworkId: Long? = null
    private var suppressNetworkWakeUntilMs: Long = 0L
    private var suppressedNetworkId: Long? = null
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
                val shared = mutableState.value
                val next = try {
                    withContext(Dispatchers.Default) {
                        WireJson.decodeFromString<MobileUiState>(NativeCore.nativeDrainState(id)).reusing(shared)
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
                    if (!app.alertNotifier.isDrained(paired.pairedEndpoint, paired.deviceId, next.alertHead, next.recentAlerts)) {
                        val keyguardLocked = app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == true
                        val visibleThread = if (keyguardLocked) null else activeForegroundThreadKey
                        app.alertNotifier.drain(
                            endpoint = paired.pairedEndpoint,
                            deviceId = paired.deviceId,
                            alertHead = next.alertHead,
                            recentAlerts = next.recentAlerts,
                            activeVisibleThreadKey = visibleThread, profile = paired.profile,
                        )
                    }
                    app.alertNotifier.retractResolvedApprovals(next, paired.deviceId)
                    val keepService = !isTerminalConnectionStatus(next.connection.status) &&
                        !manualDisconnect && !backgroundSuspended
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
        if (MobileAlertRules.enteredAuthRevoked(previousStatus, status)) BankedResetReminderScheduler.clearAll(app)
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

    fun setAppForeground(screen: Any, visible: Boolean): Boolean {
        screens.show(screen, visible)
        if (!visible && appForeground) return false
        signal { NativeCore.nativeSetPowerMode(it, !visible) }
        if (visible) {
            backgroundSleepJob?.cancel()
            backgroundSleepJob = null
            val terminal = isTerminalConnectionStatus(mutableState.value.connection.status)
            var reconnected = false
            if (backgroundSuspended) {
                backgroundSuspended = false
                if (!manualDisconnect && !terminal) {
                    reconnected = true
                    device?.let { connect(it, forceReconnect = true) } ?: ensureConnectedFromVaultIfNeeded()
                }
            }
            val paired = device != null && !manualDisconnect && !terminal
            NocapConnectionService.syncServiceState(app, paired, app.alertNotifier.settings, fromForeground = true)
            return reconnected
        }
        when (resolveBackgroundDisposition(
            foreground = false,
            keepAlive = app.alertNotifier.settings.backgroundKeepAlive,
            manualDisconnect = manualDisconnect,
            hasDevice = device != null,
            terminalStatus = isTerminalConnectionStatus(mutableState.value.connection.status),
        )) {
            BackgroundDisposition.KeepAlive -> {
                val paired = device != null && !manualDisconnect &&
                    !isTerminalConnectionStatus(mutableState.value.connection.status)
                NocapConnectionService.syncServiceState(app, paired, app.alertNotifier.settings)
            }
            BackgroundDisposition.ScheduleSleep -> {
                NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
                if (!backgroundSuspended && backgroundSleepJob?.isActive != true) {
                    scheduleBackgroundSleep(BACKGROUND_SLEEP_GRACE_MS)
                }
            }
            BackgroundDisposition.AlreadyManualDisconnect,
            BackgroundDisposition.NoDevice,
            BackgroundDisposition.TerminalStatus -> {
                NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
            }
        }
        return false
    }

    private fun scheduleBackgroundSleep(graceMs: Long) {
        val startedAtMs = SystemClock.elapsedRealtime()
        backgroundSleepJob = scope.launch {
            while (true) {
                val elapsedMs = SystemClock.elapsedRealtime() - startedAtMs
                delay(backgroundSuspendDelayMs(elapsedMs, screens.commandPending, graceMs) ?: break)
            }
            suspendForBackground()
        }
    }

    private fun suspendForBackground() {
        if (appForeground || app.alertNotifier.settings.backgroundKeepAlive || manualDisconnect ||
            isTerminalConnectionStatus(mutableState.value.connection.status)
        ) return
        backgroundSuspended = true
        restoring?.cancel()
        restoring = null
        networkSignal?.cancel()
        networkSignal = null
        suppressNetworkWakeUntilMs = 0L
        suppressedNetworkId = null
        if (handle != 0L) NativeCore.nativeDisconnect(handle)
        if (mutableState.value.connection.status != "disconnected") {
            publish(mutableState.value.copy(connection = ConnectionStatus(status = "disconnected")))
        }
        NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
    }

    fun onKeepAliveChanged(enabled: Boolean) {
        screens.keepAliveChanged(enabled)
        val terminal = isTerminalConnectionStatus(mutableState.value.connection.status)
        if (enabled) {
            backgroundSleepJob?.cancel()
            backgroundSleepJob = null
            if (backgroundSuspended && !manualDisconnect && !terminal) {
                backgroundSuspended = false
                device?.let { connect(it, forceReconnect = true) } ?: ensureConnectedFromVaultIfNeeded()
            }
        } else {
            if (!appForeground) {
                backgroundSleepJob?.cancel()
                // Suspends right away unless a command is still waiting for the Mac.
                scheduleBackgroundSleep(graceMs = 0L)
            }
        }
        val paired = device != null && !manualDisconnect && !backgroundSuspended && !terminal
        NocapConnectionService.syncServiceState(app, paired, app.alertNotifier.settings, fromForeground = appForeground)
    }

    fun connect(record: PairingRecord, forceReconnect: Boolean = false) {
        backgroundSleepJob?.cancel()
        backgroundSleepJob = null
        restoring?.cancel()
        restoring = null
        vaultUnavailable = false
        val candidates = record.allEndpoints()
        check(candidates.isNotEmpty())
        if (shouldDeferConnectInBackground(appForeground, app.alertNotifier.settings.backgroundKeepAlive)) {
            device = record
            manualDisconnect = false
            backgroundSuspended = true
            if (handle != 0L) NativeCore.nativeDisconnect(handle)
            if (mutableState.value.connection.status != "disconnected" || mutableState.value.endpoint != candidates.first()) {
                publish(mutableState.value.copy(
                    endpoint = candidates.first(), advertisedEndpoints = emptyList(),
                    connection = ConnectionStatus(status = "disconnected"),
                ))
            }
            NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
            return
        }
        backgroundSuspended = false
        val target = ensureHandle()
        check(target != 0L)
        signal { NativeCore.nativeSetPowerMode(it, !appForeground) }
        signal { NativeCore.nativeSetNetworkAvailable(it, lastNetworkAvailable) }
        val alreadySameAndLive = !forceReconnect && !manualDisconnect && device == record &&
            mutableState.value.connection.status in setOf("connected", "connecting", "reconnecting")
        device = record
        manualDisconnect = false
        if (alreadySameAndLive) {
            notifyNetworkChanged()
        } else {
            submittedEndpoints = candidates.toSet()
            suppressNetworkWakeUntilMs = if (lastNetworkAvailable) {
                SystemClock.elapsedRealtime() + NETWORK_UNPARK_SUPPRESS_MS
            } else {
                0L
            }
            suppressedNetworkId = if (lastNetworkAvailable) lastNetworkId else null
            NativeCore.nativeConnect(target, candidates.joinToString("\n"), record.bearerToken)
            publish(mutableState.value.copy(
                endpoint = candidates.first(), advertisedEndpoints = emptyList(),
                connection = ConnectionStatus(status = if (lastNetworkAvailable) "connecting" else "disconnected"),
            ))
        }
        NocapConnectionService.syncServiceState(app, true, app.alertNotifier.settings)
    }

    fun disconnect() {
        backgroundSleepJob?.cancel()
        backgroundSleepJob = null
        backgroundSuspended = false
        manualDisconnect = true
        restoring?.cancel()
        restoring = null
        suppressNetworkWakeUntilMs = 0L
        suppressedNetworkId = null
        vaultUnavailable = false
        if (handle != 0L) NativeCore.nativeDisconnect(handle)
        NocapConnectionService.syncServiceState(app, false, app.alertNotifier.settings)
    }

    fun retireHandle() {
        backgroundSleepJob?.cancel()
        backgroundSleepJob = null
        backgroundSuspended = false
        restoring?.cancel()
        restoring = null
        vaultUnavailable = false
        submittedEndpoints = emptySet()
        networkSignal?.cancel()
        networkSignal = null
        suppressNetworkWakeUntilMs = 0L
        suppressedNetworkId = null
        val old = handle
        handle = 0L
        if (old != 0L) NativeCore.nativeDestroy(old)
        device = null
        manualDisconnect = false
        lastNetworkAvailable = true
        lastNetworkId = null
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

    private fun noteUnparkedDial(networkId: Long?) {
        networkSignal?.cancel()
        networkSignal = null
        suppressNetworkWakeUntilMs = SystemClock.elapsedRealtime() + NETWORK_UNPARK_SUPPRESS_MS
        suppressedNetworkId = networkId
        if (mutableState.value.connection.status in setOf("disconnected", "connected", "reconnecting")) {
            publish(mutableState.value.copy(connection = ConnectionStatus(status = "connecting")))
        }
    }

    /** Returns whether the upcoming foreground transition can handle the refresh. */
    fun syncNetworkAvailability(available: Boolean, networkId: Long? = null): Boolean {
        val wasAvailable = lastNetworkAvailable
        val sameNetwork = wasAvailable && available && canReuseForegroundRefresh(appForeground, lastNetworkId, networkId)
        lastNetworkAvailable = available
        lastNetworkId = if (available) networkId ?: lastNetworkId else null
        signal { NativeCore.nativeSetNetworkAvailable(it, available) }
        if (!available) {
            networkSignal?.cancel()
            networkSignal = null
            suppressNetworkWakeUntilMs = 0L
            suppressedNetworkId = null
        } else if (!wasAvailable && !backgroundSuspended && !manualDisconnect && device != null) {
            val status = mutableState.value.connection.status
            if (!isTerminalConnectionStatus(status) && status != "error") {
                noteUnparkedDial(lastNetworkId)
            }
        }
        return sameNetwork
    }

    fun onNetworkChanged(available: Boolean = true, networkId: Long? = null) {
        val wasAvailable = lastNetworkAvailable
        lastNetworkAvailable = available
        lastNetworkId = if (available) networkId ?: lastNetworkId else null
        signal { NativeCore.nativeSetNetworkAvailable(it, available) }
        if (!available) {
            networkSignal?.cancel()
            networkSignal = null
            suppressNetworkWakeUntilMs = 0L
            suppressedNetworkId = null
            return
        }
        if (backgroundSuspended || manualDisconnect) return
        val paired = device
        if (paired == null) {
            if (vaultUnavailable) {
                ensureConnectedFromVaultIfNeeded()
            }
            return
        }
        val initialRecovery = recovery(paired)
        if (!wasAvailable) {
            // Rust core just unparked via nativeSetNetworkAvailable(true) and dials on its own.
            // Only restart when the native loop had stopped (error or untested repair_required).
            val status = mutableState.value.connection.status
            if (initialRecovery == NetworkRecovery.Restart && status != "disconnected") {
                connect(paired)
            } else if (!isTerminalConnectionStatus(status) && status != "error") {
                noteUnparkedDial(lastNetworkId)
            }
            return
        }
        if (shouldSuppressNetworkCallbackAfterUnpark(
                SystemClock.elapsedRealtime(),
                suppressNetworkWakeUntilMs,
                mutableState.value.connection.status,
                suppressedNetworkId,
                networkId,
            )
        ) return
        if (networkId != null && suppressedNetworkId != null && networkId != suppressedNetworkId) {
            suppressNetworkWakeUntilMs = 0L
            suppressedNetworkId = null
        }
        if (networkSignal?.isActive == true || initialRecovery == NetworkRecovery.Ignore) return
        networkSignal = scope.launch {
            delay(250)
            if (backgroundSuspended || manualDisconnect) return@launch
            if (shouldSuppressNetworkCallbackAfterUnpark(
                    SystemClock.elapsedRealtime(),
                    suppressNetworkWakeUntilMs,
                    mutableState.value.connection.status,
                    suppressedNetworkId,
                    networkId,
                )
            ) return@launch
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

    /** Unsent messages. Device-to-device transfer would copy filesDir, but leaves noBackupFilesDir out. */
    private val draftScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val draftStores = mutableMapOf<String, DraftStore>()
    internal fun draftsFor(profile: String) = draftStores.getOrPut(profile) {
        DraftStore(draftPath(noBackupFilesDir, profile), draftScope)
    }

    override fun onCreate() {
        super.onCreate()
        alertNotifier.createChannels()
    }
}
