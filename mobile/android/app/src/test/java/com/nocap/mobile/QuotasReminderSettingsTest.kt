package com.nocap.mobile

import com.nocap.mobile.BankedResetReminderRules.DEFAULT_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.MAX_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.MIN_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.PRESET_LEAD_MINUTES
import com.nocap.mobile.BankedResetReminderRules.encodeLeadMinutesCsv
import com.nocap.mobile.BankedResetReminderRules.formatLeadDuration
import com.nocap.mobile.BankedResetReminderRules.normalizeLeadMinutes
import com.nocap.mobile.BankedResetReminderRules.parseLeadMinutesCsv
import com.nocap.mobile.BankedResetReminderRules.planAlarms
import com.nocap.mobile.ui.MobileAlertSettings
import com.nocap.mobile.ui.QuotasUiState
import com.nocap.mobile.ui.formatReminderLeadMinute
import com.nocap.mobile.ui.formatReminderLeadSummary
import com.nocap.mobile.ui.humanTime
import com.nocap.mobile.ui.humanTimeMillis
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import java.util.TimeZone
import kotlin.random.Random
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val SEED = 0x4E4F434150L

class QuotasReminderSettingsTest {
    private val seoul = ZoneId.of("Asia/Seoul")
    private val now = Instant.parse("2030-01-01T09:00:00Z") // Tuesday, 18:00 in Seoul

    /** Hand-picked edge cases, then random lists mixing presets, duplicates and out-of-range values. */
    private val minuteLists: List<List<Int>> = buildList<List<Int>> {
        add(emptyList())
        add(listOf(0, -5, 1441))
        add(listOf(Int.MIN_VALUE, 1, 1440, Int.MAX_VALUE))
        add(listOf(3, 60, 15, 30, 60, 0, -5, 1441))
        val random = Random(SEED)
        repeat(400) {
            add(List(random.nextInt(24)) {
                when (random.nextInt(6)) {
                    0 -> PRESET_LEAD_MINUTES.random(random)
                    1 -> random.nextInt(-50, 1)
                    2 -> random.nextInt(1441, 5000)
                    3 -> random.nextInt()
                    4 -> random.nextInt(1, 10)
                    else -> random.nextInt(1, 1441)
                }
            })
        }
    }

    private fun withDefaults(locale: Locale, zone: ZoneId = ZoneId.systemDefault(), block: () -> Unit) {
        val savedLocale = Locale.getDefault()
        val savedDisplay = Locale.getDefault(Locale.Category.DISPLAY)
        val savedFormat = Locale.getDefault(Locale.Category.FORMAT)
        val savedZone = TimeZone.getDefault()
        try {
            Locale.setDefault(locale)
            TimeZone.setDefault(TimeZone.getTimeZone(zone))
            block()
        } finally {
            Locale.setDefault(savedLocale)
            Locale.setDefault(Locale.Category.DISPLAY, savedDisplay)
            Locale.setDefault(Locale.Category.FORMAT, savedFormat)
            TimeZone.setDefault(savedZone)
        }
    }

    private fun assertStrictlyDescending(minutes: List<Int>) =
        assertTrue("Not strictly descending: $minutes", minutes.zipWithNext().all { (a, b) -> a > b })

    // The composables and NocapViewModel cannot run on a plain JVM. The helpers below restate their pure
    // logic, so keep them in step with the production code named on each one.

    /** ReminderCustomMinuteInput: the keystroke filter on the text field. */
    private fun typedDigits(typed: String): String = typed.filter { it in '0'..'9' }.take(4)

    /** ReminderCustomMinuteInput: the minutes that enable the Add button, or null. */
    private fun customMinutes(raw: String): Int? =
        raw.toIntOrNull()?.takeIf { it in MIN_LEAD_MINUTES..MAX_LEAD_MINUTES }

    /** BankedResetReminderConfigurator: every chip shown for a selection. */
    private fun chipOptions(selected: List<Int>): List<Int> = normalizeLeadMinutes(PRESET_LEAD_MINUTES + selected)

    /** NocapViewModel.updateMobileAlertPrefs. */
    private fun MobileAlertSettings.updatePrefs(
        notifyDone: Boolean,
        notifyReset: Boolean,
        keepAlive: Boolean,
        notifyBankedReminder: Boolean = notifyBankedResetReminder,
        reminderMinutes: List<Int> = bankedResetReminderMinutes,
    ): MobileAlertSettings {
        val normalized = normalizeLeadMinutes(reminderMinutes)
        val noIntervals = notifyBankedReminder && normalized.isEmpty()
        val effectiveEnabled = notifyBankedReminder && !(noIntervals && notifyBankedResetReminder)
        val effectiveMinutes = if (noIntervals && effectiveEnabled) DEFAULT_LEAD_MINUTES else normalized
        return MobileAlertSettings(
            notifySessionDone = notifyDone,
            notifyQuotaReset = notifyReset,
            backgroundKeepAlive = keepAlive,
            notifyBankedResetReminder = effectiveEnabled,
            bankedResetReminderMinutes = effectiveMinutes,
        )
    }

    /** NocapViewModel.updateBankedResetReminder. */
    private fun MobileAlertSettings.updateReminder(
        enabled: Boolean,
        minutes: List<Int> = bankedResetReminderMinutes,
    ): MobileAlertSettings = updatePrefs(
        notifyDone = notifySessionDone,
        notifyReset = notifyQuotaReset,
        keepAlive = backgroundKeepAlive,
        notifyBankedReminder = enabled,
        reminderMinutes = minutes,
    )

    /** NocapViewModel.resetBankedReminderMinutesToDefault. */
    private fun MobileAlertSettings.resetMinutesToDefault(): MobileAlertSettings =
        updateReminder(enabled = true, minutes = DEFAULT_LEAD_MINUTES)

    /** MobileAlertNotifier.settings: what the CSV preference gives back after an app restart. */
    private fun MobileAlertSettings.afterRestart(): MobileAlertSettings =
        copy(bankedResetReminderMinutes = parseLeadMinutesCsv(encodeLeadMinutesCsv(bankedResetReminderMinutes)))

    /** NocapViewModel: the initial QuotasUiState. */
    private fun uiState(settings: MobileAlertSettings, nextAtMs: Long? = null) = QuotasUiState(
        notifySessionDone = settings.notifySessionDone,
        notifyQuotaReset = settings.notifyQuotaReset,
        backgroundKeepAlive = settings.backgroundKeepAlive,
        notifyBankedResetReminder = settings.notifyBankedResetReminder,
        bankedResetReminderMinutes = settings.bankedResetReminderMinutes,
        nextBankedResetReminderAtMs = nextAtMs,
    )

    private fun assertReminder(enabled: Boolean, minutes: List<Int>, actual: MobileAlertSettings) {
        assertEquals(enabled, actual.notifyBankedResetReminder)
        assertEquals(minutes, actual.bankedResetReminderMinutes)
    }

    // One interval

    @Test fun leadMinuteUsesHourAndMinuteUnitsInBothLanguages() {
        for ((minutes, ko, en) in listOf(
            Triple(1, "1분 전", "1m before"),
            Triple(3, "3분 전", "3m before"),
            Triple(15, "15분 전", "15m before"),
            Triple(30, "30분 전", "30m before"),
            Triple(59, "59분 전", "59m before"),
            Triple(60, "1시간 전", "1h before"),
            Triple(61, "1시간 1분 전", "1h 1m before"),
            Triple(90, "1시간 30분 전", "1h 30m before"),
            Triple(120, "2시간 전", "2h before"),
            Triple(125, "2시간 5분 전", "2h 5m before"),
            Triple(1439, "23시간 59분 전", "23h 59m before"),
            Triple(1440, "24시간 전", "24h before"),
        )) {
            assertEquals(ko, formatReminderLeadMinute(minutes, korean = true))
            assertEquals(en, formatReminderLeadMinute(minutes, korean = false))
        }
    }

    @Test fun nonPositiveLeadMinutesClampToOneMinute() {
        for (minutes in listOf(0, -1, -5, -60, -1440, Int.MIN_VALUE)) {
            assertEquals("1분 전", formatReminderLeadMinute(minutes, korean = true))
            assertEquals("1m before", formatReminderLeadMinute(minutes, korean = false))
        }
    }

    @Test fun chipLabelsAgreeWithNotificationDurationsForEveryValidMinute() {
        for (minutes in MIN_LEAD_MINUTES..MAX_LEAD_MINUTES) {
            for (korean in listOf(true, false)) {
                assertEquals(
                    formatLeadDuration(minutes, korean) + (if (korean) " 전" else " before"),
                    formatReminderLeadMinute(minutes, korean),
                )
            }
        }
    }

    @Test fun leadMinuteFollowsTheDefaultLocaleUnlessTheLanguageIsExplicit() {
        for (locale in listOf(Locale.KOREA, Locale.KOREAN)) {
            withDefaults(locale) {
                assertEquals("1시간 30분 전", formatReminderLeadMinute(90))
                assertEquals("1분 전", formatReminderLeadMinute(0))
                assertEquals("1h 30m before", formatReminderLeadMinute(90, korean = false))
            }
        }
        for (locale in listOf(Locale.US, Locale.JAPAN, Locale.ROOT, Locale.forLanguageTag("ar-EG"))) {
            withDefaults(locale) {
                assertEquals("1h 30m before", formatReminderLeadMinute(90))
                assertEquals("1m before", formatReminderLeadMinute(0))
                assertEquals("1시간 30분 전", formatReminderLeadMinute(90, korean = true))
            }
        }
    }

    // All intervals on one line

    @Test fun summaryIsCompactWhileEveryIntervalIsBelowTwoHours() {
        for ((minutes, ko, en) in listOf(
            Triple(DEFAULT_LEAD_MINUTES, "60·30·15·3분 전", "60·30·15·3m before"),
            Triple(listOf(119, 90, 60, 3), "119·90·60·3분 전", "119·90·60·3m before"),
            Triple(listOf(119), "119분 전", "119m before"),
            Triple(listOf(1), "1분 전", "1m before"),
        )) {
            assertEquals(ko, formatReminderLeadSummary(minutes, korean = true))
            assertEquals(en, formatReminderLeadSummary(minutes, korean = false))
        }
    }

    @Test fun summarySpellsOutEveryDurationOnceAnyIntervalReachesTwoHours() {
        for ((minutes, ko, en) in listOf(
            Triple(listOf(120), "2시간 전", "2h before"),
            Triple(listOf(120, 60, 30, 15, 3), "2시간 · 1시간 · 30분 · 15분 · 3분 전", "2h · 1h · 30m · 15m · 3m before"),
            Triple(listOf(90, 120), "2시간 · 1시간 30분 전", "2h · 1h 30m before"),
            Triple(listOf(1440, 60), "24시간 · 1시간 전", "24h · 1h before"),
        )) {
            assertEquals(ko, formatReminderLeadSummary(minutes, korean = true))
            assertEquals(en, formatReminderLeadSummary(minutes, korean = false))
        }
    }

    @Test fun summarySaysNothingIsSelectedForEmptyAndAllInvalidLists() {
        for (minutes in listOf(emptyList<Int>(), listOf(0, -5, 1441), listOf(Int.MIN_VALUE, Int.MAX_VALUE))) {
            assertEquals("간격 미선택", formatReminderLeadSummary(minutes, korean = true))
            assertEquals("None", formatReminderLeadSummary(minutes, korean = false))
        }
    }

    @Test fun summaryNormalizesItsInputBeforeChoosingAForm() {
        val messy = listOf(3, 60, 15, 30, 60, 0, -5, 1441)
        assertEquals("60·30·15·3분 전", formatReminderLeadSummary(messy, korean = true))
        assertEquals("60·30·15·3m before", formatReminderLeadSummary(messy, korean = false))
        for (minutes in minuteLists) {
            for (korean in listOf(true, false)) {
                assertEquals(
                    formatReminderLeadSummary(normalizeLeadMinutes(minutes), korean),
                    formatReminderLeadSummary(minutes, korean),
                )
            }
        }
    }

    @Test fun summaryFollowsTheDefaultLocaleUnlessTheLanguageIsExplicit() {
        withDefaults(Locale.KOREA) {
            assertEquals("60·30·15·3분 전", formatReminderLeadSummary(DEFAULT_LEAD_MINUTES))
            assertEquals("24시간 · 1시간 전", formatReminderLeadSummary(listOf(1440, 60)))
            assertEquals("간격 미선택", formatReminderLeadSummary(emptyList()))
            assertEquals("None", formatReminderLeadSummary(emptyList(), korean = false))
        }
        withDefaults(Locale.US) {
            assertEquals("60·30·15·3m before", formatReminderLeadSummary(DEFAULT_LEAD_MINUTES))
            assertEquals("24h · 1h before", formatReminderLeadSummary(listOf(1440, 60)))
            assertEquals("None", formatReminderLeadSummary(emptyList()))
            assertEquals("간격 미선택", formatReminderLeadSummary(emptyList(), korean = true))
        }
    }

    // Custom minutes

    @Test fun onlyMinutesFromOneToOneDayAreAccepted() {
        assertEquals(1, MIN_LEAD_MINUTES)
        assertEquals(1440, MAX_LEAD_MINUTES)
        for (accepted in listOf(1, 2, 1439, 1440)) {
            assertEquals(listOf(accepted), normalizeLeadMinutes(listOf(accepted)))
            assertEquals(accepted, customMinutes(accepted.toString()))
        }
        for (rejected in listOf(Int.MIN_VALUE, -5, -1, 0, 1441, Int.MAX_VALUE)) {
            assertTrue(normalizeLeadMinutes(listOf(rejected)).isEmpty())
            assertNull(customMinutes(rejected.toString()))
        }
    }

    @Test fun customInputParsesWholeMinutesInRangeAndRejectsEverythingElse() {
        val cases = listOf<Pair<String, Int?>>(
            "" to null, " " to null, "\t\n" to null, " 90" to null, "90 " to null,
            "abc" to null, "9a" to null, "3.5" to null, "1,440" to null, "-" to null,
            "999999999999" to null, "2147483648" to null, "-5" to null, "0" to null, "000" to null,
            "1" to 1, "007" to 7, "90" to 90, "1440" to 1440, "1441" to null, "9999" to null,
        )
        for ((raw, expected) in cases) {
            assertEquals("Input \"$raw\"", expected, customMinutes(raw))
        }
    }

    @Test fun customFieldKeepsAtMostFourAsciiDigitsBeforeParsing() {
        val cases = listOf<Triple<String, String, Int?>>(
            Triple("", "", null),
            Triple(" 90분 ", "90", 90),
            Triple("-5", "5", 5),
            Triple("abc", "", null),
            Triple("９０", "", null), // Full-width digits
            Triple("0000", "0000", null),
            Triple("14400", "1440", 1440),
            Triple("999999999999", "9999", null),
        )
        for ((typed, kept, minutes) in cases) {
            assertEquals("Typed \"$typed\"", kept, typedDigits(typed))
            assertEquals("Typed \"$typed\"", minutes, customMinutes(typedDigits(typed)))
        }
    }

    @Test fun normalizationIsIdempotentStrictlyDescendingAndKeepsExactlyTheValidMinutes() {
        for (minutes in minuteLists) {
            val normalized = normalizeLeadMinutes(minutes)
            assertEquals(normalized, normalizeLeadMinutes(normalized))
            assertEquals(normalized, normalizeLeadMinutes(minutes.reversed()))
            assertStrictlyDescending(normalized)
            assertTrue("Out of range: $normalized", normalized.all { it in 1..1440 })
            assertEquals(minutes.filter { it in 1..1440 }.toSet(), normalized.toSet())
        }
    }

    @Test fun savedCsvRestoresTheNormalizedMinutes() {
        for (minutes in minuteLists) {
            val csv = encodeLeadMinutesCsv(minutes)
            assertEquals(normalizeLeadMinutes(minutes), parseLeadMinutesCsv(csv))
            assertEquals(csv, encodeLeadMinutesCsv(parseLeadMinutesCsv(csv)))
        }
    }

    @Test fun chipsShowEveryPresetPlusRemovableCustomSelectionsInOrder() {
        for (minutes in minuteLists) {
            val selected = normalizeLeadMinutes(minutes)
            val options = chipOptions(selected)
            assertStrictlyDescending(options)
            assertEquals(PRESET_LEAD_MINUTES.toSet() + selected, options.toSet())

            val custom = options.filter { it !in PRESET_LEAD_MINUTES }
            assertEquals(selected.filter { it !in PRESET_LEAD_MINUTES }, custom)
            assertEquals(PRESET_LEAD_MINUTES, options - custom.toSet())
            for (chip in custom) assertFalse(chip in chipOptions(selected - chip))
        }
        assertEquals(listOf(120, 90, 60, 45, 30, 15, 10, 5, 3, 1), chipOptions(listOf(90, 60, 45)))
        assertEquals(PRESET_LEAD_MINUTES, chipOptions(emptyList()))
    }

    // Reminder on/off and interval transitions

    @Test fun defaultsAreFourOfThePresetsAlreadyInNormalForm() {
        assertEquals(listOf(60, 30, 15, 3), DEFAULT_LEAD_MINUTES)
        assertTrue(PRESET_LEAD_MINUTES.containsAll(DEFAULT_LEAD_MINUTES))
        assertEquals(DEFAULT_LEAD_MINUTES, normalizeLeadMinutes(DEFAULT_LEAD_MINUTES))
        assertEquals(PRESET_LEAD_MINUTES, normalizeLeadMinutes(PRESET_LEAD_MINUTES))
    }

    @Test fun deselectingTheLastChipTurnsRemindersOff() {
        var settings = MobileAlertSettings()
        for (chip in listOf(60, 30, 15)) {
            settings = settings.updateReminder(enabled = true, minutes = settings.bankedResetReminderMinutes - chip)
            assertTrue(settings.notifyBankedResetReminder)
        }
        assertReminder(true, listOf(3), settings)
        for (none in listOf(settings.bankedResetReminderMinutes - 3, listOf(0, 1441))) {
            assertReminder(false, emptyList(), settings.updateReminder(enabled = true, minutes = none))
        }
    }

    @Test fun turningRemindersBackOnWithoutIntervalsRestoresTheDefaults() {
        val off = MobileAlertSettings(notifyBankedResetReminder = false, bankedResetReminderMinutes = emptyList())
        for (settings in listOf(off, off.afterRestart())) {
            assertReminder(true, listOf(60, 30, 15, 3), settings.updateReminder(enabled = true))
            assertReminder(true, listOf(60, 30, 15, 3), settings.updateReminder(enabled = true, minutes = listOf(0, 1441)))
        }
    }

    @Test fun switchingOffAndOnAgainKeepsCustomIntervals() {
        val custom = MobileAlertSettings().updateReminder(enabled = true, minutes = listOf(5, 120, 45, 45, 0))
        assertReminder(true, listOf(120, 45, 5), custom)
        val off = custom.updateReminder(enabled = false)
        assertReminder(false, listOf(120, 45, 5), off)
        assertReminder(true, listOf(120, 45, 5), off.afterRestart().updateReminder(enabled = true))
    }

    @Test fun resetToDefaultWorksFromCustomDisabledAndEmptyStates() {
        val base = MobileAlertSettings(notifySessionDone = false, notifyQuotaReset = false, backgroundKeepAlive = true)
        for (settings in listOf(
            base.copy(bankedResetReminderMinutes = listOf(120, 45, 5)),
            base.copy(notifyBankedResetReminder = false, bankedResetReminderMinutes = listOf(120, 45, 5)),
            base.copy(notifyBankedResetReminder = false, bankedResetReminderMinutes = emptyList()),
            base,
        )) {
            // The other alert preferences must survive the reset.
            assertEquals(
                base.copy(notifyBankedResetReminder = true, bankedResetReminderMinutes = listOf(60, 30, 15, 3)),
                settings.resetMinutesToDefault(),
            )
        }
    }

    @Test fun unrelatedAlertTogglesNeverChangeTheReminder() {
        val off = MobileAlertSettings(notifyBankedResetReminder = false, bankedResetReminderMinutes = emptyList())
        val custom = MobileAlertSettings(bankedResetReminderMinutes = listOf(120, 45, 5))
        val flags = listOf(true, false)
        for (settings in listOf(off, custom)) {
            for (done in flags) for (reset in flags) for (keepAlive in flags) {
                assertEquals(
                    settings.copy(notifySessionDone = done, notifyQuotaReset = reset, backgroundKeepAlive = keepAlive),
                    settings.updatePrefs(done, reset, keepAlive),
                )
            }
        }
    }

    @Test fun noSequenceOfEditsLeavesRemindersOnWithoutAnInterval() {
        val random = Random(SEED)
        var settings = MobileAlertSettings()
        for (minutes in minuteLists) {
            settings = when (random.nextInt(4)) {
                0 -> settings.updateReminder(enabled = false, minutes = minutes)
                1 -> settings.updateReminder(enabled = true)
                2 -> settings.updateReminder(enabled = true, minutes = minutes)
                else -> settings.updatePrefs(random.nextBoolean(), random.nextBoolean(), random.nextBoolean())
            }
            val saved = settings.bankedResetReminderMinutes
            assertEquals(normalizeLeadMinutes(saved), saved)
            assertTrue(saved.isNotEmpty() || !settings.notifyBankedResetReminder)
            assertEquals(settings, settings.afterRestart())
        }
    }

    @Test fun schedulerPlansAlarmsOnlyForTheEffectiveSettings() {
        val nowMs = now.toEpochMilli()
        val target = BankedResetReminderTarget(
            targetKey = "target", providerName = "Codex", accountLabel = "Account", creditLabel = "Weekly boost",
            expiresAtMs = nowMs + Duration.ofHours(3).toMillis(),
        )
        fun leads(settings: MobileAlertSettings) = planAlarms(listOf(target), settings, nowMs).map { it.leadMinutes }

        val custom = MobileAlertSettings().updateReminder(enabled = true, minutes = listOf(45, 120))
        assertEquals(listOf(120, 45), leads(custom))
        val off = custom.updateReminder(enabled = true, minutes = emptyList())
        assertTrue(leads(off).isEmpty())
        assertEquals(listOf(60, 30, 15, 3), leads(off.updateReminder(enabled = true)))
        assertEquals(listOf(60, 30, 15, 3), leads(custom.resetMinutesToDefault()))
    }

    // UI state

    @Test fun uiStateAndSettingsStartWithTheSameReminderDefaults() {
        val settings = MobileAlertSettings()
        assertTrue(settings.notifySessionDone)
        assertTrue(settings.notifyQuotaReset)
        assertFalse(settings.backgroundKeepAlive)
        assertReminder(true, listOf(60, 30, 15, 3), settings)

        // QuotasUiState's own backgroundKeepAlive default differs from the settings default, so that flag
        // is only checked on the state seeded from settings, which is the one the app shows.
        for (ui in listOf(QuotasUiState(), uiState(settings))) {
            assertTrue(ui.notifySessionDone)
            assertTrue(ui.notifyQuotaReset)
            assertTrue(ui.notifyBankedResetReminder)
            assertEquals(listOf(60, 30, 15, 3), ui.bankedResetReminderMinutes)
            assertNull(ui.nextBankedResetReminderAtMs)
        }
        assertFalse(uiState(settings).backgroundKeepAlive)
    }

    @Test fun uiStateCopiesCarryReminderChangesWithoutTouchingOtherFields() {
        val initial = QuotasUiState()
        val nextAt = now.toEpochMilli()

        val custom = initial.copy(bankedResetReminderMinutes = listOf(120, 45, 5), nextBankedResetReminderAtMs = nextAt)
        assertTrue(custom.notifyBankedResetReminder)
        assertEquals(listOf(120, 45, 5), custom.bankedResetReminderMinutes)
        assertEquals(nextAt, custom.nextBankedResetReminderAtMs)
        assertEquals(
            initial,
            custom.copy(bankedResetReminderMinutes = DEFAULT_LEAD_MINUTES, nextBankedResetReminderAtMs = null),
        )

        val disabled = custom.copy(notifyBankedResetReminder = false, nextBankedResetReminderAtMs = null)
        assertFalse(disabled.notifyBankedResetReminder)
        assertEquals(listOf(120, 45, 5), disabled.bankedResetReminderMinutes)
        assertNull(disabled.nextBankedResetReminderAtMs)
    }

    // Next reminder time

    @Test fun missingReminderTimeIsADash() {
        for (locale in listOf(Locale.KOREA, Locale.US)) {
            withDefaults(locale) {
                assertEquals("—", humanTimeMillis(null))
                assertEquals("—", humanTimeMillis(null, now))
            }
        }
    }

    @Test fun reminderTimeUsesEnglishRelativeDaysInTheLocalZone() {
        withDefaults(Locale.US, seoul) {
            for ((offset, expected) in listOf(
                Duration.ofHours(-1) to "Today 5:00 PM",
                Duration.ofHours(3) to "Today 9:00 PM",
                Duration.ofHours(6) to "Tomorrow 12:00 AM",
                Duration.ofDays(2) to "Thu 6:00 PM",
                Duration.ofDays(6) to "Mon 6:00 PM",
                Duration.ofDays(7) to "Jan 8 (Tue) 6:00 PM",
                Duration.ofDays(-1) to "Dec 31 (Mon) 6:00 PM",
            )) {
                val at = now.plus(offset)
                assertEquals(expected, humanTimeMillis(at.toEpochMilli(), now))
                assertEquals(expected, humanTime(at.toString(), now))
            }
        }
    }

    @Test fun reminderTimeUsesKoreanRelativeDaysInTheLocalZone() {
        // The AM/PM text for Korean depends on the JDK's locale data.
        val clock = DateTimeFormatter.ofPattern("a h:mm", Locale.KOREA).withZone(seoul)
        withDefaults(Locale.KOREA, seoul) {
            for ((offset, day) in listOf(
                Duration.ofHours(3) to "오늘",
                Duration.ofHours(6) to "내일",
                Duration.ofDays(2) to "목",
                Duration.ofDays(7) to "1/8(화)",
                Duration.ofDays(-1) to "12/31(월)",
            )) {
                val at = now.plus(offset)
                assertEquals("$day ${clock.format(at)}", humanTimeMillis(at.toEpochMilli(), now))
            }
        }
    }

    @Test fun reminderTimeHandlesEpochBoundariesWithoutThrowing() {
        val far = DateTimeFormatter.ofPattern("MMM d (EEE) h:mm a", Locale.US).withZone(seoul)
        withDefaults(Locale.US, seoul) {
            for (epochMs in listOf(
                Long.MIN_VALUE, -1L, 0L, 1L, 999L, 1_000L, Int.MAX_VALUE * 1_000L,
                253_402_300_799_999L, 253_402_300_800_000L, // Around the end of year 9999
                Long.MAX_VALUE,
            )) {
                assertEquals(far.format(Instant.ofEpochMilli(epochMs)), humanTimeMillis(epochMs, now))
            }
            assertEquals("Jan 1 (Thu) 9:00 AM", humanTimeMillis(0L, now))
            assertTrue(humanTimeMillis(0L).isNotBlank())
        }
    }
}
