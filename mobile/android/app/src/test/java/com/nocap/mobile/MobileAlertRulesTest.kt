package com.nocap.mobile

import com.nocap.mobile.core.AlertCursor
import com.nocap.mobile.core.MobileAlert
import com.nocap.mobile.core.MobileAlertCategory
import com.nocap.mobile.core.MobileAlertTarget
import com.nocap.mobile.ui.AlertPrefsState
import com.nocap.mobile.ui.BatterySettingAction
import com.nocap.mobile.ui.MobileAlertRules
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.resolveBatterySettingAction
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MobileAlertRulesTest {
    private val now = 10_000_000L
    private val settings = MobileAlertSettings()
    private val paired = AlertPrefsState("mac", 10uL, emptyList())

    @Test fun ongoingNotificationReflectsConnectionStatusInBothLanguages() {
        fun check(status: String, ko: String, en: String) {
            assertEquals(ko, MobileAlertRules.ongoingText(status, korean = true))
            assertEquals(en, MobileAlertRules.ongoingText(status, korean = false))
        }
        check("connected", "Mac 연결됨 · 알림 수신 중", "Connected to Mac · Listening for alerts")
        for (status in listOf("connecting", "reconnecting")) {
            check(status, "Mac 재연결 중...", "Reconnecting to Mac...")
        }
        check("repair_required", "Mac 주소 변경됨 · 탭하여 재연결", "Mac address changed · Tap to re-pair")
        for (status in listOf("error", "disconnected", "unknown")) {
            check(status, "Mac 연결 끊김 · 탭하여 확인", "Disconnected from Mac · Tap to check")
        }
    }

    @Test fun repairAlertPostsOnlyOnEntryAndRearmsWhenTheStatusChanges() {
        val statuses = listOf("connecting", "repair_required", "repair_required", "repair_required",
            "connecting", "connected", "reconnecting", "repair_required", "repair_required")
        assertEquals(listOf(true, false, false, false, false, false, true, false),
            statuses.zipWithNext(MobileAlertRules::enteredRepair))
    }

    @Test fun remindersClearOnlyOnEntryIntoAuthRevoked() {
        val statuses = listOf("connected", "repair_required", "update_required", "disconnected",
            "auth_revoked", "auth_revoked", "connected", "auth_revoked")
        assertEquals(listOf(false, false, false, true, false, false, true),
            statuses.zipWithNext(MobileAlertRules::enteredAuthRevoked))
    }

    private fun alert(
        seq: Int,
        category: MobileAlertCategory = MobileAlertCategory.SessionDone,
        stream: String = "mac",
    ) = MobileAlert(
        streamId = stream,
        seq = seq.toULong(),
        id = "$stream/$seq",
        createdAtMs = now,
        category = category,
        title = "Alert $seq",
        body = "",
        target = when (category) {
            MobileAlertCategory.SessionDone -> MobileAlertTarget("thread", "thread", "epoch")
            MobileAlertCategory.ApprovalNeeded -> MobileAlertTarget("thread", "thread", "epoch", "approval")
            MobileAlertCategory.QuotaReset -> MobileAlertTarget("quotas")
        },
    )

    @Test fun chatAndInboxAlertsUseThePhoneLanguageAndKeepBotAndQuotaDetails() {
        val text = MobileAlertRules::alertText
        for (kind in listOf("thread", "inbox")) {
            val done = alert(11).copy(target = MobileAlertTarget(kind))
            val approval = done.copy(category = MobileAlertCategory.ApprovalNeeded)
            assertEquals("작업 완료" to "응답이 완료되었습니다.", text(done, true))
            assertEquals("Task finished" to "The reply is ready.", text(done, false))
            assertEquals("승인 요청" to "승인할 요청이 있습니다.", text(approval, true))
            assertEquals("Approval needed" to "A request is waiting for your approval.", text(approval, false))
        }
        val bot = alert(12, MobileAlertCategory.ApprovalNeeded).copy(target = MobileAlertTarget("bots"), body = "Review changes")
        val quota = alert(13, MobileAlertCategory.QuotaReset).copy(body = "Weekly reset · 70% → 100%")
        val switched = quota.copy(title = "OpenAI Codex · 0%", body = "Account switched\nCodex is still restarting in the background.")
        for (detail in listOf(bot, quota, switched, quota.copy(target = MobileAlertTarget("inbox")))) {
            for (korean in listOf(true, false)) {
                assertEquals(detail.title to detail.body, text(detail, korean))
            }
        }
    }

    @Test fun firstEnrollmentSeedsHeadAndTenRecentIdsWithoutPosting() {
        val history = (1..10).map { alert(it) }
        val (state, posted) = MobileAlertRules.evaluate(
            AlertPrefsState(), AlertCursor("mac", 15uL), history, settings, now, null,
        )
        assertEquals(AlertPrefsState("mac", 15uL, history.map { it.id }), state)
        assertTrue(posted.isEmpty())
    }

    @Test fun networkHandoffDeliversBothAlertsInOrderOnlyOnce() {
        val history = listOf(alert(12), alert(10), alert(11))
        val head = AlertCursor("mac", 11uL)
        val (state, posted) = MobileAlertRules.evaluate(paired, head, history, settings, now, null)
        assertEquals(listOf(alert(11), alert(12)), posted)
        assertEquals(12uL, state.committedSeq)
        val (again, duplicates) = MobileAlertRules.evaluate(state, head, history, settings, now, null)
        assertEquals(state, again)
        assertTrue(duplicates.isEmpty())
    }

    @Test fun openThreadSuppressesOnlyItsCompletionAndMinimizingDoesNotReplayIt() {
        val completion = alert(11)
        val quota = alert(12, MobileAlertCategory.QuotaReset)
        val approval = alert(13, MobileAlertCategory.ApprovalNeeded)
        val otherEpoch = alert(14).copy(target = completion.target.copy(threadEpoch = "new-epoch"))
        val history = listOf(completion, quota, approval, otherEpoch)
        val (state, posted) = MobileAlertRules.evaluate(paired, null, history, settings, now, "epoch:thread")
        assertEquals(listOf(quota, approval, otherEpoch), posted)
        assertEquals(14uL, state.committedSeq)
        assertEquals(history.map { it.id }, state.seenIds)
        assertTrue(MobileAlertRules.evaluate(state, null, history, settings, now, null).second.isEmpty())
    }

    @Test fun rotationFromHeadOrHistorySeedsNewStreamWithoutReplaying() {
        val old = paired.copy(seenIds = listOf("old"))
        val history = listOf(alert(2, stream = "new"), alert(1, stream = "new"))
        for (head in listOf(null, AlertCursor("new", 1uL))) {
            val (state, posted) = MobileAlertRules.evaluate(old, head, history, settings, now, null)
            assertEquals(AlertPrefsState("new", 2uL, history.map { it.id }), state)
            assertTrue(posted.isEmpty())
            val next = alert(3, stream = "new")
            assertEquals(listOf(next), MobileAlertRules.evaluate(state, head, history + next, settings, now, null).second)
        }
        val (headOnly, posted) = MobileAlertRules.evaluate(old, AlertCursor("new", 0uL), emptyList(), settings, now, null)
        assertEquals(AlertPrefsState("new", 0uL, emptyList()), headOnly)
        assertTrue(posted.isEmpty())
    }

    @Test fun staleAndRepeatedIdsAreConsumedIncludingDuplicatesWithinOneBatch() {
        val stale = alert(11).copy(createdAtMs = now - 101)
        val fresh = alert(12).copy(createdAtMs = now - 100)
        val history = listOf(stale, fresh, alert(13).copy(id = fresh.id), alert(14).copy(id = "earlier"))
        val (state, posted) = MobileAlertRules.evaluate(
            paired.copy(seenIds = listOf("earlier")), AlertCursor("mac", 18uL), history, settings, now, null, 100,
        )
        assertEquals(listOf(fresh), posted)
        assertEquals(AlertPrefsState("mac", 18uL, listOf("earlier", stale.id, fresh.id), "10;11-14"), state)
    }

    @Test fun categoryPreferencesMuteApprovalsWithSessionsAndLeaveQuotasIndependent() {
        val history = listOf(alert(11), alert(12, MobileAlertCategory.ApprovalNeeded), alert(13, MobileAlertCategory.QuotaReset))
        val (state, quotas) = MobileAlertRules.evaluate(paired, null, history, settings.copy(notifySessionDone = false), now, null)
        assertEquals(listOf(history.last()), quotas)
        assertEquals(13uL, state.committedSeq)
        assertEquals(history.dropLast(1), MobileAlertRules.evaluate(
            paired, null, history, settings.copy(notifyQuotaReset = false, backgroundKeepAlive = false), now, null,
        ).second)
    }

    @Test fun defaultAlertSettingsUseBatterySaverMode() {
        assertEquals(false, MobileAlertSettings().backgroundKeepAlive)
    }

    @Test fun backgroundDispositionRespectsForegroundKeepAliveManualAndDeviceState() {
        assertEquals(
            BackgroundDisposition.KeepAlive,
            resolveBackgroundDisposition(foreground = true, keepAlive = false, manualDisconnect = false, hasDevice = true),
        )
        assertEquals(
            BackgroundDisposition.KeepAlive,
            resolveBackgroundDisposition(foreground = false, keepAlive = true, manualDisconnect = false, hasDevice = true),
        )
        assertEquals(
            BackgroundDisposition.ScheduleSleep,
            resolveBackgroundDisposition(foreground = false, keepAlive = false, manualDisconnect = false, hasDevice = true),
        )
        assertEquals(
            BackgroundDisposition.AlreadyManualDisconnect,
            resolveBackgroundDisposition(foreground = false, keepAlive = false, manualDisconnect = true, hasDevice = true),
        )
        assertEquals(
            BackgroundDisposition.NoDevice,
            resolveBackgroundDisposition(foreground = false, keepAlive = false, manualDisconnect = false, hasDevice = false),
        )
    }

    @Test fun deferConnectInBackgroundOnlyWhenKeepAliveIsOff() {
        assertEquals(false, shouldDeferConnectInBackground(foreground = true, keepAlive = false))
        assertEquals(false, shouldDeferConnectInBackground(foreground = true, keepAlive = true))
        assertEquals(false, shouldDeferConnectInBackground(foreground = false, keepAlive = true))
        assertEquals(true, shouldDeferConnectInBackground(foreground = false, keepAlive = false))
    }

    @Test fun terminalStatusesArePreservedAndNeverScheduledForBackgroundSleep() {
        assertEquals(true, isTerminalConnectionStatus("auth_revoked"))
        assertEquals(true, isTerminalConnectionStatus("update_required"))
        assertEquals(true, isTerminalConnectionStatus("repair_required"))
        assertEquals(false, isTerminalConnectionStatus("connected"))
        assertEquals(false, isTerminalConnectionStatus("disconnected"))
        assertEquals(
            BackgroundDisposition.TerminalStatus,
            resolveBackgroundDisposition(
                foreground = false,
                keepAlive = false,
                manualDisconnect = false,
                hasDevice = true,
                terminalStatus = true,
            ),
        )
        assertEquals(
            BackgroundDisposition.TerminalStatus,
            resolveBackgroundDisposition(
                foreground = false,
                keepAlive = true,
                manualDisconnect = false,
                hasDevice = true,
                terminalStatus = true,
            ),
        )
    }

    @Test fun remembersLast64IdsAtEnrollmentAndLast128AfterCatchUp() {
        val history = (1..70).map { alert(it) }
        val (seed, initial) = MobileAlertRules.evaluate(AlertPrefsState(), null, history, settings, now, null)
        assertEquals(history.takeLast(64).map { it.id }, seed.seenIds)
        assertTrue(initial.isEmpty())
        val next = (71..200).map { alert(it) }
        val (state, posted) = MobileAlertRules.evaluate(seed, null, next, settings, now, null)
        assertEquals(next, posted)
        assertEquals(next.takeLast(128).map { it.id }, state.seenIds)
    }

    @Test fun suppressesDuplicateCallbacksDuringUnparkDialWindow() {
        assertTrue(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "connecting", 101L, 101L))
        assertTrue(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "disconnected", 101L, 101L))
        assertTrue(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "connecting", null, 101L))
        assertTrue(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "connecting", 101L, null))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "connecting", 101L, 202L))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "disconnected", 101L, 202L))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "connected", 101L, 101L))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(100L, 2_100L, "reconnecting", 101L, 101L))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(2_100L, 2_100L, "connecting", 101L, 101L))
        assertFalse(shouldSuppressNetworkCallbackAfterUnpark(2_500L, 2_100L, "disconnected", 101L, 101L))
    }

    @Test fun resolvesBatterySettingActionForAllCombinations() {
        assertEquals(BatterySettingAction.None, resolveBatterySettingAction(backgroundKeepAlive = false, ignoringBatteryOptimizations = false))
        assertEquals(BatterySettingAction.RecommendOptimized, resolveBatterySettingAction(backgroundKeepAlive = false, ignoringBatteryOptimizations = true))
        assertEquals(BatterySettingAction.RecommendUnrestricted, resolveBatterySettingAction(backgroundKeepAlive = true, ignoringBatteryOptimizations = false))
        assertEquals(BatterySettingAction.None, resolveBatterySettingAction(backgroundKeepAlive = true, ignoringBatteryOptimizations = true))
    }
}
