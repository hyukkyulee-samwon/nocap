//! macOS Keychain-backed API credit vault, expiry-first Cook Order router,
//! billing-cycle spend tracker, live multi-provider Studio runner, and
//! localhost-only authenticated auto-rotating OpenAI/Anthropic proxy (`/v1/*`).
//!
//! Security invariants:
//! - Raw API keys live ONLY in macOS Keychain (`nocap-api-credit-key`) and an in-memory cache.
//! - `store.json`, dashboard responses, logs, and errors NEVER contain raw keys.
//! - Keychain writes pass hex-encoded secrets over `security -i` stdin (never CLI argv) and
//!   perform read-back verification under the Keychain lock.
//! - Google API keys travel in `x-goog-api-key` / `Authorization` headers (never URL query params).
//! - `/v1/*` and `/api/api-credits/*` routes are mounted ONLY on the localhost router.
//! - `/v1/*` requires a per-install 256-bit local proxy token or an ephemeral Claude session token,
//!   rejects browser `Origin`/`Sec-Fetch-Site` headers, and enforces `application/json` on POST.
//! - Claude Unified Sessions (`claude -p`) in API Credit Mode NEVER receive raw Anthropic keys in
//!   subprocess env; they receive a revocable session-scoped proxy token targeting `127.0.0.1:4747`.

use crate::{models::*, perks, store::Store};
use axum::{
    Json,
    body::{Body, Bytes},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, RwLock, mpsc::UnboundedSender};
use uuid::Uuid;

pub const KEYCHAIN_SERVICE: &str = "nocap-api-credit-key";
pub const ADMIN_KEYCHAIN_SERVICE: &str = "nocap-api-credit-admin-key";
const MAX_RECENT_CALLS: usize = 40;
const MAX_SSE_LINE_BUF_BYTES: usize = 8 * 1024 * 1024;
const NEGATIVE_KEYCHAIN_CACHE_TTL: Duration = Duration::from_secs(300);
const OPENAI_API_BASE: &str = "https://api.openai.com";
const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com";
const UNSUPPORTED_ACCOUNT_COOLDOWN: Duration = Duration::from_secs(600);
const ANTHROPIC_VERSION: &str = "2023-06-01";
pub const LOCAL_PROXY_OPENAI_BASE: &str = "http://127.0.0.1:4747/v1";
pub const LOCAL_PROXY_ANTHROPIC_BASE: &str = "http://127.0.0.1:4747/v1/anthropic";

#[derive(Debug, Clone)]
pub enum ProxyAuth {
    /// Standard local CLI / SDK / external app authenticated with the per-install proxy token.
    LocalClient,
    /// Ephemeral session token minted for a specific `nocap` Claude Unified Session (`claude -p`).
    ClaudeSession { thread_id: String, selector: String },
}

#[derive(Debug, Clone)]
struct SessionProxyGrant {
    thread_id: String,
    selector: String,
}

pub type ClaudeRouteHook = Arc<dyn Fn(String, String, String, usize) + Send + Sync>;

#[derive(Clone)]
pub struct ApiCreditsManager {
    cache: Arc<RwLock<HashMap<String, String>>>,
    /// Short negative cache when macOS Keychain access fails/is denied, preventing prompt storms.
    keychain_fail_cache: Arc<RwLock<HashMap<String, Instant>>>,
    /// In-memory cache of optional organization Admin API Keys (never persisted outside macOS Keychain).
    admin_cache: Arc<RwLock<HashMap<String, String>>>,
    admin_keychain_fail_cache: Arc<RwLock<HashMap<String, Instant>>>,
    /// Temporary per-account rate-limit / transient auth cooldowns (in-memory, never permanently marks cycle exhausted).
    cooldowns: Arc<RwLock<HashMap<String, Instant>>>,
    /// Ephemeral session-scoped tokens for Claude Unified Sessions (`token -> grant`).
    /// Uses `std::sync::RwLock` so revocation is strictly synchronous and ordered before any relaunch mint.
    session_tokens: Arc<std::sync::RwLock<HashMap<String, SessionProxyGrant>>>,
    claude_route_hook: Arc<std::sync::Mutex<Option<ClaudeRouteHook>>>,
    proxy_token: Arc<String>,
    keychain_lock: Arc<Mutex<()>>,
    /// Serializes local API key discovery scans so concurrent clicks never stack outbound checks.
    discovery_lock: Arc<Mutex<()>>,
    recent_calls: Arc<RwLock<VecDeque<RecentApiCall>>>,
    /// Standard client for `/models` verification & Studio calls (redirect disabled).
    http: reqwest::Client,
    /// Streaming proxy client: NO total timeout (uses idle `read_timeout` only) + redirect disabled.
    proxy_http: reqwest::Client,
    #[cfg(test)]
    native_fixture: Option<Arc<dyn Fn(reqwest::Request) -> reqwest::Response + Send + Sync>>,
}

impl Default for ApiCreditsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiCreditsManager {
    pub fn new() -> Self {
        let token = load_or_create_proxy_token();
        Self::with_proxy_token(token)
    }

    pub fn with_proxy_token(token: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(180))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("nocap/1.7")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let proxy_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("nocap/1.7")
            .build()
            .expect("initialize non-redirecting streaming HTTP client");
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            keychain_fail_cache: Arc::new(RwLock::new(HashMap::new())),
            admin_cache: Arc::new(RwLock::new(HashMap::new())),
            admin_keychain_fail_cache: Arc::new(RwLock::new(HashMap::new())),
            cooldowns: Arc::new(RwLock::new(HashMap::new())),
            session_tokens: Arc::new(std::sync::RwLock::new(HashMap::new())),
            claude_route_hook: Arc::new(std::sync::Mutex::new(None)),
            proxy_token: Arc::new(token),
            keychain_lock: Arc::new(Mutex::new(())),
            discovery_lock: Arc::new(Mutex::new(())),
            recent_calls: Arc::new(RwLock::new(VecDeque::with_capacity(MAX_RECENT_CALLS))),
            http,
            proxy_http,
            #[cfg(test)]
            native_fixture: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn native_test_fixture(
        keys: HashMap<String, String>,
        upstream: impl Fn(reqwest::Request) -> reqwest::Response + Send + Sync + 'static,
    ) -> Self {
        let mut manager = Self::with_proxy_token("synthetic".into());
        manager.cache = Arc::new(RwLock::new(keys));
        manager.native_fixture = Some(Arc::new(upstream));
        manager
    }

    pub fn proxy_token(&self) -> &str {
        self.proxy_token.as_str()
    }

    /// Mint a revocable 244-bit ephemeral proxy token scoped to a single Claude harness thread.
    /// Any previously minted token for the same `thread_id` is revoked synchronously first.
    pub fn mint_session_proxy_token(&self, thread_id: &str, selector: &str) -> String {
        let token = format!(
            "nocap_sess_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let mut map = self
            .session_tokens
            .write()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, grant| grant.thread_id != thread_id);
        map.insert(
            token.clone(),
            SessionProxyGrant {
                thread_id: thread_id.to_owned(),
                selector: selector.to_owned(),
            },
        );
        token
    }

    /// Revoke this exact grant. A later grant for the same thread stays valid.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "Public session harness entry point")
    )]
    pub fn revoke_session_proxy_token(&self, token: &str) {
        self.session_tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }

    /// Notify the harness when a session request has been accepted by a Claude account.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "Public session harness entry point")
    )]
    pub fn set_claude_route_hook(&self, hook: ClaudeRouteHook) {
        *self
            .claude_route_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Synchronously revoke all ephemeral proxy tokens owned by `thread_id`.
    pub fn revoke_session_proxy_tokens(&self, thread_id: &str) {
        let mut map = self
            .session_tokens
            .write()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(|_, grant| grant.thread_id != thread_id);
    }

    /// Authenticate a caller presenting a Bearer or `x-api-key` token against either the
    /// per-install local proxy token or a live Claude session proxy token (constant-time).
    pub fn authenticate_proxy_token(&self, presented: &str) -> Option<ProxyAuth> {
        let candidate = presented.trim();
        if candidate.is_empty() {
            return None;
        }
        if constant_time_eq(candidate.as_bytes(), self.proxy_token.as_bytes()) {
            return Some(ProxyAuth::LocalClient);
        }
        let map = self
            .session_tokens
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut matched = None;
        for (tok, grant) in map.iter() {
            if constant_time_eq(candidate.as_bytes(), tok.as_bytes()) {
                matched = Some(ProxyAuth::ClaudeSession {
                    thread_id: grant.thread_id.clone(),
                    selector: grant.selector.clone(),
                });
            }
        }
        matched
    }

    pub async fn is_in_cooldown(&self, account_id: &str) -> bool {
        let map = self.cooldowns.read().await;
        map.get(account_id).is_some_and(|until| *until > Instant::now())
    }

    pub async fn set_cooldown(&self, account_id: &str, dur: Duration) {
        let until = Instant::now() + dur;
        self.cooldowns
            .write()
            .await
            .insert(account_id.to_owned(), until);
    }

    pub async fn clear_cooldown(&self, account_id: &str) {
        self.cooldowns.write().await.remove(account_id);
    }

    /// Save a live-verified API key into macOS Keychain, update store metadata, and auto-link its perk.
    pub async fn persist_verified_key(
        &self,
        store: &Store,
        account_id: &str,
        provider: ProviderKind,
        raw_key: &str,
        verified_models: Vec<String>,
    ) -> Result<String, String> {
        let hint = self.save_key(account_id, raw_key).await?;
        let snapshot = store.snapshot().await;
        let now = Utc::now();
        let cycle = snapshot
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .map(|a| current_cycle_key(a, &snapshot, now))
            .unwrap_or_else(|| now.format("%Y-%m").to_string());
        store
            .update_api_credit_vault(account_id, |slot| {
                let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
                meta.has_key = true;
                meta.key_hint = Some(hint.clone());
                meta.verified_at = Some(now);
                meta.last_error = None;
                meta.exhausted_cycle_key = None;
                if meta.cycle_key.is_none() {
                    meta.cycle_key = Some(cycle.clone());
                }
                meta.verified_models = verified_models.clone();
            })
            .await?;
        let api_perk_id = match provider {
            ProviderKind::Codex => "openai_api_credits",
            ProviderKind::Claude => "claude_api_credits",
            ProviderKind::Antigravity => "google_api_credits",
        };
        let tz = perks::detect_host_iana_tz();
        let default_country = snapshot.default_country.clone();
        let _ = store
            .update_account_if_changed(account_id, |a| {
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
        Ok(hint)
    }

    /// Discover existing valid OpenAI / Anthropic / Google API keys from allowlisted env vars &
    /// shell profile assignments (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`,
    /// `GOOGLE_API_KEY`) and import strictly unambiguous single-account matches after verification.
    pub async fn discover_local_api_keys(&self, store: &Store) -> LocalKeyDiscoveryResult {
        const MAX_CANDIDATES_PER_PROVIDER: usize = 3;
        const OVERALL_DEADLINE: Duration = Duration::from_secs(30);

        let _guard = self.discovery_lock.lock().await;
        let deadline = Instant::now() + OVERALL_DEADLINE;
        let mut by_provider: HashMap<ProviderKind, Vec<String>> = HashMap::new();
        let mut push_candidate = |p: ProviderKind, raw: &str| {
            let list = by_provider.entry(p).or_default();
            // Keep up to MAX+1 so len() > 1 ambiguity is preserved while bounding work.
            if list.len() >= MAX_CANDIDATES_PER_PROVIDER + 1 {
                return;
            }
            if let Some(key) = validate_discovered_key_for_provider(p, raw)
                && !list.contains(&key)
            {
                list.push(key);
            }
        };

        // 1. Allowlisted process environment variables only
        //    N-1: if OPENAI_BASE_URL / OPENAI_API_BASE points to a non-OpenAI third-party host,
        //    skip Codex env discovery so a third-party OpenAI-compatible `sk-` key isn't sent to OpenAI.
        let openai_third_party_base = ["OPENAI_BASE_URL", "OPENAI_API_BASE"].iter().any(|var| {
            std::env::var(var).ok().is_some_and(|raw| is_third_party_openai_base_url(&raw))
        });
        for (env_name, provider) in [
            ("OPENAI_API_KEY", ProviderKind::Codex),
            ("ANTHROPIC_API_KEY", ProviderKind::Claude),
            ("GEMINI_API_KEY", ProviderKind::Antigravity),
            ("GOOGLE_API_KEY", ProviderKind::Antigravity),
        ] {
            if provider == ProviderKind::Codex && openai_third_party_base {
                continue;
            }
            if let Ok(val) = std::env::var(env_name) {
                push_candidate(provider, &val);
            }
        }

        // 2. Shell profile assignments parsed off the async runtime with pre-open is_file check
        //    (avoids blocking on FIFOs), post-open fstat + take cap (avoids TOCTOU), and 5s timeout.
        let profile_scan = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(|| {
                use std::io::Read;
                const MAX_PROFILE_BYTES: u64 = 262_144;
                let mut found = Vec::new();
                let mut saw_third_party_openai_base = false;
                let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
                    return (found, saw_third_party_openai_base);
                };
                for rel in [".zshrc", ".zprofile", ".bashrc", ".bash_profile", ".env"] {
                    let path = home.join(rel);
                    // Pre-check metadata so we never block in open(2) on a FIFO/named pipe.
                    let Ok(pre_meta) = std::fs::metadata(&path) else {
                        continue;
                    };
                    if !pre_meta.is_file() || pre_meta.len() > MAX_PROFILE_BYTES {
                        continue;
                    }
                    let Ok(file) = std::fs::File::open(&path) else {
                        continue;
                    };
                    let Ok(meta) = file.metadata() else {
                        continue;
                    };
                    if !meta.is_file() {
                        continue;
                    }
                    let mut buf = Vec::new();
                    if file.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut buf).is_err() {
                        continue;
                    }
                    if (buf.len() as u64) > MAX_PROFILE_BYTES {
                        continue;
                    }
                    let Ok(text) = String::from_utf8(buf) else {
                        continue;
                    };
                    for line in text.lines() {
                        if line_sets_third_party_openai_base(line) {
                            saw_third_party_openai_base = true;
                        }
                        if let Some(pair) = parse_shell_profile_api_key_line(line) {
                            found.push(pair);
                        }
                    }
                }
                (found, saw_third_party_openai_base)
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();

        let (profile_matches, profile_third_party_openai_base) = profile_scan;
        let skip_codex_for_third_party_base =
            openai_third_party_base || profile_third_party_openai_base;
        for (provider, key) in profile_matches {
            if provider == ProviderKind::Codex && skip_codex_for_third_party_base {
                continue;
            }
            push_candidate(provider, &key);
        }
        if skip_codex_for_third_party_base {
            by_provider.remove(&ProviderKind::Codex);
        }

        let snapshot = store.snapshot().await;
        let pool = build_credit_pool(&snapshot, Utc::now());

        let mut imported = 0usize;
        let mut skipped_ambiguous = 0usize;
        let mut scanned_candidates = 0usize;

        for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
            let candidates = by_provider.remove(&provider).unwrap_or_default();
            if candidates.is_empty() {
                continue;
            }
            let total_enabled_for_provider = snapshot
                .accounts
                .iter()
                .filter(|a| a.enabled && a.provider == provider)
                .count();
            // Fail-closed across ALL accounts (including disabled accounts): if ANY account for
            // this provider already has a vault key, never guess/import into another account.
            let any_existing_key = snapshot.accounts.iter().any(|a| {
                a.provider == provider
                    && snapshot
                        .api_credit_vaults
                        .get(&a.id)
                        .is_some_and(|v| v.has_key)
            });
            scanned_candidates += candidates.len().min(MAX_CANDIDATES_PER_PROVIDER);
            if any_existing_key {
                if total_enabled_for_provider > 1
                    && pool
                        .iter()
                        .any(|a| a.provider == provider && !a.has_key && a.monthly_allowance_usd > 0.0)
                {
                    skipped_ambiguous += candidates.len().min(MAX_CANDIDATES_PER_PROVIDER);
                }
                continue;
            }
            match pick_discovery_target(&pool, total_enabled_for_provider, provider, candidates.len())
            {
                DiscoveryTarget::Selected(acc) => {
                    let Some(key) = candidates.into_iter().next() else {
                        continue;
                    };
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    if let Ok(Ok(models)) =
                        tokio::time::timeout(remaining, self.verify_key(provider, &key)).await
                    {
                        // N-2: Re-check after verification in case a manual save occurred concurrently.
                        let fresh = store.snapshot().await;
                        let still_clear = !fresh.accounts.iter().any(|a| {
                            a.provider == provider
                                && fresh.api_credit_vaults.get(&a.id).is_some_and(|v| v.has_key)
                        });
                        if still_clear
                            && self
                                .persist_verified_key(store, &acc.account_id, provider, &key, models)
                                .await
                                .is_ok()
                        {
                            imported += 1;
                        }
                    }
                }
                DiscoveryTarget::Ambiguous => {
                    skipped_ambiguous += candidates.len().min(MAX_CANDIDATES_PER_PROVIDER);
                }
                DiscoveryTarget::NoTarget => {}
            }
        }

        LocalKeyDiscoveryResult {
            imported,
            scanned_candidates,
            skipped_ambiguous,
        }
    }

    pub async fn save_key(&self, account_id: &str, raw_key: &str) -> Result<String, String> {
        let trimmed = raw_key.trim();
        validate_account_key_id(account_id)?;
        validate_raw_key_shape(trimmed)?;
        let line = build_keychain_add_line(account_id, trimmed)?;
        #[cfg(target_os = "macos")]
        {
            let _guard = self.keychain_lock.lock().await;
            write_keychain_line(&line).await?;
            // Read-back verification ensures `security -i` actually persisted the secret.
            let stored = read_keychain_secret(account_id).await?;
            if stored.as_deref() != Some(trimmed) {
                return Err(
                    "macOS Keychain 저장 후 검증에 실패했습니다. Keychain 접근 권한을 확인해 주세요."
                        .into(),
                );
            }
            self.cache
                .write()
                .await
                .insert(account_id.to_owned(), trimmed.to_owned());
            self.keychain_fail_cache.write().await.remove(account_id);
            self.cooldowns.write().await.remove(account_id);
            Ok(mask_api_key(trimmed))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = line;
            Err("API 키 안전 저장소는 현재 macOS Keychain에서만 지원됩니다.".into())
        }
    }

    pub async fn load_key(&self, account_id: &str) -> Result<Option<String>, String> {
        validate_account_key_id(account_id)?;
        #[cfg(test)]
        if self.native_fixture.is_some() {
            return Ok(self.cache.read().await.get(account_id).cloned());
        }
        if let Some(hit) = self.cache.read().await.get(account_id).cloned() {
            return Ok(Some(hit));
        }
        if self
            .keychain_fail_cache
            .read()
            .await
            .get(account_id)
            .is_some_and(|until| *until > Instant::now())
        {
            return Err("최근 macOS Keychain 접근이 거부되었거나 실패했습니다. 잠시 후 다시 시도해 주세요.".into());
        }
        #[cfg(target_os = "macos")]
        {
            let _guard = self.keychain_lock.lock().await;
            // Re-check caches after acquiring lock.
            if let Some(hit) = self.cache.read().await.get(account_id).cloned() {
                return Ok(Some(hit));
            }
            if self
                .keychain_fail_cache
                .read()
                .await
                .get(account_id)
                .is_some_and(|until| *until > Instant::now())
            {
                return Err("최근 macOS Keychain 접근이 거부되었거나 실패했습니다. 잠시 후 다시 시도해 주세요.".into());
            }
            match read_keychain_secret(account_id).await {
                Ok(Some(secret)) => {
                    self.cache
                        .write()
                        .await
                        .insert(account_id.to_owned(), secret.clone());
                    self.keychain_fail_cache.write().await.remove(account_id);
                    return Ok(Some(secret));
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.keychain_fail_cache
                        .write()
                        .await
                        .insert(account_id.to_owned(), Instant::now() + NEGATIVE_KEYCHAIN_CACHE_TTL);
                    return Err(e);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        Ok(None)
    }

    pub async fn delete_key(&self, account_id: &str) -> Result<(), String> {
        if validate_account_key_id(account_id).is_err() {
            self.cache.write().await.remove(account_id);
            return Ok(());
        }
        let _guard = self.keychain_lock.lock().await;
        #[cfg(target_os = "macos")]
        {
            delete_keychain_secret(account_id).await?;
        }
        self.cache.write().await.remove(account_id);
        self.keychain_fail_cache.write().await.remove(account_id);
        self.cooldowns.write().await.remove(account_id);
        Ok(())
    }

    pub async fn save_admin_key(&self, account_id: &str, raw_key: &str) -> Result<String, String> {
        let trimmed = raw_key.trim();
        validate_account_key_id(account_id)?;
        validate_raw_key_shape(trimmed)?;
        let line = build_keychain_add_line_for_service(ADMIN_KEYCHAIN_SERVICE, account_id, trimmed)?;
        #[cfg(target_os = "macos")]
        {
            let _guard = self.keychain_lock.lock().await;
            write_keychain_line(&line).await?;
            let stored = read_keychain_secret_for_service(ADMIN_KEYCHAIN_SERVICE, account_id).await?;
            if stored.as_deref() != Some(trimmed) {
                return Err(
                    "macOS Keychain Admin 키 저장 후 검증에 실패했습니다. Keychain 접근 권한을 확인해 주세요."
                        .into(),
                );
            }
            self.admin_cache
                .write()
                .await
                .insert(account_id.to_owned(), trimmed.to_owned());
            self.admin_keychain_fail_cache.write().await.remove(account_id);
            Ok(mask_api_key(trimmed))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = line;
            Err("Admin API 키 안전 저장소는 현재 macOS Keychain에서만 지원됩니다.".into())
        }
    }

    pub async fn load_admin_key(&self, account_id: &str) -> Result<Option<String>, String> {
        validate_account_key_id(account_id)?;
        #[cfg(test)]
        if self.native_fixture.is_some() {
            return Ok(self.admin_cache.read().await.get(account_id).cloned());
        }
        if let Some(hit) = self.admin_cache.read().await.get(account_id).cloned() {
            return Ok(Some(hit));
        }
        if self
            .admin_keychain_fail_cache
            .read()
            .await
            .get(account_id)
            .is_some_and(|until| *until > Instant::now())
        {
            return Err("최근 macOS Keychain 접근이 거부되었거나 실패했습니다. 잠시 후 다시 시도해 주세요.".into());
        }
        #[cfg(target_os = "macos")]
        {
            let _guard = self.keychain_lock.lock().await;
            if let Some(hit) = self.admin_cache.read().await.get(account_id).cloned() {
                return Ok(Some(hit));
            }
            match read_keychain_secret_for_service(ADMIN_KEYCHAIN_SERVICE, account_id).await {
                Ok(Some(secret)) => {
                    self.admin_cache
                        .write()
                        .await
                        .insert(account_id.to_owned(), secret.clone());
                    self.admin_keychain_fail_cache.write().await.remove(account_id);
                    return Ok(Some(secret));
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.admin_keychain_fail_cache
                        .write()
                        .await
                        .insert(account_id.to_owned(), Instant::now() + NEGATIVE_KEYCHAIN_CACHE_TTL);
                    return Err(e);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        Ok(None)
    }

    pub async fn delete_admin_key(&self, account_id: &str) -> Result<(), String> {
        if validate_account_key_id(account_id).is_err() {
            self.admin_cache.write().await.remove(account_id);
            return Ok(());
        }
        let _guard = self.keychain_lock.lock().await;
        #[cfg(target_os = "macos")]
        {
            delete_keychain_secret_for_service(ADMIN_KEYCHAIN_SERVICE, account_id).await?;
        }
        self.admin_cache.write().await.remove(account_id);
        self.admin_keychain_fail_cache.write().await.remove(account_id);
        Ok(())
    }

    /// Live-verifies an OpenAI (`sk-admin-...`) or Anthropic (`sk-ant-admin...`) Admin API Key
    /// against the provider's official Costs API, saves it to macOS Keychain, and records live spend.
    pub async fn persist_verified_admin_key(
        &self,
        store: &Store,
        account_id: &str,
        raw_key: &str,
    ) -> Result<(String, f64), String> {
        let snapshot = store.snapshot().await;
        let acc = snapshot
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .cloned()
            .ok_or_else(|| "계정을 찾을 수 없습니다.".to_owned())?;
        let trimmed = validate_admin_key_for_provider(acc.provider, raw_key)?;
        let now = Utc::now();
        let (cycle, start_utc, end_utc) = active_cycle_bounds(&acc, &snapshot, now);
        let live_spent = self
            .fetch_admin_cycle_costs(acc.provider, trimmed, start_utc, end_utc)
            .await?;
        let hint = self.save_admin_key(account_id, trimmed).await?;
        store
            .update_api_credit_vault(account_id, |slot| {
                let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
                meta.has_admin_key = true;
                meta.admin_key_hint = Some(hint.clone());
                apply_admin_spend_to_meta(meta, live_spent, &cycle, now);
            })
            .await?;
        Ok((hint, live_spent))
    }

    /// Removes the account's Admin API Key from Keychain and clears admin-sourced live metadata.
    pub async fn remove_admin_key(&self, store: &Store, account_id: &str) -> Result<(), String> {
        self.delete_admin_key(account_id).await?;
        store
            .update_api_credit_vault(account_id, |slot| {
                if let Some(meta) = slot.as_mut() {
                    meta.has_admin_key = false;
                    meta.admin_key_hint = None;
                    meta.live_sync_error = None;
                    if meta.live_balance_source.as_deref() == Some("admin_api") {
                        meta.live_spent_usd = None;
                        meta.live_balance_source = None;
                        meta.live_synced_at = None;
                        meta.live_cycle_key = None;
                        meta.live_baseline_local_spent_usd = 0.0;
                    }
                }
            })
            .await
    }

    /// Queries the official OpenAI / Anthropic Costs API for a single account with a stored Admin Key.
    pub async fn sync_account_admin_costs(
        &self,
        store: &Store,
        account_id: &str,
    ) -> Result<f64, String> {
        let snapshot = store.snapshot().await;
        let acc = snapshot
            .accounts
            .iter()
            .find(|a| a.id == account_id && a.enabled)
            .cloned()
            .ok_or_else(|| "계정을 찾을 수 없습니다.".to_owned())?;
        if !matches!(acc.provider, ProviderKind::Codex | ProviderKind::Claude) {
            return Err(
                "이 서비스는 공식 Admin API 비용 조회를 지원하지 않습니다. 웹 콘솔 잔액 동기화를 사용해 주세요."
                    .into(),
            );
        }
        let Some(admin_key) = self.load_admin_key(account_id).await? else {
            return Err("등록된 Admin API 키가 없습니다.".into());
        };
        let now = Utc::now();
        let (cycle, start_utc, end_utc) = active_cycle_bounds(&acc, &snapshot, now);
        match self
            .fetch_admin_cycle_costs(acc.provider, &admin_key, start_utc, end_utc)
            .await
        {
            Ok(live_spent) => {
                let _ = store
                    .update_api_credit_vault(account_id, |slot| {
                        let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
                        apply_admin_spend_to_meta(meta, live_spent, &cycle, now);
                    })
                    .await;
                Ok(live_spent)
            }
            Err(err) => {
                let _ = store
                    .update_api_credit_vault(account_id, |slot| {
                        if let Some(meta) = slot.as_mut() {
                            meta.live_sync_error = Some(err.clone());
                        }
                    })
                    .await;
                Err(err)
            }
        }
    }

    /// Background/manual batch refresh of all enabled OpenAI & Claude accounts with an Admin Key.
    /// Returns `(synced_count, error_count)`.
    pub async fn sync_all_admin_costs(&self, store: &Store) -> (usize, usize) {
        let snapshot = store.snapshot().await;
        let targets: Vec<String> = snapshot
            .accounts
            .iter()
            .filter(|a| {
                a.enabled
                    && matches!(a.provider, ProviderKind::Codex | ProviderKind::Claude)
                    && snapshot
                        .api_credit_vaults
                        .get(&a.id)
                        .is_some_and(|m| m.has_admin_key)
            })
            .map(|a| a.id.clone())
            .collect();
        let mut ok_count = 0usize;
        let mut err_count = 0usize;
        for id in targets {
            match self.sync_account_admin_costs(store, &id).await {
                Ok(_) => ok_count += 1,
                Err(err) => {
                    tracing::warn!("Admin API costs sync failed for {id}: {err}");
                    err_count += 1;
                }
            }
        }
        (ok_count, err_count)
    }

    async fn fetch_admin_cycle_costs(
        &self,
        provider: ProviderKind,
        admin_key: &str,
        start_utc: DateTime<Utc>,
        end_utc: DateTime<Utc>,
    ) -> Result<f64, String> {
        match provider {
            ProviderKind::Codex => {
                fetch_openai_admin_costs(&self.http, admin_key, start_utc, end_utc).await
            }
            ProviderKind::Claude => {
                fetch_anthropic_admin_costs(&self.http, admin_key, start_utc, end_utc).await
            }
            ProviderKind::Antigravity => {
                Err("Google AI Studio는 Admin API 비용 조회를 지원하지 않습니다.".into())
            }
        }
    }

    pub async fn record_recent_call(&self, call: RecentApiCall) {
        let mut ring = self.recent_calls.write().await;
        if ring.len() >= MAX_RECENT_CALLS {
            ring.pop_back();
        }
        ring.push_front(call);
    }

    pub async fn recent_calls(&self) -> Vec<RecentApiCall> {
        self.recent_calls.read().await.iter().cloned().collect()
    }

    /// Verify a usable Claude API key exists for `nocap` Unified Sessions (`claude -p` API Credit Mode)
    /// and mint an ephemeral session-scoped proxy token so the raw Anthropic key never enters subprocess env.
    pub async fn prepare_claude_harness_session(
        &self,
        store: &Store,
        thread_id: &str,
        selector: &str,
    ) -> Result<(String, String, String), String> {
        let snapshot = store.snapshot().await;
        let explicit = (selector != "auto").then_some(selector);
        let candidates = select_candidates(
            &snapshot,
            Some(ProviderKind::Claude),
            explicit,
            Utc::now(),
        );
        if candidates.is_empty() {
            return Err(if explicit.is_some() {
                "선택한 Claude 계정에 등록된 API 키가 없거나 비활성 상태입니다.".into()
            } else {
                "Keychain에 등록된 사용 가능한 Claude API 키가 없습니다. 혜택 모달 또는 API 스튜디오에서 먼저 등록해 주세요.".into()
            });
        }
        for c in candidates {
            if let Ok(Some(_key)) = self.load_key(&c.account_id).await {
                let session_token = self.mint_session_proxy_token(thread_id, selector);
                return Ok((
                    c.account_id,
                    session_token,
                    LOCAL_PROXY_ANTHROPIC_BASE.to_owned(),
                ));
            }
        }
        Err("macOS Keychain에서 Claude API 키를 읽지 못했습니다. 키를 다시 등록해 주세요.".into())
    }

    /// Live verification against each provider's `/models` endpoint.
    pub async fn verify_key(
        &self,
        provider: ProviderKind,
        raw_key: &str,
    ) -> Result<Vec<String>, String> {
        let trimmed = raw_key.trim();
        validate_key_for_provider(provider, trimmed)?;
        let req = match provider {
            ProviderKind::Codex => self
                .http
                .get(format!("{OPENAI_API_BASE}/v1/models"))
                .bearer_auth(trimmed),
            ProviderKind::Claude => self
                .http
                .get(format!("{ANTHROPIC_API_BASE}/v1/models"))
                .header("x-api-key", trimmed)
                .header("anthropic-version", ANTHROPIC_VERSION),
            ProviderKind::Antigravity => self
                .http
                .get(format!("{GEMINI_API_BASE}/v1beta/models?pageSize=1000"))
                .header("x-goog-api-key", trimmed),
        };
        let resp = req
            .timeout(Duration::from_secs(18))
            .send()
            .await
            .map_err(|e| format!("연결 실패: {}", scrub_secret(&e.to_string(), trimmed)))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("응답 읽기 실패: {}", scrub_secret(&e.to_string(), trimmed)))?;
        if !status.is_success() {
            let msg = extract_error_message(&text);
            return Err(scrub_secret(
                &format!("인증 실패 (HTTP {}): {}", status.as_u16(), msg),
                trimmed,
            ));
        }
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok(extract_curated_models(provider, &body))
    }

    /// Record spend & token usage into `store.api_credit_vaults` (auto-resetting on new cycle).
    /// Never resurrects a deleted vault entry.
    pub async fn record_spend(
        &self,
        store: &Store,
        account_id: &str,
        provider: ProviderKind,
        source: &str,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        est_cost_usd: f64,
        latency_ms: u64,
        status: u16,
        failovers: usize,
    ) {
        let at = Utc::now();
        let snapshot = store.snapshot().await;
        let Some(acc) = snapshot.accounts.iter().find(|a| a.id == account_id) else {
            return;
        };
        let cycle = current_cycle_key(acc, &snapshot, at);
        let previous = snapshot
            .api_credit_vaults
            .get(account_id)
            .and_then(|m| m.cycle_key.as_deref());
        let call = RecentApiCall {
            id: Uuid::new_v4().to_string(),
            at,
            source: source.to_owned(),
            provider,
            account_id: account_id.to_owned(),
            account_label: format!(
                "{} · {}",
                provider.display_name(),
                acc.plan.as_deref().unwrap_or("API")
            ),
            model: model.to_owned(),
            input_tokens,
            output_tokens,
            est_cost_usd: if est_cost_usd.is_finite() {
                est_cost_usd.max(0.0)
            } else {
                0.0
            },
            latency_ms,
            status,
            failovers,
        };
        let _ = self.record_spend_entry(store, call, &cycle, previous).await;
    }

    async fn record_spend_entry(
        &self,
        store: &Store,
        call: RecentApiCall,
        cycle: &str,
        previous: Option<&str>,
    ) -> Result<(), String> {
        let recorded = store
            .update_api_credit_vault(&call.account_id, |slot| {
                let Some(meta) = slot.as_mut() else { return };
                if meta.cycle_key.as_deref() != Some(cycle) {
                    // A later request may already have rolled the ledger forward.
                    if meta.cycle_key.as_deref() != previous {
                        return;
                    }
                    meta.cycle_key = Some(cycle.to_owned());
                    meta.spent_usd = 0.0;
                    meta.request_count = 0;
                    meta.input_tokens = 0;
                    meta.output_tokens = 0;
                    if meta.exhausted_cycle_key.as_deref() != Some(cycle) {
                        meta.exhausted_cycle_key = None;
                    }
                }
                meta.request_count = meta.request_count.saturating_add(1);
                call.add_usage_to(meta);
                meta.last_error = None;
            })
            .await;
        self.record_recent_call(call).await;
        recorded
    }

    pub async fn mark_exhausted(&self, store: &Store, account_id: &str, reason: &str) {
        let snapshot = store.snapshot().await;
        let Some(acc) = snapshot.accounts.iter().find(|a| a.id == account_id) else {
            return;
        };
        let cycle = current_cycle_key(acc, &snapshot, Utc::now());
        let _ = store
            .update_api_credit_vault(account_id, |slot| {
                if let Some(meta) = slot.as_mut() {
                    meta.exhausted_cycle_key = Some(cycle);
                    meta.last_error = Some(reason.chars().take(180).collect());
                }
            })
            .await;
    }

    pub async fn mark_error(&self, store: &Store, account_id: &str, reason: &str) {
        let _ = store
            .update_api_credit_vault(account_id, |slot| {
                if let Some(meta) = slot.as_mut() {
                    meta.last_error = Some(reason.chars().take(180).collect());
                }
            })
            .await;
    }

    async fn filter_available_candidates(
        &self,
        candidates: Vec<CreditCandidate>,
        explicit: bool,
    ) -> Vec<CreditCandidate> {
        if explicit {
            return candidates;
        }
        let mut available = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            if !self.is_in_cooldown(&candidate.account_id).await {
                available.push(candidate);
            }
        }
        available
    }

    async fn available_candidates(
        &self,
        candidates: Vec<CreditCandidate>,
        explicit: bool,
    ) -> Result<Vec<CreditCandidate>, (StatusCode, String)> {
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let available = self.filter_available_candidates(candidates, explicit).await;
        if available.is_empty() {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "All eligible API credit accounts are in cooldown. Retry later.".into(),
            ));
        }
        Ok(available)
    }

    /// Execute a single studio call (chat / responses / image) with expiry-first routing & failover.
    pub async fn run_studio(
        &self,
        store: &Store,
        req: StudioRunRequest,
    ) -> Result<StudioRunResponse, (StatusCode, String)> {
        let mode = req.mode.as_deref().unwrap_or("chat");
        match mode {
            "image" => self.run_studio_image(store, &req).await,
            "compare" => self.run_studio_compare(store, &req).await,
            _ => {
                let target = StudioTarget {
                    provider: req.provider,
                    account_id: req.account_id.clone(),
                    model: req.model.clone(),
                };
                let item = self
                    .run_single_chat_target(store, &req, &target)
                    .await?;
                Ok(StudioRunResponse {
                    ok: true,
                    mode: "chat".into(),
                    results: vec![item],
                })
            }
        }
    }

    async fn run_studio_compare(
        &self,
        store: &Store,
        req: &StudioRunRequest,
    ) -> Result<StudioRunResponse, (StatusCode, String)> {
        let mut targets = match &req.targets {
            Some(explicit) if explicit.is_empty() => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "비교할 서비스를 1개 이상 선택해 주세요.".into(),
                ));
            }
            Some(explicit) => explicit.clone(),
            None => {
                // Auto-pick one ready account per provider that has a registered key.
                let snapshot = store.snapshot().await;
                let pool = build_credit_pool(&snapshot, Utc::now());
                let mut auto = Vec::new();
                for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
                    if pool
                        .iter()
                        .any(|p| p.provider == provider && p.has_key && !p.exhausted)
                    {
                        auto.push(StudioTarget {
                            provider: Some(provider),
                            account_id: None,
                            model: None,
                        });
                    }
                }
                auto
            }
        };
        if targets.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "비교 실행할 API 키가 등록되어 있지 않습니다. 먼저 계정별 API 키를 등록해 주세요."
                    .into(),
            ));
        }
        targets.truncate(3);
        let futs = targets.into_iter().map(|t| async move {
            match self.run_single_chat_target(store, req, &t).await {
                Ok(r) => r,
                Err((_, msg)) => StudioResultItem {
                    provider: t.provider.unwrap_or(ProviderKind::Codex),
                    account_id: t.account_id.unwrap_or_default(),
                    account_label: t
                        .provider
                        .map(|p| p.display_name().to_owned())
                        .unwrap_or_else(|| "API".into()),
                    model: t.model.unwrap_or_default(),
                    text: String::new(),
                    images: vec![],
                    citations: vec![],
                    input_tokens: 0,
                    output_tokens: 0,
                    est_cost_usd: 0.0,
                    latency_ms: 0,
                    failovers: 0,
                    error: Some(msg),
                },
            }
        });
        let results = futures_util::future::join_all(futs).await;
        Ok(StudioRunResponse {
            ok: true,
            mode: "compare".into(),
            results,
        })
    }

    async fn run_studio_image(
        &self,
        store: &Store,
        req: &StudioRunRequest,
    ) -> Result<StudioRunResponse, (StatusCode, String)> {
        let prompt = req
            .messages
            .last()
            .map(|m| m.content.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| (StatusCode::BAD_REQUEST, "이미지 프롬프트를 입력해 주세요.".into()))?;
        let snapshot = store.snapshot().await;
        let explicit = req
            .account_id
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "auto");
        let candidates = self
            .available_candidates(
                select_candidates(&snapshot, Some(ProviderKind::Codex), explicit, Utc::now()),
                explicit.is_some(),
            )
            .await?;
        if candidates.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "OpenAI API 키가 등록된 계정이 없습니다. 먼저 Keychain에 OpenAI 키를 등록해 주세요."
                    .into(),
            ));
        }
        // Guard against chat model names (e.g. claude-*, gpt-5.4) accidentally sent in image mode.
        let model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| m.starts_with("gpt-image-") || m.starts_with("dall-e-"))
            .unwrap_or("gpt-image-1")
            .to_owned();
        let size = req
            .image_size
            .as_deref()
            .filter(|s| matches!(*s, "1024x1024" | "1536x1024" | "1024x1536" | "auto"))
            .unwrap_or("1024x1024");
        let quality = req
            .image_quality
            .as_deref()
            .filter(|q| matches!(*q, "low" | "medium" | "high" | "auto"))
            .unwrap_or("medium");
        let payload = json!({
            "model": model,
            "prompt": prompt,
            "size": size,
            "quality": quality,
            "n": 1,
        });

        let mut last_err = String::from("OpenAI 이미지 생성에 실패했습니다.");
        let mut pending_unsupported: Vec<String> = Vec::new();
        for (idx, cand) in candidates.iter().enumerate() {
            let key = match self.load_key(&cand.account_id).await {
                Ok(Some(k)) => k,
                Ok(None) => continue,
                Err(msg) => {
                    last_err = msg;
                    continue;
                }
            };
            let started = Instant::now();
            let resp = self
                .http
                .post(format!("{OPENAI_API_BASE}/v1/images/generations"))
                .bearer_auth(&key)
                .json(&payload)
                .send()
                .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match resp {
                Ok(r) if r.status().is_success() => {
                    let text = match r.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            return Err((
                                StatusCode::BAD_GATEWAY,
                                scrub_secret(&format!("이미지 응답 수신 실패: {e}"), &key),
                            ));
                        }
                    };
                    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    let mut images = Vec::new();
                    if let Some(arr) = body["data"].as_array() {
                        for item in arr {
                            if let Some(b64) = item["b64_json"].as_str() {
                                images.push(format!("data:image/png;base64,{b64}"));
                            } else if let Some(url) = item["url"].as_str()
                                && url.starts_with("https://")
                            {
                                images.push(url.to_owned());
                            }
                        }
                    }
                    let est_cost = estimate_image_cost_usd(&body, quality, size, images.len().max(1));
                    let usage = extract_json_usage(&body);
                    for id in &pending_unsupported {
                        self.set_cooldown(id, UNSUPPORTED_ACCOUNT_COOLDOWN).await;
                    }
                    self.record_spend(
                        store,
                        &cand.account_id,
                        ProviderKind::Codex,
                        "studio",
                        &model,
                        usage.input_tokens,
                        usage.output_tokens,
                        est_cost,
                        elapsed,
                        200,
                        idx,
                    )
                    .await;
                    return Ok(StudioRunResponse {
                        ok: true,
                        mode: "image".into(),
                        results: vec![StudioResultItem {
                            provider: ProviderKind::Codex,
                            account_id: cand.account_id.clone(),
                            account_label: cand.display_label.clone(),
                            model,
                            text: body["data"][0]["revised_prompt"]
                                .as_str()
                                .unwrap_or("")
                                .to_owned(),
                            images,
                            citations: vec![],
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            est_cost_usd: est_cost,
                            latency_ms: elapsed,
                            failovers: idx,
                            error: None,
                        }],
                    });
                }
                Ok(r) => {
                    let code = r.status().as_u16();
                    let retry_after = parse_retry_after(r.headers());
                    let body = r.text().await.unwrap_or_default();
                    let msg = scrub_secret(&extract_error_message(&body), &key);
                    last_err = format!("HTTP {code}: {msg}");
                    match classify_upstream_error(ProviderKind::Codex, code, &body, retry_after) {
                        UpstreamFailure::Exhausted => {
                            self.mark_exhausted(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Cooldown(dur) => {
                            self.set_cooldown(&cand.account_id, dur).await;
                            self.mark_error(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Unsupported => {
                            pending_unsupported.push(cand.account_id.clone());
                            continue;
                        }
                        UpstreamFailure::AuthInvalid => {
                            self.set_cooldown(&cand.account_id, Duration::from_secs(120)).await;
                            self.mark_error(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Transient => {
                            continue;
                        }
                        UpstreamFailure::Fatal => {
                            return Err((StatusCode::BAD_GATEWAY, last_err));
                        }
                    }
                }
                Err(e) => {
                    last_err = scrub_secret(&e.to_string(), &key);
                    // Only failover on connect errors; never retry after timeout to avoid double billing.
                    if e.is_connect() {
                        continue;
                    }
                    return Err((StatusCode::BAD_GATEWAY, last_err));
                }
            }
        }
        Err((StatusCode::BAD_GATEWAY, last_err))
    }

    async fn run_single_chat_target(
        &self,
        store: &Store,
        req: &StudioRunRequest,
        target: &StudioTarget,
    ) -> Result<StudioResultItem, (StatusCode, String)> {
        if req.messages.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "메시지를 입력해 주세요.".into()));
        }
        let snapshot = store.snapshot().await;
        let explicit = target
            .account_id
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "auto");
        let inferred_provider = target.provider.or_else(|| {
            target
                .model
                .as_deref()
                .and_then(infer_provider_from_model)
        });
        let candidates = self
            .available_candidates(
                select_candidates(&snapshot, inferred_provider, explicit, Utc::now()),
                explicit.is_some(),
            )
            .await?;
        if candidates.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "사용 가능한 API 키가 등록된 계정이 없습니다. 먼저 Keychain에 API 키를 등록해 주세요."
                    .into(),
            ));
        }

        let mut last_err = String::from("API 호출에 실패했습니다.");
        let mut pending_unsupported: Vec<String> = Vec::new();
        for (idx, cand) in candidates.iter().enumerate() {
            let key = match self.load_key(&cand.account_id).await {
                Ok(Some(k)) => k,
                Ok(None) => continue,
                Err(msg) => {
                    last_err = msg;
                    continue;
                }
            };
            let model = target
                .model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| default_studio_model(cand.provider, &cand.verified_models));
            let started = Instant::now();
            let outcome = match cand.provider {
                ProviderKind::Codex => self.call_openai_responses(&key, &model, req).await,
                ProviderKind::Claude => self.call_anthropic_messages(&key, &model, req).await,
                ProviderKind::Antigravity => self.call_gemini_generate(&key, &model, req).await,
            };
            let elapsed = started.elapsed().as_millis() as u64;
            match outcome {
                Ok(parsed) => {
                    for id in &pending_unsupported {
                        self.set_cooldown(id, UNSUPPORTED_ACCOUNT_COOLDOWN).await;
                    }
                    let est_cost = estimate_cost_usd_usage(cand.provider, &model, parsed.usage);
                    self.record_spend(
                        store,
                        &cand.account_id,
                        cand.provider,
                        "studio",
                        &model,
                        parsed.usage.input_tokens,
                        parsed.usage.output_tokens,
                        est_cost,
                        elapsed,
                        200,
                        idx,
                    )
                    .await;
                    return Ok(StudioResultItem {
                        provider: cand.provider,
                        account_id: cand.account_id.clone(),
                        account_label: cand.display_label.clone(),
                        model,
                        text: parsed.text,
                        images: vec![],
                        citations: parsed.citations,
                        input_tokens: parsed.usage.input_tokens,
                        output_tokens: parsed.usage.output_tokens,
                        est_cost_usd: est_cost,
                        latency_ms: elapsed,
                        failovers: idx,
                        error: None,
                    });
                }
                Err(CallError {
                    status,
                    body,
                    message,
                    retry_after,
                    is_connect_error,
                }) => {
                    let safe = scrub_secret(&message, &key);
                    last_err = format!("HTTP {status}: {safe}");
                    if status == 0 {
                        if is_connect_error {
                            continue;
                        }
                        return Err((StatusCode::BAD_GATEWAY, safe));
                    }
                    match classify_upstream_error(cand.provider, status, &body, retry_after) {
                        UpstreamFailure::Exhausted => {
                            self.mark_exhausted(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Cooldown(dur) => {
                            self.set_cooldown(&cand.account_id, dur).await;
                            self.mark_error(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Unsupported => {
                            pending_unsupported.push(cand.account_id.clone());
                            continue;
                        }
                        UpstreamFailure::AuthInvalid => {
                            self.set_cooldown(&cand.account_id, Duration::from_secs(120)).await;
                            self.mark_error(store, &cand.account_id, &last_err).await;
                            continue;
                        }
                        UpstreamFailure::Transient => {
                            continue;
                        }
                        UpstreamFailure::Fatal => {
                            return Err((StatusCode::BAD_GATEWAY, last_err));
                        }
                    }
                }
            }
        }
        Err((StatusCode::BAD_GATEWAY, last_err))
    }

    async fn call_openai_responses(
        &self,
        key: &str,
        model: &str,
        req: &StudioRunRequest,
    ) -> Result<ParsedReply, CallError> {
        let input: Vec<Value> = req
            .messages
            .iter()
            .filter(|m| !m.content.trim().is_empty())
            .map(|m| json!({ "role": m.role, "content": m.content }))
            .collect();
        let mut payload = json!({
            "model": model,
            "input": input,
            "store": false,
        });
        if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            payload["instructions"] = json!(sys);
        }
        if let Some(max) = req.max_tokens.filter(|m| *m > 0) {
            payload["max_output_tokens"] = json!(max);
        }
        if req.web_search.unwrap_or(false) {
            payload["tools"] = json!([{ "type": "web_search_preview" }]);
        }
        let resp = self
            .http
            .post(format!("{OPENAI_API_BASE}/v1/responses"))
            .bearer_auth(key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| CallError::transport(e.to_string(), e.is_connect()))?;
        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(resp.headers());
        let text = resp
            .text()
            .await
            .map_err(|e| CallError::transport(format!("응답 수신 실패: {e}"), false))?;
        if !(200..300).contains(&status) {
            return Err(CallError::http(status, text, retry_after));
        }
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let mut reply_text = body["output_text"].as_str().unwrap_or("").to_owned();
        let mut collected_parts = Vec::new();
        let mut citations = Vec::new();
        if let Some(outputs) = body["output"].as_array() {
            for item in outputs {
                if let Some(contents) = item["content"].as_array() {
                    for part in contents {
                        if matches!(part["type"].as_str(), Some("output_text") | Some("text") | None)
                            && let Some(t) = part["text"].as_str()
                            && !t.is_empty()
                        {
                            collected_parts.push(t);
                        }
                        if let Some(anns) = part["annotations"].as_array() {
                            for ann in anns {
                                if let Some(url) = ann["url"].as_str()
                                    && url.starts_with("https://")
                                {
                                    citations.push(StudioCitation {
                                        title: ann["title"].as_str().unwrap_or(url).to_owned(),
                                        url: url.to_owned(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        if reply_text.is_empty() && !collected_parts.is_empty() {
            reply_text = collected_parts.join("\n\n");
        }
        if reply_text.is_empty() && body["status"].as_str() == Some("incomplete") {
            let reason = body["incomplete_details"]["reason"]
                .as_str()
                .unwrap_or("max_output_tokens");
            reply_text = format!("(응답이 불완전하게 종료되었습니다: {reason})");
        }
        let usage = extract_json_usage(&body);
        Ok(ParsedReply {
            text: reply_text,
            citations: dedup_citations(citations),
            usage,
        })
    }

    async fn call_anthropic_messages(
        &self,
        key: &str,
        model: &str,
        req: &StudioRunRequest,
    ) -> Result<ParsedReply, CallError> {
        let messages: Vec<Value> = req
            .messages
            .iter()
            .filter(|m| !m.content.trim().is_empty())
            .map(|m| {
                let role = if m.role == "assistant" { "assistant" } else { "user" };
                json!({ "role": role, "content": m.content })
            })
            .collect();
        let max_tokens = req.max_tokens.filter(|m| *m > 0).unwrap_or(4096);
        let mut payload = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": messages,
        });
        if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            payload["system"] = json!(sys);
        }
        let resp = self
            .http
            .post(format!("{ANTHROPIC_API_BASE}/v1/messages"))
            .header("x-api-key", key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&payload)
            .send()
            .await
            .map_err(|e| CallError::transport(e.to_string(), e.is_connect()))?;
        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(resp.headers());
        let text = resp
            .text()
            .await
            .map_err(|e| CallError::transport(format!("응답 수신 실패: {e}"), false))?;
        if !(200..300).contains(&status) {
            return Err(CallError::http(status, text, retry_after));
        }
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let mut out = String::new();
        if let Some(blocks) = body["content"].as_array() {
            for b in blocks {
                if b["type"].as_str() == Some("text")
                    && let Some(t) = b["text"].as_str()
                {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t);
                }
            }
        }
        let usage = extract_json_usage(&body);
        Ok(ParsedReply {
            text: out,
            citations: vec![],
            usage,
        })
    }

    async fn call_gemini_generate(
        &self,
        key: &str,
        model: &str,
        req: &StudioRunRequest,
    ) -> Result<ParsedReply, CallError> {
        let clean_model = validate_gemini_model_id(model)
            .map_err(|e| CallError::http(400, json!({"error":{"message": e}}).to_string(), None))?;
        let contents: Vec<Value> = req
            .messages
            .iter()
            .filter(|m| !m.content.trim().is_empty())
            .map(|m| {
                let role = if m.role == "assistant" { "model" } else { "user" };
                json!({
                    "role": role,
                    "parts": [{ "text": m.content }]
                })
            })
            .collect();
        let mut payload = json!({ "contents": contents });
        if let Some(sys) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
            payload["systemInstruction"] = json!({ "parts": [{ "text": sys }] });
        }
        if let Some(max) = req.max_tokens.filter(|m| *m > 0) {
            payload["generationConfig"] = json!({ "maxOutputTokens": max });
        }
        if req.web_search.unwrap_or(false) {
            payload["tools"] = json!([{ "google_search": {} }]);
        }
        let resp = self
            .http
            .post(format!(
                "{GEMINI_API_BASE}/v1beta/models/{clean_model}:generateContent"
            ))
            .header("x-goog-api-key", key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| CallError::transport(e.to_string(), e.is_connect()))?;
        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(resp.headers());
        let text = resp
            .text()
            .await
            .map_err(|e| CallError::transport(format!("응답 수신 실패: {e}"), false))?;
        if !(200..300).contains(&status) {
            return Err(CallError::http(status, text, retry_after));
        }
        let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let mut out = String::new();
        if let Some(parts) = body["candidates"][0]["content"]["parts"].as_array() {
            for p in parts {
                if let Some(t) = p["text"].as_str() {
                    out.push_str(t);
                }
            }
        }
        let mut citations = Vec::new();
        if let Some(chunks) =
            body["candidates"][0]["groundingMetadata"]["groundingChunks"].as_array()
        {
            for ch in chunks {
                if let Some(url) = ch["web"]["uri"].as_str()
                    && url.starts_with("https://")
                {
                    citations.push(StudioCitation {
                        title: ch["web"]["title"].as_str().unwrap_or(url).to_owned(),
                        url: url.to_owned(),
                    });
                }
            }
        }
        let usage = extract_json_usage(&body);
        Ok(ParsedReply {
            text: out,
            citations: dedup_citations(citations),
            usage,
        })
    }

    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Public transport entry point for the session harness"
        )
    )]
    pub async fn execute_native_openai_responses_stream(
        &self,
        store: &Arc<Store>,
        selector: &str,
        model: Option<&str>,
        effort: Option<&str>,
        history_account_id: Option<&str>,
        payload: Value,
        delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, String> {
        self.execute_native_stream(
            store,
            NativeRequest {
                provider: ProviderKind::Codex,
                selector,
                model,
                effort,
                history_account_id,
                payload,
            },
            delta_tx,
        )
        .await
    }

    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Public transport entry point for the session harness"
        )
    )]
    pub async fn execute_native_gemini_stream(
        &self,
        store: &Arc<Store>,
        selector: &str,
        model: Option<&str>,
        effort: Option<&str>,
        payload: Value,
        delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, String> {
        self.execute_native_stream(
            store,
            NativeRequest {
                provider: ProviderKind::Antigravity,
                selector,
                model,
                effort,
                history_account_id: None,
                payload,
            },
            delta_tx,
        )
        .await
    }

    async fn execute_native_stream(
        &self,
        store: &Arc<Store>,
        request: NativeRequest<'_>,
        delta_tx: UnboundedSender<NativeStreamDelta>,
    ) -> Result<NativeStreamReply, String> {
        if !request.payload.is_object() {
            return Err("Native stream payload must be a JSON object".into());
        }
        let provider = request.provider;
        let (candidates, vaults) = {
            let snapshot = store.snapshot().await;
            let candidates = select_candidates_preferred_first(
                &snapshot,
                provider,
                (request.selector != "auto").then_some(request.selector),
                Utc::now(),
            );
            (candidates, snapshot.api_credit_vaults)
        };
        let candidates = self
            .available_candidates(candidates, false)
            .await
            .map_err(|(_, msg)| msg)?;
        let mut last_error = format!("No eligible {} API credit account", provider.display_name());
        let mut pending_unsupported: Vec<String> = Vec::new();
        for (failovers, candidate) in candidates.into_iter().enumerate() {
            if delta_tx.is_closed() {
                return Err("Session closed".into());
            }
            let model = request
                .model
                .filter(|s| !s.trim().is_empty())
                .map(str::trim)
                .map(str::to_owned)
                .unwrap_or_else(|| default_studio_model(provider, &candidate.verified_models));
            let model = if provider == ProviderKind::Antigravity {
                validate_gemini_model_id(&model)?
            } else {
                model
            };
            let Ok(Some(key)) = self.load_key(&candidate.account_id).await else {
                last_error = "Unable to load the selected API key from Keychain".into();
                continue;
            };
            let cross_account = failovers > 0
                || request
                    .history_account_id
                    .is_some_and(|id| id != candidate.account_id);
            let (outbound, estimated_input_tokens) =
                request.build(&self.proxy_http, &model, &key, cross_account)?;
            let started = Instant::now();
            let mut response = match self.send_upstream_request(outbound).await {
                Ok(response) => response,
                Err(e) if e.is_connect() => {
                    last_error = "Could not connect to upstream".into();
                    continue;
                }
                Err(_) => {
                    return Err("Upstream request failed before a response was received".into());
                }
            };
            let status = response.status().as_u16();
            let retry_after = parse_retry_after(response.headers());
            if !response.status().is_success() {
                let mut body = Vec::new();
                while let Ok(Some(chunk)) = response.chunk().await {
                    if body.len() + chunk.len() > 64 * 1024 {
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                last_error = self
                    .native_rejected(
                        store,
                        &candidate,
                        status,
                        &String::from_utf8_lossy(&body),
                        retry_after,
                        &mut pending_unsupported,
                    )
                    .await?;
                continue;
            }
            let mut events = NativeEvents {
                response,
                chunk: Bytes::new(),
                decoder: SseEventDecoder::default(),
            };
            let mut reply = NativeStreamReply {
                account_id: candidate.account_id.clone(),
                account_label: candidate.display_label.clone(),
                model,
                failovers,
                raw_output: Value::Null,
                tool_calls: Vec::new(),
                assistant_text: String::new(),
                input_tokens: 0,
                output_tokens: 0,
                cached_input_tokens: 0,
                reasoning_tokens: 0,
            };
            let previous_cycle = vaults
                .get(&candidate.account_id)
                .and_then(|m| m.cycle_key.clone());
            let mut spend = NativeStreamSpendGuard::new(
                self,
                store,
                &reply,
                &candidate,
                previous_cycle,
                started,
                status,
                estimated_input_tokens,
            );
            match consume_native_events(provider, &mut events, &mut reply, &delta_tx, &mut spend)
                .await
            {
                Ok(()) => {
                    for id in &pending_unsupported {
                        self.set_cooldown(id, UNSUPPORTED_ACCOUNT_COOLDOWN).await;
                    }
                    spend.seen = reply.billable_usage(provider);
                    spend
                        .settle(status, false)
                        .await
                        .map_err(|_| "Failed to settle stream usage")??;
                    return Ok(reply);
                }
                Err(NativeStreamError::Rejected(status, body)) => {
                    spend.billable_started = false;
                    last_error = self
                        .native_rejected(
                            store,
                            &candidate,
                            status,
                            &body,
                            retry_after,
                            &mut pending_unsupported,
                        )
                        .await?;
                }
                Err(NativeStreamError::Interrupted(message)) => {
                    spend
                        .settle(502, true)
                        .await
                        .map_err(|_| "Failed to settle stream usage")??;
                    return Err(message.into());
                }
            }
        }
        Err(last_error)
    }

    async fn send_upstream_request(
        &self,
        request: reqwest::Request,
    ) -> reqwest::Result<reqwest::Response> {
        #[cfg(test)]
        if let Some(upstream) = &self.native_fixture {
            return Ok(upstream(request));
        }
        self.proxy_http.execute(request).await
    }

    async fn native_rejected(
        &self,
        store: &Store,
        candidate: &CreditCandidate,
        status: u16,
        body: &str,
        retry_after: Option<u64>,
        pending_unsupported: &mut Vec<String>,
    ) -> Result<String, String> {
        let message = format!(
            "{} rejected the request (status {status})",
            candidate.provider.display_name()
        );
        match classify_upstream_error(candidate.provider, status, body, retry_after) {
            UpstreamFailure::Exhausted => {
                self.mark_exhausted(store, &candidate.account_id, &message)
                    .await
            }
            UpstreamFailure::Unsupported => {
                pending_unsupported.push(candidate.account_id.clone());
            }
            UpstreamFailure::Cooldown(duration) => {
                self.set_cooldown(&candidate.account_id, duration).await
            }
            UpstreamFailure::AuthInvalid => {
                self.set_cooldown(&candidate.account_id, Duration::from_secs(120))
                    .await;
                self.mark_error(store, &candidate.account_id, &message)
                    .await;
            }
            UpstreamFailure::Transient => {
                self.set_cooldown(&candidate.account_id, Duration::from_secs(5))
                    .await
            }
            UpstreamFailure::Fatal => return Err(message),
        }
        Ok(message)
    }

    /// Localhost-only authenticated auto-rotating proxy handler for OpenAI & Anthropic compatible clients.
    pub async fn proxy_request(
        &self,
        store: Arc<Store>,
        kind: ProxyKind,
        auth: ProxyAuth,
        headers: HeaderMap,
        body_bytes: Bytes,
    ) -> axum::response::Response {
        let mut candidate_body: Value = match serde_json::from_slice::<Value>(&body_bytes) {
            Ok(v) if v.is_object() => v,
            _ => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "message": "Request body must be a valid JSON object",
                            "type": "invalid_request_error"
                        }
                    })),
                )
                    .into_response();
            }
        };
        let model = candidate_body["model"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let streaming = candidate_body["stream"].as_bool().unwrap_or(false);
        let (source_tag, session_selector) = match &auth {
            ProxyAuth::LocalClient => ("proxy", None),
            ProxyAuth::ClaudeSession { selector, .. } => {
                ("claude_harness", Some(selector.as_str()))
            }
        };
        let header_account = headers
            .get("x-nocap-account")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "auto");
        // Ephemeral Claude session tokens pin routing to the session's selector (never overridden by headers).
        let explicit_account = match session_selector {
            Some("auto") => None,
            Some(sel) => Some(sel),
            None => header_account,
        };

        // Determine target provider + upstream URL.
        let (provider, upstream_url, translate_claude_openai) = match kind {
            ProxyKind::OpenAiChat => {
                if model.starts_with("gemini-") {
                    (
                        ProviderKind::Antigravity,
                        format!("{GEMINI_API_BASE}/v1beta/openai/chat/completions"),
                        false,
                    )
                } else if model.starts_with("claude-") {
                    (
                        ProviderKind::Claude,
                        format!("{ANTHROPIC_API_BASE}/v1/messages"),
                        true,
                    )
                } else {
                    (
                        ProviderKind::Codex,
                        format!("{OPENAI_API_BASE}/v1/chat/completions"),
                        false,
                    )
                }
            }
            ProxyKind::OpenAiResponses => (
                ProviderKind::Codex,
                format!("{OPENAI_API_BASE}/v1/responses"),
                false,
            ),
            ProxyKind::OpenAiImages => (
                ProviderKind::Codex,
                format!("{OPENAI_API_BASE}/v1/images/generations"),
                false,
            ),
            ProxyKind::AnthropicMessages => (
                ProviderKind::Claude,
                format!("{ANTHROPIC_API_BASE}/v1/messages"),
                false,
            ),
            ProxyKind::AnthropicCountTokens => (
                ProviderKind::Claude,
                format!("{ANTHROPIC_API_BASE}/v1/messages/count_tokens"),
                false,
            ),
        };

        // Session tokens are strictly scoped to Claude endpoints.
        if matches!(auth, ProxyAuth::ClaudeSession { .. }) && provider != ProviderKind::Claude {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": {
                        "message": "Claude session proxy token is restricted to Anthropic endpoints",
                        "type": "nocap_forbidden"
                    }
                })),
            )
                .into_response();
        }

        let mut outbound_body = if translate_claude_openai {
            candidate_body = match openai_chat_to_anthropic_messages(&candidate_body, streaming) {
                Ok(translated) => translated,
                Err(param) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": {
                            "type":"unsupported_parameter", "code":"unsupported_parameter", "param":param,
                            "message":format!("Anthropic chat translation does not support {param}")
                        }})),
                    ).into_response();
                }
            };
            Bytes::from(candidate_body.to_string())
        } else if matches!(kind, ProxyKind::OpenAiChat) && streaming {
            let options = &mut candidate_body["stream_options"];
            if options.is_object() {
                options["include_usage"] = json!(true);
            } else {
                *options = json!({"include_usage":true});
            }
            Bytes::from(candidate_body.to_string())
        } else {
            body_bytes
        };

        let snapshot = store.snapshot().await;
        let candidates = match self
            .available_candidates(
                select_candidates(&snapshot, Some(provider), explicit_account, Utc::now()),
                explicit_account.is_some(),
            )
            .await
        {
            Ok(candidates) => candidates,
            Err((status, message)) => {
                return (
                    status,
                    Json(json!({"error": {"message": message, "type": "rate_limit_error"}})),
                )
                    .into_response();
            }
        };
        if candidates.is_empty() {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": {
                        "message": format!("No registered Keychain API key available for {}", provider.display_name()),
                        "type": "nocap_no_credit_key"
                    }
                })),
            )
                .into_response();
        }

        let anthropic_version = headers
            .get("anthropic-version")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(ANTHROPIC_VERSION)
            .to_owned();
        let anthropic_beta = headers
            .get("anthropic-beta")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let openai_beta = headers
            .get("openai-beta")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let mut last_status = StatusCode::BAD_GATEWAY;
        let mut last_body = String::from(r#"{"error":{"message":"All credit accounts failed"}}"#);
        let mut pending_unsupported: Vec<String> = Vec::new();

        'candidates: for (idx, cand) in candidates.iter().enumerate() {
            let key = match self.load_key(&cand.account_id).await {
                Ok(Some(k)) => k,
                Ok(None) => continue,
                Err(msg) => {
                    last_body = json!({ "error": { "message": msg } }).to_string();
                    continue;
                }
            };
            let started = Instant::now();
            let responses = matches!(kind, ProxyKind::OpenAiResponses);
            let mut sanitized = idx > 0 && responses;
            if sanitized {
                sanitize_openai_responses_for_cross_account(&mut candidate_body);
                outbound_body = Bytes::from(candidate_body.to_string());
            }
            let resp = loop {
                let mut req_builder = self
                    .proxy_http
                    .post(&upstream_url)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(outbound_body.clone());
                match provider {
                    ProviderKind::Codex | ProviderKind::Antigravity => {
                        req_builder = req_builder.bearer_auth(&key);
                        if let Some(beta) = openai_beta.as_deref() {
                            req_builder = req_builder.header("openai-beta", beta);
                        }
                    }
                    ProviderKind::Claude => {
                        req_builder = req_builder
                            .header("x-api-key", &key)
                            .header("anthropic-version", &anthropic_version);
                        if let Some(beta) = anthropic_beta.as_deref() {
                            req_builder = req_builder.header("anthropic-beta", beta);
                        }
                    }
                }
                let result = match req_builder.build() {
                    Ok(request) => self.send_upstream_request(request).await,
                    Err(e) => Err(e),
                };
                let resp = match result {
                    Ok(r) => r,
                    Err(e) => {
                        let msg = scrub_secret(&e.to_string(), &key);
                        last_body = json!({ "error": { "message": msg } }).to_string();
                        // Failover ONLY on connect failure; never retry after read/request timeout to prevent double spend.
                        if e.is_connect() {
                            continue 'candidates;
                        }
                        return (
                            StatusCode::BAD_GATEWAY,
                            [(header::CONTENT_TYPE, "application/json")],
                            last_body,
                        )
                            .into_response();
                    }
                };
                let status_code = resp.status();
                let status_u16 = status_code.as_u16();
                if status_code.is_success() {
                    break resp;
                }
                let retry_after = parse_retry_after(resp.headers());
                let forwarded_headers = pick_forwarded_response_headers(resp.headers());

                let err_text = resp.text().await.unwrap_or_default();
                if responses
                    && !sanitized
                    && status_u16 == 400
                    && (err_text.contains("encrypted_content")
                        || err_text.contains("previous_response"))
                    && serde_json::from_str::<Value>(&err_text).is_ok()
                {
                    sanitize_openai_responses_for_cross_account(&mut candidate_body);
                    outbound_body = Bytes::from(candidate_body.to_string());
                    sanitized = true;
                    continue;
                }
                let safe_text = scrub_secret(&err_text, &key);
                last_status = status_code;
                last_body = safe_text.clone();
                match classify_upstream_error(provider, status_u16, &err_text, retry_after) {
                    UpstreamFailure::Exhausted => {
                        self.mark_exhausted(&store, &cand.account_id, &extract_error_message(&safe_text))
                            .await;
                    }
                    UpstreamFailure::Cooldown(dur) => {
                        self.set_cooldown(&cand.account_id, dur).await;
                        self.mark_error(&store, &cand.account_id, &extract_error_message(&safe_text))
                            .await;
                    }
                    UpstreamFailure::Unsupported => {
                        pending_unsupported.push(cand.account_id.clone());
                    }
                    UpstreamFailure::AuthInvalid => {
                        self.set_cooldown(&cand.account_id, Duration::from_secs(120)).await;
                        self.mark_error(&store, &cand.account_id, &extract_error_message(&safe_text))
                            .await;
                    }
                    UpstreamFailure::Transient => {}
                    UpstreamFailure::Fatal => {
                        let mut builder = axum::response::Response::builder()
                            .status(status_code)
                            .header(header::CONTENT_TYPE, "application/json");
                        for (k, v) in forwarded_headers {
                            builder = builder.header(k, v);
                        }
                        return builder
                            .body(Body::from(safe_text))
                            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
                    }
                }
                continue 'candidates;
            };
            let status_code = resp.status();
            let status_u16 = status_code.as_u16();
            for id in &pending_unsupported {
                self.set_cooldown(id, UNSUPPORTED_ACCOUNT_COOLDOWN).await;
            }
            let forwarded_headers = pick_forwarded_response_headers(resp.headers());
            let content_type = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_owned();

            let notify_route = || {
                if let ProxyAuth::ClaudeSession { thread_id, .. } = &auth {
                    let hook = self
                        .claude_route_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(hook) = hook {
                        hook(
                            thread_id.clone(),
                            cand.account_id.clone(),
                            cand.display_label.clone(),
                            idx,
                        );
                    }
                }
            };
            let spend_guard = |estimated_input_tokens| SpendGuard {
                mgr: self.clone(),
                store: store.clone(),
                runtime: tokio::runtime::Handle::current(),
                account_id: cand.account_id.clone(),
                provider,
                source: source_tag.to_owned(),
                model: model.clone(),
                started,
                status_u16,
                failovers: idx,
                tap: UsageTap::default(),
                estimated_input_tokens,
                recorded: false,
            };
            // Streaming SSE response (pass-through or Anthropic-to-OpenAI chunk translation)
            if streaming && content_type.contains("event-stream") {
                let guard = spend_guard(estimate_sanitized_input_tokens(&candidate_body));
                notify_route();
                let stream_model = model.clone();
                let stream = futures_util::stream::unfold(
                    (resp, guard, translate_claude_openai, AnthropicSseTranslator::new(stream_model), false),
                    move |(mut r, mut guard, translate, mut translator, ended)| async move {
                        if ended {
                            return None;
                        }
                        match r.chunk().await {
                            Ok(Some(bytes)) => {
                                guard.tap.feed(&bytes);
                                let out_bytes = if translate {
                                    translator.feed(&bytes)
                                } else {
                                    bytes
                                };
                                Some((
                                    Ok::<Bytes, std::io::Error>(out_bytes),
                                    (r, guard, translate, translator, false),
                                ))
                            }
                            Ok(None) => {
                                guard.record_now().await;
                                if translate {
                                    let tail = translator.finish();
                                    if !tail.is_empty() {
                                        return Some((
                                            Ok::<Bytes, std::io::Error>(tail),
                                            (r, guard, translate, translator, true),
                                        ));
                                    }
                                }
                                None
                            }
                            Err(e) => {
                                // Propagate real upstream stream errors instead of pretending clean EOF!
                                guard.record_now().await;
                                Some((
                                    Err(std::io::Error::other(format!("upstream stream error: {e}"))),
                                    (r, guard, translate, translator, true),
                                ))
                            }
                        }
                    },
                );
                let mut builder = axum::response::Response::builder()
                    .status(status_code)
                    .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
                    .header("cache-control", "no-cache")
                    .header("x-nocap-provider", provider.display_name())
                    .header("x-nocap-failovers", idx.to_string());
                for (k, v) in forwarded_headers {
                    builder = builder.header(k, v);
                }
                if let Ok(hv) = HeaderValue::from_str(&cand.safe_header_label) {
                    builder = builder.header("x-nocap-account", hv);
                }
                return builder
                    .body(Body::from_stream(stream))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }

            // Non-streaming response: never treat body read error as empty 200 OK.
            let bytes = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    let msg = scrub_secret(&format!("Upstream response read failed: {e}"), &key);
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "error": { "message": msg, "type": "nocap_upstream_read_error" } })),
                    )
                        .into_response();
                }
            };
            notify_route();
            let raw_val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let usage = extract_json_usage(&raw_val);
            let est = if matches!(kind, ProxyKind::AnthropicCountTokens) {
                0.0
            } else if matches!(kind, ProxyKind::OpenAiImages) {
                let quality = candidate_body["quality"].as_str().unwrap_or("medium");
                let size = candidate_body["size"].as_str().unwrap_or("1024x1024");
                let n = raw_val["data"]
                    .as_array()
                    .map(|a| a.len())
                    .or_else(|| candidate_body["n"].as_u64().map(|x| x as usize))
                    .unwrap_or(1)
                    .max(1);
                estimate_image_cost_usd(&raw_val, quality, size, n)
            } else {
                estimate_cost_usd_usage(provider, &model, usage)
            };
            if !matches!(kind, ProxyKind::AnthropicCountTokens) {
                let handle = spend_guard(0).spawn_record(usage, est);
                let _ = handle.await;
            }

            let out_bytes: Bytes = if translate_claude_openai {
                serde_json::to_vec(&anthropic_messages_to_openai_chat(&raw_val, &model))
                    .map(Bytes::from)
                    .unwrap_or_else(|_| bytes.clone())
            } else {
                bytes
            };
            let mut builder = axum::response::Response::builder()
                .status(status_code)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-nocap-provider", provider.display_name())
                .header("x-nocap-est-cost-usd", format!("{est:.6}"))
                .header("x-nocap-failovers", idx.to_string());
            for (k, v) in forwarded_headers {
                builder = builder.header(k, v);
            }
            if let Ok(hv) = HeaderValue::from_str(&cand.safe_header_label) {
                builder = builder.header("x-nocap-account", hv);
            }
            return builder
                .body(Body::from(out_bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }

        (
            last_status,
            [(header::CONTENT_TYPE, "application/json")],
            last_body,
        )
            .into_response()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ProxyKind {
    OpenAiChat,
    OpenAiResponses,
    OpenAiImages,
    AnthropicMessages,
    AnthropicCountTokens,
}

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "Output consumed by the session harness")
)]
#[derive(Debug, Clone)]
pub enum NativeStreamDelta {
    Text(String),
    Reasoning(String),
}

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "Output consumed by the session harness")
)]
#[derive(Debug, Clone)]
pub struct NativeToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
}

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
    fn billable_usage(&self, provider: ProviderKind) -> ApiUsage {
        ApiUsage {
            input_tokens: self.input_tokens,
            output_tokens: if provider == ProviderKind::Antigravity {
                self.output_tokens.saturating_add(self.reasoning_tokens)
            } else {
                self.output_tokens
            },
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

fn is_openai_reasoning_model(model: &str) -> bool {
    (model.starts_with("gpt-5") && !model.contains("-chat"))
        || model == "codex-mini"
        || model.starts_with("codex-mini-")
        || matches!(model.split('-').next(), Some("o1" | "o3" | "o4"))
}

fn supports_openai_xhigh(model: &str) -> bool {
    model.starts_with("gpt-5.1-codex-max")
        || model
            .strip_prefix("gpt-5.")
            .and_then(|version| version.split('-').next()?.parse::<u32>().ok())
            .is_some_and(|minor| minor >= 2)
}

fn strip_openai_account_scoped_items(payload: &mut Value) {
    if let Some(input) = payload.get_mut("input").and_then(Value::as_array_mut) {
        input.retain(|item| item["type"] != "reasoning");
        for item in input.iter_mut().filter_map(Value::as_object_mut) {
            item.remove("id");
        }
    }
}

fn sanitize_openai_responses_for_cross_account(payload: &mut Value) {
    strip_openai_account_scoped_items(payload);
    if let Some(object) = payload.as_object_mut() {
        object.remove("previous_response_id");
    }
}

impl NativeRequest<'_> {
    fn build(
        &self,
        client: &reqwest::Client,
        model: &str,
        key: &str,
        cross_account: bool,
    ) -> Result<(reqwest::Request, u64), String> {
        let mut payload = self.payload.clone();
        let effort = self.effort.map(str::trim).filter(|s| {
            matches!(*s, "low" | "medium" | "high" | "xhigh")
                || (self.provider == ProviderKind::Antigravity && *s == "max")
        });
        let request = if self.provider == ProviderKind::Codex {
            payload["model"] = json!(model);
            payload["stream"] = json!(true);
            payload["store"] = json!(false);
            if cross_account {
                sanitize_openai_responses_for_cross_account(&mut payload);
            }
            let object = payload.as_object_mut().expect("validated object payload");
            object.remove("reasoning");
            const ENCRYPTED: &str = "reasoning.encrypted_content";
            if is_openai_reasoning_model(model) {
                let include = object
                    .entry("include")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or("OpenAI include must be an array")?;
                if !include.iter().any(|v| v == ENCRYPTED) {
                    include.push(json!(ENCRYPTED));
                }
                if let Some(effort) = effort {
                    let effort = if effort == "xhigh" && !supports_openai_xhigh(model) {
                        "high"
                    } else {
                        effort
                    };
                    object.insert(
                        "reasoning".into(),
                        json!({"effort":effort,"summary":"auto"}),
                    );
                }
            } else {
                if let Some(include) = object.get_mut("include") {
                    if let Some(fields) = include.as_array_mut() {
                        fields.retain(|v| v != ENCRYPTED);
                    }
                    if include.as_array().is_none_or(Vec::is_empty) {
                        object.remove("include");
                    }
                }
                if !cross_account {
                    strip_openai_account_scoped_items(&mut payload);
                }
            }
            client
                .post(format!("{OPENAI_API_BASE}/v1/responses"))
                .bearer_auth(key)
        } else {
            if ["-image", "-tts", "-audio", "-live"]
                .iter()
                .any(|tag| model.contains(tag))
            {
                if let Some(config) = payload
                    .get_mut("generationConfig")
                    .and_then(Value::as_object_mut)
                {
                    config.remove("thinkingConfig");
                }
            } else if model.starts_with("gemini-2.5-")
                || model.starts_with("gemini-3")
                || model.starts_with("gemini-4")
            {
                let config = payload
                    .as_object_mut()
                    .expect("validated object payload")
                    .entry("generationConfig")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("Gemini generationConfig must be an object")?;
                let thinking = config
                    .entry("thinkingConfig")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("Gemini thinkingConfig must be an object")?;
                thinking.entry("includeThoughts").or_insert(json!(true));
                if let Some(effort) = effort {
                    let budget = match effort {
                        "low" => 1024,
                        "medium" => 8192,
                        "max" | "xhigh" => {
                            if model.contains("-flash") {
                                24576
                            } else {
                                32768
                            }
                        }
                        _ => 24576,
                    };
                    thinking.remove("thinkingLevel");
                    thinking.insert("thinkingBudget".into(), json!(budget));
                }
            }
            client
                .post(format!(
                    "{GEMINI_API_BASE}/v1beta/models/{model}:streamGenerateContent?alt=sse"
                ))
                .header("x-goog-api-key", key)
        };
        request
            .header(header::ACCEPT, "text/event-stream")
            .json(&payload)
            .build()
            .map(|request| (request, estimate_sanitized_input_tokens(&payload)))
            .map_err(|_| "Invalid native stream request".into())
    }
}

enum NativeStreamError {
    Rejected(u16, String),
    Interrupted(&'static str),
}

impl From<&'static str> for NativeStreamError {
    fn from(message: &'static str) -> Self {
        Self::Interrupted(message)
    }
}

// Tool items can precede argument deltas. Once one arrives, retrying could replay the call.
fn openai_item_has_output(event: &Value) -> bool {
    let has_text = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    let item = &event["item"];
    match event["type"].as_str() {
        Some("response.output_item.added" | "response.output_item.done") => {
            item["type"]
                .as_str()
                .is_some_and(|kind| kind.ends_with("_call"))
                || item["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| has_text(&p["text"])))
                || has_text(&item["encrypted_content"])
                || item["summary"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| has_text(&p["text"])))
        }
        Some("response.content_part.done" | "response.reasoning_summary_part.done") => {
            has_text(&event["part"]["text"])
        }
        Some(
            "response.output_text.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done",
        ) => has_text(&event["text"]),
        Some("response.function_call_arguments.done") => has_text(&event["arguments"]),
        Some("response.custom_tool_call_input.done") => has_text(&event["input"]),
        _ => false,
    }
}

async fn consume_native_events(
    provider: ProviderKind,
    events: &mut NativeEvents,
    reply: &mut NativeStreamReply,
    tx: &UnboundedSender<NativeStreamDelta>,
    spend: &mut NativeStreamSpendGuard,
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
            return Err(NativeStreamError::Rejected(
                status,
                json!({"error":error}).to_string(),
            ));
        }
        let finished = if provider == ProviderKind::Codex {
            emitted_any_output |= openai_item_has_output(&event);
            parse_openai_responses_sse_events(event, reply, tx, &mut spend.streamed_output_bytes)
        } else {
            gemini
                .push(event, reply, tx, &mut spend.streamed_output_bytes)
                .map(|()| false)
        };
        spend.seen.merge_max(reply.billable_usage(provider));
        emitted_any_output |= spend.streamed_output_bytes > 0 || !reply.tool_calls.is_empty();
        if finished? {
            return Ok(());
        }
    }
    if provider == ProviderKind::Antigravity && gemini.finished {
        reply.raw_output = if gemini.parts.is_empty() {
            Value::Null
        } else {
            json!({"role":"model", "parts":gemini.parts})
        };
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
    fn new(
        manager: &ApiCreditsManager,
        store: &Arc<Store>,
        reply: &NativeStreamReply,
        candidate: &CreditCandidate,
        previous_cycle: Option<String>,
        started: Instant,
        status: u16,
        estimated_input_tokens: u64,
    ) -> Self {
        let provider = candidate.provider;
        Self {
            manager: manager.clone(),
            store: Arc::clone(store),
            runtime: tokio::runtime::Handle::current(),
            call: RecentApiCall {
                id: Uuid::new_v4().to_string(),
                at: Utc::now(),
                source: if provider == ProviderKind::Codex {
                    "session_openai_api"
                } else {
                    "session_gemini_api"
                }
                .into(),
                provider,
                account_id: reply.account_id.clone(),
                account_label: reply.account_label.clone(),
                model: reply.model.clone(),
                input_tokens: 0,
                output_tokens: 0,
                est_cost_usd: 0.0,
                latency_ms: 0,
                status,
                failovers: reply.failovers,
            },
            cycle: candidate.cycle_key.clone(),
            previous_cycle,
            started,
            billable_started: true,
            settled: false,
            seen: ApiUsage::default(),
            estimated_input_tokens,
            streamed_output_bytes: 0,
        }
    }

    // Spawn before yielding: cancellation while the ledger write is pending cannot
    // interrupt the write or schedule a second charge.
    fn settle(
        &mut self,
        status: u16,
        estimated: bool,
    ) -> tokio::task::JoinHandle<Result<(), String>> {
        self.settled = true;
        let mut usage = self.seen;
        if estimated {
            if usage.input_tokens == 0 {
                usage.input_tokens = self.estimated_input_tokens;
            }
            if usage.output_tokens == 0 {
                usage.output_tokens = (self.streamed_output_bytes / 4) as u64;
            }
        }
        let mut call = self.call.clone();
        call.status = status;
        call.input_tokens = usage.input_tokens;
        call.output_tokens = usage.output_tokens;
        call.est_cost_usd = estimate_cost_usd_usage(call.provider, &call.model, usage);
        if estimated {
            // The ledger rounds to the nearest microdollar.
            call.est_cost_usd = call.est_cost_usd.max(0.000001);
        }
        call.latency_ms = self.started.elapsed().as_millis() as u64;
        let store = Arc::clone(&self.store);
        let manager = self.manager.clone();
        let cycle = self.cycle.clone();
        let previous = self.previous_cycle.clone();
        self.runtime.spawn(async move {
            let result = manager
                .record_spend_entry(&store, call, &cycle, previous.as_deref())
                .await;
            if result.is_err() {
                tracing::error!("Could not persist native stream usage");
            }
            result
        })
    }
}

impl Drop for NativeStreamSpendGuard {
    fn drop(&mut self) {
        if self.billable_started && !self.settled {
            self.settle(499, true);
        }
    }
}

/// Frame bytes before decoding UTF-8. Retain at most one bounded, incomplete event.
/// Each call consumes bytes through the next dispatch or the end of the supplied chunk.
#[derive(Default)]
struct SseEventDecoder {
    event_name: Option<String>,
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    seen_line: bool,
}

impl SseEventDecoder {
    fn next(
        &mut self,
        chunk: &mut &[u8],
    ) -> Result<Option<(Option<String>, String)>, &'static str> {
        while !chunk.is_empty() {
            if self.after_cr {
                self.after_cr = false;
                if let Some(rest) = chunk.strip_prefix(b"\n") {
                    *chunk = rest;
                    continue;
                }
            }
            let end = chunk.iter().position(|&b| matches!(b, b'\n' | b'\r'));
            let (line_bytes, rest) = chunk.split_at(end.unwrap_or(chunk.len()));
            if self.event_name.as_ref().map_or(0, String::len)
                + self.data.len()
                + self.line.len()
                + line_bytes.len()
                > MAX_SSE_LINE_BUF_BYTES
            {
                return Err("SSE event exceeds the size limit");
            }
            self.line.extend_from_slice(line_bytes);
            *chunk = rest;
            let Some((&delimiter, rest)) = rest.split_first() else {
                break;
            };
            *chunk = rest;
            self.after_cr = delimiter == b'\r';
            let line =
                std::str::from_utf8(&self.line).map_err(|_| "Invalid UTF-8 in SSE stream")?;
            let line = if self.seen_line {
                line
            } else {
                self.seen_line = true;
                line.strip_prefix('\u{feff}').unwrap_or(line)
            };
            if line.is_empty() {
                self.line.clear();
                let name = self.event_name.take();
                if !self.data.is_empty() {
                    self.data.pop(); // SSE appends one LF per data field, then removes the final LF.
                    return Ok(Some((name, std::mem::take(&mut self.data))));
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            if field == "event" {
                self.event_name = Some(value.to_owned());
            } else if field == "data" {
                self.data.push_str(value);
                self.data.push('\n');
            }
            self.line.clear();
        }
        Ok(None)
    }

    fn finish(&self) -> Result<(), &'static str> {
        if self.line.is_empty() && self.data.is_empty() {
            Ok(())
        } else {
            Err("Upstream closed mid-SSE event")
        }
    }
}

struct NativeEvents {
    response: reqwest::Response,
    chunk: Bytes,
    decoder: SseEventDecoder,
}

impl NativeEvents {
    async fn next(&mut self) -> Result<Option<Value>, &'static str> {
        loop {
            let mut unread = self.chunk.as_ref();
            let event = self.decoder.next(&mut unread)?;
            self.chunk = self.chunk.slice(self.chunk.len() - unread.len()..);
            if let Some((name, data)) = event {
                if data.trim() == "[DONE]" {
                    return Ok(None);
                }
                let mut value: Value =
                    serde_json::from_str(&data).map_err(|_| "Invalid JSON in SSE event")?;
                if let Some(name) = name
                    && (name == "error" || name.starts_with("response."))
                    && let Some(object) = value.as_object_mut()
                {
                    object.entry("type").or_insert(Value::String(name));
                }
                return Ok(Some(value));
            }
            match self
                .response
                .chunk()
                .await
                .map_err(|_| "Upstream stream read failed")?
            {
                Some(bytes) => self.chunk = bytes,
                None => {
                    self.decoder.finish()?;
                    return Ok(None);
                }
            }
        }
    }
}

// Only structured codes select a retry policy. Never expose upstream messages, request data,
// or headers in errors (even truncated messages can contain part of a key).
fn native_rejection(event: &Value) -> Option<(u16, &Value)> {
    let err = if event["type"] == "response.failed" {
        &event["response"]["error"]
    } else if event["error"].is_object() {
        &event["error"]
    } else if event["type"] == "error" {
        event
    } else {
        return None;
    };
    let status = err["code"]
        .as_u64()
        .or_else(|| err["status_code"].as_u64())
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| (400..600).contains(n))
        .unwrap_or_else(
            || match err["code"].as_str().or_else(|| err["status"].as_str()) {
                Some(
                    "rate_limit_exceeded"
                    | "rate_limit_error"
                    | "insufficient_quota"
                    | "billing_hard_limit_reached"
                    | "credit_balance_exhausted"
                    | "RESOURCE_EXHAUSTED",
                ) => 429,
                Some("invalid_api_key" | "UNAUTHENTICATED") => 401,
                Some("permission_denied" | "PERMISSION_DENIED") => 403,
                Some("server_error" | "internal_error" | "INTERNAL") => 500,
                Some("UNAVAILABLE") => 503,
                _ => 400,
            },
        );
    Some((status, err))
}

fn emit_native_text(
    reply: &mut NativeStreamReply,
    tx: &UnboundedSender<NativeStreamDelta>,
    text: &str,
    reasoning: bool,
    streamed_bytes: &mut usize,
) -> Result<(), &'static str> {
    if text.is_empty() {
        return Ok(());
    }
    *streamed_bytes = streamed_bytes.saturating_add(text.len());
    let delta = if reasoning {
        NativeStreamDelta::Reasoning(text.to_owned())
    } else {
        reply.assistant_text.push_str(text);
        NativeStreamDelta::Text(text.to_owned())
    };
    tx.send(delta)
        .map_err(|_| "Session closed while receiving upstream output")
}

fn parse_openai_responses_sse_events(
    mut event: Value,
    reply: &mut NativeStreamReply,
    tx: &UnboundedSender<NativeStreamDelta>,
    streamed_bytes: &mut usize,
) -> Result<bool, &'static str> {
    let response = &event["response"];
    if response["usage"].is_object() {
        let usage = extract_json_usage(response);
        reply.input_tokens = usage.input_tokens;
        reply.output_tokens = usage.output_tokens;
        reply.cached_input_tokens = usage.cache_read_tokens;
        reply.reasoning_tokens = response["usage"]["output_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .unwrap_or(0);
    }
    match event["type"].as_str() {
        Some(
            kind @ ("response.output_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"),
        ) => {
            let delta = event["delta"]
                .as_str()
                .ok_or("OpenAI stream delta is missing text")?;
            emit_native_text(
                reply,
                tx,
                delta,
                kind != "response.output_text.delta",
                streamed_bytes,
            )?;
        }
        Some(
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta",
        ) => {
            if let Some(delta) = event["delta"].as_str() {
                *streamed_bytes = streamed_bytes.saturating_add(delta.len());
            }
        }
        Some("response.completed") => {
            let output = response["output"]
                .as_array()
                .ok_or("OpenAI completion is missing output")?;
            let mut final_text = String::new();
            for item in output {
                if item["type"] == "message" {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text"
                            && let Some(text) = part["text"].as_str()
                        {
                            final_text.push_str(text);
                        }
                    }
                }
                if item["type"] == "function_call"
                    && item["status"].as_str().is_none_or(|s| s == "completed")
                {
                    let arguments = item["arguments"]
                        .as_str()
                        .ok_or("Missing OpenAI tool arguments")?;
                    reply.tool_calls.push(NativeToolCall {
                        call_id: item["call_id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or("Missing OpenAI tool call_id")?
                            .to_owned(),
                        name: item["name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or("Missing OpenAI tool name")?
                            .to_owned(),
                        arguments: serde_json::from_str(arguments)
                            .map_err(|_| "Invalid JSON in OpenAI tool arguments")?,
                    });
                }
            }
            if !final_text.is_empty() {
                reply.assistant_text = final_text;
            }
            reply.raw_output = event["response"]["output"].take();
            return Ok(true);
        }
        Some("response.failed" | "error") => return Err("OpenAI response failed"),
        Some("response.incomplete") => {
            return Err(match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => "OpenAI response incomplete (max_output_tokens)",
                Some("content_filter") => "OpenAI response incomplete (content_filter)",
                _ => "OpenAI response incomplete",
            });
        }
        None if event.as_object().is_some_and(|object| object.is_empty()) => {}
        None => return Err("OpenAI stream event is missing its type"),
        _ => {}
    }
    Ok(false)
}

#[derive(Default)]
struct GeminiStreamAccumulator {
    parts: Vec<Value>,
    finished: bool,
}

impl GeminiStreamAccumulator {
    fn push(
        &mut self,
        mut event: Value,
        reply: &mut NativeStreamReply,
        tx: &UnboundedSender<NativeStreamDelta>,
        streamed_bytes: &mut usize,
    ) -> Result<(), &'static str> {
        let usage = &event["usageMetadata"];
        for (field, total) in [
            ("promptTokenCount", &mut reply.input_tokens),
            ("candidatesTokenCount", &mut reply.output_tokens),
            ("cachedContentTokenCount", &mut reply.cached_input_tokens),
            ("thoughtsTokenCount", &mut reply.reasoning_tokens),
        ] {
            if let Some(n) = usage[field].as_u64() {
                *total = (*total).max(n);
            }
        }
        if event.get("error").is_some() {
            return Err("Gemini stream failed");
        }
        if event["promptFeedback"]["blockReason"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s != "BLOCK_REASON_UNSPECIFIED")
        {
            return Err("Gemini blocked the prompt");
        }
        let Some(candidate) = event
            .get_mut("candidates")
            .and_then(Value::as_array_mut)
            .and_then(|c| c.first_mut())
        else {
            return Ok(()); // Usage-only trailer.
        };
        if let Some(parts) = candidate
            .get_mut("content")
            .and_then(|c| c.get_mut("parts"))
            .and_then(Value::as_array_mut)
        {
            for part in parts.drain(..) {
                if let Some(text) = part["text"].as_str() {
                    emit_native_text(reply, tx, text, part["thought"] == true, streamed_bytes)?;
                }
                if let Some(call) = part.get("functionCall") {
                    let name = call["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("Missing Gemini function name")?;
                    let arguments = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    if !arguments.is_object() {
                        return Err("Invalid Gemini function arguments");
                    }
                    *streamed_bytes = streamed_bytes.saturating_add(call.to_string().len());
                    reply.tool_calls.push(NativeToolCall {
                        call_id: call["id"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| Uuid::new_v4().to_string()),
                        name: name.to_owned(),
                        arguments,
                    });
                }
                self.parts.push(part);
            }
        }
        match candidate["finishReason"].as_str() {
            None | Some("FINISH_REASON_UNSPECIFIED") => {}
            Some("STOP") => self.finished = true,
            Some("MAX_TOKENS") => return Err("Gemini response incomplete (MAX_TOKENS)"),
            Some("SAFETY") => return Err("Gemini response blocked (SAFETY)"),
            Some("MALFORMED_FUNCTION_CALL") => {
                return Err("Gemini returned a malformed function call");
            }
            Some(_) => return Err("Gemini stream ended with an unsuccessful finishReason"),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApiUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl ApiUsage {
    fn merge_max(&mut self, other: ApiUsage) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.max(other.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.max(other.cache_write_tokens);
    }
}

/// Line-buffered byte accumulator for SSE usage extraction across arbitrary chunk & UTF-8 boundaries.
#[derive(Default)]
pub struct UsageTap {
    buf: Vec<u8>,
    pub usage: ApiUsage,
}

impl UsageTap {
    pub fn feed(&mut self, chunk: &[u8]) {
        if self.buf.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BUF_BYTES {
            self.buf.clear();
        }
        self.buf.extend_from_slice(chunk);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            if let Ok(s) = std::str::from_utf8(&line) {
                self.usage.merge_max(scan_sse_usage_struct(s));
            }
        }
    }

    pub fn finish(&mut self) {
        if !self.buf.is_empty() {
            if let Ok(s) = std::str::from_utf8(&self.buf) {
                self.usage.merge_max(scan_sse_usage_struct(s));
            }
            self.buf.clear();
        }
    }
}

// Estimate from borrowed JSON so media and opaque state never scale the estimate with blob size.
fn estimate_sanitized_input_tokens(payload: &Value) -> u64 {
    fn byte_cost(value: &Value, field: &str) -> u64 {
        const MEDIA_BYTES: u64 = 1_600 * 4;
        match value {
            Value::String(s) if field == "image_url" && s.starts_with("data:") => MEDIA_BYTES,
            Value::String(s) => s.len() as u64,
            Value::Array(items) => items.iter().map(|item| byte_cost(item, "")).sum(),
            Value::Object(obj) => obj
                .iter()
                .filter(|(key, _)| key.as_str() != "encrypted_content")
                .map(|(key, child)| {
                    let bytes = match (field, key.as_str()) {
                        ("inlineData", "data") if child.is_string() => MEDIA_BYTES,
                        ("image_url", "url") => byte_cost(child, "image_url"),
                        _ => byte_cost(child, key),
                    };
                    key.len() as u64 + bytes
                })
                .sum(),
            _ => 0,
        }
    }
    (byte_cost(payload, "") / 4).clamp(1, 200_000)
}

/// Guarantees spend recording even if the client disconnects mid-stream (Drop guard).
struct SpendGuard {
    mgr: ApiCreditsManager,
    store: Arc<Store>,
    runtime: tokio::runtime::Handle,
    account_id: String,
    provider: ProviderKind,
    source: String,
    model: String,
    started: Instant,
    status_u16: u16,
    failovers: usize,
    tap: UsageTap,
    estimated_input_tokens: u64,
    recorded: bool,
}

impl SpendGuard {
    async fn record_now(&mut self) {
        if self.recorded {
            return;
        }
        let handle = self.settle_stream();
        let _ = handle.await;
    }

    fn settle_stream(&mut self) -> tokio::task::JoinHandle<()> {
        self.tap.finish();
        let mut usage = self.tap.usage;
        let estimate_input = usage.input_tokens == 0
            && usage.cache_read_tokens == 0
            && usage.cache_write_tokens == 0;
        if estimate_input {
            usage.input_tokens = self.estimated_input_tokens;
        }
        // The ledger rounds to microdollars, including when only cached tokens were observed.
        let cost = estimate_cost_usd_usage(self.provider, &self.model, usage).max(0.000001);
        self.spawn_record(usage, cost)
    }

    fn spawn_record(&mut self, usage: ApiUsage, cost: f64) -> tokio::task::JoinHandle<()> {
        let elapsed = self.started.elapsed().as_millis() as u64;
        let mgr = self.mgr.clone();
        let store = self.store.clone();
        let account_id = self.account_id.clone();
        let provider = self.provider;
        let source = self.source.clone();
        let model = self.model.clone();
        let status_u16 = self.status_u16;
        let failovers = self.failovers;
        let handle = self.runtime.spawn(async move {
            mgr.record_spend(
                &store,
                &account_id,
                provider,
                &source,
                &model,
                usage.input_tokens,
                usage.output_tokens,
                cost,
                elapsed,
                status_u16,
                failovers,
            )
            .await;
        });
        self.recorded = true;
        handle
    }
}

impl Drop for SpendGuard {
    fn drop(&mut self) {
        if !self.recorded {
            self.settle_stream();
        }
    }
}

/// Translates Anthropic `/v1/messages` SSE stream events into OpenAI `chat.completion.chunk` SSE events.
struct AnthropicSseTranslator {
    buf: Vec<u8>,
    id: String,
    model: String,
    created: i64,
    saw_stop: bool,
    sent_done: bool,
    input_tokens: u64,
    output_tokens: u64,
}

impl AnthropicSseTranslator {
    fn new(model: String) -> Self {
        Self {
            buf: Vec::new(),
            id: format!("chatcmpl-{}", Uuid::new_v4().simple()),
            model,
            created: Utc::now().timestamp(),
            saw_stop: false,
            sent_done: false,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Bytes {
        if self.buf.len().saturating_add(chunk.len()) > MAX_SSE_LINE_BUF_BYTES {
            self.buf.clear();
        }
        self.buf.extend_from_slice(chunk);
        let mut out = String::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            if let Ok(s) = std::str::from_utf8(&line) {
                self.process_line(s, &mut out);
            }
        }
        Bytes::from(out)
    }

    fn finish(&mut self) -> Bytes {
        let mut out = String::new();
        if !self.buf.is_empty() {
            let rem = std::mem::take(&mut self.buf);
            if let Ok(s) = std::str::from_utf8(&rem) {
                self.process_line(s, &mut out);
            }
        }
        if !self.saw_stop && !self.sent_done {
            self.sent_done = true;
            out.push_str("data: {\"error\":{\"type\":\"stream_truncated\",\"message\":\"Upstream stream ended before completion\"}}\n\n");
        }
        Bytes::from(out)
    }

    fn process_line(&mut self, line: &str, out: &mut String) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return;
        };
        if self.sent_done || data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return;
        };
        match v["type"].as_str() {
            Some("message_start") => {
                if let Some(mid) = v["message"]["id"].as_str() {
                    self.id = mid.to_owned();
                }
                if let Some(m) = v["message"]["model"].as_str() {
                    self.model = m.to_owned();
                }
                if let Some(i) = v["message"]["usage"]["input_tokens"].as_u64() {
                    self.input_tokens = i;
                }
                let ev = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{ "index": 0, "delta": { "role": "assistant" }, "finish_reason": null }]
                });
                out.push_str(&format!("data: {ev}\n\n"));
            }
            Some("content_block_delta") => {
                if v["delta"]["type"].as_str() == Some("text_delta")
                    && let Some(txt) = v["delta"]["text"].as_str()
                {
                    let ev = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": self.created,
                        "model": self.model,
                        "choices": [{ "index": 0, "delta": { "content": txt }, "finish_reason": null }]
                    });
                    out.push_str(&format!("data: {ev}\n\n"));
                }
            }
            Some("message_delta") => {
                if let Some(o) = v["usage"]["output_tokens"].as_u64() {
                    self.output_tokens = o;
                }
                let reason = map_anthropic_stop_reason(v["delta"]["stop_reason"].as_str());
                let ev = json!({
                    "id": self.id,
                    "object": "chat.completion.chunk",
                    "created": self.created,
                    "model": self.model,
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }],
                    "usage": {
                        "prompt_tokens": self.input_tokens,
                        "completion_tokens": self.output_tokens,
                        "total_tokens": self.input_tokens.saturating_add(self.output_tokens)
                    }
                });
                out.push_str(&format!("data: {ev}\n\n"));
            }
            Some("message_stop") => {
                self.saw_stop = true;
                self.sent_done = true;
                out.push_str("data: [DONE]\n\n");
            }
            Some("error") => {
                self.sent_done = true;
                let kind = v["error"]["type"].as_str().unwrap_or("upstream_error");
                let error = json!({"error":{"type":kind, "message":"Upstream stream error"}});
                out.push_str(&format!("data: {error}\n\n"));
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
    /// `"web_console"` | `"admin_api"` | `"local_estimate"`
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

#[derive(Debug, Clone, Serialize)]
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
    /// "chat" | "compare" | "image"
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

#[derive(Debug, Clone, Serialize)]
pub struct StudioRunResponse {
    pub ok: bool,
    pub mode: String,
    pub results: Vec<StudioResultItem>,
}

struct ParsedReply {
    text: String,
    citations: Vec<StudioCitation>,
    usage: ApiUsage,
}

struct CallError {
    status: u16,
    body: String,
    message: String,
    retry_after: Option<u64>,
    is_connect_error: bool,
}

impl CallError {
    fn transport(message: String, is_connect_error: bool) -> Self {
        Self {
            status: 0,
            body: String::new(),
            message,
            retry_after: None,
            is_connect_error,
        }
    }
    fn http(status: u16, body: String, retry_after: Option<u64>) -> Self {
        let message = extract_error_message(&body);
        Self {
            status,
            body,
            message,
            retry_after,
            is_connect_error: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// Confirmed credit exhaustion for the current billing cycle.
    Exhausted,
    /// Temporary rate limit (RPM/TPM/RPD) — skip for a bounded cooldown without poisoning the cycle.
    Cooldown(Duration),
    /// This account does not support the selected model or request option.
    Unsupported,
    /// Revoked/invalid API key — mark error + short circuit-breaker cooldown.
    AuthInvalid,
    /// Transient 5xx — failover without poisoning the account.
    Transient,
    /// Client/validation error (4xx) — return directly without failing over.
    Fatal,
}

#[derive(Debug, Clone)]
pub struct CreditCandidate {
    pub account_id: String,
    pub provider: ProviderKind,
    pub display_label: String,
    pub safe_header_label: String,
    cycle_key: String,
    pub verified_models: Vec<String>,
}

pub fn build_status_response(
    store: &PersistedStore,
    recent_calls: Vec<RecentApiCall>,
    proxy_token: &str,
    now: DateTime<Utc>,
) -> ApiCreditsStatusResponse {
    let accounts = build_credit_pool(store, now);
    let total_monthly_allowance_usd: f64 = accounts
        .iter()
        .map(|a| a.monthly_allowance_usd)
        .fold(0.0, |acc, v| acc + v);
    let total_ready_allowance_usd: f64 = accounts
        .iter()
        .filter(|a| a.has_key && !a.exhausted)
        .map(|a| a.monthly_allowance_usd)
        .fold(0.0, |acc, v| acc + v);
    let total_spent_usd: f64 = accounts
        .iter()
        .map(|a| a.spent_usd)
        .fold(0.0, |acc, v| acc + v);
    let total_remaining_ready_usd: f64 = accounts
        .iter()
        .filter(|a| a.has_key && !a.exhausted)
        .map(|a| a.remaining_usd)
        .fold(0.0, |acc, v| acc + v);
    let ready_key_count = accounts.iter().filter(|a| a.has_key && !a.exhausted).count();
    ApiCreditsStatusResponse {
        active_api_accounts: store.active_api_accounts.clone(),
        proxy_openai_base_url: LOCAL_PROXY_OPENAI_BASE.into(),
        proxy_anthropic_base_url: LOCAL_PROXY_ANTHROPIC_BASE.into(),
        proxy_token: proxy_token.to_owned(),
        total_monthly_allowance_usd,
        total_ready_allowance_usd,
        total_spent_usd,
        total_remaining_ready_usd,
        ready_key_count,
        accounts,
        recent_calls,
    }
}

/// Authoritative API key creation URL for an account (single source of truth shared by
/// `build_credit_pool` and `POST /api/accounts/{id}/api-key/open-keys`).
pub fn api_keys_url_for_account(
    acc: &AccountRecord,
    default_country: Option<&str>,
    tz: Option<&str>,
) -> &'static str {
    let perk_id = match acc.provider {
        ProviderKind::Codex => "openai_api_credits",
        ProviderKind::Claude => "claude_api_credits",
        ProviderKind::Antigravity => "google_api_credits",
    };
    let fallback_url = match acc.provider {
        ProviderKind::Codex => "https://platform.openai.com/api-keys",
        ProviderKind::Claude => "https://console.anthropic.com/settings/keys",
        ProviderKind::Antigravity => "https://aistudio.google.com/apikey",
    };
    perks::lookup_account_perk_target_action(acc, perk_id, Some("keys"), default_country, tz)
        .map(|(_, u)| u)
        .unwrap_or(fallback_url)
}

pub fn api_balance_url_for_account(
    acc: &AccountRecord,
    default_country: Option<&str>,
    tz: Option<&str>,
) -> &'static str {
    let perk_id = match acc.provider {
        ProviderKind::Codex => "openai_api_credits",
        ProviderKind::Claude => "claude_api_credits",
        ProviderKind::Antigravity => "google_api_credits",
    };
    let fallback_url = match acc.provider {
        ProviderKind::Codex => "https://platform.openai.com/settings/organization/billing/credit-grants",
        ProviderKind::Claude => "https://platform.claude.com/spending/billing",
        ProviderKind::Antigravity => "https://console.cloud.google.com/billing",
    };
    perks::lookup_account_perk_target_action(acc, perk_id, Some("balance"), default_country, tz)
        .map(|(_, u)| u)
        .unwrap_or(fallback_url)
}

pub fn admin_keys_url_for_provider(provider: ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Codex => Some("https://platform.openai.com/settings/organization/admin-keys"),
        ProviderKind::Claude => Some("https://platform.claude.com/settings/admin-keys"),
        ProviderKind::Antigravity => None,
    }
}

struct EffectiveCreditFigures {
    allowance_usd: f64,
    spent_usd: f64,
    remaining_usd: f64,
    balance_source: &'static str,
    live_synced_at: Option<DateTime<Utc>>,
    live_sync_error: Option<String>,
}

fn effective_credit_figures(
    meta: Option<&ApiCreditVaultMeta>,
    allowance: f64,
    cycle: &str,
    resets_monthly: bool,
) -> EffectiveCreditFigures {
    let Some(m) = meta else {
        return EffectiveCreditFigures {
            allowance_usd: allowance,
            spent_usd: 0.0,
            remaining_usd: allowance.max(0.0),
            balance_source: "local_estimate",
            live_synced_at: None,
            live_sync_error: None,
        };
    };
    let same_cycle = m.cycle_key.as_deref() == Some(cycle);
    let local_spent = if same_cycle { m.spent_usd.max(0.0) } else { 0.0 };
    let delta_since_sync = if same_cycle {
        (local_spent - m.live_baseline_local_spent_usd.max(0.0)).max(0.0)
    } else {
        0.0
    };
    let live_cycle_matches = m.live_cycle_key.as_deref() == Some(cycle)
        || (!resets_monthly && m.live_cycle_key.is_some());

    if live_cycle_matches
        && m.live_balance_source.as_deref() == Some("web_console")
        && let Some(live_rem) = m.live_remaining_usd.filter(|v| v.is_finite() && *v >= 0.0)
    {
        let eff_allowance = m
            .live_total_usd
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(allowance)
            .max(live_rem);
        let eff_remaining = (live_rem - delta_since_sync).max(0.0);
        let eff_spent = m
            .live_spent_usd
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|s| s + delta_since_sync)
            .unwrap_or_else(|| (eff_allowance - eff_remaining).max(0.0));
        return EffectiveCreditFigures {
            allowance_usd: eff_allowance,
            spent_usd: (eff_spent * 100.0).round() / 100.0,
            remaining_usd: (eff_remaining * 100.0).round() / 100.0,
            balance_source: "web_console",
            live_synced_at: m.live_synced_at,
            live_sync_error: m.live_sync_error.clone(),
        };
    }

    if live_cycle_matches
        && m.live_balance_source.as_deref() == Some("admin_api")
        && let Some(live_spent) = m.live_spent_usd.filter(|v| v.is_finite() && *v >= 0.0)
    {
        let eff_spent = (live_spent + delta_since_sync).max(local_spent);
        let eff_remaining = (allowance - eff_spent).max(0.0);
        return EffectiveCreditFigures {
            allowance_usd: allowance,
            spent_usd: (eff_spent * 100.0).round() / 100.0,
            remaining_usd: (eff_remaining * 100.0).round() / 100.0,
            balance_source: "admin_api",
            live_synced_at: m.live_synced_at,
            live_sync_error: m.live_sync_error.clone(),
        };
    }

    EffectiveCreditFigures {
        allowance_usd: allowance,
        spent_usd: local_spent,
        remaining_usd: (allowance - local_spent).max(0.0),
        balance_source: "local_estimate",
        live_synced_at: m.live_synced_at,
        live_sync_error: m.live_sync_error.clone(),
    }
}

/// Live exhaustion check for `PublicAccount.api_credit_vault.exhausted` (used by `advisor.rs`).
pub fn is_vault_exhausted_for_account(
    acc: &AccountRecord,
    store: &PersistedStore,
    meta: &ApiCreditVaultMeta,
    now: DateTime<Utc>,
) -> bool {
    meta.has_key && account_credit_limits(acc, store, meta, now).1
}

pub(crate) fn account_credit_limits(
    acc: &AccountRecord,
    store: &PersistedStore,
    meta: &ApiCreditVaultMeta,
    now: DateTime<Utc>,
) -> (f64, bool) {
    let tz = perks::detect_host_iana_tz();
    let today = now.with_timezone(&Local).date_naive();
    let summary = perks::resolve_account_perks(
        acc,
        store.default_country.as_deref(),
        tz.as_deref(),
        None,
        true,
    );
    let api_perk = summary.items.iter().find(|p| p.category == "api_credits");
    let resets_monthly = api_perk.is_some_and(|p| p.resets_monthly);
    let (_, days) = if resets_monthly {
        next_renewal_for_billing(&acc.billing, today)
    } else {
        (None, None)
    };
    let expired_non_renew = resets_monthly && !acc.billing.auto_renew && days.is_some_and(|d| d < 0);
    if expired_non_renew {
        return (0.0, true);
    }
    let allowance = api_perk
        .and_then(|p| p.estimated_monthly_usd)
        .unwrap_or(0.0);
    let cycle = cycle_key_from_perk(acc, resets_monthly, today);
    let figures = effective_credit_figures(Some(meta), allowance, &cycle, resets_monthly);
    let hard_exhausted = meta.exhausted_cycle_key.as_deref() == Some(cycle.as_str());
    let over_allowance = figures.allowance_usd > 0.0 && figures.remaining_usd <= 0.0001;
    (figures.allowance_usd, hard_exhausted || over_allowance)
}

pub fn build_credit_pool(store: &PersistedStore, now: DateTime<Utc>) -> Vec<ApiCreditPoolAccount> {
    let tz = perks::detect_host_iana_tz();
    let today = now.with_timezone(&Local).date_naive();
    let mut list: Vec<ApiCreditPoolAccount> = store
        .accounts
        .iter()
        .filter(|a| a.enabled)
        .filter_map(|acc| {
            let summary = perks::resolve_account_perks(
                acc,
                store.default_country.as_deref(),
                tz.as_deref(),
                None,
                true,
            );
            let api_perk = summary.items.iter().find(|p| p.category == "api_credits");
            let meta = store.api_credit_vaults.get(&acc.id);
            let has_key = meta.is_some_and(|m| m.has_key);
            if api_perk.is_none() && !has_key {
                return None;
            }
            let resets_monthly = api_perk.is_some_and(|p| p.resets_monthly);
            let claimed = api_perk.is_some_and(|p| p.claimed);
            let (next_expiry_iso, days_until_expiry) = if resets_monthly {
                next_renewal_for_billing(&acc.billing, today)
            } else {
                (None, None)
            };
            // Expired non-auto-renew subscription has no remaining monthly credit.
            let expired_non_renew =
                resets_monthly && !acc.billing.auto_renew && days_until_expiry.is_some_and(|d| d < 0);
            let base_allowance = if expired_non_renew {
                0.0
            } else {
                api_perk
                    .and_then(|p| p.estimated_monthly_usd)
                    .unwrap_or(0.0)
            };
            let cycle = cycle_key_from_perk(acc, resets_monthly, today);
            let (request_count, input_tokens, output_tokens, hard_exhausted) = match meta {
                Some(m) => {
                    let same_cycle = m.cycle_key.as_deref() == Some(cycle.as_str());
                    let ex = m.exhausted_cycle_key.as_deref() == Some(cycle.as_str());
                    if same_cycle {
                        (m.request_count, m.input_tokens, m.output_tokens, ex)
                    } else {
                        (0, 0, 0, ex)
                    }
                }
                None => (0, 0, 0, false),
            };
            let figures = if expired_non_renew {
                EffectiveCreditFigures {
                    allowance_usd: 0.0,
                    spent_usd: 0.0,
                    remaining_usd: 0.0,
                    balance_source: "local_estimate",
                    live_synced_at: meta.and_then(|m| m.live_synced_at),
                    live_sync_error: meta.and_then(|m| m.live_sync_error.clone()),
                }
            } else {
                effective_credit_figures(meta, base_allowance, &cycle, resets_monthly)
            };
            let allowance = figures.allowance_usd;
            let spent_usd = figures.spent_usd;
            let remaining_usd = figures.remaining_usd;
            let over_allowance = allowance > 0.0 && remaining_usd <= 0.0001;
            // Budget guardrail: exclude over-allowance or expired non-renew accounts from auto routing
            // so cards on file aren't silently charged beyond free credits.
            let exhausted = hard_exhausted || over_allowance || expired_non_renew;
            let tier_label = acc
                .plan
                .clone()
                .or_else(|| acc.billing.plan_name.clone())
                .unwrap_or_else(|| acc.provider.display_name().to_owned());
            let keys_url =
                api_keys_url_for_account(acc, store.default_country.as_deref(), tz.as_deref())
                    .to_owned();
            let balance_url =
                api_balance_url_for_account(acc, store.default_country.as_deref(), tz.as_deref())
                    .to_owned();
            Some(ApiCreditPoolAccount {
                is_active_api_credit: store.active_api_accounts.get(&acc.provider).map(String::as_str)
                    == Some(acc.id.as_str()),
                account_id: acc.id.clone(),
                provider: acc.provider,
                provider_name: acc.provider.display_name().to_owned(),
                label: acc.label.clone(),
                email: acc.email.clone(),
                tier_label,
                preferred_browser: acc.preferred_browser.clone(),
                keys_url,
                balance_url,
                admin_keys_url: admin_keys_url_for_provider(acc.provider).map(str::to_owned),
                monthly_allowance_usd: allowance,
                resets_monthly,
                next_expiry_iso,
                days_until_expiry,
                claimed,
                has_key,
                key_hint: meta.and_then(|m| m.key_hint.clone()),
                has_admin_key: meta.is_some_and(|m| m.has_admin_key),
                admin_key_hint: meta.and_then(|m| m.admin_key_hint.clone()),
                verified_at: meta.and_then(|m| m.verified_at),
                last_error: meta.and_then(|m| m.last_error.clone()),
                cycle_key: cycle,
                spent_usd,
                remaining_usd,
                balance_source: figures.balance_source.into(),
                live_synced_at: figures.live_synced_at,
                live_sync_error: figures.live_sync_error,
                request_count,
                input_tokens,
                output_tokens,
                exhausted,
                over_allowance,
                verified_models: meta.map(|m| m.verified_models.clone()).unwrap_or_default(),
                cook_rank: None,
            })
        })
        .collect();

    list.sort_by(|a, b| {
        let a_ready = a.auto_eligible();
        let b_ready = b.auto_eligible();
        b_ready
            .cmp(&a_ready)
            .then_with(|| {
                (b_ready && b.is_active_api_credit).cmp(&(a_ready && a.is_active_api_credit))
            })
            .then_with(|| b.claimed.cmp(&a.claimed))
            .then_with(|| a.compare_expiry(b))
    });

    let mut rank = 1usize;
    for item in &mut list {
        // Paid-only keys (monthly_allowance_usd == 0.0) are not auto-ranked unless explicitly chosen.
        if item.auto_eligible() {
            item.cook_rank = Some(rank);
            rank += 1;
        }
    }
    list
}

impl ApiCreditPoolAccount {
    fn auto_eligible(&self) -> bool {
        self.has_key && !self.exhausted && self.monthly_allowance_usd > 0.0
    }

    fn compare_expiry(&self, other: &Self) -> std::cmp::Ordering {
        let days = |a: &Self| a.days_until_expiry.filter(|d| *d >= 0).unwrap_or(i64::MAX);
        other
            .resets_monthly
            .cmp(&self.resets_monthly)
            .then_with(|| days(self).cmp(&days(other)))
            .then_with(|| other.remaining_usd.total_cmp(&self.remaining_usd))
            .then_with(|| self.account_id.cmp(&other.account_id))
    }

    fn into_candidate(self) -> CreditCandidate {
        CreditCandidate {
            account_id: self.account_id,
            provider: self.provider,
            cycle_key: self.cycle_key,
            display_label: format!("{} · {}", self.provider_name, self.tier_label),
            safe_header_label: format!("{}:{}", self.provider.display_name(), self.tier_label)
                .chars()
                .filter(|c| c.is_ascii_graphic() || *c == ' ')
                .take(48)
                .collect(),
            verified_models: self.verified_models,
        }
    }
}

pub fn select_candidates(
    store: &PersistedStore,
    provider_filter: Option<ProviderKind>,
    explicit_account_id: Option<&str>,
    now: DateTime<Utc>,
) -> Vec<CreditCandidate> {
    let explicit = explicit_account_id.filter(|id| *id != "auto");
    build_credit_pool(store, now)
        .into_iter()
        .filter(|a| provider_filter.is_none_or(|p| a.provider == p))
        .filter(|a| match explicit {
            Some(id) => a.account_id == id && a.has_key && !a.exhausted && !a.over_allowance,
            None => a.auto_eligible(),
        })
        .map(ApiCreditPoolAccount::into_candidate)
        .collect()
}

/// A session preference authorizes one specific paid key. Every fallback must have free credit.
pub fn select_candidates_preferred_first(
    store: &PersistedStore,
    provider: ProviderKind,
    preferred_account_id: Option<&str>,
    now: DateTime<Utc>,
) -> Vec<CreditCandidate> {
    let preferred = preferred_account_id.filter(|id| *id != "auto");
    let mut eligible: Vec<_> = build_credit_pool(store, now)
        .into_iter()
        .filter(|a| a.provider == provider)
        .filter(|a| {
            a.auto_eligible()
                || (Some(a.account_id.as_str()) == preferred
                    && a.monthly_allowance_usd == 0.0
                    && a.has_key
                    && !a.exhausted
                    && !a.over_allowance)
        })
        .collect();
    let first = preferred
        .filter(|id| eligible.iter().any(|a| a.account_id == *id))
        .or_else(|| store.active_api_accounts.get(&provider).map(String::as_str));
    eligible.sort_by(|a, b| {
        (Some(b.account_id.as_str()) == first)
            .cmp(&(Some(a.account_id.as_str()) == first))
            .then_with(|| a.compare_expiry(b))
    });
    eligible
        .into_iter()
        .map(ApiCreditPoolAccount::into_candidate)
        .collect()
}

pub fn current_cycle_key(
    account: &AccountRecord,
    store: &PersistedStore,
    now: DateTime<Utc>,
) -> String {
    let tz = perks::detect_host_iana_tz();
    let today = now.with_timezone(&Local).date_naive();
    let summary = perks::resolve_account_perks(
        account,
        store.default_country.as_deref(),
        tz.as_deref(),
        None,
        true,
    );
    let resets_monthly = summary
        .items
        .iter()
        .find(|p| p.category == "api_credits")
        .is_some_and(|p| p.resets_monthly);
    cycle_key_from_perk(account, resets_monthly, today)
}

fn cycle_key_from_perk(account: &AccountRecord, resets_monthly: bool, today: NaiveDate) -> String {
    if resets_monthly
        && let (Some(iso), _) = next_renewal_for_billing(&account.billing, today)
    {
        return iso;
    }
    today.format("%Y-%m").to_string()
}

fn clamp_day(year: i32, month: u32, day: u32) -> NaiveDate {
    for d in (1..=day).rev() {
        if let Some(dt) = NaiveDate::from_ymd_opt(year, month, d) {
            return dt;
        }
    }
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(NaiveDate::MIN)
}

fn add_months_anchored(anchor_year: i32, anchor_month: u32, anchor_day: u32, add: i32) -> NaiveDate {
    let total = (anchor_year * 12 + (anchor_month as i32 - 1)) + add;
    let y = total.div_euclid(12);
    let m = (total.rem_euclid(12) + 1) as u32;
    clamp_day(y, m, anchor_day)
}

/// Returns `(next_renewal_iso, days_until_renewal)`.
/// - On the renewal date itself (`date == today`), for auto-renewing plans the new billing cycle has
///   already started, so we advance to next month so spent/exhausted state resets ON renewal day.
/// - Stale `next_renewal_date` on an auto-renewing plan rolls forward month-by-month from its anchor day.
pub fn next_renewal_for_billing(
    billing: &BillingInfo,
    today: NaiveDate,
) -> (Option<String>, Option<i64>) {
    if let Some(ref raw) = billing.next_renewal_date
        && let Ok(date) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
    {
        if !billing.auto_renew {
            let days = (date - today).num_days();
            return (Some(date.format("%Y-%m-%d").to_string()), Some(days));
        }
        // Auto-renewing plan: roll forward until strictly after `today`.
        let mut target = date;
        if target <= today {
            let anchor_day = billing
                .renewal_day
                .filter(|d| (1..=31).contains(d))
                .map(u32::from)
                .unwrap_or_else(|| date.day());
            let mut offset = 1i32;
            while target <= today && offset < 240 {
                target = add_months_anchored(date.year(), date.month(), anchor_day, offset);
                offset += 1;
            }
        }
        let days = (target - today).num_days();
        return (Some(target.format("%Y-%m-%d").to_string()), Some(days));
    }
    let Some(day) = billing.renewal_day.filter(|d| (1..=31).contains(d)) else {
        return (None, None);
    };
    let this_month = clamp_day(today.year(), today.month(), u32::from(day));
    // Strictly after today so renewal day starts the fresh cycle immediately.
    let next = if this_month > today {
        this_month
    } else if today.month() == 12 {
        clamp_day(today.year() + 1, 1, u32::from(day))
    } else {
        clamp_day(today.year(), today.month() + 1, u32::from(day))
    };
    let days = (next - today).num_days();
    (Some(next.format("%Y-%m-%d").to_string()), Some(days))
}

pub fn validate_account_key_id(account_id: &str) -> Result<(), String> {
    if account_id.is_empty()
        || account_id.len() > 160
        || account_id
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
    {
        return Err("유효하지 않은 계정 식별자입니다.".into());
    }
    Ok(())
}

pub fn validate_raw_key_shape(key: &str) -> Result<(), String> {
    if key.len() < 16 || key.len() > 512 {
        return Err("API 키 길이가 올바르지 않습니다 (16~512자).".into());
    }
    if !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("API 키는 공백·비ASCII·제어 문자가 없는 영문/숫자/기호여야 합니다.".into());
    }
    Ok(())
}

pub fn validate_key_for_provider(provider: ProviderKind, key: &str) -> Result<(), String> {
    validate_raw_key_shape(key)?;
    // Never accept high-privilege Admin keys or OAuth subscription tokens in the API credit vault.
    if key.starts_with("sk-admin-") || key.starts_with("sk-ant-admin") {
        return Err("보안을 위해 Admin 키는 등록할 수 없습니다. 일반 프로젝트 API 키를 발급해 등록해 주세요.".into());
    }
    if key.starts_with("sk-ant-oat") {
        return Err("구독 OAuth 토큰(sk-ant-oat...)이 아닌 Anthropic Console API 키(sk-ant-api...)를 입력해 주세요.".into());
    }
    match provider {
        ProviderKind::Codex => {
            if key.starts_with("sk-ant-") || key.starts_with("AIza") {
                return Err("다른 서비스(Claude/Google)의 API 키로 보입니다. OpenAI 키(sk-...)를 입력해 주세요.".into());
            }
        }
        ProviderKind::Claude => {
            if key.starts_with("AIza") || key.starts_with("sk-proj-") {
                return Err("다른 서비스(OpenAI/Google)의 API 키로 보입니다. Anthropic 키(sk-ant-...)를 입력해 주세요.".into());
            }
        }
        ProviderKind::Antigravity => {
            if key.starts_with("sk-ant-") || key.starts_with("sk-proj-") {
                return Err("다른 서비스(OpenAI/Claude)의 API 키로 보입니다. Google AI Studio 키(AIza...)를 입력해 주세요.".into());
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub enum DiscoveryTarget<'a> {
    Selected(&'a ApiCreditPoolAccount),
    Ambiguous,
    NoTarget,
}

/// Strictly selects a target account for local API key auto-import.
/// Never guesses when a provider has multiple enabled accounts (even if only one lacks a key)
/// or multiple discovered candidate keys, avoiding misattributing keys across organizations.
pub fn pick_discovery_target<'a>(
    pool: &'a [ApiCreditPoolAccount],
    total_enabled_for_provider: usize,
    provider: ProviderKind,
    candidate_count: usize,
) -> DiscoveryTarget<'a> {
    if candidate_count == 0 {
        return DiscoveryTarget::NoTarget;
    }
    let keyless: Vec<&ApiCreditPoolAccount> = pool
        .iter()
        .filter(|a| a.provider == provider && !a.has_key && a.monthly_allowance_usd > 0.0)
        .collect();
    if keyless.is_empty() {
        return DiscoveryTarget::NoTarget;
    }
    if total_enabled_for_provider != 1 || keyless.len() != 1 || candidate_count != 1 {
        return DiscoveryTarget::Ambiguous;
    }
    DiscoveryTarget::Selected(keyless[0])
}

/// Validates a discovered API key value strictly for the expected provider, rejecting
/// nocap proxy tokens, admin keys, OAuth tokens, and known third-party `sk-*` vendor keys.
pub fn validate_discovered_key_for_provider(provider: ProviderKind, raw: &str) -> Option<String> {
    let tok = raw.trim();
    if tok.len() < 20 || tok.len() > 512 {
        return None;
    }
    if !tok.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    if tok.starts_with("nocap_local_")
        || tok.starts_with("nocap_sess_")
        || tok.starts_with("sk-admin-")
        || tok.starts_with("sk-ant-admin")
        || tok.starts_with("sk-ant-oat")
    {
        return None;
    }
    let matches_provider = match provider {
        ProviderKind::Codex => {
            if tok.starts_with("sk-proj-") {
                tok.len() >= 30
            } else if tok.starts_with("sk-") {
                const THIRD_PARTY_SK_PREFIXES: &[&str] = &[
                    "sk-ant-",
                    "sk-admin-",
                    "sk-or-",
                    "sk-live-",
                    "sk-test-",
                    "sk-ds-",
                    "sk-hf-",
                    "sk-gsk-",
                ];
                !THIRD_PARTY_SK_PREFIXES.iter().any(|p| tok.starts_with(p)) && tok.len() >= 36
            } else {
                false
            }
        }
        ProviderKind::Claude => tok.starts_with("sk-ant-api") && tok.len() >= 30,
        ProviderKind::Antigravity => tok.starts_with("AIza") && tok.len() >= 30,
    };
    if matches_provider && validate_key_for_provider(provider, tok).is_ok() {
        Some(tok.to_owned())
    } else {
        None
    }
}

/// Strictly parses a shell profile line (`[export ]NAME=VALUE`) against an allowlist of official
/// provider env var names so third-party secrets and trailing comments are never sent upstream.
pub fn parse_shell_profile_api_key_line(line: &str) -> Option<(ProviderKind, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let assignment = if let Some(rest) = trimmed.strip_prefix("export") {
        // Must have whitespace after `export` so `exported_var=...` isn't misread.
        let first = rest.chars().next()?;
        if !first.is_ascii_whitespace() {
            return None;
        }
        rest.trim_start()
    } else {
        trimmed
    };
    let (raw_name, raw_val) = assignment.split_once('=')?;
    let provider = match raw_name.trim() {
        "OPENAI_API_KEY" => ProviderKind::Codex,
        "ANTHROPIC_API_KEY" => ProviderKind::Claude,
        "GEMINI_API_KEY" | "GOOGLE_API_KEY" => ProviderKind::Antigravity,
        _ => return None,
    };
    let val_start = raw_val.trim_start();
    let extracted = if let Some(rest) = val_start.strip_prefix('"') {
        let end = rest.find('"')?;
        &rest[..end]
    } else if let Some(rest) = val_start.strip_prefix('\'') {
        let end = rest.find('\'')?;
        &rest[..end]
    } else {
        let end = val_start
            .find(|c: char| c.is_whitespace() || c == '#' || c == ';')
            .unwrap_or(val_start.len());
        &val_start[..end]
    };
    let key = validate_discovered_key_for_provider(provider, extracted)?;
    Some((provider, key))
}

fn is_third_party_openai_base_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    match reqwest::Url::parse(trimmed) {
        Ok(u) => !matches!(
            u.host_str().map(str::to_ascii_lowercase).as_deref(),
            Some("api.openai.com") | Some("127.0.0.1") | Some("localhost") | Some("::1")
        ),
        Err(_) => false,
    }
}

fn line_sets_third_party_openai_base(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let assignment = if let Some(rest) = trimmed.strip_prefix("export") {
        let Some(first) = rest.chars().next() else {
            return false;
        };
        if !first.is_ascii_whitespace() {
            return false;
        }
        rest.trim_start()
    } else {
        trimmed
    };
    let Some((raw_name, raw_val)) = assignment.split_once('=') else {
        return false;
    };
    if !matches!(raw_name.trim(), "OPENAI_BASE_URL" | "OPENAI_API_BASE") {
        return false;
    }
    let val_start = raw_val.trim_start();
    let extracted = if let Some(rest) = val_start.strip_prefix('"') {
        let Some(end) = rest.find('"') else {
            return false;
        };
        &rest[..end]
    } else if let Some(rest) = val_start.strip_prefix('\'') {
        let Some(end) = rest.find('\'') else {
            return false;
        };
        &rest[..end]
    } else {
        let end = val_start
            .find(|c: char| c.is_whitespace() || c == '#' || c == ';')
            .unwrap_or(val_start.len());
        &val_start[..end]
    };
    is_third_party_openai_base_url(extracted)
}

pub fn validate_gemini_model_id(raw: &str) -> Result<String, String> {
    let clean = raw.trim().trim_start_matches("models/");
    if clean.is_empty()
        || clean.len() > 96
        || !clean
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("유효하지 않은 Gemini 모델 ID입니다.".into());
    }
    Ok(clean.to_owned())
}

pub fn mask_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() < 14 {
        return "••••••••".into();
    }
    let prefix_len = if trimmed.starts_with("sk-proj-") {
        8
    } else if trimmed.starts_with("sk-ant-") {
        7
    } else if trimmed.starts_with("AIza") {
        6
    } else {
        4
    };
    let prefix: String = chars.iter().take(prefix_len).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}…{suffix}")
}

pub fn build_keychain_add_line(account_id: &str, raw_key: &str) -> Result<String, String> {
    build_keychain_add_line_for_service(KEYCHAIN_SERVICE, account_id, raw_key)
}

pub fn build_keychain_add_line_for_service(
    service: &str,
    account_id: &str,
    raw_key: &str,
) -> Result<String, String> {
    validate_account_key_id(account_id)?;
    validate_raw_key_shape(raw_key)?;
    let hex = encode_hex(raw_key.as_bytes());
    let line = format!("add-generic-password -U -a \"{account_id}\" -s \"{service}\" -X {hex}\n");
    if line.len() >= 4096 {
        return Err("Keychain 입력 한도를 초과했습니다.".into());
    }
    Ok(line)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn proxy_token_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("nocap")
            .join("proxy_token"),
    )
}

pub fn read_persisted_proxy_token() -> Option<String> {
    let path = proxy_token_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.starts_with("nocap_local_")
        && trimmed.len() >= 40
        && trimmed.len() <= 128
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn load_or_create_proxy_token() -> String {
    if let Some(existing) = read_persisted_proxy_token() {
        return existing;
    }
    let fresh = format!(
        "nocap_local_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    if let Some(path) = proxy_token_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&path)
            {
                let _ = f.write_all(fresh.as_bytes());
            }
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::write(&path, &fresh);
        }
    }
    fresh
}

#[cfg(target_os = "macos")]
async fn write_keychain_line(line: &str) -> Result<(), String> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("macOS Keychain 실행 실패: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("Keychain 쓰기 실패: {e}"))?;
    }
    let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .map_err(|_| "macOS Keychain 저장 시간 초과".to_owned())?
        .map_err(|e| format!("Keychain 완료 대기 실패: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("macOS Keychain 저장 실패 ({})", out.status))
    }
}

#[cfg(target_os = "macos")]
async fn read_keychain_secret(account_id: &str) -> Result<Option<String>, String> {
    read_keychain_secret_for_service(KEYCHAIN_SERVICE, account_id).await
}

#[cfg(target_os = "macos")]
async fn read_keychain_secret_for_service(
    service: &str,
    account_id: &str,
) -> Result<Option<String>, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.args([
        "find-generic-password",
        "-s",
        service,
        "-a",
        account_id,
        "-w",
    ])
    .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "macOS Keychain 읽기 시간 초과".to_owned())?
        .map_err(|e| format!("Keychain 실행 실패: {e}"))?;
    if out.status.code() == Some(44) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(format!("macOS Keychain 읽기 실패 ({})", out.status));
    }
    // `security find-generic-password -w` prints printable ASCII secrets directly as UTF-8
    // without hex wrapping; never heuristically hex-decode (that corrupts genuine hex keys!).
    let secret = String::from_utf8(out.stdout)
        .map_err(|_| "Keychain 키 UTF-8 디코딩 오류".to_owned())?
        .trim()
        .to_owned();
    if secret.is_empty() {
        Ok(None)
    } else {
        Ok(Some(secret))
    }
}

#[cfg(target_os = "macos")]
async fn delete_keychain_secret(account_id: &str) -> Result<(), String> {
    delete_keychain_secret_for_service(KEYCHAIN_SERVICE, account_id).await
}

#[cfg(target_os = "macos")]
async fn delete_keychain_secret_for_service(
    service: &str,
    account_id: &str,
) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.args([
        "delete-generic-password",
        "-s",
        service,
        "-a",
        account_id,
    ])
    .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "macOS Keychain 삭제 시간 초과".to_owned())?
        .map_err(|e| format!("Keychain 실행 실패: {e}"))?;
    if out.status.success() || out.status.code() == Some(44) {
        Ok(())
    } else {
        Err(format!("macOS Keychain 삭제 실패 ({})", out.status))
    }
}

pub fn scrub_secret(text: &str, secret: &str) -> String {
    if secret.len() >= 8 {
        text.replace(secret, "[REDACTED]")
    } else {
        text.to_owned()
    }
}

pub fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v["error"]["message"]
            .as_str()
            .or_else(|| v["message"].as_str())
    {
        return msg.chars().take(240).collect();
    }
    body.trim().chars().take(200).collect()
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| s.clamp(5, 600))
}

fn pick_forwarded_response_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    const EXACT: &[&str] = &[
        "retry-after",
        "request-id",
        "x-request-id",
        "x-should-retry",
        "openai-processing-ms",
    ];
    let mut out = Vec::new();
    for (k, v) in headers {
        let name = k.as_str();
        if EXACT.contains(&name)
            || name.starts_with("x-ratelimit-")
            || name.starts_with("anthropic-ratelimit-")
        {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

/// Structured, provider-aware upstream error classification.
/// Prevents temporary RPM/TPM/RPD 429s (especially Gemini's "exceeded your current quota")
/// or echoed user text in 400 responses from permanently marking an account exhausted for the month.
pub fn classify_upstream_error(
    provider: ProviderKind,
    status: u16,
    body: &str,
    retry_after_secs: Option<u64>,
) -> UpstreamFailure {
    if status == 402 {
        return UpstreamFailure::Exhausted;
    }
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let err_code = v["error"]["code"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let err_type = v["error"]["type"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let err_msg = v["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();

    match (provider, status) {
        (ProviderKind::Codex, 404) if v["error"]["code"] == "model_not_found" => {
            UpstreamFailure::Unsupported
        }
        (ProviderKind::Codex, 400)
            if v["error"]["code"] == "unsupported_value"
                && matches!(
                    v["error"]["param"].as_str(),
                    Some("stream" | "reasoning.summary")
                ) =>
        {
            UpstreamFailure::Unsupported
        }
        (ProviderKind::Codex, 429) => {
            if matches!(
                err_code.as_str(),
                "insufficient_quota" | "billing_hard_limit_reached" | "credit_balance_exhausted"
            ) || matches!(
                err_type.as_str(),
                "insufficient_quota" | "credit_balance_exhausted"
            ) {
                UpstreamFailure::Exhausted
            } else {
                UpstreamFailure::Cooldown(Duration::from_secs(retry_after_secs.unwrap_or(30)))
            }
        }
        (ProviderKind::Claude, 400 | 429) => {
            if err_type == "insufficient_credit"
                || err_code == "credit_balance_exhausted"
                || err_msg.contains("credit balance is too low")
            {
                UpstreamFailure::Exhausted
            } else if status == 429 {
                UpstreamFailure::Cooldown(Duration::from_secs(retry_after_secs.unwrap_or(30)))
            } else {
                UpstreamFailure::Fatal
            }
        }
        (ProviderKind::Antigravity, 400) => {
            let body = body.to_ascii_lowercase();
            if [
                "api_key_invalid",
                "api key not valid",
                "api_key_expired",
                "api key expired",
            ]
            .iter()
            .any(|marker| body.contains(marker))
            {
                UpstreamFailure::AuthInvalid
            } else {
                UpstreamFailure::Fatal
            }
        }
        (ProviderKind::Antigravity, 429) => {
            let per_day = v["error"]["details"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|d| d["violations"].as_array().into_iter().flatten())
                .any(|q| {
                    q["quotaId"]
                        .as_str()
                        .is_some_and(|id| id.contains("PerDay"))
                });
            let secs = retry_after_secs.unwrap_or(if per_day { 600 } else { 60 });
            UpstreamFailure::Cooldown(Duration::from_secs(secs))
        }
        (_, 401 | 403) => UpstreamFailure::AuthInvalid,
        (_, 500..=599) => UpstreamFailure::Transient,
        _ => UpstreamFailure::Fatal,
    }
}

pub fn infer_provider_from_model(model: &str) -> Option<ProviderKind> {
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("claude") {
        Some(ProviderKind::Claude)
    } else if m.starts_with("gemini") {
        Some(ProviderKind::Antigravity)
    } else if m.starts_with("gpt") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        Some(ProviderKind::Codex)
    } else {
        None
    }
}

pub fn default_studio_model(provider: ProviderKind, verified: &[String]) -> String {
    const DENY_SUFFIXES: &[&str] = &[
        "-pro",
        "-tts",
        "-audio",
        "-image",
        "-live",
        "-realtime",
        "-search",
        "deep-research",
    ];
    let preferred: &[&str] = match provider {
        ProviderKind::Codex => &["gpt-5.4", "gpt-5.2", "gpt-5", "gpt-4.1", "gpt-4o"],
        ProviderKind::Claude => &[
            "claude-sonnet-4-6",
            "claude-opus-4-6",
            "claude-sonnet-4-5",
            "claude-opus-4-5",
        ],
        ProviderKind::Antigravity => &[
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-3-pro-preview",
        ],
    };
    // 1. Exact match first (prevents `gpt-5.4-pro` or `gemini-2.5-pro-preview-tts` from beating base model).
    for p in preferred {
        if let Some(hit) = verified.iter().find(|v| v.as_str() == *p) {
            return hit.clone();
        }
    }
    // 2. Prefix match (e.g. dated snapshot `claude-sonnet-4-6-20260201`) excluding expensive/specialized variants.
    for p in preferred {
        let prefix = format!("{p}-");
        if let Some(hit) = verified.iter().find(|v| {
            v.starts_with(&prefix) && {
                let tail = v[p.len()..].to_ascii_lowercase();
                !DENY_SUFFIXES.iter().any(|d| tail.contains(d))
            }
        }) {
            return hit.clone();
        }
    }
    if let Some(safe_first) = verified.iter().find(|v| {
        let l = v.to_ascii_lowercase();
        !DENY_SUFFIXES.iter().any(|d| l.contains(d))
    }) {
        return safe_first.clone();
    }
    if let Some(first) = verified.first() {
        return first.clone();
    }
    preferred[0].to_owned()
}

fn extract_curated_models(provider: ProviderKind, body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = match provider {
        ProviderKind::Codex | ProviderKind::Claude => body["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect(),
        ProviderKind::Antigravity => body["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| {
                m["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("generateContent")))
            })
            .filter_map(|m| {
                m["name"]
                    .as_str()
                    .map(|n| n.trim_start_matches("models/").to_owned())
            })
            .collect(),
    };
    ids.retain(|id| match provider {
        ProviderKind::Codex => {
            let l = id.to_ascii_lowercase();
            (l.starts_with("gpt-") || l.starts_with("o3") || l.starts_with("o4") || l.starts_with("o1"))
                && !l.contains("audio")
                && !l.contains("transcribe")
                && !l.contains("tts")
                && !l.contains("embedding")
                && !l.contains("realtime")
                && !l.contains("codex")
        }
        ProviderKind::Claude => id.starts_with("claude-"),
        ProviderKind::Antigravity => {
            let l = id.to_ascii_lowercase();
            l.starts_with("gemini-")
                && !l.contains("embedding")
                && !l.contains("-tts")
                && !l.contains("-audio")
                && !l.contains("-live")
        }
    });
    ids.sort();
    ids.dedup();
    ids.reverse();
    ids.truncate(24);
    ids
}

fn estimate_image_cost_usd(body: &Value, quality: &str, size: &str, count: usize) -> f64 {
    // Prefer exact token usage when OpenAI returns gpt-image-1 usage breakdown.
    let u = &body["usage"];
    if u.is_object() {
        let inp_text = u["input_tokens_details"]["text_tokens"].as_u64().unwrap_or(0) as f64;
        let inp_img = u["input_tokens_details"]["image_tokens"].as_u64().unwrap_or(0) as f64;
        let out_img = u["output_tokens"].as_u64().unwrap_or(0) as f64;
        if inp_text + inp_img + out_img > 0.0 {
            let cost = (inp_text * 5.0 + inp_img * 10.0 + out_img * 40.0) / 1_000_000.0;
            return (cost * 1_000_000.0).round() / 1_000_000.0;
        }
    }
    let size_mult = if size == "1024x1024" { 1.0 } else { 1.5 };
    let unit = match quality {
        "low" => 0.011,
        "high" => 0.167,
        _ => 0.042,
    };
    ((unit * size_mult * count as f64) * 1_000_000.0).round() / 1_000_000.0
}

/// Estimated API credit cost in USD per 1M tokens, respecting provider-specific token semantics:
/// - OpenAI: `input_tokens` INCLUDES `cache_read_tokens` (subtract cached before billing).
/// - Anthropic: `input_tokens` EXCLUDES `cache_read_tokens` and `cache_write_tokens` (add 0.1x read, 1.25x write).
/// - Gemini: `output_tokens` already includes `thoughtsTokenCount` from `extract_json_usage`.
pub fn estimate_cost_usd_usage(provider: ProviderKind, model: &str, usage: ApiUsage) -> f64 {
    let m = model.to_ascii_lowercase();
    let (in_per_m, out_per_m) = match provider {
        ProviderKind::Codex => {
            if m.contains("mini") || m.contains("nano") {
                (0.40, 1.60)
            } else if m.contains("-pro") {
                (15.0, 60.0)
            } else {
                (2.50, 10.0)
            }
        }
        ProviderKind::Claude => {
            if m.contains("haiku") {
                (1.00, 5.00)
            } else if m.contains("opus-4-5")
                || m.contains("opus-4-6")
                || m.contains("opus-5")
                || m.contains("fable")
            {
                (5.00, 25.0)
            } else if m.contains("opus") {
                (15.0, 75.0)
            } else {
                (3.00, 15.0)
            }
        }
        ProviderKind::Antigravity => {
            if m.contains("flash") {
                (0.30, 2.50)
            } else {
                (1.25, 10.0)
            }
        }
    };
    let (uncached, cache_read, cache_write) = match provider {
        ProviderKind::Claude => (
            usage.input_tokens as f64,
            usage.cache_read_tokens as f64,
            usage.cache_write_tokens as f64,
        ),
        ProviderKind::Codex | ProviderKind::Antigravity => (
            usage.input_tokens.saturating_sub(usage.cache_read_tokens) as f64,
            usage.cache_read_tokens as f64,
            0.0,
        ),
    };
    let out = usage.output_tokens as f64;
    let cost = (uncached * in_per_m
        + cache_read * (in_per_m * 0.1)
        + cache_write * (in_per_m * 1.25)
        + out * out_per_m)
        / 1_000_000.0;
    (cost * 1_000_000.0).round() / 1_000_000.0
}

pub fn extract_json_usage(v: &Value) -> ApiUsage {
    let u = &v["usage"];
    if u.is_object() {
        let inp = u["input_tokens"]
            .as_u64()
            .or_else(|| u["prompt_tokens"].as_u64())
            .unwrap_or(0);
        let outp = u["output_tokens"]
            .as_u64()
            .or_else(|| u["completion_tokens"].as_u64())
            .unwrap_or(0);
        let cache_read = u["cache_read_input_tokens"]
            .as_u64()
            .or_else(|| u["input_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| u["prompt_tokens_details"]["cached_tokens"].as_u64())
            .unwrap_or(0);
        let cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        return ApiUsage {
            input_tokens: inp,
            output_tokens: outp,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
        };
    }
    let um = &v["usageMetadata"];
    if um.is_object() {
        let candidates = um["candidatesTokenCount"].as_u64().unwrap_or(0);
        let thoughts = um["thoughtsTokenCount"].as_u64().unwrap_or(0);
        return ApiUsage {
            input_tokens: um["promptTokenCount"].as_u64().unwrap_or(0),
            output_tokens: candidates.saturating_add(thoughts),
            cache_read_tokens: um["cachedContentTokenCount"].as_u64().unwrap_or(0),
            cache_write_tokens: 0,
        };
    }
    ApiUsage::default()
}

pub fn scan_sse_usage_struct(chunk: &str) -> ApiUsage {
    let mut acc = ApiUsage::default();
    for line in chunk.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty()
            || data == "[DONE]"
            || !(data.contains("token") || data.contains("Token"))
        {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(data) {
            acc.merge_max(extract_json_usage(&v));
            if v["response"]["usage"].is_object() {
                acc.merge_max(extract_json_usage(&v["response"]));
            }
            if v["message"]["usage"].is_object() {
                acc.merge_max(extract_json_usage(&v["message"]));
            }
        }
    }
    acc
}

fn extract_openai_message_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item["text"].as_str() {
                parts.push(t);
            } else if let Some(s) = item.as_str() {
                parts.push(s);
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn openai_chat_to_anthropic_messages(v: &Value, streaming: bool) -> Result<Value, &'static str> {
    for field in ["tools", "tool_choice", "functions", "function_call"] {
        if v.get(field).is_some() {
            return Err(field);
        }
    }
    let mut system_parts = Vec::new();
    let mut msgs = Vec::new();
    if let Some(arr) = v["messages"].as_array() {
        for m in arr {
            for field in ["tool_calls", "function_call"] {
                if m.get(field).is_some() {
                    return Err(field);
                }
            }
            if m["content"].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|p| p["type"] == "image_url" || p.get("image_url").is_some())
            }) {
                return Err("image_url");
            }
            let role = m["role"].as_str().unwrap_or("user");
            if matches!(role, "tool" | "function") {
                return Err("messages.role");
            }
            let content = extract_openai_message_text(&m["content"]);
            if role == "system" || role == "developer" {
                if !content.is_empty() {
                    system_parts.push(content);
                }
            } else if !content.is_empty() {
                msgs.push(json!({
                    "role": if role == "assistant" { "assistant" } else { "user" },
                    "content": content,
                }));
            }
        }
    }
    let mut out = json!({
        "model": v["model"].as_str().unwrap_or("claude-sonnet-4-6"),
        "max_tokens": v["max_tokens"].as_u64().or_else(|| v["max_completion_tokens"].as_u64()).unwrap_or(4096),
        "messages": msgs,
        "stream": streaming,
    });
    if !system_parts.is_empty() {
        out["system"] = json!(system_parts.join("\n\n"));
    }
    if let Some(temp) = v["temperature"].as_f64() {
        out["temperature"] = json!(temp);
    }
    if let Some(stop) = v["stop"].as_str() {
        out["stop_sequences"] = json!([stop]);
    } else if let Some(stops) = v["stop"].as_array() {
        let seqs: Vec<&str> = stops.iter().filter_map(Value::as_str).collect();
        if !seqs.is_empty() {
            out["stop_sequences"] = json!(seqs);
        }
    }
    Ok(out)
}

fn map_anthropic_stop_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    }
}

fn anthropic_messages_to_openai_chat(v: &Value, requested_model: &str) -> Value {
    let mut text = String::new();
    if let Some(arr) = v["content"].as_array() {
        for b in arr {
            if b["type"].as_str() == Some("text")
                && let Some(t) = b["text"].as_str()
            {
                text.push_str(t);
            }
        }
    }
    let inp = v["usage"]["input_tokens"].as_u64().unwrap_or(0);
    let outp = v["usage"]["output_tokens"].as_u64().unwrap_or(0);
    let finish = map_anthropic_stop_reason(v["stop_reason"].as_str());
    json!({
        "id": v["id"].as_str().unwrap_or("chatcmpl-nocap"),
        "object": "chat.completion",
        "created": Utc::now().timestamp(),
        "model": v["model"].as_str().unwrap_or(requested_model),
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": text },
            "finish_reason": finish
        }],
        "usage": {
            "prompt_tokens": inp,
            "completion_tokens": outp,
            "total_tokens": inp.saturating_add(outp)
        }
    })
}

fn dedup_citations(items: Vec<StudioCitation>) -> Vec<StudioCitation> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|c| seen.insert(c.url.clone()))
        .take(12)
        .collect()
}

pub fn build_openai_models_list(store: &PersistedStore) -> Value {
    let now = Utc::now();
    let pool = build_credit_pool(store, now);
    let mut seen = std::collections::HashSet::new();
    let mut data = Vec::new();
    for acc in pool.iter().filter(|a| a.has_key && !a.exhausted && a.monthly_allowance_usd > 0.0) {
        let models = if acc.verified_models.is_empty() {
            vec![default_studio_model(acc.provider, &[])]
        } else {
            acc.verified_models.clone()
        };
        for id in models {
            if seen.insert(id.clone()) {
                data.push(json!({
                    "id": id,
                    "object": "model",
                    "created": now.timestamp(),
                    "owned_by": acc.provider.display_name(),
                }));
            }
        }
    }
    json!({ "object": "list", "data": data })
}

// ============================================================================
// Live API Credit Balance & Official Admin Costs API Sync
// ============================================================================

const KRW_PER_USD_ESTIMATE: f64 = 1450.0;

pub fn validate_admin_key_for_provider<'a>(
    provider: ProviderKind,
    raw_key: &'a str,
) -> Result<&'a str, String> {
    let trimmed = raw_key.trim();
    validate_raw_key_shape(trimmed)?;
    match provider {
        ProviderKind::Codex => {
            if !trimmed.starts_with("sk-admin-") {
                return Err(
                    "OpenAI 공식 비용 조회에는 일반 키(sk-proj-)가 아닌 조직 Admin Key(sk-admin-...)가 필요합니다. platform.openai.com/settings/organization/admin-keys에서 발급해 주세요."
                        .into(),
                );
            }
            Ok(trimmed)
        }
        ProviderKind::Claude => {
            if !trimmed.starts_with("sk-ant-admin") {
                return Err(
                    "Anthropic 공식 비용 조회에는 일반 키(sk-ant-api03-)가 아닌 Admin Key(sk-ant-admin...)가 필요합니다. platform.claude.com/settings/admin-keys에서 발급해 주세요."
                        .into(),
                );
            }
            Ok(trimmed)
        }
        ProviderKind::Antigravity => Err(
            "Google AI Studio는 Admin API Key 비용 조회를 지원하지 않습니다. '웹 콘솔 잔액 동기화'를 사용해 주세요."
                .into(),
        ),
    }
}

fn subtract_one_month_clamped(date: NaiveDate) -> NaiveDate {
    let (year, month) = if date.month() == 1 {
        (date.year() - 1, 12)
    } else {
        (date.year(), date.month() - 1)
    };
    let mut day = date.day().min(31);
    while day >= 1 {
        if let Some(d) = NaiveDate::from_ymd_opt(year, month, day) {
            return d;
        }
        day -= 1;
    }
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(date)
}

pub(crate) fn active_cycle_bounds(
    acc: &AccountRecord,
    store: &PersistedStore,
    now: DateTime<Utc>,
) -> (String, DateTime<Utc>, DateTime<Utc>) {
    let tz = perks::detect_host_iana_tz();
    let today = now.with_timezone(&Local).date_naive();
    let summary = perks::resolve_account_perks(
        acc,
        store.default_country.as_deref(),
        tz.as_deref(),
        None,
        true,
    );
    let resets_monthly = summary
        .items
        .iter()
        .find(|p| p.category == "api_credits")
        .is_some_and(|p| p.resets_monthly);
    let cycle = cycle_key_from_perk(acc, resets_monthly, today);

    let start_date = if resets_monthly {
        let (next_iso, _) = next_renewal_for_billing(&acc.billing, today);
        next_iso
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .map(subtract_one_month_clamped)
            .filter(|d| *d <= today)
            .unwrap_or_else(|| NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today))
    } else {
        NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today)
    };

    let start_utc = start_date
        .and_hms_opt(0, 0, 0)
        .map(|dt| dt.and_utc())
        .unwrap_or(now - chrono::Duration::days(30));
    let end_utc = now + chrono::Duration::days(1);
    (cycle, start_utc.min(now), end_utc)
}

fn apply_admin_spend_to_meta(
    meta: &mut ApiCreditVaultMeta,
    live_spent_usd: f64,
    cycle: &str,
    now: DateTime<Utc>,
) {
    let rounded = (live_spent_usd.max(0.0) * 100.0).round() / 100.0;
    let local_spent = if meta.cycle_key.as_deref() == Some(cycle) {
        meta.spent_usd.max(0.0)
    } else {
        0.0
    };
    let prev_synced_at = meta.live_synced_at;
    let prev_cycle_matches = meta.live_cycle_key.as_deref() == Some(cycle);
    let prev_web_spent = meta.live_spent_usd;
    let keep_web_remaining = prev_cycle_matches
        && meta.live_balance_source.as_deref() == Some("web_console")
        && meta.live_remaining_usd.is_some()
        && prev_synced_at.is_some_and(|t| (now - t).num_hours() < 6);

    meta.live_sync_error = None;
    meta.live_synced_at = Some(now);
    meta.live_cycle_key = Some(cycle.to_owned());
    meta.live_baseline_local_spent_usd = local_spent;
    if keep_web_remaining {
        if let (Some(prev_rem), Some(prev_spent)) = (meta.live_remaining_usd, prev_web_spent)
            && rounded > prev_spent
        {
            let delta = rounded - prev_spent;
            meta.live_remaining_usd = Some(round_usd_cents((prev_rem - delta).max(0.0)));
            meta.live_spent_usd = Some(rounded);
        }
    } else {
        meta.live_spent_usd = Some(rounded);
        meta.live_remaining_usd = None;
        meta.live_balance_source = Some("admin_api".into());
    }
}

fn parse_json_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => s.trim().replace(',', "").parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

pub fn parse_openai_costs_response(val: &Value) -> (f64, Option<String>) {
    let mut sum = 0.0f64;
    if let Some(buckets) = val.get("data").and_then(Value::as_array) {
        for bucket in buckets {
            if let Some(results) = bucket.get("results").and_then(Value::as_array) {
                for r in results {
                    let currency = r
                        .pointer("/amount/currency")
                        .and_then(Value::as_str)
                        .unwrap_or("usd");
                    if !currency.eq_ignore_ascii_case("usd") {
                        continue;
                    }
                    if let Some(v) = r.pointer("/amount/value").and_then(parse_json_f64)
                        && v >= 0.0
                    {
                        sum += v;
                    }
                }
            }
        }
    }
    let next_page = if val.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
        val.get("next_page")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    (sum, next_page)
}

/// Parses Anthropic `/v1/organizations/cost_report` OR `/v1/organizations/analytics/cost` JSON.
/// Both Anthropic endpoints report `amount` in **USD cents** (lowest currency units) -> divide by 100.
pub fn parse_anthropic_costs_response(val: &Value) -> (f64, Option<String>) {
    let mut cents_sum = 0.0f64;
    if let Some(buckets) = val.get("data").and_then(Value::as_array) {
        for bucket in buckets {
            if let Some(results) = bucket.get("results").and_then(Value::as_array) {
                for r in results {
                    let currency = r
                        .get("currency")
                        .or_else(|| r.pointer("/cost/currency"))
                        .and_then(Value::as_str)
                        .unwrap_or("USD");
                    if !currency.eq_ignore_ascii_case("usd") {
                        continue;
                    }
                    if let Some(cents) = r
                        .get("amount")
                        .or_else(|| r.pointer("/cost/amount"))
                        .and_then(parse_json_f64)
                        && cents >= 0.0
                    {
                        cents_sum += cents;
                    }
                }
            } else if let Some(cents) = bucket
                .get("amount")
                .or_else(|| bucket.pointer("/cost/amount"))
                .and_then(parse_json_f64)
                && cents >= 0.0
            {
                cents_sum += cents;
            }
        }
    }
    let next_page = if val.get("has_more").and_then(Value::as_bool).unwrap_or(false) {
        val.get("next_page")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    (cents_sum / 100.0, next_page)
}

async fn fetch_openai_admin_costs(
    http: &reqwest::Client,
    admin_key: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<f64, String> {
    let mut total = 0.0f64;
    let mut page: Option<String> = None;
    let start_ts = start_utc.timestamp();
    let end_ts = end_utc.timestamp();

    for _ in 0..10 {
        let mut params: Vec<(&str, String)> = vec![
            ("start_time", start_ts.to_string()),
            ("end_time", end_ts.to_string()),
            ("bucket_width", "1d".into()),
            ("limit", "31".into()),
        ];
        if let Some(ref p) = page {
            params.push(("page", p.clone()));
        }
        let resp = http
            .get(format!("{OPENAI_API_BASE}/v1/organization/costs"))
            .bearer_auth(admin_key)
            .query(&params)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| scrub_secret(&format!("OpenAI Costs API 네트워크 오류: {e}"), admin_key))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let msg = scrub_secret(&extract_error_message(&body), admin_key);
            return Err(format!("OpenAI Costs API 오류 (HTTP {}): {msg}", status.as_u16()));
        }
        let val: Value = serde_json::from_str(&body)
            .map_err(|e| format!("OpenAI Costs API 응답 파싱 실패: {e}"))?;
        let (page_sum, next_page) = parse_openai_costs_response(&val);
        total += page_sum;
        match next_page {
            Some(next) => page = Some(next),
            None => break,
        }
    }
    Ok((total * 100.0).round() / 100.0)
}

async fn fetch_anthropic_admin_costs(
    http: &reqwest::Client,
    admin_key: &str,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> Result<f64, String> {
    async fn fetch_path(
        http: &reqwest::Client,
        admin_key: &str,
        path: &str,
        beta_header: Option<&str>,
        start_iso: &str,
        end_iso: &str,
    ) -> Result<f64, (u16, String)> {
        let mut total = 0.0f64;
        let mut page: Option<String> = None;
        for _ in 0..10 {
            let mut params: Vec<(&str, String)> = vec![
                ("starting_at", start_iso.to_owned()),
                ("ending_at", end_iso.to_owned()),
                ("bucket_width", "1d".into()),
                ("limit", "31".into()),
            ];
            if let Some(ref p) = page {
                params.push(("page", p.clone()));
            }
            let mut req = http
                .get(format!("{ANTHROPIC_API_BASE}{path}"))
                .header("x-api-key", admin_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .query(&params)
                .timeout(Duration::from_secs(15));
            if let Some(beta) = beta_header {
                req = req.header("anthropic-beta", beta);
            }
            let resp = req.send().await.map_err(|e| {
                (
                    0,
                    scrub_secret(&format!("Anthropic Costs API 네트워크 오류: {e}"), admin_key),
                )
            })?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                let msg = scrub_secret(&extract_error_message(&body), admin_key);
                return Err((
                    status.as_u16(),
                    format!("Anthropic Costs API 오류 (HTTP {}): {msg}", status.as_u16()),
                ));
            }
            let val: Value = serde_json::from_str(&body)
                .map_err(|e| (0, format!("Anthropic Costs API 응답 파싱 실패: {e}")))?;
            let (page_sum, next_page) = parse_anthropic_costs_response(&val);
            total += page_sum;
            match next_page {
                Some(next) => page = Some(next),
                None => break,
            }
        }
        Ok((total * 100.0).round() / 100.0)
    }

    let start_iso = start_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let end_iso = end_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match fetch_path(
        http,
        admin_key,
        "/v1/organizations/cost_report",
        None,
        &start_iso,
        &end_iso,
    )
    .await
    {
        Ok(total) => Ok(total),
        Err((404 | 410, _)) => fetch_path(
            http,
            admin_key,
            "/v1/organizations/analytics/cost",
            Some("analytics-usage-cost-2026-08-24"),
            &start_iso,
            &end_iso,
        )
        .await
        .map_err(|(_, msg)| msg),
        Err((_, msg)) => Err(msg),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WebCreditBalanceMatch {
    pub remaining_usd: f64,
    pub total_usd: Option<f64>,
    pub spent_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WebCreditBalanceOutcome {
    Matched(WebCreditBalanceMatch),
    EmailMismatch {
        expected_email: String,
        detected_email: String,
    },
    NotFound,
}

fn round_usd_cents(v: f64) -> f64 {
    (v.max(0.0) * 100.0).round() / 100.0
}

fn is_plausible_balance_usd(v: f64) -> bool {
    v.is_finite() && (0.0..=100_000.0).contains(&v)
}

/// Extracts the first USD (or KRW->USD when `allow_krw` is true) currency figure in `segment`,
/// rejecting pricing rates like `$200/mo`, `$5 / 1M tokens`, `$20/seat`.
fn extract_currency_usd(segment: &str, allow_krw: bool) -> Option<f64> {
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let (is_krw, start_num) = if segment[i..].starts_with("US$") {
            (false, i + 3)
        } else if segment[i..].starts_with("USD") && bytes.get(i + 3).is_some_and(|b| b.is_ascii_whitespace() || *b == b'$') {
            let mut j = i + 3;
            while j < bytes.len() && (bytes[j].is_ascii_whitespace() || bytes[j] == b'$') {
                j += 1;
            }
            (false, j)
        } else if bytes[i] == b'$' {
            (false, i + 1)
        } else if allow_krw && segment[i..].starts_with('₩') {
            (true, i + '₩'.len_utf8())
        } else if allow_krw && segment[i..].starts_with("KRW") {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            (true, j)
        } else {
            let ch = segment[i..].chars().next()?;
            i += ch.len_utf8();
            continue;
        };

        let mut j = start_num;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let num_start = j;
        let mut saw_digit = false;
        let mut saw_dot = false;
        while j < bytes.len() {
            let b = bytes[j];
            if b.is_ascii_digit() {
                saw_digit = true;
                j += 1;
            } else if b == b',' && saw_digit && !saw_dot {
                j += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                j += 1;
            } else {
                break;
            }
        }
        if saw_digit {
            let suffix = segment[j..].trim_start().to_ascii_lowercase();
            let is_rate_or_unit = suffix.starts_with("/mo")
                || suffix.starts_with("/month")
                || suffix.starts_with("/yr")
                || suffix.starts_with("/year")
                || suffix.starts_with("/seat")
                || suffix.starts_with("/1m")
                || suffix.starts_with("/m ")
                || suffix.starts_with("per ")
                || suffix.starts_with("/월")
                || suffix.starts_with("tokens");
            if !is_rate_or_unit {
                let cleaned = segment[num_start..j].replace(',', "");
                if let Ok(raw) = cleaned.parse::<f64>() {
                    let usd = if is_krw {
                        raw / KRW_PER_USD_ESTIMATE
                    } else {
                        raw
                    };
                    if is_plausible_balance_usd(usd) {
                        return Some(round_usd_cents(usd));
                    }
                }
            }
        }
        let ch = segment[i..].chars().next()?;
        i += ch.len_utf8();
    }
    None
}

fn extract_labeled_usd(lines: &[&str], labels: &[&str], allow_krw: bool) -> Option<f64> {
    for (idx, line) in lines.iter().enumerate() {
        let low = line.to_ascii_lowercase();
        for label in labels {
            if let Some(pos) = low.find(label) {
                // First try the remainder of the same line after the matched label
                let after = &line[pos + label.len()..];
                if let Some(v) = extract_currency_usd(after, allow_krw) {
                    return Some(v);
                }
                // Then check the immediately following 1..=2 lines (SPA stat card layout: Label\n$487.25)
                for offset in 1..=2 {
                    if let Some(next_line) = lines.get(idx + offset) {
                        if next_line.len() <= 80
                            && let Some(v) = extract_currency_usd(next_line, allow_krw)
                        {
                            return Some(v);
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_structured_credit_json(
    provider: ProviderKind,
    payload: &Value,
    now_ts: i64,
) -> Option<WebCreditBalanceMatch> {
    match provider {
        ProviderKind::Codex => {
            // OpenAI credit_grants shape: { total_granted, total_used, total_available, grants: { data: [...] } }
            if let Some(avail) = payload.get("total_available").and_then(parse_json_f64)
                && is_plausible_balance_usd(avail)
            {
                let total = payload
                    .get("total_granted")
                    .and_then(parse_json_f64)
                    .filter(|v| is_plausible_balance_usd(*v) && *v > 0.0)
                    .map(round_usd_cents);
                let spent = payload
                    .get("total_used")
                    .and_then(parse_json_f64)
                    .filter(|v| is_plausible_balance_usd(*v))
                    .map(round_usd_cents);
                return Some(WebCreditBalanceMatch {
                    remaining_usd: round_usd_cents(avail),
                    total_usd: total,
                    spent_usd: spent,
                });
            }
            if let Some(grants) = payload
                .pointer("/grants/data")
                .or_else(|| payload.get("data"))
                .and_then(Value::as_array)
            {
                let mut total = 0.0;
                let mut used = 0.0;
                let mut matched = false;
                for g in grants {
                    let expired = g
                        .get("expires_at")
                        .and_then(Value::as_i64)
                        .is_some_and(|exp| exp > 0 && exp <= now_ts);
                    if expired {
                        continue;
                    }
                    if let Some(ga) = g.get("grant_amount").and_then(parse_json_f64) {
                        let ua = g
                            .get("used_amount")
                            .and_then(parse_json_f64)
                            .unwrap_or(0.0);
                        total += ga.max(0.0);
                        used += ua.max(0.0);
                        matched = true;
                    }
                }
                if matched && is_plausible_balance_usd(total) {
                    return Some(WebCreditBalanceMatch {
                        remaining_usd: round_usd_cents((total - used).max(0.0)),
                        total_usd: Some(round_usd_cents(total)),
                        spent_usd: Some(round_usd_cents(used)),
                    });
                }
            }
            None
        }
        ProviderKind::Claude => {
            // Anthropic Console prepaid/credits JSON typically stores `amount` in cents (`currency: "USD"`).
            if let Some(cents) = payload
                .get("amount")
                .or_else(|| payload.get("amount_cents"))
                .or_else(|| payload.get("remaining_cents"))
                .or_else(|| payload.get("balance_cents"))
                .or_else(|| payload.pointer("/credit_balance/amount"))
                .and_then(parse_json_f64)
            {
                let usd = cents / 100.0;
                if is_plausible_balance_usd(usd) {
                    return Some(WebCreditBalanceMatch {
                        remaining_usd: round_usd_cents(usd),
                        total_usd: None,
                        spent_usd: None,
                    });
                }
            }
            if let Some(usd) = payload
                .get("remaining_usd")
                .or_else(|| payload.get("credit_balance_usd"))
                .and_then(parse_json_f64)
                && is_plausible_balance_usd(usd)
            {
                return Some(WebCreditBalanceMatch {
                    remaining_usd: round_usd_cents(usd),
                    total_usd: None,
                    spent_usd: None,
                });
            }
            None
        }
        ProviderKind::Antigravity => None,
    }
}

/// Pure, deterministic parser for Web Console API Credit balance captures across OpenAI Platform,
/// Claude Console, and Google Cloud Billing. Enforces strict email identity verification.
pub fn parse_web_credit_balance(
    provider: ProviderKind,
    expected_email: Option<&str>,
    detected_email: Option<&str>,
    json_payload: Option<&Value>,
    body_text: Option<&str>,
    monthly_allowance: f64,
) -> WebCreditBalanceOutcome {
    fn norm(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|v| !v.is_empty())
    }
    if let (Some(expected), Some(detected)) = (norm(expected_email), norm(detected_email))
        && !expected.eq_ignore_ascii_case(detected)
    {
        return WebCreditBalanceOutcome::EmailMismatch {
            expected_email: expected.to_owned(),
            detected_email: detected.to_owned(),
        };
    }

    let now_ts = Utc::now().timestamp();
    if let Some(mut m) = json_payload.and_then(|v| parse_structured_credit_json(provider, v, now_ts))
    {
        if m.total_usd.is_none() && monthly_allowance > 0.0 {
            m.total_usd = Some(round_usd_cents(monthly_allowance.max(m.remaining_usd)));
        }
        if m.spent_usd.is_none()
            && let Some(total) = m.total_usd
        {
            m.spent_usd = Some(round_usd_cents((total - m.remaining_usd).max(0.0)));
        }
        return WebCreditBalanceOutcome::Matched(m);
    }

    let Some(text) = body_text.map(str::trim).filter(|s| !s.is_empty()) else {
        return WebCreditBalanceOutcome::NotFound;
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let (remaining_labels, spent_labels, total_labels, allow_krw): (&[&str], &[&str], &[&str], bool) =
        match provider {
            ProviderKind::Codex => (
                &[
                    "credit balance",
                    "available credit",
                    "available credits",
                    "remaining balance",
                    "remaining credit",
                    "remaining credits",
                    "크레딧 잔액",
                    "남은 크레딧",
                ],
                &[
                    "total used",
                    "current spend",
                    "month-to-date",
                    "spent this month",
                    "이번 달 사용",
                    "사용 금액",
                ],
                &["total granted", "granted", "credit grant", "총 지급"],
                false,
            ),
            ProviderKind::Claude => (
                &[
                    "credit balance",
                    "remaining balance",
                    "remaining credit",
                    "remaining credits",
                    "available credits",
                    "promotional credits",
                    "promo credits",
                    "크레딧 잔액",
                    "남은 크레딧",
                ],
                &[
                    "current spend",
                    "month-to-date",
                    "mtd spend",
                    "total spend",
                    "이번 달 사용",
                    "사용 금액",
                ],
                &["total granted", "monthly credit", "지급 크레딧"],
                false,
            ),
            ProviderKind::Antigravity => (
                &[
                    "promotional credits",
                    "remaining credits",
                    "remaining credit",
                    "credits remaining",
                    "credit balance",
                    "available credits",
                    "프로모션 크레딧",
                    "남은 크레딧",
                    "크레딧 잔액",
                    "잔여 크레딧",
                ],
                &["total cost", "current cost", "month-to-date", "현재 비용"],
                &["total credits", "original value", "원래 금액"],
                true,
            ),
        };

    let mut parsed_remaining = extract_labeled_usd(&lines, remaining_labels, allow_krw);
    let mut parsed_spent = extract_labeled_usd(&lines, spent_labels, allow_krw);
    let mut parsed_total = extract_labeled_usd(&lines, total_labels, allow_krw);

    // OpenAI Credit Grants table row pattern: e.g. "$12.50 / $500.00" (Used / Granted) on an Active row
    if provider == ProviderKind::Codex && parsed_remaining.is_none() {
        for line in &lines {
            let low = line.to_ascii_lowercase();
            if (low.contains("active") || low.contains("available") || low.contains("granted"))
                && let Some((lhs, rhs)) = line.split_once('/')
                && let (Some(used), Some(granted)) = (
                    extract_currency_usd(lhs, false),
                    extract_currency_usd(rhs, false),
                )
                && granted > 0.0
                && used <= granted * 1.05
            {
                parsed_spent = Some(used);
                parsed_total = Some(granted);
                parsed_remaining = Some(round_usd_cents((granted - used).max(0.0)));
                break;
            }
        }
    }

    if let Some(rem) = parsed_remaining {
        let total = parsed_total
            .filter(|v| *v > 0.0)
            .or_else(|| (monthly_allowance > 0.0).then_some(round_usd_cents(monthly_allowance.max(rem))));
        let spent = parsed_spent.or_else(|| total.map(|t| round_usd_cents((t - rem).max(0.0))));
        return WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
            remaining_usd: rem,
            total_usd: total,
            spent_usd: spent,
        });
    }

    if let Some(spent) = parsed_spent
        && monthly_allowance > 0.0
    {
        let total = round_usd_cents(monthly_allowance);
        let rem = round_usd_cents((total - spent).max(0.0));
        return WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
            remaining_usd: rem,
            total_usd: Some(total),
            spent_usd: Some(spent),
        });
    }

    WebCreditBalanceOutcome::NotFound
}

pub async fn apply_web_credit_balance(
    store: &Store,
    account_id: &str,
    matched: &WebCreditBalanceMatch,
) -> Result<(), String> {
    let snapshot = store.snapshot().await;
    let now = Utc::now();
    let cycle = snapshot
        .accounts
        .iter()
        .find(|a| a.id == account_id)
        .map(|a| current_cycle_key(a, &snapshot, now))
        .unwrap_or_else(|| now.format("%Y-%m").to_string());
    store
        .update_api_credit_vault(account_id, |slot| {
            let meta = slot.get_or_insert_with(ApiCreditVaultMeta::default);
            let local_spent = if meta.cycle_key.as_deref() == Some(cycle.as_str()) {
                meta.spent_usd.max(0.0)
            } else {
                0.0
            };
            meta.live_remaining_usd = Some(round_usd_cents(matched.remaining_usd));
            meta.live_total_usd = matched.total_usd.map(round_usd_cents);
            meta.live_spent_usd = matched.spent_usd.map(round_usd_cents);
            meta.live_cycle_key = Some(cycle.clone());
            meta.live_balance_source = Some("web_console".into());
            meta.live_synced_at = Some(now);
            meta.live_sync_error = None;
            meta.live_baseline_local_spent_usd = local_spent;
            if matched.remaining_usd > 0.01
                && meta.exhausted_cycle_key.as_deref() == Some(cycle.as_str())
            {
                meta.exhausted_cycle_key = None;
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_account(
        id: &str,
        provider: ProviderKind,
        plan: &str,
        next_renewal: Option<&str>,
        claimed_perk: Option<&str>,
    ) -> AccountRecord {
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
            billing: BillingInfo {
                next_renewal_date: next_renewal.map(str::to_owned),
                auto_renew: true,
                ..BillingInfo::default()
            },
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
    fn key_masking_validation_and_keychain_line_hygiene() {
        assert_eq!(mask_api_key("sk-proj-1234567890abcdef9a2f"), "sk-proj-…9a2f");
        assert_eq!(mask_api_key("sk-ant-api03-abcdefgh1234"), "sk-ant-…1234");
        assert_eq!(mask_api_key("AIzaSyD1234567890abcd7c2d"), "AIzaSy…7c2d");
        assert_eq!(mask_api_key("short"), "••••••••");

        assert!(validate_key_for_provider(ProviderKind::Codex, "sk-ant-api03-1234567890").is_err());
        assert!(validate_key_for_provider(ProviderKind::Claude, "AIzaSy12345678901234").is_err());
        assert!(validate_key_for_provider(ProviderKind::Antigravity, "sk-proj-12345678901234").is_err());
        // Reject admin keys, OAuth tokens, and non-ASCII keys
        assert!(validate_key_for_provider(ProviderKind::Codex, "sk-admin-1234567890123456").is_err());
        assert!(validate_key_for_provider(ProviderKind::Claude, "sk-ant-admin01-1234567890").is_err());
        assert!(validate_key_for_provider(ProviderKind::Claude, "sk-ant-oat01-123456789012").is_err());
        assert!(validate_key_for_provider(ProviderKind::Codex, "sk-proj-한글키1234567890").is_err());
        assert!(validate_key_for_provider(ProviderKind::Codex, "sk-proj-12345678901234").is_ok());

        let line = build_keychain_add_line("acct-1", "sk-proj-1234567890abcdef").unwrap();
        assert!(line.contains("add-generic-password -U -a \"acct-1\""));
        assert!(!line.contains("sk-proj-1234567890abcdef"));
        assert!(build_keychain_add_line("bad\"quote", "sk-proj-1234567890abcdef").is_err());
        assert!(build_keychain_add_line("acct-1", "sk-proj-with space 1234").is_err());
    }

    #[test]
    fn expiry_first_cook_order_skips_exhausted_over_allowance_and_rolls_over_cycles() {
        let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut store = PersistedStore::default();
        let mut expired_non_renew = test_account(
            "oai-expired",
            ProviderKind::Codex,
            "Pro 500",
            Some("2026-12-01"),
            Some("openai_api_credits"),
        );
        expired_non_renew.billing.auto_renew = false;

        store.accounts = vec![
            test_account("google-1", ProviderKind::Antigravity, "Ultra 20x", Some("2026-12-30"), Some("google_api_credits")),
            test_account("oai-late", ProviderKind::Codex, "Pro 500", Some("2027-01-04"), Some("openai_api_credits")),
            test_account("oai-soon", ProviderKind::Codex, "Pro 500", Some("2026-12-11"), Some("openai_api_credits")),
            test_account("oai-over", ProviderKind::Codex, "Pro 200", Some("2026-12-10"), Some("openai_api_credits")),
            test_account("oai-exhausted", ProviderKind::Codex, "Pro 200", Some("2026-12-09"), Some("openai_api_credits")),
            test_account("claude-mid", ProviderKind::Claude, "Max 5x", Some("2026-12-15"), Some("claude_api_credits")),
            test_account("oai-unclaimed", ProviderKind::Codex, "Pro 500", Some("2026-12-09"), None),
            expired_non_renew,
        ];
        for id in [
            "google-1",
            "oai-late",
            "oai-soon",
            "oai-over",
            "oai-exhausted",
            "claude-mid",
            "oai-unclaimed",
            "oai-expired",
        ] {
            store.api_credit_vaults.insert(
                id.into(),
                ApiCreditVaultMeta {
                    has_key: true,
                    key_hint: Some("sk-…1234".into()),
                    cycle_key: Some(if id == "oai-over" { "2026-12-10".into() } else { "2026-12-11".into() }),
                    spent_usd: match id {
                        "oai-soon" => 25.0,
                        "oai-over" => 200.5, // exceeds $200 allowance -> budget guardrail excludes from auto!
                        _ => 0.0,
                    },
                    exhausted_cycle_key: if id == "oai-exhausted" {
                        Some("2026-12-09".into())
                    } else {
                        None
                    },
                    ..Default::default()
                },
            );
        }
        // Prior-cycle spend on oai-late should auto-reset because its cycle is 2027-01-04.
        store.api_credit_vaults.get_mut("oai-late").unwrap().spent_usd = 499.0;

        let pool = build_credit_pool(&store, now);
        let ranked: Vec<&str> = pool
            .iter()
            .filter(|a| a.cook_rank.is_some())
            .map(|a| a.account_id.as_str())
            .collect();
        // Claimed accounts rank ahead of unclaimed; expired non-renew, hard-exhausted, and over-allowance are excluded!
        assert_eq!(
            ranked,
            vec!["oai-soon", "claude-mid", "oai-late", "google-1", "oai-unclaimed"]
        );
        let late = pool.iter().find(|a| a.account_id == "oai-late").unwrap();
        assert_eq!(late.spent_usd, 0.0);
        assert_eq!(late.remaining_usd, 500.0);
        let over = pool.iter().find(|a| a.account_id == "oai-over").unwrap();
        assert!(over.over_allowance);
        assert!(over.exhausted);

        // Renewal day itself rolls forward to next month for auto-renewing plans!
        let billing_today = BillingInfo {
            next_renewal_date: Some("2026-12-08".into()),
            auto_renew: true,
            ..BillingInfo::default()
        };
        let (next_iso, days) = next_renewal_for_billing(
            &billing_today,
            NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
        );
        assert_eq!(next_iso.as_deref(), Some("2027-01-08"));
        assert_eq!(days, Some(31));

        // Stale auto-renew date rolls forward cleanly.
        let stale_billing = BillingInfo {
            next_renewal_date: Some("2026-09-15".into()),
            auto_renew: true,
            ..BillingInfo::default()
        };
        let (rolled_iso, _) = next_renewal_for_billing(
            &stale_billing,
            NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
        );
        assert_eq!(rolled_iso.as_deref(), Some("2026-12-15"));
    }

    fn pin_fixture() -> (PersistedStore, DateTime<Utc>) {
        use ProviderKind::{Antigravity, Codex};
        let now = "2026-12-08T12:00:00Z".parse().unwrap();
        let mut store = PersistedStore::default();
        for (id, provider, plan, date, claimed) in [
            ("pin", Codex, "Pro 200", Some("2026-12-29"), None),
            ("soon", Codex, "Pro 200", Some("2026-12-10"), None),
            (
                "mid",
                Codex,
                "Pro 200",
                Some("2026-12-14"),
                Some("openai_api_credits"),
            ),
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
            store.api_credit_vaults.insert(
                id.into(),
                ApiCreditVaultMeta {
                    has_key: id != "keyless",
                    ..Default::default()
                },
            );
        }
        store.active_api_accounts.insert(Codex, "pin".into());
        (store, now)
    }

    #[test]
    fn sticky_pin_and_preferences_have_provider_scoped_free_fallbacks() {
        use ProviderKind::Codex;
        let (mut store, now) = pin_fixture();
        let ids = |candidates: Vec<CreditCandidate>| {
            candidates
                .into_iter()
                .map(|c| c.account_id)
                .collect::<Vec<_>>()
        };
        let preferred =
            |s: &PersistedStore, id| ids(select_candidates_preferred_first(s, Codex, id, now));
        let pool = build_status_response(&store, vec![], "synthetic", now);
        assert_eq!(pool.accounts[0].account_id, "pin");
        assert!(pool.accounts[0].is_active_api_credit);
        assert_eq!(pool.active_api_accounts, store.active_api_accounts);
        for id in [
            None,
            Some("auto"),
            Some("disabled"),
            Some("keyless"),
            Some("gem"),
        ] {
            assert_eq!(preferred(&store, id), ["pin", "soon", "mid", "unknown"]);
        }
        assert_eq!(
            preferred(&store, Some("mid")),
            ["mid", "soon", "pin", "unknown"]
        );
        assert_eq!(
            preferred(&store, Some("paid")),
            ["paid", "soon", "mid", "pin", "unknown"]
        );
        assert_eq!(
            ids(select_candidates(&store, None, Some("auto"), now))[0],
            "pin"
        );
        assert_eq!(
            ids(select_candidates(&store, Some(Codex), Some("mid"), now)),
            ["mid"]
        );
        let cycle = current_cycle_key(&store.accounts[0], &store, now);
        store
            .api_credit_vaults
            .get_mut("pin")
            .unwrap()
            .exhausted_cycle_key = Some(cycle);
        assert_eq!(preferred(&store, None), ["soon", "mid", "unknown"]);
        store.active_api_accounts.insert(Codex, "paid".into());
        assert_eq!(preferred(&store, None), ["soon", "mid", "unknown"]);
        store.active_api_accounts.clear();
        let status = serde_json::to_value(build_status_response(&store, vec![], "", now)).unwrap();
        assert!(status.get("active_api_accounts").is_none());
    }

    #[tokio::test]
    async fn cooldown_excludes_singletons_and_never_requeues_cooling_accounts() {
        let (store, now) = pin_fixture();
        let manager = ApiCreditsManager::native_test_fixture(HashMap::new(), |_| {
            panic!("unexpected request")
        });
        let candidates = select_candidates_preferred_first(&store, ProviderKind::Codex, None, now);
        let first = vec![candidates[0].clone()];
        manager.set_cooldown("pin", Duration::from_secs(60)).await;
        assert!(
            manager
                .filter_available_candidates(first.clone(), false)
                .await
                .is_empty()
        );
        assert_eq!(
            manager
                .available_candidates(first.clone(), false)
                .await
                .unwrap_err()
                .0,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            manager.filter_available_candidates(first, true).await[0].account_id,
            "pin"
        );
        let remaining = manager.filter_available_candidates(candidates, false).await;
        assert_eq!(
            remaining
                .iter()
                .map(|c| c.account_id.as_str())
                .collect::<Vec<_>>(),
            ["soon", "mid", "unknown"]
        );
    }

    // Session workers run on the multi-thread runtime. A borrowed lock or non-Send decoder
    // held across an await would break the harness even if parser tests still passed.
    #[test]
    fn native_session_futures_are_send() {
        fn requires_send(_: impl Send) {}
        let _check = |manager: &ApiCreditsManager,
                      store: &Arc<Store>,
                      tx: UnboundedSender<NativeStreamDelta>| {
            requires_send(manager.execute_native_openai_responses_stream(
                store,
                "auto",
                None,
                None,
                None,
                json!({}),
                tx.clone(),
            ));
            requires_send(manager.execute_native_gemini_stream(
                store,
                "auto",
                None,
                None,
                json!({}),
                tx,
            ));
        };
    }

    fn empty_native_reply() -> NativeStreamReply {
        NativeStreamReply {
            account_id: "test".into(),
            account_label: "Test".into(),
            model: "fixture".into(),
            failovers: 0,
            raw_output: Value::Null,
            tool_calls: vec![],
            assistant_text: String::new(),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
        }
    }

    fn decode_bytewise(sse: &str) -> Vec<Value> {
        let mut decoder = SseEventDecoder::default();
        let mut events = Vec::new();
        for byte in sse.as_bytes().chunks(1) {
            let mut chunk = byte;
            if let Some((_, event)) = decoder.next(&mut chunk).unwrap() {
                events.push(serde_json::from_str(&event).unwrap());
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
            "input_tokens":13,"output_tokens":7,"input_tokens_details":{"cached_tokens":4},
            "output_tokens_details":{"reasoning_tokens":3}
        }}});
        let stream = format!(
            "\u{feff}: ping\r\nevent: message\r\ndata: {{\"type\":\"response.reasoning_summary_text.delta\",\r\ndata: \"delta\":\"생각\"}}\r\n\r\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"안녕\"}}\r\n\r\ndata: {completed}\r\n\r\n"
        );
        let mut reply = empty_native_reply();
        let finished: Vec<_> = decode_bytewise(&stream)
            .into_iter()
            .map(|e| parse_openai_responses_sse_events(e, &mut reply, &tx, &mut 0).unwrap())
            .collect();
        assert_eq!(finished, [false, false, true]);
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Reasoning(s)) if s == "생각"));
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Text(s)) if s == "안녕"));
        assert_eq!(reply.assistant_text, "안녕");
        assert_eq!(reply.raw_output, output);
        assert_eq!(reply.tool_calls.len(), 2);
        assert_eq!(reply.tool_calls[0].call_id, "c1");
        assert_eq!(reply.tool_calls[0].name, "weather");
        assert_eq!(reply.tool_calls[0].arguments, json!({"city":"서울"}));
        assert_eq!(
            (
                reply.input_tokens,
                reply.output_tokens,
                reply.cached_input_tokens,
                reply.reasoning_tokens
            ),
            (13, 7, 4, 3)
        );
    }

    #[test]
    fn gemini_preserves_all_parts_signatures_and_separate_usage_counts() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut reply = empty_native_reply();
        let mut stream = GeminiStreamAccumulator::default();
        let thoughts = json!({"thought":true,"text":"생각","thoughtSignature":"signature-a"});
        let text = json!({"text":"hello"});
        let signed = json!({"functionCall":{"id":"abc","name":"lookup","args":{"q":1}},"thoughtSignature":"signature-b"});
        let unnamed = json!({"functionCall":{"name":"clock"}});
        let extra = json!({"thoughtSignature":"opaque","futurePart":{"x":1}});
        for e in [
            json!({"candidates":[{"content":{"parts":[thoughts, text]}}]}),
            json!({"candidates":[{"content":{"parts":[signed, unnamed, extra]},"finishReason":"STOP"}]}),
            json!({"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":5,"cachedContentTokenCount":2,"thoughtsTokenCount":3}}),
        ] {
            for event in decode_bytewise(&format!("data: {e}\r\n\r\n")) {
                stream.push(event, &mut reply, &tx, &mut 0).unwrap();
            }
        }
        assert!(stream.finished);
        assert_eq!(stream.parts, vec![thoughts, text, signed, unnamed, extra]);
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Reasoning(s)) if s == "생각"));
        assert!(matches!(rx.try_recv(), Ok(NativeStreamDelta::Text(s)) if s == "hello"));
        assert_eq!(reply.assistant_text, "hello");
        assert_eq!(reply.tool_calls.len(), 2);
        assert_eq!(reply.tool_calls[0].call_id, "abc");
        assert_eq!(reply.tool_calls[0].arguments, json!({"q":1}));
        assert!(Uuid::parse_str(&reply.tool_calls[1].call_id).is_ok());
        assert_eq!(
            (
                reply.input_tokens,
                reply.output_tokens,
                reply.cached_input_tokens,
                reply.reasoning_tokens
            ),
            (11, 5, 2, 3)
        );
    }

    #[test]
    fn decoder_rejects_oversized_multiline_events_invalid_utf8_and_truncation() {
        let mut decoder = SseEventDecoder::default();
        let line = format!("data: {}\n", "x".repeat(MAX_SSE_LINE_BUF_BYTES / 2));
        assert!(decoder.next(&mut line.as_bytes()).unwrap().is_none());
        assert!(decoder.next(&mut line.as_bytes()).is_err());
        assert!(
            SseEventDecoder::default()
                .next(&mut &b"data: \xff\n"[..])
                .is_err()
        );
        let mut partial = SseEventDecoder::default();
        assert!(partial.next(&mut &b"data: {}\r\n"[..]).unwrap().is_none());
        assert!(partial.finish().is_err());
    }

    #[test]
    fn sse_usage_tap_survives_chunk_splits_multibyte_utf8_and_anthropic_translation() {
        // Split a JSON payload containing Korean UTF-8 right inside a 3-byte codepoint & across chunks!
        let full = "data: {\"type\":\"response.completed\",\"text\":\"안녕하세요\",\"response\":{\"usage\":{\"input_tokens\":1200,\"output_tokens\":450,\"input_tokens_details\":{\"cached_tokens\":200}}}}\n\ndata: [DONE]\n";
        let bytes = full.as_bytes();
        let mut tap = UsageTap::default();
        // Split every 7 bytes to force mid-UTF-8 and mid-JSON line splits
        for chunk in bytes.chunks(7) {
            tap.feed(chunk);
        }
        tap.finish();
        assert_eq!(tap.usage.input_tokens, 1200);
        assert_eq!(tap.usage.output_tokens, 450);
        assert_eq!(tap.usage.cache_read_tokens, 200);

        // Anthropic streaming translation to OpenAI chunks
        let mut tr = AnthropicSseTranslator::new("claude-sonnet-4-6".into());
        let a_stream = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":50}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"안녕\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":12}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let mut out = String::new();
        for ch in a_stream.as_bytes().chunks(19) {
            out.push_str(std::str::from_utf8(&tr.feed(ch)).unwrap());
        }
        out.push_str(std::str::from_utf8(&tr.finish()).unwrap());
        assert!(out.contains("\"chat.completion.chunk\""));
        assert!(out.contains("\"content\":\"안녕\""));
        assert!(out.contains("\"finish_reason\":\"length\""));
        assert!(out.contains("data: [DONE]"));
    }

    #[test]
    fn failure_classification_separates_exhaustion_from_rate_limits_and_user_text() {
        assert_eq!(
            classify_upstream_error(ProviderKind::Codex, 402, "payment required", None),
            UpstreamFailure::Exhausted
        );
        assert_eq!(
            classify_upstream_error(
                ProviderKind::Codex,
                429,
                r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#,
                None
            ),
            UpstreamFailure::Exhausted
        );
        // RPM rate limit on OpenAI must be Cooldown, NOT permanent cycle exhaustion
        assert_eq!(
            classify_upstream_error(
                ProviderKind::Codex,
                429,
                r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit reached"}}"#,
                Some(45)
            ),
            UpstreamFailure::Cooldown(Duration::from_secs(45))
        );
        // Gemini 429 "exceeded your current quota" is RPM/RPD -> Cooldown, NOT permanent monthly exhaustion!
        assert_eq!(
            classify_upstream_error(
                ProviderKind::Antigravity,
                429,
                r#"{"error":{"message":"You exceeded your current quota, please check your plan"}}"#,
                None
            ),
            UpstreamFailure::Cooldown(Duration::from_secs(60))
        );
        // Anthropic credit balance exhaustion on 400
        assert_eq!(
            classify_upstream_error(
                ProviderKind::Claude,
                400,
                r#"{"error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#,
                None
            ),
            UpstreamFailure::Exhausted
        );
        // Echoed user text containing "insufficient_quota" on 400 must NEVER poison an account!
        assert_eq!(
            classify_upstream_error(
                ProviderKind::Codex,
                400,
                r#"{"error":{"code":"invalid_request_error","message":"Unknown param: insufficient_quota"}}"#,
                None
            ),
            UpstreamFailure::Fatal
        );
    }

    #[test]
    fn model_selection_avoids_pro_and_tts_and_costs_follow_provider_semantics() {
        let oai_models = vec![
            "gpt-5.4-pro".into(),
            "gpt-5.4-mini".into(),
            "gpt-5.4".into(),
        ];
        assert_eq!(default_studio_model(ProviderKind::Codex, &oai_models), "gpt-5.4");

        let gem_models = vec![
            "gemini-2.5-pro-preview-tts".into(),
            "gemini-2.5-pro-exp-03-25".into(),
            "gemini-2.5-pro".into(),
        ];
        assert_eq!(
            default_studio_model(ProviderKind::Antigravity, &gem_models),
            "gemini-2.5-pro"
        );
        assert!(validate_gemini_model_id("gemini-2.5-pro").is_ok());
        assert!(validate_gemini_model_id("../v1/secret?x=1").is_err());

        // Anthropic cache semantics: input_tokens is uncached; cache_read = 0.1x, cache_write = 1.25x
        let anth_cost = estimate_cost_usd_usage(
            ProviderKind::Claude,
            "claude-sonnet-4-6",
            ApiUsage {
                input_tokens: 1_000_000,
                output_tokens: 0,
                cache_read_tokens: 1_000_000,
                cache_write_tokens: 1_000_000,
            },
        );
        // $3.00 + $0.30 + $3.75 = $7.05
        assert!((anth_cost - 7.05).abs() < 0.001);

        // Gemini thoughtsTokenCount counts as output tokens
        let gem_val = json!({
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 50,
                "thoughtsTokenCount": 200
            }
        });
        let gu = extract_json_usage(&gem_val);
        assert_eq!(gu.output_tokens, 250);
    }

    #[test]
    fn proxy_token_and_ephemeral_session_token_auth_work_and_revoke() {
        let mgr = ApiCreditsManager::with_proxy_token("nocap_local_testtoken1234567890abcdef".into());
        assert!(matches!(
            mgr.authenticate_proxy_token("nocap_local_testtoken1234567890abcdef"),
            Some(ProxyAuth::LocalClient)
        ));
        assert!(mgr.authenticate_proxy_token("nocap-local").is_none());

        let sess_tok = mgr.mint_session_proxy_token("thread-1", "auto");
        assert!(matches!(
            mgr.authenticate_proxy_token(&sess_tok),
            Some(ProxyAuth::ClaudeSession { selector, .. }) if selector == "auto"
        ));
        // Minting a second token for the same thread synchronously revokes the first!
        let sess_tok2 = mgr.mint_session_proxy_token("thread-1", "acct-claude");
        assert!(mgr.authenticate_proxy_token(&sess_tok).is_none());
        assert!(matches!(
            mgr.authenticate_proxy_token(&sess_tok2),
            Some(ProxyAuth::ClaudeSession { selector, .. }) if selector == "acct-claude"
        ));
        mgr.revoke_session_proxy_tokens("thread-1");
        assert!(mgr.authenticate_proxy_token(&sess_tok2).is_none());
    }

    #[test]
    fn shell_profile_allowlist_parser_rejects_third_party_keys_and_trailing_comments() {
        assert_eq!(
            parse_shell_profile_api_key_line(
                "export OPENAI_API_KEY=\"sk-proj-1234567890abcdefghijklmnop\" # active"
            ),
            Some((
                ProviderKind::Codex,
                "sk-proj-1234567890abcdefghijklmnop".into()
            ))
        );
        assert_eq!(
            parse_shell_profile_api_key_line(
                "ANTHROPIC_API_KEY='sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456'"
            ),
            Some((
                ProviderKind::Claude,
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456".into()
            ))
        );
        assert_eq!(
            parse_shell_profile_api_key_line(
                "export GEMINI_API_KEY=AIzaSyAbcdefghijklmnopqrstuvwxyz123456 # inline comment"
            ),
            Some((
                ProviderKind::Antigravity,
                "AIzaSyAbcdefghijklmnopqrstuvwxyz123456".into()
            ))
        );
        // P1-1: third-party env vars MUST NOT be extracted or sent to OpenAI!
        assert!(parse_shell_profile_api_key_line(
            "export OPENROUTER_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz1234567890"
        )
        .is_none());
        assert!(parse_shell_profile_api_key_line(
            "export DEEPSEEK_API_KEY=sk-abcdefghijklmnopqrstuvwxyz1234567890"
        )
        .is_none());
        // Even under OPENAI_API_KEY, third-party sk-or- prefix is rejected
        assert!(parse_shell_profile_api_key_line(
            "export OPENAI_API_KEY=sk-or-v1-abcdefghijklmnopqrstuvwxyz1234567890"
        )
        .is_none());
        // Trailing comments on unrelated vars MUST NOT be parsed as keys
        assert!(parse_shell_profile_api_key_line(
            "export FOO=1 # old sk-proj-1234567890abcdefghijklmnop"
        )
        .is_none());
        // Commented-out lines, admin, OAuth, nocap tokens, and short keys are rejected
        assert!(parse_shell_profile_api_key_line(
            "# export OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop"
        )
        .is_none());
        assert!(parse_shell_profile_api_key_line(
            "export ANTHROPIC_API_KEY=sk-ant-oat01-abcdefghijklmnopqrstuvwxyz123456"
        )
        .is_none());
        assert!(parse_shell_profile_api_key_line(
            "export OPENAI_API_KEY=sk-admin-abcdefghijklmnopqrstuvwxyz1234567890"
        )
        .is_none());
        assert!(parse_shell_profile_api_key_line(
            "export OPENAI_API_KEY=nocap_local_1234567890abcdef1234567890abcdef"
        )
        .is_none());
        assert!(parse_shell_profile_api_key_line("export OPENAI_API_KEY=sk-proj-short").is_none());
        // Cross-provider key under wrong env var name is rejected
        assert!(parse_shell_profile_api_key_line(
            "export OPENAI_API_KEY=sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456"
        )
        .is_none());
    }

    #[test]
    fn discovery_target_picker_rejects_mixed_keyed_and_keyless_multi_account_pools() {
        let mk = |id: &str, provider: ProviderKind, has_key: bool, allowance: f64| {
            ApiCreditPoolAccount {
                is_active_api_credit: false,
                account_id: id.into(),
                provider,
                provider_name: provider.display_name().into(),
                label: id.into(),
                email: None,
                tier_label: "Pro".into(),
                preferred_browser: None,
                keys_url: "https://platform.openai.com/api-keys".into(),
                balance_url: "https://platform.openai.com/settings/organization/billing/credit-grants".into(),
                admin_keys_url: Some("https://platform.openai.com/settings/organization/admin-keys".into()),
                monthly_allowance_usd: allowance,
                resets_monthly: true,
                next_expiry_iso: None,
                days_until_expiry: Some(5),
                claimed: true,
                has_key,
                key_hint: None,
                has_admin_key: false,
                admin_key_hint: None,
                verified_at: None,
                last_error: None,
                cycle_key: "2026-12".into(),
                spent_usd: 0.0,
                remaining_usd: allowance,
                balance_source: "local_estimate".into(),
                live_synced_at: None,
                live_sync_error: None,
                request_count: 0,
                input_tokens: 0,
                output_tokens: 0,
                exhausted: false,
                over_allowance: false,
                verified_models: vec![],
                cook_rank: None,
            }
        };

        // Single enabled keyless account + 1 candidate -> Selected
        let single = vec![mk("codex-a", ProviderKind::Codex, false, 500.0)];
        assert!(matches!(
            pick_discovery_target(&single, 1, ProviderKind::Codex, 1),
            DiscoveryTarget::Selected(a) if a.account_id == "codex-a"
        ));

        // P1-2 regression: 2 enabled Codex accounts (1 has key, 1 keyless) -> Ambiguous (NEVER guess!)
        let mixed = vec![
            mk("codex-a", ProviderKind::Codex, true, 500.0),
            mk("codex-b", ProviderKind::Codex, false, 200.0),
        ];
        assert!(matches!(
            pick_discovery_target(&mixed, 2, ProviderKind::Codex, 1),
            DiscoveryTarget::Ambiguous
        ));

        // Single account + 2 candidate keys -> Ambiguous
        assert!(matches!(
            pick_discovery_target(&single, 1, ProviderKind::Codex, 2),
            DiscoveryTarget::Ambiguous
        ));

        // Single account already has key -> NoTarget
        let already = vec![mk("codex-a", ProviderKind::Codex, true, 500.0)];
        assert!(matches!(
            pick_discovery_target(&already, 1, ProviderKind::Codex, 1),
            DiscoveryTarget::NoTarget
        ));
    }

    #[test]
    fn admin_key_validation_and_official_costs_api_parsers_handle_units_and_pagination() {
        assert!(validate_admin_key_for_provider(ProviderKind::Codex, "sk-proj-12345678901234567890").is_err());
        assert!(validate_admin_key_for_provider(ProviderKind::Codex, "sk-admin-12345678901234567890").is_ok());
        assert!(validate_admin_key_for_provider(ProviderKind::Claude, "sk-ant-api03-12345678901234567890").is_err());
        assert!(validate_admin_key_for_provider(ProviderKind::Claude, "sk-ant-admin01-12345678901234567890").is_ok());
        assert!(validate_admin_key_for_provider(ProviderKind::Antigravity, "AIzaSy12345678901234567890").is_err());

        // OpenAI Costs API reports USD dollars (numeric or string)
        let oai = json!({
            "data": [
                { "results": [
                    { "amount": { "value": 12.50, "currency": "usd" } },
                    { "amount": { "value": "3.25", "currency": "USD" } }
                ]},
                { "results": [
                    { "amount": { "value": 1.00, "currency": "eur" } }
                ]}
            ],
            "has_more": true,
            "next_page": "page_2"
        });
        let (oai_usd, oai_next) = parse_openai_costs_response(&oai);
        assert!((oai_usd - 15.75).abs() < 0.001);
        assert_eq!(oai_next.as_deref(), Some("page_2"));

        // Anthropic Cost Report & Analytics Cost API report USD cents -> divide by 100
        let ant = json!({
            "data": [
                { "results": [
                    { "amount": "41280.000000", "currency": "USD" },
                    { "cost": { "amount": "125.50", "currency": "USD" } }
                ]}
            ],
            "has_more": false,
            "next_page": null
        });
        let (ant_usd, ant_next) = parse_anthropic_costs_response(&ant);
        assert!((ant_usd - 414.055).abs() < 0.001);
        assert!(ant_next.is_none());
    }

    #[test]
    fn web_credit_balance_parser_handles_all_three_providers_and_rejects_mismatched_emails() {
        // Email mismatch blocked
        assert!(matches!(
            parse_web_credit_balance(
                ProviderKind::Codex,
                Some("alice@example.com"),
                Some("bob@example.com"),
                None,
                Some("Credit balance\n$450.00"),
                500.0,
            ),
            WebCreditBalanceOutcome::EmailMismatch { .. }
        ));

        // OpenAI Credit Grants JSON
        let oai_json = json!({ "total_granted": 500.0, "total_used": 37.25, "total_available": 462.75 });
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Codex, None, None, Some(&oai_json), None, 500.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
                remaining_usd: 462.75,
                total_usd: Some(500.0),
                spent_usd: Some(37.25),
            })
        );

        // OpenAI DOM text (ignores /mo subscription prices!)
        let oai_dom = "Pro plan $500/mo\nCredit balance\n$412.40\nTotal granted\n$500.00";
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Codex, Some("a@b.com"), Some("A@B.COM"), None, Some(oai_dom), 500.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
                remaining_usd: 412.40,
                total_usd: Some(500.0),
                spent_usd: Some(87.60),
            })
        );

        // Claude Console prepaid/credits JSON (cents -> USD)
        let claude_json = json!({ "amount": 18550, "currency": "USD" });
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Claude, None, None, Some(&claude_json), None, 200.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
                remaining_usd: 185.50,
                total_usd: Some(200.0),
                spent_usd: Some(14.50),
            })
        );

        // Google Cloud Billing Korean DOM text (KRW -> USD)
        let google_dom = "Google Cloud Billing\n프로모션 크레딧\n₩145,000";
        assert_eq!(
            parse_web_credit_balance(ProviderKind::Antigravity, None, None, None, Some(google_dom), 100.0),
            WebCreditBalanceOutcome::Matched(WebCreditBalanceMatch {
                remaining_usd: 100.0,
                total_usd: Some(100.0),
                spent_usd: Some(0.0),
            })
        );
    }

    #[test]
    fn effective_credit_figures_combines_live_sync_with_post_sync_local_delta_without_double_counting() {
        let now = Utc::now();
        let meta = ApiCreditVaultMeta {
            has_key: true,
            cycle_key: Some("2026-12-11".into()),
            spent_usd: 7.50, // $5.00 before sync + $2.50 spent locally after sync
            live_balance_source: Some("web_console".into()),
            live_cycle_key: Some("2026-12-11".into()),
            live_remaining_usd: Some(460.0),
            live_total_usd: Some(500.0),
            live_spent_usd: Some(40.0),
            live_baseline_local_spent_usd: 5.0,
            live_synced_at: Some(now),
            ..Default::default()
        };
        let fig = effective_credit_figures(Some(&meta), 500.0, "2026-12-11", true);
        assert_eq!(fig.balance_source, "web_console");
        assert!((fig.remaining_usd - 457.50).abs() < 0.01);
        assert!((fig.spent_usd - 42.50).abs() < 0.01);

        // Next billing cycle automatically ignores stale previous cycle web balance for monthly-resetting credits
        let rolled = effective_credit_figures(Some(&meta), 500.0, "2027-01-11", true);
        assert_eq!(rolled.balance_source, "local_estimate");
        assert!((rolled.remaining_usd - 500.0).abs() < 0.01);
    }
}
