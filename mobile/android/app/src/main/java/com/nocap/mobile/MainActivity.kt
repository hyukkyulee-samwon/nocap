package com.nocap.mobile

import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalView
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

    // A Wi-Fi/cellular switch leaves the old socket dead until a ping times out.
    // Telling the core right away lets it reconnect on the new network.
    private val networkWatcher = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = studio.onNetworkChanged()
        override fun onLost(network: Network) = studio.onNetworkChanged()
    }
    private var watchingNetwork = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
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
                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                        when {
                            !session.ready -> CircularProgressIndicator(Modifier.align(Alignment.Center))
                            !session.paired || session.openPairing -> PairingScreen(session, studio)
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
        studio.setForeground(true)
        studio.onNetworkChanged()
        val connectivity = getSystemService(ConnectivityManager::class.java) ?: return
        try {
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
            try {
                getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(networkWatcher)
            } catch (_: IllegalArgumentException) {
                // Already unregistered.
            }
        }
        super.onStop()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        consumeLink(intent)
    }

    private fun consumeLink(intent: Intent) {
        // Reopening the app from Recents redelivers the original intent. A one-time invite must not be replayed.
        val replayed = (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        if (!replayed) {
            val viewUri = intent.dataString.takeIf { intent.action == Intent.ACTION_VIEW }
            val thread = ThreadLink.parse(intent.getStringExtra(EXTRA_THREAD_ID), intent.getStringExtra(EXTRA_APPROVAL_ID), viewUri)
            if (thread != null) studio.openThreadLink(thread)
            else if (viewUri != null && intent.data?.host == "pair") studio.openInvite(viewUri)
        }
        setIntent(Intent(this, MainActivity::class.java))
    }
}
