use crate::models::*;
use crate::providers::claude::{ActiveLocalIdentity, matches_active_local_identity};
use chrono::{Datelike, Local, NaiveDate, Utc};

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

pub fn compute_next_renewal(billing: &BillingInfo) -> (Option<String>, Option<i64>) {
    let today = Local::now().date_naive();

    if let Some(ref raw) = billing.next_renewal_date {
        if let Ok(date) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d") {
            let days = (date - today).num_days();
            if days >= 0 {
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

fn is_secondary_window(w: &QuotaWindow) -> bool {
    let l = w.label.to_ascii_lowercase();
    let id = w.id.to_ascii_lowercase();
    l.contains("spark")
        || l.contains("fable")
        || l.contains("oauth apps")
        || l.contains("extra usage")
        || id.contains("spark")
        || id.contains("fable")
        || id.contains("oauth_apps")
}

fn is_session_window(w: &QuotaWindow) -> bool {
    let l = w.label.to_ascii_lowercase();
    l == "session" || l.contains("5h") || l.contains("session") || w.window_seconds == Some(18000)
}

fn is_weekly_window(w: &QuotaWindow) -> bool {
    let l = w.label.to_ascii_lowercase();
    l == "weekly" || l.contains("weekly") || l.contains("7d") || w.window_seconds == Some(604800)
}

/// Extracts primary (session_5h, weekly_7d) windows, excluding secondary specialty caps
/// (Codex Spark, Claude Fable/OAuth Apps) and handling multi-pool providers (e.g. Antigravity
/// Gemini + Claude 3P) by choosing the best currently-usable pool when one pool is exhausted.
fn find_primary_windows(
    provider: ProviderKind,
    windows: &[QuotaWindow],
) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let primary_sessions: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| !is_secondary_window(w) && is_session_window(w))
        .collect();
    let primary_weeklies: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| !is_secondary_window(w) && is_weekly_window(w))
        .collect();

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
        if !pools.is_empty() {
            // Prefer a pool that is currently usable (neither its 5h nor 7d is <= 1%),
            // breaking ties by highest remaining weekly capacity so an exhausted Gemini pool
            // never hides a healthy Claude (3P) pool (or vice versa).
            if let Some(&(s, wk)) = pools.iter().max_by(|a, b| {
                let usable = |p: &(Option<&QuotaWindow>, Option<&QuotaWindow>)| {
                    let s_ok = p.0.and_then(|w| w.remaining_percent).is_none_or(|r| r > 1.0);
                    let w_ok = p.1.and_then(|w| w.remaining_percent).is_none_or(|r| r > 1.0);
                    s_ok && w_ok
                };
                let rem = |p: &(Option<&QuotaWindow>, Option<&QuotaWindow>)| {
                    p.1.and_then(|w| w.remaining_percent)
                        .or_else(|| p.0.and_then(|w| w.remaining_percent))
                        .unwrap_or(0.0)
                };
                usable(a)
                    .cmp(&usable(b))
                    .then_with(|| rem(a).partial_cmp(&rem(b)).unwrap_or(std::cmp::Ordering::Equal))
            }) {
                return (s, wk);
            }
        }
    }

    let session = primary_sessions.first().copied();
    let weekly = primary_weeklies
        .iter()
        .copied()
        .find(|w| {
            let l = w.label.to_ascii_lowercase();
            // Prefer aggregate weekly over model-scoped Sonnet/Opus sub-windows on Claude
            !l.contains("sonnet") && !l.contains("opus")
        })
        .or_else(|| primary_weeklies.first().copied());
    (session, weekly)
}

pub(crate) fn switch_weekly_percent(provider: ProviderKind, windows: &[QuotaWindow]) -> String {
    let (_, weekly) = find_primary_windows(provider, windows);
    weekly
        .and_then(|w| w.remaining_percent)
        .map(|percent| format!("{percent:.0}%"))
        .unwrap_or_else(|| "—".into())
}

/// Returns (human_tier_name, default_monthly_usd, baseline_weekly_tokens)
fn infer_tier_baseline(provider: ProviderKind, raw_plan: Option<&str>) -> (&'static str, f64, u64) {
    let p = raw_plan.unwrap_or("").trim().to_ascii_lowercase();
    match provider {
        ProviderKind::Codex => {
            if p.contains("promax") || p.contains("pro_max") || p.contains("pro max") || p.contains("500") || p.contains("20x") {
                ("Pro Max", 500.0, 18_000_000_000) // ~18B tok/wk baseline ($500)
            } else if p == "pro" || p.contains("pro") || p.contains("200") {
                ("Pro", 200.0, 7_000_000_000) // ~7B tok/wk baseline ($200)
            } else if p.contains("team") || p.contains("business") {
                ("Business", 30.0, 1_200_000_000)
            } else if p.contains("plus") || p.contains("20") {
                ("Plus", 20.0, 700_000_000)
            } else if p.contains("free") {
                ("Free", 0.0, 100_000_000)
            } else {
                ("Plus/Pro", 20.0, 700_000_000)
            }
        }
        ProviderKind::Claude => {
            if p.contains("ultra") || p.contains("20x") || p.contains("200") {
                ("Ultra", 200.0, 4_000_000_000)
            } else if p.contains("5x") || p.contains("100") {
                ("Max 5x", 100.0, 1_200_000_000)
            } else if p.contains("max") {
                ("Max", 100.0, 1_200_000_000)
            } else if p.contains("team") {
                ("Team", 30.0, 400_000_000)
            } else if p.contains("pro") {
                ("Pro", 20.0, 250_000_000)
            } else {
                ("Pro", 20.0, 250_000_000)
            }
        }
        ProviderKind::Antigravity => {
            if p.contains("250") {
                ("AI Ultra", 250.0, 6_000_000_000)
            } else if p.contains("ultra") || p.contains("200") {
                ("AI Ultra", 200.0, 5_500_000_000)
            } else if p.contains("max") || p.contains("100") {
                ("AI Max", 100.0, 3_200_000_000)
            } else if p.contains("enterprise") {
                ("Enterprise", 45.0, 1_500_000_000)
            } else if p.contains("pro") || p.contains("one") || p.contains("standard") {
                ("AI Pro", 20.0, 800_000_000)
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

fn build_token_estimate(
    acc: &AccountRecord,
    weekly_win: Option<&QuotaWindow>,
    session_win: Option<&QuotaWindow>,
    banked: &[BankedResetCredit],
    ledger: Option<&AccountUsageLedger>,
) -> TokenEstimate {
    let raw_plan = acc
        .billing
        .plan_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(acc.plan.as_deref());

    let (tier_name, default_usd, base_weekly_tokens) = infer_tier_baseline(acc.provider, raw_plan);

    let (effective_monthly_usd, price_inferred) = if let Some(cost) = acc.billing.monthly_cost {
        let usd = match acc.billing.currency.as_deref().unwrap_or("USD") {
            "KRW" | "₩" => cost / KRW_PER_USD,
            _ => cost,
        };
        (usd.max(0.0), false)
    } else {
        (default_usd.max(0.0), true)
    };

    // If provider didn't supply a plan name (raw_plan is None) but user set an explicit monthly cost,
    // display an appropriate tier label instead of showing "AI Pro · $200".
    let tier_name = if raw_plan.is_none() && !price_inferred && acc.provider == ProviderKind::Antigravity {
        if effective_monthly_usd >= 180.0 {
            "AI Ultra"
        } else if effective_monthly_usd >= 80.0 {
            "AI Max"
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
    } else {
        (price_scaled_baseline, "tier_baseline".to_owned())
    };

    let rem_pct = weekly_win
        .and_then(|w| w.remaining_percent)
        .or_else(|| session_win.and_then(|w| w.remaining_percent));

    let remaining_weekly_tokens =
        rem_pct.map(|p| ((weekly_capacity_tokens as f64) * (p / 100.0)).round() as u64);

    let banked_count = banked.len() as u64;
    let banked_reset_tokens = weekly_capacity_tokens.saturating_mul(banked_count);
    let total_available_tokens = match remaining_weekly_tokens {
        Some(rem) => Some(rem.saturating_add(banked_reset_tokens)),
        None if banked_reset_tokens > 0 => Some(banked_reset_tokens),
        None => None,
    };

    let weekly_value_usd = effective_monthly_usd / 4.33;
    let remaining_weekly_value_usd =
        rem_pct.map(|p| ((weekly_value_usd * (p / 100.0)) * 10.0).round() / 10.0);
    let banked_reset_value_usd = ((weekly_value_usd * banked_count as f64) * 10.0).round() / 10.0;
    let total_available_value_usd = match remaining_weekly_value_usd {
        Some(rem) => Some(((rem + banked_reset_value_usd) * 10.0).round() / 10.0),
        None if banked_reset_value_usd > 0.0 => Some(banked_reset_value_usd),
        None => None,
    };

    let now = Utc::now();
    let expiring_banked_7d_count = banked
        .iter()
        .filter(|b| b.expires_at.is_some_and(|exp| (exp - now).num_hours() <= 168))
        .count();
    let expiring_banked_7d_tokens =
        weekly_capacity_tokens.saturating_mul(expiring_banked_7d_count as u64);
    let expiring_banked_7d_value_usd =
        ((weekly_value_usd * expiring_banked_7d_count as f64) * 10.0).round() / 10.0;

    let daily_burn_target_usd = match (remaining_weekly_value_usd, weekly_win.and_then(|w| w.resets_at)) {
        (Some(val), Some(reset_at)) if val > 0.0 && reset_at > now => {
            let days_left = ((reset_at - now).num_minutes() as f64 / 1440.0).max(0.5);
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
    let ko = lang.eq_ignore_ascii_case("ko");
    let now = Utc::now();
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
    let mut timeline: Vec<TimelineEvent> = Vec::new();

    let mut total_banked_resets = 0usize;
    let mut expiring_banked_resets_72h = 0usize;
    let mut expiring_banked_resets_7d = 0usize;
    let mut upcoming_renewals_7d = 0usize;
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

    for acc in &store.accounts {
        let mut banked: Vec<BankedResetCredit> = acc
            .api_banked_resets
            .iter()
            .chain(acc.manual_banked_resets.iter())
            .filter(|b| b.expires_at.is_none_or(|exp| exp > now))
            .cloned()
            .collect();
        banked.sort_by_key(|b| b.expires_at);

        let earliest_banked_hours = banked
            .iter()
            .filter_map(|b| b.expires_at)
            .map(|exp| (exp - now).num_minutes() as f64 / 60.0)
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let (next_renewal_iso, renewal_days_left) = compute_next_renewal(&acc.billing);

        if acc.enabled {
            total_banked_resets += banked.len();
            for b in &banked {
                if let Some(exp) = b.expires_at {
                    let hrs = (exp - now).num_minutes() as f64 / 60.0;
                    if hrs <= 72.0 {
                        expiring_banked_resets_72h += 1;
                    }
                    if hrs <= 168.0 {
                        expiring_banked_resets_7d += 1;
                    }
                }
            }
            if let Some(days) = renewal_days_left {
                if days <= 7 {
                    upcoming_renewals_7d += 1;
                }
            }
        }

        let (session_win, weekly_win) = find_primary_windows(acc.provider, &acc.windows);
        let session_rem = session_win.and_then(|w| w.remaining_percent);
        let weekly_rem = weekly_win.and_then(|w| w.remaining_percent);

        let token_est = build_token_estimate(
            acc,
            weekly_win,
            session_win,
            &banked,
            store.usage_ledger.get(&acc.id),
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
        let has_usable_quota = !is_session_empty
            && !is_weekly_empty
            && !(acc.windows.is_empty() && acc.last_error.is_some());

        // Active upcoming official global reset for this provider (strictly BEFORE target_at passes!)
        let active_global_reset = news.upcoming_resets.iter().find(|ur| {
            ur.provider == acc.provider
                && match (ur.target_at, ur.end_at) {
                    (Some(target), _) => target > now,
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

        // Whether a Banked Reset credit is genuinely actionable right now:
        // - Respect provider's `usable_now == Some(false)` flag
        // - Don't recommend burning a paid weekly Banked Reset while 5h-throttled with weekly left
        //   (unless the credit itself is explicitly usable now AND expires within 24h)
        // - Don't recommend burning a paid Banked Reset when a free Global Reset (<24h) or free Weekly Reset (<12h) is imminent
        let has_usable_banked_now = !banked.is_empty()
            && !global_reset_within_24h
            && !(is_weekly_empty && weekly_reset_within_12h)
            && banked.iter().any(|b| {
                if b.usable_now == Some(false) {
                    return false;
                }
                if is_weekly_empty {
                    true
                } else if is_session_empty {
                    b.usable_now == Some(true)
                        && b.expires_at
                            .is_some_and(|e| (e - now).num_minutes() <= 24 * 60)
                } else {
                    false
                }
            });

        if !acc.enabled {
            reasons.push(if ko { "비활성화됨" } else { "Disabled" }.into());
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
                    if let Some(reset_at) = w.resets_at {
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
                        }

                        // 3b. 5-hour session-cap bottleneck risk:
                        // Accounts with BOTH a 7d weekly quota AND a 5h burst cap (e.g. Claude, Antigravity)
                        // cannot burn all remaining weekly quota at the last minute because 5h walls throttle you!
                        // Estimate how many full 5h burns (~18% weekly each) are needed vs remaining awake 5h slots.
                        if hrs_left > 0.0 && hrs_left <= 72.0 && rem >= 15.0 {
                            if let (Some(s_win), Some(s_rem)) = (session_win, session_rem) {
                                let curr_5h_hrs_left = s_win
                                    .resets_at
                                    .map(|r| ((r - now).num_minutes() as f64 / 60.0).max(0.0))
                                    .unwrap_or(0.0);
                                let future_hrs = (hrs_left - curr_5h_hrs_left).max(0.0);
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
                                            "⚡ 5h 한도 병목 경고 — 주간 {:.0}% 소진에 5h 창 ~{:.1}회 필요 (리셋 전 가용 ~{:.1}회 · 창 열릴 때마다 바로 소진 필수)",
                                            rem, needed_5h_cycles, total_5h_slots
                                        )
                                    } else {
                                        format!(
                                            "⚡ 5h cap bottleneck — ~{:.1} full 5h burns needed for {:.0}% weekly left (~{:.1} slots before reset)",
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
                                                    "리셋까지 남은 5h 창은 약 {:.1}회뿐입니다. 나중에 몰아 쓰면 5h 제한에 걸려 다 못 쓰니 지금 바로 소진하세요.",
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
                                                    "Only ~{:.1} 5h windows remain before weekly reset — delaying will hit 5h walls and waste quota.",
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
                                            "⚡ 5h 분산 소진 권장 — 주간 {:.0}%를 리셋 전 ~{:.1}회 5h 창에 나눠 써야 다 씁니다",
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

            // 5. Billing renewal date approaching
            if let Some(days) = renewal_days_left {
                let effective_rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                if days <= 3 && effective_rem >= 20.0 {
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
                } else if days <= 7 && effective_rem >= 40.0 {
                    score += 10.0;
                    reasons.push(if ko {
                        format!("재결제 D-{} 다가옴", days)
                    } else {
                        format!("Renewal D-{} approaching", days)
                    });
                }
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
            if !has_usable_quota && !banked.is_empty() {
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

        // Collect 14-day timeline events for enabled accounts
        if acc.enabled {
            let weekly_val_usd = token_est.effective_monthly_usd / 4.33;
            for b in &banked {
                if let Some(exp) = b.expires_at {
                    let days = (exp - now).num_minutes() as f64 / 1440.0;
                    if days >= 0.0 && days <= 14.5 {
                        timeline.push(TimelineEvent {
                            id: format!("tl-br-{}-{}", acc.id, b.id),
                            kind: "banked_expiry".into(),
                            at: exp,
                            days_from_now: (days * 10.0).round() / 10.0,
                            provider: Some(acc.provider),
                            account_id: Some(acc.id.clone()),
                            account_label: acc.label.clone(),
                            title: if ko {
                                format!("{} 만료", b.label)
                            } else {
                                format!("{} expires", b.label)
                            },
                            detail: format!(
                                "~{} tok · ≈ ${:.0}",
                                format_tokens_short(token_est.weekly_capacity_tokens),
                                weekly_val_usd
                            ),
                            urgent: days <= 5.0,
                        });
                    }
                }
            }
            if let Some(w) = weekly_win {
                if let Some(resets_at) = w.resets_at {
                    let days = (resets_at - now).num_minutes() as f64 / 1440.0;
                    if days >= 0.0 && days <= 14.5 {
                        let rem_str = token_est
                            .remaining_weekly_tokens
                            .map(|t| {
                                if ko {
                                    format!("~{} tok 남음", format_tokens_short(t))
                                } else {
                                    format!("~{} tok left", format_tokens_short(t))
                                }
                            })
                            .unwrap_or_else(|| {
                                if ko {
                                    format!("{:.0}% 남음", w.remaining_percent.unwrap_or(0.0))
                                } else {
                                    format!("{:.0}% left", w.remaining_percent.unwrap_or(0.0))
                                }
                            });
                        timeline.push(TimelineEvent {
                            id: format!("tl-wk-{}", acc.id),
                            kind: "weekly_reset".into(),
                            at: resets_at,
                            days_from_now: (days * 10.0).round() / 10.0,
                            provider: Some(acc.provider),
                            account_id: Some(acc.id.clone()),
                            account_label: acc.label.clone(),
                            title: if ko {
                                "주간 쿼터 초기화"
                            } else {
                                "Weekly quota reset"
                            }
                            .into(),
                            detail: rem_str,
                            urgent: days <= 1.5 && w.remaining_percent.unwrap_or(0.0) >= 25.0,
                        });
                    }
                }
            }
            if let (Some(iso), Some(days)) = (&next_renewal_iso, renewal_days_left) {
                if (0..=14).contains(&days) {
                    if let Ok(nd) = NaiveDate::parse_from_str(iso, "%Y-%m-%d") {
                        // Use 12:00 UTC so date-only renewal events render on the exact calendar date
                        // across every timezone from UTC-11 to UTC+12.
                        if let Some(ndt) = nd.and_hms_opt(12, 0, 0) {
                            let at = chrono::DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc);
                            timeline.push(TimelineEvent {
                                id: format!("tl-ren-{}", acc.id),
                                kind: "renewal".into(),
                                at,
                                days_from_now: days as f64,
                                provider: Some(acc.provider),
                                account_id: Some(acc.id.clone()),
                                account_label: acc.label.clone(),
                                title: if ko {
                                    "구독 재결제"
                                } else {
                                    "Subscription renewal"
                                }
                                .into(),
                                detail: token_est.tier_label.clone(),
                                urgent: days <= 3,
                            });
                        }
                    }
                }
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
                weekly_remaining: weekly_rem,
                remaining_weekly_tokens: token_est.remaining_weekly_tokens,
                total_available_tokens: token_est.total_available_tokens,
                remaining_weekly_value_usd: token_est.remaining_weekly_value_usd,
                total_available_value_usd: token_est.total_available_value_usd,
                banked_count: banked.len(),
                earliest_banked_expiry_hours: earliest_banked_hours,
                renewal_days_left,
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
            plan: acc.plan.clone().or_else(|| acc.billing.plan_name.clone()),
            native_app_note,
            preferred_browser: acc.preferred_browser.clone(),
            task_tags,
            billing: acc.billing.clone(),
            next_renewal_iso,
            renewal_days_left,
            banked_resets: banked,
            earliest_banked_expiry_hours: earliest_banked_hours,
            windows: acc.windows.clone(),
            extra_credits_balance: acc.extra_credits_balance,
            token_estimate: token_est,
            last_synced_at: acc.last_synced_at,
            last_error: acc.last_error.clone(),
            has_credentials: acc.credentials.is_some(),
            is_active_local,
            enabled: acc.enabled,
            burn_score: (score * 10.0).round() / 10.0,
            burn_reasons: reasons,
        });
    }

    recommendations.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (i, rec) in recommendations.iter_mut().enumerate() {
        rec.rank = i + 1;
    }

    public_accounts.sort_by(|a, b| {
        b.burn_score
            .partial_cmp(&a.burn_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // Add upcoming official global resets to 14-day timeline (strictly while target_at is in the future)
    for ur in &news.upcoming_resets {
        let Some(target) = ur.target_at else { continue };
        if target <= now {
            continue;
        }
        let mins_left = (target - now).num_minutes().max(0);
        let days = mins_left as f64 / 1440.0;
        if days <= 14.5 {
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
                id: format!("tl-global-reset-{}", ur.id),
                kind: "global_reset".into(),
                at: target,
                days_from_now: (days.max(0.0) * 10.0).round() / 10.0,
                provider: Some(ur.provider),
                account_id: None,
                account_label: ur.author.clone(),
                title: if ko {
                    "🚨 공식 글로벌 리셋 예고".into()
                } else {
                    "🚨 Official Global Reset".into()
                },
                detail: short_countdown,
                urgent: days <= 2.0,
            });
        }
    }

    // Add promo expiry events to 14-day timeline
    for promo in &store.promo_events {
        if !promo.active {
            continue;
        }
        if let Some(exp) = promo.expires_at {
            let days = (exp - now).num_minutes() as f64 / 1440.0;
            if days >= 0.0 && days <= 14.5 {
                timeline.push(TimelineEvent {
                    id: format!("tl-promo-{}", promo.id),
                    kind: "promo_expiry".into(),
                    at: exp,
                    days_from_now: (days * 10.0).round() / 10.0,
                    provider: promo.provider,
                    account_id: None,
                    account_label: promo
                        .provider
                        .map(|p| p.display_name().to_owned())
                        .unwrap_or_else(|| "All".into()),
                    title: promo.title.clone(),
                    detail: promo.description.clone(),
                    urgent: days <= 2.0,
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
        let now = Utc::now();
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
        }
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
        for plan in ["Ultra", "Max 20x", "$200"] {
            assert_eq!(infer_tier_baseline(ProviderKind::Claude, Some(plan)), ("Ultra", 200.0, 4_000_000_000));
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

    #[test]
    fn five_hour_bottleneck_boosts_weekly_urgency() {
        let now = Utc::now();
        // Account with 53% weekly left resetting in 18h AND a 5h session cap (currently 100% open)
        let mut claude_with_5h = make_account("claude-5h", ProviderKind::Claude, "Max 5x", 53.0, 18, &[]);
        claude_with_5h.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(100.0),
            used_percent: Some(0.0),
            window_seconds: Some(18_000),
            resets_at: Some(now + Duration::hours(5)),
            extra_note: None,
        });
        // Identical account WITHOUT a 5h session bottleneck
        let claude_no_5h = make_account("claude-no-5h", ProviderKind::Claude, "Max 5x", 53.0, 18, &[]);

        let mut store = PersistedStore::default();
        store.accounts = vec![claude_no_5h, claude_with_5h];

        let dash = build_dashboard(&store, NewsSnapshot::default(), "ko");
        let rec_5h = dash.recommendations.iter().find(|r| r.account_id == "claude-5h").unwrap();
        let rec_no = dash.recommendations.iter().find(|r| r.account_id == "claude-no-5h").unwrap();

        assert!(
            rec_5h.score > rec_no.score + 10.0,
            "5h cap bottleneck should significantly boost urgency ({} vs {})",
            rec_5h.score,
            rec_no.score
        );
        assert!(
            rec_5h.reasons.iter().any(|r| r.contains("5h 한도 병목")),
            "Expected 5h bottleneck warning in reasons: {:?}",
            rec_5h.reasons
        );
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
}
