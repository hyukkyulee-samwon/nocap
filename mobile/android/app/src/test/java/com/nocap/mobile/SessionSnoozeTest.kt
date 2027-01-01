package com.nocap.mobile

import com.nocap.mobile.ui.SnoozeResult
import com.nocap.mobile.ui.snoozeResult
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SessionSnoozeTest {
    @Test fun disabledAlertsAndStaleRemindersHaveDifferentExplanations() {
        assertEquals(SnoozeResult.Disabled, snoozeResult(409, "session_notifications_disabled", null))
        assertEquals(SnoozeResult.Changed, snoozeResult(409, "snooze_changed", 0L))
        assertNull(snoozeResult(409, "other", 123L))
        assertNull(snoozeResult(200, null, null))
        assertEquals(SnoozeResult.Saved(0L), snoozeResult(200, null, 0L))
        assertEquals(SnoozeResult.Saved(123L), snoozeResult(200, null, 123L))
    }
}
