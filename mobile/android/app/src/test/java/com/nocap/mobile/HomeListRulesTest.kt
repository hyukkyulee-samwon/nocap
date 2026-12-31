package com.nocap.mobile

import com.nocap.mobile.core.CommandAckState
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.HarnessThreadSummary
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RecentWorkspace
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.core.RemoteSessionSearchHit
import com.nocap.mobile.core.ThreadSnapshot
import com.nocap.mobile.core.WireJson
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.core.defaultSettings
import com.nocap.mobile.core.toWireJson
import com.nocap.mobile.ui.AgentInboxStatus
import com.nocap.mobile.ui.InboxRules
import com.nocap.mobile.ui.ProjectGroupRules
import com.nocap.mobile.ui.SearchQueryRules
import com.nocap.mobile.ui.SessionGroups
import com.nocap.mobile.ui.SessionView
import com.nocap.mobile.ui.sections
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.TrackedCommand
import com.nocap.mobile.ui.homeMinuteTicks
import com.nocap.mobile.ui.wrapHomeAccount
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class HomeListRulesTest {
    private val thread = HarnessThreadSummary(
        threadId = "live", nativeResumeId = "native", provider = Provider.Codex, title = "Review",
        cwd = "/work/app", status = "idle", settings = Provider.Codex.defaultSettings(),
        epoch = "epoch", lastSeq = 1uL, updatedAt = "2026-12-25T12:00:00Z", remoteShared = true,
    )
    private val twin = RemoteRecentSession(
        id = "mac", resumeId = "native", provider = "codex", title = "Review", cwd = thread.cwd,
        updatedAt = "2026-12-27T12:00:00Z", status = "active", liveActivity = "Running tests",
    )
    private val connected = MobileUiState(connection = ConnectionStatus("connected"), epoch = "epoch",
        threads = listOf(thread), recentSessions = listOf(twin))

    @Test fun recentCombinesLiveAndMacByTimeWhileStatusPrioritizesAttention() {
        val approval = thread.copy(threadId = "approval", nativeResumeId = null, pendingApprovalCount = 1uL)
        val unread = thread.copy(threadId = "unread", nativeResumeId = null, updatedAt = "2026-12-26T13:00:00+01:00")
        val newest = twin.copy(id = "latest", resumeId = "other", status = "idle", provider = "claude",
            cwd = "/different", updatedAt = "2026-12-28T12:00:00Z")
        val state = connected.copy(threads = listOf(approval, thread, unread), recentSessions = listOf(twin, newest))
        val groups = SessionGroups(state, setOf("unread"), "")
        val byStatus = groups.sections(SessionView.Status)
        assertEquals(AgentInboxStatus.entries, byStatus.map { it.status })
        assertEquals(listOf("live:approval", "live:live", "live:unread", "recent:claude:latest"),
            byStatus.flatMap { it.entries }.map { it.key })
        val newestFirst = groups.sections(SessionView.Recent).single()
        assertNull(newestFirst.status)
        assertEquals(listOf("recent:claude:latest", "live:live", "live:unread", "live:approval"),
            newestFirst.entries.map { it.key })
        assertEquals(AgentInboxStatus.Working, newestFirst.entries[1].status)
        val offline = SessionGroups(state, setOf("live"), "", online = false)
        assertEquals(AgentInboxStatus.Idle, offline.sections(SessionView.Recent).single().entries[1].status)
        val filtered = SessionGroups(state, emptySet(), "", providerFilter = Provider.Claude)
        assertEquals("recent:claude:latest", filtered.sections(SessionView.Recent).single().entries.single().key)
    }

    @Test fun recentOverridesSearchRankAndHandlesMissingDates() {
        val old = twin.copy(id = "old", resumeId = "older", updatedAt = null, status = "idle")
        val hit = RemoteSessionSearchHit("session", Provider.Codex, sessionId = old.id, title = old.title, session = old)
        val groups = SessionGroups(connected.copy(recentSessions = listOf(old)), emptySet(), "review", listOf(hit))
        assertEquals("recent:codex:old", groups.sections(SessionView.Status).single().entries.first().key)
        assertEquals("live:live", groups.sections(SessionView.Recent).single().entries.first().key)
        assertTrue(SessionGroups(connected, emptySet(), "nomatch").sections(SessionView.Recent).isEmpty())
    }

    @Test fun sessionViewPreferencePreservesTheMobileDefault() {
        assertEquals(SessionView.Status, SessionView.restore(null))
        assertEquals(SessionView.Status, SessionView.restore("invalid"))
        for (view in SessionView.entries) assertEquals(view, SessionView.restore(view.name))
    }

    @Test fun onlyAnIdleChatWithoutKnownWorkCanRequestAnEmptyClose() {
        val groups = SessionGroups(connected.copy(recentSessions = emptyList()), emptySet(), "")
        for (row in listOf(groups.live.idleLive.single(), groups.projects(emptyList()).single().liveThreads.single())) {
            assertTrue(InboxRules.canTryEmptyClose(row, macWork = false, hasDraft = false))
            assertFalse(InboxRules.canTryEmptyClose(row, macWork = true, hasDraft = false))
            assertFalse(InboxRules.canTryEmptyClose(row, macWork = false, hasDraft = true))
            for (used in listOf(row.copy(status = "running"), row.copy(activeTurnId = "turn"),
                row.copy(lastCompletedSeq = 1uL), row.copy(pendingApprovalCount = 1uL),
                row.copy(interruptedReason = "transport_closed"), row.copy(lastError = "error"))) {
                assertFalse(InboxRules.canTryEmptyClose(used, macWork = false, hasDraft = false))
            }
        }
    }

    @Test fun guardedCloseRefusalAsksAboutTheOriginalChatOnly() {
        val close = WsClientMsg.CloseEmptyThread("c", thread.threadId, thread.epoch)
        assertEquals(WireJson.parseToJsonElement("""{"op":"close_empty_thread","command_id":"c","thread_id":"live","epoch":"epoch"}"""),
            WireJson.parseToJsonElement(close.toWireJson()))
        val ack = CommandAckState("c", false, "close_confirmation_required", thread.threadId)
        val command = TrackedCommand("c", close, ack)
        assertEquals(thread.threadId to thread.epoch, InboxRules.refusedEmptyClose(command))
        val asked = InboxRules.CLOSE_CONFIRMATION_REQUIRED
        assertEquals("turn failed", InboxRules.firstProblem(null, asked, asked, "turn failed"))
        assertEquals("offline", InboxRules.firstProblem("offline", asked, null, "turn failed"))
        assertNull(InboxRules.firstProblem(null, asked, null, null))
        for (other in listOf(null, ack.copy(commandId = "other"), ack.copy(ok = true), ack.copy(error = "permission_denied"))) {
            assertNull(InboxRules.refusedEmptyClose(command.copy(ack = other)))
        }
    }

    @Test fun staleIdleRowNeedsExplicitConfirmationForThatChat() {
        val groups = SessionGroups(connected.copy(recentSessions = emptyList()), emptySet(), "")
        for (row in listOf(groups.live.idleLive.single(), groups.projects(emptyList()).single().liveThreads.single())) {
            val target = row.threadId to row.epoch
            val busy = row.copy(status = "running", activeTurnId = "turn")
            assertNull(InboxRules.confirmedClose(listOf(row), null, canWrite = true))
            assertNull(InboxRules.confirmedClose(listOf(row), "other" to row.epoch, canWrite = true))
            assertNull(InboxRules.confirmedClose(listOf(row), target, canWrite = false))
            assertNull(InboxRules.confirmedClose(emptyList(), target, canWrite = true))
            assertEquals(row.threadId, InboxRules.confirmedClose(listOf(row), target, canWrite = true))
            assertEquals(row.threadId, InboxRules.confirmedClose(listOf(busy), target, canWrite = true))
            val restored = listOf(busy.copy(epoch = "restored"))
            assertNull(InboxRules.closeRow(restored, target))
            assertNull(InboxRules.confirmedClose(restored, target, canWrite = true))
            assertEquals(row.threadId, InboxRules.confirmedClose(restored, row.threadId to "restored", canWrite = true))
        }
    }

    @Test fun displayedInboxSearchesAfterTheMacClearsSelection() {
        val session = SessionUi(homeVisible = false)
        val open = connected.copy(selectedThreadId = thread.threadId)
        val gone = open.copy(threads = emptyList(), selectedThreadId = null)
        assertFalse(SearchQueryRules.canSearchHome(session, open.selectedThreadId))
        assertTrue(SearchQueryRules.canSearchHome(session, gone.selectedThreadId))
        assertFalse(SearchQueryRules.canSearchHome(session.copy(previewSource = twin), gone.selectedThreadId))
        assertFalse(SearchQueryRules.canSearchHome(session, "replacement"))
        assertTrue(SearchQueryRules.canSearchHome(session.copy(homeVisible = true), open.selectedThreadId))
    }

    @Test fun removalForgetsOnlyAnEstablishedSavedSelectionBeforeReconnect() {
        val session = SessionUi(homeVisible = false)
        val open = connected.copy(selectedThreadId = thread.threadId,
            activeSnapshot = ThreadSnapshot(thread, epoch = thread.epoch, seq = thread.lastSeq))
        val gone = connected.copy(threads = emptyList())
        for (next in listOf(gone, gone.copy(lastError = "thread_not_found"))) {
            assertTrue(session.lostSelection(open, next, thread.threadId))
            assertFalse(session.lostSelection(open.copy(activeSnapshot = null), next, thread.threadId))
            assertFalse(session.lostSelection(open, next, "pending"))
            assertFalse(session.lostSelection(open, next.copy(selectedThreadId = "pending"), thread.threadId))
            assertFalse(session.copy(previewSource = twin).lostSelection(open, next, thread.threadId))
            val home = session.copy(homeVisible = session.lostSelection(open, next, thread.threadId))
            assertTrue(SearchQueryRules.canSearchHome(home, next.selectedThreadId))
            assertNull(home.liveThreadId(connected.threads.single().threadId))
        }
        assertFalse(session.lostSelection(open, open.copy(recentSessions = emptyList()), thread.threadId))
        assertFalse(session.lostSelection(open, connected, thread.threadId))
        assertFalse(session.lostSelection(open, gone.copy(connection = ConnectionStatus()), thread.threadId))
    }

    @Test fun completedTwinRetainsItsDateAndOrderInBothLists() {
        val other = thread.copy(threadId = "other", nativeResumeId = null, updatedAt = "2026-12-26T12:00:00Z")
        for (completed in listOf(false, true)) {
            val state = connected.copy(threads = listOf(other, thread), recentSessions = listOf(twin.copy(turnCompleted = completed)))
            val inbox = SessionGroups(state, emptySet(), "")
            assertTrue(inbox.archived.isEmpty())
            assertEquals(!completed, inbox.live.working.isNotEmpty())
            val rows = inbox.live.working + inbox.live.idleLive
            assertEquals(listOf("live", "other"), rows.map { it.threadId })
            assertEquals(twin.updatedAt, rows.first().updatedAt)
            val project = inbox.projects(emptyList()).single()
            assertEquals(rows, project.liveThreads)
            assertTrue(project.recentSessions.isEmpty())
            val separate = state.copy(threads = listOf(other.copy(cwd = "/work/elsewhere"), thread))
            assertEquals(thread.cwd, SessionGroups(separate, emptySet(), "").projects(emptyList()).first().cwd)
        }
        val older = twin.copy(updatedAt = "2026-12-24T12:00:00Z")
        assertEquals(listOf(thread), InboxRules.withMacTimes(listOf(thread), listOf(older, twin.copy(provider = "claude"))))
    }

    @Test fun duplicateSearchSessionContributesItsDateWithoutChangingActivity() {
        val old = "2026-12-24T12:00:00Z"
        for ((cached, found) in listOf(old to twin.updatedAt, twin.updatedAt to old, twin.updatedAt to "invalid")) {
            val bootstrap = twin.copy(updatedAt = cached, turnCompleted = true)
            val hit = RemoteSessionSearchHit("session", Provider.Codex, sessionId = twin.id, title = twin.title,
                session = twin.copy(updatedAt = found))
            val state = connected.copy(recentSessions = listOf(bootstrap))
            val inbox = SessionGroups(state, emptySet(), "review", listOf(hit))
            assertTrue(inbox.archived.isEmpty() && inbox.twins.isEmpty())
            assertEquals(twin.updatedAt, inbox.live.idleLive.single().updatedAt)
            val project = inbox.projects(emptyList()).single()
            assertEquals(twin.updatedAt, project.liveThreads.single().updatedAt)
            assertTrue(project.recentSessions.isEmpty())
            val all = SessionGroups(state, emptySet(), "review", listOf(hit.copy(session = bootstrap)))
            val scoped = SessionGroups(state, emptySet(), "review", listOf(hit), providerFilter = Provider.Codex)
            assertEquals(project, all.projects(emptyList(), scoped).single())
            val other = thread.copy(threadId = "other", nativeResumeId = null, cwd = "/work/other", updatedAt = "2026-12-26T12:00:00Z")
            val groups = SessionGroups(state.copy(threads = listOf(other, thread)), emptySet(), "", listOf(hit))
            assertEquals(thread.cwd, groups.projects(emptyList()).first().cwd)
            val approval = thread.copy(pendingApprovalCount = 1uL)
            val active = SessionGroups(state.copy(threads = listOf(approval), recentSessions = listOf(bootstrap.copy(turnCompleted = false))),
                emptySet(), "review", listOf(hit.copy(session = hit.session?.copy(turnCompleted = true))))
            assertEquals(twin.updatedAt, active.live.needsYou.single().updatedAt)
            assertTrue(thread.threadId in active.twins)
        }
    }

    @Test fun filteredProjectUsesTheNewerSearchActivityOutsideBootstrap() {
        val state = connected.copy(threads = emptyList(), recentSessions = emptyList())
        fun groups(row: RemoteRecentSession, filter: Provider? = null) = SessionGroups(state, emptySet(), "review",
            listOf(RemoteSessionSearchHit("session", Provider.Codex, sessionId = row.id, title = row.title, session = row)), filter)
        val idle = twin.copy(status = "idle", turnCompleted = true, liveActivity = null)
        for ((old, fresh) in listOf(idle.copy(updatedAt = thread.updatedAt) to twin, idle.copy(revision = 2uL) to twin.copy(revision = 3uL))) {
            val scoped = groups(fresh, Provider.Codex)
            val project = groups(old).projects(emptyList(), scoped).single()
            assertEquals(AgentInboxStatus.Working, project.status)
            assertEquals(scoped.active.single(), project.recentSessions.single())
            assertEquals(fresh, groups(fresh).projects(emptyList(), groups(old, Provider.Codex)).single().recentSessions.single())
        }
    }

    @Test fun projectNameCountsAllRetainedProvidersAndHidesTwins() {
        val claude = thread.copy(provider = Provider.Claude, settings = Provider.Claude.defaultSettings())
        val state = connected.copy(threads = listOf(claude), recentSessions = listOf(
            twin.copy(project = "Zeta", turnCompleted = true), twin.copy(provider = "claude"),
        ), recentCwds = listOf(RecentWorkspace("/work/app", "Zeta", "codex")))
        assertFalse(SearchQueryRules.isDeepSearchable("z"))
        val groups = SessionGroups(state, emptySet(), "z").projects(state.recentCwds)
        val counts = ProjectGroupRules.providerCounts(groups)
        assertEquals(2, counts.values.sum())
        assertEquals(1, counts[Provider.Claude])
        assertEquals(1, counts[Provider.Codex])
        val filtered = SessionGroups(state, emptySet(), "z", providerFilter = Provider.Claude).projects(state.recentCwds).single()
        assertEquals(listOf(claude.threadId), filtered.liveThreads.map { it.threadId })
        assertTrue(filtered.recentSessions.isEmpty())
    }

    @Test fun providerPillsKeepTheParentThatMatchedADuplicateProjectName() {
        val codex = thread.copy(cwd = "/z/app")
        val claude = twin.copy(provider = "claude", cwd = "/b/app")
        val state = connected.copy(threads = listOf(codex), recentSessions = listOf(claude),
            recentCwds = listOf(RecentWorkspace("/z/app", "app", "codex"), RecentWorkspace("/b/app", "app", "claude")))
        val all = SessionGroups(state, emptySet(), "z")
        val groups = all.projects(state.recentCwds)
        assertEquals("app (/z)", groups.single().name)
        val counts = ProjectGroupRules.providerCounts(groups)
        assertEquals(mapOf(Provider.Codex to 1), counts)
        for (filter in listOf<Provider?>(null) + Provider.entries) {
            val scope = SessionGroups(state, emptySet(), "z", providerFilter = filter)
            val visible = all.projects(state.recentCwds, scope)
            val expected = if (filter == null) counts.values.sum() else counts[filter] ?: 0
            assertEquals(expected, visible.sumOf { it.liveThreads.size + it.recentSessions.size })
            if (expected == 0) assertTrue(visible.isEmpty()) else assertEquals(groups, visible)
        }
    }

    @Test fun helloWaitsForBootstrapBeforeShowingMacWorkEvenWhenTheRowsAreUnchanged() {
        val running = thread.copy(threadId = "running", nativeResumeId = null, status = "running")
        val approval = thread.copy(threadId = "approval", nativeResumeId = null, pendingApprovalCount = 1uL)
        val standalone = twin.copy(id = "other", resumeId = "other")
        val hello = connected.copy(threads = listOf(thread, running, approval), recentSessions = listOf(twin, standalone))
        val unchanged = hello.copy(allowWrite = false)
        val completed = unchanged.copy(recentSessions = hello.recentSessions.map { it.copy(turnCompleted = true) })
        for (state in listOf(hello.copy(connection = ConnectionStatus()), hello, hello.copy(lastError = "timeout"), unchanged, completed)) {
            val online = state.connection.status == "connected"
            val inbox = SessionGroups(state, emptySet(), "", online = online, macOnline = InboxRules.macActivityConfirmed(state))
            val project = inbox.projects(emptyList()).single()
            assertEquals(approval.threadId, inbox.live.needsYou.single().threadId)
            assertEquals(online, running in inbox.live.working)
            assertEquals(state == unchanged, inbox.twins.isNotEmpty())
            assertEquals(state == unchanged, inbox.active.isNotEmpty())
            assertEquals(if (state == unchanged) 3 else if (online) 1 else 0, project.workingCount)
            assertEquals(state == unchanged, project.macActiveByThreadId.isNotEmpty())
        }
    }

    @Test fun disconnectDoesNotShowAnEarlierCompletionForACachedTurn() {
        val unread = setOf(thread.threadId)
        val running = thread.copy(status = "running", activeTurnId = "second", lastSeq = 4uL, lastCompletedSeq = 3uL)
        for (state in listOf(connected.copy(threads = listOf(running), recentSessions = emptyList()), connected)) {
            val offline = SessionGroups(state, unread, "", online = false)
            assertTrue(offline.live.doneUnread.isEmpty())
            assertEquals(thread.threadId, offline.live.idleLive.single().threadId)
            assertEquals(AgentInboxStatus.Idle, offline.projects(emptyList()).single().status)
            assertEquals(thread.threadId, SessionGroups(state, unread, "").live.working.single().threadId)
        }
        val idle = connected.copy(recentSessions = emptyList())
        assertEquals(thread, SessionGroups(idle, unread, "", online = false).live.doneUnread.single())
    }

    @Test fun disconnectKeepsCachedRowsWithoutWorkingSectionsOrProjectBadges() {
        val running = thread.copy(threadId = "running", nativeResumeId = null, status = "running", activeTurnId = "turn")
        val standalone = twin.copy(id = "other", resumeId = "other")
        val state = connected.copy(threads = listOf(running, thread), recentSessions = listOf(twin, standalone))
        for (online in listOf(true, false, true)) {
            val inbox = SessionGroups(state, emptySet(), "", online = online)
            val project = inbox.projects(emptyList()).single()
            assertEquals(if (online) 2 else 0, inbox.live.working.size)
            assertEquals(if (online) 0 else 2, inbox.live.idleLive.size)
            assertEquals(online, inbox.twins.isNotEmpty())
            assertEquals(online, inbox.active.isNotEmpty())
            assertEquals(listOf(standalone), inbox.active + inbox.recent)
            assertEquals(if (online) 3 else 0, project.workingCount)
            assertEquals(if (online) AgentInboxStatus.Working else AgentInboxStatus.Idle, project.status)
            if (!online) assertNull(project.activeHeadline)
        }
        assertEquals(AgentInboxStatus.NeedsYou, InboxRules.statusOf(running.copy(pendingApprovalCount = 1uL), emptySet(), online = false))
    }

    @Test fun clockTicksWhileCollectedAndRefreshesImmediatelyOnReturn() = runBlocking {
        var now = 10_000L
        val ticks = homeMinuteTicks(now = { now }, pause = { now += it })
        assertEquals(listOf(10_000L, 70_000L, 130_000L), ticks.take(3).toList())
        assertEquals(130_000L, now)
        now += 120_000L
        assertEquals(250_000L, ticks.first())
    }

    @Test fun largeAccountWrapsWithoutConsumingTheConnectionWidth() {
        val available = 320 - 20 - 14
        for (connection in listOf(155, 95)) {
            assertTrue(wrapHomeAccount(available, title = 116, connection = connection, account = 265, gap = 8))
        }
        assertFalse(wrapHomeAccount(available, title = 60, connection = 90, account = 120, gap = 8))
    }
}
