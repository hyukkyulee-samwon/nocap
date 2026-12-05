use crate::models::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Datelike, Local, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, io, path::Path};
use tokio::process::Command;

pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const USER_AGENT: &str = "claude-cli/2.1.282 (external, cli)";

const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
// Serialize nocap's credential snapshots and switches, including the Keychain prompt.
static LOCAL_AUTH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn decode_security_hex(bytes: &[u8]) -> Vec<u8> {
    let raw = bytes.trim_ascii();
    let hex_val = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if !raw.is_empty() && raw.len().is_multiple_of(2) && raw.iter().all(|b| hex_val(*b).is_some()) {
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

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn string_at<'a>(obj: Option<&'a Value>, pointer: &str) -> Option<&'a str> {
    nonempty(obj?.pointer(pointer)?.as_str())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveLocalIdentity {
    pub account_uuid: Option<String>,
    pub org_uuid: Option<String>,
    pub email: Option<String>,
}

fn local_identity_at(path: &Path) -> ActiveLocalIdentity {
    #[derive(Deserialize)]
    struct Config {
        #[serde(rename = "oauthAccount")]
        oauth_account: Option<Value>,
    }
    // Skip deserializing the projects and history on the dashboard path.
    let oauth = fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Config>(&b).ok())
        .and_then(|cfg| cfg.oauth_account);
    let field = |key| string_at(oauth.as_ref(), key).map(str::to_owned);
    ActiveLocalIdentity {
        org_uuid: field("/organizationUuid"),
        email: field("/emailAddress"),
        account_uuid: field("/accountUuid"),
    }
}

fn read_active_local_identity_from_path(path: &Path) -> (Option<String>, Option<String>) {
    let identity = local_identity_at(path);
    (identity.org_uuid, identity.email)
}

fn local_config_path(home: &Path) -> std::path::PathBuf {
    let primary = home.join(".claude.json");
    // A logged-out or unreadable primary config must not resurrect a stale legacy identity.
    if matches!(primary.try_exists(), Ok(false)) {
        home.join(".claude/.claude.json")
    } else {
        primary
    }
}

/// Reads only local identity metadata, including on Keychain-backed installations.
pub fn read_active_local_identity() -> (Option<String>, Option<String>) {
    dirs::home_dir()
        .map(|home| read_active_local_identity_from_path(&local_config_path(&home)))
        .unwrap_or_default()
}

/// Reads the CLI account UUID along with its organization and email from local config.
pub fn read_active_local_full_identity() -> ActiveLocalIdentity {
    dirs::home_dir()
        .map(|home| local_identity_at(&local_config_path(&home)))
        .unwrap_or_default()
}

const MILLISECOND_THRESHOLD: i64 = 10_000_000_000;

fn credentials_from_oauth(
    oauth: &Value,
    identity: &ActiveLocalIdentity,
) -> Option<AccountCredentials> {
    let token = string_at(Some(oauth), "/accessToken")?;
    let org = string_at(Some(oauth), "/organizationUuid");
    if oauth_identity_conflicts(
        oauth,
        identity.org_uuid.as_deref(),
        identity.account_uuid.as_deref(),
    ) {
        return None;
    }
    Some(AccountCredentials {
        access_token: Some(token.into()),
        refresh_token: string_at(Some(oauth), "/refreshToken").map(str::to_owned),
        id_token: None,
        external_account_id: org.or(identity.org_uuid.as_deref()).map(str::to_owned),
        expires_at: oauth["expiresAt"].as_i64().map(|t| {
            if t > MILLISECOND_THRESHOLD {
                t / 1000
            } else {
                t
            }
        }),
        project_id: None,
    })
}

fn oauth_identity_conflicts(oauth: &Value, org: Option<&str>, uuid: Option<&str>) -> bool {
    string_at(Some(oauth), "/organizationUuid")
        .zip(org)
        .is_some_and(|(a, b)| a != b)
        || string_at(Some(oauth), "/accountUuid")
            .zip(uuid)
            .is_some_and(|(a, b)| a != b)
}

fn oauth_conflicts_with_account(oauth: &Value, account: &AccountRecord) -> bool {
    let uuid = account_uuid(account, None).filter(|id| uuid::Uuid::try_parse(id).is_ok());
    oauth_identity_conflicts(oauth, organization_uuid(account, None), uuid)
}

async fn local_keychain_credentials(include_keychain: bool) -> Option<Vec<u8>> {
    if include_keychain && cfg!(target_os = "macos") {
        read_macos_keychain(KEYCHAIN_SERVICE).await
    } else {
        None
    }
}

async fn read_file_or_keychain<T>(
    home: &Path,
    keychain: impl Future<Output = Option<Vec<u8>>>,
    decode: impl Fn(&[u8]) -> Option<T>,
) -> Option<T> {
    match fs::read(home.join(".claude/.credentials.json"))
        .ok()
        .as_deref()
        .and_then(&decode)
    {
        Some(value) => Some(value),
        None => decode(&keychain.await?),
    }
}

async fn local_login(
    include_keychain: bool,
) -> Option<(AccountCredentials, Option<String>, Option<String>)> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir()?;
    #[cfg(unix)]
    let _lock = shared_home_lock(&home)?;
    local_login_in(&home, local_keychain_credentials(include_keychain)).await
}

async fn local_login_in(
    home: &Path,
    keychain: impl Future<Output = Option<Vec<u8>>>,
) -> Option<(AccountCredentials, Option<String>, Option<String>)> {
    let identity = local_identity_at(&local_config_path(home));
    let decode = |bytes: &[u8]| {
        let payload = decode_credential_json(bytes)?;
        let oauth = payload.get("claudeAiOauth")?;
        let creds = credentials_from_oauth(oauth, &identity)?;
        let plan = format_claude_plan(
            string_at(Some(oauth), "/subscriptionType"),
            string_at(Some(oauth), "/rateLimitTier"),
        );
        Some((creds, plan))
    };
    let (credentials, plan) = read_file_or_keychain(home, keychain, decode).await?;
    if identity != local_identity_at(&local_config_path(home)) {
        return None;
    }
    Some((credentials, identity.email, plan))
}

/// Snapshot the CLI login, including tokens rotated since the last vault refresh.
pub async fn read_local_auth_credentials() -> Option<(AccountCredentials, Option<String>)> {
    let (credentials, email, _) = local_login(true).await?;
    Some((credentials, email))
}

pub async fn discover_local(include_keychain: bool) -> Option<AccountRecord> {
    let (credentials, email, plan) = local_login(include_keychain).await?;
    let label = email
        .clone()
        .unwrap_or_else(|| "Claude Code 로컬 계정".into());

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
        credentials: Some(credentials),
    })
}

async fn read_macos_keychain(service: &str) -> Option<Vec<u8>> {
    find_keychain_item(&["-s", service, "-w"])
        .await
        .ok()
        .flatten()
}

async fn find_keychain_item(args: &[&str]) -> Result<Option<Vec<u8>>, String> {
    let mut cmd = Command::new("/usr/bin/security");
    cmd.arg("find-generic-password")
        .args(args)
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "Claude Keychain 읽기 시간 초과")?
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(Some(out.stdout))
    } else if out.status.code() == Some(44) {
        // errSecItemNotFound (-25300)
        Ok(None)
    } else {
        Err(format!("Claude Keychain 읽기 실패 ({})", out.status))
    }
}

/// Optional profile enrichment for the login being activated.
pub async fn fetch_profile_for_account(client: &Client, account: &AccountRecord) -> Option<Value> {
    fetch_profile(client, access_token(account).ok()?).await.ok()
}

fn infer_claude_subscription_and_tier(
    plan: Option<&str>,
    profile: Option<&Value>,
) -> (Option<String>, Option<String>) {
    let plan = plan.unwrap_or_default().trim().to_ascii_lowercase();
    let subscription = string_at(profile, "/organization/organization_type")
        .map(|s| s.strip_prefix("claude_").unwrap_or(s))
        .or_else(|| {
            plan.split_whitespace()
                .next()
                .map(|w| if w == "ultra" { "max" } else { w })
        });
    let tier =
        string_at(profile, "/organization/rate_limit_tier").or_else(|| match subscription? {
            "max" if plan == "ultra" || plan.split_whitespace().any(|w| w == "20x") => {
                Some("default_claude_max_20x")
            }
            "max" if plan.split_whitespace().any(|w| w == "5x") => Some("default_claude_max_5x"),
            "pro" => Some("default_claude_ai"),
            _ => None,
        });
    (subscription.map(str::to_owned), tier.map(str::to_owned))
}

fn account_uuid<'a>(account: &'a AccountRecord, profile: Option<&'a Value>) -> Option<&'a str> {
    string_at(profile, "/account/uuid")
        .or_else(|| nonempty(account.id.strip_prefix("claude-oauth-")))
}

fn organization_uuid<'a>(
    account: &'a AccountRecord,
    profile: Option<&'a Value>,
) -> Option<&'a str> {
    string_at(profile, "/organization/uuid")
        .or_else(|| nonempty(account.credentials.as_ref()?.external_account_id.as_deref()))
}

fn build_oauth_credentials(
    account: &AccountRecord,
    profile: Option<&Value>,
) -> Result<Value, String> {
    let creds = account
        .credentials
        .as_ref()
        .ok_or("Claude 계정에 저장된 인증 정보가 없습니다")?;
    let access =
        nonempty(creds.access_token.as_deref()).ok_or("Access token이 없어 전환할 수 없습니다")?;
    let expiry = creds
        .expires_at
        .unwrap_or_else(|| Utc::now().timestamp() + 28_800);
    let expiry_ms = if expiry > MILLISECOND_THRESHOLD {
        expiry
    } else {
        expiry
            .checked_mul(1000)
            .ok_or("Claude 토큰 만료 시간 오류")?
    };
    let (subscription, tier) = infer_claude_subscription_and_tier(account.plan.as_deref(), profile);
    Ok(json!({
        "accessToken": access,
        "refreshToken": nonempty(creds.refresh_token.as_deref()).unwrap_or_default(),
        "expiresAt": expiry_ms,
        "scopes": ["user:file_upload", "user:inference", "user:mcp_servers", "user:profile", "user:sessions:claude_code"],
        "subscriptionType": subscription,
        "subscriptionTypeSource": "sign_in",
        "rateLimitTier": tier,
        "accountUuid": account_uuid(account, profile),
        "organizationUuid": organization_uuid(account, profile),
    }))
}

fn merge_credentials_payload(existing: Option<&Value>, oauth_obj: Value) -> Value {
    let mut merged = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    merged.insert("claudeAiOauth".into(), oauth_obj);
    Value::Object(merged)
}

fn build_oauth_account_json(
    account: &AccountRecord,
    profile: Option<&Value>,
    existing_oauth: Option<&Value>,
) -> Value {
    let now = Utc::now();
    let fetched_at = match existing_oauth.and_then(|v| v.get("profileFetchedAt")) {
        Some(Value::Number(_)) => json!(now.timestamp_millis()),
        Some(Value::String(s)) if s.parse::<i64>().is_ok() => {
            json!(now.timestamp_millis().to_string())
        }
        _ => json!(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    };
    let email = string_at(profile, "/account/email")
        .or_else(|| string_at(profile, "/account/email_address"))
        .or_else(|| nonempty(account.email.as_deref()));
    let tier = string_at(profile, "/organization/rate_limit_tier");
    let mut result = json!({
        "profileFetchedAt": fetched_at,
        "hasExtraUsageEnabled": profile.and_then(|v| v.pointer("/organization/has_extra_usage_enabled"))
            .and_then(Value::as_bool).unwrap_or(account.extra_credits_balance.is_some()),
        "organizationRole": string_at(profile, "/organization/organization_role")
            .or_else(|| string_at(existing_oauth, "/organizationRole")).unwrap_or("admin"),
    });
    for (key, value) in [
        ("emailAddress", email),
        ("accountUuid", account_uuid(account, profile)),
        ("displayName", string_at(profile, "/account/display_name")),
        ("fullName", string_at(profile, "/account/full_name")),
        ("organizationUuid", organization_uuid(account, profile)),
        ("organizationName", string_at(profile, "/organization/name")),
        (
            "organizationType",
            string_at(profile, "/organization/organization_type"),
        ),
        ("organizationRateLimitTier", tier),
        ("userRateLimitTier", tier),
        (
            "billingType",
            string_at(profile, "/organization/billing_type"),
        ),
        (
            "subscriptionCreatedAt",
            string_at(profile, "/organization/subscription_created_at"),
        ),
    ] {
        if let Some(value) = value {
            result[key] = json!(value);
        }
    }
    result
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} 읽기 실패: {e}", path.display())),
    }
}

fn atomic_write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let temp = path.with_extension(format!("nocap.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn write_with_backup(path: &Path, previous: Option<&[u8]>, bytes: &[u8]) -> Result<(), String> {
    if let Some(previous) = previous {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".nocap.bak");
        atomic_write_private(Path::new(&backup), previous)
            .map_err(|e| format!("{} 백업 실패: {e}", path.display()))?;
    }
    atomic_write_private(path, bytes).map_err(|e| format!("{} 교체 실패: {e}", path.display()))
}

fn config_object(bytes: Option<&[u8]>) -> Result<Value, String> {
    match bytes {
        None => Ok(json!({})),
        Some(b) => serde_json::from_slice::<Value>(b)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| "기존 Claude 설정 JSON을 읽을 수 없습니다".into()),
    }
}

fn update_claude_json_file(path: &Path, oauth_account: Value) -> Result<(), String> {
    let previous = read_optional_file(path)?;
    let mut config = config_object(previous.as_deref())?;
    config["oauthAccount"] = oauth_account;
    write_with_backup(
        path,
        previous.as_deref(),
        &serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())?,
    )
}

fn existing_credentials(bytes: Option<&[u8]>) -> Result<Option<Value>, String> {
    bytes
        .map(|b| {
            decode_credential_json(b)
                .filter(Value::is_object)
                .ok_or_else(|| "기존 Claude 자격 증명 JSON을 읽을 수 없습니다".to_owned())
        })
        .transpose()
}

#[cfg(any(target_os = "macos", test))]
fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(encoded, "{byte:02x}").expect("writing to String");
    }
    encoded
}

#[cfg(any(target_os = "macos", test))]
fn keychain_account(metadata: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(metadata)
        .ok()?
        .lines()
        .find_map(|l| l.trim().strip_prefix("\"acct\"<blob>="))?
        .trim();
    if let Some(raw) = value.strip_prefix("0x") {
        let hex = raw.split_whitespace().next()?;
        let hex = hex.as_bytes();
        if !hex.len().is_multiple_of(2) {
            return None;
        }
        let bytes = hex
            .chunks_exact(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
            .collect::<Option<Vec<_>>>()?;
        return String::from_utf8(bytes).ok();
    }
    Some(value.strip_prefix('"')?.strip_suffix('"')?.to_owned())
}

#[cfg(any(target_os = "macos", test))]
fn keychain_write_command() -> Command {
    use std::process::Stdio;
    let mut cmd = Command::new("/usr/bin/security");
    cmd.arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

#[cfg(any(target_os = "macos", test))]
fn keychain_write_line(acct: &str, payload: &Value) -> Result<String, String> {
    if acct.chars().any(char::is_control) || acct.is_empty() {
        return Err("Keychain 계정 이름 형식 오류".into());
    }
    let escaped = acct.replace('\\', "\\\\").replace('"', "\\\"");
    let compact = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let hex = encode_hex(compact.as_bytes());
    let line =
        format!("add-generic-password -U -a \"{escaped}\" -s \"{KEYCHAIN_SERVICE}\" -X {hex}\n");
    // Apple's interactive security tool uses a 4096-byte input buffer, including its terminator.
    if line.len() >= 4096 {
        return Err("Claude Keychain 데이터가 security -i 명령 한도를 초과합니다".into());
    }
    Ok(line)
}

#[cfg(target_os = "macos")]
enum KeychainUndo {
    Restore(String),
    RemoveCreatedItem(String),
}

#[cfg(target_os = "macos")]
impl KeychainUndo {
    async fn apply(self) -> Result<(), String> {
        match self {
            Self::Restore(line) => write_keychain(line).await,
            Self::RemoveCreatedItem(account) => {
                let mut cmd = Command::new("/usr/bin/security");
                cmd.args([
                    "delete-generic-password",
                    "-s",
                    KEYCHAIN_SERVICE,
                    "-a",
                    &account,
                ])
                .kill_on_drop(true);
                let out = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
                    .await
                    .map_err(|_| "Claude Keychain 복구 시간 초과")?
                    .map_err(|e| e.to_string())?;
                if out.status.success() || out.status.code() == Some(44) {
                    Ok(())
                } else {
                    Err(format!("Claude Keychain 복구 실패 ({})", out.status))
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn existing_keychain_item() -> Result<(String, Option<Value>), String> {
    let metadata = find_keychain_item(&["-s", KEYCHAIN_SERVICE]).await?;
    let account = match &metadata {
        Some(bytes) => {
            keychain_account(bytes).ok_or("기존 Claude Keychain 계정을 확인할 수 없습니다")?
        }
        None => std::env::var("USER")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "claude".into()),
    };
    let current = find_keychain_item(&["-s", KEYCHAIN_SERVICE, "-a", &account, "-w"]).await?;
    if metadata.is_some() && current.is_none() {
        return Err("기존 Claude Keychain 계정을 확인할 수 없습니다".into());
    }
    Ok((account, existing_credentials(current.as_deref())?))
}

#[cfg(target_os = "macos")]
async fn prepare_keychain_write(
    home: &Path,
    oauth: &Value,
) -> Result<(String, KeychainUndo), String> {
    let (account, previous) = existing_keychain_item().await?;
    let seed = if previous.is_none() {
        existing_credentials(
            read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref(),
        )?
    } else {
        None
    };
    let next = keychain_write_line(
        &account,
        &merge_credentials_payload(previous.as_ref().or(seed.as_ref()), oauth.clone()),
    )?;
    let undo = match previous {
        Some(old) => KeychainUndo::Restore(keychain_write_line(&account, &old)?),
        None => KeychainUndo::RemoveCreatedItem(account),
    };
    Ok((next, undo))
}

#[cfg(target_os = "macos")]
async fn write_keychain(line: String) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut child = keychain_write_command()
        .spawn()
        .map_err(|e| e.to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(20), async move {
        let mut input = child.stdin.take().ok_or("Keychain stdin 오류")?;
        input
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        drop(input);
        let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
        // Diagnostics can echo command input. Only report the exit status.
        if !out.status.success() || !out.stderr.trim_ascii().is_empty() {
            return Err(format!("Claude Keychain 쓰기 실패 ({})", out.status));
        }
        Ok(())
    })
    .await
    .map_err(|_| "Claude Keychain 쓰기 시간 초과")?
}

// A failed later write must not leave an earlier file pointing at another login.
// Refuse to roll back over a newer CLI edit.
fn restore_file(path: &Path, original: Option<&[u8]>, installed: &Value) -> Result<(), String> {
    let current = read_optional_file(path)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if current.as_ref() != Some(installed) {
        return Err(format!("{} 변경 감지, 복구 실패", path.display()));
    }
    match original {
        Some(bytes) => atomic_write_private(path, bytes),
        None => fs::remove_file(path),
    }
    .map_err(|e| format!("{} 복구 실패: {e}", path.display()))
}

async fn switch_local_files(
    home: &Path,
    account: &AccountRecord,
    profile: Option<&Value>,
    oauth: Value,
    write_missing_credentials: bool,
    keychain: impl Future<Output = Result<(), String>>,
    undo_keychain: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    let config_path = home.join(".claude.json");
    let config = config_object(read_optional_file(&config_path)?.as_deref())?;
    let identity = build_oauth_account_json(account, profile, config.get("oauthAccount"));

    let credential_dir = home.join(".claude");
    let path = credential_dir.join(".credentials.json");
    let previous = read_optional_file(&path)?;
    let update_disk = previous.is_some() || write_missing_credentials;
    let existing = existing_credentials(previous.as_deref())?;
    let merged = merge_credentials_payload(existing.as_ref(), oauth);
    let bytes = serde_json::to_vec(&merged).map_err(|e| e.to_string())?;
    if update_disk {
        fs::create_dir_all(&credential_dir).map_err(|e| e.to_string())?;
    }

    // A Keychain prompt can take seconds. Publish the active identity last, after both
    // credential stores are ready. Re-read the config to retain intervening CLI settings.
    keychain.await?;
    let publish = || {
        if read_optional_file(&path)? != previous {
            return Err("전환 중 Claude 자격 증명이 변경되었습니다".into());
        }
        if update_disk {
            write_with_backup(&path, previous.as_deref(), &bytes)?;
        }
        if let Err(error) = update_claude_json_file(&config_path, identity) {
            if update_disk && let Err(e) = restore_file(&path, previous.as_deref(), &merged) {
                return Err(format!("{error} ({e})"));
            }
            return Err(error);
        }
        Ok(())
    };
    if let Err(error) = publish() {
        undo_keychain.await.map_err(|e| format!("{error} ({e})"))?;
        return Err(error);
    }
    Ok(())
}

// Coordinate separate nocap processes without leaving a lock file containing account data.
#[cfg(unix)]
fn shared_home_lock(home: &Path) -> Option<fs::File> {
    let lock = fs::File::open(home).ok()?;
    lock.try_lock_shared().ok()?;
    Some(lock)
}

#[cfg(unix)]
fn exclusive_home_lock(home: &Path) -> Result<fs::File, String> {
    let lock = fs::File::open(home).map_err(|e| e.to_string())?;
    lock.try_lock()
        .map_err(|e| format!("Claude 로컬 계정 잠금 실패: {e}"))?;
    Ok(lock)
}

/// Switch the CLI login, backing up each existing file and publishing its identity last.
pub async fn activate_local_account(
    account: &AccountRecord,
    profile: Option<&Value>,
) -> Result<Option<String>, String> {
    let oauth = build_oauth_credentials(account, profile)?;
    let home = dirs::home_dir().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let account = account.clone();
    let profile = profile.cloned();
    // Finish the switch or rollback even if the initiating HTTP request is cancelled.
    tokio::spawn(async move {
        let _guard = LOCAL_AUTH.lock().await;
        #[cfg(unix)]
        let _lock = exclusive_home_lock(&home)?;
        #[cfg(target_os = "macos")]
        let (write, undo) = {
            let (line, undo) = prepare_keychain_write(&home, &oauth).await?;
            (write_keychain(line), undo.apply())
        };
        #[cfg(not(target_os = "macos"))]
        let (write, undo) = (std::future::ready(Ok(())), std::future::ready(Ok(())));
        switch_local_files(
            &home,
            &account,
            profile.as_ref(),
            oauth,
            !cfg!(target_os = "macos"),
            write,
            undo,
        )
        .await
    })
    .await
    .map_err(|_| "Claude 계정 전환 작업이 중단되었습니다")??;
    Ok(Some(
        "새 Claude Code 세션에 즉시 적용 · 실행 중인 세션은 재시작 필요".into(),
    ))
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

/// Explicit UUID conflicts take precedence over an organization or email match.
pub fn matches_active_local_identity(
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> bool {
    let org = nonempty(
        account
            .credentials
            .as_ref()
            .and_then(|c| c.external_account_id.as_deref()),
    );
    let orgs = org.zip(nonempty(active.org_uuid.as_deref()));
    if orgs.is_some_and(|(a, b)| a != b) {
        return false;
    }

    let saved_uuid = account
        .id
        .strip_prefix("claude-oauth-")
        .and_then(|id| uuid::Uuid::try_parse(id).ok());
    if let Some((saved, local)) = saved_uuid.zip(nonempty(active.account_uuid.as_deref())) {
        return uuid::Uuid::try_parse(local).ok() == Some(saved);
    }

    match nonempty(account.email.as_deref()).zip(nonempty(active.email.as_deref())) {
        Some((saved, local)) => saved.eq_ignore_ascii_case(local),
        None => orgs.is_some(),
    }
}

fn adopt_live_local_credentials(
    account: &mut AccountRecord,
    identity: &ActiveLocalIdentity,
    mut live: AccountCredentials,
    force_adopt_different_refresh: bool,
) -> Option<String> {
    if !matches_active_local_identity(account, identity) {
        return None;
    }
    let token = nonempty(live.access_token.as_deref())?.to_owned();
    let live_org = nonempty(live.external_account_id.as_deref());
    if live_org
        .zip(nonempty(identity.org_uuid.as_deref()))
        .is_some_and(|(a, b)| a != b)
    {
        return None;
    }
    if let Some(saved) = &account.credentials {
        let saved_org = nonempty(saved.external_account_id.as_deref());
        if live_org.zip(saved_org).is_some_and(|(a, b)| a != b) {
            return None;
        }
        let live_refresh = nonempty(live.refresh_token.as_deref());
        let saved_refresh = nonempty(saved.refresh_token.as_deref());
        let different_rotation = (live_refresh.is_some() && live_refresh != saved_refresh)
            || Some(token.as_str()) != nonempty(saved.access_token.as_deref());
        let older_and_expired = live
            .expires_at
            .zip(saved.expires_at)
            .is_some_and(|(local, vault)| local < vault && local <= Utc::now().timestamp() + 120);
        if older_and_expired && !(force_adopt_different_refresh && different_rotation) {
            return None;
        }
        live.refresh_token = live_refresh.or(saved_refresh).map(str::to_owned);
        live.external_account_id = live_org.or(saved_org).map(str::to_owned);
    }
    account.credentials = Some(live);
    Some(token)
}

async fn pull_matching_local_credentials(
    home: &Path,
    account: &mut AccountRecord,
    force_adopt_different_refresh: bool,
    keychain: impl Future<Output = Option<Vec<u8>>>,
) -> Option<String> {
    let identity = local_identity_at(&local_config_path(home));
    if !matches!(
        account.source,
        AccountSource::LocalAuto | AccountSource::OAuth
    ) || !matches_active_local_identity(account, &identity)
    {
        return None;
    }
    let live = read_file_or_keychain(home, keychain, |bytes| {
        let mut value = decode_credential_json(bytes)?;
        // Older file-only installations used a flat accessToken / access_token.
        if value.get("claudeAiOauth").is_none() && value.get("accessToken").is_none() {
            let token = string_at(Some(&value), "/access_token")?.to_owned();
            value["accessToken"] = json!(token);
        }
        let oauth = value.get("claudeAiOauth").unwrap_or(&value);
        if oauth_conflicts_with_account(oauth, account) {
            return None;
        }
        credentials_from_oauth(oauth, &identity)
    })
    .await?;
    if identity != local_identity_at(&local_config_path(home)) {
        return None;
    }
    adopt_live_local_credentials(account, &identity, live, force_adopt_different_refresh)
}

async fn pull_active_local_credentials(
    account: &mut AccountRecord,
    include_keychain: bool,
    adopt_on_refresh_failure: bool,
) -> Option<String> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir()?;
    #[cfg(unix)]
    let _lock = shared_home_lock(&home)?;
    pull_matching_local_credentials(
        &home,
        account,
        adopt_on_refresh_failure,
        local_keychain_credentials(include_keychain),
    )
    .await
}

fn patch_existing_oauth_tokens(
    existing: Option<Value>,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> Result<Value, String> {
    let Some(mut payload) = existing else {
        return Ok(json!({"claudeAiOauth": build_oauth_credentials(account, None)?}));
    };
    let root = payload
        .as_object_mut()
        .ok_or("Claude 자격 증명 JSON 형식 오류")?;
    let oauth = root.entry("claudeAiOauth").or_insert_with(|| json!({}));
    if !oauth.is_object() {
        return Err("Claude OAuth 자격 증명 JSON 형식 오류".into());
    }
    if oauth_identity_conflicts(
        oauth,
        active.org_uuid.as_deref(),
        active.account_uuid.as_deref(),
    ) || oauth_conflicts_with_account(oauth, account) {
        return Err("Claude 로컬 자격 증명의 계정이 일치하지 않습니다".into());
    }
    let creds = account
        .credentials
        .as_ref()
        .ok_or("Claude OAuth 자격 증명이 없습니다")?;
    let expiry_ms = creds
        .expires_at
        .and_then(|sec| sec.checked_mul(1000))
        .ok_or("Claude 토큰 만료 시간 오류")?;
    oauth["accessToken"] = json!(access_token(account)?);
    if let Some(refresh) = nonempty(creds.refresh_token.as_deref()) {
        oauth["refreshToken"] = json!(refresh);
    }
    oauth["expiresAt"] = json!(expiry_ms);
    Ok(payload)
}

fn mirror_file_tokens(
    home: &Path,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
    create_missing: bool,
) -> Result<(), String> {
    let dir = home.join(".claude");
    let path = dir.join(".credentials.json");
    let previous = read_optional_file(&path)?;
    if previous.is_none() && !create_missing {
        return Ok(());
    }
    let existing = existing_credentials(previous.as_deref())?;
    let payload = patch_existing_oauth_tokens(existing, account, active)?;
    if local_identity_at(&local_config_path(home)) == *active {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        atomic_write_private(
            &path,
            &serde_json::to_vec(&payload).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn mirror_keychain_tokens(
    home: &Path,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> Result<(), String> {
    let (item, existing) = existing_keychain_item().await?;
    let seed = match existing {
        Some(value) => Some(value),
        None => existing_credentials(
            read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref(),
        )?,
    };
    let payload = patch_existing_oauth_tokens(seed, account, active)?;
    // The CLI can switch identities while security is waiting for a Keychain prompt.
    if local_identity_at(&local_config_path(home)) == *active {
        write_keychain(keychain_write_line(&item, &payload)?).await?;
    }
    Ok(())
}

async fn mirror_refreshed_tokens_to_local(account: &AccountRecord) {
    let active = read_active_local_full_identity();
    if !matches_active_local_identity(account, &active) {
        return;
    }
    let Some(home) = dirs::home_dir() else { return };
    let _guard = LOCAL_AUTH.lock().await;
    #[cfg(unix)]
    let _lock = match exclusive_home_lock(&home) {
        Ok(lock) => lock,
        Err(error) => {
            tracing::warn!(%error, "Claude 로컬 토큰 동기화 실패");
            return;
        }
    };
    if local_identity_at(&local_config_path(&home)) != active {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = mirror_keychain_tokens(&home, account, &active).await {
        tracing::warn!(%error, "Claude Keychain 토큰 동기화 실패");
    }
    if let Err(error) = mirror_file_tokens(&home, account, &active, !cfg!(target_os = "macos")) {
        tracing::warn!(%error, "Claude 자격 증명 파일 동기화 실패");
    }
}

fn can_refresh_account(account: &AccountRecord) -> bool {
    account.source == AccountSource::OAuth
        || (account.source == AccountSource::LocalAuto
            && nonempty(
                account
                    .credentials
                    .as_ref()
                    .and_then(|c| c.refresh_token.as_deref()),
            )
            .is_some())
}

fn refresh_due(account: &AccountRecord, now: i64) -> bool {
    can_refresh_account(account)
        && account
            .credentials
            .as_ref()
            .and_then(|c| c.expires_at)
            .is_some_and(|expires| expires <= now + 120)
}

fn access_token(account: &AccountRecord) -> Result<&str, String> {
    nonempty(
        account
            .credentials
            .as_ref()
            .and_then(|c| c.access_token.as_deref()),
    )
    .ok_or_else(|| "Claude OAuth 토큰이 없습니다".into())
}

pub async fn sync(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    if account.source == AccountSource::LocalAuto {
        pull_active_local_credentials(account, false, false).await;
    }
    if refresh_due(account, Utc::now().timestamp()) {
        refresh_oauth_token_with_local_sync(client, account).await?;
    }

    let token = access_token(account)?.to_owned();
    let mut usage = fetch_usage(client, &token).await?;
    if usage.is_none() {
        // The CLI may have rotated the selected account while the usage request was in flight.
        if let Some(fresh) = pull_active_local_credentials(account, true, true)
            .await
            .filter(|t| t != &token)
        {
            usage = fetch_usage(client, &fresh).await?;
        }
    }
    if usage.is_none() && can_refresh_account(account) {
        refresh_oauth_token_with_local_sync(client, account).await?;
        usage = fetch_usage(client, access_token(account)?).await?;
    }
    let usage_val = usage.ok_or_else(|| "Claude API HTTP 401 Unauthorized".to_owned())?;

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
    if let Some(profile) = fetch_profile_for_account(client, account).await {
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

    if refresh_due(account, Utc::now().timestamp()) {
        refresh_oauth_token_with_local_sync(client, account).await?;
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
    let rt = nonempty(
        account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref()),
    )
    .ok_or_else(|| "Claude refresh token이 없어 재로그인이 필요합니다".to_owned())?;

    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("User-Agent", USER_AGENT)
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
        if let Some(new_rt) = nonempty(body.refresh_token.as_deref()) {
            creds.refresh_token = Some(new_rt.to_owned());
        }
        creds.expires_at = Some(Utc::now().timestamp() + body.expires_in);
    }
    Ok(())
}

async fn refresh_oauth_token_with_local_sync(
    client: &Client,
    account: &mut AccountRecord,
) -> Result<(), String> {
    let is_active_local =
        matches_active_local_identity(account, &read_active_local_full_identity());
    if !is_active_local {
        return refresh_oauth_token(client, account).await;
    }
    refresh_active_oauth_token(
        account,
        |a| Box::pin(pull_active_local_credentials(a, true, true)),
        |a| {
            let client = client.clone();
            Box::pin(async move {
                refresh_oauth_token(&client, a).await?;
                mirror_refreshed_tokens_to_local(a).await;
                Ok(())
            })
        },
    )
    .await
}

type AuthFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

async fn refresh_active_oauth_token(
    account: &mut AccountRecord,
    mut pull: impl FnMut(&mut AccountRecord) -> AuthFuture<'_, Option<String>>,
    mut refresh: impl FnMut(&mut AccountRecord) -> AuthFuture<'_, Result<(), String>>,
) -> Result<(), String> {
    let was_due = refresh_due(account, Utc::now().timestamp());
    let previous_access = access_token(account).ok().map(str::to_owned);
    if let Some(local) = pull(account).await
        && !refresh_due(account, Utc::now().timestamp())
        // When a usage 401 triggered refresh, the same unexpired token already failed.
        && (was_due || Some(local.as_str()) != previous_access.as_deref())
    {
        return Ok(());
    }
    let error = match refresh(account).await {
        Err(error) if error.contains("400") || error.contains("401") => error,
        result => return result,
    };
    // The CLI may have redeemed the single-use refresh token during our HTTP request.
    let attempted = account.credentials.clone();
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    if pull(account).await.is_some()
        && let Some(live) = &account.credentials
        && attempted.as_ref().is_none_or(|old| {
            old.access_token != live.access_token || old.refresh_token != live.refresh_token
        })
    {
        if !refresh_due(account, Utc::now().timestamp()) {
            return Ok(());
        }
        return refresh(account).await.map_err(|_| error);
    }
    Err(error)
}

/// A 401 permits credential recovery. Propagate other errors without retrying.
async fn fetch_usage(client: &Client, token: &str) -> Result<Option<Value>, String> {
    let resp = client
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| super::format_network_error("Claude", &e))?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("Claude API HTTP {}", resp.status()));
    }
    resp.json::<Value>()
        .await
        .map(Some)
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

fn five_hour_command(bin: &Path, enriched_path: &str, token: &str) -> Command {
    let mut cmd = Command::new(bin);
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
    .env("CLAUDE_CODE_OAUTH_TOKEN", token)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    cmd
}

/// Sends a minimal 1-token ping to kick off Claude's 5-hour rolling session timer.
///
/// Primary path uses the official first-party `claude` CLI with `--no-session-persistence`,
/// `--disable-slash-commands`, `--tools ""`, and `--model haiku` in `/tmp` so ZERO chat
/// history or project hooks are touched. Falls back to the OAuth Messages API if CLI is absent.
pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    if refresh_due(account, Utc::now().timestamp()) {
        // A token near expiry can still be used if proactive refresh is unavailable.
        let _ = refresh_oauth_token_with_local_sync(client, account).await;
    }
    let token = access_token(account)?;

    // 1. Official 1st-party Claude Code CLI (no session history, zero tools, haiku)
    if let Some(bin) = find_claude_binary() {
        let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        let enriched_path = format!(
            "{}/.local/bin:{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            home.display(),
            home.display()
        );
        let mut cmd = five_hour_command(&bin, &enriched_path, token);
        if let Ok(Ok(out)) =
            tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await
        {
            if out.status.success() {
                return Ok("Claude CLI (haiku)".into());
            }
        }
    }

    // 2. Direct OAuth Messages API fallback (max_tokens = 1)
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

    struct TempHome(std::path::PathBuf);

    impl TempHome {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nocap-claude-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn fixture_account() -> AccountRecord {
        serde_json::from_value(json!({
            "id": "claude-oauth-account-a", "provider": ProviderKind::Claude, "source": AccountSource::OAuth,
            "label": "A", "email": "a@example.test", "plan": "Max 20x", "enabled": true,
            "credentials": {
                "access_token": "fixture-access", "refresh_token": "fixture-refresh",
                "expires_at": 1796412821, "external_account_id": "org-a"
            }
        })).unwrap()
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn active_oauth_home() -> TempHome {
        let home = TempHome::new();
        update_claude_json_file(
            &home.0.join(".claude.json"),
            json!({"accountUuid":"account-a", "organizationUuid":"org-a", "emailAddress":"a@example.test"}),
        ).unwrap();
        home
    }

    #[cfg(unix)]
    fn assert_private(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn keychain_command_transports_only_hex_over_stdin() {
        let payload =
            json!({"claudeAiOauth":{"accessToken":"fixture-secret","unicode":"계정\n\""}});
        let compact = serde_json::to_vec(&payload).unwrap();
        let hex = encode_hex(&compact);
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(decode_security_hex(hex.as_bytes()), compact);
        let wrapped = format!("go-keyring-base64:{}", STANDARD.encode(&compact));
        assert_eq!(
            decode_credential_json(encode_hex(wrapped.as_bytes()).as_bytes()),
            Some(payload.clone())
        );
        let cmd = keychain_write_command();
        assert_eq!(cmd.as_std().get_program(), "/usr/bin/security");
        assert_eq!(cmd.as_std().get_args().collect::<Vec<_>>(), ["-i"]);
        let line = keychain_write_line(r#"name "A"\dev"#, &payload).unwrap();
        assert_eq!(
            line,
            format!(
                "add-generic-password -U -a \"name \\\"A\\\"\\\\dev\" -s \"Claude Code-credentials\" -X {hex}\n"
            )
        );
        assert_eq!(line.lines().count(), 1);
        assert!(!line.contains("fixture-secret"));
        for acct in ["", "a\nb", "a\rb", "a\0b"] {
            assert!(keychain_write_line(acct, &payload).is_err());
        }
        assert!(keychain_write_line("user", &json!({"mcpOAuth": "x".repeat(4096)})).is_err());
        assert_eq!(
            keychain_account(b"attributes:\n    \"acct\"<blob>=\"Test User\"\n"),
            Some("Test User".into())
        );
        assert_eq!(
            keychain_account(b"\"acct\"<blob>=0x615C62  \"a\\134b\""),
            Some(r"a\b".into())
        );
        assert_eq!(keychain_account(b"attributes:"), None);
    }

    #[test]
    fn oauth_payload_and_rotated_credentials_round_trip() {
        let mut account = fixture_account();
        let identity = ActiveLocalIdentity {
            org_uuid: Some("org-a".into()),
            ..Default::default()
        };
        let oauth = build_oauth_credentials(&account, None).unwrap();
        assert_eq!(
            oauth,
            json!({
                "accessToken":"fixture-access", "refreshToken":"fixture-refresh", "expiresAt":1796412821000_i64,
                "scopes":["user:file_upload","user:inference","user:mcp_servers","user:profile","user:sessions:claude_code"],
                "subscriptionType":"max","subscriptionTypeSource":"sign_in","rateLimitTier":"default_claude_max_20x",
                "accountUuid":"account-a","organizationUuid":"org-a"
            })
        );
        for input in [1796412821_i64, 1796412821317] {
            account.credentials.as_mut().unwrap().expires_at = Some(input);
            let mut oauth = build_oauth_credentials(&account, None).unwrap();
            assert_eq!(
                oauth["expiresAt"],
                if input > MILLISECOND_THRESHOLD {
                    input
                } else {
                    input * 1000
                }
            );
            oauth["expiresAt"] = json!(input);
            oauth.as_object_mut().unwrap().remove("organizationUuid");
            let stored = credentials_from_oauth(&oauth, &identity).unwrap();
            assert_eq!(stored.expires_at, Some(1796412821));
            assert_eq!(stored.external_account_id.as_deref(), Some("org-a"));
            assert_eq!(stored.access_token.as_deref(), Some("fixture-access"));
            assert_eq!(stored.refresh_token.as_deref(), Some("fixture-refresh"));
            assert!(stored.id_token.is_none() && stored.project_id.is_none());
        }
        let creds = account.credentials.as_mut().unwrap();
        creds.expires_at = None;
        creds.refresh_token = None;
        let start = Utc::now().timestamp();
        let oauth = build_oauth_credentials(&account, None).unwrap();
        assert_eq!(oauth["refreshToken"], "");
        assert!(
            ((start + 28800) * 1000..=(Utc::now().timestamp() + 28800) * 1000)
                .contains(&oauth["expiresAt"].as_i64().unwrap())
        );
        account.credentials.as_mut().unwrap().access_token = Some(" \t".into());
        assert!(build_oauth_credentials(&account, None).is_err());
    }

    #[test]
    fn infers_plans_and_honors_profile_overrides() {
        for (plan, sub, tier) in [
            ("Max 20x", "max", "default_claude_max_20x"),
            ("Ultra", "max", "default_claude_max_20x"),
            ("Max 5x", "max", "default_claude_max_5x"),
            ("Pro", "pro", "default_claude_ai"),
        ] {
            assert_eq!(
                infer_claude_subscription_and_tier(Some(plan), None),
                (Some(sub.into()), Some(tier.into()))
            );
        }
        let profile = json!({"organization":{"organization_type":"claude_pro","rate_limit_tier":"profile-tier"}});
        assert_eq!(
            infer_claude_subscription_and_tier(Some("Ultra"), Some(&profile)),
            (Some("pro".into()), Some("profile-tier".into()))
        );
    }

    #[test]
    fn merges_only_the_oauth_credentials() {
        let old = json!({"mcpOAuth":{"fixture":[1,2]}, "unknown":true, "claudeAiOauth":{"obsolete":true}});
        let oauth = json!({"refreshToken":"new"});
        let mut expected = old.clone();
        expected["claudeAiOauth"] = oauth.clone();
        assert_eq!(
            merge_credentials_payload(Some(&old), oauth.clone()),
            expected
        );
        assert_eq!(
            merge_credentials_payload(None, oauth.clone()),
            json!({"claudeAiOauth":oauth})
        );
    }

    #[test]
    fn identity_reads_primary_or_legacy_and_trims_fields() {
        let home = TempHome::new();
        let path = home.0.join(".claude.json");
        assert_eq!(read_active_local_identity_from_path(&path), (None, None));
        fs::create_dir(home.0.join(".claude")).unwrap();
        let legacy = home.0.join(".claude/.claude.json");
        update_claude_json_file(
            &legacy,
            json!({"organizationUuid":" org ", "emailAddress":" a@example.test "}),
        )
        .unwrap();
        assert_eq!(
            read_active_local_identity_from_path(&local_config_path(&home.0)),
            (Some("org".into()), Some("a@example.test".into()))
        );
        update_claude_json_file(
            &path,
            json!({"organizationUuid":"  ", "emailAddress":"primary"}),
        )
        .unwrap();
        assert_eq!(
            read_active_local_identity_from_path(&local_config_path(&home.0)),
            (None, Some("primary".into()))
        );
        fs::write(&path, b"bad json").unwrap();
        assert_eq!(read_active_local_identity_from_path(&path), (None, None));
        assert!(update_claude_json_file(&path, json!({})).is_err());
        assert_eq!(fs::read(path).unwrap(), b"bad json");
    }

    #[test]
    fn replaces_profile_and_preserves_other_settings_and_private_backup() {
        let home = TempHome::new();
        let path = home.0.join(".claude.json");
        let backup = home.0.join(".claude.json.nocap.bak");
        let old = json!({
            "oauthAccount":{
                "emailAddress":"old", "accountUuid":"old", "organizationUuid":"old", "organizationName":"old",
                "organizationType":"old", "organizationRateLimitTier":"old", "subscriptionCreatedAt":"old",
                "profileFetchedAt":1, "organizationRole":"member","unknownOldAccountField":true
            },
            "projects":{"a":{"sample":42}}, "mcpServers":{"x":{}}, "tipsHistory":{"y":3}, "numStartups":14
        });
        let original = serde_json::to_vec(&old).unwrap();
        fs::write(&path, &original).unwrap();
        fs::write(&backup, "older backup").unwrap();
        let mut account = fixture_account();
        account.extra_credits_balance = Some(0.0);
        let identity = build_oauth_account_json(&account, None, old.get("oauthAccount"));
        assert_eq!(identity["emailAddress"], "a@example.test");
        assert_eq!(identity["organizationUuid"], "org-a");
        assert_eq!(identity["accountUuid"], "account-a");
        assert_eq!(identity["hasExtraUsageEnabled"], true);
        assert_eq!(identity["organizationRole"], "member");
        assert!(identity["profileFetchedAt"].as_i64().unwrap() > 1);
        assert_eq!(identity.as_object().unwrap().len(), 6);
        update_claude_json_file(&path, identity.clone()).unwrap();
        let mut expected = old;
        expected["oauthAccount"] = identity;
        assert_eq!(read_json(&path), expected);
        assert_eq!(fs::read(&backup).unwrap(), original);
        #[cfg(unix)]
        for p in [&path, &backup] {
            assert_private(p);
        }
    }

    #[test]
    fn maps_profile_fields_and_preserves_timestamp_representation() {
        let account = fixture_account();
        let profile = json!({
            "account":{"uuid":"profile-uuid","email":" ", "email_address":"profile@example.test","display_name":"Display","full_name":"Name"},
            "organization":{"uuid":"profile-org","name":"Org","organization_type":"claude_pro","organization_role":"user",
                "rate_limit_tier":"tier","billing_type":"stripe","subscription_created_at":"2025-01-01","has_extra_usage_enabled":false}
        });
        let mut identity = build_oauth_account_json(&account, Some(&profile), None);
        let time = identity
            .as_object_mut()
            .unwrap()
            .remove("profileFetchedAt")
            .unwrap();
        assert!(DateTime::parse_from_rfc3339(time.as_str().unwrap()).is_ok());
        assert_eq!(
            identity,
            json!({
                "emailAddress":"profile@example.test","accountUuid":"profile-uuid","displayName":"Display","fullName":"Name",
                "organizationUuid":"profile-org","organizationName":"Org","organizationType":"claude_pro","organizationRole":"user",
                "organizationRateLimitTier":"tier","userRateLimitTier":"tier","billingType":"stripe",
                "subscriptionCreatedAt":"2025-01-01","hasExtraUsageEnabled":false
            })
        );
        let oauth = build_oauth_credentials(&account, Some(&profile)).unwrap();
        assert_eq!(oauth["accountUuid"], "profile-uuid");
        assert_eq!(oauth["organizationUuid"], "profile-org");
        let identity =
            build_oauth_account_json(&account, None, Some(&json!({"profileFetchedAt":"123"})));
        assert!(
            identity["profileFetchedAt"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
                > 123
        );
    }

    #[test]
    fn matches_active_identity_with_uuid_vetoes_and_email_fallback() {
        const ACCOUNT: &str = "76ab1111-8f0e-4c45-bad7-02eac1a11111";
        const OTHER: &str = "76ab2222-8f0e-4c45-bad7-02eac1a22222";
        let mut account = fixture_account();
        account.id = format!("claude-oauth-{ACCOUNT}");
        account.email = Some(" a@example.test ".into());

        for (uuid, org, email, expected) in [
            (
                Some(ACCOUNT),
                Some("org-a"),
                Some("changed@example.test"),
                true,
            ),
            (
                Some(ACCOUNT),
                Some("other-org"),
                Some("a@example.test"),
                false,
            ),
            (Some(OTHER), Some("org-a"), Some("a@example.test"), false),
            (None, Some("other-org"), Some("a@example.test"), false),
            (None, Some("org-a"), Some("other@example.test"), false),
            (None, Some("org-a"), None, true),
            (None, None, Some(" A@EXAMPLE.TEST "), true),
            (None, None, Some("other@example.test"), false),
            (None, Some(" "), Some(" "), false),
        ] {
            let active = ActiveLocalIdentity {
                account_uuid: uuid.map(str::to_owned),
                org_uuid: org.map(str::to_owned),
                email: email.map(str::to_owned),
            };
            assert_eq!(
                matches_active_local_identity(&account, &active),
                expected,
                "{active:?}"
            );
        }

        let active = ActiveLocalIdentity {
            account_uuid: Some(OTHER.into()),
            email: account.email.clone(),
            ..Default::default()
        };
        for id in ["claude-local-default", "claude-oauth-invalid", OTHER] {
            account.id = id.into();
            assert!(matches_active_local_identity(&account, &active));
            assert!(!matches_active_local_identity(
                &account,
                &ActiveLocalIdentity {
                    email: None,
                    ..active.clone()
                }
            ));
        }
    }

    #[test]
    fn local_auto_refresh_uses_saved_refresh_token_and_expiry() {
        let mut account = fixture_account();
        account.source = AccountSource::LocalAuto;
        let now = 1_800_000_000;
        for (expires, due) in [(now - 1, true), (now + 120, true), (now + 121, false)] {
            account.credentials.as_mut().unwrap().expires_at = Some(expires);
            assert!(can_refresh_account(&account));
            assert_eq!(refresh_due(&account, now), due);
        }
        account.credentials.as_mut().unwrap().expires_at = Some(now);
        for token in [None, Some("  ".into())] {
            account.credentials.as_mut().unwrap().refresh_token = token;
            assert!(!can_refresh_account(&account));
            assert!(!refresh_due(&account, now));
        }
    }

    #[test]
    fn five_hour_command_pins_the_selected_token_in_the_environment() {
        let mut account = fixture_account();
        for source in [AccountSource::OAuth, AccountSource::LocalAuto] {
            account.source = source;
            let token = access_token(&account).unwrap();
            let cmd = five_hour_command(Path::new("synthetic-claude"), "/synthetic", token);
            let cli_token = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "CLAUDE_CODE_OAUTH_TOKEN")
                .and_then(|(_, value)| value)
                .and_then(|value| value.to_str());
            assert_eq!(cli_token, Some(token));
            assert!(cmd.as_std().get_args().all(|arg| arg != token));
        }
        for value in [None, Some(" ".into())] {
            account.credentials.as_mut().unwrap().access_token = value;
            assert!(access_token(&account).is_err());
        }
    }

    #[tokio::test]
    async fn local_sync_rejects_cross_account_tokens_and_preserves_rotation() {
        let home = TempHome::new();
        let config = home.0.join(".claude.json");
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let mut account = fixture_account();
        account.source = AccountSource::LocalAuto;
        account.id = "claude-local-default".into();
        let saved = account.credentials.clone();
        let mut oauth = json!({"accessToken":"rotated", "refreshToken":"next", "expiresAt":1796412821317_i64, "organizationUuid":"org-a", "accountUuid":"account-b"});
        let write_login =
            |oauth: &Value| fs::write(&disk, json!({"claudeAiOauth":oauth}).to_string()).unwrap();
        write_login(&oauth);
        for identity in [
            json!({}),
            json!({"organizationUuid":"org-a", "emailAddress":"other@example.test"}),
            json!({"organizationUuid":"other-org", "emailAddress":"a@example.test"}),
            json!({"organizationUuid":"org-a", "emailAddress":"a@example.test", "accountUuid":"account-a"}),
        ] {
            update_claude_json_file(&config, identity).unwrap();
            assert!(
                pull_matching_local_credentials(
                    &home.0,
                    &mut account,
                    false,
                    std::future::ready(None)
                )
                .await
                .is_none()
            );
            assert_eq!(account.credentials, saved);
        }
        oauth["accountUuid"] = json!("account-a");
        oauth["organizationUuid"] = json!("other-org");
        write_login(&oauth);
        assert!(
            pull_matching_local_credentials(&home.0, &mut account, false, std::future::ready(None))
                .await
                .is_none()
        );
        assert_eq!(account.credentials, saved);
        oauth["organizationUuid"] = json!("org-a");
        write_login(&oauth);
        update_claude_json_file(
            &config,
            json!({"organizationUuid":"org-a","emailAddress":"A@EXAMPLE.TEST"}),
        )
        .unwrap();
        assert_eq!(
            pull_matching_local_credentials(&home.0, &mut account, false, std::future::ready(None))
                .await
                .as_deref(),
            Some("rotated")
        );
        // A refresh performed by nocap must survive the next read of the expired CLI file.
        oauth["expiresAt"] = json!(1);
        oauth["refreshToken"] = json!("expired-refresh");
        write_login(&oauth);
        assert!(
            pull_matching_local_credentials(&home.0, &mut account, false, std::future::ready(None))
                .await
                .is_none()
        );
        let creds = account.credentials.unwrap();
        assert_eq!(creds.refresh_token.as_deref(), Some("next"));
        assert_eq!(creds.expires_at, Some(1796412821));
    }

    #[tokio::test]
    async fn active_oauth_adopts_expired_keychain_rotation() {
        let home = active_oauth_home();
        let path = home.0.join(".claude/.credentials.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, b"unreadable JSON").unwrap();
        let now = Utc::now().timestamp();
        // The CLI has the unconsumed refresh token, even when both access tokens just expired.
        for (vault_expiry, force, adopt) in [
            (Some(now - 1), false, false),
            (Some(now - 1), true, true),
            (Some(now - 2), false, true),
            (Some(now - 3), false, true),
            (None, false, true),
        ] {
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = vault_expiry;
            let saved = account.credentials.clone();
            let bytes = json!({"claudeAiOauth": {
                "accessToken":"cli-access", "refreshToken":"cli-refresh", "expiresAt":(now - 2) * 1000
            }}).to_string().into_bytes();
            let token = pull_matching_local_credentials(&home.0, &mut account, force, async {
                Some(bytes)
            })
            .await;
            if adopt {
                assert_eq!(token.as_deref(), Some("cli-access"));
                let creds = account.credentials.unwrap();
                assert_eq!(creds.refresh_token.as_deref(), Some("cli-refresh"));
                assert_eq!(creds.expires_at, Some(now - 2));
            } else {
                assert!(token.is_none());
                assert_eq!(account.credentials, saved);
            }
        }
    }

    #[test]
    fn forced_adoption_checks_org_and_preserves_missing_fields() {
        let mut account = fixture_account();
        let identity = ActiveLocalIdentity {
            email: account.email.clone(),
            ..Default::default()
        };
        let mut live = account.credentials.clone().unwrap();
        live.expires_at = Some(1);
        assert!(
            adopt_live_local_credentials(&mut account, &identity, live.clone(), true).is_none()
        );
        live.access_token = Some("rotated-access".into());
        live.refresh_token = Some(" ".into());
        live.external_account_id = Some("other-org".into());
        assert!(
            adopt_live_local_credentials(&mut account, &identity, live.clone(), true).is_none()
        );
        live.external_account_id = None;
        assert_eq!(
            adopt_live_local_credentials(&mut account, &identity, live, true).as_deref(),
            Some("rotated-access")
        );
        let creds = account.credentials.unwrap();
        assert_eq!(creds.refresh_token.as_deref(), Some("fixture-refresh"));
        assert_eq!(creds.external_account_id.as_deref(), Some("org-a"));
    }

    #[tokio::test]
    async fn inactive_or_switched_oauth_never_adopts_keychain_credentials() {
        let home = active_oauth_home();
        let mut account = fixture_account();
        let saved = account.credentials.clone();
        let token = pull_matching_local_credentials(&home.0, &mut account, true, async {
            update_claude_json_file(&home.0.join(".claude.json"),
                json!({"emailAddress":"b@example.test", "organizationUuid":"org-a"})).unwrap();
            Some(br#"{"claudeAiOauth":{"accessToken":"other-access","refreshToken":"other-refresh"}}"#.to_vec())
        }).await;
        assert!(token.is_none());
        assert_eq!(account.credentials, saved);
        assert!(
            pull_matching_local_credentials(&home.0, &mut account, true, async {
                panic!("inactive account opened the Keychain")
            })
            .await
            .is_none()
        );
        assert_eq!(account.credentials, saved);
    }

    #[test]
    fn patch_existing_oauth_tokens_preserves_cli_metadata_and_siblings() {
        let mut account = fixture_account();
        let active = ActiveLocalIdentity {
            account_uuid: Some("account-a".into()),
            org_uuid: Some("org-a".into()),
            email: account.email.clone(),
        };
        let original = json!({"mcpOAuth":{"server":{"accessToken":"mcp-access"}}, "claudeAiOauth":{
            "accessToken":"old", "refreshToken":"old-refresh", "expiresAt":1,
            "scopes":["user:plugins", "user:profile"], "accountUuid":"account-a", "organizationUuid":"org-a",
            "subscriptionType":"max", "rateLimitTier":"custom", "unknown":{"keep":true}
        }});
        let mut expected = original.clone();
        expected["claudeAiOauth"]["accessToken"] = json!("fixture-access");
        expected["claudeAiOauth"]["refreshToken"] = json!("fixture-refresh");
        expected["claudeAiOauth"]["expiresAt"] = json!(1796412821000_i64);
        assert_eq!(
            patch_existing_oauth_tokens(Some(original.clone()), &account, &active).unwrap(),
            expected
        );
        account.credentials.as_mut().unwrap().refresh_token = None;
        expected["claudeAiOauth"]["refreshToken"] = json!("old-refresh");
        assert_eq!(
            patch_existing_oauth_tokens(Some(original.clone()), &account, &active).unwrap(),
            expected
        );
        let mut other = original;
        other["claudeAiOauth"]["accountUuid"] = json!("account-b");
        assert!(patch_existing_oauth_tokens(Some(other), &account, &active).is_err());
    }

    #[test]
    fn file_mirror_respects_missing_files_and_account_switches() {
        let home = active_oauth_home();
        let config = home.0.join(".claude.json");
        let active = local_identity_at(&config);
        let path = home.0.join(".claude/.credentials.json");
        let mut account = fixture_account();
        mirror_file_tokens(&home.0, &account, &active, false).unwrap();
        assert!(!path.exists());
        mirror_file_tokens(&home.0, &account, &active, true).unwrap();
        let initial = read_json(&path);
        account.credentials.as_mut().unwrap().refresh_token = Some("rotated".into());
        mirror_file_tokens(&home.0, &account, &active, false).unwrap();
        let mut expected = initial;
        expected["claudeAiOauth"]["refreshToken"] = json!("rotated");
        assert_eq!(read_json(&path), expected);
        #[cfg(unix)]
        assert_private(&path);
        update_claude_json_file(&config, json!({"emailAddress":"b@example.test"})).unwrap();
        mirror_file_tokens(&home.0, &fixture_account(), &active, false).unwrap();
        assert_eq!(read_json(&path), expected);
    }

    #[tokio::test]
    async fn refresh_race_repulls_and_retries_only_a_changed_expired_pair() {
        let home = active_oauth_home();
        let now = Utc::now().timestamp();
        for (status, rotated, cli_expiry, retry_succeeds, expected_attempts, ok) in [
            ("400", true, now - 1, true, 2, true),
            ("401", true, now + 3600, false, 1, true),
            ("400", false, now - 1, false, 1, false),
            ("400", true, now - 1, false, 2, false),
            ("503", true, now - 1, false, 1, false),
        ] {
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(now);
            let mut attempts = vec![];
            let mut pulls = 0;
            let result = refresh_active_oauth_token(
                &mut account,
                |a| {
                    pulls += 1;
                    let mut oauth = build_oauth_credentials(a, None).unwrap();
                    if pulls == 2 && rotated {
                        oauth["accessToken"] = json!("cli-access");
                        oauth["refreshToken"] = json!("cli-refresh");
                        oauth["expiresAt"] = json!(cli_expiry * 1000);
                    }
                    let bytes = json!({"claudeAiOauth":oauth}).to_string().into_bytes();
                    let path = home.0.clone();
                    Box::pin(async move {
                        pull_matching_local_credentials(&path, a, true, async { Some(bytes) }).await
                    })
                },
                |a| {
                    attempts.push(
                        a.credentials
                            .as_ref()
                            .unwrap()
                            .refresh_token
                            .clone()
                            .unwrap(),
                    );
                    let result = match attempts.len() {
                        1 => Err(format!("HTTP {status}")),
                        2 if retry_succeeds => {
                            a.credentials.as_mut().unwrap().access_token = Some("renewed".into());
                            Ok(())
                        }
                        2 => Err("retry failed".into()),
                        _ => panic!("more than one retry"),
                    };
                    Box::pin(std::future::ready(result))
                },
            )
            .await;
            assert_eq!(
                result,
                if ok {
                    Ok(())
                } else {
                    Err(format!("HTTP {status}"))
                }
            );
            assert_eq!(pulls, if status == "503" { 1 } else { 2 });
            assert_eq!(attempts.len(), expected_attempts);
            assert_eq!(attempts[0], "fixture-refresh");
            if expected_attempts == 2 {
                assert_eq!(attempts[1], "cli-refresh");
            }
            if ok {
                assert_eq!(
                    access_token(&account).unwrap(),
                    if retry_succeeds {
                        "renewed"
                    } else {
                        "cli-access"
                    }
                );
            }
        }
    }

    #[tokio::test]
    async fn skips_refresh_for_a_fresh_pull_but_refreshes_an_already_rejected_access_token() {
        let mut account = fixture_account();
        account.credentials.as_mut().unwrap().expires_at = Some(1);
        let mut attempts = 0;
        for expected_attempts in [0, 1] {
            refresh_active_oauth_token(
                &mut account,
                |a| {
                    let c = a.credentials.as_mut().unwrap();
                    c.expires_at = Some(Utc::now().timestamp() + 3600);
                    c.access_token = Some("fresh-cli-access".into());
                    Box::pin(std::future::ready(c.access_token.clone()))
                },
                |_| {
                    attempts += 1;
                    Box::pin(std::future::ready(Ok(())))
                },
            )
            .await
            .unwrap();
            assert_eq!(attempts, expected_attempts);
        }
    }

    #[tokio::test]
    async fn switches_file_stores_and_recovers_from_later_failure() {
        let home = TempHome::new();
        let config = home.0.join(".claude.json");
        let disk = home.0.join(".claude/.credentials.json");
        let account = fixture_account();
        let oauth = build_oauth_credentials(&account, None).unwrap();
        let switch = |write_missing, result| {
            switch_local_files(
                &home.0,
                &account,
                None,
                oauth.clone(),
                write_missing,
                std::future::ready(result),
                std::future::ready(Ok(())),
            )
        };
        switch(false, Err("synthetic Keychain failure".into()))
            .await
            .unwrap_err();
        assert!(!config.exists() && !disk.exists());
        switch(false, Ok(())).await.unwrap();
        assert!(config.exists() && !disk.exists());
        switch(true, Ok(())).await.unwrap();
        assert_eq!(read_json(&disk), json!({"claudeAiOauth":oauth}));

        let old_disk = br#"{"claudeAiOauth":{"accessToken":"old"},"mcpOAuth":{"a":1}}"#;
        let old_config = br#"{"projects":{"p":{}},"oauthAccount":{"accountUuid":"old"}}"#;
        fs::write(&disk, old_disk).unwrap();
        fs::write(&config, old_config).unwrap();
        switch(false, Err("synthetic Keychain failure".into()))
            .await
            .unwrap_err();
        assert_eq!(fs::read(&disk).unwrap(), old_disk);
        assert_eq!(fs::read(&config).unwrap(), old_config);
        switch(false, Ok(())).await.unwrap();
        assert_eq!(
            read_json(&disk),
            json!({"claudeAiOauth":oauth,"mcpOAuth":{"a":1}})
        );
        assert_eq!(read_json(&config)["projects"], json!({"p":{}}));
        let backup = disk.with_file_name(".credentials.json.nocap.bak");
        assert_eq!(fs::read(&backup).unwrap(), old_disk);
        #[cfg(unix)]
        for p in [&disk, &backup] {
            assert_private(p);
        }

        fs::write(&disk, b"invalid").unwrap();
        let previous = fs::read(&config).unwrap();
        switch(false, Ok(())).await.unwrap_err();
        assert_eq!(fs::read(&disk).unwrap(), b"invalid");
        assert_eq!(fs::read(&config).unwrap(), previous);
    }

    #[tokio::test]
    async fn discovers_complete_file_first_or_keychain_credentials() {
        let home = TempHome::new();
        let config = home.0.join(".claude.json");
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        update_claude_json_file(
            &config,
            json!({"organizationUuid":"org-a","emailAddress":"a@example.test"}),
        )
        .unwrap();
        let payload = json!({"claudeAiOauth":{
            "accessToken":"file", "refreshToken":"rotated","expiresAt":1796412821317_i64,
            "subscriptionType":"max","rateLimitTier":"default_claude_max_5x"
        }});
        fs::write(&disk, payload.to_string()).unwrap();
        let (creds, email, plan) =
            local_login_in(&home.0, async { panic!("unexpected Keychain read") })
                .await
                .unwrap();
        assert_eq!(email.as_deref(), Some("a@example.test"));
        assert_eq!(plan.as_deref(), Some("Max 5x"));
        assert_eq!(creds.access_token.as_deref(), Some("file"));
        assert_eq!(creds.refresh_token.as_deref(), Some("rotated"));
        assert_eq!(creds.expires_at, Some(1796412821));
        assert_eq!(creds.external_account_id.as_deref(), Some("org-a"));
        fs::remove_file(&disk).unwrap();
        let mut payload = payload;
        payload["claudeAiOauth"]["accessToken"] = json!("keychain");
        payload["claudeAiOauth"]["organizationUuid"] = json!("org-a");
        let bytes = encode_hex(payload.to_string().as_bytes()).into_bytes();
        let (creds, _, _) = local_login_in(&home.0, std::future::ready(Some(bytes)))
            .await
            .unwrap();
        assert_eq!(creds.access_token.as_deref(), Some("keychain"));
        assert_eq!(creds.refresh_token.as_deref(), Some("rotated"));
        assert_eq!(creds.expires_at, Some(1796412821));
        let changed = local_login_in(&home.0, async {
            update_claude_json_file(
                &config,
                json!({"organizationUuid":"org-b","emailAddress":"b@example.test"}),
            )
            .unwrap();
            Some(payload.to_string().into_bytes())
        })
        .await;
        assert!(changed.is_none());
    }

    #[tokio::test]
    async fn failed_config_commit_restores_credentials_and_undoes_keychain() {
        use std::cell::Cell;
        let home = TempHome::new();
        let path = home.0.join(".claude/.credentials.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let original = br#"{"mcpOAuth":{},"claudeAiOauth":{"accessToken":"previous"}}"#;
        fs::write(&path, original).unwrap();
        let config = home.0.join(".claude.json");
        fs::write(&config, b"{}").unwrap();
        fs::create_dir(home.0.join(".claude.json.nocap.bak")).unwrap();
        let account = fixture_account();
        let committed = Cell::new(false);
        let undone = Cell::new(false);
        let result = switch_local_files(
            &home.0,
            &account,
            None,
            build_oauth_credentials(&account, None).unwrap(),
            false,
            async {
                committed.set(true);
                Ok(())
            },
            async {
                undone.set(true);
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        assert!(committed.get() && undone.get());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&config).unwrap(), b"{}");
    }

    #[cfg(unix)]
    #[test]
    fn local_readers_detect_switches_in_other_processes() {
        let home = TempHome::new();
        let writer = fs::File::open(&home.0).unwrap();
        writer.try_lock().unwrap();
        assert!(shared_home_lock(&home.0).is_none());
        drop(writer);
        let _reader = shared_home_lock(&home.0).unwrap();
        assert!(shared_home_lock(&home.0).is_some());
    }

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
