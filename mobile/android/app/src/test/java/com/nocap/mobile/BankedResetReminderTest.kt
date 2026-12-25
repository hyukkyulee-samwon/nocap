package com.nocap.mobile

import com.nocap.mobile.BankedResetReminderRules.DEFAULT_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.MAX_EARLY_DELIVERY_MS
import com.nocap.mobile.BankedResetReminderRules.MAX_REGISTERED_OS_ALARMS
import com.nocap.mobile.BankedResetReminderRules.PRESET_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.buildNotificationCopy
import com.nocap.mobile.BankedResetReminderRules.consumeDueAlarms
import com.nocap.mobile.BankedResetReminderRules.encodeLeadMinutesCsv
import com.nocap.mobile.BankedResetReminderRules.extractTargets
import com.nocap.mobile.BankedResetReminderRules.firedId
import com.nocap.mobile.BankedResetReminderRules.formatLeadDuration
import com.nocap.mobile.BankedResetReminderRules.normalizeLeadMinutes
import com.nocap.mobile.BankedResetReminderRules.parseLeadMinutesCsv
import com.nocap.mobile.BankedResetReminderRules.planAlarms
import com.nocap.mobile.core.Provider
import com.nocap.mobile.core.RemoteAccountCard
import com.nocap.mobile.core.RemoteAutoRedeemStatus
import com.nocap.mobile.core.RemoteBankedReset
import com.nocap.mobile.core.RemoteQuotas
import com.nocap.mobile.ui.MobileAlertSettings
import java.time.Instant
import java.time.ZoneId
import java.time.ZoneOffset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class BankedResetReminderTest {
    private val minute = 60_000L
    private val now = Instant.parse("2030-01-01T09:00:00Z").toEpochMilli()
    private val expiry = now + 180 * minute
    private val trigger = expiry - 10 * minute
    private val settings = MobileAlertSettings()
    private val email = "alice@example.com"
    private val credit = RemoteBankedReset("grant-1", "Weekly boost", expiresAt = iso(expiry))
    private val account = RemoteAccountCard(
        id = "account-1", provider = Provider.Codex, providerName = "Codex", label = email,
        tierLabel = "Pro", bankedResets = listOf(credit),
    )
    private val armed = RemoteAutoRedeemStatus(
        armedCount = 1, nextProvider = account.provider, nextAccountLabel = email,
        nextCreditLabel = credit.label, nextExpiresAt = iso(expiry), nextTriggerAt = iso(trigger),
        nextSkipReason = "Nothing to reset (0% used)",
    )

    private fun iso(ms: Long) = Instant.ofEpochMilli(ms).toString()

    private fun quotas(
        vararg accounts: RemoteAccountCard,
        status: RemoteAutoRedeemStatus? = null,
    ) = RemoteQuotas(generatedAt = iso(now), accounts = accounts.toList(), autoRedeemStatus = status)

    private fun target() = extractTargets(quotas(account, status = armed), now).single()

    @Test fun defaultRemindersAreIndependentOfBackgroundKeepAlive() {
        assertEquals(listOf(60, 30, 15, 3), DEFAULT_LEAD_MINUTES)
        assertEquals(listOf(120, 60, 30, 15, 10, 5, 3, 1), PRESET_LEAD_MINUTES)
        assertTrue(settings.notifyBankedResetReminder)
        assertEquals(DEFAULT_LEAD_MINUTES, settings.bankedResetReminderMinutes)
        assertFalse(settings.backgroundKeepAlive)
        assertTrue(settings.notifySessionDone)
        assertTrue(settings.notifyQuotaReset)
    }

    @Test fun minutesAreUniqueDescendingAndLimitedToOneDay() {
        val minutes = listOf(-1, 3, 30, 0, 1440, 1441, 1, 30, 60, Int.MAX_VALUE)
        assertEquals(listOf(1440, 60, 30, 3, 1), normalizeLeadMinutes(minutes))
        assertEquals("1440,60,30,3,1", encodeLeadMinutesCsv(minutes))
        assertEquals(normalizeLeadMinutes(minutes), parseLeadMinutesCsv(encodeLeadMinutesCsv(minutes)))
        assertEquals("60,30,15,3", encodeLeadMinutesCsv(DEFAULT_LEAD_MINUTES))
    }

    @Test fun csvDistinguishesMissingAndEmptyAndIgnoresMalformedEntries() {
        assertEquals(DEFAULT_LEAD_MINUTES, parseLeadMinutesCsv(null))
        assertTrue(parseLeadMinutesCsv("").isEmpty())
        assertEquals("", encodeLeadMinutesCsv(emptyList()))
        assertEquals(listOf(90, 7, 1), parseLeadMinutesCsv(" ,7, 90 ,7,oops,1, 3.5,0,-5,1441,99999999999"))
    }

    @Test fun summaryEnrichesOneResetAndMovesItsDeadlineBeforeExpiry() {
        val target = target()
        assertTrue(target.isAutoRedeemArmed)
        assertEquals(trigger, target.triggerAtMs)
        assertEquals(trigger, target.deadlineAtMs)
        assertEquals(expiry, target.expiresAtMs)
        assertEquals(armed.nextSkipReason, target.skipReason)
        assertEquals(1, target.creditCount)
        assertEquals(account.label, target.accountLabel)
        assertEquals(credit.label, target.creditLabel)
        assertFalse(target.targetKey.contains(email))
    }

    @Test fun summaryCanStandAloneWithEitherTimestamp() {
        val standalone = extractTargets(quotas(status = armed), now).single()
        assertTrue(standalone.isAutoRedeemArmed)
        assertEquals(trigger, standalone.deadlineAtMs)
        assertEquals(expiry, standalone.expiresAtMs)
        assertEquals(email, standalone.accountLabel)
        assertEquals("Codex", standalone.providerName)
        assertFalse(standalone.targetKey.contains(email))

        val triggerOnly = extractTargets(quotas(status = armed.copy(nextExpiresAt = null)), now).single()
        assertEquals(trigger, triggerOnly.deadlineAtMs)
        val expiryOnly = extractTargets(quotas(status = armed.copy(nextTriggerAt = "bad")), now).single()
        assertEquals(expiry, expiryOnly.deadlineAtMs)
        assertNull(expiryOnly.triggerAtMs)
    }

    @Test fun nullEmptyUnarmedInvalidAndExpiredSummariesProduceNoStandaloneTarget() {
        assertTrue(extractTargets(null, now).isEmpty())
        assertTrue(extractTargets(quotas(), now).isEmpty())
        for (status in listOf(
            armed.copy(armedCount = 0),
            armed.copy(nextExpiresAt = "invalid", nextTriggerAt = null),
            armed.copy(nextExpiresAt = iso(now), nextTriggerAt = iso(now - minute)),
        )) {
            assertTrue(extractTargets(quotas(status = status), now).isEmpty())
        }
        val unarmed = extractTargets(quotas(account, status = armed.copy(armedCount = 0)), now).single()
        assertFalse(unarmed.isAutoRedeemArmed)
        assertEquals(expiry, unarmed.deadlineAtMs)
    }

    @Test fun providerAndAccountMustBothMatchTheSummary() {
        val otherProvider = account.copy(provider = Provider.Claude, providerName = "Claude")
        val otherAccount = account.copy(id = "other", label = "Team")
        val targets = extractTargets(quotas(otherProvider, otherAccount, status = armed), now)
        assertEquals(3, targets.size)
        val auto = targets.single { it.isAutoRedeemArmed }
        assertEquals(email, auto.accountLabel)
        assertEquals("Codex", auto.providerName)
        assertEquals(3, targets.map { it.targetKey }.distinct().size)
    }

    @Test fun expiryBucketOutranksAnIdenticalLabelOnADifferentGrant() {
        val earlier = credit.copy(id = "earlier", expiresAt = iso(expiry - 30 * minute))
        val first = account.copy(bankedResets = listOf(earlier, credit))
        val second = account.copy(id = "second", label = "Work")
        val disabled = account.copy(id = "disabled", enabled = false)
        val targets = extractTargets(quotas(first, second, disabled, status = armed), now)
        assertEquals(3, targets.size)
        assertEquals(3, targets.map { it.targetKey }.distinct().size)
        assertEquals(expiry, targets.single { it.isAutoRedeemArmed }.expiresAtMs)
        assertEquals(1, targets.count { it.accountLabel == "Work" })
        assertEquals(expiry - 30 * minute, targets.first().deadlineAtMs)
    }

    @Test fun nominalExpiryMatchesEvenWhenSubscriptionCutsOffBeforeAutoRedeem() {
        val cutoff = trigger - 45 * minute
        val reset = credit.copy(effectiveExpiresAt = iso(cutoff), cutoffBySubscription = true)
        val claude = account.copy(
            provider = Provider.Claude, providerName = "Claude", bankedResets = listOf(reset),
        )
        val status = armed.copy(nextProvider = Provider.Claude, nextCreditLabel = null)
        val target = extractTargets(quotas(claude, status = status), now).single()
        assertEquals(cutoff, target.expiresAtMs)
        assertEquals(cutoff, target.deadlineAtMs)
        assertEquals(trigger, target.triggerAtMs)
        assertTrue(target.isAutoRedeemArmed)
        assertEquals(cutoff - 60 * minute, planAlarms(listOf(target), settings, now).first().fireAtMs)
    }

    @Test fun matchingCreditLabelCanSupplyMissingExpiryAndCannotExtendAnEarlierDeadline() {
        val status = armed.copy(nextExpiresAt = null)
        val target = extractTargets(quotas(account, status = status), now).single()
        assertEquals(expiry, target.expiresAtMs)
        assertEquals(trigger, target.deadlineAtMs)
        val later = armed.copy(nextTriggerAt = iso(expiry + minute))
        assertEquals(expiry, extractTargets(quotas(account, status = later), now).single().deadlineAtMs)
    }

    @Test fun datesOffsetsAndInvalidTimestampsUseTheEarlierValidInstant() {
        val resets = listOf(
            credit.copy(effectiveExpiresAt = "2030-01-01T21:30:00+09:00"),
            credit.copy(id = "two", expiresAt = "bad", effectiveExpiresAt = "2030-01-02"),
            credit.copy(id = "three", expiresAt = "2030-01-01T22:00:00+09:00", effectiveExpiresAt = "bad"),
            credit.copy(id = "four", expiresAt = null, effectiveExpiresAt = "2030-02-30"),
            credit.copy(id = "old", expiresAt = iso(now)),
        )
        val targets = extractTargets(quotas(account.copy(bankedResets = resets)), now, ZoneId.of("Asia/Seoul"))
        assertEquals(listOf(expiry, expiry + 60 * minute, expiry + 180 * minute), targets.map { it.expiresAtMs })
    }

    @Test fun batchMergesOnlyWithinOneAccountAndBucket() {
        val batch = account.copy(bankedResets = listOf(credit, credit.copy(id = "grant-2")))
        val sameLabel = account.copy(id = "account-2")
        val targets = extractTargets(quotas(batch, sameLabel), now)
        assertEquals(2, targets.size)
        assertEquals(listOf(1, 2), targets.map { it.creditCount }.sorted())
        assertNotEquals(targets.first().targetKey, targets.last().targetKey)
        assertEquals(8, planAlarms(targets, settings, now).size)
    }

    @Test fun jitterAndPromotionPreserveKeysWhileAdjacentMacBucketsStayDistinct() {
        val before = extractTargets(quotas(account), now).single()
        assertFalse(before.isAutoRedeemArmed)
        for (shift in listOf(-2, 0, 2)) {
            val updated = credit.copy(id = "replacement", expiresAt = iso(expiry + shift * minute))
            val promoted = extractTargets(
                quotas(account.copy(bankedResets = listOf(updated)), status = armed.copy(nextCreditLabel = null)), now,
            ).single()
            assertTrue(promoted.isAutoRedeemArmed)
            assertEquals(before.targetKey, promoted.targetKey)
            assertEquals(trigger, promoted.deadlineAtMs)
        }
        val boundary = credit.copy(expiresAt = iso(expiry + 5 * minute))
        val nextBucket = extractTargets(quotas(account.copy(bankedResets = listOf(boundary))), now).single()
        assertNotEquals(before.targetKey, nextBucket.targetKey)
    }

    @Test fun defaultPlanUsesTheTriggerAndNeverReplaysPastOrCurrentLeads() {
        val targets = listOf(target())
        val plan = planAlarms(targets, settings, now, emptySet())
        assertEquals(DEFAULT_LEAD_MINUTES, plan.map { it.leadMinutes })
        assertEquals(DEFAULT_LEAD_MINUTES.map { trigger - it * minute }, plan.map { it.fireAtMs })
        assertEquals(listOf(15, 3), planAlarms(targets, settings, trigger - 30 * minute).map { it.leadMinutes })
        assertTrue(planAlarms(targets, settings, trigger).isEmpty())
        assertTrue(planAlarms(targets, settings, expiry + minute).isEmpty())
    }

    @Test fun overduePendingLeadSurvivesReplanningUntilFiredDeselectedOrExpired() {
        val target = target()
        val targets = listOf(target)
        val overdue = BankedResetReminderAlarm(target.targetKey, 30, trigger - 30 * minute)
        val pending = setOf(firedId(target.targetKey, 30))
        val late = trigger - 20 * minute

        // The 60 minute lead is also past, but it was never registered, so it stays skipped.
        for (nowMs in listOf(overdue.fireAtMs, late)) {
            val plan = planAlarms(targets, settings, nowMs, pendingIds = pending)
            assertEquals(listOf(30, 15, 3), plan.map { it.leadMinutes })
            assertEquals(overdue, plan.first())
            assertEquals(listOf(15, 3), planAlarms(targets, settings, nowMs).map { it.leadMinutes })
        }
        assertEquals(listOf(overdue), planAlarms(targets, settings, late, maxAlarms = 1, pendingIds = pending))
        // The Mac can still redeem between the trigger and the expiry, so a late lead is worth showing.
        for (nowMs in listOf(trigger - 1, trigger, expiry - 1)) {
            assertEquals(listOf(overdue), planAlarms(targets, settings, nowMs, pendingIds = pending))
        }

        // Delivery, the expiry, deselecting the interval and turning reminders off all end it.
        assertEquals(
            listOf(15, 3),
            planAlarms(targets, settings, late, firedIds = pending, pendingIds = pending).map { it.leadMinutes },
        )
        assertTrue(planAlarms(targets, settings, expiry, pendingIds = pending).isEmpty())
        val deselected = settings.copy(bankedResetReminderMinutes = listOf(60, 15, 3))
        assertEquals(
            listOf(15, 3), planAlarms(targets, deselected, late, pendingIds = pending).map { it.leadMinutes },
        )
        val disabled = settings.copy(notifyBankedResetReminder = false)
        assertTrue(planAlarms(targets, disabled, late, pendingIds = pending).isEmpty())
    }

    @Test fun firedLeadStaysSuppressedAfterJitterAndDoesNotMuteOtherAccountsOrLeads() {
        val original = target()
        val fired = setOf(firedId(original.targetKey, 30))
        val shifted = original.copy(triggerAtMs = trigger + 2 * minute)
        val second = shifted.copy(targetKey = "second")
        val plan = planAlarms(listOf(shifted, second), settings, trigger - 30 * minute, fired)
        assertEquals(listOf(15, 3), plan.filter { it.targetKey == original.targetKey }.map { it.leadMinutes })
        assertEquals(listOf(30, 15, 3), plan.filter { it.targetKey == "second" }.map { it.leadMinutes })
    }

    @Test fun promotionToNextResetDoesNotReplayPreviouslyFiredLeads() {
        val later = credit.copy(id = "later", expiresAt = iso(expiry + 120 * minute))
        val initial = extractTargets(quotas(account.copy(bankedResets = listOf(credit, later)), status = armed), now)
        val upcoming = initial.single { !it.isAutoRedeemArmed }
        val promoted = extractTargets(
            quotas(
                account.copy(bankedResets = listOf(later)),
                status = armed.copy(nextExpiresAt = later.expiresAt, nextTriggerAt = iso(trigger + 120 * minute)),
            ), now,
        )
        assertEquals(upcoming.targetKey, promoted.single().targetKey)
        val plan = planAlarms(promoted, settings, now, setOf(firedId(upcoming.targetKey, 60)))
        assertEquals(listOf(30, 15, 3), plan.map { it.leadMinutes })
    }

    @Test fun disabledOrInvalidIntervalsPlanNothingAndCustomIntervalsAreNormalized() {
        val targets = listOf(target())
        assertTrue(planAlarms(targets, settings.copy(notifyBankedResetReminder = false), now).isEmpty())
        assertTrue(planAlarms(targets, settings.copy(bankedResetReminderMinutes = emptyList()), now).isEmpty())
        assertTrue(planAlarms(targets, settings.copy(bankedResetReminderMinutes = listOf(0, 1441)), now).isEmpty())
        val custom = settings.copy(notifyQuotaReset = false, bankedResetReminderMinutes = listOf(2, 7, 7, 0))
        assertEquals(listOf(7, 2), planAlarms(targets, custom, now).map { it.leadMinutes })
    }

    @Test fun capKeepsEarliestSlotsWithStableTiesRegardlessOfAccountOrder() {
        val base = target()
        val targets = List(25) { base.copy(targetKey = "account-$it") }
        val planned = planAlarms(targets, settings, now)
        assertEquals(64, MAX_REGISTERED_OS_ALARMS)
        assertEquals(MAX_REGISTERED_OS_ALARMS, planned.size)
        assertEquals(planned, planAlarms(targets.reversed(), settings, now))
        assertTrue(planned.zipWithNext().all { (a, b) -> a.fireAtMs <= b.fireAtMs })
        assertEquals(25, planned.count { it.leadMinutes == 60 })
        assertEquals(25, planned.count { it.leadMinutes == 30 })
        assertEquals(14, planned.count { it.leadMinutes == 15 })
        assertEquals(planned.take(3), planAlarms(targets, settings, now, maxAlarms = 3))
        assertTrue(planAlarms(targets, settings, now, maxAlarms = 0).isEmpty())
    }

    @Test fun consumeDueAlarmsHandlesEarlyBatchedSimultaneousPrunedAndUnknownDeliveries() {
        fun slot(key: String, lead: Int) = BankedResetReminderAlarm(key, lead, trigger - lead * minute)

        // A slightly early delivery is shown once and is not planned again for its nominal time.
        val target = target()
        val early = slot(target.targetKey, 15)
        val upcoming = slot(target.targetKey, 3)
        val earlyNow = early.fireAtMs - 500L
        val (earlyFired, earlyDue) = consumeDueAlarms(listOf(early, upcoming), early, emptyMap(), earlyNow)
        assertEquals(listOf(early), earlyDue)
        assertEquals(mapOf(firedId(target.targetKey, 15) to earlyNow), earlyFired)
        assertEquals(listOf(upcoming), planAlarms(listOf(target), settings, earlyNow, earlyFired.keys))
        assertTrue(consumeDueAlarms(listOf(early, upcoming), early, earlyFired, early.fireAtMs).second.isEmpty())

        // Tolerance ends at 60 seconds: after a large backward clock jump the lead is kept for later.
        assertEquals(60_000L, MAX_EARLY_DELIVERY_MS)
        val earliestNow = early.fireAtMs - MAX_EARLY_DELIVERY_MS
        val (edgeFired, edgeDue) = consumeDueAlarms(listOf(early, upcoming), early, emptyMap(), earliestNow)
        assertEquals(listOf(early), edgeDue)
        assertEquals(mapOf(firedId(target.targetKey, 15) to earliestNow), edgeFired)
        for (tooEarlyNow in listOf(earliestNow - 1, early.fireAtMs - 120 * minute)) {
            val (fired, due) = consumeDueAlarms(listOf(early, upcoming), early, emptyMap(), tooEarlyNow)
            assertTrue(due.isEmpty())
            assertTrue(fired.isEmpty())
            assertTrue(early in planAlarms(listOf(target), settings, tooEarlyNow, fired.keys))
        }

        // Doze batches several leads: all are consumed, and only the most urgent is shown.
        val (hour, half, quarter) = listOf(60, 30, 15).map { slot("a", it) }
        val dozeNow = trigger - 10 * minute
        val allFired = listOf(60, 30, 15).associate { firedId("a", it) to dozeNow }
        for (order in listOf(
            listOf(hour, half, quarter), listOf(quarter, half, hour), listOf(half, quarter, hour),
        )) {
            for (triggered in order) {
                val (fired, due) = consumeDueAlarms(order + slot("a", 3), triggered, emptyMap(), dozeNow)
                assertEquals(listOf(quarter), due)
                assertEquals(allFired, fired)
            }
        }

        // Simultaneous accounts each keep one urgent slot, and future slots stay untouched.
        val accounts = listOf(slot("b", 30), slot("b", 60), slot("a", 30), slot("c", 15))
        val sharedNow = trigger - 30 * minute
        val (sharedFired, sharedDue) = consumeDueAlarms(accounts, slot("a", 30), emptyMap(), sharedNow)
        assertEquals(2, sharedDue.size)
        assertEquals(setOf(slot("a", 30), slot("b", 30)), sharedDue.toSet())
        assertEquals(setOf(firedId("a", 30), firedId("b", 30), firedId("b", 60)), sharedFired.keys)

        // Retention drops only entries older than 14 days. An unknown trigger consumes nothing.
        val retention = 14 * 24 * 60 * minute
        val kept = mapOf(firedId("edge", 60) to dozeNow - retention, firedId("recent", 30) to dozeNow - minute)
        val history = kept + (firedId("old", 60) to dozeNow - retention - 1)
        for (unknown in listOf(null, slot("unknown", 30))) {
            val (fired, due) = consumeDueAlarms(listOf(hour), unknown, history, dozeNow)
            assertTrue(due.isEmpty())
            assertEquals(kept, fired)
        }
        val (prunedFired, prunedDue) = consumeDueAlarms(listOf(hour), hour, history, dozeNow)
        assertEquals(listOf(hour), prunedDue)
        assertEquals(kept + (firedId("a", 60) to dozeNow), prunedFired)
    }

    @Test fun durationsUseLocalHourAndMinuteUnits() {
        for ((minutes, ko, en) in listOf(
            Triple(60, "1시간", "1h"), Triple(90, "1시간 30분", "1h 30m"),
            Triple(30, "30분", "30m"), Triple(3, "3분", "3m"),
        )) {
            assertEquals(ko, formatLeadDuration(minutes, korean = true))
            assertEquals(en, formatLeadDuration(minutes, korean = false))
        }
    }

    @Test fun autoRedeemCopyShowsLocalTimesCountAndSkipReasonInBothLanguages() {
        val target = target().copy(creditCount = 2)
        for (korean in listOf(true, false)) {
            val (title, body) = buildNotificationCopy(
                target, 15, trigger - 15 * minute, korean, zone = ZoneId.of("Asia/Seoul"),
            )
            assertEquals(
                if (korean) "💻 리셋권 사용 15분 전 — Mac을 열어두세요" else "💻 Banked reset in 15m — Open your Mac",
                title,
            )
            for (part in listOf("Codex", email, "Weekly boost ×2", "20:50", "21:00", "Mac", armed.nextSkipReason!!)) {
                assertTrue("Missing $part in $body", body.contains(part))
            }
        }
    }

    @Test fun subscriptionCutoffBeforeAutoRedeemAsksToRedeemManually() {
        val cutoff = trigger - 45 * minute
        val target = target().copy(expiresAtMs = cutoff)
        for (korean in listOf(true, false)) {
            val (title, body) = buildNotificationCopy(
                target, 30, cutoff - 30 * minute, korean, zone = ZoneId.of("Asia/Seoul"),
            )
            assertTrue(title.contains(if (korean) "만료 30분 전" else "expires in 30m"))
            assertTrue(body.contains("20:05"))
            assertTrue(body.contains(if (korean) "Mac에서 직접 사용하세요" else "Redeem it on your Mac"))
            // The Mac's trigger time and skip reason describe an auto-redeem that comes too late.
            assertFalse(body.contains("20:50"))
            assertFalse(body.contains(armed.nextSkipReason!!))
            assertFalse(body.contains(if (korean) "잠자기 모드" else "keep it awake"))
        }
    }

    @Test fun onlyAnArmedResetIsPromisedToRunByKeepingTheMacAwake() {
        val manual = extractTargets(quotas(account), now).single()
        for ((target, ko, en) in listOf(
            Triple(manual, "확인하거나 사용하세요", "check or redeem it"),
            Triple(target(), "잠자기 모드를 해제", "keep it awake"),
            Triple(target().copy(triggerAtMs = null), "잠자기 모드를 해제", "keep it awake"),
        )) {
            assertTrue(buildNotificationCopy(target, 15, now, korean = true).second.contains(ko))
            assertTrue(buildNotificationCopy(target, 15, now, korean = false).second.contains(en))
        }
    }

    @Test fun privacyHidesTheAccountCreditLabelAndSkipReason() {
        val reset = extractTargets(quotas(account), now).single()
        for (korean in listOf(true, false)) {
            for (label in listOf(email, "Personal account")) {
                val (title, body) = buildNotificationCopy(
                    reset.copy(accountLabel = label), 30, expiry - 30 * minute, korean,
                    privacy = true, zone = ZoneOffset.UTC,
                )
                assertTrue(title.contains(if (korean) "만료 30분 전" else "expires in 30m"))
                assertTrue(title.contains("Mac"))
                assertTrue(body.contains("12:00"))
                assertTrue(body.contains(if (korean) "리셋권" else "Banked reset"))
                assertFalse(body.contains(credit.label))
                assertFalse(body.contains(label))
                assertFalse(body.contains("@"))
                assertFalse(body.contains(if (korean) "자동 사용" else "Auto-redeem"))
            }
        }
    }

    @Test fun delayedAlarmShowsActualTimeLeftAndDoesNotClaimAFutureTriggerAfterItPasses() {
        val target = target()
        val (late, _) = buildNotificationCopy(target, 30, trigger - 7 * minute, korean = false)
        assertTrue(late.contains("7m"))
        val (past, body) = buildNotificationCopy(target, 15, trigger + minute, korean = true, privacy = true)
        assertFalse(past.contains("15분"))
        assertTrue(past.contains("지금"))
        for (private in listOf(email, credit.label, armed.nextSkipReason!!)) assertFalse(body.contains(private))
        assertTrue(body.contains("자동 사용"))
    }
}
