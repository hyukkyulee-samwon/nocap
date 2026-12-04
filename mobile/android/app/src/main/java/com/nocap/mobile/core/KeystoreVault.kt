package com.nocap.mobile.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.util.Base64
import javax.crypto.AEADBadTagException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import kotlinx.serialization.Serializable

@Serializable
internal class PairingRecord(
    val endpoint: String, val bearerToken: String, val deviceId: String,
    val allowWrite: Boolean = false, val allowApprovals: Boolean = false,
)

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

    fun load(): PairingRecord? = synchronized(lock) {
        try {
            val encoded = preferences.getString("frame", null) ?: return null
            val key = store().getKey(alias, null) as SecretKey
            val bytes = CipherFrame.decrypt(key, Base64.getDecoder().decode(encoded))
            try {
                WireJson.decodeFromString<PairingRecord>(bytes.decodeToString()).also {
                    PairingUriParser.validateEndpoint(it.endpoint)
                    require(it.deviceId.isNotBlank() && it.bearerToken.isNotBlank())
                }
            } finally { bytes.fill(0) }
        } catch (_: AEADBadTagException) {
            clear()
            null
        } catch (_: KeyPermanentlyInvalidatedException) {
            clear()
            null
        }
    }

    fun save(device: PairingRecord) = synchronized(lock) {
        val bytes = WireJson.encodeToString(device).encodeToByteArray()
        try {
            val key = store().getKey(alias, null) as? SecretKey ?: newKey()
            val encoded = Base64.getEncoder().encodeToString(CipherFrame.encrypt(key, bytes))
            val previous = preferences.getString("frame", null)
            if (!preferences.edit().putString("frame", encoded).commit()) {
                // SharedPreferences updates its in-memory map before writing to disk.
                preferences.edit().putString("frame", previous).commit()
                error("Could not save paired device")
            }
        } finally { bytes.fill(0) }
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
