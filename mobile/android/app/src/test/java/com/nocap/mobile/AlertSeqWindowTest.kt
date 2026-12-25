package com.nocap.mobile

import com.nocap.mobile.core.AlertCursor
import com.nocap.mobile.core.MobileAlert
import com.nocap.mobile.core.MobileAlertCategory
import com.nocap.mobile.core.MobileAlertTarget
import com.nocap.mobile.ui.AlertPrefsState
import com.nocap.mobile.ui.AlertSeqWindow
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.MobileAlertSettings
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AlertSeqWindowTest {
    private val now = 10_000_000L

    private fun alert(seq: Int, target: MobileAlertTarget = MobileAlertTarget("quotas")) = MobileAlert(
        streamId = "mac", seq = seq.toULong(), id = "mac/$seq", createdAtMs = now,
        category = MobileAlertCategory.QuotaReset, title = "Alert $seq", body = "", target = target,
    )

    private fun evaluate(state: AlertPrefsState, head: Int?, vararg seqs: Int) = MobileAlertRules.evaluate(
        state, head?.let { AlertCursor("mac", it.toULong()) }, seqs.map { alert(it) }, MobileAlertSettings(), now, null,
    )

    @Test fun lateEarlierAlertIsStillDeliveredAndNeitherIsReplayed() {
        val saved = AlertPrefsState("mac", 100uL)
        // The socket brings 102 first, and the head already counts 101.
        val (afterSocket, first) = evaluate(saved, 102, 102)
        assertEquals(listOf(alert(102)), first)
        assertEquals(102uL, afterSocket.committedSeq)
        val (afterBootstrap, second) = evaluate(afterSocket, 102, 101, 102)
        assertEquals(listOf(alert(101)), second)
        val (again, replayed) = evaluate(afterBootstrap, 102, 101, 102)
        assertTrue(replayed.isEmpty())
        assertEquals(afterBootstrap, again)
        assertEquals("100;101-102", again.seqWindow)
    }

    @Test fun headRunningAheadOfItsAlertsDoesNotLoseThem() {
        val (state, none) = evaluate(AlertPrefsState("mac", 100uL), 103)
        assertTrue(none.isEmpty())
        assertEquals(103uL, state.committedSeq)
        assertEquals(listOf(alert(101), alert(103)), evaluate(state, 103, 103, 101).second)
    }

    @Test fun olderCursorBecomesTheFloor() {
        val legacy = AlertPrefsState("mac", 100uL, seqWindow = null)
        assertEquals(AlertSeqWindow.startingAt(100uL), legacy.window)
        assertEquals(listOf(alert(101)), evaluate(legacy, 101, 99, 100, 101).second)
        assertEquals(AlertSeqWindow.startingAt(100uL), legacy.copy(seqWindow = "damaged").window)
    }

    @Test fun floorTrailsTheNewestAndBoundsTheMemory() {
        val full = AlertSeqWindow.startingAt(0uL).plus((1uL..256uL).toList())
        assertEquals(0uL, full.floor)
        assertEquals(256, full.seen.size)
        val moved = full.plus(listOf(300uL))
        assertEquals(44uL, moved.floor)
        assertFalse(moved.isNew(44uL))
        assertFalse(moved.isNew(45uL))
        assertTrue(moved.isNew(257uL))
        assertFalse(moved.isNew(300uL))
        assertTrue(moved.seen.size <= AlertSeqWindow.CAPACITY)
        val jumped = moved.plus(listOf(10_000uL))
        assertEquals(9_744uL, jumped.floor)
        assertEquals(setOf(10_000uL), jumped.seen)
        assertEquals("the floor never moves back", jumped, jumped.plus(listOf(301uL)))
    }

    @Test fun encodingRoundTrips() {
        for (window in listOf(
            AlertSeqWindow.startingAt(0uL),
            AlertSeqWindow.startingAt(ULong.MAX_VALUE),
            AlertSeqWindow.startingAt(100uL).plus(listOf(102uL)),
            AlertSeqWindow.startingAt(100uL).plus(listOf(105uL, 101uL, 102uL, 107uL, 103uL)),
            AlertSeqWindow.startingAt(7uL).plus((8uL..600uL step 2).toList()),
        )) assertEquals(window, AlertSeqWindow.decode(window.encode()))
        assertEquals("100;101-103,105,107",
            AlertSeqWindow.startingAt(100uL).plus(listOf(105uL, 101uL, 102uL, 107uL, 103uL)).encode())
    }

    @Test fun unreadableEncodingsAreRejected() {
        for (raw in listOf(null, "", "100", "x;1", "100;", "1;2;3", "1;a", "1;5-2", "1;2-3-4", "1;2-99999999999", "1;,", "-1;2")) {
            if (raw == "100;") assertEquals(AlertSeqWindow.startingAt(100uL), AlertSeqWindow.decode(raw))
            else assertNull("$raw", AlertSeqWindow.decode(raw))
        }
    }

    @Test fun needsYouNotificationsAreFoundAgainByDecision() {
        val decision = alert(5, MobileAlertTarget("bots", botId = "bot", needsYouId = "ny-1"))
        val sameDecision = decision.copy(seq = 6uL)
        assertEquals("needs_you/ny-1", MobileAlertRules.notificationTag(decision))
        assertEquals(MobileAlertRules.notificationTag(decision), MobileAlertRules.notificationTag(sameDecision))
        assertEquals("alert/mac/5", MobileAlertRules.notificationTag(alert(5, MobileAlertTarget("bots", botId = "bot"))))
        assertEquals("alert/mac/5", MobileAlertRules.notificationTag(alert(5)))

        assertEquals(MobileAlertRules.tapRequestCode(decision), MobileAlertRules.tapRequestCode(decision.copy(title = "x")))
        assertNotEquals(MobileAlertRules.tapRequestCode(decision), MobileAlertRules.tapRequestCode(sameDecision))
        assertNotEquals(MobileAlertRules.tapRequestCode(decision),
            MobileAlertRules.tapRequestCode(decision.copy(target = decision.target.copy(needsYouId = "ny-2"))))
    }

    @Test fun onlyResolvedDecisionsPostedBeforeTheRequestAreRetracted() {
        val active = listOf("needs_you/done" to 50L, "needs_you/pending" to 50L, "needs_you/newer" to 150L,
            "alert/mac/5" to 50L, null to 50L)
        assertEquals(listOf("needs_you/done"), MobileAlertRules.resolvedNeedsYouTags(active, setOf("pending"), asOfMs = 100L))
        assertTrue(MobileAlertRules.resolvedNeedsYouTags(active, setOf("pending", "done"), asOfMs = 100L).isEmpty())
    }
}
