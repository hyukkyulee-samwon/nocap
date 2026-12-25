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
fn die(msg: impl std::fmt::Display) -> ! { eprintln!("{msg}"); std::process::exit(1); }
fn task_query(task: Option<&str>) -> RoutingQuery {
    RoutingQuery { task: task.map(str::to_owned), ..Default::default() }
}

#[allow(dead_code, reason = "Host Telegram dispatch entry point")]
pub fn select_cook_for_telegram(dash: &DashboardResponse, task: Option<&str>) -> ExecutionPlan {
    routing::plan_execution(dash, &task_query(task))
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
        let _ = writeln!(out, "{} · {}", pick(ko, "실행 보류", "Blocked"), plan.required_action.as_deref().unwrap_or(block));
    }
    if let Some(alt) = &plan.alternative {
        let _ = writeln!(out, "{} · {} [{}]", pick(ko, "즉시 사용 가능", "Ready alternative"), alt.label, alt.provider_name);
    }
    if let Some(p) = &plan.capacity_prediction {
        let _ = writeln!(out, "{} · {} min · {} ({} confidence) · {}", pick(ko, "중단 위험", "Interruption risk"),
            p.duration_mins, p.interruption_risk, p.confidence, p.detail);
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
    let (local, tz): (DateTime<Local>, _) = (dt.with_timezone(&Local), advisor::local_tz_short());
    if ko { format!("{}. {}. ({}) {} {tz}", local.month(), local.day(), ko_weekday(local.weekday()), local.format("%H:%M")) }
    else { format!("{} {tz}", local.format("%a, %b %d, %H:%M")) }
}
fn fmt_local_date(dt: DateTime<Utc>, ko: bool) -> String {
    let local: DateTime<Local> = dt.with_timezone(&Local);
    if ko { format!("{}. {}. ({})", local.month(), local.day(), ko_weekday(local.weekday())) } else { local.format("%a, %b %d").to_string() }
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
    match (auto_renew, days) { (false, Some(d)) if ko => format!(" [구독 종료 D-{d}]"), (false, Some(d)) => format!(" [Ends D-{d}]"), _ => String::new() }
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
        if let Some(note) = &rec.policy_note { let _ = writeln!(out, "  {note}"); }
        if idx == 0 {
            let _ = writeln!(out, "  {}: {}\n  {}: {}", pick(ko, "이유", "Why"), rec.headline, pick(ko, "팁", "Tip"), rec.action_tip);
        }
        if let Some(acc) = dash.accounts.iter().find(|a| a.id == rec.account_id)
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
        for w in &acc.windows {
            let pct = w.remaining_percent.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "—".into());
            let rst = w.resets_at.map(|dt| {
                let (cd, tm) = (fmt_countdown(dt, ko), fmt_local_time(dt, ko));
                if ko { format!(" ({cd} 후 초기화 · {tm})") } else { format!(" (resets in {cd} · {tm})") }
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
            let when = if matches!(ev.kind.as_str(), "renewal" | "subscription_end") { fmt_local_date(ev.at, ko) } else { fmt_local_time(ev.at, ko) };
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
    println!(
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

async fn load_offline_dashboard(lang: &str, with_news: bool, force_refresh: bool) -> DashboardResponse {
    let store = tokio::task::spawn_blocking(Store::load).await.unwrap_or_else(|_| Store::load());
    if force_refresh {
        let client = http();
        for mut acc in store.snapshot().await.accounts {
            if !acc.enabled || (acc.credentials.is_none() && acc.provider != ProviderKind::Antigravity) { continue; }
            providers::sync_account(client, &mut acc).await;
            let _ = store.merge_sync_result(&acc).await;
        }
    }
    let persisted = store.snapshot().await;
    let news_snap = if with_news { news::fetch_news(http()).await } else { NewsSnapshot::default() };
    let lang = lang.to_owned();
    tokio::task::spawn_blocking(move || advisor::build_dashboard(&persisted, news_snap, &lang))
        .await.expect("dashboard build task panicked")
}

async fn fetch_text_for_client(task: Option<&str>, full: bool, force_refresh: bool, lang: &str) -> Result<String, String> {
    let (client, base) = (loopback_http(), server_url());
    let norm_lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    if force_refresh {
        let _ = client.post(format!("{base}/api/refresh?lang={norm_lang}")).timeout(Duration::from_secs(12)).send().await;
    }
    let mut query: Vec<(&str, &str)> = vec![("lang", norm_lang)];
    if let Some(t) = task.map(str::trim).filter(|s| !s.is_empty()) { query.push(("task", t)); }
    if full { query.push(("full", "1")); }
    let response = client.get(format!("{base}/api/cook")).query(&query).timeout(Duration::from_secs(6)).send().await;
    if let Some(text) = decode_cook_response(response).await? { return Ok(text); }
    let dash = load_offline_dashboard(norm_lang, true, force_refresh).await;
    Ok(if full { format_full_status_text(&dash, norm_lang) } else { format_cook_order_text(&dash, task, norm_lang) })
}

async fn decode_cook_response(response: reqwest::Result<reqwest::Response>) -> Result<Option<String>, String> {
    match response {
        Ok(resp) if resp.status().is_success() => {
            let text = resp.text().await.map_err(|_| "Failed to read cook response")?;
            if text.trim().is_empty() { return Err("Empty cook response".into()); }
            Ok(Some(text))
        }
        Ok(resp) => Err(format!("Cook request failed (HTTP {})", resp.status())),
        Err(e) if daemon_unreachable(&e) => Ok(None),
        Err(e) => Err(format!("Cook request failed ({e})")),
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
    let mut bar = render_status_bar(top, |provider| {
        dash.accounts.iter().filter(|a| a.enabled && a.provider == provider)
            .filter_map(|a| routing::resolve_model_quota(a, query.model.as_deref()).remaining_pct)
            .max_by(f64::total_cmp)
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

// Keep the host's existing CLI entry points. Parse the extra routing options here
// so the arguments never become part of the prompt sent to a native client.
fn parse_routing_args(args: &[String], task: Option<String>) -> Result<(RoutingQuery, Option<String>), String> {
    let mut query = RoutingQuery { task, ..Default::default() };
    let mut args = args.iter();
    let mut prompt = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--task" | "-t" => query.task = Some(option_value(&mut args, arg)?.to_owned()),
            "--model" => query.model = Some(option_value(&mut args, arg)?.to_owned()),
            "--duration" => query.duration_mins = Some(option_value(&mut args, arg)?.parse::<u32>().ok()
                .filter(|m| *m > 0).ok_or("Expected --duration in positive whole minutes")?),
            "--provider" => query.provider = Some(parse_provider_arg(option_value(&mut args, arg)?)?),
            "--fallback" => query.allow_fallback = true,
            "--lang" | "-l" => { option_value(&mut args, arg)?; }
            "--ko" | "--dry-run" | "--bar" | "-b" | "--refresh" | "-r" | "--full" => {}
            "--prompt" => prompt.push(option_value(&mut args, arg)?),
            "--" => { prompt.extend(args.map(String::as_str)); break; }
            other if other.starts_with("--") => return Err(format!("Unknown routing option {other}")),
            other => prompt.push(other),
        }
    }
    Ok((query, (!prompt.is_empty()).then(|| prompt.join(" "))))
}

fn l20_mut(name: &str) -> bool { std::env::var_os("LANE20_MUT").is_some_and(|m| m == name) } // LANE20 TEMPORARY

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
    (@take $field:ident as lax) => { if l20_mut("default") { $field.unwrap_or_default() } else { present($field)? } }; // LANE20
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
                                _ if l20_mut("strict") => return Err(serde::de::Error::unknown_field(key, &[])), // LANE20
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
}
wire!(Snapshot {} generated_at, news, summary as row, accounts as rows, recommendations as rows);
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
    rank, account_id, provider, provider_name, label, tier_label, native_app_note, task_tags, score as lax,
    urgency, headline, action_tip, reasons, session_remaining, session_5h_mode, weekly_remaining,
    remaining_weekly_tokens, total_available_tokens, remaining_weekly_value_usd, total_available_value_usd,
    banked_count, earliest_banked_expiry_hours, renewal_days_left, auto_renew, subscription_cutoff_risk,
    surviving_banked_count, protected_pct, eligible_remaining_pct, policy_note);

// The dashboard models are Serialize-only. Project the daemon's public snapshot
// into the types used by the planner, preserving its ranking and generation time.
// Missing required fields fail closed. The CLI never needs vault or perk data.
fn read_dashboard<'de>(snapshot: impl serde::Deserializer<'de>) -> Option<DashboardResponse> {
    let Wire(Snapshot { generated_at, news, summary, accounts, recommendations }) = serde::Deserialize::deserialize(snapshot).ok()?;
    let mut dash = advisor::build_dashboard_at(&PersistedStore::default(), news, "en", generated_at);
    (dash.summary, dash.accounts, dash.recommendations) = (summary, accounts, recommendations);
    if l20_mut("identity") { dash.accounts[0].email = Some("leak".into()); } // LANE20
    Some(dash)
}

fn decode_dashboard(body: &[u8]) -> Result<DashboardResponse, &'static str> {
    if l20_mut("utf8") { // LANE20
        let mut de = serde_json::Deserializer::from_slice(body);
        return match read_dashboard(&mut de) {
            Some(dash) if de.end().is_ok() => Ok(dash),
            _ if serde_json::from_slice::<Value>(body).is_ok() => Err("Incomplete dashboard response"),
            _ => Err("Invalid dashboard response"),
        };
    }
    // Skipped fields are not decoded, so check the encoding of the whole body first.
    let text = std::str::from_utf8(body).map_err(|_| "Invalid dashboard response")?;
    let mut de = serde_json::Deserializer::from_str(text);
    match read_dashboard(&mut de) {
        Some(dash) if de.end().is_ok() || l20_mut("end") => Ok(dash),
        // Error path only: tell a well-formed snapshot that lacks a field from malformed JSON.
        _ if !l20_mut("silent") && serde_json::from_str::<Value>(text).is_ok() => Err("Incomplete dashboard response"),
        _ => Err("Invalid dashboard response"),
    }
}

// LANE20 TEMPORARY copy of the old decoder.
// The dashboard models are Serialize-only. Project the daemon's public snapshot
// into the types used by the planner, preserving its ranking and generation time.
// Missing required fields fail closed. The CLI never needs vault or perk data.
#[cfg(test)]
fn old_routing_dashboard(value: &Value) -> Option<DashboardResponse> {
    macro_rules! read_fields {
        ($ty:ident, $row:ident, { $($custom:ident: $expr:expr),* }, $($field:ident),+ $(,)?) => {
            $ty {
                $($custom: $expr,)*
                $($field: serde::Deserialize::deserialize(&$row[stringify!($field)]).ok()?,)+
            }
        }
    }
    let at = serde::Deserialize::deserialize(&value["generated_at"]).ok()?;
    let news = serde::Deserialize::deserialize(&value["news"]).ok()?;
    let mut dash = advisor::build_dashboard_at(&PersistedStore::default(), news, "en", at);
    let s = &value["summary"];
    dash.summary = read_fields!(DashboardSummary, s, {},
        total_accounts, total_banked_resets, expiring_banked_resets_72h, expiring_banked_resets_7d,
        upcoming_renewals_7d, ending_subscriptions_7d, ending_subscriptions_14d, total_remaining_tokens,
        total_banked_tokens, total_available_tokens, total_remaining_weekly_value_usd,
        total_available_value_usd, monthly_cost_krw, monthly_cost_usd);
    for a in value["accounts"].as_array()? {
        let est = &a["token_estimate"];
        let burn_pace = match &est["burn_pace"] {
            Value::Null => None,
            pace => Some(read_fields!(BurnPace, pace, {}, avg_daily_tokens, required_daily_tokens,
                projected_waste_tokens, projected_days_to_empty, status, daily_history)),
        };
        let token_estimate = read_fields!(TokenEstimate, est, { burn_pace: burn_pace, burn_plan: None },
            tier_label, effective_monthly_usd, price_inferred, weekly_capacity_tokens, remaining_weekly_tokens,
            banked_reset_tokens, total_available_tokens, remaining_weekly_value_usd, banked_reset_value_usd,
            total_available_value_usd, expiring_banked_7d_count, expiring_banked_7d_tokens,
            expiring_banked_7d_value_usd, daily_burn_target_usd, actual_7d_tokens, estimation_source);
        dash.accounts.push(read_fields!(PublicAccount, a, {
            token_estimate: token_estimate, perks: AccountPerksSummary::default(), api_credit_vault: None,
            email: None, external_account_id: None
        }, id, provider, provider_name, source, label, plan, native_app_note, preferred_browser, task_tags,
            next_renewal_iso, renewal_days_left, billing, banked_resets, earliest_banked_expiry_hours, windows,
            session_5h_mode, extra_credits_balance, last_synced_at, last_error, has_credentials,
            is_active_local, is_active_api_credit, enabled, burn_score, burn_reasons));
    }
    for r in value["recommendations"].as_array()? {
        dash.recommendations.push(read_fields!(BurnRecommendation, r, { email: None },
            rank, account_id, provider, provider_name, label, tier_label, native_app_note, task_tags, score,
            urgency, headline, action_tip, reasons, session_remaining, session_5h_mode, weekly_remaining,
            remaining_weekly_tokens, total_available_tokens, remaining_weekly_value_usd, total_available_value_usd,
            banked_count, earliest_banked_expiry_hours, renewal_days_left, auto_renew, subscription_cutoff_risk,
            surviving_banked_count, protected_pct, eligible_remaining_pct, policy_note));
    }
    Some(dash)
}

#[cfg(test)]
fn routing_dashboard(value: &Value) -> Option<DashboardResponse> { read_dashboard(value) }

#[cfg(test)]
fn format_online_status_bar(dash: &Value, task: Option<&str>) -> Option<String> {
    Some(format_status_bar_text(&routing_dashboard(dash)?, task))
}

async fn cli_dashboard(lang: &str, with_news: bool, refresh: bool) -> Result<DashboardResponse, String> {
    let lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    let (client, base) = (loopback_http(), server_url());
    if refresh {
        let _ = client.post(format!("{base}/api/refresh?lang={lang}")).timeout(Duration::from_secs(12)).send().await;
    }
    match client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body = resp.bytes().await.map_err(|_| "Invalid dashboard response")?;
            decode_dashboard(&body).map_err(str::to_owned)
        }
        Err(e) if daemon_unreachable(&e) => Ok(load_offline_dashboard(lang, with_news, refresh).await),
        Ok(resp) => Err(format!("Dashboard request failed (HTTP {})", resp.status())),
        Err(e) => Err(format!("Dashboard request failed ({e})")),
    }
}

pub async fn run_cli_cook(task: Option<String>, full: bool, bar: bool, force_refresh: bool, lang: &str) {
    if full && !bar {
        match fetch_text_for_client(task.as_deref(), true, force_refresh, lang).await {
            Ok(text) => println!("{text}"),
            Err(e) => die(format!("nocap error: {e}")),
        }
        return;
    }
    let args = std::env::args().skip(2).collect::<Vec<_>>();
    let (query, _) = parse_routing_args(&args, task).unwrap_or_else(|e| die(e));
    let dash = cli_dashboard(lang, !bar, force_refresh).await.unwrap_or_else(|e| die(e));
    if bar && query.model.is_none() && query.duration_mins.is_none() && query.provider.is_none() && !query.allow_fallback {
        println!("{}", format_status_bar_text(&dash, query.task.as_deref()));
    } else if bar {
        println!("{}", format_status_bar(&dash, &query));
    } else {
        println!("{}", format_cook_order(&dash, &query, lang));
    }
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
            let store = tokio::task::spawn_blocking(Store::load).await.unwrap_or_else(|_| Store::load());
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
    match get_perks_output(country, json, lang).await { Ok(out) => println!("{out}"), Err(err) => die(err) }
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
            println!("{}", format_api_env_exports(&tok));
            eprintln!("# Run: eval \"$(nocap api env)\"\n# Note: Routes OpenAI, Anthropic (`claude`), and Gemini SDK/CLI calls through nocap's local proxy.");
        }
        "help" | "-h" | "--help" => println!("Usage: nocap api [status|env]\n  status  Show expiry-ordered monthly API credit pools and Keychain key status\n  env     Print shell exports to route OpenAI/Anthropic/Gemini SDKs through nocap's local proxy"),
        _ => {
            let Some(v) = fetch_api_credits_status(5).await else { die(format!("nocap daemon is not reachable at {}. Start nocap.app first.", server_url())); };
            println!("{}", format_api_credits_text(&v, "en"));
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PerksToolArgs { country: Option<String>, lang: Option<String>, #[serde(default)] json: bool }

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchToolArgs { provider: String, account_id: Option<String>, lang: Option<String> }

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Start5hToolArgs { account_id: Option<String>, lang: Option<String> }

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsToolArgs {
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

fn option_value<'a>(args: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<&'a str, String> {
    args.next().map(|s| s.trim()).filter(|v| !v.is_empty() && !v.starts_with("--"))
        .ok_or_else(|| format!("Missing value for {flag}"))
}

fn parse_sessions_args(args: &[String]) -> Result<SessionsToolArgs, String> {
    let mut opts = SessionsToolArgs { limit: None, lang: None, provider: None, active: false, json: false };
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--active" => opts.active = true,
            "--json" => opts.json = true,
            "--provider" => opts.provider = Some(parse_provider_arg(option_value(&mut args, flag)?)?),
            "--limit" => opts.limit = Some(option_value(&mut args, flag)?.parse::<usize>().ok()
                .filter(|n| (1..=50).contains(n)).ok_or("Expected --limit from 1 to 50")?),
            "--lang" => opts.lang = Some(option_value(&mut args, flag)?.to_owned()),
            _ => return Err(format!("Unknown sessions option {flag}")),
        }
    }
    Ok(opts)
}

#[allow(dead_code, reason = "Host CLI dispatch entry point")]
pub async fn run_cli_sessions(args: &[String]) {
    let opts = parse_sessions_args(args).unwrap_or_else(|err| die(err));
    match mcp_sessions(opts).await {
        Ok(out) => println!("{out}"),
        Err(err) => die(err),
    }
}

async fn mcp_switch(args: SwitchToolArgs) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Dash { accounts: Vec<SwitchAccount>, #[serde(default)] recommendations: Vec<Value> }
    let provider = parse_provider_arg(&args.provider)?;
    let lang = if args.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("ko")) { "ko" } else { "en" };
    let ko = lang == "ko";
    let (client, base) = (loopback_http(), server_url());
    let dash: Dash = client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).to_string())?
        .json().await.map_err(|e| e.to_string())?;
    let target = if let Some(q) = args.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        find_switch_account(&dash.accounts, &format!("{}:{q}", provider.as_str()))?
    } else {
        let top_id = dash.recommendations.iter()
            .filter(|r| r["provider"].as_str() == Some(provider.as_str()))
            .find_map(|r| r["account_id"].as_str());
        top_id.and_then(|id| dash.accounts.iter().find(|a| a.id == id && a.provider == provider && a.is_switchable()))
            .or_else(|| dash.accounts.iter().find(|a| a.provider == provider && a.is_switchable() && !a.is_active_local))
            .or_else(|| dash.accounts.iter().find(|a| a.provider == provider && a.is_switchable()))
            .ok_or_else(|| pick(ko, "전환 가능한 계정이 없습니다.", "No switchable account found for that provider.").to_owned())?
    };
    let res = request_switch(client, target.provider, &target.id).await.map_err(|e| e.to_string())?;
    let mut msg = if ko { format!("✅ {} 계정 전환 완료: {}", target.provider.display_name(), res.activated_label) }
        else { format!("Switched {} active account to {}", target.provider.display_name(), res.activated_label) };
    if let Some(note) = res.daemon_note { let _ = write!(msg, "\n{note}"); }
    Ok(msg)
}

async fn mcp_start_5h(args: Start5hToolArgs) -> Result<String, String> {
    let lang = if args.lang.as_deref().is_some_and(|l| l.eq_ignore_ascii_case("ko")) { "ko" } else { "en" };
    let ko = lang == "ko";
    let (client, base) = (loopback_http(), server_url());
    let post_one = |id: String| async move {
        let resp = client.post(start_5h_url(&id, lang)).timeout(Duration::from_secs(20)).send().await
            .map_err(|e| SwitchError::from(e).to_string())?;
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(val["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("HTTP {status}")));
        }
        Ok((val["window_label"].as_str().unwrap_or("5h").to_owned(), val["via"].as_str().unwrap_or("api").to_owned()))
    };
    if let Some(id) = args.account_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let (wl, via) = post_one(id.to_owned()).await?;
        return Ok(if ko { format!("⏱️ 5h 타이머 시동 완료: {id} ({wl} · {via})") }
            else { format!("Started 5h timer for {id} ({wl} via {via})") });
    }
    let dash: Value = client.get(format!("{base}/api/dashboard?lang={lang}")).timeout(Duration::from_secs(6)).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).to_string())?
        .json().await.map_err(|e| e.to_string())?;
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
    let mut out = String::new();
    if !ok_lines.is_empty() { let _ = writeln!(out, "{}\n{}", pick(ko, "⏱️ 5h 타이머 시동 완료", "Started 5h timers:"), ok_lines.join("\n")); }
    if !err_lines.is_empty() { let _ = writeln!(out, "{}\n{}", pick(ko, "⚠️ 실패", "Failed:"), err_lines.join("\n")); }
    Ok(out.trim_end().to_owned())
}

async fn mcp_api_credits(lang: &str) -> Result<String, String> {
    let norm_lang = if lang.eq_ignore_ascii_case("ko") { "ko" } else { "en" };
    if let Some(v) = fetch_api_credits_status(5).await {
        return Ok(format_api_credits_text(&v, norm_lang));
    }
    let snap = tokio::task::spawn_blocking(Store::load).await.unwrap_or_else(|_| Store::load()).snapshot().await;
    let pool = crate::api_credits::build_credit_pool(&snap, Utc::now());
    let total_allowance: f64 = pool.iter().map(|a| a.monthly_allowance_usd).sum();
    let val = json!({
        "ready_key_count": 0, "total_remaining_ready_usd": 0.0, "total_monthly_allowance_usd": total_allowance,
        "accounts": pool.iter().map(|a| json!({
            "cook_rank": a.cook_rank, "provider_name": a.provider_name, "tier_label": a.tier_label,
            "spent_usd": a.spent_usd, "monthly_allowance_usd": a.monthly_allowance_usd,
            "days_until_expiry": a.days_until_expiry, "exhausted": a.exhausted, "has_key": a.has_key, "key_hint": a.key_hint,
        })).collect::<Vec<_>>(),
    });
    Ok(format_api_credits_text(&val, norm_lang))
}

async fn mcp_sessions(args: SessionsToolArgs) -> Result<String, String> {
    // Fetch the full recent list before applying a provider/activity filter and the display limit.
    let limit = if args.provider.is_some() || args.active { 50 } else { args.limit.unwrap_or(15).clamp(1, 50) };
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

fn find_switch_account<'a>(accounts: &'a [SwitchAccount], query: &str) -> Result<&'a SwitchAccount, &'static str> {
    let query = query.trim();
    let (provider, query) = match query.split_once(':') {
        Some((p, q)) if p.eq_ignore_ascii_case("claude") => (Some(ProviderKind::Claude), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("codex") => (Some(ProviderKind::Codex), q.trim()),
        Some((p, q)) if p.eq_ignore_ascii_case("antigravity") || p.eq_ignore_ascii_case("agy") => (Some(ProviderKind::Antigravity), q.trim()),
        _ => (None, query),
    };
    if query.is_empty() { return Err("계정 이메일, 라벨 또는 ID를 입력하세요"); }
    let accounts = accounts.iter().filter(|a| provider.is_none_or(|p| p == a.provider));
    if let Some(exact) = accounts.clone().find(|a| a.id == query) {
        return exact.is_switchable().then_some(exact).ok_or("전환할 수 없는 계정입니다");
    }
    let q = query.to_lowercase();
    let eligible = accounts.filter(|a| a.is_switchable());
    let mut exact = eligible.clone()
        .filter(|a| a.label.to_lowercase() == q || a.email.as_ref().is_some_and(|e| e.to_lowercase() == q))
        .peekable();
    if exact.peek().is_some() { return crate::unique_switch_match(exact); }
    crate::unique_switch_match(eligible.filter(|a| {
        [&a.id, &a.label].into_iter().chain(a.email.iter()).any(|s| s.to_lowercase().contains(&q))
    }))
}

#[derive(serde::Deserialize)]
struct SwitchResult { ok: bool, activated_label: String, daemon_note: Option<String> }

enum SwitchError { Unreachable, Failed(String) }

impl std::fmt::Display for SwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable => f.write_str("로컬 데몬에 연결할 수 없습니다. nocap 앱을 실행한 후 다시 시도하세요."),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

fn daemon_unreachable(error: &reqwest::Error) -> bool { error.is_connect() && !error.is_timeout() }

impl From<reqwest::Error> for SwitchError {
    fn from(e: reqwest::Error) -> Self { if daemon_unreachable(&e) { Self::Unreachable } else { Self::Failed(e.to_string()) } }
}

fn switch_url(provider: ProviderKind, id: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(server_url()).expect("valid local daemon URL");
    url.path_segments_mut().expect("HTTP URL").extend(["api", "accounts", id, &format!("activate-{}", provider.as_str())]);
    url.set_query(Some("lang=ko"));
    url
}

async fn request_switch(client: &reqwest::Client, provider: ProviderKind, id: &str) -> Result<SwitchResult, SwitchError> {
    let resp = client.post(switch_url(provider, id)).timeout(Duration::from_secs(30)).send().await?;
    decode_switch_response(resp).await
}

async fn decode_switch_response(resp: reqwest::Response) -> Result<SwitchResult, SwitchError> {
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str::<Value>(&body).ok();
        let detail = json.as_ref().and_then(|v| v["error"].as_str()).unwrap_or(body.trim());
        return Err(SwitchError::Failed(format!("HTTP {status} {detail}")));
    }
    let result: SwitchResult = resp.json().await.map_err(|e| SwitchError::Failed(e.to_string()))?;
    if !result.ok { return Err(SwitchError::Failed("데몬이 계정 전환을 확인하지 못했습니다".into())); }
    Ok(result)
}

pub async fn run_switch_cli(query: Option<&str>) {
    if let Err(err) = switch_cli(query).await { die(format!("❌ nocap switch: {err}")); }
}

async fn switch_cli(query: Option<&str>) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Accounts { accounts: Vec<SwitchAccount> }
    let (client, base) = (loopback_http(), server_url());
    let dash: Accounts = client.get(format!("{base}/api/dashboard?lang=ko")).send().await
        .and_then(|r| r.error_for_status()).map_err(|e| SwitchError::from(e).to_string())?
        .json().await.map_err(|e| e.to_string())?;
    if let Some(query) = query {
        let target = find_switch_account(&dash.accounts, query)?;
        let res = request_switch(client, target.provider, &target.id).await.map_err(|e| e.to_string())?;
        println!("✅ {} · {}", target.provider.display_name(), res.activated_label);
        if let Some(note) = res.daemon_note { println!("{note}"); }
    } else {
        let mut accounts = dash.accounts.iter().filter(|a| a.is_switchable()).peekable();
        if accounts.peek().is_none() { println!("전환 가능한 Codex · Claude · Antigravity 계정이 없습니다."); }
        for acc in accounts {
            let mark = if acc.is_active_local { "✅" } else { "⚡" };
            let weekly = advisor::switch_weekly_percent(acc.provider, &acc.windows);
            println!("{mark} {} · {} · {} · 주간 {weekly} · {}", acc.provider.display_name(), acc.label, acc.email.as_deref().unwrap_or("—"), acc.id);
        }
        println!("nocap switch [claude:|codex:|antigravity:|agy:]<email|label|id>");
    }
    Ok(())
}

async fn switch_for_run(client: &reqwest::Client, provider: ProviderKind, id: &str) -> Result<(), String> {
    match request_switch(loopback_http(), provider, id).await {
        Ok(res) => { if let Some(note) = res.daemon_note { println!("{note}"); } return Ok(()); }
        Err(SwitchError::Unreachable) => {}
        Err(err) => return Err(err.to_string()),
    }
    #[cfg(unix)]
    let _offline_lock = tokio::task::spawn_blocking(|| -> Result<std::fs::File, String> {
        let dir = dirs::config_dir().ok_or("설정 디렉터리를 찾을 수 없습니다")?.join("nocap");
        let lock = std::fs::File::open(dir).map_err(|e| e.to_string())?;
        lock.try_lock().map_err(|e| format!("오프라인 전환 잠금 실패 ({e})"))?;
        Ok(lock)
    }).await.map_err(|e| e.to_string())??;
    let store = tokio::task::spawn_blocking(Store::load).await.map_err(|e| e.to_string())?;
    let snapshot = store.snapshot().await;
    let locks = Default::default();
    let note = match provider {
        ProviderKind::Codex => {
            if let Some(live) = tokio::task::spawn_blocking(providers::codex::read_local_auth_credentials).await.ok().flatten()
                && let Some(aid) = live.external_account_id.as_deref()
                && let Some(cur) = snapshot.accounts.iter().find(|a| a.provider == ProviderKind::Codex
                    && a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()) == Some(aid))
            {
                let _ = store.update_account(&cur.id, |acc| {
                    let mut merged = acc.credentials.clone().unwrap_or_else(|| live.clone());
                    if let Some(rt) = live.refresh_token.clone().filter(|s| !s.is_empty()) { merged.refresh_token = Some(rt); }
                    if let Some(it) = live.id_token.clone().filter(|s| !s.is_empty()) { merged.id_token = Some(it); }
                    if let Some(at) = live.access_token.clone().filter(|s| !s.is_empty()) { merged.access_token = Some(at); }
                    acc.credentials = Some(merged);
                }).await;
            }
            let mut acc = store.snapshot().await.accounts.into_iter()
                .find(|a| a.id == id && a.provider == ProviderKind::Codex)
                .ok_or_else(|| format!("Codex 계정 '{id}'를 로컬 저장소에서 찾지 못했습니다."))?;
            let has_rt = acc.credentials.as_ref().and_then(|c| c.refresh_token.as_deref()).is_some_and(|s| !s.is_empty());
            if acc.source == AccountSource::OAuth || has_rt {
                providers::sync_account(client, &mut acc).await;
                let _ = store.merge_sync_result(&acc).await;
                if let Some(ref err) = acc.last_error && crate::is_auth_error(err) {
                    return Err(format!("대상 Codex 계정 인증이 만료되어 전환을 중단했습니다 ({err})"));
                }
            }
            tokio::task::spawn_blocking(move || providers::codex::activate_local_account(&acc))
                .await.map_err(|e| e.to_string())??;
            let _ = providers::codex::restart_local_daemon().await;
            None
        }
        ProviderKind::Claude => {
            let active = tokio::task::spawn_blocking(providers::claude::read_active_local_full_identity).await.map_err(|e| e.to_string())?;
            if advisor::resolve_active_claude_account_id(&snapshot.accounts, &active).as_deref() == Some(id) { return Ok(()); }
            crate::switch_claude_account(&store, client, &locks, id, None).await?.2
        }
        ProviderKind::Antigravity => {
            let email = providers::antigravity::refresh_active_local_email_cache().await;
            if advisor::resolve_active_antigravity_account_id(&snapshot.accounts, email.as_deref()).as_deref() == Some(id) { return Ok(()); }
            crate::switch_antigravity_account(&store, client, &locks, id, None).await?.2
        }
    };
    if let Some(note) = note { println!("{note}"); }
    Ok(())
}

fn run_needs_switch(dash: &DashboardResponse, rec: &BurnRecommendation) -> Result<bool, &'static str> {
    match dash.accounts.iter().find(|a| !a.id.is_empty() && a.id == rec.account_id && a.provider == rec.provider && a.enabled) {
        Some(a) if a.is_active_local => Ok(false),
        Some(a) if a.has_credentials => Ok(true),
        _ => Err("Cannot verify or switch to the selected account. Sign in before launching."),
    }
}

/// `--` ends option parsing, so a prompt such as `--dangerously-skip-permissions` stays a prompt.
fn native_cli_args<'a>(bin: &str, model: Option<&'a str>, prompt: Option<&'a str>) -> Vec<&'a str> {
    let mut args = Vec::with_capacity(4);
    if let Some(name) = model.filter(|name| !name.eq_ignore_ascii_case(bin)) { args.extend(["--model", name]); }
    if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) { args.extend(["--", p]); }
    args
}

async fn launch_cli(bin: &str, model: Option<&str>, prompt: Option<&str>) {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(native_cli_args(bin, model, prompt));
    if let Err(e) = cmd.status().await { die(format!("{bin} 실행 실패: {e}")); }
}

pub async fn run_cli_smart_run(task: Option<String>, dry_run: bool, prompt: Option<String>) {
    let args = std::env::args().skip(2).collect::<Vec<_>>();
    let (query, parsed_prompt) = parse_routing_args(&args, task).unwrap_or_else(|e| die(e));
    let prompt = if args.is_empty() { prompt } else { parsed_prompt };
    let dash = cli_dashboard("ko", false, false).await.unwrap_or_else(|e| die(e));
    let plan = routing::plan_execution(&dash, &query);
    let Some(top) = plan.selected.as_ref() else {
        die(plan.blocking_reason.as_deref().unwrap_or("No eligible account."));
    };
    let kind = top.provider;
    println!("🔥 nocap #1 선택: {} [{} · {}] (점수 {:.0})", top.provider_name, top.label, top.tier_label, top.score);
    println!("   이유: {}", top.headline);
    print!("{}", format_preflight(&plan, true));
    if dry_run {
        println!("   (dry-run) 실행 대상: {} · ready_to_launch={}", kind.as_str(), plan.ready_to_launch);
        return;
    }
    if !plan.ready_to_launch { die("nocap: 실행 조건을 충족하지 못했습니다."); }
    if run_needs_switch(&dash, top).unwrap_or_else(|e| die(e)) {
        println!("⚡ {} 계정 자동 전환 중 → {} ...", kind.display_name(), top.label);
        if let Err(err) = switch_for_run(http(), kind, &top.account_id).await { die(format!("❌ {} 계정 전환 실패: {err}", kind.display_name())); }
    }
    match kind {
        ProviderKind::Codex => launch_cli("codex", query.model.as_deref(), prompt.as_deref()).await,
        ProviderKind::Claude => launch_cli("claude", query.model.as_deref(), prompt.as_deref()).await,
        ProviderKind::Antigravity => {
            if let Some(model) = &query.model { println!("Antigravity에서 {model} 모델을 선택하세요."); }
            if let Some(p) = prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Ok(mut pb) = tokio::process::Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn() {
                    if let Some(mut stdin) = pb.stdin.take() { let _ = stdin.write_all(p.as_bytes()).await; }
                    let _ = pb.wait().await;
                }
                println!("📋 프롬프트를 클립보드에 복사했습니다 — Antigravity 앱에 Cmd+V로 붙여넣으세요.");
            }
            let _ = tokio::process::Command::new("open").args(["-a", "Antigravity"]).status().await;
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
            let args_obj = || params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let lang = args.get("lang").and_then(Value::as_str).unwrap_or("en");
            let refresh = args.get("refresh").and_then(Value::as_bool).unwrap_or(false);
            let res = match tool_name {
                "nocap_perks" => match serde_json::from_value::<PerksToolArgs>(args_obj()) {
                    Ok(a) => get_perks_output(a.country.as_deref(), a.json, a.lang.as_deref().unwrap_or("en")).await,
                    Err(_) => Err("Invalid nocap_perks arguments".into()),
                },
                "nocap_cook_order" => match serde_json::from_value::<RoutingQuery>(args_obj()) {
                    Ok(query) if query.duration_mins != Some(0) => cli_dashboard(lang, true, refresh).await
                        .map(|dash| format_cook_order(&dash, &query, lang)),
                    _ => Err("Invalid nocap_cook_order arguments".into()),
                },
                "nocap_status" => fetch_text_for_client(None, true, refresh, lang).await,
                "nocap_refresh" => fetch_text_for_client(None, false, true, lang).await,
                "nocap_switch" => match serde_json::from_value::<SwitchToolArgs>(args_obj()) {
                    Ok(a) => mcp_switch(a).await,
                    Err(_) => Err("Invalid nocap_switch arguments".into()),
                },
                "nocap_start_5h" => match serde_json::from_value::<Start5hToolArgs>(args_obj()) {
                    Ok(a) => mcp_start_5h(a).await,
                    Err(_) => Err("Invalid nocap_start_5h arguments".into()),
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
    let (mut line, mut out_buf) = (String::with_capacity(1024), Vec::with_capacity(2048));
    loop {
        line.clear();
        if !matches!(reader.read_line(&mut line).await, Ok(n) if n > 0) { break; }
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => handle_mcp_request(req).await,
            Err(_) => Some(rpc_err(Value::Null, -32700, "Parse error")),
        };
        if let Some(resp) = response {
            out_buf.clear();
            if serde_json::to_writer(&mut out_buf, &resp).is_ok() {
                out_buf.push(b'\n');
                if writer.write_all(&out_buf).await.is_err() || writer.flush().await.is_err() { break; }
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
    fn switch_query_prioritizes_id_then_exact_fields_then_unique_substrings() {
        let accounts = [account("a123", "Work", "One@example.test"), account("a1234", "Work 2", "two@example.test")];
        for q in ["a123", "wOrK", " Work ", "ONE@EXAMPLE.TEST"] { assert_eq!(find_switch_account(&accounts, q).unwrap().id, "a123"); }
        assert_eq!(find_switch_account(&accounts, "o@Ex").unwrap().id, "a1234");
        for q in ["@example", "123", "missing", " "] { assert!(find_switch_account(&accounts, q).is_err()); }
    }

    #[test]
    fn provider_qualifiers_disambiguate_shared_emails() {
        let email = "ai@example.com";
        let mut accounts = [account("a", "A", email), account("b", "B", email), account("c", "C", email)];
        (accounts[1].provider, accounts[2].provider) = (ProviderKind::Codex, ProviderKind::Antigravity);
        assert!(find_switch_account(&accounts, email).is_err());
        for (p, id) in [("claude", "a"), ("CODEX", "b"), ("agy", "c"), ("AntiGravity", "c")] {
            assert_eq!(find_switch_account(&accounts, &format!("{p}:{email}")).unwrap().id, id);
        }
        assert!(find_switch_account(&accounts, "claude:b").is_err() && find_switch_account(&accounts, "agy: ").is_err());
    }

    #[test]
    fn switch_query_refuses_duplicate_emails_and_labels() {
        let accounts = [account("a", "Work", "a@x"), account("b", "WORK", "A@x")];
        for q in ["Work", "a@x"] { assert!(find_switch_account(&accounts, q).err().unwrap().contains("여러")); }
    }

    #[test]
    fn antigravity_switch_query_resolves_eligible_accounts_and_routes_the_full_id() {
        let (mut agy, mut local) = (account("agy/work", "Work", "agy@example.test"), account("agy", "Work", "agy@example.test"));
        (agy.provider, local.provider, local.has_credentials) = (ProviderKind::Antigravity, ProviderKind::Antigravity, false);
        let accounts = [local, agy];
        assert!(find_switch_account(&accounts, "agy").is_err());
        let t = find_switch_account(&accounts, "AGY@example.test").unwrap();
        assert_eq!(switch_url(t.provider, &t.id).path(), "/api/accounts/agy%2Fwork/activate-antigravity");
    }

    #[tokio::test]
    async fn failed_activation_responses_never_authorize_an_offline_retry() {
        for (status, body) in [(400, r#"{"error":"denied"}"#), (503, "unavailable"), (200, "invalid")] {
            let resp = axum::http::Response::builder().status(status).body(body).unwrap();
            assert!(matches!(decode_switch_response(resp.into()).await, Err(SwitchError::Failed(_))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cook_only_allows_an_offline_retry_for_an_unreachable_daemon() {
        let response = |status, body: &'static str| Ok(axum::http::Response::builder().status(status).body(body).unwrap().into());
        assert_eq!(decode_cook_response(response(200, "ready")).await.unwrap().as_deref(), Some("ready"));
        for (status, body) in [(403, "forbidden"), (503, "unavailable"), (200, "  ")] {
            assert!(decode_cook_response(response(status, body)).await.is_err());
        }
        let client = providers::loopback_client();
        assert!(decode_cook_response(client.get("invalid").send().await).await.is_err());
        // Port zero cannot host the daemon and needs no test listener.
        let unreachable = client.get("http://127.0.0.1:0/api/cook").send().await;
        assert_eq!(decode_cook_response(unreachable).await.unwrap(), None);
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
    fn run_switches_only_to_an_enabled_credentialed_inactive_row() {
        let mut dash = dashboard(ProviderKind::Claude);
        let rec = &dash.recommendations[0];
        assert!(run_needs_switch(&dash, rec).is_err());
        dash.accounts[0].has_credentials = true;
        assert_eq!(run_needs_switch(&dash, rec), Ok(true));
        dash.accounts[0].is_active_local = true;
        assert_eq!(run_needs_switch(&dash, rec), Ok(false));
        dash.accounts[0].enabled = false;
        assert!(run_needs_switch(&dash, rec).is_err());
        dash.accounts.clear();
        assert!(run_needs_switch(&dash, rec).is_err());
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
        for url in [switch_url(ProviderKind::Codex, "a"), start_5h_url("a", "en")] {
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
        let decode = |v: &Value| decode_dashboard(v.to_string().as_bytes());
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
        // Another daemon version may change or drop data the CLI never reads.
        for ptr in ["/timeline", "/promo_events", "/added_later", "/accounts/0/perks", "/accounts/0/email"] {
            for to in [None, Some(json!([1, "x"]))] { assert_eq!(edited(ptr, to), None, "{ptr}"); }
        }
        for body in ["null", "[]", "{}"] { assert_eq!(decode_dashboard(body.as_bytes()).err(), incomplete, "{body}"); }
        let text = good.to_string();
        let mut bad_utf8 = text.replace("private@", "\u{7f}").into_bytes();
        *bad_utf8.iter_mut().find(|b| **b == 0x7f).unwrap() = 0xff;
        for body in [&b""[..], &text.as_bytes()[..text.len() - 1], format!("{text}x").as_bytes(), &bad_utf8] {
            assert_eq!(decode_dashboard(body).err(), Some("Invalid dashboard response"));
        }
    }

    // ---- LANE20 TEMPORARY: differential test, removed before hand-off ----
    fn old_decode(body: &[u8]) -> Result<DashboardResponse, String> {
        let value = serde_json::from_slice::<Value>(body).map_err(|_| "Invalid dashboard response")?;
        old_routing_dashboard(&value).ok_or_else(|| "Incomplete dashboard response".into())
    }

    fn l20_set(v: &mut Value, ptr: &str, fields: Value) {
        let row = v.pointer_mut(ptr).unwrap().as_object_mut().unwrap();
        for (k, val) in fields.as_object().unwrap() { row.insert(k.clone(), val.clone()); }
    }

    // plain: the module fixture. pace: plus `burn_pace`. rich: every field of every row present and non-null.
    fn l20_fixture(provider: ProviderKind, kind: &str) -> (Value, String) {
        let mut dash = dashboard(provider);
        if kind != "plain" {
            dash.accounts[0].token_estimate.burn_pace = Some(BurnPace {
                avg_daily_tokens: 100, required_daily_tokens: 80, projected_waste_tokens: 3, projected_days_to_empty: Some(2.5),
                status: "on_track".into(), daily_history: vec![DailyTokenBucket { date: "2035-01-01".into(), tokens: 7 }],
            });
        }
        let mut v = json!(&dash);
        // Declaration order, exactly as the daemon sends it.
        if kind != "rich" { return (v, serde_json::to_string(&dash).unwrap()); }
        let at = "2035-01-02T03:04:05Z";
        l20_set(&mut v, "", json!({
            "news": {"fetched_at": at, "codex_forecast": {"updated_at": "u", "prob_24h": 10, "prob_48h": 20, "last_reset_at": "l",
                "age_days": 1.5, "recent_median_days": 2.5, "accelerating": true, "state": "s", "time_window_label": "t",
                "context_summary": "c", "official_signal": "o"},
                "feed_items": [{"id": "f", "source": "s", "provider": "codex", "author": "a", "title": "t", "text": "banked reset \"q\" \\ 안\n",
                    "url": "u", "published_at": "p", "kind": "k", "is_reset_signal": true}],
                "upcoming_resets": [{"id": "u", "provider": provider, "author": "a", "summary": "s", "url": "u", "target_at": at,
                    "end_at": "2035-01-03T00:00:00Z", "announced_at": at, "confidence": 5, "signal_type": "official"}],
                "fetch_error": "e"},
            "promo_events": [{"id": "p", "provider": "claude", "title": "t", "description": "d", "event_type": "e", "starts_at": at,
                "expires_at": at, "url": "u", "active": true}],
            "service_status": [{"provider": "codex", "name": "n", "indicator": "none", "description": "d", "url": "u", "updated_at": at}],
            "default_country": "KR", "active_api_accounts": {"claude": "id \"x\""}, "bots_active_runs": 1, "bots_pending_needs_you": 2,
            "protected_capacity": [{"provider": "claude", "protected_pct": 20.0, "protected_until": at, "note": "n"}],
        }));
        l20_set(&mut v, "/accounts/0", json!({
            "email": "private@example.invalid", "external_account_id": "ext", "plan": "Max", "native_app_note": "note", "preferred_browser": "firefox",
            "task_tags": ["coding", "writing"], "next_renewal_iso": "2035-01-10", "earliest_banked_expiry_hours": 12.25,
            "billing": {"renewal_day": 3, "next_renewal_date": "2035-01-10", "monthly_cost": 200.5, "currency": "USD", "plan_name": "Max",
                "custom_weekly_tokens": 9, "auto_renew": true, "renewal_source": "manual", "extra_credits_is_prepaid": true,
                "manual_promo_credits_usd": 2.0, "manual_promo_credits_expires_at": "2035-01-10", "country": "KR"},
            "banked_resets": [{"id": "g", "label": "Banked A", "expires_at": at, "source": "manual", "grant_id": "gid", "usable_now": true,
                "use_requires_limit": false, "effective_expires_at": at, "cutoff_by_subscription": true, "survival_policy": "s", "clears": ["w"]}],
            "windows": [{"id": "seven_day", "label": "Weekly (7d) \"a\"", "remaining_percent": 80, "used_percent": 20.5, "window_seconds": 604800,
                "resets_at": at, "extra_note": "n"}, {"id": "five_hour", "label": "Session (5h)", "remaining_percent": 33.3, "used_percent": null,
                "window_seconds": 18000, "resets_at": null, "extra_note": null}],
            "session_5h_mode": "capped", "extra_credits_balance": -0.0, "last_synced_at": at, "last_error": "HTTP 401 \u{1F600}", "has_credentials": true,
            "is_active_local": true, "is_active_api_credit": true, "burn_score": 1e-7, "burn_reasons": ["r1", "r2"],
            "perks": {"tier_key": "k", "tier_ambiguous": false, "tier_hint": "h", "effective_country": "KR", "country_source": "s",
                "catalog_updated": "c", "available_count": 1, "caveat_count": 0, "unavailable_count": 0, "unclaimed_action_count": 1,
                "monthly_api_credit_usd": 1.0, "expiring_monthly_credit_usd": 2.0, "items": [{"id": "p", "title": "t \"x\"", "claimed": false}]},
            "api_credit_vault": {"has_key": true, "key_hint": "h", "verified_models": ["m"]},
        }));
        l20_set(&mut v, "/accounts/0/token_estimate", json!({
            "tier_label": "Max", "effective_monthly_usd": 200.0, "price_inferred": true, "weekly_capacity_tokens": 18446744073709551615u64,
            "remaining_weekly_tokens": 5, "banked_reset_tokens": 6, "total_available_tokens": 7, "remaining_weekly_value_usd": 0.1,
            "banked_reset_value_usd": 0.2, "total_available_value_usd": 0.30000000000000004, "expiring_banked_7d_count": 1,
            "expiring_banked_7d_tokens": 2, "expiring_banked_7d_value_usd": 3.5, "daily_burn_target_usd": 4.5, "actual_7d_tokens": 8,
            "estimation_source": "e", "burn_plan": {"deadline_at": at, "must_burn_usd": 1.0, "banked_included": 1},
        }));
        l20_set(&mut v, "/recommendations/0", json!({
            "email": "private@example.invalid", "native_app_note": "note", "task_tags": ["coding"], "score": 99.5, "urgency": "u", "headline": "h",
            "action_tip": "a", "reasons": ["r"], "session_remaining": 33.3, "session_5h_mode": "weekly_only", "remaining_weekly_tokens": 1,
            "total_available_tokens": 2, "remaining_weekly_value_usd": 3.5, "total_available_value_usd": 4.5, "earliest_banked_expiry_hours": 5.5,
            "auto_renew": true, "protected_pct": 20.0, "eligible_remaining_pct": 30.0, "policy_note": "p",
        }));
        for (ptr, fields) in [("/accounts/0", 30), ("/accounts/0/token_estimate", 18), ("/recommendations/0", 30), ("/summary", 14)] {
            let row = v.pointer(ptr).unwrap().as_object().unwrap();
            assert_eq!(row.len(), fields, "{ptr}");
            assert!(row.values().all(|x| !x.is_null()), "{ptr}");
        }
        let text = v.to_string();
        (v, text)
    }

    fn l20_paths(v: &Value, at: String, out: &mut Vec<String>) {
        out.push(at.clone());
        match v {
            Value::Object(m) => for (k, c) in m { l20_paths(c, format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), out); },
            Value::Array(a) => for (i, c) in a.iter().enumerate() { l20_paths(c, format!("{at}/{i}"), out); },
            _ => {}
        }
    }

    fn l20_compare(body: &[u8]) -> Result<&'static str, String> {
        let (old, new) = (old_decode(body), decode_dashboard(body).map_err(str::to_owned));
        match (&old, &new) {
            (Ok(a), Ok(b)) if format!("{a:?}") == format!("{b:?}") => Ok("same Ok"),
            (Err(a), Err(b)) if a == b => Ok(if a.starts_with("Incomplete") { "same Incomplete" } else { "same Invalid" }),
            _ => Err(format!("old={:?} new={:?}", old.map(|_| "ok"), new.map(|_| "ok"))),
        }
    }

    fn l20_run(provider: ProviderKind) {
        let wrong = [json!(null), json!(true), json!(-1), json!(0), json!(1.5), json!(u64::MAX), json!("x"), json!("codex"),
            json!("2035-01-02T03:04:05Z"), json!([]), json!({}), json!([1, "x"]), json!({"x": 1})];
        let (mut tally, mut bad) = (std::collections::BTreeMap::<(&str, &str, &str), usize>::new(), Vec::new());
        for kind in ["plain", "pace", "rich"] {
            let (base, text) = l20_fixture(provider, kind);
            let mut check = |group: &'static str, what: &dyn Fn() -> String, body: &[u8]| match l20_compare(body) {
                Ok(outcome) => *tally.entry((kind, group, outcome)).or_default() += 1,
                Err(e) => { *tally.entry((kind, group, "MISMATCH")).or_default() += 1; bad.push(format!("{kind} {group} {}: {e}", what())); }
            };
            assert_eq!(l20_compare(text.as_bytes()), Ok("same Ok"), "{kind} base");
            let mut paths = Vec::new();
            l20_paths(&base, String::new(), &mut paths);
            for ptr in &paths {
                if let Some((parent, key)) = ptr.rsplit_once('/') {
                    let mut v = base.clone();
                    match v.pointer_mut(parent).unwrap() {
                        Value::Object(m) => { m.remove(&key.replace("~1", "/").replace("~0", "~")).unwrap(); }
                        Value::Array(a) => { a.remove(key.parse().unwrap()); }
                        _ => unreachable!(),
                    }
                    check("delete", &|| ptr.clone(), v.to_string().as_bytes());
                }
                for to in &wrong {
                    let mut v = base.clone();
                    *v.pointer_mut(ptr).unwrap() = to.clone();
                    check(if to.is_null() { "null" } else { "wrong type" }, &|| format!("{ptr} -> {to}"), v.to_string().as_bytes());
                }
                if base.pointer(ptr).unwrap().is_object() {
                    let mut v = base.clone();
                    v.pointer_mut(ptr).unwrap()["added_later"] = json!({"a": [1, null, "x"]});
                    check("extra key", &|| ptr.clone(), v.to_string().as_bytes());
                }
            }
            for cut in 0..text.len() { check("truncated", &|| cut.to_string(), &text.as_bytes()[..cut]); }
        }
        let total: usize = tally.values().sum();
        println!("L20 {provider:?}: {total} cases, {} mismatches", bad.len());
        for (k, n) in &tally { println!("L20   {k:?}: {n}"); }
        assert!(bad.is_empty(), "{:#?}", &bad[..bad.len().min(20)]);
    }

    #[test] fn l20_diff_codex() { l20_run(ProviderKind::Codex); }
    #[test] fn l20_diff_claude() { l20_run(ProviderKind::Claude); }
    #[test] fn l20_diff_antigravity() { l20_run(ProviderKind::Antigravity); }

    // Inputs the daemon's own serialiser cannot produce, where skipping differs from decoding. Printed, not asserted.
    #[test]
    fn l20_probe_edges() {
        let (_, text) = l20_fixture(ProviderKind::Claude, "rich");
        let swap = |from: &str, to: &str| { assert!(text.contains(from), "{from}"); text.replacen(from, to, 1) };
        let deep = format!("{{\"added_later\":{}1{},", "[".repeat(200), "]".repeat(200));
        for (name, body) in [
            ("lone surrogate in a skipped string", swap("\"private@example.invalid\"", "\"\\ud800\"")),
            ("lone surrogate in a decoded string", swap("\"Session (5h)\"", "\"\\ud800\"")),
            ("1e999 in a skipped field", swap("{", "{\"added_later\":1e999,")),
            ("1e999 in a decoded field", swap("\"score\":99.5", "\"score\":1e999")),
            ("200 nested arrays in a skipped field", swap("{", &deep)),
            ("unknown row key that needs an escape", swap("{", "{\"a\\nb\":1,")),
            ("known row key spelled with an escape", swap("\"generated_at\"", "\"generated_\\u0061t\"")),
            ("repeated row key, both well typed", swap("\"enabled\":true", "\"enabled\":false,\"enabled\":true")),
            ("repeated row key, first mistyped", swap("\"enabled\":true", "\"enabled\":\"x\",\"enabled\":true")),
            ("repeated key inside a window", swap("\"id\":\"five_hour\"", "\"id\":\"a\",\"id\":\"five_hour\"")),
            ("leading BOM", format!("\u{feff}{text}")),
            ("surrounding whitespace", format!(" \n{text}\t\r\n ")),
            ("two documents", format!("{text}{text}")),
        ] {
            println!("L20 edge {name}: {:?}", l20_compare(body.as_bytes()));
        }
    }
    // ---- LANE20 TEMPORARY END ----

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
            assert!(full.contains(credit) && full.contains(&format!("End ({}) · Policy {deadline}", fmt_local_date(timestamp(3), ko))));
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
