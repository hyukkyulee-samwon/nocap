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
    // Pairs while cryptographically proving possession of an existing bearer so Mac replaces the old device row.
    @JvmStatic external fun nativePairReplacing(endpoint: String, inviteCode: String, deviceName: String, replaceBearer: String): String
    // Empty on success, a rejection code on failure. A missing JNI result never confirms a send.
    @JvmStatic external fun nativeSendCommand(handle: Long, commandJson: String): String?
    @JvmStatic external fun nativeSelectThread(handle: Long, threadId: String)
    @JvmStatic external fun nativeWatchSession(handle: Long, provider: String, sessionId: String)
    @JvmStatic external fun nativeDrainState(handle: Long): String
    @JvmStatic external fun nativeLastBootstrapMs(handle: Long): Long
    @JvmStatic external fun nativeRequestApprovalSync(handle: Long): Long
    @JvmStatic external fun nativeDestroy(handle: Long)
    // Wakes the reconnect loop after a Wi-Fi/cellular change or a return to foreground.
    @JvmStatic external fun nativeNetworkChanged(handle: Long)
    @JvmStatic external fun nativeProbeConnection(handle: Long)
    // Switches between foreground responsiveness and low-power background mode.
    @JvmStatic external fun nativeSetPowerMode(handle: Long, background: Boolean)
    // Pauses reconnect retries when the device has no active network.
    @JvmStatic external fun nativeSetNetworkAvailable(handle: Long, available: Boolean)
    // Clears the sticky last_error mirrored into the UI state.
    @JvmStatic external fun nativeDismissError(handle: Long)
    // Fetches a read-only transcript preview for an archived Mac session.
    @JvmStatic external fun nativeFetchSessionTranscript(endpoint: String, bearer: String, provider: String, sessionId: String): String
    // Searches live threads and Mac session transcripts by user prompt, title, or conversation text.
    @JvmStatic external fun nativeSearchSessions(endpoint: String, bearer: String, query: String, provider: String, limit: String, scope: String): String
    @JvmStatic external fun nativeFetchQuotas(endpoint: String, bearer: String, lang: String, range: String): String
    @JvmStatic external fun nativeRefreshQuotas(endpoint: String, bearer: String, accountId: String, lang: String, range: String): String
    @JvmStatic external fun nativeStart5h(endpoint: String, bearer: String, accountId: String, windowId: String, lang: String, range: String): String
    @JvmStatic external fun nativeActivateAccount(endpoint: String, bearer: String, provider: String, accountId: String): String
    @JvmStatic external fun nativeToggleRemoteNotifications(endpoint: String, bearer: String, enabled: Boolean): String
    @JvmStatic external fun nativeFetchBots(endpoint: String, bearer: String): String
    @JvmStatic external fun nativeFetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String
    @JvmStatic external fun nativeDryRunBot(endpoint: String, bearer: String, botId: String): String
    @JvmStatic external fun nativeTriggerBotRun(endpoint: String, bearer: String, botId: String): String
    @JvmStatic external fun nativeCreateChatBot(endpoint: String, bearer: String, threadId: String, draft: String): String
    @JvmStatic external fun nativeToggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String
    @JvmStatic external fun nativeRespondNeedsYou(endpoint: String, bearer: String, itemId: String, actionId: String, note: String): String
    @JvmStatic external fun nativeUploadAttachment(endpoint: String, bearer: String, filePath: String, fileName: String, mime: String): String
    @JvmStatic external fun nativeDownloadAttachment(endpoint: String, bearer: String, attachmentId: String, destPath: String): String
    @JvmStatic external fun nativeVersion(): String
}
