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
    val backgroundKeepAlive: Boolean = true,
)

object MobileAlertRules {
    private const val DEFAULT_FRESHNESS_MS = 30 * 60 * 1000L
    private const val APPROVAL_FRESHNESS_MS = 24 * 60 * 60 * 1000L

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

        private const val BACKGROUND = "nocap_bg_link"
        private const val SESSION_DONE = "nocap_session_done"
        private const val APPROVALS = "nocap_approvals"
        private const val QUOTA_RESETS = "nocap_quota_resets"
        private const val KEEP_ALIVE = "backgroundKeepAlive"
        private const val PENDING_FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    }

    private val context = context.applicationContext
    private val prefs = this.context.getSharedPreferences("nocap_mobile_alerts", Context.MODE_PRIVATE)

    var settings: MobileAlertSettings
        get() = MobileAlertSettings(
            notifySessionDone = prefs.getBoolean("notifySessionDone", true),
            notifyQuotaReset = prefs.getBoolean("notifyQuotaReset", true),
            backgroundKeepAlive = prefs.getBoolean(KEEP_ALIVE, true),
        )
        set(value) {
            prefs.edit()
                .putBoolean("notifySessionDone", value.notifySessionDone)
                .putBoolean("notifyQuotaReset", value.notifyQuotaReset)
                .putBoolean(KEEP_ALIVE, value.backgroundKeepAlive)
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
            )
        )
    }

    /** Drain one paired device's snapshot, including when the OS permission or a category is muted. */
    fun drain(
        endpoint: String,
        deviceId: String,
        alertHead: AlertCursor?,
        recentAlerts: List<MobileAlert>,
        activeVisibleThreadKey: String?,
    ) {
        val key = "cursor/${endpoint.length}:$endpoint$deviceId"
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
                "quotas", "inbox" -> putExtra(EXTRA_TARGET_TAB, alert.target.kind)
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

    internal fun ongoingNotification(): Notification {
        val stop = Intent(context, NocapConnectionService::class.java).setAction(ACTION_STOP_SERVICE)
        val korean = context.resources.configuration.locales[0].language == "ko"
        return NotificationCompat.Builder(context, BACKGROUND)
            .setSmallIcon(R.drawable.ic_nocap)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(if (korean) "페어링된 Mac의 알림을 수신 중입니다" else "Listening for alerts from your paired Mac")
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .addAction(0, if (korean) "백그라운드 알림 끄기" else "Stop", PendingIntent.getService(context, 0, stop, PENDING_FLAGS))
            .build()
    }
}
