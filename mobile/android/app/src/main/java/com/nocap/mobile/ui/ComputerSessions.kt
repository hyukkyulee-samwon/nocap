package com.nocap.mobile.ui

import com.nocap.mobile.core.*
import kotlinx.serialization.json.*

/** Memory only. Navigation always resolves the row again against the chosen computer's live index. */
internal data class ComputerSession(
    val profile: String, val id: String, val provider: Provider, val title: String, val epoch: String?,
    val updatedAt: String?, val status: AgentInboxStatus,
) {
    fun liveOn(current: String?, state: MobileUiState): HarnessThreadSummary? =
        if (current != profile || epoch == null) null else state.threads.firstOrNull {
            it.epoch == epoch && it.threadId == id && it.provider == provider
        }

    fun recentOn(current: String?, state: MobileUiState): RemoteRecentSession? =
        if (current != profile || epoch != null) null else state.recentSessions.firstOrNull {
            it.id == id && it.providerKind == provider
        }
}

internal data class ComputerSummary(val id: String, val name: String)
internal data class ComputerIndex(val rows: List<ComputerSession>, val at: Long = System.currentTimeMillis())

internal fun computerIndex(profile: String, state: MobileUiState): ComputerIndex {
    val groups = SessionGroups(state, emptySet(), "", knownProvidersOnly = true)
    val rows = groups.sections(SessionView.Recent).flatMap { it.entries }.mapNotNull { entry ->
        when (entry) {
            is SessionEntry.Live -> entry.thread.let {
                ComputerSession(profile, it.threadId, it.provider, it.title, it.epoch, it.updatedAt, entry.status)
            }
            is SessionEntry.Mac -> entry.session.let {
                ComputerSession(profile, it.id, it.providerKind ?: return@mapNotNull null, it.title, null, it.updatedAt, entry.status)
            }
        }
    }
    return ComputerIndex(rows)
}

internal fun JsonObject.computerDeviceId() =
    ((this["device"] as? JsonObject)?.get("device_id") as? JsonPrimitive)?.takeIf { it.isString }?.content

/** A partial response or a different pairing must not overwrite the last known index. */
internal fun computerBootstrap(record: PairingRecord, json: JsonObject): ComputerIndex? {
    if (json.computerDeviceId() != record.deviceId) return null
    val threads = json["threads"] as? JsonArray ?: return null
    val recents = json["recent_sessions"] as? JsonArray ?: return null
    return computerIndex(record.profile, MobileUiState(
        threads = threads.mapNotNull { runCatching { WireJson.decodeFromJsonElement<HarnessThreadSummary>(it) }.getOrNull() },
        recentSessions = recents.mapNotNull { runCatching { WireJson.decodeFromJsonElement<RemoteRecentSession>(it) }.getOrNull() },
    ))
}

/** A denied request or a mismatched pairing must never fall back to cached session names. */
internal fun computerAccessDenied(status: Int, error: String?, deviceId: String? = null, received: String? = null) =
    status == 401 || status == 403 || error == "auth_revoked" || error == "unauthorized" ||
        (status == 200 && received != null && received != deviceId)
