package com.nocap.mobile.ui

import android.content.Context
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** One verified model for the process. Opening a model never starts audio capture. */
internal object KoAsrDecoder {
    private val worker = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val model = KoAsrSession(
        open = { if (KoAsrModel.verify(it)) KoAsrNative.open(it.absolutePath) else 0L },
        transcribe = KoAsrNative::decode,
        close = KoAsrNative::close,
    )
    private var warming: Job? = null
    private var release: Job? = null

    fun installed(context: Context) = KoAsrModel.installed(context)

    @Synchronized
    fun prewarm(context: Context) {
        release?.cancel()
        release = null
        if (warming?.isActive == true) return
        val app = context.applicationContext
        warming = worker.launch { prepare(app) }
    }

    // Backgrounding first ends the capture. Keep weights for brief app switches,
    // and never tear down a decoder while a final inference is in progress.
    @Synchronized
    fun releaseLater() {
        if (release?.isActive == true) return
        release = worker.launch {
            delay(60_000)
            model.release()
        }
    }

    suspend fun prepare(context: Context): Boolean = withContext(Dispatchers.IO) {
        model.prepare(KoAsrModel.file(context))
    }

    suspend fun decode(samples: FloatArray): String? = withContext(Dispatchers.IO) {
        model.decode(samples)
    }
}

internal class KoAsrSession(
    private val open: (File) -> Long,
    private val transcribe: (Long, FloatArray) -> String?,
    private val close: (Long) -> Unit,
) {
    private val lock = Mutex()
    private var handle = 0L

    suspend fun prepare(file: File): Boolean = lock.withLock {
        if (handle == 0L) handle = open(file)
        handle != 0L
    }

    suspend fun decode(samples: FloatArray): String? = lock.withLock {
        if (handle == 0L || samples.isEmpty()) null else transcribe(handle, samples)
    }

    suspend fun release() = lock.withLock {
        if (handle != 0L) close(handle)
        handle = 0L
    }
}
