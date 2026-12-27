package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.QuotasFormatting
import com.nocap.mobile.ui.QuotasUiState
import com.nocap.mobile.ui.chartBreakEven
import com.nocap.mobile.ui.isRecovery
import com.nocap.mobile.ui.nextEligible
import com.nocap.mobile.ui.nextQuotaCheckMs
import com.nocap.mobile.ui.overviewOrder
import com.nocap.mobile.ui.quotaRefreshDue
import com.nocap.mobile.ui.quotaTicks
import com.nocap.mobile.ui.quotas.*
import com.nocap.mobile.ui.timelineWithWindows
import java.time.Instant
import java.time.LocalDate
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class QuotaRulesRegressionTest {
    private val now = Instant.parse("2030-01-01T18:00:00Z")
    private val weekly = RemoteQuotaWindow("seven_day", "Weekly", 50.0, resetsAt = "2030-01-02T10:00:00Z")
    private val account = RemoteAccountCard("a", Provider.Codex, "Codex", "A", tierLabel = "Pro", windows = listOf(weekly))

    private fun channel(ui: QuotasUiState) = buildStableQuotaChannels(
        ui, ui.overviewOrder(), listOf(account.id to account.provider),
        ui.quotas?.accounts.orEmpty().associateBy { it.id }, emptySet(), now,
    ).single()

    @Test fun bothIdlePoolsHaveDistinctActionsAndClaudeStartsOnlyItsOwnTimer() {
        val gemini = RemoteQuotaWindow("agy-0-1-gemini-5h", "Gemini Session (5h)", 100.0)
        val claude = RemoteQuotaWindow("agy-1-1-3p-5h", "Claude (3P) Session (5h)", 100.0)
        val windows = listOf(
            gemini, weekly.copy(id = "gemini-weekly", label = "Gemini Weekly", remainingPercent = 5.0),
            claude, weekly.copy(id = "3p-weekly", label = "Claude Weekly"),
        )
        val rec = RemoteBurnRecommendation(1, "a", Provider.Antigravity, "Antigravity", "A", "Pro",
            sessionRemaining = 100.0, weeklyRemaining = 50.0)
        for (order in listOf(windows, windows.reversed())) {
            val card = account.copy(provider = rec.provider, windows = order,
                startableWindowIds = order.filter(::isPrimary5hWindow).map { it.id })
            val session = requireNotNull(primaryWindows(card, rec, now).first)
            assertEquals(claude.id, session.id)
            val calls = mutableListOf<Pair<String, String>>()
            val actions = card.start5hActions { id, window -> calls.add(id to window) }
            assertEquals(2, actions.size)
            val action = actions.single { it.label == card.start5hLabel(session.id) }
            assertTrue(action.label.contains("Claude"))
            action.onClick()
            assertEquals(listOf(card.id to claude.id), calls)
            assertNull(card.copy(startableWindowIds = listOf(gemini.id)).start5hLabel(claude.id))
            assertNull(card.copy(session5hMode = "weekly_only").start5hLabel(claude.id))
        }
    }

    @Test fun forfeitedWeeklyQuotaExpiresWithoutRecoveringAtEitherTime() {
        val cutoff = RemoteTimelineEvent("wk", "weekly_reset", "2030-01-01T23:59:59Z",
            nominalAt = "2030-01-02T11:00:00+01:00", accountId = account.id, title = "Paid weekly quota ends",
            policyTag = "forfeit_on_cancel")
        val quotas = RemoteQuotas(now.toString(), accounts = listOf(account.copy(autoRenew = false, renewalDaysLeft = 0)),
            timeline = listOf(cutoff))
        val events = timelineWithWindows(quotas)
        assertEquals(cutoff.copy(kind = "weekly_expiry"), events.single())
        assertEquals(0, events.count { it.isRecovery() })

        val reset = cutoff.copy(at = requireNotNull(weekly.resetsAt), nominalAt = null, policyTag = null)
        val final = cutoff.copy(id = "last", kind = "final_cycle", at = "2030-01-03T23:59:59Z")
        val normal = timelineWithWindows(quotas.copy(timeline = listOf(reset, final)))
        assertEquals(listOf(reset, final), normal)
        assertEquals(1, normal.count { it.isRecovery() })
    }

    @Test fun deadlinesMergePaidLossAtCutoffAndKeepEarlierRefillsAndCreditsInEitherOrder() {
        val cutoff = Instant.parse("2030-01-01T23:59:00Z")
        val end = RemoteTimelineEvent("end", "subscription_end", "2030-01-02T08:59:00+09:00",
            accountId = account.id, title = "Subscription ends", valueUsd = 30.0,
            policyTag = "forfeit_on_cancel", policyNote = "Subscription policy")
        val banked = end.copy(id = "credit", kind = "banked_expiry", title = "Credit expires", valueUsd = 20.0)
        for (offset in listOf(-1L, 0L, 86_400L)) {
            val resetAt = cutoff.plusSeconds(offset).toString()
            val card = account.copy(autoRenew = false, renewalDaysLeft = 0, windows = listOf(weekly.copy(resetsAt = resetAt)))
            val reset = RemoteTimelineEvent("wk", "weekly_reset", resetAt, accountId = account.id,
                title = "Weekly reset", valueUsd = 10.0, tokens = 100uL, remainingPercent = 50.0)
            val weeklyEvent = if (offset <= 0L) reset else reset.copy(at = cutoff.toString(), nominalAt = resetAt,
                title = "Paid weekly quota ends", policyTag = "forfeit_on_cancel")
            val final = end.copy(id = "final", kind = "final_cycle", nominalAt = resetAt)
            val timeline = listOfNotNull(weeklyEvent, banked, end, final.takeIf { offset < 0L })
            for (order in listOf(timeline, timeline.reversed())) {
                val events = timelineWithWindows(RemoteQuotas(now.toString(), accounts = listOf(card), timeline = order))
                assertTrue(banked in events)
                val recoveries = events.filter { it.isRecovery() }
                if (offset < 0L) {
                    assertEquals(4, events.size)
                    assertTrue(final in events && end in events)
                    assertEquals(reset, recoveries.single())
                } else {
                    assertTrue(recoveries.isEmpty())
                    assertEquals(2, events.size)
                    assertEquals(end.copy(nominalAt = resetAt, remainingPercent = 50.0),
                        events.single { it.kind == "subscription_end" })
                }
            }
        }
    }

    @Test fun claudeSubscriptionTotalDoesNotBorrowZeroTokensFromAnExhaustedWeek() {
        val end = RemoteTimelineEvent("end", "subscription_end", "2030-01-01T23:59:00Z",
            provider = Provider.Claude, accountId = "c", title = "Subscription ends", valueUsd = 20.0)
        val exhausted = end.copy(id = "wk", kind = "weekly_reset", nominalAt = weekly.resetsAt,
            valueUsd = 0.0, tokens = 0uL, remainingPercent = 0.0)
        val credit = end.copy(id = "credit", kind = "banked_expiry", tokens = 200uL)
        val events = timelineWithWindows(RemoteQuotas(now.toString(), timeline = listOf(end, exhausted, credit)))
        assertEquals(end.copy(nominalAt = weekly.resetsAt, remainingPercent = 0.0), events.single { it.kind == "subscription_end" })
        assertTrue(credit in events)
    }

    @Test fun visibleTabRechecksDeletedCreditEvenWithUnchangedEmptyCookOrder() = runBlocking {
        val start = now.toEpochMilli()
        val first = start + 1_000L
        val deletedAt = start + 2_000L
        val credit = RemoteBankedReset("c", "Weekly", expiresAt = now.plusSeconds(3645).toString())
        val depleted = account.copy(windows = listOf(weekly.copy(remainingPercent = 0.0, resetsAt = now.plusSeconds(6 * 3600L).toString())))
        val initial = RemoteQuotas(Instant.ofEpochMilli(first).toString(), accounts = listOf(depleted.copy(bankedResets = listOf(credit))))
        val settings = MobileAlertSettings(bankedResetReminderMinutes = listOf(60))
        val rules = BankedResetReminderRules
        var registered = rules.planAlarms(rules.extractTargets(initial, first), settings, first)
        val alarm = registered.single()
        assertEquals(start + 45_000L, alarm.fireAtMs)
        val ui = QuotasUiState(quotas = initial)
        var clock = start
        val reads = mutableListOf<Long>()
        assertFalse(ui.quotaRefreshDue(first, first + 29_999L, pending = false))
        // The immediate read is in flight until T+1s. At T+30s the snapshot is only 29s old.
        quotaTicks(online = true, pause = { clock += it }) {
            val fetched = if (clock < first) 0L else first
            if (ui.quotaRefreshDue(fetched, clock, pending = clock < first)) {
                reads.add(clock - start)
                val completed = clock + 1_000L
                assertTrue(completed < alarm.fireAtMs)
                val updated = if (clock < deletedAt) initial else initial.copy(
                    generatedAt = Instant.ofEpochMilli(completed).toString(), accounts = listOf(depleted))
                registered = rules.planAlarms(rules.extractTargets(updated, completed), settings, completed,
                    pendingIds = setOf(rules.firedId(alarm.targetKey, alarm.leadMinutes)))
            }
            nextQuotaCheckMs(fetched, clock)
        }.take(3).collect {}
        assertEquals(listOf(31_000L), reads)
        assertTrue(registered.isEmpty())
        assertTrue(rules.consumeDueAlarms(registered, alarm, emptyMap(), alarm.fireAtMs).second.isEmpty())
    }

    @Test fun returningToConnectedTabAfterThirtySecondsRefreshesMacSettingsOnce() = runBlocking {
        val first = now.toEpochMilli()
        val resumed = first + 31_000L
        val initial = RemoteQuotas(now.toString(), notificationsEnabled = true)
        var ui = QuotasUiState(quotas = initial, backgroundKeepAlive = true)
        var fetched = first
        var requests = 0
        var clock = first
        val ticks = quotaTicks(online = true) {
            if (ui.quotaRefreshDue(fetched, clock, pending = false)) {
                requests++
                fetched = clock
                ui = ui.copy(quotas = initial.copy(generatedAt = Instant.ofEpochMilli(clock).toString(), notificationsEnabled = false))
            }
            nextQuotaCheckMs(fetched, clock)
        }
        ticks.first()
        clock = resumed
        quotaTicks(online = false) { error("Offline quota check") }.first()
        assertEquals(0, requests)
        assertFalse(ui.quotaRefreshDue(first, resumed, pending = true))
        assertFalse(ui.copy(refreshingAll = true).quotaRefreshDue(first, resumed, pending = false))
        ticks.first()
        ticks.first()
        assertEquals(1, requests)
        assertFalse(requireNotNull(ui.quotas).notificationsEnabled)
    }

    @Test fun endedSubscriptionClearsMetersAndClocksButPreservesInventory() {
        val session = RemoteQuotaWindow("five_hour", "5h", 100.0)
        val ended = account.copy(autoRenew = false, renewalDaysLeft = -1, windows = listOf(session, weekly),
            startableWindowIds = listOf(session.id), bankedResets = listOf(RemoteBankedReset("c", "Weekly")))
        fun mixer(card: RemoteAccountCard) = channel(QuotasUiState(quotas = RemoteQuotas(now.toString(), accounts = listOf(card))))
        val display = ended.forQuotaDisplay()
        assertEquals(ended.bankedResets, display.bankedResets)
        assertTrue(display.startableWindowIds.isEmpty())
        assertTrue(display.windows.all { it.remaining(now) == 0.0 && it.resetsAt == null })
        val closed = mixer(ended)
        assertEquals(0.0, requireNotNull(closed.weeklyLeft), 0.0)
        assertEquals(0.0, requireNotNull(closed.sessionLeft), 0.0)
        assertFalse(closed.sessionIdle)
        assertNull(closed.weekly?.resetsAt)
        assertTrue(closed.nearestCountdown in listOf("Ended", "종료"))
        for (open in listOf(ended.copy(autoRenew = true), ended.copy(renewalDaysLeft = 0))) {
            assertEquals(weekly, open.forQuotaDisplay().windows.last())
            assertEquals(50.0, requireNotNull(mixer(open).weeklyLeft), 0.0)
            assertEquals(weekly.resetsAt, mixer(open).weekly?.resetsAt)
        }
    }

    @Test fun emptySnapshotRecommendationsOverrideTheOlderBootstrapLeader() {
        val fallback = CookOrderProjection(1uL, "a", Provider.Codex, "A", "Pro", "normal", weeklyRemaining = 50.0, headline = "")
        val initial = QuotasUiState(fallbackCookOrder = listOf(fallback))
        assertTrue(channel(initial).isNext)
        val leader = requireNotNull(initial.overviewOrder().nextEligible())
        assertEquals(50.0, requireNotNull(leader.weeklyRemaining), 0.0)
        val depleted = account.copy(windows = listOf(weekly.copy(remainingPercent = 0.0)))
        val updated = initial.copy(quotas = RemoteQuotas(now.toString(), accounts = listOf(depleted)))
        assertTrue(updated.overviewOrder().isEmpty())
        assertNull(updated.overviewOrder().nextEligible())
        val fresh = channel(updated)
        assertEquals(0.0, requireNotNull(fresh.weeklyLeft), 0.0)
        assertFalse(fresh.isNext)
        assertNull(fresh.rank)
        val reserved = leader.copy(eligibleRemainingPct = 0.0)
        val next = leader.copy(accountId = "b", rank = 2, weeklyRemaining = 35.0)
        assertEquals(next, listOf(reserved, next).nextEligible())
        assertNull(listOf(reserved).nextEligible())
    }

    @Test fun sparseArchiveBreakEvenUsesInclusiveUtcSpanAndKeepsFixedRanges() {
        val cost = (800 * 50 + 394 * 100 + 7 * 200) / 30.4375
        val analytics = RemoteUsageAnalytics(range = "all", archiveDays = 4, periodSubscriptionUsd = cost,
            archiveSince = LocalDate.parse("2030-01-01").minusDays(1200).toString())
        val generated = "2030-01-02T01:00:00+09:00"
        assertEquals(cost * 30.4375 / 1201, chartBreakEven(analytics, generated, 30.4375), 1e-9)
        for ((days, bucket) in listOf(30 to 1.0, 90 to 7.0, 365 to 30.4375)) {
            assertEquals(cost * bucket / days, chartBreakEven(analytics.copy(range = "${days}d"), generated, bucket), 1e-9)
        }
    }

    @Test fun privacyToggleAnnouncesStateAndNextActionInBothLanguages() {
        assertEquals("Account names hidden" to "Show account names", QuotasFormatting.accountPrivacyText(true, false))
        assertEquals("Account names visible" to "Mask accounts", QuotasFormatting.accountPrivacyText(false, false))
        assertEquals("계정 이름 가려짐" to "계정 이름 표시", QuotasFormatting.accountPrivacyText(true, true))
        assertEquals("계정 이름 표시 중" to "계정 이름 가리기", QuotasFormatting.accountPrivacyText(false, true))
    }
}
