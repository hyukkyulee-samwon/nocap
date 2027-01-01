package com.nocap.mobile.ui

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.log10

private const val RATE = 16_000
private const val PACKET_SIZE = RATE / 25 // 40 ms

/** One explicit microphone press. Only stop drains audio, cancellation never delivers a result. */
internal class KoAsrRecording(
    private val capture: suspend (stopping: () -> Boolean, append: (FloatArray) -> Unit) -> Unit,
    private val prepare: suspend () -> Boolean,
    private val decode: suspend (FloatArray) -> String?,
    private val onPartial: (String) -> Unit,
    private val onLevel: (Float) -> Unit,
    private val onFinal: (text: String, needsReview: Boolean) -> Unit,
    private val onError: () -> Unit,
    private val main: CoroutineDispatcher = Dispatchers.Main.immediate,
    private val stopTimeoutMs: Long = 8_000L,
) {
    constructor(
        context: Context,
        onPartial: (String) -> Unit,
        onLevel: (Float) -> Unit,
        onFinal: (String, Boolean) -> Unit,
        onError: () -> Unit,
    ) : this(
        capture = { stopping, append -> captureAudio(context, stopping, append) },
        prepare = { KoAsrDecoder.prepare(context.applicationContext) },
        decode = { KoAsrDecoder.decode(it) },
        onPartial = onPartial, onLevel = onLevel, onFinal = onFinal, onError = onError,
    )

    private class Packet(val samples: FloatArray, val captured: Long = System.nanoTime())

    private val job = SupervisorJob()
    private val scope = CoroutineScope(job + main)
    private val packets = Channel<Packet>(200) // bounded to eight seconds while the model loads
    @Volatile private var stopping = false
    private var started = false
    private var lastText = ""

    fun start() {
        if (started || !job.isActive) return
        started = true
        // Model warmup never opens the microphone. Capture and preparation overlap only on a tap.
        scope.launch(Dispatchers.IO) {
            try {
                capture({ stopping }) { samples ->
                    // Ditching old audio could change the meaning of a command. Fail closed instead.
                    check(packets.trySend(Packet(samples)).isSuccess)
                    val level = levelDb(samples)
                    scope.launch { if (!stopping) onLevel(level) }
                }
                check(stopping)
                packets.close()
            } catch (_: Exception) {
                scope.launch { fail() }
            }
        }
        scope.launch {
            val result = try {
                withContext(Dispatchers.Default) { transcribe() }
            } catch (_: Exception) {
                fail()
                return@launch
            } catch (_: LinkageError) {
                fail()
                return@launch
            }
            if (!job.isActive) return@launch
            cancel()
            // An immediate language switch can stop before any speech. Only a failed or
            // unrecognized speech window needs review, so a silent stop can switch cleanly.
            onFinal(result.text, result.needsReview)
        }
    }

    private suspend fun transcribe(): KoAsrTranscript {
        check(prepare())
        val stream = KoAsrStream()
        val transcript = KoAsrTranscript()
        suspend fun recognize(window: KoAsrStream.Window) {
            currentCoroutineContext().ensureActive()
            val words = checkNotNull(decode(window.samples))
            transcript.update(words, window.commit)
            withContext(main) {
                if (job.isActive && transcript.text != lastText) {
                    lastText = transcript.text
                    onPartial(lastText)
                }
            }
        }
        for (packet in packets) {
            for (window in stream.append(packet.samples)) {
                if (!window.commit && (stopping || System.nanoTime() - packet.captured > 500_000_000L)) continue
                recognize(window)
            }
        }
        stream.finish()?.let { recognize(it) }
        return transcript
    }

    fun stop() {
        if (!started || !job.isActive || stopping) return
        stopping = true
        // A native decode need not respond to coroutine cancellation. Bound the UI wait separately.
        scope.launch {
            delay(stopTimeoutMs)
            fail()
        }
    }

    private fun fail() {
        if (!job.isActive) return
        cancel()
        if (lastText.isBlank()) onError() else onFinal(lastText, true)
    }

    fun cancel() {
        stopping = true
        job.cancel()
        packets.cancel()
    }
}

// Match the system recognizer's meter scale. Quiet rooms fall near -60 dBFS.
private fun levelDb(samples: FloatArray): Float {
    var energy = 0f
    for (sample in samples) energy += sample * sample
    val db = 10f * log10((energy / samples.size).coerceAtLeast(1e-6f))
    return ((db + 60f) / 4f - 2f).coerceIn(-2f, 10f)
}

private suspend fun captureAudio(context: Context, stopping: () -> Boolean, append: (FloatArray) -> Unit) {
    if (stopping()) return
    check(context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
    val minimum = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
    check(minimum > 0)
    val recorder = AudioRecord.Builder()
        .setAudioSource(MediaRecorder.AudioSource.VOICE_RECOGNITION)
        .setAudioFormat(AudioFormat.Builder().setSampleRate(RATE).setChannelMask(AudioFormat.CHANNEL_IN_MONO)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
        .setBufferSizeInBytes(maxOf(minimum, RATE / 2)) // at least 250 ms of 16-bit mono
        .build()
    try {
        check(recorder.state == AudioRecord.STATE_INITIALIZED)
        val pcm = ShortArray(PACKET_SIZE)
        var used = 0
        if (stopping()) return
        recorder.startRecording()
        check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
        // Poll on IO so cancellation can release the microphone even if an input route stalls.
        while (true) {
            currentCoroutineContext().ensureActive()
            val drain = stopping()
            val requested = pcm.size - used
            val n = recorder.read(pcm, used, requested, AudioRecord.READ_NON_BLOCKING)
            check(n >= 0)
            used += n
            if (used == pcm.size || (drain && used > 0)) {
                append(FloatArray(used) { pcm[it] / 32768f })
                used = 0
            }
            if (drain && n < requested) break
            if (n == 0) delay(10)
        }
    } finally {
        try {
            if (recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING) recorder.stop()
        } finally {
            recorder.release()
        }
    }
}
