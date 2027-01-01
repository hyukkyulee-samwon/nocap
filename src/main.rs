// A downstream command such as head can close either pipe. Keep diagnostics
// best-effort, and report a broken stdout like a command terminated by SIGPIPE.
fn cli_io_error(error: std::io::Error) -> ! {
    use std::io::Write as _;
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        std::process::exit(141);
    }
    let _ = writeln!(std::io::stderr(), "nocap: {error}");
    std::process::exit(1);
}

fn cli_output(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    if let Err(error) = std::io::stdout().write_fmt(args) { cli_io_error(error); }
}

macro_rules! cli_println {
    ($($arg:tt)*) => { $crate::cli_output(format_args!("{}\n", format_args!($($arg)*))) };
}

macro_rules! cli_eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

#[cfg(target_os = "macos")]
mod desktop_server;
mod advisor; mod analytics; mod api_credits; mod bots; mod chat_api; mod harness;
mod local_isolation; mod mcp; mod models; mod news; mod notifier;
mod peers;
mod oauth; mod perks; mod providers; mod recap; mod recovery; mod relay; mod remote; mod routing; mod session_rich; mod sessions;
mod setup; mod status; mod store; mod telegram; mod updater; mod vault;

use mcp::bots_client;

use axum::{
    Json, Router, body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse},
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Utc};
use models::*;
use notifier::Notifier;
use oauth::OAuthManager;
use providers::find_idle_5h_windows as startable_5h_windows;
use reqwest::Client;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr, path::PathBuf,
    sync::{Arc, Mutex as StdMutex, OnceLock, atomic::{AtomicU64, AtomicUsize, Ordering}},
    time::{Duration, Instant},
};
use store::Store;
use tokio::sync::{Mutex, RwLock};
use tower_http::{cors::{AllowOrigin, CorsLayer}, services::{ServeDir, ServeFile}};

type Resp = axum::response::Response;

fn shared_http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(providers::build_http_client)
}

fn server_port() -> u16 {
    api_credits::server_port()
}

#[derive(Clone)]
struct CachedEntry { etag: HeaderValue, body: Bytes, content_type: &'static str, built_at: Instant, gen_key: u64 }

#[derive(Default)]
struct ReadCache(StdMutex<HashMap<String, CachedEntry>>);

impl ReadCache {
    fn get(&self, key: &str, gen_key: u64, ttl: Duration) -> Option<CachedEntry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
            .get(key).filter(|e| e.gen_key == gen_key && e.built_at.elapsed() < ttl).cloned()
    }

    fn put(&self, key: String, gen_key: u64, content_type: &'static str, body: Bytes) -> CachedEntry {
        let mut h = 0xcbf29ce484222325_u64;
        for &b in &body { h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3); }
        let etag = HeaderValue::from_str(&format!("W/\"{gen_key:x}-{:x}-{h:x}\"", body.len()))
            .unwrap_or_else(|_| HeaderValue::from_static("W/\"0\""));
        let entry = CachedEntry { etag, body, content_type, built_at: Instant::now(), gen_key };
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 64 {
            map.retain(|_, v| v.built_at.elapsed() < Duration::from_secs(120));
            if map.len() >= 64 { map.clear(); }
        }
        map.insert(key, entry.clone());
        entry
    }

    fn invalidate_prefix(&self, prefix: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|k, _| !k.starts_with(prefix));
    }
}

#[optimize(speed)]
fn etag_matches(headers: &HeaderMap, current: &HeaderValue) -> bool {
    let Ok(cur) = current.to_str() else { return false };
    let cur_tag = cur.trim_prefix("W/");
    headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|raw| {
        raw.split(',').any(|p| { let t = p.trim(); t == "*" || t.trim_prefix("W/") == cur_tag })
    })
}

fn respond_cached(entry: CachedEntry, headers: &HeaderMap) -> Resp {
    let cc = HeaderValue::from_static("no-cache");
    if etag_matches(headers, &entry.etag) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, entry.etag), (header::CACHE_CONTROL, cc)]).into_response();
    }
    (StatusCode::OK, [(header::CONTENT_TYPE, HeaderValue::from_static(entry.content_type)), (header::ETAG, entry.etag), (header::CACHE_CONTROL, cc)], entry.body).into_response()
}

#[inline]
async fn cached_get<F, Fut>(state: &AppState, headers: &HeaderMap, key: String, ver: impl Fn(&AppState) -> u64, ttl: Duration, build: F) -> Resp
where F: FnOnce() -> Fut, Fut: std::future::Future<Output = (&'static str, Bytes)> {
    let gen_key = ver(state);
    if let Some(hit) = state.read_cache.get(&key, gen_key, ttl) { return respond_cached(hit, headers); }
    let (ct, body) = build().await;
    respond_cached(state.read_cache.put(key, gen_key, ct, body), headers)
}

#[inline]
#[optimize(speed)]
fn mix_gen(parts: &[u64]) -> u64 {
    parts.iter().fold(0x9e3779b97f4a7c15_u64, |h, &p| h ^ p.wrapping_add(0x9e3779b97f4a7c15).wrapping_add(h << 6).wrapping_add(h >> 2))
}

struct AppState {
    store: Arc<Store>,
    api_credits: Arc<api_credits::ApiCreditsManager>,
    http: Client,
    news: RwLock<NewsSnapshot>,
    news_gen: AtomicU64,
    service_status: RwLock<Vec<ServiceStatusItem>>,
    status_gen: AtomicU64,
    status_updated_at: StdMutex<Option<Instant>>,
    status_fetch_lock: Mutex<()>,
    oauth: Arc<OAuthManager>,
    recent_oauth: RecentOAuthSessions,
    notifier: Arc<Notifier>,
    notification_history: Arc<notifier::NotificationHistoryStore>,
    updater: Arc<updater::UpdateManager>,
    harness: harness::HarnessManager,
    bots: Arc<bots::BotManager>,
    remote: Arc<remote::RemoteGateway>,
    notification_settings_lock: Mutex<()>,
    account_locks: AccountLocks,
    sync_inflight: Arc<InflightSyncs>,
    sync_attempts: Arc<StdMutex<HashMap<String, SyncTime>>>,
    limit_tx: [tokio::sync::watch::Sender<Option<LimitSignal>>; 3],
    switch_locks: [Arc<Mutex<()>>; 3],
    switch_checks: Arc<[tokio::sync::Notify; 3]>,
    limit_marks: StdMutex<Vec<LimitMark>>,
    auto_start_pass_lock: Mutex<()>,
    auto_start_last: Mutex<HashMap<String, (DateTime<Utc>, u32)>>,
    auto_redeem_pass_lock: Mutex<()>,
    auto_redeem_state: Mutex<HashMap<String, AutoRedeemAttempt>>,
    auto_redeem_gen: AtomicU64,
    auto_redeem_last: StdMutex<Option<RedeemAttemptRecord>>,
    last_full_refresh: Mutex<(tokio::time::Instant, DateTime<Utc>)>,
    stopping: std::sync::atomic::AtomicBool,
    login_writes: RwLock<()>,
    failover_suggested: Mutex<HashMap<ProviderKind, Suggestion>>,
    active_proxy_requests: Arc<AtomicUsize>,
    telegram_last_error: RwLock<Option<String>>,
    // Serialize pairing, preference changes and disconnect from reading the settings through saving them.
    telegram_pairing: Mutex<bool>,
    telegram_pairing_nonce: RwLock<Option<(String, DateTime<Utc>)>>,
    telegram_wake: tokio::sync::Notify,
    web_dist: Option<PathBuf>,
    read_cache: ReadCache,
}

#[derive(Default)]
struct AccountLocks(Mutex<HashMap<String, Arc<Mutex<()>>>>);

impl AccountLocks {
    async fn lock_for_account(&self, id: &str) -> Arc<Mutex<()>> {
        Arc::clone(self.0.lock().await.entry(id.to_owned()).or_default())
    }
    async fn remove(&self, id: &str) { self.0.lock().await.remove(id); }
}

type InflightSyncOutcome = (providers::SyncMode, bool, Option<AccountRecord>);
type InflightSyncRx = tokio::sync::watch::Receiver<Option<InflightSyncOutcome>>;

#[derive(Default)]
struct InflightSyncs(StdMutex<HashMap<String, InflightSyncRx>>);

struct InflightSyncGuard { map: Arc<InflightSyncs>, account_id: String }
impl Drop for InflightSyncGuard {
    fn drop(&mut self) { self.map.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.account_id); }
}

enum InflightSlot {
    Joined(InflightSyncRx),
    Leader(tokio::sync::watch::Sender<Option<InflightSyncOutcome>>, InflightSyncGuard),
}

impl InflightSyncs {
    fn acquire_or_join(self: &Arc<Self>, id: &str) -> InflightSlot {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rx) = g.get(id) { return InflightSlot::Joined(rx.clone()); }
        let (tx, rx) = tokio::sync::watch::channel(None);
        g.insert(id.to_owned(), rx);
        InflightSlot::Leader(tx, InflightSyncGuard { map: Arc::clone(self), account_id: id.to_owned() })
    }
}

fn err(status: StatusCode, msg: impl serde::Serialize) -> Resp { (status, Json(serde_json::json!({ "error": msg }))).into_response() }
fn tr<'a>(lang: &str, en: &'a str, ko: &'a str) -> &'a str { if lang == "ko" { ko } else { en } }
fn query_bool(v: Option<&str>) -> bool { matches!(v, Some("1" | "true" | "yes")) }
fn ok_or_err<T: serde::Serialize, E: serde::Serialize>(res: Result<T, E>, fail: StatusCode) -> Resp {
    match res { Ok(v) => Json(v).into_response(), Err(e) => err(fail, e) }
}
fn bool_status_resp(res: Result<bool, String>) -> Resp {
    match res { Ok(true) => StatusCode::OK.into_response(), Ok(false) => StatusCode::NOT_FOUND.into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e) }
}
#[derive(serde::Serialize)]
struct WithDashboard { #[serde(flatten)] body: serde_json::Value, dashboard: DashboardOut }
async fn with_dashboard(state: &AppState, lang: &str, body: serde_json::Value) -> Resp {
    Json(WithDashboard { body, dashboard: build_dashboard_full(state, lang).await }).into_response()
}
async fn with_api_status(state: &AppState, lang: &str, mut body: serde_json::Value) -> Resp {
    state.bots.notify_quota_updated();
    state.read_cache.invalidate_prefix("api-credits");
    body["status"] = serde_json::json!(build_api_credits_status(state).await);
    with_dashboard(state, lang, body).await
}

impl AppState {
    fn language(&self) -> &'static str { if self.notifier.ko.load(Ordering::Relaxed) { "ko" } else { "en" } }

    async fn current_pairing_nonce(&self) -> Option<String> {
        let now = Utc::now();
        self.telegram_pairing_nonce.read().await.as_ref().filter(|(_, exp)| *exp > now).map(|(n, _)| n.clone())
    }
    async fn set_news(&self, snap: NewsSnapshot) {
        *self.news.write().await = snap;
        self.news_gen.fetch_add(1, Ordering::Release);
    }
    async fn set_service_status(&self, items: Vec<ServiceStatusItem>) {
        *self.service_status.write().await = items;
        *self.status_updated_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.status_gen.fetch_add(1, Ordering::Release);
    }
    fn bump_auto_redeem_gen(&self) { self.auto_redeem_gen.fetch_add(1, Ordering::Release); }
    fn record_redeem_attempt(&self, record: RedeemAttemptRecord) {
        *self.auto_redeem_last.lock().unwrap_or_else(|e| e.into_inner()) = Some(record);
        self.bump_auto_redeem_gen();
    }
    fn dashboard_gen(&self) -> u64 {
        mix_gen(&[self.store.generation(), self.news_gen.load(Ordering::Acquire), self.status_gen.load(Ordering::Acquire), self.auto_redeem_gen.load(Ordering::Acquire), self.notification_history.generation(), self.bots.generation()])
    }
}

struct AppBotHost {
    store: Arc<Store>,
    mobile_alerts: Arc<harness::mobile_alerts::MobileAlertBus>,
    state: OnceLock<std::sync::Weak<AppState>>,
}

impl bots::BotHost for AppBotHost {
    fn report_login_limit(&self, provider: ProviderKind, id: &str, model: Option<&str>) {
        if let Some(state) = self.state.get().and_then(std::sync::Weak::upgrade) {
            report_login_meter(&state, provider, id, None, model, None);
        }
    }

    fn store_snapshot(&self) -> bots::BoxFuture<'_, Arc<PersistedStore>> {
        Box::pin(async move { self.store.snapshot_arc().await })
    }
    fn refresh_account_quota<'a>(&'a self, account_id: &'a str) -> bots::BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(st) = self.state.get().and_then(std::sync::Weak::upgrade) {
                let _ = sync_account_serialized_with_mode(&st, account_id, providers::SyncMode::Reset).await;
            }
        })
    }
    fn news_snapshot(&self) -> bots::BoxFuture<'_, NewsSnapshot> {
        Box::pin(async move {
            if let Some(st) = self.state.get().and_then(std::sync::Weak::upgrade) {
                st.news.read().await.clone()
            } else {
                NewsSnapshot::default()
            }
        })
    }
    fn api_credit_summaries(&self, now: DateTime<Utc>) -> bots::BoxFuture<'_, Vec<ApiCreditAccountSummary>> {
        Box::pin(async move {
            let snap = self.store.snapshot_arc().await;
            api_credits::build_credit_pool(&snap, now).into_iter().map(|p| ApiCreditAccountSummary {
                is_active_api_credit: snap.active_api_accounts.get(&p.provider).map(String::as_str) == Some(p.account_id.as_str()),
                account_id: p.account_id, provider: p.provider, has_key: p.has_key, has_admin_key: p.has_admin_key,
                monthly_allowance_usd: p.monthly_allowance_usd, spent_usd: p.spent_usd, remaining_usd: p.remaining_usd,
                balance_source: p.balance_source, live_synced_at: p.live_synced_at, resets_monthly: p.resets_monthly,
                next_expiry_iso: p.next_expiry_iso, days_until_expiry: p.days_until_expiry,
                exhausted: p.exhausted, over_allowance: p.over_allowance, verified_models: p.verified_models,
            }).collect()
        })
    }
    fn notify_bot_event(&self, provider: Option<ProviderKind>, title: &str, body: &str, action: &str) {
        notifier::enqueue_notification(title, body, action);
        let bot_id = action.strip_prefix("bot_run_done:").and_then(|s| s.split(':').next()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        self.mobile_alerts.publish(
            chat_protocol::MobileAlertCategory::SessionDone,
            provider.map(chat_api::map_provider),
            title,
            body,
            chat_protocol::MobileAlertTarget::Bots { bot_id, needs_you_id: None },
        );
    }
    fn notify_needs_you(&self, item: &bots::NeedsYouItem) {
        let title = format!("Needs You · {}", item.bot_name);
        let body = format!("{}\n{}", item.title, item.summary);
        let action = format!("bot_needs_you:{}", item.id);
        notifier::enqueue_notification(&title, &body, &action);
        self.mobile_alerts.publish(
            chat_protocol::MobileAlertCategory::ApprovalNeeded,
            Some(chat_api::map_provider(item.provider)),
            &title,
            &item.title,
            chat_protocol::MobileAlertTarget::Bots {
                bot_id: Some(item.bot_id.clone()),
                needs_you_id: Some(item.id.clone()),
            },
        );
    }
    fn retract_needs_you(&self, item_id: &str) {
        notifier::retract_pending_notifications(&format!("bot_needs_you:{item_id}"));
        self.mobile_alerts.retract_needs_you(item_id);
    }
}

#[derive(Default)]
struct RecentOAuthSessions(StdMutex<Vec<(String, Instant)>>);

impl RecentOAuthSessions {
    const MAX_AGE: Duration = Duration::from_secs(600);

    fn track(&self, id: String) {
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        recent.retain(|(_, expires)| *expires > now);
        recent.push((id, now + Self::MAX_AGE));
    }

    fn has_waiting_session(&self, oauth: &OAuthManager) -> bool {
        use futures_util::FutureExt;
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        // The updater callback is synchronous. Treat a contended session read as busy.
        recent.retain(|(id, expires)| {
            *expires > now && match oauth.get(id).now_or_never() {
                Some(view) => view.is_some_and(|v| matches!(v.status, oauth::OAuthStatus::Waiting)),
                None => true,
            }
        });
        !recent.is_empty()
    }
}

/// Keep updates from interrupting agent turns, bot runs, proxy requests, or OAuth logins.
fn has_active_work(state: &AppState) -> bool {
    state.active_proxy_requests.load(Ordering::Relaxed) > 0
        || state.harness.active_turn_count() > 0
        || state.bots.has_active_work()
        || state.recent_oauth.has_waiting_session(&state.oauth)
}

struct ActiveRequestGuard(Arc<AtomicUsize>);
impl ActiveRequestGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self { counter.fetch_add(1, Ordering::Relaxed); Self(Arc::clone(counter)) }
}
impl Drop for ActiveRequestGuard {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::Relaxed); }
}

fn parse_perks_args(args: &[String]) -> Result<(Option<&'static str>, bool, &str), &'static str> {
    let (mut country, mut json, mut lang, mut it) = (None, false, "en", args.iter().map(String::as_str));
    while let Some(flag) = it.next() {
        match flag {
            "-h" | "--help" => return Err("HELP"),
            "--country" => country = Some(perks::normalize_country_code(it.next().ok_or("--country requires a country code")?).ok_or("Unsupported country code")?),
            "--json" => json = true,
            "--lang" => lang = it.next().filter(|l| matches!(*l, "ko" | "en")).ok_or("--lang requires ko or en")?,
            _ => return Err("Unexpected argument. Usage: nocap perks [--country CODE] [--json] [--lang ko|en]"),
        }
    }
    Ok((country, json, lang))
}

fn cli_language(option: Option<&str>, nocap: Option<&str>, lc_all: Option<&str>, messages: Option<&str>, lang: Option<&str>) -> &'static str {
    let korean = match option.or(nocap) {
        Some(value) => value.eq_ignore_ascii_case("ko"),
        None => lc_all.or(messages).or(lang).is_some_and(|v| v.starts_with("ko")),
    };
    if korean { "ko" } else { "en" }
}

fn command_language(command: &str, args: &[String]) -> &'static str {
    let routing = matches!(command, "run" | "cook" | "status" | "refresh");
    let locale = matches!(command, "run" | "switch" | "vault" | "recap" | "server"
        | "open" | "skill" | "mcp" | "--mcp" | "version" | "--version" | "-V");
    let mut option = None;
    let mut it = args.iter().map(String::as_str).take_while(|s| *s != "--");
    while let Some(flag) = it.next() {
        match flag {
            "--ko" if routing || locale => option = Some("ko"),
            "--lang" if routing || locale || command == "sessions" => option = it.next().map(str::trim),
            "-l" if routing => option = it.next().map(str::trim),
            _ => {}
        }
    }
    let env = |key| std::env::var(key).ok().filter(|s| !s.is_empty());
    let nocap = (routing || locale).then(|| env("NOCAP_LANG")).flatten();
    if locale {
        cli_language(option, nocap.as_deref(), env("LC_ALL").as_deref(), env("LC_MESSAGES").as_deref(), env("LANG").as_deref())
    } else {
        cli_language(option, nocap.as_deref(), None, None, None)
    }
}

enum VaultCommand {
    Status, Sync(bool), Export(vault::VaultExportFormat), Search(String),
}

enum CliCommand {
    Help, Version, Skill, Open, Mcp, Api(&'static str), Sessions(mcp::SessionsToolArgs), Update(bool),
    Recap(recap::RecapRange, bool, bool), Vault(VaultCommand, bool), Switch(Option<String>),
    Run(routing::RoutingQuery, bool, Option<String>), Cook(routing::RoutingQuery, bool, bool, bool),
}

fn cli_usage(command: &str, lang: &str) -> String {
    let options = match command {
        "open" | "skill" | "mcp" | "--mcp" | "version" | "--version" | "-V" =>
            return format!("{}: nocap {command}", tr(lang, "Usage", "사용법")),
        "api" => "[status|env|help]",
        "sessions" => "[--active] [--provider P] [--limit 1..50] [--json] [--lang ko|en]",
        "recap" => "[--range year|30d|90d|365d|all] [--json] [--url] [--lang ko|en] [--ko]",
        "vault" => "[status | sync [--force] | export [--format sft|sft_jsonl|archive|archive_jsonl|full|rag] | search TEXT...] [--json] [--lang ko|en] [--ko]",
        "switch" => "[<provider>:][email|label|id] [--lang ko|en] [--ko]",
        "run" => "[--task T] [--model M] [--duration MINS] [--provider P] [--fallback] [--dry-run] [--lang ko|en] [--ko] [--prompt TEXT | [--] TEXT...]",
        "cook" | "status" | "refresh" => "[--task T] [--model M] [--duration MINS] [--provider P] [--fallback] [--bar] [--refresh] [--lang ko|en] [--ko]",
        "update" => "[--check|-c]",
        _ => unreachable!(),
    };
    format!("{}: nocap {command} {options}", tr(lang, "Usage", "사용법"))
}

fn parse_cli_args(command: &str, args: &[String]) -> Result<CliCommand, String> {
    if args.iter().take_while(|s| *s != "--").any(|s| matches!(s.as_str(), "-h" | "--help")) {
        return Ok(CliCommand::Help);
    }
    let mut it = args.iter();
    Ok(match command {
        "open" | "skill" | "mcp" | "--mcp" | "version" | "--version" | "-V" => {
            if let Some(word) = it.next() { return Err(word.clone()); }
            match command {
                "open" => CliCommand::Open,
                "skill" => CliCommand::Skill,
                "mcp" | "--mcp" => CliCommand::Mcp,
                _ => CliCommand::Version,
            }
        }
        "api" => {
            let sub = match it.next().map(String::as_str) {
                None | Some("status") => CliCommand::Api("status"),
                Some("env") => CliCommand::Api("env"),
                Some("help") => CliCommand::Help,
                Some(word) => return Err(word.to_owned()),
            };
            if let Some(word) = it.next() { return Err(word.clone()); }
            sub
        }
        "sessions" => CliCommand::Sessions(mcp::parse_sessions_args(args)?),
        "update" => {
            for arg in args {
                if !matches!(arg.as_str(), "--check" | "-c") { return Err(arg.clone()); }
            }
            CliCommand::Update(!args.is_empty())
        }
        "recap" => {
            let (mut range, mut json, mut url) = (recap::RecapRange::Year, false, false);
            while let Some(flag) = it.next() {
                match flag.as_str() {
                    "--range" | "-r" => {
                        let v = mcp::option_value(&mut it, flag)?;
                        range = recap::RecapRange::parse_strict(v).ok_or(v)?;
                    }
                    "--json" => json = true,
                    "--url" => url = true,
                    "--lang" => { mcp::language_value(&mut it, flag)?; }
                    "--ko" => {}
                    _ => return Err(flag.clone()),
                }
            }
            CliCommand::Recap(range, json, url)
        }
        "vault" => {
            let (mut sub, mut json, mut force) = (None, false, false);
            let (mut format, mut words) = (vault::VaultExportFormat::SftJsonl, Vec::new());
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--lang" => { mcp::language_value(&mut it, arg)?; }
                    "--ko" => {}
                    "--json" => json = true,
                    name @ ("status" | "sync" | "export" | "search") if sub.is_none() => sub = Some(name),
                    "--force" | "-f" if sub == Some("sync") => force = true,
                    "--format" | "-f" if sub == Some("export") => {
                        let v = mcp::option_value(&mut it, arg)?;
                        format = vault::VaultExportFormat::parse_strict(v).ok_or(v)?;
                    }
                    "--" if sub == Some("search") => { words.extend(it.map(String::as_str)); break; }
                    text if sub == Some("search") && !text.starts_with('-') => words.push(text),
                    _ => return Err(arg.clone()),
                }
            }
            let action = match sub {
                Some("sync") => VaultCommand::Sync(force),
                Some("export") => VaultCommand::Export(format),
                Some("search") => {
                    let query = words.join(" ");
                    if query.trim().is_empty() { return Err("search".into()); }
                    VaultCommand::Search(query)
                }
                _ => VaultCommand::Status,
            };
            CliCommand::Vault(action, json)
        }
        "switch" => {
            let mut words = Vec::new();
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--lang" => { mcp::language_value(&mut it, arg)?; }
                    "--ko" => {}
                    word if word.starts_with('-') && !word.contains(' ') => return Err(arg.clone()),
                    word => words.push(word),
                }
            }
            CliCommand::Switch((!words.is_empty()).then(|| words.join(" ")))
        }
        "run" | "cook" | "status" | "refresh" => {
            let mut flags = mcp::RoutingFlags { cook: command != "run", refresh: command == "refresh", ..Default::default() };
            let (query, prompt) = mcp::parse_routing_args(args, Some(&mut flags))?;
            if flags.cook { CliCommand::Cook(query, command == "status", flags.bar, flags.refresh) }
            else { CliCommand::Run(query, flags.dry_run, prompt) }
        }
        _ => return Err(command.to_owned()),
    })
}

fn run_cli_async<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio current_thread runtime").block_on(fut);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--help" | "-h" | "help" => return cli_println!(
                "nocap {} — Multi-account AI quota & burn-priority advisor\n\nUSAGE:\n  \
                 nocap                       Start local server (http://127.0.0.1:4747)\n  \
                 nocap cook [--task T] [--model M] [--duration MINS] [--fallback] [--bar] [--lang ko|en] [--ko] [--refresh]\n  nocap status [--lang ko|en] [--ko]\n  \
                 nocap sessions [--active] [--provider P] [--limit N] [--json] [--lang ko|en]\n  \
                 nocap bots create [--dry-run] [--json] < bot.json\n  \
                 nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <text>]] [--json] [--lang ko|en|--ko]\n  \
                 nocap perks [--country CODE] [--json] [--lang ko|en]\n  nocap refresh [--lang ko|en] [--ko]\n  \
                 nocap run [--task T] [--model M] [--duration MINS] [--fallback] [--dry-run] [--lang ko|en] [--ko] [--] [prompt]\n  nocap switch [<provider>:][email|label|id] [--lang ko|en] [--ko]   List or switch local accounts\n  \
                 nocap api [status|env]      Inspect or export API credit proxy env\n  \
                 nocap vault [status|sync|export|search <q>] [--json] [--lang ko|en] [--ko]   Personal AI Vault\n  \
                 nocap recap [--range year|30d|90d|365d|all] [--json] [--url] [--lang ko|en] [--ko]\n  \
                 nocap skill                 Print in-chat CLI skill guide\n  \
                 nocap open                  Open dashboard in browser\n  nocap update [--check]      Check or install latest update\n  \
                 nocap --mcp                 Run stdio MCP server\n  nocap --version             Print version & commit",
                updater::CURRENT_VERSION
            ),
            "--tunnel-sidecar" => return run_cli_async(remote::run_tunnel_sidecar_cli(&args[1..])),
            "perks" => match parse_perks_args(&args[1..]) {
                Ok((c, j, l)) => return run_cli_async(mcp::run_cli_perks(c, j, l)),
                Err("HELP") => return cli_println!("Usage: nocap perks [--country KR|US|JP|UK|DE|CA|AU|OTHER] [--json] [--lang ko|en]"),
                Err(e) => { cli_eprintln!("{e}"); std::process::exit(2); }
            },
            "bots" => return run_cli_async(bots_client::run_cli_bots(&args[1..])),
            "open" | "skill" | "mcp" | "--mcp" | "version" | "--version" | "-V"
            | "api" | "sessions" | "recap" | "vault" | "cook" | "status" | "refresh" | "switch" | "run" | "update" => {
                let lang = command_language(first, &args[1..]);
                return match parse_cli_args(first, &args[1..]) {
                    Err(word) => {
                        cli_eprintln!("{}: {word:?}. {}", tr(lang, "Invalid argument", "잘못된 인자"), cli_usage(first, lang));
                        std::process::exit(2);
                    }
                    Ok(CliCommand::Help) => cli_println!("{}", cli_usage(first, lang)),
                    Ok(CliCommand::Version) => cli_println!("nocap {} ({})", updater::CURRENT_VERSION, updater::CURRENT_COMMIT),
                    Ok(CliCommand::Skill) => mcp::print_skill_guide(),
                    Ok(CliCommand::Mcp) => run_cli_async(mcp::run_mcp_stdio()),
                    Ok(CliCommand::Open) => {
                        let result = std::process::Command::new("open").arg(format!("http://127.0.0.1:{}", server_port())).status();
                        if !result.is_ok_and(|s| s.success()) {
                            cli_eprintln!("{}", tr(lang, "Could not open the dashboard in a browser.", "브라우저에서 대시보드를 열지 못했습니다."));
                            std::process::exit(1);
                        }
                    }
                    Ok(CliCommand::Api(sub)) => run_cli_async(mcp::run_cli_api(sub)),
                    Ok(CliCommand::Sessions(opts)) => run_cli_async(mcp::run_cli_sessions(opts)),
                    Ok(CliCommand::Update(check)) => run_cli_async(updater::run_cli_update(check)),
                    Ok(CliCommand::Cook(query, full, bar, refresh)) => run_cli_async(mcp::run_cli_cook(query, full, bar, refresh, lang)),
                    Ok(CliCommand::Switch(query)) => run_cli_async(mcp::run_switch_cli(query.as_deref(), lang)),
                    Ok(CliCommand::Run(query, dry, prompt)) => run_cli_async(mcp::run_cli_smart_run(query, dry, prompt, lang)),
                    Ok(CliCommand::Recap(range, json, url)) => run_cli_async(run_cli_recap(range, json, url, lang)),
                    Ok(CliCommand::Vault(action, json)) => run_cli_vault(action, json, lang),
                };
            }
            other => {
                let lang = command_language(first, &[]);
                cli_eprintln!("{}: {other:?}. {}: nocap --help", tr(lang, "Invalid argument", "잘못된 인자"), tr(lang, "Usage", "사용법"));
                std::process::exit(2);
            }
        }
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio multi_thread runtime").block_on(run_server());
}

macro_rules! cli_line {
    ($lang:expr, $en:literal, $ko:literal, $($arg:expr),+ $(,)?) => {
        if $lang == "ko" { cli_println!($ko, $($arg),+); } else { cli_println!($en, $($arg),+); }
    };
}

async fn run_cli_recap(range: recap::RecapRange, as_json: bool, url_only: bool, lang: &str) {
    let ctx = mcp::cli_recap_context(lang).await.unwrap_or_else(|| {
        cli_eprintln!("{}", tr(lang, "The account list could not be read, so words from chats were left out.", "계정 목록을 읽지 못해 대화 문구를 뺐습니다."));
        recap::RecapAccountContext { omit_chat_text: true, ..Default::default() }
    });
    let resp = recap::compute_local_recap(range, &ctx);
    if as_json {
        cli_println!("{}", serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".into()));
    } else if url_only {
        cli_println!("{}", resp.meta.share_url);
    } else {
        let p = &resp.payload;
        cli_line!(lang, "nocap local AI recap ({} ~ {}, {} days · {} files scanned / {}ms)", "nocap 로컬 AI 통합 결산 ({} ~ {}, {}일 · 파일 {}개 스캔 / {}ms)", p.from, p.to, p.days, resp.meta.files_scanned.total, resp.meta.scan_ms);
        cli_line!(lang, "  {} messages · {} sessions · {} total tokens · {} output tokens · {} tool calls", "  메시지 {}개 · 대화 {}회 · 통합 토큰 {} · 출력 토큰 {} · 도구 {}회", p.messages, p.sessions, p.tokens, p.out_tokens, p.tools);
        for (prov, tok, sess, msgs, _tools, anger) in &p.providers {
            cli_line!(lang, "  - {:11}: {:>14} tok | {:>4} sessions | {:>5} messages | {} anger markers", "  - {:11}: {:>14} tok | {:>4}회 대화 | {:>5}개 메시지 | 화냄 {}회", prov, tok, sess, msgs, anger);
        }
        cli_line!(lang, "  Share link (GitHub Pages): {}", "  공유 링크 (GitHub Pages): {}", resp.meta.share_url);
    }
}

fn run_cli_vault(action: VaultCommand, as_json: bool, lang: &str) {
    match action {
        VaultCommand::Sync(force) => {
            match vault::sync_vault(force) {
                Ok(res) => if as_json {
                    cli_println!("{}", serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()));
                } else {
                    cli_line!(lang, "nocap AI Vault synced ({}ms · {} scanned / {} parsed / {} skipped)", "nocap AI 볼트 동기화 완료 ({}ms · 스캔 {}개 / 파싱 {}개 / 스킵 {}개)", res.sync_ms, res.scanned_files, res.parsed_files, res.skipped_unchanged);
                    cli_line!(lang,
                        "  {} new sessions · {} updated sessions · {} sessions total ({} turns) · {:.2} MB on disk ({:.2} GB original, {:.1}× compression)",
                        "  신규 {}세션 · 갱신 {}세션 · 총 {}세션 ({}턴) · 디스크 {:.2} MB (원본 {:.2} GB, {:.1}× 압축)",
                        res.new_sessions, res.updated_sessions, res.status.total_sessions, res.status.total_turns,
                        res.status.compressed_disk_bytes as f64 / (1024.0 * 1024.0),
                        res.status.raw_source_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                        res.status.compression_ratio
                    );
                    cli_line!(lang, "  Saved to: {}", "  저장 위치: {}", res.status.vault_dir);
                },
                Err(e) => { cli_eprintln!("{}: {e}", tr(lang, "vault sync failed", "볼트 동기화 실패")); std::process::exit(1); }
            }
        }
        VaultCommand::Export(format) => {
            match vault::export_vault_to_downloads(format) {
                Ok(res) if as_json => cli_println!("{}", serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())),
                Ok(res) => cli_line!(lang, "Export complete ({}, {}ms): {} ({} sessions · {} turns · {:.2} MB)", "내보내기 완료 ({}, {}ms): {} ({}세션 · {}턴 · {:.2} MB)", res.format, res.export_ms, res.file_path, res.sessions_exported, res.turns_exported, res.file_bytes as f64 / (1024.0 * 1024.0)),
                Err(e) => { cli_eprintln!("{}: {e}", tr(lang, "vault export failed", "볼트 내보내기 실패")); std::process::exit(1); }
            }
        }
        VaultCommand::Search(query) => {
            match vault::search_vault(&query, None, 20) {
                Ok(res) if as_json => cli_println!("{}", serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())),
                Ok(res) => {
                    cli_line!(lang, "Search results for \"{}\" — {} hits ({} months searched / {}ms)", "검색 결과 \"{}\" — {}건 ({}개월 검색 / {}ms)", res.query, res.total_hits, res.searched_months, res.search_ms);
                    for h in &res.hits {
                        cli_println!("  [{}] {} · {} · {}", h.provider, h.turn_ts.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"), h.role, h.snippet);
                    }
                }
                Err(e) => { cli_eprintln!("{}: {e}", tr(lang, "vault search failed", "볼트 검색 실패")); std::process::exit(1); }
            }
        }
        VaultCommand::Status => {
            let st = vault::get_vault_status();
            if as_json {
                cli_println!("{}", serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into()));
            } else {
                cli_line!(lang, "nocap Personal AI Vault ({} ~ {})", "nocap 개인 AI 볼트 ({} ~ {})", st.since.as_deref().unwrap_or("-"), st.until.as_deref().unwrap_or("-"));
                cli_line!(lang,
                    "  {} sessions ({} kept after source deletion) · {} questions · {} replies · {:.2} MB compressed ({:.2} GB original, {:.1}×)",
                    "  세션 {}개 (원본 삭제 후 보존 {}개) · 질문 {} · 답변 {} · 압축 {:.2} MB (원본 {:.2} GB, {:.1}×)",
                    st.total_sessions, st.preserved_after_deletion, st.total_user_turns, st.total_assistant_turns,
                    st.compressed_disk_bytes as f64 / (1024.0 * 1024.0),
                    st.raw_source_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                    st.compression_ratio
                );
                cli_line!(lang, "  Location: {}", "  위치: {}", st.vault_dir);
            }
        }
    }
}

fn wire_harness_api_hooks(harness_mgr: &harness::HarnessManager, api_credits: &Arc<api_credits::ApiCreditsManager>, store: &Arc<Store>) {
    let (m1, s1, m2, s2, m3, m_tok, m_nat, s_nat) = (
        Arc::clone(api_credits), Arc::clone(store), Arc::clone(api_credits), Arc::clone(store),
        Arc::clone(api_credits), Arc::clone(api_credits), Arc::clone(api_credits), Arc::clone(store),
    );
    harness_mgr.set_claude_api_hooks(
        Arc::new(move |tid, sel| {
            let (mgr, st) = (Arc::clone(&m1), Arc::clone(&s1));
            Box::pin(async move {
                let (account_id, api_key_or_token, base_url) = mgr.prepare_claude_harness_session(&st, &tid, &sel).await?;
                Ok(harness::ClaudeApiLaunchEnv { account_id, api_key_or_token, base_url: Some(base_url), tracked_by_proxy: true })
            })
        }),
        Arc::new(move |account_id, model, input_tokens, output_tokens, cost_usd| {
            let (mgr, st) = (Arc::clone(&m2), Arc::clone(&s2));
            tokio::spawn(async move {
                let est = if cost_usd > 0.0 { cost_usd } else {
                    api_credits::estimate_cost_usd_usage(ProviderKind::Claude, &model, api_credits::ApiUsage { input_tokens, output_tokens, cache_read_tokens: 0, cache_write_tokens: 0 })
                };
                mgr.record_spend(&st, &account_id, ProviderKind::Claude, "claude_harness", &model, input_tokens, output_tokens, est, 0, 200, 0).await;
            });
        }),
        Arc::new(move |tid| m3.revoke_session_proxy_tokens(&tid)),
    );
    harness_mgr.set_claude_token_revoke_hook(Arc::new(move |tok| m_tok.revoke_session_proxy_token(&tok)));
    let h_route = harness_mgr.clone();
    api_credits.set_claude_route_hook(Arc::new(move |tid, aid, lbl, fo| h_route.record_claude_api_route(&tid, aid, lbl, fo)));
    harness_mgr.set_native_api_runner(Arc::new(move |req, chunk_tx| {
        let (mgr, st) = (Arc::clone(&m_nat), Arc::clone(&s_nat));
        Box::pin(async move {
            let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel();
            let forward = tokio::spawn(async move {
                while let Some(d) = delta_rx.recv().await {
                    let mapped = match d {
                        api_credits::NativeStreamDelta::Text(s) => harness::NativeApiStreamChunk::TextDelta(s),
                        api_credits::NativeStreamDelta::Reasoning(s) => harness::NativeApiStreamChunk::ReasoningDelta(s),
                    };
                    if chunk_tx.send(mapped).is_err() { break; }
                }
            });
            let res = match req.provider {
                chat_protocol::Provider::Codex => mgr.execute_native_openai_responses_stream(&st, &req.selector, req.model.as_deref(), req.effort.as_deref(), req.history_account_id.as_deref(), req.payload, delta_tx).await,
                chat_protocol::Provider::Antigravity => mgr.execute_native_gemini_stream(&st, &req.selector, req.model.as_deref(), req.effort.as_deref(), req.payload, delta_tx).await,
                chat_protocol::Provider::Claude => Err("Claude API 크레딧 모드는 전용 claude -p 경로를 사용합니다.".into()),
            };
            let _ = forward.await;
            let r = res.map_err(|e| harness::NativeApiError { message: e.message, request_refused: e.request_refused })?;
            Ok(harness::NativeApiModelResponse {
                account_id: r.account_id, account_label: r.account_label, model: r.model,
                failovers: r.failovers, raw_output: r.raw_output, assistant_text: r.assistant_text,
                tool_calls: r.tool_calls.into_iter().map(|tc| harness::NativeApiToolCall { call_id: tc.call_id, name: tc.name, arguments: tc.arguments }).collect(),
                input_tokens: r.input_tokens, output_tokens: r.output_tokens,
                cached_input_tokens: r.cached_input_tokens, reasoning_tokens: r.reasoning_tokens,
            })
        })
    }));
}

fn login_account_id(provider: ProviderKind, accounts: &[AccountRecord]) -> Option<String> {
    match provider {
        ProviderKind::Codex => {
            let c = providers::codex::read_local_auth_credentials()?;
            advisor::resolve_active_codex_account_id(accounts, c.external_account_id.as_deref()?, providers::codex::id_token_email(c.id_token.as_deref()).as_deref())
        }
        ProviderKind::Claude => advisor::resolve_active_claude_account_id(accounts, &providers::claude::read_active_local_full_identity()),
        ProviderKind::Antigravity => advisor::resolve_active_antigravity_account_id(accounts, providers::antigravity::cached_active_local_email().as_deref()),
    }
}

type SyncTime = (tokio::time::Instant, DateTime<Utc>);

#[derive(Clone)]
struct LimitSignal {
    id: String,
    model: Option<&'static str>,
    remaining: Option<u8>,
}

/// A limit the CLI itself called used up. The login counts as empty in this scope until `until`,
/// or until a later reading shows that something is left.
#[derive(Clone)]
struct LimitMark {
    provider: ProviderKind,
    id: String,
    model: Option<&'static str>,
    seen: DateTime<Utc>,
    until: DateTime<Utc>,
}

impl LimitMark {
    /// A reading taken after the stop shows that something is left again.
    fn cleared_by(&self, a: &AccountRecord, now: DateTime<Utc>) -> bool {
        a.last_synced_at.is_some_and(|t| t >= self.seen) && routing::scope_remaining(a, self.model, now).is_some_and(|left| left > 0.)
    }
}

fn mark_limit(marks: &mut Vec<LimitMark>, provider: ProviderKind, id: &str, model: Option<&'static str>, reset: Option<DateTime<Utc>>, seen: DateTime<Utc>) {
    let reset = reset.filter(|t| *t > seen);
    // One stopped turn reports several times. With Claude only one report says which limit it was and until when.
    if reset.is_none() && marks.iter().any(|m| m.provider == provider && m.id == id && seen - m.seen < chrono::Duration::seconds(30)
        && (provider == ProviderKind::Claude || m.model == model)) { return; }
    marks.retain(|m| m.until > seen && (m.provider, m.id.as_str(), m.model) != (provider, id, model));
    marks.push(LimitMark { provider, id: id.into(), model, seen, until: reset.unwrap_or(seen + chrono::Duration::minutes(30)) });
}

fn marked_windows(s: &PersistedStore, a: &AccountRecord, marks: &[LimitMark], now: DateTime<Utc>) -> Vec<QuotaWindow> {
    marks.iter().filter(|m| m.provider == a.provider && m.until > now && s.auto_failover_enabled(a.provider) && same_login(&s.accounts, a, Some(&m.id))
        && routing::scope_remaining(a, m.model, now).is_none_or(|left| left > 0.) && !m.cleared_by(a, now))
        .map(|m| QuotaWindow { id: format!("cli-{}", m.model.unwrap_or("main")), label: String::new(), remaining_percent: Some(0.),
            used_percent: None, window_seconds: None, resets_at: Some(m.until), extra_note: None }).collect()
}

/// The saved readings as a switch must see them.
fn with_marks(mut s: Arc<PersistedStore>, marks: &[LimitMark], now: DateTime<Utc>) -> Arc<PersistedStore> {
    for i in 0..s.accounts.len() {
        let windows = marked_windows(&s, &s.accounts[i], marks, now);
        if !windows.is_empty() { Arc::make_mut(&mut s).accounts[i].windows.extend(windows); }
    }
    s
}

fn switch_scope(provider: ProviderKind, model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    match provider {
        ProviderKind::Codex if model.contains("spark") => Some("spark"),
        ProviderKind::Claude => ["sonnet", "opus", "haiku", "fable"].into_iter().find(|tag| model.contains(tag)),
        ProviderKind::Antigravity if model.contains("gemini") => Some("gemini"),
        ProviderKind::Antigravity if is_antigravity_3p(&model) || model.contains("gpt") => Some("claude"),
        _ => None,
    }
}

fn signal_enabled(s: &PersistedStore, provider: ProviderKind, signal: &LimitSignal) -> bool {
    let auto = s.auto_failover_enabled(provider);
    (auto || s.notifications.enabled && s.accounts.iter().any(|a| a.provider == provider && a.enabled && a.credentials.is_some() && a.id != signal.id))
        && s.accounts.iter().any(|a| a.id == signal.id && a.enabled && a.provider == provider)
        && signal.remaining.is_none_or(|p| auto && p <= s.auto_failover.threshold_percent + 10)
}

fn wire_login_limit_refresh(state: &Arc<AppState>) {
    let weak = Arc::downgrade(state);
    for provider in SWITCH_PROVIDERS {
        let rx = state.limit_tx[provider as usize].subscribe();
        tokio::spawn(refresh_live_limits(Arc::clone(state), provider, rx));
    }
    state.harness.set_login_limit_hook(move |provider| {
        let provider = chat_api::provider_kind(provider);
        let state = weak.upgrade()?;
        let id = std::sync::OnceLock::new();
        if let Some(login) = login_account_id(provider, &state.store.read_arc().accounts) { let _ = id.set(login); }
        else if provider != ProviderKind::Antigravity { return None; }
        let weak = weak.clone();
        Some(Box::new(move |meter, model, reset| {
            let Some(state) = weak.upgrade() else { return };
            // Antigravity may have started before its identity cache finished warming.
            if id.get().is_none() && let Some(login) = login_account_id(provider, &state.store.read_arc().accounts) { let _ = id.set(login); }
            if let Some(id) = id.get() { report_login_meter(&state, provider, id, meter, model, reset); }
        }))
    });
}

/// What a CLI running on the login `id` says is left. `None` means the limit stopped it.
fn report_login_meter(state: &AppState, provider: ProviderKind, id: &str, meter: Option<f64>, model: Option<&str>, reset: Option<DateTime<Utc>>) {
    let s = state.store.read_arc();
    let model = switch_scope(provider, model.unwrap_or(""));
    // Antigravity's limits are independent; mark only when the active model names its pool.
    if meter.is_none() && (provider != ProviderKind::Antigravity || model.is_some()) {
        mark_limit(&mut state.limit_marks.lock().unwrap_or_else(|e| e.into_inner()), provider, id, model, reset, Utc::now());
    }
    let Some(login) = login_account_id(provider, &s.accounts) else { return };
    if !s.accounts.iter().any(|a| a.id == login && same_login(&s.accounts, a, Some(id))) { return; }
    let signal = LimitSignal { id: login, model, remaining: meter.map(routing::displayed_percent) };
    if signal_enabled(&s, provider, &signal) { state.limit_tx[provider as usize].send_replace(Some(signal)); }
}

fn remaining_delay(start: SyncTime, duration: Duration, now: SyncTime) -> Duration {
    duration.saturating_sub(now.0.saturating_duration_since(start.0).max((now.1 - start.1).to_std().unwrap_or_default()))
}

async fn refresh_live_limits(state: Arc<AppState>, provider: ProviderKind, mut rx: tokio::sync::watch::Receiver<Option<LimitSignal>>) {
    let mut last = HashMap::<String, SyncTime>::new();
    while rx.changed().await.is_ok() {
        let Some(mut signal) = rx.borrow_and_update().clone() else { continue };
        loop {
            let id = &signal.id;
            let lock = state.account_locks.lock_for_account(id).await;
            let guard = lock.lock().await;
            let s = state.store.read_arc();
            if !signal_enabled(&s, provider, &signal) || login_account_id(provider, &s.accounts).as_ref() != Some(id) { break; }
            let now = (tokio::time::Instant::now(), Utc::now());
            let mut wait = last.get(id).map_or(Duration::ZERO, |t| remaining_delay(*t, Duration::from_secs(60), now));
            let auto = s.auto_failover_enabled(provider);
            if let Some(until) = providers::auto_backoff(provider, id, now.1) {
                wait = wait.max((until - now.1).to_std().unwrap_or_default());
            }
            if !wait.is_zero() {
                if !auto { break; }
                if signal.remaining.is_none() {
                    state.switch_checks[provider as usize].notify_one();
                    if providers::auto_backoff(provider, id, now.1).is_some() { break; }
                }
            }
            if signal.remaining.is_some_and(|p| p > s.auto_failover.threshold_percent) {
                let dash = advisor::build_dashboard_at(&s, NewsSnapshot::default(), "en", now.1);
                let mut rule = BackupRule::new(s.auto_failover.threshold_percent, 0);
                rule.model = signal.model;
                let Some(cur) = dash.accounts.iter().find(|a| a.id == *id) else { break };
                if select_failover_backup(rule, &dash.accounts, cur, &dash.protected_capacity, now.1).is_none() { break; }
                if let Some(stamp) = cur.last_synced_at {
                    wait = wait.max(overage_poll_interval(provider).saturating_sub((now.1 - stamp).to_std().unwrap_or_default()));
                }
            }
            if !wait.is_zero() {
                drop(guard);
                tokio::select! {
                    _ = tokio::time::sleep(wait.min(Duration::from_secs(15))) => {},
                    _ = rx.changed() => {
                        let Some(next) = rx.borrow_and_update().clone() else { return };
                        if signal.id != next.id || next.remaining <= signal.remaining { signal = next; }
                    }
                }
                continue;
            }
            last.insert(id.clone(), now);
            let Some(a) = state.store.account_by_id(id).await else { break };
            let (_, result) = sync_locked(&state.store, &state.http, &state.sync_attempts, a, providers::SyncMode::Auto, true, false).await;
            drop(guard);
            if result.is_some_and(|a| a.last_error.is_none()) { state.bots.notify_quota_updated(); }
            state.switch_checks[provider as usize].notify_one();
            break;
        }
    }
}

async fn run_server() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "nocap=info,tower_http=warn".into()))
        .init();

    // Bot recovery rewrites active runs as interrupted. A second launch must
    // establish ownership of the port before opening any of the live files.
    let addr = SocketAddr::from(([127, 0, 0, 1], server_port()));
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap_or_else(|error| {
        let lang = command_language("server", &[]);
        cli_eprintln!("nocap: {} {addr} ({error})", tr(lang, "Could not listen on", "서버 주소를 사용할 수 없습니다"));
        std::process::exit(1);
    });

    let mut store = Store::load();
    tracing::info!("Vault path: {}", store.store_path().display());
    let web_dist = resolve_web_dist();
    let remote_devices_path = store.store_path().parent().map(|dir| dir.join("remote_devices.json"));
    let (remote_auth, grants_error) = match remote_devices_path.as_deref().map(remote::RemoteAuthStore::with_persistence) {
        Some(Ok(auth)) => (auth, None),
        Some(Err(e)) => {
            tracing::error!("could not load paired devices ({e}); new pairings will not survive a restart");
            (remote::RemoteAuthStore::new(), Some(format!("Paired devices could not be loaded ({e}). New pairings will not survive a restart.")))
        }
        None => (remote::RemoteAuthStore::new(), None),
    };
    let harness_mgr = match store.store_path().parent() {
        Some(dir) => harness::HarnessManager::with_persistence_path(dir.join("harness-threads.json")),
        None => harness::HarnessManager::new(),
    };
    // Both Settings and the remote master switch save through Store::update_notifications.
    let alerts = harness_mgr.mobile_alerts().clone();
    if let Some(dir) = store.store_path().parent() { alerts.snoozes.restore(dir.join("session-snoozes.json")); }
    store.bind_session_done(move |enabled| alerts.set_session_done_enabled(enabled));
    let store = Arc::new(store);
    let saved = Arc::clone(&store);
    providers::on_renewed_login(Box::new(move |id, before, renewed| {
        let store = Arc::clone(&saved);
        Box::pin(async move { store.persist_rotated_credentials(&id, before.as_ref(), Some(&renewed)).await; })
    }));
    let api_credits = Arc::new(api_credits::ApiCreditsManager::new());
    wire_harness_api_hooks(&harness_mgr, &api_credits, &store);
    let remote_gw = Arc::new(remote::RemoteGateway::new(remote_auth));
    remote_gw.set_on_tunnel_rotated(Arc::new(|_url, n, has_tailscale| {
        if has_tailscale {
            notifier::enqueue_notification(
                "🔄 모바일 원격 주소(Quick Tunnel) 갱신됨",
                "Mac 슬립·네트워크 변경으로 임시 주소가 갱신되었습니다. Tailscale이 켜진 휴대폰은 자동 복구되며, 아니면 QR 재스캔이 필요합니다.",
                "open_dashboard",
            );
        } else {
            notifier::enqueue_notification(
                "⚠️ 모바일 원격 주소(Quick Tunnel) 변경됨",
                &format!("임시 터널 주소가 바뀌어 기존 페어링 기기 {n}대의 연결이 끊겼습니다. 모바일 페어링에서 QR을 다시 스캔하거나 Tailscale로 전환하세요."),
                "open_dashboard",
            );
        }
    }));
    if let Some(msg) = grants_error { remote_gw.set_storage_error(msg); }

    let notification_history_path = store
        .store_path()
        .parent()
        .map(|dir| dir.join("notification_history.json"))
        .unwrap_or_else(|| PathBuf::from("notification_history.json"));
    let notification_history = Arc::new(notifier::NotificationHistoryStore::load_at(notification_history_path));
    notifier::init_history_store(Arc::clone(&notification_history));

    let bots_data_dir = store
        .store_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let bot_host = Arc::new(AppBotHost {
        store: Arc::clone(&store),
        mobile_alerts: harness_mgr.mobile_alerts().clone(),
        state: OnceLock::new(),
    });
    let bots_mgr = Arc::new(bots::BotManager::load(bots_data_dir, bot_host.clone()));
    {
        let bots_for_wt = Arc::clone(&bots_mgr);
        harness_mgr.set_protected_worktrees_provider(Arc::new(move || bots_for_wt.in_use_worktree_paths()));
    }

    let state = Arc::new(AppState {
        store, api_credits, http: shared_http().clone(),
        news: RwLock::new(NewsSnapshot::default()), news_gen: AtomicU64::new(0),
        service_status: RwLock::new(Vec::new()), status_gen: AtomicU64::new(0),
        status_updated_at: StdMutex::new(None), status_fetch_lock: Mutex::new(()),
        oauth: Arc::new(OAuthManager::with_bots(Arc::clone(&bots_mgr))), recent_oauth: RecentOAuthSessions::default(),
        notifier: Arc::new(Notifier::with_mobile_alerts(harness_mgr.mobile_alerts().clone(), command_language("server", &[]) == "ko")),
        notification_history,
        updater: Arc::new(updater::UpdateManager::new()),
        harness: harness_mgr, bots: Arc::clone(&bots_mgr), remote: remote_gw,
        notification_settings_lock: Mutex::default(), account_locks: AccountLocks::default(),
        sync_inflight: Arc::new(InflightSyncs::default()),
        sync_attempts: Default::default(), limit_tx: std::array::from_fn(|_| tokio::sync::watch::channel(None).0),
        switch_locks: Default::default(), auto_start_pass_lock: Mutex::new(()),
        switch_checks: Default::default(), limit_marks: Default::default(),
        auto_start_last: Mutex::new(HashMap::new()), auto_redeem_pass_lock: Mutex::new(()),
        auto_redeem_state: Mutex::new(HashMap::new()), auto_redeem_gen: AtomicU64::new(0), auto_redeem_last: StdMutex::new(None),
        last_full_refresh: Mutex::new((tokio::time::Instant::now(), Utc::now())),
        stopping: Default::default(), login_writes: RwLock::new(()), failover_suggested: Mutex::default(), active_proxy_requests: Arc::default(), telegram_last_error: RwLock::new(None),
        telegram_pairing: Mutex::new(false), telegram_pairing_nonce: RwLock::new(None),
        telegram_wake: tokio::sync::Notify::new(),
        web_dist: web_dist.clone(), read_cache: ReadCache::default(),
    });
    let _ = bot_host.state.set(Arc::downgrade(&state));
    wire_login_limit_refresh(&state);
    start_switch_workers(&state);
    {
        let st = Arc::clone(&state);
        state.updater.set_busy_check(Arc::new(move || has_active_work(&st)));
    }

    tokio::spawn(recovery::resume_after_restart(state.harness.clone()));
    let remote_supervisor = chat_api::spawn_remote_supervisor(&state);
    let bots_scheduler = bots::spawn_scheduler(Arc::clone(&state.bots));
    spawn_background_tasks(&state);

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_local_origins()))
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE, header::ACCEPT, header::IF_NONE_MATCH]);

    let shutdown_state = Arc::clone(&state);
    let mut app = Router::new()
        .route("/ws/chat", axum::routing::any(chat_api::ws_chat))
        .route("/recap", get(get_recap_viewer))
        .route("/recap/", get(get_recap_viewer))
        .route("/recap/art/{name}", get(get_recap_art))
        .nest("/api", build_api_router(Arc::clone(&state.bots)))
        .nest("/v1", build_v1_router(Arc::clone(&state)))
        .nest("/v1beta", build_v1beta_router(Arc::clone(&state)))
        .layer(cors)
        .with_state(state);

    if let Some(dist) = web_dist {
        tracing::info!("Serving web UI from {}", dist.display());
        app = app.fallback_service(ServeDir::new(&dist).not_found_service(ServeFile::new(dist.join("index.html"))));
    } else {
        tracing::warn!("web/dist directory not found; serving API only");
    }
    app = app
        .layer(axum::middleware::from_fn(cache_headers_middleware))
        .layer(axum::middleware::from_fn(local_security_middleware));

    tracing::info!("nocap running at http://{addr}");
    #[cfg(target_os = "macos")]
    let desktop_stop = desktop_server::install();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(unix)]
            let explicit_quit = {
                use tokio::signal::unix::{SignalKind, signal};
                let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
                #[cfg(target_os = "macos")]
                let desktop_exit = desktop_server::wait_for_stop(desktop_stop, &shutdown_state);
                #[cfg(not(target_os = "macos"))]
                let desktop_exit = std::future::pending::<bool>();
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => false,
                    _ = term.recv() => false,
                    _ = wait_for_parent_exit() => false,
                    quit = desktop_exit => quit,
                }
            };
            #[cfg(not(unix))]
            let explicit_quit = { let _ = tokio::signal::ctrl_c().await; false };
            shutdown_state.stopping.store(true, Ordering::Release);
            if let Some(sup) = remote_supervisor { sup.abort(); let _ = sup.await; }
            shutdown_state.bots.shutdown();
            bots_scheduler.abort();
            let _ = bots_scheduler.await;
            if tokio::time::timeout(Duration::from_secs(8), async {
                while shutdown_state.bots.has_active_work() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }).await.is_err() {
                tracing::warn!("Timed out waiting for bot runs to finish during shutdown");
            }
            let _ = tokio::time::timeout(Duration::from_secs(3), shutdown_state.login_writes.write()).await;
            if explicit_quit {
                shutdown_state.remote.stop().await;
            } else {
                shutdown_state.remote.shutdown_for_process_exit().await;
            }
            shutdown_state.harness.shutdown().await;
            // A request that still waits for a provider must not keep the old process alive.
            tokio::spawn(async { tokio::time::sleep(Duration::from_secs(2)).await; std::process::exit(0); });
        })
        .await
        .expect("server error");
}

async fn run_post_sync_passes(state: &Arc<AppState>, auto_start: bool) {
    evaluate_notifications_now(state).await;
    run_auto_failover(&state.switch_checks);
    if auto_start { run_auto_start_5h_pass(state).await; }
}

async fn run_full_refresh_cycle(state: &Arc<AppState>, mode: providers::SyncMode, sync_admin: bool, auto_start: bool) {
    let (_, latest_news, latest_status) = if sync_admin {
        let (_, _, n, s) = tokio::join!(
            refresh_all_accounts_with_mode(state, mode),
            state.api_credits.sync_all_admin_costs(&state.store),
            news::fetch_news(&state.http),
            status::fetch_service_statuses(&state.http),
        );
        ((), n, s)
    } else {
        refresh_all_accounts_with_mode(state, mode).await;
        let (n, s) = tokio::join!(news::fetch_news(&state.http), status::fetch_service_statuses(&state.http));
        ((), n, s)
    };
    state.set_news(latest_news).await;
    state.set_service_status(latest_status).await;
    run_post_sync_passes(state, auto_start).await;
}

fn spawn_background_tasks(state: &Arc<AppState>) {
    // 1. Telegram push dispatcher, long-poll bot & local session completion watcher
    let st = Arc::clone(state);
    tokio::spawn(async move {
        let mut rx = telegram::init_push_channel();
        while let Some(ev) = rx.recv().await {
            let cfg = st.store.telegram_settings().await;
            let (Some(token), Some(chat_id)) = (cfg.enabled.then_some(cfg.bot_token.as_deref()).flatten().filter(|s| !s.is_empty()), cfg.chat_id) else { continue };
            if !ev.current() { continue; }
            if ev.action == "open_account_switching" && !st.store.notifications_enabled().await { continue; }
            if let Some((Some(provider), target)) = parse_switch_account_action(&ev.action) {
                let snapshot = st.store.read_arc();
                let Some(id) = login_account_id(provider, &snapshot.accounts) else { continue };
                if !st.failover_suggested.lock().await.get(&provider).is_some_and(|s|
                    s.target == target && suggestion_current(&snapshot, provider, &id, switch_model(&st, provider))) { continue; }
            }
            if telegram_notice_enabled(&ev.action, &ev.title, cfg.notify_sessions, cfg.notify_alerts) {
                let html = format!("<b>{}</b>\n{}", telegram::escape_html(&ev.title), telegram::escape_html(&ev.body));
                let kb = telegram_notification_keyboard(&st, &ev.action, cfg.allow_remote_commands).await;
                tg_send(&st, token, chat_id, &html, kb).await;
            }
        }
    });
    tokio::spawn(run_telegram_bot_loop(Arc::clone(state)));
    let reminders = state.harness.clone();
    tokio::spawn(async move {
        loop {
            reminders.deliver_session_reminders();
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    tokio::spawn(run_session_done_watcher(Arc::clone(state)));

    // 2. Auto-update check (15s after boot, then every 6h)
    let st = Arc::clone(state);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            while has_active_work(&st) { tokio::time::sleep(Duration::from_secs(60)).await; }
            st.updater.run_background_check(&st.http, st.store.notifications_enabled().await).await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });

    // 2b. Personal AI Vault local auto-archiver (100% local, zero API calls)
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            let due = tokio::task::spawn_blocking(|| {
                let manifest = vault::load_manifest_at(&vault::default_vault_dir());
                let interval_mins = manifest.sync_interval_mins.clamp(5, 1440) as i64;
                manifest.auto_sync
                    && manifest.last_sync_at.is_none_or(|last| (Utc::now() - last).num_minutes() >= interval_mins)
            }).await.unwrap_or(false);
            if due {
                match tokio::task::spawn_blocking(|| vault::sync_vault(false)).await {
                    Ok(Ok(res)) if res.new_sessions > 0 || res.updated_sessions > 0 => {
                        tracing::info!(
                            "Personal AI Vault auto-sync: +{} new, {} updated, {} total sessions ({}ms)",
                            res.new_sessions, res.updated_sessions, res.status.total_sessions, res.sync_ms
                        );
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::warn!("Personal AI Vault auto-sync error: {e}"),
                    Err(e) => tracing::warn!("Personal AI Vault task join error: {e}"),
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });

    // 3. Local 15s reset-timer, idle-5h & auto-redeem watcher (ZERO API calls while ticking)
    let st = Arc::clone(state);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(8)).await;
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        let mut expired_not_before: HashMap<String, (DateTime<Utc>, u32)> = HashMap::new();
        let mut next_failover_check = Instant::now();
        loop {
            ticker.tick().await;
            let now = Utc::now();
            if expired_not_before.len() > 128 {
                expired_not_before.retain(|_, (nb, _)| (*nb - now).num_minutes() > -60);
            }
            let upcoming = st.news.read().await.upcoming_resets.clone();
            let finalized_redeem_keys = redeem_keys_without_expiry_alert(&*st.auto_redeem_state.lock().await, now);
            let settings_guard = st.notification_settings_lock.lock().await;
            let persisted = st.store.snapshot_arc().await;
            st.notifier.move_account_cooldowns(&persisted.merged_account_ids);
            let mut to_refresh = st.notifier.evaluate_reset_timers(
                &persisted.accounts,
                &upcoming,
                &persisted.auto_redeem_banked,
                &finalized_redeem_keys,
                &persisted.notifications,
            ).await;
            drop(settings_guard);

            for acc in persisted.accounts.iter().filter(|a| a.enabled && !(a.source == AccountSource::Manual && a.credentials.is_none())) {
                let claude_backoff = (acc.provider == ProviderKind::Claude).then(|| providers::claude::auto_backoff_deadline(&acc.id, now)).flatten();
                for win in &acc.windows {
                    let Some(reset_at) = win.resets_at.filter(|&r| r <= now) else { continue };
                    let key = format!("{}:{}:{}", acc.id, win.id, reset_at.timestamp());
                    let (ready, prev) = expired_not_before.get(&key).map_or((true, 0), |&(nb, att)| (now >= nb, att));
                    if !ready { continue; }
                    if let Some(deadline) = claude_backoff {
                        expired_not_before.insert(key, (deadline + chrono::Duration::seconds(5), prev));
                        continue;
                    }
                    let delay = (45_i64.saturating_mul(1_i64 << prev.min(5))).min(900);
                    expired_not_before.insert(key, (now + chrono::Duration::seconds(delay), prev.saturating_add(1)));
                    if !to_refresh.contains(&acc.id) { to_refresh.push(acc.id.clone()); }
                }
            }

            let has_idle_5h = persisted.auto_start_5h.enabled && {
                let cooldowns = st.auto_start_last.lock().await;
                persisted.accounts.iter().any(|acc| {
                    acc.enabled && !acc.is_weekly_only() && !is_auto_start_blocked_by_error(acc.last_error.as_deref())
                        && provider_auto_start_enabled(&persisted.auto_start_5h, acc.provider)
                        && startable_5h_windows(acc, now).iter().any(|(wid, _)| cooldowns.get(&format!("{}:{wid}", acc.id)).is_none_or(|&(nb, _)| now >= nb))
                })
            };
            let has_due_redeem = has_any_due_auto_redeem(&persisted, &*st.auto_redeem_state.lock().await, now);
            let failover_due = Instant::now() >= next_failover_check && (persisted.auto_failover.any_provider_enabled() || has_failover_candidate(&persisted, now));
            if failover_due { next_failover_check = Instant::now() + Duration::from_secs(60); }
            if !to_refresh.is_empty() || has_idle_5h || has_due_redeem || failover_due {
                let st_ref = Arc::clone(&st);
                tokio::spawn(async move {
                    let mut any_synced = false;
                    if !to_refresh.is_empty() {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        for acc_id in to_refresh {
                            if st_ref.store.account_by_id(&acc_id).await.is_some_and(|c| !should_run_reset_sync_after_grace(&c, now, Utc::now())) {
                                continue;
                            }
                            let _ = sync_account_serialized_with_mode(&st_ref, &acc_id, providers::SyncMode::Reset).await;
                            any_synced = true;
                        }
                        if any_synced { evaluate_notifications_now(&st_ref).await; }
                    }
                    if has_due_redeem { run_auto_redeem_banked_pass(&st_ref).await; }
                    if failover_due || any_synced { run_auto_failover(&st_ref.switch_checks); }
                    if has_idle_5h { run_auto_start_5h_pass(&st_ref).await; }
                });
            }
        }
    });

    // 4. Startup warmups: status, local identity caches, news, discovery & initial sync
    let st = Arc::clone(state);
    tokio::spawn(async move { st.set_service_status(status::fetch_service_statuses(&st.http).await).await; });
    let lock = Arc::clone(&state.switch_locks[ProviderKind::Antigravity as usize]);
    tokio::spawn(async move { let _g = lock.lock().await; providers::antigravity::refresh_active_local_email_cache().await; });
    let st = Arc::clone(state);
    tokio::spawn(async move {
        if st.store.snapshot_arc().await.accounts.iter().any(|a| a.provider == ProviderKind::Claude && a.enabled) {
            let _g = st.switch_locks[ProviderKind::Claude as usize].lock().await;
            providers::claude::refresh_active_local_identity_cache().await;
        }
    });
    let st = Arc::clone(state);
    tokio::spawn(async move {
        if let Ok(o) = tokio::task::spawn_blocking(local_isolation::enforce_claude_local_only_lockdown).await && !o.errors.is_empty() {
            tracing::warn!("Claude local-only lockdown warnings: {}", o.errors.join("; "));
        }
        tokio::join!(
            async { st.set_news(news::fetch_news(&st.http).await).await; },
            async {
                if let Err(e) = discover_accounts(&st, false, true).await { tracing::warn!("Local account discovery failed: {e}"); }
                refresh_all_accounts_with_mode(&st, providers::SyncMode::Auto).await;
            },
        );
        let _ = st.api_credits.sync_all_admin_costs(&st.store).await;
        run_post_sync_passes(&st, false).await;
        run_auto_redeem_banked_pass(&st).await;
        run_auto_start_5h_pass(&st).await;
    });

    // 5. Periodic background refresh + accelerated overage polling
    let st = Arc::clone(state);
    tokio::spawn(async move {
        let mut last_overage = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let snap = st.store.snapshot_arc().await;
            let base_interval = Duration::from_secs(u64::from(normalized_sync_interval_mins(snap.sync_interval_mins)) * 60);
            let (now_inst, now_wall) = (tokio::time::Instant::now(), Utc::now());
            let (last_inst, last_wall) = *st.last_full_refresh.lock().await;

            if is_interval_elapsed(last_inst, last_wall, base_interval, now_inst, now_wall) {
                *st.last_full_refresh.lock().await = (now_inst, now_wall);
                if let Ok(o) = tokio::task::spawn_blocking(local_isolation::enforce_claude_local_only_lockdown).await && o.desktop_config_flipped {
                    notifier::enqueue_notification(
                        "🔒 Claude Remote Control 자동 재차단",
                        "Claude.app 설정에서 원격 제어가 다시 켜져 있어 자동으로 껐습니다. Claude.app을 재시작하면 반영됩니다.",
                        "open_dashboard",
                    );
                }
                last_overage.clear();
                let full = Arc::clone(&st);
                tokio::spawn(async move {
                    run_full_refresh_cycle(&full, providers::SyncMode::Auto, true, true).await;
                    let _ = compute_analytics_for_state(&full, analytics::AnalyticsRange::Days30).await;
                });
                continue;
            }
            let dash = snap.auto_failover.any_provider_enabled().then(|| advisor::build_dashboard(&snap, NewsSnapshot::default(), "en"));
            let due = select_due_overage_account_ids(&snap.accounts, dash.as_ref(), Some(&st),
                &last_overage, (last_inst, last_wall), (now_inst, now_wall));
            if !due.is_empty() {
                for id in &due { last_overage.insert(id.clone(), (now_inst, now_wall)); }
                let fast = Arc::clone(&st);
                tokio::spawn(async move {
                    tokio::join!(
                        refresh_provider_accounts(&fast, &due, ProviderKind::Codex, providers::SyncMode::Auto, true),
                        refresh_provider_accounts(&fast, &due, ProviderKind::Claude, providers::SyncMode::Auto, true),
                        refresh_provider_accounts(&fast, &due, ProviderKind::Antigravity, providers::SyncMode::Auto, true),
                    );
                    evaluate_notifications_now(&fast).await;
                });
            }
        }
    });
}

fn build_api_router(bots_mgr: Arc<bots::BotManager>) -> Router<Arc<AppState>> {
    Router::new()
        .nest_service("/bots", bots::api::router(bots_mgr))
        .route("/perks", get(get_perks))
        .route("/settings/region", patch(patch_region))
        .route("/accounts/{id}/perks/{perk_id}/claim", post(claim_perk))
        .route("/accounts/{id}/perks/{perk_id}/open", post(open_perk))
        .route_layer(axum::middleware::map_response(sanitize_perks_rejection))
        .route("/api-credits/status", get(get_api_credits_status))
        .route("/api-credits/discover-keys", post(post_discover_api_keys))
        .route("/api-credits/sync", post(post_sync_all_api_credits))
        .route("/api-credits/run", post(post_api_credits_run).layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)))
        .route("/accounts/{id}/api-key", post(post_account_api_key).delete(delete_account_api_key))
        .route("/accounts/{id}/admin-api-key", post(post_account_admin_api_key).delete(delete_account_admin_api_key))
        .route("/accounts/{id}/api-credits/sync", post(post_sync_account_api_credits))
        .route("/accounts/{id}/api-credits/web-balance-parse", post(post_api_credit_web_balance_parse))
        .route("/accounts/{id}/api-key/open-keys", post(post_open_account_api_keys_page))
        .route("/accounts/{id}/api-key/test", post(post_test_account_api_key))
        .route("/accounts/{id}/api-key/reset-exhausted", post(post_reset_account_api_key_exhausted))
        .route("/health", get(health))
        .route("/dashboard", get(get_dashboard))
        .route("/cook", get(get_cook_order))
        .route("/refresh", post(post_refresh_all))
        .route("/discover", post(post_discover))
        .route("/accounts", post(post_manual_account))
        .route("/accounts/{id}", patch(patch_account).delete(delete_account))
        .route("/accounts/{id}/refresh", post(post_refresh_one))
        .route("/accounts/{id}/activate-api-credits", post(post_activate_api_credits).delete(delete_activate_api_credits))
        .route("/accounts/{id}/activate-codex", post(|State(s), Path(id), Query(q)| activate_provider(s, id, q, ProviderKind::Codex)))
        .route("/accounts/{id}/activate-claude", post(|State(s), Path(id), Query(q)| activate_provider(s, id, q, ProviderKind::Claude)))
        .route("/accounts/{id}/activate-antigravity", post(|State(s), Path(id), Query(q)| activate_provider(s, id, q, ProviderKind::Antigravity)))
        .route("/accounts/{id}/start-5h", post(post_start_5h_window))
        .route("/accounts/{id}/probe-reset", post(post_probe_account_reset))
        .route("/accounts/{id}/open-usage", post(post_open_account_usage))
        .route("/accounts/{id}/open-claude-app", post(post_open_claude_app))
        .route("/accounts/{id}/google-billing-parse", post(post_google_billing_parse))
        .route("/accounts/{id}/claude-billing-parse", post(post_claude_billing_parse))
        .route("/accounts/{id}/banked-resets/{credit_id}/use", post(post_use_banked_reset))
        .route("/browsers", get(get_browsers))
        .route("/analytics", get(get_analytics))
        .route("/analytics/export", get(get_analytics_export).post(post_analytics_export_file))
        .route("/recap", get(get_recap))
        .route("/recap/save-images", post(post_recap_save_images).layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)))
        .route("/vault/status", get(get_vault_status))
        .route("/vault/sync", post(post_vault_sync))
        .route("/vault/settings", patch(patch_vault_settings))
        .route("/vault/search", get(get_vault_search))
        .route("/vault/session", get(get_vault_session))
        .route("/vault/export", post(post_vault_export))
        .route("/vault/open-folder", post(post_vault_open_folder))
        .route("/status", get(get_service_status))
        .route("/prefs", patch(patch_prefs))
        .route("/auto-start-5h", patch(patch_auto_start_5h))
        .route("/auto-redeem-banked", patch(patch_auto_redeem_banked))
        .route("/auto-failover", patch(patch_auto_failover))
        .route("/policies/protected-capacity", post(post_protected_capacity))
        .route("/quotas/simulate", get(get_quotas_simulate))
        .route("/relay/preview", post(chat_api::post_relay_preview))
        .route("/relay/execute", post(chat_api::post_relay_execute))
        .route("/news/refresh", post(post_refresh_news))
        .route("/promos", post(post_promo))
        .route("/promos/{id}", delete(delete_promo))
        .route("/notifications", patch(patch_notifications))
        .route("/notifications/test", post(post_test_notification))
        .route("/notifications/drain", get(get_drain_notifications))
        .route("/notifications/history", get(get_notification_history).delete(delete_all_notification_history))
        .route("/notifications/history/read", post(post_mark_notifications_read))
        .route("/notifications/history/delete-batch", post(post_delete_notification_history_batch))
        .route("/notifications/history/{id}", delete(delete_notification_history_item))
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
        .route("/sessions/search", get(get_sessions_search))
        .route("/sessions/{provider}/recovery", get(chat_api::get_harness_thread_recovery))
        .route("/sessions/{provider}/recover", post(chat_api::post_harness_thread_recover))
        .route("/sessions/{provider}/{id}", get(get_session_detail))
        .route("/sessions/{provider}/{id}/swarm", get(chat_api::get_session_swarm))
        .route("/sessions/{provider}/{id}/swarm/screenshot", get(chat_api::get_session_swarm_screenshot))
        .route("/sessions/open", post(post_open_native_app))
        .route("/sessions/send", post(post_send_session_prompt))
        .route("/sessions/stop", post(post_stop_session_run))
        .route("/sessions/new", post(post_start_new_session))
        .route("/harness/capabilities", get(chat_api::get_harness_capabilities))
        .route("/harness/commands", get(chat_api::desktop_harness::commands))
        .route("/harness/files", get(chat_api::desktop_harness::files))
        .route(
            "/harness/attachments",
            post(chat_api::desktop_harness::attachments)
                .layer(axum::extract::DefaultBodyLimit::max(chat_api::desktop_harness::REQUEST_LIMIT)),
        )
        .route("/harness/preview-image", post(chat_api::preview_image).layer(axum::extract::DefaultBodyLimit::max(16384)))
        .route("/harness/attachments/{id}", get(chat_api::desktop_harness::get_attachment))
        .route("/harness/threads", get(chat_api::get_harness_threads).post(chat_api::post_harness_thread))
        .route("/harness/threads/{id}/receipts/{cmd}", get(chat_api::get_message_receipt))
        .route("/harness/threads/{id}", get(chat_api::get_harness_thread_snapshot).delete(chat_api::delete_harness_thread))
        .route("/harness/git-status", get(chat_api::get_harness_git_status))
        .route("/harness/git-diff", get(chat_api::get_harness_git_diff))
        .route("/harness/workspaces", get(chat_api::get_harness_workspaces))
        .route("/harness/cwd-check", get(chat_api::get_harness_cwd_check))
        .route("/harness/pick-folder", post(chat_api::post_harness_pick_folder))
        .route("/harness/worktrees", get(chat_api::get_harness_worktrees).post(chat_api::post_harness_worktree).delete(chat_api::delete_harness_worktree))
        .route("/harness/worktrees/merge", post(chat_api::post_harness_worktree_merge))
        .route("/harness/worktrees/prune", post(chat_api::post_harness_worktrees_prune))
        .route("/harness/threads/{id}/share", patch(chat_api::patch_harness_share))
        .route("/harness/threads/{id}/turns", post(chat_api::post_harness_turn))
        .route("/harness/threads/{id}/steer", post(chat_api::post_harness_steer))
        .route("/harness/threads/{id}/interrupt", post(chat_api::post_harness_interrupt))
        .route("/harness/threads/{id}/command", post(chat_api::post_harness_thread_command))
        .route("/harness/threads/{id}/side-question", post(chat_api::post_harness_side_question))
        .route("/harness/threads/{id}/snooze", get(chat_api::get_thread_snooze).post(chat_api::set_thread_snooze))
        .route("/harness/threads/{id}/checks", get(chat_api::thread_checks))
        .route("/harness/threads/{id}/recovery", get(chat_api::get_harness_thread_recovery))
        .route("/harness/threads/{id}/recover", post(chat_api::post_harness_thread_recover))
        .route("/harness/threads/{id}/recovery/dismiss", post(chat_api::post_harness_thread_recovery_dismiss))
        .route("/harness/threads/{id}/settings", patch(chat_api::patch_harness_settings))
        .route("/harness/threads/{id}/switch", post(chat_api::post_harness_switch))
        .route("/harness/threads/{id}/detach", post(chat_api::post_harness_detach))
        .route("/harness/approvals/{approval_id}", post(chat_api::post_harness_approval))
        .nest_service("/peers", peers::router())
        .route("/remote/status", get(chat_api::get_remote_status))
        .route("/remote/isolation", get(get_local_isolation))
        .route("/remote/isolation/action", post(post_local_isolation_action))
        .route("/remote/enable", post(chat_api::post_remote_enable))
        .route("/remote/disable", post(chat_api::post_remote_disable))
        .route("/remote/ensure", post(chat_api::post_remote_ensure))
        .route("/remote/pairings", post(chat_api::post_remote_pairing))
        .route("/remote/devices/{device_id}", delete(chat_api::delete_remote_device).patch(chat_api::patch_remote_device))
        .route("/setup/status", get(get_setup_status))
        .route("/setup/open-settings", post(post_open_settings))
        .route("/setup/install-cli", post(post_install_cli))
        .route("/setup/autostart", post(post_set_launch_at_login))
        .route("/setup/app-ax", post(post_parent_app_ax))
        .route("/update/status", get(get_update_status))
        .route("/update/check", get(get_update_check))
        .route("/update/apply", post(post_update_apply))
        .route("/update/prefs", patch(patch_update_prefs))
        .fallback(chat_api::api_not_found)
}

fn build_v1_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    use api_credits::ProxyKind::*;
    Router::new()
        .route("/models", get(proxy_v1_models))
        .route("/chat/completions", proxy_v1(OpenAiChat))
        .route("/responses", proxy_v1(OpenAiResponses))
        .route("/embeddings", post(proxy_v1_embeddings))
        .route("/images/generations", proxy_v1(OpenAiImages))
        .route("/messages", proxy_v1(AnthropicMessages))
        .route("/messages/count_tokens", proxy_v1(AnthropicCountTokens))
        .route("/anthropic/v1/messages", proxy_v1(AnthropicMessages))
        .route("/anthropic/v1/messages/count_tokens", proxy_v1(AnthropicCountTokens))
        .fallback(proxy_v1_not_found)
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        .route_layer(axum::middleware::from_fn_with_state(state, require_v1_proxy_auth))
}

fn build_v1beta_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/models/{*rest}", post(proxy_v1beta_gemini_native))
        .fallback(proxy_v1_not_found)
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        .route_layer(axum::middleware::from_fn_with_state(state, require_v1_proxy_auth))
}

#[cfg(unix)]
async fn wait_for_parent_exit() {
    let Some(expected) = std::env::var("NOCAP_PARENT_PID").ok().and_then(|p| p.parse::<u32>().ok()).filter(|&p| p > 1) else {
        return std::future::pending().await;
    };
    while std::os::unix::process::parent_id() == expected { tokio::time::sleep(Duration::from_secs(2)).await; }
    tracing::info!("Parent app exited, shutting down nocap-server");
}

fn telegram_notice_enabled(action: &str, title: &str, sessions: bool, alerts: bool) -> bool {
    if action == "open_bots" || action.starts_with("bot_needs_you:") || action.starts_with("bot_run_done:") {
        return sessions || alerts;
    }
    if matches!(action, "open_sessions" | "open_session_chat") || harness::is_completion_notice(title) { sessions } else { alerts }
}

fn local_origins() -> &'static [String] {
    static ORIGINS: OnceLock<Box<[String]>> = OnceLock::new();
    ORIGINS.get_or_init(|| {
        let p = server_port();
        #[allow(unused_mut)]
        let mut v = vec![format!("http://127.0.0.1:{p}"), format!("http://localhost:{p}"), format!("http://[::1]:{p}")];
        #[cfg(debug_assertions)]
        v.extend(["http://127.0.0.1:5173".into(), "http://localhost:5173".into()]);
        v.into_boxed_slice()
    })
}
fn allowed_local_origins() -> Vec<HeaderValue> { local_origins().iter().filter_map(|s| HeaderValue::from_str(s).ok()).collect() }
fn is_allowed_origin(origin: &str) -> bool { let t = origin.trim(); local_origins().iter().any(|o| o == t) }
fn is_allowed_host(host: &str) -> bool {
    static HOSTS: OnceLock<[String; 3]> = OnceLock::new();
    let h = host.trim();
    HOSTS.get_or_init(|| {
        let p = server_port();
        [format!("127.0.0.1:{p}"), format!("localhost:{p}"), format!("[::1]:{p}")]
    }).iter().any(|allowed| h.eq_ignore_ascii_case(allowed))
}

fn check_local_headers(headers: &HeaderMap) -> Result<(), &'static str> {
    let mut hosts = headers.get_all(header::HOST).iter();
    if !hosts.next().and_then(|v| v.to_str().ok()).is_some_and(is_allowed_host) || hosts.next().is_some() {
        return Err("Forbidden host");
    }
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if let Some(o) = origins.next() && (!o.to_str().is_ok_and(is_allowed_origin) || origins.next().is_some()) {
        return Err("Forbidden origin");
    }
    Ok(())
}

async fn local_security_middleware(req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next) -> Resp {
    if let Err(msg) = check_local_headers(req.headers()) { return (StatusCode::FORBIDDEN, msg).into_response(); }
    let (path, method) = (req.uri().path(), req.method());
    let is_oauth_cb = method == Method::GET && path == "/api/oauth/google/callback";
    if path.starts_with("/api/") || path.starts_with("/ws/") || path.starts_with("/v1/") || path.starts_with("/v1beta/") {
        if let Some(sfs) = req.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            let allowed = matches!(sfs, "same-origin" | "none")
                || (is_oauth_cb && req.headers().get("sec-fetch-mode").and_then(|v| v.to_str().ok()) == Some("navigate"));
            if !allowed { return (StatusCode::FORBIDDEN, "Forbidden cross-site API request").into_response(); }
        }
        if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
            && let Some(referer) = req.headers().get(header::REFERER).and_then(|v| v.to_str().ok())
            && !url::Url::parse(referer).ok().map(|u| u.origin().ascii_serialization()).is_some_and(|o| is_allowed_origin(&o))
        {
            return (StatusCode::FORBIDDEN, "Forbidden referer").into_response();
        }
    }
    let mut resp = next.run(req).await;
    restrict_framing_to_same_origin(resp.headers_mut());
    resp
}

/// Blocks cross-origin clickjacking while the same-origin `/recap?embed=1` iframe keeps working.
fn restrict_framing_to_same_origin(headers: &mut HeaderMap) {
    headers.entry(header::X_FRAME_OPTIONS).or_insert(HeaderValue::from_static("SAMEORIGIN"));
    let declared = headers.get_all(header::CONTENT_SECURITY_POLICY).iter().filter_map(|v| v.to_str().ok())
        .flat_map(|csp| csp.split([';', ','])).filter_map(|d| d.split_whitespace().next())
        .any(|name| name.eq_ignore_ascii_case("frame-ancestors"));
    // Appended, not merged: browsers enforce every CSP header, so an existing policy keeps its own restrictions.
    if !declared { headers.append(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("frame-ancestors 'self'")); }
}

async fn cache_headers_middleware(req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next) -> Resp {
    let (get_or_head, path) = (matches!(req.method(), &Method::GET | &Method::HEAD), req.uri().path().to_owned());
    let mut resp = next.run(req).await;
    if resp.headers().contains_key(header::CACHE_CONTROL) { return resp; }
    let is_html = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|ct| ct.starts_with("text/html"));
    let cc = if get_or_head && resp.status() == StatusCode::OK && path.starts_with("/assets/") && !path.ends_with(".html") && !is_html {
        "public, max-age=31536000, immutable"
    } else if resp.headers().contains_key(header::ETAG) {
        "no-cache"
    } else if path == "/" || path.ends_with(".html") || !path.starts_with("/assets/") || is_html {
        "no-cache, no-store, must-revalidate"
    } else {
        return resp;
    };
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cc));
    resp
}

fn resolve_web_dist() -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Ok(exe) = std::env::current_exe() && let Some(parent) = exe.parent() {
        candidates.push(parent.join("web/dist"));
        if let Some(root) = parent.parent().and_then(|p| p.parent()) { candidates.push(root.join("web/dist")); }
    }
    if let Ok(cwd) = std::env::current_dir() { candidates.push(cwd.join("web/dist")); }
    candidates.push(PathBuf::from("/Applications/nocap.app/Contents/Resources/web/dist"));
    candidates.into_iter().find(|d| d.join("index.html").is_file())
}

fn normalized_sync_interval_mins(raw: u32) -> u32 { match raw { 5 | 10 | 15 | 30 => raw, _ => 10 } }
fn overage_poll_interval(provider: ProviderKind) -> Duration { Duration::from_secs(if provider == ProviderKind::Claude { 300 } else { 120 }) }
fn is_near_overage_account(acc: &AccountRecord) -> bool {
    acc.enabled && acc.extra_credits_balance.is_some_and(|b| b > 0.0)
        && acc.windows.iter().any(|w| (is_aggregate_weekly_window(w) || is_primary_5h_window(w)) && w.remaining_percent.is_some_and(|r| r <= 15.0))
}
fn is_interval_elapsed(si: tokio::time::Instant, sw: DateTime<Utc>, interval: Duration, ni: tokio::time::Instant, nw: DateTime<Utc>) -> bool {
    ni.saturating_duration_since(si) >= interval || nw - sw >= chrono::Duration::from_std(interval).unwrap_or(chrono::Duration::MAX)
}
fn near_switch_limit(dash: &DashboardResponse, cur: &PublicAccount, now: DateTime<Utc>, model: Option<&'static str>) -> bool {
    let settings = &dash.auto_failover;
    let mut rule = BackupRule::new(settings.threshold_percent, 0);
    rule.model = model;
    cur.is_active_local && (cur.has_credentials || cur.provider == ProviderKind::Antigravity && cur.source == AccountSource::LocalAuto) && cur.enabled && settings.provider_enabled(cur.provider)
        && routing::public_switch_quota_at(cur, settings.threshold_percent, now, model).lowest.is_some_and(|m| m.percent <= settings.threshold_percent + 10)
        && select_failover_backup(rule, &dash.accounts, cur, &dash.protected_capacity, now).is_some()
}

fn select_due_overage_account_ids(
    accounts: &[AccountRecord], dash: Option<&DashboardResponse>, state: Option<&AppState>,
    last_overage: &HashMap<String, SyncTime>,
    last_full: (tokio::time::Instant, DateTime<Utc>),
    now: (tokio::time::Instant, DateTime<Utc>),
) -> Vec<String> {
    let near: HashSet<_> = dash.into_iter().flat_map(|d| d.accounts.iter()
        .filter(move |a| near_switch_limit(d, a, now.1, state.and_then(|s| switch_model(s, a.provider)))).map(|a| a.id.as_str())).collect();
    accounts.iter().filter(|a| is_near_overage_account(a) || near.contains(a.id.as_str())).filter(|a| {
        if providers::auto_backoff(a.provider, &a.id, now.1).is_some() { return false; }
        let (si, sw) = if is_near_overage_account(a) { last_overage.get(&a.id).copied() }
            else { state.and_then(|s| s.sync_attempts.lock().unwrap_or_else(|e| e.into_inner()).get(&a.id).copied()) }
            .unwrap_or(last_full);
        is_interval_elapsed(si, sw, overage_poll_interval(a.provider), now.0, now.1)
    }).map(|a| a.id.clone()).collect()
}
fn synced_within(acc: &AccountRecord, now: DateTime<Utc>, secs: i64) -> bool {
    acc.last_error.is_none() && acc.last_synced_at.is_some_and(|t| { let age = now - t; age >= chrono::Duration::zero() && age < chrono::Duration::seconds(secs) })
}
fn is_fresh_for_auto_sync(acc: &AccountRecord, now: DateTime<Utc>) -> bool { synced_within(acc, now, if acc.provider == ProviderKind::Claude { 90 } else { 20 }) }
fn is_just_synced_cleanly(acc: &AccountRecord, now: DateTime<Utc>) -> bool { synced_within(acc, now, if acc.provider == ProviderKind::Claude { 15 } else { 5 }) }
fn has_expired_window(acc: &AccountRecord, now: DateTime<Utc>) -> bool { acc.windows.iter().any(|w| w.resets_at.is_some_and(|r| r <= now)) }
fn should_run_reset_sync_after_grace(acc: &AccountRecord, read_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    !(acc.last_error.is_none() && acc.last_synced_at.is_some_and(|t| t >= read_at) && !has_expired_window(acc, now))
}
fn sync_mode_rank(m: providers::SyncMode) -> u8 { match m { providers::SyncMode::Auto => 0, providers::SyncMode::Reset => 1, providers::SyncMode::Manual => 2 } }
fn is_auto_start_blocked_by_error(e: Option<&str>) -> bool { e.is_some_and(|e| is_auth_error(e) || is_rate_limit_error(e)) }
fn auto_start_error_backoff_mins(prev: u32, e: &str) -> (i64, u32) {
    let f = prev.saturating_add(1);
    (if is_auth_error(e) { 60 } else { match f { 1 => 2, 2 => 5, 3 => 15, 4 => 30, _ => 60 } }, f)
}

async fn sync_account_serialized(state: &AppState, account_id: &str) -> Option<AccountRecord> {
    sync_account_serialized_with_mode(state, account_id, providers::SyncMode::Manual).await
}

async fn sync_account_serialized_with_mode(state: &AppState, account_id: &str, mode: providers::SyncMode) -> Option<AccountRecord> {
    let result = sync_account_request(state, account_id, mode, false, false).await;
    if let Some(a) = &result && a.last_error.is_none() && (state.store.read_arc().auto_failover_enabled(a.provider) || state.store.read_arc().notifications.enabled) {
        state.switch_checks[a.provider as usize].notify_one();
    }
    result
}

async fn sync_account_request(state: &AppState, account_id: &str, mode: providers::SyncMode, force: bool, extra: bool) -> Option<AccountRecord> {
    for attempt in 0..2 {
        let acc_lock = state.account_locks.lock_for_account(account_id).await;
        let (tx, inflight_guard) = match state.sync_inflight.acquire_or_join(account_id) {
            InflightSlot::Joined(mut rx) => {
                if let Ok(done) = rx.wait_for(|v| v.is_some()).await && let Some((lm, attempted, res)) = done.clone() {
                    if attempt == 0 && (force || !attempted && sync_mode_rank(mode) > sync_mode_rank(lm)) { continue; }
                    return res;
                }
                return state.store.account_by_id(account_id).await;
            }
            InflightSlot::Leader(tx, guard) => (tx, guard),
        };
        let (store, http, bots, id) = (Arc::clone(&state.store), state.http.clone(), Arc::clone(&state.bots), account_id.to_owned());
        let attempts = Arc::clone(&state.sync_attempts);
        return tokio::spawn(async move {
            let _ig = inflight_guard;
            let _g = acc_lock.lock().await;
            let (attempted, result) = match store.account_by_id(&id).await {
                None => (false, None),
                Some(acc) => sync_locked(&store, &http, &attempts, acc, mode, force, extra).await,
            };
            drop(_ig);
            // Runs held for a quota reset re-check the fresh numbers now instead of at their planned wake time.
            if attempted && result.is_some() { bots.notify_quota_updated(); }
            let _ = tx.send(Some((mode, attempted, result.clone())));
            result
        }).await.ok().flatten();
    }
    state.store.account_by_id(account_id).await
}

async fn sync_locked(store: &Store, http: &Client, attempts: &StdMutex<HashMap<String, SyncTime>>,
    mut acc: AccountRecord, mode: providers::SyncMode, force: bool, extra: bool) -> (bool, Option<AccountRecord>) {
    let now = Utc::now();
    let provider = acc.provider;
    if mode != providers::SyncMode::Manual && (!acc.enabled || providers::auto_backoff(provider, &acc.id, now).is_some()) {
        return (false, Some(acc));
    }
    let skip = match mode {
        providers::SyncMode::Auto => is_fresh_for_auto_sync(&acc, now),
        providers::SyncMode::Reset => is_just_synced_cleanly(&acc, now) && !has_expired_window(&acc, now),
        providers::SyncMode::Manual => is_just_synced_cleanly(&acc, now),
    };
    if skip && !force { return (false, Some(acc)); }
    let start = (tokio::time::Instant::now(), now);
    {
        let mut attempts = attempts.lock().unwrap_or_else(|e| e.into_inner());
        if extra && attempts.get(&acc.id)
            .is_some_and(|t| !remaining_delay(*t, overage_poll_interval(provider), start).is_zero()) {
            return (false, Some(acc));
        }
        attempts.insert(acc.id.clone(), start);
    }
    let pre = acc.credentials.clone();
    let rotate = !force || !store.read_arc().auto_failover_enabled(provider);
    if !providers::sync_usage(http, &mut acc, mode, rotate).await { return (false, Some(acc)); }
    let result = match store.merge_sync_result_guarded(&acc, pre.as_ref(), true).await {
        Ok(a) => a,
        Err(_) => store.merge_sync_result_guarded(&acc, pre.as_ref(), true).await.unwrap_or_else(|_| {
            tracing::warn!("Could not save {} usage", provider.display_name());
            None
        }),
    };
    if acc.last_error.is_none() { release_recovered_switch_holds(store, provider).await; }
    (true, result)
}

async fn refresh_all_accounts(state: &AppState) { refresh_all_accounts_with_mode(state, providers::SyncMode::Manual).await; }
async fn refresh_all_accounts_with_mode(state: &AppState, mode: providers::SyncMode) {
    if let Ok(_g) = state.switch_locks[ProviderKind::Antigravity as usize].try_lock() { providers::antigravity::refresh_active_local_email_cache().await; }
    let ids = state.store.enabled_account_ids().await;
    tokio::join!(
        refresh_provider_accounts(state, &ids, ProviderKind::Codex, mode, false),
        refresh_provider_accounts(state, &ids, ProviderKind::Claude, mode, false),
        refresh_provider_accounts(state, &ids, ProviderKind::Antigravity, mode, false),
    );
}
/// Accounts of one provider stay strictly sequential; only distinct providers sync concurrently.
async fn refresh_provider_accounts(state: &AppState, ids: &[String], provider: ProviderKind, mode: providers::SyncMode, fast_only: bool) {
    for id in ids {
        let s = state.store.read_arc();
        let Some(acc) = s.accounts.iter().find(|a| &a.id == id && a.provider == provider && a.enabled) else { continue };
        let extra = fast_only && !is_near_overage_account(acc);
        if extra {
            if !s.auto_failover_enabled(provider) { continue; }
            let dash = advisor::build_dashboard(&s, NewsSnapshot::default(), "en");
            if !dash.accounts.iter().any(|a| &a.id == id && near_switch_limit(&dash, a, Utc::now(), switch_model(state, provider))) { continue; }
        }
        let result = sync_account_request(state, id, mode, false, extra).await;
        if s.auto_failover_enabled(provider) && result.is_some_and(|a| a.last_error.is_none()) {
            state.switch_checks[provider as usize].notify_one();
        }
    }
    if state.store.read_arc().notifications.enabled { state.switch_checks[provider as usize].notify_one(); }
}
fn provider_auto_start_enabled(cfg: &AutoStart5hSettings, p: ProviderKind) -> bool {
    match p { ProviderKind::Claude => cfg.claude, ProviderKind::Antigravity => cfg.antigravity, ProviderKind::Codex => cfg.codex }
}

// ---- Health, Isolation & Perks ----

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let ui_ok = match state.web_dist.as_ref() { Some(d) => tokio::fs::try_exists(d.join("index.html")).await.unwrap_or(false), None => false };
    #[cfg(target_os = "macos")]
    let managed = desktop_server::managed();
    #[cfg(not(target_os = "macos"))]
    let managed = false;
    Json(serde_json::json!({ "ok": true, "ui_ok": ui_ok, "desktop_server": managed, "active_work": has_active_work(&state), "app": "nocap", "version": updater::CURRENT_VERSION, "commit": updater::CURRENT_COMMIT, "pid": std::process::id() }))
}

#[derive(Deserialize)] struct IsolationActionReq { provider: String }
async fn get_local_isolation() -> impl IntoResponse { Json(local_isolation::inspect_local_isolation().await) }
async fn post_local_isolation_action(Json(req): Json<IsolationActionReq>) -> Resp { ok_or_err(local_isolation::stop_provider_remote(req.provider.trim()).await, StatusCode::BAD_REQUEST) }

#[derive(Deserialize, Default)] struct LangQuery { lang: Option<String>, suggestion: Option<bool> }
impl LangQuery { fn lang(&self) -> &str { self.lang.as_deref().unwrap_or("en") } }

#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct PerksQuery { country: Option<String>, lang: Option<String> }
#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct RegionPatchReq { default_country: Option<String> }
#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct ClaimPerkReq { claimed: bool }
#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct OpenPerkReq { browser: Option<String>, target: Option<String> }

async fn sanitize_perks_rejection(response: Resp) -> Resp {
    if response.status().is_client_error() && response.headers().get(header::CONTENT_TYPE).is_none_or(|h| h != "application/json") {
        return err(response.status(), "Invalid perks request");
    }
    response
}

fn optional_country(raw: Option<&str>) -> Result<Option<&'static str>, &'static str> {
    raw.filter(|s| !s.is_empty()).map(|s| perks::normalize_country_code(s).ok_or("Unsupported country code")).transpose()
}

fn perk_action_error(error: perks::PerkError) -> Resp {
    use perks::PerkError::*;
    let (s, m) = match error {
        UnknownPerk => (StatusCode::NOT_FOUND, "Unknown perk"),
        NotEligibleForAccount => (StatusCode::BAD_REQUEST, "Account is not eligible for this perk"),
        UnavailableInRegion => (StatusCode::BAD_REQUEST, "Perk unavailable in this region"),
        NoActionUrl => (StatusCode::BAD_REQUEST, "Perk has no action URL"),
    };
    err(s, m)
}

#[derive(serde::Serialize, Deserialize)] struct AccountPerks { account_id: String, perks: AccountPerksSummary }
#[derive(serde::Serialize, Deserialize)] struct PerksReport { default_country: Option<String>, resolved_default_country: String, accounts: Vec<AccountPerks> }

impl PerksReport {
    fn resolve(snapshot: &PersistedStore, country: Option<&str>, lang: &str) -> Self {
        let (tz, default, ko) = (perks::detect_host_iana_tz(), snapshot.default_country.as_deref(), lang.eq_ignore_ascii_case("ko"));
        let accounts = snapshot.accounts.iter().map(|a| AccountPerks {
            account_id: a.id.clone(), perks: perks::resolve_account_perks(a, default, tz.as_deref(), country, ko),
        }).collect();
        Self { default_country: snapshot.default_country.clone(), resolved_default_country: perks::resolve_default_country(default, tz.as_deref()).into(), accounts }
    }
    fn attach(self, dash: &mut DashboardResponse) {
        let mut by_id: HashMap<_, _> = self.accounts.into_iter().map(|r| (r.account_id, r.perks)).collect();
        for a in &mut dash.accounts { if let Some(s) = by_id.remove(&a.id) { a.perks = s; } }
    }
    fn text(self, snapshot: &PersistedStore, country: Option<&str>, lang: &str) -> String {
        let mut dash = advisor::build_dashboard(snapshot, NewsSnapshot::default(), lang);
        self.attach(&mut dash);
        perks::format_perks_text(&dash.accounts, &dash.resolved_default_country, country, lang.eq_ignore_ascii_case("ko"))
    }
}

async fn get_perks(State(state): State<Arc<AppState>>, Query(q): Query<PerksQuery>, headers: HeaderMap) -> Resp {
    let country = match optional_country(q.country.as_deref()) { Ok(c) => c, Err(m) => return err(StatusCode::BAD_REQUEST, m) };
    let lang = match q.lang.as_deref() { None | Some("en") => "en", Some("ko") => "ko", Some(_) => return err(StatusCode::BAD_REQUEST, "Language must be ko or en") };
    let is_text = headers.get(header::ACCEPT).is_some_and(|a| a == "text/plain");
    let key = format!("perks:{}:{lang}:{}", country.unwrap_or(""), u8::from(is_text));
    cached_get(&state, &headers, key, |s| s.store.generation(), Duration::from_secs(60), || async {
        let snapshot = state.store.snapshot_arc().await;
        let report = PerksReport::resolve(&snapshot, country, lang);
        if is_text { ("text/plain; charset=utf-8", Bytes::from(report.text(&snapshot, country, lang))) }
        else { ("application/json", Bytes::from(serde_json::to_vec(&report).unwrap_or_default())) }
    }).await
}

async fn patch_region(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, Json(req): Json<RegionPatchReq>) -> Resp {
    let country = match optional_country(req.default_country.as_deref().map(str::trim)) { Ok(c) => c.map(str::to_owned), Err(m) => return err(StatusCode::BAD_REQUEST, m) };
    if state.store.set_default_country(country).await.is_err() { return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not save region"); }
    let d = build_dashboard_full(&state, q.lang()).await;
    Json(serde_json::json!({ "ok": true, "default_country": d.default_country, "resolved_default_country": d.resolved_default_country, "dashboard": d })).into_response()
}

async fn claim_perk(State(state): State<Arc<AppState>>, Path((id, perk_id)): Path<(String, String)>, Query(q): Query<LangQuery>, Json(req): Json<ClaimPerkReq>) -> Resp {
    let result = {
        let lock = state.account_locks.lock_for_account(&id).await;
        let _g = lock.lock().await;
        let (dc, tz) = (state.store.snapshot_arc().await.default_country.clone(), perks::detect_host_iana_tz());
        state.store.update_account_if_changed(&id, |acc| {
            match perks::toggle_claimed_perk(acc, &perk_id, req.claimed, dc.as_deref(), tz.as_deref()) {
                Ok((cid, ch)) => (Ok(cid), ch),
                Err(e) => (Err(e), false),
            }
        }).await
    };
    let cid = match result {
        Ok(Some(Ok(cid))) => cid,
        Ok(Some(Err(e))) => return perk_action_error(e),
        Ok(None) => return err(StatusCode::NOT_FOUND, "Account not found"),
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not save claim"),
    };
    with_dashboard(&state, q.lang(), serde_json::json!({ "ok": true, "perk_id": cid, "claimed": req.claimed })).await
}

async fn open_perk(State(state): State<Arc<AppState>>, Path((id, perk_id)): Path<(String, String)>, body: Option<Json<OpenPerkReq>>) -> Resp {
    let snapshot = state.store.snapshot_arc().await;
    let Some(acc) = snapshot.accounts.iter().find(|a| a.id == id) else { return err(StatusCode::NOT_FOUND, "Account not found"); };
    let (tz, (browser, target)) = (perks::detect_host_iana_tz(), match body {
        Some(Json(r)) => (r.browser.filter(|s| !s.trim().is_empty()), r.target.filter(|s| !s.trim().is_empty())),
        None => (None, None),
    });
    let url = match perks::lookup_account_perk_target_action(acc, &perk_id, target.as_deref(), snapshot.default_country.as_deref(), tz.as_deref()) {
        Ok((_, u)) => u, Err(e) => return perk_action_error(e),
    };
    match open_url_in_browser(url, browser.as_deref().or(acc.preferred_browser.as_deref())).await {
        Ok(b) => Json(serde_json::json!({ "ok": true, "url": url, "browser": b })).into_response(),
        Err(_) => err(StatusCode::BAD_REQUEST, "Could not open perk in selected browser"),
    }
}

// ---- API Credits & Local /v1 Proxy ----

fn default_true_flag() -> bool { true }
#[derive(Deserialize)] #[serde(deny_unknown_fields)] struct SaveApiKeyReq { api_key: String, #[serde(default = "default_true_flag")] verify: bool }
#[derive(Deserialize, Default)] #[serde(deny_unknown_fields)] struct DiscoverApiKeysReq {}
#[derive(Deserialize, Default)] #[serde(deny_unknown_fields)] struct OpenApiKeysPageReq { #[serde(default)] browser: Option<String> }
#[derive(Deserialize)] struct SaveAdminApiKeyReq { admin_key: String }
#[derive(Deserialize, Default)] struct ApiCreditWebBalanceParseReq { #[serde(default)] detected_email: Option<String>, #[serde(default)] json_payload: Option<serde_json::Value>, #[serde(default)] body_text: Option<String> }

async fn build_api_credits_status(state: &AppState) -> api_credits::ApiCreditsStatusResponse {
    let (snap, recent) = (state.store.snapshot_arc().await, state.api_credits.recent_calls().await);
    api_credits::build_status_response(&snap, recent, state.api_credits.proxy_token(), Utc::now())
}

async fn get_api_credits_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Resp {
    cached_get(&state, &headers, "api-credits".into(), |s| s.store.generation(), Duration::from_secs(2), || async {
        ("application/json", Bytes::from(serde_json::to_vec(&build_api_credits_status(&state).await).unwrap_or_default()))
    }).await
}

async fn post_discover_api_keys(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, Json(_): Json<DiscoverApiKeysReq>) -> Resp {
    let r = state.api_credits.discover_local_api_keys(&state.store).await;
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true, "imported": r.imported, "scanned_candidates": r.scanned_candidates, "skipped_ambiguous": r.skipped_ambiguous })).await
}

async fn post_open_account_api_keys_page(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<OpenApiKeysPageReq>) -> Resp {
    let (lang, snap) = (q.lang(), state.store.snapshot_arc().await);
    let Some(acc) = snap.accounts.iter().find(|a| a.id == id) else { return err(StatusCode::NOT_FOUND, tr(lang, "Account not found.", "계정을 찾을 수 없습니다.")); };
    let chosen = match req.browser.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) if b.eq_ignore_ascii_case("default") => None, Some(b) => Some(b), None => acc.preferred_browser.as_deref(),
    };
    let url = api_credits::api_keys_url_for_account(acc, snap.default_country.as_deref(), perks::detect_host_iana_tz().as_deref());
    match open_url_in_browser(url, chosen).await {
        Ok(b) => Json(serde_json::json!({ "ok": true, "browser": b, "url": url })).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{}: {e}", tr(lang, "Failed to open browser", "브라우저 열기 실패"))),
    }
}

fn set_key_verification(meta: &mut ApiCreditVaultMeta, at: Option<DateTime<Utc>>, models: Vec<String>) {
    meta.verified_at = at;
    meta.verified_models = models;
    meta.last_error = None;
}

async fn post_account_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<SaveApiKeyReq>) -> Resp {
    let lang = tr(q.lang(), "en", "ko");
    let snap = state.store.snapshot_arc().await;
    let Some(acc) = snap.accounts.iter().find(|a| a.id == id).cloned() else { return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang); };
    let trimmed = req.api_key.trim();
    if let Err(msg) = api_credits::validate_key_for_provider(acc.provider, trimmed, lang) { return err(StatusCode::BAD_REQUEST, msg); }
    let (verified_at, verified_models) = if req.verify {
        match state.api_credits.verify_key(acc.provider, trimmed, lang).await { Ok(m) => (Some(Utc::now()), m), Err(m) => return err(StatusCode::BAD_REQUEST, m) }
    } else { (None, vec![]) };
    let cycle = api_credits::current_cycle_key(&acc, &snap, Utc::now());
    let (st_s, id_s, key_s, vm_s) = (Arc::clone(&state), id.clone(), trimmed.to_owned(), verified_models.clone());
    let hint = match tokio::spawn(async move {
        let lock = st_s.account_locks.lock_for_account(&id_s).await;
        let _g = lock.lock().await;
        let prior = st_s.api_credits.load_key(&id_s, lang).await.ok().flatten();
        let hint = st_s.api_credits.save_key(&id_s, &key_s, lang).await.map_err(|m| (StatusCode::INTERNAL_SERVER_ERROR, m))?;
        if let Err(msg) = st_s.store.update_api_credit_vault(&id_s, |slot| {
            let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
            meta.has_key = true; meta.key_hint = Some(hint.clone()); meta.exhausted_cycle_key = None;
            if meta.cycle_key.is_none() { meta.cycle_key = Some(cycle.clone()); }
            set_key_verification(meta, verified_at, vm_s);
        }).await {
            if let Some(prev) = prior { let _ = st_s.api_credits.save_key(&id_s, &prev, "en").await.map_err(|e| tracing::warn!("Failed to restore prior API key: {e}")); }
            else { let _ = st_s.api_credits.delete_key(&id_s, "en").await.map_err(|e| tracing::warn!("Failed to undo API key write: {e}")); }
            return Err((if msg == "account not found" { StatusCode::NOT_FOUND } else { StatusCode::INTERNAL_SERVER_ERROR }, msg));
        }
        Ok(hint)
    }).await {
        Ok(Ok(h)) => h,
        Ok(Err((StatusCode::NOT_FOUND, _))) => return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang),
        Ok(Err((s, m))) => return err(s, m),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", tr(lang, "API key save task failed", "API 키 저장 작업에 실패했습니다"))),
    };
    let perk = match acc.provider { ProviderKind::Codex => "openai_api_credits", ProviderKind::Claude => "claude_api_credits", ProviderKind::Antigravity => "google_api_credits" };
    let tz = perks::detect_host_iana_tz();
    let _ = state.store.update_account_if_changed(&id, |a| {
        ((), perks::toggle_claimed_perk(a, perk, true, snap.default_country.as_deref(), tz.as_deref()).is_ok_and(|(_, ch)| ch))
    }).await;
    with_api_status(&state, lang, serde_json::json!({ "ok": true, "key_hint": hint, "verified_models": verified_models })).await
}

async fn delete_account_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let lock = state.account_locks.lock_for_account(&id).await;
    let g = lock.lock().await;
    if let Err(m) = state.api_credits.remove_api_key(&state.store, &id, q.lang()).await {
        let msg = tr(q.lang(), "Could not remove the API key.", "API 키를 삭제하지 못했습니다.");
        return err(StatusCode::INTERNAL_SERVER_ERROR, format!("{msg} ({m})"));
    }
    drop(g);
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await
}

async fn post_test_account_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let lang = q.lang();
    let lock = state.account_locks.lock_for_account(&id).await;
    let _guard = lock.lock().await;
    let Some(acc) = state.store.account_by_id(&id).await else { return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang); };
    let key = match state.api_credits.load_key(&id, lang).await {
        Ok(Some(k)) => k,
        Ok(None) => return err(StatusCode::NOT_FOUND, tr(lang, "No API key is stored in Keychain.", "Keychain에 저장된 API 키가 없습니다.")),
        Err(m) => return err(StatusCode::INTERNAL_SERVER_ERROR, m),
    };
    match state.api_credits.verify_key(acc.provider, &key, lang).await {
        Ok(models) => {
            let now = Utc::now();
            if let Err(e) = state.store.update_api_credit_vault(&id, |s| if let Some(m) = s.as_mut() {
                set_key_verification(m, Some(now), models.clone());
            }).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
            state.api_credits.clear_cooldown(&id).await;
            with_api_status(&state, lang, serde_json::json!({ "ok": true, "verified_at": now, "verified_models": models })).await
        }
        Err(m) => { state.api_credits.mark_error(&state.store, &id, &m).await; err(StatusCode::BAD_REQUEST, m) }
    }
}

async fn post_reset_account_api_key_exhausted(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    if let Err(e) = state.api_credits.reset_exhausted(&state.store, &id).await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await
}

async fn post_account_admin_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<SaveAdminApiKeyReq>) -> Resp {
    match state.api_credits.persist_verified_admin_key(&state.store, &id, &req.admin_key, q.lang()).await {
        Ok((hint, spent)) => with_api_status(&state, q.lang(), serde_json::json!({ "ok": true, "admin_key_hint": hint, "live_spent_usd": spent })).await,
        Err(m) => err(StatusCode::BAD_REQUEST, m),
    }
}
async fn delete_account_admin_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    match state.api_credits.remove_admin_key(&state.store, &id, q.lang()).await {
        Ok(()) => with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await,
        Err(m) => err(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}
async fn post_sync_account_api_credits(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    match state.api_credits.sync_account_admin_costs(&state.store, &id, q.lang()).await {
        Ok(spent) => with_api_status(&state, q.lang(), serde_json::json!({ "ok": true, "live_spent_usd": spent })).await,
        Err(m) => err(StatusCode::BAD_REQUEST, m),
    }
}
async fn post_sync_all_api_credits(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>) -> Resp {
    let (synced, errors) = state.api_credits.sync_all_admin_costs(&state.store).await;
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true, "synced": synced, "errors": errors })).await
}

async fn post_api_credit_web_balance_parse(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<ApiCreditWebBalanceParseReq>) -> Resp {
    let (lang, snap) = (q.lang(), state.store.snapshot_arc().await);
    let Some(acc) = snap.accounts.iter().find(|a| a.id == id) else { return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang); };
    let allowance = perks::resolve_account_perks(acc, snap.default_country.as_deref(), perks::detect_host_iana_tz().as_deref(), None, true)
        .items.iter().find(|p| p.category == "api_credits").and_then(|p| p.estimated_monthly_usd).unwrap_or(0.0);
    match api_credits::parse_web_credit_balance(acc.provider, acc.email.as_deref(), req.detected_email.as_deref(), req.json_payload.as_ref(), req.body_text.as_deref(), allowance) {
        api_credits::WebCreditBalanceOutcome::Matched(m) => {
            if let Err(e) = api_credits::apply_web_credit_balance(&state.store, &id, &m).await {
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "status": "error", "error": e }))).into_response();
            }
            state.bots.notify_quota_updated();
            state.read_cache.invalidate_prefix("api-credits");
            let ss = build_api_credits_status(&state).await;
            with_dashboard(&state, lang, serde_json::json!({ "status": "matched", "account_id": id, "remaining_usd": m.remaining_usd, "total_usd": m.total_usd, "spent_usd": m.spent_usd, "status_snapshot": ss })).await
        }
        api_credits::WebCreditBalanceOutcome::EmailMismatch { expected_email, detected_email } => Json(serde_json::json!({ "status": "email_mismatch", "account_id": id, "expected_email": expected_email, "detected_email": detected_email })).into_response(),
        api_credits::WebCreditBalanceOutcome::NotFound => Json(serde_json::json!({ "status": "not_found", "account_id": id })).into_response(),
    }
}

async fn post_api_credits_run(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, Json(req): Json<api_credits::StudioRunRequest>) -> Resp {
    match state.api_credits.run_studio(&state.store, req, q.lang()).await {
        Ok(res) => {
            state.read_cache.invalidate_prefix("api-credits");
            Json(serde_json::json!({ "ok": res.ok, "mode": res.mode, "results": res.results, "status": build_api_credits_status(&state).await })).into_response()
        }
        Err((code, msg)) => err(code, msg),
    }
}

fn v1_err(status: StatusCode, msg: &str, typ: &str) -> Resp { (status, Json(serde_json::json!({ "error": { "message": msg, "type": typ } }))).into_response() }
async fn require_v1_proxy_auth(State(state): State<Arc<AppState>>, mut req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next) -> Resp {
    let h = req.headers();
    if h.contains_key(header::ORIGIN) || h.contains_key("sec-fetch-site") { return v1_err(StatusCode::FORBIDDEN, "Browser requests to /v1 proxy are forbidden", "nocap_browser_forbidden"); }
    if req.method() == Method::POST && !h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("application/json")) {
        return v1_err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Content-Type must be application/json", "nocap_unsupported_media_type");
    }
    let query_key = req.uri().query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "key").map(|(_, v)| v.into_owned())
    });
    let token = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .or_else(|| h.get("x-api-key").and_then(|v| v.to_str().ok()))
        .or_else(|| h.get("x-goog-api-key").and_then(|v| v.to_str().ok()))
        .or(query_key.as_deref());
    let Some(token) = token else { return v1_err(StatusCode::UNAUTHORIZED, "Missing local proxy token. Run `eval \"$(nocap api env)\"` or copy the token from API Studio.", "nocap_unauthorized"); };
    let Some(auth) = state.api_credits.authenticate_proxy_token(token) else { return v1_err(StatusCode::UNAUTHORIZED, "Invalid local proxy token. Run `eval \"$(nocap api env)\"` or copy the token from API Studio.", "nocap_unauthorized"); };
    req.extensions_mut().insert(auth);
    // Hold the in-flight guard until the (possibly streamed) body is fully sent or dropped.
    let guard = ActiveRequestGuard::new(&state.active_proxy_requests);
    let (parts, body) = next.run(req).await.into_parts();
    let body = futures_util::StreamExt::map(body.into_data_stream(), move |chunk| { let _g = &guard; chunk });
    Resp::from_parts(parts, axum::body::Body::from_stream(body))
}
async fn proxy_v1_not_found() -> Resp { v1_err(StatusCode::NOT_FOUND, "Endpoint not supported by nocap local proxy", "nocap_unsupported_endpoint") }
async fn proxy_v1_models(State(state): State<Arc<AppState>>) -> impl IntoResponse { Json(api_credits::build_openai_models_list(&*state.store.snapshot_arc().await)) }
async fn proxy_v1_embeddings(State(state): State<Arc<AppState>>, axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>, headers: HeaderMap, body: Bytes) -> Resp {
    state.api_credits.proxy_embeddings(Arc::clone(&state.store), auth, headers, body).await
}
async fn proxy_v1beta_gemini_native(State(state): State<Arc<AppState>>, axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>, Path(rest): Path<String>, headers: HeaderMap, body: Bytes) -> Resp {
    state.api_credits.proxy_gemini_native(Arc::clone(&state.store), auth, headers, &rest, body).await
}
fn proxy_v1(kind: api_credits::ProxyKind) -> axum::routing::MethodRouter<Arc<AppState>> {
    post(move |State(state): State<Arc<AppState>>, axum::Extension(auth): axum::Extension<api_credits::ProxyAuth>, headers: HeaderMap, body: Bytes| async move {
        state.api_credits.proxy_request(Arc::clone(&state.store), kind, auth, headers, body).await
    })
}

// ---- Dashboard, Cook, Refresh & Discovery ----

/// `DashboardResponse` plus server-only runtime fields, flattened into the same wire JSON.
#[derive(serde::Serialize)]
struct DashboardOut {
    #[serde(flatten)] dash: DashboardResponse,
    #[serde(skip_serializing_if = "std::ops::Not::not")] account_store_unavailable: bool,
    #[serde(skip_serializing_if = "Option::is_none")] auto_redeem_status: Option<AutoRedeemStatusSummary>,
    auto_failover_status: AutoFailoverStatusSummary,
}
impl std::ops::Deref for DashboardOut { type Target = DashboardResponse; fn deref(&self) -> &DashboardResponse { &self.dash } }

async fn build_dashboard_full(state: &AppState, lang: &str) -> DashboardOut {
    let account_store_unavailable = state.store.load_failed();
    let persisted = state.store.snapshot_arc().await;
    let news_snap = state.news.read().await.clone();
    let mut dash = advisor::build_dashboard(&persisted, news_snap, lang);
    dash.service_status = state.service_status.read().await.clone();
    let (redeem_states, now) = (state.auto_redeem_state.lock().await, Utc::now());
    dash.keep_awake_for_banked_redeem = should_keep_awake_for_banked_redeem(&persisted, &redeem_states, now);
    dash.unread_notifications_count = state.notification_history.unread_count();
    dash.bots_active_runs = Some(state.bots.active_run_count());
    dash.bots_pending_needs_you = Some(state.bots.pending_needs_you_count_sync());
    let last = state.auto_redeem_last.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let auto_redeem_status = auto_redeem_status_summary(&persisted, &redeem_states, last, dash.keep_awake_for_banked_redeem, lang, now);
    DashboardOut { dash, account_store_unavailable, auto_redeem_status, auto_failover_status: persisted.auto_failover_status_summary() }
}

async fn evaluate_notifications_now(state: &AppState) {
    let news = state.news.read().await.clone();
    let status = state.service_status.read().await.clone();
    // Use one snapshot for the live cards, their prior ids and notification switches.
    let _guard = state.notification_settings_lock.lock().await;
    let persisted = state.store.snapshot_arc().await;
    let mut dash = advisor::build_dashboard(&persisted, news, "ko");
    dash.service_status = status;
    state.notifier.move_account_cooldowns(&persisted.merged_account_ids);
    state.notifier.evaluate(&dash, &persisted.notifications).await;
}

async fn get_dashboard(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, headers: HeaderMap) -> Resp {
    let lang = q.lang();
    // The local CLI also reads the dashboard, without a browser or URLSession user agent.
    if q.lang.is_some() && headers.contains_key(header::USER_AGENT) {
        state.notifier.ko.store(lang == "ko", Ordering::Relaxed);
    }
    cached_get(&state, &headers, format!("dash:{lang}"), AppState::dashboard_gen, Duration::from_secs(3), || async {
        ("application/json", Bytes::from(serde_json::to_vec(&build_dashboard_full(&state, lang).await).unwrap_or_default()))
    }).await
}

#[derive(Deserialize, Default)]
struct CookQuery { task: Option<String>, full: Option<String>, lang: Option<String> }

async fn get_cook_order(State(state): State<Arc<AppState>>, Query(q): Query<CookQuery>, headers: HeaderMap) -> Resp {
    let lang = q.lang.as_deref().unwrap_or("en");
    if state.store.load_failed() {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({
            "account_store_unavailable": true, "error": mcp::saved_accounts_error(lang)
        }))).into_response();
    }
    let is_full = query_bool(q.full.as_deref());
    let key = format!("cook:{lang}:{}:{}", u8::from(is_full), q.task.as_deref().unwrap_or(""));
    let ver = |s: &AppState| mix_gen(&[s.store.generation(), s.news_gen.load(Ordering::Acquire)]);
    cached_get(&state, &headers, key, ver, Duration::from_secs(3), || async {
        let persisted = state.store.snapshot_arc().await;
        let news_snap = state.news.read().await.clone();
        let dashboard = advisor::build_dashboard(&persisted, news_snap, lang);
        let text = if is_full { mcp::format_full_status_text(&dashboard, lang) } else { mcp::format_cook_order_text(&dashboard, q.task.as_deref(), lang) };
        ("text/plain; charset=utf-8", Bytes::from(text))
    }).await
}

#[derive(Deserialize, Default)]
struct RefreshAllQuery { lang: Option<String>, soft: Option<String> }

async fn post_refresh_all(State(state): State<Arc<AppState>>, Query(q): Query<RefreshAllQuery>) -> impl IntoResponse {
    let lang = q.lang.as_deref().unwrap_or("en").to_owned();
    let mode = if query_bool(q.soft.as_deref()) { providers::SyncMode::Auto } else { providers::SyncMode::Manual };
    let worker = Arc::clone(&state);
    let _ = tokio::spawn(async move {
        let started = (tokio::time::Instant::now(), Utc::now());
        refresh_all_accounts_with_mode(&worker, mode).await;
        *worker.last_full_refresh.lock().await = started;
        let (_, latest_news, latest_status) = tokio::join!(
            worker.api_credits.sync_all_admin_costs(&worker.store),
            news::fetch_news(&worker.http),
            status::fetch_service_statuses(&worker.http),
        );
        worker.set_news(latest_news).await;
        worker.set_service_status(latest_status).await;
        run_post_sync_passes(&worker, true).await;
        run_auto_redeem_banked_pass(&worker).await;
    }).await;
    Json(build_dashboard_full(&state, &lang).await)
}

#[derive(Deserialize, Default)]
struct DiscoverReq {
    #[serde(default)] include_keychain: bool,
    #[serde(default)] lang: Option<String>,
}

async fn post_discover(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, body: Option<Json<DiscoverReq>>) -> Resp {
    let (include_keychain, body_lang) = match body {
        Some(Json(b)) => (b.include_keychain, b.lang),
        None => (true, None),
    };
    let lang = body_lang.as_deref().or(q.lang.as_deref()).unwrap_or("en");
    let worker = Arc::clone(&state);
    let res = tokio::spawn(async move { discover_accounts(&worker, include_keychain, false).await })
        .await
        .unwrap_or_else(|_| Err("계정 검색 작업이 중단되었습니다".into()));
    match res {
        Ok((added, updated)) => with_dashboard(&state, lang, serde_json::json!({ "added": added, "updated": updated })).await,
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

fn matches_claude_oauth(acc: &AccountRecord, active: &providers::claude::ActiveLocalIdentity) -> bool {
    acc.provider == ProviderKind::Claude && (acc.source == AccountSource::OAuth || acc.id.starts_with("claude-oauth-"))
        && providers::claude::matches_active_local_identity(acc, active)
}

fn assign_claude_local_id(accounts: &[AccountRecord], acc: &mut AccountRecord, active: &providers::claude::ActiveLocalIdentity) {
    if let Some(prev) = accounts.iter().find(|a| a.provider == ProviderKind::Claude && a.source == AccountSource::LocalAuto
        && providers::claude::matches_active_local_identity(a, active))
    {
        acc.id.clone_from(&prev.id);
    } else if accounts.iter().any(|a| a.id == acc.id && providers::claude::conflicts_with_local_identity(a, active)) {
        // The default row belongs to another login. Keep its settings and history separate.
        acc.id = local_account_id(accounts, acc.provider, acc.email.as_deref(), None);
    }
}

fn antigravity_discovery_conflicts(prev: &AccountRecord, acc: &AccountRecord) -> bool {
    if acc.provider != ProviderKind::Antigravity || prev.provider != acc.provider || prev.credentials.is_none() {
        return false;
    }
    let email = acc.email.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let Some(old) = prev.email.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return prev.id == acc.id && (email.is_some() || acc.credentials.is_some()) && prev.credentials != acc.credentials;
    };
    let same_email = email.is_some_and(|new| old.eq_ignore_ascii_case(new));
    if prev.id == acc.id { !same_email } else { same_email }
}

fn preserve_discovered_identity(acc: &mut AccountRecord, prev: &AccountRecord) {
    if acc.credentials.is_none() {
        acc.credentials = prev.credentials.clone();
    }
    if prev.label.is_empty() || matches!(prev.label.as_str(), "Claude 로컬 계정" | "Claude Code 로컬 계정") {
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

fn prepare_codex_rediscovery(acc: &mut AccountRecord, prev: &AccountRecord) {
    if codex_ext_id(prev).is_none() || codex_ext_id(prev) != codex_ext_id(acc) { return; }
    if providers::nonempty(prev.email.as_deref()).zip(providers::nonempty(acc.email.as_deref()))
        .is_some_and(|(a, b)| !a.eq_ignore_ascii_case(b)) { return; }
    // Codex sync reads the CLI pair again and compares its expiry with the saved one.
    acc.credentials.clone_from(&prev.credentials);
    // The credits request can fail independently of the usage request.
    acc.api_banked_resets.clone_from(&prev.api_banked_resets);
    acc.extra_credits_balance = prev.extra_credits_balance;
    acc.plan.clone_from(&prev.plan);
}

async fn discover_accounts(state: &Arc<AppState>, include_keychain: bool, startup: bool) -> Result<(usize, usize), String> {
    if startup && state.store.load_failed() { return Ok((0, 0)); }
    let _cg = state.switch_locks[ProviderKind::Claude as usize].lock().await;
    let _ag = state.switch_locks[ProviderKind::Antigravity as usize].lock().await;
    let existing = state.store.snapshot_arc().await;
    let initial_import = existing.accounts.is_empty();
    let (mut added, mut updated) = (0, 0);
    let discovered = if initial_import {
        providers::discover_local_accounts(&state.http, include_keychain).await
    } else {
        let mut found = Vec::new();
        if let Some(acc) = providers::codex::discover_local() { found.push(acc); }
        if let Some(acc) = providers::antigravity::discover_local_rpc(&state.http).await {
            found.push(acc);
        } else if include_keychain && let Some(acc) = providers::antigravity::discover_keychain().await {
            found.push(acc);
        }
        let active = providers::claude::read_active_local_full_identity();
        if !existing.accounts.iter().any(|a| matches_claude_oauth(a, &active))
            && let Some(acc) = providers::claude::discover_local(include_keychain).await
        {
            found.push(acc);
        }
        found
    };

    for mut acc in discovered {
        let snapshot = state.store.snapshot_arc().await;
        if acc.provider == ProviderKind::Claude {
            let active = providers::claude::ActiveLocalIdentity {
                account_uuid: providers::claude::read_active_local_full_identity().account_uuid,
                org_uuid: acc.credentials.as_ref().and_then(|c| c.external_account_id.clone()),
                email: acc.email.clone(),
            };
            if snapshot.accounts.iter().any(|a| matches_claude_oauth(a, &active)) { continue; }
            assign_claude_local_id(&snapshot.accounts, &mut acc, &active);
            if snapshot.accounts.iter().any(|a| a.id == acc.id && a.source == AccountSource::OAuth) { continue; }
        }
        let previous = snapshot.accounts.iter().find(|a| accounts_match(a, &acc));
        if startup && previous.is_some() { continue; }
        // Known when this scan began and gone now: deleted meanwhile, which is the later decision.
        if previous.is_none() && existing.accounts.iter().any(|a| accounts_match(a, &acc) || antigravity_discovery_conflicts(a, &acc)) { continue; }
        // Skip polling a removed login. The store checks again when saving the result.
        if startup && previous.is_none() {
            let ext_id = acc.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
            if state.store.is_removed_login(acc.provider, ext_id, acc.email.as_deref()).await { continue; }
        }
        if let Some(prev) = previous && prev.id != acc.id && prev.source == AccountSource::OAuth {
            let _ = sync_account_serialized(state, &prev.id).await;
            updated += 1;
            continue;
        }
        let (id, known) = (previous.map_or(&acc.id, |p| &p.id), previous.is_some());
        let lock = state.account_locks.lock_for_account(id).await;
        let _guard = lock.lock().await;
        let previous = if acc.provider == ProviderKind::Antigravity {
            let snap = state.store.snapshot_arc().await;
            if snap.accounts.iter().any(|p| antigravity_discovery_conflicts(p, &acc)) { continue; }
            snap.accounts.iter().find(|a| a.id == *id).cloned()
        } else {
            state.store.account_by_id(id).await
        };
        if known && previous.is_none() { continue; } // Deleted while this waited for its lock.
        if !initial_import && let Some(prev) = &previous {
            // The providers honor manual dates and fall back to the saved cycle on partial replies.
            acc.billing.clone_from(&prev.billing);
        }
        if !initial_import && acc.provider == ProviderKind::Codex {
            if let Some(prev) = &previous { prepare_codex_rediscovery(&mut acc, prev); }
            providers::sync_account(&state.http, &mut acc).await;
        }
        if !initial_import && acc.provider == ProviderKind::Antigravity && acc.credentials.is_some() {
            if let Some(prev) = &previous && let Some(live) = acc.credentials.take() {
                acc.credentials = prev.credentials.clone();
                merge_live_credentials(&mut acc, live);
            }
            providers::sync_account(&state.http, &mut acc).await;
            if state.store.snapshot_arc().await.accounts.iter().any(|p| antigravity_discovery_conflicts(p, &acc)) {
                continue;
            }
        }
        if !initial_import && acc.provider == ProviderKind::Claude {
            if let Some(prev) = previous.as_ref() {
                let same_email = prev.email.as_deref().zip(acc.email.as_deref())
                    .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b));
                let same_org = prev.credentials.as_ref().and_then(|c| c.external_account_id.as_ref())
                    .zip(acc.credentials.as_ref().and_then(|c| c.external_account_id.as_ref()))
                    .is_none_or(|(s, l)| s == l);
                if same_email && same_org && let Some(live) = acc.credentials.take() {
                    acc.credentials = prev.credentials.clone();
                    merge_live_credentials(&mut acc, live);
                }
            }
            providers::sync_account(&state.http, &mut acc).await;
        }
        if let Some(prev) = &previous {
            preserve_discovered_identity(&mut acc, prev);
            acc.id = prev.id.clone();
            acc.manual_banked_resets = prev.manual_banked_resets.clone();
            acc.enabled = prev.enabled;
            if !prev.task_tags.is_empty() { acc.task_tags = prev.task_tags.clone(); }
            if acc.profile_stats.is_none() { acc.profile_stats = prev.profile_stats.clone(); }
            if prev.native_app_note.is_some() { acc.native_app_note = prev.native_app_note.clone(); }
            if prev.preferred_browser.is_some() { acc.preferred_browser = prev.preferred_browser.clone(); }
            if acc.last_error.is_some() {
                if acc.windows.is_empty() && !prev.windows.is_empty() { acc.windows = prev.windows.clone(); }
                if acc.api_banked_resets.is_empty() && !prev.api_banked_resets.is_empty() { acc.api_banked_resets = prev.api_banked_resets.clone(); }
                if acc.last_synced_at.is_none() { acc.last_synced_at = prev.last_synced_at; }
            }
        }
        if state.store.save_discovered_account(acc, previous.as_ref(), startup).await? {
            if previous.is_some() { updated += 1; } else { added += 1; }
        }
    }
    Ok((added, updated))
}

// ---- Account CRUD, Billing Parse, Promos, Notifications & OAuth ----

fn make_manual_window(id: &str, label: &str, secs: u64, rem: f64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
    let r = rem.clamp(0.0, 100.0);
    QuotaWindow { id: id.into(), label: label.into(), remaining_percent: Some(r), used_percent: Some(100.0 - r), window_seconds: Some(secs), resets_at, extra_note: None }
}

#[derive(Deserialize)]
struct CreateManualAccountReq {
    provider: ProviderKind, label: String, email: Option<String>, plan: Option<String>, native_app_note: Option<String>,
    #[serde(default)] task_tags: Vec<String>, #[serde(default)] billing: BillingInfo,
    session_remaining: Option<f64>, session_resets_at: Option<DateTime<Utc>>,
    weekly_remaining: Option<f64>, weekly_resets_at: Option<DateTime<Utc>>,
    #[serde(default)] manual_banked_resets: Vec<BankedResetCredit>,
}

fn manual_account_windows(req: &CreateManualAccountReq) -> Vec<QuotaWindow> {
    let mut windows = Vec::new();
    let ultra = req.provider == ProviderKind::Claude && claude_plan_is_explicit_ultra(req.plan.as_deref(), req.billing.plan_name.as_deref());
    if let Some(rem) = req.session_remaining.filter(|_| !ultra) { windows.push(make_manual_window("manual-session", "Session (5h)", 18_000, rem, req.session_resets_at)); }
    if let Some(rem) = req.weekly_remaining { windows.push(make_manual_window("manual-weekly", "Weekly (7d)", 604_800, rem, req.weekly_resets_at)); }
    windows
}

async fn post_manual_account(State(state): State<Arc<AppState>>, Json(req): Json<CreateManualAccountReq>) -> Resp {
    let windows = manual_account_windows(&req);
    let task_tags = if req.task_tags.is_empty() { req.provider.default_task_tags() } else { req.task_tags };
    let account = AccountRecord {
        id: format!("manual-{}", uuid::Uuid::new_v4()), provider: req.provider, source: AccountSource::Manual,
        label: req.label, email: req.email, plan: req.plan, native_app_note: req.native_app_note,
        preferred_browser: None, task_tags, billing: req.billing, manual_banked_resets: req.manual_banked_resets,
        api_banked_resets: vec![], windows, extra_credits_balance: None, profile_stats: None,
        last_synced_at: Some(Utc::now()), last_error: None, enabled: true, credentials: None, claimed_perks: vec![],
    };
    match state.store.upsert_account(account).await {
        Ok(saved) => {
            state.bots.notify_quota_updated();
            (StatusCode::CREATED, Json(serde_json::json!({ "id": saved.id }))).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// Missing fields keep their live values. An explicit null clears a nullable field.
fn provided<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BillingPatch {
    #[serde(deserialize_with = "provided")] renewal_day: Option<Option<u8>>,
    #[serde(deserialize_with = "provided")] next_renewal_date: Option<Option<String>>,
    #[serde(deserialize_with = "provided")] monthly_cost: Option<Option<f64>>,
    #[serde(deserialize_with = "provided")] currency: Option<Option<String>>,
    #[serde(deserialize_with = "provided")] plan_name: Option<Option<String>>,
    #[serde(deserialize_with = "provided")] custom_weekly_tokens: Option<Option<u64>>,
    #[serde(deserialize_with = "provided")] extra_credits_is_prepaid: Option<bool>,
    #[serde(deserialize_with = "provided")] manual_promo_credits_usd: Option<Option<f64>>,
    #[serde(deserialize_with = "provided")] manual_promo_credits_expires_at: Option<Option<String>>,
    #[serde(deserialize_with = "provided")] country: Option<Option<String>>,
}

#[derive(Deserialize)]
struct PatchAccountReq {
    label: Option<String>, plan: Option<String>, native_app_note: Option<String>, preferred_browser: Option<String>,
    task_tags: Option<Vec<String>>, enabled: Option<bool>, auto_renew: Option<bool>, billing: Option<BillingPatch>,
    #[serde(default)] reset_renewal: bool,
    #[serde(default)] preserve_renewal_dates: bool,
    manual_banked_resets: Option<Vec<BankedResetCredit>>, #[serde(flatten)] quotas: ManualQuotaOverrides,
}

impl PatchAccountReq {
    fn apply_billing(&mut self, billing: &mut BillingInfo) {
        let mut dates = None;
        if let Some(edit) = self.billing.take() {
            if let Some(v) = edit.monthly_cost { billing.monthly_cost = v; }
            if let Some(v) = edit.currency { billing.currency = v; }
            if let Some(v) = edit.plan_name { billing.plan_name = v; }
            if let Some(v) = edit.custom_weekly_tokens { billing.custom_weekly_tokens = v; }
            if let Some(v) = edit.extra_credits_is_prepaid { billing.extra_credits_is_prepaid = v; }
            if let Some(v) = edit.manual_promo_credits_usd { billing.manual_promo_credits_usd = v; }
            if let Some(v) = edit.manual_promo_credits_expires_at { billing.manual_promo_credits_expires_at = v; }
            if let Some(v) = edit.country { billing.country = v; }
            if !self.preserve_renewal_dates && (edit.renewal_day.is_some() || edit.next_renewal_date.is_some()) {
                let mut next = billing.clone();
                if let Some(v) = edit.renewal_day { next.renewal_day = v; }
                if let Some(v) = edit.next_renewal_date { next.next_renewal_date = v; }
                next.renewal_source = None;
                dates = Some(next);
            }
        }
        billing.apply_edit(self.auto_renew, dates);
        if self.reset_renewal { billing.reset_renewal(); }
    }
}

#[derive(Deserialize)]
struct ManualQuotaOverrides {
    session_remaining: Option<f64>, session_resets_at: Option<DateTime<Utc>>,
    weekly_remaining: Option<f64>, weekly_resets_at: Option<DateTime<Utc>>,
}

impl ManualQuotaOverrides {
    fn upsert_window(acc: &mut AccountRecord, rem: f64, resets_at: Option<DateTime<Utc>>, pred: fn(&QuotaWindow) -> bool, id: &str, label: &str, secs: u64) {
        let r = rem.clamp(0.0, 100.0);
        if let Some(w) = acc.windows.iter_mut().find(|w| pred(w)) {
            w.remaining_percent = Some(r); w.used_percent = Some(100.0 - r);
            w.resets_at = resets_at.or_else(|| w.resets_at.filter(|&at| at > Utc::now()));
        } else { acc.windows.push(make_manual_window(id, label, secs, r, resets_at)); }
        acc.last_synced_at = Some(Utc::now());
    }
    fn apply(self, acc: &mut AccountRecord) {
        if let Some(rem) = self.session_remaining.filter(|_| !acc.is_weekly_only()) {
            Self::upsert_window(acc, rem, self.session_resets_at, is_primary_5h_window, "manual-session", "Session (5h)", 18_000);
        }
        if let Some(rem) = self.weekly_remaining {
            Self::upsert_window(acc, rem, self.weekly_resets_at, is_aggregate_weekly_window, "manual-weekly", "Weekly (7d)", 604_800);
        }
        if acc.is_weekly_only() { acc.windows.retain(|w| w.id != "manual-session"); }
    }
}

async fn patch_account(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(mut req): Json<PatchAccountReq>) -> Resp {
    if let Some(country) = req.billing.as_mut().and_then(|b| b.country.as_mut()) {
        *country = match optional_country(country.as_deref().map(str::trim)) {
            Ok(c) => c.map(str::to_owned), Err(msg) => return err(StatusCode::BAD_REQUEST, msg),
        };
    }
    if let Some(ref b) = req.preferred_browser {
        let t = b.trim().to_ascii_lowercase();
        if !t.is_empty() && t != "default" && normalize_browser_id(&t).is_none() { return err(StatusCode::BAD_REQUEST, "지원하지 않는 브라우저입니다."); }
    }
    let lock = state.account_locks.lock_for_account(&id).await;
    let _guard = lock.lock().await;
    let quota_change = req.enabled.is_some() || req.quotas.session_remaining.is_some() || req.quotas.weekly_remaining.is_some();
    let res = state.store.update_account(&id, |acc| {
        req.apply_billing(&mut acc.billing);
        if let Some(l) = req.label { acc.label = l; }
        if let Some(p) = req.plan { acc.plan = (!p.trim().is_empty()).then_some(p); }
        if let Some(n) = req.native_app_note { acc.native_app_note = (!n.trim().is_empty()).then_some(n); }
        if let Some(ref b) = req.preferred_browser {
            let t = b.trim().to_ascii_lowercase();
            acc.preferred_browser = if t.is_empty() || t == "default" { None } else { normalize_browser_id(&t).map(str::to_owned) };
        }
        if let Some(tags) = req.task_tags { acc.task_tags = tags; }
        if let Some(e) = req.enabled { acc.enabled = e; }
        if let Some(br) = req.manual_banked_resets { acc.manual_banked_resets = br; }
        req.quotas.apply(acc);
    }).await;
    if quota_change && matches!(res, Ok(Some(_))) { state.bots.notify_quota_updated(); }
    account_update_resp(res.map(|o| o.map(|_| StatusCode::OK.into_response())))
}

fn apply_billing_renewal(acc: &mut AccountRecord, force: bool, day: u8, next: &str, auto_renew: bool, source: &str) -> bool {
    let apply = force || acc.billing.renewal_source.as_deref() != Some("manual");
    if apply {
        acc.billing.renewal_day = Some(day); acc.billing.next_renewal_date = Some(next.to_owned());
        acc.billing.sync_auto_renew(auto_renew, force); acc.billing.renewal_source = Some(source.to_owned());
    }
    apply
}

fn account_update_resp(res: Result<Option<Resp>, String>) -> Resp {
    match res { Ok(Some(r)) => r, Ok(None) => StatusCode::NOT_FOUND.into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e) }
}

#[derive(Deserialize)]
struct GoogleBillingParseReq { #[serde(default)] rows: Vec<String>, body_text: Option<String>, detected_email: Option<String>, #[serde(default)] force_override_manual: bool }

impl GoogleBillingParseReq {
    fn apply(self, acc: &mut AccountRecord) -> (Resp, bool) {
        if acc.provider != ProviderKind::Antigravity { return (StatusCode::BAD_REQUEST.into_response(), false); }
        let outcome = providers::antigravity::parse_google_play_billing(acc.email.as_deref(), self.detected_email.as_deref(), &self.rows, self.body_text.as_deref());
        let providers::antigravity::GooglePlayBillingParseOutcome::Matched(m) = outcome else { return (Json(outcome).into_response(), false); };
        let apply = apply_billing_renewal(acc, self.force_override_manual, m.renewal_day, &m.next_renewal_date, m.auto_renew, "play_store");
        if apply && acc.billing.plan_name.is_none() && let Some(t) = m.plan_title.as_ref().filter(|t| !t.trim().is_empty()) { acc.plan = Some(t.clone()); }
        (Json(serde_json::json!({ "status": "matched", "account_id": acc.id, "next_renewal_date": m.next_renewal_date, "renewal_day": m.renewal_day, "auto_renew": acc.billing.auto_renew, "plan_title": m.plan_title })).into_response(), apply)
    }
}

async fn post_google_billing_parse(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<GoogleBillingParseReq>) -> Resp {
    account_update_resp(state.store.update_account_if_changed(&id, |acc| req.apply(acc)).await)
}

#[derive(Deserialize)]
struct ClaudeBillingParseReq { #[serde(default)] detected_email: Option<String>, #[serde(default)] detected_org_uuid: Option<String>, #[serde(default)] subscription_json: Option<serde_json::Value>, #[serde(default)] body_text: Option<String>, #[serde(default)] force_override_manual: bool }

impl ClaudeBillingParseReq {
    fn apply(self, existing: &mut AccountRecord) -> (Resp, bool) {
        if existing.provider != ProviderKind::Claude { return (StatusCode::BAD_REQUEST.into_response(), false); }
        let outcome = providers::claude::parse_claude_web_billing(
            existing.email.as_deref(), existing.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()),
            self.detected_email.as_deref(), self.detected_org_uuid.as_deref(), self.subscription_json.as_ref(), self.body_text.as_deref(),
        );
        let providers::claude::ClaudeWebBillingParseOutcome::Matched(m) = outcome else { return (Json(outcome).into_response(), false); };
        let apply = apply_billing_renewal(existing, self.force_override_manual, m.renewal_day, &m.next_renewal_date, m.auto_renew, "claude_web");
        (Json(serde_json::json!({ "status": "matched", "account_id": existing.id, "next_renewal_date": m.next_renewal_date, "renewal_day": m.renewal_day, "auto_renew": existing.billing.auto_renew, "plan_title": m.plan_title, "renewal_source": "claude_web" })).into_response(), apply)
    }
}

async fn post_claude_billing_parse(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<ClaudeBillingParseReq>) -> Resp {
    account_update_resp(state.store.update_account_if_changed(&id, |acc| req.apply(acc)).await)
}

async fn delete_account(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp {
    let lock = state.account_locks.lock_for_account(&id).await;
    let _guard = lock.lock().await;
    match state.store.delete_account(&id).await {
        Ok(true) => {
            state.bots.notify_quota_updated();
            state.account_locks.remove(&id).await;
            providers::claude::forget_account_state(&id);
            if let Err(e) = state.api_credits.delete_key(&id, "en").await { tracing::warn!("Failed to clean up Keychain API key for deleted account: {e}"); }
            if let Err(e) = state.api_credits.delete_admin_key(&id, "en").await { tracing::warn!("Failed to clean up Keychain Admin API key for deleted account: {e}"); }
            StatusCode::OK.into_response()
        }
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_refresh_one(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let worker = Arc::clone(&state);
    let found = tokio::spawn(async move {
        if sync_account_serialized(&worker, &id).await.is_none() { return false; }
        run_auto_failover(&worker.switch_checks);
        run_auto_start_5h_pass(&worker).await;
        true
    }).await.unwrap_or(false);
    if !found { return StatusCode::NOT_FOUND.into_response(); }
    Json(build_dashboard_full(&state, q.lang()).await).into_response()
}

async fn post_refresh_news(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let latest = news::fetch_news(&state.http).await;
    state.set_news(latest.clone()).await;
    evaluate_notifications_now(&state).await;
    Json(latest)
}

#[derive(Deserialize)] struct CreatePromoReq { provider: Option<ProviderKind>, title: String, description: String, event_type: String, expires_at: Option<DateTime<Utc>>, url: Option<String> }
async fn post_promo(State(state): State<Arc<AppState>>, Json(r): Json<CreatePromoReq>) -> Resp {
    let ev = PromoEvent { id: uuid::Uuid::new_v4().to_string(), provider: r.provider, title: r.title, description: r.description, event_type: r.event_type, starts_at: Some(Utc::now()), expires_at: r.expires_at, url: r.url, active: true };
    match state.store.add_promo_event(ev).await { Ok(ev) => (StatusCode::CREATED, Json(ev)).into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e) }
}
async fn delete_promo(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp { bool_status_resp(state.store.delete_promo_event(&id).await) }
async fn patch_notifications(State(state): State<Arc<AppState>>, Json(req): Json<NotificationSettings>) -> Resp {
    let _g = state.notification_settings_lock.lock().await;
    let res = state.store.update_notifications(req).await;
    if res.is_ok() { run_auto_failover(&state.switch_checks); }
    ok_or_err(res, StatusCode::INTERNAL_SERVER_ERROR)
}
async fn post_test_notification(State(state): State<Arc<AppState>>) -> Resp { ok_or_err(state.notifier.send_test().await.map(|()| serde_json::json!({ "ok": true })), StatusCode::INTERNAL_SERVER_ERROR) }
async fn get_drain_notifications() -> impl IntoResponse { Json(notifier::drain_pending_notifications()) }

#[derive(Deserialize, Default)]
struct NotificationHistoryQuery { category: Option<String>, limit: Option<usize> }

fn parse_optional_notification_category(raw: Option<&str>) -> Result<Option<notifier::NotificationCategory>, &'static str> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) else { return Ok(None); };
    notifier::NotificationCategory::parse(val).map(Some).ok_or("Invalid notification category; expected quota, session, or system")
}

async fn get_notification_history(State(state): State<Arc<AppState>>, Query(q): Query<NotificationHistoryQuery>) -> Resp {
    let category = match parse_optional_notification_category(q.category.as_deref()) {
        Ok(cat) => cat,
        Err(msg) => return err(StatusCode::BAD_REQUEST, msg),
    };
    Json(state.notification_history.list(category, q.limit.unwrap_or(notifier::NOTIFICATION_HISTORY_LIMIT))).into_response()
}

#[derive(Deserialize, Default)]
struct MarkNotificationsReadReq { #[serde(default)] id: Option<String>, #[serde(default)] all: bool }

async fn post_mark_notifications_read(State(state): State<Arc<AppState>>, Json(req): Json<MarkNotificationsReadReq>) -> Resp {
    let target_id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if !req.all && target_id.is_none() {
        return err(StatusCode::BAD_REQUEST, "Specify either `id` or `all: true`");
    }
    ok_or_err(
        state.notification_history.mark_read(target_id, req.all).await
            .map(|(updated, unread_count)| serde_json::json!({ "ok": true, "updated": updated, "unread_count": unread_count })),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

async fn delete_notification_history_item(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp {
    match state.notification_history.delete_one(&id).await {
        Ok(Some((total, unread_count, category_counts))) => Json(serde_json::json!({ "ok": true, "deleted": 1, "total": total, "unread_count": unread_count, "category_counts": category_counts })).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Notification not found"),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct DeleteNotificationBatchReq { ids: Vec<String> }

async fn post_delete_notification_history_batch(State(state): State<Arc<AppState>>, Json(req): Json<DeleteNotificationBatchReq>) -> Resp {
    ok_or_err(
        state.notification_history.delete_many(&req.ids).await
            .map(|(deleted, total, unread_count, category_counts)| serde_json::json!({ "ok": true, "deleted": deleted, "total": total, "unread_count": unread_count, "category_counts": category_counts })),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

async fn delete_all_notification_history(State(state): State<Arc<AppState>>, Query(q): Query<NotificationHistoryQuery>) -> Resp {
    let category = match parse_optional_notification_category(q.category.as_deref()) {
        Ok(cat) => cat,
        Err(msg) => return err(StatusCode::BAD_REQUEST, msg),
    };
    ok_or_err(
        state.notification_history.clear(category).await
            .map(|(deleted, total, unread_count, category_counts)| serde_json::json!({ "ok": true, "deleted": deleted, "total": total, "unread_count": unread_count, "category_counts": category_counts })),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

#[derive(Deserialize)] struct StartOAuthReq { provider: ProviderKind, label: Option<String>, #[serde(default)] lang: Option<String> }
#[derive(Deserialize)] struct SubmitCodeReq { code: String }
#[derive(Deserialize)] struct OpenBrowserReq { browser: String }
#[derive(Deserialize, Default)] struct OpenUsageReq { browser: Option<String> }

async fn post_oauth_start(State(state): State<Arc<AppState>>, Json(req): Json<StartOAuthReq>) -> Resp {
    let result = state.oauth.start(req.provider, req.label, req.lang.as_deref(), Arc::clone(&state.store), state.http.clone()).await;
    if let Ok(session) = &result { state.recent_oauth.track(session.id.clone()); }
    ok_or_err(result, StatusCode::BAD_REQUEST)
}
async fn get_oauth_session(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp {
    match state.oauth.get(&id).await { Some(v) => Json(v).into_response(), None => StatusCode::NOT_FOUND.into_response() }
}
async fn post_oauth_code(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<SubmitCodeReq>) -> Resp {
    match state.oauth.submit_manual_code(&id, &req.code, &state.store, &state.http).await {
        Ok(acc) => Json(serde_json::json!({ "account_id": acc.id, "label": acc.label })).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

const KNOWN_BROWSERS: &[(&str, &str, &str)] = &[
    ("comet", "Comet", "/Applications/Comet.app"), ("firefox", "Firefox", "/Applications/Firefox.app"),
    ("chrome", "Google Chrome", "/Applications/Google Chrome.app"), ("brave", "Brave Browser", "/Applications/Brave Browser.app"),
    ("safari", "Safari", "/Applications/Safari.app"), ("ego_lite", "ego lite", "/Applications/ego lite.app"),
    ("arc", "Arc", "/Applications/Arc.app"), ("dia", "Dia", "/Applications/Dia.app"),
    ("edge", "Microsoft Edge", "/Applications/Microsoft Edge.app"), ("zen", "Zen", "/Applications/Zen.app"),
];
fn known_browser(raw: &str) -> Option<(&'static str, &'static str, &'static str)> { KNOWN_BROWSERS.iter().find(|(id, _, _)| id.eq_ignore_ascii_case(raw.trim())).copied() }
fn normalize_browser_id(raw: &str) -> Option<&'static str> { known_browser(raw).map(|(id, _, _)| id) }
fn list_installed_browsers() -> Vec<InstalledBrowser> {
    KNOWN_BROWSERS.iter().map(|(id, name, path)| InstalledBrowser { id: (*id).into(), name: (*name).into(), installed: std::path::Path::new(path).exists() }).collect()
}
fn provider_usage_url(p: ProviderKind) -> &'static str {
    match p { ProviderKind::Codex => "https://chatgpt.com/codex/settings/usage", ProviderKind::Claude => "https://claude.ai/settings/usage", ProviderKind::Antigravity => "https://antigravity.google" }
}

async fn open_url_in_browser(url: &str, browser_id: Option<&str>) -> Result<String, String> {
    open_url_in_browser_lang(url, browser_id, "ko").await
}

async fn open_url_in_browser_lang(url: &str, browser_id: Option<&str>, lang: &str) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    let opened_with = if let Some(bid) = browser_id.map(str::trim).filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("default")) {
        let (_, name, path) = known_browser(bid).ok_or_else(|| tr(lang, "This browser is not supported.", "지원하지 않는 브라우저입니다."))?;
        if !tokio::fs::try_exists(path).await.unwrap_or(false) { return Err(format!("{} ({name})", tr(lang, "Browser not installed", "브라우저가 설치되어 있지 않습니다"))); }
        cmd.args(["-a", path, url]);
        name.to_owned()
    } else {
        cmd.arg(url);
        "Default Browser".to_owned()
    };
    match cmd.status().await {
        Ok(s) if s.success() => Ok(opened_with),
        Ok(s) => Err(format!("{} ({opened_with}, exit {s})", tr(lang, "Could not open the browser", "브라우저 실행 실패"))),
        Err(e) => Err(format!("{} ({opened_with}): {e}", tr(lang, "Could not open the browser", "브라우저 실행 오류"))),
    }
}

async fn get_browsers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Resp {
    cached_get(&state, &headers, "browsers".into(), |_| 0, Duration::from_secs(60), || async {
        ("application/json", Bytes::from(serde_json::to_vec(&tokio::task::spawn_blocking(list_installed_browsers).await.unwrap_or_default()).unwrap_or_default()))
    }).await
}
async fn post_oauth_open_browser(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<OpenBrowserReq>) -> Resp {
    let Some(s) = state.oauth.get(&id).await else { return err(StatusCode::NOT_FOUND, "OAuth 세션 없음"); };
    match open_url_in_browser_lang(&s.auth_url, Some(&req.browser), state.oauth.session_lang(&id).await).await {
        Ok(b) => Json(serde_json::json!({ "ok": true, "browser": b })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn post_open_account_usage(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Option<Json<OpenUsageReq>>) -> Resp {
    let Some(acc) = state.store.account_by_id(&id).await else { return err(StatusCode::NOT_FOUND, "계정을 찾을 수 없습니다"); };
    let req_b = body.and_then(|Json(b)| b.browser).filter(|s| !s.trim().is_empty());
    let url = provider_usage_url(acc.provider);
    match open_url_in_browser(url, req_b.as_deref().or(acc.preferred_browser.as_deref())).await {
        Ok(b) => Json(serde_json::json!({ "ok": true, "url": url, "browser": b, "label": acc.label })).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}
async fn post_open_claude_app(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp {
    let Some(acc) = state.store.account_by_id(&id).await else { return err(StatusCode::NOT_FOUND, "계정을 찾을 수 없습니다"); };
    if acc.provider != ProviderKind::Claude { return err(StatusCode::BAD_REQUEST, "Claude 계정에서만 실행할 수 있습니다"); }
    let lock = state.account_locks.lock_for_account(&id).await;
    let _g = lock.lock().await;
    match providers::claude::launch_isolated_desktop_app(&acc).await {
        Ok((profile_dir, already_running, first_launch)) => Json(serde_json::json!({ "ok": true, "label": acc.label, "already_running": already_running, "first_launch": first_launch, "profile_dir": profile_dir })).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

fn primary_weekly_remaining(acc: &AccountRecord) -> Option<f64> {
    acc.windows.iter().find(|w| { let l = w.label.to_ascii_lowercase(); !l.contains("spark") && (w.window_seconds == Some(604_800) || l.contains("weekly") || l.contains("7d")) })
        .or_else(|| acc.windows.first()).and_then(|w| w.remaining_percent)
}
fn account_worker_error(error: tokio::task::JoinError) -> Resp {
    tracing::error!("Account operation failed to complete: {error}");
    err(StatusCode::INTERNAL_SERVER_ERROR, "Account operation was interrupted.")
}
async fn post_probe_account_reset(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    tokio::spawn(async move { probe_account_reset(state, id, q).await }).await.unwrap_or_else(account_worker_error)
}

async fn probe_account_reset(state: Arc<AppState>, id: String, q: LangQuery) -> Resp {
    let (lang, ko) = (q.lang(), q.lang() == "ko");
    let acc_lock = state.account_locks.lock_for_account(&id).await;
    let guard = acc_lock.lock().await;
    let Some(mut acc) = state.store.account_by_id(&id).await else { return err(StatusCode::NOT_FOUND, tr(lang, "Account not found", "계정을 찾을 수 없습니다")); };
    if acc.provider != ProviderKind::Codex { return err(StatusCode::BAD_REQUEST, tr(lang, "Reset probe ping is only supported for Codex accounts", "리셋 확인 핑은 Codex 계정만 지원합니다")); }
    let (pre_creds, before_rem, before_cr) = (acc.credentials.clone(), primary_weekly_remaining(&acc), acc.extra_credits_balance);
    let probe = match providers::codex::probe_reset_direct(&state.http, &mut acc).await {
        Ok(res) => res,
        Err(e) => { state.store.persist_rotated_credentials(&id, pre_creds.as_ref(), acc.credentials.as_ref()).await; return err(StatusCode::BAD_REQUEST, e); }
    };
    if !probe.rate_limited { tokio::time::sleep(Duration::from_millis(1200)).await; }
    providers::sync_account(&state.http, &mut acc).await;
    let merged = state.store.merge_sync_result_guarded(&acc, pre_creds.as_ref(), true).await.ok().flatten().unwrap_or(acc);
    let (after_rem, after_cr) = (primary_weekly_remaining(&merged), merged.extra_credits_balance);
    let credits_delta = before_cr.zip(after_cr).map(|(b, a)| ((a - b) * 100.0).round() / 100.0);
    let reset_detected = match (before_rem, after_rem) { (Some(b), Some(a)) => a >= b + 5.0 || (b <= 1.0 && a >= 10.0), (None, Some(a)) => a >= 10.0, _ => false };
    let message = if reset_detected {
        let (b, a) = (before_rem.map(|v| v.round() as i64).unwrap_or(0), after_rem.map(|v| v.round() as i64).unwrap_or(100));
        if ko { format!("✅ {} 리셋 반영 확인! ({b}% → {a}% · CLI 미전환)", merged.label) } else { format!("✅ {} reset confirmed! ({b}% → {a}% · CLI untouched)", merged.label) }
    } else if probe.rate_limited {
        if ko { format!("⏳ {} 여전히 한도 초과(HTTP 429) — OpenAI 측 리셋 아직 미반영", merged.label) } else { format!("⏳ {} still rate-limited (HTTP 429) — reset not yet applied by OpenAI", merged.label) }
    } else {
        let a = after_rem.map(|v| v.round() as i64).unwrap_or(0);
        let cr = credits_delta.filter(|&d| d < -0.01).map(|d| if ko { format!(" · 크레딧 {d:.1} cr 변동") } else { format!(" · credits {d:.1} cr") }).unwrap_or_default();
        if ko { format!("⏳ {} 여전히 {a}% 유지 중 (OpenAI 측 리셋 미반영{cr} · CLI 미전환)", merged.label) } else { format!("⏳ {} still at {a}% (reset not yet applied by OpenAI{cr} · CLI untouched)", merged.label) }
    };
    drop(guard);
    with_dashboard(&state, lang, serde_json::json!({
        "ok": true, "label": merged.label, "http_status": probe.http_status, "rate_limited": probe.rate_limited,
        "header_used_percent": probe.header_used_percent, "before_remaining": before_rem, "after_remaining": after_rem,
        "before_credits": before_cr, "after_credits": after_cr, "credits_delta": credits_delta, "reset_detected": reset_detected, "message": message,
    })).await
}

fn oauth_html_response(lang: &str, ok: bool, msg: &str) -> Resp {
    (StatusCode::OK, [
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'")),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
    ], Html(oauth::callback_html(lang, ok, msg))).into_response()
}
async fn get_google_callback(State(state): State<Arc<AppState>>, Query(params): Query<HashMap<String, String>>) -> Resp {
    let st = params.get("state").map(String::as_str).unwrap_or_default();
    let lang = state.oauth.google_lang(st).await;
    if let Some(error) = params.get("error") {
        let reason = oauth::callback_error(lang, error);
        state.oauth.fail_google_callback(st, reason).await;
        return oauth_html_response(lang, false, reason);
    }
    let Some(code) = params.get("code") else { return oauth_html_response(lang, false, tr(lang, "Missing authorization code.", "인증 코드가 없습니다")); };
    if st.is_empty() { return oauth_html_response(lang, false, tr(lang, "Missing state parameter.", "state 파라미터가 누락되었습니다")); }
    match state.oauth.complete_google_callback(code, st, &state.store, &state.http).await {
        Ok(acc) => oauth_html_response(lang, true, tr(lang, &format!("Antigravity account ({}) is connected. Return to the dashboard.", acc.label),
            &format!("Antigravity 계정({})이 연결되었습니다! 대시보드로 돌아가세요.", acc.label))),
        Err(e) => oauth_html_response(lang, false, &format!("{} {e}", tr(lang, "Could not connect Antigravity.", "Antigravity 연결 실패:"))),
    }
}

// ---- Sessions, Setup, Update, Prefs, Status & Analytics ----

#[derive(Deserialize, Default)] struct SessionsQuery { limit: Option<usize>, include_agents: Option<bool> }
#[derive(Deserialize, Default)] struct SessionsSearchQuery {
    #[serde(default)] scope: sessions::SessionSearchScope,
    #[serde(default)] q: String,
    #[serde(default)] provider: Option<String>,
    #[serde(default)] limit: Option<usize>,
    #[serde(default)] include_agents: Option<bool>,
}
#[derive(Deserialize, Default)] struct UpdateCheckQuery { force: Option<String> }
#[derive(Deserialize)] struct PrefsPatchReq { menu_bar_mode: Option<String>, sync_interval_mins: Option<u32>, auto_failover_codex: Option<bool>, auto_failover: Option<AutoFailoverPatch> }
#[derive(Deserialize, Default)] struct AnalyticsQuery { range: Option<String>, format: Option<String> }

async fn get_sessions(State(state): State<Arc<AppState>>, Query(q): Query<SessionsQuery>) -> impl IntoResponse {
    let (limit, inc) = (q.limit.unwrap_or(120).clamp(1, 200), q.include_agents.unwrap_or(false));
    let list = tokio::task::spawn_blocking(move || sessions::list_unified_sessions_with_options(limit, inc)).await.unwrap_or_default();
    let observed = chat_api::observed_from_summaries(&list);
    if !observed.is_empty() {
        state.harness.reconcile_external_sessions(&observed).await;
    }
    Json(list)
}
async fn get_sessions_search(State(state): State<Arc<AppState>>, Query(q): Query<SessionsSearchQuery>) -> impl IntoResponse {
    let provider = q.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).and_then(|s| match s.to_ascii_lowercase().as_str() {
        "codex" => Some(chat_protocol::Provider::Codex),
        "claude" => Some(chat_protocol::Provider::Claude),
        "antigravity" | "agy" => Some(chat_protocol::Provider::Antigravity),
        _ => None,
    });
    let req = chat_protocol::RemoteSessionSearchQuery {
        scope: q.scope,
        q: q.q,
        provider,
        limit: Some(q.limit.unwrap_or(40).clamp(1, 50)),
    };
    Json(chat_api::search_unified_live_and_recent(&state.harness, req, false, q.include_agents.unwrap_or(false)).await)
}
#[derive(serde::Deserialize)]
struct SessionDetailQuery { #[serde(default)] full: u8 }

async fn get_session_detail(Path((provider_str, id)): Path<(String, String)>, Query(q): Query<SessionDetailQuery>) -> Resp {
    let provider = match provider_str.to_ascii_lowercase().as_str() {
        "codex" => ProviderKind::Codex, "claude" => ProviderKind::Claude, "antigravity" => ProviderKind::Antigravity,
        _ => return err(StatusCode::BAD_REQUEST, "invalid provider"),
    };
    match tokio::task::spawn_blocking(move || sessions::get_session_detail_with_options(provider, &id, q.full == 1)).await.ok().flatten() {
        Some(d) => Json(d).into_response(), None => err(StatusCode::NOT_FOUND, "session not found"),
    }
}
async fn post_open_native_app(Json(req): Json<sessions::OpenNativeAppReq>) -> Resp { ok_or_err(sessions::open_native_app(req).await, StatusCode::BAD_REQUEST) }
async fn post_send_session_prompt(Json(req): Json<sessions::SendSessionPromptReq>) -> Resp { ok_or_err(sessions::send_prompt_to_session(req).await, StatusCode::BAD_REQUEST) }
async fn post_stop_session_run(Json(req): Json<sessions::StopSessionRunReq>) -> impl IntoResponse { Json(sessions::stop_session_run(req).await) }
async fn post_start_new_session(Json(req): Json<sessions::StartNewSessionReq>) -> Resp { ok_or_err(sessions::start_new_session(req).await, StatusCode::BAD_REQUEST) }

async fn get_setup_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Resp {
    if let Some(hit) = state.read_cache.get("setup", state.store.generation(), Duration::from_secs(5)) { return respond_cached(hit, &headers); }
    let (persisted, ver) = (state.store.snapshot_arc().await, state.store.generation());
    match tokio::task::spawn_blocking(move || setup::build_setup_status(&persisted)).await {
        Ok(s) => respond_cached(state.read_cache.put("setup".into(), ver, "application/json", Bytes::from(serde_json::to_vec(&s).unwrap_or_default())), &headers),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn post_open_settings(Json(req): Json<setup::OpenSettingsReq>) -> Resp { ok_or_err(setup::open_macos_settings(&req.pane).await.map(|()| serde_json::json!({ "ok": true })), StatusCode::BAD_REQUEST) }
async fn run_setup_action(state: &AppState, op: impl FnOnce() -> Result<serde_json::Value, String> + Send + 'static) -> Resp {
    state.read_cache.invalidate_prefix("setup");
    match tokio::task::spawn_blocking(op).await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(mut body) => {
            let persisted = state.store.snapshot_arc().await;
            body["ok"] = serde_json::json!(true);
            body["status"] = serde_json::json!(tokio::task::spawn_blocking(move || setup::build_setup_status(&persisted)).await.ok());
            Json(body).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn post_install_cli(State(state): State<Arc<AppState>>) -> Resp {
    run_setup_action(&state, || setup::install_cli_and_skills().map(|(c, s)| serde_json::json!({ "cli_path": c, "skills_installed": s }))).await
}
async fn post_set_launch_at_login(State(state): State<Arc<AppState>>, Json(req): Json<setup::LaunchAtLoginReq>) -> Resp {
    run_setup_action(&state, move || setup::set_launch_at_login(req.enabled).map(|e| serde_json::json!({ "launch_at_login": e }))).await
}
async fn post_parent_app_ax(State(state): State<Arc<AppState>>, Json(req): Json<setup::ParentAxReq>) -> impl IntoResponse {
    setup::set_parent_app_accessibility(req.trusted);
    state.read_cache.invalidate_prefix("setup");
    Json(serde_json::json!({ "ok": true, "trusted": req.trusted }))
}

async fn get_update_status(State(state): State<Arc<AppState>>) -> impl IntoResponse { Json(state.updater.status().await) }
async fn get_update_check(State(state): State<Arc<AppState>>, Query(q): Query<UpdateCheckQuery>) -> impl IntoResponse { Json(state.updater.check_for_updates(&state.http, query_bool(q.force.as_deref())).await) }
#[derive(Deserialize, Default)] struct UpdateApplyQuery { force: Option<String>, lang: Option<String> }
async fn post_update_apply(State(state): State<Arc<AppState>>, Query(q): Query<UpdateApplyQuery>) -> Resp {
    if !query_bool(q.force.as_deref()) && has_active_work(&state) {
        return err(StatusCode::CONFLICT, tr(q.lang.as_deref().unwrap_or("en"), "An agent turn, bot run, API request, or login is in progress. Retry when idle, or pass ?force=1.", "에이전트 턴, 봇, API 요청 또는 로그인이 진행 중입니다. 작업이 끝난 뒤 다시 시도하세요 (?force=1로 강제)."));
    }
    ok_or_err(state.updater.apply_update(&state.http).await, StatusCode::BAD_REQUEST)
}
fn update_prefs_response(result: std::io::Result<updater::UpdateStatus>, lang: &str) -> Resp {
    match result {
        Ok(status) => Json(status).into_response(),
        Err(e) => {
            let msg = tr(lang, "Could not save update preferences.", "업데이트 설정을 저장하지 못했습니다.");
            err(StatusCode::INTERNAL_SERVER_ERROR, format!("{msg} {e}"))
        }
    }
}
async fn patch_update_prefs(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, Json(req): Json<updater::UpdatePrefsReq>) -> Resp {
    update_prefs_response(state.updater.set_prefs(req).await, q.lang())
}

fn invalid_switch_settings(lang: &str) -> Resp {
    err(StatusCode::BAD_REQUEST, tr(lang,
        "Choose 0%, 1%, 3%, 5% or 10%.", "0%, 1%, 3%, 5%, 10% 중에서 선택하세요."))
}

async fn patch_prefs(State(state): State<Arc<AppState>>, req: Result<Json<PrefsPatchReq>, axum::extract::rejection::JsonRejection>) -> Resp {
    let req = match req {
        Ok(Json(req)) => req,
        Err(e) if e.body_text().contains("threshold_percent") => return invalid_switch_settings(state.language()),
        Err(e) => return e.into_response(),
    };
    let switching = req.auto_failover.is_some() || req.auto_failover_codex.is_some();
    if let Err(e) = state.store.update_preferences(req.menu_bar_mode, req.sync_interval_mins, req.auto_failover, req.auto_failover_codex).await {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    if switching { run_auto_failover(&state.switch_checks); }
    let s = state.store.snapshot_arc().await;
    Json(serde_json::json!({
        "ok": true,
        "menu_bar_mode": s.menu_bar_mode,
        "sync_interval_mins": s.sync_interval_mins,
        "auto_failover": s.auto_failover,
        "auto_failover_codex": s.auto_failover_enabled(ProviderKind::Codex),
    })).into_response()
}

#[derive(Clone)]
struct SwitchSettings {
    store: Arc<Store>,
    lang: &'static str,
    checks: Arc<[tokio::sync::Notify; 3]>,
}

impl axum::extract::FromRef<Arc<AppState>> for SwitchSettings {
    fn from_ref(s: &Arc<AppState>) -> Self {
        Self { store: s.store.clone(), lang: s.language(), checks: s.switch_checks.clone() }
    }
}

async fn patch_auto_failover(State(s): State<SwitchSettings>, req: Result<Json<AutoFailoverPatch>, axum::extract::rejection::JsonRejection>) -> Resp {
    let Ok(Json(req)) = req else { return invalid_switch_settings(s.lang); };
    match s.store.update_auto_failover(req).await {
        Ok(saved) => {
            run_auto_failover(&s.checks);
            Json(saved).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct ProtectedCapacityUpdateReq {
    #[serde(default)]
    policies: Vec<ProtectedCapacityPolicy>,
}

async fn post_protected_capacity(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ProtectedCapacityUpdateReq>,
) -> Resp {
    match state.store.update_protected_capacity(req.policies).await {
        Ok(saved) => {
            state.bots.notify_quota_updated();
            Json(serde_json::json!({ "ok": true, "protected_capacity": saved })).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct QuotasSimulateQuery {
    #[serde(default)]
    offset_mins: i64,
    #[serde(default)]
    lang: Option<String>,
}

async fn get_quotas_simulate(
    State(state): State<Arc<AppState>>,
    Query(q): Query<QuotasSimulateQuery>,
) -> Resp {
    let snapshot = state.store.snapshot_arc().await;
    let news = state.news.read().await.clone();
    let lang = q.lang.unwrap_or_else(|| "en".to_owned());
    let offset = q.offset_mins.clamp(0, 1440);
    match tokio::task::spawn_blocking(move || {
        routing::simulate_dashboard_at_offset(&snapshot, &news, &lang, Utc::now(), offset)
    }).await {
        Ok(sim) => Json(sim).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("simulation failed: {e}")),
    }
}

const SERVICE_STATUS_TTL: Duration = Duration::from_secs(90);
fn is_service_status_fresh(state: &AppState) -> bool {
    state.status_updated_at.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() < SERVICE_STATUS_TTL)
}
async fn get_service_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Resp {
    if !is_service_status_fresh(&state) {
        let _g = state.status_fetch_lock.lock().await;
        if !is_service_status_fresh(&state) { state.set_service_status(status::fetch_service_statuses(&state.http).await).await; }
    }
    cached_get(&state, &headers, "status".into(), |s| s.status_gen.load(Ordering::Acquire), SERVICE_STATUS_TTL, || async {
        ("application/json", Bytes::from(serde_json::to_vec(&*state.service_status.read().await).unwrap_or_default()))
    }).await
}

async fn compute_analytics_for_state(state: &Arc<AppState>, range: analytics::AnalyticsRange) -> analytics::UsageAnalytics {
    let (persisted, news_snap) = (state.store.snapshot_arc().await, state.news.read().await.clone());
    let dash = advisor::build_dashboard(&persisted, news_snap, "en");
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / KRW_PER_USD);
    tokio::task::spawn_blocking(move || analytics_for_dashboard(&persisted, &dash, range)).await.unwrap_or_else(|_| analytics::UsageAnalytics {
        generated_at: Utc::now(), range: range.as_str().to_owned(), period_days: 30, billed_months: 1.0,
        total_tokens_30d: 0, api_equivalent_usd_30d: 0.0, monthly_subscription_usd: monthly_usd, period_subscription_usd: monthly_usd,
        overall_utilization_pct: None, total_utilized_usd: 0.0, total_idle_usd: monthly_usd, roi_multiplier: None, net_savings_usd: -monthly_usd,
        total_sessions_30d: 0, remote_tokens_30d: 0, remote_api_usd_30d: 0.0, fast_tokens: 0, fast_api_usd: 0.0, archive_days: 0, archive_since: None,
        by_account: vec![], by_provider: vec![], top_projects: vec![], top_models: vec![], daily_14d: vec![], chart_buckets: vec![],
    })
}

fn analytics_for_dashboard(persisted: &PersistedStore, dash: &DashboardResponse, range: analytics::AnalyticsRange) -> analytics::UsageAnalytics {
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / KRW_PER_USD);
    let mut provider_subs: HashMap<ProviderKind, f64> = HashMap::new();
    let mut inputs = Vec::new();
    for acc in dash.accounts.iter().filter(|a| a.enabled) {
        let acc_usd = billing_monthly_cost_usd(acc.billing.monthly_cost, acc.billing.currency.as_deref()).unwrap_or(acc.token_estimate.effective_monthly_usd);
        if acc_usd > 0.0 { *provider_subs.entry(acc.provider).or_insert(0.0) += acc_usd; }
        inputs.push(analytics::AccountAnalyticsInput {
            account_id: acc.id.clone(), label: acc.label.clone(), email: acc.email.clone(), provider: acc.provider,
            tier_label: acc.token_estimate.tier_label.clone(), monthly_subscription_usd: acc_usd, weekly_capacity_tokens: acc.token_estimate.weekly_capacity_tokens,
        });
    }
    analytics::compute_usage_analytics_with_accounts(persisted, range, monthly_usd, &provider_subs, &inputs)
}

async fn get_analytics(State(state): State<Arc<AppState>>, Query(q): Query<AnalyticsQuery>) -> impl IntoResponse {
    Json(compute_analytics_for_state(&state, analytics::AnalyticsRange::from_str_lossy(q.range.as_deref())).await)
}
fn render_analytics_export(data: &analytics::UsageAnalytics, format: Option<&str>) -> (&'static str, &'static str, String) {
    if format.unwrap_or("csv").trim().eq_ignore_ascii_case("json") {
        ("json", "application/json; charset=utf-8", serde_json::to_string_pretty(data).unwrap_or_else(|_| "{}".into()))
    } else { ("csv", "text/csv; charset=utf-8", analytics::export_analytics_csv(data)) }
}
async fn get_analytics_export(State(state): State<Arc<AppState>>, Query(q): Query<AnalyticsQuery>) -> Resp {
    let data = compute_analytics_for_state(&state, analytics::AnalyticsRange::from_str_lossy(q.range.as_deref())).await;
    let (ext, ct, body) = render_analytics_export(&data, q.format.as_deref());
    let disp = HeaderValue::from_str(&format!("attachment; filename=\"nocap-report-{}-{}.{ext}\"", data.range, Utc::now().format("%Y-%m-%d"))).unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    (StatusCode::OK, [(header::CONTENT_TYPE, HeaderValue::from_static(ct)), (header::CONTENT_DISPOSITION, disp)], body).into_response()
}
async fn post_analytics_export_file(State(state): State<Arc<AppState>>, Query(q): Query<AnalyticsQuery>) -> Resp {
    let data = compute_analytics_for_state(&state, analytics::AnalyticsRange::from_str_lossy(q.range.as_deref())).await;
    let (ext, _, body) = render_analytics_export(&data, q.format.as_deref());
    let filename = format!("nocap-report-{}-{}.{ext}", data.range, Utc::now().format("%Y-%m-%d"));
    let downloads = dirs::download_dir().or_else(|| dirs::home_dir().map(|h| h.join("Downloads"))).unwrap_or_else(|| PathBuf::from("/tmp"));
    let dest = downloads.join(&filename);
    let dest_w = dest.clone();
    match tokio::task::spawn_blocking(move || { let _ = std::fs::create_dir_all(&downloads); std::fs::write(&dest_w, body.as_bytes()) }).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("리포트 저장 실패: {e}")),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("리포트 저장 실패: {e}")),
    }
    let _ = tokio::process::Command::new("/usr/bin/open").args(["-R", &dest.to_string_lossy()]).status().await;
    Json(serde_json::json!({ "ok": true, "path": dest.to_string_lossy(), "filename": filename })).into_response()
}

// ---- Unified Local AI Recap & Personal AI Vault ----

#[derive(Deserialize)]
struct RecapQuery { range: Option<String> }

async fn get_recap(State(state): State<Arc<AppState>>, Query(q): Query<RecapQuery>) -> Resp {
    let range = recap::RecapRange::from_str_lossy(q.range.as_deref());
    let account_store_unavailable = state.store.load_failed();
    let persisted = state.store.snapshot_arc().await;
    let news_snap = state.news.read().await.clone();
    let dash = advisor::build_dashboard(&persisted, news_snap, "en");
    let mut ctx = recap::RecapAccountContext::from_dashboard(&dash, account_store_unavailable);
    for thread in state.harness.list_threads() {
        if thread.provider == chat_protocol::Provider::Claude {
            ctx.own_claude_sessions.extend(thread.native_resume_id);
        }
        for session in thread.cli_sessions {
            if session.provider == chat_protocol::Provider::Claude {
                ctx.own_claude_sessions.extend(session.native_resume_id);
            }
        }
    }
    match tokio::task::spawn_blocking(move || recap::compute_local_recap(range, &ctx)).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("결산 집계 실패: {e}")),
    }
}

#[derive(Deserialize)]
struct RecapImageItem { name: String, data_url: String }

#[derive(Deserialize)]
struct SaveRecapImagesReq {
    #[serde(default)] folder: Option<String>,
    #[serde(default)] reveal: bool,
    images: Vec<RecapImageItem>,
}

fn sanitize_single_segment(raw: &str, allow_dot_png: bool) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 80 || s.contains('/') || s.contains('\\') || s.contains("..") {
        return None;
    }
    if allow_dot_png {
        let stem = s.strip_suffix(".png")?;
        if stem.is_empty() || !stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return None;
        }
        Some(format!("{stem}.png"))
    } else if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Some(s.to_owned())
    } else {
        None
    }
}

async fn post_recap_save_images(Json(req): Json<SaveRecapImagesReq>) -> Resp {
    use base64::Engine as _;
    if req.images.is_empty() || req.images.len() > 20 {
        return err(StatusCode::BAD_REQUEST, "저장할 이미지 개수가 올바르지 않습니다 (1~20장)");
    }
    let reveal = req.reveal;
    let saved = tokio::task::spawn_blocking(move || -> Result<(String, PathBuf, Vec<String>), (StatusCode, String)> {
        let default_folder = format!("nocap-recap-{}", chrono::Local::now().format("%Y-%m-%d"));
        let folder_name = req.folder.as_deref().and_then(|f| sanitize_single_segment(f, false)).unwrap_or(default_folder);
        let downloads = dirs::download_dir().or_else(|| dirs::home_dir().map(|h| h.join("Downloads"))).unwrap_or_else(|| PathBuf::from("/tmp"));
        let target_dir = downloads.join(&folder_name);
        std::fs::create_dir_all(&target_dir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("폴더 생성 실패: {e}")))?;
        const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
        let mut saved_files = Vec::with_capacity(req.images.len());
        for (idx, item) in req.images.iter().enumerate() {
            let filename = sanitize_single_segment(&item.name, true).unwrap_or_else(|| format!("nocap-recap-{:02}.png", idx + 1));
            let Some(b64) = item.data_url.strip_prefix("data:image/png;base64,") else {
                return Err((StatusCode::BAD_REQUEST, "PNG 데이터 형식이 아닙니다".to_owned()));
            };
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
                return Err((StatusCode::BAD_REQUEST, "PNG base64 디코딩 실패".to_owned()));
            };
            if bytes.len() < 8 || bytes.len() > 12 * 1024 * 1024 || &bytes[..8] != PNG_MAGIC {
                return Err((StatusCode::BAD_REQUEST, "유효하지 않은 PNG 이미지입니다".to_owned()));
            }
            std::fs::write(target_dir.join(&filename), &bytes)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("이미지 저장 실패: {e}")))?;
            saved_files.push(filename);
        }
        Ok((folder_name, target_dir, saved_files))
    }).await;
    let (folder_name, target_dir, saved_files) = match saved {
        Ok(Ok(v)) => v,
        Ok(Err((status, msg))) => return err(status, msg),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("이미지 저장 실패: {e}")),
    };
    if reveal {
        #[cfg(target_os = "macos")]
        { let _ = tokio::process::Command::new("/usr/bin/open").arg(&target_dir).status().await; }
    }
    Json(serde_json::json!({
        "ok": true, "folder": folder_name, "path": target_dir.to_string_lossy(),
        "saved_count": saved_files.len(), "files": saved_files,
    })).into_response()
}

async fn get_recap_viewer() -> Resp {
    const HTML: &str = include_str!("../docs/recap/index.html");
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store, no-cache, must-revalidate")),
        ],
        Html(HTML),
    ).into_response()
}

async fn get_recap_art(Path(name): Path<String>) -> Resp {
    let bytes: Option<&'static [u8]> = match name.as_str() {
        "prism.webp" => Some(include_bytes!("../docs/recap/art/prism.webp")),
        "ember.webp" => Some(include_bytes!("../docs/recap/art/ember.webp")),
        "cobalt.webp" => Some(include_bytes!("../docs/recap/art/cobalt.webp")),
        "holo.webp" => Some(include_bytes!("../docs/recap/art/holo.webp")),
        _ => None,
    };
    match bytes {
        Some(data) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("image/webp")),
                (header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400")),
            ],
            data,
        ).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize, Default)]
struct VaultSyncReq { #[serde(default)] force: bool }
#[derive(Deserialize, Default)]
struct VaultSettingsReq { auto_sync: Option<bool>, redact_secrets: Option<bool>, sync_interval_mins: Option<u32> }
#[derive(Deserialize, Default)]
struct VaultSearchQuery { q: Option<String>, provider: Option<String>, limit: Option<usize> }
#[derive(Deserialize)]
struct VaultSessionQuery { key: String }
#[derive(Deserialize, Default)]
struct VaultExportReq { format: Option<String>, #[serde(default)] reveal_in_finder: bool }

async fn get_vault_status() -> Resp {
    match tokio::task::spawn_blocking(vault::get_vault_status).await {
        Ok(status) => Json(status).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault status failed: {e}")),
    }
}
async fn post_vault_sync(req: Option<Json<VaultSyncReq>>) -> Resp {
    let force = req.map(|Json(r)| r.force).unwrap_or(false);
    match tokio::task::spawn_blocking(move || vault::sync_vault(force)).await {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault sync failed: {e}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault sync task failed: {e}")),
    }
}
async fn patch_vault_settings(Json(req): Json<VaultSettingsReq>) -> Resp {
    match tokio::task::spawn_blocking(move || vault::update_vault_settings(req.auto_sync, req.redact_secrets, req.sync_interval_mins)).await {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault settings failed: {e}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault settings task failed: {e}")),
    }
}
async fn get_vault_search(Query(q): Query<VaultSearchQuery>) -> Resp {
    let (query, provider, limit) = (q.q.unwrap_or_default(), q.provider, q.limit.unwrap_or(30));
    match tokio::task::spawn_blocking(move || vault::search_vault(&query, provider.as_deref(), limit)).await {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault search failed: {e}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault search task failed: {e}")),
    }
}
async fn get_vault_session(Query(q): Query<VaultSessionQuery>) -> Resp {
    let key = q.key;
    match tokio::task::spawn_blocking(move || vault::get_vault_session(&key)).await {
        Ok(Ok(Some(rec))) => Json(rec).into_response(),
        Ok(Ok(None)) => err(StatusCode::NOT_FOUND, "session not found in vault"),
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault session failed: {e}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault session task failed: {e}")),
    }
}
async fn post_vault_export(Json(req): Json<VaultExportReq>) -> Resp {
    let (fmt, reveal) = (vault::VaultExportFormat::parse(req.format.as_deref()), req.reveal_in_finder);
    match tokio::task::spawn_blocking(move || vault::export_vault_to_downloads(fmt)).await {
        Ok(Ok(res)) => {
            if reveal {
                #[cfg(target_os = "macos")]
                { let _ = tokio::process::Command::new("/usr/bin/open").args(["-R", &res.file_path]).status().await; }
            }
            Json(res).into_response()
        }
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault export failed: {e}")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("vault export task failed: {e}")),
    }
}
async fn post_vault_open_folder(Query(q): Query<LangQuery>) -> Resp {
    open_vault_folder(vault::default_vault_dir(), cfg!(target_os = "macos").then_some("/usr/bin/open"), q.lang()).await
}

async fn open_vault_folder(dir: PathBuf, opener: Option<&str>, lang: &str) -> Resp {
    let failure = tr(lang, "Could not open the vault folder.", "볼트 폴더를 열지 못했습니다.");
    if tokio::fs::create_dir_all(&dir).await.is_err() || !tokio::fs::metadata(&dir).await.is_ok_and(|m| m.is_dir()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, failure);
    }
    let Some(opener) = opener else { return err(StatusCode::NOT_IMPLEMENTED, failure) };
    if !tokio::process::Command::new(opener).arg(&dir).status().await.is_ok_and(|s| s.success()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, failure);
    }
    Json(serde_json::json!({ "ok": true, "path": dir.to_string_lossy() })).into_response()
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn vault_open_folder_creates_missing_directories_and_reports_failures() {
    let base = std::env::temp_dir().join(format!("nocap-vault-open-{}", uuid::Uuid::new_v4()));
    let dir = base.join("vault");
    assert_eq!(open_vault_folder(dir.clone(), Some("/usr/bin/true"), "en").await.status(), StatusCode::OK);
    assert!(dir.is_dir());
    let file = base.join("file");
    std::fs::write(&file, b"").unwrap();
    assert_eq!(open_vault_folder(file.join("vault"), Some("/usr/bin/true"), "en").await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let missing = base.join("missing-opener");
    for opener in ["/usr/bin/false", missing.to_str().unwrap()] {
        assert_eq!(open_vault_folder(dir.clone(), Some(opener), "ko").await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    std::fs::remove_dir_all(base).unwrap();
}

// ---- Activation & Banked Reset ----

#[derive(Deserialize, Default)] #[serde(deny_unknown_fields)] struct ActivateApiCreditsReq {}
async fn post_activate_api_credits(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(_): Json<ActivateApiCreditsReq>) -> Resp {
    match state.store.activate_api_credit_account(&id, Utc::now()).await {
        Ok(p) => {
            state.bots.notify_quota_updated();
            with_dashboard(&state, q.lang(), serde_json::json!({ "ok": true, "provider": p, "account_id": id })).await
        }
        Err(e) => api_credit_pin_error(e, q.lang()),
    }
}
async fn delete_activate_api_credits(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    match state.store.clear_api_credit_pin(&id).await {
        Ok(u) => {
            if u { state.bots.notify_quota_updated(); }
            with_dashboard(&state, q.lang(), serde_json::json!({ "ok": true, "unpinned": u, "account_id": id })).await
        }
        Err(e) => api_credit_pin_error(e, q.lang()),
    }
}
fn api_credit_pin_error(error: store::ActivateApiCreditError, lang: &str) -> Resp {
    use store::ActivateApiCreditError::*;
    err(match error { NotFound => StatusCode::NOT_FOUND, Ineligible(_) => StatusCode::CONFLICT, Persist(_) => StatusCode::INTERNAL_SERVER_ERROR }, error.message(lang))
}
fn switch_note<'a>(note: &'a str, lang: &str) -> &'a str {
    match note {
        "restart_pending" => tr(lang, "Codex is still restarting in the background.", "Codex가 백그라운드에서 다시 시작하고 있어요."),
        "restart_needed" | "restart_failed" => tr(lang, "Restart the Codex app and open terminals to use the new account.", "새 계정을 쓰려면 Codex 앱과 열려 있는 터미널을 다시 시작하세요."),
        "reopen_claude" => tr(lang, "Restart open Claude Code sessions to use this account.", "새 계정을 쓰려면 열려 있는 Claude Code 세션을 다시 시작하세요."),
        "backup_failed" => tr(lang, "Couldn’t save the previous login. You may need to sign in again.", "이전 계정을 저장하지 못했어요. 다시 로그인해야 할 수 있어요."),
        "reopen_antigravity" => tr(lang, "Reopen the Antigravity app or CLI.", "Antigravity 앱이나 CLI를 다시 열어 주세요."),
        FAILOVER_CANCELLED | "login_changed" => tr(lang, "The account in use has already changed.", "사용 중인 계정이 이미 바뀌었어요."),
        "login_unverified" => tr(lang, "Couldn’t confirm the new account.", "새 계정을 확인하지 못했어요."),
        "login_rejected" => tr(lang, "Sign in to this account again.", "이 계정에 다시 로그인해 주세요."),
        "suggestion_unavailable" => tr(lang, "The suggested account is no longer available.", "제안한 계정으로는 지금 바꿀 수 없어요."),
        _ => note,
    }
}

async fn activate_provider(state: Arc<AppState>, id: String, q: LangQuery, provider: ProviderKind) -> Resp {
    let trigger = if q.suggestion == Some(true) { "suggestion" } else { "manual" };
    let worker = state.clone();
    let lang = q.lang();
    match tokio::spawn(async move { switch_active_account(&worker, provider, &id, trigger).await }).await {
        Err(e) => account_worker_error(e),
        Ok(Ok((label, restarted, note))) => with_dashboard(&state, lang, serde_json::json!({
            "ok": true, "activated_label": label, "daemon_restarted": restarted,
            "daemon_note": note.as_deref().map(|n| switch_note(n, lang))
        })).await,
        Ok(Err(e)) if e == CODEX_LOGIN_CONFLICT => err(StatusCode::CONFLICT, tr(lang,
            "Switch cancelled. The local Codex login belongs to a different user than the saved login for this workspace.", CODEX_LOGIN_CONFLICT)),
        Ok(Err(e)) if matches!(e.as_str(), CODEX_ACCOUNT_NOT_FOUND | CLAUDE_ACCOUNT_NOT_FOUND | ANTIGRAVITY_ACCOUNT_NOT_FOUND) =>
            err(StatusCode::NOT_FOUND, tr(lang, "Account not found.", "계정을 찾을 수 없습니다.")),
        Ok(Err(e)) => err(StatusCode::BAD_REQUEST, switch_note(&e, lang)),
    }
}

async fn post_use_banked_reset(State(state): State<Arc<AppState>>, Path((id, credit_id)): Path<(String, String)>, Query(q): Query<LangQuery>) -> Resp {
    tokio::spawn(async move { use_banked_reset(state, id, credit_id, q).await }).await.unwrap_or_else(account_worker_error)
}
async fn use_banked_reset(state: Arc<AppState>, id: String, credit_id: String, q: LangQuery) -> Resp {
    let redeem_res = {
        let lock = state.account_locks.lock_for_account(&id).await;
        let _g = lock.lock().await;
        let Some(mut target) = state.store.account_by_id(&id).await.filter(|a| matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)) else {
            return err(StatusCode::NOT_FOUND, "지원하는 계정을 찾을 수 없습니다");
        };
        let pre = target.credentials.clone();
        let res = match target.provider {
            ProviderKind::Codex => providers::codex::consume_reset_credit(&state.http, &mut target, &credit_id).await,
            ProviderKind::Claude => providers::claude::consume_reset_credit(&state.http, &mut target, &credit_id).await,
            ProviderKind::Antigravity => Err("Antigravity는 리셋권 발동을 지원하지 않습니다".into()),
        };
        if res.is_ok() {
            providers::sync_account(&state.http, &mut target).await;
            let _ = state.store.merge_sync_result_guarded(&target, pre.as_ref(), true).await;
        } else {
            state.store.persist_rotated_credentials(&id, pre.as_ref(), target.credentials.as_ref()).await;
        }
        res
    };
    match redeem_res {
        Ok(outcome) => { run_auto_start_5h_pass(&state).await; with_dashboard(&state, q.lang(), serde_json::json!({ "ok": true, "outcome": outcome })).await }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

// ---- 5h Window Start & Auto-Start ----

fn codex_ext_id(a: &AccountRecord) -> Option<&str> {
    a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()).map(str::trim).filter(|s| !s.is_empty())
}
fn accounts_match(a: &AccountRecord, b: &AccountRecord) -> bool {
    a.id == b.id || (a.provider == ProviderKind::Codex && b.provider == ProviderKind::Codex && codex_ext_id(a).is_some_and(|x| Some(x) == codex_ext_id(b)))
}

fn validate_manual_start_5h_target(account: &AccountRecord, req_window_id: Option<&str>, now: DateTime<Utc>) -> Result<(String, String), Start5hError> {
    use Start5hError::Rejected;
    if !account.enabled { return Err(Rejected("A disabled account cannot start a 5h timer.", "비활성화된 계정의 5h 타이머는 시동할 수 없습니다.")); }
    if account.is_weekly_only() { return Err(Rejected("This weekly-only plan has no 5h session limit, so you cannot start a 5h timer.", "이 계정은 5시간 세션 한도가 없는 주간 전용 플랜이라 5h 타이머를 시동할 수 없습니다.")); }
    let mut idle = startable_5h_windows(account, now).into_iter();
    let Some(id) = req_window_id else {
        return idle.next().ok_or(Rejected("No idle 5h window is available. The timer is already running, the plan is weekly-only, or the weekly limit has been reached.", "현재 시동 가능한 유휴 5h 창이 없습니다 (이미 실행 중이거나 주간 전용/주간 한도 소진 계정입니다)."));
    };
    if let Some(window) = idle.find(|(wid, _)| wid == id) { return Ok(window); }
    let window = account.windows.iter().find(|w| w.id == id).ok_or(Rejected("The requested window does not exist.", "요청한 창이 존재하지 않습니다."))?;
    if !is_primary_5h_window(window) { return Err(Rejected("The requested window does not support starting a 5h session.", "요청한 창은 시동 가능한 5시간 세션 창이 아닙니다.")); }
    if account.provider == ProviderKind::Antigravity && providers::antigravity::start_pool(account, id).is_none() {
        return Err(Rejected("Could not identify the model for this 5h timer.", "이 5시간 타이머에 사용할 모델을 확인할 수 없습니다."));
    }
    if window.resets_at.is_some_and(|r| r > now) { return Err(Rejected("The requested 5h timer is already running.", "요청한 5h 타이머가 이미 실행 중입니다.")); }
    if providers::is_5h_window_idle(account, window, now) { return Err(Rejected("The weekly limit for this 5h window has been reached.", "해당 5h 창에 대응하는 주간 한도가 소진되었습니다.")); }
    Err(Rejected("The requested 5h window is not idle.", "요청한 5h 창은 현재 유휴 상태가 아닙니다."))
}

fn running_5h_reset(account: &AccountRecord, id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    account.windows.iter().find(|w| w.id == id && is_primary_5h_window(w)).and_then(|w| w.resets_at).filter(|&r| r > now)
}

#[derive(Debug, PartialEq)]
enum Start5hError { AccountNotFound, Rejected(&'static str, &'static str), Provider(String), Unconfirmed }
impl Start5hError {
    fn message(&self, lang: &str) -> &str {
        match self {
            Self::AccountNotFound => tr(lang, "Account not found.", "계정을 찾을 수 없습니다"),
            Self::Rejected(en, ko) => tr(lang, en, ko),
            Self::Provider(m) => m,
            Self::Unconfirmed => tr(lang, "The start was sent, but the next reset time of the 5h window could not be confirmed. Refresh in a moment.",
                "시동 요청을 보냈지만 5h 창의 다음 리셋 시각을 확인하지 못했습니다. 잠시 후 새로고침해 주세요."),
        }
    }
}

enum Start5hTrigger { Manual, Automatic }
struct Started5hWindow { account: AccountRecord, via: String, label: String, resets_at: DateTime<Utc> }

async fn start_5h_allowed(store: &Store, provider: ProviderKind, trigger: &Start5hTrigger) -> bool {
    if matches!(trigger, Start5hTrigger::Manual) { return true; }
    let cfg = &store.snapshot_arc().await.auto_start_5h;
    cfg.enabled && provider_auto_start_enabled(cfg, provider)
}

async fn start_verified_5h_window(state: &AppState, id: &str, req_window_id: Option<&str>, trigger: Start5hTrigger) -> Result<Started5hWindow, Start5hError> {
    let lock = state.account_locks.lock_for_account(id).await;
    let _guard = lock.lock().await;
    let mut target = state.store.account_by_id(id).await.ok_or(Start5hError::AccountNotFound)?;
    let now = Utc::now();
    let (window_id, label) = validate_manual_start_5h_target(&target, req_window_id, now)?;
    let key = format!("{id}:{window_id}");
    if matches!(trigger, Start5hTrigger::Automatic) {
        if is_auto_start_blocked_by_error(target.last_error.as_deref()) { return Err(Start5hError::Rejected("Auto-start is paused due to an authentication or rate limit error.", "인증 또는 요청 한도 오류로 인해 자동 시동을 일시 보류 중입니다.")); }
        if state.auto_start_last.lock().await.get(&key).is_some_and(|&(until, _)| until > now) { return Err(Start5hError::Rejected("Waiting to retry auto-start.", "자동 시동 재시도 대기 중입니다.")); }
    }
    let previous = target.credentials.clone();
    if !start_5h_allowed(&state.store, target.provider, &trigger).await { return Err(Start5hError::Rejected("Auto-start is off.", "자동 시동이 꺼져 있습니다.")); }
    let ping = providers::start_5h_window(&state.http, &mut target, Some(&window_id)).await;
    state.store.persist_rotated_credentials(id, previous.as_ref(), target.credentials.as_ref()).await;
    let via = match ping {
        Ok(via) => via,
        Err(error) => {
            if matches!(trigger, Start5hTrigger::Automatic) {
                let mut cd = state.auto_start_last.lock().await;
                let (mins, failures) = auto_start_error_backoff_mins(cd.get(&key).map_or(0, |&(_, f)| f), &error);
                cd.insert(key, (Utc::now() + chrono::Duration::minutes(mins), failures));
            }
            return Err(Start5hError::Provider(error));
        }
    };
    state.auto_start_last.lock().await.insert(key.clone(), (Utc::now() + chrono::Duration::minutes(5), 0));
    let (pre_sync_creds, mut resets_at) = (target.credentials.clone(), None);
    let delays: &[u64] = if target.provider == ProviderKind::Claude { &[5000] } else { &[1500, 2500] };
    for &ms in delays {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        let _ = providers::sync_account_with_mode(&state.http, &mut target, providers::SyncMode::Reset).await;
        if target.last_error.is_none() {
            resets_at = running_5h_reset(&target, &window_id, Utc::now());
            if resets_at.is_some() { break; }
        } else if target.last_error.as_deref().is_some_and(is_rate_limit_error) { break; }
    }
    let _ = state.store.merge_sync_result_guarded(&target, pre_sync_creds.as_ref(), true).await;
    let mut cd = state.auto_start_last.lock().await;
    if cd.len() > 128 { let cutoff = Utc::now() - chrono::Duration::hours(2); cd.retain(|_, (until, _)| *until > cutoff); }
    cd.insert(key, (Utc::now() + chrono::Duration::minutes(if resets_at.is_some() { 1 } else { 60 }), 0));
    Ok(Started5hWindow { account: target, via, label, resets_at: resets_at.ok_or(Start5hError::Unconfirmed)? })
}

async fn run_auto_start_5h_pass(state: &Arc<AppState>) {
    let _g = state.auto_start_pass_lock.lock().await;
    let persisted = state.store.snapshot_arc().await;
    let cfg = &persisted.auto_start_5h;
    if !cfg.enabled { return; }
    let now = Utc::now();
    for acc in persisted.accounts.iter().filter(|a| a.enabled && !is_auto_start_blocked_by_error(a.last_error.as_deref()) && provider_auto_start_enabled(cfg, a.provider)) {
        for (wid, wlabel) in startable_5h_windows(acc, now) {
            match start_verified_5h_window(state, &acc.id, Some(&wid), Start5hTrigger::Automatic).await {
                Ok(s) if persisted.notifications.enabled => {
                    state.notifier.timer_started(&s.account, &s.label);
                    notifier::enqueue_notification(
                        &format!("⏱️ 5h 타이머 자동 시동 · {}", s.account.provider.display_name()),
                        &format!("{} ({}) — {}으로 5시간 시계를 미리 시작했습니다 · {} 리셋 예정", s.account.label, s.label, s.via, advisor::format_local_reset_ko_en(s.resets_at, true)),
                        "open_dashboard",
                    );
                }
                Err(Start5hError::Provider(e)) => tracing::warn!("5h auto-start failed for {} ({wlabel}): {e}", acc.label),
                _ => {}
            }
        }
    }
}

#[derive(Deserialize, Default)] struct Start5hReq { #[serde(default)] window_id: Option<String> }

async fn post_start_5h_window(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, body: Option<Json<Start5hReq>>) -> Resp {
    let wid = body.and_then(|Json(b)| b.window_id);
    let w = Arc::clone(&state);
    let result = match tokio::spawn(async move { start_manual_window(&w, &id, wid.as_deref()).await }).await {
        Ok(r) => r, Err(e) => return account_worker_error(e),
    };
    match result {
        Ok((via, wl)) => with_dashboard(&state, q.lang(), serde_json::json!({ "ok": true, "via": via, "window_label": wl })).await,
        Err(e) => err(match e { Start5hError::AccountNotFound => StatusCode::NOT_FOUND, Start5hError::Unconfirmed => StatusCode::BAD_GATEWAY, _ => StatusCode::BAD_REQUEST }, e.message(q.lang())),
    }
}

async fn start_manual_window(state: &AppState, id: &str, req_window_id: Option<&str>) -> Result<(String, String), Start5hError> {
    let started = start_verified_5h_window(state, id, req_window_id, Start5hTrigger::Manual).await?;
    Ok(finish_manual_window(&state.notifier, started, state.store.snapshot_arc().await.notifications.enabled))
}

fn finish_manual_window(notifier: &Notifier, started: Started5hWindow, notifications_enabled: bool) -> (String, String) {
    if notifications_enabled { notifier.timer_started(&started.account, &started.label); }
    (started.via, started.label)
}

async fn patch_auto_start_5h(State(state): State<Arc<AppState>>, Json(req): Json<AutoStart5hSettings>) -> Resp {
    match state.store.update_auto_start_5h(req).await {
        Ok(saved) => { if saved.enabled { let st = Arc::clone(&state); tokio::spawn(async move { run_auto_start_5h_pass(&st).await; }); } Json(saved).into_response() }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Auto-Redeem Expiring Banked Resets ----

const AUTO_REDEEM_KEEP_AWAKE_BUFFER_MINS: i64 = 60;
const AUTO_REDEEM_MIN_REMAINING_SECS: i64 = 5;
const AUTO_REDEEM_PRESYNC_FALLBACK_SECS: i64 = 120;

#[derive(Debug, Clone)]
struct PendingRedeem {
    account_id: String, account_label: String, credit: BankedResetCredit,
    used_windows: Vec<(String, f64)>, mins_left: i64,
}

#[derive(Debug, Clone)]
enum AutoRedeemAttempt {
    Finalized { expires_at: DateTime<Utc> },
    RetryAfter { retry_after: DateTime<Utc>, attempts: u32, expires_at: DateTime<Utc>, pending: Box<PendingRedeem> },
}
impl AutoRedeemAttempt {
    fn expires_at(&self) -> DateTime<Utc> { match *self { Self::Finalized { expires_at } | Self::RetryAfter { expires_at, .. } => expires_at } }
    fn is_finalized(&self) -> bool { matches!(self, Self::Finalized { .. }) }
    fn attempts(&self) -> u32 { match *self { Self::RetryAfter { attempts, .. } => attempts, Self::Finalized { .. } => 0 } }

    fn missing_from(&self, key: &str, account: &AccountRecord) -> bool {
        matches!(self, Self::RetryAfter { pending, .. } if pending.account_id == account.id)
            && account.last_error.is_none() && credit_gone(account, key)
    }

    /// An expiry counts as missed only while automatic use is still switched on (`auto_on`).
    fn settlement_if_gone(&self, key: &str, account: &AccountRecord, auto_on: bool, now: DateTime<Utc>) -> Option<(RedeemAttemptRecord, Option<RedeemAlert>)> {
        if !self.missing_from(key, account) { return None; }
        let Self::RetryAfter { pending, expires_at, .. } = self else { return None };
        let (provider, label, credit, exp) = (account.provider, &pending.account_label, &pending.credit, *expires_at);
        Some(if usage_confirms_redeem(account, credit, &pending.used_windows) {
            let (record, alert) = redeemed_reset(account, label, credit, now, &pending.used_windows, pending.mins_left);
            (record, Some(alert))
        } else if auto_on && now >= exp {
            let (record, alert) = missed_reset(account, label, credit, now, exp);
            (record, Some(alert))
        } else {
            (RedeemAttemptRecord {
                at: now, outcome: "skipped", provider, account_label: label.clone(), credit_label: Some(credit.label.clone()),
                detail_ko: Some("계정에 이 리셋권이 더 이상 없습니다.".into()),
                detail_en: Some("This reset is no longer in the account.".into()),
                error: None,
            }, None)
        })
    }

    fn settle_if_gone(&mut self, key: &str, account: &AccountRecord, auto_on: bool, now: DateTime<Utc>) -> Option<(RedeemAttemptRecord, Option<RedeemAlert>)> {
        let result = self.settlement_if_gone(key, account, auto_on, now)?;
        *self = Self::Finalized { expires_at: self.expires_at() };
        Some(result)
    }
}

fn credit_gone(account: &AccountRecord, key: &str) -> bool {
    !account.api_banked_resets.iter().any(|c| auto_redeem_credit_key(account, c).as_deref() == Some(key))
}

fn usage_confirms_redeem(account: &AccountRecord, credit: &BankedResetCredit, before: &[(String, f64)]) -> bool {
    if before.is_empty() { return false; }
    let max_used = |windows: &[(String, f64)]| windows.iter().map(|(_, u)| *u).fold(0.0_f64, f64::max);
    let after = max_used(&credit_redeemable_usage_windows(account, credit));
    after < AUTO_REDEEM_MIN_USED_PERCENT || max_used(before) - after >= 10.0
}

pub(crate) fn auto_redeem_credit_key(account: &AccountRecord, credit: &BankedResetCredit) -> Option<String> {
    let exp_ts = credit.expires_at?.timestamp();
    match account.provider {
        ProviderKind::Claude if credit.source == "claude_api" => Some(format!("claude:{}:{}:{exp_ts}", account.id, credit.grant_id.as_deref().map(str::trim).filter(|s| !s.is_empty())?)),
        ProviderKind::Codex if credit.source == "codex_api" => (!credit.id.trim().is_empty()).then(|| format!("codex:{}:{}:{exp_ts}", account.id, credit.id.trim())),
        _ => None,
    }
}
pub(crate) fn credit_requires_limit_unmet(p: ProviderKind, c: &BankedResetCredit) -> bool { p == ProviderKind::Claude && c.usable_now == Some(false) && c.use_requires_limit != Some(false) }
pub(crate) use advisor::credit_redeemable_usage_windows;
use advisor::AUTO_REDEEM_MIN_USED_PERCENT;

pub(crate) fn format_usage_summary(used_windows: &[(String, f64)]) -> String {
    used_windows.iter().map(|(l, u)| format!("{l} {:.0}% 사용", u.round())).collect::<Vec<_>>().join(" · ")
}

fn format_usage_summary_en(used_windows: &[(String, f64)]) -> String {
    used_windows.iter().map(|(l, u)| format!("{l} {:.0}% used", u.round())).collect::<Vec<_>>().join(" · ")
}

fn is_permanent_auto_redeem_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    const LOW: &[&str] = &["nothing_to_reset", "no_credit", "not_limited", "already_used", "already_redeemed", "ineligible", "http 400", "http 403", "http 404", "grant_id"];
    const RAW: &[&str] = &["한도에 도달하지 않아", "이미 사용된", "이미 만료되었거나 소진", "사용할 수 없습니다", "인증 정보가 없습니다", "재로그인이 필요"];
    LOW.iter().any(|p| low.contains(p)) || RAW.iter().any(|p| err.contains(p))
}

fn next_recheck_before_expiry(now: DateTime<Utc>, expires_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if (expires_at - now).num_seconds() <= 60 { return None; }
    let next = (now + chrono::Duration::seconds(180)).min(expires_at - chrono::Duration::seconds(45));
    (next > now).then_some(next)
}

fn auto_redeem_window(
    acc: &AccountRecord, c: &BankedResetCredit, cfg: &AutoRedeemBankedSettings,
    states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if !acc.enabled || acc.source == AccountSource::Manual || !cfg.provider_enabled(acc.provider) { return None; }
    let deadline = advisor::banked_deadline(acc, c, now)?;
    let trigger = advisor::banked_auto_trigger(c, cfg.normalized_lead_minutes(), deadline)?;
    let next = match states.get(&auto_redeem_credit_key(acc, c)?) {
        Some(AutoRedeemAttempt::Finalized { .. }) => return None,
        Some(AutoRedeemAttempt::RetryAfter { retry_after, .. }) => trigger.max(*retry_after),
        None => trigger,
    };
    ((deadline - now.max(next)).num_seconds() > AUTO_REDEEM_MIN_REMAINING_SECS).then_some((next, deadline))
}

fn is_credit_due_for_auto_redeem(acc: &AccountRecord, c: &BankedResetCredit, cfg: &AutoRedeemBankedSettings, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    auto_redeem_window(acc, c, cfg, states, now).is_some_and(|(trigger, _)| trigger <= now)
}

fn has_any_due_auto_redeem(store: &PersistedStore, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    store.accounts.iter().any(|a| states.iter().any(|(key, attempt)| attempt.missing_from(key, a))
        || a.api_banked_resets.iter().any(|c| is_credit_due_for_auto_redeem(a, c, &store.auto_redeem_banked, states, now)))
}

/// Finished keys, and pending ones past their expiry: the pass reports those itself once a sync settles them.
fn redeem_keys_without_expiry_alert(states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> HashSet<String> {
    states.iter().filter(|&(_, v)| v.is_finalized() || v.expires_at() <= now).map(|(k, _)| k.clone()).collect()
}

fn should_keep_awake_for_banked_redeem(store: &PersistedStore, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    let cfg = &store.auto_redeem_banked;
    if !cfg.enabled { return false; }
    let buffer = chrono::Duration::minutes(AUTO_REDEEM_KEEP_AWAKE_BUFFER_MINS);
    store.accounts.iter().any(|acc| acc.api_banked_resets.iter().any(|c| {
        auto_redeem_window(acc, c, cfg, states, now).is_some_and(|(trigger, _)| trigger - now <= buffer)
            && !credit_requires_limit_unmet(acc.provider, c)
            && !credit_redeemable_usage_windows(acc, c).is_empty()
    }))
}

#[derive(Debug, Clone)]
struct RedeemAttemptRecord {
    at: DateTime<Utc>,
    outcome: &'static str,
    provider: ProviderKind,
    account_label: String,
    credit_label: Option<String>,
    detail_ko: Option<String>,
    detail_en: Option<String>,
    error: Option<String>,
}

fn auto_redeem_status_summary(store: &PersistedStore, states: &HashMap<String, AutoRedeemAttempt>, last: Option<RedeemAttemptRecord>, keep_awake_active: bool, lang: &str, now: DateTime<Utc>) -> Option<AutoRedeemStatusSummary> {
    let cfg = &store.auto_redeem_banked;
    if !cfg.enabled { return None; }
    let armed: Vec<_> = store.accounts.iter()
        .flat_map(|a| a.api_banked_resets.iter().filter_map(move |c| {
            let (trigger, exp) = auto_redeem_window(a, c, cfg, states, now)?;
            Some((a, c, trigger, exp))
        }))
        .collect();
    let mut s = AutoRedeemStatusSummary { armed_count: armed.len(), keep_awake_active, ..Default::default() };
    if let Some(r) = last {
        s.last_attempt_at = Some(r.at);
        s.last_attempt_outcome = Some(r.outcome.to_owned());
        s.last_attempt_error = r.error;
        s.last_attempt_provider = Some(r.provider);
        s.last_attempt_account_label = Some(r.account_label);
        s.last_attempt_credit_label = r.credit_label;
        s.last_attempt_detail = if lang == "ko" { r.detail_ko.or(r.detail_en) } else { r.detail_en.or(r.detail_ko) };
    }
    if let Some((acc, c, trigger, exp)) = armed.into_iter().min_by_key(|(.., trigger, _)| *trigger) {
        let (limit_unmet, has_usage) = (credit_requires_limit_unmet(acc.provider, c), !credit_redeemable_usage_windows(acc, c).is_empty());
        s.next_skip_reason = if limit_unmet { Some(tr(lang, "Limit not reached (usable only at 0%)", "한도 미도달 (0%일 때만 사용 가능)")) }
            else if !has_usage { Some(tr(lang, "Nothing to reset (0% used)", "초기화할 사용량 없음 (0% 사용)")) } else { None }.map(str::to_owned);
        (s.next_credit_label, s.next_account_label, s.next_provider) = (Some(c.label.clone()), Some(acc.label.clone()), Some(acc.provider));
        (s.next_expires_at, s.next_trigger_at, s.next_usable_now, s.next_has_usage) = (Some(exp), Some(trigger), c.usable_now != Some(false), has_usage);
    }
    Some(s)
}

/// Deterministic RFC 4122 UUID derived from `credit_key` so Codex auto-redeem retries reuse the
/// exact same `redeem_request_id` and receive `already_redeemed` instead of `no_credit` after a timeout.
fn auto_redeem_request_id(credit_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(format!("nocap-auto-redeem:{credit_key}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&hash[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(b).to_string()
}

/// On a failed pre-redeem sync, redeem from cached state instead of re-deferring when time is short or the API is rate-limiting us.
fn presync_should_fallback(soonest_secs: i64, sync_error: Option<&str>) -> bool {
    soonest_secs <= AUTO_REDEEM_PRESYNC_FALLBACK_SECS || sync_error.is_some_and(is_rate_limit_error)
}

type RedeemAlert = (ProviderKind, String, String, notifier::ResetNotice);

fn redeemed_reset(account: &AccountRecord, label: &str, reset: &BankedResetCredit, now: DateTime<Utc>, used: &[(String, f64)], mins_left: i64) -> (RedeemAttemptRecord, RedeemAlert) {
    let (provider, credit) = (account.provider, &reset.label);
    let usage_before = format_usage_summary(used);
    let record = RedeemAttemptRecord {
        at: now, outcome: "redeemed", provider, account_label: label.to_owned(), credit_label: Some(credit.to_owned()),
        detail_ko: Some(format!("{usage_before} → 초기화됨")),
        detail_en: Some(format!("{} → reset", format_usage_summary_en(used))),
        error: None,
    };
    (record, (provider, format!("✅ 리셋권 자동 사용 완료 · {}", provider.display_name()),
        format!("{label} — {credit} 만료 약 {mins_left}분 전 자동 적용 완료! ({usage_before} → 초기화됨)"), notifier::ResetNotice::new(account, reset, true)))
}

fn missed_reset(account: &AccountRecord, label: &str, reset: &BankedResetCredit, now: DateTime<Utc>, exp: DateTime<Utc>) -> (RedeemAttemptRecord, RedeemAlert) {
    let (provider, credit) = (account.provider, &reset.label);
    let exp_clock = exp.with_timezone(&chrono::Local).format("%H:%M").to_string();
    let body_ko = format!("{label} — {credit} 만료 시각({exp_clock})을 지나 자동 사용을 실행하지 못했습니다.");
    let record = RedeemAttemptRecord {
        at: now, outcome: "missed", provider, account_label: label.to_owned(), credit_label: Some(credit.to_owned()),
        detail_ko: Some(format!("만료 시각({exp_clock}) 경과로 미실행")),
        detail_en: Some(format!("Expired at {exp_clock} before auto-redeem could run")),
        error: Some(body_ko.clone()),
    };
    (record, (provider, format!("❌ 리셋권 자동 사용 놓침 · {}", provider.display_name()), body_ko, notifier::ResetNotice::new(account, reset, true)))
}

fn settle_missing_resets(state: &AppState, states: &mut HashMap<String, AutoRedeemAttempt>, account: &AccountRecord, auto_on: bool, now: DateTime<Utc>, alerts: &mut Vec<RedeemAlert>) -> bool {
    let mut redeemed = false;
    for (key, attempt) in states {
        if let Some((record, alert)) = attempt.settle_if_gone(key, account, auto_on, now) {
            redeemed |= record.outcome == "redeemed";
            state.record_redeem_attempt(record);
            alerts.extend(alert);
        }
    }
    redeemed
}

fn defer_redeem(states: &mut HashMap<String, AutoRedeemAttempt>, key: String, retry_after: DateTime<Utc>, attempts: u32, expires_at: DateTime<Utc>, account: &AccountRecord, credit: &BankedResetCredit) {
    // A later deferral must not erase the usage observed before a real request.
    let pending = match states.remove(&key) {
        Some(AutoRedeemAttempt::RetryAfter { pending, .. }) => pending,
        _ => Box::new(PendingRedeem {
            account_id: account.id.clone(), account_label: account.label.clone(), credit: credit.clone(),
            used_windows: Vec::new(), mins_left: 0,
        }),
    };
    states.insert(key, AutoRedeemAttempt::RetryAfter { retry_after, attempts, expires_at, pending });
}

#[allow(clippy::too_many_arguments)]
async fn defer_or_finalize_skip(
    state: &AppState,
    key: String,
    now_step: DateTime<Utc>,
    exp: DateTime<Utc>,
    account: &AccountRecord,
    credit: &BankedResetCredit,
    body_ko: String,
    detail_en: String,
) -> Option<RedeemAlert> {
    let provider = account.provider;
    let finalized = {
        let mut states = state.auto_redeem_state.lock().await;
        if let Some(retry_after) = next_recheck_before_expiry(now_step, exp) {
            defer_redeem(&mut states, key, retry_after, 0, exp, account, credit);
            false
        } else { states.insert(key, AutoRedeemAttempt::Finalized { expires_at: exp }); true }
    };
    state.record_redeem_attempt(RedeemAttemptRecord {
        at: Utc::now(),
        outcome: if finalized { "skipped" } else { "deferred" },
        provider,
        account_label: account.label.clone(),
        credit_label: Some(credit.label.clone()),
        detail_ko: Some(body_ko.clone()),
        detail_en: Some(detail_en),
        error: Some(body_ko.clone()),
    });
    finalized.then(|| (provider, format!("⏭️ 리셋권 자동 사용 건너뜀 · {}", provider.display_name()), body_ko, notifier::ResetNotice::new(account, credit, true)))
}

async fn auto_redeem_allowed(store: &Store, provider: ProviderKind) -> bool {
    store.snapshot_arc().await.auto_redeem_banked.provider_enabled(provider)
}

async fn run_auto_redeem_banked_pass(state: &Arc<AppState>) {
    let _g = state.auto_redeem_pass_lock.lock().await;
    let persisted = state.store.snapshot_arc().await;
    let cfg = persisted.auto_redeem_banked.clone();
    let now = Utc::now();
    let (mut redeemed_any, notify_on) = (false, persisted.notifications.enabled);
    let mut alerts = Vec::new();
    let due_ids: Vec<String> = {
        let mut states = state.auto_redeem_state.lock().await;
        for account in &persisted.accounts {
            redeemed_any |= settle_missing_resets(state, &mut states, account, cfg.provider_enabled(account.provider), now, &mut alerts);
        }
        let cutoff = now - chrono::Duration::hours(6);
        states.retain(|_, st| st.expires_at() > cutoff);
        persisted.accounts.iter().filter(|a| a.api_banked_resets.iter().any(|c| is_credit_due_for_auto_redeem(a, c, &cfg, &states, now))).map(|a| a.id.clone()).collect()
    };
    if notify_on {
        for (provider, title, body, reset) in alerts { state.notifier.auto_redeem_event(provider, &title, &body, reset); }
    }

    for acc_id in due_ids {
        let lock = state.account_locks.lock_for_account(&acc_id).await;
        let _ag = lock.lock().await;
        let Some(mut target) = state.store.account_by_id(&acc_id).await else { continue };
        let initial_due: Vec<_> = {
            let (st, tnow) = (state.auto_redeem_state.lock().await, Utc::now());
            target.api_banked_resets.iter().filter(|c| is_credit_due_for_auto_redeem(&target, c, &cfg, &st, tnow))
                .filter_map(|c| Some((auto_redeem_credit_key(&target, c)?, advisor::banked_deadline(&target, c, tnow)?, c.clone()))).collect()
        };
        if initial_due.is_empty() { continue; }

        let mut acc_synced = false;
        let mut acc_alerts = Vec::new();
        let pre_creds = target.credentials.clone();
        let synced = providers::sync_account_with_mode(&state.http, &mut target, providers::SyncMode::Manual).await;
        let sync_ok = synced && target.last_error.is_none();
        if synced { let _ = state.store.merge_sync_result_guarded(&target, pre_creds.as_ref(), true).await; acc_synced = true; }
        let after_now = Utc::now();
        if !sync_ok {
            let soonest = initial_due.iter().map(|(_, e, _)| (*e - after_now).num_seconds()).min().unwrap_or(0);
            let sync_err = target.last_error.clone().unwrap_or_else(|| "pre-sync failed".into());
            if !presync_should_fallback(soonest, Some(&sync_err)) {
                let mut states = state.auto_redeem_state.lock().await;
                for (k, exp, credit) in initial_due {
                    // Pre-sync deferrals keep the redeem attempt budget intact; the fallback window bounds them.
                    let attempts = states.get(&k).map_or(0, AutoRedeemAttempt::attempts);
                    defer_redeem(&mut states, k, after_now + chrono::Duration::seconds(30), attempts, exp, &target, &credit);
                }
                drop(states);
                state.record_redeem_attempt(RedeemAttemptRecord {
                    at: Utc::now(),
                    outcome: "retrying",
                    provider: target.provider,
                    account_label: target.label.clone(),
                    credit_label: target.api_banked_resets.iter().min_by_key(|c| c.expires_at).map(|c| c.label.clone()),
                    detail_ko: None,
                    detail_en: None,
                    error: Some(sync_err),
                });
                tracing::warn!("Auto-redeem pre-sync failed for {} ({soonest}s left); will retry in 30s", target.label);
                if acc_synced { evaluate_notifications_now(state).await; }
                continue;
            }
            tracing::warn!("Auto-redeem pre-sync failed for {} with {soonest}s left ({sync_err}); falling back to cached state", target.label);
        }

        let mut due_credits: Vec<(String, BankedResetCredit)> = {
            let st = state.auto_redeem_state.lock().await;
            target.api_banked_resets.iter().filter(|c| is_credit_due_for_auto_redeem(&target, c, &cfg, &st, after_now))
                .filter_map(|c| Some((auto_redeem_credit_key(&target, c)?, c.clone()))).collect()
        };
        due_credits.sort_by_key(|(_, c)| c.expires_at);
        if sync_ok {
            let mut states = state.auto_redeem_state.lock().await;
            redeemed_any |= settle_missing_resets(state, &mut states, &target, cfg.provider_enabled(target.provider), after_now, &mut acc_alerts);
            for (key, exp, _) in initial_due {
                if !due_credits.iter().any(|(k, _)| *k == key) { states.entry(key).or_insert(AutoRedeemAttempt::Finalized { expires_at: exp }); }
            }
            state.bump_auto_redeem_gen();
        }
        let mut seen = HashSet::new();
        due_credits.retain(|(k, _)| seen.insert(k.clone()));

        for (credit_key, credit) in due_credits {
            let now_step = Utc::now();
            let Some(exp) = advisor::banked_deadline(&target, &credit, now_step) else { continue };
            let secs_left = (exp - now_step).num_seconds();
            if secs_left <= AUTO_REDEEM_MIN_REMAINING_SECS {
                if (now_step - exp).num_seconds() <= 6 * 3600 {
                    state.auto_redeem_state.lock().await.insert(credit_key, AutoRedeemAttempt::Finalized { expires_at: exp });
                    let (record, alert) = missed_reset(&target, &target.label, &credit, now_step, exp);
                    state.record_redeem_attempt(record);
                    acc_alerts.push(alert);
                }
                continue;
            }
            if credit_requires_limit_unmet(target.provider, &credit) {
                if let Some(alert) = defer_or_finalize_skip(
                    state, credit_key, now_step, exp, &target, &credit,
                    format!("{} — {} 만료 직전이나 한도 도달 필수 조건(0% 미도달)으로 자동 발동할 수 없습니다.", target.label, credit.label),
                    "Limit not reached (requires 0% remaining)".into(),
                ).await {
                    acc_alerts.push(alert);
                }
                continue;
            }
            let used_windows = credit_redeemable_usage_windows(&target, &credit);
            if used_windows.is_empty() {
                if let Some(alert) = defer_or_finalize_skip(
                    state, credit_key, now_step, exp, &target, &credit,
                    format!("{} — {} 만료 직전 확인 결과 초기화할 사용량이 0%여서 건너뛰었습니다.", target.label, credit.label),
                    "Nothing to reset (0% used)".into(),
                ).await {
                    acc_alerts.push(alert);
                }
                continue;
            }
            let mins_left = ((secs_left + 59) / 60).max(1);
            let mut pre_creds = target.credentials.clone();
            let req_id = auto_redeem_request_id(&credit_key);
            if !auto_redeem_allowed(&state.store, target.provider).await { break; }
            let redeem_res = match target.provider {
                ProviderKind::Codex => providers::codex::consume_reset_credit_with_request_id(&state.http, &mut target, &credit.id, &req_id).await,
                ProviderKind::Claude => providers::claude::consume_reset_credit(&state.http, &mut target, &credit.id).await,
                ProviderKind::Antigravity => continue,
            };
            match redeem_res {
                Ok(outcome) => {
                    tracing::info!("Auto-redeemed expiring banked reset for {} ({}, outcome={outcome}, usage_before={})", target.label, credit.label, format_usage_summary(&used_windows));
                    state.auto_redeem_state.lock().await.insert(credit_key, AutoRedeemAttempt::Finalized { expires_at: exp });
                    let (record, alert) = redeemed_reset(&target, &target.label, &credit, Utc::now(), &used_windows, mins_left);
                    state.record_redeem_attempt(record);
                    providers::sync_account(&state.http, &mut target).await;
                    let _ = state.store.merge_sync_result_guarded(&target, pre_creds.as_ref(), true).await;
                    redeemed_any = true; acc_synced = true;
                    acc_alerts.push(alert);
                    break;
                }
                Err(err) => {
                    if state.store.persist_rotated_credentials(&acc_id, pre_creds.as_ref(), target.credentials.as_ref()).await {
                        pre_creds = target.credentials.clone();
                    }
                    let (finalized_now, attempts) = {
                        let mut states = state.auto_redeem_state.lock().await;
                        let att = states.get(&credit_key).map_or(0, AutoRedeemAttempt::attempts).saturating_add(1);
                        let retry_at = Utc::now() + chrono::Duration::seconds(30);
                        if !is_permanent_auto_redeem_error(&err) && att < 3 && (exp - retry_at).num_seconds() > AUTO_REDEEM_MIN_REMAINING_SECS {
                            let pending = Box::new(PendingRedeem {
                                account_id: acc_id.clone(), account_label: target.label.clone(), credit: credit.clone(),
                                used_windows: used_windows.clone(), mins_left,
                            });
                            states.insert(credit_key.clone(), AutoRedeemAttempt::RetryAfter { retry_after: retry_at, attempts: att, expires_at: exp, pending });
                            (false, att)
                        } else { states.insert(credit_key.clone(), AutoRedeemAttempt::Finalized { expires_at: exp }); (true, att) }
                    };
                    let low = err.to_ascii_lowercase();
                    let already_spent = low.contains("already_used") || low.contains("no_credit") || err.contains("이미 사용된") || err.contains("이미 만료되었거나 소진");
                    // If a retry hits `already_spent`, attempt 1 may have succeeded before timing out.
                    if finalized_now && already_spent && attempts >= 2 {
                        providers::sync_account(&state.http, &mut target).await;
                        let _ = state.store.merge_sync_result_guarded(&target, pre_creds.as_ref(), true).await;
                        acc_synced = true;
                        if credit_gone(&target, &credit_key) && usage_confirms_redeem(&target, &credit, &used_windows) {
                            tracing::info!("Auto-redeem confirmed after retry already_spent for {} ({}, usage_before={})", target.label, credit.label, format_usage_summary(&used_windows));
                            let (record, alert) = redeemed_reset(&target, &target.label, &credit, Utc::now(), &used_windows, mins_left);
                            state.record_redeem_attempt(record);
                            redeemed_any = true;
                            acc_alerts.push(alert);
                            break;
                        }
                    }
                    state.record_redeem_attempt(RedeemAttemptRecord {
                        at: Utc::now(),
                        outcome: if finalized_now { "failed" } else { "retrying" },
                        provider: target.provider,
                        account_label: target.label.clone(),
                        credit_label: Some(credit.label.clone()),
                        detail_ko: Some(err.clone()),
                        detail_en: Some(err.clone()),
                        error: Some(err.clone()),
                    });
                    tracing::warn!("Auto-redeem failed for {} ({}, attempt={attempts}, finalized={finalized_now}): {err}", target.label, credit.label);
                    if finalized_now && !already_spent {
                        acc_alerts.push((
                            target.provider,
                            format!("⚠️ 리셋권 자동 사용 실패 · {}", target.provider.display_name()),
                            format!("{} — {}: {err}", target.label, credit.label),
                            notifier::ResetNotice::new(&target, &credit, true),
                        ));
                    }
                }
            }
        }
        // Flush per-account so completion alerts fire immediately without waiting for later accounts.
        if acc_synced { evaluate_notifications_now(state).await; }
        if notify_on {
            for (provider, title, body, reset) in acc_alerts {
                state.notifier.auto_redeem_event(provider, &title, &body, reset);
            }
        }
    }
    if redeemed_any { run_auto_start_5h_pass(state).await; }
}

async fn patch_auto_redeem_banked(State(state): State<Arc<AppState>>, Json(req): Json<AutoRedeemBankedSettings>) -> Resp {
    match state.store.update_auto_redeem_banked(req).await {
        Ok(saved) => { if saved.enabled { let st = Arc::clone(&state); tokio::spawn(async move { run_auto_redeem_banked_pass(&st).await; }); } Json(saved).into_response() }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- Account switching ----

const CODEX_LOGIN_CONFLICT: &str = "로컬 Codex 로그인과 이 워크스페이스에 저장된 로그인의 사용자가 달라 전환을 취소했습니다.";
const CODEX_ACCOUNT_NOT_FOUND: &str = "Codex 계정을 찾을 수 없습니다";
const CLAUDE_ACCOUNT_NOT_FOUND: &str = "Claude 계정을 찾을 수 없습니다";
const ANTIGRAVITY_ACCOUNT_NOT_FOUND: &str = "Antigravity 계정을 찾을 수 없습니다";
const FAILOVER_CANCELLED: &str = "failover_policy_changed";


struct Suggestion {
    key: String,
    reset: i64,
    target: String,
}

struct VerifiedSwitch<'a> {
    wait_for_idle: bool,
    from: &'a str,
    target: &'a AccountRecord,
    policy: Option<&'a PersistedStore>,
    marks: &'a [LimitMark],
    model: Option<&'static str>,
}

async fn refresh_login_identity(provider: ProviderKind) -> bool {
    match provider {
        ProviderKind::Claude => providers::claude::read_local_auth_snapshot_checked().await.is_ok_and(|(_, login)| login.is_some()),
        ProviderKind::Antigravity => providers::antigravity::read_local_auth_credentials_checked().await.is_ok_and(|v| v.is_some_and(|(_, email)| email.is_some())),
        ProviderKind::Codex => providers::codex::read_local_auth_credentials().is_some(),
    }
}

/// Every account switch goes through here: it is recorded for the dashboard, and held bots re-check
/// their quota at once.
async fn switch_active_account(state: &Arc<AppState>, provider: ProviderKind, target_id: &str, trigger: &str) -> Result<(String, bool, Option<String>), String> {
    switch_active_account_from(state, provider, target_id, trigger, None, None).await
}

fn check_switch_source(expected_from_id: Option<&str>, active_id: Option<&str>) -> Result<(), String> {
    if expected_from_id.is_some() && expected_from_id != active_id {
        return Err(FAILOVER_CANCELLED.into());
    }
    Ok(())
}

async fn switch_active_account_from(
    state: &Arc<AppState>, provider: ProviderKind, target_id: &str, trigger: &str, check: Option<VerifiedSwitch<'_>>, device: Option<&str>,
) -> Result<(String, bool, Option<String>), String> {
    let model = check.as_ref().map_or_else(|| switch_model(state, provider), |c| c.model);
    if check.is_none() {
        let _switch = state.switch_locks[provider as usize].lock().await;
        save_current_login(&state.store, &state.account_locks, provider).await?;
    }
    let (target, profile) = sync_switch_target(&state.store, &state.http, &state.account_locks, target_id, provider, check.is_none()).await?;
    if trigger == "suggestion" { validate_suggestion(&target, model)?; }
    let _switch_guard = state.switch_locks[provider as usize].lock().await;
    let expected_from_id = check.as_ref().map(|c| c.from);
    let before = with_marks(state.store.snapshot_arc().await, check.as_ref().map_or(&[], |c| c.marks), Utc::now());
    let from = login_account_id(provider, &before.accounts)
        .and_then(|id| before.accounts.iter().find(|a| a.id == id));
    check_switch_source(expected_from_id, from.map(|a| a.id.as_str()))?;
    let automatic = if let Some(id) = expected_from_id {
        if !before.auto_failover_enabled(provider) || model != switch_model(state, provider) { return Err(FAILOVER_CANCELLED.into()); }
        Some(model_limit(&before, id, Utc::now(), model).ok_or(FAILOVER_CANCELLED)?)
    } else { None };
    if let Some(limit) = automatic && let Some(expected) = &check
        && expected.wait_for_idle && wait_for_turn(from.ok_or(FAILOVER_CANCELLED)?, limit.percent, Utc::now(),
            (provider == ProviderKind::Codex).then(providers::codex::read_local_auth_credentials).flatten().as_ref())
        && state.harness.running_login_turn(chat_api::map_provider(provider)) { return Err(FAILOVER_CANCELLED.into()); }
    if device.is_some_and(|id| state.remote.auth.device(id).is_none_or(|d| !d.allow_write)) { return Err(FAILOVER_CANCELLED.into()); }
    let mut res = install_login(&state.store, &state.account_locks, &target, profile.as_ref(), check.as_ref(), Some(state)).await
        .map(|note| (target.label.clone(), false, note));
    if res.as_ref().is_err_and(|e| e == FAILOVER_CANCELLED) { return res; }
    if automatic.is_some() && res.as_ref().is_err_and(|e| e == "login_changed") { return Err(FAILOVER_CANCELLED.into()); }
    let _policy = state.store.lock_failover_policy().await;
    let current = state.store.snapshot_arc().await;
    let now = Utc::now();
    let hold = res.is_ok() && automatic.is_none() && current.accounts.iter().find(|a| a.id == target_id)
        .is_some_and(|a| routing::switch_for_model(a, current.auto_failover.threshold_percent, now, model).limit.is_some_and(|m| m.percent > 0));
    let (outcome, reason) = match &res {
        Ok(_) => ("switched", trigger.to_owned()),
        Err(e) if e == "login_unverified" => ("failed", format!("{trigger}: login_unverified")),
        Err(_) => ("failed", format!("{trigger}: activation_failed")),
    };
    let record = AccountSwitchAuditRecord {
        timestamp: now, provider, from_account_id: from.map(|a| a.id.clone()), from_label: from.map(|a| a.label.clone()),
        to_account_id: Some(target_id.to_owned()), to_label: current.accounts.iter().find(|a| a.id == target_id).map(|a| a.label.clone()),
        outcome: outcome.into(), reason: Some(reason), verified: res.is_ok(),
    };
    let first = save_switch(state, &record, hold, automatic, model).await;
    drop(_policy);
    if res.is_ok() {
        state.failover_suggested.lock().await.remove(&provider);
        state.bots.notify_quota_updated();
        state.switch_checks[provider as usize].notify_one();
        notifier::retract_suggestions(provider);
    }
    drop(_switch_guard);
    if res.is_ok() && provider == ProviderKind::Codex && providers::codex::daemon_present() {
        let (restarted, note) = if automatic.is_some_and(|l| l.percent > 0) {
            (false, Some("restart_needed".to_owned()))
        } else {
            match providers::codex::restart_local_daemon().await { Ok(r) => (r, None), Err(e) => (false, Some(e)) }
        };
        if let Ok(r) = &mut res { r.1 = restarted; r.2 = note; }
    }
    if first && let Some(limit) = automatic {
        notify_automatic_switch(state, &record, limit, model, res.as_ref().ok().and_then(|r| r.2.as_deref())).await;
    }
    res
}

async fn save_switch(state: &AppState, record: &AccountSwitchAuditRecord, hold: bool, limit: Option<routing::SwitchLimit<'_>>, model: Option<&str>) -> bool {
    let key = limit.filter(|_| !record.verified).map(switch_report_key);
    let save = || state.store.record_login_switch(record.clone(), hold, key.clone(), model);
    match save().await {
        Ok(first) => first,
        Err(_) => save().await.unwrap_or_else(|_| { tracing::warn!("Could not save account switch"); false }),
    }
}

async fn reset_harness_provider_runtime(harness: &harness::HarnessManager, provider: ProviderKind) {
    let target = chat_api::map_provider(provider);
    harness.retire_provider_pipes(target).await;
    if provider != ProviderKind::Codex {
        let h = harness.clone();
        tokio::spawn(async move { let _ = h.probe_capabilities_fresh().await; });
    }
}

// A newer saved pair is safe to keep. A different login is not a backup of the outgoing one.
fn merge_live_credentials(account: &mut AccountRecord, live: AccountCredentials) -> bool {
    let previous = account.credentials.clone();
    let accepted = merge_tokens(account, live);
    if accepted && account.credentials != previous {
        account.last_error = None;
    }
    accepted
}

fn merge_tokens(account: &mut AccountRecord, live: AccountCredentials) -> bool {
    let Some(saved) = account.credentials.as_mut() else { account.credentials = Some(live); return true; };
    if account.provider == ProviderKind::Codex {
        return providers::codex::pull_active_local_creds(saved, live);
    }
    let keep_saved = match (live.expires_at, saved.expires_at) {
        (Some(local), Some(vault)) => local < vault,
        (None, Some(_)) => account.provider == ProviderKind::Antigravity,
        _ => false,
    };
    if keep_saved { return true; }
    if let Some(t) = live.access_token.filter(|s| !s.trim().is_empty()) { saved.access_token = Some(t); }
    if let Some(t) = live.refresh_token.filter(|s| !s.trim().is_empty()) { saved.refresh_token = Some(t); }
    if let Some(t) = live.id_token.filter(|s| !s.trim().is_empty()) { saved.id_token = Some(t); }
    if let Some(o) = live.external_account_id.filter(|s| !s.trim().is_empty()) { saved.external_account_id = Some(o); }
    saved.expires_at = live.expires_at.or(saved.expires_at);
    true
}

fn validate_switch_target(target: &AccountRecord, provider: ProviderKind) -> Result<(), String> {
    if target.provider != provider || !target.enabled || target.credentials.is_none() {
        return Err(format!("전환 가능한 {} 계정이 아닙니다", provider.display_name()));
    }
    Ok(())
}

fn local_account_id(accounts: &[AccountRecord], provider: ProviderKind, email: Option<&str>, external_id: Option<&str>) -> String {
    let base = match (provider, external_id, email) {
        (ProviderKind::Codex, Some(aid), _) => format!("codex-local-{aid}"),
        (_, _, Some(e)) => format!("{}-local-{}", provider.as_str(), e.to_ascii_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "-")),
        (ProviderKind::Antigravity, _, None) => "antigravity-keychain-default".into(),
        _ => format!("{}-local-default", provider.as_str()),
    };
    let mut id = base.clone();
    for n in 2.. { if accounts.iter().all(|a| a.id != id) { break; } id = format!("{base}-{n}"); }
    id
}

fn outgoing_local_account(accounts: &[AccountRecord], provider: ProviderKind, email: Option<&str>, live: AccountCredentials) -> AccountRecord {
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    let id = local_account_id(accounts, provider, email, live.external_account_id.as_deref());
    AccountRecord {
        id, provider, source: AccountSource::LocalAuto,
        label: email.map(str::to_owned).unwrap_or_else(|| format!("{} 로컬 계정", provider.display_name())),
        email: email.map(str::to_owned), plan: None, native_app_note: None, preferred_browser: None,
        task_tags: provider.default_task_tags(), billing: BillingInfo::default(),
        manual_banked_resets: vec![], api_banked_resets: vec![], windows: vec![],
        extra_credits_balance: None, profile_stats: None, last_synced_at: None, last_error: None,
        enabled: true, credentials: Some(live), claimed_perks: vec![],
    }
}

async fn preserve_outgoing_login(store: &Store, locks: &AccountLocks, provider: ProviderKind, email: Option<&str>, live: AccountCredentials, resolve_owner: impl Fn(&[AccountRecord]) -> Result<Option<String>, String>) -> Result<Option<String>, String> {
    let snap = store.snapshot_arc().await;
    let changed = String::from("login_changed");
    if let Some(id) = resolve_owner(&snap.accounts)? {
        let lock = locks.lock_for_account(&id).await;
        let _g = lock.lock().await;
        if resolve_owner(&store.snapshot_arc().await.accounts)?.as_ref() != Some(&id) { return Err(changed); }
        let accepted = store.update_account_if_changed(&id, |acc| {
            let accepted = merge_live_credentials(acc, live);
            (accepted, accepted)
        }).await?;
        if !accepted.ok_or(changed)? { return Err(CODEX_LOGIN_CONFLICT.into()); }
        return Ok(Some(id));
    }
    let account = outgoing_local_account(&snap.accounts, provider, email, live);
    let lock = locks.lock_for_account(&account.id).await;
    let _g = lock.lock().await;
    let cur = store.snapshot_arc().await;
    if cur.accounts.iter().any(|a| a.id == account.id) || resolve_owner(&cur.accounts)?.is_some() { return Err(changed); }
    let external_id = account.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
    if store.is_removed_login(provider, external_id, email).await { return Ok(None); }
    Ok(Some(store.upsert_account(account).await?.id))
}

/// The login the CLI uses now.
struct CurrentLogin {
    owner: Option<String>,
    creds: Option<(AccountCredentials, Option<String>)>,
    claude: providers::claude::ActiveLocalIdentity,
}

/// Saves the login in use to its own account. It may be newer than the saved copy, so this comes before
/// anything that renews or replaces it. Call it with the provider's switch lock held.
async fn save_current_login(store: &Store, locks: &AccountLocks, provider: ProviderKind) -> Result<CurrentLogin, String> {
    let snapshot = store.snapshot_arc().await;
    let mut login = CurrentLogin { owner: None, creds: None, claude: Default::default() };
    match provider {
        ProviderKind::Claude => {
            (login.claude, login.creds) = providers::claude::read_local_auth_snapshot_checked().await?;
            let active = &login.claude;
            login.owner = advisor::resolve_active_claude_account_id(&snapshot.accounts, active);
            if *active != providers::claude::read_active_local_full_identity() { return Err("login_changed".into()); }
            if let Some((live, email)) = login.creds.clone() {
                let observed = providers::claude::ActiveLocalIdentity {
                    org_uuid: live.external_account_id.clone().or_else(|| active.org_uuid.clone()),
                    email: email.or_else(|| active.email.clone()), account_uuid: active.account_uuid.clone(),
                };
                login.owner = preserve_outgoing_login(store, locks, provider, observed.email.as_deref(), live, |accounts| {
                    let owner = advisor::resolve_active_claude_account_id(accounts, &observed);
                    if login.owner.is_some() && owner != login.owner { return Err("로컬 Claude 자격 증명의 소유자를 확인할 수 없습니다".into()); }
                    Ok(owner)
                }).await?;
            }
        }
        ProviderKind::Antigravity => {
            login.creds = providers::antigravity::read_local_auth_credentials_checked().await?;
            let email = login.creds.as_ref().and_then(|(_, email)| email.as_deref());
            login.owner = advisor::resolve_active_antigravity_account_id(&snapshot.accounts, email);
            if let Some((live, email)) = login.creds.clone() {
                preserve_outgoing_login(store, locks, provider, email.as_deref(), live, |accounts| outgoing_antigravity_owner(accounts, email.as_deref())).await?;
            }
        }
        ProviderKind::Codex => {
            login.creds = providers::codex::read_local_auth_credentials().map(|c| (c, None));
            login.owner = login_account_id(provider, &snapshot.accounts);
            preserve_outgoing_codex_login(store, locks, login.creds.clone().map(|c| c.0)).await?;
        }
    }
    Ok(login)
}

async fn install_login(store: &Store, locks: &AccountLocks, target: &AccountRecord, profile: Option<&serde_json::Value>, check: Option<&VerifiedSwitch<'_>>, state: Option<&AppState>) -> Result<Option<String>, String> {
    let target_id = target.id.as_str();
    let login = save_current_login(store, locks, target.provider).await?;
    check_switch_source(check.map(|c| c.from), login.owner.as_deref())?;
    let lock = locks.lock_for_account(target_id).await;
    let target_guard = lock.lock().await;
    let source = lock_switch_source(locks, check).await;
    let current = store.account_by_id(target_id).await.ok_or(FAILOVER_CANCELLED)?;
    validate_switch_target(&current, target.provider)?;
    let policy = guard_failover_activation(store, &current, check).await?;
    let provider = target.provider;
    let (change, writing) = if let Some(state) = state {
        let gate = state.harness.begin_login_change(chat_api::map_provider(provider)).await;
        let lock = state.login_writes.read().await;
        if state.stopping.load(Ordering::Acquire) { return Err(FAILOVER_CANCELLED.into()); }
        (Some(gate), Some(lock))
    } else { (None, None) };
    let (note, previous_creds) = match provider {
        ProviderKind::Codex => { providers::codex::activate_checked(&current, login.creds.as_ref().map(|c| &c.0))?; (None, None) }
        ProviderKind::Antigravity => (providers::antigravity::activate_local_account(&current, login.creds.as_ref()).await?, None),
        ProviderKind::Claude => providers::claude::activate_local_account_with_previous(&current, profile, login.claude.clone()).await?,
    };
    drop(writing);
    drop(policy);
    drop(source);
    drop(target_guard);
    if let Some(state) = state { reset_harness_provider_runtime(&state.harness, provider).await; }
    if let Some(change) = change { change.done(); }
    // The write has committed. Keep the pair it replaced before anything else can fail.
    let save = match (login.owner.as_deref(), previous_creds) {
        (Some(id), Some(prev)) if id != target_id => {
            let lock = locks.lock_for_account(id).await;
            let _g = lock.lock().await;
            store.update_account(id, |acc| { merge_live_credentials(acc, prev); }).await
                .and_then(|saved| saved.map(|_| ()).ok_or_else(|| "Outgoing account no longer exists".into()))
        }
        (None, Some(prev)) if login.creds.is_none() => {
            preserve_outgoing_login(store, locks, provider, login.claude.email.as_deref(), prev, |_| Ok(None)).await.map(|_| ())
        }
        _ => Ok(()),
    };
    if let Some(state) = state {
        let saved = store.read_arc();
        if !refresh_login_identity(provider).await || !same_login(&saved.accounts, target, login_account_id(provider, &saved.accounts).as_deref()) {
            return Err("login_unverified".into());
        }
        if !same_login(&saved.accounts, target, login.owner.as_deref()) { state.harness.login_verified(chat_api::map_provider(provider)); }
    }
    Ok(if save.is_err() { Some("backup_failed".into()) } else { note })
}

fn outgoing_antigravity_owner(accounts: &[AccountRecord], email: Option<&str>) -> Result<Option<String>, String> {
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    let mut saved = accounts.iter().filter(|a| a.provider == ProviderKind::Antigravity && a.credentials.is_some() && a.email.as_deref().zip(email).is_some_and(|(a, b)| a.trim().eq_ignore_ascii_case(b)));
    if let Some(owner) = saved.next() {
        if saved.next().is_some() { return Err("기존 Antigravity 자격 증명의 소유자를 확인할 수 없습니다".into()); }
        return Ok(Some(owner.id.clone()));
    }
    Ok(advisor::resolve_active_antigravity_account_id(accounts, email))
}

fn validate_suggestion(a: &AccountRecord, model: Option<&str>) -> Result<(), String> {
    if a.last_error.as_deref().is_some_and(is_auth_error) || a.last_error.is_none()
        && [None, model].into_iter().any(|scope| routing::switch_for_model(a, 0, Utc::now(), scope).limit.is_some()) {
        return Err("suggestion_unavailable".into());
    }
    Ok(())
}

fn cached_spare(a: &AccountRecord, now: DateTime<Utc>) -> bool {
    let Some(error) = a.last_error.as_deref() else { return false };
    let transient = is_rate_limit_error(error) || ["timeout", "timed out", "network", "connect", "시간이 초과", "연결할 수 없"]
        .iter().any(|s| error.to_ascii_lowercase().contains(s));
    transient && !is_auth_error(error) && !has_expired_window(a, now)
        && a.last_synced_at.is_some_and(|t| (chrono::Duration::zero()..=chrono::Duration::minutes(30)).contains(&(now - t)))
}

fn spare_subscription_ended(billing: &BillingInfo, now: DateTime<Utc>) -> bool {
    let exact = if !billing.auto_renew && billing.renewal_source.as_deref() == Some("api") { billing.subscription_ends_at } else { None };
    exact.or_else(|| advisor::subscription_end_at(billing, now)).is_some_and(|end| end <= now)
}

fn validate_failover_target(target: &AccountRecord, provider: ProviderKind) -> Result<(), String> {
    validate_switch_target(target, provider)?;
    let Some(c) = &target.credentials else { return Err("no_backup".into()); };
    let now = Utc::now();
    if !(synced_within(target, now, overage_poll_interval(provider).as_secs() as i64) || cached_spare(target, now)) || providers::nonempty(c.access_token.as_deref()).is_none()
        || providers::codex::access_expiry(c).is_some_and(|t| t <= now.timestamp())
        || provider == ProviderKind::Codex && codex_ext_id(target).is_none()
        || provider == ProviderKind::Antigravity && providers::nonempty(target.email.as_deref()).is_none() {
        return Err("no_backup".into());
    }
    Ok(())
}

fn can_skip_slow_refresh(target: &AccountRecord, now: DateTime<Utc>) -> bool {
    target.credentials.as_ref().is_some_and(|c| providers::nonempty(c.access_token.as_deref()).is_some()
        && providers::codex::access_expiry(c).is_some_and(|t| t > now.timestamp() + 600))
}

async fn refresh_switch_target(target: &mut AccountRecord, deadline: tokio::time::Instant, mut sync: impl for<'a> FnMut(&'a mut AccountRecord, bool) -> bots::BoxFuture<'a, ()>) {
    if can_skip_slow_refresh(target, Utc::now()) {
        if tokio::time::timeout_at(deadline, sync(target, false)).await.is_err() {
            providers::remember_usage_error(target, "timeout".into());
            return;
        }
        if !target.last_error.as_deref().is_some_and(|e| e.contains("401")) { return; }
    }
    sync(target, true).await;
}

async fn sync_switch_target(store: &Store, http: &Client, locks: &AccountLocks, id: &str, provider: ProviderKind, manual: bool) -> Result<(AccountRecord, Option<serde_json::Value>), String> {
    let lock = locks.lock_for_account(id).await;
    let _target = lock.lock().await;
    let missing = match provider {
        ProviderKind::Claude => CLAUDE_ACCOUNT_NOT_FOUND,
        ProviderKind::Antigravity => ANTIGRAVITY_ACCOUNT_NOT_FOUND,
        ProviderKind::Codex => CODEX_ACCOUNT_NOT_FOUND,
    };
    let mut target = store.account_by_id(id).await.ok_or(missing)?;
    validate_switch_target(&target, provider)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    if manual {
        let previous = target.credentials.clone();
        let client = http.clone();
        refresh_switch_target(&mut target, deadline, move |account, rotate| {
            let client = client.clone();
            Box::pin(async move { providers::sync_usage(&client, account, providers::SyncMode::Manual, rotate).await; })
        }).await;
        let merged = store.merge_sync_result_guarded(&target, previous.as_ref(), true).await?.ok_or(missing)?;
        validate_switch_target(&merged, provider)?;
        if merged.credentials != target.credentials { return Err("login_changed".into()); }
        if merged.last_error.as_deref().is_some_and(is_auth_error) { return Err("login_rejected".into()); }
        target = merged;
    }
    let profile = if provider == ProviderKind::Claude && target.last_error.is_none() {
        tokio::time::timeout_at(deadline, providers::claude::fetch_profile_for_account(http, &target)).await.ok().flatten()
    } else { None };
    Ok((target, profile))
}

async fn preserve_outgoing_codex_login(store: &Store, locks: &AccountLocks, live: Option<AccountCredentials>) -> Result<(), String> {
    let Some(live) = live else { return Ok(()) };
    let Some(aid) = providers::nonempty(live.external_account_id.as_deref()).map(str::to_owned) else { return Ok(()) };
    let email = providers::codex::id_token_email(live.id_token.as_deref());
    preserve_outgoing_login(store, locks, ProviderKind::Codex, email.as_deref(), live, |accounts| {
        let owner = advisor::resolve_active_codex_account_id(accounts, &aid, email.as_deref());
        if owner.is_none() && accounts.iter().any(|a| a.provider == ProviderKind::Codex && codex_ext_id(a) == Some(&aid)) {
            return Err(CODEX_LOGIN_CONFLICT.into());
        }
        Ok(owner)
    }).await?;
    Ok(())
}

fn same_login(accounts: &[AccountRecord], a: &AccountRecord, id: Option<&str>) -> bool {
    let Some(id) = id else { return false };
    if a.id == id { return true; }
    let Some(b) = accounts.iter().find(|b| b.id == id && b.provider == a.provider) else { return false };
    let same_email = a.email.as_deref().zip(b.email.as_deref()).is_some_and(|(x, y)| !x.is_empty() && x.eq_ignore_ascii_case(y));
    match a.provider {
        ProviderKind::Codex => codex_ext_id(a).is_some() && codex_ext_id(a) == codex_ext_id(b)
            && (same_email || a.email.is_none() || b.email.is_none()),
        ProviderKind::Claude => same_email && !(a.id.starts_with("claude-oauth-") && b.id.starts_with("claude-oauth-"))
            && codex_ext_id(a) == codex_ext_id(b),
        ProviderKind::Antigravity => same_email,
    }
}

fn should_hold_manual_switch(a: &AccountRecord, threshold: u8, now: DateTime<Utc>) -> bool {
    routing::switch_for_model(a, threshold, now, None).limit.is_some_and(|m| m.percent > 0)
}

fn switch_model(state: &AppState, provider: ProviderKind) -> Option<&'static str> {
    switch_scope(provider, &state.harness.login_model(chat_api::map_provider(provider))?)
}

fn model_limit<'a>(store: &'a PersistedStore, id: &str, now: DateTime<Utc>, model: Option<&str>) -> Option<routing::SwitchLimit<'a>> {
    account_switch_limit(store, store.accounts.iter().find(|a| a.id == id)?, now, model)
}

fn account_switch_limit<'a>(store: &PersistedStore, a: &'a AccountRecord, now: DateTime<Utc>, model: Option<&str>) -> Option<routing::SwitchLimit<'a>> {
    if !a.enabled || a.credentials.is_none() && !(a.provider == ProviderKind::Antigravity && a.source == AccountSource::LocalAuto) { return None; }
    let threshold = if !store.auto_failover_enabled(a.provider) {
        DEFAULT_SWITCH_THRESHOLD
    } else if same_login(&store.accounts, a, store.manual_switch_holds.get(&a.provider).map(String::as_str)) {
        0
    } else {
        store.auto_failover.threshold_percent
    };
    routing::switch_for_model(a, threshold, now, model).limit
}

fn has_failover_candidate(store: &PersistedStore, now: DateTime<Utc>) -> bool {
    store.notifications.enabled && store.accounts.iter().any(|a| account_switch_limit(store, a, now, None).is_some()
        && store.accounts.iter().any(|b| b.id != a.id && b.provider == a.provider && b.enabled && b.credentials.is_some()))
}

fn switch_window_key(w: &QuotaWindow) -> &str {
    if w.id.starts_with("agy-m-") { &w.label }
    else if w.id.starts_with("agy-") { w.id.splitn(4, '-').nth(3).unwrap_or(&w.id) }
    else { &w.id }
}

fn switch_report_key(limit: routing::SwitchLimit<'_>) -> (String, i64) {
    (switch_window_key(limit.window).to_owned(), limit.window.resets_at.map_or(0, |t| t.timestamp()))
}

async fn release_recovered_switch_holds(store: &Store, provider: ProviderKind) {
    let initial = store.read_arc();
    if !initial.manual_switch_holds.contains_key(&provider) && initial.switch_reports.is_empty() { return; }
    let _policy = store.lock_failover_policy().await;
    let s = store.snapshot_arc().await;
    let now = Utc::now();
    let recovered: Vec<_> = s.accounts.iter().filter(|a| a.provider == provider && a.last_error.is_none()
        && s.switch_reports.get(&a.id).is_some_and(|keys| keys.iter().all(|(key, &reset)| reset == 0 &&
            a.windows.iter().any(|w| key.trim_start_matches("sent:").split_once(':').is_some_and(|(_, id)| id == switch_window_key(w))
                && w.remaining_percent.is_some_and(|r| routing::displayed_percent(r) > 10)))))
        .map(|a| a.id.clone()).collect();
    if !recovered.is_empty() { let _ = store.clear_switch_reports(&recovered).await; }
    let Some(id) = s.manual_switch_holds.get(&provider) else { return };
    let Some(a) = s.accounts.iter().filter(|a| same_login(&s.accounts, a, Some(id)) && a.last_error.is_none()).max_by_key(|a| a.last_synced_at) else { return };
    let q = routing::switch_for_model(a, s.auto_failover.threshold_percent, now, s.held_models.get(&provider).map(String::as_str));
    if (q.remaining.is_some() && q.limit.is_none() || q.lowest.is_some_and(|m| m.percent == 0))
        && let Err(e) = store.clear_switch_hold(provider, id).await {
        tracing::warn!("Could not clear manual account choice: {e}");
    }
}

fn parse_switch_account_action(action: &str) -> Option<(Option<ProviderKind>, &str)> {
    let rest = action.strip_prefix("switch_account:")?;
    if let Some((prov_str, id)) = rest.split_once(':') {
        let id = id.trim();
        if id.is_empty() { return None; }
        let prov = match prov_str {
            "codex" => Some(ProviderKind::Codex),
            "claude" => Some(ProviderKind::Claude),
            "antigravity" => Some(ProviderKind::Antigravity),
            _ => None,
        };
        Some((prov, id))
    } else {
        let id = rest.trim();
        (!id.is_empty()).then_some((None, id))
    }
}

async fn telegram_notification_keyboard(state: &AppState, action: &str, allow_remote: bool) -> Option<serde_json::Value> {
    if !allow_remote { return None; }
    if let Some(kb) = bots_client::telegram_needs_you_notification_keyboard(&state.http, action, allow_remote).await {
        return Some(kb);
    }
    let (prov_opt, target_id) = parse_switch_account_action(action)?;
    let target = state.store.account_by_id(target_id).await?;
    if !target.enabled || target.credentials.is_none() || prov_opt.is_some_and(|p| target.provider != p) {
        return None;
    }
    let cb = if target.id.len() <= 57 { format!("cb:sug:{}", target.id) }
        else { format!("cb:sugp:{}", &target.id[..target.id.floor_char_boundary(56)]) };
    let lang = state.language();
    let label = switch_label(&target.label, state.store.read_arc().accounts.iter().filter(|a| a.id != target.id && a.provider == target.provider).map(|a| a.label.as_str()));
    let switch = if lang == "ko" { format!("⚡ {label} 계정으로 바로 전환") } else { format!("⚡ Switch to {label} now") };
    Some(serde_json::json!({
        "inline_keyboard": [
            [{ "text": switch, "callback_data": cb }],
            [{ "text": tr(lang, "📋 Choose another account (/switch)", "📋 다른 계정 선택 (/switch)"), "callback_data": "cb:switch_menu" }]
        ]
    }))
}

#[derive(Clone, Copy)]
struct BackupRule {
    model: Option<&'static str>,
    pool_threshold: u8,
    minimum: u8,
}

impl BackupRule {
    fn new(pool_threshold: u8, active_percent: u8) -> Self {
        let minimum = if active_percent == 0 { 0 } else { 2 * pool_threshold };
        Self { pool_threshold, minimum, model: None }
    }

    fn eligible(self, provider: ProviderKind, remaining: Option<f64>, protected: &[ProtectedCapacityPolicy], now: DateTime<Utc>) -> bool {
        let reserve = advisor::active_policy(protected, provider, now).map_or(0.0, |p| p.protected_pct);
        remaining.is_some_and(|r| r - reserve > 5.0 && r - reserve >= f64::from(self.minimum))
    }
}

// The provider switch lock already excludes a simultaneous reverse switch.
async fn lock_switch_source(locks: &AccountLocks, check: Option<&VerifiedSwitch<'_>>) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let check = check?;
    Some(locks.lock_for_account(check.from).await.lock_owned().await)
}

fn unchanged_limit<'a>(current: &'a PersistedStore, prior: Option<&PersistedStore>, id: &str, model: Option<&str>, now: DateTime<Utc>) -> Option<routing::SwitchLimit<'a>> {
    let limit = model_limit(current, id, now, model)?;
    if let Some(prior) = prior {
        let old = model_limit(prior, id, now, model)?;
        if prior.auto_failover != current.auto_failover || prior.protected_capacity != current.protected_capacity ||
            old.percent != limit.percent || old.window.id != limit.window.id { return None; }
    }
    Some(limit)
}

async fn guard_failover_activation<'a>(
    store: &'a Store, target: &AccountRecord, check: Option<&VerifiedSwitch<'_>>,
) -> Result<Option<tokio::sync::MutexGuard<'a, ()>>, String> {
    let Some(check) = check else { return Ok(None); };
    let from_id = check.from;
    if check.target.id != target.id || check.target.credentials != target.credentials || check.target.email != target.email {
        return Err(FAILOVER_CANCELLED.into());
    }
    let guard = store.lock_failover_policy().await;
    let now = Utc::now();
    let current = with_marks(store.snapshot_arc().await, check.marks, now);
    if !current.auto_failover_enabled(target.provider)
        || target.provider == ProviderKind::Antigravity && advisor::resolve_active_antigravity_account_id(&current.accounts, target.email.as_deref()).as_deref() != Some(&target.id)
    { return Err(FAILOVER_CANCELLED.into()); }
    let limit = unchanged_limit(&current, check.policy, from_id, check.model, now).ok_or(FAILOVER_CANCELLED)?;
    let rule = BackupRule::new(current.auto_failover.threshold_percent, limit.percent);
    if !current.accounts.iter().any(|a| {
        a.id == target.id && a.provider == target.provider && a.enabled && a.email == target.email && a.credentials == target.credentials &&
            !spare_subscription_ended(&a.billing, now) &&
            validate_failover_target(a, target.provider).is_ok() &&
            rule.eligible(a.provider, routing::spare_remaining(a.provider, &a.windows, Some(a.session_5h_mode()), check.model, now), &current.protected_capacity, now)
    }) { return Err(FAILOVER_CANCELLED.into()); }
    Ok(Some(guard))
}

fn select_failover_backup<'a>(
    rule: BackupRule, accounts: &'a [PublicAccount], cur: &PublicAccount,
    protected: &[ProtectedCapacityPolicy], now: DateTime<Utc>,
) -> Option<&'a PublicAccount> {
    let remaining = |a: &PublicAccount| routing::spare_remaining(a.provider, &a.windows, a.session_5h_mode, rule.model, now);
    accounts.iter().filter(|a| {
        distinct_spare(a, cur, now) && rule.eligible(a.provider, remaining(a), protected, now)
    }).min_by(|a, b| b.burn_score.total_cmp(&a.burn_score))
}

fn distinct_spare(a: &PublicAccount, cur: &PublicAccount, now: DateTime<Utc>) -> bool {
    if !a.enabled || a.provider != cur.provider || a.id == cur.id || !a.has_credentials || a.is_active_local
        || spare_subscription_ended(&a.billing, now)
        || a.last_error.as_deref().is_some_and(is_auth_error) { return false; }
    let same_email = a.email.as_deref().zip(cur.email.as_deref())
        .is_some_and(|(x,y)| !x.trim().is_empty() && x.trim().eq_ignore_ascii_case(y.trim()));
    match a.provider {
        ProviderKind::Codex => a.external_account_id.as_deref().is_some_and(|id| Some(id) != cur.external_account_id.as_deref()),
        ProviderKind::Antigravity => !same_email,
        ProviderKind::Claude => {
            let uuid = a.id.strip_prefix("claude-oauth-").zip(cur.id.strip_prefix("claude-oauth-"));
            uuid.map_or_else(|| a.external_account_id != cur.external_account_id || !same_email, |(x,y)| !x.eq_ignore_ascii_case(y))
        }
    }
}

async fn checked_failover_backup<F: Future<Output = Option<AccountRecord>> + Send>(
    store: &PersistedStore, cur: &PublicAccount, now: DateTime<Utc>, rule: BackupRule, news: &NewsSnapshot, mut sync: impl FnMut(String) -> F,
) -> Option<AccountRecord> {
    let mut snapshot = store.clone();
    let mut checked = HashSet::new();
    let mut fallback = None;
    if cur.provider == ProviderKind::Antigravity {
        for a in snapshot.accounts.iter_mut().filter(|a| a.provider == cur.provider && a.enabled) {
            if outgoing_antigravity_owner(&store.accounts, a.email.as_deref()).is_err() { a.enabled = false; }
        }
    }
    // Do not go back to the login we just left until its limiting window recovers.
    if let Some(last) = store.switch_audit.iter().rev().find(|r| r.provider == cur.provider && r.outcome == "switched")
        && last.reason.as_deref() == Some("auto_failover") && last.to_account_id.as_ref() == Some(&cur.id)
        && let Some(a) = snapshot.accounts.iter_mut().find(|a| Some(&a.id) == last.from_account_id.as_ref())
        && routing::switch_for_model(a, rule.pool_threshold, now, rule.model).limit.is_some() {
        a.enabled = false;
    }
    loop {
        let dash = advisor::build_dashboard_at(&snapshot, news.clone(), "en", now);
        let Some(b) = select_failover_backup(rule, &dash.accounts, cur, &dash.protected_capacity, now).or_else(|| {
            dash.accounts.iter().find(|a| !checked.contains(&a.id) && distinct_spare(a, cur, now)
                && a.last_synced_at.is_none_or(|t| (now - t).to_std().is_ok_and(|d| d >= overage_poll_interval(a.provider))))
        }) else { return fallback };
        let row = snapshot.accounts.iter_mut().find(|a| a.id == b.id)?;
        if !checked.insert(b.id.clone()) { return Some(row.clone()); }
        let Some(fresh) = sync(b.id.clone()).await.filter(|s| s.id == b.id && validate_failover_target(s, cur.provider).is_ok()) else {
            row.enabled = false;
            continue;
        };
        if fresh.last_error.is_some() {
            if rule.eligible(fresh.provider, routing::spare_remaining(fresh.provider, &fresh.windows, Some(fresh.session_5h_mode()), rule.model, now), &snapshot.protected_capacity, now) {
                fallback.get_or_insert(fresh);
            }
            row.enabled = false;
        } else { *row = fresh; }
    }
}

fn suggestion_current(s: &PersistedStore, provider: ProviderKind, id: &str, model: Option<&str>) -> bool {
    s.notifications.enabled && !s.auto_failover_enabled(provider)
        && model_limit(s, id, Utc::now(), model).is_some()
        && login_account_id(provider, &s.accounts).as_deref() == Some(id)
}

fn short_label(label: &str) -> &str {
    if label.contains('/') { label } else { label.split_once('@').map_or(label, |(name, _)| name) }
}

fn switch_label<'a>(label: &str, mut others: impl Iterator<Item = &'a str>) -> String {
    let name = short_label(label);
    let text = if others.any(|s| short_label(s).eq_ignore_ascii_case(name)) { label } else { name };
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(48).collect()
}

fn switch_body(from: &str, pct: &str, to: Option<&str>, left: Option<f64>, advice: Option<&str>) -> String {
    let mut body = format!("{} ({pct})", switch_label(from, to.into_iter()));
    if let Some(to) = to {
        body.push_str(&format!(" → {}", switch_label(to, std::iter::once(from))));
        if let Some(r) = left { body.push_str(&format!(" ({}%)", routing::displayed_percent(r))); }
    }
    if let Some(note) = advice { body.push('\n'); body.push_str(note); }
    body
}

async fn notify_automatic_switch(state: &AppState, record: &AccountSwitchAuditRecord, limit: routing::SwitchLimit<'_>, model: Option<&str>, note: Option<&str>) {
    let _notifications = state.notification_settings_lock.lock().await;
    let current = state.store.read_arc();
    if !current.notifications.enabled { return; }
    let provider = record.provider;
    let lang = state.language();
    let percent = limit.display();
    let outcome = match record.outcome.as_str() {
        "switched" => tr(lang, "Account switched", "계정 전환 완료"),
        "failed" => tr(lang, "Couldn’t switch accounts", "계정 전환 실패"),
        _ => tr(lang, "No other account has enough quota left", "한도가 충분히 남은 다른 계정이 없어요"),
    };
    let title = format!("{} · {} · {percent} · {outcome}", provider.display_name(), tr(lang, "Automatic account switching", "계정 자동 전환"));
    let left = record.to_account_id.as_ref().filter(|_| record.verified)
        .and_then(|id| current.accounts.iter().find(|a| &a.id == id))
        .and_then(|a| routing::spare_remaining(provider, &a.windows, Some(a.session_5h_mode()), model, Utc::now()));
    let advice = note.map(|s| switch_note(s, lang));
    let body = switch_body(record.from_label.as_deref().unwrap_or_default(), &percent, record.to_label.as_deref(), left, advice);
    let phone = advice.map_or_else(|| outcome.to_owned(), |s| format!("{outcome}\n{s}"));
    notifier::enqueue_switch(&title, &body, "open_account_switching");
    state.harness.mobile_alerts().publish(chat_protocol::MobileAlertCategory::QuotaReset, Some(chat_api::map_provider(provider)),
        &format!("{} · {percent}", provider.display_name()), &phone, chat_protocol::MobileAlertTarget::Quotas);
}

async fn report_no_backup(state: &AppState, prior: &PersistedStore, cur: &PublicAccount, model: Option<&str>, marks: &[LimitMark], failed: bool) {
    let provider = cur.provider;
    let _switch = state.switch_locks[provider as usize].lock().await;
    if !refresh_login_identity(provider).await && !failed { return; }
    let _policy = state.store.lock_failover_policy().await;
    let now = Utc::now();
    let current = with_marks(state.store.snapshot_arc().await, marks, now);
    if !current.auto_failover_enabled(provider) || model != switch_model(state, provider)
        || login_account_id(provider, &current.accounts).as_deref() != Some(&cur.id) { return; }
    let Some(limit) = unchanged_limit(&current, Some(prior), &cur.id, model, now) else { return };
    let record = AccountSwitchAuditRecord {
        timestamp: now, provider, from_account_id: Some(cur.id.clone()), from_label: Some(cur.label.clone()),
        to_account_id: None, to_label: None, outcome: if failed { "failed" } else { "skipped" }.into(),
        reason: Some(if failed { "auto_failover: verification_failed" } else { "auto_failover: no_backup" }.into()), verified: false,
    };
    if save_switch(state, &record, false, Some(limit), model).await {
        notify_automatic_switch(state, &record, limit, model, None).await;
    }
}

const TURN_CHECK: Duration = Duration::from_secs(10);
const SWITCH_PAUSE: Duration = Duration::from_secs(300);
const SWITCH_PROVIDERS: [ProviderKind; 3] = [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity];

fn remaining_pause(store: &PersistedStore, provider: ProviderKind, now: DateTime<Utc>, pct: Option<u8>) -> Duration {
    if pct == Some(0) { return Duration::ZERO; }
    store.switch_audit.iter().rev().find(|r| r.provider == provider && r.verified && r.outcome == "switched"
        && r.reason.as_deref() == Some("auto_failover"))
        .map_or(Duration::ZERO, |r| SWITCH_PAUSE.saturating_sub((now - r.timestamp).to_std().unwrap_or_default()))
}

fn wait_for_turn(source: &AccountRecord, pct: u8, now: DateTime<Utc>, live: Option<&AccountCredentials>) -> bool {
    pct != 0 && (source.provider != ProviderKind::Codex || live.or(source.credentials.as_ref())
        .and_then(providers::codex::access_expiry).is_some_and(|expiry| expiry <= now.timestamp() + 3600))
}

#[derive(Default)]
struct SwitchWorker {
    enabled: bool,
    waiting: Option<(String, Instant, DateTime<Utc>)>,
    pause: Option<Instant>,
}

fn start_switch_workers(state: &Arc<AppState>) {
    for provider in SWITCH_PROVIDERS {
        let state = Arc::clone(state);
        tokio::spawn(async move {
            let notify = &state.switch_checks[provider as usize];
            let mut worker = SwitchWorker::default();
            let pause = remaining_pause(&state.store.read_arc(), provider, Utc::now(), None);
            if !pause.is_zero() { worker.pause = Some(Instant::now() + pause); }
            notify.notified().await;
            loop {
                if let Some(wait) = check_provider_switch(&state, provider, &mut worker).await {
                    tokio::select! {
                        _ = tokio::time::sleep(wait.min(Duration::from_secs(30))) => {},
                        _ = state.harness.login_turn_ended(chat_api::map_provider(provider)), if wait == TURN_CHECK && worker.pause.is_none() && worker.waiting.is_some() => {},
                        _ = notify.notified() => {},
                    }
                } else {
                    notify.notified().await;
                }
            }
        });
    }
}

fn run_auto_failover(checks: &[tokio::sync::Notify; 3]) {
    for check in checks { check.notify_one(); }
}

impl SwitchWorker {
    fn observe(&mut self, id: &str, percent: Option<u8>, now: DateTime<Utc>) {
        if percent.is_none() { self.waiting = None; }
        else if self.waiting.as_ref().is_none_or(|w| w.0 != id) { self.waiting = Some((id.into(), Instant::now(), now)); }
    }

    fn can_wait(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.waiting.as_ref().is_none_or(|(account, start, wall)|
            account != id || start.elapsed() < Duration::from_secs(600) && now - *wall < chrono::Duration::minutes(10))
    }
}

async fn check_provider_switch(state: &Arc<AppState>, provider: ProviderKind, worker: &mut SwitchWorker) -> Option<Duration> {
    let (saved, now) = (state.store.read_arc(), Utc::now());
    let marks = {
        let mut marks = state.limit_marks.lock().unwrap_or_else(|e| e.into_inner());
        marks.retain(|m| m.until > now && !saved.accounts.iter()
            .any(|a| a.provider == m.provider && same_login(&saved.accounts, a, Some(&m.id)) && m.cleared_by(a, now)));
        marks.clone()
    };
    let mut s = with_marks(saved, &marks, now);
    let auto = s.auto_failover_enabled(provider);
    let enabled_now = auto && !worker.enabled;
    worker.enabled = auto;
    if enabled_now || !s.notifications.enabled {
        state.failover_suggested.lock().await.remove(&provider);
        notifier::retract_suggestions(provider);
        if !s.notifications.enabled { notifier::retract_pending_notifications("open_account_switching"); }
    }
    if !auto { worker.waiting = None; }
    if !auto && !s.notifications.enabled || state.stopping.load(Ordering::Acquire) { return None; }
    let model = switch_model(state, provider);
    let id = login_account_id(provider, &s.accounts)?;
    let now = Utc::now();
    let source = s.accounts.iter().find(|a| a.id == id && a.enabled)?;
    let limit = model_limit(&s, &id, now, model);
    let pct = limit.map(|l| l.percent);
    let told = limit.is_some_and(|l| l.window.id.starts_with("cli-"));
    if auto { worker.observe(&id, pct, now); }
    let expired = auto && worker.pause.is_some();
    if auto && let Some(deadline) = worker.pause {
        let wait = remaining_pause(&s, provider, now, pct).min(deadline.saturating_duration_since(Instant::now()));
        if !wait.is_zero() { return Some(wait); }
        if pct != Some(0) { worker.pause = None; }
    }
    if !enabled_now && !expired && pct.is_none() {
        state.failover_suggested.lock().await.remove(&provider);
        return None;
    }
    if auto && let Some(pct) = pct && pct > 0 && worker.can_wait(&id, now)
        && state.harness.running_login_turn(chat_api::map_provider(provider))
        && wait_for_turn(source, pct, now, (provider == ProviderKind::Codex).then(providers::codex::read_local_auth_credentials).flatten().as_ref()) {
        return Some(TURN_CHECK);
    }
    let spare = s.accounts.iter().any(|a| a.id != id && a.provider == provider && a.enabled && a.credentials.is_some()
        && !a.last_error.as_deref().is_some_and(is_auth_error)
        && (routing::spare_remaining(provider, &a.windows, Some(a.session_5h_mode()), model, now).is_some_and(|r| r > 5.)
            || a.last_synced_at.is_none() || has_expired_window(a, now)));
    if auto && spare && !told && !is_fresh_for_auto_sync(source, now) {
        let _ = sync_account_request(state, &id, providers::SyncMode::Auto, true, true).await;
        s = with_marks(state.store.read_arc(), &marks, Utc::now());
    }
    let now = Utc::now();
    let Some(limit) = model_limit(&s, &id, now, model) else { worker.waiting = None; return None };
    if auto { worker.observe(&id, Some(limit.percent), now); }
    let news = state.news.read().await.clone();
    let dash = advisor::build_dashboard_at(&s, news.clone(), "en", now);
    let cur = dash.accounts.iter().find(|a| a.id == id)?;
    let mut rule = BackupRule::new(if auto { s.auto_failover.threshold_percent } else { DEFAULT_SWITCH_THRESHOLD }, limit.percent);
    rule.model = model;
    if !auto {
        let backup = select_failover_backup(rule, &dash.accounts, cur, &dash.protected_capacity, now)?;
        let (window, reset) = switch_report_key(limit);
        let key = format!("{}|{window}", cur.id);
        let _switch = state.switch_locks[provider as usize].lock().await;
        let _notifications = state.notification_settings_lock.lock().await;
        let mut reported = state.failover_suggested.lock().await;
        if let Some(Suggestion {key: old, reset: deadline, ..}) = reported.get_mut(&provider) && *old == key
            && (*deadline == 0 || *deadline == reset || *deadline > now.timestamp()) {
            if *deadline == 0 { *deadline = reset; }
            return None;
        }
        let current = state.store.read_arc();
        if !suggestion_current(&current, provider, &id, model) { return None; }
        reported.insert(provider, Suggestion { key, reset, target: backup.id.clone() });
        let title = tr(state.language(), "Suggested account switch", "계정 전환 제안");
        let rem = routing::spare_remaining(provider, &backup.windows, backup.session_5h_mode, model, now)?;
        notifier::enqueue_switch(&format!("⚡ {} · {title}", provider.display_name()),
            &switch_body(&cur.label, &limit.display(), Some(&backup.label), Some(rem), None),
            &format!("switch_account:{}:{}", provider.as_str(), backup.id));
        return None;
    }
    let failed: Vec<_> = s.switch_audit.iter().filter(|e| e.provider == provider && e.outcome == "failed"
        && e.from_account_id.as_ref() == Some(&id) && e.reason.as_deref().is_some_and(|r| r.starts_with("auto_failover:"))
        && (chrono::Duration::zero()..chrono::Duration::minutes(2)).contains(&(now - e.timestamp)))
        .map(|e| e.to_account_id.as_deref()).collect();
    let verification_failed = std::sync::atomic::AtomicBool::new(false);
    let backup = checked_failover_backup(&s, cur, now, rule, &news, |id| {
        let (failure, marks) = (&verification_failed, &marks);
        let skip = failed.contains(&Some(id.as_str()));
        async move {
            if skip || !state.store.read_arc().auto_failover_enabled(provider) { return None; }
            let result = sync_account_request(state, &id, providers::SyncMode::Reset, false, true).await;
            if result.as_ref().is_none_or(|r| r.last_error.is_some()) { failure.store(true, Ordering::Relaxed); }
            let mut spare = result?;
            spare.windows.extend(marked_windows(&state.store.read_arc(), &spare, marks, Utc::now()));
            Some(spare)
        }
    }).await;
    let Some(backup) = backup else {
        if !failed.is_empty() { return Some(Duration::from_secs(60)); }
        report_no_backup(state, &s, cur, model, &marks, verification_failed.into_inner()).await;
        return None;
    };
    let wait_for_idle = worker.can_wait(&id, Utc::now());
    let check = VerifiedSwitch { from: &cur.id, target: &backup, model, policy: Some(&s), marks: &marks, wait_for_idle };
    match switch_active_account_from(state, provider, &backup.id, "auto_failover", Some(check), None).await {
        Err(e) if e == FAILOVER_CANCELLED => Some(Duration::from_secs(5)),
        Err(_) => {
            tracing::warn!("{} automatic account switching failed", provider.display_name());
            Some(Duration::from_secs(120))
        }
        Ok(_) => {
            worker.waiting = None;
            worker.pause = Some(Instant::now() + SWITCH_PAUSE);
            Some(SWITCH_PAUSE)
        }
    }
}

// ---- Session Completion Watcher ----

async fn run_session_done_watcher(state: Arc<AppState>) {
    type TrackedSessionState = (sessions::SessionSummary, u16, u8, Option<DateTime<Utc>>);
    tokio::time::sleep(Duration::from_secs(12)).await;
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tracked: HashMap<String, TrackedSessionState> = HashMap::new();
    let mut last_notified: HashMap<String, (DateTime<Utc>, DateTime<Utc>)> = HashMap::new();
    let (mut pending_batch, mut pending_deadline, mut initialized) = (Vec::<(String, sessions::SessionSummary)>::new(), None::<Instant>, false);

    loop {
        ticker.tick().await;
        if !state.store.session_done_enabled() {
            tracked.clear(); pending_batch.clear(); pending_deadline = None; initialized = false;
            continue;
        }
        let now = Utc::now();
        if last_notified.len() > 128 { last_notified.retain(|_, (ts, _)| (now - *ts).num_minutes() < 120); }
        let Ok(list) = tokio::task::spawn_blocking(|| sessions::list_unified_sessions(40)).await else { continue };
        let (mut all_present, mut now_active) = (HashMap::new(), HashMap::new());
        for s in list {
            let key = format!("{:?}:{}", s.provider, s.id);
            if s.status == "active" && !s.is_background_worker {
                // The chat sends its own completion, even if it closes before the next poll.
                if state.harness.running_native_session(chat_api::map_provider(s.provider), &s.id, s.resume_id.as_deref()) {
                    tracked.remove(&key);
                    pending_batch.retain(|(k, _)| k != &key);
                    continue;
                }
                now_active.insert(key.clone(), s.clone());
            }
            all_present.insert(key, s);
        }
        if !initialized {
            for (k, s) in now_active { tracked.insert(k, (s, 1, 0, None)); }
            initialized = true;
            continue;
        }
        for (k, s) in &now_active {
            pending_batch.retain(|(pk, _)| pk != k);
            tracked.entry(k.clone())
                .and_modify(|(prev, ticks, misses, missing)| { *prev = s.clone(); *ticks = ticks.saturating_add(1); *misses = 0; *missing = None; })
                .or_insert_with(|| (s.clone(), 1, 0, None));
        }

        let mut remove_keys = Vec::new();
        for (k, (summary, active_ticks, misses, missing_since)) in tracked.iter_mut() {
            if now_active.contains_key(k) { *misses = 0; *missing_since = None; continue; }
            match all_present.get(k) {
                Some(p) if p.is_background_worker => remove_keys.push(k.clone()),
                Some(p) => {
                    *summary = p.clone(); *missing_since = None; *misses = misses.saturating_add(1);
                    if *misses < 4 { continue; }
                    remove_keys.push(k.clone());
                    if !p.turn_completed { continue; }
                    let dup = last_notified.get(k).is_some_and(|(sa, su)| *su == summary.updated_at || (now - *sa).num_seconds() < 600);
                    if *active_ticks >= 4 && !dup && !pending_batch.iter().any(|(pk, _)| pk == k) {
                        let provider = chat_api::map_provider(summary.provider);
                        if state.harness.snoozed_native_session(provider, &summary.id, summary.resume_id.as_deref()) { continue; }
                        if !state.harness.has_native_session(provider, &summary.id, summary.resume_id.as_deref()) {
                            state.harness.mobile_alerts().publish(chat_protocol::MobileAlertCategory::SessionDone, Some(provider), "작업 완료", "데스크톱 세션의 응답이 완료되었습니다.", chat_protocol::MobileAlertTarget::Inbox);
                        }
                        if pending_batch.is_empty() { pending_deadline = Some(Instant::now() + Duration::from_secs(30)); }
                        pending_batch.push((k.clone(), summary.clone()));
                    }
                }
                None => if (now - *missing_since.get_or_insert(now)).num_minutes() >= 10 { remove_keys.push(k.clone()); },
            }
        }
        for k in remove_keys { tracked.remove(&k); }
        if pending_batch.is_empty() { pending_deadline = None; continue; }
        if !pending_deadline.is_some_and(|dl| Instant::now() >= dl) { continue; }

        let ready: Vec<_> = pending_batch.drain(..).filter(|(k, s)| !now_active.contains_key(k)
            && !state.harness.snoozed_native_session(chat_api::map_provider(s.provider), &s.id, s.resume_id.as_deref()))
            .map(|(k, s)| { last_notified.insert(k, (now, s.updated_at)); s }).collect();
        pending_deadline = None;
        if ready.len() <= 3 {
            for s in &ready {
                let proj = s.project.as_deref().filter(|p| !p.is_empty()).unwrap_or(&s.provider_name);
                let title: String = s.title.chars().take(60).collect();
                let hint = match s.provider {
                    ProviderKind::Codex => "클릭하면 Codex 해당 대화창으로 바로 이동합니다.",
                    ProviderKind::Claude => "클릭하면 Claude 해당 대화창으로 바로 이동합니다.",
                    ProviderKind::Antigravity => "클릭하면 Antigravity 앱으로 바로 이동합니다.",
                };
                let (bundle_id, deep_link_url) = sessions::resolve_notification_launch_info(s.provider, &s.id, s.resume_id.as_deref(), s.cwd.as_deref());
                notifier::enqueue_session_notification(
                    &format!("✅ {} 작업 완료 · {proj}", s.provider_name),
                    &format!("\"{title}\" 응답 완료 — {hint}"),
                    notifier::NotificationSessionTarget {
                        provider: s.provider, session_id: s.id.clone(), resume_id: s.resume_id.clone(),
                        cwd: s.cwd.clone(), bundle_id: Some(bundle_id), deep_link_url,
                        claude_profile_dir: sessions::resolve_notification_claude_profile(s.provider, &s.id, s.resume_id.as_deref()),
                    },
                );
            }
        } else {
            let names: Vec<_> = ready.iter().take(3).map(|s| format!("{} ({})", s.provider_name, s.project.as_deref().unwrap_or(&s.provider_name))).collect();
            notifier::enqueue_notification(&format!("✅ 에이전트 작업 {}건 완료", ready.len()), &format!("{} — 클릭해서 Sessions 탭에서 확인하세요.", names.join(", ")), "open_sessions");
        }
    }
}

// ---- Telegram Bot & HTTP Endpoints ----

async fn tg_send(state: &AppState, token: &str, chat_id: i64, html: &str, kb: Option<serde_json::Value>) -> bool {
    match telegram::send_message(&state.http, token, chat_id, html, kb).await {
        Ok(()) => { *state.telegram_last_error.write().await = None; true }
        Err(e) => { *state.telegram_last_error.write().await = Some(e); false }
    }
}
async fn save_telegram_pairing(
    store: &Store, cfg: TelegramSettings, pairing: &mut bool, nonce: &RwLock<Option<(String, DateTime<Utc>)>>,
) -> Result<TelegramSettings, String> {
    let saved = store.update_telegram(cfg).await?;
    telegram::pairing_changed();
    *pairing = false;
    *nonce.write().await = None;
    Ok(saved)
}

async fn run_telegram_bot_loop(state: Arc<AppState>) {
    use telegram::UpdateRequest;
    let mut cursor = telegram::UpdateCursor::default();
    loop {
        let pairing = state.telegram_pairing.lock().await;
        let cfg = state.store.telegram_settings().await;
        let is_pairing = *pairing;
        drop(pairing);
        let result = match cursor.next_request(&cfg, is_pairing) {
            UpdateRequest::Wait => {
                let _ = tokio::time::timeout(Duration::from_secs(60), state.telegram_wake.notified()).await;
                continue;
            }
            UpdateRequest::Drain => {
                let stale = telegram::get_updates(&state.http, cursor.token(), -1, 0).await;
                cursor.finish_drain(stale).map(|()| Vec::new())
            }
            UpdateRequest::Poll(offset, timeout) => telegram::get_updates(&state.http, cursor.token(), offset, timeout).await,
        };
        if !telegram::poll_is_current(&state.store.telegram_settings().await, cursor.token()) { continue; }
        match result {
            Ok(updates) => {
                *state.telegram_last_error.write().await = None;
                for upd in updates {
                    cursor.advance(&upd);
                    let (st, tok) = (Arc::clone(&state), cursor.token().to_owned());
                    tokio::spawn(async move { handle_telegram_update(&st, &tok, &upd).await; });
                }
            }
            Err(e) => { *state.telegram_last_error.write().await = Some(e); tokio::time::sleep(Duration::from_secs(5)).await; }
        }
    }
}

fn unique_switch_match<T>(mut matches: impl Iterator<Item = T>, lang: &str) -> Result<T, &'static str> {
    let first = matches.next().ok_or(tr(lang, "No matching account found", "전환할 계정을 찾을 수 없습니다"))?;
    if matches.next().is_some() { return Err(tr(lang, "Multiple accounts match. Use the full account ID.", "여러 계정이 일치합니다. 전체 계정 ID를 사용하세요")); }
    Ok(first)
}
fn telegram_switch_callback(id: &str) -> String {
    if "cb:sw:".len() + id.len() <= 64 { format!("cb:sw:{id}") } else { format!("cb:swp:{}", &id[..id.floor_char_boundary(64 - "cb:swp:".len())]) }
}
fn resolve_telegram_switch<'a>(accounts: &'a [AccountRecord], key: &str, prefix_only: bool) -> Result<&'a AccountRecord, &'static str> {
    if !prefix_only {
        let exact = accounts.iter().find(|a| a.id == key).ok_or("전환할 수 없는 계정입니다")?;
        return (exact.enabled && exact.credentials.is_some()).then_some(exact).ok_or("전환할 수 없는 계정입니다");
    }
    let account = unique_switch_match(accounts.iter().filter(|a| !key.is_empty() && a.id.starts_with(key)), "ko")?;
    (account.enabled && account.credentials.is_some()).then_some(account).ok_or("전환할 수 없는 계정입니다")
}

async fn handle_telegram_update(state: &Arc<AppState>, token: &str, upd: &serde_json::Value) {
    let mut pairing = state.telegram_pairing.lock().await;
    let mut cfg = state.store.telegram_settings().await;
    // A long poll for the previous bot can finish after a new pairing.
    if !telegram::poll_is_current(&cfg, token) { return; }
    if let Some(cb) = upd.get("callback_query") {
        drop(pairing);
        let (cb_id, data) = (cb.get("id").and_then(serde_json::Value::as_str).unwrap_or(""), cb.get("data").and_then(serde_json::Value::as_str).unwrap_or(""));
        let Some(chat_id) = cb.pointer("/message/chat/id").and_then(serde_json::Value::as_i64) else { return };
        if !telegram::is_authorized_remote_command(&cfg, chat_id) { return; }
        let lang = state.language();
        telegram::answer_callback_query(&state.http, token, cb_id, tr(lang, "Working…", "실행 중…")).await;
        if let Some((html, kb)) = bots_client::try_handle_telegram_bot_callback(&state.http, &cfg, chat_id, data).await {
            tg_send(state, token, chat_id, &html, kb).await;
            return;
        }
        if let Some((target_key, prefix_only)) = data.strip_prefix("cb:sw:").or_else(|| data.strip_prefix("cb:sug:")).or_else(|| data.strip_prefix("cb:switch:")).map(|k| (k, false)).or_else(|| data.strip_prefix("cb:swp:").or_else(|| data.strip_prefix("cb:sugp:")).map(|k| (k, true))) {
            let snap = state.store.snapshot_arc().await;
            let result = match resolve_telegram_switch(&snap.accounts, target_key, prefix_only) {
                Ok(acc) => switch_active_account(state, acc.provider, &acc.id, if data.starts_with("cb:sug") { "suggestion" } else { "telegram" }).await.map(|sw| (acc.provider.display_name(), sw)),
                Err(e) => Err(e.into()),
            };
            match result {
                Ok((provider, (label, _, note))) => {
                    let target = telegram::escape_html(&switch_label(&label, snap.accounts.iter().filter(|a| a.label != label && a.provider.display_name() == provider).map(|a| a.label.as_str())));
                    let mut msg = if lang == "ko" { format!("{provider} · {target} 계정으로 바꿨어요.") }
                        else { format!("{provider} · Switched to {target}.") };
                    if let Some(n) = note { msg.push('\n'); msg.push_str(switch_note(&n, lang)); }
                    tg_send(state, token, chat_id, &msg, Some(telegram::quick_actions_keyboard())).await;
                }
                Err(_) => { tg_send(state, token, chat_id, tr(lang, "Couldn’t switch accounts.", "계정을 바꾸지 못했어요."), None).await; }
            }
            return;
        }
        let redeem_target = if data.starts_with("cb:rd:") {
            let snap = state.store.snapshot_arc().await;
            snap.accounts.iter()
                .filter(|a| a.enabled && matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude))
                .find_map(|a| a.api_banked_resets.iter().find(|b| telegram::redeem_callback_data(&a.id, &b.id) == data).map(|b| (a.id.clone(), b.id.clone())))
        } else {
            data.strip_prefix("cb:redeem:").and_then(|rest| rest.split_once(':')).map(|(a, c)| (a.to_owned(), c.to_owned()))
        };
        if let Some((acc_id, credit_id)) = redeem_target {
            let acc_lock = state.account_locks.lock_for_account(&acc_id).await;
            let _guard = acc_lock.lock().await;
            let res = match state.store.account_by_id(&acc_id).await.filter(|a| matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)) {
                Some(mut target) => {
                    let pre = target.credentials.clone();
                    let r = match target.provider {
                        ProviderKind::Codex => providers::codex::consume_reset_credit(&state.http, &mut target, &credit_id).await,
                        ProviderKind::Claude => providers::claude::consume_reset_credit(&state.http, &mut target, &credit_id).await,
                        ProviderKind::Antigravity => Err("Antigravity는 리셋권 발동을 지원하지 않습니다".into()),
                    };
                    if r.is_ok() {
                        providers::sync_account(&state.http, &mut target).await;
                        let _ = state.store.merge_sync_result_guarded(&target, pre.as_ref(), true).await;
                    } else {
                        state.store.persist_rotated_credentials(&acc_id, pre.as_ref(), target.credentials.as_ref()).await;
                    }
                    r.map(|outcome| (target.label, outcome))
                }
                None => Err("대상 계정을 찾을 수 없습니다.".into()),
            };
            let msg = match res {
                Ok((label, outcome)) => format!("🎟️ <b>리셋권 발동 완료</b>\n대상: <code>{}</code>\n{}", telegram::escape_html(&label), telegram::escape_html(&outcome)),
                Err(e) => format!("❌ 리셋권 발동 실패: {}", telegram::escape_html(&e)),
            };
            tg_send(state, token, chat_id, &msg, Some(telegram::quick_actions_keyboard())).await;
            return;
        }
        if data.starts_with("cb:rd:") {
            let _ = telegram::send_message(&state.http, token, chat_id, "❌ 해당 리셋권을 찾을 수 없습니다 (이미 사용되었거나 만료되었을 수 있습니다).", Some(telegram::quick_actions_keyboard())).await;
            return;
        }
        let mapped = match data { "cb:cook" => "/cook", "cb:start5h" => "/start5h", "cb:switch_menu" => "/switch", "cb:sessions" => "/sessions", "cb:credits" => "/credits", "cb:redeem" => "/redeem", _ => "/help" };
        handle_telegram_command(state, token, chat_id, mapped).await;
        return;
    }

    let Some(msg) = upd.get("message") else { return };
    let Some(chat_id) = msg.pointer("/chat/id").and_then(serde_json::Value::as_i64) else { return };
    let chat_type = msg.pointer("/chat/type").and_then(serde_json::Value::as_str).unwrap_or("private");
    let text = msg.get("text").and_then(serde_json::Value::as_str).unwrap_or("").trim();

    if cfg.chat_id.is_none() || *pairing {
        if chat_type != "private" { return; }
        let Some(expected_nonce) = state.current_pairing_nonce().await else { return };
        let mut parts = text.split_whitespace();
        let (first, arg) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if !(first == "/start" || first.starts_with("/start@")) || arg != expected_nonce { return; }
        cfg.chat_id = Some(chat_id);
        cfg.chat_label = msg.pointer("/from/username").and_then(serde_json::Value::as_str).map(|u| format!("@{u}"))
            .or_else(|| msg.pointer("/from/first_name").and_then(serde_json::Value::as_str).map(str::to_owned))
            .or_else(|| Some("Paired Chat".into()));
        cfg.enabled = true;
        if save_telegram_pairing(&state.store, cfg, &mut pairing, &state.telegram_pairing_nonce).await.is_err() {
            *state.telegram_last_error.write().await = Some("텔레그램 연결을 저장하지 못했습니다. 다시 시도하세요.".into());
            return;
        }
        drop(pairing);
        let dash = build_dashboard_full(state, "ko").await;
        let welcome = format!(
            "🎉 <b>nocap 텔레그램 연결 완료!</b>\n이제 글로벌 리셋 예고({}), 소진 1순위 변경, 5h 타이머 (5h 한도 계정), 에이전트 작업 완료 알림을 바로 받아보실 수 있습니다.\n\n{}",
            advisor::local_tz_short(), telegram::format_pre_block_safe(&mcp::format_cook_order_text(&dash, None, "ko"), 3500)
        );
        tg_send(state, token, chat_id, &welcome, Some(telegram::quick_actions_keyboard())).await;
        return;
    }
    drop(pairing);
    if telegram::is_authorized_remote_command(&cfg, chat_id) { handle_telegram_command(state, token, chat_id, text).await; }
}

async fn handle_telegram_command(state: &Arc<AppState>, token: &str, chat_id: i64, text: &str) {
    let mut words = text.split_whitespace();
    let cmd = words.next().unwrap_or("").split('@').next().unwrap_or("");
    let kb = Some(telegram::quick_actions_keyboard());
    let tg_cfg = state.store.telegram_settings().await;
    if let Some((html, reply_kb)) = bots_client::try_handle_telegram_bot_command(&state.http, &tg_cfg, chat_id, text).await {
        tg_send(state, token, chat_id, &html, reply_kb.or(kb)).await;
        return;
    }
    match cmd {
        "/perks" => {
            let report = match optional_country(words.next()) {
                Ok(c) => { let d = build_dashboard_full(state, "ko").await; perks::format_perks_text(&d.accounts, &d.resolved_default_country, c, true) }
                Err(_) => format!("지원하지 않는 국가 코드입니다. 예: /perks KR\n지원 코드: {}", perks::SUPPORTED_COUNTRIES.join(", ")),
            };
            for block in telegram::perks_message_blocks(&report) { if !tg_send(state, token, chat_id, &block, None).await { break; } }
        }
        "/start" | "/cook" | "/status" => {
            let dash = build_dashboard_full(state, "ko").await;
            let body = if cmd == "/status" {
                mcp::format_full_status_text(&dash, "ko")
            } else {
                let task = (cmd == "/cook").then(|| words.next()).flatten();
                let plan = mcp::select_cook_for_telegram(&dash, task);
                if task.is_some() && plan.selected.is_none() {
                    plan.blocking_reason.as_deref().map(|s| mcp::routing_text(s, true).to_owned()).unwrap_or_else(|| mcp::format_cook_order_text(&dash, task, "ko"))
                } else {
                    mcp::format_cook_order_text(&dash, task, "ko")
                }
            };
            tg_send(state, token, chat_id, &telegram::format_pre_block_safe(&body, 3750), kb).await;
        }
        "/refresh" => {
            run_full_refresh_cycle(state, providers::SyncMode::Manual, false, false).await;
            let dash = build_dashboard_full(state, "ko").await;
            tg_send(state, token, chat_id, &format!("🔄 <b>실시간 새로고침 완료</b>\n{}", telegram::format_pre_block_safe(&mcp::format_cook_order_text(&dash, None, "ko"), 3650)), kb).await;
        }
        "/start5h" => {
            let (persisted, now, mut started, mut errors) = (state.store.snapshot_arc().await, Utc::now(), Vec::new(), Vec::new());
            for acc in persisted.accounts.iter().filter(|a| a.enabled && !a.is_weekly_only()) {
                for (wid, wlabel) in startable_5h_windows(acc, now) {
                    match start_manual_window(state, &acc.id, Some(&wid)).await {
                        Ok((via, label)) => started.push(format!("• {} ({label}) — {via}", acc.label)),
                        Err(e) => errors.push(format!("• {} ({wlabel}): {}", acc.label, e.message("ko"))),
                    }
                }
            }
            let reply = if started.is_empty() && errors.is_empty() {
                "⏱️ 현재 멈춰있는 100% 유휴 5h 창이 없습니다 (모든 5h 시계가 이미 돌고 있거나 5h 창이 없는 계정입니다).".to_owned()
            } else {
                let mut out = String::new();
                if !started.is_empty() { out.push_str("⏱️ <b>5시간 타이머 시동 완료</b>\n"); out.push_str(&telegram::escape_html(&started.join("\n"))); }
                if !errors.is_empty() {
                    if !out.is_empty() { out.push_str("\n\n"); }
                    out.push_str("⚠️ <b>일부 실패</b>\n"); out.push_str(&telegram::escape_html(&errors.join("\n")));
                }
                out
            };
            tg_send(state, token, chat_id, &reply, kb).await;
        }
        "/switch" => {
            let lang = state.language();
            let dash = build_dashboard_full(state, lang).await;
            let accounts: Vec<_> = dash.accounts.iter().filter(|a| a.enabled && a.has_credentials).collect();
            if accounts.is_empty() {
                let _ = telegram::send_message(&state.http, token, chat_id, tr(lang, "No accounts available.", "전환 가능한 계정이 없어요."), None).await;
                return;
            }
            let rows: Vec<_> = accounts.iter().map(|acc| {
                let badge = match acc.provider { ProviderKind::Codex => "CDX", ProviderKind::Claude => "CLD", ProviderKind::Antigravity => "AGY" };
                let mark = if acc.is_active_local { "✅ " } else { "⚡ " };
                let left = routing::switch_display(acc.provider, &acc.windows, acc.session_5h_mode, &dash.auto_failover, switch_model(state, acc.provider));
                serde_json::json!([{ "text": format!("{mark}{badge} · {} ({left})", switch_label(&acc.label, accounts.iter().filter(|a| a.id != acc.id && a.provider == acc.provider).map(|a| a.label.as_str()))), "callback_data": telegram_switch_callback(&acc.id) }])
            }).collect();
            tg_send(state, token, chat_id, tr(lang, "Choose an account", "전환할 계정을 선택하세요"), Some(serde_json::json!({ "inline_keyboard": rows }))).await;
        }
        "/credits" => {
            let dash = build_dashboard_full(state, "ko").await;
            tg_send(state, token, chat_id, &telegram::format_credits_html(&dash), kb).await;
        }
        "/redeem" => {
            let dash = build_dashboard_full(state, "ko").await;
            let (html, redeem_kb) = telegram::format_redeem_html_and_keyboard(&dash);
            tg_send(state, token, chat_id, &html, redeem_kb.or(kb)).await;
        }
        "/sessions" => {
            let list = tokio::task::spawn_blocking(|| sessions::list_unified_sessions_with_options(20, false)).await.unwrap_or_default();
            let (active, recent): (Vec<_>, Vec<_>) = (list.iter().filter(|s| s.status == "active").collect(), list.iter().filter(|s| s.status == "recent").take(5).collect());
            let mut out = String::from("💻 <b>AI 코딩 세션 현황</b>\n");
            let fmt_rows = |out: &mut String, rows: &[&sessions::SessionSummary]| {
                for s in rows {
                    let title: String = s.title.chars().take(42).collect();
                    out.push_str(&format!("• [{}] {} — {}\n", telegram::escape_html(&s.provider_name), telegram::escape_html(s.project.as_deref().unwrap_or(&s.provider_name)), telegram::escape_html(&title)));
                }
            };
            if active.is_empty() { out.push_str("\n🟢 실행 중(Active): 없음\n"); } else { out.push_str(&format!("\n🟢 <b>실행 중 ({})</b>\n", active.len())); fmt_rows(&mut out, &active); }
            if !recent.is_empty() { out.push_str("\n🕒 <b>최근 세션</b>\n"); fmt_rows(&mut out, &recent); }
            let _ = telegram::send_message(&state.http, token, chat_id, &out, kb).await;
        }
        _ => {
            let help = "📖 <b>nocap 텔레그램 원격 명령어</b>\n\
                /cook — 🔥 지금 먼저 태울 1순위 & 잔여량\n/status — 📊 전체 계정 상세 현황\n\
                /perks [CODE] — 구독별 Usage 외 혜택 및 국가별 지원 조회\n/credits — 💳 API 크레딧 잔액 현황\n\
                /redeem — 🎟️ 만료 예정 리셋권 조회 및 즉시 발동\n/start5h — ⏱️ 유휴 5시간 타이머 시동 (5h 한도 계정)\n\
                /switch — ⚡ Codex · Claude · Antigravity 계정 원격 전환\n/sessions — 💻 실행 중/최근 코딩 세션\n\
                /bots — 🤖 쿼터 게이트 봇 목록 및 원격 실행\n/bot_run <id> — ▶️ 특정 쿼터 봇 즉시 실행\n\
                /needs_you — 📬 내 결정 대기함 (Needs You)\n\
                /refresh — 🔄 전체 쿼터·리셋 뉴스 강제 새로고침";
            let _ = telegram::send_message(&state.http, token, chat_id, help, kb).await;
        }
    }
}

async fn telegram_status_json(state: &AppState, cfg: &TelegramSettings) -> Resp {
    let (nonce, last_err) = (state.current_pairing_nonce().await, state.telegram_last_error.read().await.clone());
    Json(telegram::build_public_status(cfg, nonce.as_deref(), last_err)).into_response()
}
async fn get_telegram_status(State(state): State<Arc<AppState>>) -> Resp { telegram_status_json(&state, &state.store.telegram_settings().await).await }

#[derive(Deserialize)] struct TelegramPairReq { bot_token: String, #[serde(default)] chat_id: Option<i64> }
async fn post_telegram_pair(State(state): State<Arc<AppState>>, Json(req): Json<TelegramPairReq>) -> Resp {
    let renew = req.bot_token.trim().is_empty();
    let before = state.store.telegram_settings().await;
    let Some(token) = telegram::pairing_token(&req.bot_token, before.bot_token.as_deref()).map(str::to_owned) else {
        return err(StatusCode::BAD_REQUEST, "telegram_bot_token_required");
    };
    let username = match telegram::verify_and_register_bot(&state.http, &token).await { Ok(u) => u, Err(e) => return err(StatusCode::BAD_REQUEST, e) };
    let mut pairing = state.telegram_pairing.lock().await;
    let mut cfg = state.store.telegram_settings().await;
    // Verification runs outside the lock. A later disconnect or pairing takes precedence.
    if !telegram::pairing_still_current(&before, &cfg, renew) { return telegram_status_json(&state, &cfg).await; }
    let same_bot = cfg.bot_token.as_deref().map(str::trim) == Some(token.as_str());
    cfg.bot_token = Some(token); cfg.bot_username = Some(username); cfg.enabled = true;
    if let Some(cid) = req.chat_id.filter(|_| !renew) { cfg.chat_id = Some(cid); cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid))); }
    else if !same_bot { cfg.chat_id = None; cfg.chat_label = None; }
    if let Err(e) = state.store.update_telegram(cfg.clone()).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    telegram::pairing_changed();
    let need_pairing = cfg.chat_id.is_none();
    let nonce = if need_pairing {
        let n = telegram::generate_pairing_nonce();
        *state.telegram_pairing_nonce.write().await = Some((n.clone(), Utc::now() + chrono::Duration::minutes(10)));
        Some(n)
    } else { *state.telegram_pairing_nonce.write().await = None; None };
    *pairing = need_pairing;
    *state.telegram_last_error.write().await = None;
    state.telegram_wake.notify_one();
    Json(telegram::build_public_status(&cfg, nonce.as_deref(), None)).into_response()
}

#[derive(Deserialize)]
struct TelegramSettingsPatch { enabled: Option<bool>, notify_alerts: Option<bool>, notify_sessions: Option<bool>, allow_remote_commands: Option<bool>, chat_id: Option<i64> }

async fn save_telegram_settings_patch(
    store: &Store, pairing: &Mutex<bool>, nonce: &RwLock<Option<(String, DateTime<Utc>)>>, req: TelegramSettingsPatch,
) -> Result<TelegramSettings, String> {
    let mut pairing = pairing.lock().await;
    let mut cfg = store.telegram_settings().await;
    if let Some(v) = req.enabled { cfg.enabled = v; }
    if let Some(v) = req.notify_alerts { cfg.notify_alerts = v; }
    if let Some(v) = req.notify_sessions { cfg.notify_sessions = v; }
    if let Some(v) = req.allow_remote_commands { cfg.allow_remote_commands = v; }
    if let Some(cid) = req.chat_id {
        if cfg.chat_id != Some(cid) || cfg.chat_label.is_none() { cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid))); }
        cfg.chat_id = Some(cid);
        save_telegram_pairing(store, cfg, &mut pairing, nonce).await
    } else { store.update_telegram(cfg).await }
}

async fn patch_telegram_settings(State(state): State<Arc<AppState>>, Json(req): Json<TelegramSettingsPatch>) -> Resp {
    match save_telegram_settings_patch(&state.store, &state.telegram_pairing, &state.telegram_pairing_nonce, req).await {
        Ok(saved) => { state.telegram_wake.notify_one(); telegram_status_json(&state, &saved).await }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_telegram_test(State(state): State<Arc<AppState>>) -> Resp {
    let cfg = state.store.telegram_settings().await;
    let (Some(token), Some(chat_id)) = (cfg.bot_token.as_deref().filter(|s| !s.is_empty()), cfg.chat_id) else {
        return err(StatusCode::BAD_REQUEST, "먼저 텔레그램 봇 연결(Start)을 완료해 주세요.");
    };
    let tz = advisor::local_tz_short();
    let html = if state.language() == "ko" {
        format!("✅ <b>nocap 텔레그램 테스트 성공!</b>\n글로벌 리셋 예고({tz}), 소진 1순위 변경, 계정 자동 전환, 작업 완료 알림을 여기에서 받습니다.")
    } else {
        format!("✅ <b>nocap Telegram test succeeded!</b>\nYou’ll get alerts here for global resets ({tz}), priority changes, automatic account switching and completed tasks.")
    };
    match telegram::send_message(&state.http, token, chat_id, &html, Some(telegram::quick_actions_keyboard())).await {
        Ok(()) => { *state.telegram_last_error.write().await = None; Json(serde_json::json!({ "ok": true })).into_response() }
        Err(e) => { *state.telegram_last_error.write().await = Some(e.clone()); err(StatusCode::BAD_REQUEST, e) }
    }
}

async fn delete_telegram(State(state): State<Arc<AppState>>) -> Resp {
    // Disconnect revokes an outstanding link immediately, even if the write fails.
    let mut pairing = state.telegram_pairing.lock().await;
    *pairing = false;
    *state.telegram_pairing_nonce.write().await = None;
    *state.telegram_last_error.write().await = None;
    telegram::pairing_changed();
    match state.store.update_telegram(TelegramSettings::default()).await {
        Ok(saved) => Json(telegram::build_public_status(&saved, None, None)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn parse(command: &str, input: &str) -> Result<CliCommand, String> {
        parse_cli_args(command, &input.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    fn cases(command: &str, valid: &[&str], invalid: &[(&str, &str)]) {
        for help in ["-h", "--help"] {
            assert!(matches!(parse(command, help), Ok(CliCommand::Help)), "{command} {help}");
        }
        for input in valid {
            assert!(matches!(parse(command, input), Ok(cmd) if !matches!(cmd, CliCommand::Help)), "{command} {input}");
        }
        for &(input, word) in invalid {
            assert_eq!(parse(command, input).err().as_deref(), Some(word), "{command} {input}");
        }
    }

    #[test]
    fn no_argument_commands_do_not_run_on_help_or_extra_arguments() {
        for cmd in ["open", "skill", "mcp", "--mcp", "version", "--version", "-V"] {
            cases(cmd, &[""], &[("--typo", "--typo"), ("unexpected", "unexpected")]);
        }
    }

    #[test]
    fn run_args_preserve_only_prompt_text() {
        cases("run", &["", "--dry-run", "--task coding --model opus --duration 60 --fallback --dry-run",
            "-t agent --provider codex -l en --bar --full --refresh", "--ko --prompt hello"],
            &[("-n", "-n"), ("--bad", "--bad"), ("--duration 5h", "5h"), ("--duration 0", "0"),
              ("--duration", "--duration"), ("--task", "--task"), ("--model", "--model"), ("--lang fr", "fr"),
              ("--provider x", "x"), ("--prompt", "--prompt")]);
        assert!(matches!(parse("run", "--dry-run --lang en"), Ok(CliCommand::Run(_, true, None))));
        for (args, expected) in [
            (vec!["--", "-h"], "-h"), (vec!["-c model=x"], "-c model=x"), (vec!["--literal text"], "--literal text"),
            (vec!["--prompt", "review this", "now"], "review this now"),
            (vec!["--prompt", "    검토해 주세요\n  "], "    검토해 주세요\n  "),
            (vec!["--", "--dry-run", "--task", "agent", "--ko"], "--dry-run --task agent --ko"),
        ] {
            let args = args.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(matches!(parse_cli_args("run", &args), Ok(CliCommand::Run(q, false, Some(p))) if q.task.is_none() && p == expected));
        }
    }

    #[test]
    fn cook_status_and_refresh_validate_even_before_full_output() {
        for cmd in ["cook", "status", "refresh"] {
            cases(cmd, &["", "--lang en", "--lang ko", "--bar", "--task coding --model opus --duration 60 --lang ko",
                "-t reasoning --provider claude --fallback -l en --ko --dry-run -b -r --full", "--refresh"],
                &[("--jsn", "--jsn"), ("bogus", "bogus"), ("-n", "-n"), ("--prompt hi", "--prompt"), ("-- hi", "--"),
                  ("--duration 5h", "5h"), ("--lang", "--lang"), ("--provider nope", "nope")]);
            assert!(matches!(parse(cmd, ""), Ok(CliCommand::Cook(_, full, false, refresh))
                if full == (cmd == "status") && refresh == (cmd == "refresh")));
            assert!(matches!(parse(cmd, "-r --bar"), Ok(CliCommand::Cook(_, _, true, true))));
        }
    }

    #[test]
    fn switch_args_keep_multiword_queries() {
        cases("switch", &["", "codex:one@example.test", "claude:Work", "antigravity:id", "nobody --lang en", "--ko"],
            &[("-n", "-n"), ("Work --jsn", "--jsn"), ("--lang fr", "fr")]);
        assert!(matches!(parse("switch", "--ko Work Account"), Ok(CliCommand::Switch(Some(q))) if q == "Work Account"));
        assert!(matches!(parse("switch", "--lang en"), Ok(CliCommand::Switch(None))));
    }

    #[test]
    fn sessions_args_reject_unknown_options() {
        cases("sessions", &["", "--active --json", "--active --provider codex --limit 1 --json --lang ko",
            "--provider claude --limit 50", "--provider antigravity"],
            &[("--jsn", "--jsn"), ("-n", "-n"), ("--limit 51", "51"), ("--provider bogus", "bogus")]);
    }

    #[test]
    fn api_args_require_one_known_action() {
        cases("api", &["", "status", "env"], &[("bogus", "bogus"), ("env --bad", "--bad"), ("status env", "env")]);
        assert!(matches!(parse("api", "help"), Ok(CliCommand::Help)));
    }

    #[test]
    fn vault_args_separate_search_text_and_validate_formats() {
        cases("vault", &["", "status", "status --json", "sync", "sync --force --json", "sync -f", "export",
            "search hello --json", "--lang ko status", "sync --ko"],
            &[("bogus", "bogus"), ("search", "search"), ("search --json", "search"), ("search --", "search"),
              ("search hello --jsn", "--jsn"), ("status --force", "--force"), ("sync --format", "--format"),
              ("export --format xyz", "xyz"), ("export -f", "-f"), ("export --force", "--force")]);
        for sub in ["status", "sync", "export", "search"] {
            for flag in ["-h", "--help"] {
                assert!(matches!(parse("vault", &format!("{sub} {flag}")), Ok(CliCommand::Help)));
            }
        }
        for fmt in ["sft", "sft_jsonl", "archive", "archive_jsonl", "full", "rag"] {
            assert!(matches!(parse("vault", &format!("export -f {fmt} --json")), Ok(CliCommand::Vault(VaultCommand::Export(f), true))
                if (f == vault::VaultExportFormat::SftJsonl) == fmt.starts_with("sft")));
        }
        for (input, expected, json) in [
            ("search hello --json", "hello", true), ("search --json hello world --ko", "hello world", true),
            ("search -- --json --help", "--json --help", false),
        ] {
            assert!(matches!(parse("vault", input), Ok(CliCommand::Vault(VaultCommand::Search(q), j)) if q == expected && j == json));
        }
    }

    #[test]
    fn recap_args_require_a_known_range() {
        cases("recap", &["", "--json", "--url", "-r 30 --lang en", "--ko --range year"],
            &[("--range 7d", "7d"), ("--range", "--range"), ("--jsn", "--jsn"), ("all", "all")]);
        for (names, expected) in [("year", "year"), ("30d 30 1m", "30d"), ("90d 90 3m", "90d"),
            ("365d 365 1y", "365d"), ("all max lifetime", "all")] {
            for name in names.split_whitespace() {
                assert!(matches!(parse("recap", &format!("--range {name} --url")), Ok(CliCommand::Recap(r, false, true)) if r.as_str() == expected));
            }
        }
    }

    #[test]
    fn update_args_never_install_on_help_or_typos() {
        cases("update", &["", "--check", "-c"], &[("--chek", "--chek"), ("now", "now")]);
        assert!(matches!(parse("update", "-c"), Ok(CliCommand::Update(true))));
        assert!(matches!(parse("update", ""), Ok(CliCommand::Update(false))));
    }

    #[test]
    fn command_language_prefers_option_then_setting_then_first_locale() {
        for (option, setting, all, messages, lang, expected) in [
            (Some("en"), Some("ko"), Some("ko_KR"), None, None, "en"),
            (Some("ko"), Some("en"), None, None, None, "ko"),
            (None, Some("ko"), Some("C.UTF-8"), None, None, "ko"),
            (None, Some("en"), None, None, Some("ko_KR"), "en"),
            (None, None, Some("C.UTF-8"), Some("ko"), Some("ko_KR"), "en"),
            (None, None, None, Some("ko_KR.UTF-8"), Some("en"), "ko"),
            (None, None, None, None, Some("ko"), "ko"),
            (None, None, None, None, None, "en"),
        ] {
            assert_eq!(cli_language(option, setting, all, messages, lang), expected);
        }
        for cmd in ["run", "switch", "vault", "recap"] {
            assert_eq!(command_language(cmd, &["--ko".into()]), "ko");
            assert_eq!(command_language(cmd, &["--lang".into(), "en".into()]), "en");
            assert_eq!(command_language(cmd, &["--lang".into(), " ko ".into()]), "ko");
        }
        assert_eq!(command_language("run", &["--lang".into(), "en".into(), "--".into(), "--ko".into()]), "en");
    }
}

#[cfg(test)]
mod manual_start_5h_tests {
    use super::*;
    use serde_json::json;

    fn account(provider: ProviderKind, plan: &str, windows: Vec<QuotaWindow>) -> AccountRecord {
        serde_json::from_value(json!({
            "id": "fixture", "label": "Fixture", "provider": provider,
            "source": AccountSource::OAuth, "enabled": true, "plan": plan, "windows": windows
        })).unwrap()
    }

    fn window(id: &str, label: &str, seconds: u64, remaining: f64) -> QuotaWindow {
        QuotaWindow {
            id: id.into(), label: label.into(), window_seconds: Some(seconds),
            used_percent: Some(100.0 - remaining), remaining_percent: Some(remaining),
            resets_at: None, extra_note: None,
        }
    }

    fn session() -> QuotaWindow { window("five_hour", "Session (5h)", 18_000, 100.0) }
    fn weekly(remaining: f64) -> QuotaWindow { window("seven_day", "Weekly (7d)", 604_800, remaining) }

    #[test]
    fn manual_timer_success_respects_master_notifications() {
        let alerts = Arc::new(harness::mobile_alerts::MobileAlertBus::default());
        let notifier = Notifier::with_mobile_alerts(alerts.clone(), false);
        for enabled in [false, true] {
            let started = Started5hWindow {
                account: account(ProviderKind::Claude, "Max 5x", vec![session()]),
                via: "fixture".into(), label: "Session (5h)".into(), resets_at: Utc::now() + chrono::Duration::hours(5),
            };
            assert_eq!(finish_manual_window(&notifier, started, enabled), ("fixture".to_owned(), "Session (5h)".to_owned()));
            assert_eq!(alerts.head_cursor().seq, u64::from(enabled));
        }
        assert_eq!(alerts.recent_alerts(1)[0].category, chat_protocol::MobileAlertCategory::QuotaReset);
    }

    #[test]
    fn start_errors_use_the_requested_language_without_promising_a_retry() {
        let now = Utc::now();
        let mut running = session();
        running.resets_at = Some(now + chrono::Duration::hours(1));
        let acc = account(ProviderKind::Claude, "Max 5x", vec![running, weekly(50.0)]);
        let rejection = validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err();
        assert!(rejection.message("en").contains("already running"));
        for error in [Start5hError::AccountNotFound, rejection, Start5hError::Provider("provider error".into()), Start5hError::Unconfirmed] {
            assert!(!error.message("en").contains(|c| ('가'..='힣').contains(&c)));
        }
        let unconfirmed = Start5hError::Unconfirmed;
        assert!(unconfirmed.message("en").ends_with("Refresh in a moment."));
        assert!(unconfirmed.message("ko").contains("새로고침") && !unconfirmed.message("ko").contains("60분"));
    }

    #[test]
    fn weekly_only_claude_ultra_and_codex_reject_all_targets() {
        let mut old_manual = session();
        old_manual.id = "manual-session".into();
        for (provider, plan) in [(ProviderKind::Claude, "Ultra ($200)"), (ProviderKind::Codex, "Free")] {
            let acc = account(provider, plan, vec![old_manual.clone(), weekly(100.0)]);
            for id in [None, Some("five_hour"), Some("seven_day"), Some("manual-session")] {
                assert!(validate_manual_start_5h_target(&acc, id, Utc::now()).unwrap_err().message("ko").contains("주간 전용"));
            }
        }
    }

    #[test]
    fn claude_max_accepts_idle_session_and_rejects_disabled_or_invalid_targets() {
        let now = Utc::now();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![weekly(99.0), session()]);
        for id in [None, Some("five_hour")] {
            assert_eq!(validate_manual_start_5h_target(&acc, id, now), Ok(("five_hour".into(), "Session (5h)".into())));
        }
        for (id, reason) in [("missing", "존재하지"), ("seven_day", "5시간 세션 창이 아닙니다")] {
            assert!(validate_manual_start_5h_target(&acc, Some(id), now).unwrap_err().message("ko").contains(reason));
        }
        acc.enabled = false;
        for id in [None, Some("five_hour")] {
            assert!(validate_manual_start_5h_target(&acc, id, now).unwrap_err().message("ko").contains("비활성화"));
        }
    }

    #[test]
    fn rejects_exhausted_weekly_running_and_partially_used_sessions() {
        let now = Utc::now();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![session(), weekly(0.0)]);
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().message("ko").contains("주간 한도"));
        acc.windows[1] = weekly(50.0);
        acc.windows[0].resets_at = Some(now + chrono::Duration::hours(1));
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().message("ko").contains("이미 실행"));
        acc.windows[0].resets_at = None;
        acc.windows[0].remaining_percent = Some(40.0);
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().message("ko").contains("유휴 상태가 아닙니다"));
    }

    #[test]
    fn antigravity_generic_session_ids_start_only_the_validated_pool() {
        let now = Utc::now();
        let gemini = "agy-0-0-session";
        let claude = "agy-1-0-session";
        let mut acc = account(ProviderKind::Antigravity, "AI Ultra", vec![
            window(gemini, "Gemini Session (5h)", 18_000, 100.0),
            window("agy-0-1-weekly", "Gemini Weekly (7d)", 604_800, 0.0),
            window(claude, "Claude (3P) Session (5h)", 18_000, 100.0),
            window("agy-1-1-weekly", "Claude (3P) Weekly (7d)", 604_800, 75.0),
        ]);
        for _ in 0..2 {
            let (id, _) = validate_manual_start_5h_target(&acc, Some(claude), now).unwrap();
            assert_eq!(providers::antigravity::start_pool(&acc, &id), Some("Claude"));
            assert!(validate_manual_start_5h_target(&acc, Some(gemini), now).is_err());
            acc.windows.reverse();
        }
        acc.windows[1].remaining_percent = Some(50.0);
        let (id, _) = validate_manual_start_5h_target(&acc, Some(gemini), now).unwrap();
        assert_eq!(providers::antigravity::start_pool(&acc, &id), Some("Gemini"));
        for label in ["Session (5h)", "Gemini Claude Session (5h)"] {
            acc.windows[2].label = label.into();
            assert!(validate_manual_start_5h_target(&acc, Some(claude), now).is_err());
        }
        acc.windows[2].id = gemini.into();
        assert!(validate_manual_start_5h_target(&acc, Some(gemini), now).is_err());
    }

    #[test]
    fn antigravity_checks_weekly_quota_for_the_requested_model_family() {
        let acc = account(ProviderKind::Antigravity, "Fixture", vec![
            window("gemini-5h", "Gemini Session (5h)", 18_000, 100.0),
            window("gemini-weekly", "Gemini Weekly (7d)", 604_800, 0.0),
            window("3p-5h", "Claude (3P) Session (5h)", 18_000, 100.0),
            window("3p-weekly", "Claude (3P) Weekly (7d)", 604_800, 50.0),
        ]);
        let now = Utc::now();
        for id in [None, Some("3p-5h")] {
            assert_eq!(validate_manual_start_5h_target(&acc, id, now), Ok(("3p-5h".into(), "Claude (3P) Session (5h)".into())));
        }
        assert!(validate_manual_start_5h_target(&acc, Some("gemini-5h"), now).is_err());
    }

    #[test]
    fn confirmation_requires_a_future_reset_on_the_same_5h_window() {
        let now = Utc::now();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![weekly(100.0), session()]);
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
            assert_eq!(manual_account_windows(&req).iter().map(|w| w.id.as_str()).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn patch_strips_legacy_session_and_updates_aggregate_weekly_over_fable() {
        let mut legacy = session();
        legacy.id = "manual-session".into();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![legacy, window("fable", "Fable Weekly", 604_800, 10.0), weekly(60.0)]);
        acc.source = AccountSource::Manual;
        acc.billing.plan_name = Some("Claude Ultra".into());
        let req: PatchAccountReq = serde_json::from_value(json!({ "session_remaining": 100.0, "weekly_remaining": 80.0 })).unwrap();
        req.quotas.apply(&mut acc);
        let quotas: Vec<_> = acc.windows.iter().map(|w| (w.id.as_str(), w.remaining_percent)).collect();
        assert_eq!(quotas, [("fable", Some(10.0)), ("seven_day", Some(80.0))]);
        assert_eq!(acc.windows[1].used_percent, Some(20.0));
        serde_json::from_value::<PatchAccountReq>(json!({"session_remaining": 100.0})).unwrap().quotas.apply(&mut acc);
        assert!(acc.is_weekly_only());
        assert_eq!(acc.windows.len(), 2);
    }
}

#[cfg(test)]
mod account_switch_tests {
    use super::*;
    use serde_json::json;

    fn account(id: &str, provider: ProviderKind) -> AccountRecord {
        serde_json::from_value(json!({
            "id": id, "provider": provider, "source": AccountSource::OAuth,
            "label": "Work", "enabled": true, "email": "User@example.test",
            "credentials": {
                "access_token": "saved-access", "refresh_token": "saved-refresh",
                "external_account_id": "org", "expires_at": 200
            }
        })).unwrap()
    }

    fn qwin(id: &str, label: &str, secs: Option<u64>, rem: f64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
        QuotaWindow {
            id: id.into(), label: label.into(), window_seconds: secs,
            remaining_percent: Some(rem), used_percent: Some(100.0 - rem), resets_at, extra_note: None,
        }
    }

    fn credit(id: &str, label: &str, exp: DateTime<Utc>, source: &str, grant_id: Option<&str>, clears: &[&str]) -> BankedResetCredit {
        BankedResetCredit {
            id: id.into(), label: label.into(), expires_at: Some(exp), source: source.into(),
            grant_id: grant_id.map(str::to_owned), usable_now: grant_id.map(|_| true),
            use_requires_limit: grant_id.map(|_| false), effective_expires_at: None,
            cutoff_by_subscription: None, survival_policy: None,
            clears: clears.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn saved_codex_export_and_continuation_use_the_same_retained_history() {
        let thread = uuid::Uuid::new_v4().to_string();
        let root = std::env::temp_dir().join(format!("nocap-export-{thread}"));
        let sessions_dir = root.join(".codex/sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let old = format!("rollout-1-{thread}");
        let new = format!("rollout-2-{thread}_{}", uuid::Uuid::new_v4());
        let user = |message: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":message}});
        let prefix = format!("{}\n{}\n", json!({"type":"session_meta","payload":{"id":thread}}), user("kept"));
        let original = format!("{prefix}{}\n", user("replaced"));
        let packed = ruzstd::encoding::compress_to_vec(original.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
        std::fs::write(sessions_dir.join(format!("{old}.jsonl.zst")), packed).unwrap();
        let meta = json!({"type":"session_meta","payload":{"id":thread,"history_base":{"thread_id":thread,"end_byte_offset":prefix.len()}}});
        std::fs::write(sessions_dir.join(format!("{new}.jsonl")), format!("{meta}\n{}\n", user("new"))).unwrap();
        sessions::CODEX_FIXTURE_HOME.set(Some(root.clone()));
        let export = sessions::get_session_detail_with_options(ProviderKind::Codex, &old, true).unwrap();
        let prior = harness::archive_texts_for_test(&thread).unwrap();
        sessions::CODEX_FIXTURE_HOME.set(None);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(export.summary.id, new);
        assert_eq!(prior, ["kept", "new"]);
        assert_eq!(export.messages.into_iter().map(|m| m.text).collect::<Vec<_>>(), prior);
    }

    #[test]
    fn local_headers_require_one_ascii_host_and_validate_any_origin() {
        let mut headers = HeaderMap::new();
        let invalid = HeaderValue::from_bytes(&[0xff]).unwrap();
        assert_eq!(check_local_headers(&headers), Err("Forbidden host"));
        headers.insert(header::HOST, invalid.clone());
        assert_eq!(check_local_headers(&headers), Err("Forbidden host"));
        headers.insert(header::HOST, HeaderValue::from_static("localhost:4747"));
        assert!(check_local_headers(&headers).is_ok());
        headers.insert(header::ORIGIN, invalid.clone());
        assert_eq!(check_local_headers(&headers), Err("Forbidden origin"));
        headers.insert(header::ORIGIN, HeaderValue::from_static("http://localhost:4747"));
        assert!(check_local_headers(&headers).is_ok());
        headers.append(header::ORIGIN, invalid);
        assert_eq!(check_local_headers(&headers), Err("Forbidden origin"));
    }

    #[test]
    fn framing_is_limited_to_same_origin_without_weakening_existing_policies() {
        let csp = |v| (header::CONTENT_SECURITY_POLICY, v);
        for (init, xfo, policies) in [
            (None, "SAMEORIGIN", vec!["frame-ancestors 'self'"]),
            (Some(csp("default-src 'none'; sandbox")), "SAMEORIGIN", vec!["default-src 'none'; sandbox", "frame-ancestors 'self'"]),
            (Some(csp("default-src 'none'; Frame-Ancestors 'none'")), "SAMEORIGIN", vec!["default-src 'none'; Frame-Ancestors 'none'"]),
            (Some((header::X_FRAME_OPTIONS, "DENY")), "DENY", vec!["frame-ancestors 'self'"]),
        ] {
            let mut headers = HeaderMap::new();
            if let Some((name, value)) = init { headers.insert(name, HeaderValue::from_static(value)); }
            restrict_framing_to_same_origin(&mut headers);
            assert!(headers.get_all(header::X_FRAME_OPTIONS).iter().eq([xfo]));
            assert!(headers.get_all(header::CONTENT_SECURITY_POLICY).iter().eq(policies));
        }
    }

    #[tokio::test]
    async fn session_done_applies_at_startup_and_only_after_successful_settings_saves() {
        let alerts = Arc::new(harness::mobile_alerts::MobileAlertBus::default());
        let mut store = Store::test_fixture(PersistedStore {
            notifications: NotificationSettings { session_done: false, ..Default::default() },
            ..Default::default()
        });
        let bus = alerts.clone();
        store.bind_session_done(move |enabled| bus.set_session_done_enabled(enabled));
        assert!(!alerts.session_done_enabled());
        for (enabled, session_done, expected) in [(true, true, true), (false, true, false), (true, false, false)] {
            store.update_notifications(NotificationSettings { enabled, session_done, ..Default::default() }).await.unwrap();
            assert_eq!(alerts.session_done_enabled(), expected);
        }
        std::fs::remove_file(store.store_path()).unwrap();
        std::fs::create_dir(store.store_path()).unwrap();
        assert!(store.update_notifications(NotificationSettings::default()).await.is_err());
        assert!(!alerts.session_done_enabled());
        std::fs::remove_dir(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn api_credit_pin_errors_have_localized_http_responses() {
        use store::{ActivateApiCreditError::*, ApiCreditPinReason::*};
        for (err, lang, status, message) in [
            (Ineligible(NoAllowance), "en", StatusCode::CONFLICT, "This account has no monthly free API credits."),
            (Ineligible(NoAllowance), "ko", StatusCode::CONFLICT, "월간 무료 API 크레딧이 없는 계정입니다."),
            (NotFound, "en", StatusCode::NOT_FOUND, "Account not found."),
            (NotFound, "ko", StatusCode::NOT_FOUND, "계정을 찾을 수 없습니다."),
        ] {
            let response = api_credit_pin_error(err, lang);
            assert_eq!(response.status(), status);
            let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), json!({"error": message}));
        }
    }

    #[test]
    fn concurrent_billing_edits_keep_omitted_fields_and_honor_clears() {
        let mut b = BillingInfo {
            renewal_source: Some("api".into()), renewal_day: Some(12), next_renewal_date: Some("2028-03-12".into()),
            currency: Some("KRW".into()), extra_credits_is_prepaid: true, ..Default::default()
        };
        for patch in [json!({"country":"KR"}), json!({"monthly_cost":29000, "manual_promo_credits_usd":3})] {
            serde_json::from_value::<PatchAccountReq>(json!({"billing":patch})).unwrap().apply_billing(&mut b);
        }
        assert_eq!((b.country.as_deref(), b.currency.as_deref(), b.monthly_cost), (Some("KR"), Some("KRW"), Some(29000.0)));
        assert!(b.extra_credits_is_prepaid);
        assert_eq!(b.renewal_source.as_deref(), Some("api"));
        serde_json::from_value::<PatchAccountReq>(json!({"billing":{
            "country":null, "monthly_cost":null, "extra_credits_is_prepaid":false, "next_renewal_date":null
        }})).unwrap().apply_billing(&mut b);
        assert!(b.country.is_none() && b.monthly_cost.is_none() && !b.extra_credits_is_prepaid);
        assert_eq!(b.manual_promo_credits_usd, Some(3.0));
        assert_eq!((b.renewal_day, b.next_renewal_date, b.renewal_source.as_deref()), (Some(12), None, Some("manual")));
    }

    #[test]
    fn replacing_a_key_without_verifying_does_not_advertise_the_previous_models() {
        let mut meta = ApiCreditVaultMeta { has_key: true, spent_usd: 2.5, ..Default::default() };
        for at in [None, Some(Utc::now())] {
            set_key_verification(&mut meta, Some(Utc::now()), vec!["old-model".into()]);
            set_key_verification(&mut meta, at, vec![]);
            assert!(meta.verified_models.is_empty());
            assert_eq!((meta.verified_at, meta.spent_usd), (at, 2.5));
        }
    }

    #[test]
    fn saving_an_open_editor_keeps_a_newer_billing_sync() {
        let mut billing = BillingInfo {
            renewal_source: Some("api".into()), renewal_day: Some(12), next_renewal_date: Some("2028-03-12".into()),
            ..Default::default()
        };
        let save = |b: &mut BillingInfo, body| serde_json::from_value::<PatchAccountReq>(body).unwrap().apply_billing(b);
        for fields in [json!({"renewal_source":"api_anchor", "renewal_day":9}), json!({"renewal_day":null, "next_renewal_date":null})] {
            save(&mut billing, json!({"preserve_renewal_dates":true, "billing":fields}));
            assert_eq!((billing.renewal_source.as_deref(), billing.renewal_day, billing.next_renewal_date.as_deref()), (Some("api"), Some(12), Some("2028-03-12")));
        }
        save(&mut billing, json!({"billing":{"renewal_day":9, "next_renewal_date":null}}));
        assert_eq!((billing.renewal_source.as_deref(), billing.renewal_day, billing.next_renewal_date), (Some("manual"), Some(9), None));
    }

    #[test]
    fn account_patch_uses_only_explicit_renewal_choices_and_resets_even_without_dates() {
        let mut billing = BillingInfo { auto_renew: false, ..Default::default() };
        let patch = |b: &mut BillingInfo, body| serde_json::from_value::<PatchAccountReq>(body).unwrap().apply_billing(b);
        patch(&mut billing, json!({"label":"edited", "billing":{"auto_renew":true, "manual_auto_renew":true}}));
        assert!(!billing.auto_renew && !billing.manual_auto_renew);
        patch(&mut billing, json!({"auto_renew":false, "billing":{"auto_renew":true}}));
        assert!(!billing.auto_renew && !billing.manual_auto_renew);
        patch(&mut billing, json!({"auto_renew":true, "billing":{"auto_renew":false}}));
        assert!(billing.auto_renew && billing.manual_auto_renew);
        patch(&mut billing, json!({"billing":{"manual_auto_renew":false, "auto_renew":false}}));
        assert!(billing.auto_renew && billing.manual_auto_renew);
        patch(&mut billing, json!({"reset_renewal":true}));
        assert!(billing.auto_renew && !billing.manual_auto_renew);

        patch(&mut billing, json!({"auto_renew":false, "billing":{"renewal_day":15, "auto_renew":true}}));
        assert!(!billing.auto_renew && billing.manual_auto_renew && billing.next_renewal_date.is_some());
        patch(&mut billing, json!({"billing":{}}));
        assert!(!billing.auto_renew && billing.manual_auto_renew);
        patch(&mut billing, json!({"reset_renewal":true, "billing":{"renewal_day":12, "next_renewal_date":"2027-01-12",
            "renewal_source":"manual", "manual_auto_renew":true, "monthly_cost":20}}));
        assert_eq!((billing.renewal_day, billing.next_renewal_date.as_deref(), billing.renewal_source.as_deref()), (None, None, None));
        assert!(!billing.auto_renew && !billing.manual_auto_renew);
        assert_eq!(billing.monthly_cost, Some(20.0));
        billing.sync_auto_renew(true, false);
        assert!(billing.auto_renew);
    }

    #[tokio::test]
    async fn auto_renew_edits_keep_the_provider_date_live() {
        for (provider, source) in [(ProviderKind::Codex, "api"), (ProviderKind::Claude, "api_anchor")] {
            let mut acc = account("renewal", provider);
            acc.billing.renewal_source = Some(source.into());
            acc.billing.renewal_day = Some(5);
            let mut synced = acc.clone();
            acc.billing.apply_edit(Some(false), None);
            let end = acc.billing.next_renewal_date.clone().unwrap();
            assert_eq!(acc.billing.renewal_source.as_deref(), Some(source));
            assert!(!acc.billing.auto_renew);

            let store = Store::test_fixture(PersistedStore { accounts: vec![acc], ..Default::default() });
            synced.billing.renewal_day = Some(28);
            let mut merged = store.merge_sync_result_guarded(&synced, None, true).await.unwrap().unwrap();
            assert_eq!((merged.billing.renewal_day, merged.billing.auto_renew), (Some(28), false));
            assert_eq!(merged.billing.next_renewal_date, Some(end));

            let edit = BillingInfo { renewal_day: Some(28), next_renewal_date: merged.billing.next_renewal_date.clone(), ..Default::default() };
            merged.billing.apply_edit(Some(true), Some(edit));
            assert_eq!(merged.billing.renewal_source.as_deref(), Some(source));
            assert!(apply_billing_renewal(&mut merged, false, 7, "2027-01-07", false, "api"));
            assert_eq!((merged.billing.renewal_day, merged.billing.auto_renew), (Some(7), true));
            let edit = BillingInfo { renewal_day: Some(10), ..Default::default() };
            merged.billing.apply_edit(None, Some(edit));
            assert_eq!(merged.billing.renewal_source.as_deref(), Some("manual"));
            assert!(!apply_billing_renewal(&mut merged, false, 7, "2027-01-07", false, "api"));
            merged.billing.reset_renewal();
            assert!(apply_billing_renewal(&mut merged, false, 7, "2027-01-07", false, "api"));
            assert!(!merged.billing.auto_renew);
            std::fs::remove_file(store.store_path()).unwrap();
        }
    }

    #[tokio::test]
    async fn billing_matches_report_the_saved_renewal_choice_until_interactive_sync() {
        for provider in [ProviderKind::Claude, ProviderKind::Antigravity] {
            let mut acc = account("billing", provider);
            acc.billing.apply_edit(Some(false), None);
            for interactive in [false, true] {
                let request = json!({
                    "detected_email": acc.email, "force_override_manual": interactive,
                    "subscription_json": {"renews_at": "2027-01-15"},
                    "rows": ["Google One\nGoogle AI Ultra (30 TB)\nNext payment: ₩300,000 on Jan 15, 2027\nManage"]
                });
                let (res, applied) = if provider == ProviderKind::Claude {
                    serde_json::from_value::<ClaudeBillingParseReq>(request).unwrap().apply(&mut acc)
                } else {
                    serde_json::from_value::<GoogleBillingParseReq>(request).unwrap().apply(&mut acc)
                };
                assert!(applied);
                let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
                let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(reply["auto_renew"], acc.billing.auto_renew);
                assert_eq!((acc.billing.auto_renew, acc.billing.manual_auto_renew), (interactive, !interactive));
            }
        }
    }

    #[tokio::test]
    async fn claude_web_billing_poll_persists_only_an_authorized_match() {
        use axum::body::to_bytes;
        use serde_json::Value;

        let mut acc = account("test-claude", ProviderKind::Claude);
        acc.email = Some("owner@example.test".into());
        acc.billing.renewal_source = Some("manual".into());
        acc.billing.renewal_day = Some(15);
        let store = Store::test_fixture(PersistedStore { accounts: vec![acc.clone()], ..Default::default() });
        let poll = async |request: Value| {
            let req: ClaudeBillingParseReq = serde_json::from_value(request).unwrap();
            store.update_account_if_changed(&acc.id, |a| req.apply(a)).await.unwrap().unwrap()
        };
        let body = async |r: Resp| {
            assert_eq!(r.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(&to_bytes(r.into_body(), 4096).await.unwrap()).unwrap()
        };
        let mut req = json!({"subscription_json": {"ends_at": "2026-12-28", "tier": "Max"}});
        assert_eq!(body(poll(req.clone()).await).await, json!({"status": "not_found"}));
        req["detected_email"] = json!("other@example.test");
        assert_eq!(body(poll(req.clone()).await).await["status"], "email_mismatch");
        req["detected_email"] = json!("owner@example.test");
        let mut expected = json!({
            "status": "matched", "account_id": acc.id, "next_renewal_date": "2026-12-28",
            "renewal_day": 28, "auto_renew": true, "plan_title": "Max", "renewal_source": "claude_web"
        });
        assert_eq!(body(poll(req.clone()).await).await, expected);
        assert_eq!(store.account_by_id(&acc.id).await.unwrap().billing.renewal_day, Some(15));
        assert!(!store.store_path().exists());
        req["force_override_manual"] = json!(true);
        expected["auto_renew"] = json!(false);
        assert_eq!(body(poll(req.clone()).await).await, expected);
        let persisted: PersistedStore = serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap();
        let b = &persisted.accounts[0].billing;
        assert_eq!((b.renewal_source.as_deref(), b.renewal_day, b.next_renewal_date.as_deref(), b.auto_renew), (Some("claude_web"), Some(28), Some("2026-12-28"), false));
        store.update_account(&acc.id, |a| a.provider = ProviderKind::Codex).await.unwrap();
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

    #[test]
    fn telegram_resolves_exact_ids_before_unique_prefixes_across_all_three_providers() {
        let mut disabled = account("key-disabled", ProviderKind::Codex);
        disabled.enabled = false;
        let mut unsaved = account("key-local", ProviderKind::Antigravity);
        unsaved.credentials = None;
        let accounts = [account("key-long", ProviderKind::Claude), account("key", ProviderKind::Codex), disabled, account("key-longer", ProviderKind::Antigravity), unsaved];
        assert_eq!(resolve_telegram_switch(&accounts, "key", false).unwrap().id, "key");
        assert_eq!(resolve_telegram_switch(&accounts, "key-long", false).unwrap().id, "key-long");
        for k in ["key-longe", "key-longer"] {
            assert_eq!(resolve_telegram_switch(&accounts, k, true).unwrap().id, "key-longer");
        }
        assert!(resolve_telegram_switch(&accounts, "key-longe", false).is_err());
        assert!(resolve_telegram_switch(&accounts, "ke", true).unwrap_err().contains("여러"));
        let mut twins = [account("one-long-id-B", ProviderKind::Codex), account("one-long-id-C", ProviderKind::Codex)];
        twins[0].enabled = false;
        assert!(resolve_telegram_switch(&twins, "one-long-id", true).unwrap_err().contains("여러"), "the button may have meant the disabled one");
        assert!(resolve_telegram_switch(&twins[..1], "one-long-id", true).is_err());
        for k in ["key-l", "key-d", "key-local", ""] {
            assert!(resolve_telegram_switch(&accounts, k, false).is_err());
        }
    }

    #[tokio::test]
    async fn concurrent_telegram_edits_keep_both_switches_and_only_the_current_chat_label() {
        let cfg = TelegramSettings { chat_id: Some(42), chat_label: Some("@old".into()), ..Default::default() };
        let store = Store::test_fixture(PersistedStore { telegram: cfg, ..Default::default() });
        let pairing = Mutex::new(false);
        let nonce = RwLock::new(None);
        let save = |body| save_telegram_settings_patch(&store, &pairing, &nonce, serde_json::from_value(body).unwrap());
        let (a, b) = tokio::join!(biased;
            save(json!({"allow_remote_commands":false})),
            save(json!({"notify_sessions":false})),
        );
        a.unwrap();
        b.unwrap();
        let saved = store.telegram_settings().await;
        assert!(!saved.allow_remote_commands && !saved.notify_sessions);
        assert_eq!(saved.chat_label.as_deref(), Some("@old"));
        let next = save(json!({"chat_id":123456})).await.unwrap();
        assert_eq!(next.chat_label.as_deref(), Some("Chat 12•••56"));
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn telegram_pairing_finishes_only_after_the_chat_is_saved() {
        let cfg = TelegramSettings { bot_token: Some("fixture".into()), ..Default::default() };
        let store = Store::test_fixture(PersistedStore { telegram: cfg.clone(), ..Default::default() });
        let pairing = Mutex::new(true);
        let nonce = RwLock::new(Some(("pending".into(), Utc::now() + chrono::Duration::minutes(10))));
        let finish = || save_telegram_settings_patch(&store, &pairing, &nonce, serde_json::from_value(json!({"chat_id":42})).unwrap());
        std::fs::create_dir(store.store_path()).unwrap();
        assert!(finish().await.is_err());
        assert!(store.telegram_settings().await.chat_id.is_none());
        assert!(*pairing.lock().await && nonce.read().await.is_some());
        std::fs::remove_dir(store.store_path()).unwrap();
        assert_eq!(finish().await.unwrap().chat_id, Some(42));
        assert!(!*pairing.lock().await && nonce.read().await.is_none());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn multibyte_callback_prefixes_never_alias_an_exact_account_id() {
        let long_id = "계정".repeat(12);
        let callback = telegram_switch_callback(&long_id);
        assert!(callback.len() <= 64);
        let prefix = callback.strip_prefix("cb:swp:").unwrap();
        let accounts = [account(prefix, ProviderKind::Claude), account(&long_id, ProviderKind::Codex)];
        assert!(resolve_telegram_switch(&accounts, prefix, true).unwrap_err().contains("여러"));
        assert_eq!(resolve_telegram_switch(&accounts, prefix, false).unwrap().id, prefix);
    }

    #[test]
    fn discovery_recognizes_oauth_before_reusing_the_local_default_id() {
        let mut local = account("claude-local-default", ProviderKind::Claude);
        local.source = AccountSource::LocalAuto;
        let mut oauth = account("claude-oauth-test", ProviderKind::Claude);
        oauth.source = AccountSource::LocalAuto;
        let rows = [local, oauth];
        let identity = |org: Option<&str>, email: Option<&str>| providers::claude::ActiveLocalIdentity {
            org_uuid: org.map(str::to_owned), email: email.map(str::to_owned), account_uuid: None,
        };
        for active in [identity(Some("org"), None), identity(None, Some("USER@example.test"))] {
            assert_eq!(rows.iter().find(|r| matches_claude_oauth(r, &active)).unwrap().id, "claude-oauth-test");
        }
        assert!(!matches_claude_oauth(&rows[1], &identity(Some(" "), None)));
        for active in [identity(Some("org"), Some("other@example.test")), identity(Some("other"), Some("user@example.test"))] {
            assert!(!matches_claude_oauth(&rows[1], &active));
            let mut found = rows[0].clone();
            found.email = active.email.clone();
            found.credentials.as_mut().unwrap().external_account_id = active.org_uuid.clone();
            assign_claude_local_id(&rows, &mut found, &active);
            assert_ne!(found.id, rows[0].id);
            let mut again = found.clone();
            again.id.clone_from(&rows[0].id);
            assign_claude_local_id(&[rows[0].clone(), found.clone()], &mut again, &active);
            assert_eq!(again.id, found.id);
        }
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
    fn rediscovery_compares_codex_expiry_and_keeps_cached_grants() {
        let mut saved = account("codex-local-ws", ProviderKind::Codex);
        saved.source = AccountSource::LocalAuto;
        saved.credentials = Some(codex_pair(200));
        saved.api_banked_resets.push(credit("grant", "Reset", Utc::now(), "codex_api", None, &[]));
        for expiry in [100, 300] {
            let live = codex_pair(expiry);
            let mut found = account(&saved.id, saved.provider);
            found.source = saved.source;
            found.credentials = Some(AccountCredentials {
                access_token: live.access_token.clone(), external_account_id: live.external_account_id.clone(), ..Default::default()
            });
            prepare_codex_rediscovery(&mut found, &saved);
            providers::codex::pull_active_local_creds(found.credentials.as_mut().unwrap(), live);
            assert_eq!(found.credentials.unwrap().refresh_token, codex_pair(expiry.max(200)).refresh_token);
            assert_eq!(found.api_banked_resets[0].id, "grant");
        }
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
    fn failover_requires_the_original_local_account_but_explicit_switches_do_not() {
        assert!(check_switch_source(Some("depleted"), Some("depleted")).is_ok());
        assert!(check_switch_source(Some("depleted"), Some("manual")).is_err());
        assert!(check_switch_source(Some("depleted"), None).is_err());
        assert!(check_switch_source(None, Some("manual")).is_ok());
        assert!(check_switch_source(None, None).is_ok());
    }

    #[test]
    fn oauth_start_accepts_older_requests_without_a_language() {
        let req: StartOAuthReq = serde_json::from_value(json!({"provider": "codex"})).unwrap();
        assert_eq!(req.lang, None);
    }

    #[tokio::test]
    async fn updater_only_waits_for_recent_pending_oauth_sessions() {
        let oauth = Arc::new(OAuthManager::new());
        let recent = RecentOAuthSessions::default();
        recent.track("missing".into());
        assert!(!recent.has_waiting_session(&oauth));
        let store = Arc::new(Store::test_fixture(PersistedStore::default()));
        let session = oauth.start(ProviderKind::Antigravity, None, None, store, Client::new()).await.unwrap();
        recent.track(session.id);
        assert!(recent.has_waiting_session(&oauth));
        recent.0.lock().unwrap()[0].1 = Instant::now();
        assert!(!recent.has_waiting_session(&oauth));
    }

    #[test]
    fn manual_quota_edits_drop_stale_resets_and_keep_future_or_explicit_ones() {
        let now = Utc::now();
        let future = now + chrono::Duration::days(1);
        let mut acc = account("manual", ProviderKind::Claude);
        acc.source = AccountSource::Manual;
        acc.credentials = None;
        acc.windows = vec![
            qwin("manual-session", "Session (5h)", Some(18_000), 0.0, Some(now - chrono::Duration::minutes(1))),
            qwin("manual-weekly", "Weekly (7d)", Some(604_800), 0.0, Some(future)),
        ];
        let edit = |reset| ManualQuotaOverrides {
            session_remaining: Some(35.0), session_resets_at: None,
            weekly_remaining: Some(60.0), weekly_resets_at: reset,
        };
        edit(None).apply(&mut acc);
        assert_eq!(acc.windows[0].resets_at, None);
        assert_eq!(acc.windows[0].effective_remaining_pct_at(now), Some(35.0));
        assert_eq!(acc.windows[1].resets_at, Some(future));
        edit(Some(now)).apply(&mut acc);
        assert_eq!(acc.windows[1].resets_at, Some(now));
        acc.source = AccountSource::OAuth;
        edit(None).apply(&mut acc);
        assert!(acc.last_synced_at.is_some_and(|t| t >= now));
    }

    #[tokio::test]
    async fn manual_weekly_edits_record_usage_once_without_a_provider_poll() {
        let mut acc = account("manual", ProviderKind::Claude);
        acc.source = AccountSource::Manual;
        acc.credentials = None;
        acc.windows = vec![make_manual_window("manual-weekly", "Weekly (7d)", 604_800, 80.0, Some(Utc::now() + chrono::Duration::days(2)))];
        let mut data = PersistedStore::default();
        store::record_account_usage_delta(&mut data.usage_ledger, &acc, Utc::now());
        // A previous version saved the reading without updating the ledger.
        acc.windows[0].remaining_percent = Some(60.0);
        acc.windows[0].used_percent = Some(40.0);
        data.accounts.push(acc);
        let store = Store::test_fixture(data);
        store.update_account("manual", |a| a.label = "업무".into()).await.unwrap();
        assert!(store.snapshot_arc().await.usage_ledger["manual"].daily_deltas.is_empty());
        for body in [json!({"weekly_remaining":25.0}), json!({"weekly_remaining":25.0})] {
            let edit: PatchAccountReq = serde_json::from_value(body).unwrap();
            store.update_account("manual", |a| edit.quotas.apply(a)).await.unwrap();
        }
        let disk: PersistedStore = serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap();
        let ledger = &disk.usage_ledger["manual"];
        assert_eq!((ledger.seed_used_pct, ledger.last_weekly_used_pct), (20.0, Some(75.0)));
        assert_eq!(ledger.daily_deltas.len(), 1);
        assert_eq!(ledger.daily_deltas[0].used_pct_delta, 55.0);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    fn codex_pair(exp: i64) -> AccountCredentials {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let jwt = |claims: serde_json::Value| format!("test.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        AccountCredentials {
            external_account_id: Some("ws".into()), id_token: Some(jwt(json!({"email":"User@example.test"}))),
            access_token: Some(jwt(json!({"exp":exp}))), refresh_token: Some(format!("refresh-{exp}")), ..Default::default()
        }
    }

    #[test]
    fn outgoing_codex_merge_uses_access_token_expiry() {
        let mut row = account("codex-oauth-ws", ProviderKind::Codex);
        row.credentials = Some(codex_pair(200));
        merge_live_credentials(&mut row, codex_pair(100));
        assert_eq!(row.credentials, Some(codex_pair(200)));
        merge_live_credentials(&mut row, codex_pair(300));
        assert_eq!(row.credentials, Some(AccountCredentials { expires_at: Some(300), ..codex_pair(300) }));
    }

    #[tokio::test]
    async fn codex_switch_cannot_discard_another_workspace_members_login() {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut saved = account("codex-oauth-ws", ProviderKind::Codex);
        saved.credentials = Some(codex_pair(100));
        let store = Store::test_fixture(PersistedStore { accounts: vec![saved.clone()], ..Default::default() });
        let mut live = codex_pair(200);
        let claims = URL_SAFE_NO_PAD.encode(json!({"email":"other@example.test"}).to_string());
        live.id_token = Some(format!("test.{claims}.sig"));
        assert_eq!(preserve_outgoing_codex_login(&store, &AccountLocks::default(), Some(live)).await.unwrap_err(), CODEX_LOGIN_CONFLICT);
        assert_eq!(store.account_by_id(&saved.id).await.unwrap().credentials, saved.credentials);
        assert_eq!(store.generation(), 0);
    }

    #[tokio::test]
    async fn outgoing_codex_login_is_saved_once_per_workspace_until_removed() {
        let store = Store::test_fixture(PersistedStore::default());
        let locks = AccountLocks::default();
        let save = |pair| preserve_outgoing_codex_login(&store, &locks, Some(pair));
        save(AccountCredentials { external_account_id: None, ..codex_pair(50) }).await.unwrap();
        assert_eq!(store.generation(), 0);
        std::fs::create_dir(store.store_path()).unwrap();
        assert!(save(codex_pair(100)).await.is_err());
        assert!(store.snapshot_arc().await.accounts.is_empty());
        std::fs::remove_dir(store.store_path()).unwrap();
        save(codex_pair(100)).await.unwrap();
        let id = "codex-local-ws";
        let row = store.account_by_id(id).await.unwrap();
        assert_eq!(row.source, AccountSource::LocalAuto);
        assert_eq!((row.email.as_deref(), row.label.as_str()), (Some("User@example.test"), "User@example.test"));
        assert_eq!(row.credentials, Some(codex_pair(100)));
        save(codex_pair(200)).await.unwrap();
        assert_eq!(store.snapshot_arc().await.accounts.len(), 1);
        assert_eq!(store.account_by_id(id).await.unwrap().credentials, Some(AccountCredentials { expires_at: Some(200), ..codex_pair(200) }));
        assert!(store.delete_account(id).await.unwrap());
        save(codex_pair(300)).await.unwrap();
        assert!(store.snapshot_arc().await.accounts.is_empty());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn outgoing_login_does_not_restore_a_removed_account() {
        for (provider, external_id, email) in [
            (ProviderKind::Claude, Some("org"), None),
            (ProviderKind::Antigravity, None, Some("user@example.test")),
        ] {
            let mut data = PersistedStore::default();
            data.record_removed_login(provider, external_id, email, Utc::now());
            let store = Store::test_fixture(data);
            let live = account("removed", provider).credentials.unwrap();
            let saved = preserve_outgoing_login(&store, &AccountLocks::default(), provider, email, live, |_| Ok(None)).await.unwrap();
            assert_eq!(saved, None);
            assert!(store.snapshot_arc().await.accounts.is_empty());
            assert!(store.is_removed_login(provider, external_id, email).await);
            assert_eq!(store.generation(), 0);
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

    #[tokio::test]
    async fn sign_in_upgrades_the_local_login_and_keeps_edits_and_history() {
        for provider in [ProviderKind::Codex, ProviderKind::Antigravity, ProviderKind::Claude] {
            let now = Utc::now();
            let old = format!("{}-local-org", provider.as_str());
            let new = format!("{}-oauth-org", provider.as_str());
            let mut local = account(&old, provider);
            local.source = AccountSource::LocalAuto;
            local.email = Some(" USER@example.test ".into());
            local.billing.monthly_cost = Some(42.0);
            local.billing.renewal_source = Some("manual".into());
            local.billing.next_renewal_date = Some("2027-02-01".into());
            local.manual_banked_resets.push(credit("mine", "Saved", now, "manual", None, &[]));
            local.task_tags = vec!["custom".into()];
            local.preferred_browser = Some("firefox".into());
            local.native_app_note = Some("Keep".into());
            local.claimed_perks = vec!["perk".into()];
            local.windows = vec![qwin("seven_day", "Weekly", Some(604800), 80.0, None)];
            if provider == ProviderKind::Antigravity { local.credentials.as_mut().unwrap().external_account_id = None; }
            let mut data = PersistedStore::default();
            store::record_account_usage_delta(&mut data.usage_ledger, &local, now);
            local.enabled = false;
            data.accounts.push(local);
            let store = Store::test_fixture(data);
            let mut synced = account(&new, provider);
            synced.label = "User@example.test".into();
            synced.billing.renewal_source = Some("api".into());
            synced.billing.next_renewal_date = Some("2027-02-22".into());
            synced.windows = vec![qwin("seven_day", "Weekly", Some(604800), 55.0, None)];
            synced.credentials.as_mut().unwrap().refresh_token = Some("new-refresh".into());
            let (saved, removed) = store.save_oauth_account(synced, false).await.unwrap();
            let snap = store.snapshot_arc().await;
            assert_eq!(store.generation(), 1);
            assert_eq!(removed, [old]);
            assert_eq!(snap.accounts.len(), 1);
            assert_eq!((&snap.accounts[0].id, saved.source), (&new, AccountSource::OAuth));
            assert_eq!(saved.credentials.unwrap().refresh_token.as_deref(), Some("new-refresh"));
            assert_eq!(saved.windows[0].remaining_percent, Some(55.0));
            assert_eq!((saved.label.as_str(), saved.enabled), ("Work", false));
            assert_eq!((saved.billing.monthly_cost, saved.billing.next_renewal_date.as_deref()), (Some(42.0), Some("2027-02-01")));
            assert_eq!(saved.manual_banked_resets[0].id, "mine");
            assert_eq!(saved.task_tags, ["custom"]);
            assert_eq!(saved.claimed_perks, ["perk"]);
            assert_eq!((saved.preferred_browser.as_deref(), saved.native_app_note.as_deref()), (Some("firefox"), Some("Keep")));
            assert_eq!(snap.usage_ledger.len(), 1);
            assert_eq!(snap.usage_ledger[&new].seed_used_pct, 20.0);
            if provider == ProviderKind::Antigravity {
                assert_eq!(outgoing_antigravity_owner(&snap.accounts, Some("user@example.test")).unwrap(), Some(new));
            }
            std::fs::remove_file(store.store_path()).unwrap();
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
        assert_eq!(outgoing_antigravity_owner(&[rpc, owner], Some("USER@example.test")).unwrap().as_deref(), Some("owner"));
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
        acc.last_error = Some("HTTP 401".into());
        merge_live_credentials(&mut acc, live);
        assert!(acc.last_error.is_none());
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
        for e in ["HTTP 401", "HTTP 403", "토큰 파싱 오류", "REFRESH failed", "Unauthorized"] {
            assert!(is_auth_error(e));
        }
        for t in [
            "HTTP 429",
            "Claude 토큰 갱신 거부 (HTTP 429 Too Many Requests)",
            "Claude 토큰 갱신 서버 응답 시간이 초과되었습니다 — 인터넷 연결 또는 VPN 상태를 확인해 주세요.",
            "Claude 토큰 갱신 서버에 연결할 수 없습니다",
        ] {
            assert!(!is_auth_error(t), "unexpected auth error: {t}");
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
        assert_eq!((merged.refresh_token.as_deref(), merged.access_token.as_deref(), &merged.external_account_id),
            (Some("rotated"), Some("rotated-access"), &saved.external_account_id));
    }

    #[tokio::test]
    async fn codex_switch_stops_if_the_target_is_disabled_or_gone_after_refresh() {
        let acc = account("target", ProviderKind::Codex);
        let store = Store::test_fixture(PersistedStore { accounts: vec![acc.clone()], ..Default::default() });
        let refresh = async || store.merge_sync_result_guarded(&acc, acc.credentials.as_ref(), true).await.unwrap()
            .is_some_and(|a| validate_switch_target(&a, ProviderKind::Codex).is_ok());
        assert!(refresh().await);
        store.update_account(&acc.id, |a| a.enabled = false).await.unwrap();
        assert!(!refresh().await);
        store.delete_account(&acc.id).await.unwrap();
        assert!(!refresh().await);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn antigravity_target_requires_an_enabled_antigravity_account_with_credentials() {
        let p = ProviderKind::Antigravity;
        let mut acc = account("target", p);
        assert!(validate_switch_target(&acc, p).is_ok());
        assert!(validate_switch_target(&account("other", ProviderKind::Codex), p).is_err());
        acc.enabled = false;
        assert!(validate_switch_target(&acc, p).is_err());
        acc.enabled = true;
        acc.credentials = None;
        assert!(validate_switch_target(&acc, p).is_err());
        acc.credentials = Some(AccountCredentials::default());
        let store = Store::test_fixture(PersistedStore { accounts: vec![acc], ..Default::default() });
        let (client, locks) = (Client::new(), AccountLocks::default());
        let manual = || sync_switch_target(&store, &client, &locks, "target", p, true);
        std::fs::create_dir(store.store_path()).unwrap();
        assert_ne!(manual().await.unwrap_err(), "login_rejected", "the failed save must stop activation");
        std::fs::remove_dir(store.store_path()).unwrap();
        assert_eq!(manual().await.unwrap_err(), "login_rejected");
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn manual_deadline_only_limits_the_usage_probe() {
        let mut a = account("target", ProviderKind::Codex);
        a.credentials.as_mut().unwrap().expires_at = Some(Utc::now().timestamp() + 3600);
        for rejected in [false, true] {
            let mut calls = Vec::new();
            refresh_switch_target(&mut a, tokio::time::Instant::now() + Duration::from_millis(10), |a, rotate| {
                calls.push(rotate);
                Box::pin(async move {
                    if !rejected || rotate { tokio::time::sleep(Duration::from_millis(30)).await; }
                    a.last_error = (!rotate).then(|| "HTTP 401".into());
                })
            }).await;
            assert_eq!(calls, if rejected { vec![false, true] } else { vec![false] });
            assert_eq!(a.last_error.as_deref(), (!rejected).then_some("timeout"));
        }
    }

    #[tokio::test]
    async fn failed_spare_checks_are_spaced_but_regular_refreshes_are_not() {
        let mut a = account("failed", ProviderKind::Claude);
        a.source = AccountSource::Manual;
        a.credentials = None;
        a.last_error = Some("timeout".into());
        let start = (tokio::time::Instant::now(), Utc::now() - chrono::Duration::minutes(2));
        let attempts = StdMutex::new(HashMap::from([(a.id.clone(), start)]));
        let store = Store::test_fixture(PersistedStore::default());
        for (mode, extra) in [(providers::SyncMode::Reset, true), (providers::SyncMode::Auto, true), (providers::SyncMode::Auto, false)] {
            sync_locked(&store, &Client::new(), &attempts, a.clone(), mode, false, extra).await;
            assert_eq!(attempts.lock().unwrap()[&a.id] == start, extra);
        }
    }

    #[test]
    fn overage_polling_only_accelerates_overage_accounts_and_caps_claude_at_5m() {
        let t0 = tokio::time::Instant::now();
        let w0 = DateTime::parse_from_rfc3339("2026-12-09T02:00:00Z").unwrap().with_timezone(&Utc);
        let mut codex_ov = account("codex-overage", ProviderKind::Codex);
        codex_ov.extra_credits_balance = Some(27_949.0);
        codex_ov.windows.push(qwin("codex-primary", "Weekly (7d)", Some(604_800), 6.0, None));
        let mut claude_norm = account("claude-normal", ProviderKind::Claude);
        claude_norm.windows.push(qwin("five_hour", "Session (5h)", Some(18_000), 0.0, None));
        let mut claude_ov = account("claude-overage", ProviderKind::Claude);
        claude_ov.extra_credits_balance = Some(20.0);
        claude_ov.windows.push(qwin("seven_day", "Weekly (7d)", Some(604_800), 10.0, None));

        let accounts = vec![codex_ov, claude_norm, claude_ov];
        let mut attempts = HashMap::new();
        assert!(select_due_overage_account_ids(&accounts, None, None, &attempts, (t0, w0), (t0 + Duration::from_secs(60), w0 + chrono::Duration::seconds(60))).is_empty());
        let at_2m = (t0 + Duration::from_secs(120), w0 + chrono::Duration::seconds(120));
        assert_eq!(select_due_overage_account_ids(&accounts, None, None, &attempts, (t0, w0), at_2m), vec!["codex-overage"]);
        attempts.insert("codex-overage".into(), at_2m);
        let at_5m = (t0 + Duration::from_secs(300), w0 + chrono::Duration::seconds(300));
        assert_eq!(select_due_overage_account_ids(&accounts, None, None, &attempts, (t0, w0), at_5m), vec!["codex-overage", "claude-overage"]);
        assert!(is_interval_elapsed(t0, w0, Duration::from_secs(1800), t0 + Duration::from_secs(10), w0 + chrono::Duration::hours(3)));
        assert!(is_interval_elapsed(t0, w0, Duration::from_secs(1800), t0 + Duration::from_secs(1800), w0 - chrono::Duration::hours(1)));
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
        claude.last_error = Some("Claude API HTTP 429 Too Many Requests".into());
        assert!(!is_fresh_for_auto_sync(&claude, now) && !is_just_synced_cleanly(&claude, now) && is_auto_start_blocked_by_error(claude.last_error.as_deref()));
        claude.last_error = None;
        claude.last_synced_at = Some(now - chrono::Duration::seconds(95));
        assert!(!is_fresh_for_auto_sync(&claude, now));

        let mut codex = account("codex-a", ProviderKind::Codex);
        codex.last_synced_at = Some(now - chrono::Duration::seconds(10));
        assert!(is_fresh_for_auto_sync(&codex, now));
        codex.last_synced_at = Some(now - chrono::Duration::seconds(25));
        assert!(!is_fresh_for_auto_sync(&codex, now));

        let read_at = now - chrono::Duration::seconds(3);
        let mut updated = account("claude-b", ProviderKind::Claude);
        updated.last_synced_at = Some(now - chrono::Duration::seconds(1));
        updated.windows.push(qwin("five_hour", "Session (5h)", Some(18_000), 100.0, Some(now + chrono::Duration::hours(5))));
        assert!(!should_run_reset_sync_after_grace(&updated, read_at, now));
        updated.windows[0].resets_at = Some(now - chrono::Duration::seconds(5));
        assert!(should_run_reset_sync_after_grace(&updated, read_at, now));

        for (prev, err, exp) in [
            (0, "HTTP 500", (2, 1)), (1, "HTTP 500", (5, 2)), (2, "HTTP 500", (15, 3)),
            (3, "HTTP 500", (30, 4)), (4, "HTTP 500", (60, 5)), (0, "Claude 5h 시동 거부 (HTTP 401)", (60, 1)),
        ] {
            assert_eq!(auto_start_error_backoff_mins(prev, err), exp);
        }
        assert!(is_rate_limit_error("Claude API HTTP 429 Too Many Requests"));
        assert!(!is_rate_limit_error("Claude API HTTP 401 Unauthorized"));
    }

    #[tokio::test]
    async fn inflight_sync_coalesces_concurrent_callers_and_cleans_up_on_drop() {
        let inflight = Arc::new(InflightSyncs::default());
        let InflightSlot::Leader(tx, guard) = inflight.acquire_or_join("acc-1") else { panic!("first caller must be leader") };
        let InflightSlot::Joined(mut joined_rx) = inflight.acquire_or_join("acc-1") else { panic!("second caller must join") };
        let sample = account("acc-1", ProviderKind::Claude);
        drop(guard);
        let _ = tx.send(Some((providers::SyncMode::Auto, true, Some(sample))));
        let (mode, attempted, received) = joined_rx.wait_for(|v| v.is_some()).await.unwrap().clone().unwrap();
        assert_eq!((mode, attempted, received.as_ref().map(|a| a.id.as_str())), (providers::SyncMode::Auto, true, Some("acc-1")));
        assert!(sync_mode_rank(providers::SyncMode::Manual) > sync_mode_rank(providers::SyncMode::Reset));
        assert!(sync_mode_rank(providers::SyncMode::Reset) > sync_mode_rank(providers::SyncMode::Auto));
        assert!(matches!(inflight.acquire_or_join("acc-1"), InflightSlot::Leader(_, _)));
    }

    #[tokio::test]
    async fn automatic_requests_recheck_main_and_provider_switches() {
        let provider = ProviderKind::Claude;
        for (enabled, claude) in [(false, true), (true, false)] {
            let store = Store::test_fixture(PersistedStore::default());
            assert!(start_5h_allowed(&store, provider, &Start5hTrigger::Automatic).await);
            assert!(auto_redeem_allowed(&store, provider).await);
            store.update_auto_start_5h(AutoStart5hSettings { enabled, claude, ..Default::default() }).await.unwrap();
            store.update_auto_redeem_banked(AutoRedeemBankedSettings { enabled, claude, ..Default::default() }).await.unwrap();
            assert!(!start_5h_allowed(&store, provider, &Start5hTrigger::Automatic).await);
            assert!(!auto_redeem_allowed(&store, provider).await);
            assert!(start_5h_allowed(&store, provider, &Start5hTrigger::Manual).await);
            let _ = std::fs::remove_file(store.store_path());
        }
    }

    #[test]
    fn missing_auto_redeem_credit_settles_once_from_synced_usage() {
        let now = Utc::now();
        let exp = now + chrono::Duration::minutes(2);
        let retry_after = now + chrono::Duration::seconds(30);
        let mut acc = account("codex-a", ProviderKind::Codex);
        acc.windows = vec![qwin("weekly", "Weekly", Some(604_800), 60.0, None)];
        let grant = credit("grant-a", "Reset", exp, "codex_api", None, &[]);
        let key = auto_redeem_credit_key(&acc, &grant).unwrap();
        let attempt = AutoRedeemAttempt::RetryAfter {
            retry_after, attempts: 1, expires_at: exp,
            pending: Box::new(PendingRedeem {
                account_id: acc.id.clone(), account_label: acc.label.clone(), credit: grant.clone(),
                used_windows: credit_redeemable_usage_windows(&acc, &grant), mins_left: 2,
            }),
        };
        acc.api_banked_resets.push(grant.clone());
        assert!(attempt.settlement_if_gone(&key, &acc, true, now).is_none());
        acc.api_banked_resets.clear();
        acc.last_error = Some("sync failed".into());
        assert!(attempt.settlement_if_gone(&key, &acc, true, now).is_none());
        acc.last_error = None;
        acc.last_synced_at = Some(now);
        let (skipped, alert) = attempt.settlement_if_gone(&key, &acc, true, now).unwrap();
        assert_eq!(skipped.outcome, "skipped");
        assert!(alert.is_none() && skipped.error.is_none());
        let (missed, alert) = attempt.settlement_if_gone(&key, &acc, true, exp + chrono::Duration::seconds(1)).unwrap();
        assert_eq!(missed.outcome, "missed");
        assert!(alert.is_some());
        let (switched_off, alert) = attempt.settlement_if_gone(&key, &acc, false, exp).unwrap();
        assert!(switched_off.outcome == "skipped" && alert.is_none());

        acc.windows[0] = qwin("weekly", "Weekly", Some(604_800), 100.0, None);
        let mut states = HashMap::new();
        defer_redeem(&mut states, key.clone(), retry_after, 0, exp, &acc, &grant);
        assert_eq!(states[&key].settlement_if_gone(&key, &acc, true, now).unwrap().0.outcome, "skipped");
        assert_eq!(states[&key].settlement_if_gone(&key, &acc, true, exp).unwrap().0.outcome, "missed");
        // The pass reports an expired pending reset, so the timer alerts must not announce it as well.
        assert!(redeem_keys_without_expiry_alert(&states, now).is_empty());
        assert!(redeem_keys_without_expiry_alert(&states, exp).contains(&key));
        states.insert(key.clone(), attempt);
        defer_redeem(&mut states, key.clone(), retry_after, 0, exp, &acc, &grant);
        assert_eq!(states[&key].attempts(), 0);
        let store = PersistedStore { accounts: vec![acc], ..Default::default() };
        assert!(has_any_due_auto_redeem(&store, &states, now));
        let (record, alert) = states.get_mut(&key).unwrap().settle_if_gone(&key, &store.accounts[0], true, now).unwrap();
        assert_eq!(record.outcome, "redeemed");
        assert_eq!(record.detail_en.as_deref(), Some("Weekly 40% used → reset"));
        assert!(alert.unwrap().1.contains("리셋권 자동 사용 완료"));
        assert!(!has_any_due_auto_redeem(&store, &states, now));
        assert!(states.get_mut(&key).unwrap().settle_if_gone(&key, &store.accounts[0], true, now).is_none());
    }

    #[test]
    fn claude_cancellation_limits_auto_redeem_without_moving_the_trigger_earlier() {
        let mut acc = account("ending", ProviderKind::Claude);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some("2026-12-31".into());
        let end = advisor::subscription_end_at(&acc.billing, Utc::now()).unwrap();
        let now = end - chrono::Duration::minutes(1);
        acc.billing.renewal_source = Some("api".into());
        acc.billing.subscription_ends_at = Some(now);
        assert!(spare_subscription_ended(&acc.billing, now));
        assert_eq!(advisor::subscription_end_at(&acc.billing, now), Some(end));
        acc.windows = vec![qwin("seven_day", "Weekly (7d)", Some(604_800), 65.0, Some(end + chrono::Duration::days(5)))];
        acc.api_banked_resets = vec![credit("later", "Reset", end + chrono::Duration::minutes(3), "claude_api", Some("grant"), &["seven_day"])];
        let mut store = PersistedStore { accounts: vec![acc], ..Default::default() };
        let mut states = HashMap::new();
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));
        assert_eq!(auto_redeem_status_summary(&store, &states, None, false, "en", now).unwrap().armed_count, 0);
        assert!(!has_any_due_auto_redeem(&store, &states, end));
        let alerts = Notifier::new().evaluate_reset_timers_at(&store.accounts, &[], &store.auto_redeem_banked, &HashSet::new(), &store.notifications, now).0;
        assert!(alerts.iter().any(|(title, _)| title.contains("1분 뒤 만료")));

        store.accounts[0].api_banked_resets[0].expires_at = Some(end + chrono::Duration::minutes(2));
        let summary = auto_redeem_status_summary(&store, &states, None, false, "en", now).unwrap();
        assert_eq!((summary.next_trigger_at, summary.next_expires_at), (Some(now), Some(end)));
        assert!(!has_any_due_auto_redeem(&store, &states, now - chrono::Duration::seconds(1)));
        assert!(has_any_due_auto_redeem(&store, &states, now));
        assert!(!has_any_due_auto_redeem(&store, &states, end));
        let account = &store.accounts[0];
        let credit = &account.api_banked_resets[0];
        let alerts = Notifier::new().evaluate_reset_timers_at(&store.accounts, &[], &store.auto_redeem_banked, &HashSet::new(), &store.notifications, now - chrono::Duration::minutes(1)).0;
        assert!(alerts.iter().any(|(title, body)| title.contains("1분 뒤 자동 사용") && body.contains("1분 전")));
        // A previously scheduled retry now falls outside the shortened subscription.
        defer_redeem(&mut states, auto_redeem_credit_key(account, credit).unwrap(), end, 1, credit.expires_at.unwrap(), account, credit);
        assert_eq!(auto_redeem_status_summary(&store, &states, None, false, "en", now).unwrap().armed_count, 0);
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));
        store.accounts[0].billing.auto_renew = true;
        assert!(has_any_due_auto_redeem(&store, &states, end));
    }

    #[test]
    fn auto_redeem_banked_eligibility_clears_usage_and_keep_awake_rules() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        assert!(store.auto_redeem_banked.enabled && store.auto_redeem_banked.lead_minutes == 3 && store.auto_redeem_banked.claude && store.auto_redeem_banked.codex);

        let mut claude = account("claude-a", ProviderKind::Claude);
        claude.windows = vec![
            qwin("five_hour", "Session (5h)", Some(18_000), 100.0, Some(now + chrono::Duration::hours(4))),
            qwin("seven_day", "Weekly (7d)", Some(604_800), 65.0, Some(now + chrono::Duration::days(5))),
            qwin("claude-fable-weekly", "Fable Weekly", Some(604_800), 100.0, Some(now + chrono::Duration::days(5))),
            qwin("claude-extra-usage", "Extra Usage ($10.00 left)", None, 50.0, None),
        ];
        let fable_only = credit("claude-ce-fable-0-0", "[5h + Fable] Fable reset", now + chrono::Duration::seconds(120), "claude_api", Some("fable-grant"), &["five_hour", "seven_day_overage_included"]);
        assert!(credit_redeemable_usage_windows(&claude, &fable_only).is_empty());

        let full_reset = credit("claude-ce-full-0-0", "[5h + Weekly + Fable] One full limit reset", now + chrono::Duration::seconds(120), "claude_api", Some("full-reset-2611"), &["five_hour", "seven_day", "seven_day_overage_included"]);
        let used = credit_redeemable_usage_windows(&claude, &full_reset);
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].0, "Weekly (7d)");
        assert!((used[0].1 - 35.0).abs() < 0.01);

        let mut shifted = full_reset.clone();
        shifted.id = "claude-ce-full-3-1".into();
        assert_eq!(auto_redeem_credit_key(&claude, &full_reset), auto_redeem_credit_key(&claude, &shifted));

        let mut states = HashMap::new();
        let mut soon = full_reset.clone();
        soon.expires_at = Some(now + chrono::Duration::minutes(20));
        claude.api_banked_resets = vec![soon];
        store.accounts = vec![claude];
        assert!(!has_any_due_auto_redeem(&store, &states, now));
        assert!(should_keep_awake_for_banked_redeem(&store, &states, now));

        store.accounts[0].api_banked_resets[0].expires_at = Some(now + chrono::Duration::minutes(50));
        assert!(should_keep_awake_for_banked_redeem(&store, &states, now));
        store.accounts[0].api_banked_resets[0].expires_at = Some(now + chrono::Duration::minutes(70));
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        let exp_2m = now + chrono::Duration::seconds(120);
        store.accounts[0].api_banked_resets[0].expires_at = Some(exp_2m);
        assert!(has_any_due_auto_redeem(&store, &states, now) && should_keep_awake_for_banked_redeem(&store, &states, now));

        let key = auto_redeem_credit_key(&store.accounts[0], &store.accounts[0].api_banked_resets[0]).unwrap();
        states.insert(key, AutoRedeemAttempt::Finalized { expires_at: exp_2m });
        assert!(!has_any_due_auto_redeem(&store, &states, now) && !should_keep_awake_for_banked_redeem(&store, &states, now));

        states.clear();
        store.accounts[0].api_banked_resets[0].usable_now = Some(false);
        store.accounts[0].api_banked_resets[0].use_requires_limit = Some(true);
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));

        store.accounts[0].api_banked_resets[0].usable_now = Some(true);
        store.accounts[0].api_banked_resets[0].use_requires_limit = Some(false);
        store.auto_redeem_banked.claude = false;
        assert!(!has_any_due_auto_redeem(&store, &states, now) && !should_keep_awake_for_banked_redeem(&store, &states, now));

        let mut codex = account("codex-a", ProviderKind::Codex);
        codex.windows = vec![qwin("codex-primary", "Weekly", Some(604_800), 100.0, Some(now + chrono::Duration::days(3)))];
        let codex_credit = credit("RateLimitResetCredit_abc", "Codex Banked Reset #1", now + chrono::Duration::seconds(150), "codex_api", None, &[]);
        assert!(credit_redeemable_usage_windows(&codex, &codex_credit).is_empty());
        // 0% usage credit must NOT keep the Mac awake (P1 #14)
        codex.api_banked_resets = vec![codex_credit.clone()];
        store.accounts = vec![codex.clone()];
        assert!(!should_keep_awake_for_banked_redeem(&store, &states, now));
        codex.windows[0].remaining_percent = Some(98.5);
        codex.windows[0].used_percent = Some(1.5);
        assert_eq!(credit_redeemable_usage_windows(&codex, &codex_credit).len(), 1);
        store.accounts = vec![codex];
        assert!(has_any_due_auto_redeem(&store, &states, now) && should_keep_awake_for_banked_redeem(&store, &states, now));

        for p in ["현재 사용량이 0% (nothing_to_reset)", "이미 사용된 리셋권입니다.", "Claude 리셋권 발동 거부 (HTTP 403)"] {
            assert!(is_permanent_auto_redeem_error(p));
        }
        for t in ["리셋 쿨다운 중입니다. 잠시 후 다시 시도해 주세요.", "Codex 리셋권 적용 거부 (HTTP 503)", "Claude 리셋권 발동 거부 (HTTP 401)"] {
            assert!(!is_permanent_auto_redeem_error(t));
        }
        assert!(presync_should_fallback(120, Some("network timeout")));
        assert!(presync_should_fallback(600, Some("HTTP 429 Too Many Requests")));
        assert!(presync_should_fallback(600, Some("rate limit exceeded")));
        assert!(!presync_should_fallback(121, Some("network timeout")));
        let recheck = next_recheck_before_expiry(now, now + chrono::Duration::seconds(180)).unwrap();
        assert_eq!((now + chrono::Duration::seconds(180) - recheck).num_seconds(), 45);
        assert!(next_recheck_before_expiry(now, now + chrono::Duration::seconds(45)).is_none());

        let legacy: PersistedStore = serde_json::from_str(r#"{"accounts":[],"promo_events":[]}"#).unwrap();
        assert_eq!(legacy.auto_redeem_banked, AutoRedeemBankedSettings::default());
    }

    #[tokio::test]
    async fn read_cache_serves_bytes_and_304_on_matching_etag() {
        let cache = ReadCache::default();
        let entry = cache.put("dash:en".into(), 7, "application/json", Bytes::from_static(br#"{"ok":true}"#));
        assert!(cache.get("dash:en", 7, Duration::from_secs(10)).is_some());
        assert!(cache.get("dash:en", 8, Duration::from_secs(10)).is_none());

        let resp_200 = respond_cached(entry.clone(), &HeaderMap::new());
        assert_eq!(resp_200.status(), StatusCode::OK);
        let etag = resp_200.headers().get(header::ETAG).unwrap().clone();
        assert_eq!(resp_200.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::IF_NONE_MATCH, etag);
        let resp_304 = respond_cached(entry, &req_headers);
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);
        let body = axum::body::to_bytes(resp_304.into_body(), 1024).await.unwrap();
        assert!(body.is_empty());
    }

    #[test]
    fn auto_redeem_status_summary_and_dashboard_flatten_wire_shape() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        let mut claude = account("claude-1", ProviderKind::Claude);
        claude.label = "Claude Pro".into();
        claude.windows = vec![qwin("seven_day", "Weekly (7d)", Some(604_800), 60.0, Some(now + chrono::Duration::days(3)))];
        let exp = now + chrono::Duration::minutes(25);
        claude.api_banked_resets = vec![credit("c1", "Full Reset", exp, "claude_api", Some("grant-1"), &["seven_day"])];
        store.accounts = vec![claude];

        let states = HashMap::new();
        let last = Some(RedeemAttemptRecord {
            at: now - chrono::Duration::seconds(10),
            outcome: "retrying",
            provider: ProviderKind::Claude,
            account_label: "Claude Pro".into(),
            credit_label: Some("Full Reset".into()),
            detail_ko: Some("Weekly (7d) 40% 사용 → 초기화됨".into()),
            detail_en: Some("Weekly (7d) 40% used → reset".into()),
            error: Some("HTTP 401".into()),
        });
        let summary = auto_redeem_status_summary(&store, &states, last.clone(), true, "en", now).unwrap();
        assert_eq!(summary.armed_count, 1);
        assert!(summary.keep_awake_active && summary.next_usable_now && summary.next_has_usage);
        assert_eq!(summary.next_credit_label.as_deref(), Some("Full Reset"));
        assert_eq!(summary.next_account_label.as_deref(), Some("Claude Pro"));
        assert_eq!(summary.next_provider, Some(ProviderKind::Claude));
        assert_eq!(summary.next_expires_at, Some(exp));
        assert_eq!(summary.next_trigger_at, Some(exp - chrono::Duration::minutes(3)));
        assert_eq!(summary.next_skip_reason, None);
        assert_eq!(summary.last_attempt_outcome.as_deref(), Some("retrying"));
        assert_eq!(summary.last_attempt_error.as_deref(), Some("HTTP 401"));
        assert_eq!(summary.last_attempt_provider, Some(ProviderKind::Claude));
        assert_eq!(summary.last_attempt_account_label.as_deref(), Some("Claude Pro"));
        assert_eq!(summary.last_attempt_credit_label.as_deref(), Some("Full Reset"));
        assert_eq!(summary.last_attempt_detail.as_deref(), Some("Weekly (7d) 40% used → reset"));
        let summary_ko = auto_redeem_status_summary(&store, &states, last, true, "ko", now).unwrap();
        assert_eq!(summary_ko.last_attempt_detail.as_deref(), Some("Weekly (7d) 40% 사용 → 초기화됨"));

        // Verify DashboardOut flattens auto_redeem_status onto the top-level JSON object
        let dash = advisor::build_dashboard(&store, NewsSnapshot::default(), "en");
        let v = serde_json::to_value(DashboardOut { dash, account_store_unavailable: true, auto_redeem_status: Some(summary), auto_failover_status: store.auto_failover_status_summary() }).unwrap();
        assert_eq!(v["account_store_unavailable"], true);
        assert_eq!(v["auto_redeem_status"]["armed_count"], 1);
        assert_eq!(v["auto_redeem_status"]["next_provider"], "claude");
        assert!(v["auto_failover_status"].is_object());

        // 0% usage produces a skip reason
        store.accounts[0].windows[0].remaining_percent = Some(100.0);
        store.accounts[0].windows[0].used_percent = Some(0.0);
        let skip = auto_redeem_status_summary(&store, &states, None, false, "en", now).unwrap();
        assert!(!skip.next_has_usage && skip.next_skip_reason.is_some());

        // Deterministic idempotency UUID per credit_key
        let rid1 = auto_redeem_request_id("codex:acc-1:cr-1:1797114000");
        let rid2 = auto_redeem_request_id("codex:acc-1:cr-1:1797114000");
        let rid_other = auto_redeem_request_id("codex:acc-1:cr-2:1797114000");
        assert_eq!(rid1, rid2);
        assert_ne!(rid1, rid_other);
        assert_eq!(uuid::Uuid::parse_str(&rid1).unwrap().get_version_num(), 4);
    }

    fn switching_store(provider: ProviderKind, threshold_percent: u8, pct: f64) -> PersistedStore {
        let mut accounts = vec![];
        for (id, rem) in [("active", pct), ("spare", 80.0)] {
            let mut a = account(id, provider);
            a.last_synced_at = Some(Utc::now());
            a.credentials.as_mut().unwrap().expires_at = None;
            a.credentials.as_mut().unwrap().external_account_id = Some(id.into());
            a.email = Some(format!("{id}@example.test"));
            a.windows = vec![qwin("weekly", "Weekly", Some(604_800), rem, None)];
            accounts.push(a);
        }
        PersistedStore {
            accounts, auto_failover: AutoFailoverSettings { enabled: true, codex: true, claude: true, antigravity: true, threshold_percent },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn switch_threshold_is_strict_on_patch_and_compatible_on_disk() {
        let old: AutoFailoverSettings = serde_json::from_value(json!({"enabled":true,"claude":true})).unwrap();
        assert!(old.provider_enabled(ProviderKind::Claude) && !old.codex && !old.antigravity);
        assert_eq!(old.threshold_percent, 1);
        assert!(!AutoFailoverSettings::default().any_provider_enabled());
        let store = Store::test_fixture(PersistedStore::default());
        for pct in SWITCH_THRESHOLDS {
            let body = json!({"enabled":true,"codex":true,"claude":false,"antigravity":true,"threshold_percent":pct});
            let saved = store.update_auto_failover(serde_json::from_value(body.clone()).unwrap()).await.unwrap();
            assert_eq!(serde_json::to_value(saved).unwrap(), body);
            let old_body = json!({"enabled":true,"claude":true});
            assert_eq!(store.update_auto_failover(serde_json::from_value(old_body).unwrap()).await.unwrap().threshold_percent, pct);
            store.set_auto_failover_codex(true).await.unwrap();
            let s = store.snapshot().await;
            assert!(s.auto_failover_codex && s.auto_failover.claude && s.auto_failover.antigravity);
            assert_eq!(advisor::build_dashboard(&s, NewsSnapshot::default(), "en").auto_failover.threshold_percent, pct);
        }
        for (bad, expected) in [(-1, 0), (2, 1), (4, 3), (9, 5), (999, 10)] {
            let cfg: AutoFailoverSettings = serde_json::from_value(json!({"threshold_percent":bad})).unwrap();
            assert_eq!(cfg.threshold_percent, expected);
        }
        for bad in [json!(null), json!(false), json!("5"), json!(4.9), json!(-1), json!(2), json!(15)] {
            let body = json!({"enabled":false,"threshold_percent":bad});
            assert!(serde_json::from_value::<AutoFailoverPatch>(body.clone()).is_err());
            assert!(serde_json::from_value::<PrefsPatchReq>(json!({"auto_failover":body})).is_err());
        }
        let store = Arc::new(store);
        let route = SwitchSettings { store: store.clone(), lang: "en", checks: Default::default() };
        let patch = async |body: serde_json::Value| {
            use axum::handler::Handler;
            let request = axum::http::Request::patch("/api/auto-failover")
                .header(header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(body.to_string())).unwrap();
            patch_auto_failover.call(request, route.clone()).await
        };
        assert_eq!(patch(json!({"enabled":false})).await.status(), StatusCode::OK);
        let response = patch(json!({"threshold_percent":0})).await;
        let saved: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 512).await.unwrap()).unwrap();
        assert_eq!(saved, json!({"enabled":false,"codex":true,"antigravity":true,"claude":true,"threshold_percent":0}));
        assert_eq!(patch(json!({"threshold_percent":7,"enabled":true})).await.status(), StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::to_value(store.snapshot().await.auto_failover).unwrap(), saved);
        let mut malformed = serde_json::to_value(switching_store(ProviderKind::Codex, 5, 1.)).unwrap();
        malformed["auto_failover"]["enabled"] = json!("oops");
        malformed["switch_audit"] = json!([null, {"broken":true}]);
        let recovered: PersistedStore = serde_json::from_value(malformed).unwrap();
        assert!(!recovered.auto_failover.enabled && recovered.accounts.len() == 2 && recovered.switch_audit.is_empty());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn switch_wait_and_confirmation_depend_on_displayed_zero_and_login() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Codex, 5, 0.4);
        let a = &mut s.accounts[0];
        assert!(validate_suggestion(a, None).is_ok());
        let mut worker = SwitchWorker::default();
        worker.observe(&a.id, Some(1), now);
        worker.observe(&a.id, Some(1), now + chrono::Duration::minutes(5));
        assert!(worker.can_wait(&a.id, now + chrono::Duration::minutes(9)));
        assert!(!worker.can_wait(&a.id, now + chrono::Duration::minutes(10)));
        assert!(worker.can_wait("different", now + chrono::Duration::minutes(10)));
        assert!(!wait_for_turn(a, 1, now, None));
        for secs in [600, 601] {
            a.credentials.as_mut().unwrap().expires_at = Some(now.timestamp() + secs);
            assert_eq!(can_skip_slow_refresh(a, now), secs > 600);
        }
        let mut live = a.credentials.clone().unwrap();
        live.expires_at = Some(now.timestamp() + 3600);
        assert!(wait_for_turn(a, 1, now, Some(&live)));
        a.credentials.as_mut().unwrap().expires_at = Some(now.timestamp() + 3600);
        assert!(wait_for_turn(a, 1, now, None));
        for provider in SWITCH_PROVIDERS {
            a.provider = provider;
            assert!(!wait_for_turn(a, 0, now, None));
            assert!(wait_for_turn(a, 1, now, None));
        }
        a.windows[0].remaining_percent = Some(0.);
        assert!(validate_suggestion(a, None).is_err());
        a.last_error = Some("timeout".into());
        assert!(validate_suggestion(a, None).is_ok());
        a.last_error = Some("HTTP 401".into());
        assert!(validate_suggestion(a, None).is_err());
        assert_eq!(switch_body("pro-02@x", "0%", Some("pro@y"), Some(87.9), Some("Restart")), "pro-02 (0%) → pro (88%)\nRestart");
        assert_eq!(switch_body("pro@x", "4%", Some("pro@y"), None, None), "pro@x (4%) → pro@y");
        assert_eq!(switch_label("team/1\nname", std::iter::empty()), "team/1 name");
        for lang in ["ko", "en"] { assert_ne!(switch_note(FAILOVER_CANCELLED, lang), FAILOVER_CANCELLED); }
        assert!(switch_note("restart_pending", "en").contains("background"));
        assert!(switch_note("reopen_claude", "ko").contains("다시"));
    }

    #[test]
    fn live_switch_signals_obey_consent_and_both_clocks() {
        let mut s = switching_store(ProviderKind::Codex, 1, 60.);
        let p = ProviderKind::Codex;
        let mut signal = LimitSignal { id: "active".into(), model: Some("spark"), remaining: Some(11) };
        assert!(signal_enabled(&s, p, &signal));
        signal.remaining = Some(12);
        assert!(!signal_enabled(&s, p, &signal));
        signal.remaining = None;
        s.auto_failover.enabled = false;
        s.notifications.enabled = true;
        assert!(signal_enabled(&s, p, &signal));
        s.accounts[1].enabled = false;
        assert!(!signal_enabled(&s, p, &signal));
        s.accounts[1].enabled = true;
        s.notifications.enabled = false;
        assert!(!signal_enabled(&s, p, &signal));
        s.auto_failover.enabled = true;
        s.accounts[0].enabled = false;
        assert!(!signal_enabled(&s, p, &signal));
        let now = (tokio::time::Instant::now(), Utc::now());
        let minute = Duration::from_secs(60);
        assert_eq!(remaining_delay(now, minute, (now.0, now.1 + chrono::Duration::hours(1))), Duration::ZERO);
        assert_eq!(remaining_delay(now, minute, (now.0 + minute, now.1)), Duration::ZERO);
    }

    #[test]
    fn switch_limit_uses_the_displayed_meter_and_ignores_unrelated_or_unknown_windows() {
        let now = Utc::now();
        for threshold in SWITCH_THRESHOLDS {
            for (extra, trips) in [(0.0, true), (0.49, threshold > 0), (0.5, false)] {
                let mut s = switching_store(ProviderKind::Codex, threshold, f64::from(threshold) + extra);
                let mut unknown = qwin("five_hour", "Session", Some(18_000), 0.0, None);
                (unknown.remaining_percent, unknown.used_percent) = (None, None);
                s.accounts[0].windows.extend([unknown, qwin("spark", "Spark weekly", Some(604_800), 0.0, None)]);
                assert_eq!(model_limit(&s, "active", now, None).map(|m| m.percent), trips.then_some(threshold));
                s.accounts[0].windows[0].resets_at = Some(now);
                s.accounts[0].windows[1].used_percent = Some(100.0);
                assert!(model_limit(&s, "active", now, None).is_none());
                s.accounts[0].windows[1].remaining_percent = Some(0.0);
                assert_eq!(model_limit(&s, "active", now, None).unwrap().percent, 0);
            }
        }
        let mut s = switching_store(ProviderKind::Claude, 10, 6.0);
        s.auto_failover.claude = false;
        assert!(!has_failover_candidate(&s, now));
        s.accounts[0].windows[0].remaining_percent = Some(1.49);
        assert!(has_failover_candidate(&s, now));
        s.accounts.truncate(1);
        assert!(!has_failover_candidate(&s, now));

    }

    #[test]
    fn switch_limit_selects_a_usable_antigravity_pool_before_applying_the_threshold() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Antigravity, 5, 4.0);
        s.accounts[0].windows = vec![
            qwin("gemini", "Gemini 5h", Some(18_000), 4.0, None),
            qwin("claude", "Claude weekly", Some(604_800), 5.5, None),
        ];
        assert!(model_limit(&s, "active", now, None).is_none());
        s.accounts[0].windows[1].remaining_percent = Some(5.49);
        let low = model_limit(&s, "active", now, None).unwrap();
        assert_eq!(low.percent, 5);
        assert_eq!(switch_report_key(low), ("claude".into(), 0));
        assert_eq!(routing::antigravity_windows(&s.accounts[0].windows, 5, now).1.unwrap().id, "claude");
        s.accounts[0].windows[1].resets_at = Some(now);
        assert!(model_limit(&s, "active", now, None).is_none());
        s.accounts[0].windows = vec![qwin("agy-m-0", "Gemini Pro", None, 3., None)];
        assert_eq!(switch_report_key(model_limit(&s, "active", now, None).unwrap()).0, "Gemini Pro");
        s.accounts[0].windows.push(qwin("agy-0-1-gemini-session", "Gemini Session", Some(18000), 60., None));
        assert!(model_limit(&s, "active", now, None).is_none());
    }

    #[test]
    fn switch_backup_respects_the_selected_pool_and_cannot_bounce_between_low_accounts() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Antigravity, 10, 0.0);
        s.accounts[1].windows = vec![
            qwin("gemini", "Gemini 5h", Some(18_000), 3.0, None),
            qwin("claude", "Claude weekly", Some(604_800), 8.0, None),
        ];
        let dash = advisor::build_dashboard_at(&s, NewsSnapshot::default(), "en", now);
        let active = dash.accounts.iter().find(|a| a.id == "active").unwrap();
        let pick = |pct| select_failover_backup(BackupRule::new(10, pct), &dash.accounts, active, &[], now);
        assert_eq!(pick(0).unwrap().id, "spare");
        assert!(pick(1).is_none());
        assert!(pick(7).is_none());
    }

    #[test]
    fn switch_checks_specific_models_and_every_usable_pool() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Codex, 5, 80.0);
        s.accounts[0].windows.push(qwin("codex-add-spark", "Spark weekly", Some(604800), 0.4, None));
        assert!(model_limit(&s, "active", now, None).is_none());
        let spark = model_limit(&s, "active", now, Some("spark")).unwrap();
        assert_eq!(spark.display(), "<1%");
        let mut dash = advisor::build_dashboard_at(&s, NewsSnapshot::default(), "en", now);
        dash.auto_failover.threshold_percent = 0;
        let active = dash.accounts.iter().find(|a| a.id == "active").unwrap();
        assert_eq!(routing::switch_display(active.provider, &active.windows, active.session_5h_mode, &dash.auto_failover, Some("spark")), "<1%");
        assert_eq!(switch_report_key(spark).0, "codex-add-spark");
        let claude = switching_store(ProviderKind::Claude, 10, 5.0);
        let shared = model_limit(&claude, "active", now, Some("sonnet")).unwrap();
        assert_ne!(switch_report_key(shared), switch_report_key(spark));
        let spare = |provider, windows: &[QuotaWindow], model| routing::spare_remaining(provider, windows, Some(Session5hMode::Capped), model, now);
        assert_eq!(spare(ProviderKind::Codex, &s.accounts[0].windows, Some("spark")), Some(0.4));
        assert_eq!(spare(ProviderKind::Claude, &s.accounts[1].windows, None), None);
        let a = &mut s.accounts[0];
        a.windows[0].remaining_percent = Some(0.);
        assert_eq!(spare(a.provider, &a.windows, Some("spark")), Some(0.));
        assert!(validate_suggestion(a, Some("spark")).is_err());
        assert!(validate_suggestion(a, None).is_err());
        a.windows[0].remaining_percent = Some(80.);
        a.windows[1].remaining_percent = Some(0.);
        assert!(validate_suggestion(a, Some("spark")).is_err());
        let mut meters = vec![
            qwin("gemini-session", "Gemini session", Some(18000), 7.0, None),
            qwin("3p-weekly", "Claude weekly", Some(604800), 40.0, None),
            qwin("agy-m-1", "Claude model", None, 0.0, None),
        ];
        // A model bucket stands in for a missing session, never for a reported session.
        assert_eq!(spare(ProviderKind::Antigravity, &meters, None), Some(7.0));
        meters.push(qwin("3p-session", "Claude session", Some(18000), 100., None));
        assert_eq!(spare(ProviderKind::Antigravity, &meters, None), Some(40.0));
        meters[1].resets_at = Some(now);
        assert_eq!(spare(ProviderKind::Antigravity, &meters, None), Some(7.0));
        meters[1].remaining_percent = Some(100.0);
        assert_eq!(spare(ProviderKind::Antigravity, &meters, None), Some(100.0));
        assert!(!BackupRule::new(10, 1).eligible(ProviderKind::Codex, Some(8.0), &[], now));
        assert!(BackupRule::new(10, 0).eligible(ProviderKind::Codex, Some(8.0), &[], now));
    }

    #[test]
    fn switch_identity_and_emergency_order_are_independent_of_burn_ties() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Codex, 10, 0.0);
        let mut other = s.accounts[1].clone();
        other.id = "other".into();
        other.email = Some("other@example.test".into());
        s.accounts.push(other);
        assert_eq!(advisor::resolve_active_codex_account_id(&s.accounts, "spare", None), None);
        assert_eq!(advisor::resolve_active_codex_account_id(&s.accounts, "spare", Some("other@example.test")).as_deref(), Some("other"));
        let mut duplicates = s.accounts.clone();
        duplicates[2].email = Some("SPARE@example.test".into());
        duplicates[1].last_synced_at = Some(now - chrono::Duration::hours(1));
        assert_eq!(advisor::resolve_active_codex_account_id(&duplicates, "spare", None).as_deref(), Some("other"));
        assert!(same_login(&duplicates, &duplicates[1], Some("other")));
        assert!(!same_login(&s.accounts, &s.accounts[1], Some("other")));
        for provider in [ProviderKind::Codex, ProviderKind::Claude] {
            let mut cards = switching_store(provider, 5, 4.);
            cards.accounts[1] = cards.accounts[0].clone();
            cards.accounts[1].id = "alias".into();
            cards.manual_switch_holds.insert(provider, "alias".into());
            assert!(same_login(&cards.accounts, &cards.accounts[1], Some("active")));
            assert!(model_limit(&cards, "active", now, None).is_none());
        }
        let mut d = advisor::build_dashboard_at(&s, NewsSnapshot::default(), "en", now);
        let cur = d.accounts.iter().find(|a| a.id == "active").unwrap().clone();
        d.accounts.retain(|a| a.id != "active");
        d.accounts[0].windows[0].remaining_percent = Some(9.0);
        d.accounts[0].burn_score = 100.0;
        d.accounts[1].burn_score = 1.0;
        let pick = |a: &[PublicAccount]| select_failover_backup(BackupRule::new(10, 0), a, &cur, &[], now).unwrap().id.clone();
        assert_eq!(pick(&d.accounts), d.accounts[0].id);
        d.accounts[0].windows[0].remaining_percent = Some(80.0);
        d.accounts[0].burn_score = 1.0;
        assert_eq!(pick(&d.accounts), d.accounts[0].id);
        let mut a = d.accounts[0].clone();
        a.provider = ProviderKind::Claude;
        a.id = "claude-oauth-1".into();
        let mut b = a.clone();
        b.id = "claude-oauth-2".into();
        assert!(distinct_spare(&b, &a, now));
        b.billing.auto_renew = false;
        b.billing.renewal_source = Some("api".into());
        b.billing.subscription_ends_at = Some(now);
        assert!(!distinct_spare(&b, &a, now));
    }

    #[tokio::test]
    async fn switch_cooldown_and_report_delivery_survive_restart_and_clock_changes() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Codex, 5, 3.0);
        let provider = ProviderKind::Codex;
        let mut event = AccountSwitchAuditRecord { provider, timestamp: now, outcome: "switched".into(), verified: true,
            from_account_id: Some("active".into()), to_account_id: Some("spare".into()), from_label: None, to_label: None,
            reason: Some("auto_failover".into()) };
        s.push_switch_audit(event.clone());
        assert_eq!(remaining_pause(&s, provider, now - chrono::Duration::days(1), None), SWITCH_PAUSE);
        assert_eq!(remaining_pause(&s, provider, now + chrono::Duration::seconds(299), Some(1)), Duration::from_secs(1));
        assert_eq!(remaining_pause(&s, provider, now + chrono::Duration::seconds(300), None), Duration::ZERO);
        s.notifications.enabled = false;
        s.auto_failover.enabled = false;
        let store = Store::test_fixture(s);
        store.set_auto_failover_codex(true).await.unwrap();
        assert!(!store.read_arc().auto_failover_enabled(ProviderKind::Claude));
        event.outcome = "skipped".into();
        event.reason = Some("auto_failover: no_backup".into());
        event.verified = false;
        let key = |delta| Some(("main".to_owned(), now.timestamp() + delta));
        assert!(!store.record_switch(event.clone(), false, key(7200)).await.unwrap());
        store.update_notifications(NotificationSettings::default()).await.unwrap();
        assert!(store.record_switch(event.clone(), false, key(7250)).await.unwrap());
        assert!(!store.record_switch(event.clone(), false, key(7300)).await.unwrap());
        assert_eq!(store.read_arc().switch_audit.len(), 2);
        store.update_account("active", |a| a.windows[0].remaining_percent = Some(50.0)).await.unwrap();
        release_recovered_switch_holds(&store, ProviderKind::Codex).await;
        assert!(!store.record_switch(event, false, key(7300)).await.unwrap());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn switch_poll_requires_an_active_login_near_the_threshold_and_a_spare() {
        let start = (tokio::time::Instant::now(), Utc::now());
        let next = |secs| remaining_delay(start, Duration::from_secs(60), (start.0 + Duration::from_secs(secs), start.1));
        assert_eq!(next(59), Duration::from_secs(1));
        assert_eq!(next(60), Duration::ZERO);
        for (provider, secs) in [(ProviderKind::Codex, 120), (ProviderKind::Claude, 300), (ProviderKind::Antigravity, 120)] {
            let s = switching_store(provider, 10, 20.49);
            let mut d = advisor::build_dashboard_at(&s, NewsSnapshot::default(), "en", start.1);
            let due = |d: &DashboardResponse, elapsed: u64| {
                let now = (start.0 + Duration::from_secs(elapsed), start.1 + chrono::Duration::seconds(elapsed as i64));
                select_due_overage_account_ids(&s.accounts, Some(d), None, &HashMap::new(), start, now)
            };
            assert!(due(&d, secs).is_empty());
            let idx = d.accounts.iter().position(|a| a.id == "active").unwrap();
            d.accounts[idx].is_active_local = true;
            assert!(due(&d, secs - 1).is_empty());
            assert_eq!(due(&d, secs), ["active"]);
            d.auto_failover.enabled = false;
            assert!(due(&d, secs).is_empty());
            d.auto_failover.enabled = true;
            d.accounts[idx].windows[0].remaining_percent = Some(20.5);
            assert!(due(&d, secs).is_empty());
            d.accounts[idx].windows[0].remaining_percent = Some(5.0);
            d.accounts[1 - idx].last_error = Some("HTTP 401".into());
            assert!(due(&d, secs).is_empty());
        }
    }

    #[tokio::test]
    async fn cli_rejection_survives_429_until_usage_recovers_or_signal_expires() {
        let p = ProviderKind::Claude;
        let mut s = switching_store(p, 5, 80.);
        let at = Utc::now();
        s.accounts[0].last_error = Some("HTTP 429".into());
        s.accounts[0].last_synced_at = Some(at - chrono::Duration::hours(2));
        let marks = [LimitMark { provider: p, id: "active".into(), model: None, seen: at, until: at + chrono::Duration::minutes(30) }];
        let limit = |t| model_limit(&with_marks(Arc::new(s.clone()), &marks, t), "active", t, None).map(|m| m.percent);
        assert_eq!(limit(at), Some(0));
        assert!(limit(at + chrono::Duration::minutes(30)).is_none());
        let seen = with_marks(Arc::new(s.clone()), &marks, at);
        let check = VerifiedSwitch { wait_for_idle: false, policy: Some(&seen), marks: &marks, from: "active", target: &s.accounts[1], model: None };
        let store = Store::test_fixture(s.clone());
        let allowed = || guard_failover_activation(&store, &s.accounts[1], Some(&check));
        assert!(allowed().await.is_ok());
        store.update_account("active", |a| { a.last_error = None; a.last_synced_at = Some(Utc::now()); }).await.unwrap();
        assert!(allowed().await.is_err());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn a_used_up_limit_stays_with_its_login_until_it_resets_or_a_reading_shows_more() {
        let (p, at) = (ProviderKind::Claude, Utc::now());
        let second = chrono::Duration::seconds(1);
        let mut s = switching_store(p, 1, 80.);
        let mut marks = vec![];
        mark_limit(&mut marks, p, "spare", Some("fable"), Some(at + second * 90), at);
        mark_limit(&mut marks, p, "spare", None, None, at + second);
        assert_eq!(marks.len(), 1, "the later reports of the same stop say less");
        let mut codex = vec![];
        for model in [Some("spark"), Some("spark"), None] { mark_limit(&mut codex, ProviderKind::Codex, "spare", model, None, at); }
        assert_eq!(codex.iter().map(|m| m.model).collect::<Vec<_>>(), [Some("spark"), None], "Spark has its own limit");
        let left = |s: &PersistedStore, model, t| {
            let s = with_marks(Arc::new(s.clone()), &marks, t);
            routing::spare_remaining(p, &s.accounts[1].windows, Some(s.accounts[1].session_5h_mode()), model, t)
        };
        s.accounts[1].last_synced_at = Some(at - second);
        assert_eq!([left(&s, None, at), left(&s, Some("fable"), at), left(&s, Some("fable"), at + second * 90)], [Some(80.), Some(0.), Some(80.)]);
        s.accounts[1].last_synced_at = Some(at + second);
        assert_eq!(left(&s, Some("fable"), at), Some(0.), "this reading does not show the limit");
        s.accounts[1].windows.push(qwin("seven_day_fable", "Fable Weekly", Some(604_800), 40., None));
        assert_eq!(left(&s, Some("fable"), at), Some(40.));
        s.auto_failover.enabled = false;
        s.accounts[1].last_synced_at = None;
        assert_eq!(left(&s, Some("fable"), at), Some(40.), "manual mode only knows readings");
    }

    #[test]
    fn antigravity_3p_and_gemini_switch_scopes_mark_independent_pools() {
        for (raw, expected) in [
            ("gemini-4-neon-high", Some("gemini")),
            ("Gemini 4 Carbon (High)", Some("gemini")),
            ("claude-opus-5-5-high", Some("claude")),
            ("claude-sonnet-4-6", Some("claude")),
            ("haiku-4", Some("claude")),
            ("fable-5", Some("claude")),
            ("gpt-oss-120b-medium", Some("claude")),
            ("GPT-5", Some("claude")),
            ("agy-3p-pool", Some("claude")),
            ("", None),
            ("mystery-v1", None),
        ] {
            assert_eq!(switch_scope(ProviderKind::Antigravity, raw), expected, "{raw}");
        }

        let (p, at) = (ProviderKind::Antigravity, Utc::now());
        let second = chrono::Duration::seconds(1);
        let mut s = switching_store(p, 5, 80.0);
        for acc in &mut s.accounts {
            acc.last_synced_at = Some(at - second);
            acc.windows = vec![
                qwin("agy-0-gemini-session", "Gemini Session (5h)", Some(18_000), 85.0, None),
                qwin("agy-0-gemini-weekly", "Gemini Weekly (7d)", Some(604_800), 80.0, None),
                qwin("agy-1-3p-session", "Claude (3P) Session (5h)", Some(18_000), 90.0, None),
                qwin("agy-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(604_800), 75.0, None),
            ];
        }
        let mut marks = vec![];
        mark_limit(&mut marks, p, "active", switch_scope(p, "claude-opus-5-5-high"), None, at);
        let marked = with_marks(Arc::new(s.clone()), &marks, at);
        assert_eq!(model_limit(&marked, "active", at, Some("claude")).map(|m| (m.percent, m.window.id.as_str())), Some((0, "cli-claude")));
        assert!(model_limit(&marked, "active", at, Some("gemini")).is_none());

        let dash = advisor::build_dashboard_at(&marked, NewsSnapshot::default(), "en", at);
        let cur = dash.accounts.iter().find(|a| a.id == "active").unwrap();
        let mut rule = BackupRule::new(5, 0);
        rule.model = Some("claude");
        assert_eq!(select_failover_backup(rule, &dash.accounts, cur, &dash.protected_capacity, at).map(|a| a.id.as_str()), Some("spare"));

        // A later sync showing remaining 3P quota clears the temporary CLI mark.
        s.accounts[0].last_synced_at = Some(at + second);
        let cleared = with_marks(Arc::new(s), &marks, at + second);
        assert!(model_limit(&cleared, "active", at + second, Some("claude")).is_none());
    }

    #[tokio::test]
    async fn switch_guard_honours_reserve_early_minimum_and_manual_choices() {
        let now = Utc::now();
        let p = ProviderKind::Codex;
        let mut s = switching_store(p, 10, 9.0);
        s.protected_capacity.push(ProtectedCapacityPolicy { provider: p, protected_pct: 7.0, protected_until: None, note: None });
        s.accounts[1].windows[0].remaining_percent = Some(26.99);
        let target = s.accounts[1].clone();
        let store = Store::test_fixture(s);
        let check = VerifiedSwitch { wait_for_idle: false, policy: None, marks: &[], from: "active", target: &target, model: None };
        let mut changed = target.clone();
        changed.credentials.as_mut().unwrap().access_token = Some("new".into());
        assert!(guard_failover_activation(&store, &changed, Some(&check)).await.is_err());
        let allowed = || guard_failover_activation(&store, &target, Some(&check));
        assert!(allowed().await.is_err());
        store.update_account("spare", |a| a.windows[0].remaining_percent = Some(27.0)).await.unwrap();
        assert!(allowed().await.is_ok());
        store.update_account("spare", |a| a.email = Some("replaced@example.test".into())).await.unwrap();
        assert!(allowed().await.is_err());
        store.update_account("spare", |a| a.email.clone_from(&target.email)).await.unwrap();
        let mut record = AccountSwitchAuditRecord { timestamp: now, provider: p, from_account_id: None, from_label: None,
            to_account_id: Some("active".into()), to_label: None, outcome: "switched".into(), reason: Some("remote".into()), verified: true };
        let hold = should_hold_manual_switch(&store.account_by_id("active").await.unwrap(), 10, now);
        assert!(hold);
        store.record_switch(record.clone(), hold, None).await.unwrap();
        assert!(allowed().await.is_err());
        for rem in [1.0, 10.49, 11.0, 9.0] {
            store.update_account("active", |a| a.windows[0].remaining_percent = Some(rem)).await.unwrap();
            release_recovered_switch_holds(&store, ProviderKind::Codex).await;
            assert_eq!(allowed().await.is_ok(), rem == 9.0);
        }
        record.reason = Some("telegram".into());
        store.record_switch(record, true, None).await.unwrap();
        store.update_account("active", |a| a.windows[0].remaining_percent = Some(0.49)).await.unwrap();
        assert!(allowed().await.is_err(), "<1% is not zero");
        store.update_account("active", |a| a.windows[0].remaining_percent = Some(0.0)).await.unwrap();
        for (rem, expected) in [(12.0, false), (12.1, true)] {
            store.update_account("spare", |a| a.windows[0].remaining_percent = Some(rem)).await.unwrap();
            assert_eq!(allowed().await.is_ok(), expected);
        }
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn switched_spark_hold_tracks_its_own_recovery_across_restart() {
        let p = ProviderKind::Codex;
        let mut s = switching_store(p, 5, 80.);
        s.accounts[0].windows.push(qwin("codex-add-spark", "Spark weekly", Some(604800), 4., None));
        s.manual_switch_holds.insert(p, "active".into());
        s.held_models.insert(p, "spark".into());
        let store = Store::test_fixture(s);
        store.update_account("active", |a| a.label = "held".into()).await.unwrap();
        let restored = Store::test_fixture(serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap());
        release_recovered_switch_holds(&restored, p).await;
        assert!(model_limit(&restored.read_arc(), "active", Utc::now(), Some("spark")).is_none());
        let alert = AccountSwitchAuditRecord { provider: p, timestamp: Utc::now(), outcome: "skipped".into(), verified: false,
            from_account_id: Some("active".into()), to_account_id: None, from_label: None, to_label: None,
            reason: Some("auto_failover: no_backup".into()) };
        let key = Some(("codex-add-spark".into(), 0));
        assert!(restored.record_switch(alert.clone(), false, key.clone()).await.unwrap());
        release_recovered_switch_holds(&restored, p).await;
        assert!(!restored.record_switch(alert, false, key).await.unwrap());
        restored.update_account("active", |a| a.windows[1].remaining_percent = Some(80.)).await.unwrap();
        release_recovered_switch_holds(&restored, p).await;
        assert!(restored.read_arc().manual_switch_holds.is_empty());
        for st in [store, restored] { std::fs::remove_file(st.store_path()).unwrap(); }
    }

    #[tokio::test]
    async fn switch_reports_are_once_per_account_outcome_and_window_even_across_restart() {
        let now = Utc::now();
        let mut s = switching_store(ProviderKind::Codex, 5, 5.0);
        let store = Store::test_fixture(s.clone());
        let record = |at| AccountSwitchAuditRecord { timestamp: at, provider: ProviderKind::Codex,
            from_account_id: Some("active".into()), from_label: Some("Work".into()), to_account_id: None, to_label: None,
            outcome: "skipped".into(), reason: Some("auto_failover: no_backup".into()), verified: false };
        let key = |s: &PersistedStore| Some(switch_report_key(model_limit(s, "active", now, None).unwrap()));
        assert!(store.record_switch(record(now), false, key(&s)).await.unwrap());
        s.accounts[0].windows[0].remaining_percent = Some(0.0);
        s.accounts[0].windows[0].resets_at = Some(now + chrono::Duration::hours(5));
        assert!(!store.record_switch(record(now), false, key(&s)).await.unwrap());
        let restored = Store::test_fixture(serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap());
        let later = now + chrono::Duration::hours(7);
        assert!(!restored.record_switch(record(later), false, key(&s)).await.unwrap());
        s.accounts[0].windows[0].resets_at = Some(later + chrono::Duration::days(7));
        assert!(restored.record_switch(record(later), false, key(&s)).await.unwrap());
        let status = restored.snapshot().await.auto_failover_status_summary();
        assert_eq!(status.recent_events, [record(later), record(now)]);
        let mut failed = record(later);
        failed.outcome = "failed".into();
        failed.reason = Some("auto_failover: login".into());
        assert!(restored.record_switch(failed.clone(), false, key(&s)).await.unwrap());
        assert!(!restored.record_switch(failed.clone(), false, key(&s)).await.unwrap());
        assert_eq!(restored.snapshot().await.auto_failover_status_summary().recent_events[0], failed);
        assert!(!restored.record_switch(record(later), false, key(&s)).await.unwrap());
        assert_eq!(restored.snapshot().await.auto_failover_status_summary().recent_events[0].outcome, "skipped");
        let mut retry = failed;
        retry.to_account_id = Some("spare".into());
        for i in 1..=2 {
            retry.timestamp = later + chrono::Duration::minutes(2 * i);
            assert!(!restored.record_switch(retry.clone(), false, key(&s)).await.unwrap());
        }
        assert_eq!(restored.read_arc().switch_audit.back().unwrap().timestamp, retry.timestamp);
        for st in [store, restored] { std::fs::remove_file(st.store_path()).unwrap(); }
    }

    #[tokio::test]
    async fn failover_rechecks_the_saved_policy_and_current_backup_before_activation() {
        let provider = ProviderKind::Codex;
        let mut backup = account("c", provider);
        backup.windows = vec![qwin("weekly", "Weekly (7d)", Some(604_800), 50.0, None)];
        let mut active = account("active", provider);
        active.windows = vec![qwin("weekly", "Weekly (7d)", Some(604_800), 0.0, None)];
        let settings = AutoFailoverSettings { enabled: true, codex: true, claude: true, antigravity: false, ..Default::default() };
        active.last_synced_at = Some(Utc::now() - chrono::Duration::days(1));
        active.last_error = Some("HTTP 429".into());
        backup.last_synced_at = Some(Utc::now());
        backup.credentials.as_mut().unwrap().expires_at = None;
        let store = Store::test_fixture(PersistedStore { accounts: vec![active, backup.clone()], auto_failover: settings.clone(), ..Default::default() });
        let verified = VerifiedSwitch { wait_for_idle: false, policy: None, marks: &[], from: "active", target: &backup, model: None };
        let check = || guard_failover_activation(&store, &backup, Some(&verified));
        let activation = check().await.unwrap().unwrap();
        let mut disable = std::pin::pin!(store.set_auto_failover_codex(false));
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut disable).await.is_err());
        drop(activation);
        disable.await.unwrap();
        assert_eq!(check().await.unwrap_err(), FAILOVER_CANCELLED);
        assert!(guard_failover_activation(&store, &backup, None).await.unwrap().is_none());

        store.update_auto_failover(serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap()).await.unwrap();
        let mut policy = ProtectedCapacityPolicy { provider, protected_pct: 45.0, protected_until: None, note: None };
        store.update_protected_capacity(vec![policy.clone()]).await.unwrap();
        assert_eq!(check().await.unwrap_err(), FAILOVER_CANCELLED);
        policy.protected_until = Some(Utc::now());
        store.update_protected_capacity(vec![policy]).await.unwrap();
        assert!(check().await.unwrap().is_some());
        store.update_account("active", |a| a.windows[0].resets_at = Some(Utc::now())).await.unwrap();
        assert_eq!(check().await.unwrap_err(), FAILOVER_CANCELLED);
        store.update_account("active", |a| a.windows[0].resets_at = None).await.unwrap();
        assert!(check().await.unwrap().is_some());
        store.update_account(&backup.id, |a| {
            a.billing.auto_renew = false;
            a.billing.next_renewal_date = Some("2020-01-01".into());
        }).await.unwrap();
        assert_eq!(check().await.unwrap_err(), FAILOVER_CANCELLED);
        store.update_account(&backup.id, |a| a.billing.auto_renew = true).await.unwrap();
        store.update_account(&backup.id, |a| a.windows[0].remaining_percent = Some(4.0)).await.unwrap();
        assert_eq!(check().await.unwrap_err(), FAILOVER_CANCELLED);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn failover_checks_each_backup_once_and_bounds_cached_quota_on_429() {
        use std::future::ready;
        let now = Utc::now();
        let backup = |id: &str, rem| {
            let mut acc = account(id, ProviderKind::Codex);
            acc.credentials.as_mut().unwrap().external_account_id = Some(id.to_owned());
            acc.windows = vec![qwin("weekly", "Weekly (7d)", Some(604_800), rem, Some(now + chrono::Duration::days(1)))];
            acc.last_synced_at = Some(now);
            acc.credentials.as_mut().unwrap().expires_at = None;
            acc
        };
        let mut store = PersistedStore { accounts: vec![backup("a", 0.0), backup("b", 90.0), backup("c", 50.0)], ..Default::default() };
        let mut dash = advisor::build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
        for a in &mut dash.accounts { a.burn_score = if a.id == "b" { 90.0 } else { 50.0 }; }
        let cur = dash.accounts.iter().find(|a| a.id == "a").unwrap().clone();
        let mut checked = Vec::new();
        let chosen = checked_failover_backup(&store, &cur, Utc::now(), BackupRule::new(1, 0), &NewsSnapshot::default(), |id| {
            checked.push(id.clone());
            ready(Some(backup(&id, if id == "b" { 0.0 } else { 33.0 })))
        }).await.unwrap();
        assert_eq!(checked, ["b", "c"]);
        assert_eq!((chosen.id.as_str(), chosen.windows[0].remaining_percent), ("c", Some(33.0)));
        for case in ["ended", "unknown", "throttled", "no token"] {
            let mut b = backup("b", 90.);
            match case {
                "ended" => { b.billing.auto_renew = false; b.billing.next_renewal_date = Some("2020-01-01".into()); }
                "unknown" => {
                    let mut w = qwin("five_hour", "Session (5h)", Some(18_000), 50., None);
                    (w.remaining_percent, w.used_percent) = (None, None);
                    b.windows.push(w);
                }
                "throttled" => b.last_error = Some("HTTP 429".into()),
                _ => b.credentials.as_mut().unwrap().access_token = None,
            }
            let chosen = checked_failover_backup(&store, &cur, now, BackupRule::new(1, 0), &NewsSnapshot::default(), |id| {
                ready(Some(if id == "b" { b.clone() } else { backup("c", 50.) }))
            }).await.unwrap();
            assert_eq!(chosen.id, "c", "{case}");
        }
        for failed_renewal in ["HTTP 429", "timeout"] {
            let mut rejected = backup("b", 90.);
            providers::remember_usage_error(&mut rejected, "HTTP 401".into());
            providers::remember_usage_error(&mut rejected, failed_renewal.into());
            assert!(!cached_spare(&rejected, now));
        }
        store.accounts[2].windows[0].remaining_percent = None;
        store.accounts[2].last_synced_at = None;
        let recovered = checked_failover_backup(&store, &cur, now, BackupRule::new(1, 0), &NewsSnapshot::default(), |id| {
            ready((id == "c").then(|| backup("c", 40.0)))
        }).await.unwrap();
        assert_eq!(recovered.id, "c");

        dash.accounts.retain(|a| a.id != "c");
        store.accounts.retain(|a| a.id != "c");
        let manual = select_failover_backup(BackupRule::new(1, 0), &dash.accounts, &cur, &[], now);
        assert_eq!(manual.unwrap().id, "b");
        store.protected_capacity.push(ProtectedCapacityPolicy {
            provider: ProviderKind::Codex, protected_pct: 40.0, protected_until: None, note: None,
        });
        assert!(checked_failover_backup(&store, &cur, Utc::now(), BackupRule::new(1, 0), &NewsSnapshot::default(), |id| ready(Some(backup(&id, 44.0)))).await.is_none());
        for (error, keep) in [(None, false), (Some("HTTP 401"), false), (Some("HTTP 429"), true), (Some("timeout"), true), (Some("Antigravity 서버에 연결할 수 없습니다"), true)] {
            let mut result = backup("b", if error.is_some() { 90.0 } else { 0.0 });
            if error.is_some() { result.last_synced_at = Some(now - chrono::Duration::minutes(10)); }
            result.last_error = error.map(str::to_owned);
            let chosen = checked_failover_backup(&store, &cur, Utc::now(), BackupRule::new(1, 0), &NewsSnapshot::default(), |_| ready(Some(result.clone()))).await;
            assert_eq!(chosen.is_some(), keep, "{error:?}");
            if keep {
                result.windows[0].resets_at = Some(now);
                assert!(!cached_spare(&result, now));
                result.windows[0].resets_at = None;
                result.last_synced_at = Some(now - chrono::Duration::minutes(31));
                assert!(validate_failover_target(&result, ProviderKind::Codex).is_err());
            }
        }
    }

    #[tokio::test]
    async fn ambiguous_antigravity_credentials_do_not_block_a_unique_spare() {
        let now = Utc::now();
        let mut store = PersistedStore::default();
        for (id, email) in [("a", "a"), ("b", "b"), ("duplicate", "B"), ("c", "c")] {
            let mut a = account(id, ProviderKind::Antigravity);
            a.email = Some(email.into());
            a.credentials.as_mut().unwrap().expires_at = None;
            a.windows = vec![qwin("gemini-weekly", "Gemini weekly", Some(604_800), 90., None)];
            a.last_synced_at = Some(now);
            store.accounts.push(a);
        }
        let dash = advisor::build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
        let cur = dash.accounts.iter().find(|a| a.id == "a").unwrap();
        let chosen = checked_failover_backup(&store, cur, now, BackupRule::new(1, 0), &NewsSnapshot::default(), |id| {
            assert_eq!(id, "c");
            std::future::ready(store.accounts.last().cloned())
        }).await.unwrap();
        assert_eq!(chosen.id, "c");
    }

    #[test]
    fn three_provider_failover_and_primary_window_eligibility() {
        let now = Utc::now();
        let all_on = AutoFailoverSettings { enabled: true, codex: true, claude: true, antigravity: true, ..Default::default() };
        let mk_store = |accounts: Vec<AccountRecord>| PersistedStore { accounts, auto_failover: all_on.clone(), ..Default::default() };

        // Claude: active depleted (5h 0%), healthy backup has sonnet=0% & extra_usage=0% (non-primary!) -> MUST still qualify
        let mut c_cur = account("claude-cur", ProviderKind::Claude);
        c_cur.credentials = Some(AccountCredentials { external_account_id: Some("org-1".into()), ..Default::default() });
        c_cur.windows = vec![
            qwin("five_hour", "Session (5h)", Some(18_000), 0.0, Some(now + chrono::Duration::hours(2))),
            qwin("seven_day", "Weekly (7d)", Some(604_800), 50.0, Some(now + chrono::Duration::days(4))),
        ];
        let mut c_bak = account("claude-bak", ProviderKind::Claude);
        c_bak.credentials = Some(AccountCredentials { external_account_id: Some("org-2".into()), ..Default::default() });
        c_bak.windows = vec![
            qwin("five_hour", "Session (5h)", Some(18_000), 80.0, Some(now + chrono::Duration::hours(4))),
            qwin("seven_day", "Weekly (7d)", Some(604_800), 70.0, Some(now + chrono::Duration::days(5))),
            qwin("seven_day_sonnet", "Sonnet Weekly", Some(604_800), 0.0, Some(now + chrono::Duration::days(5))),
            qwin("claude-extra-usage", "Extra Usage", None, 0.0, None),
        ];
        let mark_active = |dash: &mut DashboardResponse, active_id: &str| {
            for a in &mut dash.accounts { a.is_active_local = a.id == active_id; }
        };

        let store_c = mk_store(vec![c_cur.clone(), c_bak.clone()]);
        assert!(has_failover_candidate(&store_c, now));
        let mut dash_c = advisor::build_dashboard(&store_c, NewsSnapshot::default(), "en");
        mark_active(&mut dash_c, "claude-cur");
        let cur_c = dash_c.accounts.iter().find(|a| a.id == "claude-cur").unwrap();
        assert!(routing::resolve_model_quota(cur_c, None).depleted);
        let picked = select_failover_backup(BackupRule::new(1, 0), &dash_c.accounts, cur_c, &dash_c.protected_capacity, now);
        assert_eq!(picked.map(|a| a.id.as_str()), Some("claude-bak"));

        // An elapsed reset timestamp alone cannot confirm a refill.
        let mut dash_refilled = dash_c.clone();
        let refilled = dash_refilled.accounts.iter_mut().find(|a| a.id == "claude-bak").unwrap();
        refilled.windows[0].remaining_percent = Some(0.0);
        refilled.windows[0].used_percent = Some(100.0);
        refilled.windows[0].resets_at = Some(now + chrono::Duration::minutes(5));
        let pick_at = |at| select_failover_backup(BackupRule::new(1, 0), &dash_refilled.accounts, cur_c, &dash_refilled.protected_capacity, at).map(|a| a.id.as_str());
        assert_eq!(pick_at(now), None);
        assert_eq!(pick_at(now + chrono::Duration::minutes(6)), None, "reset must be confirmed");

        // Manual mode (default): auto_failover_enabled is false, yet suggestion candidate is detected when notifications are enabled
        let mut store_manual = PersistedStore { accounts: vec![c_cur, c_bak], ..Default::default() };
        assert!(!store_manual.auto_failover_enabled(ProviderKind::Claude));
        assert!(has_failover_candidate(&store_manual, now));
        store_manual.notifications.enabled = false;
        assert!(!has_failover_candidate(&store_manual, now));

        // Action parsing for one-click switch suggestions
        assert_eq!(parse_switch_account_action("switch_account:claude:claude-bak"), Some((Some(ProviderKind::Claude), "claude-bak")));
        assert_eq!(parse_switch_account_action("switch_account:codex:acc-1"), Some((Some(ProviderKind::Codex), "acc-1")));
        assert_eq!(parse_switch_account_action("switch_account:antigravity:agy-2"), Some((Some(ProviderKind::Antigravity), "agy-2")));
        assert_eq!(parse_switch_account_action("switch_account:"), None);
        assert_eq!(parse_switch_account_action("open_dashboard"), None);
        assert!(telegram_notice_enabled("switch_account:claude:claude-bak", "⚡ Claude 0% 한도 소진 · 수동 전환 가능", false, true));
        assert!(!telegram_notice_enabled("switch_account:claude:claude-bak", "⚡ Claude 0% 한도 소진 · 수동 전환 가능", true, false));

        // Codex: duplicate external_account_id must be skipped; spark 0% does not disqualify healthy backup
        let mut x_cur = account("codex-cur", ProviderKind::Codex);
        x_cur.credentials = Some(AccountCredentials { external_account_id: Some("acct-1".into()), ..Default::default() });
        x_cur.windows = vec![qwin("codex-primary", "Weekly", Some(604_800), 0.5, Some(now + chrono::Duration::days(2)))];
        let mut x_dup = account("codex-dup", ProviderKind::Codex);
        x_dup.credentials = Some(AccountCredentials { external_account_id: Some("acct-1".into()), ..Default::default() });
        x_dup.windows = vec![qwin("codex-primary", "Weekly", Some(604_800), 90.0, Some(now + chrono::Duration::days(2)))];
        let mut x_bak = account("codex-bak", ProviderKind::Codex);
        x_bak.credentials = Some(AccountCredentials { external_account_id: Some("acct-2".into()), ..Default::default() });
        x_bak.windows = vec![
            qwin("codex-primary", "Weekly", Some(604_800), 80.0, Some(now + chrono::Duration::days(4))),
            qwin("codex-spark", "Spark Weekly", Some(604_800), 0.0, Some(now + chrono::Duration::days(4))),
        ];
        let store_x = mk_store(vec![x_cur, x_dup, x_bak]);
        let mut dash_x = advisor::build_dashboard(&store_x, NewsSnapshot::default(), "en");
        mark_active(&mut dash_x, "codex-cur");
        let cur_x = dash_x.accounts.iter().find(|a| a.id == "codex-cur").unwrap();
        assert_eq!(select_failover_backup(BackupRule::new(1, 0), &dash_x.accounts, cur_x, &dash_x.protected_capacity, now).map(|a| a.id.as_str()), Some("codex-bak"));

        // ActiveRequestGuard RAII counter test
        let counter = Arc::new(AtomicUsize::new(0));
        {
            let _g1 = ActiveRequestGuard::new(&counter);
            let _g2 = ActiveRequestGuard::new(&counter);
            assert_eq!(counter.load(Ordering::Relaxed), 2);
        }
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn reset_harness_provider_runtime_retires_pipes_without_deleting_open_threads() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("nocap-switch-retire-{}", uuid::Uuid::new_v4()));
        let proj = dir.join("project");
        std::fs::create_dir_all(&proj).unwrap();

        let claude_bin = dir.join("claude");
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.500 (Claude Code)"
  exit 0
fi
root=${0%/*}
is_probe=0
case "$*" in *--no-session-persistence*) is_probe=1 ;; esac
if [ "$is_probe" = "0" ]; then
  printf '%s\n' "$*" >> "$root/claude.argv"
  printf '%s\n' "$$" > "$root/claude.pid"
fi
while IFS= read -r frame; do
  id=$(printf '%s' "$frame" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
  case "$frame" in
    *'"initialize"'*)
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"models":[]}}}\n' "$id"
      ;;
    *'"type":"user"'*)
      printf '{"type":"system","subtype":"init","session_id":"claude-live-sess"}\n'
      printf '{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"live answer"}]}}\n'
      printf '{"type":"result","subtype":"success","is_error":false,"result":"done"}\n'
      ;;
  esac
done
"#;
        std::fs::write(&claude_bin, script).unwrap();
        std::fs::set_permissions(&claude_bin, std::fs::Permissions::from_mode(0o700)).unwrap();

        let mk_item = |id: &str, role: chat_protocol::ChatRole, text: &str, status: &str| {
            serde_json::json!({
                "id": id,
                "turn_id": "t0",
                "role": role,
                "kind": "message",
                "text": text,
                "status": status,
                "plan_steps": [],
                "metadata": null,
                "timestamp": "2026-12-25T00:00:00Z"
            })
        };
        let mk_snap = |tid: &str, provider: chat_protocol::Provider, resume_id: &str, active: bool| {
            serde_json::json!({
                "epoch": "epoch-0",
                "seq": 2,
                "thread": {
                    "thread_id": tid,
                    "native_resume_id": resume_id,
                    "provider": provider,
                    "title": tid,
                    "cwd": proj.display().to_string(),
                    "status": if active { "running" } else { "idle" },
                    "active_turn_id": if active { serde_json::json!("t0") } else { serde_json::Value::Null },
                    "settings": chat_protocol::ProviderSettings::default_for(provider),
                    "pending_approval_count": 0,
                    "epoch": "epoch-0",
                    "last_seq": 2,
                    "updated_at": "2026-12-25T00:00:00Z",
                    "remote_shared": false
                },
                "items": [
                    mk_item("u1", chat_protocol::ChatRole::User, "prompt", "completed"),
                    mk_item("a1", chat_protocol::ChatRole::Assistant, "answer", if active { "in_progress" } else { "completed" })
                ],
                "pending_approvals": [],
                "latest_plan": [],
                "turn_diffs": []
            })
        };
        let persisted_path = dir.join("harness-threads.json");
        let persisted = serde_json::json!({
            "version": 1,
            "threads": [
                mk_snap("claude-interrupted", chat_protocol::Provider::Claude, "claude-recover-sess", true),
                mk_snap("agy-idle", chat_protocol::Provider::Antigravity, "agy-idle-sess", false),
                mk_snap("agy-interrupted", chat_protocol::Provider::Antigravity, "agy-recover-sess", true)
            ]
        });
        std::fs::write(&persisted_path, serde_json::to_vec(&persisted).unwrap()).unwrap();

        let harness = harness::HarnessManager::with_binaries(
            dir.join("no-codex"),
            &claude_bin,
            dir.join("no-agy"),
        )
        .with_persistence(&persisted_path);

        let live = harness
            .create_thread(
                chat_protocol::Provider::Claude,
                Some(proj.display().to_string()),
                None,
                None,
                Some("hello".into()),
                "cmd-live-claude",
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while harness.get_snapshot(&live.thread_id).unwrap().thread.active_turn_id.is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("live Claude turn finished");
        let first_pid = std::fs::read_to_string(dir.join("claude.pid")).unwrap().trim().to_owned();
        let pid_alive = |pid: &str| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        assert!(pid_alive(&first_pid), "live Claude child pipe should be running");

        reset_harness_provider_runtime(&harness, ProviderKind::Claude).await;
        reset_harness_provider_runtime(&harness, ProviderKind::Antigravity).await;

        tokio::time::timeout(Duration::from_secs(5), async {
            while pid_alive(&first_pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("retired Claude pipe exited");

        assert_eq!(harness.list_threads().len(), 4);
        for (tid, resume_id, interrupted) in [
            (live.thread_id.as_str(), "claude-live-sess", false),
            ("claude-interrupted", "claude-recover-sess", true),
            ("agy-idle", "agy-idle-sess", false),
            ("agy-interrupted", "agy-recover-sess", true),
        ] {
            let snap = harness.get_snapshot(tid).unwrap_or_else(|| panic!("missing thread {tid}"));
            assert_eq!(snap.thread.thread_id, tid);
            assert_eq!(snap.thread.native_resume_id.as_deref(), Some(resume_id));
            assert_eq!(snap.items.len(), 2, "transcript preserved for {tid}");
            assert_eq!(
                snap.thread.interrupted_reason.as_deref(),
                interrupted.then_some("interrupted_by_restart"),
                "recovery state preserved for {tid}"
            );
        }

        harness.send_turn(&live.thread_id, "follow up", None, "cmd-follow-up").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while harness.get_snapshot(&live.thread_id).unwrap().thread.active_turn_id.is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("relaunched Claude turn finished");
        let argv = std::fs::read_to_string(dir.join("claude.argv")).unwrap();
        let launches: Vec<&str> = argv.lines().collect();
        assert_eq!(launches.len(), 2);
        assert!(!launches[0].contains("--resume="));
        assert!(launches[1].contains("--resume=claude-live-sess"));

        harness.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    mod switch_simulation;
}
