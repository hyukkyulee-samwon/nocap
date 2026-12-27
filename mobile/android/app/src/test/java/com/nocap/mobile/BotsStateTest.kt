package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.bots.*
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Test

class BotsStateTest {
    private class FakeTransport : BotsTransport {
        var bot = """{"id":"a","name":"Audit","enabled":true,"status":"idle","last_outcome":"success"}"""
        var runs = """{"ok":true,"runs":[]}"""
        var trigger = """{"ok":true,"started":true,"run_id":"new"}"""
        var decisionReply: String? = null
        var simulation = """{"admitted":true}"""
        var historyRequests = 0
        var simulations = 0
        var listRequests = 0
        var triggers = 0
        val listReplies = ArrayDeque<String>()

        override fun fetchBots(endpoint: String, bearer: String): String {
            listRequests++
            return listReplies.removeFirstOrNull() ?: """{"ok":true,"snapshot":{"bots":[$bot,{"id":"b","name":"Audit"}]}}"""
        }

        override fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String {
            historyRequests++
            return runs
        }

        override fun dryRunBot(endpoint: String, bearer: String, botId: String): String {
            simulations++
            return """{"ok":true,"dry_run":$simulation}"""
        }

        override fun triggerBotRun(endpoint: String, bearer: String, botId: String): String {
            triggers++
            return trigger
        }

        override fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String {
            val status = if (enabled) "idle" else "paused"
            bot = """{"id":"$botId","name":"Audit","enabled":$enabled,"status":"$status"}"""
            return """{"ok":true,"enabled":$enabled,"bot":$bot}"""
        }

        override fun respondNeedsYou(endpoint: String, bearer: String, itemId: String, actionId: String, note: String): String =
            decisionReply ?: error("Unexpected decision")
    }

    private val mac = FakeTransport()
    private val controller = BotsController(CoroutineScope(Dispatchers.Unconfined), mac, Dispatchers.Unconfined).apply {
        syncEnvironment(BotPermissions(true, true, true), BotsCredentials("dev", "fixture", "fixture"))
        refresh()
    }
    private val ui get() = controller.ui.value
    private val completed = """{"ok":true,"runs":[{"id":"new","bot_id":"a","started_at":"2026-12-25T00:00:00Z"}]}"""
    private val blocked = """{"id":"a","name":"Audit","status":"blocked_by_gate","last_outcome":"skipped_by_gate"}"""
    private val running = """{"id":"a","name":"Audit","permission_mode":"worktree_write","status":"running"}"""
    private fun denial(bot: String? = null): String {
        val summary = bot?.let { ""","bot":$it""" }.orEmpty()
        return """{"ok":false,"started":false,"deny_reason":"below_protected_capacity",
            "dry_run":{"admitted":false,"deny_reason":"below_protected_capacity"}$summary}"""
    }
    private val unreachable = """{"ok":false,"error":"mac_unreachable"}"""
    private val full = BotPermissions(true, true, true)
    private val creds = BotsCredentials("dev", "fixture", "fixture")

    private class QueueDispatcher : CoroutineDispatcher() {
        val tasks = ArrayDeque<Runnable>()
        override fun dispatch(context: CoroutineContext, block: Runnable) {
            tasks.addLast(block)
        }
    }

    private inner class DelayedCalls {
        private val main = QueueDispatcher()
        private val io = QueueDispatcher()
        val bots = BotsController(CoroutineScope(main), mac, io)
        val state get() = bots.ui.value

        init {
            bots.syncEnvironment(full, creds)
            bots.refresh()
            drain()
        }

        // Let the transport capture its response, then hold delivery to the controller.
        fun holdReply(): Runnable {
            main.tasks.removeFirst().run()
            io.tasks.removeFirst().run()
            return main.tasks.removeFirst()
        }

        fun drain() {
            while (main.tasks.isNotEmpty() || io.tasks.isNotEmpty()) {
                (main.tasks.removeFirstOrNull() ?: io.tasks.removeFirst()).run()
            }
        }
    }

    @Test fun lateDenialCannotRemoveNewPauseWarnings() {
        val calls = DelayedCalls()
        mac.trigger = denial(blocked)
        calls.bots.triggerRun("a")
        val late = calls.holdReply()
        mac.bot = running.dropLast(1) + ""","pending_needs_you_count":1}"""
        calls.bots.refresh()
        calls.drain()
        late.run()
        val bot = calls.state.bots.first()
        assertEquals(BotStatusKind.Running, bot.statusKind)
        assertEquals(1, bot.pendingNeedsYouCount)
        assertEquals(2, BotsI18n.English.botPauseWarnings(bot).size)
        assertFalse("a" in calls.state.dryRunsByBotId)
        assertTrue(calls.state.refreshing)
        calls.drain()
        assertEquals("below_protected_capacity", calls.state.error)
        assertEquals(1, mac.triggers)
    }

    @Test fun olderListCannotUndoDeniedRun() {
        val idle = mac.bot
        for (online in listOf(true, false)) {
            mac.bot = idle
            val calls = DelayedCalls()
            calls.bots.refresh()
            val oldList = calls.holdReply()
            mac.bot = blocked
            mac.trigger = denial(blocked)
            calls.bots.triggerRun("a")
            val refusal = calls.holdReply()
            calls.bots.syncEnvironment(full.copy(online = online), creds)
            refusal.run()
            calls.drain()
            oldList.run()
            calls.drain()
            assertEquals(1, calls.state.gatedBotCount)
            assertEquals(BotRunOutcomeKind.SkippedByGate, calls.state.bots.first().lastOutcomeKind)
            assertEquals("below_protected_capacity", calls.state.error)
            assertFalse(calls.state.refreshing)
        }
        assertEquals(2, mac.triggers)
    }

    @Test fun gateDenialWithoutMatchingBotReadsOnceButAccessAndTransportErrorsDoNot() {
        for (summary in listOf(null, """{"id":"b","name":"Audit"}""")) {
            mac.bot = blocked
            mac.trigger = denial(summary)
            val before = mac.listRequests
            controller.triggerRun("a")
            assertEquals(before + 1, mac.listRequests)
            assertEquals(1, ui.gatedBotCount)
            assertEquals(BotRunOutcomeKind.SkippedByGate, ui.bots.first().lastOutcomeKind)
            assertEquals("below_protected_capacity", ui.error)
        }
        val before = mac.listRequests
        for (error in listOf("write access required", "approval access required", "mac_unreachable")) {
            mac.trigger = """{"ok":false,"error":"$error"}"""
            controller.triggerRun("a")
            assertEquals(error, ui.error)
            assertEquals(before, mac.listRequests)
        }
        assertEquals(5, mac.triggers)
    }

    @Test fun concurrencyLimitKeepsItsOwnLocalizedRefusal() {
        mac.trigger = """{"ok":false,"error":"concurrency_limited","bot":${mac.bot}}"""
        val before = mac.listRequests
        controller.triggerRun("a")
        assertEquals(before + 1, mac.listRequests)
        assertEquals("The maximum number of bots is already running.", BotsI18n.English.errorMessage(ui.error))
        assertEquals("봇 동시 실행 한도에 도달했습니다.", BotsI18n.Korean.errorMessage(ui.error))
    }

    @Test fun conflictRestoresPauseWarningAndPollsEvenWhenReconciliationFails() = runBlocking {
        withTimeout(2_000L) {
            val bots = BotsController(this, mac, Dispatchers.Unconfined, activePollIntervalMs = 25L)
            bots.syncEnvironment(full, creds)
            bots.setTabActive(true)
            bots.refresh()
            bots.ui.first { it.snapshot != null }
            val before = mac.listRequests
            mac.listReplies.addLast(unreachable)
            mac.trigger = """{"ok":false,"started":false,"error":"already_running","bot":$running}"""
            bots.triggerRun("a")
            val refused = bots.ui.first { it.error == "already_running" && !it.refreshing }
            assertEquals(before + 1, mac.listRequests)
            assertEquals(1, refused.activeRunCount)
            assertEquals(1, BotsI18n.English.botPauseWarnings(refused.bots.first()).size)
            bots.ui.first { it.activeRunCount == 0 }
            assertEquals(before + 2, mac.listRequests)
            assertEquals(1, mac.triggers)
        }
    }

    @Test fun failedDecisionRefreshRetriesUntilCompleteAndStopsOnPairingChange() = runBlocking {
        withTimeout(2_000L) {
            val cancelled = mutableListOf<String>()
            val bots = BotsController(this, mac, Dispatchers.Unconfined, onPendingNeedsYou = { ids, asOf ->
                val posted = listOf("needs_you/ny" to 1L, "needs_you/new" to asOf)
                cancelled += MobileAlertRules.resolvedNeedsYouTags(posted, ids, asOf)
            })
            bots.syncEnvironment(full, creds)
            mac.listReplies.addLast("""{"ok":true,"snapshot":{"needs_you":[
                {"id":"ny","bot_id":"a","provider":"codex","title":"Review","created_at":"now"}]}}""")
            bots.refresh()
            bots.ui.first { it.pendingNeedsYouCount == 1 }
            val before = mac.listRequests
            mac.listReplies.addLast(unreachable)
            mac.listReplies.addLast("""{"ok":true,"snapshot":{"pending_needs_you_count":1}}""")
            bots.refreshForDecisionRevision(1uL, initialDelayMs = 1L)
            assertEquals(before + 3, mac.listRequests)
            assertEquals(0, bots.ui.value.pendingNeedsYouCount)
            assertNull(bots.ui.value.error)
            assertEquals(listOf("needs_you/ny"), cancelled)

            mac.listReplies.addLast(unreachable)
            val retry = launch { bots.refreshForDecisionRevision(2uL, initialDelayMs = 10L) }
            bots.ui.first { it.error == "mac_unreachable" }
            bots.syncEnvironment(full, creds.copy(deviceId = "other"))
            retry.join()
            assertEquals(before + 4, mac.listRequests)
            assertNull(bots.ui.value.snapshot)
        }
    }

    @Test fun decisionRetriesAreBoundedAcrossAlertsAndRestartOnRevisionNetworkOrTabChange() = runBlocking {
        withTimeout(2_000L) {
            val before = mac.listRequests
            val partial = """{"ok":true,"snapshot":{"pending_needs_you_count":1}}"""
            repeat(13) { mac.listReplies.addLast(if (it % 2 == 0) unreachable else partial) }
            controller.refreshForDecisionRevision(1uL, 1L)
            assertEquals(before + 3, mac.listRequests)
            controller.refreshForDecisionRevision(1uL, 1L)
            assertEquals(before + 4, mac.listRequests)
            controller.refreshForDecisionRevision(2uL, 1L)
            assertEquals(before + 7, mac.listRequests)
            controller.syncEnvironment(full.copy(online = false), creds)
            controller.syncEnvironment(full, creds)
            controller.refreshForDecisionRevision(2uL, 1L)
            assertEquals(before + 10, mac.listRequests)
            controller.setTabActive(true)
            controller.refreshForDecisionRevision(2uL, 1L, openingTab = true)
            assertEquals(before + 13, mac.listRequests)
        }
    }

    @Test fun withdrawnDecisionKeepsOnlyUnconfirmedNotesUntilDiscardOrPairingChange() = runBlocking {
        val pending = """{"ok":true,"snapshot":{"needs_you":[
            {"id":"ny","bot_id":"a","provider":"codex","title":"Review","created_at":"now"}]}}"""
        mac.listReplies.addLast(pending)
        controller.refresh()
        val notes = controller.decisionNotes
        notes["ny"] = "  My note  "
        assertTrue(ui.detachedNoteIds(notes.keys).isEmpty())
        controller.refreshForDecisionRevision(1uL)
        assertTrue(ui.pendingNeedsYou.isEmpty())
        assertEquals(listOf("ny"), ui.detachedNoteIds(notes.keys))
        assertEquals("  My note  ", notes.remove("ny"))
        assertTrue(ui.detachedNoteIds(notes.keys).isEmpty())

        mac.listReplies.addLast(pending)
        controller.refresh()
        notes["ny"] = "Keep"
        mac.decisionReply = unreachable
        assertTrue(controller.respondNeedsYou("ny", "dismiss", "Keep"))
        assertEquals("Keep", notes["ny"])
        mac.decisionReply = """{"ok":true}"""
        assertTrue(controller.respondNeedsYou("ny", "dismiss", "Keep"))
        assertTrue(notes.isEmpty())
        notes["other"] = "Private"
        controller.syncEnvironment(full, creds.copy(bearerToken = "replacement"))
        assertTrue(notes.isEmpty())
    }

    @Test fun simulationHeldAcrossPauseAndEnableStaysInvalid() {
        val calls = DelayedCalls()
        calls.bots.dryRunBot("b", openSheet = false)
        calls.drain()
        mac.simulation = """{"admitted":false,"deny_reason":"bot_disabled"}"""
        calls.bots.openBotSheet("a")
        val oldReport = calls.holdReply()
        calls.bots.closeBotSheet()
        mac.bot = """{"id":"a","name":"Audit","enabled":false,"status":"paused"}"""
        calls.bots.refresh()
        calls.drain()
        calls.bots.toggleBot("a", true)
        calls.drain()
        oldReport.run()
        assertTrue(calls.state.bots.first().enabled)
        assertTrue(calls.state.dryRunningBotIds.isEmpty())
        assertEquals(setOf("b"), calls.state.dryRunsByBotId.keys)
    }

    @Test fun decisionRefreshFinishingTheOpenBotReadsHistoryExactlyOnce() = runBlocking {
        val idle = mac.bot
        mac.bot = running
        controller.refresh()
        controller.openBotSheet("a", BotSheetTab.Runs)
        assertEquals(1, mac.historyRequests)
        mac.bot = idle
        mac.runs = completed
        controller.refreshForDecisionRevision(1uL)
        assertEquals(0, ui.activeRunCount)
        assertEquals("new", ui.runsByBotId.getValue("a").single().id)
        controller.refreshForDecisionRevision(2uL)
        assertEquals(2, mac.historyRequests)
    }

    @Test fun finishedRunWaitsForAnOlderHistoryRequestBeforeReadingAgain() {
        val idle = mac.bot
        mac.bot = running
        val calls = DelayedCalls()
        calls.bots.openBotSheet("a", BotSheetTab.Runs)
        val late = calls.holdReply()
        mac.bot = idle
        mac.runs = completed
        repeat(2) {
            calls.bots.refresh()
            calls.drain()
        }
        assertEquals(1, mac.historyRequests)
        late.run()
        calls.drain()
        assertEquals(2, mac.historyRequests)
        assertEquals("new", calls.state.runsByBotId.getValue("a").single().id)
    }

    @Test fun returningToRunsCoalescesBehindTheOutstandingHistory() {
        for (initial in listOf(mac.runs, completed.replace("new", "old"))) {
            val calls = DelayedCalls()
            val before = mac.historyRequests
            mac.runs = initial
            calls.bots.openBotSheet("a", BotSheetTab.Runs)
            val late = calls.holdReply()
            calls.bots.switchSheetTab(BotSheetTab.Gate)
            val idle = mac.bot
            mac.bot = running
            calls.bots.triggerRun("a")
            calls.drain()
            mac.bot = idle
            mac.runs = completed
            calls.bots.refresh()
            calls.drain()
            assertEquals(0, calls.state.activeRunCount)
            repeat(2) { calls.bots.switchSheetTab(BotSheetTab.Runs) }
            calls.drain()
            assertEquals(before + 1, mac.historyRequests)
            late.run()
            calls.drain()
            assertEquals(before + 2, mac.historyRequests)
            assertEquals("new", calls.state.runsByBotId.getValue("a").single().id)
            assertTrue(calls.state.loadingRunsBotIds.isEmpty())
        }
    }

    @Test fun returningFromGateRefreshesEvenAnEmptyHistoryOnceIdle() {
        controller.openBotSheet("a", BotSheetTab.Runs)
        assertTrue(ui.runsByBotId.getValue("a").isEmpty())
        controller.switchSheetTab(BotSheetTab.Gate)
        val idle = mac.bot
        mac.bot = """{"id":"a","name":"Audit","status":"running"}"""
        assertTrue(controller.triggerRun("a"))
        assertEquals(1, ui.activeRunCount)
        mac.bot = idle
        mac.runs = completed
        controller.refresh()
        assertEquals(0, ui.activeRunCount)
        controller.switchSheetTab(BotSheetTab.Runs)
        assertEquals(2, mac.historyRequests)
        assertEquals("new", ui.runsByBotId.getValue("a").single().id)
    }

    @Test fun denialUpdatesTheCardAndKeepsTheRefusal() {
        assertEquals(BotRunOutcomeKind.Success, ui.bots.first().lastOutcomeKind)
        mac.trigger = """{"ok":false,"started":false,"deny_reason":"below_protected_capacity",
            "dry_run":{"admitted":false,"deny_reason":"below_protected_capacity"},
            "bot":{"id":"a","name":"Audit","enabled":true,"status":"blocked_by_gate",
                   "last_outcome":"skipped_by_gate","last_gate_denial":"below_protected_capacity"}}"""
        assertTrue(controller.triggerRun("a"))
        assertEquals(BotStatusKind.BlockedByGate, ui.bots.first().statusKind)
        assertEquals(BotRunOutcomeKind.SkippedByGate, ui.bots.first().lastOutcomeKind)
        assertEquals(1, ui.gatedBotCount)
        assertEquals("below_protected_capacity", ui.error)
        assertEquals(ui.error, ui.dryRunsByBotId.getValue("a").denyReason)
    }

    @Test fun enablingLocallyOrOnTheMacClearsOnlyTheChangedBotsSimulation() {
        controller.dryRunBot("b", openSheet = false)
        for (local in listOf(true, false)) {
            controller.toggleBot("a", false)
            mac.simulation = """{"admitted":false,"deny_reason":"bot_disabled"}"""
            controller.openBotSheet("a")
            assertEquals("bot_disabled", ui.dryRunsByBotId.getValue("a").denyReason)
            controller.closeBotSheet()
            if (local) {
                controller.toggleBot("a", true)
            } else {
                mac.bot = """{"id":"a","name":"Audit","enabled":true,"status":"idle"}"""
                controller.refresh()
            }
            assertEquals(setOf("b"), ui.dryRunsByBotId.keys)
            val before = mac.simulations
            mac.simulation = """{"admitted":true}"""
            controller.openBotSheet("a", BotSheetTab.Runs)
            controller.switchSheetTab(BotSheetTab.Gate)
            assertEquals(before + 1, mac.simulations)
            assertTrue(ui.dryRunsByBotId.getValue("a").admitted)
            controller.closeBotSheet()
        }
    }

    @Test fun historyFailureIsSeparateFromEmptyAndRetryKeepsCachedRuns() {
        fun message(id: String, strings: BotsStrings) = strings.runHistoryMessage(
            ui.runsByBotId[id], id in ui.loadingRunsBotIds, id in ui.failedRunsBotIds,
        )
        val failure = """{"ok":false,"error":"mac_unreachable"}"""
        mac.runs = failure
        controller.openBotSheet("a", BotSheetTab.Runs)
        controller.refresh()
        assertEquals("Could not load run history.", message("a", BotsI18n.English))
        assertEquals("실행 기록을 불러오지 못했습니다.", message("a", BotsI18n.Korean))
        assertNull(message("b", BotsI18n.English))
        mac.runs = completed
        assertTrue(controller.loadBotRuns("a"))
        assertNull(message("a", BotsI18n.English))
        assertEquals("new", ui.runsByBotId.getValue("a").single().id)
        mac.runs = failure
        controller.loadBotRuns("a")
        assertEquals("new", ui.runsByBotId.getValue("a").single().id)
        mac.runs = """{"ok":true,"runs":[]}"""
        controller.loadBotRuns("b")
        assertEquals(BotsI18n.English.emptyRunsBody, message("b", BotsI18n.English))
        assertEquals(setOf("a"), ui.failedRunsBotIds)
    }

    @Test fun depletedFiveHourWindowDoesNotLabelThePoolMinimumAsWeekly() {
        // With 85% weekly and 0% five-hour, the Mac sends the binding minimum in remaining_pct.
        mac.simulation = """{"admitted":false,"deny_reason":"quota_depleted_or_banked_trap",
            "candidates":[{"account_id":"c","label":"Max","provider":"claude","admitted":false,
                           "remaining_pct":0.0,"session_5h_remaining_pct":0.0}]}"""
        controller.dryRunBot("a")
        val report = ui.dryRunsByBotId.getValue("a")
        assertFalse(report.admitted)
        val candidate = report.candidates.single()
        assertEquals(0.0, requireNotNull(candidate.remainingPct), 0.0)
        assertEquals(0.0, requireNotNull(candidate.session5hRemainingPct), 0.0)
        assertEquals("QUOTA", BotsI18n.English.remainingQuotaLabel)
        assertEquals("남은 한도", BotsI18n.Korean.remainingQuotaLabel)
    }

    @Test fun positiveSurplusCanStillFallShortOfTheRequiredMinimum() {
        mac.simulation = """{"admitted":false,"deny_reason":"below_protected_capacity",
            "candidates":[{"account_id":"c","label":"Ultra","provider":"claude","admitted":false,
                           "remaining_pct":54.0,"protected_pct":30.0,"safety_margin_pct":10.0,
                           "surplus_pct":14.0,"deny_reason":"below_protected_capacity"}]}"""
        controller.dryRunBot("a")
        val candidate = ui.dryRunsByBotId.getValue("a").candidates.single()
        assertEquals(40.0, candidate.effectiveFloorPct, 0.0)
        assertEquals(14.0, requireNotNull(candidate.surplusPct), 0.0)
        assertEquals(15.0, ui.bots.first().minSurplusPct, 0.0)
        assertTrue("required surplus" in BotsI18n.English.gateDenyExplanation(candidate.denyReason))
        assertTrue("최소 잉여분" in BotsI18n.Korean.gateDenyExplanation(candidate.denyReason))
    }
}
