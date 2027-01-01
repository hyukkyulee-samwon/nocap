package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import org.junit.Assert.*
import org.junit.Test

class WorkspaceConflictTest {
    private val live = HarnessThreadSummary(threadId = "other", provider = Provider.Codex, title = "private title",
        status = "running", settings = Provider.Codex.defaultSettings(), cwd = "/project/web", checkoutRoot = "/project",
        epoch = "e", lastSeq = 2uL, updatedAt = "2026-12-25T12:00:00Z", nativeResumeId = "native")
    private val recent = RemoteRecentSession("file", "codex", "native title", cwd = live.cwd, resumeId = "native", status = "active")

    @Test fun sameCheckoutIncludesSiblingsButNotNestedWorktrees() {
        val current = live.copy(threadId = "current", nativeResumeId = null, cwd = "/project/android")
        val separate = live.copy(threadId = "linked", nativeResumeId = null, cwd = "/project/dev/web", checkoutRoot = "/project/dev")
        val rows = listOf(current, live, separate)
        assertEquals(live, workspaceConflicts(rows, emptyList(), current.cwd, current).single().thread)
        assertTrue(workspaceConflicts(rows, emptyList(), separate.cwd, separate).isEmpty())
        assertTrue(workspaceConflicts(rows, emptyList(), "/different/project").isEmpty())
    }

    @Test fun newChatUsesFullPathsAndActiveWorkOnly() {
        val old = live.copy(checkoutRoot = null)
        assertEquals(old, workspaceConflicts(listOf(old), emptyList(), "/project/web/").single().thread)
        assertTrue(workspaceConflicts(listOf(old), emptyList(), "/project").isEmpty())
        assertTrue(workspaceConflicts(listOf(live), emptyList(), null).isEmpty())
        val idle = live.copy(status = "idle")
        assertTrue(workspaceConflicts(listOf(idle), listOf(recent.copy(turnCompleted = true)), live.cwd).isEmpty())
        val waiting = idle.copy(pendingApprovalCount = 1uL)
        assertEquals(waiting, workspaceConflicts(listOf(waiting), emptyList(), "/project").single().thread)
    }

    @Test fun currentThreadAndNativeAliasNeverConflictWithThemselves() {
        val threads = listOf(live)
        val sessions = listOf(recent)
        assertTrue(workspaceConflicts(threads, sessions, live.cwd, live).isEmpty())
        assertTrue(workspaceConflicts(threads, sessions, live.cwd, preview = recent).isEmpty())
        assertEquals(live, workspaceConflicts(threads, sessions, live.cwd).single().thread)
        val other = recent.copy(provider = "claude")
        assertEquals(other, workspaceConflicts(threads, sessions + other, live.cwd, live).single().session)
    }

    @Test fun privateModeDoesNotLeakTitles() {
        for (target in listOf(WorkspaceTarget(thread = live), WorkspaceTarget(session = recent))) {
            assertEquals(Provider.Codex.label, target.title(true))
            assertTrue(target.title(false).endsWith("title"))
        }
    }
}
