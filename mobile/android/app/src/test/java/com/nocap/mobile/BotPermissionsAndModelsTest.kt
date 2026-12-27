package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.bots.*
import com.nocap.mobile.ui.resolvePairedRestBase
import java.time.Instant
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class BotPermissionsAndModelsTest {

    @Test
    fun worktreeDecisionsAskBeforeMergingOrDeleting() {
        val item = RemoteNeedsYouItem("ny", "bot", provider = Provider.Codex, title = "Review", createdAt = "")
        for (branch in listOf(null, "  ", "nocap/review")) {
            val decision = item.copy(worktreeBranch = branch)
            assertTrue(decision.needsConfirmation("merge_worktree"))
            assertEquals(branch == "nocap/review", decision.needsConfirmation("discard_worktree"))
            assertEquals(branch == "nocap/review", decision.needsConfirmation("dismiss"))
            assertFalse(decision.needsConfirmation("acknowledge"))
            assertFalse(decision.needsConfirmation("snooze_4h"))
        }
    }

    @Test
    fun ignoredFileNoticeOnlyNamesFilesOutsidePrivacyMode() {
        val error = "would_overwrite_ignored: local.json, 내 설정.txt; nothing was merged"
        for (strings in listOf(BotsI18n.Korean, BotsI18n.English)) {
            val masked = strings.errorMessage(error, privacy = true)
            assertFalse(masked.contains("local.json"))
            assertFalse(masked.contains("내 설정.txt"))
            assertEquals("$masked\nlocal.json, 내 설정.txt", strings.errorMessage(error))
        }
    }

    @Test
    fun pauseWarnsOnlyAboutWaitingDecisionsAndRunningWork() {
        val idle = RemoteBotSummary("bot", "Bot")
        val waiting = idle.copy(pendingNeedsYouCount = 2)
        val running = idle.copy(status = "running")
        val both = waiting.copy(status = "running")
        for (strings in listOf(BotsI18n.Korean, BotsI18n.English)) {
            assertTrue(strings.botPauseWarnings(idle).isEmpty())
            val expires = strings.botPauseWarnings(waiting).single()
            val finishes = strings.botPauseWarnings(running).single()
            assertTrue(expires.contains(if (strings.korean) "2건이 만료" else "2 item(s) waiting"))
            assertTrue(finishes.contains(if (strings.korean) "실행 기록" else "Check it in Runs"))
            assertEquals(listOf(expires, finishes), strings.botPauseWarnings(both))
            assertTrue(strings.botPauseWarnings(both.copy(enabled = false)).isEmpty())
        }
    }

    @Test
    fun decisionRefusalsExplainKnownPrefixesAndRespectPrivacy() {
        val checkout = "base_branch_not_checked_out: check out release/private first"
        val conflict = "merge_conflict: private.txt; merge aborted, release/private is unchanged"
        val errors = listOf(
            "base_dirty: commit or stash changes in /private", conflict, "worktree_sensitive_only: nothing safe to merge",
            checkout, "base_branch_unknown", "would_overwrite_ignored: private.json; nothing was merged", "worktree_sensitive_commit",
            "merge_failed: could not merge nocap/private into main; merge aborted",
            "merge_signing_failed: could not sign the merge commit", "merge_abort_failed",
            "worktree_inspection_failed: private", "worktree_autocommit_failed: git add failed", "worktree_not_found",
            "worktree_dirty: new edits appeared during merge", "tampered_worktree_gitfile: private", "not_a_nocap_worktree",
            "invalid_base_branch", "worktree_create_failed", "not_a_git_repo", "git_repo_has_no_commits", "cwd_not_found",
            "git_unavailable", "git status timed out after 10s",
        )
        for (strings in listOf(BotsI18n.Korean, BotsI18n.English)) {
            for (error in errors) {
                val message = strings.errorMessage(error)
                assertTrue(message.isNotBlank())
                assertFalse(message.contains(error.substringBefore(':')))
                assertFalse(strings.errorMessage(error, privacy = true).contains("private"))
            }
            assertEquals(if (strings.korean) "먼저 release/private 브랜치를 체크아웃해 주세요." else "Check out release/private first.",
                strings.errorMessage(checkout))
            assertTrue(strings.errorMessage(conflict).endsWith("private.txt"))
            assertEquals("unknown: merge_failed", strings.errorMessage("unknown: merge_failed"))
        }
    }

    @Test
    fun decisionRefusalsLeaveOutNamesTheMacHasReplaced() {
        for (strings in listOf(BotsI18n.Korean, BotsI18n.English)) {
            val conflict = strings.errorMessage("merge_conflict", privacy = true)
            assertEquals(conflict, strings.errorMessage("merge_conflict: [path] merge aborted, main is unchanged"))
            assertEquals("$conflict\n[path] README.md",
                strings.errorMessage("merge_conflict: [path] README.md; merge aborted, main is unchanged"))
            val ignored = strings.errorMessage("would_overwrite_ignored", privacy = true)
            assertEquals(ignored, strings.errorMessage("would_overwrite_ignored: [path] nothing was merged"))
            assertEquals("$ignored\nlocal.json, [path]",
                strings.errorMessage("would_overwrite_ignored: local.json, [path] nothing was merged"))
            assertEquals(if (strings.korean) "기준 브랜치를 먼저 체크아웃해 주세요." else "Check out the base branch first.",
                strings.errorMessage("base_branch_not_checked_out: check out [path] first"))
        }
    }

    @Test
    fun decisionSuccessUsesServerDetailsOnlyInEnglishWithoutPrivacy() {
        val actions = listOf("merge_worktree", "discard_worktree", "acknowledge", "dismiss", "snooze_4h")
        val korean = listOf("변경 사항이 기준 브랜치에 반영되었습니다. (민감 파일 제외)", "변경 사항을 폐기했습니다.", "확인 처리했습니다.", "항목을 닫았습니다.", "4시간 더 보관합니다.")
        val english = listOf("Changes are in your base branch, except sensitive files.", "Discarded.", "Acknowledged.", "Dismissed.", "Kept for 4 more hours.")
        for ((index, action) in actions.withIndex()) {
            val notice = BotNotice("Mac details", action)
            assertEquals(korean[index], BotsI18n.Korean.noticeText(notice, false))
            assertEquals(korean[index], BotsI18n.Korean.noticeText(notice, true))
            assertEquals(english[index], BotsI18n.English.noticeText(notice, true))
            assertEquals(english[index], BotsI18n.English.noticeText(notice.copy(message = " "), false))
            assertEquals("Mac details", BotsI18n.English.noticeText(notice, false))
        }
    }

    @Test
    fun expiryNamesDeletionOnlyWhenThereIsAWorktree() {
        val now = Instant.parse("2026-12-20T00:00:00Z")
        val item = RemoteNeedsYouItem("ny", "bot", provider = Provider.Codex, title = "Review",
            createdAt = now.toString(), expiresAt = "2026-12-20T14:00:00Z")
        val changes = item.copy(worktreeBranch = "nocap/review")
        assertEquals("만료 14h", formatExpiryBadge(item, now, BotsI18n.Korean))
        assertEquals("EXPIRES 14h", formatExpiryBadge(item, now, BotsI18n.English))
        assertEquals("변경 삭제까지 14h", formatExpiryBadge(changes, now, BotsI18n.Korean))
        assertEquals("CHANGES DELETED IN 14h", formatExpiryBadge(changes, now, BotsI18n.English))
        val expiry = Instant.parse(changes.expiresAt!!)
        assertEquals("CHANGES DELETED IN <1m", formatExpiryBadge(changes, expiry.minusSeconds(1), BotsI18n.English))
        assertEquals(BotsI18n.English.expiredBadge, formatExpiryBadge(changes, expiry, BotsI18n.English))
    }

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

    private open class FakeBotsTransport : BotsTransport {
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
    fun revocationAfterNetworkLossRemovesCachedBotsRunsAndDecisions() {
        val record = PairingRecord("https://example.trycloudflare.com", "fixture", "dev")
        val controller = BotsController(CoroutineScope(Dispatchers.Unconfined), FakeBotsTransport(), Dispatchers.Unconfined)
        fun change(status: String) {
            val state = MobileUiState(connection = ConnectionStatus(status))
            controller.syncEnvironment(BotPermissions(status == "connected", false, false), botsCredentials(record, state))
        }
        change("connected")
        assertTrue(controller.refresh())
        assertTrue(controller.loadBotRuns("bot-1"))
        change("reconnecting")
        assertTrue(controller.ui.value.bots.isNotEmpty())
        assertTrue(controller.ui.value.pendingNeedsYou.isNotEmpty())
        assertTrue(controller.ui.value.runsByBotId.containsKey("bot-1"))
        change("auth_revoked")
        assertEquals(BotsUiState(), controller.ui.value)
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

    @Test
    fun writeOnlyDevicesCannotRunOrToggleWorktreeWriteBotsWhileStillAllowedOnReadOnlyBots() {
        val readOnlyBot = RemoteBotSummary(
            id = "bot-ro",
            name = "Read-Only Audit",
            enabled = true,
            permissionMode = "read_only",
        )
        val worktreeBot = RemoteBotSummary(
            id = "bot-wt",
            name = "Worktree Patch Bot",
            enabled = false,
            permissionMode = "worktree_write",
        )
        assertFalse(readOnlyBot.isWorktreeWrite)
        assertTrue(worktreeBot.isWorktreeWrite)

        val viewOnly = BotPermissions(online = true, allowWrite = false, allowApprovals = false)
        assertFalse(viewOnly.canTriggerRun(readOnlyBot))
        assertFalse(viewOnly.canToggleBot(readOnlyBot))
        assertFalse(viewOnly.canTriggerRun(worktreeBot))
        assertFalse(viewOnly.canToggleBot(worktreeBot))

        val writeOnly = BotPermissions(online = true, allowWrite = true, allowApprovals = false)
        assertTrue("write-only must allow running ReadOnly bots", writeOnly.canTriggerRun(readOnlyBot))
        assertTrue("write-only must allow toggling ReadOnly bots", writeOnly.canToggleBot(readOnlyBot))
        assertFalse("write-only MUST NOT run WorktreeWrite bots", writeOnly.canTriggerRun(worktreeBot))
        assertFalse("write-only MUST NOT enable/toggle WorktreeWrite bots", writeOnly.canToggleBot(worktreeBot))

        val approvalsOnly = BotPermissions(online = true, allowWrite = false, allowApprovals = true)
        assertFalse(approvalsOnly.canTriggerRun(readOnlyBot))
        assertFalse(approvalsOnly.canToggleBot(readOnlyBot))
        assertFalse(approvalsOnly.canTriggerRun(worktreeBot))
        assertFalse(approvalsOnly.canToggleBot(worktreeBot))

        val fullAccess = BotPermissions(online = true, allowWrite = true, allowApprovals = true)
        assertTrue(fullAccess.canTriggerRun(readOnlyBot))
        assertTrue(fullAccess.canToggleBot(readOnlyBot))
        assertTrue("full-access must allow running WorktreeWrite bots", fullAccess.canTriggerRun(worktreeBot))
        assertTrue("full-access must allow toggling WorktreeWrite bots", fullAccess.canToggleBot(worktreeBot))

        val offlineFull = fullAccess.copy(online = false)
        assertFalse(offlineFull.canTriggerRun(worktreeBot))
        assertFalse(offlineFull.canToggleBot(worktreeBot))

        // Controller-level enforcement with loaded snapshot containing both ReadOnly and WorktreeWrite bots
        val mixedTransport = object : FakeBotsTransport() {
            override fun fetchBots(endpoint: String, bearer: String): String {
                fetchCount++
                return """
                    {
                      "ok": true,
                      "snapshot": {
                        "bots": [
                          {
                            "id": "bot-ro",
                            "name": "Read-Only Audit",
                            "enabled": true,
                            "status": "idle",
                            "provider": "codex",
                            "permission_mode": "read_only"
                          },
                          {
                            "id": "bot-wt",
                            "name": "Worktree Patch Bot",
                            "enabled": false,
                            "status": "paused",
                            "provider": "claude",
                            "permission_mode": "worktree_write"
                          }
                        ],
                        "needs_you": [],
                        "active_run_count": 0,
                        "pending_needs_you_count": 0
                      }
                    }
                """.trimIndent()
            }
        }
        val creds = BotsCredentials("dev-wo", "https://example.trycloudflare.com", "ncp_dev.secret")
        val scope = CoroutineScope(Dispatchers.Unconfined)
        val writeCtrl = BotsController(scope, mixedTransport, Dispatchers.Unconfined)
        writeCtrl.syncEnvironment(writeOnly, creds)
        assertTrue(writeCtrl.refresh())

        // Write-only blocked on WorktreeWrite run & toggle before transport is called
        assertFalse(writeCtrl.triggerRun("bot-wt"))
        assertEquals("approval access required", writeCtrl.ui.value.error)
        assertFalse(writeCtrl.toggleBot("bot-wt", true))
        assertEquals("approval access required", writeCtrl.ui.value.error)
        assertFalse(writeCtrl.toggleBot("bot-wt", false))
        assertEquals("approval access required", writeCtrl.ui.value.error)
        assertEquals(0, mixedTransport.triggerCount)
        assertEquals(0, mixedTransport.toggleCount)

        // Write-only still allowed on ReadOnly run & toggle
        assertTrue(writeCtrl.triggerRun("bot-ro"))
        assertTrue(writeCtrl.toggleBot("bot-ro", false))
        assertEquals(1, mixedTransport.triggerCount)
        assertEquals(1, mixedTransport.toggleCount)

        // Upgrading live permissions to FullAccess unlocks WorktreeWrite run & toggle
        writeCtrl.syncEnvironment(fullAccess, creds)
        assertTrue(writeCtrl.triggerRun("bot-wt"))
        assertTrue(writeCtrl.toggleBot("bot-wt", true))
        assertEquals(2, mixedTransport.triggerCount)
        assertEquals(2, mixedTransport.toggleCount)
    }

    @Test
    fun activeRunPollingPollsOnlyWhileTabActiveAndActiveRunsPositive() = runBlocking {
        val fetches = AtomicInteger(0)
        val remainingActivePolls = AtomicInteger(2)
        val transport = object : FakeBotsTransport() {
            override fun fetchBots(endpoint: String, bearer: String): String {
                fetches.incrementAndGet()
                val active = if (remainingActivePolls.getAndDecrement() > 0) 1 else 0
                val status = if (active > 0) "running" else "idle"
                return """
                    {
                      "ok": true,
                      "snapshot": {
                        "bots": [{
                          "id": "bot-1",
                          "name": "Runner",
                          "enabled": true,
                          "status": "$status",
                          "permission_mode": "read_only"
                        }],
                        "needs_you": [],
                        "active_run_count": $active,
                        "pending_needs_you_count": 0
                      }
                    }
                """.trimIndent()
            }
        }
        val creds = BotsCredentials("dev-poll", "https://example.trycloudflare.com", "ncp_dev.secret")
        val pollScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        try {
            val ctrl = BotsController(
                scope = pollScope,
                transport = transport,
                ioDispatcher = Dispatchers.Default,
                activePollIntervalMs = 25L,
            )
            ctrl.syncEnvironment(BotPermissions(online = true, allowWrite = false, allowApprovals = false), creds)

            // Initial refresh with tab inactive: activeRunCount == 1, but background polling stays idle.
            assertTrue(ctrl.refresh())
            delay(80L)
            assertEquals("must not poll while tab is inactive", 1, fetches.get())
            assertEquals(1, ctrl.ui.value.activeRunCount)

            // Activating tab starts lightweight polling until activeRunCount drops to 0.
            ctrl.setTabActive(true)
            val deadline = System.currentTimeMillis() + 1_500L
            while (ctrl.ui.value.activeRunCount > 0 && System.currentTimeMillis() < deadline) {
                delay(15L)
            }
            assertEquals("activeRunCount should reach 0", 0, ctrl.ui.value.activeRunCount)
            val settledCount = fetches.get()
            assertTrue("expected automatic polling ticks, got $settledCount", settledCount >= 3)

            // Once activeRunCount == 0, polling stops immediately.
            delay(90L)
            assertEquals("polling must stop immediately once activeRunCount == 0", settledCount, fetches.get())
        } finally {
            pollScope.cancel()
        }
    }

    @Test
    fun tailscaleRecoveryRestEndpointsAndKeystoreExhaustionDispositionAreHardened() {
        // Validated HTTPS, Tailscale CGNAT http://100.64.0.0/10, loopback, and emulator are allowed
        assertEquals("https://mac.trycloudflare.com", resolvePairedRestBase("https://mac.trycloudflare.com/"))
        assertEquals("https://mac.tailnet.ts.net", resolvePairedRestBase("https://mac.tailnet.ts.net"))
        assertEquals("http://100.64.12.34:4747", resolvePairedRestBase("http://100.64.12.34:4747/"))
        assertEquals("http://100.127.255.254:4747", resolvePairedRestBase("http://100.127.255.254:4747"))
        assertEquals("http://127.0.0.1:4747", resolvePairedRestBase("http://127.0.0.1:4747"))
        assertEquals("http://10.0.2.2:4747", resolvePairedRestBase("http://10.0.2.2:4747"))

        // Non-Tailscale cleartext HTTP or malformed URLs are rejected (mapping to https_required)
        assertNull(resolvePairedRestBase("http://100.128.0.1:4747"))
        assertNull(resolvePairedRestBase("http://192.168.1.50:4747"))
        assertNull(resolvePairedRestBase("http://mac.tailnet.ts.net:4747"))
        assertNull(resolvePairedRestBase("http://evil.example.com"))
        assertNull(resolvePairedRestBase(null))

        // Boot-time Keystore unavailability schedule is bounded and transitions out of indefinite connecting
        assertTrue(VAULT_DELAYED_RETRY_BACKOFF_MS.isNotEmpty())
        assertTrue(VAULT_DELAYED_RETRY_BACKOFF_MS.sum() in 10_000L..120_000L)
        assertEquals(
            VaultRestoreDisposition.StopUnavailableAfterRetries,
            resolveVaultRestoreDisposition(
                hasActiveDevice = false,
                manualDisconnect = false,
                loaded = null,
                unavailable = true,
            ),
        )
        assertEquals(
            VaultRestoreDisposition.StopNoPairing,
            resolveVaultRestoreDisposition(
                hasActiveDevice = false,
                manualDisconnect = false,
                loaded = null,
                unavailable = false,
            ),
        )
        val sampleRecord = PairingRecord(
            endpoint = "http://100.64.1.2:4747",
            bearerToken = "ncp_dev.secret",
            deviceId = "dev-ts",
            allowWrite = true,
            allowApprovals = false,
        )
        assertEquals(
            VaultRestoreDisposition.Connect,
            resolveVaultRestoreDisposition(
                hasActiveDevice = false,
                manualDisconnect = false,
                loaded = sampleRecord,
                unavailable = false,
            ),
        )
        assertEquals(
            VaultRestoreDisposition.Ignored,
            resolveVaultRestoreDisposition(
                hasActiveDevice = true,
                manualDisconnect = false,
                loaded = null,
                unavailable = true,
            ),
        )
    }
}
