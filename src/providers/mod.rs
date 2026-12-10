pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::models::{AccountCredentials, AccountRecord, AccountSource, BillingInfo, ProviderKind, QuotaWindow};
use base64::Engine;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

pub(crate) const KEYRING_PREFIX: &str = "go-keyring-base64:";
const PS_ARGS: [&str; 3] = ["-xww", "-o", "pid=,command="];
const WEEKLY_ONLY_START_ERROR: &str =
    "이 계정은 5시간 세션 한도가 없는 주간 전용 플랜이라 5h 타이머를 시동할 수 없습니다.";

/// Process-wide pooled HTTPS client (keep-alive + TLS reuse across every provider call).
pub fn http_client() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .tcp_keepalive(Duration::from_secs(60))
            .tcp_nodelay(true)
            .build()
            .expect("failed to build HTTP client")
    })
}

pub fn build_http_client() -> Client { http_client().clone() }

pub(crate) fn loopback_client() -> &'static Client {
    static LOOPBACK: OnceLock<Client> = OnceLock::new();
    LOOPBACK.get_or_init(|| {
        Client::builder()
            .no_proxy()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_secs(2))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("failed to build loopback client")
    })
}

pub fn format_network_error(service: &str, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!("{service} 서버 응답 시간이 초과되었습니다 — 인터넷 연결 또는 VPN 상태를 확인해 주세요.")
    } else if err.is_connect() || err.is_request() {
        format!("{service} 서버에 연결할 수 없습니다 — 인터넷 연결(Wi-Fi/VPN)을 확인해 주세요.")
    } else {
        format!("{service} 조회 실패: {err}")
    }
}

pub(crate) fn nonempty(v: Option<&str>) -> Option<&str> { v.map(str::trim).filter(|s| !s.is_empty()) }
pub(crate) fn str_at<'a>(obj: Option<&'a Value>, ptr: &str) -> Option<&'a str> { nonempty(obj?.pointer(ptr)?.as_str()) }
pub(crate) fn parse_rfc3339_utc(s: &str) -> Option<DateTime<Utc>> { DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc)) }

pub(crate) fn jwt_claims(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let (_, claims, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else { return None };
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub(crate) fn parse_retry_after_secs(header_val: Option<&str>, now: DateTime<Utc>) -> Option<i64> {
    let raw = nonempty(header_val)?;
    match raw.parse::<i64>() {
        Ok(secs) => Some(secs),
        Err(_) => DateTime::parse_from_rfc2822(raw).ok().map(|dt| (dt.with_timezone(&Utc) - now).num_seconds()),
    }
    .filter(|&s| s > 0)
}

pub(crate) fn retry_after_header(resp: &reqwest::Response) -> Option<String> {
    resp.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

pub(crate) fn new_account(
    id: String, provider: ProviderKind, source: AccountSource, label: String,
    email: Option<String>, credentials: Option<AccountCredentials>,
) -> AccountRecord {
    let note = match provider {
        ProviderKind::Codex => "Codex 앱 / CLI",
        ProviderKind::Claude => "Claude Code / 웹",
        ProviderKind::Antigravity => "Antigravity 앱 (Neon / Claude)",
    };
    AccountRecord {
        id, provider, source, label, email, plan: None, native_app_note: Some(note.into()),
        preferred_browser: None, task_tags: provider.default_task_tags(), billing: BillingInfo::default(),
        manual_banked_resets: vec![], api_banked_resets: vec![], windows: vec![],
        extra_credits_balance: None, profile_stats: None, last_synced_at: None, last_error: None,
        enabled: true, credentials, claimed_perks: vec![],
    }
}

pub(crate) fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} 읽기 실패: {e}", path.display())),
    }
}

pub(crate) fn atomic_write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let temp = path.with_extension(format!("nocap.{}.tmp", uuid::Uuid::new_v4()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut f = opts.open(&temp)?;
    let res = f.write_all(bytes).and_then(|_| f.sync_all()).and_then(|_| fs::rename(&temp, path));
    if res.is_err() { let _ = fs::remove_file(temp); }
    res
}

pub(crate) fn write_with_backup(path: &Path, prev: Option<&[u8]>, bytes: &[u8]) -> Result<(), String> {
    if let Some(prev) = prev {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".nocap.bak");
        atomic_write_private(Path::new(&bak), prev).map_err(|e| format!("{} 백업 실패: {e}", path.display()))?;
    }
    atomic_write_private(path, bytes).map_err(|e| format!("{} 교체 실패: {e}", path.display()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStatKey { mtime: SystemTime, len: u64, #[cfg(unix)] ino: u64 }

fn stable_file_stat(path: &Path) -> Option<FileStatKey> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    // Racy-clean guard: trust stat cache only when mtime is >=1s in the past.
    if SystemTime::now().duration_since(mtime).ok()? < Duration::from_secs(1) { return None; }
    Some(FileStatKey { mtime, len: meta.len(), #[cfg(unix)] ino: std::os::unix::fs::MetadataExt::ino(&meta) })
}

pub(crate) struct FileStatCache<V>(StdMutex<Vec<(PathBuf, FileStatKey, V)>>);

impl<V: Clone> FileStatCache<V> {
    pub(crate) const fn new() -> Self { Self(StdMutex::new(Vec::new())) }
    pub(crate) fn get_or_load(&self, path: &Path, load: impl FnOnce(&Path) -> V) -> V {
        let stat = stable_file_stat(path);
        if let Some(key) = stat
            && let Some((_, _, v)) = self.0.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(p, k, _)| p == path && *k == key)
        {
            return v.clone();
        }
        let val = load(path);
        if let Some(key) = stat {
            let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            g.retain(|(p, _, _)| p != path);
            if g.len() >= 16 { g.remove(0); }
            g.push((path.to_path_buf(), key, val.clone()));
        }
        val
    }
    pub(crate) fn invalidate(&self, path: &Path) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _, _)| p != path);
    }
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes { let _ = write!(out, "{b:02x}"); }
    out
}

pub(crate) fn decode_security_hex(bytes: &[u8]) -> Vec<u8> {
    let raw = bytes.trim_ascii();
    let hv = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if !raw.is_empty() && raw.len().is_multiple_of(2) && raw.iter().all(|b| hv(*b).is_some()) {
        let dec: Vec<u8> = raw.chunks_exact(2).filter_map(|p| Some((hv(p[0])? << 4) | hv(p[1])?)).collect();
        let t = dec.trim_ascii();
        if t.starts_with(b"{") || t.starts_with(KEYRING_PREFIX.as_bytes()) { return dec; }
    }
    bytes.to_vec()
}

pub(crate) fn decode_keyring_json(bytes: &[u8]) -> Option<Value> {
    let norm = decode_security_hex(bytes);
    let raw = norm.trim_ascii();
    if let Some(b64) = raw.strip_prefix(KEYRING_PREFIX.as_bytes()) {
        serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(b64.trim_ascii()).ok()?).ok()
    } else {
        serde_json::from_slice(raw).ok()
    }
}

pub(crate) fn keychain_status(out: std::process::Output, what: &str) -> Result<Option<Vec<u8>>, String> {
    match out.status.code() {
        Some(0) => Ok(Some(out.stdout)),
        Some(44) => Ok(None),
        _ => Err(format!("{what} Keychain 읽기 실패 ({})", out.status)),
    }
}

#[cfg(target_os = "macos")]
pub(crate) async fn keychain_find(args: &[&str], what: &str) -> Result<Option<Vec<u8>>, String> {
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.arg("find-generic-password").args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| format!("{what} Keychain 읽기 실패 (시간 초과)"))?
        .map_err(|e| format!("{what} Keychain 읽기 실패 ({e})"))?;
    keychain_status(out, what)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn keychain_write_command() -> tokio::process::Command {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new("/usr/bin/security");
    cmd.arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    cmd
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn keychain_add_hex_line(service: &str, acct: &str, raw: &[u8], too_long_err: &str) -> Result<String, String> {
    if acct.is_empty() || acct.chars().any(char::is_control) {
        return Err("Keychain 계정 이름 형식 오류".into());
    }
    let escaped = acct.replace('\\', "\\\\").replace('"', "\\\"");
    let line = format!("add-generic-password -U -a \"{escaped}\" -s \"{service}\" -X {}\n", encode_hex(raw));
    if line.len() >= 4096 { return Err(too_long_err.into()); }
    Ok(line)
}

#[cfg(target_os = "macos")]
pub(crate) async fn keychain_exec_stdin(line: String, what: &str) -> Result<std::process::Output, String> {
    use tokio::io::AsyncWriteExt;
    let mut child = keychain_write_command().spawn().map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))?;
    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut stdin = child.stdin.take().ok_or("Keychain stdin 오류")?;
        stdin.write_all(line.as_bytes()).await.map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))?;
        drop(stdin);
        child.wait_with_output().await.map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))
    })
    .await
    .map_err(|_| format!("{what} Keychain 쓰기 시간 초과"))?
}

static PS_CACHE: StdMutex<Option<(Instant, Arc<str>)>> = StdMutex::new(None);
fn ps_cached(max_age: Duration) -> Option<Arc<str>> {
    let g = PS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, t) = g.as_ref()?;
    (at.elapsed() <= max_age).then(|| t.clone())
}
fn ps_store(out: std::process::Output) -> Result<Arc<str>, String> {
    if !out.status.success() { return Err(format!("ps 실패 ({})", out.status)); }
    let text: Arc<str> = String::from_utf8_lossy(&out.stdout).into();
    *PS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), text.clone()));
    Ok(text)
}

pub(crate) async fn ps_output(max_age: Duration) -> Result<Arc<str>, String> {
    static FLIGHT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if let Some(hit) = ps_cached(max_age) { return Ok(hit); }
    let _flight = FLIGHT.lock().await;
    if let Some(hit) = ps_cached(max_age) { return Ok(hit); }
    let out = tokio::process::Command::new("/bin/ps")
        .args(PS_ARGS).stdin(std::process::Stdio::null()).env_remove("COLUMNS").kill_on_drop(true)
        .output().await.map_err(|e| format!("ps 실행 실패: {e}"))?;
    ps_store(out)
}

pub(crate) fn ps_output_sync(max_age: Duration) -> Result<Arc<str>, String> {
    if let Some(hit) = ps_cached(max_age) { return Ok(hit); }
    let out = std::process::Command::new("/bin/ps")
        .args(PS_ARGS).stdin(std::process::Stdio::null()).env_remove("COLUMNS")
        .output().map_err(|e| format!("ps 실행 실패: {e}"))?;
    ps_store(out)
}

pub(crate) fn invalidate_ps_cache() { *PS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None; }

pub(crate) struct TtlCache<K, V> { ttl: Duration, map: StdMutex<Vec<(K, Instant, V)>> }
impl<K: PartialEq, V: Clone> TtlCache<K, V> {
    pub(crate) const fn new(ttl: Duration) -> Self { Self { ttl, map: StdMutex::new(Vec::new()) } }
    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
            .iter().find(|(k, at, _)| k == key && at.elapsed() <= self.ttl).map(|(_, _, v)| v.clone())
    }
    pub(crate) fn put(&self, key: K, val: V) {
        let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let ttl = self.ttl;
        m.retain(|(k, at, _)| k != &key && at.elapsed() <= ttl);
        if m.len() >= 64 { m.remove(0); }
        m.push((key, Instant::now(), val));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode { Auto, Reset, Manual }

pub async fn sync_account(client: &Client, account: &mut AccountRecord) {
    let _ = sync_account_with_mode(client, account, SyncMode::Manual).await;
}

pub async fn sync_account_with_mode(client: &Client, account: &mut AccountRecord, mode: SyncMode) -> bool {
    if account.source == AccountSource::Manual && account.credentials.is_none() { return false; }
    let res = match account.provider {
        ProviderKind::Codex => codex::sync(client, account).await.map(|()| true),
        ProviderKind::Claude => claude::sync_with_mode(client, account, mode).await,
        ProviderKind::Antigravity => antigravity::sync(client, account).await.map(|()| true),
    };
    match res {
        Ok(true) => { account.last_synced_at = Some(Utc::now()); account.last_error = None; true }
        Ok(false) => false,
        Err(err) => { account.last_error = Some(err); true }
    }
}

pub async fn discover_local_accounts(client: &Client, include_keychain: bool) -> Vec<AccountRecord> {
    let (codex, agy, claude) = tokio::join!(
        async { let mut a = codex::discover_local()?; sync_account(client, &mut a).await; Some(a) },
        async {
            if let Some(a) = antigravity::discover_local_rpc(client).await { return Some(a); }
            if include_keychain && let Some(mut a) = antigravity::discover_keychain().await {
                sync_account(client, &mut a).await;
                return Some(a);
            }
            None
        },
        async { let mut a = claude::discover_local(include_keychain).await?; sync_account(client, &mut a).await; Some(a) },
    );
    [codex, agy, claude].into_iter().flatten().collect()
}

pub fn is_5h_session_window(w: &QuotaWindow) -> bool { crate::models::is_primary_5h_window(w) }
pub fn is_5h_window_idle(w: &QuotaWindow, now: DateTime<Utc>) -> bool {
    is_5h_session_window(w) && w.remaining_percent.is_some_and(|r| r >= 99.0) && w.resets_at.is_none_or(|r| r <= now)
}

fn has_tag(w: &QuotaWindow, needles: &[&str]) -> bool {
    let ci = |h: &str, n: &str| h.as_bytes().windows(n.len()).any(|s| s.eq_ignore_ascii_case(n.as_bytes()));
    needles.iter().any(|n| ci(&w.id, n) || ci(&w.label, n))
}

pub fn find_idle_5h_windows(account: &AccountRecord, now: DateTime<Utc>) -> Vec<(String, String)> {
    if !account.enabled || account.is_weekly_only() { return Vec::new(); }
    let agg_empty = account.provider != ProviderKind::Antigravity
        && account.windows.iter().find(|w| crate::models::is_aggregate_weekly_window(w))
            .and_then(|w| w.remaining_percent).is_some_and(|r| r <= 1.0);
    account.windows.iter()
        .filter(|w| !(account.credentials.is_some() && w.id == "manual-session") && is_5h_window_idle(w, now))
        .filter(|w| {
            if account.provider == ProviderKind::Antigravity {
                let tags: &[&str] = if has_tag(w, &["3p", "claude"]) { &["3p", "claude"] } else { &["gemini"] };
                !account.windows.iter().find(|o| o.window_seconds.is_some_and(|s| s >= 86_400) && has_tag(o, tags))
                    .and_then(|o| o.remaining_percent).is_some_and(|r| r <= 1.0)
            } else { !agg_empty }
        })
        .map(|w| (w.id.clone(), w.label.clone()))
        .collect()
}

pub async fn start_5h_window(client: &Client, account: &mut AccountRecord, window_id: Option<&str>) -> Result<String, String> {
    if account.is_weekly_only() { return Err(WEEKLY_ONLY_START_ERROR.into()); }
    match account.provider {
        ProviderKind::Claude => claude::start_5h_window(client, account).await,
        ProviderKind::Antigravity => antigravity::start_5h_window(client, account, window_id).await,
        ProviderKind::Codex => codex::start_5h_window(client, account).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Session5hMode;
    use chrono::Duration;

    fn sample(provider: ProviderKind, windows: Vec<QuotaWindow>) -> AccountRecord {
        let mut a = new_account("acc-test".into(), provider, AccountSource::OAuth, "test".into(), None, None);
        a.windows = windows;
        a
    }
    fn win(id: &str, label: &str, secs: u64, rem: f64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
        QuotaWindow { id: id.into(), label: label.into(), remaining_percent: Some(rem), used_percent: Some(100.0 - rem), window_seconds: Some(secs), resets_at, extra_note: None }
    }

    #[tokio::test]
    async fn codex_weekly_only_plans_reject_timer_start() {
        let client = Client::new();
        for plan in ["Pro", "Pro Max"] {
            let mut acc = sample(ProviderKind::Codex, vec![win("weekly", "Weekly", 604_800, 75.0, None), win("manual-session", "Session (5h)", 18_000, 100.0, None)]);
            acc.plan = Some(plan.into());
            assert_eq!(acc.session_5h_mode(), Session5hMode::WeeklyOnly);
            assert!(find_idle_5h_windows(&acc, Utc::now()).is_empty());
            assert_eq!(start_5h_window(&client, &mut acc, Some("manual-session")).await, Err(WEEKLY_ONLY_START_ERROR.into()));
        }
    }

    #[test]
    fn manual_session_is_eligible_only_on_unconnected_enabled_accounts() {
        let now = Utc::now();
        let mut acc = sample(ProviderKind::Claude, vec![win("manual-session", "Session (5h)", 18_000, 100.0, None)]);
        (acc.source, acc.plan) = (AccountSource::Manual, Some("Max 5x".into()));
        assert_eq!(find_idle_5h_windows(&acc, now).len(), 1);
        acc.enabled = false;
        assert!(find_idle_5h_windows(&acc, now).is_empty());
        acc.enabled = true;
        acc.credentials = Some(serde_json::from_value(serde_json::json!({})).unwrap());
        assert!(acc.session_5h_mode() == Session5hMode::Capped && find_idle_5h_windows(&acc, now).is_empty());
    }

    #[test]
    fn scoped_windows_cannot_block_or_mask_the_aggregate_weekly_limit() {
        let now = Utc::now();
        for scope in ["Fable", "Opus", "Sonnet", "Spark", "OAuth Apps"] {
            let mut acc = sample(ProviderKind::Claude, vec![win("scoped", &format!("{scope} Weekly"), 604_800, 0.0, None), win("five_hour", "Session (5h)", 18_000, 100.0, None)]);
            assert_eq!(find_idle_5h_windows(&acc, now).len(), 1, "{scope}");
            acc.windows[0].remaining_percent = Some(100.0);
            acc.windows.push(win("seven_day", "Weekly", 604_800, 0.0, None));
            assert!(find_idle_5h_windows(&acc, now).is_empty(), "{scope}");
        }
    }

    #[test]
    fn finds_only_idle_unstarted_5h_windows_with_remaining_weekly_quota() {
        let now = Utc::now();
        let mut agy = sample(ProviderKind::Antigravity, vec![
            win("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", 604_800, 90.0, Some(now + Duration::days(5))),
            win("agy-0-1-gemini-5h", "Gemini Session (5h)", 18_000, 100.0, Some(now + Duration::hours(4))),
            win("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", 604_800, 50.0, Some(now + Duration::days(5))),
            win("agy-1-1-3p-5h", "Claude (3P) Session (5h)", 18_000, 100.0, None),
        ]);
        let idle = find_idle_5h_windows(&agy, now);
        assert_eq!((idle.len(), idle[0].0.as_str(), agy.session_5h_mode()), (1, "agy-1-1-3p-5h", Session5hMode::Capped));
        agy.windows[1].resets_at = None;
        assert_eq!(find_idle_5h_windows(&agy, now).len(), 2);
        for (gw, cw, exp) in [(0.0, 50.0, "agy-1-1-3p-5h"), (90.0, 0.0, "agy-0-1-gemini-5h")] {
            (agy.windows[0].remaining_percent, agy.windows[2].remaining_percent) = (Some(gw), Some(cw));
            let idle = find_idle_5h_windows(&agy, now);
            assert_eq!((idle.len(), idle[0].0.as_str()), (1, exp));
        }
        let claude_empty = sample(ProviderKind::Claude, vec![
            win("five_hour", "Session (5h)", 18_000, 100.0, None),
            win("seven_day", "Weekly (7d)", 604_800, 0.0, Some(now + Duration::days(2))),
        ]);
        assert!(find_idle_5h_windows(&claude_empty, now).is_empty());
    }
}
