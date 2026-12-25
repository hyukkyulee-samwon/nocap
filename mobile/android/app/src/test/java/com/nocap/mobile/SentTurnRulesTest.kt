package com.nocap.mobile

import com.nocap.mobile.core.AttachmentRef
import com.nocap.mobile.core.ChatItem
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.ThreadSnapshot
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.core.defaultSettings
import com.nocap.mobile.ui.SentTurnRules
import com.nocap.mobile.ui.userTurn
import java.time.Instant
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class SentTurnRulesTest {
    private val sentAt = Instant.parse("2026-12-25T12:00:00Z").toEpochMilli()

    private fun message(
        id: String, text: String, atMs: Long = sentAt + 500, attachments: Int = 0, role: String = "user", kind: String = "message",
    ) = ChatItem(
        id, role = role, kind = kind, text = text, timestamp = Instant.ofEpochMilli(atMs).toString(),
        metadata = if (attachments == 0) null else WireJson.parseToJsonElement(
            (1..attachments).joinToString(",", """{"attachments":[""", "]}") { """{"id":"att_$it.png"}""" },
        ),
    )

    private fun delivered(vararg items: ChatItem, prompt: String = "Fix it", attachments: Int = 0, known: Set<String> = emptySet()) =
        SentTurnRules.wasDelivered(items.toList(), prompt, (1..attachments).map { AttachmentRef("att_$it.png") }, sentAt, known)

    @Test fun findsTheTurnBehindTheReplyItAlreadyStarted() {
        assertTrue(delivered(
            message("old", "Hello", sentAt - 100_000), message("new", "Fix it"),
            message("reply", "On it", role = "assistant"), message("tool", "", role = "assistant", kind = "command"),
        ))
        assertTrue("surrounding space is not part of the prompt", delivered(message("new", "Fix it\n"), prompt = " Fix it"))
    }

    @Test fun steeringIsLookedForLikeATurnWithoutFiles() {
        val steer = WsClientMsg.SteerTurn("c", "t", "turn", "Fix it").userTurn!!
        assertEquals(Triple("t", "Fix it", 0), Triple(steer.threadId, steer.prompt, steer.attachments.size))
        val file = AttachmentRef("a.png")
        assertEquals(listOf(file), WsClientMsg.SendTurn("c", "t", "", attachments = listOf(file)).userTurn!!.attachments)
        assertNull(WsClientMsg.CloseThread("c", "t").userTurn)
    }

    @Test fun theSameWordsWithAnotherFileAreAnotherMessage() {
        val other = listOf(message("new", "Fix it", attachments = 1))
        assertTrue(SentTurnRules.wasDelivered(other, "Fix it", listOf(AttachmentRef("att_1.png", "image/png")), sentAt))
        assertFalse(SentTurnRules.wasDelivered(other, "Fix it", listOf(AttachmentRef("att_9.png", "image/png")), sentAt))
    }

    @Test fun textAndAttachmentsMustBothMatch() {
        assertFalse(delivered())
        assertFalse(delivered(message("new", "Fix it now")))
        assertFalse(delivered(message("reply", "Fix it", role = "assistant")))
        assertFalse(delivered(message("note", "Fix it", kind = "reasoning")))
        assertFalse(delivered(message("new", "Fix it"), attachments = 1))
        assertFalse(delivered(message("new", "Fix it", attachments = 2), attachments = 1))
        assertTrue(delivered(message("new", "Fix it", attachments = 2), attachments = 2))
        assertTrue("attachments alone", delivered(message("new", "", attachments = 1), prompt = "", attachments = 1))
    }

    @Test fun anEarlierIdenticalPromptIsNotTheOneSent() {
        assertTrue("the clocks may differ a little", delivered(message("new", "Fix it", sentAt - SentTurnRules.CLOCK_SKEW_MS)))
        assertFalse(delivered(message("old", "Fix it", sentAt - SentTurnRules.CLOCK_SKEW_MS - 1)))
        assertFalse(delivered(message("new", "Fix it").copy(timestamp = "")))
        // Sent twice in quick succession: only the message that was not there before counts.
        val first = message("first", "Fix it", sentAt - 5_000)
        assertFalse(delivered(first, known = setOf("first")))
        assertTrue(delivered(first, message("second", "Fix it"), known = setOf("first")))
    }

    private fun head(seq: Int, epoch: String = "e") = HarnessThreadSummary(
        threadId = "t", provider = Provider.Codex, title = "", status = "idle", settings = Provider.Codex.defaultSettings(),
        epoch = epoch, lastSeq = seq.toULong(), updatedAt = "2026-12-25T12:00:00Z",
    )

    @Test fun onlyASnapshotAsNewAsTheThreadIndexIsEvidence() {
        val snapshot = ThreadSnapshot(head(7), listOf(message("u", "Hi"), message("a", "Yo", role = "assistant")), epoch = "e", seq = 7uL)
        val state = MobileUiState(connection = ConnectionStatus("connected"), threads = listOf(head(7)), activeSnapshot = snapshot)
        assertSame(snapshot, SentTurnRules.currentSnapshot(state, "t"))
        assertSame(snapshot, SentTurnRules.currentSnapshot(state.copy(threads = listOf(head(6))), "t"))
        assertNull("cached before the drop", SentTurnRules.currentSnapshot(state.copy(threads = listOf(head(8))), "t"))
        assertNull("the Mac restarted", SentTurnRules.currentSnapshot(state.copy(threads = listOf(head(1, "new"))), "t"))
        assertNull(SentTurnRules.currentSnapshot(state.copy(connection = ConnectionStatus("reconnecting")), "t"))
        assertNull(SentTurnRules.currentSnapshot(state.copy(activeSnapshot = null), "t"))
        assertNull(SentTurnRules.currentSnapshot(state, "other"))

        assertEquals(setOf("u"), SentTurnRules.userMessageIds(state, "t"))
        assertEquals(emptySet<String>(), SentTurnRules.userMessageIds(state, "other"))
    }
}
