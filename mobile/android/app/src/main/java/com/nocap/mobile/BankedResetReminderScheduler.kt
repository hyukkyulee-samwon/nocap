package com.nocap.mobile

import android.Manifest
import android.app.AlarmManager
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.service.notification.StatusBarNotification
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.nocap.mobile.core.KeystoreVault
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteQuotas
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.MobileAlertSettings
import java.time.DateTimeException
import java.time.Instant
import java.time.LocalDate
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import java.util.UUID
import kotlinx.serialization.Serializable

/** The only quota data needed to render a reminder while the Mac is offline. */
@Serializable
data class BankedResetReminderTarget(
    val targetKey: String,
    val providerName: String,
    val accountLabel: String,
    val creditLabel: String,
    val expiresAtMs: Long,
    val creditCount: Int = 1,
    val triggerAtMs: Long? = null,
    val isAutoRedeemArmed: Boolean = false,
    val skipReason: String? = null,
) {
    val deadlineAtMs: Long get() = minOf(triggerAtMs ?: expiresAtMs, expiresAtMs)
}

@Serializable
data class BankedResetReminderAlarm(
    val targetKey: String,
    val leadMinutes: Int,
    val fireAtMs: Long,
)

object BankedResetReminderRules {
    val DEFAULT_LEAD_MINUTES: List<Int> = listOf(60, 30, 15, 3)
    val PRESET_LEAD_MINUTES: List<Int> = listOf(120, 60, 30, 15, 10, 5, 3, 1)
    const val MIN_LEAD_MINUTES: Int = 1
    const val MAX_LEAD_MINUTES: Int = 1440
    const val MAX_REGISTERED_OS_ALARMS: Int = 64
    const val MAX_EARLY_DELIVERY_MS: Long = 60_000L

    fun normalizeLeadMinutes(minutes: Collection<Int>): List<Int> =
        minutes.filter { it in MIN_LEAD_MINUTES..MAX_LEAD_MINUTES }.distinct().sortedDescending()

    fun parseLeadMinutesCsv(raw: String?): List<Int> {
        if (raw == null) return DEFAULT_LEAD_MINUTES
        return normalizeLeadMinutes(raw.split(',').mapNotNull { it.trim().toIntOrNull() })
    }

    fun encodeLeadMinutesCsv(minutes: Collection<Int>): String =
        normalizeLeadMinutes(minutes).joinToString(",")

    private fun timestamp(raw: String?, zone: ZoneId): Long? {
        val iso = raw?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        return try {
            when {
                iso.length == 10 -> LocalDate.parse(iso).atStartOfDay(zone).toInstant()
                iso.endsWith('Z') -> Instant.parse(iso)
                else -> OffsetDateTime.parse(iso).toInstant()
            }.toEpochMilli()
        } catch (_: DateTimeException) {
            null
        } catch (_: ArithmeticException) {
            null
        }
    }

    private fun expiryBucket10m(effectiveExpiresMs: Long): Long =
        ((effectiveExpiresMs / 1000L) + 300L) / 600L

    private fun accountKey(provider: Provider?, id: String?, label: String): String {
        // Keep raw IDs and fallback email labels out of intent URIs and notification tags.
        val identity = id?.takeIf { it.isNotBlank() } ?: label.trim().lowercase()
        return "${provider?.name?.lowercase() ?: "unknown"}/${UUID.nameUUIDFromBytes(identity.toByteArray())}"
    }

    fun extractTargets(
        quotas: RemoteQuotas?,
        nowMs: Long = 0L,
        zone: ZoneId = ZoneId.systemDefault(),
    ): List<BankedResetReminderTarget> {
        if (quotas == null) return emptyList()
        val status = quotas.autoRedeemStatus?.takeIf { it.armedCount > 0 }
        val nextTrigger = timestamp(status?.nextTriggerAt, zone)
        val nextExpiry = timestamp(status?.nextExpiresAt, zone)
        val next = status?.takeIf { nextTrigger != null || nextExpiry != null }
        val nextBucket = nextExpiry?.let(::expiryBucket10m)
        val nextAccount = next?.nextAccountLabel.orEmpty().trim()
        val nextCredit = next?.nextCreditLabel.orEmpty().trim()
        val accounts = quotas.accounts.filter { it.enabled }
        val matchingAccounts = accounts.filter {
            it.provider == next?.nextProvider && it.label.trim().equals(nextAccount, ignoreCase = true)
        }

        val targets = linkedMapOf<String, BankedResetReminderTarget>()
        var matchedKey: String? = null
        var bestScore = 0
        for (account in accounts) {
            if (account.bankedResets.isEmpty()) continue
            val key = accountKey(account.provider, account.id, account.label)
            val matchesAccount = account in matchingAccounts
            for (credit in account.bankedResets) {
                val nominal = timestamp(credit.expiresAt, zone)
                val effective = timestamp(credit.effectiveExpiresAt, zone)
                val expiry = listOfNotNull(nominal, effective).minOrNull() ?: continue
                val bucket = expiryBucket10m(expiry)
                val targetKey = "$key/$bucket"
                val existing = targets[targetKey]
                targets[targetKey] = if (existing == null) {
                    BankedResetReminderTarget(
                        targetKey, account.providerName.ifBlank { account.provider.label },
                        account.label, credit.label, expiry,
                    )
                } else {
                    existing.copy(
                        expiresAtMs = minOf(existing.expiresAtMs, expiry),
                        creditCount = existing.creditCount + 1,
                    )
                }

                if (matchesAccount) {
                    // Mac reports the nominal expiry even if a subscription ends earlier.
                    // Prefer a bucket match over a reused credit label on another grant.
                    val sameExpiry = nextBucket != null &&
                        (nextBucket == bucket || nominal?.let(::expiryBucket10m) == nextBucket)
                    val sameLabel = nextCredit.isNotEmpty() && nextCredit == credit.label.trim()
                    val score = (if (sameExpiry) 2 else 0) + (if (sameLabel) 1 else 0)
                    if (score > bestScore) {
                        matchedKey = targetKey
                        bestScore = score
                    }
                }
            }
        }

        if (next != null) {
            val account = matchingAccounts.singleOrNull()
            val expiry = nextExpiry ?: requireNotNull(nextTrigger)
            val key = matchedKey ?: "${accountKey(next.nextProvider, account?.id, nextAccount)}/${expiryBucket10m(expiry)}"
            val target = targets[key] ?: BankedResetReminderTarget(
                key, next.nextProvider?.label ?: "nocap", nextAccount, nextCredit, expiry,
            )
            targets[key] = target.copy(
                creditLabel = nextCredit.ifBlank { target.creditLabel },
                triggerAtMs = nextTrigger,
                isAutoRedeemArmed = true,
                skipReason = next.nextSkipReason,
            )
        }
        return targets.values.filter { it.expiresAtMs > nowMs }
            .sortedWith(compareBy({ it.deadlineAtMs }, { it.targetKey }))
    }

    fun firedId(targetKey: String, leadMinutes: Int): String = "$targetKey/$leadMinutes"

    /**
     * Past leads are skipped unless they are in [pendingIds]: those were registered with the OS but
     * not delivered yet, which is routine for inexact alarms, so dropping them would lose the reminder.
     * They stay until the reset expires, because the Mac can still redeem it after the trigger time.
     */
    fun planAlarms(
        targets: List<BankedResetReminderTarget>,
        settings: MobileAlertSettings,
        nowMs: Long,
        firedIds: Set<String> = emptySet(),
        maxAlarms: Int = MAX_REGISTERED_OS_ALARMS,
        pendingIds: Set<String> = emptySet(),
    ): List<BankedResetReminderAlarm> {
        if (!settings.notifyBankedResetReminder || maxAlarms <= 0) return emptyList()
        val leads = normalizeLeadMinutes(settings.bankedResetReminderMinutes)
        if (leads.isEmpty()) return emptyList()

        val alarms = mutableListOf<BankedResetReminderAlarm>()
        for (target in targets) {
            if (target.expiresAtMs <= nowMs) continue
            for (minutes in leads) {
                val fireAtMs = target.deadlineAtMs - minutes * 60_000L
                val id = firedId(target.targetKey, minutes)
                if (id !in firedIds && (fireAtMs > nowMs || id in pendingIds)) {
                    alarms.add(BankedResetReminderAlarm(target.targetKey, minutes, fireAtMs))
                }
            }
        }
        return alarms.sortedWith(compareBy({ it.fireAtMs }, { it.targetKey }, { it.leadMinutes })).take(maxAlarms)
    }

    /**
     * Returns the updated fired map and the slots to show, at most one per target.
     * [triggered] counts as due up to [MAX_EARLY_DELIVERY_MS] early. Beyond that, the clock or the
     * deadline moved while it was in flight, so it stays unfired and replanning registers it again.
     */
    fun consumeDueAlarms(
        registered: List<BankedResetReminderAlarm>,
        triggered: BankedResetReminderAlarm?,
        fired: Map<String, Long>,
        nowMs: Long,
        retentionMs: Long = 14L * 24 * 60 * 60 * 1000,
    ): Pair<Map<String, Long>, List<BankedResetReminderAlarm>> {
        val prunedFired = fired.filterValues { it >= nowMs - retentionMs }
        if (triggered == null || triggered !in registered) return prunedFired to emptyList()

        // Consume every overdue slot together, or replanning would deliver each one separately.
        val due = registered.filter {
            it.fireAtMs <= nowMs || (it == triggered && it.fireAtMs - nowMs <= MAX_EARLY_DELIVERY_MS)
        }
        val fresh = due.filter { firedId(it.targetKey, it.leadMinutes) !in prunedFired }
        val updatedFired = prunedFired + fresh.associate { firedId(it.targetKey, it.leadMinutes) to nowMs }
        // Doze can batch several leads for one target. Show only the most urgent one.
        val urgent = fresh.groupBy { it.targetKey }.values.map { slots -> slots.minBy { it.leadMinutes } }
        return updatedFired to urgent
    }

    fun formatLeadDuration(minutes: Int, korean: Boolean): String {
        val hours = minutes / 60
        val rest = minutes % 60
        return buildList {
            if (hours > 0) add(if (korean) "${hours}시간" else "${hours}h")
            if (rest != 0 || hours == 0) add(if (korean) "${rest}분" else "${rest}m")
        }.joinToString(" ")
    }

    fun buildNotificationCopy(
        target: BankedResetReminderTarget,
        leadMinutes: Int,
        nowMs: Long,
        korean: Boolean,
        privacy: Boolean = false,
        zone: ZoneId = ZoneId.systemDefault(),
    ): Pair<String, String> {
        val clock = DateTimeFormatter.ofPattern("HH:mm", Locale.ROOT).withZone(zone)
        val trigger = target.triggerAtMs
        val expiry = clock.format(Instant.ofEpochMilli(target.expiresAtMs))
        // The Mac schedules from the nominal expiry, so a reset cut off by the subscription can expire first.
        val autoFirst = trigger != null && trigger <= target.expiresAtMs
        val expiresFirst = trigger != null && !autoFirst
        // An inexact alarm can arrive late. Never promise more time than remains.
        val left = ((target.deadlineAtMs - nowMs + 59_999L) / 60_000L).coerceIn(0L, leadMinutes.toLong())
        val duration = formatLeadDuration(left.toInt(), korean)
        val title = when {
            left == 0L && korean -> "💻 리셋권을 지금 확인하세요 — Mac을 열어두세요"
            left == 0L -> "💻 Check your banked reset now — Open your Mac"
            korean && autoFirst -> "💻 리셋권 사용 ${duration} 전 — Mac을 열어두세요"
            korean -> "💻 리셋권 만료 ${duration} 전 — Mac을 열어두세요"
            autoFirst -> "💻 Banked reset in $duration — Open your Mac"
            else -> "💻 Banked reset expires in $duration — Open your Mac"
        }
        val account = target.accountLabel.trim()
        // The credit label and skip reason are free text from the Mac, so privacy hides them too.
        val credit = target.creditLabel.takeUnless { privacy || it.isBlank() }
            ?: if (korean) "리셋권" else "Banked reset"
        val body = buildString {
            append(target.providerName)
            if (account.isNotBlank()) append(" · ").append(if (privacy) "•••" else account)
            append(" · ").append(credit)
            if (target.creditCount > 1) append(" ×${target.creditCount}")
            appendLine()
            if (autoFirst) {
                append(if (korean) "자동 사용 " else "Auto-redeem ")
                append(clock.format(Instant.ofEpochMilli(trigger))).append(" · ")
            }
            append(if (korean) "만료 $expiry" else "Expires $expiry")
            appendLine()
            append(
                when {
                    expiresFirst && korean -> "자동 사용 전에 만료됩니다. Mac에서 직접 사용하세요."
                    expiresFirst -> "It expires before auto-redeem. Redeem it on your Mac."
                    target.isAutoRedeemArmed && korean -> "Mac을 깨우고 잠자기 모드를 해제해 두세요."
                    target.isAutoRedeemArmed -> "Wake your Mac and keep it awake."
                    korean -> "Mac을 열어 만료 전에 리셋권을 확인하거나 사용하세요."
                    else -> "Open your Mac to check or redeem it before it expires."
                },
            )
            target.skipReason?.takeUnless { privacy || expiresFirst || it.isBlank() }?.let {
                appendLine()
                append(if (korean) "자동 사용을 건너뛸 수 있어요 · " else "May skip auto-redeem · ").append(it)
            }
        }
        return title to body
    }
}

private const val ACTION_REMINDER = "com.nocap.mobile.BANKED_RESET_REMINDER"
private const val NOTIFICATION_TAG = "banked_reset_reminder/"
private const val PENDING_FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT

private fun reminderUri(slot: BankedResetReminderAlarm): Uri =
    Uri.parse("nocap://banked-reset-reminder").buildUpon()
        .appendQueryParameter("target", slot.targetKey)
        .appendQueryParameter("lead", slot.leadMinutes.toString())
        .build()

object BankedResetReminderScheduler {
    private const val PREFS = "nocap_banked_reset_reminders"
    private const val STATE = "state"
    private const val FIRED_RETENTION_MS = 14L * 24 * 60 * 60 * 1000

    @Serializable
    private data class State(
        val targets: List<BankedResetReminderTarget> = emptyList(),
        val registered: List<BankedResetReminderAlarm> = emptyList(),
        val fired: Map<String, Long> = emptyMap(),
    )

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun SharedPreferences.load(): State {
        val raw = getString(STATE, null) ?: return State()
        return try {
            WireJson.decodeFromString<State>(raw)
        } catch (_: IllegalArgumentException) {
            State()
        }
    }

    private fun SharedPreferences.save(state: State) {
        edit().putString(STATE, WireJson.encodeToString(state)).apply()
    }

    @Synchronized
    fun syncFromQuotas(
        context: Context,
        quotas: RemoteQuotas?,
        settings: MobileAlertSettings,
        nowMs: Long = System.currentTimeMillis(),
    ) {
        if (quotas == null) return rescheduleFromPrefs(context, settings, nowMs)
        val targets = BankedResetReminderRules.extractTargets(quotas, nowMs)
        schedule(context, prefs(context).load(), targets, settings, nowMs)
    }

    @Synchronized
    fun rescheduleFromPrefs(
        context: Context,
        settings: MobileAlertSettings,
        nowMs: Long = System.currentTimeMillis(),
    ) {
        val state = prefs(context).load()
        schedule(context, state, state.targets.filter { it.expiresAtMs > nowMs }, settings, nowMs)
    }

    private fun schedule(
        context: Context,
        state: State,
        targets: List<BankedResetReminderTarget>,
        settings: MobileAlertSettings,
        nowMs: Long,
    ) {
        val fired = state.fired.filterValues { it >= nowMs - FIRED_RETENTION_MS }
        val pendingIds = state.registered.mapTo(HashSet()) {
            BankedResetReminderRules.firedId(it.targetKey, it.leadMinutes)
        }
        val planned = BankedResetReminderRules.planAlarms(
            targets, settings, nowMs, fired.keys, pendingIds = pendingIds,
        )
        val alarmManager: AlarmManager? = context.getSystemService(AlarmManager::class.java)
        val wanted = planned.toHashSet()
        state.registered.filterNot { it in wanted }.forEach { cancel(context, alarmManager, it) }

        val registered: List<BankedResetReminderAlarm> = if (alarmManager == null) {
            emptyList()
        } else {
            // Reinstall even unchanged slots after boot, time changes or an exact alarm permission grant.
            val canScheduleExact = Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
                runCatching { alarmManager.canScheduleExactAlarms() }.getOrDefault(false)
            planned.filter { slot ->
                val pi = PendingIntent.getBroadcast(context, 0, alarmIntent(context, slot), PENDING_FLAGS)
                register(alarmManager, slot.fireAtMs, pi, canScheduleExact)
            }
        }
        val updated = State(targets, registered, fired)
        if (updated != state) prefs(context).save(updated)

        val activeKeys = if (settings.notifyBankedResetReminder && settings.bankedResetReminderMinutes.isNotEmpty()) {
            targets.mapTo(mutableSetOf()) { it.targetKey }
        } else emptySet()
        if (state.targets.any { it.targetKey !in activeKeys }) {
            cancelNotifications(context, activeKeys)
        }
    }

    private fun alarmIntent(context: Context, slot: BankedResetReminderAlarm) =
        Intent(context, BankedResetReminderReceiver::class.java)
            .setAction(ACTION_REMINDER)
            .setData(reminderUri(slot))

    private fun register(
        alarmManager: AlarmManager,
        fireAtMs: Long,
        pi: PendingIntent,
        canScheduleExact: Boolean,
    ): Boolean {
        if (canScheduleExact) {
            try {
                alarmManager.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, fireAtMs, pi)
                return true
            } catch (_: SecurityException) {
                // Access can be revoked between checking and scheduling.
            } catch (_: IllegalStateException) {
                // Some devices reject exact alarms even when access was granted.
            }
        }
        try {
            alarmManager.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, fireAtMs, pi)
            return true
        } catch (_: SecurityException) {
            // Do not advertise a slot that the OS rejected.
        } catch (_: IllegalStateException) {
            // The system alarm limit can also reject inexact alarms.
        }
        pi.cancel()
        return false
    }

    private fun cancel(context: Context, alarmManager: AlarmManager?, slot: BankedResetReminderAlarm) {
        val pi = PendingIntent.getBroadcast(
            context, 0, alarmIntent(context, slot), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_NO_CREATE,
        ) ?: return
        if (alarmManager != null) runCatching { alarmManager.cancel(pi) }
        pi.cancel()
    }

    private fun cancelNotifications(context: Context, keep: Set<String>) {
        val manager: NotificationManager =
            context.getSystemService(NotificationManager::class.java) ?: return
        val active = runCatching { manager.activeNotifications }
            .getOrDefault(emptyArray<StatusBarNotification>())
        for (notification in active) {
            val tag = notification.tag ?: continue
            if (tag.startsWith(NOTIFICATION_TAG) && tag.removePrefix(NOTIFICATION_TAG) !in keep) {
                manager.cancel(tag, notification.id)
            }
        }
    }

    /** Dismiss visible reminders without changing the scheduled alarms. */
    @Synchronized
    fun clearPosted(context: Context) = cancelNotifications(context, emptySet())

    @Synchronized
    fun clearAll(context: Context) {
        val prefs = prefs(context)
        val alarmManager: AlarmManager? = context.getSystemService(AlarmManager::class.java)
        prefs.load().registered.forEach { cancel(context, alarmManager, it) }
        prefs.edit().clear().apply()
        clearPosted(context)
    }

    @Synchronized
    fun nextScheduledReminderAtMs(context: Context, nowMs: Long = System.currentTimeMillis()): Long? {
        val settings = (context.applicationContext as? NocapApplication)?.alertNotifier?.settings
            ?: MobileAlertNotifier(context).settings
        if (!settings.notifyBankedResetReminder ||
            BankedResetReminderRules.normalizeLeadMinutes(settings.bankedResetReminderMinutes).isEmpty()
        ) return null
        return prefs(context).load().registered.map { it.fireAtMs }.filter { it > nowMs }.minOrNull()
    }

    @Synchronized
    internal fun takeDue(
        context: Context,
        data: Uri,
        nowMs: Long,
    ): List<Pair<BankedResetReminderTarget, BankedResetReminderAlarm>> {
        val prefs = prefs(context)
        val state = prefs.load()
        val triggered = state.registered.firstOrNull { reminderUri(it) == data }
        val (fired, due) = BankedResetReminderRules.consumeDueAlarms(
            state.registered, triggered, state.fired, nowMs, FIRED_RETENTION_MS,
        )
        if (fired != state.fired) prefs.save(state.copy(fired = fired))
        val byKey = state.targets.associateBy { it.targetKey }
        return due.mapNotNull { slot ->
            byKey[slot.targetKey]?.let { it to slot }
        }
    }
}

class BankedResetReminderReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != ACTION_REMINDER) return
        val app = context.applicationContext as NocapApplication
        if (!KeystoreVault(app).hasPairing()) {
            BankedResetReminderScheduler.clearAll(app)
            return
        }
        val data = intent.data ?: return
        val nowMs = System.currentTimeMillis()
        val settings = app.alertNotifier.settings
        // Even a stale or already consumed broadcast must replan the remaining alarms.
        try {
            val due = BankedResetReminderScheduler.takeDue(app, data, nowMs)
            if (due.isEmpty() || !settings.notifyBankedResetReminder) return
            if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(
                    app, Manifest.permission.POST_NOTIFICATIONS,
                ) != PackageManager.PERMISSION_GRANTED
            ) return
            val korean = app.resources.configuration.locales[0].language == "ko"
            val privacy = app.getSharedPreferences("nocap_mobile_alerts", Context.MODE_PRIVATE)
                .getBoolean("quotasPrivacy", false)
            app.alertNotifier.createChannels()
            val manager = NotificationManagerCompat.from(app)
            for ((target, slot) in due) {
                if (slot.leadMinutes !in settings.bankedResetReminderMinutes ||
                    nowMs >= maxOf(target.deadlineAtMs, target.expiresAtMs)
                ) continue
                val (title, body) = BankedResetReminderRules.buildNotificationCopy(
                    target, slot.leadMinutes, nowMs, korean, privacy,
                )
                val tap = Intent(app, MainActivity::class.java).apply {
                    action = MobileAlertNotifier.ACTION_OPEN_ALERT
                    setData(reminderUri(slot))
                    putExtra(MobileAlertNotifier.EXTRA_TARGET_TAB, "quotas")
                    addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                }
                val builder = NotificationCompat.Builder(app, MobileAlertNotifier.CHANNEL_RESET_REMINDERS)
                    .setSmallIcon(R.drawable.ic_nocap)
                    .setContentTitle(title)
                    .setContentText(body)
                    .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                    .setPriority(NotificationCompat.PRIORITY_HIGH)
                    .setCategory(NotificationCompat.CATEGORY_REMINDER)
                    .setVisibility(
                        if (privacy) NotificationCompat.VISIBILITY_PUBLIC else NotificationCompat.VISIBILITY_PRIVATE,
                    )
                    .setAutoCancel(true)
                    .setTimeoutAfter((target.expiresAtMs - nowMs).coerceAtLeast(60_000L))
                    .setContentIntent(PendingIntent.getActivity(app, 0, tap, PENDING_FLAGS))
                if (!privacy) {
                    // Lock screens that hide sensitive content still show the headline, without the account.
                    val (publicTitle, publicBody) = BankedResetReminderRules.buildNotificationCopy(
                        target, slot.leadMinutes, nowMs, korean, privacy = true,
                    )
                    val publicNotification =
                        NotificationCompat.Builder(app, MobileAlertNotifier.CHANNEL_RESET_REMINDERS)
                            .setSmallIcon(R.drawable.ic_nocap)
                            .setContentTitle(publicTitle)
                            .setContentText(publicBody)
                            .setStyle(NotificationCompat.BigTextStyle().bigText(publicBody))
                            .setCategory(NotificationCompat.CATEGORY_REMINDER)
                            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                            .build()
                    builder.setPublicVersion(publicNotification)
                }
                manager.notify("$NOTIFICATION_TAG${target.targetKey}", 1001, builder.build())
            }
        } catch (_: SecurityException) {
            // Notification access may have changed since the permission check.
        } finally {
            BankedResetReminderScheduler.rescheduleFromPrefs(app, settings, nowMs)
        }
    }
}
