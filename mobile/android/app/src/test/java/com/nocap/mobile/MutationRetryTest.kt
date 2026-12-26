package com.nocap.mobile

import com.nocap.mobile.core.ApprovalRequest
import com.nocap.mobile.core.CommandAckState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteRelayPreview
import com.nocap.mobile.core.RemoteRelayPreviewReq
import com.nocap.mobile.core.ThreadRecoveryState
import com.nocap.mobile.ui.ApprovalChoices
import com.nocap.mobile.ui.RecoveryRules
import com.nocap.mobile.ui.RelayHandoffState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** What repeating a request does after its first answer was lost. */
class MutationRetryTest {
    @Test fun unconfirmedRecoveryRepeatsItsCommandIdOnlyForTheSamePrompt() {
        val confirmed = ThreadRecoveryState("t", Provider.Claude, lastCommandId = "c-1")
        assertNull(RecoveryRules.retryCommandId(confirmed, "Go on"))
        val lost = confirmed.copy(unconfirmedPrompt = "Go on")
        assertEquals("c-1", RecoveryRules.retryCommandId(lost, " Go on "))
        assertNull("the Mac refuses an id it knows with another prompt", RecoveryRules.retryCommandId(lost, "Start over"))
        val sentDefault = confirmed.copy(unconfirmedPrompt = RecoveryRules.buildRecoverRequest(null, null, "c-1").prompt)
        assertEquals("c-1", RecoveryRules.retryCommandId(sentDefault, null))
        assertNull(RecoveryRules.retryCommandId(lost.copy(lastCommandId = null), "Go on"))
    }

    @Test fun onlyTunnelFailuresLeaveARequestUnconfirmed() {
        assertTrue(RecoveryRules.isUnconfirmed("http_502"))
        for (answer in listOf(null, "http_403", "command_id_conflict", "preview_expired")) {
            assertFalse("$answer", RecoveryRules.isUnconfirmed(answer))
        }
    }

    @Test fun relayRetryLaunchesTheSamePreviewWhileTheMacStillHasIt() {
        val empty = RelayHandoffState(RemoteRelayPreviewReq(sourceThreadId = "t"), error = "offline")
        assertFalse("the preview itself failed to load", empty.canLaunchPreview)
        val lost = empty.copy(unconfirmed = true, preview = RemoteRelayPreview(
            sourceProvider = Provider.Codex, sourceLabel = "", recommendedTarget = Provider.Claude, reason = "",
            suggestedPrompt = "", previewId = "p-1",
        ))
        assertTrue(lost.canLaunchPreview)
        assertFalse(lost.copy(previewStale = true).canLaunchPreview)
        assertFalse(lost.copy(executing = true).canLaunchPreview)
        assertFalse(lost.copy(completed = true).canLaunchPreview)
        assertTrue(RelayHandoffState.isStalePreview("preview_expired"))
        assertFalse(RelayHandoffState.isStalePreview("http_502"))
        assertFalse(RelayHandoffState.isStalePreview(null))
    }

    @Test fun approvalSheetClosesOnceTheMacHasNothingPending() {
        val request = ApprovalRequest("a", "t", provider = Provider.Claude, kind = "user_input", title = "a",
            revision = 1uL, createdAt = "2026-12-25T00:00:00Z")
        val unconfirmed = CommandAckState("c", false, "unconfirmed")
        fun finished(pending: List<ApprovalRequest>, submitted: ApprovalRequest?, ack: CommandAckState?, upToDate: Boolean) =
            ApprovalChoices(pending, null, submitted, ack).finished(upToDate)

        assertTrue(finished(emptyList(), null, null, upToDate = false))
        assertTrue("answered elsewhere while disconnected", finished(emptyList(), request, unconfirmed, upToDate = true))
        assertFalse("a list from before the reconnect", finished(emptyList(), request, unconfirmed, upToDate = false))
        assertFalse("the answer is still on its way", finished(emptyList(), request, null, upToDate = true))
        assertFalse(finished(listOf(request), request, unconfirmed, upToDate = true))
        assertTrue(finished(listOf(request), request, CommandAckState("c", true), upToDate = false))
    }
}
