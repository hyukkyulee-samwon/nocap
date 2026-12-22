package com.nocap.mobile

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Handler
import android.os.Looper

/** Both the activity and foreground service observe the default network on the main thread. */
internal class DefaultNetworkWatcher(private val changed: (Boolean, Long?) -> Unit) : ConnectivityManager.NetworkCallback() {
    private var manager: ConnectivityManager? = null
    private var current: Network? = null
    private var validated = false
    val isAvailable: Boolean get() = manager == null || current != null
    val activeNetworkId: Long? get() = current?.networkHandle

    fun start(context: Context) {
        if (manager != null) return
        val connectivity = context.getSystemService(ConnectivityManager::class.java) ?: return
        try {
            // Skip an initial callback for the already-active network.
            current = connectivity.activeNetwork
            validated = current?.let { connectivity.getNetworkCapabilities(it) }
                ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
            connectivity.registerDefaultNetworkCallback(this, Handler(Looper.getMainLooper()))
            manager = connectivity
        } catch (_: RuntimeException) {
            // The system caps registrations. Core reconnect timers still run.
        }
    }

    fun stop() {
        val connectivity = manager ?: return
        manager = null
        current = null
        validated = false
        try {
            connectivity.unregisterNetworkCallback(this)
        } catch (_: IllegalArgumentException) {
            // Already unregistered.
        }
    }

    override fun onAvailable(network: Network) {
        if (manager == null || network == current) return
        current = network
        validated = false
        changed(true, network.networkHandle)
    }

    override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
        if (network != current) return
        val now = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
        val recovered = now && !validated
        validated = now
        // A captive portal can clear without an onAvailable event.
        if (recovered) changed(true, network.networkHandle)
    }

    override fun onLost(network: Network) {
        if (network != current) return
        current = null
        validated = false
        changed(false, null)
    }
}
