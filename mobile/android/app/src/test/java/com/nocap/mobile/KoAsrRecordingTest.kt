package com.nocap.mobile

import com.nocap.mobile.ui.KoAsrRecording
import kotlin.coroutines.ContinuationInterceptor
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KoAsrRecordingTest {
    private val speech = FloatArray(640) { 0.2f }

    @Test fun silentLanguageSwitchDiffersFromUnrecognizedSpeech() = runBlocking {
        for (voice in listOf(false, true)) {
            val done = CompletableDeferred<Pair<String, Boolean>>()
            val recording = KoAsrRecording(
                capture = { stopped, append ->
                    repeat(4) { append(if (voice) speech else FloatArray(640)) }
                    while (!stopped()) delay(1)
                },
                prepare = { true },
                decode = { "" },
                onPartial = {},
                onLevel = {},
                onFinal = { text, review -> done.complete(text to review) },
                onError = { done.completeExceptionally(AssertionError("unexpected failure")) },
                main = coroutineContext[ContinuationInterceptor] as CoroutineDispatcher,
            )
            recording.start()
            recording.stop()
            assertEquals("" to voice, withTimeout(3_000) { done.await() })
        }
    }

    @Test fun coldStartBuffersThroughStopAndDrainsEachUtteranceOnce() = runBlocking {
        val ready = CompletableDeferred<Boolean>()
        val captured = CompletableDeferred<Unit>()
        val done = CompletableDeferred<Unit>()
        val results = mutableListOf<Pair<String, Boolean>>()
        val callbackThreads = mutableSetOf<Thread>()
        val decoded = mutableListOf<Int>()
        val recording = KoAsrRecording(
            capture = { stopped, append ->
                repeat(6) { append(speech) }
                repeat(16) { append(FloatArray(640)) }
                repeat(3) { append(speech) }
                captured.complete(Unit)
                while (!stopped()) delay(1)
                append(FloatArray(128) { 0.25f }) // short tail already in the platform buffer
            },
            prepare = { ready.await() },
            decode = { audio ->
                decoded.add(audio.count { it > 0f })
                if (decoded.size == 1) "첫 문장" else "second"
            },
            onLevel = { callbackThreads += Thread.currentThread() },
            onPartial = { callbackThreads += Thread.currentThread() },
            onFinal = { text, review ->
                callbackThreads += Thread.currentThread()
                results.add(text to review)
                done.complete(Unit)
            },
            onError = { done.completeExceptionally(AssertionError("unexpected failure")) },
            main = coroutineContext[ContinuationInterceptor] as CoroutineDispatcher,
        )
        recording.start()
        recording.start()
        withTimeout(3_000) { captured.await() }
        recording.stop()
        recording.stop()
        ready.complete(true)
        withTimeout(3_000) { done.await() }
        assertEquals(listOf(6 * 640, 3 * 640 + 128), decoded)
        assertEquals(listOf("첫 문장 second" to false), results)
        assertEquals(setOf(Thread.currentThread()), callbackThreads)
    }

    @Test fun timeoutKeepsThePreviewForReviewWithoutASecondResult() = runBlocking {
        val preview = CompletableDeferred<Unit>()
        val done = CompletableDeferred<Pair<String, Boolean>>()
        var calls = 0
        val recording = KoAsrRecording(
            capture = { stopped, append ->
                repeat(26) { append(speech) }
                while (!stopped()) delay(1)
            },
            prepare = { true },
            decode = { if (preview.isCompleted) awaitCancellation() else "기존 입력" },
            onPartial = { preview.complete(Unit) },
            onLevel = {},
            onFinal = { text, review -> calls++; done.complete(text to review) },
            onError = { done.completeExceptionally(AssertionError("lost preview")) },
            main = coroutineContext[ContinuationInterceptor] as CoroutineDispatcher,
            stopTimeoutMs = 60,
        )
        recording.start()
        withTimeout(3_000) { preview.await() }
        recording.stop()
        assertEquals("기존 입력" to true, withTimeout(3_000) { done.await() })
        recording.stop()
        assertEquals(1, calls)
    }

    @Test fun cancellationReleasesTheProducerAndSuppressesLateCallbacks() = runBlocking {
        val decoding = CompletableDeferred<Unit>()
        val released = CompletableDeferred<Unit>()
        var delivered = false
        val recording = KoAsrRecording(
            capture = { _, append ->
                try {
                    repeat(4) { append(speech) }
                    repeat(16) { append(FloatArray(640)) }
                    awaitCancellation()
                } finally {
                    released.complete(Unit)
                }
            },
            prepare = { true },
            decode = { decoding.complete(Unit); awaitCancellation() },
            onPartial = { delivered = true },
            onLevel = {},
            onFinal = { _, _ -> delivered = true },
            onError = { delivered = true },
            main = coroutineContext[ContinuationInterceptor] as CoroutineDispatcher,
        )
        recording.start()
        withTimeout(3_000) { decoding.await() }
        recording.cancel()
        withTimeout(3_000) { released.await() }
        recording.start()
        assertFalse(delivered)
    }

    @Test fun backlogFailsWithoutDecodingTruncatedSpeech() = runBlocking {
        val failed = CompletableDeferred<Boolean>()
        val recording = KoAsrRecording(
            capture = { _, append -> repeat(201) { append(speech) } },
            prepare = { awaitCancellation() },
            decode = { error("must not dispatch partial audio") },
            onPartial = { failed.complete(false) },
            onLevel = {},
            onFinal = { _, _ -> failed.complete(false) },
            onError = { failed.complete(true) },
            main = coroutineContext[ContinuationInterceptor] as CoroutineDispatcher,
        )
        recording.start()
        assertTrue(withTimeout(3_000) { failed.await() })
    }
}
