package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import org.junit.Assert.*
import org.junit.Test

class RequestTrailTest {
    private val row = HarnessThreadSummary(threadId = "live", provider = Provider.Codex, title = "Code",
        status = "idle", settings = Provider.Codex.defaultSettings(), cwd = "/work/chat",
        epoch = "e", lastSeq = 2uL, updatedAt = "2026-12-25T12:00:00Z")
    private fun user(id: String, text: String = id, turn: String? = "t") =
        ChatItem(id, turn, "user", "message", text, timestamp = row.updatedAt)
    private val accepted = TrackedCommand("cmd", WsClientMsg.SteerTurn("cmd", "live", "t", "again"),
        CommandAckState("cmd", true), knownItemIds = setOf("one"))

    @Test fun currentAndFinishedTurnRetainExactInputsWithoutChildrenOrLocalCommands() {
        val records = listOf(user("hist:0"), user("old", turn = "a"), user("one", "  a\nb  "),
            user("local:1"), user("two", "fix"), user("child").copy(parentToolUseId = "p"),
            user("three", "fix"), user("command", "/usage"), user("reply").copy(role = "assistant"))
        val expected = listOf("  a\nb  ", "fix", "fix")
        for (turn in listOf("t", null)) assertEquals(expected, turnRequests(records, turn, emptyList()).map { it.text })
        assertTrue(turnRequests(records, "next", listOf(accepted)).isEmpty())
    }

    @Test fun acceptedIsDistinctFromRecordedAndMatchingEchoIsNotDuplicated() {
        val first = user("one", "again")
        val pending = turnRequests(listOf(first), "t", listOf(accepted))
        assertEquals(listOf(true, false), pending.map { it.recorded })
        val withEcho = listOf(first, user("echo", "again"))
        assertEquals(listOf(true, true), turnRequests(withEcho, "t", listOf(accepted)).map { it.recorded })
        assertEquals(listOf(true, true, false), turnRequests(withEcho, "t", listOf(accepted, accepted.copy(id = "two"))).map { it.recorded })
    }

    @Test fun requestsBeginningWithAPathStillAppearInHistory() {
        val prompt = "/Users/me/test.log check this"
        val items = listOf(user("path", prompt), user("command", "/model opus"))
        assertEquals(listOf(prompt), turnRequests(items, "t", emptyList()).map { it.text })
    }

    @Test fun uncertainIsNeverTreatedAsRejectedOrSilencedByDismissingError() {
        val refused = accepted.copy(ack = CommandAckState("cmd", false, "error"))
        assertEquals(AttentionReason.Rejected, refused.deliveryProblem(null))
        assertNull(refused.deliveryProblem(refused.id))
        val again = refused.copy(id = "another", ack = CommandAckState("another", false, "error"))
        assertEquals(AttentionReason.Rejected, again.deliveryProblem(refused.id))
        assertEquals(AttentionReason.Unconfirmed, refused.copy(uncertain = true).deliveryProblem(refused.id))
        assertNull(accepted.deliveryProblem(null))
    }

    @Test fun listAndProjectsAgreeOnWhichSessionsNeedAttention() {
        val rows = listOf(row, row.copy(threadId = "fail", status = "error", lastError = "oops"),
            row.copy(threadId = "approval", pendingApprovalCount = 1uL),
            row.copy(threadId = "interrupted", interruptedReason = "transport_closed"),
            row.copy(threadId = "active", status = "running", activeTurnId = "t", lastError = "old"))
        val problems = mapOf("live" to AttentionReason.Unconfirmed)
        val groups = SessionGroups(MobileUiState(threads = rows), emptySet(), "", deliveryProblems = problems)
        assertEquals(4, groups.live.needsYou.size)
        assertEquals(4, groups.projects(emptyList()).single().needsYouCount)
        assertEquals("active", groups.live.working.single().threadId)
        assertEquals(AttentionReason.Failed, rows[1].attention())
        assertEquals(AttentionReason.Approval, rows[2].attention(AttentionReason.Rejected))
        assertEquals(AttentionReason.Interrupted, rows[3].attention())
        assertEquals("approval", nextAttention(rows, "fail", problems)?.threadId)
        assertEquals("live", nextAttention(rows, "interrupted", problems)?.threadId)
        assertNull(nextAttention(listOf(row), row.threadId, problems))
    }
}
