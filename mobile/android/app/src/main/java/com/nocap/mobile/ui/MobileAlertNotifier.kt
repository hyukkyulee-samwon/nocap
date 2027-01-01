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
import android.os.Bundle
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
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.PairingRecord
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.core.WireJson
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException

@Serializable
data class AlertPrefsState(
    val streamId: String? = null,
    val committedSeq: ULong = 0uL,
    val seenIds: List<String> = emptyList(),
    /** An encoded [AlertSeqWindow]. Null right after pairing, and in cursors saved by older versions. */
    val seqWindow: String? = null,
) {
    /** Without a readable window, everything up to [committedSeq] counts as handled. */
    internal val window: AlertSeqWindow
        get() = AlertSeqWindow.decode(seqWindow) ?: AlertSeqWindow.startingAt(committedSeq)
}

data class MobileAlertSettings(
    val notifySessionDone: Boolean = true,
    val notifyQuotaReset: Boolean = true,
    val backgroundKeepAlive: Boolean = false,
    val notifyBankedResetReminder: Boolean = true,
    val bankedResetReminderMinutes: List<Int> = BankedResetReminderRules.DEFAULT_LEAD_MINUTES,
)

// An open settings dialog may predate Stop on the notification or a change in another screen.
internal fun MobileAlertSettings.withAlertSwitches(notifyDone: Boolean?, notifyReset: Boolean?, keepAlive: Boolean?) = copy(
    notifySessionDone = notifyDone ?: notifySessionDone,
    notifyQuotaReset = notifyReset ?: notifyQuotaReset,
    backgroundKeepAlive = keepAlive ?: backgroundKeepAlive,
)

internal fun SessionUi.matchesAlertPairing(current: PairingRecord?, profile: String, deviceId: String?): Boolean =
    paired && pairedProfile == profile && current != null && current.profile == profile &&
        (deviceId == null || (current.deviceId == deviceId && pairedDeviceId == deviceId))

/** A native desktop session has its own ID namespace and is never a harness thread link. */
internal data class DesktopCompletion(val provider: Provider, val sessionId: String) {
    companion object {
        fun from(alert: MobileAlert): DesktopCompletion? {
            if (alert.category != MobileAlertCategory.SessionDone || alert.target.kind != "inbox") return null
            return parse(alert.provider?.wireName, alert.sessionId)
        }

        fun parse(providerName: String?, id: String?): DesktopCompletion? {
            val provider = Provider.entries.firstOrNull { it.wireName == providerName } ?: return null
            if (id.isNullOrBlank() || !id.matches(Regex("[a-zA-Z0-9_][a-zA-Z0-9_-]{0,127}"))) return null
            return DesktopCompletion(provider, id)
        }
    }

    // The first index may arrive later, or a session may have aged out of the recent list.
    // Fetch only the exact transcript in that case. Its ID is not necessarily a CLI resume ID.
    fun preview(recents: List<RemoteRecentSession>): RemoteRecentSession =
        recents.firstOrNull { it.providerKind == provider && it.id == sessionId }
            ?: RemoteRecentSession(id = sessionId, provider = provider.wireName, title = provider.label,
                resumeId = "", cliResumable = false)
}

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

    internal fun enteredAuthRevoked(previous: String, current: String) =
        previous != "auth_revoked" && current == "auth_revoked"

    internal fun sensitive(alert: MobileAlert) =
        alert.target.kind == "bots" || alert.category == MobileAlertCategory.QuotaReset

    internal fun notificationText(alert: MobileAlert, korean: Boolean, privacy: Boolean): Pair<String, String> {
        if (!privacy || !sensitive(alert)) return alertText(alert, korean)
        return when {
            alert.target.kind != "bots" -> if (korean) "사용 한도 알림" to "앱에서 사용 한도를 확인하세요."
                else "Quota update" to "Check your usage limits in the app."
            alert.category == MobileAlertCategory.ApprovalNeeded -> if (korean) "봇 작업 검토 요청" to "앱에서 봇 실행 결과를 확인하세요."
                else "Bot needs your attention" to "A bot task is waiting for your review."
            else -> if (korean) "봇 작업 완료" to "앱에서 실행 결과를 확인하세요."
                else "Bot finished" to "View the run details in the app."
        }
    }

    internal fun reminderText(korean: Boolean) = if (korean) "세션 리마인더" to "나중에 보기로 한 대화를 확인하세요."
        else "Session reminder" to "Return to the conversation you saved for later."

    internal fun completionText(korean: Boolean) = if (korean) "작업 완료" to "응답이 완료되었습니다."
        else "Task finished" to "The reply is ready."

    internal fun alertText(alert: MobileAlert, korean: Boolean): Pair<String, String> {
        if (alert.target.kind != "thread" && alert.target.kind != "inbox") return alert.title to alert.body
        return when (alert.category) {
            MobileAlertCategory.SessionDone -> if (alert.target.kind == "thread" && alert.title == reminderText(true).first) reminderText(korean)
                else completionText(korean)
            MobileAlertCategory.ApprovalNeeded -> if (korean) "승인 요청" to "승인할 요청이 있습니다."
                else "Approval needed" to "A request is waiting for your approval."
            MobileAlertCategory.QuotaReset -> alert.title to alert.body
        }
    }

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

        // The head is not a cutoff: it can run ahead of alerts that are still on their way.
        val window = prev.window
        val candidates = recentAlerts.filter { it.streamId == prev.streamId && window.isNew(it.seq) }
            .distinctBy { it.seq }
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
        // Always saved, even when nothing was new: committedSeq moves with the head and cannot serve as the floor.
        val handled = window.plus(candidates.map { it.seq }).encode()
        return AlertPrefsState(prev.streamId, committed, seen.toList().takeLast(128), handled) to toPost
    }

    internal const val NEEDS_YOU_TAG = "needs_you/"

    internal fun approvalLink(alert: MobileAlert): ThreadLink? {
        val target = alert.target
        if (target.kind != "thread" || target.threadId == null || target.approvalId == null) return null
        return ThreadLink(target.threadId, target.approvalId, target.threadEpoch, alert.approvalOpenedSeq)
    }

    internal fun reconcileApprovals(
        posted: MutableMap<String, ThreadLink>, state: MobileUiState, deviceId: String? = null, cancel: (String) -> Unit,
    ) {
        val entries = posted.entries.iterator()
        while (entries.hasNext()) {
            val entry = entries.next()
            val link = entry.value
            if (link.deviceId != deviceId) continue
            if (link.resolvedBy(state)) {
                cancel(entry.key)
                entries.remove()
            } else if (link.approvalOpenedSeq == null) {
                // On older Macs the first snapshot containing the request gives us a safe lower bound.
                link.readySnapshot(state)?.let { entry.setValue(link.copy(threadEpoch = it.epoch, approvalOpenedSeq = it.seq)) }
            }
        }
    }

    /** One notification per decision, so it can be found again once the decision is made elsewhere. */
    internal fun notificationTag(alert: MobileAlert): String {
        approvalLink(alert)?.let {
            val epoch = it.threadEpoch.orEmpty()
            return "approval/${epoch.length}:$epoch${it.threadId.length}:${it.threadId}/${it.approvalId}"
        }
        val needsYouId = alert.target.needsYouId?.takeIf { alert.target.kind == "bots" && it.isNotBlank() }
        return if (needsYouId != null) NEEDS_YOU_TAG + needsYouId else "alert/${alert.streamId}/${alert.seq}"
    }

    /** Distinct per alert and target, so one notification's extras never replace another's. */
    internal fun tapRequestCode(alert: MobileAlert): Int =
        listOf(alert.streamId, alert.seq, alert.target.kind, alert.target.botId, alert.target.needsYouId).hashCode()

    /**
     * The needs-you notifications to take down, from the [active] tags and their post times. One posted after
     * [asOfMs], when the pending list was requested, may be for a decision that list does not know yet.
     */
    internal fun resolvedNeedsYouTags(
        active: List<Pair<String?, Long>>, pendingIds: Set<String>, asOfMs: Long,
    ): List<String> = active.mapNotNull { (tag, postedAtMs) ->
        tag?.takeIf {
            it.startsWith(NEEDS_YOU_TAG) && postedAtMs < asOfMs && it.removePrefix(NEEDS_YOU_TAG) !in pendingIds
        }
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
        private const val ALERT_ID = 1000
        private const val SENSITIVE = "nocap_sensitive"
        private const val APPROVAL_LINK = "nocap_approval_link"
        private const val KEEP_ALIVE = "backgroundKeepAlive"
        private const val BATTERY_MIGRATED_V2 = "batteryModeMigratedV2"
        private const val PENDING_FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT

        internal fun legacySensitive(channel: String?, tag: String?, title: CharSequence?, body: CharSequence?): Boolean = when (channel) {
            APPROVALS -> tag?.startsWith(MobileAlertRules.NEEDS_YOU_TAG) == true
            SESSION_DONE -> {
                // Chat and inbox completions share the bot channel. The locale may have changed since posting.
                val text = title?.toString() to body?.toString()
                text != MobileAlertRules.completionText(false) && text != MobileAlertRules.completionText(true)
                    && text != MobileAlertRules.reminderText(false) && text != MobileAlertRules.reminderText(true)
            }
            else -> true
        }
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
                NotificationChannel(QUOTA_RESETS, "한도 및 계정 전환 알림 / Quota & account switching", high),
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
        profile: String? = null,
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
            alerts.forEach { post(it, deviceId, profile) }
            drained = DrainedAlerts(key, alertHead, recentAlerts)
        }
    }

    /** Taps issued for the old computer cannot navigate the new one, even if both have the same thread IDs. */
    internal fun clearComputerAlerts() {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        runCatching {
            for (item in manager.activeNotifications) if (item.id == ALERT_ID) manager.cancel(item.tag, ALERT_ID)
        }
        postedApprovals.clear()
    }

    private fun tapIntent(alert: MobileAlert, profile: String?, deviceId: String): PendingIntent {
        val intent = Intent(context, MainActivity::class.java).apply {
            action = ACTION_OPEN_ALERT
            putExtra(MainActivity.EXTRA_COMPUTER, profile)
            if (alert.category == MobileAlertCategory.SessionDone && (alert.target.kind == "thread" || alert.target.kind == "inbox")) {
                putExtra(MainActivity.EXTRA_ALERT_DEVICE, deviceId)
            }
            data = Uri.parse("nocap://alert").buildUpon()
                .appendPath(alert.streamId).appendPath(alert.seq.toString()).build()
            addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            when (alert.target.kind) {
                "thread" -> {
                    putExtra(MainActivity.EXTRA_THREAD_ID, alert.target.threadId)
                    putExtra(MainActivity.EXTRA_APPROVAL_ID, alert.target.approvalId)
                    putExtra(MainActivity.EXTRA_THREAD_EPOCH, alert.target.threadEpoch)
                    putExtra(MainActivity.EXTRA_APPROVAL_OPENED_SEQ, alert.approvalOpenedSeq?.toString())
                }
                "quotas", "inbox" -> {
                    putExtra(EXTRA_TARGET_TAB, alert.target.kind)
                    DesktopCompletion.from(alert)?.let {
                        putExtra(MainActivity.EXTRA_DESKTOP_PROVIDER, it.provider.wireName)
                        putExtra(MainActivity.EXTRA_DESKTOP_SESSION, it.sessionId)
                    }
                }
                "bots" -> {
                    putExtra(EXTRA_TARGET_TAB, alert.target.kind)
                    putExtra(MainActivity.EXTRA_BOT_ID, alert.target.botId)
                    putExtra(MainActivity.EXTRA_NEEDS_YOU_ID, alert.target.needsYouId)
                }
            }
        }
        return PendingIntent.getActivity(context, MobileAlertRules.tapRequestCode(alert), intent, PENDING_FLAGS)
    }

    /** Takes down notifications for decisions the Mac no longer listed as pending when asked at [asOfMs]. */
    internal fun retractResolvedNeedsYou(pendingIds: Set<String>, asOfMs: Long) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        val active = runCatching { manager.activeNotifications }.getOrNull().orEmpty()
            .filter { it.id == ALERT_ID }
            .map { it.tag to it.postTime }
        for (tag in MobileAlertRules.resolvedNeedsYouTags(active, pendingIds, asOfMs)) manager.cancel(tag, ALERT_ID)
    }

    // Recover posted requests after process death without querying Android on every streamed token.
    private val postedApprovals by lazy {
        val active = runCatching { context.getSystemService(NotificationManager::class.java)?.activeNotifications }.getOrNull()
        val links = mutableMapOf<String, ThreadLink>()
        for (item in active.orEmpty()) {
            if (item.id != ALERT_ID) continue
            val tag = item.tag ?: continue
            val raw = item.notification.extras.getString(APPROVAL_LINK) ?: continue
            links[tag] = runCatching { WireJson.decodeFromString<ThreadLink>(raw) }.getOrNull() ?: continue
        }
        links
    }

    internal fun retractResolvedApprovals(state: MobileUiState, deviceId: String) {
        if (state.connection.status != "connected" || postedApprovals.isEmpty()) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        MobileAlertRules.reconcileApprovals(postedApprovals, state, deviceId) { manager.cancel(it, ALERT_ID) }
    }

    internal fun clearSensitiveAlerts() {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        for (item in runCatching { manager.activeNotifications }.getOrNull().orEmpty()) {
            if (item.id != ALERT_ID) continue
            val extras = item.notification.extras
            val sensitive = if (extras.containsKey(SENSITIVE)) extras.getBoolean(SENSITIVE) else legacySensitive(
                item.notification.channelId, item.tag, extras.getCharSequence(Notification.EXTRA_TITLE), extras.getCharSequence(Notification.EXTRA_TEXT),
            )
            if (sensitive) manager.cancel(item.tag, ALERT_ID)
        }
    }

    private fun post(alert: MobileAlert, deviceId: String, profile: String?) {
        if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                context, Manifest.permission.POST_NOTIFICATIONS,
            ) != PackageManager.PERMISSION_GRANTED
        ) return
        val channel = when (alert.category) {
            MobileAlertCategory.SessionDone -> SESSION_DONE
            MobileAlertCategory.ApprovalNeeded -> APPROVALS
            MobileAlertCategory.QuotaReset -> QUOTA_RESETS
        }
        val privacy = prefs.getBoolean("quotasPrivacy", false)
        val korean = context.resources.configuration.locales[0].language == "ko"
        val (title, body) = MobileAlertRules.notificationText(alert, korean, privacy)
        val link = MobileAlertRules.approvalLink(alert)?.copy(deviceId = deviceId)
        val tag = MobileAlertRules.notificationTag(alert)
        val notification = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_nocap)
            .addExtras(Bundle().apply {
                putBoolean(SENSITIVE, !privacy && MobileAlertRules.sensitive(alert))
                if (link != null) putString(APPROVAL_LINK, WireJson.encodeToString(link))
            })
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setWhen(alert.createdAtMs)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(tapIntent(alert, profile, deviceId))
            .build()
        NotificationManagerCompat.from(context).notify(tag, ALERT_ID, notification)
        if (link != null) postedApprovals[tag] = link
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
