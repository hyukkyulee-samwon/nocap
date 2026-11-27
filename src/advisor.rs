use crate::models::*;
use chrono::{Datelike, NaiveDate, Utc};

const KRW_PER_USD: f64 = 1400.0;

pub fn compute_next_renewal(billing: &BillingInfo) -> (Option<String>, Option<i64>) {
    let today = Utc::now().date_naive();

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

fn find_primary_windows(windows: &[QuotaWindow]) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let session = windows.iter().find(|w| {
        let l = w.label.to_lowercase();
        l == "session"
            || l.contains("5h")
            || l.contains("session")
            || w.window_seconds == Some(18000)
    });
    let weekly = windows.iter().find(|w| {
        let l = w.label.to_lowercase();
        l == "weekly"
            || l.contains("weekly")
            || l.contains("7d")
            || w.window_seconds == Some(604800)
    });
    (session, weekly)
}

/// Returns (human_tier_name, default_monthly_usd, baseline_weekly_tokens)
fn infer_tier_baseline(provider: ProviderKind, raw_plan: Option<&str>) -> (&'static str, f64, u64) {
    let p = raw_plan.unwrap_or("").trim().to_ascii_lowercase();
    match provider {
        ProviderKind::Codex => {
            if p.contains("promax") || p.contains("pro_max") || p.contains("500") || p.contains("20x") {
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
            if p.contains("20x") || p.contains("200") {
                ("Max 20x", 200.0, 4_000_000_000)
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
            if p.contains("ultra") || p.contains("250") {
                ("AI Ultra", 250.0, 6_000_000_000)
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
        (usd, false)
    } else {
        (default_usd, true)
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
        (Some(val), Some(reset_at)) if val > 0.0 => {
            let days_left = ((reset_at - now).num_minutes() as f64 / 1440.0).max(0.5);
            Some((((val + expiring_banked_7d_value_usd) / days_left) * 10.0).round() / 10.0)
        }
        (Some(val), None) if val > 0.0 => Some(((val / 7.0) * 10.0).round() / 10.0),
        _ => None,
    };

    let tier_label = if effective_monthly_usd >= 1.0 {
        format!("{tier_name} · ${:.0}", effective_monthly_usd.round())
    } else {
        tier_name.to_owned()
    };

    let actual_7d_tokens = acc.profile_stats.as_ref().and_then(|s| s.last_7d_tokens);

    // Compute Burn Pace forecast when we have real 7-day daily history + weekly window
    let burn_pace = acc.profile_stats.as_ref().and_then(|ps| {
        if ps.daily_tokens_7d.is_empty() {
            return None;
        }
        let days_recorded = ps.daily_tokens_7d.len().max(1) as f64;
        let total_hist: u64 = ps.daily_tokens_7d.iter().map(|b| b.tokens).sum();
        let avg_daily = (total_hist as f64 / days_recorded).round() as u64;
        let rem_tok = remaining_weekly_tokens.unwrap_or(0);
        let days_left = weekly_win
            .and_then(|w| w.resets_at)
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
            daily_history: ps.daily_tokens_7d.clone(),
        })
    });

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

pub fn build_dashboard(store: &PersistedStore, news: NewsSnapshot) -> DashboardResponse {
    let now = Utc::now();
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

        total_banked_resets += banked.len();
        let earliest_banked_hours = banked
            .iter()
            .filter_map(|b| b.expires_at)
            .map(|exp| (exp - now).num_minutes() as f64 / 60.0)
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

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

        let (next_renewal_iso, renewal_days_left) = compute_next_renewal(&acc.billing);
        if let Some(days) = renewal_days_left {
            if days <= 7 {
                upcoming_renewals_7d += 1;
            }
        }

        let (session_win, weekly_win) = find_primary_windows(&acc.windows);
        let session_rem = session_win.and_then(|w| w.remaining_percent);
        let weekly_rem = weekly_win.and_then(|w| w.remaining_percent);

        let token_est = build_token_estimate(acc, weekly_win, session_win, &banked);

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
        let has_usable_quota = !is_session_empty && !is_weekly_empty;

        if !acc.enabled {
            reasons.push("Disabled".into());
        } else {
            // 1. Value-weighted remaining capacity / daily burn pressure (Core insight: $500 78% > $200 90%!)
            if let (Some(rem_val), Some(rem_tok)) = (
                token_est.remaining_weekly_value_usd,
                token_est.remaining_weekly_tokens,
            ) {
                if rem_val > 1.0 && has_usable_quota {
                    let daily_usd = token_est.daily_burn_target_usd.unwrap_or(rem_val / 7.0);
                    // Scale smoothly: $5/day -> ~7pts, $15/day -> ~18pts, $30+/day -> ~28pts
                    let value_pts = (daily_usd * 1.1).min(30.0);
                    score += value_pts;
                    reasons.push(format!(
                        "{} · ~{} tok left (≈ ${:.0}/wk, burn ${:.0}/d)",
                        token_est.tier_label,
                        format_tokens_short(rem_tok),
                        rem_val,
                        daily_usd
                    ));
                }
            }

            // 2. Banked Reset expiration & tier-weighted value (includes 7-day expiring loss value!)
            if !banked.is_empty() {
                if let Some(hrs) = earliest_banked_hours {
                    if hrs <= 24.0 {
                        score += 42.0 * tier_weight.min(1.3);
                        reasons.push(format!(
                            "{} Banked Resets — expires in {:.0}h (~{} tok · ≈ ${:.0} at risk)",
                            banked.len(),
                            hrs.max(0.5),
                            format_tokens_short(token_est.expiring_banked_7d_tokens.max(token_est.weekly_capacity_tokens)),
                            token_est.expiring_banked_7d_value_usd.max(token_est.effective_monthly_usd / 4.33)
                        ));
                        primary_action = Some((
                            format!("{} — Banked Reset expires in {:.0}h, burn now", token_est.tier_label, hrs.max(1.0)),
                            format!(
                                "Exhaust your current quota first, then trigger your Banked Reset before it evaporates in ~{:.0}h.",
                                hrs.max(1.0)
                            ),
                        ));
                    } else if hrs <= 120.0 {
                        let days = (hrs / 24.0).ceil();
                        // Weight by actual dollars at risk from expiring banked resets within 7d
                        let risk_bonus = (token_est.expiring_banked_7d_value_usd * 0.12).min(18.0);
                        score += (18.0 + risk_bonus) * tier_weight.min(1.25);
                        let reset_word = if token_est.expiring_banked_7d_count == 1 { "reset" } else { "resets" };
                        let cap_word = if token_est.expiring_banked_7d_count == 1 { "Banked Reset" } else { "Banked Resets" };
                        reasons.push(format!(
                            "{} {} expiring <7d (soonest D-{:.0} · ~{} tok / ≈ ${:.0} at risk)",
                            token_est.expiring_banked_7d_count,
                            reset_word,
                            days,
                            format_tokens_short(token_est.expiring_banked_7d_tokens),
                            token_est.expiring_banked_7d_value_usd
                        ));
                        primary_action = Some((
                            format!(
                                "{} — {} {} expiring D-{:.0} (~{} tok)",
                                token_est.tier_label,
                                token_est.expiring_banked_7d_count,
                                cap_word,
                                days,
                                format_tokens_short(token_est.total_available_tokens.unwrap_or(token_est.banked_reset_tokens))
                            ),
                            format!(
                                "Cook your remaining ~{} tok first so you can trigger Banked Resets before ≈ ${:.0} in value evaporates.",
                                format_tokens_short(token_est.remaining_weekly_tokens.unwrap_or(0)),
                                token_est.expiring_banked_7d_value_usd
                            ),
                        ));
                    } else {
                        score += (12.0 + banked.len().min(3) as f64 * 2.5) * tier_weight.min(1.25);
                        let days = (hrs / 24.0).floor();
                        reasons.push(format!(
                            "{} Banked Resets (+~{} tok · soonest {:.0}d)",
                            banked.len(),
                            format_tokens_short(token_est.banked_reset_tokens),
                            days
                        ));
                    }
                } else {
                    score += 14.0 * tier_weight.min(1.25);
                    reasons.push(format!(
                        "{} Banked Resets (+~{} tok)",
                        banked.len(),
                        format_tokens_short(token_est.banked_reset_tokens)
                    ));
                }
            }

            // 3. Weekly reset imminent with high remaining value ("use it or lose it")
            if let (Some(w), Some(rem)) = (weekly_win, weekly_rem) {
                if rem > 5.0 {
                    if let Some(reset_at) = w.resets_at {
                        let hrs_left = (reset_at - now).num_minutes() as f64 / 60.0;
                        let rem_tok_str = token_est
                            .remaining_weekly_tokens
                            .map(|t| format!("~{} tok", format_tokens_short(t)))
                            .unwrap_or_else(|| format!("{:.0}%", rem));
                        if hrs_left > 0.0 && hrs_left <= 24.0 {
                            let pts = (rem / 100.0) * 38.0 * tier_weight.min(1.35);
                            score += pts;
                            reasons.push(format!(
                                "Weekly reset in {:.1}h · {} expiring",
                                hrs_left, rem_tok_str
                            ));
                            if primary_action.is_none() {
                                primary_action = Some((
                                    format!(
                                        "{} — {} resets in {:.0}h",
                                        token_est.tier_label, rem_tok_str, hrs_left
                                    ),
                                    "Burn your remaining weekly quota before it resets to zero.".into(),
                                ));
                            }
                        } else if hrs_left > 24.0 && hrs_left <= 72.0 && rem >= 35.0 {
                            score += (rem / 100.0) * 20.0 * tier_weight.min(1.3);
                            reasons.push(format!(
                                "Weekly reset in {:.1}d · {}",
                                hrs_left / 24.0,
                                rem_tok_str
                            ));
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
                            score += (rem / 100.0) * 20.0;
                            reasons.push(format!(
                                "Active 5h window ({:.1}h left · {:.0}% remaining)",
                                hrs_left, rem
                            ));
                            if primary_action.is_none() {
                                primary_action = Some((
                                    format!("Finish open 5h window ({:.0}% left)", rem),
                                    "Finish burning your active 5-hour session window before switching accounts.".into(),
                                ));
                            }
                        } else if hrs_left > 2.5 {
                            score += 8.0;
                            reasons.push(format!("5h session active ({:.0}% left)", rem));
                        }
                    }
                }
            }

            // 5. Billing renewal date approaching
            if let Some(days) = renewal_days_left {
                let effective_rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                if days <= 3 && effective_rem >= 20.0 {
                    score += 20.0 * tier_weight.min(1.3);
                    reasons.push(format!("Renewal D-{} · pre-billing burn window", days));
                    if primary_action.is_none() {
                        primary_action = Some((
                            format!("Renewal D-{} — burn remaining quota before billing", days),
                            "Next billing cycle is around the corner. Use remaining tokens or review whether to renew.".into(),
                        ));
                    }
                } else if days <= 7 && effective_rem >= 40.0 {
                    score += 10.0;
                    reasons.push(format!("Renewal D-{} approaching", days));
                }
            }

            // 6. Global Reset News / Promo Events boost
            if acc.provider == ProviderKind::Codex {
                if codex_prob_24h >= 40 {
                    score += 20.0;
                    reasons.push(format!("codex-reset.com 24h reset odds {}%", codex_prob_24h));
                    if primary_action.is_none() && has_usable_quota {
                        primary_action = Some((
                            format!("Global reset odds {}% — cook Codex first", codex_prob_24h),
                            "High probability of a free global reset soon — burn your current Codex quota aggressively.".into(),
                        ));
                    }
                } else if codex_prob_48h >= 55 {
                    score += 10.0;
                    reasons.push(format!("codex-reset.com 48h reset odds {}%", codex_prob_48h));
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
                    reasons.push(format!("Event: {}", promo.title));
                    if primary_action.is_none() && has_usable_quota {
                        primary_action = Some((
                            format!("Active promo: {}", promo.title),
                            promo.description.clone(),
                        ));
                    }
                }
            }

            // Exhausted handling
            if !has_usable_quota && banked.is_empty() {
                score = (score * 0.1).min(5.0);
                reasons.insert(0, "Quota exhausted (waiting for reset)".into());
            } else if !has_usable_quota && !banked.is_empty() {
                score += 15.0 * tier_weight.min(1.3);
                reasons.insert(
                    0,
                    format!("Quota empty — {} Banked Resets ready to trigger", banked.len()),
                );
            }

            if score == 0.0 && has_usable_quota {
                let rem = weekly_rem.or(session_rem).unwrap_or(50.0);
                score = (rem * 0.15 * tier_weight).clamp(5.0, 25.0);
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
                (
                    format!("{} — {} Banked Resets ready to trigger", token_est.tier_label, banked.len()),
                    format!("Trigger a Banked Reset in {} settings to restore full weekly quota immediately.", acc.provider.display_name()),
                )
            } else if !has_usable_quota {
                (
                    "Waiting for quota reset".into(),
                    "Switch to another account until the next reset window.".into(),
                )
            } else if let (Some(rem_tok), Some(rem_val)) = (
                token_est.remaining_weekly_tokens,
                token_est.remaining_weekly_value_usd,
            ) {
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
                            title: format!("{} expires", b.label),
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
                            .map(|t| format!("~{} tok left", format_tokens_short(t)))
                            .unwrap_or_else(|| format!("{:.0}% left", w.remaining_percent.unwrap_or(0.0)));
                        timeline.push(TimelineEvent {
                            id: format!("tl-wk-{}", acc.id),
                            kind: "weekly_reset".into(),
                            at: resets_at,
                            days_from_now: (days * 10.0).round() / 10.0,
                            provider: Some(acc.provider),
                            account_id: Some(acc.id.clone()),
                            account_label: acc.label.clone(),
                            title: "Weekly quota reset".into(),
                            detail: rem_str,
                            urgent: days <= 1.5 && w.remaining_percent.unwrap_or(0.0) >= 25.0,
                        });
                    }
                }
            }
            if let (Some(iso), Some(days)) = (&next_renewal_iso, renewal_days_left) {
                if (0..=14).contains(&days) {
                    if let Ok(nd) = NaiveDate::parse_from_str(iso, "%Y-%m-%d") {
                        if let Some(ndt) = nd.and_hms_opt(0, 0, 0) {
                            let at = chrono::DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc);
                            timeline.push(TimelineEvent {
                                id: format!("tl-ren-{}", acc.id),
                                kind: "renewal".into(),
                                at,
                                days_from_now: days as f64,
                                provider: Some(acc.provider),
                                account_id: Some(acc.id.clone()),
                                account_label: acc.label.clone(),
                                title: "Subscription renewal".into(),
                                detail: token_est.tier_label.clone(),
                                urgent: days <= 3,
                            });
                        }
                    }
                }
            }
        }

        if acc.enabled && (has_usable_quota || !banked.is_empty()) {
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

        public_accounts.push(PublicAccount {
            id: acc.id.clone(),
            provider: acc.provider,
            provider_name: acc.provider.display_name().to_owned(),
            source: acc.source,
            label: acc.label.clone(),
            email: acc.email.clone(),
            plan: acc.plan.clone().or_else(|| acc.billing.plan_name.clone()),
            native_app_note,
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
    }
}
