package com.nocap.mobile

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import com.nocap.mobile.core.KeystoreVault

class NocapBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val app = context.applicationContext as NocapApplication
        val settings = app.alertNotifier.settings
        // Only check for a stored frame here. The service opens it off the main thread with retries.
        if (settings.backgroundKeepAlive && KeystoreVault(app).hasPairing()) {
            NocapConnectionService.syncServiceState(app, true, settings)
        }
    }
}
