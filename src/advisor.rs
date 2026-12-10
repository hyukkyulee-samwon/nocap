use crate::models::*;
use crate::providers::claude::{ActiveLocalIdentity, matches_active_local_identity};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};

pub fn local_tz_short() -> String {
    local_tz_short_for_offset(Local::now().offset().local_minus_utc())
}

pub fn local_tz_short_for_offset(offset_secs: i32) -> String {
    if let Ok(link) = std::fs::read_link("/etc/localtime") {
        let s = link.to_string_lossy();
        if let Some((_, iana)) = s.rsplit_once("zoneinfo/") {
            match iana {
                "Asia/Seoul" => return "KST".into(),
                "Asia/Tokyo" => return "JST".into(),
                "Asia/Shanghai" | "Asia/Chongqing" | "Asia/Harbin" | "Asia/Taipei" => {
                    return "CST".into();
                }
                "Asia/Hong_Kong" => return "HKT".into(),
                "Asia/Singapore" => return "SGT".into(),
                "Asia/Bangkok" | "Asia/Ho_Chi_Minh" => return "ICT".into(),
                "Asia/Jakarta" => return "WIB".into(),
                "Asia/Kolkata" | "Asia/Calcutta" => return "IST".into(),
                "Asia/Manila" => return "PHT".into(),
                "Asia/Dubai" => return "GST".into(),
                "America/Los_Angeles" | "US/Pacific" => {
                    return if offset_secs == -7 * 3600 { "PDT" } else { "PST" }.into();
                }
                "America/Denver" | "US/Mountain" => {
                    return if offset_secs == -6 * 3600 { "MDT" } else { "MST" }.into();
                }
                "America/Chicago" | "US/Central" => {
                    return if offset_secs == -5 * 3600 { "CDT" } else { "CST" }.into();
                }
                "America/New_York" | "US/Eastern" => {
                    return if offset_secs == -4 * 3600 { "EDT" } else { "EST" }.into();
                }
                "Europe/London" => {
                    return if offset_secs == 3600 { "BST" } else { "GMT" }.into();
                }
                "Europe/Paris" | "Europe/Berlin" | "Europe/Amsterdam" | "Europe/Madrid" => {
                    return if offset_secs == 2 * 3600 { "CEST" } else { "CET" }.into();
                }
                "UTC" | "Etc/UTC" | "GMT" => return "UTC".into(),
                _ => {}
            }
        }
    }
    let sign = if offset_secs >= 0 { '+' } else { '-' };
    let abs = offset_secs.abs();
    format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

pub fn format_local_reset_ko_en(dt: chrono::DateTime<Utc>, ko: bool) -> String {
    let local = dt.with_timezone(&Local);
    let tz = local_tz_short_for_offset(local.offset().local_minus_utc());
    let wd_ko = match local.weekday() {
        chrono::Weekday::Mon => "월",
        chrono::Weekday::Tue => "화",
        chrono::Weekday::Wed => "수",
        chrono::Weekday::Thu => "목",
        chrono::Weekday::Fri => "금",
        chrono::Weekday::Sat => "토",
        chrono::Weekday::Sun => "일",
    };
    if ko {
        format!(
            "{}. {}. ({}) {} {}",
            local.month(),
            local.day(),
            wd_ko,
            local.format("%H:%M"),
            tz
        )
    } else {
        format!("{} {}", local.format("%a, %b %-d %H:%M"), tz)
    }
}

const KRW_PER_USD: f64 = 1400.0;

fn compute_next_renewal(billing: &BillingInfo, today: NaiveDate) -> (Option<String>, Option<i64>) {
    if let Some(ref raw) = billing.next_renewal_date {
        if let Ok(date) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d") {
            let days = (date - today).num_days();
            if days >= 0 || !billing.auto_renew {
                return (Some(date.format("%Y-%m-%d").to_string()), Some(days));
            }
        }
    }

    let Some(day) = billing.renewal_day else {
        return (None, None);
    };
    let day = day.clamp(1, 31) as u32;

    let candidate_this_month = clamp_day(today.year(), today.month(), day);
    let next = if candidate_this_month >= today {
        candidate_this_month
    } else {
        let (next_y, next_m) = if today.month() == 12 {
            (today.year() + 1, 1)
        } else {
            (today.year(), today.month() + 1)
        };
        clamp_day(next_y, next_m, day)
    };

    let days = (next - today).num_days();
    (Some(next.format("%Y-%m-%d").to_string()), Some(days))
}

fn local_end_of_day_utc(iso: &str) -> Option<DateTime<Utc>> {
    let date = NaiveDate::parse_from_str(iso.trim(), "%Y-%m-%d").ok()?;
    date.and_hms_opt(23, 59, 0)?
        .and_local_timezone(Local)
        .earliest()
        .map(|local| local.with_timezone(&Utc))
        .or_else(|| Some(date.and_hms_opt(12, 0, 0)?.and_utc()))
}

fn effective_banked_expiry(b: &BankedResetCredit) -> Option<DateTime<Utc>> {
    b.effective_expires_at.or(b.expires_at)
}

fn hours_until(at: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    (at - now).as_seconds_f64() / 3600.0
}

fn timeline_days(at: DateTime<Utc>, now: DateTime<Utc>) -> Option<f64> {
    let days = hours_until(at, now) / 24.0;
    (0.0..=35.0).contains(&days).then_some(days)
}

fn timeline_event(id: String, kind: &str, at: DateTime<Utc>, days: f64) -> TimelineEvent {
    TimelineEvent {
        id,
        kind: kind.into(),
        at,
        days_from_now: (days * 10.0).round() / 10.0,
        provider: None,
        account_id: None,
        account_label: String::new(),
        title: String::new(),
        detail: String::new(),
        urgent: false,
        nominal_at: None,
        value_usd: None,
        tokens: None,
        remaining_percent: None,
        policy_tag: None,
        policy_note: None,
    }
}

fn clamp_day(year: i32, month: u32, day: u32) -> NaiveDate {
    let mut d = day;
    loop {
        if let Some(date) = NaiveDate::from_ymd_opt(year, month, d) {
            return date;
        }
        d -= 1;
        if d == 0 {
            return NaiveDate::from_ymd_opt(year, month, 1).unwrap();
        }
    }
}

/// Extracts primary (session_5h, weekly_7d) windows, excluding secondary specialty caps
/// (Codex Spark, Claude Fable/OAuth Apps) and handling multi-pool providers (e.g. Antigravity
/// Gemini + Claude 3P) by choosing the best currently-usable pool when one pool is exhausted.
fn find_primary_windows(
    provider: ProviderKind,
    windows: &[QuotaWindow],
) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let quota = windows.iter().filter(|w| !w.label.to_ascii_lowercase().contains("extra usage"));
    let primary_sessions: Vec<_> = quota.clone().filter(|w| is_primary_5h_window(w)).collect();
    let primary_weeklies: Vec<_> = quota.filter(|w| is_aggregate_weekly_window(w)).collect();

    if provider == ProviderKind::Antigravity && (primary_sessions.len() > 1 || primary_weeklies.len() > 1) {
        let mut pools: Vec<(Option<&QuotaWindow>, Option<&QuotaWindow>)> = Vec::new();
        for tag in ["gemini", "claude"] {
            let s = primary_sessions
                .iter()
                .copied()
                .find(|w| w.label.to_ascii_lowercase().contains(tag));
            let wk = primary_weeklies
                .iter()
                .copied()
                .find(|w| w.label.to_ascii_lowercase().contains(tag));
            if s.is_some() || wk.is_some() {
                pools.push((s, wk));
            }
        }
        // Prefer Antigravity's primary 1P Gemini pool whenever its weekly capacity is still
        // usable (> 1%), falling back to the secondary Claude (3P) pool only when Gemini is
        // exhausted. Selecting by highest remaining % would flip the weekly bar chart and burn
        // plan to an untouched 100% Claude (3P) pool as soon as Gemini drops below 100%.
        let pool_has_weekly_quota = |p: &(Option<&QuotaWindow>, Option<&QuotaWindow>)| {
            p.1.and_then(|w| w.remaining_percent)
                .or_else(|| p.0.and_then(|w| w.remaining_percent))
                .is_none_or(|r| r > 1.0)
        };
        if let Some((s, wk)) = pools
            .iter()
            .copied()
            .find(pool_has_weekly_quota)
            .or_else(|| pools.first().copied())
        {
            return (s, wk);
        }
    }

    (primary_sessions.first().copied(), primary_weeklies.first().copied())
}

pub(crate) fn claude_weekly_only_reason(ko: bool) -> &'static str {
    if ko { "5h 제한 없음 · 주간 한도만 적용" } else { "No 5h limit · weekly cap only" }
}

pub(crate) fn switch_weekly_percent(provider: ProviderKind, windows: &[QuotaWindow]) -> String {
    let (_, weekly) = find_primary_windows(provider, windows);
    weekly
        .and_then(|w| w.remaining_percent)
        .map(|percent| format!("{percent:.0}%"))
        .unwrap_or_else(|| "—".into())
}

/// Returns (human_tier_name, default_monthly_usd, baseline_weekly_tokens)
fn infer_tier_baseline(
    provider: ProviderKind,
    raw_plan: Option<&str>,
    monthly_usd: Option<f64>,
) -> (&'static str, f64, u64) {
    let p = raw_plan
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace('×', "x");
    match provider {
        ProviderKind::Codex => {
            if p.contains("promax") || p.contains("pro_max") || p.contains("pro max") || p.contains("500") || p.contains("20x") {
                ("Pro Max", 500.0, 18_000_000_000) // ~18B tok/wk baseline ($500)
            } else if (p.contains("pro") && p.contains("100"))
                || matches!(p.as_str(), "100" | "$100")
            {
                ("Pro 100", 100.0, 3_500_000_000)
            } else if p.contains("pro") || p.contains("200") {
                ("Pro", 200.0, 7_000_000_000) // ~7B tok/wk baseline ($200)
            } else if p.contains("team") || p.contains("business") {
                ("Business", 30.0, 1_200_000_000)
            } else if p.contains("plus") || p.contains("20") {
                ("Plus", 20.0, 700_000_000)
            } else if p.contains("free") {
                ("Free", 0.0, 100_000_000)
            } else if p.split(|c: char| !c.is_alphanumeric()).any(|w| w == "go") {
                ("Go", 8.0, 300_000_000)
            } else {
                ("Plus/Pro", 20.0, 700_000_000)
            }
        }
        ProviderKind::Claude => {
            // An explicit tier takes precedence over a custom monthly price.
            let unnamed_plan_cost = monthly_usd.filter(|_| raw_plan.is_none());
            if claude_plan_is_200_tier(raw_plan, None, unnamed_plan_cost) {
                ("Ultra", 200.0, 4_000_000_000)
            } else if p.contains("5x") || p.contains("100") {
                ("Max 5x", 100.0, 1_200_000_000)
            } else if p.contains("max") {
                ("Max", 100.0, 1_200_000_000)
            } else if p.contains("team") {
                ("Team", 30.0, 400_000_000)
            } else {
                ("Pro", 20.0, 250_000_000)
            }
        }
        ProviderKind::Antigravity => {
            if p.contains("250") {
                ("AI Ultra", 250.0, 6_000_000_000)
            } else if p.contains("30 tb")
                || p.contains("30tb")
                || (p.contains("ultra") && p.contains("20x"))
            {
                ("AI Ultra 20x", 200.0, 5_500_000_000)
            } else if p.contains("20 tb")
                || p.contains("20tb")
                || (p.contains("ultra") && p.contains("5x"))
                || p.contains("max")
                || p.contains("100")
            {
                ("AI Ultra 5x", 100.0, 3_200_000_000)
            } else if p.contains("ultra") || p.contains("200") {
                ("AI Ultra", 200.0, 5_500_000_000)
            } else if p.contains("ai plus") {
                ("AI Plus", 5.0, 250_000_000)
            } else if p.contains("enterprise") {
                ("Enterprise", 45.0, 1_500_000_000)
            } else {
                ("AI Pro", 20.0, 800_000_000)
            }
        }
    }
}

fn format_tokens_short(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.1}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.0}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.0}K", tokens as f64 / 1_000.0)
    } else {
        format!("{tokens}")
    }
}

fn monthly_cost_usd(billing: &BillingInfo) -> Option<f64> {
    billing.monthly_cost.map(|cost| match billing.currency.as_deref() {
        Some("KRW" | "₩") => cost / KRW_PER_USD,
        _ => cost,
    })
}

fn peer_calibration_key(acc: &AccountRecord) -> (ProviderKind, &'static str, u32, u64) {
    let raw_plan = acc
        .billing
        .plan_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(acc.plan.as_deref());
    let cost = monthly_cost_usd(&acc.billing);
    let (tier_name, default_usd, base_weekly) = infer_tier_baseline(acc.provider, raw_plan, cost);
    let effective_monthly_usd = cost.unwrap_or(default_usd).max(0.0);
    let price_inferred = cost.is_none();
    let price_scaled_baseline = if !price_inferred && default_usd > 0.0 && effective_monthly_usd > 0.0 {
        let ratio = (effective_monthly_usd / default_usd).clamp(0.1, 25.0);
        (base_weekly as f64 * ratio).round() as u64
    } else {
        base_weekly
    };
    (
        acc.provider,
        tier_name,
        effective_monthly_usd.round() as u32,
        price_scaled_baseline,
    )
}

fn build_token_estimate(
    acc: &AccountRecord,
    weekly_win: Option<&QuotaWindow>,
    session_win: Option<&QuotaWindow>,
    banked: &[BankedResetCredit],
    ledger: Option<&AccountUsageLedger>,
    now: DateTime<Utc>,
    subscription_ended: bool,
    sub_end_at: Option<DateTime<Utc>>,
    prepaid_usd: f64,
    prepaid_deadline: Option<DateTime<Utc>>,
    peer_calibrated_weekly: Option<u64>,
) -> TokenEstimate {
    let raw_plan = acc
        .billing
        .plan_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(acc.plan.as_deref());

    let cost = monthly_cost_usd(&acc.billing);
    let (tier_name, default_usd, base_weekly_tokens) = infer_tier_baseline(acc.provider, raw_plan, cost);
    let effective_monthly_usd = cost.unwrap_or(default_usd).max(0.0);
    let price_inferred = cost.is_none();

    // If provider didn't supply a plan name (raw_plan is None) but user set an explicit monthly cost,
    // display an appropriate tier label instead of showing "AI Pro · $200".
    let tier_name = if raw_plan.is_none() && !price_inferred && acc.provider == ProviderKind::Antigravity {
        if effective_monthly_usd >= 180.0 {
            "AI Ultra"
        } else if effective_monthly_usd >= 80.0 {
            "AI Ultra 5x"
        } else {
            tier_name
        }
    } else {
        tier_name
    };

    let price_scaled_baseline = if !price_inferred && default_usd > 0.0 && effective_monthly_usd > 0.0 {
        let ratio = (effective_monthly_usd / default_usd).clamp(0.1, 25.0);
        (base_weekly_tokens as f64 * ratio).round() as u64
    } else {
        base_weekly_tokens
    };

    let (weekly_capacity_tokens, estimation_source) = if let Some(custom) = acc.billing.custom_weekly_tokens {
        (custom, "custom".to_owned())
    } else if let Some(cal) = acc
        .profile_stats
        .as_ref()
        .and_then(|s| s.calibrated_weekly_capacity)
    {
        let min_bound = (price_scaled_baseline as f64 * 0.45) as u64;
        let max_bound = (price_scaled_baseline as f64 * 2.4) as u64;
        (cal.clamp(min_bound, max_bound), "calibrated".to_owned())
    } else if let Some(peer_cal) = peer_calibrated_weekly {
        let min_bound = (price_scaled_baseline as f64 * 0.45) as u64;
        let max_bound = (price_scaled_baseline as f64 * 2.4) as u64;
        (peer_cal.clamp(min_bound, max_bound), "peer_calibrated".to_owned())
    } else {
        (price_scaled_baseline, "tier_baseline".to_owned())
    };

    let rem_pct = if subscription_ended {
        Some(0.0)
    } else {
        weekly_win.and_then(|w| w.remaining_percent)
            .or_else(|| session_win.and_then(|w| w.remaining_percent))
    };

    let remaining_weekly_tokens =
        rem_pct.map(|p| ((weekly_capacity_tokens as f64) * (p / 100.0)).round() as u64);

    let banked_count = banked.len() as u64;
    let banked_reset_tokens = weekly_capacity_tokens.saturating_mul(banked_count);
    let total_available_tokens = match remaining_weekly_tokens {
        _ if subscription_ended => Some(0),
        Some(rem) => Some(rem.saturating_add(banked_reset_tokens)),
        None if banked_reset_tokens > 0 => Some(banked_reset_tokens),
        None => None,
    };

    let weekly_value_usd = effective_monthly_usd / 4.33;
    let remaining_weekly_value_usd =
        rem_pct.map(|p| ((weekly_value_usd * (p / 100.0)) * 10.0).round() / 10.0);
    let banked_reset_value_usd = ((weekly_value_usd * banked_count as f64) * 10.0).round() / 10.0;
    let total_available_value_usd = match remaining_weekly_value_usd {
        _ if subscription_ended => Some(0.0),
        Some(rem) => Some(((rem + banked_reset_value_usd) * 10.0).round() / 10.0),
        None if banked_reset_value_usd > 0.0 => Some(banked_reset_value_usd),
        None => None,
    };

    let expiring_banked_7d_count = banked
        .iter()
        .filter_map(effective_banked_expiry)
        .filter(|exp| hours_until(*exp, now) <= 168.0)
        .count();
    let expiring_banked_7d_tokens =
        weekly_capacity_tokens.saturating_mul(expiring_banked_7d_count as u64);
    let expiring_banked_7d_value_usd =
        ((weekly_value_usd * expiring_banked_7d_count as f64) * 10.0).round() / 10.0;

    // Single-source BurnPlan: evaluate every upcoming deadline d_k and compute peak required
    // daily burn pressure P = max_k(A_k / max(0.5d, d_k - now)) so Card, Hero, and Timeline
    // share identical $/day pressure, bar thickness, and total burn targets.
    let burn_plan = if subscription_ended {
        None
    } else {
        let weekly_rem_usd = remaining_weekly_value_usd.unwrap_or(0.0).max(0.0);
        let weekly_rem_tok = remaining_weekly_tokens.unwrap_or(0);
        let wk_deadline = weekly_win
            .and_then(|w| w.resets_at)
            .filter(|r| *r > now)
            .map(|r| sub_end_at.map_or(r, |e| r.min(e)));
        let active_sub_end = sub_end_at.filter(|e| *e > now);
        let active_prepaid_dl = prepaid_deadline.filter(|d| *d > now && prepaid_usd > 0.0);

        let mut candidates: Vec<DateTime<Utc>> = Vec::new();
        if let Some(d) = wk_deadline {
            candidates.push(d);
        }
        if let Some(d) = active_sub_end {
            candidates.push(d);
        }
        if let Some(d) = active_prepaid_dl {
            candidates.push(d);
        }
        for b in banked {
            let dl = if acc.provider == ProviderKind::Codex && active_sub_end.is_some() {
                let end = active_sub_end.unwrap();
                Some(b.expires_at.map_or(end, |e| e.min(end)))
            } else {
                effective_banked_expiry(b)
            };
            if let Some(d) = dl.filter(|d| *d > now && hours_until(*d, now) <= 35.0 * 24.0) {
                candidates.push(d);
            }
        }
        candidates.sort();
        candidates.dedup();

        let mut best: Option<BurnPlan> = None;
        for dl in candidates {
            let days = (hours_until(dl, now) / 24.0).max(0.5);
            let mut firm_usd = 0.0f64;
            let mut conditional_usd = 0.0f64;
            let mut must_tok = 0u64;
            let mut banked_included = 0usize;
            let mut at_banked_dl = false;

            if wk_deadline.is_some_and(|w| w <= dl) || active_sub_end.is_some_and(|e| e <= dl) {
                firm_usd += weekly_rem_usd;
                must_tok = must_tok.saturating_add(weekly_rem_tok);
            }

            for b in banked {
                if acc.provider == ProviderKind::Codex && active_sub_end.is_some() {
                    let end = active_sub_end.unwrap();
                    let codex_dl = b.expires_at.map_or(end, |e| e.min(end));
                    if codex_dl <= dl {
                        if codex_dl == dl && b.expires_at == Some(dl) && Some(dl) != active_sub_end
                        {
                            at_banked_dl = true;
                        }
                        // Codex banked resets survive ONLY if resubscribed before their own expiry.
                        // If expiry itself <= end, it's firm; otherwise conditional on not resubscribing.
                        if b.expires_at.is_some_and(|e| e <= end) {
                            firm_usd += weekly_value_usd;
                        } else {
                            conditional_usd += weekly_value_usd;
                        }
                        must_tok = must_tok.saturating_add(weekly_capacity_tokens);
                        banked_included += 1;
                    }
                } else if let Some(exp) = effective_banked_expiry(b) {
                    if exp <= dl {
                        if exp == dl && Some(dl) != active_sub_end {
                            at_banked_dl = true;
                        }
                        firm_usd += weekly_value_usd;
                        must_tok = must_tok.saturating_add(weekly_capacity_tokens);
                        banked_included += 1;
                    }
                }
            }

            if active_prepaid_dl.is_some_and(|pd| pd <= dl) {
                firm_usd += prepaid_usd;
            }

            let must_usd = firm_usd + conditional_usd;
            if must_usd <= 0.0 && must_tok == 0 {
                continue;
            }
            let deadline_kind = if active_sub_end == Some(dl) {
                "subscription_end"
            } else if at_banked_dl {
                "banked_expiry"
            } else if active_prepaid_dl == Some(dl) {
                "credit_expiry"
            } else if banked_included > 0 {
                "banked_and_weekly"
            } else {
                "weekly_reset"
            };
            let pressure = must_usd / days;
            let replace = match &best {
                None => true,
                Some(prev) => {
                    pressure > prev.pressure_usd_per_day + 0.05
                        || ((pressure - prev.pressure_usd_per_day).abs() <= 0.05
                            && must_usd > prev.must_burn_usd)
                }
            };
            if replace {
                best = Some(BurnPlan {
                    deadline_at: Some(dl),
                    deadline_kind: Some(deadline_kind.into()),
                    must_burn_usd: (must_usd * 10.0).round() / 10.0,
                    must_burn_tokens: must_tok,
                    firm_usd: (firm_usd * 10.0).round() / 10.0,
                    conditional_usd: (conditional_usd * 10.0).round() / 10.0,
                    banked_included,
                    pressure_usd_per_day: (pressure * 10.0).round() / 10.0,
                });
            }
        }
        best
    };

    // Keep `daily_burn_target_usd` scoped to weekly + 7d-expiring banked quota so Section 1 scoring
    // never double-counts prepaid credits (already scored in Section 4c), while `burn_plan` carries
    // the unified full-pool peak daily pressure ($/day) for Timeline & AccountCard.
    let daily_burn_target_usd = match (remaining_weekly_value_usd, weekly_win.and_then(|w| w.resets_at)) {
        (Some(val), Some(reset_at)) if val > 0.0 && reset_at > now => {
            let effective_reset = sub_end_at.map_or(reset_at, |e| reset_at.min(e));
            let days_left = ((effective_reset - now).num_minutes() as f64 / 1440.0).max(0.5);
            Some((((val + expiring_banked_7d_value_usd) / days_left) * 10.0).round() / 10.0)
        }
        (Some(val), _) if val > 0.0 => Some(((val / 7.0) * 10.0).round() / 10.0),
        _ => None,
    };

    let tier_label = if effective_monthly_usd >= 1.0 {
        format!("{tier_name} · ${:.0}", effective_monthly_usd.round())
    } else {
        tier_name.to_owned()
    };

    let actual_7d_tokens = acc.profile_stats.as_ref().and_then(|s| s.last_7d_tokens);

    // Universal 7-day Burn Pace: use provider profile_stats when available (Codex),
    // otherwise synthesize from persisted server-side usage_ledger deltas (Claude & Antigravity!).
    let daily_history_7d: Vec<DailyTokenBucket> = if let Some(ps) = acc
        .profile_stats
        .as_ref()
        .filter(|ps| !ps.daily_tokens_7d.is_empty())
    {
        ps.daily_tokens_7d.clone()
    } else if let Some(l) = ledger {
        let cutoff = (now - chrono::Duration::days(7)).format("%Y-%m-%d").to_string();
        let mut buckets: Vec<DailyTokenBucket> = l
            .daily_deltas
            .iter()
            .filter(|d| d.date >= cutoff && d.used_pct_delta > 0.0)
            .map(|d| DailyTokenBucket {
                date: d.date.clone(),
                tokens: ((weekly_capacity_tokens as f64) * (d.used_pct_delta / 100.0)).round() as u64,
            })
            .collect();
        buckets.sort_by(|a, b| a.date.cmp(&b.date));
        if buckets.len() > 7 {
            buckets = buckets.split_off(buckets.len() - 7);
        }
        buckets
    } else {
        Vec::new()
    };

    let burn_pace = if !daily_history_7d.is_empty() {
        let days_recorded = daily_history_7d.len().max(1) as f64;
        let total_hist: u64 = daily_history_7d.iter().map(|b| b.tokens).sum();
        let avg_daily = (total_hist as f64 / days_recorded).round() as u64;
        let rem_tok = remaining_weekly_tokens.unwrap_or(0);
        let days_left = weekly_win
            .and_then(|w| w.resets_at)
            .filter(|r| *r > now)
            .map(|r| ((r - now).num_minutes() as f64 / 1440.0).max(0.25))
            .unwrap_or(7.0);
        let required_daily = (rem_tok as f64 / days_left).round() as u64;
        let projected_use = (avg_daily as f64 * days_left).round() as u64;
        let projected_waste = rem_tok.saturating_sub(projected_use);
        let projected_days_to_empty = if avg_daily > 0 {
            Some(((rem_tok as f64 / avg_daily as f64) * 10.0).round() / 10.0)
        } else {
            None
        };
        let status = if projected_waste > (weekly_capacity_tokens / 10) {
            "under_burning"
        } else if projected_days_to_empty.is_some_and(|d| d < days_left * 0.75) {
            "over_burning"
        } else {
            "on_track"
        };
        Some(BurnPace {
            avg_daily_tokens: avg_daily,
            required_daily_tokens: required_daily,
            projected_waste_tokens: projected_waste,
            projected_days_to_empty,
            status: status.to_owned(),
            daily_history: daily_history_7d,
        })
    } else {
        None
    };

    TokenEstimate {
        tier_label,
        effective_monthly_usd: (effective_monthly_usd * 10.0).round() / 10.0,
        price_inferred,
        weekly_capacity_tokens,
        remaining_weekly_tokens,
        banked_reset_tokens,
        total_available_tokens,
        remaining_weekly_value_usd,
        banked_reset_value_usd,
        total_available_value_usd,
        expiring_banked_7d_count,
        expiring_banked_7d_tokens,
        expiring_banked_7d_value_usd,
        daily_burn_target_usd,
        actual_7d_tokens,
        estimation_source,
        burn_pace,
        burn_plan,
    }
}

pub(crate) fn resolve_active_claude_account_id(
    accounts: &[AccountRecord],
    active: &ActiveLocalIdentity,
) -> Option<String> {
    // Multiple equally strong identifiers must leave the dashboard unselected.
    let mut best = None;
    let mut best_rank = 0;
    for acc in accounts
        .iter()
        .filter(|a| a.enabled && a.provider == ProviderKind::Claude)
    {
        if !matches_active_local_identity(acc, active) {
            continue;
        }
        let uuid_matches = acc
            .id
            .strip_prefix("claude-oauth-")
            .zip(active.account_uuid.as_deref())
            .is_some_and(|(id, local)| !id.is_empty() && id.eq_ignore_ascii_case(local));
        let org_matches = acc
            .credentials
            .as_ref()
            .and_then(|c| c.external_account_id.as_deref())
            .zip(active.org_uuid.as_deref())
            .is_some_and(|(id, local)| !id.trim().is_empty() && id.trim() == local.trim());
        let rank = if uuid_matches { 3 } else if org_matches { 2 } else { 1 };
        if rank > best_rank {
            best = Some(&acc.id);
            best_rank = rank;
        } else if rank == best_rank {
            best = None;
        }
    }
    best.cloned()
}

pub fn resolve_active_antigravity_account_id(
    accounts: &[AccountRecord],
    active_email: Option<&str>,
) -> Option<String> {
    let email = active_email.map(str::trim).filter(|email| !email.is_empty())?;
    let mut matches = accounts.iter().filter(|acc| {
        acc.enabled && acc.provider == ProviderKind::Antigravity
            && acc.email.as_deref().is_some_and(|e| e.trim().eq_ignore_ascii_case(email))
    });
    let mut saved = matches.clone().filter(|acc| acc.credentials.is_some());
    if let Some(first) = saved.next() {
        return saved.next().is_none().then(|| first.id.clone());
    }
    let first = matches.next()?;
    matches.next().is_none().then(|| first.id.clone())
}

pub fn build_dashboard(store: &PersistedStore, news: NewsSnapshot, lang: &str) -> DashboardResponse {
    build_dashboard_at(store, news, lang, Utc::now())
}

fn build_dashboard_at(
    store: &PersistedStore,
    news: NewsSnapshot,
    lang: &str,
    now: DateTime<Utc>,
) -> DashboardResponse {
    let host_tz = crate::perks::detect_host_iana_tz();
    let ko = lang.eq_ignore_ascii_case("ko");
    let localized = |korean: &'static str, english: &'static str| if ko { korean } else { english };
    #[cfg(not(test))]
    let active_codex_account_id = crate::providers::codex::read_active_local_account_id();
    #[cfg(not(test))]
    let active_claude_identity = crate::providers::claude::read_active_local_full_identity();
    // Dashboard and notifier unit tests must never consult the user's native logins.
    #[cfg(test)]
    let (active_codex_account_id, active_claude_identity) = (None::<String>, ActiveLocalIdentity::default());
    let active_claude_account_id = resolve_active_claude_account_id(&store.accounts, &active_claude_identity);
    let active_antigravity_email = crate::providers::antigravity::cached_active_local_email();
    let active_antigravity_account_id =
        resolve_active_antigravity_account_id(&store.accounts, active_antigravity_email.as_deref());
    let mut public_accounts = Vec::new();
    let mut recommendations = Vec::new();
    let mut raw_scores: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    let mut timeline: Vec<TimelineEvent> = Vec::new();

    let mut total_banked_resets = 0usize;
    let mut expiring_banked_resets_72h = 0usize;
    let mut expiring_banked_resets_7d = 0usize;
    let mut upcoming_renewals_7d = 0usize;
    let mut ending_subscriptions_7d = 0usize;
    let mut ending_subscriptions_14d = 0usize;
    let mut total_remaining_tokens = 0u64;
    let mut total_banked_tokens = 0u64;
    let mut total_available_tokens = 0u64;
    let mut total_remaining_weekly_value_usd = 0.0f64;
    let mut total_available_value_usd = 0.0f64;
    let mut monthly_cost_krw = 0.0f64;
    let mut monthly_cost_usd = 0.0f64;

    let codex_prob_24h = news
        .codex_forecast
        .as_ref()
        .and_then(|f| f.prob_24h)
        .unwrap_or(0);
    let codex_prob_48h = news
        .codex_forecast
        .as_ref()
        .and_then(|f| f.prob_48h)
        .unwrap_or(0);
    let has_recent_codex_banked_news = news.feed_items.iter().take(4).any(|item| {
        item.provider == Some(ProviderKind::Codex)
            && (item.text.to_lowercase().contains("banked reset") || item.is_reset_signal)
    });

    let today = now.with_timezone(&Local).date_naive();

    // Same-plan peer calibration: if one account on a given (provider, tier, price) has a real calibrated
    // weekly capacity and another account on the identical plan is still <5% used (no own calibration),
    // borrow the peer average so two identical $500 plans never diverge 2.2x in token estimates.
    let mut peer_cal_buckets: std::collections::HashMap<(ProviderKind, &'static str, u32), Vec<u64>> =
        std::collections::HashMap::new();
    for acc in store.accounts.iter().filter(|a| a.enabled) {
        if let Some(cal) = acc
            .profile_stats
            .as_ref()
            .and_then(|s| s.calibrated_weekly_capacity)
        {
            let (provider, tier_name, price_usd, scaled_baseline) = peer_calibration_key(acc);
            let clamped = cal.clamp(
                (scaled_baseline as f64 * 0.45) as u64,
                (scaled_baseline as f64 * 2.4) as u64,
            );
            peer_cal_buckets
                .entry((provider, tier_name, price_usd))
                .or_default()
                .push(clamped);
        }
    }
    let peer_calibrated: std::collections::HashMap<(ProviderKind, &'static str, u32), u64> =
        peer_cal_buckets
            .into_iter()
            .filter_map(|(k, vals)| {
                let len = vals.len() as u64;
                (len > 0).then(|| (k, vals.into_iter().sum::<u64>() / len))
            })
            .collect();

    for acc in &store.accounts {
        let (next_renewal_iso, renewal_days_left) = compute_next_renewal(&acc.billing, today);
        let is_non_renewing = !acc.billing.auto_renew;
        let sub_end_at = next_renewal_iso
            .as_deref()
            .filter(|_| is_non_renewing)
            .and_then(local_end_of_day_utc);
        let sub_end_hours = sub_end_at.map(|at| hours_until(at, now));
        let subscription_ended = sub_end_at.is_some_and(|at| at <= now);
        let survival_policy = match acc.provider {
            ProviderKind::Claude => "forfeited_on_cancel",
            ProviderKind::Codex => "survives_on_resubscribe",
            ProviderKind::Antigravity => "locked_on_cancel",
        };
        let mut banked: Vec<BankedResetCredit> = acc
            .api_banked_resets
            .iter()
            .chain(acc.manual_banked_resets.iter())
            .cloned()
            .map(|mut b| {
                let cutoff = sub_end_at.filter(|end| {
                    acc.provider == ProviderKind::Claude && b.expires_at.is_none_or(|exp| exp > *end)
                });
                b.survival_policy = Some(survival_policy.into());
                b.effective_expires_at = cutoff.or(b.expires_at);
                b.cutoff_by_subscription = Some(cutoff.is_some());
                b
            })
            .filter(|b| {
                b.expires_at.is_none_or(|exp| exp > now)
                    && effective_banked_expiry(b).is_none_or(|exp| exp > now)
            })
            .collect();
        banked.sort_by_key(effective_banked_expiry);

        let earliest_banked_hours = banked
            .iter()
            .find_map(effective_banked_expiry)
            .map(|exp| hours_until(exp, now));
        let claude_cutoff_banked_count = banked
            .iter()
            .filter(|b| b.cutoff_by_subscription == Some(true))
            .count();
        let survives_cutoff = |b: &BankedResetCredit| {
            acc.provider == ProviderKind::Codex
                && sub_end_at.is_some_and(|end| b.expires_at.is_none_or(|exp| exp > end))
        };
        let surviving_banked_count = banked.iter().filter(|b| survives_cutoff(b)).count();
        let within_7d = renewal_days_left.is_some_and(|d| (0..=7).contains(&d));
        let ending_within_14d =
            is_non_renewing && renewal_days_left.is_some_and(|d| (0..=14).contains(&d));

        let extra_balance = acc.extra_credits_balance.unwrap_or_default().max(0.0);
        let api_balance_in_prepaid_usd =
            acc.billing.extra_credits_is_prepaid && acc.provider == ProviderKind::Claude;
        let prepaid_usd = acc.billing.manual_promo_credits_usd.unwrap_or_default().max(0.0)
            + if api_balance_in_prepaid_usd {
                extra_balance
            } else {
                0.0
            };
        let manual_exp = acc
            .billing
            .manual_promo_credits_expires_at
            .as_deref()
            .and_then(local_end_of_day_utc);
        let prepaid_deadline = match acc.provider {
            ProviderKind::Codex => manual_exp.or(sub_end_at),
            _ => manual_exp.into_iter().chain(sub_end_at).min(),
        };
        let codex_prepaid_units = acc.provider == ProviderKind::Codex
            && acc.billing.extra_credits_is_prepaid
            && extra_balance > 0.0;
        let claude_forfeit_note = localized(
            "Claude 구독이 끝나면 남은 리셋권은 소멸합니다.",
            "Unused Claude Banked Resets are forfeited when the subscription ends.",
        );
        let codex_survival_note = localized(
            "Codex 리셋권은 계정에 보관되며 각 리셋권의 만료 전에 재구독하면 사용할 수 있습니다.",
            "Codex Banked Resets stay in your account inventory. Resubscribe before each reset’s own expiry to use it.",
        );
        let subscription_note = match acc.provider {
            ProviderKind::Claude => claude_forfeit_note,
            ProviderKind::Codex => codex_survival_note,
            ProviderKind::Antigravity => localized(
                "구독이 끝나면 Antigravity 리셋권이 잠깁니다.",
                "Antigravity Banked Resets lock when the subscription ends.",
            ),
        };

        if acc.enabled {
            total_banked_resets += banked.len();
            for b in &banked {
                if let Some(exp) = effective_banked_expiry(b) {
                    let hrs = hours_until(exp, now);
                    if hrs <= 72.0 {
                        expiring_banked_resets_72h += 1;
                    }
                    if hrs <= 168.0 {
                        expiring_banked_resets_7d += 1;
                    }
                }
            }
            upcoming_renewals_7d += usize::from(within_7d && acc.billing.auto_renew);
            ending_subscriptions_7d += usize::from(within_7d && is_non_renewing);
            ending_subscriptions_14d += usize::from(ending_within_14d);
        }

        let session_mode = acc.session_5h_mode();
        let mut windows = acc.windows.clone();
        if session_mode == Session5hMode::WeeklyOnly {
            windows.retain(|w| !is_primary_5h_window(w));
        }
        let (session_win, weekly_win) = find_primary_windows(acc.provider, &windows);
        let session_rem = session_win.and_then(|w| w.remaining_percent);
        let weekly_rem = weekly_win.and_then(|w| w.remaining_percent);

        let (peer_provider, peer_tier_name, peer_price_usd, _) = peer_calibration_key(acc);
        let peer_cal = peer_calibrated
            .get(&(peer_provider, peer_tier_name, peer_price_usd))
            .copied();

        let token_est = build_token_estimate(
            acc,
            weekly_win,
            session_win,
            &banked,
            store.usage_ledger.get(&acc.id),
            now,
            subscription_ended,
            sub_end_at,
            prepaid_usd,
            prepaid_deadline,
            peer_cal,
        );

        if acc.enabled {
            if let Some(rem_tok) = token_est.remaining_weekly_tokens {
                total_remaining_tokens = total_remaining_tokens.saturating_add(rem_tok);
            }
            total_banked_tokens = total_banked_tokens.saturating_add(token_est.banked_reset_tokens);
            if let Some(tot_tok) = token_est.total_available_tokens {
                total_available_tokens = total_available_tokens.saturating_add(tot_tok);
            }
            if let Some(rem_val) = token_est.remaining_weekly_value_usd {
                total_remaining_weekly_value_usd += rem_val;
            }
            if let Some(tot_val) = token_est.total_available_value_usd {
                total_available_value_usd += tot_val;
            }
            if let Some(cost) = acc.billing.monthly_cost {
                match acc.billing.currency.as_deref().unwrap_or("USD") {
                    "KRW" | "₩" => monthly_cost_krw += cost,
                    _ => monthly_cost_usd += cost,
                }
            } else if token_est.effective_monthly_usd > 0.0 {
                monthly_cost_usd += token_est.effective_monthly_usd;
            }
        }

        // Value multiplier: $500 plan = ~1.55x urgency boost over $200, $200 = ~1.25x over $20
        let tier_weight = (1.0 + (token_est.effective_monthly_usd / 200.0).ln_1p() * 0.45).clamp(0.85, 1.75);

        let mut score = 0.0f64;
        let mut reasons: Vec<String> = Vec::new();
        let mut primary_action: Option<(String, String)> = None;

        let is_session_empty = session_rem.is_some_and(|r| r <= 1.0);
        let is_weekly_empty = weekly_rem.is_some_and(|r| r <= 1.0);
        let missing_primary_quota = if windows.is_empty() {
            acc.last_error.is_some() || (acc.source != AccountSource::Manual && acc.last_synced_at.is_some())
        } else {
            session_win.is_none() && weekly_win.is_none()
                && (session_mode == Session5hMode::WeeklyOnly || windows.iter().any(is_scoped_secondary_window))
        };
        let has_usable_quota = !subscription_ended
            && !is_session_empty
            && !is_weekly_empty
            && !missing_primary_quota;

        // Active upcoming official global reset for this provider (strictly BEFORE target_at passes!)
        let active_global_reset = news.upcoming_resets.iter().find(|ur| {
            ur.provider == acc.provider
                && match (ur.target_at, ur.end_at) {
                    (Some(target), _) => target > now && sub_end_at.is_none_or(|end| target < end),
                    (None, Some(end)) => end > now,
                    (None, None) => false,
                }
        });
        let global_reset_within_24h = active_global_reset.is_some_and(|ur| {
            ur.target_at
                .map(|t| (t - now).num_minutes() as f64 / 60.0 <= 24.0)
                .unwrap_or(true)
        });
        let weekly_reset_within_12h = weekly_win
            .and_then(|w| w.resets_at)
            .is_some_and(|r| r > now && (r - now).num_minutes() <= 12 * 60);
        // A free weekly refill cannot save a Claude reset forfeited by the end of the next cycle.
        let claude_cutoff_soon =
            claude_cutoff_banked_count > 0 && sub_end_hours.is_some_and(|h| h <= 48.0);

        // Whether a Banked Reset credit is genuinely actionable right now:
        // - Respect provider's `usable_now == Some(false)` flag
        // - Don't recommend burning a paid weekly Banked Reset while 5h-throttled with weekly left
        //   (unless the credit itself is explicitly usable now AND expires within 24h)
        // - Don't recommend burning a paid Banked Reset when a free Global Reset (<24h) or free Weekly Reset (<12h) is imminent
        let has_usable_banked_now = !subscription_ended
            && !global_reset_within_24h
            && banked.iter().any(|b| {
                if b.usable_now == Some(false) {
                    return false;
                }
                if is_weekly_empty {
                    !weekly_reset_within_12h
                        || (claude_cutoff_soon && b.cutoff_by_subscription == Some(true))
                } else if is_session_empty {
                    b.usable_now == Some(true)
                        && effective_banked_expiry(b).is_some_and(|e| hours_until(e, now) <= 24.0)
                } else {
                    false
                }
            });

        if !acc.enabled {
            reasons.push(if ko { "비활성화됨" } else { "Disabled" }.into());
        } else if subscription_ended {
            reasons.push(
                localized("유료 구독이 종료되었습니다.", "The paid subscription has ended.").into(),
            );
        } else if has_usable_quota {
            // 1. Value-weighted remaining capacity / daily burn pressure
            if let (Some(rem_val), Some(rem_tok)) = (
                token_est.remaining_weekly_value_usd,
                token_est.remaining_weekly_tokens,
            ) {
                if rem_val > 1.0 {
                    let daily_usd = token_est.daily_burn_target_usd.unwrap_or(rem_val / 7.0);
                    let value_pts = (daily_usd * 1.1).min(30.0);
                    score += value_pts;
                    reasons.push(if ko {
                        format!(
                            "{} · 예상 잔여 ~{} tok (주간 가치 ≈ ${:.0}, 일 ${:.0} 소진 권장)",
                            token_est.tier_label,
                            format_tokens_short(rem_tok),
                            rem_val,
                            daily_usd
                        )
                    } else {
                        format!(
                            "{} · ~{} tok left (≈ ${:.0}/wk, burn ${:.0}/d)",
                            token_est.tier_label,
                            format_tokens_short(rem_tok),
                            rem_val,
                            daily_usd
                        )
                    });
                }
            }

            // 2. Banked Reset expiration & tier-weighted value
            if !banked.is_empty() {
                if let Some(hrs) = earliest_banked_hours {
                    if hrs <= 24.0 {
                        score += 46.0 * tier_weight.min(1.3);
                        let exp_tok = format_tokens_short(
                            token_est.expiring_banked_7d_tokens.max(token_est.weekly_capacity_tokens),
                        );
                        let exp_val = token_est
                            .expiring_banked_7d_value_usd
                            .max(token_est.effective_monthly_usd / 4.33);
                        reasons.push(if ko {
                            format!(
                                "Banked Reset {}개 보유 — {:.0}시간 뒤 만료 임박 (증발 위험 ~{} tok · ≈ ${:.0})",
                                banked.len(),
                                hrs.max(0.5),
                                exp_tok,
                                exp_val
                            )
                        } else {
                            format!(
                                "{} Banked Resets — expires in {:.0}h (~{} tok · ≈ ${:.0} at risk)",
                                banked.len(),
                                hrs.max(0.5),
                                exp_tok,
                                exp_val
                            )
                        });
                        primary_action = Some(if ko {
                            (
                                format!("{} — 만료 임박 리셋권({:.0}시간 뒤) 먼저 소진하세요", token_est.tier_label, hrs.max(1.0)),
                                format!(
                                    "현재 한도를 끝까지 소진한 뒤 만료(~{:.0}시간) 전에 Banked Reset을 발동해야 손해가 없습니다.",
                                    hrs.max(1.0)
                                ),
                            )
                        } else {
                            (
                                format!("{} — Banked Reset expires in {:.0}h, burn now", token_est.tier_label, hrs.max(1.0)),
                                format!(
                                    "Exhaust your current quota first, then trigger your Banked Reset before it evaporates in ~{:.0}h.",
                                    hrs.max(1.0)
                                ),
                            )
                        });
                    } else if hrs <= 168.0 {
                        let days = (hrs / 24.0).ceil();
                        let risk_bonus = (token_est.expiring_banked_7d_value_usd * 0.12).min(18.0);
                        // Stronger boost within 72h (D-3), gentler for D-4..D-7
                        let base_pts = if hrs <= 72.0 {
                            26.0 + risk_bonus
                        } else {
                            14.0 + risk_bonus * 0.55
                        };
                        score += base_pts * tier_weight.min(1.25);
                        let reset_word = if token_est.expiring_banked_7d_count == 1 { "reset" } else { "resets" };
                        let cap_word = if token_est.expiring_banked_7d_count == 1 { "Banked Reset" } else { "Banked Resets" };
                        let tot_str = format_tokens_short(
                            token_est.total_available_tokens.unwrap_or(token_est.banked_reset_tokens),
                        );
                        let rem_str = format_tokens_short(token_est.remaining_weekly_tokens.unwrap_or(0));
                        reasons.push(if ko {
                            format!(
                                "7일 내 만료 리셋권 {}개 (최단 D-{:.0} · 증발 위험 ~{} tok / ≈ ${:.0})",
                                token_est.expiring_banked_7d_count,
                                days,
                                format_tokens_short(token_est.expiring_banked_7d_tokens),
                                token_est.expiring_banked_7d_value_usd
                            )
                        } else {
                            format!(
                                "{} {} expiring <7d (soonest D-{:.0} · ~{} tok / ≈ ${:.0} at risk)",
                                token_est.expiring_banked_7d_count,
                                reset_word,
                                days,
                                format_tokens_short(token_est.expiring_banked_7d_tokens),
                                token_est.expiring_banked_7d_value_usd
                            )
                        });
                        primary_action = Some(if ko {
                            (
                                format!(
                                    "{} — 리셋권 {}개 만료 D-{:.0} (~{} tok)",
                                    token_est.tier_label,
                                    token_est.expiring_banked_7d_count,
                                    days,
                                    tot_str
                                ),
                                format!(
                                    "현재 남은 ~{} tok를 먼저 소진한 뒤 Banked Reset을 발동해야 ≈ ${:.0} 가치 증발을 막을 수 있습니다.",
                                    rem_str,
                                    token_est.expiring_banked_7d_value_usd
                                ),
                            )
                        } else {
                            (
                                format!(
                                    "{} — {} {} expiring D-{:.0} (~{} tok)",
                                    token_est.tier_label,
                                    token_est.expiring_banked_7d_count,
                                    cap_word,
                                    days,
                                    tot_str
                                ),
                                format!(
                                    "Cook your remaining ~{} tok first so you can trigger Banked Resets before ≈ ${:.0} in value evaporates.",
                                    rem_str,
                                    token_est.expiring_banked_7d_value_usd
                                ),
                            )
                        });
                    } else {
                        // Distant Banked Resets (>7 days away): modest bonus so they never override
                        // another account's weekly quota that is about to evaporate in <48 hours!
                        score += (5.0 + banked.len().min(3) as f64 * 1.5) * tier_weight.min(1.15);
                        let days = (hrs / 24.0).floor();
                        reasons.push(if ko {
                            format!(
                                "Banked Reset {}개 (+~{} tok · 최단 만료 {:.0}일)",
                                banked.len(),
                                format_tokens_short(token_est.banked_reset_tokens),
                                days
                            )
                        } else {
                            format!(
                                "{} Banked Resets (+~{} tok · soonest {:.0}d)",
                                banked.len(),
                                format_tokens_short(token_est.banked_reset_tokens),
                                days
                            )
                        });
                    }
                } else {
                    score += 8.0 * tier_weight.min(1.15);
                    reasons.push(if ko {
                        format!(
                            "Banked Reset {}개 (+~{} tok)",
                            banked.len(),
                            format_tokens_short(token_est.banked_reset_tokens)
                        )
                    } else {
                        format!(
                            "{} Banked Resets (+~{} tok)",
                            banked.len(),
                            format_tokens_short(token_est.banked_reset_tokens)
                        )
                    });
                }
            }

            // 3. Weekly reset imminent
            if let (Some(w), Some(rem)) = (weekly_win, weekly_rem) {
                if rem > 5.0 {
                    if let Some(reset_at) =
                        w.resets_at.filter(|r| sub_end_at.is_none_or(|end| *r <= end))
                    {
                        let hrs_left = (reset_at - now).num_minutes() as f64 / 60.0;
                        let rem_tok_str = token_est
                            .remaining_weekly_tokens
                            .map(|t| format!("~{} tok", format_tokens_short(t)))
                            .unwrap_or_else(|| format!("{:.0}%", rem));
                        if hrs_left > 0.0 && hrs_left <= 24.0 {
                            let rem_val = token_est.remaining_weekly_value_usd.unwrap_or(0.0);
                            let pct_pts = (rem / 100.0) * 48.0 * tier_weight.min(1.35);
                            let val_pts = if rem_val >= 3.0 {
                                (14.0 + (rem_val / 3.0).ln_1p() * 14.5).min(60.0)
                            } else {
                                0.0
                            };
                            score += pct_pts.max(val_pts);
                            reasons.push(if ko {
                                format!("주간 리셋 {:.1}시간 남음 · {} 증발 예정", hrs_left, rem_tok_str)
                            } else {
                                format!("Weekly reset in {:.1}h · {} expiring", hrs_left, rem_tok_str)
                            });
                            if primary_action.is_none() {
                                primary_action = Some(if ko {
                                    (
                                        format!("{} — 잔여 {}가 {:.0}시간 뒤 초기화됩니다", token_est.tier_label, rem_tok_str, hrs_left.max(1.0)),
                                        "초기화 전 남은 주간 용량을 최우선으로 소진하세요.".into(),
                                    )
                                } else {
                                    (
                                        format!("{} — {} resets in {:.0}h", token_est.tier_label, rem_tok_str, hrs_left.max(1.0)),
                                        "Burn your remaining weekly quota before it resets to zero.".into(),
                                    )
                                });
                            }
                        } else if hrs_left > 24.0 && hrs_left <= 48.0 && rem >= 20.0 {
                            // Smooth urgency curve between 24h (42 pts) and 48h (28 pts)
                            let urgency_base = 28.0 + ((48.0 - hrs_left) / 24.0) * 14.0;
                            score += (rem / 100.0) * urgency_base * tier_weight.min(1.3);
                            reasons.push(if ko {
                                format!("주간 리셋 {:.1}일 남음 · {} 증발 임박", hrs_left / 24.0, rem_tok_str)
                            } else {
                                format!("Weekly reset in {:.1}d · {} expiring soon", hrs_left / 24.0, rem_tok_str)
                            });
                            if primary_action.is_none() {
                                primary_action = Some(if ko {
                                    (
                                        format!("{} — 잔여 {}가 {:.1}일 뒤 초기화됩니다", token_est.tier_label, rem_tok_str, hrs_left / 24.0),
                                        "곧 주간 한도가 리셋되므로 다른 여유 계정보다 먼저 소진하세요.".into(),
                                    )
                                } else {
                                    (
                                        format!("{} — {} resets in {:.1}d", token_est.tier_label, rem_tok_str, hrs_left / 24.0),
                                        "Your weekly quota resets soon — burn this before fresher accounts.".into(),
                                    )
                                });
                            }
                        } else if hrs_left > 48.0 && hrs_left <= 72.0 && rem >= 35.0 {
                            let urgency_base = 14.0 + ((72.0 - hrs_left) / 24.0) * 12.0;
                            score += (rem / 100.0) * urgency_base * tier_weight.min(1.25);
                            reasons.push(if ko {
                                format!("주간 리셋 {:.1}일 남음 · {}", hrs_left / 24.0, rem_tok_str)
                            } else {
                                format!("Weekly reset in {:.1}d · {}", hrs_left / 24.0, rem_tok_str)
                            });
                        } else if hrs_left > 72.0 && hrs_left <= 96.0 && rem >= 35.0 {
                            // Smooth taper from 72h..96h so a 73h weekly reset doesn't fall off a cliff to 0.
                            let urgency_base = ((96.0 - hrs_left) / 24.0) * 12.0;
                            score += (rem / 100.0) * urgency_base * tier_weight.min(1.2);
                            reasons.push(if ko {
                                format!("주간 리셋 {:.1}일 남음 · {}", hrs_left / 24.0, rem_tok_str)
                            } else {
                                format!("Weekly reset in {:.1}d · {}", hrs_left / 24.0, rem_tok_str)
                            });
                        }
                    }
                }
            }

            // A subscription can end before the next weekly reset. Count only usable 5h slots.
            if let (Some(reset_at), Some(rem)) = (weekly_win.and_then(|w| w.resets_at), weekly_rem) {
                let deadline = sub_end_at.map_or(reset_at, |end| end.min(reset_at));
                let deadline_name = if deadline < reset_at {
                    localized("구독 종료", "subscription end")
                } else {
                    localized("주간 리셋", "weekly reset")
                };
                let bottleneck_hrs_left = hours_until(deadline, now);
                if bottleneck_hrs_left > 0.0 && bottleneck_hrs_left <= 72.0 && rem >= 15.0 {
                    if let (Some(s_win), Some(s_rem)) = (session_win, session_rem) {
                        let curr_5h_hrs_left = s_win
                            .resets_at
                            .map(|r| ((r - now).num_minutes() as f64 / 60.0).max(0.0))
                            .unwrap_or(0.0);
                        let future_hrs = (bottleneck_hrs_left - curr_5h_hrs_left).max(0.0);
                        let curr_slot = if s_rem > 5.0 {
                            (s_rem / 100.0).clamp(0.15, 1.0)
                        } else {
                            0.0
                        };
                        let total_5h_slots = curr_slot + (future_hrs / 5.0);
                        // Realistic awake/working coverage (~72% of wall-clock hours)
                        let awake_5h_slots = (total_5h_slots * 0.72).max(0.5);
                        let needed_5h_cycles = rem / 18.0;
                        let bottleneck_ratio = needed_5h_cycles / awake_5h_slots;

                        if bottleneck_ratio >= 0.85 {
                            if has_usable_quota {
                                let boost = 16.0 + ((bottleneck_ratio - 0.85) * 18.0).min(12.0);
                                score += boost;
                            }
                            reasons.push(if ko {
                                format!(
                                    "⚡ 5h 한도 병목 경고 — 주간 {:.0}% 소진에 5h 창 ~{:.1}회 필요 ({deadline_name} 전 가용 ~{:.1}회 · 창 열릴 때마다 바로 소진 필수)",
                                    rem, needed_5h_cycles, total_5h_slots
                                )
                            } else {
                                format!(
                                    "⚡ 5h cap bottleneck — ~{:.1} full 5h burns needed for {:.0}% weekly left (~{:.1} slots before {deadline_name})",
                                    needed_5h_cycles, rem, total_5h_slots
                                )
                            });
                            if has_usable_quota && earliest_banked_hours.is_none_or(|bh| bh > 24.0) {
                                primary_action = Some(if ko {
                                    (
                                        format!(
                                            "{} — 5h 병목 주의! 주간 {:.0}% 다 쓰려면 지금 5h 창 바로 소진",
                                            token_est.tier_label, rem
                                        ),
                                        format!(
                                            "{deadline_name}까지 남은 5h 창은 약 {:.1}회뿐입니다. 나중에 몰아 쓰면 5h 제한에 걸려 다 못 쓰니 지금 바로 소진하세요.",
                                            total_5h_slots
                                        ),
                                    )
                                } else {
                                    (
                                        format!(
                                            "{} — 5h bottleneck! Burn this 5h window now ({:.0}% weekly left)",
                                            token_est.tier_label, rem
                                        ),
                                        format!(
                                            "Only ~{:.1} 5h windows remain before {deadline_name} — delaying will hit 5h walls and waste quota.",
                                            total_5h_slots
                                        ),
                                    )
                                });
                            }
                        } else if bottleneck_ratio >= 0.55 {
                            if has_usable_quota {
                                score += 9.0;
                            }
                            reasons.push(if ko {
                                format!(
                                    "⚡ 5h 분산 소진 권장 — 주간 {:.0}%를 {deadline_name} 전 ~{:.1}회 5h 창에 나눠 써야 다 씁니다",
                                    rem, total_5h_slots
                                )
                            } else {
                                format!(
                                    "⚡ Spread across 5h windows — burn {:.0}% weekly across ~{:.1} remaining 5h slots",
                                    rem, total_5h_slots
                                )
                            });
                        }
                    }
                }
            }

            // 4. Session (5h) rolling window active
            if let (Some(s), Some(rem)) = (session_win, session_rem) {
                if rem > 5.0 && rem < 99.0 {
                    if let Some(reset_at) = s.resets_at {
                        let hrs_left = (reset_at - now).num_minutes() as f64 / 60.0;
                        if hrs_left > 0.0 && hrs_left <= 2.5 {
                            // Routine open 5h window is a mild tie-breaker (weekly quota is NOT lost
                            // when a 5h burst window resets), so keep it below imminent global/weekly wipes.
                            score += (rem / 100.0) * 12.0;
                            reasons.push(if ko {
                                format!("진행 중인 5h 창 {:.1}h 남음 (잔여 {:.0}%)", hrs_left, rem)
                            } else {
                                format!("Active 5h window ({:.1}h left · {:.0}% remaining)", hrs_left, rem)
                            });
                            if primary_action.is_none() {
                                primary_action = Some(if ko {
                                    (
                                        format!("이미 열린 5시간 창({:.0}% 남음) 먼저 소진", rem),
                                        "진행 중인 5시간 세션 잔여량을 마무리한 뒤 다음 계정으로 넘어가세요.".into(),
                                    )
                                } else {
                                    (
                                        format!("Finish open 5h window ({:.0}% left)", rem),
                                        "Finish burning your active 5-hour session window before switching accounts.".into(),
                                    )
                                });
                            }
                        } else if hrs_left > 2.5 {
                            score += 8.0;
                            reasons.push(if ko {
                                format!("5h 세션 진행 중 (잔여 {:.0}%)", rem)
                            } else {
                                format!("5h session active ({:.0}% left)", rem)
                            });
                        }
                    }
                }
            }

            // 5. Billing renewal or final day of paid quota
            if let Some(days) = renewal_days_left.filter(|d| *d >= 0) {
                let effective_rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                let final_cycle_hours = weekly_win
                    .and_then(|w| w.resets_at)
                    .zip(sub_end_at)
                    .filter(|(wk, end)| *wk > now && *wk < *end)
                    .map(|(wk, end)| hours_until(end, wk));
                if is_non_renewing {
                    let points = if days <= 2 && effective_rem >= 10.0 {
                        42.0 * tier_weight.min(1.35)
                    } else if days <= 5 && effective_rem >= 15.0 {
                        28.0 * tier_weight.min(1.3)
                    } else if days <= 10 && effective_rem >= 25.0 {
                        15.0 * tier_weight.min(1.2)
                    } else {
                        0.0
                    };
                    if points > 0.0 {
                        score += points;
                        let provider = acc.provider.display_name();
                        let headline = if let Some(fc_hrs) = final_cycle_hours {
                            if ko {
                                format!(
                                    "{provider} 구독 종료 D-{days} · 주간 리셋 후 마지막 충전분({fc_hrs:.0}h)까지 종료 전 소진"
                                )
                            } else {
                                format!(
                                    "{provider} subscription ends D-{days} · burn current quota & final {fc_hrs:.0}h refill before cutoff"
                                )
                            }
                        } else if ko {
                            format!(
                                "{provider} 구독 종료 D-{days} · 남은 유료 주간 한도는 종료 시 소멸합니다"
                            )
                        } else {
                            format!(
                                "{provider} subscription ends D-{days} · remaining paid weekly quota expires"
                            )
                        };
                        reasons.push(headline.clone());
                        if earliest_banked_hours.is_none_or(|h| h > 24.0) {
                            let tip = if final_cycle_hours.is_some() {
                                localized(
                                    "현재 잔여분은 주간 리셋 전 소진하고, 리셋 직후 열리는 마지막 충전분도 종료 전에 모두 사용하세요.",
                                    "Finish current quota before weekly reset, then burn the final refill cycle before subscription ends.",
                                )
                            } else {
                                localized(
                                    "구독 종료 전 주간 한도를 사용하세요.",
                                    "Use the paid weekly quota before your subscription ends.",
                                )
                            };
                            primary_action = Some((headline, format!("{tip} {subscription_note}")));
                        }
                    }
                } else if days <= 3 && effective_rem >= 20.0 {
                    score += 20.0 * tier_weight.min(1.3);
                    reasons.push(if ko {
                        format!("재결제 D-{} · 결제 전 잔여 회수 구간", days)
                    } else {
                        format!("Renewal D-{} · pre-billing burn window", days)
                    });
                    if primary_action.is_none() {
                        primary_action = Some(if ko {
                            (
                                format!("재결제 D-{} — 결제 전 잔여 토큰 소진 추천", days),
                                "곧 다음 달 결제가 진행됩니다. 남은 한도를 소진하거나 해지를 검토하세요.".into(),
                            )
                        } else {
                            (
                                format!("Renewal D-{} — burn remaining quota before billing", days),
                                "Next billing cycle is around the corner. Use remaining tokens or review whether to renew.".into(),
                            )
                        });
                    }
                }
            }

            if let Some(hours) = prepaid_deadline.map(|at| hours_until(at, now)) {
                if prepaid_usd > 0.0 && (0.0..=168.0).contains(&hours) {
                    let amount_weight = (prepaid_usd / 10.0).ln_1p();
                    score += if hours <= 72.0 {
                        (18.0 + amount_weight * 8.0).min(36.0)
                    } else {
                        (10.0 + amount_weight * 5.0).min(22.0)
                    };
                    reasons.push(if ko {
                        format!("선불·프로모션 크레딧 ${prepaid_usd:.2} 사용 기한까지 {hours:.0}시간 남았습니다.")
                    } else {
                        format!("Use ${prepaid_usd:.2} in prepaid or promotional credits within {hours:.0}h.")
                    });
                }
            }
            if codex_prepaid_units
                && prepaid_usd == 0.0
                && sub_end_hours.is_some_and(|h| (0.0..=168.0).contains(&h))
            {
                score += 6.0;
                reasons.push(
                    localized(
                        "구독 종료 전 Codex 선불 크레딧을 사용할 수 있습니다.",
                        "Use available Codex prepaid credits before the subscription ends.",
                    )
                    .into(),
                );
            }

            // 6. Global Reset News / Official Upcoming Reset / Promo Events boost
            // Works symmetrically for ALL 3 providers (Codex @thsottiaux, Antigravity @_mohansolo, Claude @ClaudeDevs)!
            if let Some(ur) = active_global_reset {
                let eff_rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                let rem_val = token_est.remaining_weekly_value_usd.unwrap_or(0.0);
                if eff_rem > 5.0 || rem_val >= 3.0 {
                    let hrs_until = ur
                        .target_at
                        .map(|t| ((t - now).num_minutes() as f64 / 60.0).max(0.2))
                        .unwrap_or(18.0);
                    let time_mult = if hrs_until <= 6.0 {
                        1.30
                    } else if hrs_until <= 12.0 {
                        1.18
                    } else if hrs_until <= 24.0 {
                        1.05
                    } else if hrs_until <= 48.0 {
                        0.80
                    } else {
                        0.55
                    };
                    // Weight by BOTH real subscription value at risk ($ evaporating for free) AND
                    // remaining percentage, so e.g. 19% of a $500 Pro Max (~$22 / 3.4B tok) isn't
                    // penalized below a routine 5h window on a smaller plan with 6+ days left!
                    let val_pts = if rem_val >= 1.0 {
                        (16.0 + (rem_val / 3.0).ln_1p() * 16.5).min(68.0)
                    } else {
                        0.0
                    };
                    let pct_pts = (eff_rem / 100.0) * 48.0 * tier_weight.min(1.4);
                    let pts = (val_pts.max(pct_pts) * time_mult).min(78.0);
                    score += pts;

                    let local_str = ur
                        .target_at
                        .map(|t| format_local_reset_ko_en(t, ko))
                        .unwrap_or_else(|| if ko { "곧 예정".into() } else { "Soon".into() });
                    let rem_tok_str = token_est
                        .remaining_weekly_tokens
                        .map(|t| format!("~{} tok", format_tokens_short(t)))
                        .unwrap_or_else(|| format!("{:.0}%", eff_rem));
                    let rem_val_str = token_est
                        .remaining_weekly_value_usd
                        .filter(|v| *v >= 1.0)
                        .map(|v| format!(" (≈ ${:.0})", v))
                        .unwrap_or_default();

                    reasons.insert(
                        0,
                        if ko {
                            format!(
                                "🚨 공식 글로벌 리셋 예고 · {:.0}시간 뒤 ({}) · 잔여 {}{} 무료 초기화 전 선소진!",
                                hrs_until.max(1.0),
                                local_str,
                                rem_tok_str,
                                rem_val_str
                            )
                        } else {
                            format!(
                                "🚨 Official Global Reset in {:.0}h ({}) · burn {}{} before free wipe!",
                                hrs_until.max(1.0),
                                local_str,
                                rem_tok_str,
                                rem_val_str
                            )
                        },
                    );

                    // Override routine primary_action unless a Banked Reset is literally expiring sooner
                    let banked_sooner = earliest_banked_hours.is_some_and(|bh| bh <= hrs_until);
                    if !banked_sooner {
                        primary_action = Some(if ko {
                            (
                                format!(
                                    "🚨 공식 글로벌 리셋 {:.0}시간 뒤 ({}) — {} 지금 풀소진!",
                                    hrs_until.max(1.0),
                                    local_str,
                                    rem_tok_str
                                ),
                                format!(
                                    "{} 공식 예고: \"{}\" — 로컬 시간 {}에 무료 초기화되므로 지금 최우선으로 태우세요!",
                                    ur.author, ur.summary, local_str
                                ),
                            )
                        } else {
                            (
                                format!(
                                    "🚨 Official Global Reset in {:.0}h ({}) — burn {} now!",
                                    hrs_until.max(1.0),
                                    local_str,
                                    rem_tok_str
                                ),
                                format!(
                                    "{} announced: \"{}\" — resets at {} local time. Burn remaining quota before it refills for free!",
                                    ur.author, ur.summary, local_str
                                ),
                            )
                        });
                    }
                }
            } else if acc.provider == ProviderKind::Codex {
                if codex_prob_24h >= 40 {
                    score += 20.0;
                    reasons.push(if ko {
                        format!("codex-reset.com 24h 리셋 확률 {}%", codex_prob_24h)
                    } else {
                        format!("codex-reset.com 24h reset odds {}%", codex_prob_24h)
                    });
                    if primary_action.is_none() && has_usable_quota {
                        primary_action = Some(if ko {
                            (
                                format!("글로벌 리셋 확률 {}% — Codex 선소진 유리", codex_prob_24h),
                                "무료 리셋 가능성이 높으므로 현재 남은 Codex 용량을 먼저 소진하세요.".into(),
                            )
                        } else {
                            (
                                format!("Global reset odds {}% — cook Codex first", codex_prob_24h),
                                "High probability of a free global reset soon — burn your current Codex quota aggressively.".into(),
                            )
                        });
                    }
                } else if codex_prob_48h >= 55 {
                    score += 10.0;
                    reasons.push(if ko {
                        format!("codex-reset.com 48h 리셋 확률 {}%", codex_prob_48h)
                    } else {
                        format!("codex-reset.com 48h reset odds {}%", codex_prob_48h)
                    });
                } else if has_recent_codex_banked_news && !banked.is_empty() {
                    score += 4.0;
                }
            }

            for promo in &store.promo_events {
                if !promo.active || promo.expires_at.is_some_and(|exp| exp <= now) {
                    continue;
                }
                if promo.provider.is_none() || promo.provider == Some(acc.provider) {
                    score += 18.0;
                    reasons.push(if ko {
                        format!("이벤트: {}", promo.title)
                    } else {
                        format!("Event: {}", promo.title)
                    });
                    if primary_action.is_none() && has_usable_quota {
                        primary_action = Some((
                            if ko {
                                format!("프로모션: {}", promo.title)
                            } else {
                                format!("Active promo: {}", promo.title)
                            },
                            promo.description.clone(),
                        ));
                    }
                }
            }

            if score == 0.0 {
                let rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                score = (rem * 0.15 * tier_weight).clamp(5.0, 25.0);
            }
        } else {
            // Account is currently NOT immediately usable (5h rate-limited, weekly 0%, or sync error).
            // Never leak active-burn headlines or outrank usable accounts unless an urgent Banked Reset
            // is genuinely usable right now!
            if is_session_empty && !is_weekly_empty && !has_usable_banked_now {
                let resume_str = session_win
                    .and_then(|w| w.resets_at)
                    .filter(|r| *r > now)
                    .map(|r| {
                        let mins = (r - now).num_minutes().max(1);
                        let h = mins / 60;
                        let m = mins % 60;
                        if ko {
                            if h > 0 {
                                format!("{h}시간 {m}분 후 ({})", format_local_reset_ko_en(r, true))
                            } else {
                                format!("{m}분 후 ({})", format_local_reset_ko_en(r, true))
                            }
                        } else if h > 0 {
                            format!("{h}h {m}m ({})", format_local_reset_ko_en(r, false))
                        } else {
                            format!("{m}m ({})", format_local_reset_ko_en(r, false))
                        }
                    });
                let wk_pct = weekly_rem.unwrap_or(0.0);
                score = 2.0;
                reasons.push(if let Some(ref rs) = resume_str {
                    if ko {
                        format!("⏳ 5h 세션 0% 대기 중 — {rs} 재개 (주간 {wk_pct:.0}% 남음)")
                    } else {
                        format!("⏳ 5h session at 0% — resumes in {rs} ({wk_pct:.0}% weekly left)")
                    }
                } else if ko {
                    format!("⏳ 5h 세션 0% 대기 중 (주간 {wk_pct:.0}% 남음)")
                } else {
                    format!("⏳ 5h session at 0% ({wk_pct:.0}% weekly left)")
                });
                primary_action = Some(if let Some(ref rs) = resume_str {
                    if ko {
                        (
                            format!("{} — 5h 한도 대기 중 ({rs} 재개)", token_est.tier_label),
                            format!("지금은 5h 제한으로 호출 불가합니다. {rs}에 재개되면 남은 주간 {wk_pct:.0}%를 마저 소진하세요."),
                        )
                    } else {
                        (
                            format!("{} — 5h rate-limited (resumes in {rs})", token_est.tier_label),
                            format!("Cannot run requests until the 5h window resets in {rs}. Switch to another usable account for now."),
                        )
                    }
                } else if ko {
                    (
                        format!("{} — 5h 한도 대기 중", token_est.tier_label),
                        "5h 세션이 복구될 때까지 다른 가용 계정을 먼저 사용하세요.".into(),
                    )
                } else {
                    (
                        format!("{} — 5h rate-limited", token_est.tier_label),
                        "Switch to another usable account until the 5h window resets.".into(),
                    )
                });
            } else if has_usable_banked_now {
                if let Some(hrs) = earliest_banked_hours {
                    if hrs <= 24.0 {
                        score = (68.0 * tier_weight.min(1.25)).min(95.0);
                    } else if hrs <= 72.0 {
                        score = (42.0 * tier_weight.min(1.2)).min(60.0);
                    } else {
                        // Distant Banked Reset (>72h away) on an empty account: keep below healthy paid accounts
                        // with immediately usable quota!
                        score = (11.0 * tier_weight.min(1.15)).min(14.0);
                    }
                } else {
                    score = 12.0;
                }
                reasons.push(if ko {
                    format!("한도 소진 → Banked Reset {}개 즉시 발동 가능", banked.len())
                } else {
                    format!("Quota empty — {} Banked Resets ready to trigger", banked.len())
                });
                primary_action = Some(if ko {
                    (
                        format!("{} — Banked Reset {}개 즉시 발동 가능", token_est.tier_label, banked.len()),
                        format!("{} 설정에서 Banked Reset을 발동해 주간 한도를 즉시 복구하세요.", acc.provider.display_name()),
                    )
                } else {
                    (
                        format!("{} — {} Banked Resets ready to trigger", token_est.tier_label, banked.len()),
                        format!("Trigger a Banked Reset in {} settings to restore full weekly quota immediately.", acc.provider.display_name()),
                    )
                });
            } else if missing_primary_quota {
                reasons.push(localized("기본 한도 정보 없음", "Primary quota unavailable").into());
            } else if let Some(ur) = active_global_reset {
                score = 3.0;
                let local_str = ur
                    .target_at
                    .map(|t| format_local_reset_ko_en(t, ko))
                    .unwrap_or_else(|| if ko { "곧 예정".into() } else { "Soon".into() });
                reasons.push(if ko {
                    format!("한도 0% · 무료 공식 글로벌 리셋 대기 중 ({local_str}) — 리셋권·추가 크레딧 소모 금지!")
                } else {
                    format!("At 0% · waiting for free Official Global Reset ({local_str}) — hold Banked Resets & avoid extra credits!")
                });
                primary_action = Some(if ko {
                    (
                        format!("{} — 공식 글로벌 리셋 대기 중 ({local_str})", token_est.tier_label),
                        "곧 무료로 한도가 초기화됩니다. Banked Reset이나 유료 Extra Credits를 태우지 말고 기다리세요.".into(),
                    )
                } else {
                    (
                        format!("{} — waiting for free Global Reset ({local_str})", token_est.tier_label),
                        "Free reset is imminent — hold your Banked Resets and avoid burning Extra Credits.".into(),
                    )
                });
            } else {
                score = 1.0;
                reasons.push(
                    if ko {
                        "현재 한도 소진됨 (리셋 대기)"
                    } else {
                        "Quota exhausted (waiting for reset)"
                    }
                    .into(),
                );
            }
        }

        if acc.provider == ProviderKind::Claude && session_mode == Session5hMode::WeeklyOnly {
            // Keep the tier/value summary (or account state) first on every surface.
            reasons.insert(1.min(reasons.len()), claude_weekly_only_reason(ko).into());
        }

        if acc.enabled && claude_cutoff_banked_count > 0 {
            reasons.push(format!("{claude_forfeit_note} ({claude_cutoff_banked_count})"));
            if let Some(hrs) = earliest_banked_hours.filter(|h| *h <= 168.0) {
                if has_usable_quota {
                    score += if hrs <= 72.0 { 10.0 } else { 6.0 };
                }
                if has_usable_quota || has_usable_banked_now {
                    let tip = localized(
                        "남은 유료 주간 한도를 소진한 뒤 구독이 끝나기 전에 리셋권을 사용하세요.",
                        "Use any remaining weekly quota, then trigger the Banked Resets before the subscription ends.",
                    );
                    // Preserve an earlier nominal reset deadline or imminent free global reset.
                    if global_reset_within_24h
                        || (hrs <= 24.0 && sub_end_hours.is_some_and(|end| hrs < end))
                    {
                        if let Some((_, action_tip)) = &mut primary_action {
                            action_tip.push(' ');
                            action_tip.push_str(claude_forfeit_note);
                        }
                    } else {
                        primary_action = Some((claude_forfeit_note.into(), tip.into()));
                    }
                }
            }
        }
        if acc.enabled && surviving_banked_count > 0 {
            reasons.push(format!("{codex_survival_note} ({surviving_banked_count})"));
            if banked.iter().filter(|b| survives_cutoff(b)).any(|b| {
                b.expires_at
                    .zip(sub_end_at)
                    .is_some_and(|(exp, end)| hours_until(exp, end) <= 168.0)
            }) {
                reasons.push(localized(
                    "구독 종료 후 7일 안에 만료되는 Codex 리셋권이 있습니다.",
                    "At least one Codex Banked Reset expires within 7 days after the subscription ends.",
                ).into());
            }
        }
        let credits_lock_note = localized(
            "구독 종료 시 추가 크레딧 사용이 잠깁니다. 후불 지출 한도는 소진할 필요가 없습니다.",
            "Extra credits freeze when the subscription ends. A postpaid spending limit carries no prepaid value to burn.",
        );
        if acc.enabled
            && ending_within_14d
            && !acc.billing.extra_credits_is_prepaid
            && extra_balance > 0.0
        {
            reasons.push(credits_lock_note.into());
        }

        raw_scores.insert(acc.id.clone(), score);
        score = score.clamp(0.0, 100.0);

        let native_app_note = match acc.native_app_note.as_deref().map(str::trim) {
            None
            | Some("")
            | Some("Codex 앱 / CLI")
            | Some("Antigravity 앱 (Neon / Claude)")
            | Some("Claude Code / 웹") => acc.provider.default_native_app().to_owned(),
            Some(custom) => custom.to_owned(),
        };

        let (headline, action_tip) = primary_action.unwrap_or_else(|| {
            if has_usable_banked_now {
                if ko {
                    (
                        format!("{} — Banked Reset {}개 즉시 발동 가능", token_est.tier_label, banked.len()),
                        format!("{} 설정에서 Banked Reset을 발동해 주간 한도를 즉시 복구하세요.", acc.provider.display_name()),
                    )
                } else {
                    (
                        format!("{} — {} Banked Resets ready to trigger", token_est.tier_label, banked.len()),
                        format!("Trigger a Banked Reset in {} settings to restore full weekly quota immediately.", acc.provider.display_name()),
                    )
                }
            } else if !has_usable_quota {
                if ko {
                    (
                        "리셋 대기 중".into(),
                        "다음 리셋까지 다른 계정을 먼저 사용하세요.".into(),
                    )
                } else {
                    (
                        "Waiting for quota reset".into(),
                        "Switch to another account until the next reset window.".into(),
                    )
                }
            } else if let (Some(rem_tok), Some(rem_val)) = (
                token_est.remaining_weekly_tokens,
                token_est.remaining_weekly_value_usd,
            ) {
                if ko {
                    (
                        format!(
                            "{} — 예상 잔여 ~{} tok (주간 가치 ≈ ${:.0})",
                            token_est.tier_label,
                            format_tokens_short(rem_tok),
                            rem_val
                        ),
                        format!(
                            "{}에서 우선 사용하면 유료 쿼터 가치 손실을 가장 줄일 수 있습니다.",
                            native_app_note
                        ),
                    )
                } else {
                    (
                        format!(
                            "{} — ~{} tok remaining (≈ ${:.0}/wk)",
                            token_est.tier_label,
                            format_tokens_short(rem_tok),
                            rem_val
                        ),
                        format!(
                            "Cook this first in {} to maximize paid quota value.",
                            native_app_note
                        ),
                    )
                }
            } else if ko {
                (
                    format!("{} — 여유 한도 사용 가능", token_est.tier_label),
                    format!("{}에서 바로 작업을 시작하세요.", native_app_note),
                )
            } else {
                (
                    format!("{} — fresh quota available", token_est.tier_label),
                    format!("Ready to cook in {}.", native_app_note),
                )
            }
        });

        let urgency = if score >= 65.0 {
            "critical"
        } else if score >= 40.0 {
            "high"
        } else if score >= 20.0 {
            "medium"
        } else {
            "low"
        };

        let task_tags = if acc.task_tags.is_empty() {
            acc.provider.default_task_tags()
        } else {
            acc.task_tags.clone()
        };

        let perks = crate::perks::resolve_account_perks(
            acc,
            store.default_country.as_deref(),
            host_tz.as_deref(),
            None,
            ko,
        );
        if acc.enabled {
            let event = |id, kind: &str, at, days| TimelineEvent {
                provider: Some(acc.provider),
                account_id: Some(acc.id.clone()),
                account_label: acc.label.clone(),
                ..timeline_event(id, kind, at, days)
            };
            let weekly_value = (token_est.effective_monthly_usd / 4.33 * 10.0).round() / 10.0;
            for b in &banked {
                let Some(at) = effective_banked_expiry(b) else {
                    continue;
                };
                let Some(days) = timeline_days(at, now) else {
                    continue;
                };
                let cutoff = b.cutoff_by_subscription == Some(true);
                let policy = if cutoff {
                    Some(("forfeit_on_cancel", claude_forfeit_note))
                } else if survives_cutoff(b) {
                    Some(("survives_on_resubscribe", codex_survival_note))
                } else {
                    None
                };
                timeline.push(TimelineEvent {
                    title: if ko {
                        format!("{} 만료", b.label)
                    } else {
                        format!("{} expires", b.label)
                    },
                    detail: format!(
                        "~{} tok · ≈ ${weekly_value:.1}",
                        format_tokens_short(token_est.weekly_capacity_tokens)
                    ),
                    urgent: days <= if cutoff { 7.0 } else { 5.0 },
                    nominal_at: b.expires_at.filter(|_| cutoff),
                    value_usd: Some(weekly_value),
                    tokens: Some(token_est.weekly_capacity_tokens),
                    policy_tag: policy.map(|(tag, _)| tag.into()),
                    policy_note: policy.map(|(_, note)| note.into()),
                    ..event(format!("tl-br-{}-{}", acc.id, b.id), "banked_expiry", at, days)
                });
            }

            if let Some(resets_at) = weekly_win.and_then(|w| w.resets_at) {
                let cutoff = sub_end_at.filter(|at| *at < resets_at);
                let at = cutoff.unwrap_or(resets_at);
                if let Some(days) = timeline_days(at, now) {
                    let rem = weekly_rem.unwrap_or_default();
                    let title = if cutoff.is_some() {
                        localized("유료 주간 한도 종료", "Paid weekly quota ends")
                    } else {
                        localized("주간 쿼터 초기화", "Weekly quota reset")
                    };
                    let amount = token_est
                        .remaining_weekly_tokens
                        .map(|t| format!("~{} tok", format_tokens_short(t)))
                        .or_else(|| weekly_rem.map(|r| format!("{r:.0}%")));
                    let detail = amount
                        .map(|s| {
                            if ko {
                                format!("{s} 남음")
                            } else {
                                format!("{s} left")
                            }
                        })
                        .unwrap_or_default();
                    timeline.push(TimelineEvent {
                        title: title.into(),
                        detail,
                        urgent: if cutoff.is_some() { days <= 3.0 && rem >= 15.0 } else { days <= 1.5 && rem >= 25.0 },
                        nominal_at: cutoff.map(|_| resets_at),
                        value_usd: token_est.remaining_weekly_value_usd,
                        tokens: token_est.remaining_weekly_tokens,
                        remaining_percent: weekly_rem,
                        policy_tag: cutoff.map(|_| "forfeit_on_cancel".into()),
                        policy_note: cutoff.map(|_| localized(
                            "주간 리셋 전에 구독이 끝나 남은 유료 주간 한도가 소멸합니다.",
                            "The subscription ends before the weekly reset. Remaining paid weekly quota expires at that cutoff.",
                        ).into()),
                        ..event(format!("tl-wk-{}", acc.id), "weekly_reset", at, days)
                    });
                }
                // When a non-renewing subscription resets BEFORE ending, a brand-new 100% weekly
                // refill unlocks for the final hours until subscription_end — emit `final_cycle`!
                if let Some(end) = sub_end_at.filter(|e| resets_at > now && resets_at < *e) {
                    if let Some(days) = timeline_days(end, now) {
                        let span_hrs = hours_until(end, resets_at).max(1.0);
                        let span_str = if span_hrs >= 48.0 {
                            if ko { format!("{:.1}일", span_hrs / 24.0) } else { format!("{:.1}d", span_hrs / 24.0) }
                        } else if ko {
                            format!("{:.0}시간", span_hrs)
                        } else {
                            format!("{:.0}h", span_hrs)
                        };
                        timeline.push(TimelineEvent {
                            title: if ko {
                                format!("마지막 주간 충전분 ({span_str})")
                            } else {
                                format!("Final weekly refill ({span_str})")
                            },
                            detail: format!(
                                "100% · ~{} tok · ≈ ${weekly_value:.0}",
                                format_tokens_short(token_est.weekly_capacity_tokens)
                            ),
                            urgent: days <= 7.0,
                            nominal_at: Some(resets_at),
                            value_usd: Some(weekly_value),
                            tokens: Some(token_est.weekly_capacity_tokens),
                            remaining_percent: Some(100.0),
                            policy_tag: Some("forfeit_on_cancel".into()),
                            policy_note: Some(
                                if ko {
                                    format!("주간 리셋 직후 100%가 새로 충전되지만 {span_str} 뒤 구독이 종료되며 즉시 소멸합니다.")
                                } else {
                                    format!("A fresh 100% weekly refill unlocks at reset, then expires {span_str} later when the subscription ends.")
                                },
                            ),
                            ..event(format!("tl-final-{}", acc.id), "final_cycle", end, days)
                        });
                    }
                }
            }

            if let Some(days) = renewal_days_left.filter(|d| (0..=35).contains(d)) {
                if let Some(at) = sub_end_at.filter(|at| *at >= now) {
                    let tag = match acc.provider {
                        ProviderKind::Claude => "forfeit_on_cancel",
                        ProviderKind::Codex => "survives_on_resubscribe",
                        ProviderKind::Antigravity => "credits_locked",
                    };
                    let has_final_cycle = weekly_win
                        .and_then(|w| w.resets_at)
                        .is_some_and(|wk| wk > now && wk < at);
                    let weekly_note = if has_final_cycle {
                        localized(
                            "리셋 후 마지막 주간 충전분이 종료 시 소멸합니다.",
                            "The final weekly refill after reset expires at cutoff.",
                        )
                    } else {
                        localized(
                            "남은 유료 주간 한도가 소멸합니다.",
                            "Remaining paid weekly quota expires.",
                        )
                    };
                    let end_value_usd = if has_final_cycle {
                        Some(((weekly_value + weekly_value * claude_cutoff_banked_count as f64) * 10.0).round() / 10.0)
                    } else {
                        token_est
                            .remaining_weekly_value_usd
                            .or_else(|| (claude_cutoff_banked_count > 0).then_some(0.0))
                            .map(|v| ((v + weekly_value * claude_cutoff_banked_count as f64) * 10.0).round() / 10.0)
                    };
                    timeline.push(TimelineEvent {
                        title: localized("구독 종료", "Subscription ends").into(),
                        detail: format!("{weekly_note} {subscription_note}"),
                        urgent: days <= 3,
                        value_usd: end_value_usd,
                        policy_tag: Some(tag.into()),
                        policy_note: Some(subscription_note.into()),
                        ..event(format!("tl-end-{}", acc.id), "subscription_end", at, days as f64)
                    });
                } else if acc.billing.auto_renew {
                    // Preserve the calendar-day countdown and noon UTC timestamp for renewals.
                    let at = next_renewal_iso
                        .as_deref()
                        .and_then(|iso| NaiveDate::parse_from_str(iso, "%Y-%m-%d").ok())
                        .and_then(|d| d.and_hms_opt(12, 0, 0))
                        .map(|dt| dt.and_utc());
                    if let Some(at) = at {
                        timeline.push(TimelineEvent {
                            title: localized("구독 재결제", "Subscription renewal").into(),
                            detail: token_est.tier_label.clone(),
                            urgent: days <= 3,
                            value_usd: Some(token_est.effective_monthly_usd),
                            policy_tag: Some("auto_renew".into()),
                            policy_note: Some(
                                localized(
                                    "다음 결제 주기가 자동으로 시작됩니다.",
                                    "Automatic billing starts the next subscription period.",
                                )
                                .into(),
                            ),
                            ..event(format!("tl-ren-{}", acc.id), "renewal", at, days as f64)
                        });
                    }
                }
            }

            if let Some(at) = prepaid_deadline.filter(|_| prepaid_usd > 0.0) {
                if let Some(days) = timeline_days(at, now) {
                    timeline.push(TimelineEvent {
                        title: localized("선불 크레딧 사용 기한", "Prepaid credit deadline").into(),
                        detail: format!("${prepaid_usd:.2}"),
                        urgent: days <= 7.0,
                        value_usd: Some(prepaid_usd),
                        policy_tag: Some("prepaid_at_risk".into()),
                        policy_note: Some(
                            localized(
                                "기한 전에 선불·프로모션 잔액을 사용하세요.",
                                "Use the prepaid or promotional balance before this deadline.",
                            )
                            .into(),
                        ),
                        ..event(format!("tl-prepaid-{}", acc.id), "credit_expiry", at, days)
                    });
                }
            }
            // A separate API balance may lock even when a manual USD promotion has its own expiry.
            if let Some(at) = sub_end_at.filter(|_| extra_balance > 0.0 && !api_balance_in_prepaid_usd) {
                if let Some(days) = timeline_days(at, now) {
                    let note = if acc.billing.extra_credits_is_prepaid {
                        localized(
                            "구독 종료 시 남은 크레딧이 잠깁니다.",
                            "Unused credits lock when the subscription ends.",
                        )
                    } else {
                        credits_lock_note
                    };
                    timeline.push(TimelineEvent {
                        title: localized("추가 크레딧 잠김", "Extra credits lock").into(),
                        detail: format!("{extra_balance:.2}"),
                        policy_tag: Some("credits_locked".into()),
                        policy_note: Some(note.into()),
                        ..event(format!("tl-lock-{}", acc.id), "credit_expiry", at, days)
                    });
                }
            }
            if !subscription_ended {
                timeline.extend(crate::perks::perk_credit_expiry_events(
                    acc,
                    &perks,
                    next_renewal_iso.as_deref(),
                    now,
                    ko,
                ));
            }
        }

        if acc.enabled && (has_usable_quota || has_usable_banked_now) {
            recommendations.push(BurnRecommendation {
                rank: 0,
                account_id: acc.id.clone(),
                provider: acc.provider,
                provider_name: acc.provider.display_name().to_owned(),
                label: acc.label.clone(),
                email: acc.email.clone(),
                tier_label: token_est.tier_label.clone(),
                native_app_note: native_app_note.clone(),
                task_tags: task_tags.clone(),
                score: (score * 10.0).round() / 10.0,
                urgency: urgency.to_owned(),
                headline,
                action_tip,
                reasons: reasons.clone(),
                session_remaining: session_rem,
                session_5h_mode: Some(session_mode),
                weekly_remaining: weekly_rem,
                remaining_weekly_tokens: token_est.remaining_weekly_tokens,
                total_available_tokens: token_est.total_available_tokens,
                remaining_weekly_value_usd: token_est.remaining_weekly_value_usd,
                total_available_value_usd: token_est.total_available_value_usd,
                banked_count: banked.len(),
                earliest_banked_expiry_hours: earliest_banked_hours,
                renewal_days_left,
                auto_renew: acc.billing.auto_renew,
                subscription_cutoff_risk: ending_within_14d && !subscription_ended,
                surviving_banked_count,
            });
        }

        let is_active_codex = acc.provider == ProviderKind::Codex
            && active_codex_account_id.as_deref().is_some_and(|aid| {
                acc.credentials
                    .as_ref()
                    .and_then(|c| c.external_account_id.as_deref())
                    .is_some_and(|ext| ext == aid)
            });
        let is_active_local = is_active_codex
            || (acc.provider == ProviderKind::Claude && active_claude_account_id.as_ref() == Some(&acc.id))
            || (acc.provider == ProviderKind::Antigravity && active_antigravity_account_id.as_ref() == Some(&acc.id));

        public_accounts.push(PublicAccount {
            id: acc.id.clone(),
            provider: acc.provider,
            provider_name: acc.provider.display_name().to_owned(),
            source: acc.source,
            label: acc.label.clone(),
            email: acc.email.clone(),
            external_account_id: acc
                .credentials
                .as_ref()
                .and_then(|c| c.external_account_id.clone()),
            plan: acc.plan.clone().or_else(|| acc.billing.plan_name.clone()),
            native_app_note,
            preferred_browser: acc.preferred_browser.clone(),
            task_tags,
            billing: acc.billing.clone(),
            next_renewal_iso,
            renewal_days_left,
            banked_resets: banked,
            earliest_banked_expiry_hours: earliest_banked_hours,
            windows,
            session_5h_mode: Some(session_mode),
            extra_credits_balance: acc.extra_credits_balance,
            token_estimate: token_est,
            perks,
            api_credit_vault: store.api_credit_vaults.get(&acc.id).cloned().map(|mut v| {
                v.exhausted = crate::api_credits::is_vault_exhausted_for_account(
                    acc,
                    store,
                    &v,
                    now,
                );
                v
            }),
            last_synced_at: acc.last_synced_at,
            last_error: acc.last_error.clone(),
            has_credentials: acc.credentials.is_some(),
            is_active_local,
            is_active_api_credit: store
                .active_api_accounts
                .get(&acc.provider)
                .map(String::as_str)
                == Some(acc.id.as_str()),
            enabled: acc.enabled,
            burn_score: (score * 10.0).round() / 10.0,
            burn_reasons: reasons,
        });
    }

    let compare_scores = |a_id: &str, a_score: f64, b_id: &str, b_score: f64| {
        let a_raw = raw_scores.get(a_id).copied().unwrap_or(a_score);
        let b_raw = raw_scores.get(b_id).copied().unwrap_or(b_score);
        b_raw.partial_cmp(&a_raw)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b_score.partial_cmp(&a_score).unwrap_or(std::cmp::Ordering::Equal))
    };
    recommendations.sort_by(|a, b| compare_scores(&a.account_id, a.score, &b.account_id, b.score));
    for (i, rec) in recommendations.iter_mut().enumerate() {
        rec.rank = i + 1;
    }

    public_accounts.sort_by(|a, b| compare_scores(&a.id, a.burn_score, &b.id, b.burn_score));

    // Only show official global resets whose target is still in the future.
    for ur in &news.upcoming_resets {
        let Some(target) = ur.target_at else { continue };
        if target <= now {
            continue;
        }
        let mins_left = (target - now).num_minutes().max(0);
        if let Some(days) = timeline_days(target, now) {
            let short_countdown = if mins_left < 60 {
                if ko {
                    format!("{}분 뒤", mins_left.max(1))
                } else {
                    format!("in {}m", mins_left.max(1))
                }
            } else if mins_left < 1440 {
                let hrs = (mins_left as f64 / 60.0).round() as i64;
                if ko {
                    format!("{}시간 뒤", hrs.max(1))
                } else {
                    format!("in {}h", hrs.max(1))
                }
            } else {
                let d = (mins_left as f64 / 1440.0).ceil() as i64;
                if ko {
                    format!("{}일 뒤", d)
                } else {
                    format!("in {}d", d)
                }
            };
            timeline.push(TimelineEvent {
                provider: Some(ur.provider),
                account_label: ur.author.clone(),
                title: if ko {
                    "🚨 공식 글로벌 리셋 예고".into()
                } else {
                    "🚨 Official Global Reset".into()
                },
                detail: short_countdown,
                urgent: days <= 2.0,
                ..timeline_event(
                    format!("tl-global-reset-{}", ur.id),
                    "global_reset",
                    target,
                    days.max(0.0),
                )
            });
        }
    }

    for promo in &store.promo_events {
        if !promo.active {
            continue;
        }
        if let Some(exp) = promo.expires_at {
            if let Some(days) = timeline_days(exp, now) {
                timeline.push(TimelineEvent {
                    provider: promo.provider,
                    account_label: promo
                        .provider
                        .map(|p| p.display_name().to_owned())
                        .unwrap_or_else(|| "All".into()),
                    title: promo.title.clone(),
                    detail: promo.description.clone(),
                    urgent: days <= 2.0,
                    ..timeline_event(format!("tl-promo-{}", promo.id), "promo_expiry", exp, days)
                });
            }
        }
    }

    timeline.sort_by_key(|e| e.at);

    DashboardResponse {
        generated_at: now,
        summary: DashboardSummary {
            total_accounts: public_accounts.len(),
            total_banked_resets,
            expiring_banked_resets_72h,
            expiring_banked_resets_7d,
            upcoming_renewals_7d,
            ending_subscriptions_7d,
            ending_subscriptions_14d,
            total_remaining_tokens,
            total_banked_tokens,
            total_available_tokens,
            total_remaining_weekly_value_usd: (total_remaining_weekly_value_usd * 10.0).round()
                / 10.0,
            total_available_value_usd: (total_available_value_usd * 10.0).round() / 10.0,
            monthly_cost_krw,
            monthly_cost_usd: (monthly_cost_usd * 10.0).round() / 10.0,
        },
        recommendations,
        timeline,
        accounts: public_accounts,
        news,
        promo_events: store.promo_events.clone(),
        notifications: store.notifications.clone(),
        auto_start_5h: store.auto_start_5h.clone(),
        auto_redeem_banked: store.auto_redeem_banked.clone(),
        keep_awake_for_banked_redeem: false,
        auto_failover_codex: store.auto_failover_codex,
        menu_bar_mode: if store.menu_bar_mode.is_empty() {
            "overall".into()
        } else {
            store.menu_bar_mode.clone()
        },
        sync_interval_mins: match store.sync_interval_mins {
            5 | 10 | 15 | 30 => store.sync_interval_mins,
            _ => 10,
        },
        service_status: Vec::new(),
        default_country: store.default_country.clone(),
        resolved_default_country: crate::perks::resolve_default_country(
            store.default_country.as_deref(),
            host_tz.as_deref(),
        )
        .to_owned(),
        active_api_accounts: store.active_api_accounts.clone(),
        api_credit_summaries: crate::api_credits::build_credit_pool(store, now)
            .into_iter()
            .map(|p| crate::models::ApiCreditAccountSummary {
                is_active_api_credit: store
                    .active_api_accounts
                    .get(&p.provider)
                    .map(String::as_str)
                    == Some(p.account_id.as_str()),
                account_id: p.account_id,
                provider: p.provider,
                has_key: p.has_key,
                has_admin_key: p.has_admin_key,
                monthly_allowance_usd: p.monthly_allowance_usd,
                spent_usd: p.spent_usd,
                remaining_usd: p.remaining_usd,
                balance_source: p.balance_source,
                live_synced_at: p.live_synced_at,
                resets_monthly: p.resets_monthly,
                next_expiry_iso: p.next_expiry_iso,
                days_until_expiry: p.days_until_expiry,
                exhausted: p.exhausted,
                over_allowance: p.over_allowance,
                verified_models: p.verified_models,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn make_account(
        id: &str,
        provider: ProviderKind,
        plan: &str,
        weekly_remaining: f64,
        weekly_reset_hours: i64,
        banked_expiry_hours: &[i64],
    ) -> AccountRecord {
        make_account_at(
            Utc::now(),
            id,
            provider,
            plan,
            weekly_remaining,
            weekly_reset_hours,
            banked_expiry_hours,
        )
    }

    fn make_account_at(
        now: DateTime<Utc>,
        id: &str,
        provider: ProviderKind,
        plan: &str,
        weekly_remaining: f64,
        weekly_reset_hours: i64,
        banked_expiry_hours: &[i64],
    ) -> AccountRecord {
        AccountRecord {
            id: id.into(),
            provider,
            source: AccountSource::OAuth,
            label: id.into(),
            email: None,
            plan: Some(plan.into()),
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: banked_expiry_hours
                .iter()
                .enumerate()
                .map(|(i, h)| BankedResetCredit {
                    id: format!("br-{i}"),
                    label: "Banked Reset".into(),
                    expires_at: Some(now + Duration::hours(*h)),
                    source: "codex_api".into(),
                    grant_id: None,
                    usable_now: None,
                    use_requires_limit: None,
                    effective_expires_at: None,
                    cutoff_by_subscription: None,
                    survival_policy: None,
                    clears: vec![],
                })
                .collect(),
            windows: vec![QuotaWindow {
                id: "weekly".into(),
                label: "Weekly (7d)".into(),
                remaining_percent: Some(weekly_remaining),
                used_percent: Some(100.0 - weekly_remaining),
                window_seconds: Some(604_800),
                resets_at: Some(now + Duration::hours(weekly_reset_hours)),
                extra_note: None,
            }],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: Some(now),
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: vec![],
        }
    }

    // A fixed instant at local end of day makes both calendar-day and hourly thresholds testable.
    fn policy_now() -> DateTime<Utc> {
        local_end_of_day_utc("2030-05-10").unwrap()
    }

    fn billing_iso(days: i64) -> String {
        (policy_now().with_timezone(&Local).date_naive() + Duration::days(days)).to_string()
    }

    fn ending(provider: ProviderKind, days: i64, resets: &[i64]) -> AccountRecord {
        let mut acc = make_account_at(
            policy_now(),
            provider.as_str(),
            provider,
            "Plus",
            50.0,
            192,
            resets,
        );
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some(billing_iso(days));
        acc
    }

    fn policy_dashboard(accounts: Vec<AccountRecord>, lang: &str) -> DashboardResponse {
        let store = PersistedStore {
            accounts,
            ..Default::default()
        };
        build_dashboard_at(&store, NewsSnapshot::default(), lang, policy_now())
    }

    fn event<'a>(dash: &'a DashboardResponse, account: &str, kind: &str) -> &'a TimelineEvent {
        dash.timeline
            .iter()
            .find(|e| e.account_id.as_deref() == Some(account) && e.kind == kind)
            .unwrap()
    }

    #[test]
    fn perk_country_and_claims_preserve_burn_scores_and_recommendation_order() {
        use serde_json::json;
        let dashboard = |country: &str, claimed: bool| {
            let now = policy_now();
            let mut codex =
                make_account_at(now, "codex", ProviderKind::Codex, "Pro 200", 80.0, 48, &[24]);
            let mut claude =
                make_account_at(now, "claude", ProviderKind::Claude, "Ultra", 45.0, 96, &[]);
            codex.billing.next_renewal_date = Some(billing_iso(3));
            claude.billing.next_renewal_date = Some(billing_iso(5));
            if claimed {
                codex.claimed_perks.push("openai_api_credits".into());
                claude.claimed_perks.push("claude_api_credits".into());
            }
            let store = PersistedStore {
                accounts: vec![claude, codex],
                default_country: Some(country.into()),
                ..Default::default()
            };
            build_dashboard_at(&store, NewsSnapshot::default(), "en", now)
        };
        let baseline = dashboard("US", false);
        assert_eq!(baseline.recommendations.len(), 2);
        for (country, claimed) in [("KR", false), ("US", true), ("KR", true)] {
            let dash = dashboard(country, claimed);
            assert_eq!(dash.resolved_default_country, country);
            assert_eq!(json!(dash.summary), json!(baseline.summary));
            assert_eq!(json!(dash.recommendations), json!(baseline.recommendations));
            assert_eq!(dash.accounts.len(), baseline.accounts.len());
            for (account, original) in dash.accounts.iter().zip(&baseline.accounts) {
                assert_eq!(account.id, original.id);
                assert_eq!(account.burn_score.to_bits(), original.burn_score.to_bits());
                assert_eq!(json!(account.token_estimate), json!(original.token_estimate));
                assert_eq!(account.perks.effective_country, country);
                let credit = account.perks.items.iter().find(|p| p.category == "api_credits").unwrap();
                assert_eq!(credit.claimed, claimed);
            }
        }
    }

    #[test]
    fn perk_credit_expiry_uses_the_renewal_and_only_monthly_credits() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let mut store = PersistedStore {
            default_country: Some("US".into()),
            ..Default::default()
        };
        for (id, provider, plan, days) in [
            ("codex", Codex, "Pro 200", 2),
            ("claude", Claude, "Ultra", 35),
            ("google", Antigravity, "20 TB", 7),
            ("ended", Codex, "Pro 200", 0),
            ("disabled", Claude, "Ultra", 2),
            ("later", Codex, "Pro 200", 36),
        ] {
            let mut acc = make_account_at(policy_now(), id, provider, plan, 50.0, 96, &[]);
            acc.enabled = id != "disabled";
            // At the exact local cutoff, the non-renewing subscription has already ended.
            acc.billing.auto_renew = id != "ended";
            acc.billing.next_renewal_date = Some(billing_iso(days));
            store.accounts.push(acc);
        }
        let dash = build_dashboard_at(&store, NewsSnapshot::default(), "en", policy_now());
        for (id, perk, days, value) in [
            ("codex", "openai_api_credits", 2, Some(200.0)),
            ("claude", "claude_api_credits", 35, Some(200.0)),
            ("google", "google_flow_credits", 7, None),
        ] {
            let expiry = event(&dash, id, "perk_credit_expiry");
            let date = billing_iso(days);
            assert_eq!(expiry.id, format!("tl-perk-{id}-{perk}-{date}"));
            assert_eq!(expiry.at, local_end_of_day_utc(&date).unwrap());
            assert_eq!(expiry.value_usd, value);
        }
        let google = dash.accounts.iter().find(|a| a.id == "google").unwrap();
        assert_eq!(google.perks.monthly_api_credit_usd, 40.0);
        assert_eq!(dash.timeline.iter().filter(|e| e.kind == "perk_credit_expiry").count(), 3);
    }

    #[test]
    fn local_billing_deadline_uses_2359_and_rejects_invalid_dates() {
        let end = local_end_of_day_utc("2030-05-10").unwrap().with_timezone(&Local);
        assert_eq!(end.format("%Y-%m-%d %H:%M:%S").to_string(), "2030-05-10 23:59:00");
        assert!(local_end_of_day_utc("2030-02-30").is_none());
        let mut acc = ending(ProviderKind::Claude, 2, &[600]);
        acc.billing.next_renewal_date = None;
        let dash = policy_dashboard(vec![acc], "en");
        let b = &dash.accounts[0].banked_resets[0];
        assert_eq!(b.effective_expires_at, b.expires_at);
        assert_eq!(b.cutoff_by_subscription, Some(false));
        assert!(!dash.recommendations[0].subscription_cutoff_risk);
    }

    #[test]
    fn final_quota_boost_uses_day_and_remaining_percent_thresholds() {
        let tier_weight = 1.0 + 0.1_f64.ln_1p() * 0.45;
        for (days, rem, points) in [(2, 10.0, 42.0), (5, 15.0, 28.0), (10, 25.0, 15.0)] {
            let mut acc = ending(ProviderKind::Antigravity, days, &[]);
            // Keep the same small capacity-value contribution in both cases.
            acc.windows[0].remaining_percent = Some(rem);
            let dash = policy_dashboard(vec![acc.clone()], "en");
            let est = &dash.accounts[0].token_estimate;
            let value_pts = if est.remaining_weekly_value_usd.unwrap() > 1.0 {
                est.daily_burn_target_usd.unwrap() * 1.1
            } else {
                0.0
            };
            let expected = ((value_pts + points * tier_weight) * 10.0).round() / 10.0;
            assert_eq!(dash.recommendations[0].score, expected);
            acc.windows[0].remaining_percent = Some(rem - 1.0);
            let below = policy_dashboard(vec![acc], "en");
            assert!(below.recommendations[0].score < expected);
        }
    }

    #[test]
    fn end_warning_preserves_more_urgent_reset_actions() {
        let codex = ending(ProviderKind::Codex, 2, &[5]);
        let dash = policy_dashboard(vec![codex], "en");
        assert!(
            dash.recommendations[0]
                .headline
                .contains("Banked Reset expires in 5h")
        );
        let store = PersistedStore {
            accounts: vec![ending(ProviderKind::Claude, 3, &[600])],
            ..Default::default()
        };
        let news = NewsSnapshot {
            upcoming_resets: vec![UpcomingGlobalReset {
                id: "urgent".into(),
                provider: ProviderKind::Claude,
                author: "fixture".into(),
                summary: "Scheduled reset".into(),
                url: None,
                target_at: Some(policy_now() + Duration::hours(6)),
                end_at: None,
                announced_at: None,
                confidence: 100,
                signal_type: "scheduled".into(),
            }],
            ..Default::default()
        };
        let dash = build_dashboard_at(&store, news, "en", policy_now());
        let rec = &dash.recommendations[0];
        assert!(rec.headline.contains("Official Global Reset"));
        assert!(rec.action_tip.contains("forfeited"));
    }

    #[test]
    fn claude_forfeiture_moves_expiry_value_and_priority_to_the_cutoff() {
        let claude = ending(ProviderKind::Claude, 3, &[25 * 24]);
        let nominal = claude.api_banked_resets[0].expires_at;
        let cutoff = local_end_of_day_utc(&billing_iso(3)).unwrap();
        let mut renewing = claude.clone();
        renewing.id = "renewing".into();
        renewing.billing.auto_renew = true;
        let dash = policy_dashboard(vec![renewing, claude], "en");

        let rec = &dash.recommendations[0];
        assert_eq!((rec.account_id.as_str(), rec.rank), ("claude", 1));
        assert!(rec.subscription_cutoff_risk && !rec.auto_renew);
        assert!(rec.headline.contains("forfeited"));
        let acc = &dash.accounts[0];
        let b = &acc.banked_resets[0];
        assert_eq!(b.survival_policy.as_deref(), Some("forfeited_on_cancel"));
        assert_eq!(b.cutoff_by_subscription, Some(true));
        assert_eq!((b.expires_at, b.effective_expires_at), (nominal, Some(cutoff)));
        assert_eq!(dash.summary.expiring_banked_resets_7d, 1);
        assert_eq!(
            dash.summary.expiring_banked_resets_72h,
            usize::from(hours_until(cutoff, policy_now()) <= 72.0)
        );
        assert_eq!(
            acc.earliest_banked_expiry_hours,
            Some(hours_until(cutoff, policy_now()))
        );
        let est = &acc.token_estimate;
        assert_eq!(est.expiring_banked_7d_count, 1);
        assert_eq!(est.expiring_banked_7d_tokens, est.weekly_capacity_tokens);
        let e = event(&dash, "claude", "banked_expiry");
        assert_eq!((e.at, e.nominal_at), (cutoff, nominal));
        assert_eq!(e.policy_tag.as_deref(), Some("forfeit_on_cancel"));
        assert!(e.urgent && e.policy_note.as_ref().unwrap().contains("forfeited"));
        assert_eq!(e.tokens, Some(est.weekly_capacity_tokens));
        assert_eq!(e.value_usd, Some(est.expiring_banked_7d_value_usd));
        let e = event(&dash, "renewing", "banked_expiry");
        assert_eq!(
            (Some(e.at), e.nominal_at, e.policy_tag.as_deref()),
            (nominal, None, None)
        );
    }

    #[test]
    fn codex_weekly_quota_ends_but_inventory_survives_until_nominal_expiry() {
        let acc = ending(ProviderKind::Codex, 2, &[8 * 24]);
        let nominal = acc.api_banked_resets[0].expires_at;
        let reset_at = acc.windows[0].resets_at;
        let mut renewing = acc.clone();
        renewing.id = "renewing".into();
        renewing.billing.auto_renew = true;
        let dash = policy_dashboard(vec![renewing, acc], "en");
        let rec = &dash.recommendations[0];
        assert_eq!(
            (rec.account_id.as_str(), rec.surviving_banked_count),
            ("codex", 1)
        );
        assert!(rec.score > dash.recommendations[1].score);
        assert!(rec.action_tip.contains("weekly quota") && rec.action_tip.contains("Resubscribe"));
        assert!(
            rec.reasons
                .iter()
                .any(|reason| reason.contains("within 7 days after"))
        );
        let b = &dash.accounts[0].banked_resets[0];
        assert_eq!(b.survival_policy.as_deref(), Some("survives_on_resubscribe"));
        assert_eq!(
            (b.effective_expires_at, b.cutoff_by_subscription),
            (nominal, Some(false))
        );
        assert_eq!(dash.summary.expiring_banked_resets_7d, 0);
        let e = event(&dash, "codex", "banked_expiry");
        assert_eq!((Some(e.at), e.nominal_at), (nominal, None));
        assert_eq!(e.policy_tag.as_deref(), Some("survives_on_resubscribe"));
        let end = event(&dash, "codex", "subscription_end");
        assert!(end.detail.contains("inventory"));
        let e = event(&dash, "codex", "weekly_reset");
        assert!(
            e.urgent
                && e.policy_note
                    .as_ref()
                    .unwrap()
                    .contains("before the weekly reset")
        );
        assert_eq!((e.at, e.nominal_at), (end.at, reset_at));
        assert_eq!(e.policy_tag.as_deref(), Some("forfeit_on_cancel"));
        assert_eq!(e.remaining_percent, Some(50.0));
        assert_eq!(e.tokens, rec.remaining_weekly_tokens);
        assert_eq!(e.value_usd, rec.remaining_weekly_value_usd);
    }

    #[test]
    fn antigravity_weekly_quota_expires_and_banked_resets_lock_at_subscription_end() {
        let acc = ending(ProviderKind::Antigravity, 5, &[600]);
        let mut renewing = acc.clone();
        renewing.id = "renewing".into();
        renewing.billing.auto_renew = true;
        let dash = policy_dashboard(vec![renewing, acc], "ko");
        let rec = &dash.recommendations[0];
        assert_eq!(rec.provider, ProviderKind::Antigravity);
        assert!(!rec.auto_renew && rec.score > dash.recommendations[1].score);
        assert!(rec.headline.contains("구독 종료"));
        assert_eq!(rec.surviving_banked_count, 0);
        let b = &dash.accounts[0].banked_resets[0];
        assert_eq!(b.survival_policy.as_deref(), Some("locked_on_cancel"));
        assert_eq!(b.effective_expires_at, b.expires_at);
        assert_eq!(b.cutoff_by_subscription, Some(false));
        let end = event(&dash, "antigravity", "subscription_end");
        assert!(end.detail.contains("주간 한도") && end.detail.contains("잠깁니다"));
        assert_eq!(event(&dash, "antigravity", "weekly_reset").at, end.at);
    }

    #[test]
    fn postpaid_cap_has_zero_burn_points_and_prepaid_usd_uses_the_effective_deadline() {
        let acc = ending(ProviderKind::Claude, 4, &[]);
        let baseline = policy_dashboard(vec![acc.clone()], "en").recommendations[0].score;
        let mut api = acc.clone();
        api.extra_credits_balance = Some(20.0);
        let dash = policy_dashboard(vec![api.clone()], "en");
        assert_eq!(dash.recommendations[0].score, baseline);
        assert!(
            dash.recommendations[0]
                .reasons
                .iter()
                .any(|r| r.contains("postpaid"))
        );
        let locked = event(&dash, "claude", "credit_expiry");
        assert_eq!(locked.policy_tag.as_deref(), Some("credits_locked"));
        assert!(!locked.urgent && locked.value_usd.is_none());

        api.billing.extra_credits_is_prepaid = true;
        api.billing.manual_promo_credits_usd = Some(10.0);
        api.billing.manual_promo_credits_expires_at = Some(billing_iso(20));
        let dash = policy_dashboard(vec![api], "en");
        let points = 10.0 + 4.0_f64.ln() * 5.0;
        assert!((dash.recommendations[0].score - baseline - points).abs() <= 0.1);
        let e = event(&dash, "claude", "credit_expiry");
        assert_eq!(e.policy_tag.as_deref(), Some("prepaid_at_risk"));
        assert_eq!(e.at, event(&dash, "claude", "subscription_end").at);
        assert!(e.urgent && e.value_usd == Some(30.0));

        let mut manual = acc;
        manual.billing.manual_promo_credits_usd = Some(10.0);
        manual.billing.manual_promo_credits_expires_at = Some(billing_iso(1));
        let dash = policy_dashboard(vec![manual], "ko");
        let points = 18.0 + 2.0_f64.ln() * 8.0;
        assert!((dash.recommendations[0].score - baseline - points).abs() <= 0.1);
        let e = event(&dash, "claude", "credit_expiry");
        assert_eq!(Some(e.at), local_end_of_day_utc(&billing_iso(1)));
        assert_eq!(e.policy_tag.as_deref(), Some("prepaid_at_risk"));
        assert!(e.policy_note.as_ref().unwrap().contains("선불"));
    }

    #[test]
    fn codex_prepaid_units_and_manual_dollars_keep_their_own_units_and_dates() {
        let mut acc = ending(ProviderKind::Codex, 2, &[]);
        let base = policy_dashboard(vec![acc.clone()], "en").recommendations[0].score;
        acc.extra_credits_balance = Some(500.0);
        acc.billing.extra_credits_is_prepaid = true;
        let dash = policy_dashboard(vec![acc.clone()], "en");
        assert_eq!(dash.recommendations[0].score, base + 6.0);
        assert_eq!(event(&dash, "codex", "credit_expiry").value_usd, None);

        acc.billing.manual_promo_credits_usd = Some(12.0);
        acc.billing.manual_promo_credits_expires_at = Some(billing_iso(20));
        let dash = policy_dashboard(vec![acc], "en");
        assert_eq!(dash.recommendations[0].score, base);
        let prepaid = dash
            .timeline
            .iter()
            .find(|e| e.policy_tag.as_deref() == Some("prepaid_at_risk"))
            .unwrap();
        assert_eq!(Some(prepaid.at), local_end_of_day_utc(&billing_iso(20)));
        assert!(!prepaid.urgent && prepaid.value_usd == Some(12.0));
    }

    #[test]
    fn empty_claude_can_trigger_a_forfeitable_reset_even_near_weekly_refill() {
        let mut acc = ending(ProviderKind::Claude, 1, &[600]);
        acc.windows[0].remaining_percent = Some(0.0);
        acc.windows[0].resets_at = Some(policy_now() + Duration::hours(6));
        let dash = policy_dashboard(vec![acc.clone()], "en");
        assert_eq!(dash.recommendations.len(), 1);
        assert!(dash.recommendations[0].headline.contains("forfeited"));
        acc.api_banked_resets[0].usable_now = Some(false);
        assert!(
            policy_dashboard(vec![acc.clone()], "en")
                .recommendations
                .is_empty()
        );
        acc.api_banked_resets[0].usable_now = Some(true);
        acc.billing.auto_renew = true;
        assert!(policy_dashboard(vec![acc], "en").recommendations.is_empty());
    }

    #[test]
    fn effective_inventory_handles_open_ended_expired_and_same_instant_resets() {
        let mut claude = ending(ProviderKind::Claude, 2, &[600, -12, 9, 600]);
        claude.api_banked_resets[0].expires_at = None;
        let cutoff = local_end_of_day_utc(&billing_iso(2));
        claude.api_banked_resets[3].expires_at = cutoff;
        let mut codex = claude.clone();
        codex.id = "codex".into();
        codex.provider = ProviderKind::Codex;
        let dash = policy_dashboard(vec![claude, codex], "en");
        let inventory = &dash
            .accounts
            .iter()
            .find(|a| a.id == "claude")
            .unwrap()
            .banked_resets;
        assert_eq!(inventory.len(), 3);
        assert_eq!(inventory[0].id, "br-2");
        assert_eq!(inventory[0].cutoff_by_subscription, Some(false));
        assert_eq!(inventory[1].effective_expires_at, cutoff);
        assert_eq!(inventory[1].cutoff_by_subscription, Some(true));
        assert_eq!(inventory[2].cutoff_by_subscription, Some(false));
        let rec = dash
            .recommendations
            .iter()
            .find(|r| r.account_id == "codex")
            .unwrap();
        assert_eq!(rec.surviving_banked_count, 1);
        assert!(!rec.reasons.iter().any(|r| r.contains("within 7 days after")));

    }

    #[test]
    fn ended_subscriptions_keep_surviving_inventory_out_of_available_quota() {
        let accounts = [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity]
            .map(|provider| {
                let mut acc = ending(provider, -1, &[600]);
                acc.billing.renewal_day = Some(20);
                acc
            });
        let dash = policy_dashboard(accounts.into(), "en");
        assert!(dash.recommendations.is_empty());
        assert_eq!(dash.summary.total_banked_resets, 2);
        assert!(dash.summary.total_banked_tokens > 0);
        assert_eq!(dash.summary.total_available_tokens, 0);
        assert_eq!(dash.summary.total_remaining_weekly_value_usd, 0.0);
        assert_eq!(dash.summary.total_available_value_usd, 0.0);
        assert!(dash.timeline.iter().all(|e| e.kind == "banked_expiry"));
        for acc in dash.accounts {
            assert_eq!(acc.banked_resets.len(), usize::from(acc.provider != ProviderKind::Claude));
            assert_eq!(acc.token_estimate.remaining_weekly_tokens, Some(0));
            assert_eq!(acc.token_estimate.total_available_tokens, Some(0));
        }
    }

    #[test]
    fn calendar_counters_and_35_day_timeline_include_only_eligible_events() {
        let mut store = PersistedStore::default();
        for (i, day) in [7, 8, 14, 15, 35, 36].into_iter().enumerate() {
            let mut acc = ending(ProviderKind::Codex, day, &[35 * 24, 35 * 24 + 1]);
            acc.id = format!("end-{i}");
            store.accounts.push(acc);
        }
        let mut disabled = ending(ProviderKind::Claude, 1, &[1]);
        disabled.enabled = false;
        let mut renewing = ending(ProviderKind::Antigravity, 7, &[]);
        renewing.billing.auto_renew = true;
        store.accounts.extend([disabled, renewing]);
        let mut news = NewsSnapshot::default();
        for hours in [35 * 24, 35 * 24 + 1, -1] {
            let id = hours.to_string();
            let at = Some(policy_now() + Duration::hours(hours));
            news.upcoming_resets.push(UpcomingGlobalReset {
                id: id.clone(),
                provider: ProviderKind::Claude,
                author: "fixture".into(),
                summary: String::new(),
                url: None,
                target_at: at,
                end_at: None,
                announced_at: None,
                confidence: 100,
                signal_type: "scheduled".into(),
            });
            store.promo_events.push(PromoEvent {
                id,
                provider: None,
                title: "fixture".into(),
                description: String::new(),
                event_type: "fixture".into(),
                starts_at: None,
                expires_at: at,
                url: None,
                active: true,
            });
        }
        let dash = build_dashboard_at(&store, news, "en", policy_now());
        assert_eq!(dash.summary.upcoming_renewals_7d, 1);
        assert_eq!(dash.summary.ending_subscriptions_7d, 1);
        assert_eq!(dash.summary.ending_subscriptions_14d, 3);
        for (kind, count) in [
            ("renewal", 1),
            ("subscription_end", 5),
            ("banked_expiry", 6),
            ("promo_expiry", 1),
            ("global_reset", 1),
        ] {
            assert_eq!(
                dash.timeline.iter().filter(|e| e.kind == kind).count(),
                count,
                "{kind}"
            );
        }
        assert!(
            dash.timeline
                .iter()
                .all(|e| (0.0..=35.0).contains(&e.days_from_now))
        );
        assert!(dash.timeline.windows(2).all(|pair| pair[0].at <= pair[1].at));
        assert_eq!(
            event(&dash, "antigravity", "renewal").policy_tag.as_deref(),
            Some("auto_renew")
        );
    }

    fn claude_login(id: &str) -> AccountRecord {
        let mut acc = make_account(id, ProviderKind::Claude, "Pro", 75.0, 48, &[]);
        acc.email = Some("user@example.test".into());
        acc
    }

    fn local_identity() -> ActiveLocalIdentity {
        ActiveLocalIdentity {
            account_uuid: Some("12345678-1234-4234-8234-123456789abc".into()),
            email: Some("USER@example.test".into()),
            ..Default::default()
        }
    }

    fn antigravity_login(id: &str) -> AccountRecord {
        let mut acc = make_account(id, ProviderKind::Antigravity, "Ultra", 75.0, 48, &[]);
        acc.email = Some("  User@example.test ".into());
        acc
    }

    #[test]
    fn active_antigravity_matches_a_single_enabled_email_case_insensitively() {
        let mut disabled = antigravity_login("disabled");
        disabled.enabled = false;
        let accounts = [disabled, claude_login("claude"), antigravity_login("local")];
        assert_eq!(
            resolve_active_antigravity_account_id(&accounts, Some(" user@EXAMPLE.test ")).as_deref(),
            Some("local")
        );
        for email in [None, Some(" "), Some("other@example.test")] {
            assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None);
        }
    }

    #[test]
    fn active_antigravity_prefers_one_credentialed_row_and_vetoes_ties() {
        let email = Some("user@example.test");
        let mut local = antigravity_login("local");
        local.source = AccountSource::LocalAuto;
        let mut accounts = [local, antigravity_login("oauth")];
        assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None);
        let credentials = serde_json::from_value(serde_json::json!({"access_token": "example"})).unwrap();
        accounts[1].credentials = Some(credentials);
        for _ in 0..accounts.len() {
            assert_eq!(resolve_active_antigravity_account_id(&accounts, email).as_deref(), Some("oauth"));
            accounts.reverse();
        }
        accounts[0].credentials = accounts[1].credentials.clone();
        assert_eq!(resolve_active_antigravity_account_id(&accounts, email), None);
    }

    #[test]
    fn active_claude_single_enabled_match() {
        let mut disabled = claude_login("disabled");
        disabled.enabled = false;
        let mut codex = claude_login("codex");
        codex.provider = ProviderKind::Codex;
        let accounts = [disabled, codex, claude_login("local")];
        assert_eq!(
            resolve_active_claude_account_id(&accounts, &local_identity()).as_deref(),
            Some("local")
        );
    }

    #[test]
    fn ambiguous_claude_identity_has_no_active_row() {
        let accounts = [claude_login("local"), claude_login("other")];
        assert_eq!(
            resolve_active_claude_account_id(&accounts, &local_identity()),
            None
        );
    }

    #[test]
    fn claude_uuid_beats_email_only_in_either_order() {
        let id = "claude-oauth-12345678-1234-4234-8234-123456789abc";
        let mut accounts = [claude_login("local"), claude_login(id), claude_login("other")];
        for _ in 0..accounts.len() {
            assert_eq!(
                resolve_active_claude_account_id(&accounts, &local_identity()).as_deref(),
                Some(id)
            );
            accounts.rotate_left(1);
        }
    }

    #[test]
    fn claude_uuid_beats_local_default_in_the_same_organization() {
        let mut active = local_identity();
        active.org_uuid = Some("org-a".into());
        let id = format!("claude-oauth-{}", active.account_uuid.as_deref().unwrap());
        let mut local = claude_login("claude-local-default");
        local.source = AccountSource::LocalAuto;
        local.credentials = Some(serde_json::from_value(serde_json::json!({
            "external_account_id": "org-a"
        })).unwrap());
        let mut oauth = claude_login(&id);
        oauth.credentials = local.credentials.clone();
        let mut accounts = [local, oauth];
        for _ in 0..2 {
            assert_eq!(resolve_active_claude_account_id(&accounts, &active).as_ref(), Some(&id));
            accounts.reverse();
        }
    }

    #[test]
    fn claude_ultra_and_legacy_plan_names_share_a_baseline() {
        for plan in ["Ultra", "Max 20x", "Max 20×", "$200"] {
            assert_eq!(infer_tier_baseline(ProviderKind::Claude, Some(plan), None), ("Ultra", 200.0, 4_000_000_000));
        }
        for plan in ["Max 5x", "Max 5×"] {
            assert_eq!(infer_tier_baseline(ProviderKind::Claude, Some(plan), None), ("Max 5x", 100.0, 1_200_000_000));
        }
    }

    #[test]
    fn codex_and_google_plan_aliases_match_peer_and_token_baselines() {
        use ProviderKind::{Antigravity, Codex};
        for (provider, aliases, tier, usd, weekly) in [
            (Codex, &["Pro 100", "100", "$100"][..], "Pro 100", 100, 3_500_000_000),
            (Codex, &["Pro", "Pro 200"], "Pro", 200, 7_000_000_000),
            (Codex, &["Pro Max", "Pro 20×"], "Pro Max", 500, 18_000_000_000),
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
                let dash = policy_dashboard(vec![acc], "en");
                let estimate = &dash.accounts[0].token_estimate;
                assert_eq!(estimate.tier_label, format!("{tier} · ${usd}"), "{plan}");
                assert_eq!(estimate.weekly_capacity_tokens, weekly, "{plan}");
            }
        }
    }

    #[test]
    fn claude_shared_organization_breaks_only_unambiguous_ties() {
        let mut active = local_identity();
        active.org_uuid = Some("org-a".into());
        let mut org = claude_login("organization");
        org.credentials =
            Some(serde_json::from_value(serde_json::json!({"external_account_id": "org-a"})).unwrap());
        let mut accounts = vec![claude_login("email"), org.clone()];
        assert_eq!(
            resolve_active_claude_account_id(&accounts, &active).as_deref(),
            Some("organization")
        );
        org.id = "another-in-org".into();
        accounts.push(org);
        assert_eq!(resolve_active_claude_account_id(&accounts, &active), None);
    }

    #[test]
    fn imminent_weekly_reset_outranks_distant_banked_resets() {
        let mut store = PersistedStore::default();
        store.accounts = vec![
            make_account("codex-promax", ProviderKind::Codex, "Pro Max", 69.0, 97, &[296, 360]),
            make_account("codex-pro", ProviderKind::Codex, "Pro", 96.0, 161, &[296, 360]),
            make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 70.0, 38, &[]),
            make_account("ag-ultra", ProviderKind::Antigravity, "Google AI Ultra", 99.0, 154, &[]),
        ];

        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
        let order: Vec<&str> = dash
            .recommendations
            .iter()
            .map(|r| r.account_id.as_str())
            .collect();

        assert_eq!(order[0], "claude-max5x", "Expected Claude (38h weekly reset) to rank #1, got: {:?}", order);
        assert_eq!(order[1], "codex-promax", "Expected Codex Pro Max ($500, 4d) to rank #2, got: {:?}", order);
        assert_eq!(order[2], "codex-pro", "Expected Codex Pro ($200, 6.7d) to rank #3, got: {:?}", order);
        assert_eq!(order[3], "ag-ultra", "Expected Antigravity (6.4d, 99%) to rank #4, got: {:?}", order);
    }

    #[test]
    fn urgent_banked_reset_outranks_imminent_weekly_reset() {
        let mut store = PersistedStore::default();
        store.accounts = vec![
            make_account("codex-pro", ProviderKind::Codex, "Pro", 80.0, 140, &[20]),
            make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 70.0, 38, &[]),
        ];

        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
        assert_eq!(
            dash.recommendations[0].account_id,
            "codex-pro",
            "Banked Reset expiring in 20h must outrank a 38h weekly reset"
        );
    }

    fn session_window(id: &str, remaining: f64) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(remaining),
            used_percent: Some(100.0 - remaining),
            window_seconds: Some(18_000),
            resets_at: Some(policy_now() + Duration::hours(5)),
            extra_note: None,
        }
    }

    fn ultra_with_fable(weekly: f64, fable: f64) -> AccountRecord {
        let mut acc = make_account_at(policy_now(), "ultra", ProviderKind::Claude, "Ultra", weekly, 139, &[]);
        acc.billing.monthly_cost = Some(200.0);
        acc.windows.insert(0, QuotaWindow {
            id: "seven_day_overage_included".into(),
            label: "Fable Weekly".into(),
            remaining_percent: Some(fable),
            used_percent: Some(100.0 - fable),
            ..acc.windows[0].clone()
        });
        acc
    }

    #[test]
    fn five_hour_bottleneck_boosts_weekly_urgency() {
        let missing = make_account_at(policy_now(), "missing", ProviderKind::Claude, "Max 5x", 53.0, 18, &[]);
        let mut capped = missing.clone();
        capped.id = "capped".into();
        capped.windows.push(session_window("five_hour", 100.0));
        let ultra = make_account_at(policy_now(), "ultra", ProviderKind::Claude, "Ultra", 53.0, 18, &[]);

        let dash = policy_dashboard(vec![capped, missing, ultra], "ko");
        let rec = |id: &str| dash.recommendations.iter().find(|r| r.account_id == id).unwrap();
        let (capped, missing, ultra) = (rec("capped"), rec("missing"), rec("ultra"));
        assert_eq!(capped.session_remaining, Some(100.0));
        assert_eq!(capped.session_5h_mode, Some(Session5hMode::Capped));
        assert!(capped.reasons.iter().any(|r| r.contains("5h 한도 병목")));
        assert!(capped.score > missing.score + 10.0);
        assert_eq!(missing.session_remaining, None);
        assert_eq!(missing.session_5h_mode, Some(Session5hMode::Capped));
        assert!(!missing.reasons.iter().any(|r| r.contains("5h")));
        assert_eq!(ultra.session_remaining, None);
        assert_eq!(ultra.session_5h_mode, Some(Session5hMode::WeeklyOnly));
        assert_eq!(ultra.reasons[1], "5h 제한 없음 · 주간 한도만 적용");
        assert!(!ultra.headline.contains("대기"));
        assert!(!ultra.reasons.iter().any(|r| r.contains("병목") || r.contains("대기")));
    }

    #[test]
    fn ultra_card_uses_aggregate_weekly_for_value_score_and_availability() {
        for fable in [95.0, 0.0] {
            let dash = policy_dashboard(vec![ultra_with_fable(96.0, fable)], "en");
            let rec = &dash.recommendations[0];
            assert_eq!(rec.tier_label, "Ultra · $200");
            assert_eq!(rec.weekly_remaining, Some(96.0));
            assert_eq!(rec.remaining_weekly_value_usd, Some(44.3));
            assert_eq!(rec.remaining_weekly_tokens, Some(3_840_000_000));
            assert_eq!(rec.score, 8.4);
            assert_eq!(rec.session_5h_mode, Some(Session5hMode::WeeklyOnly));
            assert_eq!(rec.session_remaining, None);
            assert_eq!(rec.reasons[1], "No 5h limit · weekly cap only");
        }
        let exhausted = policy_dashboard(vec![ultra_with_fable(0.0, 95.0)], "en");
        assert!(exhausted.recommendations.is_empty());
        assert_eq!(exhausted.accounts[0].token_estimate.remaining_weekly_tokens, Some(0));
    }

    #[test]
    fn ultra_ignores_stale_manual_session_even_near_weekly_reset() {
        let mut ultra = ultra_with_fable(96.0, 95.0);
        ultra.windows[1].resets_at = Some(policy_now() + Duration::hours(18));
        let clean = policy_dashboard(vec![ultra.clone()], "en");
        for remaining in [0.0, 55.0] {
            let mut stale = ultra.clone();
            stale.windows.push(session_window("manual-session", remaining));
            let dash = policy_dashboard(vec![stale], "en");
            let rec = &dash.recommendations[0];
            assert_eq!(rec.session_5h_mode, Some(Session5hMode::WeeklyOnly));
            assert_eq!(rec.session_remaining, None);
            assert_eq!(rec.score, clean.recommendations[0].score);
            assert_eq!(rec.reasons, clean.recommendations[0].reasons);
        }
    }

    #[test]
    fn unnamed_200_dollar_claude_uses_ultra_baseline() {
        let mut acc = ultra_with_fable(96.0, 95.0);
        acc.plan = None;
        let dash = policy_dashboard(vec![acc], "en");
        let estimate = &dash.accounts[0].token_estimate;
        assert_eq!(estimate.tier_label, "Ultra · $200");
        assert_eq!(estimate.weekly_capacity_tokens, 4_000_000_000);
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
        acc.source = AccountSource::OAuth;
        acc.last_synced_at = None;
        assert_eq!(policy_dashboard(vec![acc], "en").recommendations.len(), 1);
    }

    #[test]
    fn five_hour_bottleneck_uses_subscription_end_before_a_distant_weekly_reset() {
        let mut capped = make_account_at(policy_now(), "capped", ProviderKind::Claude, "Max 5x", 96.0, 139, &[]);
        capped.windows.push(session_window("five_hour", 100.0));
        capped.billing.next_renewal_date = Some(billing_iso(1));
        let renewing = policy_dashboard(vec![capped.clone()], "en");
        capped.billing.auto_renew = false;
        let ending = policy_dashboard(vec![capped], "en");
        let bottleneck = |dash: &DashboardResponse| dash.recommendations[0].reasons.iter().any(|r| r.contains("5h cap bottleneck"));
        assert!(!bottleneck(&renewing));
        assert!(bottleneck(&ending));
        assert!(ending.recommendations[0].reasons.iter().any(|r| r.contains("slots before subscription end")));
    }

    #[test]
    fn upcoming_official_global_reset_pushes_provider_to_top_priority() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        store.accounts = vec![
            make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 50.0, 20, &[]),
            make_account("codex-promax", ProviderKind::Codex, "Pro Max", 65.0, 96, &[264]),
            make_account("ag-ultra", ProviderKind::Antigravity, "Google AI Ultra", 95.0, 140, &[]),
        ];

        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-tibo-1".into(),
            provider: ProviderKind::Codex,
            author: "Tibo (@thsottiaux)".into(),
            summary: "Global reset tomorrow around 4pm PST. We're so back".into(),
            url: None,
            target_at: Some(now + Duration::hours(10)),
            end_at: Some(now + Duration::hours(11)),
            announced_at: Some(now - Duration::hours(7)),
            confidence: 93,
            signal_type: "dated_commitment".into(),
        });

        let dash = build_dashboard(&store, news, "ko");
        assert_eq!(
            dash.recommendations[0].account_id,
            "codex-promax",
            "Official Codex global reset in 10h must boost Codex Pro Max to #1"
        );
        assert!(dash.recommendations[0].headline.contains("공식 글로벌 리셋"));
        assert!(dash.timeline.iter().any(|e| e.kind == "global_reset"));
    }

    #[test]
    fn global_reset_value_at_risk_beats_routine_5h_window_even_at_low_pct_on_high_tier() {
        let now = Utc::now();
        let mut claude = make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 98.0, 157, &[198, 250, 300, 350]);
        claude.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(94.0),
            used_percent: Some(6.0),
            window_seconds: Some(18_000),
            resets_at: Some(now + Duration::minutes(133)),
            extra_note: None,
        });
        let codex_pro = make_account("codex-pro", ProviderKind::Codex, "Pro", 38.0, 158, &[247, 300]);
        let codex_promax = make_account("codex-promax", ProviderKind::Codex, "Pro Max", 19.0, 157, &[246, 300]);
        let mut agy = make_account("ag-ultra", ProviderKind::Antigravity, "AI Ultra", 74.0, 134, &[]);
        agy.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Gemini Session (5h)".into(),
            remaining_percent: Some(92.0),
            used_percent: Some(8.0),
            window_seconds: Some(18_000),
            resets_at: Some(now + Duration::minutes(106)),
            extra_note: None,
        });

        let mut store = PersistedStore::default();
        store.accounts = vec![claude, codex_pro, agy, codex_promax];

        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-tibo-eod".into(),
            provider: ProviderKind::Codex,
            author: "Tibo (@thsottiaux)".into(),
            summary: "Tomorrow, we reset again by EOD".into(),
            url: None,
            target_at: Some(now + Duration::hours(17)),
            end_at: Some(now + Duration::hours(17)),
            announced_at: Some(now - Duration::hours(11)),
            confidence: 93,
            signal_type: "dated_commitment".into(),
        });

        let dash = build_dashboard(&store, news, "ko");
        let order: Vec<(&str, f64)> = dash
            .recommendations
            .iter()
            .map(|r| (r.account_id.as_str(), r.score))
            .collect();
        assert_eq!(
            order[0].0, "codex-promax",
            "Codex Pro Max ($500, 19% = ~$22 wiping in 17h) should rank #1, got: {:?}",
            order
        );
        assert_eq!(
            order[1].0, "codex-pro",
            "Codex Pro ($200, 38% = ~$18 wiping in 17h) should rank #2, got: {:?}",
            order
        );
        assert!(
            order[1].1 > order[2].1 + 15.0,
            "Both Codex accounts wiping in 17h should clearly outrank routine 5h windows: {:?}",
            order
        );
    }

    #[test]
    fn five_hour_rate_limited_claude_never_outranks_usable_antigravity() {
        let now = Utc::now();
        // Exact live scenario: Claude 5h = 0% (resets in 3h) with 31% weekly left + 4 distant Banked Resets,
        // Codex at 0% weekly with Global Reset in 1h + 2 distant Banked Resets,
        // Antigravity usable right now (91% Gemini, 50% Claude 3P).
        let mut claude = make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 31.0, 6, &[214, 2300]);
        claude.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(0.0),
            used_percent: Some(100.0),
            window_seconds: Some(18_000),
            resets_at: Some(now + Duration::hours(3)),
            extra_note: None,
        });
        let codex = make_account("codex-promax", ProviderKind::Codex, "Pro Max", 0.0, 64, &[264, 580]);
        let agy = make_account("ag-ultra", ProviderKind::Antigravity, "AI Ultra", 91.0, 151, &[]);

        let mut store = PersistedStore::default();
        store.accounts = vec![claude, codex, agy];

        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-tibo-live".into(),
            provider: ProviderKind::Codex,
            author: "Tibo (@thsottiaux)".into(),
            summary: "Global reset at 09:00 KST".into(),
            url: None,
            target_at: Some(now + Duration::minutes(50)),
            end_at: Some(now + Duration::minutes(110)),
            announced_at: Some(now - Duration::hours(12)),
            confidence: 95,
            signal_type: "dated_commitment".into(),
        });

        let dash = build_dashboard(&store, news, "ko");
        assert_eq!(
            dash.recommendations[0].account_id,
            "ag-ultra",
            "Only usable account right now (Antigravity) must rank #1, got: {:?}",
            dash.recommendations.iter().map(|r| (&r.account_id, r.score)).collect::<Vec<_>>()
        );
        assert!(
            !dash.recommendations.iter().any(|r| r.account_id == "claude-max5x"),
            "5h rate-limited Claude must not appear as an immediately actionable recommendation"
        );
        let claude_pub = dash.accounts.iter().find(|a| a.id == "claude-max5x").unwrap();
        assert!(claude_pub.burn_score <= 5.0);
    }

    #[test]
    fn expired_global_reset_stops_boosting_once_target_passes() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        store.accounts = vec![
            make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 50.0, 18, &[]),
            make_account("codex-promax", ProviderKind::Codex, "Pro Max", 95.0, 160, &[]),
        ];

        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-past".into(),
            provider: ProviderKind::Codex,
            author: "Tibo (@thsottiaux)".into(),
            summary: "Global reset 15m ago".into(),
            url: None,
            target_at: Some(now - Duration::minutes(15)),
            end_at: Some(now + Duration::minutes(45)),
            announced_at: Some(now - Duration::hours(18)),
            confidence: 95,
            signal_type: "dated_commitment".into(),
        });

        let dash = build_dashboard(&store, news, "ko");
        assert_eq!(dash.recommendations[0].account_id, "claude-max5x");
        assert!(!dash.timeline.iter().any(|e| e.kind == "global_reset"));
    }

    #[test]
    fn antigravity_dual_pool_stays_usable_when_secondary_pool_has_quota() {
        let now = Utc::now();
        let mut agy = make_account("ag-ultra", ProviderKind::Antigravity, "AI Ultra", 0.0, 120, &[]);
        agy.windows = vec![
            QuotaWindow {
                id: "agy-0-0-session".into(),
                label: "Gemini Session (5h)".into(),
                remaining_percent: Some(0.0),
                used_percent: Some(100.0),
                window_seconds: Some(18_000),
                resets_at: Some(now + Duration::hours(2)),
                extra_note: None,
            },
            QuotaWindow {
                id: "agy-0-1-weekly".into(),
                label: "Gemini Weekly (7d)".into(),
                remaining_percent: Some(0.0),
                used_percent: Some(100.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + Duration::hours(120)),
                extra_note: None,
            },
            QuotaWindow {
                id: "agy-1-0-session".into(),
                label: "Claude (3P) Session (5h)".into(),
                remaining_percent: Some(100.0),
                used_percent: Some(0.0),
                window_seconds: Some(18_000),
                resets_at: None,
                extra_note: None,
            },
            QuotaWindow {
                id: "agy-1-1-weekly".into(),
                label: "Claude (3P) Weekly (7d)".into(),
                remaining_percent: Some(75.0),
                used_percent: Some(25.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + Duration::hours(36)),
                extra_note: None,
            },
        ];

        let mut store = PersistedStore::default();
        store.accounts = vec![agy];
        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
        assert_eq!(dash.recommendations.len(), 1);
        assert_eq!(dash.recommendations[0].account_id, "ag-ultra");
        assert_eq!(dash.recommendations[0].weekly_remaining, Some(75.0));
    }

    #[test]
    fn antigravity_dual_pool_prefers_gemini_over_untouched_claude_3p() {
        let now = Utc::now();
        let gemini_reset = now + Duration::hours(65);
        let claude_reset = now + Duration::hours(130);
        for gemini_5h_rem in [88.4, 0.0] {
            let mut agy = make_account("ag-ultra", ProviderKind::Antigravity, "Google AI Ultra", 0.0, 120, &[]);
            agy.windows = vec![
                QuotaWindow {
                    id: "agy-0-0-gemini-weekly".into(),
                    label: "Gemini Weekly (7d)".into(),
                    remaining_percent: Some(54.0),
                    used_percent: Some(46.0),
                    window_seconds: Some(604_800),
                    resets_at: Some(gemini_reset),
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-0-1-gemini-5h".into(),
                    label: "Gemini Session (5h)".into(),
                    remaining_percent: Some(gemini_5h_rem),
                    used_percent: Some(100.0 - gemini_5h_rem),
                    window_seconds: Some(18_000),
                    resets_at: Some(now + Duration::hours(2)),
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-1-0-3p-weekly".into(),
                    label: "Claude (3P) Weekly (7d)".into(),
                    remaining_percent: Some(100.0),
                    used_percent: Some(0.0),
                    window_seconds: Some(604_800),
                    resets_at: Some(claude_reset),
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-1-1-3p-5h".into(),
                    label: "Claude (3P) Session (5h)".into(),
                    remaining_percent: Some(100.0),
                    used_percent: Some(0.0),
                    window_seconds: Some(18_000),
                    resets_at: Some(now + Duration::hours(2)),
                    extra_note: None,
                },
            ];

            let mut store = PersistedStore::default();
            store.accounts = vec![agy];
            let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
            if gemini_5h_rem > 1.0 {
                assert_eq!(dash.recommendations[0].weekly_remaining, Some(54.0));
            } else {
                assert!(dash.recommendations.is_empty());
            }
            let wk_event = dash
                .timeline
                .iter()
                .find(|e| e.kind == "weekly_reset" && e.account_id.as_deref() == Some("ag-ultra"))
                .expect("weekly_reset event");
            assert_eq!(wk_event.remaining_percent, Some(54.0));
            assert_eq!(wk_event.at, gemini_reset);
            let burn_plan = dash.accounts[0]
                .token_estimate
                .burn_plan
                .as_ref()
                .expect("burn_plan");
            assert_eq!(burn_plan.deadline_at, Some(gemini_reset));
        }
    }

    #[test]
    fn universal_burn_pace_synthesizes_from_usage_ledger_for_claude() {
        let now = Utc::now();
        let claude = make_account("claude-max5x", ProviderKind::Claude, "Max 5x", 50.0, 48, &[]);
        let mut store = PersistedStore::default();
        store.accounts = vec![claude];
        store.usage_ledger.insert(
            "claude-max5x".into(),
            AccountUsageLedger {
                provider: ProviderKind::Claude,
                last_weekly_used_pct: Some(50.0),
                last_weekly_resets_at: Some(now + Duration::hours(48)),
                seed_used_pct: 0.0,
                seed_window_resets_at: None,
                daily_deltas: vec![
                    DailyQuotaDelta {
                        date: (now - Duration::days(2)).format("%Y-%m-%d").to_string(),
                        used_pct_delta: 12.0,
                    },
                    DailyQuotaDelta {
                        date: (now - Duration::days(1)).format("%Y-%m-%d").to_string(),
                        used_pct_delta: 18.0,
                    },
                ],
            },
        );

        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
        let pace = dash.accounts[0]
            .token_estimate
            .burn_pace
            .as_ref()
            .expect("Expected Claude burn_pace synthesized from usage_ledger");
        assert_eq!(pace.daily_history.len(), 2);
        assert!(pace.avg_daily_tokens > 0);
    }

    #[test]
    fn burn_plan_computes_peak_daily_pressure_and_codex_conditional_split() {
        let now = Utc::now();
        let today = now.with_timezone(&Local).date_naive();
        let end_date = (today + Duration::days(5)).format("%Y-%m-%d").to_string();

        // Account #1: Non-renewing Codex $500 Pro Max (30% left, weekly reset D-4, sub ends D-5,
        // plus 2 banked resets expiring D-14 -> conditional on resubscribe).
        let mut non_renewing = make_account(
            "codex-ending",
            ProviderKind::Codex,
            "Pro Max",
            30.0,
            96,
            &[14 * 24, 21 * 24],
        );
        non_renewing.billing.auto_renew = false;
        non_renewing.billing.next_renewal_date = Some(end_date);

        // Account #2: Renewing Codex $500 Pro Max (98% left, weekly reset D-5).
        let renewing = make_account(
            "codex-renewing",
            ProviderKind::Codex,
            "Pro Max",
            98.0,
            120,
            &[],
        );

        // Account #3: Renewing Claude Max 5x with weekly reset D-7 but a Banked Reset expiring D-2.
        let banked_imminent = make_account(
            "claude-banked-soon",
            ProviderKind::Claude,
            "Max 5x",
            100.0,
            164,
            &[38],
        );

        let mut store = PersistedStore::default();
        store.accounts = vec![non_renewing, renewing, banked_imminent];
        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");

        let ending_pub = dash.accounts.iter().find(|a| a.id == "codex-ending").unwrap();
        let renew_pub = dash.accounts.iter().find(|a| a.id == "codex-renewing").unwrap();
        let banked_pub = dash
            .accounts
            .iter()
            .find(|a| a.id == "claude-banked-soon")
            .unwrap();

        let bp1 = ending_pub
            .token_estimate
            .burn_plan
            .as_ref()
            .expect("ending account should emit BurnPlan");
        let bp2 = renew_pub
            .token_estimate
            .burn_plan
            .as_ref()
            .expect("renewing account should emit BurnPlan");
        let bp3 = banked_pub
            .token_estimate
            .burn_plan
            .as_ref()
            .expect("banked-reset account should emit BurnPlan");

        assert_eq!(bp1.deadline_kind.as_deref(), Some("subscription_end"));
        assert_eq!(bp2.deadline_kind.as_deref(), Some("weekly_reset"));
        assert_eq!(bp3.deadline_kind.as_deref(), Some("banked_expiry"));
        assert_eq!(bp3.banked_included, 1);

        assert_eq!(bp1.banked_included, 2);
        assert!(bp1.firm_usd >= 30.0 && bp1.firm_usd <= 40.0, "firm_usd={}", bp1.firm_usd);
        assert!(
            bp1.conditional_usd >= 225.0 && bp1.conditional_usd <= 236.0,
            "conditional_usd={}",
            bp1.conditional_usd
        );
        assert!(
            (bp1.must_burn_usd - (bp1.firm_usd + bp1.conditional_usd)).abs() <= 0.2,
            "must_burn_usd must equal firm + conditional"
        );
        assert!(
            bp1.pressure_usd_per_day > bp2.pressure_usd_per_day * 1.6,
            "Ending account #1 ({}/d) must have strictly higher daily burn pressure than renewing #2 ({}/d)",
            bp1.pressure_usd_per_day,
            bp2.pressure_usd_per_day
        );
        assert_eq!(dash.recommendations[0].account_id, "codex-ending");
    }

    #[test]
    fn final_cycle_emitted_when_weekly_reset_precedes_subscription_end() {
        let now = Utc::now();
        let today = now.with_timezone(&Local).date_naive();
        let end_date = (today + Duration::days(5)).format("%Y-%m-%d").to_string();

        let mut acc = make_account("codex-final", ProviderKind::Codex, "Pro Max", 30.0, 96, &[]);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some(end_date);

        let mut store = PersistedStore::default();
        store.accounts = vec![acc];
        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");

        let fc = dash
            .timeline
            .iter()
            .find(|e| e.account_id.as_deref() == Some("codex-final") && e.kind == "final_cycle")
            .expect("final_cycle event should be emitted when weekly reset precedes subscription_end");
        assert_eq!(fc.policy_tag.as_deref(), Some("forfeit_on_cancel"));
        assert!(fc.nominal_at.is_some(), "nominal_at should carry weekly reset start time");
        assert!(fc.nominal_at.unwrap() < fc.at, "final_cycle nominal_at must precede cutoff at");
        assert!(
            fc.value_usd.is_some_and(|v| v > 110.0 && v < 120.0),
            "expected ~$115.5 weekly refill value, got {:?}",
            fc.value_usd
        );
    }

    #[test]
    fn peer_calibration_shares_weekly_capacity_within_same_tier_and_price() {
        let mut calibrated_promax =
            make_account("pm-cal", ProviderKind::Codex, "Pro Max", 30.0, 96, &[]);
        calibrated_promax.profile_stats = Some(UsageProfileStats {
            calibrated_weekly_capacity: Some(9_500_000_000),
            ..Default::default()
        });
        let uncalibrated_promax =
            make_account("pm-new", ProviderKind::Codex, "Pro Max", 98.0, 120, &[]);
        let uncalibrated_pro =
            make_account("pro-200", ProviderKind::Codex, "Pro", 80.0, 100, &[]);

        let mut store = PersistedStore::default();
        store.accounts = vec![calibrated_promax, uncalibrated_promax, uncalibrated_pro];
        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");

        let pm_cal = dash.accounts.iter().find(|a| a.id == "pm-cal").unwrap();
        let pm_new = dash.accounts.iter().find(|a| a.id == "pm-new").unwrap();
        let pro_200 = dash.accounts.iter().find(|a| a.id == "pro-200").unwrap();

        assert_eq!(pm_cal.token_estimate.estimation_source, "calibrated");
        assert_eq!(pm_new.token_estimate.estimation_source, "peer_calibrated");
        assert_eq!(
            pm_new.token_estimate.weekly_capacity_tokens,
            pm_cal.token_estimate.weekly_capacity_tokens,
            "Same-tier/same-price peer must inherit calibrated weekly capacity"
        );
        assert_eq!(
            pro_200.token_estimate.estimation_source, "tier_baseline",
            "Different tier ($200 Pro) must NOT inherit $500 Pro Max calibration"
        );
    }
}
