package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.AlertPrefsState
import com.nocap.mobile.ui.ApprovalChoices
import com.nocap.mobile.ui.ApprovalNavigation
import com.nocap.mobile.ui.MobileAlertNotifier
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.ThreadLink
import com.nocap.mobile.ui.UnreadRules
import com.nocap.mobile.ui.approvalTitle
import com.nocap.mobile.ui.bots.BotsController
import com.nocap.mobile.ui.bots.BotsCredentials
import com.nocap.mobile.ui.bots.BotsTransport
import com.nocap.mobile.ui.bots.botRefreshKey
import com.nocap.mobile.ui.hasCurrentApproval
import com.nocap.mobile.ui.withApprovalHead
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AlertsAndApprovalsTest {
    private fun request(id: String) = ApprovalRequest(
        approvalId = id, threadId = "chat", provider = Provider.Codex, kind = "tool_use",
        title = id, revision = 1uL, createdAt = "now",
    )

    private fun chat(seq: Int, vararg requests: ApprovalRequest): MobileUiState {
        val head = HarnessThreadSummary(
            threadId = "chat", provider = Provider.Codex, title = "", settings = Provider.Codex.defaultSettings(),
            status = if (requests.isEmpty()) "idle" else "needs_approval", pendingApprovalCount = requests.size.toULong(),
            epoch = "epoch", lastSeq = seq.toULong(), updatedAt = "now",
        )
        return MobileUiState(
            connection = ConnectionStatus("connected"), threads = listOf(head), selectedThreadId = head.threadId,
            activeSnapshot = ThreadSnapshot(head, pendingApprovals = requests.toList(), epoch = head.epoch, seq = head.lastSeq),
        )
    }

    private fun alert(id: String, opened: Int) = MobileAlert(
        streamId = "mac", seq = (opened + 50).toULong(), id = id, createdAtMs = 1000L,
        category = MobileAlertCategory.ApprovalNeeded, title = "Account-Orchid", body = "Run-Secret",
        target = MobileAlertTarget("thread", "chat", "epoch", id), approvalOpenedSeq = opened.toULong(),
    )

    @Test fun `an approval of Codex is named after what it asks for`() {
        val asked = request("a").copy(kind = "command_execution", title = "item/commandExecution/requestApproval")
        assertEquals(R.string.approval_run_command, approvalTitle(asked))
        assertNull(approvalTitle(asked.copy(provider = Provider.Claude, kind = "tool_use", title = "Bash")))
    }

    @Test fun tappingBWaitsThroughTheCachedZeroAndTheReplayOfA() {
        val b = alert("B", 12)
        val link = requireNotNull(MobileAlertRules.approvalLink(b))
        assertEquals(link, ThreadLink.parse("chat", "B", null, "epoch", 12uL))
        for (state in listOf(chat(10), chat(11, request("A")))) {
            val cached = state.copy(recentAlerts = listOf(b))
            assertFalse(link.resolvedBy(cached))
            assertNull(link.readySnapshot(cached))
        }
        val fresh = requireNotNull(link.readySnapshot(chat(12, request("A"), request("B"))))
        assertEquals("B", ApprovalChoices(fresh.pendingApprovals, link.approvalId, null, null).request?.approvalId)
        val resolved = requireNotNull(link.readySnapshot(chat(13, request("A"))))
        assertNull(ApprovalChoices(resolved.pendingApprovals, link.approvalId, null, null).request)
    }

    private class Screen {
        var ticket = 0L
        val navigation = ApprovalNavigation { ++ticket }
        var review: ThreadLink? = null
        var displayed: String? = null

        fun receive(state: MobileUiState) {
            navigation.follow(state, { displayed = it }) {
                review = it
                navigation.open(null)
            }
        }
    }

    @Test fun retainedConnectionCannotUnlockBWhileForegroundSyncIsPending() {
        val screen = Screen()
        val nav = screen.navigation
        nav.setForeground(true)
        val a = request("A")
        val b = request("B")
        val cached = chat(12, a, b).copy(approvalSync = screen.ticket)
        assertTrue(nav.canResolve(cached, b))
        nav.setForeground(false)
        nav.open(MobileAlertRules.approvalLink(alert("B", 12)))
        screen.receive(cached)
        nav.setForeground(true)
        screen.receive(cached.copy(version = 99uL))
        assertEquals("B", nav.pending?.approvalId)
        assertFalse(nav.upToDate(cached, "chat"))
        assertFalse(nav.canResolve(cached, b))
        val fresh = chat(13, a).copy(approvalSync = screen.ticket)
        val behind = fresh.copy(activeSnapshot = cached.activeSnapshot)
        screen.receive(behind)
        assertTrue(nav.waiting)
        assertFalse(nav.canResolve(behind, b))
        screen.receive(fresh)
        assertFalse(nav.waiting)
        assertFalse(nav.canResolve(fresh, b))
        assertNull(ApprovalChoices(listOf(a), screen.review?.approvalId, null, null).request)
        nav.refresh()
        assertFalse(nav.canResolve(fresh, a))
        assertTrue(nav.canResolve(fresh.copy(approvalSync = screen.ticket), a))
    }

    @Test fun obsoleteLegacyTapReleasesLaterSheetsOnlyAfterPostTapSync() {
        for (epoch in listOf(null, "epoch")) {
            val screen = Screen()
            val nav = screen.navigation
            nav.setForeground(true)
            val cached = chat(10).copy(approvalSync = screen.ticket)
            nav.open(ThreadLink("chat", "B", epoch))
            screen.receive(cached)
            assertTrue(nav.waiting)
            screen.receive(cached.copy(approvalSync = screen.ticket))
            assertFalse(nav.waiting)
            assertNull(screen.review)
            val later = chat(14, request("C")).copy(approvalSync = screen.ticket)
            screen.receive(later)
            assertTrue(nav.upToDate(later, "chat"))
            assertEquals("C", ApprovalChoices(listOf(request("C")), screen.review?.approvalId, null, null).request?.approvalId)

            nav.open(ThreadLink("chat", "B", epoch))
            screen.receive(chat(15, request("A")).copy(approvalSync = screen.ticket))
            assertFalse(nav.waiting)
            assertNull(ApprovalChoices(listOf(request("A")), screen.review?.approvalId, null, null).request)
            screen.review = null
            nav.open(ThreadLink("chat", "C", epoch))
            nav.open(null)
            screen.receive(later.copy(approvalSync = screen.ticket))
            assertFalse(nav.waiting)
            assertNull(screen.review)
        }
    }

    @Test fun staleOfflineTapDoesNotReopenADismissedApprovalInAnotherChat() {
        val screen = Screen()
        val nav = screen.navigation
        nav.setForeground(true)
        val current = chat(11, request("A"))
        nav.open(ThreadLink("other", "B", "epoch", 12uL))
        screen.receive(current.copy(connection = ConnectionStatus("disconnected")))
        assertTrue(nav.waiting)
        screen.receive(current.copy(approvalSync = screen.ticket))
        assertFalse(nav.waiting)
        assertNull(screen.displayed)
        assertNull(screen.review)

        // The JVM test has no Android UI. Check the Compose inputs that retain A across the tap.
        val source = listOf(".", "app", "mobile/android/app")
            .map { java.io.File(it, "src/main/java/com/nocap/mobile/ui/MainStudioScreen.kt") }.first { it.isFile }
        val remembered = source.readLines().single { "var lastAutoShownApprovalId by" in it }
        assertEquals("thread?.threadId", remembered.substringAfter("rememberSaveable(").substringBefore(")"))

        nav.open(ThreadLink("chat", "A", "epoch", 11uL))
        screen.receive(current.copy(approvalSync = screen.ticket))
        assertEquals("A", screen.review?.approvalId)
    }

    @Test fun offlineTapSuppressesTheOutgoingChatAndWaitsThroughTheTargetReplay() {
        val screen = Screen()
        val nav = screen.navigation
        nav.setForeground(true)
        val outgoing = chat(8, request("A"))
        nav.open(ThreadLink("other", "B", "epoch", 12uL))
        screen.receive(outgoing.copy(connection = ConnectionStatus("disconnected")))
        assertTrue(nav.waiting)
        assertNull(screen.displayed)
        val other = chat(12).threads.single().copy(threadId = "other", pendingApprovalCount = 2uL)
        val index = outgoing.copy(threads = outgoing.threads + other, approvalSync = screen.ticket)
        screen.receive(index)
        assertEquals("other", screen.displayed)
        assertFalse(nav.upToDate(index, "chat"))
        val a = request("A2").copy(threadId = "other")
        val b = request("B").copy(threadId = "other")
        val selected = index.copy(selectedThreadId = "other")
        screen.receive(selected.copy(activeSnapshot = ThreadSnapshot(other, pendingApprovals = listOf(a), epoch = "epoch", seq = 11uL)))
        assertTrue(nav.waiting)
        assertNull(screen.review)
        screen.receive(selected.copy(activeSnapshot = ThreadSnapshot(other, pendingApprovals = listOf(a, b), epoch = "epoch", seq = 12uL)))
        assertEquals(b, ApprovalChoices(listOf(a, b), screen.review?.approvalId, null, null).request)
    }

    @Test fun cachedEpochCannotDiscardANewNotificationOrOpenTheOldRequest() {
        val screen = Screen()
        val nav = screen.navigation
        nav.setForeground(true)
        val old = chat(40, request("A")).copy(approvalSync = screen.ticket)
        val link = ThreadLink("chat", "B", "new", 2uL)
        nav.open(link)
        screen.receive(old)
        assertEquals(link, nav.pending)
        assertNull(screen.displayed)
        val head = chat(2, request("B")).threads.single().copy(epoch = "new")
        val index = old.copy(threads = listOf(head), approvalSync = screen.ticket)
        screen.receive(index)
        assertTrue(nav.waiting)
        screen.receive(index.copy(activeSnapshot = ThreadSnapshot(head, pendingApprovals = listOf(request("B")), epoch = "new", seq = 2uL)))
        assertEquals(link, screen.review)
        assertFalse(nav.waiting)
        nav.open(link)
        screen.receive(old.copy(approvalSync = screen.ticket))
        assertNull(screen.review)
        assertFalse(nav.waiting)
    }

    @Test fun newerEmptyHeadHidesCachedRequestsAndPreventsSubmittingThem() {
        val a = request("A")
        val live = chat(7, a)
        val snapshot = requireNotNull(live.activeSnapshot)
        val reselected = chat(8).copy(activeSnapshot = snapshot)
        val visible = snapshot.withApprovalHead(reselected.threads.single()).pendingApprovals
        assertTrue(visible.isEmpty())
        assertTrue(ApprovalChoices(visible, null, null, null).finished(false))
        assertFalse(ApprovalChoices(visible, null, a, null).finished(false))
        assertFalse(reselected.hasCurrentApproval(a))
        assertFalse(chat(8, a).copy(activeSnapshot = snapshot).hasCurrentApproval(a))
        assertFalse(live.hasCurrentApproval(a.copy(revision = 2uL)))
        assertTrue(live.hasCurrentApproval(a))
        assertEquals(a, ApprovalChoices(snapshot.withApprovalHead(live.threads.single()).pendingApprovals, null, null, null).request)
    }

    @Test fun onlyConfirmedApprovalsAreRetractedEvenWhenAlertHistoryDoesNotChange() {
        val a = alert("A", 11)
        val b = alert("B", 12)
        val posted = listOf(a, b).associateTo(mutableMapOf()) {
            MobileAlertRules.notificationTag(it) to requireNotNull(MobileAlertRules.approvalLink(it))
        }
        val cancelled = mutableListOf<String>()
        fun apply(state: MobileUiState) = MobileAlertRules.reconcileApprovals(posted, state.copy(recentAlerts = listOf(a, b))) {
            cancelled += it
        }
        val tagA = MobileAlertRules.notificationTag(a)
        val tagB = MobileAlertRules.notificationTag(b)
        assertEquals(tagA, MobileAlertRules.notificationTag(a.copy(seq = 900uL)))
        assertNotEquals(tagA, MobileAlertRules.notificationTag(a.copy(target = a.target.copy(threadEpoch = "other"))))
        apply(chat(10))
        apply(chat(11, request("A")))
        apply(chat(12, request("A"), request("B")))
        assertTrue(cancelled.isEmpty())
        apply(chat(13, request("B")))
        assertEquals(listOf(tagA), cancelled)
        assertEquals(setOf(tagB), posted.keys)
        apply(chat(14).copy(selectedThreadId = null, activeSnapshot = null))
        assertEquals(listOf(tagA, tagB), cancelled)
        assertTrue(posted.isEmpty())
    }

    @Test fun unselectedApprovalsAreRetractedIndividuallyOnlyAtTheMatchingHead() {
        val a = alert("A", 11)
        val b = alert("B", 12)
        val posted = listOf(a, b).associateTo(mutableMapOf()) {
            it.id to requireNotNull(MobileAlertRules.approvalLink(it)).copy(deviceId = "phone")
        }
        val cancelled = mutableListOf<String>()
        val polled = WireJson.decodeFromString<MobileUiState>(
            """{"approval_heads":{"chat":{"epoch":"epoch","seq":13,"ids":["B"]}}}""",
        ).approvalHeads
        fun apply(state: MobileUiState, heads: Map<String, ApprovalHead> = polled, device: String = "phone") {
            val inbox = state.copy(selectedThreadId = null, activeSnapshot = null, recentAlerts = listOf(a, b), approvalHeads = heads)
            MobileAlertRules.reconcileApprovals(posted, inbox, device) { cancelled += it }
        }
        val one = chat(13, request("B"))
        apply(chat(10))
        apply(chat(12, request("A"), request("B")))
        apply(one, emptyMap())
        apply(one, device = "other")
        apply(one, mapOf("chat" to ApprovalHead("other", 13uL, listOf("B"))))
        apply(one, mapOf("chat" to ApprovalHead("epoch", 12uL, listOf("A"))))
        assertTrue(cancelled.isEmpty())
        apply(one)
        assertEquals(listOf("A"), cancelled)
        assertEquals(setOf("B"), posted.keys)
        apply(chat(12, request("A")), mapOf("chat" to ApprovalHead("epoch", 12uL, listOf("A"))))
        assertEquals(setOf("B"), posted.keys)
        apply(chat(14), emptyMap())
        assertEquals(listOf("A", "B"), cancelled)
    }

    @Test fun olderMacRequiresSeeingTheRequestBeforeInterpretingAnEmptyList() {
        val link = ThreadLink("chat", "A", "epoch")
        val posted = mutableMapOf("A" to WireJson.decodeFromString<ThreadLink>(WireJson.encodeToString(link)))
        MobileAlertRules.reconcileApprovals(posted, chat(10)) { error("cached zero") }
        MobileAlertRules.reconcileApprovals(posted, chat(11, request("A"))) { error("still pending") }
        MobileAlertRules.reconcileApprovals(posted, chat(12)) { assertEquals("A", it) }
        assertTrue(posted.isEmpty())
    }

    @Test fun privacyClearsDetailedAlertsAndMasksBothFieldsForNewOnes() {
        val quota = alert("quota", 1).copy(category = MobileAlertCategory.QuotaReset, target = MobileAlertTarget("quotas"))
        val bot = quota.copy(category = MobileAlertCategory.SessionDone, target = MobileAlertTarget("bots"))
        val decision = bot.copy(category = MobileAlertCategory.ApprovalNeeded)
        val chat = alert("A", 11)
        val active = listOf(quota, bot, decision, chat)
        assertEquals(listOf(chat), active.filterNot(MobileAlertRules::sensitive))
        for (alert in listOf(quota, bot, decision)) {
            for (korean in listOf(false, true)) {
                assertEquals(alert.title to alert.body, MobileAlertRules.notificationText(alert, korean, privacy = false))
                val (title, body) = MobileAlertRules.notificationText(alert, korean, privacy = true)
                assertTrue(title.isNotBlank() && body.isNotBlank())
                assertFalse(alert.title in title + body || alert.body in title + body)
            }
        }
    }

    @Test fun sessionReminderDoesNotClaimTheTaskIsFinished() {
        val reminder = alert("A", 11).copy(category = MobileAlertCategory.SessionDone, title = "세션 리마인더")
        for (korean in listOf(false, true)) {
            val text = MobileAlertRules.notificationText(reminder, korean, privacy = true)
            assertEquals(MobileAlertRules.reminderText(korean), text)
            assertFalse(MobileAlertNotifier.legacySensitive("nocap_session_done", "alert/mac/1", text.first, text.second))
        }
    }

    @Test fun legacyPrivacyCleanupKeepsGenericCompletionsAndTheirOriginalTapTargets() {
        for ((title, body) in listOf("Task finished" to "The reply is ready.", "작업 완료" to "응답이 완료되었습니다.")) {
            val routes = linkedMapOf("alert/mac/1" to "chat", "alert/mac/2" to "inbox", "alert/mac/3" to "bots")
            val kept = routes.filterNot { (tag, target) ->
                MobileAlertNotifier.legacySensitive("nocap_session_done", tag, StringBuilder(title),
                    if (target == "bots") "Account-Orchid" else body)
            }
            assertEquals(mapOf("alert/mac/1" to "chat", "alert/mac/2" to "inbox"), kept)
            assertTrue(MobileAlertNotifier.legacySensitive("nocap_session_done", "alert/mac/4", "Run-Secret", body))
            assertTrue(MobileAlertNotifier.legacySensitive("nocap_quota_resets", "alert/mac/5", title, body))
            assertTrue(MobileAlertNotifier.legacySensitive("nocap_approvals", "needs_you/ny", "Needs You", "Run-Secret"))
            val approval = MobileAlertRules.alertText(alert("A", 11), korean = title == "작업 완료")
            assertFalse(MobileAlertNotifier.legacySensitive("nocap_approvals", "alert/mac/6", approval.first, approval.second))
        }
    }

    @Test fun pairingHidesTheChatForCompletionsAndReadPositionsUntilClosed() {
        val session = SessionUi(paired = true, homeVisible = false)
        val invite = session.copy(openPairing = true)
        val running = chat(10).threads.single().copy(status = "running")
        val done = running.copy(status = "idle", lastSeq = 11uL, lastCompletedSeq = 11uL)
        val completion = alert("done", 11).copy(
            category = MobileAlertCategory.SessionDone, target = MobileAlertTarget("thread", "chat", "epoch"),
            approvalOpenedSeq = null,
        )
        val hidden = invite.visibleThreadId(true, running.threadId)
        val (cursor, posted) = MobileAlertRules.evaluate(
            AlertPrefsState("mac", 60uL), null, listOf(completion), MobileAlertSettings(), 1000L, hidden?.let { "epoch:$it" },
        )
        assertEquals(listOf(completion), posted)
        assertEquals(61uL, cursor.committedSeq)
        val seen = mutableMapOf<String, ULong>()
        val unread = UnreadRules.advance(emptySet(), listOf(running), listOf(done), hidden, seen::get) { key, seq -> seen[key] = seq }
        assertEquals(setOf("chat"), unread)
        val visible = session.visibleThreadId(true, running.threadId)
        assertEquals("chat", visible)
        assertNull(session.visibleThreadId(true, running.threadId, focused = false))
        assertTrue(UnreadRules.advance(unread, listOf(done), listOf(done), visible, seen::get).isEmpty())
    }

    @Test fun botRetractionRefreshesAnIdleListWithoutAdvancingTheAlertCursor() {
        var fetches = 0
        val transport = object : BotsTransport {
            override fun fetchBots(endpoint: String, bearer: String): String {
                fetches++
                val pending = if (fetches == 1) """{"id":"ny","bot_id":"bot","provider":"codex","title":"Review","created_at":"now"}""" else ""
                return """{"ok":true,"snapshot":{"needs_you":[$pending]}}"""
            }
            override fun fetchBotRuns(endpoint: String, bearer: String, botId: String, limit: Int): String = error("unexpected")
            override fun dryRunBot(endpoint: String, bearer: String, botId: String): String = error("unexpected")
            override fun triggerBotRun(endpoint: String, bearer: String, botId: String): String = error("unexpected")
            override fun toggleBot(endpoint: String, bearer: String, botId: String, enabled: Boolean): String = error("unexpected")
            override fun respondNeedsYou(endpoint: String, bearer: String, itemId: String, actionId: String, note: String): String = error("unexpected")
        }
        val cancelled = mutableListOf<String>()
        val controller = BotsController(CoroutineScope(Dispatchers.Unconfined), transport, Dispatchers.Unconfined,
            onPendingNeedsYou = { ids, asOf ->
                cancelled += MobileAlertRules.resolvedNeedsYouTags(listOf("needs_you/ny" to 1L), ids, asOf)
            })
        controller.syncEnvironment(BotPermissions(true, true, true), BotsCredentials("phone", "https://mac.invalid", "fixture"))
        controller.setTabActive(true)
        val before = MobileUiState(alertHead = AlertCursor("mac", 5uL))
        val after = WireJson.decodeFromString<MobileUiState>("""{"alert_head":{"stream_id":"mac","seq":5},"bot_decision_revision":1}""")
        assertTrue(controller.refresh())
        assertEquals(0, controller.ui.value.activeRunCount)
        assertEquals(1, controller.ui.value.pendingNeedsYouCount)
        assertTrue(cancelled.isEmpty())
        if (before.botRefreshKey != after.botRefreshKey) controller.refresh()
        assertEquals(2, fetches)
        assertEquals(0, controller.ui.value.pendingNeedsYouCount)
        assertTrue(controller.ui.value.pendingNeedsYou.isEmpty())
        assertEquals(listOf("needs_you/ny"), cancelled)
    }
}
