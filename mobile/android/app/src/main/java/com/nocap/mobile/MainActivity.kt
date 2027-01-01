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
import androidx.compose.runtime.DisposableEffect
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
import com.nocap.mobile.core.PairingUriParser
import com.nocap.mobile.ui.*

internal fun shouldOpenPairLink(
    digest: String, lastConsumed: String?, lastRedeemed: String?, rootTask: Int?, lastRootTask: Int?,
) = when {
    digest == lastRedeemed -> false
    rootTask == null || digest != lastConsumed -> true
    // Before task tracking, even a redeemed link left only its consumed digest.
    lastRedeemed == null && (lastRootTask == null || lastRootTask == -1) -> false
    else -> rootTask != lastRootTask
}

class MainActivity : ComponentActivity() {
    companion object {
        const val EXTRA_COMPUTER = "computer_profile"
        const val EXTRA_ALERT_DEVICE = "alert_device"
        const val EXTRA_DESKTOP_PROVIDER = "desktop_provider"
        const val EXTRA_DESKTOP_SESSION = "desktop_session"
        const val EXTRA_THREAD_ID = "thread_id"
        const val EXTRA_APPROVAL_ID = "approval_id"
        const val EXTRA_THREAD_EPOCH = "thread_epoch"
        const val EXTRA_APPROVAL_OPENED_SEQ = "approval_opened_seq"
        const val EXTRA_BOT_ID = "bot_id"
        const val EXTRA_NEEDS_YOU_ID = "needs_you_id"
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
                // A stopped screen can miss the whole unpaired interval. Each redemption gets a fresh device ID.
                val studioKey = session.pairedProfile ?: session.pairedDeviceId
                DisposableEffect(studioKey) {
                    onDispose { if (studioKey != null) screens.removeState(studioKey) }
                }
                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)) {
                        when {
                            !session.ready -> CircularProgressIndicator(Modifier.align(Alignment.Center))
                            studioKey == null || session.openPairing -> PairingScreen(session, state.connection.status, studio)
                            else -> screens.SaveableStateProvider(studioKey) { MainStudioScreen(state, session, studio) }
                        }
                    }
                }
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        studio.setWindowFocused(hasFocus)
    }

    override fun onStart() {
        super.onStart()
        // Returning to the foreground: the socket may have died while the app was in the background.
        studio.refreshNotificationPermission()
        networkWatcher.start(this)
        val available = networkWatcher.isAvailable
        val networkId = networkWatcher.activeNetworkId
        val sameNetwork = studio.syncNetworkAvailability(available, networkId)
        studio.setWindowFocused(hasWindowFocus())
        val reconnected = studio.setForeground(true)
        if (!reconnected && available && studio.state.value.connection.status != "connecting") {
            studio.onNetworkChanged(true, networkId, sameNetworkResume = sameNetwork)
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
        consumeLink(intent, newIntent = true)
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

    private fun consumeLink(intent: Intent, newIntent: Boolean = false) {
        // Reopening the app from Recents, process death, or an app update can redeliver the
        // task's root ACTION_VIEW intent without FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY.
        val replayed = (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        if (!replayed) {
            val profile = intent.getStringExtra(EXTRA_COMPUTER)
            if (profile != null) {
                val scoped = Intent(intent).apply { removeExtra(EXTRA_COMPUTER) }
                val deviceId = intent.getStringExtra(EXTRA_ALERT_DEVICE)
                val completion = if (intent.action == MobileAlertNotifier.ACTION_OPEN_ALERT && deviceId != null &&
                    intent.getStringExtra(MobileAlertNotifier.EXTRA_TARGET_TAB) == "inbox"
                ) DesktopCompletion.parse(intent.getStringExtra(EXTRA_DESKTOP_PROVIDER), intent.getStringExtra(EXTRA_DESKTOP_SESSION))
                else null
                setIntent(Intent(this, MainActivity::class.java))
                studio.openComputerAlert(profile, deviceId) {
                    if (completion != null) studio.openDesktopCompletion(completion) else consumeLink(scoped, newIntent)
                }
                return
            }
            val targetTab = intent.getStringExtra(MobileAlertNotifier.EXTRA_TARGET_TAB)
            val viewUri = intent.dataString.takeIf { intent.action == Intent.ACTION_VIEW }
            val thread = ThreadLink.parse(intent.getStringExtra(EXTRA_THREAD_ID), intent.getStringExtra(EXTRA_APPROVAL_ID), viewUri,
                intent.getStringExtra(EXTRA_THREAD_EPOCH), intent.getStringExtra(EXTRA_APPROVAL_OPENED_SEQ)?.toULongOrNull())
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
                    val digest = PairingUriParser.digest(viewUri)
                    // A warm tap must not overwrite the replay guard for the task's original intent.
                    val rootTask = if (!newIntent && isTaskRoot) taskId else null
                    val lastConsumed = alertPrefs.getString("lastConsumedPairUriHash", null)
                    val lastRedeemed = alertPrefs.getString("lastRedeemedPairUriHash", null)
                    val lastRootTask = alertPrefs.getInt("lastPairRootTask", -1)
                    val open = shouldOpenPairLink(digest, lastConsumed, lastRedeemed, rootTask, lastRootTask)
                    // Bind a suppressed legacy replay to this task so a later new task can retry an unused link.
                    if (rootTask != null && digest != lastRedeemed && (open || lastRootTask == -1)) {
                        alertPrefs.edit().putString("lastConsumedPairUriHash", digest).putInt("lastPairRootTask", rootTask).apply()
                    }
                    if (open) studio.openInvite(viewUri)
                }
            }
        }
        setIntent(Intent(this, MainActivity::class.java))
    }
}
