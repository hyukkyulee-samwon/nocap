package com.nocap.mobile.core

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.util.Base64
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import kotlinx.serialization.Serializable

@Serializable
internal class PairedDevice(val endpoint: String, val bearerToken: String, val deviceId: String)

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

    fun load(): PairedDevice? = synchronized(lock) {
        try {
            val encoded = preferences.getString("frame", null) ?: return null
            val key = store().getKey(alias, null) as SecretKey
            val bytes = CipherFrame.decrypt(key, Base64.getDecoder().decode(encoded))
            try {
                WireJson.decodeFromString<PairedDevice>(bytes.decodeToString()).also {
                    PairingUriParser.validateEndpoint(it.endpoint)
                    require(it.deviceId.isNotBlank() && it.bearerToken.isNotBlank())
                }
            } finally { bytes.fill(0) }
        } catch (_: Exception) {
            // Always require pairing after a failed read, including when the
            // keystore service is temporarily unavailable during cleanup.
            runCatching { clear() }
            null
        }
    }

    fun save(device: PairedDevice) = synchronized(lock) {
        val bytes = WireJson.encodeToString(device).encodeToByteArray()
        try {
            val key = store().getKey(alias, null) as? SecretKey ?: newKey()
            val encoded = Base64.getEncoder().encodeToString(CipherFrame.encrypt(key, bytes))
            check(preferences.edit().putString("frame", encoded).commit()) { "Could not save paired device" }
        } catch (failure: Exception) {
            clear()
            throw failure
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
