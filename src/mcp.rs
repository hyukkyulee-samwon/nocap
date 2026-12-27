#[path = "bots_client.rs"]
pub mod bots_client;
#[allow(unused_imports)]
pub use bots_client::run_cli_bots;
use bots_client::loopback_http;

use crate::{PerksReport, advisor, models::*, news, perks, providers, store::Store};
use crate::routing::{self, ExecutionPlan, RoutingQuery};
use chrono::{DateTime, Datelike, Local, Utc, Weekday};
use serde_json::{Value, json};
use std::{fmt::Write as _, sync::OnceLock, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// The local daemon's base URL, honoring `NOCAP_PORT`.
fn server_url() -> &'static str {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| format!("http://127.0.0.1:{}", crate::server_port()))
}

/// Provider and feed requests, which respect the user's proxy. Daemon requests use `loopback_http`.
fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(providers::build_http_client)
}

fn pick<'a>(ko: bool, k: &'a str, e: &'a str) -> &'a str { if ko { k } else { e } }
fn die(msg: impl std::fmt::Display) -> ! { cli_eprintln!("{msg}"); std::process::exit(1); }
fn task_query(task: Option<&str>) -> RoutingQuery {
    RoutingQuery { task: task.map(str::to_owned), ..Default::default() }
}

#[allow(dead_code, reason = "Host Telegram dispatch entry point")]
pub fn select_cook_for_telegram(dash: &DashboardResponse, task: Option<&str>) -> ExecutionPlan {
    routing::plan_execution(dash, &task_query(task))
}

pub fn routing_text(text: &str, ko: bool) -> &str {
    if !ko { return text; }
    match text {
        "Protected capacity" => "보호 용량",
        "Quota exhausted. A Banked Reset is required." => "한도 소진 · 리셋권 필요",
        "Quota exhausted" => "한도 소진",
        "Quota unknown" => "한도 확인 불가",
        "Redeem Banked Reset" => "리셋권 사용",
        "No eligible account matches the requested task, provider and model." => "요청한 작업, 서비스, 모델에 맞는 계정이 없습니다.",
        "low" => "낮음",
        "medium" => "보통",
        "high" => "높음",
        "unknown" => "알 수 없음",
        "Insufficient usage history or quota data." => "사용 기록이나 한도 정보가 부족합니다.",
        "Launch is currently blocked." => "현재 실행할 수 없습니다.",
        _ => text,
    }
}

fn format_preflight(plan: &ExecutionPlan, ko: bool) -> String {
    let mut out = String::new();
    if plan.fallback_used {
        let _ = writeln!(out, "{}", pick(ko, "작업에 맞는 계정이 없어 대체 계정을 선택했습니다.", "No task match. Using the requested fallback."));
    }
    if let Some(pool) = &plan.model_pool {
        let _ = writeln!(out, "{} · {pool}", pick(ko, "모델 한도", "Model pool"));
    }
    if let Some(block) = &plan.blocking_reason {
        let _ = writeln!(out, "{} · {}", pick(ko, "실행 보류", "Blocked"), routing_text(plan.required_action.as_deref().unwrap_or(block), ko));
    }
    if let Some(alt) = &plan.alternative {
        let _ = writeln!(out, "{} · {} [{}]", pick(ko, "즉시 사용 가능", "Ready alternative"), alt.label, alt.provider_name);
    }
    if let Some(p) = &plan.capacity_prediction {
        if ko {
            let _ = write!(out, "중단 위험 · {}분 · {} (신뢰도 {}) · ", p.duration_mins,
                routing_text(&p.interruption_risk, ko), routing_text(&p.confidence, ko));
            let (base, session) = p.detail.strip_suffix(" 5h capacity is estimated.")
                .map_or((p.detail.as_str(), ""), |s| (s, " 5시간 한도는 추정치입니다."));
            let (base, refill) = base.strip_suffix(" Includes a scheduled refill.")
                .map_or((base, ""), |s| (s, " 예정된 한도 충전을 반영했습니다."));
            if let Some(burn) = p.estimated_burn_pct && base == format!("Estimated weekly burn {burn:.1}% in {} min.", p.duration_mins) {
                let _ = writeln!(out, "주간 한도 예상 소진율 {burn:.1}% ({}분 기준).{refill}{session}", p.duration_mins);
            } else {
                let _ = writeln!(out, "{}", routing_text(&p.detail, ko));
            }
        } else {
            let _ = writeln!(out, "Interruption risk · {} min · {} ({} confidence) · {}", p.duration_mins, p.interruption_risk, p.confidence, p.detail);
        }
    }
    out
}

fn fmt_tok_val(tok: Option<u64>, val: Option<f64>, parens: bool) -> String {
    let t = tok.map(|n| format!("~{} tok", fmt_tokens(n))).unwrap_or_else(|| "—".into());
    match val.filter(|v| *v > 0.0) {
        Some(v) if parens => format!("{t} (≈ ${v:.0})"),
        Some(v) => format!("{t} ≈ ${v:.0}"),
        None => t,
    }
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 { format!("{:.1}B", n as f64 / 1e9) } else if n >= 1_000_000 { format!("{:.0}M", n as f64 / 1e6) }
    else if n >= 1_000 { format!("{:.0}K", n as f64 / 1e3) } else { format!("{n}") }
}
fn ko_weekday(wd: Weekday) -> &'static str {
    match wd { Weekday::Mon => "월", Weekday::Tue => "화", Weekday::Wed => "수", Weekday::Thu => "목", Weekday::Fri => "금", Weekday::Sat => "토", Weekday::Sun => "일" }
}
fn fmt_local_time(dt: DateTime<Utc>, ko: bool) -> String {
    let local = dt.with_timezone(&Local);
    let tz = advisor::local_tz_short_for_offset(local.offset().local_minus_utc());
    if ko { format!("{}. {}. ({}) {} {tz}", local.month(), local.day(), ko_weekday(local.weekday()), local.format("%H:%M")) }
    else { format!("{} {tz}", local.format("%a, %b %d, %H:%M")) }
}
fn fmt_date(date: chrono::NaiveDate, ko: bool) -> String {
    if ko { format!("{}. {}. ({})", date.month(), date.day(), ko_weekday(date.weekday())) } else { date.format("%a, %b %d").to_string() }
}
fn fmt_countdown(dt: DateTime<Utc>, ko: bool) -> String {
    let mins = (dt - Utc::now()).num_minutes();
    if mins <= 0 { return pick(ko, "초기화 중", "resetting").into(); }
    let (d, h, m) = (mins / 1440, (mins % 1440) / 60, mins % 60);
    match (ko, d > 0, h > 0) {
        (true, true, _) => format!("{d}일 {h}시간"), (true, false, true) => format!("{h}시간 {m}분"), (true, false, false) => format!("{m}분"),
        (false, true, _) => format!("{d}d {h}h"), (false, false, true) => format!("{h}h {m}m"), (false, false, false) => format!("{m}m"),
    }
}
fn subscription_end_tag(auto_renew: bool, days: Option<i64>, ko: bool) -> String {
    let (false, Some(d)) = (auto_renew, days) else { return String::new() };
    if d < 0 {
        let ago = d.unsigned_abs();
        if ko { format!(" [구독 종료됨 · {ago}일 지남]") } else { format!(" [Ended {ago}d ago]") }
    } else if d == 0 {
        pick(ko, " [오늘 구독 종료]", " [Ends today]").into()
    } else if ko { format!(" [구독 종료 D-{d}]") } else { format!(" [Ends D-{d}]") }
}
fn banked_policy_tag(br: &BankedResetCredit, billing: &BillingInfo, ko: bool) -> String {
    if br.cutoff_by_subscription == Some(true) {
        let label = pick(ko, "구독 종료로 강제 소멸", "forfeited at sub end");
        return match br.expires_at {
            Some(at) => format!(" [{label} · {} {}]", pick(ko, "원래 만료", "nominal expiry"), fmt_local_time(at, ko)),
            None => format!(" [{label}]"),
        };
    }
    if !billing.auto_renew && br.survival_policy.as_deref() == Some("survives_on_resubscribe") {
        return pick(ko, " [재구독 시 유지]", " [survives on resubscribe]").into();
    }
    String::new()
}

fn sign_in_warning(acc: &PublicAccount, ko: bool) -> Option<String> {
    if !acc.last_error.as_deref().is_some_and(login_rejected) { return None; }
    let age = acc.last_synced_at.map(|dt| {
        let tm = fmt_local_time(dt, ko);
        if ko { format!(" · {tm} 기준 수치") } else { format!(" · numbers from {tm}") }
    }).unwrap_or_default();
    Some(if ko { format!("로그인 만료{age} · nocap에서 다시 연결하세요") }
        else { format!("Sign-in expired{age} · reconnect it in nocap") })
}

pub fn format_cook_order_text(dash: &DashboardResponse, task: Option<&str>, lang: &str) -> String {
    format_cook_order(dash, &task_query(task), lang)
}

fn format_cook_order(dash: &DashboardResponse, query: &RoutingQuery, lang: &str) -> String {
    let ko = lang.eq_ignore_ascii_case("ko");
    let tz = advisor::local_tz_short();
    let task_clean = query.task_filter();
    let plan = routing::plan_execution(dash, query);
    if plan.selected.is_none() {
        if dash.accounts.is_empty() {
            let base = server_url();
            return if ko { format!("연결된 계정이 없습니다. {base} 에서 로컬 감지 또는 계정을 추가해 주세요.") }
                else { format!("No connected accounts found in nocap. Run local discovery or add an account at {base}.") };
        }
        if let Some(model) = query.model.as_deref() {
            return if ko { format!("‘{model}’ 모델에 맞는 사용 가능한 계정이 없습니다.") }
                else { format!("No eligible account matches model ‘{model}’ and the requested filters.") };
        }
        if let Some(t) = task_clean {
            return if ko { format!("‘{t}’ 작업에 맞는 사용 가능한 계정이 없습니다.") }
                else { format!("No available accounts match the task ‘{t}’.") };
        }
        return pick(ko,
            "현재 즉시 사용 가능한 계정이 없습니다. `nocap status`로 계정별 한도와 리셋 시각을 확인하세요.",
            "No accounts are available immediately. Run `nocap status` to check account quotas and reset times.",
        ).into();
    }

    let mut out = String::with_capacity(1024);
    let header_task = task_clean
        .map(|t| if ko { format!(" (작업: {t})") } else { format!(" (task: {t})") })
        .unwrap_or_default();
    let s = &dash.summary;
    let spend = match (s.monthly_cost_usd > 0.0, s.monthly_cost_krw > 0.0) {
        (true, true) => format!("${:.0} + ₩{:.0}", s.monthly_cost_usd, s.monthly_cost_krw),
        (false, true) => format!("₩{:.0}", s.monthly_cost_krw),
        _ => format!("${:.0}", s.monthly_cost_usd),
    };
    let ending = match s.ending_subscriptions_14d.max(s.ending_subscriptions_7d) {
        0 => String::new(),
        n if ko => format!(" · 구독 종료 임박 {n}건"),
        n => format!(" · {n} ending soon"),
    };
    if ko {
        let _ = writeln!(out, "nocap 소진 우선순위{header_task} · 시간대: {tz}\n전체 잔여: ~{} tok (≈ ${:.0}) · Banked Reset {}개 (7일 내 만료 {}개){ending} · 월 {spend}\n",
            fmt_tokens(s.total_available_tokens), s.total_available_value_usd, s.total_banked_resets, s.expiring_banked_resets_7d);
    } else {
        let _ = writeln!(out, "nocap Cook Order{header_task} · Local TZ: {tz}\nPortfolio: ~{} tok available (≈ ${:.0}) · {} Banked Resets ({} expiring <7d){ending} · {spend}/mo\n",
            fmt_tokens(s.total_available_tokens), s.total_available_value_usd, s.total_banked_resets, s.expiring_banked_resets_7d);
    }

    out.push_str(&format_preflight(&plan, ko));
    let recs = plan.selected.iter().cloned().chain(routing::next_recommendations(dash, query, &plan));
    for (idx, rec) in recs.take(3).enumerate() {
        let rank_tag = match (ko, idx == 0) {
            (true, true) => "지금 먼저 소진 (#1)".into(), (true, false) => format!("다음 순위 (#{})", idx + 1),
            (false, true) => "COOK FIRST (#1)".into(), (false, false) => format!("NEXT (#{})", idx + 1),
        };
        let tv = fmt_tok_val(rec.total_available_tokens, rec.total_available_value_usd, true);
        let wk = rec.weekly_remaining.map(|w| if ko { format!(" · 주간 {w:.0}%") } else { format!(" · Wk {w:.0}%") }).unwrap_or_default();
        let mode = if rec.provider == ProviderKind::Claude && rec.session_5h_mode == Some(Session5hMode::WeeklyOnly) {
            format!(" · {}", advisor::claude_weekly_only_reason(ko))
        } else { String::new() };
        let end_tag = subscription_end_tag(rec.auto_renew, rec.renewal_days_left, ko);
        let mut br_str = if rec.banked_count > 0 {
            if ko { format!(" · 리셋권 {}개", rec.banked_count) }
            else { format!(" · {} {}", rec.banked_count, if rec.banked_count == 1 { "Banked Reset" } else { "Banked Resets" }) }
        } else { String::new() };
        if rec.surviving_banked_count > 0 {
            let n = rec.surviving_banked_count;
            let _ = if ko { write!(br_str, " (리셋권 {n}장 재구독 시 유지)") } else { write!(br_str, " ({n} banked survive resubscribe)") };
        }
        let _ = writeln!(out, "{rank_tag}: {} [{} · {}]{end_tag} — {} {:.0}\n  {}: {} · {tv}{wk}{br_str}{mode}",
            rec.label, rec.provider_name, rec.tier_label, pick(ko, "점수", "Score"), rec.score, pick(ko, "실행 앱", "Open in"), rec.native_app_note);
        let account = dash.accounts.iter().find(|a| a.id == rec.account_id);
        if let Some(line) = account.and_then(|a| sign_in_warning(a, ko)) { let _ = writeln!(out, "  {line}"); }
        if let Some(note) = &rec.policy_note { let _ = writeln!(out, "  {note}"); }
        if idx == 0 {
            let _ = writeln!(out, "  {}: {}\n  {}: {}", pick(ko, "이유", "Why"), rec.headline, pick(ko, "팁", "Tip"), rec.action_tip);
        }
        if let Some(acc) = account
            && let Some((exp, br)) = acc.banked_resets.iter()
                .filter_map(|br| br.effective_expires_at.or(br.expires_at).map(|at| (at, br)))
                .min_by_key(|(at, _)| *at)
        {
            let (pol, tm, cd) = (banked_policy_tag(br, &acc.billing, ko), fmt_local_time(exp, ko), fmt_countdown(exp, ko));
            let _ = if ko { writeln!(out, "  최단 만료: {} · {cd} 남음 ({tm}){pol}", br.label) }
                else { writeln!(out, "  Soonest expiry: {} in {cd} ({tm}){pol}", br.label) };
        }
        out.push('\n');
    }

    if let Some(fc) = &dash.news.codex_forecast && let (Some(p24), Some(p48)) = (fc.prob_24h, fc.prob_48h) {
        let _ = if ko { writeln!(out, "Codex 리셋 레이더 (codex-reset.com): 24시간 {p24}% · 48시간 {p48}%") }
            else { writeln!(out, "Codex Reset Radar (codex-reset.com): 24h {p24}% · 48h {p48}%") };
    }
    out.trim_end().to_owned()
}

pub fn format_full_status_text(dash: &DashboardResponse, lang: &str) -> String {
    let ko = lang.eq_ignore_ascii_case("ko");
    let tz = advisor::local_tz_short();
    let mut out = format_cook_order_text(dash, None, lang);
    let _ = if ko { writeln!(out, "\n\n--- 전체 계정 현황 (시간대: {tz}) ---") }
        else { writeln!(out, "\n\n--- All Accounts (Local TZ: {tz}) ---") };
    for acc in &dash.accounts {
        let tv = fmt_tok_val(acc.token_estimate.total_available_tokens, acc.token_estimate.total_available_value_usd, false);
        let mode = if acc.provider == ProviderKind::Claude && acc.session_5h_mode == Some(Session5hMode::WeeklyOnly) {
            pick(ko, " · 5h 제한 없음", " · No 5h cap")
        } else { "" };
        let end_tag = subscription_end_tag(acc.billing.auto_renew, acc.renewal_days_left, ko);
        let _ = writeln!(out, "\n• {} ({} · {}{mode}){end_tag} — {} {:.0} · {tv}",
            acc.label, acc.provider_name, acc.token_estimate.tier_label, pick(ko, "점수", "Score"), acc.burn_score);
        if let Some(line) = sign_in_warning(acc, ko) { let _ = writeln!(out, "    {line}"); }
        for w in &acc.windows {
            if let Some(dt) = w.resets_at.filter(|dt| *dt <= Utc::now()) {
                let due = pick(ko, "리셋 시각 지남 · 다음 동기화에서 확인", "reset due, new balance at the next sync");
                let _ = writeln!(out, "    - {}: {due} ({})", w.label, fmt_local_time(dt, ko));
                continue;
            }
            let pct = w.remaining_percent.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "—".into());
            let rst = w.resets_at.map(|dt| {
                let (cd, tm) = (fmt_countdown(dt, ko), fmt_local_time(dt, ko));
                // The countdown of the last minute is a word ("초기화 중" / "resetting") that fits neither sentence below.
                if (dt - Utc::now()).num_minutes() <= 0 { format!(" ({} · {tm})", pick(ko, "곧 초기화", "resets in under a minute")) }
                else if ko { format!(" ({cd} 후 초기화 · {tm})") } else { format!(" (resets in {cd} · {tm})") }
            }).unwrap_or_default();
            let _ = writeln!(out, "    - {}: {pct}{rst}", w.label);
        }
        for br in &acc.banked_resets {
            let exp = br.effective_expires_at.or(br.expires_at).map(|dt| {
                let (cd, tm) = (fmt_countdown(dt, ko), fmt_local_time(dt, ko));
                if ko { format!("{cd} 후 만료 ({tm})") } else { format!("expires in {cd} ({tm})") }
            }).unwrap_or_else(|| pick(ko, "만료 없음", "no expiry").into());
            let _ = writeln!(out, "    - {}: {exp}{}", br.label, banked_policy_tag(br, &acc.billing, ko));
        }
        if !acc.billing.auto_renew {
            let (extra, promo) = (acc.extra_credits_balance.is_some_and(|v| v > 0.0), acc.billing.manual_promo_credits_usd.is_some_and(|v| v > 0.0));
            let mut notes = Vec::new();
            if promo || (extra && acc.billing.extra_credits_is_prepaid) {
                notes.push(pick(ko, "선불/프로모션 크레딧은 종료 전 사용 권장", "Use prepaid/promo credits before subscription end"));
            }
            if extra && !acc.billing.extra_credits_is_prepaid {
                notes.push(pick(ko, "추가 크레딧은 종료 시 동결될 수 있음", "Extra credits may be frozen at subscription end"));
            }
            if !notes.is_empty() { let _ = writeln!(out, "    - {}", notes.join(" · ")); }
        }
    }

    let mut deadlines = dash.timeline.iter().filter(|ev| (0.0..=30.0).contains(&ev.days_from_now)).take(12).peekable();
    if deadlines.peek().is_some() {
        let _ = writeln!(out, "\n--- {} ({tz}) ---", pick(ko, "임박한 30일 마감", "Upcoming 30d Deadlines"));
        for ev in deadlines {
            let d = if ev.days_from_now < 1.0 { "D-0".into() } else { format!("D-{:.0}", ev.days_from_now.ceil()) };
            let when = match ev.kind.as_str() {
                // Renewals carry a calendar date at noon UTC, which is already tomorrow in UTC+12.
                "renewal" => fmt_date(ev.at.date_naive(), ko),
                "subscription_end" => fmt_date(ev.at.with_timezone(&Local).date_naive(), ko),
                _ => fmt_local_time(ev.at, ko),
            };
            let policy = match ev.policy_tag.as_deref() {
                Some("forfeit_on_cancel") => pick(ko, " [종료 시 소멸]", " [forfeited at sub end]"),
                Some("survives_on_resubscribe") => pick(ko, " [재구독 시 유지]", " [survives on resubscribe]"),
                Some("credits_locked") => pick(ko, " [크레딧 동결]", " [credits locked]"),
                Some("prepaid_at_risk") => pick(ko, " [선불 크레딧 소멸 위험]", " [prepaid credits at risk]"),
                _ => "",
            };
            let _ = writeln!(out, "• [{d}] {} — {} ({when}) · {}{policy}", ev.account_label, ev.title, ev.detail);
        }
    }
    out.trim_end().to_owned()
}

pub fn print_skill_guide() {
    cli_println!(
        r#"# nocap CLI Guide (v{})

Use `nocap` directly inside chat to tell the user which AI account (OpenAI Codex, Claude, Antigravity) to burn first — with all Banked Reset & quota expiry times automatically formatted in the user's local timezone.

## Commands
- `nocap cook [--lang ko|en]` — Instant #1–#3 Cook Order with remaining tokens, dollar value at risk, native app to open, and soonest local-TZ expiry.
- `nocap cook [--bar] [--task <task>] [--model <model>] [--duration <mins>] [--fallback]` — Check task fit, model quota, and interruption risk.
- `nocap run [--dry-run] [--task <task>] [--model <model>] [--duration <mins>] [--fallback]` — Preview or launch. Only --fallback relaxes task matching.
- `nocap sessions [--active] [--provider <name>] [--limit <1-50>] [--json]` — Recent session metadata only.
- `nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <txt>]] [--json] [--lang ko|en]` — Inspect Quota-Gated Bots, simulate Quota Gate admission, trigger runs, view redacted run logs, and resolve Needs You decisions.
- `nocap status [--lang ko|en]` — Full quota breakdown for every connected account + 30-day local-TZ deadline agenda + codex-reset.com odds.
- `nocap perks [--country CODE] [--json] [--lang ko|en]` — Show subscription benefits, claim status, and availability in the selected country.
- `nocap refresh [--lang ko|en]` — Force-sync live provider quotas & feeds, then print the updated Cook Order.
- `nocap open` — Open the visual dashboard ({}).

## Response Style
- Lead with **#1 COOK FIRST**: account name, plan tier, which native app to open, remaining tokens/value, and soonest local-TZ expiry.
- Mention #2 and #3 in one short line each.
- Never read or expose `~/Library/Application Support/nocap/store.json`.

[nocap:skill] end of guide"#,
        env!("CARGO_PKG_VERSION"), server_url()
    );
}

pub(crate) fn saved_accounts_error(lang: &str) -> &'static str {
    pick(lang.eq_ignore_ascii_case("ko"), "저장된 계정 정보를 읽을 수 없습니다.", "Could not read the saved accounts.")
}

async fn offline_store(lang: &str) -> Result<Store, String> {
    let store = tokio::task::spawn_blocking(Store::load).await.map_err(|e| e.to_string())?;
    if store.load_failed() {
        return Err(saved_accounts_error(lang).into());
    }
    Ok(store)
}

async fn load_offline_dashboard(lang: &str, with_news: bool, force_refresh: bool) -> Result<DashboardResponse, String> {
    let store = offline_store(lang).await?;
    if force_refresh {
        let client = http();
        for mut acc in store.snapshot().await.accounts {
            if !acc.enabled || (acc.credentials.is_none() && acc.provider != ProviderKind::Antigravity) { continue; }
            providers::sync_account(client, &mut acc).await;
            // A conflict reloads the store. Stop using the old logins and report the failed refresh.
            store.merge_sync_result(&acc).await?;
        }
    }
    let persisted = store.snapshot().await;
    let news_snap = if with_news { news::fetch_news(http()).await } else { NewsSnapshot::default() };
    let lang = lang.to_owned();
    tokio::task::spawn_blocking(move || advisor::build_dashboard(&persisted, news_snap, &lang))
        .await.map_err(|e| e.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum Refresh { Done, Offline, Running, Failed(String) }

impl Refresh {
    fn note(&self, lang: &str) -> Option<String> {
        let ko = lang.eq_ignore_ascii_case("ko");
        match self {
            Self::Done | Self::Offline => None,
            Self::Running => Some(pick(ko, "새로고침이 아직 끝나지 않아 마지막으로 저장된 수치를 표시합니다.",
                "The refresh is still running. These are the last saved numbers.").into()),
            Self::Failed(reason) => Some(if ko { format!("새로고침하지 못해 마지막으로 저장된 수치를 표시합니다 ({reason}).") }
                else { format!("The refresh failed ({reason}). These are the last saved numbers.") }),
        }
    }
}

async fn request_refresh(base: &str, lang: &str, timeout: Duration) -> Refresh {
    let lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    match loopback_http().post(format!("{base}/api/refresh?lang={lang}")).timeout(timeout).send().await {
        Ok(resp) if resp.status().is_success() => Refresh::Done,
        Ok(resp) => Refresh::Failed(format!("HTTP {}", resp.status().as_u16())),
        Err(e) if daemon_unreachable(&e) => Refresh::Offline,
        Err(e) if e.is_timeout() => Refresh::Running,
        Err(e) => Refresh::Failed(e.without_url().to_string()),
    }
}

async fn fetch_text_for_client(task: Option<&str>, full: bool, force_refresh: bool, lang: &str) -> Result<String, String> {
    let (client, base) = (loopback_http(), server_url());
    let norm_lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    let mut query: Vec<(&str, &str)> = vec![("lang", norm_lang)];
    if let Some(t) = task.map(str::trim).filter(|s| !s.is_empty()) { query.push(("task", t)); }
    if full { query.push(("full", "1")); }
    let response = client.get(format!("{base}/api/cook")).query(&query).timeout(Duration::from_secs(6)).send().await;
    if let Some(text) = decode_cook_response(response, norm_lang).await? { return Ok(text); }
    let dash = load_offline_dashboard(norm_lang, true, force_refresh).await?;
    Ok(if full { format_full_status_text(&dash, norm_lang) } else { format_cook_order_text(&dash, task, norm_lang) })
}

async fn decode_cook_response(response: reqwest::Result<reqwest::Response>, lang: &str) -> Result<Option<String>, String> {
    let ko = lang == "ko";
    let failed = pick(ko, "쿼터 요청 실패", "Cook request failed");
    match response {
        Ok(resp) if resp.status().is_success() => {
            let mime = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(';').next());
            if !mime.is_some_and(|s| s.trim().eq_ignore_ascii_case("text/plain")) {
                return Err(pick(ko, "로컬 서버에서 올바른 쿼터 응답을 받지 못했습니다.", "Invalid quota response from the local server.").into());
            }
            let text = resp.text().await.map_err(|_| pick(ko, "쿼터 응답을 읽을 수 없습니다.", "Failed to read cook response"))?;
            if text.trim().is_empty() { return Err(pick(ko, "쿼터 응답이 비어 있습니다.", "Empty cook response").into()); }
            Ok(Some(text))
        }
        Ok(resp) => {
            let status = resp.status();
            if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && resp.json::<Value>().await.is_ok_and(|v| v["account_store_unavailable"] == true) {
                return Err(saved_accounts_error(lang).into());
            }
            Err(format!("{failed} (HTTP {status})"))
        }
        Err(e) if daemon_unreachable(&e) => Ok(None),
        Err(e) => Err(format!("{failed} ({e})")),
    }
}

pub fn format_status_bar_text(dash: &DashboardResponse, task: Option<&str>) -> String {
    format_status_bar(dash, &task_query(task))
}

fn format_status_bar(dash: &DashboardResponse, query: &RoutingQuery) -> String {
    let plan = routing::plan_execution(dash, query);
    if plan.selected.is_none() && (query.task_filter().is_some() || query.model.is_some() || query.provider.is_some()) {
        return "[nocap: no match]".into();
    }
    let top = plan.selected.as_ref().map(|r| (r.provider.as_str(), r.weekly_remaining.or(r.session_remaining), r.subscription_cutoff_risk));
    // Prefer the signed-in account, so the bar moves with live use. Otherwise show the fullest one.
    let mut bar = render_status_bar(top, |provider| {
        dash.accounts.iter().filter(|a| a.enabled && a.provider == provider)
            .filter_map(|a| {
                let quota = routing::resolve_model_quota_at(a, query.model.as_deref(), dash.generated_at);
                quota.remaining_pct.map(|pct| (a.is_active_local && !quota.depleted, pct))
            })
            .max_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map(|(_, pct)| pct)
    });
    if plan.fallback_used { bar.push_str(" · fallback"); }
    if top.is_some() && !plan.ready_to_launch {
        let _ = write!(bar, " · {}", plan.required_action.as_deref().or(plan.blocking_reason.as_deref()).unwrap_or("blocked"));
    }
    if let Some(p) = plan.capacity_prediction { let _ = write!(bar, " · {}m risk {}", p.duration_mins, p.interruption_risk); }
    bar
}

fn render_status_bar(top: Option<(&str, Option<f64>, bool)>, best_remaining: impl Fn(ProviderKind) -> Option<f64>) -> String {
    let short = |p: &str| match p { "codex" => "CDX", "claude" => "CLD", "antigravity" => "AGY", _ => "AI" };
    let mut parts = Vec::with_capacity(3);
    if let Some((provider, remaining, cutoff)) = top {
        let pct = remaining.map(|v| format!("{}%", v.round() as i64)).unwrap_or_else(|| "—".into());
        parts.push(format!("#1 {} {pct}{}", short(provider), if cutoff { "!" } else { "" }));
    }
    for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
        if top.is_some_and(|(p, _, _)| p == provider.as_str()) { continue; }
        if let Some(pct) = best_remaining(provider) {
            parts.push(format!("{} {}%", short(provider.as_str()), pct.round() as i64));
        }
    }
    if parts.is_empty() { "[nocap: no accounts]".into() } else { format!("[{}]", parts.join(" · ")) }
}

#[derive(Default)]
pub struct RoutingFlags {
    pub cook: bool, pub bar: bool, pub refresh: bool, pub dry_run: bool,
}

pub fn parse_routing_args(args: &[String], flags: Option<&mut RoutingFlags>) -> Result<(RoutingQuery, Option<String>), String> {
    let mut defaults = RoutingFlags::default();
    let flags = flags.unwrap_or(&mut defaults);
    let mut query = RoutingQuery::default();
    let mut args = args.iter();
    let mut prompt = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--task" | "-t" => query.task = Some(option_value(&mut args, arg)?.to_owned()),
            "--model" => query.model = Some(option_value(&mut args, arg)?.to_owned()),
            "--duration" => {
                let v = option_value(&mut args, arg)?;
                query.duration_mins = Some(v.parse::<u32>().ok().filter(|m| *m > 0).ok_or(v)?);
            }
            "--provider" => {
                let v = option_value(&mut args, arg)?;
                query.provider = Some(parse_provider_arg(v).map_err(|_| v)?);
            }
            "--fallback" => query.allow_fallback = true,
            "--lang" | "-l" => { language_value(&mut args, arg)?; }
            "--ko" | "--full" => {}
            "--dry-run" => flags.dry_run = true,
            "--bar" | "-b" => flags.bar = true,
            "--refresh" | "-r" => flags.refresh = true,
            _ if flags.cook => return Err(arg.clone()),
            "--prompt" => prompt.push(option_value(&mut args, arg)?),
            "--" => { prompt.extend(args.map(String::as_str)); break; }
            other if other.starts_with('-') && !other.contains(' ') => return Err(arg.clone()),
            other => prompt.push(other),
        }
    }
    Ok((query, (!prompt.is_empty()).then(|| prompt.join(" "))))
}

/// A daemon row decoded into its Serialize-only model. Private, because identity and perk fields are dropped.
struct Wire<T>(T);

/// An absent key reads as `null`: fine for an `Option`, an error for anything else.
fn present<'de, T: serde::Deserialize<'de>, E: serde::de::Error>(value: Option<T>) -> Result<T, E> {
    value.map_or_else(|| T::deserialize(serde::de::value::UnitDeserializer::new()), Ok)
}

// Reads one object of the snapshot straight from the response text. Every listed field must be well typed, so an
// incomplete snapshot fails closed. Unlisted fields (perks, timeline, identity) are skipped without allocating.
macro_rules! wire {
    (@take $field:ident) => { present($field)? };
    (@take $field:ident as row) => { present::<Wire<_>, _>($field)?.0 };
    (@take $field:ident as maybe) => { present::<Option<Wire<_>>, _>($field)?.map(|w| w.0) };
    (@take $field:ident as rows) => { present::<Vec<Wire<_>>, _>($field)?.into_iter().map(|w| w.0).collect() };
    ($ty:ident { $($fixed:ident: $value:expr),* $(,)? } $($field:ident $(as $kind:ident)?),+ $(,)?) => {
        impl<'de> serde::Deserialize<'de> for Wire<$ty> {
            fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
                struct Fields;
                impl<'de> serde::de::Visitor<'de> for Fields {
                    type Value = $ty;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(stringify!($ty)) }
                    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<$ty, A::Error> {
                        $(let mut $field = None;)+
                        while let Some(key) = map.next_key::<&str>()? {
                            match key {
                                $(stringify!($field) => $field = Some(map.next_value()?),)+
                                _ => { map.next_value::<serde::de::IgnoredAny>()?; }
                            }
                        }
                        Ok($ty { $($fixed: $value,)* $($field: wire!(@take $field $(as $kind)?),)+ })
                    }
                }
                de.deserialize_map(Fields).map(Wire)
            }
        }
    };
}

/// The parts of `/api/dashboard` that the planner and the CLI formatters read.
struct Snapshot {
    generated_at: DateTime<Utc>, news: NewsSnapshot, summary: DashboardSummary,
    accounts: Vec<PublicAccount>, recommendations: Vec<BurnRecommendation>,
    account_store_unavailable: Option<bool>,
}
wire!(Snapshot {} generated_at, news, summary as row, accounts as rows, recommendations as rows, account_store_unavailable);
wire!(DashboardSummary {}
    total_accounts, total_banked_resets, expiring_banked_resets_72h, expiring_banked_resets_7d,
    upcoming_renewals_7d, ending_subscriptions_7d, ending_subscriptions_14d, total_remaining_tokens,
    total_banked_tokens, total_available_tokens, total_remaining_weekly_value_usd,
    total_available_value_usd, monthly_cost_krw, monthly_cost_usd);
wire!(PublicAccount { perks: AccountPerksSummary::default(), api_credit_vault: None, email: None, external_account_id: None }
    id, provider, provider_name, source, label, plan, native_app_note, preferred_browser, task_tags,
    next_renewal_iso, renewal_days_left, billing, banked_resets, earliest_banked_expiry_hours, windows,
    session_5h_mode, extra_credits_balance, token_estimate as row, last_synced_at, last_error, has_credentials,
    is_active_local, is_active_api_credit, enabled, burn_score, burn_reasons);
wire!(TokenEstimate { burn_plan: None }
    tier_label, effective_monthly_usd, price_inferred, weekly_capacity_tokens, remaining_weekly_tokens,
    banked_reset_tokens, total_available_tokens, remaining_weekly_value_usd, banked_reset_value_usd,
    total_available_value_usd, expiring_banked_7d_count, expiring_banked_7d_tokens,
    expiring_banked_7d_value_usd, daily_burn_target_usd, actual_7d_tokens, estimation_source, burn_pace as maybe);
wire!(BurnPace {} avg_daily_tokens, required_daily_tokens, projected_waste_tokens, projected_days_to_empty, status, daily_history);
wire!(BurnRecommendation { email: None }
    rank, account_id, provider, provider_name, label, tier_label, native_app_note, task_tags, score,
    urgency, headline, action_tip, reasons, session_remaining, session_5h_mode, weekly_remaining,
    remaining_weekly_tokens, total_available_tokens, remaining_weekly_value_usd, total_available_value_usd,
    banked_count, earliest_banked_expiry_hours, renewal_days_left, auto_renew, subscription_cutoff_risk,
    surviving_banked_count, protected_pct, eligible_remaining_pct, policy_note);

// The dashboard models are Serialize-only. Project the daemon's public snapshot
// into the types used by the planner, preserving its ranking and generation time.
// Missing required fields fail closed. The CLI never needs vault or perk data.
fn read_dashboard<'de>(snapshot: impl serde::Deserializer<'de>, lang: &str) -> Result<DashboardResponse, &'static str> {
    let Wire(snapshot) =
        serde::Deserialize::deserialize(snapshot).map_err(|_| pick(lang == "ko", "대시보드 응답이 불완전합니다.", "Incomplete dashboard response"))?;
    dashboard_from_snapshot(snapshot, lang)
}

fn dashboard_from_snapshot(snapshot: Snapshot, lang: &str) -> Result<DashboardResponse, &'static str> {
    let Snapshot { generated_at, news, summary, accounts, recommendations, account_store_unavailable } = snapshot;
    if account_store_unavailable == Some(true) { return Err(saved_accounts_error(lang)); }
    let mut dash = advisor::build_dashboard_at(&PersistedStore::default(), news, lang, generated_at);
    (dash.summary, dash.accounts, dash.recommendations) = (summary, accounts, recommendations);
    Ok(dash)
}

fn decode_dashboard(body: &[u8], lang: &str) -> Result<DashboardResponse, &'static str> {
    // Skipped fields are not decoded, so check the encoding of the whole body first.
    let invalid = pick(lang == "ko", "대시보드 응답을 읽을 수 없습니다.", "Invalid dashboard response");
    let text = std::str::from_utf8(body).map_err(|_| invalid)?;
    let mut de = serde_json::Deserializer::from_str(text);
    match read_dashboard(&mut de, lang) {
        Ok(dash) if de.end().is_ok() => Ok(dash),
        // Error path only: tell a well-formed snapshot that lacks a field from malformed JSON.
        Err(e) if serde_json::from_str::<Value>(text).is_ok() => Err(e),
        _ => Err(invalid),
    }
}

#[cfg(test)]
fn routing_dashboard(value: &Value) -> Option<DashboardResponse> { read_dashboard(value, "en").ok() }

#[cfg(test)]
fn format_online_status_bar(dash: &Value, task: Option<&str>) -> Option<String> {
    Some(format_status_bar_text(&routing_dashboard(dash)?, task))
}

fn decode_recap_context(body: &[u8]) -> Option<crate::recap::RecapAccountContext> {
    #[derive(serde::Deserialize)]
    struct Account {
        label: String, enabled: bool,
        // A null email is valid, but a snapshot missing identity fields is unsafe to share.
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        email: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct Summary { monthly_cost_usd: f64, monthly_cost_krw: f64 }
    #[derive(serde::Deserialize)]
    struct Dash { accounts: Vec<Account>, summary: Summary, #[serde(default)] account_store_unavailable: bool }
    let dash: Dash = serde_json::from_slice(body).ok()?;
    if dash.account_store_unavailable { return None; }
    Some(crate::recap::RecapAccountContext::from_accounts(
        dash.accounts.iter().map(|a| (a.label.as_str(), a.email.as_deref(), a.enabled)),
        dash.summary.monthly_cost_usd, dash.summary.monthly_cost_krw,
    ))
}

pub async fn cli_recap_context(lang: &str) -> Option<crate::recap::RecapAccountContext> {
    match loopback_http().get(format!("{}/api/dashboard?lang={lang}", server_url())).timeout(Duration::from_secs(6)).send().await {
        Ok(resp) if resp.status().is_success() => decode_recap_context(&resp.bytes().await.ok()?),
        Err(e) if daemon_unreachable(&e) => {
            let store = offline_store(lang).await.ok()?;
            let snapshot = store.snapshot_arc().await;
            Some(crate::recap::RecapAccountContext::from_dashboard(&advisor::build_dashboard(&snapshot, NewsSnapshot::default(), lang), false))
        }
        _ => None,
    }
}

async fn cli_dashboard(lang: &str, with_news: bool, refresh: bool) -> Result<DashboardResponse, String> {
    let lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    let (client, base) = (loopback_http(), server_url());
    match client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body = resp.bytes().await.map_err(|_| pick(lang == "ko", "대시보드 응답을 읽을 수 없습니다.", "Invalid dashboard response"))?;
            decode_dashboard(&body, lang).map_err(str::to_owned)
        }
        Err(e) if daemon_unreachable(&e) => load_offline_dashboard(lang, with_news, refresh).await,
        Ok(resp) => Err(format!("Dashboard request failed (HTTP {})", resp.status())),
        Err(e) => Err(format!("Dashboard request failed ({e})")),
    }
}

async fn cook_output(query: Option<&RoutingQuery>, full: bool, bar: bool, force_refresh: bool, lang: &str) -> Result<(String, Option<String>), String> {
    let refresh = if force_refresh { request_refresh(server_url(), lang, Duration::from_secs(45)).await } else { Refresh::Done };
    let offline_refresh = refresh == Refresh::Offline;
    let text = if let Some(query) = query && (!full || bar) {
        let dash = cli_dashboard(lang, !bar, offline_refresh).await?;
        if bar && query.model.is_none() && query.duration_mins.is_none() && query.provider.is_none() && !query.allow_fallback {
            format_status_bar_text(&dash, query.task.as_deref())
        } else if bar {
            format_status_bar(&dash, query)
        } else {
            format_cook_order(&dash, query, lang)
        }
    } else {
        fetch_text_for_client(query.and_then(|q| q.task.as_deref()), full, offline_refresh, lang).await?
    };
    Ok((text, refresh.note(lang)))
}

fn mcp_cook_text((text, note): (String, Option<String>)) -> Result<String, String> {
    // Keep the cached numbers, but signal that the requested live refresh did not finish.
    if let Some(note) = note { Err(format!("{note}\n{text}")) } else { Ok(text) }
}

pub async fn run_cli_cook(query: RoutingQuery, full: bool, bar: bool, force_refresh: bool, lang: &str) {
    let (text, note) = cook_output(Some(&query), full, bar, force_refresh, lang).await.unwrap_or_else(|e| {
        if full && !bar { die(format!("nocap error: {e}")); }
        die(e)
    });
    cli_println!("{text}");
    if let Some(note) = note { die(note); }
}

fn anonymize_perks_report_ids(report: &mut PerksReport) {
    for (idx, row) in report.accounts.iter_mut().enumerate() { row.account_id = format!("{}-{}", row.perks.tier_key, idx + 1); }
}

pub async fn get_perks_output(country: Option<&str>, json: bool, lang: &str) -> Result<String, String> {
    let country = country.map(|raw| perks::normalize_country_code(raw).ok_or("Unsupported country code")).transpose()?;
    if !matches!(lang, "en" | "ko") { return Err("Language must be ko or en".into()); }
    let mut req = loopback_http().get(format!("{}/api/perks", server_url()))
        .header(reqwest::header::ACCEPT, if json { "application/json" } else { "text/plain" })
        .query(&[("lang", lang)]).timeout(Duration::from_secs(6));
    if let Some(code) = country { req = req.query(&[("country", code)]); }
    let mut report = match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            if !json {
                let plain = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|h| h.to_str().ok())
                    .and_then(|s| s.split(';').next()) == Some("text/plain");
                if !plain { return Err("Expected a text perks report from the local daemon".into()); }
                return resp.text().await.map_err(|_| "Could not read perks report".into());
            }
            resp.json::<PerksReport>().await.map_err(|_| "Invalid perks report from the local daemon")?
        }
        Ok(resp) if resp.status() != reqwest::StatusCode::NOT_FOUND => return Err(format!("Local perks request failed (HTTP {})", resp.status())),
        Err(err) if !daemon_unreachable(&err) => return Err("Local perks request failed".into()),
        _ => {
            let store = offline_store(lang).await?;
            let snap = store.snapshot().await;
            let report = PerksReport::resolve(&snap, country, lang);
            if !json { return Ok(report.text(&snap, country, lang)); }
            report
        }
    };
    anonymize_perks_report_ids(&mut report);
    serde_json::to_string_pretty(&report).map_err(|_| "Could not serialize perks report".into())
}

pub async fn run_cli_perks(country: Option<&str>, json: bool, lang: &str) {
    match get_perks_output(country, json, lang).await { Ok(out) => cli_println!("{out}"), Err(err) => die(err) }
}

async fn fetch_api_credits_status(timeout_secs: u64) -> Option<Value> {
    let r = loopback_http().get(format!("{}/api/api-credits/status", server_url())).timeout(Duration::from_secs(timeout_secs)).send().await.ok()?;
    r.status().is_success().then_some(r)?.json::<Value>().await.ok()
}

fn format_api_env_exports(tok: &str) -> String {
    let base = server_url();
    format!(
        "export OPENAI_BASE_URL=\"{base}/v1\"\n\
         export OPENAI_API_KEY=\"{tok}\"\n\
         export ANTHROPIC_BASE_URL=\"{base}/v1/anthropic\"\n\
         export ANTHROPIC_API_KEY=\"{tok}\"\n\
         export GEMINI_BASE_URL=\"{base}\"\n\
         export GOOGLE_GEMINI_BASE_URL=\"{base}\"\n\
         export GEMINI_API_KEY=\"{tok}\""
    )
}

fn format_api_credits_text(v: &Value, lang: &str) -> String {
    let (ko, base) = (lang.eq_ignore_ascii_case("ko"), server_url());
    let (openai_base, anthropic_base) = (format!("{base}/v1"), format!("{base}/v1/anthropic"));
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "{} · {}: {} · {}: ${:.2} / ${:.0}/mo\nProxy: OpenAI={} | Anthropic={} | Gemini={base}",
        pick(ko, "nocap API 크레딧", "nocap API Credits"),
        pick(ko, "준비된 키", "Ready keys"),
        v["ready_key_count"].as_u64().unwrap_or(0),
        pick(ko, "잔여", "Remaining"),
        v["total_remaining_ready_usd"].as_f64().unwrap_or(0.0),
        v["total_monthly_allowance_usd"].as_f64().unwrap_or(0.0),
        v["proxy_openai_base_url"].as_str().unwrap_or(&openai_base),
        v["proxy_anthropic_base_url"].as_str().unwrap_or(&anthropic_base),
    );
    if let Some(arr) = v["accounts"].as_array() {
        for acc in arr {
            let rank = acc["cook_rank"].as_u64().map(|r| format!("#{r}")).unwrap_or_else(|| " -".into());
            let exp = acc["days_until_expiry"].as_i64().map(|d| format!("D-{d}")).unwrap_or_else(|| "12mo".into());
            let key_state = if acc["exhausted"].as_bool().unwrap_or(false) { "EXHAUSTED" }
                else if acc["has_key"].as_bool().unwrap_or(false) { acc["key_hint"].as_str().unwrap_or("keychain") }
                else { "no-key" };
            let _ = writeln!(
                out,
                "  {rank}  {:<11} {:<16} ${:>6.2}/${:<4.0}  {exp:<5}  [{key_state}]",
                acc["provider_name"].as_str().unwrap_or(""),
                acc["tier_label"].as_str().unwrap_or(""),
                acc["spent_usd"].as_f64().unwrap_or(0.0),
                acc["monthly_allowance_usd"].as_f64().unwrap_or(0.0),
            );
        }
    }
    out.trim_end().to_owned()
}

pub async fn run_cli_api(sub: &str) {
    match sub {
        "env" => {
            let mut token = tokio::task::spawn_blocking(crate::api_credits::read_persisted_proxy_token).await.ok().flatten();
            if token.is_none() && let Some(v) = fetch_api_credits_status(3).await { token = v["proxy_token"].as_str().map(str::to_owned); }
            let Some(tok) = token.filter(|t| t.starts_with("nocap_local_") && (40..=128).contains(&t.len())
                && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) else {
                die("nocap daemon has not initialized its local proxy token yet. Start nocap.app first.");
            };
            cli_println!("{}", format_api_env_exports(&tok));
            cli_eprintln!("# Run: eval \"$(nocap api env)\"\n# Note: Routes OpenAI, Anthropic (`claude`), and Gemini SDK/CLI calls through nocap's local proxy.");
        }
        "status" => {
            let Some(v) = fetch_api_credits_status(5).await else { die(format!("nocap daemon is not reachable at {}. Start nocap.app first.", server_url())); };
            cli_println!("{}", format_api_credits_text(&v, "en"));
        }
        _ => unreachable!("validated API command"),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PerksToolArgs { country: Option<String>, lang: Option<String>, #[serde(default)] json: bool }

// Only omission opts in to automatic selection or a bulk start.
fn explicit_account_id<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    let id = <String as serde::Deserialize>::deserialize(input)?;
    if id.trim().is_empty() { return Err(serde::de::Error::custom("empty account_id")); }
    Ok(Some(id))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchToolArgs {
    provider: String,
    #[serde(default, deserialize_with = "explicit_account_id")]
    account_id: Option<String>,
    lang: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Start5hToolArgs {
    #[serde(default, deserialize_with = "explicit_account_id")]
    account_id: Option<String>,
    lang: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsToolArgs {
    limit: Option<usize>, lang: Option<String>, provider: Option<ProviderKind>,
    #[serde(default)] active: bool,
    #[serde(default)] json: bool,
}

fn parse_provider_arg(raw: &str) -> Result<ProviderKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "codex" => Ok(ProviderKind::Codex),
        "claude" => Ok(ProviderKind::Claude),
        "antigravity" | "agy" => Ok(ProviderKind::Antigravity),
        other => Err(format!("Unsupported provider '{other}'. Expected codex, claude, or antigravity.")),
    }
}

fn start_5h_url(id: &str, lang: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(server_url()).expect("valid local daemon URL");
    url.path_segments_mut().expect("HTTP URL").extend(["api", "accounts", id, "start-5h"]);
    url.set_query(Some(&format!("lang={lang}")));
    url
}

// Session titles and activity strings can be derived from prompts. Both transports
// project directly into this allowlist before filtering or rendering.
#[derive(serde::Serialize, serde::Deserialize)]
struct SessionRow {
    id: String,
    provider: ProviderKind,
    status: String,
    updated_at: DateTime<Utc>,
    message_count: usize,
    model: Option<String>,
}

impl From<crate::sessions::SessionSummary> for SessionRow {
    fn from(s: crate::sessions::SessionSummary) -> Self {
        Self { id: s.id, provider: s.provider, status: s.status, updated_at: s.updated_at,
            message_count: s.message_count, model: s.model }
    }
}

fn format_sessions(rows: &[SessionRow], args: &SessionsToolArgs) -> Result<String, String> {
    let sessions: Vec<_> = rows.iter()
        .filter(|s| !args.active || s.status == "active")
        .filter(|s| args.provider.is_none_or(|p| p == s.provider))
        .take(args.limit.unwrap_or(15).clamp(1, 50)).collect();
    if args.json {
        return serde_json::to_string_pretty(&sessions).map_err(|_| "Could not serialize session summaries.".into());
    }
    let ko = args.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("ko"));
    if sessions.is_empty() {
        return Ok(pick(ko, "최근 실행된 AI 코딩 세션이 없습니다.", "No recent AI coding sessions found.").into());
    }
    let mut out = String::with_capacity(512);
    let active = sessions.iter().filter(|s| s.status == "active").count();
    let _ = writeln!(out, "{} ({}: {active}, {}: {})",
        pick(ko, "nocap AI 코딩 세션", "nocap AI Coding Sessions"),
        pick(ko, "실행 중", "active"), pick(ko, "표시", "shown"), sessions.len());
    for s in sessions {
        let _ = writeln!(out, "• [{}] {} · {} · {} · {} {} · {}", s.status, s.provider.display_name(),
            s.id, s.model.as_deref().unwrap_or("—"), s.message_count, pick(ko, "메시지", "messages"),
            s.updated_at.with_timezone(&Local).format("%Y-%m-%d %H:%M"));
    }
    Ok(out.trim_end().to_owned())
}

pub fn option_value<'a>(args: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<&'a str, String> {
    let raw = args.next().map(String::as_str).filter(|s| !s.trim().is_empty()).ok_or(flag)?;
    let v = raw.trim();
    if v.starts_with('-') && !v.contains(' ') { return Err(v.to_owned()); }
    // Indentation and final newlines are part of the prompt.
    Ok(if flag == "--prompt" { raw } else { v })
}

pub fn language_value<'a>(args: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<&'a str, String> {
    let v = option_value(args, flag)?;
    if matches!(v, "ko" | "en") { Ok(v) } else { Err(v.to_owned()) }
}

pub fn parse_sessions_args(args: &[String]) -> Result<SessionsToolArgs, String> {
    let mut opts = SessionsToolArgs { limit: None, lang: None, provider: None, active: false, json: false };
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--active" => opts.active = true,
            "--json" => opts.json = true,
            "--provider" => {
                let v = option_value(&mut args, flag)?;
                opts.provider = Some(parse_provider_arg(v).map_err(|_| v)?);
            }
            "--limit" => {
                let v = option_value(&mut args, flag)?;
                opts.limit = Some(v.parse::<usize>().ok().filter(|n| (1..=50).contains(n)).ok_or(v)?);
            }
            "--lang" => opts.lang = Some(language_value(&mut args, flag)?.to_owned()),
            _ => return Err(flag.clone()),
        }
    }
    Ok(opts)
}

#[allow(dead_code, reason = "Host CLI dispatch entry point")]
pub async fn run_cli_sessions(opts: SessionsToolArgs) {
    match mcp_sessions(opts).await {
        Ok(out) => cli_println!("{out}"),
        Err(err) => die(err),
    }
}

#[derive(serde::Deserialize)]
struct SwitchDashboard {
    accounts: Vec<SwitchAccount>,
    #[serde(default)] recommendations: Vec<Value>,
    #[serde(default)] account_store_unavailable: bool,
}

impl SwitchDashboard {
    fn checked(self, lang: &str) -> Result<Self, &'static str> {
        if self.account_store_unavailable { Err(saved_accounts_error(lang)) } else { Ok(self) }
    }
}

async fn mcp_switch(args: SwitchToolArgs) -> Result<String, String> {
    let lang = if args.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("ko")) { "ko" } else { "en" };
    let ko = lang == "ko";
    let provider = parse_provider_arg(&args.provider).map_err(|e| if ko { format!("지원하지 않는 서비스입니다: {}", args.provider) } else { e })?;
    let (client, base) = (loopback_http(), server_url());
    let dash = client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).message(ko))?
        .json::<SwitchDashboard>().await.map_err(|e| e.to_string())?.checked(lang)?;
    let target = if let Some(q) = args.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        find_switch_account(&dash.accounts, &format!("{}:{q}", provider.as_str()), lang)?
    } else {
        let top_id = dash.recommendations.iter()
            .filter(|r| r["provider"].as_str() == Some(provider.as_str()))
            .find_map(|r| r["account_id"].as_str());
        top_id.and_then(|id| dash.accounts.iter().find(|a| a.id == id && a.provider == provider && a.is_switchable()))
            .or_else(|| dash.accounts.iter().find(|a| a.provider == provider && a.is_switchable() && !a.is_active_local))
            .or_else(|| dash.accounts.iter().find(|a| a.provider == provider && a.is_switchable()))
            .ok_or_else(|| pick(ko, "전환 가능한 계정이 없습니다.", "No switchable account found for that provider.").to_owned())?
    };
    let res = request_switch::<serde::de::IgnoredAny>(client, target.provider, &target.id, lang).await.map_err(|e| e.message(ko))?;
    let mut msg = if ko { format!("✅ {} 계정 전환 완료: {}", target.provider.display_name(), res.activated_label) }
        else { format!("Switched {} active account to {}", target.provider.display_name(), res.activated_label) };
    if let Some(note) = res.daemon_note { let _ = write!(msg, "\n{note}"); }
    Ok(msg)
}

async fn timer_confirmation(resp: reqwest::Response, ko: bool) -> Result<(String, String), String> {
    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(val["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("HTTP {status}")));
    }
    match (val["ok"].as_bool(), val["window_label"].as_str(), val["via"].as_str()) {
        (Some(true), Some(label), Some(via)) => Ok((label.to_owned(), via.to_owned())),
        _ => Err(pick(ko, "5h 타이머 시동을 확인하지 못했습니다.", "Could not confirm the 5h timer start.").into()),
    }
}

async fn mcp_start_5h(args: Start5hToolArgs) -> Result<String, String> {
    let lang = if args.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("ko")) { "ko" } else { "en" };
    let ko = lang == "ko";
    let (client, base) = (loopback_http(), server_url());
    let post_one = |id: String| async move {
        let resp = client.post(start_5h_url(&id, lang)).timeout(Duration::from_secs(20)).send().await
            .map_err(|e| SwitchError::from(e).message(ko))?;
        timer_confirmation(resp, ko).await
    };
    if let Some(id) = args.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let (wl, via) = post_one(id.to_owned()).await?;
        return Ok(if ko { format!("⏱️ 5h 타이머 시동 완료: {id} ({wl} · {via})") }
            else { format!("Started 5h timer for {id} ({wl} via {via})") });
    }
    let dash: Value = client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).message(ko))?
        .json().await.map_err(|e| e.to_string())?;
    if dash["account_store_unavailable"] == true { return Err(saved_accounts_error(lang).into()); }
    let targets: Vec<(String, String)> = dash["accounts"].as_array().into_iter().flatten().filter_map(|a| {
        if a["enabled"].as_bool() == Some(false) || a["session_5h_mode"].as_str() == Some("weekly_only") { return None; }
        let idle = a["windows"].as_array()?.iter().any(|w| {
            serde_json::from_value::<QuotaWindow>(w.clone()).ok()
                .is_some_and(|qw| is_primary_5h_window(&qw) && qw.resets_at.is_none() && qw.remaining_percent.is_some_and(|p| p >= 99.9))
        });
        idle.then(|| Some((a["id"].as_str()?.to_owned(), a["label"].as_str().unwrap_or("").to_owned()))).flatten()
    }).collect();
    if targets.is_empty() {
        return Ok(pick(ko, "현재 멈춰있는 100% 유휴 5h 창이 없습니다.", "No idle 100% 5h windows found to start.").into());
    }
    let (mut ok_lines, mut err_lines) = (Vec::new(), Vec::new());
    for (id, label) in targets {
        match post_one(id).await {
            Ok((wl, via)) => ok_lines.push(format!("• {label} ({wl} · {via})")),
            Err(e) => err_lines.push(format!("• {label}: {e}")),
        }
    }
    timer_report(&ok_lines, &err_lines, ko)
}

fn timer_report(ok_lines: &[String], err_lines: &[String], ko: bool) -> Result<String, String> {
    let mut out = String::new();
    if !ok_lines.is_empty() { let _ = writeln!(out, "{}\n{}", pick(ko, "⏱️ 5h 타이머 시동 완료", "Started 5h timers:"), ok_lines.join("\n")); }
    if !err_lines.is_empty() { let _ = writeln!(out, "{}\n{}", pick(ko, "⚠️ 실패", "Failed:"), err_lines.join("\n")); }
    let report = out.trim_end().to_owned();
    if err_lines.is_empty() { Ok(report) } else { Err(report) }
}

async fn mcp_api_credits(lang: &str) -> Result<String, String> {
    let norm_lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    if let Some(v) = fetch_api_credits_status(5).await {
        return Ok(format_api_credits_text(&v, norm_lang));
    }
    let snap = offline_store(norm_lang).await?.snapshot_arc().await;
    Ok(saved_api_credits_text(&snap, norm_lang))
}

fn saved_api_credits_text(snap: &PersistedStore, lang: &str) -> String {
    let saved = crate::api_credits::build_status_response(snap, vec![], "", Utc::now());
    let note = pick(lang == "ko", "실시간 조회에 실패해 저장된 잔액을 표시합니다.", "Live status unavailable. Showing saved balances.");
    format!("{note}\n{}", format_api_credits_text(&json!(saved), lang))
}

fn session_fetch_limit(args: &SessionsToolArgs) -> usize {
    // Each provider is scanned up to the fetch limit *before* live sessions
    // are sorted first. Keep the existing 50-row scan even for a short page.
    let limit = args.limit.unwrap_or(15).clamp(1, 50);
    if args.provider.is_some() || args.active {
        // The merged list guarantees one third of its rows to each provider.
        (3 * limit).max(50)
    } else {
        limit
    }
}

async fn mcp_sessions(args: SessionsToolArgs) -> Result<String, String> {
    let limit = session_fetch_limit(&args);
    if let Ok(resp) = loopback_http().get(format!("{}/api/sessions", server_url())).query(&[("limit", limit)]).timeout(Duration::from_secs(5)).send().await
        && resp.status().is_success()
        && let Ok(rows) = resp.json::<Vec<SessionRow>>().await
    {
        return format_sessions(&rows, &args);
    }
    let rows = tokio::task::spawn_blocking(move || {
        crate::sessions::list_unified_sessions_with_options(limit, false)
            .into_iter().map(SessionRow::from).collect::<Vec<_>>()
    }).await.map_err(|_| "Could not list local sessions")?;
    format_sessions(&rows, &args)
}

#[derive(serde::Deserialize)]
struct SwitchAccount {
    id: String, provider: ProviderKind, label: String, email: Option<String>,
    enabled: bool, has_credentials: bool, is_active_local: bool, windows: Vec<QuotaWindow>,
}
impl SwitchAccount { fn is_switchable(&self) -> bool { self.enabled && self.has_credentials } }

fn find_switch_account<'a>(accounts: &'a [SwitchAccount], query: &str, lang: &str) -> Result<&'a SwitchAccount, &'static str> {
    let query = query.trim();
    let (provider, query) = match query.split_once(':') {
        Some((p, q)) if p.eq_ignore_ascii_case("claude") => (Some(ProviderKind::Claude), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("codex") => (Some(ProviderKind::Codex), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("antigravity") || p.eq_ignore_ascii_case("agy") => (Some(ProviderKind::Antigravity), q.trim()),
        _ => (None, query),
    };
    if query.is_empty() { return Err(pick(lang == "ko", "계정 이메일, 라벨 또는 ID를 입력하세요", "Enter an account email, label, or ID")); }
    let accounts = accounts.iter().filter(|a| provider.is_none_or(|p| p == a.provider));
    if let Some(exact) = accounts.clone().find(|a| a.id == query) {
        return exact.is_switchable().then_some(exact).ok_or(pick(lang == "ko", "전환할 수 없는 계정입니다", "This account cannot be activated"));
    }
    let q = query.to_lowercase();
    let eligible = accounts.filter(|a| a.is_switchable());
    let mut exact = eligible.clone()
        .filter(|a| a.label.to_lowercase() == q || a.email.as_ref().is_some_and(|e| e.to_lowercase() == q))
        .peekable();
    if exact.peek().is_some() { return crate::unique_switch_match(exact, lang); }
    crate::unique_switch_match(eligible.filter(|a| {
        [&a.id, &a.label].into_iter().chain(a.email.iter()).any(|s| s.to_lowercase().contains(&q))
    }), lang)
}

#[derive(serde::Deserialize)]
struct SwitchResult<D> { ok: bool, activated_label: String, daemon_note: Option<String>, dashboard: Option<D> }

enum SwitchError { Unreachable, Failed(String) }

impl SwitchError {
    fn message(self, ko: bool) -> String {
        match self {
            Self::Unreachable => pick(ko, "로컬 데몬에 연결할 수 없습니다. nocap 앱을 실행한 후 다시 시도하세요.",
                "Cannot connect to the local daemon. Start the nocap app and try again.").into(),
            Self::Failed(msg) => msg,
        }
    }
}

fn daemon_unreachable(error: &reqwest::Error) -> bool { error.is_connect() && !error.is_timeout() }

impl From<reqwest::Error> for SwitchError {
    fn from(e: reqwest::Error) -> Self { if daemon_unreachable(&e) { Self::Unreachable } else { Self::Failed(e.to_string()) } }
}

fn switch_url(provider: ProviderKind, id: &str, lang: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(server_url()).expect("valid local daemon URL");
    url.path_segments_mut().expect("HTTP URL").extend(["api", "accounts", id, &format!("activate-{}", provider.as_str())]);
    url.set_query(Some(&format!("lang={lang}")));
    url
}

async fn request_switch<D: serde::de::DeserializeOwned>(client: &reqwest::Client, provider: ProviderKind, id: &str, lang: &str) -> Result<SwitchResult<D>, SwitchError> {
    let resp = client.post(switch_url(provider, id, lang)).timeout(Duration::from_secs(30)).send().await?;
    decode_switch_response(resp, lang).await
}

async fn decode_switch_response<D: serde::de::DeserializeOwned>(resp: reqwest::Response, lang: &str) -> Result<SwitchResult<D>, SwitchError> {
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str::<Value>(&body).ok();
        let detail = json.as_ref().and_then(|v| v["error"].as_str()).unwrap_or(body.trim());
        return Err(SwitchError::Failed(format!("HTTP {status} {detail}")));
    }
    let result: SwitchResult<D> = resp.json().await.map_err(|e| SwitchError::Failed(e.to_string()))?;
    if !result.ok { return Err(SwitchError::Failed(pick(lang == "ko", "데몬이 계정 전환을 확인하지 못했습니다", "The daemon did not confirm the account switch").into())); }
    Ok(result)
}

pub async fn run_switch_cli(query: Option<&str>, lang: &str) {
    if let Err(err) = switch_cli(query, lang).await { die(format!("❌ nocap switch: {err}")); }
}

async fn switch_cli(query: Option<&str>, lang: &str) -> Result<(), String> {
    let (client, base) = (loopback_http(), server_url());
    let ko = lang == "ko";
    let dash = client.get(format!("{base}/api/dashboard?lang={lang}")).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).message(ko))?
        .json::<SwitchDashboard>().await.map_err(|e| e.to_string())?.checked(lang)?;
    if let Some(query) = query {
        let target = find_switch_account(&dash.accounts, query, lang)?;
        let res = request_switch::<serde::de::IgnoredAny>(client, target.provider, &target.id, lang).await.map_err(|e| e.message(ko))?;
        cli_println!("✅ {} · {}", target.provider.display_name(), res.activated_label);
        if let Some(note) = res.daemon_note { cli_println!("{note}"); }
    } else {
        let mut accounts = dash.accounts.iter().filter(|a| a.is_switchable()).peekable();
        if accounts.peek().is_none() { cli_println!("{}", pick(ko, "전환 가능한 Codex · Claude · Antigravity 계정이 없습니다.", "No switchable Codex · Claude · Antigravity accounts.")); }
        for acc in accounts {
            let mark = if acc.is_active_local { "✅" } else { "⚡" };
            let weekly = advisor::switch_weekly_percent(acc.provider, &acc.windows);
            cli_println!("{mark} {} · {} · {} · {} {weekly} · {}", acc.provider.display_name(), acc.label, acc.email.as_deref().unwrap_or("—"), pick(ko, "주간", "weekly"), acc.id);
        }
        cli_println!("nocap switch [claude:|codex:|antigravity:|agy:]<email|label|id>");
    }
    Ok(())
}

#[cfg(unix)]
fn lock_data_dir(dir: &std::path::Path, ko: bool) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let lock = std::fs::File::open(dir).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| format!("{} ({e})", pick(ko, "오프라인 전환 잠금 실패", "Could not lock the data directory for offline switching")))?;
    Ok(lock)
}

async fn switch_for_run(client: &reqwest::Client, provider: ProviderKind, id: &str, lang: &str) -> Result<DashboardResponse, String> {
    let ko = lang == "ko";
    match request_switch::<Wire<Snapshot>>(loopback_http(), provider, id, lang).await {
        Ok(res) => {
            if let Some(note) = res.daemon_note { cli_println!("{note}"); }
            let Wire(snapshot) = res.dashboard.ok_or(pick(ko, "전환 후 한도를 확인할 수 없습니다.", "Cannot verify quota after switching."))?;
            return dashboard_from_snapshot(snapshot, lang).map_err(str::to_owned);
        }
        Err(SwitchError::Unreachable) => {}
        Err(err) => return Err(err.message(ko)),
    }
    #[cfg(unix)]
    let _offline_lock = tokio::task::spawn_blocking(move || -> Result<std::fs::File, String> {
        let history = crate::store::history_archive_path();
        lock_data_dir(history.parent().ok_or(pick(ko, "설정 디렉터리를 찾을 수 없습니다", "Cannot find the configuration directory"))?, ko)
    }).await.map_err(|e| e.to_string())??;
    let store = offline_store(lang).await?;
    let snapshot = store.snapshot().await;
    let locks = Default::default();
    let note = match provider {
        ProviderKind::Codex => {
            let live = tokio::task::spawn_blocking(providers::codex::read_local_auth_credentials).await.map_err(|e| e.to_string())?;
            crate::preserve_outgoing_codex_login(&store, &locks, live).await?;
            let mut acc = store.snapshot().await.accounts.into_iter()
                .find(|a| a.id == id && a.provider == ProviderKind::Codex)
                .ok_or_else(|| if ko { format!("Codex 계정 '{id}'를 로컬 저장소에서 찾지 못했습니다.") }
                    else { format!("Codex account '{id}' was not found in the local store.") })?;
            let has_rt = acc.credentials.as_ref().and_then(|c| c.refresh_token.as_deref()).is_some_and(|s| !s.is_empty());
            if acc.source == AccountSource::OAuth || has_rt {
                providers::sync_account(client, &mut acc).await;
                store.merge_sync_result(&acc).await?;
                if let Some(ref err) = acc.last_error && crate::is_auth_error(err) {
                    return Err(format!("{} ({err})", pick(ko, "대상 Codex 계정 인증이 만료되어 전환을 중단했습니다", "Switch cancelled because the target Codex login expired")));
                }
            }
            tokio::task::spawn_blocking(move || providers::codex::activate_local_account(&acc))
                .await.map_err(|e| e.to_string())??;
            let _ = providers::codex::restart_local_daemon().await;
            None
        }
        ProviderKind::Claude => {
            let active = tokio::task::spawn_blocking(providers::claude::read_active_local_full_identity).await.map_err(|e| e.to_string())?;
            if advisor::resolve_active_claude_account_id(&snapshot.accounts, &active).as_deref() == Some(id) { None }
            else { crate::switch_claude_account(&store, client, &locks, id, None).await?.2 }
        }
        ProviderKind::Antigravity => {
            let email = providers::antigravity::refresh_active_local_email_cache().await;
            if advisor::resolve_active_antigravity_account_id(&snapshot.accounts, email.as_deref()).as_deref() == Some(id) { None }
            else { crate::switch_antigravity_account(&store, client, &locks, id, None).await?.2 }
        }
    };
    if let Some(note) = note { cli_println!("{note}"); }
    Ok(advisor::build_dashboard(store.snapshot_arc().await.as_ref(), NewsSnapshot::default(), lang))
}

// Activation can refresh quota, change the Cook Order, or race another window's switch.
fn ready_after_switch(mut dash: DashboardResponse, query: &RoutingQuery, target: &BurnRecommendation) -> bool {
    if !matches!(run_needs_switch(&dash, target, false), Ok(false)) { return false; }
    dash.recommendations.retain(|r| r.account_id == target.account_id && r.provider == target.provider);
    routing::plan_execution(&dash, query).ready_to_launch
}

fn run_needs_switch(dash: &DashboardResponse, rec: &BurnRecommendation, ko: bool) -> Result<bool, &'static str> {
    match dash.accounts.iter().find(|a| !a.id.is_empty() && a.id == rec.account_id && a.provider == rec.provider && a.enabled) {
        // An inactive login can refresh during activation. An active login would launch as-is.
        Some(a) if a.is_active_local && !a.last_error.as_deref().is_some_and(login_rejected) => Ok(false),
        Some(a) if !a.is_active_local && a.has_credentials => Ok(true),
        _ => Err(pick(ko, "선택한 계정을 확인하거나 전환할 수 없습니다. 먼저 로그인하세요.", "Cannot verify or switch to the selected account. Sign in before launching.")),
    }
}

fn run_launch_check(dash: &DashboardResponse, plan: &ExecutionPlan, ko: bool) -> Result<bool, &'static str> {
    let top = plan.selected.as_ref().filter(|_| plan.ready_to_launch)
        .ok_or(pick(ko, "nocap: 실행 조건을 충족하지 못했습니다.", "nocap: Launch requirements were not met."))?;
    run_needs_switch(dash, top, ko)
}

/// `--` ends option parsing, so a prompt such as `--dangerously-skip-permissions` stays a prompt.
fn native_cli_args<'a>(bin: &str, model: Option<&'a str>, prompt: Option<&'a str>) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(4);
    if let Some(name) = model.filter(|name| !name.eq_ignore_ascii_case(bin)) { args.extend(["--model", name]); }
    if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) { args.extend(["--", p]); }
    args
}

fn cli_exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() { return code; }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() { return 128 + signal; }
    }
    1
}

async fn launch_cli(bin: &str, model: Option<&str>, prompt: Option<&str>, ko: bool) {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(native_cli_args(bin, model, prompt));
    let status = cmd.status().await.unwrap_or_else(|e| die(format!("{bin} {}: {e}", pick(ko, "실행 실패", "failed to launch"))));
    if !status.success() { std::process::exit(cli_exit_code(status)); }
}

async fn copy_prompt(cmd: &mut tokio::process::Command, prompt: &str) -> bool {
    let Ok(mut child) = cmd.stdin(std::process::Stdio::piped()).spawn() else { return false };
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(prompt.as_bytes()).await.is_ok(),
        None => false,
    };
    child.wait().await.is_ok_and(|status| status.success()) && written
}

pub async fn run_cli_smart_run(query: RoutingQuery, dry_run: bool, prompt: Option<String>, lang: &str) {
    let ko = lang == "ko";
    let dash = cli_dashboard(lang, false, false).await.unwrap_or_else(|e| die(e));
    let plan = routing::plan_execution(&dash, &query);
    let Some(top) = plan.selected.as_ref() else {
        die(routing_text(plan.blocking_reason.as_deref().unwrap_or(pick(ko, "사용 가능한 계정이 없습니다.", "No eligible account.")), ko));
    };
    let kind = top.provider;
    cli_println!("🔥 nocap #1 {}: {} [{} · {}] ({} {:.0})", pick(ko, "선택", "pick"), top.provider_name, top.label, top.tier_label, pick(ko, "점수", "score"), top.score);
    if let Some(line) = dash.accounts.iter().find(|a| a.id == top.account_id).and_then(|a| sign_in_warning(a, ko)) { cli_println!("   {line}"); }
    cli_println!("   {}: {}", pick(ko, "이유", "Reason"), top.headline);
    crate::cli_output(format_args!("{}", format_preflight(&plan, ko)));
    let switch = run_launch_check(&dash, &plan, ko);
    if dry_run {
        if plan.ready_to_launch && let Err(reason) = switch { cli_println!("   {reason}"); }
        cli_println!("   (dry-run) {}: {} · ready_to_launch={}", pick(ko, "실행 대상", "Launch target"), kind.as_str(), switch.is_ok());
        return;
    }
    if switch.unwrap_or_else(|e| die(e)) {
        if ko { cli_println!("⚡ {} 계정 자동 전환 중 → {} ...", kind.display_name(), top.label); }
        else { cli_println!("⚡ Switching {} account → {} ...", kind.display_name(), top.label); }
        let switched = switch_for_run(http(), kind, &top.account_id, lang).await.unwrap_or_else(|err|
            die(format!("❌ {} {}: {err}", kind.display_name(), pick(ko, "계정 전환 실패", "account switch failed"))));
        if !ready_after_switch(switched, &query, top) {
            die(pick(ko, "전환 후 계정 또는 한도가 변경되어 실행하지 않았습니다.", "Launch stopped because the account or quota changed during switching."));
        }
    }
    match kind {
        ProviderKind::Codex => launch_cli("codex", query.model.as_deref(), prompt.as_deref(), ko).await,
        ProviderKind::Claude => launch_cli("claude", query.model.as_deref(), prompt.as_deref(), ko).await,
        ProviderKind::Antigravity => {
            if let Some(model) = &query.model {
                if ko { cli_println!("Antigravity에서 {model} 모델을 선택하세요."); }
                else { cli_println!("Select the {model} model in Antigravity."); }
            }
            let mut failed = false;
            if let Some(p) = prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                if copy_prompt(&mut tokio::process::Command::new("pbcopy"), p).await {
                    cli_println!("{}", pick(ko, "📋 프롬프트를 클립보드에 복사했습니다 — Antigravity 앱에 Cmd+V로 붙여넣으세요.",
                        "📋 Prompt copied to the clipboard. Paste it into Antigravity with Cmd+V."));
                } else {
                    cli_eprintln!("{}", pick(ko, "프롬프트를 클립보드에 복사하지 못했습니다", "Could not copy the prompt to the clipboard"));
                    failed = true;
                }
            }
            if !tokio::process::Command::new("open").args(["-a", "Antigravity"]).status().await.is_ok_and(|s| s.success()) {
                die(pick(ko, "Antigravity 앱을 열지 못했습니다", "Could not open the Antigravity app"));
            }
            if failed { std::process::exit(1); }
        }
    }
}

#[optimize(size)]
fn mcp_tools() -> &'static Value {
    static TOOLS: OnceLock<Value> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let lang = || json!({ "type": "string", "enum": ["ko", "en"] });
        let tool = |name: &str, desc: &str, props: Value, required: &[&str], strict: bool| {
            let mut schema = json!({ "type": "object", "properties": props });
            if !required.is_empty() { schema["required"] = json!(required); }
            if strict { schema["additionalProperties"] = json!(false); }
            json!({ "name": name, "description": desc, "inputSchema": schema })
        };
        json!([
            tool("nocap_cook_order",
                "Tell the user which AI subscription account (OpenAI Codex, Claude, Antigravity) to burn first based on expiring Banked Resets, weekly reset timing, real remaining tokens, and dollar value at risk. All expiry dates are shown in the user's local timezone.",
                json!({
                    "task": { "type": "string", "enum": ["all", "coding", "agent", "refactoring", "reasoning", "writing"], "description": "Optional task type to filter the cook order." },
                    "model": { "type": "string" },
                    "duration": { "type": "integer", "minimum": 1 },
                    "fallback": { "type": "boolean", "default": false },
                    "provider": { "type": "string", "enum": ["codex", "claude", "antigravity"] },
                    "refresh": { "type": "boolean", "description": "Force-refresh live provider quotas before ranking." },
                    "lang": lang()
                }), &[], false),
            tool("nocap_status",
                "Get the full multi-account quota snapshot, Banked Reset effective expiry dates and subscription-end policies, 30-day local-timezone deadlines, and codex-reset.com global reset probability.",
                json!({ "refresh": { "type": "boolean", "description": "Force-refresh all connected accounts first." }, "lang": lang() }), &[], false),
            tool("nocap_perks",
                "List subscription perks, claim status, and regional availability.",
                json!({ "country": { "type": "string", "description": "Optional country code to preview." }, "lang": lang(), "json": { "type": "boolean", "default": false } }), &[], true),
            tool("nocap_refresh",
                "Force-sync live quotas & reset radar across all connected Codex, Claude, and Antigravity accounts, then return the updated Cook Order.",
                json!({ "lang": lang() }), &[], false),
            tool("nocap_switch",
                "Switch the active local account for Codex, Claude, or Antigravity (auto-selects top Cook Order account for that provider if account_id is omitted).",
                json!({
                    "provider": { "type": "string", "enum": ["codex", "claude", "antigravity"], "description": "Provider to switch." },
                    "account_id": { "type": "string", "description": "Optional account ID, label, or email." },
                    "lang": lang()
                }), &["provider"], true),
            tool("nocap_start_5h",
                "Start an idle 5-hour quota window timer for a specific account or all eligible idle accounts.",
                json!({ "account_id": { "type": "string", "description": "Optional account ID; omits to start all idle 5h windows." }, "lang": lang() }), &[], true),
            tool("nocap_api_credits",
                "Show monthly subscription API credit pools, remaining balances, expiry order, and local proxy URLs.",
                json!({ "lang": lang() }), &[], false),
            tool("nocap_sessions",
                "List active and recent Codex, Claude, and Antigravity coding sessions.",
                json!({ "active": { "type": "boolean" }, "json": { "type": "boolean" },
                    "provider": { "type": "string", "enum": ["codex", "claude", "antigravity"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "Maximum sessions to return (default 15)." }, "lang": lang() }), &[], true),
            tool("nocap_bots_status",
                "Read-only status of Quota-Gated Bots, built-in templates, Quota Gate dry-run simulation, redacted run history, and pending Needs You decisions.",
                json!({
                    "view": { "type": "string", "enum": ["list", "templates", "needs_you", "dry_run", "runs"], "description": "Which bots surface to inspect (default 'list')." },
                    "bot_id": { "type": "string", "description": "Bot ID or unique prefix (required for 'dry_run' and 'runs')." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "Maximum runs to return when view is 'runs' (default 15)." },
                    "json": { "type": "boolean", "default": false },
                    "lang": lang()
                }), &[], true),
        ])
    })
}

fn rpc_ok(id: Value, result: Value) -> Value { json!({ "jsonrpc": "2.0", "id": id, "result": result }) }
fn rpc_err(id: Value, code: i32, msg: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg.into() } })
}

/// `arguments` is optional, so `null` means the same as leaving it out.
fn tool_args(params: &Value) -> Value {
    params.get("arguments").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!({}))
}

async fn handle_mcp_request(req: Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return id.map(|id| rpc_err(id, -32600, "Invalid Request"));
    };
    if id.is_none() || method == "notifications/cancelled" || method.starts_with("notifications/") { return None; }
    let id = id.unwrap();
    Some(match method {
        "initialize" => rpc_ok(id, json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "nocap", "version": env!("CARGO_PKG_VERSION") }
        })),
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => rpc_ok(id, json!({ "tools": mcp_tools() })),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let args_obj = || tool_args(params);
            let lang = args.get("lang").and_then(Value::as_str).unwrap_or("en");
            let refresh = args.get("refresh").and_then(Value::as_bool).unwrap_or(false);
            let res = match tool_name {
                "nocap_perks" => match serde_json::from_value::<PerksToolArgs>(args_obj()) {
                    Ok(a) => get_perks_output(a.country.as_deref(), a.json, a.lang.as_deref().unwrap_or("en")).await,
                    Err(_) => Err("Invalid nocap_perks arguments".into()),
                },
                "nocap_cook_order" => match serde_json::from_value::<RoutingQuery>(args_obj()) {
                    Ok(query) if query.duration_mins != Some(0) => cook_output(Some(&query), false, false, refresh, lang).await.and_then(mcp_cook_text),
                    _ => Err("Invalid nocap_cook_order arguments".into()),
                },
                "nocap_status" => cook_output(None, true, false, refresh, lang).await.and_then(mcp_cook_text),
                "nocap_refresh" => cook_output(None, false, false, true, lang).await.and_then(mcp_cook_text),
                "nocap_switch" => match serde_json::from_value::<SwitchToolArgs>(args_obj()) {
                    Ok(a) => mcp_switch(a).await,
                    Err(_) => Err(pick(lang == "ko", "nocap_switch 인자가 올바르지 않습니다.", "Invalid nocap_switch arguments").into()),
                },
                "nocap_start_5h" => match serde_json::from_value::<Start5hToolArgs>(args_obj()) {
                    Ok(a) => mcp_start_5h(a).await,
                    Err(_) => Err(pick(lang == "ko", "nocap_start_5h 인자가 올바르지 않습니다.", "Invalid nocap_start_5h arguments").into()),
                },
                "nocap_api_credits" => mcp_api_credits(lang).await,
                "nocap_sessions" => match serde_json::from_value::<SessionsToolArgs>(args_obj()) {
                    Ok(a) => mcp_sessions(a).await,
                    Err(_) => Err("Invalid nocap_sessions arguments".into()),
                },
                "nocap_bots_status" => match serde_json::from_value::<bots_client::BotsStatusToolArgs>(args_obj()) {
                    Ok(a) => bots_client::mcp_bots_status(a).await,
                    Err(_) => Err("Invalid nocap_bots_status arguments".into()),
                },
                other => Err(format!("Unknown tool: {other}")),
            };
            let (text, is_error) = match res { Ok(t) => (t, false), Err(e) => (e, true) };
            rpc_ok(id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        _ => rpc_err(id, -32601, format!("Method not found: {method}")),
    })
}

/// Optional built-in MCP JSON-RPC 2.0 server over stdio (`nocap --mcp`).
pub async fn run_mcp_stdio() {
    let (mut reader, mut writer) = (tokio::io::BufReader::new(tokio::io::stdin()), tokio::io::BufWriter::new(tokio::io::stdout()));
    let (mut line, mut out_buf) = (Vec::with_capacity(1024), Vec::with_capacity(2048));
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => crate::cli_io_error(e),
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() { continue; }
        let response = match serde_json::from_slice::<Value>(trimmed) {
            Ok(req) => handle_mcp_request(req).await,
            Err(_) => Some(rpc_err(Value::Null, -32700, "Parse error")),
        };
        if let Some(resp) = response {
            out_buf.clear();
            if serde_json::to_writer(&mut out_buf, &resp).is_ok() {
                out_buf.push(b'\n');
                if let Err(e) = writer.write_all(&out_buf).await { crate::cli_io_error(e); }
                if let Err(e) = writer.flush().await { crate::cli_io_error(e); }
            }
        }
    }
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    fn account(id: &str, label: &str, email: &str) -> SwitchAccount {
        SwitchAccount {
            id: id.into(), provider: ProviderKind::Claude, label: label.into(), email: Some(email.into()),
            enabled: true, has_credentials: true, is_active_local: false, windows: Vec::new(),
        }
    }

    #[test]
    fn switch_language_reaches_activation_and_matching_errors() {
        let mut accounts = [account("one", "Work", "one@x"), account("two", "Work", "two@x"), account("off", "Other", "off@x")];
        accounts[2].enabled = false;
        for (lang, query) in [("en", "lang=en"), ("ko", "lang=ko")] {
            assert_eq!(switch_url(ProviderKind::Claude, "a/b", lang).query(), Some(query));
            for (q, ko, en) in [("missing", "찾을 수 없습니다", "No matching account"), ("Work", "여러 계정", "Multiple accounts"),
                ("off", "전환할 수 없는", "cannot be activated"), ("claude:", "입력하세요", "Enter an account")] {
                let error = find_switch_account(&accounts, q, lang).err().unwrap();
                assert!(error.contains(pick(lang == "ko", ko, en)), "{error}");
            }
        }
    }

    #[test]
    fn switch_query_prioritizes_id_then_exact_fields_then_unique_substrings() {
        let accounts = [account("a123", "Work", "One@example.test"), account("a1234", "Work 2", "two@example.test")];
        for q in ["a123", "wOrK", " Work ", "ONE@EXAMPLE.TEST"] { assert_eq!(find_switch_account(&accounts, q, "ko").unwrap().id, "a123"); }
        assert_eq!(find_switch_account(&accounts, "o@Ex", "ko").unwrap().id, "a1234");
        for q in ["@example", "123", "missing", " "] { assert!(find_switch_account(&accounts, q, "ko").is_err()); }
    }

    #[test]
    fn provider_qualifiers_disambiguate_shared_emails() {
        let email = "ai@example.com";
        let mut accounts = [account("a", "A", email), account("b", "B", email), account("c", "C", email)];
        (accounts[1].provider, accounts[2].provider) = (ProviderKind::Codex, ProviderKind::Antigravity);
        assert!(find_switch_account(&accounts, email, "ko").is_err());
        for (p, id) in [("claude", "a"), ("CODEX", "b"), ("agy", "c"), ("AntiGravity", "c")] {
            assert_eq!(find_switch_account(&accounts, &format!("{p}:{email}"), "ko").unwrap().id, id);
        }
        assert!(find_switch_account(&accounts, "claude:b", "ko").is_err() && find_switch_account(&accounts, "agy: ", "ko").is_err());
    }

    #[test]
    fn switch_query_refuses_duplicate_emails_and_labels() {
        let accounts = [account("a", "Work", "a@x"), account("b", "WORK", "A@x")];
        for q in ["Work", "a@x"] { assert!(find_switch_account(&accounts, q, "ko").err().unwrap().contains("여러")); }
    }

    #[test]
    fn antigravity_switch_query_resolves_eligible_accounts_and_routes_the_full_id() {
        let (mut agy, mut local) = (account("agy/work", "Work", "agy@example.test"), account("agy", "Work", "agy@example.test"));
        (agy.provider, local.provider, local.has_credentials) = (ProviderKind::Antigravity, ProviderKind::Antigravity, false);
        let accounts = [local, agy];
        assert!(find_switch_account(&accounts, "agy", "ko").is_err());
        let t = find_switch_account(&accounts, "AGY@example.test", "ko").unwrap();
        assert_eq!(switch_url(t.provider, &t.id, "ko").path(), "/api/accounts/agy%2Fwork/activate-antigravity");
    }

    #[tokio::test]
    async fn ordinary_switches_still_accept_responses_without_planner_fields() {
        let body = r#"{"ok":true,"activated_label":"Work","dashboard":{"accounts":[]}}"#;
        let response = || axum::http::Response::builder().body(body).unwrap().into();
        assert!(decode_switch_response::<serde::de::IgnoredAny>(response(), "en").await.is_ok());
        assert!(matches!(decode_switch_response::<Wire<Snapshot>>(response(), "en").await, Err(SwitchError::Failed(_))));
    }

    #[tokio::test]
    async fn failed_activation_responses_never_authorize_an_offline_retry() {
        for (status, body) in [(400, r#"{"error":"denied"}"#), (503, "unavailable"), (200, "invalid")] {
            let resp = axum::http::Response::builder().status(status).body(body).unwrap();
            assert!(matches!(decode_switch_response::<serde::de::IgnoredAny>(resp.into(), "ko").await, Err(SwitchError::Failed(_))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_distinguishes_unreadable_accounts_from_an_empty_installation() {
        for lang in ["en", "ko"] {
            let empty: SwitchDashboard = serde_json::from_value(json!({"accounts": []})).unwrap();
            assert!(empty.checked(lang).unwrap().accounts.is_empty());
            let unavailable: SwitchDashboard = serde_json::from_value(json!({
                "accounts": [], "recommendations": [], "account_store_unavailable": true
            })).unwrap();
            assert_eq!(unavailable.checked(lang).err(), Some(saved_accounts_error(lang)));
        }
    }

    #[test]
    fn recap_snapshot_requires_identity_fields_but_allows_null_email() {
        let mut dash = json!({
            "summary": {"monthly_cost_usd": 2.5, "monthly_cost_krw": 14500},
            "accounts": [
                {"label":"Work", "email":null, "enabled":true},
                {"label":"Archive", "email":"a@example.test", "enabled":false}
            ]
        });
        let decode = |v: &Value| decode_recap_context(&serde_json::to_vec(v).unwrap());
        let ctx = decode(&dash).unwrap();
        assert_eq!(ctx.connected_accounts, 1);
        assert_eq!(ctx.monthly_subscription_usd, 12.5);
        assert_eq!(ctx.sensitive_terms, ["Work", "a@example.test", "Archive"]);
        dash["account_store_unavailable"] = json!(true);
        assert!(decode(&dash).is_none());
        dash["account_store_unavailable"] = json!(false);
        dash["accounts"][1].as_object_mut().unwrap().remove("email").unwrap();
        assert!(decode(&dash).is_none());
        assert!(decode_recap_context(b"{}").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn native_exit_codes_preserve_success_failure_and_interrupts() {
        use std::os::unix::process::ExitStatusExt;
        for (raw, expected) in [(0, 0), (7 << 8, 7), (2, 130)] {
            assert_eq!(cli_exit_code(std::process::ExitStatus::from_raw(raw)), expected);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clipboard_requires_a_successful_write_and_exit() {
        use tokio::process::Command;
        for (script, expected) in [("test \"$(/bin/cat)\" = fixture", true), ("/bin/cat >/dev/null; exit 7", false)] {
            assert_eq!(copy_prompt(Command::new("/bin/sh").args(["-c", script]), "fixture").await, expected);
        }
        assert!(!copy_prompt(Command::new("/bin/sh").args(["-c", "exit 0"]), &"x".repeat(2_000_000)).await);
        assert!(!copy_prompt(&mut Command::new("/nonexistent/nocap-copy"), "fixture").await);
    }

    #[tokio::test]
    async fn refresh_distinguishes_done_failed_pending_and_offline() {
        use tokio::net::TcpListener;
        for (status, expected) in [(200, Refresh::Done), (500, Refresh::Failed("HTTP 500".into()))] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", socket.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (stream, _) = socket.accept().await.unwrap();
                let mut reader = tokio::io::BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("POST /api/refresh?lang=ko "));
                loop {
                    line.clear();
                    if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" { break; }
                }
                reader.get_mut().write_all(format!("HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            });
            let outcome = request_refresh(&base, "ko", Duration::from_secs(5)).await;
            tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
            assert_eq!(outcome, expected);
        }

        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        // Let the connection queue up without ever answering the request.
        assert_eq!(request_refresh(&base, "en", Duration::from_millis(100)).await, Refresh::Running);
        drop(socket);
        assert_eq!(request_refresh("http://127.0.0.1:0", "en", Duration::from_secs(2)).await, Refresh::Offline);
    }

    #[test]
    fn refresh_notes_precede_mcp_numbers_in_the_selected_language() {
        for (outcome, ko, en) in [
            (Refresh::Running, "새로고침이 아직 끝나지 않아 마지막으로 저장된 수치를 표시합니다.",
                "The refresh is still running. These are the last saved numbers."),
            (Refresh::Failed("HTTP 500".into()), "새로고침하지 못해 마지막으로 저장된 수치를 표시합니다 (HTTP 500).",
                "The refresh failed (HTTP 500). These are the last saved numbers."),
        ] {
            for (lang, expected) in [("ko", ko), ("en", en)] {
                let note = outcome.note(lang);
                assert_eq!(note.as_deref(), Some(expected));
                assert_eq!(mcp_cook_text(("50%\n".into(), note)).unwrap_err(), format!("{expected}\n50%\n"));
            }
        }
        for outcome in [Refresh::Done, Refresh::Offline] {
            assert_eq!(mcp_cook_text(("50%\n".into(), outcome.note("en"))).unwrap(), "50%\n");
        }
    }

    #[test]
    fn preflight_localizes_routing_only_for_display() {
        for detail in ["Insufficient usage history or quota data.", "Launch is currently blocked.",
            "Estimated weekly burn 5.2% in 60 min. Includes a scheduled refill. 5h capacity is estimated."] {
            let plan = ExecutionPlan {
                blocking_reason: Some("Protected capacity".into()),
                capacity_prediction: Some(routing::CapacityPrediction {
                    duration_mins: 60, interruption_risk: "low".into(), confidence: "medium".into(),
                    estimated_burn_pct: Some(5.2), detail: detail.into(),
                }),
                ..Default::default()
            };
            let ko = format_preflight(&plan, true);
            assert!(ko.contains("실행 보류 · 보호 용량") && ko.contains("60분 · 낮음 (신뢰도 보통)"));
            if detail.starts_with("Estimated") {
                assert!(ko.contains("5.2%") && ko.contains("충전") && ko.contains("5시간"));
            }
            for raw in ["min", "confidence", "Protected capacity", "low", detail] { assert!(!ko.contains(raw), "{ko}"); }
            let en = format_preflight(&plan, false);
            assert!(en.contains("Protected capacity") && en.contains("60 min · low (medium confidence)") && en.contains(detail));
            assert!(!en.chars().any(|c| ('가'..='힣').contains(&c)));
        }
        for (en, ko) in [
            ("Quota exhausted. A Banked Reset is required.", "한도 소진 · 리셋권 필요"),
            ("Quota exhausted", "한도 소진"), ("Quota unknown", "한도 확인 불가"), ("Redeem Banked Reset", "리셋권 사용"),
            ("No eligible account matches the requested task, provider and model.", "요청한 작업, 서비스, 모델에 맞는 계정이 없습니다."),
            ("high", "높음"), ("unknown", "알 수 없음"), ("custom", "custom"),
        ] {
            assert_eq!(routing_text(en, true), ko);
            assert_eq!(routing_text(en, false), en);
        }
    }

    #[tokio::test]
    async fn cook_only_allows_an_offline_retry_for_an_unreachable_daemon() {
        let response = |status, body: &'static str| Ok(axum::http::Response::builder().status(status)
            .header("content-type", "text/plain; charset=utf-8").body(body).unwrap().into());
        assert_eq!(decode_cook_response(response(200, "ready"), "en").await.unwrap().as_deref(), Some("ready"));
        for lang in ["ko", "en"] {
            let html = axum::http::Response::builder().header("content-type", "text/html").body("<html>Other app</html>").unwrap();
            let error = decode_cook_response(Ok(html.into()), lang).await.unwrap_err();
            assert!(error.contains(if lang == "ko" { "쿼터 응답" } else { "Invalid quota response" }));
            let unavailable = response(503, r#"{"account_store_unavailable":true}"#);
            assert_eq!(decode_cook_response(unavailable, lang).await.unwrap_err(),
                if lang == "ko" { "저장된 계정 정보를 읽을 수 없습니다." } else { "Could not read the saved accounts." });
        }
        for (status, body) in [(403, "forbidden"), (503, "unavailable"), (200, "  ")] {
            assert!(decode_cook_response(response(status, body), "en").await.is_err());
        }
        let client = providers::loopback_client();
        assert!(decode_cook_response(client.get("invalid").send().await, "en").await.is_err());
        // Port zero cannot host the daemon and needs no test listener.
        let unreachable = client.get("http://127.0.0.1:0/api/cook").send().await;
        assert_eq!(decode_cook_response(unreachable, "en").await.unwrap(), None);
    }

    #[test]
    fn perks_tool_lists_optional_typed_arguments() {
        let schema = &mcp_tools().as_array().unwrap().iter().find(|t| t["name"] == "nocap_perks").unwrap()["inputSchema"];
        assert_eq!((&schema["type"], schema.get("required"), &schema["additionalProperties"]), (&json!("object"), None, &json!(false)));
        assert_eq!((&schema["properties"]["country"]["type"], &schema["properties"]["lang"]["enum"], &schema["properties"]["json"]["type"]),
            (&json!("string"), &json!(["ko", "en"]), &json!("boolean")));
        let defaults: PerksToolArgs = serde_json::from_value(json!({})).unwrap();
        assert!(defaults.country.is_none() && defaults.lang.is_none() && !defaults.json);
        for invalid in [json!({"json": "true"}), json!({"country": 1}), json!({"extra": true})] {
            assert!(serde_json::from_value::<PerksToolArgs>(invalid).is_err());
        }
    }

    #[tokio::test]
    async fn timer_starts_require_confirmation_and_failures_reach_the_agent() {
        for ko in [false, true] {
            for body in ["{", r#"{"ok":false,"window_label":"Gemini","via":"api"}"#, r#"{"ok":true}"#] {
                let error = timer_confirmation(axum::http::Response::new(body).into(), ko).await.unwrap_err();
                assert!(error.contains(if ko { "확인하지 못했습니다" } else { "Could not confirm" }));
            }
            let confirmed = axum::http::Response::new(r#"{"ok":true,"window_label":"Gemini","via":"api"}"#);
            assert!(timer_confirmation(confirmed.into(), ko).await.is_ok());
            let partial = timer_report(&["Gemini".into()], &["Claude".into()], ko).unwrap_err();
            assert!(partial.contains("Gemini") && partial.contains("Claude"));
            assert!(timer_report(&[], &["Claude".into()], ko).is_err());
            assert!(timer_report(&["Gemini".into()], &[], ko).is_ok());
        }
    }

    #[test]
    fn explicit_empty_account_cannot_select_another_account_or_start_all() {
        assert!(serde_json::from_value::<Start5hToolArgs>(json!({})).unwrap().account_id.is_none());
        assert!(serde_json::from_value::<SwitchToolArgs>(json!({"provider":"codex"})).unwrap().account_id.is_none());
        let single: Start5hToolArgs = serde_json::from_value(json!({"account_id":"one"})).unwrap();
        let named: SwitchToolArgs = serde_json::from_value(json!({"provider":"codex","account_id":"업무 계정"})).unwrap();
        assert_eq!(single.account_id.as_deref(), Some("one"));
        assert_eq!(named.account_id.as_deref(), Some("업무 계정"));
        for id in [json!(""), json!("  "), Value::Null] {
            assert!(serde_json::from_value::<Start5hToolArgs>(json!({"account_id":id})).is_err());
            assert!(serde_json::from_value::<SwitchToolArgs>(json!({"provider":"codex","account_id":id})).is_err());
        }
    }

    #[tokio::test]
    async fn mcp_jsonrpc_dispatch_handles_core_methods_and_errors() {
        let init = handle_mcp_request(json!({"jsonrpc":"2.0","id":1,"method":"initialize"})).await.unwrap();
        assert_eq!((&init["id"], &init["result"]["protocolVersion"], &init["result"]["serverInfo"]["name"], &init["result"]["capabilities"]["tools"]["listChanged"]),
            (&json!(1), &json!("2024-11-05"), &json!("nocap"), &json!(false)));
        assert_eq!(handle_mcp_request(json!({"jsonrpc":"2.0","id":2,"method":"ping"})).await.unwrap()["result"], json!({}));
        let tools = handle_mcp_request(json!({"jsonrpc":"2.0","id":3,"method":"tools/list"})).await.unwrap();
        let arr = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(arr.len(), 9);
        let names: Vec<_> = arr.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in ["nocap_switch", "nocap_start_5h", "nocap_api_credits", "nocap_sessions", "nocap_bots_status"] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
        assert!(arr.iter().all(|t| t["inputSchema"]["properties"]["lang"]["enum"] == json!(["ko", "en"])));
        assert!(handle_mcp_request(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await.is_none());
        assert!(handle_mcp_request(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}})).await.is_none());
        assert!(handle_mcp_request(json!({"jsonrpc":"2.0","id":99,"method":"notifications/cancelled"})).await.is_none());
        assert_eq!(handle_mcp_request(json!({"jsonrpc":"2.0","id":4,"method":"nope"})).await.unwrap()["error"]["code"], -32601);
        assert_eq!(handle_mcp_request(json!({"jsonrpc":"2.0","id":5})).await.unwrap()["error"]["code"], -32600);
        assert_eq!(handle_mcp_request(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"missing"}})).await.unwrap()["result"]["isError"], true);
        for (name, args) in [
            ("nocap_perks", json!({"extra":1})),
            ("nocap_switch", json!({})),
            ("nocap_switch", json!({"provider":"invalid"})),
            ("nocap_start_5h", json!({"unknown":true})),
            ("nocap_sessions", json!({"limit":"bad"})),
            ("nocap_bots_status", json!({"extra":true})),
            ("nocap_bots_status", json!({"view":"dry_run"})),
            ("nocap_bots_status", json!({"limit":99})),
        ] {
            let r = handle_mcp_request(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}})).await.unwrap();
            assert_eq!(r["result"]["isError"], true, "{name} {args}");
        }
    }

    #[test]
    fn saved_balances_include_ready_keys_without_exposing_account_names() {
        let mut snap = PersistedStore::default();
        snap.accounts.push(serde_json::from_value(json!({
            "id":"test", "label":"private label", "provider":"codex", "source":"manual",
            "enabled":true, "plan":"Pro 500", "claimed_perks":["openai_api_credits"]
        })).unwrap());
        snap.api_credit_vaults.insert("test".into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
        let text = saved_api_credits_text(&snap, "en");
        assert!(text.contains("saved balances") && text.contains("Ready keys: 1") && text.contains("Remaining: $500.00"), "{text}");
        assert!(!text.contains("private label"));
        assert!(saved_api_credits_text(&snap, "ko").contains("준비된 키: 1"));
    }

    #[test]
    fn api_env_exports_include_gemini_and_formatters_work() {
        let tok = "nocap_local_0123456789abcdef0123456789abcdef";
        let (env_out, base) = (format_api_env_exports(tok), server_url());
        for line in [
            format!("export OPENAI_BASE_URL=\"{base}/v1\""),
            format!("export OPENAI_API_KEY=\"{tok}\""),
            format!("export ANTHROPIC_BASE_URL=\"{base}/v1/anthropic\""),
            format!("export ANTHROPIC_API_KEY=\"{tok}\""),
            format!("export GEMINI_BASE_URL=\"{base}\""),
            format!("export GOOGLE_GEMINI_BASE_URL=\"{base}\""),
            format!("export GEMINI_API_KEY=\"{tok}\""),
        ] { assert!(env_out.lines().any(|l| l == line), "missing: {line}"); }

        assert_eq!(parse_provider_arg("AGY").unwrap(), ProviderKind::Antigravity);
        assert!(parse_provider_arg("unknown").is_err());
        assert_eq!(start_5h_url("acc/1", "ko").path(), "/api/accounts/acc%2F1/start-5h");

        let credits = format_api_credits_text(&json!({
            "ready_key_count": 2, "total_remaining_ready_usd": 42.5, "total_monthly_allowance_usd": 100.0,
            "accounts": [{"cook_rank": 1, "provider_name": "Gemini", "tier_label": "Ultra", "spent_usd": 7.5, "monthly_allowance_usd": 50.0, "days_until_expiry": 4, "has_key": true, "key_hint": "AIza...9"}]
        }), "en");
        assert!(credits.contains("Ready keys: 2") && credits.contains("$42.50") && credits.contains("Gemini") && credits.contains("[AIza...9]"));

    }

    #[test]
    fn filtered_sessions_can_fill_a_page_even_when_the_other_providers_are_newer() {
        for limit in [1, 15, 30, 50] {
            for filter in ["--provider claude", "--active", "--provider claude --active"] {
                let words = format!("{filter} --limit {limit}");
                let args = parse_sessions_args(&words.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).unwrap();
                let fetched = session_fetch_limit(&args);
                assert!((50..=200).contains(&fetched) && fetched / 3 >= limit, "{words}");
            }
        }
        assert_eq!(session_fetch_limit(&parse_sessions_args(&[]).unwrap()), 15);
    }

    #[test]
    fn sessions_filter_before_limiting_and_only_emit_structural_fields() {
        let args = |s: &str| parse_sessions_args(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        let mut options = args("--active --provider claude --limit 1 --json").unwrap();
        let rows = [("codex", "active"), ("claude", "idle"), ("claude", "active"), ("claude", "active")]
            .into_iter().enumerate().map(|(i, (provider, status))| serde_json::from_value(json!({
                "id": format!("s{i}"), "provider": provider, "status": status, "updated_at": timestamp(1),
                "message_count": 2, "model": "synthetic-model", "title": "private title",
                "last_user_message": "private user", "last_assistant_message": "private assistant",
                "live_activity": "private activity", "messages": [{"text": "private body"}], "cwd": "private path"
            })).unwrap()).collect::<Vec<SessionRow>>();
        let out = format_sessions(&rows, &options).unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed, json!([{"id":"s2", "provider":"claude", "status":"active", "updated_at": timestamp(1),
            "message_count":2, "model":"synthetic-model"}]));
        options.json = false;
        let text = format_sessions(&rows, &options).unwrap();
        assert!(text.contains("active: 1") && text.contains("s2") && !text.contains("private"));
        assert!(format_sessions(&[], &args("--lang ko").unwrap()).unwrap().contains("없습니다"));
        for raw in ["--limit 0", "--limit 51", "--limit many", "--provider", "--provider invalid", "--messages"] {
            assert!(args(raw).is_err());
        }
    }

    #[test]
    fn perks_cli_validates_country_language_and_flags() {
        let parse = |s: &str| {
            let args: Vec<_> = s.split_whitespace().map(str::to_owned).collect();
            crate::parse_perks_args(&args).map(|(code, json, lang)| (code, json, lang.to_owned()))
        };
        assert_eq!(parse("--lang ko --country gb --json"), Ok((Some("UK"), true, "ko".into())));
        for bad in ["--country", "--country zz", "--country --json", "--lang", "--lang jp", "--extra", "KR"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn perks_reports_preserve_claims_and_localize_without_account_labels_or_emails() {
        let account = serde_json::from_value(json!({
            "id": "fixture-id", "provider": "antigravity", "source": "manual", "enabled": true,
            "plan": "Pro", "label": "private fixture", "email": "fixture@example.invalid", "claimed_perks": ["google_api_credits"]
        })).unwrap();
        let mut snap = PersistedStore { default_country: Some("KR".into()), accounts: vec![account], ..Default::default() };
        let report = PerksReport::resolve(&snap, Some("US"), "en");
        let data = json!(&report);
        assert_eq!((&data["default_country"], &data["resolved_default_country"], &data["accounts"][0]["account_id"]), (&json!("KR"), &json!("KR"), &json!("fixture-id")));
        assert_eq!((&data["accounts"][0]["perks"]["effective_country"], &data["accounts"][0]["perks"]["country_source"]), (&json!("US"), &json!("override")));
        let en = report.text(&snap, Some("US"), "en");
        assert!(en.contains("Region US") && en.contains("[Available] Google API credits"));
        snap.accounts[0].claimed_perks.clear();
        let ko = PerksReport::resolve(&snap, None, "ko").text(&snap, None, "ko");
        assert!(ko.contains("지역 KR") && ko.contains("미신청 API 크레딧"));
        for out in [en, ko, data.to_string()] { assert!(!out.contains("private fixture") && !out.contains("fixture@example.invalid")); }
    }

    #[test]
    fn cli_and_mcp_perks_json_anonymizes_email_derived_account_ids() {
        let acc: AccountRecord = serde_json::from_value(json!({
            "id": "antigravity-local-jane-doe-fixture-invalid", "provider": "antigravity", "source": "local_auto",
            "label": "Jane Doe", "email": "jane.doe@fixture.invalid", "plan": "Google AI Ultra (30 TB)", "enabled": true
        })).unwrap();
        let mut report = PerksReport::resolve(&PersistedStore { default_country: Some("KR".into()), accounts: vec![acc], ..Default::default() }, None, "ko");
        anonymize_perks_report_ids(&mut report);
        let s = serde_json::to_string(&report).unwrap();
        assert_eq!(report.accounts[0].account_id, "google_ultra_20x-1");
        assert!(!s.contains("jane") && !s.contains("fixture") && !s.contains("Jane Doe"));
    }

    fn timestamp(day: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(2035, 1, day, 12, 0, 0).unwrap()
    }

    fn dashboard(provider: ProviderKind) -> DashboardResponse {
        let (cutoff, id) = (provider == ProviderKind::Claude, provider.as_str());
        let days = if cutoff { 2 } else { 10 };
        let banked = BankedResetCredit {
            id: "grant".into(), label: "Banked A".into(), expires_at: Some(timestamp(25)), source: "manual".into(),
            grant_id: None, usable_now: None, use_requires_limit: None, effective_expires_at: cutoff.then(|| timestamp(3)),
            cutoff_by_subscription: Some(cutoff), clears: vec![],
            survival_policy: Some(if cutoff { "forfeited_on_cancel" } else { "survives_on_resubscribe" }.into()),
        };
        let account = PublicAccount {
            id: id.into(), provider, provider_name: provider.display_name().into(), source: AccountSource::Manual,
            label: "Fixture".into(), email: None, external_account_id: None, plan: None, native_app_note: String::new(),
            preferred_browser: None, task_tags: vec![], next_renewal_iso: None, renewal_days_left: Some(days),
            billing: BillingInfo { auto_renew: false, manual_promo_credits_usd: cutoff.then_some(2.0), ..Default::default() },
            banked_resets: vec![banked], earliest_banked_expiry_hours: None, windows: vec![], session_5h_mode: None,
            extra_credits_balance: (!cutoff).then_some(5.0),
            token_estimate: TokenEstimate {
                tier_label: "Plan".into(), effective_monthly_usd: 0.0, price_inferred: false, weekly_capacity_tokens: 0,
                remaining_weekly_tokens: None, banked_reset_tokens: 0, total_available_tokens: None,
                remaining_weekly_value_usd: None, banked_reset_value_usd: 0.0, total_available_value_usd: None,
                expiring_banked_7d_count: 0, expiring_banked_7d_tokens: 0, expiring_banked_7d_value_usd: 0.0,
                daily_burn_target_usd: None, actual_7d_tokens: None, estimation_source: String::new(), burn_pace: None, burn_plan: None,
            },
            perks: AccountPerksSummary::default(), api_credit_vault: None, last_synced_at: None, last_error: None,
            has_credentials: false, is_active_local: false, is_active_api_credit: false, enabled: true, burn_score: 0.0, burn_reasons: vec![],
        };
        let rec = BurnRecommendation {
            rank: 1, account_id: id.into(), provider, provider_name: account.provider_name.clone(), label: account.label.clone(),
            email: None, tier_label: account.token_estimate.tier_label.clone(), native_app_note: String::new(),
            task_tags: vec![], score: 0.0, urgency: String::new(), headline: String::new(), action_tip: String::new(),
            reasons: vec![], session_remaining: None, session_5h_mode: None, weekly_remaining: Some(50.0),
            remaining_weekly_tokens: None, total_available_tokens: None, remaining_weekly_value_usd: None,
            total_available_value_usd: None, banked_count: 1, earliest_banked_expiry_hours: None, renewal_days_left: Some(days),
            auto_renew: false, subscription_cutoff_risk: cutoff, surviving_banked_count: usize::from(!cutoff),
            protected_pct: 0.0, eligible_remaining_pct: None, policy_note: None,
        };
        DashboardResponse {
            generated_at: timestamp(1),
            summary: DashboardSummary {
                total_accounts: 1, total_banked_resets: 1, expiring_banked_resets_72h: usize::from(cutoff),
                expiring_banked_resets_7d: usize::from(cutoff), upcoming_renewals_7d: 0, ending_subscriptions_7d: usize::from(cutoff),
                ending_subscriptions_14d: 1, total_remaining_tokens: 0, total_banked_tokens: 0, total_available_tokens: 0,
                total_remaining_weekly_value_usd: 0.0, total_available_value_usd: 0.0, monthly_cost_krw: 0.0, monthly_cost_usd: 0.0,
            },
            recommendations: vec![rec],
            timeline: vec![TimelineEvent {
                id: "end".into(), kind: "subscription_end".into(), at: timestamp(1 + days as u32), days_from_now: days as f64,
                provider: Some(provider), account_id: Some(id.into()), account_label: account.label.clone(), title: "End".into(),
                detail: "Policy".into(), urgent: cutoff, nominal_at: None, value_usd: None, tokens: None, remaining_percent: None,
                policy_tag: Some(if cutoff { "forfeit_on_cancel" } else { "survives_on_resubscribe" }.into()), policy_note: None,
            }],
            accounts: vec![account], news: NewsSnapshot::default(), promo_events: vec![], notifications: NotificationSettings::default(),
            auto_start_5h: AutoStart5hSettings::default(), auto_redeem_banked: AutoRedeemBankedSettings::default(),
            auto_failover: AutoFailoverSettings::default(),
            keep_awake_for_banked_redeem: false, auto_failover_codex: false, menu_bar_mode: String::new(), sync_interval_mins: 5,
            service_status: vec![], default_country: None, resolved_default_country: "OTHER".into(),
            active_api_accounts: std::collections::HashMap::new(), api_credit_summaries: vec![],
            unread_notifications_count: 0, protected_capacity: vec![],
            bots_active_runs: None, bots_pending_needs_you: None,
        }
    }

    #[test]
    fn dry_run_and_launch_require_a_login_even_when_manual_quota_is_full() {
        let mut dash = dashboard(ProviderKind::Codex);
        dash.recommendations[0].weekly_remaining = Some(100.0);
        let plan = routing::plan_execution(&dash, &RoutingQuery::default());
        assert!(plan.ready_to_launch);
        assert!(run_launch_check(&dash, &plan, false).is_err());
        dash.accounts[0].source = AccountSource::OAuth;
        dash.accounts[0].is_active_local = true;
        assert_eq!(run_launch_check(&dash, &plan, false), Ok(false));
        dash.accounts[0].has_credentials = true;
        dash.accounts[0].last_error = Some("HTTP 401 Unauthorized".into());
        assert!(run_launch_check(&dash, &plan, true).is_err());
        dash.accounts[0].last_error = Some("HTTP 429 Too Many Requests".into());
        assert_eq!(run_launch_check(&dash, &plan, false), Ok(false));
        dash.recommendations[0].weekly_remaining = Some(0.0);
        let plan = routing::plan_execution(&dash, &RoutingQuery::default());
        assert!(run_launch_check(&dash, &plan, true).is_err());
    }

    #[test]
    fn run_rechecks_the_selected_account_in_the_activation_response() {
        let mut dash = dashboard(ProviderKind::Codex);
        let target = dash.recommendations[0].clone();
        let query = RoutingQuery::default();
        let activation = |d: &DashboardResponse, unavailable: bool| {
            let mut response = json!({"ok":true,"activated_label":"Fixture","dashboard":d});
            if unavailable { response["dashboard"]["account_store_unavailable"] = json!(true); }
            let raw = response.to_string();
            let result: SwitchResult<Wire<Snapshot>> = serde_json::from_str(&raw).unwrap();
            dashboard_from_snapshot(result.dashboard.unwrap().0, "ko")
        };
        let ready = |d: &DashboardResponse| ready_after_switch(activation(d, false).unwrap(), &query, &target);
        dash.accounts[0].source = AccountSource::OAuth;
        dash.accounts[0].has_credentials = true;
        assert!(!ready(&dash));
        dash.accounts[0].is_active_local = true;
        assert!(ready(&dash));
        assert_eq!(activation(&dash, true).err(), Some(saved_accounts_error("ko")));
        dash.accounts[0].last_error = Some("HTTP 401".into());
        assert!(!ready(&dash));
        dash.accounts[0].last_error = None;
        let other = dashboard(ProviderKind::Claude);
        dash.accounts.extend(other.accounts);
        dash.recommendations.extend(other.recommendations);
        dash.recommendations[0].weekly_remaining = Some(0.0);
        assert!(!ready(&dash));
        dash.recommendations.remove(0);
        assert!(!ready(&dash));
    }

    #[test]
    fn run_switches_only_to_an_enabled_credentialed_inactive_row() {
        let mut dash = dashboard(ProviderKind::Claude);
        let rec = &dash.recommendations[0];
        assert!(run_needs_switch(&dash, rec, false).is_err());
        dash.accounts[0].has_credentials = true;
        assert_eq!(run_needs_switch(&dash, rec, false), Ok(true));
        dash.accounts[0].is_active_local = true;
        assert_eq!(run_needs_switch(&dash, rec, false), Ok(false));
        dash.accounts[0].enabled = false;
        assert!(run_needs_switch(&dash, rec, false).is_err());
        dash.accounts.clear();
        assert!(run_needs_switch(&dash, rec, false).is_err());
    }

    #[test]
    fn task_mismatch_stays_unmatched_across_text_bar_and_telegram() {
        let mut dash = dashboard(ProviderKind::Codex);
        dash.recommendations[0].task_tags = vec!["coding".into()];
        let task = Some("writing");
        assert!(select_cook_for_telegram(&dash, task).selected.is_none());
        assert!(format_cook_order_text(&dash, task, "en").contains("No available accounts"));
        assert_eq!(format_status_bar_text(&dash, task), "[nocap: no match]");
        assert_eq!(format_online_status_bar(&json!(&dash), task).unwrap(), "[nocap: no match]");
        assert!(select_cook_for_telegram(&dash, Some(" Coding ")).ready_to_launch);
        let query = RoutingQuery { allow_fallback: true, ..task_query(task) };
        assert!(format_status_bar(&dash, &query).contains("fallback"));
        assert!(format_cook_order(&dash, &query, "en").contains("fallback"));
    }

    #[test]
    fn routing_flags_do_not_leak_into_the_prompt() {
        let parse = |s: &str| parse_routing_args(&s.split_whitespace().map(str::to_owned).collect::<Vec<_>>(), None);
        let (q, prompt) = parse("--dry-run --task coding --model opus --duration 60 --fallback -- review changes").unwrap();
        assert_eq!(prompt.as_deref(), Some("review changes"));
        assert_eq!((q.task.as_deref(), q.model.as_deref(), q.duration_mins), (Some("coding"), Some("opus"), Some(60)));
        assert!(q.allow_fallback);
        assert!(parse("--model gemini --duration 45").unwrap().1.is_none());
        for raw in ["--duration", "--duration 0", "--duration 5h", "--task --fallback", "--model", "--provider bad"] {
            assert!(parse(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn launched_prompts_cannot_be_parsed_as_cli_flags() {
        for prompt in ["--dangerously-skip-permissions", "-c model=x", "review changes"] {
            assert_eq!(native_cli_args("claude", Some("opus"), Some(prompt)), ["--model", "opus", "--", prompt]);
            assert_eq!(native_cli_args("codex", None, Some(prompt)), ["--", prompt]);
        }
        assert_eq!(native_cli_args("codex", Some("gpt-5"), Some("  ")), ["--model", "gpt-5"]);
        assert!(native_cli_args("claude", Some("Claude"), None).is_empty());
    }

    #[test]
    fn daemon_urls_share_the_configured_server_port() {
        let base = server_url();
        assert_eq!(base, format!("http://127.0.0.1:{}", crate::server_port()));
        for url in [switch_url(ProviderKind::Codex, "a", "ko"), start_5h_url("a", "en")] {
            assert!(url.as_str().starts_with(&format!("{base}/api/")));
        }
        assert!(format_api_credits_text(&json!({}), "en")
            .contains(&format!("OpenAI={base}/v1 | Anthropic={base}/v1/anthropic | Gemini={base}")));
    }

    #[test]
    fn online_snapshot_preserves_model_preflight_and_risk_in_both_formats() {
        let mut dash = dashboard(ProviderKind::Antigravity);
        dash.accounts[0].windows = serde_json::from_value(json!([
            {"id":"gemini-weekly","label":"Gemini Weekly (7d)","remaining_percent":0.0,"window_seconds":604800},
            {"id":"3p-weekly","label":"Claude (3P) Weekly (7d)","remaining_percent":75.0,"window_seconds":604800}
        ])).unwrap();
        let est = &mut dash.accounts[0].token_estimate;
        est.weekly_capacity_tokens = 1000;
        est.burn_pace = Some(BurnPace {
            avg_daily_tokens: 100, required_daily_tokens: 80, projected_waste_tokens: 0,
            projected_days_to_empty: None, status: "on_track".into(), daily_history: vec![],
        });
        let online = routing_dashboard(&json!(&dash)).unwrap();
        assert_eq!(online.generated_at, dash.generated_at);
        let query = RoutingQuery { model: Some("opus".into()), duration_mins: Some(60), ..Default::default() };
        let bar = format_status_bar(&online, &query);
        assert!(bar.contains("AGY 75%") && bar.contains("60m risk low"), "{bar}");
        let text = format_cook_order(&online, &query, "en");
        assert!(text.contains("Claude") && text.contains("Interruption risk"));
        assert_eq!(text, format_cook_order(&dash, &query, "en"));
        assert!(routing_dashboard(&json!({"accounts":[]})).is_none());
    }

    #[test]
    fn dashboard_decoding_fails_closed_and_skips_unlisted_fields() {
        let mut dash = dashboard(ProviderKind::Claude);
        dash.accounts[0].email = Some("private@example.invalid".into());
        dash.accounts[0].token_estimate.burn_pace = Some(BurnPace {
            avg_daily_tokens: 1, required_daily_tokens: 2, projected_waste_tokens: 3,
            projected_days_to_empty: None, status: "on_track".into(), daily_history: vec![],
        });
        let good = json!(&dash);
        let decode = |v: &Value| decode_dashboard(v.to_string().as_bytes(), "en");
        let got = decode(&good).unwrap();
        assert_eq!((got.generated_at, got.accounts[0].email.as_deref()), (dash.generated_at, None));
        assert_eq!(got.accounts[0].token_estimate.burn_pace.as_ref().unwrap().status, "on_track");
        for part in ["summary", "recommendations"] { assert_eq!(json!(&got)[part], good[part], "{part}"); }

        let edited = |ptr: &str, to: Option<Value>| {
            let (mut v, (parent, key)) = (good.clone(), ptr.rsplit_once('/').unwrap());
            let row = v.pointer_mut(parent).unwrap().as_object_mut().unwrap();
            if let Some(to) = to { row.insert(key.into(), to); } else { row.remove(key); }
            decode(&v).err()
        };
        let incomplete = Some("Incomplete dashboard response");
        assert_eq!(edited("/account_store_unavailable", Some(json!(true))), Some(saved_accounts_error("en")));
        assert_eq!(edited("/account_store_unavailable", Some(json!(false))), None);
        for ptr in ["/generated_at", "/summary", "/summary/monthly_cost_usd", "/accounts", "/accounts/0/enabled", "/accounts/0/windows",
            "/accounts/0/token_estimate", "/accounts/0/token_estimate/tier_label", "/accounts/0/token_estimate/burn_pace/status",
            "/recommendations", "/recommendations/0/score"]
        {
            for to in [None, Some(Value::Null), Some(json!({}))] { assert_eq!(edited(ptr, to), incomplete, "{ptr}"); }
        }
        for to in [None, Some(Value::Null)] { assert_eq!(edited("/news", to), incomplete); }
        for ptr in ["/accounts/0/plan", "/accounts/0/session_5h_mode", "/accounts/0/token_estimate/burn_pace", "/recommendations/0/policy_note"] {
            for to in [None, Some(Value::Null)] { assert_eq!(edited(ptr, to), None, "{ptr}"); }
        }
        assert_eq!(edited("/accounts/0/plan", Some(json!(1))), incomplete);
        // Another daemon version may change or drop data the CLI never reads.
        for ptr in ["/timeline", "/promo_events", "/added_later", "/accounts/0/perks", "/accounts/0/email"] {
            for to in [None, Some(json!([1, "x"]))] { assert_eq!(edited(ptr, to), None, "{ptr}"); }
        }
        for body in ["null", "[]", "{}"] { assert_eq!(decode_dashboard(body.as_bytes(), "en").err(), incomplete, "{body}"); }
        let text = good.to_string();
        let mut bad_utf8 = text.replace("private@", "\u{7f}").into_bytes();
        *bad_utf8.iter_mut().find(|b| **b == 0x7f).unwrap() = 0xff;
        for body in [&b""[..], &text.as_bytes()[..text.len() - 1], format!("{text}x").as_bytes(), &bad_utf8] {
            assert_eq!(decode_dashboard(body, "en").err(), Some("Invalid dashboard response"));
        }
    }

    #[test]
    fn dashboard_decoding_keeps_every_planner_field() {
        let mut want = json!(&dashboard(ProviderKind::Codex));
        for (ptr, fields) in [
            ("/accounts/0", json!({"plan": "Max", "preferred_browser": "firefox", "next_renewal_iso": "2035-01-10", "earliest_banked_expiry_hours": 12.5,
                "session_5h_mode": "capped", "last_synced_at": "2035-01-01T12:00:00Z", "last_error": "HTTP 401", "has_credentials": true,
                "is_active_local": true, "is_active_api_credit": true, "burn_score": 9.5, "burn_reasons": ["r"]})),
            ("/accounts/0/token_estimate", json!({"remaining_weekly_tokens": 5, "total_available_tokens": 7, "remaining_weekly_value_usd": 1.5,
                "total_available_value_usd": 2.5, "daily_burn_target_usd": 3.5, "actual_7d_tokens": 8, "burn_pace": {"avg_daily_tokens": 1,
                "required_daily_tokens": 2, "projected_waste_tokens": 3, "projected_days_to_empty": 2.5, "status": "s",
                "daily_history": [{"date": "2035-01-01", "tokens": 7}]}})),
            ("/recommendations/0", json!({"session_remaining": 33.5, "session_5h_mode": "capped", "remaining_weekly_tokens": 1,
                "total_available_tokens": 2, "remaining_weekly_value_usd": 3.5, "total_available_value_usd": 4.5,
                "earliest_banked_expiry_hours": 5.5, "eligible_remaining_pct": 30.5, "policy_note": "p"})),
        ] { want.pointer_mut(ptr).unwrap().as_object_mut().unwrap().extend(fields.as_object().unwrap().clone()); }
        let got = json!(&decode_dashboard(want.to_string().as_bytes(), "en").unwrap());
        for part in ["accounts", "recommendations"] {
            for (key, value) in want[part][0].as_object().unwrap() {
                if ["perks", "api_credit_vault", "email", "external_account_id"].contains(&key.as_str()) { continue; }
                assert!(!value.is_null(), "{part}.{key} needs a fixture value");
                assert_eq!(&got[part][0][key], value, "{part}.{key}");
            }
        }
    }

    #[test]
    fn status_bar_prefers_the_active_account_until_it_is_empty() {
        let claude = |id: &str, pct: f64, active: bool| {
            let mut acc = dashboard(ProviderKind::Claude).accounts.remove(0);
            (acc.id, acc.is_active_local) = (id.into(), active);
            acc.windows = serde_json::from_value(json!([{"id": "seven_day", "label": "Weekly (7d)", "remaining_percent": pct, "window_seconds": 604800}])).unwrap();
            acc
        };
        let check = |rows: Vec<PublicAccount>, shown: u32| {
            let mut dash = dashboard(ProviderKind::Codex);
            dash.accounts.extend(rows);
            assert_eq!(format_status_bar_text(&dash, None), format!("[#1 CDX 50% · CLD {shown}%]"));
        };
        for (pct, shown) in [(40.0, 40), (35.0, 35), (1.0, 95)] { check(vec![claude("backup", 95.0, false), claude("active", pct, true)], shown); }
        check(vec![claude("a", 40.0, false), claude("b", 60.0, false)], 60);
        let mut disabled = claude("off", 80.0, true);
        disabled.enabled = false;
        check(vec![disabled, claude("on", 40.0, false)], 40);
        let mut elapsed = claude("elapsed", 5.0, true);
        elapsed.windows[0].resets_at = Some(timestamp(1)); // The snapshot's own time, not the wall clock.
        check(vec![elapsed], 100);
    }

    #[test]
    fn null_tool_arguments_mean_no_arguments() {
        for params in [json!(null), json!({}), json!({"arguments": null})] {
            assert_eq!(tool_args(&params), json!({}));
            assert!(serde_json::from_value::<RoutingQuery>(tool_args(&params)).is_ok());
        }
        assert_eq!(tool_args(&json!({"arguments": {"lang": "ko"}})), json!({"lang": "ko"}));
    }

    #[cfg(unix)]
    #[test]
    fn offline_lock_creates_the_data_dir_and_is_exclusive() {
        let root = std::env::temp_dir().join(format!("nocap-lock-{}", uuid::Uuid::new_v4()));
        let dir = root.join("nested");
        let held = lock_data_dir(&dir, false).unwrap();
        assert!(lock_data_dir(&dir, false).is_err());
        drop(held);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn status_bars_use_aggregate_weekly_and_omit_scoped_only_accounts() {
        let mut dash = dashboard(ProviderKind::Claude);
        dash.recommendations.clear();
        dash.accounts[0].windows = serde_json::from_value(json!([
            {"id": "seven_day_overage_included", "label": "Fable Weekly", "remaining_percent": 0.0, "window_seconds": 604800},
            {"id": "seven_day", "label": "Weekly (7d)", "remaining_percent": 96.0, "window_seconds": 604800}
        ])).unwrap();
        for (trunc, expected) in [(false, "[CLD 96%]"), (true, "[nocap: no accounts]")] {
            if trunc { dash.accounts[0].windows.truncate(1); dash.accounts[0].windows[0].label = "Weekly (7d)".into(); }
            assert_eq!(format_status_bar_text(&dash, None), expected);
            assert_eq!(format_online_status_bar(&json!(&dash), None).as_deref(), Some(expected));
        }
    }

    #[test]
    fn online_status_bar_falls_back_from_null_weekly_to_session_remaining() {
        let mut dash = dashboard(ProviderKind::Codex);
        (dash.recommendations[0].weekly_remaining, dash.recommendations[0].session_remaining) = (None, Some(37.0));
        let value = json!(dash);
        assert!(value["recommendations"][0]["weekly_remaining"].is_null());
        assert_eq!(format_online_status_bar(&value, None).as_deref(), Some("[#1 CDX 37%]"));
        assert_eq!(format_status_bar_text(&dash, None), "[#1 CDX 37%]");
    }

    #[test]
    fn rejected_logins_warn_on_all_cook_rows_and_in_the_account_list() {
        let mut dash = dashboard(ProviderKind::Claude);
        for provider in [ProviderKind::Codex, ProviderKind::Antigravity] {
            let other = dashboard(provider);
            dash.accounts.extend(other.accounts);
            dash.recommendations.extend(other.recommendations);
        }
        let bar = format_status_bar_text(&dash, None);
        for (lang, short, prefix) in [
            ("en", "Sign-in expired · reconnect it in nocap", "Sign-in expired"),
            ("ko", "로그인 만료 · nocap에서 다시 연결하세요", "로그인 만료"),
        ] {
            let tm = fmt_local_time(timestamp(1), lang == "ko");
            let dated = if lang == "ko" { format!("로그인 만료 · {tm} 기준 수치 · nocap에서 다시 연결하세요") }
                else { format!("Sign-in expired · numbers from {tm} · reconnect it in nocap") };
            for (synced, expected) in [(None, short), (Some(timestamp(1)), dated.as_str())] {
                for acc in &mut dash.accounts {
                    acc.last_synced_at = synced;
                    acc.last_error = Some("Claude API HTTP 401 Unauthorized".into());
                }
                let cook = format_cook_order_text(&dash, None, lang);
                let full = format_full_status_text(&dash, lang);
                assert_eq!(cook.matches(expected).count(), 3, "{cook}");
                assert_eq!(full.matches(expected).count(), 6, "{full}");
                assert!(!cook.contains("HTTP 401") && !full.contains("HTTP 401"));
                assert_eq!(format_status_bar_text(&dash, None), bar);
            }
            for acc in &mut dash.accounts { acc.last_error = Some("HTTP 503".into()); }
            assert!(!format_cook_order_text(&dash, None, lang).contains(prefix));
            assert!(!format_full_status_text(&dash, lang).contains(prefix));
        }
    }

    #[test]
    fn past_resets_hide_the_stale_percentage_and_subscription_days_have_a_direction() {
        let mut dash = dashboard(ProviderKind::Claude);
        let past = Utc::now() - chrono::Duration::hours(1);
        dash.accounts[0].windows.push(QuotaWindow {
            id: "five_hour".into(), label: "Session".into(), remaining_percent: Some(0.0), used_percent: Some(100.0),
            window_seconds: Some(18_000), resets_at: Some(past), extra_note: None,
        });
        for (lang, due, ended, today, future) in [
            ("en", "reset due, new balance at the next sync", " [Ended 3d ago]", " [Ends today]", " [Ends D-3]"),
            ("ko", "리셋 시각 지남 · 다음 동기화에서 확인", " [구독 종료됨 · 3일 지남]", " [오늘 구독 종료]", " [구독 종료 D-3]"),
        ] {
            let ko = lang == "ko";
            let status = format_full_status_text(&dash, lang);
            let expected = format!("- Session: {due} ({})", fmt_local_time(past, ko));
            assert!(status.lines().any(|l| l.trim() == expected), "{status}");
            assert_eq!(subscription_end_tag(false, Some(-3), ko), ended);
            assert_eq!(subscription_end_tag(false, Some(0), ko), today);
            assert_eq!(subscription_end_tag(false, Some(3), ko), future);
            assert_eq!(subscription_end_tag(true, Some(-3), ko), "");
        }
        dash.accounts[0].windows[0].resets_at = Some(Utc::now() + chrono::Duration::seconds(50));
        for (lang, soon) in [("en", "- Session: 0% (resets in under a minute · "), ("ko", "- Session: 0% (곧 초기화 · ")] {
            let status = format_full_status_text(&dash, lang);
            assert!(status.lines().any(|l| l.trim().starts_with(soon)), "{status}");
        }
    }

    #[test]
    fn local_time_uses_the_zone_at_the_displayed_date() {
        use chrono::TimeZone;
        for month in [1, 7] {
            let dt = Utc.with_ymd_and_hms(2030, month, 15, 12, 0, 0).unwrap();
            let tz = advisor::local_tz_short_for_offset(dt.with_timezone(&Local).offset().local_minus_utc());
            for ko in [false, true] { assert!(fmt_local_time(dt, ko).ends_with(&format!(" {tz}"))); }
        }
    }

    #[test]
    fn ultra_status_and_cook_show_weekly_only_in_both_languages() {
        let mut dash = dashboard(ProviderKind::Claude);
        dash.accounts[0].token_estimate.tier_label = "Ultra · $200".into();
        (dash.accounts[0].session_5h_mode, dash.recommendations[0].session_5h_mode) = (Some(Session5hMode::WeeklyOnly), Some(Session5hMode::WeeklyOnly));
        for (lang, tag, reason) in [("en", "No 5h cap", "No 5h limit · weekly cap only"), ("ko", "5h 제한 없음", "5h 제한 없음 · 주간 한도만 적용")] {
            let status = format_full_status_text(&dash, lang);
            assert!(status.lines().any(|l| l.starts_with("• Fixture") && l.contains("Ultra · $200") && l.contains(tag)));
            assert!(format_cook_order_text(&dash, None, lang).contains(reason));
        }
    }

    #[test]
    fn empty_cook_order_distinguishes_task_filter_from_unavailable_quota() {
        let mut dash = dashboard(ProviderKind::Claude);
        assert!(format_cook_order_text(&dash, Some("writing"), "ko").contains("‘writing’ 작업에 맞는"));
        dash.recommendations.clear();
        let empty = format_cook_order_text(&dash, None, "ko");
        assert!(empty.contains("즉시 사용 가능한 계정이 없습니다") && !empty.contains("5h"));
    }

    #[test]
    fn calendar_renewal_preserves_the_billing_day_even_east_of_utc_plus_eleven() {
        let mut dash = dashboard(ProviderKind::Codex);
        dash.timeline[0].kind = "renewal".into();
        dash.timeline[0].at = timestamp(1);
        assert!(format_full_status_text(&dash, "en").contains("End (Mon, Jan 01)"));
        assert!(format_full_status_text(&dash, "ko").contains("End (1. 1. (월))"));
    }

    #[test]
    fn claude_cutoff_shows_effective_and_nominal_expiry() {
        let mut dash = dashboard(ProviderKind::Claude);
        let mut other = dash.accounts[0].banked_resets[0].clone();
        (other.label, other.expires_at, other.effective_expires_at, other.cutoff_by_subscription) = ("Banked B".into(), Some(timestamp(15)), None, None);
        dash.accounts[0].banked_resets.insert(0, other);
        for (lang, end, cutoff, nominal, credit, deadline) in [
            ("en", "[Ends D-2]", "forfeited at sub end", "nominal expiry", "prepaid/promo credits", "[forfeited at sub end]"),
            ("ko", "[구독 종료 D-2]", "구독 종료로 강제 소멸", "원래 만료", "선불/프로모션 크레딧", "[종료 시 소멸]"),
        ] {
            let ko = lang == "ko";
            let suffix = format!("({}) [{cutoff} · {nominal} {}]", fmt_local_time(timestamp(3), ko), fmt_local_time(timestamp(25), ko));
            let (cook, full) = (format_cook_order_text(&dash, None, lang), format_full_status_text(&dash, lang));
            assert!(cook.lines().any(|l| l.contains("#1") && l.contains(end)) && cook.lines().any(|l| l.contains("Banked A") && l.ends_with(&suffix)));
            assert!(full.lines().any(|l| l.starts_with("• Fixture") && l.contains(end)) && full.lines().any(|l| l.contains("- Banked A:") && l.ends_with(&suffix)));
            assert!(full.contains(credit) && full.contains(&format!("End ({}) · Policy {deadline}", fmt_date(timestamp(3).with_timezone(&Local).date_naive(), ko))));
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
            let suffix = format!("({}) {policy}", fmt_local_time(timestamp(25), lang == "ko"));
            let (cook, full) = (format_cook_order_text(&dash, None, lang), format_full_status_text(&dash, lang));
            assert!(cook.contains(ending) && cook.contains(count));
            assert!(cook.lines().any(|l| l.contains("#1") && l.contains(end)) && cook.lines().any(|l| l.contains("Banked A") && l.ends_with(&suffix)));
            assert!(full.lines().any(|l| l.starts_with("• Fixture") && l.contains(end)) && full.lines().any(|l| l.contains("- Banked A:") && l.ends_with(&suffix)));
            assert!(full.contains(credit) && full.contains(heading) && full.lines().last().unwrap().ends_with(policy));
        }
        assert_eq!(format_status_bar_text(&dash, None), "[#1 CDX 50%]");
    }
}
