package com.nocap.mobile

import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.ui.MarkdownImageRules
import com.nocap.mobile.ui.MobileTranscript
import kotlinx.serialization.json.Json
import org.junit.Assert.*
import org.junit.Test

class MobileTranscriptTest {
    private fun item(id: String, kind: String = "message", role: String = "assistant", phase: String? = null) =
        ChatItem(id, "turn", role, kind, id, timestamp = "",
            metadata = phase?.let { Json.parseToJsonElement("""{"phase":"$it"}""") })

    @Test fun workFoldsAcrossKindsButNeverAcrossTurnsOrReplies() {
        val prompt = item("prompt", role = "user")
        val steps = listOf(item("a", "command"), item("b", "file_change"), item("c", "diff"),
            item("d", "plan"), item("e", "reasoning"), item("f", phase = "commentary"),
            item("child", phase = "final_answer").copy(parentToolUseId = "subtask"))
        val next = item("next", "command").copy(turnId = "second")
        val reply = item("reply", phase = "final_answer")
        val error = item("error", "error")
        val plain = item("plain")
        val rows = MobileTranscript.rows(listOf(prompt) + steps + listOf(next, reply, error, plain))
        assertEquals(listOf(listOf(prompt), steps, listOf(next), listOf(reply), listOf(error), listOf(plain)), rows)
        assertTrue(MobileTranscript.detail(next))
        for (visible in listOf(prompt, reply, error, plain, item("![result](/tmp/result.png)", phase = "commentary")))
            assertFalse(MobileTranscript.detail(visible))
    }

    @Test fun unlabelledUpdatesOnlyJoinToolsWithinTheSameTurn() {
        val update = item("update")
        val command = item("check", "command")
        val reply = item("reply", phase = "final_answer")
        val rows = MobileTranscript.rows(listOf(update, command, reply, command.copy(id = "retry")))
        assertEquals(listOf(2, 1, 1), rows.map { it.size })
        assertTrue(MobileTranscript.isGroup(rows.first()))
        assertFalse(MobileTranscript.isGroup(rows[1]))
        assertFalse(MobileTranscript.detail(update, command.copy(turnId = "later")))
        assertFalse(MobileTranscript.detail(update, command.copy(parentToolUseId = "helper")))
    }

    @Test fun directionAndCodeAreCompact() {
        assertNull(MobileTranscript.briefGoal("diff --git a/b b/b"))
        assertNull(MobileTranscript.briefGoal("read /Users/example/xyz"))
        assertEquals("화면 확인 중", MobileTranscript.briefGoal(" 화면 확인 중 "))
        assertFalse(MobileTranscript.foldCode("npm test"))
        assertTrue(MobileTranscript.foldCode("a\nb\nc"))
        assertTrue(MobileTranscript.foldCode("x".repeat(121)))
    }

    @Test fun localPreviewIsScopedToTheSharedChatAndNeverOpenedOnThePhone() {
        val src = "/tmp/nocap-input-preview.png"
        val markdown = "![미리보기]($src)"
        val digest = "6b95e8d92efa540f6678fb5b8259e947706bf39941058abf5bfaddc719df4195"
        fun sources(text: String, scope: String?) = MarkdownImageRules.parts(text, "Image", scope)
            .flatMap { it.images }.map { it.src }
        assertFalse(MarkdownImageRules.isSafeImageSource(src))
        assertTrue(sources(markdown, null).isEmpty())
        for (scope in listOf("live.test", "codex.test"))
            assertEquals(listOf("attachment:preview1.$digest.$scope"), sources(markdown, scope))
        assertTrue(sources("```\n$markdown\n```", "live.test").isEmpty())
        assertNull(MarkdownImageRules.previewId("/tmp/../test.png", "live.test"))
        assertNull(MarkdownImageRules.previewId("/tmp/test.txt", "live.test"))
        assertEquals("a.png", MarkdownImageRules.attachmentIdOrNull("/api/harness/attachments/a.png"))
    }
}
