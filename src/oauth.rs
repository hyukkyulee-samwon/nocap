use crate::{
    models::*,
    providers::{
        self,
        antigravity::{AGY_CLIENT_ID, GOOGLE_TOKEN_URL, agy_client_secret, sanitize_id},
        claude::{CLAUDE_CLIENT_ID, CLAUDE_TOKEN_URL},
        codex::{CODEX_CLIENT_ID, CODEX_TOKEN_URL, decode_jwt_claims},
        new_account, nonempty, str_at,
    },
    store::Store, tr,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, mem::DropGuard, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, sync::RwLock};

const CODEX_REDIRECT: &str = "http://localhost:1455/auth/callback";
const LOOPBACK_TIMEOUT_MINUTES: u64 = 10;
const CLAUDE_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
const CLAUDE_MANUAL_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const GOOGLE_REDIRECT: &str = "http://127.0.0.1:4747/api/oauth/google/callback";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthStatus { Waiting, Completed, Failed }

#[derive(Clone, Serialize)]
pub struct OAuthSessionView {
    pub id: String, pub provider: ProviderKind, pub workflow: String, pub auth_url: String,
    pub status: OAuthStatus, pub account_id: Option<String>, pub error: Option<String>,
}
impl std::fmt::Debug for OAuthSessionView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthSessionView")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("workflow", &self.workflow)
            // Its query string carries the `state` that `PendingOAuth` redacts.
            .field_with("auth_url", |f| f.write_str("<redacted>"))
            .field("status", &self.status)
            .field("account_id", &self.account_id)
            .field("error", &self.error)
            .finish()
    }
}

#[derive(Clone)]
struct PendingOAuth {
    id: String, provider: ProviderKind, lang: &'static str, workflow: String, auth_url: String, redirect_uri: String,
    state: String, verifier: String, label: Option<String>, status: OAuthStatus, in_flight: Arc<AtomicBool>,
    account_id: Option<String>, error: Option<String>, created_at: chrono::DateTime<Utc>,
}
/// A session whose code is being exchanged. Dropping it clears `in_flight`, however the exchange ended (done,
/// failed, panicked or cancelled), so a session still waiting can be tried again.
type ClaimedOAuth = DropGuard<PendingOAuth, fn(PendingOAuth)>;
impl std::fmt::Debug for PendingOAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingOAuth")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("workflow", &self.workflow)
            .field("status", &self.status)
            .field("in_flight", &self.in_flight)
            .field("account_id", &self.account_id)
            .field_with("state", |f| f.write_str("<redacted>"))
            .field_with("verifier", |f| f.write_str("<redacted>"))
            .finish()
    }
}
impl PendingOAuth {
    fn view(&self) -> OAuthSessionView {
        OAuthSessionView {
            id: self.id.clone(), provider: self.provider, workflow: self.workflow.clone(),
            auth_url: self.auth_url.clone(), status: self.status.clone(),
            account_id: self.account_id.clone(), error: self.error.clone(),
        }
    }
}

type ListenerSlot = tokio::sync::Mutex<Option<(String, Option<tokio::task::JoinHandle<()>>)>>;

pub struct OAuthManager {
    sessions: RwLock<HashMap<String, PendingOAuth>>,
    bots: Option<Arc<crate::bots::BotManager>>,
    codex_port: u16,
    codex_listener: ListenerSlot,
    claude_listener: ListenerSlot,
}

impl OAuthManager {
    pub fn new() -> Self {
        Self { sessions: RwLock::new(HashMap::new()), bots: None, codex_port: 1455, codex_listener: tokio::sync::Mutex::new(None), claude_listener: tokio::sync::Mutex::new(None) }
    }
    pub fn with_bots(bots: Arc<crate::bots::BotManager>) -> Self {
        Self { bots: Some(bots), ..Self::new() }
    }
    pub async fn get(&self, id: &str) -> Option<OAuthSessionView> {
        self.sessions.read().await.get(id).map(PendingOAuth::view)
    }

    pub async fn session_lang(&self, id: &str) -> &'static str {
        self.sessions.read().await.get(id).map_or("ko", |s| s.lang)
    }

    pub async fn google_lang(&self, state: &str) -> &'static str {
        self.sessions.read().await.values().find(|s| s.provider == ProviderKind::Antigravity && s.state == state).map_or("ko", |s| s.lang)
    }

    async fn bind_codex_listener(&self) -> Option<TcpListener> {
        for attempt in 0..=10 {
            match TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, self.codex_port)).await {
                Ok(listener) => return Some(listener),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && attempt < 10 => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(_) => return None,
            }
        }
        None
    }

    pub async fn fail_google_callback(&self, state: &str, reason: &str) {
        if let Some(s) = self.sessions.write().await.values_mut().find(|s|
            s.provider == ProviderKind::Antigravity && s.state == state && matches!(s.status, OAuthStatus::Waiting))
        {
            (s.status, s.error) = (OAuthStatus::Failed, Some(reason.to_owned()));
        }
    }

    async fn mark_failed(&self, id: &str, err: String) {
        if let Some(s) = self.sessions.write().await.get_mut(id) && matches!(s.status, OAuthStatus::Waiting) {
            (s.status, s.error) = (OAuthStatus::Failed, Some(err));
        }
    }

    async fn claim(&self, pred: impl Fn(&PendingOAuth) -> bool, missing_err: &str) -> Result<ClaimedOAuth, String> {
        let g = self.sessions.read().await;
        let p = g.values().find(|s| pred(s)).ok_or(missing_err)?;
        if !matches!(p.status, OAuthStatus::Waiting) { return Err(tr(p.lang, "This sign-in has already been processed.", "이미 처리된 OAuth 세션입니다").into()); }
        if p.in_flight.swap(true, Ordering::AcqRel) { return Err(tr(p.lang, "This sign-in is already being processed.", "이미 처리 중인 OAuth 세션입니다").into()); }
        Ok(DropGuard::new(p.clone(), |p| p.in_flight.store(false, Ordering::Release)))
    }

    async fn finalize_account(
        &self, session_id: &str, mut account: AccountRecord, has_explicit_label: bool, store: &Store, http: &Client,
    ) -> Result<AccountRecord, String> {
        if account.provider == ProviderKind::Claude { providers::claude::forget_account_state(&account.id); }
        providers::sync_account(http, &mut account).await;
        let (saved, removed) = store.save_oauth_account(account, has_explicit_label).await?;
        if let Some(bots) = &self.bots && !removed.is_empty()
            && let Err(e) = bots.reassign_account_pins(&removed, &saved.id).await
        {
            tracing::warn!("Could not update bot account pins after sign-in: {e}");
        }
        if !removed.is_empty() {
            let id = saved.id.clone();
            tokio::task::spawn_blocking(move || crate::analytics::move_archived_days(&removed, &id));
        }
        if let Some(s) = self.sessions.write().await.get_mut(session_id) {
            (s.status, s.account_id) = (OAuthStatus::Completed, Some(saved.id.clone()));
        }
        Ok(saved)
    }

    pub async fn start(
        self: &Arc<Self>, provider: ProviderKind, label: Option<String>, lang: Option<&str>, store: Arc<Store>, http: Client,
    ) -> Result<OAuthSessionView, String> {
        let lang = if lang == Some("en") { "en" } else { "ko" };
        let cutoff = Utc::now() - chrono::Duration::minutes(30);
        self.sessions.write().await.retain(|_, s| s.created_at > cutoff);
        let (id, state, verifier) = (uuid::Uuid::new_v4().to_string(), random_b64(24), random_b64(32));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let build_url = |base: &str, pairs: &[(&str, &str)]| -> Result<String, String> {
            let mut u = url::Url::parse(base).map_err(|e| e.to_string())?;
            u.query_pairs_mut().extend_pairs(pairs.iter().copied());
            Ok(u.into())
        };

        // Serialize replacement through bind and registration. abort() alone can leave the socket open.
        let mut slot = match provider {
            ProviderKind::Codex => Some(self.codex_listener.lock().await),
            ProviderKind::Claude => Some(self.claude_listener.lock().await),
            ProviderKind::Antigravity => None,
        };
        if let Some((prev_id, task)) = slot.as_mut().and_then(|g| g.take()) {
            if let Some(h) = task { h.abort(); let _ = h.await; }
            let prev_lang = self.session_lang(&prev_id).await;
            self.mark_failed(&prev_id, tr(prev_lang, "A new sign-in attempt cancelled this one.", "새 로그인 시도로 취소되었습니다").into()).await;
        }
        let (auth_url, redirect_uri, workflow, listener) = match provider {
            ProviderKind::Codex => {
                let nonce = random_b64(24);
                let u = build_url("https://auth.openai.com/oauth/authorize", &[
                    ("client_id", CODEX_CLIENT_ID), ("redirect_uri", CODEX_REDIRECT), ("response_type", "code"),
                    ("scope", "openid profile email offline_access"), ("state", &state), ("nonce", &nonce),
                    ("code_challenge", &challenge), ("code_challenge_method", "S256"),
                    ("codex_cli_simplified_flow", "true"), ("id_token_add_organizations", "true"), ("originator", "codex_cli_rs"),
                ])?;
                let listener = self.bind_codex_listener().await;
                let workflow = if listener.is_some() { "browser_callback" } else { "manual_code" };
                (u, CODEX_REDIRECT.to_owned(), workflow.to_owned(), listener)
            }
            ProviderKind::Antigravity => {
                let u = build_url("https://accounts.google.com/o/oauth2/v2/auth", &[
                    ("client_id", AGY_CLIENT_ID), ("redirect_uri", GOOGLE_REDIRECT), ("response_type", "code"),
                    ("scope", "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile"),
                    ("access_type", "offline"), ("prompt", "consent select_account"), ("state", &state),
                    ("code_challenge", &challenge), ("code_challenge_method", "S256"),
                ])?;
                (u, GOOGLE_REDIRECT.to_owned(), "browser_callback".to_owned(), None)
            }
            ProviderKind::Claude => {
                let bound = TcpListener::bind("127.0.0.1:0").await.ok().and_then(|l| l.local_addr().ok().map(|a| (l, a.port())));
                let (redir, wf, listener) = match bound {
                    Some((l, port)) => (format!("http://localhost:{port}/callback"), "browser_callback".to_owned(), Some(l)),
                    None => (CLAUDE_MANUAL_REDIRECT.to_owned(), "manual_code".to_owned(), None),
                };
                let u = build_url(CLAUDE_AUTHORIZE_URL, &[
                    ("code", "true"), ("client_id", CLAUDE_CLIENT_ID), ("response_type", "code"), ("redirect_uri", &redir),
                    ("scope", "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload"),
                    ("code_challenge", &challenge), ("code_challenge_method", "S256"), ("state", &state),
                ])?;
                (u, redir, wf, listener)
            }
        };

        let session = PendingOAuth {
            id: id.clone(), provider, lang, workflow, auth_url, redirect_uri, state, verifier, label,
            status: OAuthStatus::Waiting, in_flight: Arc::default(), account_id: None, error: None, created_at: Utc::now(),
        };
        let view = session.view();
        self.sessions.write().await.insert(id.clone(), session);

        if let Some(mut slot) = slot {
            let task = listener.map(|listener| {
                let (mgr, sid) = (Arc::clone(self), id.clone());
                tokio::spawn(async move {
                    if let Err(err) = mgr.listen_loopback_callback(listener, provider, lang, &sid, store, http).await {
                        mgr.mark_failed(&sid, err).await;
                    }
                })
            });
            *slot = Some((id, task));
        }
        Ok(view)
    }

    async fn listen_loopback_callback(
        &self, listener: TcpListener, provider: ProviderKind, lang: &str,
        session_id: &str, store: Arc<Store>, http: Client,
    ) -> Result<(), String> {
        let path_prefix = if provider == ProviderKind::Codex { "/auth/callback" } else { "/callback" };
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60 * LOOPBACK_TIMEOUT_MINUTES);
        let timeout = || tr(lang, &format!("Sign-in timed out after {LOOPBACK_TIMEOUT_MINUTES} minutes."),
            &format!("로그인 대기 시간이 초과되었습니다 ({LOOPBACK_TIMEOUT_MINUTES}분)")).to_owned();
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline { return Err(timeout()); }
            let (mut stream, _) = tokio::time::timeout(deadline - now, listener.accept())
                .await.map_err(|_| timeout())?.map_err(|e| e.to_string())?;
            let mut buf = [0u8; 4096];
            let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await else { continue };
            if n == 0 { continue; }
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
            if !target.starts_with(path_prefix) {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                continue;
            }
            let parsed = url::Url::parse(&format!("http://localhost:{port}{target}")).map_err(|_| tr(lang, "Invalid callback request.", "잘못된 콜백 요청"))?;
            let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
            if let Some(reason) = callback_refusal(lang, &pairs) {
                let _ = stream.write_all(callback_http_response(lang, false, &reason).as_bytes()).await;
                return Err(reason);
            }
            let Some(code) = pairs.get("code") else {
                let msg = tr(lang, "No authorization code was received.", "인증 코드를 받지 못했습니다.");
                let _ = stream.write_all(callback_http_response(lang, false, msg).as_bytes()).await;
                return Err(tr(lang, "The callback is missing the code parameter.", "콜백에 code 파라미터가 없습니다").into());
            };
            let state = pairs.get("state").map(String::as_str);
            let result = match provider {
                ProviderKind::Codex => self.complete_codex_with_code(session_id, code, state, &store, &http).await,
                ProviderKind::Claude => self.complete_claude_with_code(session_id, code, state, &store, &http).await,
                ProviderKind::Antigravity => unreachable!(),
            };
            let ok_msg = if provider == ProviderKind::Codex {
                tr(lang, "Your OpenAI Codex account was added. Quotas and banked resets will sync automatically.", "OpenAI Codex 계정이 추가되었습니다. 실시간 쿼터와 리셋권 동기화가 자동으로 시작됩니다.")
            } else {
                tr(lang, "Your Claude account was added. Quotas and 5-hour sessions will sync automatically.", "Claude 계정이 추가되었습니다. 실시간 쿼터와 5시간 세션 동기화가 자동으로 시작됩니다.")
            };
            let html = match &result {
                Ok(_) => callback_http_response(lang, true, ok_msg),
                Err(e) => callback_http_response(lang, false, &format!("{} {e}", tr(lang, "Could not connect the account.", "계정 연결 실패:"))),
            };
            let _ = stream.write_all(html.as_bytes()).await;
            return result.map(|_| ());
        }
    }

    pub async fn complete_codex_with_code(
        &self, session_id: &str, code: &str, returned_state: Option<&str>, store: &Store, http: &Client,
    ) -> Result<AccountRecord, String> {
        let p = self.claim(|s| s.id == session_id, "OAuth 세션을 찾을 수 없습니다").await?;
        if returned_state != Some(p.state.as_str()) { return Err(tr(p.lang, "OAuth state is missing or does not match.", "OAuth state 불일치 또는 누락").into()); }
        #[derive(Deserialize)]
        struct Tokens { access_token: String, refresh_token: Option<String>, id_token: Option<String>, expires_in: i64 }
        let resp = http.post(CODEX_TOKEN_URL).form(&[
            ("grant_type", "authorization_code"), ("client_id", CODEX_CLIENT_ID),
            ("code", code), ("redirect_uri", CODEX_REDIRECT), ("code_verifier", p.verifier.as_str()),
        ]).send().await.map_err(|e| format!("{} {e}", tr(p.lang, "Token exchange failed.", "토큰 교환 실패:")))?;
        if !resp.status().is_success() {
            let (st, text) = (resp.status(), resp.text().await.unwrap_or_default());
            return Err(format!("{} (HTTP {st}): {text}", tr(p.lang, "Codex rejected the token exchange", "Codex 토큰 교환 거부")));
        }
        let t: Tokens = resp.json().await.map_err(|e| e.to_string())?;
        let claims = t.id_token.as_deref().and_then(decode_jwt_claims);
        let email = str_at(claims.as_ref(), "/email").map(str::to_owned);
        let ext_id = str_at(claims.as_ref(), "/https:~1~1api.openai.com~1auth/chatgpt_account_id").map(str::to_owned).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let explicit = p.label.clone().filter(|s| !s.trim().is_empty());
        let label = explicit.clone().or_else(|| email.clone()).unwrap_or_else(|| tr(p.lang, "Codex account", "Codex 계정").into());
        let creds = AccountCredentials {
            access_token: Some(t.access_token), refresh_token: t.refresh_token, id_token: t.id_token,
            external_account_id: Some(ext_id.clone()), expires_at: Some(Utc::now().timestamp() + t.expires_in), project_id: None,
        };
        providers::codex::mirror_oauth_tokens(&creds);
        let acc = new_account(format!("codex-oauth-{ext_id}"), ProviderKind::Codex, AccountSource::OAuth, label, email, Some(creds));
        self.finalize_account(&p.id, acc, explicit.is_some(), store, http).await
    }

    pub async fn complete_google_callback(self: &Arc<Self>, code: &str, state: &str, store: &Arc<Store>, http: &Client) -> Result<AccountRecord, String> {
        let lang = self.google_lang(state);
        let (mgr, code, state, store, http) = (Arc::clone(self), code.to_owned(), state.to_owned(), Arc::clone(store), http.clone());
        finish_detached(lang, async move { mgr.exchange_google_code(&code, &state, &store, &http).await }).await
    }

    async fn exchange_google_code(&self, code: &str, state: &str, store: &Store, http: &Client) -> Result<AccountRecord, String> {
        let p = self.claim(|s| s.provider == ProviderKind::Antigravity && s.state == state, "유효한 Antigravity OAuth 세션이 없습니다").await?;
        #[derive(Deserialize)]
        struct GoogleTokens { access_token: String, refresh_token: Option<String>, expires_in: i64 }
        let secret = agy_client_secret();
        let resp = http.post(GOOGLE_TOKEN_URL).form(&[
            ("grant_type", "authorization_code"), ("client_id", AGY_CLIENT_ID), ("client_secret", secret.as_str()),
            ("code", code), ("redirect_uri", GOOGLE_REDIRECT), ("code_verifier", p.verifier.as_str()),
        ]).send().await.map_err(|e| format!("{} {e}", tr(p.lang, "Google token exchange failed.", "Google 토큰 교환 실패:")))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("{} {text}", tr(p.lang, "Google rejected the sign-in.", "Google OAuth 거부:")));
        }
        let t: GoogleTokens = resp.json().await.map_err(|e| e.to_string())?;
        let email = match http.get("https://www.googleapis.com/oauth2/v2/userinfo").bearer_auth(&t.access_token).send().await {
            Ok(u) => u.json::<Value>().await.ok().and_then(|v| str_at(Some(&v), "/email").map(str::to_owned)),
            Err(_) => None,
        };
        let suffix = email.as_deref().map(sanitize_id).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let explicit = p.label.clone().filter(|s| !s.trim().is_empty());
        let label = explicit.clone().or_else(|| email.clone()).unwrap_or_else(|| tr(p.lang, "Antigravity account", "Antigravity 계정").into());
        let acc = new_account(format!("antigravity-oauth-{suffix}"), ProviderKind::Antigravity, AccountSource::OAuth, label, email, Some(AccountCredentials {
            access_token: Some(t.access_token), refresh_token: t.refresh_token, id_token: None,
            external_account_id: None, expires_at: Some(Utc::now().timestamp() + t.expires_in), project_id: None,
        }));
        self.finalize_account(&p.id, acc, explicit.is_some(), store, http).await
    }

    pub async fn submit_manual_code(self: &Arc<Self>, session_id: &str, raw_input: &str, store: &Arc<Store>, http: &Client) -> Result<AccountRecord, String> {
        let lang = self.session_lang(session_id);
        let (mgr, session_id, raw_input, store, http) = (Arc::clone(self), session_id.to_owned(), raw_input.to_owned(), Arc::clone(store), http.clone());
        finish_detached(lang, async move { mgr.exchange_manual_code(&session_id, &raw_input, &store, &http).await }).await
    }

    async fn exchange_manual_code(&self, session_id: &str, raw_input: &str, store: &Store, http: &Client) -> Result<AccountRecord, String> {
        let p = self.sessions.read().await.get(session_id).cloned().ok_or("OAuth 세션을 찾을 수 없습니다")?;
        match p.provider {
            ProviderKind::Codex => {
                let parsed = url::Url::parse(raw_input.trim()).map_err(|_| tr(p.lang, "Paste the entire callback URL (http://localhost:1455/auth/callback?…).", "전체 콜백 URL (http://localhost:1455/auth/callback?...)을 붙여넣어 주세요"))?;
                let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
                if let Some(reason) = callback_refusal(p.lang, &pairs) { return Err(reason); }
                let code = pairs.get("code").ok_or_else(|| tr(p.lang, "The URL is missing the code parameter.", "URL에 code 파라미터가 없습니다"))?;
                self.complete_codex_with_code(session_id, code, pairs.get("state").map(String::as_str), store, http).await
            }
            ProviderKind::Claude => {
                let (code, state) = parse_claude_manual_input(raw_input, p.lang)?;
                self.complete_claude_with_code(session_id, &code, state.as_deref(), store, http).await
            }
            ProviderKind::Antigravity => Err(tr(p.lang, "Antigravity completes sign-in automatically in the browser.", "Antigravity는 브라우저 자동 콜백을 사용합니다").into()),
        }
    }

    pub async fn complete_claude_with_code(
        &self, session_id: &str, code: &str, returned_state: Option<&str>, store: &Store, http: &Client,
    ) -> Result<AccountRecord, String> {
        let p = self.claim(|s| s.id == session_id, "OAuth 세션을 찾을 수 없습니다").await?;
        if (p.workflow == "browser_callback" && returned_state != Some(p.state.as_str()))
            || returned_state.is_some_and(|st| st != p.state)
        {
            return Err(tr(p.lang, "The Claude code does not match this sign-in. Select Try again and use the code from the new window.",
                "Claude 인증 코드의 state가 일치하지 않습니다 (이전 로그인 창에서 복사한 코드일 수 있습니다 — '다시 시도'로 새로 로그인해 주세요)").into());
        }
        let resp = http.post(CLAUDE_TOKEN_URL)
            .header("Accept", "application/json")
            .header("User-Agent", providers::CLAUDE_USER_AGENT)
            .json(&json!({ "grant_type": "authorization_code", "client_id": CLAUDE_CLIENT_ID, "code": code, "state": p.state, "redirect_uri": p.redirect_uri, "code_verifier": p.verifier }))
            .send().await.map_err(|e| format!("{} {e}", tr(p.lang, "Claude token exchange failed.", "Claude 토큰 교환 실패:")))?;
        if !resp.status().is_success() {
            let (st, text) = (resp.status(), resp.text().await.unwrap_or_default());
            if text.contains("invalid_grant") || text.contains("Invalid 'code'") {
                return Err(format!("{} (HTTP {st})", tr(p.lang, "The Claude code expired or does not match this sign-in. Select Try again to start over.",
                    "Claude 인증 코드가 만료되었거나 현재 로그인 세션과 일치하지 않습니다. 모달에서 '다시 시도'를 눌러 새로 로그인해 주세요.")));
            }
            return Err(format!("{} (HTTP {st}): {text}", tr(p.lang, "Claude rejected the sign-in", "Claude OAuth 거부")));
        }
        let v: Value = resp.json().await.map_err(|e| e.to_string())?;
        let access_token = str_at(Some(&v), "/access_token").ok_or_else(|| tr(p.lang, "Missing access token.", "access_token 없음"))?.to_owned();
        let uuid = str_at(Some(&v), "/account/uuid").map(str::to_owned).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let email = str_at(Some(&v), "/account/email_address").map(str::to_owned);
        let explicit = p.label.clone().filter(|s| !s.trim().is_empty());
        let label = explicit.clone().or_else(|| email.clone()).unwrap_or_else(|| tr(p.lang, "Claude account", "Claude 계정").into());
        let acc = new_account(format!("claude-oauth-{uuid}"), ProviderKind::Claude, AccountSource::OAuth, label, email, Some(AccountCredentials {
            access_token: Some(access_token), refresh_token: str_at(Some(&v), "/refresh_token").map(str::to_owned),
            id_token: None, external_account_id: None,
            expires_at: Some(Utc::now().timestamp() + v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600)),
            project_id: None,
        }));
        self.finalize_account(&p.id, acc, explicit.is_some(), store, http).await
    }
}

/// Runs an exchange to its end even if the caller is dropped, as an HTTP handler is when its client disconnects.
/// An authorization code works once, so an exchange cancelled halfway loses the login the user just approved.
async fn finish_detached(lang: impl Future<Output = &'static str>, exchange: impl Future<Output = Result<AccountRecord, String>> + Send + 'static) -> Result<AccountRecord, String> {
    match tokio::spawn(exchange).await {
        Ok(result) => result,
        Err(_) => Err(tr(lang.await, "Account connection was interrupted.", "계정 연결 작업이 중단되었습니다").into()),
    }
}

#[optimize(size)]
fn parse_claude_manual_input(raw_input: &str, lang: &str) -> Result<(String, Option<String>), String> {
    let cleaned = raw_input.trim().trim_matches(['"', '\'', '`']).trim();
    if cleaned.is_empty() { return Err(tr(lang, "Enter the authorization code or callback URL.", "인증 코드 또는 콜백 URL을 입력해 주세요").into()); }
    if cleaned.starts_with("http://") || cleaned.starts_with("https://") {
        let parsed = url::Url::parse(cleaned).map_err(|_| tr(lang, "Invalid callback URL.", "올바른 콜백 URL 형식이 아닙니다"))?;
        let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        if let Some(reason) = callback_refusal(lang, &pairs) { return Err(reason); }
        let raw_code = pairs.get("code").ok_or_else(|| tr(lang, "The pasted URL is missing the code parameter.", "붙여넣은 URL에 code 파라미터가 없습니다"))?;
        let (code, frag) = match raw_code.split_once('#') {
            Some((c, s)) => (c.trim().to_owned(), nonempty(Some(s)).map(str::to_owned)),
            None => (raw_code.trim().to_owned(), None),
        };
        let state = pairs.get("state").and_then(|s| nonempty(Some(s))).map(str::to_owned).or(frag);
        return (!code.is_empty()).then_some((code, state)).ok_or_else(|| tr(lang, "The code in the URL is empty.", "URL의 code 값이 비어 있습니다").into());
    }
    let compact: String = cleaned.chars().filter(|c| !c.is_whitespace()).collect();
    let (code, state) = match compact.split_once('#') {
        Some((c, s)) => (c.to_owned(), (!s.is_empty()).then(|| s.to_owned())),
        None => (compact, None),
    };
    (!code.is_empty()).then_some((code, state)).ok_or_else(|| tr(lang, "The authorization code is empty.", "인증 코드가 비어 있습니다").into())
}

fn random_b64(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

#[optimize(size)]
pub fn escape_html_strict(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

pub fn callback_error<'a>(lang: &str, code: &'a str) -> &'a str {
    if code == "access_denied" { tr(lang, "Sign-in was cancelled", "로그인이 취소되었습니다") } else { code }
}

/// The reason in a loopback or pasted callback that reports an error.
fn callback_refusal(lang: &str, pairs: &HashMap<String, String>) -> Option<String> {
    let code = pairs.get("error")?;
    if code == "access_denied" { return Some(callback_error(lang, code).to_owned()); }
    Some(format!("{} {}", tr(lang, "Sign-in was rejected:", "로그인 거부:"), pairs.get("error_description").unwrap_or(code)))
}

#[optimize(size)]
pub fn callback_html(lang: &str, ok: bool, msg: &str) -> String {
    let lang = tr(lang, "en", "ko");
    let dashboard = tr(lang, "Open dashboard", "대시보드 열기");
    let (pill, heading, hint, cls, icon) = if ok {
        (tr(lang, "Connected", "연결 완료"), tr(lang, "Your account is connected to nocap", "계정이 nocap에 연결되었습니다"),
         tr(lang, "You can close this tab and return to nocap.", "이 브라우저 탭은 닫고 nocap 앱으로 돌아가셔도 됩니다."), "ok",
         r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>"#)
    } else {
        (tr(lang, "Connection failed", "연결 실패"), tr(lang, "Could not connect your account", "계정 연결을 완료하지 못했습니다"),
         tr(lang, "Try again in the Add Account window in nocap.", "nocap 앱의 계정 추가 창에서 다시 시도해 주세요."), "err",
         r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5"/><path d="M12 16.5h.01"/></svg>"#)
    };
    let safe_msg = escape_html_strict(msg);
    format!(
        r##"<!doctype html><html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>nocap — {pill}</title><style>:root{{color-scheme:light;--bg:#f5f5f7;--surface:#fff;--subtle:#f4f4f6;--border:rgba(17,17,19,.08);--border-s:rgba(17,17,19,.14);--ink:#0f0f12;--ink-2:#52525b;--ink-3:#868692;--btn-bg:#111113;--btn-ink:#fff;--btn-h:#27272a;--shadow:0 1px 2px rgba(0,0,0,.03),0 8px 24px rgba(0,0,0,.04);--ok-bg:rgba(22,163,74,.09);--ok-ink:#15803d;--err-bg:rgba(220,38,38,.08);--err-ink:#dc2626}}@media(prefers-color-scheme:dark){{:root{{color-scheme:dark;--bg:#09090b;--surface:#111113;--subtle:#18181b;--border:rgba(255,255,255,.08);--border-s:rgba(255,255,255,.15);--ink:#f4f4f5;--ink-2:#b4b4bd;--ink-3:#7e7e8a;--btn-bg:#fafafa;--btn-ink:#09090b;--btn-h:#e4e4e7;--shadow:inset 0 1px 0 rgba(255,255,255,.04),0 10px 30px rgba(0,0,0,.45);--ok-bg:rgba(34,197,94,.12);--ok-ink:#4ade80;--err-bg:rgba(239,68,68,.12);--err-ink:#f87171}}}}*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;background:var(--bg);color:var(--ink);font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","Inter","Pretendard","Apple SD Gothic Neo",sans-serif;-webkit-font-smoothing:antialiased}}.card{{width:100%;max-width:420px;background:var(--surface);border:1px solid var(--border);border-radius:16px;box-shadow:var(--shadow);overflow:hidden}}.top{{display:flex;align-items:center;justify-content:space-between;padding:14px 20px;border-bottom:1px solid var(--border)}}.brand{{display:inline-flex;align-items:center;gap:8px;font-size:14px;font-weight:700;letter-spacing:-.02em}}.mark{{width:22px;height:22px;border-radius:6px;background:var(--subtle);border:1px solid var(--border-s);display:grid;place-items:center}}.pill{{display:inline-flex;align-items:center;gap:5px;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600}}.pill.ok{{background:var(--ok-bg);color:var(--ok-ink)}}.pill.err{{background:var(--err-bg);color:var(--err-ink)}}.body{{padding:22px 20px 20px}}h1{{margin:0;font-size:17px;font-weight:700;letter-spacing:-.02em;line-height:1.35}}.msg{{margin:10px 0 0;font-size:13px;line-height:1.55;color:var(--ink-2);word-break:keep-all;overflow-wrap:anywhere}}.actions{{margin-top:20px;display:flex;align-items:center;justify-content:space-between;gap:12px}}.btn{{display:inline-flex;align-items:center;justify-content:center;gap:6px;padding:9px 16px;border-radius:10px;background:var(--btn-bg);color:var(--btn-ink);text-decoration:none;font-size:12.5px;font-weight:600;transition:background-color .15s ease}}.btn:hover{{background:var(--btn-h)}}.hint{{font-size:11.5px;color:var(--ink-3);line-height:1.45;margin:14px 0 0}}</style></head><body><main class="card"><header class="top"><span class="brand"><span class="mark"><svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="1.5" y="2" width="13" height="12" rx="2.8" stroke="currentColor" stroke-width="1.4"/><path d="M4.5 10.5A4.2 4.2 0 0 1 11.5 10.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/><path d="M8 10.8 11.4 5.8" stroke="#ea580c" stroke-width="1.6" stroke-linecap="round"/><circle cx="8" cy="11.2" r="1.1" fill="currentColor"/></svg></span>nocap</span><span class="pill {cls}">{icon}{pill}</span></header><div class="body"><h1>{heading}</h1><p class="msg">{safe_msg}</p><div class="actions"><a class="btn" href="http://127.0.0.1:4747">{dashboard}</a></div><p class="hint">{hint}</p></div></main></body></html>"##
    )
}

#[optimize(size)]
fn callback_http_response(lang: &str, ok: bool, msg: &str) -> String {
    let body = callback_html(lang, ok, msg);
    format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_html_escapes_xss_payloads() {
        let html = callback_html("ko", false, r#"<script>alert("xss")</script>&'test'"#);
        assert!(!html.contains("<script>") && html.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;&amp;&#39;test&#39;"));
    }

    #[test]
    fn callback_pages_and_cancellation_use_the_sign_in_language() {
        assert_eq!(callback_error("en", "access_denied"), "Sign-in was cancelled");
        assert_eq!(callback_error("ko", "access_denied"), "로그인이 취소되었습니다");
        assert_eq!(callback_error("en", "server_error"), "server_error");
        for ok in [true, false] {
            let en = callback_html("en", ok, if ok { "Connected" } else { callback_error("en", "access_denied") });
            assert!(en.contains(r#"lang="en""#) && en.contains("Open dashboard"));
            assert!(!en.chars().any(|ch| ('가'..='힣').contains(&ch)));
            assert!(en.contains(if ok { "Your account is connected to nocap" } else { "Sign-in was cancelled" }));
            let ko = callback_html("ko", ok, if ok { "연결 완료" } else { callback_error("ko", "access_denied") });
            assert!(ko.contains(r#"lang="ko""#) && ko.contains("대시보드 열기"));
            assert!(ko.contains(if ok { "계정이 nocap에 연결되었습니다" } else { "로그인이 취소되었습니다" }));
        }
    }

    #[test]
    fn a_refused_callback_keeps_the_reason_the_provider_gave() {
        let mut pairs = HashMap::from([("error".to_owned(), "invalid_scope".to_owned())]);
        assert_eq!(callback_refusal("ko", &pairs).as_deref(), Some("로그인 거부: invalid_scope"));
        pairs.insert("error_description".into(), "Unknown scope".into());
        assert_eq!(callback_refusal("ko", &pairs).as_deref(), Some("로그인 거부: Unknown scope"));
        assert_eq!(callback_refusal("en", &pairs).as_deref(), Some("Sign-in was rejected: Unknown scope"));
        pairs.insert("error".into(), "access_denied".into());
        assert_eq!(callback_refusal("en", &pairs).as_deref(), Some("Sign-in was cancelled"));
        pairs.remove("error");
        assert_eq!(callback_refusal("en", &pairs), None);
        let pasted = "http://localhost:54321/callback?error=invalid_scope&error_description=Unknown+scope&state=xyz789";
        assert_eq!(parse_claude_manual_input(pasted, "en").unwrap_err(), "Sign-in was rejected: Unknown scope");
    }

    #[test]
    fn parse_claude_manual_input_handles_urls_and_code_state() {
        for (input, code, state) in [
            ("http://localhost:54321/callback?code=abc123&state=xyz789", "abc123", Some("xyz789")),
            ("https://platform.claude.com/oauth/code/callback?code=def456&state=uvw000", "def456", Some("uvw000")),
            ("  ghi789#\nstate_ok  ", "ghi789", Some("state_ok")),
            ("\"bare_code_only\"", "bare_code_only", None),
        ] {
            let (c, s) = parse_claude_manual_input(input, "ko").unwrap();
            assert_eq!((c.as_str(), s.as_deref()), (code, state));
        }
    }

    const STATE: &str = "secret-oauth-state-xyz";

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restarting_codex_waits_for_the_previous_listener_to_release_its_port() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mgr = Arc::new(OAuthManager { codex_port: port, ..OAuthManager::new() });
        let store = Arc::new(Store::test_fixture(PersistedStore::default()));
        let http = Client::new();
        let mut previous = None;
        for _ in 0..20 {
            let view = mgr.start(ProviderKind::Codex, None, Some("en"), Arc::clone(&store), http.clone()).await.unwrap();
            assert_eq!(view.workflow, "browser_callback");
            assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());
            assert!(matches!(mgr.get(&view.id).await.unwrap().status, OAuthStatus::Waiting));
            if let Some(id) = previous.replace(view.id) {
                assert!(matches!(mgr.get(&id).await.unwrap().status, OAuthStatus::Failed));
            }
        }
    }

    #[tokio::test]
    async fn occupied_codex_port_leaves_a_claimable_manual_session() {
        let foreign = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mgr = Arc::new(OAuthManager { codex_port: foreign.local_addr().unwrap().port(), ..OAuthManager::new() });
        let store = Arc::new(Store::test_fixture(PersistedStore::default()));
        let view = mgr.start(ProviderKind::Codex, None, Some("en"), Arc::clone(&store), Client::new()).await.unwrap();
        assert_eq!(view.workflow, "manual_code");
        assert!(matches!(view.status, OAuthStatus::Waiting));
        let claim = mgr.claim(|s| s.id == view.id, "missing").await.unwrap();
        assert_eq!(claim.redirect_uri, CODEX_REDIRECT);
        assert_eq!(claim.lang, "en");
        assert!(matches!(mgr.claim(|s| s.id == view.id, "missing").await, Err(e) if e == "This sign-in is already being processed."));
        drop(claim);
        drop(foreign);
        let next = mgr.start(ProviderKind::Codex, None, None, store, Client::new()).await.unwrap();
        assert_eq!(next.workflow, "browser_callback");
        assert_eq!(mgr.session_lang(&next.id).await, "ko");
        let cancelled = mgr.get(&view.id).await.unwrap();
        assert!(matches!(cancelled.status, OAuthStatus::Failed));
        assert_eq!(cancelled.error.as_deref(), Some("A new sign-in attempt cancelled this one."));
    }

    #[tokio::test]
    async fn google_error_only_fails_the_matching_waiting_session() {
        let mgr = OAuthManager::new();
        let session = PendingOAuth { lang: "en", ..pending(ProviderKind::Antigravity) };
        mgr.sessions.write().await.insert("sess-1".into(), session);
        assert_eq!(mgr.google_lang("unknown").await, "ko");
        mgr.fail_google_callback("unknown", "access_denied").await;
        assert!(is_retryable(&mgr).await);
        let lang = mgr.google_lang(STATE).await;
        mgr.fail_google_callback(STATE, callback_error(lang, "access_denied")).await;
        mgr.fail_google_callback(STATE, "late").await;
        let view = mgr.get("sess-1").await.unwrap();
        assert!(matches!(view.status, OAuthStatus::Failed));
        assert_eq!(view.error.as_deref(), Some("Sign-in was cancelled"));
    }

    fn pending(provider: ProviderKind) -> PendingOAuth {
        PendingOAuth {
            id: "sess-1".into(), provider, lang: "ko", workflow: "browser_callback".into(),
            auth_url: format!("https://auth.example.test/?state={STATE}"), redirect_uri: CODEX_REDIRECT.into(),
            state: STATE.into(), verifier: "secret-pkce-verifier-abc".into(),
            label: None, status: OAuthStatus::Waiting, in_flight: Arc::default(),
            account_id: None, error: None, created_at: Utc::now(),
        }
    }

    #[test]
    fn oauth_session_debug_redacts_pkce_verifier_and_state() {
        let pending = pending(ProviderKind::Codex);
        let dbg = format!("{pending:?}");
        assert!(dbg.contains("sess-1") && dbg.contains("state: <redacted>") && dbg.contains("verifier: <redacted>"));
        assert!(!dbg.contains(STATE) && !dbg.contains("secret-pkce-verifier"));
        let view = format!("{:?}", pending.view());
        assert!(view.contains("sess-1") && view.contains("auth_url: <redacted>") && !view.contains(STATE), "{view}");
    }

    /// A manager waiting on the login `sess-1`, and a client whose requests all go to `proxy`, which only stalls
    /// them. No test can reach a real provider.
    async fn stalled_provider(provider: ProviderKind) -> (Arc<OAuthManager>, Arc<Store>, Client, TcpListener) {
        let mgr = Arc::new(OAuthManager::new());
        mgr.sessions.write().await.insert("sess-1".into(), pending(provider));
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let route = reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap();
        let client = Client::builder().proxy(route).build().unwrap();
        (mgr, Arc::new(Store::test_fixture(PersistedStore::default())), client, proxy)
    }

    /// Whether `sess-1` can be tried again.
    async fn is_retryable(mgr: &OAuthManager) -> bool {
        let g = mgr.sessions.read().await;
        matches!(g["sess-1"].status, OAuthStatus::Waiting) && !g["sess-1"].in_flight.load(Ordering::Acquire)
    }

    #[tokio::test]
    async fn dropped_exchange_releases_its_session() {
        let (mgr, store, client, proxy) = stalled_provider(ProviderKind::Claude).await;
        let mut exchange = Box::pin(mgr.complete_claude_with_code("sess-1", "code", Some(STATE), &store, &client));
        let _stalled = tokio::select! {
            conn = proxy.accept() => conn.unwrap(),
            res = &mut exchange => panic!("finished without a reply: {res:?}"),
        };
        let retry = || mgr.complete_claude_with_code("sess-1", "code", Some("another state"), &store, &client);
        assert!(retry().await.unwrap_err().contains("이미 처리 중인"));

        drop(exchange);
        assert!(is_retryable(&mgr).await);
        // The retry is let in now, and fails on its own mistake. That failure releases the session too.
        assert!(retry().await.unwrap_err().contains("state가 일치하지 않습니다"));
        assert!(is_retryable(&mgr).await);
    }

    #[tokio::test]
    async fn exchange_outlives_the_request_that_started_it_and_still_releases_its_session() {
        for provider in [ProviderKind::Antigravity, ProviderKind::Claude] {
            let (mgr, store, client, proxy) = stalled_provider(provider).await;
            let pasted = format!("code#{STATE}");
            let mut request: std::pin::Pin<Box<dyn Future<Output = _>>> = match provider {
                ProviderKind::Antigravity => Box::pin(mgr.complete_google_callback("code", STATE, &store, &client)),
                _ => Box::pin(mgr.submit_manual_code("sess-1", &pasted, &store, &client)),
            };
            let (stalled, _) = tokio::select! {
                conn = proxy.accept() => conn.unwrap(),
                res = &mut request => panic!("finished without a reply: {res:?}"),
            };
            drop(request); // axum does this when the browser closes the connection.
            tokio::task::yield_now().await;
            assert!(!is_retryable(&mgr).await, "{provider:?}: the exchange was cancelled along with the request");

            drop(stalled); // Now the provider's side breaks, and the exchange ends in an error nobody is waiting for.
            tokio::time::timeout(Duration::from_secs(10), async {
                while !is_retryable(&mgr).await { tokio::time::sleep(Duration::from_millis(5)).await; }
            }).await.unwrap_or_else(|_| panic!("{provider:?}: the session stayed claimed"));
        }
    }
}
