package com.nocap.mobile.core

fun interface StateCallback {
    fun onStateChanged(handle: Long, version: Long)
}

object NativeCore {
    init { System.loadLibrary("nocap_mobile_core") }

    @JvmStatic external fun nativeCreate(callback: StateCallback): Long
    @JvmStatic external fun nativeConnect(handle: Long, endpoint: String, bearer: String)
    @JvmStatic external fun nativeDisconnect(handle: Long)
    @JvmStatic external fun nativePair(endpoint: String, inviteCode: String, deviceName: String): String
    @JvmStatic external fun nativeSendCommand(handle: Long, commandJson: String): Boolean
    @JvmStatic external fun nativeSelectThread(handle: Long, threadId: String)
    @JvmStatic external fun nativeDrainState(handle: Long): String
    @JvmStatic external fun nativeDestroy(handle: Long)
    // Wakes the reconnect loop after a Wi-Fi/cellular change or a return to foreground.
    @JvmStatic external fun nativeNetworkChanged(handle: Long)
    // Clears the sticky last_error mirrored into the UI state.
    @JvmStatic external fun nativeDismissError(handle: Long)
    // Fetches a read-only transcript preview for an archived Mac session.
    @JvmStatic external fun nativeFetchSessionTranscript(endpoint: String, bearer: String, provider: String, sessionId: String): String
    @JvmStatic external fun nativeVersion(): String
}
