package com.nocap.mobile.ui

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.nocap.mobile.BankedResetReminderRules
import com.nocap.mobile.MainActivity
import com.nocap.mobile.NocapConnectionService
import com.nocap.mobile.R
import com.nocap.mobile.core.AlertCursor
import com.nocap.mobile.core.MobileAlert
import com.nocap.mobile.core.MobileAlertCategory
import com.nocap.mobile.core.WireJson
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException

@Serializable
data class AlertPrefsState(
    val streamId: String? = null,
    val committedSeq: ULong = 0uL,
    val seenIds: List<String> = emptyList(),
)

data class MobileAlertSettings(
    val notifySessionDone: Boolean = true,
    val notifyQuotaReset: Boolean = true,
    val backgroundKeepAlive: Boolean = false,
    val notifyBankedResetReminder: Boolean = true,
    val bankedResetReminderMinutes: List<Int> = BankedResetReminderRules.DEFAULT_LEAD_MINUTES,
)

object MobileAlertRules {
    private const val DEFAULT_FRESHNESS_MS = 30 * 60 * 1000L
    private const val APPROVAL_FRESHNESS_MS = 24 * 60 * 60 * 1000L

    internal fun ongoingText(status: String, korean: Boolean): String = when (status) {
        "connected" -> if (korean) "Mac 연결됨 · 알림 수신 중" else "Connected to Mac · Listening for alerts"
        "connecting", "reconnecting" -> if (korean) "Mac 재연결 중..." else "Reconnecting to Mac..."
        "repair_required" -> if (korean) "Mac 주소 변경됨 · 탭하여 재연결" else "Mac address changed · Tap to re-pair"
        else -> if (korean) "Mac 연결 끊김 · 탭하여 확인" else "Disconnected from Mac · Tap to check"
    }

    internal fun enteredRepair(previous: String, current: String) =
        previous != "repair_required" && current == "repair_required"

    fun evaluate(
        prev: AlertPrefsState,
        alertHead: AlertCursor?,
        recentAlerts: List<MobileAlert>,
        settings: MobileAlertSettings,
        nowMs: Long,
        activeVisibleThreadKey: String?,
        maxFreshnessMs: Long = DEFAULT_FRESHNESS_MS,
    ): Pair<AlertPrefsState, List<MobileAlert>> {
        val last = recentAlerts.lastOrNull()
        if (prev.streamId == null || (alertHead != null && prev.streamId != alertHead.streamId) ||
            (last != null && prev.streamId != last.streamId)
        ) {
            val seedStream = alertHead?.streamId ?: last?.streamId
            val seedSeq = maxOf(alertHead?.seq ?: 0uL, recentAlerts.maxOfOrNull { it.seq } ?: 0uL)
            return AlertPrefsState(seedStream, seedSeq, recentAlerts.takeLast(64).map { it.id }) to emptyList()
        }

        val candidates = recentAlerts.filter { it.streamId == prev.streamId && it.seq > prev.committedSeq }
            .sortedBy { it.seq }
        val committed = maxOf(prev.committedSeq, alertHead?.seq ?: 0uL, candidates.lastOrNull()?.seq ?: 0uL)
        val seen = prev.seenIds.toCollection(LinkedHashSet())
        val toPost = candidates.filter { alert ->
            val cutoff = if (alert.category == MobileAlertCategory.ApprovalNeeded && maxFreshnessMs == DEFAULT_FRESHNESS_MS) {
                APPROVAL_FRESHNESS_MS
            } else {
                maxFreshnessMs
            }
            // Remember even muted, visible or stale alerts if the server later repeats their IDs.
            if (!seen.add(alert.id) || nowMs - alert.createdAtMs > cutoff) return@filter false
            when (alert.category) {
                MobileAlertCategory.SessionDone -> {
                    val target = alert.target
                    val visible = target.kind == "thread" && activeVisibleThreadKey != null &&
                        activeVisibleThreadKey == "${target.threadEpoch.orEmpty()}:${target.threadId.orEmpty()}"
                    settings.notifySessionDone && !visible
                }
                MobileAlertCategory.ApprovalNeeded -> settings.notifySessionDone
                MobileAlertCategory.QuotaReset -> settings.notifyQuotaReset
            }
        }
        return AlertPrefsState(prev.streamId, committed, seen.toList().takeLast(128)) to toPost
    }
}

class MobileAlertNotifier(context: Context) {
    companion object {
        const val ACTION_OPEN_ALERT = "com.nocap.mobile.OPEN_ALERT"
        const val ACTION_STOP_SERVICE = "com.nocap.mobile.STOP_CONNECTION_SERVICE"
        const val EXTRA_TARGET_TAB = "target_tab"
        const val CHANNEL_RESET_REMINDERS = "nocap_reset_reminders"

        private const val BACKGROUND = "nocap_bg_link"
        private const val SESSION_DONE = "nocap_session_done"
        private const val APPROVALS = "nocap_approvals"
        private const val QUOTA_RESETS = "nocap_quota_resets"
        private const val CONNECTION_ALERTS = "nocap_connection_alerts"
        private const val REPAIR_ID = 2
        private const val KEEP_ALIVE = "backgroundKeepAlive"
        private const val BATTERY_MIGRATED_V2 = "batteryModeMigratedV2"
        private const val PENDING_FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    }

    private val context = context.applicationContext
    private val prefs = this.context.getSharedPreferences("nocap_mobile_alerts", Context.MODE_PRIVATE)
    private var repairAlertLatched = false

    init {
        if (!prefs.getBoolean(BATTERY_MIGRATED_V2, false)) {
            prefs.edit()
                .putBoolean(KEEP_ALIVE, false)
                .putBoolean(BATTERY_MIGRATED_V2, true)
                .apply()
        }
    }

    var settings: MobileAlertSettings
        get() = MobileAlertSettings(
            notifySessionDone = prefs.getBoolean("notifySessionDone", true),
            notifyQuotaReset = prefs.getBoolean("notifyQuotaReset", true),
            backgroundKeepAlive = prefs.getBoolean(KEEP_ALIVE, false),
            notifyBankedResetReminder = prefs.getBoolean("notifyBankedResetReminder", true),
            bankedResetReminderMinutes = BankedResetReminderRules.parseLeadMinutesCsv(
                prefs.getString("bankedResetReminderMinutes", null),
            ),
        )
        set(value) {
            prefs.edit()
                .putBoolean("notifySessionDone", value.notifySessionDone)
                .putBoolean("notifyQuotaReset", value.notifyQuotaReset)
                .putBoolean(KEEP_ALIVE, value.backgroundKeepAlive)
                .putBoolean("notifyBankedResetReminder", value.notifyBankedResetReminder)
                .putString("bankedResetReminderMinutes", BankedResetReminderRules.encodeLeadMinutesCsv(value.bankedResetReminderMinutes))
                .apply()
        }

    internal fun disableBackgroundKeepAlive() {
        prefs.edit().putBoolean(KEEP_ALIVE, false).apply()
    }

    fun createChannels() {
        val background = NotificationChannel(BACKGROUND, "백그라운드 연결 / Background Connection", NotificationManager.IMPORTANCE_LOW)
        background.setSound(null, null)
        background.enableVibration(false)
        background.setShowBadge(false)
        val high = NotificationManager.IMPORTANCE_HIGH
        context.getSystemService(NotificationManager::class.java).createNotificationChannels(
            listOf(
                background,
                NotificationChannel(SESSION_DONE, "작업 완료 알림 / Task Completion", high),
                NotificationChannel(APPROVALS, "도구 승인 요청 / Tool Approvals", high),
                NotificationChannel(QUOTA_RESETS, "쿼터 리셋 알림 / Quota Resets", high),
                NotificationChannel(CHANNEL_RESET_REMINDERS, "리셋권 Mac 오픈 리마인드 / Banked Reset Mac Reminders", high),
                NotificationChannel(CONNECTION_ALERTS, "Mac 연결 알림 / Mac connection alerts", high),
            )
        )
    }

    private data class DrainedAlerts(val key: String, val alertHead: AlertCursor?, val recentAlerts: List<MobileAlert>)

    private var drained: DrainedAlerts? = null

    private fun cursorKey(endpoint: String, deviceId: String) = "cursor/${endpoint.length}:$endpoint$deviceId"

    /** True when [drain] already committed exactly these alerts, so running it again could not post or save anything. */
    internal fun isDrained(
        endpoint: String, deviceId: String, alertHead: AlertCursor?, recentAlerts: List<MobileAlert>,
    ): Boolean = synchronized(prefs) {
        drained == DrainedAlerts(cursorKey(endpoint, deviceId), alertHead, recentAlerts)
    }

    /** Drain one paired device's snapshot, including when the OS permission or a category is muted. */
    fun drain(
        endpoint: String,
        deviceId: String,
        alertHead: AlertCursor?,
        recentAlerts: List<MobileAlert>,
        activeVisibleThreadKey: String?,
    ) {
        val key = cursorKey(endpoint, deviceId)
        synchronized(prefs) {
            val stored = prefs.getString(key, null)
            val prev = try {
                stored?.let { WireJson.decodeFromString<AlertPrefsState>(it) } ?: AlertPrefsState()
            } catch (_: SerializationException) {
                AlertPrefsState() // Seed from the snapshot if the saved cursor is unreadable.
            }
            val (next, alerts) = MobileAlertRules.evaluate(
                prev, alertHead, recentAlerts, settings, System.currentTimeMillis(), activeVisibleThreadKey,
            )
            if (next != prev) prefs.edit().putString(key, WireJson.encodeToString(next)).apply()
            alerts.forEach(::post)
            drained = DrainedAlerts(key, alertHead, recentAlerts)
        }
    }

    private fun tapIntent(alert: MobileAlert): PendingIntent {
        val intent = Intent(context, MainActivity::class.java).apply {
            action = ACTION_OPEN_ALERT
            data = Uri.parse("nocap://alert").buildUpon()
                .appendPath(alert.streamId).appendPath(alert.seq.toString()).build()
            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            when (alert.target.kind) {
                "thread" -> {
                    putExtra(MainActivity.EXTRA_THREAD_ID, alert.target.threadId)
                    putExtra(MainActivity.EXTRA_APPROVAL_ID, alert.target.approvalId)
                }
                "quotas", "inbox", "bots" -> putExtra(EXTRA_TARGET_TAB, alert.target.kind)
            }
        }
        return PendingIntent.getActivity(context, 0, intent, PENDING_FLAGS)
    }

    private fun post(alert: MobileAlert) {
        if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                context, Manifest.permission.POST_NOTIFICATIONS,
            ) != PackageManager.PERMISSION_GRANTED
        ) return
        val channel = when (alert.category) {
            MobileAlertCategory.SessionDone -> SESSION_DONE
            MobileAlertCategory.ApprovalNeeded -> APPROVALS
            MobileAlertCategory.QuotaReset -> QUOTA_RESETS
        }
        val notification = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_nocap)
            .setContentTitle(alert.title)
            .setContentText(alert.body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(alert.body))
            .setWhen(alert.createdAtMs)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(tapIntent(alert))
            .build()
        NotificationManagerCompat.from(context).notify("alert/${alert.streamId}/${alert.seq}", 1000, notification)
    }

    private fun openAppIntent(): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        return PendingIntent.getActivity(context, 0, intent, PENDING_FLAGS)
    }

    internal fun connectionChanged(previous: String, current: String) {
        val manager = NotificationManagerCompat.from(context)
        if (current == "connected" || current == "disconnected") {
            repairAlertLatched = false
            manager.cancel(REPAIR_ID)
        }
        if (previous == "repair_required" && current != previous) manager.cancel(REPAIR_ID)
        if (!MobileAlertRules.enteredRepair(previous, current) || repairAlertLatched) return
        repairAlertLatched = true
        if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                context, Manifest.permission.POST_NOTIFICATIONS,
            ) != PackageManager.PERMISSION_GRANTED
        ) return
        val korean = context.resources.configuration.locales[0].language == "ko"
        val body = if (korean) {
            "임시 터널 주소가 바뀌어 연결이 끊겼습니다. 앱을 열어 QR 재스캔 또는 Tailscale 연결을 확인하세요."
        } else {
            "The temporary tunnel address changed. Open the app to rescan the QR code or check your Tailscale connection."
        }
        val notification = NotificationCompat.Builder(context, CONNECTION_ALERTS)
            .setSmallIcon(R.drawable.ic_nocap)
            .setContentTitle(if (korean) "⚠️ Mac 원격 주소 변경됨" else "⚠️ Mac remote address changed")
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .setContentIntent(openAppIntent())
            .build()
        manager.notify(REPAIR_ID, notification)
    }

    internal fun ongoingNotification(status: String = "connected"): Notification {
        val stop = Intent(context, NocapConnectionService::class.java).setAction(ACTION_STOP_SERVICE)
        val korean = context.resources.configuration.locales[0].language == "ko"
        return NotificationCompat.Builder(context, BACKGROUND)
            .setSmallIcon(R.drawable.ic_nocap)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(MobileAlertRules.ongoingText(status, korean))
            .setContentIntent(openAppIntent())
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .addAction(0, if (korean) "백그라운드 알림 끄기" else "Stop", PendingIntent.getService(context, 0, stop, PENDING_FLAGS))
            .build()
    }
}
