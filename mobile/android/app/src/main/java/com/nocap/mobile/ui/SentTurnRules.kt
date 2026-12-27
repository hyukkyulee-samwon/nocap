package com.nocap.mobile.ui

import com.nocap.mobile.core.AttachmentRef
import com.nocap.mobile.core.AttachmentRules
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.ThreadSnapshot
import com.nocap.mobile.core.WsClientMsg

/** What a message adds to a chat as the user's own words. */
internal class UserTurn(val threadId: String, val prompt: String, val attachments: List<AttachmentRef> = emptyList())

internal val WsClientMsg.userTurn: UserTurn? get() = when (this) {
    is WsClientMsg.SendTurn -> UserTurn(threadId, prompt, attachments)
    is WsClientMsg.SteerTurn -> UserTurn(threadId, prompt)
    else -> null
}

/** Works out from the Mac's own transcript whether a turn whose acknowledgement was lost got there. */
internal object SentTurnRules {
    /** Allowance for the phone's clock running ahead of the Mac's. */
    const val CLOCK_SKEW_MS = 30_000L

    /**
     * [threadId]'s snapshot once it has caught up with the thread index the Mac sent on reconnecting.
     * Until then the snapshot can be the one cached before the connection dropped.
     */
    fun currentSnapshot(state: MobileUiState, threadId: String): ThreadSnapshot? {
        if (state.connection.status != "connected") return null
        val head = state.threads.find { it.threadId == threadId } ?: return null
        return state.activeSnapshot?.takeIf {
            it.thread.threadId == threadId && it.epoch == head.epoch && it.seq >= head.lastSeq
        }
    }

    /** The user messages already there when a turn is sent, so an earlier identical prompt is not mistaken for it. */
    fun userMessageIds(state: MobileUiState, threadId: String): Set<String> =
        state.activeSnapshot?.takeIf { it.thread.threadId == threadId }?.items.orEmpty()
            .filter(::isUserMessage).mapTo(HashSet()) { it.id }

    fun wasDelivered(
        items: List<ChatItem>, prompt: String, attachments: List<AttachmentRef>, sentAtMs: Long, knownItemIds: Set<String> = emptySet(),
    ): Boolean = items.asReversed().any { item ->
        isUserMessage(item) && item.id !in knownItemIds &&
            matchesPrompt(item.text, prompt, attachments.size) &&
            // An upload keeps its id in the transcript, so another file under the same words is another message.
            AttachmentRules.parseAttachments(item.metadata).map { it.id }.sorted() == attachments.map { it.path }.sorted() &&
            GroupingText.millis(item.timestamp) >= sentAtMs - CLOCK_SKEW_MS
    }

    /**
     * Whether what was [sent] into the running turn is still to be read. Codex adds such a message to the chat only when it
     * reads it, so until then nothing there shows it. A command that nocap answers by itself never gets to Codex.
     */
    fun awaitsReading(sent: TrackedCommand?, activeTurnId: String?, items: List<ChatItem>): Boolean {
        if (sent?.ack?.ok != true) return false
        val steer = sent.message as? WsClientMsg.SteerTurn
        if (steer == null || steer.expectedTurnId != activeTurnId) return false
        val (answered, read) = items.filter(::isUserMessage).partition { it.isLocal }
        return answered.none { it.id !in sent.knownItemIds && it.text == steer.prompt.trim() } &&
            read.lastOrNull()?.let { it.id in sent.knownItemIds } == true
    }

    /** Codex prefixes one note per non-image attachment, including on attachment-only turns. */
    private fun matchesPrompt(text: String, prompt: String, attachmentCount: Int): Boolean {
        val expected = prompt.trim()
        var remaining = text.trim()
        if (remaining == expected) return true
        repeat(attachmentCount) {
            val line = remaining.substringBefore('\n').trimEnd()
            if (!line.startsWith("[Attached ") || !line.endsWith(']')) return false
            remaining = remaining.substringAfter('\n', "").trimStart()
            if (remaining == expected) return true
        }
        return false
    }

    private fun isUserMessage(item: ChatItem) = item.role == "user" && item.kind == "message"
}
