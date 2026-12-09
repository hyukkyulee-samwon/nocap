use crate::{PerksReport, advisor, models::*, news, perks, providers, store::Store};
use chrono::{DateTime, Datelike, Local, Utc, Weekday};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const SERVER_URL: &str = "http://127.0.0.1:4747";

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.0}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0}K", n as f64 / 1_000.0)
    } else {
        format!("{n}")
    }
}

fn ko_weekday(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "월",
        Weekday::Tue => "화",
        Weekday::Wed => "수",
        Weekday::Thu => "목",
        Weekday::Fri => "금",
        Weekday::Sat => "토",
        Weekday::Sun => "일",
    }
}

fn fmt_local_time(dt: DateTime<Utc>, ko: bool) -> String {
    let local: DateTime<Local> = dt.with_timezone(&Local);
    let tz = advisor::local_tz_short();
    if ko {
        format!(
            "{}. {}. ({}) {} {}",
            local.month(),
            local.day(),
            ko_weekday(local.weekday()),
            local.format("%H:%M"),
            tz
        )
    } else {
        format!("{} {}", local.format("%a, %b %d, %H:%M"), tz)
    }
}

fn fmt_local_date(dt: DateTime<Utc>, ko: bool) -> String {
    let local: DateTime<Local> = dt.with_timezone(&Local);
    if ko {
        format!(
            "{}. {}. ({})",
            local.month(),
            local.day(),
            ko_weekday(local.weekday())
        )
    } else {
        local.format("%a, %b %d").to_string()
    }
}

fn fmt_countdown(dt: DateTime<Utc>, ko: bool) -> String {
    let mins = (dt - Utc::now()).num_minutes();
    if mins <= 0 {
        return if ko { "초기화 중".into() } else { "resetting".into() };
    }
    let days = mins / 1440;
    let hours = (mins % 1440) / 60;
    let rem_mins = mins % 60;
    if ko {
        if days > 0 {
            format!("{days}일 {hours}시간")
        } else if hours > 0 {
            format!("{hours}시간 {rem_mins}분")
        } else {
            format!("{rem_mins}분")
        }
    } else if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {rem_mins}m")
    } else {
        format!("{rem_mins}m")
    }
}

fn subscription_end_tag(auto_renew: bool, days: Option<i64>, ko: bool) -> String {
    match (auto_renew, days) {
        (false, Some(d)) if ko => format!(" [구독 종료 D-{d}]"),
        (false, Some(d)) => format!(" [Ends D-{d}]"),
        _ => String::new(),
    }
}

fn banked_policy_tag(br: &BankedResetCredit, billing: &BillingInfo, ko: bool) -> String {
    if br.cutoff_by_subscription == Some(true) {
        let label = if ko { "구독 종료로 강제 소멸" } else { "forfeited at sub end" };
        return match br.expires_at {
            Some(at) => {
                let nominal = if ko { "원래 만료" } else { "nominal expiry" };
                format!(" [{label} · {nominal} {}]", fmt_local_time(at, ko))
            }
            None => format!(" [{label}]"),
        };
    }
    if !billing.auto_renew && br.survival_policy.as_deref() == Some("survives_on_resubscribe") {
        return if ko { " [재구독 시 유지]" } else { " [survives on resubscribe]" }.into();
    }
    String::new()
}

pub fn format_cook_order_text(dash: &DashboardResponse, task: Option<&str>, lang: &str) -> String {
    let ko = lang.eq_ignore_ascii_case("ko");
    let tz_label = advisor::local_tz_short();
    let task_clean = task
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");

    let recs: Vec<&BurnRecommendation> = match &task_clean {
        Some(t) => dash
            .recommendations
            .iter()
            .filter(|r| r.task_tags.iter().any(|tag| tag.eq_ignore_ascii_case(t)))
            .collect(),
        None => dash.recommendations.iter().collect(),
    };

    if recs.is_empty() {
        if dash.accounts.is_empty() {
            return if ko {
                "연결된 계정이 없습니다. http://127.0.0.1:4747 에서 로컬 감지 또는 계정을 추가해 주세요.".into()
            } else {
                "No connected accounts found in nocap. Run local discovery or add an account at http://127.0.0.1:4747.".into()
            };
        }
        if let Some(task) = task_clean {
            return if ko {
                format!("‘{task}’ 작업에 맞는 사용 가능한 계정이 없습니다.")
            } else {
                format!("No available accounts match the task ‘{task}’.")
            };
        }
        return if ko {
            "현재 즉시 사용 가능한 계정이 없습니다. `nocap status`로 계정별 한도와 리셋 시각을 확인하세요.".into()
        } else {
            "No accounts are available immediately. Run `nocap status` to check account quotas and reset times.".into()
        };
    }

    let mut out = String::new();
    let header_task = task_clean
        .as_deref()
        .map(|t| if ko { format!(" (작업: {t})") } else { format!(" (task: {t})") })
        .unwrap_or_default();
    let monthly_spend_str = if dash.summary.monthly_cost_krw > 0.0 && dash.summary.monthly_cost_usd > 0.0 {
        format!(
            "${:.0} + ₩{:.0}",
            dash.summary.monthly_cost_usd, dash.summary.monthly_cost_krw
        )
    } else if dash.summary.monthly_cost_krw > 0.0 {
        format!("₩{:.0}", dash.summary.monthly_cost_krw)
    } else {
        format!("${:.0}", dash.summary.monthly_cost_usd)
    };

    let ending = dash.summary.ending_subscriptions_14d
        .max(dash.summary.ending_subscriptions_7d);
    let ending_segment = match ending {
        0 => String::new(),
        n if ko => format!(" · 구독 종료 임박 {n}건"),
        n => format!(" · {n} ending soon"),
    };
    if ko {
        out.push_str(&format!(
            "nocap 소진 우선순위{header_task} · 시간대: {tz_label}\n"
        ));
        out.push_str(&format!(
            "전체 잔여: ~{} tok (≈ ${:.0}) · Banked Reset {}개 (7일 내 만료 {}개){ending_segment} · 월 {monthly_spend_str}\n\n",
            fmt_tokens(dash.summary.total_available_tokens),
            dash.summary.total_available_value_usd,
            dash.summary.total_banked_resets,
            dash.summary.expiring_banked_resets_7d,
        ));
    } else {
        out.push_str(&format!(
            "nocap Cook Order{header_task} · Local TZ: {tz_label}\n"
        ));
        out.push_str(&format!(
            "Portfolio: ~{} tok available (≈ ${:.0}) · {} Banked Resets ({} expiring <7d){ending_segment} · {monthly_spend_str}/mo\n\n",
            fmt_tokens(dash.summary.total_available_tokens),
            dash.summary.total_available_value_usd,
            dash.summary.total_banked_resets,
            dash.summary.expiring_banked_resets_7d,
        ));
    }

    for (idx, rec) in recs.iter().take(3).enumerate() {
        let rank_tag = if ko {
            if idx == 0 {
                "지금 먼저 소진 (#1)".to_owned()
            } else {
                format!("다음 순위 (#{})", idx + 1)
            }
        } else if idx == 0 {
            "COOK FIRST (#1)".to_owned()
        } else {
            format!("NEXT (#{})", idx + 1)
        };
        let tok_str = rec
            .total_available_tokens
            .map(|n| format!("~{} tok", fmt_tokens(n)))
            .unwrap_or_else(|| "—".into());
        let val_str = rec
            .total_available_value_usd
            .filter(|v| *v > 0.0)
            .map(|v| format!(" (≈ ${:.0})", v))
            .unwrap_or_default();
        let wk_str = rec
            .weekly_remaining
            .map(|w| if ko { format!(" · 주간 {:.0}%", w) } else { format!(" · Wk {:.0}%", w) })
            .unwrap_or_default();
        let mode_tag = if rec.provider == ProviderKind::Claude && rec.session_5h_mode == Some(Session5hMode::WeeklyOnly) {
            format!(" · {}", advisor::claude_weekly_only_reason(ko))
        } else {
            String::new()
        };
        let end_tag = subscription_end_tag(rec.auto_renew, rec.renewal_days_left, ko);
        let mut br_str = if rec.banked_count > 0 {
            if ko {
                format!(" · 리셋권 {}개", rec.banked_count)
            } else {
                format!(
                    " · {} {}",
                    rec.banked_count,
                    if rec.banked_count == 1 {
                        "Banked Reset"
                    } else {
                        "Banked Resets"
                    }
                )
            }
        } else {
            String::new()
        };

        let surviving = rec.surviving_banked_count;
        if surviving > 0 {
            br_str.push_str(&if ko {
                format!(" (리셋권 {surviving}장 재구독 시 유지)")
            } else {
                format!(" ({surviving} banked survive resubscribe)")
            });
        }
        if ko {
            out.push_str(&format!(
                "{rank_tag}: {} [{} · {}]{end_tag} — 점수 {:.0}\n",
                rec.label, rec.provider_name, rec.tier_label, rec.score
            ));
            out.push_str(&format!(
                "  실행 앱: {} · {}{}{}{}{mode_tag}\n",
                rec.native_app_note, tok_str, val_str, wk_str, br_str
            ));
            if idx == 0 {
                out.push_str(&format!("  이유: {}\n", rec.headline));
                out.push_str(&format!("  팁: {}\n", rec.action_tip));
            }
        } else {
            out.push_str(&format!(
                "{rank_tag}: {} [{} · {}]{end_tag} — Score {:.0}\n",
                rec.label, rec.provider_name, rec.tier_label, rec.score
            ));
            out.push_str(&format!(
                "  Open in: {} · {}{}{}{}{mode_tag}\n",
                rec.native_app_note, tok_str, val_str, wk_str, br_str
            ));
            if idx == 0 {
                out.push_str(&format!("  Why: {}\n", rec.headline));
                out.push_str(&format!("  Tip: {}\n", rec.action_tip));
            }
        }

        if let Some(acc) = dash.accounts.iter().find(|a| a.id == rec.account_id) {
            if let Some((exp, first_br)) = acc.banked_resets.iter()
                .filter_map(|br| br.effective_expires_at.or(br.expires_at).map(|at| (at, br)))
                .min_by_key(|(at, _)| *at)
            {
                let policy = banked_policy_tag(first_br, &acc.billing, ko);
                let time = fmt_local_time(exp, ko);
                let countdown = fmt_countdown(exp, ko);
                let label = &first_br.label;
                if ko {
                    out.push_str(&format!("  최단 만료: {label} · {countdown} 남음 ({time}){policy}\n"));
                } else {
                    out.push_str(&format!("  Soonest expiry: {label} in {countdown} ({time}){policy}\n"));
                }
            }
        }
        out.push('\n');
    }

    if let Some(fc) = &dash.news.codex_forecast {
        if let (Some(p24), Some(p48)) = (fc.prob_24h, fc.prob_48h) {
            if ko {
                out.push_str(&format!(
                    "Codex 리셋 레이더 (codex-reset.com): 24시간 {p24}% · 48시간 {p48}%\n"
                ));
            } else {
                out.push_str(&format!(
                    "Codex Reset Radar (codex-reset.com): 24h {p24}% · 48h {p48}%\n"
                ));
            }
        }
    }

    out.trim_end().to_owned()
}

pub fn format_full_status_text(dash: &DashboardResponse, lang: &str) -> String {
    let ko = lang.eq_ignore_ascii_case("ko");
    let tz_label = advisor::local_tz_short();
    let mut out = format_cook_order_text(dash, None, lang);
    if ko {
        out.push_str(&format!("\n\n--- 전체 계정 현황 (시간대: {tz_label}) ---\n"));
    } else {
        out.push_str(&format!("\n\n--- All Accounts (Local TZ: {tz_label}) ---\n"));
    }

    for acc in &dash.accounts {
        let tok = acc
            .token_estimate
            .total_available_tokens
            .map(|n| format!("~{} tok", fmt_tokens(n)))
            .unwrap_or_else(|| "—".into());
        let val = acc
            .token_estimate
            .total_available_value_usd
            .filter(|v| *v > 0.0)
            .map(|v| format!(" ≈ ${:.0}", v))
            .unwrap_or_default();
        let mode_tag = if acc.provider == ProviderKind::Claude && acc.session_5h_mode == Some(Session5hMode::WeeklyOnly) {
            if ko { " · 5h 제한 없음" } else { " · No 5h cap" }
        } else {
            ""
        };
        let score_lbl = if ko { "점수" } else { "Score" };
        let end_tag = subscription_end_tag(acc.billing.auto_renew, acc.renewal_days_left, ko);
        out.push_str(&format!(
            "\n• {} ({} · {}{mode_tag}){end_tag} — {score_lbl} {:.0} · {}{}\n",
            acc.label, acc.provider_name, acc.token_estimate.tier_label, acc.burn_score, tok, val
        ));
        for w in &acc.windows {
            let pct = w
                .remaining_percent
                .map(|p| format!("{:.0}%", p))
                .unwrap_or_else(|| "—".into());
            let rst = w
                .resets_at
                .map(|dt| {
                    if ko {
                        format!(" ({} 후 초기화 · {})", fmt_countdown(dt, true), fmt_local_time(dt, true))
                    } else {
                        format!(" (resets in {} · {})", fmt_countdown(dt, false), fmt_local_time(dt, false))
                    }
                })
                .unwrap_or_default();
            out.push_str(&format!("    - {}: {pct}{rst}\n", w.label));
        }
        for br in &acc.banked_resets {
            let exp = br
                .effective_expires_at
                .or(br.expires_at)
                .map(|dt| {
                    if ko {
                        format!("{} 후 만료 ({})", fmt_countdown(dt, true), fmt_local_time(dt, true))
                    } else {
                        format!("expires in {} ({})", fmt_countdown(dt, false), fmt_local_time(dt, false))
                    }
                })
                .unwrap_or_else(|| if ko { "만료 없음".into() } else { "no expiry".into() });
            let policy = banked_policy_tag(br, &acc.billing, ko);
            out.push_str(&format!("    - {}: {exp}{policy}\n", br.label));
        }
        if !acc.billing.auto_renew {
            let extra = acc.extra_credits_balance.is_some_and(|v| v > 0.0);
            let promo = acc.billing.manual_promo_credits_usd.is_some_and(|v| v > 0.0);
            let mut notes = Vec::new();
            if promo || (extra && acc.billing.extra_credits_is_prepaid) {
                notes.push(if ko {
                    "선불/프로모션 크레딧은 종료 전 사용 권장"
                } else {
                    "Use prepaid/promo credits before subscription end"
                });
            }
            if extra && !acc.billing.extra_credits_is_prepaid {
                notes.push(if ko {
                    "추가 크레딧은 종료 시 동결될 수 있음"
                } else {
                    "Extra credits may be frozen at subscription end"
                });
            }
            if !notes.is_empty() {
                out.push_str(&format!("    - {}\n", notes.join(" · ")));
            }
        }
    }

    let mut deadlines = dash.timeline.iter()
        .filter(|ev| (0.0..=30.0).contains(&ev.days_from_now))
        .take(12)
        .peekable();
    if deadlines.peek().is_some() {
        if ko {
            out.push_str(&format!("\n--- 임박한 30일 마감 ({tz_label}) ---\n"));
        } else {
            out.push_str(&format!("\n--- Upcoming 30d Deadlines ({tz_label}) ---\n"));
        }
        for ev in deadlines {
            let d_str = if ev.days_from_now < 1.0 {
                "D-0".into()
            } else {
                format!("D-{:.0}", ev.days_from_now.ceil())
            };
            let when = if matches!(ev.kind.as_str(), "renewal" | "subscription_end") {
                fmt_local_date(ev.at, ko)
            } else {
                fmt_local_time(ev.at, ko)
            };
            let policy = match ev.policy_tag.as_deref() {
                Some("forfeit_on_cancel") => if ko { " [종료 시 소멸]" } else { " [forfeited at sub end]" },
                Some("survives_on_resubscribe") => if ko { " [재구독 시 유지]" } else { " [survives on resubscribe]" },
                Some("credits_locked") => if ko { " [크레딧 동결]" } else { " [credits locked]" },
                Some("prepaid_at_risk") => if ko { " [선불 크레딧 소멸 위험]" } else { " [prepaid credits at risk]" },
                _ => "",
            };
            out.push_str(&format!(
                "• [{d_str}] {} — {} ({when}) · {}{policy}\n",
                ev.account_label, ev.title, ev.detail
            ));
        }
    }

    out.trim_end().to_owned()
}

pub fn print_skill_guide() {
    println!(
        r#"# nocap CLI Guide (v{})

Use `nocap` directly inside chat to tell the user which AI account (OpenAI Codex, Claude, Antigravity) to burn first — with all Banked Reset & quota expiry times automatically formatted in the user's local timezone.

## Commands
- `nocap cook [--lang ko|en]` — Instant #1–#3 Cook Order with remaining tokens, dollar value at risk, native app to open, and soonest local-TZ expiry.
- `nocap cook --task <coding|agent|refactoring|reasoning|writing> [--lang ko|en]` — Filter Cook Order by the user's current task.
- `nocap status [--lang ko|en]` — Full quota breakdown for every connected account + 30-day local-TZ deadline agenda + codex-reset.com odds.
- `nocap perks [--country CODE] [--json] [--lang ko|en]` — Show subscription benefits, claim status, and availability in the selected country.
- `nocap refresh [--lang ko|en]` — Force-sync live provider quotas & feeds, then print the updated Cook Order.
- `nocap open` — Open the visual dashboard (http://127.0.0.1:4747).

## Response Style
- Lead with **#1 COOK FIRST**: account name, plan tier, which native app to open, remaining tokens/value, and soonest local-TZ expiry.
- Mention #2 and #3 in one short line each.
- Never read or expose `~/Library/Application Support/nocap/store.json`.

[nocap:skill] end of guide"#,
        env!("CARGO_PKG_VERSION")
    );
}

async fn fetch_text_for_client(
    task: Option<&str>,
    full: bool,
    force_refresh: bool,
    lang: &str,
) -> Result<String, String> {
    let http = providers::build_http_client();
    let norm_lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };

    // Fast path: talk to local running nocap daemon (5ms response, warm cache)
    if force_refresh {
        let _ = http
            .post(format!("{SERVER_URL}/api/refresh?lang={norm_lang}"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await;
    }

    let mut query_params: Vec<(&str, &str)> = vec![("lang", norm_lang)];
    if let Some(t) = task.filter(|s| !s.trim().is_empty()) {
        query_params.push(("task", t.trim()));
    }
    if full {
        query_params.push(("full", "1"));
    }

    if let Ok(resp) = http
        .get(format!("{SERVER_URL}/api/cook"))
        .query(&query_params)
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(text) = resp.text().await {
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
    }

    // Offline fallback: compute directly from local vault even if daemon isn't running
    let store = Store::load();
    if force_refresh {
        let snapshot = store.snapshot().await;
        for mut acc in snapshot.accounts {
            if !acc.enabled {
                continue;
            }
            if acc.credentials.is_none() && acc.provider != ProviderKind::Antigravity {
                continue;
            }
            providers::sync_account(&http, &mut acc).await;
            let _ = store.merge_sync_result(&acc).await;
        }
    }
    let persisted = store.snapshot().await;
    let news_snap = news::fetch_news(&http).await;
    let dash = advisor::build_dashboard(&persisted, news_snap, norm_lang);
    if full {
        Ok(format_full_status_text(&dash, norm_lang))
    } else {
        Ok(format_cook_order_text(&dash, task, norm_lang))
    }
}

pub fn format_status_bar_text(dash: &DashboardResponse, task: Option<&str>) -> String {
    let task_clean = task
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let top = match &task_clean {
        Some(t) => dash
            .recommendations
            .iter()
            .find(|r| r.task_tags.iter().any(|tag| tag.eq_ignore_ascii_case(t)))
            .or_else(|| dash.recommendations.first()),
        None => dash.recommendations.first(),
    };

    let top = top.map(|t| (
        t.provider.as_str(), t.weekly_remaining.or(t.session_remaining), t.subscription_cutoff_risk,
    ));
    render_status_bar(top, |provider| {
        dash.accounts.iter()
            .filter(|a| a.enabled && a.provider == provider)
            .filter_map(|a| bar_account_remaining(&a.windows, a.session_5h_mode))
            .max_by(f64::total_cmp)
    })
}

fn bar_account_remaining(windows: &[QuotaWindow], mode: Option<Session5hMode>) -> Option<f64> {
    windows.iter()
        .filter(|w| is_aggregate_weekly_window(w))
        .find_map(|w| w.remaining_percent)
        .or_else(|| {
            if mode == Some(Session5hMode::WeeklyOnly) {
                return None;
            }
            windows.iter()
                .filter(|w| is_primary_5h_window(w))
                .find_map(|w| w.remaining_percent)
        })
}

fn render_status_bar(
    top: Option<(&str, Option<f64>, bool)>,
    best_remaining: impl Fn(ProviderKind) -> Option<f64>,
) -> String {
    let short = |p: &str| match p {
        "codex" => "CDX",
        "claude" => "CLD",
        "antigravity" => "AGY",
        _ => "AI",
    };
    let mut parts = Vec::new();
    if let Some((provider, remaining, cutoff)) = top {
        let pct = remaining.map(|v| format!("{}%", v.round() as i64)).unwrap_or_else(|| "—".into());
        let risk = if cutoff { "!" } else { "" };
        parts.push(format!("#1 {} {pct}{risk}", short(provider)));
    }
    for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
        if top.is_some_and(|(p, _, _)| p == provider.as_str()) {
            continue;
        }
        if let Some(pct) = best_remaining(provider) {
            parts.push(format!("{} {}%", short(provider.as_str()), pct.round() as i64));
        }
    }
    if parts.is_empty() {
        "[nocap: no accounts]".into()
    } else {
        format!("[{}]", parts.join(" · "))
    }
}

fn format_online_status_bar(dash: &Value, task: Option<&str>) -> Option<String> {
    let recs = dash["recommendations"].as_array()?;
    let task = task.map(str::trim).filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("all"));
    let matching = task.and_then(|t| {
        recs.iter().find(|r| {
            r["task_tags"].as_array().is_some_and(|tags| {
                tags.iter().filter_map(Value::as_str).any(|tag| tag.eq_ignore_ascii_case(t))
            })
        })
    });
    let top = matching.or_else(|| recs.first()).map(|r| {
        let remaining = r.get("weekly_remaining").and_then(Value::as_f64)
            .or_else(|| r.get("session_remaining").and_then(Value::as_f64));
        (
            r["provider"].as_str().unwrap_or(""),
            remaining,
            r["subscription_cutoff_risk"].as_bool() == Some(true),
        )
    });
    Some(render_status_bar(top, |provider| {
        dash["accounts"].as_array()?.iter()
            .filter(|a| a["enabled"].as_bool() != Some(false))
            .filter(|a| a["provider"].as_str() == Some(provider.as_str()))
            .filter_map(|a| {
                let windows: Vec<QuotaWindow> = a["windows"].as_array()?.iter()
                    .filter_map(|w| serde::Deserialize::deserialize(w).ok())
                    .collect();
                let mode = serde::Deserialize::deserialize(&a["session_5h_mode"]).ok();
                bar_account_remaining(&windows, mode)
            })
            .max_by(f64::total_cmp)
    }))
}

pub async fn run_cli_cook(
    task: Option<String>,
    full: bool,
    bar: bool,
    force_refresh: bool,
    lang: &str,
) {
    if bar {
        let http = providers::build_http_client();
        if force_refresh {
            let _ = http
                .post(format!("{SERVER_URL}/api/refresh?lang=en&soft=1"))
                .timeout(std::time::Duration::from_secs(12))
                .send()
                .await;
        }
        if let Ok(resp) = http
            .get(format!("{SERVER_URL}/api/dashboard?lang=en"))
            .timeout(std::time::Duration::from_secs(4))
            .send()
            .await
        {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(bar) = format_online_status_bar(&val, task.as_deref()) {
                    println!("{bar}");
                    return;
                }
            }
        }
        // Offline fallback
        let store = Store::load();
        let persisted = store.snapshot().await;
        let dash = advisor::build_dashboard(&persisted, NewsSnapshot::default(), lang);
        println!("{}", format_status_bar_text(&dash, task.as_deref()));
        return;
    }

    match fetch_text_for_client(task.as_deref(), full, force_refresh, lang).await {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("nocap error: {e}");
            std::process::exit(1);
        }
    }
}

fn anonymize_perks_report_ids(report: &mut PerksReport) {
    // Never emit email-derived local account IDs (e.g. antigravity-local-name-gmail-com) in CLI/MCP JSON.
    for (idx, row) in report.accounts.iter_mut().enumerate() {
        row.account_id = format!("{}-{}", row.perks.tier_key, idx + 1);
    }
}

pub async fn get_perks_output(
    country: Option<&str>,
    json: bool,
    lang: &str,
) -> Result<String, String> {
    let country = country
        .map(|raw| perks::normalize_country_code(raw).ok_or("Unsupported country code"))
        .transpose()?;
    if !matches!(lang, "en" | "ko") {
        return Err("Language must be ko or en".into());
    }
    let http = providers::build_http_client();
    let mut request = http
        .get(format!("{SERVER_URL}/api/perks"))
        .header(
            reqwest::header::ACCEPT,
            if json {
                "application/json"
            } else {
                "text/plain"
            },
        )
        .query(&[("lang", lang)])
        .timeout(std::time::Duration::from_secs(6));
    if let Some(code) = country {
        request = request.query(&[("country", code)]);
    }
    let mut report = match request.send().await {
        Ok(response) if response.status().is_success() => {
            if !json {
                let plain = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.split(';').next())
                    == Some("text/plain");
                if !plain {
                    return Err("Expected a text perks report from the local daemon".into());
                }
                return response
                    .text()
                    .await
                    .map_err(|_| "Could not read perks report".into());
            }
            response
                .json::<PerksReport>()
                .await
                .map_err(|_| "Invalid perks report from the local daemon")?
        }
        // A daemon from before /api/perks was introduced can also use the offline catalog.
        Ok(response) if response.status() != reqwest::StatusCode::NOT_FOUND => {
            return Err(format!(
                "Local perks request failed (HTTP {})",
                response.status()
            ));
        }
        Err(error) if !daemon_unreachable(&error) => {
            return Err("Local perks request failed".into());
        }
        _ => {
            let snapshot = Store::load().snapshot().await;
            let report = PerksReport::resolve(&snapshot, country, lang);
            if !json {
                return Ok(report.text(&snapshot, country, lang));
            }
            report
        }
    };
    anonymize_perks_report_ids(&mut report);
    serde_json::to_string_pretty(&report).map_err(|_| "Could not serialize perks report".into())
}

pub async fn run_cli_perks(country: Option<&str>, json: bool, lang: &str) {
    match get_perks_output(country, json, lang).await {
        Ok(output) => println!("{output}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

pub async fn run_cli_api(sub: &str) {
    match sub {
        "env" => {
            let mut token = crate::api_credits::read_persisted_proxy_token();
            if token.is_none() {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(3))
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                if let Ok(r) = client
                    .get(format!("{SERVER_URL}/api/api-credits/status"))
                    .send()
                    .await
                    && r.status().is_success()
                    && let Ok(v) = r.json::<Value>().await
                {
                    token = v["proxy_token"].as_str().map(str::to_owned);
                }
            }
            let Some(tok) = token.filter(|t| {
                t.starts_with("nocap_local_")
                    && t.len() >= 40
                    && t.len() <= 128
                    && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }) else {
                eprintln!("nocap daemon has not initialized its local proxy token yet. Start nocap.app first.");
                std::process::exit(1);
            };
            println!("export OPENAI_BASE_URL=\"http://127.0.0.1:4747/v1\"");
            println!("export OPENAI_API_KEY=\"{tok}\"");
            println!("export ANTHROPIC_BASE_URL=\"http://127.0.0.1:4747/v1/anthropic\"");
            println!("export ANTHROPIC_API_KEY=\"{tok}\"");
            eprintln!("# Run: eval \"$(nocap api env)\"");
            eprintln!("# Note: Setting ANTHROPIC_BASE_URL also routes standalone `claude` CLI calls through nocap's local proxy.");
        }
        "help" | "-h" | "--help" => {
            println!("Usage: nocap api [status|env]");
            println!("  status  Show expiry-ordered monthly API credit pools and Keychain key status");
            println!("  env     Print shell exports to route OpenAI/Anthropic SDKs through nocap's local proxy");
        }
        _ => {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            match client
                .get(format!("{SERVER_URL}/api/api-credits/status"))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    if let Ok(v) = r.json::<Value>().await {
                        let ready = v["ready_key_count"].as_u64().unwrap_or(0);
                        let rem = v["total_remaining_ready_usd"].as_f64().unwrap_or(0.0);
                        let allow = v["total_monthly_allowance_usd"].as_f64().unwrap_or(0.0);
                        println!(
                            "nocap API Credits · Ready keys: {ready} · Remaining: ${rem:.2} / ${allow:.0}/mo"
                        );
                        println!(
                            "Proxy: OpenAI={} | Anthropic={}",
                            v["proxy_openai_base_url"].as_str().unwrap_or(""),
                            v["proxy_anthropic_base_url"].as_str().unwrap_or("")
                        );
                        if let Some(arr) = v["accounts"].as_array() {
                            for acc in arr {
                                let rank = acc["cook_rank"]
                                    .as_u64()
                                    .map(|r| format!("#{r}"))
                                    .unwrap_or_else(|| " -".into());
                                let prov = acc["provider_name"].as_str().unwrap_or("");
                                let tier = acc["tier_label"].as_str().unwrap_or("");
                                let m = acc["monthly_allowance_usd"].as_f64().unwrap_or(0.0);
                                let spent = acc["spent_usd"].as_f64().unwrap_or(0.0);
                                let exp = acc["days_until_expiry"]
                                    .as_i64()
                                    .map(|d| format!("D-{d}"))
                                    .unwrap_or_else(|| "12mo".into());
                                let key_state = if acc["exhausted"].as_bool().unwrap_or(false) {
                                    "EXHAUSTED"
                                } else if acc["has_key"].as_bool().unwrap_or(false) {
                                    acc["key_hint"].as_str().unwrap_or("keychain")
                                } else {
                                    "no-key"
                                };
                                println!(
                                    "  {rank}  {prov:<11} {tier:<16} ${spent:>6.2}/${m:<4.0}  {exp:<5}  [{key_state}]"
                                );
                            }
                        }
                        return;
                    }
                }
                _ => {}
            }
            eprintln!("nocap daemon is not reachable at {SERVER_URL}. Start nocap.app first.");
            std::process::exit(1);
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PerksToolArgs {
    country: Option<String>,
    lang: Option<String>,
    #[serde(default)]
    json: bool,
}

#[derive(serde::Deserialize)]
struct SwitchAccount {
    id: String,
    provider: ProviderKind,
    label: String,
    email: Option<String>,
    enabled: bool,
    has_credentials: bool,
    is_active_local: bool,
    windows: Vec<QuotaWindow>,
}

impl SwitchAccount {
    fn is_switchable(&self) -> bool {
        self.enabled && self.has_credentials
    }
}

fn find_switch_account<'a>(
    accounts: &'a [SwitchAccount],
    query: &str,
) -> Result<&'a SwitchAccount, &'static str> {
    let query = query.trim();
    let (provider, query) = match query.split_once(':') {
        Some((p, q)) if p.eq_ignore_ascii_case("claude") => (Some(ProviderKind::Claude), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("codex") => (Some(ProviderKind::Codex), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("antigravity") || p.eq_ignore_ascii_case("agy") => {
            (Some(ProviderKind::Antigravity), q.trim())
        }
        _ => (None, query),
    };
    if query.is_empty() {
        return Err("계정 이메일, 라벨 또는 ID를 입력하세요");
    }
    let accounts = accounts.iter().filter(|a| provider.is_none_or(|p| p == a.provider));
    if let Some(exact) = accounts.clone().find(|a| a.id == query) {
        return exact.is_switchable().then_some(exact).ok_or("전환할 수 없는 계정입니다");
    }
    let query = query.to_lowercase();
    let eligible = accounts.filter(|acc| acc.is_switchable());
    let mut exact = eligible.clone()
        .filter(|a| {
            a.label.to_lowercase() == query || a.email.as_ref().is_some_and(|e| e.to_lowercase() == query)
        })
        .peekable();
    if exact.peek().is_some() {
        return crate::unique_switch_match(exact);
    }
    crate::unique_switch_match(eligible.filter(|a| {
        [&a.id, &a.label]
            .into_iter()
            .chain(a.email.iter())
            .any(|s| s.to_lowercase().contains(&query))
    }))
}

#[derive(serde::Deserialize)]
struct SwitchResult {
    ok: bool,
    activated_label: String,
    daemon_note: Option<String>,
}

enum SwitchError {
    Unreachable,
    Failed(String),
}

impl std::fmt::Display for SwitchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => formatter.write_str("로컬 데몬에 연결할 수 없습니다. nocap 앱을 실행한 후 다시 시도하세요."),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

fn daemon_unreachable(error: &reqwest::Error) -> bool {
    error.is_connect() && !error.is_timeout()
}

impl From<reqwest::Error> for SwitchError {
    fn from(error: reqwest::Error) -> Self {
        if daemon_unreachable(&error) {
            Self::Unreachable
        } else {
            Self::Failed(error.to_string())
        }
    }
}

fn switch_url(provider: ProviderKind, id: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(SERVER_URL).expect("valid local daemon URL");
    url.path_segments_mut().expect("HTTP URL").extend([
        "api",
        "accounts",
        id,
        &format!("activate-{}", provider.as_str()),
    ]);
    url.set_query(Some("lang=ko"));
    url
}

async fn request_switch(
    http: &reqwest::Client,
    provider: ProviderKind,
    id: &str,
) -> Result<SwitchResult, SwitchError> {
    let response = http
        .post(switch_url(provider, id))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    decode_switch_response(response).await
}

async fn decode_switch_response(response: reqwest::Response) -> Result<SwitchResult, SwitchError> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let json = serde_json::from_str::<Value>(&body).ok();
        let detail = json
            .as_ref()
            .and_then(|v| v["error"].as_str())
            .unwrap_or(body.trim());
        return Err(SwitchError::Failed(format!("HTTP {status} {detail}")));
    }
    let result: SwitchResult = response
        .json()
        .await
        .map_err(|e| SwitchError::Failed(e.to_string()))?;
    if !result.ok {
        return Err(SwitchError::Failed(
            "데몬이 계정 전환을 확인하지 못했습니다".into(),
        ));
    }
    Ok(result)
}

pub async fn run_switch_cli(query: Option<&str>) {
    if let Err(error) = switch_cli(query).await {
        eprintln!("❌ nocap switch: {error}");
        std::process::exit(1);
    }
}

async fn switch_cli(query: Option<&str>) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Accounts {
        accounts: Vec<SwitchAccount>,
    }
    let http = providers::build_http_client();
    let dash: Accounts = http
        .get(format!("{SERVER_URL}/api/dashboard?lang=ko"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| SwitchError::from(e).to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(query) = query {
        let target = find_switch_account(&dash.accounts, query)?;
        let result = request_switch(&http, target.provider, &target.id)
            .await
            .map_err(|e| e.to_string())?;
        println!(
            "✅ {} · {}",
            target.provider.display_name(),
            result.activated_label
        );
        if let Some(note) = result.daemon_note {
            println!("{note}");
        }
    } else {
        let mut accounts = dash.accounts.iter().filter(|acc| acc.is_switchable()).peekable();
        if accounts.peek().is_none() {
            println!("전환 가능한 Codex · Claude · Antigravity 계정이 없습니다.");
        }
        for acc in accounts {
            let mark = if acc.is_active_local { "✅" } else { "⚡" };
            let weekly = advisor::switch_weekly_percent(acc.provider, &acc.windows);
            println!(
                "{mark} {} · {} · {} · 주간 {weekly} · {}",
                acc.provider.display_name(),
                acc.label,
                acc.email.as_deref().unwrap_or("—"),
                acc.id
            );
        }
        println!("nocap switch [claude:|codex:|antigravity:|agy:]<email|label|id>");
    }
    Ok(())
}

async fn switch_for_run(http: &reqwest::Client, provider: ProviderKind, id: &str) -> Result<(), String> {
    match request_switch(http, provider, id).await {
        Ok(result) => {
            if let Some(note) = result.daemon_note {
                println!("{note}");
            }
            return Ok(());
        }
        Err(SwitchError::Unreachable) => {}
        Err(error) => return Err(error.to_string()),
    }

    // Independent offline CLI processes must snapshot the vault after taking this lock.
    #[cfg(unix)]
    let _offline_lock = {
        let directory = dirs::config_dir()
            .ok_or("설정 디렉터리를 찾을 수 없습니다")?
            .join("nocap");
        let lock = std::fs::File::open(directory).map_err(|e| e.to_string())?;
        lock.try_lock()
            .map_err(|e| format!("오프라인 전환 잠금 실패 ({e})"))?;
        lock
    };
    let store = Store::load();
    let snapshot = store.snapshot().await;
    let locks = Default::default();
    let (_, _, note) = match provider {
        ProviderKind::Claude => {
            let active = providers::claude::read_active_local_full_identity();
            if advisor::resolve_active_claude_account_id(&snapshot.accounts, &active).as_deref() == Some(id) {
                return Ok(());
            }
            crate::switch_claude_account(&store, http, &locks, id).await?
        }
        ProviderKind::Antigravity => {
            let email = providers::antigravity::refresh_active_local_email_cache().await;
            if advisor::resolve_active_antigravity_account_id(&snapshot.accounts, email.as_deref()).as_deref() == Some(id) {
                return Ok(());
            }
            crate::switch_antigravity_account(&store, http, &locks, id).await?
        }
        ProviderKind::Codex => return Err("Codex CLI 전환 경로를 확인하세요".into()),
    };
    if let Some(note) = note {
        println!("{note}");
    }
    Ok(())
}

fn run_needs_switch(accounts: &Value, provider: &str, id: &str) -> bool {
    let row = accounts.as_array().and_then(|rows| rows.iter().find(|row| {
        !id.is_empty() && row["id"].as_str() == Some(id) && row["provider"].as_str() == Some(provider)
    }));
    match row {
        Some(a) if a["enabled"] == true && a["has_credentials"] == true => a["is_active_local"] != true,
        _ => {
            eprintln!("⚠️ 자동 전환할 수 없어 현재 로그인으로 {provider} 클라이언트를 실행합니다.");
            false
        }
    }
}

/// Smart Cook-Order router (`nocap run [--task coding|writing|reasoning] [--dry-run] [prompt]`).
/// Switches to the recommended account before launching its native client.
pub async fn run_cli_smart_run(task: Option<String>, dry_run: bool, prompt: Option<String>) {
    let http = providers::build_http_client();
    let dash_val: Value = match http
        .get(format!("{SERVER_URL}/api/dashboard?lang=ko"))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Err(ref e) if daemon_unreachable(e) => {
            let store = Store::load();
            let persisted = store.snapshot().await;
            let dash = advisor::build_dashboard(&persisted, NewsSnapshot::default(), "ko");
            serde_json::to_value(dash).unwrap_or(Value::Null)
        }
        Ok(r) => {
            eprintln!("nocap: 대시보드 조회 실패 (HTTP {})", r.status());
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("nocap: 대시보드 조회 실패 ({e})");
            std::process::exit(1);
        }
    };

    let Some(recs) = dash_val.get("recommendations").and_then(Value::as_array) else {
        eprintln!("nocap: 연결된 계정이 없습니다. http://127.0.0.1:4747 에서 계정을 연결해 주세요.");
        std::process::exit(1);
    };

    let task_low = task.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let picked = match task_low.as_deref().filter(|s| !s.is_empty() && *s != "all") {
        Some(t) => recs
            .iter()
            .find(|r| {
                r.get("task_tags")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .any(|tag| tag.eq_ignore_ascii_case(t))
                    })
            })
            .or_else(|| recs.first()),
        None => recs.first(),
    };

    let Some(top) = picked else {
        eprintln!("nocap: 사용 가능한 계정이 없습니다.");
        std::process::exit(1);
    };

    let acc_id = top.get("account_id").and_then(Value::as_str).unwrap_or("");
    let provider = top.get("provider").and_then(Value::as_str).unwrap_or("");
    let provider_name = top.get("provider_name").and_then(Value::as_str).unwrap_or(provider);
    let label = top.get("label").and_then(Value::as_str).unwrap_or("");
    let tier = top.get("tier_label").and_then(Value::as_str).unwrap_or("");
    let score = top.get("score").and_then(Value::as_f64).unwrap_or(0.0).round() as i64;
    let headline = top.get("headline").and_then(Value::as_str).unwrap_or("");

    println!("🔥 nocap #1 선택: {provider_name} [{label} · {tier}] (점수 {score})");
    if !headline.is_empty() {
        println!("   이유: {headline}");
    }

    if dry_run {
        println!("   (dry-run) 실행 대상: {provider}");
        return;
    }

    let needs_switch = run_needs_switch(&dash_val["accounts"], provider, acc_id);
    match provider {
        "codex" => {
            // Ensure ~/.codex/auth.json points to this exact #1 Codex account
            if needs_switch {
                println!("⚡ Codex CLI 계정 자동 전환 중 → {label} ...");
                let switched_via_daemon = match http
                    .post(format!("{SERVER_URL}/api/accounts/{acc_id}/activate-codex?lang=ko"))
                    .timeout(std::time::Duration::from_secs(15))
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => true,
                    Ok(r) => {
                        let msg = r.text().await.unwrap_or_default();
                        eprintln!("⚠️ 데몬 전환 실패 (오프라인 전환 시도): {msg}");
                        false
                    }
                    Err(_) => false,
                };
                if !switched_via_daemon {
                    let store = Store::load();
                    let snap = store.snapshot().await;
                    if let Some(mut acc) = snap.accounts.into_iter().find(|a| a.id == acc_id) {
                        providers::sync_account(&http, &mut acc).await;
                        if let Err(e) = providers::codex::activate_local_account(&acc) {
                            eprintln!("❌ Codex 계정 전환 실패 (잘못된 계정 실행을 막기 위해 중단합니다): {e}");
                            std::process::exit(1);
                        }
                        let _ = providers::codex::restart_local_daemon().await;
                    } else {
                        eprintln!("❌ Codex 계정 '{acc_id}'를 로컬 저장소에서 찾지 못했습니다.");
                        std::process::exit(1);
                    }
                }
            }
            let mut cmd = std::process::Command::new("codex");
            if let Some(p) = prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.arg(p);
            }
            let status = cmd.status();
            if let Err(e) = status {
                eprintln!("codex 실행 실패: {e}");
                std::process::exit(1);
            }
        }
        "claude" => {
            if needs_switch {
                println!("⚡ Claude CLI 계정 자동 전환 중 → {label} ...");
                if let Err(error) = switch_for_run(&http, ProviderKind::Claude, acc_id).await {
                    eprintln!("❌ Claude 계정 전환 실패: {error}");
                    std::process::exit(1);
                }
            }
            let mut cmd = std::process::Command::new("claude");
            if let Some(p) = prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                cmd.arg(p);
            }
            let status = cmd.status();
            if let Err(e) = status {
                eprintln!("claude 실행 실패: {e}");
                std::process::exit(1);
            }
        }
        "antigravity" => {
            if needs_switch {
                println!("⚡ Antigravity 계정 자동 전환 중 → {label} ...");
                if let Err(error) = switch_for_run(&http, ProviderKind::Antigravity, acc_id).await {
                    eprintln!("❌ Antigravity 계정 전환 실패: {error}");
                    std::process::exit(1);
                }
            }
            if let Some(p) = prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Ok(mut pb) = std::process::Command::new("pbcopy")
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                {
                    if let Some(mut stdin) = pb.stdin.take() {
                        let _ = stdin.write_all(p.as_bytes());
                    }
                    let _ = pb.wait();
                }
                println!("📋 프롬프트를 클립보드에 복사했습니다 — Antigravity 앱에 Cmd+V로 붙여넣으세요.");
            }
            let _ = std::process::Command::new("open")
                .args(["-a", "Antigravity"])
                .status();
        }
        other => {
            eprintln!("지원하지 않는 프로바이더: {other}");
        }
    }
}

fn mcp_tools() -> Value {
    json!([
        {
            "name": "nocap_cook_order",
            "description": "Tell the user which AI subscription account (OpenAI Codex, Claude, Antigravity) to burn first based on expiring Banked Resets, weekly reset timing, real remaining tokens, and dollar value at risk. All expiry dates are shown in the user's local timezone.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "enum": ["all", "coding", "agent", "refactoring", "reasoning", "writing"],
                        "description": "Optional task type to filter the cook order."
                    },
                    "refresh": {
                        "type": "boolean",
                        "description": "Force-refresh live provider quotas before ranking."
                    }
                }
            }
        },
        {
            "name": "nocap_status",
            "description": "Get the full multi-account quota snapshot, Banked Reset effective expiry dates and subscription-end policies, 30-day local-timezone deadlines, and codex-reset.com global reset probability.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "refresh": {
                        "type": "boolean",
                        "description": "Force-refresh all connected accounts first."
                    }
                }
            }
        },
        {
            "name": "nocap_perks",
            "description": "List subscription perks, claim status, and regional availability.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "country": { "type": "string", "description": "Optional country code to preview." },
                    "lang": { "type": "string", "enum": ["ko", "en"] },
                    "json": { "type": "boolean", "default": false }
                }
            }
        },
        {
            "name": "nocap_refresh",
            "description": "Force-sync live quotas & reset radar across all connected Codex, Claude, and Antigravity accounts, then return the updated Cook Order.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

/// Optional built-in MCP JSON-RPC 2.0 server over stdio (`nocap --mcp`).
pub async fn run_mcp_stdio() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");

        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "nocap",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": mcp_tools()
                }
            }),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let tool_name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);

                let call_result = match tool_name {
                    "nocap_perks" => {
                        let input = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                        match serde_json::from_value::<PerksToolArgs>(input) {
                            Ok(input) => get_perks_output(
                                input.country.as_deref(),
                                input.json,
                                input.lang.as_deref().unwrap_or("en"),
                            ).await,
                            Err(_) => Err("Invalid nocap_perks arguments".into()),
                        }
                    }
                    "nocap_cook_order" => {
                        let task = args.get("task").and_then(|t| t.as_str());
                        let refresh = args.get("refresh").and_then(|r| r.as_bool()).unwrap_or(false);
                        let lang = args.get("lang").and_then(|l| l.as_str()).unwrap_or("en");
                        fetch_text_for_client(task, false, refresh, lang).await
                    }
                    "nocap_status" => {
                        let refresh = args.get("refresh").and_then(|r| r.as_bool()).unwrap_or(false);
                        let lang = args.get("lang").and_then(|l| l.as_str()).unwrap_or("en");
                        fetch_text_for_client(None, true, refresh, lang).await
                    }
                    "nocap_refresh" => {
                        let lang = args.get("lang").and_then(|l| l.as_str()).unwrap_or("en");
                        fetch_text_for_client(None, false, true, lang).await
                    }
                    other => Err(format!("Unknown tool: {other}")),
                };

                match call_result {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": err }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        if let Ok(serialized) = serde_json::to_string(&response) {
            let _ = writeln!(stdout, "{serialized}");
            let _ = stdout.flush();
        }
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    fn account(id: &str, label: &str, email: &str) -> SwitchAccount {
        SwitchAccount {
            id: id.into(),
            provider: ProviderKind::Claude,
            label: label.into(),
            email: Some(email.into()),
            enabled: true,
            has_credentials: true,
            is_active_local: false,
            windows: Vec::new(),
        }
    }

    #[test]
    fn switch_query_prioritizes_id_then_exact_fields_then_unique_substrings() {
        let accounts = [
            account("a123", "Work", "One@example.test"),
            account("a1234", "Work 2", "two@example.test"),
        ];
        for q in ["a123", "wOrK", " Work ", "ONE@EXAMPLE.TEST"] {
            assert_eq!(find_switch_account(&accounts, q).unwrap().id, "a123");
        }
        assert_eq!(find_switch_account(&accounts, "o@Ex").unwrap().id, "a1234");
        for q in ["@example", "123", "missing", " "] {
            assert!(find_switch_account(&accounts, q).is_err());
        }
    }

    #[test]
    fn provider_qualifiers_disambiguate_shared_emails() {
        let email = "ai@example.com";
        let mut accounts = [account("a", "A", email), account("b", "B", email), account("c", "C", email)];
        accounts[1].provider = ProviderKind::Codex;
        accounts[2].provider = ProviderKind::Antigravity;
        assert!(find_switch_account(&accounts, email).is_err());
        for (prefix, id) in [("claude", "a"), ("CODEX", "b"), ("agy", "c"), ("AntiGravity", "c")] {
            assert_eq!(find_switch_account(&accounts, &format!("{prefix}:{email}")).unwrap().id, id);
        }
        assert!(find_switch_account(&accounts, "claude:b").is_err());
        assert!(find_switch_account(&accounts, "agy: ").is_err());
    }

    #[test]
    fn run_switches_only_to_an_enabled_credentialed_inactive_row() {
        let mut rows = json!([{"id": "a", "provider": "claude", "enabled": true, "has_credentials": true}]);
        assert!(run_needs_switch(&rows, "claude", "a"));
        assert!(!run_needs_switch(&rows, "claude", "missing"));
        for (field, value) in [("enabled", false), ("has_credentials", false), ("is_active_local", true)] {
            rows[0][field] = json!(value);
            assert!(!run_needs_switch(&rows, "claude", "a"));
            rows[0][field] = json!(!value);
        }
    }

    #[test]
    fn switch_query_refuses_duplicate_emails_and_labels() {
        let accounts = [account("a", "Work", "a@x"), account("b", "WORK", "A@x")];
        for q in ["Work", "a@x"] {
            assert!(find_switch_account(&accounts, q).err().unwrap().contains("여러"));
        }
    }

    #[test]
    fn antigravity_switch_query_resolves_eligible_accounts_and_routes_the_full_id() {
        let mut agy = account("agy/work", "Work", "agy@example.test");
        agy.provider = ProviderKind::Antigravity;
        let mut local = account("agy", "Work", "agy@example.test");
        local.provider = ProviderKind::Antigravity;
        local.has_credentials = false;
        let accounts = [local, agy];
        assert!(find_switch_account(&accounts, "agy").is_err());
        let target = find_switch_account(&accounts, "AGY@example.test").unwrap();
        assert_eq!(switch_url(target.provider, &target.id).path(), "/api/accounts/agy%2Fwork/activate-antigravity");
    }

    #[tokio::test]
    async fn failed_activation_responses_never_authorize_an_offline_retry() {
        for (status, body) in [
            (400, r#"{"error":"denied"}"#),
            (503, "unavailable"),
            (200, "invalid"),
        ] {
            let response = axum::http::Response::builder().status(status).body(body).unwrap();
            assert!(matches!(
                decode_switch_response(response.into()).await,
                Err(SwitchError::Failed(_))
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perks_tool_lists_optional_typed_arguments() {
        let tools = mcp_tools();
        let schema = &tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "nocap_perks")
            .unwrap()["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert!(schema.get("required").is_none());
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["country"]["type"], "string");
        assert_eq!(schema["properties"]["lang"]["enum"], json!(["ko", "en"]));
        assert_eq!(schema["properties"]["json"]["type"], "boolean");
        let defaults: PerksToolArgs = serde_json::from_value(json!({})).unwrap();
        assert!(defaults.country.is_none() && defaults.lang.is_none() && !defaults.json);
        for invalid in [
            json!({"json": "true"}),
            json!({"country": 1}),
            json!({"extra": true}),
        ] {
            assert!(serde_json::from_value::<PerksToolArgs>(invalid).is_err());
        }
    }

    #[test]
    fn perks_cli_validates_country_language_and_flags() {
        let parse = |s: &str| {
            let args: Vec<_> = s.split_whitespace().map(str::to_owned).collect();
            crate::parse_perks_args(&args).map(|(code, json, lang)| (code, json, lang.to_owned()))
        };
        assert_eq!(
            parse("--lang ko --country gb --json"),
            Ok((Some("UK"), true, "ko".into()))
        );
        for invalid in [
            "--country",
            "--country zz",
            "--country --json",
            "--lang",
            "--lang jp",
            "--extra",
            "KR",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn perks_reports_preserve_claims_and_localize_without_account_labels_or_emails() {
        let account = serde_json::from_value(json!({
            "id": "fixture-id", "provider": "antigravity", "source": "manual", "enabled": true,
            "plan": "Pro", "label": "private fixture", "email": "fixture@example.invalid",
            "claimed_perks": ["google_api_credits"]
        })).unwrap();
        let mut snapshot = PersistedStore {
            default_country: Some("KR".into()),
            accounts: vec![account],
            ..Default::default()
        };
        let report = PerksReport::resolve(&snapshot, Some("US"), "en");
        let data = json!(&report);
        assert_eq!(data["default_country"], "KR");
        assert_eq!(data["resolved_default_country"], "KR");
        assert_eq!(data["accounts"][0]["account_id"], "fixture-id");
        assert_eq!(data["accounts"][0]["perks"]["effective_country"], "US");
        assert_eq!(data["accounts"][0]["perks"]["country_source"], "override");
        let en = report.text(&snapshot, Some("US"), "en");
        assert!(en.contains("Region US") && en.contains("[Available] Google API credits"));
        snapshot.accounts[0].claimed_perks.clear();
        let ko = PerksReport::resolve(&snapshot, None, "ko").text(&snapshot, None, "ko");
        assert!(ko.contains("지역 KR") && ko.contains("미신청 API 크레딧"));
        for output in [en, ko, data.to_string()] {
            assert!(!output.contains("private fixture") && !output.contains("fixture@example.invalid"));
        }
    }

    #[test]
    fn cli_and_mcp_perks_json_anonymizes_email_derived_account_ids() {
        let mut snapshot = PersistedStore::default();
        snapshot.default_country = Some("KR".into());
        snapshot.accounts.push(AccountRecord {
            id: "antigravity-local-jane-doe-fixture-invalid".into(),
            provider: ProviderKind::Antigravity,
            source: AccountSource::LocalAuto,
            label: "Jane Doe".into(),
            email: Some("jane.doe@fixture.invalid".into()),
            plan: Some("Google AI Ultra (30 TB)".into()),
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: vec![],
        });
        let mut report = PerksReport::resolve(&snapshot, None, "ko");
        anonymize_perks_report_ids(&mut report);
        let serialized = serde_json::to_string(&report).unwrap();
        assert_eq!(report.accounts[0].account_id, "google_ultra_20x-1");
        assert!(!serialized.contains("jane"));
        assert!(!serialized.contains("fixture"));
        assert!(!serialized.contains("Jane Doe"));
    }

    fn timestamp(day: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2035, 1, day, 12, 0, 0).unwrap()
    }

    fn dashboard(provider: ProviderKind) -> DashboardResponse {
        let cutoff = provider == ProviderKind::Claude;
        let days = if cutoff { 2 } else { 10 };
        let id = provider.as_str();
        let banked = BankedResetCredit {
            id: "grant".into(),
            label: "Banked A".into(),
            expires_at: Some(timestamp(25)),
            source: "manual".into(),
            grant_id: None,
            usable_now: None,
            use_requires_limit: None,
            effective_expires_at: cutoff.then(|| timestamp(3)),
            cutoff_by_subscription: Some(cutoff),
            survival_policy: Some(if cutoff { "forfeited_on_cancel" } else { "survives_on_resubscribe" }.into()),
            clears: vec![],
        };
        let account = PublicAccount {
            id: id.into(),
            provider,
            provider_name: provider.display_name().into(),
            source: AccountSource::Manual,
            label: "Fixture".into(),
            email: None,
            external_account_id: None,
            plan: None,
            native_app_note: String::new(),
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo {
                auto_renew: false,
                manual_promo_credits_usd: cutoff.then_some(2.0),
                ..BillingInfo::default()
            },
            next_renewal_iso: None,
            renewal_days_left: Some(days),
            banked_resets: vec![banked],
            earliest_banked_expiry_hours: None,
            windows: vec![],
            session_5h_mode: None,
            extra_credits_balance: (!cutoff).then_some(5.0),
            token_estimate: TokenEstimate {
                tier_label: "Plan".into(),
                effective_monthly_usd: 0.0,
                price_inferred: false,
                weekly_capacity_tokens: 0,
                remaining_weekly_tokens: None,
                banked_reset_tokens: 0,
                total_available_tokens: None,
                remaining_weekly_value_usd: None,
                banked_reset_value_usd: 0.0,
                total_available_value_usd: None,
                expiring_banked_7d_count: 0,
                expiring_banked_7d_tokens: 0,
                expiring_banked_7d_value_usd: 0.0,
                daily_burn_target_usd: None,
                actual_7d_tokens: None,
                estimation_source: String::new(),
                burn_pace: None,
                burn_plan: None,
            },
            perks: AccountPerksSummary::default(),
            api_credit_vault: None,
            last_synced_at: None,
            last_error: None,
            has_credentials: false,
            is_active_local: false,
            is_active_api_credit: false,
            enabled: true,
            burn_score: 0.0,
            burn_reasons: vec![],
        };
        let rec = BurnRecommendation {
            rank: 1,
            account_id: id.into(),
            provider,
            provider_name: account.provider_name.clone(),
            label: account.label.clone(),
            email: None,
            tier_label: account.token_estimate.tier_label.clone(),
            native_app_note: String::new(),
            task_tags: vec![],
            score: 0.0,
            urgency: String::new(),
            headline: String::new(),
            action_tip: String::new(),
            reasons: vec![],
            session_remaining: None,
            session_5h_mode: None,
            weekly_remaining: Some(50.0),
            remaining_weekly_tokens: None,
            total_available_tokens: None,
            remaining_weekly_value_usd: None,
            total_available_value_usd: None,
            banked_count: 1,
            earliest_banked_expiry_hours: None,
            renewal_days_left: Some(days),
            auto_renew: false,
            subscription_cutoff_risk: cutoff,
            surviving_banked_count: if cutoff { 0 } else { 1 },
        };
        DashboardResponse {
            generated_at: timestamp(1),
            summary: DashboardSummary {
                total_accounts: 1,
                total_banked_resets: 1,
                expiring_banked_resets_72h: usize::from(cutoff),
                expiring_banked_resets_7d: usize::from(cutoff),
                upcoming_renewals_7d: 0,
                ending_subscriptions_7d: usize::from(cutoff),
                ending_subscriptions_14d: 1,
                total_remaining_tokens: 0,
                total_banked_tokens: 0,
                total_available_tokens: 0,
                total_remaining_weekly_value_usd: 0.0,
                total_available_value_usd: 0.0,
                monthly_cost_krw: 0.0,
                monthly_cost_usd: 0.0,
            },
            recommendations: vec![rec],
            timeline: vec![TimelineEvent {
                id: "end".into(),
                kind: "subscription_end".into(),
                at: timestamp(1 + days as u32),
                days_from_now: days as f64,
                provider: Some(provider),
                account_id: Some(id.into()),
                account_label: account.label.clone(),
                title: "End".into(),
                detail: "Policy".into(),
                urgent: cutoff,
                nominal_at: None,
                value_usd: None,
                tokens: None,
                remaining_percent: None,
                policy_tag: Some(if cutoff { "forfeit_on_cancel" } else { "survives_on_resubscribe" }.into()),
                policy_note: None,
            }],
            accounts: vec![account],
            news: NewsSnapshot::default(),
            promo_events: vec![],
            notifications: NotificationSettings::default(),
            auto_start_5h: AutoStart5hSettings::default(),
            auto_redeem_banked: AutoRedeemBankedSettings::default(),
            keep_awake_for_banked_redeem: false,
            auto_failover_codex: false,
            menu_bar_mode: String::new(),
            sync_interval_mins: 5,
            service_status: vec![],
            default_country: None,
            resolved_default_country: "OTHER".into(),
            active_api_accounts: std::collections::HashMap::new(),
            api_credit_summaries: vec![],
        }
    }

    #[test]
    fn status_bars_use_aggregate_weekly_and_omit_scoped_only_accounts() {
        let mut dash = dashboard(ProviderKind::Claude);
        dash.recommendations.clear();
        dash.accounts[0].windows = serde_json::from_value(json!([
            {"id": "seven_day_overage_included", "label": "Fable Weekly", "remaining_percent": 0.0, "window_seconds": 604800},
            {"id": "seven_day", "label": "Weekly (7d)", "remaining_percent": 96.0, "window_seconds": 604800}
        ])).unwrap();
        let assert_bar = |dash: &DashboardResponse, expected: &str| {
            assert_eq!(format_status_bar_text(dash, None), expected);
            assert_eq!(format_online_status_bar(&json!(dash), None).as_deref(), Some(expected));
        };
        assert_bar(&dash, "[CLD 96%]");
        dash.accounts[0].windows.truncate(1);
        dash.accounts[0].windows[0].label = "Weekly (7d)".into();
        assert_bar(&dash, "[nocap: no accounts]");
    }

    #[test]
    fn online_status_bar_falls_back_from_null_weekly_to_session_remaining() {
        let mut dash = dashboard(ProviderKind::Codex);
        dash.recommendations[0].weekly_remaining = None;
        dash.recommendations[0].session_remaining = Some(37.0);
        let value = json!(dash);
        assert!(value["recommendations"][0]["weekly_remaining"].is_null());
        assert_eq!(format_online_status_bar(&value, None).as_deref(), Some("[#1 CDX 37%]"));
        assert_eq!(format_status_bar_text(&dash, None), "[#1 CDX 37%]");
    }

    #[test]
    fn ultra_status_and_cook_show_weekly_only_in_both_languages() {
        let mut dash = dashboard(ProviderKind::Claude);
        dash.accounts[0].token_estimate.tier_label = "Ultra · $200".into();
        dash.accounts[0].session_5h_mode = Some(Session5hMode::WeeklyOnly);
        dash.recommendations[0].session_5h_mode = Some(Session5hMode::WeeklyOnly);
        for (lang, tag, reason) in [
            ("en", "No 5h cap", "No 5h limit · weekly cap only"),
            ("ko", "5h 제한 없음", "5h 제한 없음 · 주간 한도만 적용"),
        ] {
            let status = format_full_status_text(&dash, lang);
            assert!(status.lines().any(|line| line.starts_with("• Fixture") && line.contains("Ultra · $200") && line.contains(tag)));
            assert!(format_cook_order_text(&dash, None, lang).contains(reason));
        }
    }

    #[test]
    fn empty_cook_order_distinguishes_task_filter_from_unavailable_quota() {
        let mut dash = dashboard(ProviderKind::Claude);
        assert!(format_cook_order_text(&dash, Some("writing"), "ko").contains("‘writing’ 작업에 맞는"));
        dash.recommendations.clear();
        let empty = format_cook_order_text(&dash, None, "ko");
        assert!(empty.contains("즉시 사용 가능한 계정이 없습니다"));
        assert!(!empty.contains("5h"));
    }

    #[test]
    fn claude_cutoff_shows_effective_and_nominal_expiry() {
        let mut dash = dashboard(ProviderKind::Claude);
        // Nominal order and effective order differ.
        let mut other = dash.accounts[0].banked_resets[0].clone();
        other.label = "Banked B".into();
        other.expires_at = Some(timestamp(15));
        other.effective_expires_at = None;
        other.cutoff_by_subscription = None;
        dash.accounts[0].banked_resets.insert(0, other);

        for (lang, end, cutoff, nominal, credit, deadline) in [
            ("en", "[Ends D-2]", "forfeited at sub end", "nominal expiry", "prepaid/promo credits", "[forfeited at sub end]"),
            ("ko", "[구독 종료 D-2]", "구독 종료로 강제 소멸", "원래 만료", "선불/프로모션 크레딧", "[종료 시 소멸]"),
        ] {
            let ko = lang == "ko";
            let exp = fmt_local_time(timestamp(3), ko);
            let original = fmt_local_time(timestamp(25), ko);
            let suffix = format!("({exp}) [{cutoff} · {nominal} {original}]");
            let cook = format_cook_order_text(&dash, None, lang);
            assert!(cook.lines().any(|l| l.contains("#1") && l.contains(end)));
            assert!(cook.lines().any(|l| l.contains("Banked A") && l.ends_with(&suffix)));

            let full = format_full_status_text(&dash, lang);
            assert!(full.lines().any(|l| l.starts_with("• Fixture") && l.contains(end)));
            assert!(full.lines().any(|l| l.contains("- Banked A:") && l.ends_with(&suffix)));
            assert!(full.contains(credit));
            let date = fmt_local_date(timestamp(3), ko);
            assert!(full.contains(&format!("End ({date}) · Policy {deadline}")));
        }
        assert_eq!(format_status_bar_text(&dash, None), "[#1 CLD 50%!]");
    }

    #[test]
    fn codex_survival_preserves_nominal_expiry() {
        let dash = dashboard(ProviderKind::Codex);
        for (lang, ending, end, count, policy, credit, heading) in [
            ("en", "1 ending soon", "[Ends D-10]", "(1 banked survive resubscribe)", "[survives on resubscribe]", "Extra credits may be frozen", "Upcoming 30d Deadlines"),
            ("ko", "구독 종료 임박 1건", "[구독 종료 D-10]", "(리셋권 1장 재구독 시 유지)", "[재구독 시 유지]", "추가 크레딧은 종료 시 동결", "임박한 30일 마감"),
        ] {
            let cook = format_cook_order_text(&dash, None, lang);
            let exp = fmt_local_time(timestamp(25), lang == "ko");
            let suffix = format!("({exp}) {policy}");
            assert!(cook.contains(ending));
            assert!(cook.lines().any(|l| l.contains("#1") && l.contains(end)));
            assert!(cook.contains(count));
            assert!(cook.lines().any(|l| l.contains("Banked A") && l.ends_with(&suffix)));

            let full = format_full_status_text(&dash, lang);
            assert!(full.lines().any(|l| l.starts_with("• Fixture") && l.contains(end)));
            assert!(full.lines().any(|l| l.contains("- Banked A:") && l.ends_with(&suffix)));
            assert!(full.contains(credit));
            assert!(full.contains(heading));
            assert!(full.lines().last().unwrap().ends_with(policy));
        }
        assert_eq!(format_status_bar_text(&dash, None), "[#1 CDX 50%]");
    }
}
