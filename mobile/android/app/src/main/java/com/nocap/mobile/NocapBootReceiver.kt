package com.nocap.mobile

import android.app.AlarmManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.nocap.mobile.core.KeystoreVault

class NocapBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val startup = when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED -> true
            Intent.ACTION_TIME_CHANGED, Intent.ACTION_TIMEZONE_CHANGED,
            AlarmManager.ACTION_SCHEDULE_EXACT_ALARM_PERMISSION_STATE_CHANGED -> false
            else -> return
        }
        val app = context.applicationContext as NocapApplication
        // Only check for a stored frame here. The service opens it off the main thread with retries.
        if (!KeystoreVault(app).hasPairing()) {
            BankedResetReminderScheduler.clearAll(app)
            return
        }
        val settings = app.alertNotifier.settings
        BankedResetReminderScheduler.rescheduleFromPrefs(app, settings)
        if (startup && settings.backgroundKeepAlive) {
            NocapConnectionService.syncServiceState(app, true, settings)
        }
    }
}
