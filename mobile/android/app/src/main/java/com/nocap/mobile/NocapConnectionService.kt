package com.nocap.mobile

import android.app.ForegroundServiceStartNotAllowedException
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.MobileAlertSettings

class NocapConnectionService : Service() {
    companion object {
        private const val ONGOING_ID = 1

        @Volatile
        private var isRunning = false

        fun syncServiceState(
            context: Context,
            pairedAndConnectedOrConnecting: Boolean,
            settings: MobileAlertSettings,
        ) {
            val shouldRun = pairedAndConnectedOrConnecting && settings.backgroundKeepAlive &&
                (settings.notifySessionDone || settings.notifyQuotaReset)
            val intent = Intent(context, NocapConnectionService::class.java)
            if (!shouldRun) {
                if (isRunning) {
                    isRunning = false
                    context.stopService(intent)
                }
                return
            }
            if (isRunning) return
            try {
                context.startForegroundService(intent)
                isRunning = true
            } catch (e: IllegalStateException) {
                isRunning = false
                // A background caller can retry when the activity returns to the foreground.
                if (!isBackgroundStartDenied(e)) throw e
            }
        }

        private fun isBackgroundStartDenied(e: IllegalStateException) =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && e is ForegroundServiceStartNotAllowedException
    }

    private var watchingNetwork = false
    private var lastNetwork: Network? = null
    private val networkWatcher = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            if (lastNetwork == network) return
            lastNetwork = network
            (application as? NocapApplication)?.coreRuntime?.onNetworkChanged()
        }

        override fun onLost(network: Network) {
            if (lastNetwork == network) lastNetwork = null
            (application as? NocapApplication)?.coreRuntime?.onNetworkChanged()
        }
    }

    override fun onCreate() {
        super.onCreate()
        val connectivity = getSystemService(ConnectivityManager::class.java) ?: return
        try {
            lastNetwork = connectivity.activeNetwork
            connectivity.registerDefaultNetworkCallback(networkWatcher, Handler(Looper.getMainLooper()))
            watchingNetwork = true
        } catch (_: RuntimeException) {
            // Core reconnect timers still recover the link if system callbacks are capped.
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as NocapApplication
        val notifier = app.alertNotifier
        val notification = notifier.ongoingNotification()
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(ONGOING_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
            } else {
                startForeground(ONGOING_ID, notification)
            }
            isRunning = true
        } catch (e: IllegalStateException) {
            isRunning = false
            // The activity can move to the background between the launch and this promotion.
            if (!isBackgroundStartDenied(e)) throw e
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        if (intent?.action == MobileAlertNotifier.ACTION_STOP_SERVICE) {
            isRunning = false
            notifier.disableBackgroundKeepAlive()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            app.onStopBackgroundRequested?.invoke()
            return START_NOT_STICKY
        }
        val activeSettings = notifier.settings
        if (!activeSettings.backgroundKeepAlive || !(activeSettings.notifySessionDone || activeSettings.notifyQuotaReset)) {
            isRunning = false
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelfResult(startId)
            return START_NOT_STICKY
        }
        app.coreRuntime.ensureConnectedFromVaultIfNeeded()
        return START_STICKY
    }

    override fun onDestroy() {
        isRunning = false
        if (watchingNetwork) {
            watchingNetwork = false
            lastNetwork = null
            try {
                getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(networkWatcher)
            } catch (_: IllegalArgumentException) {
                // Already unregistered.
            }
        }
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
