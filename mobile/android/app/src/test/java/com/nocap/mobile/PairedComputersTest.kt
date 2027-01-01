package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.*
import kotlinx.coroutines.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class PairedComputersTest {
    @get:Rule val folder = TemporaryFolder()
    private val a = PairingRecord("https://first.test", "test-alpha", "same", allowWrite = true)
    private val b = PairingRecord("https://second.test", "test-beta", "same", allowApprovals = true,
        profile = "12345678-1111-2222-3333-123456789abc")
    private val thread = HarnessThreadSummary(threadId = "shared-id", provider = Provider.Codex, title = "Test", status = "running",
        settings = Provider.Codex.defaultSettings(), epoch = "epoch", lastSeq = 5uL, updatedAt = "2026-12-01T01:00:00Z")
    private val mac = RemoteRecentSession("recent", "claude", "Local", resumeId = "resume")

    @Test fun legacyPairingRoundTripKeepsComputerCredentialsAndGrantsSeparate() {
        val original = PairedComputers.decode(WireJson.encodeToString(a))
        assertEquals(a, original.active)
        val saved = original.add(b).named(a.profile, "  Home  ")
        val restored = PairedComputers.decode(WireJson.encodeToString(saved))
        assertEquals(b, restored.active)
        assertEquals("second.test", restored.active.computerName)
        val back = restored.select(a.profile)
        assertEquals(a.copy(label = "Home"), back.active)
        assertEquals(b, back.withoutActive()!!.active)
        assertNull(back.withoutActive()!!.withoutActive())
        assertFalse(b.samePairing(a.copy(bearerToken = b.bearerToken)))
        assertFalse(saved.toString().contains(b.bearerToken))
        assertFalse(b.toString().contains(b.bearerToken))
        assertTrue(runCatching { restored.add(b) }.isFailure)
        assertTrue(runCatching { restored.select("bad") }.isFailure)
    }

    @Test fun failoverAndRepairDoNotReplaceInactiveComputers() {
        val pairings = PairedComputers(listOf(b, a))
        val changed = pairings.replacing(b.withEndpoints("https://new.test", emptyList()))
        assertEquals(b.profile, changed.active.profile)
        assertEquals(a, changed.select(a.profile).active)
        assertEquals(b.computerName, changed.active.computerName)
        assertEquals("https://new.test", changed.active.endpoint)
    }

    @Test fun activeSessionsRequireCorrectHostProviderAndEpoch() {
        val state = MobileUiState(threads = listOf(thread), recentSessions = listOf(mac))
        val first = computerIndex(a.profile, state).rows
        assertEquals(2, first.size)
        val live = first.single { it.epoch != null }
        val recent = first.single { it.epoch == null }
        assertEquals(thread, live.liveOn(a.profile, state))
        assertNull(live.liveOn(b.profile, state))
        assertNull(live.liveOn(a.profile, state.copy(threads = listOf(thread.copy(epoch = "new")))))
        assertNull(live.liveOn(a.profile, state.copy(threads = listOf(thread.copy(provider = Provider.Claude)))))
        assertEquals(mac, recent.recentOn(a.profile, state))
        assertNull(recent.recentOn(b.profile, state))
        assertNull(recent.recentOn(a.profile, state.copy(recentSessions = emptyList())))
    }

    @Test fun onlyAuthenticatedMatchingBootstrapIsShown() {
        fun body(id: String) = buildJsonObject {
            putJsonObject("device") { put("device_id", id) }
            put("threads", WireJson.encodeToJsonElement(listOf(thread)))
            put("recent_sessions", WireJson.encodeToJsonElement(listOf(mac, mac.copy(provider = "codex", resumeId = thread.threadId))))
        }
        assertNull(computerBootstrap(b, body("other")))
        assertNull(computerBootstrap(b, JsonObject(emptyMap())))
        val rows = computerBootstrap(b, body(b.deviceId))!!.rows
        assertEquals(2, rows.size)
        assertTrue(rows.all { it.profile == b.profile })
    }

    @Test fun incompleteBootstrapKeepsTheLastKnownIndexExceptForADifferentPairing() {
        val partial = buildJsonObject { putJsonObject("device") { put("device_id", b.deviceId) } }
        assertNull(computerBootstrap(b, partial))
        assertFalse(computerAccessDenied(200, null, b.deviceId, partial.computerDeviceId()))
        assertFalse(computerAccessDenied(200, null))
        assertFalse(computerAccessDenied(200, null, b.deviceId, null))
        assertTrue(computerAccessDenied(200, null, b.deviceId, "other"))
    }

    @Test fun staleCredentialsNeverReuseTheLastIndexOrApprovalScope() {
        assertTrue(computerAccessDenied(401, null))
        assertTrue(computerAccessDenied(403, "forbidden"))
        assertTrue(computerAccessDenied(0, "auth_revoked"))
        assertFalse(computerAccessDenied(503, "timeout"))
        val shown = SessionUi(ready = true, openPairing = true).withPairing(a, null)
        val invite = PairingInvite(b.endpoint, "code")
        assertFalse(shown.copy(replacement = invite).canSubmitPairing(b, invite, true))
        var active = a
        val guard = OpenScreens().pairingGuard { active }
        active = b
        assertFalse(guard())
    }

    @Test fun draftsAndAttachmentsWithSameIdsStayInSeparatePrivateDirectories() {
        val scope = CoroutineScope(Job() + Dispatchers.Unconfined)
        try {
            fun open(record: PairingRecord) = DraftStore(draftPath(folder.root, record.profile), scope)
                .also { runBlocking { it.load() } }
            assertEquals(File(folder.root, "drafts.json"), draftPath(folder.root, a.profile))
            assertNotEquals(attachmentPath(folder.root, a.profile), attachmentPath(folder.root, b.profile))
            assertTrue(runCatching { attachmentPath(folder.root, "../escape") }.isFailure)
            open(a).apply { this["t"].text = "alpha"; flush(5_000) }
            open(b).apply { assertEquals("", this["t"].text); this["t"].text = "beta"; flush(5_000) }
            assertEquals("alpha", open(a)["t"].text)
            assertEquals("beta", open(b)["t"].text)
            open(b).apply { clear(); flush(5_000) }
            assertEquals("alpha", open(a)["t"].text)
            assertEquals("", open(b)["t"].text)
        } finally { scope.cancel() }
    }
}
