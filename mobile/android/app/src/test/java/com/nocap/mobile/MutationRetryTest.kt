package com.nocap.mobile

import com.nocap.mobile.core.ApprovalRequest
import com.nocap.mobile.core.CommandAckState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteRelayPreview
import com.nocap.mobile.core.RemoteRelayPreviewReq
import com.nocap.mobile.core.RemoteRelaySection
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

    @Test fun expiredPreviewKeepsEditsAcrossFailedRefreshAndReconcilesAvailableChoices() {
        val source = RemoteRelayPreviewReq(sourceThreadId = "t")
        fun section(id: String, included: Boolean) = RemoteRelaySection(id, id, id, "", included)
        val old = RemoteRelayPreview(sourceProvider = Provider.Codex, sourceLabel = "", recommendedTarget = Provider.Claude,
            reason = "", suggestedPrompt = "Continue", previewId = "p-1",
            sections = listOf(section("diff", true), section("plan", false), section("gone", true)))
        val initial = RelayHandoffState(source).withPreview(old)
        val next = old.copy(previewId = "p-2", suggestedPrompt = "New",
            sections = listOf(section("diff", true), section("plan", false), section("checks", true)))
        for (prompt in listOf("", "  검토해 주세요  ")) {
            val edited = initial.draft!!.copy(prompt = prompt, target = Provider.Antigravity)
                .withSection("diff", false).withSection("plan", true)
            val loading = initial.copy(draft = edited, previewStale = true).loadingPreview()
            assertFalse(loading.canLaunchPreview)
            assertNull(loading.launchRequest(old))
            val ready = loading.copy(error = "offline").loadingPreview().withPreview(next)
            assertTrue(ready.canLaunchPreview)
            assertEquals("p-2", ready.preview?.previewId)
            assertEquals(prompt, ready.draft?.prompt)
            assertEquals(setOf("plan", "checks"), ready.draft?.included)
            assertEquals(Provider.Antigravity, ready.draft?.target)
            assertNull(ready.launchRequest(old))
            val request = ready.launchRequest(next)!!
            assertEquals("p-2", request.previewId)
            assertEquals(prompt, request.customPrompt)
            assertEquals(listOf("plan", "checks"), request.includedSectionIds)
            assertEquals(Provider.Antigravity, request.targetProvider)
            assertEquals(Provider.Claude, ready.loadingPreview().withPreview(next.copy(targetCandidates = listOf(Provider.Claude))).draft?.target)
        }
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
