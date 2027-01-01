package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import org.junit.Assert.*
import org.junit.Test

class NextTurnRequestTest {
    private val source = HarnessThreadSummary(
        "branch", provider = Provider.Codex, title = "Fix", status = "needs_approval", activeTurnId = "a",
        settings = Provider.Codex.defaultSettings(), pendingApprovalCount = 1uL, epoch = "epoch", lastSeq = 9uL,
        lastCompletedSeq = 4uL, updatedAt = "now", parentThreadId = "original",
    )
    private val approval = ApprovalRequest(
        approvalId = "approve", threadId = "branch", turnId = "a", provider = Provider.Codex,
        kind = "command_execution", title = "Run", revision = 3uL, createdAt = "now",
        options = listOf("accept", "decline", "cancel").map { ApprovalOption(it, it, "") },
    )
    private val request = NextTurnRequest(source, listOf(approval), "하나 더", null)
    private val done = source.copy(activeTurnId = null, pendingApprovalCount = 0uL, status = "idle",
        lastSeq = 14uL, lastCompletedSeq = 12uL, lastCompletedTurnId = "a")

    @Test fun onlyExplicitOfferedDeclineCanBeUsed() {
        assertEquals("decline", request.decline)
        val cancel = approval.copy(options = listOf(ApprovalOption("cancel", "Cancel", "")))
        assertNull(NextTurnRequest(source, listOf(cancel), "q", null).decline)
        val deny = approval.copy(options = listOf(ApprovalOption("deny", "Refuse", "")))
        assertEquals("deny", NextTurnRequest(source, listOf(deny), "q", null).decline)
        assertNull(NextTurnRequest(source, listOf(approval, deny), "q", null).decline)
    }

    @Test fun originalApprovalAndRevisionMustStillBePresent() {
        assertTrue(request.matches(source, listOf(approval)))
        assertFalse(request.matches(done, emptyList()))
        assertFalse(request.matches(source, listOf(approval.copy(revision = 4uL))))
        assertFalse(request.matches(source, listOf(approval.copy(approvalId = "changed"))))
        assertFalse(request.matches(source.copy(activeTurnId = "new"), listOf(approval)))
        assertFalse(request.matches(source.copy(threadId = "original"), listOf(approval)))
        assertFalse(request.matches(source.copy(epoch = "new"), listOf(approval)))
        assertFalse(request.matches(source.copy(pendingApprovalCount = 2uL), listOf(approval)))
    }

    @Test fun onlyAnAdvancedSuccessfulCompletionReleases() {
        assertEquals(FollowUpStep.Wait, request.step(source))
        assertEquals(FollowUpStep.Wait, request.step(source.copy(status = "running", pendingApprovalCount = 0uL)))
        assertEquals(FollowUpStep.Send, request.step(done))
        for (invalid in listOf(null, done.copy(status = "error"), done.copy(lastError = "failed"),
            done.copy(interruptedReason = "transport_closed"), done.copy(lastCompletedSeq = 4uL),
            done.copy(lastCompletedSeq = null), done.copy(pendingApprovalCount = 1uL),
            done.copy(threadId = "original"), done.copy(epoch = "changed"), done.copy(provider = Provider.Claude),
            source.copy(activeTurnId = "another"), source.copy(status = "stopping"))) {
            assertEquals(FollowUpStep.KeepDraft, request.step(invalid))
        }
    }

    @Test fun missedInterruptionAndLaterSuccessCannotReleaseAnOlderInstruction() {
        assertEquals(FollowUpStep.KeepDraft, request.step(done.copy(lastCompletedTurnId = "unrelated")))
        assertEquals(FollowUpStep.KeepDraft, request.step(done.copy(lastCompletedTurnId = null)))
        val wire = WireJson.encodeToString(HarnessThreadSummary.serializer(), done)
        assertEquals(FollowUpStep.Send, request.step(WireJson.decodeFromString<HarnessThreadSummary>(wire)))
    }

    @Test fun keyboardQueueCannotSilentlyWithdrawAnApproval() {
        val running = source.copy(status = "running", pendingApprovalCount = 0uL)
        val queue = NextTurnRequest(running, emptyList(), "q", null)
        assertTrue(queue.matches(running, emptyList()))
        assertFalse(queue.matches(source, listOf(approval)))
        assertFalse(queue.matches(running, listOf(approval)))
        assertFalse(queue.matches(source.copy(pendingApprovalCount = 0uL), emptyList()))
        assertEquals(FollowUpStep.Wait, queue.step(source))
    }

    @Test fun changedOrUnconfirmedTextIsNeverAutoSent() {
        val draft = Draft(SavedDraft(request.text)) {}
        assertTrue(request.unchanged(draft))
        draft.text += "!"
        assertFalse(request.unchanged(draft))
        draft.text = request.text
        draft.send(SentDraft(request.text, WsClientMsg.SendTurn("old", source.threadId, request.text)))
        assertFalse(request.unchanged(draft))
        draft.restoreSent()
        assertEquals(request.text, draft.text)
        assertFalse(request.unchanged(draft))
    }
}
