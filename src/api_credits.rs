//! macOS Keychain-backed API credit vault, expiry-first Cook Order router,
//! billing-cycle spend tracker, live multi-provider Studio runner, and
//! localhost-only authenticated auto-rotating OpenAI/Anthropic proxy (`/v1/*`).

use crate::{models::*, perks, store::Store};
use axum::{
    Json,
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use serde::{Deserialize, Deserializer as _, Serialize, de};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock, mpsc::UnboundedSender};
use uuid::Uuid;

pub const KEYCHAIN_SERVICE: &str = "nocap-api-credit-key";
pub const ADMIN_KEYCHAIN_SERVICE: &str = "nocap-api-credit-admin-key";
#[allow(dead_code)]
pub const LOCAL_PROXY_OPENAI_BASE: &str = "http://127.0.0.1:4747/v1";
#[allow(dead_code)]
pub const LOCAL_PROXY_ANTHROPIC_BASE: &str = "http://127.0.0.1:4747/v1/anthropic";

const MAX_RECENT_CALLS: usize = 40;
const MAX_SSE_LINE_BUF_BYTES: usize = 8 * 1024 * 1024;
const NEGATIVE_KEYCHAIN_CACHE_TTL: Duration = Duration::from_secs(300);
const UNSUPPORTED_ACCOUNT_COOLDOWN: Duration = Duration::from_secs(600);
const OPENAI_API_BASE: &str = "https://api.openai.com";
const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const KRW_PER_USD_ESTIMATE: f64 = 1450.0;

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static PROXY_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static HOST_IANA_TZ: OnceLock<Option<String>> = OnceLock::new();

fn build_http_client(read_timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(read_timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("nocap/1.7")
        .build()
        .expect("initialize non-redirecting HTTP client")
}
fn shared_http_client() -> reqwest::Client { HTTP_CLIENT.get_or_init(|| build_http_client(180)).clone() }
fn shared_proxy_http_client() -> reqwest::Client { PROXY_HTTP_CLIENT.get_or_init(|| build_http_client(300)).clone() }
fn cached_host_iana_tz() -> Option<&'static str> { HOST_IANA_TZ.get_or_init(perks::detect_host_iana_tz).as_deref() }

pub fn server_port() -> u16 {
    static PORT: OnceLock<u16> = OnceLock::new();
    *PORT.get_or_init(|| {
        std::env::var("NOCAP_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(4747)
    })
}

pub fn local_proxy_openai_base() -> String { format!("http://127.0.0.1:{}/v1", server_port()) }
pub fn local_proxy_anthropic_base() -> String { format!("http://127.0.0.1:{}/v1/anthropic", server_port()) }

struct ProviderMeta {
    perk_id: &'static str,
    keys_url: &'static str,
    balance_url: &'static str,
    admin_keys_url: Option<&'static str>,
    models_url: &'static str,
}

fn provider_meta(provider: ProviderKind) -> ProviderMeta {
    match provider {
        ProviderKind::Codex => ProviderMeta {
            perk_id: "openai_api_credits",
            keys_url: "https://platform.openai.com/api-keys",
            balance_url: "https://platform.openai.com/settings/organization/billing/credit-grants",
            admin_keys_url: Some("https://platform.openai.com/settings/organization/admin-keys"),
            models_url: "https://api.openai.com/v1/models",
        },
        ProviderKind::Claude => ProviderMeta {
            perk_id: "claude_api_credits",
            keys_url: "https://console.anthropic.com/settings/keys",
            balance_url: "https://platform.claude.com/spending/billing",
            admin_keys_url: Some("https://platform.claude.com/settings/admin-keys"),
            models_url: "https://api.anthropic.com/v1/models",
        },
        ProviderKind::Antigravity => ProviderMeta {
            perk_id: "google_api_credits",
            keys_url: "https://aistudio.google.com/apikey",
            balance_url: "https://console.cloud.google.com/billing",
            admin_keys_url: None,
            models_url: "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000",
        },
    }
}

#[derive(Debug, Clone)]
pub enum ProxyAuth {
    LocalClient,
    ClaudeSession { thread_id: String, selector: String },
    BotRun { account_id: String },
}

// The bot host and the HTTP manager share a local proxy, but not a manager handle.
// Scope each short-lived grant to that proxy and never pass the local client token to a CLI.
struct BotRunGrant { proxy_token: String, account_id: String }
static BOT_RUN_TOKENS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, BotRunGrant>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct BotRunToken(String);

impl BotRunToken {
    pub(crate) fn as_str(&self) -> &str { &self.0 }
}

impl Drop for BotRunToken {
    fn drop(&mut self) { revoke_bot_run_token(&self.0); }
}

pub(crate) fn mint_bot_run_token(proxy_token: &str, account_id: &str) -> Option<BotRunToken> {
    if proxy_token.is_empty() || !proxy_token.bytes().all(|b| b.is_ascii_graphic())
        || account_id.trim().is_empty() || account_id == "auto" {
        return None;
    }
    let token = format!("nocap_bot_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    BOT_RUN_TOKENS.lock().unwrap_or_else(|e| e.into_inner()).insert(token.clone(), BotRunGrant {
        proxy_token: proxy_token.to_owned(), account_id: account_id.to_owned(),
    });
    Some(BotRunToken(token))
}

pub(crate) fn revoke_bot_run_token(token: &str) {
    BOT_RUN_TOKENS.lock().unwrap_or_else(|e| e.into_inner()).remove(token);
}

#[derive(Debug, Clone)]
struct SessionProxyGrant { thread_id: String, selector: String }

pub type ClaudeRouteHook = Arc<dyn Fn(String, String, String, usize) + Send + Sync>;

fn tr<'a>(lang: &str, en: &'a str, ko: &'a str) -> &'a str { if lang == "ko" { ko } else { en } }

struct KeySlot {
    service: &'static str,
    cache: RwLock<HashMap<String, String>>,
    fail_cache: RwLock<HashMap<String, Instant>>,
}

impl KeySlot {
    fn new(service: &'static str) -> Self {
        Self { service, cache: RwLock::new(HashMap::new()), fail_cache: RwLock::new(HashMap::new()) }
    }

    async fn check_cache(&self, id: &str, lang: &str) -> Result<Option<String>, String> {
        if let Some(hit) = self.cache.read().await.get(id).cloned() { return Ok(Some(hit)); }
        if self.fail_cache.read().await.get(id).is_some_and(|until| *until > Instant::now()) {
            return Err(tr(lang, "Access to macOS Keychain was denied or failed recently. Try again in a moment.", "최근 macOS Keychain 접근이 거부되었거나 실패했습니다. 잠시 후 다시 시도해 주세요.").into());
        }
        Ok(None)
    }

    async fn save(&self, lock: &Mutex<()>, account_id: &str, raw_key: &str, label: &str, lang: &str) -> Result<String, String> {
        let trimmed = raw_key.trim();
        validate_account_key_id(account_id, lang)?;
        validate_raw_key_shape(trimmed, lang)?;
        let line = build_keychain_add_line_for_service(self.service, account_id, trimmed, lang)?;
        #[cfg(target_os = "macos")]
        {
            let _guard = lock.lock().await;
            write_keychain_line(&line, lang).await?;
            if read_keychain_secret_for_service(self.service, account_id, lang).await?.as_deref() != Some(trimmed) {
                return Err(tr(lang, &format!("Could not verify the {label} after saving it to macOS Keychain. Check Keychain permissions."), &format!("macOS Keychain {label} 저장 후 검증에 실패했습니다. Keychain 접근 권한을 확인해 주세요.")).to_owned());
            }
            self.cache.write().await.insert(account_id.to_owned(), trimmed.to_owned());
            self.fail_cache.write().await.remove(account_id);
            Ok(mask_api_key(trimmed))
        }
        #[cfg(not(target_os = "macos"))]
        { let _ = (lock, line); Err(tr(lang, &format!("Secure storage for the {label} is currently available only in macOS Keychain."), &format!("{label} 안전 저장소는 현재 macOS Keychain에서만 지원됩니다.")).to_owned()) }
    }

    async fn load(&self, lock: &Mutex<()>, account_id: &str, is_fixture: bool, lang: &str) -> Result<Option<String>, String> {
        validate_account_key_id(account_id, lang)?;
        if is_fixture { return Ok(self.cache.read().await.get(account_id).cloned()); }
        if let Some(hit) = self.check_cache(account_id, lang).await? { return Ok(Some(hit)); }
        #[cfg(target_os = "macos")]
        {
            let _guard = lock.lock().await;
            if let Some(hit) = self.check_cache(account_id, lang).await? { return Ok(Some(hit)); }
            match read_keychain_secret_for_service(self.service, account_id, lang).await {
                Ok(Some(secret)) => {
                    self.cache.write().await.insert(account_id.to_owned(), secret.clone());
                    self.fail_cache.write().await.remove(account_id);
                    Ok(Some(secret))
                }
                Ok(None) => Ok(None),
                Err(e) => {
                    self.fail_cache.write().await.insert(account_id.to_owned(), Instant::now() + NEGATIVE_KEYCHAIN_CACHE_TTL);
                    Err(e)
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        { let _ = lock; Ok(None) }
    }

    async fn delete(&self, lock: &Mutex<()>, account_id: &str, is_fixture: bool, lang: &str) -> Result<(), String> {
        if validate_account_key_id(account_id, lang).is_err() {
            self.cache.write().await.remove(account_id);
            return Ok(());
        }
        let _guard = lock.lock().await;
        #[cfg(test)]
        if is_fixture && self.fail_cache.read().await.contains_key(account_id) { return Err("fixture delete failed".into()); }
        #[cfg(target_os = "macos")]
        if !is_fixture { delete_keychain_secret_for_service(self.service, account_id, lang).await?; }
        #[cfg(not(any(test, target_os = "macos")))]
        let _ = (is_fixture, lang);
        self.cache.write().await.remove(account_id);
        self.fail_cache.write().await.remove(account_id);
        Ok(())
    }
}

#[derive(Clone)]
pub struct ApiCreditsManager {
    keys: Arc<KeySlot>,
    admin_keys: Arc<KeySlot>,
    cooldowns: Arc<RwLock<HashMap<String, Instant>>>,
    session_tokens: Arc<std::sync::RwLock<HashMap<String, SessionProxyGrant>>>,
    claude_route_hook: Arc<std::sync::Mutex<Option<ClaudeRouteHook>>>,
    proxy_token: Arc<String>,
    keychain_lock: Arc<Mutex<()>>,
    discovery_lock: Arc<Mutex<()>>,
    recent_calls: Arc<RwLock<VecDeque<RecentApiCall>>>,
    http: reqwest::Client,
    proxy_http: reqwest::Client,
    #[cfg(test)]
    native_fixture: Option<Arc<dyn Fn(reqwest::Request) -> reqwest::Response + Send + Sync>>,
}

impl Default for ApiCreditsManager {
    fn default() -> Self { Self::new() }
}

impl ApiCreditsManager {
    pub fn new() -> Self { Self::with_proxy_token(load_or_create_proxy_token()) }

    pub fn with_proxy_token(token: String) -> Self {
        Self {
            keys: Arc::new(KeySlot::new(KEYCHAIN_SERVICE)),
            admin_keys: Arc::new(KeySlot::new(ADMIN_KEYCHAIN_SERVICE)),
            cooldowns: Arc::new(RwLock::new(HashMap::new())),
            session_tokens: Arc::new(std::sync::RwLock::new(HashMap::new())),
            claude_route_hook: Arc::new(std::sync::Mutex::new(None)),
            proxy_token: Arc::new(token),
            keychain_lock: Arc::new(Mutex::new(())),
            discovery_lock: Arc::new(Mutex::new(())),
            recent_calls: Arc::new(RwLock::new(VecDeque::with_capacity(MAX_RECENT_CALLS))),
            http: shared_http_client(),
            proxy_http: shared_proxy_http_client(),
            #[cfg(test)]
            native_fixture: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn native_test_fixture(
        keys: HashMap<String, String>,
        upstream: impl Fn(reqwest::Request) -> reqwest::Response + Send + Sync + 'static,
    ) -> Self {
        let mut m = Self::with_proxy_token("synthetic".into());
        m.keys = Arc::new(KeySlot { service: KEYCHAIN_SERVICE, cache: RwLock::new(keys), fail_cache: RwLock::new(HashMap::new()) });
        m.native_fixture = Some(Arc::new(upstream));
        m
    }

    fn has_fixture(&self) -> bool {
        #[cfg(test)] { self.native_fixture.is_some() }
        #[cfg(not(test))] { false }
    }

    pub fn proxy_token(&self) -> &str { self.proxy_token.as_str() }

    pub fn mint_session_proxy_token(&self, thread_id: &str, selector: &str) -> String {
        let token = format!("nocap_sess_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut map = self.session_tokens.write().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, g| g.thread_id != thread_id);
        map.insert(token.clone(), SessionProxyGrant { thread_id: thread_id.to_owned(), selector: selector.to_owned() });
        token
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn revoke_session_proxy_token(&self, token: &str) {
        self.session_tokens.write().unwrap_or_else(|e| e.into_inner()).remove(token);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_claude_route_hook(&self, hook: ClaudeRouteHook) {
        *self.claude_route_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn revoke_session_proxy_tokens(&self, thread_id: &str) {
        self.session_tokens.write().unwrap_or_else(|e| e.into_inner()).retain(|_, g| g.thread_id != thread_id);
    }

    pub fn authenticate_proxy_token(&self, presented: &str) -> Option<ProxyAuth> {
        let candidate = presented.trim();
        if candidate.is_empty() { return None; }
        if constant_time_eq(candidate.as_bytes(), self.proxy_token.as_bytes()) {
            return Some(ProxyAuth::LocalClient);
        }
        if candidate.starts_with("nocap_bot_") {
            let grants = BOT_RUN_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
            return grants.iter().find(|(token, grant)| {
                constant_time_eq(candidate.as_bytes(), token.as_bytes())
                    && constant_time_eq(self.proxy_token.as_bytes(), grant.proxy_token.as_bytes())
            }).map(|(_, grant)| ProxyAuth::BotRun { account_id: grant.account_id.clone() });
        }
        let map = self.session_tokens.read().unwrap_or_else(|e| e.into_inner());
        let mut matched = None;
        for (tok, grant) in map.iter() {
            if constant_time_eq(candidate.as_bytes(), tok.as_bytes()) {
                matched = Some(ProxyAuth::ClaudeSession { thread_id: grant.thread_id.clone(), selector: grant.selector.clone() });
            }
        }
        matched
    }

    #[allow(dead_code)]
    pub async fn is_in_cooldown(&self, account_id: &str) -> bool {
        self.cooldowns.read().await.get(account_id).is_some_and(|until| *until > Instant::now())
    }
    pub async fn set_cooldown(&self, account_id: &str, dur: Duration) {
        self.cooldowns.write().await.insert(account_id.to_owned(), Instant::now() + dur);
    }
    pub async fn clear_cooldown(&self, account_id: &str) { self.cooldowns.write().await.remove(account_id); }

    pub async fn reset_exhausted(&self, store: &Store, account_id: &str) -> Result<(), String> {
        store.update_api_credit_vault(account_id, |slot| {
            if let Some(meta) = slot {
                meta.exhausted_cycle_key = None;
                meta.last_error = None;
            }
        }).await?;
        self.clear_cooldown(account_id).await;
        Ok(())
    }

    async fn apply_pending_unsupported(&self, ids: &[String]) {
        if ids.is_empty() { return; }
        let until = Instant::now() + UNSUPPORTED_ACCOUNT_COOLDOWN;
        let mut map = self.cooldowns.write().await;
        for id in ids { map.insert(id.clone(), until); }
    }

    pub async fn persist_verified_key(
        &self, store: &Store, account_id: &str, provider: ProviderKind, raw_key: &str, verified_models: Vec<String>,
    ) -> Result<String, String> {
        let hint = self.save_key(account_id, raw_key, "en").await?;
        let snapshot = store.snapshot_arc().await;
        let now = Utc::now();
        let cycle = snapshot.accounts.iter().find(|a| a.id == account_id)
            .map(|a| current_cycle_key(a, &snapshot, now))
            .unwrap_or_else(|| now.format("%Y-%m").to_string());
        store.update_api_credit_vault(account_id, |slot| {
            let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
            meta.has_key = true;
            meta.key_hint = Some(hint.clone());
            meta.verified_at = Some(now);
            meta.last_error = None;
            meta.exhausted_cycle_key = None;
            if meta.cycle_key.is_none() { meta.cycle_key = Some(cycle.clone()); }
            meta.verified_models = verified_models.clone();
        }).await?;
        let perk_id = provider_meta(provider).perk_id;
        let tz = cached_host_iana_tz();
        let country = snapshot.default_country.clone();
        let _ = store.update_account_if_changed(account_id, |a| {
            ((), perks::toggle_claimed_perk(a, perk_id, true, country.as_deref(), tz).map(|(_, c)| c).unwrap_or(false))
        }).await;
        Ok(hint)
    }

    pub async fn discover_local_api_keys(&self, store: &Store) -> LocalKeyDiscoveryResult {
        const MAX_CANDIDATES: usize = 3;
        let _guard = self.discovery_lock.lock().await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut by_provider: HashMap<ProviderKind, Vec<String>> = HashMap::new();
        let mut push = |p: ProviderKind, raw: &str| {
            let list = by_provider.entry(p).or_default();
            if list.len() <= MAX_CANDIDATES
                && let Some(key) = validate_discovered_key_for_provider(p, raw)
                && !list.contains(&key)
            {
                list.push(key);
            }
        };

        let env_third_party = ["OPENAI_BASE_URL", "OPENAI_API_BASE"]
            .iter().any(|v| std::env::var(v).ok().is_some_and(|r| is_third_party_openai_base_url(&r)));
        for (env_name, provider) in [
            ("OPENAI_API_KEY", ProviderKind::Codex),
            ("ANTHROPIC_API_KEY", ProviderKind::Claude),
            ("GEMINI_API_KEY", ProviderKind::Antigravity),
            ("GOOGLE_API_KEY", ProviderKind::Antigravity),
        ] {
            if (provider != ProviderKind::Codex || !env_third_party) && let Ok(val) = std::env::var(env_name) {
                push(provider, &val);
            }
        }

        let (profile_matches, profile_third_party) = tokio::time::timeout(
            Duration::from_secs(5), tokio::task::spawn_blocking(scan_shell_profiles),
        ).await.ok().and_then(Result::ok).unwrap_or_default();

        let skip_codex = env_third_party || profile_third_party;
        for (p, key) in profile_matches {
            if p != ProviderKind::Codex || !skip_codex { push(p, &key); }
        }
        if skip_codex { by_provider.remove(&ProviderKind::Codex); }

        let snapshot = store.snapshot_arc().await;
        let pool = build_credit_pool(&snapshot, Utc::now());
        let (mut imported, mut skipped_ambiguous, mut scanned_candidates) = (0, 0, 0);
        let mut to_verify = Vec::new();
        let has_existing_key = |snap: &PersistedStore, p: ProviderKind| {
            snap.accounts.iter().any(|a| a.provider == p && snap.api_credit_vaults.get(&a.id).is_some_and(|v| v.has_key))
        };

        for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
            let candidates = by_provider.remove(&provider).unwrap_or_default();
            if candidates.is_empty() { continue; }
            let total_enabled = snapshot.accounts.iter().filter(|a| a.enabled && a.provider == provider).count();
            let bounded = candidates.len().min(MAX_CANDIDATES);
            scanned_candidates += bounded;
            if has_existing_key(&snapshot, provider) {
                if total_enabled > 1 && pool.iter().any(|a| a.provider == provider && !a.has_key && a.monthly_allowance_usd > 0.0) {
                    skipped_ambiguous += bounded;
                }
                continue;
            }
            match pick_discovery_target(&pool, total_enabled, provider, candidates.len()) {
                DiscoveryTarget::Selected(acc) => if let Some(key) = candidates.into_iter().next() {
                    to_verify.push((provider, acc.account_id.clone(), key));
                },
                DiscoveryTarget::Ambiguous => skipped_ambiguous += bounded,
                DiscoveryTarget::NoTarget => {}
            }
        }

        let verified = futures_util::future::join_all(to_verify.into_iter().map(|(provider, account_id, key)| async move {
            let rem = deadline.saturating_duration_since(Instant::now());
            let models = if rem.is_zero() { None } else { tokio::time::timeout(rem, self.verify_key(provider, &key, "en")).await.ok().and_then(Result::ok) };
            (provider, account_id, key, models)
        })).await;

        for (provider, account_id, key, models) in verified {
            let Some(models) = models else { continue };
            let fresh = store.snapshot_arc().await;
            if !has_existing_key(&fresh, provider)
                && self.persist_verified_key(store, &account_id, provider, &key, models).await.is_ok()
            {
                imported += 1;
            }
        }
        LocalKeyDiscoveryResult { imported, scanned_candidates, skipped_ambiguous }
    }

    pub async fn save_key(&self, account_id: &str, raw_key: &str, lang: &str) -> Result<String, String> {
        let hint = self.keys.save(&self.keychain_lock, account_id, raw_key, tr(lang, "API key", "API 키"), lang).await?;
        self.cooldowns.write().await.remove(account_id);
        Ok(hint)
    }
    pub async fn load_key(&self, account_id: &str, lang: &str) -> Result<Option<String>, String> {
        self.keys.load(&self.keychain_lock, account_id, self.has_fixture(), lang).await
    }
    pub async fn delete_key(&self, account_id: &str, lang: &str) -> Result<(), String> {
        self.keys.delete(&self.keychain_lock, account_id, self.has_fixture(), lang).await?;
        self.cooldowns.write().await.remove(account_id);
        Ok(())
    }
    pub async fn save_admin_key(&self, account_id: &str, raw_key: &str, lang: &str) -> Result<String, String> {
        self.admin_keys.save(&self.keychain_lock, account_id, raw_key, tr(lang, "Admin key", "Admin 키"), lang).await
    }
    pub async fn load_admin_key(&self, account_id: &str, lang: &str) -> Result<Option<String>, String> {
        self.admin_keys.load(&self.keychain_lock, account_id, self.has_fixture(), lang).await
    }
    pub async fn delete_admin_key(&self, account_id: &str, lang: &str) -> Result<(), String> {
        self.admin_keys.delete(&self.keychain_lock, account_id, self.has_fixture(), lang).await
    }

    pub async fn persist_verified_admin_key(&self, store: &Store, account_id: &str, raw_key: &str, lang: &str) -> Result<(String, f64), String> {
        let snapshot = store.snapshot_arc().await;
        let acc = snapshot.accounts.iter().find(|a| a.id == account_id).cloned().ok_or(tr(lang, "Account not found.", "계정을 찾을 수 없습니다."))?;
        let trimmed = validate_admin_key_for_provider(acc.provider, raw_key, lang)?;
        let now = Utc::now();
        let (cycle, start_utc, end_utc) = active_cycle_bounds(&acc, &snapshot, now);
        let live_spent = self.fetch_admin_cycle_costs(acc.provider, trimmed, start_utc, end_utc, lang).await?;
        let hint = self.save_admin_key(account_id, trimmed, lang).await?;
        store.update_api_credit_vault(account_id, |slot| {
            let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
            meta.has_admin_key = true;
            meta.admin_key_hint = Some(hint.clone());
            apply_admin_spend_to_meta(meta, live_spent, &cycle, now);
        }).await?;
        Ok((hint, live_spent))
    }

    pub async fn remove_api_key(&self, store: &Store, account_id: &str, lang: &str) -> Result<(), String> {
        self.delete_key(account_id, lang).await?;
        store.update_api_credit_vault(account_id, |slot| {
            if let Some(meta) = slot.as_mut() {
                meta.has_key = false;
                meta.key_hint = None;
                meta.verified_at = None;
                meta.verified_models.clear();
                meta.last_error = None;
            }
        }).await
    }

    pub async fn remove_admin_key(&self, store: &Store, account_id: &str, lang: &str) -> Result<(), String> {
        self.delete_admin_key(account_id, lang).await?;
        store.update_api_credit_vault(account_id, |slot| {
            if let Some(meta) = slot.as_mut() {
                meta.has_admin_key = false;
                meta.last_admin_read = None;
                meta.admin_key_hint = None;
                meta.live_first_admin_spent_usd = None;
                meta.live_latest_admin_spent_usd = None;
                meta.live_sync_error = None;
                if meta.live_balance_source.as_deref() == Some("admin_api") {
                    meta.live_spent_usd = None;
                    meta.live_balance_source = None;
                    meta.live_synced_at = None;
                    meta.live_cycle_key = None;
                    meta.live_baseline_local_spent_usd = 0.0;
                }
            }
        }).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn sync_admin_target(
        &self, store: &Store, account_id: &str, provider: ProviderKind, cycle: &str,
        start_utc: DateTime<Utc>, end_utc: DateTime<Utc>, now: DateTime<Utc>, lang: &str,
    ) -> Result<f64, String> {
        let Some(admin_key) = self.load_admin_key(account_id, lang).await? else {
            return Err(tr(lang, "No Admin API key is registered.", "등록된 Admin API 키가 없습니다.").into());
        };
        let result = self.fetch_admin_cycle_costs(provider, &admin_key, start_utc, end_utc, lang).await;
        self.finish_admin_sync(store, account_id, &admin_key, cycle, now, result, lang).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_admin_sync(
        &self, store: &Store, account_id: &str, key: &str, cycle: &str, now: DateTime<Utc>,
        result: Result<f64, String>, lang: &str,
    ) -> Result<f64, String> {
        // A slow request can finish after removal or replacement. A successful load cached this key.
        let keys = self.admin_keys.cache.read().await;
        let changed = tr(lang, "The Admin key changed during sync. Retry with the current key.", "동기화 중 Admin 키가 변경되었습니다. 현재 키로 다시 시도해 주세요.");
        if keys.get(account_id).map(String::as_str) != Some(key) { return Err(changed.into()); }
        let applied = store.update_api_credit_vault(account_id, |slot| {
            let Some(meta) = slot.as_mut().filter(|m| m.has_admin_key) else { return Err(changed) };
            if meta.last_admin_read.max(meta.live_synced_at).is_some_and(|at| at > now) {
                return Err(tr(lang, "A newer balance sync already finished.", "더 최근의 잔액 동기화가 이미 완료되었습니다."));
            }
            match &result {
                Ok(spent) => apply_admin_spend_to_meta(meta, *spent, cycle, now),
                Err(e) => meta.live_sync_error = Some(e.clone()),
            }
            Ok(())
        }).await?;
        applied?;
        result
    }

    pub async fn sync_account_admin_costs(&self, store: &Store, account_id: &str, lang: &str) -> Result<f64, String> {
        let snapshot = store.snapshot_arc().await;
        let acc = snapshot.accounts.iter().find(|a| a.id == account_id && a.enabled).cloned().ok_or(tr(lang, "Account not found.", "계정을 찾을 수 없습니다."))?;
        if !matches!(acc.provider, ProviderKind::Codex | ProviderKind::Claude) {
            return Err(tr(lang, "This provider does not support cost lookups through the Admin API. Sync your balance from the web console.", "이 서비스는 공식 Admin API 비용 조회를 지원하지 않습니다. 웹 콘솔 잔액 동기화를 사용해 주세요.").into());
        }
        let now = Utc::now();
        let (cycle, start_utc, end_utc) = active_cycle_bounds(&acc, &snapshot, now);
        self.sync_admin_target(store, account_id, acc.provider, &cycle, start_utc, end_utc, now, lang).await
    }

    pub async fn sync_all_admin_costs(&self, store: &Store) -> (usize, usize) {
        let snapshot = store.snapshot_arc().await;
        let now = Utc::now();
        let targets: Vec<_> = snapshot.accounts.iter()
            .filter(|a| a.enabled && matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)
                && snapshot.api_credit_vaults.get(&a.id).is_some_and(|m| m.has_admin_key))
            .map(|a| { let (c, s, e) = active_cycle_bounds(a, &snapshot, now); (a.id.clone(), a.provider, c, s, e) })
            .collect();
        let results = futures_util::future::join_all(targets.into_iter().map(|(id, p, c, s, e)| async move {
            (id.clone(), self.sync_admin_target(store, &id, p, &c, s, e, now, "en").await)
        })).await;
        let (mut ok, mut err) = (0, 0);
        for (id, res) in results {
            match res {
                Ok(_) => ok += 1,
                Err(e) => { tracing::warn!("Admin API costs sync failed for {id}: {e}"); err += 1; }
            }
        }
        (ok, err)
    }

    async fn fetch_admin_cycle_costs(
        &self, provider: ProviderKind, admin_key: &str, start_utc: DateTime<Utc>, end_utc: DateTime<Utc>, lang: &str,
    ) -> Result<f64, String> {
        match provider {
            ProviderKind::Codex => fetch_openai_admin_costs(&self.http, admin_key, start_utc, end_utc).await,
            ProviderKind::Claude => fetch_anthropic_admin_costs(&self.http, admin_key, start_utc, end_utc).await,
            ProviderKind::Antigravity => Err(tr(lang, "Google AI Studio does not support cost lookups through the Admin API.", "Google AI Studio는 Admin API 비용 조회를 지원하지 않습니다.").into()),
        }
    }

    pub async fn record_recent_call(&self, call: RecentApiCall) {
        let mut ring = self.recent_calls.write().await;
        if ring.len() >= MAX_RECENT_CALLS { ring.pop_back(); }
        ring.push_front(call);
    }
    pub async fn recent_calls(&self) -> Vec<RecentApiCall> { self.recent_calls.read().await.iter().cloned().collect() }

    pub async fn prepare_claude_harness_session(&self, store: &Store, thread_id: &str, selector: &str) -> Result<(String, String, String), String> {
        let snapshot = store.snapshot_arc().await;
        let explicit = (selector != "auto").then_some(selector);
        let candidates = select_candidates(&snapshot, Some(ProviderKind::Claude), explicit, Utc::now());
        if candidates.is_empty() {
            return Err(if explicit.is_some() {
                "claude_api_key_missing"
            } else {
                "claude_api_no_keys"
            }.into());
        }
        for c in candidates {
            if let Ok(Some(_)) = self.load_key(&c.account_id, "en").await {
                return Ok((c.account_id, self.mint_session_proxy_token(thread_id, selector), local_proxy_anthropic_base()));
            }
        }
        Err("claude_api_key_unreadable".into())
    }

    pub async fn verify_key(&self, provider: ProviderKind, raw_key: &str, lang: &str) -> Result<Vec<String>, String> {
        let trimmed = raw_key.trim();
        validate_key_for_provider(provider, trimmed, lang)?;
        let resp = apply_provider_auth(self.http.get(provider_meta(provider).models_url), provider, trimmed, ANTHROPIC_VERSION)
            .timeout(Duration::from_secs(18))
            .send().await
            .map_err(|e| format!("{}: {}", tr(lang, "Connection failed", "연결 실패"), scrub_secret(&e.to_string(), trimmed)))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| format!("{}: {}", tr(lang, "Failed to read the response", "응답 읽기 실패"), scrub_secret(&e.to_string(), trimmed)))?;
        if !status.is_success() {
            return Err(scrub_secret(&format!("{} (HTTP {}): {}", tr(lang, "Authentication failed", "인증 실패"), status.as_u16(), extract_error_message(&text)), trimmed));
        }
        Ok(extract_curated_models(provider, &serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn record_spend(
        &self, store: &Store, account_id: &str, provider: ProviderKind, source: &str, model: &str,
        input_tokens: u64, output_tokens: u64, est_cost_usd: f64, latency_ms: u64, status: u16, failovers: usize,
    ) {
        let at = Utc::now();
        let snapshot = store.snapshot_arc().await;
        let Some(acc) = snapshot.accounts.iter().find(|a| a.id == account_id) else { return };
        let cycle = current_cycle_key(acc, &snapshot, at);
        let previous = snapshot.api_credit_vaults.get(account_id).and_then(|m| m.cycle_key.as_deref());
        let call = RecentApiCall {
            id: Uuid::new_v4().to_string(),
            at,
            source: source.to_owned(),
            provider,
            account_id: account_id.to_owned(),
            account_label: format!("{} · {}", provider.display_name(), acc.plan.as_deref().unwrap_or("API")),
            model: model.to_owned(),
            input_tokens,
            output_tokens,
            est_cost_usd: if est_cost_usd.is_finite() { est_cost_usd.max(0.0) } else { 0.0 },
            latency_ms,
            status,
            failovers,
        };
        let _ = self.record_spend_entry(store, call, &cycle, previous).await;
    }

    async fn record_spend_entry(&self, store: &Store, call: RecentApiCall, cycle: &str, previous: Option<&str>) -> Result<(), String> {
        let recorded = store.update_api_credit_vault(&call.account_id, |slot| {
            let Some(meta) = slot.as_mut() else { return };
            if meta.cycle_key.as_deref() != Some(cycle) {
                if meta.cycle_key.as_deref() != previous { return; }
                let mut delta = local_spend_since_sync(meta);
                // Close the old web balance with the same delta it displayed. A fresh sync for this cycle stays intact.
                if meta.live_balance_source.as_deref() == Some("web_console") && meta.live_cycle_key.as_deref() != Some(cycle) {
                    delta = delta.max(admin_spend_since_sync(meta));
                    meta.live_first_admin_spent_usd = None;
                    meta.live_latest_admin_spent_usd = None;
                }
                if let Some(rem) = &mut meta.live_remaining_usd { *rem = (*rem - delta).max(0.0); }
                if let Some(spent) = &mut meta.live_spent_usd { *spent += delta; }
                meta.live_baseline_local_spent_usd = 0.0;
                meta.cycle_key = Some(cycle.to_owned());
                meta.spent_usd = 0.0;
                meta.request_count = 0;
                meta.input_tokens = 0;
                meta.output_tokens = 0;
                if meta.exhausted_cycle_key.as_deref() != Some(cycle) { meta.exhausted_cycle_key = None; }
            }
            meta.request_count = meta.request_count.saturating_add(1);
            call.add_usage_to(meta);
            meta.last_error = None;
        }).await;
        self.record_recent_call(call).await;
        recorded
    }

    pub async fn mark_exhausted(&self, store: &Store, account_id: &str, reason: &str) {
        let snapshot = store.snapshot_arc().await;
        let Some(acc) = snapshot.accounts.iter().find(|a| a.id == account_id) else { return };
        let cycle = current_cycle_key(acc, &snapshot, Utc::now());
        let _ = store.update_api_credit_vault(account_id, |slot| {
            if let Some(m) = slot.as_mut() {
                m.exhausted_cycle_key = Some(cycle);
                m.last_error = Some(reason.chars().take(180).collect());
            }
        }).await;
    }

    pub async fn mark_error(&self, store: &Store, account_id: &str, reason: &str) {
        let _ = store.update_api_credit_vault(account_id, |slot| {
            if let Some(m) = slot.as_mut() { m.last_error = Some(reason.chars().take(180).collect()); }
        }).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_upstream_failure(
        &self, store: &Store, provider: ProviderKind, account_id: &str, status: u16, body: &str,
        retry_after: Option<u64>, err_msg: &str, native_policy: bool, pending_unsupported: &mut Vec<String>,
    ) -> bool {
        match classify_upstream_error(provider, status, body, retry_after) {
            UpstreamFailure::Exhausted => self.mark_exhausted(store, account_id, err_msg).await,
            UpstreamFailure::Cooldown(dur) => {
                self.set_cooldown(account_id, dur).await;
                if !native_policy { self.mark_error(store, account_id, err_msg).await; }
            }
            UpstreamFailure::Unsupported => pending_unsupported.push(account_id.to_owned()),
            UpstreamFailure::AuthInvalid => {
                self.set_cooldown(account_id, Duration::from_secs(120)).await;
                self.mark_error(store, account_id, err_msg).await;
            }
            UpstreamFailure::Transient => if native_policy { self.set_cooldown(account_id, Duration::from_secs(5)).await; },
            UpstreamFailure::Fatal => return false,
        }
        true
    }

    async fn filter_available_candidates(&self, candidates: Vec<CreditCandidate>, explicit: bool) -> Vec<CreditCandidate> {
        if explicit { return candidates; }
        let now = Instant::now();
        let map = self.cooldowns.read().await;
        candidates.into_iter().filter(|c| map.get(&c.account_id).is_none_or(|until| *until <= now)).collect()
    }

    async fn available_candidates(&self, candidates: Vec<CreditCandidate>, explicit: bool, lang: &str) -> Result<Vec<CreditCandidate>, (StatusCode, String)> {
        if candidates.is_empty() { return Ok(candidates); }
        let available = self.filter_available_candidates(candidates, explicit).await;
        if available.is_empty() {
            return Err((StatusCode::TOO_MANY_REQUESTS, tr(lang, "All eligible API credit accounts are in cooldown. Retry later.", "사용 가능한 모든 API 크레딧 계정이 대기 중입니다. 잠시 후 다시 시도해 주세요.").into()));
        }
        Ok(available)
    }

    pub async fn run_studio(&self, store: &Arc<Store>, req: StudioRunRequest, lang: &str) -> Result<StudioRunResponse, (StatusCode, String)> {
        match req.mode.as_deref().unwrap_or("chat") {
            "image" => self.run_studio_image(store, &req, lang).await,
            "compare" => self.run_studio_compare(store, &req, lang).await,
            _ => {
                let target = StudioTarget { provider: req.provider, account_id: req.account_id.clone(), model: req.model.clone() };
                let item = self.run_single_chat_target(store, &req, &target, lang).await?;
                Ok(StudioRunResponse { ok: true, mode: "chat".into(), results: vec![item] })
            }
        }
    }

    async fn run_studio_compare(&self, store: &Arc<Store>, req: &StudioRunRequest, lang: &str) -> Result<StudioRunResponse, (StatusCode, String)> {
        let mut targets = match &req.targets {
            Some(explicit) if explicit.is_empty() => return Err((StatusCode::BAD_REQUEST, tr(lang, "Select at least one provider to compare.", "비교할 서비스를 1개 이상 선택해 주세요.").into())),
            Some(explicit) => explicit.clone(),
            None => {
                let pool = build_credit_pool(&*store.snapshot_arc().await, Utc::now());
                [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity].into_iter()
                    .filter(|p| pool.iter().any(|a| a.provider == *p && a.has_key && !a.exhausted))
                    .map(|p| StudioTarget { provider: Some(p), account_id: None, model: None })
                    .collect()
            }
        };
        if targets.is_empty() {
            return Err((StatusCode::BAD_REQUEST, tr(lang, "No API keys are available for comparison. Add an API key for each account first.", "비교 실행할 API 키가 등록되어 있지 않습니다. 먼저 계정별 API 키를 등록해 주세요.").into()));
        }
        targets.truncate(3);
        let results = futures_util::future::join_all(targets.into_iter().map(|t| async move {
            self.run_single_chat_target(store, req, &t, lang).await.unwrap_or_else(|(_, msg)| StudioResultItem::err(&t, msg))
        })).await;
        Ok(StudioRunResponse { ok: true, mode: "compare".into(), results })
    }

    async fn run_studio_candidates<F, Fut>(
        &self, store: &Arc<Store>, candidates: &[CreditCandidate], lang: &str, default_err: &str, mut exec: F,
    ) -> Result<StudioResultItem, (StatusCode, String)>
    where
        F: FnMut(&CreditCandidate, String, SpendGuard) -> Fut,
        Fut: std::future::Future<Output = Result<(SpendGuard, ParsedReply, Vec<String>, f64), CallError>>,
    {
        let mut last_err = default_err.to_owned();
        let mut pending_unsupported = Vec::new();
        for (idx, cand) in candidates.iter().enumerate() {
            let key = match self.load_key(&cand.account_id, lang).await {
                Ok(Some(k)) => k,
                Ok(None) => continue,
                Err(msg) => { last_err = msg; continue; }
            };
            let started = Instant::now();
            let guard = SpendGuard {
                mgr: self.clone(), store: Arc::clone(store), runtime: tokio::runtime::Handle::current(),
                account_id: cand.account_id.clone(), provider: cand.provider, source: "studio".into(), model: String::new(),
                started, status_u16: 499, failovers: idx, tap: UsageTap::default(), body: Vec::new(),
                estimated_input_tokens: 0, image: None, armed: false,
            };
            let outcome = exec(cand, key.clone(), guard).await;
            let elapsed = started.elapsed().as_millis() as u64;
            match outcome {
                Ok((mut guard, parsed, images, est_cost)) => {
                    guard.status_u16 = 200;
                    let _ = guard.spawn_record(parsed.usage, est_cost).await;
                    self.apply_pending_unsupported(&pending_unsupported).await;
                    let model = std::mem::take(&mut guard.model);
                    return Ok(StudioResultItem::ok(cand, model, parsed, images, est_cost, elapsed, idx));
                }
                Err(err) => {
                    let safe = scrub_secret(&err.message, &key);
                    if err.status == 0 {
                        last_err = safe;
                        if err.is_connect_error { continue; }
                        return Err((StatusCode::BAD_GATEWAY, last_err));
                    }
                    last_err = format!("HTTP {}: {safe}", err.status);
                    if !self.apply_upstream_failure(store, cand.provider, &cand.account_id, err.status, &err.body, err.retry_after, &last_err, false, &mut pending_unsupported).await {
                        return Err((StatusCode::BAD_GATEWAY, last_err));
                    }
                }
            }
        }
        Err((StatusCode::BAD_GATEWAY, last_err))
    }

    async fn run_studio_image(&self, store: &Arc<Store>, req: &StudioRunRequest, lang: &str) -> Result<StudioRunResponse, (StatusCode, String)> {
        let prompt = req.messages.last().map(|m| m.content.trim().to_owned()).filter(|s| !s.is_empty())
            .ok_or_else(|| (StatusCode::BAD_REQUEST, tr(lang, "Enter an image prompt.", "이미지 프롬프트를 입력해 주세요.").into()))?;
        let snapshot = store.snapshot_arc().await;
        let explicit = req.account_id.as_deref().filter(|s| !s.is_empty() && *s != "auto");
        let candidates = self.available_candidates(select_candidates(&snapshot, Some(ProviderKind::Codex), explicit, Utc::now()), explicit.is_some(), lang).await?;
        if candidates.is_empty() {
            return Err((StatusCode::BAD_REQUEST, tr(lang, "No account has an OpenAI API key. Add an OpenAI key to Keychain first.", "OpenAI API 키가 등록된 계정이 없습니다. 먼저 Keychain에 OpenAI 키를 등록해 주세요.").into()));
        }
        let model = req.model.as_deref().map(str::trim).filter(|m| m.starts_with("gpt-image-") || m.starts_with("dall-e-")).unwrap_or("gpt-image-1").to_owned();
        let size = req.image_size.as_deref().filter(|s| matches!(*s, "1024x1024" | "1536x1024" | "1024x1536" | "auto")).unwrap_or("1024x1024");
        let quality = req.image_quality.as_deref().filter(|q| matches!(*q, "low" | "medium" | "high" | "auto")).unwrap_or("medium");
        let payload = json!({"model": model, "prompt": prompt, "size": size, "quality": quality, "n": 1});
        let item = self.run_studio_candidates(store, &candidates, lang, tr(lang, "OpenAI image generation failed.", "OpenAI 이미지 생성에 실패했습니다."), |_cand, key, mut guard| {
            guard.model.clone_from(&model);
            guard.image = Some((quality.to_owned(), size.to_owned(), 1));
            let payload = payload.clone();
            async move {
                let body = self.post_studio_json(&format!("{OPENAI_API_BASE}/v1/images/generations"), &mut guard, &key, &payload, lang).await?;
                let images: Vec<String> = body["data"].as_array().into_iter().flatten().filter_map(|item| {
                    item["b64_json"].as_str().map(|b64| format!("data:image/png;base64,{b64}"))
                        .or_else(|| item["url"].as_str().filter(|u| u.starts_with("https://")).map(str::to_owned))
                }).collect();
                let est = estimate_image_cost_usd(&body, quality, size, images.len().max(1));
                let parsed = ParsedReply {
                    text: body["data"][0]["revised_prompt"].as_str().unwrap_or("").to_owned(),
                    notice: None, citations: vec![],
                    usage: extract_json_usage(&body),
                };
                Ok((guard, parsed, images, est))
            }
        }).await?;
        Ok(StudioRunResponse { ok: true, mode: "image".into(), results: vec![item] })
    }

    async fn run_single_chat_target(&self, store: &Arc<Store>, req: &StudioRunRequest, target: &StudioTarget, lang: &str) -> Result<StudioResultItem, (StatusCode, String)> {
        if req.messages.is_empty() { return Err((StatusCode::BAD_REQUEST, tr(lang, "Enter a message.", "메시지를 입력해 주세요.").into())); }
        let snapshot = store.snapshot_arc().await;
        let explicit = target.account_id.as_deref().filter(|s| !s.is_empty() && *s != "auto");
        let provider_filter = target.provider.or_else(|| target.model.as_deref().and_then(infer_provider_from_model));
        let candidates = self.available_candidates(select_candidates(&snapshot, provider_filter, explicit, Utc::now()), explicit.is_some(), lang).await?;
        if candidates.is_empty() {
            return Err((StatusCode::BAD_REQUEST, tr(lang, "No account has an available API key. Add an API key to Keychain first.", "사용 가능한 API 키가 등록된 계정이 없습니다. 먼저 Keychain에 API 키를 등록해 주세요.").into()));
        }
        self.run_studio_candidates(store, &candidates, lang, tr(lang, "The API request failed.", "API 호출에 실패했습니다."), |cand, key, mut guard| {
            let model = target.model.as_deref().filter(|m| !m.trim().is_empty()).map(str::to_owned)
                .unwrap_or_else(|| default_studio_model(cand.provider, &cand.verified_models));
            async move {
                guard.model.clone_from(&model);
                let parsed = self.call_studio_provider(&mut guard, &key, &model, req, lang).await?;
                let est = estimate_cost_usd_usage(guard.provider, &model, parsed.usage);
                Ok((guard, parsed, vec![], est))
            }
        }).await
    }

    async fn post_studio_json(&self, url: &str, guard: &mut SpendGuard, key: &str, payload: &Value, lang: &str) -> Result<Value, CallError> {
        let transport = |e: reqwest::Error| CallError::transport(e.to_string(), e.is_connect());
        let read_error = |e| CallError::transport(format!("{}: {e}", tr(lang, "Failed to receive the response", "응답 수신 실패")), false);
        let request = apply_provider_auth(self.http.post(url), guard.provider, key, ANTHROPIC_VERSION)
            .json(payload).build().map_err(transport)?;
        let mut resp = self.send_upstream_request(&self.http, request).await.map_err(transport)?;
        let (status, retry_after) = (resp.status().as_u16(), parse_retry_after(resp.headers()));
        if !(200..300).contains(&status) {
            return Err(CallError::http(status, resp.text().await.map_err(read_error)?, retry_after));
        }
        guard.armed = true;
        guard.estimated_input_tokens = estimate_sanitized_input_tokens(payload);
        guard.read_body(&mut resp).await.map_err(read_error)?;
        let bytes = std::mem::take(&mut guard.body);
        Ok(serde_json::from_str(&String::from_utf8_lossy(&bytes)).unwrap_or(Value::Null))
    }

    async fn call_studio_provider(&self, guard: &mut SpendGuard, key: &str, model: &str, req: &StudioRunRequest, lang: &str) -> Result<ParsedReply, CallError> {
        let sys = req.system.as_deref().filter(|s| !s.trim().is_empty());
        let max_tok = req.max_tokens.filter(|m| *m > 0);
        let non_empty = || req.messages.iter().filter(|m| !m.content.trim().is_empty());

        let provider = guard.provider;
        let body = match provider {
            ProviderKind::Codex => {
                let input: Vec<Value> = non_empty().map(|m| json!({"role": m.role, "content": m.content})).collect();
                let mut payload = json!({"model": model, "input": input, "store": false});
                if let Some(s) = sys { payload["instructions"] = json!(s); }
                if let Some(m) = max_tok { payload["max_output_tokens"] = json!(m); }
                if req.web_search.unwrap_or(false) { payload["tools"] = json!([{"type": "web_search_preview"}]); }
                self.post_studio_json(&format!("{OPENAI_API_BASE}/v1/responses"), guard, key, &payload, lang).await?
            }
            ProviderKind::Claude => {
                let messages: Vec<Value> = non_empty().map(|m| json!({"role": if m.role == "assistant" { "assistant" } else { "user" }, "content": m.content})).collect();
                let mut payload = json!({"model": model, "max_tokens": max_tok.unwrap_or(4096), "messages": messages});
                if let Some(s) = sys { payload["system"] = json!(s); }
                self.post_studio_json(&format!("{ANTHROPIC_API_BASE}/v1/messages"), guard, key, &payload, lang).await?
            }
            ProviderKind::Antigravity => {
                let clean = validate_gemini_model_id(model, lang).map_err(|e| CallError::http(400, json!({"error": {"message": e}}).to_string(), None))?;
                let contents: Vec<Value> = non_empty().map(|m| json!({"role": if m.role == "assistant" { "model" } else { "user" }, "parts": [{"text": m.content}]})).collect();
                let mut payload = json!({"contents": contents});
                if let Some(s) = sys { payload["systemInstruction"] = json!({"parts": [{"text": s}]}); }
                if let Some(m) = max_tok { payload["generationConfig"] = json!({"maxOutputTokens": m}); }
                if req.web_search.unwrap_or(false) { payload["tools"] = json!([{"google_search": {}}]); }
                self.post_studio_json(&format!("{GEMINI_API_BASE}/v1beta/models/{clean}:generateContent"), guard, key, &payload, lang).await?
            }
        };
        Ok(parse_studio_reply(provider, &body))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_native_openai_responses_stream(
        &self, store: &Arc<Store>, selector: &str, model: Option<&str>, effort: Option<&str>,
        history_account_id: Option<&str>, payload: Value, delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, NativeStreamFailure> {
        self.execute_native_stream(store, NativeRequest { provider: ProviderKind::Codex, selector, model, effort, history_account_id, payload }, delta_tx).await
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn execute_native_gemini_stream(
        &self, store: &Arc<Store>, selector: &str, model: Option<&str>, effort: Option<&str>,
        payload: Value, delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, NativeStreamFailure> {
        self.execute_native_stream(store, NativeRequest { provider: ProviderKind::Antigravity, selector, model, effort, history_account_id: None, payload }, delta_tx).await
    }

    async fn execute_native_stream(
        &self, store: &Arc<Store>, request: NativeRequest<'_>, delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, NativeStreamFailure> {
        if !request.payload.is_object() { return Err("Native stream payload must be a JSON object".into()); }
        let provider = request.provider;
        let (candidates, cycles) = {
            let snap = store.snapshot_arc().await;
            let sel = (request.selector != "auto").then_some(request.selector);
            let candidates = select_candidates_preferred_first(&snap, provider, sel, Utc::now());
            let cycles: HashMap<String, String> = candidates.iter()
                .filter_map(|c| Some((c.account_id.clone(), snap.api_credit_vaults.get(&c.account_id)?.cycle_key.clone()?)))
                .collect();
            (candidates, cycles)
        };
        let candidates = self.available_candidates(candidates, false, "en").await.map_err(|(_, m)| m)?;
        let mut last_error = format!("No eligible {} API credit account", provider.display_name());
        let mut pending_unsupported = Vec::new();

        for (failovers, candidate) in candidates.into_iter().enumerate() {
            if delta_tx.is_closed() { return Err("Session closed".into()); }
            let raw_model = request.model.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
                .unwrap_or_else(|| default_studio_model(provider, &candidate.verified_models));
            let model = if provider == ProviderKind::Antigravity { validate_gemini_model_id(&raw_model, "en")? } else { raw_model };
            let Ok(Some(key)) = self.load_key(&candidate.account_id, "en").await else {
                last_error = "Unable to load the selected API key from Keychain".into();
                continue;
            };
            let cross_account = failovers > 0 || request.history_account_id.is_some_and(|id| id != candidate.account_id);
            let (outbound, est_in) = request.build(&self.proxy_http, &model, &key, cross_account)?;
            let started = Instant::now();
            let mut response = match self.send_upstream_request(&self.proxy_http, outbound).await {
                Ok(r) => r,
                Err(e) if e.is_connect() => { last_error = "Could not connect to upstream".into(); continue; }
                Err(_) => return Err("Upstream request failed before a response was received".into()),
            };
            let (status, retry_after) = (response.status().as_u16(), parse_retry_after(response.headers()));
            if !response.status().is_success() {
                let mut body = Vec::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    if body.len() + chunk.len() > 64 * 1024 { break; }
                    body.extend_from_slice(&chunk);
                }
                last_error = self.native_rejected(store, &candidate, &key, status, &String::from_utf8_lossy(&body), retry_after, &mut pending_unsupported).await?;
                continue;
            }
            let mut events = NativeEvents { response, chunk: Bytes::new(), decoder: SseEventDecoder::default() };
            let mut reply = NativeStreamReply::new(candidate.account_id.clone(), candidate.display_label.clone(), model, failovers);
            let prev_cycle = cycles.get(&candidate.account_id).cloned();
            let mut spend = NativeStreamSpendGuard::new(self, store, &reply, &candidate, prev_cycle, started, status, est_in);
            match consume_native_events(provider, &mut events, &mut reply, &delta_tx, &mut spend).await {
                Ok(()) => {
                    self.apply_pending_unsupported(&pending_unsupported).await;
                    spend.seen = reply.billable_usage(provider);
                    spend.settle(status, false).await.map_err(|_| "Failed to settle stream usage")??;
                    return Ok(reply);
                }
                Err(NativeStreamError::Rejected(status, body)) => {
                    spend.billable_started = false;
                    last_error = self.native_rejected(store, &candidate, &key, status, &body, retry_after, &mut pending_unsupported).await?;
                }
                Err(NativeStreamError::Interrupted(mut failure)) => {
                    spend.settle(502, true).await.map_err(|_| "Failed to settle stream usage")??;
                    failure.message = scrub_secret(&failure.message, &key);
                    return Err(failure);
                }
            }
        }
        Err(last_error.into())
    }

    async fn send_upstream_request(&self, http: &reqwest::Client, request: reqwest::Request) -> reqwest::Result<reqwest::Response> {
        #[cfg(test)]
        if let Some(upstream) = &self.native_fixture { return Ok(upstream(request)); }
        http.execute(request).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn native_rejected(
        &self, store: &Store, candidate: &CreditCandidate, key: &str, status: u16, body: &str,
        retry_after: Option<u64>, pending_unsupported: &mut Vec<String>,
    ) -> Result<String, NativeStreamFailure> {
        let msg = with_reason(format!("{} rejected the request (status {status})", candidate.provider.display_name()),
            &scrub_secret(&extract_error_message(body), key));
        if self.apply_upstream_failure(store, candidate.provider, &candidate.account_id, status, body, retry_after, &msg, true, pending_unsupported).await {
            Ok(msg)
        } else {
            Err(NativeStreamFailure { message: msg, request_refused: matches!(status, 400 | 413 | 422) })
        }
    }

    pub async fn proxy_request(
        &self, store: Arc<Store>, kind: ProxyKind, auth: ProxyAuth, headers: HeaderMap, body_bytes: Bytes,
    ) -> axum::response::Response {
        self.proxy_dispatch(store, kind, auth, headers, body_bytes, None).await
    }

    /// OpenAI-compatible `POST /v1/embeddings` (Gemini embedding models → Google's OpenAI-compat endpoint, else OpenAI).
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn proxy_embeddings(&self, store: Arc<Store>, auth: ProxyAuth, headers: HeaderMap, body_bytes: Bytes) -> axum::response::Response {
        self.proxy_dispatch(store, ProxyKind::OpenAiEmbeddings, auth, headers, body_bytes, None).await
    }

    /// Google-native `POST /v1beta/models/{*rest}` passthrough (`generateContent`, `streamGenerateContent`, `embedContent`, …)
    /// on pooled Gemini API credit keys with the same failover, spend and latency tracking as the OpenAI/Anthropic proxy.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn proxy_gemini_native(&self, store: Arc<Store>, auth: ProxyAuth, headers: HeaderMap, rest: &str, body_bytes: Bytes) -> axum::response::Response {
        let Some(target) = parse_gemini_native_path(rest) else {
            return proxy_json_err(StatusCode::NOT_FOUND, "nocap_unsupported_endpoint", "Expected /v1beta/models/{model}:{generateContent|streamGenerateContent|countTokens|embedContent|batchEmbedContents}");
        };
        self.proxy_dispatch(store, ProxyKind::GeminiNative, auth, headers, body_bytes, Some(target)).await
    }

    async fn proxy_dispatch(
        &self, store: Arc<Store>, kind: ProxyKind, auth: ProxyAuth, headers: HeaderMap, body_bytes: Bytes, native: Option<(String, &'static str)>,
    ) -> axum::response::Response {
        let mut candidate_body: Value = match serde_json::from_slice::<Value>(&body_bytes) {
            Ok(v) if v.is_object() => v,
            _ => return proxy_json_err(StatusCode::BAD_REQUEST, "invalid_request_error", "Request body must be a valid JSON object"),
        };
        let native_method = native.as_ref().map(|(_, m)| *m);
        let model = native.as_ref().map_or_else(|| candidate_body["model"].as_str().unwrap_or("").trim().to_owned(), |(m, _)| m.clone());
        let streaming = native_method.map_or_else(|| candidate_body["stream"].as_bool().unwrap_or(false), |m| m == "streamGenerateContent");
        let count_only = matches!(kind, ProxyKind::AnthropicCountTokens) || native_method == Some("countTokens");
        let (source_tag, explicit_account) = match &auth {
            ProxyAuth::LocalClient => ("proxy", header_str(&headers, "x-nocap-account").filter(|s| !s.is_empty() && *s != "auto")),
            ProxyAuth::ClaudeSession { selector, .. } => ("claude_harness", (selector != "auto").then_some(selector.as_str())),
            // Explicit selection filters the pool to this account, including on retries.
            ProxyAuth::BotRun { account_id } if account_id != "auto" && !account_id.is_empty() => ("bot_run", Some(account_id.as_str())),
            ProxyAuth::BotRun { .. } => return proxy_json_err(StatusCode::FORBIDDEN, "nocap_forbidden", "Missing pinned bot account"),
        };
        let (provider, upstream_url, translate) = proxy_route(kind, &native_method.map_or_else(|| model.clone(), |m| format!("{model}:{m}")));
        if matches!(auth, ProxyAuth::ClaudeSession { .. }) && provider != ProviderKind::Claude {
            return proxy_json_err(StatusCode::FORBIDDEN, "nocap_forbidden", "Claude session proxy token is restricted to Anthropic endpoints");
        }

        let hide_chat_usage = matches!(kind, ProxyKind::OpenAiChat) && !translate
            && candidate_body["stream_options"]["include_usage"].as_bool() != Some(true);
        let mut outbound_body = if translate {
            candidate_body = match openai_chat_to_anthropic_messages(&candidate_body, streaming) {
                Ok(t) => t,
                Err(param) => return (StatusCode::BAD_REQUEST, Json(json!({"error": {
                    "type": "unsupported_parameter", "code": "unsupported_parameter", "param": param,
                    "message": format!("Anthropic chat translation does not support {param}")
                }}))).into_response(),
            };
            Bytes::from(candidate_body.to_string())
        } else if matches!(kind, ProxyKind::OpenAiChat) && streaming {
            let opts = &mut candidate_body["stream_options"];
            if opts.is_object() { opts["include_usage"] = json!(true); } else { *opts = json!({"include_usage": true}); }
            Bytes::from(candidate_body.to_string())
        } else {
            body_bytes
        };

        let snapshot = store.snapshot_arc().await;
        let candidates = match self.available_candidates(select_candidates(&snapshot, Some(provider), explicit_account, Utc::now()), explicit_account.is_some(), "en").await {
            Ok(c) => c,
            Err((status, msg)) => return proxy_json_err(status, "rate_limit_error", &msg),
        };
        if candidates.is_empty() {
            return proxy_json_err(StatusCode::SERVICE_UNAVAILABLE, "nocap_no_credit_key", &format!("No registered Keychain API key available for {}", provider.display_name()));
        }

        let anthropic_version = header_str(&headers, "anthropic-version").unwrap_or(ANTHROPIC_VERSION).to_owned();
        let anthropic_beta = header_str(&headers, "anthropic-beta").map(str::to_owned);
        let openai_beta = header_str(&headers, "openai-beta").map(str::to_owned);
        let responses = matches!(kind, ProxyKind::OpenAiResponses);
        let (mut last_status, mut last_body, mut pending_unsupported) =
            (StatusCode::BAD_GATEWAY, String::from(r#"{"error":{"message":"All credit accounts failed"}}"#), Vec::new());

        'candidates: for (idx, cand) in candidates.iter().enumerate() {
            let key = match self.load_key(&cand.account_id, "en").await {
                Ok(Some(k)) => k,
                Ok(None) => continue,
                Err(msg) => { last_body = json!({"error": {"message": msg}}).to_string(); continue; }
            };
            let started = Instant::now();
            let mut sanitized = idx > 0 && responses;
            if sanitized {
                sanitize_openai_responses_for_cross_account(&mut candidate_body);
                outbound_body = Bytes::from(candidate_body.to_string());
            }
            let mut resp = loop {
                let mut rb = self.proxy_http.post(&upstream_url).header(header::CONTENT_TYPE, "application/json").body(outbound_body.clone());
                rb = match provider {
                    ProviderKind::Claude => {
                        let b = rb.header("x-api-key", &key).header("anthropic-version", &anthropic_version);
                        if let Some(beta) = anthropic_beta.as_deref() { b.header("anthropic-beta", beta) } else { b }
                    }
                    ProviderKind::Antigravity if native.is_some() => rb.header("x-goog-api-key", &key),
                    ProviderKind::Codex | ProviderKind::Antigravity => {
                        let b = rb.bearer_auth(&key);
                        if let Some(beta) = openai_beta.as_deref() { b.header("openai-beta", beta) } else { b }
                    }
                };
                let resp = match rb.build() { Ok(req) => self.send_upstream_request(&self.proxy_http, req).await, Err(e) => Err(e) };
                let resp = match resp {
                    Ok(r) => r,
                    Err(e) => {
                        last_body = json!({"error": {"message": scrub_secret(&e.to_string(), &key)}}).to_string();
                        if e.is_connect() { continue 'candidates; }
                        return (StatusCode::BAD_GATEWAY, [(header::CONTENT_TYPE, "application/json")], last_body).into_response();
                    }
                };
                let status_code = resp.status();
                let status_u16 = status_code.as_u16();
                if status_code.is_success() { break resp; }
                let (retry_after, forwarded) = (parse_retry_after(resp.headers()), pick_forwarded_response_headers(resp.headers()));
                let err_text = resp.text().await.unwrap_or_default();
                if responses && !sanitized && status_u16 == 400
                    && (err_text.contains("encrypted_content") || err_text.contains("previous_response"))
                    && serde_json::from_str::<Value>(&err_text).is_ok()
                {
                    sanitize_openai_responses_for_cross_account(&mut candidate_body);
                    outbound_body = Bytes::from(candidate_body.to_string());
                    sanitized = true;
                    continue;
                }
                let safe_text = scrub_secret(&err_text, &key);
                (last_status, last_body) = (status_code, safe_text.clone());
                if !self.apply_upstream_failure(&store, provider, &cand.account_id, status_u16, &err_text, retry_after, &extract_error_message(&safe_text), false, &mut pending_unsupported).await {
                    let mut b = axum::response::Response::builder().status(status_code).header(header::CONTENT_TYPE, "application/json");
                    for (k, v) in forwarded { b = b.header(k, v); }
                    return b.body(Body::from(safe_text)).unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
                }
                continue 'candidates;
            };

            let (status_code, status_u16) = (resp.status(), resp.status().as_u16());
            // Upstream charges for the call from here on, so arm the guard before awaiting anything else. Until the reply
            // is in, losing the guard means the client hung up: 499.
            let mut guard = SpendGuard {
                mgr: self.clone(), store: store.clone(), runtime: tokio::runtime::Handle::current(),
                account_id: cand.account_id.clone(), provider, source: source_tag.to_owned(), model: model.clone(),
                started, status_u16: 499, failovers: idx, tap: UsageTap::default(), body: Vec::new(),
                estimated_input_tokens: estimate_sanitized_input_tokens(&candidate_body),
                image: matches!(kind, ProxyKind::OpenAiImages).then(|| (
                    candidate_body["quality"].as_str().unwrap_or("medium").to_owned(),
                    candidate_body["size"].as_str().unwrap_or("1024x1024").to_owned(),
                    candidate_body["n"].as_u64().map_or(1, |n| n as usize),
                )),
                armed: !count_only,
            };
            self.apply_pending_unsupported(&pending_unsupported).await;
            let forwarded = pick_forwarded_response_headers(resp.headers());
            let content_type = header_str(resp.headers(), header::CONTENT_TYPE.as_str()).unwrap_or("application/json").to_owned();
            let notify_route = || {
                if let ProxyAuth::ClaudeSession { thread_id, .. } = &auth
                    && let Some(hook) = self.claude_route_hook.lock().unwrap_or_else(|e| e.into_inner()).clone()
                {
                    hook(thread_id.clone(), cand.account_id.clone(), cand.display_label.clone(), idx);
                }
            };

            if streaming && content_type.contains("event-stream") {
                guard.status_u16 = status_u16;
                notify_route();
                let stream = futures_util::stream::try_unfold(
                    (resp, guard, AnthropicSseTranslator::new(model.clone()), ChatUsageFilter::default(), Ok(false)),
                    move |(mut r, mut guard, mut translator, mut filter, ended)| async move {
                        if ended? { return Ok::<_, std::io::Error>(None); }
                        loop {
                            match r.chunk().await {
                                Ok(Some(bytes)) => {
                                    guard.tap.feed(&bytes);
                                    let out = if translate { translator.feed(&bytes) } else if hide_chat_usage { filter.feed(&bytes) } else { bytes };
                                    if hide_chat_usage && out.is_empty() { continue; }
                                    return Ok(Some((out, (r, guard, translator, filter, Ok(false)))));
                                }
                                end => {
                                    guard.record_now().await;
                                    let tail = if translate && end.is_ok() { translator.finish() } else { filter.finish() };
                                    // Deliver a partial event before propagating a read error on the next poll.
                                    let ended = end.map(|_| true).map_err(|e| std::io::Error::other(format!("upstream stream error: {e}")));
                                    if tail.is_empty() { return ended.map(|_| None); }
                                    return Ok(Some((tail, (r, guard, translator, filter, ended))));
                                }
                            }
                        }
                    },
                );
                return build_proxy_response(status_code, "text/event-stream; charset=utf-8", Some("no-cache"), None, provider, idx, &cand.safe_header_label, forwarded, Body::from_stream(stream));
            }

            if let Err(e) = guard.read_body(&mut resp).await {
                return proxy_json_err(StatusCode::BAD_GATEWAY, "nocap_upstream_read_error", &scrub_secret(&format!("Upstream response read failed: {e}"), &key));
            }
            guard.status_u16 = status_u16;
            notify_route();
            let raw_val: Value = serde_json::from_slice(&guard.body).unwrap_or_else(|_| partial_json_usage(&guard.body));
            let est = if count_only { 0.0 } else {
                let (usage, est) = guard.bill(&raw_val);
                let _ = guard.spawn_record(usage, est).await;
                est
            };
            let bytes = Bytes::from(std::mem::take(&mut guard.body));
            let out_bytes = if translate {
                serde_json::to_vec(&anthropic_messages_to_openai_chat(&raw_val, &model)).map(Bytes::from).unwrap_or_else(|_| bytes.clone())
            } else {
                bytes
            };
            return build_proxy_response(status_code, "application/json", None, Some(est), provider, idx, &cand.safe_header_label, forwarded, Body::from(out_bytes));
        }
        (last_status, [(header::CONTENT_TYPE, "application/json")], last_body).into_response()
    }
}

fn proxy_route(kind: ProxyKind, model: &str) -> (ProviderKind, String, bool) {
    match kind {
        ProxyKind::OpenAiChat if model.starts_with("gemini-") => (ProviderKind::Antigravity, format!("{GEMINI_API_BASE}/v1beta/openai/chat/completions"), false),
        ProxyKind::OpenAiChat if model.starts_with("claude-") => (ProviderKind::Claude, format!("{ANTHROPIC_API_BASE}/v1/messages"), true),
        ProxyKind::OpenAiChat => (ProviderKind::Codex, format!("{OPENAI_API_BASE}/v1/chat/completions"), false),
        ProxyKind::OpenAiResponses => (ProviderKind::Codex, format!("{OPENAI_API_BASE}/v1/responses"), false),
        ProxyKind::OpenAiImages => (ProviderKind::Codex, format!("{OPENAI_API_BASE}/v1/images/generations"), false),
        ProxyKind::OpenAiEmbeddings if model.starts_with("gemini-") || model.starts_with("text-embedding-004") => (ProviderKind::Antigravity, format!("{GEMINI_API_BASE}/v1beta/openai/embeddings"), false),
        ProxyKind::OpenAiEmbeddings => (ProviderKind::Codex, format!("{OPENAI_API_BASE}/v1/embeddings"), false),
        ProxyKind::AnthropicMessages => (ProviderKind::Claude, format!("{ANTHROPIC_API_BASE}/v1/messages"), false),
        ProxyKind::AnthropicCountTokens => (ProviderKind::Claude, format!("{ANTHROPIC_API_BASE}/v1/messages/count_tokens"), false),
        ProxyKind::GeminiNative => (ProviderKind::Antigravity, match model.split_once(':') {
            Some((m, "streamGenerateContent")) => format!("{GEMINI_API_BASE}/v1beta/models/{m}:streamGenerateContent?alt=sse"),
            _ => format!("{GEMINI_API_BASE}/v1beta/models/{model}"),
        }, false),
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

fn proxy_json_err(status: StatusCode, err_type: &str, message: &str) -> axum::response::Response {
    (status, Json(json!({"error": {"message": message, "type": err_type}}))).into_response()
}

#[allow(clippy::too_many_arguments)]
fn build_proxy_response(
    status: StatusCode, content_type: &str, cache_control: Option<&str>, est_cost: Option<f64>,
    provider: ProviderKind, failovers: usize, safe_account_label: &str,
    forwarded_headers: Vec<(HeaderName, HeaderValue)>, body: Body,
) -> axum::response::Response {
    let mut b = axum::response::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header("x-nocap-provider", provider.display_name())
        .header("x-nocap-failovers", failovers.to_string());
    if let Some(cc) = cache_control { b = b.header("cache-control", cc); }
    if let Some(est) = est_cost { b = b.header("x-nocap-est-cost-usd", format!("{est:.6}")); }
    for (k, v) in forwarded_headers { b = b.header(k, v); }
    if let Ok(hv) = HeaderValue::from_str(safe_account_label) { b = b.header("x-nocap-account", hv); }
    b.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn apply_provider_auth(req: reqwest::RequestBuilder, provider: ProviderKind, key: &str, anthropic_version: &str) -> reqwest::RequestBuilder {
    match provider {
        ProviderKind::Codex => req.bearer_auth(key),
        ProviderKind::Claude => req.header("x-api-key", key).header("anthropic-version", anthropic_version),
        ProviderKind::Antigravity => req.header("x-goog-api-key", key),
    }
}

fn scan_shell_profiles() -> (Vec<(ProviderKind, String)>, bool) {
    use std::io::Read;
    const MAX_PROFILE_BYTES: u64 = 262_144;
    let (mut found, mut saw_third_party) = (Vec::new(), false);
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return (found, saw_third_party); };
    for rel in [".zshenv", ".zshrc", ".zprofile", ".bashrc", ".bash_profile", ".env", ".config/fish/config.fish"] {
        let path = home.join(rel);
        let Ok(pre) = std::fs::metadata(&path) else { continue };
        if !pre.is_file() || pre.len() > MAX_PROFILE_BYTES { continue; }
        let Ok(file) = std::fs::File::open(&path) else { continue };
        if !file.metadata().is_ok_and(|m| m.is_file()) { continue; }
        let mut buf = Vec::new();
        if file.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut buf).is_err() || (buf.len() as u64) > MAX_PROFILE_BYTES { continue; }
        let Ok(text) = String::from_utf8(buf) else { continue };
        for line in text.lines() {
            if line_sets_third_party_openai_base(line) { saw_third_party = true; }
            if let Some(pair) = parse_shell_profile_api_key_line(line) { found.push(pair); }
        }
    }
    (found, saw_third_party)
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub enum ProxyKind { OpenAiChat, OpenAiResponses, OpenAiImages, OpenAiEmbeddings, AnthropicMessages, AnthropicCountTokens, GeminiNative }

#[cfg_attr(not(test), allow(dead_code))]
const GEMINI_NATIVE_METHODS: &[&str] = &["generateContent", "streamGenerateContent", "countTokens", "embedContent", "batchEmbedContents"];

/// `/v1beta/models/{model}:{method}` tail → validated `(model, method)`; rejects traversal and unknown verbs.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_gemini_native_path(rest: &str) -> Option<(String, &'static str)> {
    let (model, method) = rest.trim_start_matches('/').rsplit_once(':')?;
    let method = GEMINI_NATIVE_METHODS.iter().copied().find(|m| *m == method)?;
    Some((validate_gemini_model_id(model, "en").ok()?, method))
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum NativeStreamDelta { Text(String), Reasoning(String) }

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct NativeToolCall { pub call_id: String, pub name: String, pub arguments: Value }

#[derive(Debug, Clone)]
pub struct NativeStreamReply {
    pub account_id: String,
    pub account_label: String,
    pub model: String,
    pub failovers: usize,
    pub raw_output: Value,
    pub tool_calls: Vec<NativeToolCall>,
    pub assistant_text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub reasoning_tokens: u64,
}

impl NativeStreamReply {
    fn new(account_id: String, account_label: String, model: String, failovers: usize) -> Self {
        Self {
            account_id, account_label, model, failovers, raw_output: Value::Null, tool_calls: Vec::new(),
            assistant_text: String::new(), input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, reasoning_tokens: 0,
        }
    }

    fn billable_usage(&self, provider: ProviderKind) -> ApiUsage {
        ApiUsage {
            input_tokens: self.input_tokens,
            output_tokens: if provider == ProviderKind::Antigravity { self.output_tokens.saturating_add(self.reasoning_tokens) } else { self.output_tokens },
            cache_read_tokens: self.cached_input_tokens,
            cache_write_tokens: 0,
        }
    }
}

struct NativeRequest<'a> {
    provider: ProviderKind,
    selector: &'a str,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    history_account_id: Option<&'a str>,
    payload: Value,
}

/// (5, 2) for `gpt-5.2-codex`, (6, 0) for `gpt-6-sol`, `None` for `gpt-4o`.
fn gpt_version(model: &str) -> Option<(u32, u32)> {
    let version = model.strip_prefix("gpt-")?.split('-').next()?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn is_openai_reasoning_model(model: &str) -> bool {
    (gpt_version(model).is_some_and(|v| v >= (5, 0)) && !model.contains("-chat"))
        || model == "codex-mini"
        || model.starts_with("codex-mini-")
        || matches!(model.split('-').next(), Some("o1" | "o3" | "o4"))
}

fn supports_openai_xhigh(model: &str) -> bool {
    model.starts_with("gpt-5.1-codex-max") || gpt_version(model).is_some_and(|v| v >= (5, 2))
}

/// The closest level the Responses API takes for `model`. Not every model has `minimal`, but all have `low`.
fn openai_effort<'a>(model: &str, effort: &'a str) -> Option<&'a str> {
    match effort {
        "minimal" => Some("low"),
        "low" | "medium" | "high" => Some(effort),
        "xhigh" | "max" | "ultra" | "persistent" => Some(if supports_openai_xhigh(model) { "xhigh" } else { "high" }),
        _ => None,
    }
}

fn gemini_thinking_budget(model: &str, effort: &str) -> Option<u32> {
    match effort {
        "minimal" => Some(512),
        "low" => Some(1024),
        "medium" => Some(8192),
        "xhigh" | "max" | "ultra" | "persistent" if !model.contains("-flash") => Some(32768),
        "high" | "xhigh" | "max" | "ultra" | "persistent" => Some(24576),
        _ => None,
    }
}

fn strip_openai_account_scoped_items(payload: &mut Value) {
    if let Some(input) = payload.get_mut("input").and_then(Value::as_array_mut) {
        input.retain(|item| item["type"] != "reasoning");
        for item in input.iter_mut().filter_map(Value::as_object_mut) { item.remove("id"); }
    }
}

fn sanitize_openai_responses_for_cross_account(payload: &mut Value) {
    strip_openai_account_scoped_items(payload);
    if let Some(object) = payload.as_object_mut() { object.remove("previous_response_id"); }
}

impl NativeRequest<'_> {
    fn build(&self, client: &reqwest::Client, model: &str, key: &str, cross_account: bool) -> Result<(reqwest::Request, u64), String> {
        let mut payload = self.payload.clone();
        let effort = self.effort.map(str::trim);
        let request = if self.provider == ProviderKind::Codex {
            payload["model"] = json!(model);
            payload["stream"] = json!(true);
            payload["store"] = json!(false);
            if cross_account { sanitize_openai_responses_for_cross_account(&mut payload); }
            let obj = payload.as_object_mut().expect("validated object payload");
            obj.remove("reasoning");
            const ENCRYPTED: &str = "reasoning.encrypted_content";
            if is_openai_reasoning_model(model) {
                let inc = obj.entry("include").or_insert_with(|| json!([])).as_array_mut().ok_or("OpenAI include must be an array")?;
                if !inc.iter().any(|v| v == ENCRYPTED) { inc.push(json!(ENCRYPTED)); }
                if let Some(eff) = effort.and_then(|e| openai_effort(model, e)) {
                    obj.insert("reasoning".into(), json!({"effort": eff, "summary": "auto"}));
                }
            } else {
                if let Some(inc) = obj.get_mut("include") {
                    if let Some(fields) = inc.as_array_mut() { fields.retain(|v| v != ENCRYPTED); }
                    if inc.as_array().is_none_or(Vec::is_empty) { obj.remove("include"); }
                }
                if !cross_account { strip_openai_account_scoped_items(&mut payload); }
            }
            client.post(format!("{OPENAI_API_BASE}/v1/responses")).bearer_auth(key)
        } else {
            if ["-image", "-tts", "-audio", "-live"].iter().any(|tag| model.contains(tag)) {
                if let Some(cfg) = payload.get_mut("generationConfig").and_then(Value::as_object_mut) { cfg.remove("thinkingConfig"); }
            } else if model.starts_with("gemini-2.5-") || model.starts_with("gemini-3") || model.starts_with("gemini-4") {
                let cfg = payload.as_object_mut().expect("validated object payload")
                    .entry("generationConfig").or_insert_with(|| json!({})).as_object_mut().ok_or("Gemini generationConfig must be an object")?;
                let thinking = cfg.entry("thinkingConfig").or_insert_with(|| json!({})).as_object_mut().ok_or("Gemini thinkingConfig must be an object")?;
                thinking.entry("includeThoughts").or_insert(json!(true));
                if let Some(budget) = effort.and_then(|e| gemini_thinking_budget(model, e)) {
                    thinking.remove("thinkingLevel");
                    thinking.insert("thinkingBudget".into(), json!(budget));
                }
            }
            client.post(format!("{GEMINI_API_BASE}/v1beta/models/{model}:streamGenerateContent?alt=sse")).header("x-goog-api-key", key)
        };
        request.header(header::ACCEPT, "text/event-stream").json(&payload).build()
            .map(|req| (req, estimate_sanitized_input_tokens(&payload)))
            .map_err(|_| "Invalid native stream request".into())
    }
}

#[derive(Debug)]
pub struct NativeStreamFailure {
    pub message: String,
    pub request_refused: bool,
}
impl From<String> for NativeStreamFailure {
    fn from(message: String) -> Self { Self { message, request_refused: false } }
}
impl From<&str> for NativeStreamFailure {
    fn from(message: &str) -> Self { message.to_owned().into() }
}

fn with_reason(mut message: String, reason: &str) -> String {
    if !reason.trim().is_empty() { message.push_str(": "); message.push_str(reason); }
    message
}

enum NativeStreamError { Rejected(u16, String), Interrupted(NativeStreamFailure) }
impl From<&'static str> for NativeStreamError {
    fn from(message: &'static str) -> Self { Self::Interrupted(message.into()) }
}
impl From<NativeStreamFailure> for NativeStreamError {
    fn from(failure: NativeStreamFailure) -> Self { Self::Interrupted(failure) }
}

#[optimize(speed)]
fn openai_item_has_output(event: &Value) -> bool {
    let has_text = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    let item = &event["item"];
    match event["type"].as_str() {
        Some("response.output_item.added" | "response.output_item.done") => {
            item["type"].as_str().is_some_and(|k| k.ends_with("_call"))
                || item["content"].as_array().is_some_and(|ps| ps.iter().any(|p| has_text(&p["text"])))
                || has_text(&item["encrypted_content"])
                || item["summary"].as_array().is_some_and(|ps| ps.iter().any(|p| has_text(&p["text"])))
        }
        Some("response.content_part.done" | "response.reasoning_summary_part.done") => has_text(&event["part"]["text"]),
        Some("response.output_text.done" | "response.reasoning_summary_text.done" | "response.reasoning_text.done") => has_text(&event["text"]),
        Some("response.function_call_arguments.done") => has_text(&event["arguments"]),
        Some("response.custom_tool_call_input.done") => has_text(&event["input"]),
        _ => false,
    }
}

async fn consume_native_events(
    provider: ProviderKind, events: &mut NativeEvents, reply: &mut NativeStreamReply,
    tx: &UnboundedSender<NativeStreamDelta>, spend: &mut NativeStreamSpendGuard,
) -> Result<(), NativeStreamError> {
    let mut gemini = GeminiStreamAccumulator::default();
    let mut emitted_any_output = false;
    loop {
        let next = tokio::select! {
            next = events.next() => next?,
            _ = tx.closed() => return Err("Session closed while receiving upstream output".into()),
        };
        let Some(event) = next else { break };
        if !emitted_any_output && let Some((status, error)) = native_rejection(&event) {
            return Err(NativeStreamError::Rejected(status, json!({"error": error}).to_string()));
        }
        let finished = if provider == ProviderKind::Codex {
            emitted_any_output |= openai_item_has_output(&event);
            parse_openai_responses_sse_events(event, reply, tx, &mut spend.streamed_output_bytes)
        } else {
            gemini.push(event, reply, tx, &mut spend.streamed_output_bytes).map(|()| false)
        };
        spend.seen.merge_max(reply.billable_usage(provider));
        emitted_any_output |= spend.streamed_output_bytes > 0 || !reply.tool_calls.is_empty();
        if finished? { return Ok(()); }
    }
    if provider == ProviderKind::Antigravity && gemini.finished {
        reply.raw_output = if gemini.parts.is_empty() { Value::Null } else { json!({"role": "model", "parts": gemini.parts}) };
        Ok(())
    } else {
        Err("Upstream stream ended before completion".into())
    }
}

struct NativeStreamSpendGuard {
    manager: ApiCreditsManager,
    store: Arc<Store>,
    runtime: tokio::runtime::Handle,
    call: RecentApiCall,
    cycle: String,
    previous_cycle: Option<String>,
    started: Instant,
    billable_started: bool,
    settled: bool,
    seen: ApiUsage,
    estimated_input_tokens: u64,
    streamed_output_bytes: usize,
}

impl NativeStreamSpendGuard {
    #[allow(clippy::too_many_arguments)]
    fn new(
        manager: &ApiCreditsManager, store: &Arc<Store>, reply: &NativeStreamReply, candidate: &CreditCandidate,
        previous_cycle: Option<String>, started: Instant, status: u16, estimated_input_tokens: u64,
    ) -> Self {
        let provider = candidate.provider;
        Self {
            manager: manager.clone(), store: Arc::clone(store), runtime: tokio::runtime::Handle::current(),
            call: RecentApiCall {
                id: Uuid::new_v4().to_string(), at: Utc::now(),
                source: if provider == ProviderKind::Codex { "session_openai_api" } else { "session_gemini_api" }.into(),
                provider, account_id: reply.account_id.clone(), account_label: reply.account_label.clone(),
                model: reply.model.clone(), input_tokens: 0, output_tokens: 0, est_cost_usd: 0.0, latency_ms: 0,
                status, failovers: reply.failovers,
            },
            cycle: candidate.cycle_key.clone(), previous_cycle, started, billable_started: true, settled: false,
            seen: ApiUsage::default(), estimated_input_tokens, streamed_output_bytes: 0,
        }
    }

    fn settle(&mut self, status: u16, estimated: bool) -> tokio::task::JoinHandle<Result<(), String>> {
        self.settled = true;
        let mut usage = self.seen;
        if estimated {
            if usage.input_tokens == 0 { usage.input_tokens = self.estimated_input_tokens; }
            if usage.output_tokens == 0 { usage.output_tokens = (self.streamed_output_bytes / 4) as u64; }
        }
        let mut call = self.call.clone();
        call.status = status;
        call.input_tokens = usage.input_tokens;
        call.output_tokens = usage.output_tokens;
        call.est_cost_usd = estimate_cost_usd_usage(call.provider, &call.model, usage);
        if estimated { call.est_cost_usd = call.est_cost_usd.max(0.000001); }
        call.latency_ms = self.started.elapsed().as_millis() as u64;
        let (store, manager, cycle, prev) = (Arc::clone(&self.store), self.manager.clone(), self.cycle.clone(), self.previous_cycle.clone());
        self.runtime.spawn(async move {
            let res = manager.record_spend_entry(&store, call, &cycle, prev.as_deref()).await;
            if res.is_err() { tracing::error!("Could not persist native stream usage"); }
            res
        })
    }
}

impl Drop for NativeStreamSpendGuard {
    fn drop(&mut self) { if self.billable_started && !self.settled { self.settle(499, true); } }
}

#[derive(Default)]
struct SseEventDecoder { event_name: Option<String>, line: Vec<u8>, data: String, after_cr: bool, seen_line: bool }

impl SseEventDecoder {
    #[optimize(speed)]
    fn next(&mut self, chunk: &mut &[u8]) -> Result<Option<(Option<String>, String)>, &'static str> {
        while !chunk.is_empty() {
            if self.after_cr {
                self.after_cr = false;
                if let Some(rest) = chunk.strip_prefix(b"\n") { *chunk = rest; continue; }
            }
            let (line_bytes, delim_rest) = match chunk.split_once(|&b| matches!(b, b'\n' | b'\r')) {
                Some((line_bytes, rest)) => (line_bytes, Some((chunk[line_bytes.len()], rest))),
                None => (*chunk, None),
            };
            if self.event_name.as_ref().map_or(0, String::len) + self.data.len() + self.line.len() + line_bytes.len() > MAX_SSE_LINE_BUF_BYTES {
                return Err("SSE event exceeds the size limit");
            }
            self.line.extend_from_slice(line_bytes);
            let Some((delimiter, rest)) = delim_rest else { *chunk = &[]; break };
            *chunk = rest;
            self.after_cr = delimiter == b'\r';
            let line = std::str::from_utf8(&self.line).map_err(|_| "Invalid UTF-8 in SSE stream")?;
            let line = if self.seen_line { line } else { self.seen_line = true; line.trim_prefix('\u{feff}') };
            if line.is_empty() {
                self.line.clear();
                let name = self.event_name.take();
                if !self.data.is_empty() { self.data.pop(); return Ok(Some((name, std::mem::take(&mut self.data)))); }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.trim_prefix(' ');
            if field == "event" { self.event_name = Some(value.to_owned()); }
            else if field == "data" { self.data.push_str(value); self.data.push('\n'); }
            self.line.clear();
        }
        Ok(None)
    }

    fn finish(&self) -> Result<(), &'static str> {
        if self.line.is_empty() && self.data.is_empty() { Ok(()) } else { Err("Upstream closed mid-SSE event") }
    }
}

struct NativeEvents { response: reqwest::Response, chunk: Bytes, decoder: SseEventDecoder }

impl NativeEvents {
    async fn next(&mut self) -> Result<Option<Value>, &'static str> {
        loop {
            let mut unread = self.chunk.as_ref();
            let event = self.decoder.next(&mut unread)?;
            self.chunk = self.chunk.slice(self.chunk.len() - unread.len()..);
            if let Some((name, data)) = event {
                if data.trim() == "[DONE]" { return Ok(None); }
                let mut value: Value = serde_json::from_str(&data).map_err(|_| "Invalid JSON in SSE event")?;
                if let Some(name) = name && (name == "error" || name.starts_with("response.")) && let Some(obj) = value.as_object_mut() {
                    obj.entry("type").or_insert(Value::String(name));
                }
                return Ok(Some(value));
            }
            match self.response.chunk().await.map_err(|_| "Upstream stream read failed")? {
                Some(bytes) => self.chunk = bytes,
                None => { self.decoder.finish()?; return Ok(None); }
            }
        }
    }
}

#[optimize(speed)]
fn native_rejection(event: &Value) -> Option<(u16, &Value)> {
    let err = if event["type"] == "response.failed" { &event["response"]["error"] }
        else if event["error"].is_object() { &event["error"] }
        else if event["type"] == "error" { event }
        else { return None; };
    let status = err["code"].as_u64().or_else(|| err["status_code"].as_u64())
        .and_then(|n| u16::try_from(n).ok()).filter(|n| (400..600).contains(n))
        .unwrap_or_else(|| match err["code"].as_str().or_else(|| err["status"].as_str()) {
            Some("rate_limit_exceeded" | "rate_limit_error" | "insufficient_quota" | "billing_hard_limit_reached" | "credit_balance_exhausted" | "RESOURCE_EXHAUSTED") => 429,
            Some("invalid_api_key" | "UNAUTHENTICATED") => 401,
            Some("permission_denied" | "PERMISSION_DENIED") => 403,
            Some("server_error" | "internal_error" | "INTERNAL") => 500,
            Some("UNAVAILABLE") => 503,
            _ => 400,
        });
    Some((status, err))
}

#[optimize(speed)]
fn emit_native_text(
    reply: &mut NativeStreamReply, tx: &UnboundedSender<NativeStreamDelta>, text: &str, reasoning: bool, streamed_bytes: &mut usize,
) -> Result<(), &'static str> {
    if text.is_empty() { return Ok(()); }
    *streamed_bytes = streamed_bytes.saturating_add(text.len());
    let delta = if reasoning { NativeStreamDelta::Reasoning(text.to_owned()) } else { reply.assistant_text.push_str(text); NativeStreamDelta::Text(text.to_owned()) };
    tx.send(delta).map_err(|_| "Session closed while receiving upstream output")
}

#[optimize(speed)]
fn parse_openai_responses_sse_events(
    mut event: Value, reply: &mut NativeStreamReply, tx: &UnboundedSender<NativeStreamDelta>, streamed_bytes: &mut usize,
) -> Result<bool, NativeStreamFailure> {
    let response = &event["response"];
    if response["usage"].is_object() {
        let usage = extract_json_usage(response);
        (reply.input_tokens, reply.output_tokens, reply.cached_input_tokens) = (usage.input_tokens, usage.output_tokens, usage.cache_read_tokens);
        reply.reasoning_tokens = response["usage"]["output_tokens_details"]["reasoning_tokens"].as_u64().unwrap_or(0);
    }
    match event["type"].as_str() {
        Some(kind @ ("response.output_text.delta" | "response.reasoning_summary_text.delta" | "response.reasoning_text.delta")) => {
            let delta = event["delta"].as_str().ok_or("OpenAI stream delta is missing text")?;
            emit_native_text(reply, tx, delta, kind != "response.output_text.delta", streamed_bytes)?;
        }
        Some("response.function_call_arguments.delta" | "response.custom_tool_call_input.delta") => {
            if let Some(delta) = event["delta"].as_str() { *streamed_bytes = streamed_bytes.saturating_add(delta.len()); }
        }
        Some("response.completed") => {
            let output = response["output"].as_array().ok_or("OpenAI completion is missing output")?;
            let mut final_text = String::new();
            for item in output {
                if item["type"] == "message" {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text" && let Some(text) = part["text"].as_str() { final_text.push_str(text); }
                    }
                }
                if item["type"] == "function_call" && item["status"].as_str().is_none_or(|s| s == "completed") {
                    let args = item["arguments"].as_str().ok_or("Missing OpenAI tool arguments")?;
                    reply.tool_calls.push(NativeToolCall {
                        call_id: item["call_id"].as_str().filter(|s| !s.is_empty()).ok_or("Missing OpenAI tool call_id")?.to_owned(),
                        name: item["name"].as_str().filter(|s| !s.is_empty()).ok_or("Missing OpenAI tool name")?.to_owned(),
                        arguments: serde_json::from_str(args).map_err(|_| "Invalid JSON in OpenAI tool arguments")?,
                    });
                }
            }
            if !final_text.is_empty() { reply.assistant_text = final_text; }
            reply.raw_output = event["response"]["output"].take();
            return Ok(true);
        }
        Some("response.failed" | "error") => {
            let reason = response["error"]["message"].as_str().or_else(|| event["error"]["message"].as_str()).or_else(|| event["message"].as_str());
            return Err(with_reason("OpenAI response failed".into(), reason.unwrap_or("")).into());
        }
        Some("response.incomplete") => return Err(match response["incomplete_details"]["reason"].as_str() {
            Some("max_output_tokens") => "OpenAI response incomplete (max_output_tokens)",
            Some("content_filter") => "OpenAI response incomplete (content_filter)",
            _ => "OpenAI response incomplete",
        }.into()),
        None if event.as_object().is_some_and(|o| o.is_empty()) => {}
        None => return Err("OpenAI stream event is missing its type".into()),
        _ => {}
    }
    Ok(false)
}

#[derive(Default)]
struct GeminiStreamAccumulator { parts: Vec<Value>, finished: bool }

fn gemini_prompt_blocked(event: &Value) -> bool {
    event["promptFeedback"]["blockReason"].as_str().is_some_and(|s| !s.is_empty() && s != "BLOCK_REASON_UNSPECIFIED")
}

impl GeminiStreamAccumulator {
    #[optimize(speed)]
    fn push(
        &mut self, mut event: Value, reply: &mut NativeStreamReply, tx: &UnboundedSender<NativeStreamDelta>, streamed_bytes: &mut usize,
    ) -> Result<(), NativeStreamFailure> {
        let usage = &event["usageMetadata"];
        for (field, total) in [
            ("promptTokenCount", &mut reply.input_tokens), ("candidatesTokenCount", &mut reply.output_tokens),
            ("cachedContentTokenCount", &mut reply.cached_input_tokens), ("thoughtsTokenCount", &mut reply.reasoning_tokens),
        ] {
            if let Some(n) = usage[field].as_u64() { *total = (*total).max(n); }
        }
        if let Some(error) = event.get("error") {
            return Err(with_reason("Gemini stream failed".into(), error["message"].as_str().unwrap_or("")).into());
        }
        if gemini_prompt_blocked(&event) {
            return Err(NativeStreamFailure { message: "Gemini blocked the prompt".into(), request_refused: true });
        }
        let Some(candidate) = event.get_mut("candidates").and_then(Value::as_array_mut).and_then(|c| c.first_mut()) else { return Ok(()); };
        if let Some(parts) = candidate.get_mut("content").and_then(|c| c.get_mut("parts")).and_then(Value::as_array_mut) {
            for part in parts.drain(..) {
                if let Some(text) = part["text"].as_str() {
                    emit_native_text(reply, tx, text, part["thought"] == true, streamed_bytes)?;
                }
                if let Some(call) = part.get("functionCall") {
                    let name = call["name"].as_str().filter(|s| !s.is_empty()).ok_or("Missing Gemini function name")?;
                    let arguments = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    if !arguments.is_object() { return Err("Invalid Gemini function arguments".into()); }
                    *streamed_bytes = streamed_bytes.saturating_add(call.to_string().len());
                    reply.tool_calls.push(NativeToolCall {
                        call_id: call["id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| Uuid::new_v4().to_string()),
                        name: name.to_owned(), arguments,
                    });
                }
                self.parts.push(part);
            }
        }
        match candidate["finishReason"].as_str() {
            None | Some("FINISH_REASON_UNSPECIFIED") => {}
            Some("STOP") => self.finished = true,
            Some("MAX_TOKENS") => return Err("Gemini response incomplete (MAX_TOKENS)".into()),
            Some("SAFETY") => return Err("Gemini response blocked (SAFETY)".into()),
            Some("MALFORMED_FUNCTION_CALL") => return Err("Gemini returned a malformed function call".into()),
            Some(_) => return Err("Gemini stream ended with an unsuccessful finishReason".into()),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApiUsage { pub input_tokens: u64, pub output_tokens: u64, pub cache_read_tokens: u64, pub cache_write_tokens: u64 }

impl ApiUsage {
    #[optimize(speed)]
    fn merge_max(&mut self, other: ApiUsage) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.max(other.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.max(other.cache_write_tokens);
    }
}

#[optimize(speed)]
fn drain_complete_lines(buf: &mut Vec<u8>, chunk: &[u8], mut on_line: impl FnMut(&str)) {
    if buf.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BUF_BYTES { buf.clear(); }
    // Buffered leftovers never contain a newline, so only the new bytes need scanning.
    let (mut start, mut scan) = (0, buf.len());
    buf.extend_from_slice(chunk);
    while let Some((line, _)) = buf[scan..].split_once(|&b| b == b'\n') {
        let end = scan + line.len() + 1;
        if let Ok(s) = std::str::from_utf8(&buf[start..end]) { on_line(s); }
        (start, scan) = (end, end);
    }
    if start == buf.len() { buf.clear(); } else if start > 0 { buf.drain(..start); }
}

#[derive(Default)]
struct ChatUsageFilter {
    event: Vec<u8>, in_line: bool, passthrough: bool,
}

impl ChatUsageFilter {
    fn usage_only(event: &[u8]) -> bool {
        let Ok(s) = std::str::from_utf8(event) else { return false };
        let data = s.lines().filter_map(|line| line.strip_prefix("data:")).collect::<Vec<_>>().join("\n");
        serde_json::from_str::<Value>(&data).is_ok_and(|v| v["choices"].as_array().is_some_and(Vec::is_empty) && v["usage"].is_object())
    }

    fn feed(&mut self, chunk: &[u8]) -> Bytes {
        let mut out = Vec::new();
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            let blank = !self.in_line && matches!(part, b"\n" | b"\r\n");
            self.in_line = !part.ends_with(b"\n") && (self.in_line || part != b"\r");
            if !self.passthrough && self.event.len() + part.len() > MAX_SSE_LINE_BUF_BYTES {
                out.append(&mut self.event);
                self.passthrough = true;
            }
            if self.passthrough {
                out.extend_from_slice(part);
                if blank { self.passthrough = false; }
                continue;
            }
            self.event.extend_from_slice(part);
            if blank {
                if Self::usage_only(&self.event) {
                    for line in self.event.split_inclusive(|&b| b == b'\n').filter(|line| line.starts_with(b":")) {
                        out.extend_from_slice(line);
                    }
                    self.event.clear();
                } else {
                    out.append(&mut self.event);
                }
            }
        }
        Bytes::from(out)
    }

    fn finish(&mut self) -> Bytes { Bytes::from(std::mem::take(&mut self.event)) }
}

#[derive(Default)]
pub struct UsageTap { buf: Vec<u8>, pub usage: ApiUsage, image_usage: Option<Value> }

impl UsageTap {
    #[optimize(speed)]
    pub fn feed(&mut self, chunk: &[u8]) {
        let (usage, image_usage) = (&mut self.usage, &mut self.image_usage);
        drain_complete_lines(&mut self.buf, chunk, |s| usage.merge_max(scan_sse_usage_struct(s, image_usage)));
    }
    pub fn finish(&mut self) {
        if !self.buf.is_empty() {
            if let Ok(s) = std::str::from_utf8(&self.buf) { self.usage.merge_max(scan_sse_usage_struct(s, &mut self.image_usage)); }
            self.buf.clear();
        }
    }
}

#[optimize(speed)]
fn estimate_sanitized_input_tokens(payload: &Value) -> u64 {
    #[optimize(speed)]
    fn byte_cost(value: &Value, field: &str) -> u64 {
        const MEDIA_BYTES: u64 = 1_600 * 4;
        match value {
            Value::String(s) if field == "image_url" && s.starts_with("data:") => MEDIA_BYTES,
            Value::String(s) => s.len() as u64,
            Value::Array(items) => items.iter().map(|i| byte_cost(i, "")).sum(),
            Value::Object(obj) => obj.iter().filter(|(k, _)| k.as_str() != "encrypted_content").map(|(k, child)| {
                let bytes = match (field, k.as_str()) {
                    ("inlineData", "data") if child.is_string() => MEDIA_BYTES,
                    ("image_url", "url") => byte_cost(child, "image_url"),
                    _ => byte_cost(child, k),
                };
                k.len() as u64 + bytes
            }).sum(),
            _ => 0,
        }
    }
    (byte_cost(payload, "") / 4).clamp(1, 200_000)
}

/// Reads the usage block of a JSON reply that may stop at any byte. Only a block that arrived whole counts, and only at
/// the top level: generated text and tool input can contain look-alikes.
fn partial_json_usage(body: &[u8]) -> Value {
    struct UsageFields<'a>(&'a mut Value);
    impl<'de> de::Visitor<'de> for UsageFields<'_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("a JSON object") }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if matches!(key.as_str(), "usage" | "usageMetadata") { self.0[key] = map.next_value()?; }
                else { map.next_value::<de::IgnoredAny>()?; }
            }
            Ok(())
        }
    }
    let mut found = json!({});
    // The error only marks where the reply was cut off; what was read before it stands.
    let _ = serde_json::Deserializer::from_slice(body).deserialize_map(UsageFields(&mut found));
    found
}

/// Dropping an armed guard bills what has arrived for an accepted proxy or Studio call.
struct SpendGuard {
    mgr: ApiCreditsManager, store: Arc<Store>, runtime: tokio::runtime::Handle,
    account_id: String, provider: ProviderKind, source: String, model: String,
    started: Instant, status_u16: u16, failovers: usize, estimated_input_tokens: u64, armed: bool,
    /// Usage seen in an SSE reply.
    tap: UsageTap,
    /// What has arrived of a JSON reply.
    body: Vec<u8>,
    /// Quality, size and number of the images asked for.
    image: Option<(String, String, usize)>,
}

impl SpendGuard {
    async fn read_body(&mut self, resp: &mut reqwest::Response) -> reqwest::Result<()> {
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => self.body.extend_from_slice(&chunk),
                Ok(None) => return Ok(()),
                Err(e) => {
                    self.status_u16 = 502;
                    self.record_now().await;
                    return Err(e);
                }
            }
        }
    }

    async fn record_now(&mut self) { if self.armed { let _ = self.settle_received().await; } }

    fn settle_received(&mut self) -> tokio::task::JoinHandle<()> {
        self.tap.finish();
        let (usage, cost) = self.bill(&partial_json_usage(&self.body));
        self.spawn_record(usage, cost.max(0.000001))
    }

    /// Usage and cost according to the stream or `reply`. What upstream did not report is estimated from the request.
    fn bill(&self, reply: &Value) -> (ApiUsage, f64) {
        let mut usage = self.tap.usage;
        usage.merge_max(extract_json_usage(reply));
        if usage.input_tokens == 0 && usage.cache_read_tokens == 0 && usage.cache_write_tokens == 0 {
            usage.input_tokens = self.estimated_input_tokens;
        }
        let cost = match &self.image {
            Some((quality, size, requested)) => {
                let made = reply["data"].as_array().map_or(*requested, Vec::len);
                estimate_image_cost_usd(self.tap.image_usage.as_ref().unwrap_or(reply), quality, size, made.max(1))
            }
            _ => estimate_cost_usd_usage(self.provider, &self.model, usage),
        };
        (usage, cost)
    }

    fn spawn_record(&mut self, usage: ApiUsage, cost: f64) -> tokio::task::JoinHandle<()> {
        let elapsed = self.started.elapsed().as_millis() as u64;
        let (mgr, store, account_id, provider, source, model, status_u16, failovers) = (
            self.mgr.clone(), self.store.clone(), self.account_id.clone(), self.provider,
            self.source.clone(), self.model.clone(), self.status_u16, self.failovers,
        );
        self.armed = false;
        self.runtime.spawn(async move {
            mgr.record_spend(&store, &account_id, provider, &source, &model, usage.input_tokens, usage.output_tokens, cost, elapsed, status_u16, failovers).await;
        })
    }
}

impl Drop for SpendGuard {
    fn drop(&mut self) { if self.armed { self.settle_received(); } }
}

struct AnthropicSseTranslator {
    buf: Vec<u8>, id: String, model: String, created: i64, saw_stop: bool, sent_done: bool, input_tokens: u64, output_tokens: u64,
}

impl AnthropicSseTranslator {
    fn new(model: String) -> Self {
        Self {
            buf: Vec::new(), id: format!("chatcmpl-{}", Uuid::new_v4().simple()), model,
            created: Utc::now().timestamp(), saw_stop: false, sent_done: false, input_tokens: 0, output_tokens: 0,
        }
    }

    #[optimize(speed)]
    fn feed(&mut self, chunk: &[u8]) -> Bytes {
        let mut out = String::new();
        let mut buf = std::mem::take(&mut self.buf);
        drain_complete_lines(&mut buf, chunk, |s| self.process_line(s, &mut out));
        self.buf = buf;
        Bytes::from(out)
    }

    fn finish(&mut self) -> Bytes {
        let mut out = String::new();
        if !self.buf.is_empty() {
            let rem = std::mem::take(&mut self.buf);
            if let Ok(s) = std::str::from_utf8(&rem) { self.process_line(s, &mut out); }
        }
        if !self.saw_stop && !self.sent_done {
            self.sent_done = true;
            out.push_str("data: {\"error\":{\"type\":\"stream_truncated\",\"message\":\"Upstream stream ended before completion\"}}\n\n");
        }
        Bytes::from(out)
    }

    #[optimize(speed)]
    fn emit_chunk(&self, out: &mut String, delta: Value, finish_reason: Option<&str>, usage: Option<Value>) {
        let mut ev = json!({
            "id": self.id, "object": "chat.completion.chunk", "created": self.created, "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]
        });
        if let Some(u) = usage { ev["usage"] = u; }
        use std::fmt::Write;
        let _ = write!(out, "data: {ev}\n\n");
    }

    #[optimize(speed)]
    fn process_line(&mut self, line: &str, out: &mut String) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { return };
        if self.sent_done || data.is_empty() || data == "[DONE]" { return; }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return };
        match v["type"].as_str() {
            Some("message_start") => {
                if let Some(mid) = v["message"]["id"].as_str() { self.id = mid.to_owned(); }
                if let Some(m) = v["message"]["model"].as_str() { self.model = m.to_owned(); }
                if let Some(i) = v["message"]["usage"]["input_tokens"].as_u64() { self.input_tokens = i; }
                self.emit_chunk(out, json!({"role": "assistant"}), None, None);
            }
            Some("content_block_delta") => {
                if v["delta"]["type"].as_str() == Some("text_delta") && let Some(txt) = v["delta"]["text"].as_str() {
                    self.emit_chunk(out, json!({"content": txt}), None, None);
                }
            }
            Some("message_delta") => {
                if let Some(o) = v["usage"]["output_tokens"].as_u64() { self.output_tokens = o; }
                let usage = json!({"prompt_tokens": self.input_tokens, "completion_tokens": self.output_tokens, "total_tokens": self.input_tokens.saturating_add(self.output_tokens)});
                self.emit_chunk(out, json!({}), Some(map_anthropic_stop_reason(v["delta"]["stop_reason"].as_str())), Some(usage));
            }
            Some("message_stop") => { self.saw_stop = true; self.sent_done = true; out.push_str("data: [DONE]\n\n"); }
            Some("error") => {
                self.sent_done = true;
                let kind = v["error"]["type"].as_str().unwrap_or("upstream_error");
                use std::fmt::Write;
                let _ = write!(out, "data: {}\n\n", json!({"error": {"type": kind, "message": "Upstream stream error"}}));
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RecentApiCall {
    pub id: String,
    pub at: DateTime<Utc>,
    pub source: String,
    pub provider: ProviderKind,
    pub account_id: String,
    pub account_label: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub est_cost_usd: f64,
    pub latency_ms: u64,
    pub status: u16,
    pub failovers: usize,
}

impl RecentApiCall {
    fn add_usage_to(&self, meta: &mut ApiCreditVaultMeta) {
        meta.spent_usd = ((meta.spent_usd + self.est_cost_usd) * 1_000_000.0).round() / 1_000_000.0;
        meta.input_tokens = meta.input_tokens.saturating_add(self.input_tokens);
        meta.output_tokens = meta.output_tokens.saturating_add(self.output_tokens);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiCreditPoolAccount {
    pub is_active_api_credit: bool,
    pub account_id: String,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub tier_label: String,
    pub preferred_browser: Option<String>,
    pub keys_url: String,
    pub balance_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_keys_url: Option<String>,
    pub monthly_allowance_usd: f64,
    pub resets_monthly: bool,
    pub next_expiry_iso: Option<String>,
    pub days_until_expiry: Option<i64>,
    pub claimed: bool,
    pub has_key: bool,
    pub key_hint: Option<String>,
    pub has_admin_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_hint: Option<String>,
    pub verified_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub cycle_key: String,
    pub spent_usd: f64,
    pub remaining_usd: f64,
    pub balance_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_synced_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_sync_error: Option<String>,
    pub request_count: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub exhausted: bool,
    pub over_allowance: bool,
    pub verified_models: Vec<String>,
    pub cook_rank: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalKeyDiscoveryResult {
    pub imported: usize,
    pub scanned_candidates: usize,
    pub skipped_ambiguous: usize,
}

#[derive(Clone, Serialize)]
pub struct ApiCreditsStatusResponse {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub active_api_accounts: HashMap<ProviderKind, String>,
    pub proxy_openai_base_url: String,
    pub proxy_anthropic_base_url: String,
    pub proxy_token: String,
    pub total_monthly_allowance_usd: f64,
    pub total_ready_allowance_usd: f64,
    pub total_spent_usd: f64,
    pub total_remaining_ready_usd: f64,
    pub ready_key_count: usize,
    pub accounts: Vec<ApiCreditPoolAccount>,
    pub recent_calls: Vec<RecentApiCall>,
}
impl fmt::Debug for ApiCreditsStatusResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiCreditsStatusResponse")
            .field("active_api_accounts", &self.active_api_accounts)
            .field("proxy_openai_base_url", &self.proxy_openai_base_url)
            .field("proxy_anthropic_base_url", &self.proxy_anthropic_base_url)
            .field_with("proxy_token", |f| write!(f, "<redacted {}B>", self.proxy_token.len()))
            .field("total_monthly_allowance_usd", &self.total_monthly_allowance_usd)
            .field("total_ready_allowance_usd", &self.total_ready_allowance_usd)
            .field("total_spent_usd", &self.total_spent_usd)
            .field("total_remaining_ready_usd", &self.total_remaining_ready_usd)
            .field("ready_key_count", &self.ready_key_count)
            .field("accounts", &self.accounts)
            .field("recent_calls", &self.recent_calls)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StudioMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StudioTarget {
    pub provider: Option<ProviderKind>,
    pub account_id: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StudioRunRequest {
    pub mode: Option<String>,
    pub provider: Option<ProviderKind>,
    pub account_id: Option<String>,
    pub model: Option<String>,
    pub system: Option<String>,
    #[serde(default)]
    pub messages: Vec<StudioMessage>,
    pub web_search: Option<bool>,
    pub max_tokens: Option<u32>,
    pub image_size: Option<String>,
    pub image_quality: Option<String>,
    pub targets: Option<Vec<StudioTarget>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StudioCitation {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StudioResultItem {
    pub provider: ProviderKind,
    pub account_id: String,
    pub account_label: String,
    pub model: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<&'static str>,
    pub images: Vec<String>,
    pub citations: Vec<StudioCitation>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub est_cost_usd: f64,
    pub latency_ms: u64,
    pub failovers: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl StudioResultItem {
    fn ok(cand: &CreditCandidate, model: String, parsed: ParsedReply, images: Vec<String>, est_cost_usd: f64, latency_ms: u64, failovers: usize) -> Self {
        Self {
            provider: cand.provider, account_id: cand.account_id.clone(), account_label: cand.display_label.clone(),
            model, text: parsed.text, notice: parsed.notice, images, citations: parsed.citations,
            input_tokens: parsed.usage.input_tokens, output_tokens: parsed.usage.output_tokens,
            est_cost_usd, latency_ms, failovers, error: None,
        }
    }
    fn err(t: &StudioTarget, msg: String) -> Self {
        Self {
            provider: t.provider.unwrap_or(ProviderKind::Codex), account_id: t.account_id.clone().unwrap_or_default(),
            account_label: t.provider.map(|p| p.display_name().to_owned()).unwrap_or_else(|| "API".into()),
            model: t.model.clone().unwrap_or_default(), text: String::new(), notice: None, images: vec![], citations: vec![],
            input_tokens: 0, output_tokens: 0, est_cost_usd: 0.0, latency_ms: 0, failovers: 0, error: Some(msg),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StudioRunResponse { pub ok: bool, pub mode: String, pub results: Vec<StudioResultItem> }

struct ParsedReply { text: String, notice: Option<&'static str>, citations: Vec<StudioCitation>, usage: ApiUsage }

fn parse_studio_reply(provider: ProviderKind, body: &Value) -> ParsedReply {
    let usage = extract_json_usage(body);
    match provider {
        ProviderKind::Codex => {
            let mut notice = (body["status"] == "incomplete").then(|| match body["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => "max_tokens",
                Some("content_filter") => "blocked",
                _ => "incomplete",
            });
            let text = body["output_text"].as_str().unwrap_or("");
            let (mut parts, mut citations) = (Vec::new(), Vec::new());
            if !text.is_empty() { parts.push(text); }
            for item in body["output"].as_array().into_iter().flatten() {
                for part in item["content"].as_array().into_iter().flatten() {
                    let content = match part["type"].as_str() {
                        Some("refusal") => {
                            notice = Some("refusal");
                            part["refusal"].as_str().or_else(|| part["text"].as_str())
                        }
                        Some("output_text" | "text") | None if text.is_empty() => part["text"].as_str(),
                        _ => None,
                    };
                    if let Some(t) = content.filter(|t| !t.is_empty() && *t != text) { parts.push(t); }
                    for ann in part["annotations"].as_array().into_iter().flatten() {
                        if let Some(url) = ann["url"].as_str().filter(|u| u.starts_with("https://")) {
                            citations.push(StudioCitation { title: ann["title"].as_str().unwrap_or(url).to_owned(), url: url.to_owned() });
                        }
                    }
                }
            }
            ParsedReply { text: parts.join("\n\n"), notice, citations: dedup_citations(citations), usage }
        }
        ProviderKind::Claude => {
            let notice = match body["stop_reason"].as_str() {
                Some("max_tokens" | "model_context_window_exceeded") => Some("max_tokens"),
                Some("refusal") => Some("refusal"),
                Some("end_turn" | "stop_sequence") => None,
                _ => Some("incomplete"),
            };
            let text = body["content"].as_array().into_iter().flatten()
                .filter(|b| b["type"].as_str() == Some("text"))
                .filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
            ParsedReply { text, notice, citations: vec![], usage }
        }
        ProviderKind::Antigravity => {
            let candidate = &body["candidates"][0];
            let notice = if gemini_prompt_blocked(body) { Some("blocked") } else {
                match candidate["finishReason"].as_str() {
                    Some("MAX_TOKENS") => Some("max_tokens"),
                    Some("SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII") => Some("blocked"),
                    Some("STOP") | None => None,
                    _ => Some("incomplete"),
                }
            };
            let text = candidate["content"]["parts"].as_array().into_iter().flatten().filter_map(|p| p["text"].as_str()).collect();
            let citations = candidate["groundingMetadata"]["groundingChunks"].as_array().into_iter().flatten()
                .filter_map(|ch| {
                    let url = ch["web"]["uri"].as_str().filter(|u| u.starts_with("https://"))?;
                    Some(StudioCitation { title: ch["web"]["title"].as_str().unwrap_or(url).to_owned(), url: url.to_owned() })
                }).collect();
            ParsedReply { text, notice, citations: dedup_citations(citations), usage }
        }
    }
}

struct CallError { status: u16, body: String, message: String, retry_after: Option<u64>, is_connect_error: bool }
impl CallError {
    fn transport(message: String, is_connect_error: bool) -> Self { Self { status: 0, body: String::new(), message, retry_after: None, is_connect_error } }
    fn http(status: u16, body: String, retry_after: Option<u64>) -> Self {
        let message = extract_error_message(&body);
        Self { status, body, message, retry_after, is_connect_error: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFailure { Exhausted, Cooldown(Duration), Unsupported, AuthInvalid, Transient, Fatal }

#[derive(Debug, Clone)]
pub struct CreditCandidate {
    pub account_id: String, pub provider: ProviderKind, pub display_label: String,
    pub safe_header_label: String, cycle_key: String, pub verified_models: Vec<String>,
}

pub fn build_status_response(store: &PersistedStore, recent_calls: Vec<RecentApiCall>, proxy_token: &str, now: DateTime<Utc>) -> ApiCreditsStatusResponse {
    let accounts = build_credit_pool(store, now);
    let (mut total_monthly, mut total_ready, mut total_spent, mut total_rem_ready, mut ready_count) = (0.0, 0.0, 0.0, 0.0, 0usize);
    for a in &accounts {
        total_monthly += a.monthly_allowance_usd;
        total_spent += a.spent_usd;
        if a.has_key && !a.exhausted {
            total_ready += a.monthly_allowance_usd;
            total_rem_ready += a.remaining_usd;
            ready_count += 1;
        }
    }
    ApiCreditsStatusResponse {
        active_api_accounts: store.active_api_accounts.clone(),
        proxy_openai_base_url: local_proxy_openai_base(),
        proxy_anthropic_base_url: local_proxy_anthropic_base(),
        proxy_token: proxy_token.to_owned(),
        total_monthly_allowance_usd: total_monthly, total_ready_allowance_usd: total_ready,
        total_spent_usd: total_spent, total_remaining_ready_usd: total_rem_ready,
        ready_key_count: ready_count, accounts, recent_calls,
    }
}

fn api_target_url_for_account(acc: &AccountRecord, target: &str, fallback: &'static str, default_country: Option<&str>, tz: Option<&str>) -> &'static str {
    perks::lookup_account_perk_target_action(acc, provider_meta(acc.provider).perk_id, Some(target), default_country, tz)
        .map(|(_, u)| u).unwrap_or(fallback)
}
pub fn api_keys_url_for_account(acc: &AccountRecord, default_country: Option<&str>, tz: Option<&str>) -> &'static str {
    api_target_url_for_account(acc, "keys", provider_meta(acc.provider).keys_url, default_country, tz)
}
pub fn api_balance_url_for_account(acc: &AccountRecord, default_country: Option<&str>, tz: Option<&str>) -> &'static str {
    api_target_url_for_account(acc, "balance", provider_meta(acc.provider).balance_url, default_country, tz)
}
pub fn admin_keys_url_for_provider(provider: ProviderKind) -> Option<&'static str> { provider_meta(provider).admin_keys_url }

struct EffectiveCreditFigures {
    allowance_usd: f64, spent_usd: f64, remaining_usd: f64, balance_source: &'static str,
    live_synced_at: Option<DateTime<Utc>>, live_sync_error: Option<String>,
}

fn local_spend_since_sync(meta: &ApiCreditVaultMeta) -> f64 {
    // Older versions stored no baseline when a sync came before the first call of its cycle. That spending precedes the sync.
    let sync_is_newer = meta.cycle_key.as_deref().zip(meta.live_cycle_key.as_deref())
        .is_some_and(|(spent, synced)| spent.len() == synced.len() && spent < synced);
    if sync_is_newer && meta.live_baseline_local_spent_usd <= 0.0 { return 0.0; }
    (meta.spent_usd - meta.live_baseline_local_spent_usd.max(0.0)).max(0.0)
}

fn admin_spend_since_sync(meta: &ApiCreditVaultMeta) -> f64 {
    meta.live_first_admin_spent_usd.zip(meta.live_latest_admin_spent_usd).map_or(0.0, |(first, latest)| (latest - first).max(0.0))
}

fn effective_credit_figures(meta: Option<&ApiCreditVaultMeta>, allowance: f64, cycle: &str, resets_monthly: bool) -> EffectiveCreditFigures {
    let (allowance_usd, spent_usd, remaining_usd, balance_source) = match meta {
        None => (allowance, 0.0, allowance.max(0.0), "local_estimate"),
        Some(m) => {
            let same = m.cycle_key.as_deref() == Some(cycle);
            let local_spent = if same { m.spent_usd.max(0.0) } else { 0.0 };
            let delta = if same || !resets_monthly { local_spend_since_sync(m) } else { 0.0 };
            let live_ok = m.live_cycle_key.as_deref() == Some(cycle) || (!resets_monthly && m.live_cycle_key.is_some());
            if live_ok && m.live_balance_source.as_deref() == Some("web_console")
                && let Some(live_rem) = m.live_remaining_usd.filter(|v| v.is_finite() && *v >= 0.0)
            {
                let delta = delta.max(admin_spend_since_sync(m));
                let eff_allow = m.live_total_usd.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(allowance).max(live_rem);
                let eff_rem = (live_rem - delta).max(0.0);
                let eff_spent = m.live_spent_usd.filter(|v| v.is_finite() && *v >= 0.0).map(|s| s + delta).unwrap_or_else(|| (eff_allow - eff_rem).max(0.0));
                (eff_allow, round_usd_cents(eff_spent), round_usd_cents(eff_rem), "web_console")
            } else if live_ok && m.live_balance_source.as_deref() == Some("admin_api")
                && let Some(live_spent) = m.live_spent_usd.filter(|v| v.is_finite() && *v >= 0.0)
            {
                let eff_spent = (live_spent + delta).max(local_spent);
                (allowance, round_usd_cents(eff_spent), round_usd_cents((allowance - eff_spent).max(0.0)), "admin_api")
            } else {
                (allowance, local_spent, (allowance - local_spent).max(0.0), "local_estimate")
            }
        }
    };
    EffectiveCreditFigures {
        allowance_usd, spent_usd, remaining_usd, balance_source,
        live_synced_at: meta.and_then(|m| m.live_synced_at),
        live_sync_error: meta.and_then(|m| m.live_sync_error.clone()),
    }
}

struct ApiPerkContext {
    has_perk: bool, resets_monthly: bool, claimed: bool, base_allowance: f64,
    next_expiry_iso: Option<String>, days_until_expiry: Option<i64>, expired_non_renew: bool, cycle: String,
}

fn resolve_api_perk_context(acc: &AccountRecord, store: &PersistedStore, today: NaiveDate, tz: Option<&str>) -> ApiPerkContext {
    let summary = perks::resolve_account_perks(acc, store.default_country.as_deref(), tz, None, true);
    let api_perk = summary.items.iter().find(|p| p.category == "api_credits");
    let resets_monthly = api_perk.is_some_and(|p| p.resets_monthly);
    let (next_expiry_iso, days_until_expiry) = if resets_monthly { next_renewal_for_billing(&acc.billing, today) } else { (None, None) };
    let expired_non_renew = resets_monthly && !acc.billing.auto_renew && days_until_expiry.is_some_and(|d| d < 0);
    let base_allowance = if expired_non_renew { 0.0 } else { api_perk.and_then(|p| p.estimated_monthly_usd).unwrap_or(0.0) };
    let cycle = next_expiry_iso.clone().filter(|_| resets_monthly).unwrap_or_else(|| today.format("%Y-%m").to_string());
    ApiPerkContext { has_perk: api_perk.is_some(), resets_monthly, claimed: api_perk.is_some_and(|p| p.claimed), base_allowance, next_expiry_iso, days_until_expiry, expired_non_renew, cycle }
}

pub fn is_vault_exhausted_for_account(acc: &AccountRecord, store: &PersistedStore, meta: &ApiCreditVaultMeta, now: DateTime<Utc>) -> bool {
    meta.has_key && account_credit_limits(acc, store, meta, now).1
}

pub(crate) fn account_credit_limits(acc: &AccountRecord, store: &PersistedStore, meta: &ApiCreditVaultMeta, now: DateTime<Utc>) -> (f64, bool) {
    let ctx = resolve_api_perk_context(acc, store, now.with_timezone(&Local).date_naive(), cached_host_iana_tz());
    if ctx.expired_non_renew { return (0.0, true); }
    let fig = effective_credit_figures(Some(meta), ctx.base_allowance, &ctx.cycle, ctx.resets_monthly);
    let hard = meta.exhausted_cycle_key.as_deref() == Some(ctx.cycle.as_str());
    (fig.allowance_usd, hard || (fig.allowance_usd > 0.0 && fig.remaining_usd <= 0.0001))
}

pub fn build_credit_pool(store: &PersistedStore, now: DateTime<Utc>) -> Vec<ApiCreditPoolAccount> {
    credit_pool_where(store, now, |_| true)
}

fn credit_pool_where(store: &PersistedStore, now: DateTime<Utc>, keep: impl Fn(&AccountRecord) -> bool) -> Vec<ApiCreditPoolAccount> {
    let (tz, today) = (cached_host_iana_tz(), now.with_timezone(&Local).date_naive());
    let mut list: Vec<ApiCreditPoolAccount> = store.accounts.iter().filter(|a| a.enabled && keep(a)).filter_map(|acc| {
        let ctx = resolve_api_perk_context(acc, store, today, tz);
        let meta = store.api_credit_vaults.get(&acc.id);
        let has_key = meta.is_some_and(|m| m.has_key);
        let has_admin_key = meta.is_some_and(|m| m.has_admin_key);
        if !ctx.has_perk && !has_key && !has_admin_key { return None; }
        let (request_count, input_tokens, output_tokens, hard_exhausted) = meta.map_or((0, 0, 0, false), |m| {
            let ex = m.exhausted_cycle_key.as_deref() == Some(ctx.cycle.as_str());
            if m.cycle_key.as_deref() == Some(ctx.cycle.as_str()) { (m.request_count, m.input_tokens, m.output_tokens, ex) } else { (0, 0, 0, ex) }
        });
        let figures = if ctx.expired_non_renew {
            EffectiveCreditFigures { allowance_usd: 0.0, spent_usd: 0.0, remaining_usd: 0.0, balance_source: "local_estimate", live_synced_at: meta.and_then(|m| m.live_synced_at), live_sync_error: meta.and_then(|m| m.live_sync_error.clone()) }
        } else {
            effective_credit_figures(meta, ctx.base_allowance, &ctx.cycle, ctx.resets_monthly)
        };
        let over_allowance = figures.allowance_usd > 0.0 && figures.remaining_usd <= 0.0001;
        let exhausted = hard_exhausted || over_allowance || ctx.expired_non_renew;
        let pmeta = provider_meta(acc.provider);
        let (keys_url, balance_url) = if ctx.has_perk {
            (api_keys_url_for_account(acc, store.default_country.as_deref(), tz).to_owned(), api_balance_url_for_account(acc, store.default_country.as_deref(), tz).to_owned())
        } else {
            (pmeta.keys_url.to_owned(), pmeta.balance_url.to_owned())
        };
        Some(ApiCreditPoolAccount {
            is_active_api_credit: store.active_api_accounts.get(&acc.provider).map(String::as_str) == Some(acc.id.as_str()),
            account_id: acc.id.clone(), provider: acc.provider, provider_name: acc.provider.display_name().to_owned(),
            label: acc.label.clone(), email: acc.email.clone(),
            tier_label: acc.plan.clone().or_else(|| acc.billing.plan_name.clone()).unwrap_or_else(|| acc.provider.display_name().to_owned()),
            preferred_browser: acc.preferred_browser.clone(), keys_url, balance_url,
            admin_keys_url: admin_keys_url_for_provider(acc.provider).map(str::to_owned),
            monthly_allowance_usd: figures.allowance_usd, resets_monthly: ctx.resets_monthly,
            next_expiry_iso: ctx.next_expiry_iso, days_until_expiry: ctx.days_until_expiry, claimed: ctx.claimed,
            has_key, key_hint: meta.and_then(|m| m.key_hint.clone()),
            has_admin_key, admin_key_hint: meta.and_then(|m| m.admin_key_hint.clone()),
            verified_at: meta.and_then(|m| m.verified_at), last_error: meta.and_then(|m| m.last_error.clone()),
            cycle_key: ctx.cycle, spent_usd: figures.spent_usd, remaining_usd: figures.remaining_usd,
            balance_source: figures.balance_source.into(), live_synced_at: figures.live_synced_at, live_sync_error: figures.live_sync_error,
            request_count, input_tokens, output_tokens, exhausted, over_allowance,
            verified_models: meta.map(|m| m.verified_models.clone()).unwrap_or_default(), cook_rank: None,
        })
    }).collect();

    list.sort_by(|a, b| {
        let (ar, br) = (a.auto_eligible(), b.auto_eligible());
        br.cmp(&ar)
            .then_with(|| (br && b.is_active_api_credit).cmp(&(ar && a.is_active_api_credit)))
            .then_with(|| b.claimed.cmp(&a.claimed))
            .then_with(|| a.compare_expiry(b))
    });
    let mut rank = 1usize;
    for item in &mut list {
        if item.auto_eligible() { item.cook_rank = Some(rank); rank += 1; }
    }
    list
}

impl ApiCreditPoolAccount {
    fn auto_eligible(&self) -> bool { self.has_key && !self.exhausted && self.monthly_allowance_usd > 0.0 }

    fn compare_expiry(&self, other: &Self) -> std::cmp::Ordering {
        let days = |a: &Self| a.days_until_expiry.filter(|d| *d >= 0).unwrap_or(i64::MAX);
        other.resets_monthly.cmp(&self.resets_monthly)
            .then_with(|| days(self).cmp(&days(other)))
            .then_with(|| other.remaining_usd.total_cmp(&self.remaining_usd))
            .then_with(|| self.account_id.cmp(&other.account_id))
    }

    fn into_candidate(self) -> CreditCandidate {
        CreditCandidate {
            account_id: self.account_id, provider: self.provider, cycle_key: self.cycle_key,
            display_label: format!("{} · {}", self.provider_name, self.tier_label),
            safe_header_label: format!("{}:{}", self.provider.display_name(), self.tier_label)
                .chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(48).collect(),
            verified_models: self.verified_models,
        }
    }
}

pub fn select_candidates(store: &PersistedStore, provider_filter: Option<ProviderKind>, explicit_account_id: Option<&str>, now: DateTime<Utc>) -> Vec<CreditCandidate> {
    let explicit = explicit_account_id.filter(|id| *id != "auto");
    credit_pool_where(store, now, |a| provider_filter.is_none_or(|p| a.provider == p) && explicit.is_none_or(|id| a.id == id)).into_iter()
        .filter(|a| match explicit {
            Some(_) => a.has_key && !a.exhausted && !a.over_allowance,
            None => a.auto_eligible(),
        })
        .map(ApiCreditPoolAccount::into_candidate).collect()
}

pub fn select_candidates_preferred_first(store: &PersistedStore, provider: ProviderKind, preferred_account_id: Option<&str>, now: DateTime<Utc>) -> Vec<CreditCandidate> {
    let preferred = preferred_account_id.filter(|id| *id != "auto");
    let mut eligible: Vec<_> = credit_pool_where(store, now, |a| a.provider == provider).into_iter()
        .filter(|a| a.auto_eligible() || (Some(a.account_id.as_str()) == preferred && a.monthly_allowance_usd == 0.0 && a.has_key && !a.exhausted && !a.over_allowance))
        .collect();
    let first = preferred.filter(|id| eligible.iter().any(|a| a.account_id == *id))
        .or_else(|| store.active_api_accounts.get(&provider).map(String::as_str));
    eligible.sort_by(|a, b| (Some(b.account_id.as_str()) == first).cmp(&(Some(a.account_id.as_str()) == first)).then_with(|| a.compare_expiry(b)));
    eligible.into_iter().map(ApiCreditPoolAccount::into_candidate).collect()
}

pub fn current_cycle_key(account: &AccountRecord, store: &PersistedStore, now: DateTime<Utc>) -> String {
    resolve_api_perk_context(account, store, now.with_timezone(&Local).date_naive(), cached_host_iana_tz()).cycle
}

fn clamp_day(year: i32, month: u32, day: u32) -> NaiveDate {
    (1..=day).rev().find_map(|d| NaiveDate::from_ymd_opt(year, month, d)).unwrap_or(NaiveDate::MIN)
}

fn add_months_anchored(anchor_year: i32, anchor_month: u32, anchor_day: u32, add: i32) -> NaiveDate {
    let total = (anchor_year * 12 + (anchor_month as i32 - 1)) + add;
    clamp_day(total.div_euclid(12), (total.rem_euclid(12) + 1) as u32, anchor_day)
}

fn credit_anchor_day(billing: &BillingInfo, target: NaiveDate) -> u32 {
    billing.renewal_day.filter(|d| (1..=31).contains(d)).map(u32::from).into_iter()
        .chain(billing.stored_renewal_date().map(|d| d.day()))
        .find(|&day| clamp_day(target.year(), target.month(), day) == target)
        .unwrap_or_else(|| target.day())
}

pub(crate) fn monthly_credit_date(billing: &BillingInfo, mut target: NaiveDate, today: NaiveDate, include_today: bool) -> NaiveDate {
    let anchor = credit_anchor_day(billing, target);
    while target > today {
        let previous = add_months_anchored(target.year(), target.month(), anchor, -1);
        if previous < today || (!include_today && previous == today) { break; }
        target = previous;
    }
    target
}

pub fn next_renewal_for_billing(billing: &BillingInfo, today: NaiveDate) -> (Option<String>, Option<i64>) {
    if let Some(ref raw) = billing.next_renewal_date && let Ok(date) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d") {
        let mut target = date;
        if billing.auto_renew && target <= today {
            let anchor_day = billing.renewal_day.filter(|d| (1..=31).contains(d)).map(u32::from).unwrap_or_else(|| date.day());
            let mut offset = 1i32;
            while target <= today && offset < 240 {
                target = add_months_anchored(date.year(), date.month(), anchor_day, offset);
                offset += 1;
            }
        }
        let target = monthly_credit_date(billing, target, today, false);
        return (Some(target.format("%Y-%m-%d").to_string()), Some((target - today).num_days()));
    }
    let Some(day) = billing.renewal_day.filter(|d| (1..=31).contains(d)) else { return (None, None); };
    let this_month = clamp_day(today.year(), today.month(), u32::from(day));
    let next = if this_month > today { this_month } else { add_months_anchored(today.year(), today.month(), u32::from(day), 1) };
    (Some(next.format("%Y-%m-%d").to_string()), Some((next - today).num_days()))
}

pub fn validate_account_key_id(account_id: &str, lang: &str) -> Result<(), String> {
    if account_id.is_empty() || account_id.len() > 160 || account_id.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
        return Err(tr(lang, "Invalid account ID.", "유효하지 않은 계정 식별자입니다.").into());
    }
    Ok(())
}

pub fn validate_raw_key_shape(key: &str, lang: &str) -> Result<(), String> {
    if !(16..=512).contains(&key.len()) { return Err(tr(lang, "The API key must be 16 to 512 characters long.", "API 키 길이가 올바르지 않습니다 (16~512자).").into()); }
    if !key.bytes().all(|b| b.is_ascii_graphic()) { return Err(tr(lang, "Use only ASCII letters, numbers and symbols in the API key, with no spaces or control characters.", "API 키는 공백·비ASCII·제어 문자가 없는 영문/숫자/기호여야 합니다.").into()); }
    Ok(())
}

pub fn validate_key_for_provider(provider: ProviderKind, key: &str, lang: &str) -> Result<(), String> {
    validate_raw_key_shape(key, lang)?;
    if key.starts_with("sk-admin-") || key.starts_with("sk-ant-admin") {
        return Err(tr(lang, "For security, you cannot register an Admin key here. Create and enter a regular project API key.", "보안을 위해 Admin 키는 등록할 수 없습니다. 일반 프로젝트 API 키를 발급해 등록해 주세요.").into());
    }
    if key.starts_with("sk-ant-oat") {
        return Err(tr(lang, "Enter an Anthropic Console API key (sk-ant-api...) instead of a subscription OAuth token (sk-ant-oat...).", "구독 OAuth 토큰(sk-ant-oat...)이 아닌 Anthropic Console API 키(sk-ant-api...)를 입력해 주세요.").into());
    }
    let (bad_prefixes, msg): (&[&str], &str) = match provider {
        ProviderKind::Codex => (&["sk-ant-", "AIza"], tr(lang, "This looks like a Claude or Google API key. Enter an OpenAI key (sk-...).", "다른 서비스(Claude/Google)의 API 키로 보입니다. OpenAI 키(sk-...)를 입력해 주세요.")),
        ProviderKind::Claude => (&["AIza", "sk-proj-"], tr(lang, "This looks like an OpenAI or Google API key. Enter an Anthropic key (sk-ant-...).", "다른 서비스(OpenAI/Google)의 API 키로 보입니다. Anthropic 키(sk-ant-...)를 입력해 주세요.")),
        ProviderKind::Antigravity => (&["sk-ant-", "sk-proj-"], tr(lang, "This looks like an OpenAI or Claude API key. Enter a Google AI Studio key (AIza...).", "다른 서비스(OpenAI/Claude)의 API 키로 보입니다. Google AI Studio 키(AIza...)를 입력해 주세요.")),
    };
    if bad_prefixes.iter().any(|p| key.starts_with(p)) { return Err(msg.into()); }
    Ok(())
}

#[derive(Debug)]
pub enum DiscoveryTarget<'a> { Selected(&'a ApiCreditPoolAccount), Ambiguous, NoTarget }

pub fn pick_discovery_target<'a>(pool: &'a [ApiCreditPoolAccount], total_enabled_for_provider: usize, provider: ProviderKind, candidate_count: usize) -> DiscoveryTarget<'a> {
    if candidate_count == 0 { return DiscoveryTarget::NoTarget; }
    let keyless: Vec<_> = pool.iter().filter(|a| a.provider == provider && !a.has_key && a.monthly_allowance_usd > 0.0).collect();
    if keyless.is_empty() { return DiscoveryTarget::NoTarget; }
    if total_enabled_for_provider != 1 || keyless.len() != 1 || candidate_count != 1 { return DiscoveryTarget::Ambiguous; }
    DiscoveryTarget::Selected(keyless[0])
}

pub fn validate_discovered_key_for_provider(provider: ProviderKind, raw: &str) -> Option<String> {
    let tok = raw.trim();
    if !(20..=512).contains(&tok.len()) || !tok.bytes().all(|b| b.is_ascii_graphic()) { return None; }
    if ["nocap_local_", "nocap_sess_", "sk-admin-", "sk-ant-admin", "sk-ant-oat"].iter().any(|p| tok.starts_with(p)) { return None; }
    let ok = match provider {
        ProviderKind::Codex if tok.starts_with("sk-proj-") => tok.len() >= 30,
        ProviderKind::Codex if tok.starts_with("sk-") => {
            !["sk-ant-", "sk-admin-", "sk-or-", "sk-live-", "sk-test-", "sk-ds-", "sk-hf-", "sk-gsk-"].iter().any(|p| tok.starts_with(p)) && tok.len() >= 36
        }
        ProviderKind::Claude => tok.starts_with("sk-ant-api") && tok.len() >= 30,
        ProviderKind::Antigravity => tok.starts_with("AIza") && tok.len() >= 30,
        _ => false,
    };
    (ok && validate_key_for_provider(provider, tok, "en").is_ok()).then(|| tok.to_owned())
}

fn parse_shell_assignment(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') { return None; }
    let keyword = |kw: &str| trimmed.strip_prefix(kw).filter(|r| r.starts_with(|c: char| c.is_ascii_whitespace())).map(str::trim_start);
    let (raw_name, raw_val) = if let Some(mut rest) = keyword("set") {
        // fish: `set [-gx|-Ux|--export …] NAME VALUE`
        while rest.starts_with('-') { rest = rest.split_once(char::is_whitespace)?.1.trim_start(); }
        rest.split_once(char::is_whitespace)?
    } else {
        let exported = keyword("export");
        if exported.is_none() && trimmed.starts_with("export") { return None; }
        exported.unwrap_or(trimmed).split_once('=')?
    };
    let val_start = raw_val.trim_start();
    let val = if let Some(rest) = val_start.strip_prefix('"') { &rest[..rest.find('"')?] }
        else if let Some(rest) = val_start.strip_prefix('\'') { &rest[..rest.find('\'')?] }
        else { &val_start[..val_start.find(|c: char| c.is_whitespace() || c == '#' || c == ';').unwrap_or(val_start.len())] };
    Some((raw_name.trim(), val))
}

pub fn parse_shell_profile_api_key_line(line: &str) -> Option<(ProviderKind, String)> {
    let (name, val) = parse_shell_assignment(line)?;
    let provider = match name {
        "OPENAI_API_KEY" => ProviderKind::Codex,
        "ANTHROPIC_API_KEY" => ProviderKind::Claude,
        "GEMINI_API_KEY" | "GOOGLE_API_KEY" => ProviderKind::Antigravity,
        _ => return None,
    };
    Some((provider, validate_discovered_key_for_provider(provider, val)?))
}

fn is_third_party_openai_base_url(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty() && reqwest::Url::parse(t).ok().is_some_and(|u| {
        !matches!(u.host_str().map(str::to_ascii_lowercase).as_deref(), Some("api.openai.com" | "127.0.0.1" | "localhost" | "::1"))
    })
}

fn line_sets_third_party_openai_base(line: &str) -> bool {
    parse_shell_assignment(line).is_some_and(|(n, v)| matches!(n, "OPENAI_BASE_URL" | "OPENAI_API_BASE") && is_third_party_openai_base_url(v))
}

pub fn validate_gemini_model_id(raw: &str, lang: &str) -> Result<String, String> {
    let clean = raw.trim().trim_start_matches("models/");
    if clean.is_empty() || clean.len() > 96 || !clean.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return Err(tr(lang, "Invalid Gemini model ID.", "유효하지 않은 Gemini 모델 ID입니다.").into());
    }
    Ok(clean.to_owned())
}

pub fn mask_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() < 14 { return "••••••••".into(); }
    let n = if trimmed.starts_with("sk-proj-") { 8 } else if trimmed.starts_with("sk-ant-") { 7 } else if trimmed.starts_with("AIza") { 6 } else { 4 };
    format!("{}…{}", chars[..n].iter().collect::<String>(), chars[chars.len() - 4..].iter().collect::<String>())
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn build_keychain_add_line(account_id: &str, raw_key: &str) -> Result<String, String> {
    build_keychain_add_line_for_service(KEYCHAIN_SERVICE, account_id, raw_key, "en")
}

pub fn build_keychain_add_line_for_service(service: &str, account_id: &str, raw_key: &str, lang: &str) -> Result<String, String> {
    validate_account_key_id(account_id, lang)?;
    validate_raw_key_shape(raw_key, lang)?;
    let mut hex = String::with_capacity(raw_key.len() * 2);
    for b in raw_key.as_bytes() { use std::fmt::Write; let _ = write!(&mut hex, "{b:02x}"); }
    let line = format!("add-generic-password -U -a \"{account_id}\" -s \"{service}\" -X {hex}\n");
    if line.len() >= 4096 { return Err(tr(lang, "The input exceeds the Keychain size limit.", "Keychain 입력 한도를 초과했습니다.").into()); }
    Ok(line)
}

#[inline]
#[optimize(speed)]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (&x, &y)| d | (x ^ y)) == 0
}

fn proxy_token_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/nocap/proxy_token"))
}

pub fn read_persisted_proxy_token() -> Option<String> {
    let raw = std::fs::read_to_string(proxy_token_path()?).ok()?;
    let t = raw.trim();
    (t.starts_with("nocap_local_") && (40..=128).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then(|| t.to_owned())
}

fn load_or_create_proxy_token() -> String {
    if let Some(existing) = read_persisted_proxy_token() { return existing; }
    let fresh = format!("nocap_local_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    if let Some(path) = proxy_token_path() {
        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&path) {
                let _ = f.write_all(fresh.as_bytes());
            }
        }
        #[cfg(not(unix))]
        { let _ = std::fs::write(&path, &fresh); }
    }
    fresh
}

#[cfg(target_os = "macos")]
async fn write_keychain_line(line: &str, lang: &str) -> Result<(), String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new("/usr/bin/security")
        .arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true)
        .spawn().map_err(|e| format!("{}: {e}", tr(lang, "Failed to start macOS Keychain", "macOS Keychain 실행 실패")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(line.as_bytes()).await.map_err(|e| format!("{}: {e}", tr(lang, "Failed to write to Keychain", "Keychain 쓰기 실패")))?;
    }
    let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await.map_err(|_| tr(lang, "Saving to macOS Keychain timed out", "macOS Keychain 저장 시간 초과").to_owned())?
        .map_err(|e| format!("{}: {e}", tr(lang, "Failed to wait for Keychain to finish", "Keychain 완료 대기 실패")))?;
    if out.status.success() { Ok(()) } else { Err(format!("{} ({})", tr(lang, "Failed to save to macOS Keychain", "macOS Keychain 저장 실패"), out.status)) }
}

#[cfg(target_os = "macos")]
async fn run_security_cmd(args: &[&str], op: &str, lang: &str) -> Result<std::process::Output, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.args(args).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await.map_err(|_| format!("macOS Keychain {op} {}", tr(lang, "timed out", "시간 초과")))?
        .map_err(|e| format!("{}: {e}", tr(lang, "Failed to run Keychain", "Keychain 실행 실패")))
}

#[cfg(target_os = "macos")]
async fn read_keychain_secret_for_service(service: &str, account_id: &str, lang: &str) -> Result<Option<String>, String> {
    let out = run_security_cmd(&["find-generic-password", "-s", service, "-a", account_id, "-w"], tr(lang, "read", "읽기"), lang).await?;
    if out.status.code() == Some(44) { return Ok(None); }
    if !out.status.success() { return Err(format!("{} ({})", tr(lang, "Failed to read from macOS Keychain", "macOS Keychain 읽기 실패"), out.status)); }
    let secret = String::from_utf8(out.stdout).map_err(|_| tr(lang, "Could not decode the Keychain key as UTF-8", "Keychain 키 UTF-8 디코딩 오류").to_owned())?.trim().to_owned();
    Ok((!secret.is_empty()).then_some(secret))
}

#[cfg(target_os = "macos")]
async fn delete_keychain_secret_for_service(service: &str, account_id: &str, lang: &str) -> Result<(), String> {
    let out = run_security_cmd(&["delete-generic-password", "-s", service, "-a", account_id], tr(lang, "delete", "삭제"), lang).await?;
    if out.status.success() || out.status.code() == Some(44) { Ok(()) } else { Err(format!("{} ({})", tr(lang, "Failed to delete from macOS Keychain", "macOS Keychain 삭제 실패"), out.status)) }
}

pub fn scrub_secret(text: &str, secret: &str) -> String {
    if secret.len() >= 8 { text.replace(secret, "[REDACTED]") } else { text.to_owned() }
}

pub fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v["error"]["message"].as_str().or_else(|| v["message"].as_str())
    { return msg.chars().take(240).collect(); }
    body.trim().chars().take(200).collect()
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    header_str(headers, "retry-after").and_then(|s| s.parse::<u64>().ok()).map(|s| s.clamp(5, 600))
}

fn pick_forwarded_response_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    const EXACT: &[&str] = &["retry-after", "request-id", "x-request-id", "x-should-retry", "openai-processing-ms"];
    headers.iter()
        .filter(|(k, _)| { let n = k.as_str(); EXACT.contains(&n) || n.starts_with("x-ratelimit-") || n.starts_with("anthropic-ratelimit-") })
        .map(|(k, v)| (k.clone(), v.clone())).collect()
}

pub fn classify_upstream_error(provider: ProviderKind, status: u16, body: &str, retry_after_secs: Option<u64>) -> UpstreamFailure {
    if status == 402 { return UpstreamFailure::Exhausted; }
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let err_code = v["error"]["code"].as_str().unwrap_or("").to_ascii_lowercase();
    let err_type = v["error"]["type"].as_str().unwrap_or("").to_ascii_lowercase();
    let err_msg = v["error"]["message"].as_str().unwrap_or("").to_ascii_lowercase();
    match (provider, status) {
        (ProviderKind::Codex, 404) if v["error"]["code"] == "model_not_found" => UpstreamFailure::Unsupported,
        (ProviderKind::Codex, 400) if v["error"]["code"] == "unsupported_value" && matches!(v["error"]["param"].as_str(), Some("stream" | "reasoning.summary")) => UpstreamFailure::Unsupported,
        (ProviderKind::Codex, 429) => {
            if matches!(err_code.as_str(), "insufficient_quota" | "billing_hard_limit_reached" | "credit_balance_exhausted")
                || matches!(err_type.as_str(), "insufficient_quota" | "credit_balance_exhausted")
            { UpstreamFailure::Exhausted } else { UpstreamFailure::Cooldown(Duration::from_secs(retry_after_secs.unwrap_or(30))) }
        }
        (ProviderKind::Claude, 400 | 429) => {
            if err_type == "insufficient_credit" || err_code == "credit_balance_exhausted" || err_msg.contains("credit balance is too low") {
                UpstreamFailure::Exhausted
            } else if status == 429 {
                UpstreamFailure::Cooldown(Duration::from_secs(retry_after_secs.unwrap_or(30)))
            } else { UpstreamFailure::Fatal }
        }
        (ProviderKind::Antigravity, 400) => {
            let low = body.to_ascii_lowercase();
            if ["api_key_invalid", "api key not valid", "api_key_expired", "api key expired"].iter().any(|m| low.contains(m)) {
                UpstreamFailure::AuthInvalid
            } else { UpstreamFailure::Fatal }
        }
        (ProviderKind::Antigravity, 429) => {
            let per_day = v["error"]["details"].as_array().into_iter().flatten()
                .flat_map(|d| d["violations"].as_array().into_iter().flatten())
                .any(|q| q["quotaId"].as_str().is_some_and(|id| id.contains("PerDay")));
            UpstreamFailure::Cooldown(Duration::from_secs(retry_after_secs.unwrap_or(if per_day { 600 } else { 60 })))
        }
        (_, 401 | 403) => UpstreamFailure::AuthInvalid,
        (_, 500..=599) => UpstreamFailure::Transient,
        _ => UpstreamFailure::Fatal,
    }
}

pub fn infer_provider_from_model(model: &str) -> Option<ProviderKind> {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("claude") { Some(ProviderKind::Claude) }
    else if m.starts_with("gemini") { Some(ProviderKind::Antigravity) }
    else if ["gpt", "o1", "o3", "o4"].iter().any(|p| m.starts_with(p)) { Some(ProviderKind::Codex) }
    else { None }
}

pub fn default_studio_model(provider: ProviderKind, verified: &[String]) -> String {
    const DENY: &[&str] = &["-pro", "-tts", "-audio", "-image", "-live", "-realtime", "-search", "deep-research"];
    let preferred: &[&str] = match provider {
        ProviderKind::Codex => &["gpt-5.4", "gpt-5.2", "gpt-5", "gpt-4.1", "gpt-4o"],
        ProviderKind::Claude => &[
            "claude-sonnet-5-6", "claude-opus-5-6", "claude-sonnet-4-6", "claude-opus-4-6", "claude-sonnet-4-5", "claude-opus-4-5",
        ],
        ProviderKind::Antigravity => &["gemini-2.5-pro", "gemini-2.5-flash", "gemini-3-pro-preview"],
    };
    let is_denied = |s: &str| { let l = s.to_ascii_lowercase(); DENY.iter().any(|d| l.contains(d)) };
    for p in preferred { if let Some(hit) = verified.iter().find(|v| v.as_str() == *p) { return hit.clone(); } }
    for p in preferred {
        if let Some(hit) = verified.iter().find(|v| v.starts_with(p) && v.as_bytes().get(p.len()) == Some(&b'-') && !is_denied(&v[p.len()..])) {
            return hit.clone();
        }
    }
    verified.iter().find(|v| !is_denied(v)).or_else(|| verified.first()).cloned().unwrap_or_else(|| preferred[0].to_owned())
}

fn extract_curated_models(provider: ProviderKind, body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = match provider {
        ProviderKind::Codex | ProviderKind::Claude => body["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_owned)).collect(),
        ProviderKind::Antigravity => body["models"].as_array().into_iter().flatten()
            .filter(|m| m["supportedGenerationMethods"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some("generateContent"))))
            .filter_map(|m| m["name"].as_str().map(|n| n.trim_start_matches("models/").to_owned())).collect(),
    };
    ids.retain(|id| match provider {
        ProviderKind::Codex => {
            let l = id.to_ascii_lowercase();
            ["gpt-", "o3", "o4", "o1"].iter().any(|p| l.starts_with(p)) && !["audio", "transcribe", "tts", "embedding", "realtime", "codex"].iter().any(|b| l.contains(b))
        }
        ProviderKind::Claude => id.starts_with("claude-"),
        ProviderKind::Antigravity => {
            let l = id.to_ascii_lowercase();
            l.starts_with("gemini-") && !["embedding", "-tts", "-audio", "-live"].iter().any(|b| l.contains(b))
        }
    });
    ids.sort();
    ids.dedup();
    ids.reverse();
    ids.truncate(24);
    ids
}

fn round_micro_usd(v: f64) -> f64 { (v * 1_000_000.0).round() / 1_000_000.0 }

fn estimate_image_cost_usd(body: &Value, quality: &str, size: &str, count: usize) -> f64 {
    let u = &body["usage"];
    if u.is_object() {
        let (t, i, o) = (
            u["input_tokens_details"]["text_tokens"].as_u64().unwrap_or(0) as f64,
            u["input_tokens_details"]["image_tokens"].as_u64().unwrap_or(0) as f64,
            u["output_tokens"].as_u64().unwrap_or(0) as f64,
        );
        if t + i + o > 0.0 { return round_micro_usd((t * 5.0 + i * 10.0 + o * 40.0) / 1_000_000.0); }
    }
    let unit = match quality { "low" => 0.011, "high" => 0.167, _ => 0.042 };
    round_micro_usd(unit * if size == "1024x1024" { 1.0 } else { 1.5 } * count as f64)
}

/// USD per million tokens: input, output, cache read, 5-minute cache write.
type Prices = (f64, f64, f64, f64);

/// First match wins, so a version comes before the family it differs from.
const CLAUDE_PRICES: &[(&[&str], Prices)] = &[
    (&["fable-5-2"], (8.00, 40.0, 0.20, 10.0)), (&["fable-5-1"], (10.0, 50.0, 0.25, 12.5)), (&["fable-5"], (10.0, 50.0, 1.00, 12.5)),
    (&["opus-5-5", "opus-5-6"], (4.00, 20.0, 0.20, 5.00)),
    (&["opus-5", "opus-4-5", "opus-4-6", "opus-4-7", "opus-4-8", "fable"], (5.00, 25.0, 0.50, 6.25)), (&["opus"], (15.0, 75.0, 1.50, 18.75)),
    (&["sonnet-5-5", "sonnet-5-6"], (2.00, 10.0, 0.10, 2.50)), (&["sonnet-5"], (2.00, 10.0, 0.20, 2.50)),
    (&["haiku-5"], (0.10, 0.50, 0.01, 0.125)), (&["haiku"], (1.00, 5.00, 0.10, 1.25)),
];
/// Haiku 5 once the prompt, cached parts included, is over [`HAIKU_5_LONG_PROMPT`] tokens.
const HAIKU_5_LONG_PRICES: Prices = (0.50, 2.50, 0.05, 0.625);
const HAIKU_5_LONG_PROMPT: u64 = 100_000;

fn model_prices(provider: ProviderKind, model: &str, usage: ApiUsage) -> Prices {
    let m = model.to_ascii_lowercase();
    let cached_tenth = |input: f64, output: f64| (input, output, input * 0.1, input * 1.25);
    match provider {
        ProviderKind::Codex => if m.contains("embedding") { cached_tenth(if m.contains("large") { 0.13 } else { 0.02 }, 0.0) }
            else if m.contains("astra") { (8.00, 40.0, 0.40, 10.0) } else if m.contains("sol") { (2.00, 10.0, 0.10, 2.50) }
            else if m.contains("mini") || m.contains("nano") { cached_tenth(0.40, 1.60) }
            else if m.contains("-pro") { cached_tenth(15.0, 60.0) } else { cached_tenth(2.50, 10.0) },
        ProviderKind::Claude => {
            let prompt = usage.input_tokens.saturating_add(usage.cache_read_tokens).saturating_add(usage.cache_write_tokens);
            if m.contains("haiku-5") && prompt > HAIKU_5_LONG_PROMPT { return HAIKU_5_LONG_PRICES; }
            CLAUDE_PRICES.iter().find(|(names, _)| names.iter().any(|n| m.contains(n))).map_or((3.00, 15.0, 0.30, 3.75), |(_, prices)| *prices)
        }
        ProviderKind::Antigravity => if m.contains("embedding") { cached_tenth(0.15, 0.0) }
            else if m.contains("neon") { (3.00, 15.0, 0.15, 3.00) }
            else if m.contains("hydrogen") { (1.50, 7.50, 0.075, 1.875) }
            else if m.contains("flash") { cached_tenth(0.30, 2.50) } else { cached_tenth(1.25, 10.0) },
    }
}

pub fn estimate_cost_usd_usage(provider: ProviderKind, model: &str, usage: ApiUsage) -> f64 {
    let (input, output, cache_read, cache_write) = model_prices(provider, model, usage);
    let (uncached, written) = match provider {
        ProviderKind::Claude => (usage.input_tokens, usage.cache_write_tokens),
        // Their input count includes what was read from the cache, and writing to it is not reported.
        ProviderKind::Codex | ProviderKind::Antigravity => (usage.input_tokens.saturating_sub(usage.cache_read_tokens), 0),
    };
    round_micro_usd((uncached as f64 * input + usage.output_tokens as f64 * output
        + usage.cache_read_tokens as f64 * cache_read + written as f64 * cache_write) / 1_000_000.0)
}

#[optimize(speed)]
pub fn extract_json_usage(v: &Value) -> ApiUsage {
    let u = &v["usage"];
    if u.is_object() {
        return ApiUsage {
            input_tokens: u["input_tokens"].as_u64().or_else(|| u["prompt_tokens"].as_u64()).unwrap_or(0),
            output_tokens: u["output_tokens"].as_u64().or_else(|| u["completion_tokens"].as_u64()).unwrap_or(0),
            cache_read_tokens: u["cache_read_input_tokens"].as_u64()
                .or_else(|| u["input_tokens_details"]["cached_tokens"].as_u64())
                .or_else(|| u["prompt_tokens_details"]["cached_tokens"].as_u64()).unwrap_or(0),
            cache_write_tokens: u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        };
    }
    let um = &v["usageMetadata"];
    if um.is_object() {
        return ApiUsage {
            input_tokens: um["promptTokenCount"].as_u64().unwrap_or(0),
            output_tokens: um["candidatesTokenCount"].as_u64().unwrap_or(0).saturating_add(um["thoughtsTokenCount"].as_u64().unwrap_or(0)),
            cache_read_tokens: um["cachedContentTokenCount"].as_u64().unwrap_or(0),
            cache_write_tokens: 0,
        };
    }
    ApiUsage::default()
}

#[optimize(speed)]
fn scan_sse_usage_struct(chunk: &str, image_usage: &mut Option<Value>) -> ApiUsage {
    let mut acc = ApiUsage::default();
    for line in chunk.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
        if data.is_empty() || data == "[DONE]" || !(data.contains("token") || data.contains("Token")) { continue; }
        if let Ok(v) = serde_json::from_str::<Value>(data) {
            acc.merge_max(extract_json_usage(&v));
            for part in [&v, &v["response"], &v["message"]] {
                if part["usage"]["input_tokens_details"].is_object() {
                    *image_usage = Some(json!({"usage": part["usage"]}));
                }
            }
            if v["response"]["usage"].is_object() { acc.merge_max(extract_json_usage(&v["response"])); }
            if v["message"]["usage"].is_object() { acc.merge_max(extract_json_usage(&v["message"])); }
        }
    }
    acc
}

fn extract_openai_message_text(content: &Value) -> String {
    if let Some(s) = content.as_str() { return s.to_owned(); }
    content.as_array().map(|a| a.iter().filter_map(|i| i["text"].as_str().or_else(|| i.as_str())).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

fn openai_chat_to_anthropic_messages(v: &Value, streaming: bool) -> Result<Value, &'static str> {
    for field in ["tools", "tool_choice", "functions", "function_call"] { if v.get(field).is_some() { return Err(field); } }
    let (mut system_parts, mut msgs) = (Vec::new(), Vec::new());
    for m in v["messages"].as_array().into_iter().flatten() {
        for field in ["tool_calls", "function_call"] { if m.get(field).is_some() { return Err(field); } }
        if m["content"].as_array().is_some_and(|ps| ps.iter().any(|p| p["type"] == "image_url" || p.get("image_url").is_some())) { return Err("image_url"); }
        let role = m["role"].as_str().unwrap_or("user");
        if matches!(role, "tool" | "function") { return Err("messages.role"); }
        let content = extract_openai_message_text(&m["content"]);
        if content.is_empty() { continue; }
        if matches!(role, "system" | "developer") { system_parts.push(content); }
        else { msgs.push(json!({"role": if role == "assistant" { "assistant" } else { "user" }, "content": content})); }
    }
    let mut out = json!({
        "model": v["model"].as_str().unwrap_or("claude-sonnet-4-6"),
        "max_tokens": v["max_tokens"].as_u64().or_else(|| v["max_completion_tokens"].as_u64()).unwrap_or(4096),
        "messages": msgs, "stream": streaming,
    });
    if !system_parts.is_empty() { out["system"] = json!(system_parts.join("\n\n")); }
    if let Some(temp) = v["temperature"].as_f64() { out["temperature"] = json!(temp); }
    if let Some(stop) = v["stop"].as_str() { out["stop_sequences"] = json!([stop]); }
    else if let Some(stops) = v["stop"].as_array() {
        let seqs: Vec<&str> = stops.iter().filter_map(Value::as_str).collect();
        if !seqs.is_empty() { out["stop_sequences"] = json!(seqs); }
    }
    Ok(out)
}

fn map_anthropic_stop_reason(reason: Option<&str>) -> &'static str {
    match reason { Some("max_tokens") => "length", Some("tool_use") => "tool_calls", _ => "stop" }
}

fn anthropic_messages_to_openai_chat(v: &Value, requested_model: &str) -> Value {
    let text: String = v["content"].as_array().into_iter().flatten()
        .filter(|b| b["type"].as_str() == Some("text")).filter_map(|b| b["text"].as_str()).collect();
    let (inp, outp) = (v["usage"]["input_tokens"].as_u64().unwrap_or(0), v["usage"]["output_tokens"].as_u64().unwrap_or(0));
    json!({
        "id": v["id"].as_str().unwrap_or("chatcmpl-nocap"), "object": "chat.completion", "created": Utc::now().timestamp(),
        "model": v["model"].as_str().unwrap_or(requested_model),
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": map_anthropic_stop_reason(v["stop_reason"].as_str())}],
        "usage": {"prompt_tokens": inp, "completion_tokens": outp, "total_tokens": inp.saturating_add(outp)}
    })
}

fn dedup_citations(items: Vec<StudioCitation>) -> Vec<StudioCitation> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|c| seen.insert(c.url.clone())).take(12).collect()
}

pub fn build_openai_models_list(store: &PersistedStore) -> Value {
    let now = Utc::now();
    let (mut seen, mut data) = (HashSet::new(), Vec::new());
    for acc in build_credit_pool(store, now).into_iter().filter(|a| a.auto_eligible()) {
        let models = if acc.verified_models.is_empty() { vec![default_studio_model(acc.provider, &[])] } else { acc.verified_models };
        for id in models {
            if seen.insert(id.clone()) {
                data.push(json!({"id": id, "object": "model", "created": now.timestamp(), "owned_by": acc.provider.display_name()}));
            }
        }
    }
    json!({"object": "list", "data": data})
}

pub fn validate_admin_key_for_provider<'a>(provider: ProviderKind, raw_key: &'a str, lang: &str) -> Result<&'a str, String> {
    let trimmed = raw_key.trim();
    validate_raw_key_shape(trimmed, lang)?;
    match provider {
        ProviderKind::Codex if trimmed.starts_with("sk-admin-") => Ok(trimmed),
        ProviderKind::Codex => Err(tr(lang, "OpenAI cost lookups require an organization Admin key (sk-admin-...). Create one at platform.openai.com/settings/organization/admin-keys.", "OpenAI 공식 비용 조회에는 일반 키(sk-proj-)가 아닌 조직 Admin Key(sk-admin-...)가 필요합니다. platform.openai.com/settings/organization/admin-keys에서 발급해 주세요.").into()),
        ProviderKind::Claude if trimmed.starts_with("sk-ant-admin") => Ok(trimmed),
        ProviderKind::Claude => Err(tr(lang, "Anthropic cost lookups require an Admin key (sk-ant-admin...). Create one at platform.claude.com/settings/admin-keys.", "Anthropic 공식 비용 조회에는 일반 키(sk-ant-api03-)가 아닌 Admin Key(sk-ant-admin...)가 필요합니다. platform.claude.com/settings/admin-keys에서 발급해 주세요.").into()),
        ProviderKind::Antigravity => Err(tr(lang, "Google AI Studio does not support cost lookups with an Admin API key. Sync your balance from the web console.", "Google AI Studio는 Admin API Key 비용 조회를 지원하지 않습니다. '웹 콘솔 잔액 동기화'를 사용해 주세요.").into()),
    }
}

pub(crate) fn active_cycle_bounds(acc: &AccountRecord, store: &PersistedStore, now: DateTime<Utc>) -> (String, DateTime<Utc>, DateTime<Utc>) {
    let today = now.with_timezone(&Local).date_naive();
    let ctx = resolve_api_perk_context(acc, store, today, cached_host_iana_tz());
    let first = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    let start_date = if ctx.resets_monthly {
        ctx.next_expiry_iso.as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .map(|d| add_months_anchored(d.year(), d.month(), credit_anchor_day(&acc.billing, d), -1))
            .filter(|d| *d <= today).unwrap_or(first)
    } else { first };
    let start_utc = start_date.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc()).unwrap_or(now - chrono::Duration::days(30));
    (ctx.cycle, start_utc.min(now), now + chrono::Duration::days(1))
}

fn apply_admin_spend_to_meta(meta: &mut ApiCreditVaultMeta, live_spent_usd: f64, cycle: &str, now: DateTime<Utc>) {
    meta.last_admin_read = Some(now);
    let rounded = round_usd_cents(live_spent_usd);
    let keep_web = meta.live_cycle_key.as_deref() == Some(cycle) && meta.live_balance_source.as_deref() == Some("web_console")
        && meta.live_remaining_usd.is_some() && meta.live_synced_at.is_some_and(|t| (now - t).num_hours() < 6);
    meta.live_sync_error = None;
    if keep_web {
        meta.live_first_admin_spent_usd.get_or_insert(rounded);
        meta.live_latest_admin_spent_usd = Some(rounded);
    } else {
        meta.live_first_admin_spent_usd = None;
        meta.live_latest_admin_spent_usd = None;
        meta.live_synced_at = Some(now);
        meta.live_cycle_key = Some(cycle.to_owned());
        meta.live_baseline_local_spent_usd = meta.spent_usd;
        meta.live_spent_usd = Some(rounded);
        meta.live_remaining_usd = None;
        meta.live_balance_source = Some("admin_api".into());
    }
}

fn parse_json_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => {
            let t = s.trim();
            (if t.contains(',') { t.replace(',', "").parse::<f64>() } else { t.parse::<f64>() }).ok().filter(|v| v.is_finite())
        }
        _ => None,
    }
}

fn extract_next_page(val: &Value) -> Option<String> {
    val.get("has_more").and_then(Value::as_bool).filter(|&m| m)
        .and_then(|_| val.get("next_page").and_then(Value::as_str))
        .map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

pub fn parse_openai_costs_response(val: &Value) -> (f64, Option<String>) {
    let mut sum = 0.0f64;
    for bucket in val.get("data").and_then(Value::as_array).into_iter().flatten() {
        for r in bucket.get("results").and_then(Value::as_array).into_iter().flatten() {
            if r.pointer("/amount/currency").and_then(Value::as_str).unwrap_or("usd").eq_ignore_ascii_case("usd")
                && let Some(v) = r.pointer("/amount/value").and_then(parse_json_f64).filter(|v| *v >= 0.0)
            { sum += v; }
        }
    }
    (sum, extract_next_page(val))
}

pub fn parse_anthropic_costs_response(val: &Value) -> (f64, Option<String>) {
    let mut cents = 0.0f64;
    let amount = |v: &Value| v.get("amount").or_else(|| v.pointer("/cost/amount")).and_then(parse_json_f64).filter(|c| *c >= 0.0);
    for bucket in val.get("data").and_then(Value::as_array).into_iter().flatten() {
        if let Some(results) = bucket.get("results").and_then(Value::as_array) {
            for r in results {
                let cur = r.get("currency").or_else(|| r.pointer("/cost/currency")).and_then(Value::as_str).unwrap_or("USD");
                if cur.eq_ignore_ascii_case("usd") && let Some(c) = amount(r) { cents += c; }
            }
        } else if let Some(c) = amount(bucket) { cents += c; }
    }
    (cents / 100.0, extract_next_page(val))
}

#[allow(clippy::too_many_arguments)]
async fn fetch_paginated_costs(
    http: &reqwest::Client, provider: ProviderKind, label: &str, url: &str, admin_key: &str,
    base_params: &[(&str, String)], beta_header: Option<&str>, parse: fn(&Value) -> (f64, Option<String>),
) -> Result<f64, (u16, String)> {
    let (mut total, mut page) = (0.0f64, None::<String>);
    for _ in 0..10 {
        let mut params = base_params.to_vec();
        if let Some(ref p) = page { params.push(("page", p.clone())); }
        let mut req = apply_provider_auth(http.get(url), provider, admin_key, ANTHROPIC_VERSION).query(&params).timeout(Duration::from_secs(15));
        if let Some(beta) = beta_header { req = req.header("anthropic-beta", beta); }
        let resp = req.send().await.map_err(|e| (0, scrub_secret(&format!("{label} Costs API: {e}"), admin_key)))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err((status.as_u16(), format!("{label} Costs API (HTTP {}): {}", status.as_u16(), scrub_secret(&extract_error_message(&body), admin_key))));
        }
        let val: Value = serde_json::from_str(&body).map_err(|e| (0, format!("{label} Costs API (JSON): {e}")))?;
        let (page_sum, next) = parse(&val);
        total += page_sum;
        match next { Some(n) => page = Some(n), None => break }
    }
    Ok(round_usd_cents(total))
}

async fn fetch_openai_admin_costs(http: &reqwest::Client, admin_key: &str, start_utc: DateTime<Utc>, end_utc: DateTime<Utc>) -> Result<f64, String> {
    let params = [("start_time", start_utc.timestamp().to_string()), ("end_time", end_utc.timestamp().to_string()), ("bucket_width", "1d".into()), ("limit", "31".into())];
    fetch_paginated_costs(http, ProviderKind::Codex, "OpenAI", &format!("{OPENAI_API_BASE}/v1/organization/costs"), admin_key, &params, None, parse_openai_costs_response)
        .await.map_err(|(_, msg)| msg)
}

async fn fetch_anthropic_admin_costs(http: &reqwest::Client, admin_key: &str, start_utc: DateTime<Utc>, end_utc: DateTime<Utc>) -> Result<f64, String> {
    let params = [
        ("starting_at", start_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        ("ending_at", end_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        ("bucket_width", "1d".into()), ("limit", "31".into()),
    ];
    match fetch_paginated_costs(http, ProviderKind::Claude, "Anthropic", &format!("{ANTHROPIC_API_BASE}/v1/organizations/cost_report"), admin_key, &params, None, parse_anthropic_costs_response).await {
        Ok(total) => Ok(total),
        Err((404 | 410, _)) => fetch_paginated_costs(http, ProviderKind::Claude, "Anthropic", &format!("{ANTHROPIC_API_BASE}/v1/organizations/analytics/cost"), admin_key, &params, Some("analytics-usage-cost-2026-08-24"), parse_anthropic_costs_response).await.map_err(|(_, msg)| msg),
        Err((_, msg)) => Err(msg),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebCreditBalanceMatch { pub remaining_usd: f64, pub total_usd: Option<f64>, pub spent_usd: Option<f64> }

#[derive(Debug, Clone, PartialEq)]
pub enum WebCreditBalanceOutcome {
    Matched(WebCreditBalanceMatch),
    EmailMismatch { expected_email: String, detected_email: String },
    NotFound,
}

fn round_usd_cents(v: f64) -> f64 { (v.max(0.0) * 100.0).round() / 100.0 }
fn round_signed_cents(v: f64) -> f64 { (v * 100.0).round() / 100.0 }
fn is_plausible_balance_usd(v: f64) -> bool { v.is_finite() && (0.0..=100_000.0).contains(&v) }
fn is_plausible_signed_balance_usd(v: f64) -> bool { v.is_finite() && (-100_000.0..=100_000.0).contains(&v) }
fn starts_with_ci(haystack: &str, prefix: &str) -> bool { haystack.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix)) }

fn currency_to_usd_rate(cur: &str) -> Option<f64> {
    match cur.trim().to_ascii_uppercase().as_str() {
        "" | "USD" | "$" | "US$" => Some(1.0),
        "EUR" | "€" => Some(1.08),
        "GBP" | "£" => Some(1.27),
        "JPY" | "¥" | "￥" => Some(1.0 / 150.0),
        "KRW" | "₩" => Some(1.0 / KRW_PER_USD_ESTIMATE),
        _ => None,
    }
}

/// Parses US (`1,234.56`, `145,000`) and European (`12,34`, `1.234,56`) formatted numbers.
fn parse_locale_number(slice: &str) -> Option<f64> {
    let s = slice.trim_end_matches(['.', ',']);
    if s.is_empty() { return None; }
    let normalized = match (s.rfind(','), s.rfind('.')) {
        (Some(c), Some(d)) if c > d => s.replace('.', "").replace(',', "."),
        (Some(_), Some(_)) => s.replace(',', ""),
        (Some(c), None) if s.matches(',').count() == 1 && (1..=2).contains(&(s.len() - c - 1)) => s.replace(',', "."),
        (Some(_), None) => s.replace(',', ""),
        (None, Some(_)) if s.matches('.').count() > 1 => s.replace('.', ""),
        _ => return s.parse::<f64>().ok().filter(|v| v.is_finite()),
    };
    normalized.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn match_currency_token(s: &str, allow_krw: bool, is_prefix: bool) -> Option<(f64, usize, bool)> {
    for &(sym, rate, krw) in &[("US$", 1.0, false), ("$", 1.0, false), ("€", 1.08, false), ("£", 1.27, false), ("¥", 1.0 / 150.0, false), ("￥", 1.0 / 150.0, false), ("₩", 1.0 / KRW_PER_USD_ESTIMATE, true)] {
        if (!krw || allow_krw) && s.starts_with(sym) { return Some((rate, sym.len(), false)); }
    }
    if s.len() >= 3 && s.is_char_boundary(3) {
        let tail = &s[3..];
        let ok = if is_prefix { tail.starts_with(|c: char| c.is_ascii_whitespace() || c.is_ascii_digit() || matches!(c, '$' | '€' | '£' | '¥' | '￥' | '₩' | '-' | '−')) }
            else { tail.is_empty() || !tail.starts_with(|c: char| c.is_ascii_alphabetic()) };
        if ok {
            let code = &s[..3];
            if let Some(rate) = currency_to_usd_rate(code) && (allow_krw || !code.eq_ignore_ascii_case("KRW")) {
                return Some((rate, 3, true));
            }
        }
    }
    None
}

fn scan_number_end(bytes: &[u8], start: usize) -> Option<usize> {
    let (mut j, mut saw_digit) = (start, false);
    while j < bytes.len() {
        match bytes[j] {
            b'0'..=b'9' => { saw_digit = true; j += 1; }
            b',' if saw_digit && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) => j += 1,
            b'.' if bytes.get(j + 1).is_some_and(u8::is_ascii_digit) => j += 1,
            _ => break,
        }
    }
    saw_digit.then_some(j)
}

fn extract_currency_usd(segment: &str, allow_krw: bool) -> Option<f64> {
    const RATE_UNITS: &[&str] = &["/mo", "/month", "/yr", "/year", "/seat", "/1m", "/m ", "per ", "tokens"];
    let is_rate = |tail: &str| { let t = tail.trim_start(); RATE_UNITS.iter().any(|u| starts_with_ci(t, u)) || t.starts_with("/월") };
    let sign_before = |pos: usize| {
        segment[..pos].chars().next_back().filter(|c| matches!(c, '-' | '−')).is_some_and(|c| {
            !segment[..pos - c.len_utf8()].chars().next_back().is_some_and(char::is_alphanumeric)
        })
    };
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &segment[i..];
        let prev = segment[..i].chars().next_back();
        if let Some((rate, tok_len, is_iso)) = match_currency_token(rest, allow_krw, true)
            && !(is_iso && prev.is_some_and(|c| c.is_ascii_alphabetic()))
        {
            let mut neg = sign_before(i);
            let mut j = i + tok_len;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() { j += 1; }
            if is_iso && let Some(c) = segment[j..].chars().next().filter(|c| matches!(c, '$' | '€' | '£' | '¥' | '￥' | '₩')) {
                j += c.len_utf8();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() { j += 1; }
            }
            if let Some(c) = segment[j..].chars().next().filter(|c| matches!(c, '-' | '−')) { neg = true; j += c.len_utf8(); }
            if let Some(end) = scan_number_end(bytes, j) && !is_rate(&segment[end..])
                && let Some(raw) = parse_locale_number(&segment[j..end])
            {
                let usd = if neg { -raw * rate } else { raw * rate };
                if is_plausible_signed_balance_usd(usd) { return Some(round_signed_cents(usd)); }
            }
        }
        i += rest.chars().next()?.len_utf8();
    }
    // Trailing-symbol fallback for European formats like `12,34 €` or `-12,34 EUR`.
    i = 0;
    while i < bytes.len() {
        let rest = &segment[i..];
        if bytes[i].is_ascii_digit() && !segment[..i].chars().next_back().is_some_and(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
            && let Some(end) = scan_number_end(bytes, i)
        {
            let mut k = end;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() { k += 1; }
            if let Some((rate, tok_len, _)) = match_currency_token(&segment[k..], allow_krw, false)
                && !is_rate(&segment[k + tok_len..]) && let Some(raw) = parse_locale_number(&segment[i..end])
            {
                let usd = if sign_before(i) { -raw * rate } else { raw * rate };
                if is_plausible_signed_balance_usd(usd) { return Some(round_signed_cents(usd)); }
            }
            i = end;
            continue;
        }
        i += rest.chars().next()?.len_utf8();
    }
    None
}

fn extract_labeled_usd(lines: &[(&str, String)], labels: &[&str], allow_krw: bool) -> Option<f64> {
    for (idx, (line, low)) in lines.iter().enumerate() {
        for label in labels {
            if let Some(pos) = low.find(label) {
                if let Some(v) = extract_currency_usd(&line[pos + label.len()..], allow_krw) { return Some(v); }
                for offset in 1..=2 {
                    if let Some((next, _)) = lines.get(idx + offset) && next.len() <= 80
                        && let Some(v) = extract_currency_usd(next, allow_krw)
                    { return Some(v); }
                }
            }
        }
    }
    None
}

fn parse_money_usd(v: &Value, default_rate: f64) -> Option<f64> {
    if let Some(obj) = v.as_object() && (obj.contains_key("units") || obj.contains_key("nanos")) {
        let units = obj.get("units").and_then(parse_json_f64).unwrap_or(0.0);
        let nanos = obj.get("nanos").and_then(parse_json_f64).unwrap_or(0.0);
        let rate = obj.get("currencyCode").or_else(|| obj.get("currency_code")).or_else(|| obj.get("currency"))
            .and_then(Value::as_str).map_or(default_rate, |c| currency_to_usd_rate(c).unwrap_or(default_rate));
        return Some((units + nanos / 1e9) * rate);
    }
    parse_json_f64(v).map(|raw| raw * default_rate)
}

fn parse_structured_credit_json(provider: ProviderKind, payload: &Value, now_ts: i64) -> Option<WebCreditBalanceMatch> {
    match provider {
        ProviderKind::Codex => {
            if let Some(avail) = payload.get("total_available").and_then(parse_json_f64).filter(|v| is_plausible_signed_balance_usd(*v)) {
                return Some(WebCreditBalanceMatch {
                    remaining_usd: round_usd_cents(avail),
                    total_usd: payload.get("total_granted").and_then(parse_json_f64).filter(|v| is_plausible_balance_usd(*v) && *v > 0.0).map(round_usd_cents),
                    spent_usd: payload.get("total_used").and_then(parse_json_f64).filter(|v| is_plausible_balance_usd(*v)).map(round_usd_cents),
                });
            }
            let grants = payload.pointer("/grants/data").or_else(|| payload.get("data")).and_then(Value::as_array)?;
            let (mut total, mut used, mut matched) = (0.0, 0.0, false);
            for g in grants {
                if g.get("expires_at").and_then(Value::as_i64).is_some_and(|exp| exp > 0 && exp <= now_ts) { continue; }
                if let Some(ga) = g.get("grant_amount").and_then(parse_json_f64) {
                    total += ga.max(0.0);
                    used += g.get("used_amount").and_then(parse_json_f64).unwrap_or(0.0).max(0.0);
                    matched = true;
                }
            }
            (matched && is_plausible_balance_usd(total)).then(|| WebCreditBalanceMatch {
                remaining_usd: round_usd_cents((total - used).max(0.0)),
                total_usd: Some(round_usd_cents(total)),
                spent_usd: Some(round_usd_cents(used)),
            })
        }
        ProviderKind::Claude => {
            let rate = payload.get("currency").or_else(|| payload.pointer("/credit_balance/currency"))
                .and_then(Value::as_str).and_then(currency_to_usd_rate).unwrap_or(1.0);
            let cents_usd = ["amount", "amount_cents", "remaining_cents", "balance_cents"].iter()
                .find_map(|k| payload.get(*k)).or_else(|| payload.pointer("/credit_balance/amount"))
                .and_then(parse_json_f64).map(|c| (c / 100.0) * rate);
            let usd = cents_usd
                .or_else(|| payload.get("remaining_usd").or_else(|| payload.get("credit_balance_usd")).and_then(parse_json_f64))
                .filter(|v| is_plausible_signed_balance_usd(*v))?;
            Some(WebCreditBalanceMatch { remaining_usd: round_usd_cents(usd), total_usd: None, spent_usd: None })
        }
        ProviderKind::Antigravity => {
            let rate = payload.get("currencyCode").or_else(|| payload.get("currency_code")).or_else(|| payload.get("currency"))
                .and_then(Value::as_str).and_then(currency_to_usd_rate).unwrap_or(1.0);
            let pick = |obj: &Value, keys: &[&str]| keys.iter().find_map(|k| obj.get(*k)).and_then(|v| parse_money_usd(v, rate));
            if let Some(rem) = pick(payload, &["remaining_usd", "remainingUsd", "remaining_balance", "remainingBalance", "remaining_credits", "remainingCredits", "remaining_amount", "remainingAmount", "credit_balance", "creditBalance", "available_credits", "availableCredits", "promotional_credits", "promotionalCredits", "balance"]).filter(|v| is_plausible_signed_balance_usd(*v)) {
                let tot = pick(payload, &["total_usd", "totalUsd", "total_credits", "totalCredits", "original_value", "originalValue", "original_amount", "originalAmount", "granted_amount", "grantedAmount"]).filter(|v| is_plausible_balance_usd(*v) && *v > 0.0);
                let sp = pick(payload, &["spent_usd", "spentUsd", "used_amount", "usedAmount", "current_cost", "currentCost", "total_cost", "totalCost"]).filter(|v| is_plausible_balance_usd(*v));
                return Some(WebCreditBalanceMatch {
                    remaining_usd: round_usd_cents(rem),
                    total_usd: tot.map(round_usd_cents),
                    spent_usd: sp.map(round_usd_cents).or_else(|| tot.map(|t| round_usd_cents((t - rem).max(0.0)))),
                });
            }
            let items = ["promotionalCredits", "promotional_credits", "credits", "grants"].iter()
                .find_map(|k| payload.get(*k)).and_then(Value::as_array)?;
            let (mut rem, mut tot, mut matched) = (0.0, 0.0, false);
            for item in items {
                let expired = item.get("expires_at").and_then(Value::as_i64).is_some_and(|e| e > 0 && e <= now_ts)
                    || item.get("expirationTime").or_else(|| item.get("expiresAt")).and_then(Value::as_str)
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|dt| dt.timestamp() <= now_ts);
                if expired { continue; }
                let item_rem = pick(item, &["remainingAmount", "remaining_amount", "remaining", "remainingBalance", "remaining_usd"]);
                let item_tot = pick(item, &["originalAmount", "original_amount", "originalValue", "totalAmount", "amount", "grantedAmount"]);
                if let Some(r) = item_rem.filter(|v| is_plausible_signed_balance_usd(*v)) {
                    rem += r;
                    tot += item_tot.filter(|v| is_plausible_balance_usd(*v) && *v > 0.0).unwrap_or(r.max(0.0));
                    matched = true;
                }
            }
            (matched && is_plausible_signed_balance_usd(rem)).then(|| WebCreditBalanceMatch {
                remaining_usd: round_usd_cents(rem),
                total_usd: (tot > 0.0 && is_plausible_balance_usd(tot)).then(|| round_usd_cents(tot)),
                spent_usd: (tot > 0.0 && is_plausible_balance_usd(tot)).then(|| round_usd_cents((tot - rem).max(0.0))),
            })
        }
    }
}

pub fn parse_web_credit_balance(
    provider: ProviderKind, expected_email: Option<&str>, detected_email: Option<&str>,
    json_payload: Option<&Value>, body_text: Option<&str>, monthly_allowance: f64,
) -> WebCreditBalanceOutcome {
    fn norm(s: Option<&str>) -> Option<&str> { s.map(str::trim).filter(|v| !v.is_empty()) }
    if let (Some(expected), Some(detected)) = (norm(expected_email), norm(detected_email)) && !expected.eq_ignore_ascii_case(detected) {
        return WebCreditBalanceOutcome::EmailMismatch { expected_email: expected.to_owned(), detected_email: detected.to_owned() };
    }
    if let Some(mut m) = json_payload.and_then(|v| parse_structured_credit_json(provider, v, Utc::now().timestamp())) {
        if m.total_usd.is_none() && monthly_allowance > 0.0 { m.total_usd = Some(round_usd_cents(monthly_allowance.max(m.remaining_usd))); }
        if m.spent_usd.is_none() && let Some(total) = m.total_usd { m.spent_usd = Some(round_usd_cents((total - m.remaining_usd).max(0.0))); }
        return WebCreditBalanceOutcome::Matched(m);
    }
    let Some(text) = norm(body_text) else { return WebCreditBalanceOutcome::NotFound };
    let lines: Vec<(&str, String)> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| (l, l.to_ascii_lowercase())).collect();
    let (rem_labels, spent_labels, total_labels, allow_krw): (&[&str], &[&str], &[&str], bool) = match provider {
        ProviderKind::Codex => (
            &["credit balance", "available credit", "available credits", "remaining balance", "remaining credit", "remaining credits", "크레딧 잔액", "남은 크레딧"],
            &["total used", "current spend", "month-to-date", "spent this month", "이번 달 사용", "사용 금액"],
            &["total granted", "granted", "credit grant", "총 지급"], false,
        ),
        ProviderKind::Claude => (
            &["credit balance", "remaining balance", "remaining credit", "remaining credits", "available credits", "promotional credits", "promo credits", "크레딧 잔액", "남은 크레딧"],
            &["current spend", "month-to-date", "mtd spend", "total spend", "이번 달 사용", "사용 금액"],
            &["total granted", "monthly credit", "지급 크레딧"], false,
        ),
        ProviderKind::Antigravity => (
            &["promotional credits", "remaining credits", "remaining credit", "credits remaining", "credit balance", "available credits", "프로모션 크레딧", "남은 크레딧", "크레딧 잔액", "잔여 크레딧"],
            &["total cost", "current cost", "month-to-date", "현재 비용"],
            &["total credits", "original value", "원래 금액"], true,
        ),
    };
    let (mut rem, mut spent, mut total) = (
        extract_labeled_usd(&lines, rem_labels, allow_krw),
        extract_labeled_usd(&lines, spent_labels, allow_krw),
        extract_labeled_usd(&lines, total_labels, allow_krw),
    );
    if provider == ProviderKind::Codex && rem.is_none() {
        for (line, low) in &lines {
            if (low.contains("active") || low.contains("available") || low.contains("granted"))
                && let Some((lhs, rhs)) = line.split_once('/')
                && let (Some(u), Some(g)) = (extract_currency_usd(lhs, false), extract_currency_usd(rhs, false))
                && g > 0.0 && u >= 0.0 && u <= g * 1.05
            { (spent, total, rem) = (Some(u), Some(g), Some(round_usd_cents((g - u).max(0.0)))); break; }
        }
    }
    if let Some(r) = rem {
        let clamped_rem = round_usd_cents(r);
        let tot = total.filter(|v| *v > 0.0).map(round_usd_cents).or_else(|| (monthly_allowance > 0.0).then_some(round_usd_cents(monthly_allowance.max(clamped_rem))));
        let sp = spent.filter(|v| *v >= 0.0).map(round_usd_cents).or_else(|| tot.map(|t| round_usd_cents((t - r).max(0.0))));
        return WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: clamped_rem, total_usd: tot, spent_usd: sp });
    }
    if let Some(sp) = spent.filter(|v| *v >= 0.0).map(round_usd_cents) && monthly_allowance > 0.0 {
        let tot = round_usd_cents(monthly_allowance);
        return WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: round_usd_cents((tot - sp).max(0.0)), total_usd: Some(tot), spent_usd: Some(sp) });
    }
    WebCreditBalanceOutcome::NotFound
}

pub async fn apply_web_credit_balance(store: &Store, account_id: &str, matched: &WebCreditBalanceMatch) -> Result<(), String> {
    let snapshot = store.snapshot_arc().await;
    let now = Utc::now();
    let cycle = snapshot.accounts.iter().find(|a| a.id == account_id)
        .map(|a| current_cycle_key(a, &snapshot, now)).unwrap_or_else(|| now.format("%Y-%m").to_string());
    store.update_api_credit_vault(account_id, |slot| {
        let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
        meta.live_baseline_local_spent_usd = meta.spent_usd;
        meta.live_first_admin_spent_usd = None;
        meta.live_latest_admin_spent_usd = None;
        meta.live_remaining_usd = Some(round_usd_cents(matched.remaining_usd));
        meta.live_total_usd = matched.total_usd.map(round_usd_cents);
        meta.live_spent_usd = matched.spent_usd.map(round_usd_cents);
        meta.live_cycle_key = Some(cycle.clone());
        meta.live_balance_source = Some("web_console".into());
        meta.live_synced_at = Some(now);
        meta.live_sync_error = None;
        if matched.remaining_usd > 0.01 && meta.exhausted_cycle_key.as_deref() == Some(cycle.as_str()) { meta.exhausted_cycle_key = None; }
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_account(id: &str, provider: ProviderKind, plan: &str, next_renewal: Option<&str>, claimed_perk: Option<&str>) -> AccountRecord {
        AccountRecord {
            id: id.into(),
            provider,
            source: AccountSource::Manual,
            label: format!("Label {id}"),
            email: None,
            plan: Some(plan.into()),
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo { next_renewal_date: next_renewal.map(str::to_owned), auto_renew: true, ..BillingInfo::default() },
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: claimed_perk.into_iter().map(str::to_owned).collect(),
        }
    }

    #[test]
    fn studio_stop_reasons_are_metadata_and_never_synthetic_text() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let (store, now) = pin_fixture();
        let cand = &select_candidates(&store, Some(Codex), Some("pin"), now)[0];
        for text in ["", "partial answer"] {
            let check = |provider, body: Value, notice: Option<&str>| {
                let parsed = parse_studio_reply(provider, &body);
                assert_eq!((parsed.text.as_str(), parsed.notice), (text, notice), "{body}");
                let result = StudioResultItem::ok(cand, "model".into(), parsed, vec![], 0.25, 12, 0);
                let wire = serde_json::to_value(result).unwrap();
                assert_eq!(wire.get("notice"), notice.map(|n| json!(n)).as_ref());
                assert_eq!(wire["text"], text);
                assert!(wire.get("error").is_none());
            };
            for (reason, expected) in [
                ("max_tokens", Some("max_tokens")), ("model_context_window_exceeded", Some("max_tokens")),
                ("refusal", Some("refusal")), ("end_turn", None), ("stop_sequence", None), ("other", Some("incomplete")),
            ] {
                check(Claude, json!({"stop_reason":reason,"content":[{"type":"text","text":text}]}), expected);
            }
            for (reason, expected) in [("max_output_tokens", "max_tokens"), ("content_filter", "blocked"), ("other", "incomplete")] {
                check(Codex, json!({"status":"incomplete","incomplete_details":{"reason":reason},"output_text":text}), Some(expected));
            }
            check(Codex, json!({"status":"completed","output":[{"content":[{"type":"output_text","text":text}]}]}), None);
            check(Codex, json!({"output":[{"content":[{"type":"refusal","refusal":text}]}]}), Some("refusal"));
            check(Codex, json!({"output_text":text,"output":[{"content":[{"type":"refusal","refusal":text}]}]}), Some("refusal"));
            for (reason, expected) in [
                ("MAX_TOKENS", Some("max_tokens")), ("STOP", None), ("OTHER", Some("incomplete")),
                ("SAFETY", Some("blocked")), ("RECITATION", Some("blocked")), ("BLOCKLIST", Some("blocked")),
                ("PROHIBITED_CONTENT", Some("blocked")), ("SPII", Some("blocked")),
            ] {
                check(Antigravity, json!({"candidates":[{"finishReason":reason,"content":{"parts":[{"text":text}]}}]}), expected);
            }
            let mut gemini = json!({"candidates":[{"content":{"parts":[{"text":text}]}}]});
            check(Antigravity, gemini.clone(), None);
            gemini["promptFeedback"] = json!({"blockReason":"SAFETY"});
            check(Antigravity, gemini, Some("blocked"));
        }
    }

    #[tokio::test]
    async fn key_admin_and_studio_errors_use_the_requested_language() {
        use ProviderKind::{Antigravity, Claude, Codex};
        let manager = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| panic!("unexpected request"));
        let empty = Arc::new(Store::test_fixture(PersistedStore::default()));
        let (data, _) = pin_fixture();
        for account in &data.accounts { manager.set_cooldown(&account.id, Duration::from_secs(600)).await; }
        let cooling = Arc::new(Store::test_fixture(data));
        let chat: StudioRunRequest = serde_json::from_value(json!({"provider":"codex","messages":[{"role":"user","content":"test"}]})).unwrap();
        for lang in ["en", "ko"] {
            let localized = |msg: &str| {
                assert_eq!(msg.chars().any(|c| ('가'..='힣').contains(&c)), lang == "ko", "{lang}: {msg}");
            };
            let admin = validate_key_for_provider(Codex, "sk-admin-1234567890123456", lang).unwrap_err();
            assert!(admin.contains(if lang == "en" { "Admin key" } else { "Admin 키" }));
            localized(&admin);
            for msg in [
                validate_account_key_id("", lang).unwrap_err(),
                validate_raw_key_shape("short", lang).unwrap_err(),
                validate_raw_key_shape("invalid space in key", lang).unwrap_err(),
                validate_gemini_model_id("../model", lang).unwrap_err(),
                validate_key_for_provider(Claude, "sk-ant-oat01-1234567890", lang).unwrap_err(),
                manager.sync_account_admin_costs(&empty, "missing", lang).await.unwrap_err(),
                manager.sync_account_admin_costs(&cooling, "pin", lang).await.unwrap_err(),
            ] { localized(&msg); }
            for (provider, key) in [(Codex, "sk-ant-api03-1234567890"), (Claude, "AIzaSy12345678901234"), (Antigravity, "sk-proj-12345678901234")] {
                localized(&validate_key_for_provider(provider, key, lang).unwrap_err());
                localized(&validate_admin_key_for_provider(provider, key, lang).unwrap_err());
            }
            let (status, msg) = manager.run_studio(&empty, chat.clone(), lang).await.unwrap_err();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(msg.contains(if lang == "en" { "API key" } else { "API 키" }));
            localized(&msg);
            let (status, msg) = manager.run_studio(&cooling, chat.clone(), lang).await.unwrap_err();
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert!(msg.contains(if lang == "en" { "cooldown" } else { "대기 중" }));
            localized(&msg);
            for req in [json!({}), json!({"mode":"compare"}), json!({"mode":"compare","targets":[]}), json!({"mode":"image"}),
                        json!({"mode":"image","messages":[{"role":"user","content":"test"}]})] {
                let (_, msg) = manager.run_studio(&empty, serde_json::from_value(req).unwrap(), lang).await.unwrap_err();
                localized(&msg);
            }
        }
    }

    #[test]
    fn key_masking_validation_and_keychain_line_hygiene() {
        for (raw, masked) in [
            ("sk-proj-1234567890abcdef9a2f", "sk-proj-…9a2f"),
            ("sk-ant-api03-abcdefgh1234", "sk-ant-…1234"),
            ("AIzaSyD1234567890abcd7c2d", "AIzaSy…7c2d"),
            ("short", "••••••••"),
        ] {
            assert_eq!(mask_api_key(raw), masked);
        }
        for (provider, key) in [
            (ProviderKind::Codex, "sk-ant-api03-1234567890"),
            (ProviderKind::Claude, "AIzaSy12345678901234"),
            (ProviderKind::Antigravity, "sk-proj-12345678901234"),
            (ProviderKind::Codex, "sk-admin-1234567890123456"),
            (ProviderKind::Claude, "sk-ant-admin01-1234567890"),
            (ProviderKind::Claude, "sk-ant-oat01-123456789012"),
            (ProviderKind::Codex, "sk-proj-한글키1234567890"),
        ] {
            assert!(validate_key_for_provider(provider, key, "en").is_err(), "{key}");
        }
        assert!(validate_key_for_provider(ProviderKind::Codex, "sk-proj-12345678901234", "en").is_ok());
        let line = build_keychain_add_line("acct-1", "sk-proj-1234567890abcdef").unwrap();
        assert!(line.contains("add-generic-password -U -a \"acct-1\"") && !line.contains("sk-proj-1234567890abcdef"));
        assert!(build_keychain_add_line("bad\"quote", "sk-proj-1234567890abcdef").is_err());
        assert!(build_keychain_add_line("acct-1", "sk-proj-with space 1234").is_err());
    }

    #[test]
    fn expiry_first_cook_order_skips_exhausted_over_allowance_and_rolls_over_cycles() {
        let now: DateTime<Utc> = "2026-12-08T12:00:00Z".parse().unwrap();
        let mut store = PersistedStore::default();
        let mut expired = test_account("oai-expired", ProviderKind::Codex, "Pro 500", Some("2026-12-01"), Some("openai_api_credits"));
        expired.billing.auto_renew = false;
        store.accounts = vec![
            test_account("google-1", ProviderKind::Antigravity, "Ultra 20x", Some("2026-12-30"), Some("google_api_credits")),
            test_account("oai-late", ProviderKind::Codex, "Pro 500", Some("2027-01-04"), Some("openai_api_credits")),
            test_account("oai-soon", ProviderKind::Codex, "Pro 500", Some("2026-12-11"), Some("openai_api_credits")),
            test_account("oai-over", ProviderKind::Codex, "Pro 200", Some("2026-12-10"), Some("openai_api_credits")),
            test_account("oai-exhausted", ProviderKind::Codex, "Pro 200", Some("2026-12-09"), Some("openai_api_credits")),
            test_account("claude-mid", ProviderKind::Claude, "Max 5x", Some("2026-12-15"), Some("claude_api_credits")),
            test_account("oai-unclaimed", ProviderKind::Codex, "Pro 500", Some("2026-12-09"), None),
            expired,
        ];
        for a in &store.accounts {
            store.api_credit_vaults.insert(a.id.clone(), ApiCreditVaultMeta {
                has_key: true,
                key_hint: Some("sk-…1234".into()),
                cycle_key: Some(if a.id == "oai-over" { "2026-12-10" } else { "2026-12-11" }.into()),
                spent_usd: match a.id.as_str() { "oai-soon" => 25.0, "oai-over" => 200.5, "oai-late" => 499.0, _ => 0.0 },
                exhausted_cycle_key: (a.id == "oai-exhausted").then(|| "2026-12-09".into()),
                ..Default::default()
            });
        }
        let pool = build_credit_pool(&store, now);
        let ranked: Vec<&str> = pool.iter().filter(|a| a.cook_rank.is_some()).map(|a| a.account_id.as_str()).collect();
        assert_eq!(ranked, ["oai-soon", "claude-mid", "oai-late", "google-1", "oai-unclaimed"]);
        let late = pool.iter().find(|a| a.account_id == "oai-late").unwrap();
        assert_eq!((late.spent_usd, late.remaining_usd), (0.0, 500.0));
        let over = pool.iter().find(|a| a.account_id == "oai-over").unwrap();
        assert!(over.over_allowance && over.exhausted);

        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        for (raw, expected_iso, expected_days) in [("2026-12-08", "2027-01-08", 31), ("2026-09-15", "2026-12-15", 7)] {
            let b = BillingInfo { next_renewal_date: Some(raw.into()), auto_renew: true, ..BillingInfo::default() };
            assert_eq!(next_renewal_for_billing(&b, today), (Some(expected_iso.into()), Some(expected_days)));
        }
    }

    #[test]
    fn yearly_billing_still_grants_monthly_credit() {
        for auto_renew in [true, false] {
            let mut billing = BillingInfo { next_renewal_date: Some("2027-09-15".into()), auto_renew, ..Default::default() };
            for (today, next, days) in [
                ("2026-12-26", "2027-01-15", 20), ("2027-01-15", "2027-02-15", 31), ("2027-09-14", "2027-09-15", 1),
            ] {
                assert_eq!(next_renewal_for_billing(&billing, today.parse().unwrap()), (Some(next.into()), Some(days)));
            }
            if !auto_renew {
                assert_eq!(next_renewal_for_billing(&billing, "2027-09-16".parse().unwrap()), (Some("2027-09-15".into()), Some(-1)));
            }
            billing.next_renewal_date = Some("2027-01-20".into());
            billing.renewal_day = Some(31);
            assert_eq!(next_renewal_for_billing(&billing, "2026-12-26".parse().unwrap()), (Some("2027-01-20".into()), Some(25)));
        }
        let mut store = PersistedStore::default();
        store.accounts.push(test_account("yearly", ProviderKind::Codex, "Pro 200", Some("2027-09-15"), Some("openai_api_credits")));
        store.api_credit_vaults.insert("yearly".into(), ApiCreditVaultMeta {
            has_key: true, cycle_key: Some("2027-01-15".into()), spent_usd: 200.0,
            exhausted_cycle_key: Some("2027-01-15".into()), ..Default::default()
        });
        let before = build_credit_pool(&store, "2027-01-12T12:00:00Z".parse().unwrap());
        assert!(before[0].exhausted && before[0].over_allowance);
        let after = build_credit_pool(&store, "2027-01-16T12:00:00Z".parse().unwrap());
        assert_eq!((after[0].cycle_key.as_str(), after[0].remaining_usd, after[0].cook_rank), ("2027-02-15", 200.0, Some(1)));
    }

    #[test]
    fn admin_cycle_start_uses_the_unclamped_renewal_day() {
        for (day, renewal, now, expected) in [
            (31, "2027-02-28", "2027-02-10T12:00:00Z", "2027-01-31"),
            (31, "2027-03-31", "2027-03-10T12:00:00Z", "2027-02-28"),
            (15, "2027-02-15", "2027-02-10T12:00:00Z", "2027-01-15"),
            (31, "2027-08-31", "2027-02-10T12:00:00Z", "2027-01-31"),
            (31, "2027-01-20", "2027-01-10T12:00:00Z", "2026-12-20"),
        ] {
            let mut acc = test_account("a", ProviderKind::Codex, "Pro 200", Some(renewal), None);
            acc.billing.renewal_day = Some(day);
            let (_, start, _) = active_cycle_bounds(&acc, &PersistedStore::default(), now.parse().unwrap());
            assert_eq!(start.date_naive().to_string(), expected);
        }
    }

    fn pin_fixture() -> (PersistedStore, DateTime<Utc>) {
        use ProviderKind::{Antigravity, Codex};
        let now = "2026-12-08T12:00:00Z".parse().unwrap();
        let mut store = PersistedStore::default();
        for (id, provider, plan, date, claimed) in [
            ("pin", Codex, "Pro 200", Some("2026-12-29"), None),
            ("soon", Codex, "Pro 200", Some("2026-12-10"), None),
            ("mid", Codex, "Pro 200", Some("2026-12-14"), Some("openai_api_credits")),
            ("unknown", Codex, "Pro 500", None, None),
            ("paid", Codex, "Free", None, None),
            ("other-paid", Codex, "Free", None, None),
            ("gem", Antigravity, "Ultra 20x", None, None),
            ("disabled", Codex, "Pro 200", None, None),
            ("keyless", Codex, "Pro 200", None, None),
        ] {
            let mut acc = test_account(id, provider, plan, date, claimed);
            acc.enabled = id != "disabled";
            store.accounts.push(acc);
            store.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { has_key: id != "keyless", ..Default::default() });
        }
        store.active_api_accounts.insert(Codex, "pin".into());
        (store, now)
    }

    #[test]
    fn sticky_pin_and_preferences_have_provider_scoped_free_fallbacks() {
        use ProviderKind::Codex;
        let (mut store, now) = pin_fixture();
        let ids = |cs: Vec<CreditCandidate>| cs.into_iter().map(|c| c.account_id).collect::<Vec<_>>();
        let preferred = |s: &PersistedStore, id| ids(select_candidates_preferred_first(s, Codex, id, now));
        let pool = build_status_response(&store, vec![], "synthetic", now);
        assert_eq!(pool.accounts[0].account_id, "pin");
        assert!(pool.accounts[0].is_active_api_credit);
        assert_eq!(pool.active_api_accounts, store.active_api_accounts);
        for id in [None, Some("auto"), Some("disabled"), Some("keyless"), Some("gem")] {
            assert_eq!(preferred(&store, id), ["pin", "soon", "mid", "unknown"]);
        }
        assert_eq!(preferred(&store, Some("mid")), ["mid", "soon", "pin", "unknown"]);
        assert_eq!(preferred(&store, Some("paid")), ["paid", "soon", "mid", "pin", "unknown"]);
        assert_eq!(ids(select_candidates(&store, None, Some("auto"), now))[0], "pin");
        assert_eq!(ids(select_candidates(&store, Some(Codex), Some("mid"), now)), ["mid"]);
        let cycle = current_cycle_key(&store.accounts[0], &store, now);
        store.api_credit_vaults.get_mut("pin").unwrap().exhausted_cycle_key = Some(cycle);
        assert_eq!(preferred(&store, None), ["soon", "mid", "unknown"]);
        store.active_api_accounts.insert(Codex, "paid".into());
        assert_eq!(preferred(&store, None), ["soon", "mid", "unknown"]);
        store.active_api_accounts.clear();
        assert!(serde_json::to_value(build_status_response(&store, vec![], "", now)).unwrap().get("active_api_accounts").is_none());
    }

    #[tokio::test]
    async fn reset_exhausted_keeps_the_cooldown_and_reports_a_failed_save() {
        let (mut data, _) = pin_fixture();
        data.api_credit_vaults.get_mut("pin").unwrap().exhausted_cycle_key = Some("cycle".into());
        let store = Store::test_fixture(data);
        let mgr = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| panic!("unexpected request"));
        mgr.set_cooldown("pin", Duration::from_secs(3600)).await;
        std::fs::create_dir(store.store_path()).unwrap();
        assert!(mgr.reset_exhausted(&store, "pin").await.is_err());
        assert!(mgr.is_in_cooldown("pin").await);
        assert!(store.snapshot_arc().await.api_credit_vaults["pin"].exhausted_cycle_key.is_some());
        std::fs::remove_dir(store.store_path()).unwrap();
        mgr.reset_exhausted(&store, "pin").await.unwrap();
        assert!(!mgr.is_in_cooldown("pin").await);
        assert!(store.snapshot_arc().await.api_credit_vaults["pin"].exhausted_cycle_key.is_none());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn slower_admin_reads_cannot_undo_newer_spend_with_the_same_key() {
        let (mut data, now) = pin_fixture();
        let meta = data.api_credit_vaults.get_mut("pin").unwrap();
        meta.has_admin_key = true;
        let store = Store::test_fixture(data);
        let mgr = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| panic!("unexpected request"));
        mgr.admin_keys.cache.write().await.insert("pin".into(), "same".into());
        let finish = |seconds, result| mgr.finish_admin_sync(&store, "pin", "same", "2026-12", now + chrono::Duration::seconds(seconds), result, "en");
        finish(3, Ok(80.0)).await.unwrap();
        assert!(finish(1, Ok(10.0)).await.is_err());
        assert!(finish(2, Err("stale".into())).await.is_err());
        let snap = store.snapshot_arc().await;
        let meta = &snap.api_credit_vaults["pin"];
        assert_eq!(meta.live_spent_usd, Some(80.0));
        assert!(meta.live_sync_error.is_none());

        store.update_api_credit_vault("pin", |slot| {
            let m = slot.as_mut().unwrap();
            m.live_balance_source = Some("web_console".into());
            m.live_synced_at = Some(now + chrono::Duration::seconds(5));
            m.live_remaining_usd = Some(20.0);
        }).await.unwrap();
        assert!(finish(4, Ok(70.0)).await.is_err());
        finish(6, Ok(80.0)).await.unwrap();
        finish(8, Ok(100.0)).await.unwrap();
        assert!(finish(7, Ok(83.0)).await.is_err());
        let snap = store.snapshot_arc().await;
        let meta = &snap.api_credit_vaults["pin"];
        assert_eq!(effective_credit_figures(Some(meta), 100.0, "2026-12", true).remaining_usd, 0.0);
        assert_eq!(meta.live_synced_at, Some(now + chrono::Duration::seconds(5)));
        let saved = serde_json::to_value(meta).unwrap();
        assert!(saved.get("last_admin_read").is_none());
        let restored: ApiCreditVaultMeta = serde_json::from_value(saved).unwrap();
        assert_eq!(effective_credit_figures(Some(&restored), 100.0, "2026-12", true).remaining_usd, 0.0);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn late_admin_sync_cannot_restore_a_removed_balance_or_report_a_failed_save_as_success() {
        let (mut data, now) = pin_fixture();
        let id = "pin";
        data.api_credit_vaults.get_mut(id).unwrap().has_admin_key = true;
        let store = Store::test_fixture(data);
        let mgr = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| panic!("unexpected request"));
        mgr.admin_keys.cache.write().await.insert(id.into(), "first".into());
        let finish = |reply| mgr.finish_admin_sync(&store, id, "first", "2026-12", now, reply, "en");
        std::fs::create_dir(store.store_path()).unwrap();
        assert!(finish(Ok(12.0)).await.is_err());
        std::fs::remove_dir(store.store_path()).unwrap();
        assert_eq!(finish(Ok(12.0)).await.unwrap(), 12.0);
        mgr.admin_keys.cache.write().await.insert(id.into(), "second".into());
        assert!(finish(Ok(42.0)).await.is_err());
        assert!(finish(Err("old error".into())).await.is_err());
        let saved = store.snapshot_arc().await;
        let current = &saved.api_credit_vaults[id];
        assert_eq!(current.live_spent_usd, Some(12.0));
        assert!(current.has_admin_key && current.live_sync_error.is_none());
        mgr.remove_admin_key(&store, id, "en").await.unwrap();
        assert!(mgr.finish_admin_sync(&store, id, "second", "2026-12", now, Ok(42.0), "ko").await.is_err());
        let snap = store.snapshot_arc().await;
        let meta = &snap.api_credit_vaults[id];
        assert!(meta.live_spent_usd.is_none() && meta.live_sync_error.is_none());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn removing_an_api_key_preserves_the_ledger_and_the_admin_only_card() {
        let (mut data, now) = pin_fixture();
        let provider = ProviderKind::Codex;
        data.active_api_accounts.insert(provider, "paid".into());
        let mut expected = ApiCreditVaultMeta {
            has_key: true, key_hint: Some("hint".into()), verified_at: Some(now),
            verified_models: vec!["gpt-5.4".into()], last_error: Some("stale".into()),
            has_admin_key: true, admin_key_hint: Some("admin".into()), cycle_key: Some("2026-12".into()),
            spent_usd: 45.0, request_count: 3, input_tokens: 12, output_tokens: 34, exhausted_cycle_key: Some("2026-12".into()),
            live_remaining_usd: Some(5.0), live_spent_usd: Some(45.0), live_baseline_local_spent_usd: 45.0,
            live_cycle_key: Some("2026-12".into()), live_balance_source: Some("web_console".into()), live_synced_at: Some(now),
            live_first_admin_spent_usd: Some(40.0), live_latest_admin_spent_usd: Some(42.0), ..Default::default()
        };
        data.api_credit_vaults.insert("paid".into(), expected.clone());
        let store = Store::test_fixture(data);
        let mgr = ApiCreditsManager::native_test_fixture(HashMap::from([("paid".into(), "synthetic".into())]), |_| panic!("unexpected request"));
        mgr.keys.fail_cache.write().await.insert("paid".into(), Instant::now());
        assert_eq!(mgr.remove_api_key(&store, "paid", "en").await.unwrap_err(), "fixture delete failed");
        let unchanged = store.snapshot_arc().await;
        assert_eq!(unchanged.api_credit_vaults["paid"], expected);
        assert_eq!(unchanged.active_api_accounts[&provider], "paid");
        assert!(mgr.load_key("paid", "en").await.unwrap().is_some());

        mgr.keys.fail_cache.write().await.clear();
        mgr.remove_api_key(&store, "paid", "en").await.unwrap();
        assert!(mgr.load_key("paid", "en").await.unwrap().is_none());
        mgr.remove_api_key(&store, "paid", "en").await.unwrap();
        let snap = store.snapshot_arc().await;
        expected.has_key = false;
        expected.key_hint = None;
        expected.verified_at = None;
        expected.verified_models.clear();
        expected.last_error = None;
        assert_eq!(snap.api_credit_vaults["paid"], expected);
        assert!(!snap.active_api_accounts.contains_key(&provider));
        let card = build_credit_pool(&snap, now).into_iter().find(|a| a.account_id == "paid").unwrap();
        assert!(card.has_admin_key && !card.has_key && card.cook_rank.is_none());
        mgr.remove_admin_key(&store, "paid", "en").await.unwrap();
        let snap = store.snapshot_arc().await;
        let meta = &snap.api_credit_vaults["paid"];
        assert_eq!((meta.live_first_admin_spent_usd, meta.live_latest_admin_spent_usd), (None, None));
        assert!(!build_credit_pool(&snap, now).iter().any(|a| a.account_id == "paid"));
        let _ = std::fs::remove_file(store.store_path());
    }

    #[tokio::test]
    async fn cooldown_excludes_singletons_and_never_requeues_cooling_accounts() {
        let (store, now) = pin_fixture();
        let manager = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| panic!("unexpected request"));
        let candidates = select_candidates_preferred_first(&store, ProviderKind::Codex, None, now);
        let first = vec![candidates[0].clone()];
        manager.set_cooldown("pin", Duration::from_secs(60)).await;
        assert!(manager.filter_available_candidates(first.clone(), false).await.is_empty());
        assert_eq!(manager.available_candidates(first.clone(), false, "en").await.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(manager.filter_available_candidates(first, true).await[0].account_id, "pin");
        let remaining: Vec<_> = manager.filter_available_candidates(candidates, false).await.into_iter().map(|c| c.account_id).collect();
        assert_eq!(remaining, ["soon", "mid", "unknown"]);
    }

    #[test]
    fn native_session_futures_are_send() {
        fn requires_send(_: impl Send) {}
        let _check = |m: &ApiCreditsManager, s: &Arc<Store>, tx: UnboundedSender<NativeStreamDelta>| {
            requires_send(m.execute_native_openai_responses_stream(s, "auto", None, None, None, json!({}), tx.clone()));
            requires_send(m.execute_native_gemini_stream(s, "auto", None, None, json!({}), tx));
        };
    }

    fn empty_native_reply() -> NativeStreamReply {
        NativeStreamReply {
            account_id: "test".into(), account_label: "Test".into(), model: "fixture".into(), failovers: 0,
            raw_output: Value::Null, tool_calls: vec![], assistant_text: String::new(),
            input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, reasoning_tokens: 0,
        }
    }

    fn decode_bytewise(sse: &str) -> Vec<Value> {
        let mut decoder = SseEventDecoder::default();
        let mut events = Vec::new();
        for mut chunk in sse.as_bytes().chunks(1) {
            if let Some((_, ev)) = decoder.next(&mut chunk).unwrap() {
                events.push(serde_json::from_str(&ev).unwrap());
            }
        }
        decoder.finish().unwrap();
        events
    }

    #[test]
    fn openai_multiline_crlf_utf8_reasoning_tools_and_terminal_usage() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let output = json!([
            {"type":"reasoning","id":"r1","summary":[]},
            {"type":"message","content":[{"type":"output_text","text":"안녕"}]},
            {"type":"function_call","status":"completed","call_id":"c1","name":"weather","arguments":"{\"city\":\"서울\"}"},
            {"type":"function_call","call_id":"c2","name":"clock","arguments":"{}"},
            {"type":"function_call","status":"incomplete"}
        ]);
        let completed = json!({"type":"response.completed","response":{"output":output,"usage":{
            "input_tokens":13,"output_tokens":7,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":3}
        }}});
        let stream = format!("\u{feff}: ping\r\nevent: message\r\ndata: {{\"type\":\"response.reasoning_summary_text.delta\",\r\ndata: \"delta\":\"생각\"}}\r\n\r\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"안녕\"}}\r\n\r\ndata: {completed}\r\n\r\n");
        let mut reply = empty_native_reply();
        let finished: Vec<_> = decode_bytewise(&stream).into_iter().map(|e| parse_openai_responses_sse_events(e, &mut reply, &tx, &mut 0).unwrap()).collect();
        assert_eq!(finished, [false, false, true]);
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Reasoning(s)) if s == "생각"));
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Text(s)) if s == "안녕"));
        assert_eq!((reply.assistant_text.as_str(), &reply.raw_output, reply.tool_calls.len()), ("안녕", &output, 2));
        assert_eq!((reply.tool_calls[0].call_id.as_str(), reply.tool_calls[0].name.as_str(), &reply.tool_calls[0].arguments), ("c1", "weather", &json!({"city":"서울"})));
        assert_eq!((reply.input_tokens, reply.output_tokens, reply.cached_input_tokens, reply.reasoning_tokens), (13, 7, 4, 3));
    }

    #[test]
    fn gemini_preserves_all_parts_signatures_and_separate_usage_counts() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut reply, mut stream) = (empty_native_reply(), GeminiStreamAccumulator::default());
        let parts = [
            json!({"thought":true,"text":"생각","thoughtSignature":"signature-a"}),
            json!({"text":"hello"}),
            json!({"functionCall":{"id":"abc","name":"lookup","args":{"q":1}},"thoughtSignature":"signature-b"}),
            json!({"functionCall":{"name":"clock"}}),
            json!({"thoughtSignature":"opaque","futurePart":{"x":1}}),
        ];
        for e in [
            json!({"candidates":[{"content":{"parts":[parts[0], parts[1]]}}]}),
            json!({"candidates":[{"content":{"parts":[parts[2], parts[3], parts[4]]},"finishReason":"STOP"}]}),
            json!({"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":5,"cachedContentTokenCount":2,"thoughtsTokenCount":3}}),
        ] {
            for ev in decode_bytewise(&format!("data: {e}\r\n\r\n")) {
                stream.push(ev, &mut reply, &tx, &mut 0).unwrap();
            }
        }
        assert!(stream.finished && stream.parts == parts);
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Reasoning(s)) if s == "생각"));
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Text(s)) if s == "hello"));
        assert_eq!((reply.assistant_text.as_str(), reply.tool_calls.len(), reply.tool_calls[0].call_id.as_str()), ("hello", 2, "abc"));
        assert_eq!(reply.tool_calls[0].arguments, json!({"q":1}));
        assert!(Uuid::parse_str(&reply.tool_calls[1].call_id).is_ok());
        assert_eq!((reply.input_tokens, reply.output_tokens, reply.cached_input_tokens, reply.reasoning_tokens), (11, 5, 2, 3));
    }

    #[test]
    fn decoder_rejects_oversized_multiline_events_invalid_utf8_and_truncation() {
        let mut decoder = SseEventDecoder::default();
        let line = format!("data: {}\n", "x".repeat(MAX_SSE_LINE_BUF_BYTES / 2));
        assert!(decoder.next(&mut line.as_bytes()).unwrap().is_none());
        assert!(decoder.next(&mut line.as_bytes()).is_err());
        assert!(SseEventDecoder::default().next(&mut &b"data: \xff\n"[..]).is_err());
        let mut partial = SseEventDecoder::default();
        assert!(partial.next(&mut &b"data: {}\r\n"[..]).unwrap().is_none());
        assert!(partial.finish().is_err());
    }

    #[test]
    fn chat_filter_preserves_other_events_and_limits_buffering_to_one_event() {
        let pass = concat!(
            ": ping\r\n\r\nevent: error\ndata: {\"error\":\"retry\"}\n\n",
            "data: {\"choices\":[],\"usage\":null}\n\ndata: {\"usage\":{}}\n\n",
            "data: {\"choices\":[{}],\"usage\":{}}\r\n\r\n"
        );
        let usage = "data: {\"choices\":[],\r\ndata: \"usage\":{}}\r\n\r\n";
        let tail = "data: [DONE]";
        let input = format!("{pass}{usage}{tail}");
        for split in 0..=input.len() {
            let mut filter = ChatUsageFilter::default();
            let mut out = filter.feed(&input.as_bytes()[..split]).to_vec();
            out.extend_from_slice(&filter.feed(&input.as_bytes()[split..]));
            assert_eq!(out, pass.as_bytes());
            assert_eq!(filter.finish(), tail);
        }
        let mut filter = ChatUsageFilter::default();
        let large = "x".repeat(MAX_SSE_LINE_BUF_BYTES);
        assert!(filter.feed(large.as_bytes()).is_empty());
        assert_eq!(filter.feed(b"x").len(), MAX_SSE_LINE_BUF_BYTES + 1);
        assert_eq!(filter.feed(format!("\n\n{usage}{tail}\n\n").as_bytes()), "\n\ndata: [DONE]\n\n");
    }

    #[test]
    fn sse_usage_tap_survives_chunk_splits_multibyte_utf8_and_anthropic_translation() {
        let full = "data: {\"type\":\"response.completed\",\"text\":\"안녕하세요\",\"response\":{\"usage\":{\"input_tokens\":1200,\"output_tokens\":450,\"input_tokens_details\":{\"cached_tokens\":200}}}}\n\ndata: [DONE]\n";
        let mut tap = UsageTap::default();
        for chunk in full.as_bytes().chunks(7) { tap.feed(chunk); }
        tap.finish();
        assert_eq!((tap.usage.input_tokens, tap.usage.output_tokens, tap.usage.cache_read_tokens), (1200, 450, 200));

        let mut tr = AnthropicSseTranslator::new("claude-sonnet-4-6".into());
        let a_stream = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":50}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"안녕\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":12}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let mut out = String::new();
        for ch in a_stream.as_bytes().chunks(19) { out.push_str(std::str::from_utf8(&tr.feed(ch)).unwrap()); }
        out.push_str(std::str::from_utf8(&tr.finish()).unwrap());
        for needle in ["\"chat.completion.chunk\"", "\"content\":\"안녕\"", "\"finish_reason\":\"length\"", "data: [DONE]"] {
            assert!(out.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn failure_classification_separates_exhaustion_from_rate_limits_and_user_text() {
        for (provider, status, body, retry, expected) in [
            (ProviderKind::Codex, 402, "payment required", None, UpstreamFailure::Exhausted),
            (ProviderKind::Codex, 429, r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#, None, UpstreamFailure::Exhausted),
            (ProviderKind::Codex, 429, r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit reached"}}"#, Some(45), UpstreamFailure::Cooldown(Duration::from_secs(45))),
            (ProviderKind::Antigravity, 429, r#"{"error":{"message":"You exceeded your current quota, please check your plan"}}"#, None, UpstreamFailure::Cooldown(Duration::from_secs(60))),
            (ProviderKind::Claude, 400, r#"{"error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#, None, UpstreamFailure::Exhausted),
            (ProviderKind::Codex, 400, r#"{"error":{"code":"invalid_request_error","message":"Unknown param: insufficient_quota"}}"#, None, UpstreamFailure::Fatal),
        ] {
            assert_eq!(classify_upstream_error(provider, status, body, retry), expected);
        }
    }

    #[test]
    fn model_selection_avoids_pro_and_tts_and_costs_follow_provider_semantics() {
        assert_eq!(default_studio_model(ProviderKind::Codex, &["gpt-5.4-pro".into(), "gpt-5.4-mini".into(), "gpt-5.4".into()]), "gpt-5.4");
        assert_eq!(default_studio_model(ProviderKind::Antigravity, &["gemini-2.5-pro-preview-tts".into(), "gemini-2.5-pro-exp-03-25".into(), "gemini-2.5-pro".into()]), "gemini-2.5-pro");
        assert!(validate_gemini_model_id("gemini-2.5-pro", "en").is_ok() && validate_gemini_model_id("../v1/secret?x=1", "en").is_err());

        let anth_cost = estimate_cost_usd_usage(
            ProviderKind::Claude,
            "claude-sonnet-4-6",
            ApiUsage { input_tokens: 1_000_000, output_tokens: 0, cache_read_tokens: 1_000_000, cache_write_tokens: 1_000_000 },
        );
        assert!((anth_cost - 7.05).abs() < 0.001);
        const M: u64 = 1_000_000;
        for (provider, model, prices) in [
            (ProviderKind::Claude, "claude-fable-5-2", [8.0, 40.0, 0.2, 10.0]), (ProviderKind::Claude, "claude-fable-5-1", [10.0, 50.0, 0.25, 12.5]),
            (ProviderKind::Claude, "claude-fable-5", [10.0, 50.0, 1.0, 12.5]), (ProviderKind::Claude, "claude-opus-5-6", [4.0, 20.0, 0.2, 5.0]),
            (ProviderKind::Claude, "claude-opus-5-5", [4.0, 20.0, 0.2, 5.0]), (ProviderKind::Claude, "claude-opus-5", [5.0, 25.0, 0.5, 6.25]),
            (ProviderKind::Claude, "claude-opus-4-8", [5.0, 25.0, 0.5, 6.25]), (ProviderKind::Claude, "claude-opus-4-1", [15.0, 75.0, 1.5, 18.75]),
            (ProviderKind::Claude, "claude-sonnet-5-6", [2.0, 10.0, 0.1, 2.5]), (ProviderKind::Claude, "claude-sonnet-5", [2.0, 10.0, 0.2, 2.5]),
            (ProviderKind::Claude, "claude-sonnet-4-5", [3.0, 15.0, 0.3, 3.75]), (ProviderKind::Claude, "claude-haiku-4-5", [1.0, 5.0, 0.1, 1.25]),
            (ProviderKind::Codex, "gpt-6.2-astra", [8.0, 40.0, 0.4, 0.0]), (ProviderKind::Codex, "gpt-6.1-sol", [2.0, 10.0, 0.1, 0.0]),
            (ProviderKind::Codex, "gpt-5.4", [2.5, 10.0, 0.25, 0.0]), (ProviderKind::Antigravity, "gemini-2.5-flash", [0.3, 2.5, 0.03, 0.0]),
        ] {
            // Only Claude reports cache reads apart from the input.
            let read_input = if provider == ProviderKind::Claude { 0 } else { M };
            let usages = [
                ApiUsage { input_tokens: M, ..Default::default() }, ApiUsage { output_tokens: M, ..Default::default() },
                ApiUsage { input_tokens: read_input, cache_read_tokens: M, ..Default::default() }, ApiUsage { cache_write_tokens: M, ..Default::default() },
            ];
            assert_eq!(usages.map(|u| estimate_cost_usd_usage(provider, model, u)), prices, "{model}");
        }
        let haiku = |input, read, write| estimate_cost_usd_usage(ProviderKind::Claude, "claude-haiku-5-5",
            ApiUsage { input_tokens: input, output_tokens: M, cache_read_tokens: read, cache_write_tokens: write });
        assert_eq!((haiku(100_000, 0, 0), haiku(40_000, 40_000, 20_000)), (0.51, 0.5069));
        assert_eq!((haiku(100_001, 0, 0), haiku(40_000, 40_000, 40_000)), (2.550001, 2.547), "the whole prompt counts");
        let claude = |ids: &[&str]| default_studio_model(ProviderKind::Claude, &ids.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(claude(&["claude-opus-4-6", "claude-opus-5-6", "claude-sonnet-5-6"]), "claude-sonnet-5-6");
        assert_eq!(claude(&["claude-sonnet-4-6", "claude-opus-5-6"]), "claude-opus-5-6");
        assert_eq!(claude(&["claude-sonnet-4-6"]), "claude-sonnet-4-6");
        assert_eq!(extract_json_usage(&json!({"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":50,"thoughtsTokenCount":200}})).output_tokens, 250);
    }

    #[test]
    fn efforts_follow_what_each_api_model_takes() {
        for (model, reasons, xhigh) in [
            ("gpt-5", true, false), ("gpt-5-mini", true, false), ("gpt-5.1", true, false), ("gpt-5.1-codex-max", true, true), ("gpt-5.2-codex", true, true),
            ("gpt-6", true, true), ("gpt-6.2-astra", true, true), ("gpt-7-mini", true, true), ("o4-mini", true, false), ("codex-mini-latest", true, false),
            ("gpt-5-chat-latest", false, false), ("gpt-4.1", false, false), ("gpt-4o", false, false), ("gpt-image-2", false, false), ("gpt-oss-120b", false, false),
        ] {
            assert_eq!((is_openai_reasoning_model(model), supports_openai_xhigh(model)), (reasons, xhigh), "{model}");
        }
        for (effort, astra, o4, pro, flash) in [
            ("minimal", Some("low"), Some("low"), Some(512), Some(512)), ("low", Some("low"), Some("low"), Some(1024), Some(1024)),
            ("high", Some("high"), Some("high"), Some(24576), Some(24576)), ("xhigh", Some("xhigh"), Some("high"), Some(32768), Some(24576)),
            ("max", Some("xhigh"), Some("high"), Some(32768), Some(24576)), ("ultra", Some("xhigh"), Some("high"), Some(32768), Some(24576)),
            ("persistent", Some("xhigh"), Some("high"), Some(32768), Some(24576)), ("invalid", None, None, None, None),
        ] {
            assert_eq!((openai_effort("gpt-6.2-astra", effort), openai_effort("o4-mini", effort)), (astra, o4), "{effort}");
            assert_eq!((gemini_thinking_budget("gemini-3.1-pro-preview", effort), gemini_thinking_budget("gemini-2.5-flash", effort)), (pro, flash), "{effort}");
        }
    }

    #[test]
    fn antigravity_neon_and_hydrogen_prices_include_cache_rates() {
        let prices = |model| model_prices(ProviderKind::Antigravity, model, ApiUsage::default());
        assert_eq!(prices("gemini-4-Neon-high"), (3.0, 15.0, 0.15, 3.0));
        assert_eq!(prices("gemini-4-hydrogen"), (1.5, 7.5, 0.075, 1.875));
    }

    #[tokio::test]
    async fn bot_token_overrides_account_header_never_fails_over_and_expires_on_drop() {
        let mut data = PersistedStore::default();
        let mut keys = HashMap::new();
        for id in ["backup", "chosen"] {
            data.accounts.push(test_account(id, ProviderKind::Codex, "Pro 200", None, Some("openai_api_credits")));
            data.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
            keys.insert(id.into(), format!("synthetic-{id}"));
        }
        let store = Arc::new(Store::test_fixture(data));
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = attempts.clone();
        let mgr = ApiCreditsManager::native_test_fixture(keys, move |req| {
            assert_eq!(req.headers()[header::AUTHORIZATION], "Bearer synthetic-chosen");
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            axum::http::Response::builder().status(503).body("unavailable".to_owned()).unwrap().into()
        });
        assert!(mint_bot_run_token(mgr.proxy_token(), "auto").is_none());
        let token = mint_bot_run_token(mgr.proxy_token(), "chosen").unwrap();
        let raw = token.as_str().to_owned();
        let other = ApiCreditsManager::with_proxy_token("other-proxy".to_owned());
        assert!(other.authenticate_proxy_token(&raw).is_none());
        let auth = mgr.authenticate_proxy_token(&raw).unwrap();
        assert!(matches!(&auth, ProxyAuth::BotRun { account_id } if account_id == "chosen"));
        let mut headers = HeaderMap::new();
        headers.insert("x-nocap-account", HeaderValue::from_static("backup"));
        let resp = mgr.proxy_request(store.clone(), ProxyKind::OpenAiResponses, auth, headers,
            Bytes::from(r#"{"model":"gpt-test","input":"hi"}"#)).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(attempts.load(std::sync::atomic::Ordering::Relaxed), 1);
        drop(token);
        assert!(mgr.authenticate_proxy_token(&raw).is_none());
        assert!(matches!(mgr.authenticate_proxy_token(mgr.proxy_token()), Some(ProxyAuth::LocalClient)));
        let _ = std::fs::remove_file(store.store_path());
    }

    #[test]
    fn proxy_token_and_ephemeral_session_token_auth_work_and_revoke() {
        let mgr = ApiCreditsManager::with_proxy_token("nocap_local_testtoken1234567890abcdef".into());
        assert!(matches!(mgr.authenticate_proxy_token("nocap_local_testtoken1234567890abcdef"), Some(ProxyAuth::LocalClient)));
        assert!(mgr.authenticate_proxy_token("nocap-local").is_none());
        let t1 = mgr.mint_session_proxy_token("thread-1", "auto");
        assert!(matches!(mgr.authenticate_proxy_token(&t1), Some(ProxyAuth::ClaudeSession { selector, .. }) if selector == "auto"));
        let t2 = mgr.mint_session_proxy_token("thread-1", "acct-claude");
        assert!(mgr.authenticate_proxy_token(&t1).is_none());
        assert!(matches!(mgr.authenticate_proxy_token(&t2), Some(ProxyAuth::ClaudeSession { selector, .. }) if selector == "acct-claude"));
        mgr.revoke_session_proxy_tokens("thread-1");
        assert!(mgr.authenticate_proxy_token(&t2).is_none());
    }

    #[test]
    fn shell_profile_allowlist_parser_rejects_third_party_keys_and_trailing_comments() {
        for (line, expected) in [
            ("export OPENAI_API_KEY=\"sk-proj-1234567890abcdefghijklmnop\" # active", Some((ProviderKind::Codex, "sk-proj-1234567890abcdefghijklmnop"))),
            ("ANTHROPIC_API_KEY='sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456'", Some((ProviderKind::Claude, "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456"))),
            ("export GEMINI_API_KEY=AIzaSyAbcdefghijklmnopqrstuvwxyz123456 # inline comment", Some((ProviderKind::Antigravity, "AIzaSyAbcdefghijklmnopqrstuvwxyz123456"))),
        ] {
            assert_eq!(parse_shell_profile_api_key_line(line), expected.map(|(p, k)| (p, k.to_owned())));
        }
        for rejected in [
            "export OPENROUTER_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz1234567890",
            "export DEEPSEEK_API_KEY=sk-abcdefghijklmnopqrstuvwxyz1234567890",
            "export OPENAI_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz1234567890",
            "export FOO=1 # old sk-proj-1234567890abcdefghijklmnop",
            "# export OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop",
            "export ANTHROPIC_API_KEY=sk-ant-oat01-abcdefghijklmnopqrstuvwxyz123456",
            "export OPENAI_API_KEY=sk-admin-abcdefghijklmnopqrstuvwxyz1234567890",
            "export OPENAI_API_KEY=nocap_local_1234567890abcdef1234567890abcdef",
            "export OPENAI_API_KEY=sk-proj-short",
            "export OPENAI_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456",
        ] {
            assert!(parse_shell_profile_api_key_line(rejected).is_none(), "{rejected}");
        }
    }

    #[test]
    fn discovery_target_picker_rejects_mixed_keyed_and_keyless_multi_account_pools() {
        let mk_pool = |items: &[(&str, bool, &str)]| {
            let mut store = PersistedStore::default();
            for &(id, has_key, plan) in items {
                store.accounts.push(test_account(id, ProviderKind::Codex, plan, Some("2026-12-20"), Some("openai_api_credits")));
                if has_key {
                    store.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
                }
            }
            build_credit_pool(&store, "2026-12-08T12:00:00Z".parse().unwrap())
        };
        let single = mk_pool(&[("codex-a", false, "Pro 500")]);
        assert!(matches!(pick_discovery_target(&single, 1, ProviderKind::Codex, 1), DiscoveryTarget::Selected(a) if a.account_id == "codex-a"));
        let mixed = mk_pool(&[("codex-a", true, "Pro 500"), ("codex-b", false, "Pro 200")]);
        assert!(matches!(pick_discovery_target(&mixed, 2, ProviderKind::Codex, 1), DiscoveryTarget::Ambiguous));
        assert!(matches!(pick_discovery_target(&single, 1, ProviderKind::Codex, 2), DiscoveryTarget::Ambiguous));
        let already = mk_pool(&[("codex-a", true, "Pro 500")]);
        assert!(matches!(pick_discovery_target(&already, 1, ProviderKind::Codex, 1), DiscoveryTarget::NoTarget));
    }

    #[test]
    fn admin_key_validation_and_official_costs_api_parsers_handle_units_and_pagination() {
        assert!(validate_admin_key_for_provider(ProviderKind::Codex, "sk-proj-12345678901234567890", "en").is_err());
        assert!(validate_admin_key_for_provider(ProviderKind::Codex, "sk-admin-12345678901234567890", "en").is_ok());
        assert!(validate_admin_key_for_provider(ProviderKind::Claude, "sk-ant-api03-12345678901234567890", "en").is_err());
        assert!(validate_admin_key_for_provider(ProviderKind::Claude, "sk-ant-admin01-12345678901234567890", "en").is_ok());
        assert!(validate_admin_key_for_provider(ProviderKind::Antigravity, "AIzaSy12345678901234567890", "en").is_err());

        let oai = json!({"data":[{"results":[{"amount":{"value":12.50,"currency":"usd"}},{"amount":{"value":"3.25","currency":"USD"}}]},{"results":[{"amount":{"value":1.00,"currency":"eur"}}]}],"has_more":true,"next_page":"page_2"});
        let (oai_usd, oai_next) = parse_openai_costs_response(&oai);
        assert!((oai_usd - 15.75).abs() < 0.001 && oai_next.as_deref() == Some("page_2"));

        let ant = json!({"data":[{"results":[{"amount":"41280.000000","currency":"USD"},{"cost":{"amount":"125.50","currency":"USD"}}]}],"has_more":false,"next_page":null});
        let (ant_usd, ant_next) = parse_anthropic_costs_response(&ant);
        assert!((ant_usd - 414.055).abs() < 0.001 && ant_next.is_none());
    }

    #[test]
    fn web_credit_balance_parser_handles_all_three_providers_and_rejects_mismatched_emails() {
        assert!(matches!(
            parse_web_credit_balance(ProviderKind::Codex, Some("alice@example.com"), Some("bob@example.com"), None, Some("Credit balance\n$450.00"), 500.0),
            WebCreditBalanceOutcome::EmailMismatch { .. }
        ));
        let oai_json = json!({"total_granted":500.0,"total_used":37.25,"total_available":462.75});
        let claude_json = json!({"amount":18550,"currency":"USD"});
        for (provider, exp, det, js, dom, allow, rem, tot, spent) in [
            (ProviderKind::Codex, None, None, Some(&oai_json), None, 500.0, 462.75, 500.0, 37.25),
            (ProviderKind::Codex, Some("a@b.com"), Some("A@B.COM"), None, Some("Pro plan $500/mo\nCredit balance\n$412.40\nTotal granted\n$500.00"), 500.0, 412.40, 500.0, 87.60),
            (ProviderKind::Claude, None, None, Some(&claude_json), None, 200.0, 185.50, 200.0, 14.50),
            (ProviderKind::Antigravity, None, None, None, Some("Google Cloud Billing\n프로모션 크레딧\n₩145,000"), 100.0, 100.0, 100.0, 0.0),
        ] {
            assert_eq!(
                parse_web_credit_balance(provider, exp, det, js, dom, allow),
                WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: rem, total_usd: Some(tot), spent_usd: Some(spent) })
            );
        }
    }

    #[test]
    fn effective_credit_figures_combines_live_sync_with_post_sync_local_delta_without_double_counting() {
        let meta = ApiCreditVaultMeta {
            has_key: true,
            cycle_key: Some("2026-12-11".into()),
            spent_usd: 7.50,
            live_balance_source: Some("web_console".into()),
            live_cycle_key: Some("2026-12-11".into()),
            live_remaining_usd: Some(460.0),
            live_total_usd: Some(500.0),
            live_spent_usd: Some(40.0),
            live_baseline_local_spent_usd: 5.0,
            live_synced_at: Some(Utc::now()),
            ..Default::default()
        };
        let fig = effective_credit_figures(Some(&meta), 500.0, "2026-12-11", true);
        assert_eq!(fig.balance_source, "web_console");
        assert!((fig.remaining_usd - 457.50).abs() < 0.01 && (fig.spent_usd - 42.50).abs() < 0.01);
        let rolled = effective_credit_figures(Some(&meta), 500.0, "2027-01-11", true);
        assert_eq!(rolled.balance_source, "local_estimate");
        assert!((rolled.remaining_usd - 500.0).abs() < 0.01);
    }

    #[test]
    fn admin_reads_measure_only_new_spend_and_do_not_extend_the_web_sync() {
        let at: DateTime<Utc> = "2026-12-20T00:00:00Z".parse().unwrap();
        let cycle = "2026-12";
        let web = |remaining, spent| ApiCreditVaultMeta {
            cycle_key: Some(cycle.into()), spent_usd: 10.0, live_baseline_local_spent_usd: 10.0,
            live_cycle_key: Some(cycle.into()), live_synced_at: Some(at), live_balance_source: Some("web_console".into()),
            live_remaining_usd: Some(remaining), live_spent_usd: spent, live_sync_error: Some("stale".into()),
            ..Default::default()
        };
        let sync = |m: &mut ApiCreditVaultMeta, amount, hours| apply_admin_spend_to_meta(m, amount, cycle, at + chrono::Duration::hours(hours));
        let figures = |m: &ApiCreditVaultMeta, allowance| effective_credit_figures(Some(m), allowance, cycle, allowance > 0.0);

        let mut stacked = web(130.0, Some(0.0));
        stacked.live_total_usd = Some(130.0);
        sync(&mut stacked, 20.0, 1);
        assert_eq!(figures(&stacked, 100.0).remaining_usd, 130.0);
        assert_eq!((stacked.live_synced_at, stacked.live_total_usd, stacked.live_spent_usd), (Some(at), Some(130.0), Some(0.0)));
        assert!(stacked.live_sync_error.is_none());

        let mut paid = web(50.0, None);
        paid.spent_usd += 30.0;
        assert_eq!(figures(&paid, 0.0).remaining_usd, 20.0);
        sync(&mut paid, 30.0, 1);
        assert_eq!(figures(&paid, 0.0).remaining_usd, 20.0);
        paid.spent_usd += 15.0;
        sync(&mut paid, 45.0, 2);
        assert_eq!(figures(&paid, 0.0).remaining_usd, 5.0);

        let mut lagging = web(80.0, Some(20.0));
        lagging.spent_usd += 30.0;
        assert_eq!(figures(&lagging, 100.0).remaining_usd, 50.0);
        sync(&mut lagging, 20.0, 1);
        assert_eq!(figures(&lagging, 100.0).remaining_usd, 50.0);
        sync(&mut lagging, 50.0, 2);
        assert_eq!(figures(&lagging, 100.0).remaining_usd, 50.0);

        let mut external = web(80.0, Some(20.0));
        sync(&mut external, 20.0, 1);
        sync(&mut external, 45.0, 5);
        let fig = figures(&external, 100.0);
        assert_eq!((fig.remaining_usd, fig.spent_usd, fig.live_synced_at), (55.0, 45.0, Some(at)));
        assert_eq!((external.live_remaining_usd, external.live_spent_usd), (Some(80.0), Some(20.0)));
        sync(&mut external, 46.0, 6);
        let fig = figures(&external, 100.0);
        assert_eq!((fig.balance_source, fig.remaining_usd), ("admin_api", 54.0));
        assert_eq!((external.live_first_admin_spent_usd, external.live_latest_admin_spent_usd), (None, None));
    }

    #[tokio::test]
    async fn rollover_keeps_post_sync_spend_across_the_first_call_of_a_new_month() {
        let (store, mgr) = proxy_fixture(&[("paid", ProviderKind::Codex, "Free")], |_| panic!("unexpected request"));
        let call = |cost| RecentApiCall {
            id: "call".into(), at: Utc::now(), source: "proxy".into(), provider: ProviderKind::Codex,
            account_id: "paid".into(), account_label: "paid".into(), model: "gpt-5.4".into(),
            input_tokens: 0, output_tokens: 0, est_cost_usd: cost, latency_ms: 0, status: 200, failovers: 0,
        };
        store.update_api_credit_vault("paid", |slot| {
            let meta = slot.as_mut().unwrap();
            meta.cycle_key = Some("2026-12".into());
            meta.spent_usd = 40.0;
            meta.live_baseline_local_spent_usd = 40.0;
            meta.live_cycle_key = Some("2026-12".into());
            meta.live_balance_source = Some("web_console".into());
            meta.live_remaining_usd = Some(100.0);
            meta.live_spent_usd = Some(0.0);
        }).await.unwrap();
        mgr.record_spend_entry(&store, call(30.0), "2026-12", Some("2026-12")).await.unwrap();
        let dec = store.snapshot_arc().await;
        let meta = dec.api_credit_vaults.get("paid");
        for cycle in ["2026-12", "2027-01"] {
            assert_eq!(effective_credit_figures(meta, 0.0, cycle, false).remaining_usd, 70.0);
        }
        let reset = effective_credit_figures(meta, 100.0, "2027-01", true);
        assert_eq!((reset.remaining_usd, reset.balance_source), (100.0, "local_estimate"));
        mgr.record_spend_entry(&store, call(25.0), "2027-01", Some("2026-12")).await.unwrap();
        let jan = store.snapshot_arc().await;
        let fig = effective_credit_figures(jan.api_credit_vaults.get("paid"), 0.0, "2027-01", false);
        assert_eq!((fig.remaining_usd, fig.spent_usd), (45.0, 55.0));

        // The Admin figure may cover the same December calls, plus spending outside nocap.
        for (admin_delta, remaining) in [(30.0, 45.0), (40.0, 35.0)] {
            store.update_api_credit_vault("paid", |slot| {
                let mut old = dec.api_credit_vaults["paid"].clone();
                old.live_first_admin_spent_usd = Some(20.0);
                old.live_latest_admin_spent_usd = Some(20.0 + admin_delta);
                *slot = Some(old);
            }).await.unwrap();
            mgr.record_spend_entry(&store, call(25.0), "2027-01", Some("2026-12")).await.unwrap();
            let snap = store.snapshot_arc().await;
            let fig = effective_credit_figures(snap.api_credit_vaults.get("paid"), 0.0, "2027-01", false);
            assert_eq!((fig.remaining_usd, fig.spent_usd), (remaining, 100.0 - remaining));
        }

        // A fresh sync before the next cycle's first call already includes all previous calls.
        store.update_api_credit_vault("paid", |slot| slot.as_mut().unwrap().cycle_key = Some("2000-12".into())).await.unwrap();
        apply_web_credit_balance(&store, "paid", &WebCreditBalanceMatch { remaining_usd: 45.0, total_usd: None, spent_usd: None }).await.unwrap();
        let synced = store.snapshot_arc().await;
        let cycle = synced.api_credit_vaults["paid"].live_cycle_key.as_deref().unwrap();
        assert_eq!(synced.api_credit_vaults["paid"].live_baseline_local_spent_usd, 25.0);
        mgr.record_spend_entry(&store, call(5.0), cycle, Some("2000-12")).await.unwrap();
        let snap = store.snapshot_arc().await;
        assert_eq!(effective_credit_figures(snap.api_credit_vaults.get("paid"), 0.0, cycle, false).remaining_usd, 40.0);

        // An older version left the baseline of such a sync at 0.
        for (spent_in, synced_in, resets_monthly) in [("2026-11", "2026-12", false), ("2026-11-20", "2026-12-20", true)] {
            store.update_api_credit_vault("paid", |slot| *slot = Some(ApiCreditVaultMeta {
                cycle_key: Some(spent_in.into()), spent_usd: 45.0, live_cycle_key: Some(synced_in.into()),
                live_balance_source: Some("web_console".into()), live_remaining_usd: Some(100.0), ..Default::default()
            })).await.unwrap();
            let left = |s: &PersistedStore| effective_credit_figures(s.api_credit_vaults.get("paid"), 0.0, synced_in, resets_monthly).remaining_usd;
            assert_eq!(left(&store.snapshot().await), 100.0);
            mgr.record_spend_entry(&store, call(5.0), synced_in, Some(spent_in)).await.unwrap();
            assert_eq!(left(&store.snapshot().await), 95.0);
        }
        let _ = std::fs::remove_file(store.store_path());
    }

    #[test]
    fn shell_profile_parser_handles_fish_set_flags_and_third_party_base() {
        for (line, expected) in [
            ("set -gx OPENAI_API_KEY sk-proj-1234567890abcdefghijklmnop # fish", Some((ProviderKind::Codex, "sk-proj-1234567890abcdefghijklmnop"))),
            ("set -Ux GEMINI_API_KEY 'AIzaSyAbcdefghijklmnopqrstuvwxyz123456'", Some((ProviderKind::Antigravity, "AIzaSyAbcdefghijklmnopqrstuvwxyz123456"))),
            ("set --global --export ANTHROPIC_API_KEY \"sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456\"", Some((ProviderKind::Claude, "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456"))),
        ] {
            assert_eq!(parse_shell_profile_api_key_line(line), expected.map(|(p, k)| (p, k.to_owned())));
        }
        assert!(line_sets_third_party_openai_base("set -gx OPENAI_BASE_URL https://openrouter.ai/api/v1"));
        assert!(!line_sets_third_party_openai_base("set -gx OPENAI_BASE_URL https://api.openai.com/v1"));
    }

    #[test]
    fn web_credit_balance_handles_negative_multicurrency_comma_decimals_and_gcp_json() {
        // Negative balances clamp remaining to 0 instead of parsing as positive credit.
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Claude, None, None, None, Some("Credit balance\n-$10.00"), 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 0.0, total_usd: Some(100.0), spent_usd: Some(110.0) })
        );
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Codex, None, None, None, Some("Credit balance\n$-5.25"), 50.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 0.0, total_usd: Some(50.0), spent_usd: Some(55.25) })
        );
        // Dash separator with space stays positive.
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Codex, None, None, None, Some("Credit balance - $42.00"), 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 42.0, total_usd: Some(100.0), spent_usd: Some(58.0) })
        );
        // EUR with comma decimal (prefix & suffix), GBP, JPY.
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Claude, None, None, None, Some("Credit balance\n€12,34"), 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 13.33, total_usd: Some(100.0), spent_usd: Some(86.67) })
        );
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Claude, None, None, None, Some("Credit balance\n1.234,56 €"), 0.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 1333.32, total_usd: None, spent_usd: None })
        );
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Codex, None, None, None, Some("Credit balance\n£100.00"), 200.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 127.0, total_usd: Some(200.0), spent_usd: Some(73.0) })
        );
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Antigravity, None, None, None, Some("Remaining credits\n¥15,000"), 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 100.0, total_usd: Some(100.0), spent_usd: Some(0.0) })
        );
        // Antigravity/Google Cloud structured JSON (Money + promotionalCredits skipping expired grant).
        let gcp_grants = json!({
            "promotionalCredits": [
                {"remainingAmount": {"currencyCode": "USD", "units": "87", "nanos": 500_000_000}, "originalAmount": {"currencyCode": "USD", "units": "100"}, "expirationTime": "2099-01-01T00:00:00Z"},
                {"remainingAmount": {"currencyCode": "USD", "units": "50"}, "originalAmount": {"currencyCode": "USD", "units": "50"}, "expirationTime": "2020-01-01T00:00:00Z"}
            ]
        });
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Antigravity, None, None, Some(&gcp_grants), None, 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 87.5, total_usd: Some(100.0), spent_usd: Some(12.5) })
        );
        let gcp_krw = json!({"remainingCredits": {"currencyCode": "KRW", "units": "145000"}, "totalCredits": {"currencyCode": "KRW", "units": "145000"}});
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Antigravity, None, None, Some(&gcp_krw), None, 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch { remaining_usd: 100.0, total_usd: Some(100.0), spent_usd: Some(0.0) })
        );
    }

    #[tokio::test]
    async fn proxy_gemini_native_and_embeddings_route_auth_and_record_spend() {
        assert_eq!(parse_gemini_native_path("gemini-2.5-flash:generateContent"), Some(("gemini-2.5-flash".into(), "generateContent")));
        assert_eq!(parse_gemini_native_path("models/gemini-embedding-001:embedContent"), Some(("gemini-embedding-001".into(), "embedContent")));
        assert!(parse_gemini_native_path("../v1/secret:generateContent").is_none());
        assert!(parse_gemini_native_path("gemini-2.5-flash:deleteModel").is_none());

        let mut persisted = PersistedStore::default();
        persisted.accounts.push(test_account("codex-1", ProviderKind::Codex, "Pro 200", Some("2026-12-20"), Some("openai_api_credits")));
        persisted.accounts.push(test_account("agy-1", ProviderKind::Antigravity, "Ultra", Some("2026-12-20"), None));
        persisted.api_credit_vaults.insert("codex-1".into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
        persisted.api_credit_vaults.insert("agy-1".into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
        let store = Arc::new(Store::test_fixture(persisted));
        let store_path = store.store_path().to_path_buf();

        let keys = HashMap::from([("codex-1".into(), "sk-proj-synthetic-openai".into()), ("agy-1".into(), "AIzaSySyntheticGemini".into())]);
        let seen = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let seen_cb = seen.clone();
        let mgr = ApiCreditsManager::native_test_fixture(keys, move |req| {
            let url = req.url().to_string();
            let auth = req.headers().get("x-goog-api-key").or_else(|| req.headers().get(header::AUTHORIZATION))
                .and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
            seen_cb.lock().unwrap().push((url.clone(), auth));
            if url.contains(":streamGenerateContent?alt=sse") {
                axum::http::Response::builder().status(200).header("content-type", "text/event-stream")
                    .body("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":1000,\"candidatesTokenCount\":500}}\n\n".to_owned())
                    .unwrap().into()
            } else if url.contains(":generateContent") {
                axum::http::Response::builder().status(200).header("content-type", "application/json")
                    .body(json!({"candidates":[],"usageMetadata":{"promptTokenCount":10000,"candidatesTokenCount":2000}}).to_string())
                    .unwrap().into()
            } else {
                axum::http::Response::builder().status(200).header("content-type", "application/json")
                    .body(json!({"data":[{"embedding":[0.1,0.2]}],"usage":{"prompt_tokens":50000,"total_tokens":50000}}).to_string())
                    .unwrap().into()
            }
        });

        let res_gen = mgr.proxy_gemini_native(store.clone(), ProxyAuth::LocalClient, HeaderMap::new(), "gemini-2.5-flash:generateContent", Bytes::from(r#"{"contents":[]}"#)).await;
        assert_eq!(res_gen.status(), StatusCode::OK);
        assert_eq!(res_gen.headers()["x-nocap-provider"], ProviderKind::Antigravity.display_name());

        let res_stream = mgr.proxy_gemini_native(store.clone(), ProxyAuth::LocalClient, HeaderMap::new(), "gemini-2.5-flash:streamGenerateContent", Bytes::from(r#"{"contents":[]}"#)).await;
        assert_eq!(res_stream.status(), StatusCode::OK);
        let _ = axum::body::to_bytes(res_stream.into_body(), 1024 * 64).await.unwrap();

        let res_oai_emb = mgr.proxy_embeddings(store.clone(), ProxyAuth::LocalClient, HeaderMap::new(), Bytes::from(r#"{"model":"text-embedding-3-small","input":"hello"}"#)).await;
        assert_eq!(res_oai_emb.status(), StatusCode::OK);
        assert_eq!(res_oai_emb.headers()["x-nocap-provider"], ProviderKind::Codex.display_name());

        let res_gem_emb = mgr.proxy_embeddings(store.clone(), ProxyAuth::LocalClient, HeaderMap::new(), Bytes::from(r#"{"model":"gemini-embedding-001","input":"hello"}"#)).await;
        assert_eq!(res_gem_emb.status(), StatusCode::OK);
        assert_eq!(res_gem_emb.headers()["x-nocap-provider"], ProviderKind::Antigravity.display_name());

        // Bad native path -> 404; Claude session token -> 403.
        let res_bad = mgr.proxy_gemini_native(store.clone(), ProxyAuth::LocalClient, HeaderMap::new(), "gemini-2.5-flash:unknownOp", Bytes::from("{}")).await;
        assert_eq!(res_bad.status(), StatusCode::NOT_FOUND);
        let claude_sess = ProxyAuth::ClaudeSession { thread_id: "t".into(), selector: "auto".into() };
        assert_eq!(mgr.proxy_gemini_native(store.clone(), claude_sess.clone(), HeaderMap::new(), "gemini-2.5-flash:generateContent", Bytes::from("{}")).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(mgr.proxy_embeddings(store.clone(), claude_sess, HeaderMap::new(), Bytes::from(r#"{"model":"text-embedding-3-small","input":"x"}"#)).await.status(), StatusCode::FORBIDDEN);

        let recorded = seen.lock().unwrap().clone();
        assert_eq!(recorded, vec![
            (format!("{GEMINI_API_BASE}/v1beta/models/gemini-2.5-flash:generateContent"), "AIzaSySyntheticGemini".into()),
            (format!("{GEMINI_API_BASE}/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"), "AIzaSySyntheticGemini".into()),
            (format!("{OPENAI_API_BASE}/v1/embeddings"), "Bearer sk-proj-synthetic-openai".into()),
            (format!("{GEMINI_API_BASE}/v1beta/openai/embeddings"), "Bearer AIzaSySyntheticGemini".into()),
        ]);
        assert_eq!(mgr.recent_calls().await.len(), 4);
        assert!(mgr.recent_calls().await.iter().all(|c| c.est_cost_usd > 0.0 && c.input_tokens > 0));
        let _ = std::fs::remove_file(store_path);
    }

    /// What a scripted upstream body does once `head` has been delivered.
    #[derive(Clone)]
    enum Tail { Eof, Reset, Stall(Arc<tokio::sync::Notify>) }
    struct ScriptedBody { head: Bytes, tail: Tail }

    impl tokio::io::AsyncRead for ScriptedBody {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            use std::task::Poll;
            let n = self.head.len().min(buf.remaining());
            buf.put_slice(&self.head.split_to(n));
            match &self.tail {
                Tail::Reset if n == 0 => Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into())),
                Tail::Stall(reached) if n == 0 => { reached.notify_one(); Poll::Pending }
                _ => Poll::Ready(Ok(())),
            }
        }
    }

    fn proxy_fixture(
        accounts: &[(&str, ProviderKind, &str)], upstream: impl Fn(reqwest::Request) -> reqwest::Response + Send + Sync + 'static,
    ) -> (Arc<Store>, ApiCreditsManager) {
        let (mut persisted, mut keys) = (PersistedStore::default(), HashMap::new());
        for &(id, provider, plan) in accounts {
            persisted.accounts.push(test_account(id, provider, plan, Some("2026-12-20"), Some(provider_meta(provider).perk_id)));
            persisted.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
            keys.insert(id.into(), "sk-synthetic-upstream-key".into());
        }
        (Arc::new(Store::test_fixture(persisted)), ApiCreditsManager::native_test_fixture(keys, upstream))
    }

    /// One account per provider behind an upstream that answers every call with `200` and a scripted body.
    fn scripted_proxy(head: &str, tail: Tail) -> (Arc<Store>, ApiCreditsManager) {
        let mime = if head.starts_with("data:") { "text/event-stream" } else { "application/json" };
        let head = Bytes::from(head.to_owned());
        proxy_fixture(&[("oai", ProviderKind::Codex, "Pro 200"), ("ant", ProviderKind::Claude, "Max 5x"), ("agy", ProviderKind::Antigravity, "Ultra 20x")], move |_| {
            let body = tower_http::services::fs::AsyncReadBody::with_capacity(ScriptedBody { head: head.clone(), tail: tail.clone() }, 64);
            axum::http::Response::builder().header(header::CONTENT_TYPE, mime).body(reqwest::Body::wrap(body)).unwrap().into()
        })
    }

    async fn send(mgr: &ApiCreditsManager, store: &Arc<Store>, kind: ProxyKind, payload: &Value) -> axum::response::Response {
        let native = matches!(kind, ProxyKind::GeminiNative).then(|| ("gemini-embedding-001".to_owned(), "embedContent"));
        mgr.proxy_dispatch(store.clone(), kind, ProxyAuth::LocalClient, HeaderMap::new(), Bytes::from(payload.to_string()), native).await
    }

    /// `(input tokens, output tokens, USD, status)` of every logged call, after checking the vaults were charged the same.
    async fn billed(store: &Store, mgr: &ApiCreditsManager) -> Vec<(u64, u64, f64, u16)> {
        // Each call is billed in a task of its own. Let them all finish, so that billing twice would show.
        let runtime = tokio::runtime::Handle::current().metrics();
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.num_alive_tasks() > 0 { tokio::time::sleep(Duration::from_millis(1)).await; }
        }).await.expect("billing never finished");
        let (calls, snap) = (mgr.recent_calls().await, store.snapshot_arc().await);
        let charged = snap.api_credit_vaults.values().fold((0, 0.0), |(n, usd), v| (n + v.request_count, usd + v.spent_usd));
        assert_eq!(charged, (calls.len() as u64, calls.iter().map(|c| c.est_cost_usd).sum()));
        let _ = std::fs::remove_file(store.store_path());
        calls.iter().map(|c| (c.input_tokens, c.output_tokens, c.est_cost_usd, c.status)).collect()
    }

    #[tokio::test]
    async fn chat_filter_flushes_an_unfinished_event_before_a_read_error() {
        use futures_util::StreamExt;
        let tail = "data: {\"choices\":[],\"usage\":";
        let head = format!("data: {{\"choices\":[],\"usage\":{{}}}}\n\n{tail}");
        let (store, mgr) = scripted_proxy(&head, Tail::Reset);
        let res = send(&mgr, &store, ProxyKind::OpenAiChat, &json!({"model":"gpt-4o","stream":true})).await;
        let mut stream = res.into_body().into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), tail);
        assert!(stream.next().await.unwrap().is_err());
        assert!(stream.next().await.is_none());
        assert_eq!(billed(&store, &mgr).await.len(), 1);
    }

    #[tokio::test]
    async fn studio_charges_only_accepted_calls_once_even_if_the_reply_is_lost() {
        let chat: StudioRunRequest = serde_json::from_value(json!({
            "model":"claude-sonnet-4-6", "account_id":"ant", "messages":[{"role":"user","content":"x"}]
        })).unwrap();
        let partial = r#"{"usage":{"input_tokens":1200,"output_tokens":300},"content":[{"text":"par"#;
        let (store, mgr) = scripted_proxy(partial, Tail::Reset);
        assert_eq!(mgr.run_studio(&store, chat.clone(), "en").await.unwrap_err().0, StatusCode::BAD_GATEWAY);
        assert_eq!(billed(&store, &mgr).await, [(1200, 300, 0.0081, 502)]);
        assert_eq!(mgr.recent_calls().await[0].source, "studio");

        let stalled = Arc::new(tokio::sync::Notify::new());
        let (store, mgr) = scripted_proxy(r#"{"data":[{"b64_json":"AA"#, Tail::Stall(stalled.clone()));
        let image: StudioRunRequest = serde_json::from_value(json!({
            "mode":"image", "image_quality":"high", "messages":[{"role":"user","content":"x"}]
        })).unwrap();
        let payload = json!({"model":"gpt-image-1","prompt":"x","quality":"high","size":"1024x1024","n":1});
        tokio::select! {
            res = mgr.run_studio(&store, image, "en") => panic!("unexpected reply {res:?}"),
            () = stalled.notified() => {}
        }
        assert_eq!(billed(&store, &mgr).await, [(estimate_sanitized_input_tokens(&payload), 0, 0.167, 499)]);
        assert_eq!(mgr.recent_calls().await[0].source, "studio");

        let (store, mgr) = proxy_fixture(&[("ant", ProviderKind::Claude, "Max 5x")], |_| {
            axum::http::Response::builder().status(400).body(r#"{"error":{"message":"bad request"}}"#).unwrap().into()
        });
        assert!(mgr.run_studio(&store, chat.clone(), "en").await.is_err());
        let candidates = select_candidates(&*store.snapshot_arc().await, Some(ProviderKind::Claude), Some("ant"), Utc::now());
        assert_eq!(candidates.len(), 1);
        let failure = mgr.run_studio_candidates(&store, &candidates, "en", "no key", |_, _, _guard| async {
            Err(CallError::transport("connection failed".into(), true))
        }).await;
        assert_eq!(failure.unwrap_err().0, StatusCode::BAD_GATEWAY);
        assert!(billed(&store, &mgr).await.is_empty());

        let (store, mgr) = scripted_proxy(r#"{"usage":{"input_tokens":1200,"output_tokens":300},"content":[]}"#, Tail::Eof);
        let reply = mgr.run_studio(&store, chat, "en").await.unwrap();
        let item = &reply.results[0];
        assert_eq!((item.input_tokens, item.output_tokens, item.est_cost_usd), (1200, 300, 0.0081));
        assert_eq!(billed(&store, &mgr).await, [(1200, 300, 0.0081, 200)]);
        assert_eq!(mgr.recent_calls().await[0].source, "studio");
    }

    #[tokio::test]
    async fn json_replies_that_break_after_a_2xx_are_billed_once_from_reported_or_estimated_usage() {
        // Tool input is arbitrary JSON, so a nested `usage` must never be billed.
        let look_alike = r#"{"id":"msg_1","content":[{"type":"tool_use","input":{"usage":{"input_tokens":999999}}}]"#;
        let reported = format!(r#"{look_alike},"usage":{{"input_tokens":1200,"output_tokens":300}},"stop_re"#);
        let chat = json!({"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"x".repeat(40_000)}]});
        let images = json!({"model":"gpt-image-1","prompt":"a cat","quality":"high","n":2});
        let (chat_in, image_in) = (estimate_sanitized_input_tokens(&chat), estimate_sanitized_input_tokens(&images));
        let chat_estimate = estimate_cost_usd_usage(ProviderKind::Claude, "claude-sonnet-4-6", ApiUsage { input_tokens: chat_in, ..Default::default() });
        assert!(chat_in >= 10_000 && chat_estimate >= 0.03);
        for (kind, payload, head, expected) in [
            (ProxyKind::AnthropicMessages, &chat, reported.as_str(), vec![(1200, 300, 0.0081, 502)]),
            (ProxyKind::AnthropicMessages, &chat, look_alike, vec![(chat_in, 0, chat_estimate, 502)]),
            (ProxyKind::AnthropicMessages, &chat, "", vec![(chat_in, 0, chat_estimate, 502)]),
            // Two high-quality images were already generated, whatever happened to the download.
            (ProxyKind::OpenAiImages, &images, r#"{"created":1,"data":[{"b64_json":"AAAA"#, vec![(image_in, 0, 0.334, 502)]),
            // Counting tokens is free.
            (ProxyKind::AnthropicCountTokens, &chat, r#"{"input_tok"#, vec![]),
        ] {
            let (store, mgr) = scripted_proxy(head, Tail::Reset);
            let res = send(&mgr, &store, kind, payload).await;
            assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
            let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"]["type"], "nocap_upstream_read_error");
            assert_eq!(billed(&store, &mgr).await, expected, "{kind:?} cut off after {head:?}");
        }
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_mid_reply_is_still_billed_once() {
        let stalled = Arc::new(tokio::sync::Notify::new());
        let (store, mgr) = scripted_proxy(r#"{"usage":{"input_tokens":1200,"output_tokens":300},"content":[{"text":"par"#, Tail::Stall(stalled.clone()));
        let chat = json!({"model":"claude-sonnet-4-6"});
        tokio::select! {
            res = send(&mgr, &store, ProxyKind::AnthropicMessages, &chat) => panic!("replied {}", res.status()),
            () = stalled.notified() => {} // `select!` drops the handler here, like a closed connection.
        }
        assert_eq!(billed(&store, &mgr).await, [(1200, 300, 0.0081, 499)]);

        // A stream is dropped with its response. The two images were asked for all the same.
        let images = json!({"model":"gpt-image-1","prompt":"a cat","quality":"high","n":2,"stream":true});
        let (store, mgr) = scripted_proxy("data: {\"type\":\"image_generation.partial_image\"}\n\n", Tail::Eof);
        drop(send(&mgr, &store, ProxyKind::OpenAiImages, &images).await);
        assert_eq!(billed(&store, &mgr).await, [(estimate_sanitized_input_tokens(&images), 0, 0.334, 200)]);
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_before_the_reply_is_read_is_billed_from_the_request_size() {
        let first = std::sync::atomic::AtomicBool::new(true);
        let (store, mgr) = proxy_fixture(&[("a", ProviderKind::Codex, "Pro 200"), ("b", ProviderKind::Codex, "Pro 200")], move |_| {
            // One account lacks the model, so the other one answers.
            let (status, body) = if first.swap(false, std::sync::atomic::Ordering::Relaxed) { (404, r#"{"error":{"code":"model_not_found"}}"#) } else { (200, r#"{"usage":{"input_tokens":1200}}"#) };
            axum::http::Response::builder().status(status).body(body).unwrap().into()
        });
        let payload = json!({"model":"gpt-5.4","input":"x".repeat(40_000)});
        let tokens = estimate_sanitized_input_tokens(&payload);
        let cost = estimate_cost_usd_usage(ProviderKind::Codex, "gpt-5.4", ApiUsage { input_tokens: tokens, ..Default::default() });
        // Putting the first account on cooldown has to wait for this lock, and the client is gone by then.
        let busy = mgr.cooldowns.read().await;
        assert!(futures_util::FutureExt::now_or_never(send(&mgr, &store, ProxyKind::OpenAiResponses, &payload)).is_none());
        drop(busy);
        assert_eq!(billed(&store, &mgr).await, [(tokens, 0, cost, 499)]);
    }

    #[tokio::test]
    async fn complete_replies_are_billed_from_usage_images_made_or_the_request_size() {
        let text = json!({"model":"claude-sonnet-4-6","content":{"parts":[{"text":"x".repeat(40_000)}]}});
        let images = json!({"model":"gpt-image-1","prompt":"a cat","quality":"high","n":2});
        let (text_in, image_in) = (estimate_sanitized_input_tokens(&text), estimate_sanitized_input_tokens(&images));
        let embed_cost = estimate_cost_usd_usage(ProviderKind::Antigravity, "gemini-embedding-001", ApiUsage { input_tokens: text_in, ..Default::default() });
        assert!(embed_cost >= 0.0015);
        for (kind, payload, reply, expected) in [
            // Gemini's native embedContent answers with the vector alone.
            (ProxyKind::GeminiNative, &text, r#"{"embedding":{"values":[0.1,0.2]}}"#, vec![(text_in, 0, embed_cost, 200)]),
            // The connection can also close early without reporting an error.
            (ProxyKind::AnthropicMessages, &text, r#"{"usage":{"input_tokens":1200,"output_tokens":300},"content":[{"text":"par"#, vec![(1200, 300, 0.0081, 200)]),
            (ProxyKind::OpenAiImages, &images, r#"{"data":[{"b64_json":"AAAA"}]}"#, vec![(image_in, 0, 0.167, 200)]),
            (ProxyKind::OpenAiImages, &images, r#"{"data":[{}],"usage":{"input_tokens":50,"output_tokens":6240,"input_tokens_details":{"text_tokens":50}}}"#, vec![(50, 6240, 0.24985, 200)]),
            (ProxyKind::AnthropicCountTokens, &text, r#"{"input_tokens":10000}"#, vec![]),
        ] {
            let (store, mgr) = scripted_proxy(reply, Tail::Eof);
            let res = send(&mgr, &store, kind, payload).await;
            let quoted = format!("{:.6}", expected.first().map_or(0.0, |call| call.2));
            assert_eq!((res.status(), res.headers()["x-nocap-est-cost-usd"].to_str().unwrap()), (StatusCode::OK, quoted.as_str()));
            assert_eq!(axum::body::to_bytes(res.into_body(), 4096).await.unwrap(), reply);
            assert_eq!(billed(&store, &mgr).await, expected, "{kind:?} replied {reply}");
        }
    }

    #[tokio::test]
    async fn streamed_images_use_the_detailed_image_price_or_the_requested_count() {
        let images = json!({"model":"gpt-image-1","prompt":"x","quality":"high","n":2,"stream":true});
        let completed = json!({"type":"image_generation.completed","usage":{
            "input_tokens":50,"output_tokens":6240,"input_tokens_details":{"text_tokens":50}
        }});
        for (reply, expected) in [
            (format!("data: {completed}\n\ndata: [DONE]\n\n"), (50, 6240, 0.24985, 200)),
            ("data: {\"type\":\"image_generation.completed\"}\n\n".into(), (estimate_sanitized_input_tokens(&images), 0, 0.334, 200)),
        ] {
            let (store, mgr) = scripted_proxy(&reply, Tail::Eof);
            let res = send(&mgr, &store, ProxyKind::OpenAiImages, &images).await;
            assert_eq!(axum::body::to_bytes(res.into_body(), 4096).await.unwrap(), reply.as_str());
            assert_eq!(billed(&store, &mgr).await, [expected]);
        }
    }

    #[test]
    fn partial_json_usage_counts_only_a_whole_top_level_block() {
        let before = r#"{"id":"1","content":[{"text":"안녕 \"usage\":{\"input_tokens\":9}"},{"input":{"usage":{"input_tokens":9}}}],"#;
        for block in [
            r#""usage":{"input_tokens":1200,"output_tokens":300,"cache_read_input_tokens":40}"#,
            r#""usageMetadata":{"promptTokenCount":1200,"candidatesTokenCount":300,"thoughtsTokenCount":5}"#,
        ] {
            let reply = format!(r#"{before}{block},"model":"m"}}"#);
            let complete = extract_json_usage(&serde_json::from_str(&reply).unwrap());
            assert_eq!(complete.input_tokens, 1200);
            for cut in 0..=reply.len() {
                let expected = if cut < before.len() + block.len() { ApiUsage::default() } else { complete };
                assert_eq!(extract_json_usage(&partial_json_usage(&reply.as_bytes()[..cut])), expected, "cut at byte {cut}");
            }
        }
    }

    #[test]
    fn status_response_proxy_urls_follow_server_port() {
        let port = server_port();
        let expected_oai = format!("http://127.0.0.1:{port}/v1");
        let expected_ant = format!("http://127.0.0.1:{port}/v1/anthropic");
        assert_eq!(local_proxy_openai_base(), expected_oai);
        assert_eq!(local_proxy_anthropic_base(), expected_ant);
        let status = build_status_response(&PersistedStore::default(), vec![], "nocap_local_synthetic", Utc::now());
        assert_eq!(status.proxy_openai_base_url, expected_oai);
        assert_eq!(status.proxy_anthropic_base_url, expected_ant);
    }

    #[test]
    fn status_response_debug_redacts_the_proxy_token() {
        let status = build_status_response(&PersistedStore::default(), vec![], "nocap_local_synthetic", Utc::now());
        for shown in [format!("{status:?}"), format!("{status:#?}")] {
            assert!(shown.contains("proxy_token: <redacted 21B>") && !shown.contains("synthetic"), "{shown}");
        }
        // The app itself still receives the token.
        assert_eq!(serde_json::to_value(&status).unwrap()["proxy_token"], "nocap_local_synthetic");
    }

    #[test]
    fn sse_decoder_and_line_drain_handle_bom_split_crlf_and_unspaced_colons() {
        let mut dec = SseEventDecoder::default();
        let mut out = Vec::new();
        for part in ["\u{feff}event:message\r".as_bytes(), b"\ndata: hello\r\ndata:world\n\n"] {
            let mut slice = part;
            while let Some(ev) = dec.next(&mut slice).unwrap() {
                out.push(ev);
            }
        }
        dec.finish().unwrap();
        assert_eq!(out, vec![(Some("message".into()), "hello\nworld".into())]);

        let mut buf = Vec::new();
        let mut drained = Vec::new();
        drain_complete_lines(&mut buf, b"line-a\npar", |s| drained.push(s.to_owned()));
        drain_complete_lines(&mut buf, b"tial-b\ntail", |s| drained.push(s.to_owned()));
        assert_eq!(drained, vec!["line-a\n", "partial-b\n"]);
        assert_eq!(buf, b"tail");
    }
}
