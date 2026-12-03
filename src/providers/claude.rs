use crate::models::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{Datelike, DateTime, Local, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const USER_AGENT: &str = "claude-cli/2.1.282 (external, cli)";

fn decode_security_hex(bytes: &[u8]) -> Vec<u8> {
    let raw = bytes.trim_ascii();
    let hex_val = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if !raw.is_empty()
        && raw.len().is_multiple_of(2)
        && raw.iter().all(|b| hex_val(*b).is_some())
    {
        let decoded: Vec<u8> = raw
            .chunks(2)
            .filter_map(|p| Some((hex_val(p[0])? << 4) | hex_val(p[1])?))
            .collect();
        if decoded.trim_ascii().starts_with(b"{")
            || decoded.trim_ascii().starts_with(b"go-keyring-base64:")
        {
            return decoded;
        }
    }
    bytes.to_vec()
}

fn decode_credential_json(bytes: &[u8]) -> Option<Value> {
    let normalized = decode_security_hex(bytes);
    let raw = std::str::from_utf8(&normalized).ok()?.trim();
    if let Some(b64) = raw.strip_prefix("go-keyring-base64:") {
        let decoded = STANDARD.decode(b64.trim()).ok()?;
        serde_json::from_slice(&decoded).ok()
    } else {
        serde_json::from_str(raw).ok()
    }
}

fn read_local_claude_email() -> Option<String> {
    let home = dirs::home_dir()?;
    for path in [home.join(".claude.json"), home.join(".claude").join(".claude.json")] {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(email) = v
                    .pointer("/oauthAccount/emailAddress")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(email.to_owned());
                }
            }
        }
    }
    None
}

pub async fn discover_local(include_keychain: bool) -> Option<AccountRecord> {
    let mut raw_bytes: Option<Vec<u8>> = None;

    if let Some(home) = dirs::home_dir() {
        let path = home.join(".claude").join(".credentials.json");
        if let Ok(bytes) = std::fs::read(&path) {
            raw_bytes = Some(bytes);
        }
    }

    if raw_bytes.is_none() && include_keychain {
        raw_bytes = read_macos_keychain("Claude Code-credentials").await;
    }

    let bytes = raw_bytes?;
    let val = decode_credential_json(&bytes)?;
    let oauth = val.get("claudeAiOauth")?.as_object()?;
    let access_token = oauth.get("accessToken")?.as_str()?.trim().to_owned();
    if access_token.is_empty() {
        return None;
    }

    let plan = format_claude_plan(
        oauth.get("subscriptionType").and_then(Value::as_str),
        oauth.get("rateLimitTier").and_then(Value::as_str),
    );
    let email = read_local_claude_email();
    let label = email.clone().unwrap_or_else(|| "Claude Code 로컬 계정".into());

    Some(AccountRecord {
        id: "claude-local-default".into(),
        provider: ProviderKind::Claude,
        source: AccountSource::LocalAuto,
        label,
        email,
        plan,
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
            refresh_token: None,
            id_token: None,
            external_account_id: None,
            expires_at: None,
            project_id: None,
        }),
    })
}

async fn read_macos_keychain(service: &str) -> Option<Vec<u8>> {
    let mut cmd = Command::new("/usr/bin/security");
    cmd.args(["find-generic-password", "-s", service, "-w"])
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .ok()?
        .ok()?;

    if out.status.success() && !out.stdout.is_empty() {
        Some(out.stdout)
    } else {
        None
    }
}

pub fn format_claude_plan(sub_type: Option<&str>, tier: Option<&str>) -> Option<String> {
    let raw = sub_type?.trim();
    if raw.is_empty() {
        return None;
    }
    let clean = raw.strip_prefix("claude_").unwrap_or(raw);
    let mut plan: String = clean
        .split(['_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().to_string() + &c.as_str().to_lowercase(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    if let Some(t) = tier {
        if let Some(mult) = t.split('_').find(|p| {
            p.strip_suffix('x')
                .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        }) {
            plan.push(' ');
            plan.push_str(mult);
        }
    }
    Some(plan)
}

fn read_local_credentials_file_token() -> Option<String> {
    let home = dirs::home_dir()?;
    let path = home.join(".claude/.credentials.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.pointer("/claudeAiOauth/accessToken")
        .or_else(|| val.get("accessToken"))
        .or_else(|| val.get("access_token"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

pub async fn sync(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    if account.source == AccountSource::LocalAuto {
        // Pull fresh token rotated by Claude Code CLI in ~/.claude/.credentials.json if present
        if let Some(live_tok) = read_local_credentials_file_token() {
            if let Some(creds) = account.credentials.as_mut() {
                creds.access_token = Some(live_tok);
            } else {
                account.credentials = Some(AccountCredentials {
                    access_token: Some(live_tok),
                    refresh_token: None,
                    id_token: None,
                    external_account_id: None,
                    expires_at: None,
                    project_id: None,
                });
            }
        }
    } else if account.source == AccountSource::OAuth {
        let needs_refresh = account
            .credentials
            .as_ref()
            .and_then(|c| c.expires_at)
            .is_some_and(|exp| exp <= Utc::now().timestamp() + 120);
        if needs_refresh {
            refresh_oauth_token(client, account).await?;
        }
    }

    let token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .ok_or_else(|| "Claude OAuth 토큰이 없습니다".to_owned())?;

    let usage_res = fetch_usage(client, &token).await;
    let usage_val = match usage_res {
        Ok(v) => v,
        Err(e) if e.contains("401") && account.source == AccountSource::OAuth => {
            refresh_oauth_token(client, account).await?;
            let fresh = account
                .credentials
                .as_ref()
                .and_then(|c| c.access_token.clone())
                .unwrap();
            fetch_usage(client, &fresh).await?
        }
        Err(e) if e.contains("401") && account.source == AccountSource::LocalAuto => {
            // Re-check local credentials file on 401 in case Claude Code just refreshed it
            if let Some(fresh) = read_local_credentials_file_token().filter(|t| t != &token) {
                if let Some(creds) = account.credentials.as_mut() {
                    creds.access_token = Some(fresh.clone());
                }
                fetch_usage(client, &fresh).await?
            } else {
                return Err(e);
            }
        }
        Err(e) => return Err(e),
    };

    account.windows = parse_windows(&usage_val)?;
    account.api_banked_resets = parse_cedar_ember_resets(&usage_val);
    if !account.api_banked_resets.is_empty() {
        tracing::info!(
            "Claude cedar_ember detected {} banked reset(s)",
            account.api_banked_resets.len()
        );
    }
    // Parse Claude Extra Usage / Usage Credits (`extra_usage`) if enabled; clear stale balance if disabled
    account.extra_credits_balance = None;
    if let Some(eu) = usage_val.get("extra_usage").and_then(Value::as_object) {
        let enabled = eu.get("is_enabled").and_then(Value::as_bool).unwrap_or(false);
        let used_cents = eu.get("used_credits").and_then(Value::as_f64);
        let limit_cents = eu.get("monthly_limit").and_then(Value::as_f64);
        if enabled {
            if let (Some(used), Some(limit)) = (used_cents, limit_cents) {
                if limit > 0.0 {
                    let rem_usd = ((limit - used).max(0.0)) / 100.0;
                    let used_pct = ((used / limit) * 100.0).clamp(0.0, 100.0);
                    account.extra_credits_balance = Some(rem_usd);
                    account.windows.push(QuotaWindow {
                        id: "claude-extra-usage".into(),
                        label: format!("Extra Usage (${:.2} left)", rem_usd),
                        remaining_percent: Some((100.0 - used_pct).clamp(0.0, 100.0)),
                        used_percent: Some(used_pct),
                        window_seconds: None,
                        resets_at: None,
                        extra_note: Some(format!("${:.2} / ${:.2}", used / 100.0, limit / 100.0)),
                    });
                }
            }
        }
    }

    // Optional profile enrichment
    let active_token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .unwrap_or(token);
    if let Ok(profile) = fetch_profile(client, &active_token).await {
        if let Some(email) = profile
            .pointer("/account/email")
            .or_else(|| profile.pointer("/account/email_address"))
            .and_then(Value::as_str)
        {
            account.email = Some(email.to_owned());
            if matches!(account.label.as_str(), "" | "Claude 로컬 계정" | "Claude Code 로컬 계정") {
                account.label = email.to_owned();
            }
        }
        if let Some(plan) = format_claude_plan(
            profile
                .pointer("/organization/organization_type")
                .and_then(Value::as_str),
            profile
                .pointer("/organization/rate_limit_tier")
                .and_then(Value::as_str),
        ) {
            account.plan = Some(plan);
        }
        if let Some(org_uuid) = profile
            .pointer("/organization/uuid")
            .or_else(|| profile.pointer("/organization/id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(creds) = account.credentials.as_mut() {
                creds.external_account_id = Some(org_uuid.to_owned());
            }
        }
        apply_profile_billing(&profile, account);
    }

    Ok(())
}

/// Infers Claude's monthly Stripe billing anchor day and active status from `/api/oauth/profile`
/// (`organization.subscription_created_at` & `subscription_status`). Never overwrites manual edits.
fn apply_profile_billing(profile: &Value, account: &mut AccountRecord) {
    if account.billing.renewal_source.as_deref() == Some("manual") {
        return;
    }
    let Some(org) = profile.get("organization").and_then(Value::as_object) else {
        return;
    };
    let status = org
        .get("subscription_status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(created_str) = org.get("subscription_created_at").and_then(Value::as_str) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(created_str) {
            let local_dt = dt.with_timezone(&Local);
            account.billing.renewal_day = Some(local_dt.day() as u8);
            account.billing.next_renewal_date = None;
            account.billing.renewal_source = Some("api_anchor".into());
            if let Some(ref st) = status {
                account.billing.auto_renew = st == "active" || st == "trialing";
            }
        }
    }
}

/// Redeem a Claude `cedar_ember` Banked Reset credit via Anthropic's reset_rate_limits endpoint.
pub async fn consume_reset_credit(
    client: &Client,
    account: &mut AccountRecord,
    credit_id: &str,
) -> Result<String, String> {
    let grant_id = account
        .api_banked_resets
        .iter()
        .find(|b| b.id == credit_id)
        .and_then(|b| b.grant_id.clone())
        .ok_or_else(|| "해당 Claude 리셋권(grant_id)을 찾을 수 없습니다".to_owned())?;

    if account.source == AccountSource::OAuth {
        let needs_refresh = account
            .credentials
            .as_ref()
            .and_then(|c| c.expires_at)
            .is_some_and(|exp| exp <= Utc::now().timestamp() + 120);
        if needs_refresh {
            refresh_oauth_token(client, account).await?;
        }
    }

    let token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Claude OAuth 토큰이 없습니다".to_owned())?;

    let mut org_uuid = account
        .credentials
        .as_ref()
        .and_then(|c| c.external_account_id.clone())
        .filter(|s| !s.is_empty());

    if org_uuid.is_none() {
        if let Ok(profile) = fetch_profile(client, &token).await {
            if let Some(u) = profile
                .pointer("/organization/uuid")
                .or_else(|| profile.pointer("/organization/id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                org_uuid = Some(u.to_owned());
                if let Some(creds) = account.credentials.as_mut() {
                    creds.external_account_id = Some(u.to_owned());
                }
            }
        }
    }

    let org_uuid = org_uuid.ok_or_else(|| {
        "Claude Organization UUID를 확인하지 못했습니다. 계정을 한 번 새로고침한 뒤 다시 시도해 주세요."
            .to_owned()
    })?;

    let url = format!("https://api.anthropic.com/api/organizations/{org_uuid}/reset_rate_limits");
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", USER_AGENT)
        .json(&json!({
            "program": "cedar_ember",
            "grant_id": grant_id,
            "request_id": uuid::Uuid::new_v4().to_string(),
        }))
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| super::format_network_error("Claude 리셋권 발동", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Claude 리셋권 발동 거부 (HTTP {})", resp.status()));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Claude 리셋권 응답 파싱 실패: {e}"))?;
    let outcome = body
        .get("result")
        .and_then(Value::as_str)
        .unwrap_or("unknown");

    match outcome {
        "reset" => Ok("Claude Banked Reset 발동 완료! 한도가 초기화되었습니다.".into()),
        "not_limited" => Err(
            "현재 한도에 도달하지 않아 발동할 수 없습니다 (5h 또는 주간 한도가 0%일 때 사용 가능)."
                .into(),
        ),
        "already_used" => Err("이미 사용된 리셋권입니다.".into()),
        "cooldown" => Err("리셋 쿨다운 중입니다. 잠시 후 다시 시도해 주세요.".into()),
        "ineligible" => Err("현재 계정/클라이언트 상태에서 이 리셋권을 사용할 수 없습니다.".into()),
        other => Err(format!("예상치 못한 리셋권 응답: {other}")),
    }
}

#[derive(Deserialize)]
struct RefreshResp {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

async fn refresh_oauth_token(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    let rt = account
        .credentials
        .as_ref()
        .and_then(|c| c.refresh_token.clone())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Claude refresh token이 없어 재로그인이 필요합니다".to_owned())?;

    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("Accept", "application/json")
        .json(&json!({
            "grant_type": "refresh_token",
            "client_id": CLAUDE_CLIENT_ID,
            "refresh_token": rt,
        }))
        .send()
        .await
        .map_err(|e| super::format_network_error("Claude 토큰 갱신", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Claude 토큰 갱신 거부 (HTTP {})", resp.status()));
    }
    let body: RefreshResp = resp
        .json()
        .await
        .map_err(|e| format!("Claude 토큰 파싱 오류: {e}"))?;

    if let Some(creds) = account.credentials.as_mut() {
        creds.access_token = Some(body.access_token);
        if let Some(new_rt) = body.refresh_token {
            creds.refresh_token = Some(new_rt);
        }
        creds.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    }
    Ok(())
}

async fn fetch_usage(client: &Client, token: &str) -> Result<Value, String> {
    let resp = client
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| super::format_network_error("Claude", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Claude API HTTP {}", resp.status()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("Claude 응답 파싱 실패: {e}"))
}

async fn fetch_profile(client: &Client, token: &str) -> Result<Value, String> {
    let resp = client
        .get(PROFILE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", USER_AGENT)
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

fn parse_one_window(v: &Value, id: &str, label: &str, secs: u64) -> Option<QuotaWindow> {
    let obj = v.as_object()?;
    let used = obj.get("utilization").and_then(Value::as_f64)?;
    let resets_at = obj
        .get("resets_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));

    Some(QuotaWindow {
        id: id.into(),
        label: label.into(),
        remaining_percent: Some((100.0 - used).clamp(0.0, 100.0)),
        used_percent: Some(used.clamp(0.0, 100.0)),
        window_seconds: Some(secs),
        resets_at,
        extra_note: None,
    })
}

fn parse_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "Claude 사용량 형식이 올바르지 않습니다".to_owned())?;
    let mut windows = Vec::new();
    const FIVE_H: u64 = 5 * 3600;
    const SEVEN_D: u64 = 7 * 86400;

    for (key, label, secs) in [
        ("five_hour", "Session (5h)", FIVE_H),
        ("seven_day", "Weekly (7d)", SEVEN_D),
        ("seven_day_opus", "Opus Weekly", SEVEN_D),
        ("seven_day_sonnet", "Sonnet Weekly", SEVEN_D),
        ("seven_day_oauth_apps", "OAuth Apps Weekly", SEVEN_D),
    ] {
        if let Some(v) = obj.get(key) {
            if let Some(w) = parse_one_window(v, key, label, secs) {
                windows.push(w);
            }
        }
    }

    if let Some(limits) = obj.get("limits").and_then(Value::as_array) {
        for (i, lim) in limits.iter().enumerate() {
            if lim.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
                continue;
            }
            let Some(model) = lim.pointer("/scope/model/display_name").and_then(Value::as_str)
            else {
                continue;
            };
            let Some(used) = lim.get("percent").and_then(Value::as_f64) else {
                continue;
            };
            let resets_at = lim
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc));
            windows.push(QuotaWindow {
                id: format!("claude-limit-{i}"),
                label: format!("{model} Weekly"),
                remaining_percent: Some((100.0 - used).clamp(0.0, 100.0)),
                used_percent: Some(used.clamp(0.0, 100.0)),
                window_seconds: Some(SEVEN_D),
                resets_at,
                extra_note: None,
            });
        }
    }

    Ok(windows)
}

fn parse_cedar_ember_resets(value: &Value) -> Vec<BankedResetCredit> {
    let now = Utc::now();
    let Some(ce) = value.get("cedar_ember").and_then(Value::as_object) else {
        return vec![];
    };
    let Some(grants) = ce.get("grants").and_then(Value::as_array) else {
        return vec![];
    };

    let mut out = Vec::new();
    for (g_idx, grant) in grants.iter().enumerate() {
        if grant.get("paused").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let resets_left = grant
            .get("resets_left")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if resets_left == 0 {
            continue;
        }
        let expires_at = grant
            .get("ends_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        if expires_at.is_some_and(|exp| exp <= now) {
            continue;
        }

        let grant_id = grant
            .get("id")
            .or_else(|| grant.get("grant_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("grant");

        let raw_label = grant
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let clears_summary: Option<String> = grant
            .get("clears")
            .and_then(Value::as_array)
            .map(|arr| {
                let names: Vec<&str> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|k| match k {
                        "five_hour" => "5h",
                        "seven_day" => "Weekly",
                        "seven_day_opus" => "Opus",
                        "seven_day_sonnet" => "Sonnet",
                        "seven_day_overage_included" => "Fable",
                        "seven_day_cowork" => "Cowork",
                        "seven_day_oauth_apps" => "OAuth",
                        other => other,
                    })
                    .collect();
                names.join(" + ")
            })
            .filter(|s| !s.is_empty());

        let base_label = match (raw_label, clears_summary) {
            (Some(lbl), Some(cl)) => format!("[{cl}] {lbl}"),
            (Some(lbl), None) => lbl.to_owned(),
            (None, Some(cl)) => format!("Claude Banked Reset ({cl})"),
            (None, None) => "Claude Banked Reset".to_owned(),
        };

        let usable_now = grant.get("usable_now").and_then(Value::as_bool);
        let use_requires_limit = grant.get("use_requires_limit").and_then(Value::as_bool);

        for i in 0..resets_left.min(20) {
            let label = if resets_left > 1 {
                format!("{base_label} #{}", i + 1)
            } else {
                base_label.clone()
            };
            out.push(BankedResetCredit {
                id: format!("claude-ce-{grant_id}-{g_idx}-{i}"),
                label,
                expires_at,
                source: "claude_api".into(),
                grant_id: Some(grant_id.to_owned()),
                usable_now,
                use_requires_limit,
            });
        }
    }

    out.sort_by_key(|c| c.expires_at);
    out
}

fn find_claude_binary() -> Option<std::path::PathBuf> {
    if let Some(home) = dirs::home_dir() {
        for rel in [
            ".local/bin/claude",
            ".claude/local/claude",
            ".bun/bin/claude",
            ".npm-global/bin/claude",
        ] {
            let p = home.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for abs in ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"] {
        let p = std::path::PathBuf::from(abs);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Sends a minimal 1-token ping to kick off Claude's 5-hour rolling session timer.
///
/// Primary path uses the official first-party `claude` CLI with `--no-session-persistence`,
/// `--disable-slash-commands`, `--tools ""`, and `--model haiku` in `/tmp` so ZERO chat
/// history or project hooks are touched. Falls back to the OAuth Messages API if CLI is absent.
pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    if account.source == AccountSource::OAuth {
        let needs_refresh = account
            .credentials
            .as_ref()
            .and_then(|c| c.expires_at)
            .is_some_and(|exp| exp <= Utc::now().timestamp() + 120);
        if needs_refresh {
            let _ = refresh_oauth_token(client, account).await;
        }
    }

    let oauth_token = account
        .credentials
        .as_ref()
        .and_then(|c| c.access_token.clone())
        .filter(|s| !s.is_empty());

    // 1. Official 1st-party Claude Code CLI (no session history, zero tools, haiku)
    if let Some(bin) = find_claude_binary() {
        let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        let enriched_path = format!(
            "{}/.local/bin:{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            home.display(),
            home.display()
        );
        let mut cmd = Command::new(&bin);
        cmd.args([
            "-p",
            "ok",
            "--model",
            "haiku",
            "--no-session-persistence",
            "--disable-slash-commands",
            "--tools",
            "",
        ])
        .current_dir("/tmp")
        .env("PATH", enriched_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

        // For non-local OAuth accounts, target that specific account via CLAUDE_CODE_OAUTH_TOKEN
        if account.source == AccountSource::OAuth {
            if let Some(ref tok) = oauth_token {
                cmd.env("CLAUDE_CODE_OAUTH_TOKEN", tok);
            }
        }

        if let Ok(Ok(out)) =
            tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await
        {
            if out.status.success() {
                return Ok("Claude CLI (haiku)".into());
            }
        }
    }

    // 2. Direct OAuth Messages API fallback (max_tokens = 1)
    let token = oauth_token.ok_or_else(|| "Claude 인증 토큰 및 CLI를 찾을 수 없습니다".to_owned())?;
    let resp = client
        .post("https://api.anthropic.com/v1/messages")
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", USER_AGENT)
        .json(&json!({
            "model": "claude-haiku-4-5-20251001",
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "ok" }]
        }))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| super::format_network_error("Claude 5h 시동", &e))?;

    if !resp.status().is_success() {
        return Err(format!("Claude 5h 시동 거부 (HTTP {})", resp.status()));
    }
    Ok("Claude API (haiku)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn parses_claude_cedar_ember_grants() {
        let future = (Utc::now() + Duration::days(10)).to_rfc3339();
        let past = (Utc::now() - Duration::days(1)).to_rfc3339();
        let payload = json!({
            "cedar_ember": {
                "eligible": true,
                "grants": [
                    {
                        "id": "grant_a",
                        "label": "Bonus Reset",
                        "resets_total": 2,
                        "resets_left": 2,
                        "ends_at": future,
                        "clears": ["five_hour", "seven_day"],
                        "paused": false
                    },
                    {
                        "id": "grant_paused",
                        "label": "Paused",
                        "resets_left": 1,
                        "ends_at": future,
                        "paused": true
                    },
                    {
                        "id": "grant_expired",
                        "label": "Expired",
                        "resets_left": 1,
                        "ends_at": past,
                        "paused": false
                    }
                ]
            }
        });

        let resets = parse_cedar_ember_resets(&payload);
        assert_eq!(resets.len(), 2);
        assert_eq!(resets[0].source, "claude_api");
        assert!(resets[0].label.contains("Bonus Reset"));
        assert!(resets[0].label.contains("#1"));
        assert!(resets[1].label.contains("#2"));
    }

    #[test]
    fn applies_claude_profile_billing_anchor_and_respects_manual_override() {
        let mut acc = AccountRecord {
            id: "claude-test".into(),
            provider: ProviderKind::Claude,
            source: AccountSource::OAuth,
            label: "test".into(),
            email: None,
            plan: None,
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
        };
        let profile = json!({
            "organization": {
                "subscription_status": "active",
                "subscription_created_at": "2024-08-15T11:05:31.220216Z"
            }
        });
        apply_profile_billing(&profile, &mut acc);
        assert_eq!(acc.billing.renewal_day, Some(15));
        assert!(acc.billing.auto_renew);
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api_anchor"));

        // Manual edit must never be overwritten by sync
        acc.billing.renewal_day = Some(22);
        acc.billing.renewal_source = Some("manual".into());
        apply_profile_billing(&profile, &mut acc);
        assert_eq!(acc.billing.renewal_day, Some(22));
    }
}
