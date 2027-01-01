package com.nocap.mobile

import com.nocap.mobile.ui.KoAsrStream
import com.nocap.mobile.ui.KoAsrTranscript
import org.junit.Assert.*
import org.junit.Test

class KoAsrStreamTest {
    private val rate = 16_000
    private fun voice(length: Int, value: Float = 0.1f) = FloatArray(length) { value }

    @Test fun skipsSteadyFanNoiseAndKeepsOnlyShortLeadIn() {
        val stream = KoAsrStream()
        val fan = voice(rate, 0.009f)
        repeat(40) { assertTrue(stream.append(fan).isEmpty()) }
        val commits = stream.append(voice(rate) + fan + fan).filter { it.commit }
        assertEquals(1, commits.size)
        assertArrayEquals(fan.copyOf(rate / 5) + voice(rate) + fan.copyOf(rate * 3 / 5), commits.single().samples, 0f)
        assertNull(stream.finish())
    }

    @Test fun previewsCoverOpenUtteranceAndAreIndependentOfInputBuffer() {
        val stream = KoAsrStream()
        val packet = voice(640)
        val previews = (1..50).flatMap { stream.append(packet) }
        packet.fill(0f)
        assertEquals(listOf(rate, 2 * rate), previews.map { it.samples.size })
        assertTrue(previews.none { it.commit })
        assertTrue(stream.append(FloatArray(rate / 2)).none { it.commit })
        val completed = stream.append(FloatArray(rate / 10)).single()
        assertTrue(completed.commit)
        stream.append(voice(rate, -0.2f))
        assertArrayEquals(voice(rate), previews.first().samples, 0f)
        assertArrayEquals(voice(2 * rate), previews.last().samples, 0f)
        assertArrayEquals(voice(2 * rate) + FloatArray(rate * 3 / 5), completed.samples, 0f)
    }

    @Test fun stopPreservesFinalWordsAcrossPartialFramesAndRepeatedStop() {
        val stream = KoAsrStream()
        val tail = voice(3501, -0.1f)
        assertTrue(stream.append(voice(rate) + FloatArray(rate)).any { it.commit })
        assertTrue(stream.append(tail.copyOf(31)).isEmpty())
        assertTrue(stream.append(tail.copyOfRange(31, tail.size)).isEmpty())
        val final = stream.finish()!!
        assertTrue(final.commit)
        assertArrayEquals(FloatArray(rate / 5) + tail, final.samples, 0f)
        assertNull(stream.finish())
    }

    @Test fun splitsAtQuietDipAndCarriesSpeechIntoPauseWithoutLosingSamples() {
        val stream = KoAsrStream()
        val head = voice(7 * rate, 0.2f) + voice(640, 0.02f)
        val tail = voice(rate - 640, -0.1f) + FloatArray(rate * 3 / 5)
        val commits = stream.append(head + tail).filter { it.commit }
        assertEquals(2, commits.size)
        assertArrayEquals(head, commits.first().samples, 0f)
        assertArrayEquals(tail, commits.last().samples, 0f)
        assertNull(stream.finish())
    }

    @Test fun continuousSpeechIsBoundedAndIrregularCapturePacketsReassembleExactly() {
        val stream = KoAsrStream()
        val samples = FloatArray(32 * rate + 3501) { 0.05f + (it % 500) / 5_000f }
        val assembled = FloatArray(samples.size)
        var read = 0
        var written = 0
        fun checkWindow(window: KoAsrStream.Window) {
            assertTrue(window.samples.size in 1..8 * rate)
            if (window.commit) {
                window.samples.copyInto(assembled, written)
                written += window.samples.size
            }
        }
        while (read < samples.size) {
            val end = minOf(read + 701, samples.size)
            stream.append(samples.copyOfRange(read, end)).forEach(::checkWindow)
            read = end
        }
        stream.finish()?.let(::checkWindow)
        assertEquals(samples.size, written)
        assertArrayEquals(samples, assembled, 0f)
    }

    @Test fun stopImmediatelyAfterHardLimitPreservesTheLastPartialFrame() {
        val stream = KoAsrStream()
        val speech = voice(rate * 8) + voice(111, -0.1f)
        val head = stream.append(speech).single { it.commit }
        val tail = stream.finish()!!
        assertArrayEquals(speech, head.samples + tail.samples, 0f)
        assertNull(stream.finish())
    }

    @Test fun correctedPreviewsReplaceOnlyTheCurrentUtterance() {
        val transcript = KoAsrTranscript()
        transcript.update("git stats", false)
        transcript.update("  git status ", false)
        transcript.update("", false)
        assertEquals("git status", transcript.text)
        transcript.update("git status", true)
        transcript.update("확인", false)
        transcript.update("확인해 줘", true)
        assertEquals("git status 확인해 줘", transcript.text)
        assertFalse(transcript.needsReview)
    }

    @Test fun emptyFinalPreservesDraftAndBlocksAutomaticSendEvenAfterSpeechResumes() {
        for (partial in listOf("", "배포하지 마")) {
            val transcript = KoAsrTranscript()
            transcript.update("빌드하고", true)
            transcript.update(partial, false)
            transcript.update("  ", true)
            assertTrue(transcript.needsReview)
            transcript.update("테스트만", false)
            transcript.update("테스트만 해줘", true)
            assertTrue(transcript.needsReview)
            assertEquals(listOf("빌드하고", partial, "테스트만 해줘").filter { it.isNotEmpty() }.joinToString(" "), transcript.text)
        }
    }
}
