package com.nocap.mobile

import com.nocap.mobile.core.*
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.quotas.VerticalQuotaFormatting
import com.nocap.mobile.ui.quotas.nearestResetIso
import com.nocap.mobile.ui.quotas.primarySessionWindow
import com.nocap.mobile.ui.quotas.primaryWeeklyWindow
import java.time.Instant
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.ZoneOffset
import java.util.IdentityHashMap
import java.util.Locale
import java.util.Random
import java.util.TimeZone
import java.util.UUID
import org.junit.Assert.*
import org.junit.Test

/**
 * Exhaustive permutation, boundary, and deterministic seeded fuzz/property suite for:
 * (A) QuotaModels.kt & QuotaInstruments.kt window ordering, pool pairing, and weekly-only classification;
 * (B) BankedResetReminderRules DST/timezone shifts, forward/backward TIME_SET clock jumps, ±4m expiry jitter
 *     around 10m deduplication buckets, 64-OS-alarm cap prioritization, subscription-cutoff < auto-redeem
 *     trigger ordering, and lockscreen/privacy (quotasPrivacy = true) zero-leak invariants.
 */
class WindowOrderAndReminderFuzzTest {

    // ── (A) Window ordering: helpers ─────────────────────────────────────────

    private val w1_5h = 18_000uL
    private val w1_7d = 604_800uL

    private fun w1_win(
        id: String, label: String, seconds: ULong? = null, left: Double? = null, resetsAt: String? = null,
    ) = RemoteQuotaWindow(id, label, remainingPercent = left, windowSeconds = seconds, resetsAt = resetsAt)

    private fun w1_card(
        provider: Provider, windows: List<RemoteQuotaWindow>, tier: String = "Pro", mode: String? = null,
    ) = RemoteAccountCard(
        id = "w1", provider = provider, providerName = provider.label, label = "w1@example.com",
        tierLabel = tier, windows = windows, session5hMode = mode,
    )

    private fun w1_rec(
        provider: Provider, tier: String, session: Double?, weekly: Double?, mode: String? = null,
    ) = RemoteBurnRecommendation(
        rank = 1, accountId = "w1", provider = provider, providerName = provider.label, label = "w1@example.com",
        tierLabel = tier, sessionRemaining = session, weeklyRemaining = weekly, session5hMode = mode,
    )

    /**
     * A window and the place it should get, written by hand so no check reuses the code under test.
     * Tier: 0 primary, 1 scoped, 2 extra usage. Cadence: 0 = 5h, 1 = in between, 2 = weekly, 3 = unknown.
     */
    private class w1_Spec(val tier: Int, val family: String, val cadence: Int, val window: RemoteQuotaWindow) {
        override fun toString() = "${window.id}|${window.label}|${window.windowSeconds}"
    }

    private fun w1_spec(tier: Int, family: String, cadence: Int, id: String, label: String, seconds: ULong? = null) =
        w1_Spec(tier, family, cadence, w1_win(id, label, seconds))

    private fun <T> w1_permutations(items: List<T>): List<List<T>> {
        if (items.size <= 1) return listOf(items)
        return w1_permutations(items.drop(1)).flatMap { rest ->
            (0..rest.size).map { at -> rest.toMutableList().apply { add(at, items.first()) } }
        }
    }

    /** Every arrival order of [items], checked to be n! distinct ones. */
    private fun <T> w1_arrivals(items: List<T>): List<List<T>> {
        val all = w1_permutations(items)
        assertEquals((1..items.size).fold(1) { n, k -> n * k }, all.distinct().size)
        return all
    }

    private fun w1_assertEveryArrival(
        windows: List<RemoteQuotaWindow>, expected: List<String>, key: (RemoteQuotaWindow) -> String = { it.id },
    ) {
        for (arrival in w1_arrivals(windows)) {
            assertEquals("arrived as ${arrival.map(key)}", expected, orderQuotaWindows(arrival).map(key))
        }
    }

    private fun w1_expected(arrival: List<w1_Spec>): List<w1_Spec> {
        fun tier(n: Int) = arrival.filter { it.tier == n }
        val scoped = tier(1)
        val families = scoped.map { it.family }.distinct()
        return tier(0).sortedBy { it.cadence } +
            families.flatMap { name -> scoped.filter { it.family == name }.sortedBy { it.cadence } } +
            tier(2).sortedBy { it.cadence }
    }

    /** Looks results up by instance, so duplicates and ties are checked exactly. */
    private fun w1_ordered(arrival: List<w1_Spec>): List<w1_Spec> {
        val specs = IdentityHashMap<RemoteQuotaWindow, w1_Spec>()
        for (spec in arrival) specs[spec.window] = spec
        return orderQuotaWindows(arrival.map { it.window }).map { specs.getValue(it) }
    }

    private fun w1_assertModel(specs: List<w1_Spec>) {
        for (arrival in w1_arrivals(specs)) assertEquals(w1_expected(arrival), w1_ordered(arrival))
    }

    /** [other] arrives between the two, so it only ends up last if [five] and [seven] share a family. */
    private fun w1_assertOneFamily(five: RemoteQuotaWindow, seven: RemoteQuotaWindow, other: RemoteQuotaWindow) {
        for (arrival in listOf(listOf(seven, other, five), listOf(five, other, seven))) {
            assertEquals(listOf(five, seven, other), orderQuotaWindows(arrival))
        }
    }

    private fun w1_kinds(w: RemoteQuotaWindow) =
        listOf(isPrimary5hWindow(w), isAggregateWeeklyWindow(w), isScopedSecondaryWindow(w)).count { it }

    // ── Antigravity: two pools ───────────────────────────────────────────────

    private val w1_dualPoolOrder =
        listOf("Gemini Session (5h)", "Gemini Weekly (7d)", "Claude (3P) Session (5h)", "Claude (3P) Weekly (7d)")

    /** [ids] are for Gemini weekly, Gemini session, Claude weekly and Claude session, in that order. */
    private fun w1_dualPool(ids: List<String>, timed: Boolean) = listOf(
        w1_win(ids[0], "Gemini Weekly (7d)", w1_7d.takeIf { timed }),
        w1_win(ids[1], "Gemini Session (5h)", w1_5h.takeIf { timed }),
        w1_win(ids[2], "Claude (3P) Weekly (7d)", w1_7d.takeIf { timed }),
        w1_win(ids[3], "Claude (3P) Session (5h)", w1_5h.takeIf { timed }),
    )

    private fun w1_assertDualPool(ids: List<String>) {
        for (timed in listOf(true, false)) {
            w1_assertEveryArrival(w1_dualPool(ids, timed), w1_dualPoolOrder) { it.label }
        }
    }

    @Test fun antigravityWithAgyIdsIsGeminiThenClaudeForAll24Arrivals() {
        w1_assertDualPool(
            listOf("agy-0-0-gemini-weekly", "agy-0-1-gemini-session", "agy-1-0-3p-weekly", "agy-1-1-3p-session")
        )
    }

    @Test fun antigravityWithoutAgyIdsSortsFromLabelsForAll24Arrivals() {
        w1_assertDualPool(listOf("w-1", "w-2", "w-3", "w-4"))
    }

    @Test fun antigravityPoolsSortFromSecondsWhenLabelsNameOnlyThePool() {
        w1_assertEveryArrival(
            listOf(
                w1_win("g7", "Gemini", w1_7d), w1_win("g5", "Gemini", w1_5h),
                w1_win("c7", "Claude (3P)", w1_7d), w1_win("c5", "Claude (3P)", w1_5h),
            ),
            listOf("g5", "g7", "c5", "c7"),
        )
    }

    @Test fun geminiLeadsEvenWhenItsPoolIsAgyGroupOne() {
        w1_assertDualPool(
            listOf("agy-1-0-gemini-weekly", "agy-1-1-gemini-session", "agy-0-0-3p-weekly", "agy-0-1-3p-session")
        )
        w1_assertDualPool(listOf("agy-1-0-a", "agy-1-1-b", "agy-0-0-c", "agy-0-1-d"))
    }

    @Test fun unnamedAgyPoolsFollowTheirGroupNumber() {
        for ((five, seven) in listOf("Session (5h)" to "Weekly (7d)", "" to "")) {
            w1_assertEveryArrival(
                listOf(
                    w1_win("agy-1-0-w", seven, w1_7d), w1_win("agy-1-1-s", five, w1_5h),
                    w1_win("agy-0-0-w", seven, w1_7d), w1_win("agy-0-1-s", five, w1_5h),
                ),
                listOf("agy-0-1-s", "agy-0-0-w", "agy-1-1-s", "agy-1-0-w"),
            )
        }
    }

    // ── Codex and Codex Spark ────────────────────────────────────────────────

    private fun w1_codex(spark5h: RemoteQuotaWindow, spark7d: RemoteQuotaWindow) = listOf(
        spark7d, w1_win("codex-secondary", "Weekly (7d)", w1_7d),
        spark5h, w1_win("codex-primary", "Session (5h)", w1_5h),
    )

    @Test fun codexSparkWithAddIdsStaysBelowThePrimaryPairForAll24Arrivals() {
        val names = listOf(
            "Codex Spark 5h" to "Codex Spark 7d",
            "Codex Spark Session" to "Codex Spark Weekly",
            "" to "",
        )
        for ((five, seven) in names) {
            w1_assertEveryArrival(
                w1_codex(w1_win("codex-add-0-p", five, w1_5h), w1_win("codex-add-0-s", seven, w1_7d)),
                listOf("codex-primary", "codex-secondary", "codex-add-0-p", "codex-add-0-s"),
            )
        }
    }

    @Test fun codexSparkFoundByLabelStaysBelowThePrimaryPairForAll24Arrivals() {
        val names = listOf(
            "Codex Spark 5h" to "Codex Spark 7d",
            "Codex Spark Session" to "Codex Spark Weekly",
            "GPT-5.3-Codex-Spark 5h" to "GPT-5.3-Codex-Spark (Weekly)",
        )
        for ((five, seven) in names) for (timed in listOf(true, false)) {
            w1_assertEveryArrival(
                w1_codex(
                    w1_win("limit-5", five, w1_5h.takeIf { timed }),
                    w1_win("limit-7", seven, w1_7d.takeIf { timed }),
                ),
                listOf("codex-primary", "codex-secondary", "limit-5", "limit-7"),
            )
        }
    }

    @Test fun everyCodexAddLimitIsOneFamilyForAll720Arrivals() {
        w1_assertModel(
            listOf(
                w1_spec(0, "", 0, "codex-primary", "Session (5h)", w1_5h),
                w1_spec(0, "", 2, "codex-secondary", "Weekly (7d)", w1_7d),
                w1_spec(1, "spark", 2, "codex-add-0-s", "Codex Spark Weekly", w1_7d),
                w1_spec(1, "spark", 0, "codex-add-0-p", "Codex Spark Session", w1_5h),
                w1_spec(1, "review", 2, "codex-add-1-s", "Code Review", w1_7d),
                w1_spec(1, "review", 0, "codex-add-1-p", "Code Review", w1_5h),
            )
        )
    }

    // ── Claude: several model families and extra usage ───────────────────────

    @Test fun claudeOpusAndSonnetPairsFollowFirstSeenOrderForAll5040Arrivals() {
        w1_assertModel(
            listOf(
                w1_spec(0, "", 0, "five_hour", "Session (5h)", w1_5h),
                w1_spec(0, "", 2, "seven_day", "Weekly (7d)", w1_7d),
                w1_spec(1, "opus", 0, "five_hour_opus", "Claude Opus 5h", w1_5h),
                w1_spec(1, "opus", 2, "seven_day_opus", "Claude Opus Weekly", w1_7d),
                w1_spec(1, "sonnet", 0, "five_hour_sonnet", "Claude Sonnet 5h", w1_5h),
                w1_spec(1, "sonnet", 2, "seven_day_sonnet", "Claude Sonnet Weekly", w1_7d),
                w1_spec(2, "", 3, "claude-extra-usage", "Extra Usage"),
            )
        )
    }

    @Test fun fableAndOpusSitBetweenThePrimaryPairAndExtraUsageForAll120Arrivals() {
        val scoped = setOf("seven_day_overage_included", "seven_day_opus")
        val windows = listOf(
            w1_win("claude-extra-usage", "Extra Usage"),
            w1_win("seven_day_overage_included", "Fable Weekly", w1_7d),
            w1_win("seven_day", "Weekly (7d)", w1_7d),
            w1_win("seven_day_opus", "Claude Opus Weekly", w1_7d),
            w1_win("five_hour", "Session (5h)", w1_5h),
        )
        for (arrival in w1_arrivals(windows)) {
            val families = arrival.map { it.id }.filter { it in scoped }
            assertEquals(
                listOf("five_hour", "seven_day") + families + "claude-extra-usage",
                orderQuotaWindows(arrival).map { it.id },
            )
        }
    }

    @Test fun extraUsageIsLastHoweverItIsSpelled() {
        val weekly = w1_win("seven_day", "Weekly (7d)", w1_7d)
        val fable = w1_win("seven_day_overage_included", "Fable Weekly", w1_7d)
        val spellings = listOf(
            w1_win("claude-extra-usage", "Extra Usage"),
            w1_win("CLAUDE-EXTRA-USAGE", "Overflow"),
            w1_win("credits", "EXTRA USAGE (monthly)", 2_592_000uL),
            w1_win("seven_day_opus_extra", "Claude Opus extra usage", w1_7d),
        )
        for (extra in spellings) for (arrival in w1_arrivals(listOf(extra, fable, weekly))) {
            assertEquals(listOf(weekly, fable, extra), orderQuotaWindows(arrival))
        }
    }

    // ── Cadence, ties and trivial input ──────────────────────────────────────

    @Test fun oneFamilyRuns5hThenMidThenWeeklyThenUnknown() {
        w1_assertEveryArrival(
            listOf(
                w1_win("none", "Codex Spark"), w1_win("week", "Codex Spark", w1_7d),
                w1_win("half", "Codex Spark", 43_200uL), w1_win("five", "Codex Spark", w1_5h),
            ),
            listOf("five", "half", "week", "none"),
        )
        w1_assertEveryArrival(
            listOf(
                w1_win("week", "Weekly (7d)", w1_7d), w1_win("half", "Session (12h)", 43_200uL),
                w1_win("five", "Session (5h)", w1_5h),
            ),
            listOf("five", "half", "week"),
        )
    }

    @Test fun cadenceBoundariesMatchTheClassifiers() {
        val spark = listOf(86_400uL, 21_601uL, 86_399uL, 21_600uL).map { w1_win("s$it", "Codex Spark", it) }
        for (arrival in w1_arrivals(spark)) {
            val between = arrival.map { it.id }.filter { it == "s21601" || it == "s86399" }
            assertEquals(listOf("s21600") + between + "s86400", orderQuotaWindows(arrival).map { it.id })
        }
        fun plain(seconds: ULong) = w1_win("x", "Quota", seconds)
        assertTrue(isPrimary5hWindow(plain(21_600uL)))
        for (seconds in listOf(21_601uL, 86_399uL)) {
            assertFalse(isPrimary5hWindow(plain(seconds)))
            assertFalse(isAggregateWeeklyWindow(plain(seconds)))
        }
        assertTrue(isAggregateWeeklyWindow(plain(86_400uL)))
    }

    @Test fun tiesKeepArrivalOrder() {
        for (label in listOf("Weekly (7d)", "Claude Sonnet Weekly", "Extra Usage")) {
            for (arrival in w1_arrivals(listOf("a", "b", "c").map { w1_win(it, label, w1_7d) })) {
                assertEquals(arrival, orderQuotaWindows(arrival))
            }
        }
    }

    @Test fun shortListsPassThroughAndTheInputIsNotModified() {
        assertEquals(emptyList<RemoteQuotaWindow>(), orderQuotaWindows(emptyList()))
        val one = listOf(w1_win("seven_day_opus", "Claude Opus Weekly", w1_7d))
        assertEquals(one, orderQuotaWindows(one))
        val source = w1_dualPool(listOf("w-1", "w-2", "w-3", "w-4"), timed = true).toMutableList()
        val before = source.toList()
        assertNotEquals(before, orderQuotaWindows(source))
        assertEquals(before, source)
    }

    // ── Grouping one model's 5h and weekly windows ───────────────────────────

    /** Suffixes whose cadence can be read from the label alone. */
    private val w1_read5h =
        listOf(" (5h)", "(5h)", " (Session)", " · 5h", ": session", " - 5h", "/5h", " Session (5h)", "   5H  ")
    private val w1_read7d =
        listOf(" (7d)", "(7d)", " (Weekly)", " · 7d", ": weekly", " - 7d", "/7d", " Weekly (7d)", "   WEEKLY  ")

    /** Suffixes that group correctly but need window_seconds to sort. */
    private val w1_timedOnly5h = listOf(" (5-hour)", " (5 hour)", " 5-hour", " 5 hour", " 5_hour", "_five_hour")
    private val w1_timedOnly7d = listOf(" (7-day)", " (7 day)", " 7-day", " 7 day", " 7_day", "_seven_day")

    @Test fun everyCadenceSpellingOfOneModelJoinsOneFamily() {
        val other = w1_win("s7", "Claude Sonnet Weekly", w1_7d)
        for (five in w1_read5h + w1_timedOnly5h) for (seven in w1_read7d + w1_timedOnly7d) {
            w1_assertOneFamily(
                w1_win("o5", "Claude Opus$five", w1_5h), w1_win("o7", "Claude Opus$seven", w1_7d), other,
            )
        }
    }

    @Test fun labelCadenceAloneSortsWhenSecondsAreMissing() {
        val other = w1_win("s7", "Claude Sonnet Weekly")
        for (five in w1_read5h) for (seven in w1_read7d) {
            w1_assertOneFamily(w1_win("o5", "Claude Opus$five"), w1_win("o7", "Claude Opus$seven"), other)
        }
    }

    @Test fun blankOrCadenceOnlyLabelsGroupByTheModelInTheId() {
        val ids5h = listOf("five_hour_opus", "five-hour-opus", "session_opus", "opus_five_hour", "opus-5h")
        val ids7d = listOf("seven_day_opus", "seven-day-opus", "weekly_opus", "opus_seven_day", "opus-7d")
        val labels = listOf(
            "" to "", " - " to " · ", "5h" to "7d", "(Session)" to "(Weekly)", "Session (5h)" to "Weekly (7d)",
        )
        val other = w1_win("seven_day_sonnet", "", w1_7d)
        for (five in ids5h) for (seven in ids7d) for ((label5h, label7d) in labels) {
            w1_assertOneFamily(w1_win(five, label5h, w1_5h), w1_win(seven, label7d, w1_7d), other)
        }
    }

    @Test fun similarModelNamesStaySeparateFamilies() {
        val names = listOf("Claude", "Claude (3P)", "Claude Opus", "Claude Opus 4.1")
        for (a in names) for (b in names) {
            if (a == b) continue
            val arrival = listOf(
                w1_win("a7", "$a Weekly", w1_7d), w1_win("b7", "$b (7d)", w1_7d),
                w1_win("a5", "$a 5h", w1_5h), w1_win("b5", "$b Session", w1_5h),
            )
            assertEquals("$a, $b", listOf("a5", "a7", "b5", "b7"), orderQuotaWindows(arrival).map { it.id })
        }
    }

    @Test fun randomCadenceSuffixChainsStillJoinOneFamily() {
        val random = Random(0x56_2_01L)
        val names = listOf("Claude Opus", "Claude Haiku 4.5", "Fable", "Codex Spark", "Claude (3P)", "GPT-OSS 120B")
        val separators = listOf(" ", " - ", " · ", ": ", "/", "_")
        val words5h = listOf("5h", "(5h)", "Session", "(session)", "5-hour", "(5 hour)", "five_hour")
        val words7d = listOf("7d", "(7d)", "Weekly", "(WEEKLY)", "7-day", "(7 day)", "seven_day")
        fun pick(from: List<String>) = from[random.nextInt(from.size)]
        fun label(name: String, words: List<String>) =
            name + List(1 + random.nextInt(3)) { pick(separators) + pick(words) }.joinToString("")
        repeat(1_000) {
            val (name, other) = names.shuffled(random)
            w1_assertOneFamily(
                w1_win("m5", label(name, words5h), w1_5h),
                w1_win("m7", label(name, words7d), w1_7d),
                w1_win("x7", label(other, words7d), w1_7d),
            )
        }
    }

    // ── Weekly-only accounts and fallback text ───────────────────────────────

    @Test fun claudeUltraWithoutA5hWindowIsWeeklyOnly() {
        val weekly = w1_win("seven_day", "Weekly (7d)", w1_7d, left = 96.0)
        val fable = w1_win("seven_day_overage_included", "Fable Weekly", w1_7d, left = 100.0)
        val opus5h = w1_win("five_hour_opus", "Claude Opus 5h", w1_5h, left = 100.0)
        assertEquals(listOf(weekly, fable), orderQuotaWindows(listOf(fable, weekly)))
        for (arrival in w1_arrivals(listOf(fable, weekly, opus5h))) {
            val card = w1_card(Provider.Claude, arrival, tier = "Ultra")
            assertTrue(card.isWeeklyOnly())
            assertEquals(weekly, orderQuotaWindows(arrival).first())
            assertEquals(weekly, primaryWeeklyWindow(card, null))
            assertNull(primarySessionWindow(card, null))
        }
        val session = w1_win("five_hour", "Session (5h)", w1_5h)
        assertFalse(w1_card(Provider.Claude, listOf(weekly, session), tier = "Ultra").isWeeklyOnly())
        assertFalse(w1_card(Provider.Claude, listOf(weekly), tier = "Max 20x").isWeeklyOnly())
    }

    @Test fun codexProWithOnlyAWeeklyWindowIsWeeklyOnly() {
        val weekly = w1_win("codex-secondary", "Weekly (7d)", w1_7d, left = 60.0)
        val spark = listOf(
            w1_win("codex-add-0-p", "Codex Spark Session", w1_5h, left = 100.0),
            w1_win("codex-add-0-s", "Codex Spark Weekly", w1_7d, left = 100.0),
        )
        val card = w1_card(Provider.Codex, spark + weekly)
        assertTrue(card.isWeeklyOnly())
        assertNull(primarySessionWindow(card, null))
        assertEquals(weekly, primaryWeeklyWindow(card, null))
        assertEquals(listOf(weekly) + spark, orderQuotaWindows(card.windows))
        val session = w1_win("codex-primary", "Session (5h)", w1_5h)
        assertFalse(w1_card(Provider.Codex, card.windows + session).isWeeklyOnly())
        assertFalse(w1_card(Provider.Codex, spark).isWeeklyOnly())
        assertFalse(w1_card(Provider.Codex, emptyList()).isWeeklyOnly())
    }

    @Test fun explicitSessionModeBeatsEveryInference() {
        val weekly = w1_win("seven_day", "Weekly (7d)", w1_7d)
        val session = w1_win("five_hour", "Session (5h)", w1_5h)
        val otherModes = listOf("capped", "unknown", "")
        for (provider in Provider.entries) for (tier in listOf("Ultra", "Pro")) {
            for (windows in listOf(emptyList<RemoteQuotaWindow>(), listOf(weekly), listOf(weekly, session))) {
                assertTrue(w1_card(provider, windows, tier, "weekly_only").isWeeklyOnly())
                for (mode in otherModes) assertFalse(w1_card(provider, windows, tier, mode).isWeeklyOnly())
            }
            for (left in listOf(null, 0.0, 40.0)) {
                assertTrue(w1_rec(provider, tier, left, 96.0, "weekly_only").isWeeklyOnly())
                for (mode in otherModes) assertFalse(w1_rec(provider, tier, left, 96.0, mode).isWeeklyOnly())
            }
        }
    }

    @Test fun antigravityIsNeverInferredAsWeeklyOnly() {
        val pool = w1_dualPool(listOf("w-1", "w-2", "w-3", "w-4"), timed = true)
        for (mask in 0 until 16) {
            val windows = pool.filterIndexed { i, _ -> ((mask shr i) and 1) == 1 }
            assertFalse(w1_card(Provider.Antigravity, windows, "Google AI Ultra").isWeeklyOnly())
        }
        assertTrue(w1_card(Provider.Antigravity, pool, "Google AI Ultra", "weekly_only").isWeeklyOnly())
    }

    @Test fun recommendationFallbackNamesOnlyTheLimitsThatExist() {
        fun text(tier: String, session: Double?, weekly: Double?, mode: String?) =
            formatRecommendationFallbackQuota(w1_rec(Provider.Claude, tier, session, weekly, mode), "Weekly only")
        assertEquals("Weekly only · 7d 96%", text("Ultra", null, 96.0, null))
        assertEquals("Weekly only · 7d 96%", text("Max 5x", 40.0, 96.0, "weekly_only"))
        assertEquals("5h 0% · 7d 96%", text("Ultra", 0.0, 96.0, null))
        assertEquals("5h 40% · 7d 80%", text("Max 5x", 40.4, 79.5, "capped"))
        assertEquals("7d 80%", text("Ultra", null, 80.0, "capped"))
        assertEquals("7d —", text("Ultra", null, null, "unknown"))
        assertEquals("5h — · 7d —", text("Max 5x", Double.NaN, Double.POSITIVE_INFINITY, "capped"))
    }

    // ── Main pair, nearest reset and short labels ────────────────────────────

    @Test fun mainWindowsFollowTheRecommendedPoolForAll24Arrivals() {
        val pool = listOf(
            w1_win("g5", "Gemini Session (5h)", w1_5h, left = 10.0),
            w1_win("g7", "Gemini Weekly (7d)", w1_7d, left = 20.0),
            w1_win("c5", "Claude (3P) Session (5h)", w1_5h, left = 90.0),
            w1_win("c7", "Claude (3P) Weekly (7d)", w1_7d, left = 75.0),
        )
        for (arrival in w1_arrivals(pool)) {
            val card = w1_card(Provider.Antigravity, arrival, "Ultra")
            fun picked(session: Double?, weekly: Double?): List<String?> {
                val rec = w1_rec(Provider.Antigravity, "Ultra", session, weekly)
                return listOf(primarySessionWindow(card, rec)?.id, primaryWeeklyWindow(card, rec)?.id)
            }
            assertEquals(listOf("g5", "g7"), picked(11.0, 19.0))
            assertEquals(listOf("c5", "c7"), picked(90.0, 75.0))
            // Nothing within 1.5 points, or no recommendation: Gemini leads while usable (> 1.0%),
            // and switches atomically as a (5h, 7d) pair to Claude (3P) once any Gemini window hits <= 1.0%.
            assertEquals(listOf("g5", "g7"), picked(50.0, 50.0))
            assertEquals(listOf("g5", "g7"), picked(null, null))
            val depletedGemini = arrival.map { if (it.id == "g5") it.copy(remainingPercent = 1.0) else it }
            val depletedCard = w1_card(Provider.Antigravity, depletedGemini, "Ultra")
            assertEquals(
                listOf("c5", "c7"),
                listOf(primarySessionWindow(depletedCard, null)?.id, primaryWeeklyWindow(depletedCard, null)?.id),
            )
        }
    }

    @Test fun scopedWindowsNeverBecomeTheMainPair() {
        val session = w1_win("five_hour", "Session (5h)", w1_5h, left = 5.0)
        val weekly = w1_win("seven_day", "Weekly (7d)", w1_7d, left = 10.0)
        val scoped = listOf("opus", "sonnet", "cowork", "oauth_apps", "overage_included").flatMap {
            listOf(w1_win("five_hour_$it", "", w1_5h, left = 100.0), w1_win("seven_day_$it", "", w1_7d, left = 100.0))
        }
        assertTrue(scoped.all(::isScopedSecondaryWindow))
        val card = w1_card(Provider.Claude, scoped + session + weekly, "Max 20x")
        assertEquals(session, primarySessionWindow(card, null))
        assertEquals(weekly, primaryWeeklyWindow(card, null))
        assertEquals(listOf(session, weekly) + scoped, orderQuotaWindows(card.windows))
    }

    @Test fun nearestResetIsTheEarlierRunningClock() {
        val random = Random(0x56_2_01L)
        val base = Instant.parse("2026-12-12T10:00:00Z")
        repeat(500) {
            val sessionAt = base.plusSeconds(random.nextInt(18_000).toLong())
            val weeklyAt = base.plusSeconds(random.nextInt(36_000).toLong())
            val session = w1_win("five_hour", "Session (5h)", w1_5h, resetsAt = sessionAt.toString())
            val weekly = w1_win("seven_day", "Weekly (7d)", w1_7d, resetsAt = weeklyAt.toString())
            fun pick(weeklyOnly: Boolean = false, idle: Boolean = false, left: Double? = 50.0) =
                nearestResetIso(weekly, session, weeklyOnly, idle, left)
            assertEquals(minOf(sessionAt, weeklyAt).toString(), pick())
            assertEquals(weekly.resetsAt, pick(weeklyOnly = true))
            assertEquals(weekly.resetsAt, pick(idle = true))
            assertEquals(session.resetsAt, pick(left = 0.0))
        }
        val only = w1_win("x", "Quota", w1_7d, resetsAt = base.toString())
        assertEquals(only.resetsAt, nearestResetIso(only, null, false, false, null))
        assertEquals(only.resetsAt, nearestResetIso(null, only, false, false, 50.0))
        assertNull(nearestResetIso(null, null, false, false, null))
    }

    @Test fun compactLabelsKeepSparkCadenceAndThePrimaryTags() {
        fun tag(label: String) = VerticalQuotaFormatting.compactWindowLabel(w1_win("x", label))
        for (label in listOf("Codex Spark 5h", "Codex Spark Session", "Codex Spark 5 hour")) {
            assertEquals("Spark 5H", tag(label))
        }
        for (label in listOf("Codex Spark 7d", "Codex Spark Weekly", "Codex Spark 7 day")) {
            assertEquals("Spark 7D", tag(label))
        }
        assertEquals("5H", tag("Session (5h)"))
        assertEquals("7D", tag("Weekly (7d)"))
        assertEquals("Gemini 5H", tag("Gemini Session (5h)"))
        assertEquals("Gemini 7D", tag("Gemini Weekly (7d)"))
        assertEquals("Claude 5H", tag("Claude (3P) Session (5h)"))
        assertEquals("Claude 7D", tag("Claude (3P) Weekly (7d)"))
        assertEquals("Claude", tag("Claude / GPT-OSS"))
        val pool = w1_win("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", w1_7d)
        assertEquals("7D", VerticalQuotaFormatting.compactWindowLabel(pool, isWeeklyPrimary = true))
        assertEquals("5H", VerticalQuotaFormatting.compactWindowLabel(pool, isSessionPrimary = true))
    }

    // ── Seeded fuzzing ───────────────────────────────────────────────────────

    private class w1_Kind(
        val tier: Int, val family: String, val cadence: Int,
        val id: String, val label: String, val seconds: List<ULong?>,
    )

    private val w1_timed5h: List<ULong?> = listOf(3_600uL, 18_000uL, 21_600uL)
    private val w1_timedMid: List<ULong?> = listOf(21_601uL, 43_200uL, 86_399uL)
    private val w1_timed7d: List<ULong?> = listOf(86_400uL, 604_800uL)
    private val w1_untimed: List<ULong?> = listOf(null)
    private val w1_any5h: List<ULong?> = listOf(null, 3_600uL, 18_000uL, 21_600uL)
    private val w1_any7d: List<ULong?> = listOf(null, 86_400uL, 604_800uL)

    private val w1_catalog = listOf(
        w1_Kind(0, "", 0, "five_hour", "Session (5h)", w1_any5h),
        w1_Kind(0, "", 0, "five_hour", "Rolling quota", w1_any5h),
        w1_Kind(0, "", 2, "seven_day", "Weekly (7d)", w1_any7d),
        w1_Kind(0, "", 2, "seven_day", "All models", w1_any7d),
        w1_Kind(0, "", 0, "codex-primary", "Session (5h)", w1_any5h),
        w1_Kind(0, "", 1, "codex-primary", "Session (12h)", w1_timedMid),
        w1_Kind(0, "", 2, "codex-secondary", "Weekly (7d)", w1_any7d),
        w1_Kind(0, "", 0, "agy-0-1-gemini-session", "Gemini Session (5h)", w1_any5h),
        w1_Kind(0, "", 2, "agy-0-0-gemini-weekly", "Gemini Weekly (7d)", w1_any7d),
        w1_Kind(1, "agy-1", 0, "agy-1-1-3p-session", "Claude (3P) Session (5h)", w1_any5h),
        w1_Kind(1, "agy-1", 1, "agy-1-2-pool", "", w1_timedMid),
        w1_Kind(1, "agy-1", 2, "agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", w1_any7d),
        w1_Kind(1, "spark", 0, "codex-add-0-p", "Codex Spark Session", w1_any5h),
        w1_Kind(1, "spark", 2, "codex-add-0-s", "Codex Spark Weekly", w1_any7d),
        w1_Kind(1, "review", 0, "codex-add-1-p", "Code Review", w1_timed5h),
        w1_Kind(1, "review", 3, "codex-add-1-s", "Code Review", w1_untimed),
        w1_Kind(1, "opus", 0, "five_hour_opus", "Claude Opus 5h", w1_any5h),
        w1_Kind(1, "opus", 2, "seven_day_opus", "Claude Opus Weekly", w1_any7d),
        w1_Kind(1, "sonnet", 0, "five_hour_sonnet", "Claude Sonnet (Session)", w1_any5h),
        w1_Kind(1, "sonnet", 2, "seven_day_sonnet", "Claude Sonnet: weekly", w1_any7d),
        w1_Kind(1, "sonnet", 3, "sonnet", "Claude Sonnet", w1_untimed),
        w1_Kind(1, "haiku", 0, "haiku-a", "Claude Haiku · 5h", w1_any5h),
        w1_Kind(1, "haiku", 2, "haiku-b", "Claude Haiku / 7d", w1_any7d),
        w1_Kind(1, "fable", 2, "seven_day_overage_included", "Fable Weekly", w1_any7d),
        w1_Kind(1, "cowork", 0, "five_hour_cowork", "", w1_timed5h),
        w1_Kind(1, "cowork", 2, "seven_day_cowork", "Weekly (7d)", w1_any7d),
        w1_Kind(1, "oauth", 2, "seven_day_oauth_apps", "OAuth Apps 7-day", w1_timed7d),
        w1_Kind(1, "images", 1, "images", "Image generation", w1_timedMid),
        w1_Kind(1, "images", 3, "images", "Image generation", w1_untimed),
        w1_Kind(2, "", 2, "credits", "Claude Opus Extra Usage", w1_timed7d),
        w1_Kind(2, "", 3, "claude-extra-usage", "Extra Usage", w1_untimed),
    )

    /** The same 2,000 mixed-provider lists on every call, with duplicates, 0 to 12 windows each. */
    private fun w1_fuzzLists(): List<List<w1_Spec>> {
        val random = Random(0x56_2_01L)
        return List(2_000) {
            List(random.nextInt(13)) {
                val kind = w1_catalog[random.nextInt(w1_catalog.size)]
                val seconds = kind.seconds[random.nextInt(kind.seconds.size)]
                val window = w1_win(kind.id, kind.label, seconds, left = random.nextInt(5) * 25.0)
                w1_Spec(kind.tier, kind.family, kind.cadence, window)
            }
        }
    }

    @Test fun fuzzOrderingIsIdempotentAndKeepsEveryWindow() {
        for (arrival in w1_fuzzLists()) {
            val windows = arrival.map { it.window }
            val once = orderQuotaWindows(windows)
            assertEquals(once, orderQuotaWindows(once))
            assertEquals(windows.groupingBy { it }.eachCount(), once.groupingBy { it }.eachCount())
        }
    }

    @Test fun fuzzTiersAndCadencesNeverRunBackwards() {
        for (arrival in w1_fuzzLists()) {
            val out = w1_ordered(arrival)
            assertTrue("$out", out.zipWithNext().all { (a, b) -> a.tier <= b.tier })
            for (family in out.groupBy { it.tier to it.family }.values) {
                assertTrue("$family", family.zipWithNext().all { (a, b) -> a.cadence <= b.cadence })
            }
        }
    }

    @Test fun fuzzOutputMatchesTheHandWrittenModel() {
        for (arrival in w1_fuzzLists()) assertEquals(w1_expected(arrival), w1_ordered(arrival))
    }

    @Test fun fuzzEveryWindowIsAtMostOneOfPrimaryWeeklyAndScoped() {
        for (spec in w1_fuzzLists().flatten()) {
            val w = spec.window
            assertTrue("$spec", w1_kinds(w) <= 1)
            if (spec.tier == 0) assertTrue("$spec", isPrimary5hWindow(w) || isAggregateWeeklyWindow(w))
        }
    }

    @Test fun fuzzMalformedIdsAndLabelsKeepTheInvariants() {
        val random = Random(0x56_2_01L)
        val ids = listOf(
            "", "x", "five_hour", "seven_day", "five_hour_opus", "seven_day_opus", "agy-0-0-", "agy-1-0-gemini",
            "agy-99999999999-0-x", "codex-add-0-p", "codex-add-x", "claude-extra-usage",
        )
        val words = listOf(
            "", "Claude", "Opus", "Spark", "Gemini", "(3P)", "5h", "(5h)", "7d", "(7d)", "Session", "Weekly",
            "5-hour", "7 day", "Extra Usage", "·", ":", "/", "-", "(", ")",
        )
        val seconds = listOf(null, 0uL, 1uL, 21_600uL, 21_601uL, 86_399uL, 86_400uL, ULong.MAX_VALUE)
        fun isExtra(w: RemoteQuotaWindow) =
            w.id == "claude-extra-usage" || w.label.contains("extra usage", ignoreCase = true)
        repeat(2_000) {
            val windows = List(random.nextInt(10)) {
                val glue = if (random.nextBoolean()) " " else ""
                val label = List(random.nextInt(5)) { words[random.nextInt(words.size)] }.joinToString(glue)
                w1_win(ids[random.nextInt(ids.size)], label, seconds[random.nextInt(seconds.size)])
            }
            val once = orderQuotaWindows(windows)
            assertEquals(once, orderQuotaWindows(once))
            assertEquals(windows.groupingBy { it }.eachCount(), once.groupingBy { it }.eachCount())
            assertTrue("$once", once.dropWhile { !isExtra(it) }.all { isExtra(it) })
            for (w in once) assertTrue("$w", w1_kinds(w) <= 1)
        }
    }

    // ════════════════════════════════════════════════════════════════════════
    // (B1) BankedResetReminderRules: DST, Clock Jumps & 10m Bucket Jitter
    // ════════════════════════════════════════════════════════════════════════

    private val w2_min = 60_000L
    private val w2_day = 1440 * w2_min
    private val w2_email = "alice@example.com"
    private val w2_leads = BankedResetReminderRules.DEFAULT_LEAD_MINUTES
    private val w2_noAlarms = emptyList<BankedResetReminderAlarm>()
    private val w2_zones = listOf(
        "America/New_York", "Europe/London", "Australia/Lord_Howe",
        "Pacific/Kiritimati", "Pacific/Pago_Pago", "Asia/Seoul",
    ).map { ZoneId.of(it) }

    private fun w2_ms(iso: String): Long = OffsetDateTime.parse(iso).toInstant().toEpochMilli()

    private fun w2_iso(ms: Long): String = Instant.ofEpochMilli(ms).toString()

    private fun w2_clock(ms: Long, zone: ZoneId): String =
        Instant.ofEpochMilli(ms).atZone(zone).toLocalTime().toString()

    private fun w2_credit(
        expiresAt: String, effective: String? = null, label: String = "Weekly boost", id: String = "grant-1",
    ) = RemoteBankedReset(id = id, label = label, expiresAt = expiresAt, effectiveExpiresAt = effective)

    private fun w2_account(vararg credits: RemoteBankedReset) = RemoteAccountCard(
        id = "account-1", provider = Provider.Codex, providerName = "Codex", label = w2_email,
        tierLabel = "Pro", bankedResets = credits.toList(),
    )

    private fun w2_status(expiresAt: String, triggerAt: String, creditLabel: String? = null) = RemoteAutoRedeemStatus(
        armedCount = 1, nextProvider = Provider.Codex, nextAccountLabel = w2_email,
        nextCreditLabel = creditLabel, nextExpiresAt = expiresAt, nextTriggerAt = triggerAt,
    )

    private fun w2_quotas(account: RemoteAccountCard, status: RemoteAutoRedeemStatus? = null) =
        RemoteQuotas(generatedAt = "2026-01-01T00:00:00Z", accounts = listOf(account), autoRedeemStatus = status)

    private fun w2_extract(
        account: RemoteAccountCard,
        nowMs: Long = 0L,
        zone: ZoneId = ZoneOffset.UTC,
        status: RemoteAutoRedeemStatus? = null,
    ): List<BankedResetReminderTarget> =
        BankedResetReminderRules.extractTargets(w2_quotas(account, status), nowMs, zone)

    private fun w2_one(expiresAt: String, zone: ZoneId = ZoneOffset.UTC): BankedResetReminderTarget =
        w2_extract(w2_account(w2_credit(expiresAt)), zone = zone).single()

    private fun w2_synthetic(key: String, expiresAtMs: Long) =
        BankedResetReminderTarget(key, "Codex", w2_email, "Weekly boost", expiresAtMs)

    private fun w2_bucket(target: BankedResetReminderTarget): Long =
        target.targetKey.substringAfterLast('/').toLong()

    private fun w2_plan(
        targets: List<BankedResetReminderTarget>,
        nowMs: Long,
        fired: Set<String> = emptySet(),
        pending: Set<String> = emptySet(),
        leads: List<Int> = w2_leads,
    ): List<BankedResetReminderAlarm> = BankedResetReminderRules.planAlarms(
        targets, MobileAlertSettings(bankedResetReminderMinutes = leads), nowMs, fired, pendingIds = pending,
    )

    private fun w2_consume(
        registered: List<BankedResetReminderAlarm>,
        triggered: BankedResetReminderAlarm?,
        fired: Map<String, Long>,
        nowMs: Long,
    ): Pair<Map<String, Long>, List<BankedResetReminderAlarm>> =
        BankedResetReminderRules.consumeDueAlarms(registered, triggered, fired, nowMs)

    private fun w2_id(slot: BankedResetReminderAlarm): String =
        BankedResetReminderRules.firedId(slot.targetKey, slot.leadMinutes)

    private fun w2_ids(slots: List<BankedResetReminderAlarm>): Set<String> = slots.map { w2_id(it) }.toSet()

    private fun w2_copy(
        target: BankedResetReminderTarget, lead: Int, nowMs: Long, zone: ZoneId, korean: Boolean = false,
    ): Pair<String, String> =
        BankedResetReminderRules.buildNotificationCopy(target, lead, nowMs, korean, zone = zone)

    // ---- DST and time zones ----

    @Test fun dateOnlyExpiriesFollowTheRealLengthOfEachDstDay() {
        // zone, date, start of that date, next date, start of that date
        val cases = listOf(
            listOf("America/New_York", "2026-03-08", "2026-03-08T05:00:00Z", "2026-03-09", "2026-03-09T04:00:00Z"),
            listOf("America/New_York", "2026-11-01", "2026-11-01T04:00:00Z", "2026-11-02", "2026-11-02T05:00:00Z"),
            listOf("Europe/London", "2026-03-29", "2026-03-29T00:00:00Z", "2026-03-30", "2026-03-29T23:00:00Z"),
            listOf("Europe/London", "2026-10-25", "2026-10-24T23:00:00Z", "2026-10-26", "2026-10-26T00:00:00Z"),
            listOf("Australia/Lord_Howe", "2026-04-05", "2026-04-04T13:00:00Z", "2026-04-06", "2026-04-05T13:30:00Z"),
            listOf("Australia/Lord_Howe", "2026-10-04", "2026-10-03T13:30:00Z", "2026-10-05", "2026-10-04T13:00:00Z"),
        )
        val dayMinutes = listOf(1380, 1500, 1380, 1500, 1470, 1410)
        cases.forEachIndexed { index, (zoneName, date, dateAt, next, nextAt) ->
            val zone = ZoneId.of(zoneName)
            val start = w2_one(date, zone)
            val end = w2_one(next, zone)
            assertEquals("$zoneName $date", w2_ms(dateAt), start.expiresAtMs)
            assertEquals("$zoneName $next", w2_ms(nextAt), end.expiresAtMs)
            assertEquals(dayMinutes[index] * w2_min, end.expiresAtMs - start.expiresAtMs)
            // A lead is elapsed time, so 1440 minutes before this midnight is not the previous midnight.
            val dayLead = w2_plan(listOf(end), nowMs = 0L, leads = listOf(1440)).single()
            assertEquals(end.expiresAtMs - w2_day, dayLead.fireAtMs)
            assertNotEquals(start.expiresAtMs, dayLead.fireAtMs)
        }
    }

    @Test fun offsetTimestampsIgnoreTheDeviceZoneButDateOnlyExpiriesFollowIt() {
        // The New York spring-forward instant with six offsets. 02:00-05:00 never shows on a New York clock.
        val spellings = listOf(
            "2026-03-08T07:00:00Z", "2026-03-08T03:00:00-04:00", "2026-03-08T02:00:00-05:00",
            "2026-03-08T16:00:00+09:00", "2026-03-08T21:00:00+14:00", "2026-03-07T20:00:00-11:00",
        )
        val expected = w2_one(spellings.first())
        for (zone in w2_zones) {
            for (raw in spellings) assertEquals("$raw in $zone", expected, w2_one(raw, zone))
        }

        // The start of one date in each zone, in w2_zones order.
        val midnights = mapOf(
            "2026-03-08" to listOf(
                "2026-03-08T05:00:00Z", "2026-03-08T00:00:00Z", "2026-03-07T13:00:00Z",
                "2026-03-07T10:00:00Z", "2026-03-08T11:00:00Z", "2026-03-07T15:00:00Z",
            ),
            "2026-11-01" to listOf(
                "2026-11-01T04:00:00Z", "2026-11-01T00:00:00Z", "2026-10-31T13:00:00Z",
                "2026-10-31T10:00:00Z", "2026-11-01T11:00:00Z", "2026-10-31T15:00:00Z",
            ),
        )
        for ((date, starts) in midnights) {
            val targets = w2_zones.map { w2_one(date, it) }
            assertEquals(date, starts, targets.map { w2_iso(it.expiresAtMs) })
            assertEquals(w2_zones.size, targets.map { it.targetKey }.distinct().size)
        }
    }

    @Test fun crossingTheDateLineRevivesADateOnlyExpiryUnderANewKey() {
        val (kiritimati, pagoPago) = listOf("Pacific/Kiritimati", "Pacific/Pago_Pago").map { ZoneId.of(it) }
        val account = w2_account(w2_credit("2026-03-08"))
        val before = w2_one("2026-03-08", kiritimati)
        val after = w2_one("2026-03-08", pagoPago)
        assertEquals(25 * 60 * w2_min, after.expiresAtMs - before.expiresAtMs)
        assertEquals(150L, w2_bucket(after) - w2_bucket(before))

        // Every lead has fired and the reset is over in UTC+14, yet in UTC-11 all four leads are planned again.
        val nowMs = before.expiresAtMs
        val fired = w2_ids(w2_plan(listOf(before), nowMs = 0L))
        assertEquals(4, fired.size)
        assertTrue(w2_extract(account, nowMs, kiritimati).isEmpty())
        assertEquals(listOf(after), w2_extract(account, nowMs, pagoPago))
        assertEquals(w2_leads, w2_plan(listOf(after), nowMs, fired).map { it.leadMinutes })

        // An absolute timestamp keeps its key on the same trip, so its fired leads stay quiet.
        val absolute = w2_iso(after.expiresAtMs)
        val firedAbsolute = w2_ids(w2_plan(listOf(w2_one(absolute, kiritimati)), nowMs))
        assertEquals(4, firedAbsolute.size)
        assertTrue(w2_plan(listOf(w2_one(absolute, pagoPago)), nowMs, firedAbsolute).isEmpty())
    }

    @Test fun dateOnlyExpiryUsesTheFirstValidTimeWhenMidnightIsSkipped() {
        // Sao Paulo went from 23:59 straight to 01:00, so 2018-11-04 had no midnight.
        val zone = ZoneId.of("America/Sao_Paulo")
        val (previous, skipped, next) = listOf("2018-11-03", "2018-11-04", "2018-11-05").map { w2_one(it, zone) }
        assertEquals(w2_ms("2018-11-04T01:00:00-02:00"), skipped.expiresAtMs)
        assertEquals(w2_day, skipped.expiresAtMs - previous.expiresAtMs)
        assertEquals(23 * 60 * w2_min, next.expiresAtMs - skipped.expiresAtMs)
        val hourBefore = w2_plan(listOf(skipped), nowMs = 0L).first()
        assertEquals("23:00", w2_clock(hourBefore.fireAtMs, zone))
        val (title, body) = w2_copy(skipped, 60, hourBefore.fireAtMs, zone)
        assertTrue(title, title.contains("expires in 1h"))
        assertTrue(body, body.contains("Expires 01:00"))
    }

    @Test fun springForwardNeighboursMergeByInstantNotByWallClock() {
        val zone = ZoneId.of("America/New_York")
        // 01:59 EST and 03:00 EDT are one real minute apart. New York clocks show 02:30 EST as 03:30.
        val targets = w2_extract(
            w2_account(
                w2_credit("2026-03-08T03:00:00-04:00"),
                w2_credit("2026-03-08T02:30:00-05:00", id = "grant-2"),
                w2_credit("2026-03-08T01:59:00-05:00", id = "grant-3"),
            ),
            zone = zone,
        )
        assertEquals(listOf(2, 1), targets.map { it.creditCount })
        assertEquals(listOf("01:59", "03:30"), targets.map { w2_clock(it.expiresAtMs, zone) })
        assertEquals(31 * w2_min, targets[1].expiresAtMs - targets[0].expiresAtMs)

        // One elapsed hour before 03:30 EDT is 01:30 EST.
        val plan = w2_plan(listOf(targets[1]), nowMs = 0L)
        assertEquals(listOf("01:30", "03:00", "03:15", "03:27"), plan.map { w2_clock(it.fireAtMs, zone) })
        val (title, body) = w2_copy(targets[1], 60, plan.first().fireAtMs, zone)
        assertTrue(title, title.contains("expires in 1h"))
        assertTrue(body, body.contains("Expires 03:30"))
    }

    @Test fun repeatedFallBackHourKeepsTwoRemindersThatShowTheSameClock() {
        val zone = ZoneId.of("America/New_York")
        val targets = w2_extract(
            w2_account(
                w2_credit("2026-11-01T01:30:00-05:00", id = "grant-2"),
                w2_credit("2026-11-01T01:30:00-04:00"),
            ),
            zone = zone,
        )
        assertEquals(
            listOf("2026-11-01T05:30:00Z", "2026-11-01T06:30:00Z"), targets.map { w2_iso(it.expiresAtMs) },
        )
        assertEquals(6L, w2_bucket(targets[1]) - w2_bucket(targets[0]))
        for (target in targets) {
            val (title, body) = w2_copy(target, 30, target.expiresAtMs - 30 * w2_min, zone)
            assertTrue(title, title.contains("expires in 30m"))
            assertTrue(body, body.contains("Expires 01:30"))
        }

        // The second reset's 60 minute slot is the moment the first one expires, and both read 01:30.
        val registered = w2_plan(targets, nowMs = 0L)
        val slot = registered.single { it.targetKey == targets[1].targetKey && it.leadMinutes == 60 }
        assertEquals(targets[0].expiresAtMs, slot.fireAtMs)
        assertEquals("01:30", w2_clock(slot.fireAtMs, zone))
        val (fired, shown) = w2_consume(registered, slot, emptyMap(), slot.fireAtMs)
        assertEquals(
            mapOf(targets[0].targetKey to 3, targets[1].targetKey to 60),
            shown.associate { it.targetKey to it.leadMinutes },
        )
        val next = w2_plan(targets, slot.fireAtMs, fired.keys, w2_ids(registered))
        assertEquals(listOf("01:00", "01:15", "01:27"), next.map { w2_clock(it.fireAtMs, zone) })

        // Without an offset 01:30 is ambiguous. The parser does not guess, so there is no reminder.
        assertTrue(w2_extract(w2_account(w2_credit("2026-11-01T01:30:00")), zone = zone).isEmpty())
    }

    @Test fun copyShowsTheLocalClockOnEachSideOfSixDstJumps() {
        // zone, auto-redeem, expiry ten real minutes later, and the local clock for both
        val cases = listOf(
            listOf("America/New_York", "2026-03-08T06:50:00Z", "2026-03-08T07:00:00Z", "01:50", "03:00"),
            listOf("Europe/London", "2026-03-29T00:50:00Z", "2026-03-29T01:00:00Z", "00:50", "02:00"),
            listOf("Australia/Lord_Howe", "2026-10-03T15:20:00Z", "2026-10-03T15:30:00Z", "01:50", "02:30"),
            listOf("America/New_York", "2026-11-01T05:50:00Z", "2026-11-01T06:00:00Z", "01:50", "01:00"),
            listOf("Europe/London", "2026-10-25T00:50:00Z", "2026-10-25T01:00:00Z", "01:50", "01:00"),
            listOf("Australia/Lord_Howe", "2026-04-04T14:50:00Z", "2026-04-04T15:00:00Z", "01:50", "01:30"),
        )
        for ((zoneName, triggerAt, expiryAt, triggerClock, expiryClock) in cases) {
            val zone = ZoneId.of(zoneName)
            val trigger = w2_ms(triggerAt)
            val target = w2_one(expiryAt).copy(triggerAtMs = trigger, isAutoRedeemArmed = true)
            assertEquals(10 * w2_min, target.expiresAtMs - target.deadlineAtMs)
            for (korean in listOf(false, true)) {
                val (title, body) = w2_copy(target, 15, trigger - 15 * w2_min, zone, korean)
                assertTrue(title, title.contains(if (korean) "사용 15분 전" else "Banked reset in 15m"))
                val times = body.split('\n')[1]
                val auto = if (korean) "자동 사용 $triggerClock" else "Auto-redeem $triggerClock"
                val expires = if (korean) "만료 $expiryClock" else "Expires $expiryClock"
                assertTrue("$zoneName: $times", times.startsWith(auto))
                assertTrue("$zoneName: $times", times.endsWith(expires))
            }
        }
    }

    @Test fun deviceZoneChangeKeepsEveryTargetAndAlarmEpoch() {
        val quotas = w2_quotas(
            w2_account(
                w2_credit("2026-03-08T03:00:00-04:00"),
                w2_credit("2026-03-29T01:00:00Z", id = "grant-2"),
                w2_credit("2026-10-04T02:30:00+11:00", id = "grant-3"),
                w2_credit("2026-11-01T01:30:00-05:00", id = "grant-4"),
            ),
        )
        val nowMs = w2_ms("2026-03-07T00:00:00Z")
        val leads = listOf(1440, 60, 30, 15, 3)
        val targets = BankedResetReminderRules.extractTargets(quotas, nowMs, ZoneOffset.UTC)
        val plan = w2_plan(targets, nowMs, leads = leads)
        assertEquals(20, plan.size)
        val clocks = listOf("03:00", "07:00", "18:00", "21:00", "20:00", "16:00")
        val original = TimeZone.getDefault()
        try {
            for ((zone, clock) in w2_zones.zip(clocks)) {
                TimeZone.setDefault(TimeZone.getTimeZone(zone.id))
                // No zone argument, like the scheduler and the receiver, so the new device zone applies.
                val refreshed = BankedResetReminderRules.extractTargets(quotas, nowMs)
                assertEquals(targets, refreshed)
                assertEquals(plan, w2_plan(refreshed, nowMs, pending = w2_ids(plan), leads = leads))
                assertTrue(w2_plan(refreshed, nowMs, w2_ids(plan), leads = leads).isEmpty())
                val body = BankedResetReminderRules
                    .buildNotificationCopy(refreshed.first(), 60, nowMs, korean = false).second
                assertTrue("$zone: $body", body.contains("Expires $clock"))
            }
        } finally {
            TimeZone.setDefault(original)
        }
    }

    // ---- Forward and backward clock jumps ----

    @Test fun forwardJumpConsumesEveryOverdueLeadAndShowsOnlyTheMostUrgent() {
        val target = w2_one("2026-06-15T12:00:00Z")
        val registered = w2_plan(listOf(target), target.deadlineAtMs - 90 * w2_min)
        assertEquals(w2_leads, registered.map { it.leadMinutes })
        for (left in listOf(45, 30, 20, 2)) {
            val nowMs = target.deadlineAtMs - left * w2_min
            val overdue = registered.filter { it.leadMinutes >= left }
            // A TIME_SET replan before delivery keeps the overdue slots, because they are pending.
            assertEquals(registered, w2_plan(listOf(target), nowMs, pending = w2_ids(registered)))
            for (triggered in overdue) {
                val (fired, shown) = w2_consume(registered, triggered, emptyMap(), nowMs)
                assertEquals(overdue.associate { w2_id(it) to nowMs }, fired)
                assertEquals(listOf(overdue.last()), shown)
                val title = w2_copy(target, shown.single().leadMinutes, nowMs, ZoneOffset.UTC).first
                assertTrue(title, title.contains("expires in ${left}m"))

                // Neither a replan nor the other overdue broadcasts bring a consumed lead back.
                val replanned = w2_plan(listOf(target), nowMs, fired.keys, w2_ids(registered))
                assertEquals(registered.filter { it.leadMinutes < left }, replanned)
                for (late in overdue) {
                    assertEquals(fired to w2_noAlarms, w2_consume(registered, late, fired, nowMs))
                    assertEquals(fired to w2_noAlarms, w2_consume(replanned, late, fired, nowMs))
                }
            }
        }
    }

    @Test fun oneForwardJumpShowsAtMostOneNotificationPerTarget() {
        val base = w2_ms("2026-06-15T12:00:00Z")
        val targets = listOf(
            w2_synthetic("a", base),
            w2_synthetic("b", base + 25 * w2_min),
            w2_synthetic("c", base + 180 * w2_min),
        )
        val registered = w2_plan(targets, base - 120 * w2_min)
        assertEquals(12, registered.size)
        val nowMs = base - 2 * w2_min
        val overdue = registered.filter { it.fireAtMs <= nowMs }
        assertEquals(6, overdue.size)
        for (triggered in overdue) {
            val (fired, shown) = w2_consume(registered, triggered, emptyMap(), nowMs)
            assertEquals(w2_ids(overdue), fired.keys)
            assertEquals(2, shown.size)
            assertEquals(mapOf("a" to 3, "b" to 30), shown.associate { it.targetKey to it.leadMinutes })
            assertEquals(
                registered.filter { it !in overdue }, w2_plan(targets, nowMs, fired.keys, w2_ids(registered)),
            )
        }
    }

    @Test fun jumpPastAutoRedeemStillDeliversUntilTheResetExpires() {
        val expiry = w2_ms("2026-06-15T12:00:00Z")
        val trigger = expiry - 10 * w2_min
        val target = w2_one("2026-06-15T12:00:00Z").copy(triggerAtMs = trigger, isAutoRedeemArmed = true)
        val registered = w2_plan(listOf(target), trigger - 90 * w2_min)
        assertEquals(w2_leads.map { trigger - it * w2_min }, registered.map { it.fireAtMs })
        for (nowMs in listOf(trigger, trigger + 5 * w2_min, expiry - 1)) {
            assertTrue(w2_plan(listOf(target), nowMs).isEmpty()) // never registered, so nothing to catch up on
            assertEquals(registered, w2_plan(listOf(target), nowMs, pending = w2_ids(registered)))
            val (fired, shown) = w2_consume(registered, registered.first(), emptyMap(), nowMs)
            assertEquals(w2_ids(registered), fired.keys)
            assertEquals(listOf(3), shown.map { it.leadMinutes })
            val title = w2_copy(target, 3, nowMs, ZoneOffset.UTC).first
            assertTrue(title, title.contains("Check your banked reset now"))
            assertTrue(w2_plan(listOf(target), nowMs, fired.keys, w2_ids(registered)).isEmpty())
        }
        for (nowMs in listOf(expiry, expiry + 1, expiry + 15 * w2_day)) {
            assertTrue(w2_plan(listOf(target), nowMs, pending = w2_ids(registered)).isEmpty())
        }
    }

    @Test fun earlyDeliveryIsAcceptedAtSixtySecondsAndRejectedOneMillisecondEarlier() {
        assertEquals(60_000L, BankedResetReminderRules.MAX_EARLY_DELIVERY_MS)
        val target = w2_one("2026-06-15T12:00:00Z")
        val registered = w2_plan(listOf(target), target.deadlineAtMs - 90 * w2_min)
        for (slot in registered) {
            val history = registered.filter { it.fireAtMs < slot.fireAtMs }.associate { w2_id(it) to it.fireAtMs }
            val ahead = registered.filter { it.fireAtMs > slot.fireAtMs }

            val accepted = slot.fireAtMs - 60_000L
            val (fired, shown) = w2_consume(registered, slot, history, accepted)
            assertEquals(listOf(slot), shown)
            assertEquals(history + (w2_id(slot) to accepted), fired)
            assertEquals(ahead, w2_plan(listOf(target), accepted, fired.keys, w2_ids(registered)))

            // The clock moved back while the alarm was in flight: nothing is consumed and the slot is replanned.
            val rejected = slot.fireAtMs - 60_001L
            assertEquals(history to w2_noAlarms, w2_consume(registered, slot, history, rejected))
            val replanned = w2_plan(listOf(target), rejected, history.keys, w2_ids(registered))
            assertEquals(listOf(slot) + ahead, replanned)
            assertEquals(listOf(slot), w2_consume(replanned, slot, history, slot.fireAtMs).second)
        }
    }

    @Test fun earlyToleranceCoversOnlyTheTriggeredSlot() {
        val base = w2_ms("2026-06-15T12:00:00Z")
        val targets = listOf(w2_synthetic("a", base), w2_synthetic("b", base + 10_000L))
        val registered = w2_plan(targets, base - 45 * w2_min)
        val (slotA, slotB) = registered // the two 30 minute slots, ten seconds apart
        assertEquals(listOf("a/30", "b/30"), listOf(slotA, slotB).map { w2_id(it) })

        // Both are due within a minute, but only one broadcast has arrived.
        val nowMs = slotA.fireAtMs - 20_000L
        val (firedA, shownA) = w2_consume(registered, slotA, emptyMap(), nowMs)
        assertEquals(mapOf("a/30" to nowMs), firedA)
        assertEquals(listOf(slotA), shownA)
        assertEquals(slotB, w2_plan(targets, nowMs, firedA.keys, w2_ids(registered)).first())
        val (firedBoth, shownB) = w2_consume(registered, slotB, firedA, nowMs)
        assertEquals(setOf("a/30", "b/30"), firedBoth.keys)
        assertEquals(listOf(slotB), shownB)

        // A broadcast that is itself far too early still flushes the overdue slots and stays planned.
        val tooEarly = registered.last()
        val (flushed, shown) = w2_consume(registered, tooEarly, emptyMap(), slotB.fireAtMs)
        assertEquals(setOf("a/30", "b/30"), flushed.keys)
        assertEquals(setOf(slotA, slotB), shown.toSet())
        assertTrue(tooEarly in w2_plan(targets, slotB.fireAtMs, flushed.keys, w2_ids(registered)))
    }

    @Test fun firedLeadsSurviveBackwardJumpsAndExpireOneMillisecondPastRetention() {
        val target = w2_one("2026-06-15T12:00:00Z")
        val slot = w2_plan(listOf(target), target.deadlineAtMs - 90 * w2_min).first()
        val firedAt = slot.fireAtMs
        val retention = 14 * w2_day
        val (fired, _) = w2_consume(listOf(slot), slot, emptyMap(), firedAt)
        assertEquals(mapOf(w2_id(slot) to firedAt), fired)

        // After a backward jump the stamp lies in the future. It is kept however far back the clock goes.
        for (back in listOf(1L, w2_min, w2_min + 1, 180 * w2_min, retention, retention + 1, 30 * w2_day)) {
            val nowMs = firedAt - back
            assertEquals(fired to w2_noAlarms, w2_consume(listOf(slot), slot, fired, nowMs))
            assertEquals(listOf(30, 15, 3), w2_plan(listOf(target), nowMs, fired.keys).map { it.leadMinutes })
        }

        // Going forward, a stamp equal to `now - retention` is the last one kept.
        val edge = firedAt + retention
        assertEquals(fired, w2_consume(w2_noAlarms, null, fired, edge).first)
        assertTrue(w2_consume(w2_noAlarms, null, fired, edge + 1).first.isEmpty())
        assertEquals(fired to w2_noAlarms, w2_consume(listOf(slot), slot, fired, edge))
        assertEquals(
            mapOf(w2_id(slot) to edge + 1) to listOf(slot), w2_consume(listOf(slot), slot, fired, edge + 1),
        )
    }

    @Test fun forwardGlitchPastRetentionForgetsAFiredLeadOnceTheClockIsCorrected() {
        val target = w2_one("2026-06-15T12:00:00Z")
        val slot = w2_plan(listOf(target), target.deadlineAtMs - 90 * w2_min).first()
        val (fired, _) = w2_consume(listOf(slot), slot, emptyMap(), slot.fireAtMs)
        val forgotten = w2_consume(w2_noAlarms, null, fired, slot.fireAtMs + 14 * w2_day + 1).first
        assertTrue(forgotten.isEmpty())

        // Corrected to ten minutes before the slot, the 60 minute lead is planned a second time.
        val corrected = slot.fireAtMs - 10 * w2_min
        assertEquals(listOf(30, 15, 3), w2_plan(listOf(target), corrected, fired.keys).map { it.leadMinutes })
        assertEquals(w2_leads, w2_plan(listOf(target), corrected, forgotten.keys).map { it.leadMinutes })
        // Corrected to just after the slot, it is neither ahead nor pending, so it stays quiet.
        val after = slot.fireAtMs + w2_min
        assertEquals(listOf(30, 15, 3), w2_plan(listOf(target), after, forgotten.keys).map { it.leadMinutes })
    }

    @Test fun randomClockWalkConsumesEveryRegisteredLeadOnceAndNeverShowsItTwice() {
        val random = Random(0x562B2L)
        val start = w2_ms("2026-06-15T00:00:00Z")
        for (round in 0 until 10) { // 10 rounds of 30 steps
            val targets = List(4) { index ->
                w2_synthetic("round-$round/$index", start + (240 + random.nextInt(240)) * w2_min)
            }
            val all = w2_plan(targets, start)
            assertEquals(16, all.size)
            // The clock stays below the first expiry, so a lead can leave the plan only by firing.
            val latest = targets.minOf { it.expiresAtMs } - 1
            var nowMs = start
            var registered = all
            var fired = emptyMap<String, Long>()
            val shownSlots = mutableListOf<BankedResetReminderAlarm>()

            fun deliver(triggered: BankedResetReminderAlarm) {
                // The TIME_SET replan comes first and must not drop or move a pending slot.
                assertEquals(registered, w2_plan(targets, nowMs, fired.keys, w2_ids(registered)))
                val known = triggered in registered // false for a stale broadcast of a fired lead
                val (nextFired, shown) = w2_consume(registered, triggered, fired, nowMs)
                val consumed = registered.filter { w2_id(it) in nextFired }
                assertEquals(fired + consumed.associate { w2_id(it) to nowMs }, nextFired)
                for (slot in registered) {
                    val tolerance = if (slot == triggered) 60_000L else 0L
                    val due = known && slot.fireAtMs - nowMs <= tolerance
                    assertEquals("$slot at $nowMs", due, slot in consumed)
                }
                val mostUrgent = consumed.groupBy { it.targetKey }
                    .mapValues { (_, slots) -> slots.minOf { it.leadMinutes } }
                assertEquals(mostUrgent, shown.associate { it.targetKey to it.leadMinutes })
                assertEquals(mostUrgent.size, shown.size)

                shownSlots.addAll(shown)
                fired = nextFired
                registered = w2_plan(targets, nowMs, fired.keys, w2_ids(registered))
                if (known) assertTrue(registered.all { it.fireAtMs > nowMs })
                assertEquals(w2_ids(all) - fired.keys, w2_ids(registered))
            }

            for (step in 0 until 30) {
                val triggered = all[random.nextInt(all.size)]
                nowMs = when (random.nextInt(4)) {
                    0 -> nowMs - random.nextInt(45 * 60_000) // backward jump
                    1 -> triggered.fireAtMs - 60_000L + random.nextInt(3) - 1 // within 1 ms of the tolerance edge
                    else -> nowMs + random.nextInt(60 * 60_000) // forward jump
                }.coerceIn(start, latest)
                deliver(triggered)
            }

            // Run out the clock. Each lead has fired once, and each target was shown at least once.
            for (expiry in targets.map { it.expiresAtMs }.sorted()) {
                nowMs = expiry - 1
                registered.firstOrNull()?.let { deliver(it) }
            }
            assertEquals(w2_ids(all), fired.keys)
            assertEquals(shownSlots.size, shownSlots.distinct().size)
            assertEquals(targets.map { it.targetKey }.toSet(), shownSlots.map { it.targetKey }.toSet())
        }
    }

    // ---- Expiry jitter around the ten minute buckets ----

    @Test fun fourMinuteJitterAroundTenMinuteMarksKeepsTheKeyAndStaysQuiet() {
        val hour = w2_ms("2026-06-15T12:00:00Z")
        val jitters = listOf(-240_000L, -239_999L, -60_001L, -1L, 0L, 1L, 59_999L, 239_999L, 240_000L)
        for (minute in listOf(0, 10, 20, 30, 40, 50)) {
            val mark = hour + minute * w2_min
            val nominal = w2_one(w2_iso(mark))
            assertEquals(mark / 600_000L, w2_bucket(nominal))

            // The 60 minute lead fires on time, then each refresh reports a slightly different expiry.
            val nowMs = mark - 60 * w2_min
            val registered = w2_plan(listOf(nominal), nowMs - w2_min)
            val (fired, shown) = w2_consume(registered, registered.first(), emptyMap(), nowMs)
            assertEquals(listOf(60), shown.map { it.leadMinutes })
            for (jitter in jitters) {
                val refreshed = w2_one(w2_iso(mark + jitter))
                assertEquals(nominal.copy(expiresAtMs = mark + jitter), refreshed)
                val replanned = w2_plan(listOf(refreshed), nowMs, fired.keys, w2_ids(registered))
                assertEquals(listOf(30, 15, 3), replanned.map { it.leadMinutes })
                // Without the fired record, a later expiry would bring the 60 minute lead back.
                assertEquals(jitter > 0L, w2_plan(listOf(refreshed), nowMs).any { it.leadMinutes == 60 })
            }

            // Two grants at both extremes are still one reminder, due at the earlier time.
            val pair = w2_extract(
                w2_account(w2_credit(w2_iso(mark + 240_000L)), w2_credit(w2_iso(mark - 240_000L), id = "grant-2")),
            )
            assertEquals(listOf(nominal.copy(expiresAtMs = mark - 240_000L, creditCount = 2)), pair)
        }
    }

    @Test fun bucketChangesExactlyFiveMinutesPastTheMark() {
        val mark = w2_ms("2026-06-15T12:00:00Z")
        // timestamp, distance from the mark, bucket relative to the mark
        val cases = listOf(
            Triple("2026-06-15T11:54:59.999Z", -300_001L, -1L),
            Triple("2026-06-15T11:55:00.000Z", -300_000L, 0L),
            Triple("2026-06-15T12:04:59.999Z", 299_999L, 0L),
            Triple("2026-06-15T12:05:00.000Z", 300_000L, 1L),
            Triple("2026-06-15T12:14:59.999Z", 899_999L, 1L),
            Triple("2026-06-15T12:15:00.000Z", 900_000L, 2L),
        )
        for ((raw, distance, offset) in cases) {
            val target = w2_one(raw)
            assertEquals(raw, mark + distance, target.expiresAtMs)
            assertEquals(raw, mark / 600_000L + offset, w2_bucket(target))
        }

        // One millisecond decides between one merged reminder and two separate ones.
        fun alarmCount(first: String, second: String): Int = w2_plan(
            w2_extract(w2_account(w2_credit(first), w2_credit(second, id = "grant-2"))), nowMs = 0L,
        ).size
        assertEquals(4, alarmCount("2026-06-15T11:55:00.000Z", "2026-06-15T12:04:59.999Z"))
        assertEquals(8, alarmCount("2026-06-15T12:04:59.999Z", "2026-06-15T12:05:00.000Z"))
    }

    @Test fun upwardJitterAcrossABucketEdgeRepeatsALeadThatJustFired() {
        val first = w2_one("2026-06-15T12:04:00Z")
        val registered = w2_plan(listOf(first), first.deadlineAtMs - 90 * w2_min)
        val nowMs = registered.first().fireAtMs // 11:04
        val (fired, shown) = w2_consume(registered, registered.first(), emptyMap(), nowMs)
        assertEquals(listOf(60), shown.map { it.leadMinutes })

        // 59.999 seconds later is the same bucket, so the lead stays quiet.
        val inside = w2_one("2026-06-15T12:04:59.999Z")
        assertEquals(first.targetKey, inside.targetKey)
        val quiet = w2_plan(listOf(inside), nowMs, fired.keys, w2_ids(registered))
        assertEquals(listOf(30, 15, 3), quiet.map { it.leadMinutes })

        // One more millisecond changes the key, and a second 60 minute reminder follows a minute after the first.
        val across = w2_one("2026-06-15T12:05:00Z")
        assertEquals(w2_bucket(first) + 1L, w2_bucket(across))
        val replanned = w2_plan(listOf(across), nowMs, fired.keys, w2_ids(registered))
        assertEquals(w2_leads, replanned.map { it.leadMinutes })
        val repeated = w2_consume(replanned, replanned.first(), fired, nowMs + w2_min).second.single()
        assertEquals(60, repeated.leadMinutes)
        assertEquals(nowMs + w2_min, repeated.fireAtMs)
    }

    @Test fun downwardJitterAcrossABucketEdgeDropsALeadThatWasPending() {
        // Four minutes earlier inside one bucket: the 60 minute slot is now past, but it is still delivered.
        val insideNow = w2_ms("2026-06-15T11:02:00Z")
        val inside = w2_plan(listOf(w2_one("2026-06-15T12:04:00Z")), insideNow)
        assertEquals(w2_leads, inside.map { it.leadMinutes })
        val kept = w2_plan(listOf(w2_one("2026-06-15T12:00:00Z")), insideNow, pending = w2_ids(inside))
        assertEquals(w2_leads, kept.map { it.leadMinutes })
        assertEquals(w2_ms("2026-06-15T11:00:00Z"), kept.first().fireAtMs)

        // The same four minutes across the 12:05 edge: the pending ID no longer matches and the lead is lost.
        val acrossNow = w2_ms("2026-06-15T11:03:00Z")
        val across = w2_plan(listOf(w2_one("2026-06-15T12:05:00Z")), acrossNow)
        assertEquals(w2_leads, across.map { it.leadMinutes })
        val dropped = w2_plan(listOf(w2_one("2026-06-15T12:01:00Z")), acrossNow, pending = w2_ids(across))
        assertEquals(listOf(30, 15, 3), dropped.map { it.leadMinutes })
    }

    @Test fun randomFourMinuteJitterNeverDuplicatesOrLosesAnAlarm() {
        val random = Random(0x562B22L)
        val year = w2_ms("2026-01-01T00:00:00Z")
        repeat(300) {
            val mark = year + random.nextInt(52_560) * 600_000L // any ten minute mark in 2026
            val nowMs = mark - (5 + random.nextInt(90)) * w2_min
            val nominal = w2_one(w2_iso(mark))
            val pending = w2_ids(w2_plan(listOf(nominal), nowMs))
            val allIds = w2_leads.map { lead -> BankedResetReminderRules.firedId(nominal.targetKey, lead) }.toSet()
            repeat(4) {
                val refreshed = w2_one(w2_iso(mark + random.nextInt(480_001) - 240_000L))
                assertEquals(nominal.targetKey, refreshed.targetKey)
                val replanned = w2_ids(w2_plan(listOf(refreshed), nowMs, pending = pending))
                assertTrue(replanned.containsAll(pending))
                assertTrue(allIds.containsAll(replanned))
                assertTrue(w2_plan(listOf(refreshed), nowMs, allIds, pending).isEmpty())
            }

            // Away from the marks, jitter changes the key exactly when it crosses a bucket edge.
            val expiry = mark + random.nextInt(600_000) - 300_000L
            val moved = expiry + random.nextInt(480_001) - 240_000L
            val sameBucket = (expiry + 300_000L) / 600_000L == (moved + 300_000L) / 600_000L
            assertEquals(
                "$expiry -> $moved",
                sameBucket, w2_one(w2_iso(expiry)).targetKey == w2_one(w2_iso(moved)).targetKey,
            )
        }
    }

    @Test fun armedStatusMatchesTheNominalOrTheCutoffBucketWithinJitter() {
        val nominal = w2_ms("2026-06-15T12:00:00Z")
        val cutoff = w2_ms("2026-06-15T09:00:00Z")
        val trigger = nominal - 10 * w2_min
        val account = w2_account(w2_credit(w2_iso(nominal), effective = w2_iso(cutoff)))
        val plain = w2_extract(account).single()
        assertEquals(cutoff, plain.expiresAtMs)
        for (reported in listOf(nominal, cutoff)) {
            for (jitter in listOf(-300_000L, -240_000L, 0L, 240_000L, 299_999L)) {
                val status = w2_status(w2_iso(reported + jitter), w2_iso(trigger))
                val armed = w2_extract(account, status = status).single()
                assertEquals(plain.copy(triggerAtMs = trigger, isAutoRedeemArmed = true), armed)
                assertEquals(cutoff, armed.deadlineAtMs)
            }
        }

        for (jitter in listOf(-300_001L, 300_000L)) {
            // Past the edge and without a label, the card stays unarmed and a second target appears.
            val reported = w2_iso(nominal + jitter)
            val split = w2_extract(account, status = w2_status(reported, w2_iso(trigger)))
            assertEquals(2, split.size)
            assertEquals(plain, split.single { !it.isAutoRedeemArmed })
            assertEquals(nominal + jitter, split.single { it.isAutoRedeemArmed }.expiresAtMs)
            // A matching credit label still finds the card.
            val labelled = w2_extract(account, status = w2_status(reported, w2_iso(trigger), "Weekly boost")).single()
            assertEquals(plain.targetKey, labelled.targetKey)
            assertTrue(labelled.isAutoRedeemArmed)
        }
    }

    @Test fun bucketMatchOutranksALabelMatchAndTheLabelBreaksNominalVersusCutoffTies() {
        val nominal = "2026-06-15T12:00:00Z"
        val cutoff = "2026-06-15T09:00:00Z"
        fun armedExpiry(credits: List<RemoteBankedReset>, label: String?): String {
            val status = w2_status(nominal, "2026-06-15T11:50:00Z", label)
            val targets = w2_extract(w2_account(*credits.toTypedArray()), status = status)
            return w2_iso(targets.single { it.isAutoRedeemArmed }.expiresAtMs)
        }

        // The right expiry beats the right label on another grant, in either order.
        val decoy = w2_credit("2026-06-15T15:00:00Z", label = "Boost", id = "decoy")
        val real = w2_credit(nominal, label = "Renamed", id = "real")
        assertEquals(nominal, armedExpiry(listOf(decoy, real), "Boost"))
        assertEquals(nominal, armedExpiry(listOf(real, decoy), "Boost"))

        // Both grants share the nominal expiry, but a subscription cuts one off earlier. The label decides.
        val cut = w2_credit(nominal, effective = cutoff, label = "Cut", id = "cut")
        val full = w2_credit(nominal, label = "Full", id = "full")
        for (order in listOf(listOf(cut, full), listOf(full, cut))) {
            assertEquals(cutoff, armedExpiry(order, "Cut"))
            assertEquals(nominal, armedExpiry(order, "Full"))
        }
        // Without a label, the first listed grant wins.
        assertEquals(cutoff, armedExpiry(listOf(cut, full), null))
        assertEquals(nominal, armedExpiry(listOf(full, cut), null))
    }

    // ════════════════════════════════════════════════════════════════════════
    // (B2) BankedResetReminderRules: 64-Alarm Cap, Cutoff < Trigger & Privacy
    // ════════════════════════════════════════════════════════════════════════

    private val w3_minute = 60_000L
    private val w3_now = Instant.parse("2030-01-01T09:00:00Z").toEpochMilli()
    private val w3_seoul: ZoneId = ZoneId.of("Asia/Seoul")

    /** Eight custom intervals, longest first, which is also the order they fire in. */
    private val w3_leads = listOf(240, 180, 90, 45, 25, 12, 7, 2)

    private val w3_email = "secret.user+canary99@corp-internal.example.org"
    private val w3_nickname = "MyPrivateVaultAccount"
    private val w3_creditLabel = "Promo-VIP-Token-7788"
    private val w3_skipReason = "87% remaining on alice@corp.io — 42.5% used"

    /** First line of the full copy for [w3_cutoffTarget]. */
    private val w3_cutoffHeader = "Claude Code · $w3_nickname · $w3_creditLabel"
    private val w3_keyShape = Regex(
        "(codex|claude|antigravity|unknown)/" +
            "[0-9a-f]{8}-[0-9a-f]{4}-3[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}/[0-9]+",
    )

    // ---- Builders ----

    private fun w3_iso(ms: Long): String = Instant.ofEpochMilli(ms).toString()

    /** Reads back [w3_iso]. The fuzzers also use "bad" and null, which have no value. */
    private fun w3_ms(iso: String?): Long? =
        iso?.takeIf { it.endsWith("Z") }?.let { Instant.parse(it).toEpochMilli() }

    private fun w3_clock(ms: Long, zone: ZoneId): String {
        val time = Instant.ofEpochMilli(ms).atZone(zone)
        return String.format(Locale.ROOT, "%02d:%02d", time.hour, time.minute)
    }

    private fun w3_bucket(ms: Long): Long = (ms / 1_000L + 300L) / 600L

    /** A random instant in the same ten minute bucket as [ms]. */
    private fun w3_sameBucket(random: Random, ms: Long): Long =
        w3_bucket(ms) * 600_000L - 300_000L + random.nextInt(600_000)

    private fun w3_grant(
        id: String, expiresAtMs: Long, label: String = "Boost $id", effectiveMs: Long? = null,
    ) = RemoteBankedReset(
        id, label, expiresAt = w3_iso(expiresAtMs), effectiveExpiresAt = effectiveMs?.let { w3_iso(it) },
        cutoffBySubscription = effectiveMs != null && effectiveMs < expiresAtMs,
    )

    private fun w3_account(
        id: String, label: String, grants: List<RemoteBankedReset>,
        provider: Provider = Provider.Codex, enabled: Boolean = true,
    ) = RemoteAccountCard(
        id = id, provider = provider, providerName = provider.label, label = label, tierLabel = "Pro",
        enabled = enabled, bankedResets = grants,
    )

    /** The Mac's summary for [grant]. It reports the nominal expiry even when the subscription ends first. */
    private fun w3_status(
        account: RemoteAccountCard, grant: RemoteBankedReset, triggerMs: Long?, skipReason: String? = null,
    ) = RemoteAutoRedeemStatus(
        armedCount = 1, nextCreditLabel = grant.label, nextAccountLabel = account.label,
        nextProvider = account.provider, nextExpiresAt = grant.expiresAt,
        nextTriggerAt = triggerMs?.let { w3_iso(it) }, nextSkipReason = skipReason,
    )

    private fun w3_extract(
        accounts: List<RemoteAccountCard>, status: RemoteAutoRedeemStatus? = null, nowMs: Long = w3_now,
    ): List<BankedResetReminderTarget> = BankedResetReminderRules.extractTargets(
        RemoteQuotas(generatedAt = w3_iso(nowMs), accounts = accounts, autoRedeemStatus = status),
        nowMs, ZoneOffset.UTC,
    )

    private fun w3_target(key: String, expiresAtMs: Long, triggerAtMs: Long? = null) = BankedResetReminderTarget(
        targetKey = key, providerName = "Codex", accountLabel = w3_nickname, creditLabel = w3_creditLabel,
        expiresAtMs = expiresAtMs, triggerAtMs = triggerAtMs, isAutoRedeemArmed = triggerAtMs != null,
    )

    /** Ten accounts with four resets each. All expire at least five hours from now, so all 320 leads are ahead. */
    private fun w3_fleet(): List<RemoteAccountCard> {
        val providers = Provider.values()
        return List(10) { a ->
            w3_account(
                "fleet-$a", "owner$a@example.com",
                List(4) { r -> w3_grant("fleet-$a-$r", w3_now + (300L + a * 17L + r * 240L) * w3_minute) },
                providers[a % providers.size],
            )
        }
    }

    /** One armed reset whose subscription ends at [cutoffMs], before its nominal expiry. */
    private fun w3_cutoffTarget(
        nominalMs: Long, cutoffMs: Long, triggerMs: Long?, nowMs: Long = w3_now,
    ): BankedResetReminderTarget {
        val grant = w3_grant("cutoff", nominalMs, w3_creditLabel, cutoffMs)
        val account = w3_account("cutoff-account", w3_nickname, listOf(grant), Provider.Claude)
        return w3_extract(listOf(account), w3_status(account, grant, triggerMs, w3_skipReason), nowMs).single()
    }

    private fun w3_plan(
        targets: List<BankedResetReminderTarget>,
        nowMs: Long = w3_now,
        leads: List<Int> = w3_leads,
        fired: Set<String> = emptySet(),
        pending: Set<String> = emptySet(),
    ): List<BankedResetReminderAlarm> = BankedResetReminderRules.planAlarms(
        targets, MobileAlertSettings(bankedResetReminderMinutes = leads), nowMs, fired, pendingIds = pending,
    )

    private fun w3_copy(
        target: BankedResetReminderTarget, lead: Int, shownAtMs: Long, korean: Boolean,
        privacy: Boolean = false, zone: ZoneId = ZoneOffset.UTC,
    ): Pair<String, String> =
        BankedResetReminderRules.buildNotificationCopy(target, lead, shownAtMs, korean, privacy, zone)

    // ---- Expected results, written independently of the production code ----

    private fun w3_earliest(grant: RemoteBankedReset): Long? =
        listOfNotNull(w3_ms(grant.expiresAt), w3_ms(grant.effectiveExpiresAt)).minOrNull()

    private fun w3_key(account: RemoteAccountCard, expiryMs: Long): String {
        val identity = account.id.ifBlank { account.label.trim().lowercase() }
        val hash = UUID.nameUUIDFromBytes(identity.toByteArray())
        return "${account.provider.name.lowercase()}/$hash/${w3_bucket(expiryMs)}"
    }

    private fun w3_id(slot: BankedResetReminderAlarm): String =
        BankedResetReminderRules.firedId(slot.targetKey, slot.leadMinutes)

    private fun w3_ids(slots: List<BankedResetReminderAlarm>): Set<String> = slots.map { w3_id(it) }.toSet()

    private fun w3_allIds(targets: List<BankedResetReminderTarget>, leads: List<Int> = w3_leads): Set<String> =
        targets.flatMap { target -> leads.map { BankedResetReminderRules.firedId(target.targetKey, it) } }.toSet()

    /** Every slot that may be registered, before the cap. */
    private fun w3_eligible(
        targets: List<BankedResetReminderTarget>,
        leads: List<Int>,
        nowMs: Long,
        fired: Set<String> = emptySet(),
        pending: Set<String> = emptySet(),
    ): Set<BankedResetReminderAlarm> {
        val slots = linkedSetOf<BankedResetReminderAlarm>()
        for (target in targets) {
            if (target.expiresAtMs <= nowMs) continue
            val deadlineMs = target.triggerAtMs?.takeIf { it < target.expiresAtMs } ?: target.expiresAtMs
            for (lead in leads) {
                val slot = BankedResetReminderAlarm(target.targetKey, lead, deadlineMs - lead * w3_minute)
                val id = w3_id(slot)
                if (id !in fired && (slot.fireAtMs > nowMs || id in pending)) slots.add(slot)
            }
        }
        return slots
    }

    /** Strict order on fire time, then target key, then lead. */
    private fun w3_before(a: BankedResetReminderAlarm, b: BankedResetReminderAlarm): Boolean = when {
        a.fireAtMs != b.fireAtMs -> a.fireAtMs < b.fireAtMs
        a.targetKey != b.targetKey -> a.targetKey < b.targetKey
        else -> a.leadMinutes < b.leadMinutes
    }

    /** The plan is full, ordered, and no slot that was left out comes before one that was chosen. */
    private fun w3_assertBestSlots(
        message: String, plan: List<BankedResetReminderAlarm>, eligible: Set<BankedResetReminderAlarm>,
    ) {
        assertEquals(message, minOf(64, eligible.size), plan.size)
        assertTrue(message, eligible.containsAll(plan))
        assertTrue(message, plan.zipWithNext().all { (a, b) -> w3_before(a, b) })
        val last = plan.lastOrNull() ?: return
        assertTrue(message, (eligible - plan.toSet()).all { w3_before(last, it) })
    }

    private fun w3_duration(minutes: Int, korean: Boolean): String {
        val hours = if (korean) "${minutes / 60}시간" else "${minutes / 60}h"
        val rest = if (korean) "${minutes % 60}분" else "${minutes % 60}m"
        return when {
            minutes < 60 -> rest
            minutes % 60 == 0 -> hours
            else -> "$hours $rest"
        }
    }

    private fun w3_title(minutesLeft: Int, autoFirst: Boolean, korean: Boolean): String {
        val time = w3_duration(minutesLeft, korean)
        val koreanVerb = if (autoFirst) "사용" else "만료"
        return when {
            minutesLeft == 0 && korean -> "💻 리셋권을 지금 확인하세요 — Mac을 열어두세요"
            minutesLeft == 0 -> "💻 Check your banked reset now — Open your Mac"
            korean -> "💻 리셋권 $koreanVerb $time 전 — Mac을 열어두세요"
            autoFirst -> "💻 Banked reset in $time — Open your Mac"
            else -> "💻 Banked reset expires in $time — Open your Mac"
        }
    }

    private fun w3_assertNoLeak(message: String, text: String, secrets: List<String>) {
        assertFalse("$message: @ in $text", text.contains('@'))
        assertFalse("$message: % in $text", text.contains('%'))
        for (secret in secrets) {
            assertFalse("$message: $secret in $text", text.contains(secret, ignoreCase = true))
        }
    }

    // ---- Random state ----

    private fun w3_randomLeads(random: Random, count: Int): List<Int> {
        val leads = linkedSetOf<Int>()
        while (leads.size < count) leads.add(1 + random.nextInt(1_440))
        return leads.toList()
    }

    /** A grant with a random mix of nominal, earlier, later, missing and malformed expiry fields. */
    private fun w3_randomGrant(random: Random, id: String, nominalMs: Long): RemoteBankedReset {
        val nominal = w3_iso(nominalMs)
        val shiftMs = (1L + random.nextInt(90)) * w3_minute
        val (expires, effective) = when (random.nextInt(6)) {
            0 -> nominal to null
            1 -> nominal to w3_iso(nominalMs - shiftMs)
            2 -> nominal to w3_iso(nominalMs + shiftMs)
            3 -> null to nominal
            4 -> nominal to "bad"
            else -> "bad" to null
        }
        return RemoteBankedReset(id, "Boost $id", expiresAt = expires, effectiveExpiresAt = effective)
    }

    /** A crowded account has four separate resets, the first one doubled, that are all over a day away. */
    private fun w3_randomAccount(random: Random, name: String, nowMs: Long, crowded: Boolean): RemoteAccountCard {
        val grants = mutableListOf<RemoteBankedReset>()
        repeat(if (crowded) 4 else random.nextInt(6)) { r ->
            val minutes = if (crowded) 1_500 + r * 60 + random.nextInt(20) else random.nextInt(2_400) - 240
            val nominalMs = nowMs + minutes * w3_minute
            grants.add(if (crowded) w3_grant("$name-$r", nominalMs) else w3_randomGrant(random, "$name-$r", nominalMs))
            val doubled = if (crowded) r == 0 else random.nextInt(3) == 0
            if (doubled) grants.add(w3_grant("$name-$r-twin", w3_sameBucket(random, nominalMs)))
        }
        val providers = Provider.values()
        return w3_account(
            id = if (random.nextInt(5) == 0) " " else "id-$name", // a blank ID falls back to the label
            label = "$name@example.com",
            grants = grants,
            provider = providers[random.nextInt(providers.size)],
            enabled = crowded || random.nextInt(5) != 0,
        )
    }

    // ---- 1. The 64 alarm cap ----

    @Test fun capSelectsTheEarliest64Of320CandidatesAcrossTenAccounts() {
        val fleet = w3_fleet()
        val targets = w3_extract(fleet)
        assertEquals(40, targets.map { it.targetKey }.toSet().size)
        assertEquals(
            fleet.flatMap { it.bankedResets }.mapNotNull { w3_ms(it.expiresAt) }.sorted(),
            targets.map { it.expiresAtMs },
        )
        val eligible = w3_eligible(targets, w3_leads, w3_now)
        assertEquals(320, eligible.size)

        val plan = w3_plan(targets)
        assertEquals(64, BankedResetReminderRules.MAX_REGISTERED_OS_ALARMS)
        assertEquals(64, plan.size)
        w3_assertBestSlots("fleet", plan, eligible)
        val leftOut = eligible - plan.toSet()
        assertEquals(256, leftOut.size)
        assertTrue(plan.maxOf { it.fireAtMs } <= leftOut.minOf { it.fireAtMs })
    }

    @Test fun everyCapSizeIsAPrefixOfTheUncappedOrder() {
        val targets = w3_extract(w3_fleet())
        val settings = MobileAlertSettings(bankedResetReminderMinutes = w3_leads)
        val everything = BankedResetReminderRules.planAlarms(targets, settings, w3_now, maxAlarms = Int.MAX_VALUE)
        assertEquals(320, everything.size)
        assertEquals(w3_eligible(targets, w3_leads, w3_now), everything.toSet())
        for (cap in -1..330) {
            val plan = BankedResetReminderRules.planAlarms(targets, settings, w3_now, maxAlarms = cap)
            assertEquals("cap $cap", everything.take(cap.coerceAtLeast(0)), plan)
        }
        assertEquals(everything.take(64), w3_plan(targets))
    }

    @Test fun aMoreUrgentResetListedLastEvictsOnlyTheLatestSlots() {
        val targets = w3_extract(w3_fleet())
        val before = w3_plan(targets)
        val after = w3_plan(targets + w3_target("urgent", w3_now + 10 * w3_minute))
        // Its six longer leads are already past and claim nothing.
        assertEquals(
            listOf(7, 2).map { BankedResetReminderAlarm("urgent", it, w3_now + (10 - it) * w3_minute) },
            after.take(2),
        )
        assertEquals(before.take(62), after.drop(2))
    }

    @Test fun simultaneousDeadlinesFillTheLastSlotsByTargetKeyUnderAnyShuffle() {
        val random = Random(0x562C31L)
        val accounts = List(10) { a ->
            w3_account("tied-$a", "tied$a@example.com", List(4) { r ->
                w3_grant("tied-$a-$r", w3_now + (300L + r * 240L) * w3_minute)
            })
        }
        val targets = w3_extract(accounts)
        val plan = w3_plan(targets)
        // The first shared expiry alone offers 80 slots: six leads fit completely and the seventh only in part.
        assertEquals(
            mapOf(240 to 10, 180 to 10, 90 to 10, 45 to 10, 25 to 10, 12 to 10, 7 to 4),
            plan.groupingBy { it.leadMinutes }.eachCount(),
        )
        val firstExpiry = w3_now + 300 * w3_minute
        val tiedKeys = targets.filter { it.expiresAtMs == firstExpiry }.map { it.targetKey }.sorted()
        assertEquals(10, tiedKeys.size)
        for ((lead, slots) in plan.groupBy { it.leadMinutes }) {
            assertEquals("lead $lead", tiedKeys.take(slots.size), slots.map { it.targetKey })
        }

        repeat(100) { round ->
            val shuffled = accounts.map { it.copy(bankedResets = it.bankedResets.shuffled(random)) }.shuffled(random)
            assertEquals(
                "round $round", plan,
                w3_plan(w3_extract(shuffled).shuffled(random), leads = w3_leads.shuffled(random)),
            )
        }
    }

    @Test fun tiesFallBackToTargetKeyAndThenToTheShorterLead() {
        val base = w3_now + 300 * w3_minute
        val later = base + 30 * w3_minute
        fun slot(key: String, lead: Int, minutesBeforeBase: Int) =
            BankedResetReminderAlarm(key, lead, base - minutesBeforeBase * w3_minute)

        // The 60 minute lead of "a" and the 30 minute lead of "b" share an instant, so the key decides.
        val crossed = listOf(w3_target("b", base), w3_target("a", later))
        val crossedPlan = listOf(slot("b", 60, 60), slot("a", 60, 30), slot("b", 30, 30), slot("a", 30, 0))
        // extractTargets never repeats a key. If a list ever did, the shorter lead goes first.
        val repeated = listOf(w3_target("a", base), w3_target("a", later))
        val repeatedPlan = listOf(slot("a", 60, 60), slot("a", 30, 30), slot("a", 60, 30), slot("a", 30, 0))
        for ((targets, expected) in listOf(crossed to crossedPlan, repeated to repeatedPlan)) {
            for (leads in listOf(listOf(30, 60), listOf(60, 30))) {
                assertEquals(expected, w3_plan(targets, leads = leads))
                assertEquals(expected, w3_plan(targets.asReversed(), leads = leads))
            }
        }
    }

    @Test fun expiredResetsNeverHoldASlotEvenWhenTheirAlarmsArePending() {
        val fleet = w3_fleet()
        val live = w3_extract(fleet)
        val plan = w3_plan(live)
        // Overdue pending leads sort first, so each of these could evict eight live ones. The first expires right now.
        val expired = List(64) { w3_target("expired-$it", w3_now - it * w3_minute) }
        assertEquals(plan, w3_plan(expired + live, pending = w3_allIds(expired)))

        // With one millisecond to live, pending leads still count and unregistered ones do not.
        val barelyAlive = w3_target("barely-alive", w3_now + 1)
        assertEquals(plan, w3_plan(live + barelyAlive))
        val revived = w3_plan(expired + live + barelyAlive, pending = w3_allIds(expired + barelyAlive))
        assertEquals(w3_leads.map { "barely-alive" to it }, revived.take(8).map { it.targetKey to it.leadMinutes })
        assertEquals(plan.take(56), revived.drop(8))

        val stale = w3_account(
            "stale", "stale@example.com", List(4) { w3_grant("stale-$it", w3_now - it * 20 * w3_minute) },
        )
        assertEquals(live, w3_extract(fleet + stale))
    }

    @Test fun missedLeadsOnlyKeepASlotWhileTheirRegistrationIsPending() {
        val targets = w3_extract(w3_fleet())
        val first = w3_plan(targets).first()
        assertEquals(w3_now + 60 * w3_minute, first.fireAtMs)
        // A lead due this very millisecond is already past, so only its registration can save it.
        assertTrue(first in w3_plan(targets, first.fireAtMs - 1))
        assertFalse(first in w3_plan(targets, first.fireAtMs))
        assertEquals(first, w3_plan(targets, first.fireAtMs, pending = setOf(w3_id(first))).first())

        for (offset in 0L..1_180L step 20L) {
            val nowMs = w3_now + offset * w3_minute
            val unregistered = w3_plan(targets, nowMs)
            assertTrue("offset $offset", unregistered.all { it.fireAtMs > nowMs })
            w3_assertBestSlots("offset $offset", unregistered, w3_eligible(targets, w3_leads, nowMs))

            // The alarms as a sync two hours earlier left them, some of them overdue by now.
            val pending = w3_ids(w3_plan(targets, nowMs - 120 * w3_minute))
            val replanned = w3_plan(targets, nowMs, pending = pending)
            w3_assertBestSlots(
                "offset $offset, pending", replanned, w3_eligible(targets, w3_leads, nowMs, pending = pending),
            )
        }
        // The last reset expires 1,173 minutes in. After that not even pending leads remain.
        assertTrue(w3_plan(targets, w3_now + 1_180 * w3_minute, pending = w3_allIds(targets)).isEmpty())
    }

    @Test fun firedSlotsAreNeverReplannedSoTheFleetDrainsInFiveFullPages() {
        val targets = w3_extract(w3_fleet())
        val fired = linkedSetOf<String>()
        val drained = mutableListOf<BankedResetReminderAlarm>()
        repeat(5) { page ->
            // A fired slot stays out even if its registration still counts as pending.
            val plan = w3_plan(targets, fired = fired, pending = fired)
            assertEquals("page $page", 64, plan.size)
            assertTrue("page $page", plan.none { w3_id(it) in fired })
            drained.addAll(plan)
            fired.addAll(w3_ids(plan))
        }
        assertEquals(320, fired.size)
        assertTrue(w3_plan(targets, fired = fired, pending = fired).isEmpty())
        assertEquals(w3_eligible(targets, w3_leads, w3_now), drained.toSet())
        assertTrue(drained.zipWithNext().all { (a, b) -> w3_before(a, b) })
    }

    @Test fun onTimeDeliveriesRollTheWindowThroughAll320Leads() {
        val targets = w3_extract(w3_fleet())
        var fired: Map<String, Long> = emptyMap()
        var registered = w3_plan(targets)
        val shown = mutableListOf<BankedResetReminderAlarm>()
        while (registered.isNotEmpty()) {
            val next = registered.first()
            val (updated, due) = BankedResetReminderRules.consumeDueAlarms(registered, next, fired, next.fireAtMs)
            assertTrue("$next was not shown", next in due)
            assertTrue("$next came with others", due.all { it.fireAtMs == next.fireAtMs })
            shown.addAll(due)
            fired = updated
            registered = w3_plan(targets, next.fireAtMs, fired = fired.keys, pending = w3_ids(registered))
            assertEquals(minOf(64, 320 - fired.size), registered.size)
        }
        assertEquals(320, shown.size)
        assertEquals(w3_eligible(targets, w3_leads, w3_now), shown.toSet())
    }

    @Test fun aFullTableOfOverdueSlotsIsConsumedTogetherAndFreesEverySlot() {
        // With leads of 17 to 24 hours, the whole table can go overdue while every reset is still live.
        val leads = List(8) { 1_440 - it * 60 }
        val targets = w3_extract(List(10) { a ->
            w3_account("doze-$a", "doze$a@example.com", List(4) { r ->
                w3_grant("doze-$a-$r", w3_now + (1_500L + (a * 4 + r) * 11L) * w3_minute)
            })
        })
        val registered = w3_plan(targets, leads = leads)
        assertEquals(64, registered.size)
        val wake = registered.last().fireAtMs
        assertTrue(targets.all { it.expiresAtMs > wake })
        // A sync before any delivery changes nothing: overdue slots keep their place.
        assertEquals(registered, w3_plan(targets, wake, leads, pending = w3_ids(registered)))

        for (triggered in listOf(registered.first(), registered[31], registered.last())) {
            val (fired, due) = BankedResetReminderRules.consumeDueAlarms(registered, triggered, emptyMap(), wake)
            assertEquals(w3_ids(registered), fired.keys)
            // One reminder per reset, with the shortest lead that came due.
            assertEquals(
                registered.groupBy { it.targetKey }.mapValues { (_, slots) -> slots.minOf { it.leadMinutes } },
                due.associate { it.targetKey to it.leadMinutes },
            )
            assertEquals(due.size, due.map { it.targetKey }.toSet().size)

            val refilled = w3_plan(targets, wake, leads, fired.keys, w3_ids(registered))
            assertEquals(64, refilled.size)
            w3_assertBestSlots("refilled", refilled, w3_eligible(targets, leads, wake, fired.keys))
        }

        // Another hour of sleep also runs past leads the cap had left out. Nothing registered those: they are skipped.
        val later = wake + 60 * w3_minute
        val skipped = w3_eligible(targets, leads, w3_now).filter { it.fireAtMs > wake && it.fireAtMs <= later }
        assertTrue(skipped.isNotEmpty())
        val (lateFired, _) =
            BankedResetReminderRules.consumeDueAlarms(registered, registered.first(), emptyMap(), later)
        val afterwards = w3_plan(targets, later, leads, lateFired.keys, w3_ids(registered))
        assertEquals(64, afterwards.size)
        assertTrue(afterwards.all { it.fireAtMs > later })
    }

    @Test fun fuzz400FleetsAgreeWithAnIndependentModelOfTheCap() {
        val random = Random(0x562C3L)
        var overflowing = 0
        var merged = 0
        repeat(400) { case ->
            val message = "case $case"
            val nowMs = w3_now + random.nextInt(86_400_000)
            // Every fourth fleet has 10 accounts, 4 resets and 8 leads, all still ahead, so it must overflow the cap.
            val crowded = case % 4 == 0
            val leads = w3_randomLeads(random, if (crowded) 8 else 1 + random.nextInt(8))
            val accounts = List(if (crowded) 10 else 1 + random.nextInt(10)) { a ->
                w3_randomAccount(random, "c$case-a$a", nowMs, crowded)
            }

            // Earliest expiry and number of grants for each account and ten minute bucket.
            val model = linkedMapOf<String, Pair<Long, Int>>()
            val armable = mutableListOf<Pair<RemoteAccountCard, RemoteBankedReset>>()
            for (account in accounts.filter { it.enabled }) {
                for (grant in account.bankedResets) {
                    val expiryMs = w3_earliest(grant) ?: continue
                    val key = w3_key(account, expiryMs)
                    val known = model[key]
                    model[key] = if (known == null) expiryMs to 1 else minOf(known.first, expiryMs) to known.second + 1
                    if (w3_ms(grant.expiresAt) != null) armable.add(account to grant)
                }
            }
            val armed = if (case % 8 < 4 && armable.isNotEmpty()) armable[random.nextInt(armable.size)] else null
            val triggerMs = armed?.let { (_, grant) -> w3_ms(grant.expiresAt) }?.minus(random.nextInt(31) * w3_minute)
            val armedKey = armed?.let { (account, grant) -> w3_earliest(grant)?.let { w3_key(account, it) } }
            val status = armed?.let { (account, grant) -> w3_status(account, grant, triggerMs) }

            val expected = model.filterValues { (expiryMs, _) -> expiryMs > nowMs }
            val targets = w3_extract(accounts, status, nowMs)
            assertEquals(message, expected.size, targets.size)
            assertEquals(message, expected, targets.associate { it.targetKey to (it.expiresAtMs to it.creditCount) })
            assertEquals(
                message, listOfNotNull(armedKey).filter { it in expected },
                targets.filter { it.isAutoRedeemArmed }.map { it.targetKey },
            )

            val modelTargets = expected.map { (key, grants) ->
                w3_target(key, grants.first, triggerMs.takeIf { key == armedKey })
            }
            val ids = w3_allIds(modelTargets, leads).toList()
            val fired = ids.filter { random.nextInt(5) == 0 }.take(100).toSet()
            val pending = ids.filter { random.nextInt(3) == 0 }.toSet()
            val eligible = w3_eligible(modelTargets, leads, nowMs, fired, pending)

            // Expired targets, unknown fired IDs, and repeated or invalid intervals must not change the plan.
            val expired = List(random.nextInt(4)) { w3_target("expired-$it", nowMs - random.nextInt(1_000)) }
            val plan = w3_plan(
                (targets + expired).shuffled(random), nowMs,
                leads = (leads + leads.first() + listOf(0, -5, 1_441)).shuffled(random),
                fired = fired + "unknown-reset/60", pending = pending + w3_allIds(expired, leads),
            )
            w3_assertBestSlots(message, plan, eligible)

            val reordered = accounts.map { it.copy(bankedResets = it.bankedResets.shuffled(random)) }.shuffled(random)
            assertEquals(
                message, plan,
                w3_plan(w3_extract(reordered, status, nowMs), nowMs, leads.shuffled(random), fired, pending),
            )
            if (eligible.size > 64) overflowing++
            merged += targets.count { it.creditCount > 1 }
        }
        assertTrue("$overflowing fleets overflowed", overflowing >= 100)
        assertTrue("$merged merged resets", merged >= 1_000)
    }

    // ---- 2. Subscription cutoff against the auto-redeem trigger ----

    @Test fun subscriptionCutoffMovesEveryAlarmAndTheCopyAheadOfTheLateTrigger() {
        val cutoff = w3_now + 540 * w3_minute // 18:00 UTC
        val trigger = cutoff + 50 * w3_minute // 18:50, ten minutes before the nominal expiry
        val target = w3_cutoffTarget(trigger + 10 * w3_minute, cutoff, trigger)
        assertEquals(cutoff, target.expiresAtMs)
        assertEquals(cutoff, target.deadlineAtMs)
        assertEquals(trigger, target.triggerAtMs)
        assertEquals(w3_skipReason, target.skipReason)
        assertTrue(target.isAutoRedeemArmed)

        // Counted from the trigger, the 45 minute lead would arrive at 18:05, after the reset is gone.
        val plan = w3_plan(listOf(target))
        assertEquals(w3_leads.map { cutoff - it * w3_minute }, plan.map { it.fireAtMs })
        for (slot in plan) {
            val (title, body) = w3_copy(target, slot.leadMinutes, slot.fireAtMs, korean = false)
            assertEquals(w3_title(slot.leadMinutes, autoFirst = false, korean = false), title)
            assertEquals(
                "$w3_cutoffHeader\nExpires 18:00\nIt expires before auto-redeem. Redeem it on your Mac.", body,
            )
            val (koreanTitle, koreanBody) = w3_copy(target, slot.leadMinutes, slot.fireAtMs, korean = true)
            assertEquals(w3_title(slot.leadMinutes, autoFirst = false, korean = true), koreanTitle)
            assertEquals(
                "$w3_cutoffHeader\n만료 18:00\n자동 사용 전에 만료됩니다. Mac에서 직접 사용하세요.", koreanBody,
            )
        }
    }

    @Test fun autoRedeemWinsATieAndTheManualWarningStartsOneMillisecondEarlier() {
        val trigger = w3_now + 590 * w3_minute // 18:50 UTC
        val nominal = trigger + 10 * w3_minute
        for ((cutoff, clock) in listOf(trigger - 1 to "18:49", trigger to "18:50", trigger + 1 to "18:50")) {
            val manual = cutoff < trigger
            val target = w3_cutoffTarget(nominal, cutoff, trigger)
            assertEquals(cutoff, target.expiresAtMs)
            assertEquals(trigger, target.triggerAtMs)
            assertEquals(minOf(cutoff, trigger), target.deadlineAtMs)
            val slot = w3_plan(listOf(target), leads = listOf(30)).single()
            assertEquals(minOf(cutoff, trigger) - 30 * w3_minute, slot.fireAtMs)

            for (korean in listOf(true, false)) {
                val (title, body) = w3_copy(target, 30, slot.fireAtMs, korean)
                assertEquals(w3_title(30, autoFirst = !manual, korean = korean), title)
                val expected = when {
                    manual && korean -> "만료 $clock\n자동 사용 전에 만료됩니다. Mac에서 직접 사용하세요."
                    manual -> "Expires $clock\nIt expires before auto-redeem. Redeem it on your Mac."
                    korean -> "자동 사용 18:50 · 만료 $clock\nMac을 깨우고 잠자기 모드를 해제해 두세요.\n" +
                        "자동 사용을 건너뛸 수 있어요 · $w3_skipReason"
                    else -> "Auto-redeem 18:50 · Expires $clock\nWake your Mac and keep it awake.\n" +
                        "May skip auto-redeem · $w3_skipReason"
                }
                assertEquals("$w3_cutoffHeader\n$expected", body)
            }
        }
    }

    @Test fun anArmedResetWithoutATriggerCountsDownToItsCutoffWithoutPromisingATime() {
        val cutoff = w3_now + 540 * w3_minute
        val target = w3_cutoffTarget(cutoff + 60 * w3_minute, cutoff, triggerMs = null)
        assertTrue(target.isAutoRedeemArmed)
        assertNull(target.triggerAtMs)
        assertEquals(cutoff, target.deadlineAtMs)
        assertEquals(w3_leads.map { cutoff - it * w3_minute }, w3_plan(listOf(target)).map { it.fireAtMs })
        for (korean in listOf(true, false)) {
            val (title, body) = w3_copy(target, 12, cutoff - 12 * w3_minute, korean)
            assertEquals(w3_title(12, autoFirst = false, korean = korean), title)
            val expected = if (korean) {
                "만료 18:00\nMac을 깨우고 잠자기 모드를 해제해 두세요.\n자동 사용을 건너뛸 수 있어요 · $w3_skipReason"
            } else {
                "Expires 18:00\nWake your Mac and keep it awake.\nMay skip auto-redeem · $w3_skipReason"
            }
            assertEquals("$w3_cutoffHeader\n$expected", body)
        }
    }

    @Test fun lateDeliveriesCountDownToTheCutoffInsteadOfTheTrigger() {
        val cutoff = w3_now + 540 * w3_minute
        val trigger = cutoff + 50 * w3_minute
        val target = w3_cutoffTarget(trigger + 10 * w3_minute, cutoff, trigger)
        val scheduled = cutoff - 30 * w3_minute
        for ((lateMs, time) in listOf(
            0L to "30m", 1L to "30m", w3_minute to "29m", 29 * w3_minute to "1m", 30 * w3_minute - 1 to "1m",
        )) {
            val (title, _) = w3_copy(target, 30, scheduled + lateMs, korean = false)
            assertEquals("💻 Banked reset expires in $time — Open your Mac", title)
        }
        // From the cutoff on, the time left until the trigger must not read as time to spare.
        for (overdueMs in listOf(0L, 1L, 50 * w3_minute)) {
            val (title, body) = w3_copy(target, 30, cutoff + overdueMs, korean = false)
            assertEquals("💻 Check your banked reset now — Open your Mac", title)
            assertEquals(
                "$w3_cutoffHeader\nExpires 18:00\nIt expires before auto-redeem. Redeem it on your Mac.", body,
            )
        }
    }

    @Test fun oneCutoffCollapsesSeveralGrantsIntoASingleManualReminder() {
        val cutoff = w3_now + 540 * w3_minute
        val grants = List(3) {
            w3_grant("plan-end-$it", cutoff + (60L + it * 300L) * w3_minute, effectiveMs = cutoff)
        }
        val account = w3_account("ending", w3_nickname, grants, Provider.Claude)
        // Whichever nominal expiry the Mac reports, it has to find the merged reset.
        for (next in grants) {
            val triggerMs = requireNotNull(w3_ms(next.expiresAt)) - 10 * w3_minute
            val target = w3_extract(listOf(account), w3_status(account, next, triggerMs, w3_skipReason)).single()
            assertEquals(3, target.creditCount)
            assertEquals(cutoff, target.expiresAtMs)
            assertEquals(triggerMs, target.triggerAtMs)
            assertEquals(cutoff, target.deadlineAtMs)
            assertEquals(8, w3_plan(listOf(target)).size)

            val shownAtMs = cutoff - 7 * w3_minute
            val (title, body) = w3_copy(target, 7, shownAtMs, korean = false, privacy = true)
            assertEquals("💻 Banked reset expires in 7m — Open your Mac", title)
            assertEquals(
                "Claude Code · ••• · Banked reset ×3\nExpires 18:00\n" +
                    "It expires before auto-redeem. Redeem it on your Mac.",
                body,
            )
            val fullBody = w3_copy(target, 7, shownAtMs, korean = false).second
            assertTrue(fullBody.startsWith("Claude Code · $w3_nickname · ${next.label} ×3\n"))
        }
    }

    @Test fun fuzz500CutoffTimelinesCountDownToWhicheverDeadlineComesFirst() {
        val random = Random(0x562C32L)
        repeat(500) { case ->
            val message = "case $case"
            val nowMs = w3_now + random.nextInt(86_400_000)
            val cutoffMs = nowMs + 1 + random.nextInt(50_000_000)
            val gapMs = 1 + random.nextInt(10_000_000)
            // Too late, exactly at the cutoff, in time (or already past), and never scheduled.
            val triggerMs = when (case % 4) {
                0 -> cutoffMs + gapMs
                1 -> cutoffMs
                2 -> cutoffMs - gapMs
                else -> null
            }
            val nominalMs = maxOf(cutoffMs, triggerMs ?: cutoffMs) + 1 + random.nextInt(10_000_000)
            val target = w3_cutoffTarget(nominalMs, cutoffMs, triggerMs, nowMs)
            val manual = triggerMs != null && triggerMs > cutoffMs
            val autoFirst = triggerMs != null && triggerMs <= cutoffMs
            val deadlineMs = if (triggerMs != null && triggerMs < cutoffMs) triggerMs else cutoffMs
            assertEquals(message, cutoffMs, target.expiresAtMs)
            assertEquals(message, triggerMs, target.triggerAtMs)
            assertEquals(message, deadlineMs, target.deadlineAtMs)

            val leads = w3_randomLeads(random, 1 + random.nextInt(8)).sortedDescending()
            val plan = w3_plan(listOf(target), nowMs, leads)
            assertEquals(
                message, leads.map { deadlineMs - it * w3_minute }.filter { it > nowMs }, plan.map { it.fireAtMs },
            )
            assertTrue(message, plan.all { it.fireAtMs < cutoffMs })

            val lead = leads.first()
            val shownAtMs = nowMs + random.nextInt((cutoffMs - nowMs).toInt())
            val remainingMs = deadlineMs - shownAtMs
            // Whole minutes, rounded up, and never more than the chosen interval.
            val left = if (remainingMs <= 0) 0 else minOf(lead.toLong(), (remainingMs - 1) / w3_minute + 1).toInt()
            for (korean in listOf(true, false)) {
                val (title, body) = w3_copy(target, lead, shownAtMs, korean, zone = w3_seoul)
                assertEquals(message, w3_title(left, autoFirst, korean), title)
                val verb = if (korean) "자동 사용" else "Auto-redeem"
                val schedule =
                    triggerMs?.takeIf { it <= cutoffMs }?.let { "$verb ${w3_clock(it, w3_seoul)} · " }.orEmpty()
                val expires = (if (korean) "만료 " else "Expires ") + w3_clock(cutoffMs, w3_seoul)
                val advice = when {
                    manual && korean -> "자동 사용 전에 만료됩니다. Mac에서 직접 사용하세요."
                    manual -> "It expires before auto-redeem. Redeem it on your Mac."
                    korean -> "Mac을 깨우고 잠자기 모드를 해제해 두세요.\n자동 사용을 건너뛸 수 있어요 · $w3_skipReason"
                    else -> "Wake your Mac and keep it awake.\nMay skip auto-redeem · $w3_skipReason"
                }
                assertEquals(message, "$w3_cutoffHeader\n$schedule$expires\n$advice", body)
            }
        }
    }

    // ---- 3. Lock screen privacy ----

    @Test fun targetKeysHashIdsAndFallbackEmailsIntoVersion3Uuids() {
        val expiry = w3_now + 300 * w3_minute
        val grants = listOf(w3_grant("hashed", expiry, w3_creditLabel))
        val rawId = "acct-RAW-5512@corp-internal.example.org"
        val padded = "  Secret.User+Canary99@Corp-Internal.Example.org "
        fun summary(label: String, provider: Provider? = Provider.Codex) = RemoteAutoRedeemStatus(
            armedCount = 1, nextProvider = provider, nextAccountLabel = label, nextExpiresAt = w3_iso(expiry),
        )

        val byId = listOf(
            w3_extract(listOf(w3_account(rawId, w3_email, grants))),
            w3_extract(listOf(w3_account(rawId, w3_email, emptyList())), summary(w3_email)),
        ).map { it.single() }
        // Blank IDs, a summary without an account and a summary that fits two accounts all fall back to the email.
        val byEmail = listOf(
            w3_extract(listOf(w3_account("", w3_email, grants))),
            w3_extract(listOf(w3_account(" \t\n", padded, grants))),
            w3_extract(emptyList(), summary(padded)),
            w3_extract(
                listOf(w3_account("one", w3_email, emptyList()), w3_account("two", w3_email, emptyList())),
                summary(w3_email),
            ),
        ).map { it.single() }
        val unknown = w3_extract(emptyList(), summary(w3_email, provider = null)).single()

        val bucket = w3_bucket(expiry)
        val idKey = "codex/${UUID.nameUUIDFromBytes(rawId.toByteArray())}/$bucket"
        val emailHash = UUID.nameUUIDFromBytes(w3_email.toByteArray())
        assertEquals(setOf(idKey), byId.map { it.targetKey }.toSet())
        assertEquals(setOf("codex/$emailHash/$bucket"), byEmail.map { it.targetKey }.toSet())
        assertEquals("unknown/$emailHash/$bucket", unknown.targetKey)
        assertNotEquals(idKey, byEmail.first().targetKey)

        val secrets = listOf(
            rawId, "acct-raw", w3_email, "secret.user", "canary99", "corp-internal", "example.org", w3_creditLabel,
        )
        for (target in byId + byEmail + unknown) {
            val key = target.targetKey
            assertTrue(key, w3_keyShape.matches(key))
            assertEquals(3, UUID.fromString(key.split('/')[1]).version())
            val plan = w3_plan(listOf(target))
            assertEquals(8, plan.size)
            for (text in listOf(key) + w3_ids(plan) + plan.map { it.toString() }) w3_assertNoLeak(key, text, secrets)
        }
    }

    @Test fun privateCopyIsCanaryFreeInEveryBranchWhileTheFullCopyStillShowsThem() {
        val expiry = w3_now + 300 * w3_minute // 14:00 UTC
        val secrets = listOf(
            w3_email, "secret.user", "canary99", "corp-internal", "example.org", w3_nickname, w3_creditLabel,
            w3_skipReason, "87", "42.5", "alice", "corp.io",
        )
        val manual = w3_target("private", expiry).copy(skipReason = w3_skipReason)
        val armed = manual.copy(isAutoRedeemArmed = true)
        val autoFirst = armed.copy(triggerAtMs = expiry - 10 * w3_minute)
        val expiresFirst = armed.copy(triggerAtMs = expiry + 10 * w3_minute)
        for (branch in listOf(autoFirst, expiresFirst, armed, manual)) {
            for (account in listOf(w3_email, w3_nickname)) for (count in listOf(1, 4)) {
                val target = branch.copy(accountLabel = account, creditCount = count)
                for (minutesLeft in listOf(0, 5, 30)) for (korean in listOf(true, false)) {
                    val shownAtMs = target.deadlineAtMs - minutesLeft * w3_minute
                    val (title, body) = w3_copy(target, 30, shownAtMs, korean, privacy = true)
                    w3_assertNoLeak("korean $korean, $minutesLeft left", "$title\n$body", secrets)
                    val credit = (if (korean) "리셋권" else "Banked reset") + if (count > 1) " ×$count" else ""
                    assertEquals("Codex · ••• · $credit", body.lines().first())

                    // The canaries do appear without privacy, so the check above is able to fail.
                    val (fullTitle, fullBody) = w3_copy(target, 30, shownAtMs, korean)
                    assertEquals(title, fullTitle)
                    assertEquals(fullBody.lines().subList(1, 3), body.lines().drop(1))
                    assertTrue(fullBody.startsWith("Codex · $account · $w3_creditLabel"))
                    assertEquals(branch != expiresFirst, fullBody.contains(w3_skipReason))
                }
            }
        }
    }

    @Test fun blankLabelsLeaveNoPlaceholderBehind() {
        val target = w3_target("blank", w3_now + 300 * w3_minute)
            .copy(accountLabel = " \t", creditLabel = "  ", skipReason = " ")
        val shownAtMs = w3_now + 270 * w3_minute
        for (privacy in listOf(true, false)) {
            assertEquals(
                "Codex · Banked reset\nExpires 14:00\nOpen your Mac to check or redeem it before it expires.",
                w3_copy(target, 30, shownAtMs, korean = false, privacy = privacy).second,
            )
            assertEquals(
                "Codex · 리셋권\n만료 14:00\nMac을 열어 만료 전에 리셋권을 확인하거나 사용하세요.",
                w3_copy(target, 30, shownAtMs, korean = true, privacy = privacy).second,
            )
        }
    }

    @Test fun fuzz300PrivateLockScreensLeakNoCanaryAndIgnoreEverySecretField() {
        val random = Random(0x562C33L)
        val providers = Provider.values()
        repeat(300) { case ->
            val message = "case $case"
            // Cross every copy branch with both label styles and every kind of ID.
            val branch = case % 4 // 0 auto-redeem first, 1 subscription ends first, 2 armed without a time, 3 not armed
            val email = "secret.user+canary99-$case@corp-internal.example.org"
            val label = if (case / 4 % 2 == 0) email else "$w3_nickname-$case"
            val rawId = when (case / 8 % 3) {
                0 -> " "
                1 -> email
                else -> "acct-raw-$case"
            }
            val creditLabel = "$w3_creditLabel-$case"
            val remaining = "${random.nextInt(101)}%"
            val used = "${random.nextInt(100)}.${random.nextInt(10)}%"
            val skipReason = "$remaining remaining on alice@corp.io — $used used"
            val secrets = listOf(
                email, "secret.user", "canary99", "corp-internal", "example.org", w3_nickname, w3_creditLabel,
                skipReason, remaining, used, "alice", "corp.io", "acct-raw",
            )

            val nowMs = w3_now + random.nextInt(86_400_000)
            val nominalMs = nowMs + (60L + random.nextInt(600)) * w3_minute
            val triggerMs = nominalMs - 10 * w3_minute
            val cutoffMs = if (branch == 1) triggerMs - (1L + random.nextInt(30)) * w3_minute else null
            val grants = List(1 + random.nextInt(3)) { w3_grant("$case-$it", nominalMs, creditLabel, cutoffMs) }
            val account = w3_account(rawId, label, grants, providers[random.nextInt(providers.size)])
            val status = when (branch) {
                0, 1 -> w3_status(account, grants.first(), triggerMs, skipReason)
                2 -> w3_status(account, grants.first(), null, skipReason)
                else -> null
            }
            val target = w3_extract(listOf(account), status, nowMs).single()
            assertEquals(message, grants.size, target.creditCount)
            assertTrue(message, w3_keyShape.matches(target.targetKey))
            w3_assertNoLeak(message, target.targetKey, secrets)

            val lead = 1 + random.nextInt(240)
            for (slot in w3_plan(listOf(target), nowMs, listOf(lead))) {
                w3_assertNoLeak(message, "$slot ${w3_id(slot)}", secrets)
            }
            // Every fifth reminder arrives at or after the deadline, the rest with time left.
            val overdue = case % 5 == 0
            val offsetMs = if (overdue) random.nextInt(60_000) else -1 - random.nextInt(lead * 60_000)
            val shownAtMs = target.deadlineAtMs + offsetMs
            for (korean in listOf(true, false)) {
                val hidden = w3_copy(target, lead, shownAtMs, korean, privacy = true, zone = w3_seoul)
                w3_assertNoLeak(message, "${hidden.first}\n${hidden.second}", secrets)
                val now = if (korean) "지금 확인하세요" else "Check your banked reset now"
                assertEquals(message, overdue, hidden.first.contains(now))
                assertEquals(message, grants.size > 1, hidden.second.contains(" ×${grants.size}"))

                // Replacing every secret changes nothing, so the private copy cannot depend on any of them.
                val stranger =
                    target.copy(targetKey = "other", accountLabel = "x", creditLabel = "", skipReason = null)
                assertEquals(
                    message, w3_copy(stranger, lead, shownAtMs, korean, privacy = true, zone = w3_seoul), hidden,
                )

                // The canaries do appear without privacy, so the checks above are able to fail.
                val full = w3_copy(target, lead, shownAtMs, korean, zone = w3_seoul)
                assertEquals(message, full.first, hidden.first)
                assertTrue(message, full.second.contains(label) && full.second.contains(creditLabel))
                assertEquals(message, branch == 0 || branch == 2, full.second.contains(skipReason))
            }
        }
    }
}
