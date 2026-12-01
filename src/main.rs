mod advisor;
mod analytics;
mod mcp;
mod models;
mod news;
mod notifier;
mod oauth;
mod providers;
mod sessions;
mod setup;
mod status;
mod store;
mod updater;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{Method, StatusCode},
    response::{Html, IntoResponse},
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Local, Timelike, Utc};
use models::*;
use notifier::Notifier;
use oauth::OAuthManager;
use reqwest::Client;
use serde::Deserialize;
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc};
use store::Store;
use tokio::sync::RwLock;
use tower_http::{
    cors::{Any, CorsLayer},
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
    auto_start_last: tokio::sync::Mutex<HashMap<String, DateTime<Utc>>>,
    web_dist: Option<PathBuf>,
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
                        "--refresh" | "-r" => {
                            refresh = true;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
                mcp::run_cli_cook(task, full, refresh, &lang).await;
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

    // Bind port 4747 IMMEDIATELY (0ms) so cold reboots / slow Wi-Fi never block the UI or menu bar!
    let state = Arc::new(AppState {
        store,
        http,
        news: RwLock::new(NewsSnapshot::default()),
        service_status: RwLock::new(Vec::new()),
        oauth,
        notifier: Arc::new(Notifier::new()),
        updater: Arc::new(updater::UpdateManager::new()),
        auto_start_last: tokio::sync::Mutex::new(HashMap::new()),
        web_dist: web_dist.clone(),
    });

    // Background auto-update check (15s after boot, then every 6 hours)
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            loop {
                let notify_on = st.store.snapshot().await.notifications.enabled;
                st.updater.run_background_check(&st.http, notify_on).await;
                tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    // Background local reset-timer watcher (runs every 15s using cached resets_at — ZERO API calls!)
    // Fires depleted waiting countdowns (60m/30m/15m/5m/1m/done) and unused-quota evaporation warnings,
    // and triggers a single refresh right after a depleted window finishes resetting.
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                ticker.tick().await;
                let persisted = st.store.snapshot().await;
                let upcoming = st.news.read().await.upcoming_resets.clone();
                let to_refresh = st
                    .notifier
                    .evaluate_reset_timers(&persisted.accounts, &upcoming, &persisted.notifications)
                    .await;
                if !to_refresh.is_empty() {
                    let st_ref = Arc::clone(&st);
                    tokio::spawn(async move {
                        // Brief grace delay so upstream servers flip 0% -> 100% before refreshing
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        for acc_id in to_refresh {
                            let snap = st_ref.store.snapshot().await;
                            if let Some(mut acc) = snap.accounts.into_iter().find(|a| a.id == acc_id) {
                                providers::sync_account(&st_ref.http, &mut acc).await;
                                let _ = st_ref.store.upsert_account(acc).await;
                            }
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

    // Background startup: initial news fetch + non-intrusive local discovery + quota sync
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let initial_news = news::fetch_news(&st.http).await;
            *st.news.write().await = initial_news;

            let discovered = providers::discover_local_accounts(&st.http, false).await;
            let existing = st.store.snapshot().await;
            for acc in discovered {
                if !existing.accounts.iter().any(|a| accounts_match(a, &acc)) {
                    let _ = st.store.upsert_account(acc).await;
                }
            }
            // Refresh all existing accounts once, then evaluate alerts & idle 5h auto-start
            refresh_all_accounts(&st).await;
            evaluate_notifications_now(&st).await;
            run_auto_start_5h_pass(&st).await;
        });
    }

    // Periodic background refresh using user-configured interval (default 10m; 5/10/15/30m in Settings)
    {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let mins = match st.store.snapshot().await.sync_interval_mins {
                    5 | 10 | 15 | 30 => st.store.snapshot().await.sync_interval_mins,
                    _ => 10,
                };
                tokio::time::sleep(std::time::Duration::from_secs(u64::from(mins) * 60)).await;
                let (_, latest_news, latest_status) = tokio::join!(
                    refresh_all_accounts(&st),
                    news::fetch_news(&st.http),
                    status::fetch_service_statuses(&st.http),
                );
                *st.news.write().await = latest_news;
                *st.service_status.write().await = latest_status;
                evaluate_notifications_now(&st).await;
                run_auto_start_5h_pass(&st).await;
            }
        });
    }

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers(Any);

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
        .route("/accounts/{id}/start-5h", post(post_start_5h_window))
        .route(
            "/accounts/{id}/banked-resets/{credit_id}/use",
            post(post_use_banked_reset),
        )
        .route("/analytics", get(get_analytics))
        .route("/status", get(get_service_status))
        .route("/prefs", patch(patch_prefs))
        .route("/auto-start-5h", patch(patch_auto_start_5h))
        .route("/news/refresh", post(post_refresh_news))
        .route("/promos", post(post_promo))
        .route("/promos/{id}", delete(delete_promo))
        .route("/notifications", patch(patch_notifications))
        .route("/notifications/test", post(post_test_notification))
        .route("/notifications/drain", get(get_drain_notifications))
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
        .route("/setup/status", get(get_setup_status))
        .route("/setup/open-settings", post(post_open_settings))
        .route("/setup/install-cli", post(post_install_cli))
        .route("/setup/autostart", post(post_set_launch_at_login))
        .route("/setup/app-ax", post(post_parent_app_ax))
        .route("/update/status", get(get_update_status))
        .route("/update/check", get(get_update_check))
        .route("/update/apply", post(post_update_apply))
        .route("/update/prefs", patch(patch_update_prefs));

    let mut app = Router::new()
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

    let addr = SocketAddr::from(([127, 0, 0, 1], 4747));
    tracing::info!("nocap running at http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("failed to bind 127.0.0.1:4747");
    axum::serve(listener, app).await.expect("server error");
}

async fn no_cache_html_middleware(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_owned();
    let mut resp = next.run(req).await;
    if path == "/" || path.ends_with(".html") || !path.starts_with("/assets/") {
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

async fn refresh_all_accounts(state: &AppState) {
    let snapshot = state.store.snapshot().await;
    for mut acc in snapshot.accounts {
        if !acc.enabled {
            continue;
        }
        providers::sync_account(&state.http, &mut acc).await;
        let _ = state.store.upsert_account(acc).await;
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
    let persisted = state.store.snapshot().await;
    let dash = build_dashboard_full(state, "ko").await;
    state.notifier.evaluate(&dash, &persisted.notifications).await;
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
    let discovered = providers::discover_local_accounts(&state.http, include_keychain).await;
    let existing = state.store.snapshot().await;
    let mut added = 0usize;
    let mut updated = 0usize;

    for mut acc in discovered {
        if let Some(prev) = existing.accounts.iter().find(|a| accounts_match(a, &acc)) {
            if prev.id != acc.id && prev.source == AccountSource::OAuth {
                let mut existing_oauth = prev.clone();
                providers::sync_account(&state.http, &mut existing_oauth).await;
                let _ = state.store.upsert_account(existing_oauth).await;
                updated += 1;
                continue;
            }
            // Preserve user billing, label, native note, manual banked resets
            acc.id = prev.id.clone();
            acc.billing = prev.billing.clone();
            acc.manual_banked_resets = prev.manual_banked_resets.clone();
            if !prev.label.is_empty() && prev.label != "Claude 로컬 계정" {
                acc.label = prev.label.clone();
            }
            if prev.native_app_note.is_some() {
                acc.native_app_note = prev.native_app_note.clone();
            }
            let _ = state.store.upsert_account(acc).await;
            updated += 1;
        } else {
            let _ = state.store.upsert_account(acc).await;
            added += 1;
        }
    }

    Json(serde_json::json!({
        "added": added,
        "updated": updated,
        "dashboard": build_dashboard_full(&state, lang).await,
    }))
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
            if let Some(tags) = req.task_tags {
                acc.task_tags = tags;
            }
            if let Some(e) = req.enabled {
                acc.enabled = e;
            }
            if let Some(b) = req.billing {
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
    let snap = state.store.snapshot().await;
    let Some(mut acc) = snap.accounts.into_iter().find(|a| a.id == id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    providers::sync_account(&state.http, &mut acc).await;
    let _ = state.store.upsert_account(acc).await;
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

#[derive(Deserialize)]
struct OpenBrowserReq {
    browser: String, // "firefox" | "chrome" | "default"
}

async fn post_oauth_open_browser(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<OpenBrowserReq>,
) -> impl IntoResponse {
    let Some(session) = state.oauth.get(&id).await else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "OAuth 세션 없음" }))).into_response();
    };
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    match req.browser.as_str() {
        "firefox" => {
            cmd.args(["-a", "Firefox", &session.auth_url]);
        }
        "chrome" => {
            cmd.args(["-a", "Google Chrome", &session.auth_url]);
        }
        _ => {
            cmd.arg(&session.auth_url);
        }
    }
    match cmd.status().await {
        Ok(s) if s.success() => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Ok(s) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("브라우저 실행 실패 (exit {s})") })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("브라우저 실행 오류: {e}") })),
        )
            .into_response(),
    }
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
        return Html(strip_http_header(&oauth::callback_html(false, &err)));
    };
    let Some(st) = params.get("state") else {
        return Html(strip_http_header(&oauth::callback_html(
            false,
            "state 파라미터가 누락되었습니다",
        )));
    };
    match state
        .oauth
        .complete_google_callback(code, st, &state.store, &state.http)
        .await
    {
        Ok(acc) => Html(strip_http_header(&oauth::callback_html(
            true,
            &format!("Antigravity 계정({})이 연결되었습니다! 대시보드로 돌아가세요.", acc.label),
        ))),
        Err(e) => Html(strip_http_header(&oauth::callback_html(
            false,
            &format!("Antigravity 연결 실패: {e}"),
        ))),
    }
}

fn strip_http_header(raw: &str) -> String {
    raw.split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_else(|| raw.to_owned())
}

#[derive(Deserialize, Default)]
struct SessionsQuery {
    limit: Option<usize>,
}

async fn get_sessions(Query(q): Query<SessionsQuery>) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(40).clamp(1, 100);
    let list = tokio::task::spawn_blocking(move || sessions::list_unified_sessions(limit))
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
    let snap = state.store.snapshot().await;
    Json(serde_json::json!({
        "ok": true,
        "menu_bar_mode": snap.menu_bar_mode,
        "sync_interval_mins": snap.sync_interval_mins,
    }))
    .into_response()
}

async fn get_service_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let items = status::fetch_service_statuses(&state.http).await;
    *state.service_status.write().await = items.clone();
    Json(items)
}

async fn get_analytics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let persisted = state.store.snapshot().await;
    let news_snap = state.news.read().await.clone();
    let dash = advisor::build_dashboard(&persisted, news_snap, "en");
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / 1400.0);
    let mut provider_subs: HashMap<ProviderKind, f64> = HashMap::new();
    let mut account_weekly_caps: HashMap<String, (ProviderKind, u64)> = HashMap::new();
    for acc in &dash.accounts {
        if !acc.enabled {
            continue;
        }
        account_weekly_caps.insert(
            acc.id.clone(),
            (acc.provider, acc.token_estimate.weekly_capacity_tokens),
        );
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
    }
    let data = tokio::task::spawn_blocking(move || {
        analytics::compute_usage_analytics(
            &persisted,
            monthly_usd,
            &provider_subs,
            &account_weekly_caps,
        )
    })
    .await
    .unwrap_or_else(|_| analytics::UsageAnalytics {
        generated_at: Utc::now(),
        period_days: 30,
        total_tokens_30d: 0,
        api_equivalent_usd_30d: 0.0,
        monthly_subscription_usd: monthly_usd,
        roi_multiplier: None,
        net_savings_usd: -monthly_usd,
        total_sessions_30d: 0,
        remote_tokens_30d: 0,
        remote_api_usd_30d: 0.0,
        by_provider: vec![],
        top_projects: vec![],
        top_models: vec![],
        daily_14d: vec![],
    });
    Json(data)
}

async fn post_activate_codex(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    let snapshot = state.store.snapshot().await;

    // 1. Before overwriting ~/.codex/auth.json, preserve the currently active local account's
    //    full tokens inside nocap's vault so switching back later always works seamlessly!
    if let Some(live_creds) = providers::codex::read_local_auth_credentials() {
        if let Some(live_aid) = live_creds.external_account_id.as_deref() {
            if let Some(mut cur_acc) = snapshot
                .accounts
                .iter()
                .find(|a| {
                    a.provider == ProviderKind::Codex
                        && a.credentials
                            .as_ref()
                            .and_then(|c| c.external_account_id.as_deref())
                            == Some(live_aid)
                })
                .cloned()
            {
                let mut merged = cur_acc.credentials.clone().unwrap_or(live_creds.clone());
                if merged.refresh_token.as_deref().unwrap_or("").is_empty() {
                    merged.refresh_token = live_creds.refresh_token;
                }
                if merged.id_token.as_deref().unwrap_or("").is_empty() {
                    merged.id_token = live_creds.id_token;
                }
                if let Some(at) = live_creds.access_token {
                    merged.access_token = Some(at);
                }
                cur_acc.credentials = Some(merged);
                let _ = state.store.upsert_account(cur_acc).await;
            }
        }
    }

    // 2. Locate target Codex account and ensure its OAuth token is fresh
    let snapshot = state.store.snapshot().await;
    let Some(mut target) = snapshot
        .accounts
        .into_iter()
        .find(|a| a.id == id && a.provider == ProviderKind::Codex)
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Codex 계정을 찾을 수 없습니다" })),
        )
            .into_response();
    };

    // Sync target first if OAuth or if it has a preserved refresh_token so access_token is fresh
    let has_refresh = target
        .credentials
        .as_ref()
        .and_then(|c| c.refresh_token.as_deref())
        .is_some_and(|s| !s.is_empty());
    if target.source == AccountSource::OAuth || has_refresh {
        providers::sync_account(&state.http, &mut target).await;
        let _ = state.store.upsert_account(target.clone()).await;
    }

    match providers::codex::activate_local_account(&target) {
        Ok(()) => {
            let (daemon_restarted, daemon_note) = match providers::codex::restart_local_daemon().await {
                Ok(restarted) => (restarted, None),
                Err(e) => (false, Some(e)),
            };
            let dash = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "activated_label": target.label,
                "daemon_restarted": daemon_restarted,
                "daemon_note": daemon_note,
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

async fn post_use_banked_reset(
    State(state): State<Arc<AppState>>,
    Path((id, credit_id)): Path<(String, String)>,
    Query(q): Query<LangQuery>,
) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en");
    let snapshot = state.store.snapshot().await;
    let Some(mut target) = snapshot.accounts.into_iter().find(|a| {
        a.id == id && matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)
    }) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "지원하는 계정을 찾을 수 없습니다" })),
        )
            .into_response();
    };

    let redeem_res = match target.provider {
        ProviderKind::Codex => {
            providers::codex::consume_reset_credit(&state.http, &mut target, &credit_id).await
        }
        ProviderKind::Claude => {
            providers::claude::consume_reset_credit(&state.http, &mut target, &credit_id).await
        }
        ProviderKind::Antigravity => Err("Antigravity는 리셋권 발동을 지원하지 않습니다".into()),
    };

    match redeem_res {
        Ok(outcome) => {
            // Immediately refresh account quotas & remaining credits after redeeming
            providers::sync_account(&state.http, &mut target).await;
            let _ = state.store.upsert_account(target).await;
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

fn in_active_hours(hour: u8, start: u8, end: u8) -> bool {
    if start == end {
        return true;
    }
    if start < end {
        hour >= start && hour < end
    } else {
        hour >= start || hour < end
    }
}

async fn run_auto_start_5h_pass(state: &Arc<AppState>) {
    let persisted = state.store.snapshot().await;
    let cfg = &persisted.auto_start_5h;
    if !cfg.enabled {
        return;
    }
    let now_local_hour = Local::now().hour() as u8;
    if !in_active_hours(now_local_hour, cfg.active_start_hour, cfg.active_end_hour) {
        return;
    }

    let now = Utc::now();
    for mut acc in persisted.accounts {
        if !acc.enabled {
            continue;
        }
        let provider_on = match acc.provider {
            ProviderKind::Claude => cfg.claude,
            ProviderKind::Antigravity => cfg.antigravity,
            ProviderKind::Codex => cfg.codex,
        };
        if !provider_on {
            continue;
        }

        let idle_windows = providers::find_idle_5h_windows(&acc, now);
        if idle_windows.is_empty() {
            continue;
        }

        for (win_id, win_label) in idle_windows {
            let cooldown_key = format!("{}:{}", acc.id, win_id);
            {
                let mut guard = state.auto_start_last.lock().await;
                if let Some(last) = guard.get(&cooldown_key) {
                    if (now - *last).num_minutes() < 270 {
                        continue;
                    }
                }
                guard.insert(cooldown_key.clone(), now);
            }

            tracing::info!(
                "Auto-starting idle 5h window: {} [{} / {}]",
                acc.label,
                acc.provider.display_name(),
                win_label
            );

            match providers::start_5h_window(&state.http, &mut acc, Some(&win_id)).await {
                Ok(via) => {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    providers::sync_account(&state.http, &mut acc).await;
                    let _ = state.store.upsert_account(acc.clone()).await;

                    if persisted.notifications.enabled {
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
                    tracing::warn!("5h auto-start failed for {} ({}): {}", acc.label, win_label, err);
                    let mut guard = state.auto_start_last.lock().await;
                    guard.insert(cooldown_key, now - chrono::Duration::minutes(240));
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
    let snapshot = state.store.snapshot().await;
    let Some(mut target) = snapshot.accounts.into_iter().find(|a| a.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "계정을 찾을 수 없습니다" })),
        )
            .into_response();
    };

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
                    .insert(format!("{}:{}", target.id, wid), Utc::now());
            }
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            providers::sync_account(&state.http, &mut target).await;
            let _ = state.store.upsert_account(target).await;
            let dash = build_dashboard_full(&state, lang).await;
            Json(serde_json::json!({
                "ok": true,
                "via": via,
                "window_label": target_win_label,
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
