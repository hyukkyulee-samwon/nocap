package com.nocap.mobile.ui

import com.nocap.mobile.core.*

internal val HarnessThreadSummary.awaitingApproval: Boolean
    get() = status == "needs_approval" || pendingApprovalCount != 0uL

internal enum class FollowUpStep { Wait, Send, KeepDraft }

/**
 * Captured when the user taps send. Only the intent to send is transient. The actual text
 * stays in the ordinary saved draft until the Mac can accept a new, independent turn.
 */
internal class NextTurnRequest(
    val source: HarnessThreadSummary,
    val approvals: List<ApprovalRequest>,
    val text: String,
    val settings: ProviderSettings?,
) {
    private val soleRequest = approvals.singleOrNull()
    val decline = soleRequest?.options?.firstOrNull { it.id in setOf("decline", "deny", "reject_once") }?.id

    fun matches(thread: HarnessThreadSummary?, current: List<ApprovalRequest>): Boolean {
        if (thread == null || source.threadId != thread.threadId || source.epoch != thread.epoch ||
            source.provider != thread.provider || source.settings != thread.settings ||
            source.activeTurnId == null || source.activeTurnId != thread.activeTurnId ||
            thread.status !in setOf("running", "needs_approval") ||
            source.lastCompletedSeq != thread.lastCompletedSeq ||
            thread.pendingApprovalCount != approvals.size.toULong() ||
            thread.awaitingApproval != approvals.isNotEmpty() || current.size != approvals.size) return false
        return approvals.all { original ->
            original.threadId == source.threadId && original.provider == source.provider &&
                (original.turnId == null || original.turnId == source.activeTurnId) &&
                current.any { it.approvalId == original.approvalId && it.revision == original.revision }
        }
    }

    fun unchanged(draft: Draft) = draft.text == text && text.isNotBlank() &&
        draft.attachments.isEmpty() && draft.resumeCommand("") == null

    /** Do not treat a stop, reconnect, provider switch, or a later running turn as success. */
    fun step(thread: HarnessThreadSummary?): FollowUpStep {
        if (thread == null || source.threadId != thread.threadId || source.epoch != thread.epoch ||
            source.provider != thread.provider || source.settings != thread.settings ||
            thread.lastSeq < source.lastSeq || !thread.lastError.isNullOrEmpty() || thread.isInterrupted)
            return FollowUpStep.KeepDraft
        if (thread.activeTurnId == source.activeTurnId && thread.activeTurnId != null &&
            thread.status in setOf("running", "needs_approval")) return FollowUpStep.Wait
        if (thread.activeTurnId != null || thread.status != "idle" || thread.awaitingApproval ||
            source.activeTurnId == null || thread.lastCompletedTurnId != source.activeTurnId ||
            (thread.lastCompletedSeq ?: 0uL) <= source.lastSeq) return FollowUpStep.KeepDraft
        return FollowUpStep.Send
    }
}
