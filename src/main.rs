mod advisor;
mod analytics;
mod chat_api;
mod harness;
mod local_isolation;
mod mcp;
mod models;
mod news;
mod notifier;
mod oauth;
mod providers;
mod remote;
mod sessions;
mod setup;
mod status;
mod store;
mod telegram;
mod updater;

// Keep the legacy Claude provider entry points available while switches use checked reads and backups.
pub use providers::claude::{
    activate_local_account as activate_local_claude_account,
    read_local_auth_credentials as read_local_claude_credentials,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderValue, Method, StatusCode, header},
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
    http: Client,
    news: RwLock<NewsSnapshot>,
    service_status: RwLock<Vec<ServiceStatusItem>>,
    oauth: Arc<OAuthManager>,
    notifier: Arc<Notifier>,
    updater: Arc<updater::UpdateManager>,
    harness: harness::HarnessManager,
    remote: Arc<remote::RemoteGateway>,
    account_locks: AccountLocks,
    codex_switch_lock: tokio::sync::Mutex<()>,
    claude_switch_lock: Arc<Mutex<()>>,
    antigravity_switch_lock: Arc<Mutex<()>>,
    auto_start_pass_lock: tokio::sync::Mutex<()>,
    auto_start_last: tokio::sync::Mutex<HashMap<String, DateTime<Utc>>>,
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

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(|s| s.as_str()) {
        match first {
            "--mcp" | "mcp" => {
                mcp::run_mcp_stdio().await;
                return;
            }
            "skill" => {
                mcp::print_skill_guide();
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
    let remote_gw = Arc::new(remote::RemoteGateway::new(remote_auth));
    if let Some(message) = grants_error {
        remote_gw.set_storage_error(message);
    }

    // Bind port 4747 IMMEDIATELY (0ms) so cold reboots / slow Wi-Fi never block the UI or menu bar!
    let state = Arc::new(AppState {
        store,
        http,
        news: RwLock::new(NewsSnapshot::default()),
        service_status: RwLock::new(Vec::new()),
        oauth,
        notifier: Arc::new(Notifier::new()),
        updater: Arc::new(updater::UpdateManager::new()),
        harness: harness_mgr,
        remote: remote_gw,
        account_locks: AccountLocks::default(),
        codex_switch_lock: tokio::sync::Mutex::new(()),
        claude_switch_lock: Arc::new(Mutex::new(())),
        antigravity_switch_lock: Arc::new(Mutex::new(())),
        auto_start_pass_lock: tokio::sync::Mutex::new(()),
        auto_start_last: tokio::sync::Mutex::new(HashMap::new()),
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
                    for win in &acc.windows {
                        if let Some(reset_at) = win.resets_at {
                            if reset_at <= now {
                                let exp_key = format!("{}:{}:{}", acc.id, win.id, reset_at.timestamp());
                                let (ready_to_sync, prev_attempts) = match expired_sync_not_before.get(&exp_key) {
                                    None => (true, 0),
                                    Some(&(nb, att)) => (now >= nb, att),
                                };
                                if ready_to_sync {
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
                        if !acc.enabled {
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
                        for (win_id, _) in providers::find_idle_5h_windows(acc, now) {
                            let ck = format!("{}:{}", acc.id, win_id);
                            if cooldowns.get(&ck).is_none_or(|&nb| now >= nb) {
                                has_ready_idle_5h = true;
                                break;
                            }
                        }
                        if has_ready_idle_5h {
                            break;
                        }
                    }
                }

                if !to_refresh.is_empty() || has_ready_idle_5h {
                    let st_ref = Arc::clone(&st);
                    tokio::spawn(async move {
                        if !to_refresh.is_empty() {
                            // Brief grace delay so upstream servers flip resets_at cleanly before refreshing
                            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                            for acc_id in to_refresh {
                                let _ = sync_account_serialized(&st_ref, &acc_id).await;
                            }
                            evaluate_notifications_now(&st_ref).await;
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
            // Refresh all existing accounts once, then evaluate alerts, Codex auto-failover & idle 5h auto-start
            refresh_all_accounts(&st).await;
            evaluate_notifications_now(&st).await;
            run_codex_auto_failover(&st).await;
            run_auto_start_5h_pass(&st).await;
        });
    }

    // Periodic background refresh using user-configured interval (default 10m; 5/10/15/30m in Settings),
    // automatically tightening to 2m whenever an account with armed Extra Credits drops <= 15% to prevent surprise overage!
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let snap = st.store.snapshot().await;
                let base_mins = match snap.sync_interval_mins {
                    5 | 10 | 15 | 30 => snap.sync_interval_mins,
                    _ => 10,
                };
                let near_overage = snap.accounts.iter().any(|a| {
                    a.enabled
                        && a.extra_credits_balance.is_some_and(|b| b > 0.0)
                        && a.windows.iter().any(|w| {
                            let l = w.label.to_ascii_lowercase();
                            !l.contains("spark")
                                && !l.contains("fable")
                                && (w.window_seconds.is_some_and(|s| s >= 18_000)
                                    || l.contains("weekly")
                                    || l.contains("5h"))
                                && w.remaining_percent.is_some_and(|r| r <= 15.0)
                        })
                });
                let mins = if near_overage { base_mins.min(2) } else { base_mins };
                tokio::time::sleep(std::time::Duration::from_secs(u64::from(mins) * 60)).await;
                let lock_outcome = local_isolation::enforce_claude_local_only_lockdown();
                if lock_outcome.desktop_config_flipped {
                    notifier::enqueue_notification(
                        "🔒 Claude Remote Control 자동 재차단",
                        "Claude.app 설정에서 원격 제어가 다시 켜져 있어 자동으로 껐습니다. Claude.app을 재시작하면 반영됩니다.",
                        "open_dashboard",
                    );
                }
                let (_, latest_news, latest_status) = tokio::join!(
                    refresh_all_accounts(&st),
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
            }
        });
    }

    let allowed_origins = allowed_local_origins();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE, header::ACCEPT]);

    let api = Router::new()
        .route("/health", get(health))
        .route("/dashboard", get(get_dashboard))
        .route("/cook", get(get_cook_order))
        .route("/refresh", post(post_refresh_all))
        .route("/discover", post(post_discover))
        .route("/accounts", post(post_manual_account))
        .route("/accounts/{id}", patch(patch_account))
        .route("/accounts/{id}", delete(delete_account))
        .route("/accounts/{id}/refresh", post(post_refresh_one))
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
            "/accounts/{id}/banked-resets/{credit_id}/use",
            post(post_use_banked_reset),
        )
        .route("/browsers", get(get_browsers))
        .route("/analytics", get(get_analytics))
        .route("/analytics/export", get(get_analytics_export).post(post_analytics_export_file))
        .route("/status", get(get_service_status))
        .route("/prefs", patch(patch_prefs))
        .route("/auto-start-5h", patch(patch_auto_start_5h))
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

    let shutdown_state = Arc::clone(&state);
    let mut app = Router::new()
        .route("/ws/chat", axum::routing::any(chat_api::ws_chat))
        .nest("/api", api)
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
            {
                use tokio::signal::unix::{SignalKind, signal};
                let mut terminate =
                    signal(SignalKind::terminate()).expect("install SIGTERM handler");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = terminate.recv() => {},
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
            // Stop the supervisor first, or it would restart the gateway being shut down.
            // The saved settings stay as they are: the next launch restores the gateway.
            if let Some(supervisor) = remote_supervisor {
                supervisor.abort();
                let _ = supervisor.await;
            }
            let _ = shutdown_state.remote.stop().await;
            shutdown_state.harness.shutdown().await;
        })
        .await
        .expect("server error");
}

fn telegram_notice_enabled(action: &str, title: &str, sessions: bool, alerts: bool) -> bool {
    if matches!(action, "open_sessions" | "open_session_chat") || harness::is_completion_notice(title) {
        sessions
    } else {
        alerts
    }
}

fn allowed_local_origins() -> Vec<HeaderValue> {
    #[allow(unused_mut)]
    let mut list = vec![
        HeaderValue::from_static("http://127.0.0.1:4747"),
        HeaderValue::from_static("http://localhost:4747"),
        HeaderValue::from_static("http://[::1]:4747"),
    ];
    #[cfg(debug_assertions)]
    {
        list.push(HeaderValue::from_static("http://127.0.0.1:5173"));
        list.push(HeaderValue::from_static("http://localhost:5173"));
    }
    list
}

fn is_allowed_origin(origin: &str) -> bool {
    let o = origin.trim();
    if matches!(
        o,
        "http://127.0.0.1:4747" | "http://localhost:4747" | "http://[::1]:4747"
    ) {
        return true;
    }
    #[cfg(debug_assertions)]
    if matches!(o, "http://127.0.0.1:5173" | "http://localhost:5173") {
        return true;
    }
    false
}

fn is_allowed_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    matches!(
        h.as_str(),
        "127.0.0.1:4747" | "localhost:4747" | "[::1]:4747"
    )
}

async fn local_security_middleware(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // 1. Strict Host allowlist — stops DNS rebinding completely
    if let Some(host) = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        if !is_allowed_host(host) {
            return (StatusCode::FORBIDDEN, "Forbidden host").into_response();
        }
    }

    let path = req.uri().path();
    let method = req.method();
    let is_oauth_callback = method == Method::GET && path == "/api/oauth/google/callback";

    // 2. Strict Origin allowlist — stops cross-site browser fetch/XHR & sandboxed `Origin: null`
    //    (Non-browser local clients like nocap CLI, curl, and URLSession omit Origin.)
    if let Some(origin) = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    {
        if !is_allowed_origin(origin) {
            return (StatusCode::FORBIDDEN, "Forbidden origin").into_response();
        }
    }

    // 3. Strict Sec-Fetch-Site check on `/api/*` and `/ws/*` — stops simple-request CSRF & cross-site WS hijacking
    if path.starts_with("/api/") || path.starts_with("/ws/") {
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

/// Serializes provider sync per account inside a spawned task so client disconnects never abort
/// mid-rotation, concurrent refreshes never race OAuth refresh tokens, and out-of-band OAuth
/// re-logins are never overwritten by stale in-flight syncs.
async fn sync_account_serialized(state: &AppState, account_id: &str) -> Option<AccountRecord> {
    let acc_lock = state.account_locks.lock_for_account(account_id).await;
    let store = Arc::clone(&state.store);
    let http = state.http.clone();
    let id = account_id.to_owned();
    tokio::spawn(async move {
        let _guard = acc_lock.lock().await;
        let mut acc = store.account_by_id(&id).await?;
        let pre_creds = acc.credentials.clone();
        providers::sync_account(&http, &mut acc).await;
        store
            .merge_sync_result_guarded(&acc, pre_creds.as_ref(), true)
            .await
            .ok()
            .flatten()
    })
    .await
    .ok()
    .flatten()
}

async fn refresh_all_accounts(state: &AppState) {
    {
        let _guard = state.antigravity_switch_lock.lock().await;
        providers::antigravity::refresh_active_local_email_cache().await;
    }
    for id in state.store.enabled_account_ids().await {
        let _ = sync_account_serialized(state, &id).await;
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

async fn build_dashboard_full(state: &AppState, lang: &str) -> DashboardResponse {
    let persisted = state.store.snapshot().await;
    let news_snap = state.news.read().await.clone();
    let mut dashboard = advisor::build_dashboard(&persisted, news_snap, lang);
    dashboard.service_status = state.service_status.read().await.clone();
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

async fn post_refresh_all(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    refresh_all_accounts(&state).await;
    let (latest_news, latest_status) = tokio::join!(
        news::fetch_news(&state.http),
        status::fetch_service_statuses(&state.http),
    );
    *state.news.write().await = latest_news;
    *state.service_status.write().await = latest_status;
    evaluate_notifications_now(&state).await;
    run_codex_auto_failover(&state).await;
    run_auto_start_5h_pass(&state).await;
    Json(build_dashboard_full(&state, lang).await)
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
            providers::sync_account(&state.http, &mut acc).await;
            found.push(acc);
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

async fn post_manual_account(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateManualAccountReq>,
) -> impl IntoResponse {
    let mut windows = Vec::new();
    if let Some(rem) = req.session_remaining {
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
    billing: Option<BillingInfo>,
    manual_banked_resets: Option<Vec<BankedResetCredit>>,
    /// Optional quick manual override for session/weekly remaining %
    session_remaining: Option<f64>,
    session_resets_at: Option<DateTime<Utc>>,
    weekly_remaining: Option<f64>,
    weekly_resets_at: Option<DateTime<Utc>>,
}

async fn patch_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<PatchAccountReq>,
) -> impl IntoResponse {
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
            if let Some(rem) = req.session_remaining {
                let r = rem.clamp(0.0, 100.0);
                if let Some(w) = acc
                    .windows
                    .iter_mut()
                    .find(|w| w.label.to_lowercase().contains("session") || w.window_seconds == Some(18000))
                {
                    w.remaining_percent = Some(r);
                    w.used_percent = Some(100.0 - r);
                    if req.session_resets_at.is_some() {
                        w.resets_at = req.session_resets_at;
                    }
                } else {
                    acc.windows.push(QuotaWindow {
                        id: "manual-session".into(),
                        label: "Session (5h)".into(),
                        remaining_percent: Some(r),
                        used_percent: Some(100.0 - r),
                        window_seconds: Some(18000),
                        resets_at: req.session_resets_at,
                        extra_note: None,
                    });
                }
                acc.last_synced_at = Some(Utc::now());
            }
            if let Some(rem) = req.weekly_remaining {
                let r = rem.clamp(0.0, 100.0);
                if let Some(w) = acc
                    .windows
                    .iter_mut()
                    .find(|w| w.label.to_lowercase().contains("weekly") || w.window_seconds == Some(604800))
                {
                    w.remaining_percent = Some(r);
                    w.used_percent = Some(100.0 - r);
                    if req.weekly_resets_at.is_some() {
                        w.resets_at = req.weekly_resets_at;
                    }
                } else {
                    acc.windows.push(QuotaWindow {
                        id: "manual-weekly".into(),
                        label: "Weekly (7d)".into(),
                        remaining_percent: Some(r),
                        used_percent: Some(100.0 - r),
                        window_seconds: Some(604800),
                        resets_at: req.weekly_resets_at,
                        extra_note: None,
                    });
                }
                acc.last_synced_at = Some(Utc::now());
            }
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

async fn delete_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.store.delete_account(&id).await {
        Ok(true) => StatusCode::OK.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    }
}

async fn post_refresh_one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    if sync_account_serialized(&state, &id).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    run_auto_start_5h_pass(&state).await;
    Json(build_dashboard_full(&state, lang).await).into_response()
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
    ("arc", "Arc", "/Applications/Arc.app"),
    ("dia", "Dia", "/Applications/Dia.app"),
    ("edge", "Microsoft Edge", "/Applications/Microsoft Edge.app"),
    ("zen", "Zen", "/Applications/Zen.app"),
];

fn normalize_browser_id(raw: &str) -> Option<&'static str> {
    let key = raw.trim().to_ascii_lowercase();
    KNOWN_BROWSERS
        .iter()
        .find(|(id, _, _)| *id == key)
        .map(|(id, _, _)| *id)
}

fn browser_app_name(id: &str) -> Option<&'static str> {
    let key = id.trim().to_ascii_lowercase();
    KNOWN_BROWSERS
        .iter()
        .find(|(bid, _, _)| *bid == key)
        .map(|(_, app_name, _)| *app_name)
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
        let app_name = browser_app_name(bid)
            .ok_or_else(|| format!("지원하지 않는 브라우저입니다: {bid}"))?;
        cmd.args(["-a", app_name, url]);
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

async fn post_probe_account_reset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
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
    tokio::task::spawn_blocking(move || {
        analytics::compute_usage_analytics_with_accounts(
            &persisted,
            range,
            monthly_usd,
            &provider_subs,
            &account_inputs,
        )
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

async fn post_activate_codex(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    match activate_codex_internal(&state, &id).await {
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

async fn start_idle_window(
    state: &AppState,
    account_id: &str,
    window_id: &str,
) -> Option<Result<(String, AccountRecord), String>> {
    let lock = state.account_locks.lock_for_account(account_id).await;
    let _guard = lock.lock().await;
    let mut acc = state.store.account_by_id(account_id).await?;
    if !providers::find_idle_5h_windows(&acc, Utc::now())
        .iter()
        .any(|(id, _)| id == window_id)
    {
        return None;
    }
    let previous = acc.credentials.clone();
    let result = providers::start_5h_window(&state.http, &mut acc, Some(window_id)).await;
    state
        .store
        .persist_rotated_credentials(account_id, previous.as_ref(), acc.credentials.as_ref())
        .await;
    Some(result.map(|via| (via, acc)))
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
        if !snapshot_acc.enabled {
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

        let candidate_windows = providers::find_idle_5h_windows(&snapshot_acc, now);
        if candidate_windows.is_empty() {
            continue;
        }

        for (win_id, win_label) in candidate_windows {
            let cooldown_key = format!("{}:{}", snapshot_acc.id, win_id);
            {
                let mut guard = state.auto_start_last.lock().await;
                if let Some(&not_before) = guard.get(&cooldown_key) {
                    if Utc::now() < not_before {
                        continue;
                    }
                }
                guard.insert(cooldown_key.clone(), Utc::now() + chrono::Duration::seconds(180));
            }

            let Some(start_res) = start_idle_window(state, &snapshot_acc.id, &win_id).await else {
                continue;
            };
            match start_res {
                Ok((via, mut acc)) => {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    if let Some(synced) = sync_account_serialized(state, &acc.id).await {
                        acc = synced;
                    }
                    // Absorb 2-3s upstream eventual-consistency lag if resets_at hasn't populated on first poll
                    let clock_started = acc
                        .windows
                        .iter()
                        .find(|w| w.id == win_id)
                        .and_then(|w| w.resets_at)
                        .is_some_and(|r| r > Utc::now());
                    if !clock_started {
                        tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                        if let Some(synced) = sync_account_serialized(state, &acc.id).await {
                            acc = synced;
                        }
                    }

                    let final_started = acc
                        .windows
                        .iter()
                        .find(|w| w.id == win_id)
                        .and_then(|w| w.resets_at)
                        .is_some_and(|r| r > Utc::now());
                    {
                        let mut guard = state.auto_start_last.lock().await;
                        let backoff = if final_started {
                            // `w.resets_at > now` already marks the window non-idle until exact expiry;
                            // keep only a 60s guard so early Banked/Global resets can immediately re-arm!
                            chrono::Duration::seconds(60)
                        } else {
                            // Upstream accepted ping without exposing a 5h resets_at timestamp -> back off 60m
                            chrono::Duration::minutes(60)
                        };
                        guard.insert(cooldown_key.clone(), Utc::now() + backoff);
                    }

                    if final_started && persisted.notifications.enabled {
                        let reset_str = acc
                            .windows
                            .iter()
                            .find(|w| w.id == win_id)
                            .and_then(|w| w.resets_at)
                            .map(|t| format!(" · {} 리셋 예정", advisor::format_local_reset_ko_en(t, true)))
                            .unwrap_or_default();
                        notifier::enqueue_notification(
                            &format!("⏱️ 5h 타이머 자동 시동 · {}", acc.provider.display_name()),
                            &format!(
                                "{} ({}) — {}으로 5시간 시계를 미리 시작했습니다{}",
                                acc.label, win_label, via, reset_str
                            ),
                            "open_dashboard",
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "5h auto-start failed for {} ({}): {}",
                        snapshot_acc.label,
                        win_label,
                        err
                    );
                    let mut guard = state.auto_start_last.lock().await;
                    guard.insert(cooldown_key, Utc::now() + chrono::Duration::seconds(120));
                }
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
    let acc_lock = state.account_locks.lock_for_account(&id).await;
    let _guard = acc_lock.lock().await;
    let Some(mut target) = state.store.account_by_id(&id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "계정을 찾을 수 없습니다" })),
        )
            .into_response();
    };

    let pre_creds = target.credentials.clone();
    let target_win_id = req_window_id.or_else(|| {
        providers::find_idle_5h_windows(&target, Utc::now())
            .into_iter()
            .next()
            .map(|(wid, _)| wid)
    });
    let target_win_label = target_win_id
        .as_deref()
        .and_then(|wid| target.windows.iter().find(|w| w.id == wid))
        .map(|w| w.label.clone())
        .unwrap_or_else(|| "Session (5h)".into());

    match providers::start_5h_window(&state.http, &mut target, target_win_id.as_deref()).await {
        Ok(via) => {
            if let Some(ref wid) = target_win_id {
                state
                    .auto_start_last
                    .lock()
                    .await
                    .insert(
                        format!("{}:{}", target.id, wid),
                        Utc::now() + chrono::Duration::seconds(60),
                    );
            }
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            providers::sync_account(&state.http, &mut target).await;
            let _ = state
                .store
                .merge_sync_result_guarded(&target, pre_creds.as_ref(), true)
                .await;
            drop(_guard);
            let dash = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "via": via,
                "window_label": target_win_label,
                "dashboard": dash,
            }))
            .into_response()
        }
        Err(e) => {
            state
                .store
                .persist_rotated_credentials(&id, pre_creds.as_ref(), target.credentials.as_ref())
                .await;
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    }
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
    let lower = error.to_ascii_lowercase();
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
    let active = providers::claude::read_active_local_full_identity();
    let mut outgoing_id = advisor::resolve_active_claude_account_id(&snapshot.accounts, &active);
    let live_local = providers::claude::read_local_auth_credentials_checked().await?;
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
    let profile = providers::claude::fetch_profile_for_account(http, &merged).await;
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
            "🎉 <b>nocap 텔레그램 연결 완료!</b>\n이제 글로벌 리셋 예고({tz}), 소진 1순위 변경, 5h 타이머, 에이전트 작업 완료 알림을 바로 받아보실 수 있습니다.\n\n{}",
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

    let cmd = text.split_whitespace().next().unwrap_or("");
    let cmd_base = cmd.split('@').next().unwrap_or(cmd);
    handle_telegram_command(state, token, chat_id, cmd_base).await;
}

async fn handle_telegram_command(
    state: &Arc<AppState>,
    token: &str,
    chat_id: i64,
    cmd: &str,
) {
    match cmd {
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
                if !acc.enabled {
                    continue;
                }
                for (wid, wlabel) in providers::find_idle_5h_windows(&acc, now) {
                    let Some(result) = start_idle_window(state, &acc.id, &wid).await else {
                        continue;
                    };
                    match result {
                        Ok((via, _)) => {
                            state
                                .auto_start_last
                                .lock()
                                .await
                                .insert(format!("{}:{}", acc.id, wid), now);
                            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                            let _ = sync_account_serialized(state, &acc.id).await;
                            started.push(format!("• {} ({}) — {}", acc.label, wlabel, via));
                        }
                        Err(e) => {
                            errors.push(format!("• {} ({}): {}", acc.label, wlabel, e));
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
/start5h — ⏱️ 유휴 5시간 타이머 즉시 시동\n\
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
mod account_switch_tests {
    use super::*;
    use serde_json::json;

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
        assert!(!is_auth_error("HTTP 429"));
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
}
