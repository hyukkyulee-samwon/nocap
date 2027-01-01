package com.nocap.mobile

import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import com.nocap.mobile.core.AttachmentRef
import com.nocap.mobile.core.ProviderSettings
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.ui.DraftStore
import com.nocap.mobile.ui.LastScreenRules
import com.nocap.mobile.ui.PendingAttachment
import com.nocap.mobile.ui.SentDraft
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DraftStoreTest {
    @get:Rule val folder = TemporaryFolder()
    private val scope = CoroutineScope(Job() + Dispatchers.Unconfined)
    private lateinit var file: File
    private var now = 1_800_000_000_000L

    @Before fun setUp() { file = File(folder.root, "private/drafts.json") }
    @After fun tearDown() = scope.cancel()

    /** Like a new process: a store that knows only what is on disk. */
    private fun open() = DraftStore(file, scope, Dispatchers.IO) { now }.also { runBlocking { it.load() } }
    private fun DraftStore.stop() = flush(5_000)

    private fun attachment(id: String, remoteId: String? = "$id-remote.png") =
        PendingAttachment(id, "$id.png", "image/png", 10, "image", "/cache/$id", remoteId, uploading = false)

    private fun turn(prompt: String, vararg files: PendingAttachment) = SentDraft(
        prompt, WsClientMsg.SendTurn("cmd", "a", prompt, ProviderSettings.Claude(effort = "max"), files.mapNotNull { it.toRef() }),
        files.toList(), sentAtMs = 5, knownItemIds = setOf("item"),
    )

    @Test fun draftsOfEveryChatSurviveTheProcess() {
        val store = open()
        store["a"].value = TextFieldValue("한글 draft", TextRange(2))
        store["b"].attachments += attachment("photo")
        store["preview:codex:1"].plainText.value = "queue me"
        store.stop()

        val next = open()
        assertEquals("한글 draft", next["a"].text)
        assertEquals(TextRange(8), next["a"].value.selection)
        assertEquals(listOf(attachment("photo")), next["b"].attachments)
        assertEquals("queue me", next["preview:codex:1"].plainText.value)
        assertEquals("", next["c"].text)
        assertFalse(File(file.path + ".tmp").exists())
    }

    @Test fun nothingIsWrittenBeforeTheFileWasRead() = runBlocking {
        open().run { this["a"].text = "saved"; stop() }
        val early = DraftStore(file, scope, Dispatchers.IO) { now }
        early["b"].text = "too early"
        early.stop()
        assertTrue(early.load())
        assertEquals("saved", early["a"].text)
        assertFalse(early.load())
    }

    @Test fun anEmptiedDraftLeavesTheDisk() {
        val store = open()
        store["a"].text = "secret"
        store.stop()
        assertTrue(file.readText().contains("secret"))
        store["a"].text = ""
        store.stop()
        assertFalse(file.exists())
    }

    @Test fun clearingRemovesEveryTraceEvenBeforeTheFirstLoad() {
        open().run { this["a"].text = "secret"; stop() }
        File(file.path + ".tmp").writeText("secret, cut short")
        val store = DraftStore(file, scope, Dispatchers.IO) { now }
        store.clear()
        store.stop()
        assertEquals(emptyList<String>(), file.parentFile!!.list()!!.toList())
        assertEquals("", store["a"].text)
    }

    @Test fun aMessageOnItsWayIsRememberedAsSentAndNotAsADraft() {
        val store = open()
        val photo = attachment("photo")
        store["a"].text = "fix it"
        store["a"].attachments += photo
        store["a"].send(turn("fix it", photo))
        assertEquals("", store["a"].text)
        assertEquals(emptyList<PendingAttachment>(), store["a"].attachments)
        store["a"].text = "next"
        store.stop()

        val next = open()
        assertEquals("next", next["a"].text)
        assertEquals(turn("fix it", photo), next["a"].sent)
        // It arrived: only what was written since is left.
        next["a"].delivered(listOfNotNull(photo.toRef()))
        next.stop()
        assertNull(open()["a"].sent)
        assertEquals("next", open()["a"].text)
        assertFalse(file.readText().contains("fix it"))
    }

    @Test fun aMessageThatDidNotArriveGoesBackAboveWhatWasWrittenSince() {
        val draft = open()["a"]
        val photo = attachment("photo")
        draft.text = "fix it"
        draft.attachments += photo
        draft.send(turn("fix it", photo))
        draft.text = "next"
        draft.attachments += attachment("second")
        draft.restoreSent()
        assertEquals("fix it\nnext", draft.text)
        assertEquals(listOf("photo", "second"), draft.attachments.map { it.localId })
        // There is nothing left to restore a second time.
        draft.restoreSent()
        assertEquals("fix it\nnext", draft.text)
        assertEquals(2, draft.attachments.size)
    }

    @Test fun onlyMissingAttachmentsOfTheRefusedMessageNeedAnotherUpload() {
        val store = open()
        val sent = listOf(attachment("photo"), attachment("second"))
        val later = attachment("later")
        val cases = listOf("attachment_not_found", "attachment_not_found: detail", "turn_active", null)
        for ((index, refusal) in cases.withIndex()) {
            val draft = store["chat-$index"]
            draft.text = "fix it"
            draft.attachments = sent
            draft.send(turn(draft.text, *sent.toTypedArray()))
            draft.attachments += later
            if (refusal == null) draft.restoreSent()
            else draft.refused(refusal, sent.mapNotNull { it.toRef() }, "Upload again")
        }
        store.stop()
        for (saved in listOf(store, open())) {
            for (index in cases.indices) {
                val draft = saved["chat-$index"]
                assertEquals("fix it", draft.text)
                assertNull(draft.sent)
                assertEquals(3, draft.attachments.size)
                for ((i, original) in sent.withIndex()) {
                    val file = draft.attachments[i]
                    if (index < 2) {
                        assertTrue(file.canRetry)
                        assertNull(file.remoteId)
                        assertEquals(original.localPath, file.localPath)
                        assertEquals(original.copy(remoteId = null, error = "Upload again"), file)
                    } else {
                        assertTrue(file.isReady)
                        assertEquals(original, file)
                    }
                }
                assertEquals(later, draft.attachments.last())
                assertTrue(draft.attachments.last().isReady)
            }
        }
    }

    @Test fun aLateMissingFileRefusalOnlyExpiresTheOriginalUpload() {
        val draft = open()["a"]
        val photo = attachment("photo")
        draft.send(turn("fix it", photo))
        draft.restoreSent()
        assertTrue(draft.attachments.single().isReady)
        draft.attachments += attachment("later")
        draft.refused("attachment_not_found", listOfNotNull(photo.toRef()), "Upload again")
        assertEquals("fix it", draft.text)
        assertTrue(draft.attachments.first().canRetry)
        assertTrue(draft.attachments.last().isReady)
    }

    @Test fun aLateConfirmationTakesBackARestoredMessageUnlessItWasEdited() {
        val photo = attachment("photo")
        val refs = listOf(AttachmentRef("photo-remote.png", "image/png"))
        val draft = open()["a"]
        draft.text = "/review "
        draft.attachments += photo
        draft.send(turn("/review", photo).copy(text = "/review "))
        draft.restoreSent()
        assertEquals("/review ", draft.text)
        draft.delivered(refs)
        assertEquals("", draft.text)
        assertEquals(emptyList<PendingAttachment>(), draft.attachments)

        draft.text = "/review the tests"
        draft.delivered(refs)
        assertEquals("/review the tests", draft.text)
    }

    @Test fun aLateConfirmationTakesBackAPlanPromptButNotAFreshCopyOfTheWords() {
        val draft = open()["a"]
        draft.text = "/plan fix it"
        // The wire prompt has no "/plan", so the typed text is what counts.
        draft.send(turn("fix it", attachment("photo")).copy(text = "/plan fix it"))
        draft.restoreSent()
        draft.delivered(emptyList())
        assertEquals("", draft.text)

        draft.text = "fix it"
        draft.send(turn("fix it", attachment("photo")))
        draft.restoreSent()
        draft.text = ""
        draft.text = "fix it\nanother task"
        draft.delivered(emptyList())
        assertEquals("fix it\nanother task", draft.text)
    }

    @Test fun aLateConfirmationLeavesOnlyWhatWasWrittenSince() {
        val photo = attachment("photo")
        val refs = listOfNotNull(photo.toRef())
        for (words in listOf("fix it", "")) {
            val draft = open()["a"]
            draft.text = words
            draft.attachments = listOf(photo)
            draft.send(turn(words, photo))
            draft.text = "next"
            draft.restoreSent()
            draft.delivered(refs)
            assertEquals("next", draft.text)
            assertEquals(emptyList<PendingAttachment>(), draft.attachments)
        }
    }

    @Test fun writerForkTransfersRefusedDraftAndAttachmentsOnce() {
        val store = open()
        val parent = store["a"]
        val photo = attachment("photo")
        val message = turn("수정해줘", photo)
        parent.send(message)
        parent.moveToFork(store["b"])
        assertEquals("", store["b"].text)
        parent.refused("already has an active writer", emptyList(), "retry")
        assertTrue(parent.canFork)
        parent.moveToFork(store["b"])
        parent.moveToFork(store["b"])
        store.stop()
        val next = open()
        assertEquals("", next["a"].text)
        assertTrue(next["a"].attachments.isEmpty())
        assertEquals("수정해줘", next["b"].text)
        assertEquals(listOf(photo), next["b"].attachments)
        assertNull(next["b"].sent)
    }

    @Test fun forkDoesNotResendOrStealAnUnconfirmedQueueAttempt() {
        val store = open()
        val parent = store["preview:codex:1"]
        parent.text = "verify first"
        parent.beginQueue(parent.text) { "cmd" }
        assertFalse(parent.canFork)
        parent.endQueue(unconfirmed = true)
        parent.moveToFork(store["b"])
        assertEquals("", store["b"].text)
        assertEquals("cmd", parent.unconfirmedQueue?.commandId)
        parent.reviewQueue(parent.unconfirmedQueue!!, parent, restore = true)
        parent.moveToFork(store["b"])
        assertEquals("verify first", store["b"].text)
        assertNull(store["b"].sent)
    }

    @Test fun takingOverMovesOnlyPreviewTextAndKeepsExistingDraftFirst() {
        val store = open()
        val preview = "preview:codex:1"
        store[preview].text = "  question"
        store.moveText(preview, "empty")
        assertEquals("", store[preview].text)
        assertEquals("  question", store["empty"].text)

        val sent = turn("on its way", attachment("sent"))
        val draft = store["a"]
        draft.send(sent)
        draft.text = "first"
        draft.attachments += attachment("photo")
        store[preview].text = "second"
        store.moveText(preview, "a")
        assertEquals("", store[preview].text)
        store.stop()

        val next = open()
        assertEquals("", next[preview].text)
        assertEquals("  question", next["empty"].text)
        val target = next["a"]
        assertEquals("first\nsecond", target.text)
        assertEquals(listOf(attachment("photo")), target.attachments)
        assertEquals(sent, target.sent)
        val before = target.toSaved()
        next[preview].text = "  "
        next.moveText(preview, "a")
        assertEquals(before, target.toSaved())
        assertEquals("  ", next[preview].text)
    }

    @Test fun reopeningAQueueingPreviewKeepsOnlyUnsentTextOnTakeover() {
        val store = open()
        for (accepted in listOf(false, true)) {
            val key = "preview:codex:$accepted"
            val live = "chat-$accepted"
            val draft = store[key]
            draft.text = "follow up"
            val id = checkNotNull(draft.beginQueue(draft.text) { "command" })
            assertNull(store[key].beginQueue("another prompt") { "second" })
            store.moveText(key, live)
            assertEquals("", store[live].text)
            store[live].text = "existing"
            if (accepted) draft.queueAccepted("follow up", id)
            draft.endQueue()
            assertEquals("", store[key].text)
            assertEquals(if (accepted) "existing" else "existing\nfollow up", store[live].text)
            assertEquals("next", store[key].beginQueue("new prompt") { "next" })
            draft.endQueue()
        }
    }

    @Test fun aLateConfirmationLeavesTheMovedPreviewText() {
        val store = open()
        val draft = store["a"]
        draft.send(turn("unconfirmed"))
        draft.restoreSent()
        store["preview:codex:1"].text = "next"
        store.moveText("preview:codex:1", "a")
        assertEquals("unconfirmed\nnext", draft.text)
        draft.delivered(emptyList())
        assertEquals("next", draft.text)
    }

    @Test fun retryingAnEditedPromptRestoresTheUnconfirmedStateAfterRestart() {
        for (move in listOf(false, true)) {
            val key = "preview:codex:$move"
            val first = open()
            val draft = first[key]
            draft.text = "same"
            draft.beginQueue("same") { "original" }
            draft.endQueue(unconfirmed = true)
            draft.reviewQueue(checkNotNull(draft.unconfirmedQueue), draft, restore = true)
            first.stop()
            val next = open()
            val edited = next[key]
            assertNull(edited.unconfirmedQueue)
            if (move) edited.moveTextTo(next["target"])
            else {
                assertEquals("original", edited.beginQueue("same") { error("Keep the original id") })
                edited.endQueue(unconfirmed = true)
            }
            next.stop()
            val restored = open()[key]
            assertEquals("original", restored.unconfirmedQueue?.commandId)
            assertFalse(restored.canFork)
        }
    }

    @Test fun aQueuedPromptKeepsItsIdUntilTheMacTookItOrItChanged() {
        var ids = 0
        val newId = { "id-${++ids}" }
        val store = open()
        store["p"].text = "ship it"
        assertEquals("id-1", store["p"].queueId("ship it", newId))
        store.stop()

        val next = open()
        // The app was closed before an answer came, so the Mac may already have it.
        assertEquals("id-1", next["p"].queueId("ship it", newId))
        assertEquals("id-2", next["p"].queueId("ship it now", newId))
        next["p"].text = " ship it now\n"
        next["p"].queueAccepted("ship it now", "id-2")
        assertEquals("", next["p"].text)
        // The same words again are a new message.
        assertEquals("id-3", next["p"].queueId("ship it now", newId))
    }

    @Test fun aDraftWrittenWhileItWasBeingQueuedIsKept() {
        val draft = open()["p"]
        draft.text = "something else"
        draft.queueAccepted("ship it", "id-1")
        assertEquals("something else", draft.text)
    }

    @Test fun aLateAnswerDoesNotForgetTheIdOfANewerPrompt() {
        var ids = 0
        val newId = { "id-${++ids}" }
        val draft = open()["p"]
        draft.text = "first"
        assertEquals("id-1", draft.queueId("first", newId))
        draft.text = "second"
        assertEquals("id-2", draft.queueId("second", newId))
        draft.queueAccepted("first", "id-1")
        assertEquals("second", draft.text)
        // Its own answer was lost, so the retry must go out under the same id.
        assertEquals("id-2", draft.queueId("second", newId))
    }

    @Test fun oldAndUnreadableDraftsAreLeftOutWithoutTheOthers() {
        val store = open()
        store["old"].text = "from last month"
        now += DraftStore.MAX_AGE_MS
        store["new"].text = "today"
        store.stop()
        file.writeText(file.readText().replaceFirst("{", """{"broken":{"sent":{"text":"x","message":{"op":"from_the_future"}}},"""))
        val next = open()
        assertEquals(setOf("new"), next.all.keys)
        file.writeText("not json")
        assertEquals(0, open().all.size)
    }

    @Test fun aNewPairingKeepsOnlyTheChatsItLists() {
        val store = open()
        store["a"].text = "here"
        store["b"].text = "gone"
        store.retain(setOf("a")::contains)
        store.stop()
        assertEquals(setOf("a"), open().all.keys)
    }

    @Test fun aChatIsReopenedForFourHours() {
        val left = 1_800_000_000_000L
        assertFalse(LastScreenRules.isStale(left, left))
        assertFalse(LastScreenRules.isStale(left, left + LastScreenRules.MAX_AGE_MS))
        assertTrue(LastScreenRules.isStale(left, left + LastScreenRules.MAX_AGE_MS + 1))
        assertEquals(4L * 3_600_000, LastScreenRules.MAX_AGE_MS)
        // Saved by a version that did not record the time, or before the clock was set back.
        assertFalse(LastScreenRules.isStale(null, left))
        assertFalse(LastScreenRules.isStale(left, left - 86_400_000))
    }
}
