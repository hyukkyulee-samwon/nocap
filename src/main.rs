mod advisor;
mod analytics;
mod api_credits;
mod chat_api;
mod harness;
mod local_isolation;
mod mcp;
mod models;
mod news;
mod notifier;
mod oauth;
mod perks;
mod providers;
mod remote;
mod sessions;
mod setup;
mod status;
mod store;
mod telegram;
mod updater;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse},
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Utc};
use models::*;
use notifier::Notifier;
use oauth::OAuthManager;
use reqwest::Client;
use serde::Deserialize;
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc};
use store::Store;
use tokio::sync::{Mutex, RwLock};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    services::{ServeDir, ServeFile},
};

struct AppState {
    store: Arc<Store>,
    api_credits: Arc<api_credits::ApiCreditsManager>,
    http: Client,
    news: RwLock<NewsSnapshot>,
    service_status: RwLock<Vec<ServiceStatusItem>>,
    oauth: Arc<OAuthManager>,
    notifier: Arc<Notifier>,
    updater: Arc<updater::UpdateManager>,
    harness: harness::HarnessManager,
    remote: Arc<remote::RemoteGateway>,
    notification_settings_lock: Mutex<()>,
    account_locks: AccountLocks,
    sync_inflight: Arc<InflightSyncs>,
    codex_switch_lock: tokio::sync::Mutex<()>,
    claude_switch_lock: Arc<Mutex<()>>,
    antigravity_switch_lock: Arc<Mutex<()>>,
    auto_start_pass_lock: tokio::sync::Mutex<()>,
    auto_start_last: tokio::sync::Mutex<HashMap<String, (DateTime<Utc>, u32)>>,
    auto_redeem_pass_lock: tokio::sync::Mutex<()>,
    auto_redeem_state: tokio::sync::Mutex<HashMap<String, AutoRedeemAttempt>>,
    last_full_refresh: tokio::sync::Mutex<(tokio::time::Instant, DateTime<Utc>)>,
    last_codex_failover: tokio::sync::Mutex<Option<DateTime<Utc>>>,
    telegram_last_error: RwLock<Option<String>>,
    telegram_pairing: tokio::sync::Mutex<bool>,
    telegram_pairing_nonce: RwLock<Option<(String, DateTime<Utc>)>>,
    web_dist: Option<PathBuf>,
}

#[derive(Default)]
struct AccountLocks(Mutex<HashMap<String, Arc<Mutex<()>>>>);

impl AccountLocks {
    async fn lock_for_account(&self, account_id: &str) -> Arc<Mutex<()>> {
        let mut map = self.0.lock().await;
        Arc::clone(map.entry(account_id.to_owned()).or_default())
    }
}

type InflightSyncOutcome = (providers::SyncMode, bool, Option<AccountRecord>);
type InflightSyncRx = tokio::sync::watch::Receiver<Option<InflightSyncOutcome>>;

#[derive(Default)]
struct InflightSyncs(std::sync::Mutex<HashMap<String, InflightSyncRx>>);

struct InflightSyncGuard {
    map: Arc<InflightSyncs>,
    account_id: String,
}

impl Drop for InflightSyncGuard {
    fn drop(&mut self) {
        let mut guard = self.map.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.account_id);
    }
}

enum InflightSlot {
    Joined(InflightSyncRx),
    Leader(
        tokio::sync::watch::Sender<Option<InflightSyncOutcome>>,
        InflightSyncGuard,
    ),
}

impl InflightSyncs {
    fn acquire_or_join(self: &Arc<Self>, account_id: &str) -> InflightSlot {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rx) = guard.get(account_id) {
            return InflightSlot::Joined(rx.clone());
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        guard.insert(account_id.to_owned(), rx);
        InflightSlot::Leader(
            tx,
            InflightSyncGuard {
                map: Arc::clone(self),
                account_id: account_id.to_owned(),
            },
        )
    }
}

type Resp = axum::response::Response;

/// `(status, {"error": msg})` JSON error response.
fn err(status: StatusCode, msg: impl serde::Serialize) -> Resp {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

/// Picks the Korean or English string for `lang`.
fn tr<'a>(lang: &str, en: &'a str, ko: &'a str) -> &'a str {
    if lang == "ko" { ko } else { en }
}

impl LangQuery {
    fn lang(&self) -> &str {
        self.lang.as_deref().unwrap_or("en")
    }
}

/// Merges `"dashboard": <fresh dashboard>` into a JSON object payload and responds 200.
async fn with_dashboard(state: &AppState, lang: &str, mut body: serde_json::Value) -> Resp {
    body["dashboard"] = serde_json::json!(build_dashboard_full(state, lang).await);
    Json(body).into_response()
}

impl AppState {
    async fn current_pairing_nonce(&self) -> Option<String> {
        let now = Utc::now();
        let guard = self.telegram_pairing_nonce.read().await;
        guard
            .as_ref()
            .filter(|(_, exp)| *exp > now)
            .map(|(n, _)| n.clone())
    }
}

fn parse_perks_args(args: &[String]) -> Result<(Option<&'static str>, bool, &str), &'static str> {
    let mut country = None;
    let mut json = false;
    let mut lang = "en";
    let mut args = args.iter().map(String::as_str);
    while let Some(flag) = args.next() {
        match flag {
            "-h" | "--help" => return Err("HELP"),
            "--country" => {
                let raw = args.next().ok_or("--country requires a country code")?;
                country =
                    Some(perks::normalize_country_code(raw).ok_or("Unsupported country code")?);
            }
            "--json" => json = true,
            "--lang" => {
                lang = args
                    .next()
                    .filter(|l| matches!(*l, "ko" | "en"))
                    .ok_or("--lang requires ko or en")?
            }
            _ => {
                return Err(
                    "Unexpected argument. Usage: nocap perks [--country CODE] [--json] [--lang ko|en]",
                );
            }
        }
    }
    Ok((country, json, lang))
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(|s| s.as_str()) {
        match first {
            "--tunnel-sidecar" => {
                remote::run_tunnel_sidecar_cli(&args[1..]).await;
                return;
            }
            "--mcp" | "mcp" => {
                mcp::run_mcp_stdio().await;
                return;
            }
            "skill" => {
                mcp::print_skill_guide();
                return;
            }
            "perks" => {
                let (country, json, lang) = match parse_perks_args(&args[1..]) {
                    Ok(parsed) => parsed,
                    Err("HELP") => {
                        println!(
                            "Usage: nocap perks [--country KR|US|JP|UK|DE|CA|AU|OTHER] [--json] [--lang ko|en]"
                        );
                        return;
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        std::process::exit(2);
                    }
                };
                mcp::run_cli_perks(country, json, lang).await;
                return;
            }
            "api" => {
                let sub = args.get(1).map(String::as_str).unwrap_or("status");
                mcp::run_cli_api(sub).await;
                return;
            }
            "cook" | "status" | "refresh" => {
                let mut task = None;
                let mut refresh = first == "refresh";
                let full = first == "status";
                let mut bar = false;
                let mut lang = std::env::var("NOCAP_LANG").unwrap_or_else(|_| "en".to_owned());
                let mut i = 1;
                while i < args.len() {
                    match args[i].as_str() {
                        "--task" | "-t" if i + 1 < args.len() => {
                            task = Some(args[i + 1].clone());
                            i += 2;
                        }
                        "--lang" | "-l" if i + 1 < args.len() => {
                            lang = args[i + 1].clone();
                            i += 2;
                        }
                        "--ko" => {
                            lang = "ko".into();
                            i += 1;
                        }
                        "--bar" | "-b" => {
                            bar = true;
                            i += 1;
                        }
                        "--refresh" | "-r" => {
                            refresh = true;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                mcp::run_cli_cook(task, full, bar, refresh, &lang).await;
                return;
            }
            "switch" => {
                let query = args[1..].join(" ");
                mcp::run_switch_cli((args.len() > 1).then_some(query.as_str())).await;
                return;
            }
            "run" => {
                let mut task = None;
                let mut dry_run = false;
                let mut prompt_parts: Vec<String> = Vec::new();
                let mut i = 1;
                while i < args.len() {
                    match args[i].as_str() {
                        "--task" | "-t" if i + 1 < args.len() => {
                            task = Some(args[i + 1].clone());
                            i += 2;
                        }
                        "--dry-run" => {
                            dry_run = true;
                            i += 1;
                        }
                        other => {
                            prompt_parts.push(other.to_owned());
                            i += 1;
                        }
                    }
                }
                let prompt = if prompt_parts.is_empty() {
                    None
                } else {
                    Some(prompt_parts.join(" "))
                };
                mcp::run_cli_smart_run(task, dry_run, prompt).await;
                return;
            }
            "open" => {
                let _ = tokio::process::Command::new("open")
                    .arg("http://127.0.0.1:4747")
                    .status()
                    .await;
                return;
            }
            "update" => {
                let check_only = args.iter().any(|a| a == "--check" || a == "-c");
                updater::run_cli_update(check_only).await;
                return;
            }
            "--version" | "-V" | "version" => {
                println!(
                    "nocap {} ({})",
                    updater::CURRENT_VERSION,
                    updater::CURRENT_COMMIT
                );
                return;
            }
            "--help" | "-h" | "help" => {
                println!(
                    "nocap {} — Multi-account AI quota & burn-priority advisor\n\n\
                     USAGE:\n  \
                       nocap                       Start local server (http://127.0.0.1:4747)\n  \
                       nocap cook [--task T] [--bar] [--ko] [--refresh]\n  \
                       nocap status [--ko]\n  \
                       nocap perks [--country CODE] [--json] [--lang ko|en]\n  \
                       nocap refresh [--ko]\n  \
                       nocap run [--task T] [--dry-run] [prompt]\n  \
                       nocap switch [email|label|id]   List or switch local accounts\n  \
                       nocap open                  Open dashboard in browser\n  \
                       nocap update [--check]      Check or install latest update\n  \
                       nocap --mcp                 Run stdio MCP server\n  \
                       nocap --version             Print version & commit",
                    updater::CURRENT_VERSION
                );
                return;
            }
            other if other.starts_with('-') => {
                eprintln!("Unknown option: {other}. Run `nocap --help` for usage.");
                std::process::exit(2);
            }
            _ => {}
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nocap=info,tower_http=warn".into()),
        )
        .init();

    let store = Arc::new(Store::load());
    let http = providers::build_http_client();
    let oauth = Arc::new(OAuthManager::new());

    tracing::info!("Vault path: {}", store.store_path().display());

    // Resolve static UI directory as an absolute path before constructing AppState
    // so replacing the .app bundle on disk never breaks relative cwd resolution.
    let web_dist = resolve_web_dist();

    let remote_devices_path = store
        .store_path()
        .parent()
        .map(|dir| dir.join("remote_devices.json"));
    // A grants file that cannot be read must not be replaced in silence: the fallback
    // store is empty and forgets every new pairing when the app restarts.
    let (remote_auth, grants_error) = match remote_devices_path
        .as_deref()
        .map(remote::RemoteAuthStore::with_persistence)
    {
        Some(Ok(auth)) => (auth, None),
        Some(Err(err)) => {
            tracing::error!(
                "could not load paired devices ({err}); new pairings will not survive a restart"
            );
            let message = format!(
                "Paired devices could not be loaded ({err}). New pairings will not survive a restart."
            );
            (remote::RemoteAuthStore::new(), Some(message))
        }
        None => (remote::RemoteAuthStore::new(), None),
    };
    let harness_mgr = harness::HarnessManager::new();
    let api_credits = Arc::new(api_credits::ApiCreditsManager::new());
    {
        let mgr_resolve = Arc::clone(&api_credits);
        let store_resolve = Arc::clone(&store);
        let mgr_spend = Arc::clone(&api_credits);
        let store_spend = Arc::clone(&store);
        let mgr_revoke = Arc::clone(&api_credits);
        harness_mgr.set_claude_api_hooks(
            Arc::new(move |thread_id: String, selector: String| {
                let mgr = Arc::clone(&mgr_resolve);
                let st = Arc::clone(&store_resolve);
                Box::pin(async move {
                    let (account_id, session_token, base_url) = mgr
                        .prepare_claude_harness_session(&st, &thread_id, &selector)
                        .await?;
                    Ok(harness::ClaudeApiLaunchEnv {
                        account_id,
                        api_key_or_token: session_token,
                        base_url: Some(base_url),
                        tracked_by_proxy: true,
                    })
                })
            }),
            Arc::new(move |account_id, model, input_tokens, output_tokens, cost_usd| {
                let mgr = Arc::clone(&mgr_spend);
                let st = Arc::clone(&store_spend);
                tokio::spawn(async move {
                    let est = if cost_usd > 0.0 {
                        cost_usd
                    } else {
                        api_credits::estimate_cost_usd_usage(
                            ProviderKind::Claude,
                            &model,
                            api_credits::ApiUsage {
                                input_tokens,
                                output_tokens,
                                cache_read_tokens: 0,
                                cache_write_tokens: 0,
                            },
                        )
                    };
                    mgr.record_spend(
                        &st,
                        &account_id,
                        ProviderKind::Claude,
                        "claude_harness",
                        &model,
                        input_tokens,
                        output_tokens,
                        est,
                        0,
                        200,
                        0,
                    )
                    .await;
                });
            }),
            Arc::new(move |thread_id: String| {
                mgr_revoke.revoke_session_proxy_tokens(&thread_id);
            }),
        );
        let mgr_token_revoke = Arc::clone(&api_credits);
        harness_mgr.set_claude_token_revoke_hook(Arc::new(move |token: String| {
            mgr_token_revoke.revoke_session_proxy_token(&token);
        }));
        let harness_route = harness_mgr.clone();
        api_credits.set_claude_route_hook(Arc::new(
            move |thread_id: String, account_id: String, account_label: String, failovers: usize| {
                harness_route.record_claude_api_route(
                    &thread_id,
                    account_id,
                    account_label,
                    failovers,
                );
            },
        ));
        let mgr_native = Arc::clone(&api_credits);
        let store_native = Arc::clone(&store);
        harness_mgr.set_native_api_runner(Arc::new(move |req, chunk_tx| {
            let mgr = Arc::clone(&mgr_native);
            let st = Arc::clone(&store_native);
            Box::pin(async move {
                let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel();
                let forward = tokio::spawn(async move {
                    while let Some(delta) = delta_rx.recv().await {
                        let mapped = match delta {
                            api_credits::NativeStreamDelta::Text(s) => {
                                harness::NativeApiStreamChunk::TextDelta(s)
                            }
                            api_credits::NativeStreamDelta::Reasoning(s) => {
                                harness::NativeApiStreamChunk::ReasoningDelta(s)
                            }
                        };
                        if chunk_tx.send(mapped).is_err() {
                            break;
                        }
                    }
                });
                let res = match req.provider {
                    chat_protocol::Provider::Codex => {
                        mgr.execute_native_openai_responses_stream(
                            &st,
                            &req.selector,
                            req.model.as_deref(),
                            req.effort.as_deref(),
                            req.history_account_id.as_deref(),
                            req.payload,
                            delta_tx,
                        )
                        .await
                    }
                    chat_protocol::Provider::Antigravity => {
                        mgr.execute_native_gemini_stream(
                            &st,
                            &req.selector,
                            req.model.as_deref(),
                            req.effort.as_deref(),
                            req.payload,
                            delta_tx,
                        )
                        .await
                    }
                    chat_protocol::Provider::Claude => {
                        Err("Claude API 크레딧 모드는 전용 claude -p 경로를 사용합니다.".into())
                    }
                };
                // Wait for any already-queued deltas to flush before returning the completed turn.
                let _ = forward.await;
                let reply = res?;
                Ok(harness::NativeApiModelResponse {
                    account_id: reply.account_id,
                    account_label: reply.account_label,
                    model: reply.model,
                    failovers: reply.failovers,
                    raw_output: reply.raw_output,
                    tool_calls: reply
                        .tool_calls
                        .into_iter()
                        .map(|tc| harness::NativeApiToolCall {
                            call_id: tc.call_id,
                            name: tc.name,
                            arguments: tc.arguments,
                        })
                        .collect(),
                    assistant_text: reply.assistant_text,
                    input_tokens: reply.input_tokens,
                    output_tokens: reply.output_tokens,
                    cached_input_tokens: reply.cached_input_tokens,
                    reasoning_tokens: reply.reasoning_tokens,
                })
            })
        }));
    }
    let remote_gw = Arc::new(remote::RemoteGateway::new(remote_auth));
    if let Some(message) = grants_error {
        remote_gw.set_storage_error(message);
    }

    // Bind port 4747 IMMEDIATELY (0ms) so cold reboots / slow Wi-Fi never block the UI or menu bar!
    let state = Arc::new(AppState {
        store,
        api_credits,
        http,
        news: RwLock::new(NewsSnapshot::default()),
        service_status: RwLock::new(Vec::new()),
        oauth,
        notifier: Arc::new(Notifier::with_mobile_alerts(
            harness_mgr.mobile_alerts().clone(),
        )),
        updater: Arc::new(updater::UpdateManager::new()),
        harness: harness_mgr,
        remote: remote_gw,
        notification_settings_lock: Mutex::default(),
        account_locks: AccountLocks::default(),
        sync_inflight: Arc::new(InflightSyncs::default()),
        codex_switch_lock: tokio::sync::Mutex::new(()),
        claude_switch_lock: Arc::new(Mutex::new(())),
        antigravity_switch_lock: Arc::new(Mutex::new(())),
        auto_start_pass_lock: tokio::sync::Mutex::new(()),
        auto_start_last: tokio::sync::Mutex::new(HashMap::new()),
        auto_redeem_pass_lock: tokio::sync::Mutex::new(()),
        auto_redeem_state: tokio::sync::Mutex::new(HashMap::new()),
        last_full_refresh: tokio::sync::Mutex::new((tokio::time::Instant::now(), Utc::now())),
        last_codex_failover: tokio::sync::Mutex::new(None),
        telegram_last_error: RwLock::new(None),
        telegram_pairing: tokio::sync::Mutex::new(false),
        telegram_pairing_nonce: RwLock::new(None),
        web_dist: web_dist.clone(),
    });

    // Restore a remote gateway that was enabled before this launch (retrying while
    // Tailscale is still starting at login) and restart it if it ever dies by itself.
    let remote_supervisor = chat_api::spawn_remote_supervisor(&state);

    // Background Telegram push dispatcher (mirrors macOS alerts + session completions to Telegram)
    {
        let mut rx = telegram::init_push_channel();
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let cfg = st.store.telegram_settings().await;
                if !cfg.enabled {
                    continue;
                }
                let (Some(token), Some(chat_id)) = (
                    cfg.bot_token.as_deref().filter(|s| !s.is_empty()),
                    cfg.chat_id,
                ) else {
                    continue;
                };
                if !telegram_notice_enabled(&ev.action, &ev.title, cfg.notify_sessions, cfg.notify_alerts) {
                    continue;
                }
                let html = format!(
                    "<b>{}</b>\n{}",
                    telegram::escape_html(&ev.title),
                    telegram::escape_html(&ev.body)
                );
                match telegram::send_message(&st.http, token, chat_id, &html, None).await {
                    Ok(()) => {
                        *st.telegram_last_error.write().await = None;
                    }
                    Err(err) => {
                        *st.telegram_last_error.write().await = Some(err);
                    }
                }
            }
        });
    }

    // Background Telegram 1-click Auto-Pairing & Remote Command Bot (outbound long-polling, zero open ports)
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            run_telegram_bot_loop(st).await;
        });
    }

    // Background Agent Session Completion Watcher (runs every 15s locally — ZERO API calls!)
    // Notifies via macOS + Telegram when an active Claude / Codex / Antigravity session finishes.
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            run_session_done_watcher(st).await;
        });
    }

    // Background auto-update check (15s after boot, then every 6 hours)
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            loop {
                let notify_on = st.store.notifications_enabled().await;
                st.updater.run_background_check(&st.http, notify_on).await;
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    // Background local reset-timer & instant 5h auto-start watcher (runs every 15s locally — ZERO API calls while ticking!)
    // Immediately refreshes any window whose `resets_at` just passed (even if remaining > 5%!) and auto-starts idle 5h clocks.
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            let mut expired_sync_not_before: HashMap<String, (DateTime<Utc>, u32)> = HashMap::new();
            loop {
                ticker.tick().await;
                let now = Utc::now();
                if expired_sync_not_before.len() > 128 {
                    expired_sync_not_before.retain(|_, (nb, _)| (*nb - now).num_minutes() > -60);
                }

                let persisted = st.store.snapshot().await;
                let upcoming = st.news.read().await.upcoming_resets.clone();
                let mut to_refresh = st
                    .notifier
                    .evaluate_reset_timers(&persisted.accounts, &upcoming, &persisted.notifications)
                    .await;

                // Refresh ANY enabled account whose cached window `resets_at` has passed (not only rem <= 5%!),
                // with exponential backoff (45s -> 90s -> ... -> 15m) if offline/401/429 keeps resets_at in the past.
                for acc in &persisted.accounts {
                    if !acc.enabled || (acc.source == AccountSource::Manual && acc.credentials.is_none()) {
                        continue;
                    }
                    let claude_backoff = (acc.provider == ProviderKind::Claude)
                        .then(|| providers::claude::auto_backoff_deadline(&acc.id, now))
                        .flatten();
                    for win in &acc.windows {
                        if let Some(reset_at) = win.resets_at {
                            if reset_at <= now {
                                let exp_key = format!("{}:{}:{}", acc.id, win.id, reset_at.timestamp());
                                let (ready_to_sync, prev_attempts) = match expired_sync_not_before.get(&exp_key) {
                                    None => (true, 0),
                                    Some(&(nb, att)) => (now >= nb, att),
                                };
                                if ready_to_sync {
                                    // If Claude is in active 429 backoff, align next retry right after the
                                    // backoff expires without burning an attempt or firing a no-op task.
                                    if let Some(deadline) = claude_backoff {
                                        expired_sync_not_before.insert(
                                            exp_key,
                                            (deadline + chrono::Duration::seconds(5), prev_attempts),
                                        );
                                        continue;
                                    }
                                    let shift = prev_attempts.min(5);
                                    let delay_secs = (45_i64.saturating_mul(1_i64 << shift)).min(900);
                                    expired_sync_not_before.insert(
                                        exp_key,
                                        (now + chrono::Duration::seconds(delay_secs), prev_attempts.saturating_add(1)),
                                    );
                                    if !to_refresh.contains(&acc.id) {
                                        to_refresh.push(acc.id.clone());
                                    }
                                }
                            }
                        }
                    }
                }

                // Also check if any account already has an unstarted idle 5h window ready to kick off right now
                let mut has_ready_idle_5h = false;
                if persisted.auto_start_5h.enabled {
                    let cooldowns = st.auto_start_last.lock().await;
                    for acc in &persisted.accounts {
                        if !acc.enabled
                            || acc.is_weekly_only()
                            || is_auto_start_blocked_by_error(acc.last_error.as_deref())
                        {
                            continue;
                        }
                        let provider_on = match acc.provider {
                            ProviderKind::Claude => persisted.auto_start_5h.claude,
                            ProviderKind::Antigravity => persisted.auto_start_5h.antigravity,
                            ProviderKind::Codex => persisted.auto_start_5h.codex,
                        };
                        if !provider_on {
                            continue;
                        }
                        for (win_id, _) in startable_5h_windows(acc, now) {
                            let ck = format!("{}:{}", acc.id, win_id);
                            if cooldowns.get(&ck).is_none_or(|&(nb, _)| now >= nb) {
                                has_ready_idle_5h = true;
                                break;
                            }
                        }
                        if has_ready_idle_5h {
                            break;
                        }
                    }
                }

                let has_due_auto_redeem = {
                    let states = st.auto_redeem_state.lock().await;
                    has_any_due_auto_redeem(&persisted, &states, now)
                };

                if !to_refresh.is_empty() || has_ready_idle_5h || has_due_auto_redeem {
                    let st_ref = Arc::clone(&st);
                    let snapshot_read_at = now;
                    tokio::spawn(async move {
                        if !to_refresh.is_empty() {
                            // Brief grace delay so upstream servers flip resets_at cleanly before refreshing
                            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                            let mut any_synced = false;
                            for acc_id in to_refresh {
                                // Re-check after the grace sleep so a startup/periodic/manual sync that just
                                // completed and updated resets_at does not trigger a duplicate Reset call.
                                if let Some(curr) = st_ref.store.account_by_id(&acc_id).await {
                                    if !should_run_reset_sync_after_grace(&curr, snapshot_read_at, Utc::now()) {
                                        continue;
                                    }
                                }
                                let _ = sync_account_serialized_with_mode(
                                    &st_ref,
                                    &acc_id,
                                    providers::SyncMode::Reset,
                                )
                                .await;
                                any_synced = true;
                            }
                            if any_synced {
                                evaluate_notifications_now(&st_ref).await;
                            }
                        }
                        if has_due_auto_redeem {
                            run_auto_redeem_banked_pass(&st_ref).await;
                        }
                        run_auto_start_5h_pass(&st_ref).await;
                    });
                }
            }
        });
    }

    // Background startup: fast provider status check (independent of slower news fetch)
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let initial_status = status::fetch_service_statuses(&st.http).await;
            *st.service_status.write().await = initial_status;
        });
    }

    {
        let lock = Arc::clone(&state.antigravity_switch_lock);
        tokio::spawn(async move {
            let _guard = lock.lock().await;
            providers::antigravity::refresh_active_local_email_cache().await;
        });
    }

    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let has_claude = st
                .store
                .snapshot()
                .await
                .accounts
                .iter()
                .any(|a| a.provider == ProviderKind::Claude && a.enabled);
            if has_claude {
                let _guard = st.claude_switch_lock.lock().await;
                providers::claude::refresh_active_local_identity_cache().await;
            }
        });
    }

    // Background startup: initial news fetch + non-intrusive local discovery + quota sync
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let lock_outcome = local_isolation::enforce_claude_local_only_lockdown();
            if !lock_outcome.errors.is_empty() {
                tracing::warn!(
                    "Claude local-only lockdown warnings: {}",
                    lock_outcome.errors.join("; ")
                );
            }
            let initial_news = news::fetch_news(&st.http).await;
            *st.news.write().await = initial_news;

            if let Err(error) = discover_accounts(&st, false, true).await {
                tracing::warn!("Local account discovery failed: {error}");
            }
            // Refresh all existing accounts once (skipping accounts just synced by local discovery),
            // then evaluate alerts, Codex auto-failover & idle 5h auto-start.
            refresh_all_accounts_with_mode(&st, providers::SyncMode::Auto).await;
            let _ = st.api_credits.sync_all_admin_costs(&st.store).await;
            evaluate_notifications_now(&st).await;
            run_codex_auto_failover(&st).await;
            run_auto_redeem_banked_pass(&st).await;
            run_auto_start_5h_pass(&st).await;
        });
    }

    // Periodic background refresh using user-configured interval (default 10m; 5/10/15/30m in Settings).
    // Accounts with armed Extra Credits at <= 15% remaining are polled on their own shorter overage
    // cadence (2m Codex/Antigravity, 5m Claude) without accelerating unrelated accounts or feeds.
    // Tracks both monotonic `Instant` and wall-clock `Utc` so macOS sleep/wake triggers promptly
    // while remaining immune to backwards system-clock jumps.
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let mut last_overage_attempt: HashMap<String, (tokio::time::Instant, DateTime<Utc>)> =
                HashMap::new();
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume immediate 0ms tick because the startup task already runs the initial sync.
            tick.tick().await;
            loop {
                tick.tick().await;
                let snap = st.store.snapshot().await;
                let base_mins = normalized_sync_interval_mins(snap.sync_interval_mins);
                let base_interval = std::time::Duration::from_secs(u64::from(base_mins) * 60);
                let now_inst = tokio::time::Instant::now();
                let now_wall = Utc::now();
                let (last_full_inst, last_full_wall) = *st.last_full_refresh.lock().await;

                if is_interval_elapsed(last_full_inst, last_full_wall, base_interval, now_inst, now_wall) {
                    *st.last_full_refresh.lock().await = (now_inst, now_wall);
                    let lock_outcome = local_isolation::enforce_claude_local_only_lockdown();
                    if lock_outcome.desktop_config_flipped {
                        notifier::enqueue_notification(
                            "🔒 Claude Remote Control 자동 재차단",
                            "Claude.app 설정에서 원격 제어가 다시 켜져 있어 자동으로 껐습니다. Claude.app을 재시작하면 반영됩니다.",
                            "open_dashboard",
                        );
                    }
                    let (_, _, latest_news, latest_status) = tokio::join!(
                        refresh_all_accounts_with_mode(&st, providers::SyncMode::Auto),
                        st.api_credits.sync_all_admin_costs(&st.store),
                        news::fetch_news(&st.http),
                        status::fetch_service_statuses(&st.http),
                    );
                    *st.news.write().await = latest_news;
                    *st.service_status.write().await = latest_status;
                    evaluate_notifications_now(&st).await;
                    run_codex_auto_failover(&st).await;
                    run_auto_start_5h_pass(&st).await;
                    // Keep ~/Library/Application Support/nocap/history.json up to date even when UI is closed
                    let st_hist = Arc::clone(&st);
                    tokio::spawn(async move {
                        let _ = compute_analytics_for_state(&st_hist, analytics::AnalyticsRange::Days30).await;
                    });
                    last_overage_attempt.clear();
                    continue;
                }

                let due_overage_ids = select_due_overage_account_ids(
                    &snap.accounts,
                    &last_overage_attempt,
                    (last_full_inst, last_full_wall),
                    (now_inst, now_wall),
                );
                if !due_overage_ids.is_empty() {
                    for id in &due_overage_ids {
                        last_overage_attempt.insert(id.clone(), (now_inst, now_wall));
                    }
                    if last_overage_attempt.len() > 64 {
                        last_overage_attempt.retain(|id, _| snap.accounts.iter().any(|a| a.id == *id));
                    }
                    for id in due_overage_ids {
                        let _ = sync_account_serialized_with_mode(&st, &id, providers::SyncMode::Auto).await;
                    }
                    evaluate_notifications_now(&st).await;
                    run_codex_auto_failover(&st).await;
                    run_auto_start_5h_pass(&st).await;
                }
            }
        });
    }

    let allowed_origins = allowed_local_origins();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE, header::ACCEPT]);

    let api = Router::new()
        .route("/perks", get(get_perks))
        .route("/settings/region", patch(patch_region))
        .route("/accounts/{id}/perks/{perk_id}/claim", post(claim_perk))
        .route("/accounts/{id}/perks/{perk_id}/open", post(open_perk))
        .route_layer(axum::middleware::map_response(sanitize_perks_rejection))
        .route("/api-credits/status", get(get_api_credits_status))
        .route("/api-credits/discover-keys", post(post_discover_api_keys))
        .route("/api-credits/sync", post(post_sync_all_api_credits))
        .route(
            "/api-credits/run",
            post(post_api_credits_run).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/accounts/{id}/api-key",
            post(post_account_api_key).delete(delete_account_api_key),
        )
        .route(
            "/accounts/{id}/admin-api-key",
            post(post_account_admin_api_key).delete(delete_account_admin_api_key),
        )
        .route(
            "/accounts/{id}/api-credits/sync",
            post(post_sync_account_api_credits),
        )
        .route(
            "/accounts/{id}/api-credits/web-balance-parse",
            post(post_api_credit_web_balance_parse),
        )
        .route(
            "/accounts/{id}/api-key/open-keys",
            post(post_open_account_api_keys_page),
        )
        .route("/accounts/{id}/api-key/test", post(post_test_account_api_key))
        .route(
            "/accounts/{id}/api-key/reset-exhausted",
            post(post_reset_account_api_key_exhausted),
        )
        .route("/health", get(health))
        .route("/dashboard", get(get_dashboard))
        .route("/cook", get(get_cook_order))
        .route("/refresh", post(post_refresh_all))
        .route("/discover", post(post_discover))
        .route("/accounts", post(post_manual_account))
        .route("/accounts/{id}", patch(patch_account))
        .route("/accounts/{id}", delete(delete_account))
        .route("/accounts/{id}/refresh", post(post_refresh_one))
        .route(
            "/accounts/{id}/activate-api-credits",
            post(post_activate_api_credits).delete(delete_activate_api_credits),
        )
        .route("/accounts/{id}/activate-codex", post(post_activate_codex))
        .route("/accounts/{id}/activate-claude", post(post_activate_claude))
        .route("/accounts/{id}/activate-antigravity", post(post_activate_antigravity))
        .route("/accounts/{id}/start-5h", post(post_start_5h_window))
        .route("/accounts/{id}/probe-reset", post(post_probe_account_reset))
        .route("/accounts/{id}/open-usage", post(post_open_account_usage))
        .route("/accounts/{id}/open-claude-app", post(post_open_claude_app))
        .route(
            "/accounts/{id}/google-billing-parse",
            post(post_google_billing_parse),
        )
        .route(
            "/accounts/{id}/claude-billing-parse",
            post(post_claude_billing_parse),
        )
        .route(
            "/accounts/{id}/banked-resets/{credit_id}/use",
            post(post_use_banked_reset),
        )
        .route("/browsers", get(get_browsers))
        .route("/analytics", get(get_analytics))
        .route("/analytics/export", get(get_analytics_export).post(post_analytics_export_file))
        .route("/status", get(get_service_status))
        .route("/prefs", patch(patch_prefs))
        .route("/auto-start-5h", patch(patch_auto_start_5h))
        .route("/auto-redeem-banked", patch(patch_auto_redeem_banked))
        .route("/news/refresh", post(post_refresh_news))
        .route("/promos", post(post_promo))
        .route("/promos/{id}", delete(delete_promo))
        .route("/notifications", patch(patch_notifications))
        .route("/notifications/test", post(post_test_notification))
        .route("/notifications/drain", get(get_drain_notifications))
        .route("/telegram/status", get(get_telegram_status))
        .route("/telegram/pair", post(post_telegram_pair))
        .route("/telegram/settings", patch(patch_telegram_settings))
        .route("/telegram/test", post(post_telegram_test))
        .route("/telegram", delete(delete_telegram))
        .route("/oauth/start", post(post_oauth_start))
        .route("/oauth/sessions/{id}", get(get_oauth_session))
        .route("/oauth/sessions/{id}/code", post(post_oauth_code))
        .route("/oauth/sessions/{id}/open", post(post_oauth_open_browser))
        .route("/oauth/google/callback", get(get_google_callback))
        .route("/sessions", get(get_sessions))
        .route("/sessions/{provider}/{id}", get(get_session_detail))
        .route("/sessions/open", post(post_open_native_app))
        .route("/sessions/send", post(post_send_session_prompt))
        .route("/sessions/stop", post(post_stop_session_run))
        .route("/sessions/new", post(post_start_new_session))
        .route(
            "/harness/capabilities",
            get(chat_api::get_harness_capabilities),
        )
        .route("/harness/commands", get(chat_api::desktop_harness::commands))
        .route("/harness/files", get(chat_api::desktop_harness::files))
        .route(
            "/harness/attachments",
            post(chat_api::desktop_harness::attachments).layer(axum::extract::DefaultBodyLimit::max(
                chat_api::desktop_harness::REQUEST_LIMIT,
            )),
        )
        .route(
            "/harness/threads",
            get(chat_api::get_harness_threads).post(chat_api::post_harness_thread),
        )
        .route(
            "/harness/threads/{id}",
            get(chat_api::get_harness_thread_snapshot).delete(chat_api::delete_harness_thread),
        )
        .route(
            "/harness/git-status",
            get(chat_api::get_harness_git_status),
        )
        .route(
            "/harness/worktrees",
            post(chat_api::post_harness_worktree).delete(chat_api::delete_harness_worktree),
        )
        .route(
            "/harness/threads/{id}/share",
            patch(chat_api::patch_harness_share),
        )
        .route(
            "/harness/threads/{id}/turns",
            post(chat_api::post_harness_turn),
        )
        .route(
            "/harness/threads/{id}/steer",
            post(chat_api::post_harness_steer),
        )
        .route(
            "/harness/threads/{id}/interrupt",
            post(chat_api::post_harness_interrupt),
        )
        .route(
            "/harness/threads/{id}/command",
            post(chat_api::post_harness_thread_command),
        )
        .route(
            "/harness/threads/{id}/side-question",
            post(chat_api::post_harness_side_question),
        )
        .route(
            "/harness/threads/{id}/settings",
            patch(chat_api::patch_harness_settings),
        )
        .route(
            "/harness/approvals/{approval_id}",
            post(chat_api::post_harness_approval),
        )
        .route("/remote/status", get(chat_api::get_remote_status))
        .route("/remote/isolation", get(get_local_isolation))
        .route("/remote/isolation/action", post(post_local_isolation_action))
        .route("/remote/enable", post(chat_api::post_remote_enable))
        .route("/remote/disable", post(chat_api::post_remote_disable))
        .route("/remote/ensure", post(chat_api::post_remote_ensure))
        .route("/remote/pairings", post(chat_api::post_remote_pairing))
        .route(
            "/remote/devices/{device_id}",
            delete(chat_api::delete_remote_device).patch(chat_api::patch_remote_device),
        )
        .route("/setup/status", get(get_setup_status))
        .route("/setup/open-settings", post(post_open_settings))
        .route("/setup/install-cli", post(post_install_cli))
        .route("/setup/autostart", post(post_set_launch_at_login))
        .route("/setup/app-ax", post(post_parent_app_ax))
        .route("/update/status", get(get_update_status))
        .route("/update/check", get(get_update_check))
        .route("/update/apply", post(post_update_apply))
        .route("/update/prefs", patch(patch_update_prefs))
        .fallback(chat_api::api_not_found);

    let v1_proxy = Router::new()
        .route("/models", get(proxy_v1_models))
        .route("/chat/completions", post(proxy_v1_chat_completions))
        .route("/responses", post(proxy_v1_responses))
        .route("/images/generations", post(proxy_v1_images_generations))
        .route("/messages", post(proxy_v1_anthropic_messages))
        .route("/messages/count_tokens", post(proxy_v1_anthropic_count_tokens))
        .route("/anthropic/v1/messages", post(proxy_v1_anthropic_messages))
        .route(
            "/anthropic/v1/messages/count_tokens",
            post(proxy_v1_anthropic_count_tokens),
        )
        .fallback(proxy_v1_not_found)
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            require_v1_proxy_auth,
        ));

    let shutdown_state = Arc::clone(&state);
    let mut app = Router::new()
        .route("/ws/chat", axum::routing::any(chat_api::ws_chat))
        .nest("/api", api)
        .nest("/v1", v1_proxy)
        .layer(cors)
        .with_state(state);

    if let Some(dist) = web_dist {
        tracing::info!("Serving web UI from {}", dist.display());
        let serve = ServeDir::new(&dist)
            .not_found_service(ServeFile::new(dist.join("index.html")));
        app = app
            .fallback_service(serve)
            .layer(axum::middleware::from_fn(no_cache_html_middleware));
    } else {
        tracing::warn!("web/dist directory not found; serving API only");
    }

    // Apply local Host / Origin / Sec-Fetch-Site defense outermost so DNS rebinding and
    // cross-site browser requests are blocked on both API and static routes (while allowing
    // WKWebView, local CLI/curl, and Google OAuth top-level GET redirect).
    app = app.layer(axum::middleware::from_fn(local_security_middleware));

    let addr = SocketAddr::from(([127, 0, 0, 1], 4747));
    tracing::info!("nocap running at http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind 127.0.0.1:4747");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(unix)]
            let parent_exited = {
                use tokio::signal::unix::{SignalKind, signal};
                let mut terminate =
                    signal(SignalKind::terminate()).expect("install SIGTERM handler");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => false,
                    _ = terminate.recv() => false,
                    _ = wait_for_parent_exit() => true,
                }
            };
            #[cfg(not(unix))]
            let parent_exited = {
                let _ = tokio::signal::ctrl_c().await;
                false
            };
            // Stop the supervisor first, or it would restart the gateway being shut down.
            // The saved settings stay as they are: the next launch restores the gateway.
            if let Some(supervisor) = remote_supervisor {
                supervisor.abort();
                let _ = supervisor.await;
            }
            if parent_exited {
                // A crashed GUI has no successor to adopt a detached tunnel.
                shutdown_state.remote.stop().await;
            } else {
                shutdown_state.remote.shutdown_for_process_exit().await;
            }
            shutdown_state.harness.shutdown().await;
        })
        .await
        .expect("server error");
}

#[cfg(unix)]
async fn wait_for_parent_exit() {
    let expected = std::env::var("NOCAP_PARENT_PID")
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 1);
    let Some(expected) = expected else {
        return std::future::pending().await;
    };
    unsafe extern "C" {
        fn getppid() -> i32;
    }
    // getppid has no arguments or preconditions.
    while unsafe { getppid() } as u32 == expected {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    tracing::info!("Parent app exited, shutting down nocap-server");
}

fn telegram_notice_enabled(action: &str, title: &str, sessions: bool, alerts: bool) -> bool {
    if matches!(action, "open_sessions" | "open_session_chat") || harness::is_completion_notice(title) {
        sessions
    } else {
        alerts
    }
}

const LOCAL_ORIGINS: &[&str] = &[
    "http://127.0.0.1:4747",
    "http://localhost:4747",
    "http://[::1]:4747",
    #[cfg(debug_assertions)]
    "http://127.0.0.1:5173",
    #[cfg(debug_assertions)]
    "http://localhost:5173",
];

fn allowed_local_origins() -> Vec<HeaderValue> {
    LOCAL_ORIGINS
        .iter()
        .copied()
        .map(HeaderValue::from_static)
        .collect()
}

fn is_allowed_origin(origin: &str) -> bool {
    LOCAL_ORIGINS.contains(&origin.trim())
}

fn is_allowed_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    matches!(
        h.as_str(),
        "127.0.0.1:4747" | "localhost:4747" | "[::1]:4747"
    )
}

fn check_local_headers(headers: &axum::http::HeaderMap) -> Result<(), &'static str> {
    let mut hosts = headers.get_all(header::HOST).iter();
    if !hosts
        .next()
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_allowed_host)
        || hosts.next().is_some()
    {
        return Err("Forbidden host");
    }

    // Non-browser clients can omit Origin. If supplied, it must be a single local origin.
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if let Some(origin) = origins.next() {
        if !origin.to_str().is_ok_and(is_allowed_origin) || origins.next().is_some() {
            return Err("Forbidden origin");
        }
    }
    Ok(())
}

async fn local_security_middleware(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Err(message) = check_local_headers(req.headers()) {
        return (StatusCode::FORBIDDEN, message).into_response();
    }

    let path = req.uri().path();
    let method = req.method();
    let is_oauth_callback = method == Method::GET && path == "/api/oauth/google/callback";

    // 3. Strict Sec-Fetch-Site check on `/api/*`, `/ws/*`, and `/v1/*` — stops simple-request CSRF & cross-site WS hijacking
    if path.starts_with("/api/") || path.starts_with("/ws/") || path.starts_with("/v1/") {
        if let Some(sfs) = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
        {
            let allowed = matches!(sfs, "same-origin" | "none")
                || (is_oauth_callback
                    && req
                        .headers()
                        .get("sec-fetch-mode")
                        .and_then(|v| v.to_str().ok())
                        == Some("navigate"));
            if !allowed {
                return (StatusCode::FORBIDDEN, "Forbidden cross-site API request").into_response();
            }
        }
        // 4. Referer fallback on state-changing API requests when Origin is absent
        if method != Method::GET && method != Method::HEAD && method != Method::OPTIONS {
            if let Some(referer) = req
                .headers()
                .get(header::REFERER)
                .and_then(|v| v.to_str().ok())
            {
                let ref_ok = url::Url::parse(referer)
                    .ok()
                    .map(|u| u.origin().ascii_serialization())
                    .is_some_and(|orig| is_allowed_origin(&orig));
                if !ref_ok {
                    return (StatusCode::FORBIDDEN, "Forbidden referer").into_response();
                }
            }
        }
    }

    next.run(req).await
}

async fn no_cache_html_middleware(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_get_or_head = matches!(req.method(), &Method::GET | &Method::HEAD);
    let path = req.uri().path().to_owned();
    let mut resp = next.run(req).await;
    let is_html = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/html"));
    if is_get_or_head
        && resp.status() == StatusCode::OK
        && path.starts_with("/assets/")
        && !path.ends_with(".html")
        && !is_html
    {
        resp.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    } else if path == "/" || path.ends_with(".html") || !path.starts_with("/assets/") || is_html {
        resp.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache, no-store, must-revalidate"),
        );
    }
    resp
}

fn resolve_web_dist() -> Option<PathBuf> {
    // Always return an ABSOLUTE path so that if nocap.app is replaced in-place during an upgrade,
    // ServeDir resolves from `/` on disk instead of hitting ENOENT on an unlinked cwd vnode.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            // Inside nocap.app/Contents/Resources/nocap-server -> Contents/Resources/web/dist
            let sibling = parent.join("web/dist");
            if sibling.join("index.html").is_file() {
                return Some(sibling);
            }
            // Inside target/release/nocap -> repo/web/dist
            if let Some(root) = parent.parent().and_then(|p| p.parent()) {
                let repo_dist = root.join("web/dist");
                if repo_dist.join("index.html").is_file() {
                    return Some(repo_dist);
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd_dist = cwd.join("web/dist");
        if cwd_dist.join("index.html").is_file() {
            return Some(cwd_dist);
        }
    }
    let app_dist = PathBuf::from("/Applications/nocap.app/Contents/Resources/web/dist");
    if app_dist.join("index.html").is_file() {
        return Some(app_dist);
    }
    None
}

fn normalized_sync_interval_mins(raw: u32) -> u32 {
    match raw {
        5 | 10 | 15 | 30 => raw,
        _ => 10,
    }
}

fn is_near_overage_account(acc: &AccountRecord) -> bool {
    acc.enabled
        && acc.extra_credits_balance.is_some_and(|b| b > 0.0)
        && acc.windows.iter().any(|w| {
            (is_aggregate_weekly_window(w) || is_primary_5h_window(w))
                && w.remaining_percent.is_some_and(|r| r <= 15.0)
        })
}

fn overage_poll_interval(provider: ProviderKind) -> std::time::Duration {
    match provider {
        // Anthropic's /api/oauth/usage enforces strict sliding-window 429 limits; keep a >=5m floor.
        ProviderKind::Claude => std::time::Duration::from_secs(5 * 60),
        ProviderKind::Codex | ProviderKind::Antigravity => std::time::Duration::from_secs(2 * 60),
    }
}

fn is_interval_elapsed(
    since_inst: tokio::time::Instant,
    since_wall: DateTime<Utc>,
    interval: std::time::Duration,
    now_inst: tokio::time::Instant,
    now_wall: DateTime<Utc>,
) -> bool {
    if now_inst.saturating_duration_since(since_inst) >= interval {
        return true;
    }
    let chrono_interval = chrono::Duration::from_std(interval).unwrap_or(chrono::Duration::MAX);
    now_wall - since_wall >= chrono_interval
}

fn select_due_overage_account_ids(
    accounts: &[AccountRecord],
    last_attempt: &HashMap<String, (tokio::time::Instant, DateTime<Utc>)>,
    last_full_refresh: (tokio::time::Instant, DateTime<Utc>),
    now: (tokio::time::Instant, DateTime<Utc>),
) -> Vec<String> {
    accounts
        .iter()
        .filter(|acc| is_near_overage_account(acc))
        .filter(|acc| {
            let (since_inst, since_wall) = last_attempt
                .get(&acc.id)
                .copied()
                .unwrap_or(last_full_refresh);
            is_interval_elapsed(
                since_inst,
                since_wall,
                overage_poll_interval(acc.provider),
                now.0,
                now.1,
            )
        })
        .map(|acc| acc.id.clone())
        .collect()
}

fn auto_sync_freshness_window(provider: ProviderKind) -> chrono::Duration {
    match provider {
        ProviderKind::Claude => chrono::Duration::seconds(90),
        ProviderKind::Codex | ProviderKind::Antigravity => chrono::Duration::seconds(20),
    }
}

fn manual_sync_dedup_window(provider: ProviderKind) -> chrono::Duration {
    match provider {
        ProviderKind::Claude => chrono::Duration::seconds(15),
        ProviderKind::Codex | ProviderKind::Antigravity => chrono::Duration::seconds(5),
    }
}

fn is_fresh_for_auto_sync(acc: &AccountRecord, now: DateTime<Utc>) -> bool {
    if acc.last_error.is_some() {
        return false;
    }
    acc.last_synced_at.is_some_and(|synced_at| {
        let age = now - synced_at;
        age >= chrono::Duration::zero() && age < auto_sync_freshness_window(acc.provider)
    })
}

fn is_just_synced_cleanly(acc: &AccountRecord, now: DateTime<Utc>) -> bool {
    if acc.last_error.is_some() {
        return false;
    }
    acc.last_synced_at.is_some_and(|synced_at| {
        let age = now - synced_at;
        age >= chrono::Duration::zero() && age < manual_sync_dedup_window(acc.provider)
    })
}

fn has_expired_window(acc: &AccountRecord, now: DateTime<Utc>) -> bool {
    acc.windows
        .iter()
        .any(|w| w.resets_at.is_some_and(|reset_at| reset_at <= now))
}

fn should_run_reset_sync_after_grace(
    acc: &AccountRecord,
    snapshot_read_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    if acc.last_error.is_none()
        && acc.last_synced_at.is_some_and(|t| t >= snapshot_read_at)
        && !has_expired_window(acc, now)
    {
        return false;
    }
    true
}

fn sync_mode_rank(mode: providers::SyncMode) -> u8 {
    match mode {
        providers::SyncMode::Auto => 0,
        providers::SyncMode::Reset => 1,
        providers::SyncMode::Manual => 2,
    }
}

fn is_rate_limit_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("429") || lower.contains("too many requests") || lower.contains("rate limit")
}

fn is_auto_start_blocked_by_error(error: Option<&str>) -> bool {
    error.is_some_and(|e| is_auth_error(e) || is_rate_limit_error(e))
}

fn auto_start_error_backoff_mins(prev_failures: u32, error: &str) -> (i64, u32) {
    let failures = prev_failures.saturating_add(1);
    if is_auth_error(error) {
        return (60, failures);
    }
    let mins = match failures {
        1 => 2,
        2 => 5,
        3 => 15,
        4 => 30,
        _ => 60,
    };
    (mins, failures)
}

/// Serializes provider sync per account inside a spawned task so client disconnects never abort
/// mid-rotation, concurrent refreshes coalesce onto a single upstream call instead of firing
/// duplicate requests, and out-of-band OAuth re-logins are never overwritten by stale syncs.
async fn sync_account_serialized(state: &AppState, account_id: &str) -> Option<AccountRecord> {
    sync_account_serialized_with_mode(state, account_id, providers::SyncMode::Manual).await
}

async fn sync_account_serialized_with_mode(
    state: &AppState,
    account_id: &str,
    mode: providers::SyncMode,
) -> Option<AccountRecord> {
    for attempt in 0..2 {
        // Resolve the per-account lock BEFORE acquiring leader status so there is no `.await`
        // between registering in `sync_inflight` and spawning the detached worker task.
        let acc_lock = state.account_locks.lock_for_account(account_id).await;
        let (tx, inflight_guard) = match state.sync_inflight.acquire_or_join(account_id) {
            InflightSlot::Joined(mut rx) => {
                if let Ok(done) = rx.wait_for(|v| v.is_some()).await {
                    if let Some((leader_mode, attempted, result)) = done.clone() {
                        // If a higher-priority caller (Manual/Reset) joined an Auto leader that
                        // skipped without hitting upstream, loop once to run with our own mode.
                        if !attempted
                            && attempt == 0
                            && sync_mode_rank(mode) > sync_mode_rank(leader_mode)
                        {
                            continue;
                        }
                        return result;
                    }
                }
                return state.store.account_by_id(account_id).await;
            }
            InflightSlot::Leader(tx, guard) => (tx, guard),
        };

        let store = Arc::clone(&state.store);
        let http = state.http.clone();
        let id = account_id.to_owned();
        return tokio::spawn(async move {
            let _inflight_guard = inflight_guard;
            let _guard = acc_lock.lock().await;
            let (attempted, result) = match store.account_by_id(&id).await {
                None => (false, None),
                Some(mut acc) => {
                    let now = Utc::now();
                    let skip_fresh = match mode {
                        providers::SyncMode::Auto => is_fresh_for_auto_sync(&acc, now),
                        providers::SyncMode::Reset => {
                            is_just_synced_cleanly(&acc, now) && !has_expired_window(&acc, now)
                        }
                        providers::SyncMode::Manual => is_just_synced_cleanly(&acc, now),
                    };
                    if skip_fresh {
                        (false, Some(acc))
                    } else {
                        let pre_creds = acc.credentials.clone();
                        let did_attempt =
                            providers::sync_account_with_mode(&http, &mut acc, mode).await;
                        if did_attempt {
                            let merged = store
                                .merge_sync_result_guarded(&acc, pre_creds.as_ref(), true)
                                .await
                                .ok()
                                .flatten();
                            (true, merged)
                        } else {
                            (false, Some(acc))
                        }
                    }
                }
            };
            drop(_inflight_guard);
            let _ = tx.send(Some((mode, attempted, result.clone())));
            result
        })
        .await
        .ok()
        .flatten();
    }
    state.store.account_by_id(account_id).await
}

async fn refresh_all_accounts(state: &AppState) {
    refresh_all_accounts_with_mode(state, providers::SyncMode::Manual).await;
}

async fn refresh_all_accounts_with_mode(state: &AppState, mode: providers::SyncMode) {
    if let Ok(_guard) = state.antigravity_switch_lock.try_lock() {
        providers::antigravity::refresh_active_local_email_cache().await;
    }
    for id in state.store.enabled_account_ids().await {
        let _ = sync_account_serialized_with_mode(state, &id, mode).await;
    }
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let ui_ok = state
        .web_dist
        .as_ref()
        .is_some_and(|d| d.join("index.html").is_file());
    Json(serde_json::json!({
        "ok": true,
        "ui_ok": ui_ok,
        "app": "nocap",
        "version": updater::CURRENT_VERSION,
        "commit": updater::CURRENT_COMMIT,
        "pid": std::process::id(),
    }))
}

#[derive(Deserialize)]
struct IsolationActionReq {
    provider: String,
}

async fn get_local_isolation() -> impl IntoResponse {
    Json(local_isolation::inspect_local_isolation().await)
}

async fn post_local_isolation_action(
    Json(req): Json<IsolationActionReq>,
) -> impl IntoResponse {
    match local_isolation::stop_provider_remote(req.provider.trim()).await {
        Ok(report) => (StatusCode::OK, Json(serde_json::json!(report))).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
struct LangQuery {
    lang: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerksQuery {
    country: Option<String>,
    lang: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionPatchReq {
    default_country: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimPerkReq {
    claimed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenPerkReq {
    browser: Option<String>,
    target: Option<String>,
}

fn perks_error(status: StatusCode, message: &'static str) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

// Axum's default extractor errors can include caller-supplied field names and values.
async fn sanitize_perks_rejection(response: axum::response::Response) -> axum::response::Response {
    if response.status().is_client_error()
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_none_or(|h| h != "application/json")
    {
        return perks_error(response.status(), "Invalid perks request");
    }
    response
}

fn optional_country(raw: Option<&str>) -> Result<Option<&'static str>, &'static str> {
    raw.filter(|s| !s.is_empty())
        .map(|s| perks::normalize_country_code(s).ok_or("Unsupported country code"))
        .transpose()
}

fn perk_action_error(error: perks::PerkError) -> axum::response::Response {
    use perks::PerkError::*;
    let (status, message) = match error {
        UnknownPerk => (StatusCode::NOT_FOUND, "Unknown perk"),
        NotEligibleForAccount => (
            StatusCode::BAD_REQUEST,
            "Account is not eligible for this perk",
        ),
        UnavailableInRegion => (StatusCode::BAD_REQUEST, "Perk unavailable in this region"),
        NoActionUrl => (StatusCode::BAD_REQUEST, "Perk has no action URL"),
    };
    perks_error(status, message)
}

#[derive(serde::Serialize, Deserialize)]
struct AccountPerks {
    account_id: String,
    perks: AccountPerksSummary,
}

#[derive(serde::Serialize, Deserialize)]
struct PerksReport {
    default_country: Option<String>,
    resolved_default_country: String,
    accounts: Vec<AccountPerks>,
}

impl PerksReport {
    fn resolve(snapshot: &PersistedStore, country: Option<&str>, lang: &str) -> Self {
        let tz = perks::detect_host_iana_tz();
        let default = snapshot.default_country.as_deref();
        let accounts = snapshot
            .accounts
            .iter()
            .map(|account| AccountPerks {
                account_id: account.id.clone(),
                perks: perks::resolve_account_perks(
                    account,
                    default,
                    tz.as_deref(),
                    country,
                    lang.eq_ignore_ascii_case("ko"),
                ),
            })
            .collect();
        Self {
            default_country: snapshot.default_country.clone(),
            resolved_default_country: perks::resolve_default_country(default, tz.as_deref()).into(),
            accounts,
        }
    }

    fn attach(self, dash: &mut DashboardResponse) {
        // Dashboard rows are sorted by burn priority, independently of store order.
        let mut by_id: HashMap<_, _> = self
            .accounts
            .into_iter()
            .map(|row| (row.account_id, row.perks))
            .collect();
        for account in &mut dash.accounts {
            if let Some(summary) = by_id.remove(&account.id) {
                account.perks = summary;
            }
        }
    }

    fn text(self, snapshot: &PersistedStore, country: Option<&str>, lang: &str) -> String {
        let mut dashboard = advisor::build_dashboard(snapshot, NewsSnapshot::default(), lang);
        self.attach(&mut dashboard);
        perks::format_perks_text(
            &dashboard.accounts,
            &dashboard.resolved_default_country,
            country,
            lang.eq_ignore_ascii_case("ko"),
        )
    }
}

async fn get_perks(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PerksQuery>,
    headers: HeaderMap,
) -> axum::response::Response {
    let country = match optional_country(q.country.as_deref()) {
        Ok(country) => country,
        Err(msg) => return perks_error(StatusCode::BAD_REQUEST, msg),
    };
    let lang = match q.lang.as_deref() {
        None => "en",
        Some("en") => "en",
        Some("ko") => "ko",
        Some(_) => return perks_error(StatusCode::BAD_REQUEST, "Language must be ko or en"),
    };
    let snapshot = state.store.snapshot().await;
    let report = PerksReport::resolve(&snapshot, country, lang);
    if headers
        .get(header::ACCEPT)
        .is_some_and(|accept| accept == "text/plain")
    {
        report.text(&snapshot, country, lang).into_response()
    } else {
        Json(report).into_response()
    }
}

async fn patch_region(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
    Json(req): Json<RegionPatchReq>,
) -> axum::response::Response {
    let country = match optional_country(req.default_country.as_deref().map(str::trim)) {
        Ok(country) => country.map(str::to_owned),
        Err(msg) => return perks_error(StatusCode::BAD_REQUEST, msg),
    };
    if state.store.set_default_country(country).await.is_err() {
        return perks_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save region");
    }
    let dashboard = build_dashboard_full(&state, q.lang.as_deref().unwrap_or("en")).await;
    Json(serde_json::json!({
        "ok": true, "default_country": dashboard.default_country,
        "resolved_default_country": dashboard.resolved_default_country, "dashboard": dashboard,
    }))
    .into_response()
}

async fn claim_perk(
    State(state): State<Arc<AppState>>,
    Path((id, perk_id)): Path<(String, String)>,
    Query(q): Query<LangQuery>,
    Json(req): Json<ClaimPerkReq>,
) -> axum::response::Response {
    let result = {
        let lock = state.account_locks.lock_for_account(&id).await;
        let _guard = lock.lock().await;
        let default_country = state.store.snapshot().await.default_country;
        let tz = perks::detect_host_iana_tz();
        state
            .store
            .update_account_if_changed(&id, |acc| {
                match perks::toggle_claimed_perk(
                    acc,
                    &perk_id,
                    req.claimed,
                    default_country.as_deref(),
                    tz.as_deref(),
                ) {
                    Ok((canonical_id, changed)) => (Ok(canonical_id), changed),
                    Err(error) => (Err(error), false),
                }
            })
            .await
    };
    let canonical_id = match result {
        Ok(Some(Ok(id))) => id,
        Ok(Some(Err(error))) => return perk_action_error(error),
        Ok(None) => return perks_error(StatusCode::NOT_FOUND, "Account not found"),
        Err(_) => return perks_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save claim"),
    };
    let dashboard = build_dashboard_full(&state, q.lang.as_deref().unwrap_or("en")).await;
    Json(serde_json::json!({
        "ok": true, "perk_id": canonical_id, "claimed": req.claimed, "dashboard": dashboard,
    }))
    .into_response()
}

async fn open_perk(
    State(state): State<Arc<AppState>>,
    Path((id, perk_id)): Path<(String, String)>,
    body: Option<Json<OpenPerkReq>>,
) -> axum::response::Response {
    let snapshot = state.store.snapshot().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id) else {
        return perks_error(StatusCode::NOT_FOUND, "Account not found");
    };
    let tz = perks::detect_host_iana_tz();
    let (browser, target) = match body {
        Some(Json(req)) => (
            req.browser.filter(|s| !s.trim().is_empty()),
            req.target.filter(|s| !s.trim().is_empty()),
        ),
        None => (None, None),
    };
    let url = match perks::lookup_account_perk_target_action(
        acc,
        &perk_id,
        target.as_deref(),
        snapshot.default_country.as_deref(),
        tz.as_deref(),
    ) {
        Ok((_, url)) => url,
        Err(error) => return perk_action_error(error),
    };
    match open_url_in_browser(url, browser.as_deref().or(acc.preferred_browser.as_deref())).await {
        Ok(opened_with) => {
            Json(serde_json::json!({ "ok": true, "url": url, "browser": opened_with }))
                .into_response()
        }
        Err(_) => perks_error(
            StatusCode::BAD_REQUEST,
            "Could not open perk in selected browser",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveApiKeyReq {
    api_key: String,
    #[serde(default = "default_true_flag")]
    verify: bool,
}

fn default_true_flag() -> bool {
    true
}

async fn build_api_credits_status(state: &AppState) -> api_credits::ApiCreditsStatusResponse {
    let snapshot = state.store.snapshot().await;
    let recent = state.api_credits.recent_calls().await;
    api_credits::build_status_response(
        &snapshot,
        recent,
        state.api_credits.proxy_token(),
        Utc::now(),
    )
}

async fn get_api_credits_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(build_api_credits_status(&state).await)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DiscoverApiKeysReq {}

async fn post_discover_api_keys(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
    Json(_req): Json<DiscoverApiKeysReq>,
) -> impl IntoResponse {
    let result = state
        .api_credits
        .discover_local_api_keys(&state.store)
        .await;
    let lang = q.lang.as_deref().unwrap_or("en");
    let dashboard = build_dashboard_full(&state, lang).await;
    let status = build_api_credits_status(&state).await;
    Json(serde_json::json!({
        "ok": true,
        "imported": result.imported,
        "scanned_candidates": result.scanned_candidates,
        "skipped_ambiguous": result.skipped_ambiguous,
        "status": status,
        "dashboard": dashboard,
    }))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct OpenApiKeysPageReq {
    #[serde(default)]
    browser: Option<String>,
}

async fn post_open_account_api_keys_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<OpenApiKeysPageReq>,
) -> axum::response::Response {
    let snapshot = state.store.snapshot().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "계정을 찾을 수 없습니다." })),
        )
            .into_response();
    };
    let requested_browser = req
        .browser
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let chosen_browser = match requested_browser {
        Some(b) if b.eq_ignore_ascii_case("default") => None,
        Some(b) => Some(b),
        None => acc.preferred_browser.as_deref(),
    };
    let tz = perks::detect_host_iana_tz();
    let url = api_credits::api_keys_url_for_account(
        &acc,
        snapshot.default_country.as_deref(),
        tz.as_deref(),
    );
    let opened_with = match open_url_in_browser(url, chosen_browser).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("브라우저 열기 실패: {e}") })),
            )
                .into_response();
        }
    };
    Json(serde_json::json!({
        "ok": true,
        "browser": opened_with,
        "url": url,
    }))
    .into_response()
}

async fn post_account_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
    Json(req): Json<SaveApiKeyReq>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let snapshot = state.store.snapshot().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id).cloned() else {
        return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang);
    };
    let trimmed = req.api_key.trim();
    if let Err(msg) = api_credits::validate_key_for_provider(acc.provider, trimmed) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }
    let (verified_at, verified_models) = if req.verify {
        match state.api_credits.verify_key(acc.provider, trimmed).await {
            Ok(models) => (Some(Utc::now()), models),
            Err(msg) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": msg })),
                )
                    .into_response();
            }
        }
    } else {
        (None, vec![])
    };
    let now = Utc::now();
    let cycle = api_credits::current_cycle_key(&acc, &snapshot, now);
    let state_save = Arc::clone(&state);
    let id_save = id.clone();
    let key_owned = trimmed.to_owned();
    let verified_models_save = verified_models.clone();
    let verify_flag = req.verify;
    let save_outcome = tokio::spawn(async move {
        let account_lock = state_save.account_locks.lock_for_account(&id_save).await;
        let _key_guard = account_lock.lock().await;
        let prior = state_save.api_credits.load_key(&id_save).await.ok().flatten();
        let hint = state_save
            .api_credits
            .save_key(&id_save, &key_owned)
            .await
            .map_err(|msg| (StatusCode::INTERNAL_SERVER_ERROR, msg))?;
        if let Err(msg) = state_save
            .store
            .update_api_credit_vault(&id_save, |slot| {
                let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
                meta.has_key = true;
                meta.key_hint = Some(hint.clone());
                meta.verified_at = verified_at;
                meta.last_error = None;
                meta.exhausted_cycle_key = None;
                if meta.cycle_key.is_none() {
                    meta.cycle_key = Some(cycle.clone());
                }
                if verify_flag {
                    meta.verified_models = verified_models_save.clone();
                }
            })
            .await
        {
            if let Some(previous_key) = prior {
                if let Err(error) = state_save
                    .api_credits
                    .save_key(&id_save, &previous_key)
                    .await
                {
                    tracing::warn!("Failed to restore prior API key after vault error: {error}");
                }
            } else if let Err(error) = state_save.api_credits.delete_key(&id_save).await {
                tracing::warn!("Failed to undo API key write: {error}");
            }
            if msg == "account not found" {
                return Err((StatusCode::NOT_FOUND, msg));
            }
            return Err((StatusCode::INTERNAL_SERVER_ERROR, msg));
        }
        Ok(hint)
    })
    .await;
    let hint = match save_outcome {
        Ok(Ok(h)) => h,
        Ok(Err((StatusCode::NOT_FOUND, _))) => {
            return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang);
        }
        Ok(Err((status, msg))) => {
            return (status, Json(serde_json::json!({ "error": msg }))).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": format!("API key save task failed: {e}") })),
            )
                .into_response();
        }
    };
    // Auto-mark the provider's API credits perk as linked if eligible.
    let api_perk_id = match acc.provider {
        ProviderKind::Codex => "openai_api_credits",
        ProviderKind::Claude => "claude_api_credits",
        ProviderKind::Antigravity => "google_api_credits",
    };
    let tz = perks::detect_host_iana_tz();
    let default_country = snapshot.default_country.clone();
    let _ = state
        .store
        .update_account_if_changed(&id, |a| {
            match perks::toggle_claimed_perk(
                a,
                api_perk_id,
                true,
                default_country.as_deref(),
                tz.as_deref(),
            ) {
                Ok((_, changed)) => ((), changed),
                Err(_) => ((), false),
            }
        })
        .await;

    let dashboard = build_dashboard_full(&state, lang).await;
    let status = build_api_credits_status(&state).await;
    Json(serde_json::json!({
        "ok": true,
        "key_hint": hint,
        "verified_models": verified_models,
        "status": status,
        "dashboard": dashboard,
    }))
    .into_response()
}

async fn delete_account_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let account_lock = state.account_locks.lock_for_account(&id).await;
    let key_guard = account_lock.lock().await;
    if let Err(msg) = state
        .store
        .update_api_credit_vault(&id, |slot| {
            *slot = None;
        })
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response();
    }
    if let Err(msg) = state.api_credits.delete_key(&id).await {
        tracing::warn!("Vault cleared but failed to remove Keychain entry: {msg}");
    }
    drop(key_guard);
    let lang = q.lang.as_deref().unwrap_or("en");
    let dashboard = build_dashboard_full(&state, lang).await;
    let status = build_api_credits_status(&state).await;
    Json(serde_json::json!({
        "ok": true,
        "status": status,
        "dashboard": dashboard,
    }))
    .into_response()
}

async fn post_test_account_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let snapshot = state.store.snapshot().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id).cloned() else {
        return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang);
    };
    let key = match state.api_credits.load_key(&id).await {
        Ok(Some(k)) => k,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": if lang == "ko" { "Keychain에 저장된 API 키가 없습니다." } else { "No API key is stored in Keychain." } })),
            )
                .into_response();
        }
        Err(msg) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response();
        }
    };
    match state.api_credits.verify_key(acc.provider, &key).await {
        Ok(models) => {
            let now = Utc::now();
            state.api_credits.clear_cooldown(&id).await;
            let _ = state
                .store
                .update_api_credit_vault(&id, |slot| {
                    if let Some(meta) = slot.as_mut() {
                        meta.verified_at = Some(now);
                        meta.last_error = None;
                        if !models.is_empty() {
                            meta.verified_models = models.clone();
                        }
                    }
                })
                .await;
            let dashboard = build_dashboard_full(&state, lang).await;
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "ok": true,
                "verified_at": now,
                "verified_models": models,
                "status": status,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(msg) => {
            state.api_credits.mark_error(&state.store, &id, &msg).await;
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": msg })),
            )
                .into_response()
        }
    }
}

async fn post_reset_account_api_key_exhausted(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    state.api_credits.clear_cooldown(&id).await;
    let _ = state
        .store
        .update_api_credit_vault(&id, |slot| {
            if let Some(meta) = slot.as_mut() {
                meta.exhausted_cycle_key = None;
                meta.last_error = None;
            }
        })
        .await;
    let lang = q.lang.as_deref().unwrap_or("en");
    let dashboard = build_dashboard_full(&state, lang).await;
    let status = build_api_credits_status(&state).await;
    Json(serde_json::json!({
        "ok": true,
        "status": status,
        "dashboard": dashboard,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SaveAdminApiKeyReq {
    admin_key: String,
}

async fn post_account_admin_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
    Json(req): Json<SaveAdminApiKeyReq>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    match state
        .api_credits
        .persist_verified_admin_key(&state.store, &id, &req.admin_key)
        .await
    {
        Ok((hint, spent_usd)) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "ok": true,
                "admin_key_hint": hint,
                "live_spent_usd": spent_usd,
                "status": status,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

async fn delete_account_admin_api_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    match state.api_credits.remove_admin_key(&state.store, &id).await {
        Ok(()) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "ok": true,
                "status": status,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

async fn post_sync_account_api_credits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    match state
        .api_credits
        .sync_account_admin_costs(&state.store, &id)
        .await
    {
        Ok(spent_usd) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "ok": true,
                "live_spent_usd": spent_usd,
                "status": status,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

async fn post_sync_all_api_credits(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let (synced, errors) = state.api_credits.sync_all_admin_costs(&state.store).await;
    let dashboard = build_dashboard_full(&state, lang).await;
    let status = build_api_credits_status(&state).await;
    Json(serde_json::json!({
        "ok": true,
        "synced": synced,
        "errors": errors,
        "status": status,
        "dashboard": dashboard,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct ApiCreditWebBalanceParseReq {
    #[serde(default)]
    detected_email: Option<String>,
    #[serde(default)]
    json_payload: Option<serde_json::Value>,
    #[serde(default)]
    body_text: Option<String>,
}

async fn post_api_credit_web_balance_parse(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
    Json(req): Json<ApiCreditWebBalanceParseReq>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let snapshot = state.store.snapshot().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id).cloned() else {
        return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang);
    };
    let tz = perks::detect_host_iana_tz();
    let perks_summary = perks::resolve_account_perks(
        &acc,
        snapshot.default_country.as_deref(),
        tz.as_deref(),
        None,
        true,
    );
    let allowance = perks_summary
        .items
        .iter()
        .find(|p| p.category == "api_credits")
        .and_then(|p| p.estimated_monthly_usd)
        .unwrap_or(0.0);

    match api_credits::parse_web_credit_balance(
        acc.provider,
        acc.email.as_deref(),
        req.detected_email.as_deref(),
        req.json_payload.as_ref(),
        req.body_text.as_deref(),
        allowance,
    ) {
        api_credits::WebCreditBalanceOutcome::Matched(matched) => {
            if let Err(err) =
                api_credits::apply_web_credit_balance(&state.store, &id, &matched).await
            {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "status": "error", "error": err })),
                )
                    .into_response();
            }
            let dashboard = build_dashboard_full(&state, lang).await;
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "status": "matched",
                "account_id": id,
                "remaining_usd": matched.remaining_usd,
                "total_usd": matched.total_usd,
                "spent_usd": matched.spent_usd,
                "status_snapshot": status,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        api_credits::WebCreditBalanceOutcome::EmailMismatch {
            expected_email,
            detected_email,
        } => Json(serde_json::json!({
            "status": "email_mismatch",
            "account_id": id,
            "expected_email": expected_email,
            "detected_email": detected_email,
        }))
        .into_response(),
        api_credits::WebCreditBalanceOutcome::NotFound => Json(serde_json::json!({
            "status": "not_found",
            "account_id": id,
        }))
        .into_response(),
    }
}

async fn post_api_credits_run(
    State(state): State<Arc<AppState>>,
    Json(req): Json<api_credits::StudioRunRequest>,
) -> axum::response::Response {
    match state.api_credits.run_studio(&state.store, req).await {
        Ok(res) => {
            let status = build_api_credits_status(&state).await;
            Json(serde_json::json!({
                "ok": res.ok,
                "mode": res.mode,
                "results": res.results,
                "status": status,
            }))
            .into_response()
        }
        Err((code, msg)) => (code, Json(serde_json::json!({ "error": msg }))).into_response(),
    }
}

/// Strict authentication, anti-CSRF, and Content-Type guard for `/v1/*` local proxy routes.
async fn require_v1_proxy_auth(
    State(state): State<Arc<AppState>>,
    mut req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let headers = req.headers();
    // 1. Browsers never legitimately call `/v1/*` directly (nocap UI uses `/api/api-credits/*`).
    if headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site") {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": {
                    "message": "Browser requests to /v1 proxy are forbidden",
                    "type": "nocap_browser_forbidden"
                }
            })),
        )
            .into_response();
    }
    // 2. Enforce application/json on POST to block simple-request CSRF completely.
    if req.method() == Method::POST {
        let is_json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("application/json"));
        if !is_json {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(serde_json::json!({
                    "error": {
                        "message": "Content-Type must be application/json",
                        "type": "nocap_unsupported_media_type"
                    }
                })),
            )
                .into_response();
        }
    }
    // 3. Require either the per-install local proxy token or an ephemeral Claude session token.
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()));
    let Some(token) = presented else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": {
                    "message": "Missing local proxy token. Run `eval \"$(nocap api env)\"` or copy the token from API Studio.",
                    "type": "nocap_unauthorized"
                }
            })),
        )
            .into_response();
    };
    let Some(auth) = state.api_credits.authenticate_proxy_token(token) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": {
                    "message": "Invalid local proxy token. Run `eval \"$(nocap api env)\"` or copy the token from API Studio.",
                    "type": "nocap_unauthorized"
                }
            })),
        )
            .into_response();
    };
    req.extensions_mut().insert(auth);
    next.run(req).await
}

async fn proxy_v1_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": {
                "message": "Endpoint not supported by nocap local proxy",
                "type": "nocap_unsupported_endpoint"
            }
        })),
    )
}

async fn proxy_v1_models(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let snap = state.store.snapshot().await;
    Json(api_credits::build_openai_models_list(&snap))
}

async fn proxy_v1_chat_completions(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    state
        .api_credits
        .proxy_request(
            Arc::clone(&state.store),
            api_credits::ProxyKind::OpenAiChat,
            auth,
            headers,
            body,
        )
        .await
}

async fn proxy_v1_responses(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    state
        .api_credits
        .proxy_request(
            Arc::clone(&state.store),
            api_credits::ProxyKind::OpenAiResponses,
            auth,
            headers,
            body,
        )
        .await
}

async fn proxy_v1_images_generations(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    state
        .api_credits
        .proxy_request(
            Arc::clone(&state.store),
            api_credits::ProxyKind::OpenAiImages,
            auth,
            headers,
            body,
        )
        .await
}

async fn proxy_v1_anthropic_messages(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    state
        .api_credits
        .proxy_request(
            Arc::clone(&state.store),
            api_credits::ProxyKind::AnthropicMessages,
            auth,
            headers,
            body,
        )
        .await
}

async fn proxy_v1_anthropic_count_tokens(
    State(state): State<Arc<AppState>>,
    axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    state
        .api_credits
        .proxy_request(
            Arc::clone(&state.store),
            api_credits::ProxyKind::AnthropicCountTokens,
            auth,
            headers,
            body,
        )
        .await
}

async fn build_dashboard_full(state: &AppState, lang: &str) -> DashboardResponse {
    let persisted = state.store.snapshot().await;
    let news_snap = state.news.read().await.clone();
    let mut dashboard = advisor::build_dashboard(&persisted, news_snap, lang);
    dashboard.service_status = state.service_status.read().await.clone();
    let redeem_states = state.auto_redeem_state.lock().await;
    dashboard.keep_awake_for_banked_redeem =
        should_keep_awake_for_banked_redeem(&persisted, &redeem_states, Utc::now());
    dashboard
}

async fn evaluate_notifications_now(state: &AppState) {
    let dash = build_dashboard_full(state, "ko").await;
    state.notifier.evaluate(&dash, &dash.notifications).await;
}

async fn get_dashboard(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    Json(build_dashboard_full(&state, lang).await)
}

#[derive(Deserialize, Default)]
struct CookQuery {
    task: Option<String>,
    full: Option<String>,
    lang: Option<String>,
}

async fn get_cook_order(
    State(state): State<Arc<AppState>>,
    Query(q): Query<CookQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    let persisted = state.store.snapshot().await;
    let news_snap = state.news.read().await.clone();
    let dashboard = advisor::build_dashboard(&persisted, news_snap, lang);
    let is_full = matches!(q.full.as_deref(), Some("1") | Some("true") | Some("yes"));
    if is_full {
        mcp::format_full_status_text(&dashboard, lang)
    } else {
        mcp::format_cook_order_text(&dashboard, q.task.as_deref(), lang)
    }
}

#[derive(Deserialize, Default)]
struct RefreshAllQuery {
    lang: Option<String>,
    soft: Option<String>,
}

async fn post_refresh_all(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RefreshAllQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en").to_owned();
    let mode = if matches!(q.soft.as_deref(), Some("1") | Some("true") | Some("yes")) {
        providers::SyncMode::Auto
    } else {
        providers::SyncMode::Manual
    };
    let worker = Arc::clone(&state);
    // Run detached so short client timeouts (e.g. 12s CLI/MCP) never abort failover or 5h auto-start mid-flight.
    let _ = tokio::spawn(async move {
        let started = (tokio::time::Instant::now(), Utc::now());
        refresh_all_accounts_with_mode(&worker, mode).await;
        *worker.last_full_refresh.lock().await = started;
        let (_, latest_news, latest_status) = tokio::join!(
            worker.api_credits.sync_all_admin_costs(&worker.store),
            news::fetch_news(&worker.http),
            status::fetch_service_statuses(&worker.http),
        );
        *worker.news.write().await = latest_news;
        *worker.service_status.write().await = latest_status;
        evaluate_notifications_now(&worker).await;
        run_codex_auto_failover(&worker).await;
        run_auto_start_5h_pass(&worker).await;
    })
    .await;
    Json(build_dashboard_full(&state, &lang).await)
}

#[derive(Deserialize, Default)]
struct DiscoverReq {
    #[serde(default)]
    include_keychain: bool,
    #[serde(default)]
    lang: Option<String>,
}

async fn post_discover(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
    body: Option<Json<DiscoverReq>>,
) -> impl IntoResponse {
    let (include_keychain, body_lang) = match body {
        Some(Json(b)) => (b.include_keychain, b.lang),
        None => (true, None),
    };
    let lang = body_lang.as_deref().or(q.lang.as_deref()).unwrap_or("en");
    let worker = Arc::clone(&state);
    let result = tokio::spawn(async move { discover_accounts(&worker, include_keychain, false).await }).await;
    match result.unwrap_or_else(|_| Err("계정 검색 작업이 중단되었습니다".into())) {
        Ok((added, updated)) => Json(serde_json::json!({
            "added": added,
            "updated": updated,
            "dashboard": build_dashboard_full(&state, lang).await,
        }))
        .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

fn matches_claude_oauth(acc: &AccountRecord, org: Option<&str>, email: Option<&str>) -> bool {
    if acc.provider != ProviderKind::Claude
        || !(acc.source == AccountSource::OAuth || acc.id.starts_with("claude-oauth-"))
    {
        return false;
    }
    let saved_org = acc
        .credentials
        .as_ref()
        .and_then(|c| c.external_account_id.as_deref());
    saved_org
        .zip(org)
        .is_some_and(|(a, b)| !b.trim().is_empty() && a.trim() == b.trim())
        || acc
            .email
            .as_deref()
            .zip(email)
            .is_some_and(|(a, b)| !b.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()))
}

fn antigravity_discovery_conflicts(prev: &AccountRecord, acc: &AccountRecord) -> bool {
    if acc.provider != ProviderKind::Antigravity || prev.provider != acc.provider || prev.credentials.is_none() {
        return false;
    }
    let email = acc.email.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let Some(old) = prev.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        // Only attach an identity to an anonymous backup when the credentials prove ownership.
        return prev.id == acc.id && (email.is_some() || acc.credentials.is_some())
            && prev.credentials != acc.credentials;
    };
    let same_email = email.is_some_and(|new| old.eq_ignore_ascii_case(new));
    // A running app can reuse its RPC ID after a login change. Neither move a saved
    // login to that identity nor create a second saved row for the same email.
    if prev.id == acc.id {
        !same_email
    } else {
        same_email
    }
}

fn preserve_discovered_identity(acc: &mut AccountRecord, prev: &AccountRecord) {
    if acc.credentials.is_none() {
        acc.credentials = prev.credentials.clone();
    }
    if prev.label.is_empty()
        || matches!(prev.label.as_str(), "Claude 로컬 계정" | "Claude Code 로컬 계정")
    {
        return;
    }
    let email_label = prev.source == AccountSource::LocalAuto
        && prev.email.as_deref().is_some_and(|old| prev.label.trim().eq_ignore_ascii_case(old.trim()));
    acc.label = if email_label {
        acc.email.as_deref().filter(|new| !new.trim().is_empty()).unwrap_or(&prev.label).to_owned()
    } else {
        prev.label.clone()
    };
}

async fn discover_accounts(
    state: &Arc<AppState>,
    include_keychain: bool,
    startup: bool,
) -> Result<(usize, usize), String> {
    // The local-default ID changes owners on switch. Keep the identity read and import together.
    let _switch_guard = state.claude_switch_lock.lock().await;
    let _antigravity_guard = state.antigravity_switch_lock.lock().await;
    let existing = state.store.snapshot().await;
    let initial_import = existing.accounts.is_empty();
    let mut updated = 0;
    let mut added = 0;
    let discovered = if initial_import {
        providers::discover_local_accounts(&state.http, include_keychain).await
    } else {
        // Check Claude and Antigravity ownership before sync can rotate a shared refresh token.
        let mut found = Vec::new();
        if let Some(mut acc) = providers::codex::discover_local() {
            let prev = existing.accounts.iter().find(|a| accounts_match(a, &acc));
            let skip_candidate_sync = (startup && prev.is_some())
                || prev.is_some_and(|p| p.id != acc.id && p.source == AccountSource::OAuth);
            if !skip_candidate_sync {
                providers::sync_account(&state.http, &mut acc).await;
            }
            if !(startup && prev.is_some()) {
                found.push(acc);
            }
        }
        if let Some(acc) = providers::antigravity::discover_local_rpc(&state.http).await {
            found.push(acc);
        } else if include_keychain {
            if let Some(acc) = providers::antigravity::discover_keychain().await {
                found.push(acc);
            }
        }
        let (org, email) = providers::claude::read_active_local_identity();
        let already_registered = existing
            .accounts
            .iter()
            .any(|a| matches_claude_oauth(a, org.as_deref(), email.as_deref()));
        if !already_registered && let Some(acc) = providers::claude::discover_local(include_keychain).await {
            found.push(acc);
        }
        found
    };
    for mut acc in discovered {
        let snapshot = state.store.snapshot().await;
        // Check the discovered credentials too. Some installations lack identity metadata.
        if acc.provider == ProviderKind::Claude {
            let org = acc
                .credentials
                .as_ref()
                .and_then(|c| c.external_account_id.as_deref());
            let active = providers::claude::read_active_local_full_identity();
            let oauth_id = active.account_uuid.map(|uuid| format!("claude-oauth-{uuid}"));
            if snapshot.accounts.iter().any(|a| {
                matches_claude_oauth(a, org, acc.email.as_deref())
                    || (a.provider == ProviderKind::Claude
                        && (oauth_id.as_ref() == Some(&a.id)
                            || (a.id == acc.id && a.source == AccountSource::OAuth)))
            }) {
                continue;
            }
        }
        let previous = snapshot.accounts.iter().find(|a| accounts_match(a, &acc));
        if startup && previous.is_some() {
            continue;
        }
        if let Some(prev) = previous
            && prev.id != acc.id && prev.source == AccountSource::OAuth
        {
            let _ = sync_account_serialized(state, &prev.id).await;
            updated += 1;
            continue;
        }
        let id = previous.map_or(&acc.id, |prev| &prev.id);
        let lock = state.account_locks.lock_for_account(id).await;
        let _guard = lock.lock().await;
        let previous = if acc.provider == ProviderKind::Antigravity {
            let accounts = state.store.snapshot().await.accounts;
            if accounts.iter().any(|prev| antigravity_discovery_conflicts(prev, &acc)) {
                continue;
            }
            accounts.into_iter().find(|a| a.id == *id)
        } else {
            state.store.account_by_id(id).await
        };
        if !initial_import && acc.provider == ProviderKind::Antigravity && acc.credentials.is_some() {
            if let Some(prev) = &previous && let Some(live) = acc.credentials.take() {
                acc.credentials = prev.credentials.clone();
                merge_live_credentials(&mut acc, live);
            }
            providers::sync_account(&state.http, &mut acc).await;
            // Sync can fill in an email, and OAuth registration can finish during the request.
            if state.store.snapshot().await.accounts.iter().any(|prev| antigravity_discovery_conflicts(prev, &acc)) {
                continue;
            }
        }
        if !initial_import && acc.provider == ProviderKind::Claude {
            // If the CLI is still using the saved login, retain newer vault rotations.
            if let Some(prev) = previous.as_ref() {
                let same_email = prev
                    .email
                    .as_deref()
                    .zip(acc.email.as_deref())
                    .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b));
                let same_org = prev
                    .credentials
                    .as_ref()
                    .and_then(|c| c.external_account_id.as_ref())
                    .zip(
                        acc.credentials
                            .as_ref()
                            .and_then(|c| c.external_account_id.as_ref()),
                    )
                    .is_none_or(|(saved, live)| saved == live);
                if same_email
                    && same_org
                    && let Some(live) = acc.credentials.take()
                {
                    acc.credentials = prev.credentials.clone();
                    merge_live_credentials(&mut acc, live);
                }
            }
            providers::sync_account(&state.http, &mut acc).await;
        }
        if let Some(prev) = previous {
            // Preserve user billing, label, native note, manual banked resets, task tags, enabled, profile stats
            preserve_discovered_identity(&mut acc, &prev);
            acc.id = prev.id.clone();
            acc.billing = prev.billing.clone();
            acc.manual_banked_resets = prev.manual_banked_resets.clone();
            acc.claimed_perks = prev.claimed_perks.clone();
            acc.enabled = prev.enabled;
            if !prev.task_tags.is_empty() {
                acc.task_tags = prev.task_tags.clone();
            }
            if acc.profile_stats.is_none() {
                acc.profile_stats = prev.profile_stats.clone();
            }
            if prev.native_app_note.is_some() {
                acc.native_app_note = prev.native_app_note.clone();
            }
            if prev.preferred_browser.is_some() {
                acc.preferred_browser = prev.preferred_browser.clone();
            }
            if acc.last_error.is_some() {
                if acc.windows.is_empty() && !prev.windows.is_empty() {
                    acc.windows = prev.windows.clone();
                }
                if acc.api_banked_resets.is_empty() && !prev.api_banked_resets.is_empty() {
                    acc.api_banked_resets = prev.api_banked_resets.clone();
                }
                if acc.last_synced_at.is_none() {
                    acc.last_synced_at = prev.last_synced_at;
                }
            }
            updated += 1;
        } else {
            added += 1;
        }
        state.store.upsert_account(acc).await?;
    }
    Ok((added, updated))
}

#[derive(Deserialize)]
struct CreateManualAccountReq {
    provider: ProviderKind,
    label: String,
    email: Option<String>,
    plan: Option<String>,
    native_app_note: Option<String>,
    #[serde(default)]
    task_tags: Vec<String>,
    #[serde(default)]
    billing: BillingInfo,
    session_remaining: Option<f64>,
    session_resets_at: Option<DateTime<Utc>>,
    weekly_remaining: Option<f64>,
    weekly_resets_at: Option<DateTime<Utc>>,
    #[serde(default)]
    manual_banked_resets: Vec<BankedResetCredit>,
}

fn manual_account_windows(req: &CreateManualAccountReq) -> Vec<QuotaWindow> {
    let mut windows = Vec::new();
    let ultra = req.provider == ProviderKind::Claude
        && claude_plan_is_explicit_ultra(req.plan.as_deref(), req.billing.plan_name.as_deref());
    if let Some(rem) = req.session_remaining.filter(|_| !ultra) {
        let r = rem.clamp(0.0, 100.0);
        windows.push(QuotaWindow {
            id: "manual-session".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(r),
            used_percent: Some(100.0 - r),
            window_seconds: Some(5 * 3600),
            resets_at: req.session_resets_at,
            extra_note: None,
        });
    }
    if let Some(rem) = req.weekly_remaining {
        let r = rem.clamp(0.0, 100.0);
        windows.push(QuotaWindow {
            id: "manual-weekly".into(),
            label: "Weekly (7d)".into(),
            remaining_percent: Some(r),
            used_percent: Some(100.0 - r),
            window_seconds: Some(7 * 86400),
            resets_at: req.weekly_resets_at,
            extra_note: None,
        });
    }
    windows
}

async fn post_manual_account(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateManualAccountReq>,
) -> impl IntoResponse {
    let windows = manual_account_windows(&req);
    let account = AccountRecord {
        id: format!("manual-{}", uuid::Uuid::new_v4()),
        provider: req.provider,
        source: AccountSource::Manual,
        label: req.label,
        email: req.email,
        plan: req.plan,
        native_app_note: req.native_app_note,
        preferred_browser: None,
        task_tags: if req.task_tags.is_empty() {
            req.provider.default_task_tags()
        } else {
            req.task_tags
        },
        billing: req.billing,
        manual_banked_resets: req.manual_banked_resets,
        api_banked_resets: vec![],
        windows,
        extra_credits_balance: None,
        profile_stats: None,
        last_synced_at: Some(Utc::now()),
        last_error: None,
        enabled: true,
        credentials: None,
        claimed_perks: vec![],
    };

    match state.store.upsert_account(account).await {
        Ok(saved) => (StatusCode::CREATED, Json(serde_json::json!({ "id": saved.id }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

#[derive(Deserialize)]
struct PatchAccountReq {
    label: Option<String>,
    plan: Option<String>,
    native_app_note: Option<String>,
    preferred_browser: Option<String>,
    task_tags: Option<Vec<String>>,
    enabled: Option<bool>,
    /// Quick 1-click toggle for subscription auto-renewal without sending the full billing object
    auto_renew: Option<bool>,
    billing: Option<BillingInfo>,
    manual_banked_resets: Option<Vec<BankedResetCredit>>,
    #[serde(flatten)]
    quotas: ManualQuotaOverrides,
}

#[derive(Deserialize)]
struct ManualQuotaOverrides {
    session_remaining: Option<f64>,
    session_resets_at: Option<DateTime<Utc>>,
    weekly_remaining: Option<f64>,
    weekly_resets_at: Option<DateTime<Utc>>,
}

impl ManualQuotaOverrides {
    fn apply(self, acc: &mut AccountRecord) {
        if let Some(rem) = self.session_remaining.filter(|_| !acc.is_weekly_only()) {
            let r = rem.clamp(0.0, 100.0);
            if let Some(w) = acc.windows.iter_mut().find(|w| is_primary_5h_window(w)) {
                w.remaining_percent = Some(r);
                w.used_percent = Some(100.0 - r);
                if self.session_resets_at.is_some() {
                    w.resets_at = self.session_resets_at;
                }
            } else {
                acc.windows.push(QuotaWindow {
                    id: "manual-session".into(),
                    label: "Session (5h)".into(),
                    remaining_percent: Some(r),
                    used_percent: Some(100.0 - r),
                    window_seconds: Some(18000),
                    resets_at: self.session_resets_at,
                    extra_note: None,
                });
            }
            acc.last_synced_at = Some(Utc::now());
        }
        if let Some(rem) = self.weekly_remaining {
            let r = rem.clamp(0.0, 100.0);
            if let Some(w) = acc
                .windows
                .iter_mut()
                .find(|w| is_aggregate_weekly_window(w))
            {
                w.remaining_percent = Some(r);
                w.used_percent = Some(100.0 - r);
                if self.weekly_resets_at.is_some() {
                    w.resets_at = self.weekly_resets_at;
                }
            } else {
                acc.windows.push(QuotaWindow {
                    id: "manual-weekly".into(),
                    label: "Weekly (7d)".into(),
                    remaining_percent: Some(r),
                    used_percent: Some(100.0 - r),
                    window_seconds: Some(604800),
                    resets_at: self.weekly_resets_at,
                    extra_note: None,
                });
            }
            acc.last_synced_at = Some(Utc::now());
        }
        // A newly added aggregate weekly window can also establish weekly-only mode.
        if acc.is_weekly_only() {
            acc.windows.retain(|w| w.id != "manual-session");
        }
    }
}

async fn patch_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(mut req): Json<PatchAccountReq>,
) -> impl IntoResponse {
    if let Some(billing) = req.billing.as_mut() {
        billing.country = match optional_country(billing.country.as_deref().map(str::trim)) {
            Ok(country) => country.map(str::to_owned),
            Err(msg) => return perks_error(StatusCode::BAD_REQUEST, msg),
        };
    }
    if let Some(ref b) = req.preferred_browser {
        let trimmed = b.trim().to_ascii_lowercase();
        if !trimmed.is_empty() && trimmed != "default" && normalize_browser_id(&trimmed).is_none() {
            return perks_error(StatusCode::BAD_REQUEST, "지원하지 않는 브라우저입니다.");
        }
    }
    let lock = state.account_locks.lock_for_account(&id).await;
    let _guard = lock.lock().await;
    let res = state
        .store
        .update_account(&id, |acc| {
            if let Some(l) = req.label {
                acc.label = l;
            }
            if let Some(p) = req.plan {
                acc.plan = if p.trim().is_empty() { None } else { Some(p) };
            }
            if let Some(n) = req.native_app_note {
                acc.native_app_note = if n.trim().is_empty() { None } else { Some(n) };
            }
            if let Some(ref b) = req.preferred_browser {
                let trimmed = b.trim().to_ascii_lowercase();
                if trimmed.is_empty() || trimmed == "default" {
                    acc.preferred_browser = None;
                } else if let Some(valid) = normalize_browser_id(&trimmed) {
                    acc.preferred_browser = Some(valid.to_owned());
                }
            }
            if let Some(tags) = req.task_tags {
                acc.task_tags = tags;
            }
            if let Some(e) = req.enabled {
                acc.enabled = e;
            }
            if let Some(ar) = req.auto_renew {
                if ar != acc.billing.auto_renew {
                    acc.billing.auto_renew = ar;
                    acc.billing.renewal_source = Some("manual".into());
                }
            }
            if let Some(mut b) = req.billing {
                let renewal_changed = b.renewal_day != acc.billing.renewal_day
                    || b.next_renewal_date != acc.billing.next_renewal_date
                    || b.auto_renew != acc.billing.auto_renew;
                if b.renewal_day.is_none() && b.next_renewal_date.is_none() {
                    b.renewal_source = None;
                } else if b.renewal_source.is_none() {
                    b.renewal_source = if renewal_changed {
                        Some("manual".into())
                    } else {
                        acc.billing.renewal_source.clone()
                    };
                }
                acc.billing = b;
            }
            if let Some(br) = req.manual_banked_resets {
                acc.manual_banked_resets = br;
            }
            req.quotas.apply(acc);
        })
        .await;

    match res {
        Ok(Some(_)) => StatusCode::OK.into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

#[derive(Deserialize)]
struct GoogleBillingParseReq {
    #[serde(default)]
    rows: Vec<String>,
    body_text: Option<String>,
    detected_email: Option<String>,
    #[serde(default)]
    force_override_manual: bool,
}

async fn post_google_billing_parse(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<GoogleBillingParseReq>,
) -> impl IntoResponse {
    let snapshot = state.store.snapshot().await;
    let Some(existing) = snapshot.accounts.iter().find(|a| a.id == id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if existing.provider != ProviderKind::Antigravity {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let outcome = providers::antigravity::parse_google_play_billing(
        existing.email.as_deref(),
        req.detected_email.as_deref(),
        &req.rows,
        req.body_text.as_deref(),
    );

    match outcome {
        providers::antigravity::GooglePlayBillingParseOutcome::Matched(ref matched) => {
            let res = state
                .store
                .update_account(&id, |acc| {
                    if !req.force_override_manual
                        && acc.billing.renewal_source.as_deref() == Some("manual")
                    {
                        return;
                    }
                    if acc.billing.plan_name.is_none()
                        && let Some(title) = matched.plan_title.as_ref().filter(|t| !t.trim().is_empty())
                    {
                        acc.plan = Some(title.clone());
                    }
                    acc.billing.renewal_day = Some(matched.renewal_day);
                    acc.billing.next_renewal_date = Some(matched.next_renewal_date.clone());
                    acc.billing.auto_renew = matched.auto_renew;
                    acc.billing.renewal_source = Some("play_store".into());
                })
                .await;
            match res {
                Ok(Some(_)) => Json(serde_json::json!({
                    "status": "matched",
                    "account_id": id,
                    "next_renewal_date": matched.next_renewal_date,
                    "renewal_day": matched.renewal_day,
                    "auto_renew": matched.auto_renew,
                    "plan_title": matched.plan_title,
                }))
                .into_response(),
                Ok(None) => StatusCode::NOT_FOUND.into_response(),
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response(),
            }
        }
        other => Json(other).into_response(),
    }
}

#[derive(Deserialize)]
struct ClaudeBillingParseReq {
    #[serde(default)]
    detected_email: Option<String>,
    #[serde(default)]
    detected_org_uuid: Option<String>,
    #[serde(default)]
    subscription_json: Option<serde_json::Value>,
    #[serde(default)]
    body_text: Option<String>,
    #[serde(default)]
    force_override_manual: bool,
}

impl ClaudeBillingParseReq {
    fn apply(self, existing: &mut AccountRecord) -> (axum::response::Response, bool) {
        if existing.provider != ProviderKind::Claude {
            return (StatusCode::BAD_REQUEST.into_response(), false);
        }
        let outcome = providers::claude::parse_claude_web_billing(
            existing.email.as_deref(),
            existing
                .credentials
                .as_ref()
                .and_then(|c| c.external_account_id.as_deref()),
            self.detected_email.as_deref(),
            self.detected_org_uuid.as_deref(),
            self.subscription_json.as_ref(),
            self.body_text.as_deref(),
        );
        let providers::claude::ClaudeWebBillingParseOutcome::Matched(matched) = outcome else {
            return (Json(outcome).into_response(), false);
        };
        let apply = self.force_override_manual
            || existing.billing.renewal_source.as_deref() != Some("manual");
        if apply {
            existing.billing.renewal_day = Some(matched.renewal_day);
            existing.billing.next_renewal_date = Some(matched.next_renewal_date.clone());
            existing.billing.auto_renew = matched.auto_renew;
            existing.billing.renewal_source = Some("claude_web".into());
        }
        let response = Json(serde_json::json!({
            "status": "matched",
            "account_id": existing.id,
            "next_renewal_date": matched.next_renewal_date,
            "renewal_day": matched.renewal_day,
            "auto_renew": matched.auto_renew,
            "plan_title": matched.plan_title,
            "renewal_source": "claude_web",
        }));
        (response.into_response(), apply)
    }
}

async fn post_claude_billing_parse(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ClaudeBillingParseReq>,
) -> impl IntoResponse {
    match state
        .store
        .update_account_if_changed(&id, |account| req.apply(account))
        .await
    {
        Ok(Some(response)) => response,
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn delete_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.store.delete_account(&id).await {
        Ok(true) => {
            providers::claude::forget_account_state(&id);
            if let Err(err) = state.api_credits.delete_key(&id).await {
                tracing::warn!("Failed to clean up Keychain API key for deleted account: {err}");
            }
            if let Err(err) = state.api_credits.delete_admin_key(&id).await {
                tracing::warn!("Failed to clean up Keychain Admin API key for deleted account: {err}");
            }
            StatusCode::OK.into_response()
        }
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn post_refresh_one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en").to_owned();
    let worker = Arc::clone(&state);
    let target_id = id.clone();
    let found = tokio::spawn(async move {
        if sync_account_serialized(&worker, &target_id).await.is_none() {
            return false;
        }
        run_auto_start_5h_pass(&worker).await;
        true
    })
    .await
    .unwrap_or(false);
    if !found {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(build_dashboard_full(&state, &lang).await).into_response()
}

async fn post_refresh_news(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let latest = news::fetch_news(&state.http).await;
    *state.news.write().await = latest.clone();
    evaluate_notifications_now(&state).await;
    Json(latest)
}

#[derive(Deserialize)]
struct CreatePromoReq {
    provider: Option<ProviderKind>,
    title: String,
    description: String,
    event_type: String,
    expires_at: Option<DateTime<Utc>>,
    url: Option<String>,
}

async fn post_promo(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePromoReq>,
) -> impl IntoResponse {
    let event = PromoEvent {
        id: uuid::Uuid::new_v4().to_string(),
        provider: req.provider,
        title: req.title,
        description: req.description,
        event_type: req.event_type,
        starts_at: Some(Utc::now()),
        expires_at: req.expires_at,
        url: req.url,
        active: true,
    };
    match state.store.add_promo_event(event).await {
        Ok(ev) => (StatusCode::CREATED, Json(ev)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn delete_promo(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.store.delete_promo_event(&id).await {
        Ok(true) => StatusCode::OK.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn patch_notifications(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NotificationSettings>,
) -> impl IntoResponse {
    let _guard = state.notification_settings_lock.lock().await;
    match state.store.update_notifications(req).await {
        Ok(saved) => (StatusCode::OK, Json(saved)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn post_test_notification(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match state.notifier.send_test().await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn get_drain_notifications() -> impl IntoResponse {
    let items = notifier::drain_pending_notifications();
    Json(items)
}

#[derive(Deserialize)]
struct StartOAuthReq {
    provider: ProviderKind,
    label: Option<String>,
}

async fn post_oauth_start(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartOAuthReq>,
) -> impl IntoResponse {
    match state
        .oauth
        .start(
            req.provider,
            req.label,
            Arc::clone(&state.store),
            state.http.clone(),
        )
        .await
    {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn get_oauth_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.oauth.get(&id).await {
        Some(view) => (StatusCode::OK, Json(view)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct SubmitCodeReq {
    code: String,
}

async fn post_oauth_code(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SubmitCodeReq>,
) -> impl IntoResponse {
    match state
        .oauth
        .submit_manual_code(&id, &req.code, &state.store, &state.http)
        .await
    {
        Ok(acc) => (StatusCode::OK, Json(serde_json::json!({ "account_id": acc.id, "label": acc.label }))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

const KNOWN_BROWSERS: &[(&str, &str, &str)] = &[
    ("comet", "Comet", "/Applications/Comet.app"),
    ("firefox", "Firefox", "/Applications/Firefox.app"),
    ("chrome", "Google Chrome", "/Applications/Google Chrome.app"),
    ("brave", "Brave Browser", "/Applications/Brave Browser.app"),
    ("safari", "Safari", "/Applications/Safari.app"),
    ("ego_lite", "ego lite", "/Applications/ego lite.app"),
    ("arc", "Arc", "/Applications/Arc.app"),
    ("dia", "Dia", "/Applications/Dia.app"),
    ("edge", "Microsoft Edge", "/Applications/Microsoft Edge.app"),
    ("zen", "Zen", "/Applications/Zen.app"),
];

fn known_browser(raw: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let key = raw.trim();
    KNOWN_BROWSERS
        .iter()
        .find(|(id, _, _)| id.eq_ignore_ascii_case(key))
        .copied()
}

fn normalize_browser_id(raw: &str) -> Option<&'static str> {
    known_browser(raw).map(|(id, _, _)| id)
}

fn list_installed_browsers() -> Vec<InstalledBrowser> {
    KNOWN_BROWSERS
        .iter()
        .map(|(id, name, path)| InstalledBrowser {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            installed: std::path::Path::new(path).exists(),
        })
        .collect()
}

fn provider_usage_url(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Codex => "https://chatgpt.com/codex/settings/usage",
        ProviderKind::Claude => "https://claude.ai/settings/usage",
        ProviderKind::Antigravity => "https://antigravity.google",
    }
}

async fn open_url_in_browser(url: &str, browser_id: Option<&str>) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    let opened_with = if let Some(bid) = browser_id.and_then(|s| {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(t)
        }
    }) {
        let (_, app_name, app_path) =
            known_browser(bid).ok_or_else(|| "지원하지 않는 브라우저입니다.".to_owned())?;
        if !std::path::Path::new(app_path).exists() {
            return Err(format!("브라우저가 설치되어 있지 않습니다 ({app_name})"));
        }
        cmd.args(["-a", app_path, url]);
        app_name.to_owned()
    } else {
        cmd.arg(url);
        "Default Browser".to_owned()
    };
    match cmd.status().await {
        Ok(s) if s.success() => Ok(opened_with),
        Ok(s) => Err(format!("브라우저 실행 실패 ({opened_with}, exit {s})")),
        Err(e) => Err(format!("브라우저 실행 오류 ({opened_with}): {e}")),
    }
}

async fn get_browsers() -> impl IntoResponse {
    Json(list_installed_browsers())
}

#[derive(Deserialize)]
struct OpenBrowserReq {
    browser: String, // "comet" | "firefox" | "chrome" | ... | "default"
}

async fn post_oauth_open_browser(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<OpenBrowserReq>,
) -> impl IntoResponse {
    let Some(session) = state.oauth.get(&id).await else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "OAuth 세션 없음" }))).into_response();
    };
    match open_url_in_browser(&session.auth_url, Some(&req.browser)).await {
        Ok(opened_with) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "browser": opened_with })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
struct OpenUsageReq {
    browser: Option<String>,
}

async fn post_open_account_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<OpenUsageReq>>,
) -> impl IntoResponse {
    let snap = state.store.snapshot().await;
    let Some(acc) = snap.accounts.into_iter().find(|a| a.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "계정을 찾을 수 없습니다" })),
        )
            .into_response();
    };
    let req_browser = body
        .and_then(|Json(b)| b.browser)
        .filter(|s| !s.trim().is_empty());
    let chosen_browser = req_browser.as_deref().or(acc.preferred_browser.as_deref());
    let url = provider_usage_url(acc.provider);
    match open_url_in_browser(url, chosen_browser).await {
        Ok(opened_with) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "url": url,
                "browser": opened_with,
                "label": acc.label,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_open_claude_app(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(acc) = state.store.account_by_id(&id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "계정을 찾을 수 없습니다" })),
        );
    };
    if acc.provider != ProviderKind::Claude {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Claude 계정에서만 실행할 수 있습니다" })),
        );
    }

    let lock = state.account_locks.lock_for_account(&id).await;
    let _guard = lock.lock().await;
    match providers::claude::launch_isolated_desktop_app(&acc).await {
        Ok((profile_dir, already_running, first_launch)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "label": acc.label,
                "already_running": already_running,
                "first_launch": first_launch,
                "profile_dir": profile_dir,
            })),
        ),
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))),
    }
}

fn primary_weekly_remaining(acc: &AccountRecord) -> Option<f64> {
    acc.windows
        .iter()
        .find(|w| {
            let l = w.label.to_ascii_lowercase();
            !l.contains("spark")
                && (w.window_seconds == Some(604_800) || l.contains("weekly") || l.contains("7d"))
        })
        .or_else(|| acc.windows.first())
        .and_then(|w| w.remaining_percent)
}

fn account_worker_error(error: tokio::task::JoinError) -> axum::response::Response {
    tracing::error!("Account operation failed to complete: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "Account operation was interrupted." })),
    )
        .into_response()
}

async fn post_probe_account_reset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    tokio::spawn(async move { probe_account_reset(state, id, q).await })
        .await
        .unwrap_or_else(account_worker_error)
}

async fn probe_account_reset(state: Arc<AppState>, id: String, q: LangQuery) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let ko = lang == "ko";

    let acc_lock = state.account_locks.lock_for_account(&id).await;
    let _guard = acc_lock.lock().await;

    let Some(mut acc) = state.store.account_by_id(&id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": if ko { "계정을 찾을 수 없습니다" } else { "Account not found" } })),
        )
            .into_response();
    };
    if acc.provider != ProviderKind::Codex {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": if ko { "리셋 확인 핑은 Codex 계정만 지원합니다" } else { "Reset probe ping is only supported for Codex accounts" }
            })),
        )
            .into_response();
    }

    let pre_creds = acc.credentials.clone();
    let before_remaining = primary_weekly_remaining(&acc);
    let before_credits = acc.extra_credits_balance;

    let probe = match providers::codex::probe_reset_direct(&state.http, &mut acc).await {
        Ok(res) => res,
        Err(e) => {
            state
                .store
                .persist_rotated_credentials(&id, pre_creds.as_ref(), acc.credentials.as_ref())
                .await;
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    };

    if !probe.rate_limited {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    }

    providers::sync_account(&state.http, &mut acc).await;
    let merged = state
        .store
        .merge_sync_result_guarded(&acc, pre_creds.as_ref(), true)
        .await
        .ok()
        .flatten()
        .unwrap_or(acc);

    let after_remaining = primary_weekly_remaining(&merged);
    let after_credits = merged.extra_credits_balance;
    let credits_delta = match (before_credits, after_credits) {
        (Some(b), Some(a)) => Some(((a - b) * 100.0).round() / 100.0),
        _ => None,
    };
    let reset_detected = match (before_remaining, after_remaining) {
        (Some(b), Some(a)) => a >= b + 5.0 || (b <= 1.0 && a >= 10.0),
        (None, Some(a)) => a >= 10.0,
        _ => false,
    };

    let message = if reset_detected {
        let b_pct = before_remaining.map(|v| v.round() as i64).unwrap_or(0);
        let a_pct = after_remaining.map(|v| v.round() as i64).unwrap_or(100);
        if ko {
            format!(
                "✅ {} 리셋 반영 확인! ({b_pct}% → {a_pct}% · CLI 미전환)",
                merged.label
            )
        } else {
            format!(
                "✅ {} reset confirmed! ({b_pct}% → {a_pct}% · CLI untouched)",
                merged.label
            )
        }
    } else if probe.rate_limited {
        if ko {
            format!(
                "⏳ {} 여전히 한도 초과(HTTP 429) — OpenAI 측 리셋 아직 미반영",
                merged.label
            )
        } else {
            format!(
                "⏳ {} still rate-limited (HTTP 429) — reset not yet applied by OpenAI",
                merged.label
            )
        }
    } else {
        let a_pct = after_remaining.map(|v| v.round() as i64).unwrap_or(0);
        let cr_note = match credits_delta {
            Some(d) if d < -0.01 => {
                if ko {
                    format!(" · 크레딧 {:.1} cr 변동", d)
                } else {
                    format!(" · credits {:.1} cr", d)
                }
            }
            _ => String::new(),
        };
        if ko {
            format!(
                "⏳ {} 여전히 {a_pct}% 유지 중 (OpenAI 측 리셋 미반영{cr_note} · CLI 미전환)",
                merged.label
            )
        } else {
            format!(
                "⏳ {} still at {a_pct}% (reset not yet applied by OpenAI{cr_note} · CLI untouched)",
                merged.label
            )
        }
    };

    drop(_guard);
    let dash = build_dashboard_full(&state, lang).await;
    Json(serde_json::json!({
        "ok": true,
        "label": merged.label,
        "http_status": probe.http_status,
        "rate_limited": probe.rate_limited,
        "header_used_percent": probe.header_used_percent,
        "before_remaining": before_remaining,
        "after_remaining": after_remaining,
        "before_credits": before_credits,
        "after_credits": after_credits,
        "credits_delta": credits_delta,
        "reset_detected": reset_detected,
        "message": message,
        "dashboard": dash,
    }))
    .into_response()
}

fn oauth_html_response(ok: bool, msg: &str) -> axum::response::Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        Html(oauth::callback_html(ok, msg)),
    )
        .into_response()
}

async fn get_google_callback(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let Some(code) = params.get("code") else {
        let err = params
            .get("error")
            .cloned()
            .unwrap_or_else(|| "인증 코드가 없습니다".into());
        return oauth_html_response(false, &err);
    };
    let Some(st) = params.get("state") else {
        return oauth_html_response(false, "state 파라미터가 누락되었습니다");
    };
    match state
        .oauth
        .complete_google_callback(code, st, &state.store, &state.http)
        .await
    {
        Ok(acc) => oauth_html_response(
            true,
            &format!("Antigravity 계정({})이 연결되었습니다! 대시보드로 돌아가세요.", acc.label),
        ),
        Err(e) => oauth_html_response(false, &format!("Antigravity 연결 실패: {e}")),
    }
}

#[derive(Deserialize, Default)]
struct SessionsQuery {
    limit: Option<usize>,
    /// Also list headless workers, subagents and archived chats (hidden by default).
    include_agents: Option<bool>,
}

async fn get_sessions(Query(q): Query<SessionsQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(120).clamp(1, 200);
    let include_agents = q.include_agents.unwrap_or(false);
    let list = tokio::task::spawn_blocking(move || {
        sessions::list_unified_sessions_with_options(limit, include_agents)
    })
    .await
    .unwrap_or_default();
    Json(list)
}

async fn get_session_detail(
    Path((provider_str, id)): Path<(String, String)>,
) -> impl IntoResponse {
    let provider = match provider_str.to_lowercase().as_str() {
        "codex" => ProviderKind::Codex,
        "claude" => ProviderKind::Claude,
        "antigravity" => ProviderKind::Antigravity,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "invalid provider" })),
            )
                .into_response();
        }
    };
    let res = tokio::task::spawn_blocking(move || sessions::get_session_detail(provider, &id))
        .await
        .ok()
        .flatten();
    match res {
        Some(detail) => Json(detail).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        )
            .into_response(),
    }
}

async fn post_open_native_app(Json(req): Json<sessions::OpenNativeAppReq>) -> impl IntoResponse {
    match sessions::open_native_app(req).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_send_session_prompt(
    Json(req): Json<sessions::SendSessionPromptReq>,
) -> impl IntoResponse {
    match sessions::send_prompt_to_session(req).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_stop_session_run(
    Json(req): Json<sessions::StopSessionRunReq>,
) -> impl IntoResponse {
    Json(sessions::stop_session_run(req).await)
}

async fn post_start_new_session(
    Json(req): Json<sessions::StartNewSessionReq>,
) -> impl IntoResponse {
    match sessions::start_new_session(req).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn get_setup_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let persisted = state.store.snapshot().await;
    Json(setup::build_setup_status(&persisted))
}

async fn post_open_settings(Json(req): Json<setup::OpenSettingsReq>) -> impl IntoResponse {
    match setup::open_macos_settings(&req.pane).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_install_cli(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match setup::install_cli_and_skills() {
        Ok((cli_path, skills_installed)) => {
            let persisted = state.store.snapshot().await;
            Json(serde_json::json!({
                "ok": true,
                "cli_path": cli_path,
                "skills_installed": skills_installed,
                "status": setup::build_setup_status(&persisted),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_set_launch_at_login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<setup::LaunchAtLoginReq>,
) -> impl IntoResponse {
    match setup::set_launch_at_login(req.enabled) {
        Ok(enabled) => {
            let persisted = state.store.snapshot().await;
            Json(serde_json::json!({
                "ok": true,
                "launch_at_login": enabled,
                "status": setup::build_setup_status(&persisted),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_parent_app_ax(Json(req): Json<setup::ParentAxReq>) -> impl IntoResponse {
    setup::set_parent_app_accessibility(req.trusted);
    Json(serde_json::json!({ "ok": true, "trusted": req.trusted }))
}

#[derive(Deserialize, Default)]
struct UpdateCheckQuery {
    force: Option<String>,
}

async fn get_update_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.updater.status().await)
}

async fn get_update_check(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UpdateCheckQuery>,
) -> impl IntoResponse {
    let force = matches!(q.force.as_deref(), Some("1") | Some("true") | Some("yes"));
    Json(state.updater.check_for_updates(&state.http, force).await)
}

async fn post_update_apply(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match state.updater.apply_update(&state.http).await {
        Ok(st) => Json(st).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn patch_update_prefs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<updater::UpdatePrefsReq>,
) -> impl IntoResponse {
    Json(state.updater.set_prefs(req).await)
}

#[derive(Deserialize)]
struct PrefsPatchReq {
    menu_bar_mode: Option<String>,
    sync_interval_mins: Option<u32>,
    auto_failover_codex: Option<bool>,
}

async fn patch_prefs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PrefsPatchReq>,
) -> impl IntoResponse {
    if let Some(mode) = req.menu_bar_mode {
        if let Err(e) = state.store.set_menu_bar_mode(mode).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    }
    if let Some(mins) = req.sync_interval_mins {
        if let Err(e) = state.store.set_sync_interval_mins(mins).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    }
    if let Some(failover) = req.auto_failover_codex {
        if let Err(e) = state.store.set_auto_failover_codex(failover).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
        if failover {
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                run_codex_auto_failover(&st).await;
            });
        }
    }
    let snap = state.store.snapshot().await;
    Json(serde_json::json!({
        "ok": true,
        "menu_bar_mode": snap.menu_bar_mode,
        "sync_interval_mins": snap.sync_interval_mins,
        "auto_failover_codex": snap.auto_failover_codex,
    }))
    .into_response()
}

async fn get_service_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let items = status::fetch_service_statuses(&state.http).await;
    *state.service_status.write().await = items.clone();
    Json(items)
}

#[derive(Deserialize, Default)]
struct AnalyticsQuery {
    range: Option<String>,
    format: Option<String>,
}

async fn compute_analytics_for_state(
    state: &Arc<AppState>,
    range: analytics::AnalyticsRange,
) -> analytics::UsageAnalytics {
    let persisted = state.store.snapshot().await;
    let news_snap = state.news.read().await.clone();
    let dash = advisor::build_dashboard(&persisted, news_snap, "en");
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / 1400.0);
    tokio::task::spawn_blocking(move || {
        analytics_for_dashboard(&persisted, &dash, range)
    })
    .await
    .unwrap_or_else(|_| analytics::UsageAnalytics {
        generated_at: Utc::now(),
        range: range.as_str().to_owned(),
        period_days: 30,
        billed_months: 1.0,
        total_tokens_30d: 0,
        api_equivalent_usd_30d: 0.0,
        monthly_subscription_usd: monthly_usd,
        period_subscription_usd: monthly_usd,
        overall_utilization_pct: None,
        total_utilized_usd: 0.0,
        total_idle_usd: monthly_usd,
        roi_multiplier: None,
        net_savings_usd: -monthly_usd,
        total_sessions_30d: 0,
        remote_tokens_30d: 0,
        remote_api_usd_30d: 0.0,
        fast_tokens: 0,
        fast_api_usd: 0.0,
        archive_days: 0,
        archive_since: None,
        by_account: vec![],
        by_provider: vec![],
        top_projects: vec![],
        top_models: vec![],
        daily_14d: vec![],
        chart_buckets: vec![],
    })
}

fn analytics_for_dashboard(
    persisted: &PersistedStore,
    dash: &DashboardResponse,
    range: analytics::AnalyticsRange,
) -> analytics::UsageAnalytics {
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / 1400.0);
    let mut provider_subs: HashMap<ProviderKind, f64> = HashMap::new();
    let mut account_inputs: Vec<analytics::AccountAnalyticsInput> = Vec::new();
    for acc in &dash.accounts {
        if !acc.enabled {
            continue;
        }
        let acc_usd = if let Some(cost) = acc.billing.monthly_cost {
            match acc.billing.currency.as_deref().unwrap_or("USD") {
                "KRW" | "₩" => cost / 1400.0,
                _ => cost,
            }
        } else {
            acc.token_estimate.effective_monthly_usd
        };
        if acc_usd > 0.0 {
            *provider_subs.entry(acc.provider).or_insert(0.0) += acc_usd;
        }
        account_inputs.push(analytics::AccountAnalyticsInput {
            account_id: acc.id.clone(),
            label: acc.label.clone(),
            email: acc.email.clone(),
            provider: acc.provider,
            tier_label: acc.token_estimate.tier_label.clone(),
            monthly_subscription_usd: acc_usd,
            weekly_capacity_tokens: acc.token_estimate.weekly_capacity_tokens,
        });
    }
    analytics::compute_usage_analytics_with_accounts(
        persisted,
        range,
        monthly_usd,
        &provider_subs,
        &account_inputs,
    )
}

async fn get_analytics(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AnalyticsQuery>,
) -> impl IntoResponse {
    let range = analytics::AnalyticsRange::from_str_lossy(q.range.as_deref());
    Json(compute_analytics_for_state(&state, range).await)
}

async fn get_analytics_export(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AnalyticsQuery>,
) -> impl IntoResponse {
    let range = analytics::AnalyticsRange::from_str_lossy(q.range.as_deref());
    let format = q.format.as_deref().unwrap_or("csv").trim().to_ascii_lowercase();
    let data = compute_analytics_for_state(&state, range).await;
    let stamp = Utc::now().format("%Y-%m-%d");
    if format == "json" {
        let filename = format!("nocap-report-{}-{stamp}.json", data.range);
        let body = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into());
        (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json; charset=utf-8"),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                        .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
                ),
            ],
            body,
        )
            .into_response()
    } else {
        let filename = format!("nocap-report-{}-{stamp}.csv", data.range);
        let body = analytics::export_analytics_csv(&data);
        (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/csv; charset=utf-8"),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
                        .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
                ),
            ],
            body,
        )
            .into_response()
    }
}

async fn post_analytics_export_file(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AnalyticsQuery>,
) -> impl IntoResponse {
    let range = analytics::AnalyticsRange::from_str_lossy(q.range.as_deref());
    let format = q.format.as_deref().unwrap_or("csv").trim().to_ascii_lowercase();
    let data = compute_analytics_for_state(&state, range).await;
    let stamp = Utc::now().format("%Y-%m-%d");
    let ext = if format == "json" { "json" } else { "csv" };
    let filename = format!("nocap-report-{}-{stamp}.{ext}", data.range);
    let downloads = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let _ = std::fs::create_dir_all(&downloads);
    let dest = downloads.join(&filename);
    let body = if ext == "json" {
        serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into())
    } else {
        analytics::export_analytics_csv(&data)
    };
    if let Err(e) = std::fs::write(&dest, body.as_bytes()) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("리포트 저장 실패: {e}") })),
        )
            .into_response();
    }
    let _ = tokio::process::Command::new("/usr/bin/open")
        .args(["-R", &dest.to_string_lossy()])
        .status()
        .await;
    Json(serde_json::json!({
        "ok": true,
        "path": dest.to_string_lossy(),
        "filename": filename,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ActivateApiCreditsReq {}

async fn post_activate_api_credits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
    Json(_req): Json<ActivateApiCreditsReq>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    match state
        .store
        .activate_api_credit_account(&id, Utc::now())
        .await
    {
        Ok(provider) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "provider": provider,
                "account_id": id,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(error) => api_credit_pin_error(error, lang),
    }
}

async fn delete_activate_api_credits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    match state.store.clear_api_credit_pin(&id).await {
        Ok(unpinned) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "unpinned": unpinned,
                "account_id": id,
                "dashboard": dashboard,
            }))
            .into_response()
        }
        Err(error) => api_credit_pin_error(error, lang),
    }
}

fn api_credit_pin_error(
    error: store::ActivateApiCreditError,
    lang: &str,
) -> axum::response::Response {
    use store::ActivateApiCreditError::*;
    let status = match error {
        NotFound => StatusCode::NOT_FOUND,
        Ineligible(_) => StatusCode::CONFLICT,
        Persist(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": error.message(lang) })),
    )
        .into_response()
}

async fn post_activate_codex(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    let worker = Arc::clone(&state);
    let result = tokio::spawn(async move { activate_codex_internal(&worker, &id).await }).await;
    let result = match result {
        Ok(result) => result,
        Err(error) => return account_worker_error(error),
    };
    match result {
        Ok((activated_label, daemon_restarted, daemon_note)) => {
            let dash = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "activated_label": activated_label,
                "daemon_restarted": daemon_restarted,
                "daemon_note": daemon_note,
                "dashboard": dash,
            }))
            .into_response()
        }
        Err(e) => {
            let status = if e.contains("찾을 수 없습니다") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(serde_json::json!({ "error": e }))).into_response()
        }
    }
}

async fn post_activate_claude(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    // Complete credential rotation and native activation even if the client times out.
    let worker = Arc::clone(&state);
    let result = tokio::spawn(async move { activate_claude_internal(&worker, &id).await }).await;
    let result = result.unwrap_or_else(|_| Err("Claude 계정 전환 작업이 중단되었습니다".into()));
    local_activation_response(&state, q, result, CLAUDE_ACCOUNT_NOT_FOUND).await
}

async fn post_activate_antigravity(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let worker = Arc::clone(&state);
    let result = tokio::spawn(async move { activate_antigravity_internal(&worker, &id).await }).await;
    let result = result.unwrap_or_else(|_| Err("Antigravity 계정 전환 작업이 중단되었습니다".into()));
    local_activation_response(&state, q, result, ANTIGRAVITY_ACCOUNT_NOT_FOUND).await
}

async fn local_activation_response(
    state: &Arc<AppState>,
    q: LangQuery,
    result: Result<(String, bool, Option<String>), String>,
    not_found: &str,
) -> axum::response::Response {
    match result {
        Ok((activated_label, _, note)) => {
            let dash = build_dashboard_full(state, q.lang.as_deref().unwrap_or("en")).await;
            Json(serde_json::json!({
                "ok": true,
                "activated_label": activated_label,
                "daemon_restarted": false,
                "daemon_note": note,
                "dashboard": dash,
            }))
            .into_response()
        }
        Err(e) => {
            let status = if e == not_found {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(serde_json::json!({ "error": e }))).into_response()
        }
    }
}

async fn post_use_banked_reset(
    State(state): State<Arc<AppState>>,
    Path((id, credit_id)): Path<(String, String)>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    tokio::spawn(async move { use_banked_reset(state, id, credit_id, q).await })
        .await
        .unwrap_or_else(account_worker_error)
}

async fn use_banked_reset(state: Arc<AppState>, id: String, credit_id: String, q: LangQuery) -> axum::response::Response {
    let lang = q.lang.as_deref().unwrap_or("en");
    let redeem_res = {
        let acc_lock = state.account_locks.lock_for_account(&id).await;
        let _guard = acc_lock.lock().await;
        let Some(mut target) = state.store.account_by_id(&id).await.filter(|a| {
            matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)
        }) else {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "지원하는 계정을 찾을 수 없습니다" })),
            )
                .into_response();
        };
        let pre_creds = target.credentials.clone();

        let res = match target.provider {
            ProviderKind::Codex => {
                providers::codex::consume_reset_credit(&state.http, &mut target, &credit_id).await
            }
            ProviderKind::Claude => {
                providers::claude::consume_reset_credit(&state.http, &mut target, &credit_id).await
            }
            ProviderKind::Antigravity => Err("Antigravity는 리셋권 발동을 지원하지 않습니다".into()),
        };
        if res.is_ok() {
            providers::sync_account(&state.http, &mut target).await;
            let _ = state
                .store
                .merge_sync_result_guarded(&target, pre_creds.as_ref(), true)
                .await;
        } else {
            state
                .store
                .persist_rotated_credentials(&id, pre_creds.as_ref(), target.credentials.as_ref())
                .await;
        }
        res
    };

    match redeem_res {
        Ok(outcome) => {
            run_auto_start_5h_pass(&state).await;
            let dash = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "outcome": outcome,
                "dashboard": dash,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

fn accounts_match(existing: &AccountRecord, candidate: &AccountRecord) -> bool {
    if existing.id == candidate.id {
        return true;
    }
    if existing.provider == ProviderKind::Codex && candidate.provider == ProviderKind::Codex {
        let a_ext = existing
            .credentials
            .as_ref()
            .and_then(|c| c.external_account_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let b_ext = candidate
            .credentials
            .as_ref()
            .and_then(|c| c.external_account_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if a_ext.is_some() && a_ext == b_ext {
            return true;
        }
    }
    false
}

fn startable_5h_windows(account: &AccountRecord, now: DateTime<Utc>) -> Vec<(String, String)> {
    if account.is_weekly_only() {
        return Vec::new();
    }
    // Antigravity pairs each 5h window with its own weekly model-family bucket.
    if account.provider != ProviderKind::Antigravity
        && account
            .windows
            .iter()
            .any(|w| is_aggregate_weekly_window(w) && w.remaining_percent.is_some_and(|r| r <= 1.0))
    {
        return Vec::new();
    }
    providers::find_idle_5h_windows(account, now)
        .into_iter()
        .filter(|(id, _)| {
            account
                .windows
                .iter()
                .any(|w| w.id == *id && is_primary_5h_window(w))
        })
        .collect()
}

fn validate_manual_start_5h_target(
    account: &AccountRecord,
    req_window_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(String, String), &'static str> {
    if !account.enabled {
        return Err("비활성화된 계정의 5h 타이머는 시동할 수 없습니다.");
    }
    if account.is_weekly_only() {
        return Err(
            "이 계정은 5시간 세션 한도가 없는 주간 전용 플랜이라 5h 타이머를 시동할 수 없습니다.",
        );
    }
    let mut idle = startable_5h_windows(account, now).into_iter();
    let Some(id) = req_window_id else {
        return idle.next().ok_or("현재 시동 가능한 유휴 5h 창이 없습니다 (이미 실행 중이거나 주간 전용/주간 한도 소진 계정입니다).");
    };
    if let Some(window) = idle.find(|(wid, _)| wid == id) {
        return Ok(window);
    }
    let window = account
        .windows
        .iter()
        .find(|w| w.id == id)
        .ok_or("요청한 창이 존재하지 않습니다.")?;
    if !is_primary_5h_window(window) {
        return Err("요청한 창은 시동 가능한 5시간 세션 창이 아닙니다.");
    }
    if window.resets_at.is_some_and(|reset| reset > now) {
        return Err("요청한 5h 타이머가 이미 실행 중입니다.");
    }
    if providers::is_5h_window_idle(window, now) {
        return Err("해당 5h 창에 대응하는 주간 한도가 소진되었습니다.");
    }
    Err("요청한 5h 창은 현재 유휴 상태가 아닙니다.")
}

fn running_5h_reset(
    account: &AccountRecord,
    id: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    account
        .windows
        .iter()
        .find(|w| w.id == id && is_primary_5h_window(w))
        .and_then(|w| w.resets_at)
        .filter(|reset| *reset > now)
}

enum Start5hError {
    AccountNotFound,
    Rejected(&'static str),
    Provider(String),
    Unconfirmed,
}

impl Start5hError {
    fn message(&self) -> &str {
        match self {
            Self::AccountNotFound => "계정을 찾을 수 없습니다",
            Self::Rejected(message) => message,
            Self::Provider(message) => message,
            Self::Unconfirmed => {
                "시동 요청을 보냈지만 5h 창의 다음 리셋 시각을 확인하지 못했습니다. 자동 시동은 60분 후 다시 시도합니다."
            }
        }
    }
}

enum Start5hTrigger {
    Manual,
    Automatic,
}

struct Started5hWindow {
    account: AccountRecord,
    via: String,
    label: String,
    resets_at: DateTime<Utc>,
}

async fn start_verified_5h_window(
    state: &AppState,
    id: &str,
    req_window_id: Option<&str>,
    trigger: Start5hTrigger,
) -> Result<Started5hWindow, Start5hError> {
    let lock = state.account_locks.lock_for_account(id).await;
    let _guard = lock.lock().await;
    let mut target = state
        .store
        .account_by_id(id)
        .await
        .ok_or(Start5hError::AccountNotFound)?;
    let now = Utc::now();
    let (window_id, label) = validate_manual_start_5h_target(&target, req_window_id, now)
        .map_err(Start5hError::Rejected)?;
    let key = format!("{id}:{window_id}");
    if matches!(trigger, Start5hTrigger::Automatic) {
        if is_auto_start_blocked_by_error(target.last_error.as_deref()) {
            return Err(Start5hError::Rejected(
                "인증 또는 요청 한도 오류로 인해 자동 시동을 일시 보류 중입니다.",
            ));
        }
        if state
            .auto_start_last
            .lock()
            .await
            .get(&key)
            .is_some_and(|&(until, _)| until > now)
        {
            return Err(Start5hError::Rejected("자동 시동 재시도 대기 중입니다."));
        }
    }

    let previous = target.credentials.clone();
    let ping = providers::start_5h_window(&state.http, &mut target, Some(&window_id)).await;
    state
        .store
        .persist_rotated_credentials(id, previous.as_ref(), target.credentials.as_ref())
        .await;
    let via = match ping {
        Ok(via) => via,
        Err(error) => {
            if matches!(trigger, Start5hTrigger::Automatic) {
                let mut cooldowns = state.auto_start_last.lock().await;
                let prev_failures = cooldowns.get(&key).map(|&(_, f)| f).unwrap_or(0);
                let (mins, failures) = auto_start_error_backoff_mins(prev_failures, &error);
                cooldowns.insert(key, (Utc::now() + chrono::Duration::minutes(mins), failures));
            }
            return Err(Start5hError::Provider(error));
        }
    };

    // Record a provisional cooldown immediately after the ping succeeds so even a client
    // disconnect or panic during the confirmation sleep can never send a duplicate ping.
    state
        .auto_start_last
        .lock()
        .await
        .insert(key.clone(), (Utc::now() + chrono::Duration::minutes(5), 0));

    // Give the provider a confirmation poll to publish the new reset time without sending another ping.
    // Claude gets a single 5s confirmation poll to avoid firing 3 usage calls within 10s at every 5h reset.
    let pre_sync_creds = target.credentials.clone();
    let mut resets_at = None;
    let poll_delays: &[u64] = if target.provider == ProviderKind::Claude {
        &[5000]
    } else {
        &[1500, 2500]
    };
    for &delay_ms in poll_delays {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        let _ = providers::sync_account_with_mode(&state.http, &mut target, providers::SyncMode::Reset).await;
        if target.last_error.is_none() {
            resets_at = running_5h_reset(&target, &window_id, Utc::now());
            if resets_at.is_some() {
                break;
            }
        } else if target.last_error.as_deref().is_some_and(is_rate_limit_error) {
            break;
        }
    }
    let _ = state
        .store
        .merge_sync_result_guarded(&target, pre_sync_creds.as_ref(), true)
        .await;
    let cooldown = if resets_at.is_some() { 1 } else { 60 };
    state
        .auto_start_last
        .lock()
        .await
        .insert(key, (Utc::now() + chrono::Duration::minutes(cooldown), 0));
    Ok(Started5hWindow {
        account: target,
        via,
        label,
        resets_at: resets_at.ok_or(Start5hError::Unconfirmed)?,
    })
}

async fn run_auto_start_5h_pass(state: &Arc<AppState>) {
    let _pass_guard = state.auto_start_pass_lock.lock().await;
    let persisted = state.store.snapshot().await;
    let cfg = &persisted.auto_start_5h;
    if !cfg.enabled {
        return;
    }

    let now = Utc::now();
    for snapshot_acc in persisted.accounts {
        if !snapshot_acc.enabled || is_auto_start_blocked_by_error(snapshot_acc.last_error.as_deref()) {
            continue;
        }
        let provider_on = match snapshot_acc.provider {
            ProviderKind::Claude => cfg.claude,
            ProviderKind::Antigravity => cfg.antigravity,
            ProviderKind::Codex => cfg.codex,
        };
        if !provider_on {
            continue;
        }

        for (win_id, win_label) in startable_5h_windows(&snapshot_acc, now) {
            let result = start_verified_5h_window(
                state,
                &snapshot_acc.id,
                Some(&win_id),
                Start5hTrigger::Automatic,
            )
            .await;
            match result {
                Ok(started) if persisted.notifications.enabled => {
                    state
                        .notifier
                        .timer_started(&started.account, &started.label);
                    notifier::enqueue_notification(
                        &format!(
                            "⏱️ 5h 타이머 자동 시동 · {}",
                            started.account.provider.display_name()
                        ),
                        &format!(
                            "{} ({}) — {}으로 5시간 시계를 미리 시작했습니다 · {} 리셋 예정",
                            started.account.label,
                            started.label,
                            started.via,
                            advisor::format_local_reset_ko_en(started.resets_at, true),
                        ),
                        "open_dashboard",
                    );
                }
                Err(Start5hError::Provider(err)) => {
                    tracing::warn!(
                        "5h auto-start failed for {} ({}): {}",
                        snapshot_acc.label,
                        win_label,
                        err
                    );
                }
                _ => {}
            }
        }
    }
}

#[derive(Deserialize, Default)]
struct Start5hReq {
    #[serde(default)]
    window_id: Option<String>,
}

async fn post_start_5h_window(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
    body: Option<Json<Start5hReq>>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    let req_window_id = body.and_then(|Json(b)| b.window_id);
    let worker = Arc::clone(&state);
    let result = tokio::spawn(async move {
        start_manual_window(&worker, &id, req_window_id.as_deref()).await
    })
    .await;
    let result = match result {
        Ok(result) => result,
        Err(error) => return account_worker_error(error),
    };
    match result {
        Ok((via, window_label)) => {
            let dashboard = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({"ok": true, "via": via, "window_label": window_label, "dashboard": dashboard})).into_response()
        }
        Err(error) => {
            let status = match error {
                Start5hError::AccountNotFound => StatusCode::NOT_FOUND,
                Start5hError::Unconfirmed => StatusCode::BAD_GATEWAY,
                _ => StatusCode::BAD_REQUEST,
            };
            (status, Json(serde_json::json!({"error": error.message()}))).into_response()
        }
    }
}

async fn start_manual_window(
    state: &AppState,
    id: &str,
    req_window_id: Option<&str>,
) -> Result<(String, String), Start5hError> {
    let started =
        start_verified_5h_window(state, id, req_window_id, Start5hTrigger::Manual).await?;
    state
        .notifier
        .timer_started(&started.account, &started.label);
    Ok((started.via, started.label))
}

async fn patch_auto_start_5h(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AutoStart5hSettings>,
) -> impl IntoResponse {
    match state.store.update_auto_start_5h(req).await {
        Ok(saved) => {
            if saved.enabled {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    run_auto_start_5h_pass(&st).await;
                });
            }
            (StatusCode::OK, Json(saved)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

const AUTO_REDEEM_KEEP_AWAKE_BUFFER_MINS: i64 = 30;
const AUTO_REDEEM_MIN_REMAINING_SECS: i64 = 5;
const AUTO_REDEEM_MIN_USED_PERCENT: f64 = 1.0;

#[derive(Debug, Clone)]
enum AutoRedeemAttempt {
    /// Permanently completed for this expiring credit (redeemed, already gone, final skip, or
    /// non-retryable provider rejection). Retained until 1h past expiry to prevent duplicate calls.
    Finalized { expires_at: DateTime<Utc> },
    /// Retryable state (transient network/429/5xx/cooldown or early 0%/limit re-check).
    RetryAfter {
        retry_after: DateTime<Utc>,
        attempts: u32,
        expires_at: DateTime<Utc>,
    },
}

impl AutoRedeemAttempt {
    fn expires_at(&self) -> DateTime<Utc> {
        match *self {
            Self::Finalized { expires_at } | Self::RetryAfter { expires_at, .. } => expires_at,
        }
    }

    fn is_finalized(&self) -> bool {
        matches!(self, Self::Finalized { .. })
    }

    fn ready_at(&self, now: DateTime<Utc>) -> bool {
        match *self {
            Self::Finalized { .. } => false,
            Self::RetryAfter { retry_after, .. } => now >= retry_after,
        }
    }
}

fn auto_redeem_credit_key(account: &AccountRecord, credit: &BankedResetCredit) -> Option<String> {
    let exp_ts = credit.expires_at?.timestamp();
    match account.provider {
        ProviderKind::Claude => {
            if credit.source != "claude_api" {
                return None;
            }
            let grant = credit
                .grant_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            Some(format!("claude:{}:{}:{}", account.id, grant, exp_ts))
        }
        ProviderKind::Codex => {
            if credit.source != "codex_api" {
                return None;
            }
            let cid = credit.id.trim();
            if cid.is_empty() {
                return None;
            }
            Some(format!("codex:{}:{}:{}", account.id, cid, exp_ts))
        }
        ProviderKind::Antigravity => None,
    }
}

fn credit_requires_limit_unmet(provider: ProviderKind, credit: &BankedResetCredit) -> bool {
    provider == ProviderKind::Claude
        && credit.usable_now == Some(false)
        && credit.use_requires_limit != Some(false)
}

fn window_used_percent(w: &QuotaWindow) -> Option<f64> {
    w.used_percent
        .or_else(|| w.remaining_percent.map(|r| (100.0 - r).clamp(0.0, 100.0)))
        .map(|u| u.clamp(0.0, 100.0))
}

fn is_non_resettable_overage_window(w: &QuotaWindow) -> bool {
    let id = w.id.to_ascii_lowercase();
    let label = w.label.to_ascii_lowercase();
    id == "claude-extra-usage" || label.contains("extra usage")
}

fn window_matches_claude_clear_key(w: &QuotaWindow, clear_key: &str) -> bool {
    if is_non_resettable_overage_window(w) {
        return false;
    }
    let id = w.id.to_ascii_lowercase();
    let label = w.label.to_ascii_lowercase();
    match clear_key {
        "five_hour" => id == "five_hour" || is_primary_5h_window(w),
        "seven_day" => id == "seven_day" || is_aggregate_weekly_window(w),
        "seven_day_opus" => id == "seven_day_opus" || id.contains("opus") || label.contains("opus"),
        "seven_day_sonnet" => {
            id == "seven_day_sonnet" || id.contains("sonnet") || label.contains("sonnet")
        }
        "seven_day_overage_included" => {
            id.contains("fable")
                || id.contains("overage_included")
                || label.contains("fable")
        }
        "seven_day_cowork" => {
            id == "seven_day_cowork" || id.contains("cowork") || label.contains("cowork")
        }
        "seven_day_oauth_apps" => {
            id == "seven_day_oauth_apps" || id.contains("oauth") || label.contains("oauth")
        }
        other => {
            let norm = other.to_ascii_lowercase();
            id == norm || id.contains(&norm) || label.contains(&norm)
        }
    }
}

/// Returns covered windows that currently have `>= 1%` usage and would benefit from redeeming `credit`.
/// Returns an empty vector when all covered windows are at 0% (or no telemetry is available).
fn credit_redeemable_usage_windows(
    account: &AccountRecord,
    credit: &BankedResetCredit,
) -> Vec<(String, f64)> {
    let candidate_windows: Vec<&QuotaWindow> = match account.provider {
        ProviderKind::Claude if !credit.clears.is_empty() => {
            let known_keys = [
                "five_hour",
                "seven_day",
                "seven_day_opus",
                "seven_day_sonnet",
                "seven_day_overage_included",
                "seven_day_cowork",
                "seven_day_oauth_apps",
            ];
            let has_unknown_key = credit
                .clears
                .iter()
                .any(|k| !known_keys.contains(&k.as_str()));
            let matched: Vec<&QuotaWindow> = account
                .windows
                .iter()
                .filter(|w| {
                    credit
                        .clears
                        .iter()
                        .any(|key| window_matches_claude_clear_key(w, key))
                })
                .collect();
            if matched.is_empty() && has_unknown_key {
                account
                    .windows
                    .iter()
                    .filter(|w| !is_non_resettable_overage_window(w))
                    .collect()
            } else {
                matched
            }
        }
        ProviderKind::Claude | ProviderKind::Codex => account
            .windows
            .iter()
            .filter(|w| !is_non_resettable_overage_window(w))
            .collect(),
        ProviderKind::Antigravity => Vec::new(),
    };

    candidate_windows
        .into_iter()
        .filter_map(|w| {
            let used = window_used_percent(w)?;
            (used >= AUTO_REDEEM_MIN_USED_PERCENT).then(|| (w.label.clone(), used))
        })
        .collect()
}

fn format_usage_summary(used_windows: &[(String, f64)]) -> String {
    used_windows
        .iter()
        .map(|(label, used)| format!("{label} {:.0}% 사용", used.round()))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn is_permanent_auto_redeem_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("nothing_to_reset")
        || low.contains("no_credit")
        || low.contains("not_limited")
        || low.contains("already_used")
        || low.contains("already_redeemed")
        || low.contains("ineligible")
        || low.contains("http 400")
        || low.contains("http 401")
        || low.contains("http 403")
        || low.contains("http 404")
        || low.contains("grant_id")
        || err.contains("한도에 도달하지 않아")
        || err.contains("이미 사용된")
        || err.contains("이미 만료되었거나 소진")
        || err.contains("사용할 수 없습니다")
        || err.contains("인증 정보가 없습니다")
        || err.contains("재로그인이 필요")
}

fn next_recheck_before_expiry(
    now: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let secs_left = (expires_at - now).num_seconds();
    if secs_left <= 60 {
        return None;
    }
    let final_check = expires_at - chrono::Duration::seconds(45);
    let periodic = now + chrono::Duration::seconds(180);
    let next = periodic.min(final_check);
    (next > now).then_some(next)
}

fn is_credit_due_for_auto_redeem(
    account: &AccountRecord,
    credit: &BankedResetCredit,
    cfg: &AutoRedeemBankedSettings,
    states: &HashMap<String, AutoRedeemAttempt>,
    now: DateTime<Utc>,
) -> bool {
    if !account.enabled
        || account.source == AccountSource::Manual
        || !cfg.provider_enabled(account.provider)
    {
        return false;
    }
    let Some(key) = auto_redeem_credit_key(account, credit) else {
        return false;
    };
    let Some(exp) = credit.expires_at else {
        return false;
    };
    let secs_left = (exp - now).num_seconds();
    let lead_secs = i64::from(cfg.normalized_lead_minutes()) * 60;
    if secs_left <= AUTO_REDEEM_MIN_REMAINING_SECS || secs_left > lead_secs {
        return false;
    }
    states.get(&key).is_none_or(|st| st.ready_at(now))
}

fn has_any_due_auto_redeem(
    store: &PersistedStore,
    states: &HashMap<String, AutoRedeemAttempt>,
    now: DateTime<Utc>,
) -> bool {
    if !store.auto_redeem_banked.enabled {
        return false;
    }
    store.accounts.iter().any(|acc| {
        acc.api_banked_resets.iter().any(|credit| {
            is_credit_due_for_auto_redeem(acc, credit, &store.auto_redeem_banked, states, now)
        })
    })
}

/// Returns true when macOS should prevent idle sleep because an eligible auto-redeem banked reset
/// will trigger within 30 minutes (from `expires_at - lead_minutes - 30m` until `expires_at` or
/// until that credit is finalized/consumed).
fn should_keep_awake_for_banked_redeem(
    store: &PersistedStore,
    states: &HashMap<String, AutoRedeemAttempt>,
    now: DateTime<Utc>,
) -> bool {
    let cfg = &store.auto_redeem_banked;
    if !cfg.enabled {
        return false;
    }
    let keep_awake_secs =
        (i64::from(cfg.normalized_lead_minutes()) + AUTO_REDEEM_KEEP_AWAKE_BUFFER_MINS) * 60;
    store.accounts.iter().any(|acc| {
        if !acc.enabled
            || acc.source == AccountSource::Manual
            || !cfg.provider_enabled(acc.provider)
        {
            return false;
        }
        acc.api_banked_resets.iter().any(|credit| {
            let Some(key) = auto_redeem_credit_key(acc, credit) else {
                return false;
            };
            if states.get(&key).is_some_and(AutoRedeemAttempt::is_finalized) {
                return false;
            }
            if credit_requires_limit_unmet(acc.provider, credit) {
                return false;
            }
            let Some(exp) = credit.expires_at else {
                return false;
            };
            let secs_left = (exp - now).num_seconds();
            secs_left > AUTO_REDEEM_MIN_REMAINING_SECS && secs_left <= keep_awake_secs
        })
    })
}

fn prune_expired_auto_redeem_states(
    states: &mut HashMap<String, AutoRedeemAttempt>,
    now: DateTime<Utc>,
) {
    let cutoff = now - chrono::Duration::hours(1);
    states.retain(|_, st| st.expires_at() > cutoff);
}

async fn run_auto_redeem_banked_pass(state: &Arc<AppState>) {
    let _pass_guard = state.auto_redeem_pass_lock.lock().await;
    let persisted = state.store.snapshot().await;
    let cfg = persisted.auto_redeem_banked.clone();
    if !cfg.enabled {
        return;
    }

    let now = Utc::now();
    let due_account_ids: Vec<String> = {
        let mut states = state.auto_redeem_state.lock().await;
        prune_expired_auto_redeem_states(&mut states, now);
        persisted
            .accounts
            .iter()
            .filter(|acc| {
                acc.api_banked_resets
                    .iter()
                    .any(|c| is_credit_due_for_auto_redeem(acc, c, &cfg, &states, now))
            })
            .map(|acc| acc.id.clone())
            .collect()
    };

    if due_account_ids.is_empty() {
        return;
    }

    let mut redeemed_any = false;
    let mut synced_any = false;

    for acc_id in due_account_ids {
        let acc_lock = state.account_locks.lock_for_account(&acc_id).await;
        let _guard = acc_lock.lock().await;

        let Some(mut target) = state.store.account_by_id(&acc_id).await else {
            continue;
        };
        let check_now = Utc::now();
        let initial_due_keys: Vec<(String, DateTime<Utc>)> = {
            let states = state.auto_redeem_state.lock().await;
            target
                .api_banked_resets
                .iter()
                .filter(|c| is_credit_due_for_auto_redeem(&target, c, &cfg, &states, check_now))
                .filter_map(|c| Some((auto_redeem_credit_key(&target, c)?, c.expires_at?)))
                .collect()
        };
        if initial_due_keys.is_empty() {
            continue;
        }

        // Step 1: Fresh live sync before redeeming so we never double-redeem manually used credits
        // or act on stale 0% usage data.
        let pre_creds = target.credentials.clone();
        let synced = providers::sync_account_with_mode(
            &state.http,
            &mut target,
            providers::SyncMode::Manual,
        )
        .await;
        let sync_ok = synced && target.last_error.is_none();
        if synced {
            let _ = state
                .store
                .merge_sync_result_guarded(&target, pre_creds.as_ref(), true)
                .await;
            synced_any = true;
        }

        let after_sync_now = Utc::now();
        if !sync_ok {
            let soonest_secs = initial_due_keys
                .iter()
                .map(|(_, exp)| (*exp - after_sync_now).num_seconds())
                .min()
                .unwrap_or(0);
            if soonest_secs > 75 {
                let mut states = state.auto_redeem_state.lock().await;
                for (key, exp) in initial_due_keys {
                    let prev = match states.get(&key) {
                        Some(AutoRedeemAttempt::RetryAfter { attempts, .. }) => *attempts,
                        _ => 0,
                    };
                    states.insert(
                        key,
                        AutoRedeemAttempt::RetryAfter {
                            retry_after: after_sync_now + chrono::Duration::seconds(30),
                            attempts: prev.saturating_add(1),
                            expires_at: exp,
                        },
                    );
                }
                tracing::warn!(
                    "Auto-redeem pre-sync failed for {} ({}s left); will retry in 30s",
                    target.label,
                    soonest_secs
                );
                continue;
            }
            tracing::warn!(
                "Auto-redeem pre-sync failed for {} with {}s left; falling back to cached state",
                target.label,
                soonest_secs
            );
        }

        // Re-collect due credits from refreshed state, earliest expiry first.
        let mut due_credits: Vec<(String, BankedResetCredit)> = {
            let states = state.auto_redeem_state.lock().await;
            target
                .api_banked_resets
                .iter()
                .filter(|c| is_credit_due_for_auto_redeem(&target, c, &cfg, &states, after_sync_now))
                .filter_map(|c| Some((auto_redeem_credit_key(&target, c)?, c.clone())))
                .collect()
        };
        due_credits.sort_by_key(|(_, c)| c.expires_at);

        // Any previously-due key that disappeared after fresh sync was already redeemed or expired.
        if sync_ok {
            let mut states = state.auto_redeem_state.lock().await;
            for (old_key, old_exp) in &initial_due_keys {
                if !due_credits.iter().any(|(k, _)| k == old_key) {
                    states.insert(
                        old_key.clone(),
                        AutoRedeemAttempt::Finalized {
                            expires_at: *old_exp,
                        },
                    );
                }
            }
        }

        // Deduplicate by stable key (e.g. a Claude grant with resets_left > 1 shares one key).
        let mut seen_keys = std::collections::HashSet::new();
        due_credits.retain(|(k, _)| seen_keys.insert(k.clone()));

        let notify_on = persisted.notifications.enabled;

        for (credit_key, credit) in due_credits {
            let Some(exp) = credit.expires_at else {
                continue;
            };
            let now_step = Utc::now();
            let secs_left = (exp - now_step).num_seconds();
            if secs_left <= AUTO_REDEEM_MIN_REMAINING_SECS {
                continue;
            }

            if credit_requires_limit_unmet(target.provider, &credit) {
                let mut states = state.auto_redeem_state.lock().await;
                if let Some(next_at) = next_recheck_before_expiry(now_step, exp) {
                    states.insert(
                        credit_key,
                        AutoRedeemAttempt::RetryAfter {
                            retry_after: next_at,
                            attempts: 0,
                            expires_at: exp,
                        },
                    );
                } else {
                    states.insert(
                        credit_key,
                        AutoRedeemAttempt::Finalized { expires_at: exp },
                    );
                    drop(states);
                    if notify_on {
                        notifier::enqueue_notification(
                            &format!("⏭️ 리셋권 자동 사용 건너뜀 · {}", target.provider.display_name()),
                            &format!(
                                "{} — {} 만료 직전이나 한도 도달 필수 조건(0% 미도달)으로 자동 발동할 수 없습니다.",
                                target.label, credit.label
                            ),
                            "open_dashboard",
                        );
                    }
                }
                continue;
            }

            let used_windows = credit_redeemable_usage_windows(&target, &credit);
            if used_windows.is_empty() {
                let mut states = state.auto_redeem_state.lock().await;
                if let Some(next_at) = next_recheck_before_expiry(now_step, exp) {
                    states.insert(
                        credit_key,
                        AutoRedeemAttempt::RetryAfter {
                            retry_after: next_at,
                            attempts: 0,
                            expires_at: exp,
                        },
                    );
                } else {
                    states.insert(
                        credit_key,
                        AutoRedeemAttempt::Finalized { expires_at: exp },
                    );
                    drop(states);
                    if notify_on {
                        notifier::enqueue_notification(
                            &format!("⏭️ 리셋권 자동 사용 건너뜀 · {}", target.provider.display_name()),
                            &format!(
                                "{} — {} 만료 직전 확인 결과 초기화할 사용량이 0%여서 건너뛰었습니다.",
                                target.label, credit.label
                            ),
                            "open_dashboard",
                        );
                    }
                }
                continue;
            }

            // Step 2: Redeem the expiring banked reset credit!
            let usage_before = format_usage_summary(&used_windows);
            let mins_left_display = ((secs_left + 59) / 60).max(1);
            let pre_redeem_creds = target.credentials.clone();
            let redeem_res = match target.provider {
                ProviderKind::Codex => {
                    providers::codex::consume_reset_credit(&state.http, &mut target, &credit.id)
                        .await
                }
                ProviderKind::Claude => {
                    providers::claude::consume_reset_credit(&state.http, &mut target, &credit.id)
                        .await
                }
                ProviderKind::Antigravity => continue,
            };

            match redeem_res {
                Ok(outcome) => {
                    tracing::info!(
                        "Auto-redeemed expiring banked reset for {} ({}, outcome={}, usage_before={})",
                        target.label,
                        credit.label,
                        outcome,
                        usage_before
                    );
                    {
                        let mut states = state.auto_redeem_state.lock().await;
                        states.insert(
                            credit_key,
                            AutoRedeemAttempt::Finalized { expires_at: exp },
                        );
                    }
                    providers::sync_account(&state.http, &mut target).await;
                    let _ = state
                        .store
                        .merge_sync_result_guarded(&target, pre_redeem_creds.as_ref(), true)
                        .await;
                    redeemed_any = true;
                    synced_any = true;

                    if notify_on {
                        notifier::enqueue_notification(
                            &format!(
                                "🎟️ 리셋권 만료 직전 자동 사용 · {}",
                                target.provider.display_name()
                            ),
                            &format!(
                                "{} — {} 만료 약 {}분 전 자동 적용 완료! ({} → 초기화됨)",
                                target.label, credit.label, mins_left_display, usage_before
                            ),
                            "open_dashboard",
                        );
                    }
                    // At most 1 automatic redemption per account per pass so co-expiring tickets
                    // don't immediately fire back-to-back on freshly-cleared 0% usage.
                    break;
                }
                Err(err) => {
                    state
                        .store
                        .persist_rotated_credentials(
                            &acc_id,
                            pre_redeem_creds.as_ref(),
                            target.credentials.as_ref(),
                        )
                        .await;
                    let permanent = is_permanent_auto_redeem_error(&err);
                    let (finalized_now, attempts) = {
                        let mut states = state.auto_redeem_state.lock().await;
                        let prev = match states.get(&credit_key) {
                            Some(AutoRedeemAttempt::RetryAfter { attempts, .. }) => *attempts,
                            _ => 0,
                        };
                        let next_attempts = prev.saturating_add(1);
                        let retry_at = Utc::now() + chrono::Duration::seconds(30);
                        let can_retry = !permanent
                            && next_attempts < 3
                            && (exp - retry_at).num_seconds() > AUTO_REDEEM_MIN_REMAINING_SECS;
                        if can_retry {
                            states.insert(
                                credit_key,
                                AutoRedeemAttempt::RetryAfter {
                                    retry_after: retry_at,
                                    attempts: next_attempts,
                                    expires_at: exp,
                                },
                            );
                            (false, next_attempts)
                        } else {
                            states.insert(
                                credit_key,
                                AutoRedeemAttempt::Finalized { expires_at: exp },
                            );
                            (true, next_attempts)
                        }
                    };
                    tracing::warn!(
                        "Auto-redeem failed for {} ({}, attempt={}, finalized={}): {}",
                        target.label,
                        credit.label,
                        attempts,
                        finalized_now,
                        err
                    );
                    let already_spent = err.to_ascii_lowercase().contains("already_used")
                        || err.to_ascii_lowercase().contains("no_credit")
                        || err.contains("이미 사용된")
                        || err.contains("이미 만료되었거나 소진");
                    if finalized_now && !already_spent && notify_on {
                        notifier::enqueue_notification(
                            &format!(
                                "⚠️ 리셋권 자동 사용 실패 · {}",
                                target.provider.display_name()
                            ),
                            &format!("{} — {}: {}", target.label, credit.label, err),
                            "open_dashboard",
                        );
                    }
                }
            }
        }
    }

    if synced_any {
        evaluate_notifications_now(state).await;
    }
    if redeemed_any {
        run_auto_start_5h_pass(state).await;
    }
}

async fn patch_auto_redeem_banked(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AutoRedeemBankedSettings>,
) -> impl IntoResponse {
    match state.store.update_auto_redeem_banked(req).await {
        Ok(saved) => {
            if saved.enabled {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    run_auto_redeem_banked_pass(&st).await;
                });
            }
            (StatusCode::OK, Json(saved)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

const CLAUDE_ACCOUNT_NOT_FOUND: &str = "Claude 계정을 찾을 수 없습니다";
const ANTIGRAVITY_ACCOUNT_NOT_FOUND: &str = "Antigravity 계정을 찾을 수 없습니다";

async fn activate_claude_internal(
    state: &Arc<AppState>,
    target_id: &str,
) -> Result<(String, bool, Option<String>), String> {
    let _switch_guard = state.claude_switch_lock.lock().await;
    switch_claude_account(&state.store, &state.http, &state.account_locks, target_id).await
}

fn merge_live_credentials(account: &mut AccountRecord, live: AccountCredentials) {
    let Some(saved) = account.credentials.as_mut() else {
        account.credentials = Some(live);
        return;
    };
    // Background sync can have a newer refresh-token pair than the native client.
    let keep_saved = match (live.expires_at, saved.expires_at) {
        (Some(local), Some(vault)) => local < vault,
        (None, Some(_)) => account.provider == ProviderKind::Antigravity,
        _ => false,
    };
    if keep_saved {
        return;
    }
    if let Some(token) = live.access_token.filter(|s| !s.trim().is_empty()) {
        saved.access_token = Some(token);
    }
    if let Some(token) = live.refresh_token.filter(|s| !s.trim().is_empty()) {
        saved.refresh_token = Some(token);
    }
    if let Some(org) = live.external_account_id.filter(|s| !s.trim().is_empty()) {
        saved.external_account_id = Some(org);
    }
    saved.expires_at = live.expires_at.or(saved.expires_at);
}

fn is_auth_error(error: &str) -> bool {
    if is_rate_limit_error(error) {
        return false;
    }
    let lower = error.to_ascii_lowercase();
    if [
        "시간이 초과",
        "연결할 수 없습니다",
        "timed out",
        "timeout",
        "connection refused",
        "dns error",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return false;
    }
    ["401", "403", "토큰", "refresh", "unauthorized"]
        .iter()
        .any(|s| lower.contains(s))
}

fn validate_switch_target(target: &AccountRecord, provider: ProviderKind) -> Result<(), String> {
    if target.provider != provider || !target.enabled || target.credentials.is_none() {
        return Err(format!("전환 가능한 {} 계정이 아닙니다", provider.display_name()));
    }
    Ok(())
}

fn outgoing_local_account(
    accounts: &[AccountRecord],
    provider: ProviderKind,
    email: Option<&str>,
    live: AccountCredentials,
) -> AccountRecord {
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    let base = match email {
        Some(email) => {
            let suffix = email.to_ascii_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "-");
            format!("{}-local-{suffix}", provider.as_str())
        }
        None if provider == ProviderKind::Antigravity => "antigravity-keychain-default".into(),
        None => format!("{}-local-default", provider.as_str()),
    };
    // Distinct emails can sanitize to the same ID. A default ID can also belong to a legacy login.
    let mut id = base.clone();
    for n in 2.. {
        if accounts.iter().all(|a| a.id != id) {
            break;
        }
        id = format!("{base}-{n}");
    }
    AccountRecord {
        id,
        provider,
        source: AccountSource::LocalAuto,
        label: email.map(str::to_owned).unwrap_or_else(|| format!("{} 로컬 계정", provider.display_name())),
        email: email.map(str::to_owned),
        plan: None,
        native_app_note: None,
        preferred_browser: None,
        task_tags: provider.default_task_tags(),
        billing: BillingInfo::default(),
        manual_banked_resets: vec![],
        api_banked_resets: vec![],
        windows: vec![],
        extra_credits_balance: None,
        profile_stats: None,
        last_synced_at: None,
        last_error: None,
        enabled: true,
        credentials: Some(live),
        claimed_perks: vec![],
    }
}

async fn preserve_outgoing_login(
    store: &Store,
    locks: &AccountLocks,
    provider: ProviderKind,
    email: Option<&str>,
    live: AccountCredentials,
    resolve_owner: impl Fn(&[AccountRecord]) -> Result<Option<String>, String>,
) -> Result<String, String> {
    let accounts = store.snapshot().await.accounts;
    let changed = format!("기존 {} 계정이 변경되었습니다. 다시 시도하세요", provider.display_name());
    if let Some(id) = resolve_owner(&accounts)? {
        let lock = locks.lock_for_account(&id).await;
        let _guard = lock.lock().await;
        if resolve_owner(&store.snapshot().await.accounts)?.as_ref() != Some(&id) {
            return Err(changed);
        }
        store.update_account(&id, |acc| merge_live_credentials(acc, live)).await?.ok_or(changed)?;
        return Ok(id);
    }

    let account = outgoing_local_account(&accounts, provider, email, live);
    let lock = locks.lock_for_account(&account.id).await;
    let _guard = lock.lock().await;
    let current = store.snapshot().await.accounts;
    if current.iter().any(|a| a.id == account.id) || resolve_owner(&current)?.is_some() {
        return Err(changed);
    }
    Ok(store.upsert_account(account).await?.id)
}

async fn switch_claude_account(
    store: &Store,
    http: &Client,
    locks: &AccountLocks,
    target_id: &str,
) -> Result<(String, bool, Option<String>), String> {
    let snapshot = store.snapshot().await;
    let target = snapshot
        .accounts
        .iter()
        .find(|acc| acc.id == target_id)
        .ok_or(CLAUDE_ACCOUNT_NOT_FOUND)?;
    validate_switch_target(target, ProviderKind::Claude)?;
    let (active, live_local) = providers::claude::read_local_auth_snapshot_checked().await?;
    let mut outgoing_id = advisor::resolve_active_claude_account_id(&snapshot.accounts, &active);
    if active != providers::claude::read_active_local_full_identity() {
        return Err("로컬 Claude 계정이 변경되었습니다. 다시 시도하세요".into());
    }
    if let Some((live, email)) = live_local {
        let observed = providers::claude::ActiveLocalIdentity {
            org_uuid: live.external_account_id.clone().or_else(|| active.org_uuid.clone()),
            email: email.or_else(|| active.email.clone()),
            account_uuid: active.account_uuid.clone(),
        };
        let resolve_owner = |accounts: &[AccountRecord]| {
            let owner = advisor::resolve_active_claude_account_id(accounts, &observed);
            if outgoing_id.is_some() && owner != outgoing_id {
                return Err("로컬 Claude 자격 증명의 소유자를 확인할 수 없습니다".into());
            }
            Ok(owner)
        };
        outgoing_id = Some(preserve_outgoing_login(
            store, locks, ProviderKind::Claude, observed.email.as_deref(), live, resolve_owner,
        ).await?);
    }

    let lock = locks.lock_for_account(target_id).await;
    let target_guard = lock.lock().await;
    let merged = sync_switch_target(
        store, http, target_id, ProviderKind::Claude, CLAUDE_ACCOUNT_NOT_FOUND,
    )
    .await?;
    let profile = if merged.last_error.as_deref().is_some_and(is_rate_limit_error) {
        None
    } else {
        providers::claude::fetch_profile_for_account(http, &merged).await
    };
    if active != providers::claude::read_active_local_full_identity() {
        return Err("로컬 Claude 계정이 변경되었습니다. 다시 시도하세요".into());
    }
    let (note, previous_creds) =
        providers::claude::activate_local_account_with_previous(&merged, profile.as_ref()).await?;
    drop(target_guard);
    match (outgoing_id, previous_creds) {
        (Some(id), Some(previous)) if id != target_id => {
            let lock = locks.lock_for_account(&id).await;
            let _guard = lock.lock().await;
            store.update_account(&id, |acc| merge_live_credentials(acc, previous))
                .await?
                .ok_or("기존 Claude 계정을 저장할 수 없습니다")?;
        }
        (None, Some(previous)) => {
            // The CLI established a login between the checked read and activation.
            preserve_outgoing_login(
                store, locks, ProviderKind::Claude, active.email.as_deref(), previous, |_| Ok(None),
            ).await?;
        }
        _ => {}
    }
    Ok((merged.label, false, note))
}

async fn activate_antigravity_internal(
    state: &Arc<AppState>,
    target_id: &str,
) -> Result<(String, bool, Option<String>), String> {
    let _switch_guard = state.antigravity_switch_lock.lock().await;
    switch_antigravity_account(&state.store, &state.http, &state.account_locks, target_id).await
}

async fn switch_antigravity_account(
    store: &Store,
    http: &Client,
    locks: &AccountLocks,
    target_id: &str,
) -> Result<(String, bool, Option<String>), String> {
    let target = store
        .account_by_id(target_id)
        .await
        .ok_or(ANTIGRAVITY_ACCOUNT_NOT_FOUND)?;
    validate_switch_target(&target, ProviderKind::Antigravity)?;

    if let Some((live, email)) = providers::antigravity::read_local_auth_credentials_checked().await? {
        preserve_outgoing_login(store, locks, ProviderKind::Antigravity, email.as_deref(), live,
            |accounts| outgoing_antigravity_owner(accounts, email.as_deref()),
        ).await?;
    }

    let lock = locks.lock_for_account(target_id).await;
    let _guard = lock.lock().await;
    let merged = sync_switch_target(
        store, http, target_id, ProviderKind::Antigravity, ANTIGRAVITY_ACCOUNT_NOT_FOUND,
    )
    .await?;
    let note = providers::antigravity::activate_local_account(&merged).await?;
    Ok((merged.label, false, note))
}

fn outgoing_antigravity_owner(accounts: &[AccountRecord], email: Option<&str>) -> Result<Option<String>, String> {
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    // A disabled saved login still owns its refresh token.
    let mut saved = accounts.iter().filter(|a| {
        a.provider == ProviderKind::Antigravity && a.credentials.is_some()
            && a.email.as_deref().zip(email).is_some_and(|(a, b)| a.trim().eq_ignore_ascii_case(b))
    });
    if let Some(owner) = saved.next() {
        if saved.next().is_some() {
            return Err("기존 Antigravity 자격 증명의 소유자를 확인할 수 없습니다".into());
        }
        return Ok(Some(owner.id.clone()));
    }
    Ok(advisor::resolve_active_antigravity_account_id(accounts, email))
}

// The caller holds the target account lock through sync, guarded merge and native activation.
async fn sync_switch_target(
    store: &Store,
    http: &Client,
    target_id: &str,
    provider: ProviderKind,
    not_found: &str,
) -> Result<AccountRecord, String> {
    let mut target = store.account_by_id(target_id).await.ok_or(not_found)?;
    validate_switch_target(&target, provider)?;
    let previous = target.credentials.clone();
    providers::sync_account(http, &mut target).await;
    let merged = store
        .merge_sync_result_guarded(&target, previous.as_ref(), true)
        .await?
        .ok_or(not_found)?;
    validate_switch_target(&merged, provider)?;
    let name = provider.display_name();
    if merged.credentials != target.credentials {
        return Err(format!("{name} 계정이 변경되었습니다. 다시 시도하세요"));
    }
    if let Some(error) = merged.last_error.as_deref().filter(|e| is_auth_error(e)) {
        return Err(format!("대상 {name} 계정 인증에 실패했습니다 ({error})"));
    }
    Ok(merged)
}

/// Shared internal helper for switching `~/.codex/auth.json` + restarting the Codex local daemon.
/// Reused by UI 1-click button, automatic 0% failover, and Telegram `/switch`.
async fn activate_codex_internal(
    state: &Arc<AppState>,
    target_id: &str,
) -> Result<(String, bool, Option<String>), String> {
    let _switch_guard = state.codex_switch_lock.lock().await;

    // 1. Always preserve the currently active local account's latest rotated refresh/id/access tokens
    //    before overwriting ~/.codex/auth.json so switching back later never loses rotated refresh tokens!
    let snapshot = state.store.snapshot().await;
    if let Some(live_creds) = providers::codex::read_local_auth_credentials() {
        if let Some(live_aid) = live_creds.external_account_id.as_deref() {
            if let Some(cur_acc) = snapshot.accounts.iter().find(|a| {
                a.provider == ProviderKind::Codex
                    && a.credentials
                        .as_ref()
                        .and_then(|c| c.external_account_id.as_deref())
                        == Some(live_aid)
            }) {
                let live_at = live_creds.access_token.clone();
                let live_rt = live_creds.refresh_token.clone();
                let live_it = live_creds.id_token.clone();
                let _ = state
                    .store
                    .update_account(&cur_acc.id, |acc| {
                        let mut merged = acc.credentials.clone().unwrap_or_else(|| live_creds.clone());
                        if let Some(rt) = live_rt.filter(|s| !s.is_empty()) {
                            merged.refresh_token = Some(rt);
                        }
                        if let Some(it) = live_it.filter(|s| !s.is_empty()) {
                            merged.id_token = Some(it);
                        }
                        if let Some(at) = live_at.filter(|s| !s.is_empty()) {
                            merged.access_token = Some(at);
                        }
                        acc.credentials = Some(merged);
                    })
                    .await;
            }
        }
    }

    let snapshot = state.store.snapshot().await;
    let mut target = snapshot
        .accounts
        .into_iter()
        .find(|a| a.id == target_id && a.provider == ProviderKind::Codex)
        .ok_or_else(|| "Codex 계정을 찾을 수 없습니다".to_owned())?;

    let has_refresh = target
        .credentials
        .as_ref()
        .and_then(|c| c.refresh_token.as_deref())
        .is_some_and(|s| !s.is_empty());
    if target.source == AccountSource::OAuth || has_refresh {
        if let Some(synced) = sync_account_serialized(state, &target.id).await {
            target = synced;
        }
        // Abort activation if token refresh/auth failed so we never write a revoked token to ~/.codex/auth.json
        if let Some(ref err) = target.last_error {
            if is_auth_error(err) {
                return Err(format!("대상 Codex 계정 인증이 만료되어 전환을 중단했습니다 ({err})"));
            }
        }
    }

    providers::codex::activate_local_account(&target)?;
    state.harness.reset_codex_runtime().await;
    let (daemon_restarted, daemon_note) = match providers::codex::restart_local_daemon().await {
        Ok(restarted) => (restarted, None),
        Err(e) => (false, Some(e)),
    };
    Ok((target.label, daemon_restarted, daemon_note))
}

/// Automatically fails over `~/.codex/auth.json` + restarts Codex local daemon when the currently
/// active local Codex account hits <= 1% remaining quota and another Codex account has > 5% left.
async fn run_codex_auto_failover(state: &Arc<AppState>) {
    let persisted = state.store.snapshot().await;
    if !persisted.auto_failover_codex {
        return;
    }
    let Some(active_aid) = providers::codex::read_active_local_account_id() else {
        return;
    };

    // Guard against flapping: 30-minute cooldown between automatic failovers
    let now = Utc::now();
    {
        let guard = state.last_codex_failover.lock().await;
        if let Some(last) = *guard {
            if (now - last).num_minutes() < 30 {
                return;
            }
        }
    }

    let dash = build_dashboard_full(state, "ko").await;
    let active_acc = dash
        .accounts
        .iter()
        .find(|a| a.provider == ProviderKind::Codex && a.is_active_local);
    let Some(cur) = active_acc else {
        return;
    };

    // Check if the active Codex account has hit <= 1% on its PRIMARY weekly or 5h window
    // (explicitly exclude Codex Spark sub-caps so exhausting Spark never triggers false failover!)
    let cur_depleted = cur.windows.iter().any(|w| {
        let low = w.label.to_ascii_lowercase();
        if low.contains("spark") {
            return false;
        }
        let is_main = w.window_seconds.is_some_and(|s| s >= 86_400)
            || w.window_seconds == Some(18_000)
            || low.contains("weekly")
            || low.contains("5h");
        is_main && w.remaining_percent.is_some_and(|r| r <= 1.0)
    });
    if !cur_depleted {
        return;
    }

    // Pick the highest-priority backup Codex account with credentials & > 5% remaining
    let best_backup = dash
        .accounts
        .iter()
        .filter(|a| {
            a.enabled
                && a.provider == ProviderKind::Codex
                && a.id != cur.id
                && a.has_credentials
                && !a.is_active_local
        })
        .filter(|a| {
            let ext_diff = persisted
                .accounts
                .iter()
                .find(|raw| raw.id == a.id)
                .and_then(|raw| raw.credentials.as_ref())
                .and_then(|c| c.external_account_id.as_deref())
                .is_some_and(|ext| ext != active_aid);
            let has_quota = a
                .windows
                .iter()
                .filter(|w| !w.label.to_ascii_lowercase().contains("spark"))
                .all(|w| w.remaining_percent.is_none_or(|r| r > 5.0))
                && a.windows
                    .iter()
                    .any(|w| w.remaining_percent.is_some_and(|r| r > 5.0));
            ext_diff && has_quota
        })
        .max_by(|a, b| {
            a.burn_score
                .partial_cmp(&b.burn_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

    let Some(backup) = best_backup else {
        return;
    };
    let backup_rem = backup
        .windows
        .iter()
        .find(|w| w.window_seconds.is_some_and(|s| s >= 86_400))
        .or_else(|| backup.windows.first())
        .and_then(|w| w.remaining_percent)
        .map(|r| format!("{:.0}% 남음", r))
        .unwrap_or_else(|| "여유 있음".into());

    tracing::info!(
        "Codex auto-failover triggered: {} (0%) -> {} ({})",
        cur.label,
        backup.label,
        backup_rem
    );

    if let Ok((activated_label, daemon_restarted, _)) = activate_codex_internal(state, &backup.id).await {
        *state.last_codex_failover.lock().await = Some(now);
        if persisted.notifications.enabled {
            let daemon_str = if daemon_restarted {
                " · 로컬 Codex 서버 재시작 완료"
            } else {
                ""
            };
            notifier::enqueue_notification(
                "⚡ Codex 0% 자동 페일오버 완료",
                &format!(
                    "{} 한도 소진 → {} ({})로 자동 전환했습니다{daemon_str}",
                    cur.label, activated_label, backup_rem
                ),
                "open_dashboard",
            );
        }
    }
}

/// Watches locally running interactive AI coding sessions (Claude / Codex / Antigravity) every 15s
/// with ZERO API calls. Skips headless swarm workers (`codex exec`, `claude -p`), nested subagents,
/// and brief turns (<30s), prevents false completions on swarm list eviction or scan errors,
/// deduplicates per `(session_key, updated_at)` + 5m cooldown, and coalesces bursts over 30s.
async fn run_session_done_watcher(state: Arc<AppState>) {
    tokio::time::sleep(std::time::Duration::from_secs(12)).await;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // session_key -> (summary, active_ticks_seen, consecutive_idle_ticks, missing_since)
    let mut tracked_active: HashMap<String, (sessions::SessionSummary, u16, u8, Option<DateTime<Utc>>)> =
        HashMap::new();
    // session_key -> (last_notified_at, last_notified_session_updated_at)
    let mut last_notified: HashMap<String, (DateTime<Utc>, DateTime<Utc>)> = HashMap::new();
    // Pending cross-session burst coalescing buffer (flushed after 30s so adjacent completions become 1 banner!)
    let mut pending_batch: Vec<(String, sessions::SessionSummary)> = Vec::new();
    let mut pending_deadline: Option<std::time::Instant> = None;
    let mut initialized = false;

    loop {
        ticker.tick().await;
        if !state.store.session_done_enabled().await {
            tracked_active.clear();
            pending_batch.clear();
            pending_deadline = None;
            initialized = false;
            continue;
        }

        if last_notified.len() > 128 {
            let now_prune = Utc::now();
            last_notified.retain(|_, (ts, _)| (now_prune - *ts).num_minutes() < 120);
        }

        let Ok(list) = tokio::task::spawn_blocking(|| sessions::list_unified_sessions(40)).await else {
            // Never treat a JoinError/panic as "all sessions finished"
            continue;
        };

        let mut all_present: HashMap<String, sessions::SessionSummary> = HashMap::new();
        let mut now_active: HashMap<String, sessions::SessionSummary> = HashMap::new();
        for s in list {
            let key = format!("{:?}:{}", s.provider, s.id);
            if s.status == "active" && !s.is_background_worker {
                now_active.insert(key.clone(), s.clone());
            }
            all_present.insert(key, s);
        }

        if !initialized {
            for (k, s) in now_active {
                tracked_active.insert(k, (s, 1, 0, None));
            }
            initialized = true;
            continue;
        }

        // Update still-active interactive sessions and cancel any pending alert if a session resumed!
        for (k, s) in &now_active {
            pending_batch.retain(|(pk, _)| pk != k);
            tracked_active
                .entry(k.clone())
                .and_modify(|(prev, active_ticks, misses, missing_since)| {
                    *prev = s.clone();
                    *active_ticks = active_ticks.saturating_add(1);
                    *misses = 0;
                    *missing_since = None;
                })
                .or_insert_with(|| (s.clone(), 1, 0, None));
        }

        // Detect interactive sessions that worked >= 60s (4+ active ticks) and then reached an
        // explicitly verified `turn_completed == true` state for 60s (4 ticks). Never notify on
        // timeouts, aborts, recurring crons, pending subagents/tasks, or worker reclassification!
        let now = Utc::now();
        let mut remove_keys: Vec<String> = Vec::new();

        for (k, (summary, active_ticks, misses, missing_since)) in tracked_active.iter_mut() {
            if now_active.contains_key(k) {
                *misses = 0;
                *missing_since = None;
                continue;
            }
            match all_present.get(k) {
                Some(present) if present.is_background_worker => {
                    // Reclassified as background worker -> silently stop tracking without firing
                    remove_keys.push(k.clone());
                }
                Some(present) => {
                    // Visibly present and currently non-active
                    *summary = present.clone();
                    *missing_since = None;
                    *misses = misses.saturating_add(1);
                    if !present.turn_completed {
                        // Stopped being live due to a stale timeout, error/abort, recurring cron
                        // wakeup, or unclosed background work -> NEVER fire a false "✅ 작업 완료"!
                        if *misses >= 4 {
                            remove_keys.push(k.clone());
                        }
                        continue;
                    }
                    if *misses >= 4 {
                        remove_keys.push(k.clone());
                        let same_turn_already_sent = last_notified.get(k).is_some_and(|(sent_at, sent_upd)| {
                            *sent_upd == summary.updated_at || (now - *sent_at).num_seconds() < 600
                        });
                        let already_queued = pending_batch.iter().any(|(pk, _)| pk == k);
                        if *active_ticks >= 4 && !same_turn_already_sent && !already_queued {
                            let provider = chat_api::map_provider(summary.provider);
                            if !state.harness.has_native_session(
                                provider,
                                &summary.id,
                                summary.resume_id.as_deref(),
                            ) {
                                state.harness.mobile_alerts().publish(
                                    chat_protocol::MobileAlertCategory::SessionDone,
                                    Some(provider),
                                    "작업 완료",
                                    "데스크톱 세션의 응답이 완료되었습니다.",
                                    chat_protocol::MobileAlertTarget::Inbox,
                                );
                            }
                            if pending_batch.is_empty() {
                                pending_deadline = Some(
                                    std::time::Instant::now() + std::time::Duration::from_secs(30),
                                );
                            }
                            pending_batch.push((k.clone(), summary.clone()));
                        }
                    }
                }
                None => {
                    // Absent from ranked list (e.g. swarm burst): preserve arm, never false-fire!
                    let first_missing = *missing_since.get_or_insert(now);
                    if (now - first_missing).num_minutes() >= 10 {
                        remove_keys.push(k.clone());
                    }
                }
            }
        }
        for k in remove_keys {
            tracked_active.remove(&k);
        }

        if pending_batch.is_empty() {
            pending_deadline = None;
            continue;
        }

        // Flush coalesced batch once 30s window elapses
        if pending_deadline.is_some_and(|dl| std::time::Instant::now() >= dl) {
            let ready: Vec<sessions::SessionSummary> = pending_batch
                .drain(..)
                .filter(|(k, _)| !now_active.contains_key(k))
                .map(|(k, s)| {
                    last_notified.insert(k, (now, s.updated_at));
                    s
                })
                .collect();
            pending_deadline = None;

            // Deliver per-session deep-link banners for up to 3 concurrent foreground sessions so
            // clicking any "✅ 작업 완료" banner ALWAYS opens that exact chat in Codex/Claude/Antigravity
            // instead of hijacking the click into nocap's dashboard!
            if ready.len() <= 3 {
                for s in &ready {
                    let proj = s
                        .project
                        .as_deref()
                        .filter(|p| !p.is_empty())
                        .unwrap_or(&s.provider_name);
                    let short_title: String = s.title.chars().take(60).collect();
                    let click_hint = match s.provider {
                        ProviderKind::Codex => "클릭하면 Codex 해당 대화창으로 바로 이동합니다.",
                        ProviderKind::Claude => "클릭하면 Claude 해당 대화창으로 바로 이동합니다.",
                        ProviderKind::Antigravity => "클릭하면 Antigravity 앱으로 바로 이동합니다.",
                    };
                    let (bundle_id, deep_link_url) = sessions::resolve_notification_launch_info(
                        s.provider,
                        &s.id,
                        s.resume_id.as_deref(),
                        s.cwd.as_deref(),
                    );
                    notifier::enqueue_session_notification(
                        &format!("✅ {} 작업 완료 · {}", s.provider_name, proj),
                        &format!("\"{}\" 응답 완료 — {}", short_title, click_hint),
                        notifier::NotificationSessionTarget {
                            provider: s.provider,
                            session_id: s.id.clone(),
                            resume_id: s.resume_id.clone(),
                            cwd: s.cwd.clone(),
                            bundle_id: Some(bundle_id),
                            deep_link_url,
                            claude_profile_dir: sessions::resolve_notification_claude_profile(
                                s.provider,
                                &s.id,
                                s.resume_id.as_deref(),
                            ),
                        },
                    );
                }
            } else {
                let names: Vec<String> = ready
                    .iter()
                    .take(3)
                    .map(|s| {
                        let proj = s.project.as_deref().unwrap_or(&s.provider_name);
                        format!("{} ({})", s.provider_name, proj)
                    })
                    .collect();
                notifier::enqueue_notification(
                    &format!("✅ 에이전트 작업 {}건 완료", ready.len()),
                    &format!("{} — 클릭해서 Sessions 탭에서 확인하세요.", names.join(", ")),
                    "open_sessions",
                );
            }
        }
    }
}

async fn run_telegram_bot_loop(state: Arc<AppState>) {
    let mut offset: i64 = 0;
    let mut last_token: Option<String> = None;
    let mut drained_initial = false;

    loop {
        let cfg = state.store.telegram_settings().await;
        let is_pairing = *state.telegram_pairing.lock().await;
        let token = cfg
            .bot_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let Some(token) = token else {
            last_token = None;
            offset = 0;
            drained_initial = false;
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            continue;
        };
        if !cfg.enabled && !is_pairing {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            continue;
        }

        // Reset polling offset whenever the user replaces their bot token
        if last_token.as_deref() != Some(token.as_str()) {
            last_token = Some(token.clone());
            offset = 0;
            drained_initial = false;
        }

        // On cold boot of an already-paired bot, drain stale historical updates so old
        // /switch or /start5h commands from yesterday are never replayed on restart!
        if !drained_initial && cfg.chat_id.is_some() && !is_pairing {
            drained_initial = true;
            if let Ok(stale) = telegram::get_updates(&state.http, &token, -1, 0).await {
                if let Some(last_uid) = stale
                    .last()
                    .and_then(|u| u.get("update_id"))
                    .and_then(serde_json::Value::as_i64)
                {
                    offset = last_uid + 1;
                }
            }
        }

        let poll_timeout = if cfg.chat_id.is_none() || is_pairing { 5 } else { 25 };
        match telegram::get_updates(&state.http, &token, offset, poll_timeout).await {
            Ok(updates) => {
                *state.telegram_last_error.write().await = None;
                for upd in updates {
                    if let Some(uid) = upd.get("update_id").and_then(serde_json::Value::as_i64) {
                        offset = offset.max(uid + 1);
                    }
                    // Spawn update handling concurrently so slow /refresh or /start5h never stalls polling!
                    let st = Arc::clone(&state);
                    let tok = token.clone();
                    tokio::spawn(async move {
                        handle_telegram_update(&st, &tok, &upd).await;
                    });
                }
            }
            Err(err) => {
                *state.telegram_last_error.write().await = Some(err);
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        }
    }
}

fn unique_switch_match<T>(mut matches: impl Iterator<Item = T>) -> Result<T, &'static str> {
    let first = matches.next().ok_or("전환할 계정을 찾을 수 없습니다")?;
    if matches.next().is_some() {
        return Err("여러 계정이 일치합니다. 전체 계정 ID를 사용하세요");
    }
    Ok(first)
}

fn telegram_switch_callback(id: &str) -> String {
    if "cb:sw:".len() + id.len() <= 64 {
        format!("cb:sw:{id}")
    } else {
        // A truncated ID must never select a different account whose full ID equals the prefix.
        let end = id.floor_char_boundary(64 - "cb:swp:".len());
        format!("cb:swp:{}", &id[..end])
    }
}

fn resolve_telegram_switch<'a>(
    accounts: &'a [AccountRecord],
    key: &str,
    prefix_only: bool,
) -> Result<&'a AccountRecord, &'static str> {
    if !prefix_only && let Some(exact) = accounts.iter().find(|a| a.id == key) {
        return (exact.enabled && exact.credentials.is_some())
            .then_some(exact)
            .ok_or("전환할 수 없는 계정입니다");
    }
    unique_switch_match(
        accounts.iter().filter(|a| {
            a.enabled && a.credentials.is_some() && !key.is_empty() && a.id.starts_with(key)
        }),
    )
}

async fn handle_telegram_update(state: &Arc<AppState>, token: &str, upd: &serde_json::Value) {
    let mut cfg = state.store.snapshot().await.telegram;

    // Handle inline keyboard button press
    if let Some(cb) = upd.get("callback_query") {
        let cb_id = cb.get("id").and_then(serde_json::Value::as_str).unwrap_or("");
        let data = cb.get("data").and_then(serde_json::Value::as_str).unwrap_or("");
        let chat_id = cb
            .pointer("/message/chat/id")
            .and_then(serde_json::Value::as_i64);
        let Some(chat_id) = chat_id else { return };
        if cfg.chat_id != Some(chat_id) || !cfg.allow_remote_commands {
            return;
        }
        telegram::answer_callback_query(&state.http, token, cb_id, "실행 중...").await;
        let switch_key = data.strip_prefix("cb:sw:")
            .or_else(|| data.strip_prefix("cb:switch:"))
            .map(|key| (key, false))
            .or_else(|| data.strip_prefix("cb:swp:").map(|key| (key, true)));
        if let Some((target_key, prefix_only)) = switch_key {
            let snap = state.store.snapshot().await;
            let result = match resolve_telegram_switch(&snap.accounts, target_key, prefix_only) {
                Ok(acc) => {
                    let result = match acc.provider {
                        ProviderKind::Codex => activate_codex_internal(state, &acc.id).await,
                        ProviderKind::Claude => activate_claude_internal(state, &acc.id).await,
                        ProviderKind::Antigravity => activate_antigravity_internal(state, &acc.id).await,
                    };
                    result.map(|switched| (acc.provider.display_name(), switched))
                }
                Err(e) => Err(e.into()),
            };
            match result {
                Ok((provider, (label, restarted, note))) => {
                    let d_note = if restarted { " · 백그라운드 서버 재시작 완료" } else { "" };
                    let mut msg = format!(
                        "⚡ <b>{provider} 계정 전환 완료</b>\n대상: <code>{}</code>{}",
                        telegram::escape_html(&label),
                        d_note
                    );
                    if let Some(note) = note {
                        msg.push('\n');
                        msg.push_str(&telegram::escape_html(&note));
                    }
                    if let Err(e) = telegram::send_message(
                        &state.http,
                        token,
                        chat_id,
                        &msg,
                        Some(telegram::quick_actions_keyboard()),
                    )
                    .await
                    {
                        *state.telegram_last_error.write().await = Some(e);
                    }
                }
                Err(e) => {
                    let _ = telegram::send_message(
                        &state.http,
                        token,
                        chat_id,
                        &format!("❌ 전환 실패: {}", telegram::escape_html(&e)),
                        None,
                    )
                    .await;
                }
            }
            return;
        }
        let mapped_cmd = match data {
            "cb:cook" => "/cook",
            "cb:start5h" => "/start5h",
            "cb:switch_menu" => "/switch",
            "cb:sessions" => "/sessions",
            _ => "/help",
        };
        handle_telegram_command(state, token, chat_id, mapped_cmd).await;
        return;
    }

    // Handle incoming text message
    let Some(msg) = upd.get("message") else { return };
    let Some(chat_id) = msg.pointer("/chat/id").and_then(serde_json::Value::as_i64) else {
        return;
    };
    let chat_type = msg
        .pointer("/chat/type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("private");
    let text = msg
        .get("text")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();

    // Secure 1-click Auto-Pairing: requires a private chat AND a matching per-session random nonce
    // (`/start <nonce>`) within its 10-minute TTL so no stranger can hijack the bot!
    let is_pairing = *state.telegram_pairing.lock().await;
    if cfg.chat_id.is_none() || is_pairing {
        if chat_type != "private" {
            return;
        }
        let Some(expected_nonce) = state.current_pairing_nonce().await else {
            return;
        };
        let mut parts = text.split_whitespace();
        let first_word = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("");
        let is_start = first_word == "/start" || first_word.starts_with("/start@");
        if !is_start || arg != expected_nonce {
            return;
        }

        let username = msg
            .pointer("/from/username")
            .and_then(serde_json::Value::as_str)
            .map(|u| format!("@{u}"));
        let first_name = msg
            .pointer("/from/first_name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        cfg.chat_id = Some(chat_id);
        cfg.chat_label = username.or(first_name).or_else(|| Some("Paired Chat".into()));
        cfg.enabled = true;
        let _ = state.store.update_telegram(cfg.clone()).await;
        *state.telegram_pairing.lock().await = false;
        *state.telegram_pairing_nonce.write().await = None;

        let dash = build_dashboard_full(state, "ko").await;
        let summary = mcp::format_cook_order_text(&dash, None, "ko");
        let tz = advisor::local_tz_short();
        let welcome = format!(
            "🎉 <b>nocap 텔레그램 연결 완료!</b>\n이제 글로벌 리셋 예고({tz}), 소진 1순위 변경, 5h 타이머 (5h 한도 계정), 에이전트 작업 완료 알림을 바로 받아보실 수 있습니다.\n\n{}",
            telegram::format_pre_block_safe(&summary, 3500)
        );
        if let Err(e) = telegram::send_message(
            &state.http,
            token,
            chat_id,
            &welcome,
            Some(telegram::quick_actions_keyboard()),
        )
        .await
        {
            *state.telegram_last_error.write().await = Some(e);
        }
        return;
    }

    // Strictly ignore messages from strangers once paired
    if cfg.chat_id != Some(chat_id) || !cfg.allow_remote_commands {
        return;
    }

    handle_telegram_command(state, token, chat_id, text).await;
}

async fn handle_telegram_command(
    state: &Arc<AppState>,
    token: &str,
    chat_id: i64,
    text: &str,
) {
    let mut words = text.split_whitespace();
    let cmd = words.next().unwrap_or("").split('@').next().unwrap_or("");
    match cmd {
        "/perks" => {
            let report = match optional_country(words.next()) {
                Ok(country) => {
                    let dash = build_dashboard_full(state, "ko").await;
                    perks::format_perks_text(&dash.accounts, &dash.resolved_default_country, country, true)
                }
                Err(_) => format!(
                    "지원하지 않는 국가 코드입니다. 예: /perks KR\n지원 코드: {}",
                    perks::SUPPORTED_COUNTRIES.join(", ")
                ),
            };
            for block in telegram::perks_message_blocks(&report) {
                if let Err(error) = telegram::send_message(&state.http, token, chat_id, &block, None).await {
                    *state.telegram_last_error.write().await = Some(error);
                    break;
                }
            }
        }
        "/start" | "/cook" | "/status" => {
            let dash = build_dashboard_full(state, "ko").await;
            let text = if cmd == "/status" {
                mcp::format_full_status_text(&dash, "ko")
            } else {
                mcp::format_cook_order_text(&dash, None, "ko")
            };
            let html = telegram::format_pre_block_safe(&text, 3750);
            if let Err(e) = telegram::send_message(
                &state.http,
                token,
                chat_id,
                &html,
                Some(telegram::quick_actions_keyboard()),
            )
            .await
            {
                *state.telegram_last_error.write().await = Some(e);
            }
        }
        "/refresh" => {
            refresh_all_accounts(state).await;
            let (latest_news, latest_status) = tokio::join!(
                news::fetch_news(&state.http),
                status::fetch_service_statuses(&state.http),
            );
            *state.news.write().await = latest_news;
            *state.service_status.write().await = latest_status;
            evaluate_notifications_now(state).await;
            run_codex_auto_failover(state).await;
            let dash = build_dashboard_full(state, "ko").await;
            let text = mcp::format_cook_order_text(&dash, None, "ko");
            let html = format!(
                "🔄 <b>실시간 새로고침 완료</b>\n{}",
                telegram::format_pre_block_safe(&text, 3650)
            );
            if let Err(e) = telegram::send_message(
                &state.http,
                token,
                chat_id,
                &html,
                Some(telegram::quick_actions_keyboard()),
            )
            .await
            {
                *state.telegram_last_error.write().await = Some(e);
            }
        }
        "/start5h" => {
            let persisted = state.store.snapshot().await;
            let now = Utc::now();
            let mut started: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            for acc in persisted.accounts {
                if !acc.enabled || acc.is_weekly_only() {
                    continue;
                }
                for (wid, wlabel) in startable_5h_windows(&acc, now) {
                    match start_manual_window(state, &acc.id, Some(&wid)).await {
                        Ok((via, label)) => {
                            started.push(format!("• {} ({}) — {}", acc.label, label, via));
                        }
                        Err(error) => {
                            errors.push(format!("• {} ({}): {}", acc.label, wlabel, error.message()));
                        }
                    }
                }
            }
            let reply = if started.is_empty() && errors.is_empty() {
                "⏱️ 현재 멈춰있는 100% 유휴 5h 창이 없습니다 (모든 5h 시계가 이미 돌고 있거나 5h 창이 없는 계정입니다).".to_owned()
            } else {
                let mut out = String::new();
                if !started.is_empty() {
                    out.push_str("⏱️ <b>5시간 타이머 시동 완료</b>\n");
                    out.push_str(&telegram::escape_html(&started.join("\n")));
                }
                if !errors.is_empty() {
                    if !out.is_empty() {
                        out.push_str("\n\n");
                    }
                    out.push_str("⚠️ <b>일부 실패</b>\n");
                    out.push_str(&telegram::escape_html(&errors.join("\n")));
                }
                out
            };
            if let Err(e) = telegram::send_message(
                &state.http,
                token,
                chat_id,
                &reply,
                Some(telegram::quick_actions_keyboard()),
            )
            .await
            {
                *state.telegram_last_error.write().await = Some(e);
            }
        }
        "/switch" => {
            let dash = build_dashboard_full(state, "ko").await;
            let accounts: Vec<&PublicAccount> = dash
                .accounts
                .iter()
                .filter(|a| a.enabled && a.has_credentials)
                .collect();
            if accounts.is_empty() {
                let _ = telegram::send_message(
                    &state.http,
                    token,
                    chat_id,
                    "전환 가능한 Codex · Claude · Antigravity 계정이 없습니다.",
                    None,
                )
                .await;
                return;
            }
            let mut rows: Vec<serde_json::Value> = Vec::new();
            for acc in accounts {
                let rem = advisor::switch_weekly_percent(acc.provider, &acc.windows);
                let badge = match acc.provider {
                    ProviderKind::Codex => "CDX",
                    ProviderKind::Claude => "CLD",
                    ProviderKind::Antigravity => "AGY",
                };
                let mark = if acc.is_active_local { "✅ " } else { "⚡ " };
                rows.push(serde_json::json!([
                    {
                        "text": format!("{mark}{badge} · {} ({rem})", acc.label),
                        "callback_data": telegram_switch_callback(&acc.id)
                    }
                ]));
            }
            if let Err(e) = telegram::send_message(
                &state.http,
                token,
                chat_id,
                "⚡ <b>전환할 Codex · Claude · Antigravity 계정을 선택하세요</b>",
                Some(serde_json::json!({ "inline_keyboard": rows })),
            )
            .await
            {
                *state.telegram_last_error.write().await = Some(e);
            }
        }
        "/sessions" => {
            let list = tokio::task::spawn_blocking(|| {
                sessions::list_unified_sessions_with_options(20, false)
            })
            .await
            .unwrap_or_default();
            let active: Vec<_> = list.iter().filter(|s| s.status == "active").collect();
            let recent: Vec<_> = list.iter().filter(|s| s.status == "recent").take(5).collect();
            let mut out = String::from("💻 <b>AI 코딩 세션 현황</b>\n");
            if active.is_empty() {
                out.push_str("\n🟢 실행 중(Active): 없음\n");
            } else {
                out.push_str(&format!("\n🟢 <b>실행 중 ({})</b>\n", active.len()));
                for s in active {
                    let proj = s.project.as_deref().unwrap_or(&s.provider_name);
                    let title: String = s.title.chars().take(42).collect();
                    out.push_str(&format!(
                        "• [{}] {} — {}\n",
                        telegram::escape_html(&s.provider_name),
                        telegram::escape_html(proj),
                        telegram::escape_html(&title)
                    ));
                }
            }
            if !recent.is_empty() {
                out.push_str("\n🕒 <b>최근 세션</b>\n");
                for s in recent {
                    let proj = s.project.as_deref().unwrap_or(&s.provider_name);
                    let title: String = s.title.chars().take(42).collect();
                    out.push_str(&format!(
                        "• [{}] {} — {}\n",
                        telegram::escape_html(&s.provider_name),
                        telegram::escape_html(proj),
                        telegram::escape_html(&title)
                    ));
                }
            }
            let _ = telegram::send_message(
                &state.http,
                token,
                chat_id,
                &out,
                Some(telegram::quick_actions_keyboard()),
            )
            .await;
        }
        _ => {
            let help = "📖 <b>nocap 텔레그램 원격 명령어</b>\n\
/cook — 🔥 지금 먼저 태울 1순위 & 잔여량\n\
/status — 📊 전체 계정 상세 현황\n\
/perks [CODE] — 구독별 Usage 외 혜택 및 국가별 지원 조회\n\
/start5h — ⏱️ 유휴 5시간 타이머 시동 (5h 한도 계정)\n\
/switch — ⚡ Codex · Claude · Antigravity 계정 원격 전환\n\
/sessions — 💻 실행 중/최근 코딩 세션\n\
/refresh — 🔄 전체 쿼터·리셋 뉴스 강제 새로고침";
            let _ = telegram::send_message(
                &state.http,
                token,
                chat_id,
                help,
                Some(telegram::quick_actions_keyboard()),
            )
            .await;
        }
    }
}

async fn get_telegram_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.store.snapshot().await.telegram;
    let pairing = *state.telegram_pairing.lock().await;
    let nonce = state.current_pairing_nonce().await;
    let last_err = state.telegram_last_error.read().await.clone();
    Json(telegram::build_public_status(
        &cfg,
        pairing,
        nonce.as_deref(),
        last_err,
    ))
}

#[derive(Deserialize)]
struct TelegramPairReq {
    bot_token: String,
    #[serde(default)]
    chat_id: Option<i64>,
}

async fn post_telegram_pair(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TelegramPairReq>,
) -> impl IntoResponse {
    let token = req.bot_token.trim().to_owned();
    let username = match telegram::verify_and_register_bot(&state.http, &token).await {
        Ok(u) => u,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response();
        }
    };

    let mut cfg = state.store.snapshot().await.telegram;
    let same_bot = cfg.bot_token.as_deref() == Some(token.as_str());
    cfg.bot_token = Some(token.clone());
    cfg.bot_username = Some(username.clone());
    cfg.enabled = true;
    if let Some(cid) = req.chat_id {
        cfg.chat_id = Some(cid);
        cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid)));
    } else if !same_bot {
        cfg.chat_id = None;
        cfg.chat_label = None;
    }

    if let Err(e) = state.store.update_telegram(cfg.clone()).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }

    let need_pairing = cfg.chat_id.is_none();
    let nonce = if need_pairing {
        let n = telegram::generate_pairing_nonce();
        *state.telegram_pairing_nonce.write().await =
            Some((n.clone(), Utc::now() + chrono::Duration::minutes(10)));
        Some(n)
    } else {
        *state.telegram_pairing_nonce.write().await = None;
        None
    };
    *state.telegram_pairing.lock().await = need_pairing;
    *state.telegram_last_error.write().await = None;

    Json(telegram::build_public_status(
        &cfg,
        need_pairing,
        nonce.as_deref(),
        None,
    ))
    .into_response()
}

#[derive(Deserialize)]
struct TelegramSettingsPatch {
    enabled: Option<bool>,
    notify_alerts: Option<bool>,
    notify_sessions: Option<bool>,
    allow_remote_commands: Option<bool>,
    chat_id: Option<i64>,
}

async fn patch_telegram_settings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TelegramSettingsPatch>,
) -> impl IntoResponse {
    let mut cfg = state.store.snapshot().await.telegram;
    if let Some(v) = req.enabled {
        cfg.enabled = v;
    }
    if let Some(v) = req.notify_alerts {
        cfg.notify_alerts = v;
    }
    if let Some(v) = req.notify_sessions {
        cfg.notify_sessions = v;
    }
    if let Some(v) = req.allow_remote_commands {
        cfg.allow_remote_commands = v;
    }
    if let Some(cid) = req.chat_id {
        cfg.chat_id = Some(cid);
        if cfg.chat_label.is_none() {
            cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid)));
        }
        *state.telegram_pairing.lock().await = false;
        *state.telegram_pairing_nonce.write().await = None;
    }
    match state.store.update_telegram(cfg.clone()).await {
        Ok(saved) => {
            let pairing = *state.telegram_pairing.lock().await;
            let nonce = state.current_pairing_nonce().await;
            let last_err = state.telegram_last_error.read().await.clone();
            Json(telegram::build_public_status(
                &saved,
                pairing,
                nonce.as_deref(),
                last_err,
            ))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_telegram_test(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.store.snapshot().await.telegram;
    let (Some(token), Some(chat_id)) = (
        cfg.bot_token.as_deref().filter(|s| !s.is_empty()),
        cfg.chat_id,
    ) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "먼저 텔레그램 봇 연결(Start)을 완료해 주세요." })),
        )
            .into_response();
    };
    let tz = advisor::local_tz_short();
    let html = format!(
        "✅ <b>nocap 텔레그램 테스트 성공!</b>\n글로벌 리셋 예고({tz}), 소진 1순위 변경, Codex 자동 페일오버, 에이전트 작업 완료 알림이 여기로 바로 도착합니다."
    );
    match telegram::send_message(
        &state.http,
        token,
        chat_id,
        &html,
        Some(telegram::quick_actions_keyboard()),
    )
    .await
    {
        Ok(()) => {
            *state.telegram_last_error.write().await = None;
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        Err(e) => {
            *state.telegram_last_error.write().await = Some(e.clone());
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    }
}

async fn delete_telegram(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    *state.telegram_pairing.lock().await = false;
    *state.telegram_pairing_nonce.write().await = None;
    *state.telegram_last_error.write().await = None;
    let reset = TelegramSettings::default();
    match state.store.update_telegram(reset.clone()).await {
        Ok(saved) => Json(telegram::build_public_status(&saved, false, None, None)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod manual_start_5h_tests {
    use super::*;
    use serde_json::json;

    fn account(provider: ProviderKind, plan: &str, windows: Vec<QuotaWindow>) -> AccountRecord {
        serde_json::from_value(json!({
            "id": "fixture", "label": "Fixture", "provider": provider, "source": AccountSource::OAuth,
            "enabled": true, "plan": plan, "windows": windows
        })).unwrap()
    }

    fn window(id: &str, label: &str, seconds: u64, remaining: f64) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: label.into(),
            window_seconds: Some(seconds),
            used_percent: Some(100.0 - remaining),
            remaining_percent: Some(remaining),
            resets_at: None,
            extra_note: None,
        }
    }

    fn session() -> QuotaWindow {
        window("five_hour", "Session (5h)", 18_000, 100.0)
    }

    fn weekly(remaining: f64) -> QuotaWindow {
        window("seven_day", "Weekly (7d)", 604_800, remaining)
    }

    #[test]
    fn weekly_only_claude_ultra_and_codex_reject_all_targets() {
        let mut old_manual = session();
        old_manual.id = "manual-session".into();
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let plan = if provider == ProviderKind::Claude {
                "Ultra ($200)"
            } else {
                "Free"
            };
            let acc = account(provider, plan, vec![old_manual.clone(), weekly(100.0)]);
            for id in [
                None,
                Some("five_hour"),
                Some("seven_day"),
                Some("manual-session"),
            ] {
                assert!(
                    validate_manual_start_5h_target(&acc, id, Utc::now())
                        .unwrap_err()
                        .contains("주간 전용")
                );
            }
        }
    }

    #[test]
    fn claude_max_accepts_idle_session_and_rejects_disabled_or_invalid_targets() {
        let now = Utc::now();
        let mut acc = account(
            ProviderKind::Claude,
            "Max 5x",
            vec![weekly(99.0), session()],
        );
        for id in [None, Some("five_hour")] {
            assert_eq!(
                validate_manual_start_5h_target(&acc, id, now),
                Ok(("five_hour".into(), "Session (5h)".into()))
            );
        }
        for (id, reason) in [
            ("missing", "존재하지"),
            ("seven_day", "5시간 세션 창이 아닙니다"),
        ] {
            assert!(
                validate_manual_start_5h_target(&acc, Some(id), now)
                    .unwrap_err()
                    .contains(reason)
            );
        }
        acc.enabled = false;
        for id in [None, Some("five_hour")] {
            assert!(
                validate_manual_start_5h_target(&acc, id, now)
                    .unwrap_err()
                    .contains("비활성화")
            );
        }
    }

    #[test]
    fn rejects_exhausted_weekly_running_and_partially_used_sessions() {
        let now = Utc::now();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![session(), weekly(0.0)]);
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(
            validate_manual_start_5h_target(&acc, Some("five_hour"), now)
                .unwrap_err()
                .contains("주간 한도")
        );
        acc.windows[1] = weekly(50.0);
        acc.windows[0].resets_at = Some(now + chrono::Duration::hours(1));
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(
            validate_manual_start_5h_target(&acc, Some("five_hour"), now)
                .unwrap_err()
                .contains("이미 실행")
        );
        acc.windows[0].resets_at = None;
        acc.windows[0].remaining_percent = Some(40.0);
        assert!(
            validate_manual_start_5h_target(&acc, Some("five_hour"), now)
                .unwrap_err()
                .contains("유휴 상태가 아닙니다")
        );
    }

    #[test]
    fn antigravity_checks_weekly_quota_for_the_requested_model_family() {
        let acc = account(
            ProviderKind::Antigravity,
            "Fixture",
            vec![
                window("gemini-5h", "Gemini Session (5h)", 18_000, 100.0),
                window("gemini-weekly", "Gemini Weekly (7d)", 604_800, 0.0),
                window("3p-5h", "Claude (3P) Session (5h)", 18_000, 100.0),
                window("3p-weekly", "Claude (3P) Weekly (7d)", 604_800, 50.0),
            ],
        );
        let now = Utc::now();
        for id in [None, Some("3p-5h")] {
            assert_eq!(
                validate_manual_start_5h_target(&acc, id, now),
                Ok(("3p-5h".into(), "Claude (3P) Session (5h)".into()))
            );
        }
        assert!(validate_manual_start_5h_target(&acc, Some("gemini-5h"), now).is_err());
    }

    #[test]
    fn confirmation_requires_a_future_reset_on_the_same_5h_window() {
        let now = Utc::now();
        let mut acc = account(
            ProviderKind::Claude,
            "Max 5x",
            vec![weekly(100.0), session()],
        );
        let future = now + chrono::Duration::hours(2);
        acc.windows[0].resets_at = Some(future);
        assert_eq!(running_5h_reset(&acc, "seven_day", now), None);
        for reset in [None, Some(now), Some(now - chrono::Duration::seconds(1))] {
            acc.windows[1].resets_at = reset;
            assert_eq!(running_5h_reset(&acc, "five_hour", now), None);
        }
        acc.windows[1].resets_at = Some(future);
        assert_eq!(running_5h_reset(&acc, "five_hour", now), Some(future));
    }

    #[test]
    fn manual_create_ignores_legacy_session_default_for_ultra_only() {
        for (plan, billing, expected) in [
            ("Ultra", "", vec!["manual-weekly"]),
            ("", "Claude Ultra", vec!["manual-weekly"]),
            ("Max 5x", "", vec!["manual-session", "manual-weekly"]),
        ] {
            let req = serde_json::from_value(json!({
                "provider": "claude", "label": "Fixture", "plan": plan, "billing": {"plan_name": billing},
                "session_remaining": 100.0, "weekly_remaining": 75.0
            })).unwrap();
            let windows = manual_account_windows(&req);
            assert_eq!(
                windows.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn patch_strips_legacy_session_and_updates_aggregate_weekly_over_fable() {
        let mut legacy = session();
        legacy.id = "manual-session".into();
        let fable = window("fable", "Fable Weekly", 604_800, 10.0);
        let mut acc = account(
            ProviderKind::Claude,
            "Max 5x",
            vec![legacy, fable, weekly(60.0)],
        );
        acc.source = AccountSource::Manual;
        acc.billing.plan_name = Some("Claude Ultra".into());
        let req: PatchAccountReq = serde_json::from_value(json!({
            "session_remaining": 100.0, "weekly_remaining": 80.0,
        }))
        .unwrap();
        req.quotas.apply(&mut acc);
        let quotas: Vec<_> = acc
            .windows
            .iter()
            .map(|w| (w.id.as_str(), w.remaining_percent))
            .collect();
        assert_eq!(quotas, [("fable", Some(10.0)), ("seven_day", Some(80.0))]);
        assert_eq!(acc.windows[1].used_percent, Some(20.0));
        // Replaying the legacy PATCH must not recreate the deleted synthetic session.
        let req: PatchAccountReq =
            serde_json::from_value(json!({"session_remaining": 100.0})).unwrap();
        req.quotas.apply(&mut acc);
        assert!(acc.is_weekly_only());
        assert_eq!(acc.windows.len(), 2);
    }
}

#[cfg(test)]
mod account_switch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_headers_require_one_ascii_host_and_validate_any_origin() {
        let mut headers = axum::http::HeaderMap::new();
        let invalid = HeaderValue::from_bytes(&[0xff]).unwrap();
        assert_eq!(check_local_headers(&headers), Err("Forbidden host"));
        headers.insert(header::HOST, invalid.clone());
        assert_eq!(check_local_headers(&headers), Err("Forbidden host"));
        headers.insert(header::HOST, HeaderValue::from_static("localhost:4747"));
        assert!(check_local_headers(&headers).is_ok());
        headers.insert(header::ORIGIN, invalid.clone());
        assert_eq!(check_local_headers(&headers), Err("Forbidden origin"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:4747"),
        );
        assert!(check_local_headers(&headers).is_ok());
        headers.append(header::ORIGIN, invalid);
        assert_eq!(check_local_headers(&headers), Err("Forbidden origin"));
    }

    #[tokio::test]
    async fn api_credit_pin_errors_have_localized_http_responses() {
        use store::{ActivateApiCreditError::*, ApiCreditPinReason::*};
        for (err, lang, status, message) in [
            (
                Ineligible(NoAllowance),
                "en",
                StatusCode::CONFLICT,
                "This account has no monthly free API credits.",
            ),
            (
                Ineligible(NoAllowance),
                "ko",
                StatusCode::CONFLICT,
                "월간 무료 API 크레딧이 없는 계정입니다.",
            ),
            (NotFound, "en", StatusCode::NOT_FOUND, "Account not found."),
            (
                NotFound,
                "ko",
                StatusCode::NOT_FOUND,
                "계정을 찾을 수 없습니다.",
            ),
        ] {
            let response = api_credit_pin_error(err, lang);
            assert_eq!(response.status(), status);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                json!({"error": message})
            );
        }
    }

    #[tokio::test]
    async fn claude_web_billing_poll_persists_only_an_authorized_match() {
        use axum::{body::to_bytes, http::StatusCode};
        use serde_json::{Value, json};

        let mut account = account("test-claude", ProviderKind::Claude);
        account.email = Some("owner@example.test".into());
        account.billing.renewal_source = Some("manual".into());
        account.billing.renewal_day = Some(15);
        let store = Store::test_fixture(PersistedStore {
            accounts: vec![account.clone()],
            ..Default::default()
        });
        let poll = async |request: Value| {
            let req: ClaudeBillingParseReq = serde_json::from_value(request).unwrap();
            store
                .update_account_if_changed(&account.id, |acc| req.apply(acc))
                .await
                .unwrap()
                .unwrap()
        };
        let mut req = json!({"subscription_json": {"ends_at": "2026-12-28", "tier": "Max"}});
        let body = async |response: axum::response::Response| {
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 4096).await.unwrap())
                .unwrap()
        };
        assert_eq!(
            body(poll(req.clone()).await).await,
            json!({"status": "not_found"})
        );
        req["detected_email"] = json!("other@example.test");
        assert_eq!(
            body(poll(req.clone()).await).await["status"],
            "email_mismatch"
        );
        req["detected_email"] = json!("owner@example.test");
        let expected = json!({
            "status": "matched", "account_id": account.id, "next_renewal_date": "2026-12-28",
            "renewal_day": 28, "auto_renew": false, "plan_title": "Max", "renewal_source": "claude_web"
        });
        assert_eq!(body(poll(req.clone()).await).await, expected);
        assert_eq!(
            store
                .account_by_id(&account.id)
                .await
                .unwrap()
                .billing
                .renewal_day,
            Some(15)
        );
        assert!(!store.store_path().exists());
        req["force_override_manual"] = json!(true);
        assert_eq!(body(poll(req.clone()).await).await, expected);
        let persisted: PersistedStore =
            serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap();
        let billing = &persisted.accounts[0].billing;
        assert_eq!(billing.renewal_source.as_deref(), Some("claude_web"));
        assert_eq!(billing.renewal_day, Some(28));
        assert_eq!(billing.next_renewal_date.as_deref(), Some("2026-12-28"));
        assert!(!billing.auto_renew);
        store
            .update_account(&account.id, |a| a.provider = ProviderKind::Codex)
            .await
            .unwrap();
        assert_eq!(poll(req).await.status(), StatusCode::BAD_REQUEST);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn harness_completion_and_approval_respect_independent_telegram_preferences() {
        for (sessions, alerts) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(telegram_notice_enabled("open_thread:x", "✅ OpenAI Codex 응답 완료", sessions, alerts), sessions);
            assert_eq!(telegram_notice_enabled("open_thread:x", "🔐 OpenAI Codex 승인 필요", sessions, alerts), alerts);
        }
    }

    fn account(id: &str, provider: ProviderKind) -> AccountRecord {
        serde_json::from_value(json!({
            "id": id, "provider": provider, "source": AccountSource::OAuth,
            "label": "Work", "enabled": true, "email": "User@example.test",
            "credentials": {
                "access_token": "saved-access", "refresh_token": "saved-refresh",
                "external_account_id": "org", "expires_at": 200
            }
        }))
        .unwrap()
    }

    #[test]
    fn telegram_resolves_exact_ids_before_unique_prefixes_across_all_three_providers() {
        let mut disabled = account("key-disabled", ProviderKind::Codex);
        disabled.enabled = false;
        let mut unsaved = account("key-local", ProviderKind::Antigravity);
        unsaved.credentials = None;
        let accounts = [
            account("key-long", ProviderKind::Claude),
            account("key", ProviderKind::Codex),
            disabled,
            account("key-longer", ProviderKind::Antigravity),
            unsaved,
        ];
        assert_eq!(resolve_telegram_switch(&accounts, "key", false).unwrap().id, "key");
        assert_eq!(
            resolve_telegram_switch(&accounts, "key-long", false).unwrap().id,
            "key-long"
        );
        for key in ["key-longe", "key-longer"] {
            assert_eq!(resolve_telegram_switch(&accounts, key, false).unwrap().id, "key-longer");
        }
        assert!(
            resolve_telegram_switch(&accounts, "ke", false)
                .unwrap_err()
                .contains("여러")
        );
        for key in ["key-l", "key-d", "key-local", ""] {
            assert!(resolve_telegram_switch(&accounts, key, false).is_err());
        }
    }

    #[test]
    fn multibyte_callback_prefixes_never_alias_an_exact_account_id() {
        let long_id = "계정".repeat(12);
        let callback = telegram_switch_callback(&long_id);
        assert!(callback.len() <= 64);
        let prefix = callback.strip_prefix("cb:swp:").unwrap();
        let accounts = [
            account(prefix, ProviderKind::Claude),
            account(&long_id, ProviderKind::Codex),
        ];
        assert!(
            resolve_telegram_switch(&accounts, prefix, true)
                .unwrap_err()
                .contains("여러")
        );
        assert_eq!(
            resolve_telegram_switch(&accounts, prefix, false).unwrap().id,
            prefix
        );
    }

    #[test]
    fn discovery_recognizes_oauth_before_reusing_the_local_default_id() {
        let mut local = account("claude-local-default", ProviderKind::Claude);
        local.source = AccountSource::LocalAuto;
        let mut oauth = account("claude-oauth-test", ProviderKind::Claude);
        // Legacy imports can have an OAuth ID but a local source.
        oauth.source = AccountSource::LocalAuto;
        let rows = [local, oauth];
        for (org, email) in [(Some("org"), None), (None, Some("USER@example.test"))] {
            let matched = rows
                .iter()
                .find(|row| matches_claude_oauth(row, org, email))
                .unwrap();
            assert_eq!(matched.id, "claude-oauth-test");
        }
        assert!(!matches_claude_oauth(&rows[1], Some(" "), None));
    }

    #[test]
    fn antigravity_rediscovery_preserves_credentials_and_respects_email_ownership() {
        let mut saved = account("antigravity-keychain-default", ProviderKind::Antigravity);
        saved.source = AccountSource::LocalAuto;
        let mut rpc = saved.clone();
        rpc.email = Some("USER@example.test".into());
        rpc.credentials = None;
        assert!(!antigravity_discovery_conflicts(&saved, &rpc));
        preserve_discovered_identity(&mut rpc, &saved);
        assert_eq!(rpc.credentials, saved.credentials);

        let mut other = saved.clone();
        other.email = Some("other@example.test".into());
        other.credentials.as_mut().unwrap().refresh_token = Some("different-login".into());
        assert!(antigravity_discovery_conflicts(&saved, &other));
        other.credentials = None;
        assert!(antigravity_discovery_conflicts(&saved, &other));
        rpc.id = "antigravity-local-user-example-test".into();
        assert!(antigravity_discovery_conflicts(&saved, &rpc));

        saved.email = None;
        assert!(antigravity_discovery_conflicts(&saved, &other));
    }

    #[test]
    fn rediscovery_updates_local_email_labels_and_retains_custom_labels() {
        let mut prev = account("local", ProviderKind::Claude);
        prev.source = AccountSource::LocalAuto;
        let mut acc = prev.clone();
        acc.email = Some("new@example.test".into());
        for (label, expected) in [("USER@example.test", "new@example.test"), ("Office", "Office")] {
            prev.label = label.into();
            preserve_discovered_identity(&mut acc, &prev);
            assert_eq!(acc.label, expected);
        }
    }

    #[test]
    fn outgoing_import_retains_the_pair_even_if_default_or_sanitized_id_is_taken() {
        for provider in [ProviderKind::Claude, ProviderKind::Antigravity] {
            for email in [None, Some(" User@example.test ")] {
                let live = account("fixture", provider).credentials.unwrap();
                let first = outgoing_local_account(&[], provider, email, live.clone());
                let base = first.id.clone();
                let second = outgoing_local_account(&[first], provider, email, live.clone());
                assert_ne!(base, second.id);
                assert_eq!(second.credentials, Some(live));
                assert_eq!(second.source, AccountSource::LocalAuto);
                assert_eq!(second.email.as_deref(), email.map(str::trim));
            }
        }
    }

    #[test]
    fn antigravity_backup_respects_disabled_credential_owners() {
        let mut owner = account("owner", ProviderKind::Antigravity);
        owner.enabled = false;
        let mut rpc = owner.clone();
        rpc.id = "rpc".into();
        rpc.enabled = true;
        rpc.credentials = None;
        assert_eq!(outgoing_antigravity_owner(&[rpc, owner], Some("USER@example.test")).unwrap().as_deref(),
            Some("owner"));
    }

    #[test]
    fn outgoing_merge_saves_rotations_and_preserves_missing_fields_and_newer_pairs() {
        let mut acc = account("a", ProviderKind::Claude);
        let saved = acc.credentials.clone().unwrap();
        let mut live = saved.clone();
        live.access_token = Some("rotated-access".into());
        live.refresh_token = Some(" ".into());
        live.external_account_id = None;
        live.expires_at = Some(300);
        merge_live_credentials(&mut acc, live);
        let merged = acc.credentials.clone().unwrap();
        assert_eq!(merged.access_token.as_deref(), Some("rotated-access"));
        assert_eq!(merged.refresh_token, saved.refresh_token);
        assert_eq!(merged.external_account_id, saved.external_account_id);
        assert_eq!(merged.expires_at, Some(300));
        merge_live_credentials(&mut acc, saved);
        assert_eq!(acc.credentials.as_ref(), Some(&merged));
        let mut next = merged;
        next.refresh_token = Some("rotated-refresh".into());
        merge_live_credentials(&mut acc, next.clone());
        assert_eq!(acc.credentials, Some(next));
    }

    #[test]
    fn auth_failures_block_native_activation() {
        for error in [
            "HTTP 401",
            "HTTP 403",
            "토큰 파싱 오류",
            "REFRESH failed",
            "Unauthorized",
        ] {
            assert!(is_auth_error(error));
        }
        // Rate limits and network/timeout errors on token refresh must NOT block account switching
        for transient in [
            "HTTP 429",
            "Claude 토큰 갱신 거부 (HTTP 429 Too Many Requests)",
            "Claude 토큰 갱신 서버 응답 시간이 초과되었습니다 — 인터넷 연결 또는 VPN 상태를 확인해 주세요.",
            "Claude 토큰 갱신 서버에 연결할 수 없습니다",
        ] {
            assert!(!is_auth_error(transient), "unexpected auth error: {transient}");
        }
    }

    #[test]
    fn antigravity_outgoing_tokens_require_at_least_the_saved_expiry() {
        let mut acc = account("outgoing", ProviderKind::Antigravity);
        let saved = acc.credentials.clone().unwrap();
        let mut live = saved.clone();
        live.refresh_token = Some("rotated".into());
        live.access_token = Some("rotated-access".into());
        live.external_account_id = None;
        for expiry in [None, Some(199)] {
            live.expires_at = expiry;
            merge_live_credentials(&mut acc, live.clone());
            assert_eq!(acc.credentials.as_ref(), Some(&saved));
        }
        live.expires_at = Some(200);
        merge_live_credentials(&mut acc, live);
        let merged = acc.credentials.unwrap();
        assert_eq!(merged.refresh_token.as_deref(), Some("rotated"));
        assert_eq!(merged.access_token.as_deref(), Some("rotated-access"));
        assert_eq!(merged.external_account_id, saved.external_account_id);
    }

    #[test]
    fn antigravity_target_requires_an_enabled_antigravity_account_with_credentials() {
        let provider = ProviderKind::Antigravity;
        let mut acc = account("target", provider);
        assert!(validate_switch_target(&acc, provider).is_ok());
        assert!(validate_switch_target(&account("other", ProviderKind::Codex), provider).is_err());
        acc.enabled = false;
        assert!(validate_switch_target(&acc, provider).is_err());
        acc.enabled = true;
        acc.credentials = None;
        assert!(validate_switch_target(&acc, provider).is_err());
    }

    #[test]
    fn overage_polling_only_accelerates_overage_accounts_and_caps_claude_at_5m() {
        let t0 = tokio::time::Instant::now();
        let w0 = DateTime::parse_from_rfc3339("2026-12-09T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut codex_overage = account("codex-overage", ProviderKind::Codex);
        codex_overage.extra_credits_balance = Some(27_949.0);
        codex_overage.windows.push(QuotaWindow {
            id: "codex-primary".into(),
            label: "Weekly (7d)".into(),
            remaining_percent: Some(6.0),
            used_percent: Some(94.0),
            window_seconds: Some(604_800),
            resets_at: None,
            extra_note: None,
        });

        let mut claude_normal = account("claude-normal", ProviderKind::Claude);
        claude_normal.extra_credits_balance = None;
        claude_normal.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(0.0),
            used_percent: Some(100.0),
            window_seconds: Some(18_000),
            resets_at: None,
            extra_note: None,
        });

        let mut claude_overage = account("claude-overage", ProviderKind::Claude);
        claude_overage.extra_credits_balance = Some(20.0);
        claude_overage.windows.push(QuotaWindow {
            id: "seven_day".into(),
            label: "Weekly (7d)".into(),
            remaining_percent: Some(10.0),
            used_percent: Some(90.0),
            window_seconds: Some(604_800),
            resets_at: None,
            extra_note: None,
        });

        let accounts = vec![codex_overage, claude_normal, claude_overage];
        let mut attempts = HashMap::new();

        // At +1m: nothing due yet
        assert!(
            select_due_overage_account_ids(
                &accounts,
                &attempts,
                (t0, w0),
                (t0 + std::time::Duration::from_secs(60), w0 + chrono::Duration::seconds(60)),
            )
            .is_empty()
        );
        // At +2m: ONLY Codex overage account is due — normal Claude and overage Claude stay untouched
        let at_2m = (t0 + std::time::Duration::from_secs(120), w0 + chrono::Duration::seconds(120));
        let due_2m = select_due_overage_account_ids(&accounts, &attempts, (t0, w0), at_2m);
        assert_eq!(due_2m, vec!["codex-overage".to_owned()]);
        attempts.insert("codex-overage".into(), at_2m);

        // At +5m: both Codex (3m since last attempt >= 2m) and Claude overage (5m >= 5m) are due;
        // normal Claude is STILL excluded!
        let at_5m = (t0 + std::time::Duration::from_secs(300), w0 + chrono::Duration::seconds(300));
        let due_5m = select_due_overage_account_ids(&accounts, &attempts, (t0, w0), at_5m);
        assert_eq!(due_5m, vec!["codex-overage".to_owned(), "claude-overage".to_owned()]);

        // Simulate macOS lid-closed sleep: monotonic Instant only moved +10s while wall-clock jumped +3h
        assert!(is_interval_elapsed(
            t0,
            w0,
            std::time::Duration::from_secs(30 * 60),
            t0 + std::time::Duration::from_secs(10),
            w0 + chrono::Duration::hours(3),
        ));
        // Backwards wall-clock jump still triggers via monotonic Instant
        assert!(is_interval_elapsed(
            t0,
            w0,
            std::time::Duration::from_secs(30 * 60),
            t0 + std::time::Duration::from_secs(30 * 60),
            w0 - chrono::Duration::hours(1),
        ));
    }

    #[test]
    fn auto_sync_freshness_reset_grace_and_auto_start_backoff_prevent_duplicate_loops() {
        let now = Utc::now();
        let mut claude = account("claude-a", ProviderKind::Claude);
        claude.last_synced_at = Some(now - chrono::Duration::seconds(45));
        assert!(is_fresh_for_auto_sync(&claude, now));
        assert!(!is_just_synced_cleanly(&claude, now));
        claude.last_synced_at = Some(now - chrono::Duration::seconds(10));
        assert!(is_just_synced_cleanly(&claude, now));

        // Any error forces retry (subject to provider 429 backoff)
        claude.last_error = Some("Claude API HTTP 429 Too Many Requests".into());
        assert!(!is_fresh_for_auto_sync(&claude, now));
        assert!(!is_just_synced_cleanly(&claude, now));
        assert!(is_auto_start_blocked_by_error(claude.last_error.as_deref()));

        claude.last_error = None;
        claude.last_synced_at = Some(now - chrono::Duration::seconds(95));
        assert!(!is_fresh_for_auto_sync(&claude, now));

        let mut codex = account("codex-a", ProviderKind::Codex);
        codex.last_synced_at = Some(now - chrono::Duration::seconds(10));
        assert!(is_fresh_for_auto_sync(&codex, now));
        codex.last_synced_at = Some(now - chrono::Duration::seconds(25));
        assert!(!is_fresh_for_auto_sync(&codex, now));

        // Reset watcher grace re-check skips when startup/periodic sync already updated resets_at
        let read_at = now - chrono::Duration::seconds(3);
        let mut updated = account("claude-b", ProviderKind::Claude);
        updated.last_synced_at = Some(now - chrono::Duration::seconds(1));
        updated.windows.push(QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(100.0),
            used_percent: Some(0.0),
            window_seconds: Some(18_000),
            resets_at: Some(now + chrono::Duration::hours(5)),
            extra_note: None,
        });
        assert!(!should_run_reset_sync_after_grace(&updated, read_at, now));
        // Still runs if resets_at is still in the past
        updated.windows[0].resets_at = Some(now - chrono::Duration::seconds(5));
        assert!(should_run_reset_sync_after_grace(&updated, read_at, now));

        // Auto-start failure backoff escalates 2m -> 5m -> 15m -> 30m -> 60m, and 60m immediately on auth error
        assert_eq!(auto_start_error_backoff_mins(0, "HTTP 500"), (2, 1));
        assert_eq!(auto_start_error_backoff_mins(1, "HTTP 500"), (5, 2));
        assert_eq!(auto_start_error_backoff_mins(2, "HTTP 500"), (15, 3));
        assert_eq!(auto_start_error_backoff_mins(3, "HTTP 500"), (30, 4));
        assert_eq!(auto_start_error_backoff_mins(4, "HTTP 500"), (60, 5));
        assert_eq!(auto_start_error_backoff_mins(0, "Claude 5h 시동 거부 (HTTP 401)"), (60, 1));

        assert!(is_rate_limit_error("Claude API HTTP 429 Too Many Requests"));
        assert!(!is_rate_limit_error("Claude API HTTP 401 Unauthorized"));
    }

    #[tokio::test]
    async fn inflight_sync_coalesces_concurrent_callers_and_cleans_up_on_drop() {
        let inflight = Arc::new(InflightSyncs::default());
        let (tx, guard) = match inflight.acquire_or_join("acc-1") {
            InflightSlot::Leader(tx, guard) => (tx, guard),
            InflightSlot::Joined(_) => panic!("first caller must be leader"),
        };
        let mut joined_rx = match inflight.acquire_or_join("acc-1") {
            InflightSlot::Joined(rx) => rx,
            InflightSlot::Leader(_, _) => panic!("second caller must join in-flight sync"),
        };
        let sample = account("acc-1", ProviderKind::Claude);
        drop(guard);
        let _ = tx.send(Some((providers::SyncMode::Auto, true, Some(sample.clone()))));
        let (leader_mode, attempted, received) = joined_rx
            .wait_for(|v| v.is_some())
            .await
            .unwrap()
            .clone()
            .unwrap();
        assert_eq!(leader_mode, providers::SyncMode::Auto);
        assert!(attempted);
        assert_eq!(received.as_ref().map(|a| a.id.as_str()), Some("acc-1"));
        assert!(sync_mode_rank(providers::SyncMode::Manual) > sync_mode_rank(providers::SyncMode::Reset));
        assert!(sync_mode_rank(providers::SyncMode::Reset) > sync_mode_rank(providers::SyncMode::Auto));

        // After leader finishes and drops guard, next caller becomes a fresh leader
        assert!(matches!(
            inflight.acquire_or_join("acc-1"),
            InflightSlot::Leader(_, _)
        ));
    }

    #[test]
    fn auto_redeem_banked_eligibility_clears_usage_and_keep_awake_rules() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        assert!(store.auto_redeem_banked.enabled);
        assert_eq!(store.auto_redeem_banked.lead_minutes, 3);
        assert!(store.auto_redeem_banked.claude);
        assert!(store.auto_redeem_banked.codex);

        // Claude account with a [5h + Fable] ticket and a [5h + Weekly + Fable] ticket
        let mut claude = account("claude-a", ProviderKind::Claude);
        claude.windows = vec![
            QuotaWindow {
                id: "five_hour".into(),
                label: "Session (5h)".into(),
                remaining_percent: Some(100.0),
                used_percent: Some(0.0),
                window_seconds: Some(18_000),
                resets_at: Some(now + chrono::Duration::hours(4)),
                extra_note: None,
            },
            QuotaWindow {
                id: "seven_day".into(),
                label: "Weekly (7d)".into(),
                remaining_percent: Some(65.0),
                used_percent: Some(35.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + chrono::Duration::days(5)),
                extra_note: None,
            },
            QuotaWindow {
                id: "claude-fable-weekly".into(),
                label: "Fable Weekly".into(),
                remaining_percent: Some(100.0),
                used_percent: Some(0.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + chrono::Duration::days(5)),
                extra_note: None,
            },
            QuotaWindow {
                id: "claude-extra-usage".into(),
                label: "Extra Usage ($10.00 left)".into(),
                remaining_percent: Some(50.0),
                used_percent: Some(50.0),
                window_seconds: None,
                resets_at: None,
                extra_note: None,
            },
        ];

        let fable_only = BankedResetCredit {
            id: "claude-ce-fable-0-0".into(),
            label: "[5h + Fable] Fable reset".into(),
            expires_at: Some(now + chrono::Duration::seconds(120)),
            source: "claude_api".into(),
            grant_id: Some("fable-grant".into()),
            usable_now: Some(true),
            use_requires_limit: Some(false),
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec!["five_hour".into(), "seven_day_overage_included".into()],
        };
        // Neither five_hour (0%) nor Fable (0%) is used -> skip even though seven_day is 35% and extra_usage is 50%!
        assert!(credit_redeemable_usage_windows(&claude, &fable_only).is_empty());

        let full_reset = BankedResetCredit {
            id: "claude-ce-full-0-0".into(),
            label: "[5h + Weekly + Fable] One full limit reset".into(),
            expires_at: Some(now + chrono::Duration::seconds(120)),
            source: "claude_api".into(),
            grant_id: Some("full-reset-2611".into()),
            usable_now: Some(true),
            use_requires_limit: Some(false),
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec![
                "five_hour".into(),
                "seven_day".into(),
                "seven_day_overage_included".into(),
            ],
        };
        let used = credit_redeemable_usage_windows(&claude, &full_reset);
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].0, "Weekly (7d)");
        assert!((used[0].1 - 35.0).abs() < 0.01);

        // Stable key ignores synthetic index shifts (`claude-ce-full-0-0` vs `claude-ce-full-3-1`)
        let mut shifted = full_reset.clone();
        shifted.id = "claude-ce-full-3-1".into();
        assert_eq!(
            auto_redeem_credit_key(&claude, &full_reset),
            auto_redeem_credit_key(&claude, &shifted)
        );

        // Trigger timing & 30-minute keep-awake window
        let mut states = HashMap::new();
        let mut soon = full_reset.clone();
        soon.expires_at = Some(now + chrono::Duration::minutes(20)); // 20m left (> 3m trigger, <= 33m keep-awake)
        claude.api_banked_resets = vec![soon.clone()];
        store.accounts = vec![claude.clone()];
        assert!(!has_any_due_auto_redeem(&store, &states, now));
        assert!(should_keep_awake_for_banked_redeem(&store, &states, now));

        // 40m left (> 33m keep-awake) -> keep-awake is false
        store.accounts[0].api_banked_resets[0].expires_at = Some(now + chrono::Duration::minutes(40));
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        // 2m left (<= 3m trigger) -> due AND keep-awake true
        let exp_2m = now + chrono::Duration::seconds(120);
        store.accounts[0].api_banked_resets[0].expires_at = Some(exp_2m);
        assert!(has_any_due_auto_redeem(&store, &states, now));
        assert!(should_keep_awake_for_banked_redeem(&store, &states, now));

        // Once finalized -> neither due nor keep-awake
        let key = auto_redeem_credit_key(&store.accounts[0], &store.accounts[0].api_banked_resets[0]).unwrap();
        states.insert(key.clone(), AutoRedeemAttempt::Finalized { expires_at: exp_2m });
        assert!(!has_any_due_auto_redeem(&store, &states, now));
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        // Requires-limit unmet ticket does not hold keep-awake
        states.clear();
        store.accounts[0].api_banked_resets[0].usable_now = Some(false);
        store.accounts[0].api_banked_resets[0].use_requires_limit = Some(true);
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        // Provider toggle respected
        store.accounts[0].api_banked_resets[0].usable_now = Some(true);
        store.accounts[0].api_banked_resets[0].use_requires_limit = Some(false);
        store.auto_redeem_banked.claude = false;
        assert!(!has_any_due_auto_redeem(&store, &states, now));
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        // Codex banked reset works when codex=true and skips at 0% usage
        let mut codex = account("codex-a", ProviderKind::Codex);
        codex.windows = vec![QuotaWindow {
            id: "codex-primary".into(),
            label: "Weekly".into(),
            remaining_percent: Some(100.0),
            used_percent: Some(0.0),
            window_seconds: Some(604_800),
            resets_at: Some(now + chrono::Duration::days(3)),
            extra_note: None,
        }];
        let codex_credit = BankedResetCredit {
            id: "RateLimitResetCredit_abc".into(),
            label: "Codex Banked Reset #1".into(),
            expires_at: Some(now + chrono::Duration::seconds(150)),
            source: "codex_api".into(),
            grant_id: None,
            usable_now: None,
            use_requires_limit: None,
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec![],
        };
        assert!(credit_redeemable_usage_windows(&codex, &codex_credit).is_empty());
        codex.windows[0].remaining_percent = Some(98.5);
        codex.windows[0].used_percent = Some(1.5);
        assert_eq!(credit_redeemable_usage_windows(&codex, &codex_credit).len(), 1);
        codex.api_banked_resets = vec![codex_credit];
        store.accounts = vec![codex];
        assert!(has_any_due_auto_redeem(&store, &states, now));
        assert!(should_keep_awake_for_banked_redeem(&store, &states, now));

        // Permanent vs transient error classification
        assert!(is_permanent_auto_redeem_error("현재 사용량이 0% (nothing_to_reset)"));
        assert!(is_permanent_auto_redeem_error("이미 사용된 리셋권입니다."));
        assert!(is_permanent_auto_redeem_error("Claude 리셋권 발동 거부 (HTTP 401)"));
        assert!(!is_permanent_auto_redeem_error("리셋 쿨다운 중입니다. 잠시 후 다시 시도해 주세요."));
        assert!(!is_permanent_auto_redeem_error("Codex 리셋권 적용 거부 (HTTP 503)"));

        // Early 0% check schedules one final re-check at T-45s, then finalizes at <= 60s
        let recheck = next_recheck_before_expiry(now, now + chrono::Duration::seconds(180)).unwrap();
        assert_eq!((now + chrono::Duration::seconds(180) - recheck).num_seconds(), 45);
        assert!(next_recheck_before_expiry(now, now + chrono::Duration::seconds(45)).is_none());

        // Legacy store JSON without auto_redeem_banked defaults cleanly
        let legacy: PersistedStore = serde_json::from_str(r#"{"accounts":[],"promo_events":[]}"#).unwrap();
        assert_eq!(legacy.auto_redeem_banked, AutoRedeemBankedSettings::default());
    }
}
