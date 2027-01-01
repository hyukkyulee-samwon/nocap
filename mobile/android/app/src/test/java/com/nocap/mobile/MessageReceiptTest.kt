package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import kotlinx.serialization.encodeToString
import org.junit.Assert.*
import org.junit.Test

class MessageReceiptTest {
    @Test fun serverMustConfirmTheSpecificRestoredCommand() {
        val sent = WsClientMsg.SendTurn("cmd", "thread", "hello")
        val draft = Draft(SavedDraft("hello")) {}
        draft.send(SentDraft("hello", sent))
        val restored = Draft(WireJson.decodeFromString<SavedDraft>(WireJson.encodeToString(draft.toSaved()))) {}
        val pending = checkNotNull(restored.resumeCommand("unsure"))
        assertNull(pending.receiptResult(ReceiptCheck("other", ReceiptStatus.Accepted), "refused"))
        assertNull(pending.receiptResult(ReceiptCheck("cmd", ReceiptStatus.Unknown), "refused"))
        val accepted = checkNotNull(pending.receiptResult(ReceiptCheck("cmd", ReceiptStatus.Accepted), "refused"))
        assertFalse(accepted.uncertain)
        assertEquals(sent.commandId, accepted.ack?.commandId)
        assertEquals(sent.threadId, accepted.ack?.threadId)
        assertNull(accepted.receiptResult(ReceiptCheck("cmd", ReceiptStatus.Rejected), "refused"))
        restored.settleTurn(accepted, emptyList()) { "" }
        assertTrue(restored.toSaved().isEmpty)
    }

    @Test fun refusalKeepsTheOriginalDraftAndNeverClearsAnEdit() {
        val message = WsClientMsg.SteerTurn("cmd", "branch", "turn", "original")
        val draft = Draft(SavedDraft(sent = SentDraft("original", message))) {}
        val pending = checkNotNull(draft.resumeCommand("unsure"))
        draft.text = "edited"
        val refused = checkNotNull(pending.receiptResult(ReceiptCheck("cmd", ReceiptStatus.Rejected), "refused"))
        draft.settleTurn(refused, emptyList()) { "" }
        assertEquals("original\nedited", draft.text)
        assertEquals(AttentionReason.Rejected, refused.deliveryProblem(null))
    }

    @Test fun missingMalformedOrOfflineReceiptsAreNeverSuccessOrRejection() {
        for (status in listOf(null, "unknown", "unconfirmed", "invalid")) {
            assertEquals(ReceiptStatus.Unknown, ReceiptStatus.fromResponse(200, status))
        }
        for (code in listOf(0, 401, 403, 500, 503)) {
            assertEquals(ReceiptStatus.Unknown, ReceiptStatus.fromResponse(code, "accepted"))
        }
        assertEquals(ReceiptStatus.Legacy, ReceiptStatus.fromResponse(404, null))
        assertEquals(ReceiptStatus.Accepted, ReceiptStatus.fromResponse(200, "accepted"))
        assertEquals(ReceiptStatus.Rejected, ReceiptStatus.fromResponse(200, "rejected"))
    }
}
