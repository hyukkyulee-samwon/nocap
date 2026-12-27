use super::{FileStatCache, SyncMode, TtlCache, atomic_write_private, jwt_claims, new_account, nonempty, parse_rfc3339_utc, str_at, write_with_backup};
use crate::models::*;
use chrono::{Datelike, DateTime, Local, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{ffi::OsString, path::{Path, PathBuf}, sync::Mutex, time::Duration};

pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const RESET_CREDITS_CONSUME_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
const PROFILE_URL: &str = "https://chatgpt.com/backend-api/wham/profiles/me";
const SUBSCRIPTIONS_URL: &str = "https://chatgpt.com/backend-api/subscriptions";
const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const AUTH_CLAIM_PTR: &str = "/https:~1~1api.openai.com~1auth/chatgpt_account_id";

static AUTH_WRITER: Mutex<()> = Mutex::new(());
static AUTH_JSON_CACHE: FileStatCache<Option<Value>> = FileStatCache::new();
static CODEX_BIN_CACHE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Accounts whose Banked Resets were read recently. Auto syncs still re-read them after this long, so a newly
/// granted reset shows up on an account that is barely used.
static RESET_CREDITS_FRESH: TtlCache<String, ()> = TtlCache::new(Duration::from_secs(6 * 3600));

/// `$CODEX_HOME` holds the login and daemon state. Codex falls back to `~/.codex` when it is unset or empty.
fn codex_home() -> Option<PathBuf> { resolve_codex_home(std::env::var_os("CODEX_HOME"), dirs::home_dir()) }
fn resolve_codex_home(env: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    env.filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| Some(home?.join(".codex")))
}
fn local_auth_path() -> Option<PathBuf> { Some(codex_home()?.join("auth.json")) }

fn with_raw_auth<R>(project: impl FnOnce(&Value) -> Option<R>) -> Option<R> {
    AUTH_JSON_CACHE.with(&local_auth_path()?, |p| serde_json::from_slice(&std::fs::read(p).ok()?).ok(), |v| project(v.as_ref()?))
}

fn account_id_from_tokens(tokens: &Value, claims: Option<&Value>) -> Option<String> {
    str_at(Some(tokens), "/account_id").map(str::to_owned).or_else(|| {
        let decoded;
        let c = match claims { Some(c) => c, None => { decoded = str_at(Some(tokens), "/id_token").and_then(decode_jwt_claims)?; &decoded } };
        str_at(Some(c), AUTH_CLAIM_PTR).map(str::to_owned)
    })
}

pub fn api_key_mode(auth: &Value) -> bool {
    let mode = str_at(Some(auth), "/auth_mode");
    mode.is_some_and(|m| m.eq_ignore_ascii_case("apikey") || m.eq_ignore_ascii_case("api_key"))
        || (mode.is_none() && str_at(Some(auth), "/OPENAI_API_KEY").is_some())
}

pub fn local_api_key_mode() -> bool {
    with_raw_auth(|v| Some(api_key_mode(v))).unwrap_or_default()
}

fn with_local_auth_json<R>(project: impl FnOnce(&Value) -> Option<R>) -> Option<R> {
    with_raw_auth(|v| if api_key_mode(v) { None } else { project(v) })
}

pub fn read_active_local_account_id() -> Option<String> {
    with_local_auth_json(|v| account_id_from_tokens(v.get("tokens")?, None))
}

pub fn read_local_auth_credentials() -> Option<AccountCredentials> {
    with_local_auth_json(|v| {
        let tokens = v.get("tokens")?;
        Some(AccountCredentials {
            access_token: Some(str_at(Some(tokens), "/access_token")?.to_owned()),
            refresh_token: str_at(Some(tokens), "/refresh_token").map(str::to_owned),
            id_token: str_at(Some(tokens), "/id_token").map(str::to_owned),
            external_account_id: account_id_from_tokens(tokens, None),
            expires_at: None,
            project_id: None,
        })
    })
}

fn matches_login(value: &Value, expected: &AccountCredentials) -> bool {
    let tokens = &value["tokens"];
    !api_key_mode(value) && account_id_from_tokens(tokens, None) == expected.external_account_id
        && str_at(Some(tokens), "/access_token") == expected.access_token.as_deref()
        && str_at(Some(tokens), "/refresh_token") == expected.refresh_token.as_deref()
}

pub fn activate_checked(account: &AccountRecord, expected: Option<&AccountCredentials>) -> Result<(), String> {
    let _writer = AUTH_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let creds = account.credentials.as_ref().ok_or("Codex 계정에 저장된 인증 정보가 없습니다")?;
    let access_token = nonempty(creds.access_token.as_deref()).ok_or("Access token이 없어 전환할 수 없습니다")?;
    let account_id = nonempty(creds.external_account_id.as_deref()).ok_or("ChatGPT Account ID가 없어 전환할 수 없습니다")?;

    let codex_dir = codex_home().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    std::fs::create_dir_all(&codex_dir).map_err(|e| format!("{} 생성 실패: {e}", codex_dir.display()))?;
    let auth_path = codex_dir.join("auth.json");
    let prev = super::read_optional_file(&auth_path)?;
    let value = prev.as_deref().and_then(|v| serde_json::from_slice::<Value>(v).ok()).unwrap_or_default();
    if expected.is_some_and(|e| !matches_login(&value, e)) { return Err("login_changed".into()); }
    let mut root = value.as_object().cloned().unwrap_or_default();
    root.insert("auth_mode".into(), json!("chatgpt"));
    root.entry("OPENAI_API_KEY".to_owned()).or_insert(Value::Null);
    let mut tokens = root.get("tokens").and_then(Value::as_object).cloned().unwrap_or_default();
    tokens.insert("id_token".into(), json!(creds.id_token.as_deref().unwrap_or_default()));
    tokens.insert("access_token".into(), json!(access_token));
    tokens.insert("refresh_token".into(), json!(creds.refresh_token.as_deref().unwrap_or_default()));
    tokens.insert("account_id".into(), json!(account_id));
    root.insert("tokens".into(), Value::Object(tokens));
    root.insert("last_refresh".into(), json!(Utc::now().to_rfc3339()));

    let bytes = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    if super::read_optional_file(&auth_path)? != prev { return Err("login_changed".into()); }
    write_with_backup(&auth_path, prev.as_deref(), &bytes)?;
    AUTH_JSON_CACHE.invalidate(&auth_path);
    Ok(())
}

fn find_codex_binary() -> Option<PathBuf> {
    if let Some(p) = CODEX_BIN_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone() && p.is_file() { return Some(p); }
    let found = codex_home()
        .and_then(|c| std::fs::read_dir(c.join("packages/app-server-daemon/releases")).ok())
        .and_then(|e| e.flatten().map(|x| x.path().join("bin/codex")).filter(|p| p.is_file()).max())
        .or_else(|| {
            let h = dirs::home_dir()?;
            [".bun/bin/codex", ".local/bin/codex", ".cargo/bin/codex"].into_iter().map(|r| h.join(r)).find(|p| p.is_file())
        })
        .or_else(|| ["/opt/homebrew/bin/codex", "/usr/local/bin/codex", "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"].into_iter().map(PathBuf::from).find(|p| p.is_file()));
    if let Some(ref p) = found { *CODEX_BIN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone()); }
    found
}

fn codex_path(home: &std::path::Path) -> String {
    format!("{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:{}/.local/bin:/usr/bin:/bin", home.display(), home.display())
}

pub fn daemon_present() -> bool {
    codex_home().is_some_and(|dir| dir.join("app-server-daemon/daemon.pid").exists()
        || dir.join("app-server-control/app-server-control.sock").exists())
}

pub async fn restart_local_daemon() -> Result<bool, String> {
    if !daemon_present() { return Ok(false); }
    let home = dirs::home_dir().ok_or("restart_failed")?;
    let mut cmd = tokio::process::Command::new(find_codex_binary().ok_or("restart_failed")?);
    cmd.args(["app-server", "daemon", "restart"]).env("PATH", codex_path(&home))
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // A restart can still be draining a running daemon. Leave the command alive to finish it.
    match tokio::time::timeout(Duration::from_secs(12), tokio::spawn(async move { cmd.status().await })).await {
        Ok(Ok(Ok(status))) if status.success() => Ok(true),
        Err(_) => Err("restart_pending".into()),
        _ => Err("restart_failed".into()),
    }
}

pub fn decode_jwt_claims(jwt: &str) -> Option<Value> { jwt_claims(jwt) }
fn jwt_exp(jwt: &str) -> Option<i64> { decode_jwt_claims(jwt)?.get("exp")?.as_i64() }

pub(crate) fn id_token_email(token: Option<&str>) -> Option<String> {
    str_at(token.and_then(decode_jwt_claims).as_ref(), "/email").map(str::to_owned)
}

fn different_users(a: Option<&str>, b: Option<&str>) -> bool {
    // Most polls see the same pair that was saved on the previous poll.
    a != b && id_token_email(a).zip(id_token_email(b)).is_some_and(|(x, y)| !x.eq_ignore_ascii_case(&y))
}

pub fn access_expiry(c: &AccountCredentials) -> Option<i64> {
    c.access_token.as_deref().and_then(jwt_exp).or(c.expires_at)
}

pub(crate) fn pull_active_local_creds(saved: &mut AccountCredentials, live: AccountCredentials) -> bool {
    let Some(aid) = nonempty(live.external_account_id.as_deref()) else { return false };
    if nonempty(saved.external_account_id.as_deref()) != Some(aid) { return false; }
    if different_users(saved.id_token.as_deref(), live.id_token.as_deref()) { return false; }
    let expiry = access_expiry(&live);
    // A stale pair still identifies the active workspace. LocalAuto must leave its refresh to the CLI.
    if expiry.zip(access_expiry(saved)).is_some_and(|(local, vault)| local < vault) { return true; }
    if nonempty(live.access_token.as_deref()).is_some() {
        saved.access_token = live.access_token;
        saved.expires_at = expiry;
    }
    if nonempty(live.refresh_token.as_deref()).is_some() { saved.refresh_token = live.refresh_token; }
    if nonempty(live.id_token.as_deref()).is_some() { saved.id_token = live.id_token; }
    true
}

fn extract_creds(account: &AccountRecord) -> Result<(String, String), String> {
    let c = account.credentials.as_ref().ok_or("Codex 인증 정보가 없습니다")?;
    Ok((
        nonempty(c.access_token.as_deref()).ok_or("Access token 없음")?.to_owned(),
        nonempty(c.external_account_id.as_deref()).ok_or("ChatGPT Account ID 없음")?.to_owned(),
    ))
}

async fn prepare_creds(client: &Client, account: &mut AccountRecord, fail_on_refresh: bool, allow_rotation: bool) -> Result<(String, String, bool), String> {
    let active_local = account.credentials.as_mut().zip(read_local_auth_credentials()).is_some_and(|(saved, live)| pull_active_local_creds(saved, live));
    let self_refresh = allow_rotation && (account.source == AccountSource::OAuth || !active_local)
        && account.credentials.as_ref().and_then(|c| nonempty(c.refresh_token.as_deref())).is_some();
    if self_refresh {
        let exp = account.credentials.as_ref().and_then(access_expiry);
        if exp.is_some_and(|e| e <= Utc::now().timestamp() + 120) {
            let res = refresh_oauth_token(client, account).await;
            if fail_on_refresh { res?; }
        }
    }
    let (at, aid) = extract_creds(account)?;
    Ok((at, aid, self_refresh))
}

fn codex_req(client: &Client, method: reqwest::Method, url: &str, token: &str, aid: &str) -> reqwest::RequestBuilder {
    client.request(method, url).bearer_auth(token).header("ChatGPT-Account-Id", aid).header("Accept", "application/json").header("Originator", "Codex Desktop")
}

async fn codex_get_json(client: &Client, url: &str, token: &str, aid: &str, beta: bool, timeout: Option<Duration>, usage_id: Option<&str>) -> Result<Value, String> {
    let mut req = codex_req(client, reqwest::Method::GET, url, token, aid);
    if beta { req = req.header("OpenAI-Beta", "codex-1"); }
    if let Some(t) = timeout { req = req.timeout(t); }
    let svc = usage_id.map(|_| "Codex");
    let resp = req.send().await.map_err(|e| svc.map_or_else(|| e.to_string(), |s| super::format_network_error(s, &e)))?;
    if !resp.status().is_success() { return Err(codex_http_error(&resp, usage_id)); }
    resp.json::<Value>().await.map_err(|e| svc.map_or_else(|| e.to_string(), |s| format!("{s} 응답 파싱 실패: {e}")))
}

fn codex_http_error(resp: &reqwest::Response, usage_id: Option<&str>) -> String {
    let Some(id) = usage_id else { return format!("HTTP {}", resp.status()) };
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS { super::throttle(id, resp); }
    format!("Codex API HTTP {}", resp.status())
}

async fn send_responses_ping(client: &Client, token: &str, aid: &str, timeout_secs: u64, svc: &str) -> Result<reqwest::Response, String> {
    codex_req(client, reqwest::Method::POST, RESPONSES_URL, token, aid)
        .header("Accept", "text/event-stream")
        .json(&json!({ "model": "gpt-5.1-codex-mini", "instructions": "Reply with ok.", "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "ok" }] }], "store": false, "stream": true }))
        .timeout(Duration::from_secs(timeout_secs))
        .send().await.map_err(|e| super::format_network_error(svc, &e))
}

pub async fn consume_reset_credit(client: &Client, account: &mut AccountRecord, credit_id: &str) -> Result<String, String> {
    let request_id = uuid::Uuid::new_v4().to_string();
    consume_reset_credit_with_request_id(client, account, credit_id, &request_id).await
}

pub async fn consume_reset_credit_with_request_id(
    client: &Client,
    account: &mut AccountRecord,
    credit_id: &str,
    redeem_request_id: &str,
) -> Result<String, String> {
    let (token, aid, self_refresh) = prepare_creds(client, account, true, true).await?;
    let body = json!({ "redeem_request_id": redeem_request_id, "credit_id": credit_id });
    let send = async |t: &str, a: &str| {
        codex_req(client, reqwest::Method::POST, RESET_CREDITS_CONSUME_URL, t, a)
            .header("OpenAI-Beta", "codex-1").json(&body).timeout(Duration::from_secs(15))
            .send().await.map_err(|e| super::format_network_error("Codex 리셋권 적용", &e))
    };
    let mut resp = send(&token, &aid).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && self_refresh {
        refresh_oauth_token(client, account).await?;
        let (t2, a2) = extract_creds(account)?;
        resp = send(&t2, &a2).await?;
    }
    if !resp.status().is_success() { return Err(format!("Codex 리셋권 적용 거부 (HTTP {})", resp.status())); }
    let val: Value = resp.json().await.map_err(|e| format!("Codex 응답 파싱 실패: {e}"))?;
    match val.get("code").and_then(Value::as_str).unwrap_or("unknown") {
        code @ ("reset" | "already_redeemed") => Ok(code.to_owned()),
        "nothing_to_reset" => Err("현재 사용량이 0%이거나 초기화할 한도가 없습니다 (nothing_to_reset)".into()),
        "no_credit" => Err("해당 리셋권이 이미 만료되었거나 소진되었습니다 (no_credit)".into()),
        other => Err(format!("예상치 못한 리셋권 응답: {other}")),
    }
}

pub fn discover_local() -> Option<AccountRecord> {
    let (access_token, account_id, email) = with_local_auth_json(|v| {
        let tokens = v.get("tokens")?;
        let access_token = str_at(Some(tokens), "/access_token")?.to_owned();
        let claims = str_at(Some(tokens), "/id_token").and_then(decode_jwt_claims);
        Some((access_token, account_id_from_tokens(tokens, claims.as_ref())?, str_at(claims.as_ref(), "/email").map(str::to_owned)))
    })?;
    let label = email.clone().unwrap_or_else(|| "Codex 로컬 계정".into());
    Some(new_account(format!("codex-local-{account_id}"), ProviderKind::Codex, AccountSource::LocalAuto, label, email, Some(AccountCredentials {
        access_token: Some(access_token), refresh_token: None, id_token: None,
        external_account_id: Some(account_id), expires_at: None, project_id: None,
    })))
}

/// Banked Resets are actionable near the limit or shortly before one expires. Unknown usage counts as near.
fn reset_credits_needed(account: &AccountRecord, now: DateTime<Utc>) -> bool {
    let max_used = account.windows.iter().filter_map(|w| w.used_percent).reduce(f64::max);
    max_used.is_none_or(|u| u >= 90.0)
        || account.api_banked_resets.iter().any(|b| b.expires_at.is_some_and(|e| e - now <= chrono::Duration::hours(72)))
}

async fn fetch_reset_credits(client: &Client, t: &str, a: &str) -> Option<Value> {
    codex_get_json(client, RESET_CREDITS_URL, t, a, true, None, None).await.ok()
}

/// `None` means the credits were not read, so the saved list stays as it is.
fn apply_reset_credits(credits: Option<&Value>, account: &mut AccountRecord) {
    let Some(v) = credits else { return };
    account.api_banked_resets = parse_reset_credits(v);
    RESET_CREDITS_FRESH.put(account.id.clone(), ());
}

async fn fetch_sync_bundle(client: &Client, id: &str, t: &str, a: &str, with_credits: bool) -> (Result<Value, String>, Option<Value>, Result<Value, String>, Result<Value, String>) {
    let sub_url = format!("{SUBSCRIPTIONS_URL}?account_id={a}");
    tokio::join!(
        codex_get_json(client, USAGE_URL, t, a, false, None, Some(id)),
        async { if with_credits { fetch_reset_credits(client, t, a).await } else { None } },
        codex_get_json(client, PROFILE_URL, t, a, false, Some(Duration::from_secs(6)), None),
        codex_get_json(client, &sub_url, t, a, false, Some(Duration::from_secs(6)), None),
    )
}

pub async fn sync_usage(client: &Client, account: &mut AccountRecord, mode: SyncMode, allow_rotation: bool) -> Result<(), String> {
    let (token, aid, self_refresh) = prepare_creds(client, account, false, allow_rotation).await?;
    if !allow_rotation && mode == SyncMode::Manual {
        let usage = codex_get_json(client, USAGE_URL, &token, &aid, false, None, Some(&account.id)).await?;
        return parse_usage(&usage, account);
    }
    let with_credits = mode != SyncMode::Auto || RESET_CREDITS_FRESH.get(&account.id).is_none() || reset_credits_needed(account, Utc::now());
    let (u, mut c, mut p, mut s) = fetch_sync_bundle(client, &account.id, &token, &aid, with_credits).await;
    let usage_val = match u {
        Ok(v) => v,
        Err(e) if e.contains("401") && self_refresh => {
            super::remember_usage_error(account, e);
            refresh_oauth_token(client, account).await?;
            let (t2, a2) = extract_creds(account)?;
            let (u2, c2, p2, s2) = fetch_sync_bundle(client, &account.id, &t2, &a2, with_credits).await;
            (c, p, s) = (c2, p2, s2);
            u2?
        }
        Err(e) => return Err(e),
    };
    parse_usage(&usage_val, account)?;
    if !with_credits && reset_credits_needed(account, Utc::now()) {
        let (t, a) = extract_creds(account)?;
        c = fetch_reset_credits(client, &t, &a).await;
    }
    apply_reset_credits(c.as_ref(), account);
    if let Ok(v) = p { account.profile_stats = parse_profile_stats(&v, account); }
    apply_subscription_billing(s.ok().as_ref(), account);
    Ok(())
}

#[derive(Deserialize)]
struct RefreshResponse { access_token: String, refresh_token: Option<String>, id_token: Option<String>, expires_in: i64 }

async fn refresh_oauth_token(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    let rt = account.credentials.as_ref().and_then(|c| nonempty(c.refresh_token.as_deref())).ok_or("Refresh token이 없어 재로그인이 필요합니다")?.to_owned();
    let resp = client.post(CODEX_TOKEN_URL)
        .form(&[("grant_type", "refresh_token"), ("client_id", CODEX_CLIENT_ID), ("refresh_token", rt.as_str())])
        .send().await.map_err(|e| super::format_network_error("Codex 토큰 갱신", &e))?;
    if !resp.status().is_success() { return Err(format!("Codex 토큰 갱신 거부 (HTTP {})", resp.status())); }
    let body: RefreshResponse = resp.json().await.map_err(|e| format!("토큰 응답 파싱 오류: {e}"))?;
    let before = account.credentials.clone();
    let Some(c) = account.credentials.as_mut() else { return Ok(()) };
    c.access_token = Some(body.access_token);
    if body.refresh_token.is_some() { c.refresh_token = body.refresh_token; }
    if body.id_token.is_some() { c.id_token = body.id_token; }
    c.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    // The old refresh token is now spent: keep ~/.codex/auth.json in lockstep when it holds this same account.
    if account.source == AccountSource::OAuth { mirror_oauth_tokens(c); }
    super::save_renewed_login(account, before).await;
    Ok(())
}

pub fn mirror_oauth_tokens(creds: &AccountCredentials) {
    if let Some(path) = local_auth_path() && let Err(e) = mirror_refreshed_tokens_to_auth_json(&path, creds) {
        tracing::warn!("Codex auth.json 토큰 동기화 실패: {e}");
    }
}

/// Writes rotated tokens into `auth.json` iff it belongs to the same ChatGPT account (other fields preserved).
fn mirror_refreshed_tokens_to_auth_json(path: &Path, creds: &AccountCredentials) -> Result<bool, String> {
    let _writer = AUTH_WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(aid) = nonempty(creds.external_account_id.as_deref()) else { return Ok(false) };
    let Some(prev) = super::read_optional_file(path)? else { return Ok(false) };
    let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&prev) else { return Ok(false) };
    if root.get("tokens").and_then(|t| account_id_from_tokens(t, None)).as_deref() != Some(aid) { return Ok(false); }
    let Some(Value::Object(tokens)) = root.get_mut("tokens") else { return Ok(false) };
    if different_users(tokens.get("id_token").and_then(Value::as_str), creds.id_token.as_deref()) { return Ok(false); }
    for (key, val) in [("access_token", &creds.access_token), ("refresh_token", &creds.refresh_token), ("id_token", &creds.id_token)] {
        if let Some(v) = nonempty(val.as_deref()) { tokens.insert(key.into(), json!(v)); }
    }
    root.insert("last_refresh".into(), json!(Utc::now().to_rfc3339()));
    let bytes = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    if super::read_optional_file(path)?.as_deref() != Some(&prev) { return Ok(false); }
    let res = atomic_write_private(path, &bytes).map_err(|e| format!("{} 교체 실패: {e}", path.display()));
    AUTH_JSON_CACHE.invalidate(path);
    res.map(|()| true)
}

fn apply_subscription_billing(sub_val: Option<&Value>, account: &mut AccountRecord) {
    if account.billing.renewal_source.as_deref() == Some("manual") { return; }
    if let Some(sub) = sub_val {
        let cancels_at = str_at(Some(sub), "/entitlement/cancels_at").is_some();
        let will_renew = sub.get("will_renew").and_then(Value::as_bool)
            .or_else(|| sub.pointer("/last_active_subscription/will_renew").and_then(Value::as_bool))
            .unwrap_or(!cancels_at);
        let auto_renew = will_renew && !cancels_at;
        let ptrs: [&str; 4] = if auto_renew {
            ["/entitlement/renews_at", "/active_until", "/entitlement/cancels_at", "/entitlement/expires_at"]
        } else {
            ["/entitlement/cancels_at", "/entitlement/expires_at", "/active_until", "/entitlement/renews_at"]
        };
        if let Some(dt) = ptrs.into_iter().find_map(|p| str_at(Some(sub), p))
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Local))
        {
            account.billing.subscription_ends_at = (!auto_renew).then(|| dt.with_timezone(&Utc));
            account.billing.next_renewal_date = Some(dt.format("%Y-%m-%d").to_string());
            account.billing.renewal_day = Some(dt.day() as u8);
            account.billing.sync_auto_renew(auto_renew, false);
            account.billing.renewal_source = Some("api".into());
            if account.billing.currency.is_none() && let Some(cur) = str_at(Some(sub), "/entitlement/billing_currency") {
                account.billing.currency = Some(cur.to_owned());
            }
            return;
        }
        if !auto_renew {
            account.billing.sync_auto_renew(false, false);
            account.billing.renewal_source = Some("api".into());
            return;
        }
    }
    if account.billing.renewal_source.as_deref() == Some("api") { return; }
    if let Some(claims) = account.credentials.as_ref().and_then(|c| c.id_token.as_deref()).and_then(decode_jwt_claims)
        && let Some(dt) = str_at(Some(&claims), "/https:~1~1api.openai.com~1auth/chatgpt_subscription_active_until")
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Local))
    {
        account.billing.renewal_day = Some(dt.day() as u8);
        account.billing.next_renewal_date = (dt.date_naive() >= Local::now().date_naive()).then(|| dt.format("%Y-%m-%d").to_string());
        account.billing.sync_auto_renew(true, false);
        account.billing.renewal_source = Some("api".into());
    }
}

fn parse_window(w: &Value, id: String, label: String) -> Option<QuotaWindow> {
    if !w.is_object() { return None; }
    let used = w.get("used_percent").and_then(Value::as_f64);
    Some(QuotaWindow {
        id, label, remaining_percent: used.map(|u| (100.0 - u).clamp(0.0, 100.0)),
        used_percent: used.map(|u| u.clamp(0.0, 100.0)),
        window_seconds: w.get("limit_window_seconds").and_then(Value::as_u64),
        resets_at: w.get("reset_at").and_then(Value::as_i64).and_then(|ts| DateTime::from_timestamp(ts, 0)),
        extra_note: None,
    })
}

#[optimize(speed)]
fn parse_usage(value: &Value, account: &mut AccountRecord) -> Result<(), String> {
    super::clear_throttle(&account.id);
    if let Some(plan) = value.get("plan_type").and_then(Value::as_str) { account.plan = Some(plan.to_owned()); }
    let mut windows = Vec::new();
    if let Some(rate) = value.get("rate_limit") {
        if let Some(p) = rate.get("primary_window") {
            let lbl = if p.get("limit_window_seconds").and_then(Value::as_u64) == Some(604_800) { "Weekly" } else { "Session (5h)" };
            windows.extend(parse_window(p, "codex-primary".into(), lbl.into()));
        }
        if let Some(s) = rate.get("secondary_window") {
            let lbl = if s.get("limit_window_seconds").and_then(Value::as_u64) == Some(18_000) { "Session (5h)" } else { "Weekly (7d)" };
            windows.extend(parse_window(s, "codex-secondary".into(), lbl.into()));
        }
    }
    if let Some(add) = value.get("additional_rate_limits").and_then(Value::as_array) {
        for (idx, item) in add.iter().enumerate() {
            let raw = item.get("limit_name").and_then(Value::as_str).unwrap_or("Extra");
            let name = if raw.to_ascii_lowercase().contains("spark") { "Codex Spark" } else { raw };
            if let Some(rate) = item.get("rate_limit") {
                if let Some(p) = rate.get("primary_window") { windows.extend(parse_window(p, format!("codex-add-{idx}-p"), format!("{name} Session"))); }
                if let Some(s) = rate.get("secondary_window") { windows.extend(parse_window(s, format!("codex-add-{idx}-s"), format!("{name} Weekly"))); }
            }
        }
    }
    account.extra_credits_balance = value.pointer("/credits/balance").and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
    account.windows = windows;
    Ok(())
}

#[optimize(speed)]
fn parse_profile_stats(value: &Value, account: &AccountRecord) -> Option<UsageProfileStats> {
    let stats = value.get("stats")?.as_object()?;
    let peak_daily_tokens = stats.get("peak_daily_tokens").and_then(Value::as_u64);
    let buckets = stats.get("daily_usage_buckets").or_else(|| stats.get("dailyUsageBuckets")).and_then(Value::as_array)?;
    let daily: Vec<_> = buckets.iter().filter_map(|b| {
        let prefix = b.get("start_date").or_else(|| b.get("date")).and_then(Value::as_str)?.get(..10)?;
        let date = chrono::NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok()?;
        let tok = b.get("tokens").or_else(|| b.get("total_tokens")).and_then(Value::as_u64).unwrap_or(0);
        Some((date, tok))
    }).collect();

    let cutoff = Utc::now().date_naive() - chrono::Duration::days(6);
    let mut daily_7d: Vec<_> = daily.iter().filter(|(d, _)| *d >= cutoff)
        .map(|(d, t)| DailyTokenBucket { date: d.to_string(), tokens: *t }).collect();
    daily_7d.sort_by(|a, b| a.date.cmp(&b.date));
    let last_7d_tokens: u64 = daily_7d.iter().map(|b| b.tokens).sum();

    let (mut cur_tok, mut cal_cap) = (None, None);
    if let Some(w) = account.windows.iter().find(|w| w.window_seconds == Some(604_800) || w.label.to_ascii_lowercase().contains("weekly"))
        && let Some(reset_at) = w.resets_at
    {
        let start = (reset_at - chrono::Duration::days(7)).date_naive();
        let sum: u64 = daily.iter().filter(|(d, _)| *d >= start).map(|(_, t)| *t).sum();
        if sum > 0 {
            cur_tok = Some(sum);
            if let Some(used_pct) = w.used_percent.filter(|&p| p >= 5.0) {
                cal_cap = Some((sum as f64 / (used_pct / 100.0)).round() as u64);
            }
        }
    }
    Some(UsageProfileStats {
        current_window_tokens: cur_tok, last_7d_tokens: (last_7d_tokens > 0).then_some(last_7d_tokens),
        peak_daily_tokens, calibrated_weekly_capacity: cal_cap, daily_tokens_7d: daily_7d,
    })
}

#[optimize(speed)]
fn parse_reset_credits(value: &Value) -> Vec<BankedResetCredit> {
    let now = Utc::now();
    let Some(credits) = value.get("credits").and_then(Value::as_array) else { return vec![] };
    let mut out = Vec::new();
    for (idx, item) in credits.iter().enumerate() {
        if item.get("status").and_then(Value::as_str) != Some("available") { continue; }
        let expires_at = item.get("expires_at").and_then(Value::as_str).and_then(parse_rfc3339_utc);
        if expires_at.is_some_and(|exp| exp <= now) { continue; }
        out.push(BankedResetCredit {
            id: item.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| format!("codex-br-{idx}")),
            label: format!("Codex Banked Reset #{}", out.len() + 1), expires_at, source: "codex_api".into(),
            grant_id: None, usable_now: None, use_requires_limit: None, effective_expires_at: None,
            cutoff_by_subscription: None, survival_policy: None, clears: vec![],
        });
    }
    out.sort_by_key(|c| c.expires_at);
    out
}

async fn send_responses_with_retry(client: &Client, account: &mut AccountRecord, timeout_secs: u64, svc: &str) -> Result<reqwest::Response, String> {
    let (token, aid, self_refresh) = prepare_creds(client, account, false, true).await?;
    let mut resp = send_responses_ping(client, &token, &aid, timeout_secs, svc).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && self_refresh {
        refresh_oauth_token(client, account).await?;
        let (t2, a2) = extract_creds(account)?;
        resp = send_responses_ping(client, &t2, &a2, timeout_secs, svc).await?;
    }
    Ok(resp)
}

struct EphemeralCodexDir(PathBuf);
impl EphemeralCodexDir {
    fn new() -> std::io::Result<Self> {
        let p = std::env::temp_dir().join(format!("nocap-codex-5h-{}", uuid::Uuid::new_v4()));
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&p)?;
        Ok(Self(p))
    }
}
impl Drop for EphemeralCodexDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    let is_active = account.credentials.as_ref().and_then(|c| c.external_account_id.as_deref())
        .zip(read_active_local_account_id()).is_some_and(|(a, b)| a == b);
    if is_active && let Some(bin) = find_codex_binary() && let Ok(isolated) = EphemeralCodexDir::new() {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        let mut cmd = tokio::process::Command::new(&bin);
        cmd.args(["exec", "--ephemeral", "--skip-git-repo-check", "-m", "gpt-5.1-codex-mini", "reply ok"])
            .current_dir(&isolated.0).env("PATH", codex_path(&home))
            .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await && out.status.success() {
            return Ok("Codex CLI (--ephemeral)".into());
        }
    }
    let resp = send_responses_with_retry(client, account, 15, "Codex 5h 시동").await?;
    if !resp.status().is_success() { return Err(format!("Codex 5h 시동 거부 (HTTP {})", resp.status())); }
    Ok("Codex API (mini)".into())
}

#[derive(Debug, Clone)]
pub struct ResetProbeResult { pub http_status: u16, pub rate_limited: bool, pub header_used_percent: Option<f64> }

pub async fn probe_reset_direct(client: &Client, account: &mut AccountRecord) -> Result<ResetProbeResult, String> {
    let resp = send_responses_with_retry(client, account, 18, "Codex 리셋 확인 핑").await?;
    let status = resp.status().as_u16();
    let header_used_percent = resp.headers().get("x-codex-primary-used-percent")
        .or_else(|| resp.headers().get("x-codex-secondary-used-percent"))
        .and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<f64>().ok());
    if status == 429 { return Ok(ResetProbeResult { http_status: status, rate_limited: true, header_used_percent }); }
    if !(200..300).contains(&status) { return Err(format!("Codex 확인 핑 거부 (HTTP {status})")); }
    let _ = tokio::time::timeout(Duration::from_secs(8), resp.bytes()).await;
    Ok(ResetProbeResult { http_status: status, rate_limited: false, header_used_percent })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn sample() -> AccountRecord {
        let mut a = new_account("codex-test".into(), ProviderKind::Codex, AccountSource::OAuth, "test".into(), None, None);
        a.plan = Some("pro".into());
        a
    }

    #[test]
    fn codex_home_prefers_a_nonempty_env_override() {
        let home = Some(PathBuf::from("/home/dev"));
        assert_eq!(resolve_codex_home(Some("/srv/codex".into()), home.clone()), Some(PathBuf::from("/srv/codex")));
        assert_eq!(resolve_codex_home(Some("/srv/codex".into()), None), Some(PathBuf::from("/srv/codex")));
        for env in [None, Some(OsString::new())] {
            assert_eq!(resolve_codex_home(env.clone(), home.clone()), Some(PathBuf::from("/home/dev/.codex")));
            assert_eq!(resolve_codex_home(env, None), None);
        }
    }

    #[test]
    fn auto_sync_reads_reset_credits_only_near_the_limit_or_an_expiry() {
        let now = Utc::now();
        let mut acc = sample();
        assert!(reset_credits_needed(&acc, now), "usage is unknown before the first sync");
        let usage = |weekly: f64| json!({"rate_limit": {
            "primary_window": {"used_percent": 12.0, "limit_window_seconds": 18_000}, "secondary_window": {"used_percent": weekly, "limit_window_seconds": 604_800}
        }});
        for (weekly, expected) in [(0.0, false), (89.9, false), (90.0, true), (100.0, true)] {
            parse_usage(&usage(weekly), &mut acc).unwrap();
            assert_eq!(reset_credits_needed(&acc, now), expected, "{weekly}%");
        }
        parse_usage(&usage(10.0), &mut acc).unwrap();
        let grant = |hours: i64| json!({"credits": [{"id": "g1", "status": "available", "expires_at": (now + chrono::Duration::hours(hours)).to_rfc3339()}]});
        for (hours, expected) in [(24, true), (71, true), (73, false)] {
            apply_reset_credits(Some(&grant(hours)), &mut acc);
            assert_eq!(reset_credits_needed(&acc, now), expected, "{hours}h");
        }
        apply_reset_credits(None, &mut acc);
        assert_eq!(acc.api_banked_resets.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["g1"], "a skipped read keeps the saved grants");
        apply_reset_credits(Some(&json!({"credits": []})), &mut acc);
        assert!(acc.api_banked_resets.is_empty());
    }

    fn fake_jwt(claims: Value) -> String {
        format!("test.{}.sig", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    #[test]
    fn active_workspace_rejects_older_pairs_and_adopts_the_live_expiry() {
        let now = Utc::now().timestamp();
        let pair = |days: i64| AccountCredentials {
            external_account_id: Some("workspace".into()), access_token: Some(fake_jwt(json!({"exp": now + days * 86400}))),
            refresh_token: Some(format!("refresh-{days}")), id_token: Some(format!("id-{days}")), ..Default::default()
        };
        let mut saved = pair(10);
        saved.expires_at = Some(now - 2 * 86400);
        let original = saved.clone();
        assert!(pull_active_local_creds(&mut saved, pair(-1)));
        assert_eq!(saved, original);
        assert!(pull_active_local_creds(&mut saved, pair(11)));
        assert_eq!(saved, AccountCredentials { expires_at: Some(now + 11 * 86400), ..pair(11) });
        let equal = AccountCredentials { access_token: Some("opaque".into()), expires_at: saved.expires_at, ..pair(12) };
        assert!(pull_active_local_creds(&mut saved, equal.clone()));
        assert_eq!(saved, equal);
        assert!(pull_active_local_creds(&mut saved, pair(-1)));
        assert_eq!(saved, equal);
        let opaque = AccountCredentials { access_token: Some("unreadable".into()), ..pair(13) };
        assert!(pull_active_local_creds(&mut saved, opaque.clone()));
        assert_eq!(saved, opaque);
    }

    #[test]
    fn sign_in_mirrors_only_the_same_workspace_and_person() {
        let path = std::env::temp_dir().join(format!("nocap-codex-signin-{}.json", uuid::Uuid::new_v4()));
        let creds = AccountCredentials {
            external_account_id: Some("workspace".into()), id_token: Some(fake_jwt(json!({"email": "user@example.test"}))),
            access_token: Some("new".into()), refresh_token: Some("rotated".into()), ..Default::default()
        };
        for (id, email, replace) in [("other", "user", false), ("workspace", "other", false), ("workspace", "USER", true)] {
            let token = fake_jwt(json!({"email": format!("{email}@example.test")}));
            let mut saved = creds.clone();
            let local = AccountCredentials {
                external_account_id: Some(id.into()), id_token: Some(token.clone()), access_token: Some("old".into()), ..Default::default()
            };
            assert_eq!(pull_active_local_creds(&mut saved, local), replace);
            if !replace { assert_eq!(saved, creds); }
            let original = json!({"tokens": {"account_id": id, "id_token": token,
                "access_token": "old", "refresh_token": "expired"}}).to_string();
            std::fs::write(&path, &original).unwrap();
            assert_eq!(mirror_refreshed_tokens_to_auth_json(&path, &creds), Ok(replace));
            let current = std::fs::read_to_string(&path).unwrap();
            if replace {
                let v: Value = serde_json::from_str(&current).unwrap();
                assert_eq!(v["tokens"], json!({"account_id": id, "id_token": creds.id_token, "access_token": "new", "refresh_token": "rotated"}));
            } else { assert_eq!(current, original); }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn quota_backoff_uses_the_saved_login_id() {
        let response = reqwest::Response::from(axum::http::Response::builder().status(429)
            .header("retry-after", "360").body("").unwrap());
        let now = Utc::now();
        assert!(codex_http_error(&response, Some("codex-test-login")).contains("Codex API HTTP 429"));
        let until = super::super::auto_backoff(ProviderKind::Codex, "codex-test-login", now).unwrap();
        assert!((until - now).num_seconds() >= 360);
        assert!(super::super::auto_backoff(ProviderKind::Codex, "codex-test-login", until).is_none());
        let mut a = new_account("codex-test-login".into(), ProviderKind::Codex, AccountSource::OAuth, "test".into(), None, None);
        parse_usage(&json!({}), &mut a).unwrap();
        assert!(super::super::auto_backoff(a.provider, &a.id, now).is_none());
    }

    #[test]
    fn optional_refresh_token_and_auth_mode_match_the_reader() {
        let expected = AccountCredentials { external_account_id: Some("a".into()), access_token: Some("access".into()), ..Default::default() };
        let mut value = json!({"auth_mode":"chatgpt","tokens":{"account_id":"a","access_token":"access","refresh_token":""}});
        assert!(matches_login(&value, &expected));
        assert!(!api_key_mode(&value));
        value["auth_mode"] = json!("apikey");
        assert!(api_key_mode(&value));
        assert!(!matches_login(&value, &expected));
        value["auth_mode"] = json!("chatgpt");
        value["tokens"]["refresh_token"] = json!("new");
        assert!(!matches_login(&value, &expected));
    }

    #[test]
    fn refresh_mirrors_rotated_tokens_only_into_matching_auth_json() {
        let dir = std::env::temp_dir().join(format!("nocap-codex-mirror-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        let original = json!({"OPENAI_API_KEY": "sk-keep", "auth_mode": "chatgpt", "custom": {"x": 1},
            "tokens": {"id_token": "old-id", "access_token": "old-access", "refresh_token": "old-refresh", "account_id": "acct-1", "extra": true}});
        std::fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        let creds = |aid: &str, id: Option<&str>| AccountCredentials {
            access_token: Some("new-access".into()), refresh_token: Some("new-refresh".into()), id_token: id.map(Into::into),
            external_account_id: Some(aid.into()), expires_at: None, project_id: None,
        };
        assert_eq!(mirror_refreshed_tokens_to_auth_json(&path, &creds("acct-other", None)), Ok(false));
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(), original);
        assert_eq!(AUTH_JSON_CACHE.get_or_load(&path, |p| serde_json::from_slice(&std::fs::read(p).ok()?).ok()), Some(original));

        assert_eq!(mirror_refreshed_tokens_to_auth_json(&path, &creds("acct-1", Some(" "))), Ok(true));
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((&v["OPENAI_API_KEY"], &v["custom"]["x"], &v["auth_mode"]), (&json!("sk-keep"), &json!(1), &json!("chatgpt")));
        assert_eq!(v["tokens"], json!({"id_token": "old-id", "access_token": "new-access", "refresh_token": "new-refresh", "account_id": "acct-1", "extra": true}));
        assert!(v["last_refresh"].as_str().is_some());
        assert_eq!(AUTH_JSON_CACHE.get_or_load(&path, |p| serde_json::from_slice(&std::fs::read(p).ok()?).ok()), Some(v), "cache invalidated");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(mirror_refreshed_tokens_to_auth_json(&dir.join("missing.json"), &creds("acct-1", None)), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn applies_codex_subscription_renews_at_and_respects_manual_override() {
        let mut acc = sample();
        let sub = json!({ "entitlement": { "renews_at": "2026-12-13T12:00:00+00:00", "cancels_at": null, "billing_currency": "USD" }, "will_renew": true });
        apply_subscription_billing(Some(&sub), &mut acc);
        assert_eq!((acc.billing.renewal_source.as_deref(), acc.billing.auto_renew, acc.billing.renewal_day, acc.billing.next_renewal_date.as_deref(), acc.billing.currency.as_deref()), (Some("api"), true, Some(13), Some("2026-12-13"), Some("USD")));

        acc.billing.apply_edit(Some(false), None);
        apply_subscription_billing(Some(&json!({"active_until": "2027-01-14T12:00:00Z", "will_renew": true})), &mut acc);
        assert_eq!((acc.billing.next_renewal_date.as_deref(), acc.billing.auto_renew), (Some("2027-01-14"), false));

        acc.billing.apply_edit(Some(true), None);
        let cancelled = json!({"active_until": "2027-01-14T12:00:00Z", "will_renew": false});
        apply_subscription_billing(Some(&cancelled), &mut acc);
        assert!(acc.billing.auto_renew && acc.billing.manual_auto_renew);
        acc.billing.reset_renewal();
        apply_subscription_billing(Some(&cancelled), &mut acc);
        assert!(!acc.billing.auto_renew && !acc.billing.manual_auto_renew);
        assert_eq!(acc.billing.subscription_ends_at, parse_rfc3339_utc("2027-01-14T12:00:00Z"));
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api"));

        (acc.billing.renewal_day, acc.billing.next_renewal_date, acc.billing.renewal_source) = (Some(5), Some("2026-12-05".into()), Some("manual".into()));
        apply_subscription_billing(Some(&sub), &mut acc);
        assert_eq!((acc.billing.renewal_day, acc.billing.next_renewal_date.as_deref()), (Some(5), Some("2026-12-05")));

        let mut c = sample();
        apply_subscription_billing(Some(&json!({ "entitlement": { "cancels_at": "2026-12-15T12:00:00+00:00" }, "will_renew": null, "last_active_subscription": { "will_renew": false } })), &mut c);
        assert!(!c.billing.auto_renew && c.billing.renewal_source.as_deref() == Some("api"));
        let enc = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        c.credentials = Some(AccountCredentials {
            access_token: None, refresh_token: None,
            id_token: Some(format!("{}.{}.sig", enc(r#"{"alg":"none"}"#), enc(r#"{"https://api.openai.com/auth":{"chatgpt_subscription_active_until":"2026-12-15T12:00:00Z"}}"#))),
            external_account_id: None, expires_at: None, project_id: None,
        });
        apply_subscription_billing(None, &mut c);
        assert!(!c.billing.auto_renew);
    }
}
