package com.nocap.mobile

import com.nocap.mobile.ui.NewChatDraft
import com.nocap.mobile.core.ProviderSettings
import com.nocap.mobile.core.CommandAckState
import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.CookOrderProjection
import com.nocap.mobile.core.MobileUiState
import com.nocap.mobile.core.PairingInvite
import com.nocap.mobile.core.PairingRecord
import com.nocap.mobile.core.PairingUriParser
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteQuotas
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.ui.CreateDialogState
import com.nocap.mobile.ui.DrawerRules
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.QuotasUiState
import com.nocap.mobile.ui.SessionUi
import com.nocap.mobile.ui.manualPairingEdit
import com.nocap.mobile.ui.observeRestoredPairing
import com.nocap.mobile.ui.withAlertSwitches
import com.nocap.mobile.ui.withoutPairing
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ConnectionScreensTest {
    @Test fun survivingScreenCanStartACommandAfterTheNewerOneCloses() {
        val screens = OpenScreens()
        val newer = Any()
        var pending = false
        screens.opened(Any(), commandPending = { pending })
        screens.opened(newer, commandPending = { true })
        screens.closed(newer)
        assertFalse(screens.commandPending)

        var elapsed = 0L
        while (true) {
            pending = elapsed < 22_500L
            val delay = backgroundSuspendDelayMs(elapsed, screens.commandPending) ?: break
            check(delay > 0L)
            elapsed += delay
        }
        assertEquals(23_000L, elapsed)
    }

    @Test fun delayedServiceRestoreAttachesOnceAfterTheScreenVaultReadFailed() = runBlocking {
        val session = MutableStateFlow(SessionUi(ready = true, error = "vault"))
        val shared = MutableStateFlow<PairingRecord?>(null)
        var attachments = 0
        val observer = launch(Dispatchers.Unconfined) {
            observeRestoredPairing(shared, session, { true }) {
                attachments++
                session.value = session.value.withPairing(it, "vault")
            }
        }
        val restored = PairingRecord("https://mac.test", "test", "phone", allowWrite = true)
        shared.value = restored
        shared.value = restored.copy(endpoint = "https://alternate.test")
        observer.cancelAndJoin()
        assertEquals(1, attachments)
        val ui = session.value
        assertTrue(ui.ready && ui.paired && !ui.openPairing)
        assertTrue(ui.allowWrite)
        assertNull(ui.error)
        assertEquals("other", ui.copy(error = "other").withPairing(restored, "vault").error)
    }

    @Test fun manualEditKeepsTheFormOpenWhenTheServiceRestoresTheMac() {
        var ui = SessionUi(ready = true, error = "vault")
        var endpoint = ""
        val edit = ui.manualPairingEdit({ ui = ui.copy(openPairing = true) }) { endpoint = it }
        edit("https://ma")
        val restored = PairingRecord("https://mac.test", "test", "phone")
        ui = ui.withPairing(restored, "vault")
        assertTrue(ui.paired && ui.openPairing)
        assertNull(ui.invite)
        assertEquals("https://ma", endpoint)
        assertFalse(ui.canSubmitPairing(restored, PairingInvite(endpoint, "once"), confirmed = false))
    }

    @Test fun restoreWaitsForDraftsAndIgnoresAPairingRetiredWhileWaiting() = runBlocking {
        val session = MutableStateFlow(SessionUi(busy = true))
        val shared = MutableStateFlow<PairingRecord?>(PairingRecord("https://mac.test", "test", "old"))
        var draftsLoaded = false
        val attached = mutableListOf<String>()
        val observer = launch(Dispatchers.Unconfined) {
            observeRestoredPairing(shared, session, { draftsLoaded }) { attached += it.deviceId }
        }
        shared.value = null
        draftsLoaded = true
        session.value = SessionUi(ready = true)
        shared.value = PairingRecord("https://mac.test", "test", "new")
        observer.cancelAndJoin()
        assertEquals(listOf("new"), attached)
    }

    @Test fun unpairingClearsTheOtherScreensSessionAndAccounts() {
        val screens = OpenScreens()
        val newer = Any()
        var session = SessionUi(ready = true, paired = true, allowWrite = true, homeVisible = false)
        var quotas = QuotasUiState(
            quotas = RemoteQuotas(generatedAt = "old"),
            fallbackCookOrder = listOf(CookOrderProjection(1uL, "old", Provider.Codex, "old", "", "", headline = "")),
        )
        screens.opened(Any(), pairingRetired = {
            session = session.withoutPairing()
            quotas = quotas.withoutPairing("30d", null)
        })
        screens.opened(newer, pairingRetired = { error("the initiating screen already reset itself") })
        screens.pairingRetiredBy(newer)
        assertEquals(SessionUi(ready = true), session)
        assertNull(quotas.quotas)
        assertTrue(quotas.fallbackCookOrder.isEmpty())
    }

    @Test fun unpairInvalidatesPendingRepliesBeforeSavingAndBeforeConnecting() {
        val screens = OpenScreens()
        val old = PairingRecord("https://a.test", "test", "old")
        var shared: PairingRecord? = old
        val pending = screens.pairingGuard { shared }
        shared = old.copy(endpoint = "https://alternate.test")
        assertTrue(pending())
        shared = null
        screens.pairingRetiredBy(Any())
        assertFalse(pending())

        // A request made before the service restored the Mac must also stay invalid after logout.
        val initial = screens.pairingGuard { shared }
        shared = old
        assertFalse(initial())
        shared = null
        screens.pairingRetiredBy(Any())
        assertFalse(initial())
        val fresh = screens.pairingGuard { shared }
        assertTrue(fresh())
    }

    @Test fun stoppedScreenCannotRecoverTheOldStudioAfterSkippingTheUnpairedState() {
        val old = PairingRecord("https://a.test", "test", "old")
        val first = SessionUi(ready = true).withPairing(old, null)
        val searches = mapOf(first.pairedDeviceId to "private search")
        val resumed = first.withoutPairing().withPairing(PairingRecord("https://b.test", "new", "other"), null)
        assertNull(searches[resumed.pairedDeviceId])
        val failover = first.withPairing(old.copy(endpoint = "https://alternate.test"), null)
        assertEquals("private search", searches[failover.pairedDeviceId])
    }

    @Test fun replacementKeepsNewChatTextWithoutRestoringTheOldStudioOrGrants() {
        val old = PairingRecord("https://mac.test", "test", "old", allowWrite = true, allowApprovals = true)
        val readOnly = ProviderSettings.Codex(approvalPolicy = "on-request", sandboxMode = "read-only")
        val form = SessionUi(ready = true).withPairing(old, null).copy(openPairing = true)
            .leavingNewChat(NewChatDraft("  local draft\n", null, Provider.Codex, readOnly, "/work", cwdChosen = true, worktree = true))
        val next = form.replacingPairing(null).withPairing(PairingRecord(old.endpoint, "new", "other"), null)
            .copy(openPairing = false)
        assertEquals("other", next.pairedDeviceId)
        assertFalse(next.allowWrite || next.allowApprovals)
        assertEquals("  local draft\n", next.newChatDraft?.prompt)
        assertNull(next.newChatDraft?.attemptId)
        // The text never comes back with wider permissions or another folder than the owner chose for it.
        assertEquals(readOnly, next.newChatDraft?.settings)
        assertEquals(Provider.Codex to "/work", next.newChatDraft?.let { it.provider to it.cwd })
        assertTrue(next.newChatDraft?.cwdChosen == true && next.newChatDraft?.worktree == true)
        assertNull(next.leavingNewChat(NewChatDraft("dismissed", null)).newChatDraft)
        assertNull(next.withoutPairing().newChatDraft)
    }

    @Test fun replacementKeepsTheNewChatRetryWarningUnlessTheMacConfirmedCreation() {
        val form = SessionUi(ready = true, paired = true, openPairing = true).leavingNewChat(NewChatDraft("draft", "attempt"))
        val draft = requireNotNull(form.replacingPairing(null).newChatDraft)
        val restored = CreateDialogState(draft.attemptId, false, null)
        assertFalse(restored.start(false) { error("unconfirmed retry") })
        assertNull(form.replacingPairing(CommandAckState("attempt", true)).newChatDraft)
    }

    @Test fun previewAndBackReleaseOnlyAnUnusedLiveSelection() {
        val screens = OpenScreens()
        val live = Any()
        val other = Any()
        val chat = SessionUi(homeVisible = false)
        val preview = chat.copy(previewSource = RemoteRecentSession(
            id = "archive", provider = "codex", title = "Desktop", resumeId = "archive", status = "active",
        ))
        var second = SessionUi()
        screens.opened(live, needsLiveSelection = { chat.needsLiveSelection })
        screens.opened(other, needsLiveSelection = { second.needsLiveSelection })
        second = preview
        assertTrue(screens.needsLiveSelection)
        second = SessionUi()
        assertTrue(screens.needsLiveSelection)
        screens.closed(other)
        assertTrue(screens.needsLiveSelection)
        screens.closed(live)
        screens.opened(other, needsLiveSelection = { preview.needsLiveSelection })
        assertFalse(screens.needsLiveSelection)
    }

    @Test fun stoppingFromNotificationSurvivesAnUnrelatedAlertEdit() {
        val screens = OpenScreens()
        val newer = Any()
        var keepAlive = true
        screens.opened(Any(), keepAliveChanged = { keepAlive = it })
        screens.opened(newer, keepAliveChanged = { error("closed") })
        screens.closed(newer)
        val stopped = MobileAlertSettings(backgroundKeepAlive = false)
        screens.keepAliveChanged(stopped.backgroundKeepAlive)
        assertFalse(keepAlive)
        val edited = stopped.withAlertSwitches(null, false, null)
        assertFalse(edited.notifyQuotaReset)
        assertFalse(edited.backgroundKeepAlive)
        assertTrue(edited.withAlertSwitches(null, null, true).backgroundKeepAlive)
    }

    @Test fun newLinkInvalidatesThePreviousReplacementConfirmation() {
        val first = PairingInvite("https://a.test", "a")
        val second = PairingInvite("https://b.test", "b")
        val old = PairingRecord("https://mac.test", "test", "phone")
        val shown = SessionUi(ready = true, openPairing = true, invite = first, replacement = first).withPairing(old, null)
        val updated = shown.withInvite(second)
        assertTrue(shown.canSubmitPairing(old, first, confirmed = true))
        assertFalse(updated.canSubmitPairing(old, first, confirmed = true))
        val next = updated.copy(replacement = second)
        assertTrue(next.canSubmitPairing(old, second, confirmed = true))
        assertFalse(next.copy(busy = true).canSubmitPairing(old, second, confirmed = true))
    }

    @Test fun scannerReturningBeforeRecompositionNeedsConfirmationForTheRestoredMac() {
        val form = SessionUi(ready = true)
        val scanned = PairingInvite("https://b.test", "b")
        val restored = PairingRecord("https://a.test", "test", "old")
        assertTrue(form.canSubmitPairing(null, scanned, confirmed = false))
        assertFalse(form.canSubmitPairing(restored, scanned, confirmed = false))
        val attached = form.withPairing(restored, null)
        assertFalse(attached.canSubmitPairing(restored, scanned, confirmed = false))
        val dialog = attached.copy(openPairing = true, replacement = scanned)
        assertFalse(dialog.canSubmitPairing(restored.copy(deviceId = "other"), scanned, confirmed = true))
        assertFalse(dialog.canSubmitPairing(null, scanned, confirmed = true))
        assertTrue(dialog.canSubmitPairing(restored, scanned, confirmed = true))
    }

    @Test fun onlyAnExplicitNewTapCanReopenAnUnusedLink() {
        assertTrue(shouldOpenPairLink("a", null, null, rootTask = 1, lastRootTask = null))
        assertFalse(shouldOpenPairLink("a", "a", null, rootTask = 1, lastRootTask = 1))
        assertTrue(shouldOpenPairLink("a", "a", null, rootTask = 2, lastRootTask = 1))
        assertTrue(shouldOpenPairLink("a", "a", null, rootTask = null, lastRootTask = 1))
        assertFalse(shouldOpenPairLink("a", "b", "a", rootTask = null, lastRootTask = 1))
    }

    @Test fun upgradeSuppressesTheLegacyRootWithoutMarkingAnUnusedLinkRedeemed() {
        val digest = PairingUriParser.digest("nocap://pair?v=1&endpoint=https://mac.test&code=once")
        assertFalse(shouldOpenPairLink(digest, digest, null, rootTask = 2, lastRootTask = -1))
        assertFalse(shouldOpenPairLink(digest, digest, null, rootTask = 2, lastRootTask = null))
        assertTrue(shouldOpenPairLink("fresh", digest, null, rootTask = 2, lastRootTask = -1))
        assertTrue(shouldOpenPairLink(digest, digest, null, rootTask = null, lastRootTask = -1))
        assertTrue(shouldOpenPairLink(digest, digest, null, rootTask = 3, lastRootTask = 2))
    }

    @Test fun scannedAndPastedLinksCarryTheRedeemedDigestEvenAfterDismissal() {
        val link = "nocap://pair?v=1&endpoint=https://mac.test&code=once"
        val consumed = PairingUriParser.digest(link)
        for (input in listOf(link, " $link\n")) {
            val redeemed = SessionUi().submittedHash(PairingUriParser.parse(input))
            assertEquals(consumed, redeemed)
            assertFalse(shouldOpenPairLink(consumed, consumed, redeemed, rootTask = null, lastRootTask = 1))
            assertFalse(shouldOpenPairLink(consumed, consumed, redeemed, rootTask = 2, lastRootTask = 1))
        }
        val shown = SessionUi(invite = PairingUriParser.parse(link))
        assertEquals(consumed, shown.submittedHash(PairingInvite("https://mac.test", "once")))
        assertNull(shown.submittedHash(PairingInvite("https://mac.test", "edited")))
    }

    @Test fun revokedConnectionShowsNoGrantEvenWithSavedPermissions() {
        val session = SessionUi(paired = true, allowWrite = true, allowApprovals = true)
        val revoked = MobileUiState(connection = ConnectionStatus("auth_revoked"))
        assertNull(DrawerRules.grantSummary(session, revoked))
        assertNull(DrawerRules.grantSummary(session, revoked.copy(allowWrite = false, allowApprovals = false)))
        val legacy = MobileUiState(connection = ConnectionStatus("connected"))
        assertEquals(R.string.grant_chat_approvals, DrawerRules.grantSummary(session, legacy))
    }
}
