mod advisor; mod analytics; mod api_credits; mod bots; mod chat_api; mod harness;
mod local_isolation; mod mcp; mod models; mod news; mod notifier;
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
    codex_switch_lock: Mutex<()>,
    claude_switch_lock: Arc<Mutex<()>>,
    antigravity_switch_lock: Arc<Mutex<()>>,
    auto_failover_pass_lock: Mutex<()>,
    auto_start_pass_lock: Mutex<()>,
    auto_start_last: Mutex<HashMap<String, (DateTime<Utc>, u32)>>,
    auto_redeem_pass_lock: Mutex<()>,
    auto_redeem_state: Mutex<HashMap<String, AutoRedeemAttempt>>,
    auto_redeem_gen: AtomicU64,
    auto_redeem_last: StdMutex<Option<RedeemAttemptRecord>>,
    last_full_refresh: Mutex<(tokio::time::Instant, DateTime<Utc>)>,
    failover_not_before: Mutex<HashMap<ProviderKind, DateTime<Utc>>>,
    failover_suggested: Mutex<HashMap<ProviderKind, (String, DateTime<Utc>)>>,
    active_proxy_requests: Arc<AtomicUsize>,
    telegram_last_error: RwLock<Option<String>>,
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
    fn store_snapshot(&self) -> bots::BoxFuture<'_, Arc<PersistedStore>> {
        Box::pin(async move { self.store.snapshot_arc().await })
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
        || state.bots.active_run_count() > 0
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

fn run_cli_async<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio current_thread runtime").block_on(fut);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--version" | "-V" | "version" => return println!("nocap {} ({})", updater::CURRENT_VERSION, updater::CURRENT_COMMIT),
            "--help" | "-h" | "help" => return println!(
                "nocap {} — Multi-account AI quota & burn-priority advisor\n\nUSAGE:\n  \
                 nocap                       Start local server (http://127.0.0.1:4747)\n  \
                 nocap cook [--task T] [--model M] [--duration MINS] [--fallback] [--bar] [--lang ko|en|--ko] [--refresh]\n  nocap status [--lang ko|en|--ko]\n  \
                 nocap sessions [--active] [--provider P] [--limit N] [--json] [--lang ko|en]\n  \
                 nocap bots [list|templates|dry-run <id>|run <id>|runs <id> [--limit 1..50]|needs-you [--all]|respond <item_id> <action_id> [--note <text>]] [--json] [--lang ko|en|--ko]\n  \
                 nocap perks [--country CODE] [--json] [--lang ko|en]\n  nocap refresh [--lang ko|en|--ko]\n  \
                 nocap run [--task T] [--model M] [--duration MINS] [--fallback] [--dry-run] [prompt]\n  nocap switch [<provider>:][email|label|id]   List or switch local accounts\n  \
                 nocap api [status|env]      Inspect or export API credit proxy env\n  \
                 nocap vault [status|sync|export|search <q>] [--json]   Personal AI Vault\n  \
                 nocap recap [--range year|30d|90d|365d|all] [--json] [--url]\n  \
                 nocap skill                 Print in-chat CLI skill guide\n  \
                 nocap open                  Open dashboard in browser\n  nocap update [--check]      Check or install latest update\n  \
                 nocap --mcp                 Run stdio MCP server\n  nocap --version             Print version & commit",
                updater::CURRENT_VERSION
            ),
            "skill" => return mcp::print_skill_guide(),
            "open" => { let _ = std::process::Command::new("open").arg(format!("http://127.0.0.1:{}", server_port())).status(); return; }
            "--tunnel-sidecar" => return run_cli_async(remote::run_tunnel_sidecar_cli(&args[1..])),
            "--mcp" | "mcp" => return run_cli_async(mcp::run_mcp_stdio()),
            "perks" => match parse_perks_args(&args[1..]) {
                Ok((c, j, l)) => return run_cli_async(mcp::run_cli_perks(c, j, l)),
                Err("HELP") => return println!("Usage: nocap perks [--country KR|US|JP|UK|DE|CA|AU|OTHER] [--json] [--lang ko|en]"),
                Err(e) => { eprintln!("{e}"); std::process::exit(2); }
            },
            "api" => return run_cli_async(mcp::run_cli_api(args.get(1).map(String::as_str).unwrap_or("status"))),
            "sessions" => return run_cli_async(mcp::run_cli_sessions(&args[1..])),
            "bots" => return run_cli_async(bots_client::run_cli_bots(&args[1..])),
            "recap" => {
                let (mut range_arg, mut as_json, mut url_only, mut i) = (None::<String>, false, false, 1);
                while i < args.len() {
                    match args[i].as_str() {
                        "--range" | "-r" if i + 1 < args.len() => { range_arg = Some(args[i + 1].clone()); i += 2; }
                        "--json" => { as_json = true; i += 1; }
                        "--url" => { url_only = true; i += 1; }
                        "--help" | "-h" => return println!("Usage: nocap recap [--range year|30d|90d|365d|all] [--json] [--url]"),
                        _ => i += 1,
                    }
                }
                let range = recap::RecapRange::from_str_lossy(range_arg.as_deref());
                let resp = recap::compute_local_recap(range, &recap::RecapAccountContext::default());
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".into()));
                } else if url_only {
                    println!("{}", resp.meta.share_url);
                } else {
                    let p = &resp.payload;
                    println!("nocap 로컬 AI 통합 결산 ({} ~ {}, {}일 · 파일 {}개 스캔 / {}ms)", p.from, p.to, p.days, resp.meta.files_scanned.total, resp.meta.scan_ms);
                    println!("  메시지 {}개 · 대화 {}회 · 통합 토큰 {} · 출력 토큰 {} · 도구 {}회", p.messages, p.sessions, p.tokens, p.out_tokens, p.tools);
                    for (prov, tok, sess, msgs, _tools, anger) in &p.providers {
                        println!("  - {:11}: {:>14} tok | {:>4}회 대화 | {:>5}개 메시지 | 화냄 {}회", prov, tok, sess, msgs, anger);
                    }
                    println!("  공유 링크 (GitHub Pages): {}", resp.meta.share_url);
                }
                return;
            }
            "vault" => {
                let sub = args.get(1).map(String::as_str).unwrap_or("status");
                match sub {
                    "sync" => {
                        let force = args.iter().any(|a| a == "--force" || a == "-f");
                        let as_json = args.iter().any(|a| a == "--json");
                        match vault::sync_vault(force) {
                            Ok(res) => if as_json {
                                println!("{}", serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()));
                            } else {
                                println!("nocap AI 볼트 동기화 완료 ({}ms · 스캔 {}개 / 파싱 {}개 / 스킵 {}개)", res.sync_ms, res.scanned_files, res.parsed_files, res.skipped_unchanged);
                                println!(
                                    "  신규 {}세션 · 갱신 {}세션 · 총 {}세션 ({}턴) · 디스크 {:.2} MB (원본 {:.2} GB, {:.1}× 압축)",
                                    res.new_sessions, res.updated_sessions, res.status.total_sessions, res.status.total_turns,
                                    res.status.compressed_disk_bytes as f64 / (1024.0 * 1024.0),
                                    res.status.raw_source_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                                    res.status.compression_ratio
                                );
                                println!("  저장 위치: {}", res.status.vault_dir);
                            },
                            Err(e) => { eprintln!("vault sync failed: {e}"); std::process::exit(1); }
                        }
                    }
                    "export" => {
                        let (mut fmt, mut i) = ("sft_jsonl", 2);
                        while i < args.len() {
                            if (args[i] == "--format" || args[i] == "-f") && i + 1 < args.len() { fmt = args[i + 1].as_str(); i += 2; } else { i += 1; }
                        }
                        match vault::export_vault_to_downloads(vault::VaultExportFormat::parse(Some(fmt))) {
                            Ok(res) => println!("내보내기 완료 ({}, {}ms): {} ({}세션 · {}턴 · {:.2} MB)", res.format, res.export_ms, res.file_path, res.sessions_exported, res.turns_exported, res.file_bytes as f64 / (1024.0 * 1024.0)),
                            Err(e) => { eprintln!("vault export failed: {e}"); std::process::exit(1); }
                        }
                    }
                    "search" => {
                        let query = args[2..].join(" ");
                        match vault::search_vault(&query, None, 20) {
                            Ok(res) => {
                                println!("검색 결과 \"{}\" — {}건 ({}개월 검색 / {}ms)", res.query, res.total_hits, res.searched_months, res.search_ms);
                                for h in &res.hits {
                                    println!("  [{}] {} · {} · {}", h.provider, h.turn_ts.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"), h.role, h.snippet);
                                }
                            }
                            Err(e) => { eprintln!("vault search failed: {e}"); std::process::exit(1); }
                        }
                    }
                    "--help" | "-h" => println!("Usage: nocap vault [status [--json] | sync [--force] [--json] | export [--format sft|archive] | search <query>]"),
                    _ => {
                        let as_json = args.iter().any(|a| a == "--json");
                        let st = vault::get_vault_status();
                        if as_json {
                            println!("{}", serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".into()));
                        } else {
                            println!("nocap 개인 AI 볼트 ({} ~ {})", st.since.as_deref().unwrap_or("-"), st.until.as_deref().unwrap_or("-"));
                            println!(
                                "  세션 {}개 (원본 삭제 후 보존 {}개) · 질문 {} · 답변 {} · 압축 {:.2} MB (원본 {:.2} GB, {:.1}×)",
                                st.total_sessions, st.preserved_after_deletion, st.total_user_turns, st.total_assistant_turns,
                                st.compressed_disk_bytes as f64 / (1024.0 * 1024.0),
                                st.raw_source_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                                st.compression_ratio
                            );
                            println!("  위치: {}", st.vault_dir);
                        }
                    }
                }
                return;
            }
            "cook" | "status" | "refresh" => {
                let (mut task, mut refresh, full, mut bar) = (None, first == "refresh", first == "status", false);
                let mut lang = std::env::var("NOCAP_LANG").unwrap_or_else(|_| "en".to_owned());
                let mut it = args[1..].iter();
                while let Some(a) = it.next() {
                    match a.as_str() {
                        "--task" | "-t" => if let Some(v) = it.next() { task = Some(v.clone()); },
                        "--lang" | "-l" => if let Some(v) = it.next() { lang = v.clone(); },
                        "--ko" => lang = "ko".into(),
                        "--bar" | "-b" => bar = true,
                        "--refresh" | "-r" => refresh = true,
                        _ => {}
                    }
                }
                return run_cli_async(mcp::run_cli_cook(task, full, bar, refresh, &lang));
            }
            "switch" => {
                let q = args[1..].join(" ");
                return run_cli_async(mcp::run_switch_cli((args.len() > 1).then_some(q.as_str())));
            }
            "run" => {
                let (mut task, mut dry_run, mut parts, mut it) = (None, false, Vec::new(), args[1..].iter());
                while let Some(a) = it.next() {
                    match a.as_str() {
                        "--task" | "-t" => if let Some(v) = it.next() { task = Some(v.clone()); },
                        "--dry-run" => dry_run = true,
                        other => parts.push(other.to_owned()),
                    }
                }
                return run_cli_async(mcp::run_cli_smart_run(task, dry_run, (!parts.is_empty()).then(|| parts.join(" "))));
            }
            "update" => return run_cli_async(updater::run_cli_update(args.iter().any(|a| a == "--check" || a == "-c"))),
            other if other.starts_with('-') => { eprintln!("Unknown option: {other}. Run `nocap --help` for usage."); std::process::exit(2); }
            other => { eprintln!("Unknown command: {other}. Run `nocap --help` for usage."); std::process::exit(2); }
        }
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio multi_thread runtime").block_on(run_server());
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
            let r = res?;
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

async fn run_server() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "nocap=info,tower_http=warn".into()))
        .init();

    let store = Arc::new(Store::load());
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
        oauth: Arc::new(OAuthManager::new()), recent_oauth: RecentOAuthSessions::default(),
        notifier: Arc::new(Notifier::with_mobile_alerts(harness_mgr.mobile_alerts().clone())),
        notification_history,
        updater: Arc::new(updater::UpdateManager::new()),
        harness: harness_mgr, bots: Arc::clone(&bots_mgr), remote: remote_gw,
        notification_settings_lock: Mutex::default(), account_locks: AccountLocks::default(),
        sync_inflight: Arc::new(InflightSyncs::default()),
        codex_switch_lock: Mutex::new(()), claude_switch_lock: Arc::new(Mutex::new(())),
        antigravity_switch_lock: Arc::new(Mutex::new(())), auto_start_pass_lock: Mutex::new(()),
        auto_failover_pass_lock: Mutex::new(()),
        auto_start_last: Mutex::new(HashMap::new()), auto_redeem_pass_lock: Mutex::new(()),
        auto_redeem_state: Mutex::new(HashMap::new()), auto_redeem_gen: AtomicU64::new(0), auto_redeem_last: StdMutex::new(None),
        last_full_refresh: Mutex::new((tokio::time::Instant::now(), Utc::now())),
        failover_not_before: Mutex::default(), failover_suggested: Mutex::default(), active_proxy_requests: Arc::default(), telegram_last_error: RwLock::new(None),
        telegram_pairing: Mutex::new(false), telegram_pairing_nonce: RwLock::new(None),
        telegram_wake: tokio::sync::Notify::new(),
        web_dist: web_dist.clone(), read_cache: ReadCache::default(),
    });
    let _ = bot_host.state.set(Arc::downgrade(&state));
    {
        let st = Arc::clone(&state);
        state.updater.set_busy_check(Arc::new(move || has_active_work(&st)));
    }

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

    let addr = SocketAddr::from(([127, 0, 0, 1], server_port()));
    tracing::info!("nocap running at http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap_or_else(|e| panic!("failed to bind {addr}: {e}"));
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {}, _ = wait_for_parent_exit() => {} }
            }
            #[cfg(not(unix))]
            { let _ = tokio::signal::ctrl_c().await; }
            if let Some(sup) = remote_supervisor { sup.abort(); let _ = sup.await; }
            shutdown_state.bots.shutdown();
            bots_scheduler.abort();
            let _ = bots_scheduler.await;
            if tokio::time::timeout(Duration::from_secs(8), async {
                while shutdown_state.bots.active_run_count() > 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }).await.is_err() {
                tracing::warn!("Timed out waiting for bot runs to finish during shutdown");
            }
            shutdown_state.harness.shutdown().await;
            shutdown_state.remote.shutdown_for_process_exit().await;
            shutdown_state.harness.shutdown().await;
        })
        .await
        .expect("server error");
}

async fn run_post_sync_passes(state: &Arc<AppState>, auto_start: bool) {
    evaluate_notifications_now(state).await;
    run_auto_failover(state).await;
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
            if telegram_notice_enabled(&ev.action, &ev.title, cfg.notify_sessions, cfg.notify_alerts) {
                let html = format!("<b>{}</b>\n{}", telegram::escape_html(&ev.title), telegram::escape_html(&ev.body));
                let kb = telegram_notification_keyboard(&st, &ev.action, cfg.allow_remote_commands).await;
                tg_send(&st, token, chat_id, &html, kb).await;
            }
        }
    });
    tokio::spawn(run_telegram_bot_loop(Arc::clone(state)));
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
            let persisted = st.store.snapshot_arc().await;
            let upcoming = st.news.read().await.upcoming_resets.clone();
            let finalized_redeem_keys: HashSet<String> = st.auto_redeem_state.lock().await.iter()
                .filter(|&(_, v)| v.is_finalized())
                .map(|(k, _)| k.clone())
                .collect();
            let mut to_refresh = st.notifier.evaluate_reset_timers(
                &persisted.accounts,
                &upcoming,
                &persisted.auto_redeem_banked,
                &finalized_redeem_keys,
                &persisted.notifications,
            ).await;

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
            let failover_due = Instant::now() >= next_failover_check && has_failover_candidate(&persisted, now);
            if failover_due { next_failover_check = Instant::now() + Duration::from_secs(60); }
            if !to_refresh.is_empty() || has_idle_5h || has_due_redeem || failover_due {
                let st_ref = Arc::clone(&st);
                tokio::spawn(async move {
                    if !to_refresh.is_empty() {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        let mut any_synced = false;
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
                    if failover_due { run_auto_failover(&st_ref).await; }
                    run_auto_start_5h_pass(&st_ref).await;
                });
            }
        }
    });

    // 4. Startup warmups: status, local identity caches, news, discovery & initial sync
    let st = Arc::clone(state);
    tokio::spawn(async move { st.set_service_status(status::fetch_service_statuses(&st.http).await).await; });
    let lock = Arc::clone(&state.antigravity_switch_lock);
    tokio::spawn(async move { let _g = lock.lock().await; providers::antigravity::refresh_active_local_email_cache().await; });
    let st = Arc::clone(state);
    tokio::spawn(async move {
        if st.store.snapshot_arc().await.accounts.iter().any(|a| a.provider == ProviderKind::Claude && a.enabled) {
            let _g = st.claude_switch_lock.lock().await;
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
        let mut last_overage: HashMap<String, (tokio::time::Instant, DateTime<Utc>)> = HashMap::new();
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
                run_full_refresh_cycle(&st, providers::SyncMode::Auto, true, true).await;
                let st_hist = Arc::clone(&st);
                tokio::spawn(async move { let _ = compute_analytics_for_state(&st_hist, analytics::AnalyticsRange::Days30).await; });
                last_overage.clear();
                continue;
            }
            let due = select_due_overage_account_ids(&snap.accounts, &last_overage, (last_inst, last_wall), (now_inst, now_wall));
            if !due.is_empty() {
                for id in &due { last_overage.insert(id.clone(), (now_inst, now_wall)); }
                if last_overage.len() > 64 { last_overage.retain(|id, _| snap.accounts.iter().any(|a| a.id == *id)); }
                for id in due { let _ = sync_account_serialized_with_mode(&st, &id, providers::SyncMode::Auto).await; }
                run_post_sync_passes(&st, true).await;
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
        .route("/accounts/{id}/activate-codex", post(post_activate_codex))
        .route("/accounts/{id}/activate-claude", post(post_activate_claude))
        .route("/accounts/{id}/activate-antigravity", post(post_activate_antigravity))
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
        .route("/harness/attachments/{id}", get(chat_api::desktop_harness::get_attachment))
        .route("/harness/threads", get(chat_api::get_harness_threads).post(chat_api::post_harness_thread))
        .route("/harness/threads/{id}", get(chat_api::get_harness_thread_snapshot).delete(chat_api::delete_harness_thread))
        .route("/harness/git-status", get(chat_api::get_harness_git_status))
        .route("/harness/worktrees", get(chat_api::get_harness_worktrees).post(chat_api::post_harness_worktree).delete(chat_api::delete_harness_worktree))
        .route("/harness/worktrees/merge", post(chat_api::post_harness_worktree_merge))
        .route("/harness/worktrees/prune", post(chat_api::post_harness_worktrees_prune))
        .route("/harness/threads/{id}/share", patch(chat_api::patch_harness_share))
        .route("/harness/threads/{id}/turns", post(chat_api::post_harness_turn))
        .route("/harness/threads/{id}/steer", post(chat_api::post_harness_steer))
        .route("/harness/threads/{id}/interrupt", post(chat_api::post_harness_interrupt))
        .route("/harness/threads/{id}/command", post(chat_api::post_harness_thread_command))
        .route("/harness/threads/{id}/side-question", post(chat_api::post_harness_side_question))
        .route("/harness/threads/{id}/recovery", get(chat_api::get_harness_thread_recovery))
        .route("/harness/threads/{id}/recover", post(chat_api::post_harness_thread_recover))
        .route("/harness/threads/{id}/recovery/dismiss", post(chat_api::post_harness_thread_recovery_dismiss))
        .route("/harness/threads/{id}/settings", patch(chat_api::patch_harness_settings))
        .route("/harness/threads/{id}/switch", post(chat_api::post_harness_switch))
        .route("/harness/approvals/{approval_id}", post(chat_api::post_harness_approval))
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
fn select_due_overage_account_ids(
    accounts: &[AccountRecord],
    last_attempt: &HashMap<String, (tokio::time::Instant, DateTime<Utc>)>,
    last_full: (tokio::time::Instant, DateTime<Utc>),
    now: (tokio::time::Instant, DateTime<Utc>),
) -> Vec<String> {
    accounts.iter().filter(|a| is_near_overage_account(a)).filter(|a| {
        let (si, sw) = last_attempt.get(&a.id).copied().unwrap_or(last_full);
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
    for attempt in 0..2 {
        let acc_lock = state.account_locks.lock_for_account(account_id).await;
        let (tx, inflight_guard) = match state.sync_inflight.acquire_or_join(account_id) {
            InflightSlot::Joined(mut rx) => {
                if let Ok(done) = rx.wait_for(|v| v.is_some()).await && let Some((lm, attempted, res)) = done.clone() {
                    if !attempted && attempt == 0 && sync_mode_rank(mode) > sync_mode_rank(lm) { continue; }
                    return res;
                }
                return state.store.account_by_id(account_id).await;
            }
            InflightSlot::Leader(tx, guard) => (tx, guard),
        };
        let (store, http, bots, id) = (Arc::clone(&state.store), state.http.clone(), Arc::clone(&state.bots), account_id.to_owned());
        return tokio::spawn(async move {
            let _ig = inflight_guard;
            let _g = acc_lock.lock().await;
            let (attempted, result) = match store.account_by_id(&id).await {
                None => (false, None),
                Some(mut acc) => {
                    let now = Utc::now();
                    let skip = match mode {
                        providers::SyncMode::Auto => is_fresh_for_auto_sync(&acc, now),
                        providers::SyncMode::Reset => is_just_synced_cleanly(&acc, now) && !has_expired_window(&acc, now),
                        providers::SyncMode::Manual => is_just_synced_cleanly(&acc, now),
                    };
                    if skip { (false, Some(acc)) } else {
                        let pre = acc.credentials.clone();
                        if providers::sync_account_with_mode(&http, &mut acc, mode).await {
                            (true, store.merge_sync_result_guarded(&acc, pre.as_ref(), true).await.ok().flatten())
                        } else { (false, Some(acc)) }
                    }
                }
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

async fn refresh_all_accounts(state: &AppState) { refresh_all_accounts_with_mode(state, providers::SyncMode::Manual).await; }
async fn refresh_all_accounts_with_mode(state: &AppState, mode: providers::SyncMode) {
    if let Ok(_g) = state.antigravity_switch_lock.try_lock() { providers::antigravity::refresh_active_local_email_cache().await; }
    let ids = state.store.enabled_account_ids().await;
    tokio::join!(
        refresh_provider_accounts(state, &ids, ProviderKind::Codex, mode),
        refresh_provider_accounts(state, &ids, ProviderKind::Claude, mode),
        refresh_provider_accounts(state, &ids, ProviderKind::Antigravity, mode),
    );
}
/// Accounts of one provider stay strictly sequential; only distinct providers sync concurrently.
async fn refresh_provider_accounts(state: &AppState, ids: &[String], provider: ProviderKind, mode: providers::SyncMode) {
    for id in ids {
        if state.store.account_by_id(id).await.is_some_and(|a| a.provider == provider) {
            let _ = sync_account_serialized_with_mode(state, id, mode).await;
        }
    }
}
fn provider_auto_start_enabled(cfg: &AutoStart5hSettings, p: ProviderKind) -> bool {
    match p { ProviderKind::Claude => cfg.claude, ProviderKind::Antigravity => cfg.antigravity, ProviderKind::Codex => cfg.codex }
}

// ---- Health, Isolation & Perks ----

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let ui_ok = match state.web_dist.as_ref() { Some(d) => tokio::fs::try_exists(d.join("index.html")).await.unwrap_or(false), None => false };
    Json(serde_json::json!({ "ok": true, "ui_ok": ui_ok, "app": "nocap", "version": updater::CURRENT_VERSION, "commit": updater::CURRENT_COMMIT, "pid": std::process::id() }))
}

#[derive(Deserialize)] struct IsolationActionReq { provider: String }
async fn get_local_isolation() -> impl IntoResponse { Json(local_isolation::inspect_local_isolation().await) }
async fn post_local_isolation_action(Json(req): Json<IsolationActionReq>) -> Resp { ok_or_err(local_isolation::stop_provider_remote(req.provider.trim()).await, StatusCode::BAD_REQUEST) }

#[derive(Deserialize, Default)] struct LangQuery { lang: Option<String> }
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

async fn post_account_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<SaveApiKeyReq>) -> Resp {
    let lang = q.lang();
    let snap = state.store.snapshot_arc().await;
    let Some(acc) = snap.accounts.iter().find(|a| a.id == id).cloned() else { return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang); };
    let trimmed = req.api_key.trim();
    if let Err(msg) = api_credits::validate_key_for_provider(acc.provider, trimmed) { return err(StatusCode::BAD_REQUEST, msg); }
    let (verified_at, verified_models) = if req.verify {
        match state.api_credits.verify_key(acc.provider, trimmed).await { Ok(m) => (Some(Utc::now()), m), Err(m) => return err(StatusCode::BAD_REQUEST, m) }
    } else { (None, vec![]) };
    let cycle = api_credits::current_cycle_key(&acc, &snap, Utc::now());
    let (st_s, id_s, key_s, vm_s, vf) = (Arc::clone(&state), id.clone(), trimmed.to_owned(), verified_models.clone(), req.verify);
    let hint = match tokio::spawn(async move {
        let lock = st_s.account_locks.lock_for_account(&id_s).await;
        let _g = lock.lock().await;
        let prior = st_s.api_credits.load_key(&id_s).await.ok().flatten();
        let hint = st_s.api_credits.save_key(&id_s, &key_s).await.map_err(|m| (StatusCode::INTERNAL_SERVER_ERROR, m))?;
        if let Err(msg) = st_s.store.update_api_credit_vault(&id_s, |slot| {
            let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
            meta.has_key = true; meta.key_hint = Some(hint.clone()); meta.verified_at = verified_at;
            meta.last_error = None; meta.exhausted_cycle_key = None;
            if meta.cycle_key.is_none() { meta.cycle_key = Some(cycle.clone()); }
            if vf { meta.verified_models = vm_s.clone(); }
        }).await {
            if let Some(prev) = prior { let _ = st_s.api_credits.save_key(&id_s, &prev).await.map_err(|e| tracing::warn!("Failed to restore prior API key: {e}")); }
            else { let _ = st_s.api_credits.delete_key(&id_s).await.map_err(|e| tracing::warn!("Failed to undo API key write: {e}")); }
            return Err((if msg == "account not found" { StatusCode::NOT_FOUND } else { StatusCode::INTERNAL_SERVER_ERROR }, msg));
        }
        Ok(hint)
    }).await {
        Ok(Ok(h)) => h,
        Ok(Err((StatusCode::NOT_FOUND, _))) => return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang),
        Ok(Err((s, m))) => return err(s, m),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, format!("API key save task failed: {e}")),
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
    if let Err(m) = state.store.update_api_credit_vault(&id, |s| *s = None).await { return err(StatusCode::INTERNAL_SERVER_ERROR, m); }
    if let Err(m) = state.api_credits.delete_key(&id).await { tracing::warn!("Vault cleared but failed to remove Keychain entry: {m}"); }
    drop(g);
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await
}

async fn post_test_account_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let lang = q.lang();
    let Some(acc) = state.store.account_by_id(&id).await else { return api_credit_pin_error(store::ActivateApiCreditError::NotFound, lang); };
    let key = match state.api_credits.load_key(&id).await {
        Ok(Some(k)) => k,
        Ok(None) => return err(StatusCode::NOT_FOUND, tr(lang, "No API key is stored in Keychain.", "Keychain에 저장된 API 키가 없습니다.")),
        Err(m) => return err(StatusCode::INTERNAL_SERVER_ERROR, m),
    };
    match state.api_credits.verify_key(acc.provider, &key).await {
        Ok(models) => {
            let now = Utc::now();
            state.api_credits.clear_cooldown(&id).await;
            let _ = state.store.update_api_credit_vault(&id, |s| if let Some(m) = s.as_mut() {
                m.verified_at = Some(now); m.last_error = None; if !models.is_empty() { m.verified_models = models.clone(); }
            }).await;
            with_api_status(&state, lang, serde_json::json!({ "ok": true, "verified_at": now, "verified_models": models })).await
        }
        Err(m) => { state.api_credits.mark_error(&state.store, &id, &m).await; err(StatusCode::BAD_REQUEST, m) }
    }
}

async fn post_reset_account_api_key_exhausted(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    state.api_credits.clear_cooldown(&id).await;
    let _ = state.store.update_api_credit_vault(&id, |s| if let Some(m) = s.as_mut() { m.exhausted_cycle_key = None; m.last_error = None; }).await;
    with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await
}

async fn post_account_admin_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>, Json(req): Json<SaveAdminApiKeyReq>) -> Resp {
    match state.api_credits.persist_verified_admin_key(&state.store, &id, &req.admin_key).await {
        Ok((hint, spent)) => with_api_status(&state, q.lang(), serde_json::json!({ "ok": true, "admin_key_hint": hint, "live_spent_usd": spent })).await,
        Err(m) => err(StatusCode::BAD_REQUEST, m),
    }
}
async fn delete_account_admin_api_key(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    match state.api_credits.remove_admin_key(&state.store, &id).await {
        Ok(()) => with_api_status(&state, q.lang(), serde_json::json!({ "ok": true })).await,
        Err(m) => err(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}
async fn post_sync_account_api_credits(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    match state.api_credits.sync_account_admin_costs(&state.store, &id).await {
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

async fn post_api_credits_run(State(state): State<Arc<AppState>>, Json(req): Json<api_credits::StudioRunRequest>) -> Resp {
    match state.api_credits.run_studio(&state.store, req).await {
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
    #[serde(skip_serializing_if = "Option::is_none")] auto_redeem_status: Option<AutoRedeemStatusSummary>,
    auto_failover_status: AutoFailoverStatusSummary,
}
impl std::ops::Deref for DashboardOut { type Target = DashboardResponse; fn deref(&self) -> &DashboardResponse { &self.dash } }

async fn build_dashboard_full(state: &AppState, lang: &str) -> DashboardOut {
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
    DashboardOut { dash, auto_redeem_status, auto_failover_status: persisted.auto_failover_status_summary() }
}

async fn evaluate_notifications_now(state: &AppState) {
    let dash = build_dashboard_full(state, "ko").await;
    state.notifier.evaluate(&dash, &dash.notifications).await;
}

async fn get_dashboard(State(state): State<Arc<AppState>>, Query(q): Query<LangQuery>, headers: HeaderMap) -> Resp {
    let lang = q.lang();
    cached_get(&state, &headers, format!("dash:{lang}"), AppState::dashboard_gen, Duration::from_secs(3), || async {
        ("application/json", Bytes::from(serde_json::to_vec(&build_dashboard_full(&state, lang).await).unwrap_or_default()))
    }).await
}

#[derive(Deserialize, Default)]
struct CookQuery { task: Option<String>, full: Option<String>, lang: Option<String> }

async fn get_cook_order(State(state): State<Arc<AppState>>, Query(q): Query<CookQuery>, headers: HeaderMap) -> Resp {
    let lang = q.lang.as_deref().unwrap_or("en");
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

fn matches_claude_oauth(acc: &AccountRecord, org: Option<&str>, email: Option<&str>) -> bool {
    if acc.provider != ProviderKind::Claude || !(acc.source == AccountSource::OAuth || acc.id.starts_with("claude-oauth-")) {
        return false;
    }
    let saved_org = acc.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
    saved_org.zip(org).is_some_and(|(a, b)| !b.trim().is_empty() && a.trim() == b.trim())
        || acc.email.as_deref().zip(email).is_some_and(|(a, b)| !b.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()))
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

async fn discover_accounts(state: &Arc<AppState>, include_keychain: bool, startup: bool) -> Result<(usize, usize), String> {
    let _cg = state.claude_switch_lock.lock().await;
    let _ag = state.antigravity_switch_lock.lock().await;
    let existing = state.store.snapshot_arc().await;
    let initial_import = existing.accounts.is_empty();
    let (mut added, mut updated) = (0, 0);
    let discovered = if initial_import {
        providers::discover_local_accounts(&state.http, include_keychain).await
    } else {
        let mut found = Vec::new();
        if let Some(mut acc) = providers::codex::discover_local() {
            let prev = existing.accounts.iter().find(|a| accounts_match(a, &acc));
            let skip = (startup && prev.is_some()) || prev.is_some_and(|p| p.id != acc.id && p.source == AccountSource::OAuth);
            if !skip { providers::sync_account(&state.http, &mut acc).await; }
            if !(startup && prev.is_some()) { found.push(acc); }
        }
        if let Some(acc) = providers::antigravity::discover_local_rpc(&state.http).await {
            found.push(acc);
        } else if include_keychain && let Some(acc) = providers::antigravity::discover_keychain().await {
            found.push(acc);
        }
        let (org, email) = providers::claude::read_active_local_identity();
        if !existing.accounts.iter().any(|a| matches_claude_oauth(a, org.as_deref(), email.as_deref()))
            && let Some(acc) = providers::claude::discover_local(include_keychain).await
        {
            found.push(acc);
        }
        found
    };

    for mut acc in discovered {
        let snapshot = state.store.snapshot_arc().await;
        if acc.provider == ProviderKind::Claude {
            let org = acc.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
            let oauth_id = providers::claude::read_active_local_full_identity().account_uuid.map(|u| format!("claude-oauth-{u}"));
            if snapshot.accounts.iter().any(|a| {
                matches_claude_oauth(a, org, acc.email.as_deref())
                    || (a.provider == ProviderKind::Claude
                        && (oauth_id.as_ref() == Some(&a.id) || (a.id == acc.id && a.source == AccountSource::OAuth)))
            }) {
                continue;
            }
        }
        let previous = snapshot.accounts.iter().find(|a| accounts_match(a, &acc));
        if startup && previous.is_some() { continue; }
        // Known when this scan began and gone now: deleted meanwhile, which is the later decision.
        if previous.is_none() && existing.accounts.iter().any(|a| accounts_match(a, &acc) || antigravity_discovery_conflicts(a, &acc)) { continue; }
        // A deleted account comes back only when the user asks for a scan or signs in again.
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
        if let Some(prev) = previous {
            // Deleted while this scan was syncing it: the deletion is the later decision.
            if state.store.account_by_id(&prev.id).await.is_none() { continue; }
            preserve_discovered_identity(&mut acc, &prev);
            acc.id = prev.id.clone();
            acc.billing = prev.billing.clone();
            acc.manual_banked_resets = prev.manual_banked_resets.clone();
            acc.claimed_perks = prev.claimed_perks.clone();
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
            updated += 1;
        } else {
            added += 1;
        }
        state.store.upsert_account(acc).await?;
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

#[derive(Deserialize)]
struct PatchAccountReq {
    label: Option<String>, plan: Option<String>, native_app_note: Option<String>, preferred_browser: Option<String>,
    task_tags: Option<Vec<String>>, enabled: Option<bool>, auto_renew: Option<bool>, billing: Option<BillingInfo>,
    manual_banked_resets: Option<Vec<BankedResetCredit>>, #[serde(flatten)] quotas: ManualQuotaOverrides,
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
    if let Some(billing) = req.billing.as_mut() {
        billing.country = match optional_country(billing.country.as_deref().map(str::trim)) {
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
        if let Some(l) = req.label { acc.label = l; }
        if let Some(p) = req.plan { acc.plan = (!p.trim().is_empty()).then_some(p); }
        if let Some(n) = req.native_app_note { acc.native_app_note = (!n.trim().is_empty()).then_some(n); }
        if let Some(ref b) = req.preferred_browser {
            let t = b.trim().to_ascii_lowercase();
            acc.preferred_browser = if t.is_empty() || t == "default" { None } else { normalize_browser_id(&t).map(str::to_owned) };
        }
        if let Some(tags) = req.task_tags { acc.task_tags = tags; }
        if let Some(e) = req.enabled { acc.enabled = e; }
        if let Some(ar) = req.auto_renew && ar != acc.billing.auto_renew { acc.billing.auto_renew = ar; acc.billing.renewal_source = Some("manual".into()); }
        if let Some(mut b) = req.billing {
            let ch = b.renewal_day != acc.billing.renewal_day || b.next_renewal_date != acc.billing.next_renewal_date || b.auto_renew != acc.billing.auto_renew;
            if b.renewal_day.is_none() && b.next_renewal_date.is_none() { b.renewal_source = None; }
            else if b.renewal_source.is_none() { b.renewal_source = if ch { Some("manual".into()) } else { acc.billing.renewal_source.clone() }; }
            acc.billing = b;
        }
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
        acc.billing.auto_renew = auto_renew; acc.billing.renewal_source = Some(source.to_owned());
    }
    apply
}

fn account_update_resp(res: Result<Option<Resp>, String>) -> Resp {
    match res { Ok(Some(r)) => r, Ok(None) => StatusCode::NOT_FOUND.into_response(), Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e) }
}

#[derive(Deserialize)]
struct GoogleBillingParseReq { #[serde(default)] rows: Vec<String>, body_text: Option<String>, detected_email: Option<String>, #[serde(default)] force_override_manual: bool }

async fn post_google_billing_parse(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<GoogleBillingParseReq>) -> Resp {
    account_update_resp(state.store.update_account_if_changed(&id, |acc| {
        if acc.provider != ProviderKind::Antigravity { return (StatusCode::BAD_REQUEST.into_response(), false); }
        let outcome = providers::antigravity::parse_google_play_billing(acc.email.as_deref(), req.detected_email.as_deref(), &req.rows, req.body_text.as_deref());
        let providers::antigravity::GooglePlayBillingParseOutcome::Matched(m) = outcome else { return (Json(outcome).into_response(), false); };
        let apply = apply_billing_renewal(acc, req.force_override_manual, m.renewal_day, &m.next_renewal_date, m.auto_renew, "play_store");
        if apply && acc.billing.plan_name.is_none() && let Some(t) = m.plan_title.as_ref().filter(|t| !t.trim().is_empty()) { acc.plan = Some(t.clone()); }
        (Json(serde_json::json!({ "status": "matched", "account_id": acc.id, "next_renewal_date": m.next_renewal_date, "renewal_day": m.renewal_day, "auto_renew": m.auto_renew, "plan_title": m.plan_title })).into_response(), apply)
    }).await)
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
        (Json(serde_json::json!({ "status": "matched", "account_id": existing.id, "next_renewal_date": m.next_renewal_date, "renewal_day": m.renewal_day, "auto_renew": m.auto_renew, "plan_title": m.plan_title, "renewal_source": "claude_web" })).into_response(), apply)
    }
}

async fn post_claude_billing_parse(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<ClaudeBillingParseReq>) -> Resp {
    account_update_resp(state.store.update_account_if_changed(&id, |acc| req.apply(acc)).await)
}

async fn delete_account(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Resp {
    match state.store.delete_account(&id).await {
        Ok(true) => {
            state.bots.notify_quota_updated();
            state.account_locks.remove(&id).await;
            providers::claude::forget_account_state(&id);
            if let Err(e) = state.api_credits.delete_key(&id).await { tracing::warn!("Failed to clean up Keychain API key for deleted account: {e}"); }
            if let Err(e) = state.api_credits.delete_admin_key(&id).await { tracing::warn!("Failed to clean up Keychain Admin API key for deleted account: {e}"); }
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
    ok_or_err(state.store.update_notifications(req).await, StatusCode::INTERNAL_SERVER_ERROR)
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

#[derive(Deserialize)] struct StartOAuthReq { provider: ProviderKind, label: Option<String> }
#[derive(Deserialize)] struct SubmitCodeReq { code: String }
#[derive(Deserialize)] struct OpenBrowserReq { browser: String }
#[derive(Deserialize, Default)] struct OpenUsageReq { browser: Option<String> }

async fn post_oauth_start(State(state): State<Arc<AppState>>, Json(req): Json<StartOAuthReq>) -> Resp {
    let result = state.oauth.start(req.provider, req.label, Arc::clone(&state.store), state.http.clone()).await;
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
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    let opened_with = if let Some(bid) = browser_id.map(str::trim).filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("default")) {
        let (_, name, path) = known_browser(bid).ok_or_else(|| "지원하지 않는 브라우저입니다.".to_owned())?;
        if !tokio::fs::try_exists(path).await.unwrap_or(false) { return Err(format!("브라우저가 설치되어 있지 않습니다 ({name})")); }
        cmd.args(["-a", path, url]);
        name.to_owned()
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

async fn get_browsers(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Resp {
    cached_get(&state, &headers, "browsers".into(), |_| 0, Duration::from_secs(60), || async {
        ("application/json", Bytes::from(serde_json::to_vec(&tokio::task::spawn_blocking(list_installed_browsers).await.unwrap_or_default()).unwrap_or_default()))
    }).await
}
async fn post_oauth_open_browser(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<OpenBrowserReq>) -> Resp {
    let Some(s) = state.oauth.get(&id).await else { return err(StatusCode::NOT_FOUND, "OAuth 세션 없음"); };
    match open_url_in_browser(&s.auth_url, Some(&req.browser)).await {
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

fn oauth_html_response(ok: bool, msg: &str) -> Resp {
    (StatusCode::OK, [
        (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'")),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
    ], Html(oauth::callback_html(ok, msg))).into_response()
}
async fn get_google_callback(State(state): State<Arc<AppState>>, Query(params): Query<HashMap<String, String>>) -> Resp {
    let Some(code) = params.get("code") else { return oauth_html_response(false, params.get("error").map(String::as_str).unwrap_or("인증 코드가 없습니다")); };
    let Some(st) = params.get("state") else { return oauth_html_response(false, "state 파라미터가 누락되었습니다"); };
    match state.oauth.complete_google_callback(code, st, &state.store, &state.http).await {
        Ok(acc) => oauth_html_response(true, &format!("Antigravity 계정({})이 연결되었습니다! 대시보드로 돌아가세요.", acc.label)),
        Err(e) => oauth_html_response(false, &format!("Antigravity 연결 실패: {e}")),
    }
}

// ---- Sessions, Setup, Update, Prefs, Status & Analytics ----

#[derive(Deserialize, Default)] struct SessionsQuery { limit: Option<usize>, include_agents: Option<bool> }
#[derive(Deserialize, Default)] struct SessionsSearchQuery {
    #[serde(default)] q: String,
    #[serde(default)] provider: Option<String>,
    #[serde(default)] limit: Option<usize>,
    #[serde(default)] include_agents: Option<bool>,
}
#[derive(Deserialize, Default)] struct UpdateCheckQuery { force: Option<String> }
#[derive(Deserialize)] struct PrefsPatchReq { menu_bar_mode: Option<String>, sync_interval_mins: Option<u32>, auto_failover_codex: Option<bool>, auto_failover: Option<AutoFailoverSettings> }
#[derive(Deserialize, Default)] struct AnalyticsQuery { range: Option<String>, format: Option<String> }

async fn get_sessions(Query(q): Query<SessionsQuery>) -> impl IntoResponse {
    let (limit, inc) = (q.limit.unwrap_or(120).clamp(1, 200), q.include_agents.unwrap_or(false));
    Json(tokio::task::spawn_blocking(move || sessions::list_unified_sessions_with_options(limit, inc)).await.unwrap_or_default())
}
async fn get_sessions_search(State(state): State<Arc<AppState>>, Query(q): Query<SessionsSearchQuery>) -> impl IntoResponse {
    let provider = q.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).and_then(|s| match s.to_ascii_lowercase().as_str() {
        "codex" => Some(chat_protocol::Provider::Codex),
        "claude" => Some(chat_protocol::Provider::Claude),
        "antigravity" | "agy" => Some(chat_protocol::Provider::Antigravity),
        _ => None,
    });
    let req = chat_protocol::RemoteSessionSearchQuery {
        q: q.q,
        provider,
        limit: Some(q.limit.unwrap_or(40).clamp(1, 50)),
    };
    Json(chat_api::search_unified_live_and_recent(&state.harness, req, false, q.include_agents.unwrap_or(false)).await)
}
async fn get_session_detail(Path((provider_str, id)): Path<(String, String)>) -> Resp {
    let provider = match provider_str.to_ascii_lowercase().as_str() {
        "codex" => ProviderKind::Codex, "claude" => ProviderKind::Claude, "antigravity" => ProviderKind::Antigravity,
        _ => return err(StatusCode::BAD_REQUEST, "invalid provider"),
    };
    match tokio::task::spawn_blocking(move || sessions::get_session_detail(provider, &id)).await.ok().flatten() {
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
async fn patch_update_prefs(State(state): State<Arc<AppState>>, Json(req): Json<updater::UpdatePrefsReq>) -> impl IntoResponse { Json(state.updater.set_prefs(req).await) }

async fn patch_prefs(State(state): State<Arc<AppState>>, Json(req): Json<PrefsPatchReq>) -> Resp {
    if let Some(m) = req.menu_bar_mode && let Err(e) = state.store.set_menu_bar_mode(m).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    if let Some(mins) = req.sync_interval_mins && let Err(e) = state.store.set_sync_interval_mins(mins).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    if let Some(cfg) = req.auto_failover {
        match state.store.update_auto_failover(cfg).await {
            Ok(saved) if saved.any_provider_enabled() => { let st = Arc::clone(&state); tokio::spawn(async move { run_auto_failover(&st).await; }); }
            Ok(_) => {}
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
        }
    } else if let Some(fo) = req.auto_failover_codex {
        if let Err(e) = state.store.set_auto_failover_codex(fo).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
        if fo { let st = Arc::clone(&state); tokio::spawn(async move { run_auto_failover(&st).await; }); }
    }
    let s = state.store.snapshot_arc().await;
    Json(serde_json::json!({
        "ok": true,
        "menu_bar_mode": s.menu_bar_mode,
        "sync_interval_mins": s.sync_interval_mins,
        "auto_failover": s.auto_failover,
        "auto_failover_codex": s.auto_failover_enabled(ProviderKind::Codex),
    })).into_response()
}

async fn patch_auto_failover(State(state): State<Arc<AppState>>, Json(req): Json<AutoFailoverSettings>) -> Resp {
    match state.store.update_auto_failover(req).await {
        Ok(saved) => {
            if saved.any_provider_enabled() {
                let st = Arc::clone(&state);
                tokio::spawn(async move { run_auto_failover(&st).await; });
            }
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
    let persisted = state.store.snapshot_arc().await;
    let news_snap = state.news.read().await.clone();
    let dash = advisor::build_dashboard(&persisted, news_snap, "en");
    let monthly_usd = dash.summary.monthly_cost_usd + (dash.summary.monthly_cost_krw / 1400.0);
    let mut connected_accounts = 0u32;
    let mut sensitive_terms: Vec<String> = Vec::new();
    for acc in &dash.accounts {
        if acc.enabled { connected_accounts += 1; }
        if let Some(email) = &acc.email { sensitive_terms.push(email.clone()); }
        if !acc.label.trim().is_empty() { sensitive_terms.push(acc.label.clone()); }
    }
    let ctx = recap::RecapAccountContext { monthly_subscription_usd: monthly_usd, connected_accounts, sensitive_terms };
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
async fn post_vault_open_folder() -> Resp {
    let dir = vault::default_vault_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(target_os = "macos")]
    { let _ = tokio::process::Command::new("/usr/bin/open").arg(&dir).status().await; }
    Json(serde_json::json!({ "ok": true, "path": dir.to_string_lossy() })).into_response()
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
async fn activation_response(state: &Arc<AppState>, lang: &str, res: Result<(String, bool, Option<String>), String>, is_nf: impl FnOnce(&str) -> bool) -> Resp {
    match res {
        Ok((l, dr, dn)) => with_dashboard(state, lang, serde_json::json!({ "ok": true, "activated_label": l, "daemon_restarted": dr, "daemon_note": dn })).await,
        Err(e) => err(if is_nf(&e) { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST }, e),
    }
}
async fn post_activate_codex(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let w = Arc::clone(&state);
    match tokio::spawn(async move { switch_active_account(&w, ProviderKind::Codex, &id, "manual").await }).await {
        Ok(r) => activation_response(&state, q.lang(), r, |e| e.contains("찾을 수 없습니다")).await,
        Err(e) => account_worker_error(e),
    }
}
async fn post_activate_claude(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let w = Arc::clone(&state);
    let r = tokio::spawn(async move { switch_active_account(&w, ProviderKind::Claude, &id, "manual").await }).await.unwrap_or_else(|_| Err("Claude 계정 전환 작업이 중단되었습니다".into()));
    activation_response(&state, q.lang(), r, |e| e == CLAUDE_ACCOUNT_NOT_FOUND).await
}
async fn post_activate_antigravity(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(q): Query<LangQuery>) -> Resp {
    let w = Arc::clone(&state);
    let r = tokio::spawn(async move { switch_active_account(&w, ProviderKind::Antigravity, &id, "manual").await }).await.unwrap_or_else(|_| Err("Antigravity 계정 전환 작업이 중단되었습니다".into()));
    activation_response(&state, q.lang(), r, |e| e == ANTIGRAVITY_ACCOUNT_NOT_FOUND).await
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

fn validate_manual_start_5h_target(account: &AccountRecord, req_window_id: Option<&str>, now: DateTime<Utc>) -> Result<(String, String), &'static str> {
    if !account.enabled { return Err("비활성화된 계정의 5h 타이머는 시동할 수 없습니다."); }
    if account.is_weekly_only() { return Err("이 계정은 5시간 세션 한도가 없는 주간 전용 플랜이라 5h 타이머를 시동할 수 없습니다."); }
    let mut idle = startable_5h_windows(account, now).into_iter();
    let Some(id) = req_window_id else {
        return idle.next().ok_or("현재 시동 가능한 유휴 5h 창이 없습니다 (이미 실행 중이거나 주간 전용/주간 한도 소진 계정입니다).");
    };
    if let Some(window) = idle.find(|(wid, _)| wid == id) { return Ok(window); }
    let window = account.windows.iter().find(|w| w.id == id).ok_or("요청한 창이 존재하지 않습니다.")?;
    if !is_primary_5h_window(window) { return Err("요청한 창은 시동 가능한 5시간 세션 창이 아닙니다."); }
    if window.resets_at.is_some_and(|r| r > now) { return Err("요청한 5h 타이머가 이미 실행 중입니다."); }
    if providers::is_5h_window_idle(account, window, now) { return Err("해당 5h 창에 대응하는 주간 한도가 소진되었습니다."); }
    Err("요청한 5h 창은 현재 유휴 상태가 아닙니다.")
}

fn running_5h_reset(account: &AccountRecord, id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    account.windows.iter().find(|w| w.id == id && is_primary_5h_window(w)).and_then(|w| w.resets_at).filter(|&r| r > now)
}

enum Start5hError { AccountNotFound, Rejected(&'static str), Provider(String), Unconfirmed }
impl Start5hError {
    fn message(&self) -> &str {
        match self {
            Self::AccountNotFound => "계정을 찾을 수 없습니다",
            Self::Rejected(m) => m,
            Self::Provider(m) => m,
            Self::Unconfirmed => "시동 요청을 보냈지만 5h 창의 다음 리셋 시각을 확인하지 못했습니다. 자동 시동은 60분 후 다시 시도합니다.",
        }
    }
}

enum Start5hTrigger { Manual, Automatic }
struct Started5hWindow { account: AccountRecord, via: String, label: String, resets_at: DateTime<Utc> }

async fn start_verified_5h_window(state: &AppState, id: &str, req_window_id: Option<&str>, trigger: Start5hTrigger) -> Result<Started5hWindow, Start5hError> {
    let lock = state.account_locks.lock_for_account(id).await;
    let _guard = lock.lock().await;
    let mut target = state.store.account_by_id(id).await.ok_or(Start5hError::AccountNotFound)?;
    let now = Utc::now();
    let (window_id, label) = validate_manual_start_5h_target(&target, req_window_id, now).map_err(Start5hError::Rejected)?;
    let key = format!("{id}:{window_id}");
    if matches!(trigger, Start5hTrigger::Automatic) {
        if is_auto_start_blocked_by_error(target.last_error.as_deref()) { return Err(Start5hError::Rejected("인증 또는 요청 한도 오류로 인해 자동 시동을 일시 보류 중입니다.")); }
        if state.auto_start_last.lock().await.get(&key).is_some_and(|&(until, _)| until > now) { return Err(Start5hError::Rejected("자동 시동 재시도 대기 중입니다.")); }
    }
    let previous = target.credentials.clone();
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
        Err(e) => err(match e { Start5hError::AccountNotFound => StatusCode::NOT_FOUND, Start5hError::Unconfirmed => StatusCode::BAD_GATEWAY, _ => StatusCode::BAD_REQUEST }, e.message()),
    }
}

async fn start_manual_window(state: &AppState, id: &str, req_window_id: Option<&str>) -> Result<(String, String), Start5hError> {
    let started = start_verified_5h_window(state, id, req_window_id, Start5hTrigger::Manual).await?;
    state.notifier.timer_started(&started.account, &started.label);
    Ok((started.via, started.label))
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
const AUTO_REDEEM_MIN_USED_PERCENT: f64 = 1.0;
const AUTO_REDEEM_PRESYNC_FALLBACK_SECS: i64 = 120;

#[derive(Debug, Clone)]
enum AutoRedeemAttempt { Finalized { expires_at: DateTime<Utc> }, RetryAfter { retry_after: DateTime<Utc>, attempts: u32, expires_at: DateTime<Utc> } }
impl AutoRedeemAttempt {
    fn expires_at(&self) -> DateTime<Utc> { match *self { Self::Finalized { expires_at } | Self::RetryAfter { expires_at, .. } => expires_at } }
    fn is_finalized(&self) -> bool { matches!(self, Self::Finalized { .. }) }
    fn ready_at(&self, now: DateTime<Utc>) -> bool { matches!(*self, Self::RetryAfter { retry_after, .. } if now >= retry_after) }
    fn attempts(&self) -> u32 { match *self { Self::RetryAfter { attempts, .. } => attempts, Self::Finalized { .. } => 0 } }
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
fn window_used_percent(w: &QuotaWindow) -> Option<f64> { w.used_percent.or_else(|| w.remaining_percent.map(|r| (100.0 - r).clamp(0.0, 100.0))).map(|u| u.clamp(0.0, 100.0)) }
fn is_non_resettable_overage_window(w: &QuotaWindow) -> bool { w.id.eq_ignore_ascii_case("claude-extra-usage") || w.label.to_ascii_lowercase().contains("extra usage") }

fn window_matches_claude_clear_key(w: &QuotaWindow, clear_key: &str) -> bool {
    if is_non_resettable_overage_window(w) { return false; }
    let (id, label) = (w.id.to_ascii_lowercase(), w.label.to_ascii_lowercase());
    match clear_key {
        "five_hour" => id == "five_hour" || is_primary_5h_window(w),
        "seven_day" => id == "seven_day" || is_aggregate_weekly_window(w),
        "seven_day_opus" => id == "seven_day_opus" || id.contains("opus") || label.contains("opus"),
        "seven_day_sonnet" => id == "seven_day_sonnet" || id.contains("sonnet") || label.contains("sonnet"),
        "seven_day_overage_included" => id.contains("fable") || id.contains("overage_included") || label.contains("fable"),
        "seven_day_cowork" => id == "seven_day_cowork" || id.contains("cowork") || label.contains("cowork"),
        "seven_day_oauth_apps" => id == "seven_day_oauth_apps" || id.contains("oauth") || label.contains("oauth"),
        other => { let n = other.to_ascii_lowercase(); id == n || id.contains(&n) || label.contains(&n) }
    }
}

pub(crate) fn credit_redeemable_usage_windows(account: &AccountRecord, credit: &BankedResetCredit) -> Vec<(String, f64)> {
    const KNOWN: &[&str] = &["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet", "seven_day_overage_included", "seven_day_cowork", "seven_day_oauth_apps"];
    let mut ordered = account.windows.clone();
    sort_windows_for_display(&mut ordered);
    let candidates: Vec<&QuotaWindow> = match account.provider {
        ProviderKind::Claude if !credit.clears.is_empty() => {
            let m: Vec<_> = ordered.iter().filter(|w| credit.clears.iter().any(|k| window_matches_claude_clear_key(w, k))).collect();
            if m.is_empty() && credit.clears.iter().any(|k| !KNOWN.contains(&k.as_str())) { ordered.iter().filter(|w| !is_non_resettable_overage_window(w)).collect() } else { m }
        }
        ProviderKind::Claude | ProviderKind::Codex => ordered.iter().filter(|w| !is_non_resettable_overage_window(w)).collect(),
        ProviderKind::Antigravity => Vec::new(),
    };
    candidates.into_iter().filter_map(|w| window_used_percent(w).filter(|&u| u >= AUTO_REDEEM_MIN_USED_PERCENT).map(|u| (w.label.clone(), u))).collect()
}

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

fn is_credit_due_for_auto_redeem(acc: &AccountRecord, c: &BankedResetCredit, cfg: &AutoRedeemBankedSettings, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    if !acc.enabled || acc.source == AccountSource::Manual || !cfg.provider_enabled(acc.provider) { return false; }
    let (Some(key), Some(exp)) = (auto_redeem_credit_key(acc, c), c.expires_at) else { return false };
    let secs = (exp - now).num_seconds();
    secs > AUTO_REDEEM_MIN_REMAINING_SECS && secs <= i64::from(cfg.normalized_lead_minutes()) * 60 && states.get(&key).is_none_or(|s| s.ready_at(now))
}

fn has_any_due_auto_redeem(store: &PersistedStore, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    store.auto_redeem_banked.enabled && store.accounts.iter().any(|a| a.api_banked_resets.iter().any(|c| is_credit_due_for_auto_redeem(a, c, &store.auto_redeem_banked, states, now)))
}

fn should_keep_awake_for_banked_redeem(store: &PersistedStore, states: &HashMap<String, AutoRedeemAttempt>, now: DateTime<Utc>) -> bool {
    let cfg = &store.auto_redeem_banked;
    if !cfg.enabled { return false; }
    let limit = (i64::from(cfg.normalized_lead_minutes()) + AUTO_REDEEM_KEEP_AWAKE_BUFFER_MINS) * 60;
    store.accounts.iter().any(|acc| {
        acc.enabled && acc.source != AccountSource::Manual && cfg.provider_enabled(acc.provider)
            && acc.api_banked_resets.iter().any(|c| {
                auto_redeem_credit_key(acc, c).is_some_and(|k| !states.get(&k).is_some_and(AutoRedeemAttempt::is_finalized))
                    && !credit_requires_limit_unmet(acc.provider, c)
                    && !credit_redeemable_usage_windows(acc, c).is_empty()
                    && c.expires_at.is_some_and(|exp| { let s = (exp - now).num_seconds(); s > AUTO_REDEEM_MIN_REMAINING_SECS && s <= limit })
            })
    })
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
        .filter(|a| a.enabled && a.source != AccountSource::Manual && cfg.provider_enabled(a.provider))
        .flat_map(|a| a.api_banked_resets.iter().filter_map(move |c| {
            let (key, exp) = (auto_redeem_credit_key(a, c)?, c.expires_at?);
            ((exp - now).num_seconds() > AUTO_REDEEM_MIN_REMAINING_SECS && !states.get(&key).is_some_and(AutoRedeemAttempt::is_finalized)).then_some((a, c, key, exp))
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
    if let Some((acc, c, key, exp)) = armed.into_iter().min_by_key(|(.., exp)| *exp) {
        let trigger = exp - chrono::Duration::minutes(i64::from(cfg.normalized_lead_minutes()));
        let retry = match states.get(&key) { Some(AutoRedeemAttempt::RetryAfter { retry_after, .. }) => *retry_after, _ => trigger };
        let (limit_unmet, has_usage) = (credit_requires_limit_unmet(acc.provider, c), !credit_redeemable_usage_windows(acc, c).is_empty());
        s.next_skip_reason = if limit_unmet { Some(tr(lang, "Limit not reached (usable only at 0%)", "한도 미도달 (0%일 때만 사용 가능)")) }
            else if !has_usage { Some(tr(lang, "Nothing to reset (0% used)", "초기화할 사용량 없음 (0% 사용)")) } else { None }.map(str::to_owned);
        (s.next_credit_label, s.next_account_label, s.next_provider) = (Some(c.label.clone()), Some(acc.label.clone()), Some(acc.provider));
        (s.next_expires_at, s.next_trigger_at, s.next_usable_now, s.next_has_usage) = (Some(exp), Some(retry.max(trigger)), c.usable_now != Some(false), has_usage);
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

#[allow(clippy::too_many_arguments)]
async fn defer_or_finalize_skip(
    state: &AppState,
    key: String,
    now_step: DateTime<Utc>,
    exp: DateTime<Utc>,
    provider: ProviderKind,
    account_label: &str,
    credit_label: &str,
    body_ko: String,
    detail_en: String,
) -> Option<(ProviderKind, String, String)> {
    let finalized = {
        let mut states = state.auto_redeem_state.lock().await;
        if let Some(retry_after) = next_recheck_before_expiry(now_step, exp) {
            states.insert(key, AutoRedeemAttempt::RetryAfter { retry_after, attempts: 0, expires_at: exp });
            false
        } else { states.insert(key, AutoRedeemAttempt::Finalized { expires_at: exp }); true }
    };
    state.record_redeem_attempt(RedeemAttemptRecord {
        at: Utc::now(),
        outcome: if finalized { "skipped" } else { "deferred" },
        provider,
        account_label: account_label.to_owned(),
        credit_label: Some(credit_label.to_owned()),
        detail_ko: Some(body_ko.clone()),
        detail_en: Some(detail_en),
        error: Some(body_ko.clone()),
    });
    finalized.then(|| (provider, format!("⏭️ 리셋권 자동 사용 건너뜀 · {}", provider.display_name()), body_ko))
}

async fn run_auto_redeem_banked_pass(state: &Arc<AppState>) {
    let _g = state.auto_redeem_pass_lock.lock().await;
    let persisted = state.store.snapshot_arc().await;
    let cfg = persisted.auto_redeem_banked.clone();
    if !cfg.enabled { return; }
    let now = Utc::now();
    let due_ids: Vec<String> = {
        let mut states = state.auto_redeem_state.lock().await;
        let cutoff = now - chrono::Duration::hours(6);
        states.retain(|_, st| st.expires_at() > cutoff);
        persisted.accounts.iter().filter(|a| a.api_banked_resets.iter().any(|c| is_credit_due_for_auto_redeem(a, c, &cfg, &states, now))).map(|a| a.id.clone()).collect()
    };
    if due_ids.is_empty() { return; }
    let (mut redeemed_any, notify_on) = (false, persisted.notifications.enabled);

    for acc_id in due_ids {
        let lock = state.account_locks.lock_for_account(&acc_id).await;
        let _ag = lock.lock().await;
        let Some(mut target) = state.store.account_by_id(&acc_id).await else { continue };
        let initial_due: Vec<(String, DateTime<Utc>)> = {
            let (st, tnow) = (state.auto_redeem_state.lock().await, Utc::now());
            target.api_banked_resets.iter().filter(|c| is_credit_due_for_auto_redeem(&target, c, &cfg, &st, tnow))
                .filter_map(|c| Some((auto_redeem_credit_key(&target, c)?, c.expires_at?))).collect()
        };
        if initial_due.is_empty() { continue; }

        let mut acc_synced = false;
        let mut acc_alerts: Vec<(ProviderKind, String, String)> = Vec::new();
        let pre_creds = target.credentials.clone();
        let synced = providers::sync_account_with_mode(&state.http, &mut target, providers::SyncMode::Manual).await;
        let sync_ok = synced && target.last_error.is_none();
        if synced { let _ = state.store.merge_sync_result_guarded(&target, pre_creds.as_ref(), true).await; acc_synced = true; }
        let after_now = Utc::now();
        if !sync_ok {
            let soonest = initial_due.iter().map(|(_, e)| (*e - after_now).num_seconds()).min().unwrap_or(0);
            let sync_err = target.last_error.clone().unwrap_or_else(|| "pre-sync failed".into());
            if !presync_should_fallback(soonest, Some(&sync_err)) {
                let mut states = state.auto_redeem_state.lock().await;
                for (k, exp) in initial_due {
                    // Pre-sync deferrals keep the redeem attempt budget intact; the fallback window bounds them.
                    let attempts = states.get(&k).map_or(0, AutoRedeemAttempt::attempts);
                    states.insert(k, AutoRedeemAttempt::RetryAfter { retry_after: after_now + chrono::Duration::seconds(30), attempts, expires_at: exp });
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
            for (ok, oexp) in &initial_due {
                if !due_credits.iter().any(|(k, _)| k == ok) { states.insert(ok.clone(), AutoRedeemAttempt::Finalized { expires_at: *oexp }); }
            }
            state.bump_auto_redeem_gen();
        }
        let mut seen = HashSet::new();
        due_credits.retain(|(k, _)| seen.insert(k.clone()));

        for (credit_key, credit) in due_credits {
            let Some(exp) = credit.expires_at else { continue };
            let now_step = Utc::now();
            let secs_left = (exp - now_step).num_seconds();
            if secs_left <= AUTO_REDEEM_MIN_REMAINING_SECS {
                if (now_step - exp).num_seconds() <= 6 * 3600 {
                    state.auto_redeem_state.lock().await.insert(credit_key, AutoRedeemAttempt::Finalized { expires_at: exp });
                    let exp_clock = exp.with_timezone(&chrono::Local).format("%H:%M").to_string();
                    let body_ko = format!("{} — {} 만료 시각({exp_clock})을 지나 자동 사용을 실행하지 못했습니다.", target.label, credit.label);
                    state.record_redeem_attempt(RedeemAttemptRecord {
                        at: now_step,
                        outcome: "missed",
                        provider: target.provider,
                        account_label: target.label.clone(),
                        credit_label: Some(credit.label.clone()),
                        detail_ko: Some(format!("만료 시각({exp_clock}) 경과로 미실행")),
                        detail_en: Some(format!("Expired at {exp_clock} before auto-redeem could run")),
                        error: Some(body_ko.clone()),
                    });
                    acc_alerts.push((target.provider, format!("❌ 리셋권 자동 사용 놓침 · {}", target.provider.display_name()), body_ko));
                }
                continue;
            }
            if credit_requires_limit_unmet(target.provider, &credit) {
                if let Some(alert) = defer_or_finalize_skip(
                    state, credit_key, now_step, exp, target.provider, &target.label, &credit.label,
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
                    state, credit_key, now_step, exp, target.provider, &target.label, &credit.label,
                    format!("{} — {} 만료 직전 확인 결과 초기화할 사용량이 0%여서 건너뛰었습니다.", target.label, credit.label),
                    "Nothing to reset (0% used)".into(),
                ).await {
                    acc_alerts.push(alert);
                }
                continue;
            }
            let (usage_before, usage_before_en, mins_left, mut pre_creds) = (
                format_usage_summary(&used_windows),
                format_usage_summary_en(&used_windows),
                ((secs_left + 59) / 60).max(1),
                target.credentials.clone(),
            );
            let max_used_before = used_windows.iter().map(|(_, u)| *u).fold(0.0_f64, f64::max);
            let req_id = auto_redeem_request_id(&credit_key);
            let redeem_res = match target.provider {
                ProviderKind::Codex => providers::codex::consume_reset_credit_with_request_id(&state.http, &mut target, &credit.id, &req_id).await,
                ProviderKind::Claude => providers::claude::consume_reset_credit(&state.http, &mut target, &credit.id).await,
                ProviderKind::Antigravity => continue,
            };
            match redeem_res {
                Ok(outcome) => {
                    tracing::info!("Auto-redeemed expiring banked reset for {} ({}, outcome={outcome}, usage_before={usage_before})", target.label, credit.label);
                    state.auto_redeem_state.lock().await.insert(credit_key, AutoRedeemAttempt::Finalized { expires_at: exp });
                    state.record_redeem_attempt(RedeemAttemptRecord {
                        at: Utc::now(),
                        outcome: "redeemed",
                        provider: target.provider,
                        account_label: target.label.clone(),
                        credit_label: Some(credit.label.clone()),
                        detail_ko: Some(format!("{usage_before} → 초기화됨")),
                        detail_en: Some(format!("{usage_before_en} → reset")),
                        error: None,
                    });
                    providers::sync_account(&state.http, &mut target).await;
                    let _ = state.store.merge_sync_result_guarded(&target, pre_creds.as_ref(), true).await;
                    redeemed_any = true; acc_synced = true;
                    acc_alerts.push((
                        target.provider,
                        format!("✅ 리셋권 자동 사용 완료 · {}", target.provider.display_name()),
                        format!("{} — {} 만료 약 {mins_left}분 전 자동 적용 완료! ({usage_before} → 초기화됨)", target.label, credit.label),
                    ));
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
                            states.insert(credit_key.clone(), AutoRedeemAttempt::RetryAfter { retry_after: retry_at, attempts: att, expires_at: exp });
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
                        let credit_gone = !target.api_banked_resets.iter().any(|c| auto_redeem_credit_key(&target, c).as_deref() == Some(credit_key.as_str()));
                        let max_used_after = credit_redeemable_usage_windows(&target, &credit).iter().map(|(_, u)| *u).fold(0.0_f64, f64::max);
                        if credit_gone && (max_used_after < AUTO_REDEEM_MIN_USED_PERCENT || max_used_before - max_used_after >= 10.0) {
                            tracing::info!("Auto-redeem confirmed after retry already_spent for {} ({}, usage_before={usage_before})", target.label, credit.label);
                            state.record_redeem_attempt(RedeemAttemptRecord {
                                at: Utc::now(),
                                outcome: "redeemed",
                                provider: target.provider,
                                account_label: target.label.clone(),
                                credit_label: Some(credit.label.clone()),
                                detail_ko: Some(format!("{usage_before} → 초기화됨")),
                                detail_en: Some(format!("{usage_before_en} → reset")),
                                error: None,
                            });
                            redeemed_any = true;
                            acc_alerts.push((
                                target.provider,
                                format!("✅ 리셋권 자동 사용 완료 · {}", target.provider.display_name()),
                                format!("{} — {} 만료 약 {mins_left}분 전 자동 적용 완료! ({usage_before} → 초기화됨)", target.label, credit.label),
                            ));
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
                        ));
                    }
                }
            }
        }
        // Flush per-account so completion alerts fire immediately without waiting for later accounts.
        if acc_synced { evaluate_notifications_now(state).await; }
        if notify_on {
            for (provider, title, body) in acc_alerts {
                state.notifier.auto_redeem_event(provider, &title, &body);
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

// ---- Account Switching & Codex Auto-Failover ----

const CLAUDE_ACCOUNT_NOT_FOUND: &str = "Claude 계정을 찾을 수 없습니다";
const ANTIGRAVITY_ACCOUNT_NOT_FOUND: &str = "Antigravity 계정을 찾을 수 없습니다";

/// Saved accounts that match the provider's current local login, as `(id, label)`.
async fn active_local_accounts(state: &AppState, provider: ProviderKind) -> Vec<(String, String)> {
    let persisted = state.store.snapshot_arc().await;
    advisor::build_dashboard(&persisted, NewsSnapshot::default(), "en").accounts.into_iter()
        .filter(|a| a.provider == provider && a.is_active_local).map(|a| (a.id, a.label)).collect()
}

/// Every account switch goes through here: it is recorded for the dashboard, and held bots re-check
/// their quota at once.
async fn switch_active_account(state: &Arc<AppState>, provider: ProviderKind, target_id: &str, trigger: &str) -> Result<(String, bool, Option<String>), String> {
    switch_active_account_from(state, provider, target_id, trigger, None).await
}

fn check_switch_source(expected_from_id: Option<&str>, active_id: Option<&str>) -> Result<(), String> {
    if expected_from_id.is_some() && expected_from_id != active_id {
        return Err("Active local account changed before failover".into());
    }
    Ok(())
}

async fn switch_active_account_from(
    state: &Arc<AppState>, provider: ProviderKind, target_id: &str, trigger: &str, expected_from_id: Option<&str>,
) -> Result<(String, bool, Option<String>), String> {
    let _switch_guard = match provider {
        ProviderKind::Codex => &state.codex_switch_lock,
        ProviderKind::Claude => &state.claude_switch_lock,
        ProviderKind::Antigravity => &state.antigravity_switch_lock,
    }.lock().await;
    let from = active_local_accounts(state, provider).await.into_iter().next();
    let to_label = state.store.account_by_id(target_id).await.map(|a| a.label);
    if let Err(e) = check_switch_source(expected_from_id, from.as_ref().map(|(id, _)| id.as_str())) {
        record_switch_audit(state, provider, from, Some((target_id.to_owned(), to_label)), false, ("skipped", format!("{trigger}: {e}"))).await;
        return Err(e);
    }
    let res = match provider {
        ProviderKind::Codex => activate_codex_internal(state, target_id).await,
        ProviderKind::Claude => activate_claude_internal(state, target_id, expected_from_id).await,
        ProviderKind::Antigravity => activate_antigravity_internal(state, target_id, expected_from_id).await,
    };
    let verified = res.is_ok() && active_local_accounts(state, provider).await.iter().any(|(id, _)| id == target_id);
    record_switch_audit(state, provider, from, Some((target_id.to_owned(), to_label)), verified, match &res {
        Ok(_) => ("switched", trigger.to_owned()),
        Err(e) => ("failed", format!("{trigger}: {e}")),
    }).await;
    if res.is_ok() { state.bots.notify_quota_updated(); }
    res
}

async fn record_switch_audit(
    state: &AppState, provider: ProviderKind, from: Option<(String, String)>, to: Option<(String, Option<String>)>,
    verified: bool, (outcome, reason): (&str, String),
) {
    let (from_account_id, from_label) = from.unzip();
    let (to_account_id, to_label) = to.unzip();
    let record = AccountSwitchAuditRecord {
        timestamp: Utc::now(), provider, from_account_id, from_label, to_account_id, to_label: to_label.flatten(),
        outcome: outcome.into(), reason: Some(reason), verified,
    };
    if let Err(e) = state.store.record_switch_audit(record).await { tracing::warn!("Account switch was not recorded: {e}"); }
}

async fn reset_harness_provider_runtime(harness: &harness::HarnessManager, provider: ProviderKind) {
    let target = chat_api::map_provider(provider);
    harness.retire_provider_pipes(target).await;
    if provider != ProviderKind::Codex {
        let h = harness.clone();
        tokio::spawn(async move { let _ = h.probe_capabilities_fresh().await; });
    }
}

async fn activate_claude_internal(state: &Arc<AppState>, target_id: &str, expected_from_id: Option<&str>) -> Result<(String, bool, Option<String>), String> {
    let res = switch_claude_account(&state.store, &state.http, &state.account_locks, target_id, expected_from_id).await?;
    state.failover_suggested.lock().await.remove(&ProviderKind::Claude);
    reset_harness_provider_runtime(&state.harness, ProviderKind::Claude).await;
    Ok(res)
}

fn merge_live_credentials(account: &mut AccountRecord, live: AccountCredentials) {
    let Some(saved) = account.credentials.as_mut() else { account.credentials = Some(live); return; };
    let keep_saved = match (live.expires_at, saved.expires_at) {
        (Some(local), Some(vault)) => local < vault,
        (None, Some(_)) => account.provider == ProviderKind::Antigravity,
        _ => false,
    };
    if keep_saved { return; }
    if let Some(t) = live.access_token.filter(|s| !s.trim().is_empty()) { saved.access_token = Some(t); }
    if let Some(t) = live.refresh_token.filter(|s| !s.trim().is_empty()) { saved.refresh_token = Some(t); }
    if let Some(t) = live.id_token.filter(|s| !s.trim().is_empty()) { saved.id_token = Some(t); }
    if let Some(o) = live.external_account_id.filter(|s| !s.trim().is_empty()) { saved.external_account_id = Some(o); }
    saved.expires_at = live.expires_at.or(saved.expires_at);
}

fn validate_switch_target(target: &AccountRecord, provider: ProviderKind) -> Result<(), String> {
    if target.provider != provider || !target.enabled || target.credentials.is_none() {
        return Err(format!("전환 가능한 {} 계정이 아닙니다", provider.display_name()));
    }
    Ok(())
}

fn outgoing_local_account(accounts: &[AccountRecord], provider: ProviderKind, email: Option<&str>, live: AccountCredentials) -> AccountRecord {
    let email = email.map(str::trim).filter(|s| !s.is_empty());
    let base = match email {
        Some(e) => format!("{}-local-{}", provider.as_str(), e.to_ascii_lowercase().replace(|c: char| !c.is_ascii_alphanumeric(), "-")),
        None if provider == ProviderKind::Antigravity => "antigravity-keychain-default".into(),
        None => format!("{}-local-default", provider.as_str()),
    };
    let mut id = base.clone();
    for n in 2.. { if accounts.iter().all(|a| a.id != id) { break; } id = format!("{base}-{n}"); }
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
    let changed = format!("기존 {} 계정이 변경되었습니다. 다시 시도하세요", provider.display_name());
    if let Some(id) = resolve_owner(&snap.accounts)? {
        let lock = locks.lock_for_account(&id).await;
        let _g = lock.lock().await;
        if resolve_owner(&store.snapshot_arc().await.accounts)?.as_ref() != Some(&id) { return Err(changed); }
        store.update_account(&id, |acc| merge_live_credentials(acc, live)).await?.ok_or(changed)?;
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

async fn switch_claude_account(store: &Store, http: &Client, locks: &AccountLocks, target_id: &str, expected_from_id: Option<&str>) -> Result<(String, bool, Option<String>), String> {
    let snapshot = store.snapshot_arc().await;
    validate_switch_target(snapshot.accounts.iter().find(|a| a.id == target_id).ok_or(CLAUDE_ACCOUNT_NOT_FOUND)?, ProviderKind::Claude)?;
    let (active, live_local) = providers::claude::read_local_auth_snapshot_checked().await?;
    let mut outgoing_id = advisor::resolve_active_claude_account_id(&snapshot.accounts, &active);
    check_switch_source(expected_from_id, outgoing_id.as_deref())?;
    if active != providers::claude::read_active_local_full_identity() { return Err("로컬 Claude 계정이 변경되었습니다. 다시 시도하세요".into()); }
    let had_local_login = live_local.is_some();
    if let Some((live, email)) = live_local {
        let observed = providers::claude::ActiveLocalIdentity {
            org_uuid: live.external_account_id.clone().or_else(|| active.org_uuid.clone()),
            email: email.or_else(|| active.email.clone()), account_uuid: active.account_uuid.clone(),
        };
        outgoing_id = preserve_outgoing_login(store, locks, ProviderKind::Claude, observed.email.as_deref(), live, |accounts| {
            let owner = advisor::resolve_active_claude_account_id(accounts, &observed);
            if outgoing_id.is_some() && owner != outgoing_id { return Err("로컬 Claude 자격 증명의 소유자를 확인할 수 없습니다".into()); }
            Ok(owner)
        }).await?;
    }
    let lock = locks.lock_for_account(target_id).await;
    let target_guard = lock.lock().await;
    let merged = sync_switch_target(store, http, target_id, ProviderKind::Claude, CLAUDE_ACCOUNT_NOT_FOUND).await?;
    let profile = if merged.last_error.as_deref().is_some_and(is_rate_limit_error) { None } else { providers::claude::fetch_profile_for_account(http, &merged).await };
    if active != providers::claude::read_active_local_full_identity() { return Err("로컬 Claude 계정이 변경되었습니다. 다시 시도하세요".into()); }
    let (note, previous_creds) = providers::claude::activate_local_account_with_previous(&merged, profile.as_ref()).await?;
    drop(target_guard);
    // Local activation has committed. A late save failure must not prevent runtime retirement.
    let save = match (outgoing_id, previous_creds) {
        (Some(id), Some(prev)) if id != target_id => {
            let lock = locks.lock_for_account(&id).await;
            let _g = lock.lock().await;
            store.update_account(&id, |acc| merge_live_credentials(acc, prev)).await
                .and_then(|saved| saved.map(|_| ()).ok_or_else(|| "Outgoing account no longer exists".into()))
        }
        (None, Some(prev)) if !had_local_login => {
            preserve_outgoing_login(store, locks, ProviderKind::Claude, active.email.as_deref(), prev, |_| Ok(None)).await.map(|_| ())
        }
        _ => Ok(()),
    };
    if let Err(e) = save { tracing::warn!("Claude switched but saving the outgoing login failed: {e}"); }
    Ok((merged.label, false, note))
}

async fn activate_antigravity_internal(state: &Arc<AppState>, target_id: &str, expected_from_id: Option<&str>) -> Result<(String, bool, Option<String>), String> {
    let res = switch_antigravity_account(&state.store, &state.http, &state.account_locks, target_id, expected_from_id).await?;
    state.failover_suggested.lock().await.remove(&ProviderKind::Antigravity);
    reset_harness_provider_runtime(&state.harness, ProviderKind::Antigravity).await;
    Ok(res)
}

async fn switch_antigravity_account(store: &Store, http: &Client, locks: &AccountLocks, target_id: &str, expected_from_id: Option<&str>) -> Result<(String, bool, Option<String>), String> {
    validate_switch_target(&store.account_by_id(target_id).await.ok_or(ANTIGRAVITY_ACCOUNT_NOT_FOUND)?, ProviderKind::Antigravity)?;
    let login = providers::antigravity::read_local_auth_credentials_checked().await?;
    if expected_from_id.is_some() {
        // The dashboard uses a cached email. Confirm the owner against the live login too.
        let email = login.as_ref().and_then(|(_, email)| email.as_deref());
        let active_id = advisor::resolve_active_antigravity_account_id(&store.snapshot_arc().await.accounts, email);
        check_switch_source(expected_from_id, active_id.as_deref())?;
    }
    if let Some((live, email)) = login {
        preserve_outgoing_login(store, locks, ProviderKind::Antigravity, email.as_deref(), live, |accounts| outgoing_antigravity_owner(accounts, email.as_deref())).await?;
    }
    let lock = locks.lock_for_account(target_id).await;
    let _g = lock.lock().await;
    let merged = sync_switch_target(store, http, target_id, ProviderKind::Antigravity, ANTIGRAVITY_ACCOUNT_NOT_FOUND).await?;
    Ok((merged.label.clone(), false, providers::antigravity::activate_local_account(&merged).await?))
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

async fn sync_switch_target(store: &Store, http: &Client, target_id: &str, provider: ProviderKind, not_found: &str) -> Result<AccountRecord, String> {
    let mut target = store.account_by_id(target_id).await.ok_or(not_found)?;
    validate_switch_target(&target, provider)?;
    let previous = target.credentials.clone();
    providers::sync_account(http, &mut target).await;
    let merged = store.merge_sync_result_guarded(&target, previous.as_ref(), true).await?.ok_or(not_found)?;
    validate_switch_target(&merged, provider)?;
    let name = provider.display_name();
    if merged.credentials != target.credentials { return Err(format!("{name} 계정이 변경되었습니다. 다시 시도하세요")); }
    if let Some(error) = merged.last_error.as_deref().filter(|e| is_auth_error(e)) { return Err(format!("대상 {name} 계정 인증에 실패했습니다 ({error})")); }
    Ok(merged)
}

async fn activate_codex_internal(state: &Arc<AppState>, target_id: &str) -> Result<(String, bool, Option<String>), String> {
    if let Some(live_creds) = providers::codex::read_local_auth_credentials()
        && let Some(live_aid) = live_creds.external_account_id.as_deref()
        && let Some(cur_id) = state.store.snapshot_arc().await.accounts.iter()
            .find(|a| a.provider == ProviderKind::Codex && a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()) == Some(live_aid))
            .map(|a| a.id.clone())
    {
        let lock = state.account_locks.lock_for_account(&cur_id).await;
        let _g = lock.lock().await;
        let _ = state.store.update_account(&cur_id, |acc| merge_live_credentials(acc, live_creds)).await;
    }
    let mut target = state.store.account_by_id(target_id).await.filter(|a| a.provider == ProviderKind::Codex).ok_or_else(|| "Codex 계정을 찾을 수 없습니다".to_owned())?;
    let has_refresh = target.credentials.as_ref().and_then(|c| c.refresh_token.as_deref()).is_some_and(|s| !s.is_empty());
    if target.source == AccountSource::OAuth || has_refresh {
        if let Some(synced) = sync_account_serialized(state, &target.id).await { target = synced; }
        if let Some(ref e) = target.last_error && is_auth_error(e) { return Err(format!("대상 Codex 계정 인증이 만료되어 전환을 중단했습니다 ({e})")); }
    }
    providers::codex::activate_local_account(&target)?;
    state.failover_suggested.lock().await.remove(&ProviderKind::Codex);
    reset_harness_provider_runtime(&state.harness, ProviderKind::Codex).await;
    let (restarted, note) = match providers::codex::restart_local_daemon().await { Ok(r) => (r, None), Err(e) => (false, Some(e)) };
    Ok((target.label, restarted, note))
}

fn failover_primary_windows(provider: ProviderKind, windows: &[QuotaWindow]) -> Vec<&QuotaWindow> {
    let primary: Vec<_> = windows.iter()
        .filter(|w| !is_non_resettable_overage_window(w) && (is_primary_5h_window(w) || is_aggregate_weekly_window(w)))
        .collect();
    if !primary.is_empty() || provider != ProviderKind::Antigravity { return primary; }
    windows.iter().filter(|w| w.remaining_percent.is_some()).collect()
}

fn has_failover_candidate(store: &PersistedStore, now: DateTime<Utc>) -> bool {
    [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity].into_iter().any(|p| {
        if !store.auto_failover_enabled(p) && !store.notifications.enabled { return false; }
        let mut eligible = 0usize;
        let mut any_depleted = false;
        for a in store.accounts.iter().filter(|a| a.enabled && a.provider == p && a.credentials.is_some()) {
            eligible += 1;
            if routing::is_account_depleted_for_failover_at(a, None, now) { any_depleted = true; }
        }
        eligible >= 2 && any_depleted
    })
}

fn failover_suggestion_key(provider: ProviderKind, cur: &PublicAccount, now: DateTime<Utc>) -> String {
    let mut parts: Vec<String> = failover_primary_windows(provider, &cur.windows)
        .into_iter()
        .filter(|w| w.effective_remaining_pct_at(now).is_some_and(|r| r <= 1.0))
        .map(|w| format!("{}:{}", w.id, w.resets_at.map_or(0, |t| t.timestamp())))
        .collect();
    parts.sort();
    format!("{}|{}", cur.id, parts.join(","))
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
    let cb = telegram_switch_callback(&target.id);
    Some(serde_json::json!({
        "inline_keyboard": [
            [{ "text": format!("⚡ {}로 지금 전환", target.label), "callback_data": cb }],
            [{ "text": "📋 다른 계정 선택 (/switch)", "callback_data": "cb:switch_menu" }]
        ]
    }))
}

fn select_failover_backup<'a>(
    provider: ProviderKind, accounts: &'a [PublicAccount], cur: &PublicAccount,
    active_codex_aid: Option<&str>, protected: &[ProtectedCapacityPolicy], now: DateTime<Utc>,
) -> Option<&'a PublicAccount> {
    let cur_email = cur.email.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let reserve_pct = protected.iter().find(|p| p.provider == provider).map(|p| p.protected_pct).unwrap_or(0.0);
    accounts.iter().filter(|a| {
        if !(a.enabled && a.provider == provider && a.id != cur.id && a.has_credentials && !a.is_active_local) { return false; }
        if a.last_error.as_deref().is_some_and(is_auth_error) { return false; }
        if provider == ProviderKind::Codex && active_codex_aid.is_some_and(|aid| a.external_account_id.as_deref() == Some(aid)) { return false; }
        if a.external_account_id.is_some() && a.external_account_id == cur.external_account_id { return false; }
        if provider == ProviderKind::Antigravity && let (Some(ce), Some(ae)) = (cur_email, a.email.as_deref().map(str::trim).filter(|s| !s.is_empty())) && ce.eq_ignore_ascii_case(ae) {
            return false;
        }
        let quota = routing::resolve_model_quota_at(a, None, now);
        if quota.depleted { return false; }
        let eligible = quota.remaining_pct.map(|r| (r - reserve_pct).max(0.0));
        if eligible.is_some_and(|r| r <= 5.0) { return false; }
        if provider == ProviderKind::Antigravity {
            quota.remaining_pct.is_some_and(|r| (r - reserve_pct) > 5.0)
        } else {
            let prim = failover_primary_windows(provider, &a.windows);
            !prim.is_empty() && prim.iter().all(|w| w.effective_remaining_pct_at(now).is_none_or(|r| r > 5.0)) && prim.iter().any(|w| w.effective_remaining_pct_at(now).is_some_and(|r| (r - reserve_pct) > 5.0))
        }
    }).max_by(|a, b| a.burn_score.partial_cmp(&b.burn_score).unwrap_or(std::cmp::Ordering::Equal))
}

/// Whether this depletion has not been reported in the last 6 hours. The failover pass runs every tick.
async fn first_failover_report(state: &AppState, provider: ProviderKind, key: String, now: DateTime<Utc>) -> bool {
    let mut reported = state.failover_suggested.lock().await;
    let dup = reported.get(&provider).is_some_and(|(k, at)| *k == key && (now - *at) < chrono::Duration::hours(6));
    if !dup { reported.insert(provider, (key, now)); }
    !dup
}

async fn run_auto_failover(state: &Arc<AppState>) {
    let _pass = state.auto_failover_pass_lock.lock().await;
    let persisted = state.store.snapshot_arc().await;
    let now = Utc::now();
    if !has_failover_candidate(&persisted, now) {
        state.failover_suggested.lock().await.clear();
        return;
    }
    let ready: Vec<(ProviderKind, bool)> = {
        let nb = state.failover_not_before.lock().await;
        [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity].into_iter()
            .filter_map(|p| {
                if persisted.auto_failover_enabled(p) {
                    nb.get(&p).is_none_or(|&t| now >= t).then_some((p, true))
                } else if persisted.notifications.enabled {
                    Some((p, false))
                } else {
                    None
                }
            })
            .collect()
    };
    if ready.is_empty() { return; }
    let dash = build_dashboard_full(state, "ko").await;
    for (provider, auto) in ready {
        let active_codex_aid = if provider == ProviderKind::Codex {
            let Some(aid) = providers::codex::read_active_local_account_id() else { continue };
            Some(aid)
        } else { None };
        let Some(cur) = dash.accounts.iter().find(|a| a.provider == provider && a.is_active_local) else {
            state.failover_suggested.lock().await.remove(&provider);
            continue;
        };
        if !routing::resolve_model_quota_at(cur, None, now).depleted {
            state.failover_suggested.lock().await.remove(&provider);
            continue;
        }
        let mut candidates = dash.accounts.clone();
        let mut verified = Vec::new();
        let backup = loop {
            let Some(b) = select_failover_backup(provider, &candidates, cur, active_codex_aid.as_deref(), &dash.protected_capacity, now).cloned() else { break None };
            // An elapsed window only counts as full until a sync says otherwise, so ask before switching to it.
            if !auto || verified.contains(&b.id) || !b.windows.iter().any(|w| w.is_elapsed_at(now)) { break Some(b); }
            let synced = sync_account_serialized(state, &b.id).await;
            match synced.filter(|s| s.last_error.is_none() && s.last_synced_at.is_some_and(|t| t >= now)) {
                Some(s) => {
                    // Choose again: the fresh numbers may leave nothing above the protected reserve.
                    for a in candidates.iter_mut().filter(|a| a.id == b.id) {
                        a.session_5h_mode = Some(s.session_5h_mode());
                        a.windows = s.windows.clone();
                    }
                    verified.push(b.id);
                }
                None => candidates.retain(|a| a.id != b.id),
            }
        };
        let Some(backup) = backup else {
            if auto && first_failover_report(state, provider, format!("no_backup:{}", failover_suggestion_key(provider, cur, now)), now).await {
                let from = Some((cur.id.clone(), cur.label.clone()));
                record_switch_audit(state, provider, from, None, false, ("skipped", "auto_failover: no_backup".into())).await;
            }
            continue;
        };
        let backup_rem = failover_primary_windows(provider, &backup.windows).into_iter()
            .find(|w| is_aggregate_weekly_window(w))
            .or_else(|| failover_primary_windows(provider, &backup.windows).into_iter().next())
            .and_then(|w| w.effective_remaining_pct_at(now)).map(|r| format!("{r:.0}% 남음")).unwrap_or_else(|| "여유 있음".into());

        if !auto {
            let key = failover_suggestion_key(provider, cur, now);
            if first_failover_report(state, provider, key, now).await {
                tracing::info!("{} manual failover suggested: {} (0%) -> {} ({backup_rem})", provider.display_name(), cur.label, backup.label);
                notifier::enqueue_notification(
                    &format!("⚡ {} 0% 한도 소진 · 수동 전환 가능", provider.display_name()),
                    &format!("{} 한도 소진 — 예비 계정 {} ({backup_rem})로 전환할까요? (자동 전환 꺼짐)", cur.label, backup.label),
                    &format!("switch_account:{}:{}", provider.as_str(), backup.id),
                );
            }
            continue;
        }

        tracing::info!("{} auto-failover triggered: {} (0%) -> {} ({backup_rem})", provider.display_name(), cur.label, backup.label);
        match switch_active_account_from(state, provider, &backup.id, "auto_failover", Some(&cur.id)).await {
            Ok((lbl, restarted, _)) => {
                state.failover_not_before.lock().await.insert(provider, now + chrono::Duration::minutes(30));
                state.failover_suggested.lock().await.remove(&provider);
                if persisted.notifications.enabled {
                    let d = if restarted { " · 로컬 Codex 서버 재시작 완료" } else { "" };
                    notifier::enqueue_notification(
                        &format!("⚡ {} 0% 자동 페일오버 완료", provider.display_name()),
                        &format!("{} 한도 소진 → {lbl} ({backup_rem})로 자동 전환했습니다{d}", cur.label),
                        "open_dashboard",
                    );
                }
            }
            Err(e) => {
                state.failover_not_before.lock().await.insert(provider, now + chrono::Duration::minutes(5));
                tracing::warn!("{} auto-failover failed ({} -> {}): {e}", provider.display_name(), cur.label, backup.label);
            }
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
        if !state.store.session_done_enabled().await {
            tracked.clear(); pending_batch.clear(); pending_deadline = None; initialized = false;
            continue;
        }
        let now = Utc::now();
        if last_notified.len() > 128 { last_notified.retain(|_, (ts, _)| (now - *ts).num_minutes() < 120); }
        let Ok(list) = tokio::task::spawn_blocking(|| sessions::list_unified_sessions(40)).await else { continue };
        let (mut all_present, mut now_active) = (HashMap::new(), HashMap::new());
        for s in list {
            let key = format!("{:?}:{}", s.provider, s.id);
            if s.status == "active" && !s.is_background_worker { now_active.insert(key.clone(), s.clone()); }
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

        let ready: Vec<_> = pending_batch.drain(..).filter(|(k, _)| !now_active.contains_key(k))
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
async fn clear_telegram_pairing(state: &AppState) {
    *state.telegram_pairing.lock().await = false;
    *state.telegram_pairing_nonce.write().await = None;
}

async fn run_telegram_bot_loop(state: Arc<AppState>) {
    let (mut offset, mut last_token, mut drained) = (0_i64, None::<String>, false);
    loop {
        let cfg = state.store.telegram_settings().await;
        let is_pairing = *state.telegram_pairing.lock().await;
        let Some(token) = cfg.bot_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned) else {
            last_token = None; offset = 0; drained = false;
            let _ = tokio::time::timeout(Duration::from_secs(60), state.telegram_wake.notified()).await;
            continue;
        };
        if !cfg.enabled && !is_pairing {
            let _ = tokio::time::timeout(Duration::from_secs(60), state.telegram_wake.notified()).await;
            continue;
        }
        if last_token.as_deref() != Some(token.as_str()) { last_token = Some(token.clone()); offset = 0; drained = false; }
        if !drained && cfg.chat_id.is_some() && !is_pairing {
            drained = true;
            if let Ok(stale) = telegram::get_updates(&state.http, &token, -1, 0).await
                && let Some(uid) = stale.last().and_then(|u| u.get("update_id")).and_then(serde_json::Value::as_i64)
            { offset = uid + 1; }
        }
        let poll_timeout = if cfg.chat_id.is_none() || is_pairing { 5 } else { 25 };
        match telegram::get_updates(&state.http, &token, offset, poll_timeout).await {
            Ok(updates) => {
                *state.telegram_last_error.write().await = None;
                for upd in updates {
                    if let Some(uid) = upd.get("update_id").and_then(serde_json::Value::as_i64) { offset = offset.max(uid + 1); }
                    let (st, tok) = (Arc::clone(&state), token.clone());
                    tokio::spawn(async move { handle_telegram_update(&st, &tok, &upd).await; });
                }
            }
            Err(e) => { *state.telegram_last_error.write().await = Some(e); tokio::time::sleep(Duration::from_secs(5)).await; }
        }
    }
}

fn unique_switch_match<T>(mut matches: impl Iterator<Item = T>) -> Result<T, &'static str> {
    let first = matches.next().ok_or("전환할 계정을 찾을 수 없습니다")?;
    if matches.next().is_some() { return Err("여러 계정이 일치합니다. 전체 계정 ID를 사용하세요"); }
    Ok(first)
}
fn telegram_switch_callback(id: &str) -> String {
    if "cb:sw:".len() + id.len() <= 64 { format!("cb:sw:{id}") } else { format!("cb:swp:{}", &id[..id.floor_char_boundary(64 - "cb:swp:".len())]) }
}
fn resolve_telegram_switch<'a>(accounts: &'a [AccountRecord], key: &str, prefix_only: bool) -> Result<&'a AccountRecord, &'static str> {
    if !prefix_only && let Some(exact) = accounts.iter().find(|a| a.id == key) {
        return (exact.enabled && exact.credentials.is_some()).then_some(exact).ok_or("전환할 수 없는 계정입니다");
    }
    unique_switch_match(accounts.iter().filter(|a| a.enabled && a.credentials.is_some() && !key.is_empty() && a.id.starts_with(key)))
}

async fn handle_telegram_update(state: &Arc<AppState>, token: &str, upd: &serde_json::Value) {
    let mut cfg = state.store.telegram_settings().await;
    if let Some(cb) = upd.get("callback_query") {
        let (cb_id, data) = (cb.get("id").and_then(serde_json::Value::as_str).unwrap_or(""), cb.get("data").and_then(serde_json::Value::as_str).unwrap_or(""));
        let Some(chat_id) = cb.pointer("/message/chat/id").and_then(serde_json::Value::as_i64) else { return };
        if cfg.chat_id != Some(chat_id) || !cfg.allow_remote_commands { return; }
        telegram::answer_callback_query(&state.http, token, cb_id, "실행 중...").await;
        if let Some((html, kb)) = bots_client::try_handle_telegram_bot_callback(&state.http, &cfg, chat_id, data).await {
            tg_send(state, token, chat_id, &html, kb).await;
            return;
        }
        if let Some((target_key, prefix_only)) = data.strip_prefix("cb:sw:").or_else(|| data.strip_prefix("cb:switch:")).map(|k| (k, false)).or_else(|| data.strip_prefix("cb:swp:").map(|k| (k, true))) {
            let snap = state.store.snapshot_arc().await;
            let result = match resolve_telegram_switch(&snap.accounts, target_key, prefix_only) {
                Ok(acc) => switch_active_account(state, acc.provider, &acc.id, "telegram").await.map(|sw| (acc.provider.display_name(), sw)),
                Err(e) => Err(e.into()),
            };
            match result {
                Ok((provider, (label, restarted, note))) => {
                    let d = if restarted { " · 백그라운드 서버 재시작 완료" } else { "" };
                    let mut msg = format!("⚡ <b>{provider} 계정 전환 완료</b>\n대상: <code>{}</code>{d}", telegram::escape_html(&label));
                    if let Some(n) = note { msg.push('\n'); msg.push_str(&telegram::escape_html(&n)); }
                    tg_send(state, token, chat_id, &msg, Some(telegram::quick_actions_keyboard())).await;
                }
                Err(e) => { let _ = telegram::send_message(&state.http, token, chat_id, &format!("❌ 전환 실패: {}", telegram::escape_html(&e)), None).await; }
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

    if cfg.chat_id.is_none() || *state.telegram_pairing.lock().await {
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
        let _ = state.store.update_telegram(cfg).await;
        clear_telegram_pairing(state).await;
        let dash = build_dashboard_full(state, "ko").await;
        let welcome = format!(
            "🎉 <b>nocap 텔레그램 연결 완료!</b>\n이제 글로벌 리셋 예고({}), 소진 1순위 변경, 5h 타이머 (5h 한도 계정), 에이전트 작업 완료 알림을 바로 받아보실 수 있습니다.\n\n{}",
            advisor::local_tz_short(), telegram::format_pre_block_safe(&mcp::format_cook_order_text(&dash, None, "ko"), 3500)
        );
        tg_send(state, token, chat_id, &welcome, Some(telegram::quick_actions_keyboard())).await;
        return;
    }
    if cfg.chat_id == Some(chat_id) && cfg.allow_remote_commands { handle_telegram_command(state, token, chat_id, text).await; }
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
                    plan.blocking_reason.unwrap_or_else(|| mcp::format_cook_order_text(&dash, task, "ko"))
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
                        Err(e) => errors.push(format!("• {} ({wlabel}): {}", acc.label, e.message())),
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
            let dash = build_dashboard_full(state, "ko").await;
            let accounts: Vec<_> = dash.accounts.iter().filter(|a| a.enabled && a.has_credentials).collect();
            if accounts.is_empty() {
                let _ = telegram::send_message(&state.http, token, chat_id, "전환 가능한 Codex · Claude · Antigravity 계정이 없습니다.", None).await;
                return;
            }
            let rows: Vec<_> = accounts.into_iter().map(|acc| {
                let badge = match acc.provider { ProviderKind::Codex => "CDX", ProviderKind::Claude => "CLD", ProviderKind::Antigravity => "AGY" };
                let mark = if acc.is_active_local { "✅ " } else { "⚡ " };
                serde_json::json!([{ "text": format!("{mark}{badge} · {} ({})", acc.label, advisor::switch_weekly_percent(acc.provider, &acc.windows)), "callback_data": telegram_switch_callback(&acc.id) }])
            }).collect();
            tg_send(state, token, chat_id, "⚡ <b>전환할 Codex · Claude · Antigravity 계정을 선택하세요</b>", Some(serde_json::json!({ "inline_keyboard": rows }))).await;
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
    let (pairing, nonce, last_err) = (*state.telegram_pairing.lock().await, state.current_pairing_nonce().await, state.telegram_last_error.read().await.clone());
    Json(telegram::build_public_status(cfg, pairing, nonce.as_deref(), last_err)).into_response()
}
async fn get_telegram_status(State(state): State<Arc<AppState>>) -> Resp { telegram_status_json(&state, &state.store.telegram_settings().await).await }

#[derive(Deserialize)] struct TelegramPairReq { bot_token: String, #[serde(default)] chat_id: Option<i64> }
async fn post_telegram_pair(State(state): State<Arc<AppState>>, Json(req): Json<TelegramPairReq>) -> Resp {
    let token = req.bot_token.trim().to_owned();
    let username = match telegram::verify_and_register_bot(&state.http, &token).await { Ok(u) => u, Err(e) => return err(StatusCode::BAD_REQUEST, e) };
    let mut cfg = state.store.telegram_settings().await;
    let same_bot = cfg.bot_token.as_deref() == Some(token.as_str());
    cfg.bot_token = Some(token); cfg.bot_username = Some(username); cfg.enabled = true;
    if let Some(cid) = req.chat_id { cfg.chat_id = Some(cid); cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid))); }
    else if !same_bot { cfg.chat_id = None; cfg.chat_label = None; }
    if let Err(e) = state.store.update_telegram(cfg.clone()).await { return err(StatusCode::INTERNAL_SERVER_ERROR, e); }
    let need_pairing = cfg.chat_id.is_none();
    let nonce = if need_pairing {
        let n = telegram::generate_pairing_nonce();
        *state.telegram_pairing_nonce.write().await = Some((n.clone(), Utc::now() + chrono::Duration::minutes(10)));
        Some(n)
    } else { *state.telegram_pairing_nonce.write().await = None; None };
    *state.telegram_pairing.lock().await = need_pairing;
    *state.telegram_last_error.write().await = None;
    state.telegram_wake.notify_one();
    Json(telegram::build_public_status(&cfg, need_pairing, nonce.as_deref(), None)).into_response()
}

#[derive(Deserialize)]
struct TelegramSettingsPatch { enabled: Option<bool>, notify_alerts: Option<bool>, notify_sessions: Option<bool>, allow_remote_commands: Option<bool>, chat_id: Option<i64> }

async fn patch_telegram_settings(State(state): State<Arc<AppState>>, Json(req): Json<TelegramSettingsPatch>) -> Resp {
    let mut cfg = state.store.telegram_settings().await;
    if let Some(v) = req.enabled { cfg.enabled = v; }
    if let Some(v) = req.notify_alerts { cfg.notify_alerts = v; }
    if let Some(v) = req.notify_sessions { cfg.notify_sessions = v; }
    if let Some(v) = req.allow_remote_commands { cfg.allow_remote_commands = v; }
    if let Some(cid) = req.chat_id {
        cfg.chat_id = Some(cid);
        if cfg.chat_label.is_none() { cfg.chat_label = Some(format!("Chat {}", telegram::mask_chat_id(cid))); }
        clear_telegram_pairing(&state).await;
    }
    match state.store.update_telegram(cfg).await { Ok(saved) => { state.telegram_wake.notify_one(); telegram_status_json(&state, &saved).await } Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e) }
}

async fn post_telegram_test(State(state): State<Arc<AppState>>) -> Resp {
    let cfg = state.store.telegram_settings().await;
    let (Some(token), Some(chat_id)) = (cfg.bot_token.as_deref().filter(|s| !s.is_empty()), cfg.chat_id) else {
        return err(StatusCode::BAD_REQUEST, "먼저 텔레그램 봇 연결(Start)을 완료해 주세요.");
    };
    let html = format!("✅ <b>nocap 텔레그램 테스트 성공!</b>\n글로벌 리셋 예고({}), 소진 1순위 변경, 한도 소진 페일오버, 에이전트 작업 완료 알림이 여기로 바로 도착합니다.", advisor::local_tz_short());
    match telegram::send_message(&state.http, token, chat_id, &html, Some(telegram::quick_actions_keyboard())).await {
        Ok(()) => { *state.telegram_last_error.write().await = None; Json(serde_json::json!({ "ok": true })).into_response() }
        Err(e) => { *state.telegram_last_error.write().await = Some(e.clone()); err(StatusCode::BAD_REQUEST, e) }
    }
}

async fn delete_telegram(State(state): State<Arc<AppState>>) -> Resp {
    clear_telegram_pairing(&state).await;
    *state.telegram_last_error.write().await = None;
    match state.store.update_telegram(TelegramSettings::default()).await {
        Ok(saved) => Json(telegram::build_public_status(&saved, false, None, None)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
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
    fn weekly_only_claude_ultra_and_codex_reject_all_targets() {
        let mut old_manual = session();
        old_manual.id = "manual-session".into();
        for (provider, plan) in [(ProviderKind::Claude, "Ultra ($200)"), (ProviderKind::Codex, "Free")] {
            let acc = account(provider, plan, vec![old_manual.clone(), weekly(100.0)]);
            for id in [None, Some("five_hour"), Some("seven_day"), Some("manual-session")] {
                assert!(validate_manual_start_5h_target(&acc, id, Utc::now()).unwrap_err().contains("주간 전용"));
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
            assert!(validate_manual_start_5h_target(&acc, Some(id), now).unwrap_err().contains(reason));
        }
        acc.enabled = false;
        for id in [None, Some("five_hour")] {
            assert!(validate_manual_start_5h_target(&acc, id, now).unwrap_err().contains("비활성화"));
        }
    }

    #[test]
    fn rejects_exhausted_weekly_running_and_partially_used_sessions() {
        let now = Utc::now();
        let mut acc = account(ProviderKind::Claude, "Max 5x", vec![session(), weekly(0.0)]);
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().contains("주간 한도"));
        acc.windows[1] = weekly(50.0);
        acc.windows[0].resets_at = Some(now + chrono::Duration::hours(1));
        assert!(validate_manual_start_5h_target(&acc, None, now).is_err());
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().contains("이미 실행"));
        acc.windows[0].resets_at = None;
        acc.windows[0].remaining_percent = Some(40.0);
        assert!(validate_manual_start_5h_target(&acc, Some("five_hour"), now).unwrap_err().contains("유휴 상태가 아닙니다"));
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
        let expected = json!({
            "status": "matched", "account_id": acc.id, "next_renewal_date": "2026-12-28",
            "renewal_day": 28, "auto_renew": false, "plan_title": "Max", "renewal_source": "claude_web"
        });
        assert_eq!(body(poll(req.clone()).await).await, expected);
        assert_eq!(store.account_by_id(&acc.id).await.unwrap().billing.renewal_day, Some(15));
        assert!(!store.store_path().exists());
        req["force_override_manual"] = json!(true);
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
            assert_eq!(resolve_telegram_switch(&accounts, k, false).unwrap().id, "key-longer");
        }
        assert!(resolve_telegram_switch(&accounts, "ke", false).unwrap_err().contains("여러"));
        for k in ["key-l", "key-d", "key-local", ""] {
            assert!(resolve_telegram_switch(&accounts, k, false).is_err());
        }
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
        for (org, email) in [(Some("org"), None), (None, Some("USER@example.test"))] {
            assert_eq!(rows.iter().find(|r| matches_claude_oauth(r, org, email)).unwrap().id, "claude-oauth-test");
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
    fn failover_requires_the_original_local_account_but_explicit_switches_do_not() {
        assert!(check_switch_source(Some("depleted"), Some("depleted")).is_ok());
        assert!(check_switch_source(Some("depleted"), Some("manual")).is_err());
        assert!(check_switch_source(Some("depleted"), None).is_err());
        assert!(check_switch_source(None, Some("manual")).is_ok());
        assert!(check_switch_source(None, None).is_ok());
    }

    #[tokio::test]
    async fn updater_only_waits_for_recent_pending_oauth_sessions() {
        let oauth = Arc::new(OAuthManager::new());
        let recent = RecentOAuthSessions::default();
        recent.track("missing".into());
        assert!(!recent.has_waiting_session(&oauth));
        let store = Arc::new(Store::test_fixture(PersistedStore::default()));
        let session = oauth.start(ProviderKind::Antigravity, None, store, Client::new()).await.unwrap();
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

    #[test]
    fn antigravity_target_requires_an_enabled_antigravity_account_with_credentials() {
        let p = ProviderKind::Antigravity;
        let mut acc = account("target", p);
        assert!(validate_switch_target(&acc, p).is_ok());
        assert!(validate_switch_target(&account("other", ProviderKind::Codex), p).is_err());
        acc.enabled = false;
        assert!(validate_switch_target(&acc, p).is_err());
        acc.enabled = true;
        acc.credentials = None;
        assert!(validate_switch_target(&acc, p).is_err());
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
        assert!(select_due_overage_account_ids(&accounts, &attempts, (t0, w0), (t0 + Duration::from_secs(60), w0 + chrono::Duration::seconds(60))).is_empty());
        let at_2m = (t0 + Duration::from_secs(120), w0 + chrono::Duration::seconds(120));
        assert_eq!(select_due_overage_account_ids(&accounts, &attempts, (t0, w0), at_2m), vec!["codex-overage"]);
        attempts.insert("codex-overage".into(), at_2m);
        let at_5m = (t0 + Duration::from_secs(300), w0 + chrono::Duration::seconds(300));
        assert_eq!(select_due_overage_account_ids(&accounts, &attempts, (t0, w0), at_5m), vec!["codex-overage", "claude-overage"]);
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
        let v = serde_json::to_value(DashboardOut { dash, auto_redeem_status: Some(summary), auto_failover_status: store.auto_failover_status_summary() }).unwrap();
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

    #[test]
    fn three_provider_failover_and_primary_window_eligibility() {
        let now = Utc::now();
        let all_on = AutoFailoverSettings { enabled: true, codex: true, claude: true, antigravity: true };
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
        let picked = select_failover_backup(ProviderKind::Claude, &dash_c.accounts, cur_c, None, &dash_c.protected_capacity, now);
        assert_eq!(picked.map(|a| a.id.as_str()), Some("claude-bak"));

        // A backup last seen at 0% counts as full once its window's reset time has passed, and only then
        let mut dash_refilled = dash_c.clone();
        let refilled = dash_refilled.accounts.iter_mut().find(|a| a.id == "claude-bak").unwrap();
        refilled.windows[0].remaining_percent = Some(0.0);
        refilled.windows[0].used_percent = Some(100.0);
        refilled.windows[0].resets_at = Some(now + chrono::Duration::minutes(5));
        let pick_at = |at| select_failover_backup(ProviderKind::Claude, &dash_refilled.accounts, cur_c, None, &dash_refilled.protected_capacity, at).map(|a| a.id.as_str());
        assert_eq!(pick_at(now), None);
        assert_eq!(pick_at(now + chrono::Duration::minutes(6)), Some("claude-bak"));

        // Manual mode (default): auto_failover_enabled is false, yet suggestion candidate is detected when notifications are enabled
        let mut store_manual = PersistedStore { accounts: vec![c_cur, c_bak], ..Default::default() };
        assert!(!store_manual.auto_failover_enabled(ProviderKind::Claude));
        assert!(has_failover_candidate(&store_manual, now));
        store_manual.notifications.enabled = false;
        assert!(!has_failover_candidate(&store_manual, now));

        // Suggestion dedup key stays stable for same reset window and changes on new reset cycle
        let k1 = failover_suggestion_key(ProviderKind::Claude, cur_c, now);
        let mut cur_c_next = cur_c.clone();
        cur_c_next.windows[0].resets_at = Some(now + chrono::Duration::hours(7));
        let k2 = failover_suggestion_key(ProviderKind::Claude, &cur_c_next, now);
        assert_ne!(k1, k2);

        // Action parsing for one-click switch suggestions
        assert_eq!(parse_switch_account_action("switch_account:claude:claude-bak"), Some((Some(ProviderKind::Claude), "claude-bak")));
        assert_eq!(parse_switch_account_action("switch_account:codex:acc-1"), Some((Some(ProviderKind::Codex), "acc-1")));
        assert_eq!(parse_switch_account_action("switch_account:antigravity:agy-2"), Some((Some(ProviderKind::Antigravity), "agy-2")));
        assert_eq!(parse_switch_account_action("switch_account:"), None);
        assert_eq!(parse_switch_account_action("open_dashboard"), None);
        assert!(telegram_notice_enabled("switch_account:claude:claude-bak", "⚡ Claude 0% 한도 소진 · 수동 전환 가능", false, true));
        assert!(!telegram_notice_enabled("switch_account:claude:claude-bak", "⚡ Claude 0% 한도 소진 · 수동 전환 가능", true, false));

        // Antigravity: active depleted (model bucket 0%), healthy backup with distinct email qualifies
        let mut a_cur = account("agy-cur", ProviderKind::Antigravity);
        a_cur.email = Some("one@example.com".into());
        a_cur.credentials = Some(AccountCredentials::default());
        a_cur.windows = vec![qwin("agy-0-0-gemini-session", "Gemini Session (5h)", Some(18_000), 0.0, Some(now + chrono::Duration::hours(3)))];
        let mut a_bak = account("agy-bak", ProviderKind::Antigravity);
        a_bak.email = Some("two@example.com".into());
        a_bak.credentials = Some(AccountCredentials::default());
        a_bak.windows = vec![qwin("agy-0-0-gemini-session", "Gemini Session (5h)", Some(18_000), 90.0, Some(now + chrono::Duration::hours(4)))];
        let store_a = mk_store(vec![a_cur, a_bak]);
        assert!(has_failover_candidate(&store_a, now));
        let mut dash_a = advisor::build_dashboard(&store_a, NewsSnapshot::default(), "en");
        mark_active(&mut dash_a, "agy-cur");
        let cur_a = dash_a.accounts.iter().find(|a| a.id == "agy-cur").unwrap();
        assert_eq!(select_failover_backup(ProviderKind::Antigravity, &dash_a.accounts, cur_a, None, &dash_a.protected_capacity, now).map(|a| a.id.as_str()), Some("agy-bak"));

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
        assert_eq!(select_failover_backup(ProviderKind::Codex, &dash_x.accounts, cur_x, Some("acct-1"), &dash_x.protected_capacity, now).map(|a| a.id.as_str()), Some("codex-bak"));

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
}
