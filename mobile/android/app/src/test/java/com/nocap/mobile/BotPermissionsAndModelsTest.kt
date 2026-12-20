package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.bots.*
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.*
import org.junit.Test

class BotPermissionsAndModelsTest {

    @Test
    fun fourWayDeviceScopeMatrixStrictlyEnforcesWriteAndApprovalGates() {
        data class Case(
            val allowWrite: Boolean,
            val allowApprovals: Boolean,
            val expectedMode: BotScopeMode,
            val expectedViewOnly: Boolean,
            val expectedTrigger: Boolean,
            val expectedToggle: Boolean,
            val expectedRespond: Boolean,
        )

        val matrix = listOf(
            Case(
                allowWrite = false,
                allowApprovals = false,
                expectedMode = BotScopeMode.ViewOnly,
                expectedViewOnly = true,
                expectedTrigger = false,
                expectedToggle = false,
                expectedRespond = false,
            ),
            Case(
                allowWrite = true,
                allowApprovals = false,
                expectedMode = BotScopeMode.WriteOnly,
                expectedViewOnly = false,
                expectedTrigger = true,
                expectedToggle = true,
                expectedRespond = false,
            ),
            Case(
                allowWrite = false,
                allowApprovals = true,
                expectedMode = BotScopeMode.ApprovalsOnly,
                expectedViewOnly = false,
                expectedTrigger = false,
                expectedToggle = false,
                expectedRespond = true,
            ),
            Case(
                allowWrite = true,
                allowApprovals = true,
                expectedMode = BotScopeMode.FullAccess,
                expectedViewOnly = false,
                expectedTrigger = true,
                expectedToggle = true,
                expectedRespond = true,
            ),
        )

        for (c in matrix) {
            val onlinePerms = BotPermissions(
                online = true,
                allowWrite = c.allowWrite,
                allowApprovals = c.allowApprovals,
            )
            assertEquals(c.expectedMode, onlinePerms.scopeMode)
            assertEquals(c.expectedViewOnly, onlinePerms.isViewOnly)
            assertTrue("read-only fetch must work online for $c", onlinePerms.canFetchBots)
            assertTrue("read-only runs must work online for $c", onlinePerms.canFetchRuns)
            assertTrue("pure dry-run simulation must work online for $c", onlinePerms.canDryRun)
            assertEquals("canTriggerRun mismatch for $c", c.expectedTrigger, onlinePerms.canTriggerRun)
            assertEquals("canToggleBot mismatch for $c", c.expectedToggle, onlinePerms.canToggleBot)
            assertEquals("canRespondNeedsYou mismatch for $c", c.expectedRespond, onlinePerms.canRespondNeedsYou)

            val offlinePerms = onlinePerms.copy(online = false)
            assertEquals(c.expectedMode, offlinePerms.scopeMode)
            assertFalse(offlinePerms.canFetchBots)
            assertFalse(offlinePerms.canFetchRuns)
            assertFalse(offlinePerms.canDryRun)
            assertFalse(offlinePerms.canTriggerRun)
            assertFalse(offlinePerms.canToggleBot)
            assertFalse(offlinePerms.canRespondNeedsYou)
        }
    }

    private class FakeBotsTransport : BotsTransport {
        var fetchCount = 0
        var runsCount = 0
        var dryRunCount = 0
        var triggerCount = 0
        var toggleCount = 0
        var respondCount = 0
        var lastRespondNote: String? = null

        override fun fetchBots(endpoint: String, bearer: String): String {
            fetchCount++
            return """
                {
                  "ok": true,
                  "snapshot": {
                    "bots": [{
                      "id": "bot-1",
                      "name": "Nightly Test Health",
                      "enabled": true,
                      "status": "idle",
                      "provider": "codex",
                      "cwd": "/Users/alice/private/nocap",
                      "permission_mode": "read_only"
                    }],
                    "needs_you": [{
                      "id": "ny-1",
                      "bot_id": "bot-1",
                      "bot_name": "Nightly Test Health",
                      "run_id": "run-1",
                      "provider": "codex",
                      "status": "pending",
                      "title": "Review worktree patch",
                      "summary": "2 files updated",
                      "cwd": "/Users/alice/private/nocap",
                      "suggested_actions": [
                        {"id": "merge_worktree", "label_en": "Merge", "label_ko": "병합", "style": "primary"}
                      ],
                      "created_at": "2026-12-20T00:00:00Z"
                    }],
                    "active_run_count": 0,
                    "pending_needs_you_count": 1
                  }
                }
            """.trimIndent()
        }

        override fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String {
            runsCount++
            return """{"ok":true,"bot_id":"$botId","runs":[]}"""
        }

        override fun dryRunBot(endpoint: String, bearer: String, botId: String): String {
            dryRunCount++
            return """
                {
                  "ok": true,
                  "dry_run": {
                    "admitted": false,
                    "deny_reason": "quota_depleted_or_banked_trap",
                    "next_scheduled_runs": ["2026-12-20T04:00:00Z"],
                    "candidates": [],
                    "evaluated_at": "2026-12-20T00:05:00Z"
                  }
                }
            """.trimIndent()
        }

        override fun triggerBotRun(endpoint: String, bearer: String, botId: String): String {
            triggerCount++
            return """{"ok":true,"started":true,"run_id":"run-2"}"""
        }

        override fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String {
            toggleCount++
            return """{"ok":true,"enabled":$enabled}"""
        }

        override fun respondNeedsYou(
            endpoint: String,
            bearer: String,
            itemId: String,
            actionId: String,
            note: String,
        ): String {
            respondCount++
            lastRespondNote = note
            return """{"ok":true,"message":"Applied"}"""
        }
    }

    @Test
    fun controllerBlocksMutationsWithoutRequiredDeviceScopesBeforeCallingTransport() {
        val creds = BotsCredentials("dev-1", "https://example.trycloudflare.com", "ncp_dev.secret")
        val scope = CoroutineScope(Dispatchers.Unconfined)

        // 1. View only (!allowWrite && !allowApprovals)
        val viewTransport = FakeBotsTransport()
        val viewCtrl = BotsController(scope, viewTransport, Dispatchers.Unconfined)
        viewCtrl.syncEnvironment(BotPermissions(online = true, allowWrite = false, allowApprovals = false), creds)

        assertTrue(viewCtrl.refresh())
        assertTrue(viewCtrl.loadBotRuns("bot-1"))
        assertTrue(viewCtrl.dryRunBot("bot-1"))
        assertEquals(1, viewTransport.fetchCount)
        assertEquals(1, viewTransport.runsCount)
        assertEquals(1, viewTransport.dryRunCount)

        assertFalse(viewCtrl.triggerRun("bot-1"))
        assertEquals("write access required", viewCtrl.ui.value.error)
        assertFalse(viewCtrl.toggleBot("bot-1", false))
        assertEquals("write access required", viewCtrl.ui.value.error)
        assertFalse(viewCtrl.respondNeedsYou("ny-1", "merge_worktree", "ok"))
        assertEquals("approval access required", viewCtrl.ui.value.error)
        assertEquals(0, viewTransport.triggerCount)
        assertEquals(0, viewTransport.toggleCount)
        assertEquals(0, viewTransport.respondCount)

        // Sanitized state inside controller never retains raw Mac paths
        assertEquals("nocap", viewCtrl.ui.value.bots.single().project)
        assertEquals("nocap", viewCtrl.ui.value.pendingNeedsYou.single().project)
        assertFalse(WireJson.encodeToString(viewCtrl.ui.value.snapshot).contains("/Users/alice"))

        // 2. Write only (allowWrite && !allowApprovals)
        val writeTransport = FakeBotsTransport()
        val writeCtrl = BotsController(scope, writeTransport, Dispatchers.Unconfined)
        writeCtrl.syncEnvironment(BotPermissions(online = true, allowWrite = true, allowApprovals = false), creds)
        assertTrue(writeCtrl.triggerRun("bot-1"))
        assertTrue(writeCtrl.toggleBot("bot-1", false))
        assertFalse(writeCtrl.respondNeedsYou("ny-1", "merge_worktree"))
        assertEquals(1, writeTransport.triggerCount)
        assertEquals(1, writeTransport.toggleCount)
        assertEquals(0, writeTransport.respondCount)
        assertEquals("approval access required", writeCtrl.ui.value.error)

        // 3. Approvals only (!allowWrite && allowApprovals)
        val approvalTransport = FakeBotsTransport()
        val approvalCtrl = BotsController(scope, approvalTransport, Dispatchers.Unconfined)
        approvalCtrl.syncEnvironment(BotPermissions(online = true, allowWrite = false, allowApprovals = true), creds)
        assertFalse(approvalCtrl.triggerRun("bot-1"))
        assertFalse(approvalCtrl.toggleBot("bot-1", true))
        assertTrue(approvalCtrl.respondNeedsYou("ny-1", "merge_worktree", "approved"))
        assertEquals(0, approvalTransport.triggerCount)
        assertEquals(0, approvalTransport.toggleCount)
        assertEquals(1, approvalTransport.respondCount)
        assertEquals("approved", approvalTransport.lastRespondNote)

        // 4. Full access (allowWrite && allowApprovals), online vs offline
        val fullTransport = FakeBotsTransport()
        val fullCtrl = BotsController(scope, fullTransport, Dispatchers.Unconfined)
        fullCtrl.syncEnvironment(BotPermissions(online = true, allowWrite = true, allowApprovals = true), creds)
        assertTrue(fullCtrl.triggerRun("bot-1"))
        assertTrue(fullCtrl.toggleBot("bot-1", true))
        assertTrue(fullCtrl.respondNeedsYou("ny-1", "merge_worktree"))
        assertEquals(1, fullTransport.triggerCount)
        assertEquals(1, fullTransport.toggleCount)
        assertEquals(1, fullTransport.respondCount)

        fullCtrl.syncEnvironment(BotPermissions(online = false, allowWrite = true, allowApprovals = true), creds)
        assertFalse(fullCtrl.refresh())
        assertFalse(fullCtrl.dryRunBot("bot-1"))
        assertFalse(fullCtrl.triggerRun("bot-1"))
        assertFalse(fullCtrl.toggleBot("bot-1", false))
        assertFalse(fullCtrl.respondNeedsYou("ny-1", "merge_worktree"))
        assertEquals(1, fullTransport.triggerCount)
        assertEquals(1, fullTransport.toggleCount)
        assertEquals(1, fullTransport.respondCount)
    }

    @Test
    fun pathProjectionAndWireSerializationStripRawHomeDirectories() {
        assertEquals("nocap", BotPathRules.projectFolderName("/Users/example/projects/nocap"))
        assertEquals("nocap", BotPathRules.projectFolderName("/Users/example/projects/nocap/"))
        assertEquals("nocap", BotPathRules.projectFolderName("C:\\Users\\example\\nocap\\"))
        assertEquals("nocap-app", BotPathRules.projectFolderName("nocap-app"))
        for (invalid in listOf(null, "", "   ", "/", "///", ".", "..", "~", "C:", "C:\\")) {
            assertNull("expected null for $invalid", BotPathRules.projectFolderName(invalid))
        }

        val rawPayload = """
            {
              "bots": [{
                "id": "b-audit",
                "name": "Security Audit",
                "enabled": true,
                "status": "blocked_by_gate",
                "provider": "claude",
                "cwd": "/Users/secretuser/work/my-service/",
                "permission_mode": "worktree_write",
                "schedule_kind": "interval",
                "interval_mins": 120,
                "min_surplus_pct": 25.0,
                "safety_margin_pct": 10.0,
                "max_runs_per_day": 4,
                "runs_today": 1,
                "pending_needs_you_count": 1,
                "last_gate_denial": "quota_depleted_or_banked_trap",
                "future_unknown_field": "ignored"
              }],
              "needs_you": [{
                "id": "ny-42",
                "bot_id": "b-audit",
                "bot_name": "Security Audit",
                "run_id": "r-99",
                "provider": "claude",
                "status": "pending",
                "title": "Cargo audit patch",
                "summary": "Updated lockfile",
                "cwd": "/Users/secretuser/work/my-service",
                "worktree_branch": "nocap/b-audit-99",
                "suggested_actions": [
                  {"id": "merge_worktree", "label_en": "Merge Worktree", "label_ko": "워크트리 병합", "style": "primary"},
                  {"id": "discard_worktree", "label_en": "Discard", "label_ko": "폐기", "style": "danger"}
                ],
                "created_at": "2026-12-20T01:00:00Z"
              }],
              "active_run_count": 0,
              "pending_needs_you_count": 1
            }
        """.trimIndent()

        val decoded = WireJson.decodeFromString<RemoteBotsSnapshot>(rawPayload)
        val bot = decoded.bots.single()
        assertEquals("my-service", bot.project)
        assertEquals(BotStatusKind.BlockedByGate, bot.statusKind)
        assertEquals(BotPermissionKind.WorktreeWrite, bot.permissionKind)
        assertTrue(bot.isWorktreeWrite)
        assertEquals(GateDenyReasonKind.QuotaDepletedOrBankedTrap, bot.lastGateDenialKind)

        val ny = decoded.pendingItems.single()
        assertEquals("my-service", ny.project)
        assertEquals("Merge Worktree", ny.suggestedActions[0].localizedLabel(korean = false))
        assertEquals("워크트리 병합", ny.suggestedActions[0].localizedLabel(korean = true))
        assertTrue(ny.suggestedActions[0].isPrimary)
        assertTrue(ny.suggestedActions[1].isDanger)

        val reencoded = WireJson.encodeToString(decoded.sanitized())
        assertFalse("sanitized JSON must never contain Mac home path", reencoded.contains("secretuser"))
        assertTrue(reencoded.contains("my-service"))
    }

    @Test
    fun dryRunAndRunRecordsDecodeCookOrderTrapAndAllThirteenGateReasonsHaveBilingualText() {
        val dryRunJson = """
            {
              "admitted": false,
              "deny_reason": "quota_depleted_or_banked_trap",
              "next_scheduled_runs": ["2026-12-20T06:00:00Z"],
              "candidates": [{
                "account_id": "acc-codex-1",
                "label": "Codex Pro #1",
                "provider": "codex",
                "remaining_pct": 0.0,
                "protected_pct": 25.0,
                "safety_margin_pct": 10.0,
                "surplus_pct": -35.0,
                "session_5h_remaining_pct": 0.0,
                "quota_age_secs": 45,
                "admitted": false,
                "deny_reason": "quota_depleted_or_banked_trap",
                "detail": "0% weekly quota with expiring banked reset"
              }],
              "evaluated_at": "2026-12-20T01:05:00Z"
            }
        """.trimIndent()

        val dry = WireJson.decodeFromString<RemoteBotDryRunReport>(dryRunJson)
        assertFalse(dry.admitted)
        assertEquals(GateDenyReasonKind.QuotaDepletedOrBankedTrap, dry.denyReasonKind)
        val cand = dry.candidates.single()
        assertEquals(35.0, cand.effectiveFloorPct, 0.001)
        assertEquals(GateDenyReasonKind.QuotaDepletedOrBankedTrap, cand.denyReasonKind)

        val runJson = """
            {
              "id": "run-7",
              "bot_id": "b-1",
              "bot_name": "Docs Drift",
              "trigger": "catch_up",
              "outcome": "needs_you",
              "provider": "antigravity",
              "started_at": "2026-12-20T01:00:00Z",
              "duration_ms": 14200,
              "exit_code": 0,
              "summary": "Found 1 outdated README section",
              "output_redacted": "token=[REDACTED]",
              "worktree_path": "/Users/alice/.nocap/wt/docs-7",
              "redactions_applied": 1
            }
        """.trimIndent()
        val run = WireJson.decodeFromString<RemoteBotRunSummary>(runJson)
        assertEquals(BotRunTriggerKind.CatchUp, run.triggerKind)
        assertEquals(BotRunOutcomeKind.NeedsYou, run.outcomeKind)
        assertEquals("docs-7", run.worktreeFolder)
        assertFalse(WireJson.encodeToString(run.sanitized()).contains("/Users/alice"))

        assertEquals(13, GateDenyReasonKind.entries.size)
        for (reason in GateDenyReasonKind.entries) {
            val en = BotsI18n.English.gateDenyExplanation(reason.wireCode)
            val ko = BotsI18n.Korean.gateDenyExplanation(reason.wireCode)
            assertTrue("EN explanation blank for $reason", en.isNotBlank())
            assertTrue("KO explanation blank for $reason", ko.isNotBlank())
            assertNotEquals("EN and KO should differ for $reason", en, ko)
        }
    }
}
