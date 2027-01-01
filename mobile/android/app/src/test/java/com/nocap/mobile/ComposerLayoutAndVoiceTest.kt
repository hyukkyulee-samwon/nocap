package com.nocap.mobile

import com.nocap.mobile.core.AttachmentRules
import com.nocap.mobile.core.MobileAlert
import com.nocap.mobile.core.MobileAlertCategory
import com.nocap.mobile.core.MobileAlertTarget
import com.nocap.mobile.core.ModelOption
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.ProviderSettings
import com.nocap.mobile.core.ServiceTierOption
import com.nocap.mobile.core.WsClientMsg
import com.nocap.mobile.core.toWireJson
import com.nocap.mobile.ui.ComposerRules
import com.nocap.mobile.ui.Draft
import com.nocap.mobile.ui.LocalVoiceEnd
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.PendingAttachment
import com.nocap.mobile.ui.RibbonPermissions
import com.nocap.mobile.ui.SavedDraft
import com.nocap.mobile.ui.SettingsRules
import com.nocap.mobile.ui.VoiceLanguage
import com.nocap.mobile.ui.VoiceSendTarget
import com.nocap.mobile.ui.VoiceStopDeadline
import com.nocap.mobile.ui.composerModelFallback
import com.nocap.mobile.ui.ribbonModel
import com.nocap.mobile.ui.selectModel
import java.io.File
import javax.xml.xpath.XPathFactory
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.xml.sax.InputSource

class ComposerLayoutAndVoiceTest {
    @Test fun localDictationRequiresTheOptionalModelAndRespectsEnglishMode() {
        for (language in VoiceLanguage.entries) assertFalse(language.useLocal(modelInstalled = false))
        assertTrue(VoiceLanguage.Auto.useLocal(modelInstalled = true))
        assertTrue(VoiceLanguage.Korean.useLocal(modelInstalled = true))
        assertFalse(VoiceLanguage.English.useLocal(modelInstalled = true))
    }

    @Test fun anIncompleteLocalResultAlwaysStopsForReviewEvenDuringALanguageChange() {
        for (end in LocalVoiceEnd.entries) {
            assertEquals(end, end.resolve(needsReview = false, overTime = false, silent = false))
            assertEquals(LocalVoiceEnd.Review, end.resolve(needsReview = true, overTime = false, silent = false))
            assertEquals(LocalVoiceEnd.Review, end.resolve(needsReview = false, overTime = true, silent = false))
        }
        assertEquals(LocalVoiceEnd.ChangeLanguage, LocalVoiceEnd.ChangeLanguage.resolve(false, false, silent = true))
        assertEquals(LocalVoiceEnd.Review, LocalVoiceEnd.Done.resolve(false, false, silent = true))
    }

    @Test fun voiceRequiresAConfirmedResultForTheSameTargetAndDraftEvenOnExplicitSend() {
        val target = VoiceSendTarget("thread", "epoch", "turn", 1uL, ProviderSettings.Codex(), null, "typed", listOf("file"))
        assertFalse(target.canSend(target, confirmed = true, autoSend = false, explicit = false))
        assertTrue(target.canSend(target, confirmed = true, autoSend = false, explicit = true))
        assertTrue(target.canSend(target, confirmed = true, autoSend = true, explicit = false))
        for (explicit in listOf(false, true)) {
            assertFalse(target.canSend(target, confirmed = false, autoSend = true, explicit = explicit))
            for (changed in listOf(
                target.copy(threadId = "other"), target.copy(epoch = "new"), target.copy(turn = null),
                target.copy(lastCompleted = 2uL), target.copy(settings = ProviderSettings.Claude()),
                target.copy(turnSettings = ProviderSettings.Codex()), target.copy(typed = "restored"),
                target.copy(attachmentIds = emptyList()),
            )) assertFalse(target.canSend(changed, confirmed = true, autoSend = true, explicit = explicit))
        }
    }

    @Test fun microphoneAlwaysOwnsStopDuringDictation() {
        for (running in listOf(false, true)) {
            assertEquals(ComposerRules.Stop.Dictation, ComposerRules.stopTarget(true, false, running))
            assertEquals(ComposerRules.Stop.AudioMemo, ComposerRules.stopTarget(false, true, running))
        }
        assertEquals(ComposerRules.Stop.None, ComposerRules.stopTarget(false, false, false))
        assertEquals(ComposerRules.Stop.Task, ComposerRules.stopTarget(false, false, true))
        val dictating = ComposerRules.stopTarget(true, false, true)
        val dock = ComposerRules.dock(208f, 1f, editing = true, stop = dictating == ComposerRules.Stop.Task, send = true)
        assertEquals(96, dock.trailingDp)
        assertFalse(dock.split)
    }

    @Test fun fastSpeechCompletionCannotTurnADoubleTapIntoInterruptOrRestart() {
        val guard = ComposerRules.VoiceStopGuard()
        assertTrue(guard.ready(0))
        assertTrue(guard.finish(1000))
        assertFalse(guard.finish(1000))
        assertFalse(guard.ready(1150))
        assertFalse(guard.ready(1449))
        assertTrue(guard.ready(1450))
        assertTrue(guard.finish(1450))
        assertFalse(guard.ready(1650))
    }


    @Test fun earlyPartialLeavesTimeForTheCorrectedFinal() {
        val done = 10_000L
        val deadline = VoiceStopDeadline(done, hasPartial = false)
        assertFalse(deadline.extend(done + 40))
        assertEquals(done + 450, deadline.atMs)
        assertTrue(done + 250 < deadline.atMs)
        assertTrue(deadline.extend(done + 400))
        assertEquals(done + 540, deadline.atMs)
        assertFalse(deadline.extend(done + 500))
        assertEquals(done + 540, deadline.atMs)
    }

    @Test fun aPartialAlreadyPresentAtDoneStillGetsItsFullGracePeriod() {
        val deadline = VoiceStopDeadline(0L, hasPartial = true)
        assertFalse(deadline.extend(40L))
        assertEquals(260L, deadline.atMs)
        assertTrue(deadline.extend(200L))
        assertEquals(340L, deadline.atMs)
    }

    @Test fun aReadyFileKeepsTheWholeDraftOutOfTextOnlySteering() {
        val file = PendingAttachment("id", "notes.txt", "text/plain", 20L, "file", "/notes", "remote", uploading = false)
        val draft = Draft(SavedDraft("notes", listOf(file))) { error("Draft changed") }
        fun enabled(steering: Boolean) = ComposerRules.canSubmitMessage(draft.text, draft.attachments, steering)
        assertTrue(enabled(false))
        val steering = ComposerRules.canSteer(Provider.Codex, "running", "turn", supportsSteer = true)
        assertTrue(steering)
        assertFalse(enabled(steering))
        assertTrue(ComposerRules.canSubmitMessage(draft.text, emptyList(), steering))
        assertEquals("notes", draft.text)
        assertEquals(listOf(file), draft.attachments)
        assertTrue(enabled(false))
        assertFalse(ComposerRules.canSubmitMessage(draft.text, listOf(file.copy(uploading = true)), steering = false))
    }

    @Test fun waitingForTheTurnOnlyHelpsWhenEveryFileIsReady() {
        val ready = PendingAttachment("id", "notes.txt", "text/plain", 20L, "file", "/notes", "remote", uploading = false)
        val permissions = RibbonPermissions(true, ProviderSettings.Codex())
        fun hint(files: List<PendingAttachment>) = ComposerRules.showSteerAttachmentsHint("", files, permissions, "thread", null)
        assertTrue(hint(listOf(ready)))
        assertFalse(hint(emptyList()))
        assertFalse(hint(List(AttachmentRules.MAX_ATTACHMENTS + 1) { ready }))
        val uploading = ready.copy(localId = "other", remoteId = null, uploading = true)
        assertFalse(hint(listOf(ready, uploading)))
        for (size in listOf(0L, AttachmentRules.MAX_UPLOAD_BYTES + 1)) {
            val rejected = uploading.copy(size = size, uploading = false, retryable = false,
                error = checkNotNull(AttachmentRules.sizeProblem(size)))
            assertFalse(hint(listOf(ready, rejected)))
        }
    }

    @Test fun waitingForTheTurnCannotGrantPermissionsOrMakeCommandsAcceptFiles() {
        val files = listOf(PendingAttachment("id", "notes.txt", "text/plain", 20L, "file", "/notes", "remote", uploading = false))
        fun hint(settings: ProviderSettings, approvals: Boolean = false, text: String = "notes") =
            ComposerRules.showSteerAttachmentsHint(text, files, RibbonPermissions(approvals, settings), "thread", null)
        val codex = ProviderSettings.Codex(approvalPolicy = "never")
        assertTrue(hint(codex, approvals = true))
        assertFalse(hint(codex))
        assertTrue(hint(codex.copy(approvalPolicy = "untrusted")))
        assertFalse(hint(codex.copy(apiCreditAccountId = "account"), approvals = true))
        assertFalse(hint(ProviderSettings.Claude(permissionMode = "auto")))
        assertFalse(hint(ProviderSettings.Antigravity(mode = "accept-edits")))
        assertFalse(hint(codex, approvals = true, text = "  /status"))
    }

    @Test fun waitingCannotMakeAnOversizedMessageFitWithItsFiles() {
        val file = PendingAttachment("id", "notes.txt", "text/plain", 20L, "file", "/notes", "remote", uploading = false)
        val permissions = RibbonPermissions(true, ProviderSettings.Codex())
        val turn = WsClientMsg.SendTurn("0".repeat(36), "thread", "", attachments = listOf(checkNotNull(file.toRef())))
        val room = 61_440 - turn.toWireJson().toByteArray().size
        val fits = "가".repeat(room / 3) + "a".repeat(room % 3)
        fun hint(text: String) = ComposerRules.showSteerAttachmentsHint(text, listOf(file), permissions, "thread", null)
        assertTrue(hint(fits))
        assertFalse(hint(fits + "a"))
    }

    @Test fun koreanHintsUseTheSettingNamesAndAttachmentLabelShownInTheComposer() {
        val xpath = XPathFactory.newInstance().newXPath()
        fun label(name: String) = File("src/main/res/values-ko/strings.xml").inputStream().use {
            xpath.evaluate("/resources/string[@name='$name']", InputSource(it))
        }
        val hint = label("composer_codex_permissions")
        assertTrue("${label("setting_sandbox")}를 ‘${label("value_read_only")}’" in hint)
        assertTrue("${label("setting_approval")}을 ‘${label("value_untrusted")}’" in hint)
        assertTrue("첨부 파일" in label("side_review_draft"))
    }

    @Test fun koreanPrivateAlertsIdentifyTheLimitAndTheTaskToReview() {
        val quota = MobileAlert("stream", 1uL, "id", 0L, MobileAlertCategory.QuotaReset,
            title = "", body = "", target = MobileAlertTarget("quotas"))
        val bot = quota.copy(category = MobileAlertCategory.ApprovalNeeded, target = MobileAlertTarget("bots"))
        fun text(alert: MobileAlert) = MobileAlertRules.notificationText(alert, korean = true, privacy = true)
        assertEquals("사용 한도 알림", text(quota).first)
        assertEquals("봇 작업 검토 요청" to "앱에서 봇 실행 결과를 확인하세요.", text(bot))
    }

    @Test fun resettingAnAppliedCodexModelUsesTheDefaultButResumingKeepsTheRunningModel() {
        val models = listOf(
            ModelOption("a", "Model A", supportedEfforts = listOf("high")),
            ModelOption("b", "Model B", supportedEfforts = listOf("low"), isDefault = true),
        )
        val applied = ProviderSettings.Codex(model = "a", effort = "high")
        val reset = applied.copy(model = null)
        val fallback = composerModelFallback(applied, "a", models)
        val option = checkNotNull(ribbonModel(reset, models, fallback))
        assertEquals("Model B", option.displayName)
        assertEquals("low", SettingsRules.effectiveEffort(reset.effort, option.supportedEfforts, option.defaultEffort))
        assertNull(composerModelFallback(applied, "a", models.take(1)))
        assertEquals("a", ribbonModel(reset.copy(effort = "low"), models, composerModelFallback(reset, "a", models))?.id)
    }

    @Test fun defaultValidatesTheOutgoingTierAgainstTheInheritedModel() {
        val inherited = ProviderSettings.Codex()
        val priority = ServiceTierOption("priority", "Priority")
        val flex = ServiceTierOption("flex", "Flex")
        for ((a, b) in listOf(flex to priority, priority to flex)) {
            val models = listOf(
                ModelOption("a", "A", serviceTiers = listOf(a)),
                ModelOption("b", "B", serviceTiers = listOf(b), isDefault = true),
            )
            val fallback = composerModelFallback(inherited, "a", models)
            val edited = inherited.selectModel("b", models, fallback).copy(serviceTier = b.id)
            assertEquals("a", ribbonModel(edited, models, fallback, id = null)?.id)
            val reset = edited.selectModel(null, models, fallback)
            assertEquals("a", ribbonModel(reset, models, fallback)?.id)
            val wire = WsClientMsg.SendTurn("cmd", "thread", "notes", reset).toWireJson()
            val settings = Json.parseToJsonElement(wire).jsonObject.getValue("settings").jsonObject
            assertFalse("model" in settings)
            assertFalse("service_tier" in settings)
            assertNull(edited.selectModel(null, models.drop(1), fallback).serviceTier)
            assertEquals(a.id, reset.copy(serviceTier = a.id).selectModel(null, models, fallback).serviceTier)
            assertEquals(b.id, edited.selectModel(null, models, composerModelFallback(edited, "b", models)).serviceTier)
        }
    }

    @Test fun emptyEditorCollapsesAndTypingPreservesTheActionTargets() {
        val ultra = 384f - 32
        val collapsed = ComposerRules.dock(ultra, 1f, editing = false, stop = false, send = true)
        assertTrue(collapsed.inline)
        assertEquals(96, collapsed.trailingDp)
        val typing = ComposerRules.dock(ultra, 1f, editing = true, stop = false, send = true)
        assertFalse(typing.inline)
        assertEquals(48, typing.toolbarDp)
        assertFalse(ComposerRules.dock(ultra, 1.6f, false, false, true).inline)
    }

    @Test fun expandedPreviewReservesAnEditableLineAndEveryAction() {
        val body = 640f - 24 - 320 - 56 - 2 - 34 - 20
        val dock = ComposerRules.dock(320f, 1f, editing = true, stop = true, send = true)
        assertTrue(dock.previewHeight(body) >= 28f)
        assertTrue(body - dock.previewHeight(body) - dock.toolbarDp >= 48)
        assertEquals(0f, dock.previewHeight(70f))
    }

    @Test fun stopAndSteerFitTogetherEvenInSplitScreen() {
        for (width in listOf(152, 180, 204, 239, 240, 280, 352)) {
            val dock = ComposerRules.dock(width.toFloat(), 1f, editing = false, stop = true, send = true)
            assertEquals(144, dock.trailingDp)
            assertEquals(width < 240, dock.split)
            assertTrue(dock.trailingDp + (if (dock.split) 0 else 96) <= width)
            if (dock.inline) assertTrue(width - dock.trailingDp - 96 >= 112)
        }
    }

    @Test fun writeOnlyCodexWaitsForCommittedPermissionsAndKeepsTheDraft() {
        val unattended = ProviderSettings.Codex(approvalPolicy = "never", sandboxMode = "danger-full-access")
        val attended = unattended.copy(approvalPolicy = "untrusted", sandboxMode = "read-only")
        val draft = Draft(SavedDraft("notes", restoredSettings = attended)) { error("Draft changed") }
        for (applied in listOf(unattended, attended.copy(approvalPolicy = "never"), attended.copy(sandboxMode = "danger-full-access"))) {
            val writer = RibbonPermissions(false, applied)
            assertTrue(writer.sandboxes(emptyList()).isEmpty())
            assertTrue(writer.policies(emptyList()).isEmpty())
            assertTrue(writer.sandboxes(listOf("read-only", "workspace-write")).isEmpty())
            assertTrue(writer.policies(listOf("on-request", "untrusted")).isEmpty())
            for (steering in listOf(false, true)) {
                assertFalse(ComposerRules.canSubmitMessage(draft.text, draft.attachments, steering, writer.requiresMacChange))
            }
            assertFalse(RibbonPermissions(true, applied).requiresMacChange)
        }
        assertEquals("notes", draft.text)
        assertEquals(attended, draft.toSaved().restoredSettings)
        val updated = RibbonPermissions(false, attended)
        assertTrue(ComposerRules.canSubmitMessage(draft.text, draft.attachments, false, updated.requiresMacChange))
        assertEquals(listOf("read-only"), updated.sandboxes(emptyList()))
        assertEquals(listOf("untrusted"), updated.policies(emptyList()))
        assertFalse(RibbonPermissions(false, null).requiresMacChange)
    }

    @Test fun writeOnlyPickersOfferOnlyRetainedValuesAndFullAccessKeepsTheCatalog() {
        val modes = listOf("default", "manual", "acceptEdits", "plan", "auto", "dontAsk", "bypassPermissions")
        val sandboxes = listOf("read-only", "workspace-write", "danger-full-access")
        val policies = listOf("untrusted", "on-request", "never")
        val writer = RibbonPermissions(allowApprovals = false, applied = null)
        assertEquals(listOf("default", "plan"), writer.modes(modes))
        assertEquals(listOf("read-only", "workspace-write"), writer.sandboxes(sandboxes))
        assertEquals(listOf("untrusted", "on-request"), writer.policies(policies))
        for (mode in writer.modes(modes)) {
            val settings = ProviderSettings.Claude(permissionMode = mode)
            assertEquals(settings, SettingsRules.forApprovalScope(settings, false))
        }
        val full = RibbonPermissions(allowApprovals = true, applied = null)
        assertEquals(modes, full.modes(modes))
        assertEquals(sandboxes, full.sandboxes(sandboxes))
        assertEquals(policies, full.policies(policies))
    }

    @Test fun writeOnlyPickersCannotLoosenAnAlreadyAppliedRestriction() {
        val plan = RibbonPermissions(false, ProviderSettings.Claude(permissionMode = "plan"))
        assertEquals(listOf("plan"), plan.modes(listOf("acceptEdits", "default", "plan")))
        val codex = RibbonPermissions(false, ProviderSettings.Codex(approvalPolicy = "untrusted", sandboxMode = "read-only"))
        assertEquals(listOf("read-only"), codex.sandboxes(listOf("workspace-write", "read-only")))
        assertEquals(listOf("untrusted"), codex.policies(listOf("on-request", "untrusted")))
    }
}
