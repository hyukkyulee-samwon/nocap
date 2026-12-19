package com.nocap.mobile

import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.ui.VoiceReplyTracker
import com.nocap.mobile.ui.VoiceText
import com.nocap.mobile.ui.normalizeRmsDb
import org.junit.Assert.*
import org.junit.Test

class VoiceTextTest {
    @Test fun fencedBlocksUseReplyLanguage() {
        val blocks = "```kt\nval x = 42\n```\n> ~~~\n> hidden\n> ~~~"
        assertEquals("Code block omitted. Code block omitted.", VoiceText.forSpeech(blocks))
        assertEquals("예시 코드 블록 생략. 코드 블록 생략.", VoiceText.forSpeech("예시\n$blocks"))
        assertEquals("코드 블록 생략.", VoiceText.forSpeech("```\nunfinished", koreanCue = true))
    }

    @Test fun markupBecomesSpokenProse() {
        val input = """
            # **Overview**
            > 1. Open [the **guide**](https://example.org/(guide)) with `my_tool`.
            > 2. <b>Read</b> __this__ *line* and ~~that~~.
            ---
            - More at https://example.org/docs and file:///tmp/guide
            * _Finish_ here.
            | A | B |
            |---|---|
            | C | D |
        """.trimIndent()
        assertEquals("Overview Open the guide with my_tool. Read this line and that. More at and Finish here. A B C D",
            VoiceText.forSpeech(input))
        assertEquals("", VoiceText.forSpeech("<https://example.org> file:///tmp/example"))
    }

    @Test fun detectsSyllablesAndCompatibilityJamo() {
        assertTrue(VoiceText.containsHangul("abc한"))
        assertTrue(VoiceText.containsHangul("ㄱ"))
        assertTrue(VoiceText.containsHangul("ㅎ"))
        assertFalse(VoiceText.containsHangul("日本語 English"))
        assertFalse(VoiceText.containsHangul(""))
    }

    @Test fun mergesOnlyTheDictatedPart() {
        assertEquals("hello world", VoiceText.mergeTranscript("hello", " world "))
        assertEquals("hello  world", VoiceText.mergeTranscript("hello  ", " world "))
        assertEquals("hello\nworld", VoiceText.mergeTranscript("hello\n", "world"))
        assertEquals("world", VoiceText.mergeTranscript("  ", "world"))
        assertEquals("world", VoiceText.mergeTranscript("", "world"))
        assertEquals("draft ", VoiceText.mergeTranscript("draft ", "   "))
    }

    @Test fun segmentsOfOneDictationJoinInOrderAcrossPauses() {
        val segments = listOf("refactor the composer", " then run the tests ", "", "그리고 커밋해 줘")
        val transcript = segments.fold("") { heard, segment -> VoiceText.mergeTranscript(heard, segment) }
        assertEquals("refactor the composer then run the tests 그리고 커밋해 줘", transcript)
        // The live preview is the finished segments plus the one still being spoken.
        assertEquals("$transcript and push", VoiceText.mergeTranscript(transcript, "and push"))
        // A silent session in between changes nothing.
        assertEquals(transcript, VoiceText.mergeTranscript(transcript, "  "))
        // The whole transcript then lands after the typed draft, once.
        assertEquals("Please $transcript", VoiceText.mergeTranscript("Please", transcript))
        assertEquals("Line one\n$transcript", VoiceText.mergeTranscript("Line one\n", transcript))
    }

    @Test fun biasingListsCallerHintsBeforeTheDefaults() {
        val hints = VoiceText.buildBiasingStrings(listOf("Claude Code", "Fable 5.2", "claude-fable-5-2"))
        assertEquals(listOf("Claude Code", "Fable 5.2", "claude-fable-5-2", "Codex", "Claude", "Opus"), hints.take(6))
        assertEquals(43, hints.size)
        assertEquals("nocap", hints.last())
    }

    @Test fun biasingDefaultsAreTheCuratedTermsInOrder() {
        val defaults = VoiceText.buildBiasingStrings()
        assertEquals(40, defaults.size)
        assertEquals(listOf("Codex", "Claude", "Opus", "Fable", "Sonnet", "Haiku", "Antigravity", "Gemini"), defaults.take(8))
        assertTrue(defaults.containsAll(listOf("Tailscale", "Worktree", "Kotlin", "TypeScript", "JSON", "HTTPS", "ADB", "nocap")))
        assertEquals(defaults.size, defaults.map { it.lowercase() }.toSet().size)
    }

    @Test fun biasingKeepsOneSpellingOfATermWhateverItsCase() {
        val hints = VoiceText.buildBiasingStrings(listOf("codex", "CODEX", "GPT-5", "gpt-5", "KOTLIN"))
        // The caller's spelling wins over the default's, and over its own later repeats.
        assertEquals(listOf("codex", "GPT-5", "KOTLIN", "Claude"), hints.take(4))
        assertEquals(1, hints.count { it.equals("codex", ignoreCase = true) })
        assertEquals(1, hints.count { it.equals("kotlin", ignoreCase = true) })
        assertEquals(41, hints.size)
    }

    @Test fun biasingTrimsHintsAndSkipsBlankOnes() {
        val hints = VoiceText.buildBiasingStrings(listOf("", "   ", "\t\n", "  Opus 5.5  ", " opus 5.5"))
        assertEquals("Opus 5.5", hints.first())
        assertEquals("Codex", hints[1])
        assertEquals(41, hints.size)
        assertTrue(hints.none { it.isBlank() || it != it.trim() })
    }

    @Test fun biasingStopsAtTheCapAndCallerHintsSurviveIt() {
        val models = (1..60).map { "model-$it" }
        assertEquals(models.take(50), VoiceText.buildBiasingStrings(models))
        assertEquals(listOf("model-1", "model-2", "model-3"), VoiceText.buildBiasingStrings(models, maxCount = 3))
        assertEquals(listOf("Neon", "Codex", "Claude"), VoiceText.buildBiasingStrings(listOf("Neon"), maxCount = 3))
        // Skipped duplicates and blanks do not use up the cap.
        assertEquals(listOf("a", "b"), VoiceText.buildBiasingStrings(listOf("a", " ", "A", "b", "c"), maxCount = 2))
        assertEquals(emptyList<String>(), VoiceText.buildBiasingStrings(models, maxCount = 0))
        assertEquals(emptyList<String>(), VoiceText.buildBiasingStrings(models, maxCount = -1))
    }

    @Test fun waveformRmsClampsAndScalesAcrossTheUsefulRange() {
        assertEquals(0.15f, normalizeRmsDb(-30f), 0.0001f)
        assertEquals(0.15f, normalizeRmsDb(-2f), 0.0001f)
        assertEquals(0.575f, normalizeRmsDb(4f), 0.0001f)
        assertEquals(1f, normalizeRmsDb(10f), 0.0001f)
        assertEquals(1f, normalizeRmsDb(30f), 0.0001f)
    }

    @Test fun waveformRmsUsesTheQuietFloorForInvalidSamples() {
        for (sample in listOf(Float.NaN, Float.NEGATIVE_INFINITY, Float.POSITIVE_INFINITY)) {
            val level = normalizeRmsDb(sample)
            assertTrue(level.isFinite())
            assertEquals(0.15f, level, 0.0001f)
        }
    }

    @Test fun lengthLimitPrefersCompleteSentencesThenWords() {
        val sentence = "This is a sentence. "
        val bounded = VoiceText.forSpeech(sentence.repeat(300))
        assertTrue(bounded.length in 1..3500)
        assertTrue(bounded.endsWith("sentence."))
        assertTrue(VoiceText.forSpeech("word ".repeat(1000)).endsWith("word…"))
        val emoji = VoiceText.forSpeech("🎤".repeat(2000))
        assertTrue(emoji.length <= 3500)
        assertFalse(emoji[emoji.lastIndex - 1].isHighSurrogate())
    }

    private fun reply(id: String, turn: String? = "two", status: String? = "completed") =
        ChatItem(id = id, turnId = turn, kind = "message", role = "assistant", text = "hello", status = status, timestamp = "")

    @Test fun selectsOnlyCompletedAssistantMessagesInTheRequestedTurn() {
        val first = reply("a", "one")
        val legacy = reply("b", status = null)
        val items = listOf(first, reply("b1", status = "done"), legacy, reply("c").copy(role = "user"),
            reply("d").copy(kind = "tool_call"), reply("e").copy(text = "  "), reply("f", status = "in_progress"),
            reply("g", status = "failed"), reply("h", status = "interrupted"))
        assertEquals(first, VoiceText.latestCompletedReply(items, "one"))
        assertEquals(legacy, VoiceText.latestCompletedReply(items, "two"))
        assertEquals(legacy, VoiceText.latestCompletedReply(items, null))
        assertNull(VoiceText.latestCompletedReply(items, "missing"))
        assertNull(VoiceText.latestCompletedReply(emptyList(), null))
    }

    @Test fun openingAndTogglingNeverReadHistoryAndLateFinalPlaysOnce() {
        val tracker = VoiceReplyTracker()
        val old = listOf(reply("old", "one"))
        val final = reply("new")
        assertNull(tracker.update("idle", null, null, true))
        assertNull(tracker.update("idle", null, old, false))
        assertNull(tracker.update("idle", null, old, true))
        assertNull(tracker.update("running", "two", old, true))
        assertNull(tracker.update("idle", null, old + final.copy(status = "running"), true))
        assertEquals(final, tracker.update("idle", null, old + final, true))
        assertNull(tracker.update("idle", null, old + final, true))
    }

    @Test fun steerOnTheSameTurnWaitsForTheNewReplyInEitherDeliveryOrder() {
        val before = reply("before").copy(text = "First approach")
        val after = reply("after").copy(text = "Revised approach")
        for (transcriptFirst in listOf(true, false)) {
            val tracker = VoiceReplyTracker()
            assertNull(tracker.update("running", "two", listOf(before), true))
            assertNull(tracker.update("needs_approval", "two", listOf(before), true))
            tracker.noteSteer("two", listOf(before))
            assertNull(tracker.update("running", "two", listOf(before), true))
            val revised = listOf(before, after)
            if (transcriptFirst) {
                assertNull(tracker.update("running", "two", revised, true))
            } else {
                assertNull(tracker.update("idle", null, listOf(before), true))
                assertNull(tracker.update("idle", null, listOf(before, after.copy(status = "inProgress")), true))
            }
            assertEquals(after, tracker.update("idle", null, revised, true))
            assertNull(tracker.update("idle", null, revised, true))
        }
    }

    @Test fun anEchoedSteerFromAnotherClientMarksTheEarlierReplyAsStale() {
        val tracker = VoiceReplyTracker()
        val earlier = reply("earlier")
        val steer = reply("redirect").copy(role = "user", text = "Use the other approach")
        val final = reply("final").copy(text = "Done the other way")
        assertNull(tracker.update("running", "two", listOf(earlier), true))
        assertNull(tracker.update("idle", null, listOf(earlier, steer), true))
        assertEquals(final, tracker.update("idle", null, listOf(earlier, steer, final), true))
    }

    @Test fun aPreSteerStreamingItemDoesNotBecomeTheFinalReplyWhenItFinishesLate() {
        val tracker = VoiceReplyTracker()
        val partial = reply("original", status = "inProgress")
        val replaced = partial.copy(status = "completed", text = "The original approach finished streaming")
        val final = reply("replacement").copy(text = "Now using the revised approach")
        assertNull(tracker.update("running", "two", listOf(partial), true))
        tracker.noteSteer("two", listOf(partial))
        assertNull(tracker.update("idle", null, listOf(replaced), true))
        assertEquals(final, tracker.update("idle", null, listOf(replaced, final), true))
    }

    @Test fun pausedReplyWaitsUntilTheChatIsUncoveredAndPlaysOnlyOnce() {
        val tracker = VoiceReplyTracker()
        val final = reply("final")
        assertNull(tracker.update("running", "two", emptyList(), true))
        assertNull(tracker.update("idle", null, listOf(final), true, paused = true))
        assertEquals(final, tracker.update("idle", null, listOf(final), true))
        assertNull(tracker.update("idle", null, listOf(final), true))
    }

    @Test fun aDisabledOrFailedTurnDoesNotPlayWhenModeIsEnabledAgain() {
        val tracker = VoiceReplyTracker()
        val old = listOf(reply("old", "one"))
        val items = old + reply("new")
        assertNull(tracker.update("running", "two", old, true))
        assertNull(tracker.update("idle", null, items, false))
        assertNull(tracker.update("idle", null, items, true))
        assertNull(tracker.update("running", "three", items, true))
        assertNull(tracker.update("error", null, items + reply("three", "three"), true))
    }
}
