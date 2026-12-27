package com.nocap.mobile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BackgroundCommandDeferralTest {
    /** Total time until the connection is suspended, for a command acknowledged [ackAfterMs] into the background. */
    private fun suspendedAt(ackAfterMs: Long, graceMs: Long = BACKGROUND_SLEEP_GRACE_MS): Long {
        var elapsed = 0L
        while (true) {
            val wait = backgroundSuspendDelayMs(elapsed, commandPending = elapsed < ackAfterMs, graceMs = graceMs) ?: return elapsed
            check(wait > 0L) { "would spin at $elapsed" }
            elapsed += wait
        }
    }

    @Test fun withoutACommandOnlyTheGracePeriodApplies() {
        assertEquals(BACKGROUND_SLEEP_GRACE_MS, backgroundSuspendDelayMs(0L, commandPending = false))
        assertEquals(5_000L, backgroundSuspendDelayMs(10_000L, commandPending = true))
        assertNull(backgroundSuspendDelayMs(BACKGROUND_SLEEP_GRACE_MS, commandPending = false))
        assertEquals(BACKGROUND_SLEEP_GRACE_MS, suspendedAt(ackAfterMs = 0L))
        assertEquals("acknowledged within the grace period", BACKGROUND_SLEEP_GRACE_MS, suspendedAt(ackAfterMs = 9_000L))
    }

    @Test fun aPendingCommandHoldsTheConnectionUntilItsAcknowledgement() {
        assertEquals(BACKGROUND_COMMAND_RECHECK_MS, backgroundSuspendDelayMs(BACKGROUND_SLEEP_GRACE_MS, commandPending = true))
        assertEquals(23_000L, suspendedAt(ackAfterMs = 22_500L))
    }

    @Test fun theHoldEndsAtSixtySecondsInTotal() {
        assertEquals(300L, backgroundSuspendDelayMs(59_700L, commandPending = true))
        assertNull(backgroundSuspendDelayMs(60_000L, commandPending = true))
        assertEquals(60_000L, suspendedAt(ackAfterMs = Long.MAX_VALUE))
    }

    @Test fun turningKeepAliveOffSkipsTheGracePeriodButNotTheCommand() {
        assertNull(backgroundSuspendDelayMs(0L, commandPending = false, graceMs = 0L))
        assertEquals(3_000L, suspendedAt(ackAfterMs = 2_500L, graceMs = 0L))
        assertEquals(60_000L, suspendedAt(ackAfterMs = Long.MAX_VALUE, graceMs = 0L))
    }

    @Test fun aClosingScreenLeavesTheConnectionToTheOneThatReplacedIt() {
        val screens = OpenScreens()
        val old = Any()
        val new = Any()
        screens.opened(old)
        screens.show(old, true)
        screens.opened(new)
        screens.show(new, true)
        screens.show(old, false)
        assertTrue("the new screen is in front", screens.anyVisible)
        assertFalse("the new screen still uses the connection", screens.closed(old))
        assertTrue(screens.anyVisible)
        screens.show(new, true)
        screens.show(new, false)
        assertFalse("one stop ends any number of starts", screens.anyVisible)
        assertTrue("the last screen", screens.closed(new))
    }
}
