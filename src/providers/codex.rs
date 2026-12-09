use crate::models::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Datelike, DateTime, Local, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;

pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const RESET_CREDITS_CONSUME_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
const PROFILE_URL: &str = "https://chatgpt.com/backend-api/wham/profiles/me";
const SUBSCRIPTIONS_URL: &str = "https://chatgpt.com/backend-api/subscriptions";

/// Returns the `tokens.account_id` currently active in `~/.codex/auth.json` (read-only, no secrets returned).
pub fn read_active_local_account_id() -> Option<String> {
    let home = dirs::home_dir()?;
    let raw = std::fs::read_to_string(home.join(".codex").join("auth.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tokens = v.get("tokens")?;
    tokens
        .get("account_id")
        .and_then(Value::as_str)
        .or_else(|| {
            let id_tok = tokens.get("id_token")?.as_str()?;
            let claims = decode_jwt_claims(id_tok)?;
            claims
                .get("https://api.openai.com/auth")?
                .get("chatgpt_account_id")?
                .as_str()
                .map(|_| "")
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let id_tok = tokens.get("id_token")?.as_str()?;
            let claims = decode_jwt_claims(id_tok)?;
            claims
                .get("https://api.openai.com/auth")?
                .get("chatgpt_account_id")?
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

/// Reads full credentials from `~/.codex/auth.json` so we can safely preserve the previous active account
/// inside `nocap`'s vault before switching `~/.codex/auth.json` to another Codex account.
pub fn read_local_auth_credentials() -> Option<AccountCredentials> {
    let home = dirs::home_dir()?;
    let raw = std::fs::read_to_string(home.join(".codex").join("auth.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tokens = v.get("tokens")?;
    let access_token = tokens.get("access_token")?.as_str()?.trim().to_owned();
    if access_token.is_empty() {
        return None;
    }
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let id_token = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let account_id = read_active_local_account_id();

    Some(AccountCredentials {
        access_token: Some(access_token),
        refresh_token,
        id_token,
        external_account_id: account_id,
        expires_at: None,
        project_id: None,
    })
}

/// Atomically switches `~/.codex/auth.json` to the specified Codex account (backing up the prior file
/// to `~/.codex/auth.json.nocap.bak` with 0600 permissions and preserving all Codex session history).
pub fn activate_local_account(account: &AccountRecord) -> Result<(), String> {
    let creds = account
        .credentials
        .as_ref()
        .ok_or_else(|| "Codex 계정에 저장된 인증 정보가 없습니다".to_owned())?;
    let access_token = creds
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Access token이 없어 전환할 수 없습니다".to_owned())?;
    let account_id = creds
        .external_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "ChatGPT Account ID가 없어 전환할 수 없습니다".to_owned())?;

    let home = dirs::home_dir().ok_or_else(|| "홈 디렉터리를 찾을 수 없습니다".to_owned())?;
    let codex_dir = home.join(".codex");
    std::fs::create_dir_all(&codex_dir).map_err(|e| format!("~/.codex 생성 실패: {e}"))?;
    let auth_path = codex_dir.join("auth.json");
    let bak_path = codex_dir.join("auth.json.nocap.bak");
    let tmp_path = codex_dir.join(format!(
        "auth.json.nocap.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));

    // Preserve backup of current auth.json directly with mode 0600 (zero 0644 TOCTOU window)
    if let Ok(existing_bytes) = std::fs::read(&auth_path) {
        let bak_tmp = codex_dir.join(format!("auth.json.bak.{}.tmp", uuid::Uuid::new_v4().simple()));
        if write_bytes_0600(&bak_tmp, &existing_bytes).is_ok() {
            let _ = std::fs::rename(&bak_tmp, &bak_path);
        }
    }

    let payload = serde_json::json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": Value::Null,
        "tokens": {
            "id_token": creds.id_token.clone().unwrap_or_default(),
            "access_token": access_token,
            "refresh_token": creds.refresh_token.clone().unwrap_or_default(),
            "account_id": account_id,
        },
        "last_refresh": Utc::now().to_rfc3339(),
    });
    let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    write_bytes_0600(&tmp_path, json.as_bytes())
        .map_err(|e| format!("auth.json 임시 파일 쓰기 실패: {e}"))?;
    std::fs::rename(&tmp_path, &auth_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("auth.json 교체 실패: {e}")
    })?;
    Ok(())
}

fn write_bytes_0600(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Finds a runnable `codex` CLI binary even when invoked from a GUI macOS `.app` bundle
/// with a minimal `PATH`. Prefers the native daemon release binary (zero Node/Bun overhead).
fn find_codex_binary() -> Option<std::path::PathBuf> {
    if let Some(home) = dirs::home_dir() {
        // 1. Native managed-daemon release binary (fastest, zero wrapper/PATH issues)
        let releases_dir = home.join(".codex/packages/app-server-daemon/releases");
        if let Ok(entries) = std::fs::read_dir(&releases_dir) {
            let mut candidates: Vec<std::path::PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("bin/codex"))
                .filter(|p| p.is_file())
                .collect();
            candidates.sort();
            if let Some(newest) = candidates.pop() {
                return Some(newest);
            }
        }

        // 2. Standard user-installed CLI paths
        for rel in [".bun/bin/codex", ".local/bin/codex", ".cargo/bin/codex"] {
            let p = home.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // 3. System / Homebrew / bundled desktop paths
    for abs in [
        "/opt/homebrew/bin/codex",
        "/usr/local/bin/codex",
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
    ] {
        let p = std::path::PathBuf::from(abs);
        if p.is_file() {
            return Some(p);
        }
    }

    None
}

/// Restarts Codex CLI's local background `app-server` managed daemon if one is running.
///
/// Modern Codex CLI (0.172+) connects to a persistent `codex app-server --managed-daemon`
/// that explicitly skips hot-reloading `~/.codex/auth.json` when `account_id` changes
/// ("Skipping auth reload due to account id mismatch"). Restarting the daemon forces it
/// to pick up the newly switched account immediately for new CLI sessions.
pub async fn restart_local_daemon() -> Result<bool, String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(false);
    };
    let pid_file = home.join(".codex/app-server-daemon/daemon.pid");
    let sock_file = home.join(".codex/app-server-control/app-server-control.sock");
    if !pid_file.exists() && !sock_file.exists() {
        return Ok(false);
    }

    let bin = find_codex_binary()
        .ok_or_else(|| "codex CLI 바이너리를 찾을 수 없어 백그라운드 서버를 자동 재시작하지 못했습니다".to_owned())?;

    let enriched_path = format!(
        "{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:{}/.local/bin:/usr/bin:/bin",
        home.display(),
        home.display()
    );

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["app-server", "daemon", "restart"])
        .env("PATH", enriched_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(std::time::Duration::from_secs(12), cmd.output())
        .await
        .map_err(|_| "Codex 백그라운드 서버 재시작 시간 초과 (12s)".to_owned())?
        .map_err(|e| format!("Codex 백그라운드 서버 재시작 실행 실패: {e}"))?;

    if output.status.success() {
        Ok(true)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.lines().last().unwrap_or("unknown error").trim();
        Err(format!("Codex daemon restart 실패: {msg}"))
    }
}

/// Extracts JWT `exp` claim (Unix timestamp seconds) if present.
fn jwt_exp(jwt: &str) -> Option<i64> {
    decode_jwt_claims(jwt)?.get("exp")?.as_i64()
}

/// Redeems a single available Codex Banked Reset credit via OpenAI's official consume endpoint.
pub async fn consume_reset_credit(
    client: &Client,
    account: &mut AccountRecord,
    credit_id: &str,
) -> Result<String, String> {
    let mut is_active_in_local_file = false;
    if let Some(live) = read_local_auth_credentials() {
        if live.external_account_id.is_some()
            && live.external_account_id.as_deref()
                == account
                    .credentials
                    .as_ref()
                    .and_then(|c| c.external_account_id.as_deref())
        {
            is_active_in_local_file = true;
            let mut merged = account.credentials.clone().unwrap_or_else(|| live.clone());
            if live.access_token.is_some() {
                merged.access_token = live.access_token;
            }
            if live.refresh_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.refresh_token = live.refresh_token;
            }
            if live.id_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.id_token = live.id_token;
            }
            account.credentials = Some(merged);
        }
    }

    let can_self_refresh = (account.source == AccountSource::OAuth || !is_active_in_local_file)
        && account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref())
            .is_some_and(|s| !s.is_empty());

    if can_self_refresh {
        let exp = account.credentials.as_ref().and_then(|c| {
            c.expires_at
                .or_else(|| c.access_token.as_deref().and_then(jwt_exp))
        });
        if exp.is_some_and(|e| e <= Utc::now().timestamp() + 120) {
            refresh_oauth_token(client, account).await?;
        }
    }

    let extract_creds = |acc: &AccountRecord| -> Result<(String, String), String> {
        let creds = acc
            .credentials
            .as_ref()
            .ok_or_else(|| "Codex 인증 정보가 없습니다".to_owned())?;
        let at = creds
            .access_token
            .clone()
            .ok_or_else(|| "Access token 없음".to_owned())?;
        let aid = creds
            .external_account_id
            .clone()
            .ok_or_else(|| "ChatGPT Account ID 없음".to_owned())?;
        Ok((at, aid))
    };

    let (access_token, account_id) = extract_creds(account)?;

    let redeem_request_id = uuid::Uuid::new_v4().to_string();
    let body = serde_json::json!({
        "redeem_request_id": redeem_request_id,
        "credit_id": credit_id,
    });

    let send_consume = async |token: &str, aid: &str| {
        client
            .post(RESET_CREDITS_CONSUME_URL)
            .header("Authorization", format!("Bearer {token}"))
            .header("ChatGPT-Account-Id", aid)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Originator", "Codex Desktop")
            .header("OpenAI-Beta", "codex-1")
            .json(&body)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| super::format_network_error("Codex 리셋권 적용", &e))
    };

    let mut resp = send_consume(&access_token, &account_id).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && can_self_refresh {
        refresh_oauth_token(client, account).await?;
        let (t2, a2) = extract_creds(account)?;
        resp = send_consume(&t2, &a2).await?;
    }

    if !resp.status().is_success() {
        return Err(format!("Codex 리셋권 적용 거부 (HTTP {})", resp.status()));
    }
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("Codex 응답 파싱 실패: {e}"))?;
    let code = val
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    match code {
        "reset" | "already_redeemed" => Ok(code.to_owned()),
        "nothing_to_reset" => Err("현재 사용량이 0%이거나 초기화할 한도가 없습니다 (nothing_to_reset)".into()),
        "no_credit" => Err("해당 리셋권이 이미 만료되었거나 소진되었습니다 (no_credit)".into()),
        other => Err(format!("예상치 못한 리셋권 응답: {other}")),
    }
}

pub fn discover_local() -> Option<AccountRecord> {
    let home = dirs::home_dir()?;
    let path = home.join(".codex").join("auth.json");
    let raw = std::fs::read_to_string(&path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let tokens = v.get("tokens")?;
    let access_token = tokens.get("access_token")?.as_str()?.trim().to_owned();
    if access_token.is_empty() {
        return None;
    }

    let claims = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(decode_jwt_claims);

    let account_id = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .or_else(|| {
            claims
                .as_ref()?
                .get("https://api.openai.com/auth")?
                .get("chatgpt_account_id")?
                .as_str()
        })?
        .trim()
        .to_owned();

    let email = claims
        .as_ref()
        .and_then(|c| c.get("email"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let label = email
        .clone()
        .unwrap_or_else(|| "Codex 로컬 계정".to_owned());

    Some(AccountRecord {
        id: format!("codex-local-{account_id}"),
        provider: ProviderKind::Codex,
        source: AccountSource::LocalAuto,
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
            access_token: Some(access_token),
            refresh_token: None, // Never take ownership of native refresh token
            id_token: None,
            external_account_id: Some(account_id),
            expires_at: None,
            project_id: None,
        }),
        claimed_perks: vec![],
    })
}

pub fn decode_jwt_claims(jwt: &str) -> Option<Value> {
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub async fn sync(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    // If ~/.codex/auth.json currently belongs to this account (whether LocalAuto OR an OAuth account
    // switched into ~/.codex/auth.json), pull any fresh rotated tokens written by Codex CLI.
    let mut is_active_in_local_file = false;
    if let Some(live) = read_local_auth_credentials() {
        if live.external_account_id.is_some()
            && live.external_account_id.as_deref()
                == account
                    .credentials
                    .as_ref()
                    .and_then(|c| c.external_account_id.as_deref())
        {
            is_active_in_local_file = true;
            let mut merged = account.credentials.clone().unwrap_or_else(|| live.clone());
            if live.access_token.is_some() {
                merged.access_token = live.access_token;
            }
            if live.refresh_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.refresh_token = live.refresh_token;
            }
            if live.id_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.id_token = live.id_token;
            }
            account.credentials = Some(merged);
        }
    }

    // Refresh token if expiring within 2 minutes (for OAuth accounts OR inactive LocalAuto accounts
    // that have a preserved refresh_token after the user switched ~/.codex/auth.json away).
    let can_self_refresh = (account.source == AccountSource::OAuth || !is_active_in_local_file)
        && account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref())
            .is_some_and(|s| !s.is_empty());

    if can_self_refresh {
        let exp = account.credentials.as_ref().and_then(|c| {
            c.expires_at
                .or_else(|| c.access_token.as_deref().and_then(jwt_exp))
        });
        if exp.is_some_and(|e| e <= Utc::now().timestamp() + 120) {
            let _ = refresh_oauth_token(client, account).await;
        }
    }

    let (access_token, account_id) = {
        let creds = account
            .credentials
            .as_ref()
            .ok_or_else(|| "Codex 인증 정보가 없습니다".to_owned())?;
        let at = creds
            .access_token
            .clone()
            .ok_or_else(|| "Access token 없음".to_owned())?;
        let aid = creds
            .external_account_id
            .clone()
            .ok_or_else(|| "ChatGPT Account ID 없음".to_owned())?;
        (at, aid)
    };

    let (usage_res, mut credits_res, mut profile_res, mut sub_res) = tokio::join!(
        fetch_usage(client, &access_token, &account_id),
        fetch_reset_credits(client, &access_token, &account_id),
        fetch_profile_stats(client, &access_token, &account_id),
        fetch_subscription(client, &access_token, &account_id),
    );

    let usage_val = match usage_res {
        Ok(v) => v,
        Err(e) if e.contains("401") && can_self_refresh => {
            refresh_oauth_token(client, account).await?;
            let (at, aid) = {
                let creds = account.credentials.as_ref().unwrap();
                (
                    creds.access_token.clone().unwrap(),
                    creds.external_account_id.clone().unwrap(),
                )
            };
            let (u2, c2, p2, s2) = tokio::join!(
                fetch_usage(client, &at, &aid),
                fetch_reset_credits(client, &at, &aid),
                fetch_profile_stats(client, &at, &aid),
                fetch_subscription(client, &at, &aid),
            );
            credits_res = c2;
            profile_res = p2;
            sub_res = s2;
            u2?
        }
        Err(e) => return Err(e),
    };

    parse_usage(&usage_val, account)?;

    if let Ok(credits_val) = credits_res {
        account.api_banked_resets = parse_reset_credits(&credits_val);
    }

    if let Ok(profile_val) = profile_res {
        account.profile_stats = parse_profile_stats(&profile_val, account);
    }

    apply_subscription_billing(sub_res.ok().as_ref(), account);

    Ok(())
}

#[derive(Deserialize)]
struct RefreshResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: i64,
}

async fn refresh_oauth_token(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    let refresh_token = account
        .credentials
        .as_ref()
        .and_then(|c| c.refresh_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Refresh token이 없어 재로그인이 필요합니다".to_owned())?;

    let resp = client
        .post(CODEX_TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CODEX_CLIENT_ID),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .await
        .map_err(|e| super::format_network_error("Codex 토큰 갱신", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Codex 토큰 갱신 거부 (HTTP {})", resp.status()));
    }

    let body: RefreshResponse = resp
        .json()
        .await
        .map_err(|e| format!("토큰 응답 파싱 오류: {e}"))?;

    if let Some(creds) = account.credentials.as_mut() {
        creds.access_token = Some(body.access_token);
        if let Some(rt) = body.refresh_token {
            creds.refresh_token = Some(rt);
        }
        if let Some(idt) = body.id_token {
            creds.id_token = Some(idt);
        }
        creds.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    }
    Ok(())
}

async fn fetch_usage(client: &Client, token: &str, account_id: &str) -> Result<Value, String> {
    let resp = client
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", account_id)
        .header("Accept", "application/json")
        .header("Originator", "Codex Desktop")
        .send()
        .await
        .map_err(|e| super::format_network_error("Codex", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Codex API HTTP {}", resp.status()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("Codex 응답 파싱 실패: {e}"))
}

async fn fetch_reset_credits(
    client: &Client,
    token: &str,
    account_id: &str,
) -> Result<Value, String> {
    let resp = client
        .get(RESET_CREDITS_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", account_id)
        .header("Accept", "application/json")
        .header("Originator", "Codex Desktop")
        .header("OpenAI-Beta", "codex-1")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

async fn fetch_subscription(
    client: &Client,
    token: &str,
    account_id: &str,
) -> Result<Value, String> {
    let url = format!("{SUBSCRIPTIONS_URL}?account_id={account_id}");
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", account_id)
        .header("Accept", "application/json")
        .header("Originator", "Codex Desktop")
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

/// Auto-populates Codex billing renewal date & auto-renew flag from OpenAI's `/backend-api/subscriptions`
/// (with JWT `chatgpt_subscription_active_until` fallback). Never overwrites user manual edits.
fn apply_subscription_billing(sub_val: Option<&Value>, account: &mut AccountRecord) {
    if account.billing.renewal_source.as_deref() == Some("manual") {
        return;
    }

    if let Some(sub) = sub_val {
        let cancels_at = sub
            .pointer("/entitlement/cancels_at")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let will_renew = sub
            .get("will_renew")
            .and_then(Value::as_bool)
            .or_else(|| sub.pointer("/last_active_subscription/will_renew").and_then(Value::as_bool))
            .unwrap_or(!cancels_at);
        let auto_renew = will_renew && !cancels_at;

        let renews_str = if !auto_renew {
            sub.pointer("/entitlement/cancels_at")
                .and_then(Value::as_str)
                .or_else(|| sub.pointer("/entitlement/expires_at").and_then(Value::as_str))
                .or_else(|| sub.get("active_until").and_then(Value::as_str))
                .or_else(|| sub.pointer("/entitlement/renews_at").and_then(Value::as_str))
        } else {
            sub.pointer("/entitlement/renews_at")
                .and_then(Value::as_str)
                .or_else(|| sub.get("active_until").and_then(Value::as_str))
                .or_else(|| sub.pointer("/entitlement/cancels_at").and_then(Value::as_str))
                .or_else(|| sub.pointer("/entitlement/expires_at").and_then(Value::as_str))
        };

        if let Some(dt) = renews_str
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
        {
            account.billing.next_renewal_date = Some(dt.format("%Y-%m-%d").to_string());
            account.billing.renewal_day = Some(dt.day() as u8);
            account.billing.auto_renew = auto_renew;
            account.billing.renewal_source = Some("api".into());
            if account.billing.currency.is_none() {
                if let Some(cur) = sub
                    .pointer("/entitlement/billing_currency")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    account.billing.currency = Some(cur.to_owned());
                }
            }
            return;
        }
        // Even if date is omitted, preserve explicit non-renewing status from API.
        if !auto_renew {
            account.billing.auto_renew = false;
            account.billing.renewal_source = Some("api".into());
            return;
        }
    }

    // Fallback: OpenAI OAuth id_token JWT `https://api.openai.com/auth` claims.
    // Never overwrite a previously confirmed API billing state (e.g. auto_renew = false)
    // when `/backend-api/subscriptions` transiently fails!
    if account.billing.renewal_source.as_deref() == Some("api") {
        return;
    }
    let id_tok = account
        .credentials
        .as_ref()
        .and_then(|c| c.id_token.as_deref());
    if let Some(claims) = id_tok.and_then(decode_jwt_claims) {
        let until_str = claims
            .pointer("/https:~1~1api.openai.com~1auth/chatgpt_subscription_active_until")
            .and_then(Value::as_str);
        if let Some(dt) = until_str
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Local))
        {
            account.billing.renewal_day = Some(dt.day() as u8);
            if dt.date_naive() >= Local::now().date_naive() {
                account.billing.next_renewal_date = Some(dt.format("%Y-%m-%d").to_string());
            } else {
                account.billing.next_renewal_date = None;
            }
            account.billing.auto_renew = true;
            account.billing.renewal_source = Some("api".into());
        }
    }
}

fn parse_window(w: &Value, id: String, label: String) -> Option<QuotaWindow> {
    if w.is_null() || !w.is_object() {
        return None;
    }
    let used = w.get("used_percent").and_then(Value::as_f64);
    let remaining = used.map(|u| (100.0 - u).clamp(0.0, 100.0));
    let window_seconds = w.get("limit_window_seconds").and_then(Value::as_u64);
    let resets_at = w
        .get("reset_at")
        .and_then(Value::as_i64)
        .and_then(|ts| DateTime::from_timestamp(ts, 0));

    Some(QuotaWindow {
        id,
        label,
        remaining_percent: remaining,
        used_percent: used.map(|u| u.clamp(0.0, 100.0)),
        window_seconds,
        resets_at,
        extra_note: None,
    })
}

fn parse_usage(value: &Value, account: &mut AccountRecord) -> Result<(), String> {
    if let Some(plan) = value.get("plan_type").and_then(Value::as_str) {
        account.plan = Some(plan.to_owned());
    }

    let mut windows = Vec::new();
    if let Some(rate) = value.get("rate_limit") {
        if let Some(p) = rate.get("primary_window") {
            let secs = p.get("limit_window_seconds").and_then(Value::as_u64);
            let label = if secs == Some(604800) {
                "Weekly"
            } else {
                "Session (5h)"
            };
            if let Some(w) = parse_window(p, "codex-primary".into(), label.into()) {
                windows.push(w);
            }
        }
        if let Some(s) = rate.get("secondary_window") {
            let secs = s.get("limit_window_seconds").and_then(Value::as_u64);
            let label = if secs == Some(18000) {
                "Session (5h)"
            } else {
                "Weekly (7d)"
            };
            if let Some(w) = parse_window(s, "codex-secondary".into(), label.into()) {
                windows.push(w);
            }
        }
    }

    if let Some(additional) = value.get("additional_rate_limits").and_then(Value::as_array) {
        for (idx, item) in additional.iter().enumerate() {
            let raw_name = item
                .get("limit_name")
                .and_then(Value::as_str)
                .unwrap_or("Extra");
            let name = if raw_name.to_lowercase().contains("spark") {
                "Codex Spark"
            } else {
                raw_name
            };
            if let Some(rate) = item.get("rate_limit") {
                if let Some(p) = rate.get("primary_window") {
                    if let Some(w) =
                        parse_window(p, format!("codex-add-{idx}-p"), format!("{name} Session"))
                    {
                        windows.push(w);
                    }
                }
                if let Some(s) = rate.get("secondary_window") {
                    if let Some(w) =
                        parse_window(s, format!("codex-add-{idx}-s"), format!("{name} Weekly"))
                    {
                        windows.push(w);
                    }
                }
            }
        }
    }

    account.extra_credits_balance = value
        .get("credits")
        .and_then(Value::as_object)
        .and_then(|credits| match credits.get("balance") {
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(s)) => s.parse::<f64>().ok(),
            _ => None,
        });

    account.windows = windows;
    Ok(())
}

async fn fetch_profile_stats(
    client: &Client,
    token: &str,
    account_id: &str,
) -> Result<Value, String> {
    let resp = client
        .get(PROFILE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", account_id)
        .header("Accept", "application/json")
        .header("Originator", "Codex Desktop")
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

fn parse_profile_stats(value: &Value, account: &AccountRecord) -> Option<UsageProfileStats> {
    let stats = value.get("stats")?.as_object()?;
    let peak_daily_tokens = stats.get("peak_daily_tokens").and_then(Value::as_u64);

    let buckets = stats
        .get("daily_usage_buckets")
        .or_else(|| stats.get("dailyUsageBuckets"))
        .and_then(Value::as_array)?;

    // Parse (YYYY-MM-DD, tokens)
    let mut daily: Vec<(chrono::NaiveDate, u64)> = Vec::new();
    for b in buckets {
        let Some(date_str) = b
            .get("start_date")
            .or_else(|| b.get("date"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let prefix: String = date_str.chars().take(10).collect();
        let Some(date) = chrono::NaiveDate::parse_from_str(&prefix, "%Y-%m-%d").ok() else {
            continue;
        };
        let tok = b
            .get("tokens")
            .or_else(|| b.get("total_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        daily.push((date, tok));
    }

    let today = Utc::now().date_naive();
    let last_7d_cutoff = today - chrono::Duration::days(6);
    let mut daily_7d: Vec<DailyTokenBucket> = daily
        .iter()
        .filter(|(d, _)| *d >= last_7d_cutoff)
        .map(|(d, t)| DailyTokenBucket {
            date: d.format("%Y-%m-%d").to_string(),
            tokens: *t,
        })
        .collect();
    daily_7d.sort_by(|a, b| a.date.cmp(&b.date));

    let last_7d_tokens: u64 = daily_7d.iter().map(|b| b.tokens).sum();

    // Find current weekly window to compute tokens used since window start
    let weekly_win = account.windows.iter().find(|w| {
        w.window_seconds == Some(604800) || w.label.to_lowercase().contains("weekly")
    });

    let mut current_window_tokens: Option<u64> = None;
    let mut calibrated_weekly_capacity: Option<u64> = None;

    if let Some(w) = weekly_win {
        if let Some(reset_at) = w.resets_at {
            let win_start = (reset_at - chrono::Duration::days(7)).date_naive();
            let sum_in_window: u64 = daily
                .iter()
                .filter(|(d, _)| *d >= win_start)
                .map(|(_, t)| *t)
                .sum();
            if sum_in_window > 0 {
                current_window_tokens = Some(sum_in_window);
                if let Some(used_pct) = w.used_percent {
                    if used_pct >= 5.0 {
                        let est = (sum_in_window as f64 / (used_pct / 100.0)).round() as u64;
                        calibrated_weekly_capacity = Some(est);
                    }
                }
            }
        }
    }

    Some(UsageProfileStats {
        current_window_tokens,
        last_7d_tokens: (last_7d_tokens > 0).then_some(last_7d_tokens),
        peak_daily_tokens,
        calibrated_weekly_capacity,
        daily_tokens_7d: daily_7d,
    })
}

fn parse_reset_credits(value: &Value) -> Vec<BankedResetCredit> {
    let now = Utc::now();
    let Some(credits) = value.get("credits").and_then(Value::as_array) else {
        return vec![];
    };
    let mut out = Vec::new();
    for (idx, item) in credits.iter().enumerate() {
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "available" {
            continue;
        }
        let expires_at = item
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        if expires_at.is_some_and(|exp| exp <= now) {
            continue;
        }
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("codex-br-{idx}"));
        out.push(BankedResetCredit {
            id,
            label: format!("Codex Banked Reset #{}", out.len() + 1),
            expires_at,
            source: "codex_api".into(),
            grant_id: None,
            usable_now: None,
            use_requires_limit: None,
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec![],
        });
    }
    out.sort_by_key(|c| c.expires_at);
    out
}

/// Sends a minimal 1-token ping to start an idle Codex 5h session timer (for Codex plans that have a 5h window).
/// Uses `codex exec --ephemeral` when targeting the currently active local account, or the direct
/// Codex responses endpoint (`store: false`) for multi-account OAuth accounts.
pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    let ext_id = account
        .credentials
        .as_ref()
        .and_then(|c| c.external_account_id.clone());
    let is_active_local = ext_id
        .as_deref()
        .zip(read_active_local_account_id())
        .is_some_and(|(a, b)| a == b);

    if is_active_local {
        if let Some(bin) = find_codex_binary() {
            let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
            let enriched_path = format!(
                "{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:{}/.local/bin:/usr/bin:/bin",
                home.display(),
                home.display()
            );
            let mut cmd = tokio::process::Command::new(&bin);
            cmd.args([
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "-m",
                "gpt-5.1-codex-mini",
                "reply ok",
            ])
            .current_dir("/tmp")
            .env("PATH", enriched_path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

            if let Ok(Ok(out)) =
                tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await
            {
                if out.status.success() {
                    return Ok("Codex CLI (--ephemeral)".into());
                }
            }
        }
    }

    // Fallback / multi-account path: direct Codex responses API with store=false
    let can_self_refresh = (account.source == AccountSource::OAuth || !is_active_local)
        && account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref())
            .is_some_and(|s| !s.is_empty());
    if can_self_refresh {
        let exp = account.credentials.as_ref().and_then(|c| {
            c.expires_at
                .or_else(|| c.access_token.as_deref().and_then(jwt_exp))
        });
        if exp.is_some_and(|e| e <= Utc::now().timestamp() + 120) {
            let _ = refresh_oauth_token(client, account).await;
        }
    }

    let (token, account_id) = {
        let creds = account
            .credentials
            .as_ref()
            .ok_or_else(|| "Codex 인증 정보가 없습니다".to_owned())?;
        (
            creds
                .access_token
                .clone()
                .ok_or_else(|| "Codex Access token 없음".to_owned())?,
            creds
                .external_account_id
                .clone()
                .ok_or_else(|| "ChatGPT Account ID 없음".to_owned())?,
        )
    };

    let resp = client
        .post("https://chatgpt.com/backend-api/codex/responses")
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", &account_id)
        .header("Accept", "text/event-stream")
        .header("Originator", "Codex Desktop")
        .json(&serde_json::json!({
            "model": "gpt-5.1-codex-mini",
            "instructions": "Reply with ok.",
            "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "ok" }] }],
            "store": false,
            "stream": true
        }))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| super::format_network_error("Codex 5h 시동", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Codex 5h 시동 거부 (HTTP {})", resp.status()));
    }
    Ok("Codex API (mini)".into())
}

#[derive(Debug, Clone)]
pub struct ResetProbeResult {
    pub http_status: u16,
    pub rate_limited: bool,
    pub header_used_percent: Option<f64>,
}

/// Sends a minimal 1-token `store: false` direct HTTP probe using ONLY this account's own OAuth token
/// + `ChatGPT-Account-Id`. NEVER modifies `~/.codex/auth.json` and NEVER restarts the Codex CLI daemon.
/// Useful for checking whether a lazy/delayed global reset has been applied on OpenAI's backend.
pub async fn probe_reset_direct(
    client: &Client,
    account: &mut AccountRecord,
) -> Result<ResetProbeResult, String> {
    let ext_id = account
        .credentials
        .as_ref()
        .and_then(|c| c.external_account_id.clone());
    let is_active_local = ext_id
        .as_deref()
        .zip(read_active_local_account_id())
        .is_some_and(|(a, b)| a == b);

    // Pull rotated token from ~/.codex/auth.json if this happens to be the active local account
    if is_active_local {
        if let Some(live) = read_local_auth_credentials() {
            let mut merged = account.credentials.clone().unwrap_or_else(|| live.clone());
            if live.access_token.is_some() {
                merged.access_token = live.access_token;
            }
            if live.refresh_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.refresh_token = live.refresh_token;
            }
            if live.id_token.as_deref().is_some_and(|s| !s.is_empty()) {
                merged.id_token = live.id_token;
            }
            account.credentials = Some(merged);
        }
    }

    let can_self_refresh = (account.source == AccountSource::OAuth || !is_active_local)
        && account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref())
            .is_some_and(|s| !s.is_empty());

    if can_self_refresh {
        let exp = account.credentials.as_ref().and_then(|c| {
            c.expires_at
                .or_else(|| c.access_token.as_deref().and_then(jwt_exp))
        });
        if exp.is_some_and(|e| e <= Utc::now().timestamp() + 120) {
            let _ = refresh_oauth_token(client, account).await;
        }
    }

    async fn send_once(
        client: &Client,
        token: &str,
        account_id: &str,
    ) -> Result<reqwest::Response, String> {
        client
            .post("https://chatgpt.com/backend-api/codex/responses")
            .header("Authorization", format!("Bearer {token}"))
            .header("ChatGPT-Account-Id", account_id)
            .header("Accept", "text/event-stream")
            .header("Originator", "Codex Desktop")
            .json(&serde_json::json!({
                "model": "gpt-5.1-codex-mini",
                "instructions": "Reply with ok.",
                "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "ok" }] }],
                "store": false,
                "stream": true
            }))
            .timeout(std::time::Duration::from_secs(18))
            .send()
            .await
            .map_err(|e| super::format_network_error("Codex 리셋 확인 핑", &e))
    }

    let extract_creds = |acc: &AccountRecord| -> Result<(String, String), String> {
        let creds = acc
            .credentials
            .as_ref()
            .ok_or_else(|| "Codex 인증 정보가 없습니다".to_owned())?;
        Ok((
            creds
                .access_token
                .clone()
                .ok_or_else(|| "Codex Access token 없음".to_owned())?,
            creds
                .external_account_id
                .clone()
                .ok_or_else(|| "ChatGPT Account ID 없음".to_owned())?,
        ))
    };

    let (token, account_id) = extract_creds(account)?;
    let mut resp = send_once(client, &token, &account_id).await?;
    if resp.status().as_u16() == 401 && can_self_refresh {
        refresh_oauth_token(client, account).await?;
        let (t2, a2) = extract_creds(account)?;
        resp = send_once(client, &t2, &a2).await?;
    }

    let status = resp.status().as_u16();
    let header_used_percent = resp
        .headers()
        .get("x-codex-primary-used-percent")
        .or_else(|| resp.headers().get("x-codex-secondary-used-percent"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<f64>().ok());

    if status == 429 {
        return Ok(ResetProbeResult {
            http_status: status,
            rate_limited: true,
            header_used_percent,
        });
    }
    if !(200..300).contains(&status) {
        return Err(format!("Codex 확인 핑 거부 (HTTP {status})"));
    }

    // Drain the short "ok" SSE response (bounded by 8s) so OpenAI commits the request & refreshes window state.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(8), resp.bytes()).await;

    Ok(ResetProbeResult {
        http_status: status,
        rate_limited: false,
        header_used_percent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_codex_account() -> AccountRecord {
        AccountRecord {
            id: "codex-test".into(),
            provider: ProviderKind::Codex,
            source: AccountSource::OAuth,
            label: "test".into(),
            email: None,
            plan: Some("pro".into()),
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: vec![],
        }
    }

    #[test]
    fn applies_codex_subscription_renews_at_and_respects_manual_override() {
        let mut acc = sample_codex_account();
        let sub = json!({
            "entitlement": {
                "renews_at": "2026-12-13T12:00:00+00:00",
                "cancels_at": null,
                "billing_currency": "USD"
            },
            "will_renew": true
        });
        apply_subscription_billing(Some(&sub), &mut acc);
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api"));
        assert!(acc.billing.auto_renew);
        assert_eq!(acc.billing.renewal_day, Some(13));
        assert_eq!(acc.billing.next_renewal_date.as_deref(), Some("2026-12-13"));
        assert_eq!(acc.billing.currency.as_deref(), Some("USD"));

        // Manual override is preserved
        acc.billing.renewal_day = Some(5);
        acc.billing.next_renewal_date = Some("2026-12-05".into());
        acc.billing.renewal_source = Some("manual".into());
        apply_subscription_billing(Some(&sub), &mut acc);
        assert_eq!(acc.billing.renewal_day, Some(5));
        assert_eq!(acc.billing.next_renewal_date.as_deref(), Some("2026-12-05"));

        // Transient API failure (None) must NOT overwrite confirmed API auto_renew=false via JWT fallback
        let mut canceling = sample_codex_account();
        let canceling_sub = json!({
            "entitlement": {
                "cancels_at": "2026-12-15T12:00:00+00:00"
            },
            "will_renew": null,
            "last_active_subscription": { "will_renew": false }
        });
        apply_subscription_billing(Some(&canceling_sub), &mut canceling);
        assert!(!canceling.billing.auto_renew);
        assert_eq!(canceling.billing.renewal_source.as_deref(), Some("api"));
        // Even with a JWT carrying active_until, None response preserves auto_renew=false
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"https://api.openai.com/auth":{"chatgpt_subscription_active_until":"2026-12-15T12:00:00Z"}}"#,
        );
        canceling.credentials = Some(AccountCredentials {
            access_token: None,
            refresh_token: None,
            id_token: Some(format!("{header}.{payload}.sig")),
            external_account_id: None,
            expires_at: None,
            project_id: None,
        });
        apply_subscription_billing(None, &mut canceling);
        assert!(!canceling.billing.auto_renew);
    }
}
