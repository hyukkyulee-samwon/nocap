use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chat_protocol::{RemoteDeviceInfo, RemotePairingInvite};
use chrono::{DateTime, TimeDelta, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt, fs, io, net::IpAddr, path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock, TryLockError, atomic::{AtomicI64, AtomicU64, Ordering}},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;

fn random_id<const N: usize>() -> String {
    let mut b = [0; N];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}
#[inline]
#[optimize(speed)]
fn digest(v: &str) -> [u8; 32] { Sha256::digest(v.as_bytes()).into() }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedDevice { pub device_id: String, pub allow_write: bool, pub allow_approvals: bool }

#[derive(Serialize)]
pub struct PairedCredentials { pub device_id: String, pub bearer_token: String, pub allow_write: bool, pub allow_approvals: bool }
impl fmt::Debug for PairedCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedCredentials")
            .field("device_id", &self.device_id)
            .field_with("bearer_token", |f| write!(f, "<redacted {}B>", self.bearer_token.len()))
            .field("allow_write", &self.allow_write)
            .field("allow_approvals", &self.allow_approvals)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError { Unauthorized, InvalidDeviceName, StorageUnavailable, UnknownDevice }
impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "unauthorized",
            Self::InvalidDeviceName => "invalid device name",
            Self::StorageUnavailable => "device storage unavailable",
            Self::UnknownDevice => "unknown device",
        })
    }
}
impl std::error::Error for AuthError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    info: RemoteDeviceInfo,
    digest: [u8; 32],
    #[serde(skip)] invite_id: Option<String>,
    #[serde(skip)] last_seen_ms: AtomicI64,
}
impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("info", &self.info)
            .field_with("digest", |f| write!(f, "<redacted {}B>", self.digest.len()))
            .field("last_seen_ms", &self.last_seen_ms)
            .finish()
    }
}
impl Grant {
    fn snapshot_info(&self, connected: bool) -> RemoteDeviceInfo {
        let mut info = self.info.clone();
        info.connected = connected;
        let ms = self.last_seen_ms.load(Ordering::Relaxed);
        if ms != 0 && let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) { info.last_seen_at = Some(dt.to_rfc3339()); }
        info
    }
    fn as_authenticated(&self) -> AuthenticatedDevice {
        AuthenticatedDevice { device_id: self.info.device_id.clone(), allow_write: self.info.allow_write, allow_approvals: self.info.allow_approvals }
    }
}

#[derive(Serialize)] struct DiskGrant<'a> { info: RemoteDeviceInfo, digest: &'a [u8; 32] }
impl fmt::Debug for DiskGrant<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiskGrant")
            .field("info", &self.info)
            .field_with("digest", |f| write!(f, "<redacted {}B>", self.digest.len()))
            .finish()
    }
}
struct Invite { id: String, redeemed_device: Option<String>, created: Instant, ttl: Duration, allow_write: bool, allow_approvals: bool }

#[derive(Default)]
struct Records {
    invites: HashMap<[u8; 32], Invite>,
    devices: HashMap<String, Grant>,
    live_ws: HashMap<String, usize>,
    unflushed_revocations: HashSet<String>,
}
impl fmt::Debug for Records {
    /// Sizes only: the invite keys are hashes of live pairing codes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "devices={}, invites={}, live_ws={}", self.devices.len(), self.invites.len(), self.live_ws.len())
    }
}

const LAST_SEEN_FLUSH_SECS: u64 = 60;
const MAX_INVITES: usize = 8;

/// Locks recover from poisoning instead of unwrapping. One panicking handler must not lock every device out, and a
/// second panic in [`WsConnectionGuard::drop`] would abort the process. That is sound because `persist_lock` guards no
/// data and nothing that can panic runs between changing `records` and saving or rolling the change back.
struct Inner {
    persist_lock: Mutex<()>,
    records: RwLock<Records>,
    path: Option<PathBuf>,
    revocations: broadcast::Sender<String>,
    epoch: Instant,
    seen_flushed: AtomicU64,
}

#[derive(Clone)]
pub struct RemoteAuthStore(Arc<Inner>);
#[must_use]
pub struct WsConnectionGuard { store: RemoteAuthStore, device_id: String }

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        let mut r = self.store.0.records.write().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = r.live_ws.get_mut(&self.device_id) {
            *c -= 1;
            if *c == 0 { r.live_ws.remove(&self.device_id); }
        }
    }
}
impl fmt::Debug for WsConnectionGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsConnectionGuard").field("device_id", &self.device_id).finish_non_exhaustive()
    }
}
impl fmt::Debug for RemoteAuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteAuthStore")
            .field("persisted", &self.0.path.is_some())
            .field_with("records", |f| match self.0.records.try_read() {
                Ok(r) => fmt::Debug::fmt(&*r, f),
                Err(TryLockError::Poisoned(e)) => fmt::Debug::fmt(&**e.get_ref(), f),
                Err(TryLockError::WouldBlock) => f.write_str("<locked>"),
            })
            .finish_non_exhaustive()
    }
}
impl Default for RemoteAuthStore { fn default() -> Self { Self::new() } }

fn serialize_devices(devices: &HashMap<String, Grant>) -> io::Result<Vec<u8>> {
    let view: HashMap<&str, DiskGrant<'_>> = devices.iter()
        .map(|(id, g)| (id.as_str(), DiskGrant { info: g.snapshot_info(false), digest: &g.digest })).collect();
    serde_json::to_vec(&view).map_err(io::Error::other)
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut nonce = [0; 16];
    // Callers roll an unsaved change back on `Err`; `random_id` would panic straight past that.
    OsRng.try_fill_bytes(&mut nonce)?;
    let temp = path.with_file_name(format!(".remote-grants-{}", URL_SAFE_NO_PAD.encode(nonce)));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)] std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts.open(&temp)?;
    let res = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        fs::File::open(path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))?.sync_all()
    })();
    if res.is_err() { let _ = fs::remove_file(temp); }
    res
}

impl RemoteAuthStore {
    pub fn new() -> Self { Self::from_devices(None, HashMap::new()) }
    pub(super) fn sidecar_path(&self, file_name: &str) -> Option<PathBuf> { self.0.path.as_ref().map(|p| p.with_file_name(file_name)) }

    fn from_devices(path: Option<PathBuf>, devices: HashMap<String, Grant>) -> Self {
        Self(Arc::new(Inner {
            persist_lock: Mutex::new(()), records: RwLock::new(Records { devices, ..Default::default() }),
            path, revocations: broadcast::channel(64).0, epoch: Instant::now(), seen_flushed: AtomicU64::new(0),
        }))
    }

    #[cfg(unix)]
    pub fn with_persistence(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if path.file_name().is_none_or(|n| {
            let b = n.as_encoded_bytes();
            b.eq_ignore_ascii_case(b"auth.json") || b.eq_ignore_ascii_case(b"store.json")
        }) { return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a dedicated grants path")); }
        let mut devices: HashMap<String, Grant> = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() && meta.nlink() == 1 && meta.permissions().mode() & 0o777 == 0o600 => {
                let file = fs::File::open(path)?;
                let opened = file.metadata()?;
                if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) { return Err(io::Error::other("grants file changed while opening")); }
                serde_json::from_reader(file).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid device grants"))?
            }
            Ok(_) => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "expected a private 0600 grants file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e),
        };
        for g in devices.values_mut() { g.info.connected = false; }
        Ok(Self::from_devices(Some(path.to_owned()), devices))
    }

    fn persist(&self, devices: &HashMap<String, Grant>) -> io::Result<()> {
        let Some(path) = &self.0.path else { return Ok(()); };
        write_atomic_0600(path, &serialize_devices(devices)?)
    }

    pub fn clear_invites(&self) { self.0.records.write().unwrap_or_else(|e| e.into_inner()).invites.clear(); }

    // Only public identifiers for the desktop QR dialog. A restart invalidates pending invites.
    pub(crate) fn pairing_status(&self) -> BTreeMap<String, Option<String>> {
        let r = self.0.records.read().unwrap_or_else(|e| e.into_inner());
        let pending = r.invites.values().filter(|i| i.redeemed_device.is_none() && i.created.elapsed() < i.ttl)
            .map(|i| (i.id.clone(), None));
        let paired = r.devices.iter().filter_map(|(id, grant)| grant.invite_id.clone().map(|invite| (invite, Some(id.clone()))));
        pending.chain(paired).collect()
    }

    #[allow(dead_code)]
    pub fn create_invite(&self, endpoint: &str, ttl_secs: u64, allow_write: bool, allow_approvals: bool) -> RemotePairingInvite {
        self.create_invite_with(endpoint, ttl_secs, allow_write, allow_approvals, false)
    }

    /// `keep_existing` pairs several phones at once: earlier unexpired invites stay valid (oldest evicted past [`MAX_INVITES`]).
    pub fn create_invite_with(&self, endpoint: &str, ttl_secs: u64, allow_write: bool, allow_approvals: bool, keep_existing: bool) -> RemotePairingInvite {
        self.create_invite_with_alternates(endpoint, ttl_secs, allow_write, allow_approvals, keep_existing, &[])
    }

    pub fn create_invite_with_alternates(&self, endpoint: &str, ttl_secs: u64, allow_write: bool, allow_approvals: bool, keep_existing: bool, alternate_endpoints: &[String]) -> RemotePairingInvite {
        let invite_id = random_id::<16>();
        let (code, ttl) = (random_id::<16>(), Duration::from_secs(ttl_secs));
        let expires_at = TimeDelta::from_std(ttl).ok().and_then(|d| Utc::now().checked_add_signed(d)).unwrap_or(DateTime::<Utc>::MAX_UTC);
        {
            let mut r = self.0.records.write().unwrap_or_else(|e| e.into_inner());
            if keep_existing { r.invites.retain(|_, i| i.created.elapsed() < i.ttl); } else { r.invites.clear(); }
            while r.invites.len() >= MAX_INVITES {
                let Some(oldest) = r.invites.iter().min_by_key(|(_, i)| i.created).map(|(k, _)| *k) else { break };
                r.invites.remove(&oldest);
            }
            r.invites.insert(digest(&code), Invite { id: invite_id.clone(), redeemed_device: None, created: Instant::now(), ttl, allow_write, allow_approvals });
        }
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("v", "1").append_pair("endpoint", endpoint).append_pair("code", &code);
        if !alternate_endpoints.is_empty() { query.append_pair("alt", &alternate_endpoints.join(",")); }
        let query = query.finish();
        RemotePairingInvite { invite_id, endpoint: endpoint.to_owned(), pair_uri: format!("nocap://pair?{query}"), code, expires_at: expires_at.to_rfc3339() }
    }

    #[allow(dead_code)]
    pub fn redeem_invite(&self, code: &str, device_name: &str) -> Result<PairedCredentials, AuthError> {
        self.redeem_invite_with_options(code, device_name, None, None)
    }

    pub fn redeem_invite_with_options(&self, code: &str, device_name: &str, client_nonce: Option<&str>, replace: Option<(&str, &str)>) -> Result<PairedCredentials, AuthError> {
        self.redeem_scoped(code, device_name, client_nonce, replace, false)
    }

    pub(super) fn redeem_viewer(&self, code: &str) -> Result<PairedCredentials, AuthError> {
        self.redeem_scoped(code, "nocap read-only viewer", None, None, true)
    }

    fn redeem_scoped(&self, code: &str, device_name: &str, client_nonce: Option<&str>, replace: Option<(&str, &str)>, viewer: bool) -> Result<PairedCredentials, AuthError> {
        if client_nonce.is_some_and(|n| !(16..=128).contains(&n.len()) || !n.is_ascii()) { return Err(AuthError::Unauthorized); }
        let name = device_name.trim();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) { return Err(AuthError::InvalidDeviceName); }
        let _io = self.0.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut r = self.0.records.write().unwrap_or_else(|e| e.into_inner());
        let key = digest(code);
        let invite = r.invites.get(&key).ok_or(AuthError::Unauthorized)?;
        if invite.created.elapsed() >= invite.ttl { r.invites.remove(&key); return Err(AuthError::Unauthorized); }
        let bearer = |id: &str, nonce: &str| {
            let h = Sha256::new().chain_update(b"nocap pairing retry v1").chain_update(key).chain_update(id.as_bytes()).chain_update(nonce.as_bytes()).finalize();
            format!("ncp_{id}.{}", URL_SAFE_NO_PAD.encode(h))
        };
        if let Some(id) = &invite.redeemed_device {
            let g = r.devices.get(id).ok_or(AuthError::Unauthorized)?;
            let token = bearer(id, client_nonce.ok_or(AuthError::Unauthorized)?);
            if g.info.name != name || !bool::from(g.digest.ct_eq(&digest(&token))) { return Err(AuthError::Unauthorized); }
            return Ok(PairedCredentials { device_id: id.clone(), bearer_token: token, allow_write: g.info.allow_write, allow_approvals: g.info.allow_approvals });
        }
        let invite_id = Some(invite.id.clone());
        let device_id = random_id::<16>();
        let creds = PairedCredentials {
            bearer_token: match client_nonce { Some(n) => bearer(&device_id, n), None => format!("ncp_{device_id}.{}", random_id::<32>()) },
            allow_write: !viewer && invite.allow_write, allow_approvals: !viewer && invite.allow_approvals, device_id: device_id.clone(),
        };
        let replaced = replace.and_then(|(old_id, presented)| {
            let old = r.devices.get(old_id)?;
            let proof = Sha256::new().chain_update(b"nocap pairing replace v1").chain_update(key).chain_update(old_id.as_bytes()).chain_update(old.digest).finalize();
            let expected = format!("{proof:x}");
            (presented.len() == expected.len() && bool::from(expected.as_bytes().ct_eq(presented.as_bytes())))
                .then(|| r.devices.remove_entry(old_id)).flatten()
        });
        r.devices.insert(device_id.clone(), Grant {
            invite_id,
            info: RemoteDeviceInfo {
                device_id: device_id.clone(), name: name.to_owned(), created_at: Utc::now().to_rfc3339(),
                connected: false, last_seen_at: None, allow_write: creds.allow_write, allow_approvals: creds.allow_approvals,
            },
            digest: digest(&creds.bearer_token), last_seen_ms: AtomicI64::new(0),
        });
        if self.persist(&r.devices).is_err() {
            r.devices.remove(&device_id);
            if let Some((old_id, g)) = replaced { r.devices.insert(old_id, g); let _ = self.persist(&r.devices); }
            return Err(AuthError::StorageUnavailable);
        }
        if let Some((old_id, _)) = replaced { let _ = self.0.revocations.send(old_id); }
        r.unflushed_revocations.clear();
        if client_nonce.is_some() {
            let inv = r.invites.get_mut(&key).expect("invite locked");
            inv.redeemed_device = Some(device_id);
            inv.ttl = inv.ttl.saturating_sub(inv.created.elapsed()).min(Duration::from_secs(60));
            inv.created = Instant::now();
        } else { r.invites.remove(&key); }
        Ok(creds)
    }

    #[optimize(speed)]
    pub fn verify_bearer(&self, auth_header_values: &[&str]) -> Result<AuthenticatedDevice, AuthError> {
        let [value] = auth_header_values else { return Err(AuthError::Unauthorized); };
        let token = value.strip_prefix("Bearer ").filter(|t| !t.is_empty() && t.len() <= 512).ok_or(AuthError::Unauthorized)?;
        let selector = token.strip_prefix("ncp_").and_then(|s| s.split_once('.')).map(|(id, _)| id);
        let presented = digest(token);
        let device = {
            let r = self.0.records.read().unwrap_or_else(|e| e.into_inner());
            let grant = selector.and_then(|id| r.devices.get(id));
            if !bool::from(presented.ct_eq(&grant.map_or([0; 32], |g| g.digest))) { return Err(AuthError::Unauthorized); }
            let grant = grant.ok_or(AuthError::Unauthorized)?;
            grant.last_seen_ms.store(Utc::now().timestamp_millis(), Ordering::Relaxed);
            grant.as_authenticated()
        };
        let tick = self.0.epoch.elapsed().as_secs().saturating_add(1);
        let last = self.0.seen_flushed.load(Ordering::Relaxed);
        if (last == 0 || tick.saturating_sub(last) >= LAST_SEEN_FLUSH_SECS)
            && self.0.seen_flushed.compare_exchange(last, tick, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        { self.flush_last_seen(); }
        Ok(device)
    }

    fn flush_last_seen(&self) {
        let Some(path) = self.0.path.clone() else { return };
        let store = self.clone();
        let flush = move || {
            let _io = store.0.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
            let bytes = serialize_devices(&store.0.records.read().unwrap_or_else(|e| e.into_inner()).devices);
            if let Ok(b) = bytes { let _ = write_atomic_0600(&path, &b); }
        };
        match tokio::runtime::Handle::try_current() { Ok(rt) => drop(rt.spawn_blocking(flush)), Err(_) => flush() }
    }

    pub fn device(&self, device_id: &str) -> Option<AuthenticatedDevice> {
        self.0.records.read().unwrap_or_else(|e| e.into_inner()).devices.get(device_id).map(Grant::as_authenticated)
    }

    pub fn update_device_scopes(&self, device_id: &str, allow_write: Option<bool>, allow_approvals: Option<bool>) -> Result<RemoteDeviceInfo, AuthError> {
        let _io = self.0.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut r = self.0.records.write().unwrap_or_else(|e| e.into_inner());
        let connected = r.live_ws.contains_key(device_id);
        let g = r.devices.get_mut(device_id).ok_or(AuthError::UnknownDevice)?;
        let before = (g.info.allow_write, g.info.allow_approvals);
        let after = (allow_write.unwrap_or(before.0), allow_approvals.unwrap_or(before.1));
        (g.info.allow_write, g.info.allow_approvals) = after;
        let updated = g.snapshot_info(connected);
        if self.persist(&r.devices).is_err() {
            if let Some(g) = r.devices.get_mut(device_id) { (g.info.allow_write, g.info.allow_approvals) = (before.0 && after.0, before.1 && after.1); }
            return Err(AuthError::StorageUnavailable);
        }
        Ok(updated)
    }

    pub fn devices(&self) -> Vec<RemoteDeviceInfo> {
        let r = self.0.records.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<_> = r.devices.values().map(|g| g.snapshot_info(r.live_ws.contains_key(&g.info.device_id))).collect();
        out.sort_unstable_by(|a, b| a.device_id.cmp(&b.device_id));
        out
    }

    pub fn track_ws_connection(&self, device_id: &str) -> WsConnectionGuard {
        *self.0.records.write().unwrap_or_else(|e| e.into_inner()).live_ws.entry(device_id.to_owned()).or_default() += 1;
        WsConnectionGuard { store: self.clone(), device_id: device_id.to_owned() }
    }

    pub(super) fn is_active(&self, device_id: &str) -> bool { self.0.records.read().unwrap_or_else(|e| e.into_inner()).devices.contains_key(device_id) }

    pub fn revoke_device(&self, device_id: &str) -> bool {
        let _io = self.0.persist_lock.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = {
            let mut r = self.0.records.write().unwrap_or_else(|e| e.into_inner());
            if r.devices.remove(device_id).is_some() { let _ = self.0.revocations.send(device_id.to_owned()); }
            // The previous DELETE may have committed before its reply was lost.
            // A temporary store after a load failure cannot confirm absence on disk.
            else if !r.unflushed_revocations.contains(device_id) { return self.0.path.is_some(); }
            self.0.path.as_deref().map(|path| (path, serialize_devices(&r.devices)))
        };
        let persisted = snapshot.is_none_or(|(path, bytes)| bytes.and_then(|b| write_atomic_0600(path, &b)).is_ok());
        let mut r = self.0.records.write().unwrap_or_else(|e| e.into_inner());
        if persisted { r.unflushed_revocations.clear(); } else { r.unflushed_revocations.insert(device_id.to_owned()); }
        persisted
    }

    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> { self.0.revocations.subscribe() }
}

pub const MAX_ENTRIES: usize = 1024;
struct Bucket { credits: u128, updated: Instant }
impl Bucket {
    fn new(cap: u32, period: u128, now: Instant) -> Self { Self { credits: period * u128::from(cap), updated: now } }
    #[inline]
    #[optimize(speed)]
    fn refill(&mut self, now: Instant, cap: u32, period: u128) {
        let elapsed = now.saturating_duration_since(self.updated).as_nanos();
        self.credits = (self.credits + elapsed * u128::from(cap)).min(period * u128::from(cap));
        self.updated = self.updated.max(now);
    }
}

pub struct RateLimiter {
    source_capacity: u32,
    global_capacity: u32,
    period: u128,
    buckets: Mutex<(Option<Bucket>, HashMap<IpAddr, Bucket>)>,
}

impl RateLimiter {
    pub fn new(source_capacity: u32, global_capacity: u32, refill_period: Duration) -> Self {
        Self { source_capacity, global_capacity, period: refill_period.as_nanos().max(1), buckets: Mutex::new((None, HashMap::new())) }
    }
    #[optimize(speed)]
    pub fn allow_at(&self, source: IpAddr, now: Instant) -> bool {
        let (global, sources) = &mut *self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let global = global.get_or_insert_with(|| Bucket::new(self.global_capacity, self.period, now));
        global.refill(now, self.global_capacity, self.period);
        if global.credits < self.period { return false; }
        if sources.len() == MAX_ENTRIES && !sources.contains_key(&source)
            && let Some(oldest) = sources.iter().min_by_key(|(_, b)| b.updated).map(|(ip, _)| *ip)
        { sources.remove(&oldest); }
        let b = sources.entry(source).or_insert_with(|| Bucket::new(self.source_capacity, self.period, now));
        b.refill(now, self.source_capacity, self.period);
        if b.credits < self.period { return false; }
        b.credits -= self.period;
        global.credits -= self.period;
        true
    }
    #[cfg(test)] #[allow(dead_code)] pub fn source_count(&self) -> usize { self.buckets.lock().unwrap_or_else(|e| e.into_inner()).1.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_pairing_status_distinguishes_replaced_pending_and_redeemed_codes() {
        let auth = RemoteAuthStore::new();
        let invite = |keep| auth.create_invite_with("https://fixture.invalid", 60, true, false, keep);
        let previous = invite(false);
        let current = invite(false);
        let other = invite(true);
        let device = auth.redeem_invite(&other.code, "Phone").unwrap();
        let status = auth.pairing_status();
        assert!(!status.contains_key(&previous.invite_id));
        assert_eq!(status.len(), 2);
        assert_eq!(status[&current.invite_id], None);
        assert_eq!(status[&other.invite_id].as_deref(), Some(device.device_id.as_str()));
        auth.clear_invites();
        assert!(!auth.pairing_status().contains_key(&current.invite_id));
        assert!(auth.revoke_device(&device.device_id));
        assert!(auth.pairing_status().is_empty());
    }

    #[test]
    fn concurrent_invites_are_retained_up_to_cap_and_evict_oldest() {
        let auth = RemoteAuthStore::new();
        let invites: Vec<_> = (0..=MAX_INVITES)
            .map(|_| auth.create_invite_with("https://fixture.invalid", 60, true, false, true))
            .collect();
        // Oldest invite (index 0) was evicted when the (MAX_INVITES + 1)-th arrived.
        assert!(matches!(auth.redeem_invite(&invites[0].code, "Old"), Err(AuthError::Unauthorized)));
        // Remaining MAX_INVITES are all concurrently redeemable.
        for (i, inv) in invites[1..].iter().enumerate() {
            assert!(auth.redeem_invite(&inv.code, &format!("Phone-{i}")).is_ok());
        }
        assert_eq!(auth.devices().len(), MAX_INVITES);
    }

    #[test]
    fn debug_field_with_redacts_bearer_token_and_summarizes_store() {
        let auth = RemoteAuthStore::new();
        let inv = auth.create_invite_with("https://fixture.invalid", 60, true, false, true);
        let paired = auth.redeem_invite(&inv.code, "Pixel").unwrap();
        let _ws = auth.track_ws_connection(&paired.device_id);

        let paired_dbg = format!("{paired:?}");
        assert!(!paired_dbg.contains(&paired.bearer_token));
        assert!(paired_dbg.contains("<redacted "));

        let store_dbg = format!("{auth:?}");
        assert!(!store_dbg.contains(&paired.bearer_token));
        assert!(store_dbg.contains("devices=1"));
        assert!(store_dbg.contains("invites=0"));
        assert!(store_dbg.contains("live_ws=1"));
    }

    /// Leaves both store locks poisoned, the way a handler that panicked while holding them would.
    fn poison(auth: &RemoteAuthStore) {
        let inner = auth.0.clone();
        let crashed = std::thread::spawn(move || {
            let _io = inner.persist_lock.lock();
            let _records = inner.records.write();
            panic!("synthetic crash while holding the auth locks");
        });
        assert!(crashed.join().is_err());
        assert!(auth.0.persist_lock.is_poisoned() && auth.0.records.is_poisoned());
    }

    #[test]
    fn debug_never_prints_grant_digests_or_pairing_code_hashes() {
        let auth = RemoteAuthStore::new();
        let paired = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, false).code, "Pixel").unwrap();
        auth.create_invite_with("https://fixture.invalid", 60, true, false, true);
        let ws = auth.track_ws_connection(&paired.device_id);
        assert_eq!(format!("{ws:?}"), format!("WsConnectionGuard {{ device_id: {:?}, .. }}", paired.device_id));
        {
            let records = auth.0.records.read().unwrap();
            let grant = &records.devices[&paired.device_id];
            let disk = DiskGrant { info: grant.snapshot_info(false), digest: &grant.digest };
            for shown in [format!("{grant:?}"), format!("{grant:#?}"), format!("{disk:?}"), format!("{disk:#?}")] {
                assert!(shown.contains("digest: <redacted 32B>") && shown.contains("Pixel"), "{shown}");
            }
            assert_eq!(format!("{records:?}"), "devices=1, invites=1, live_ws=1");
        }
        // Poisoned is not the same as busy: the summary stays available after a crash.
        poison(&auth);
        assert!(format!("{auth:?}").contains("records: devices=1, invites=1, live_ws=1"));
        let _busy = auth.0.records.write();
        assert!(format!("{auth:?}").contains("records: <locked>"));
    }

    #[test]
    fn ws_guard_drop_survives_a_poisoned_lock_even_while_unwinding() {
        let auth = RemoteAuthStore::new();
        let live = || auth.0.records.read().unwrap_or_else(|e| e.into_inner()).live_ws.get("phone").copied();
        let (calm, crashing) = (auth.track_ws_connection("phone"), auth.track_ws_connection("phone"));
        poison(&auth);
        // A second panic inside `drop` would abort the whole test process here instead of failing the join.
        let handler = std::thread::spawn(move || {
            let _guard = crashing;
            panic!("synthetic socket handler crash");
        });
        assert!(handler.join().is_err());
        assert_eq!(live(), Some(1));
        drop(calm);
        assert_eq!(live(), None);
    }

    #[cfg(unix)]
    #[test]
    fn poisoned_store_still_authenticates_pairs_and_revokes() {
        let dir = std::env::temp_dir().join(format!("nocap-auth-poison-{}", random_id::<8>()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("grants.json");
        let auth = RemoteAuthStore::with_persistence(&path).unwrap();
        let pair = |name: &str| auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, true).code, name).unwrap();
        let verify = |c: &PairedCredentials| auth.verify_bearer(&[&format!("Bearer {}", c.bearer_token)]).map(|d| d.device_id);
        let (kept, revoked) = (pair("Kept"), pair("Revoked"));
        poison(&auth);

        assert_eq!(verify(&kept).as_deref(), Ok(kept.device_id.as_str()));
        assert_eq!(auth.verify_bearer(&["Bearer ncp_unknown.token"]), Err(AuthError::Unauthorized));
        assert!(!auth.update_device_scopes(&kept.device_id, Some(false), None).unwrap().allow_write);
        // Recovering the lock must not reopen the door for a device revoked after the crash.
        assert!(auth.revoke_device(&revoked.device_id));
        assert_eq!(verify(&revoked), Err(AuthError::Unauthorized));
        assert!(!auth.is_active(&revoked.device_id));
        let late = pair("Paired after the crash");
        auth.clear_invites();
        let _ws = auth.track_ws_connection(&late.device_id);
        assert_eq!(auth.devices().iter().filter(|d| d.connected).map(|d| &d.device_id).collect::<Vec<_>>(), [&late.device_id]);

        let reopened = RemoteAuthStore::with_persistence(&path).unwrap();
        assert_eq!(reopened.devices().len(), 2);
        assert!(!reopened.device(&kept.device_id).unwrap().allow_write && reopened.device(&late.device_id).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poisoned_rate_limiter_still_enforces_its_limit() {
        let limiter = Arc::new(RateLimiter::new(1, 8, Duration::from_secs(60)));
        let (held, now, phone) = (limiter.clone(), Instant::now(), IpAddr::from([127, 0, 0, 1]));
        let crashed = std::thread::spawn(move || {
            let _buckets = held.buckets.lock();
            panic!("synthetic crash while holding the rate limiter");
        });
        assert!(crashed.join().is_err() && limiter.buckets.is_poisoned());
        assert!(limiter.allow_at(phone, now));
        assert!(!limiter.allow_at(phone, now));
    }
}
