package com.nocap.mobile.ui

/** Synchronous calls for the decoder worker. No microphone access, no network. */
internal object KoAsrNative {
    private val available by lazy {
        try {
            System.loadLibrary("nocap_koasr")
            true
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    // Only the worker owns the model. Never let an expired session close a
    // new one, even if the allocator has reused its native address.
    private var current = 0L
    private var generation = 0L

    @Synchronized
    fun open(path: String): Long {
        if (path.isBlank() || current != 0L || !available) return 0L
        current = nativeOpen(path.encodeToByteArray())
        return if (current == 0L) 0L else ++generation
    }

    @Synchronized
    fun decode(handle: Long, samples: FloatArray): String? {
        if (handle != generation || current == 0L) return null
        val result = nativeDecode(current, samples) ?: return null
        return try {
            result.decodeToString(throwOnInvalidSequence = true)
        } catch (_: java.nio.charset.CharacterCodingException) {
            null
        }
    }

    @Synchronized
    fun close(handle: Long) {
        if (handle != generation || current == 0L) return
        nativeClose(current)
        current = 0L
    }

    private external fun nativeOpen(path: ByteArray): Long
    private external fun nativeDecode(handle: Long, samples: FloatArray): ByteArray?
    private external fun nativeClose(handle: Long)
}
