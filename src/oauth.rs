use crate::{
    models::*,
    providers::{
        self,
        antigravity::{AGY_CLIENT_ID, agy_client_secret, GOOGLE_TOKEN_URL, sanitize_id},
        claude::{CLAUDE_CLIENT_ID, CLAUDE_TOKEN_URL},
        codex::{CODEX_CLIENT_ID, CODEX_TOKEN_URL, decode_jwt_claims},
    },
    store::Store,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use rand::RngCore;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::RwLock,
};

const CODEX_REDIRECT: &str = "http://localhost:1455/auth/callback";
const CLAUDE_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
const CLAUDE_MANUAL_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const GOOGLE_REDIRECT: &str = "http://127.0.0.1:4747/api/oauth/google/callback";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthStatus {
    Waiting,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct OAuthSessionView {
    pub id: String,
    pub provider: ProviderKind,
    pub workflow: String, // "browser_callback" | "manual_code"
    pub auth_url: String,
    pub status: OAuthStatus,
    pub account_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone)]
struct PendingOAuth {
    id: String,
    provider: ProviderKind,
    workflow: String,
    auth_url: String,
    redirect_uri: String,
    state: String,
    verifier: String,
    label: Option<String>,
    status: OAuthStatus,
    account_id: Option<String>,
    error: Option<String>,
    created_at: chrono::DateTime<Utc>,
}

impl PendingOAuth {
    fn view(&self) -> OAuthSessionView {
        OAuthSessionView {
            id: self.id.clone(),
            provider: self.provider,
            workflow: self.workflow.clone(),
            auth_url: self.auth_url.clone(),
            status: self.status.clone(),
            account_id: self.account_id.clone(),
            error: self.error.clone(),
        }
    }
}

pub struct OAuthManager {
    sessions: RwLock<HashMap<String, PendingOAuth>>,
    codex_listener: tokio::sync::Mutex<Option<tokio::task::AbortHandle>>,
    claude_listener: tokio::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

impl OAuthManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            codex_listener: tokio::sync::Mutex::new(None),
            claude_listener: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn get(&self, id: &str) -> Option<OAuthSessionView> {
        self.sessions.read().await.get(id).map(PendingOAuth::view)
    }

    pub async fn start(
        self: &Arc<Self>,
        provider: ProviderKind,
        label: Option<String>,
        store: Arc<Store>,
        http: Client,
    ) -> Result<OAuthSessionView, String> {
        // Prune expired/completed OAuth sessions older than 30 minutes
        {
            let cutoff = Utc::now() - chrono::Duration::minutes(30);
            self.sessions
                .write()
                .await
                .retain(|_, s| s.created_at > cutoff);
        }

        let id = uuid::Uuid::new_v4().to_string();
        let state = random_b64(24);
        let verifier = random_b64(32);
        let challenge = pkce_challenge(&verifier);

        match provider {
            ProviderKind::Codex => {
                let nonce = random_b64(24);
                let mut url = url::Url::parse("https://auth.openai.com/oauth/authorize")
                    .map_err(|e| e.to_string())?;
                url.query_pairs_mut().extend_pairs([
                    ("client_id", CODEX_CLIENT_ID),
                    ("redirect_uri", CODEX_REDIRECT),
                    ("response_type", "code"),
                    ("scope", "openid profile email offline_access"),
                    ("state", state.as_str()),
                    ("nonce", nonce.as_str()),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                    ("codex_cli_simplified_flow", "true"),
                    ("id_token_add_organizations", "true"),
                    ("originator", "codex_cli_rs"),
                ]);

                let session = PendingOAuth {
                    id: id.clone(),
                    provider,
                    workflow: "browser_callback".into(),
                    auth_url: url.into(),
                    redirect_uri: CODEX_REDIRECT.into(),
                    state: state.clone(),
                    verifier: verifier.clone(),
                    label,
                    status: OAuthStatus::Waiting,
                    account_id: None,
                    error: None,
                    created_at: Utc::now(),
                };
                let view = session.view();
                self.sessions.write().await.insert(id.clone(), session);

                // Abort any stale localhost:1455 listener before starting a fresh one
                {
                    let mut guard = self.codex_listener.lock().await;
                    if let Some(prev) = guard.take() {
                        prev.abort();
                    }
                    let mgr = Arc::clone(self);
                    let handle = tokio::spawn(async move {
                        if let Err(err) = mgr.listen_codex_callback(&id, store, http).await {
                            if let Some(s) = mgr.sessions.write().await.get_mut(&id) {
                                if matches!(s.status, OAuthStatus::Waiting) {
                                    s.status = OAuthStatus::Failed;
                                    s.error = Some(err);
                                }
                            }
                        }
                    });
                    *guard = Some(handle.abort_handle());
                }

                Ok(view)
            }
            ProviderKind::Antigravity => {
                let mut url = url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
                    .map_err(|e| e.to_string())?;
                url.query_pairs_mut().extend_pairs([
                    ("client_id", AGY_CLIENT_ID),
                    ("redirect_uri", GOOGLE_REDIRECT),
                    ("response_type", "code"),
                    (
                        "scope",
                        "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
                    ),
                    ("access_type", "offline"),
                    ("prompt", "consent select_account"),
                    ("state", state.as_str()),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                ]);

                let session = PendingOAuth {
                    id: id.clone(),
                    provider,
                    workflow: "browser_callback".into(),
                    auth_url: url.into(),
                    redirect_uri: GOOGLE_REDIRECT.into(),
                    state,
                    verifier,
                    label,
                    status: OAuthStatus::Waiting,
                    account_id: None,
                    error: None,
                    created_at: Utc::now(),
                };
                let view = session.view();
                self.sessions.write().await.insert(id, session);
                Ok(view)
            }
            ProviderKind::Claude => {
                // Bind an ephemeral loopback port so Claude OAuth completes automatically
                // via http://localhost:<port>/callback (same 1-click flow as official Claude CLI),
                // falling back to manual copy-paste only if loopback binding fails.
                let bound_listener = TcpListener::bind("127.0.0.1:0").await.ok();
                let (redirect_uri, workflow) = if let Some(ref listener) = bound_listener {
                    match listener.local_addr() {
                        Ok(addr) => (
                            format!("http://localhost:{}/callback", addr.port()),
                            "browser_callback".to_owned(),
                        ),
                        Err(_) => (CLAUDE_MANUAL_REDIRECT.to_owned(), "manual_code".to_owned()),
                    }
                } else {
                    (CLAUDE_MANUAL_REDIRECT.to_owned(), "manual_code".to_owned())
                };

                let mut url = url::Url::parse(CLAUDE_AUTHORIZE_URL)
                    .map_err(|e| e.to_string())?;
                url.query_pairs_mut().extend_pairs([
                    ("code", "true"),
                    ("client_id", CLAUDE_CLIENT_ID),
                    ("response_type", "code"),
                    ("redirect_uri", redirect_uri.as_str()),
                    (
                        "scope",
                        "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
                    ),
                    ("code_challenge", challenge.as_str()),
                    ("code_challenge_method", "S256"),
                    ("state", state.as_str()),
                ]);

                let session = PendingOAuth {
                    id: id.clone(),
                    provider,
                    workflow: workflow.clone(),
                    auth_url: url.into(),
                    redirect_uri: redirect_uri.clone(),
                    state,
                    verifier,
                    label,
                    status: OAuthStatus::Waiting,
                    account_id: None,
                    error: None,
                    created_at: Utc::now(),
                };
                let view = session.view();
                self.sessions.write().await.insert(id.clone(), session);

                if let Some(listener) = bound_listener {
                    if workflow == "browser_callback" {
                        let mut guard = self.claude_listener.lock().await;
                        if let Some(prev) = guard.take() {
                            prev.abort();
                        }
                        let mgr = Arc::clone(self);
                        let handle = tokio::spawn(async move {
                            if let Err(err) = mgr
                                .listen_claude_callback(listener, &id, store, http)
                                .await
                            {
                                if let Some(s) = mgr.sessions.write().await.get_mut(&id) {
                                    if matches!(s.status, OAuthStatus::Waiting) {
                                        s.status = OAuthStatus::Failed;
                                        s.error = Some(err);
                                    }
                                }
                            }
                        });
                        *guard = Some(handle.abort_handle());
                    }
                }

                Ok(view)
            }
        }
    }

    async fn listen_codex_callback(
        &self,
        session_id: &str,
        store: Arc<Store>,
        http: Client,
    ) -> Result<(), String> {
        let listener = TcpListener::bind("127.0.0.1:1455")
            .await
            .map_err(|e| format!("1455 포트 바인딩 실패 (수동 URL 붙여넣기를 이용하세요): {e}"))?;

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err("로그인 대기 시간이 초과되었습니다 (5분)".into());
            }
            let remaining = deadline - now;
            let accept_res = tokio::time::timeout(remaining, listener.accept())
                .await
                .map_err(|_| "로그인 대기 시간이 초과되었습니다 (5분)".to_owned())?;

            let (mut stream, _) = accept_res.map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 4096];
            let n = match tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => n,
                _ => continue, // Ignore speculative/empty browser preconnects
            };
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or("");
            let target = first_line.split_whitespace().nth(1).unwrap_or("");

            // Ignore /favicon.ico or unrelated browser probes and keep listening for /auth/callback
            if !target.starts_with("/auth/callback") {
                let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(not_found.as_bytes()).await;
                continue;
            }

            let parsed = url::Url::parse(&format!("http://localhost:1455{target}"))
                .map_err(|_| "잘못된 콜백 요청".to_owned())?;

            let pairs: HashMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            let Some(code) = pairs.get("code") else {
                let err_html = callback_http_response(false, "인증 코드를 받지 못했습니다.");
                let _ = stream.write_all(err_html.as_bytes()).await;
                return Err("콜백에 code 파라미터가 없습니다".into());
            };

            let result = self
                .complete_codex_with_code(
                    session_id,
                    code,
                    pairs.get("state").map(String::as_str),
                    &store,
                    &http,
                )
                .await;

            let html = match &result {
                Ok(_) => callback_http_response(
                    true,
                    "OpenAI Codex 계정이 추가되었습니다. 실시간 쿼터와 리셋권 동기화가 자동으로 시작됩니다.",
                ),
                Err(e) => callback_http_response(false, &format!("계정 연결 실패: {e}")),
            };
            let _ = stream.write_all(html.as_bytes()).await;
            return result.map(|_| ());
        }
    }

    pub async fn complete_codex_with_code(
        &self,
        session_id: &str,
        code: &str,
        returned_state: Option<&str>,
        store: &Store,
        http: &Client,
    ) -> Result<AccountRecord, String> {
        let pending = self
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| "OAuth 세션을 찾을 수 없습니다".to_owned())?;

        if !matches!(pending.status, OAuthStatus::Waiting) {
            return Err("이미 처리된 OAuth 세션입니다".into());
        }
        if returned_state != Some(pending.state.as_str()) {
            return Err("OAuth state 불일치 또는 누락".into());
        }

        #[derive(Deserialize)]
        struct Tokens {
            access_token: String,
            refresh_token: Option<String>,
            id_token: Option<String>,
            expires_in: i64,
        }

        let resp = http
            .post(CODEX_TOKEN_URL)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", CODEX_CLIENT_ID),
                ("code", code),
                ("redirect_uri", CODEX_REDIRECT),
                ("code_verifier", pending.verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("토큰 교환 실패: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("Codex 토큰 교환 거부 (HTTP {status}): {text}"));
        }

        let tokens: Tokens = resp.json().await.map_err(|e| e.to_string())?;
        let claims = tokens.id_token.as_deref().and_then(decode_jwt_claims);
        let email = claims
            .as_ref()
            .and_then(|c| c.get("email"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let ext_id = claims
            .as_ref()
            .and_then(|c| c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let explicit_label = pending.label.filter(|s| !s.trim().is_empty());
        let label = explicit_label
            .clone()
            .or_else(|| email.clone())
            .unwrap_or_else(|| "Codex 계정".to_owned());

        let mut account = AccountRecord {
            id: format!("codex-oauth-{ext_id}"),
            provider: ProviderKind::Codex,
            source: AccountSource::OAuth,
            label,
            email,
            plan: None,
            native_app_note: Some("Codex 앱 / CLI".into()),
            preferred_browser: None,
            task_tags: ProviderKind::Codex.default_task_tags(),
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: Some(AccountCredentials {
                access_token: Some(tokens.access_token),
                refresh_token: tokens.refresh_token,
                id_token: tokens.id_token,
                external_account_id: Some(ext_id),
                expires_at: Some(Utc::now().timestamp() + tokens.expires_in),
                project_id: None,
            }),
            claimed_perks: vec![],
        };

        preserve_existing_user_fields(&mut account, explicit_label.is_some(), store).await;
        providers::sync_account(http, &mut account).await;
        let saved = store.upsert_account(account).await?;
        let _ = store.dedup_codex_now().await;

        if let Some(s) = self.sessions.write().await.get_mut(session_id) {
            s.status = OAuthStatus::Completed;
            s.account_id = Some(saved.id.clone());
        }
        Ok(saved)
    }

    pub async fn complete_google_callback(
        &self,
        code: &str,
        state: &str,
        store: &Store,
        http: &Client,
    ) -> Result<AccountRecord, String> {
        let pending = {
            let guard = self.sessions.read().await;
            guard
                .values()
                .find(|s| {
                    s.provider == ProviderKind::Antigravity
                        && s.state == state
                        && matches!(s.status, OAuthStatus::Waiting)
                })
                .cloned()
                .ok_or_else(|| "유효한 Antigravity OAuth 세션이 없습니다".to_owned())?
        };
        let session_id = pending.id.clone();

        #[derive(Deserialize)]
        struct GoogleTokens {
            access_token: String,
            refresh_token: Option<String>,
            expires_in: i64,
        }

        let client_secret = agy_client_secret();
        let resp = http
            .post(GOOGLE_TOKEN_URL)
            .form(&[
                ("grant_type", "authorization_code"),
                ("client_id", AGY_CLIENT_ID),
                ("client_secret", client_secret.as_str()),
                ("code", code),
                ("redirect_uri", GOOGLE_REDIRECT),
                ("code_verifier", pending.verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("Google 토큰 교환 실패: {e}"))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("Google OAuth 거부: {text}"));
        }
        let tokens: GoogleTokens = resp.json().await.map_err(|e| e.to_string())?;

        // Fetch email for stable multi-account ID
        let mut email: Option<String> = None;
        if let Ok(u) = http
            .get("https://www.googleapis.com/oauth2/v2/userinfo")
            .header("Authorization", format!("Bearer {}", tokens.access_token))
            .send()
            .await
        {
            if let Ok(v) = u.json::<Value>().await {
                email = v.get("email").and_then(Value::as_str).map(str::to_owned);
            }
        }

        let id_suffix = email
            .as_deref()
            .map(sanitize_id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let explicit_label = pending.label.filter(|s| !s.trim().is_empty());
        let label = explicit_label
            .clone()
            .or_else(|| email.clone())
            .unwrap_or_else(|| "Antigravity 계정".to_owned());

        let mut account = AccountRecord {
            id: format!("antigravity-oauth-{id_suffix}"),
            provider: ProviderKind::Antigravity,
            source: AccountSource::OAuth,
            label,
            email,
            plan: None,
            native_app_note: Some("Antigravity 앱 (Neon / Claude)".into()),
            preferred_browser: None,
            task_tags: ProviderKind::Antigravity.default_task_tags(),
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: Some(AccountCredentials {
                access_token: Some(tokens.access_token),
                refresh_token: tokens.refresh_token,
                id_token: None,
                external_account_id: None,
                expires_at: Some(Utc::now().timestamp() + tokens.expires_in),
                project_id: None,
            }),
            claimed_perks: vec![],
        };

        preserve_existing_user_fields(&mut account, explicit_label.is_some(), store).await;
        providers::sync_account(http, &mut account).await;
        let saved = store.upsert_account(account).await?;

        if let Some(s) = self.sessions.write().await.get_mut(&session_id) {
            s.status = OAuthStatus::Completed;
            s.account_id = Some(saved.id.clone());
        }
        Ok(saved)
    }

    pub async fn submit_manual_code(
        &self,
        session_id: &str,
        raw_input: &str,
        store: &Store,
        http: &Client,
    ) -> Result<AccountRecord, String> {
        let pending = self
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| "OAuth 세션을 찾을 수 없습니다".to_owned())?;

        match pending.provider {
            ProviderKind::Codex => {
                // Allow pasting full callback URL if 1455 listener was blocked
                let parsed = url::Url::parse(raw_input.trim())
                    .map_err(|_| "전체 콜백 URL (http://localhost:1455/auth/callback?...)을 붙여넣어 주세요".to_owned())?;
                let pairs: HashMap<String, String> = parsed
                    .query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let code = pairs
                    .get("code")
                    .ok_or_else(|| "URL에 code 파라미터가 없습니다".to_owned())?;
                self.complete_codex_with_code(
                    session_id,
                    code,
                    pairs.get("state").map(String::as_str),
                    store,
                    http,
                )
                .await
            }
            ProviderKind::Claude => {
                let (code, state) = parse_claude_manual_input(raw_input)?;
                self.complete_claude_with_code(
                    session_id,
                    &code,
                    state.as_deref(),
                    store,
                    http,
                )
                .await
            }
            ProviderKind::Antigravity => Err("Antigravity는 브라우저 자동 콜백을 사용합니다".into()),
        }
    }

    async fn listen_claude_callback(
        &self,
        listener: TcpListener,
        session_id: &str,
        store: Arc<Store>,
        http: Client,
    ) -> Result<(), String> {
        let port = listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err("로그인 대기 시간이 초과되었습니다 (5분)".into());
            }
            let remaining = deadline - now;
            let accept_res = tokio::time::timeout(remaining, listener.accept())
                .await
                .map_err(|_| "로그인 대기 시간이 초과되었습니다 (5분)".to_owned())?;

            let (mut stream, _) = accept_res.map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 4096];
            let n = match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                stream.read(&mut buf),
            )
            .await
            {
                Ok(Ok(n)) if n > 0 => n,
                _ => continue,
            };
            let req_str = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_str.lines().next().unwrap_or("");
            let target = first_line.split_whitespace().nth(1).unwrap_or("");

            if !target.starts_with("/callback") {
                let not_found =
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(not_found.as_bytes()).await;
                continue;
            }

            let parsed = url::Url::parse(&format!("http://localhost:{port}{target}"))
                .map_err(|_| "잘못된 콜백 요청".to_owned())?;

            let pairs: HashMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            if let Some(err_code) = pairs.get("error") {
                let desc = pairs
                    .get("error_description")
                    .map(String::as_str)
                    .unwrap_or(err_code.as_str());
                let html = callback_http_response(false, &format!("Claude 로그인 취소/거부: {desc}"));
                let _ = stream.write_all(html.as_bytes()).await;
                return Err(format!("Claude 로그인 거부: {desc}"));
            }

            let Some(code) = pairs.get("code") else {
                let html = callback_http_response(false, "인증 코드를 받지 못했습니다.");
                let _ = stream.write_all(html.as_bytes()).await;
                return Err("콜백에 code 파라미터가 없습니다".into());
            };

            let result = self
                .complete_claude_with_code(
                    session_id,
                    code,
                    pairs.get("state").map(String::as_str),
                    &store,
                    &http,
                )
                .await;

            let html = match &result {
                Ok(_) => callback_http_response(
                    true,
                    "Claude 계정이 추가되었습니다. 실시간 쿼터와 5시간 세션 동기화가 자동으로 시작됩니다.",
                ),
                Err(e) => callback_http_response(false, &format!("계정 연결 실패: {e}")),
            };
            let _ = stream.write_all(html.as_bytes()).await;
            return result.map(|_| ());
        }
    }

    pub async fn complete_claude_with_code(
        &self,
        session_id: &str,
        code: &str,
        returned_state: Option<&str>,
        store: &Store,
        http: &Client,
    ) -> Result<AccountRecord, String> {
        let pending = self
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| "OAuth 세션을 찾을 수 없습니다".to_owned())?;

        if !matches!(pending.status, OAuthStatus::Waiting) {
            return Err("이미 처리된 OAuth 세션입니다".into());
        }
        if let Some(st) = returned_state {
            if st != pending.state {
                return Err("Claude 인증 코드의 state가 일치하지 않습니다 (이전 로그인 창에서 복사한 코드일 수 있습니다 — '다시 시도'로 새로 로그인해 주세요)".into());
            }
        }

        let resp = http
            .post(CLAUDE_TOKEN_URL)
            .header("Accept", "application/json")
            .header("User-Agent", "claude-cli/2.1.333 (external, cli)")
            .json(&json!({
                "grant_type": "authorization_code",
                "client_id": CLAUDE_CLIENT_ID,
                "code": code,
                "state": pending.state,
                "redirect_uri": pending.redirect_uri,
                "code_verifier": pending.verifier,
            }))
            .send()
            .await
            .map_err(|e| format!("Claude 토큰 교환 실패: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if text.contains("invalid_grant") || text.contains("Invalid 'code'") {
                return Err(format!(
                    "Claude 인증 코드가 만료되었거나 현재 로그인 세션과 일치하지 않습니다. 모달에서 '다시 시도'를 눌러 새로 로그인해 주세요. (HTTP {status})"
                ));
            }
            return Err(format!("Claude OAuth 거부 (HTTP {status}): {text}"));
        }

        let v: Value = resp.json().await.map_err(|e| e.to_string())?;
        let access_token = v
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "access_token 없음".to_owned())?
            .to_owned();
        let refresh_token = v
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
        let uuid = v
            .pointer("/account/uuid")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let email = v
            .pointer("/account/email_address")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let explicit_label = pending.label.filter(|s| !s.trim().is_empty());
        let label = explicit_label
            .clone()
            .or_else(|| email.clone())
            .unwrap_or_else(|| "Claude 계정".to_owned());

        let mut account = AccountRecord {
            id: format!("claude-oauth-{uuid}"),
            provider: ProviderKind::Claude,
            source: AccountSource::OAuth,
            label,
            email,
            plan: None,
            native_app_note: Some("Claude Code / 웹".into()),
            preferred_browser: None,
            task_tags: ProviderKind::Claude.default_task_tags(),
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: Some(AccountCredentials {
                access_token: Some(access_token),
                refresh_token,
                id_token: None,
                // Leave external_account_id None so claude::sync populates the real organization UUID
                // (not /account/uuid, which fails /api/organizations/<org_uuid>/reset_rate_limits)
                external_account_id: None,
                expires_at: Some(Utc::now().timestamp() + expires_in),
                project_id: None,
            }),
            claimed_perks: vec![],
        };

        preserve_existing_user_fields(&mut account, explicit_label.is_some(), store).await;
        providers::claude::forget_account_state(&account.id);
        providers::sync_account(http, &mut account).await;
        let saved = store.upsert_account(account).await?;

        if let Some(s) = self.sessions.write().await.get_mut(session_id) {
            s.status = OAuthStatus::Completed;
            s.account_id = Some(saved.id.clone());
        }
        Ok(saved)
    }
}

fn parse_claude_manual_input(raw_input: &str) -> Result<(String, Option<String>), String> {
    let cleaned = raw_input
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim();
    if cleaned.is_empty() {
        return Err("인증 코드 또는 콜백 URL을 입력해 주세요".into());
    }
    if cleaned.starts_with("http://") || cleaned.starts_with("https://") {
        let parsed = url::Url::parse(cleaned)
            .map_err(|_| "올바른 콜백 URL 형식이 아닙니다".to_owned())?;
        let pairs: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let raw_code = pairs
            .get("code")
            .ok_or_else(|| "붙여넣은 URL에 code 파라미터가 없습니다".to_owned())?;
        let (code, frag_state) = raw_code
            .split_once('#')
            .map(|(c, s)| (c.trim().to_owned(), Some(s.trim().to_owned())))
            .unwrap_or_else(|| (raw_code.trim().to_owned(), None));
        let state = pairs
            .get("state")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or(frag_state);
        if code.is_empty() {
            return Err("URL의 code 값이 비어 있습니다".into());
        }
        return Ok((code, state));
    }

    let compact: String = cleaned.chars().filter(|c| !c.is_whitespace()).collect();
    let (code, state) = compact
        .split_once('#')
        .map(|(c, s)| (c.to_owned(), Some(s.to_owned()).filter(|v| !v.is_empty())))
        .unwrap_or((compact, None));
    if code.is_empty() {
        return Err("인증 코드가 비어 있습니다".into());
    }
    Ok((code, state))
}

async fn preserve_existing_user_fields(
    account: &mut AccountRecord,
    has_explicit_label: bool,
    store: &Store,
) {
    let snap = store.snapshot().await;
    if let Some(existing) = snap.accounts.iter().find(|a| a.id == account.id) {
        if !has_explicit_label && !existing.label.trim().is_empty() {
            account.label = existing.label.clone();
        }
        account.billing = existing.billing.clone();
        account.manual_banked_resets = existing.manual_banked_resets.clone();
        if !existing.task_tags.is_empty() {
            account.task_tags = existing.task_tags.clone();
        }
        if existing.native_app_note.is_some() {
            account.native_app_note = existing.native_app_note.clone();
        }
        if existing.preferred_browser.is_some() {
            account.preferred_browser = existing.preferred_browser.clone();
        }
        account.claimed_perks = existing.claimed_perks.clone();
        account.enabled = existing.enabled;
    }
}

fn random_b64(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn pkce_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

pub fn escape_html_strict(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn callback_html(ok: bool, msg: &str) -> String {
    let pill = if ok { "연결 완료" } else { "연결 실패" };
    let heading = if ok {
        "계정이 nocap에 연결되었습니다"
    } else {
        "계정 연결을 완료하지 못했습니다"
    };
    let hint = if ok {
        "이 브라우저 탭은 닫고 nocap 앱으로 돌아가셔도 됩니다."
    } else {
        "nocap 앱의 계정 추가 창에서 다시 시도해 주세요."
    };
    let status_cls = if ok { "ok" } else { "err" };
    let icon_svg = if ok {
        r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>"#
    } else {
        r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5"/><path d="M12 16.5h.01"/></svg>"#
    };
    let safe_msg = escape_html_strict(msg);
    format!(
        r##"<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>nocap — {pill}</title>
<style>
:root{{color-scheme:light;--bg:#f5f5f7;--surface:#ffffff;--subtle:#f4f4f6;--border:rgba(17,17,19,0.08);--border-s:rgba(17,17,19,0.14);--ink:#0f0f12;--ink-2:#52525b;--ink-3:#868692;--btn-bg:#111113;--btn-ink:#ffffff;--btn-h:#27272a;--shadow:0 1px 2px rgba(0,0,0,0.03),0 8px 24px rgba(0,0,0,0.04);--ok-bg:rgba(22,163,74,0.09);--ok-ink:#15803d;--err-bg:rgba(220,38,38,0.08);--err-ink:#dc2626}}
@media (prefers-color-scheme:dark){{:root{{color-scheme:dark;--bg:#09090b;--surface:#111113;--subtle:#18181b;--border:rgba(255,255,255,0.08);--border-s:rgba(255,255,255,0.15);--ink:#f4f4f5;--ink-2:#b4b4bd;--ink-3:#7e7e8a;--btn-bg:#fafafa;--btn-ink:#09090b;--btn-h:#e4e4e7;--shadow:inset 0 1px 0 rgba(255,255,255,0.04),0 10px 30px rgba(0,0,0,0.45);--ok-bg:rgba(34,197,94,0.12);--ok-ink:#4ade80;--err-bg:rgba(239,68,68,0.12);--err-ink:#f87171}}}}
*{{box-sizing:border-box}}
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:24px;background:var(--bg);color:var(--ink);font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","Inter","Pretendard","Apple SD Gothic Neo",sans-serif;-webkit-font-smoothing:antialiased}}
.card{{width:100%;max-width:420px;background:var(--surface);border:1px solid var(--border);border-radius:16px;box-shadow:var(--shadow);overflow:hidden}}
.top{{display:flex;align-items:center;justify-content:space-between;padding:14px 20px;border-bottom:1px solid var(--border)}}
.brand{{display:inline-flex;align-items:center;gap:8px;font-size:14px;font-weight:700;letter-spacing:-0.02em}}
.mark{{width:22px;height:22px;border-radius:6px;background:var(--subtle);border:1px solid var(--border-s);display:grid;place-items:center}}
.pill{{display:inline-flex;align-items:center;gap:5px;padding:3px 9px;border-radius:999px;font-size:11px;font-weight:600}}
.pill.ok{{background:var(--ok-bg);color:var(--ok-ink)}}
.pill.err{{background:var(--err-bg);color:var(--err-ink)}}
.body{{padding:22px 20px 20px}}
h1{{margin:0;font-size:17px;font-weight:700;letter-spacing:-0.02em;line-height:1.35}}
.msg{{margin:10px 0 0;font-size:13px;line-height:1.55;color:var(--ink-2);word-break:keep-all;overflow-wrap:anywhere}}
.actions{{margin-top:20px;display:flex;align-items:center;justify-content:space-between;gap:12px}}
.btn{{display:inline-flex;align-items:center;justify-content:center;gap:6px;padding:9px 16px;border-radius:10px;background:var(--btn-bg);color:var(--btn-ink);text-decoration:none;font-size:12.5px;font-weight:600;transition:background-color 0.15s ease}}
.btn:hover{{background:var(--btn-h)}}
.hint{{font-size:11.5px;color:var(--ink-3);line-height:1.45;margin:14px 0 0}}
</style></head>
<body><main class="card">
<header class="top">
<span class="brand"><span class="mark"><svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><rect x="1.5" y="2" width="13" height="12" rx="2.8" stroke="currentColor" stroke-width="1.4"/><path d="M4.5 10.5A4.2 4.2 0 0 1 11.5 10.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/><path d="M8 10.8 11.4 5.8" stroke="#ea580c" stroke-width="1.6" stroke-linecap="round"/><circle cx="8" cy="11.2" r="1.1" fill="currentColor"/></svg></span>nocap</span>
<span class="pill {status_cls}">{icon_svg}{pill}</span>
</header>
<div class="body">
<h1>{heading}</h1>
<p class="msg">{safe_msg}</p>
<div class="actions"><a class="btn" href="http://127.0.0.1:4747">대시보드 열기</a></div>
<p class="hint">{hint}</p>
</div></main></body></html>"##
    )
}

fn callback_http_response(ok: bool, msg: &str) -> String {
    let body = callback_html(ok, msg);
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_html_escapes_xss_payloads() {
        let html = callback_html(false, r#"<script>alert("xss")</script>&'test'"#);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;&amp;&#39;test&#39;"));
    }

    #[test]
    fn parse_claude_manual_input_handles_urls_and_code_state() {
        let (c1, s1) = parse_claude_manual_input(
            "http://localhost:54321/callback?code=abc123&state=xyz789",
        )
        .unwrap();
        assert_eq!(c1, "abc123");
        assert_eq!(s1.as_deref(), Some("xyz789"));

        let (c2, s2) = parse_claude_manual_input(
            "https://platform.claude.com/oauth/code/callback?code=def456&state=uvw000",
        )
        .unwrap();
        assert_eq!(c2, "def456");
        assert_eq!(s2.as_deref(), Some("uvw000"));

        let (c3, s3) = parse_claude_manual_input("  ghi789#\nstate_ok  ").unwrap();
        assert_eq!(c3, "ghi789");
        assert_eq!(s3.as_deref(), Some("state_ok"));

        let (c4, s4) = parse_claude_manual_input("\"bare_code_only\"").unwrap();
        assert_eq!(c4, "bare_code_only");
        assert_eq!(s4, None);
    }
}
