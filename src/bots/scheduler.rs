use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

use super::models::{
    ActiveHours, BotRunTrigger, BotRuntimeState, BotSchedule, BotScheduleKind, BotSpec, BotStatus,
    is_within_active_hours, resolve_tz_offset, saturating_add_utc,
};

/// Tokio scheduler polling cadence in seconds.
pub const SCHEDULER_TICK_SECS: u64 = 15;

/// Delays strictly greater than 120 seconds past `next_run_at` are treated as missed runs
/// (e.g., after Mac sleep or app restart) rather than normal 15s tick jitter.
pub const CATCH_UP_THRESHOLD_SECS: i64 = 120;

/// Maximum retry backoff window in minutes (caps both exponential ladder and backward clock skew).
pub const MAX_BACKOFF_MINS: i64 = 60;

/// Post-wake / startup grace window (2 minutes) during which a due `Scheduled` or `CatchUp` run
/// denied solely by `StaleQuota` preserves its due `next_run_at` while background quota sync refreshes.
pub const WAKE_STALE_QUOTA_GRACE_SECS: i64 = 120;

/// Settling time after a quota reset before a held run is retried, so the post-reset sync can land.
pub const DEFERRED_WAKE_BUFFER_SECS: i64 = 15;

/// At most this many held runs are woken in any rolling [`DEFERRED_WAKE_WINDOW`].
pub const MAX_DEFERRED_WAKES_PER_WINDOW: usize = 2;
pub const DEFERRED_WAKE_WINDOW: Duration = Duration::from_secs(10);

/// Rolling-window pacer that keeps a quota reset from releasing every held bot at once.
#[derive(Debug, Default)]
pub(crate) struct WakePacer {
    wakes: VecDeque<Instant>,
}

impl WakePacer {
    /// Claims a wake slot at `at`, or reports how long until one frees up.
    pub(crate) fn try_acquire(&mut self, at: Instant) -> Result<(), Duration> {
        let age = |wake: &Instant| at.saturating_duration_since(*wake);
        while self.wakes.front().is_some_and(|w| age(w) >= DEFERRED_WAKE_WINDOW) {
            self.wakes.pop_front();
        }
        if self.wakes.len() < MAX_DEFERRED_WAKES_PER_WINDOW {
            self.wakes.push_back(at);
            return Ok(());
        }
        Err(self
            .wakes
            .front()
            .map_or(DEFERRED_WAKE_WINDOW, |w| DEFERRED_WAKE_WINDOW - age(w)))
    }
}

/// Inter-tick wall-clock jump (3 minutes, >> 15s cadence) indicating system sleep/wake.
pub const WAKE_GAP_DETECT_SECS: i64 = 180;

/// Maximum calendar lookahead (~8 years + margin) so leap-day schedules (`0 0 29 2 *`)
/// succeed even across non-leap century boundaries (e.g., 2097 -> 2104) while remaining bounded.
const CRON_MAX_SEARCH_DAYS: i64 = 366 * 8 + 2;

/// Maximum calendar day count for each 1-indexed month (allowing Feb 29 for leap years).
const MAX_DAYS_IN_MONTH: [u8; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];

/// Compiled 5-field (`minute hour dom month dow`) cron bitmask schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    /// Allowed minutes (`0..=59` -> bits `0..=59`).
    pub min: u64,
    /// Allowed hours (`0..=23` -> bits `0..=23`).
    pub hour: u32,
    /// Allowed days of month (`1..=31` -> bits `1..=31`).
    pub dom: u32,
    /// Allowed months (`1..=12` -> bits `1..=12`).
    pub month: u16,
    /// Allowed days of week (`0..=6` -> bits `0..=6`, where `0 = Sunday`).
    pub dow: u8,
    /// True when the day-of-month field is bare `*` (POSIX/Vixie DOM/DOW intersection rule).
    pub dom_wildcard: bool,
    /// True when the day-of-week field is bare `*` (POSIX/Vixie DOM/DOW intersection rule).
    pub dow_wildcard: bool,
}

impl CronSchedule {
    /// Checks whether `dt_utc` (truncated to minute precision in `tz`) matches this schedule.
    #[allow(dead_code)]
    #[optimize(speed)]
    pub fn matches(&self, dt_utc: DateTime<Utc>, tz: &str) -> bool {
        let Some(local) = local_time_at(dt_utc, resolve_tz_offset(tz, dt_utc)) else {
            return false;
        };
        self.matches_local(local)
    }

    fn matches_local(&self, local: NaiveDateTime) -> bool {
        let min_ok = (self.min & (1u64 << local.minute())) != 0;
        let hour_ok = (self.hour & (1u32 << local.hour())) != 0;
        let month_ok = (self.month & (1u16 << local.month())) != 0;
        min_ok && hour_ok && month_ok && self.day_matches(local.date())
    }

    #[optimize(speed)]
    fn day_matches(&self, date: NaiveDate) -> bool {
        let dom_ok = (self.dom & (1u32 << date.day())) != 0;
        let dow_idx = date.weekday().num_days_from_sunday();
        let dow_ok = (self.dow & (1u8 << dow_idx)) != 0;
        if !self.dom_wildcard && !self.dow_wildcard {
            // Standard POSIX / Vixie cron union rule when both DOM and DOW are explicitly restricted.
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

#[derive(Clone, Copy)]
enum FieldKind {
    Minute,
    Hour,
    Dom,
    Month,
    Dow,
}

impl FieldKind {
    fn label(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Dom => "day-of-month",
            Self::Month => "month",
            Self::Dow => "day-of-week",
        }
    }

    /// Inclusive `(min, default_wildcard_max, explicit_max)` bounds.
    /// For `Dow`, `*` expands to `0..=6`, while explicit values/upper bounds allow `7` (Sunday).
    fn bounds(self) -> (u8, u8, u8) {
        match self {
            Self::Minute => (0, 59, 59),
            Self::Hour => (0, 23, 23),
            Self::Dom => (1, 31, 31),
            Self::Month => (1, 12, 12),
            Self::Dow => (0, 6, 7),
        }
    }
}

/// Parses a standard 5-field cron expression (`minute hour dom month dow`).
///
/// Supports `*`, `*/n`, `a-b`, `a-b/n`, `a/n`, comma-separated lists `a,b,c`,
/// 3-letter month/weekday aliases (`JAN..DEC`, `SUN..SAT`), and Sunday as `0` or `7`.
#[optimize(speed)]
pub fn parse_cron(expr: &str) -> Result<CronSchedule, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("cron expression cannot be empty".to_owned());
    }

    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "cron expression must have exactly 5 fields (minute hour dom month dow), got {}",
            fields.len()
        ));
    }

    let min = parse_field_u64(fields[0], FieldKind::Minute)?;
    let hour = parse_field_u64(fields[1], FieldKind::Hour)? as u32;
    let dom = parse_field_u64(fields[2], FieldKind::Dom)? as u32;
    let month = parse_field_u64(fields[3], FieldKind::Month)? as u16;
    let dow = parse_field_u64(fields[4], FieldKind::Dow)? as u8;

    let dom_wildcard = fields[2] == "*";
    let dow_wildcard = fields[4] == "*";

    // Reject impossible static month/day combinations (e.g. Feb 30, Feb 31, Apr 31)
    // whenever DOM must match (i.e. DOW is wildcard so POSIX DOM|DOW union cannot rescue it).
    if dow_wildcard && !has_any_valid_month_day(month, dom) {
        return Err("cron schedule matches no valid calendar day (impossible month/day combination)".to_owned());
    }

    Ok(CronSchedule {
        min,
        hour,
        dom,
        month,
        dow,
        dom_wildcard,
        dow_wildcard,
    })
}

fn has_any_valid_month_day(month_mask: u16, dom_mask: u32) -> bool {
    for m in 1u8..=12 {
        if (month_mask & (1u16 << m)) == 0 {
            continue;
        }
        let max_day = MAX_DAYS_IN_MONTH[usize::from(m)];
        for d in 1u8..=max_day {
            if (dom_mask & (1u32 << d)) != 0 {
                return true;
            }
        }
    }
    false
}

#[optimize(speed)]
fn parse_field_u64(raw: &str, kind: FieldKind) -> Result<u64, String> {
    if raw.is_empty() {
        return Err(format!("empty {} field in cron expression", kind.label()));
    }
    let (min_val, wildcard_max, explicit_max) = kind.bounds();
    let is_list = raw.contains(',');
    let mut mask = 0u64;

    for part in raw.split(',') {
        if part.is_empty() {
            return Err(format!(
                "empty list element in {} field '{raw}'",
                kind.label()
            ));
        }

        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                if lhs.is_empty() || rhs.is_empty() || rhs.contains('/') {
                    return Err(format!(
                        "invalid step syntax '{part}' in {} field",
                        kind.label()
                    ));
                }
                let parsed_step: u8 = rhs.parse().map_err(|_| {
                    format!("invalid step value '{rhs}' in {} field", kind.label())
                })?;
                if parsed_step == 0 {
                    return Err(format!(
                        "step value cannot be 0 in {} field '{part}'",
                        kind.label()
                    ));
                }
                (lhs, Some(parsed_step))
            }
            None => (part, None),
        };

        let (start, end) = if range_part == "*" {
            if is_list {
                return Err(format!(
                    "wildcard '*' cannot be combined with a comma list in {} field '{raw}'",
                    kind.label()
                ));
            }
            (min_val, wildcard_max)
        } else if let Some((a_str, b_str)) = range_part.split_once('-') {
            if a_str.is_empty() || b_str.is_empty() || b_str.contains('-') {
                return Err(format!(
                    "invalid range '{range_part}' in {} field",
                    kind.label()
                ));
            }
            let a = parse_atom(a_str, kind, min_val, explicit_max, false)?;
            let b = parse_atom(b_str, kind, min_val, explicit_max, a > 0)?;
            if a > b {
                return Err(format!(
                    "reversed range '{range_part}' ({a} > {b}) in {} field",
                    kind.label()
                ));
            }
            (a, b)
        } else {
            let v = parse_atom(range_part, kind, min_val, explicit_max, false)?;
            if step.is_some() {
                // Standard Vixie `start/step` shorthand expands `start..=wildcard_max` (or `7` if v == 7).
                let upper = wildcard_max.max(v);
                (v, upper)
            } else {
                (v, v)
            }
        };

        let step_val = usize::from(step.unwrap_or(1));
        for v in (start..=end).step_by(step_val) {
            let bit = if matches!(kind, FieldKind::Dow) {
                v % 7
            } else {
                v
            };
            mask |= 1u64 << bit;
        }
    }

    if mask == 0 {
        return Err(format!("{} field '{raw}' produced no allowed values", kind.label()));
    }
    Ok(mask)
}

fn parse_atom(
    token: &str,
    kind: FieldKind,
    min_val: u8,
    max_val: u8,
    allow_sunday_as_seven: bool,
) -> Result<u8, String> {
    if let Some(named) = parse_named_atom(token, kind, allow_sunday_as_seven) {
        return Ok(named);
    }
    let val: u8 = token
        .parse()
        .map_err(|_| format!("invalid value '{token}' in {} field", kind.label()))?;
    if val < min_val || val > max_val {
        return Err(format!(
            "value {val} out of range ({min_val}..={max_val}) in {} field",
            kind.label()
        ));
    }
    Ok(val)
}

fn parse_named_atom(token: &str, kind: FieldKind, allow_sunday_as_seven: bool) -> Option<u8> {
    if token.len() != 3 || !token.is_ascii() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    match kind {
        FieldKind::Month => match lower.as_str() {
            "jan" => Some(1),
            "feb" => Some(2),
            "mar" => Some(3),
            "apr" => Some(4),
            "may" => Some(5),
            "jun" => Some(6),
            "jul" => Some(7),
            "aug" => Some(8),
            "sep" => Some(9),
            "oct" => Some(10),
            "nov" => Some(11),
            "dec" => Some(12),
            _ => None,
        },
        FieldKind::Dow => match lower.as_str() {
            "sun" => Some(if allow_sunday_as_seven { 7 } else { 0 }),
            "mon" => Some(1),
            "tue" => Some(2),
            "wed" => Some(3),
            "thu" => Some(4),
            "fri" => Some(5),
            "sat" => Some(6),
            _ => None,
        },
        _ => None,
    }
}

/// Wall-clock time of `at_utc` in `offset`, or `None` where the offset leaves chrono's range (which
/// is where `naive_local()` panics).
fn local_time_at(at_utc: DateTime<Utc>, offset: chrono::FixedOffset) -> Option<NaiveDateTime> {
    at_utc.naive_utc().checked_add_offset(offset)
}

/// Computes the earliest timestamp strictly after `after_utc` matching `cron` in timezone `tz`.
///
/// Restricted hours use the first occurrence of a repeated minute and run missed gap slots
/// once when the clock jumps forward. Every-hour schedules follow both hours in real time.
/// Calendar jumps that run into either end of chrono's range yield `None`.
#[optimize(speed)]
pub fn next_cron_after(
    cron: &CronSchedule,
    after_utc: DateTime<Utc>,
    tz: &str,
) -> Option<DateTime<Utc>> {
    if cron.min == 0 || cron.hour == 0 || cron.dom == 0 || cron.month == 0 || cron.dow == 0 {
        return None;
    }

    let mut current_utc = next_utc_minute_after(after_utc)?;
    let max_utc = saturating_add_utc(current_utc, chrono::Duration::days(CRON_MAX_SEARCH_DAYS));
    let restricted_hours = cron.hour != (1 << 24) - 1;

    while current_utc <= max_utc {
        let offset = resolve_tz_offset(tz, current_utc);
        let mut local_dt = local_time_at(current_utc, offset)?;
        if restricted_hours
            && let Some(prev) = current_utc.checked_sub_signed(chrono::Duration::minutes(1))
        {
            let before = resolve_tz_offset(tz, prev);
            if before.local_minus_utc() < offset.local_minus_utc() {
                let mut missed = local_time_at(current_utc, before)?;
                while missed < local_dt {
                    if cron.matches_local(missed) {
                        return Some(current_utc);
                    }
                    missed = missed.checked_add_signed(chrono::Duration::minutes(1))?;
                }
            }
        }
        if local_dt.second() != 0 || local_dt.nanosecond() != 0 {
            local_dt = local_dt
                .with_second(0)?
                .with_nanosecond(0)?
                .checked_add_signed(chrono::Duration::minutes(1))?;
        }

        let year = local_dt.year();
        let month = local_dt.month();
        let hour = local_dt.hour();
        let minute = local_dt.minute();

        // 1. Month check: jump directly to 1st of next month if current month is disallowed.
        if (cron.month & (1u16 << month)) == 0 {
            let (next_y, next_m) = if month == 12 {
                (year.checked_add(1)?, 1)
            } else {
                (year, month + 1)
            };
            let next_local = NaiveDate::from_ymd_opt(next_y, next_m, 1)?.and_hms_opt(0, 0, 0)?;
            current_utc = advance_utc_monotonic(current_utc, offset, next_local, tz)?;
            continue;
        }

        // 2. Day check (DOM & DOW): jump to 00:00 of the next matching day this month, or the 1st
        // of next month, so timezone offsets are resolved once per jump rather than per day.
        if !cron.day_matches(local_dt.date()) {
            let mut next_date = local_dt.date().succ_opt()?;
            while next_date.month() == month && !cron.day_matches(next_date) {
                next_date = next_date.succ_opt()?;
            }
            let next_local = next_date.and_hms_opt(0, 0, 0)?;
            current_utc = advance_utc_monotonic(current_utc, offset, next_local, tz)?;
            continue;
        }

        // 3. Hour check: jump to next set hour bit today, or 00:00 tomorrow.
        if (cron.hour & (1u32 << hour)) == 0 {
            let higher_hours = cron.hour & !((1u32 << (hour + 1)) - 1);
            let next_local = if higher_hours != 0 {
                let next_h = higher_hours.trailing_zeros();
                local_dt.date().and_hms_opt(next_h, 0, 0)?
            } else {
                local_dt.date().succ_opt()?.and_hms_opt(0, 0, 0)?
            };
            current_utc = advance_utc_monotonic(current_utc, offset, next_local, tz)?;
            continue;
        }

        // 4. Minute check: jump to next set minute bit in this hour, or next hour / tomorrow.
        if (cron.min & (1u64 << minute)) == 0 {
            let higher_mins = cron.min & !((1u64 << (minute + 1)) - 1);
            let next_local = if higher_mins != 0 {
                let next_min = higher_mins.trailing_zeros();
                local_dt.date().and_hms_opt(hour, next_min, 0)?
            } else if hour < 23 {
                local_dt.date().and_hms_opt(hour + 1, 0, 0)?
            } else {
                local_dt.date().succ_opt()?.and_hms_opt(0, 0, 0)?
            };
            current_utc = advance_utc_monotonic(current_utc, offset, next_local, tz)?;
            continue;
        }

        // Try yesterday's offset even when the search started inside the repeated hour.
        if restricted_hours
            && let Some(yesterday) = current_utc.checked_sub_signed(chrono::Duration::days(1))
        {
            let before = resolve_tz_offset(tz, yesterday);
            if before.local_minus_utc() > offset.local_minus_utc()
                && let Some(first) = before.from_local_datetime(&local_dt).single()
                && resolve_tz_offset(tz, first.with_timezone(&Utc)) == before
            {
                current_utc = current_utc.checked_add_signed(chrono::Duration::minutes(1))?;
                continue;
            }
        }

        let candidate_utc = offset
            .from_local_datetime(&local_dt)
            .single()?
            .with_timezone(&Utc);
        let actual_offset = resolve_tz_offset(tz, candidate_utc);
        if actual_offset == offset && candidate_utc > after_utc {
            return Some(candidate_utc);
        }
        if let Some(adj_fixed) = actual_offset.from_local_datetime(&local_dt).single() {
            let adj_utc = adj_fixed.with_timezone(&Utc);
            if adj_utc > after_utc && resolve_tz_offset(tz, adj_utc) == actual_offset {
                return Some(adj_utc);
            }
        }

        current_utc = current_utc.checked_add_signed(chrono::Duration::minutes(1))?;
    }

    None
}

fn next_utc_minute_after(after_utc: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let ts = after_utc.timestamp();
    let next_min_ts = ts.checked_sub(ts.rem_euclid(60))?.checked_add(60)?;
    DateTime::from_timestamp(next_min_ts, 0)
}

#[optimize(speed)]
fn advance_utc_monotonic(
    current_utc: DateTime<Utc>,
    offset: chrono::FixedOffset,
    next_local: NaiveDateTime,
    tz: &str,
) -> Option<DateTime<Utc>> {
    let approx_utc = offset
        .from_local_datetime(&next_local)
        .single()?
        .with_timezone(&Utc);
    let actual_offset = resolve_tz_offset(tz, approx_utc);
    let next_utc = if actual_offset == offset {
        approx_utc
    } else {
        let adj_utc = actual_offset
            .from_local_datetime(&next_local)
            .single()?
            .with_timezone(&Utc);
        let earlier = approx_utc.min(adj_utc);
        if earlier > current_utc {
            earlier
        } else {
            approx_utc.max(adj_utc)
        }
    };
    if next_utc > current_utc {
        Some(next_utc)
    } else {
        current_utc.checked_add_signed(chrono::Duration::minutes(1))
    }
}

/// Computes the next scheduled execution time strictly after `from_utc` for `schedule`,
/// honoring `timezone` and `active_hours` (if configured).
///
/// Returns `Ok(None)` for `ManualOnly` schedules, if `Cron` + `ActiveHours` have zero overlap, or if
/// the next run would lie past the last timestamp chrono can represent.
pub fn compute_next_run(
    schedule: &BotSchedule,
    from_utc: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    next_run_after(schedule, from_utc)
}

/// Alias for [`compute_next_run`]: computes the earliest scheduled run strictly after `after_utc`.
#[optimize(speed)]
pub fn next_run_after(
    schedule: &BotSchedule,
    after_utc: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, String> {
    let tz = if schedule.timezone.trim().is_empty() {
        "local"
    } else {
        schedule.timezone.trim()
    };
    let active = schedule.active_hours.map(ActiveHours::normalized);

    match &schedule.schedule {
        BotScheduleKind::ManualOnly => Ok(None),
        BotScheduleKind::Interval { every_mins } => {
            if *every_mins == 0 {
                return Err("interval schedule every_mins must be >= 1".to_owned());
            }
            let interval = chrono::Duration::minutes(i64::from(*every_mins));
            let Some(candidate) = after_utc.checked_add_signed(interval) else {
                return Ok(None);
            };
            let Some(ah) = active else {
                return Ok(Some(candidate));
            };
            if is_within_active_hours(Some(&ah), tz, candidate) {
                return Ok(Some(candidate));
            }
            Ok(next_active_window_start_after(candidate, &ah, tz))
        }
        BotScheduleKind::Cron { expr } => {
            let cron = parse_cron(expr)?;
            let Some(ah) = active else {
                return Ok(next_cron_after(&cron, after_utc, tz));
            };

            // Fast O(1) unsatisfiability check: at least one cron hour must overlap active_hours.
            let any_hour_overlap =
                (0u8..24).any(|h| (cron.hour & (1u32 << h)) != 0 && ah.contains_hour(h));
            if !any_hour_overlap {
                return Ok(None);
            }

            let max_utc =
                saturating_add_utc(after_utc, chrono::Duration::days(CRON_MAX_SEARCH_DAYS));
            let mut cursor = after_utc;
            while cursor <= max_utc {
                let Some(candidate) = next_cron_after(&cron, cursor, tz) else {
                    return Ok(None);
                };
                if is_within_active_hours(Some(&ah), tz, candidate) {
                    return Ok(Some(candidate));
                }
                // Jump straight to 1 second before the next active window start so `next_cron_after`
                // lands on `:00` of the active window's opening hour when applicable.
                let Some(window_start) = next_active_window_start_after(candidate, &ah, tz) else {
                    return Ok(None);
                };
                let pre_window = saturating_add_utc(window_start, chrono::Duration::seconds(-1));
                cursor = if pre_window > cursor {
                    pre_window
                } else {
                    candidate
                };
            }
            Ok(None)
        }
    }
}

/// Finds the earliest local hour boundary strictly after `after_utc` where `active` holds.
#[optimize(speed)]
fn next_active_window_start_after(
    after_utc: DateTime<Utc>,
    active: &ActiveHours,
    tz: &str,
) -> Option<DateTime<Utc>> {
    let offset = resolve_tz_offset(tz, after_utc);
    let local_now = local_time_at(after_utc, offset)?;
    let local_hour_floor = local_now
        .date()
        .and_hms_opt(local_now.hour(), 0, 0)?;

    for step_hours in 1i64..=48 {
        let target_local =
            local_hour_floor.checked_add_signed(chrono::Duration::hours(step_hours))?;
        let approx_utc = offset
            .from_local_datetime(&target_local)
            .single()?
            .with_timezone(&Utc);
        let actual_offset = resolve_tz_offset(tz, approx_utc);
        let candidate_utc = if actual_offset == offset {
            approx_utc
        } else {
            actual_offset
                .from_local_datetime(&target_local)
                .single()?
                .with_timezone(&Utc)
        };
        if candidate_utc > after_utc && is_within_active_hours(Some(active), tz, candidate_utc) {
            return Some(candidate_utc);
        }
    }
    None
}

/// Action planned for a single bot during a scheduler tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DueAction {
    /// No runtime state mutation and no run dispatch required.
    NotDue,
    /// Update `rt.next_run_at` only (e.g., initialization, overlap skip, missed-run skip when
    /// `catch_up_missed == false`, or due slot outside `active_hours`).
    AdvanceOnly {
        next_run_at: Option<DateTime<Utc>>,
    },
    /// Persist the advanced `next_run_at` (strictly `> now`) and dispatch at most one run.
    Dispatch {
        trigger: BotRunTrigger,
        next_run_at: Option<DateTime<Utc>>,
    },
}

fn is_bot_currently_running(rt: &BotRuntimeState) -> bool {
    rt.active_run_id.is_some() || rt.status == BotStatus::Running
}

/// Latest `backoff_until` the retry ladder can legitimately produce at `now`.
fn max_backoff_until(now: DateTime<Utc>) -> DateTime<Utc> {
    saturating_add_utc(now, chrono::Duration::minutes(MAX_BACKOFF_MINS))
}

/// Clamps `backoff_until` to `<= now + 60m` so backward clock jumps / NTP steps cannot freeze
/// retry dispatch beyond the maximum backoff ladder window.
pub fn clamp_backoff_until(
    backoff_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    backoff_until.map(|until| until.min(max_backoff_until(now)))
}

fn is_active_unskewed_backoff(backoff_until: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    backoff_until.is_some_and(|until| now < until && until <= max_backoff_until(now))
}

/// Evaluates whether a due bot should fire as `Scheduled` (`delay <= 120s`), collapse a sleep/restart
/// backlog into **at most 1** `CatchUp` run (`delay > 120s && catch_up_missed`), or skip (`None`).
#[optimize(speed)]
pub fn plan_catch_up(
    bot: &BotSpec,
    rt: &BotRuntimeState,
    now: DateTime<Utc>,
) -> Option<BotRunTrigger> {
    if !bot.enabled || matches!(bot.schedule.schedule, BotScheduleKind::ManualOnly) {
        return None;
    }
    if is_bot_currently_running(rt) {
        return None;
    }
    if is_active_unskewed_backoff(rt.backoff_until, now) {
        return None;
    }

    let due_at = rt.next_run_at?;
    if due_at > now {
        return None;
    }

    let tz = if bot.schedule.timezone.trim().is_empty() {
        "local"
    } else {
        bot.schedule.timezone.trim()
    };
    if !is_within_active_hours(bot.schedule.active_hours.as_ref(), tz, now) {
        return None;
    }

    let delay_secs = (now - due_at).num_seconds();
    if delay_secs <= CATCH_UP_THRESHOLD_SECS {
        Some(BotRunTrigger::Scheduled)
    } else if bot.schedule.catch_up_missed {
        Some(BotRunTrigger::CatchUp)
    } else {
        None
    }
}

/// Whether a held run could start at `now`, quota aside. Outside active hours it simply stays held.
pub(crate) fn can_wake_deferred(bot: &BotSpec, rt: &BotRuntimeState, now: DateTime<Utc>) -> bool {
    bot.enabled
        && rt.deferred_until.is_some()
        && !is_bot_currently_running(rt)
        && !is_active_unskewed_backoff(rt.backoff_until, now)
        && is_within_active_hours(
            bot.schedule.active_hours.as_ref(),
            &bot.schedule.timezone,
            now,
        )
}

/// Dispatches a held run as a catch-up, leaving a still-upcoming regular slot untouched.
pub(crate) fn deferred_wake_action(
    bot: &BotSpec,
    rt: &BotRuntimeState,
    now: DateTime<Utc>,
) -> DueAction {
    DueAction::Dispatch {
        trigger: BotRunTrigger::CatchUp,
        next_run_at: rt
            .next_run_at
            .filter(|&next| next > now)
            .or_else(|| compute_next_run(&bot.schedule, now).ok().flatten()),
    }
}

/// Plans the full scheduler state transition for `(bot, rt)` at `now`, ensuring:
/// - Missed multi-hour backlogs collapse into **at most 1** `CatchUp` run with `next_run_at` immediately
///   advanced strictly past `now`.
/// - Overlapping slots while a bot is already running are skipped cleanly without triggering a
///   false post-run catch-up.
/// - Transient-failure backoff (`backoff_until > now`) holds dispatch until the window elapses.
/// - Runs held for a quota reset (`deferred_until`) wake once that time passes, for any schedule kind.
#[optimize(speed)]
pub fn plan_due_action(bot: &BotSpec, rt: &BotRuntimeState, now: DateTime<Utc>) -> DueAction {
    if !bot.enabled {
        return DueAction::NotDue;
    }

    if let Some(def_at) = rt.deferred_until
        && can_wake_deferred(bot, rt, now)
    {
        if def_at <= now {
            return deferred_wake_action(bot, rt, now);
        }
        // Hold for the reset unless a regular slot comes first.
        if rt.next_run_at.is_none_or(|due| due >= def_at) {
            return DueAction::NotDue;
        }
    }

    if matches!(bot.schedule.schedule, BotScheduleKind::ManualOnly) {
        return if rt.next_run_at.is_some() {
            DueAction::AdvanceOnly { next_run_at: None }
        } else {
            DueAction::NotDue
        };
    }

    let Some(due_at) = rt.next_run_at else {
        return match compute_next_run(&bot.schedule, now) {
            Ok(Some(next)) => DueAction::AdvanceOnly {
                next_run_at: Some(next),
            },
            _ => DueAction::NotDue,
        };
    };

    if due_at > now {
        if let Ok(Some(expected)) = compute_next_run(&bot.schedule, now)
            && due_at > expected
        {
            return DueAction::AdvanceOnly {
                next_run_at: Some(expected),
            };
        }
        return DueAction::NotDue;
    }

    // Overlap guard: never queue duplicate runs when the previous run is still active;
    // advance `next_run_at` past `now` so finishing a long run does not fire a bogus CatchUp.
    if is_bot_currently_running(rt) {
        let next_run_at = compute_next_run(&bot.schedule, now).ok().flatten();
        return DueAction::AdvanceOnly { next_run_at };
    }

    // Backoff guard: hold dispatch while a valid (unskewed `<= now + 60m`) transient failure backoff is active.
    if is_active_unskewed_backoff(rt.backoff_until, now) {
        return DueAction::NotDue;
    }

    let next_run_at = compute_next_run(&bot.schedule, now).ok().flatten();
    match plan_catch_up(bot, rt, now) {
        Some(trigger) => DueAction::Dispatch {
            trigger,
            next_run_at,
        },
        None => DueAction::AdvanceOnly { next_run_at },
    }
}

/// Bounded exponential retry backoff ladder on transient failures (`2m, 5m, 15m, 30m, 60m` cap).
pub fn backoff_duration(consecutive_failures: u32) -> chrono::Duration {
    let mins = match consecutive_failures {
        0 => 0,
        1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    };
    chrono::Duration::minutes(mins)
}

/// Executes a single scheduler pass at `now`:
/// 1. Expires stale `Needs You` inbox items (`mgr.expire_needs_you(now)`).
/// 2. Evaluates all bots via [`plan_due_action`], dispatching at most one `Scheduled` or `CatchUp`
///    run per due bot and preserving `next_run_at` on `ConcurrencyLimited` or post-wake `StaleQuota`.
/// 3. Wakes admitted holds before overdue retries, oldest first in each group, at most
///    [`MAX_DEFERRED_WAKES_PER_WINDOW`] per rolling [`DEFERRED_WAKE_WINDOW`].
#[allow(dead_code, reason = "the scheduler loop also needs the throttle delay")]
pub async fn run_tick(mgr: &Arc<crate::bots::BotManager>, now: DateTime<Utc>) {
    let _ = run_tick_at(mgr, now, Instant::now()).await;
}

/// [`run_tick`] with an explicit monotonic time for the wake pacer. Returns how long until the next
/// held run may be woken when some were left waiting.
pub(crate) async fn run_tick_at(
    mgr: &Arc<crate::bots::BotManager>,
    now: DateTime<Utc>,
    mono_now: Instant,
) -> Option<Duration> {
    let in_wake_grace = mgr.note_scheduler_tick(now);
    let _ = mgr.expire_needs_you(now).await;

    let is_deferred_wake = |rt: &BotRuntimeState, action: &DueAction| {
        rt.deferred_until.is_some_and(|at| at <= now) && matches!(action, DueAction::Dispatch { .. })
    };
    let (mut held, regular): (Vec<_>, Vec<_>) = mgr
        .plan_scheduler_tick_at(now)
        .await
        .into_iter()
        .partition(|(_, rt, action, _)| is_deferred_wake(rt, action));

    // Quota may have come back before the held wake time (early sync, banked reset, account switch).
    for (bot, rt) in mgr.deferred_runs_admitted_early(now).await {
        // A regular slot firing this very tick already covers the held run.
        if regular.iter().any(|(b, _, action, _)| {
            b.id == bot.id && matches!(action, DueAction::Dispatch { .. })
        }) {
            continue;
        }
        let action = deferred_wake_action(&bot, &rt, now);
        held.push((bot, rt, action, false));
    }
    // Give already admitted runs the limited wake slots before stale retries.
    held.sort_by_key(|(_, rt, _, _)| {
        (rt.deferred_until.is_some_and(|at| at <= now), rt.deferred_until)
    });

    for planned in regular {
        // A manual run while the bots before it were dispatched may have used up this slot or hold.
        if matches!(planned.2, DueAction::Dispatch { .. })
            && !mgr.get_bot(&planned.0.id).await.is_ok_and(|b| {
                (b.next_run_at, b.deferred_until) == (planned.1.next_run_at, planned.1.deferred_until)
            })
        {
            continue;
        }
        apply_planned_action(mgr, planned, in_wake_grace, now).await;
    }

    for planned in held {
        // A manual run or a cancel since the plan was made already settled this hold.
        let hold = planned.1.deferred_until;
        if !mgr.get_bot(&planned.0.id).await.is_ok_and(|b| b.deferred_until == hold) {
            continue;
        }
        if !mgr.has_free_run_slot() {
            mgr.keep_quota_signal();
            return Some(DEFERRED_WAKE_WINDOW);
        }
        if let Err(wait) = mgr.try_acquire_deferred_wake(mono_now) {
            mgr.keep_quota_signal();
            return Some(wait);
        }
        apply_planned_action(mgr, planned, in_wake_grace, now).await;
    }
    mgr.has_quota_signal().then_some(DEFERRED_WAKE_WINDOW)
}

async fn apply_planned_action(
    mgr: &Arc<crate::bots::BotManager>,
    (bot, mut rt, action, backoff_clamped): (BotSpec, BotRuntimeState, DueAction, bool),
    in_wake_grace: bool,
    now: DateTime<Utc>,
) {
    match action {
        DueAction::NotDue => {
            if backoff_clamped
                && let Err(err) = mgr.apply_scheduler_runtime_at(&bot, rt, now).await
            {
                tracing::warn!(
                    bot_id = %bot.id,
                    error = %err,
                    "failed to persist clamped backoff_until in scheduler tick"
                );
            }
        }
        DueAction::AdvanceOnly { next_run_at } => {
            if rt.next_run_at != next_run_at || backoff_clamped {
                rt.next_run_at = next_run_at;
                if let Err(err) = mgr.apply_scheduler_runtime_at(&bot, rt, now).await {
                    tracing::warn!(
                        bot_id = %bot.id,
                        error = %err,
                        "failed to persist updated next_run_at in scheduler tick"
                    );
                }
            }
        }
        DueAction::Dispatch {
            trigger,
            next_run_at,
        } => {
            if backoff_clamped {
                let _ = mgr.apply_scheduler_runtime_at(&bot, rt.clone(), now).await;
            }
            match mgr
                .dispatch_scheduled_run_at(&bot.id, trigger, next_run_at, in_wake_grace, now)
                .await
            {
                Ok(crate::bots::DispatchRunOutcome::ConcurrencyLimited) => {
                    mgr.keep_quota_signal();
                    // Preserve `rt.next_run_at <= now` so the next tick retries once a slot frees.
                    // When `catch_up_missed == false`, refresh `next_run_at` to `now` so a multi-minute
                    // global concurrency wait (> 120s) is not mistaken for a missed sleep slot and dropped.
                    if !bot.schedule.catch_up_missed
                        && rt.next_run_at.is_some_and(|due| due < now)
                    {
                        rt.next_run_at = Some(now);
                        let _ = mgr.apply_scheduler_runtime_at(&bot, rt, now).await;
                    }
                }
                Ok(crate::bots::DispatchRunOutcome::AlreadyRunning { .. }) => {
                    rt.next_run_at = next_run_at;
                    let _ = mgr.apply_scheduler_runtime_at(&bot, rt, now).await;
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        bot_id = %bot.id,
                        ?trigger,
                        error = %err,
                        "scheduled bot dispatch returned error"
                    );
                }
            }
        }
    }
}

/// Spawns the background 15-second Tokio scheduler loop honoring `mgr.cancel_receiver()`
/// and `MissedTickBehavior::Delay` (preventing post-sleep tick storms).
pub fn spawn_scheduler(mgr: Arc<crate::bots::BotManager>) -> tokio::task::JoinHandle<()> {
    let mut cancel_rx = mgr.cancel_receiver();
    tokio::spawn(async move {
        if *cancel_rx.borrow() {
            return;
        }
        let mut ticker = tokio::time::interval(Duration::from_secs(SCHEDULER_TICK_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let wake = mgr.quota_wake_notifier();
        // Set while the pacer is holding back runs that are otherwise ready to go.
        let mut next_held_wake: Option<tokio::time::Instant> = None;

        loop {
            let held_wake = async {
                match next_held_wake {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    match changed {
                        Ok(()) if *cancel_rx.borrow() => break,
                        Err(_) => break,
                        Ok(()) => continue,
                    }
                }
                _ = wake.notified() => mgr.keep_quota_signal(),
                _ = held_wake => {}
                _ = ticker.tick() => {}
            }
            if *cancel_rx.borrow() {
                break;
            }
            next_held_wake = run_tick_at(&mgr, Utc::now(), Instant::now())
                .await
                .map(|wait| tokio::time::Instant::now() + wait);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
            .single()
            .expect("valid test UTC timestamp")
    }

    fn make_bot(schedule: BotSchedule) -> BotSpec {
        BotSpec {
            id: "bot-test-1".to_owned(),
            name: "Health Check".to_owned(),
            enabled: true,
            cwd: "/tmp".to_owned(),
            prompt: "cargo test".to_owned(),
            schedule,
            ..BotSpec::default()
        }
    }

    #[test]
    fn wake_pacer_admits_two_per_rolling_window() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut pacer = WakePacer::default();
        assert_eq!(pacer.try_acquire(at(0)), Ok(()));
        assert_eq!(pacer.try_acquire(at(4_000)), Ok(()));
        assert_eq!(pacer.try_acquire(at(4_000)), Err(Duration::from_secs(6)));
        assert_eq!(pacer.try_acquire(at(9_999)), Err(Duration::from_millis(1)));
        // Rolling, not fixed: only the first wake has aged out.
        assert_eq!(pacer.try_acquire(at(10_000)), Ok(()));
        assert_eq!(pacer.try_acquire(at(10_000)), Err(Duration::from_secs(4)));
    }

    #[test]
    fn held_runs_wake_once_due_for_every_schedule_kind_and_respect_backoff_and_hours() {
        let now = utc(2026, 12, 20, 10, 0, 20);
        let next = utc(2026, 12, 20, 12, 0, 0);
        let schedule = |schedule, active_hours| BotSchedule {
            schedule,
            active_hours,
            timezone: "UTC".to_owned(),
            catch_up_missed: true,
        };
        let cron = || BotScheduleKind::Cron {
            expr: "0 */2 * * *".to_owned(),
        };
        let held = |until| BotRuntimeState {
            next_run_at: Some(next),
            deferred_until: Some(until),
            ..Default::default()
        };
        let wake = |next_run_at| DueAction::Dispatch {
            trigger: BotRunTrigger::CatchUp,
            next_run_at,
        };

        // The regular slot stays where it is.
        let bot = make_bot(schedule(cron(), None));
        assert_eq!(plan_due_action(&bot, &held(now), now), wake(Some(next)));
        let later = now + chrono::Duration::seconds(1);
        assert_eq!(plan_due_action(&bot, &held(later), now), DueAction::NotDue);

        let manual = make_bot(schedule(BotScheduleKind::ManualOnly, None));
        let mut rt = held(now);
        rt.next_run_at = None;
        assert_eq!(plan_due_action(&manual, &rt, now), wake(None));

        let mut backing_off = held(now);
        backing_off.backoff_until = Some(now + chrono::Duration::minutes(5));
        assert_eq!(plan_due_action(&bot, &backing_off, now), DueAction::NotDue);

        let hours = ActiveHours {
            start_hour: 11,
            end_hour: 20,
        };
        let daytime = make_bot(schedule(cron(), Some(hours)));
        assert_eq!(plan_due_action(&daytime, &held(now), now), DueAction::NotDue);
        let opened = utc(2026, 12, 20, 11, 0, 0);
        assert_eq!(plan_due_action(&daytime, &held(now), opened), wake(Some(next)));

        let mut disabled = bot;
        disabled.enabled = false;
        assert_eq!(plan_due_action(&disabled, &held(now), now), DueAction::NotDue);
    }

    #[test]
    fn cron_wildcard_steps_ranges_lists_and_dow_sunday_aliases() {
        let every_15 = parse_cron("*/15 * * * *").expect("valid */15 cron");
        assert_eq!(
            every_15.min,
            (1u64 << 0) | (1u64 << 15) | (1u64 << 30) | (1u64 << 45)
        );
        assert!(every_15.dom_wildcard);
        assert!(every_15.dow_wildcard);

        let range_step = parse_cron("5-35/10 9,13,18 1,15 1-6/2 1-5").expect("valid complex cron");
        assert_eq!(
            range_step.min,
            (1u64 << 5) | (1u64 << 15) | (1u64 << 25) | (1u64 << 35)
        );
        assert_eq!(
            range_step.hour,
            (1u32 << 9) | (1u32 << 13) | (1u32 << 18)
        );
        assert_eq!(range_step.dom, (1u32 << 1) | (1u32 << 15));
        assert_eq!(range_step.month, (1u16 << 1) | (1u16 << 3) | (1u16 << 5));
        assert_eq!(
            range_step.dow,
            (1u8 << 1) | (1u8 << 2) | (1u8 << 3) | (1u8 << 4) | (1u8 << 5)
        );
        assert!(!range_step.dom_wildcard);
        assert!(!range_step.dow_wildcard);

        // Sunday accepted as both 0 and 7, and in ranges like 5-7 (Fri..Sun) or MON-SUN.
        let sun_zero = parse_cron("0 8 * * 0").expect("dow 0 valid");
        let sun_seven = parse_cron("0 8 * * 7").expect("dow 7 valid");
        let sun_both = parse_cron("0 8 * * 0,7").expect("dow 0,7 valid");
        assert_eq!(sun_zero.dow, 1u8 << 0);
        assert_eq!(sun_seven.dow, 1u8 << 0);
        assert_eq!(sun_both.dow, 1u8 << 0);

        let weekend = parse_cron("0 10 * * 5-7").expect("dow 5-7 valid");
        assert_eq!(weekend.dow, (1u8 << 5) | (1u8 << 6) | (1u8 << 0));

        let named = parse_cron("30 9 1 JAN,APR,JUL,OCT MON-FRI").expect("named month/dow valid");
        assert_eq!(
            named.month,
            (1u16 << 1) | (1u16 << 4) | (1u16 << 7) | (1u16 << 10)
        );
        assert_eq!(
            named.dow,
            (1u8 << 1) | (1u8 << 2) | (1u8 << 3) | (1u8 << 4) | (1u8 << 5)
        );

        let named_wrap = parse_cron("0 12 * * FRI-SUN").expect("FRI-SUN valid");
        assert_eq!(named_wrap.dow, (1u8 << 5) | (1u8 << 6) | (1u8 << 0));
    }

    #[test]
    fn rejects_invalid_cron_expressions() {
        let invalid_cases = [
            "",
            "   ",
            "* * * *",
            "* * * * * *",
            "*/0 * * * *",
            "1-10/0 * * * *",
            "*/ * * * *",
            "/5 * * * *",
            "1/2/3 * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            "30-10 * * * *",
            "* 18-9 * * *",
            "* * * * 6-1",
            "1,,2 * * * *",
            ",5 * * * *",
            "5, * * * *",
            "-5 * * * *",
            "5- * * * *",
            "1-2-3 * * * *",
            "foo * * * *",
            "* * * foo *",
            "* * * * bar",
            // Impossible static month/day combinations when DOW is wildcard:
            "0 0 30 2 *",
            "0 0 31 2 *",
            "0 0 31 4,6,9,11 *",
        ];

        for expr in invalid_cases {
            assert!(
                parse_cron(expr).is_err(),
                "expected invalid cron '{expr}' to be rejected"
            );
        }
    }

    #[test]
    fn next_cron_strictly_advances_and_handles_leap_years_and_year_rollover() {
        let every_min = parse_cron("* * * * *").unwrap();
        // Exact minute boundary must advance to next minute (never return `after_utc` itself).
        assert_eq!(
            next_cron_after(&every_min, utc(2026, 12, 20, 12, 0, 0), "utc"),
            Some(utc(2026, 12, 20, 12, 1, 0))
        );
        // Mid-minute advances to the upcoming minute boundary.
        assert_eq!(
            next_cron_after(&every_min, utc(2026, 12, 20, 12, 0, 45), "utc"),
            Some(utc(2026, 12, 20, 12, 1, 0))
        );

        // Year rollover: Dec 31 23:55 -> Jan 1 00:00 next year.
        let midnight = parse_cron("0 0 * * *").unwrap();
        assert_eq!(
            next_cron_after(&midnight, utc(2026, 12, 31, 23, 30, 0), "utc"),
            Some(utc(2027, 1, 1, 0, 0, 0))
        );

        // Leap day: Feb 29 jumps from 2025 -> 2028, and across non-leap century 2097 -> 2104!
        let leap_day = parse_cron("30 6 29 2 *").unwrap();
        assert_eq!(
            next_cron_after(&leap_day, utc(2025, 3, 1, 0, 0, 0), "utc"),
            Some(utc(2028, 2, 29, 6, 30, 0))
        );
        assert_eq!(
            next_cron_after(&leap_day, utc(2096, 3, 1, 0, 0, 0), "utc"),
            Some(utc(2104, 2, 29, 6, 30, 0))
        );

        // POSIX union when both DOM and DOW are restricted: 15th of month OR Monday (dow=1).
        // 2026-12-20 is Sunday -> next Monday is 2026-12-21, before the 15th of Jan.
        let dom_or_dow = parse_cron("0 9 15 * 1").unwrap();
        assert_eq!(
            next_cron_after(&dom_or_dow, utc(2026, 12, 20, 10, 0, 0), "utc"),
            Some(utc(2026, 12, 21, 9, 0, 0))
        );
    }

    #[test]
    fn timezone_and_active_hours_including_wraparound_and_dst() {
        // 09:00 KST (Asia/Seoul, UTC+9) == 00:00 UTC.
        let kst_sched = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 9 * * *".to_owned(),
            },
            active_hours: None,
            timezone: "Asia/Seoul".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&kst_sched, utc(2026, 12, 20, 0, 0, 0)).unwrap(),
            Some(utc(2026, 12, 21, 0, 0, 0))
        );

        // Half-hour offset (+05:30): 09:00 local == 03:30 UTC.
        let ist_sched = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 9 * * *".to_owned(),
            },
            active_hours: None,
            timezone: "+05:30".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&ist_sched, utc(2026, 12, 20, 3, 0, 0)).unwrap(),
            Some(utc(2026, 12, 20, 3, 30, 0))
        );

        // US DST spring-forward & fall-back in America/New_York:
        // 2026-03-07 (EST, UTC-5) 09:00 local == 14:00 UTC -> 2026-03-08 (EDT, UTC-4) 09:00 local == 13:00 UTC;
        // 2026-10-31 (EDT, UTC-4) 09:00 local == 13:00 UTC -> 2026-11-01 (EST, UTC-5) 09:00 local == 14:00 UTC.
        let ny_sched = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 9 * * *".to_owned(),
            },
            active_hours: None,
            timezone: "America/New_York".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&ny_sched, utc(2026, 3, 7, 14, 0, 0)).unwrap(),
            Some(utc(2026, 3, 8, 13, 0, 0))
        );
        assert_eq!(
            compute_next_run(&ny_sched, utc(2026, 10, 31, 13, 0, 0)).unwrap(),
            Some(utc(2026, 11, 1, 14, 0, 0))
        );

        let ny_next = |expr, after| {
            next_cron_after(&parse_cron(expr).unwrap(), after, &ny_sched.timezone)
        };
        assert_eq!(
            ny_next("30 1 * * *", utc(2026, 11, 1, 5, 30, 0)),
            Some(utc(2026, 11, 2, 6, 30, 0))
        );
        assert_eq!(
            ny_next("30 2 * * *", utc(2026, 3, 7, 7, 30, 0)),
            Some(utc(2026, 3, 8, 7, 0, 0))
        );
        assert_eq!(
            ny_next("30 2 * * *", utc(2026, 3, 8, 7, 0, 0)),
            Some(utc(2026, 3, 9, 6, 30, 0))
        );
        assert_eq!(
            ny_next("0 * * * *", utc(2026, 11, 1, 5, 0, 0)),
            Some(utc(2026, 11, 1, 6, 0, 0))
        );

        // Daytime active hours [9, 18) in UTC: hourly cron at 17:30 skips 18:00..08:00 -> 09:00 tomorrow.
        let daytime_cron = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 * * * *".to_owned(),
            },
            active_hours: Some(ActiveHours {
                start_hour: 9,
                end_hour: 18,
            }),
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&daytime_cron, utc(2026, 12, 20, 17, 30, 0)).unwrap(),
            Some(utc(2026, 12, 21, 9, 0, 0))
        );

        // Daily interval (1440m) outside active hours snaps to upcoming 09:00 instead of looping forever at 20:10.
        let daily_interval = BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 1440 },
            active_hours: Some(ActiveHours {
                start_hour: 9,
                end_hour: 18,
            }),
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&daily_interval, utc(2026, 12, 20, 20, 10, 0)).unwrap(),
            Some(utc(2026, 12, 22, 9, 0, 0))
        );

        // Wrap-around active hours [22, 6) (night shift): at 10:00 UTC, 30m interval jumps to 22:00 UTC;
        // at 23:45 UTC, 30m interval lands at 00:15 UTC (still inside [22, 6)).
        let night_interval = BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 30 },
            active_hours: Some(ActiveHours {
                start_hour: 22,
                end_hour: 6,
            }),
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&night_interval, utc(2026, 12, 20, 10, 0, 0)).unwrap(),
            Some(utc(2026, 12, 20, 22, 0, 0))
        );
        assert_eq!(
            compute_next_run(&night_interval, utc(2026, 12, 20, 23, 45, 0)).unwrap(),
            Some(utc(2026, 12, 21, 0, 15, 0))
        );

        // Unsatisfiable Cron (03:00 only) + ActiveHours [9, 18) returns Ok(None) immediately.
        let disjoint = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 3 * * *".to_owned(),
            },
            active_hours: Some(ActiveHours {
                start_hour: 9,
                end_hour: 18,
            }),
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        };
        assert_eq!(
            compute_next_run(&disjoint, utc(2026, 12, 20, 12, 0, 0)).unwrap(),
            None
        );

        // ManualOnly returns Ok(None); Interval { every_mins: 0 } is rejected.
        assert_eq!(
            compute_next_run(&BotSchedule::default(), utc(2026, 12, 20, 12, 0, 0)).unwrap(),
            None
        );
        let zero_interval = BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 0 },
            ..BotSchedule::default()
        };
        assert!(compute_next_run(&zero_interval, utc(2026, 12, 20, 12, 0, 0)).is_err());
    }

    #[test]
    fn one_shot_catch_up_after_multi_hour_sleep_and_skip_when_disabled() {
        let sched = BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "*/15 * * * *".to_owned(),
            },
            active_hours: None,
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        };
        let bot = make_bot(sched);

        // Due at 10:00, normal 15s tick arrives at 10:00:12 (<= 120s) -> Scheduled.
        let mut rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 20, 10, 0, 0)),
            ..BotRuntimeState::default()
        };
        let on_time = utc(2026, 12, 20, 10, 0, 12);
        assert_eq!(plan_catch_up(&bot, &rt, on_time), Some(BotRunTrigger::Scheduled));
        assert_eq!(
            plan_due_action(&bot, &rt, on_time),
            DueAction::Dispatch {
                trigger: BotRunTrigger::Scheduled,
                next_run_at: Some(utc(2026, 12, 20, 10, 15, 0)),
            }
        );

        // Exact 120s boundary is Scheduled; 121s becomes CatchUp.
        assert_eq!(
            plan_catch_up(&bot, &rt, utc(2026, 12, 20, 10, 2, 0)),
            Some(BotRunTrigger::Scheduled)
        );
        assert_eq!(
            plan_catch_up(&bot, &rt, utc(2026, 12, 20, 10, 2, 1)),
            Some(BotRunTrigger::CatchUp)
        );

        // Mac sleeps for 6 hours (24 missed 15-minute slots!) and wakes at 16:07:30:
        // Collapses all 24 missed slots into ONE CatchUp run and immediately jumps next_run_at to 16:15!
        let wake_now = utc(2026, 12, 20, 16, 7, 30);
        let action = plan_due_action(&bot, &rt, wake_now);
        assert_eq!(
            action,
            DueAction::Dispatch {
                trigger: BotRunTrigger::CatchUp,
                next_run_at: Some(utc(2026, 12, 20, 16, 15, 0)),
            }
        );

        // Applying that advanced next_run_at ensures the next 15s tick does NOT fire a 2nd catch-up!
        rt.next_run_at = Some(utc(2026, 12, 20, 16, 15, 0));
        assert_eq!(
            plan_due_action(&bot, &rt, utc(2026, 12, 20, 16, 7, 45)),
            DueAction::NotDue
        );

        // When catch_up_missed == false, waking after 6h sleep dispatches 0 runs and advances next_run_at past now.
        let mut no_catchup_bot = bot.clone();
        no_catchup_bot.schedule.catch_up_missed = false;
        let stale_rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 20, 10, 0, 0)),
            ..BotRuntimeState::default()
        };
        assert_eq!(plan_catch_up(&no_catchup_bot, &stale_rt, wake_now), None);
        assert_eq!(
            plan_due_action(&no_catchup_bot, &stale_rt, wake_now),
            DueAction::AdvanceOnly {
                next_run_at: Some(utc(2026, 12, 20, 16, 15, 0)),
            }
        );
    }

    #[test]
    fn overlap_skipping_and_active_hours_wake_guard() {
        let bot = make_bot(BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 10 },
            active_hours: Some(ActiveHours {
                start_hour: 9,
                end_hour: 18,
            }),
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        });

        let now = utc(2026, 12, 20, 11, 5, 0);

        // Overlap via active_run_id: must skip dispatch and advance next_run_at past `now`.
        let running_rt = BotRuntimeState {
            status: BotStatus::Idle,
            active_run_id: Some("run-123".to_owned()),
            next_run_at: Some(utc(2026, 12, 20, 11, 0, 0)),
            ..BotRuntimeState::default()
        };
        assert_eq!(plan_catch_up(&bot, &running_rt, now), None);
        assert_eq!(
            plan_due_action(&bot, &running_rt, now),
            DueAction::AdvanceOnly {
                next_run_at: Some(utc(2026, 12, 20, 11, 15, 0)),
            }
        );

        // Overlap via status == BotStatus::Running: also skipped cleanly.
        let status_running_rt = BotRuntimeState {
            status: BotStatus::Running,
            active_run_id: None,
            next_run_at: Some(utc(2026, 12, 20, 11, 0, 0)),
            ..BotRuntimeState::default()
        };
        assert_eq!(plan_catch_up(&bot, &status_running_rt, now), None);
        assert_eq!(
            plan_due_action(&bot, &status_running_rt, now),
            DueAction::AdvanceOnly {
                next_run_at: Some(utc(2026, 12, 20, 11, 15, 0)),
            }
        );

        // Waking from sleep at 23:00 (outside active hours [9, 18)): skips firing at night and advances to 09:00!
        let night_wake = utc(2026, 12, 20, 23, 0, 0);
        let missed_day_rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 20, 17, 0, 0)),
            ..BotRuntimeState::default()
        };
        assert_eq!(plan_catch_up(&bot, &missed_day_rt, night_wake), None);
        assert_eq!(
            plan_due_action(&bot, &missed_day_rt, night_wake),
            DueAction::AdvanceOnly {
                next_run_at: Some(utc(2026, 12, 21, 9, 0, 0)),
            }
        );
    }

    #[test]
    fn backoff_ladder_cap_and_backoff_gate_in_planner() {
        assert_eq!(backoff_duration(0), chrono::Duration::minutes(0));
        assert_eq!(backoff_duration(1), chrono::Duration::minutes(2));
        assert_eq!(backoff_duration(2), chrono::Duration::minutes(5));
        assert_eq!(backoff_duration(3), chrono::Duration::minutes(15));
        assert_eq!(backoff_duration(4), chrono::Duration::minutes(30));
        assert_eq!(backoff_duration(5), chrono::Duration::minutes(60));
        assert_eq!(backoff_duration(6), chrono::Duration::minutes(60));
        assert_eq!(backoff_duration(100), chrono::Duration::minutes(60));
        assert_eq!(backoff_duration(u32::MAX), chrono::Duration::minutes(60));

        let bot = make_bot(BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 5 },
            active_hours: None,
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        });
        let backoff_until = utc(2026, 12, 20, 12, 15, 0);
        let rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 20, 12, 5, 0)),
            consecutive_failures: 3,
            backoff_until: Some(backoff_until),
            ..BotRuntimeState::default()
        };

        // Before backoff_until: held in backoff (NotDue / None).
        let during_backoff = utc(2026, 12, 20, 12, 10, 0);
        assert_eq!(plan_catch_up(&bot, &rt, during_backoff), None);
        assert_eq!(plan_due_action(&bot, &rt, during_backoff), DueAction::NotDue);

        // At/after backoff_until: eligible to run again and advances next_run_at past `now`.
        assert_eq!(
            plan_due_action(&bot, &rt, backoff_until),
            DueAction::Dispatch {
                trigger: BotRunTrigger::CatchUp,
                next_run_at: Some(utc(2026, 12, 20, 12, 20, 0)),
            }
        );
    }

    #[test]
    fn cron_rejects_wildcards_inside_comma_lists_and_sets_exact_dom_dow_wildcard_flags() {
        for bad in [
            "0 9 30 2 *,1",
            "0 9 30 2 1,*",
            "0 9 1,* * *",
            "0 9 *,1 * *",
            "*/5,10 * * * *",
            "10,*/5 * * * *",
        ] {
            assert!(
                parse_cron(bad).is_err(),
                "expected list-wildcard cron '{bad}' to be rejected"
            );
        }

        // `*/2` is a step restriction, not bare `*` wildcard
        let stepped_dom = parse_cron("0 9 */2 * 1").expect("valid stepped dom + dow");
        assert!(!stepped_dom.dom_wildcard);
        assert!(!stepped_dom.dow_wildcard);

        let bare_wild = parse_cron("0 9 * * *").expect("valid bare wildcard");
        assert!(bare_wild.dom_wildcard);
        assert!(bare_wild.dow_wildcard);
    }

    #[test]
    fn heals_backward_clock_skew_on_next_run_at_and_clamps_backoff_until_to_60m() {
        let bot = make_bot(BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 * * * *".to_owned(),
            },
            active_hours: None,
            timezone: "utc".to_owned(),
            catch_up_missed: true,
        });

        let real_now = utc(2026, 12, 20, 10, 15, 0);
        // Simulate persisted runtime written when clock was +5 days ahead
        let skewed_rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 25, 11, 0, 0)),
            backoff_until: Some(utc(2026, 12, 25, 10, 30, 0)),
            ..BotRuntimeState::default()
        };

        // `due_at > expected` heals immediately via AdvanceOnly to `2026-12-20T11:00:00Z`
        assert_eq!(
            plan_due_action(&bot, &skewed_rt, real_now),
            DueAction::AdvanceOnly {
                next_run_at: Some(utc(2026, 12, 20, 11, 0, 0)),
            }
        );

        // Clamped backoff never exceeds `real_now + 60m`
        let clamped = clamp_backoff_until(skewed_rt.backoff_until, real_now);
        assert_eq!(clamped, Some(utc(2026, 12, 20, 11, 15, 0)));

        // Once 60m elapses (at 11:15:00Z, NOT 5 days later!), the bot is no longer held by skewed backoff
        let due_rt = BotRuntimeState {
            next_run_at: Some(utc(2026, 12, 20, 11, 0, 0)),
            backoff_until: skewed_rt.backoff_until,
            ..BotRuntimeState::default()
        };
        let after_60m = utc(2026, 12, 20, 11, 15, 0);
        assert_eq!(
            plan_due_action(&bot, &due_rt, after_60m),
            DueAction::Dispatch {
                trigger: BotRunTrigger::CatchUp,
                next_run_at: Some(utc(2026, 12, 20, 12, 0, 0)),
            }
        );
    }

    #[test]
    fn planner_survives_clocks_at_both_ends_of_chronos_range() {
        let hour = chrono::Duration::hours(1);
        let (first, last) = (DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC);
        let clocks = [first, first + hour, last - hour, last];
        let cron = |expr: &str| BotScheduleKind::Cron {
            expr: expr.to_owned(),
        };
        let kinds = [
            BotScheduleKind::ManualOnly,
            BotScheduleKind::Interval { every_mins: 1 },
            BotScheduleKind::Interval {
                every_mins: u32::MAX,
            },
            cron("* * * * *"),
            cron("30 2 29 2 *"),
        ];
        let active_hours = [
            None,
            Some(ActiveHours {
                start_hour: 9,
                end_hour: 17,
            }),
            Some(ActiveHours {
                start_hour: 22,
                end_hour: 6,
            }),
        ];
        for timezone in ["local", "UTC", "+14:00", "-12:00", "America/New_York", "Asia/Seoul"] {
            for (kind, active_hours) in kinds.iter().flat_map(|k| active_hours.map(|a| (k, a))) {
                let bot = make_bot(BotSchedule {
                    schedule: kind.clone(),
                    active_hours,
                    timezone: timezone.to_owned(),
                    catch_up_missed: true,
                });
                for now in clocks {
                    let next = compute_next_run(&bot.schedule, now).expect("valid schedule");
                    assert!(
                        next.is_none_or(|at| at > now),
                        "{:?} at {now}: {next:?}",
                        bot.schedule
                    );
                    for stored in clocks {
                        for held in [None, Some(stored)] {
                            let rt = BotRuntimeState {
                                next_run_at: Some(stored),
                                backoff_until: Some(stored),
                                deferred_until: held,
                                ..BotRuntimeState::default()
                            };
                            if let DueAction::Dispatch { next_run_at, .. } =
                                plan_due_action(&bot, &rt, now)
                            {
                                assert!(next_run_at.is_none_or(|at| at > now));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dates_past_chronos_range_mean_no_run_rather_than_a_panic() {
        let last = DateTime::<Utc>::MAX_UTC;
        let minute = chrono::Duration::minutes(1);
        let every = |every_mins| BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins },
            timezone: "UTC".to_owned(),
            ..BotSchedule::default()
        };
        assert_eq!(compute_next_run(&every(1), last), Ok(None));
        assert_eq!(compute_next_run(&every(u32::MAX), last - minute), Ok(None));
        let now = utc(2026, 12, 20, 10, 0, 0);
        assert_eq!(
            compute_next_run(&every(u32::MAX), now),
            Ok(Some(now + chrono::Duration::minutes(i64::from(u32::MAX))))
        );

        // Where the local clock has already run past the last representable day, nothing matches.
        let always = parse_cron("* * * * *").expect("valid cron");
        assert!(always.matches(last, "UTC"));
        assert!(!always.matches(last, "+14:00"));
        assert_eq!(next_cron_after(&always, last, "UTC"), None);

        assert_eq!(clamp_backoff_until(Some(last), last), Some(last));
        assert!(is_active_unskewed_backoff(Some(last), last - minute));
        assert!(!is_active_unskewed_backoff(Some(last), last));
    }
}
