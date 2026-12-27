package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.CreateDialogState
import com.nocap.mobile.ui.CreateNavigation
import com.nocap.mobile.ui.Draft
import com.nocap.mobile.ui.SavedDraft
import com.nocap.mobile.ui.SentDraft
import com.nocap.mobile.ui.SentTurnRules
import com.nocap.mobile.ui.TrackedCommand
import com.nocap.mobile.ui.WorkspaceRules
import com.nocap.mobile.ui.pendingCreate
import com.nocap.mobile.ui.queueErrorRes
import java.time.Instant
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SendRetryTest {
    private val original = ProviderSettings.Codex(model = "A", effort = "low", sandboxMode = "workspace-write")
    private val chosen = original.copy(model = "B", effort = "high", sandboxMode = "read-only")
    private val thread = HarnessThreadSummary(
        threadId = "live", nativeResumeId = "native", provider = Provider.Codex, title = "", status = "idle",
        settings = original, epoch = "e", lastSeq = 1uL, updatedAt = "2026-12-25T00:00:00Z",
    )
    private val recent = RemoteRecentSession("row", "codex", "", "/a", updatedAt = thread.updatedAt, resumeId = "native")

    private fun draft() = Draft(SavedDraft()) {}
    private fun reopen(draft: Draft) = Draft(WireJson.decodeFromString<SavedDraft>(WireJson.encodeToString(draft.toSaved()))) {}

    @Test fun missingTurnRestoresTheOverrideAndRetriesWithTheSameWireCommand() {
        val first = WsClientMsg.SendTurn("send", thread.threadId, "message", chosen)
        val draft = draft()
        draft.send(SentDraft(first.prompt, first), original)
        assertEquals(chosen, draft.nextTurnSettings(original, true))
        val snapshot = ThreadSnapshot(thread, items = emptyList(), epoch = thread.epoch, seq = thread.lastSeq)
        val state = MobileUiState(connection = ConnectionStatus("connected"), threads = listOf(thread), activeSnapshot = snapshot)
        val current = checkNotNull(SentTurnRules.currentSnapshot(state, first.threadId))
        assertFalse(SentTurnRules.wasDelivered(current.items, first.prompt, first.attachments, 1L))
        val restored = reopen(draft)
        restored.restoreSent()
        val settings = restored.nextTurnSettings(current.thread.settings, true)
        assertEquals(chosen, settings ?: current.thread.settings)
        val prior = TrackedCommand(first.commandId, first, uncertain = true)
        fun retry(id: String) = WsClientMsg.SendTurn(id, thread.threadId, restored.text, settings)
        assertEquals(first.toWireJson(), retry(prior.retryId(::retry) ?: "new").toWireJson())
        assertNull(prior.retryId { retry(it).copy(settings = original) })
        restored.delivered(emptyList())
        assertNull(restored.nextTurnSettings(original, true))
        assertEquals("", restored.text)
    }

    @Test fun refusalKeepsReadOnlyAndHonorsNewerEditsAndCurrentPermissions() {
        val draft = draft()
        val selected = chosen.copy(approvalPolicy = "never")
        val first = WsClientMsg.SendTurn("send", thread.threadId, "message", selected)
        draft.send(SentDraft(first.prompt, first), original)
        draft.refused("turn_active", emptyList(), "")
        val retry = reopen(draft)
        val settings = checkNotNull(retry.nextTurnSettings(original, true))
        assertEquals(selected, settings)
        assertEquals(selected.copy(approvalPolicy = null), retry.nextTurnSettings(original, false))
        val newer = chosen.copy(model = "C")
        assertEquals(newer, retry.nextTurnSettings(original, true, newer))
        retry.send(SentDraft(retry.text, first.copy(commandId = "retry", settings = newer)))
        retry.delivered(emptyList())
        assertNull(retry.nextTurnSettings(original, true))
    }

    @Test fun editingARefusedDraftReplacesFullAccessOnDisk() {
        val full = chosen.copy(sandboxMode = "danger-full-access")
        val turn = WsClientMsg.SendTurn("send", thread.threadId, "/status", full)
        var changed = false
        val draft = Draft(SavedDraft()) { changed = true }
        draft.send(SentDraft(turn.prompt, turn), chosen)
        draft.refused("slash_attachments_unsupported", emptyList(), "")
        draft.text = "Review the tests"
        assertEquals(full, reopen(draft).nextTurnSettings(chosen, true))
        changed = false
        draft.replaceTurnSettings(chosen, chosen)
        assertTrue(changed)
        val saved = reopen(draft)
        assertEquals("Review the tests", saved.text)
        assertEquals(chosen, saved.nextTurnSettings(chosen, true))
        val current = original.copy(model = "C")
        val edited = current.copy(sandboxMode = "read-only")
        saved.replaceTurnSettings(edited, current)
        assertEquals(edited, reopen(saved).nextTurnSettings(current, true))
    }

    @Test fun aLateReplySettlesOnlyTheOriginalSettings() {
        val turn = WsClientMsg.SendTurn("id", thread.threadId, "first", original.copy(sandboxMode = "danger-full-access"))
        for (accepted in listOf(true, false)) {
            val draft = draft()
            draft.send(SentDraft(turn.prompt, turn), original)
            draft.replaceTurnSettings(chosen, original)
            draft.restoreSent()
            draft.text += "\nnotes"
            val restored = reopen(draft)
            val prior = checkNotNull(restored.resumeCommand("lost"))
            assertEquals(turn, prior.message)
            assertEquals(chosen, restored.nextTurnSettings(original, true))
            if (accepted) restored.delivered(emptyList()) else restored.refused("turn_active", emptyList(), "")
            assertEquals(if (accepted) "notes" else "first\nnotes", restored.text)
            assertEquals(chosen, reopen(restored).nextTurnSettings(original, true))
        }
    }

    @Test fun restoredSendKeepsItsIdentityAndDeliveryEvidenceThroughProcessDeath() {
        val turn = WsClientMsg.SendTurn("send", thread.threadId, "follow up", chosen)
        val draft = draft()
        val time = System.currentTimeMillis()
        draft.send(SentDraft(turn.prompt, turn, sentAtMs = time, knownItemIds = setOf("old")), original)
        assertTrue(checkNotNull(reopen(draft).resumeCommand("lost")).awaitingSnapshot)
        draft.restoreSent()
        draft.text += "\nnew notes"
        val retry = reopen(draft)
        val command = checkNotNull(retry.resumeCommand("lost"))
        assertFalse(command.awaitingSnapshot)
        assertEquals(time, command.sentAtMs)
        assertEquals("send", command.retryId { turn.copy(commandId = it, settings = retry.nextTurnSettings(original, true)) })
        assertNull(command.retryId { turn.copy(commandId = it, prompt = retry.text) })
        assertNull(command.retryId { turn.copy(commandId = it, settings = original) })
        fun delivered(id: String) = SentTurnRules.wasDelivered(listOf(message(id)), turn.prompt, turn.attachments,
            command.sentAtMs, command.knownItemIds)
        assertFalse(delivered("old"))
        assertTrue(delivered("late"))
        retry.delivered(emptyList())
        assertEquals("new notes", retry.text)
        assertNull(retry.nextTurnSettings(original, true))
        assertNull(reopen(retry).resumeCommand("lost"))

        draft.text = ""
        draft.text = turn.prompt
        val retyped = reopen(draft)
        retyped.delivered(emptyList())
        assertEquals(turn.prompt, retyped.text)
        draft.refused("turn_active", emptyList(), "")
        assertNull(reopen(draft).resumeCommand("lost"))
    }

    @Test fun switchingCliDropsIncompatibleEditsAndRecoveredSettingsButKeepsText() {
        val switched = thread.copy(provider = Provider.Antigravity, settings = ProviderSettings.Antigravity(mode = "plan"))
        val draft = draft()
        val turn = WsClientMsg.SendTurn("send", thread.threadId, "notes", chosen)
        fun next(source: Draft, edited: ProviderSettings?) = turn.copy(
            settings = source.nextTurnSettings(switched.settings, true, edited, original))
        assertNull(next(draft, chosen).settings)
        draft.send(SentDraft(turn.prompt, turn), original)
        assertNull(next(draft, null).settings)
        draft.restoreSent()
        val restored = reopen(draft)
        assertNull(next(restored, null).settings)
        assertEquals("notes", restored.text)
        restored.refused("settings_provider_mismatch", emptyList(), "")
        assertNull(next(restored, null).settings)
        val edited = ProviderSettings.Antigravity(model = "new", mode = "plan")
        assertEquals(edited, restored.nextTurnSettings(switched.settings, true, edited))
    }

    @Test fun pendingAndRestoredEditsUseTheLatestMacPermissionsForBothPairingScopes() {
        val before = original.copy(approvalPolicy = "on-request")
        val latest = before.copy(model = "new", sandboxMode = "read-only", approvalPolicy = "untrusted")
        for (selected in listOf(before.copy(effort = "high"), before.copy(model = "B"),
            before.copy(effort = "high", sandboxMode = "danger-full-access", approvalPolicy = "never"))) {
            val draft = draft()
            val turn = WsClientMsg.SendTurn("id", thread.threadId, "test", selected)
            val expected = latest.copy(model = if (selected.model == before.model) latest.model else selected.model, effort = selected.effort)
            for (approvals in listOf(true, false)) {
                val settings = draft.nextTurnSettings(latest, approvals, selected, before)
                assertEquals(turn.copy(settings = expected).toWireJson(), turn.copy(settings = settings).toWireJson())
            }
            draft.send(SentDraft(turn.prompt, turn), before)
            draft.restoreSent()
            val restored = reopen(draft)
            for (approvals in listOf(true, false)) assertEquals(expected, restored.nextTurnSettings(latest, approvals))
            restored.refused("turn_active", emptyList(), "")
            assertEquals(expected, reopen(restored).nextTurnSettings(latest, true))
        }
        val strict = latest.copy(effort = "high")
        assertEquals(strict, draft().nextTurnSettings(latest, false, strict.copy(sandboxMode = "workspace-write", approvalPolicy = "on-request")))
        val legacy = Draft(SavedDraft("notes", restoredSettings = chosen.copy(approvalPolicy = "never"))) {}
        assertEquals(chosen.copy(approvalPolicy = "untrusted"), legacy.nextTurnSettings(latest, true))
        assertEquals(chosen.copy(approvalPolicy = "on-request"), legacy.nextTurnSettings(before, true))
    }

    @Test fun restoredCreateReusesOnlyTheSameDialogsUnchangedRequest() {
        val first = WsClientMsg.CreateThread("create", Provider.Codex, "/a", createWorktree = true,
            settings = chosen, initialPrompt = "message")
        val saved = first.toWireJson()
        val prior = checkNotNull(pendingCreate("create", saved))
        val id = prior.retryId { first.copy(commandId = it) }
        assertEquals(saved, first.copy(commandId = id ?: "new").toWireJson())
        assertNull(prior.retryId { first.copy(commandId = it, initialPrompt = "edited") })
        assertNull(prior.retryId { first.copy(commandId = it, createWorktree = false) })
        assertNull(pendingCreate("other", saved))
        assertNull(pendingCreate(null, saved))
        assertNull(pendingCreate("create", null))
    }

    @Test fun aNewlyListedWorkspaceCannotReplaceTheSubmittedBlankFolder() {
        val first = WsClientMsg.CreateThread("id", Provider.Codex, initialPrompt = "message")
        val prior = checkNotNull(pendingCreate("id", first.toWireJson()))
        val offered = WorkspaceRules.merge(emptyList(), listOf(thread.copy(cwd = "/nocap-workspace")), emptyList())
        assertTrue(CreateDialogState(null, false, null).suggestFolder)
        val form = CreateDialogState("id", false, CommandAckState("id", false, "unconfirmed"), uncertain = true)
        assertTrue(form.editable)
        val folder = if (form.suggestFolder) offered.first().path else first.cwd
        fun retry(id: String) = first.copy(commandId = id, cwd = folder)
        assertEquals(first.toWireJson(), retry(prior.retryId(::retry) ?: "new").toWireJson())
        assertNull(prior.retryId { retry(it).copy(cwd = "/other") })
    }

    @Test fun anOutstandingCreateRequiresConfirmationEvenWithTheOriginalId() {
        val first = WsClientMsg.CreateThread("id", Provider.Codex, initialPrompt = "message")
        val prior = checkNotNull(pendingCreate(first.commandId, first.toWireJson()))
        val lost = CommandAckState("id", false, "unconfirmed")
        // Neither a restored form nor an in-memory timeout can prove the Mac still has its receipt.
        for (form in listOf(CreateDialogState(prior.id, false, null), CreateDialogState(prior.id, false, lost, uncertain = true))) {
            val submitted = mutableListOf<String?>()
            assertFalse(form.start(false) { submitted.add(it) })
            assertTrue(submitted.isEmpty())
            assertTrue(form.start(true) { submitted.add(it) })
            assertEquals(listOf(prior.id), submitted)
        }
        assertFalse(CreateDialogState(null, false, null).needsConfirmation)
        assertFalse(CreateDialogState("id", false, lost.copy(error = "workspace_required")).needsConfirmation)
        assertFalse(CreateDialogState("id", false, CommandAckState("id", true)).editable)
    }

    @Test fun refusedCreationReleasesTheSuggestionAndLeavesNoRetryAfterRestoration() {
        val offered = listOf(RecentWorkspace("/claude", "Claude", "claude"))
        for (error in listOf("not_a_git_repo", "cwd_not_found")) {
            val ack = CommandAckState("id", false, error)
            val refused = CreateDialogState("id", false, ack)
            assertEquals(ack, refused.result)
            assertNull(refused.pendingId)
            val restored = CreateDialogState(refused.pendingId, false, null)
            for (form in listOf(refused, restored)) {
                assertEquals("/claude", form.folder("/codex", false, offered))
                assertEquals("/mine", form.folder("/mine", true, offered))
                assertFalse(form.needsConfirmation)
                assertTrue(form.start(false) { assertNull(it) })
            }
            val unrelated = CreateDialogState("other", false, ack)
            assertTrue(unrelated.needsConfirmation)
            assertEquals("/codex", unrelated.folder("/codex", false, offered))
        }
    }

    @Test fun providerRoundTripKeepsTheSubmittedFolderAndIdentityAcrossRefreshes() {
        for (cwd in listOf("/fixed", "/suggested", null)) {
            val first = WsClientMsg.CreateThread("id", Provider.Codex, cwd,
                settings = Provider.Codex.defaultSettings(), initialPrompt = "message")
            val form = CreateDialogState(first.commandId, false, null)
            var folder = cwd.orEmpty()
            for (provider in listOf(Provider.Claude, Provider.Codex)) {
                val refreshed = WorkspaceRules.merge(emptyList(), listOf(thread.copy(provider = provider, cwd = "/new")), emptyList())
                folder = form.folder(folder, cwd == "/fixed", WorkspaceRules.forProvider(refreshed, provider))
                assertTrue(form.start(true) { attemptId ->
                    val prior = checkNotNull(pendingCreate(attemptId, first.toWireJson()))
                    val id = prior.retryId { first.copy(commandId = it, provider = provider, settings = provider.defaultSettings(),
                        cwd = folder.takeIf { it.isNotBlank() }) }
                    if (provider == Provider.Claude) assertNull(id) else assertEquals(first.commandId, id)
                })
            }
        }
    }

    private fun message(id: String) = ChatItem(id, role = "user", kind = "message", text = "follow up", timestamp = Instant.now().toString())

    @Test fun lostQueueResponseWaitsForHistoryAndNeverOffersDeliveredText() {
        val source = draft().apply { text = " follow up " }
        val target = draft().apply { text = "existing" }
        val older = message("older")
        source.beginQueue("follow up", listOf(older)) { "queue" }
        source.moveTextTo(target)
        source.endQueue(unconfirmed = true)
        val preview = reopen(source)
        preview.reconcileQueue(listOf(older))
        preview.moveTextTo(target)
        assertEquals("existing", target.text)
        assertEquals("queue", preview.beginQueue("follow up") { "different" })
        preview.endQueue() // A refusal on retry does not settle the earlier request.
        preview.reconcileQueue(listOf(older, message("delivered")))
        preview.moveTextTo(target)
        assertEquals("existing", target.text)
        assertEquals("", preview.text)
        assertEquals("different", preview.queueId("follow up", { "different" }))
    }

    @Test fun earlierIdenticalWordsAndNewEditsDoNotDiscardUnsentText() {
        val source = draft().apply { text = "follow up" }
        val old = message("old")
        source.beginQueue(source.text, listOf(old)) { "queue" }
        source.endQueue(unconfirmed = true)
        val target = draft()
        val edited = reopen(source).apply { text = "new draft" }
        source.reconcileQueue(listOf(message("old-with-new-id")))
        source.moveTextTo(target)
        assertEquals("", target.text)
        assertEquals("follow up", source.text)
        edited.reconcileQueue(listOf(old, message("delivered")))
        edited.moveTextTo(target)
        assertEquals("new draft", target.text)
    }

    @Test fun delayedQueueVisibilityKeepsTheAttemptSeparateUntilConfirmation() {
        val preview = draft().apply { text = "follow up" }
        val target = draft().apply { text = "other" }
        preview.beginQueue(preview.text, emptyList()) { "queue" }
        preview.endQueue(unconfirmed = true)
        preview.text += "\nnotes"
        val restored = reopen(preview)
        val replies = listOf(message("assistant").copy(role = "assistant"))
        repeat(2) {
            restored.reconcileQueue(replies)
            restored.moveTextTo(target)
        }
        val attempt = checkNotNull(restored.unconfirmedQueue)
        assertEquals("queue", attempt.commandId)
        assertEquals("other", target.text)
        assertEquals("follow up\nnotes", restored.text)
        restored.reconcileQueue(replies + message("late"))
        restored.moveTextTo(target)
        restored.reviewQueue(attempt, target, restore = true) // An obsolete review cannot put the prompt back.
        assertEquals("other\nfollow up\nnotes", target.text)
        assertNull(restored.unconfirmedQueue)
        assertEquals("", restored.text)
    }

    @Test fun missingPreviewAndLegacyQueuesRequireAnExplicitDecisionEvenWithIdenticalHistory() {
        val preview = draft().apply { text = "follow up" }
        preview.beginQueue(preview.text, null) { "queue" }
        preview.endQueue(unconfirmed = true)
        val legacy = WireJson.decodeFromString<SavedDraft>(
            """{"text":"follow up","queued":{"prompt":"follow up","commandId":"queue"}}""")
        for (source in listOf(reopen(preview), Draft(legacy) {})) {
            val target = draft().apply { text = "existing" }
            source.reconcileQueue(listOf(message("reconstructed")))
            source.moveTextTo(target)
            assertEquals("existing", target.text)
            assertEquals("follow up", source.text)
            val attempt = checkNotNull(source.unconfirmedQueue)
            assertEquals("queue", attempt.commandId)
            source.text = ""
            val reopened = reopen(source)
            assertFalse(reopened.toSaved().isEmpty)
            repeat(2) { reopened.reviewQueue(attempt, target, restore = true) }
            assertEquals("existing\nfollow up", target.text)
            assertNull(reopened.unconfirmedQueue)

            val other = draft().apply { text = "existing" }
            source.text = "follow up\nlater"
            source.reviewQueue(attempt, other, restore = false)
            assertEquals("existing\nfollow up\nlater", other.text)
            assertNull(source.unconfirmedQueue)
        }
    }

    @Test fun confirmingALegacyQueueNeverStripsSharedWordsFromANewerDraft() {
        val legacy = WireJson.decodeFromString<SavedDraft>(
            """{"text":"Review the tests before merging","queued":{"prompt":"Review","commandId":"q"}}""")
        for (text in listOf(legacy.text, "  Review\nthe tests", "Review\tthe logs", " Review ")) {
            val preview = Draft(legacy.copy(text = text)) {}
            preview.reviewQueue(checkNotNull(preview.unconfirmedQueue), preview, restore = false)
            assertNull(preview.unconfirmedQueue)
            assertEquals(if (text.trim() == "Review") "" else text, reopen(preview).text)
        }
    }

    @Test fun aRejectedQueueRetryShowsTheErrorAndCanReturnToEditingWithoutSending() {
        val log = "a".repeat(16_385)
        val legacy = WireJson.decodeFromString<SavedDraft>(
            """{"text":"$log","queued":{"prompt":"$log","commandId":"q"}}""")
        val preview = Draft(legacy) {}
        assertEquals("q", preview.beginQueue(log) { error("Retry changed the command ID") })
        preview.endQueue(unconfirmed = false)
        assertEquals(R.string.error_command_too_large, queueErrorRes("prompt_too_long", unconfirmed = false))
        assertEquals(R.string.error_cli_missing, queueErrorRes("codex_not_installed", unconfirmed = false))
        assertEquals(R.string.error_forbidden, queueErrorRes("write access required", unconfirmed = false))
        assertNull(queueErrorRes("queue_timed_out", unconfirmed = true))
        preview.reviewQueue(checkNotNull(preview.unconfirmedQueue), preview, restore = true)
        val editor = reopen(preview)
        assertNull(editor.unconfirmedQueue)
        assertFalse(editor.queueing)
        assertEquals(log, editor.text)
        editor.text = editor.text.take(100)
        assertEquals("shorter", editor.beginQueue(editor.text) { "shorter" })
    }

    @Test fun editingAnUnconfirmedQueueKeepsItsIdForTheSameTextOnly() {
        fun edited(text: String = "follow up") = draft().also {
            it.text = "follow up"
            it.beginQueue(it.text, emptyList()) { "queue" }
            it.endQueue(unconfirmed = true)
            it.text = text
            it.reviewQueue(checkNotNull(it.unconfirmedQueue), it, restore = true)
        }
        for (editor in listOf(edited(), reopen(edited()))) {
            assertNull(editor.unconfirmedQueue)
            assertEquals("queue", editor.beginQueue(editor.text) { error("The same text needs its old ID") })
            editor.endQueue(unconfirmed = true)
            assertEquals("queue", editor.unconfirmedQueue?.commandId)
        }
        // What replaced the old message stays as it is and is a message of its own.
        val other = edited("short question")
        assertEquals("short question", other.text)
        assertEquals("new", other.beginQueue(other.text) { "new" })
        assertEquals("follow up", edited("").text)

        val delivered = edited()
        delivered.reconcileQueue(listOf(message("late")))
        assertEquals("", delivered.text)
        assertNull(delivered.openQueue)

        // In a live chat the same text still needs the owner's answer, a changed one moves on.
        val live = draft()
        val same = edited()
        same.moveTextTo(live)
        assertEquals("", live.text)
        assertEquals("queue", same.unconfirmedQueue?.commandId)
        edited("changed").moveTextTo(live)
        assertEquals("changed", live.text)
    }

    @Test fun alreadyOpenWaitsForTheMatchingProviderAndResumeIdOnce() {
        val ack = CommandAckState("resume", false, "thread_already_open")
        fun waiting() = CreateNavigation().apply {
            commandId = ack.commandId
            assertTrue(consume(ack, recent, 100L))
            assertNull(takeLive(emptyList(), 101L))
        }
        val nav = waiting()
        assertNull(nav.takeLive(listOf(thread.copy(provider = Provider.Claude), thread.copy(nativeResumeId = "other")), 102L))
        assertEquals(recent to "live", nav.takeLive(listOf(thread), 103L))
        assertNull(nav.takeLive(listOf(thread), 104L))
        for (next in listOf(null, "another")) {
            val cancelled = waiting()
            cancelled.commandId = next
            assertNull(cancelled.takeLive(listOf(thread), 103L))
        }
        assertNull(waiting().takeLive(listOf(thread), 20_000L))
    }

    @Test fun onlyDismissingTheMatchingRefusalCancelsTheDelayedResume() {
        val ack = CommandAckState("resume", false, "thread_already_open")
        fun waiting() = CreateNavigation().apply {
            commandId = ack.commandId
            assertTrue(consume(ack, recent, 100L))
        }
        val dismissed = waiting()
        dismissed.dismiss(ack.error, ack)
        assertNull(dismissed.takeLive(listOf(thread), 101L))

        val pending = waiting()
        pending.dismiss("offline", ack)
        pending.dismiss(ack.error, ack.copy(commandId = "other"))
        val preview = draft().apply { text = "notes" }
        val live = draft()
        val opened = (1..2).mapNotNull { pending.takeLive(listOf(thread), 101L) }
        assertEquals(listOf(recent to "live"), opened)
        opened.forEach { preview.moveTextTo(live) }
        assertEquals("notes", live.text)
        assertEquals("", preview.text)
    }

    @Test fun providerRecencySurvivesTheMacDeduplicatingSharedPaths() {
        val sessions = listOf(
            recent.copy(id = "claude", provider = "claude", resumeId = "c", updatedAt = "2026-12-26T00:00:00Z"),
            recent,
            recent.copy(id = "older", resumeId = "b", cwd = "/b", updatedAt = "2026-12-24T00:00:00Z"),
        )
        val mac = listOf(RecentWorkspace("/a", "A", "claude"), RecentWorkspace("/b", "B", "codex"))
        val merged = WorkspaceRules.merge(mac, emptyList(), sessions)
        val offered = WorkspaceRules.forProvider(merged, Provider.Codex)
        assertEquals(listOf("/a", "/b"), offered.map { it.path })
        assertEquals("/a", WsClientMsg.CreateThread("id", Provider.Codex, offered.first().path).cwd)
        val live = thread.copy(cwd = "/b/", updatedAt = "2026-12-26T00:00:00Z")
        val newer = WorkspaceRules.merge(mac, listOf(live), sessions)
        assertEquals("/b", WorkspaceRules.forProvider(newer, Provider.Codex).first().path)
    }

    @Test fun aCliSwitchHidesTheCodexSessionButKeepsItsFolderInMacOrder() {
        val mac = listOf("/a", "/b", "/c").map { RecentWorkspace(it, provider = "codex") }
        val switched = thread.copy(provider = Provider.Claude, cwd = "/a", settings = Provider.Claude.defaultSettings())
        val merged = WorkspaceRules.merge(mac, listOf(switched), listOf(recent.copy(cwd = "/b")))
        assertEquals(mac.map { it.path }, WorkspaceRules.forProvider(merged, Provider.Codex).map { it.path })
    }
}
