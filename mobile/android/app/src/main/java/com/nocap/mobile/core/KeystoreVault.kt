package com.nocap.mobile.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.security.ProviderException
import java.util.Base64
import javax.crypto.AEADBadTagException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException

@Serializable
internal data class PairingRecord(
    val endpoint: String, val bearerToken: String, val deviceId: String,
    val allowWrite: Boolean = false, val allowApprovals: Boolean = false,
    @SerialName("endpoints") val endpoints: List<String> = emptyList(),
    // Keep notification cursors and unread positions scoped to the original pairing across failover.
    val pairedEndpoint: String = endpoint,
    val profile: String = LEGACY_PROFILE,
    val label: String = "",
) {
    fun allEndpoints(): List<String> = (listOf(endpoint) + endpoints)
        .mapNotNull(PairingUriParser::validEndpointOrNull).distinct()

    fun withEndpoints(active: String?, advertised: List<String>): PairingRecord {
        val primary = PairingUriParser.validEndpointOrNull(active) ?: PairingUriParser.validEndpointOrNull(endpoint)
        val fresh = advertised.mapNotNull(PairingUriParser::validEndpointOrNull)
        // A newly advertised Quick Tunnel supersedes previous temporary hosts. Keep stable fallbacks.
        val saved = allEndpoints()
        val remaining = if (fresh.any(PairingUriParser::isQuickTunnel)) saved.filterNot(PairingUriParser::isQuickTunnel) else saved
        val candidates = (listOfNotNull(primary) + fresh + remaining).distinct()
        if (candidates.isEmpty()) return this
        return copy(endpoint = candidates.first(), endpoints = candidates.drop(1))
    }

    fun samePairing(other: PairingRecord?) = profile == other?.profile && deviceId == other.deviceId && bearerToken == other.bearerToken

    override fun toString() = "PairingRecord(redacted)"
}

/**
 * The stored pairing exists but the Keystore could not open it right now (a busy
 * or restarting Keystore service, a locked provider). The record is kept, so a
 * later attempt can still succeed.
 */
internal class VaultUnavailableException(cause: Throwable) : Exception("Paired device is temporarily unreadable", cause)

internal class KeystoreVault(context: Context) {
    private val preferences = context.getSharedPreferences("paired_device", Context.MODE_PRIVATE)
    private val alias = "com.nocap.mobile.pairing.v1"

    private fun store() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun newKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return generator.generateKey()
    }

    /**
     * Returns the stored pairing, or null when there is none. Only a record that
     * can never be opened again is removed and reported as "not paired": the prefs
     * can outlive the Keystore key (device-to-device transfer, key invalidation),
     * and re-pairing is the only way forward from there. Any other Keystore
     * failure may pass, so the record stays and [VaultUnavailableException] is thrown.
     */
    fun load(): PairingRecord? = computers()?.active

    private fun computers(): PairedComputers? = synchronized(lock) {
        val encoded = preferences.getString("frame", null) ?: return null
        try {
            val keys = store()
            val key = keys.getKey(alias, null) as? SecretKey ?: run {
                // A null key with the alias still present is a provider hiccup, not a lost key.
                if (keys.containsAlias(alias)) throw VaultUnavailableException(IllegalStateException("Keystore returned no key"))
                discard()
                return null
            }
            val bytes = CipherFrame.decrypt(key, Base64.getDecoder().decode(encoded))
            try {
                PairedComputers.decode(bytes.decodeToString())
            } finally { bytes.fill(0) }
        } catch (failure: GeneralSecurityException) {
            if (!failure.isPermanent()) throw VaultUnavailableException(failure)
            // Bad tag or a key the system invalidated for good.
            discard()
            null
        } catch (failure: ProviderException) {
            // AndroidKeyStore reports a busy or restarting service this way.
            if (!failure.isPermanent()) throw VaultUnavailableException(failure)
            discard()
            null
        } catch (_: SerializationException) {
            discard()
            null
        } catch (_: IllegalArgumentException) {
            // Corrupt Base64, a short frame or an endpoint that no longer validates.
            discard()
            null
        }
    }

    // The ciphertext was written under another key, or the system retired this key.
    private fun Throwable.isPermanent(): Boolean =
        generateSequence(this) { it.cause.takeUnless { cause -> cause === it } }.take(8)
            .any { it is AEADBadTagException || it is KeyPermanentlyInvalidatedException }

    // The record is already unusable here, so a failed removal must not turn
    // "pair again" into an error on every launch.
    private fun discard() {
        try { clear() } catch (_: Exception) {}
    }

    fun hasPairing(): Boolean = preferences.contains("frame")

    // Keystore can be briefly unavailable immediately after boot or unlock.
    private suspend fun <T> withRetry(action: () -> T): T = withContext(Dispatchers.IO) {
        repeat(2) {
            try {
                return@withContext action()
            } catch (_: VaultUnavailableException) {
                delay(400)
            }
        }
        action()
    }

    suspend fun loadWithRetry(): PairingRecord? = withRetry(::load)

    suspend fun pairedComputers(): PairedComputers? = withRetry(::computers)

    // Re-pairing and logout can finish while a background snapshot is waiting for the vault.
    suspend fun updateEndpoints(updated: PairingRecord) = withRetry {
        synchronized(lock) {
            val list = computers() ?: return@synchronized
            val stored = list.active
            if (!stored.samePairing(updated)) return@synchronized
            val merged = stored.copy(endpoint = updated.endpoint, endpoints = updated.endpoints)
            if (stored != merged) write(list.replacing(merged))
        }
    }

    fun save(device: PairingRecord, current: () -> Boolean = { true }, add: Boolean = false) = synchronized(lock) {
        if (!current()) return@synchronized
        val list = computers()
        write(when {
            list == null -> PairedComputers(listOf(device))
            add -> list.add(device)
            else -> list.replacing(device)
        })
    }

    fun select(profile: String, current: () -> Boolean): PairingRecord = synchronized(lock) {
        check(current())
        val next = checkNotNull(computers()).select(profile)
        write(next)
        next.active
    }

    fun rename(profile: String, name: String) = synchronized(lock) {
        write(checkNotNull(computers()).named(profile, name))
    }

    fun removeActive(expected: PairingRecord): PairingRecord? = synchronized(lock) {
        val list = computers() ?: return null
        check(expected.samePairing(list.active))
        val next = list.withoutActive()
        if (next == null) clear() else write(next)
        next?.active
    }

    private fun write(list: PairedComputers) {
        val bytes = WireJson.encodeToString(list).encodeToByteArray()
        try {
            val encoded = Base64.getEncoder().encodeToString(seal(bytes))
            val previous = preferences.getString("frame", null)
            if (!preferences.edit().putString("frame", encoded).commit()) {
                // SharedPreferences updates its in-memory map before writing to disk.
                preferences.edit().putString("frame", previous).commit()
                error("Could not save paired device")
            }
        } finally { bytes.fill(0) }
    }

    // A key the system retired can never encrypt again, so a new pairing gets a new key.
    private fun seal(bytes: ByteArray): ByteArray {
        try {
            (store().getKey(alias, null) as? SecretKey)?.let { return CipherFrame.encrypt(it, bytes) }
        } catch (failure: GeneralSecurityException) {
            if (!failure.isPermanent()) throw failure
        }
        return CipherFrame.encrypt(newKey(), bytes)
    }

    fun clear() = synchronized(lock) {
        // Attempt both removals even if a provider fails. Either removal
        // makes the old pairing unusable.
        try {
            check(preferences.edit().clear().commit()) { "Could not remove paired device" }
        } finally {
            store().deleteEntry(alias)
        }
    }

    private companion object { val lock = Any() }
}
