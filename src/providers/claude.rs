use crate::models::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex as StdMutex, OnceLock},
};
use tokio::process::Command;

pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const USER_AGENT: &str = "claude-cli/2.1.282 (external, cli)";

const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const PROFILE_CACHE_TTL_SECS: i64 = 6 * 3600;
const MANUAL_PROFILE_CACHE_TTL_SECS: i64 = 10 * 60;
const PROFILE_429_COOLDOWN_SECS: i64 = 10 * 60;
const PROFILE_ERR_COOLDOWN_SECS: i64 = 2 * 60;
const USAGE_PACE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(3000);
const USAGE_PACE_429_EXTRA: std::time::Duration = std::time::Duration::from_millis(5000);

// Serialize nocap's credential snapshots and switches, including the Keychain prompt.
static LOCAL_AUTH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
// Earliest next instant a Claude `/api/oauth/usage` request may start (spaces multi-account calls).
static USAGE_PACE_NEXT: tokio::sync::Mutex<Option<tokio::time::Instant>> =
    tokio::sync::Mutex::const_new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RateLimitState {
    auto_retry_after: DateTime<Utc>,
    manual_retry_after: DateTime<Utc>,
    consecutive_429s: u32,
}

#[derive(Debug, Clone)]
struct ProfileCacheEntry {
    fetched_at: DateTime<Utc>,
    org_uuid: Option<String>,
    email_lower: Option<String>,
    profile: Value,
}

impl ProfileCacheEntry {
    fn matches(&self, account: &AccountRecord) -> bool {
        let mut verified = false;
        let has_cached_identity = self.org_uuid.is_some() || self.email_lower.is_some();
        if let (Some(cached_org), Some(acc_org)) =
            (self.org_uuid.as_deref(), organization_uuid(account, None))
        {
            if cached_org != acc_org {
                return false;
            }
            verified = true;
        }
        if let (Some(cached_email), Some(acc_email)) =
            (self.email_lower.as_deref(), nonempty(account.email.as_deref()))
        {
            if !cached_email.eq_ignore_ascii_case(acc_email) {
                return false;
            }
            verified = true;
        }
        !has_cached_identity || verified
    }

    fn is_fresh_within(&self, ttl_secs: i64, now: DateTime<Utc>) -> bool {
        let age = (now - self.fetched_at).num_seconds();
        (0..ttl_secs).contains(&age)
    }
}

fn rate_limit_map() -> &'static StdMutex<HashMap<String, RateLimitState>> {
    static MAP: OnceLock<StdMutex<HashMap<String, RateLimitState>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn profile_cache_map() -> &'static StdMutex<HashMap<String, ProfileCacheEntry>> {
    static MAP: OnceLock<StdMutex<HashMap<String, ProfileCacheEntry>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn profile_backoff_map() -> &'static StdMutex<HashMap<String, DateTime<Utc>>> {
    static MAP: OnceLock<StdMutex<HashMap<String, DateTime<Utc>>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Clears all in-memory rate-limit and profile cache state for an account (on delete or OAuth re-login).
pub fn forget_account_state(account_id: &str) {
    rate_limit_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(account_id);
    profile_cache_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(account_id);
    profile_backoff_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(account_id);
}

/// Returns the active automatic 429 backoff deadline for a Claude account, if any.
pub fn auto_backoff_deadline(account_id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    check_rate_limit(account_id, super::SyncMode::Auto, now)
}

fn parse_retry_after_secs(header_val: Option<&str>, now: DateTime<Utc>) -> Option<i64> {
    let raw = header_val?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(secs) = raw.parse::<i64>() {
        return (secs > 0).then_some(secs);
    }
    DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|dt| (dt.with_timezone(&Utc) - now).num_seconds())
        .filter(|&secs| secs > 0)
}

fn compute_429_backoff(
    prev_consecutive: u32,
    server_retry_after_secs: Option<i64>,
    now: DateTime<Utc>,
) -> RateLimitState {
    let consecutive = prev_consecutive.saturating_add(1);
    let floor_secs = match consecutive {
        1 => 120,
        2 => 300,
        3 => 600,
        _ => 900,
    };
    let auto_secs = server_retry_after_secs
        .unwrap_or(0)
        .max(floor_secs)
        .clamp(120, 3600);
    let manual_secs = match server_retry_after_secs {
        Some(server) => server.clamp(15, 300),
        None => 15,
    };
    RateLimitState {
        auto_retry_after: now + chrono::Duration::seconds(auto_secs),
        manual_retry_after: now + chrono::Duration::seconds(manual_secs),
        consecutive_429s: consecutive,
    }
}

fn record_429(
    account_id: &str,
    retry_after_header: Option<&str>,
    now: DateTime<Utc>,
) -> RateLimitState {
    let mut map = rate_limit_map().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 64 {
        map.retain(|_, st| now < st.auto_retry_after);
    }
    let prev = map.get(account_id).map(|s| s.consecutive_429s).unwrap_or(0);
    let server_secs = parse_retry_after_secs(retry_after_header, now);
    let next = compute_429_backoff(prev, server_secs, now);
    map.insert(account_id.to_owned(), next);
    next
}

fn clear_429(account_id: &str) {
    let mut map = rate_limit_map().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(account_id);
}

fn check_rate_limit(
    account_id: &str,
    mode: super::SyncMode,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let map = rate_limit_map().lock().unwrap_or_else(|e| e.into_inner());
    let state = map.get(account_id)?;
    let deadline = match mode {
        super::SyncMode::Auto | super::SyncMode::Reset => state.auto_retry_after,
        super::SyncMode::Manual => state.manual_retry_after,
    };
    (now < deadline).then_some(deadline)
}

fn cached_profile_within(
    account: &AccountRecord,
    ttl_secs: i64,
    now: DateTime<Utc>,
) -> Option<Value> {
    let map = profile_cache_map().lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.get(&account.id)?;
    (entry.matches(account) && entry.is_fresh_within(ttl_secs, now)).then(|| entry.profile.clone())
}

fn store_cached_profile(account: &AccountRecord, profile: &Value, now: DateTime<Utc>) {
    let mut map = profile_cache_map().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 64 {
        map.retain(|_, entry| entry.is_fresh_within(PROFILE_CACHE_TTL_SECS, now));
    }
    map.insert(
        account.id.clone(),
        ProfileCacheEntry {
            fetched_at: now,
            org_uuid: organization_uuid(account, Some(profile))
                .or_else(|| string_at(Some(profile), "/organization/id"))
                .map(str::to_owned),
            email_lower: string_at(Some(profile), "/account/email")
                .or_else(|| string_at(Some(profile), "/account/email_address"))
                .or_else(|| nonempty(account.email.as_deref()))
                .map(str::to_ascii_lowercase),
            profile: profile.clone(),
        },
    );
}

fn is_profile_backed_off(account_id: &str, now: DateTime<Utc>) -> bool {
    let map = profile_backoff_map().lock().unwrap_or_else(|e| e.into_inner());
    map.get(account_id).is_some_and(|&until| now < until)
}

fn record_profile_backoff(account_id: &str, cooldown_secs: i64, now: DateTime<Utc>) {
    let mut map = profile_backoff_map().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 64 {
        map.retain(|_, &mut until| now < until);
    }
    map.insert(
        account_id.to_owned(),
        now + chrono::Duration::seconds(cooldown_secs),
    );
}

fn profile_ttl_for_sync_mode(mode: super::SyncMode) -> i64 {
    match mode {
        super::SyncMode::Manual => MANUAL_PROFILE_CACHE_TTL_SECS,
        super::SyncMode::Auto | super::SyncMode::Reset => PROFILE_CACHE_TTL_SECS,
    }
}

fn should_fetch_profile_during_sync(
    account: &AccountRecord,
    has_fresh_cache: bool,
    in_profile_backoff: bool,
) -> bool {
    if in_profile_backoff {
        return false;
    }
    let missing_metadata = nonempty(account.email.as_deref()).is_none()
        || nonempty(account.plan.as_deref()).is_none()
        || organization_uuid(account, None).is_none();
    if missing_metadata {
        return true;
    }
    !has_fresh_cache
}

async fn pace_usage_request() {
    if cfg!(test) {
        return;
    }
    let mut next_allowed = USAGE_PACE_NEXT.lock().await;
    if let Some(until) = *next_allowed {
        let now = tokio::time::Instant::now();
        if now < until {
            tokio::time::sleep(until - now).await;
        }
    }
    *next_allowed = Some(tokio::time::Instant::now() + USAGE_PACE_INTERVAL);
}

async fn bump_usage_pace_after_429() {
    if cfg!(test) {
        return;
    }
    let mut next_allowed = USAGE_PACE_NEXT.lock().await;
    let target = tokio::time::Instant::now() + USAGE_PACE_429_EXTRA;
    *next_allowed = Some(match *next_allowed {
        Some(prev) if prev > target => prev,
        _ => target,
    });
}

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

#[cfg(any(target_os = "macos", test))]
fn desktop_profile_key(account: &AccountRecord) -> String {
    nonempty(account.email.as_deref())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| account.id.clone())
}

#[cfg(any(target_os = "macos", test))]
fn claude_app_profile_dir(data_dir: &Path, account: &AccountRecord) -> PathBuf {
    use sha2::{Digest, Sha256};

    let key = desktop_profile_key(account);
    let suffix = encode_hex(&Sha256::digest(key.as_bytes())[..4]);
    let mut slug = String::with_capacity(48);
    for c in key.chars() {
        let c = match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '.' | '-') => c,
            _ => '_',
        };
        if (slug.is_empty() && matches!(c, '.' | '_')) || (c == '_' && slug.ends_with('_')) {
            continue;
        }
        slug.push(c);
        if slug.len() == 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches(['.', '_']);
    let slug = if slug.is_empty() { "account" } else { slug };
    data_dir
        .join("nocap")
        .join("claude-profiles")
        .join(format!("{slug}-{suffix}"))
}

// The short suffix is only a directory name. Compare the entire canonical key
// before inspecting or opening an existing profile, including after restarts.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn claim_desktop_profile(profile_dir: &Path, account: &AccountRecord) -> Result<(), String> {
    let dir = fs::File::open(profile_dir).map_err(|e| e.to_string())?;
    dir.try_lock().map_err(|e| format!("Claude 프로필 잠금 실패: {e}"))?;
    let marker = profile_dir.join(".nocap-owner");
    let key = desktop_profile_key(account);
    match read_optional_file(&marker)?.as_deref() {
        Some(owner) if owner != key.as_bytes() => Err("다른 Claude 계정이 사용하는 프로필입니다".into()),
        Some(_) => Ok(()),
        None => atomic_write_private(&marker, key.as_bytes())
            .map_err(|e| format!("Claude 프로필 소유자 저장 실패: {e}")),
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_valid_claude_profile_dir(data_dir: &Path, candidate: &Path) -> bool {
    let nocap = data_dir.join("nocap");
    let base = nocap.join("claude-profiles");
    let Some(name) = candidate.file_name() else { return false };
    // A trailing slash can cause lstat to follow a directory symlink.
    let child = base.join(name);
    candidate.parent() == Some(base.as_path())
        && !candidate
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        && [data_dir, &nocap, &base, &child]
            .iter()
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
}

#[cfg(any(target_os = "macos", test))]
fn claude_main_processes(ps_output: &str) -> impl Iterator<Item = (u32, &str)> {
    ps_output.lines().filter_map(|line| {
        let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
        let pid = pid.parse::<i32>().ok().filter(|pid| *pid > 0)? as u32;
        let (parent, args) = command
            .trim_start()
            .split_once("Claude.app/Contents/MacOS/Claude")?;
        if !(parent.is_empty() || (parent.starts_with('/') && parent.ends_with('/')))
            || parent
                .split_ascii_whitespace()
                .skip(1)
                .any(|s| s.starts_with('/'))
            || !(args.is_empty() || args.starts_with(char::is_whitespace))
            || args.split_ascii_whitespace().next() == Some("Helper")
            || args
                .split_ascii_whitespace()
                .any(|s| s.starts_with("--type="))
        {
            return None;
        }
        Some((pid, args))
    })
}

#[cfg(any(target_os = "macos", test))]
fn find_running_claude_profile_pid_in_ps(ps_output: &str, profile_dir: &Path) -> Option<u32> {
    let profile_arg = format!("--user-data-dir={}", profile_dir.to_str()?);
    claude_main_processes(ps_output).find_map(|(pid, args)| {
        // ps flattens argv. A space within a longer profile name isn't a boundary.
        args.match_indices(&profile_arg)
            .any(|(i, arg)| {
                let rest = &args[i + arg.len()..];
                args[..i].ends_with(char::is_whitespace)
                    && (rest.trim().is_empty()
                        || (rest.starts_with(char::is_whitespace)
                            && rest.trim_start().starts_with('-')))
            })
            .then_some(pid)
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn find_default_claude_pid_in_ps(ps_output: &str) -> Option<u32> {
    claude_main_processes(ps_output).find_map(|(pid, args)| {
        (!args
            .split_ascii_whitespace()
            .any(|s| s == "--user-data-dir" || s.starts_with("--user-data-dir=")))
        .then_some(pid)
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn count_running_claude_main_pids_in_ps(ps_output: &str) -> usize {
    claude_main_processes(ps_output).count()
}

#[cfg(target_os = "macos")]
pub(crate) fn find_claude_app_bundle() -> Result<PathBuf, String> {
    std::iter::once(PathBuf::from("/Applications/Claude.app"))
        .chain(dirs::home_dir().map(|home| home.join("Applications/Claude.app")))
        .find(|app| app.join("Contents/MacOS/Claude").is_file())
        .ok_or_else(|| "Claude 데스크톱 앱(/Applications/Claude.app)을 찾을 수 없습니다".into())
}

#[cfg(target_os = "macos")]
pub(crate) async fn focus_pid(pid: u32) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args([
        "-e", "on run argv",
        "-e", "tell application \"System Events\" to set frontmost of (first process whose unix id is (item 1 of argv as integer)) to true",
        "-e", "end run",
    ])
    .arg(pid.to_string())
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .kill_on_drop(true);
    let status = tokio::time::timeout(std::time::Duration::from_secs(3), cmd.status())
        .await
        .map_err(|_| "Claude 창 활성화 시간 초과".to_owned())?
        .map_err(|e| format!("Claude 창 활성화 실패: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Claude 창 활성화 실패 ({status})"))
    }
}

#[cfg(target_os = "macos")]
async fn launch_claude_window(app: &Path, profile: Option<&Path>) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-n", "-a"]).arg(app);
    if let Some(profile) = profile {
        let path = profile.to_str().ok_or("Claude 프로필 경로가 유효한 UTF-8이 아닙니다")?;
        cmd.arg("--args").arg(format!("--user-data-dir={path}"));
    }
    let status = cmd
        .status()
        .await
        .map_err(|e| format!("Claude 데스크톱 앱 실행 실패: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Claude 데스크톱 앱 실행 실패 ({status})"))
    }
}

#[cfg(any(target_os = "macos", test))]
struct ClaudeProcesses {
    target: Option<u32>,
    count: usize,
}

#[cfg(any(target_os = "macos", test))]
impl ClaudeProcesses {
    fn from_ps(ps: &str, profile: Option<&Path>) -> Self {
        Self {
            target: match profile {
                Some(dir) => find_running_claude_profile_pid_in_ps(ps, dir),
                None => find_default_claude_pid_in_ps(ps),
            },
            count: count_running_claude_main_pids_in_ps(ps),
        }
    }

    fn sole_target(&self, pid: u32) -> bool {
        self.count == 1 && self.target == Some(pid)
    }

    fn can_open_default(&self, profile: Option<&Path>) -> bool {
        profile.is_none() && (self.count == 0 || (self.count == 1 && self.target.is_some()))
    }

    #[cfg(target_os = "macos")]
    async fn inspect(profile: Option<&Path>) -> Result<Self, String> {
        let processes = Command::new("/bin/ps")
            .args(["-xww", "-o", "pid=,command="])
            .stdin(std::process::Stdio::null())
            .env_remove("COLUMNS")
            .output()
            .await
            .map_err(|e| format!("Claude 프로세스 조회 실패: {e}"))?;
        if !processes.status.success() {
            return Err(format!("Claude 프로세스 조회 실패 ({})", processes.status));
        }
        Ok(Self::from_ps(
            &String::from_utf8_lossy(&processes.stdout),
            profile,
        ))
    }
}

// Serialize nocap launches so concurrent account and session requests see each other's windows.
#[cfg(target_os = "macos")]
static DESKTOP_LAUNCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(target_os = "macos")]
pub async fn launch_isolated_desktop_app(
    account: &AccountRecord,
) -> Result<(PathBuf, bool, bool), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let lock = DESKTOP_LAUNCH.lock().await;
    let app = find_claude_app_bundle()?;
    let data_dir = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .ok_or("데이터 디렉터리를 찾을 수 없습니다")?;
    let profile_dir = claude_app_profile_dir(&data_dir, account);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&profile_dir)
        .map_err(|e| format!("Claude 프로필 디렉터리 준비 실패: {e}"))?;
    if !is_valid_claude_profile_dir(&data_dir, &profile_dir) {
        return Err("Invalid Claude profile directory".into());
    }
    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("Claude 프로필 디렉터리 준비 실패: {e}"))?;
    claim_desktop_profile(&profile_dir, account)?;
    if let Err(err) = crate::local_isolation::enforce_claude_profile_dir_lockdown(&profile_dir) {
        tracing::warn!("Failed to pre-lock Claude isolated profile remote control: {err}");
    }
    let first_launch = !profile_dir.join("Cookies").exists();
    if let Some(pid) = ClaudeProcesses::inspect(Some(&profile_dir)).await?.target {
        drop(lock);
        let _ = focus_pid(pid).await;
        return Ok((profile_dir, true, false));
    }
    launch_claude_window(&app, Some(&profile_dir)).await?;
    let _ = wait_for_claude_pid(Some(&profile_dir)).await;
    drop(lock);
    Ok((profile_dir, false, first_launch))
}

#[cfg(not(target_os = "macos"))]
pub async fn launch_isolated_desktop_app(
    _account: &AccountRecord,
) -> Result<(PathBuf, bool, bool), String> {
    Err("Claude 데스크톱 앱 독립 프로필 실행은 현재 macOS에서만 지원됩니다".into())
}

#[cfg(target_os = "macos")]
mod apple_event {
    use std::ffi::{c_long, c_void};
    use std::ptr;

    // AEDataModel.h uses two-byte packing, including on 64-bit macOS.
    #[repr(C, packed(2))]
    struct AEDesc {
        descriptor_type: u32,
        data_handle: *mut c_void,
    }

    impl AEDesc {
        fn null() -> Self {
            Self {
                descriptor_type: u32::from_be_bytes(*b"null"),
                data_handle: ptr::null_mut(),
            }
        }
    }

    impl Drop for AEDesc {
        fn drop(&mut self) {
            // SAFETY: self is either a null descriptor or owns a descriptor initialized by AE.
            unsafe { AEDisposeDesc(self) };
        }
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn AECreateDesc(kind: u32, bytes: *const c_void, size: c_long, out: *mut AEDesc) -> i16;
        fn AECreateAppleEvent(
            class: u32,
            id: u32,
            target: *const AEDesc,
            return_id: i16,
            transaction: i32,
            event: *mut AEDesc,
        ) -> i16;
        fn AEPutParamPtr(
            event: *mut AEDesc,
            key: u32,
            kind: u32,
            bytes: *const c_void,
            size: c_long,
        ) -> i16;
        fn AESendMessage(
            event: *const AEDesc,
            reply: *mut AEDesc,
            mode: i32,
            timeout: c_long,
        ) -> i32;
        fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
    }

    fn check(status: i32) -> Result<(), i32> {
        if status == 0 { Ok(()) } else { Err(status) }
    }

    pub(super) fn send_gurl_apple_event_to_pid(pid: u32, url: &str) -> Result<(), i32> {
        const GURL: u32 = u32::from_be_bytes(*b"GURL");
        const NO_REPLY: i32 = 0x01;
        const CAN_INTERACT: i32 = 0x20;
        let mut target = AEDesc::null();
        let mut event = AEDesc::null();
        // SAFETY: AE copies the pid and UTF-8 bytes of the specified lengths. Both
        // descriptors live through the send; a null reply is permitted with kAENoReply.
        unsafe {
            check(
                AECreateDesc(
                    u32::from_be_bytes(*b"kpid"),
                    (&raw const pid).cast(),
                    size_of::<u32>() as c_long,
                    &mut target,
                )
                .into(),
            )?;
            check(AECreateAppleEvent(GURL, GURL, &target, -1, 0, &mut event).into())?;
            check(
                AEPutParamPtr(
                    &mut event,
                    u32::from_be_bytes(*b"----"),
                    u32::from_be_bytes(*b"utf8"),
                    url.as_ptr().cast(),
                    url.len() as c_long,
                )
                .into(),
            )?;
            check(AESendMessage(
                &event,
                ptr::null_mut(),
                NO_REPLY | CAN_INTERACT,
                -1,
            ))
        }
    }

    #[test]
    fn descriptor_matches_core_services_abi() {
        assert_eq!(size_of::<AEDesc>(), 12);
        assert_eq!(align_of::<AEDesc>(), 2);
        assert_eq!(std::mem::offset_of!(AEDesc, data_handle), 4);
    }
}

pub(crate) struct ClaudeWindowOpenResult {
    pub pid: Option<u32>,
    pub deep_linked: bool,
    pub paste_hint: Option<String>,
}

#[cfg(target_os = "macos")]
async fn open_claude_bundle(url: Option<&str>) -> bool {
    Command::new("/usr/bin/open")
        .args(["-b", "com.anthropic.claudefordesktop"])
        .args(url)
        .status()
        .await
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
async fn wait_for_claude_pid(profile: Option<&Path>) -> Result<Option<u32>, String> {
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        if let Some(pid) = ClaudeProcesses::inspect(profile).await?.target {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
pub(crate) async fn open_claude_profile_window(
    profile: Option<&Path>,
    deep_url: Option<&str>,
) -> Result<ClaudeWindowOpenResult, String> {
    use tokio::time::{Duration, sleep};

    let lock = DESKTOP_LAUNCH.lock().await;
    if let Some(dir) = profile {
        let mut bases = dirs::data_local_dir()
            .into_iter()
            .chain(dirs::home_dir().map(|h| h.join("Library/Application Support")));
        if !bases.any(|data| is_valid_claude_profile_dir(&data, dir))
        {
            return Err("Invalid Claude profile directory".into());
        }
    }
    let mut processes = ClaudeProcesses::inspect(profile).await?;
    let resume = deep_url.is_some_and(|u| u.starts_with("claude://resume"));
    if processes.can_open_default(profile) && resume {
        open_claude_bundle(None).await;
        sleep(Duration::from_millis(280)).await;
        processes = ClaudeProcesses::inspect(profile).await?;
    }
    if processes.can_open_default(profile) && open_claude_bundle(deep_url).await {
        let pid = match processes.target {
            Some(pid) => Some(pid),
            None => wait_for_claude_pid(profile).await?,
        };
        drop(lock);
        return Ok(ClaudeWindowOpenResult {
            pid,
            deep_linked: deep_url.is_some(),
            paste_hint: None,
        });
    }

    let (pid, freshly_launched) = if let Some(pid) = processes.target {
        (pid, false)
    } else {
        launch_claude_window(&find_claude_app_bundle()?, profile).await?;
        let pid = wait_for_claude_pid(profile)
            .await?
            .ok_or("Claude launched but its profile PID could not be identified")?;
        if deep_url.is_some() {
            sleep(Duration::from_millis(350)).await;
        }
        (pid, true)
    };
    // Release launch serialization before UI focus / AppleEvent consent prompts so an
    // unanswered macOS Automation dialog never stalls other Claude opens.
    drop(lock);

    let focused = focus_pid(pid).await.is_ok();
    let mut result = ClaudeWindowOpenResult {
        pid: Some(pid),
        deep_linked: false,
        paste_hint: None,
    };
    if let Some(url) = deep_url {
        if resume {
            sleep(Duration::from_millis(250)).await;
        }
        let max_attempts = if freshly_launched { 4 } else { 1 };
        let mut last_err = 0i32;
        let mut sent_ok = false;
        for attempt in 0..max_attempts {
            let owned_url = url.to_owned();
            let sent = tokio::task::spawn_blocking(move || {
                apple_event::send_gurl_apple_event_to_pid(pid, &owned_url)
            })
            .await
            .map_err(|e| format!("Claude AppleEvent task failed: {e}"))?;
            match sent {
                Ok(()) => {
                    sent_ok = true;
                    break;
                }
                Err(code) => {
                    last_err = code;
                    // Retry procNotFound (-600) briefly while a freshly launched Electron process registers its Mach port.
                    if code == -600 && attempt + 1 < max_attempts {
                        sleep(Duration::from_millis(350)).await;
                        continue;
                    }
                    break;
                }
            }
        }
        if sent_ok {
            result.deep_linked = true;
        } else {
            // LaunchServices can pick any running instance. Recheck identity as well
            // as count: the original process may have exited while awaiting consent.
            let sole_target = ClaudeProcesses::inspect(profile)
                .await
                .is_ok_and(|ps| ps.sole_target(pid));
            result.deep_linked = sole_target && open_claude_bundle(Some(url)).await;
            if !result.deep_linked {
                let action = if focused {
                    "Target Claude window focused."
                } else {
                    "Select the target Claude window."
                };
                result.paste_hint = Some(if matches!(last_err, -1743 | -1744) {
                    format!(
                        "{action} Allow nocap → Claude in macOS Automation settings to jump directly to the thread."
                    )
                } else {
                    format!(
                        "{action} Open the thread directly in that Claude window (AE status {last_err})."
                    )
                });
            }
        }
    } else if !focused {
        result.paste_hint = Some("Select the target Claude window.".into());
    }
    Ok(result)
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn open_claude_profile_window(
    _profile: Option<&Path>,
    _deep_url: Option<&str>,
) -> Result<ClaudeWindowOpenResult, String> {
    Err("Opening Claude Desktop windows requires macOS".into())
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeychainIdentityOverride {
    observed_oauth_account: Option<Value>,
    keychain: ActiveLocalIdentity,
}

fn keychain_identity_overrides() -> &'static StdMutex<HashMap<PathBuf, KeychainIdentityOverride>> {
    static MAP: OnceLock<StdMutex<HashMap<PathBuf, KeychainIdentityOverride>>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn local_config_snapshot(path: &Path) -> (ActiveLocalIdentity, Option<Value>) {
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
    let identity = ActiveLocalIdentity {
        org_uuid: field("/organizationUuid"),
        email: field("/emailAddress"),
        account_uuid: field("/accountUuid"),
    };
    (identity, oauth)
}

fn local_identity_at(path: &Path) -> ActiveLocalIdentity {
    local_config_snapshot(path).0
}

fn keychain_explicit_identity(payload: Option<&Value>) -> Option<ActiveLocalIdentity> {
    let payload = payload?;
    let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
    let account_uuid = string_at(Some(oauth), "/accountUuid").map(str::to_owned);
    let org_uuid = string_at(Some(oauth), "/organizationUuid").map(str::to_owned);
    (account_uuid.is_some() || org_uuid.is_some()).then_some(ActiveLocalIdentity {
        account_uuid,
        org_uuid,
        email: None,
    })
}

fn clear_keychain_identity_override(config_path: &Path) {
    keychain_identity_overrides()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(config_path);
}

/// Records when the macOS Keychain explicitly identifies a different account than `~/.claude.json`
/// (e.g. an external CLI/Desktop process overwrote `oauthAccount` without touching Keychain).
/// Automatically clears once Keychain matches `~/.claude.json` or lacks explicit UUIDs.
fn record_keychain_identity_observation(
    config_path: &Path,
    observed_oauth_account: Option<Value>,
    config_identity: &ActiveLocalIdentity,
    keychain_payload: Option<&Value>,
    conflicting_account: Option<&AccountRecord>,
) -> ActiveLocalIdentity {
    let mut map = keychain_identity_overrides()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() > 32 {
        map.clear();
    }
    if let Some(payload) = keychain_payload
        && let Some(kc_identity) = keychain_explicit_identity(Some(payload))
    {
        let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
        let conflicts = oauth_identity_conflicts(
            oauth,
            config_identity.org_uuid.as_deref(),
            config_identity.account_uuid.as_deref(),
        ) || conflicting_account.is_some_and(|acc| oauth_conflicts_with_account(oauth, acc));
        if conflicts {
            map.insert(
                config_path.to_path_buf(),
                KeychainIdentityOverride {
                    observed_oauth_account,
                    keychain: kc_identity.clone(),
                },
            );
            return kc_identity;
        }
    }
    map.remove(config_path);
    config_identity.clone()
}

fn effective_local_identity_at(path: &Path) -> ActiveLocalIdentity {
    let (config_identity, raw_oauth) = local_config_snapshot(path);
    let mut map = keychain_identity_overrides()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = map.get(path) {
        if entry.observed_oauth_account == raw_oauth {
            return entry.keychain.clone();
        }
        map.remove(path);
    }
    config_identity
}

#[cfg(test)]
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
        .map(|home| {
            let identity = effective_local_identity_at(&local_config_path(&home));
            (identity.org_uuid, identity.email)
        })
        .unwrap_or_default()
}

/// Reads the CLI account UUID along with its organization and email from local config
/// (or the last observed Keychain identity when `~/.claude.json` drifted out of sync).
pub fn read_active_local_full_identity() -> ActiveLocalIdentity {
    dirs::home_dir()
        .map(|home| effective_local_identity_at(&local_config_path(&home)))
        .unwrap_or_default()
}

const MILLISECOND_THRESHOLD: i64 = 10_000_000_000;

fn credentials_from_oauth(
    oauth: &Value,
    identity: &ActiveLocalIdentity,
) -> Option<AccountCredentials> {
    let token = oauth_access_token(oauth)?;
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

fn oauth_access_token(oauth: &Value) -> Option<&str> {
    string_at(Some(oauth), "/accessToken").or_else(|| string_at(Some(oauth), "/access_token"))
}

async fn local_keychain_credentials(include_keychain: bool) -> Result<Option<Vec<u8>>, String> {
    if include_keychain && cfg!(target_os = "macos") {
        find_keychain_item(&["-s", KEYCHAIN_SERVICE, "-w"]).await
    } else {
        Ok(None)
    }
}

fn freshest_login<'a>(
    file: Option<&'a Value>,
    keychain: Option<&'a Value>,
    prefer_keychain_on_tie: bool,
    identity: &ActiveLocalIdentity,
    account: Option<&AccountRecord>,
) -> Option<(AccountCredentials, &'a Value)> {
    let decode = |payload: &'a Value| {
        let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
        if account.is_some_and(|a| oauth_conflicts_with_account(oauth, a)) {
            return None;
        }
        Some((credentials_from_oauth(oauth, identity)?, oauth))
    };
    let file = file.and_then(decode);
    let keychain = keychain.and_then(decode);
    match (file, keychain) {
        (Some(f), Some(k)) => {
            if k.0.expires_at > f.0.expires_at
                || (k.0.expires_at == f.0.expires_at && prefer_keychain_on_tie)
            {
                Some(k)
            } else {
                Some(f)
            }
        }
        (f, k) => f.or(k),
    }
}

type LocalLogin = (AccountCredentials, Option<String>, Option<String>);

async fn local_login_with_identity(
    include_keychain: bool,
) -> Result<(ActiveLocalIdentity, Option<LocalLogin>), String> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let _lock = home_lock(&home, false).await?;
    local_login_with_identity_in(&home, local_keychain_credentials(include_keychain)).await
}

async fn local_login_with_identity_in(
    home: &Path,
    keychain: impl Future<Output = Result<Option<Vec<u8>>, String>>,
) -> Result<(ActiveLocalIdentity, Option<LocalLogin>), String> {
    let config_path = local_config_path(home);
    let (config_identity, raw_oauth) = local_config_snapshot(&config_path);
    let keychain = existing_credentials(keychain.await?.as_deref())?;
    let file = existing_credentials(
        read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref(),
    );
    if config_identity != local_identity_at(&config_path) {
        return Err("읽는 중 Claude 로컬 계정이 변경되었습니다".into());
    }
    let effective_identity = record_keychain_identity_observation(
        &config_path,
        raw_oauth,
        &config_identity,
        keychain.as_ref(),
        None,
    );
    let login = freshest_login(
        file.as_ref().ok().and_then(Option::as_ref),
        keychain.as_ref(),
        cfg!(target_os = "macos"),
        &effective_identity,
        None,
    );
    if login.is_none()
        && let Err(error) = file
    {
        return Err(error);
    }
    let mapped = login.map(|(creds, oauth)| {
        let plan = format_claude_plan(
            string_at(Some(oauth), "/subscriptionType"),
            string_at(Some(oauth), "/rateLimitTier"),
        );
        (creds, effective_identity.email.clone(), plan)
    });
    Ok((effective_identity, mapped))
}

#[cfg(test)]
async fn local_login_in(
    home: &Path,
    keychain: impl Future<Output = Result<Option<Vec<u8>>, String>>,
) -> Result<Option<LocalLogin>, String> {
    Ok(local_login_with_identity_in(home, keychain).await?.1)
}

/// Snapshot the CLI login and its effective identity under a single lock,
/// distinguishing an absent login from a failed read.
pub async fn read_local_auth_snapshot_checked()
-> Result<(ActiveLocalIdentity, Option<(AccountCredentials, Option<String>)>), String> {
    let (identity, login) = local_login_with_identity(true).await?;
    Ok((identity, login.map(|(creds, email, _)| (creds, email))))
}

/// Refreshes the in-memory Keychain split-brain observation cache once on startup.
pub async fn refresh_active_local_identity_cache() -> ActiveLocalIdentity {
    let _ = local_login_with_identity(true).await;
    read_active_local_full_identity()
}

pub async fn discover_local(include_keychain: bool) -> Option<AccountRecord> {
    let (credentials, email, plan) = local_login_with_identity(include_keychain).await.ok()?.1?;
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
        claimed_perks: vec![],
    })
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

/// Optional profile enrichment for the login being activated (reuses fresh 6h in-memory cache).
pub async fn fetch_profile_for_account(client: &Client, account: &AccountRecord) -> Option<Value> {
    fetch_profile_for_account_with_ttl(client, account, PROFILE_CACHE_TTL_SECS).await
}

async fn fetch_profile_for_account_with_ttl(
    client: &Client,
    account: &AccountRecord,
    ttl_secs: i64,
) -> Option<Value> {
    let now = Utc::now();
    if let Some(cached) = cached_profile_within(account, ttl_secs, now) {
        return Some(cached);
    }
    if is_profile_backed_off(&account.id, now) {
        return None;
    }
    match fetch_profile(client, access_token(account).ok()?).await {
        Ok(profile) => {
            store_cached_profile(account, &profile, now);
            Some(profile)
        }
        Err(err) => {
            let cooldown = if err.contains("429") {
                PROFILE_429_COOLDOWN_SECS
            } else {
                PROFILE_ERR_COOLDOWN_SECS
            };
            record_profile_backoff(&account.id, cooldown, now);
            None
        }
    }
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
) -> Result<(String, KeychainUndo, Option<Value>), String> {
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
    let undo = match &previous {
        Some(old) => KeychainUndo::Restore(keychain_write_line(&account, old)?),
        None => KeychainUndo::RemoveCreatedItem(account),
    };
    Ok((next, undo, previous))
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
    keychain: impl Future<Output = Result<Option<Value>, String>>,
    undo_keychain: impl Future<Output = Result<(), String>>,
) -> Result<Option<AccountCredentials>, String> {
    let outgoing = local_identity_at(&local_config_path(home));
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
    let old_keychain = keychain.await?;
    let publish = || {
        if read_optional_file(&path)? != previous
            || local_identity_at(&local_config_path(home)) != outgoing
        {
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
    clear_keychain_identity_override(&local_config_path(home));
    let effective_outgoing = keychain_explicit_identity(old_keychain.as_ref())
        .filter(|_| {
            old_keychain.as_ref().is_some_and(|v| {
                let oauth = v.get("claudeAiOauth").unwrap_or(v);
                oauth_identity_conflicts(
                    oauth,
                    outgoing.org_uuid.as_deref(),
                    outgoing.account_uuid.as_deref(),
                )
            })
        })
        .unwrap_or(outgoing);
    Ok(freshest_login(
        existing.as_ref(),
        old_keychain.as_ref(),
        cfg!(target_os = "macos"),
        &effective_outgoing,
        None,
    )
    .map(|(creds, _)| creds))
}

async fn home_lock(home: &Path, exclusive: bool) -> Result<fs::File, String> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    use tokio::time::{Duration, Instant, sleep};
    let dir = home.join(".claude");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options
        .open(dir.join(".nocap-auth.lock"))
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match result {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                sleep(Duration::from_millis(40)).await
            }
            Err(e) => return Err(format!("Claude 로컬 계정 잠금 실패: {e}")),
        }
    }
}

/// Switch the CLI login, backing up each existing file and publishing its identity last.
pub async fn activate_local_account_with_previous(
    account: &AccountRecord,
    profile: Option<&Value>,
) -> Result<(Option<String>, Option<AccountCredentials>), String> {
    let oauth = build_oauth_credentials(account, profile)?;
    let home = dirs::home_dir().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let account = account.clone();
    let profile = profile.cloned();
    // Finish the switch or rollback even if the initiating HTTP request is cancelled.
    let previous = tokio::spawn(async move {
        let _guard = LOCAL_AUTH.lock().await;
        let _lock = home_lock(&home, true).await?;
        #[cfg(target_os = "macos")]
        let (write, undo) = {
            let (line, undo, previous) = prepare_keychain_write(&home, &oauth).await?;
            (
                async move {
                    write_keychain(line).await?;
                    Ok(previous)
                },
                undo.apply(),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let (write, undo) = (std::future::ready(Ok(None)), std::future::ready(Ok(())));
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
    Ok((
        Some("새 Claude Code 세션에 즉시 적용 · 실행 중인 세션은 재시작 필요".into()),
        previous,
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
    local_identity_match(account, active) == LocalIdentityMatch::Match
}

#[derive(PartialEq, Eq)]
enum LocalIdentityMatch {
    Match,
    Mismatch,
    Unknown,
}

fn local_identity_match(
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> LocalIdentityMatch {
    let org = nonempty(
        account
            .credentials
            .as_ref()
            .and_then(|c| c.external_account_id.as_deref()),
    );
    let orgs = org.zip(nonempty(active.org_uuid.as_deref()));
    if orgs.is_some_and(|(a, b)| a != b) {
        return LocalIdentityMatch::Mismatch;
    }

    let saved_uuid = account
        .id
        .strip_prefix("claude-oauth-")
        .and_then(|id| uuid::Uuid::try_parse(id).ok());
    let matched =
        if let Some((saved, local)) = saved_uuid.zip(nonempty(active.account_uuid.as_deref())) {
            uuid::Uuid::try_parse(local).ok() == Some(saved)
        } else if let Some((saved, local)) =
            nonempty(account.email.as_deref()).zip(nonempty(active.email.as_deref()))
        {
            saved.eq_ignore_ascii_case(local)
        } else if orgs.is_some() {
            true
        } else {
            return LocalIdentityMatch::Unknown;
        };
    if matched {
        LocalIdentityMatch::Match
    } else {
        LocalIdentityMatch::Mismatch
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
        let older = live
            .expires_at
            .zip(saved.expires_at)
            .is_some_and(|(local, vault)| local < vault);
        if older && !(force_adopt_different_refresh && different_rotation) {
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
    keychain: impl Future<Output = Result<Option<Vec<u8>>, String>>,
) -> Option<String> {
    let config_path = local_config_path(home);
    let (config_identity, raw_oauth) = local_config_snapshot(&config_path);
    let effective_identity = effective_local_identity_at(&config_path);
    if !matches!(
        account.source,
        AccountSource::LocalAuto | AccountSource::OAuth
    ) || !matches_active_local_identity(account, &effective_identity)
    {
        return None;
    }
    let keychain = keychain
        .await
        .ok()?
        .as_deref()
        .and_then(decode_credential_json);
    let file = fs::read(home.join(".claude/.credentials.json"))
        .ok()
        .as_deref()
        .and_then(decode_credential_json);
    if config_identity != local_identity_at(&config_path) {
        return None;
    }
    let observed_identity = record_keychain_identity_observation(
        &config_path,
        raw_oauth,
        &config_identity,
        keychain.as_ref(),
        Some(account),
    );
    let (live, _) = freshest_login(
        file.as_ref(),
        keychain.as_ref(),
        cfg!(target_os = "macos"),
        &observed_identity,
        Some(account),
    )?;
    adopt_live_local_credentials(account, &observed_identity, live, force_adopt_different_refresh)
}

async fn pull_active_local_credentials(account: &mut AccountRecord) -> Option<String> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir()?;
    let _lock = home_lock(&home, false).await.ok()?;
    pull_matching_local_credentials(&home, account, false, local_keychain_credentials(true)).await
}

fn payload_identity_conflicts(
    payload: &Value,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> bool {
    let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
    oauth_identity_conflicts(
        oauth,
        active.org_uuid.as_deref(),
        active.account_uuid.as_deref(),
    ) || oauth_conflicts_with_account(oauth, account)
}

fn payload_shares_token(payload: &Value, account: &AccountRecord) -> bool {
    let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
    let Some(creds) = account.credentials.as_ref() else {
        return false;
    };
    string_at(Some(oauth), "/refreshToken")
        .zip(nonempty(creds.refresh_token.as_deref()))
        .is_some_and(|(a, b)| a == b)
        || oauth_access_token(oauth)
            .zip(nonempty(creds.access_token.as_deref()))
            .is_some_and(|(a, b)| a == b)
}

fn payload_is_foreign_account(
    payload: &Value,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
) -> bool {
    payload_identity_conflicts(payload, account, active) && !payload_shares_token(payload, account)
}

fn patch_existing_oauth_tokens(
    existing: Option<Value>,
    account: &AccountRecord,
    active: &ActiveLocalIdentity,
    response: Option<&RefreshResp>,
) -> Result<Value, String> {
    let mut payload = match existing {
        Some(value) => value,
        None => json!({"claudeAiOauth": build_oauth_credentials(account, None)?}),
    };
    if payload_identity_conflicts(&payload, account, active) {
        return Err("Claude 로컬 자격 증명의 계정이 일치하지 않습니다".into());
    }
    let root = payload
        .as_object_mut()
        .ok_or("Claude 자격 증명 JSON 형식 오류")?;
    let oauth = root.entry("claudeAiOauth").or_insert_with(|| json!({}));
    if !oauth.is_object() {
        return Err("Claude OAuth 자격 증명 JSON 형식 오류".into());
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
    if let Some(ttl) = response.and_then(|r| r.refresh_token_expires_in) {
        oauth["refresh_token_expires_in"] = json!(ttl);
        if oauth.get("refreshTokenExpiresIn").is_some() {
            oauth["refreshTokenExpiresIn"] = json!(ttl);
        }
    }
    if let Some(scope) = response.and_then(|r| r.scope.as_deref()) {
        oauth["scope"] = json!(scope);
        oauth["scopes"] = json!(scope.split_whitespace().collect::<Vec<_>>());
    }
    Ok(payload)
}

fn ensure_active_identity(home: &Path, active: &ActiveLocalIdentity) -> Result<(), String> {
    if local_identity_at(&local_config_path(home)) != *active {
        return Err("Claude 로컬 계정이 변경되었습니다".into());
    }
    Ok(())
}

fn read_credential_file(home: &Path) -> Result<Option<Value>, String> {
    existing_credentials(read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref())
}

// None means this installation uses only the file. A missing Keychain item still
// has an account name, and will be created from the file's payload.
type KeychainItem = Option<(String, Option<Value>)>;

struct MirrorSnapshot {
    file: Option<Value>,
    keychain: KeychainItem,
    mirror_file: bool,
}

impl MirrorSnapshot {
    /// Drops any local credential store that explicitly identifies a different account
    /// (and does not share our tokens). Returns `true` when all present local store(s) belong
    /// to another account so the refresh should proceed vault-only without modifying local stores.
    fn filter_foreign_stores(
        &mut self,
        account: &AccountRecord,
        active: &ActiveLocalIdentity,
    ) -> bool {
        let kc_val = self.keychain.as_ref().and_then(|(_, v)| v.as_ref());
        let kc_foreign = kc_val.is_some_and(|v| payload_is_foreign_account(v, account, active));
        let file_foreign = self
            .file
            .as_ref()
            .is_some_and(|v| payload_is_foreign_account(v, account, active));
        let has_foreign = kc_foreign || file_foreign;
        let has_matching =
            (kc_val.is_some() && !kc_foreign) || (self.file.is_some() && !file_foreign);
        if has_foreign && !has_matching {
            return true;
        }
        if kc_foreign {
            self.keychain = None;
        }
        if file_foreign {
            self.file = None;
            self.mirror_file = false;
        }
        false
    }

    fn pull(
        &self,
        account: &mut AccountRecord,
        active: &ActiveLocalIdentity,
        force: bool,
    ) -> Option<String> {
        let (live, _) = freshest_login(
            self.file.as_ref(),
            self.keychain.as_ref().and_then(|(_, v)| v.as_ref()),
            cfg!(target_os = "macos"),
            active,
            Some(account),
        )?;
        adopt_live_local_credentials(account, active, live, force)
    }

    async fn refresh<F: Future<Output = Result<RefreshResp, RefreshError>>>(
        &self,
        account: &mut AccountRecord,
        active: &ActiveLocalIdentity,
        refresh: &mut impl FnMut(String) -> F,
    ) -> Result<RefreshResp, RefreshError> {
        self.preflight(account, active)?;
        let response = refresh(refresh_token(account)?).await?;
        response.apply(account)?;
        Ok(response)
    }

    fn preflight(
        &self,
        account: &AccountRecord,
        active: &ActiveLocalIdentity,
    ) -> Result<(), String> {
        let Some((name, existing)) = &self.keychain else {
            return Ok(());
        };
        let seed = existing.as_ref().or(self.file.as_ref());
        let original_len = seed
            .map(|v| keychain_write_line(name, v))
            .transpose()?
            .map_or(0, |line| line.len());
        // The vault can have a refresh token but no expiry or access token yet.
        let mut probe = account.clone();
        let creds = probe
            .credentials
            .as_mut()
            .ok_or("Claude OAuth 자격 증명이 없습니다")?;
        creds.access_token.get_or_insert_with(|| "access".into());
        creds.expires_at = Some(Utc::now().timestamp() + 28_800);
        let patched = patch_existing_oauth_tokens(seed.cloned(), &probe, active, None)?;
        // Each extra payload byte needs two ASCII characters in the hex command.
        if keychain_write_line(name, &patched)?.len().max(original_len) + 2 * 128 >= 4096 {
            return Err("Claude Keychain 토큰 갱신을 위한 쓰기 공간이 부족합니다".into());
        }
        Ok(())
    }
}

fn check_mirror_token(
    expected: Option<&Value>,
    current: Option<&Value>,
    refreshed: &str,
) -> Result<(), String> {
    fn access(payload: &Value) -> Option<&str> {
        oauth_access_token(payload.get("claudeAiOauth").unwrap_or(payload))
    }
    if current.and_then(access) == Some(refreshed)
        || (current.is_some() == expected.is_some()
            && current.and_then(access) == expected.and_then(access))
    {
        Ok(())
    } else {
        Err("토큰 갱신 중 Claude 로컬 자격 증명이 변경되었습니다".into())
    }
}

async fn retry_mirror<F: Future<Output = Result<(), String>>>(
    operation: impl Fn() -> F,
) -> Result<(), String> {
    if operation().await.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        operation().await?;
    }
    Ok(())
}

async fn mirror_refreshed_tokens_to_local_locked<R, W>(
    home: &Path,
    account: &AccountRecord,
    expected_config: &ActiveLocalIdentity,
    active: &ActiveLocalIdentity,
    snapshot: &MirrorSnapshot,
    response: &RefreshResp,
    read_keychain: &impl Fn() -> R,
    write: &impl Fn(String) -> W,
) -> Result<(), String>
where
    R: Future<Output = Result<KeychainItem, String>>,
    W: Future<Output = Result<(), String>>,
{
    let refreshed = access_token(account)?;
    let keychain_result = if let Some((expected_name, expected)) = &snapshot.keychain {
        retry_mirror(|| async {
            let (name, current) = read_keychain()
                .await?
                .ok_or("Claude Keychain을 확인할 수 없습니다")?;
            ensure_active_identity(home, expected_config)?;
            if &name != expected_name {
                return Err("Claude Keychain 항목이 변경되었습니다".into());
            }
            check_mirror_token(expected.as_ref(), current.as_ref(), refreshed)?;
            let seed = current.or_else(|| snapshot.file.clone());
            let payload = patch_existing_oauth_tokens(seed, account, active, Some(response))?;
            write(keychain_write_line(&name, &payload)?).await
        })
        .await
    } else {
        Ok(())
    };
    let file_result = if snapshot.mirror_file {
        retry_mirror(|| async {
            let existing = read_credential_file(home)?;
            ensure_active_identity(home, expected_config)?;
            check_mirror_token(snapshot.file.as_ref(), existing.as_ref(), refreshed)?;
            if existing.is_none() && snapshot.keychain.is_some() {
                return Ok(());
            }
            let payload = patch_existing_oauth_tokens(existing, account, active, Some(response))?;
            let dir = home.join(".claude");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            atomic_write_private(
                &dir.join(".credentials.json"),
                &serde_json::to_vec(&payload).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())
        })
        .await
    } else {
        Ok(())
    };
    keychain_result.and(file_result)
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

pub async fn sync_with_mode(
    client: &Client,
    account: &mut AccountRecord,
    mode: super::SyncMode,
) -> Result<bool, String> {
    let now = Utc::now();
    if let Some(deadline) = check_rate_limit(&account.id, mode, now) {
        let wait_secs = (deadline - now).num_seconds().max(1);
        return match mode {
            super::SyncMode::Auto | super::SyncMode::Reset => {
                tracing::debug!(
                    "Skipping Claude {:?} sync for {} (429 backoff active, {}s remaining)",
                    mode,
                    account.id,
                    wait_secs
                );
                Ok(false)
            }
            super::SyncMode::Manual => Err("Claude API HTTP 429 Too Many Requests".to_owned()),
        };
    }

    if account.source == AccountSource::LocalAuto {
        pull_active_local_credentials(account).await;
    }
    if refresh_due(account, Utc::now().timestamp()) {
        if let Err(err) = refresh_oauth_token_with_local_sync(client, account).await {
            if err.contains("429") {
                record_429(&account.id, None, Utc::now());
            }
            return Err(err);
        }
    }

    let account_id = account.id.clone();
    let token = access_token(account)?.to_owned();
    let mut usage = fetch_usage_checked(client, &account_id, &token).await?;
    if usage.is_none() {
        // The CLI may have rotated the selected account while the usage request was in flight.
        if let Some(fresh) = pull_active_local_credentials(account)
            .await
            .filter(|t| t != &token)
        {
            usage = fetch_usage_checked(client, &account_id, &fresh).await?;
        }
    }
    if usage.is_none() && can_refresh_account(account) {
        if let Err(err) = refresh_oauth_token_with_local_sync(client, account).await {
            if err.contains("429") {
                record_429(&account.id, None, Utc::now());
            }
            return Err(err);
        }
        usage = fetch_usage_checked(client, &account_id, access_token(account)?).await?;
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

    // Optional profile enrichment (throttled to 6h for Auto/Reset and 10m for Manual so
    // routine usage syncs never double-hit Anthropic's OAuth endpoints while plan/billing updates stay fresh).
    let profile_now = Utc::now();
    let profile_ttl = profile_ttl_for_sync_mode(mode);
    let has_fresh_cache = cached_profile_within(account, profile_ttl, profile_now).is_some();
    let in_profile_backoff = is_profile_backed_off(&account.id, profile_now);
    if should_fetch_profile_during_sync(account, has_fresh_cache, in_profile_backoff)
        && let Some(profile) =
            fetch_profile_for_account_with_ttl(client, account, profile_ttl).await
    {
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
        let display_plan = profile
            .pointer("/organization/plan_display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("max"));
        if let Some(plan) = display_plan.map(str::to_owned).or_else(|| {
            format_claude_plan(
                profile
                    .pointer("/organization/organization_type")
                    .and_then(Value::as_str),
                profile
                    .pointer("/organization/rate_limit_tier")
                    .and_then(Value::as_str),
            )
        }) {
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

    Ok(true)
}

const RENEWAL_KEYS: &[&str] = &[
    "current_period_end",
    "next_billing_date",
    "billing_period_end",
    "subscription_renews_at",
    "renews_at",
];
const END_KEYS: &[&str] = &["cancels_at", "cancel_at", "subscription_ends_at", "ends_at"];

fn billing_fields<'a>(
    sections: &'a [Option<&'a Value>],
    keys: &'a [&'a str],
) -> impl Iterator<Item = &'a Value> {
    keys.iter().flat_map(move |key| {
        sections
            .iter()
            .flatten()
            .filter_map(move |section| section.get(*key))
    })
}

fn billing_date(value: &Value) -> Option<NaiveDate> {
    let instant = if let Some(text) = value.as_str().map(str::trim) {
        if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            return (text.len() == 10).then_some(date);
        }
        DateTime::parse_from_rfc3339(text).ok()?.to_utc()
    } else {
        let seconds = value
            .as_i64()
            .or_else(|| value.as_f64().map(|n| n.floor() as i64))?;
        DateTime::from_timestamp(seconds, 0)?
    };
    // Reject out-of-range epochs (including contemporary millisecond timestamps).
    if !(0..=9999).contains(&instant.year()) {
        return None;
    }
    let date = instant.with_timezone(&Local).date_naive();
    (0..=9999).contains(&date.year()).then_some(date)
}

fn billing_auto_renew(sections: &[Option<&Value>]) -> Option<bool> {
    let cancel_flags = || {
        billing_fields(
            sections,
            &["cancel_at_period_end", "subscription_cancel_at_period_end"],
        )
        .filter_map(Value::as_bool)
    };
    let renew_flags =
        || billing_fields(sections, &["will_renew", "auto_renew"]).filter_map(Value::as_bool);
    let statuses = || {
        billing_fields(sections, &["subscription_status", "status"])
            .filter_map(|value| nonempty(value.as_str()))
    };
    if cancel_flags().any(|v| v)
        || renew_flags().any(|v| !v)
        || billing_fields(sections, &["cancels_at", "cancel_at", "ends_at"])
            .any(|v| billing_date(v).is_some())
        || statuses().any(|s| {
            ["canceled", "cancelled", "expired"]
                .iter()
                .any(|end| s.eq_ignore_ascii_case(end))
        })
    {
        return Some(false);
    }
    if statuses().any(|s| s.eq_ignore_ascii_case("active") || s.eq_ignore_ascii_case("trialing")) {
        return Some(true);
    }
    (renew_flags().next().is_some() || cancel_flags().next().is_some()).then_some(true)
}

fn exact_billing_date(sections: &[Option<&Value>], auto_renew: bool) -> Option<NaiveDate> {
    let (first, second) = if auto_renew {
        (RENEWAL_KEYS, END_KEYS)
    } else {
        (END_KEYS, RENEWAL_KEYS)
    };
    billing_fields(sections, first)
        .chain(billing_fields(sections, second))
        .find_map(billing_date)
}

/// Prefer exact OAuth dates. Claude web auto-sync can also supply an exact date
/// when the profile contains only a monthly anchor or a free-account signup stub.
fn apply_profile_billing(profile: &Value, account: &mut AccountRecord) {
    if account.billing.renewal_source.as_deref() == Some("manual") {
        return;
    }
    let Some(org) = profile.get("organization") else {
        return;
    };
    let sections = [Some(org), org.get("subscription"), org.get("billing")];
    let auto_renew = billing_auto_renew(&sections).unwrap_or_else(|| {
        // Preserve OAuth's inactive status for other reported subscription states.
        let has_status = billing_fields(&sections, &["subscription_status", "status"])
            .any(|v| nonempty(v.as_str()).is_some());
        !has_status && account.billing.auto_renew
    });
    if let Some(date) = exact_billing_date(&sections, auto_renew) {
        account.billing.renewal_day = Some(date.day() as u8);
        account.billing.next_renewal_date = Some(date.to_string());
        account.billing.auto_renew = auto_renew;
        account.billing.renewal_source = Some("api".into());
        return;
    }
    if !matches!(
        account.billing.renewal_source.as_deref(),
        None | Some("api_anchor")
    ) {
        return;
    }
    account.billing.auto_renew = auto_renew;
    if let Some(created_str) = org.get("subscription_created_at").and_then(Value::as_str) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(created_str) {
            let is_signup_stub = profile
                .pointer("/account/created_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|acct_dt| (dt - acct_dt).num_seconds().abs() <= 120);
            if is_signup_stub {
                if account.billing.renewal_source.as_deref() == Some("api_anchor") {
                    account.billing.renewal_day = None;
                    account.billing.next_renewal_date = None;
                    account.billing.renewal_source = None;
                }
                return;
            }
            let local_dt = dt.with_timezone(&Local);
            account.billing.renewal_day = Some(local_dt.day() as u8);
            account.billing.next_renewal_date = None;
            account.billing.renewal_source = Some("api_anchor".into());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeWebBillingMatch {
    pub next_renewal_date: String,
    pub renewal_day: u8,
    pub auto_renew: bool,
    pub plan_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ClaudeWebBillingParseOutcome {
    #[serde(skip)]
    Matched(ClaudeWebBillingMatch),
    EmailMismatch {
        expected_email: String,
        detected_email: String,
    },
    AccountMismatch {
        expected_org_uuid: String,
        detected_org_uuid: String,
    },
    NotFound,
}

fn subscription_billing(json: &Value) -> Option<ClaudeWebBillingMatch> {
    let sections = [
        Some(json),
        json.get("subscription"),
        json.get("billing"),
        json.get("active_subscription"),
        json.get("stripe_subscription"),
    ];
    let auto_renew = billing_auto_renew(&sections).unwrap_or(true);
    let date = exact_billing_date(&sections, auto_renew)?;
    let plan_title = billing_fields(
        &sections,
        &[
            "plan_display_name",
            "plan_name",
            "product_name",
            "plan",
            "tier",
        ],
    )
    .find_map(|value| nonempty(value.as_str()));
    Some(ClaudeWebBillingMatch {
        next_renewal_date: date.to_string(),
        renewal_day: date.day() as u8,
        auto_renew,
        plan_title: plan_title.map(str::to_owned),
    })
}

fn billing_cue(text: &str) -> Option<(usize, bool)> {
    const END: &[&str] = &[
        "will end",
        "ends on",
        "cancels on",
        "cancel on",
        "expires on",
        "will not renew",
        "won't renew",
        "won’t renew",
        "canceled",
        "cancelled",
        "auto-renew off",
        "종료 예정",
        "구독이 종료",
        "구독 종료",
        "해지 예정",
        "취소 예정",
        "갱신 취소",
        "만료",
    ];
    const RENEW: &[&str] = &[
        "will renew",
        "renews",
        "next billing",
        "next payment",
        "billing date",
        "auto-renew",
        "다음 결제",
        "결제 예정",
        "자동 갱신",
        "갱신 예정",
        "갱신일",
        "결제일",
    ];
    let lower = text.to_ascii_lowercase();
    let first = |cues: &[&str]| cues.iter().filter_map(|cue| lower.find(cue)).min();
    first(END)
        .map(|i| (i, false))
        .or_else(|| first(RENEW).map(|i| (i, true)))
}

fn dom_plan_title(text: &str) -> Option<String> {
    let mut after_claude = false;
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if let Some(plan) = ["Ultra", "Max", "Pro"]
            .into_iter()
            .find(|p| p.eq_ignore_ascii_case(word))
        {
            return Some(if after_claude {
                format!("Claude {plan}")
            } else {
                plan.to_owned()
            });
        }
        after_claude = word.eq_ignore_ascii_case("Claude");
    }
    None
}

/// Parse one date at a word boundary and keep the remainder for date-only DOM labels.
fn dom_date_at(text: &str, today: NaiveDate) -> Option<(NaiveDate, &str)> {
    use chrono::format::{Parsed, StrftimeItems, parse_and_remainder};

    let formats: &[&str] = if text
        .as_bytes()
        .get(..4)
        .is_some_and(|s| s.iter().all(u8::is_ascii_digit))
    {
        &["%Y-%m-%d", "%Y. %m. %d", "%Y/%m/%d", "%Y년 %m월 %d일"]
    } else if text.starts_with(|c: char| c.is_ascii_digit()) {
        &["%d %B %Y", "%m월 %d일"]
    } else {
        &["%B %d, %Y", "%B %d"]
    };
    for fmt in formats {
        let mut parsed = Parsed::new();
        let Ok(rest) = parse_and_remainder(&mut parsed, text, StrftimeItems::new(fmt)) else {
            continue;
        };
        if rest.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return None;
        }
        if parsed.year().is_none() {
            let yesterday = today.pred_opt()?;
            let already_passed = (today.year(), parsed.month()?, parsed.day()?)
                < (yesterday.year(), yesterday.month(), yesterday.day());
            parsed
                .set_year(i64::from(today.year()) + i64::from(already_passed))
                .ok()?;
        }
        return Some((parsed.to_naive_date().ok()?, rest));
    }
    None
}

fn dom_billing_dates(text: &str, today: NaiveDate) -> impl DoubleEndedIterator<Item = NaiveDate> {
    text.char_indices().filter_map(move |(i, c)| {
        if !c.is_ascii_alphanumeric()
            || i > 0 && text.as_bytes()[i - 1].is_ascii_alphanumeric()
            || text[..i].trim_end().ends_with('년')
        {
            return None;
        }
        dom_date_at(&text[i..], today).map(|(date, _)| date)
    })
}

fn billing_statements(text: &str) -> impl Iterator<Item = &str> {
    // Keep the periods inside a Korean numeric date (e.g. "2027. 1. 5.").
    text.match_indices(['\n', '.', '!', '?', ';'])
        .filter(|&(i, sep)| {
            !(sep == "."
                && text[..i].ends_with(|c: char| c.is_ascii_digit())
                && text[i + 1..].trim_start_matches([' ', '\t']).starts_with(|c: char| {
                    c.is_ascii_digit() || c == '에'
                }))
        })
        .chain(std::iter::once((text.len(), "")))
        .scan(0, |start, (end, sep)| {
            let statement = text[*start..end].trim();
            *start = end + sep.len();
            Some(statement)
        })
        .filter(|s| !s.is_empty())
}

fn dom_billing(text: &str, today: NaiveDate) -> Option<ClaudeWebBillingMatch> {
    let mut statements = billing_statements(text).peekable();
    let mut candidate = None;
    while let Some(statement) = statements.next() {
        let Some((cue, auto_renew)) = billing_cue(statement) else {
            continue;
        };
        let (before, after) = statement.split_at(cue);
        let date = dom_billing_dates(after, today)
            .next()
            .or_else(|| dom_billing_dates(before, today).next_back())
            .or_else(|| {
                // The WebView can put the label and its value on adjacent lines.
                let (date, rest) = dom_date_at(statements.peek()?, today)?;
                rest.trim().is_empty().then_some(date)
            });
        if let Some(date) = date {
            if candidate.is_none() || !auto_renew {
                candidate = Some((statement, date, auto_renew));
            }
            if !auto_renew {
                break;
            }
        }
    }
    let (statement, date, auto_renew) = candidate?;
    Some(ClaudeWebBillingMatch {
        next_renewal_date: date.to_string(),
        renewal_day: date.day() as u8,
        auto_renew,
        plan_title: dom_plan_title(statement).or_else(|| dom_plan_title(text)),
    })
}

pub fn parse_claude_web_billing(
    expected_email: Option<&str>,
    expected_org_uuid: Option<&str>,
    detected_email: Option<&str>,
    detected_org_uuid: Option<&str>,
    subscription_json: Option<&Value>,
    body_text: Option<&str>,
) -> ClaudeWebBillingParseOutcome {
    use ClaudeWebBillingParseOutcome::*;
    let org_pair = nonempty(expected_org_uuid).zip(nonempty(detected_org_uuid));
    if let Some((expected, detected)) = org_pair {
        if !expected.eq_ignore_ascii_case(detected) {
            return AccountMismatch {
                expected_org_uuid: expected.to_owned(),
                detected_org_uuid: detected.to_owned(),
            };
        }
    }
    if let Some(expected) = nonempty(expected_email) {
        match nonempty(detected_email) {
            Some(detected) if !expected.eq_ignore_ascii_case(detected) => {
                return EmailMismatch {
                    expected_email: expected.to_owned(),
                    detected_email: detected.to_owned(),
                };
            }
            None if org_pair.is_none() => return NotFound,
            _ => {}
        }
    }
    subscription_json
        .and_then(subscription_billing)
        .or_else(|| dom_billing(body_text?, Local::now().date_naive()))
        .map_or(NotFound, Matched)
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

    let token = access_token(account)?.to_owned();

    let org_uuid = match organization_uuid(account, None) {
        Some(uuid) => uuid.to_owned(),
        None => {
            let profile = fetch_profile_for_account(client, account)
                .await
                .ok_or("Claude Organization UUID 조회 실패. 계정을 한 번 새로고침한 뒤 다시 시도해 주세요.")?;
            let uuid = string_at(Some(&profile), "/organization/uuid")
                .or_else(|| string_at(Some(&profile), "/organization/id"))
                .ok_or("Claude Organization UUID를 확인하지 못했습니다. 계정을 한 번 새로고침한 뒤 다시 시도해 주세요.")?
                .to_owned();
            if let Some(creds) = account.credentials.as_mut() {
                creds.external_account_id = Some(uuid.clone());
            }
            uuid
        }
    };

    let url = format!("https://api.anthropic.com/api/organizations/{org_uuid}/reset_rate_limits");
    let request = json!({
        "program": "cedar_ember",
        "grant_id": grant_id,
        "request_id": uuid::Uuid::new_v4().to_string(),
    });
    let redeem = async |token: &str| {
        client
            .post(&url)
            .bearer_auth(token)
            .header("Accept", "application/json")
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", USER_AGENT)
            .json(&request)
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await
            .map_err(|e| super::format_network_error("Claude 리셋권 발동", &e))
    };
    let mut resp = redeem(&token).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && can_refresh_account(account) {
        refresh_oauth_token_with_local_sync(client, account).await?;
        resp = redeem(access_token(account)?).await?;
    }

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
        "not_limited" if account.is_weekly_only() => Err(
            "현재 주간 한도에 도달하지 않아 발동할 수 없습니다 (주간 한도가 0%일 때 사용 가능)."
                .into(),
        ),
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
    refresh_token_expires_in: Option<u64>,
    scope: Option<String>,
}

enum RefreshError {
    Rejected(reqwest::StatusCode),
    Failed(String),
}

impl From<String> for RefreshError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<RefreshError> for String {
    fn from(error: RefreshError) -> Self {
        match error {
            RefreshError::Rejected(status) => format!("Claude 토큰 갱신 거부 (HTTP {status})"),
            RefreshError::Failed(error) => error,
        }
    }
}

impl RefreshResp {
    fn apply(&self, account: &mut AccountRecord) -> Result<(), String> {
        let token = nonempty(Some(&self.access_token))
            .ok_or("Claude 갱신 응답에 access token이 없습니다")?;
        let expiry = Utc::now()
            .timestamp()
            .checked_add(self.expires_in)
            .filter(|e| self.expires_in > 0 && e.checked_mul(1000).is_some())
            .ok_or("Claude 갱신 토큰 만료 시간 오류")?;
        let creds = account
            .credentials
            .as_mut()
            .ok_or("Claude OAuth 자격 증명이 없습니다")?;
        creds.access_token = Some(token.to_owned());
        if let Some(rt) = nonempty(self.refresh_token.as_deref()) {
            creds.refresh_token = Some(rt.to_owned());
        }
        creds.expires_at = Some(expiry);
        Ok(())
    }
}

fn refresh_token(account: &AccountRecord) -> Result<String, String> {
    nonempty(
        account
            .credentials
            .as_ref()
            .and_then(|c| c.refresh_token.as_deref()),
    )
    .map(str::to_owned)
    .ok_or_else(|| "Claude refresh token이 없어 재로그인이 필요합니다".into())
}

async fn refresh_oauth_token(client: &Client, rt: String) -> Result<RefreshResp, RefreshError> {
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
        return Err(RefreshError::Rejected(resp.status()));
    }
    resp.json()
        .await
        .map_err(|e| RefreshError::Failed(format!("Claude 토큰 파싱 오류: {e}")))
}

async fn refresh_oauth_token_with_local_sync(
    client: &Client,
    account: &mut AccountRecord,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let read = || async { existing_keychain_item().await.map(Some) };
    #[cfg(not(target_os = "macos"))]
    let read = || std::future::ready(Ok(None));
    #[cfg(target_os = "macos")]
    let write = write_keychain;
    #[cfg(not(target_os = "macos"))]
    let write = |_: String| std::future::ready(Err("Keychain을 사용할 수 없습니다".into()));

    refresh_oauth_token_in(dirs::home_dir().as_deref(), account, read, write, |rt| {
        refresh_oauth_token(client, rt)
    })
    .await
}

async fn refresh_oauth_token_in<R, W, F>(
    home: Option<&Path>,
    account: &mut AccountRecord,
    read_keychain: impl Fn() -> R,
    write_keychain: impl Fn(String) -> W,
    mut refresh: impl FnMut(String) -> F,
) -> Result<(), String>
where
    R: Future<Output = Result<KeychainItem, String>>,
    W: Future<Output = Result<(), String>>,
    F: Future<Output = Result<RefreshResp, RefreshError>>,
{
    let _guard = LOCAL_AUTH.lock().await;
    // An activation publishes identity last. Wait for any writer before deciding
    // whether this grant belongs to the CLI. Vault-only grants may run concurrently.
    let reader = match home {
        Some(home) => Some(home_lock(home, false).await?),
        None => None,
    };
    let config_path = home.map(local_config_path);
    let (config_identity, raw_oauth) = config_path
        .as_deref()
        .map(local_config_snapshot)
        .unwrap_or_default();
    let effective_active = config_path
        .as_deref()
        .map(effective_local_identity_at)
        .unwrap_or_default();
    match local_identity_match(account, &effective_active) {
        LocalIdentityMatch::Unknown if account.source == AccountSource::LocalAuto => {
            return Err("로컬 Claude 설정(~/.claude.json)을 확인할 수 없어 안전을 위해 토큰 갱신을 보류했습니다".into());
        }
        LocalIdentityMatch::Match => {}
        _ => {
            drop(reader);
            drop(_guard);
            return refresh(refresh_token(account)?).await?.apply(account);
        }
    }
    let home = home.ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let config_path = config_path.ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    drop(reader);
    let _lock = home_lock(home, true).await?;
    ensure_active_identity(home, &config_identity)?;
    let was_due = refresh_due(account, Utc::now().timestamp());
    let previous_access = access_token(account).ok().map(str::to_owned);
    let usable_pull = |account: &AccountRecord, pulled: Option<String>| {
        pulled.is_some()
            && (was_due || pulled != previous_access)
            && account
                .credentials
                .as_ref()
                .and_then(|c| c.expires_at)
                .is_some_and(|t| t > Utc::now().timestamp() + 120)
    };
    let read_snapshot = async |account: &AccountRecord| {
        let mut snapshot = MirrorSnapshot {
            keychain: read_keychain().await?,
            file: read_credential_file(home)?,
            mirror_file: true,
        };
        ensure_active_identity(home, &config_identity)?;
        let observed = record_keychain_identity_observation(
            &config_path,
            raw_oauth.clone(),
            &config_identity,
            snapshot.keychain.as_ref().and_then(|(_, v)| v.as_ref()),
            Some(account),
        );
        let vault_only = snapshot.filter_foreign_stores(account, &observed);
        Ok::<_, String>((snapshot, observed, vault_only))
    };

    let (mut snapshot, mut active, vault_only) = read_snapshot(account).await?;
    if vault_only {
        tracing::warn!(
            "Claude local credential store belongs to a different account than ~/.claude.json; refreshing {} vault-only without overwriting local credentials",
            account.id
        );
        drop(_lock);
        drop(_guard);
        return refresh(refresh_token(account)?).await?.apply(account);
    }
    let pulled = snapshot.pull(account, &active, false);
    if usable_pull(account, pulled) {
        return Ok(());
    }

    let response = match snapshot.refresh(account, &active, &mut refresh).await {
        Ok(response) => response,
        Err(
            rejected @ RefreshError::Rejected(
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED,
            ),
        ) => {
            let vault_snapshot = account.credentials.clone();
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let (next_snapshot, next_active, next_vault_only) = read_snapshot(account).await?;
            snapshot = next_snapshot;
            active = next_active;
            if next_vault_only {
                return Err(rejected.into());
            }
            // Keep an unproven local pair off the caller's record, even across cancellation.
            let mut trial = account.clone();
            let pulled = snapshot.pull(&mut trial, &active, true);
            let pair_changed = vault_snapshot
                .as_ref()
                .zip(trial.credentials.as_ref())
                .is_some_and(|(vault, local)| {
                    vault.access_token != local.access_token
                        || vault.refresh_token != local.refresh_token
                });
            if pulled.is_none() || !pair_changed {
                return Err(rejected.into());
            }
            if usable_pull(&trial, pulled) {
                account.credentials = trial.credentials;
                return Ok(());
            }
            match snapshot.refresh(&mut trial, &active, &mut refresh).await {
                Ok(response) => {
                    account.credentials = trial.credentials;
                    response
                }
                Err(_) => {
                    account.credentials = vault_snapshot;
                    return Err(rejected.into());
                }
            }
        }
        Err(e) => return Err(e.into()),
    };
    // The issuer has rotated the token. Keep this new pair even if mirroring fails.
    mirror_refreshed_tokens_to_local_locked(
        home,
        account,
        &config_identity,
        &active,
        &snapshot,
        &response,
        &read_keychain,
        &write_keychain,
    )
    .await
}

enum UsageFetch {
    Ok(Value),
    Unauthorized,
    RateLimited {
        status: reqwest::StatusCode,
        retry_after_header: Option<String>,
    },
}

/// Paces usage calls and tracks per-account 429 backoff while letting 401 recover credentials.
async fn fetch_usage_checked(
    client: &Client,
    account_id: &str,
    token: &str,
) -> Result<Option<Value>, String> {
    pace_usage_request().await;
    match fetch_usage(client, token).await? {
        UsageFetch::Ok(val) => {
            clear_429(account_id);
            Ok(Some(val))
        }
        UsageFetch::Unauthorized => Ok(None),
        UsageFetch::RateLimited {
            status,
            retry_after_header,
        } => {
            let now = Utc::now();
            let state = record_429(account_id, retry_after_header.as_deref(), now);
            bump_usage_pace_after_429().await;
            let wait_secs = (state.auto_retry_after - now).num_seconds().max(0);
            tracing::warn!(
                "Claude usage API returned {status} for {account_id} (streak={}, auto backoff={}s)",
                state.consecutive_429s,
                wait_secs
            );
            Err(format!("Claude API HTTP {status}"))
        }
    }
}

/// A 401 permits credential recovery. Propagate other errors without retrying.
async fn fetch_usage(client: &Client, token: &str) -> Result<UsageFetch, String> {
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
        return Ok(UsageFetch::Unauthorized);
    }
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after_header = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        return Ok(UsageFetch::RateLimited {
            status: resp.status(),
            retry_after_header,
        });
    }
    if !resp.status().is_success() {
        return Err(format!("Claude API HTTP {}", resp.status()));
    }
    resp.json::<Value>()
        .await
        .map(UsageFetch::Ok)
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

fn parse_one_window(
    v: &Value,
    usage_key: &str,
    id: &str,
    label: &str,
    secs: u64,
) -> Option<QuotaWindow> {
    let used = v.get(usage_key).and_then(Value::as_f64)?;
    let resets_at = v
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
            if let Some(w) = parse_one_window(v, "utilization", key, label, secs) {
                windows.push(w);
            }
        }
    }

    if let Some(limits) = obj.get("limits").and_then(Value::as_array) {
        for lim in limits {
            if lim.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
                continue;
            }
            let Some(model) = lim
                .pointer("/scope/model/display_name")
                .and_then(Value::as_str)
                .map(str::trim)
            else {
                continue;
            };
            let slug = model
                .split(|c: char| !c.is_alphanumeric())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("-")
                .to_lowercase();
            let id = format!("claude-{slug}-weekly");
            if slug.is_empty() || windows.iter().any(|w| w.id == id) {
                continue;
            }
            if let Some(w) = parse_one_window(lim, "percent", &id, &format!("{model} Weekly"), SEVEN_D)
            {
                windows.push(w);
            }
        }
    }

    // A scoped Fable limit may include a model version in its slug.
    let has_fable = windows.iter().any(|w| w.id.split('-').any(|part| part == "fable"));
    if !has_fable
        && let Some(w) = obj.get("seven_day_overage_included").and_then(|v| {
            parse_one_window(v, "utilization", "claude-fable-weekly", "Fable Weekly", SEVEN_D)
        })
    {
        windows.push(w);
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

        let clears_keys: Vec<String> = grant
            .get("clears")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let clears_summary: Option<String> = (!clears_keys.is_empty()).then(|| {
            let names: Vec<&str> = clears_keys
                .iter()
                .map(|k| match k.as_str() {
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
        });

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
                effective_expires_at: None,
                cutoff_by_subscription: None,
                survival_policy: None,
                clears: clears_keys.clone(),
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

struct EphemeralClaudeConfigDir(PathBuf);

impl EphemeralClaudeConfigDir {
    fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("nocap-claude-5h-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&path)?;
        }
        Ok(Self(path))
    }
}

impl Drop for EphemeralClaudeConfigDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn five_hour_command(bin: &Path, enriched_path: &str, config_dir: &Path, token: &str) -> Command {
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
    // Isolate config writes (oauthAccount, backups, policy-limits) so pinging account A
    // never clobbers the user's real ~/.claude.json while Keychain holds account B.
    .env("CLAUDE_CONFIG_DIR", config_dir)
    .env("CLAUDE_CODE_OAUTH_TOKEN", token)
    .env_remove("ANTHROPIC_API_KEY")
    .env_remove("ANTHROPIC_AUTH_TOKEN")
    .env_remove("ANTHROPIC_BASE_URL")
    .env_remove("CLAUDE_CODE_USE_BEDROCK")
    .env_remove("CLAUDE_CODE_USE_VERTEX")
    .env_remove("CLAUDE_CODE_USE_FOUNDRY")
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);
    cmd
}

/// Sends a minimal 1-token ping to kick off Claude's 5-hour rolling session timer.
///
/// Primary path uses the official first-party `claude` CLI with an isolated `CLAUDE_CONFIG_DIR`,
/// `--no-session-persistence`, `--disable-slash-commands`, `--tools ""`, and `--model haiku` in
/// `/tmp` so ZERO chat history, project hooks, or `~/.claude.json` identity state are touched.
/// Falls back to the OAuth Messages API if CLI is absent or isolation fails.
pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    if account.is_weekly_only() {
        return Err(super::WEEKLY_ONLY_START_ERROR.into());
    }
    if refresh_due(account, Utc::now().timestamp()) {
        // A token near expiry can still be used if proactive refresh is unavailable.
        let _ = refresh_oauth_token_with_local_sync(client, account).await;
    }
    let token = access_token(account)?;

    // 1. Official 1st-party Claude Code CLI (isolated config dir, no session history, zero tools, haiku)
    if let Some(bin) = find_claude_binary()
        && let Ok(isolated_dir) = EphemeralClaudeConfigDir::new()
    {
        let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        let enriched_path = format!(
            "{}/.local/bin:{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            home.display(),
            home.display()
        );
        let mut cmd = five_hour_command(&bin, &enriched_path, &isolated_dir.0, token);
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

    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        record_429(&account.id, retry_after.as_deref(), Utc::now());
    }
    if !resp.status().is_success() {
        return Err(format!("Claude 5h 시동 거부 (HTTP {})", resp.status()));
    }
    Ok("Claude API (haiku)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Session5hMode;
    use crate::providers::find_idle_5h_windows;
    use chrono::Duration;
    use std::{cell::Cell, future::ready};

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

    #[tokio::test]
    async fn ultra_weekly_only_payload_rejects_both_timer_entry_points() {
        let mut account = fixture_account();
        account.plan = Some("Claude Ultra".into());
        account.billing.monthly_cost = Some(200.0);
        // Empty credentials keep the fixture connected and make token lookup fail if reached.
        account.credentials = Some(serde_json::from_value(json!({})).unwrap());
        account.windows = parse_windows(&json!({
            "five_hour": null,
            "seven_day": {"utilization": 25},
            "seven_day_overage_included": {"utilization": 60}
        })).unwrap();
        assert_eq!(account.windows.len(), 2);
        assert_eq!(account.windows[0].id, "seven_day");
        let fable = &account.windows[1];
        assert_eq!(fable.id, "claude-fable-weekly");
        assert_eq!(fable.label, "Fable Weekly");
        assert_eq!(fable.remaining_percent, Some(40.0));
        assert_eq!(account.session_5h_mode(), Session5hMode::WeeklyOnly);
        account.windows.push(QuotaWindow {
            id: "manual-session".into(),
            label: "Session (5h)".into(),
            used_percent: Some(0.0),
            remaining_percent: Some(100.0),
            resets_at: None,
            window_seconds: Some(18_000),
            extra_note: None,
        });
        assert_eq!(account.session_5h_mode(), Session5hMode::WeeklyOnly);
        assert!(find_idle_5h_windows(&account, Utc::now()).is_empty());
        let client = Client::new();
        let expected = Err(crate::providers::WEEKLY_ONLY_START_ERROR.to_owned());
        assert_eq!(
            crate::providers::start_5h_window(&client, &mut account, None).await,
            expected
        );
        assert_eq!(start_5h_window(&client, &mut account).await, expected);
    }

    #[test]
    fn max_5x_needs_a_reported_idle_five_hour_window() {
        let mut account = fixture_account();
        account.plan = Some("Max 5x".into());
        let mut payload = json!({"seven_day": {"utilization": 10}});
        account.windows = parse_windows(&payload).unwrap();
        assert_eq!(account.session_5h_mode(), Session5hMode::Capped);
        assert!(find_idle_5h_windows(&account, Utc::now()).is_empty());

        payload["five_hour"] = json!({"utilization": 0, "resets_at": null});
        account.windows = parse_windows(&payload).unwrap();
        assert_eq!(account.session_5h_mode(), Session5hMode::Capped);
        assert_eq!(
            find_idle_5h_windows(&account, Utc::now()),
            vec![("five_hour".into(), "Session (5h)".into())]
        );
    }

    #[test]
    fn reordered_scoped_limits_keep_their_ids_and_take_precedence_over_legacy_fable() {
        let fable = json!({
            "kind": "weekly_scoped", "scope": {"model": {"display_name": "Fable"}}, "percent": 30
        });
        let sonnet = json!({
            "kind": "weekly_scoped", "scope": {"model": {"display_name": "Sonnet 4.5"}}, "percent": 10
        });
        for limits in [json!([fable, sonnet]), json!([sonnet, fable])] {
            let windows = parse_windows(&json!({
                "seven_day_overage_included": {"utilization": 90},
                "limits": limits
            })).unwrap();
            assert_eq!(windows.len(), 2);
            for (id, remaining) in [
                ("claude-fable-weekly", 70.0),
                ("claude-sonnet-4-5-weekly", 90.0),
            ] {
                let w = windows.iter().find(|w| w.id == id).unwrap();
                assert_eq!(w.remaining_percent, Some(remaining));
                assert_eq!(w.window_seconds, Some(604_800));
            }
        }
    }

    #[test]
    fn legacy_fable_is_used_only_when_scoped_fable_is_missing_or_unusable() {
        let mut payload = json!({
            "seven_day_overage_included": {"utilization": 90},
            "limits": [{
                "kind": "weekly_scoped", "scope": {"model": {"display_name": "Fable 5.2"}},
                "percent": null
            }]
        });
        let fallback = parse_windows(&payload).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "claude-fable-weekly");
        assert_eq!(fallback[0].used_percent, Some(90.0));
        payload["limits"][0]["percent"] = json!(0);
        let scoped = parse_windows(&payload).unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].id, "claude-fable-5-2-weekly");
        assert_eq!(scoped[0].used_percent, Some(0.0));
    }

    #[test]
    fn desktop_profile_paths_are_stable_and_confined_to_one_component() {
        let data = Path::new("/fixture/Application Support");
        let base = data.join("nocap/claude-profiles");
        let mut account = fixture_account();
        for (email, folder) in [
            ("../evil", "evil-2d6afc71"),
            ("a+b@x.com", "a_b_x.com-cbef0d20"),
            ("a_b@x.com", "a_b_x.com-b6ee04c7"),
            (" A+B@X.COM ", "a_b_x.com-cbef0d20"),
        ] {
            account.email = Some(email.into());
            assert_eq!(claude_app_profile_dir(data, &account), base.join(folder));
        }
        account.id = "../ID/A".into();
        for email in [None, Some("  ".into())] {
            account.email = email;
            assert_eq!(
                claude_app_profile_dir(data, &account),
                base.join("id_a-f5794aab")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_profile_refuses_a_different_owner_even_if_the_folder_matches() {
        let profile = TempHome::new();
        let mut account = fixture_account();
        claim_desktop_profile(&profile.0, &account).unwrap();
        let original = account.email.take();
        account.email = Some("another@example.test".into());
        assert!(claim_desktop_profile(&profile.0, &account).is_err());
        account.email = original;
        claim_desktop_profile(&profile.0, &account).unwrap();
        assert_private(&profile.0.join(".nocap-owner"));
    }

    #[test]
    fn desktop_profile_slugs_collapse_strip_and_limit_characters() {
        let mut account = fixture_account();
        let long_slug = "a".repeat(48);
        for (email, slug) in [
            ("/../_.한글@_%", "account"),
            ("._A++@__B..._", "a_b"),
            (&format!("{long_slug}tail"), long_slug.as_str()),
        ] {
            account.email = Some(email.into());
            let path = claude_app_profile_dir(Path::new("/fixture"), &account);
            let (prefix, hash) = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .rsplit_once('-')
                .unwrap();
            assert_eq!(prefix, slug);
            assert_eq!(hash.len(), 8);
            assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn desktop_process_matches_the_exact_profile_including_spaces() {
        let app = "/Users/Test User/Applications/Claude.app/Contents/MacOS/Claude";
        let profile = Path::new("/fixture/Application Support/profile");
        let arg = format!("--user-data-dir={}", profile.display());
        for rest in ["", " --lang=en"] {
            let ps = format!(
                "  17 {app} {arg}-2\n  invalid {app} {arg}\n    42\t{app} --flag\t{arg}{rest}"
            );
            assert_eq!(
                find_running_claude_profile_pid_in_ps(&ps, profile),
                Some(42)
            );
        }
    }

    #[test]
    fn desktop_process_rejects_helpers_renderers_and_partial_arguments() {
        let app = "/Applications/Claude.app/Contents/MacOS/Claude";
        let helper = "/Applications/Claude.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper";
        let profile = Path::new("/fixture/Application Support/profile");
        let arg = format!("--user-data-dir={}", profile.display());
        for command in [
            format!("{app} Helper {arg}"),
            format!("{helper} {arg}"),
            format!("{app} --type=renderer {arg}"),
            format!("{app} {arg} --type=gpu-process"),
            format!("{app} {arg}-2"),
            format!("{app} {arg}2"),
            format!("{app} --other={arg}"),
            format!("{app}Tool {arg}"),
            format!("/bin/echo {app} {arg}"),
        ] {
            assert_eq!(
                find_running_claude_profile_pid_in_ps(&format!(" 42 {command}"), profile),
                None,
                "{command}"
            );
        }
    }

    #[test]
    fn default_and_isolated_window_routing_uses_only_main_processes() {
        let app = "/Applications/Claude.app/Contents/MacOS/Claude";
        let a = Path::new("/fixture/Application Support/profile");
        let b = Path::new("/fixture/Application Support/profile two");
        let default = format!("11 {app}");
        let isolated = format!("12 {app} --user-data-dir={}", b.display());
        let noise = format!("15 {app} Helper\n16 {app} --type=renderer\n0 {app}\n17 /bin/echo {app}\n18 {app}Tool");
        for args in ["", " --lang=en --flag"] {
            let ps = format!("{noise}\n{default}{args}");
            assert_eq!(find_default_claude_pid_in_ps(&ps), Some(11));
            assert_eq!(count_running_claude_main_pids_in_ps(&ps), 1);
            assert!(ClaudeProcesses::from_ps(&ps, None).can_open_default(None));
        }
        let only_b = ClaudeProcesses::from_ps(&isolated, Some(b));
        assert!(only_b.sole_target(12));
        assert!(!only_b.sole_target(11));
        assert!(!only_b.can_open_default(Some(b)));
        assert!(!ClaudeProcesses::from_ps(&isolated, None).can_open_default(None));
        assert_eq!(find_default_claude_pid_in_ps(&isolated), None);
        assert_eq!(find_running_claude_profile_pid_in_ps(&isolated, a), None);
        assert!(ClaudeProcesses::from_ps(&noise, None).can_open_default(None));
        let ps = format!(
            "{isolated}\n{noise}\n13 {app} --user-data-dir={} --lang=en\n{default}",
            a.display()
        );
        assert_eq!(count_running_claude_main_pids_in_ps(&ps), 3);
        for (profile, pid) in [(None, 11), (Some(a), 13), (Some(b), 12)] {
            let processes = ClaudeProcesses::from_ps(&ps, profile);
            assert_eq!(processes.target, Some(pid));
            assert!(!processes.sole_target(pid));
            assert!(!processes.can_open_default(profile));
        }
    }

    #[cfg(unix)]
    #[test]
    fn validates_direct_profile_children_and_rejects_symlinks_and_traversal() {
        use std::os::unix::fs::symlink;
        let home = TempHome::new();
        let base = home.0.join("nocap/claude-profiles");
        let profile = base.join("profile one");
        fs::create_dir_all(profile.join("nested")).unwrap();
        fs::write(base.join("file"), []).unwrap();
        symlink(&home.0, base.join("escape")).unwrap();
        assert!(is_valid_claude_profile_dir(&home.0, &profile));
        for invalid in [
            base.clone(),
            base.join("file"),
            base.join("missing"),
            base.join("escape"),
            base.join("escape/"),
            base.join("escape/."),
            profile.join("nested"),
            profile.join("../profile one"),
            base.join(".."),
            home.0.clone(),
        ] {
            assert!(
                !is_valid_claude_profile_dir(&home.0, &invalid),
                "{invalid:?}"
            );
        }
        let elsewhere = TempHome::new();
        symlink(home.0.join("nocap"), elsewhere.0.join("nocap")).unwrap();
        assert!(!is_valid_claude_profile_dir(
            &elsewhere.0,
            &elsewhere.0.join("nocap/claude-profiles/profile one")
        ));
        fs::rename(&base, home.0.join("moved")).unwrap();
        symlink(home.0.join("moved"), &base).unwrap();
        assert!(!is_valid_claude_profile_dir(&home.0, &profile));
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
        let isolated = EphemeralClaudeConfigDir::new().unwrap();
        let isolated_path = isolated.0.clone();
        assert!(isolated_path.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&isolated_path).unwrap().permissions().mode() & 0o777, 0o700);
        }
        for source in [AccountSource::OAuth, AccountSource::LocalAuto] {
            account.source = source;
            let token = access_token(&account).unwrap();
            let cmd = five_hour_command(
                Path::new("synthetic-claude"),
                "/synthetic",
                &isolated_path,
                token,
            );
            let env_val = |name: &str| {
                cmd.as_std()
                    .get_envs()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.and_then(|v| v.to_str()))
            };
            assert_eq!(env_val("CLAUDE_CODE_OAUTH_TOKEN"), Some(Some(token)));
            assert_eq!(
                env_val("CLAUDE_CONFIG_DIR"),
                Some(isolated_path.to_str())
            );
            assert_eq!(env_val("ANTHROPIC_API_KEY"), Some(None));
            assert_eq!(env_val("ANTHROPIC_BASE_URL"), Some(None));
            assert!(cmd.as_std().get_args().all(|arg| arg != token));
        }
        drop(isolated);
        assert!(!isolated_path.exists());
        for value in [None, Some(" ".into())] {
            account.credentials.as_mut().unwrap().access_token = value;
            assert!(access_token(&account).is_err());
        }
    }

    #[tokio::test]
    async fn split_brain_foreign_keychain_refreshes_vault_only_and_tracks_true_owner() {
        const UUID_A: &str = "11111111-1111-4111-8111-111111111111";
        const UUID_B: &str = "22222222-2222-4222-8222-222222222222";
        let home = TempHome::new();
        let config_path = home.0.join(".claude.json");
        update_claude_json_file(
            &config_path,
            json!({
                "accountUuid": UUID_A,
                "organizationUuid": "org-a",
                "emailAddress": "a@example.test",
                "profileFetchedAt": 1000
            }),
        )
        .unwrap();

        let mut account_a = fixture_account();
        account_a.id = format!("claude-oauth-{UUID_A}");
        account_a.credentials.as_mut().unwrap().expires_at = Some(1);

        let mut account_b = fixture_account();
        account_b.id = format!("claude-oauth-{UUID_B}");
        account_b.email = Some("b@example.test".into());
        account_b.credentials.as_mut().unwrap().access_token = Some("b-access".into());
        account_b.credentials.as_mut().unwrap().refresh_token = Some("b-refresh".into());
        account_b.credentials.as_mut().unwrap().external_account_id = Some("org-b".into());
        account_b.credentials.as_mut().unwrap().expires_at = Some(1);

        let keychain_b = json!({
            "claudeAiOauth": {
                "accessToken": "b-access",
                "refreshToken": "b-refresh",
                "expiresAt": 1000,
                "accountUuid": UUID_B,
                "organizationUuid": "org-b"
            }
        });

        // 1. Account A matches ~/.claude.json, but Keychain explicitly belongs to Account B:
        //    A must refresh vault-only without failing or overwriting Keychain, and nocap must
        //    record that Keychain actually belongs to B.
        let writes = Cell::new(0);
        let calls = Cell::new(0);
        refresh_oauth_token_in(
            Some(&home.0),
            &mut account_a,
            || ready(Ok(Some(("test".into(), Some(keychain_b.clone()))))),
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(()))
            },
            |rt| {
                assert_eq!(rt, "fixture-refresh");
                calls.set(calls.get() + 1);
                ready(Ok(grant()))
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(writes.get(), 0);
        assert_eq!(access_token(&account_a).unwrap(), "renewed");

        let observed = effective_local_identity_at(&config_path);
        assert_eq!(observed.account_uuid.as_deref(), Some(UUID_B));
        assert_eq!(observed.org_uuid.as_deref(), Some("org-b"));

        // 2. Refreshing Account B now recognizes it as the active Keychain owner and mirrors
        //    its rotated token back into Keychain even while ~/.claude.json still says A.
        refresh_oauth_token_in(
            Some(&home.0),
            &mut account_b,
            || ready(Ok(Some(("test".into(), Some(keychain_b.clone()))))),
            |line| {
                writes.set(writes.get() + 1);
                let hex = line.split_whitespace().last().unwrap();
                let payload = decode_credential_json(hex.as_bytes()).unwrap();
                assert_eq!(payload["claudeAiOauth"]["accountUuid"], UUID_B);
                assert_eq!(payload["claudeAiOauth"]["accessToken"], "renewed");
                assert_eq!(payload["claudeAiOauth"]["refreshToken"], "renewed-refresh");
                ready(Ok(()))
            },
            |rt| {
                assert_eq!(rt, "b-refresh");
                ready(Ok(grant()))
            },
        )
        .await
        .unwrap();
        assert_eq!(writes.get(), 1);
        assert_eq!(access_token(&account_b).unwrap(), "renewed");

        // 3. Updating ~/.claude.json (e.g. external `claude login`) invalidates the override.
        update_claude_json_file(
            &config_path,
            json!({
                "accountUuid": UUID_A,
                "organizationUuid": "org-a",
                "emailAddress": "a@example.test",
                "profileFetchedAt": 2000
            }),
        )
        .unwrap();
        let after_login = effective_local_identity_at(&config_path);
        assert_eq!(after_login.account_uuid.as_deref(), Some(UUID_A));
        assert_eq!(after_login.org_uuid.as_deref(), Some("org-a"));

        // 4. Safety check: if a conflicting Keychain entry actually shares our refresh token,
        //    abort before spending the token instead of silently desyncing it.
        let mut shared_conflict = keychain_b.clone();
        shared_conflict["claudeAiOauth"]["refreshToken"] = json!("renewed-refresh");
        let shared_calls = Cell::new(0);
        let err = refresh_oauth_token_in(
            Some(&home.0),
            &mut account_a,
            || ready(Ok(Some(("test".into(), Some(shared_conflict.clone()))))),
            |_| ready(Ok(())),
            |_| {
                shared_calls.set(shared_calls.get() + 1);
                ready(Ok(grant()))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "Claude 로컬 자격 증명의 계정이 일치하지 않습니다");
        assert_eq!(shared_calls.get(), 0);
    }

    #[tokio::test]
    async fn split_brain_mixed_stores_only_mirrors_matching_store() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let foreign_file = json!({
            "claudeAiOauth": {
                "accessToken": "other-access",
                "refreshToken": "other-refresh",
                "expiresAt": 1000,
                "accountUuid": "account-b",
                "organizationUuid": "org-b"
            }
        });
        fs::write(&disk, foreign_file.to_string()).unwrap();

        let mut account = fixture_account();
        account.credentials.as_mut().unwrap().expires_at = Some(1);
        let matching_keychain = json!({
            "claudeAiOauth": {
                "accessToken": "fixture-access",
                "refreshToken": "fixture-refresh",
                "expiresAt": 1000,
                "accountUuid": "account-a",
                "organizationUuid": "org-a"
            }
        });
        let writes = Cell::new(0);
        refresh_oauth_token_in(
            Some(&home.0),
            &mut account,
            || ready(Ok(Some(("test".into(), Some(matching_keychain.clone()))))),
            |_| {
                writes.set(writes.get() + 1);
                ready(Ok(()))
            },
            |_| ready(Ok(grant())),
        )
        .await
        .unwrap();
        assert_eq!(writes.get(), 1);
        assert_eq!(access_token(&account).unwrap(), "renewed");
        // Foreign file must remain completely untouched.
        assert_eq!(read_json(&disk), foreign_file);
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
                pull_matching_local_credentials(&home.0, &mut account, false, ready(Ok(None)))
                    .await
                    .is_none()
            );
            assert_eq!(account.credentials, saved);
        }
        oauth["accountUuid"] = json!("account-a");
        oauth["organizationUuid"] = json!("other-org");
        write_login(&oauth);
        assert!(
            pull_matching_local_credentials(&home.0, &mut account, false, ready(Ok(None)))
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
            pull_matching_local_credentials(&home.0, &mut account, false, ready(Ok(None)))
                .await
                .as_deref(),
            Some("rotated")
        );
        // A refresh performed by nocap must survive the next read of the expired CLI file.
        oauth["expiresAt"] = json!(1);
        oauth["refreshToken"] = json!("expired-refresh");
        write_login(&oauth);
        assert!(
            pull_matching_local_credentials(&home.0, &mut account, false, ready(Ok(None)))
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
                Ok(Some(bytes))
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
            Ok(Some(br#"{"claudeAiOauth":{"accessToken":"other-access","refreshToken":"other-refresh"}}"#.to_vec()))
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
            patch_existing_oauth_tokens(Some(original.clone()), &account, &active, None).unwrap(),
            expected
        );
        account.credentials.as_mut().unwrap().refresh_token = None;
        expected["claudeAiOauth"]["refreshToken"] = json!("old-refresh");
        assert_eq!(
            patch_existing_oauth_tokens(Some(original.clone()), &account, &active, None).unwrap(),
            expected
        );
        let mut other = original;
        other["claudeAiOauth"]["accountUuid"] = json!("account-b");
        assert!(patch_existing_oauth_tokens(Some(other), &account, &active, None).is_err());
    }

    fn grant() -> RefreshResp {
        serde_json::from_value(json!({
            "access_token":"renewed", "refresh_token":"renewed-refresh", "expires_in":3600,
            "refresh_token_expires_in":86400, "scope":"user:profile user:inference"
        }))
        .unwrap()
    }

    fn login_payload(access: &str, refresh: &str, expiry: i64) -> Value {
        json!({"claudeAiOauth":{"accessToken":access,"refreshToken":refresh,"expiresAt":expiry}})
    }

    #[tokio::test]
    async fn stale_local_pair_only_retried_after_rejection_and_rolled_back_on_failure() {
        use reqwest::StatusCode;
        for (status, retry, success) in [
            (StatusCode::BAD_REQUEST, "error", false),
            (StatusCode::UNAUTHORIZED, "empty", false),
            (StatusCode::BAD_REQUEST, "expired", false),
            (StatusCode::UNAUTHORIZED, "grant", true),
            (StatusCode::SERVICE_UNAVAILABLE, "unused", false),
        ] {
            let home = active_oauth_home();
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(Utc::now().timestamp() + 3600);
            let saved = account.credentials.clone();
            let local = login_payload("stale-access", "stale-refresh", 1);
            let mut attempts = vec![];
            let result = refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || ready(Ok(Some(("test".into(), Some(local.clone()))))),
                |_| ready(Ok(())),
                |rt| {
                    attempts.push(rt);
                    ready(if attempts.len() == 1 {
                        Err(RefreshError::Rejected(status))
                    } else {
                        match retry {
                            "error" => Err(RefreshError::Failed("fixture error".into())),
                            "empty" => Ok(RefreshResp {
                                access_token: " ".into(),
                                ..grant()
                            }),
                            "expired" => Ok(RefreshResp {
                                expires_in: 0,
                                ..grant()
                            }),
                            "grant" => Ok(grant()),
                            _ => panic!("unexpected retry"),
                        }
                    })
                },
            )
            .await;
            assert_eq!(attempts[0], "fixture-refresh");
            if status.is_server_error() {
                assert_eq!(attempts.len(), 1);
            } else {
                assert_eq!(attempts, ["fixture-refresh", "stale-refresh"]);
            }
            assert_eq!(result.is_ok(), success);
            if success {
                assert_eq!(access_token(&account).unwrap(), "renewed");
            } else {
                assert_eq!(account.credentials, saved);
            }
        }
    }

    #[tokio::test]
    async fn refresh_race_repulls_only_a_changed_pair_and_reuses_fresh_cli_access() {
        for (rotate, expected_ok) in [(false, false), (true, true)] {
            let home = active_oauth_home();
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(1);
            let disk = home.0.join(".claude/.credentials.json");
            let mut calls = 0;
            let result = refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || ready(Ok(None)),
                |_| ready(Ok(())),
                |_| {
                    calls += 1;
                    if rotate {
                        fs::write(
                            &disk,
                            login_payload("cli", "cli-refresh", Utc::now().timestamp() + 3600)
                                .to_string(),
                        )
                        .unwrap();
                    }
                    ready(Err(RefreshError::Rejected(
                        reqwest::StatusCode::BAD_REQUEST,
                    )))
                },
            )
            .await;
            assert_eq!(calls, 1);
            assert_eq!(result.is_ok(), expected_ok);
            assert_eq!(
                access_token(&account).unwrap(),
                if rotate { "cli" } else { "fixture-access" }
            );
        }
    }

    #[tokio::test]
    async fn skips_refresh_for_fresh_pull_but_refreshes_an_already_rejected_access_token() {
        let home = active_oauth_home();
        let mut account = fixture_account();
        account.credentials.as_mut().unwrap().expires_at = Some(1);
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        fs::write(
            &disk,
            login_payload("fresh-cli", "cli-refresh", Utc::now().timestamp() + 3600).to_string(),
        )
        .unwrap();
        let mut attempts = 0;
        for expected in [0, 1] {
            refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || ready(Ok(None)),
                |_| ready(Ok(())),
                |_| {
                    attempts += 1;
                    ready(Ok(grant()))
                },
            )
            .await
            .unwrap();
            assert_eq!(attempts, expected);
        }
        assert_eq!(read_json(&disk)["claudeAiOauth"]["accessToken"], "renewed");
        #[cfg(unix)]
        assert_private(&disk);
    }

    #[tokio::test]
    async fn unsafe_keychain_aborts_before_spending_the_refresh_token() {
        for pad in [1850, 4096] {
            let home = active_oauth_home();
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(1);
            let mut local = login_payload("fixture-access", "fixture-refresh", 1);
            local["padding"] = json!("x".repeat(pad));
            let mut calls = 0;
            let error = refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || ready(Ok(Some(("test".into(), Some(local.clone()))))),
                |_| ready(Err("unexpected mirror".into())),
                |_| {
                    calls += 1;
                    ready(Ok(grant()))
                },
            )
            .await
            .unwrap_err();
            assert!(error.contains("Keychain"));
            assert_eq!(calls, 0);
        }
    }

    #[tokio::test]
    async fn keychain_read_failure_aborts_active_refresh_before_http() {
        let home = active_oauth_home();
        let mut account = fixture_account();
        let saved = account.credentials.clone();
        let mut attempts = 0;
        let error = refresh_oauth_token_in(
            Some(&home.0),
            &mut account,
            || ready(Err("synthetic Keychain timeout".into())),
            |_| ready(Ok(())),
            |_| {
                attempts += 1;
                ready(Ok(grant()))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error, "synthetic Keychain timeout");
        assert_eq!(attempts, 0);
        assert_eq!(account.credentials, saved);
    }

    #[tokio::test]
    async fn local_auto_with_unknown_identity_defers_refresh() {
        let home = TempHome::new();
        let mut account = fixture_account();
        account.source = AccountSource::LocalAuto;
        let mut calls = 0;
        for config in [None, Some("{}"), Some("bad JSON")] {
            if let Some(bytes) = config {
                fs::write(home.0.join(".claude.json"), bytes).unwrap();
            }
            let result = refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || ready(Ok(None)),
                |_| ready(Ok(())),
                |_| {
                    calls += 1;
                    ready(Ok(grant()))
                },
            )
            .await;
            assert_eq!(
                result.unwrap_err(),
                "로컬 Claude 설정(~/.claude.json)을 확인할 수 없어 안전을 위해 토큰 갱신을 보류했습니다"
            );
        }
        assert_eq!(calls, 0);
    }

    #[tokio::test]
    async fn mirror_rechecks_token_and_identity_and_retries_transient_writes() {
        for change in ["none", "token", "identity", "persistent error"] {
            let home = active_oauth_home();
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(1);
            let reads = Cell::new(0);
            let writes = Cell::new(0);
            let refreshed = Cell::new(0);
            let result = refresh_oauth_token_in(
                Some(&home.0),
                &mut account,
                || {
                    assert!(LOCAL_AUTH.try_lock().is_err());
                    let n = reads.get();
                    reads.set(n + 1);
                    if n == 2 && change == "identity" {
                        update_claude_json_file(
                            &home.0.join(".claude.json"),
                            json!({"emailAddress":"b@example.test"}),
                        )
                        .unwrap();
                    }
                    let access = if n >= 2 && change == "token" {
                        "other"
                    } else {
                        "fixture-access"
                    };
                    let mut payload = login_payload(access, "fixture-refresh", 1);
                    payload["unknown"] = json!(n);
                    ready(Ok(Some(("test".into(), Some(payload)))))
                },
                |line: String| {
                    assert!(LOCAL_AUTH.try_lock().is_err());
                    writes.set(writes.get() + 1);
                    let result = if writes.get() == 1 || change == "persistent error" {
                        Err("test write failure".into())
                    } else {
                        let hex = line.split_whitespace().last().unwrap();
                        let payload = decode_credential_json(hex.as_bytes()).unwrap();
                        assert_eq!(payload["unknown"], 2);
                        assert_eq!(
                            payload["claudeAiOauth"]["scope"],
                            "user:profile user:inference"
                        );
                        assert_eq!(
                            payload["claudeAiOauth"]["scopes"],
                            json!(["user:profile", "user:inference"])
                        );
                        assert_eq!(payload["claudeAiOauth"]["refresh_token_expires_in"], 86400);
                        Ok(())
                    };
                    ready(result)
                },
                |_| {
                    assert!(LOCAL_AUTH.try_lock().is_err());
                    refreshed.set(refreshed.get() + 1);
                    ready(Ok(grant()))
                },
            )
            .await;
            assert_eq!(result.is_ok(), change == "none");
            assert_eq!(
                writes.get(),
                if matches!(change, "token" | "identity") {
                    1
                } else {
                    2
                }
            );
            assert_eq!(refreshed.get(), 1);
            assert_eq!(
                account.credentials.unwrap().refresh_token.as_deref(),
                Some("renewed-refresh")
            );
            assert!(!home.0.join(".claude/.credentials.json").exists());
        }
    }

    #[tokio::test]
    async fn file_only_mirror_preserves_a_concurrent_cli_switch() {
        let home = active_oauth_home();
        let mut account = fixture_account();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let original = login_payload("fixture-access", "fixture-refresh", 1);
        let switched = login_payload("other", "other-refresh", 10);
        fs::write(&disk, original.to_string()).unwrap();
        let result = refresh_oauth_token_in(
            Some(&home.0),
            &mut account,
            || ready(Ok(None)),
            |_| ready(Ok(())),
            |_| {
                update_claude_json_file(
                    &home.0.join(".claude.json"),
                    json!({"emailAddress":"b@example.test"}),
                )
                .unwrap();
                fs::write(&disk, switched.to_string()).unwrap();
                ready(Ok(grant()))
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(read_json(&disk), switched);
        assert_eq!(access_token(&account).unwrap(), "renewed");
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
        switch(false, Ok(None)).await.unwrap();
        assert!(config.exists() && !disk.exists());
        switch(true, Ok(None)).await.unwrap();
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
        switch(false, Ok(None)).await.unwrap();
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
        switch(false, Ok(None)).await.unwrap_err();
        assert_eq!(fs::read(&disk).unwrap(), b"invalid");
        assert_eq!(fs::read(&config).unwrap(), previous);
    }

    #[tokio::test]
    async fn discovers_complete_file_or_keychain_credentials() {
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
        let (creds, email, plan) = local_login_in(&home.0, ready(Ok(None)))
            .await
            .unwrap()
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
        let (creds, _, _) = local_login_in(&home.0, ready(Ok(Some(bytes))))
            .await
            .unwrap()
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
            Ok(Some(payload.to_string().into_bytes()))
        })
        .await;
        assert!(changed.is_err());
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
                Ok(None)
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
    #[tokio::test]
    async fn shared_auth_lock_waits_for_transient_contention_and_reports_timeout() {
        let home = TempHome::new();
        let writer = home_lock(&home.0, true).await.unwrap();
        assert_private(&home.0.join(".claude/.nocap-auth.lock"));
        let ((), reader) = tokio::join!(
            async {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                drop(writer);
            },
            home_lock(&home.0, false)
        );
        let _reader = reader.unwrap();
        let _other_reader = home_lock(&home.0, false).await.unwrap();
        assert!(
            home_lock(&home.0, true)
                .await
                .unwrap_err()
                .contains("잠금 실패")
        );
    }

    #[tokio::test]
    async fn checked_login_propagates_keychain_failure_with_a_readable_file() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        fs::write(&disk, login_payload("file", "file-refresh", 1).to_string()).unwrap();
        assert_eq!(
            local_login_in(&home.0, ready(Err("test timeout".into())))
                .await
                .unwrap_err(),
            "test timeout"
        );
    }

    #[tokio::test]
    async fn freshest_credentials_win_for_discovery_and_pull_including_macos_ties() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let file = login_payload("file", "file-refresh", 20);
        fs::write(&disk, file.to_string()).unwrap();
        for (expiry, mac_winner) in [(19, "file"), (20, "keychain"), (21, "keychain")] {
            let keychain = login_payload("keychain", "keychain-refresh", expiry);
            let (chosen, _) = freshest_login(
                Some(&file),
                Some(&keychain),
                true,
                &ActiveLocalIdentity::default(),
                None,
            )
            .unwrap();
            assert_eq!(chosen.access_token.as_deref(), Some(mac_winner));
            let winner = if expiry == 20 && !cfg!(target_os = "macos") {
                "file"
            } else {
                mac_winner
            };
            let bytes = keychain.to_string().into_bytes();
            let (login, _, _) = local_login_in(&home.0, ready(Ok(Some(bytes.clone()))))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(login.access_token.as_deref(), Some(winner));
            let mut account = fixture_account();
            account.credentials.as_mut().unwrap().expires_at = Some(1);
            assert_eq!(
                pull_matching_local_credentials(
                    &home.0,
                    &mut account,
                    false,
                    ready(Ok(Some(bytes)))
                )
                .await
                .as_deref(),
                Some(winner)
            );
        }
    }

    #[tokio::test]
    async fn activation_returns_the_outgoing_pair_observed_at_overwrite() {
        let target = fixture_account();
        for file_is_newer in [false, true] {
            let home = active_oauth_home();
            let disk = home.0.join(".claude/.credentials.json");
            fs::create_dir(disk.parent().unwrap()).unwrap();
            let old = login_payload("old", "old-refresh", 1);
            fs::write(&disk, old.to_string()).unwrap();
            // Simulate the CLI rotation after target profile fetch.
            let file = login_payload("file", "file-refresh", if file_is_newer { 30 } else { 10 });
            fs::write(&disk, file.to_string()).unwrap();
            let keychain = login_payload("keychain", "keychain-refresh", 20);
            let outgoing = switch_local_files(
                &home.0,
                &target,
                None,
                build_oauth_credentials(&target, None).unwrap(),
                false,
                ready(Ok(Some(keychain))),
                ready(Ok(())),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                outgoing.access_token.as_deref(),
                Some(if file_is_newer { "file" } else { "keychain" })
            );
            assert_eq!(
                outgoing.refresh_token.as_deref(),
                Some(if file_is_newer {
                    "file-refresh"
                } else {
                    "keychain-refresh"
                })
            );
            assert_eq!(
                outgoing.expires_at,
                Some(if file_is_newer { 30 } else { 20 })
            );
            assert_eq!(
                read_json(&disk)["claudeAiOauth"]["accessToken"],
                "fixture-access"
            );
        }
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

    fn expected_web_bill(
        date: &str,
        auto_renew: bool,
        plan: Option<&str>,
    ) -> ClaudeWebBillingParseOutcome {
        ClaudeWebBillingParseOutcome::Matched(ClaudeWebBillingMatch {
            next_renewal_date: date.into(),
            renewal_day: date.parse::<NaiveDate>().unwrap().day() as u8,
            auto_renew,
            plan_title: plan.map(str::to_owned),
        })
    }

    #[test]
    fn web_subscription_prefers_structured_dates_and_converts_instants_to_local_time() {
        let instant = DateTime::from_timestamp(1797552000, 0).unwrap();
        let local = instant.with_timezone(&Local).date_naive().to_string();
        for (section, key, value) in [
            (None, "current_period_end", json!(instant.to_rfc3339())),
            (Some("subscription"), "next_billing_date", json!(1797552000)),
            (Some("billing"), "billing_period_end", json!(1797552000.75)),
            (
                Some("active_subscription"),
                "subscription_renews_at",
                json!(instant.to_rfc3339()),
            ),
            (Some("stripe_subscription"), "renews_at", json!(1797552000)),
        ] {
            let fields = json!({key: value, "plan_name": "Synthetic tier", "status": "trialing"});
            let payload = section.map_or_else(|| fields.clone(), |name| json!({name: fields}));
            let body = "Your subscription will end on Dec 28, 2026";
            assert_eq!(
                parse_claude_web_billing(None, None, None, None, Some(&payload), Some(body)),
                expected_web_bill(&local, true, Some("Synthetic tier")),
                "{key} in {section:?}"
            );
        }
    }

    #[test]
    fn web_subscription_cancellation_wins_across_sections_and_prefers_end_date() {
        for signal in [
            json!({"cancel_at_period_end": true}),
            json!({"will_renew": false}),
            json!({"auto_renew": false}),
            json!({"status": "CANCELED"}),
            json!({"status": "cancelled"}),
            json!({"status": "expired"}),
            json!({"cancels_at": "2026-12-28"}),
            json!({"cancel_at": "2026-12-28"}),
            json!({"ends_at": "2026-12-28"}),
        ] {
            let payload = json!({
                "status": "active", "will_renew": true, "current_period_end": "2027-01-05",
                "stripe_subscription": signal,
                "billing": {"subscription_ends_at": "2026-12-28", "plan_display_name": "Claude Pro"}
            });
            assert_eq!(
                parse_claude_web_billing(None, None, None, None, Some(&payload), None),
                expected_web_bill("2026-12-28", false, Some("Claude Pro")),
                "{signal}"
            );
        }
        let payload = json!({
            "current_period_end": "invalid", "ends_at": null, "cancels_at": false,
            "subscription": {"current_period_end": "2027-01-05", "subscription_ends_at": "2026-12-28"}
        });
        assert_eq!(
            parse_claude_web_billing(None, None, None, None, Some(&payload), None),
            expected_web_bill("2027-01-05", true, None)
        );
    }

    #[test]
    fn web_dom_parses_english_and_korean_billing_statements() {
        for (body, date, renew, title) in [
            (
                "Your Claude Ultra plan will renew on Jan 5, 2027",
                "2027-01-05",
                true,
                Some("Claude Ultra"),
            ),
            (
                "Your subscription will end on Dec 28, 2026",
                "2026-12-28",
                false,
                None,
            ),
            ("다음 결제일: 2027년 1월 5일", "2027-01-05", true, None),
            (
                "2026년 12월 28일에 구독이 종료됩니다",
                "2026-12-28",
                false,
                None,
            ),
            ("2026. 12. 28.에 구독이 종료됩니다", "2026-12-28", false, None),
            (
                "Max\nNext payment: January 5, 2027",
                "2027-01-05",
                true,
                Some("Max"),
            ),
            (
                "Your Pro plan renews on 15 Dec 2026.",
                "2026-12-15",
                true,
                Some("Pro"),
            ),
            (
                "Claude Max\nBilling date\n2027-01-05",
                "2027-01-05",
                true,
                Some("Claude Max"),
            ),
            (
                "Ultra 자동 갱신 취소 예정: 2026. 12. 28.",
                "2026-12-28",
                false,
                Some("Ultra"),
            ),
            (
                "Claude Pro will not renew on 2026/12/28",
                "2026-12-28",
                false,
                Some("Claude Pro"),
            ),
            (
                "Invoice 2025-11-30. Next billing: 2026.12.15",
                "2026-12-15",
                true,
                None,
            ),
            (
                "Paid Dec 5, 2026, renews on Jan 5, 2027",
                "2027-01-05",
                true,
                None,
            ),
            (
                "Next payment Jan 5, 2027. Plan ends on Dec 28, 2026.",
                "2026-12-28",
                false,
                None,
            ),
        ] {
            assert_eq!(
                parse_claude_web_billing(None, None, None, None, Some(&json!({})), Some(body)),
                expected_web_bill(date, renew, title),
                "{body}"
            );
        }
        for body in [
            "Invoice 2027-01-05",
            "Profile created Jan 5, 2027. Next billing date pending.",
            "Next payment\nInvoice issued Jan 5, 2027",
            "Next billing: 2027-02-30",
        ] {
            assert_eq!(
                parse_claude_web_billing(None, None, None, None, None, Some(body)),
                ClaudeWebBillingParseOutcome::NotFound,
                "{body}"
            );
        }
    }

    #[test]
    fn yearless_web_dates_allow_yesterday_and_roll_older_dates_forward() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        for (body, date) in [
            ("Next billing Jan 5", "2027-01-05"),
            ("Next billing Dec 14", "2027-12-14"),
            ("12월 15일 결제 예정", "2026-12-15"),
            ("12월 16일 자동 갱신", "2026-12-16"),
        ] {
            assert_eq!(
                dom_billing(body, today).unwrap().next_renewal_date,
                date,
                "{body}"
            );
        }
    }

    #[test]
    fn web_identity_requires_confirmation_and_either_mismatch_vetoes_both_paths() {
        use ClaudeWebBillingParseOutcome::*;
        let payload = json!({"next_billing_date": "2027-01-05"});
        for json in [None, Some(&payload)] {
            let parse = |email, org| {
                parse_claude_web_billing(
                    Some("test@example.test"),
                    Some("org-a"),
                    email,
                    org,
                    json,
                    Some("Next payment: Jan 5, 2027"),
                )
            };
            for identity in [(None, None), (Some(" "), Some(""))] {
                assert_eq!(parse(identity.0, identity.1), NotFound);
            }
            for identity in [(Some(" TEST@example.test "), None), (None, Some(" ORG-A "))] {
                assert_eq!(
                    parse(identity.0, identity.1),
                    expected_web_bill("2027-01-05", true, None)
                );
            }
            assert_eq!(
                parse(Some("other@example.test"), Some("org-a")),
                EmailMismatch {
                    expected_email: "test@example.test".into(),
                    detected_email: "other@example.test".into()
                }
            );
            for email in [Some("test@example.test"), Some("other@example.test")] {
                assert_eq!(
                    parse(email, Some("org-b")),
                    AccountMismatch {
                        expected_org_uuid: "org-a".into(),
                        detected_org_uuid: "org-b".into()
                    }
                );
            }
            assert_eq!(
                parse_claude_web_billing(
                    Some("test@example.test"),
                    None,
                    None,
                    Some("org-a"),
                    json,
                    Some("Next payment: Jan 5, 2027")
                ),
                NotFound
            );
        }
    }

    #[test]
    fn profile_uses_the_nested_cancel_epoch_before_the_organization_period_end() {
        let epoch = 1_797_552_000;
        let local = DateTime::from_timestamp(epoch, 0).unwrap().with_timezone(&Local);
        let profile = json!({"organization": {
            "current_period_end": "2027-01-05",
            "subscription_status": "active",
            "subscription": {"cancel_at": epoch as f64 + 0.75}
        }});
        let mut account = fixture_account();
        apply_profile_billing(&profile, &mut account);
        assert_eq!(account.billing.next_renewal_date, Some(local.date_naive().to_string()));
        assert_eq!(account.billing.renewal_day, Some(local.day() as u8));
        assert_eq!(account.billing.renewal_source.as_deref(), Some("api"));
        assert!(!account.billing.auto_renew);
    }

    #[test]
    fn profile_preserves_exact_and_manual_billing_until_an_exact_oauth_date_arrives() {
        let mut profile = json!({"organization": {
            "subscription_created_at": "2024-08-15T11:00:00Z", "subscription_status": "active"
        }});
        for source in ["claude_web", "play_store", "api", "manual"] {
            let mut acc = fixture_account();
            acc.billing.renewal_source = Some(source.into());
            acc.billing.renewal_day = Some(5);
            acc.billing.next_renewal_date = Some("2027-01-05".into());
            acc.billing.auto_renew = false;
            apply_profile_billing(&profile, &mut acc);
            assert_eq!(acc.billing.renewal_source.as_deref(), Some(source));
            assert_eq!(acc.billing.renewal_day, Some(5));
            assert_eq!(acc.billing.next_renewal_date.as_deref(), Some("2027-01-05"));
            assert!(!acc.billing.auto_renew);

            let mut exact = profile.clone();
            exact["organization"]["billing"] = json!({"next_billing_date": "2027-01-07"});
            apply_profile_billing(&exact, &mut acc);
            if source == "manual" {
                assert_eq!(acc.billing.renewal_source.as_deref(), Some("manual"));
                assert_eq!(acc.billing.renewal_day, Some(5));
            } else {
                assert_eq!(acc.billing.renewal_source.as_deref(), Some("api"));
                assert_eq!(acc.billing.next_renewal_date.as_deref(), Some("2027-01-07"));
                assert!(acc.billing.auto_renew);
            }
        }
        let mut acc = fixture_account();
        apply_profile_billing(&profile, &mut acc);
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api_anchor"));
        profile["account"] = json!({"created_at": "2024-08-15T10:58:00Z"});
        apply_profile_billing(&profile, &mut acc);
        assert_eq!(acc.billing.renewal_source, None);
        assert_eq!(acc.billing.renewal_day, None);
        assert_eq!(acc.billing.next_renewal_date, None);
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
            claimed_perks: vec![],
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

        // Detect cancel_at_period_end even while subscription_status is still "active"
        acc.billing.renewal_source = None;
        let canceling_profile = json!({
            "organization": {
                "subscription_status": "active",
                "cancel_at_period_end": true,
                "current_period_end": "2026-12-18T12:00:00Z"
            }
        });
        apply_profile_billing(&canceling_profile, &mut acc);
        assert!(!acc.billing.auto_renew);
        assert_eq!(acc.billing.next_renewal_date.as_deref(), Some("2026-12-18"));
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api"));
    }

    #[test]
    fn retry_after_parser_and_429_backoff_enforce_exponential_floors() {
        let now = DateTime::parse_from_rfc3339("2026-12-09T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(parse_retry_after_secs(None, now), None);
        assert_eq!(parse_retry_after_secs(Some("0"), now), None);
        assert_eq!(parse_retry_after_secs(Some("-5"), now), None);
        assert_eq!(parse_retry_after_secs(Some("180"), now), Some(180));
        assert_eq!(
            parse_retry_after_secs(Some("Wed, 09 Dec 2026 02:05:00 GMT"), now),
            Some(300)
        );
        assert_eq!(
            parse_retry_after_secs(Some("Wed, 09 Dec 2026 01:59:00 GMT"), now),
            None
        );

        // Retry-After: 0 (or None) still applies 2m -> 5m -> 10m -> 15m auto floor
        let s1 = compute_429_backoff(0, None, now);
        assert_eq!((s1.auto_retry_after - now).num_seconds(), 120);
        assert_eq!((s1.manual_retry_after - now).num_seconds(), 15);
        assert_eq!(s1.consecutive_429s, 1);

        let s2 = compute_429_backoff(s1.consecutive_429s, None, now);
        assert_eq!((s2.auto_retry_after - now).num_seconds(), 300);

        let s3 = compute_429_backoff(s2.consecutive_429s, None, now);
        assert_eq!((s3.auto_retry_after - now).num_seconds(), 600);

        let s4 = compute_429_backoff(s3.consecutive_429s, None, now);
        assert_eq!((s4.auto_retry_after - now).num_seconds(), 900);

        // Explicit larger Retry-After overrides auto floor (up to 1h) and manual wait (up to 5m)
        let server_long = compute_429_backoff(0, Some(420), now);
        assert_eq!((server_long.auto_retry_after - now).num_seconds(), 420);
        assert_eq!((server_long.manual_retry_after - now).num_seconds(), 300);

        let server_short = compute_429_backoff(0, Some(90), now);
        assert_eq!((server_short.auto_retry_after - now).num_seconds(), 120);
        assert_eq!((server_short.manual_retry_after - now).num_seconds(), 90);

        let server_huge = compute_429_backoff(0, Some(99_999), now);
        assert_eq!((server_huge.auto_retry_after - now).num_seconds(), 3600);
        assert_eq!((server_huge.manual_retry_after - now).num_seconds(), 300);
    }

    #[test]
    fn rate_limit_tracker_separates_auto_and_manual_deadlines_and_clears_on_success() {
        let now = DateTime::parse_from_rfc3339("2026-12-09T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let id = format!("claude-rl-test-{}", uuid::Uuid::new_v4());
        record_429(&id, Some("0"), now);
        assert!(auto_backoff_deadline(&id, now + Duration::seconds(60)).is_some());
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Reset, now + Duration::seconds(60)).is_some());
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Manual, now + Duration::seconds(10)).is_some());
        // Manual retry is allowed again after 15s while auto still backs off for 120s
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Manual, now + Duration::seconds(20)).is_none());
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Auto, now + Duration::seconds(119)).is_some());
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Auto, now + Duration::seconds(120)).is_none());
        clear_429(&id);
        assert!(check_rate_limit(&id, crate::providers::SyncMode::Auto, now + Duration::seconds(1)).is_none());
    }

    #[test]
    fn profile_enrichment_refreshes_on_cache_expiry_and_rejects_anonymous_aliasing() {
        let now = DateTime::parse_from_rfc3339("2026-12-09T02:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut acc = fixture_account();
        acc.id = format!("claude-prof-test-{}", uuid::Uuid::new_v4());
        acc.last_synced_at = Some(now - Duration::minutes(10));

        // Cold/expired cache MUST refresh even when last_synced_at is recent (fixes infinite staleness!)
        assert!(should_fetch_profile_during_sync(&acc, false, false));
        // Fresh cache -> skip
        assert!(!should_fetch_profile_during_sync(&acc, true, false));
        // Missing org_uuid -> must fetch unless backed off
        acc.credentials.as_mut().unwrap().external_account_id = None;
        assert!(should_fetch_profile_during_sync(&acc, true, false));
        assert!(!should_fetch_profile_during_sync(&acc, true, true));

        // Manual mode uses 10m TTL while Auto/Reset use 6h TTL
        assert_eq!(profile_ttl_for_sync_mode(crate::providers::SyncMode::Manual), 600);
        assert_eq!(profile_ttl_for_sync_mode(crate::providers::SyncMode::Auto), 6 * 3600);
        assert_eq!(profile_ttl_for_sync_mode(crate::providers::SyncMode::Reset), 6 * 3600);

        // Cache entry matches same owner, misses on owner change, and NEVER matches an anonymous account
        let mut owner = fixture_account();
        let entry = ProfileCacheEntry {
            fetched_at: now - Duration::minutes(30),
            org_uuid: Some("org-a".into()),
            email_lower: Some("a@example.test".into()),
            profile: json!({"account": {"email": "a@example.test"}, "organization": {"uuid": "org-a"}}),
        };
        assert!(entry.matches(&owner));
        assert!(entry.is_fresh_within(PROFILE_CACHE_TTL_SECS, now));
        assert!(!entry.is_fresh_within(MANUAL_PROFILE_CACHE_TTL_SECS, now));
        assert!(!entry.is_fresh_within(PROFILE_CACHE_TTL_SECS, now + Duration::hours(6)));

        owner.email = Some("other@example.test".into());
        assert!(!entry.matches(&owner));
        owner.email = Some("a@example.test".into());
        owner.credentials.as_mut().unwrap().external_account_id = Some("org-b".into());
        assert!(!entry.matches(&owner));

        // Anonymous account (no email, no org) must NOT alias a cached identity
        let mut anon = fixture_account();
        anon.email = None;
        anon.credentials.as_mut().unwrap().external_account_id = None;
        assert!(!entry.matches(&anon));

        // forget_account_state wipes cache, profile backoff, and 429 rate-limit state together
        let fresh = fixture_account();
        let mut tracked = fresh.clone();
        tracked.id = format!("claude-forget-test-{}", uuid::Uuid::new_v4());
        store_cached_profile(&tracked, &entry.profile, now);
        record_profile_backoff(&tracked.id, 600, now);
        record_429(&tracked.id, None, now);
        assert!(cached_profile_within(&tracked, PROFILE_CACHE_TTL_SECS, now).is_some());
        assert!(is_profile_backed_off(&tracked.id, now));
        assert!(auto_backoff_deadline(&tracked.id, now).is_some());

        forget_account_state(&tracked.id);
        assert!(cached_profile_within(&tracked, PROFILE_CACHE_TTL_SECS, now).is_none());
        assert!(!is_profile_backed_off(&tracked.id, now));
        assert!(auto_backoff_deadline(&tracked.id, now).is_none());
    }
}
