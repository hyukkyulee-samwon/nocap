use super::{
    KEYRING_PREFIX, TtlCache, decode_keyring_json, encode_hex, loopback_client, new_account,
    nonempty, parse_rfc3339_utc, ps_output, str_at,
};
use crate::models::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, NaiveDate, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::{Mutex, OnceLock, RwLock}, time::Duration};
use tokio::process::Command;

pub const AGY_CLIENT_ID: &str = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const LOCAL_SERVICE: &str = "exa.language_server_pb.LanguageServerService";
const CLOUDCODE_UA: &str = "antigravity/hub/2.23.0 darwin/arm64";
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "gemini";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "antigravity";
const CLOUDCODE_BASES: [&str; 2] = ["https://daily-cloudcode-pa.googleapis.com/v1internal:", "https://cloudcode-pa.googleapis.com/v1internal:"];
static KEYCHAIN_IO: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
struct CachedRpcEndpoint { pid: String, csrf: String, scheme: &'static str, port: u16 }

static RPC_ENDPOINT_CACHE: Mutex<Option<CachedRpcEndpoint>> = Mutex::new(None);
static USERINFO_CACHE: TtlCache<String, String> = TtlCache::new(Duration::from_secs(6 * 3600));
static LOAD_ASSIST_CACHE: TtlCache<String, (Option<String>, Option<String>)> = TtlCache::new(Duration::from_secs(15 * 60));
static MODELS_CACHE: TtlCache<(String, bool), Vec<String>> = TtlCache::new(Duration::from_secs(15 * 60));

pub fn agy_client_secret() -> String {
    std::env::var("TOKENRADAR_AGY_CLIENT_SECRET").ok().filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| ["GOCSPX", "-K58FWR486LdLJ1mLB8sXC4z6qDAf"].concat())
}

fn active_email_cache() -> &'static RwLock<Option<String>> {
    static EMAIL: OnceLock<RwLock<Option<String>>> = OnceLock::new();
    EMAIL.get_or_init(RwLock::default)
}
pub fn cached_active_local_email() -> Option<String> { active_email_cache().read().unwrap().clone() }
pub fn set_cached_active_local_email(email: Option<String>) {
    *active_email_cache().write().unwrap() = nonempty(email.as_deref()).map(str::to_owned);
}
fn cache_rpc_email_if_missing(email: Option<&str>) {
    if let Some(e) = nonempty(email) { active_email_cache().write().unwrap().get_or_insert_with(|| e.to_owned()); }
}

fn find_agy_language_servers(ps_text: &str) -> Vec<(String, String)> {
    ps_text.lines().filter_map(|line| {
        let t = line.trim();
        if !t.contains("Antigravity.app") || !t.contains("language_server") { return None; }
        let (pid, cmd) = t.split_once(char::is_whitespace)?;
        let mut it = cmd.split_whitespace();
        while let Some(arg) = it.next() {
            if let Some(v) = arg.strip_prefix("--csrf_token=") { return Some((pid.trim().to_owned(), v.to_owned())); }
            if arg == "--csrf_token" { return Some((pid.trim().to_owned(), it.next()?.to_owned())); }
        }
        None
    }).collect()
}

pub async fn discover_local_rpc(_client: &Client) -> Option<AccountRecord> {
    let ps_text = ps_output(Duration::from_secs(2)).await.ok()?;
    let candidates = find_agy_language_servers(&ps_text);
    if candidates.is_empty() { *RPC_ENDPOINT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None; return None; }
    let local = loopback_client();
    let cached = RPC_ENDPOINT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(c) = cached && candidates.iter().any(|(p, cs)| p == &c.pid && cs == &c.csrf) {
        if let Ok(acc) = probe_local_rpc(local, c.scheme, c.port, &c.csrf).await {
            cache_rpc_email_if_missing(acc.email.as_deref());
            return Some(acc);
        }
        *RPC_ENDPOINT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    for (pid, csrf) in candidates {
        let Ok(Ok(lsof)) = tokio::time::timeout(
            Duration::from_secs(2),
            Command::new("/usr/sbin/lsof")
                .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &pid])
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        ).await else { continue };
        let mut ports: Vec<u16> = String::from_utf8_lossy(&lsof.stdout).lines()
            .filter_map(|l| l.strip_prefix('n')?.rsplit_once(':')?.1.parse().ok()).collect();
        ports.sort_unstable();
        ports.dedup();
        for port in ports.into_iter().take(4) {
            for scheme in ["https", "http"] {
                if let Ok(acc) = probe_local_rpc(local, scheme, port, &csrf).await {
                    *RPC_ENDPOINT_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedRpcEndpoint { pid, csrf, scheme, port });
                    cache_rpc_email_if_missing(acc.email.as_deref());
                    return Some(acc);
                }
            }
        }
    }
    None
}

async fn rpc_call(client: &Client, scheme: &str, port: u16, csrf: &str, method: &str) -> Result<Value, String> {
    let resp = client.post(format!("{scheme}://127.0.0.1:{port}/{LOCAL_SERVICE}/{method}"))
        .header("x-codeium-csrf-token", csrf).header("Connect-Protocol-Version", "1")
        .json(&json!({ "metadata": { "ideName": "antigravity", "extensionName": "antigravity", "ideVersion": "unknown", "locale": "en" } }))
        .send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() { return Err(format!("HTTP {}", resp.status())); }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

fn extract_plan_from_json(v: &Value) -> Option<String> {
    const PTRS: &[&str] = &[
        "/paidTier/name", "/paidTier/id", "/currentTier/name", "/currentTier/id", "/userTier/name", "/userTier/id",
        "/userStatus/userTier/name", "/userStatus/userTier/id", "/userStatus/planStatus/planInfo/planName",
        "/userStatus/planStatus/planInfo/tierName", "/planStatus/planInfo/planName", "/plan/name",
        "/tier/name", "/tier/id", "/subscriptionTier", "/planName",
    ];
    PTRS.iter().find_map(|p| str_at(Some(v), p)).filter(|s| !s.eq_ignore_ascii_case("unknown")).map(str::to_owned)
}

async fn probe_local_rpc(client: &Client, scheme: &str, port: u16, csrf: &str) -> Result<AccountRecord, String> {
    let (status_res, quota_res) = tokio::join!(
        rpc_call(client, scheme, port, csrf, "GetUserStatus"),
        rpc_call(client, scheme, port, csrf, "RetrieveUserQuotaSummary"),
    );
    let status = status_res?;
    let email = status.pointer("/userStatus/email").and_then(Value::as_str).ok_or("no email")?.to_owned();
    let mut acc = new_account(local_account_id(&email), ProviderKind::Antigravity, AccountSource::LocalAuto, email.clone(), Some(email), None);
    acc.plan = extract_plan_from_json(&status);
    acc.windows = parse_summary_windows(&quota_res?)?;
    acc.last_synced_at = Some(Utc::now());
    Ok(acc)
}

#[cfg(target_os = "macos")]
async fn read_keychain_raw_checked() -> Result<Option<Vec<u8>>, String> {
    super::keychain_read_generic("Antigravity", KEYCHAIN_SERVICE, Some(KEYCHAIN_ACCOUNT)).await
}
#[cfg(not(target_os = "macos"))]
async fn read_keychain_raw_checked() -> Result<Option<Vec<u8>>, String> {
    Err("Antigravity Keychain 읽기 실패 (macOS에서만 지원됩니다)".into())
}

fn keychain_json(raw: &[u8]) -> Option<Value> {
    let raw = raw.trim_ascii();
    if let Some(enc) = raw.strip_prefix(KEYRING_PREFIX.as_bytes()) {
        serde_json::from_slice(&STANDARD.decode(enc.trim_ascii()).ok()?).ok()
    } else { decode_keyring_json(raw) }
}

fn decode_keychain_payload(raw: &[u8]) -> Result<(AccountCredentials, Option<String>, Value), String> {
    let val = keychain_json(raw).ok_or("Antigravity Keychain 읽기 실패 (잘못된 데이터 형식)")?;
    let tok = val.get("token").unwrap_or(&val);
    let (at, rt) = (str_at(Some(tok), "/access_token").map(str::to_owned), str_at(Some(tok), "/refresh_token").map(str::to_owned));
    if at.is_none() && rt.is_none() { return Err("Antigravity Keychain 읽기 실패 (토큰 없음)".into()); }
    let expires_at = str_at(Some(tok), "/expiry").and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|e| e.timestamp());
    let email = str_at(Some(&val), "/id_token_email").map(str::to_owned);
    Ok((AccountCredentials { access_token: at, refresh_token: rt, id_token: None, external_account_id: None, expires_at, project_id: None }, email, val))
}

pub async fn read_local_auth_credentials_checked() -> Result<Option<(AccountCredentials, Option<String>)>, String> {
    let _guard = KEYCHAIN_IO.lock().await;
    apply_keychain_read(read_keychain_raw_checked().await)
}

fn apply_keychain_read(read: Result<Option<Vec<u8>>, String>) -> Result<Option<(AccountCredentials, Option<String>)>, String> {
    let Some(raw) = read? else { set_cached_active_local_email(None); return Ok(None); };
    let (creds, email, _) = decode_keychain_payload(&raw)?;
    if email.is_some() { set_cached_active_local_email(email.clone()); }
    Ok(Some((creds, email)))
}

pub async fn read_local_auth_credentials() -> Option<(AccountCredentials, Option<String>)> {
    read_local_auth_credentials_checked().await.ok().flatten()
}
#[allow(dead_code, reason = "public API for background cache refresh")]
pub async fn refresh_active_local_email_cache() -> Option<String> {
    let _ = read_local_auth_credentials_checked().await;
    cached_active_local_email()
}
pub async fn discover_keychain() -> Option<AccountRecord> {
    let (creds, email) = read_local_auth_credentials().await?;
    Some(keychain_account(creds, email))
}
fn local_account_id(email: &str) -> String { format!("antigravity-local-{}", sanitize_id(email)) }
/// Stable per-login id for Keychain items lacking `id_token_email`, so distinct accounts never collide.
fn keychain_fallback_id(c: &AccountCredentials) -> String {
    use sha2::{Digest, Sha256};
    match nonempty(c.refresh_token.as_deref()).or(nonempty(c.access_token.as_deref())) {
        Some(tok) => format!("antigravity-keychain-{}", &encode_hex(&Sha256::digest(tok.as_bytes()))[..12]),
        None => "antigravity-keychain-default".into(),
    }
}
fn keychain_account(credentials: AccountCredentials, email: Option<String>) -> AccountRecord {
    let email = nonempty(email.as_deref()).map(str::to_owned);
    let id = email.as_deref().map(local_account_id).unwrap_or_else(|| keychain_fallback_id(&credentials));
    let label = email.clone().unwrap_or_else(|| "Antigravity 로컬 계정".into());
    new_account(id, ProviderKind::Antigravity, AccountSource::LocalAuto, label, email, Some(credentials))
}

#[cfg(any(target_os = "macos", test))]
fn switch_target(account: &AccountRecord) -> Result<(&AccountCredentials, &str), String> {
    let creds = account.credentials.as_ref()
        .filter(|c| nonempty(c.access_token.as_deref()).is_some() || nonempty(c.refresh_token.as_deref()).is_some())
        .ok_or("Antigravity OAuth 토큰이 없습니다")?;
    Ok((creds, nonempty(account.email.as_deref()).ok_or("Antigravity 계정 이메일이 없습니다")?))
}

#[cfg(any(target_os = "macos", test))]
#[optimize(size)]
fn build_keychain_payload(existing: Option<&Value>, account: &AccountRecord, now: DateTime<Utc>) -> Result<String, String> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use chrono::{Datelike, Local, SecondsFormat};
    use rand::RngCore;
    use serde::Serialize;
    #[derive(Serialize)]
    struct Token<'a> { access_token: &'a str, token_type: &'static str, refresh_token: &'a str, expiry: String, expires_in: i64 }
    #[derive(Serialize)]
    struct Payload<'a> { token: Token<'a>, auth_method: &'a str, id_token_email: &'a str, writer_id: String, #[serde(flatten)] extra: serde_json::Map<String, Value> }

    let (creds, email) = switch_target(account)?;
    let rt = nonempty(creds.refresh_token.as_deref()).unwrap_or("");
    let (expiry, expires_in) = match creds.expires_at {
        Some(ts) => (DateTime::from_timestamp(ts, 0).ok_or("Antigravity 토큰 만료 시간 오류")?, ts.saturating_sub(now.timestamp()).clamp(0, 3600)),
        None if !rt.is_empty() => (now - chrono::Duration::seconds(60), 0),
        None => (now + chrono::Duration::seconds(3500), 3599),
    };
    let expiry = expiry.with_timezone(&Local);
    if !(0..=9999).contains(&expiry.year()) { return Err("Antigravity 토큰 만료 시간 오류".into()); }
    let mut extra = existing.and_then(Value::as_object).cloned().unwrap_or_default();
    if extra.remove("token").is_none() && (extra.contains_key("access_token") || extra.contains_key("refresh_token")) {
        for k in ["access_token", "refresh_token", "id_token", "expiry", "expires_in", "token_type"] { extra.remove(k); }
    }
    extra.remove("id_token_email");
    let auth_method = extra.remove("auth_method");
    extra.remove("writer_id");
    let mut wb = [0u8; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut wb).map_err(|_| "Antigravity Keychain writer_id 생성 실패")?;
    let payload = Payload {
        token: Token { access_token: nonempty(creds.access_token.as_deref()).unwrap_or(""), token_type: "Bearer", refresh_token: rt, expiry: expiry.to_rfc3339_opts(SecondsFormat::Secs, true), expires_in },
        auth_method: auth_method.as_ref().and_then(Value::as_str).unwrap_or("consumer"),
        id_token_email: email, writer_id: URL_SAFE_NO_PAD.encode(wb), extra,
    };
    Ok(format!("{KEYRING_PREFIX}{}", STANDARD.encode(serde_json::to_vec(&payload).map_err(|_| "Antigravity Keychain 인코딩 실패")?)))
}

#[cfg(target_os = "macos")]
#[allow(dead_code, reason = "public API for account switching")]
pub async fn activate_local_account(account: &AccountRecord, expected: Option<&(AccountCredentials, Option<String>)>) -> Result<Option<String>, String> {
    switch_target(account)?;
    let _guard = KEYCHAIN_IO.lock().await;
    let existing = read_keychain_raw_checked().await?.as_deref().map(decode_keychain_payload).transpose()?;
    check_login(existing.as_ref(), expected)?;
    let existing = existing.map(|v| v.2);
    let payload = build_keychain_payload(existing.as_ref(), account, Utc::now())?.into_bytes();
    let res = super::keychain_write_generic("Antigravity", KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, &payload).await;
    finish_keychain_write(res, account)
}

#[cfg(any(target_os = "macos", test))]
fn check_login(current: Option<&(AccountCredentials, Option<String>, Value)>, expected: Option<&(AccountCredentials, Option<String>)>) -> Result<(), String> {
    if current.map(|v| (&v.0, &v.1)) == expected.map(|v| (&v.0, &v.1)) { Ok(()) } else { Err("login_changed".into()) }
}

#[cfg(any(target_os = "macos", test))]
fn finish_keychain_write(res: Result<(), String>, account: &AccountRecord) -> Result<Option<String>, String> {
    res.map_err(|e| if e.contains("시간 초과") { e } else { "Antigravity Keychain 쓰기 실패".into() })?;
    set_cached_active_local_email(account.email.clone());
    Ok(Some("reopen_antigravity".into()))
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code, reason = "public API for account switching")]
pub async fn activate_local_account(_account: &AccountRecord, _expected: Option<&(AccountCredentials, Option<String>)>) -> Result<Option<String>, String> {
    Err("Antigravity 자동 전환은 현재 macOS Keychain에서만 지원됩니다".into())
}

fn needs_token_refresh(account: &AccountRecord) -> bool {
    account.credentials.as_ref().is_some_and(|c| {
        nonempty(c.access_token.as_deref()).is_none() || c.expires_at.is_some_and(|exp| exp <= Utc::now().timestamp() + 120)
    })
}

pub async fn sync(client: &Client, account: &mut AccountRecord, allow_rotation: bool) -> Result<(), String> {
    if account.source == AccountSource::LocalAuto && account.credentials.is_none() {
        let probed = discover_local_rpc(client).await.ok_or("실행 중인 Antigravity 앱을 찾을 수 없습니다")?;
        if let (Some(exp), Some(act)) = (&account.email, &probed.email) && !exp.eq_ignore_ascii_case(act) {
            return Err(format!("현재 Antigravity 앱에 다른 계정({act})이 로그인되어 있습니다"));
        }
        account.windows = probed.windows;
        if probed.plan.is_some() { account.plan = probed.plan; }
        return Ok(());
    }
    if allow_rotation && needs_token_refresh(account) { refresh_google_token(client, account).await?; }
    let token = account.credentials.as_ref().and_then(|c| c.access_token.clone()).ok_or("Antigravity OAuth 토큰이 없습니다")?;
    match fetch_via_google_api(client, &token, account, allow_rotation).await {
        Ok(()) => Ok(()),
        Err(e) if allow_rotation && e.contains("401") => {
            super::remember_usage_error(account, e);
            refresh_google_token(client, account).await?;
            let fresh = account.credentials.as_ref().and_then(|c| c.access_token.clone()).ok_or("토큰 갱신 실패")?;
            fetch_via_google_api(client, &fresh, account, true).await
        }
        Err(e) => Err(e),
    }
}

#[derive(Deserialize)]
struct GoogleRefreshResp { access_token: String, expires_in: i64 }

async fn refresh_google_token(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    let rt = account.credentials.as_ref().and_then(|c| nonempty(c.refresh_token.as_deref())).ok_or("Google refresh token 없음 — 재로그인 필요")?.to_owned();
    let secret = agy_client_secret();
    let resp = client.post(GOOGLE_TOKEN_URL)
        .form(&[("grant_type", "refresh_token"), ("client_id", AGY_CLIENT_ID), ("client_secret", secret.as_str()), ("refresh_token", rt.as_str())])
        .send().await.map_err(|e| super::format_network_error("Google 토큰 갱신", &e))?;
    if !resp.status().is_success() { return Err(format!("Google 토큰 갱신 거부 (HTTP {})", resp.status())); }
    let body: GoogleRefreshResp = resp.json().await.map_err(|e| format!("Google 토큰 파싱 실패: {e}"))?;
    if let Some(c) = account.credentials.as_mut() {
        c.access_token = Some(body.access_token);
        c.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    }
    Ok(())
}

async fn cloudcode_post(client: &Client, url: &str, token: &str, ua: &str, body: &Value, timeout: Option<Duration>) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = client.post(url).bearer_auth(token).header("User-Agent", ua).json(body);
    if let Some(t) = timeout { req = req.timeout(t); }
    req.send().await
}

async fn load_code_assist(client: &Client, base: &str, token: &str) -> Option<(Option<String>, Option<String>)> {
    let resp = cloudcode_post(
        client, &format!("{base}loadCodeAssist"), token, CLOUDCODE_UA,
        &json!({ "metadata": { "ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" } }),
        Some(Duration::from_secs(5)),
    ).await.ok()?;
    if !resp.status().is_success() { return None; }
    let v = resp.json::<Value>().await.ok()?;
    let proj = str_at(Some(&v), "/cloudaicompanionProject/id").or_else(|| str_at(Some(&v), "/cloudaicompanionProject")).map(str::to_owned);
    Some((extract_plan_from_json(&v), proj))
}

async fn fetch_via_google_api(client: &Client, token: &str, account: &mut AccountRecord, profile: bool) -> Result<(), String> {
    if profile && (nonempty(account.email.as_deref()).is_none() || matches!(account.label.as_str(), "" | "Antigravity 로컬 계정") || USERINFO_CACHE.get(&account.id).is_none()) {
        let u_resp = client.get(USERINFO_URL).bearer_auth(token).send().await.map_err(|e| super::format_network_error("Antigravity(Google)", &e))?;
        if !u_resp.status().is_success() { return Err(format!("Google userinfo HTTP {}", u_resp.status())); }
        let u_val: Value = u_resp.json().await.map_err(|e| e.to_string())?;
        if let Some(email) = str_at(Some(&u_val), "/email") {
            USERINFO_CACHE.put(account.id.clone(), email.to_owned());
            account.email = Some(email.to_owned());
            if matches!(account.label.as_str(), "" | "Antigravity 로컬 계정") { account.label = email.to_owned(); }
        }
    }

    let mut last_err = "Antigravity 쿼터 조회 실패".to_owned();
    let mut project_id = account.credentials.as_ref().and_then(|c| c.project_id.clone());
    for base in CLOUDCODE_BASES {
        if profile && (project_id.is_none() || account.plan.is_none() || LOAD_ASSIST_CACHE.get(&account.id).is_none())
            && let Some((plan, proj)) = load_code_assist(client, base, token).await
        {
            if plan.is_some() { account.plan = plan.clone(); }
            if let Some(ref p) = proj {
                project_id = Some(p.clone());
                if let Some(c) = account.credentials.as_mut() { c.project_id = Some(p.clone()); }
            }
            LOAD_ASSIST_CACHE.put(account.id.clone(), (plan, proj));
        }
        let payload = project_id.as_ref().map_or_else(|| json!({}), |p| json!({ "project": p }));
        if let Ok(resp) = cloudcode_post(client, &format!("{base}retrieveUserQuotaSummary"), token, CLOUDCODE_UA, &payload, None).await
            .inspect_err(|e| last_err = super::format_network_error("Antigravity", e))
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if account.plan.is_none() { account.plan = extract_plan_from_json(&v); }
                    if let Ok(windows) = parse_summary_windows(&v) {
                        account.windows = windows;
                        if profile && account.plan.is_none() && let Some(probed) = discover_local_rpc(client).await {
                            let same = match (&account.email, &probed.email) { (Some(a), Some(b)) => a.eq_ignore_ascii_case(b), _ => true };
                            if same && probed.plan.is_some() { account.plan = probed.plan; }
                        }
                        return Ok(());
                    }
                }
            } else {
                last_err = format!("Antigravity summary HTTP {}", resp.status());
                if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    super::throttle(&account.id, &resp);
                    return Err(last_err);
                }
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED { return Err(last_err); }
            }
        }
        if let Ok(resp) = cloudcode_post(client, &format!("{base}retrieveUserQuota"), token, "agy", &payload, None).await
            .inspect_err(|e| last_err = super::format_network_error("Antigravity", e))
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await && let Ok(w) = parse_bucket_windows(&v) {
                    account.windows = w;
                    return Ok(());
                }
            } else {
                last_err = format!("Antigravity quota HTTP {}", resp.status());
                if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    super::throttle(&account.id, &resp);
                    return Err(last_err);
                }
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED { return Err(last_err); }
            }
        }
    }
    Err(last_err)
}

#[optimize(speed)]
fn parse_summary_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    let groups = value.get("groups").or_else(|| value.pointer("/response/groups")).or_else(|| value.pointer("/summary/groups"))
        .and_then(Value::as_array).ok_or("Antigravity groups 없음")?;
    let mut windows = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let gname = g.get("displayName").or_else(|| g.get("name")).and_then(Value::as_str).unwrap_or("");
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else { continue };
        let group_start = windows.len();
        for (bi, b) in buckets.iter().enumerate() {
            if b.get("disabled").and_then(Value::as_bool) == Some(true) { continue; }
            let raw_id = b.get("bucketId").or_else(|| b.get("id")).or_else(|| b.get("displayName")).and_then(Value::as_str).unwrap_or("quota");
            let label = match raw_id {
                "gemini-session" | "gemini-5h" => "Gemini Session (5h)".into(),
                "gemini-weekly" => "Gemini Weekly (7d)".into(),
                "3p-session" | "3p-5h" => "Claude (3P) Session (5h)".into(),
                "3p-weekly" => "Claude (3P) Weekly (7d)".into(),
                other if !gname.is_empty() => format!("{gname} {other}"),
                other => other.to_owned(),
            };
            let rem = b.get("remainingFraction").or_else(|| b.get("remaining_fraction")).or_else(|| b.pointer("/remaining/remainingFraction"))
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|f| f.is_finite())
                .map(|f| (f * 100.0).clamp(0.0, 100.0));
            let low = raw_id.to_ascii_lowercase();
            let window_seconds = if low.contains("session") || low.contains("5h") { Some(5 * 3600) } else if low.contains("weekly") || low.contains("7d") { Some(7 * 86400) } else { None };
            windows.push(QuotaWindow {
                id: format!("agy-{gi}-{bi}-{raw_id}"), label, remaining_percent: rem,
                used_percent: rem.map(|r| (100.0 - r).clamp(0.0, 100.0)), window_seconds,
                resets_at: b.get("resetTime").or_else(|| b.get("reset_time")).or_else(|| b.get("resetAt")).and_then(Value::as_str).and_then(parse_rfc3339_utc),
                extra_note: None,
            });
        }
        windows[group_start..].sort_by_key(window_cadence_rank);
    }
    if windows.is_empty() { return Err("Antigravity 쿼터 버킷이 비어 있습니다".into()); }
    Ok(windows)
}

#[optimize(speed)]
fn parse_bucket_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    let buckets = value.get("buckets").and_then(Value::as_array).ok_or("buckets 없음")?;
    let windows: Vec<_> = buckets.iter().enumerate().map(|(i, b)| {
        let rem = b.get("remainingFraction").and_then(Value::as_f64).filter(|f| f.is_finite()).map(|f| (f * 100.0).clamp(0.0, 100.0));
        QuotaWindow {
            id: format!("agy-m-{i}"), label: b.get("modelId").and_then(Value::as_str).unwrap_or("Model").to_owned(),
            remaining_percent: rem, used_percent: rem.map(|r| 100.0 - r), window_seconds: None,
            resets_at: b.get("resetTime").and_then(Value::as_str).and_then(parse_rfc3339_utc), extra_note: None,
        }
    }).collect();
    if windows.is_empty() { return Err("빈 쿼터 응답".into()); }
    Ok(windows)
}

pub fn sanitize_id(input: &str) -> String {
    input.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect()
}

async fn resolve_ping_models(client: &Client, base: &str, token: &str, project_id: Option<&str>, is_3p: bool) -> Vec<String> {
    let key = (format!("{base}{}", project_id.unwrap_or("")), is_3p);
    if let Some(hit) = MODELS_CACHE.get(&key) { return hit; }
    let payload = project_id.map_or_else(|| json!({}), |p| json!({ "project": p }));
    let mut out = Vec::new();
    if let Ok(resp) = cloudcode_post(client, &format!("{base}fetchAvailableModels"), token, CLOUDCODE_UA, &payload, Some(Duration::from_secs(6))).await
        && resp.status().is_success() && let Ok(v) = resp.json::<Value>().await && let Some(models) = v.get("models").and_then(Value::as_object)
    {
        let (mut pref, mut sec) = (Vec::new(), Vec::new());
        let (fam, fast) = if is_3p { ("claude", "sonnet") } else { ("gemini", "flash") };
        for (id, meta) in models {
            if meta.get("isInternal").and_then(Value::as_bool) == Some(true) { continue; }
            let low = id.to_ascii_lowercase();
            if low.contains(fam) { if low.contains(fast) { pref.push(id.clone()); } else { sec.push(id.clone()); } }
        }
        pref.sort(); sec.sort();
        out.extend(pref); out.extend(sec);
    }
    if out.is_empty() {
        out = if is_3p { vec!["claude-sonnet-5-6".into(), "claude-opus-5-6".into(), "claude-sonnet-4-6".into()] }
              else { vec!["gemini-3-flash".into(), "gemini-2.5-flash".into(), "gemini-3-pro-low".into()] };
    } else { MODELS_CACHE.put(key, out.clone()); }
    out
}

// Generic bucket IDs carry the model family only in the group's display label.
pub(crate) fn start_pool(account: &AccountRecord, id: &str) -> Option<&'static str> {
    let mut matches = account.windows.iter().filter(|w| w.id == id);
    let w = matches.next()?;
    if id.trim().is_empty() || matches.next().is_some() || !is_primary_5h_window(w) { return None; }
    let pool = ag_pool(w)?;
    if pool == "Gemini" && (is_antigravity_3p(id) || is_antigravity_3p(&w.label)) { return None; }
    Some(pool)
}

pub async fn start_5h_window(client: &Client, account: &mut AccountRecord, window_id: Option<&str>) -> Result<String, String> {
    let is_3p = window_id.and_then(|id| start_pool(account, id)).ok_or("Unknown Antigravity 5h pool")? == "Claude";
    if account.source == AccountSource::LocalAuto && account.credentials.is_none() && let Some(kc) = discover_keychain().await {
        let same = match (account.email.as_deref(), kc.email.as_deref()) { (Some(a), Some(b)) => a.eq_ignore_ascii_case(b), _ => true };
        if same { account.credentials = kc.credentials; }
    }
    if needs_token_refresh(account) { let _ = refresh_google_token(client, account).await; }
    let mut token = account.credentials.as_ref().and_then(|c| nonempty(c.access_token.as_deref()))
        .ok_or("Antigravity OAuth 토큰이 없어 5h 자동 시동을 실행할 수 없습니다 (Google OAuth로 계정을 연결해 주세요)")?.to_owned();
    let mut project_id = account.credentials.as_ref().and_then(|c| nonempty(c.project_id.as_deref()).map(str::to_owned));
    let mut refreshed_on_401 = false;
    let mut last_err = "Antigravity 5h 시동 요청 실패".to_owned();

    for base in CLOUDCODE_BASES {
        if project_id.is_none() && let Some((_, Some(proj))) = load_code_assist(client, base, &token).await {
            project_id = Some(proj.clone());
            if let Some(c) = account.credentials.as_mut() { c.project_id = Some(proj); }
        }
        for model_id in resolve_ping_models(client, base, &token, project_id.as_deref(), is_3p).await.into_iter().take(3) {
            let mut body = json!({
                "model": model_id, "userAgent": "antigravity", "requestId": format!("nocap-ping-{}", uuid::Uuid::new_v4()),
                "request": { "contents": [{ "role": "user", "parts": [{ "text": "ok" }] }], "generationConfig": { "maxOutputTokens": 4 } }
            });
            if let Some(ref p) = project_id { body["project"] = json!(p); }
            let url = format!("{base}generateContent");
            let mut res = cloudcode_post(client, &url, &token, CLOUDCODE_UA, &body, Some(Duration::from_secs(15))).await;
            if let Ok(ref resp) = res && resp.status() == reqwest::StatusCode::UNAUTHORIZED && !refreshed_on_401 {
                refreshed_on_401 = true;
                if refresh_google_token(client, account).await.is_ok() && let Some(fresh) = account.credentials.as_ref().and_then(|c| c.access_token.clone()) {
                    token = fresh;
                    res = cloudcode_post(client, &url, &token, CLOUDCODE_UA, &body, Some(Duration::from_secs(15))).await;
                }
            }
            match res {
                Ok(resp) if resp.status().is_success() => return Ok(format!("Antigravity ({model_id})")),
                Ok(resp) => {
                    let st = resp.status();
                    let short: String = resp.text().await.unwrap_or_default().chars().take(120).collect();
                    last_err = format!("Antigravity {model_id} HTTP {st}: {short}");
                }
                Err(e) => last_err = super::format_network_error("Antigravity 5h 시동", &e),
            }
        }
    }
    Err(last_err)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GooglePlayBillingMatch { pub next_renewal_date: String, pub renewal_day: u8, pub auto_renew: bool, pub plan_title: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GooglePlayBillingParseOutcome {
    Matched(GooglePlayBillingMatch),
    EmailMismatch { expected_email: String, detected_email: String },
    NotFound,
}

fn extract_email_from_label(raw: &str) -> Option<String> {
    raw.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | ';'))
        .map(str::trim).find(|t| t.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && d.len() >= 3))
        .map(str::to_ascii_lowercase)
}

fn month_from_english_prefix(word: &str) -> Option<u32> {
    const M: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let p = word.get(..3)?;
    M.iter().position(|m| m.eq_ignore_ascii_case(p)).map(|i| i as u32 + 1)
}

#[optimize(speed)]
fn extract_calendar_date_iso(text: &str) -> Option<(String, u8)> {
    for (i, _) in text.match_indices("20") {
        if i > 0 && text.as_bytes()[i - 1].is_ascii_digit() { continue; }
        let Some(ys) = text.get(i..i + 4).filter(|s| s.bytes().all(|b| b.is_ascii_digit())) else { continue };
        let Ok(year) = ys.parse::<i32>() else { continue };
        let r1 = &text[i + 4..];
        let a1 = r1.trim_start_matches(['.', '-', '/', '년', ' ']);
        let ml = a1.bytes().take(2).take_while(u8::is_ascii_digit).count();
        if a1.len() == r1.len() || ml == 0 { continue; }
        let Ok(month) = a1[..ml].parse::<u32>() else { continue };
        let r2 = &a1[ml..];
        let a2 = r2.trim_start_matches(['.', '-', '/', '월', ' ']);
        let dl = a2.bytes().take(2).take_while(u8::is_ascii_digit).count();
        if a2.len() == r2.len() || dl == 0 || a2.as_bytes().get(dl).is_some_and(u8::is_ascii_digit) { continue; }
        if let Ok(day) = a2[..dl].parse::<u32>() && let Some(nd) = NaiveDate::from_ymd_opt(year, month, day) {
            return Some((nd.to_string(), day as u8));
        }
    }
    let tokens: Vec<_> = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '(' | ')' | '\t'))
        .map(|t| t.trim_matches('.')).filter(|t| !t.is_empty()).collect();
    for w in tokens.windows(3) {
        let Ok(year) = w[2].parse::<i32>() else { continue };
        if !(2024..=2100).contains(&year) { continue; }
        let md = month_from_english_prefix(w[0]).and_then(|m| Some((m, w[1].parse::<u32>().ok()?)))
            .or_else(|| Some((month_from_english_prefix(w[1])?, w[0].parse::<u32>().ok()?)));
        if let Some((m, d)) = md && let Some(nd) = NaiveDate::from_ymd_opt(year, m, d) { return Some((nd.to_string(), d as u8)); }
    }
    None
}

fn contains_any(text: &str, needles: &[&str]) -> bool { needles.iter().any(|n| text.contains(n)) }
fn score_google_ai_subscription_block(block: &str) -> u32 {
    let low = block.to_ascii_lowercase();
    if contains_any(&low, &["google ai ultra", "google ai pro", "ai ultra", "ai pro", "gemini advanced", "g1.ai."]) { 100 }
    else if contains_any(&low, &["google one", "subscriptions.red"]) { 50 } else { 0 }
}
fn infer_auto_renew_from_block(block: &str) -> bool {
    !contains_any(&block.to_ascii_lowercase(), &["will not renew", "won't renew", "auto-renew off", "canceled", "cancelled", "expires", "ends on", "취소됨", "갱신 취소", "해지 예정", "구독 해지", "만료"])
}
fn extract_plan_title(block: &str) -> Option<String> {
    let lines = || block.lines().map(str::trim).filter(|l| !l.is_empty());
    lines().find(|l| contains_any(&l.to_ascii_lowercase(), &["google ai ultra", "google ai pro", "gemini advanced"]))
        .or_else(|| lines().find(|l| l.eq_ignore_ascii_case("google one"))).map(str::to_owned)
}

#[optimize(size)]
pub fn parse_google_play_billing(
    expected_email: Option<&str>, detected_email_raw: Option<&str>, rows: &[String], body_text: Option<&str>,
) -> GooglePlayBillingParseOutcome {
    const PAY: &[&str] = &["next payment", "next billing", "renews", "expires", "ends on", "다음 결제", "결제 예정", "만료"];
    const BODY: &[&str] = &["next payment", "next billing", "renews", "expires", "다음 결제", "갱신", "만료"];
    const STOP: &[&str] = &["next payment", "next billing", "expires", "다음 결제", "만료"];
    if let Some(exp) = nonempty(expected_email) {
        let Some(det) = detected_email_raw.and_then(extract_email_from_label) else { return GooglePlayBillingParseOutcome::NotFound };
        if !exp.eq_ignore_ascii_case(&det) {
            return GooglePlayBillingParseOutcome::EmailMismatch { expected_email: exp.to_ascii_lowercase(), detected_email: det };
        }
    }
    let mut best: Option<(u32, GooglePlayBillingMatch)> = None;
    for row in rows {
        let score = score_google_ai_subscription_block(row);
        if score == 0 { continue; }
        let pay_line = row.lines().find(|l| contains_any(&l.to_ascii_lowercase(), PAY));
        if let Some((iso, day)) = pay_line.and_then(extract_calendar_date_iso).or_else(|| extract_calendar_date_iso(row))
            && best.as_ref().is_none_or(|(b, _)| score > *b)
        {
            best = Some((score, GooglePlayBillingMatch { next_renewal_date: iso, renewal_day: day, auto_renew: infer_auto_renew_from_block(pay_line.unwrap_or(row)), plan_title: extract_plan_title(row) }));
        }
    }
    if let Some((_, m)) = best { return GooglePlayBillingParseOutcome::Matched(m); }
    if let Some(body) = body_text {
        let lines: Vec<_> = body.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for (idx, &line) in lines.iter().enumerate() {
            if !contains_any(&line.to_ascii_lowercase(), BODY) { continue; }
            let mut prevs = vec![line];
            for &p in lines[idx.saturating_sub(3)..idx].iter().rev() {
                let pl = p.to_ascii_lowercase();
                if pl == "manage" || p == "관리" || contains_any(&pl, STOP) { break; }
                prevs.push(p);
            }
            prevs.reverse();
            let win = prevs.join("\n");
            if score_google_ai_subscription_block(&win) > 0 && let Some((iso, day)) = extract_calendar_date_iso(line) {
                return GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch { next_renewal_date: iso, renewal_day: day, auto_renew: infer_auto_renew_from_block(line), plan_title: extract_plan_title(&win) });
            }
        }
    }
    GooglePlayBillingParseOutcome::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_now() -> DateTime<Utc> { "2026-12-05T02:00:00Z".parse().unwrap() }
    fn fixture_account() -> AccountRecord {
        keychain_account(
            AccountCredentials { access_token: Some("test-access".into()), refresh_token: Some("test-refresh".into()), expires_at: Some(fixture_now().timestamp() + 1200), id_token: None, external_account_id: None, project_id: None },
            Some("  target@example.test  ".into()),
        )
    }

    #[test]
    fn reads_wrapped_and_raw_keychain_items() {
        let raw = br#"{"token":{"access_token":"test-access","refresh_token":"test-refresh","expiry":"2026-12-05T11:27:06+09:00"},"id_token_email":" Test+2@example.test ","writer_id":"fixture"}"#;
        let wrapped = format!("go-keyring-base64:{}\n", STANDARD.encode(raw));
        let exp: DateTime<Utc> = "2026-12-05T02:27:06Z".parse().unwrap();
        for bytes in [raw.as_slice(), wrapped.as_bytes()] {
            let decoded = decode_keychain_payload(bytes).unwrap();
            let mut expected = (decoded.0.clone(), decoded.1.clone());
            assert!(check_login(Some(&decoded), Some(&expected)).is_ok());
            expected.0.refresh_token = Some("rotated".into());
            assert!(check_login(Some(&decoded), Some(&expected)).is_err());
            let (c, e, v) = decoded;
            assert_eq!((c.access_token.as_deref(), c.refresh_token.as_deref(), c.expires_at, e.as_deref(), v), (Some("test-access"), Some("test-refresh"), Some(exp.timestamp()), Some("Test+2@example.test"), serde_json::from_slice::<Value>(raw).unwrap()));
            let r = keychain_account(c.clone(), e);
            assert_eq!((r.id.as_str(), r.label.as_str(), r.email.as_deref(), r.credentials), ("antigravity-local-test-2-example-test", "Test+2@example.test", Some("Test+2@example.test"), Some(c)));
        }
    }

    #[test]
    fn reads_legacy_credentials_and_handles_incomplete_items() {
        for bytes in [b"go-keyring-base64:@".as_slice(), b"not-json", b"[]", br#"{"token":{"refresh_token":"  "}}"#] { assert!(decode_keychain_payload(bytes).is_err()); }
        let (c, e, _) = decode_keychain_payload(br#"{"refresh_token":"test-refresh","expiry":"invalid","id_token_email":" "}"#).unwrap();
        assert_eq!((e.as_deref(), c.refresh_token.as_deref(), c.access_token.as_deref(), c.expires_at), (None, Some("test-refresh"), None, None));
        let r = keychain_account(c, e);
        assert_eq!((r.id.as_str(), r.label.as_str()), ("antigravity-keychain-fbfc47f7125f", "Antigravity 로컬 계정"));
    }

    #[test]
    fn missing_email_keychain_ids_are_deterministic_and_never_collide() {
        let creds = |at: Option<&str>, rt: Option<&str>| AccountCredentials { access_token: at.map(Into::into), refresh_token: rt.map(Into::into), id_token: None, external_account_id: None, expires_at: None, project_id: None };
        let id = |c| keychain_account(c, Some(" ".into())).id;
        let (a, b) = (id(creds(Some("x"), Some("refresh-a"))), id(creds(Some("y"), Some("refresh-b"))));
        assert!(a.starts_with("antigravity-keychain-") && a.len() == "antigravity-keychain-".len() + 12 && a != b);
        assert_eq!(a, id(creds(Some("rotated-access"), Some(" refresh-a "))), "refresh token anchors the id across access rotations");
        assert_ne!(id(creds(Some("access-only-1"), None)), id(creds(Some("access-only-2"), Some("  "))));
        assert_eq!(id(creds(None, None)), "antigravity-keychain-default");
    }

    #[test]
    fn switches_tokens_and_preserves_keychain_metadata() {
        let existing = json!({"token":{"access_token":"previous-access","obsolete":42},"id_token_email":"previous@example.test","writer_id":"previous-writer","auth_method":"fixture-method","extension":{"nested":[true,7,null]}});
        let acc = fixture_account();
        let wrapped = build_keychain_payload(Some(&existing), &acc, fixture_now()).unwrap();
        let (c, e, v) = decode_keychain_payload(wrapped.as_bytes()).unwrap();
        let writer = v["writer_id"].as_str().unwrap();
        assert_ne!(writer, "previous-writer");
        assert_ne!(keychain_json(build_keychain_payload(Some(&v), &acc, fixture_now()).unwrap().as_bytes()).unwrap()["writer_id"], writer);
        let expiry = (fixture_now() + chrono::Duration::seconds(1200)).with_timezone(&chrono::Local).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let exp = format!(r#"{{"token":{{"access_token":"test-access","token_type":"Bearer","refresh_token":"test-refresh","expiry":"{expiry}","expires_in":1200}},"auth_method":"fixture-method","id_token_email":"target@example.test","writer_id":"{writer}","extension":{{"nested":[true,7,null]}}}}"#);
        assert_eq!((wrapped, Some(c), e.as_deref()), (format!("go-keyring-base64:{}", STANDARD.encode(exp)), acc.credentials, Some("target@example.test")));
    }

    #[test]
    fn creates_missing_metadata_and_migrates_flat_items() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mut acc = fixture_account();
        let c = acc.credentials.as_mut().unwrap();
        (c.access_token, c.expires_at) = (None, None);
        let existing = json!({"writer_id":" ","auth_method":false,"access_token":"previous","id_token":"old-id"});
        let mut writers = Vec::new();
        for prev in [None, Some(&existing)] {
            let (c, _, v) = decode_keychain_payload(build_keychain_payload(prev, &acc, fixture_now()).unwrap().as_bytes()).unwrap();
            assert_eq!((c.expires_at, &v["token"]["expires_in"], &v["token"]["access_token"], &v["token"]["refresh_token"], &v["auth_method"]), (Some(fixture_now().timestamp() - 60), &json!(0), &json!(""), &json!("test-refresh"), &json!("consumer")));
            assert!(v.get("access_token").is_none() && v.get("id_token").is_none());
            let w = URL_SAFE_NO_PAD.decode(v["writer_id"].as_str().unwrap()).unwrap();
            assert_eq!(w.len(), 32);
            writers.push(w);
        }
        assert_ne!(writers[0], writers[1]);
    }

    #[test]
    fn unknown_access_token_age_expires_immediately_if_refreshable() {
        let mut acc = fixture_account();
        acc.credentials.as_mut().unwrap().expires_at = None;
        for (rt, off, ei) in [(Some("test-refresh"), -60, 0), (Some("  "), 3500, 3599), (None, 3500, 3599)] {
            acc.credentials.as_mut().unwrap().refresh_token = rt.map(str::to_owned);
            let (c, _, v) = decode_keychain_payload(build_keychain_payload(None, &acc, fixture_now()).unwrap().as_bytes()).unwrap();
            assert_eq!((c.expires_at, &v["token"]["expires_in"]), (Some(fixture_now().timestamp() + off), &json!(ei)));
        }
    }

    #[test]
    fn clamps_remaining_seconds_and_rejects_invalid_targets() {
        let mut acc = fixture_account();
        acc.credentials.as_mut().unwrap().refresh_token = None;
        for (off, exp) in [(-100, 0), (3601, 3600)] {
            acc.credentials.as_mut().unwrap().expires_at = Some(fixture_now().timestamp() + off);
            let (c, _, v) = decode_keychain_payload(build_keychain_payload(None, &acc, fixture_now()).unwrap().as_bytes()).unwrap();
            assert_eq!((c.expires_at, &v["token"]["expires_in"], &v["token"]["refresh_token"]), (Some(fixture_now().timestamp() + off), &json!(exp), &json!("")));
        }
        acc.credentials.as_mut().unwrap().expires_at = Some(i64::MAX);
        assert!(build_keychain_payload(None, &acc, fixture_now()).is_err());
        acc.credentials.as_mut().unwrap().expires_at = None;
        for e in [None, Some(" \t".into())] { acc.email = e; assert!(build_keychain_payload(None, &acc, fixture_now()).is_err()); }
        acc.email = Some("target@example.test".into());
        acc.credentials.as_mut().unwrap().access_token = Some(" ".into());
        assert!(build_keychain_payload(None, &acc, fixture_now()).is_err());
        acc.credentials = None;
        assert!(build_keychain_payload(None, &acc, fixture_now()).is_err());
    }

    #[test]
    fn large_keychain_payloads_round_trip_without_truncation() {
        let existing = json!({"extension": {"mcp": "m".repeat(40 * 1024)}});
        let payload = build_keychain_payload(Some(&existing), &fixture_account(), fixture_now()).unwrap();
        let (c, e, v) = decode_keychain_payload(payload.as_bytes()).unwrap();
        assert!(payload.len() > 32 * 1024 && v["extension"]["mcp"].as_str().map(str::len) == Some(40 * 1024));
        assert_eq!((c.refresh_token.as_deref(), e.as_deref()), (Some("test-refresh"), Some("target@example.test")));
    }

    #[test]
    fn checked_read_preserves_cached_email_until_item_absence_is_confirmed() {
        let _guard = KEYCHAIN_IO.blocking_lock();
        let (_, email) = apply_keychain_read(Ok(Some(br#"{"refresh_token":"test-refresh","id_token_email":" active@example.test "}"#.to_vec()))).unwrap().unwrap();
        assert_eq!((email.as_deref(), cached_active_local_email().as_deref()), (Some("active@example.test"), Some("active@example.test")));
        let err = "Antigravity Keychain 읽기 실패 (시간 초과)";
        assert_eq!(apply_keychain_read(Err(err.into())).unwrap_err(), err);
        assert!(cached_active_local_email() == email && apply_keychain_read(Ok(Some(b"not-json".to_vec()))).is_err() && cached_active_local_email() == email);
        assert!(apply_keychain_read(Ok(Some(br#"{"refresh_token":"test-refresh"}"#.to_vec()))).unwrap().unwrap().1.is_none() && cached_active_local_email() == email);
        assert!(apply_keychain_read(Ok(None)).unwrap().is_none() && cached_active_local_email().is_none());
    }

    #[test]
    fn tracks_local_email_and_only_commits_successful_switches() {
        let _guard = KEYCHAIN_IO.blocking_lock();
        set_cached_active_local_email(Some("  \n".into()));
        assert_eq!(cached_active_local_email(), None);
        cache_rpc_email_if_missing(Some("  rpc@example.test "));
        assert_eq!(cached_active_local_email().as_deref(), Some("rpc@example.test"));
        set_cached_active_local_email(Some(" keychain@example.test\t".into()));
        cache_rpc_email_if_missing(Some("previous@example.test"));
        assert_eq!(cached_active_local_email().as_deref(), Some("keychain@example.test"));
        let acc = fixture_account();
        assert_eq!((finish_keychain_write(Err("OSStatus -25293 test-access".into()), &acc).unwrap_err(), cached_active_local_email().as_deref()), ("Antigravity Keychain 쓰기 실패".into(), Some("keychain@example.test")));
        let timeout = "Antigravity Keychain 쓰기 실패 (시간 초과)";
        assert_eq!((finish_keychain_write(Err(timeout.into()), &acc).unwrap_err().as_str(), cached_active_local_email().as_deref()), (timeout, Some("keychain@example.test")));
        assert_eq!((finish_keychain_write(Ok(()), &acc).unwrap().as_deref(), cached_active_local_email().as_deref()), (Some("reopen_antigravity"), Some("target@example.test")));
        set_cached_active_local_email(None);
        assert_eq!(cached_active_local_email(), None);
    }

    #[test]
    fn parses_play_store_english_and_korean_ai_ultra_rows() {
        let exp = GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch { next_renewal_date: "2026-12-30".into(), renewal_day: 30, auto_renew: true, plan_title: Some("Google AI Ultra (30 TB)".into()) });
        let en = vec!["YouTube Premium\nNext payment: ₩14,900 on Dec 12, 2026\nManage".into(), "Google One\nGoogle AI Ultra (30 TB)\n\t\nNext payment: ₩300,000 on Dec 30, 2026\n\t\nManage".into()];
        assert_eq!(parse_google_play_billing(Some("owner@mail.example.com"), Some("Google Account: 예시 (owner@mail.example.com)"), &en, None), exp);
        let ko = vec!["Google One\nGoogle AI Ultra (30 TB)\n다음 결제: 2026. 12. 30.에 ₩300,000 결제 예정\n청구 예정 요금\n시작일: 2026. 12. 30.\n₩300,000/개월\n정기 결제 취소\n닫기".into()];
        assert_eq!(parse_google_play_billing(Some("owner@mail.example.com"), Some("Google 계정: 예시(owner@mail.example.com)"), &ko, None), exp);
    }

    #[test]
    fn detects_canceled_subscription_and_email_mismatch() {
        let canceled = vec!["Google One\nGoogle AI Pro (2 TB)\nCanceled\nExpires: Jan 5, 2027\nResubscribe".into()];
        assert_eq!(parse_google_play_billing(None, None, &canceled, None), GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch { next_renewal_date: "2027-01-05".into(), renewal_day: 5, auto_renew: false, plan_title: Some("Google AI Pro (2 TB)".into()) }));
        assert_eq!(parse_google_play_billing(Some("owner@mail.example.com"), Some("Google Account: Personal (other@example.com)"), &canceled, None), GooglePlayBillingParseOutcome::EmailMismatch { expected_email: "owner@mail.example.com".into(), detected_email: "other@example.com".into() });
        assert_eq!(parse_google_play_billing(Some("owner@mail.example.com"), None, &canceled, None), GooglePlayBillingParseOutcome::NotFound);
        let body = "YouTube Premium\nNext payment: Dec 12, 2026\nManage\nGoogle One\nGoogle AI Ultra (30 TB)\nNext payment: Dec 30, 2026\nManage";
        assert_eq!(parse_google_play_billing(None, None, &[], Some(body)), GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch { next_renewal_date: "2026-12-30".into(), renewal_day: 30, auto_renew: true, plan_title: Some("Google AI Ultra (30 TB)".into()) }));
        assert!(!infer_auto_renew_from_block("자동 갱신 취소됨 · 2027년 1월 5일 만료") && !infer_auto_renew_from_block("Will not renew · Ends on Jan 5, 2027") && infer_auto_renew_from_block("다음 결제: 2027년 1월 5일 · 자동 갱신"));
    }

    #[test]
    fn parse_summary_windows_orders_5h_before_7d_within_each_group_preserving_stable_ids() {
        let payload = json!({
            "groups": [
                {
                    "displayName": "Gemini",
                    "buckets": [
                        { "bucketId": "gemini-weekly", "remainingFraction": 0.77, "resetTime": "2026-12-27T09:00:00Z" },
                        { "bucketId": "gemini-session", "remainingFraction": 1.0 }
                    ]
                },
                {
                    "displayName": "Claude (3P)",
                    "buckets": [
                        { "bucketId": "3p-weekly", "remainingFraction": 0.65, "resetTime": "2026-12-28T09:00:00Z" },
                        { "bucketId": "3p-5h", "remainingFraction": 0.90, "resetTime": "2026-12-25T10:00:00Z" }
                    ]
                }
            ]
        });
        let windows = parse_summary_windows(&payload).unwrap();
        assert_eq!(
            windows.iter().map(|w| (w.id.as_str(), w.label.as_str(), w.window_seconds)).collect::<Vec<_>>(),
            vec![
                ("agy-0-1-gemini-session", "Gemini Session (5h)", Some(18_000)),
                ("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", Some(604_800)),
                ("agy-1-1-3p-5h", "Claude (3P) Session (5h)", Some(18_000)),
                ("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", Some(604_800)),
            ],
        );
    }

    #[test]
    fn parse_summary_windows_ignores_non_finite_remaining_fractions() {
        let payload = json!({
            "groups": [{
                "displayName": "Gemini",
                "buckets": [
                    { "bucketId": "gemini-weekly", "remainingFraction": "NaN" },
                    { "bucketId": "gemini-session", "remainingFraction": "Infinity" }
                ]
            }]
        });
        let windows = parse_summary_windows(&payload).unwrap();
        assert_eq!(windows.len(), 2);
        for w in windows {
            assert_eq!((w.remaining_percent, w.used_percent), (None, None), "{}", w.id);
        }
    }
}
