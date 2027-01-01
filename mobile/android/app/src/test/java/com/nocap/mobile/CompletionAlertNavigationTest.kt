package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import org.junit.Assert.*
import org.junit.Test

class CompletionAlertNavigationTest {
    private val desktop = WireJson.decodeFromString<MobileAlert>(
        """{"stream_id":"mac","seq":2,"id":"alert","created_at_ms":10,"category":"session_done",
            "provider":"codex","title":"Done","body":"Ready","target":{"kind":"inbox"},"session_id":"native-2"}""",
    )

    @Test fun desktopCompletionUsesExactProviderAndArchiveIdEvenWithRepeatedTitles() {
        val link = requireNotNull(DesktopCompletion.from(desktop))
        val expected = RemoteRecentSession("native-2", "codex", "Same title", resumeId = "cli-4")
        val index = listOf(
            expected.copy(provider = "claude"),
            expected.copy(id = "native-1", resumeId = "native-2"),
            expected,
        )
        assertEquals(expected, link.preview(index))
        val preview = SessionUi(homeVisible = false, previewSource = link.preview(index))
        assertEquals(MacSessionWatch(Provider.Codex, "native-2"), preview.desiredWatch)
        assertFalse(preview.needsLiveSelection)
        assertFalse(MobileAlertRules.notificationText(desktop, korean = true, privacy = false).toString().contains("native-2"))
    }

    @Test fun coldStartFetchesOnlyTheRequestedTranscriptWithoutGuessingACliResumeId() {
        val row = requireNotNull(DesktopCompletion.from(desktop)).preview(emptyList())
        assertEquals(Provider.Codex, row.providerKind)
        assertEquals("native-2", row.id)
        assertFalse(row.cliResumable)
        assertTrue(row.resumeId.isBlank())
    }

    @Test fun oldAlertsAndUnrelatedTargetsNeverTurnIntoDesktopLinks() {
        assertNull(DesktopCompletion.from(desktop.copy(provider = null)))
        for (id in listOf(null, "", " ", "-bad", "/private/path", "..", "a".repeat(129))) {
            assertNull(DesktopCompletion.from(desktop.copy(sessionId = id)))
        }
        for (kind in listOf("thread", "bots", "quotas")) {
            assertNull(DesktopCompletion.from(desktop.copy(target = MobileAlertTarget(kind))))
        }
        assertNull(DesktopCompletion.from(desktop.copy(category = MobileAlertCategory.ApprovalNeeded)))
        assertNull(DesktopCompletion.from(desktop.copy(category = MobileAlertCategory.QuotaReset)))
    }

    @Test fun completionCannotOpenTheSameIdOnAnotherComputerOrRepairedDevice() {
        val record = PairingRecord("https://host", "test", "phone", profile = "mac")
        val session = SessionUi(paired = true, pairedProfile = "mac", pairedDeviceId = "phone")
        assertTrue(session.matchesAlertPairing(record, "mac", "phone"))
        assertFalse(session.matchesAlertPairing(record, "other", "phone"))
        assertFalse(session.matchesAlertPairing(record, "mac", "old-phone"))
        assertFalse(session.matchesAlertPairing(record.copy(profile = "next"), "mac", "phone"))
        assertFalse(session.matchesAlertPairing(record.copy(deviceId = "next"), "mac", "phone"))
        assertFalse(session.matchesAlertPairing(null, "mac", "phone"))
    }

    @Test fun completedThreadLinkKeepsItsEpochAndCannotOpenAReplacement() {
        val link = requireNotNull(ThreadLink.parse("chat", null, null, "original"))
        assertEquals(ThreadLink("chat", threadEpoch = "original"), link)
        val navigation = ApprovalNavigation(link) { error("No approval refresh needed") }
        val thread = HarnessThreadSummary(threadId = "chat", provider = Provider.Codex, title = "Done",
            status = "idle", settings = Provider.Codex.defaultSettings(), epoch = "replacement", lastSeq = 1uL, updatedAt = "now")
        val state = MobileUiState(connection = ConnectionStatus("connected"), threads = listOf(thread))
        var selected: String? = null
        navigation.follow(state, { selected = it }) {}
        assertNull(selected)
        navigation.open(link)
        navigation.follow(state.copy(threads = listOf(thread.copy(epoch = "original"))), { selected = it }) {}
        assertEquals("chat", selected)
    }
}
