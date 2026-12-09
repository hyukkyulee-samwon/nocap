use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chat_protocol::{RemoteDeviceInfo, RemotePairingInvite};
use chrono::{TimeDelta, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt, fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;

fn random_id<const N: usize>() -> String {
    let mut bytes = [0; N];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedDevice {
    pub device_id: String,
    pub allow_write: bool,
    pub allow_approvals: bool,
}

#[derive(Serialize)]
pub struct PairedCredentials {
    pub device_id: String,
    pub bearer_token: String,
    pub allow_write: bool,
    pub allow_approvals: bool,
}

impl fmt::Debug for PairedCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedCredentials")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    Unauthorized,
    InvalidDeviceName,
    StorageUnavailable,
    UnknownDevice,
}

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    info: RemoteDeviceInfo,
    digest: [u8; 32],
}

struct Invite {
    redeemed_device: Option<String>,
    created: Instant,
    ttl: Duration,
    allow_write: bool,
    allow_approvals: bool,
}

#[derive(Default)]
struct Records {
    invites: HashMap<[u8; 32], Invite>,
    devices: HashMap<String, Grant>,
    live_ws: HashMap<String, usize>,
    unflushed_revocations: HashSet<String>,
    seen_flushed: Option<Instant>,
}

/// How often `last_seen_at` reaches the disk at most.
const LAST_SEEN_FLUSH: Duration = Duration::from_secs(60);

struct Inner {
    records: Mutex<Records>,
    path: Option<PathBuf>,
    revocations: broadcast::Sender<String>,
}

#[derive(Clone)]
pub struct RemoteAuthStore(Arc<Inner>);

/// Holds one upgraded WebSocket's contribution to the device's live count.
#[must_use]
pub struct WsConnectionGuard {
    store: RemoteAuthStore,
    device_id: String,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        let mut records = self.store.0.records.lock().unwrap();
        if let Some(count) = records.live_ws.get_mut(&self.device_id) {
            *count -= 1;
            if *count == 0 {
                records.live_ws.remove(&self.device_id);
            }
        }
    }
}

impl fmt::Debug for RemoteAuthStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteAuthStore").finish_non_exhaustive()
    }
}

impl Default for RemoteAuthStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteAuthStore {
    pub fn new() -> Self {
        Self::from_devices(None, HashMap::new())
    }

    pub(super) fn sidecar_path(&self, file_name: &str) -> Option<PathBuf> {
        self.0.path.as_ref().map(|p| p.with_file_name(file_name))
    }

    fn from_devices(path: Option<PathBuf>, devices: HashMap<String, Grant>) -> Self {
        Self(Arc::new(Inner {
            records: Mutex::new(Records {
                devices,
                ..Default::default()
            }),
            path,
            revocations: broadcast::channel(64).0,
        }))
    }

    /// Open a dedicated grants file in a trusted private directory. Share the
    /// returned handle between the admin controls and every remote listener.
    #[cfg(unix)]
    pub fn with_persistence(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if path.file_name().is_none()
            || path.file_name().is_some_and(|name| {
                let name = name.as_encoded_bytes();
                name.eq_ignore_ascii_case(b"auth.json") || name.eq_ignore_ascii_case(b"store.json")
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a dedicated grants path",
            ));
        }
        let mut devices: HashMap<String, Grant> = match fs::symlink_metadata(path) {
            Ok(meta)
                if meta.is_file()
                    && meta.nlink() == 1
                    && meta.permissions().mode() & 0o777 == 0o600 =>
            {
                let file = fs::File::open(path)?;
                let opened = file.metadata()?;
                if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
                    return Err(io::Error::other("grants file changed while opening"));
                }
                serde_json::from_reader(file).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid device grants")
                })?
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "expected a private 0600 grants file",
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(err) => return Err(err),
        };
        for grant in devices.values_mut() {
            grant.info.connected = false;
        }
        Ok(Self::from_devices(Some(path.to_owned()), devices))
    }

    fn persist(&self, devices: &HashMap<String, Grant>) -> io::Result<()> {
        let Some(path) = &self.0.path else {
            return Ok(());
        };
        let temp = path.with_file_name(format!(".remote-grants-{}", random_id::<16>()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&temp)?;
        let result = (|| {
            serde_json::to_writer(&file, devices)?;
            file.sync_all()?;
            fs::rename(&temp, path)?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            fs::File::open(parent)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    pub fn clear_invites(&self) {
        self.0.records.lock().unwrap().invites.clear();
    }

    pub fn create_invite(
        &self,
        endpoint: &str,
        ttl_secs: u64,
        allow_write: bool,
        allow_approvals: bool,
    ) -> RemotePairingInvite {
        let code = random_id::<16>();
        let now = Instant::now();
        let ttl = Duration::from_secs(ttl_secs);
        let expires_at = TimeDelta::from_std(ttl)
            .ok()
            .and_then(|delta| Utc::now().checked_add_signed(delta))
            .unwrap_or(chrono::DateTime::<Utc>::MAX_UTC);
        let mut records = self.0.records.lock().unwrap();
        records.invites.clear();
        records.invites.insert(
            digest(&code),
            Invite {
                redeemed_device: None,
                created: now,
                ttl,
                allow_write,
                allow_approvals,
            },
        );
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("v", "1")
            .append_pair("endpoint", endpoint)
            .append_pair("code", &code)
            .finish();
        RemotePairingInvite {
            invite_id: random_id::<16>(),
            endpoint: endpoint.to_owned(),
            pair_uri: format!("nocap://pair?{query}"),
            code,
            expires_at: expires_at.to_rfc3339(),
        }
    }

    #[allow(dead_code)]
    pub fn redeem_invite(
        &self,
        code: &str,
        device_name: &str,
    ) -> Result<PairedCredentials, AuthError> {
        self.redeem_invite_with_options(code, device_name, None, None)
    }

    /// A client keeps its random nonce until it receives the pairing response.
    /// Legacy clients without one can redeem only once.
    pub fn redeem_invite_with_options(
        &self,
        code: &str,
        device_name: &str,
        client_nonce: Option<&str>,
        replace: Option<(&str, &str)>,
    ) -> Result<PairedCredentials, AuthError> {
        if client_nonce.is_some_and(|n| !(16..=128).contains(&n.len()) || !n.is_ascii()) {
            return Err(AuthError::Unauthorized);
        }
        let name = device_name.trim();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(AuthError::InvalidDeviceName);
        }
        let mut records = self.0.records.lock().unwrap();
        let key = digest(code);
        let invite = records.invites.get(&key).ok_or(AuthError::Unauthorized)?;
        if invite.created.elapsed() >= invite.ttl {
            records.invites.remove(&key);
            return Err(AuthError::Unauthorized);
        }
        // Reconstruct the bearer only with the original code and client nonce.
        // The stored grant digest verifies the proof without caching a plaintext bearer.
        let bearer = |id: &str, nonce: &str| {
            let mut hash = Sha256::new();
            hash.update(b"nocap pairing retry v1");
            hash.update(key);
            hash.update(id.as_bytes());
            hash.update(nonce.as_bytes());
            format!("ncp_{id}.{}", URL_SAFE_NO_PAD.encode(hash.finalize()))
        };
        if let Some(id) = &invite.redeemed_device {
            let grant = records.devices.get(id).ok_or(AuthError::Unauthorized)?;
            let token = bearer(id, client_nonce.ok_or(AuthError::Unauthorized)?);
            if grant.info.name != name || !bool::from(grant.digest.ct_eq(&digest(&token))) {
                return Err(AuthError::Unauthorized);
            }
            return Ok(PairedCredentials {
                device_id: id.clone(),
                bearer_token: token,
                allow_write: grant.info.allow_write,
                allow_approvals: grant.info.allow_approvals,
            });
        }
        let device_id = random_id::<16>();
        let credentials = PairedCredentials {
            bearer_token: match client_nonce {
                Some(nonce) => bearer(&device_id, nonce),
                None => format!("ncp_{device_id}.{}", random_id::<32>()),
            },
            allow_write: invite.allow_write,
            allow_approvals: invite.allow_approvals,
            device_id: device_id.clone(),
        };
        let replaced_grant = replace.and_then(|(old_id, presented_proof)| {
            let old_grant = records.devices.get(old_id)?;
            let proof = Sha256::new()
                .chain_update(b"nocap pairing replace v1")
                .chain_update(key)
                .chain_update(old_id.as_bytes())
                .chain_update(old_grant.digest)
                .finalize();
            let expected_hex = format!("{proof:x}");
            if presented_proof.len() == expected_hex.len()
                && bool::from(expected_hex.as_bytes().ct_eq(presented_proof.as_bytes()))
            {
                records.devices.remove_entry(old_id)
            } else {
                None
            }
        });
        records.devices.insert(
            device_id.clone(),
            Grant {
                info: RemoteDeviceInfo {
                    device_id: device_id.clone(),
                    name: name.to_owned(),
                    created_at: Utc::now().to_rfc3339(),
                    connected: false,
                    last_seen_at: None,
                    allow_write: credentials.allow_write,
                    allow_approvals: credentials.allow_approvals,
                },
                digest: digest(&credentials.bearer_token),
            },
        );
        if self.persist(&records.devices).is_err() {
            records.devices.remove(&device_id);
            if let Some((old_id, grant)) = replaced_grant {
                records.devices.insert(old_id, grant);
                // A directory sync can fail after the rename has already landed.
                // Restore the old file as well if the filesystem still accepts writes.
                let _ = self.persist(&records.devices);
            }
            return Err(AuthError::StorageUnavailable);
        }
        if let Some((old_id, _)) = replaced_grant {
            let _ = self.0.revocations.send(old_id);
        }
        records.unflushed_revocations.clear();
        if client_nonce.is_some() {
            let invite = records.invites.get_mut(&key).expect("invite locked during redemption");
            invite.redeemed_device = Some(device_id);
            invite.ttl = invite.ttl.saturating_sub(invite.created.elapsed()).min(Duration::from_secs(60));
            invite.created = Instant::now();
        } else {
            records.invites.remove(&key);
        }
        Ok(credentials)
    }

    pub fn verify_bearer(
        &self,
        auth_header_values: &[&str],
    ) -> Result<AuthenticatedDevice, AuthError> {
        let [value] = auth_header_values else {
            return Err(AuthError::Unauthorized);
        };
        let token = value
            .strip_prefix("Bearer ")
            .filter(|t| !t.is_empty() && t.len() <= 512)
            .ok_or(AuthError::Unauthorized)?;
        let selector = token
            .strip_prefix("ncp_")
            .and_then(|s| s.split_once('.'))
            .map(|(id, _)| id);
        let presented = digest(token);
        let mut records = self.0.records.lock().unwrap();
        let grant = selector.and_then(|id| records.devices.get_mut(id));
        let expected = grant.as_ref().map(|g| g.digest).unwrap_or([0; 32]);
        if !bool::from(presented.ct_eq(&expected)) {
            return Err(AuthError::Unauthorized);
        }
        let info = &mut grant.ok_or(AuthError::Unauthorized)?.info;
        info.last_seen_at = Some(Utc::now().to_rfc3339());
        let device = AuthenticatedDevice {
            device_id: info.device_id.clone(),
            allow_write: info.allow_write,
            allow_approvals: info.allow_approvals,
        };
        let now = Instant::now();
        if records
            .seen_flushed
            .is_none_or(|at| now.saturating_duration_since(at) >= LAST_SEEN_FLUSH)
        {
            records.seen_flushed = Some(now);
            drop(records);
            self.flush_last_seen();
        }
        Ok(device)
    }

    /// `last_seen_at` is advisory: write it off the request path and ignore a failure.
    fn flush_last_seen(&self) {
        if self.0.path.is_none() {
            return;
        }
        let store = self.clone();
        let flush = move || {
            let records = store.0.records.lock().unwrap();
            let _ = store.persist(&records.devices);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(flush)),
            Err(_) => flush(),
        }
    }

    /// The device's scopes as they are now, or `None` once its grant is gone.
    pub fn device(&self, device_id: &str) -> Option<AuthenticatedDevice> {
        let records = self.0.records.lock().unwrap();
        let info = &records.devices.get(device_id)?.info;
        Some(AuthenticatedDevice {
            device_id: info.device_id.clone(),
            allow_write: info.allow_write,
            allow_approvals: info.allow_approvals,
        })
    }

    /// Change what a paired device may do. A scope passed as `None` keeps its value.
    /// The device's next request and next WebSocket command already see the result,
    /// with no reconnect and no new pairing.
    pub fn update_device_scopes(
        &self,
        device_id: &str,
        allow_write: Option<bool>,
        allow_approvals: Option<bool>,
    ) -> Result<RemoteDeviceInfo, AuthError> {
        let mut records = self.0.records.lock().unwrap();
        let info = &mut records
            .devices
            .get_mut(device_id)
            .ok_or(AuthError::UnknownDevice)?
            .info;
        let before = (info.allow_write, info.allow_approvals);
        let after = (
            allow_write.unwrap_or(before.0),
            allow_approvals.unwrap_or(before.1),
        );
        (info.allow_write, info.allow_approvals) = after;
        let mut updated = info.clone();
        updated.connected = records.live_ws.contains_key(device_id);
        if self.persist(&records.devices).is_err() {
            // The disk still holds the old grant. Keep nothing in memory that it does
            // not record, and do not hand back a scope that was just withdrawn.
            if let Some(grant) = records.devices.get_mut(device_id) {
                grant.info.allow_write = before.0 && after.0;
                grant.info.allow_approvals = before.1 && after.1;
            }
            return Err(AuthError::StorageUnavailable);
        }
        Ok(updated)
    }

    pub fn devices(&self) -> Vec<RemoteDeviceInfo> {
        let records = self.0.records.lock().unwrap();
        let mut devices: Vec<_> = records.devices.values().map(|grant| {
            let mut info = grant.info.clone();
            info.connected = records.live_ws.contains_key(&info.device_id);
            info
        }).collect();
        devices.sort_unstable_by(|a, b| a.device_id.cmp(&b.device_id));
        devices
    }

    pub fn track_ws_connection(&self, device_id: &str) -> WsConnectionGuard {
        let mut records = self.0.records.lock().unwrap();
        *records.live_ws.entry(device_id.to_owned()).or_default() += 1;
        WsConnectionGuard { store: self.clone(), device_id: device_id.to_owned() }
    }

    pub(super) fn is_active(&self, device_id: &str) -> bool {
        self.0
            .records
            .lock()
            .unwrap()
            .devices
            .contains_key(device_id)
    }

    /// A true result acknowledges a durable revocation. On an I/O error the
    /// in-process grant is still withdrawn and sockets are still cancelled.
    pub fn revoke_device(&self, device_id: &str) -> bool {
        let mut records = self.0.records.lock().unwrap();
        if records.devices.remove(device_id).is_some() {
            let _ = self.0.revocations.send(device_id.to_owned());
        } else if !records.unflushed_revocations.contains(device_id) {
            return false;
        }
        if self.persist(&records.devices).is_err() {
            records.unflushed_revocations.insert(device_id.to_owned());
            return false;
        }
        records.unflushed_revocations.clear();
        true
    }

    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.0.revocations.subscribe()
    }
}

pub const MAX_ENTRIES: usize = 1024;

struct Bucket {
    credits: u128,
    updated: Instant,
}

impl Bucket {
    fn refill(&mut self, now: Instant, capacity: u32, period: u128) {
        let elapsed = now.saturating_duration_since(self.updated).as_nanos();
        self.credits =
            (self.credits + elapsed * u128::from(capacity)).min(period * u128::from(capacity));
        self.updated = self.updated.max(now);
    }
}

/// Each bucket refills its full capacity over one period. Source keys come
/// from the accepted transport connection. All accounting is under one lock.
pub struct RateLimiter {
    source_capacity: u32,
    global_capacity: u32,
    period: u128,
    buckets: Mutex<(Option<Bucket>, HashMap<IpAddr, Bucket>)>,
}

impl RateLimiter {
    pub fn new(source_capacity: u32, global_capacity: u32, refill_period: Duration) -> Self {
        Self {
            source_capacity,
            global_capacity,
            period: refill_period.as_nanos().max(1),
            buckets: Mutex::new((None, HashMap::new())),
        }
    }

    pub fn allow_at(&self, source: IpAddr, now: Instant) -> bool {
        let (global, sources) = &mut *self.buckets.lock().unwrap();
        let global = global.get_or_insert_with(|| Bucket {
            credits: self.period * u128::from(self.global_capacity),
            updated: now,
        });
        global.refill(now, self.global_capacity, self.period);
        if global.credits < self.period {
            return false;
        }

        if sources.len() == MAX_ENTRIES
            && !sources.contains_key(&source)
            && let Some(oldest) = sources
                .iter()
                .min_by_key(|(_, b)| b.updated)
                .map(|(ip, _)| *ip)
        {
            sources.remove(&oldest);
        }
        let bucket = sources.entry(source).or_insert_with(|| Bucket {
            credits: self.period * u128::from(self.source_capacity),
            updated: now,
        });
        bucket.refill(now, self.source_capacity, self.period);
        if bucket.credits < self.period {
            return false;
        }
        bucket.credits -= self.period;
        global.credits -= self.period;
        true
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn source_count(&self) -> usize {
        self.buckets.lock().unwrap().1.len()
    }
}
