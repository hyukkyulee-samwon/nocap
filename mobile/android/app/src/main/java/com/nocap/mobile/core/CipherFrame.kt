package com.nocap.mobile.core

import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal object CipherFrame {
    private const val IV_SIZE = 12
    private const val TAG_BITS = 128
    private const val TRANSFORMATION = "AES/GCM/NoPadding"

    fun encrypt(key: SecretKey, plaintext: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        // AndroidKeyStore generates a fresh random IV for each encryption.
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        require(iv.size == IV_SIZE)
        return iv + cipher.doFinal(plaintext)
    }

    fun decrypt(key: SecretKey, frame: ByteArray): ByteArray {
        require(frame.size >= IV_SIZE + TAG_BITS / 8) { "Incomplete ciphertext" }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, frame, 0, IV_SIZE))
        return cipher.doFinal(frame, IV_SIZE, frame.size - IV_SIZE)
    }
}
