package com.nocap.mobile

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.unit.dp
import com.nocap.mobile.core.*
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.Draft
import com.nocap.mobile.ui.DraftStore
import com.nocap.mobile.ui.PendingAttachment
import com.nocap.mobile.ui.RecoveryRules
import com.nocap.mobile.ui.SavedDraft
import com.nocap.mobile.ui.SentDraft
import com.nocap.mobile.ui.SentTurnRules
import com.nocap.mobile.ui.SideChatSession
import com.nocap.mobile.ui.TrackedCommand
import com.nocap.mobile.ui.findLiveThread
import com.nocap.mobile.ui.followUpPrompt
import com.nocap.mobile.ui.questionState
import java.io.File
import javax.xml.xpath.XPathFactory
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test
import org.xml.sax.InputSource

class RecoveryAndSideChatTest {
    private val thread = HarnessThreadSummary(
        threadId = "parent", provider = Provider.Claude, title = "Chat", status = "idle",
        settings = ProviderSettings.Claude(), epoch = "current", lastSeq = 10uL, updatedAt = "",
    )

    @Test fun workspaceLeavesRoomForControlsEvenOnShortCards() {
        assertEquals(160.dp, RecoveryRules.workspaceMaxHeight(320.dp))
        assertEquals(90.dp, RecoveryRules.workspaceMaxHeight(180.dp))
        assertEquals(160.dp, RecoveryRules.workspaceMaxHeight(600.dp))
    }

    @Test fun acknowledgedSideChatEditsOnlyTheFullScreenChildDraft() {
        val side = SideChatSession(thread, null, "first", createId = "create")
        val initial = mutableStateOf(side.initialQuestion)
        val parent = Draft(SavedDraft(text = "parent draft")) {}
        val child = Draft(SavedDraft(text = "existing")) {}
        val drafts = mapOf(thread.threadId to parent, "child" to child)
        assertSame(initial, side.questionState(initial) { error("No child yet") })
        val created = side.created(CommandAckState("create", true, threadId = "child"), null)!!
        val question = created.questionState(initial) { drafts.getValue(it) }
        assertEquals("existing", question.value)
        val followUp = "  첫 줄\nsecond line  \n"
        question.value = followUp
        assertEquals(followUp, child.value.text)
        assertEquals("parent draft", parent.text)
        assertNull(child.sent)

        val pending = SentDraft(followUp, WsClientMsg.SendTurn("send", "child", followUp))
        child.send(pending)
        assertEquals("", created.questionState(initial) { drafts.getValue(it) }.value)
        assertEquals(pending, child.sent)
        child.restoreSent()
        assertEquals(followUp, question.value)
    }

    @Test fun promotedCompactRetriesTheSameCommandWhileKeepingTheSpaceAsTyped() {
        val child = Draft(SavedDraft(text = "/compact ")) {}
        val side = SideChatSession(thread.copy(provider = Provider.Codex), null, "first", threadId = "child")
        val first = WsClientMsg.SendTurn("original", "child", checkNotNull(side.followUpPrompt(child)))
        assertEquals("/compact", first.prompt)
        child.send(SentDraft(child.text, first))
        val reply = ChatItem("reply", role = "assistant", kind = "message", text = "Context compaction started.", timestamp = "")
        assertFalse(SentTurnRules.wasDelivered(listOf(reply), first.prompt, emptyList(), 0L))
        val lost = TrackedCommand(first.commandId, first, CommandAckState(first.commandId, false), uncertain = true)
        child.settleTurn(lost, emptyList()) { error("No refusal") }
        assertEquals("/compact ", child.text)
        fun retry(id: String) = WsClientMsg.SendTurn(id, "child", ComposerRules.promptForSend(child.text), child.nextTurnSettings(ProviderSettings.Codex(), true))
        assertEquals(first.toWireJson(), retry(lost.retryId(::retry) ?: "new").toWireJson())
    }

    private val file = PendingAttachment("id", "note.txt", "text/plain", 8, "file", "/note.txt", "remote", uploading = false)

    @Test fun sideCreationRetryLeavesFilesAndReadOnlySettingsForFullScreenReview() {
        val creating = SideChatSession(thread, null, "first", createId = "create")
        val ack = CommandAckState("create", true, threadId = "child")
        val side = creating.created(ack, null)!!
        // The full composer can have a newer permission edit even when only the text is in Draft.
        val plain = Draft(SavedDraft("follow up")) {}
        val reopened = creating.created(ack, null, setOf("child"))!!
        assertNull(reopened.followUpPrompt(plain))
        assertEquals("follow up", side.followUpPrompt(plain))
        val readOnly = ProviderSettings.Codex(sandboxMode = "read-only")
        val uploading = file.copy(remoteId = null, uploading = true)
        val failed = uploading.copy(uploading = false, error = "failed")
        for (files in listOf(emptyList(), listOf(file), listOf(uploading), listOf(failed))) {
            for (settings in listOf(null, readOnly)) {
                if (files.isEmpty() && settings == null) continue
                val saved = SavedDraft("follow up", files, restoredSettings = settings)
                val child = Draft(saved) {}
                val question = side.questionState(mutableStateOf("")) { child }
                assertEquals(saved.text, question.value)
                assertNull(side.followUpPrompt(child))
                assertEquals(saved, child.toSaved())
                assertEquals(settings != null, child.hasTurnSettings)
            }
        }
    }

    @Test fun anotherScreenCannotReplaceAPendingTurnOrSettleANewerDraft() = runBlocking {
        // An unloaded store shares in-memory drafts without scheduling any file writes.
        val drafts = DraftStore(File("unused"), this)
        val sheet = drafts["child"]
        val full = drafts["child"]
        val a = WsClientMsg.SendTurn("a", "child", "first")
        sheet.send(SentDraft(a.prompt, a))
        full.text = "second"
        full.attachments = listOf(file)
        assertFalse(full.canSubmitTurn(commandPending = false))
        val accepted = TrackedCommand("a", a, CommandAckState("a", true))
        sheet.settleTurn(accepted, emptyList()) { error("No refusal") }
        assertEquals("second", full.text)
        assertTrue(full.canSubmitTurn(commandPending = false))
        val b = WsClientMsg.SendTurn("b", "child", full.text, attachments = listOfNotNull(file.toRef()))
        full.send(SentDraft(full.text, b, full.attachments))
        sheet.settleTurn(accepted, emptyList()) { error("No refusal") }
        assertEquals(b, full.sent?.message)
        val refused = TrackedCommand("b", b, CommandAckState("b", false, "turn_active"))
        full.settleTurn(refused, b.attachments) { "" }
        sheet.settleTurn(accepted, emptyList()) { error("No refusal") }
        assertEquals("second", full.text)
        assertEquals(listOf(file), full.attachments)
    }

    @Test fun interruptedInboxEntryTriggersOneFetchBeforeTheTranscriptCatchesUp() {
        val running = thread.copy(status = "running", activeTurnId = "turn")
        val interrupted = thread.copy(lastSeq = 11uL, status = "error", interruptedReason = "transport_closed")
        val cached = ThreadSnapshot(running, epoch = running.epoch, seq = running.lastSeq)
        val ui = MobileUiState(threads = listOf(interrupted), selectedThreadId = thread.threadId, activeSnapshot = cached)
        val live = ui.findLiveThread(thread.threadId)!!
        assertEquals(interrupted, live)
        assertTrue(RecoveryRules.shouldAutoFetchContext(true, live, null))
        val loading = ThreadRecoveryState(thread.threadId, thread.provider, loading = true, loadedMarker = RecoveryRules.markerFor(live))
        val caughtUp = ui.copy(activeSnapshot = cached.copy(thread = interrupted, seq = interrupted.lastSeq))
            .findLiveThread(thread.threadId)
        assertFalse(RecoveryRules.shouldAutoFetchContext(true, caughtUp, loading))
        val context = RecoveryRules.decodeContextJson(
            """{"thread_id":"parent","provider":"claude","reason":"transport_closed","workspace":{"dirty_files":1}}"""
        )
        val loaded = loading.copy(loading = false, loadedMarker = RecoveryRules.markerFor(live), context = context)
        assertEquals(1, loaded.context?.workspace?.dirtyFiles)
        assertFalse(RecoveryRules.shouldAutoFetchContext(true, caughtUp, loaded))
    }

    @Test fun aNewInterruptionSupersedesTheOldReadBeforeReplayOrSnapshotCatchesUp() {
        val a = thread.copy(status = "error", interruptedReason = "transport_closed")
        val b = a.copy(lastSeq = 15uL)
        val loadingA = ThreadRecoveryState(a.threadId, a.provider, loading = true, loadedMarker = RecoveryRules.markerFor(a))
        val old = ThreadRecoveryContext(a.threadId, a.provider, lastPromptPreview = "old")
        val late = loadingA.copy(loading = false, context = old)
        val ui = MobileUiState(threads = listOf(b), selectedThreadId = b.threadId)
        for (head in listOf(a, a.copy(lastSeq = 12uL, status = "running", activeTurnId = "turn"), b)) {
            val snapshot = ThreadSnapshot(head, epoch = head.epoch, seq = head.lastSeq)
            val live = ui.copy(activeSnapshot = snapshot).findLiveThread(b.threadId)!!
            assertTrue(RecoveryRules.shouldAutoFetchContext(true, live, loadingA))
            assertTrue(RecoveryRules.shouldAutoFetchContext(true, live, late.copy(error = "failed")))
            assertNull(RecoveryRules.forThread(live, late).context)
            val loadingB = RecoveryRules.forThread(live, loadingA).copy(loading = true, loadedMarker = RecoveryRules.markerFor(b))
            assertFalse(RecoveryRules.shouldAutoFetchContext(true, live, loadingB))
            val loadedB = loadingB.copy(loading = false, context = old.copy(lastPromptPreview = "new"))
            assertFalse(RecoveryRules.shouldAutoFetchContext(true, live, loadedB))
            assertEquals("new", RecoveryRules.forThread(live, loadedB).context?.lastPromptPreview)
        }
    }

    @Test fun onlyANewerSnapshotInTheSameEpochOverridesTheInbox() {
        val listed = thread.copy(interruptedReason = "transport_closed")
        fun selected(snapshot: HarnessThreadSummary) = MobileUiState(
            threads = listOf(listed), activeSnapshot = ThreadSnapshot(snapshot, epoch = snapshot.epoch, seq = snapshot.lastSeq),
        ).findLiveThread(thread.threadId)
        val newer = thread.copy(lastSeq = 11uL, status = "running", activeTurnId = "turn")
        assertEquals(newer, selected(newer))
        assertEquals(listed, selected(thread))
        assertEquals(listed, selected(newer.copy(epoch = "old")))
        assertEquals(listed, selected(newer.copy(threadId = "other")))
    }

    @Test fun zeroVisibleFilesDoesNotClaimTheRepositoryIsClean() {
        val xpath = XPathFactory.newInstance().newXPath()
        for ((folder, expected) in listOf("values" to "No visible changes", "values-ko" to "표시할 변경 사항 없음")) {
            val label = File("src/main/res/$folder/strings.xml").inputStream().use {
                xpath.evaluate("/resources/string[@name='recovery_workspace_clean']", InputSource(it))
            }
            assertEquals(expected, label)
        }
    }
}
