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
/// Single Claude Code CLI User-Agent shared by OAuth login, token refresh, usage and profile calls.
pub(crate) const CLAUDE_USER_AGENT: &str = "claude-cli/2.1.333 (external, cli)";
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

#[optimize(speed)]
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
    pub(crate) fn get_or_load(&self, path: &Path, load: impl FnOnce(&Path) -> V) -> V { self.with(path, load, V::clone) }
    /// Projects the cached value by reference; `project` runs under the cache lock and must not re-enter this cache.
    pub(crate) fn with<R>(&self, path: &Path, load: impl FnOnce(&Path) -> V, project: impl FnOnce(&V) -> R) -> R {
        let stat = stable_file_stat(path);
        if let Some(key) = stat {
            let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, _, v)) = g.iter().find(|(p, k, _)| p == path && *k == key) { return project(v); }
        }
        let val = load(path);
        let out = project(&val);
        if let Some(key) = stat {
            let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
            g.retain(|(p, _, _)| p != path);
            if g.len() >= 16 { drop(g.try_remove(0)); }
            g.push((path.to_path_buf(), key, val));
        }
        out
    }
    pub(crate) fn invalidate(&self, path: &Path) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _, _)| p != path);
    }
}

#[optimize(speed)]
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes { let _ = write!(out, "{b:02x}"); }
    out
}

#[optimize(speed)]
pub(crate) fn decode_security_hex(bytes: &[u8]) -> Vec<u8> {
    let raw = bytes.trim_ascii();
    let hv = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    if !raw.is_empty() && raw.len().is_multiple_of(2) && raw.iter().all(|b| hv(*b).is_some()) {
        let dec: Vec<u8> = raw.as_chunks::<2>().0.iter().filter_map(|&[hi, lo]| Some((hv(hi)? << 4) | hv(lo)?)).collect();
        let t = dec.trim_ascii();
        if t.starts_with(b"{") || t.starts_with(KEYRING_PREFIX.as_bytes()) { return dec; }
    }
    bytes.to_vec()
}

#[optimize(speed)]
pub(crate) fn decode_keyring_json(bytes: &[u8]) -> Option<Value> {
    let norm = decode_security_hex(bytes);
    let raw = norm.trim_ascii();
    if let Some(b64) = raw.strip_prefix(KEYRING_PREFIX.as_bytes()) {
        serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(b64.trim_ascii()).ok()?).ok()
    } else {
        serde_json::from_slice(raw).ok()
    }
}

/// Rejects Keychain account names that are empty or contain control characters.
pub(crate) fn valid_keychain_account(acct: &str) -> Result<&str, String> {
    if acct.is_empty() || acct.chars().any(char::is_control) { Err("Keychain 계정 이름 형식 오류".into()) } else { Ok(acct) }
}

#[cfg(target_os = "macos")]
pub(crate) use keychain::{keychain_delete_generic, keychain_find_generic, keychain_read_generic, keychain_write_generic};

/// macOS Keychain access: uses Apple's `/usr/bin/security` by default so existing Keychain ACL
/// "Always Allow" grants persist across `nocap` rebuilds/updates without re-prompting, and
/// falls back to native `Security.framework` FFI only when a write exceeds `security -i`'s 4096B cap.
#[cfg(target_os = "macos")]
mod keychain {
    use std::{ffi::c_void, process::Stdio, ptr, time::Duration};
    use tokio::{io::AsyncWriteExt, process::Command};

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type OSStatus = i32;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const UTF8: u32 = 0x0800_0100;
    const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(20);
    const SECURITY_INTERACTIVE_LIMIT: usize = 4096;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFRelease(cf: CFTypeRef);
        #[cfg(test)]
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        #[cfg(test)]
        safe fn CFDataGetTypeID() -> usize;
        #[cfg(test)]
        safe fn CFStringGetTypeID() -> usize;
        fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: CFIndex) -> CFTypeRef;
        #[cfg(test)]
        fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
        #[cfg(test)]
        fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
        fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, enc: u32, external: u8) -> CFTypeRef;
        #[cfg(test)]
        fn CFStringGetLength(s: CFTypeRef) -> CFIndex;
        #[cfg(test)]
        fn CFStringGetMaximumSizeForEncoding(len: CFIndex, enc: u32) -> CFIndex;
        #[cfg(test)]
        fn CFStringGetCString(s: CFTypeRef, buf: *mut u8, size: CFIndex, enc: u32) -> u8;
        fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: CFIndex, kcb: *const c_void, vcb: *const c_void) -> CFTypeRef;
        #[cfg(test)]
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecValueData: CFTypeRef;
        fn SecItemUpdate(query: CFTypeRef, attrs: CFTypeRef) -> OSStatus;
        fn SecItemAdd(attrs: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
    }

    /// Owned (+1) CoreFoundation reference, released exactly once on drop.
    struct Cf(CFTypeRef);
    impl Drop for Cf {
        fn drop(&mut self) { if !self.0.is_null() { unsafe { CFRelease(self.0) } } }
    }
    impl Cf {
        fn owned(r: CFTypeRef) -> Result<Self, String> { if r.is_null() { Err("CoreFoundation 할당 실패".into()) } else { Ok(Self(r)) } }
        fn data(bytes: &[u8]) -> Result<Self, String> {
            Self::owned(unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) })
        }
        fn string(s: &str) -> Result<Self, String> {
            Self::owned(unsafe { CFStringCreateWithBytes(ptr::null(), s.as_ptr(), s.len() as CFIndex, UTF8, 0) })
        }
        fn dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Result<Self, String> {
            let (keys, vals): (Vec<_>, Vec<_>) = pairs.iter().copied().unzip();
            Self::owned(unsafe {
                CFDictionaryCreate(ptr::null(), keys.as_ptr(), vals.as_ptr(), pairs.len() as CFIndex,
                    &raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks)
            })
        }
        #[cfg(test)]
        fn get(&self, key: CFTypeRef) -> CFTypeRef { unsafe { CFDictionaryGetValue(self.0, key) } }
    }

    #[cfg(test)]
    fn check_type_id(r: CFTypeRef, id: impl FnOnce() -> usize) -> bool { !r.is_null() && unsafe { CFGetTypeID(r) } == id() }

    #[cfg(test)]
    fn has_type(r: CFTypeRef, id: extern "C" fn() -> usize) -> bool { check_type_id(r, id) }

    #[cfg(test)]
    fn data_bytes(r: CFTypeRef) -> Option<Vec<u8>> {
        if !has_type(r, CFDataGetTypeID) { return None; }
        let len = usize::try_from(unsafe { CFDataGetLength(r) }).ok()?;
        if len == 0 { return Some(Vec::new()); }
        let p = unsafe { CFDataGetBytePtr(r) };
        if p.is_null() { return None; }
        Some(unsafe { std::slice::from_raw_parts(p, len) }.to_vec())
    }

    #[cfg(test)]
    fn string_value(r: CFTypeRef) -> Option<String> {
        if !has_type(r, CFStringGetTypeID) { return data_bytes(r).and_then(|b| String::from_utf8(b).ok()); }
        let cap = unsafe { CFStringGetMaximumSizeForEncoding(CFStringGetLength(r), UTF8) }.checked_add(1)?;
        let mut buf = vec![0u8; usize::try_from(cap).ok()?];
        if unsafe { CFStringGetCString(r, buf.as_mut_ptr(), cap, UTF8) } == 0 { return None; }
        let (head, _) = buf.split_once(|&b| b == 0)?;
        let cstr = std::ffi::CStr::from_bytes_with_nul(&buf[..=head.len()]).ok()?;
        Some(cstr.display().to_string())
    }

    fn query(svc: &Cf, acct: Option<&Cf>, extra: &[(CFTypeRef, CFTypeRef)]) -> Result<Cf, String> {
        let mut pairs = unsafe { vec![(kSecClass, kSecClassGenericPassword), (kSecAttrService, svc.0)] };
        if let Some(a) = acct { pairs.push((unsafe { kSecAttrAccount }, a.0)); }
        pairs.extend_from_slice(extra);
        Cf::dict(&pairs)
    }

    fn status(st: OSStatus) -> Result<(), String> { if st == 0 { Ok(()) } else { Err(format!("OSStatus {st}")) } }

    #[optimize(size)]
    fn write_ffi(service: &str, account: &str, data: &[u8]) -> Result<(), String> {
        let (svc, acct, val) = (Cf::string(service)?, Cf::string(super::valid_keychain_account(account)?)?, Cf::data(data)?);
        let value_key = unsafe { kSecValueData };
        let (q, attrs) = (query(&svc, Some(&acct), &[])?, Cf::dict(&[(value_key, val.0)])?);
        match unsafe { SecItemUpdate(q.0, attrs.0) } {
            ERR_SEC_ITEM_NOT_FOUND => match unsafe { SecItemAdd(query(&svc, Some(&acct), &[(value_key, val.0)])?.0, ptr::null_mut()) } {
                ERR_SEC_DUPLICATE_ITEM => status(unsafe { SecItemUpdate(q.0, attrs.0) }),
                st => status(st),
            },
            st => status(st),
        }
    }

    #[optimize(size)]
    fn parse_security_account(metadata: &[u8]) -> Option<String> {
        let value = std::str::from_utf8(metadata).ok()?
            .lines().find_map(|l| l.trim().strip_prefix("\"acct\"<blob>="))?.trim();
        if let Some(raw) = value.strip_prefix("0x") {
            let hex = raw.split_whitespace().next()?.as_bytes();
            if !hex.len().is_multiple_of(2) { return None; }
            let bytes = hex.as_chunks::<2>().0.iter()
                .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
                .collect::<Option<Vec<_>>>()?;
            return String::from_utf8(bytes).ok();
        }
        Some(value.strip_prefix('"')?.strip_suffix('"')?.to_owned())
    }

    /// Formats a `security -i` stdin command line when `< 4096` bytes; returns `Ok(None)` when too
    /// large so callers fall back to native `Security.framework` FFI without truncation.
    fn security_write_line(service: &str, account: &str, data: &[u8]) -> Result<Option<String>, String> {
        let svc = super::valid_keychain_account(service)?;
        let acct = super::valid_keychain_account(account)?;
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let hex = super::encode_hex(data);
        let line = format!("add-generic-password -U -a \"{}\" -s \"{}\" -X {hex}\n", esc(acct), esc(svc));
        Ok((line.len() < SECURITY_INTERACTIVE_LIMIT).then_some(line))
    }

    async fn run_security(what: &str, op: &str, args: &[&str]) -> Result<std::process::Output, String> {
        let mut cmd = Command::new("/usr/bin/security");
        cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
        tokio::time::timeout(KEYCHAIN_TIMEOUT, cmd.output()).await
            .map_err(|_| format!("{what} Keychain {op} 실패 (시간 초과)"))?
            .map_err(|e| format!("{what} Keychain {op} 실패 ({e})"))
    }

    pub(crate) struct KeychainEntry { pub account: Option<String>, pub data: Vec<u8> }
    impl std::fmt::Debug for KeychainEntry {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("KeychainEntry")
                .field("account", &self.account)
                .field_with("data", |f| write!(f, "<redacted {}B>", self.data.len()))
                .finish()
        }
    }

    pub(crate) async fn keychain_read_generic(what: &str, service: &str, account: Option<&str>) -> Result<Option<Vec<u8>>, String> {
        let mut args = vec!["find-generic-password", "-s", service];
        if let Some(a) = account { args.extend(["-a", a]); }
        args.push("-w");
        let out = run_security(what, "읽기", &args).await?;
        if out.status.success() { Ok(Some(out.stdout)) }
        else if out.status.code() == Some(44) { Ok(None) }
        else { Err(format!("{what} Keychain 읽기 실패 ({})", out.status)) }
    }

    #[optimize(size)]
    pub(crate) async fn keychain_find_generic(what: &str, service: &str, account: Option<&str>) -> Result<Option<KeychainEntry>, String> {
        let mut meta_args = vec!["find-generic-password", "-s", service];
        if let Some(a) = account { meta_args.extend(["-a", a]); }
        let meta = run_security(what, "읽기", &meta_args).await?;
        if meta.status.code() == Some(44) { return Ok(None); }
        if !meta.status.success() { return Err(format!("{what} Keychain 읽기 실패 ({})", meta.status)); }
        let resolved = parse_security_account(&meta.stdout).or_else(|| account.map(str::to_owned));
        let data = keychain_read_generic(what, service, resolved.as_deref()).await?
            .ok_or_else(|| format!("{what} Keychain 읽기 실패 (항목 데이터 없음)"))?;
        Ok(Some(KeychainEntry { account: resolved, data }))
    }

    #[optimize(size)]
    pub(crate) async fn keychain_write_generic(what: &str, service: &str, account: &str, data: &[u8]) -> Result<(), String> {
        if let Some(line) = security_write_line(service, account, data)? {
            let mut child = Command::new("/usr/bin/security")
                .arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true)
                .spawn().map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))?;
            let out = tokio::time::timeout(KEYCHAIN_TIMEOUT, async move {
                let mut stdin = child.stdin.take().ok_or_else(|| format!("{what} Keychain 쓰기 실패 (stdin 오류)"))?;
                stdin.write_all(line.as_bytes()).await.map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))?;
                drop(stdin);
                child.wait_with_output().await.map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))
            }).await.map_err(|_| format!("{what} Keychain 쓰기 실패 (시간 초과)"))??;
            // Interactive `security -i` can emit an error on stderr while still exiting 0; never echo stderr.
            if !out.status.success() || !out.stderr.trim_ascii().is_empty() {
                return Err(format!("{what} Keychain 쓰기 실패 ({})", out.status));
            }
            return Ok(());
        }
        let (svc, acct, payload) = (service.to_owned(), account.to_owned(), data.to_vec());
        // A blocking Keychain write cannot be cancelled. Keep the writer lock until it returns.
        tokio::task::spawn_blocking(move || write_ffi(&svc, &acct, &payload)).await
            .map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))?
            .map_err(|e| format!("{what} Keychain 쓰기 실패 ({e})"))
    }

    pub(crate) async fn keychain_delete_generic(what: &str, service: &str, account: &str) -> Result<(), String> {
        let out = run_security(what, "복구", &["delete-generic-password", "-s", service, "-a", account]).await?;
        if out.status.success() || out.status.code() == Some(44) { Ok(()) }
        else { Err(format!("{what} Keychain 복구 실패 ({})", out.status)) }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn cf_data_round_trips_arbitrary_sizes_without_truncation() {
            for len in [0usize, 1, 4095, 4096, 8 * 1024, 32 * 1024 + 7, 256 * 1024] {
                let bytes: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
                assert_eq!(data_bytes(Cf::data(&bytes).unwrap().0).as_deref(), Some(bytes.as_slice()), "{len}");
            }
        }

        #[test]
        fn cf_string_round_trips_unicode_and_rejects_wrong_types() {
            for s in ["", "lee", "계정 \"A\"\\dev", "Claude Code-credentials"] {
                assert_eq!(string_value(Cf::string(s).unwrap().0).as_deref(), Some(s));
            }
            let s = Cf::string("not data").unwrap();
            assert!(data_bytes(s.0).is_none() && data_bytes(ptr::null()).is_none() && string_value(ptr::null()).is_none());
            assert_eq!(string_value(Cf::data(b"acct").unwrap().0).as_deref(), Some("acct"));
        }

        #[test]
        fn generic_password_query_has_exact_keys_and_optional_account() {
            let (svc, acct, val) = (Cf::string("gemini").unwrap(), Cf::string("antigravity").unwrap(), Cf::data(&[7; 9000]).unwrap());
            let q = query(&svc, Some(&acct), &[(unsafe { kSecValueData }, val.0)]).unwrap();
            assert_eq!(q.get(unsafe { kSecClass }), unsafe { kSecClassGenericPassword });
            assert_eq!(string_value(q.get(unsafe { kSecAttrService })).as_deref(), Some("gemini"));
            assert_eq!(string_value(q.get(unsafe { kSecAttrAccount })).as_deref(), Some("antigravity"));
            assert_eq!(data_bytes(q.get(unsafe { kSecValueData })).map(|d| d.len()), Some(9000));
            drop((svc, acct, val));
            assert_eq!(string_value(q.get(unsafe { kSecAttrService })).as_deref(), Some("gemini"), "dictionary retains its values");
            let svc = Cf::string("Claude Code-credentials").unwrap();
            let q = query(&svc, None, &[]).unwrap();
            assert!(q.get(unsafe { kSecAttrAccount }).is_null());
            assert!(super::super::valid_keychain_account("").is_err() && super::super::valid_keychain_account("a\nb").is_err());
        }

        #[test]
        fn security_account_parser_and_interactive_line_budget_work() {
            assert_eq!(parse_security_account(b"    \"acct\"<blob>=\"lee\"\n").as_deref(), Some("lee"));
            assert_eq!(parse_security_account(b"    \"acct\"<blob>=0x6C65652032  \"lee 2\"\n").as_deref(), Some("lee 2"));
            let small = security_write_line("Claude Code-credentials", r#"name "A"\dev"#, b"{}").unwrap().unwrap();
            assert_eq!(small, "add-generic-password -U -a \"name \\\"A\\\"\\\\dev\" -s \"Claude Code-credentials\" -X 7b7d\n");
            assert!(security_write_line("Claude Code-credentials", "lee", &[b'x'; 2500]).unwrap().is_none(), ">=4096B must fall back to FFI");
            assert!(security_write_line("Claude Code-credentials", "", b"{}").is_err());
            assert!(security_write_line("Claude Code-credentials", "bad\nline", b"{}").is_err());
        }
    }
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
        if m.len() >= 64 { drop(m.try_remove(0)); }
        m.push((key, Instant::now(), val));
    }
}

type SaveLogin = Box<dyn Fn(String, Option<AccountCredentials>, AccountCredentials) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
static SAVE_LOGIN: std::sync::OnceLock<SaveLogin> = std::sync::OnceLock::new();

/// The server saves renewed logins with this.
pub fn on_renewed_login(save: SaveLogin) { let _ = SAVE_LOGIN.set(save); }

/// Renewing spends the old refresh token. Save the new pair before the request it was renewed for,
/// which can hang until the app quits.
async fn save_renewed_login(account: &AccountRecord, before: Option<AccountCredentials>) {
    if let (Some(save), Some(renewed)) = (SAVE_LOGIN.get(), &account.credentials) && before.as_ref() != Some(renewed) {
        save(account.id.clone(), before, renewed.clone()).await;
    }
}

static THROTTLED: TtlCache<String, DateTime<Utc>> = TtlCache::new(Duration::from_secs(86400));

fn clear_throttle(id: &str) {
    THROTTLED.map.lock().unwrap_or_else(|e| e.into_inner()).retain(|(key, _, _)| key != id);
}

fn throttle(key: &str, resp: &reqwest::Response) {
    let now = Utc::now();
    let secs = parse_retry_after_secs(retry_after_header(resp).as_deref(), now).unwrap_or(120).min(86400);
    THROTTLED.put(key.to_owned(), now + chrono::Duration::seconds(secs));
}

pub fn auto_backoff(provider: ProviderKind, id: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if provider == ProviderKind::Claude { return claude::auto_backoff_deadline(id, now); }
    THROTTLED.get(&id.to_owned()).filter(|t| *t > now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode { Auto, Reset, Manual }

pub async fn sync_account(client: &Client, account: &mut AccountRecord) {
    let _ = sync_account_with_mode(client, account, SyncMode::Manual).await;
}

pub async fn sync_account_with_mode(client: &Client, account: &mut AccountRecord, mode: SyncMode) -> bool {
    sync_usage(client, account, mode, true).await
}

pub(crate) fn remember_usage_error(account: &mut AccountRecord, error: String) {
    if !account.last_error.as_deref().is_some_and(crate::models::is_auth_error) { account.last_error = Some(error); }
}

pub async fn sync_usage(client: &Client, account: &mut AccountRecord, mode: SyncMode, allow_rotation: bool) -> bool {
    if account.source == AccountSource::Manual && account.credentials.is_none() { return false; }
    let started = Utc::now();
    if mode != SyncMode::Manual && auto_backoff(account.provider, &account.id, started).is_some() { return false; }
    let res = match account.provider {
        ProviderKind::Codex => codex::sync_usage(client, account, mode, allow_rotation).await.map(|()| true),
        ProviderKind::Claude => claude::sync_usage(client, account, mode, allow_rotation).await,
        ProviderKind::Antigravity => antigravity::sync(client, account, allow_rotation).await.map(|()| true),
    };
    match res {
        Ok(true) => { account.last_synced_at = Some(started); account.last_error = None; true }
        Ok(false) => false,
        Err(err) if mode != SyncMode::Manual && !allow_rotation && crate::models::is_auth_error(&err)
            && account.credentials.as_ref().is_some_and(|c| c.refresh_token.is_some()) => false,
        Err(err) => {
            remember_usage_error(account, err);
            true
        }
    }
}

#[optimize(size)]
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

fn remaining_for_start(account: &AccountRecord, w: &QuotaWindow, now: DateTime<Utc>) -> Option<f64> {
    if account.last_error.as_deref().is_some_and(crate::models::is_auth_error) {
        w.raw_remaining_pct()
    } else {
        w.effective_remaining_pct_at(now)
    }
}

pub fn is_5h_window_idle(account: &AccountRecord, w: &QuotaWindow, now: DateTime<Utc>) -> bool {
    is_5h_session_window(w) && w.resets_at.is_none_or(|r| r <= now)
        && remaining_for_start(account, w, now).is_some_and(|r| r >= 99.0)
}

fn has_tag(w: &QuotaWindow, needles: &[&str]) -> bool {
    let ci = |h: &str, n: &str| h.as_bytes().windows(n.len()).any(|s| s.eq_ignore_ascii_case(n.as_bytes()));
    needles.iter().any(|n| ci(&w.id, n) || ci(&w.label, n))
}

pub fn find_idle_5h_windows(account: &AccountRecord, now: DateTime<Utc>) -> Vec<(String, String)> {
    if !account.enabled || account.is_weekly_only() { return Vec::new(); }
    let empty = |w: &QuotaWindow| remaining_for_start(account, w, now).is_some_and(|r| r <= 1.0);
    if account.provider != ProviderKind::Antigravity
        && account.windows.iter().any(|w| crate::models::is_aggregate_weekly_window(w) && empty(w))
    {
        return Vec::new();
    }
    account.windows.iter()
        .filter(|w| !(account.credentials.is_some() && w.id == "manual-session") && is_5h_window_idle(account, w, now))
        .filter(|w| {
            if account.provider == ProviderKind::Antigravity {
                let tags: &[&str] = if has_tag(w, &["3p", "claude"]) { &["3p", "claude"] } else { &["gemini"] };
                !account.windows.iter().find(|o| o.window_seconds.is_some_and(|s| s >= 86_400) && has_tag(o, tags))
                    .is_some_and(empty)
            } else { true }
        })
        .map(|w| (w.id.clone(), w.label.clone()))
        .collect()
}

pub async fn start_5h_window(client: &Client, account: &mut AccountRecord, window_id: Option<&str>) -> Result<String, String> {
    if account.is_weekly_only() { return Err(WEEKLY_ONLY_START_ERROR.into()); }
    let started = match account.provider {
        ProviderKind::Claude => claude::start_5h_window(client, account).await,
        ProviderKind::Antigravity => antigravity::start_5h_window(client, account, window_id).await,
        ProviderKind::Codex => codex::start_5h_window(client, account).await,
    };
    // The account answers again, so the reading that confirms the start must not wait.
    if started.is_ok() { clear_throttle(&account.id); }
    started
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
    fn elapsed_sessions_and_weekly_limits_refill_only_with_valid_logins() {
        let now = Utc::now();
        for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
            let mut acc = sample(provider, vec![
                win("session", "Gemini Session (5h)", 18_000, 0.0, Some(now)),
                win("weekly", "Gemini Weekly", 604_800, 0.0, Some(now + Duration::seconds(1))),
            ]);
            assert!(find_idle_5h_windows(&acc, now).is_empty());
            acc.windows[1].resets_at = Some(now);
            assert_eq!(find_idle_5h_windows(&acc, now).len(), 1);
            acc.last_error = Some("OAuth refresh HTTP 503".into());
            assert_eq!(find_idle_5h_windows(&acc, now).len(), 1);
            acc.last_error = Some("HTTP 401".into());
            assert!(!is_5h_window_idle(&acc, &acc.windows[0], now));
            acc.windows[0].remaining_percent = Some(100.0);
            assert!(find_idle_5h_windows(&acc, now).is_empty());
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

    #[test]
    fn ttl_cache_try_remove_evicts_oldest_and_security_hex_decodes_chunks() {
        let cache = TtlCache::new(std::time::Duration::from_secs(60));
        for i in 0..70usize {
            cache.put(i, i * 10);
        }
        for evicted in 0..6usize {
            assert_eq!(cache.get(&evicted), None);
        }
        for retained in 6..70usize {
            assert_eq!(cache.get(&retained), Some(retained * 10));
        }

        let json_payload = br#"{"ok":true}"#;
        let hex = encode_hex(json_payload);
        assert_eq!(decode_security_hex(hex.as_bytes()), json_payload);
    }
}
