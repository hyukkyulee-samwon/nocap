use crate::models::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

pub const AGY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";

/// Public installed-app OAuth client secret shipped by Antigravity (not a user secret).
/// Can be overridden via `TOKENRADAR_AGY_CLIENT_SECRET`.
pub fn agy_client_secret() -> String {
    if let Ok(val) = std::env::var("TOKENRADAR_AGY_CLIENT_SECRET") {
        if !val.trim().is_empty() {
            return val;
        }
    }
    ["GOCSPX", "-K58FWR486LdLJ1mLB8sXC4z6qDAf"].concat()
}
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const LOCAL_SERVICE: &str = "exa.language_server_pb.LanguageServerService";

/// Probes a locally running Antigravity desktop app via its loopback RPC (no Keychain prompt!).
pub async fn discover_local_rpc(_client: &Client) -> Option<AccountRecord> {
    let ps = Command::new("/bin/ps")
        .args(["-ax", "-o", "pid=,command="])
        .output()
        .await
        .ok()?;
    let ps_text = String::from_utf8_lossy(&ps.stdout);

    let mut candidates: Vec<(String, String)> = Vec::new();
    for line in ps_text.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("Antigravity.app") || !trimmed.contains("language_server") {
            continue;
        }
        let Some((pid, cmd)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let args: Vec<&str> = cmd.split_whitespace().collect();
        let csrf = args.iter().enumerate().find_map(|(i, arg)| {
            arg.strip_prefix("--csrf_token=").or_else(|| {
                if *arg == "--csrf_token" {
                    args.get(i + 1).copied()
                } else {
                    None
                }
            })
        });
        if let Some(csrf) = csrf {
            candidates.push((pid.trim().to_owned(), csrf.to_owned()));
        }
    }

    if candidates.is_empty() {
        return None;
    }

    let local_client = Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()?;

    for (pid, csrf) in candidates {
        let Ok(lsof) = Command::new("/usr/sbin/lsof")
            .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &pid])
            .output()
            .await
        else {
            continue;
        };
        let lsof_text = String::from_utf8_lossy(&lsof.stdout);
        let mut ports: Vec<u16> = lsof_text
            .lines()
            .filter_map(|l| l.strip_prefix('n')?.rsplit_once(':')?.1.parse::<u16>().ok())
            .collect();
        ports.sort_unstable();
        ports.dedup();

        for port in ports.into_iter().take(4) {
            for scheme in ["https", "http"] {
                if let Ok(acc) = probe_local_rpc(&local_client, scheme, port, &csrf).await {
                    return Some(acc);
                }
            }
        }
    }
    None
}

async fn rpc_call(
    client: &Client,
    scheme: &str,
    port: u16,
    csrf: &str,
    method: &str,
) -> Result<Value, String> {
    let url = format!("{scheme}://127.0.0.1:{port}/{LOCAL_SERVICE}/{method}");
    let resp = client
        .post(url)
        .header("x-codeium-csrf-token", csrf)
        .header("Connect-Protocol-Version", "1")
        .json(&json!({
            "metadata": {
                "ideName": "antigravity",
                "extensionName": "antigravity",
                "ideVersion": "unknown",
                "locale": "en"
            }
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

fn extract_plan_from_json(v: &Value) -> Option<String> {
    for ptr in [
        "/paidTier/name",
        "/paidTier/id",
        "/currentTier/name",
        "/currentTier/id",
        "/userTier/name",
        "/userTier/id",
        "/userStatus/userTier/name",
        "/userStatus/userTier/id",
        "/userStatus/planStatus/planInfo/planName",
        "/userStatus/planStatus/planInfo/tierName",
        "/planStatus/planInfo/planName",
        "/plan/name",
        "/tier/name",
        "/tier/id",
        "/subscriptionTier",
        "/planName",
    ] {
        if let Some(s) = v.pointer(ptr).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unknown") {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

async fn probe_local_rpc(
    client: &Client,
    scheme: &str,
    port: u16,
    csrf: &str,
) -> Result<AccountRecord, String> {
    let status = rpc_call(client, scheme, port, csrf, "GetUserStatus").await?;
    let email = status
        .pointer("/userStatus/email")
        .and_then(Value::as_str)
        .ok_or_else(|| "no email".to_owned())?
        .to_owned();
    let plan = extract_plan_from_json(&status);

    let quota = rpc_call(client, scheme, port, csrf, "RetrieveUserQuotaSummary").await?;
    let windows = parse_summary_windows(&quota)?;

    Ok(AccountRecord {
        id: format!("antigravity-local-{}", sanitize_id(&email)),
        provider: ProviderKind::Antigravity,
        source: AccountSource::LocalAuto,
        label: email.clone(),
        email: Some(email),
        plan,
        native_app_note: Some("Antigravity 앱 (Neon / Claude)".into()),
        preferred_browser: None,
        task_tags: ProviderKind::Antigravity.default_task_tags(),
        billing: BillingInfo::default(),
        manual_banked_resets: vec![],
        api_banked_resets: vec![],
        windows,
        extra_credits_balance: None,
        profile_stats: None,
        last_synced_at: Some(Utc::now()),
        last_error: None,
        enabled: true,
        credentials: None,
    })
}

pub async fn discover_keychain() -> Option<AccountRecord> {
    let mut cmd = Command::new("/usr/bin/security");
    cmd.args([
        "find-generic-password",
        "-s",
        "gemini",
        "-a",
        "antigravity",
        "-w",
    ])
    .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let bytes = if let Some(b64) = raw.strip_prefix("go-keyring-base64:") {
        STANDARD.decode(b64.trim()).ok()?
    } else {
        raw.into_bytes()
    };
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    let tok = val.get("token").unwrap_or(&val);
    let access_token = tok
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let refresh_token = tok
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if access_token.is_none() && refresh_token.is_none() {
        return None;
    }

    Some(AccountRecord {
        id: "antigravity-keychain-default".into(),
        provider: ProviderKind::Antigravity,
        source: AccountSource::LocalAuto,
        label: "Antigravity 로컬 계정".into(),
        email: None,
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
            access_token,
            refresh_token,
            id_token: None,
            external_account_id: None,
            expires_at: None,
            project_id: None,
        }),
    })
}

pub async fn sync(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    // If local RPC account without OAuth credentials, re-probe local RPC
    if account.source == AccountSource::LocalAuto && account.credentials.is_none() {
        let probed = discover_local_rpc(client)
            .await
            .ok_or_else(|| "실행 중인 Antigravity 앱을 찾을 수 없습니다".to_owned())?;
        if let (Some(expected), Some(actual)) = (&account.email, &probed.email) {
            if !expected.eq_ignore_ascii_case(actual) {
                return Err(format!(
                    "현재 Antigravity 앱에 다른 계정({actual})이 로그인되어 있습니다"
                ));
            }
        }
        account.windows = probed.windows;
        if probed.plan.is_some() {
            account.plan = probed.plan;
        }
        return Ok(());
    }

    // Refresh Google OAuth token if expired or missing access_token
    let needs_refresh = account.credentials.as_ref().is_some_and(|c| {
        c.access_token.is_none()
            || c.expires_at
                .is_some_and(|exp| exp <= Utc::now().timestamp() + 120)
    });
    if needs_refresh {
        refresh_google_token(client, account).await?;
    }

    let token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .ok_or_else(|| "Antigravity OAuth 토큰이 없습니다".to_owned())?;

    let res = fetch_via_google_api(client, &token, account).await;
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.contains("401") => {
            refresh_google_token(client, account).await?;
            let fresh = account
                .credentials
                .as_ref()
                .and_then(|c| c.access_token.clone())
                .ok_or_else(|| "토큰 갱신 실패".to_owned())?;
            fetch_via_google_api(client, &fresh, account).await
        }
        Err(e) => Err(e),
    }
}

#[derive(Deserialize)]
struct GoogleRefreshResp {
    access_token: String,
    expires_in: i64,
}

async fn refresh_google_token(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    let rt = account
        .credentials
        .as_ref()
        .and_then(|c| c.refresh_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Google refresh token 없음 — 재로그인 필요".to_owned())?;

    let client_secret = agy_client_secret();
    let resp = client
        .post(GOOGLE_TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", AGY_CLIENT_ID),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", rt.as_str()),
        ])
        .send()
        .await
        .map_err(|e| super::format_network_error("Google 토큰 갱신", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Google 토큰 갱신 거부 (HTTP {})", resp.status()));
    }
    let body: GoogleRefreshResp = resp
        .json()
        .await
        .map_err(|e| format!("Google 토큰 파싱 실패: {e}"))?;

    if let Some(creds) = account.credentials.as_mut() {
        creds.access_token = Some(body.access_token);
        creds.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    }
    Ok(())
}

async fn fetch_via_google_api(
    client: &Client,
    token: &str,
    account: &mut AccountRecord,
) -> Result<(), String> {
    // 1. Userinfo
    let u_resp = client
        .get(USERINFO_URL)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|e| super::format_network_error("Antigravity(Google)", &e))?;
    if !u_resp.status().is_success() {
        return Err(format!("Google userinfo HTTP {}", u_resp.status()));
    }
    let u_val: Value = u_resp.json().await.map_err(|e| e.to_string())?;
    if let Some(email) = u_val.get("email").and_then(Value::as_str) {
        account.email = Some(email.to_owned());
        if account.label == "Antigravity 로컬 계정" || account.label.is_empty() {
            account.label = email.to_owned();
        }
    }

    // 2. Try daily-cloudcode-pa then cloudcode-pa
    let mut last_err = "Antigravity 쿼터 조회 실패".to_owned();
    for base in [
        "https://daily-cloudcode-pa.googleapis.com/v1internal:",
        "https://cloudcode-pa.googleapis.com/v1internal:",
    ] {
        // Optional loadCodeAssist for tier & project id
        let mut project_id = account
            .credentials
            .as_ref()
            .and_then(|c| c.project_id.clone());

        if let Ok(resp) = client
            .post(format!("{base}loadCodeAssist"))
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "antigravity/hub/2.23.0 darwin/arm64")
            .json(&json!({
                "metadata": {
                    "ideType": "ANTIGRAVITY",
                    "platform": "PLATFORM_UNSPECIFIED",
                    "pluginType": "GEMINI"
                }
            }))
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(plan) = extract_plan_from_json(&v) {
                        tracing::info!("Antigravity loadCodeAssist detected plan: {plan}");
                        account.plan = Some(plan);
                    }
                    if let Some(proj) = v
                        .pointer("/cloudaicompanionProject/id")
                        .or_else(|| v.get("cloudaicompanionProject"))
                        .and_then(Value::as_str)
                    {
                        project_id = Some(proj.to_owned());
                        if let Some(creds) = account.credentials.as_mut() {
                            creds.project_id = project_id.clone();
                        }
                    }
                }
            }
        }

        let payload = project_id
            .as_ref()
            .map(|p| json!({"project": p}))
            .unwrap_or_else(|| json!({}));

        // Primary: retrieveUserQuotaSummary
        if let Ok(resp) = client
            .post(format!("{base}retrieveUserQuotaSummary"))
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "antigravity/hub/2.23.0 darwin/arm64")
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if account.plan.is_none() {
                        if let Some(plan) = extract_plan_from_json(&v) {
                            account.plan = Some(plan);
                        }
                    }
                    if let Ok(windows) = parse_summary_windows(&v) {
                        account.windows = windows;
                        // If Google cloudcode didn't return a tier name, enrich from local Antigravity RPC if matching email
                        if account.plan.is_none() {
                            if let Some(probed) = discover_local_rpc(client).await {
                                let same_email = match (&account.email, &probed.email) {
                                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                                    _ => true,
                                };
                                if same_email && probed.plan.is_some() {
                                    account.plan = probed.plan;
                                }
                            }
                        }
                        return Ok(());
                    }
                }
            } else {
                last_err = format!("Antigravity summary HTTP {}", resp.status());
            }
        }

        // Fallback: retrieveUserQuota
        if let Ok(resp) = client
            .post(format!("{base}retrieveUserQuota"))
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "agy")
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Ok(windows) = parse_bucket_windows(&v) {
                        account.windows = windows;
                        return Ok(());
                    }
                }
            } else {
                last_err = format!("Antigravity quota HTTP {}", resp.status());
            }
        }
    }

    Err(last_err)
}

fn parse_summary_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    let groups = value
        .get("groups")
        .or_else(|| value.pointer("/response/groups"))
        .or_else(|| value.pointer("/summary/groups"))
        .and_then(Value::as_array)
        .ok_or_else(|| "Antigravity groups 없음".to_owned())?;

    let mut windows = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let group_name = g
            .get("displayName")
            .or_else(|| g.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for (bi, b) in buckets.iter().enumerate() {
            if b.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let raw_id = b
                .get("bucketId")
                .or_else(|| b.get("id"))
                .or_else(|| b.get("displayName"))
                .and_then(Value::as_str)
                .unwrap_or("quota");

            let label = match raw_id {
                "gemini-session" | "gemini-5h" => "Gemini Session (5h)".into(),
                "gemini-weekly" => "Gemini Weekly (7d)".into(),
                "3p-session" | "3p-5h" => "Claude (3P) Session (5h)".into(),
                "3p-weekly" => "Claude (3P) Weekly (7d)".into(),
                other if !group_name.is_empty() => format!("{group_name} {other}"),
                other => other.to_owned(),
            };

            let frac = b
                .get("remainingFraction")
                .or_else(|| b.get("remaining_fraction"))
                .or_else(|| b.pointer("/remaining/remainingFraction"))
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                });

            let rem_pct = frac.map(|f| (f * 100.0).clamp(0.0, 100.0));
            let used_pct = rem_pct.map(|r| (100.0 - r).clamp(0.0, 100.0));

            let resets_at = b
                .get("resetTime")
                .or_else(|| b.get("reset_time"))
                .or_else(|| b.get("resetAt"))
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc));

            let raw_lower = raw_id.to_ascii_lowercase();
            let window_seconds = if raw_lower.contains("session") || raw_lower.contains("5h") {
                Some(5 * 3600)
            } else if raw_lower.contains("weekly") || raw_lower.contains("7d") {
                Some(7 * 86400)
            } else {
                None
            };

            windows.push(QuotaWindow {
                id: format!("agy-{gi}-{bi}-{raw_id}"),
                label,
                remaining_percent: rem_pct,
                used_percent: used_pct,
                window_seconds,
                resets_at,
                extra_note: None,
            });
        }
    }

    if windows.is_empty() {
        return Err("Antigravity 쿼터 버킷이 비어 있습니다".to_owned());
    }
    Ok(windows)
}

fn parse_bucket_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    let buckets = value
        .get("buckets")
        .and_then(Value::as_array)
        .ok_or_else(|| "buckets 없음".to_owned())?;
    let mut windows = Vec::new();
    for (i, b) in buckets.iter().enumerate() {
        let model = b
            .get("modelId")
            .and_then(Value::as_str)
            .unwrap_or("Model");
        let frac = b.get("remainingFraction").and_then(Value::as_f64);
        let rem_pct = frac.map(|f| (f * 100.0).clamp(0.0, 100.0));
        let resets_at = b
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        windows.push(QuotaWindow {
            id: format!("agy-m-{i}"),
            label: model.to_owned(),
            remaining_percent: rem_pct,
            used_percent: rem_pct.map(|r| 100.0 - r),
            window_seconds: None,
            resets_at,
            extra_note: None,
        });
    }
    if windows.is_empty() {
        return Err("빈 쿼터 응답".to_owned());
    }
    Ok(windows)
}

pub fn sanitize_id(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// Sends a minimal 1-token request to Antigravity's Cloud Code Assist endpoint to start
/// either the `Gemini Session (5h)` or `Claude (3P) Session (5h)` rolling timer.
pub async fn start_5h_window(
    client: &Client,
    account: &mut AccountRecord,
    window_id: Option<&str>,
) -> Result<String, String> {
    // Fallback to macOS Keychain ONLY for LocalAuto RPC accounts with no credentials yet
    // (never overwrite a multi-account OAuth account's refresh_token!)
    if account.source == AccountSource::LocalAuto && account.credentials.is_none() {
        if let Some(kc) = discover_keychain().await {
            let email_matches = match (account.email.as_deref(), kc.email.as_deref()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => true,
            };
            if email_matches {
                account.credentials = kc.credentials;
            }
        }
    }

    let needs_refresh = account
        .credentials
        .as_ref()
        .and_then(|c| c.expires_at)
        .is_some_and(|exp| exp <= Utc::now().timestamp() + 120);
    if needs_refresh
        || account
            .credentials
            .as_ref()
            .and_then(|c| c.access_token.as_ref())
            .is_none()
    {
        let _ = refresh_google_token(client, account).await;
    }

    let token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Antigravity OAuth 토큰이 없어 5h 자동 시동을 실행할 수 없습니다 (Google OAuth로 계정을 연결해 주세요)".to_owned()
        })?;

    let target_is_3p = window_id
        .map(|w| {
            let lw = w.to_ascii_lowercase();
            lw.contains("3p") || lw.contains("claude")
        })
        .unwrap_or(false);

    let mut project_id = account
        .credentials
        .as_ref()
        .and_then(|c| c.project_id.clone())
        .filter(|s| !s.is_empty());

    let mut last_err = "Antigravity 5h 시동 요청 실패".to_owned();
    for base in [
        "https://daily-cloudcode-pa.googleapis.com/v1internal:",
        "https://cloudcode-pa.googleapis.com/v1internal:",
    ] {
        // Resolve project_id if missing
        if project_id.is_none() {
            if let Ok(resp) = client
                .post(format!("{base}loadCodeAssist"))
                .header("Authorization", format!("Bearer {token}"))
                .header("User-Agent", "antigravity/hub/2.23.0 darwin/arm64")
                .json(&json!({
                    "metadata": {
                        "ideType": "ANTIGRAVITY",
                        "platform": "PLATFORM_UNSPECIFIED",
                        "pluginType": "GEMINI"
                    }
                }))
                .timeout(std::time::Duration::from_secs(6))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(proj) = v
                            .pointer("/cloudaicompanionProject/id")
                            .or_else(|| v.get("cloudaicompanionProject"))
                            .and_then(Value::as_str)
                        {
                            project_id = Some(proj.to_owned());
                            if let Some(creds) = account.credentials.as_mut() {
                                creds.project_id = project_id.clone();
                            }
                        }
                    }
                }
            }
        }

        // Dynamically resolve an exact supported live model ID for the target bucket
        let mut model_candidates: Vec<String> = Vec::new();
        let avail_payload = project_id
            .as_ref()
            .map(|p| json!({ "project": p }))
            .unwrap_or_else(|| json!({}));
        if let Ok(resp) = client
            .post(format!("{base}fetchAvailableModels"))
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", "antigravity/hub/2.23.0 darwin/arm64")
            .json(&avail_payload)
            .timeout(std::time::Duration::from_secs(6))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(models) = v.get("models").and_then(Value::as_object) {
                        let mut preferred: Vec<String> = Vec::new();
                        let mut secondary: Vec<String> = Vec::new();
                        for (model_id, meta) in models {
                            if meta.get("isInternal").and_then(Value::as_bool) == Some(true) {
                                continue;
                            }
                            let low = model_id.to_ascii_lowercase();
                            if target_is_3p {
                                if low.contains("claude") && low.contains("sonnet") {
                                    preferred.push(model_id.clone());
                                } else if low.contains("claude") {
                                    secondary.push(model_id.clone());
                                }
                            } else if low.contains("gemini") && low.contains("flash") {
                                preferred.push(model_id.clone());
                            } else if low.contains("gemini") {
                                secondary.push(model_id.clone());
                            }
                        }
                        preferred.sort();
                        secondary.sort();
                        model_candidates.extend(preferred);
                        model_candidates.extend(secondary);
                    }
                }
            }
        }

        if model_candidates.is_empty() {
            if target_is_3p {
                model_candidates = vec![
                    "claude-sonnet-4-6".into(),
                    "claude-sonnet-4-5".into(),
                    "claude-opus-4-6-thinking".into(),
                ];
            } else {
                model_candidates = vec![
                    "gemini-3-flash".into(),
                    "gemini-2.5-flash".into(),
                    "gemini-3-pro-low".into(),
                ];
            }
        }

        for model_id in model_candidates.into_iter().take(3) {
            let mut body = json!({
                "model": model_id,
                "userAgent": "antigravity",
                "requestId": format!("nocap-ping-{}", uuid::Uuid::new_v4()),
                "request": {
                    "contents": [
                        { "role": "user", "parts": [{ "text": "ok" }] }
                    ],
                    "generationConfig": {
                        "maxOutputTokens": 4
                    }
                }
            });
            if let Some(ref proj) = project_id {
                body["project"] = json!(proj);
            }

            match client
                .post(format!("{base}generateContent"))
                .header("Authorization", format!("Bearer {token}"))
                .header("User-Agent", "antigravity/hub/2.23.0 darwin/arm64")
                .header("Content-Type", "application/json")
                .json(&body)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    return Ok(format!("Antigravity ({model_id})"));
                }
                Ok(resp) => {
                    let status = resp.status();
                    let err_text = resp.text().await.unwrap_or_default();
                    let short = err_text.chars().take(120).collect::<String>();
                    last_err = format!("Antigravity {model_id} HTTP {status}: {short}");
                }
                Err(e) => {
                    last_err = super::format_network_error("Antigravity 5h 시동", &e);
                }
            }
        }
    }

    Err(last_err)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GooglePlayBillingMatch {
    pub next_renewal_date: String,
    pub renewal_day: u8,
    pub auto_renew: bool,
    pub plan_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GooglePlayBillingParseOutcome {
    Matched(GooglePlayBillingMatch),
    EmailMismatch {
        expected_email: String,
        detected_email: String,
    },
    NotFound,
}

fn extract_email_from_label(raw: &str) -> Option<String> {
    for token in raw.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '"' | '\'' | ',' | ';')
    }) {
        let trimmed = token.trim();
        if let Some((local, domain)) = trimmed.split_once('@') {
            if !local.is_empty() && domain.contains('.') && domain.len() >= 3 {
                return Some(trimmed.to_ascii_lowercase());
            }
        }
    }
    None
}

fn month_from_english_prefix(word: &str) -> Option<u32> {
    match word.to_ascii_lowercase().get(..3)? {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn extract_calendar_date_iso(text: &str) -> Option<(String, u8)> {
    // 1. Numeric YYYY.MM.DD / YYYY-MM-DD / YYYY년 MM월 DD일
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0;
    while i + 3 < n {
        if chars[i] == '2'
            && chars[i + 1] == '0'
            && chars[i + 2].is_ascii_digit()
            && chars[i + 3].is_ascii_digit()
            && (i == 0 || !chars[i - 1].is_ascii_digit())
        {
            let year_str: String = chars[i..i + 4].iter().collect();
            if let Ok(year) = year_str.parse::<i32>() {
                let mut j = i + 4;
                let mut sep1 = false;
                while j < n && matches!(chars[j], '.' | '-' | '/' | '년' | ' ') {
                    sep1 = true;
                    j += 1;
                }
                if sep1 {
                    let m_start = j;
                    while j < n && chars[j].is_ascii_digit() && j - m_start < 2 {
                        j += 1;
                    }
                    if j > m_start {
                        let month_str: String = chars[m_start..j].iter().collect();
                        let mut sep2 = false;
                        while j < n && matches!(chars[j], '.' | '-' | '/' | '월' | ' ') {
                            sep2 = true;
                            j += 1;
                        }
                        if sep2 {
                            let d_start = j;
                            while j < n && chars[j].is_ascii_digit() && j - d_start < 2 {
                                j += 1;
                            }
                            if j > d_start && (j == n || !chars[j].is_ascii_digit()) {
                                let day_str: String = chars[d_start..j].iter().collect();
                                if let (Ok(month), Ok(day)) =
                                    (month_str.parse::<u32>(), day_str.parse::<u32>())
                                {
                                    if let Some(nd) =
                                        chrono::NaiveDate::from_ymd_opt(year, month, day)
                                    {
                                        return Some((
                                            nd.format("%Y-%m-%d").to_string(),
                                            day as u8,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    // 2. English Month-Day-Year ("Dec 30, 2026") or Day-Month-Year ("30 Dec 2026")
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | '(' | ')' | '\t'))
        .map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty())
        .collect();

    for w in tokens.windows(3) {
        if let (Some(month), Ok(day), Ok(year)) = (
            month_from_english_prefix(w[0]),
            w[1].parse::<u32>(),
            w[2].parse::<i32>(),
        ) {
            if (2024..=2100).contains(&year) {
                if let Some(nd) = chrono::NaiveDate::from_ymd_opt(year, month, day) {
                    return Some((nd.format("%Y-%m-%d").to_string(), day as u8));
                }
            }
        }
        if let (Ok(day), Some(month), Ok(year)) = (
            w[0].parse::<u32>(),
            month_from_english_prefix(w[1]),
            w[2].parse::<i32>(),
        ) {
            if (2024..=2100).contains(&year) {
                if let Some(nd) = chrono::NaiveDate::from_ymd_opt(year, month, day) {
                    return Some((nd.format("%Y-%m-%d").to_string(), day as u8));
                }
            }
        }
    }

    None
}

fn score_google_ai_subscription_block(block: &str) -> u32 {
    let low = block.to_ascii_lowercase();
    if low.contains("google ai ultra")
        || low.contains("google ai pro")
        || low.contains("ai ultra")
        || low.contains("ai pro")
        || low.contains("gemini advanced")
        || low.contains("g1.ai.")
    {
        100
    } else if low.contains("google one") || low.contains("subscriptions.red") {
        50
    } else {
        0
    }
}

fn infer_auto_renew_from_block(block: &str) -> bool {
    let low = block.to_ascii_lowercase();
    if low.contains("next payment")
        || low.contains("next billing")
        || low.contains("renews")
        || block.contains("다음 결제")
        || block.contains("결제 예정")
        || block.contains("자동 갱신")
    {
        return true;
    }
    if low.contains("expires")
        || low.contains("canceled")
        || low.contains("cancelled")
        || low.contains("ends on")
        || block.contains("만료")
        || block.contains("취소됨")
    {
        return false;
    }
    true
}

fn extract_plan_title(block: &str) -> Option<String> {
    for line in block.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let low = line.to_ascii_lowercase();
        if low.contains("google ai ultra")
            || low.contains("google ai pro")
            || low.contains("gemini advanced")
        {
            return Some(line.to_owned());
        }
    }
    for line in block.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.eq_ignore_ascii_case("google one") {
            return Some(line.to_owned());
        }
    }
    None
}

pub fn parse_google_play_billing(
    expected_email: Option<&str>,
    detected_email_raw: Option<&str>,
    rows: &[String],
    body_text: Option<&str>,
) -> GooglePlayBillingParseOutcome {
    if let Some(exp) = expected_email.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(det_raw) = detected_email_raw.and_then(extract_email_from_label) else {
            // Wait until the page header/avatar renders the active email before matching
            return GooglePlayBillingParseOutcome::NotFound;
        };
        if !exp.eq_ignore_ascii_case(&det_raw) {
            return GooglePlayBillingParseOutcome::EmailMismatch {
                expected_email: exp.to_ascii_lowercase(),
                detected_email: det_raw,
            };
        }
    }

    let mut best: Option<(u32, GooglePlayBillingMatch)> = None;
    for row in rows {
        let score = score_google_ai_subscription_block(row);
        if score == 0 {
            continue;
        }
        // Prefer parsing the specific line mentioning payment/renewal/expiry first
        let payment_line = row.lines().find(|line| {
            let low = line.to_ascii_lowercase();
            low.contains("next payment")
                || low.contains("next billing")
                || low.contains("renews")
                || low.contains("expires")
                || low.contains("ends on")
                || line.contains("다음 결제")
                || line.contains("결제 예정")
                || line.contains("만료")
        });
        let parsed_date = payment_line
            .and_then(extract_calendar_date_iso)
            .or_else(|| extract_calendar_date_iso(row));
        if let Some((iso, day)) = parsed_date {
            let candidate = GooglePlayBillingMatch {
                next_renewal_date: iso,
                renewal_day: day,
                auto_renew: infer_auto_renew_from_block(payment_line.unwrap_or(row)),
                plan_title: extract_plan_title(row),
            };
            if best.as_ref().map_or(true, |(b_score, _)| score > *b_score) {
                best = Some((score, candidate));
            }
        }
    }

    if let Some((_, matched)) = best {
        return GooglePlayBillingParseOutcome::Matched(matched);
    }

    // Fallback for Google One settings / compact views where subscription card isn't a <tr>:
    // Look ONLY backwards from the payment line and stop at any preceding subscription boundary!
    if let Some(body) = body_text {
        let lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for idx in 0..lines.len() {
            let line = lines[idx];
            let low = line.to_ascii_lowercase();
            let has_billing_cue = low.contains("next payment")
                || low.contains("next billing")
                || low.contains("renews")
                || low.contains("expires")
                || line.contains("다음 결제")
                || line.contains("갱신")
                || line.contains("만료");
            if !has_billing_cue {
                continue;
            }
            let mut preceding: Vec<&str> = vec![line];
            for back in (idx.saturating_sub(3)..idx).rev() {
                let prev = lines[back];
                let plow = prev.to_ascii_lowercase();
                if plow == "manage"
                    || prev == "관리"
                    || plow.contains("next payment")
                    || plow.contains("next billing")
                    || plow.contains("expires")
                    || prev.contains("다음 결제")
                    || prev.contains("만료")
                {
                    break;
                }
                preceding.push(prev);
            }
            preceding.reverse();
            let window = preceding.join("\n");
            if score_google_ai_subscription_block(&window) == 0 {
                continue;
            }
            if let Some((iso, day)) = extract_calendar_date_iso(line) {
                return GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch {
                    next_renewal_date: iso,
                    renewal_day: day,
                    auto_renew: infer_auto_renew_from_block(line),
                    plan_title: extract_plan_title(&window),
                });
            }
        }
    }

    GooglePlayBillingParseOutcome::NotFound
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_play_store_english_and_korean_ai_ultra_rows() {
        let en_rows = vec![
            "YouTube Premium\nNext payment: ₩14,900 on Dec 12, 2026\nManage".to_owned(),
            "Google One\nGoogle AI Ultra (30 TB)\n\t\nNext payment: ₩300,000 on Dec 30, 2026\n\t\nManage".to_owned(),
        ];
        assert_eq!(
            parse_google_play_billing(
                Some("owner@mail.example.com"),
                Some("Google Account: 예시 (owner@mail.example.com)"),
                &en_rows,
                None,
            ),
            GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch {
                next_renewal_date: "2026-12-30".into(),
                renewal_day: 30,
                auto_renew: true,
                plan_title: Some("Google AI Ultra (30 TB)".into()),
            })
        );

        let ko_dialog = vec![
            "Google One\nGoogle AI Ultra (30 TB)\n다음 결제: 2026. 12. 30.에 ₩300,000 결제 예정\n청구 예정 요금\n시작일: 2026. 12. 30.\n₩300,000/개월\n정기 결제 취소\n닫기".to_owned(),
        ];
        assert_eq!(
            parse_google_play_billing(
                Some("owner@mail.example.com"),
                Some("Google 계정: 예시(owner@mail.example.com)"),
                &ko_dialog,
                None,
            ),
            GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch {
                next_renewal_date: "2026-12-30".into(),
                renewal_day: 30,
                auto_renew: true,
                plan_title: Some("Google AI Ultra (30 TB)".into()),
            })
        );
    }

    #[test]
    fn detects_canceled_subscription_and_email_mismatch() {
        let canceled = vec![
            "Google One\nGoogle AI Pro (2 TB)\nCanceled\nExpires: Jan 5, 2027\nResubscribe".to_owned(),
        ];
        assert_eq!(
            parse_google_play_billing(None, None, &canceled, None),
            GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch {
                next_renewal_date: "2027-01-05".into(),
                renewal_day: 5,
                auto_renew: false,
                plan_title: Some("Google AI Pro (2 TB)".into()),
            })
        );

        assert_eq!(
            parse_google_play_billing(
                Some("owner@mail.example.com"),
                Some("Google Account: Personal (other@example.com)"),
                &canceled,
                None,
            ),
            GooglePlayBillingParseOutcome::EmailMismatch {
                expected_email: "owner@mail.example.com".into(),
                detected_email: "other@example.com".into(),
            }
        );

        // P2-2: When an email is expected, wait until header renders email before matching
        assert_eq!(
            parse_google_play_billing(Some("owner@mail.example.com"), None, &canceled, None),
            GooglePlayBillingParseOutcome::NotFound
        );

        // P2-3: Body-text fallback must never leak an earlier subscription's payment date
        let body = "YouTube Premium\nNext payment: Dec 12, 2026\nManage\nGoogle One\nGoogle AI Ultra (30 TB)\nNext payment: Dec 30, 2026\nManage";
        assert_eq!(
            parse_google_play_billing(None, None, &[], Some(body)),
            GooglePlayBillingParseOutcome::Matched(GooglePlayBillingMatch {
                next_renewal_date: "2026-12-30".into(),
                renewal_day: 30,
                auto_renew: true,
                plan_title: Some("Google AI Ultra (30 TB)".into()),
            })
        );
    }
}
