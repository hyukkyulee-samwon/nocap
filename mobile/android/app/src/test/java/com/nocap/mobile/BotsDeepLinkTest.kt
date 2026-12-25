package com.nocap.mobile

import com.nocap.mobile.core.BotPermissions
import com.nocap.mobile.ui.bots.BotSheetTab
import com.nocap.mobile.ui.bots.BotsController
import com.nocap.mobile.ui.bots.BotsCredentials
import com.nocap.mobile.ui.bots.BotsSubTab
import com.nocap.mobile.ui.bots.BotsTransport
import com.nocap.mobile.ui.bots.botsFocusIndex
import com.nocap.mobile.ui.bots.respondFailureNeedsRefresh
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BotsDeepLinkTest {
    private class FakeTransport : BotsTransport {
        var pending = listOf("ny-1", "ny-2")
        var resolved = emptyList<String>()
        var countedPending: Int? = null
        var respondReply = """{"ok":true}"""
        var fetches = 0
        val runsRequested = mutableListOf<String>()

        private fun item(id: String, status: String) = """{"id":"$id","bot_id":"bot-1","provider":"codex",
            "status":"$status","title":"$id","created_at":"2026-12-25T00:00:00Z"}"""

        override fun fetchBots(endpoint: String, bearer: String): String {
            fetches++
            val items = pending.map { item(it, "pending") } + resolved.map { item(it, "resolved") }
            return """{"ok":true,"snapshot":{"bots":[{"id":"bot-0","name":"A"},{"id":"bot-1","name":"B"}],
                "needs_you":[${items.joinToString(",")}],"pending_needs_you_count":${countedPending ?: pending.size}}}"""
        }

        override fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String {
            runsRequested += botId
            return """{"ok":true,"bot_id":"$botId","runs":[]}"""
        }

        override fun dryRunBot(endpoint: String, bearer: String, botId: String) = """{"ok":false}"""
        override fun triggerBotRun(endpoint: String, bearer: String, botId: String) = """{"ok":false}"""
        override fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean) = """{"ok":false}"""
        override fun respondNeedsYou(endpoint: String, bearer: String, itemId: String, actionId: String, note: String) =
            respondReply
    }

    private val transport = FakeTransport()
    private val pendingReports = mutableListOf<Set<String>>()
    private val controller = BotsController(
        CoroutineScope(Dispatchers.Unconfined), transport, Dispatchers.Unconfined,
        onPendingNeedsYou = { ids, _ -> pendingReports += ids },
    )
    private val ui get() = controller.ui.value
    private val full = BotPermissions(online = true, allowWrite = true, allowApprovals = true)
    private fun creds(device: String = "dev") = BotsCredentials(device, "https://mac.example.com", "token-$device")

    @Test fun decisionTappedBeforeThePairingIsReadyIsFocusedOnceTheListArrives() {
        controller.focusDeepLink(botId = "bot-1", needsYouId = "ny-2")
        assertEquals(BotsSubTab.NeedsYou, ui.subTab)
        assertNull("nothing to scroll to yet", botsFocusIndex(ui, 1))
        assertEquals(0, transport.fetches)

        controller.syncEnvironment(full, creds())
        assertTrue(controller.refresh())
        assertEquals("ny-2", ui.focusedNeedsYouId)
        assertEquals(2, botsFocusIndex(ui, leadingItems = 1))
        assertEquals(4, botsFocusIndex(ui, leadingItems = 3))
        assertNull("the card opens, not the bot's sheet", ui.selectedSheetBotId)

        val token = ui.focusToken
        controller.focusDeepLink(needsYouId = "ny-1")
        controller.clearFocus(token)
        assertEquals("an older highlight ending leaves the newer one", "ny-1", ui.focusedNeedsYouId)
        controller.clearFocus(ui.focusToken)
        assertNull(ui.focusedNeedsYouId)
    }

    @Test fun resolvedDecisionIsFocusedBelowThePendingOnesAndAMissingOneIsDropped() {
        transport.resolved = listOf("ny-9")
        controller.syncEnvironment(full, creds())
        controller.focusDeepLink(needsYouId = "ny-9")
        assertEquals(3, botsFocusIndex(ui, leadingItems = 1))
        controller.focusDeepLink(needsYouId = "gone")
        assertNull(ui.focusedNeedsYouId)
    }

    @Test fun botWithoutADecisionOpensItsRunsOnceTheMacIsReachable() {
        controller.focusDeepLink(botId = "bot-1")
        assertEquals(BotsSubTab.Bots, ui.subTab)
        assertEquals("bot-1", ui.selectedSheetBotId)
        assertEquals(BotSheetTab.Runs, ui.selectedSheetTab)
        assertTrue(transport.runsRequested.isEmpty())
        controller.syncEnvironment(full, creds())
        controller.refresh()
        controller.refresh()
        assertEquals("loaded once", listOf("bot-1"), transport.runsRequested)
        assertEquals(2, botsFocusIndex(ui, leadingItems = 1))

        controller.focusDeepLink(botId = "bot-0")
        assertEquals(listOf("bot-1", "bot-0"), transport.runsRequested)
        controller.focusDeepLink()
        assertEquals("a link without ids changes nothing", "bot-0", ui.focusedBotId)
    }

    @Test fun anotherPairingClearsTheFocus() {
        controller.syncEnvironment(full, creds())
        controller.focusDeepLink(needsYouId = "ny-1")
        controller.syncEnvironment(full, creds("other"))
        assertNull(ui.focusedNeedsYouId)
        assertNull(ui.snapshot)
    }

    @Test fun conflictRefreshesTheListAndKeepsTheReasonVisible() {
        controller.syncEnvironment(full, creds())
        controller.refresh()
        transport.respondReply = """{"ok":false,"error":"needs_you item is no longer pending"}"""
        transport.pending = listOf("ny-2")
        assertTrue(controller.respondNeedsYou("ny-1", "approve"))
        assertEquals(2, transport.fetches)
        assertEquals(listOf("ny-2"), ui.pendingNeedsYou.map { it.id })
        assertEquals("needs_you item is no longer pending", ui.error)
        assertTrue(ui.respondingItemIds.isEmpty())

        transport.respondReply = """{"ok":false,"error":"mac_unreachable"}"""
        controller.respondNeedsYou("ny-2", "approve")
        assertEquals("a connection failure says nothing about the list", 2, transport.fetches)
        assertEquals("mac_unreachable", ui.error)
        assertTrue(respondFailureNeedsRefresh("already_running"))
        assertFalse(respondFailureNeedsRefresh("approval access required"))
    }

    @Test fun openingTheTabAlwaysAsksAgain() {
        controller.syncEnvironment(full, creds())
        controller.onTabVisible()
        controller.onTabVisible()
        assertEquals(2, transport.fetches)
    }

    @Test fun pendingDecisionsAreReportedOnlyFromACompleteList() {
        controller.syncEnvironment(full, creds())
        controller.refresh()
        assertEquals(listOf(setOf("ny-1", "ny-2")), pendingReports)
        transport.countedPending = 5
        controller.refresh()
        assertEquals("a shortened list retracts nothing", 1, pendingReports.size)
        transport.pending = emptyList()
        transport.countedPending = 0
        controller.refresh()
        assertEquals(emptySet<String>(), pendingReports.last())
    }
}
