package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.RecoveryRules
import java.util.UUID
import org.junit.Assert.*
import org.junit.Test

class InterruptedRecoveryTest {
    private val timestamp = "2026-12-20T00:00:00Z"

    private fun threadJson(
        id: String = "t-1",
        status: String = "idle",
        extra: String = "",
    ): String = """
        {
            "thread_id":"$id",
            "native_resume_id":"native-123",
            "provider":"codex",
            "title":"Fix recovery card",
            "cwd":"/workspace/nocap",
            "status":"$status",
            "settings":{"provider":"codex","approval_policy":"on-request"},
            "epoch":"ep-1",
            "last_seq":12,
            "updated_at":"$timestamp",
            "remote_shared":true$extra
        }
    """.trimIndent()

    @Test
    fun threadSummaryParsesBackwardsCompatiblyWithAndWithoutInterruptedReason() {
        val legacy = WireJson.decodeFromString<HarnessThreadSummary>(threadJson())
        assertNull(legacy.interruptedReason)
        assertNull(legacy.effectiveInterruptedReason)
        assertFalse(legacy.isInterrupted)

        val restarted = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(extra = ""","interrupted_reason":"interrupted_by_restart"""")
        )
        assertEquals("interrupted_by_restart", restarted.interruptedReason)
        assertEquals("interrupted_by_restart", restarted.effectiveInterruptedReason)
        assertTrue(restarted.isInterrupted)

        val transportFallback = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(status = "error", extra = ""","last_error":"transport_closed"""")
        )
        assertNull(transportFallback.interruptedReason)
        assertEquals("transport_closed", transportFallback.effectiveInterruptedReason)
        assertTrue(transportFallback.isInterrupted)

        val prefixedTransportError = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(status = "error", extra = ""","last_error":"transport_closed: broken pipe"""")
        )
        assertNull(prefixedTransportError.effectiveInterruptedReason)
        assertFalse(prefixedTransportError.isInterrupted)

        val unrelatedError = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(status = "error", extra = ""","last_error":"rate_limit_exceeded"""")
        )
        assertFalse(unrelatedError.isInterrupted)
        assertFalse(RecoveryRules.isInterruptedCode(unrelatedError.lastError))
        assertTrue(RecoveryRules.isInterruptedCode("interrupted_by_restart"))
        assertTrue(RecoveryRules.isInterruptedCode("transport_closed: eof"))
    }

    @Test
    fun activeOrRunningThreadIsNeverTreatedAsInterrupted() {
        val activeTurn = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(extra = ""","active_turn_id":"turn-9","interrupted_reason":"transport_closed"""")
        )
        assertFalse(activeTurn.isInterrupted)
        assertNull(activeTurn.effectiveInterruptedReason)

        for (status in listOf("running", "in_progress", "stopping")) {
            val running = WireJson.decodeFromString<HarnessThreadSummary>(
                threadJson(status = status, extra = ""","interrupted_reason":"interrupted_by_restart"""")
            )
            assertFalse("status=$status must suppress interrupted card", running.isInterrupted)
        }
    }

    @Test
    fun recoveryWorkspaceContextAndStateParseFullMinimalAndEnvelopedPayloads() {
        val fullJson = """
            {
                "thread_id":"t-1",
                "provider":"claude",
                "reason":"interrupted_by_restart",
                "interrupted_at":"$timestamp",
                "last_prompt_preview":"Refactor src/recovery.rs and run tests",
                "last_turn_id":"turn-7",
                "native_resume_id":"claude-sess-42",
                "cwd":"/workspace/nocap",
                "workspace":{
                    "git_branch":"wip/p0-p2-swarm",
                    "git_revision":"abcdef123456",
                    "git_status_short":[" M src/recovery.rs","?? src/new.rs"],
                    "git_diff_stat":" src/recovery.rs | 42 ++++++++++++++++++++++++++++++++++++++++++",
                    "dirty_files":2,
                    "future_workspace_field":true
                },
                "suggested_resume_prompt":"Inspect git diff and finish tests.",
                "stale_approvals_cleared":true,
                "can_resume_native":true,
                "future_top_field":"ignored"
            }
        """.trimIndent()

        val direct = RecoveryRules.decodeContextJson(fullJson)
        assertEquals("t-1", direct.threadId)
        assertEquals(Provider.Claude, direct.provider)
        assertEquals("interrupted_by_restart", direct.reason)
        assertEquals("Refactor src/recovery.rs and run tests", direct.lastPromptPreview)
        assertTrue(direct.staleApprovalsCleared)
        assertTrue(direct.canResumeNative)
        assertEquals("wip/p0-p2-swarm", direct.workspace?.gitBranch)
        assertEquals(2, direct.workspace?.dirtyFiles)
        assertEquals(2, direct.workspace?.gitStatusShort?.size)
        assertEquals(direct, WireJson.decodeFromString<ThreadRecoveryContext>(WireJson.encodeToString(direct)))

        val enveloped = RecoveryRules.decodeContextJson("""{"ok":true,"recovery":$fullJson}""")
        assertEquals(direct, enveloped)

        val minimal = RecoveryRules.decodeContextJson("""{"thread_id":"t-2","provider":"antigravity"}""")
        assertEquals(Provider.Antigravity, minimal.provider)
        assertEquals("interrupted_by_restart", minimal.reason)
        assertEquals(DEFAULT_SUGGESTED_RESUME_PROMPT, minimal.suggestedResumePrompt)
        assertNull(minimal.workspace)
        assertFalse(minimal.staleApprovalsCleared)
        assertFalse(minimal.canResumeNative)

        val minimalWs = WireJson.decodeFromString<ThreadRecoveryWorkspace>("{}")
        assertNull(minimalWs.gitBranch)
        assertTrue(minimalWs.gitStatusShort.isEmpty())
        assertEquals(0, minimalWs.dirtyFiles)

        val state = ThreadRecoveryState(threadId = "t-1", provider = Provider.Claude, context = direct)
        assertEquals("interrupted_by_restart", state.effectiveReason)
        assertEquals("Inspect git diff and finish tests.", state.suggestedPrompt)
        assertEquals(state, WireJson.decodeFromString<ThreadRecoveryState>(WireJson.encodeToString(state)))

        val failedEnvelope = assertThrows(IllegalArgumentException::class.java) {
            RecoveryRules.decodeContextJson("""{"ok":false,"error":"not_interrupted"}""")
        }
        assertEquals("not_interrupted", failedEnvelope.message)
    }

    @Test
    fun canWriteStrictlyGatesResumeAndDismissWhileViewOnlyStillSeesSummary() {
        val thread = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(extra = ""","interrupted_reason":"transport_closed"""")
        )
        val context = RecoveryRules.decodeContextJson(
            """{"thread_id":"t-1","provider":"codex","reason":"transport_closed","last_prompt_preview":"Continue"}"""
        )

        // View-only pairing: card is visible and read-only summary auto-fetches, but Resume & Dismiss are disabled.
        val viewOnlyState = ThreadRecoveryState(
            threadId = "t-1",
            provider = Provider.Codex,
            context = context,
            loadedMarker = RecoveryRules.markerFor(thread),
            allowWrite = false,
            offline = false,
        )
        assertTrue(RecoveryRules.shouldDisplayCard(thread, viewOnlyState))
        assertTrue(RecoveryRules.shouldAutoFetchContext(online = true, thread = thread, state = null))
        assertFalse(RecoveryRules.canResume(canWrite = false, state = viewOnlyState))
        assertFalse(RecoveryRules.canDismiss(canWrite = false, state = viewOnlyState))
        assertFalse(RecoveryRules.canResume(canWrite = true, state = viewOnlyState))
        assertFalse(RecoveryRules.canDismiss(canWrite = true, state = viewOnlyState))
        assertTrue(RecoveryRules.isViewOnly(canWrite = false, state = viewOnlyState))
        assertTrue(RecoveryRules.canRefresh(viewOnlyState))

        // Standalone canWrite = false with default ThreadRecoveryState also blocks mutations and marks view-only.
        val defaultState = ThreadRecoveryState(threadId = "t-1", provider = Provider.Codex, context = context)
        assertFalse(RecoveryRules.canResume(canWrite = false, state = defaultState))
        assertFalse(RecoveryRules.canDismiss(canWrite = false, state = defaultState))
        assertTrue(RecoveryRules.isViewOnly(canWrite = false, state = defaultState))

        // Offline writable pairing disables Resume & Dismiss without mislabeling as view-only.
        val offlineState = defaultState.copy(allowWrite = true, offline = true)
        assertFalse(RecoveryRules.canResume(canWrite = false, state = offlineState))
        assertFalse(RecoveryRules.canDismiss(canWrite = false, state = offlineState))
        assertFalse(RecoveryRules.isViewOnly(canWrite = false, state = offlineState))
        assertFalse(RecoveryRules.shouldAutoFetchContext(online = false, thread = thread, state = null))

        // Writable online idle state enables both 1-click Resume and Dismiss.
        assertTrue(RecoveryRules.canResume(canWrite = true, state = defaultState))
        assertTrue(RecoveryRules.canDismiss(canWrite = true, state = defaultState))
        assertFalse(RecoveryRules.isViewOnly(canWrite = true, state = defaultState))

        // Loading, resuming, dismissing, or dismissed disables duplicate clicks.
        for (busy in listOf(
            defaultState.copy(loading = true),
            defaultState.copy(resuming = true),
            defaultState.copy(dismissing = true),
            defaultState.copy(dismissed = true),
        )) {
            assertFalse(RecoveryRules.canResume(canWrite = true, state = busy))
            assertFalse(RecoveryRules.canDismiss(canWrite = true, state = busy))
        }
    }

    @Test
    fun dismissedMarkerHidesCurrentInterruptionButShowsFutureInterruption() {
        val first = WireJson.decodeFromString<HarnessThreadSummary>(
            threadJson(extra = ""","interrupted_reason":"interrupted_by_restart"""")
        )
        val firstMarker = RecoveryRules.markerFor(first)
        assertNotNull(firstMarker)

        val dismissed = ThreadRecoveryState(
            threadId = first.threadId,
            provider = first.provider,
            dismissed = true,
            dismissedMarker = firstMarker,
        )
        assertFalse(RecoveryRules.shouldDisplayCard(first, dismissed))
        assertFalse(RecoveryRules.shouldAutoFetchContext(online = true, thread = first, state = dismissed))

        val laterInterrupted = first.copy(lastSeq = 25uL, interruptedReason = "transport_closed")
        assertTrue(RecoveryRules.shouldDisplayCard(laterInterrupted, dismissed))
        assertTrue(RecoveryRules.shouldAutoFetchContext(online = true, thread = laterInterrupted, state = dismissed))
    }

    @Test
    fun buildRecoverRequestAlwaysMintsFreshUuidCommandIdAndResolvesPromptSafely() {
        val first = RecoveryRules.buildRecoverRequest(customPrompt = null, suggestedPrompt = "  Check git status  ")
        val second = RecoveryRules.buildRecoverRequest(customPrompt = "   ", suggestedPrompt = null)
        val custom = RecoveryRules.buildRecoverRequest(
            customPrompt = "  Keep valid edits and rerun cargo test  ",
            suggestedPrompt = "Ignored default",
        )

        assertNotNull(UUID.fromString(first.commandId))
        assertNotNull(UUID.fromString(second.commandId))
        assertNotEquals(first.commandId, second.commandId)

        assertEquals("Check git status", first.prompt)
        assertEquals(DEFAULT_SUGGESTED_RESUME_PROMPT, second.prompt)
        assertEquals("Keep valid edits and rerun cargo test", custom.prompt)

        assertThrows(IllegalArgumentException::class.java) {
            RecoveryRules.buildRecoverRequest(customPrompt = "Continue", suggestedPrompt = null, commandId = "   ")
        }

        val wire = WireJson.encodeToString(ThreadRecoverReq.serializer(), custom)
        val decodedReq = WireJson.decodeFromString<ThreadRecoverReq>(wire)
        assertEquals(custom, decodedReq)

        val reply = RecoveryRules.decodeRecoverReplyJson(
            """{"ok":true,"thread_id":"t-1","turn_id":"turn-8","message":"Resumed"}"""
        )
        assertTrue(reply.ok)
        assertEquals("t-1", reply.threadId)
        assertEquals("turn-8", reply.turnId)
    }

    @Test
    fun reasonAndErrorMappingsCoverRecoveryAndRelayGuardrailCodes() {
        assertEquals(R.string.recovery_reason_restart, RecoveryRules.reasonLabelRes("interrupted_by_restart"))
        assertEquals(R.string.recovery_reason_transport, RecoveryRules.reasonLabelRes("transport_closed: pipe"))
        assertEquals(R.string.recovery_reason_generic, RecoveryRules.reasonLabelRes("unexpected_stop"))

        assertEquals(R.string.error_not_interrupted, RecoveryRules.errorResId("not_interrupted"))
        assertEquals(R.string.error_relay_preview_required, RecoveryRules.errorResId("preview_required"))
        assertEquals(R.string.error_relay_preview_mismatch, RecoveryRules.errorResId("preview_mismatch"))
        assertEquals(R.string.error_target_protected_capacity, RecoveryRules.errorResId("target_protected_capacity"))
        assertEquals(R.string.error_target_banked_reset_required, RecoveryRules.errorResId("target_banked_reset_required"))
        assertEquals(R.string.error_target_not_ready, RecoveryRules.errorResId("target_not_ready"))
        assertEquals(R.string.error_turn_active, RecoveryRules.errorResId("turn_active"))
        assertEquals(R.string.error_forbidden, RecoveryRules.errorResId("permission_denied"))
    }
}
