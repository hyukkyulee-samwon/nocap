package com.nocap.mobile

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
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
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalView
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.nocap.mobile.ui.*
import java.security.MessageDigest

class MainActivity : ComponentActivity() {
    companion object {
        const val EXTRA_THREAD_ID = "thread_id"
        const val EXTRA_APPROVAL_ID = "approval_id"
        const val EXTRA_BOT_ID = "bot_id"
        const val EXTRA_NEEDS_YOU_ID = "needs_you_id"
        private const val STUDIO = "studio"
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

    private val networkWatcher = DefaultNetworkWatcher { available, networkId -> studio.onNetworkChanged(available, networkId) }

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
                // Above the branches below, so a detour through the pairing screen returns to the studio as it was.
                val screens = rememberSaveableStateHolder()
                LaunchedEffect(session.ready, session.paired) {
                    if (session.ready && !session.paired) screens.removeState(STUDIO)
                }
                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                        when {
                            !session.ready -> CircularProgressIndicator(Modifier.align(Alignment.Center))
                            !session.paired || session.openPairing -> PairingScreen(session, state.connection.status, studio)
                            else -> screens.SaveableStateProvider(STUDIO) { MainStudioScreen(state, session, studio) }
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
        networkWatcher.start(this)
        val available = networkWatcher.isAvailable
        val networkId = networkWatcher.activeNetworkId
        studio.syncNetworkAvailability(available, networkId)
        val reconnected = studio.setForeground(true)
        if (!reconnected && available && studio.state.value.connection.status != "connecting") {
            studio.onNetworkChanged(true, networkId)
        }
    }

    override fun onStop() {
        studio.setForeground(false)
        networkWatcher.stop()
        super.onStop()
        // Last, since stopping also ends a dictation or a recording, and that adds to the draft.
        studio.flushDrafts()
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
        // Reopening the app from Recents, process death, or an app update can redeliver the
        // task's root ACTION_VIEW intent without FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY.
        val replayed = (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        if (!replayed) {
            val targetTab = intent.getStringExtra(MobileAlertNotifier.EXTRA_TARGET_TAB)
            val viewUri = intent.dataString.takeIf { intent.action == Intent.ACTION_VIEW }
            val thread = ThreadLink.parse(intent.getStringExtra(EXTRA_THREAD_ID), intent.getStringExtra(EXTRA_APPROVAL_ID), viewUri)
            when {
                thread != null -> studio.openThreadLink(thread)
                targetTab == "bots" -> {
                    studio.openHomeTab(3)
                    studio.bots.focusDeepLink(
                        botId = intent.getStringExtra(EXTRA_BOT_ID),
                        needsYouId = intent.getStringExtra(EXTRA_NEEDS_YOU_ID),
                    )
                }
                targetTab == "quotas" -> studio.openHomeTab(2)
                targetTab == "inbox" -> studio.openHomeTab(0)
                viewUri != null && intent.data?.host == "pair" -> {
                    val digest = MessageDigest.getInstance("SHA-256")
                        .digest(viewUri.toByteArray(Charsets.UTF_8))
                        .joinToString("") { "%02x".format(it) }
                    if (alertPrefs.getString("lastConsumedPairUriHash", null) != digest) {
                        alertPrefs.edit().putString("lastConsumedPairUriHash", digest).apply()
                        studio.openInvite(viewUri)
                    }
                }
            }
        }
        setIntent(Intent(this, MainActivity::class.java))
    }
}
