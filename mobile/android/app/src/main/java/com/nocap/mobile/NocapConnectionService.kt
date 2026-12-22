package com.nocap.mobile

import android.Manifest
import android.app.ForegroundServiceStartNotAllowedException
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.MobileAlertSettings

class NocapConnectionService : Service() {
    private enum class Phase { Stopped, Starting, Foreground, Blocked }

    companion object {
        private const val ONGOING_ID = 1
        private var phase = Phase.Stopped
        private var stopPending = false

        fun syncServiceState(
            context: Context,
            pairedAndConnectedOrConnecting: Boolean,
            settings: MobileAlertSettings,
            fromForeground: Boolean = false,
        ) {
            val shouldRun = pairedAndConnectedOrConnecting && settings.backgroundKeepAlive
            val intent = Intent(context, NocapConnectionService::class.java)
            if (!shouldRun) {
                when (phase) {
                    // Never stopService() while Starting: Android requires startForeground() first.
                    Phase.Starting -> stopPending = true
                    Phase.Foreground -> {
                        stopPending = false
                        context.stopService(intent)
                        phase = Phase.Stopped
                    }
                    else -> {
                        stopPending = false
                        phase = Phase.Stopped
                    }
                }
                return
            }
            stopPending = false
            // A failed promotion must not start a loop when the core emits its next snapshot.
            if (phase != Phase.Stopped && !(phase == Phase.Blocked && fromForeground)) return
            try {
                context.startForegroundService(intent)
                phase = Phase.Starting
            } catch (e: RuntimeException) {
                if (!isBackgroundStartDenied(e)) throw e
                phase = Phase.Blocked
            }
        }

        private fun isBackgroundStartDenied(e: RuntimeException) =
            e is SecurityException || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                e is ForegroundServiceStartNotAllowedException)

        internal fun updateOngoingNotification(app: NocapApplication, status: String) {
            if (phase != Phase.Foreground) return
            if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                    app, Manifest.permission.POST_NOTIFICATIONS,
                ) != PackageManager.PERMISSION_GRANTED
            ) return
            NotificationManagerCompat.from(app).notify(ONGOING_ID, app.alertNotifier.ongoingNotification(status))
        }
    }

    private val networkWatcher = DefaultNetworkWatcher { available, networkId ->
        (application as NocapApplication).coreRuntime.onNetworkChanged(available, networkId)
    }

    override fun onCreate() {
        super.onCreate()
        networkWatcher.start(this)
        (application as NocapApplication).coreRuntime.syncNetworkAvailability(
            networkWatcher.isAvailable,
            networkWatcher.activeNetworkId,
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as NocapApplication
        val notifier = app.alertNotifier
        val runtime = app.coreRuntime
        val status = if (runtime.device == null) "connecting" else runtime.state.value.connection.status
        val notification = notifier.ongoingNotification(status)
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(ONGOING_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
            } else {
                startForeground(ONGOING_ID, notification)
            }
            phase = Phase.Foreground
        } catch (e: RuntimeException) {
            if (!isBackgroundStartDenied(e)) throw e
            phase = Phase.Blocked
            runtime.ensureConnectedFromVaultIfNeeded()
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        if (intent?.action == MobileAlertNotifier.ACTION_STOP_SERVICE) {
            notifier.disableBackgroundKeepAlive()
            runtime.onKeepAliveChanged(false)
            app.onStopBackgroundRequested?.invoke()
        }
        if (stopPending || !notifier.settings.backgroundKeepAlive || runtime.manualDisconnect) {
            stopPending = false
            phase = Phase.Stopped
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        runtime.ensureConnectedFromVaultIfNeeded()
        return START_STICKY
    }

    override fun onDestroy() {
        if (phase == Phase.Foreground) phase = Phase.Stopped
        networkWatcher.stop()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
