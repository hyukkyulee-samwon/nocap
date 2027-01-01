package com.nocap.mobile.core

import java.io.File
import java.net.URI
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject

/** Only the pre-multihost pairing may use the original app-private draft and attachment paths. */
internal const val LEGACY_PROFILE = "legacy"
internal fun String.requireProfile(): String = also {
    require(it == LEGACY_PROFILE || it.matches(Regex("[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}")))
}

internal fun draftPath(root: File, profile: String) = if (profile == LEGACY_PROFILE) File(root, "drafts.json")
    else File(root, "computers/" + profile.requireProfile() + "/drafts.json")
internal fun attachmentPath(root: File, profile: String) = if (profile == LEGACY_PROFILE) File(root, "attachments")
    else File(root, "computers/" + profile.requireProfile() + "/attachments")

internal val PairingRecord.computerName: String get() = label.takeIf { it.isNotBlank() }
    ?: runCatching { URI(pairedEndpoint).authority }.getOrNull() ?: "Mac"

/** Serialized exclusively inside KeystoreVault's authenticated ciphertext. First is the active computer. */
@Serializable
internal class PairedComputers(val records: List<PairingRecord>) {
    val active get() = records.first()

    init {
        require(records.isNotEmpty() && records.distinctBy { it.profile }.size == records.size)
        for (item in records) {
            item.profile.requireProfile()
            PairingUriParser.validateEndpoint(item.endpoint)
            require(item.deviceId.isNotBlank() && item.bearerToken.isNotBlank())
        }
    }

    fun add(record: PairingRecord) = PairedComputers(listOf(record) + records)
    fun select(profile: String) = PairedComputers(listOf(records.single { it.profile == profile }) + records.filter { it.profile != profile })
    fun replacing(record: PairingRecord) = PairedComputers(listOf(record) + records.drop(1))
    fun withoutActive() = records.drop(1).takeIf { it.isNotEmpty() }?.let(::PairedComputers)
    fun named(profile: String, name: String) = PairedComputers(records.map {
        if (it.profile == profile) it.copy(label = name.trim().take(48)) else it
    })

    override fun toString() = "PairedComputers(redacted)"

    companion object {
        fun decode(text: String): PairedComputers {
            val json = WireJson.parseToJsonElement(text).jsonObject
            return if ("records" in json) WireJson.decodeFromJsonElement<PairedComputers>(json)
                else PairedComputers(listOf(WireJson.decodeFromJsonElement<PairingRecord>(json)))
        }
    }
}
