package com.nocap.mobile

import com.nocap.mobile.core.ConnectionStatus
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteRecentSession
import com.nocap.mobile.ui.ErrorRules
import com.nocap.mobile.ui.MacSessionWatch
import com.nocap.mobile.ui.RuntimeRules
import com.nocap.mobile.ui.RuntimeStatus
import com.nocap.mobile.ui.SessionUi
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamSwitchTest {
    @Test fun standalonePreviewReleasesTheLiveSelectionEvenIfAnOldDrainArrives() {
        val linked = MacSessionWatch(Provider.Codex, "history", "a", "epoch")
        val chat = SessionUi(homeVisible = false, syncedMacKey = linked)
        assertEquals("a", chat.liveThreadId("a"))
        assertEquals(linked, chat.desiredWatch)

        val preview = chat.copy(previewSource = RemoteRecentSession(
            id = "b", provider = "codex", title = "Desktop", resumeId = "b", status = "active",
        ))
        assertNull(preview.liveThreadId("a"))
        assertEquals(MacSessionWatch(Provider.Codex, "b"), preview.desiredWatch)
        assertNull(SessionUi().liveThreadId("a"))
        assertEquals("c", preview.copy(previewSource = null).liveThreadId("c"))
    }

    @Test fun unchangedValidationsKeepIdleChatFreshUntilTheyStop() {
        var synced: Long? = 100L
        fun status(now: Long) = RuntimeRules.status(ConnectionStatus("connected"), synced, now, false, false)
        for (minute in 1..3) {
            val now = 100L + minute * 60_000L
            synced = RuntimeRules.latestSync(synced, now)
            assertEquals(RuntimeStatus.Idle, status(now))
        }
        synced = RuntimeRules.latestSync(synced, 0L)
        assertEquals(RuntimeStatus.Idle, status(180_100L + RuntimeRules.STALE_AFTER_MS - 1))
        assertEquals(RuntimeStatus.Stale, status(180_100L + RuntimeRules.STALE_AFTER_MS))
        assertEquals(310_000L, RuntimeRules.latestSync(310_000L, 180_100L))
    }

    @Test fun onlyReturningOnTheSameKnownNetworkCanReuseTheForegroundRefresh() {
        assertTrue(canReuseForegroundRefresh(false, 42L, 42L))
        assertFalse(canReuseForegroundRefresh(false, 42L, 43L))
        assertFalse(canReuseForegroundRefresh(false, null, null))
        assertFalse(canReuseForegroundRefresh(true, 42L, 42L))
    }

    @Test fun rejectedCommandsShowTheLocalReasonAndOnlyQueuedCommandsSucceed() {
        assertEquals(R.string.error_command_too_large, ErrorRules.submissionErrorRes("command_too_large"))
        assertEquals(R.string.error_command_too_large, ErrorRules.resId("command_too_large"))
        assertEquals(R.string.error_command_queue_full, ErrorRules.submissionErrorRes("command_queue_full"))
        assertEquals(R.string.vm_not_queued, ErrorRules.submissionErrorRes("device_offline"))
        assertEquals(R.string.vm_not_queued, ErrorRules.submissionErrorRes(null))
        assertNull(ErrorRules.submissionErrorRes(""))
    }
}
