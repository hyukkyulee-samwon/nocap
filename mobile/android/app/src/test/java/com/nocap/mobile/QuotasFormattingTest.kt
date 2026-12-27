package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.QuotasFormatting
import com.nocap.mobile.ui.QuotasUiState
import com.nocap.mobile.ui.analyticsSessionCount
import com.nocap.mobile.ui.switchNotice
import com.nocap.mobile.ui.timelineWithWindows
import com.nocap.mobile.ui.quotas.VerticalQuotaFormatting
import com.nocap.mobile.ui.quotas.buildStableQuotaChannels
import com.nocap.mobile.ui.quotas.isExhausted
import com.nocap.mobile.ui.quotas.remaining
import com.nocap.mobile.ui.quotas.nearestResetIso
import com.nocap.mobile.ui.quotas.primaryWindows
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import org.junit.Assert.*
import org.junit.Test

class QuotasFormattingTest {
    @Test fun onlyCurrentQuotaSnapshotsMayUpdateCardsAndReminders() {
        val old = RemoteQuotas("2026-12-12T11:00:00.050+09:00")
        val fresh = RemoteQuotas("2026-12-12T02:00:00.100Z")
        assertTrue(QuotasFormatting.acceptsSnapshot(null, old, null))
        assertTrue(QuotasFormatting.acceptsSnapshot(old, fresh, null))
        assertTrue(QuotasFormatting.acceptsSnapshot(fresh, fresh, null))
        assertFalse(QuotasFormatting.acceptsSnapshot(fresh, old, null))
        assertFalse(QuotasFormatting.acceptsSnapshot(fresh, RemoteQuotas("invalid"), null))
        assertFalse(QuotasFormatting.acceptsSnapshot(fresh, RemoteQuotas("invalid"), fresh.generatedAt))
        val corrected = RemoteQuotas("2026-12-11T02:00:01Z")
        assertTrue(QuotasFormatting.acceptsSnapshot(fresh, corrected, fresh.generatedAt))
        assertFalse(QuotasFormatting.acceptsSnapshot(fresh, corrected, old.generatedAt))
    }

    @Test fun switchTimeoutIsUnconfirmedAndRestartAdviceDoesNotEchoDiagnostics() {
        fun failed(error: String) = switchNotice(RemoteActionReply(error = error))
        assertEquals(failed("mac_unreachable"), failed("http_503"))
        assertNotEquals(failed("mac_unreachable"), failed("activation_failed"))
        fun switched(note: String?) = switchNotice(RemoteActionReply(ok = true, message = note))
        assertEquals(switched(null), switched("/private/file"))
        assertEquals(switched("restart_pending"), switched("Codex가 백그라운드에서 다시 시작하고 있어요."))
        assertEquals(switched("restart_needed"), switched("Restart the Codex app and open terminals to use the new account."))
        val notes = listOf(null, "restart_pending", "restart_needed", "reopen_claude", "reopen_antigravity", "backup_failed")
        assertEquals(notes.size, notes.map(::switched).distinct().size)
    }

    @Test fun fractionalQuotaIsNeverZeroAndElapsedReadingsWaitForConfirmation() {
        val values = listOf(null, 0.0, 0.4, 0.5, 0.999, 1.0, 1.49, 1.5)
        assertEquals(listOf("—", "0%", "<1%", "<1%", "<1%", "1%", "1%", "2%"), values.map(::pct))
        assertEquals(listOf(0.0), values.filter { it.isExhausted() })
        val now = Instant.parse("2026-12-12T11:00:00Z")
        val elapsed = RemoteQuotaWindow("five_hour", "5h", 0.0, resetsAt = now.toString())
        assertEquals(0.0, elapsed.remaining(now.minusSeconds(1))!!, 0.0)
        assertNull(elapsed.remaining(now))
        assertEquals(99.0, elapsed.copy(remainingPercent = 99.0).remaining(now)!!, 0.0)
        val legacy = elapsed.copy(remainingPercent = null, usedPercent = 85.0)
        assertEquals(15.0, legacy.remaining(now.minusSeconds(1))!!, 0.0)
        assertNull(legacy.remaining(now))
        assertTrue(legacy.copy(usedPercent = 100.0).remaining(now.minusSeconds(1)).isExhausted())
        assertNull(legacy.copy(usedPercent = 101.0).remaining(now.minusSeconds(1)))
        assertEquals(3.0, legacy.copy(remainingPercent = 3.0).remaining(now.minusSeconds(1))!!, 0.0)
    }

    @Test fun missingAndResettingMetersNeverBorrowFromAnotherPoolOrRecommendation() {
        val now = Instant.parse("2026-12-12T11:00:00Z")
        val gemini = RemoteQuotaWindow("gemini-session", "Gemini 5h", 0.0)
        val claude = RemoteQuotaWindow("3p-weekly", "Claude Weekly", 80.0)
        val card = RemoteAccountCard("a", Provider.Antigravity, "Antigravity", "A", tierLabel = "Pro",
            windows = listOf(gemini, claude))
        val rec = RemoteBurnRecommendation(1, "a", card.provider, "Antigravity", "A", "Pro", sessionRemaining = 100.0)
        fun channel(account: RemoteAccountCard) = buildStableQuotaChannels(
            QuotasUiState(quotas = RemoteQuotas(now.toString(), accounts = listOf(account))),
            listOf(rec), emptyList(), mapOf("a" to account), emptySet(), now,
        ).single()
        assertNull(channel(card).sessionLeft)
        assertEquals(80.0, channel(card).weeklyLeft!!, 0.0)
        val low = gemini.copy(remainingPercent = 0.4)
        val selected = rec.copy(sessionRemaining = 0.4)
        val dual = card.copy(windows = listOf(low, claude))
        assertEquals(low to null, primaryWindows(dual, selected, now))
        assertEquals(null to claude, primaryWindows(card, selected, now))
        val bothLow = card.copy(windows = listOf(gemini.copy(remainingPercent = 3.0),
            RemoteQuotaWindow("3p-session", "Claude 5h", 8.0)))
        assertEquals("3p-session", primaryWindows(bothLow, rec.copy(sessionRemaining = 8.0), now).first?.id)
        val reset = gemini.copy(resetsAt = now.toString())
        assertNull(channel(card.copy(windows = listOf(reset))).sessionLeft)
        val pro = RemoteQuotaWindow("gemini-pro", "Gemini Pro", 30.0)
        val flash = RemoteQuotaWindow("gemini-flash", "Gemini Flash", 20.0)
        assertEquals(flash, channel(card.copy(windows = listOf(pro, flash))).session)
    }

    @Test fun sessionCountUsesTheRangeOfTheReturnedAnalytics() {
        val analytics = RemoteUsageAnalytics(range = "90d", totalSessions30d = 8)
        assertEquals("90일 세션 8개", analyticsSessionCount(analytics, true))
        assertEquals("90d: 8 sessions", analyticsSessionCount(analytics, false))
        assertEquals("1년 세션 8개", analyticsSessionCount(analytics.copy(range = "365d"), true))
        assertEquals("1y: 8 sessions", analyticsSessionCount(analytics.copy(range = "365d"), false))
        assertEquals("전체 세션 8개", analyticsSessionCount(analytics.copy(range = "all"), true))
        assertEquals("All: 1 session", analyticsSessionCount(analytics.copy(range = "all", totalSessions30d = 1), false))
    }

    @Test fun masterSwitchNamesThePhoneAndTelegramInBothLanguages() {
        for (korean in listOf(true, false)) {
            val (title, subtitle) = QuotasFormatting.masterAlertText(korean)
            for (line in listOf(title, subtitle)) {
                assertTrue(line.contains(if (korean) "휴대폰" else "phone"))
                assertTrue(line.contains(if (korean) "텔레그램" else "Telegram"))
            }
        }
    }

    private fun ultraCard(modeField: String = "") = WireJson.decodeFromString<RemoteAccountCard>(
        """{
            "id":"fixture-ultra", "provider":"claude", "provider_name":"Claude", "label":"Test Ultra",
            "tier_label":"Ultra", "monthly_cost":200, "currency":"USD", $modeField
            "windows":[
                {"id":"seven_day_overage_included","label":"Fable Weekly","remaining_percent":0,"window_seconds":604800},
                {"id":"seven_day","label":"Weekly (7d)","remaining_percent":96,"window_seconds":604800}
            ]
        }"""
    )

    private fun ultraRecommendation(modeField: String = "") = WireJson.decodeFromString<RemoteBurnRecommendation>(
        """{
            "account_id":"fixture-ultra", "provider":"claude", "provider_name":"Claude", "label":"Test Ultra",
            "rank":1, "tier_label":"Ultra", $modeField "weekly_remaining":96
        }"""
    )

    @Test fun currentAndLegacyUltraCardsKeepTheCanonicalTier() {
        val current = ultraCard(""""session_5h_mode":"weekly_only",""")
        val legacy = ultraCard()
        val rec = ultraRecommendation()
        assertEquals("weekly_only", current.session5hMode)
        assertNull(legacy.session5hMode)
        for (card in listOf(current, legacy)) {
            assertEquals("Ultra", QuotasFormatting.tierLabel(card, rec.copy(tierLabel = "Max 20x")))
            assertTrue(card.isWeeklyOnly())
        }
        assertEquals("Ultra", QuotasFormatting.tierLabel(null, rec))
        assertTrue(legacy.copy(plan = "Claude Ultra", tierLabel = "").isWeeklyOnly())
        assertFalse(legacy.copy(tierLabel = "Max 20x").isWeeklyOnly())
    }

    @Test fun scopedWindowsNeverTakeAnAggregateRailOrImplyA5hCap() {
        val card = ultraCard()
        val primary = card.windows.first(::isAggregateWeeklyWindow)
        assertEquals("Weekly (7d)", primary.label)
        assertEquals(96.0, primary.remainingPercent!!, 0.0)
        for (scope in listOf("fable", "spark", "sonnet", "opus", "oauth_apps", "cowork", "overage_included")) {
            val weekly = RemoteQuotaWindow("seven_day_$scope", "Weekly (7d)", windowSeconds = 604800uL)
            val session = RemoteQuotaWindow("five_hour_$scope", "5h session", windowSeconds = 18000uL)
            assertTrue(scope, isScopedSecondaryWindow(weekly))
            assertFalse(scope, isAggregateWeeklyWindow(weekly))
            assertFalse(scope, isPrimary5hWindow(session))
        }
        assertFalse(isAggregateWeeklyWindow(RemoteQuotaWindow("extra", "Fable Weekly")))
    }

    @Test fun legacyInferenceRequiresTheRightProviderWindowsAndYieldsToExplicitModes() {
        val legacy = ultraCard()
        val codex = legacy.copy(provider = Provider.Codex, tierLabel = "Pro")
        val session = RemoteQuotaWindow("five_hour", "Rolling quota")
        assertTrue(isPrimary5hWindow(session))
        assertFalse(legacy.copy(windows = legacy.windows + session).isWeeklyOnly())
        assertTrue(codex.isWeeklyOnly())
        assertFalse(codex.copy(windows = codex.windows + session).isWeeklyOnly())
        assertFalse(codex.copy(windows = listOf(codex.windows.first())).isWeeklyOnly())
        assertFalse(legacy.copy(provider = Provider.Antigravity).isWeeklyOnly())
        for (mode in listOf("capped", "unknown")) {
            assertFalse(legacy.copy(session5hMode = mode).isWeeklyOnly())
            assertFalse(ultraRecommendation().copy(session5hMode = mode).isWeeklyOnly())
        }
        assertTrue(legacy.copy(tierLabel = "Other", session5hMode = "weekly_only", windows = listOf(session)).isWeeklyOnly())
    }

    @Test fun recommendationFallbackDistinguishesWeeklyOnlyMissingAndCappedSessions() {
        val current = ultraRecommendation(""""session_5h_mode":"weekly_only",""")
        val legacy = ultraRecommendation()
        assertEquals("weekly_only", current.session5hMode)
        assertNull(legacy.session5hMode)
        for (rec in listOf(current, legacy, current.copy(sessionRemaining = 40.0))) {
            assertTrue(rec.isWeeklyOnly())
            assertEquals("Weekly only · 7d 96%", formatRecommendationFallbackQuota(rec, "Weekly only"))
            assertEquals("주간 전용 · 7d 96%", formatRecommendationFallbackQuota(rec, "주간 전용"))
        }
        val max = legacy.copy(tierLabel = "Max 5x", session5hMode = "capped", sessionRemaining = 40.0, weeklyRemaining = 80.0)
        assertEquals("5h 40% · 7d 80%", formatRecommendationFallbackQuota(max, "Weekly only"))
        assertEquals("7d 80%", formatRecommendationFallbackQuota(max.copy(sessionRemaining = null), "Weekly only"))
        assertFalse(legacy.copy(sessionRemaining = 0.0).isWeeklyOnly())
        assertEquals("7d —", formatRecommendationFallbackQuota(legacy.copy(session5hMode = "unknown", weeklyRemaining = null), "Weekly only"))
    }

    @Test fun pacePinRoundsInsideTheRailAndKeepsBothEdgesVisible() {
        assertEquals(3, QuotasFormatting.pacePin(1.0, 604800.0))
        assertEquals(50, QuotasFormatting.pacePin(302400.0, 604800.0))
        assertEquals(51, QuotasFormatting.pacePin(505.0, 1000.0))
        assertEquals(97, QuotasFormatting.pacePin(17999.0, 18000.0))
    }

    @Test fun stoppedMissingAndInvalidWindowClocksHaveNoPin() {
        listOf(-1.0, 0.0, 100.0, 101.0, Double.NaN, Double.POSITIVE_INFINITY).forEach {
            assertNull(QuotasFormatting.pacePin(it, 100.0))
        }
        listOf(0.0, -1.0, Double.NaN, Double.POSITIVE_INFINITY).forEach {
            assertNull(QuotasFormatting.pacePin(1.0, it))
        }
    }

    @Test fun dDayUsesTheDeviceCalendarAtMidnightAndAcrossYearBoundaries() {
        val seoul = ZoneId.of("Asia/Seoul")
        val before = Instant.parse("2025-12-31T14:59:59Z")
        val after = before.plusSeconds(1)
        assertEquals("D-1", QuotasFormatting.dayBadge(QuotasFormatting.calendarDays(before, after, seoul)))
        assertEquals("D-Day", QuotasFormatting.dayBadge(QuotasFormatting.calendarDays(before, after, ZoneId.of("UTC"))))
        assertEquals("D+1", QuotasFormatting.dayBadge(QuotasFormatting.calendarDays(after, before, seoul)))
        assertEquals(after, QuotasFormatting.instant("2026-01-01", seoul))
        assertEquals(after, QuotasFormatting.instant("2026-01-01T00:00:00+09:00", seoul))
    }

    @Test fun renewalKeepsTheBillingDayWhileResetsKeepTheirTime() {
        val at = "2026-12-31T12:00:00+00:00"
        val renewal = RemoteTimelineEvent("ren", "renewal", at, title = "Renewal")
        val reset = renewal.copy(id = "reset", kind = "weekly_reset")
        val timeline = timelineWithWindows(RemoteQuotas(at, timeline = listOf(renewal, reset)))
        assertEquals(listOf("2026-12-31", at), timeline.map { it.at })
        for (zone in listOf(ZoneId.of("Asia/Seoul"), ZoneId.of("Pacific/Auckland"))) {
            val day = requireNotNull(QuotasFormatting.instant(timeline.first().at, zone))
            val last = LocalDate.of(2027, 1, 1).atStartOfDay(zone).toInstant().minusSeconds(1)
            assertEquals(0L, QuotasFormatting.calendarDays(last, day, zone))
        }
    }

    @Test fun dstShortAndLongDaysEachCountAsOneCalendarDay() {
        val ny = ZoneId.of("America/New_York")
        for ((start, end) in listOf("2026-03-08" to "2026-03-09", "2026-11-01" to "2026-11-02")) {
            assertEquals(1L, QuotasFormatting.calendarDays(
                QuotasFormatting.instant(start, ny)!!, QuotasFormatting.instant(end, ny)!!, ny))
        }
        for (invalid in listOf(null, "", "bad-date", "2026-02-30")) {
            assertNull(QuotasFormatting.instant(invalid, ny))
        }
    }

    @Test fun heatUsesWebThresholdsAndUrgencySuppliesAMinimum() {
        val cases = listOf(-1.0 to 0, 19.99 to 0, 20.0 to 1, 31.99 to 1, 32.0 to 2,
            47.99 to 2, 48.0 to 3, 64.99 to 3, 65.0 to 4, 120.0 to 4)
        for ((score, level) in cases) {
            assertEquals(level, QuotasFormatting.heatLevel(score, false))
            assertEquals(maxOf(2, level), QuotasFormatting.heatLevel(score, true))
        }
    }

    @Test fun tokensRoundAtWebBoundariesAndPreserveUnknownVersusZero() {
        assertEquals("—", QuotasFormatting.tokens(null))
        val cases = mapOf(0uL to "0", 999uL to "999", 1000uL to "1K", 1500uL to "2K",
            999499uL to "999K", 999500uL to "1M", 2500000uL to "3M",
            999499999uL to "999M", 999500000uL to "1.0B", 1250000000uL to "1.3B",
            ULong.MAX_VALUE to "18446744073.7B")
        cases.forEach { (n, label) -> assertEquals(label, QuotasFormatting.tokens(n)) }
    }

    @Test fun sparseHistoryPreservesEmptyDaysAndIgnoresBucketsOutsideTheWeek() {
        val history = listOf(
            RemoteDailyTokenBucket("2026-01-01", 3uL), RemoteDailyTokenBucket("2025-12-24", 8uL),
            RemoteDailyTokenBucket("2025-12-28", 2uL), RemoteDailyTokenBucket("2026-01-03", 9uL),
        )
        val days = QuotasFormatting.sevenDayHistory(history, LocalDate.parse("2026-01-02"))
        assertEquals("2025-12-27", days.first().date)
        assertEquals("2026-01-02", days.last().date)
        assertEquals(listOf(0uL, 2uL, 0uL, 0uL, 0uL, 3uL, 0uL), days.map { it.tokens })
    }

    @Test fun chartTouchesSelectTheNearestCenterIncludingBothEdges() {
        for ((x, index) in listOf(-20f to 0, 0f to 0, 24.9f to 0, 25f to 1, 50f to 2, 99f to 3, 120f to 3)) {
            assertEquals(index, QuotasFormatting.nearestBucket(x, 100, 4))
        }
        assertEquals(0, QuotasFormatting.nearestBucket(99f, 100, 1))
        assertNull(QuotasFormatting.nearestBucket(1f, 0, 4))
        assertNull(QuotasFormatting.nearestBucket(1f, 100, 0))
        assertNull(QuotasFormatting.nearestBucket(Float.NaN, 100, 4))
    }

    @Test fun privacyUsesStudioMaskForStandaloneEmail() {
        assertEquals("al•••@e•••.org", QuotasFormatting.maskLabel("alex@example.org", true))
        assertEquals("이수•••@회•••.kr", QuotasFormatting.maskLabel("이수진@회사.kr", true))
        assertEquals("", QuotasFormatting.maskLabel("", true))
    }

    @Test fun projectsPlainAccountNamesAndMixedIdentitiesGetOpaqueStableAliases() {
        val labels = listOf("/work/팀/비공개", "Finance", "Finance <alex@example.org>", "client@example.org/private")
        val masked = labels.map { QuotasFormatting.maskLabel(it, true) }
        assertEquals(masked.size, masked.distinct().size)
        labels.zip(masked).forEach { (label, alias) ->
            assertTrue(alias.matches(Regex("""••• #[0-9A-Z]+""")))
            assertEquals(alias, QuotasFormatting.maskLabel(label, true))
            assertEquals(label, QuotasFormatting.maskLabel(label, false))
        }
        assertEquals("alex@example.org", QuotasFormatting.maskLabel("alex@example.org", false))
    }

    @Test fun disambiguatedMaskMapPreventsAccountLabelCollisionsAcrossDomainsAndPrefixes() {
        val labels = listOf(
            "alex@gmail.com",
            "alexwork@gmail.com",
            "alex@acme.co.kr",
            "team@corp.co.kr",
            "team@othercorp.co.kr",
        )
        val map = QuotasFormatting.disambiguatedMaskMap(labels)
        val outputs = labels.map { map.getValue(it) }
        assertEquals("Every distinct account must produce a distinct privacy mask", labels.size, outputs.distinct().size)
        assertTrue(map.getValue("alex@gmail.com").endsWith("@gmail"))
        assertTrue(map.getValue("alex@acme.co.kr").contains("@work"))
    }

    @Test fun perksAreOptionalNullableAndForwardCompatible() {
        assertNull("old servers omit perks", ultraCard().perks)
        assertNull("explicit null decodes", ultraCard(""""perks":null,""").perks)

        val forward = ultraCard(""""perks":[{"title":"API Credits","future_field":1}],""").perks
        assertNotNull(forward)
        assertEquals(1, forward!!.size)
        val perk = forward.single()
        assertEquals("API Credits", perk.title)
        assertEquals("", perk.id)
        assertEquals("", perk.summary)
        assertEquals("available", perk.availability)
        assertFalse(perk.resetsMonthly)
        assertFalse(perk.requiresClaim)
        assertFalse(perk.claimed)
        assertNull(perk.estimatedMonthlyUsd)

        val full = ultraCard(
            """"perks":[{"id":"google_api_credits","title":"Credits","summary":"Monthly","availability":"caveat",
                "resets_monthly":true,"requires_claim":true,"claimed":true,"estimated_monthly_usd":10.0}],"""
        ).perks!!.single()
        assertEquals(RemotePerk("google_api_credits", "Credits", "Monthly", "caveat", true, true, true, 10.0), full)
    }

    @Test fun verticalConsoleColumnMathAdaptsToAccountCountAndFontScale() {
        assertEquals(1, VerticalQuotaFormatting.consoleColumnsPerRow(1))
        assertEquals(3, VerticalQuotaFormatting.consoleColumnsPerRow(3))
        assertEquals(5, VerticalQuotaFormatting.consoleColumnsPerRow(5))
        assertEquals(3, VerticalQuotaFormatting.consoleColumnsPerRow(5, fontScale = 1.15f))
        assertEquals(3, VerticalQuotaFormatting.consoleColumnsPerRow(6))
        assertEquals(4, VerticalQuotaFormatting.consoleColumnsPerRow(7))
        assertEquals(4, VerticalQuotaFormatting.consoleColumnsPerRow(8))
        assertEquals(3, VerticalQuotaFormatting.consoleColumnsPerRow(7, fontScale = 1.4f))
    }

    @Test fun verticalChannelLabelsDisambiguateSiblingsAndMaskInPrivacyMode() {
        // Stable by account ID even when input order changes on refresh!
        val slotsOrder1 = VerticalQuotaFormatting.slotLetters(
            listOf("c2" to Provider.Codex, "c1" to Provider.Codex, "cl1" to Provider.Claude)
        )
        val slotsOrder2 = VerticalQuotaFormatting.slotLetters(
            listOf("c1" to Provider.Codex, "cl1" to Provider.Claude, "c2" to Provider.Codex)
        )
        assertEquals(slotsOrder1, slotsOrder2)
        assertEquals("A", slotsOrder1["c1"])
        assertEquals("B", slotsOrder1["c2"])
        assertEquals("A", slotsOrder1["cl1"])

        // Single account in provider shows clean tier; privacy always returns slot letter (zero PII!)
        assertEquals("Max 20x", VerticalQuotaFormatting.channelShortLabel("alex@example.com", "Claude Max 20x $200", "A", 1, privacy = false))
        assertEquals("A", VerticalQuotaFormatting.channelShortLabel("alex@example.com", "Claude Max 20x $200", "A", 1, privacy = true))

        // Duplicate email local parts across domains disambiguate cleanly
        val siblings = listOf("alex@gmail.com", "alex@acme.co.kr")
        val a = VerticalQuotaFormatting.channelShortLabel("alex@gmail.com", "Pro Max", "A", 2, privacy = false, siblingRawLabels = siblings)
        val b = VerticalQuotaFormatting.channelShortLabel("alex@acme.co.kr", "Pro", "B", 2, privacy = false, siblingRawLabels = siblings)
        assertEquals("gmail", a)
        assertEquals("acme", b)

        // Post-shortening collisions ("abcdefgh1" vs "abcdefgh2", "Work Personal" vs "Work Business") get slot suffixes
        val longEmails = VerticalQuotaFormatting.assignProviderShortLabels(
            listOf(Triple("e1", "abcdefgh1@gmail.com", "Pro"), Triple("e2", "abcdefgh2@gmail.com", "Pro")),
            mapOf("e1" to "A", "e2" to "B"),
            privacy = false,
        )
        assertEquals(2, longEmails.values.distinct().size)

        val workNames = VerticalQuotaFormatting.assignProviderShortLabels(
            listOf(Triple("w1", "Work Personal", "Pro"), Triple("w2", "Work Business", "Pro")),
            mapOf("w1" to "A", "w2" to "B"),
            privacy = false,
        )
        assertEquals(2, workNames.values.distinct().size)
    }

    @Test fun dualPoolAntigravitySelectsUsableRecommendedWindowAndNearestReset() {
        val exhaustedGemini5h = RemoteQuotaWindow("gemini_5h", "Gemini 5h", remainingPercent = 0.0, windowSeconds = 18000uL, resetsAt = "2026-12-12T13:00:00Z")
        val exhaustedGemini7d = RemoteQuotaWindow("gemini_7d", "Gemini Weekly", remainingPercent = 0.0, windowSeconds = 604800uL, resetsAt = "2026-12-12T10:30:00Z")
        val usableClaude5h = RemoteQuotaWindow("claude_5h", "Claude 5h", remainingPercent = 100.0, windowSeconds = 18000uL, resetsAt = "2026-12-12T15:00:00Z")
        val usableClaude7d = RemoteQuotaWindow("claude_7d", "Claude Weekly", remainingPercent = 75.0, windowSeconds = 604800uL, resetsAt = "2026-12-12T10:30:00Z")
        val card = RemoteAccountCard(
            id = "ag1", provider = Provider.Antigravity, providerName = "Antigravity",
            label = "ag@example.com", tierLabel = "Ultra",
            windows = listOf(exhaustedGemini5h, exhaustedGemini7d, usableClaude5h, usableClaude7d),
        )
        val rec = RemoteBurnRecommendation(
            rank = 1, accountId = "ag1", provider = Provider.Antigravity, providerName = "Antigravity",
            label = "ag@example.com", tierLabel = "Ultra", weeklyRemaining = 75.0, sessionRemaining = 100.0,
        )
        val now = Instant.parse("2026-12-12T10:00:00Z")
        assertEquals(usableClaude5h to usableClaude7d, primaryWindows(card, rec, now))
        assertEquals(
            "2026-12-12T10:30:00Z",
            nearestResetIso(usableClaude7d, usableClaude5h, weeklyOnly = false, sessionIdle = false, sessionLeft = 100.0),
        )

        // Same-pool pairing without recommendation: never mixes Claude 7D (90%) with Gemini 5H (100%)
        val mixedPoolCard = card.copy(
            windows = listOf(
                RemoteQuotaWindow("agy-0-1-gemini-session", "Gemini Session (5h)", remainingPercent = 100.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", remainingPercent = 54.0, windowSeconds = 604800uL),
                RemoteQuotaWindow("agy-1-1-3p-session", "Claude (3P) Session (5h)", remainingPercent = 80.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", remainingPercent = 90.0, windowSeconds = 604800uL),
            )
        )
        assertEquals(mixedPoolCard.windows[0] to mixedPoolCard.windows[1], primaryWindows(mixedPoolCard, null))

        // When Gemini 5H hits 0% (even with Gemini 7D at 54%), switches atomic pair to Claude (3P)
        val gemini5hEmpty = mixedPoolCard.copy(
            windows = listOf(
                RemoteQuotaWindow("agy-0-1-gemini-session", "Gemini Session (5h)", remainingPercent = 0.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", remainingPercent = 54.0, windowSeconds = 604800uL),
            ) + mixedPoolCard.windows.drop(2)
        )
        assertEquals(mixedPoolCard.windows[2] to mixedPoolCard.windows[3], primaryWindows(gemini5hEmpty, null))
    }

    @Test fun orderQuotaWindowsPlaces5hBefore7dWithinPrimaryAndScopedFamilies() {
        val agy = orderQuotaWindows(
            listOf(
                RemoteQuotaWindow("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", remainingPercent = 77.0, windowSeconds = 604800uL),
                RemoteQuotaWindow("agy-0-1-gemini-session", "Gemini Session (5h)", remainingPercent = 100.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", remainingPercent = 80.0, windowSeconds = 604800uL),
                RemoteQuotaWindow("agy-1-1-3p-session", "Claude (3P) Session (5h)", remainingPercent = 95.0, windowSeconds = 18000uL),
            )
        )
        assertEquals(
            listOf("Gemini Session (5h)", "Gemini Weekly (7d)", "Claude (3P) Session (5h)", "Claude (3P) Weekly (7d)"),
            agy.map { it.label },
        )

        val codex = orderQuotaWindows(
            listOf(
                RemoteQuotaWindow("codex-primary", "Session (5h)", remainingPercent = 85.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("codex-secondary", "Weekly (7d)", remainingPercent = 60.0, windowSeconds = 604800uL),
                RemoteQuotaWindow("codex-add-0-p", "Codex Spark Session", remainingPercent = 100.0, windowSeconds = 18000uL),
                RemoteQuotaWindow("codex-add-0-s", "Codex Spark Weekly", remainingPercent = 90.0, windowSeconds = 604800uL),
            )
        )
        assertEquals(
            listOf("Session (5h)", "Weekly (7d)", "Codex Spark Session", "Codex Spark Weekly"),
            codex.map { it.label },
        )
    }

    @Test fun compactCountdownProducesShortNonWrappingDurations() {
        val now = Instant.parse("2026-12-12T10:00:00Z")
        assertEquals("45m", VerticalQuotaFormatting.compactCountdown("2026-12-12T10:45:00Z", now))
        assertEquals("2h05", VerticalQuotaFormatting.compactCountdown("2026-12-12T12:05:00Z", now))
        assertEquals("3d6h", VerticalQuotaFormatting.compactCountdown("2026-12-15T16:00:00Z", now))
    }

    @Test fun compactWindowLabelsAndRoiCeilingScaleCleanly() {
        assertEquals("7D", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("w", "7d Weekly"), isWeeklyPrimary = true))
        assertEquals("5H", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("s", "5h Session"), isSessionPrimary = true))
        assertEquals("Spark 7D", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("sp7", "GPT-5.3-Codex-Spark 7d")))
        assertEquals("Spark 5H", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("sp5", "Codex Spark 5h")))
        assertEquals("Review", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("cr", "Code Review")))
        assertEquals("Opus", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("op", "Claude Opus 7d")))
        assertEquals("Sonnet", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("sn", "Claude Sonnet 7d")))
        assertEquals("Gem Pro", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("gp", "Gemini 3.1 Pro (High)")))
        assertEquals("Claude", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("cl", "Claude / GPT-OSS")))
        assertEquals("Claude 5H", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("c5", "Claude (3P) Session (5h)")))
        assertEquals("Claude 7D", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("c7", "Claude (3P) Weekly (7d)")))
        assertEquals("Gemini 5H", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("g5", "Gemini Session (5h)")))
        assertEquals("Gemini 7D", VerticalQuotaFormatting.compactWindowLabel(RemoteQuotaWindow("g7", "Gemini Weekly (7d)")))

        assertEquals(125.0, VerticalQuotaFormatting.roiAxisCeiling(64.0), 0.001)
        assertEquals(125.0, VerticalQuotaFormatting.roiAxisCeiling(100.0), 0.001)
        assertEquals(150.0, VerticalQuotaFormatting.roiAxisCeiling(130.0), 0.001)
        assertEquals(200.0, VerticalQuotaFormatting.roiAxisCeiling(180.0), 0.001)
        assertEquals(250.0, VerticalQuotaFormatting.roiAxisCeiling(195.0), 0.001)
        assertEquals(250.0, VerticalQuotaFormatting.roiAxisCeiling(196.0), 0.001)
        assertEquals(250.0, VerticalQuotaFormatting.roiAxisCeiling(200.0), 0.001)
        assertEquals(300.0, VerticalQuotaFormatting.roiAxisCeiling(235.0), 0.001)
    }

    @Test fun searchHighlightRangesMatchKoreanNfcNfdAndMultiTerms() {
        val ranges = com.nocap.mobile.ui.SearchHighlightRules.ranges("…무선 디버깅 열어놓았는데 그건 안돼…", "무선 디버깅")
        assertEquals(2, ranges.size)
        assertEquals("무선", "…무선 디버깅 열어놓았는데 그건 안돼…".substring(ranges[0]))
        assertEquals("디버깅", "…무선 디버깅 열어놓았는데 그건 안돼…".substring(ranges[1]))

        // Regression: Turkish dotted İ lowercase expansion before an emoji surrogate pair must keep exact UTF-16 range!
        val turkishEmoji = "İ😀Z"
        val emojiRanges = com.nocap.mobile.ui.SearchHighlightRules.ranges(turkishEmoji, "😀")
        assertEquals(1, emojiRanges.size)
        assertEquals("😀", turkishEmoji.substring(emojiRanges[0]))

        // Regression: SessionSearchUiState never returns hits from a previous query or different provider filter
        val state = com.nocap.mobile.ui.SessionSearchUiState(
            query = "alpha",
            provider = Provider.Codex,
            hits = listOf(RemoteSessionSearchHit(kind = "session", provider = Provider.Codex, sessionId = "s1", title = "A")),
        )
        assertEquals(1, state.hitsForQuery("alpha", Provider.Codex).size)
        assertTrue(state.hitsForQuery("beta", Provider.Codex).isEmpty())
        assertTrue(state.hitsForQuery("alpha", Provider.Claude).isEmpty())
        assertTrue(state.hitsForQuery("alpha", null).isEmpty())

        val envelope = WireJson.decodeFromString<SessionSearchEnvelope>(
            """{"ok":true,"search":{"query":"세로 바","truncated":false,"hits":[{"kind":"session","provider":"codex","session_id":"s1","title":"Demo","match_role":"user","match_snippet":"세로 바로 바꿔줘","match_count":2}]}}"""
        )
        assertTrue(envelope.ok)
        assertEquals(1, envelope.search?.hits?.size)
        assertEquals("codex:s1", envelope.search?.hits?.first()?.sessionKey)
        assertEquals("user", envelope.search?.hits?.first()?.matchRole)
    }
}
