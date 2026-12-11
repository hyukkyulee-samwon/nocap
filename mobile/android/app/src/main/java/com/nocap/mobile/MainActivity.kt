package com.nocap.mobile

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalView
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.nocap.mobile.ui.*

class MainActivity : ComponentActivity() {
    companion object {
        const val EXTRA_THREAD_ID = "thread_id"
        const val EXTRA_APPROVAL_ID = "approval_id"
    }

    private val studio by lazy { ViewModelProvider(this)[NocapViewModel::class.java] }
    private val alertPrefs by lazy { getSharedPreferences("nocap_mobile_alerts", MODE_PRIVATE) }
    private var manualPermissionTap = false

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        val wasManual = manualPermissionTap
        manualPermissionTap = false
        studio.onNotificationPermissionChanged(granted)
        if (!granted && wasManual && Build.VERSION.SDK_INT >= 33 &&
            !ActivityCompat.shouldShowRequestPermissionRationale(this, Manifest.permission.POST_NOTIFICATIONS)
        ) {
            openNotificationSettings()
        }
    }

    // A Wi-Fi/cellular switch leaves the old socket dead until a ping times out.
    // Telling the core right away lets it reconnect on the new network.
    private var lastNetwork: Network? = null
    private val networkWatcher = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            if (lastNetwork == network) return
            lastNetwork = network
            studio.onNetworkChanged()
        }
        override fun onLost(network: Network) {
            if (lastNetwork == network) lastNetwork = null
            studio.onNetworkChanged()
        }
    }
    private var watchingNetwork = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        studio.onRequestNotificationPermission = ::requestNotificationPermissionFromUi
        if (savedInstanceState == null) consumeLink(intent)
        setContent {
            val dark = isSystemInDarkTheme()
            val view = LocalView.current
            SideEffect {
                WindowCompat.getInsetsController(window, view).apply {
                    isAppearanceLightStatusBars = !dark
                    isAppearanceLightNavigationBars = !dark
                }
            }
            NocapTheme {
                val session by studio.session.collectAsStateWithLifecycle()
                val state by studio.state.collectAsStateWithLifecycle()
                LaunchedEffect(session.paired) {
                    if (session.paired) maybePromptNotificationPermissionOnce()
                }
                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                        when {
                            !session.ready -> CircularProgressIndicator(Modifier.align(Alignment.Center))
                            !session.paired || session.openPairing -> PairingScreen(session, state.connection.status, studio)
                            else -> MainStudioScreen(state, session, studio)
                        }
                    }
                }
            }
        }
    }

    override fun onStart() {
        super.onStart()
        // Returning to the foreground: the socket may have died while the app was in the background.
        studio.refreshNotificationPermission()
        studio.setForeground(true)
        studio.onNetworkChanged()
        val connectivity = getSystemService(ConnectivityManager::class.java) ?: return
        try {
            // Seed with the current active network so an immediate callback for the already-active
            // network is skipped, while an offline-to-online transition (null -> network) still wakes.
            lastNetwork = connectivity.activeNetwork
            // Callbacks arrive on the main thread, where the view model keeps its state.
            connectivity.registerDefaultNetworkCallback(networkWatcher, Handler(Looper.getMainLooper()))
            watchingNetwork = true
        } catch (_: RuntimeException) {
            // The system caps callbacks per app; the core's own timers still recover the connection.
        }
    }

    override fun onStop() {
        studio.setForeground(false)
        if (watchingNetwork) {
            watchingNetwork = false
            lastNetwork = null
            try {
                getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(networkWatcher)
            } catch (_: IllegalArgumentException) {
                // Already unregistered.
            }
        }
        super.onStop()
    }

    override fun onDestroy() {
        if (studio.onRequestNotificationPermission == ::requestNotificationPermissionFromUi) {
            studio.onRequestNotificationPermission = null
        }
        super.onDestroy()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        consumeLink(intent)
    }

    private fun maybePromptNotificationPermissionOnce() {
        if (Build.VERSION.SDK_INT < 33) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            studio.onNotificationPermissionChanged(true)
            return
        }
        if (alertPrefs.getBoolean("promptedPostNotificationsOnce", false)) return
        alertPrefs.edit().putBoolean("promptedPostNotificationsOnce", true).apply()
        manualPermissionTap = false
        notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun requestNotificationPermissionFromUi() {
        if (Build.VERSION.SDK_INT < 33) {
            studio.onNotificationPermissionChanged(true)
            return
        }
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            studio.onNotificationPermissionChanged(true)
            return
        }
        alertPrefs.edit().putBoolean("promptedPostNotificationsOnce", true).apply()
        manualPermissionTap = true
        notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    private fun openNotificationSettings() {
        runCatching {
            startActivity(
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, packageName)
            )
        }
    }

    private fun consumeLink(intent: Intent) {
        // Reopening the app from Recents redelivers the original intent. A one-time invite must not be replayed.
        val replayed = (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        if (!replayed) {
            val targetTab = intent.getStringExtra(MobileAlertNotifier.EXTRA_TARGET_TAB)
            val viewUri = intent.dataString.takeIf { intent.action == Intent.ACTION_VIEW }
            val thread = ThreadLink.parse(intent.getStringExtra(EXTRA_THREAD_ID), intent.getStringExtra(EXTRA_APPROVAL_ID), viewUri)
            when {
                thread != null -> studio.openThreadLink(thread)
                targetTab == "quotas" -> studio.openHomeTab(2)
                targetTab == "inbox" -> studio.openHomeTab(0)
                viewUri != null && intent.data?.host == "pair" -> studio.openInvite(viewUri)
            }
        }
        setIntent(Intent(this, MainActivity::class.java))
    }
}
