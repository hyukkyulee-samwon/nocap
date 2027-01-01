package com.nocap.mobile.ui

/** One dictation of normalized 16 kHz mono audio. A preview covers the entire open utterance. */
internal class KoAsrStream {
    data class Window(val samples: FloatArray, val commit: Boolean)

    private companion object {
        const val RATE = 16_000
        const val FRAME = RATE / 50 // 20 ms
        const val PRE_ROLL = RATE / 5
        const val SILENCE = RATE * 3 / 5
        const val MIN_SPEECH = 3 * FRAME
        const val PREVIEW = RATE
        const val LIMIT = RATE * 8
        const val LOOK_FOR_GAP = LIMIT - RATE * 2
    }

    private val audio = FloatArray(LIMIT)
    private var size = 0
    private var voiced = 0
    private var quiet = 0
    private var nextPreview = PREVIEW
    private val powers = FloatArray(15) { Float.POSITIVE_INFINITY }
    private var powerIndex = 0
    private var cutPower = Float.POSITIVE_INFINITY
    private var cutEnd = 0
    private var voicedAtCut = 0

    fun append(samples: FloatArray): List<Window> {
        val windows = mutableListOf<Window>()
        var offset = 0
        while (offset < samples.size) {
            // Capture packets can end mid-frame. Keep that tail in the same fixed buffer.
            val count = minOf(FRAME - size % FRAME, samples.size - offset)
            samples.copyInto(audio, size, offset, offset + count)
            size += count
            offset += count
            if (size % FRAME == 0) processFrame()?.let { windows.add(it) }
        }
        return windows
    }

    private fun processFrame(): Window? {
        var sum = 0f
        for (i in size - FRAME until size) sum += audio[i] * audio[i]
        val power = sum / FRAME
        // Use the quietest frame of the last 300 ms to adapt to continuous background noise.
        powers[powerIndex] = power
        powerIndex = (powerIndex + 1) % powers.size
        val threshold = (4f * powers.min()).coerceIn(0.000004f, 0.000225f)
        if (power >= threshold) {
            voiced += FRAME
            quiet = 0
        } else if (voiced == 0) {
            if (size > PRE_ROLL) {
                audio.copyInto(audio, 0, size - PRE_ROLL, size)
                size = PRE_ROLL
            }
            return null
        } else {
            quiet += FRAME
        }

        if (quiet >= SILENCE || (size >= LOOK_FOR_GAP && quiet >= RATE / 6)) return finish()
        // Keep enough audio on the far side of a split that stopping immediately after
        // the limit cannot turn the end of a word into an isolated sub-frame tail.
        if (size in LOOK_FOR_GAP..(LIMIT - PRE_ROLL) && voiced >= MIN_SPEECH && power <= cutPower) {
            cutEnd = size
            cutPower = power
            voicedAtCut = voiced
        }
        if (size == LIMIT) {
            if (cutEnd == 0 || voiced - voicedAtCut < MIN_SPEECH) return finish()
            // Keep the exact tail and its original speech count. The trailing silence belongs to it too.
            val prefix = Window(audio.copyOf(cutEnd), true)
            audio.copyInto(audio, 0, cutEnd, size)
            size -= cutEnd
            voiced -= voicedAtCut
            resetCut()
            return prefix
        }
        if (size < nextPreview || voiced < MIN_SPEECH) return null
        nextPreview = size + PREVIEW
        return Window(audio.copyOf(size), false)
    }

    /** Flush even a partial last frame when Stop arrives between microphone packets. */
    fun finish(): Window? {
        val result = if (voiced >= MIN_SPEECH) Window(audio.copyOf(size), true) else null
        size = 0
        voiced = 0
        quiet = 0
        resetCut()
        return result
    }

    private fun resetCut() {
        cutPower = Float.POSITIVE_INFINITY
        cutEnd = 0
        voicedAtCut = 0
        nextPreview = PREVIEW
    }
}

/** Only the current utterance can be revised. An uncertain segment blocks automatic send. */
internal class KoAsrTranscript {
    private var committed = ""
    var text = ""
        private set
    var needsReview = false
        private set

    fun update(words: String, commit: Boolean) {
        val result = words.trim()
        if (result.isNotEmpty()) {
            text = if (committed.isEmpty()) result else "$committed $result"
        } else if (commit) {
            // Keep any useful preview in the draft, even when the final pass returns silence.
            needsReview = true
        }
        if (commit) committed = text
    }
}
