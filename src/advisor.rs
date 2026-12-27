use crate::models::*;
use crate::providers::claude::{ActiveLocalIdentity, matches_active_local_identity};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const KRW_PER_USD: f64 = 1450.0;
const WEEKDAYS_KO: [&str; 7] = ["월", "화", "수", "목", "금", "토", "일"];

macro_rules! lfmt {
    ($ko:expr, ($($k:tt)*), ($($e:tt)*)) => { if $ko { format!($($k)*) } else { format!($($e)*) } };
}
macro_rules! lpair {
    ($ko:expr, ($($kh:tt)*), ($($kt:tt)*), ($($eh:tt)*), ($($et:tt)*)) => {
        if $ko { (format!($($kh)*), format!($($kt)*)) } else { (format!($($eh)*), format!($($et)*)) }
    };
}

fn host_iana_tz() -> Option<&'static str> {
    static HOST_TZ: OnceLock<Option<String>> = OnceLock::new();
    HOST_TZ.get_or_init(crate::perks::detect_host_iana_tz).as_deref()
}

fn local_tz_short_cow(offset_secs: i32) -> Cow<'static, str> {
    if let Some(iana) = host_iana_tz() {
        let abbr = match iana {
            "Asia/Seoul" => Some("KST"),
            "Asia/Tokyo" => Some("JST"),
            "Asia/Shanghai" | "Asia/Chongqing" | "Asia/Harbin" | "Asia/Taipei" => Some("CST"),
            "Asia/Hong_Kong" => Some("HKT"),
            "Asia/Singapore" => Some("SGT"),
            "Asia/Bangkok" | "Asia/Ho_Chi_Minh" => Some("ICT"),
            "Asia/Jakarta" => Some("WIB"),
            "Asia/Kolkata" | "Asia/Calcutta" => Some("IST"),
            "Asia/Manila" => Some("PHT"),
            "Asia/Dubai" => Some("GST"),
            "America/Los_Angeles" | "US/Pacific" => Some(if offset_secs == -7 * 3600 { "PDT" } else { "PST" }),
            "America/Denver" | "US/Mountain" => Some(if offset_secs == -6 * 3600 { "MDT" } else { "MST" }),
            "America/Chicago" | "US/Central" => Some(if offset_secs == -5 * 3600 { "CDT" } else { "CST" }),
            "America/New_York" | "US/Eastern" => Some(if offset_secs == -4 * 3600 { "EDT" } else { "EST" }),
            "Europe/London" => Some(if offset_secs == 3600 { "BST" } else { "GMT" }),
            "Europe/Paris" | "Europe/Berlin" | "Europe/Amsterdam" | "Europe/Madrid" => Some(if offset_secs == 2 * 3600 { "CEST" } else { "CET" }),
            "UTC" | "Etc/UTC" | "GMT" => Some("UTC"),
            _ => None,
        };
        if let Some(code) = abbr { return Cow::Borrowed(code); }
    }
    let (sign, abs) = (if offset_secs >= 0 { '+' } else { '-' }, offset_secs.abs());
    Cow::Owned(format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60))
}

pub fn local_tz_short() -> String { local_tz_short_for_offset(Local::now().offset().local_minus_utc()) }
pub fn local_tz_short_for_offset(offset_secs: i32) -> String { local_tz_short_cow(offset_secs).into_owned() }

pub fn format_local_reset_ko_en(dt: DateTime<Utc>, ko: bool) -> String {
    let local = dt.with_timezone(&Local);
    let tz = local_tz_short_cow(local.offset().local_minus_utc());
    if ko {
        let wd = WEEKDAYS_KO[local.weekday().num_days_from_monday() as usize];
        format!("{}. {}. ({wd}) {} {tz}", local.month(), local.day(), local.format("%H:%M"))
    } else {
        format!("{} {tz}", local.format("%a, %b %-d %H:%M"))
    }
}

#[inline] fn round1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }
#[inline] fn loc<'a>(ko: bool, k: &'a str, e: &'a str) -> &'a str { if ko { k } else { e } }
#[inline] fn effective_banked_expiry(b: &BankedResetCredit) -> Option<DateTime<Utc>> { b.effective_expires_at.or(b.expires_at) }
#[inline] fn hours_until(at: DateTime<Utc>, now: DateTime<Utc>) -> f64 { (at - now).as_seconds_f64() / 3600.0 }
#[inline] fn timeline_days(at: DateTime<Utc>, now: DateTime<Utc>) -> Option<f64> {
    let d = hours_until(at, now) / 24.0;
    (0.0..=35.0).contains(&d).then_some(d)
}
#[inline]
#[optimize(speed)]
pub(crate) fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    n.is_empty() || haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn compute_next_renewal(billing: &BillingInfo, today: NaiveDate) -> (Option<NaiveDate>, Option<i64>) {
    if let Some(date) = billing.stored_renewal_date() {
        let days = (date - today).num_days();
        if days >= 0 || !billing.auto_renew { return (Some(date), Some(days)); }
    }
    let next = billing.next_renewal_from_day(today);
    (next, next.map(|d| (d - today).num_days()))
}

fn local_end_of_day_utc_date(date: NaiveDate) -> Option<DateTime<Utc>> {
    static EOD_CACHE: OnceLock<Mutex<HashMap<NaiveDate, Option<DateTime<Utc>>>>> = OnceLock::new();
    let cache = EOD_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(64)));
    if let Ok(guard) = cache.lock() && let Some(&cached) = guard.get(&date) { return cached; }
    let computed = date.and_hms_opt(23, 59, 0)?.and_local_timezone(Local).earliest()
        .map(|l| l.with_timezone(&Utc))
        .or_else(|| Some(date.and_hms_opt(12, 0, 0)?.and_utc()));
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 256 { guard.clear(); }
        guard.insert(date, computed);
    }
    computed
}

fn local_end_of_day_utc(iso: &str) -> Option<DateTime<Utc>> {
    NaiveDate::parse_from_str(iso.trim(), "%Y-%m-%d").ok().and_then(local_end_of_day_utc_date)
}

pub(crate) fn subscription_end_at(billing: &BillingInfo, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if billing.auto_renew { return None; }
    compute_next_renewal(billing, now.with_timezone(&Local).date_naive()).0.and_then(local_end_of_day_utc_date)
}

// Manual credits can have a previous dashboard's cutoff saved with them. Recompute from billing.
pub(crate) fn banked_deadline(acc: &AccountRecord, credit: &BankedResetCredit, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if acc.provider == ProviderKind::Claude {
        return credit.expires_at.into_iter().chain(subscription_end_at(&acc.billing, now)).min();
    }
    credit.expires_at
}

// Cancellation can shorten the usable window, but never authorizes spending a credit earlier.
pub(crate) fn banked_auto_trigger(credit: &BankedResetCredit, lead: u32, deadline: DateTime<Utc>) -> Option<DateTime<Utc>> {
    credit.expires_at?.checked_sub_signed(chrono::Duration::minutes(i64::from(lead))).filter(|t| *t < deadline)
}

fn timeline_event(id: String, kind: &str, at: DateTime<Utc>, days: f64) -> TimelineEvent {
    TimelineEvent {
        id, kind: kind.into(), at, days_from_now: round1(days),
        provider: None, account_id: None, account_label: String::new(),
        title: String::new(), detail: String::new(), urgent: false,
        nominal_at: None, value_usd: None, tokens: None,
        remaining_percent: None, policy_tag: None, policy_note: None,
    }
}

fn dashboard_windows<'a>(provider: ProviderKind, windows: &'a [QuotaWindow], store: &PersistedStore, now: DateTime<Utc>) -> (Option<&'a QuotaWindow>, Option<&'a QuotaWindow>) {
    if provider == ProviderKind::Antigravity && store.auto_failover_enabled(provider) {
        crate::routing::antigravity_windows(windows, store.auto_failover.threshold_percent, now)
    } else { find_primary_windows_at(provider, windows, now) }
}

/// Picks (session, weekly) from one pool. Antigravity's Gemini and Claude pools are independent, so the first
/// one with quota left wins. Per-model buckets have no window length and stand in for a missing session limit.
#[optimize(speed)]
fn find_primary_windows_at(provider: ProviderKind, windows: &[QuotaWindow], now: DateTime<Utc>) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let (mut first_s, mut first_wk) = (None, None);
    let mut families = [(None, None, None); 2];
    for w in windows {
        if contains_ascii_icase(&w.label, "extra usage") { continue; }
        if is_primary_5h_window(w) { first_s.get_or_insert(w); }
        else if is_aggregate_weekly_window(w) { first_wk.get_or_insert(w); }

        if provider != ProviderKind::Antigravity { continue; }
        let Some(family) = ag_pool(w) else { continue };
        let (session, weekly, bucket) = &mut families[usize::from(family == "Claude")];
        let slot = if has_5h_shape(w) { session }
            else if has_weekly_shape(w) { weekly }
            else if w.window_seconds.is_none() { bucket }
            else { continue };
        // Multiple model buckets in one family share the tightest known constraint.
        if slot.is_none_or(|old: &QuotaWindow| w.effective_remaining_pct_at(now).is_some_and(|p| {
            old.effective_remaining_pct_at(now).is_none_or(|old_pct| p < old_pct)
        })) {
            *slot = Some(w);
        }
    }
    families.into_iter()
        .map(|(s, wk, bucket)| (s.or(bucket), wk))
        .filter(|(s, wk)| s.is_some() || wk.is_some())
        .min_by_key(|&(s, wk)| {
            let mut rank = 1; // Unknown. Stable ties prefer Gemini.
            for pct in [s, wk].into_iter().flatten().filter_map(|w| w.effective_remaining_pct_at(now)) {
                if pct <= 1.0 { return 2; }
                rank = 0;
            }
            rank
        })
        .unwrap_or((first_s, first_wk))
}

pub(crate) const AUTO_REDEEM_MIN_USED_PERCENT: f64 = 1.0;
const CLAUDE_CLEAR_KEYS: &[&str] = &["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet", "seven_day_overage_included", "seven_day_cowork", "seven_day_oauth_apps"];

fn window_used_percent(w: &QuotaWindow) -> Option<f64> { w.used_percent.or_else(|| w.remaining_percent.map(|r| (100.0 - r).clamp(0.0, 100.0))).map(|u| u.clamp(0.0, 100.0)) }
pub(crate) fn is_non_resettable_overage_window(w: &QuotaWindow) -> bool { w.id.eq_ignore_ascii_case("claude-extra-usage") || w.label.to_ascii_lowercase().contains("extra usage") }

fn window_matches_claude_clear_key(w: &QuotaWindow, clear_key: &str) -> bool {
    if is_non_resettable_overage_window(w) { return false; }
    let (id, label) = (w.id.to_ascii_lowercase(), w.label.to_ascii_lowercase());
    match clear_key {
        "five_hour" => id == "five_hour" || is_primary_5h_window(w),
        "seven_day" => id == "seven_day" || is_aggregate_weekly_window(w),
        "seven_day_opus" => id == "seven_day_opus" || id.contains("opus") || label.contains("opus"),
        "seven_day_sonnet" => id == "seven_day_sonnet" || id.contains("sonnet") || label.contains("sonnet"),
        "seven_day_overage_included" => id.contains("fable") || id.contains("overage_included") || label.contains("fable"),
        "seven_day_cowork" => id == "seven_day_cowork" || id.contains("cowork") || label.contains("cowork"),
        "seven_day_oauth_apps" => id == "seven_day_oauth_apps" || id.contains("oauth") || label.contains("oauth"),
        other => { let n = other.to_ascii_lowercase(); id == n || id.contains(&n) || label.contains(&n) }
    }
}

pub(crate) fn credit_clears_exhausted_windows<'a>(provider: ProviderKind, credit: &BankedResetCredit, mut exhausted: impl Iterator<Item = &'a QuotaWindow>) -> bool {
    provider != ProviderKind::Claude || !credit.clears.iter().any(|k| CLAUDE_CLEAR_KEYS.contains(&k.as_str()))
        || exhausted.all(|w| credit.clears.iter().any(|k| window_matches_claude_clear_key(w, k)))
}

pub(crate) fn credit_redeemable_usage_windows(account: &AccountRecord, credit: &BankedResetCredit) -> Vec<(String, f64)> {
    let mut ordered = account.windows.clone();
    sort_windows_for_display(&mut ordered);
    let candidates: Vec<&QuotaWindow> = match account.provider {
        ProviderKind::Claude if !credit.clears.is_empty() => {
            let m: Vec<_> = ordered.iter().filter(|w| credit.clears.iter().any(|k| window_matches_claude_clear_key(w, k))).collect();
            if m.is_empty() && credit.clears.iter().any(|k| !CLAUDE_CLEAR_KEYS.contains(&k.as_str())) { ordered.iter().filter(|w| !is_non_resettable_overage_window(w)).collect() } else { m }
        }
        ProviderKind::Claude | ProviderKind::Codex => ordered.iter().filter(|w| !is_non_resettable_overage_window(w)).collect(),
        ProviderKind::Antigravity => Vec::new(),
    };
    candidates.into_iter().filter_map(|w| window_used_percent(w).filter(|&u| u >= AUTO_REDEEM_MIN_USED_PERCENT).map(|u| (w.label.clone(), u))).collect()
}

pub(crate) fn claude_weekly_only_reason(ko: bool) -> &'static str {
    loc(ko, "5h 제한 없음 · 주간 한도만 적용", "No 5h limit · weekly cap only")
}

fn infer_tier_baseline(provider: ProviderKind, raw_plan: Option<&str>, monthly_usd: Option<f64>) -> (&'static str, f64, u64) {
    let low = raw_plan.unwrap_or("").trim().to_ascii_lowercase();
    let p = if low.contains('×') { low.replace('×', "x") } else { low };
    match provider {
        ProviderKind::Codex => {
            if p.contains("promax") || p.contains("pro_max") || p.contains("pro max") || p.contains("500") || p.contains("20x") { ("Pro Max", 500.0, 18_000_000_000) }
            else if codex_plan_is_pro_100(&p) || (p.contains("pro") && p.contains("100")) || matches!(p.as_str(), "100" | "$100") { ("Pro 100", 100.0, 3_500_000_000) }
            else if (p.contains("pro") && !p.contains("business")) || p.contains("200") { ("Pro", 200.0, 7_000_000_000) }
            else if p.contains("team") || p.contains("business") { ("Business", 30.0, 1_200_000_000) }
            else if p.contains("plus") || p.contains("20") { ("Plus", 20.0, 700_000_000) }
            else if p.contains("free") { ("Free", 0.0, 100_000_000) }
            else if p.split(|c: char| !c.is_alphanumeric()).any(|w| w == "go") { ("Go", 8.0, 300_000_000) }
            else { ("Plus/Pro", 20.0, 700_000_000) }
        }
        ProviderKind::Claude => {
            if claude_plan_is_200_tier(raw_plan, None, monthly_usd.filter(|_| raw_plan.is_none())) { ("Ultra", 200.0, 4_000_000_000) }
            else if p.contains("5x") || p.contains("100") { ("Max 5x", 100.0, 1_200_000_000) }
            else if p.contains("max") { ("Max", 100.0, 1_200_000_000) }
            else if p.contains("team") { ("Team", 30.0, 400_000_000) }
            else { ("Pro", 20.0, 250_000_000) }
        }
        ProviderKind::Antigravity => {
            if p.contains("250") { ("AI Ultra", 250.0, 6_000_000_000) }
            else if p.contains("30 tb") || p.contains("30tb") || (p.contains("ultra") && p.contains("20x")) { ("AI Ultra 20x", 200.0, 5_500_000_000) }
            else if p.contains("20 tb") || p.contains("20tb") || (p.contains("ultra") && p.contains("5x")) || p.contains("max") || p.contains("100") { ("AI Ultra 5x", 100.0, 3_200_000_000) }
            else if p.contains("ultra") || p.contains("200") { ("AI Ultra", 200.0, 5_500_000_000) }
            else if p.contains("ai plus") { ("AI Plus", 5.0, 250_000_000) }
            else if p.contains("enterprise") { ("Enterprise", 45.0, 1_500_000_000) }
            else { ("AI Pro", 20.0, 800_000_000) }
        }
    }
}

fn format_tokens_short(tokens: u64) -> String {
    if tokens >= 1_000_000_000 { format!("{:.1}B", tokens as f64 / 1e9) }
    else if tokens >= 1_000_000 { format!("{:.0}M", tokens as f64 / 1e6) }
    else if tokens >= 1_000 { format!("{:.0}K", tokens as f64 / 1e3) }
    else { format!("{tokens}") }
}

fn monthly_cost_usd(billing: &BillingInfo) -> Option<f64> {
    billing.monthly_cost.map(|c| if is_krw(billing.currency.as_deref()) { c / KRW_PER_USD } else { c })
}
#[inline] fn is_krw(cur: Option<&str>) -> bool { cur.map(str::trim).is_some_and(|c| c == "₩" || c.eq_ignore_ascii_case("krw")) }
fn global_reset_within_24h(ur: &UpcomingGlobalReset, now: DateTime<Utc>) -> bool {
    match (ur.target_at, ur.end_at) {
        (Some(t), _) => hours_until(t, now) <= 24.0,
        (None, Some(end)) => end > now && hours_until(end, now) <= 24.0,
        (None, None) => false,
    }
}

#[derive(Clone, Copy)]
struct TierInfo {
    provider: ProviderKind,
    peer_tier_name: &'static str,
    display_tier_name: &'static str,
    effective_monthly_usd: f64,
    price_inferred: bool,
    price_scaled_baseline: u64,
}

impl TierInfo {
    fn from_account(acc: &AccountRecord) -> Self {
        let raw_plan = acc.billing.plan_name.as_deref().filter(|s| !s.trim().is_empty()).or(acc.plan.as_deref());
        let cost = monthly_cost_usd(&acc.billing);
        let (peer_tier_name, default_usd, base_weekly) = infer_tier_baseline(acc.provider, raw_plan, cost);
        let effective_monthly_usd = cost.unwrap_or(default_usd).max(0.0);
        let price_inferred = cost.is_none();
        let display_tier_name = if raw_plan.is_none() && !price_inferred && acc.provider == ProviderKind::Antigravity {
            if effective_monthly_usd >= 180.0 { "AI Ultra" } else if effective_monthly_usd >= 80.0 { "AI Ultra 5x" } else { peer_tier_name }
        } else { peer_tier_name };
        let price_scaled_baseline = if !price_inferred && default_usd > 0.0 && effective_monthly_usd > 0.0 {
            (base_weekly as f64 * (effective_monthly_usd / default_usd).clamp(0.1, 25.0)).round() as u64
        } else { base_weekly };
        Self { provider: acc.provider, peer_tier_name, display_tier_name, effective_monthly_usd, price_inferred, price_scaled_baseline }
    }
    fn peer_bucket_key(&self) -> (ProviderKind, &'static str, u32) {
        (self.provider, self.peer_tier_name, self.effective_monthly_usd.round() as u32)
    }
    fn clamp_calibrated(&self, cal: u64) -> u64 {
        cal.clamp((self.price_scaled_baseline as f64 * 0.45) as u64, (self.price_scaled_baseline as f64 * 2.4) as u64)
    }
}

#[cfg(test)]
fn peer_calibration_key(acc: &AccountRecord) -> (ProviderKind, &'static str, u32, u64) {
    let t = TierInfo::from_account(acc);
    let (p, name, usd) = t.peer_bucket_key();
    (p, name, usd, t.price_scaled_baseline)
}

#[allow(clippy::too_many_arguments)]
#[optimize(speed)]
fn compute_burn_plan(
    provider: ProviderKind, weekly_win: Option<&QuotaWindow>, banked: &[BankedResetCredit],
    now: DateTime<Utc>, sub_end_at: Option<DateTime<Utc>>, prepaid_usd: f64, prepaid_deadline: Option<DateTime<Utc>>,
    weekly_rem_usd: f64, weekly_rem_tok: u64, weekly_value_usd: f64, weekly_capacity_tokens: u64,
) -> Option<BurnPlan> {
    let wk_dl = weekly_win.and_then(|w| w.resets_at).filter(|r| *r > now).map(|r| sub_end_at.map_or(r, |e| r.min(e)));
    let active_sub_end = sub_end_at.filter(|e| *e > now);
    // Non-renewing account whose weekly reset lands before the cutoff: a fresh 100% refill (timeline `final_cycle`) also expires at sub end.
    let final_refill = weekly_win.and_then(|w| w.resets_at).is_some_and(|r| r > now && active_sub_end.is_some_and(|e| r < e));
    let active_prepaid_dl = prepaid_deadline.filter(|d| *d > now && prepaid_usd > 0.0);

    let mut banked_entries: Vec<(DateTime<Utc>, bool, bool)> = Vec::with_capacity(banked.len());
    let mut candidates: Vec<DateTime<Utc>> = Vec::with_capacity(banked.len() + 3);
    candidates.extend([wk_dl, active_sub_end, active_prepaid_dl].into_iter().flatten());
    for b in banked {
        let entry = if provider == ProviderKind::Codex && let Some(end) = active_sub_end {
            let dl = b.expires_at.map_or(end, |e| e.min(end));
            Some((dl, b.expires_at.is_some_and(|e| e <= end), b.expires_at == Some(dl) && Some(dl) != active_sub_end))
        } else {
            effective_banked_expiry(b).map(|exp| (exp, true, Some(exp) != active_sub_end))
        };
        if let Some((dl, is_firm, marks_banked)) = entry {
            banked_entries.push((dl, is_firm, marks_banked));
            if dl > now && hours_until(dl, now) <= 35.0 * 24.0 { candidates.push(dl); }
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    banked_entries.sort_unstable_by_key(|e| e.0);

    let (mut best, mut b_idx, mut b_firm, mut b_cond) = (None::<BurnPlan>, 0usize, 0usize, 0usize);
    for dl in candidates {
        let mut at_banked_dl = false;
        while b_idx < banked_entries.len() && banked_entries[b_idx].0 <= dl {
            let (b_dl, is_firm, marks_banked) = banked_entries[b_idx];
            if b_dl == dl && marks_banked { at_banked_dl = true; }
            if is_firm { b_firm += 1; } else { b_cond += 1; }
            b_idx += 1;
        }
        let banked_included = b_firm + b_cond;
        let has_wk = wk_dl.is_some_and(|w| w <= dl) || active_sub_end.is_some_and(|e| e <= dl);
        let refill = final_refill && active_sub_end.is_some_and(|e| e <= dl);
        let firm_usd = if has_wk { weekly_rem_usd } else { 0.0 } + weekly_value_usd * (b_firm + usize::from(refill)) as f64
            + if active_prepaid_dl.is_some_and(|pd| pd <= dl) { prepaid_usd } else { 0.0 };
        let conditional_usd = weekly_value_usd * b_cond as f64;
        let must_tok = (if has_wk { weekly_rem_tok } else { 0 }).saturating_add(weekly_capacity_tokens.saturating_mul((banked_included + usize::from(refill)) as u64));
        let must_usd = firm_usd + conditional_usd;
        if must_usd <= 0.0 && must_tok == 0 { continue; }

        let deadline_kind = if active_sub_end == Some(dl) { "subscription_end" }
            else if at_banked_dl { "banked_expiry" }
            else if active_prepaid_dl == Some(dl) { "credit_expiry" }
            else if banked_included > 0 { "banked_and_weekly" }
            else { "weekly_reset" };
        let pressure = must_usd / (hours_until(dl, now) / 24.0).max(0.5);
        if best.as_ref().is_none_or(|p| pressure > p.pressure_usd_per_day + 0.05 || ((pressure - p.pressure_usd_per_day).abs() <= 0.05 && must_usd > p.must_burn_usd)) {
            best = Some(BurnPlan {
                deadline_at: Some(dl), deadline_kind: Some(deadline_kind.into()),
                must_burn_usd: round1(must_usd), must_burn_tokens: must_tok,
                firm_usd: round1(firm_usd), conditional_usd: round1(conditional_usd),
                banked_included, pressure_usd_per_day: round1(pressure),
            });
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn build_token_estimate(
    acc: &AccountRecord, tier: TierInfo, weekly_win: Option<&QuotaWindow>, session_win: Option<&QuotaWindow>,
    banked: &[BankedResetCredit], ledger: Option<&AccountUsageLedger>, now: DateTime<Utc>, cutoff_7d: &str,
    subscription_ended: bool, sub_end_at: Option<DateTime<Utc>>, prepaid_usd: f64,
    prepaid_deadline: Option<DateTime<Utc>>, peer_calibrated_weekly: Option<u64>,
) -> TokenEstimate {
    let (weekly_capacity_tokens, estimation_source) = if let Some(c) = acc.billing.custom_weekly_tokens { (c, "custom") }
        else if let Some(c) = acc.profile_stats.as_ref().and_then(|s| s.calibrated_weekly_capacity) { (tier.clamp_calibrated(c), "calibrated") }
        else if let Some(c) = peer_calibrated_weekly { (tier.clamp_calibrated(c), "peer_calibrated") }
        else { (tier.price_scaled_baseline, "tier_baseline") };

    let rem_pct = if subscription_ended { Some(0.0) }
        else { weekly_win.and_then(|w| w.effective_remaining_pct_at(now)).or_else(|| session_win.and_then(|w| w.effective_remaining_pct_at(now))) };
    let remaining_weekly_tokens = rem_pct.map(|p| (weekly_capacity_tokens as f64 * (p / 100.0)).round() as u64);
    let banked_reset_tokens = weekly_capacity_tokens.saturating_mul(banked.len() as u64);
    let total_available_tokens = if subscription_ended { Some(0) }
        else if let Some(rem) = remaining_weekly_tokens { Some(rem.saturating_add(banked_reset_tokens)) }
        else { (banked_reset_tokens > 0).then_some(banked_reset_tokens) };

    let weekly_value_usd = tier.effective_monthly_usd / 4.33;
    let remaining_weekly_value_usd = rem_pct.map(|p| round1(weekly_value_usd * (p / 100.0)));
    let banked_reset_value_usd = round1(weekly_value_usd * banked.len() as f64);
    let total_available_value_usd = if subscription_ended { Some(0.0) }
        else if let Some(rem) = remaining_weekly_value_usd { Some(round1(rem + banked_reset_value_usd)) }
        else { (banked_reset_value_usd > 0.0).then_some(banked_reset_value_usd) };

    let expiring_banked_7d_count = banked.iter().filter_map(effective_banked_expiry).filter(|e| hours_until(*e, now) <= 168.0).count();
    let expiring_banked_7d_tokens = weekly_capacity_tokens.saturating_mul(expiring_banked_7d_count as u64);
    let expiring_banked_7d_value_usd = round1(weekly_value_usd * expiring_banked_7d_count as f64);

    let burn_plan = (!subscription_ended).then(|| {
        compute_burn_plan(
            acc.provider, weekly_win, banked, now, sub_end_at, prepaid_usd, prepaid_deadline,
            remaining_weekly_value_usd.unwrap_or(0.0).max(0.0), remaining_weekly_tokens.unwrap_or(0),
            weekly_value_usd, weekly_capacity_tokens,
        )
    }).flatten();

    let daily_burn_target_usd = match (remaining_weekly_value_usd, weekly_win.and_then(|w| w.resets_at)) {
        (Some(val), Some(r)) if val > 0.0 && r > now => {
            let eff = sub_end_at.map_or(r, |e| r.min(e));
            Some(round1((val + expiring_banked_7d_value_usd) / ((eff - now).num_minutes() as f64 / 1440.0).max(0.5)))
        }
        (Some(val), _) if val > 0.0 => Some(round1(val / 7.0)),
        _ => None,
    };

    let tier_label = if tier.effective_monthly_usd >= 1.0 {
        format!("{} · ${:.0}", tier.display_tier_name, tier.effective_monthly_usd.round())
    } else { tier.display_tier_name.to_owned() };

    let daily_history_7d: Vec<DailyTokenBucket> = if let Some(ps) = acc.profile_stats.as_ref().filter(|ps| !ps.daily_tokens_7d.is_empty()) {
        ps.daily_tokens_7d.clone()
    } else if let Some(l) = ledger {
        let mut buckets: Vec<DailyTokenBucket> = l.daily_deltas.iter()
            .filter(|d| d.date.as_str() >= cutoff_7d && d.used_pct_delta > 0.0)
            .map(|d| DailyTokenBucket { date: d.date.clone(), tokens: (weekly_capacity_tokens as f64 * (d.used_pct_delta / 100.0)).round() as u64 })
            .collect();
        buckets.sort_by(|a, b| a.date.cmp(&b.date));
        if buckets.len() > 7 { buckets.drain(..buckets.len() - 7); }
        buckets
    } else { Vec::new() };

    let burn_pace = (!subscription_ended && !daily_history_7d.is_empty()).then(|| {
        // Buckets omit zero-usage days: average over every elapsed day since the first bucket (≤7), not just active ones.
        let span = daily_history_7d.iter().filter_map(|b| NaiveDate::parse_from_str(&b.date, "%Y-%m-%d").ok()).min()
            .map_or(7, |first| (now.date_naive() - first).num_days() + 1).clamp(1, 7);
        let avg_daily = (daily_history_7d.iter().map(|b| b.tokens).sum::<u64>() as f64 / span as f64).round() as u64;
        let rem_tok = remaining_weekly_tokens.unwrap_or(0);
        let deadline = weekly_win.and_then(|w| w.resets_at).filter(|r| *r > now).map(|r| sub_end_at.map_or(r, |e| r.min(e)))
            .or_else(|| sub_end_at.filter(|e| *e > now));
        let days_left = deadline.map(|d| ((d - now).num_minutes() as f64 / 1440.0).max(0.25)).unwrap_or(7.0);
        let projected_waste = rem_tok.saturating_sub((avg_daily as f64 * days_left).round() as u64);
        let projected_days_to_empty = (avg_daily > 0).then(|| round1(rem_tok as f64 / avg_daily as f64));
        let status = if projected_waste > weekly_capacity_tokens / 10 { "under_burning" }
            else if projected_days_to_empty.is_some_and(|d| d < days_left * 0.75) { "over_burning" }
            else { "on_track" };
        BurnPace {
            avg_daily_tokens: avg_daily, required_daily_tokens: (rem_tok as f64 / days_left).round() as u64,
            projected_waste_tokens: projected_waste, projected_days_to_empty,
            status: status.to_owned(), daily_history: daily_history_7d,
        }
    });

    TokenEstimate {
        tier_label, effective_monthly_usd: round1(tier.effective_monthly_usd),
        price_inferred: tier.price_inferred, weekly_capacity_tokens, remaining_weekly_tokens,
        banked_reset_tokens, total_available_tokens, remaining_weekly_value_usd,
        banked_reset_value_usd, total_available_value_usd, expiring_banked_7d_count,
        expiring_banked_7d_tokens, expiring_banked_7d_value_usd, daily_burn_target_usd,
        actual_7d_tokens: acc.profile_stats.as_ref().and_then(|s| s.last_7d_tokens),
        estimation_source: estimation_source.to_owned(), burn_pace, burn_plan,
    }
}

/// The CLI bills its login even if that account is disabled in nocap, so a disabled one counts when
/// it is all there is. Which of several disabled duplicates is named makes no difference.
fn enabled_or_all(mut matches: Vec<&AccountRecord>) -> Vec<&AccountRecord> {
    if matches.iter().any(|a| a.enabled) { matches.retain(|a| a.enabled); }
    matches
}

pub(crate) fn resolve_active_codex_account_id(accounts: &[AccountRecord], workspace: &str, email: Option<&str>) -> Option<String> {
    let mut matches = enabled_or_all(accounts.iter().filter(|a| a.provider == ProviderKind::Codex
        && a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()) == Some(workspace)
        && a.email.as_deref().zip(email).is_none_or(|(a, b)| a.eq_ignore_ascii_case(b))).collect()).into_iter();
    let mut owner = matches.next()?;
    for other in matches {
        // A local card can survive OAuth connection when it also owns an API key.
        let (Some(a), Some(b)) = (owner.email.as_deref(), other.email.as_deref()) else { return None };
        if a.trim().is_empty() || !a.eq_ignore_ascii_case(b) { return None; }
        if other.last_synced_at > owner.last_synced_at { owner = other; }
    }
    Some(owner.id.clone())
}

pub(crate) fn resolve_active_claude_account_id(accounts: &[AccountRecord], active: &ActiveLocalIdentity) -> Option<String> {
    let matches: Vec<_> = accounts.iter().filter(|a| a.provider == ProviderKind::Claude && matches_active_local_identity(a, active)).collect();
    let (mut best, mut best_rank) = (None, 0);
    for acc in enabled_or_all(matches) {
        let uuid_ok = acc.id.strip_prefix("claude-oauth-").zip(active.account_uuid.as_deref())
            .is_some_and(|(id, local)| !id.is_empty() && id.eq_ignore_ascii_case(local));
        let org_ok = acc.credentials.as_ref().and_then(|c| c.external_account_id.as_deref())
            .zip(active.org_uuid.as_deref())
            .is_some_and(|(id, local)| !id.trim().is_empty() && id.trim() == local.trim());
        let rank = if uuid_ok { 3 } else if org_ok { 2 } else { 1 };
        if rank > best_rank { best = Some(&acc.id); best_rank = rank; }
        else if rank == best_rank && acc.enabled { best = None; }
    }
    best.cloned()
}

pub fn resolve_active_antigravity_account_id(accounts: &[AccountRecord], active_email: Option<&str>) -> Option<String> {
    let email = active_email.map(str::trim).filter(|e| !e.is_empty())?;
    let mut matches = enabled_or_all(accounts.iter().filter(|acc| {
        acc.provider == ProviderKind::Antigravity
            && acc.email.as_deref().is_some_and(|e| e.trim().eq_ignore_ascii_case(email))
    }).collect()).into_iter();
    let mut saved = matches.clone().filter(|acc| acc.credentials.is_some());
    if let Some(first) = saved.next() { return (!first.enabled || saved.next().is_none()).then(|| first.id.clone()); }
    let first = matches.next()?;
    (!first.enabled || matches.next().is_none()).then(|| first.id.clone())
}

struct PolicyNotes { claude_forfeit: &'static str, codex_survival: &'static str, ag_lock: &'static str, credits_lock: &'static str }
impl PolicyNotes {
    fn new(ko: bool) -> Self {
        Self {
            claude_forfeit: loc(ko, "Claude 구독이 끝나면 남은 리셋권은 소멸합니다.", "Unused Claude Banked Resets are forfeited when the subscription ends."),
            codex_survival: loc(ko, "Codex 리셋권은 계정에 보관되며 각 리셋권의 만료 전에 재구독하면 사용할 수 있습니다.", "Codex Banked Resets stay in your account inventory. Resubscribe before each reset’s own expiry to use it."),
            ag_lock: loc(ko, "구독이 끝나면 Antigravity 리셋권이 잠깁니다.", "Antigravity Banked Resets lock when the subscription ends."),
            credits_lock: loc(ko, "구독 종료 시 추가 크레딧 사용이 잠깁니다. 후불 지출 한도는 소진할 필요가 없습니다.", "Extra credits freeze when the subscription ends. A postpaid spending limit carries no prepaid value to burn."),
        }
    }
    fn for_provider(&self, p: ProviderKind) -> (&'static str, &'static str) {
        match p {
            ProviderKind::Claude => ("forfeited_on_cancel", self.claude_forfeit),
            ProviderKind::Codex => ("survives_on_resubscribe", self.codex_survival),
            ProviderKind::Antigravity => ("locked_on_cancel", self.ag_lock),
        }
    }
}

struct NewsSignals<'a> { codex_prob_24h: i64, codex_prob_48h: i64, has_recent_codex_banked_news: bool, active_promos: Vec<&'a PromoEvent> }

struct AccountState<'a> {
    acc: &'a AccountRecord, now: DateTime<Utc>, ko: bool,
    session_mode: Session5hMode, session_win: Option<&'a QuotaWindow>, weekly_win: Option<&'a QuotaWindow>,
    session_rem: Option<f64>, weekly_rem: Option<f64>, banked: &'a [BankedResetCredit], est: &'a TokenEstimate,
    next_renewal_date: Option<NaiveDate>, renewal_days_left: Option<i64>,
    sub_end_at: Option<DateTime<Utc>>, subscription_ended: bool,
    earliest_banked_hours: Option<f64>, claude_cutoff_banked_count: usize, surviving_banked_count: usize,
    extra_balance: f64, prepaid_usd: f64, prepaid_deadline: Option<DateTime<Utc>>,
    has_usable_quota: bool, has_usable_banked_now: bool, missing_primary_quota: bool,
    active_global_reset: Option<&'a UpcomingGlobalReset>, native_app_note: &'a str,
}
impl AccountState<'_> {
    fn survives_cutoff(&self, b: &BankedResetCredit) -> bool {
        self.acc.provider == ProviderKind::Codex && self.sub_end_at.is_some_and(|end| b.expires_at.is_none_or(|e| e > end))
    }
    fn api_balance_in_prepaid_usd(&self) -> bool { self.acc.billing.extra_credits_is_prepaid && self.acc.provider == ProviderKind::Claude }
    fn sub_end_hours(&self) -> Option<f64> { self.sub_end_at.map(|at| hours_until(at, self.now)) }
    fn ending_within_14d(&self) -> bool { !self.acc.billing.auto_renew && self.renewal_days_left.is_some_and(|d| (0..=14).contains(&d)) }
}

fn reset_local_str(ur: &UpcomingGlobalReset, ko: bool) -> String {
    ur.target_at.map(|t| format_local_reset_ko_en(t, ko)).unwrap_or_else(|| loc(ko, "곧 예정", "Soon").into())
}

#[optimize(speed)]
fn score_account(s: &AccountState<'_>, notes: &PolicyNotes, sig: &NewsSignals<'_>) -> (f64, Vec<String>, String, String) {
    let (ko, est, tier) = (s.ko, s.est, &s.est.tier_label);
    let tier_weight = (1.0 + (est.effective_monthly_usd / 200.0).ln_1p() * 0.45).clamp(0.85, 1.75);
    let (_, subscription_note) = notes.for_provider(s.acc.provider);
    let (mut score, mut reasons, mut primary_action) = (0.0f64, Vec::<String>::new(), None::<(String, String)>);
    let (is_session_empty, is_weekly_empty) = (s.session_rem.is_some_and(|r| r <= 1.0), s.weekly_rem.is_some_and(|r| r <= 1.0));

    if !s.acc.enabled {
        reasons.push(loc(ko, "비활성화됨", "Disabled").into());
    } else if s.subscription_ended {
        reasons.push(loc(ko, "유료 구독이 종료되었습니다.", "The paid subscription has ended.").into());
    } else if s.has_usable_quota {
        // 1. Value-weighted remaining capacity / daily burn pressure
        if let (Some(rem_val), Some(rem_tok)) = (est.remaining_weekly_value_usd, est.remaining_weekly_tokens) && rem_val > 1.0 {
            let daily_usd = est.daily_burn_target_usd.unwrap_or(rem_val / 7.0);
            score += (daily_usd * 1.1).min(30.0);
            let tok = format_tokens_short(rem_tok);
            reasons.push(lfmt!(ko, ("{tier} · 예상 잔여 ~{tok} tok (주간 가치 ≈ ${rem_val:.0}, 일 ${daily_usd:.0} 소진 권장)"), ("{tier} · ~{tok} tok left (≈ ${rem_val:.0}/wk, burn ${daily_usd:.0}/d)")));
        }

        // 2. Banked Reset expiration & tier-weighted value
        if !s.banked.is_empty() {
            match s.earliest_banked_hours {
                Some(hrs) if hrs <= 24.0 => {
                    score += 46.0 * tier_weight.min(1.3);
                    let exp_tok = format_tokens_short(est.expiring_banked_7d_tokens.max(est.weekly_capacity_tokens));
                    let exp_val = est.expiring_banked_7d_value_usd.max(est.effective_monthly_usd / 4.33);
                    let (n, h_r, h_a) = (s.banked.len(), hrs.max(0.5), hrs.max(1.0));
                    reasons.push(lfmt!(ko, ("Banked Reset {n}개 보유 — {h_r:.0}시간 뒤 만료 임박 (증발 위험 ~{exp_tok} tok · ≈ ${exp_val:.0})"), ("{n} Banked Resets — expires in {h_r:.0}h (~{exp_tok} tok · ≈ ${exp_val:.0} at risk)")));
                    primary_action = Some(lpair!(ko, ("{tier} — 만료 임박 리셋권({h_a:.0}시간 뒤) 먼저 소진하세요"), ("현재 한도를 끝까지 소진한 뒤 만료(~{h_a:.0}시간) 전에 Banked Reset을 발동해야 손해가 없습니다."), ("{tier} — Banked Reset expires in {h_a:.0}h, burn now"), ("Exhaust your current quota first, then trigger your Banked Reset before it evaporates in ~{h_a:.0}h.")));
                }
                Some(hrs) if hrs <= 168.0 => {
                    let days = (hrs / 24.0).ceil();
                    let bonus = (est.expiring_banked_7d_value_usd * 0.12).min(18.0);
                    score += (if hrs <= 72.0 { 26.0 + bonus } else { 14.0 + bonus * 0.55 }) * tier_weight.min(1.25);
                    let (cnt, exp_val) = (est.expiring_banked_7d_count, est.expiring_banked_7d_value_usd);
                    let exp_tok = format_tokens_short(est.expiring_banked_7d_tokens);
                    let tot = format_tokens_short(est.total_available_tokens.unwrap_or(est.banked_reset_tokens));
                    let rem = format_tokens_short(est.remaining_weekly_tokens.unwrap_or(0));
                    let (rw, cw) = if cnt == 1 { ("reset", "Banked Reset") } else { ("resets", "Banked Resets") };
                    reasons.push(lfmt!(ko, ("7일 내 만료 리셋권 {cnt}개 (최단 D-{days:.0} · 증발 위험 ~{exp_tok} tok / ≈ ${exp_val:.0})"), ("{cnt} {rw} expiring <7d (soonest D-{days:.0} · ~{exp_tok} tok / ≈ ${exp_val:.0} at risk)")));
                    primary_action = Some(lpair!(ko, ("{tier} — 리셋권 {cnt}개 만료 D-{days:.0} (~{tot} tok)"), ("현재 남은 ~{rem} tok를 먼저 소진한 뒤 Banked Reset을 발동해야 ≈ ${exp_val:.0} 가치 증발을 막을 수 있습니다."), ("{tier} — {cnt} {cw} expiring D-{days:.0} (~{tot} tok)"), ("Cook your remaining ~{rem} tok first so you can trigger Banked Resets before ≈ ${exp_val:.0} in value evaporates.")));
                }
                Some(hrs) => {
                    score += (5.0 + s.banked.len().min(3) as f64 * 1.5) * tier_weight.min(1.15);
                    let (n, days, tok) = (s.banked.len(), (hrs / 24.0).floor(), format_tokens_short(est.banked_reset_tokens));
                    reasons.push(lfmt!(ko, ("Banked Reset {n}개 (+~{tok} tok · 최단 만료 {days:.0}일)"), ("{n} Banked Resets (+~{tok} tok · soonest {days:.0}d)")));
                }
                None => {
                    score += 8.0 * tier_weight.min(1.15);
                    let (n, tok) = (s.banked.len(), format_tokens_short(est.banked_reset_tokens));
                    reasons.push(lfmt!(ko, ("Banked Reset {n}개 (+~{tok} tok)"), ("{n} Banked Resets (+~{tok} tok)")));
                }
            }
        }

        // 3. Weekly reset imminent
        if let (Some(w), Some(rem)) = (s.weekly_win, s.weekly_rem)
            && rem > 5.0 && let Some(reset_at) = w.resets_at.filter(|r| *r > s.now && s.sub_end_at.is_none_or(|e| *r <= e))
        {
            let hrs = (reset_at - s.now).num_minutes() as f64 / 60.0;
            let rem_s = est.remaining_weekly_tokens.map(|t| format!("~{} tok", format_tokens_short(t))).unwrap_or_else(|| format!("{rem:.0}%"));
            if hrs > 0.0 && hrs <= 24.0 {
                let rem_val = est.remaining_weekly_value_usd.unwrap_or(0.0);
                let val_pts = if rem_val >= 3.0 { (14.0 + (rem_val / 3.0).ln_1p() * 14.5).min(60.0) } else { 0.0 };
                score += ((rem / 100.0) * 48.0 * tier_weight.min(1.35)).max(val_pts);
                reasons.push(lfmt!(ko, ("주간 리셋 {hrs:.1}시간 남음 · {rem_s} 증발 예정"), ("Weekly reset in {hrs:.1}h · {rem_s} expiring")));
                if primary_action.is_none() {
                    let h = hrs.max(1.0);
                    primary_action = Some(lpair!(ko, ("{tier} — 잔여 {rem_s}가 {h:.0}시간 뒤 초기화됩니다"), ("초기화 전 남은 주간 용량을 최우선으로 소진하세요."), ("{tier} — {rem_s} resets in {h:.0}h"), ("Burn your remaining weekly quota before it resets to zero.")));
                }
            } else if hrs > 24.0 && hrs <= 48.0 && rem >= 20.0 {
                score += (rem / 100.0) * (28.0 + ((48.0 - hrs) / 24.0) * 14.0) * tier_weight.min(1.3);
                let d = hrs / 24.0;
                reasons.push(lfmt!(ko, ("주간 리셋 {d:.1}일 남음 · {rem_s} 증발 임박"), ("Weekly reset in {d:.1}d · {rem_s} expiring soon")));
                if primary_action.is_none() {
                    primary_action = Some(lpair!(ko, ("{tier} — 잔여 {rem_s}가 {d:.1}일 뒤 초기화됩니다"), ("곧 주간 한도가 리셋되므로 다른 여유 계정보다 먼저 소진하세요."), ("{tier} — {rem_s} resets in {d:.1}d"), ("Your weekly quota resets soon — burn this before fresher accounts.")));
                }
            } else if hrs > 48.0 && hrs <= 96.0 && rem >= 35.0 {
                let (base, cap) = if hrs <= 72.0 { (14.0 + ((72.0 - hrs) / 24.0) * 12.0, 1.25) } else { (((96.0 - hrs) / 24.0) * 12.0, 1.2) };
                score += (rem / 100.0) * base * tier_weight.min(cap);
                let d = hrs / 24.0;
                reasons.push(lfmt!(ko, ("주간 리셋 {d:.1}일 남음 · {rem_s}"), ("Weekly reset in {d:.1}d · {rem_s}")));
            }
        }

        // 3b. 5h rolling bottleneck before weekly reset or subscription end
        if let (Some(reset_at), Some(rem)) = (s.weekly_win.and_then(|w| w.resets_at), s.weekly_rem) {
            let deadline = s.sub_end_at.map_or(reset_at, |end| end.min(reset_at));
            let dl_name = if deadline < reset_at { loc(ko, "구독 종료", "subscription end") } else { loc(ko, "주간 리셋", "weekly reset") };
            let hrs = hours_until(deadline, s.now);
            if hrs > 0.0 && hrs <= 72.0 && rem >= 15.0 && let (Some(sw), Some(sr)) = (s.session_win, s.session_rem) {
                let curr_5h = sw.resets_at.map(|r| ((r - s.now).num_minutes() as f64 / 60.0).max(0.0)).unwrap_or(0.0);
                let total_slots = (if sr > 5.0 { (sr / 100.0).clamp(0.15, 1.0) } else { 0.0 }) + ((hrs - curr_5h).max(0.0) / 5.0);
                let needed = rem / 18.0;
                let ratio = needed / (total_slots * 0.72).max(0.5);
                if ratio >= 0.85 {
                    score += 16.0 + ((ratio - 0.85) * 18.0).min(12.0);
                    reasons.push(lfmt!(ko, ("⚡ 5h 한도 병목 경고 — 주간 {rem:.0}% 소진에 5h 창 ~{needed:.1}회 필요 ({dl_name} 전 가용 ~{total_slots:.1}회 · 창 열릴 때마다 바로 소진 필수)"), ("⚡ 5h cap bottleneck — ~{needed:.1} full 5h burns needed for {rem:.0}% weekly left (~{total_slots:.1} slots before {dl_name})")));
                    if s.earliest_banked_hours.is_none_or(|bh| bh > 24.0) {
                        primary_action = Some(lpair!(ko, ("{tier} — 5h 병목 주의! 주간 {rem:.0}% 다 쓰려면 지금 5h 창 바로 소진"), ("{dl_name}까지 남은 5h 창은 약 {total_slots:.1}회뿐입니다. 나중에 몰아 쓰면 5h 제한에 걸려 다 못 쓰니 지금 바로 소진하세요."), ("{tier} — 5h bottleneck! Burn this 5h window now ({rem:.0}% weekly left)"), ("Only ~{total_slots:.1} 5h windows remain before {dl_name} — delaying will hit 5h walls and waste quota.")));
                    }
                } else if ratio >= 0.55 {
                    score += 9.0;
                    reasons.push(lfmt!(ko, ("⚡ 5h 분산 소진 권장 — 주간 {rem:.0}%를 {dl_name} 전 ~{total_slots:.1}회 5h 창에 나눠 써야 다 씁니다"), ("⚡ Spread across 5h windows — burn {rem:.0}% weekly across ~{total_slots:.1} remaining 5h slots")));
                }
            }
        }

        // 4. Session (5h) rolling window active
        if let (Some(sw), Some(rem)) = (s.session_win, s.session_rem) && rem > 5.0 && rem < 99.0 && let Some(reset_at) = sw.resets_at {
            let hrs = (reset_at - s.now).num_minutes() as f64 / 60.0;
            if hrs > 0.0 && hrs <= 2.5 {
                score += (rem / 100.0) * 12.0;
                reasons.push(lfmt!(ko, ("진행 중인 5h 창 {hrs:.1}h 남음 (잔여 {rem:.0}%)"), ("Active 5h window ({hrs:.1}h left · {rem:.0}% remaining)")));
                if primary_action.is_none() {
                    primary_action = Some(lpair!(ko, ("이미 열린 5시간 창({rem:.0}% 남음) 먼저 소진"), ("진행 중인 5시간 세션 잔여량을 마무리한 뒤 다음 계정으로 넘어가세요."), ("Finish open 5h window ({rem:.0}% left)"), ("Finish burning your active 5-hour session window before switching accounts.")));
                }
            } else if hrs > 2.5 {
                score += 8.0;
                reasons.push(lfmt!(ko, ("5h 세션 진행 중 (잔여 {rem:.0}%)"), ("5h session active ({rem:.0}% left)")));
            }
        }

        // 5. Billing renewal, final day of paid quota, and prepaid credits
        if let Some(days) = s.renewal_days_left.filter(|d| *d >= 0) {
            let eff_rem = s.weekly_rem.or(s.session_rem).unwrap_or(50.0);
            let final_hrs = s.weekly_win.and_then(|w| w.resets_at).zip(s.sub_end_at)
                .filter(|(wk, end)| *wk > s.now && *wk < *end).map(|(wk, end)| hours_until(end, wk));
            if !s.acc.billing.auto_renew {
                let pts = if days <= 2 && eff_rem >= 10.0 { 42.0 * tier_weight.min(1.35) }
                    else if days <= 5 && eff_rem >= 15.0 { 28.0 * tier_weight.min(1.3) }
                    else if days <= 10 && eff_rem >= 25.0 { 15.0 * tier_weight.min(1.2) }
                    else { 0.0 };
                if pts > 0.0 {
                    score += pts;
                    let prov = s.acc.provider.display_name();
                    let headline = match (final_hrs, ko) {
                        (Some(h), true) => format!("{prov} 구독 종료 D-{days} · 주간 리셋 후 마지막 충전분({h:.0}h)까지 종료 전 소진"),
                        (Some(h), false) => format!("{prov} subscription ends D-{days} · burn current quota & final {h:.0}h refill before cutoff"),
                        (None, true) => format!("{prov} 구독 종료 D-{days} · 남은 유료 주간 한도는 종료 시 소멸합니다"),
                        (None, false) => format!("{prov} subscription ends D-{days} · remaining paid weekly quota expires"),
                    };
                    reasons.push(headline.clone());
                    if s.earliest_banked_hours.is_none_or(|h| h > 24.0) {
                        let tip = if final_hrs.is_some() { loc(ko, "현재 잔여분은 주간 리셋 전 소진하고, 리셋 직후 열리는 마지막 충전분도 종료 전에 모두 사용하세요.", "Finish current quota before weekly reset, then burn the final refill cycle before subscription ends.") }
                            else { loc(ko, "구독 종료 전 주간 한도를 사용하세요.", "Use the paid weekly quota before your subscription ends.") };
                        primary_action = Some((headline, format!("{tip} {subscription_note}")));
                    }
                }
            } else if days <= 3 && eff_rem >= 20.0 {
                score += 20.0 * tier_weight.min(1.3);
                reasons.push(lfmt!(ko, ("재결제 D-{days} · 결제 전 잔여 회수 구간"), ("Renewal D-{days} · pre-billing burn window")));
                if primary_action.is_none() {
                    primary_action = Some(lpair!(ko, ("재결제 D-{days} — 결제 전 잔여 토큰 소진 추천"), ("곧 다음 달 결제가 진행됩니다. 남은 한도를 소진하거나 해지를 검토하세요."), ("Renewal D-{days} — burn remaining quota before billing"), ("Next billing cycle is around the corner. Use remaining tokens or review whether to renew.")));
                }
            }
        }
        if let Some(hrs) = s.prepaid_deadline.map(|at| hours_until(at, s.now)) && s.prepaid_usd > 0.0 && (0.0..=168.0).contains(&hrs) {
            let w = (s.prepaid_usd / 10.0).ln_1p();
            score += if hrs <= 72.0 { (18.0 + w * 8.0).min(36.0) } else { (10.0 + w * 5.0).min(22.0) };
            reasons.push(lfmt!(ko, ("선불·프로모션 크레딧 ${:.2} 사용 기한까지 {hrs:.0}시간 남았습니다.", s.prepaid_usd), ("Use ${:.2} in prepaid or promotional credits within {hrs:.0}h.", s.prepaid_usd)));
        }
        if s.acc.provider == ProviderKind::Codex && s.acc.billing.extra_credits_is_prepaid && s.extra_balance > 0.0
            && s.prepaid_usd == 0.0 && s.sub_end_hours().is_some_and(|h| (0.0..=168.0).contains(&h))
        {
            score += 6.0;
            reasons.push(loc(ko, "구독 종료 전 Codex 선불 크레딧을 사용할 수 있습니다.", "Use available Codex prepaid credits before the subscription ends.").into());
        }

        // 6. Global Reset News / Official Upcoming Reset / Promo Events
        if let Some(ur) = s.active_global_reset {
            let (eff_rem, rem_val) = (s.weekly_rem.or(s.session_rem).unwrap_or(50.0), est.remaining_weekly_value_usd.unwrap_or(0.0));
            if eff_rem > 5.0 || rem_val >= 3.0 {
                let hrs = ur.target_at.map(|t| ((t - s.now).num_minutes() as f64 / 60.0).max(0.2)).unwrap_or(18.0);
                let mult = if hrs <= 6.0 { 1.30 } else if hrs <= 12.0 { 1.18 } else if hrs <= 24.0 { 1.05 } else if hrs <= 48.0 { 0.80 } else { 0.55 };
                let val_pts = if rem_val >= 1.0 { (16.0 + (rem_val / 3.0).ln_1p() * 16.5).min(68.0) } else { 0.0 };
                score += (val_pts.max((eff_rem / 100.0) * 48.0 * tier_weight.min(1.4)) * mult).min(78.0);
                let (local_s, h) = (reset_local_str(ur, ko), hrs.max(1.0));
                let rem_s = est.remaining_weekly_tokens.map(|t| format!("~{} tok", format_tokens_short(t))).unwrap_or_else(|| format!("{eff_rem:.0}%"));
                let val_s = est.remaining_weekly_value_usd.filter(|v| *v >= 1.0).map(|v| format!(" (≈ ${v:.0})")).unwrap_or_default();
                reasons.insert(0, lfmt!(ko, ("🚨 공식 글로벌 리셋 예고 · {h:.0}시간 뒤 ({local_s}) · 잔여 {rem_s}{val_s} 무료 초기화 전 선소진!"), ("🚨 Official Global Reset in {h:.0}h ({local_s}) · burn {rem_s}{val_s} before free wipe!")));
                if !s.earliest_banked_hours.is_some_and(|bh| bh <= hrs) {
                    primary_action = Some(lpair!(ko, ("🚨 공식 글로벌 리셋 {h:.0}시간 뒤 ({local_s}) — {rem_s} 지금 풀소진!"), ("{} 공식 예고: \"{}\" — 로컬 시간 {local_s}에 무료 초기화되므로 지금 최우선으로 태우세요!", ur.author, ur.summary), ("🚨 Official Global Reset in {h:.0}h ({local_s}) — burn {rem_s} now!"), ("{} announced: \"{}\" — resets at {local_s} local time. Burn remaining quota before it refills for free!", ur.author, ur.summary)));
                }
            }
        } else if s.acc.provider == ProviderKind::Codex {
            if sig.codex_prob_24h >= 40 {
                score += 20.0;
                reasons.push(lfmt!(ko, ("codex-reset.com 24h 리셋 확률 {}%", sig.codex_prob_24h), ("codex-reset.com 24h reset odds {}%", sig.codex_prob_24h)));
                if primary_action.is_none() {
                    primary_action = Some(lpair!(ko, ("글로벌 리셋 확률 {}% — Codex 선소진 유리", sig.codex_prob_24h), ("무료 리셋 가능성이 높으므로 현재 남은 Codex 용량을 먼저 소진하세요."), ("Global reset odds {}% — cook Codex first", sig.codex_prob_24h), ("High probability of a free global reset soon — burn your current Codex quota aggressively.")));
                }
            } else if sig.codex_prob_48h >= 55 {
                score += 10.0;
                reasons.push(lfmt!(ko, ("codex-reset.com 48h 리셋 확률 {}%", sig.codex_prob_48h), ("codex-reset.com 48h reset odds {}%", sig.codex_prob_48h)));
            } else if sig.has_recent_codex_banked_news && !s.banked.is_empty() { score += 4.0; }
        }

        for promo in &sig.active_promos {
            if promo.provider.is_none() || promo.provider == Some(s.acc.provider) {
                score += 18.0;
                reasons.push(format!("{}: {}", loc(ko, "이벤트", "Event"), promo.title));
                if primary_action.is_none() {
                    primary_action = Some((format!("{}: {}", loc(ko, "프로모션", "Active promo"), promo.title), promo.description.clone()));
                }
            }
        }

        let rem_pct = s.weekly_rem.or(s.session_rem).unwrap_or(50.0).clamp(0.0, 100.0);
        let usable_floor = 3.5 + (rem_pct / 100.0) * 3.0 * tier_weight.min(1.3);
        score = score.max(usable_floor);
    } else if is_session_empty && !is_weekly_empty && !s.has_usable_banked_now {
        let resume_str = s.session_win.and_then(|w| w.resets_at).filter(|r| *r > s.now).map(|r| {
            let mins = (r - s.now).num_minutes().max(1);
            let (h, m, loc_s) = (mins / 60, mins % 60, format_local_reset_ko_en(r, ko));
            match (ko, h > 0) {
                (true, true) => format!("{h}시간 {m}분 후 ({loc_s})"), (true, false) => format!("{m}분 후 ({loc_s})"),
                (false, true) => format!("{h}h {m}m ({loc_s})"), (false, false) => format!("{m}m ({loc_s})"),
            }
        });
        let wk = s.weekly_rem.unwrap_or(0.0);
        score = 2.0;
        reasons.push(match (resume_str.as_deref(), ko) {
            (Some(rs), true) => format!("⏳ 5h 세션 0% 대기 중 — {rs} 재개 (주간 {wk:.0}% 남음)"),
            (Some(rs), false) => format!("⏳ 5h session at 0% — resumes in {rs} ({wk:.0}% weekly left)"),
            (None, true) => format!("⏳ 5h 세션 0% 대기 중 (주간 {wk:.0}% 남음)"),
            (None, false) => format!("⏳ 5h session at 0% ({wk:.0}% weekly left)"),
        });
        primary_action = Some(match (resume_str.as_deref(), ko) {
            (Some(rs), true) => (format!("{tier} — 5h 한도 대기 중 ({rs} 재개)"), format!("지금은 5h 제한으로 호출 불가합니다. {rs}에 재개되면 남은 주간 {wk:.0}%를 마저 소진하세요.")),
            (Some(rs), false) => (format!("{tier} — 5h rate-limited (resumes in {rs})"), format!("Cannot run requests until the 5h window resets in {rs}. Switch to another usable account for now.")),
            (None, true) => (format!("{tier} — 5h 한도 대기 중"), "5h 세션이 복구될 때까지 다른 가용 계정을 먼저 사용하세요.".into()),
            (None, false) => (format!("{tier} — 5h rate-limited"), "Switch to another usable account until the 5h window resets.".into()),
        });
    } else if s.has_usable_banked_now {
        score = match s.earliest_banked_hours {
            Some(hrs) if hrs <= 24.0 => (68.0 * tier_weight.min(1.25)).min(95.0),
            Some(hrs) if hrs <= 72.0 => (42.0 * tier_weight.min(1.2)).min(60.0),
            Some(_) => (11.0 * tier_weight.min(1.15)).min(14.0),
            None => 12.0,
        };
        let (n, prov) = (s.banked.len(), s.acc.provider.display_name());
        reasons.push(lfmt!(ko, ("한도 소진 → Banked Reset {n}개 즉시 발동 가능"), ("Quota empty — {n} Banked Resets ready to trigger")));
        primary_action = Some(lpair!(ko, ("{tier} — Banked Reset {n}개 즉시 발동 가능"), ("{prov} 설정에서 Banked Reset을 발동해 주간 한도를 즉시 복구하세요."), ("{tier} — {n} Banked Resets ready to trigger"), ("Trigger a Banked Reset in {prov} settings to restore full weekly quota immediately.")));
    } else if s.missing_primary_quota {
        reasons.push(loc(ko, "기본 한도 정보 없음", "Primary quota unavailable").into());
    } else if let Some(ur) = s.active_global_reset {
        score = 3.0;
        let local_s = reset_local_str(ur, ko);
        reasons.push(lfmt!(ko, ("한도 0% · 무료 공식 글로벌 리셋 대기 중 ({local_s}) — 리셋권·추가 크레딧 소모 금지!"), ("At 0% · waiting for free Official Global Reset ({local_s}) — hold Banked Resets & avoid extra credits!")));
        primary_action = Some(lpair!(ko, ("{tier} — 공식 글로벌 리셋 대기 중 ({local_s})"), ("곧 무료로 한도가 초기화됩니다. Banked Reset이나 유료 Extra Credits를 태우지 말고 기다리세요."), ("{tier} — waiting for free Global Reset ({local_s})"), ("Free reset is imminent — hold your Banked Resets and avoid burning Extra Credits.")));
    } else {
        score = 1.0;
        reasons.push(loc(ko, "현재 한도 소진됨 (리셋 대기)", "Quota exhausted (waiting for reset)").into());
    }

    if s.acc.provider == ProviderKind::Claude && s.session_mode == Session5hMode::WeeklyOnly {
        reasons.insert(1.min(reasons.len()), claude_weekly_only_reason(ko).into());
    }
    if s.acc.enabled && s.claude_cutoff_banked_count > 0 {
        reasons.push(format!("{} ({})", notes.claude_forfeit, s.claude_cutoff_banked_count));
        if let Some(hrs) = s.earliest_banked_hours.filter(|h| *h <= 168.0) {
            if s.has_usable_quota { score += if hrs <= 72.0 { 10.0 } else { 6.0 }; }
            if s.has_usable_quota || s.has_usable_banked_now {
                if s.active_global_reset.is_some_and(|ur| global_reset_within_24h(ur, s.now)) || (hrs <= 24.0 && s.sub_end_hours().is_some_and(|end| hrs < end)) {
                    if let Some((_, tip)) = &mut primary_action { tip.push(' '); tip.push_str(notes.claude_forfeit); }
                } else {
                    let tip = loc(ko, "남은 유료 주간 한도를 소진한 뒤 구독이 끝나기 전에 리셋권을 사용하세요.", "Use any remaining weekly quota, then trigger the Banked Resets before the subscription ends.");
                    primary_action = Some((notes.claude_forfeit.into(), tip.into()));
                }
            }
        }
    }
    if s.acc.enabled && s.surviving_banked_count > 0 {
        reasons.push(format!("{} ({})", notes.codex_survival, s.surviving_banked_count));
        if s.banked.iter().filter(|b| s.survives_cutoff(b)).any(|b| b.expires_at.zip(s.sub_end_at).is_some_and(|(e, end)| hours_until(e, end) <= 168.0)) {
            reasons.push(loc(ko, "구독 종료 후 7일 안에 만료되는 Codex 리셋권이 있습니다.", "At least one Codex Banked Reset expires within 7 days after the subscription ends.").into());
        }
    }
    if s.acc.enabled && s.ending_within_14d() && !s.acc.billing.extra_credits_is_prepaid && s.extra_balance > 0.0 {
        reasons.push(notes.credits_lock.into());
    }

    let (headline, action_tip) = primary_action.unwrap_or_else(|| {
        if !s.has_usable_quota {
            (loc(ko, "리셋 대기 중", "Waiting for quota reset").into(), loc(ko, "다음 리셋까지 다른 계정을 먼저 사용하세요.", "Switch to another account until the next reset window.").into())
        } else if let (Some(rem_tok), Some(rem_val)) = (est.remaining_weekly_tokens, est.remaining_weekly_value_usd) {
            let tok = format_tokens_short(rem_tok);
            lpair!(ko, ("{tier} — 예상 잔여 ~{tok} tok (주간 가치 ≈ ${rem_val:.0})"), ("{}에서 우선 사용하면 유료 쿼터 가치 손실을 가장 줄일 수 있습니다.", s.native_app_note), ("{tier} — ~{tok} tok remaining (≈ ${rem_val:.0}/wk)"), ("Cook this first in {} to maximize paid quota value.", s.native_app_note))
        } else {
            lpair!(ko, ("{tier} — 여유 한도 사용 가능"), ("{}에서 바로 작업을 시작하세요.", s.native_app_note), ("{tier} — fresh quota available"), ("Ready to cook in {}.", s.native_app_note))
        }
    });
    (score, reasons, headline, action_tip)
}

fn push_account_timeline(s: &AccountState<'_>, notes: &PolicyNotes, perks: &AccountPerksSummary, timeline: &mut Vec<TimelineEvent>) {
    let (ko, est, (_, subscription_note)) = (s.ko, s.est, notes.for_provider(s.acc.provider));
    let event = |id, kind: &str, at, days| TimelineEvent {
        provider: Some(s.acc.provider), account_id: Some(s.acc.id.clone()), account_label: s.acc.label.clone(),
        ..timeline_event(id, kind, at, days)
    };
    let weekly_value = round1(est.effective_monthly_usd / 4.33);
    let cap_tok_short = format_tokens_short(est.weekly_capacity_tokens);

    for b in s.banked {
        let (Some(at), cutoff) = (effective_banked_expiry(b), b.cutoff_by_subscription == Some(true)) else { continue };
        let Some(days) = timeline_days(at, s.now) else { continue };
        let policy = if cutoff { Some(("forfeit_on_cancel", notes.claude_forfeit)) }
            else if s.survives_cutoff(b) { Some(("survives_on_resubscribe", notes.codex_survival)) } else { None };
        timeline.push(TimelineEvent {
            title: format!("{} {}", b.label, loc(ko, "만료", "expires")),
            detail: format!("~{cap_tok_short} tok · ≈ ${weekly_value:.1}"),
            urgent: days <= if cutoff { 7.0 } else { 5.0 }, nominal_at: b.expires_at.filter(|_| cutoff),
            value_usd: Some(weekly_value), tokens: Some(est.weekly_capacity_tokens),
            policy_tag: policy.map(|(t, _)| t.into()), policy_note: policy.map(|(_, n)| n.into()),
            ..event(format!("tl-br-{}-{}", s.acc.id, b.id), "banked_expiry", at, days)
        });
    }

    if let Some(resets_at) = s.weekly_win.and_then(|w| w.resets_at).filter(|r| *r > s.now) {
        let cutoff = s.sub_end_at.filter(|at| *at < resets_at);
        let at = cutoff.unwrap_or(resets_at);
        if let Some(days) = timeline_days(at, s.now) {
            let rem = s.weekly_rem.unwrap_or_default();
            let detail = est.remaining_weekly_tokens.map(|t| format!("~{} tok", format_tokens_short(t)))
                .or_else(|| s.weekly_rem.map(|r| format!("{r:.0}%")))
                .map(|v| format!("{v} {}", loc(ko, "남음", "left"))).unwrap_or_default();
            timeline.push(TimelineEvent {
                title: (if cutoff.is_some() { loc(ko, "유료 주간 한도 종료", "Paid weekly quota ends") } else { loc(ko, "주간 쿼터 초기화", "Weekly quota reset") }).into(),
                detail, urgent: if cutoff.is_some() { days <= 3.0 && rem >= 15.0 } else { days <= 1.5 && rem >= 25.0 },
                nominal_at: cutoff.map(|_| resets_at), value_usd: est.remaining_weekly_value_usd,
                tokens: est.remaining_weekly_tokens, remaining_percent: s.weekly_rem,
                policy_tag: cutoff.map(|_| "forfeit_on_cancel".into()),
                policy_note: cutoff.map(|_| loc(ko, "주간 리셋 전에 구독이 끝나 남은 유료 주간 한도가 소멸합니다.", "The subscription ends before the weekly reset. Remaining paid weekly quota expires at that cutoff.").into()),
                ..event(format!("tl-wk-{}", s.acc.id), "weekly_reset", at, days)
            });
        }
        if let Some(end) = s.sub_end_at.filter(|e| resets_at > s.now && resets_at < *e) && let Some(days) = timeline_days(end, s.now) {
            let span_hrs = hours_until(end, resets_at).max(1.0);
            let span = if span_hrs >= 48.0 { format!("{:.1}{}", span_hrs / 24.0, loc(ko, "일", "d")) } else { format!("{span_hrs:.0}{}", loc(ko, "시간", "h")) };
            timeline.push(TimelineEvent {
                title: lfmt!(ko, ("마지막 주간 충전분 ({span})"), ("Final weekly refill ({span})")),
                detail: format!("100% · ~{cap_tok_short} tok · ≈ ${weekly_value:.0}"),
                urgent: days <= 7.0, nominal_at: Some(resets_at), value_usd: Some(weekly_value),
                tokens: Some(est.weekly_capacity_tokens), remaining_percent: Some(100.0), policy_tag: Some("forfeit_on_cancel".into()),
                policy_note: Some(lfmt!(ko, ("주간 리셋 직후 100%가 새로 충전되지만 {span} 뒤 구독이 종료되며 즉시 소멸합니다."), ("A fresh 100% weekly refill unlocks at reset, then expires {span} later when the subscription ends."))),
                ..event(format!("tl-final-{}", s.acc.id), "final_cycle", end, days)
            });
        }
    }

    if let Some(days) = s.renewal_days_left.filter(|d| (0..=35).contains(d)) {
        if let Some(at) = s.sub_end_at.filter(|at| *at >= s.now) {
            let tag = match s.acc.provider { ProviderKind::Claude => "forfeit_on_cancel", ProviderKind::Codex => "survives_on_resubscribe", ProviderKind::Antigravity => "credits_locked" };
            let has_final = s.weekly_win.and_then(|w| w.resets_at).is_some_and(|wk| wk > s.now && wk < at);
            let wk_note = if has_final { loc(ko, "리셋 후 마지막 주간 충전분이 종료 시 소멸합니다.", "The final weekly refill after reset expires at cutoff.") }
                else { loc(ko, "남은 유료 주간 한도가 소멸합니다.", "Remaining paid weekly quota expires.") };
            let cutoff_val = weekly_value * s.claude_cutoff_banked_count as f64;
            let end_val = if has_final { Some(round1(weekly_value + cutoff_val)) }
                else { est.remaining_weekly_value_usd.or_else(|| (s.claude_cutoff_banked_count > 0).then_some(0.0)).map(|v| round1(v + cutoff_val)) };
            timeline.push(TimelineEvent {
                title: loc(ko, "구독 종료", "Subscription ends").into(), detail: format!("{wk_note} {subscription_note}"),
                urgent: days <= 3, value_usd: end_val, policy_tag: Some(tag.into()), policy_note: Some(subscription_note.into()),
                ..event(format!("tl-end-{}", s.acc.id), "subscription_end", at, days as f64)
            });
        } else if s.acc.billing.auto_renew && let Some(at) = s.next_renewal_date.and_then(|d| d.and_hms_opt(12, 0, 0)).map(|dt| dt.and_utc()) {
            timeline.push(TimelineEvent {
                title: loc(ko, "구독 재결제", "Subscription renewal").into(), detail: est.tier_label.clone(),
                urgent: days <= 3, value_usd: Some(est.effective_monthly_usd), policy_tag: Some("auto_renew".into()),
                policy_note: Some(loc(ko, "다음 결제 주기가 자동으로 시작됩니다.", "Automatic billing starts the next subscription period.").into()),
                ..event(format!("tl-ren-{}", s.acc.id), "renewal", at, days as f64)
            });
        }
    }

    if let Some(at) = s.prepaid_deadline.filter(|_| s.prepaid_usd > 0.0) && let Some(days) = timeline_days(at, s.now) {
        timeline.push(TimelineEvent {
            title: loc(ko, "선불 크레딧 사용 기한", "Prepaid credit deadline").into(), detail: format!("${:.2}", s.prepaid_usd),
            urgent: days <= 7.0, value_usd: Some(s.prepaid_usd), policy_tag: Some("prepaid_at_risk".into()),
            policy_note: Some(loc(ko, "기한 전에 선불·프로모션 잔액을 사용하세요.", "Use the prepaid or promotional balance before this deadline.").into()),
            ..event(format!("tl-prepaid-{}", s.acc.id), "credit_expiry", at, days)
        });
    }
    if let Some(at) = s.sub_end_at.filter(|_| s.extra_balance > 0.0 && !s.api_balance_in_prepaid_usd()) && let Some(days) = timeline_days(at, s.now) {
        let note = if s.acc.billing.extra_credits_is_prepaid { loc(ko, "구독 종료 시 남은 크레딧이 잠깁니다.", "Unused credits lock when the subscription ends.") } else { notes.credits_lock };
        timeline.push(TimelineEvent {
            title: loc(ko, "추가 크레딧 잠김", "Extra credits lock").into(), detail: format!("{:.2}", s.extra_balance),
            policy_tag: Some("credits_locked".into()), policy_note: Some(note.into()),
            ..event(format!("tl-lock-{}", s.acc.id), "credit_expiry", at, days)
        });
    }
    if !s.subscription_ended {
        let today = s.now.with_timezone(&Local).date_naive();
        let credit_date = s.next_renewal_date.map(|d| crate::api_credits::monthly_credit_date(&s.acc.billing, d, today, true).to_string());
        timeline.extend(crate::perks::perk_credit_expiry_events(s.acc, perks, credit_date.as_deref(), s.now, ko));
        timeline.extend(crate::perks::google_api_grant_reminder_events(s.acc, perks, credit_date.as_deref(), s.now, ko));
    }
}

fn push_global_and_promo_timeline(news: &NewsSnapshot, promos: &[PromoEvent], now: DateTime<Utc>, ko: bool, timeline: &mut Vec<TimelineEvent>) {
    for ur in &news.upcoming_resets {
        let Some(target) = ur.target_at.filter(|t| *t > now) else { continue };
        let Some(days) = timeline_days(target, now) else { continue };
        let mins = (target - now).num_minutes().max(0);
        let detail = if mins < 60 { let m = mins.max(1); lfmt!(ko, ("{m}분 뒤"), ("in {m}m")) }
            else if mins < 1440 { let h = ((mins as f64 / 60.0).round() as i64).max(1); lfmt!(ko, ("{h}시간 뒤"), ("in {h}h")) }
            else { let d = (mins as f64 / 1440.0).ceil() as i64; lfmt!(ko, ("{d}일 뒤"), ("in {d}d")) };
        timeline.push(TimelineEvent {
            provider: Some(ur.provider), account_label: ur.author.clone(),
            title: loc(ko, "🚨 공식 글로벌 리셋 예고", "🚨 Official Global Reset").into(),
            detail, urgent: days <= 2.0,
            ..timeline_event(format!("tl-global-reset-{}", ur.id), "global_reset", target, days.max(0.0))
        });
    }
    for promo in promos.iter().filter(|p| p.active) {
        if let Some(exp) = promo.expires_at && let Some(days) = timeline_days(exp, now) {
            timeline.push(TimelineEvent {
                provider: promo.provider, account_label: promo.provider.map_or_else(|| "All".into(), |p| p.display_name().to_owned()),
                title: promo.title.clone(), detail: promo.description.clone(), urgent: days <= 2.0,
                ..timeline_event(format!("tl-promo-{}", promo.id), "promo_expiry", exp, days)
            });
        }
    }
}

pub fn build_dashboard(store: &PersistedStore, news: NewsSnapshot, lang: &str) -> DashboardResponse {
    let mut dashboard = build_dashboard_at(store, news, lang, Utc::now());
    #[cfg(not(test))]
    let (active_codex_id, active_claude_identity) = (crate::providers::codex::read_local_auth_credentials().and_then(|c|
        resolve_active_codex_account_id(&store.accounts, c.external_account_id.as_deref()?, crate::providers::codex::id_token_email(c.id_token.as_deref()).as_deref())), crate::providers::claude::read_active_local_full_identity());
    #[cfg(test)]
    let (active_codex_id, active_claude_identity) = (None::<String>, ActiveLocalIdentity::default());
    let active_claude_id = resolve_active_claude_account_id(&store.accounts, &active_claude_identity);
    let active_ag_id = resolve_active_antigravity_account_id(&store.accounts, crate::providers::antigravity::cached_active_local_email().as_deref());
    for acc in &mut dashboard.accounts {
        acc.is_active_local = match acc.provider {
            ProviderKind::Codex => active_codex_id.as_ref() == Some(&acc.id),
            ProviderKind::Claude => active_claude_id.as_ref() == Some(&acc.id),
            ProviderKind::Antigravity => active_ag_id.as_ref() == Some(&acc.id),
        };
    }
    dashboard
}

pub(crate) fn active_policy(policies: &[ProtectedCapacityPolicy], provider: ProviderKind, now: DateTime<Utc>) -> Option<&ProtectedCapacityPolicy> {
    policies.iter().filter(|p| p.provider == provider && p.protected_pct > 0.0 && p.protected_until.is_none_or(|end| end > now))
        .max_by(|a, b| a.protected_pct.total_cmp(&b.protected_pct))
}

fn protection_note(policy: &ProtectedCapacityPolicy, ko: bool) -> String {
    let pct = policy.protected_pct;
    if let Some(until) = policy.protected_until {
        let local = until.with_timezone(&Local);
        let time = local.format("%H:%M");
        lfmt!(ko, ("{time}까지 {pct}% 보호 중"), ("Protected {pct}% until {time}"))
    } else {
        lfmt!(ko, ("{pct}% 보호 중"), ("Protected {pct}%"))
    }
}

/// Snapshot-only scoring for replay and simulation. Local sign-in detection belongs to the live dashboard.
pub(crate) fn build_dashboard_at(store: &PersistedStore, news: NewsSnapshot, lang: &str, now: DateTime<Utc>) -> DashboardResponse {
    let (host_tz, ko) = (host_iana_tz(), lang.eq_ignore_ascii_case("ko"));
    let notes = PolicyNotes::new(ko);

    let n = store.accounts.len();
    let (mut public_accounts, mut recommendations, mut raw_scores, mut timeline) =
        (Vec::with_capacity(n), Vec::with_capacity(n), HashMap::<&str, f64>::with_capacity(n), Vec::with_capacity(n * 3));

    // Build API credit summaries once up front and reuse their `exhausted` flags per account.
    let api_credit_summaries: Vec<ApiCreditAccountSummary> = crate::api_credits::build_credit_pool(store, now).into_iter().map(|p| ApiCreditAccountSummary {
        is_active_api_credit: store.active_api_accounts.get(&p.provider).map(String::as_str) == Some(p.account_id.as_str()),
        account_id: p.account_id, provider: p.provider, has_key: p.has_key, has_admin_key: p.has_admin_key,
        monthly_allowance_usd: p.monthly_allowance_usd, spent_usd: p.spent_usd, remaining_usd: p.remaining_usd,
        balance_source: p.balance_source, live_synced_at: p.live_synced_at, resets_monthly: p.resets_monthly,
        next_expiry_iso: p.next_expiry_iso, days_until_expiry: p.days_until_expiry,
        exhausted: p.exhausted, over_allowance: p.over_allowance, verified_models: p.verified_models,
    }).collect();
    let pool_exhausted: HashMap<&str, bool> = api_credit_summaries.iter().map(|s| (s.account_id.as_str(), s.exhausted)).collect();

    let signals = NewsSignals {
        codex_prob_24h: news.codex_forecast.as_ref().and_then(|f| f.prob_24h).unwrap_or(0),
        codex_prob_48h: news.codex_forecast.as_ref().and_then(|f| f.prob_48h).unwrap_or(0),
        has_recent_codex_banked_news: news.feed_items.iter().take(4).any(|i| i.provider == Some(ProviderKind::Codex) && (contains_ascii_icase(&i.text, "banked reset") || i.is_reset_signal)),
        active_promos: store.promo_events.iter().filter(|p| p.active && !p.expires_at.is_some_and(|e| e <= now)).collect(),
    };

    let (today, cutoff_7d) = (now.with_timezone(&Local).date_naive(), (now - chrono::Duration::days(7)).format("%Y-%m-%d").to_string());
    let tier_infos: Vec<TierInfo> = store.accounts.iter().map(TierInfo::from_account).collect();
    let mut peer_sums: HashMap<(ProviderKind, &'static str, u32), (u64, u64)> = HashMap::new();
    for (acc, tier) in store.accounts.iter().zip(&tier_infos) {
        if acc.enabled && let Some(cal) = acc.profile_stats.as_ref().and_then(|s| s.calibrated_weekly_capacity) {
            let e = peer_sums.entry(tier.peer_bucket_key()).or_insert((0, 0));
            e.0 += tier.clamp_calibrated(cal);
            e.1 += 1;
        }
    }

    let (mut total_banked_resets, mut expiring_banked_resets_72h, mut expiring_banked_resets_7d) = (0, 0, 0);
    let (mut upcoming_renewals_7d, mut ending_subscriptions_7d, mut ending_subscriptions_14d) = (0, 0, 0);
    let (mut total_remaining_tokens, mut total_banked_tokens, mut total_available_tokens) = (0u64, 0u64, 0u64);
    let (mut total_remaining_weekly_value_usd, mut total_available_value_usd, mut monthly_cost_krw, mut monthly_cost_usd_sum) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);

    for (acc, &tier) in store.accounts.iter().zip(&tier_infos) {
        let (next_renewal_date, renewal_days_left) = compute_next_renewal(&acc.billing, today);
        let next_renewal_iso = next_renewal_date.map(|d| d.format("%Y-%m-%d").to_string());
        let is_non_renewing = !acc.billing.auto_renew;
        let sub_end_at = next_renewal_date.filter(|_| is_non_renewing).and_then(local_end_of_day_utc_date);
        let subscription_ended = sub_end_at.is_some_and(|at| at <= now);
        let (survival_policy, _) = notes.for_provider(acc.provider);

        let mut banked: Vec<BankedResetCredit> = acc.api_banked_resets.iter().chain(&acc.manual_banked_resets)
            .filter(|b| b.expires_at.is_none_or(|e| e > now)).cloned()
            .map(|mut b| {
                let cutoff = sub_end_at.filter(|end| acc.provider == ProviderKind::Claude && b.expires_at.is_none_or(|exp| exp > *end));
                b.survival_policy = Some(survival_policy.into());
                b.effective_expires_at = cutoff.or(b.expires_at);
                b.cutoff_by_subscription = Some(cutoff.is_some());
                b
            })
            .filter(|b| effective_banked_expiry(b).is_none_or(|e| e > now))
            .collect();
        banked.sort_by_key(effective_banked_expiry);

        let earliest_banked_hours = banked.iter().find_map(effective_banked_expiry).map(|e| hours_until(e, now));
        let claude_cutoff_banked_count = banked.iter().filter(|b| b.cutoff_by_subscription == Some(true)).count();
        let surviving_banked_count = banked.iter().filter(|b| acc.provider == ProviderKind::Codex && sub_end_at.is_some_and(|end| b.expires_at.is_none_or(|e| e > end))).count();
        let within_7d = renewal_days_left.is_some_and(|d| (0..=7).contains(&d));
        let ending_within_14d = is_non_renewing && renewal_days_left.is_some_and(|d| (0..=14).contains(&d));

        let extra_balance = acc.extra_credits_balance.unwrap_or_default().max(0.0);
        let prepaid_usd = acc.billing.manual_promo_credits_usd.unwrap_or_default().max(0.0)
            + if acc.billing.extra_credits_is_prepaid && acc.provider == ProviderKind::Claude { extra_balance } else { 0.0 };
        let manual_exp = acc.billing.manual_promo_credits_expires_at.as_deref().and_then(local_end_of_day_utc);
        let prepaid_deadline = match acc.provider { ProviderKind::Codex => manual_exp.or(sub_end_at), _ => manual_exp.into_iter().chain(sub_end_at).min() };

        let session_mode = acc.session_5h_mode();
        let mut windows = acc.windows.clone();
        if session_mode == Session5hMode::WeeklyOnly { windows.retain(|w| !is_primary_5h_window(w)); }
        let (session_elapsed, weekly_elapsed) = {
            let (sw, ww) = dashboard_windows(acc.provider, &windows, store, now);
            (sw.is_some_and(|w| w.is_elapsed_at(now)), ww.is_some_and(|w| w.is_elapsed_at(now)))
        };
        // No sync can confirm a refill for a login that stopped working, so its last known numbers stand.
        if acc.last_error.as_deref().is_some_and(is_auth_error) {
            for w in windows.iter_mut().filter(|w| w.is_elapsed_at(now)) { w.resets_at = None; }
        }
        let (session_win, weekly_win) = dashboard_windows(acc.provider, &windows, store, now);
        let session_rem = session_win.and_then(|w| w.effective_remaining_pct_at(now));
        let weekly_rem = weekly_win.and_then(|w| w.effective_remaining_pct_at(now));

        let peer_cal = peer_sums.get(&tier.peer_bucket_key()).map(|&(s, c)| s / c);
        let token_est = build_token_estimate(
            acc, tier, weekly_win, session_win, &banked, store.usage_ledger.get(&acc.id),
            now, &cutoff_7d, subscription_ended, sub_end_at, prepaid_usd, prepaid_deadline, peer_cal,
        );

        if acc.enabled {
            total_banked_resets += banked.len();
            for hrs in banked.iter().filter_map(effective_banked_expiry).map(|e| hours_until(e, now)) {
                if hrs <= 72.0 { expiring_banked_resets_72h += 1; }
                if hrs <= 168.0 { expiring_banked_resets_7d += 1; }
            }
            upcoming_renewals_7d += usize::from(within_7d && acc.billing.auto_renew);
            ending_subscriptions_7d += usize::from(within_7d && is_non_renewing);
            ending_subscriptions_14d += usize::from(ending_within_14d);
            total_remaining_tokens = total_remaining_tokens.saturating_add(token_est.remaining_weekly_tokens.unwrap_or(0));
            total_banked_tokens = total_banked_tokens.saturating_add(token_est.banked_reset_tokens);
            total_available_tokens = total_available_tokens.saturating_add(token_est.total_available_tokens.unwrap_or(0));
            total_remaining_weekly_value_usd += token_est.remaining_weekly_value_usd.unwrap_or(0.0);
            total_available_value_usd += token_est.total_available_value_usd.unwrap_or(0.0);
            if let Some(cost) = acc.billing.monthly_cost {
                if is_krw(acc.billing.currency.as_deref()) { monthly_cost_krw += cost } else { monthly_cost_usd_sum += cost }
            } else if token_est.effective_monthly_usd > 0.0 { monthly_cost_usd_sum += token_est.effective_monthly_usd; }
        }

        let (is_session_empty, is_weekly_empty) = (session_rem.is_some_and(|r| r <= 1.0), weekly_rem.is_some_and(|r| r <= 1.0));
        let missing_primary_quota = if windows.is_empty() {
            acc.last_error.is_some() || (acc.source != AccountSource::Manual && acc.last_synced_at.is_some())
        } else {
            session_win.is_none() && weekly_win.is_none() && (session_mode == Session5hMode::WeeklyOnly || windows.iter().any(is_scoped_secondary_window))
        };
        let has_usable_quota = !subscription_ended && !is_session_empty && !is_weekly_empty && !missing_primary_quota;
        let active_global_reset = news.upcoming_resets.iter().find(|ur| {
            ur.provider == acc.provider && match (ur.target_at, ur.end_at) {
                (Some(t), _) => t > now && sub_end_at.is_none_or(|end| t < end),
                (None, Some(end)) => end > now && sub_end_at.is_none_or(|s| end < s), (None, None) => false,
            }
        });
        let global_24h = active_global_reset.is_some_and(|ur| global_reset_within_24h(ur, now));
        let weekly_12h = weekly_win.and_then(|w| w.resets_at).is_some_and(|r| r > now && (r - now).num_minutes() <= 12 * 60);
        let claude_cutoff_soon = claude_cutoff_banked_count > 0 && sub_end_at.is_some_and(|at| hours_until(at, now) <= 48.0);
        let has_usable_banked_now = !subscription_ended && !global_24h && banked.iter().any(|b| {
            let exhausted = session_win.filter(|_| is_session_empty).into_iter().chain(weekly_win.filter(|_| is_weekly_empty));
            if b.usable_now == Some(false) || !credit_clears_exhausted_windows(acc.provider, b, exhausted) { false }
            else if is_weekly_empty { !weekly_elapsed && (!weekly_12h || (claude_cutoff_soon && b.cutoff_by_subscription == Some(true))) }
            else if is_session_empty { !session_elapsed && !weekly_elapsed && b.usable_now == Some(true) && effective_banked_expiry(b).is_some_and(|e| hours_until(e, now) <= 24.0) }
            else { false }
        });
        let native_app_note = match acc.native_app_note.as_deref().map(str::trim) {
            None | Some("" | "Codex 앱 / CLI" | "Antigravity 앱 (Neon / Claude)" | "Claude Code / 웹") => acc.provider.default_native_app().to_owned(),
            Some(custom) => custom.to_owned(),
        };

        let state = AccountState {
            acc, now, ko, session_mode, session_win, weekly_win, session_rem, weekly_rem,
            banked: &banked, est: &token_est, next_renewal_date,
            renewal_days_left, sub_end_at, subscription_ended, earliest_banked_hours,
            claude_cutoff_banked_count, surviving_banked_count, extra_balance, prepaid_usd, prepaid_deadline,
            has_usable_quota, has_usable_banked_now, missing_primary_quota, active_global_reset, native_app_note: &native_app_note,
        };

        let (mut raw_score, mut reasons, mut headline, mut action_tip) = score_account(&state, &notes, &signals);
        let policy = active_policy(&store.protected_capacity, acc.provider, now);
        let protected_pct = policy.map_or(0.0, |p| p.protected_pct);
        let policy_note = policy.map(|p| protection_note(p, ko));
        let remaining = weekly_rem.or(session_rem);
        let eligible_remaining_pct = policy.and(remaining).map(|rem| (rem - protected_pct).max(0.0));
        if let Some(note) = &policy_note {
            reasons.push(note.clone());
            if let (Some(rem), Some(eligible)) = (remaining, eligible_remaining_pct) {
                // Scale the unrounded sort key as well as the displayed score.
                raw_score *= if rem > 0.0 { eligible / rem } else { 0.0 };
                if eligible == 0.0 {
                    headline = note.clone();
                    action_tip = loc(ko, "보호된 한도입니다. 다른 계정을 사용하세요.", "Capacity reserved. Use another account.").into();
                }
            }
        }
        raw_scores.insert(acc.id.as_str(), raw_score);
        let score = raw_score.clamp(0.0, 100.0);
        let rounded_score = round1(score);
        let urgency = if score >= 65.0 { "critical" } else if score >= 40.0 { "high" } else if score >= 20.0 { "medium" } else { "low" };
        let task_tags = if acc.task_tags.is_empty() { acc.provider.default_task_tags() } else { acc.task_tags.clone() };
        let perks = crate::perks::resolve_account_perks(acc, store.default_country.as_deref(), host_tz, None, ko);
        if acc.enabled { push_account_timeline(&state, &notes, &perks, &mut timeline); }

        if acc.enabled && (has_usable_quota || has_usable_banked_now) {
            recommendations.push(BurnRecommendation {
                rank: 0, account_id: acc.id.clone(), provider: acc.provider, provider_name: acc.provider.display_name().to_owned(),
                label: acc.label.clone(), email: acc.email.clone(), tier_label: token_est.tier_label.clone(),
                native_app_note: native_app_note.clone(), task_tags: task_tags.clone(), score: rounded_score,
                urgency: urgency.to_owned(), headline, action_tip, reasons: reasons.clone(),
                session_remaining: session_rem, session_5h_mode: Some(session_mode), weekly_remaining: weekly_rem,
                remaining_weekly_tokens: token_est.remaining_weekly_tokens, total_available_tokens: token_est.total_available_tokens,
                remaining_weekly_value_usd: token_est.remaining_weekly_value_usd, total_available_value_usd: token_est.total_available_value_usd,
                banked_count: banked.len(), earliest_banked_expiry_hours: earliest_banked_hours,
                renewal_days_left, auto_renew: acc.billing.auto_renew,
                subscription_cutoff_risk: ending_within_14d && !subscription_ended, surviving_banked_count,
                protected_pct, eligible_remaining_pct, policy_note,
            });
        }

        sort_windows_for_display(&mut windows);
        public_accounts.push(PublicAccount {
            id: acc.id.clone(), provider: acc.provider, provider_name: acc.provider.display_name().to_owned(),
            source: acc.source, label: acc.label.clone(), email: acc.email.clone(),
            external_account_id: acc.credentials.as_ref().and_then(|c| c.external_account_id.clone()),
            plan: acc.plan.clone().or_else(|| acc.billing.plan_name.clone()),
            native_app_note, preferred_browser: acc.preferred_browser.clone(), task_tags,
            billing: acc.billing.clone(), next_renewal_iso, renewal_days_left, banked_resets: banked,
            earliest_banked_expiry_hours: earliest_banked_hours, windows, session_5h_mode: Some(session_mode),
            extra_credits_balance: acc.extra_credits_balance, token_estimate: token_est, perks,
            api_credit_vault: store.api_credit_vaults.get(&acc.id).cloned().map(|mut v| {
                v.exhausted = if !v.has_key { false }
                    else if let Some(&ex) = pool_exhausted.get(acc.id.as_str()) { ex }
                    else { crate::api_credits::is_vault_exhausted_for_account(acc, store, &v, now) };
                v
            }),
            last_synced_at: acc.last_synced_at, last_error: acc.last_error.clone(),
            has_credentials: acc.credentials.is_some(), is_active_local: false,
            is_active_api_credit: store.active_api_accounts.get(&acc.provider).map(String::as_str) == Some(acc.id.as_str()),
            enabled: acc.enabled, burn_score: rounded_score, burn_reasons: reasons,
        });
    }
    drop(pool_exhausted);

    let cmp = |a_id: &str, a_s: f64, b_id: &str, b_s: f64| {
        let (ar, br) = (raw_scores.get(a_id).copied().unwrap_or(a_s), raw_scores.get(b_id).copied().unwrap_or(b_s));
        br.partial_cmp(&ar).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b_s.partial_cmp(&a_s).unwrap_or(std::cmp::Ordering::Equal))
    };
    recommendations.sort_by(|a, b| cmp(&a.account_id, a.score, &b.account_id, b.score));
    for (i, rec) in recommendations.iter_mut().enumerate() { rec.rank = i + 1; }
    public_accounts.sort_by(|a, b| cmp(&a.id, a.burn_score, &b.id, b.burn_score));

    push_global_and_promo_timeline(&news, &store.promo_events, now, ko, &mut timeline);
    timeline.sort_by_key(|e| e.at);

    DashboardResponse {
        generated_at: now,
        summary: DashboardSummary {
            total_accounts: public_accounts.len(), total_banked_resets, expiring_banked_resets_72h,
            expiring_banked_resets_7d, upcoming_renewals_7d, ending_subscriptions_7d, ending_subscriptions_14d,
            total_remaining_tokens, total_banked_tokens, total_available_tokens,
            total_remaining_weekly_value_usd: round1(total_remaining_weekly_value_usd),
            total_available_value_usd: round1(total_available_value_usd),
            monthly_cost_krw, monthly_cost_usd: round1(monthly_cost_usd_sum),
        },
        recommendations, timeline, accounts: public_accounts, news,
        promo_events: store.promo_events.clone(), notifications: store.notifications.clone(),
        auto_start_5h: store.auto_start_5h.clone(), auto_redeem_banked: store.auto_redeem_banked.clone(),
        auto_failover: store.auto_failover.clone(),
        keep_awake_for_banked_redeem: false, auto_failover_codex: store.auto_failover_enabled(ProviderKind::Codex),
        menu_bar_mode: if store.menu_bar_mode.is_empty() { "overall".into() } else { store.menu_bar_mode.clone() },
        sync_interval_mins: match store.sync_interval_mins { 5 | 10 | 15 | 30 => store.sync_interval_mins, _ => 10 },
        service_status: Vec::new(), default_country: store.default_country.clone(),
        resolved_default_country: crate::perks::resolve_default_country(store.default_country.as_deref(), host_tz).to_owned(),
        active_api_accounts: store.active_api_accounts.clone(), api_credit_summaries,
        unread_notifications_count: 0,
        protected_capacity: store.protected_capacity.iter()
            .filter(|p| p.protected_pct > 0.0 && p.protected_until.is_none_or(|u| u > now))
            .cloned()
            .collect(),
        bots_active_runs: None,
        bots_pending_needs_you: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProviderKind::{Antigravity, Claude, Codex};
    use chrono::Duration;

    fn qw(id: &str, label: &str, rem: f64, secs: u64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
        QuotaWindow { id: id.into(), label: label.into(), remaining_percent: Some(rem), used_percent: Some(100.0 - rem), window_seconds: Some(secs), resets_at, extra_note: None }
    }
    fn make_account_at(now: DateTime<Utc>, id: &str, provider: ProviderKind, plan: &str, wk_rem: f64, wk_hrs: i64, banked_hrs: &[i64]) -> AccountRecord {
        AccountRecord {
            id: id.into(), provider, source: AccountSource::OAuth, label: id.into(), email: None, plan: Some(plan.into()),
            native_app_note: None, preferred_browser: None, task_tags: vec![], billing: BillingInfo::default(), manual_banked_resets: vec![],
            api_banked_resets: banked_hrs.iter().enumerate().map(|(i, h)| BankedResetCredit {
                id: format!("br-{i}"), label: "Banked Reset".into(), expires_at: Some(now + Duration::hours(*h)),
                source: "codex_api".into(), grant_id: None, usable_now: None, use_requires_limit: None,
                effective_expires_at: None, cutoff_by_subscription: None, survival_policy: None, clears: vec![],
            }).collect(),
            windows: vec![qw("weekly", "Weekly (7d)", wk_rem, 604_800, Some(now + Duration::hours(wk_hrs)))],
            extra_credits_balance: None, profile_stats: None, last_synced_at: Some(now), last_error: None, enabled: true, credentials: None, claimed_perks: vec![],
        }
    }
    fn make_account(id: &str, p: ProviderKind, plan: &str, wk_rem: f64, wk_hrs: i64, banked: &[i64]) -> AccountRecord { make_account_at(Utc::now(), id, p, plan, wk_rem, wk_hrs, banked) }
    fn policy_now() -> DateTime<Utc> { local_end_of_day_utc("2030-05-10").unwrap() }

    #[test]
    fn protected_capacity_scales_score_then_releases_at_the_deadline() {
        let now = policy_now();
        let mut store = PersistedStore { accounts: vec![
            make_account_at(now, "urgent", Codex, "Pro", 80.0, 3, &[]),
            make_account_at(now, "other", Claude, "Pro", 70.0, 96, &[]),
        ], ..Default::default() };
        let build = |store: &PersistedStore, lang| build_dashboard_at(store, NewsSnapshot::default(), lang, now);
        let before = build(&store, "en");
        let first = &before.recommendations[0];
        assert_eq!(first.account_id, "urgent");
        assert!(first.policy_note.is_none());
        let until = now + Duration::hours(1);
        store.protected_capacity.push(serde_json::from_value(serde_json::json!({
            "provider": "codex", "protected_pct": 40.0, "protected_until": until
        })).unwrap());
        let partial = build(&store, "en");
        let rec = &partial.recommendations[0];
        assert_eq!((rec.protected_pct, rec.eligible_remaining_pct), (40.0, Some(40.0)));
        assert!(rec.score < first.score && rec.score > 0.0);
        assert!(rec.policy_note.as_deref().unwrap().contains("Protected 40% until"));
        store.protected_capacity[0].protected_pct = 90.0;
        let protected = build(&store, "ko");
        assert_eq!(protected.recommendations[0].account_id, "other");
        let last = &protected.recommendations[1];
        assert_eq!((last.score, last.eligible_remaining_pct), (0.0, Some(0.0)));
        assert!(last.policy_note.as_deref().unwrap().contains("까지 90% 보호 중"));
        let released = build_dashboard_at(&store, NewsSnapshot::default(), "en", until);
        assert_eq!(released.recommendations[0].account_id, "urgent");
        assert!(released.recommendations[0].policy_note.is_none());
    }
    fn billing_iso(days: i64) -> String { (policy_now().with_timezone(&Local).date_naive() + Duration::days(days)).to_string() }
    fn ending(p: ProviderKind, days: i64, resets: &[i64]) -> AccountRecord {
        let mut acc = make_account_at(policy_now(), p.as_str(), p, "Plus", 50.0, 192, resets);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some(billing_iso(days));
        acc
    }
    fn policy_dashboard(accounts: Vec<AccountRecord>, lang: &str) -> DashboardResponse {
        build_dashboard_at(&PersistedStore { accounts, ..Default::default() }, NewsSnapshot::default(), lang, policy_now())
    }
    fn dash_ko(accounts: Vec<AccountRecord>, resets: Vec<UpcomingGlobalReset>) -> DashboardResponse {
        build_dashboard(&PersistedStore { accounts, ..Default::default() }, NewsSnapshot { upcoming_resets: resets, ..Default::default() }, "ko")
    }
    fn event<'a>(d: &'a DashboardResponse, acc: &str, kind: &str) -> &'a TimelineEvent {
        d.timeline.iter().find(|e| e.account_id.as_deref() == Some(acc) && e.kind == kind).unwrap()
    }
    fn reset_signal(id: &str, provider: ProviderKind, target_at: Option<DateTime<Utc>>, end_at: Option<DateTime<Utc>>) -> UpcomingGlobalReset {
        UpcomingGlobalReset { id: id.into(), provider, author: "Tibo (@thsottiaux)".into(), summary: "Scheduled reset".into(), url: None, target_at, end_at, announced_at: None, confidence: 95, signal_type: "scheduled".into() }
    }
    fn session_window(id: &str, rem: f64) -> QuotaWindow { qw(id, "Session (5h)", rem, 18_000, Some(policy_now() + Duration::hours(5))) }
    fn ultra_with_fable(weekly: f64, fable: f64) -> AccountRecord {
        let mut acc = make_account_at(policy_now(), "ultra", Claude, "Ultra", weekly, 139, &[]);
        acc.billing.monthly_cost = Some(200.0);
        acc.windows.insert(0, QuotaWindow { id: "seven_day_overage_included".into(), label: "Fable Weekly".into(), remaining_percent: Some(fable), used_percent: Some(100.0 - fable), ..acc.windows[0].clone() });
        acc
    }
    fn claude_login(id: &str) -> AccountRecord { let mut a = make_account(id, Claude, "Pro", 75.0, 48, &[]); a.email = Some("user@example.test".into()); a }
    fn antigravity_login(id: &str) -> AccountRecord { let mut a = make_account(id, Antigravity, "Ultra", 75.0, 48, &[]); a.email = Some("  User@example.test ".into()); a }
    fn local_identity() -> ActiveLocalIdentity { ActiveLocalIdentity { account_uuid: Some("12345678-1234-4234-8234-123456789abc".into()), email: Some("USER@example.test".into()), ..Default::default() } }
    fn creds(v: serde_json::Value) -> Option<AccountCredentials> { Some(serde_json::from_value(v).unwrap()) }

    #[test]
    fn perk_country_and_claims_preserve_burn_scores_and_recommendation_order() {
        use serde_json::json;
        let run = |country: &str, claimed: bool| {
            let now = policy_now();
            let (mut codex, mut claude) = (make_account_at(now, "codex", Codex, "Pro 200", 80.0, 48, &[24]), make_account_at(now, "claude", Claude, "Ultra", 45.0, 96, &[]));
            codex.billing.next_renewal_date = Some(billing_iso(3));
            claude.billing.next_renewal_date = Some(billing_iso(5));
            if claimed { codex.claimed_perks.push("openai_api_credits".into()); claude.claimed_perks.push("claude_api_credits".into()); }
            build_dashboard_at(&PersistedStore { accounts: vec![claude, codex], default_country: Some(country.into()), ..Default::default() }, NewsSnapshot::default(), "en", now)
        };
        let base = run("US", false);
        assert_eq!(base.recommendations.len(), 2);
        for (country, claimed) in [("KR", false), ("US", true), ("KR", true)] {
            let d = run(country, claimed);
            assert_eq!((d.resolved_default_country.as_str(), json!(d.summary), json!(d.recommendations), d.accounts.len()), (country, json!(base.summary), json!(base.recommendations), base.accounts.len()));
            for (a, o) in d.accounts.iter().zip(&base.accounts) {
                assert_eq!((&a.id, a.burn_score.to_bits(), json!(a.token_estimate), a.perks.effective_country.as_str()), (&o.id, o.burn_score.to_bits(), json!(o.token_estimate), country));
                assert_eq!(a.perks.items.iter().find(|p| p.category == "api_credits").unwrap().claimed, claimed);
            }
        }
    }

    #[test]
    fn perk_credit_expiry_uses_the_renewal_and_only_monthly_credits() {
        let mut store = PersistedStore { default_country: Some("US".into()), ..Default::default() };
        for (id, p, plan, days) in [("codex", Codex, "Pro 200", 2), ("claude", Claude, "Ultra", 35), ("google", Antigravity, "20 TB", 7), ("ended", Codex, "Pro 200", 0), ("disabled", Claude, "Ultra", 2)] {
            let mut acc = make_account_at(policy_now(), id, p, plan, 50.0, 96, &[]);
            acc.enabled = id != "disabled";
            acc.billing.auto_renew = id != "ended";
            acc.billing.next_renewal_date = Some(billing_iso(days));
            store.accounts.push(acc);
        }
        let d = build_dashboard_at(&store, NewsSnapshot::default(), "en", policy_now());
        for (id, perk, days, val) in [("codex", "openai_api_credits", 2, Some(200.0)), ("claude", "claude_api_credits", 4, Some(200.0)), ("google", "google_flow_credits", 7, None)] {
            let (e, date) = (event(&d, id, "perk_credit_expiry"), billing_iso(days));
            assert_eq!((&e.id, e.at, e.value_usd), (&format!("tl-perk-{id}-{perk}-{date}"), local_end_of_day_utc(&date).unwrap(), val));
        }
        assert_eq!(d.accounts.iter().find(|a| a.id == "google").unwrap().perks.monthly_api_credit_usd, 40.0);
        assert_eq!(d.timeline.iter().filter(|e| e.kind == "perk_credit_expiry").count(), 3);

        // The 35-day cutoff applies to the credit deadline itself, before any subscription dates are considered.
        let claude = &store.accounts[1];
        let perks = &d.accounts.iter().find(|a| a.id == claude.id).unwrap().perks;
        let reminders = |days| crate::perks::perk_credit_expiry_events(claude, perks, Some(&billing_iso(days)), policy_now(), false);
        assert_eq!(reminders(35)[0].at, local_end_of_day_utc(&billing_iso(35)).unwrap());
        assert!(reminders(36).is_empty());
    }

    #[test]
    fn yearly_renewal_stays_separate_from_monthly_perk_deadlines_through_expiry_day() {
        let expiry = local_end_of_day_utc("2027-08-15").unwrap();
        let mut store = PersistedStore { default_country: Some("US".into()), ..Default::default() };
        for (id, provider, plan) in [("codex", Codex, "Pro 200"), ("google", Antigravity, "20 TB")] {
            let mut acc = make_account_at(expiry, id, provider, plan, 50.0, 96, &[]);
            acc.billing.next_renewal_date = Some("2027-09-15".into());
            store.accounts.push(acc);
        }
        for days in [5, 2, 0] {
            let now = expiry - Duration::days(days);
            let dash = build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
            assert_eq!(event(&dash, "codex", "perk_credit_expiry").at, expiry);
            assert_eq!(event(&dash, "google", "perk_grant_expiry").at, expiry);
            if days == 5 {
                assert!(!dash.timeline.iter().any(|e| e.kind == "renewal"));
            } else {
                assert_eq!(event(&dash, "codex", "renewal").at.date_naive().to_string(), "2027-09-15");
            }
            assert_eq!(dash.accounts[0].next_renewal_iso.as_deref(), Some("2027-09-15"));
            assert_eq!(dash.accounts[0].renewal_days_left, Some(31 + days));
        }
    }

    #[test]
    fn day_only_no_renew_stays_ended_after_the_displayed_date() {
        let mut acc = make_account("manual", Claude, "Pro", 80.0, 96, &[]);
        acc.source = AccountSource::Manual;
        acc.billing.renewal_day = Some(31);
        let today = Local::now().date_naive();
        let end = compute_next_renewal(&acc.billing, today).0.unwrap();
        assert_eq!(acc.billing.next_renewal_from_day(NaiveDate::from_ymd_opt(2028, 2, 1).unwrap()), NaiveDate::from_ymd_opt(2028, 2, 29));
        acc.billing.apply_edit(Some(false), None);
        assert_eq!(acc.billing.next_renewal_date, Some(end.to_string()));
        let after = local_end_of_day_utc_date(end).unwrap() + Duration::hours(12);
        let dash = build_dashboard_at(&PersistedStore { accounts: vec![acc.clone()], ..Default::default() }, NewsSnapshot::default(), "en", after);
        assert_eq!((dash.accounts[0].renewal_days_left, dash.summary.total_available_tokens), (Some(-1), 0));
        assert!(dash.recommendations.is_empty());
        acc.billing.apply_edit(Some(true), None);
        let later = after.with_timezone(&Local).date_naive();
        let displayed = compute_next_renewal(&acc.billing, later).0.unwrap();
        assert!(displayed > end);
        acc.billing.apply_edit_at(Some(false), None, later);
        assert_eq!(acc.billing.next_renewal_date, Some(displayed.to_string()));
        let dash = build_dashboard_at(&PersistedStore { accounts: vec![acc], ..Default::default() }, NewsSnapshot::default(), "en", after);
        assert!(dash.summary.total_available_tokens > 0 && !dash.recommendations.is_empty());
    }

    #[test]
    fn a_new_renewal_day_replaces_only_the_date_the_old_day_gave() {
        let today = NaiveDate::from_ymd_opt(2027, 1, 10).unwrap();
        let saved = |renewing| BillingInfo {
            renewal_day: Some(15), next_renewal_date: Some("2027-01-15".into()), auto_renew: renewing, manual_auto_renew: true, ..Default::default()
        };
        let edit = |renewing: bool, day: Option<u8>, date: &str| {
            let mut billing = saved(renewing);
            billing.apply_edit_at(None, Some(BillingInfo { renewal_day: day, next_renewal_date: Some(date.into()), ..Default::default() }), today);
            (compute_next_renewal(&billing, today).0.map(|d| d.to_string()), billing.next_renewal_date)
        };
        let on = |shown: &str, stored: Option<&str>| (Some(shown.to_string()), stored.map(str::to_string));
        assert_eq!(edit(false, Some(20), "2027-01-15"), on("2027-01-20", Some("2027-01-20")));
        assert_eq!(edit(true, Some(20), "2027-01-15"), on("2027-01-20", None));
        // A date chosen in the same edit, or an unchanged day, stays.
        assert_eq!(edit(false, Some(20), "2027-01-28"), on("2027-01-28", Some("2027-01-28")));
        assert_eq!(edit(false, Some(15), "2027-01-15"), on("2027-01-15", Some("2027-01-15")));
        // So does the date when only the day is cleared: no new day replaces it.
        for renewing in [false, true] {
            assert_eq!(edit(renewing, None, "2027-01-15"), on("2027-01-15", Some("2027-01-15")));
        }
        let mut chosen = BillingInfo { next_renewal_date: Some("2027-03-01".into()), ..saved(false) };
        chosen.apply_edit_at(None, Some(BillingInfo { renewal_day: Some(20), ..chosen.clone() }), today);
        assert_eq!(chosen.next_renewal_date.as_deref(), Some("2027-03-01"));
    }

    #[test]
    fn cancellation_only_replaces_a_past_date_on_a_renewing_monthly_plan() {
        let today = NaiveDate::from_ymd_opt(2027, 1, 16).unwrap();
        for (day, date, renewing, expected) in [
            (Some(15), "2027-01-15", true, "2027-02-15"),
            (Some(15), "2027-03-01", true, "2027-03-01"),
            (Some(15), "2027-01-16", true, "2027-01-16"),
            (None, "2027-01-15", true, "2027-01-15"),
            (Some(15), "2027-01-15", false, "2027-01-15"),
        ] {
            let mut billing = BillingInfo { renewal_day: day, next_renewal_date: Some(date.into()), auto_renew: renewing, ..Default::default() };
            billing.apply_edit_at(Some(false), None, today);
            assert_eq!(billing.next_renewal_date.as_deref(), Some(expected));
        }
        // The editor always sends its date: an untouched one is outdated, a typed one is the real end.
        for (sent, expected) in [("2027-01-15", "2027-02-15"), ("2027-01-10", "2027-01-10")] {
            let mut billing = BillingInfo { renewal_day: Some(15), next_renewal_date: Some("2027-01-15".into()), ..Default::default() };
            let edit = BillingInfo { next_renewal_date: Some(sent.into()), ..billing.clone() };
            billing.apply_edit_at(Some(false), Some(edit), today);
            assert_eq!(billing.next_renewal_date.as_deref(), Some(expected));
        }
    }

    #[test]
    fn local_billing_deadline_uses_2359_and_rejects_invalid_dates() {
        assert_eq!(local_end_of_day_utc("2030-05-10").unwrap().with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string(), "2030-05-10 23:59:00");
        assert!(local_end_of_day_utc("2030-02-30").is_none());
        let mut acc = ending(Claude, 2, &[600]);
        acc.billing.next_renewal_date = None;
        let d = policy_dashboard(vec![acc], "en");
        let b = &d.accounts[0].banked_resets[0];
        assert_eq!((b.effective_expires_at, b.cutoff_by_subscription, d.recommendations[0].subscription_cutoff_risk), (b.expires_at, Some(false), false));
    }

    #[test]
    fn final_quota_boost_uses_day_and_remaining_percent_thresholds() {
        let tw = 1.0 + 0.1_f64.ln_1p() * 0.45;
        for (days, rem, pts) in [(2, 10.0, 42.0), (5, 15.0, 28.0), (10, 25.0, 15.0)] {
            let mut acc = ending(Antigravity, days, &[]);
            acc.windows[0].remaining_percent = Some(rem);
            let d = policy_dashboard(vec![acc.clone()], "en");
            let est = &d.accounts[0].token_estimate;
            let vpts = if est.remaining_weekly_value_usd.unwrap() > 1.0 { est.daily_burn_target_usd.unwrap() * 1.1 } else { 0.0 };
            let exp = round1(vpts + pts * tw);
            assert_eq!(d.recommendations[0].score, exp);
            acc.windows[0].remaining_percent = Some(rem - 1.0);
            assert!(policy_dashboard(vec![acc], "en").recommendations[0].score < exp);
        }
    }

    #[test]
    fn end_warning_preserves_more_urgent_reset_actions() {
        assert!(policy_dashboard(vec![ending(Codex, 2, &[5])], "en").recommendations[0].headline.contains("Banked Reset expires in 5h"));
        let store = PersistedStore { accounts: vec![ending(Claude, 3, &[600])], ..Default::default() };
        let news = NewsSnapshot { upcoming_resets: vec![reset_signal("urgent", Claude, Some(policy_now() + Duration::hours(6)), None)], ..Default::default() };
        let rec = &build_dashboard_at(&store, news, "en", policy_now()).recommendations[0];
        assert!(rec.headline.contains("Official Global Reset") && rec.action_tip.contains("forfeited"));
    }

    #[test]
    fn claude_forfeiture_moves_expiry_value_and_priority_to_the_cutoff() {
        let claude = ending(Claude, 3, &[25 * 24]);
        let (nominal, cutoff) = (claude.api_banked_resets[0].expires_at, local_end_of_day_utc(&billing_iso(3)).unwrap());
        let mut ren = claude.clone();
        ren.id = "renewing".into(); ren.billing.auto_renew = true;
        let d = policy_dashboard(vec![ren, claude], "en");
        let (rec, acc) = (&d.recommendations[0], &d.accounts[0]);
        assert_eq!((rec.account_id.as_str(), rec.rank, rec.subscription_cutoff_risk, rec.auto_renew), ("claude", 1, true, false));
        assert!(rec.headline.contains("forfeited"));
        let b = &acc.banked_resets[0];
        assert_eq!((b.survival_policy.as_deref(), b.cutoff_by_subscription, b.expires_at, b.effective_expires_at), (Some("forfeited_on_cancel"), Some(true), nominal, Some(cutoff)));
        assert_eq!((d.summary.expiring_banked_resets_7d, d.summary.expiring_banked_resets_72h, acc.earliest_banked_expiry_hours), (1, usize::from(hours_until(cutoff, policy_now()) <= 72.0), Some(hours_until(cutoff, policy_now()))));
        let est = &acc.token_estimate;
        assert_eq!((est.expiring_banked_7d_count, est.expiring_banked_7d_tokens), (1, est.weekly_capacity_tokens));
        let e = event(&d, "claude", "banked_expiry");
        assert_eq!((e.at, e.nominal_at, e.policy_tag.as_deref(), e.tokens, e.value_usd), (cutoff, nominal, Some("forfeit_on_cancel"), Some(est.weekly_capacity_tokens), Some(est.expiring_banked_7d_value_usd)));
        assert!(e.urgent && e.policy_note.as_ref().unwrap().contains("forfeited"));
        let e = event(&d, "renewing", "banked_expiry");
        assert_eq!((Some(e.at), e.nominal_at, e.policy_tag.as_deref()), (nominal, None, None));
    }

    #[test]
    fn codex_weekly_quota_ends_but_inventory_survives_until_nominal_expiry() {
        let acc = ending(Codex, 2, &[8 * 24]);
        let (nominal, reset_at) = (acc.api_banked_resets[0].expires_at, acc.windows[0].resets_at);
        let mut ren = acc.clone();
        ren.id = "renewing".into(); ren.billing.auto_renew = true;
        let d = policy_dashboard(vec![ren, acc], "en");
        let rec = &d.recommendations[0];
        assert_eq!((rec.account_id.as_str(), rec.surviving_banked_count), ("codex", 1));
        assert!(rec.score > d.recommendations[1].score && rec.action_tip.contains("weekly quota") && rec.action_tip.contains("Resubscribe") && rec.reasons.iter().any(|r| r.contains("within 7 days after")));
        let b = &d.accounts[0].banked_resets[0];
        assert_eq!((b.survival_policy.as_deref(), b.effective_expires_at, b.cutoff_by_subscription, d.summary.expiring_banked_resets_7d), (Some("survives_on_resubscribe"), nominal, Some(false), 0));
        let (e, end, wk) = (event(&d, "codex", "banked_expiry"), event(&d, "codex", "subscription_end"), event(&d, "codex", "weekly_reset"));
        assert_eq!((Some(e.at), e.nominal_at, e.policy_tag.as_deref()), (nominal, None, Some("survives_on_resubscribe")));
        assert!(end.detail.contains("inventory") && wk.urgent && wk.policy_note.as_ref().unwrap().contains("before the weekly reset"));
        assert_eq!((wk.at, wk.nominal_at, wk.policy_tag.as_deref(), wk.remaining_percent, wk.tokens, wk.value_usd), (end.at, reset_at, Some("forfeit_on_cancel"), Some(50.0), rec.remaining_weekly_tokens, rec.remaining_weekly_value_usd));
    }

    #[test]
    fn antigravity_weekly_quota_expires_and_banked_resets_lock_at_subscription_end() {
        let acc = ending(Antigravity, 5, &[600]);
        let mut ren = acc.clone();
        ren.id = "renewing".into(); ren.billing.auto_renew = true;
        let d = policy_dashboard(vec![ren, acc], "ko");
        let (rec, b, end) = (&d.recommendations[0], &d.accounts[0].banked_resets[0], event(&d, "antigravity", "subscription_end"));
        assert_eq!((rec.provider, rec.auto_renew, rec.surviving_banked_count), (Antigravity, false, 0));
        assert!(rec.score > d.recommendations[1].score && rec.headline.contains("구독 종료") && end.detail.contains("주간 한도") && end.detail.contains("잠깁니다"));
        assert_eq!((b.survival_policy.as_deref(), b.effective_expires_at, b.cutoff_by_subscription, event(&d, "antigravity", "weekly_reset").at), (Some("locked_on_cancel"), b.expires_at, Some(false), end.at));
    }

    #[test]
    fn postpaid_cap_has_zero_burn_points_and_prepaid_usd_uses_the_effective_deadline() {
        let acc = ending(Claude, 4, &[]);
        let base = policy_dashboard(vec![acc.clone()], "en").recommendations[0].score;
        let mut api = acc.clone();
        api.extra_credits_balance = Some(20.0);
        let d = policy_dashboard(vec![api.clone()], "en");
        let locked = event(&d, "claude", "credit_expiry");
        assert_eq!((d.recommendations[0].score, locked.policy_tag.as_deref(), locked.urgent, locked.value_usd), (base, Some("credits_locked"), false, None));
        assert!(d.recommendations[0].reasons.iter().any(|r| r.contains("postpaid")));

        api.billing.extra_credits_is_prepaid = true;
        api.billing.manual_promo_credits_usd = Some(10.0);
        api.billing.manual_promo_credits_expires_at = Some(billing_iso(20));
        let d = policy_dashboard(vec![api], "en");
        assert!((d.recommendations[0].score - base - (10.0 + 4.0_f64.ln() * 5.0)).abs() <= 0.1);
        let e = event(&d, "claude", "credit_expiry");
        assert_eq!((e.policy_tag.as_deref(), e.at, e.urgent, e.value_usd), (Some("prepaid_at_risk"), event(&d, "claude", "subscription_end").at, true, Some(30.0)));

        let mut manual = acc;
        manual.billing.manual_promo_credits_usd = Some(10.0);
        manual.billing.manual_promo_credits_expires_at = Some(billing_iso(1));
        let d = policy_dashboard(vec![manual], "ko");
        assert!((d.recommendations[0].score - base - (18.0 + 2.0_f64.ln() * 8.0)).abs() <= 0.1);
        let e = event(&d, "claude", "credit_expiry");
        assert_eq!((Some(e.at), e.policy_tag.as_deref()), (local_end_of_day_utc(&billing_iso(1)), Some("prepaid_at_risk")));
        assert!(e.policy_note.as_ref().unwrap().contains("선불"));
    }

    #[test]
    fn codex_prepaid_units_and_manual_dollars_keep_their_own_units_and_dates() {
        let mut acc = ending(Codex, 2, &[]);
        let base = policy_dashboard(vec![acc.clone()], "en").recommendations[0].score;
        acc.extra_credits_balance = Some(500.0);
        acc.billing.extra_credits_is_prepaid = true;
        let d = policy_dashboard(vec![acc.clone()], "en");
        assert_eq!((d.recommendations[0].score, event(&d, "codex", "credit_expiry").value_usd), (base + 6.0, None));
        acc.billing.manual_promo_credits_usd = Some(12.0);
        acc.billing.manual_promo_credits_expires_at = Some(billing_iso(20));
        let d = policy_dashboard(vec![acc], "en");
        let p = d.timeline.iter().find(|e| e.policy_tag.as_deref() == Some("prepaid_at_risk")).unwrap();
        assert_eq!((d.recommendations[0].score, Some(p.at), p.urgent, p.value_usd), (base, local_end_of_day_utc(&billing_iso(20)), false, Some(12.0)));
    }

    #[test]
    fn empty_claude_can_trigger_a_forfeitable_reset_even_near_weekly_refill() {
        let mut acc = ending(Claude, 1, &[600]);
        acc.windows[0].remaining_percent = Some(0.0);
        acc.windows[0].resets_at = Some(policy_now() + Duration::hours(6));
        let d = policy_dashboard(vec![acc.clone()], "en");
        assert_eq!(d.recommendations.len(), 1);
        assert!(d.recommendations[0].headline.contains("forfeited"));
        acc.api_banked_resets[0].usable_now = Some(false);
        assert!(policy_dashboard(vec![acc.clone()], "en").recommendations.is_empty());
        acc.api_banked_resets[0].usable_now = Some(true);
        acc.billing.auto_renew = true;
        assert!(policy_dashboard(vec![acc], "en").recommendations.is_empty());
    }

    #[test]
    fn effective_inventory_handles_open_ended_expired_and_same_instant_resets() {
        let mut claude = ending(Claude, 2, &[600, -12, 9, 600]);
        let cutoff = local_end_of_day_utc(&billing_iso(2));
        claude.api_banked_resets[0].expires_at = None;
        claude.api_banked_resets[3].expires_at = cutoff;
        let mut codex = claude.clone();
        codex.id = "codex".into(); codex.provider = Codex;
        let d = policy_dashboard(vec![claude, codex], "en");
        let inv = &d.accounts.iter().find(|a| a.id == "claude").unwrap().banked_resets;
        assert_eq!((inv.len(), inv[0].id.as_str(), inv[0].cutoff_by_subscription, inv[1].effective_expires_at, inv[1].cutoff_by_subscription, inv[2].cutoff_by_subscription), (3, "br-2", Some(false), cutoff, Some(true), Some(false)));
        let rec = d.recommendations.iter().find(|r| r.account_id == "codex").unwrap();
        assert_eq!(rec.surviving_banked_count, 1);
        assert!(!rec.reasons.iter().any(|r| r.contains("within 7 days after")));
    }

    #[test]
    fn ended_subscriptions_keep_surviving_inventory_out_of_available_quota() {
        let accounts = [Claude, Codex, Antigravity].map(|p| { let mut a = ending(p, -1, &[600]); a.billing.renewal_day = Some(20); a });
        let d = policy_dashboard(accounts.into(), "en");
        assert!(d.recommendations.is_empty() && d.summary.total_banked_tokens > 0 && d.timeline.iter().all(|e| e.kind == "banked_expiry"));
        assert_eq!((d.summary.total_banked_resets, d.summary.total_available_tokens, d.summary.total_remaining_weekly_value_usd, d.summary.total_available_value_usd), (2, 0, 0.0, 0.0));
        for a in d.accounts {
            assert_eq!((a.banked_resets.len(), a.token_estimate.remaining_weekly_tokens, a.token_estimate.total_available_tokens), (usize::from(a.provider != Claude), Some(0), Some(0)));
        }
    }

    #[test]
    fn calendar_counters_and_35_day_timeline_include_only_eligible_events() {
        let mut store = PersistedStore::default();
        for (i, day) in [7, 8, 14, 15, 35, 36].into_iter().enumerate() {
            let mut acc = ending(Codex, day, &[35 * 24, 35 * 24 + 1]);
            acc.id = format!("end-{i}");
            store.accounts.push(acc);
        }
        let (mut disabled, mut ren) = (ending(Claude, 1, &[1]), ending(Antigravity, 7, &[]));
        disabled.enabled = false; ren.billing.auto_renew = true;
        store.accounts.extend([disabled, ren]);
        let mut news = NewsSnapshot::default();
        for hours in [35 * 24, 35 * 24 + 1, -1] {
            let (id, at) = (hours.to_string(), Some(policy_now() + Duration::hours(hours)));
            news.upcoming_resets.push(reset_signal(&id, Claude, at, None));
            store.promo_events.push(PromoEvent { id, provider: None, title: "fixture".into(), description: String::new(), event_type: "fixture".into(), starts_at: None, expires_at: at, url: None, active: true });
        }
        let d = build_dashboard_at(&store, news, "en", policy_now());
        assert_eq!((d.summary.upcoming_renewals_7d, d.summary.ending_subscriptions_7d, d.summary.ending_subscriptions_14d), (1, 1, 3));
        for (k, c) in [("renewal", 1), ("subscription_end", 5), ("banked_expiry", 6), ("promo_expiry", 1), ("global_reset", 1)] {
            assert_eq!(d.timeline.iter().filter(|e| e.kind == k).count(), c, "{k}");
        }
        assert!(d.timeline.iter().all(|e| (0.0..=35.0).contains(&e.days_from_now)) && d.timeline.windows(2).all(|p| p[0].at <= p[1].at));
        assert_eq!(event(&d, "antigravity", "renewal").policy_tag.as_deref(), Some("auto_renew"));
    }

    #[test]
    fn active_antigravity_matches_a_single_enabled_email_case_insensitively() {
        let mut disabled = antigravity_login("disabled");
        disabled.enabled = false;
        let mut accounts = [disabled, claude_login("claude"), antigravity_login("local")];
        assert_eq!(resolve_active_antigravity_account_id(&accounts, Some(" user@EXAMPLE.test ")).as_deref(), Some("local"));
        for email in [None, Some(" "), Some("other@example.test")] { assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None); }
        assert_eq!(resolve_active_antigravity_account_id(&accounts[..2], Some("user@example.test")).as_deref(), Some("disabled"), "the CLI still bills it");
        for a in &mut accounts { a.enabled = false; }
        assert!(resolve_active_antigravity_account_id(&accounts, Some("user@example.test")).is_some(), "disabled twice is still disabled");
    }

    #[test]
    fn active_antigravity_prefers_one_credentialed_row_and_vetoes_ties() {
        let (email, mut local) = (Some("user@example.test"), antigravity_login("local"));
        local.source = AccountSource::LocalAuto;
        let mut accounts = [local, antigravity_login("oauth")];
        assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None);
        accounts[1].credentials = creds(serde_json::json!({"access_token": "example"}));
        for _ in 0..2 { assert_eq!(resolve_active_antigravity_account_id(&accounts, email).as_deref(), Some("oauth")); accounts.reverse(); }
        accounts[0].credentials = accounts[1].credentials.clone();
        assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None);
    }

    #[test]
    fn active_claude_single_enabled_match() {
        let (mut disabled, mut codex) = (claude_login("disabled"), claude_login("codex"));
        disabled.enabled = false; codex.provider = Codex;
        let accounts = [disabled, codex, claude_login("local")];
        assert_eq!(resolve_active_claude_account_id(&accounts, &local_identity()).as_deref(), Some("local"));
        assert_eq!(resolve_active_claude_account_id(&accounts[..2], &local_identity()).as_deref(), Some("disabled"), "the CLI still bills it");
    }

    #[test]
    fn ambiguous_claude_identity_has_no_active_row() {
        assert_eq!(resolve_active_claude_account_id(&[claude_login("local"), claude_login("other")], &local_identity()), None);
    }

    #[test]
    fn claude_uuid_beats_email_only_in_either_order() {
        let id = "claude-oauth-12345678-1234-4234-8234-123456789abc";
        let mut accounts = [claude_login("local"), claude_login(id), claude_login("other")];
        for _ in 0..3 { assert_eq!(resolve_active_claude_account_id(&accounts, &local_identity()).as_deref(), Some(id)); accounts.rotate_left(1); }
    }

    #[test]
    fn claude_uuid_beats_local_default_in_the_same_organization() {
        let mut active = local_identity();
        active.org_uuid = Some("org-a".into());
        let id = format!("claude-oauth-{}", active.account_uuid.as_deref().unwrap());
        let (mut local, mut oauth) = (claude_login("claude-local-default"), claude_login(&id));
        local.source = AccountSource::LocalAuto;
        local.credentials = creds(serde_json::json!({"external_account_id": "org-a"}));
        oauth.credentials = local.credentials.clone();
        let mut accounts = [local, oauth];
        for _ in 0..2 { assert_eq!(resolve_active_claude_account_id(&accounts, &active).as_ref(), Some(&id)); accounts.reverse(); }
    }

    #[test]
    fn claude_ultra_and_legacy_plan_names_share_a_baseline() {
        for plan in ["Ultra", "Max 20x", "Max 20×", "$200"] { assert_eq!(infer_tier_baseline(Claude, Some(plan), None), ("Ultra", 200.0, 4_000_000_000)); }
        for plan in ["Max 5x", "Max 5×"] { assert_eq!(infer_tier_baseline(Claude, Some(plan), None), ("Max 5x", 100.0, 1_200_000_000)); }
    }

    #[test]
    fn codex_and_google_plan_aliases_match_peer_and_token_baselines() {
        for (provider, aliases, tier, usd, weekly) in [
            (Codex, &["Pro 100", "100", "$100", "prolite", "Pro Lite", "pro_lite"][..], "Pro 100", 100, 3_500_000_000),
            (Codex, &["Pro", "Pro 200", "pro"], "Pro", 200, 7_000_000_000),
            (Codex, &["Pro Max", "Pro 20×", "promax"], "Pro Max", 500, 18_000_000_000),
            (Codex, &["Business", "team", "self_serve_business_prolite"], "Business", 30, 1_200_000_000),
            (Codex, &["Go", "ChatGPT Go"], "Go", 8, 300_000_000),
            (Codex, &["ongoing"], "Plus/Pro", 20, 700_000_000),
            (Antigravity, &["20 TB", "20tb", "Ultra 5×", "Max", "100"], "AI Ultra 5x", 100, 3_200_000_000),
            (Antigravity, &["30 TB", "30tb", "Ultra 20×"], "AI Ultra 20x", 200, 5_500_000_000),
            (Antigravity, &["Ultra 30TB 250"], "AI Ultra", 250, 6_000_000_000),
            (Antigravity, &["Ultra", "200"], "AI Ultra", 200, 5_500_000_000),
            (Antigravity, &["AI Plus", "Google AI Plus"], "AI Plus", 5, 250_000_000),
            (Antigravity, &["Plus"], "AI Pro", 20, 800_000_000),
        ] {
            for &plan in aliases {
                let acc = make_account_at(policy_now(), "fixture", provider, plan, 50.0, 96, &[]);
                assert_eq!(peer_calibration_key(&acc), (provider, tier, usd, weekly), "{plan}");
                let est = &policy_dashboard(vec![acc], "en").accounts[0].token_estimate;
                assert_eq!((est.tier_label.as_str(), est.weekly_capacity_tokens), (format!("{tier} · ${usd}").as_str(), weekly), "{plan}");
            }
        }
    }

    #[test]
    fn claude_shared_organization_breaks_only_unambiguous_ties() {
        let mut active = local_identity();
        active.org_uuid = Some("org-a".into());
        let mut org = claude_login("organization");
        org.credentials = creds(serde_json::json!({"external_account_id": "org-a"}));
        let mut accounts = vec![claude_login("email"), org.clone()];
        assert_eq!(resolve_active_claude_account_id(&accounts, &active).as_deref(), Some("organization"));
        org.id = "another-in-org".into();
        accounts.push(org);
        assert_eq!(resolve_active_claude_account_id(&accounts, &active), None);
    }

    #[test]
    fn imminent_weekly_reset_outranks_distant_banked_resets() {
        let d = dash_ko(vec![
            make_account("codex-promax", Codex, "Pro Max", 69.0, 97, &[296, 360]),
            make_account("codex-pro", Codex, "Pro", 96.0, 161, &[296, 360]),
            make_account("claude-max5x", Claude, "Max 5x", 70.0, 38, &[]),
            make_account("ag-ultra", Antigravity, "Google AI Ultra", 99.0, 154, &[]),
        ], vec![]);
        let order: Vec<&str> = d.recommendations.iter().map(|r| r.account_id.as_str()).collect();
        assert_eq!(order, ["claude-max5x", "codex-promax", "codex-pro", "ag-ultra"]);
    }

    #[test]
    fn urgent_banked_reset_outranks_imminent_weekly_reset() {
        let d = dash_ko(vec![make_account("codex-pro", Codex, "Pro", 80.0, 140, &[20]), make_account("claude-max5x", Claude, "Max 5x", 70.0, 38, &[])], vec![]);
        assert_eq!(d.recommendations[0].account_id, "codex-pro");
    }

    #[test]
    fn five_hour_bottleneck_boosts_weekly_urgency() {
        let missing = make_account_at(policy_now(), "missing", Claude, "Max 5x", 53.0, 18, &[]);
        let mut capped = missing.clone();
        capped.id = "capped".into(); capped.windows.push(session_window("five_hour", 100.0));
        let d = policy_dashboard(vec![capped, missing, make_account_at(policy_now(), "ultra", Claude, "Ultra", 53.0, 18, &[])], "ko");
        let rec = |id: &str| d.recommendations.iter().find(|r| r.account_id == id).unwrap();
        let (capped, missing, ultra) = (rec("capped"), rec("missing"), rec("ultra"));
        assert_eq!((capped.session_remaining, capped.session_5h_mode, missing.session_remaining, missing.session_5h_mode), (Some(100.0), Some(Session5hMode::Capped), None, Some(Session5hMode::Capped)));
        assert!(capped.reasons.iter().any(|r| r.contains("5h 한도 병목")) && capped.score > missing.score + 10.0 && !missing.reasons.iter().any(|r| r.contains("5h")));
        assert_eq!((ultra.session_remaining, ultra.session_5h_mode, ultra.reasons[1].as_str()), (None, Some(Session5hMode::WeeklyOnly), "5h 제한 없음 · 주간 한도만 적용"));
        assert!(!ultra.headline.contains("대기") && !ultra.reasons.iter().any(|r| r.contains("병목") || r.contains("대기")));
    }

    #[test]
    fn ultra_card_uses_aggregate_weekly_for_value_score_and_availability() {
        for fable in [95.0, 0.0] {
            let r = &policy_dashboard(vec![ultra_with_fable(96.0, fable)], "en").recommendations[0];
            assert_eq!((r.tier_label.as_str(), r.weekly_remaining, r.remaining_weekly_value_usd, r.remaining_weekly_tokens, r.score, r.session_5h_mode, r.session_remaining, r.reasons[1].as_str()), ("Ultra · $200", Some(96.0), Some(44.3), Some(3_840_000_000), 8.4, Some(Session5hMode::WeeklyOnly), None, "No 5h limit · weekly cap only"));
        }
        let ex = policy_dashboard(vec![ultra_with_fable(0.0, 95.0)], "en");
        assert!(ex.recommendations.is_empty() && ex.accounts[0].token_estimate.remaining_weekly_tokens == Some(0));
    }

    #[test]
    fn ultra_ignores_stale_manual_session_even_near_weekly_reset() {
        let mut ultra = ultra_with_fable(96.0, 95.0);
        ultra.windows[1].resets_at = Some(policy_now() + Duration::hours(18));
        let clean = policy_dashboard(vec![ultra.clone()], "en");
        for rem in [0.0, 55.0] {
            let mut stale = ultra.clone();
            stale.windows.push(session_window("manual-session", rem));
            let r = &policy_dashboard(vec![stale], "en").recommendations[0];
            assert_eq!((r.session_5h_mode, r.session_remaining, r.score, &r.reasons), (Some(Session5hMode::WeeklyOnly), None, clean.recommendations[0].score, &clean.recommendations[0].reasons));
        }
    }

    #[test]
    fn unnamed_200_dollar_claude_uses_ultra_baseline() {
        let mut acc = ultra_with_fable(96.0, 95.0);
        acc.plan = None;
        let est = &policy_dashboard(vec![acc], "en").accounts[0].token_estimate;
        assert_eq!((est.tier_label.as_str(), est.weekly_capacity_tokens), ("Ultra · $200", 4_000_000_000));
    }

    #[test]
    fn scoped_only_and_synced_empty_windows_do_not_supply_general_quota() {
        let mut acc = ultra_with_fable(96.0, 0.0);
        acc.windows.truncate(1);
        assert!(policy_dashboard(vec![acc.clone()], "en").recommendations.is_empty());
        acc.windows.clear();
        assert!(policy_dashboard(vec![acc.clone()], "en").recommendations.is_empty());
        acc.source = AccountSource::Manual;
        assert_eq!(policy_dashboard(vec![acc.clone()], "en").recommendations.len(), 1);
        acc.source = AccountSource::OAuth; acc.last_synced_at = None;
        assert_eq!(policy_dashboard(vec![acc], "en").recommendations.len(), 1);
    }

    #[test]
    fn five_hour_bottleneck_uses_subscription_end_before_a_distant_weekly_reset() {
        let mut capped = make_account_at(policy_now(), "capped", Claude, "Max 5x", 96.0, 139, &[]);
        capped.windows.push(session_window("five_hour", 100.0));
        capped.billing.next_renewal_date = Some(billing_iso(1));
        let ren = policy_dashboard(vec![capped.clone()], "en");
        capped.billing.auto_renew = false;
        let end = policy_dashboard(vec![capped], "en");
        let has_bn = |d: &DashboardResponse| d.recommendations[0].reasons.iter().any(|r| r.contains("5h cap bottleneck"));
        assert!(!has_bn(&ren) && has_bn(&end) && end.recommendations[0].reasons.iter().any(|r| r.contains("slots before subscription end")));
    }

    #[test]
    fn upcoming_official_global_reset_pushes_provider_to_top_priority() {
        let now = Utc::now();
        let d = dash_ko(
            vec![make_account("claude-max5x", Claude, "Max 5x", 50.0, 20, &[]), make_account("codex-promax", Codex, "Pro Max", 65.0, 96, &[264]), make_account("ag-ultra", Antigravity, "Google AI Ultra", 95.0, 140, &[])],
            vec![reset_signal("sig-tibo-1", Codex, Some(now + Duration::hours(10)), Some(now + Duration::hours(11)))],
        );
        assert_eq!(d.recommendations[0].account_id, "codex-promax");
        assert!(d.recommendations[0].headline.contains("공식 글로벌 리셋") && d.timeline.iter().any(|e| e.kind == "global_reset"));
    }

    #[test]
    fn global_reset_value_at_risk_beats_routine_5h_window_even_at_low_pct_on_high_tier() {
        let now = Utc::now();
        let (mut claude, mut agy) = (make_account("claude-max5x", Claude, "Max 5x", 98.0, 157, &[198, 250, 300, 350]), make_account("ag-ultra", Antigravity, "AI Ultra", 74.0, 134, &[]));
        claude.windows.push(qw("five_hour", "Session (5h)", 94.0, 18_000, Some(now + Duration::minutes(133))));
        agy.windows.push(qw("five_hour", "Gemini Session (5h)", 92.0, 18_000, Some(now + Duration::minutes(106))));
        let d = dash_ko(
            vec![claude, make_account("codex-pro", Codex, "Pro", 38.0, 158, &[247, 300]), agy, make_account("codex-promax", Codex, "Pro Max", 19.0, 157, &[246, 300])],
            vec![reset_signal("sig-tibo-eod", Codex, Some(now + Duration::hours(17)), Some(now + Duration::hours(17)))],
        );
        let order: Vec<(&str, f64)> = d.recommendations.iter().map(|r| (r.account_id.as_str(), r.score)).collect();
        assert_eq!((order[0].0, order[1].0), ("codex-promax", "codex-pro"));
        assert!(order[1].1 > order[2].1 + 15.0, "{order:?}");
    }

    #[test]
    fn five_hour_rate_limited_claude_never_outranks_usable_antigravity() {
        let now = Utc::now();
        let mut claude = make_account("claude-max5x", Claude, "Max 5x", 31.0, 6, &[214, 2300]);
        claude.windows.push(qw("five_hour", "Session (5h)", 0.0, 18_000, Some(now + Duration::hours(3))));
        let d = dash_ko(
            vec![claude, make_account("codex-promax", Codex, "Pro Max", 0.0, 64, &[264, 580]), make_account("ag-ultra", Antigravity, "AI Ultra", 91.0, 151, &[])],
            vec![reset_signal("sig-tibo-live", Codex, Some(now + Duration::minutes(50)), Some(now + Duration::minutes(110)))],
        );
        assert_eq!(d.recommendations[0].account_id, "ag-ultra");
        assert!(!d.recommendations.iter().any(|r| r.account_id == "claude-max5x") && d.accounts.iter().find(|a| a.id == "claude-max5x").unwrap().burn_score <= 5.0);
    }

    #[test]
    fn expired_global_reset_stops_boosting_once_target_passes() {
        let now = Utc::now();
        let d = dash_ko(
            vec![make_account("claude-max5x", Claude, "Max 5x", 50.0, 18, &[]), make_account("codex-promax", Codex, "Pro Max", 95.0, 160, &[])],
            vec![reset_signal("sig-past", Codex, Some(now - Duration::minutes(15)), Some(now + Duration::minutes(45)))],
        );
        assert_eq!(d.recommendations[0].account_id, "claude-max5x");
        assert!(!d.timeline.iter().any(|e| e.kind == "global_reset"));
    }

    #[test]
    fn antigravity_dual_pool_stays_usable_when_secondary_pool_has_quota() {
        let now = Utc::now();
        let mut agy = make_account("ag-ultra", Antigravity, "AI Ultra", 0.0, 120, &[]);
        agy.windows = vec![
            qw("agy-0-0-session", "Gemini Session (5h)", 0.0, 18_000, Some(now + Duration::hours(2))),
            qw("agy-0-1-weekly", "Gemini Weekly (7d)", 0.0, 604_800, Some(now + Duration::hours(120))),
            qw("agy-1-0-session", "Claude (3P) Session (5h)", 100.0, 18_000, None),
            qw("agy-1-1-weekly", "Claude (3P) Weekly (7d)", 75.0, 604_800, Some(now + Duration::hours(36))),
        ];
        let d = dash_ko(vec![agy], vec![]);
        assert_eq!((d.recommendations.len(), d.recommendations[0].account_id.as_str(), d.recommendations[0].weekly_remaining), (1, "ag-ultra", Some(75.0)));
    }

    #[test]
    fn antigravity_dual_pool_prefers_gemini_only_while_session_is_usable() {
        let now = Utc::now();
        let (gem_r, cld_r) = (now + Duration::hours(65), now + Duration::hours(130));
        for gem_5h in [88.4, 0.0] {
            let mut agy = make_account("ag-ultra", Antigravity, "Google AI Ultra", 0.0, 120, &[]);
            agy.windows = vec![
                qw("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", 54.0, 604_800, Some(gem_r)),
                qw("agy-0-1-gemini-5h", "Gemini Session (5h)", gem_5h, 18_000, Some(now + Duration::hours(2))),
                qw("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", 100.0, 604_800, Some(cld_r)),
                qw("agy-1-1-3p-5h", "Claude (3P) Session (5h)", 100.0, 18_000, Some(now + Duration::hours(2))),
            ];
            let d = dash_ko(vec![agy], vec![]);
            let (rem, reset) = if gem_5h > 1.0 { (54.0, gem_r) } else { (100.0, cld_r) };
            assert_eq!(d.recommendations[0].weekly_remaining, Some(rem));
            let wk = event(&d, "ag-ultra", "weekly_reset");
            assert_eq!((wk.remaining_percent, wk.at, d.accounts[0].token_estimate.burn_plan.as_ref().unwrap().deadline_at), (Some(rem), reset, Some(reset)));
        }
    }

    #[test]
    fn universal_burn_pace_synthesizes_from_usage_ledger_for_claude() {
        let now = Utc::now();
        let mut store = PersistedStore { accounts: vec![make_account("claude-max5x", Claude, "Max 5x", 50.0, 48, &[])], ..Default::default() };
        store.usage_ledger.insert("claude-max5x".into(), AccountUsageLedger {
            provider: Claude, last_weekly_used_pct: Some(50.0), last_weekly_resets_at: Some(now + Duration::hours(48)),
            seed_used_pct: 0.0, seed_window_resets_at: None,
            daily_deltas: vec![
                DailyQuotaDelta { date: (now - Duration::days(2)).format("%Y-%m-%d").to_string(), used_pct_delta: 12.0 },
                DailyQuotaDelta { date: (now - Duration::days(1)).format("%Y-%m-%d").to_string(), used_pct_delta: 18.0 },
            ],
        });
        let pace = build_dashboard(&store, NewsSnapshot::default(), "ko").accounts[0].token_estimate.burn_pace.as_ref().unwrap().clone();
        assert!(pace.daily_history.len() == 2 && pace.avg_daily_tokens > 0);
    }

    #[test]
    fn burn_plan_computes_peak_daily_pressure_and_codex_conditional_split() {
        let mut non_ren = make_account("codex-ending", Codex, "Pro Max", 30.0, 96, &[14 * 24, 21 * 24]);
        non_ren.billing.auto_renew = false;
        non_ren.billing.next_renewal_date = Some((Utc::now().with_timezone(&Local).date_naive() + Duration::days(5)).format("%Y-%m-%d").to_string());
        let d = dash_ko(vec![non_ren, make_account("codex-renewing", Codex, "Pro Max", 98.0, 120, &[]), make_account("claude-banked-soon", Claude, "Max 5x", 100.0, 164, &[38])], vec![]);
        let bp = |id: &str| d.accounts.iter().find(|a| a.id == id).unwrap().token_estimate.burn_plan.as_ref().unwrap();
        let (bp1, bp2, bp3) = (bp("codex-ending"), bp("codex-renewing"), bp("claude-banked-soon"));
        assert_eq!((bp1.deadline_kind.as_deref(), bp2.deadline_kind.as_deref(), bp3.deadline_kind.as_deref(), bp1.banked_included, bp3.banked_included), (Some("subscription_end"), Some("weekly_reset"), Some("banked_expiry"), 2, 1));
        assert!((145.0..=156.0).contains(&bp1.firm_usd) && (225.0..=236.0).contains(&bp1.conditional_usd) && (bp1.must_burn_usd - (bp1.firm_usd + bp1.conditional_usd)).abs() <= 0.2);
        assert!(bp1.pressure_usd_per_day > bp2.pressure_usd_per_day * 1.6 && d.recommendations[0].account_id == "codex-ending");
    }

    #[test]
    fn final_cycle_emitted_when_weekly_reset_precedes_subscription_end() {
        let mut acc = make_account("codex-final", Codex, "Pro Max", 30.0, 96, &[]);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some((Utc::now().with_timezone(&Local).date_naive() + Duration::days(5)).format("%Y-%m-%d").to_string());
        let d = dash_ko(vec![acc], vec![]);
        let fc = event(&d, "codex-final", "final_cycle");
        assert_eq!(fc.policy_tag.as_deref(), Some("forfeit_on_cancel"));
        assert!(fc.nominal_at.unwrap() < fc.at && fc.value_usd.is_some_and(|v| (110.0..120.0).contains(&v)));
        let (bp, end) = (d.accounts[0].token_estimate.burn_plan.as_ref().unwrap(), event(&d, "codex-final", "subscription_end"));
        assert_eq!((bp.deadline_kind.as_deref(), bp.deadline_at, bp.must_burn_tokens > d.accounts[0].token_estimate.weekly_capacity_tokens), (Some("subscription_end"), Some(fc.at), true));
        assert!((bp.firm_usd - end.value_usd.unwrap() - d.accounts[0].token_estimate.remaining_weekly_value_usd.unwrap()).abs() <= 0.2);
    }

    #[test]
    fn burn_pace_counts_zero_usage_days_and_respects_subscription_end() {
        let now = policy_now();
        let mut acc = make_account_at(now, "codex-pace", Codex, "Pro", 80.0, 120, &[]);
        acc.billing.custom_weekly_tokens = Some(1_000_000_000);
        acc.profile_stats = Some(UsageProfileStats { daily_tokens_7d: vec![DailyTokenBucket { date: (now - Duration::days(6)).date_naive().to_string(), tokens: 700_000_000 }], ..Default::default() });
        let pace = |a: &AccountRecord| policy_dashboard(vec![a.clone()], "en").accounts[0].token_estimate.burn_pace.clone();
        let p = pace(&acc).unwrap();
        assert_eq!((p.avg_daily_tokens, p.status.as_str(), p.projected_waste_tokens), (100_000_000, "under_burning", 300_000_000));
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some(billing_iso(2));
        let p = pace(&acc).unwrap();
        assert!((390_000_000..=410_000_000).contains(&p.required_daily_tokens) && p.projected_waste_tokens >= 590_000_000, "{p:?}");
        let mut ended = ending(Codex, -1, &[]);
        (ended.billing.renewal_day, ended.profile_stats) = (Some(20), acc.profile_stats.clone());
        assert!(pace(&ended).is_none());
    }

    #[test]
    fn global_reset_with_only_end_at_needs_a_near_end_before_subscription_cutoff() {
        let now = policy_now();
        let at = |h: Option<i64>| h.map(|h| now + Duration::hours(h));
        let r = |t, e| global_reset_within_24h(&reset_signal("s", Codex, at(t), at(e)), now);
        assert_eq!((r(None, Some(72)), r(None, Some(20)), r(None, Some(-1)), r(Some(10), None), r(None, None)), (false, true, false, true, false));
        let boosted = |acc: AccountRecord| {
            let news = NewsSnapshot { upcoming_resets: vec![reset_signal("s", Codex, None, at(Some(72)))], ..Default::default() };
            build_dashboard_at(&PersistedStore { accounts: vec![acc], ..Default::default() }, news, "en", now).recommendations.iter().flat_map(|r| &r.reasons).any(|r| r.contains("Official Global Reset"))
        };
        assert!(boosted(make_account_at(now, "codex", Codex, "Pro", 60.0, 120, &[])) && !boosted(ending(Codex, 1, &[])));
    }

    #[test]
    fn krw_currency_matching_is_trimmed_case_insensitive_at_1450() {
        let mut b = BillingInfo { monthly_cost: Some(29_000.0), currency: Some(" krw ".into()), ..Default::default() };
        assert_eq!(monthly_cost_usd(&b), Some(20.0));
        b.currency = Some("₩".into());
        assert_eq!(monthly_cost_usd(&b), Some(20.0));
    }

    #[test]
    fn peer_calibration_shares_weekly_capacity_within_same_tier_and_price() {
        let mut cal_pm = make_account("pm-cal", Codex, "Pro Max", 30.0, 96, &[]);
        cal_pm.profile_stats = Some(UsageProfileStats { calibrated_weekly_capacity: Some(9_500_000_000), ..Default::default() });
        let d = dash_ko(vec![cal_pm, make_account("pm-new", Codex, "Pro Max", 98.0, 120, &[]), make_account("pro-200", Codex, "Pro", 80.0, 100, &[])], vec![]);
        let est = |id: &str| &d.accounts.iter().find(|a| a.id == id).unwrap().token_estimate;
        assert_eq!((est("pm-cal").estimation_source.as_str(), est("pm-new").estimation_source.as_str(), est("pro-200").estimation_source.as_str(), est("pm-new").weekly_capacity_tokens), ("calibrated", "peer_calibrated", "tier_baseline", est("pm-cal").weekly_capacity_tokens));
    }

    #[test]
    fn dashboard_projection_normalizes_cached_window_order_across_antigravity_and_codex() {
        let now = policy_now();
        let mut agy = make_account_at(now, "ag-cached", Antigravity, "AI Ultra", 77.0, 43, &[]);
        agy.windows = vec![
            qw("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", 77.0, 604_800, Some(now + Duration::hours(43))),
            qw("agy-0-1-gemini-session", "Gemini Session (5h)", 100.0, 18_000, None),
            qw("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", 80.0, 604_800, Some(now + Duration::hours(90))),
            qw("agy-1-1-3p-session", "Claude (3P) Session (5h)", 95.0, 18_000, Some(now + Duration::hours(3))),
        ];
        let mut codex = make_account_at(now, "cdx-spark", Codex, "Plus", 60.0, 80, &[]);
        codex.windows = vec![
            qw("codex-primary", "Session (5h)", 85.0, 18_000, Some(now + Duration::hours(2))),
            qw("codex-secondary", "Weekly (7d)", 60.0, 604_800, Some(now + Duration::hours(80))),
            qw("codex-add-0-p", "Codex Spark Session", 100.0, 18_000, None),
            qw("codex-add-0-s", "Codex Spark Weekly", 90.0, 604_800, Some(now + Duration::hours(80))),
        ];

        let d = policy_dashboard(vec![agy, codex], "ko");
        let agy_card = d.accounts.iter().find(|a| a.id == "ag-cached").unwrap();
        assert_eq!(
            agy_card.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec!["Gemini Session (5h)", "Gemini Weekly (7d)", "Claude (3P) Session (5h)", "Claude (3P) Weekly (7d)"],
        );
        let cdx_card = d.accounts.iter().find(|a| a.id == "cdx-spark").unwrap();
        assert_eq!(
            cdx_card.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec!["Session (5h)", "Weekly (7d)", "Codex Spark Session", "Codex Spark Weekly"],
        );
    }
}
