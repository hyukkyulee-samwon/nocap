use super::{
    CLAUDE_USER_AGENT, FileStatCache, SyncMode, atomic_write_private, decode_keyring_json, encode_hex, new_account,
    nonempty, parse_retry_after_secs, parse_rfc3339_utc, read_optional_file, retry_after_header,
    str_at, write_with_backup,
};
#[cfg(test)]
use super::decode_security_hex;
use crate::models::*;
use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap, fs, io,
    path::{Path, PathBuf},
    sync::{Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::process::Command;

pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const PROFILE_CACHE_TTL_SECS: i64 = 6 * 3600;
const MANUAL_PROFILE_CACHE_TTL_SECS: i64 = 10 * 60;
const PROFILE_429_COOLDOWN_SECS: i64 = 10 * 60;
const PROFILE_ERR_COOLDOWN_SECS: i64 = 2 * 60;
const AUTH_BACKOFF_MIN_SECS: i64 = 15 * 60;
const AUTH_BACKOFF_MAX_SECS: i64 = 6 * 3600;
const REDEEM_REQUEST_BUCKET_SECS: i64 = 10 * 60;
const USAGE_PACE_INTERVAL: Duration = Duration::from_millis(3000);
const USAGE_PACE_429_EXTRA: Duration = Duration::from_millis(5000);
const MILLISECOND_THRESHOLD: i64 = 10_000_000_000;

static LOCAL_AUTH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static USAGE_PACE_NEXT: tokio::sync::Mutex<Option<tokio::time::Instant>> = tokio::sync::Mutex::const_new(None);
static CONFIG_CACHE: FileStatCache<(ActiveLocalIdentity, Option<Value>)> = FileStatCache::new();
static CLAUDE_BIN_CACHE: StdMutex<Option<PathBuf>> = StdMutex::new(None);

/// One moment on both clocks. A wait is over once either clock reaches its deadline: an NTP step cannot move
/// `Instant`, and the wall clock keeps counting while macOS sleeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Moment { mono: Instant, wall: DateTime<Utc> }

impl Moment {
    fn now() -> Self { Self::at(Utc::now()) }
    fn at(wall: DateTime<Utc>) -> Self { Self { mono: Instant::now(), wall } }
    fn after_secs(self, secs: i64) -> Self {
        Self { mono: self.mono + Duration::from_secs(secs.unsigned_abs()), wall: self.wall + chrono::Duration::seconds(secs) }
    }
    fn remaining_until(self, deadline: Self) -> Option<chrono::Duration> {
        let mono = chrono::Duration::from_std(deadline.mono.saturating_duration_since(self.mono)).ok()?;
        Some(mono.min(deadline.wall - self.wall)).filter(|d| *d > chrono::Duration::zero())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RateLimitState { auto_retry_after: Moment, manual_retry_after: Moment, consecutive_429s: u32 }

/// Anthropic refused this exact login. `digest` ties the wait to it, so new credentials are tried at once.
#[derive(Debug, Clone, Copy)]
struct AuthBackoff { digest: [u8; 32], retry_after: Moment, failures: u32 }

#[derive(Debug, Clone)]
struct ProfileCacheEntry { fetched_at: DateTime<Utc>, org_uuid: Option<String>, email_lower: Option<String>, profile: Value }

impl ProfileCacheEntry {
    fn matches(&self, account: &AccountRecord) -> bool {
        let (mut verified, has_id) = (false, self.org_uuid.is_some() || self.email_lower.is_some());
        if let (Some(co), Some(ao)) = (self.org_uuid.as_deref(), organization_uuid(account, None)) {
            if co != ao { return false; }
            verified = true;
        }
        if let (Some(ce), Some(ae)) = (self.email_lower.as_deref(), nonempty(account.email.as_deref())) {
            if !ce.eq_ignore_ascii_case(ae) { return false; }
            verified = true;
        }
        !has_id || verified
    }
    fn is_fresh_within(&self, ttl_secs: i64, now: DateTime<Utc>) -> bool {
        (0..ttl_secs).contains(&(now - self.fetched_at).num_seconds())
    }
}

#[derive(Default)]
struct AccountRuntimeMaps {
    rate_limits: HashMap<String, RateLimitState>,
    profiles: HashMap<String, ProfileCacheEntry>,
    profile_backoffs: HashMap<String, Moment>,
    auth_backoffs: HashMap<String, AuthBackoff>,
}

fn runtime_maps() -> &'static StdMutex<AccountRuntimeMaps> {
    static MAPS: OnceLock<StdMutex<AccountRuntimeMaps>> = OnceLock::new();
    MAPS.get_or_init(Default::default)
}

pub fn forget_account_state(account_id: &str) {
    let mut m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    m.rate_limits.remove(account_id);
    m.profiles.remove(account_id);
    m.profile_backoffs.remove(account_id);
    m.auth_backoffs.remove(account_id);
}

pub fn auto_backoff_deadline(account_id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    check_rate_limit(account_id, SyncMode::Auto, Moment::at(now)).map(|wait| now + wait)
}

fn compute_429_backoff(prev: u32, server_secs: Option<i64>, now: Moment) -> RateLimitState {
    let consecutive = prev.saturating_add(1);
    let floor = match consecutive { 1 => 120, 2 => 300, 3 => 600, _ => 900 };
    RateLimitState {
        auto_retry_after: now.after_secs(server_secs.unwrap_or(0).max(floor).clamp(120, 3600)),
        manual_retry_after: now.after_secs(server_secs.map_or(15, |s| s.clamp(15, 3600))),
        consecutive_429s: consecutive,
    }
}

fn record_429(account_id: &str, retry_after: Option<&str>, now: Moment) -> RateLimitState {
    let mut m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    if m.rate_limits.len() > 64 { m.rate_limits.retain(|_, st| now.remaining_until(st.auto_retry_after).is_some()); }
    let prev = m.rate_limits.get(account_id).map_or(0, |s| s.consecutive_429s);
    let next = compute_429_backoff(prev, parse_retry_after_secs(retry_after, now.wall), now);
    m.rate_limits.insert(account_id.to_owned(), next);
    next
}

fn clear_429(account_id: &str) { runtime_maps().lock().unwrap_or_else(|e| e.into_inner()).rate_limits.remove(account_id); }

/// Time left before this kind of sync may call the API again.
fn check_rate_limit(account_id: &str, mode: SyncMode, now: Moment) -> Option<chrono::Duration> {
    let m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    let st = m.rate_limits.get(account_id)?;
    let d = match mode { SyncMode::Auto | SyncMode::Reset => st.auto_retry_after, SyncMode::Manual => st.manual_retry_after };
    now.remaining_until(d)
}

fn credential_digest(account: &AccountRecord) -> [u8; 32] {
    let c = account.credentials.as_ref();
    let (access, refresh) = (c.and_then(|c| c.access_token.as_deref()), c.and_then(|c| c.refresh_token.as_deref()));
    Sha256::digest(format!("{}\0{}", access.unwrap_or_default(), refresh.unwrap_or_default())).into()
}

/// 401/403 from the API, a refused refresh token (400), or no refresh token left to try.
fn is_auth_rejection(err: &str) -> bool {
    ["HTTP 401", "HTTP 403", "토큰 갱신 거부 (HTTP 400", "재로그인이 필요"].iter().any(|s| err.contains(s))
}

fn record_auth_rejection(account: &AccountRecord, now: Moment) {
    let digest = credential_digest(account);
    let mut m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    if m.auth_backoffs.len() > 64 { m.auth_backoffs.retain(|_, b| now.remaining_until(b.retry_after).is_some()); }
    let failures = m.auth_backoffs.get(&account.id).filter(|b| b.digest == digest).map_or(1, |b| b.failures.saturating_add(1));
    let secs = AUTH_BACKOFF_MIN_SECS.saturating_mul(1 << (failures - 1).min(5)).min(AUTH_BACKOFF_MAX_SECS);
    m.auth_backoffs.insert(account.id.clone(), AuthBackoff { digest, retry_after: now.after_secs(secs), failures });
}

fn clear_auth_backoff(account_id: &str) { runtime_maps().lock().unwrap_or_else(|e| e.into_inner()).auth_backoffs.remove(account_id); }

/// Background syncs wait out a rejected login. A manual refresh always tries and starts the schedule over.
fn may_try_login(account: &AccountRecord, mode: SyncMode, now: Moment) -> bool {
    if mode == SyncMode::Manual { clear_auth_backoff(&account.id); return true; }
    let digest = credential_digest(account);
    !runtime_maps().lock().unwrap_or_else(|e| e.into_inner()).auth_backoffs.get(&account.id)
        .is_some_and(|b| b.digest == digest && now.remaining_until(b.retry_after).is_some())
}

fn cached_profile_within(account: &AccountRecord, ttl_secs: i64, now: DateTime<Utc>) -> Option<Value> {
    let m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    let e = m.profiles.get(&account.id)?;
    (e.matches(account) && e.is_fresh_within(ttl_secs, now)).then(|| e.profile.clone())
}

fn has_cached_profile_within(account: &AccountRecord, ttl_secs: i64, now: DateTime<Utc>) -> bool {
    runtime_maps().lock().unwrap_or_else(|e| e.into_inner()).profiles.get(&account.id)
        .is_some_and(|e| e.matches(account) && e.is_fresh_within(ttl_secs, now))
}

fn store_cached_profile(account: &AccountRecord, profile: &Value, now: DateTime<Utc>) {
    let mut m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    if m.profiles.len() > 64 { m.profiles.retain(|_, e| e.is_fresh_within(PROFILE_CACHE_TTL_SECS, now)); }
    m.profiles.insert(account.id.clone(), ProfileCacheEntry {
        fetched_at: now,
        org_uuid: organization_uuid(account, Some(profile)).or_else(|| str_at(Some(profile), "/organization/id")).map(str::to_owned),
        email_lower: str_at(Some(profile), "/account/email").or_else(|| str_at(Some(profile), "/account/email_address"))
            .or_else(|| nonempty(account.email.as_deref())).map(str::to_ascii_lowercase),
        profile: profile.clone(),
    });
}

fn is_profile_backed_off(account_id: &str, now: Moment) -> bool {
    runtime_maps().lock().unwrap_or_else(|e| e.into_inner()).profile_backoffs.get(account_id).is_some_and(|&u| now.remaining_until(u).is_some())
}

fn record_profile_backoff(account_id: &str, cooldown_secs: i64, now: Moment) {
    let mut m = runtime_maps().lock().unwrap_or_else(|e| e.into_inner());
    if m.profile_backoffs.len() > 64 { m.profile_backoffs.retain(|_, &mut u| now.remaining_until(u).is_some()); }
    m.profile_backoffs.insert(account_id.to_owned(), now.after_secs(cooldown_secs));
}

fn profile_ttl_for_sync_mode(mode: SyncMode) -> i64 {
    match mode { SyncMode::Manual => MANUAL_PROFILE_CACHE_TTL_SECS, SyncMode::Auto | SyncMode::Reset => PROFILE_CACHE_TTL_SECS }
}

fn should_fetch_profile_during_sync(account: &AccountRecord, has_fresh_cache: bool, backed_off: bool) -> bool {
    !backed_off && (nonempty(account.email.as_deref()).is_none() || nonempty(account.plan.as_deref()).is_none() || organization_uuid(account, None).is_none() || !has_fresh_cache)
}

async fn pace_usage_request() {
    if cfg!(test) { return; }
    loop {
        let until = {
            let mut next = USAGE_PACE_NEXT.lock().await;
            let now = tokio::time::Instant::now();
            match *next {
                Some(until) if now < until => until,
                _ => { *next = Some(now + USAGE_PACE_INTERVAL); return; }
            }
        };
        tokio::time::sleep_until(until).await;
    }
}

async fn bump_usage_pace_after_429() {
    if cfg!(test) { return; }
    let mut next = USAGE_PACE_NEXT.lock().await;
    let target = tokio::time::Instant::now() + USAGE_PACE_429_EXTRA;
    *next = Some(next.map_or(target, |prev| prev.max(target)));
}

fn decode_credential_json(bytes: &[u8]) -> Option<Value> { decode_keyring_json(bytes) }

#[cfg(any(target_os = "macos", test))]
fn desktop_profile_key(account: &AccountRecord) -> String {
    nonempty(account.email.as_deref()).map(str::to_ascii_lowercase).unwrap_or_else(|| account.id.clone())
}

#[cfg(any(target_os = "macos", test))]
fn claude_app_profile_dir(data_dir: &Path, account: &AccountRecord) -> PathBuf {
    let key = desktop_profile_key(account);
    let suffix = encode_hex(&Sha256::digest(key.as_bytes())[..4]);
    let mut slug = String::with_capacity(48);
    for c in key.chars() {
        let c = match c.to_ascii_lowercase() { c @ ('a'..='z' | '0'..='9' | '.' | '-') => c, _ => '_' };
        if (slug.is_empty() && matches!(c, '.' | '_')) || (c == '_' && slug.ends_with('_')) { continue; }
        slug.push(c);
        if slug.len() == 48 { break; }
    }
    let slug = slug.trim_end_matches(['.', '_']);
    data_dir.join("nocap/claude-profiles").join(format!("{}-{suffix}", if slug.is_empty() { "account" } else { slug }))
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn claim_desktop_profile(profile_dir: &Path, account: &AccountRecord) -> Result<(), String> {
    let lock_file = fs::File::open(profile_dir).map_err(|e| e.to_string())?;
    lock_file.try_lock().map_err(|e| format!("Claude 프로필 잠금 실패: {e}"))?;
    let (marker, key) = (profile_dir.join(".nocap-owner"), desktop_profile_key(account));
    let res = match read_optional_file(&marker)?.as_deref() {
        Some(owner) if owner != key.as_bytes() => Err("다른 Claude 계정이 사용하는 프로필입니다".into()),
        Some(_) => Ok(()),
        None => atomic_write_private(&marker, key.as_bytes()).map_err(|e| format!("Claude 프로필 소유자 저장 실패: {e}")),
    };
    drop(lock_file);
    res
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_valid_claude_profile_dir(data_dir: &Path, candidate: &Path) -> bool {
    let (nocap, base) = (data_dir.join("nocap"), data_dir.join("nocap/claude-profiles"));
    let Some(name) = candidate.file_name() else { return false };
    let child = base.join(name);
    candidate.parent() == Some(base.as_path())
        && !candidate.components().any(|c| c == std::path::Component::ParentDir)
        && [data_dir, &nocap, &base, &child].iter().all(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
}

#[cfg(any(target_os = "macos", test))]
fn claude_main_processes(ps_output: &str) -> impl Iterator<Item = (u32, &str)> {
    ps_output.lines().filter_map(|line| {
        let (pid, cmd) = line.trim_start().split_once(char::is_whitespace)?;
        let pid = pid.parse::<i32>().ok().filter(|&p| p > 0)? as u32;
        let (parent, args) = cmd.trim_start().split_once("Claude.app/Contents/MacOS/Claude")?;
        if !(parent.is_empty() || (parent.starts_with('/') && parent.ends_with('/')))
            || parent.split_ascii_whitespace().skip(1).any(|s| s.starts_with('/'))
            || !(args.is_empty() || args.starts_with(char::is_whitespace))
            || args.split_ascii_whitespace().next() == Some("Helper")
            || args.split_ascii_whitespace().any(|s| s.starts_with("--type="))
        { return None; }
        Some((pid, args))
    })
}

#[cfg(any(target_os = "macos", test))]
fn find_running_claude_profile_pid_in_ps(ps_output: &str, profile_dir: &Path) -> Option<u32> {
    let profile_arg = format!("--user-data-dir={}", profile_dir.to_str()?);
    claude_main_processes(ps_output).find_map(|(pid, args)| {
        args.match_indices(&profile_arg).any(|(i, arg)| {
            let rest = &args[i + arg.len()..];
            args[..i].ends_with(char::is_whitespace)
                && (rest.trim().is_empty() || (rest.starts_with(char::is_whitespace) && rest.trim_start().starts_with('-')))
        }).then_some(pid)
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn find_default_claude_pid_in_ps(ps_output: &str) -> Option<u32> {
    claude_main_processes(ps_output).find_map(|(pid, args)| {
        (!args.split_ascii_whitespace().any(|s| s == "--user-data-dir" || s.starts_with("--user-data-dir="))).then_some(pid)
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn count_running_claude_main_pids_in_ps(ps_output: &str) -> usize { claude_main_processes(ps_output).count() }

#[cfg(target_os = "macos")]
pub(crate) fn find_claude_app_bundle() -> Result<PathBuf, String> {
    std::iter::once(PathBuf::from("/Applications/Claude.app"))
        .chain(dirs::home_dir().map(|h| h.join("Applications/Claude.app")))
        .find(|app| app.join("Contents/MacOS/Claude").is_file())
        .ok_or_else(|| "Claude 데스크톱 앱(/Applications/Claude.app)을 찾을 수 없습니다".into())
}

#[cfg(target_os = "macos")]
pub(crate) async fn focus_pid(pid: u32) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args(["-e", "on run argv", "-e", "tell application \"System Events\" to set frontmost of (first process whose unix id is (item 1 of argv as integer)) to true", "-e", "end run"])
        .arg(pid.to_string()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let st = tokio::time::timeout(Duration::from_secs(3), cmd.status()).await
        .map_err(|_| "Claude 창 활성화 시간 초과")?.map_err(|e| format!("Claude 창 활성화 실패: {e}"))?;
    st.success().then_some(()).ok_or_else(|| format!("Claude 창 활성화 실패 ({st})"))
}

#[cfg(target_os = "macos")]
async fn launch_claude_window(app: &Path, profile: Option<&Path>) -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-n", "-a"]).arg(app);
    if let Some(p) = profile {
        let s = p.to_str().ok_or("Claude 프로필 경로가 유효한 UTF-8이 아닙니다")?;
        cmd.arg("--args").arg(format!("--user-data-dir={s}"));
    }
    let st = cmd.status().await.map_err(|e| format!("Claude 데스크톱 앱 실행 실패: {e}"))?;
    super::invalidate_ps_cache();
    st.success().then_some(()).ok_or_else(|| format!("Claude 데스크톱 앱 실행 실패 ({st})"))
}

#[cfg(any(target_os = "macos", test))]
struct ClaudeProcesses { target: Option<u32>, count: usize }

#[cfg(any(target_os = "macos", test))]
impl ClaudeProcesses {
    fn from_ps(ps: &str, profile: Option<&Path>) -> Self {
        Self {
            target: match profile { Some(d) => find_running_claude_profile_pid_in_ps(ps, d), None => find_default_claude_pid_in_ps(ps) },
            count: count_running_claude_main_pids_in_ps(ps),
        }
    }
    fn sole_target(&self, pid: u32) -> bool { self.count == 1 && self.target == Some(pid) }
    fn can_open_default(&self, profile: Option<&Path>) -> bool { profile.is_none() && (self.count == 0 || (self.count == 1 && self.target.is_some())) }
    #[cfg(target_os = "macos")]
    async fn inspect(profile: Option<&Path>) -> Result<Self, String> {
        let ps = super::ps_output(Duration::from_millis(250)).await.map_err(|e| format!("Claude 프로세스 조회 실패: {e}"))?;
        Ok(Self::from_ps(&ps, profile))
    }
}

#[cfg(target_os = "macos")]
static DESKTOP_LAUNCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(target_os = "macos")]
#[optimize(size)]
pub async fn launch_isolated_desktop_app(account: &AccountRecord) -> Result<(PathBuf, bool, bool), String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let lock = DESKTOP_LAUNCH.lock().await;
    let app = find_claude_app_bundle()?;
    let data_dir = dirs::data_local_dir().or_else(dirs::home_dir).ok_or("데이터 디렉터리를 찾을 수 없습니다")?;
    let profile_dir = claude_app_profile_dir(&data_dir, account);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&profile_dir).map_err(|e| format!("Claude 프로필 디렉터리 준비 실패: {e}"))?;
    if !is_valid_claude_profile_dir(&data_dir, &profile_dir) { return Err("Invalid Claude profile directory".into()); }
    fs::set_permissions(&profile_dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("Claude 프로필 디렉터리 준비 실패: {e}"))?;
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
pub async fn launch_isolated_desktop_app(_account: &AccountRecord) -> Result<(PathBuf, bool, bool), String> {
    Err("Claude 데스크톱 앱 독립 프로필 실행은 현재 macOS에서만 지원됩니다".into())
}

#[cfg(target_os = "macos")]
mod apple_event {
    use std::ffi::{c_long, c_void};
    use std::ptr;
    #[repr(C, packed(2))]
    struct AEDesc { descriptor_type: u32, data_handle: *mut c_void }
    impl AEDesc { fn null() -> Self { Self { descriptor_type: u32::from_be_bytes(*b"null"), data_handle: ptr::null_mut() } } }
    impl Drop for AEDesc { fn drop(&mut self) { unsafe { AEDisposeDesc(self) }; } }
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn AECreateDesc(kind: u32, bytes: *const c_void, size: c_long, out: *mut AEDesc) -> i16;
        fn AECreateAppleEvent(class: u32, id: u32, target: *const AEDesc, return_id: i16, transaction: i32, event: *mut AEDesc) -> i16;
        fn AEPutParamPtr(event: *mut AEDesc, key: u32, kind: u32, bytes: *const c_void, size: c_long) -> i16;
        fn AESendMessage(event: *const AEDesc, reply: *mut AEDesc, mode: i32, timeout: c_long) -> i32;
        fn AEDisposeDesc(desc: *mut AEDesc) -> i16;
    }
    fn check(s: i32) -> Result<(), i32> { if s == 0 { Ok(()) } else { Err(s) } }
    pub(super) fn send_gurl_apple_event_to_pid(pid: u32, url: &str) -> Result<(), i32> {
        const GURL: u32 = u32::from_be_bytes(*b"GURL");
        let (mut target, mut event) = (AEDesc::null(), AEDesc::null());
        unsafe {
            check(AECreateDesc(u32::from_be_bytes(*b"kpid"), (&raw const pid).cast(), size_of::<u32>() as c_long, &mut target).into())?;
            check(AECreateAppleEvent(GURL, GURL, &target, -1, 0, &mut event).into())?;
            check(AEPutParamPtr(&mut event, u32::from_be_bytes(*b"----"), u32::from_be_bytes(*b"utf8"), url.as_ptr().cast(), url.len() as c_long).into())?;
            check(AESendMessage(&event, ptr::null_mut(), 0x21, -1))
        }
    }
    #[test]
    fn descriptor_matches_core_services_abi() {
        assert_eq!((size_of::<AEDesc>(), align_of::<AEDesc>(), std::mem::offset_of!(AEDesc, data_handle)), (12, 2, 4));
    }
}

pub(crate) struct ClaudeWindowOpenResult { pub pid: Option<u32>, pub deep_linked: bool, pub paste_hint: Option<String> }

#[cfg(target_os = "macos")]
async fn open_claude_bundle(url: Option<&str>) -> bool {
    let ok = Command::new("/usr/bin/open").args(["-b", "com.anthropic.claudefordesktop"]).args(url).status().await.is_ok_and(|s| s.success());
    super::invalidate_ps_cache();
    ok
}

#[cfg(target_os = "macos")]
async fn wait_for_claude_pid(profile: Option<&Path>) -> Result<Option<u32>, String> {
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        super::invalidate_ps_cache();
        if let Some(pid) = ClaudeProcesses::inspect(profile).await?.target { return Ok(Some(pid)); }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
#[optimize(size)]
pub(crate) async fn open_claude_profile_window(profile: Option<&Path>, deep_url: Option<&str>) -> Result<ClaudeWindowOpenResult, String> {
    use tokio::time::sleep;
    let lock = DESKTOP_LAUNCH.lock().await;
    if let Some(dir) = profile {
        let mut bases = dirs::data_local_dir().into_iter().chain(dirs::home_dir().map(|h| h.join("Library/Application Support")));
        if !bases.any(|data| is_valid_claude_profile_dir(&data, dir)) { return Err("Invalid Claude profile directory".into()); }
    }
    let mut procs = ClaudeProcesses::inspect(profile).await?;
    let resume = deep_url.is_some_and(|u| u.starts_with("claude://resume"));
    if procs.can_open_default(profile) && resume {
        open_claude_bundle(None).await;
        sleep(Duration::from_millis(280)).await;
        procs = ClaudeProcesses::inspect(profile).await?;
    }
    if procs.can_open_default(profile) && open_claude_bundle(deep_url).await {
        let pid = match procs.target { Some(p) => Some(p), None => wait_for_claude_pid(profile).await? };
        drop(lock);
        return Ok(ClaudeWindowOpenResult { pid, deep_linked: deep_url.is_some(), paste_hint: None });
    }
    let (pid, fresh) = if let Some(pid) = procs.target { (pid, false) } else {
        launch_claude_window(&find_claude_app_bundle()?, profile).await?;
        let pid = wait_for_claude_pid(profile).await?.ok_or("Claude launched but its profile PID could not be identified")?;
        if deep_url.is_some() { sleep(Duration::from_millis(350)).await; }
        (pid, true)
    };
    drop(lock);
    let focused = focus_pid(pid).await.is_ok();
    let mut res = ClaudeWindowOpenResult { pid: Some(pid), deep_linked: false, paste_hint: None };
    if let Some(url) = deep_url {
        if resume { sleep(Duration::from_millis(250)).await; }
        let (max_attempts, mut last_err, mut sent_ok) = (if fresh { 4 } else { 1 }, 0i32, false);
        for attempt in 0..max_attempts {
            let owned = url.to_owned();
            match tokio::task::spawn_blocking(move || apple_event::send_gurl_apple_event_to_pid(pid, &owned)).await.map_err(|e| format!("Claude AppleEvent task failed: {e}"))? {
                Ok(()) => { sent_ok = true; break; }
                Err(code) => {
                    last_err = code;
                    if code == -600 && attempt + 1 < max_attempts { sleep(Duration::from_millis(350)).await; continue; }
                    break;
                }
            }
        }
        if sent_ok { res.deep_linked = true; } else {
            super::invalidate_ps_cache();
            res.deep_linked = ClaudeProcesses::inspect(profile).await.is_ok_and(|ps| ps.sole_target(pid)) && open_claude_bundle(Some(url)).await;
            if !res.deep_linked {
                let action = if focused { "Target Claude window focused." } else { "Select the target Claude window." };
                res.paste_hint = Some(if matches!(last_err, -1743 | -1744) {
                    format!("{action} Allow nocap → Claude in macOS Automation settings to jump directly to the thread.")
                } else {
                    format!("{action} Open the thread directly in that Claude window (AE status {last_err}).")
                });
            }
        }
    } else if !focused { res.paste_hint = Some("Select the target Claude window.".into()); }
    Ok(res)
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn open_claude_profile_window(_profile: Option<&Path>, _deep_url: Option<&str>) -> Result<ClaudeWindowOpenResult, String> {
    Err("Opening Claude Desktop windows requires macOS".into())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveLocalIdentity { pub account_uuid: Option<String>, pub org_uuid: Option<String>, pub email: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeychainIdentityOverride { observed_oauth_account: Option<Value>, keychain: ActiveLocalIdentity }

fn keychain_identity_overrides() -> &'static StdMutex<HashMap<PathBuf, KeychainIdentityOverride>> {
    static MAP: OnceLock<StdMutex<HashMap<PathBuf, KeychainIdentityOverride>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

fn load_local_config(path: &Path) -> (ActiveLocalIdentity, Option<Value>) {
    #[derive(Deserialize)]
    struct Config { #[serde(rename = "oauthAccount")] oauth_account: Option<Value> }
    let oauth = fs::read(path).ok().and_then(|b| serde_json::from_slice::<Config>(&b).ok()).and_then(|c| c.oauth_account);
    let id = ActiveLocalIdentity {
        org_uuid: str_at(oauth.as_ref(), "/organizationUuid").map(str::to_owned),
        email: str_at(oauth.as_ref(), "/emailAddress").map(str::to_owned),
        account_uuid: str_at(oauth.as_ref(), "/accountUuid").map(str::to_owned),
    };
    (id, oauth)
}

fn local_config_snapshot(path: &Path) -> (ActiveLocalIdentity, Option<Value>) { CONFIG_CACHE.get_or_load(path, load_local_config) }

fn local_identity_at(path: &Path) -> ActiveLocalIdentity { CONFIG_CACHE.with(path, load_local_config, |(id, _)| id.clone()) }

fn keychain_explicit_identity(payload: Option<&Value>) -> Option<ActiveLocalIdentity> {
    let oauth = payload.map(|p| p.get("claudeAiOauth").unwrap_or(p))?;
    let (au, ou) = (str_at(Some(oauth), "/accountUuid").map(str::to_owned), str_at(Some(oauth), "/organizationUuid").map(str::to_owned));
    (au.is_some() || ou.is_some()).then_some(ActiveLocalIdentity { account_uuid: au, org_uuid: ou, email: None })
}

fn clear_keychain_identity_override(path: &Path) { keychain_identity_overrides().lock().unwrap_or_else(|e| e.into_inner()).remove(path); }

fn record_keychain_identity_observation(
    config_path: &Path, observed_oauth_account: Option<Value>, config_id: &ActiveLocalIdentity,
    keychain_payload: Option<&Value>, conflicting_account: Option<&AccountRecord>,
) -> ActiveLocalIdentity {
    let mut map = keychain_identity_overrides().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 32 { map.clear(); }
    if let Some(payload) = keychain_payload && let Some(kc_id) = keychain_explicit_identity(Some(payload)) {
        let oauth = payload.get("claudeAiOauth").unwrap_or(payload);
        if oauth_identity_conflicts(oauth, config_id.org_uuid.as_deref(), config_id.account_uuid.as_deref())
            || conflicting_account.is_some_and(|a| oauth_conflicts_with_account(oauth, a))
        {
            map.insert(config_path.to_path_buf(), KeychainIdentityOverride { observed_oauth_account, keychain: kc_id.clone() });
            return kc_id;
        }
    }
    map.remove(config_path);
    config_id.clone()
}

fn effective_local_identity_at(path: &Path) -> ActiveLocalIdentity {
    let overridden = keychain_identity_overrides().lock().unwrap_or_else(|e| e.into_inner()).contains_key(path);
    if !overridden { return local_identity_at(path); }
    let (config_id, raw_oauth) = local_config_snapshot(path);
    let mut map = keychain_identity_overrides().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = map.get(path) {
        if entry.observed_oauth_account == raw_oauth { return entry.keychain.clone(); }
        map.remove(path);
    }
    config_id
}

#[cfg(test)]
fn read_active_local_identity_from_path(path: &Path) -> (Option<String>, Option<String>) {
    let id = local_identity_at(path);
    (id.org_uuid, id.email)
}

fn local_config_path(home: &Path) -> PathBuf {
    let primary = home.join(".claude.json");
    if matches!(primary.try_exists(), Ok(false)) { home.join(".claude/.claude.json") } else { primary }
}

pub fn read_active_local_full_identity() -> ActiveLocalIdentity {
    dirs::home_dir().map(|h| effective_local_identity_at(&local_config_path(&h))).unwrap_or_default()
}

fn credentials_from_oauth(oauth: &Value, id: &ActiveLocalIdentity) -> Option<AccountCredentials> {
    let token = oauth_access_token(oauth)?;
    if oauth_identity_conflicts(oauth, id.org_uuid.as_deref(), id.account_uuid.as_deref()) { return None; }
    Some(AccountCredentials {
        access_token: Some(token.into()),
        refresh_token: str_at(Some(oauth), "/refreshToken").map(str::to_owned),
        id_token: None,
        external_account_id: str_at(Some(oauth), "/organizationUuid").or(id.org_uuid.as_deref()).map(str::to_owned),
        expires_at: oauth["expiresAt"].as_i64().map(|t| if t > MILLISECOND_THRESHOLD { t / 1000 } else { t }),
        project_id: None,
    })
}

fn oauth_identity_conflicts(oauth: &Value, org: Option<&str>, uuid: Option<&str>) -> bool {
    str_at(Some(oauth), "/organizationUuid").zip(org).is_some_and(|(a, b)| a != b)
        || str_at(Some(oauth), "/accountUuid").zip(uuid).is_some_and(|(a, b)| a != b)
}
fn oauth_conflicts_with_account(oauth: &Value, acc: &AccountRecord) -> bool {
    oauth_identity_conflicts(oauth, organization_uuid(acc, None), account_uuid(acc, None).filter(|id| uuid::Uuid::try_parse(id).is_ok()))
}
fn oauth_access_token(oauth: &Value) -> Option<&str> {
    str_at(Some(oauth), "/accessToken").or_else(|| str_at(Some(oauth), "/access_token"))
}

async fn local_keychain_credentials(include_keychain: bool) -> Result<Option<Vec<u8>>, String> {
    #[cfg(target_os = "macos")]
    if include_keychain { return super::keychain_read_generic("Claude", KEYCHAIN_SERVICE, None).await; }
    let _ = include_keychain;
    Ok(None)
}

fn freshest_login<'a>(
    file: Option<&'a Value>, keychain: Option<&'a Value>, prefer_kc_tie: bool, id: &ActiveLocalIdentity, acc: Option<&AccountRecord>,
) -> Option<(AccountCredentials, &'a Value)> {
    let dec = |p: &'a Value| {
        let o = p.get("claudeAiOauth").unwrap_or(p);
        (!acc.is_some_and(|a| oauth_conflicts_with_account(o, a))).then(|| Some((credentials_from_oauth(o, id)?, o))).flatten()
    };
    match (file.and_then(dec), keychain.and_then(dec)) {
        (Some(f), Some(k)) if k.0.expires_at > f.0.expires_at || (k.0.expires_at == f.0.expires_at && prefer_kc_tie) => Some(k),
        (Some(f), Some(_)) => Some(f),
        (f, k) => f.or(k),
    }
}

type LocalLogin = (AccountCredentials, Option<String>, Option<String>);

async fn local_login_with_identity(include_keychain: bool) -> Result<(ActiveLocalIdentity, Option<LocalLogin>), String> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let _lock = home_lock(&home, false).await?;
    local_login_with_identity_in(&home, local_keychain_credentials(include_keychain)).await
}

async fn local_login_with_identity_in(
    home: &Path, keychain: impl Future<Output = Result<Option<Vec<u8>>, String>>,
) -> Result<(ActiveLocalIdentity, Option<LocalLogin>), String> {
    let config_path = local_config_path(home);
    let (config_id, raw_oauth) = local_config_snapshot(&config_path);
    let kc = existing_credentials(keychain.await?.as_deref())?;
    let file = existing_credentials(read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref());
    if config_id != local_identity_at(&config_path) { return Err("읽는 중 Claude 로컬 계정이 변경되었습니다".into()); }
    let eff = record_keychain_identity_observation(&config_path, raw_oauth, &config_id, kc.as_ref(), None);
    let login = freshest_login(file.as_ref().ok().and_then(Option::as_ref), kc.as_ref(), cfg!(target_os = "macos"), &eff, None);
    if login.is_none() && let Err(err) = file { return Err(err); }
    Ok((eff.clone(), login.map(|(creds, oauth)| (creds, eff.email, format_claude_plan(str_at(Some(oauth), "/subscriptionType"), str_at(Some(oauth), "/rateLimitTier"))))))
}

#[cfg(test)]
async fn local_login_in(home: &Path, kc: impl Future<Output = Result<Option<Vec<u8>>, String>>) -> Result<Option<LocalLogin>, String> {
    Ok(local_login_with_identity_in(home, kc).await?.1)
}

pub async fn read_local_auth_snapshot_checked() -> Result<(ActiveLocalIdentity, Option<(AccountCredentials, Option<String>)>), String> {
    let (id, login) = local_login_with_identity(true).await?;
    Ok((id, login.map(|(c, e, _)| (c, e))))
}
pub async fn refresh_active_local_identity_cache() -> ActiveLocalIdentity {
    let _ = local_login_with_identity(true).await;
    read_active_local_full_identity()
}
pub async fn discover_local(include_keychain: bool) -> Option<AccountRecord> {
    let (creds, email, plan) = local_login_with_identity(include_keychain).await.ok()?.1?;
    let label = email.clone().unwrap_or_else(|| "Claude Code 로컬 계정".into());
    let mut acc = new_account("claude-local-default".into(), ProviderKind::Claude, AccountSource::LocalAuto, label, email, Some(creds));
    acc.plan = plan;
    Some(acc)
}

pub async fn fetch_profile_for_account(client: &Client, account: &AccountRecord) -> Option<Value> {
    fetch_profile_for_account_with_ttl(client, account, PROFILE_CACHE_TTL_SECS).await
}

async fn fetch_profile_for_account_with_ttl(client: &Client, account: &AccountRecord, ttl_secs: i64) -> Option<Value> {
    let now = Moment::now();
    if let Some(c) = cached_profile_within(account, ttl_secs, now.wall) { return Some(c); }
    if is_profile_backed_off(&account.id, now) { return None; }
    match fetch_profile(client, access_token(account).ok()?).await {
        Ok(profile) => { store_cached_profile(account, &profile, now.wall); Some(profile) }
        Err(err) => {
            record_profile_backoff(&account.id, if err.contains("429") { PROFILE_429_COOLDOWN_SECS } else { PROFILE_ERR_COOLDOWN_SECS }, now);
            None
        }
    }
}

fn infer_claude_subscription_and_tier(plan: Option<&str>, profile: Option<&Value>) -> (Option<String>, Option<String>) {
    let plan = plan.unwrap_or_default().trim().to_ascii_lowercase();
    let sub = str_at(profile, "/organization/organization_type").map(|s| s.trim_prefix("claude_"))
        .or_else(|| plan.split_whitespace().next().map(|w| if w == "ultra" { "max" } else { w }));
    let tier = str_at(profile, "/organization/rate_limit_tier").or_else(|| match sub? {
        "max" if plan == "ultra" || plan.split_whitespace().any(|w| w == "20x") => Some("default_claude_max_20x"),
        "max" if plan.split_whitespace().any(|w| w == "5x") => Some("default_claude_max_5x"),
        "pro" => Some("default_claude_ai"),
        _ => None,
    });
    (sub.map(str::to_owned), tier.map(str::to_owned))
}

fn account_uuid<'a>(acc: &'a AccountRecord, profile: Option<&'a Value>) -> Option<&'a str> {
    str_at(profile, "/account/uuid").or_else(|| nonempty(acc.id.strip_prefix("claude-oauth-")))
}
fn organization_uuid<'a>(acc: &'a AccountRecord, profile: Option<&'a Value>) -> Option<&'a str> {
    str_at(profile, "/organization/uuid").or_else(|| nonempty(acc.credentials.as_ref()?.external_account_id.as_deref()))
}

fn build_oauth_credentials(account: &AccountRecord, profile: Option<&Value>) -> Result<Value, String> {
    let creds = account.credentials.as_ref().ok_or("Claude 계정에 저장된 인증 정보가 없습니다")?;
    let access = nonempty(creds.access_token.as_deref()).ok_or("Access token이 없어 전환할 수 없습니다")?;
    let exp = creds.expires_at.unwrap_or_else(|| Utc::now().timestamp() + 28_800);
    let exp_ms = if exp > MILLISECOND_THRESHOLD { exp } else { exp.checked_mul(1000).ok_or("Claude 토큰 만료 시간 오류")? };
    let (sub, tier) = infer_claude_subscription_and_tier(account.plan.as_deref(), profile);
    Ok(json!({
        "accessToken": access, "refreshToken": nonempty(creds.refresh_token.as_deref()).unwrap_or_default(), "expiresAt": exp_ms,
        "scopes": ["user:file_upload", "user:inference", "user:mcp_servers", "user:profile", "user:sessions:claude_code"],
        "subscriptionType": sub, "subscriptionTypeSource": "sign_in", "rateLimitTier": tier,
        "accountUuid": account_uuid(account, profile), "organizationUuid": organization_uuid(account, profile),
    }))
}

fn merge_credentials_payload(existing: Option<&Value>, oauth_obj: Value) -> Value {
    let mut merged = existing.and_then(Value::as_object).cloned().unwrap_or_default();
    merged.insert("claudeAiOauth".into(), oauth_obj);
    Value::Object(merged)
}

fn build_oauth_account_json(account: &AccountRecord, profile: Option<&Value>, existing: Option<&Value>) -> Value {
    let now = Utc::now();
    let fetched_at = match existing.and_then(|v| v.get("profileFetchedAt")) {
        Some(Value::Number(_)) => json!(now.timestamp_millis()),
        Some(Value::String(s)) if s.parse::<i64>().is_ok() => json!(now.timestamp_millis().to_string()),
        _ => json!(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    };
    let email = str_at(profile, "/account/email").or_else(|| str_at(profile, "/account/email_address")).or_else(|| nonempty(account.email.as_deref()));
    let tier = str_at(profile, "/organization/rate_limit_tier");
    let mut out = json!({
        "profileFetchedAt": fetched_at,
        "hasExtraUsageEnabled": profile.and_then(|v| v.pointer("/organization/has_extra_usage_enabled")).and_then(Value::as_bool).unwrap_or(account.extra_credits_balance.is_some()),
        "organizationRole": str_at(profile, "/organization/organization_role").or_else(|| str_at(existing, "/organizationRole")).unwrap_or("admin"),
    });
    for (k, v) in [
        ("emailAddress", email), ("accountUuid", account_uuid(account, profile)),
        ("displayName", str_at(profile, "/account/display_name")), ("fullName", str_at(profile, "/account/full_name")),
        ("organizationUuid", organization_uuid(account, profile)), ("organizationName", str_at(profile, "/organization/name")),
        ("organizationType", str_at(profile, "/organization/organization_type")), ("organizationRateLimitTier", tier),
        ("userRateLimitTier", tier), ("billingType", str_at(profile, "/organization/billing_type")),
        ("subscriptionCreatedAt", str_at(profile, "/organization/subscription_created_at")),
    ] {
        if let Some(val) = v { out[k] = json!(val); }
    }
    out
}

fn config_object(bytes: Option<&[u8]>) -> Result<Value, String> {
    match bytes {
        None => Ok(json!({})),
        Some(b) => serde_json::from_slice::<Value>(b).ok().filter(Value::is_object).ok_or_else(|| "기존 Claude 설정 JSON을 읽을 수 없습니다".into()),
    }
}

fn update_claude_json_file(path: &Path, oauth_account: Value) -> Result<(), String> {
    let prev = read_optional_file(path)?;
    let mut cfg = config_object(prev.as_deref())?;
    cfg["oauthAccount"] = oauth_account;
    write_with_backup(path, prev.as_deref(), &serde_json::to_vec_pretty(&cfg).map_err(|e| e.to_string())?)?;
    CONFIG_CACHE.invalidate(path);
    Ok(())
}

fn existing_credentials(bytes: Option<&[u8]>) -> Result<Option<Value>, String> {
    bytes.map(|b| decode_credential_json(b).filter(Value::is_object).ok_or_else(|| "기존 Claude 자격 증명 JSON을 읽을 수 없습니다".to_owned())).transpose()
}

/// (Keychain account, compact JSON payload) ready for a native generic-password write; no size cap.
type KeychainWrite = (String, Vec<u8>);

fn keychain_payload(acct: &str, payload: &Value) -> Result<KeychainWrite, String> {
    let acct = super::valid_keychain_account(acct)?.to_owned();
    Ok((acct, serde_json::to_vec(payload).map_err(|e| e.to_string())?))
}

#[cfg(target_os = "macos")]
enum KeychainUndo { Restore(KeychainWrite), RemoveCreatedItem(String) }
#[cfg(target_os = "macos")]
impl KeychainUndo {
    async fn apply(self) -> Result<(), String> {
        match self {
            Self::Restore(w) => write_keychain(w).await,
            Self::RemoveCreatedItem(acct) => super::keychain_delete_generic("Claude", KEYCHAIN_SERVICE, &acct).await,
        }
    }
}

#[cfg(target_os = "macos")]
async fn existing_keychain_item() -> Result<(String, Option<Value>), String> {
    match super::keychain_find_generic("Claude", KEYCHAIN_SERVICE, None).await? {
        Some(e) => Ok((
            e.account.filter(|a| !a.is_empty()).ok_or("기존 Claude Keychain 계정을 확인할 수 없습니다")?,
            existing_credentials(Some(&e.data))?,
        )),
        None => Ok((std::env::var("USER").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "claude".into()), None)),
    }
}

#[cfg(target_os = "macos")]
async fn prepare_keychain_write(home: &Path, oauth: &Value) -> Result<(KeychainWrite, KeychainUndo, Option<Value>), String> {
    let (acct, prev) = existing_keychain_item().await?;
    let seed = if prev.is_none() { existing_credentials(read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref())? } else { None };
    let next = keychain_payload(&acct, &merge_credentials_payload(prev.as_ref().or(seed.as_ref()), oauth.clone()))?;
    let undo = match &prev { Some(old) => KeychainUndo::Restore(keychain_payload(&acct, old)?), None => KeychainUndo::RemoveCreatedItem(acct) };
    Ok((next, undo, prev))
}

#[cfg(target_os = "macos")]
async fn write_keychain((acct, data): KeychainWrite) -> Result<(), String> {
    super::keychain_write_generic("Claude", KEYCHAIN_SERVICE, &acct, &data).await
}

fn restore_file(path: &Path, original: Option<&[u8]>, installed: &Value) -> Result<(), String> {
    if read_optional_file(path)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok()).as_ref() != Some(installed) {
        return Err(format!("{} 변경 감지, 복구 실패", path.display()));
    }
    match original { Some(b) => atomic_write_private(path, b), None => fs::remove_file(path) }
        .map_err(|e| format!("{} 복구 실패: {e}", path.display()))
}

async fn switch_local_files(
    home: &Path, account: &AccountRecord, profile: Option<&Value>, oauth: Value, write_missing: bool,
    keychain: impl Future<Output = Result<Option<Value>, String>>, undo_keychain: impl Future<Output = Result<(), String>>,
) -> Result<Option<AccountCredentials>, String> {
    let outgoing = local_identity_at(&local_config_path(home));
    let config_path = home.join(".claude.json");
    let config = config_object(read_optional_file(&config_path)?.as_deref())?;
    let identity = build_oauth_account_json(account, profile, config.get("oauthAccount"));
    let (cred_dir, path) = (home.join(".claude"), home.join(".claude/.credentials.json"));
    let prev = read_optional_file(&path)?;
    let update_disk = prev.is_some() || write_missing;
    let existing = existing_credentials(prev.as_deref())?;
    let merged = merge_credentials_payload(existing.as_ref(), oauth);
    let bytes = serde_json::to_vec(&merged).map_err(|e| e.to_string())?;
    if update_disk { fs::create_dir_all(&cred_dir).map_err(|e| e.to_string())?; }

    let old_kc = keychain.await?;
    let publish = || {
        if read_optional_file(&path)? != prev || local_identity_at(&local_config_path(home)) != outgoing {
            return Err("전환 중 Claude 자격 증명이 변경되었습니다".into());
        }
        if update_disk { write_with_backup(&path, prev.as_deref(), &bytes)?; }
        if let Err(err) = update_claude_json_file(&config_path, identity) {
            if update_disk && let Err(e) = restore_file(&path, prev.as_deref(), &merged) { return Err(format!("{err} ({e})")); }
            return Err(err);
        }
        Ok(())
    };
    if let Err(err) = publish() { undo_keychain.await.map_err(|e| format!("{err} ({e})"))?; return Err(err); }
    clear_keychain_identity_override(&local_config_path(home));
    let eff_out = keychain_explicit_identity(old_kc.as_ref())
        .filter(|_| old_kc.as_ref().is_some_and(|v| oauth_identity_conflicts(v.get("claudeAiOauth").unwrap_or(v), outgoing.org_uuid.as_deref(), outgoing.account_uuid.as_deref())))
        .unwrap_or(outgoing);
    Ok(freshest_login(existing.as_ref(), old_kc.as_ref(), cfg!(target_os = "macos"), &eff_out, None).map(|(c, _)| c))
}

async fn home_lock(home: &Path, exclusive: bool) -> Result<fs::File, String> {
    let dir = home.join(".claude");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(dir.join(".nocap-auth.lock")).map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match if exclusive { file.try_lock() } else { file.try_lock_shared() } {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(40)).await,
            Err(e) => return Err(format!("Claude 로컬 계정 잠금 실패: {e}")),
        }
    }
}

pub async fn activate_local_account_with_previous(
    account: &AccountRecord, profile: Option<&Value>, expected: ActiveLocalIdentity,
) -> Result<(Option<String>, Option<AccountCredentials>), String> {
    let oauth = build_oauth_credentials(account, profile)?;
    let home = dirs::home_dir().ok_or("홈 디렉터리를 찾을 수 없습니다")?;
    let (account, profile) = (account.clone(), profile.cloned());
    let prev = tokio::spawn(async move {
        let _guard = LOCAL_AUTH.lock().await;
        let _lock = home_lock(&home, true).await?;
        if read_active_local_full_identity() != expected { return Err("login_changed".into()); }
        #[cfg(target_os = "macos")]
        let (write, undo) = {
            let (next, undo, p) = prepare_keychain_write(&home, &oauth).await?;
            let installed = (next.0.clone(), serde_json::from_slice::<Value>(&next.1).ok());
            (async move {
                let (name, current) = existing_keychain_item().await?;
                if name != next.0 || current != p || read_active_local_full_identity() != expected
                    || current.as_ref().is_some_and(|v| oauth_identity_conflicts(v.get("claudeAiOauth").unwrap_or(v),
                        expected.org_uuid.as_deref(), expected.account_uuid.as_deref())) {
                    return Err("login_changed".into());
                }
                write_keychain(next).await?;
                Ok(p)
            }, async move {
                if existing_keychain_item().await? == installed { undo.apply().await?; }
                Ok(())
            })
        };
        #[cfg(not(target_os = "macos"))]
        let (write, undo) = (std::future::ready(Ok(None)), std::future::ready(Ok(())));
        switch_local_files(&home, &account, profile.as_ref(), oauth, !cfg!(target_os = "macos"), write, undo).await
    }).await.map_err(|_| "Claude 계정 전환 작업이 중단되었습니다")??;
    Ok((Some("reopen_claude".into()), prev))
}

pub fn format_claude_plan(sub_type: Option<&str>, tier: Option<&str>) -> Option<String> {
    let raw = nonempty(sub_type)?;
    let mut plan: String = raw.trim_prefix("claude_").split(['_', ' ']).filter(|w| !w.is_empty())
        .map(|w| { let mut c = w.chars(); c.next().map_or_else(String::new, |f| f.to_uppercase().to_string() + &c.as_str().to_lowercase()) })
        .collect::<Vec<_>>().join(" ");
    if let Some(m) = tier.and_then(|t| t.split('_').find(|p| p.strip_suffix('x').is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())))) {
        plan.push(' '); plan.push_str(m);
    }
    Some(plan)
}

pub fn matches_active_local_identity(account: &AccountRecord, active: &ActiveLocalIdentity) -> bool {
    local_identity_match(account, active) == LocalIdentityMatch::Match
}

pub(crate) fn conflicts_with_local_identity(account: &AccountRecord, active: &ActiveLocalIdentity) -> bool {
    local_identity_match(account, active) == LocalIdentityMatch::Mismatch
}

#[derive(PartialEq, Eq)]
enum LocalIdentityMatch { Match, Mismatch, Unknown }

fn local_identity_match(account: &AccountRecord, active: &ActiveLocalIdentity) -> LocalIdentityMatch {
    let orgs = nonempty(account.credentials.as_ref().and_then(|c| c.external_account_id.as_deref())).zip(nonempty(active.org_uuid.as_deref()));
    if orgs.is_some_and(|(a, b)| a != b) { return LocalIdentityMatch::Mismatch; }
    let saved_uuid = account.id.strip_prefix("claude-oauth-").and_then(|id| uuid::Uuid::try_parse(id).ok());
    let matched = if let Some((s, l)) = saved_uuid.zip(nonempty(active.account_uuid.as_deref())) {
        uuid::Uuid::try_parse(l).ok() == Some(s)
    } else if let Some((s, l)) = nonempty(account.email.as_deref()).zip(nonempty(active.email.as_deref())) {
        s.eq_ignore_ascii_case(l)
    } else if orgs.is_some() { true } else { return LocalIdentityMatch::Unknown; };
    if matched { LocalIdentityMatch::Match } else { LocalIdentityMatch::Mismatch }
}

fn adopt_live_local_credentials(account: &mut AccountRecord, id: &ActiveLocalIdentity, mut live: AccountCredentials, force: bool) -> Option<String> {
    if !matches_active_local_identity(account, id) { return None; }
    let token = nonempty(live.access_token.as_deref())?.to_owned();
    let live_org = nonempty(live.external_account_id.as_deref());
    if live_org.zip(nonempty(id.org_uuid.as_deref())).is_some_and(|(a, b)| a != b) { return None; }
    if let Some(saved) = &account.credentials {
        let saved_org = nonempty(saved.external_account_id.as_deref());
        if live_org.zip(saved_org).is_some_and(|(a, b)| a != b) { return None; }
        let (lrt, srt) = (nonempty(live.refresh_token.as_deref()), nonempty(saved.refresh_token.as_deref()));
        let diff = (lrt.is_some() && lrt != srt) || Some(token.as_str()) != nonempty(saved.access_token.as_deref());
        if live.expires_at.zip(saved.expires_at).is_some_and(|(l, v)| l < v) && !(force && diff) { return None; }
        live.refresh_token = lrt.or(srt).map(str::to_owned);
        live.external_account_id = live_org.or(saved_org).map(str::to_owned);
    }
    account.credentials = Some(live);
    Some(token)
}

async fn pull_matching_local_credentials(
    home: &Path, account: &mut AccountRecord, force: bool, keychain: impl Future<Output = Result<Option<Vec<u8>>, String>>,
) -> Option<String> {
    let cfg_path = local_config_path(home);
    let (cfg_id, raw_oauth) = local_config_snapshot(&cfg_path);
    let eff = effective_local_identity_at(&cfg_path);
    if !matches!(account.source, AccountSource::LocalAuto | AccountSource::OAuth) || !matches_active_local_identity(account, &eff) { return None; }
    let kc = keychain.await.ok()?.as_deref().and_then(decode_credential_json);
    let file = fs::read(home.join(".claude/.credentials.json")).ok().as_deref().and_then(decode_credential_json);
    if cfg_id != local_identity_at(&cfg_path) { return None; }
    let obs = record_keychain_identity_observation(&cfg_path, raw_oauth, &cfg_id, kc.as_ref(), Some(account));
    let (live, _) = freshest_login(file.as_ref(), kc.as_ref(), cfg!(target_os = "macos"), &obs, Some(account))?;
    adopt_live_local_credentials(account, &obs, live, force)
}

async fn pull_active_local_credentials(account: &mut AccountRecord) -> Option<String> {
    let _guard = LOCAL_AUTH.lock().await;
    let home = dirs::home_dir()?;
    let _lock = home_lock(&home, false).await.ok()?;
    pull_matching_local_credentials(&home, account, false, local_keychain_credentials(true)).await
}

fn payload_identity_conflicts(p: &Value, acc: &AccountRecord, active: &ActiveLocalIdentity) -> bool {
    let o = p.get("claudeAiOauth").unwrap_or(p);
    oauth_identity_conflicts(o, active.org_uuid.as_deref(), active.account_uuid.as_deref()) || oauth_conflicts_with_account(o, acc)
}
fn payload_shares_token(p: &Value, acc: &AccountRecord) -> bool {
    let (o, Some(c)) = (p.get("claudeAiOauth").unwrap_or(p), acc.credentials.as_ref()) else { return false };
    str_at(Some(o), "/refreshToken").zip(nonempty(c.refresh_token.as_deref())).is_some_and(|(a, b)| a == b)
        || oauth_access_token(o).zip(nonempty(c.access_token.as_deref())).is_some_and(|(a, b)| a == b)
}
fn payload_is_foreign_account(p: &Value, acc: &AccountRecord, active: &ActiveLocalIdentity) -> bool {
    payload_identity_conflicts(p, acc, active) && !payload_shares_token(p, acc)
}

fn patch_existing_oauth_tokens(existing: Option<Value>, account: &AccountRecord, active: &ActiveLocalIdentity, resp: Option<&RefreshResp>) -> Result<Value, String> {
    let mut payload = match existing { Some(v) => v, None => json!({"claudeAiOauth": build_oauth_credentials(account, None)?}) };
    if payload_identity_conflicts(&payload, account, active) { return Err("Claude 로컬 자격 증명의 계정이 일치하지 않습니다".into()); }
    let root = payload.as_object_mut().ok_or("Claude 자격 증명 JSON 형식 오류")?;
    let oauth = root.entry("claudeAiOauth").or_insert_with(|| json!({}));
    if !oauth.is_object() { return Err("Claude OAuth 자격 증명 JSON 형식 오류".into()); }
    let creds = account.credentials.as_ref().ok_or("Claude OAuth 자격 증명이 없습니다")?;
    let exp_ms = creds.expires_at.and_then(|s| s.checked_mul(1000)).ok_or("Claude 토큰 만료 시간 오류")?;
    oauth["accessToken"] = json!(access_token(account)?);
    if let Some(rt) = nonempty(creds.refresh_token.as_deref()) { oauth["refreshToken"] = json!(rt); }
    oauth["expiresAt"] = json!(exp_ms);
    if let Some(ttl) = resp.and_then(|r| r.refresh_token_expires_in) {
        oauth["refresh_token_expires_in"] = json!(ttl);
        if oauth.get("refreshTokenExpiresIn").is_some() { oauth["refreshTokenExpiresIn"] = json!(ttl); }
    }
    if let Some(scope) = resp.and_then(|r| r.scope.as_deref()) {
        oauth["scope"] = json!(scope);
        oauth["scopes"] = json!(scope.split_whitespace().collect::<Vec<_>>());
    }
    Ok(payload)
}

fn ensure_active_identity(home: &Path, active: &ActiveLocalIdentity) -> Result<(), String> {
    (local_identity_at(&local_config_path(home)) == *active).then_some(()).ok_or_else(|| "Claude 로컬 계정이 변경되었습니다".into())
}
fn read_credential_file(home: &Path) -> Result<Option<Value>, String> {
    existing_credentials(read_optional_file(&home.join(".claude/.credentials.json"))?.as_deref())
}

type KeychainItem = Option<(String, Option<Value>)>;
struct MirrorSnapshot { file: Option<Value>, keychain: KeychainItem, mirror_file: bool }

impl MirrorSnapshot {
    fn filter_foreign_stores(&mut self, acc: &AccountRecord, active: &ActiveLocalIdentity) -> bool {
        let kc_val = self.keychain.as_ref().and_then(|(_, v)| v.as_ref());
        let (kcf, ff) = (kc_val.is_some_and(|v| payload_is_foreign_account(v, acc, active)), self.file.as_ref().is_some_and(|v| payload_is_foreign_account(v, acc, active)));
        if (kcf || ff) && !((kc_val.is_some() && !kcf) || (self.file.is_some() && !ff)) { return true; }
        if kcf { self.keychain = None; }
        if ff { self.file = None; self.mirror_file = false; }
        false
    }
    fn pull(&self, acc: &mut AccountRecord, active: &ActiveLocalIdentity, force: bool) -> Option<String> {
        let (live, _) = freshest_login(self.file.as_ref(), self.keychain.as_ref().and_then(|(_, v)| v.as_ref()), cfg!(target_os = "macos"), active, Some(acc))?;
        adopt_live_local_credentials(acc, active, live, force)
    }
    async fn refresh<F: Future<Output = Result<RefreshResp, RefreshError>>>(&self, acc: &mut AccountRecord, active: &ActiveLocalIdentity, refresh: &mut impl FnMut(String) -> F) -> Result<RefreshResp, RefreshError> {
        self.preflight(acc, active)?;
        let r = refresh(refresh_token(acc)?).await?;
        r.apply(acc)?;
        Ok(r)
    }
    fn preflight(&self, acc: &AccountRecord, active: &ActiveLocalIdentity) -> Result<(), String> {
        let Some((name, existing)) = &self.keychain else { return Ok(()) };
        let mut probe = acc.clone();
        let c = probe.credentials.as_mut().ok_or("Claude OAuth 자격 증명이 없습니다")?;
        c.access_token.get_or_insert_with(|| "access".into());
        c.expires_at = Some(Utc::now().timestamp() + 28_800);
        keychain_payload(name, &patch_existing_oauth_tokens(existing.as_ref().or(self.file.as_ref()).cloned(), &probe, active, None)?).map(drop)
    }
}

fn check_mirror_token(expected: Option<&Value>, current: Option<&Value>, refreshed: &str) -> Result<(), String> {
    fn access(p: &Value) -> Option<&str> { oauth_access_token(p.get("claudeAiOauth").unwrap_or(p)) }
    if current.and_then(access) == Some(refreshed) || (current.is_some() == expected.is_some() && current.and_then(access) == expected.and_then(access)) {
        Ok(())
    } else { Err("토큰 갱신 중 Claude 로컬 자격 증명이 변경되었습니다".into()) }
}

async fn retry_mirror<F: Future<Output = Result<(), String>>>(op: impl Fn() -> F) -> Result<(), String> {
    if op().await.is_err() { tokio::time::sleep(Duration::from_millis(200)).await; op().await?; }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn mirror_refreshed_tokens_to_local_locked<R: Future<Output = Result<KeychainItem, String>>, W: Future<Output = Result<(), String>>>(
    home: &Path, account: &AccountRecord, expected_config: &ActiveLocalIdentity, active: &ActiveLocalIdentity,
    snap: &MirrorSnapshot, resp: &RefreshResp, read_kc: &impl Fn() -> R, write: &impl Fn(KeychainWrite) -> W,
) -> Result<(), String> {
    let refreshed = access_token(account)?;
    let kc_res = if let Some((exp_name, exp)) = &snap.keychain {
        retry_mirror(|| async {
            let (name, cur) = read_kc().await?.ok_or("Claude Keychain을 확인할 수 없습니다")?;
            ensure_active_identity(home, expected_config)?;
            if &name != exp_name { return Err("Claude Keychain 항목이 변경되었습니다".into()); }
            check_mirror_token(exp.as_ref(), cur.as_ref(), refreshed)?;
            let p = patch_existing_oauth_tokens(cur.or_else(|| snap.file.clone()), account, active, Some(resp))?;
            write(keychain_payload(&name, &p)?).await
        }).await
    } else { Ok(()) };
    let file_res = if snap.mirror_file {
        retry_mirror(|| async {
            let existing = read_credential_file(home)?;
            ensure_active_identity(home, expected_config)?;
            check_mirror_token(snap.file.as_ref(), existing.as_ref(), refreshed)?;
            if existing.is_none() && snap.keychain.is_some() { return Ok(()); }
            let p = patch_existing_oauth_tokens(existing, account, active, Some(resp))?;
            let dir = home.join(".claude");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            atomic_write_private(&dir.join(".credentials.json"), &serde_json::to_vec(&p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
        }).await
    } else { Ok(()) };
    kc_res.and(file_res)
}

fn can_refresh_account(acc: &AccountRecord) -> bool {
    acc.source == AccountSource::OAuth || (acc.source == AccountSource::LocalAuto && nonempty(acc.credentials.as_ref().and_then(|c| c.refresh_token.as_deref())).is_some())
}
fn refresh_due(acc: &AccountRecord, now: i64) -> bool {
    can_refresh_account(acc) && acc.credentials.as_ref().and_then(|c| c.expires_at).is_some_and(|e| e <= now + 120)
}
fn access_token(acc: &AccountRecord) -> Result<&str, String> {
    nonempty(acc.credentials.as_ref().and_then(|c| c.access_token.as_deref())).ok_or_else(|| "Claude OAuth 토큰이 없습니다".into())
}
fn anthropic_req(client: &Client, method: reqwest::Method, url: &str, token: &str) -> reqwest::RequestBuilder {
    client.request(method, url).bearer_auth(token).header("Accept", "application/json").header("anthropic-beta", "oauth-2025-04-20").header("User-Agent", CLAUDE_USER_AGENT)
}
async fn refresh_and_track_429(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    refresh_oauth_token_with_local_sync(client, account).await.inspect_err(|e| { if e.contains("429") { record_429(&account.id, None, Moment::now()); } })
}

pub async fn sync_usage(client: &Client, account: &mut AccountRecord, mode: SyncMode, allow_rotation: bool) -> Result<bool, String> {
    if let Some(wait) = check_rate_limit(&account.id, mode, Moment::now()) {
        return match mode {
            SyncMode::Auto | SyncMode::Reset => {
                tracing::debug!("Skipping Claude {mode:?} sync for {} ({}s backoff)", account.id, wait.num_seconds().max(1));
                Ok(false)
            }
            SyncMode::Manual => Err("Claude API HTTP 429 Too Many Requests".into()),
        };
    }
    // After a rejection the user may have signed in again through Claude Code.
    if account.source == AccountSource::LocalAuto || !may_try_login(account, mode, Moment::now()) { pull_active_local_credentials(account).await; }
    if !may_try_login(account, mode, Moment::now()) {
        tracing::debug!("Skipping Claude {mode:?} sync for {} (login rejected)", account.id);
        return Ok(false);
    }
    let res = sync_usage_and_profile(client, account, mode, allow_rotation).await;
    match &res {
        Ok(()) => clear_auth_backoff(&account.id),
        Err(e) if mode != SyncMode::Manual && !allow_rotation && can_refresh_account(account) && is_auth_rejection(e) => return Ok(false),
        Err(e) if is_auth_rejection(e) => record_auth_rejection(account, Moment::now()),
        Err(_) => {}
    }
    res.map(|()| true)
}

async fn sync_usage_and_profile(client: &Client, account: &mut AccountRecord, mode: SyncMode, allow_rotation: bool) -> Result<(), String> {
    if allow_rotation && refresh_due(account, Utc::now().timestamp()) { refresh_and_track_429(client, account).await?; }

    let (account_id, token) = (account.id.clone(), access_token(account)?.to_owned());
    let mut usage = fetch_usage_checked(client, &account_id, &token).await?;
    if usage.is_none() && (allow_rotation || mode != SyncMode::Manual) && let Some(fresh) = pull_active_local_credentials(account).await.filter(|t| t != &token) {
        usage = fetch_usage_checked(client, &account_id, &fresh).await?;
    }
    if usage.is_none() && allow_rotation && can_refresh_account(account) {
        super::remember_usage_error(account, "Claude API HTTP 401 Unauthorized".into());
        refresh_and_track_429(client, account).await?;
        usage = fetch_usage_checked(client, &account_id, access_token(account)?).await?;
    }
    let usage_val = usage.ok_or("Claude API HTTP 401 Unauthorized")?;
    account.windows = parse_windows(&usage_val)?;
    account.api_banked_resets = parse_cedar_ember_resets(&usage_val);
    account.extra_credits_balance = None;
    if let Some(eu) = usage_val.get("extra_usage").and_then(Value::as_object)
        && eu.get("is_enabled").and_then(Value::as_bool).unwrap_or(false)
        && let (Some(used), Some(limit)) = (eu.get("used_credits").and_then(Value::as_f64), eu.get("monthly_limit").and_then(Value::as_f64))
        && limit > 0.0
    {
        let (rem_usd, used_pct) = ((limit - used).max(0.0) / 100.0, ((used / limit) * 100.0).clamp(0.0, 100.0));
        account.extra_credits_balance = Some(rem_usd);
        account.windows.push(QuotaWindow {
            id: "claude-extra-usage".into(), label: format!("Extra Usage (${rem_usd:.2} left)"),
            remaining_percent: Some((100.0 - used_pct).clamp(0.0, 100.0)), used_percent: Some(used_pct),
            window_seconds: None, resets_at: None, extra_note: Some(format!("${:.2} / ${:.2}", used / 100.0, limit / 100.0)),
        });
    }

    if !allow_rotation && mode == SyncMode::Manual { return Ok(()); }
    let (pnow, pttl) = (Moment::now(), profile_ttl_for_sync_mode(mode));
    if should_fetch_profile_during_sync(account, has_cached_profile_within(account, pttl, pnow.wall), is_profile_backed_off(&account.id, pnow))
        && let Some(prof) = fetch_profile_for_account_with_ttl(client, account, pttl).await
    {
        if let Some(email) = str_at(Some(&prof), "/account/email").or_else(|| str_at(Some(&prof), "/account/email_address")) {
            account.email = Some(email.to_owned());
            if matches!(account.label.as_str(), "" | "Claude 로컬 계정" | "Claude Code 로컬 계정") { account.label = email.to_owned(); }
        }
        let disp = str_at(Some(&prof), "/organization/plan_display_name").filter(|s| !s.eq_ignore_ascii_case("max"));
        if let Some(plan) = disp.map(str::to_owned).or_else(|| format_claude_plan(str_at(Some(&prof), "/organization/organization_type"), str_at(Some(&prof), "/organization/rate_limit_tier"))) {
            account.plan = Some(plan);
        }
        if let Some(org) = str_at(Some(&prof), "/organization/uuid").or_else(|| str_at(Some(&prof), "/organization/id"))
            && let Some(c) = account.credentials.as_mut()
        { c.external_account_id = Some(org.to_owned()); }
        apply_profile_billing(&prof, account);
    }
    Ok(())
}

const RENEWAL_KEYS: &[&str] = &["current_period_end", "next_billing_date", "billing_period_end", "subscription_renews_at", "renews_at"];
const END_KEYS: &[&str] = &["cancels_at", "cancel_at", "subscription_ends_at", "ends_at"];

fn billing_fields<'a>(secs: &'a [Option<&'a Value>], keys: &'a [&'a str]) -> impl Iterator<Item = &'a Value> {
    keys.iter().flat_map(move |k| secs.iter().flatten().filter_map(move |s| s.get(*k)))
}

fn billing_date(value: &Value) -> Option<NaiveDate> {
    let inst = if let Some(text) = value.as_str().map(str::trim) {
        if let Ok(d) = NaiveDate::parse_from_str(text, "%Y-%m-%d") { return (text.len() == 10).then_some(d); }
        DateTime::parse_from_rfc3339(text).ok()?.to_utc()
    } else {
        DateTime::from_timestamp(value.as_i64().or_else(|| value.as_f64().map(|n| n.floor() as i64))?, 0)?
    };
    if !(0..=9999).contains(&inst.year()) { return None; }
    let d = inst.with_timezone(&Local).date_naive();
    (0..=9999).contains(&d.year()).then_some(d)
}

fn billing_auto_renew(secs: &[Option<&Value>]) -> Option<bool> {
    let cancels = || billing_fields(secs, &["cancel_at_period_end", "subscription_cancel_at_period_end"]).filter_map(Value::as_bool);
    let renews = || billing_fields(secs, &["will_renew", "auto_renew"]).filter_map(Value::as_bool);
    let statuses = || billing_fields(secs, &["subscription_status", "status"]).filter_map(|v| nonempty(v.as_str()));
    if cancels().any(|v| v) || renews().any(|v| !v)
        || billing_fields(secs, &["cancels_at", "cancel_at", "ends_at"]).any(|v| billing_date(v).is_some())
        || statuses().any(|s| ["canceled", "cancelled", "expired"].iter().any(|e| s.eq_ignore_ascii_case(e)))
    { return Some(false); }
    if statuses().any(|s| s.eq_ignore_ascii_case("active") || s.eq_ignore_ascii_case("trialing")) { return Some(true); }
    (renews().next().is_some() || cancels().next().is_some()).then_some(true)
}

fn exact_billing_date(secs: &[Option<&Value>], auto_renew: bool) -> Option<NaiveDate> {
    let (a, b) = if auto_renew { (RENEWAL_KEYS, END_KEYS) } else { (END_KEYS, RENEWAL_KEYS) };
    billing_fields(secs, a).chain(billing_fields(secs, b)).find_map(billing_date)
}

fn apply_profile_billing(profile: &Value, account: &mut AccountRecord) {
    if account.billing.renewal_source.as_deref() == Some("manual") { return; }
    let Some(org) = profile.get("organization") else { return };
    let secs = [Some(org), org.get("subscription"), org.get("billing")];
    let auto_renew = billing_auto_renew(&secs).unwrap_or_else(|| {
        !billing_fields(&secs, &["subscription_status", "status"]).any(|v| nonempty(v.as_str()).is_some()) && account.billing.auto_renew
    });
    if let Some(d) = exact_billing_date(&secs, auto_renew) {
        account.billing.subscription_ends_at = if auto_renew { None } else {
            billing_fields(&secs, END_KEYS).chain(billing_fields(&secs, RENEWAL_KEYS)).find(|v| billing_date(v).is_some())
                .and_then(|v| v.as_str().and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok()).map(|d| d.to_utc())
                    .or_else(|| DateTime::from_timestamp(v.as_f64()?.floor() as i64, 0)))
        };
        account.billing.sync_auto_renew(auto_renew, false);
        (account.billing.renewal_day, account.billing.next_renewal_date, account.billing.renewal_source) = (Some(d.day() as u8), Some(d.to_string()), Some("api".into()));
        return;
    }
    if !matches!(account.billing.renewal_source.as_deref(), None | Some("api_anchor")) { return; }
    account.billing.sync_auto_renew(auto_renew, false);
    if !account.billing.auto_renew && account.billing.next_renewal_date.is_some() { return; }
    if let Some(dt) = org.get("subscription_created_at").and_then(Value::as_str).and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
        if profile.pointer("/account/created_at").and_then(Value::as_str).and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|a| (dt - a).num_seconds().abs() <= 120) {
            if account.billing.renewal_source.as_deref() == Some("api_anchor") {
                (account.billing.renewal_day, account.billing.next_renewal_date, account.billing.renewal_source) = (None, None, None);
            }
            return;
        }
        (account.billing.renewal_day, account.billing.next_renewal_date, account.billing.renewal_source) = (Some(dt.with_timezone(&Local).day() as u8), None, Some("api_anchor".into()));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeWebBillingMatch { pub next_renewal_date: String, pub renewal_day: u8, pub auto_renew: bool, pub plan_title: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ClaudeWebBillingParseOutcome {
    #[serde(skip)]
    Matched(ClaudeWebBillingMatch),
    EmailMismatch { expected_email: String, detected_email: String },
    AccountMismatch { expected_org_uuid: String, detected_org_uuid: String },
    NotFound,
}

fn subscription_billing(json: &Value) -> Option<ClaudeWebBillingMatch> {
    let secs = [Some(json), json.get("subscription"), json.get("billing"), json.get("active_subscription"), json.get("stripe_subscription")];
    let auto_renew = billing_auto_renew(&secs).unwrap_or(true);
    let date = exact_billing_date(&secs, auto_renew)?;
    let plan_title = billing_fields(&secs, &["plan_display_name", "plan_name", "product_name", "plan", "tier"]).find_map(|v| nonempty(v.as_str())).map(str::to_owned);
    Some(ClaudeWebBillingMatch { next_renewal_date: date.to_string(), renewal_day: date.day() as u8, auto_renew, plan_title })
}

fn billing_cue(text: &str) -> Option<(usize, bool)> {
    const END: &[&str] = &["will end", "ends on", "cancels on", "cancel on", "expires on", "will not renew", "won't renew", "won’t renew", "canceled", "cancelled", "auto-renew off", "종료 예정", "구독이 종료", "구독 종료", "해지 예정", "취소 예정", "갱신 취소", "만료"];
    const RENEW: &[&str] = &["will renew", "renews", "next billing", "next payment", "billing date", "auto-renew", "다음 결제", "결제 예정", "자동 갱신", "갱신 예정", "갱신일", "결제일"];
    let lower = text.to_ascii_lowercase();
    let first = |cues: &[&str]| cues.iter().filter_map(|c| lower.find(c)).min();
    first(END).map(|i| (i, false)).or_else(|| first(RENEW).map(|i| (i, true)))
}

fn dom_plan_title(text: &str) -> Option<String> {
    let mut after_claude = false;
    for w in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if let Some(p) = ["Ultra", "Max", "Pro"].into_iter().find(|p| p.eq_ignore_ascii_case(w)) {
            return Some(if after_claude { format!("Claude {p}") } else { p.to_owned() });
        }
        after_claude = w.eq_ignore_ascii_case("Claude");
    }
    None
}

fn dom_date_at(text: &str, today: NaiveDate) -> Option<(NaiveDate, &str)> {
    use chrono::format::{Parsed, StrftimeItems, parse_and_remainder};
    let fmts: &[&str] = if text.as_bytes().get(..4).is_some_and(|s| s.iter().all(u8::is_ascii_digit)) {
        &["%Y-%m-%d", "%Y. %m. %d", "%Y/%m/%d", "%Y년 %m월 %d일"]
    } else if text.starts_with(|c: char| c.is_ascii_digit()) { &["%d %B %Y", "%m월 %d일"] } else { &["%B %d, %Y", "%B %d"] };
    for fmt in fmts {
        let mut p = Parsed::new();
        let Ok(rest) = parse_and_remainder(&mut p, text, StrftimeItems::new(fmt)) else { continue };
        if rest.starts_with(|c: char| c.is_ascii_alphanumeric()) { return None; }
        if p.year().is_none() {
            let yesterday = today.pred_opt()?;
            let passed = (p.month()?, p.day()?) < (yesterday.month(), yesterday.day());
            p.set_year(i64::from(yesterday.year()) + i64::from(passed)).ok()?;
        }
        return Some((p.to_naive_date().ok()?, rest));
    }
    None
}

fn dom_billing_dates(text: &str, today: NaiveDate) -> impl DoubleEndedIterator<Item = NaiveDate> {
    text.char_indices().filter_map(move |(i, c)| {
        if !c.is_ascii_alphanumeric() || (i > 0 && text.as_bytes()[i - 1].is_ascii_alphanumeric()) || text[..i].trim_end().ends_with('년') { return None; }
        dom_date_at(&text[i..], today).map(|(d, _)| d)
    })
}

fn billing_statements(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices(['\n', '.', '!', '?', ';'])
        .filter(|&(i, sep)| !(sep == "." && text[..i].ends_with(|c: char| c.is_ascii_digit()) && text[i + 1..].trim_start_matches([' ', '\t']).starts_with(|c: char| c.is_ascii_digit() || c == '에')))
        .chain(std::iter::once((text.len(), "")))
        .scan(0, |st, (end, sep)| { let s = text[*st..end].trim(); *st = end + sep.len(); Some(s) })
        .filter(|s| !s.is_empty())
}

#[optimize(speed)]
fn dom_billing(text: &str, today: NaiveDate) -> Option<ClaudeWebBillingMatch> {
    let (mut stmts, mut cand) = (billing_statements(text).peekable(), None);
    while let Some(stmt) = stmts.next() {
        let Some((cue, auto_renew)) = billing_cue(stmt) else { continue };
        let (before, after) = stmt.split_at(cue);
        let date = dom_billing_dates(after, today).next()
            .or_else(|| dom_billing_dates(before, today).next_back())
            .or_else(|| dom_date_at(stmts.peek()?, today).and_then(|(d, r)| r.trim().is_empty().then_some(d)));
        if let Some(d) = date {
            if cand.is_none() || !auto_renew { cand = Some((stmt, d, auto_renew)); }
            if !auto_renew { break; }
        }
    }
    let (stmt, d, auto_renew) = cand?;
    Some(ClaudeWebBillingMatch { next_renewal_date: d.to_string(), renewal_day: d.day() as u8, auto_renew, plan_title: dom_plan_title(stmt).or_else(|| dom_plan_title(text)) })
}

#[optimize(size)]
pub fn parse_claude_web_billing(
    expected_email: Option<&str>, expected_org_uuid: Option<&str>, detected_email: Option<&str>,
    detected_org_uuid: Option<&str>, subscription_json: Option<&Value>, body_text: Option<&str>,
) -> ClaudeWebBillingParseOutcome {
    use ClaudeWebBillingParseOutcome::*;
    let org_pair = nonempty(expected_org_uuid).zip(nonempty(detected_org_uuid));
    if let Some((e, d)) = org_pair && !e.eq_ignore_ascii_case(d) {
        return AccountMismatch { expected_org_uuid: e.into(), detected_org_uuid: d.into() };
    }
    if let Some(exp) = nonempty(expected_email) {
        match nonempty(detected_email) {
            Some(det) if !exp.eq_ignore_ascii_case(det) => return EmailMismatch { expected_email: exp.into(), detected_email: det.into() },
            None if org_pair.is_none() => return NotFound,
            _ => {}
        }
    }
    subscription_json.and_then(subscription_billing).or_else(|| dom_billing(body_text?, Local::now().date_naive())).map_or(NotFound, Matched)
}

/// A retry after a lost response reuses its id, so the server can recognize the same redemption. The id changes every
/// ten minutes because a refusal such as `not_limited` may be remembered per id and must not block a later attempt.
fn redeem_request_id(account_id: &str, grant_id: &str, now: DateTime<Utc>) -> String {
    let bucket = now.timestamp().div_euclid(REDEEM_REQUEST_BUCKET_SECS);
    let hash = Sha256::digest(format!("nocap-claude-redeem:{account_id}:{grant_id}:{bucket}"));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid().to_string()
}

pub async fn consume_reset_credit(client: &Client, account: &mut AccountRecord, credit_id: &str) -> Result<String, String> {
    let grant_id = account.api_banked_resets.iter().find(|b| b.id == credit_id).and_then(|b| b.grant_id.clone())
        .ok_or("해당 Claude 리셋권(grant_id)을 찾을 수 없습니다")?;
    if refresh_due(account, Utc::now().timestamp()) { refresh_oauth_token_with_local_sync(client, account).await?; }
    let token = access_token(account)?.to_owned();
    let org_uuid = match organization_uuid(account, None) {
        Some(u) => u.to_owned(),
        None => {
            let prof = fetch_profile_for_account(client, account).await.ok_or("Claude Organization UUID 조회 실패. 계정을 한 번 새로고침한 뒤 다시 시도해 주세요.")?;
            let u = str_at(Some(&prof), "/organization/uuid").or_else(|| str_at(Some(&prof), "/organization/id"))
                .ok_or("Claude Organization UUID를 확인하지 못했습니다. 계정을 한 번 새로고침한 뒤 다시 시도해 주세요.")?.to_owned();
            if let Some(c) = account.credentials.as_mut() { c.external_account_id = Some(u.clone()); }
            u
        }
    };
    let url = format!("https://api.anthropic.com/api/organizations/{org_uuid}/reset_rate_limits");
    let request_id = redeem_request_id(&account.id, &grant_id, Utc::now());
    let req = json!({ "program": "cedar_ember", "grant_id": grant_id, "request_id": request_id });
    let redeem = async |tok: &str| anthropic_req(client, reqwest::Method::POST, &url, tok).json(&req).timeout(Duration::from_secs(12)).send().await.map_err(|e| super::format_network_error("Claude 리셋권 발동", &e));
    let mut resp = redeem(&token).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && can_refresh_account(account) {
        refresh_oauth_token_with_local_sync(client, account).await?;
        resp = redeem(access_token(account)?).await?;
    }
    if !resp.status().is_success() { return Err(format!("Claude 리셋권 발동 거부 (HTTP {})", resp.status())); }
    let body: Value = resp.json().await.map_err(|e| format!("Claude 리셋권 응답 파싱 실패: {e}"))?;
    match body.get("result").and_then(Value::as_str).unwrap_or("unknown") {
        "reset" => Ok("Claude Banked Reset 발동 완료! 한도가 초기화되었습니다.".into()),
        "not_limited" if account.is_weekly_only() => Err("현재 주간 한도에 도달하지 않아 발동할 수 없습니다 (주간 한도가 0%일 때 사용 가능).".into()),
        "not_limited" => Err("현재 한도에 도달하지 않아 발동할 수 없습니다 (5h 또는 주간 한도가 0%일 때 사용 가능).".into()),
        "already_used" => Err("이미 사용된 리셋권입니다.".into()),
        "cooldown" => Err("리셋 쿨다운 중입니다. 잠시 후 다시 시도해 주세요.".into()),
        "ineligible" => Err("현재 계정/클라이언트 상태에서 이 리셋권을 사용할 수 없습니다.".into()),
        other => Err(format!("예상치 못한 리셋권 응답: {other}")),
    }
}

#[derive(Deserialize)]
struct RefreshResp { access_token: String, refresh_token: Option<String>, expires_in: i64, refresh_token_expires_in: Option<u64>, scope: Option<String> }
enum RefreshError { Rejected(reqwest::StatusCode), Failed(String) }
impl From<String> for RefreshError { fn from(e: String) -> Self { Self::Failed(e) } }
impl From<RefreshError> for String {
    fn from(e: RefreshError) -> Self { match e { RefreshError::Rejected(s) => format!("Claude 토큰 갱신 거부 (HTTP {s})"), RefreshError::Failed(s) => s } }
}
impl RefreshResp {
    fn apply(&self, account: &mut AccountRecord) -> Result<(), String> {
        let token = nonempty(Some(&self.access_token)).ok_or("Claude 갱신 응답에 access token이 없습니다")?;
        let exp = Utc::now().timestamp().checked_add(self.expires_in).filter(|e| self.expires_in > 0 && e.checked_mul(1000).is_some()).ok_or("Claude 갱신 토큰 만료 시간 오류")?;
        let c = account.credentials.as_mut().ok_or("Claude OAuth 자격 증명이 없습니다")?;
        c.access_token = Some(token.to_owned());
        if let Some(rt) = nonempty(self.refresh_token.as_deref()) { c.refresh_token = Some(rt.to_owned()); }
        c.expires_at = Some(exp);
        Ok(())
    }
}

fn refresh_token(acc: &AccountRecord) -> Result<String, String> {
    nonempty(acc.credentials.as_ref().and_then(|c| c.refresh_token.as_deref())).map(str::to_owned).ok_or_else(|| "Claude refresh token이 없어 재로그인이 필요합니다".into())
}

async fn refresh_oauth_token(client: &Client, rt: String) -> Result<RefreshResp, RefreshError> {
    let resp = client.post(CLAUDE_TOKEN_URL).header("User-Agent", CLAUDE_USER_AGENT).header("Accept", "application/json")
        .json(&json!({ "grant_type": "refresh_token", "client_id": CLAUDE_CLIENT_ID, "refresh_token": rt }))
        .send().await.map_err(|e| super::format_network_error("Claude 토큰 갱신", &e))?;
    if !resp.status().is_success() { return Err(RefreshError::Rejected(resp.status())); }
    resp.json().await.map_err(|e| RefreshError::Failed(format!("Claude 토큰 파싱 오류: {e}")))
}

async fn refresh_oauth_token_with_local_sync(client: &Client, account: &mut AccountRecord) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let (read, write) = (|| async { existing_keychain_item().await.map(Some) }, write_keychain);
    #[cfg(not(target_os = "macos"))]
    let (read, write) = (|| std::future::ready(Ok(None)), |_: KeychainWrite| std::future::ready(Err("Keychain을 사용할 수 없습니다".into())));
    let before = account.credentials.clone();
    let renewed = refresh_oauth_token_in(dirs::home_dir().as_deref(), account, read, write, |rt| refresh_oauth_token(client, rt)).await;
    super::save_renewed_login(account, before).await;
    renewed
}

async fn refresh_oauth_token_in<R: Future<Output = Result<KeychainItem, String>>, W: Future<Output = Result<(), String>>, F: Future<Output = Result<RefreshResp, RefreshError>>>(
    home: Option<&Path>, account: &mut AccountRecord, read_kc: impl Fn() -> R, write_kc: impl Fn(KeychainWrite) -> W, mut refresh: impl FnMut(String) -> F,
) -> Result<(), String> {
    let _guard = LOCAL_AUTH.lock().await;
    let reader = match home { Some(h) => Some(home_lock(h, false).await?), None => None };
    let cfg_path = home.map(local_config_path);
    let (cfg_id, raw_oauth) = cfg_path.as_deref().map(local_config_snapshot).unwrap_or_default();
    let eff = cfg_path.as_deref().map(effective_local_identity_at).unwrap_or_default();
    match local_identity_match(account, &eff) {
        LocalIdentityMatch::Unknown if account.source == AccountSource::LocalAuto => {
            return Err("로컬 Claude 설정(~/.claude.json)을 확인할 수 없어 안전을 위해 토큰 갱신을 보류했습니다".into());
        }
        LocalIdentityMatch::Match => {}
        _ => { drop((reader, _guard)); return refresh(refresh_token(account)?).await?.apply(account); }
    }
    let (home, cfg_path) = (home.ok_or("홈 디렉터리를 찾을 수 없습니다")?, cfg_path.ok_or("홈 디렉터리를 찾을 수 없습니다")?);
    drop(reader);
    let _lock = home_lock(home, true).await?;
    ensure_active_identity(home, &cfg_id)?;
    let (was_due, prev_access) = (refresh_due(account, Utc::now().timestamp()), access_token(account).ok().map(str::to_owned));
    let usable_pull = |acc: &AccountRecord, pulled: Option<String>| {
        pulled.is_some() && (was_due || pulled != prev_access) && acc.credentials.as_ref().and_then(|c| c.expires_at).is_some_and(|t| t > Utc::now().timestamp() + 120)
    };
    let read_snap = async |acc: &AccountRecord| {
        let mut s = MirrorSnapshot { keychain: read_kc().await?, file: read_credential_file(home)?, mirror_file: true };
        ensure_active_identity(home, &cfg_id)?;
        let obs = record_keychain_identity_observation(&cfg_path, raw_oauth.clone(), &cfg_id, s.keychain.as_ref().and_then(|(_, v)| v.as_ref()), Some(acc));
        let vo = s.filter_foreign_stores(acc, &obs);
        Ok::<_, String>((s, obs, vo))
    };

    let (mut snap, mut active, vault_only) = read_snap(account).await?;
    if vault_only { drop((_lock, _guard)); return refresh(refresh_token(account)?).await?.apply(account); }
    let pulled = snap.pull(account, &active, false);
    if usable_pull(account, pulled) { return Ok(()); }

    let resp = match snap.refresh(account, &active, &mut refresh).await {
        Ok(r) => r,
        Err(rej @ RefreshError::Rejected(reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED)) => {
            let vault_snap = account.credentials.clone();
            tokio::time::sleep(Duration::from_millis(250)).await;
            let (ns, na, nvo) = read_snap(account).await?;
            (snap, active) = (ns, na);
            if nvo { return Err(rej.into()); }
            let mut trial = account.clone();
            let pulled = snap.pull(&mut trial, &active, true);
            let changed = vault_snap.as_ref().zip(trial.credentials.as_ref()).is_some_and(|(v, l)| v.access_token != l.access_token || v.refresh_token != l.refresh_token);
            if pulled.is_none() || !changed { return Err(rej.into()); }
            if usable_pull(&trial, pulled) { account.credentials = trial.credentials; return Ok(()); }
            match snap.refresh(&mut trial, &active, &mut refresh).await {
                Ok(r) => { account.credentials = trial.credentials; r }
                Err(_) => { account.credentials = vault_snap; return Err(rej.into()); }
            }
        }
        Err(e) => return Err(e.into()),
    };
    mirror_refreshed_tokens_to_local_locked(home, account, &cfg_id, &active, &snap, &resp, &read_kc, &write_kc).await
}

enum UsageFetch { Ok(Value), Unauthorized, RateLimited { status: reqwest::StatusCode, retry_after_header: Option<String> } }

async fn fetch_usage_checked(client: &Client, account_id: &str, token: &str) -> Result<Option<Value>, String> {
    pace_usage_request().await;
    match fetch_usage(client, token).await? {
        UsageFetch::Ok(v) => { clear_429(account_id); Ok(Some(v)) }
        UsageFetch::Unauthorized => Ok(None),
        UsageFetch::RateLimited { status, retry_after_header } => {
            let now = Moment::now();
            let st = record_429(account_id, retry_after_header.as_deref(), now);
            bump_usage_pace_after_429().await;
            tracing::warn!("Claude usage API {status} for {account_id} (streak={}, auto backoff={}s)", st.consecutive_429s, now.remaining_until(st.auto_retry_after).map_or(0, |d| d.num_seconds()));
            Err(format!("Claude API HTTP {status}"))
        }
    }
}

async fn fetch_usage(client: &Client, token: &str) -> Result<UsageFetch, String> {
    let resp = anthropic_req(client, reqwest::Method::GET, USAGE_URL, token).send().await.map_err(|e| super::format_network_error("Claude", &e))?;
    match resp.status() {
        reqwest::StatusCode::UNAUTHORIZED => Ok(UsageFetch::Unauthorized),
        reqwest::StatusCode::TOO_MANY_REQUESTS => Ok(UsageFetch::RateLimited { status: resp.status(), retry_after_header: retry_after_header(&resp) }),
        st if !st.is_success() => Err(format!("Claude API HTTP {st}")),
        _ => resp.json::<Value>().await.map(UsageFetch::Ok).map_err(|e| format!("Claude 응답 파싱 실패: {e}")),
    }
}

async fn fetch_profile(client: &Client, token: &str) -> Result<Value, String> {
    let resp = anthropic_req(client, reqwest::Method::GET, PROFILE_URL, token).timeout(Duration::from_secs(5)).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() { return Err(format!("HTTP {}", resp.status())); }
    resp.json::<Value>().await.map_err(|e| e.to_string())
}

fn parse_one_window(v: &Value, usage_key: &str, id: &str, label: &str, secs: u64) -> Option<QuotaWindow> {
    let used = v.get(usage_key).and_then(Value::as_f64)?;
    Some(QuotaWindow {
        id: id.into(), label: label.into(), remaining_percent: Some((100.0 - used).clamp(0.0, 100.0)),
        used_percent: Some(used.clamp(0.0, 100.0)), window_seconds: Some(secs),
        resets_at: v.get("resets_at").and_then(Value::as_str).and_then(parse_rfc3339_utc), extra_note: None,
    })
}

#[optimize(speed)]
fn parse_windows(value: &Value) -> Result<Vec<QuotaWindow>, String> {
    const FIVE_H: u64 = 5 * 3600;
    const SEVEN_D: u64 = 7 * 86400;
    let obj = value.as_object().ok_or("Claude 사용량 형식이 올바르지 않습니다")?;
    let mut windows: Vec<_> = [
        ("five_hour", "Session (5h)", FIVE_H), ("seven_day", "Weekly (7d)", SEVEN_D),
        ("seven_day_opus", "Opus Weekly", SEVEN_D), ("seven_day_sonnet", "Sonnet Weekly", SEVEN_D),
        ("seven_day_oauth_apps", "OAuth Apps Weekly", SEVEN_D),
    ].into_iter().filter_map(|(k, l, s)| obj.get(k).and_then(|v| parse_one_window(v, "utilization", k, l, s))).collect();
    if let Some(limits) = obj.get("limits").and_then(Value::as_array) {
        for lim in limits.iter().filter(|l| l.get("kind").and_then(Value::as_str) == Some("weekly_scoped")) {
            let Some(model) = str_at(Some(lim), "/scope/model/display_name") else { continue };
            let slug = model.split(|c: char| !c.is_alphanumeric()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-").to_lowercase();
            let id = format!("claude-{slug}-weekly");
            if !slug.is_empty() && !windows.iter().any(|w| w.id == id)
                && let Some(w) = parse_one_window(lim, "percent", &id, &format!("{model} Weekly"), SEVEN_D)
            { windows.push(w); }
        }
    }
    if !windows.iter().any(|w| w.id.split('-').any(|p| p == "fable"))
        && let Some(w) = obj.get("seven_day_overage_included").and_then(|v| parse_one_window(v, "utilization", "claude-fable-weekly", "Fable Weekly", SEVEN_D))
    { windows.push(w); }
    Ok(windows)
}

#[optimize(speed)]
fn parse_cedar_ember_resets(value: &Value) -> Vec<BankedResetCredit> {
    let now = Utc::now();
    let Some(grants) = value.pointer("/cedar_ember/grants").and_then(Value::as_array) else { return vec![] };
    let mut out = Vec::new();
    for (gi, g) in grants.iter().enumerate() {
        let left = g.get("resets_left").and_then(Value::as_u64).unwrap_or(0) as usize;
        let expires_at = g.get("ends_at").and_then(Value::as_str).and_then(parse_rfc3339_utc);
        if g.get("paused").and_then(Value::as_bool).unwrap_or(false) || left == 0 || expires_at.is_some_and(|e| e <= now) { continue; }
        let gid = str_at(Some(g), "/id").or_else(|| str_at(Some(g), "/grant_id")).unwrap_or("grant");
        let clears: Vec<String> = g.get("clears").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| nonempty(v.as_str()).map(str::to_owned)).collect()).unwrap_or_default();
        let sum = (!clears.is_empty()).then(|| clears.iter().map(|k| match k.as_str() {
            "five_hour" => "5h", "seven_day" => "Weekly", "seven_day_opus" => "Opus", "seven_day_sonnet" => "Sonnet",
            "seven_day_overage_included" => "Fable", "seven_day_cowork" => "Cowork", "seven_day_oauth_apps" => "OAuth", o => o,
        }).collect::<Vec<_>>().join(" + "));
        let base = match (str_at(Some(g), "/label"), sum) {
            (Some(l), Some(c)) => format!("[{c}] {l}"), (Some(l), None) => l.to_owned(),
            (None, Some(c)) => format!("Claude Banked Reset ({c})"), (None, None) => "Claude Banked Reset".to_owned(),
        };
        let (usable_now, use_requires_limit) = (g.get("usable_now").and_then(Value::as_bool), g.get("use_requires_limit").and_then(Value::as_bool));
        for i in 0..left.min(20) {
            out.push(BankedResetCredit {
                id: format!("claude-ce-{gid}-{gi}-{i}"),
                label: if left > 1 { format!("{base} #{}", i + 1) } else { base.clone() },
                expires_at, source: "claude_api".into(), grant_id: Some(gid.to_owned()), usable_now, use_requires_limit,
                effective_expires_at: None, cutoff_by_subscription: None, survival_policy: None, clears: clears.clone(),
            });
        }
    }
    out.sort_by_key(|c| c.expires_at);
    out
}

fn find_claude_binary() -> Option<PathBuf> {
    if let Some(p) = CLAUDE_BIN_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone() && p.is_file() { return Some(p); }
    let found = dirs::home_dir().into_iter()
        .flat_map(|h| [".local/bin/claude", ".claude/local/claude", ".bun/bin/claude", ".npm-global/bin/claude"].into_iter().map(move |r| h.join(r)))
        .chain(["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].into_iter().map(PathBuf::from))
        .find(|p| p.is_file());
    if let Some(ref p) = found { *CLAUDE_BIN_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone()); }
    found
}

struct EphemeralClaudeConfigDir(PathBuf);
impl EphemeralClaudeConfigDir {
    fn new() -> io::Result<Self> {
        let p = std::env::temp_dir().join(format!("nocap-claude-5h-{}", uuid::Uuid::new_v4()));
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&p)?;
        Ok(Self(p))
    }
}
impl Drop for EphemeralClaudeConfigDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

fn five_hour_command(bin: &Path, enriched_path: &str, config_dir: &Path, token: &str) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(["-p", "ok", "--model", "haiku", "--no-session-persistence", "--disable-slash-commands", "--tools", ""])
        .current_dir(config_dir).env("PATH", enriched_path).env("CLAUDE_CONFIG_DIR", config_dir).env("CLAUDE_CODE_OAUTH_TOKEN", token)
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    for var in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY"] {
        cmd.env_remove(var);
    }
    cmd
}

pub async fn start_5h_window(client: &Client, account: &mut AccountRecord) -> Result<String, String> {
    if account.is_weekly_only() { return Err(super::WEEKLY_ONLY_START_ERROR.into()); }
    if refresh_due(account, Utc::now().timestamp()) { let _ = refresh_oauth_token_with_local_sync(client, account).await; }
    let token = access_token(account)?;
    if let Some(bin) = find_claude_binary() && let Ok(isolated) = EphemeralClaudeConfigDir::new() {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        let path = format!("{}/.local/bin:{}/.bun/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin", home.display(), home.display());
        let mut cmd = five_hour_command(&bin, &path, &isolated.0, token);
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(30), cmd.output()).await && out.status.success() {
            return Ok("Claude CLI (haiku)".into());
        }
    }
    let resp = anthropic_req(client, reqwest::Method::POST, "https://api.anthropic.com/v1/messages", token)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({ "model": "claude-haiku-4-5-20251001", "max_tokens": 1, "messages": [{ "role": "user", "content": "ok" }] }))
        .timeout(Duration::from_secs(15)).send().await.map_err(|e| super::format_network_error("Claude 5h 시동", &e))?;
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS { record_429(&account.id, retry_after_header(&resp).as_deref(), Moment::now()); }
    if !resp.status().is_success() { return Err(format!("Claude 5h 시동 거부 (HTTP {})", resp.status())); }
    Ok("Claude API (haiku)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Session5hMode;
    use crate::providers::find_idle_5h_windows;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use chrono::Duration;
    use std::{cell::Cell, future::ready};

    struct TempHome(PathBuf);
    impl TempHome {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("nocap-claude-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempHome { fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); } }

    fn fixture_account() -> AccountRecord {
        serde_json::from_value(json!({
            "id": "claude-oauth-account-a", "provider": ProviderKind::Claude, "source": AccountSource::OAuth,
            "label": "A", "email": "a@example.test", "plan": "Max 20x", "enabled": true,
            "credentials": { "access_token": "fixture-access", "refresh_token": "fixture-refresh", "expires_at": 1796412821, "external_account_id": "org-a" }
        })).unwrap()
    }
    fn read_json(p: &Path) -> Value { serde_json::from_slice(&fs::read(p).unwrap()).unwrap() }
    fn active_oauth_home() -> TempHome {
        let h = TempHome::new();
        update_claude_json_file(&h.0.join(".claude.json"), json!({"accountUuid":"account-a","organizationUuid":"org-a","emailAddress":"a@example.test"})).unwrap();
        h
    }
    #[cfg(unix)]
    fn assert_private(p: &Path) { use std::os::unix::fs::PermissionsExt; assert_eq!(fs::metadata(p).unwrap().permissions().mode() & 0o777, 0o600); }
    fn grant() -> RefreshResp {
        serde_json::from_value(json!({"access_token":"renewed","refresh_token":"renewed-refresh","expires_in":3600,"refresh_token_expires_in":86400,"scope":"user:profile user:inference"})).unwrap()
    }
    fn login_payload(a: &str, r: &str, e: i64) -> Value { json!({"claudeAiOauth":{"accessToken":a,"refreshToken":r,"expiresAt":e}}) }
    fn expected_web_bill(date: &str, auto_renew: bool, plan: Option<&str>) -> ClaudeWebBillingParseOutcome {
        ClaudeWebBillingParseOutcome::Matched(ClaudeWebBillingMatch { next_renewal_date: date.into(), renewal_day: date.parse::<NaiveDate>().unwrap().day() as u8, auto_renew, plan_title: plan.map(str::to_owned) })
    }

    #[tokio::test]
    async fn ultra_weekly_only_payload_rejects_both_timer_entry_points() {
        let mut acc = fixture_account();
        (acc.plan, acc.billing.monthly_cost, acc.credentials) = (Some("Claude Ultra".into()), Some(200.0), Some(serde_json::from_value(json!({})).unwrap()));
        acc.windows = parse_windows(&json!({"five_hour": null, "seven_day": {"utilization": 25}, "seven_day_overage_included": {"utilization": 60}})).unwrap();
        assert_eq!((acc.windows.len(), acc.windows[0].id.as_str(), acc.windows[1].id.as_str(), acc.windows[1].label.as_str(), acc.windows[1].remaining_percent), (2, "seven_day", "claude-fable-weekly", "Fable Weekly", Some(40.0)));
        assert_eq!(acc.session_5h_mode(), Session5hMode::WeeklyOnly);
        acc.windows.push(QuotaWindow { id: "manual-session".into(), label: "Session (5h)".into(), used_percent: Some(0.0), remaining_percent: Some(100.0), resets_at: None, window_seconds: Some(18_000), extra_note: None });
        assert!(acc.session_5h_mode() == Session5hMode::WeeklyOnly && find_idle_5h_windows(&acc, Utc::now()).is_empty());
        let (client, exp) = (Client::new(), Err(crate::providers::WEEKLY_ONLY_START_ERROR.to_owned()));
        assert_eq!((crate::providers::start_5h_window(&client, &mut acc, None).await, start_5h_window(&client, &mut acc).await), (exp.clone(), exp));
    }

    #[test]
    fn max_5x_needs_a_reported_idle_five_hour_window() {
        let mut acc = fixture_account();
        acc.plan = Some("Max 5x".into());
        let mut p = json!({"seven_day": {"utilization": 10}});
        acc.windows = parse_windows(&p).unwrap();
        assert!(acc.session_5h_mode() == Session5hMode::Capped && find_idle_5h_windows(&acc, Utc::now()).is_empty());
        p["five_hour"] = json!({"utilization": 0, "resets_at": null});
        acc.windows = parse_windows(&p).unwrap();
        assert_eq!(find_idle_5h_windows(&acc, Utc::now()), vec![("five_hour".into(), "Session (5h)".into())]);
    }

    #[test]
    fn reordered_scoped_limits_keep_their_ids_and_take_precedence_over_legacy_fable() {
        let fable = json!({"kind": "weekly_scoped", "scope": {"model": {"display_name": "Fable"}}, "percent": 30});
        let sonnet = json!({"kind": "weekly_scoped", "scope": {"model": {"display_name": "Sonnet 4.5"}}, "percent": 10});
        for limits in [json!([fable, sonnet]), json!([sonnet, fable])] {
            let ws = parse_windows(&json!({"seven_day_overage_included": {"utilization": 90}, "limits": limits})).unwrap();
            assert_eq!(ws.len(), 2);
            for (id, rem) in [("claude-fable-weekly", 70.0), ("claude-sonnet-4-5-weekly", 90.0)] {
                let w = ws.iter().find(|w| w.id == id).unwrap();
                assert_eq!((w.remaining_percent, w.window_seconds), (Some(rem), Some(604_800)));
            }
        }
    }

    #[test]
    fn legacy_fable_is_used_only_when_scoped_fable_is_missing_or_unusable() {
        let mut p = json!({"seven_day_overage_included": {"utilization": 90}, "limits": [{"kind": "weekly_scoped", "scope": {"model": {"display_name": "Fable 5.2"}}, "percent": null}]});
        let fb = parse_windows(&p).unwrap();
        assert_eq!((fb.len(), fb[0].id.as_str(), fb[0].used_percent), (1, "claude-fable-weekly", Some(90.0)));
        p["limits"][0]["percent"] = json!(0);
        let sc = parse_windows(&p).unwrap();
        assert_eq!((sc.len(), sc[0].id.as_str(), sc[0].used_percent), (1, "claude-fable-5-2-weekly", Some(0.0)));
    }

    #[test]
    fn desktop_profile_paths_are_stable_and_confined_to_one_component() {
        let (data, mut acc) = (Path::new("/fixture/Application Support"), fixture_account());
        let base = data.join("nocap/claude-profiles");
        for (email, folder) in [("../evil", "evil-2d6afc71"), ("a+b@x.com", "a_b_x.com-cbef0d20"), ("a_b@x.com", "a_b_x.com-b6ee04c7"), (" A+B@X.COM ", "a_b_x.com-cbef0d20")] {
            acc.email = Some(email.into());
            assert_eq!(claude_app_profile_dir(data, &acc), base.join(folder));
        }
        acc.id = "../ID/A".into();
        for email in [None, Some("  ".into())] { acc.email = email; assert_eq!(claude_app_profile_dir(data, &acc), base.join("id_a-f5794aab")); }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_profile_refuses_a_different_owner_even_if_the_folder_matches() {
        let (profile, mut acc) = (TempHome::new(), fixture_account());
        claim_desktop_profile(&profile.0, &acc).unwrap();
        let orig = acc.email.replace("another@example.test".into());
        assert!(claim_desktop_profile(&profile.0, &acc).is_err());
        acc.email = orig;
        claim_desktop_profile(&profile.0, &acc).unwrap();
        assert_private(&profile.0.join(".nocap-owner"));
    }

    #[test]
    fn desktop_profile_slugs_collapse_strip_and_limit_characters() {
        let (mut acc, long) = (fixture_account(), "a".repeat(48));
        for (email, slug) in [("/../_.한글@_%", "account"), ("._A++@__B..._", "a_b"), (&format!("{long}tail"), long.as_str())] {
            acc.email = Some(email.into());
            let name = claude_app_profile_dir(Path::new("/fixture"), &acc);
            let (prefix, hash) = name.file_name().unwrap().to_str().unwrap().rsplit_once('-').unwrap();
            assert!(prefix == slug && hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn desktop_process_matches_the_exact_profile_including_spaces() {
        let (app, profile) = ("/Users/Test User/Applications/Claude.app/Contents/MacOS/Claude", Path::new("/fixture/Application Support/profile"));
        let arg = format!("--user-data-dir={}", profile.display());
        for rest in ["", " --lang=en"] {
            assert_eq!(find_running_claude_profile_pid_in_ps(&format!("  17 {app} {arg}-2\n  invalid {app} {arg}\n    42\t{app} --flag\t{arg}{rest}"), profile), Some(42));
        }
    }

    #[test]
    fn desktop_process_rejects_helpers_renderers_and_partial_arguments() {
        let (app, helper, profile) = ("/Applications/Claude.app/Contents/MacOS/Claude", "/Applications/Claude.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper", Path::new("/fixture/Application Support/profile"));
        let arg = format!("--user-data-dir={}", profile.display());
        for cmd in [format!("{app} Helper {arg}"), format!("{helper} {arg}"), format!("{app} --type=renderer {arg}"), format!("{app} {arg} --type=gpu-process"), format!("{app} {arg}-2"), format!("{app} {arg}2"), format!("{app} --other={arg}"), format!("{app}Tool {arg}"), format!("/bin/echo {app} {arg}")] {
            assert_eq!(find_running_claude_profile_pid_in_ps(&format!(" 42 {cmd}"), profile), None, "{cmd}");
        }
    }

    #[test]
    fn default_and_isolated_window_routing_uses_only_main_processes() {
        let (app, a, b) = ("/Applications/Claude.app/Contents/MacOS/Claude", Path::new("/fixture/Application Support/profile"), Path::new("/fixture/Application Support/profile two"));
        let (default, isolated, noise) = (format!("11 {app}"), format!("12 {app} --user-data-dir={}", b.display()), format!("15 {app} Helper\n16 {app} --type=renderer\n0 {app}\n17 /bin/echo {app}\n18 {app}Tool"));
        for args in ["", " --lang=en --flag"] {
            let ps = format!("{noise}\n{default}{args}");
            assert_eq!((find_default_claude_pid_in_ps(&ps), count_running_claude_main_pids_in_ps(&ps), ClaudeProcesses::from_ps(&ps, None).can_open_default(None)), (Some(11), 1, true));
        }
        let only_b = ClaudeProcesses::from_ps(&isolated, Some(b));
        assert!(only_b.sole_target(12) && !only_b.sole_target(11) && !only_b.can_open_default(Some(b)) && !ClaudeProcesses::from_ps(&isolated, None).can_open_default(None));
        assert!(find_default_claude_pid_in_ps(&isolated).is_none() && find_running_claude_profile_pid_in_ps(&isolated, a).is_none() && ClaudeProcesses::from_ps(&noise, None).can_open_default(None));
        let ps = format!("{isolated}\n{noise}\n13 {app} --user-data-dir={} --lang=en\n{default}", a.display());
        assert_eq!(count_running_claude_main_pids_in_ps(&ps), 3);
        for (prof, pid) in [(None, 11), (Some(a), 13), (Some(b), 12)] {
            let p = ClaudeProcesses::from_ps(&ps, prof);
            assert!(p.target == Some(pid) && !p.sole_target(pid) && !p.can_open_default(prof));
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
        for inv in [base.clone(), base.join("file"), base.join("missing"), base.join("escape"), base.join("escape/"), base.join("escape/."), profile.join("nested"), profile.join("../profile one"), base.join(".."), home.0.clone()] {
            assert!(!is_valid_claude_profile_dir(&home.0, &inv), "{inv:?}");
        }
        let elsewhere = TempHome::new();
        symlink(home.0.join("nocap"), elsewhere.0.join("nocap")).unwrap();
        assert!(!is_valid_claude_profile_dir(&elsewhere.0, &elsewhere.0.join("nocap/claude-profiles/profile one")));
        fs::rename(&base, home.0.join("moved")).unwrap();
        symlink(home.0.join("moved"), &base).unwrap();
        assert!(!is_valid_claude_profile_dir(&home.0, &profile));
    }

    #[test]
    fn keychain_payload_is_compact_json_without_any_size_cap() {
        let payload = json!({"claudeAiOauth":{"accessToken":"fixture-secret","unicode":"계정\n\""}});
        let compact = serde_json::to_vec(&payload).unwrap();
        let hex = encode_hex(&compact);
        assert!(hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) && decode_security_hex(hex.as_bytes()) == compact);
        assert_eq!(decode_credential_json(encode_hex(format!("go-keyring-base64:{}", STANDARD.encode(&compact)).as_bytes()).as_bytes()), Some(payload.clone()));
        assert_eq!(keychain_payload(r#"name "A"\dev"#, &payload).unwrap(), (r#"name "A"\dev"#.to_owned(), compact));
        for acct in ["", "a\nb", "a\rb", "a\0b"] { assert!(keychain_payload(acct, &payload).is_err()); }
        let mcp: serde_json::Map<String, Value> = (0..12).map(|i| (format!("mcp-{i}"), json!({"accessToken": "t".repeat(3000), "refreshToken": "r".repeat(1000)}))).collect();
        let big = json!({"claudeAiOauth": payload["claudeAiOauth"], "mcpOAuth": mcp});
        let (_, data) = keychain_payload("user", &big).unwrap();
        assert!(data.len() > 32 * 1024 && decode_credential_json(&data) == Some(big));
    }

    #[test]
    fn oauth_payload_and_rotated_credentials_round_trip() {
        let (mut acc, id) = (fixture_account(), ActiveLocalIdentity { org_uuid: Some("org-a".into()), ..Default::default() });
        assert_eq!(build_oauth_credentials(&acc, None).unwrap(), json!({"accessToken":"fixture-access","refreshToken":"fixture-refresh","expiresAt":1796412821000_i64,"scopes":["user:file_upload","user:inference","user:mcp_servers","user:profile","user:sessions:claude_code"],"subscriptionType":"max","subscriptionTypeSource":"sign_in","rateLimitTier":"default_claude_max_20x","accountUuid":"account-a","organizationUuid":"org-a"}));
        for input in [1796412821_i64, 1796412821317] {
            acc.credentials.as_mut().unwrap().expires_at = Some(input);
            let mut o = build_oauth_credentials(&acc, None).unwrap();
            assert_eq!(o["expiresAt"], if input > MILLISECOND_THRESHOLD { input } else { input * 1000 });
            o["expiresAt"] = json!(input);
            o.as_object_mut().unwrap().remove("organizationUuid");
            let s = credentials_from_oauth(&o, &id).unwrap();
            assert_eq!((s.expires_at, s.external_account_id.as_deref(), s.access_token.as_deref(), s.refresh_token.as_deref(), s.id_token, s.project_id), (Some(1796412821), Some("org-a"), Some("fixture-access"), Some("fixture-refresh"), None, None));
        }
        let c = acc.credentials.as_mut().unwrap();
        (c.expires_at, c.refresh_token) = (None, None);
        let start = Utc::now().timestamp();
        let o = build_oauth_credentials(&acc, None).unwrap();
        assert!(o["refreshToken"] == "" && ((start + 28800) * 1000..=(Utc::now().timestamp() + 28800) * 1000).contains(&o["expiresAt"].as_i64().unwrap()));
        acc.credentials.as_mut().unwrap().access_token = Some(" \t".into());
        assert!(build_oauth_credentials(&acc, None).is_err());
    }

    #[test]
    fn infers_plans_and_honors_profile_overrides() {
        for (plan, sub, tier) in [("Max 20x", "max", "default_claude_max_20x"), ("Ultra", "max", "default_claude_max_20x"), ("Max 5x", "max", "default_claude_max_5x"), ("Pro", "pro", "default_claude_ai")] {
            assert_eq!(infer_claude_subscription_and_tier(Some(plan), None), (Some(sub.into()), Some(tier.into())));
        }
        let p = json!({"organization":{"organization_type":"claude_pro","rate_limit_tier":"profile-tier"}});
        assert_eq!(infer_claude_subscription_and_tier(Some("Ultra"), Some(&p)), (Some("pro".into()), Some("profile-tier".into())));
    }

    #[test]
    fn merges_only_the_oauth_credentials() {
        let (old, oauth) = (json!({"mcpOAuth":{"fixture":[1,2]}, "unknown":true, "claudeAiOauth":{"obsolete":true}}), json!({"refreshToken":"new"}));
        let mut exp = old.clone();
        exp["claudeAiOauth"] = oauth.clone();
        assert_eq!((merge_credentials_payload(Some(&old), oauth.clone()), merge_credentials_payload(None, oauth.clone())), (exp, json!({"claudeAiOauth": oauth})));
    }

    #[test]
    fn identity_reads_primary_or_legacy_and_trims_fields() {
        let home = TempHome::new();
        let path = home.0.join(".claude.json");
        assert_eq!(read_active_local_identity_from_path(&path), (None, None));
        fs::create_dir(home.0.join(".claude")).unwrap();
        update_claude_json_file(&home.0.join(".claude/.claude.json"), json!({"organizationUuid":" org ", "emailAddress":" a@example.test "})).unwrap();
        assert_eq!(read_active_local_identity_from_path(&local_config_path(&home.0)), (Some("org".into()), Some("a@example.test".into())));
        update_claude_json_file(&path, json!({"organizationUuid":"  ", "emailAddress":"primary"})).unwrap();
        assert_eq!(read_active_local_identity_from_path(&local_config_path(&home.0)), (None, Some("primary".into())));
        fs::write(&path, b"bad json").unwrap();
        assert!(read_active_local_identity_from_path(&path) == (None, None) && update_claude_json_file(&path, json!({})).is_err() && fs::read(path).unwrap() == b"bad json");
    }

    #[test]
    fn replaces_profile_and_preserves_other_settings_and_private_backup() {
        let home = TempHome::new();
        let (path, bak) = (home.0.join(".claude.json"), home.0.join(".claude.json.nocap.bak"));
        let old = json!({"oauthAccount":{"emailAddress":"old","accountUuid":"old","organizationUuid":"old","organizationName":"old","organizationType":"old","organizationRateLimitTier":"old","subscriptionCreatedAt":"old","profileFetchedAt":1,"organizationRole":"member","unknownOldAccountField":true},"projects":{"a":{"sample":42}},"mcpServers":{"x":{}},"tipsHistory":{"y":3},"numStartups":14});
        let orig = serde_json::to_vec(&old).unwrap();
        fs::write(&path, &orig).unwrap();
        fs::write(&bak, "older backup").unwrap();
        let mut acc = fixture_account();
        acc.extra_credits_balance = Some(0.0);
        let id = build_oauth_account_json(&acc, None, old.get("oauthAccount"));
        assert_eq!((&id["emailAddress"], &id["organizationUuid"], &id["accountUuid"], &id["hasExtraUsageEnabled"], &id["organizationRole"], id.as_object().unwrap().len()), (&json!("a@example.test"), &json!("org-a"), &json!("account-a"), &json!(true), &json!("member"), 6));
        assert!(id["profileFetchedAt"].as_i64().unwrap() > 1);
        update_claude_json_file(&path, id.clone()).unwrap();
        let mut exp = old;
        exp["oauthAccount"] = id;
        assert_eq!((read_json(&path), fs::read(&bak).unwrap()), (exp, orig));
        #[cfg(unix)]
        for p in [&path, &bak] { assert_private(p); }
    }

    #[test]
    fn maps_profile_fields_and_preserves_timestamp_representation() {
        let acc = fixture_account();
        let prof = json!({"account":{"uuid":"profile-uuid","email":" ","email_address":"profile@example.test","display_name":"Display","full_name":"Name"},"organization":{"uuid":"profile-org","name":"Org","organization_type":"claude_pro","organization_role":"user","rate_limit_tier":"tier","billing_type":"stripe","subscription_created_at":"2025-01-01","has_extra_usage_enabled":false}});
        let mut id = build_oauth_account_json(&acc, Some(&prof), None);
        assert!(DateTime::parse_from_rfc3339(id.as_object_mut().unwrap().remove("profileFetchedAt").unwrap().as_str().unwrap()).is_ok());
        assert_eq!(id, json!({"emailAddress":"profile@example.test","accountUuid":"profile-uuid","displayName":"Display","fullName":"Name","organizationUuid":"profile-org","organizationName":"Org","organizationType":"claude_pro","organizationRole":"user","organizationRateLimitTier":"tier","userRateLimitTier":"tier","billingType":"stripe","subscriptionCreatedAt":"2025-01-01","hasExtraUsageEnabled":false}));
        let o = build_oauth_credentials(&acc, Some(&prof)).unwrap();
        assert_eq!((&o["accountUuid"], &o["organizationUuid"]), (&json!("profile-uuid"), &json!("profile-org")));
        assert!(build_oauth_account_json(&acc, None, Some(&json!({"profileFetchedAt":"123"})))["profileFetchedAt"].as_str().unwrap().parse::<i64>().unwrap() > 123);
    }

    #[test]
    fn matches_active_identity_with_uuid_vetoes_and_email_fallback() {
        const ACCOUNT: &str = "76ab1111-8f0e-4c45-bad7-02eac1a11111";
        const OTHER: &str = "76ab2222-8f0e-4c45-bad7-02eac1a22222";
        let mut acc = fixture_account();
        (acc.id, acc.email) = (format!("claude-oauth-{ACCOUNT}"), Some(" a@example.test ".into()));
        for (u, o, e, exp) in [
            (Some(ACCOUNT), Some("org-a"), Some("changed@example.test"), true), (Some(ACCOUNT), Some("other-org"), Some("a@example.test"), false),
            (Some(OTHER), Some("org-a"), Some("a@example.test"), false), (None, Some("other-org"), Some("a@example.test"), false),
            (None, Some("org-a"), Some("other@example.test"), false), (None, Some("org-a"), None, true),
            (None, None, Some(" A@EXAMPLE.TEST "), true), (None, None, Some("other@example.test"), false), (None, Some(" "), Some(" "), false),
        ] {
            let active = ActiveLocalIdentity { account_uuid: u.map(str::to_owned), org_uuid: o.map(str::to_owned), email: e.map(str::to_owned) };
            assert_eq!(matches_active_local_identity(&acc, &active), exp, "{active:?}");
        }
        let active = ActiveLocalIdentity { account_uuid: Some(OTHER.into()), email: acc.email.clone(), ..Default::default() };
        for id in ["claude-local-default", "claude-oauth-invalid", OTHER] {
            acc.id = id.into();
            assert!(matches_active_local_identity(&acc, &active) && !matches_active_local_identity(&acc, &ActiveLocalIdentity { email: None, ..active.clone() }));
        }
    }

    #[test]
    fn local_auto_refresh_uses_saved_refresh_token_and_expiry() {
        let (mut acc, now) = (fixture_account(), 1_800_000_000);
        acc.source = AccountSource::LocalAuto;
        for (exp, due) in [(now - 1, true), (now + 120, true), (now + 121, false)] {
            acc.credentials.as_mut().unwrap().expires_at = Some(exp);
            assert!(can_refresh_account(&acc) && refresh_due(&acc, now) == due);
        }
        acc.credentials.as_mut().unwrap().expires_at = Some(now);
        for tok in [None, Some("  ".into())] {
            acc.credentials.as_mut().unwrap().refresh_token = tok;
            assert!(!can_refresh_account(&acc) && !refresh_due(&acc, now));
        }
    }

    #[test]
    fn five_hour_command_pins_the_selected_token_in_the_environment() {
        let (mut acc, isolated) = (fixture_account(), EphemeralClaudeConfigDir::new().unwrap());
        let p = isolated.0.clone();
        assert!(p.is_dir());
        #[cfg(unix)]
        { use std::os::unix::fs::PermissionsExt; assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o700); }
        for source in [AccountSource::OAuth, AccountSource::LocalAuto] {
            acc.source = source;
            let token = access_token(&acc).unwrap();
            let cmd = five_hour_command(Path::new("synthetic-claude"), "/synthetic", &p, token);
            let ev = |n: &str| cmd.as_std().get_envs().find(|(k, _)| *k == n).map(|(_, v)| v.and_then(|s| s.to_str()));
            assert_eq!((ev("CLAUDE_CODE_OAUTH_TOKEN"), ev("CLAUDE_CONFIG_DIR"), ev("ANTHROPIC_API_KEY"), ev("ANTHROPIC_BASE_URL")), (Some(Some(token)), Some(p.to_str()), Some(None), Some(None)));
            assert!(cmd.as_std().get_args().all(|a| a != token));
            assert_eq!(cmd.as_std().get_current_dir(), Some(p.as_path()), "runs in the private 0o700 directory, not /tmp");
        }
        drop(isolated);
        assert!(!p.exists());
        for v in [None, Some(" ".into())] { acc.credentials.as_mut().unwrap().access_token = v; assert!(access_token(&acc).is_err()); }
    }

    #[tokio::test]
    async fn split_brain_foreign_keychain_refreshes_vault_only_and_tracks_true_owner() {
        const UUID_A: &str = "11111111-1111-4111-8111-111111111111";
        const UUID_B: &str = "22222222-2222-4222-8222-222222222222";
        let home = TempHome::new();
        let cfg = home.0.join(".claude.json");
        update_claude_json_file(&cfg, json!({"accountUuid": UUID_A, "organizationUuid": "org-a", "emailAddress": "a@example.test", "profileFetchedAt": 1000})).unwrap();
        let (mut a, mut b) = (fixture_account(), fixture_account());
        (a.id, a.credentials.as_mut().unwrap().expires_at) = (format!("claude-oauth-{UUID_A}"), Some(1));
        (b.id, b.email) = (format!("claude-oauth-{UUID_B}"), Some("b@example.test".into()));
        let bc = b.credentials.as_mut().unwrap();
        (bc.access_token, bc.refresh_token, bc.external_account_id, bc.expires_at) = (Some("b-access".into()), Some("b-refresh".into()), Some("org-b".into()), Some(1));
        let kc_b = json!({"claudeAiOauth":{"accessToken":"b-access","refreshToken":"b-refresh","expiresAt":1000,"accountUuid":UUID_B,"organizationUuid":"org-b"}});

        let (writes, calls) = (Cell::new(0), Cell::new(0));
        refresh_oauth_token_in(Some(&home.0), &mut a, || ready(Ok(Some(("test".into(), Some(kc_b.clone()))))), |_| { writes.set(writes.get() + 1); ready(Ok(())) }, |rt| { assert_eq!(rt, "fixture-refresh"); calls.set(calls.get() + 1); ready(Ok(grant())) }).await.unwrap();
        assert_eq!((calls.get(), writes.get(), access_token(&a).unwrap()), (1, 0, "renewed"));
        let obs = effective_local_identity_at(&cfg);
        assert_eq!((obs.account_uuid.as_deref(), obs.org_uuid.as_deref()), (Some(UUID_B), Some("org-b")));

        refresh_oauth_token_in(Some(&home.0), &mut b, || ready(Ok(Some(("test".into(), Some(kc_b.clone()))))), |(acct, data): KeychainWrite| {
            writes.set(writes.get() + 1);
            assert_eq!(acct, "test");
            let p = decode_credential_json(&data).unwrap();
            assert_eq!((&p["claudeAiOauth"]["accountUuid"], &p["claudeAiOauth"]["accessToken"], &p["claudeAiOauth"]["refreshToken"]), (&json!(UUID_B), &json!("renewed"), &json!("renewed-refresh")));
            ready(Ok(()))
        }, |rt| { assert_eq!(rt, "b-refresh"); ready(Ok(grant())) }).await.unwrap();
        assert_eq!((writes.get(), access_token(&b).unwrap()), (1, "renewed"));

        update_claude_json_file(&cfg, json!({"accountUuid": UUID_A, "organizationUuid": "org-a", "emailAddress": "a@example.test", "profileFetchedAt": 2000})).unwrap();
        let after = effective_local_identity_at(&cfg);
        assert_eq!((after.account_uuid.as_deref(), after.org_uuid.as_deref()), (Some(UUID_A), Some("org-a")));

        let (mut shared, shared_calls) = (kc_b, Cell::new(0));
        shared["claudeAiOauth"]["refreshToken"] = json!("renewed-refresh");
        let err = refresh_oauth_token_in(Some(&home.0), &mut a, || ready(Ok(Some(("test".into(), Some(shared.clone()))))), |_| ready(Ok(())), |_| { shared_calls.set(shared_calls.get() + 1); ready(Ok(grant())) }).await.unwrap_err();
        assert_eq!((err.as_str(), shared_calls.get()), ("Claude 로컬 자격 증명의 계정이 일치하지 않습니다", 0));
    }

    #[tokio::test]
    async fn split_brain_mixed_stores_only_mirrors_matching_store() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let foreign = json!({"claudeAiOauth":{"accessToken":"other-access","refreshToken":"other-refresh","expiresAt":1000,"accountUuid":"account-b","organizationUuid":"org-b"}});
        fs::write(&disk, foreign.to_string()).unwrap();
        let mut acc = fixture_account();
        acc.credentials.as_mut().unwrap().expires_at = Some(1);
        let kc = json!({"claudeAiOauth":{"accessToken":"fixture-access","refreshToken":"fixture-refresh","expiresAt":1000,"accountUuid":"account-a","organizationUuid":"org-a"}});
        let writes = Cell::new(0);
        refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(Some(("test".into(), Some(kc.clone()))))), |_| { writes.set(writes.get() + 1); ready(Ok(())) }, |_| ready(Ok(grant()))).await.unwrap();
        assert_eq!((writes.get(), access_token(&acc).unwrap(), read_json(&disk)), (1, "renewed", foreign));
    }

    #[tokio::test]
    async fn local_sync_rejects_cross_account_tokens_and_preserves_rotation() {
        let home = TempHome::new();
        let (cfg, disk) = (home.0.join(".claude.json"), home.0.join(".claude/.credentials.json"));
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let mut acc = fixture_account();
        (acc.source, acc.id) = (AccountSource::LocalAuto, "claude-local-default".into());
        let saved = acc.credentials.clone();
        let mut oauth = json!({"accessToken":"rotated","refreshToken":"next","expiresAt":1796412821317_i64,"organizationUuid":"org-a","accountUuid":"account-b"});
        let write = |o: &Value| fs::write(&disk, json!({"claudeAiOauth":o}).to_string()).unwrap();
        write(&oauth);
        for id in [json!({}), json!({"organizationUuid":"org-a","emailAddress":"other@example.test"}), json!({"organizationUuid":"other-org","emailAddress":"a@example.test"}), json!({"organizationUuid":"org-a","emailAddress":"a@example.test","accountUuid":"account-a"})] {
            update_claude_json_file(&cfg, id).unwrap();
            assert!(pull_matching_local_credentials(&home.0, &mut acc, false, ready(Ok(None))).await.is_none() && acc.credentials == saved);
        }
        (oauth["accountUuid"], oauth["organizationUuid"]) = (json!("account-a"), json!("other-org"));
        write(&oauth);
        assert!(pull_matching_local_credentials(&home.0, &mut acc, false, ready(Ok(None))).await.is_none() && acc.credentials == saved);
        oauth["organizationUuid"] = json!("org-a");
        write(&oauth);
        update_claude_json_file(&cfg, json!({"organizationUuid":"org-a","emailAddress":"A@EXAMPLE.TEST"})).unwrap();
        assert_eq!(pull_matching_local_credentials(&home.0, &mut acc, false, ready(Ok(None))).await.as_deref(), Some("rotated"));
        (oauth["expiresAt"], oauth["refreshToken"]) = (json!(1), json!("expired-refresh"));
        write(&oauth);
        assert!(pull_matching_local_credentials(&home.0, &mut acc, false, ready(Ok(None))).await.is_none());
        let c = acc.credentials.unwrap();
        assert_eq!((c.refresh_token.as_deref(), c.expires_at), (Some("next"), Some(1796412821)));
    }

    #[tokio::test]
    async fn active_oauth_adopts_expired_keychain_rotation() {
        let home = active_oauth_home();
        let path = home.0.join(".claude/.credentials.json");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, b"unreadable JSON").unwrap();
        let now = Utc::now().timestamp();
        for (ve, force, adopt) in [(Some(now - 1), false, false), (Some(now - 1), true, true), (Some(now - 2), false, true), (Some(now - 3), false, true), (None, false, true)] {
            let mut acc = fixture_account();
            acc.credentials.as_mut().unwrap().expires_at = ve;
            let saved = acc.credentials.clone();
            let bytes = json!({"claudeAiOauth":{"accessToken":"cli-access","refreshToken":"cli-refresh","expiresAt":(now - 2) * 1000}}).to_string().into_bytes();
            let tok = pull_matching_local_credentials(&home.0, &mut acc, force, async { Ok(Some(bytes)) }).await;
            if adopt {
                let c = acc.credentials.unwrap();
                assert_eq!((tok.as_deref(), c.refresh_token.as_deref(), c.expires_at), (Some("cli-access"), Some("cli-refresh"), Some(now - 2)));
            } else { assert!(tok.is_none() && acc.credentials == saved); }
        }
    }

    #[test]
    fn forced_adoption_checks_org_and_preserves_missing_fields() {
        let mut acc = fixture_account();
        let id = ActiveLocalIdentity { email: acc.email.clone(), ..Default::default() };
        let mut live = acc.credentials.clone().unwrap();
        live.expires_at = Some(1);
        assert!(adopt_live_local_credentials(&mut acc, &id, live.clone(), true).is_none());
        (live.access_token, live.refresh_token, live.external_account_id) = (Some("rotated-access".into()), Some(" ".into()), Some("other-org".into()));
        assert!(adopt_live_local_credentials(&mut acc, &id, live.clone(), true).is_none());
        live.external_account_id = None;
        assert_eq!(adopt_live_local_credentials(&mut acc, &id, live, true).as_deref(), Some("rotated-access"));
        let c = acc.credentials.unwrap();
        assert_eq!((c.refresh_token.as_deref(), c.external_account_id.as_deref()), (Some("fixture-refresh"), Some("org-a")));
    }

    #[tokio::test]
    async fn inactive_or_switched_oauth_never_adopts_keychain_credentials() {
        let (home, mut acc) = (active_oauth_home(), fixture_account());
        let saved = acc.credentials.clone();
        let tok = pull_matching_local_credentials(&home.0, &mut acc, true, async {
            update_claude_json_file(&home.0.join(".claude.json"), json!({"emailAddress":"b@example.test","organizationUuid":"org-a"})).unwrap();
            Ok(Some(br#"{"claudeAiOauth":{"accessToken":"other-access","refreshToken":"other-refresh"}}"#.to_vec()))
        }).await;
        assert!(tok.is_none() && acc.credentials == saved);
        assert!(pull_matching_local_credentials(&home.0, &mut acc, true, async { panic!("inactive account opened Keychain") }).await.is_none() && acc.credentials == saved);
    }

    #[test]
    fn patch_existing_oauth_tokens_preserves_cli_metadata_and_siblings() {
        let mut acc = fixture_account();
        let active = ActiveLocalIdentity { account_uuid: Some("account-a".into()), org_uuid: Some("org-a".into()), email: acc.email.clone() };
        let orig = json!({"mcpOAuth":{"server":{"accessToken":"mcp-access"}},"claudeAiOauth":{"accessToken":"old","refreshToken":"old-refresh","expiresAt":1,"scopes":["user:plugins","user:profile"],"accountUuid":"account-a","organizationUuid":"org-a","subscriptionType":"max","rateLimitTier":"custom","unknown":{"keep":true}}});
        let mut exp = orig.clone();
        (exp["claudeAiOauth"]["accessToken"], exp["claudeAiOauth"]["refreshToken"], exp["claudeAiOauth"]["expiresAt"]) = (json!("fixture-access"), json!("fixture-refresh"), json!(1796412821000_i64));
        assert_eq!(patch_existing_oauth_tokens(Some(orig.clone()), &acc, &active, None).unwrap(), exp);
        acc.credentials.as_mut().unwrap().refresh_token = None;
        exp["claudeAiOauth"]["refreshToken"] = json!("old-refresh");
        assert_eq!(patch_existing_oauth_tokens(Some(orig.clone()), &acc, &active, None).unwrap(), exp);
        let mut other = orig;
        other["claudeAiOauth"]["accountUuid"] = json!("account-b");
        assert!(patch_existing_oauth_tokens(Some(other), &acc, &active, None).is_err());
    }

    #[tokio::test]
    async fn stale_local_pair_only_retried_after_rejection_and_rolled_back_on_failure() {
        use reqwest::StatusCode;
        for (status, retry, success) in [(StatusCode::BAD_REQUEST, "error", false), (StatusCode::UNAUTHORIZED, "empty", false), (StatusCode::BAD_REQUEST, "expired", false), (StatusCode::UNAUTHORIZED, "grant", true), (StatusCode::SERVICE_UNAVAILABLE, "unused", false)] {
            let (home, mut acc) = (active_oauth_home(), fixture_account());
            acc.credentials.as_mut().unwrap().expires_at = Some(Utc::now().timestamp() + 3600);
            let (saved, local, mut attempts) = (acc.credentials.clone(), login_payload("stale-access", "stale-refresh", 1), vec![]);
            let res = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(Some(("test".into(), Some(local.clone()))))), |_| ready(Ok(())), |rt| {
                attempts.push(rt);
                ready(if attempts.len() == 1 { Err(RefreshError::Rejected(status)) } else {
                    match retry {
                        "error" => Err(RefreshError::Failed("fixture error".into())),
                        "empty" => Ok(RefreshResp { access_token: " ".into(), ..grant() }),
                        "expired" => Ok(RefreshResp { expires_in: 0, ..grant() }),
                        "grant" => Ok(grant()),
                        _ => panic!("unexpected retry"),
                    }
                })
            }).await;
            if status.is_server_error() { assert_eq!(attempts, ["fixture-refresh"]); } else { assert_eq!(attempts, ["fixture-refresh", "stale-refresh"]); }
            assert_eq!(res.is_ok(), success);
            if success { assert_eq!(access_token(&acc).unwrap(), "renewed"); } else { assert_eq!(acc.credentials, saved); }
        }
    }

    #[tokio::test]
    async fn refresh_race_repulls_only_a_changed_pair_and_reuses_fresh_cli_access() {
        for (rotate, ok) in [(false, false), (true, true)] {
            let (home, mut acc, mut calls) = (active_oauth_home(), fixture_account(), 0);
            acc.credentials.as_mut().unwrap().expires_at = Some(1);
            let disk = home.0.join(".claude/.credentials.json");
            let res = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(None)), |_| ready(Ok(())), |_| {
                calls += 1;
                if rotate { fs::write(&disk, login_payload("cli", "cli-refresh", Utc::now().timestamp() + 3600).to_string()).unwrap(); }
                ready(Err(RefreshError::Rejected(reqwest::StatusCode::BAD_REQUEST)))
            }).await;
            assert_eq!((calls, res.is_ok(), access_token(&acc).unwrap()), (1, ok, if rotate { "cli" } else { "fixture-access" }));
        }
    }

    #[tokio::test]
    async fn skips_refresh_for_fresh_pull_but_refreshes_an_already_rejected_access_token() {
        let (home, mut acc, mut attempts) = (active_oauth_home(), fixture_account(), 0);
        acc.credentials.as_mut().unwrap().expires_at = Some(1);
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        fs::write(&disk, login_payload("fresh-cli", "cli-refresh", Utc::now().timestamp() + 3600).to_string()).unwrap();
        for expected in [0, 1] {
            refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(None)), |_| ready(Ok(())), |_| { attempts += 1; ready(Ok(grant())) }).await.unwrap();
            assert_eq!(attempts, expected);
        }
        assert_eq!(read_json(&disk)["claudeAiOauth"]["accessToken"], "renewed");
        #[cfg(unix)]
        assert_private(&disk);
    }

    #[tokio::test]
    async fn large_keychain_items_mirror_refreshed_tokens_without_truncation() {
        for pad in [1850, 4096, 32 * 1024] {
            let (home, mut acc, mut calls, writes) = (active_oauth_home(), fixture_account(), 0, Cell::new(0));
            acc.credentials.as_mut().unwrap().expires_at = Some(1);
            let mut local = login_payload("fixture-access", "fixture-refresh", 1);
            local["padding"] = json!("x".repeat(pad));
            refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(Some(("test".into(), Some(local.clone()))))), |(_, data): KeychainWrite| {
                let p = decode_credential_json(&data).unwrap();
                assert_eq!((p["padding"].as_str().map(str::len), &p["claudeAiOauth"]["accessToken"]), (Some(pad), &json!("renewed")));
                writes.set(writes.get() + 1);
                ready(Ok(()))
            }, |_| { calls += 1; ready(Ok(grant())) }).await.unwrap();
            assert_eq!((calls, writes.get()), (1, 1));
        }
        let (home, mut acc, mut calls) = (active_oauth_home(), fixture_account(), 0);
        acc.credentials.as_mut().unwrap().expires_at = Some(1);
        let local = login_payload("fixture-access", "fixture-refresh", 1);
        let err = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(Some(("bad\nacct".into(), Some(local.clone()))))), |_| ready(Err("unexpected mirror".into())), |_| { calls += 1; ready(Ok(grant())) }).await.unwrap_err();
        assert!(err.contains("Keychain") && calls == 0, "invalid Keychain account aborts before spending the refresh token");
    }

    #[tokio::test]
    async fn keychain_read_failure_aborts_active_refresh_before_http() {
        let (home, mut acc, mut attempts) = (active_oauth_home(), fixture_account(), 0);
        let saved = acc.credentials.clone();
        let err = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Err("synthetic Keychain timeout".into())), |_| ready(Ok(())), |_| { attempts += 1; ready(Ok(grant())) }).await.unwrap_err();
        assert_eq!((err.as_str(), attempts, acc.credentials), ("synthetic Keychain timeout", 0, saved));
    }

    #[tokio::test]
    async fn local_auto_with_unknown_identity_defers_refresh() {
        let (home, mut acc, mut calls) = (TempHome::new(), fixture_account(), 0);
        acc.source = AccountSource::LocalAuto;
        for cfg in [None, Some("{}"), Some("bad JSON")] {
            if let Some(b) = cfg { fs::write(home.0.join(".claude.json"), b).unwrap(); }
            let err = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(None)), |_| ready(Ok(())), |_| { calls += 1; ready(Ok(grant())) }).await.unwrap_err();
            assert_eq!(err, "로컬 Claude 설정(~/.claude.json)을 확인할 수 없어 안전을 위해 토큰 갱신을 보류했습니다");
        }
        assert_eq!(calls, 0);
    }

    #[tokio::test]
    async fn mirror_rechecks_token_and_identity_and_retries_transient_writes() {
        for change in ["none", "token", "identity", "persistent error"] {
            let (home, mut acc) = (active_oauth_home(), fixture_account());
            acc.credentials.as_mut().unwrap().expires_at = Some(1);
            let (reads, writes, refreshed) = (Cell::new(0), Cell::new(0), Cell::new(0));
            let res = refresh_oauth_token_in(Some(&home.0), &mut acc, || {
                assert!(LOCAL_AUTH.try_lock().is_err());
                let n = reads.get();
                reads.set(n + 1);
                if n == 2 && change == "identity" { update_claude_json_file(&home.0.join(".claude.json"), json!({"emailAddress":"b@example.test"})).unwrap(); }
                let mut p = login_payload(if n >= 2 && change == "token" { "other" } else { "fixture-access" }, "fixture-refresh", 1);
                p["unknown"] = json!(n);
                ready(Ok(Some(("test".into(), Some(p)))))
            }, |(_, data): KeychainWrite| {
                assert!(LOCAL_AUTH.try_lock().is_err());
                writes.set(writes.get() + 1);
                ready(if writes.get() == 1 || change == "persistent error" { Err("test write failure".into()) } else {
                    let p = decode_credential_json(&data).unwrap();
                    assert_eq!((&p["unknown"], &p["claudeAiOauth"]["scope"], &p["claudeAiOauth"]["scopes"], &p["claudeAiOauth"]["refresh_token_expires_in"]), (&json!(2), &json!("user:profile user:inference"), &json!(["user:profile", "user:inference"]), &json!(86400)));
                    Ok(())
                })
            }, |_| { assert!(LOCAL_AUTH.try_lock().is_err()); refreshed.set(refreshed.get() + 1); ready(Ok(grant())) }).await;
            assert_eq!((res.is_ok(), writes.get(), refreshed.get(), acc.credentials.unwrap().refresh_token.as_deref(), home.0.join(".claude/.credentials.json").exists()), (change == "none", if matches!(change, "token" | "identity") { 1 } else { 2 }, 1, Some("renewed-refresh"), false));
        }
    }

    #[tokio::test]
    async fn file_only_mirror_preserves_a_concurrent_cli_switch() {
        let (home, mut acc) = (active_oauth_home(), fixture_account());
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let switched = login_payload("other", "other-refresh", 10);
        fs::write(&disk, login_payload("fixture-access", "fixture-refresh", 1).to_string()).unwrap();
        let res = refresh_oauth_token_in(Some(&home.0), &mut acc, || ready(Ok(None)), |_| ready(Ok(())), |_| {
            update_claude_json_file(&home.0.join(".claude.json"), json!({"emailAddress":"b@example.test"})).unwrap();
            fs::write(&disk, switched.to_string()).unwrap();
            ready(Ok(grant()))
        }).await;
        assert!(res.is_err() && read_json(&disk) == switched && access_token(&acc).unwrap() == "renewed");
    }

    #[tokio::test]
    async fn switches_file_stores_and_recovers_from_later_failure() {
        let (home, acc) = (TempHome::new(), fixture_account());
        let (cfg, disk, oauth) = (home.0.join(".claude.json"), home.0.join(".claude/.credentials.json"), build_oauth_credentials(&acc, None).unwrap());
        let sw = |wm, res| switch_local_files(&home.0, &acc, None, oauth.clone(), wm, ready(res), ready(Ok(())));
        sw(false, Err("synthetic Keychain failure".into())).await.unwrap_err();
        assert!(!cfg.exists() && !disk.exists());
        sw(false, Ok(None)).await.unwrap();
        assert!(cfg.exists() && !disk.exists());
        sw(true, Ok(None)).await.unwrap();
        assert_eq!(read_json(&disk), json!({"claudeAiOauth": oauth}));
        let (old_d, old_c) = (br#"{"claudeAiOauth":{"accessToken":"old"},"mcpOAuth":{"a":1}}"#, br#"{"projects":{"p":{}},"oauthAccount":{"accountUuid":"old"}}"#);
        fs::write(&disk, old_d).unwrap();
        fs::write(&cfg, old_c).unwrap();
        sw(false, Err("synthetic Keychain failure".into())).await.unwrap_err();
        assert_eq!((fs::read(&disk).unwrap(), fs::read(&cfg).unwrap()), (old_d.to_vec(), old_c.to_vec()));
        sw(false, Ok(None)).await.unwrap();
        let bak = disk.with_file_name(".credentials.json.nocap.bak");
        assert_eq!((read_json(&disk), read_json(&cfg)["projects"].clone(), fs::read(&bak).unwrap()), (json!({"claudeAiOauth":oauth,"mcpOAuth":{"a":1}}), json!({"p":{}}), old_d.to_vec()));
        #[cfg(unix)]
        for p in [&disk, &bak] { assert_private(p); }
        fs::write(&disk, b"invalid").unwrap();
        let prev = fs::read(&cfg).unwrap();
        sw(false, Ok(None)).await.unwrap_err();
        assert_eq!((fs::read(&disk).unwrap(), fs::read(&cfg).unwrap()), (b"invalid".to_vec(), prev));
    }

    #[tokio::test]
    async fn discovers_complete_file_or_keychain_credentials() {
        let home = TempHome::new();
        let (cfg, disk) = (home.0.join(".claude.json"), home.0.join(".claude/.credentials.json"));
        fs::create_dir(disk.parent().unwrap()).unwrap();
        update_claude_json_file(&cfg, json!({"organizationUuid":"org-a","emailAddress":"a@example.test"})).unwrap();
        let mut p = json!({"claudeAiOauth":{"accessToken":"file","refreshToken":"rotated","expiresAt":1796412821317_i64,"subscriptionType":"max","rateLimitTier":"default_claude_max_5x"}});
        fs::write(&disk, p.to_string()).unwrap();
        let (c, e, pl) = local_login_in(&home.0, ready(Ok(None))).await.unwrap().unwrap();
        assert_eq!((e.as_deref(), pl.as_deref(), c.access_token.as_deref(), c.refresh_token.as_deref(), c.expires_at, c.external_account_id.as_deref()), (Some("a@example.test"), Some("Max 5x"), Some("file"), Some("rotated"), Some(1796412821), Some("org-a")));
        fs::remove_file(&disk).unwrap();
        (p["claudeAiOauth"]["accessToken"], p["claudeAiOauth"]["organizationUuid"]) = (json!("keychain"), json!("org-a"));
        let (c2, _, _) = local_login_in(&home.0, ready(Ok(Some(encode_hex(p.to_string().as_bytes()).into_bytes())))).await.unwrap().unwrap();
        assert_eq!((c2.access_token.as_deref(), c2.refresh_token.as_deref(), c2.expires_at), (Some("keychain"), Some("rotated"), Some(1796412821)));
        assert!(local_login_in(&home.0, async { update_claude_json_file(&cfg, json!({"organizationUuid":"org-b","emailAddress":"b@example.test"})).unwrap(); Ok(Some(p.to_string().into_bytes())) }).await.is_err());
    }

    #[tokio::test]
    async fn failed_config_commit_restores_credentials_and_undoes_keychain() {
        let (home, acc) = (TempHome::new(), fixture_account());
        let (path, cfg, orig) = (home.0.join(".claude/.credentials.json"), home.0.join(".claude.json"), br#"{"mcpOAuth":{},"claudeAiOauth":{"accessToken":"previous"}}"#);
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, orig).unwrap();
        fs::write(&cfg, b"{}").unwrap();
        fs::create_dir(home.0.join(".claude.json.nocap.bak")).unwrap();
        let (committed, undone) = (Cell::new(false), Cell::new(false));
        let res = switch_local_files(&home.0, &acc, None, build_oauth_credentials(&acc, None).unwrap(), false, async { committed.set(true); Ok(None) }, async { undone.set(true); Ok(()) }).await;
        assert!(res.is_err() && committed.get() && undone.get() && fs::read(&path).unwrap() == orig && fs::read(&cfg).unwrap() == b"{}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shared_auth_lock_waits_for_transient_contention_and_reports_timeout() {
        let home = TempHome::new();
        let writer = home_lock(&home.0, true).await.unwrap();
        assert_private(&home.0.join(".claude/.nocap-auth.lock"));
        let ((), reader) = tokio::join!(async { tokio::time::sleep(std::time::Duration::from_millis(80)).await; drop(writer); }, home_lock(&home.0, false));
        let (_r1, _r2) = (reader.unwrap(), home_lock(&home.0, false).await.unwrap());
        assert!(home_lock(&home.0, true).await.unwrap_err().contains("잠금 실패"));
    }

    #[tokio::test]
    async fn checked_login_propagates_keychain_failure_with_a_readable_file() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        fs::write(&disk, login_payload("file", "file-refresh", 1).to_string()).unwrap();
        assert_eq!(local_login_in(&home.0, ready(Err("test timeout".into()))).await.unwrap_err(), "test timeout");
    }

    #[tokio::test]
    async fn freshest_credentials_win_for_discovery_and_pull_including_macos_ties() {
        let home = active_oauth_home();
        let disk = home.0.join(".claude/.credentials.json");
        fs::create_dir(disk.parent().unwrap()).unwrap();
        let file = login_payload("file", "file-refresh", 20);
        fs::write(&disk, file.to_string()).unwrap();
        for (exp, mac_win) in [(19, "file"), (20, "keychain"), (21, "keychain")] {
            let kc = login_payload("keychain", "keychain-refresh", exp);
            assert_eq!(freshest_login(Some(&file), Some(&kc), true, &ActiveLocalIdentity::default(), None).unwrap().0.access_token.as_deref(), Some(mac_win));
            let win = if exp == 20 && !cfg!(target_os = "macos") { "file" } else { mac_win };
            let bytes = kc.to_string().into_bytes();
            assert_eq!(local_login_in(&home.0, ready(Ok(Some(bytes.clone())))).await.unwrap().unwrap().0.access_token.as_deref(), Some(win));
            let mut acc = fixture_account();
            acc.credentials.as_mut().unwrap().expires_at = Some(1);
            assert_eq!(pull_matching_local_credentials(&home.0, &mut acc, false, ready(Ok(Some(bytes)))).await.as_deref(), Some(win));
        }
    }

    #[tokio::test]
    async fn activation_returns_the_outgoing_pair_observed_at_overwrite() {
        let target = fixture_account();
        for file_newer in [false, true] {
            let home = active_oauth_home();
            let disk = home.0.join(".claude/.credentials.json");
            fs::create_dir(disk.parent().unwrap()).unwrap();
            fs::write(&disk, login_payload("old", "old-refresh", 1).to_string()).unwrap();
            fs::write(&disk, login_payload("file", "file-refresh", if file_newer { 30 } else { 10 }).to_string()).unwrap();
            let out = switch_local_files(&home.0, &target, None, build_oauth_credentials(&target, None).unwrap(), false, ready(Ok(Some(login_payload("keychain", "keychain-refresh", 20)))), ready(Ok(()))).await.unwrap().unwrap();
            assert_eq!((out.access_token.as_deref(), out.refresh_token.as_deref(), out.expires_at, read_json(&disk)["claudeAiOauth"]["accessToken"].as_str()), (Some(if file_newer { "file" } else { "keychain" }), Some(if file_newer { "file-refresh" } else { "keychain-refresh" }), Some(if file_newer { 30 } else { 20 }), Some("fixture-access")));
        }
    }

    #[test]
    fn parses_claude_cedar_ember_grants() {
        let (future, past) = ((Utc::now() + Duration::days(10)).to_rfc3339(), (Utc::now() - Duration::days(1)).to_rfc3339());
        let r = parse_cedar_ember_resets(&json!({"cedar_ember":{"eligible":true,"grants":[{"id":"grant_a","label":"Bonus Reset","resets_total":2,"resets_left":2,"ends_at":future,"clears":["five_hour","seven_day"],"paused":false},{"id":"grant_paused","label":"Paused","resets_left":1,"ends_at":future,"paused":true},{"id":"grant_expired","label":"Expired","resets_left":1,"ends_at":past,"paused":false}]}}));
        assert!(r.len() == 2 && r[0].source == "claude_api" && r[0].label.contains("Bonus Reset") && r[0].label.contains("#1") && r[1].label.contains("#2"));
    }

    #[test]
    fn web_subscription_prefers_structured_dates_and_converts_instants_to_local_time() {
        let inst = DateTime::from_timestamp(1797552000, 0).unwrap();
        let local = inst.with_timezone(&Local).date_naive().to_string();
        for (sec, key, val) in [(None, "current_period_end", json!(inst.to_rfc3339())), (Some("subscription"), "next_billing_date", json!(1797552000)), (Some("billing"), "billing_period_end", json!(1797552000.75)), (Some("active_subscription"), "subscription_renews_at", json!(inst.to_rfc3339())), (Some("stripe_subscription"), "renews_at", json!(1797552000))] {
            let fields = json!({key: val, "plan_name": "Synthetic tier", "status": "trialing"});
            let p = sec.map_or_else(|| fields.clone(), |n| json!({n: fields}));
            assert_eq!(parse_claude_web_billing(None, None, None, None, Some(&p), Some("Your subscription will end on Dec 28, 2026")), expected_web_bill(&local, true, Some("Synthetic tier")), "{key}");
        }
    }

    #[test]
    fn web_subscription_cancellation_wins_across_sections_and_prefers_end_date() {
        for sig in [json!({"cancel_at_period_end":true}), json!({"will_renew":false}), json!({"auto_renew":false}), json!({"status":"CANCELED"}), json!({"status":"cancelled"}), json!({"status":"expired"}), json!({"cancels_at":"2026-12-28"}), json!({"cancel_at":"2026-12-28"}), json!({"ends_at":"2026-12-28"})] {
            let p = json!({"status":"active","will_renew":true,"current_period_end":"2027-01-05","stripe_subscription":sig,"billing":{"subscription_ends_at":"2026-12-28","plan_display_name":"Claude Pro"}});
            assert_eq!(parse_claude_web_billing(None, None, None, None, Some(&p), None), expected_web_bill("2026-12-28", false, Some("Claude Pro")), "{sig}");
        }
        let p = json!({"current_period_end":"invalid","ends_at":null,"cancels_at":false,"subscription":{"current_period_end":"2027-01-05","subscription_ends_at":"2026-12-28"}});
        assert_eq!(parse_claude_web_billing(None, None, None, None, Some(&p), None), expected_web_bill("2027-01-05", true, None));
    }

    #[test]
    fn web_dom_parses_english_and_korean_billing_statements() {
        for (body, date, renew, title) in [
            ("Your Claude Ultra plan will renew on Jan 5, 2027", "2027-01-05", true, Some("Claude Ultra")), ("Your subscription will end on Dec 28, 2026", "2026-12-28", false, None),
            ("다음 결제일: 2027년 1월 5일", "2027-01-05", true, None), ("2026년 12월 28일에 구독이 종료됩니다", "2026-12-28", false, None),
            ("2026. 12. 28.에 구독이 종료됩니다", "2026-12-28", false, None), ("Max\nNext payment: January 5, 2027", "2027-01-05", true, Some("Max")),
            ("Your Pro plan renews on 15 Dec 2026.", "2026-12-15", true, Some("Pro")), ("Claude Max\nBilling date\n2027-01-05", "2027-01-05", true, Some("Claude Max")),
            ("Ultra 자동 갱신 취소 예정: 2026. 12. 28.", "2026-12-28", false, Some("Ultra")), ("Claude Pro will not renew on 2026/12/28", "2026-12-28", false, Some("Claude Pro")),
            ("Invoice 2025-11-30. Next billing: 2026.12.15", "2026-12-15", true, None), ("Paid Dec 5, 2026, renews on Jan 5, 2027", "2027-01-05", true, None),
            ("Next payment Jan 5, 2027. Plan ends on Dec 28, 2026.", "2026-12-28", false, None),
        ] {
            assert_eq!(parse_claude_web_billing(None, None, None, None, Some(&json!({})), Some(body)), expected_web_bill(date, renew, title), "{body}");
        }
        for body in ["Invoice 2027-01-05", "Profile created Jan 5, 2027. Next billing date pending.", "Next payment\nInvoice issued Jan 5, 2027", "Next billing: 2027-02-30"] {
            assert_eq!(parse_claude_web_billing(None, None, None, None, None, Some(body)), ClaudeWebBillingParseOutcome::NotFound, "{body}");
        }
    }

    #[test]
    fn yearless_web_dates_allow_yesterday_and_roll_older_dates_forward() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        for (body, date) in [("Next billing Jan 5", "2027-01-05"), ("Next billing Dec 14", "2027-12-14"), ("12월 15일 결제 예정", "2026-12-15"), ("12월 16일 자동 갱신", "2026-12-16")] {
            assert_eq!(dom_billing(body, today).unwrap().next_renewal_date, date, "{body}");
        }
        let new_year = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        for (body, date) in [("Plan ends on Dec 31", "2026-12-31"), ("12월 31일에 구독이 종료됩니다", "2026-12-31"),
            ("Next billing Jan 1", "2027-01-01"), ("Next billing Dec 30", "2027-12-30")] {
            assert_eq!(dom_billing(body, new_year).unwrap().next_renewal_date, date, "{body}");
        }
    }

    #[test]
    fn web_identity_requires_confirmation_and_either_mismatch_vetoes_both_paths() {
        use ClaudeWebBillingParseOutcome::*;
        let payload = json!({"next_billing_date": "2027-01-05"});
        for j in [None, Some(&payload)] {
            let p = |e, o| parse_claude_web_billing(Some("test@example.test"), Some("org-a"), e, o, j, Some("Next payment: Jan 5, 2027"));
            for (e, o) in [(None, None), (Some(" "), Some(""))] { assert_eq!(p(e, o), NotFound); }
            for (e, o) in [(Some(" TEST@example.test "), None), (None, Some(" ORG-A "))] { assert_eq!(p(e, o), expected_web_bill("2027-01-05", true, None)); }
            assert_eq!(p(Some("other@example.test"), Some("org-a")), EmailMismatch { expected_email: "test@example.test".into(), detected_email: "other@example.test".into() });
            for e in [Some("test@example.test"), Some("other@example.test")] {
                assert_eq!(p(e, Some("org-b")), AccountMismatch { expected_org_uuid: "org-a".into(), detected_org_uuid: "org-b".into() });
            }
            assert_eq!(parse_claude_web_billing(Some("test@example.test"), None, None, Some("org-a"), j, Some("Next payment: Jan 5, 2027")), NotFound);
        }
    }

    #[test]
    fn profile_uses_the_nested_cancel_epoch_before_the_organization_period_end() {
        let (epoch, mut acc) = (1_797_552_000, fixture_account());
        let local = DateTime::from_timestamp(epoch, 0).unwrap().with_timezone(&Local);
        apply_profile_billing(&json!({"organization":{"current_period_end":"2027-01-05","subscription_status":"active","subscription":{"cancel_at": epoch as f64 + 0.75}}}), &mut acc);
        assert_eq!(acc.billing.subscription_ends_at, Some(local.to_utc()));
        assert_eq!((acc.billing.next_renewal_date, acc.billing.renewal_day, acc.billing.renewal_source.as_deref(), acc.billing.auto_renew), (Some(local.date_naive().to_string()), Some(local.day() as u8), Some("api"), false));
    }

    #[test]
    fn profile_preserves_exact_and_manual_billing_until_an_exact_oauth_date_arrives() {
        let mut prof = json!({"organization":{"subscription_created_at":"2024-08-15T11:00:00Z","subscription_status":"active"}});
        for src in ["claude_web", "play_store", "api", "manual"] {
            let mut acc = fixture_account();
            (acc.billing.renewal_source, acc.billing.renewal_day, acc.billing.next_renewal_date, acc.billing.auto_renew) = (Some(src.into()), Some(5), Some("2027-01-05".into()), false);
            apply_profile_billing(&prof, &mut acc);
            assert_eq!((acc.billing.renewal_source.as_deref(), acc.billing.renewal_day, acc.billing.next_renewal_date.as_deref(), acc.billing.auto_renew), (Some(src), Some(5), Some("2027-01-05"), false));
            let mut exact = prof.clone();
            exact["organization"]["billing"] = json!({"next_billing_date": "2027-01-07"});
            apply_profile_billing(&exact, &mut acc);
            if src == "manual" { assert_eq!((acc.billing.renewal_source.as_deref(), acc.billing.renewal_day), (Some("manual"), Some(5))); }
            else { assert_eq!((acc.billing.renewal_source.as_deref(), acc.billing.next_renewal_date.as_deref(), acc.billing.auto_renew), (Some("api"), Some("2027-01-07"), true)); }
        }
        let mut acc = fixture_account();
        apply_profile_billing(&prof, &mut acc);
        assert_eq!(acc.billing.renewal_source.as_deref(), Some("api_anchor"));
        let mut toggled = acc.clone();
        toggled.billing.apply_edit(Some(false), None);
        let end = toggled.billing.next_renewal_date.clone().unwrap();
        toggled.billing.apply_edit(None, Some(crate::models::BillingInfo {
            country: Some("KR".into()), auto_renew: true, ..toggled.billing.clone()
        }));
        apply_profile_billing(&prof, &mut toggled);
        assert_eq!(toggled.billing.next_renewal_date, Some(end));
        apply_profile_billing(&json!({"organization":{"subscription_status":"active","next_billing_date":"2027-01-07"}}), &mut toggled);
        assert_eq!((toggled.billing.next_renewal_date.as_deref(), toggled.billing.auto_renew), (Some("2027-01-07"), false));
        prof["account"] = json!({"created_at": "2024-08-15T10:58:00Z"});
        apply_profile_billing(&prof, &mut acc);
        assert_eq!((acc.billing.renewal_source, acc.billing.renewal_day, acc.billing.next_renewal_date), (None, None, None));
    }

    #[test]
    fn applies_claude_profile_billing_anchor_and_respects_manual_override() {
        let mut acc = new_account("claude-test".into(), ProviderKind::Claude, AccountSource::OAuth, "test".into(), None, None);
        let prof = json!({"organization":{"subscription_status":"active","subscription_created_at":"2024-08-15T11:05:31.220216Z"}});
        apply_profile_billing(&prof, &mut acc);
        assert_eq!((acc.billing.renewal_day, acc.billing.auto_renew, acc.billing.renewal_source.as_deref()), (Some(15), true, Some("api_anchor")));
        (acc.billing.renewal_day, acc.billing.renewal_source) = (Some(22), Some("manual".into()));
        apply_profile_billing(&prof, &mut acc);
        assert_eq!(acc.billing.renewal_day, Some(22));
        acc.billing.renewal_source = None;
        apply_profile_billing(&json!({"organization":{"subscription_status":"active","cancel_at_period_end":true,"current_period_end":"2026-12-18T12:00:00Z"}}), &mut acc);
        assert_eq!((acc.billing.auto_renew, acc.billing.next_renewal_date.as_deref(), acc.billing.renewal_source.as_deref()), (false, Some("2026-12-18"), Some("api")));
    }

    #[test]
    fn retry_after_parser_and_429_backoff_enforce_exponential_floors() {
        let now = parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap();
        for (h, exp) in [(None, None), (Some("0"), None), (Some("-5"), None), (Some("180"), Some(180)), (Some("Wed, 09 Dec 2026 02:05:00 GMT"), Some(300)), (Some("Wed, 09 Dec 2026 01:59:00 GMT"), None)] {
            assert_eq!(parse_retry_after_secs(h, now), exp);
        }
        let now = Moment::at(now);
        let secs = |deadline: Moment| now.remaining_until(deadline).unwrap().num_seconds();
        for (prev, auto) in [(0, 120), (1, 300), (2, 600), (3, 900), (9, 900)] {
            let st = compute_429_backoff(prev, None, now);
            assert_eq!((secs(st.auto_retry_after), secs(st.manual_retry_after), st.consecutive_429s), (auto, 15, prev + 1));
        }
        for (srv, auto, manual) in [(420, 420, 420), (90, 120, 90), (2, 120, 15), (99_999, 3600, 3600)] {
            let st = compute_429_backoff(0, Some(srv), now);
            assert_eq!((secs(st.auto_retry_after), secs(st.manual_retry_after)), (auto, manual));
        }
    }

    #[test]
    fn rate_limit_tracker_separates_auto_and_manual_deadlines_and_clears_on_success() {
        let (now, id) = (Moment::at(parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap()), format!("claude-rl-test-{}", uuid::Uuid::new_v4()));
        record_429(&id, Some("0"), now);
        let left = |mode, secs| check_rate_limit(&id, mode, now.after_secs(secs)).map(|d| d.num_seconds());
        assert_eq!((left(SyncMode::Auto, 60), left(SyncMode::Reset, 60), left(SyncMode::Manual, 10)), (Some(60), Some(60), Some(5)));
        assert_eq!((left(SyncMode::Manual, 20), left(SyncMode::Auto, 119), left(SyncMode::Auto, 120)), (None, Some(1), None));
        let deadline = auto_backoff_deadline(&id, now.wall).unwrap();
        assert!((now.wall + Duration::seconds(110)..=now.wall + Duration::seconds(120)).contains(&deadline));
        clear_429(&id);
        assert!(check_rate_limit(&id, SyncMode::Auto, now).is_none());
    }

    #[test]
    fn waits_end_on_whichever_clock_gets_there_first() {
        let start = Moment::at(parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap());
        let deadline = start.after_secs(900);
        let at = |mono, wall| Moment { mono: start.after_secs(mono).mono, wall: start.wall + Duration::seconds(wall) };
        let left = |now: Moment| now.remaining_until(deadline).map(|d| d.num_seconds());
        assert_eq!((left(start), left(at(600, 600)), left(at(900, 900))), (Some(900), Some(300), None));
        assert_eq!(left(at(60, -10_800)), Some(840), "a clock stepped back three hours does not stretch the wait");
        assert_eq!(left(at(900, -10_800)), None);
        assert_eq!(left(at(5, 3600)), None, "an hour asleep counts even though Instant stood still");
    }

    #[test]
    fn a_rejected_login_backs_off_until_it_changes_or_the_user_refreshes() {
        let now = Moment::at(parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap());
        let mut acc = fixture_account();
        acc.id = format!("claude-auth-test-{}", uuid::Uuid::new_v4());
        assert!(may_try_login(&acc, SyncMode::Auto, now));
        let mut at = now;
        for mins in [15, 30, 60, 120, 240, 360, 360] {
            record_auth_rejection(&acc, at);
            for mode in [SyncMode::Auto, SyncMode::Reset] { assert!(!may_try_login(&acc, mode, at.after_secs(mins * 60 - 1)), "{mins}m {mode:?}"); }
            at = at.after_secs(mins * 60);
            assert!(may_try_login(&acc, SyncMode::Auto, at), "{mins}m");
        }

        record_auth_rejection(&acc, at);
        let rejected = acc.credentials.clone();
        acc.credentials.as_mut().unwrap().access_token = Some("new-login".into());
        assert!(may_try_login(&acc, SyncMode::Auto, at), "new credentials are tried at once");
        record_auth_rejection(&acc, at);
        assert!(may_try_login(&acc, SyncMode::Auto, at.after_secs(15 * 60)), "a different login starts at 15 minutes");
        acc.credentials = rejected;
        assert!(may_try_login(&acc, SyncMode::Auto, at));

        record_auth_rejection(&acc, at);
        assert!(may_try_login(&acc, SyncMode::Manual, at) && may_try_login(&acc, SyncMode::Auto, at), "a manual refresh clears the wait");
        record_auth_rejection(&acc, at);
        forget_account_state(&acc.id);
        assert!(may_try_login(&acc, SyncMode::Auto, at));
    }

    #[test]
    fn only_auth_failures_count_as_a_rejected_login() {
        for e in ["Claude API HTTP 401 Unauthorized", "Claude API HTTP 403 Forbidden", "Claude 토큰 갱신 거부 (HTTP 400 Bad Request)",
            &String::from(RefreshError::Rejected(reqwest::StatusCode::UNAUTHORIZED)), &refresh_token(&AccountRecord { credentials: None, ..fixture_account() }).unwrap_err()] {
            assert!(is_auth_rejection(e), "{e}");
        }
        for e in ["Claude API HTTP 429 Too Many Requests", "Claude API HTTP 400 Bad Request", "Claude API HTTP 503 Service Unavailable", "Claude 응답 파싱 실패: eof"] {
            assert!(!is_auth_rejection(e), "{e}");
        }
    }

    #[test]
    fn redeem_request_id_is_stable_for_retries_and_specific_to_the_grant() {
        let now = parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap();
        let id = redeem_request_id("acc", "grant", now);
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        assert_eq!(id, redeem_request_id("acc", "grant", now + Duration::seconds(599)));
        for other in [redeem_request_id("acc", "grant", now + Duration::seconds(600)), redeem_request_id("acc", "grant-2", now), redeem_request_id("acc-2", "grant", now)] {
            assert_ne!(id, other);
        }
    }

    #[test]
    fn profile_enrichment_refreshes_on_cache_expiry_and_rejects_anonymous_aliasing() {
        let (now, mut acc) = (parse_rfc3339_utc("2026-12-09T02:00:00Z").unwrap(), fixture_account());
        (acc.id, acc.last_synced_at) = (format!("claude-prof-test-{}", uuid::Uuid::new_v4()), Some(now - Duration::minutes(10)));
        assert!(should_fetch_profile_during_sync(&acc, false, false) && !should_fetch_profile_during_sync(&acc, true, false));
        acc.credentials.as_mut().unwrap().external_account_id = None;
        assert!(should_fetch_profile_during_sync(&acc, true, false) && !should_fetch_profile_during_sync(&acc, true, true));
        assert_eq!((profile_ttl_for_sync_mode(SyncMode::Manual), profile_ttl_for_sync_mode(SyncMode::Auto), profile_ttl_for_sync_mode(SyncMode::Reset)), (600, 6 * 3600, 6 * 3600));

        let mut owner = fixture_account();
        let entry = ProfileCacheEntry { fetched_at: now - Duration::minutes(30), org_uuid: Some("org-a".into()), email_lower: Some("a@example.test".into()), profile: json!({"account":{"email":"a@example.test"},"organization":{"uuid":"org-a"}}) };
        assert!(entry.matches(&owner) && entry.is_fresh_within(PROFILE_CACHE_TTL_SECS, now) && !entry.is_fresh_within(MANUAL_PROFILE_CACHE_TTL_SECS, now) && !entry.is_fresh_within(PROFILE_CACHE_TTL_SECS, now + Duration::hours(6)));
        owner.email = Some("other@example.test".into());
        assert!(!entry.matches(&owner));
        (owner.email, owner.credentials.as_mut().unwrap().external_account_id) = (Some("a@example.test".into()), Some("org-b".into()));
        assert!(!entry.matches(&owner));
        let mut anon = fixture_account();
        (anon.email, anon.credentials.as_mut().unwrap().external_account_id) = (None, None);
        assert!(!entry.matches(&anon));

        let mut tracked = fixture_account();
        tracked.id = format!("claude-forget-test-{}", uuid::Uuid::new_v4());
        store_cached_profile(&tracked, &entry.profile, now);
        let at = Moment::at(now);
        record_profile_backoff(&tracked.id, 600, at);
        record_429(&tracked.id, None, at);
        assert!(cached_profile_within(&tracked, PROFILE_CACHE_TTL_SECS, now).is_some() && is_profile_backed_off(&tracked.id, at) && auto_backoff_deadline(&tracked.id, now).is_some());
        forget_account_state(&tracked.id);
        assert!(cached_profile_within(&tracked, PROFILE_CACHE_TTL_SECS, now).is_none() && !is_profile_backed_off(&tracked.id, at) && auto_backoff_deadline(&tracked.id, now).is_none());
    }
}
