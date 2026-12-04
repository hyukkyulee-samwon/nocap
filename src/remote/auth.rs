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
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unauthorized => "unauthorized",
            Self::InvalidDeviceName => "invalid device name",
            Self::StorageUnavailable => "device storage unavailable",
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
    created: Instant,
    ttl: Duration,
    allow_write: bool,
    allow_approvals: bool,
}

#[derive(Default)]
struct Records {
    invites: HashMap<[u8; 32], Invite>,
    devices: HashMap<String, Grant>,
    unflushed_revocations: HashSet<String>,
}

struct Inner {
    records: Mutex<Records>,
    path: Option<PathBuf>,
    revocations: broadcast::Sender<String>,
}

#[derive(Clone)]
pub struct RemoteAuthStore(Arc<Inner>);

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
        let devices = match fs::symlink_metadata(path) {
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
        records
            .invites
            .retain(|_, i| now.saturating_duration_since(i.created) < i.ttl);
        records.invites.insert(
            digest(&code),
            Invite {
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

    pub fn redeem_invite(
        &self,
        code: &str,
        device_name: &str,
    ) -> Result<PairedCredentials, AuthError> {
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
        let device_id = random_id::<16>();
        let credentials = PairedCredentials {
            bearer_token: format!("ncp_{device_id}.{}", random_id::<32>()),
            allow_write: invite.allow_write,
            allow_approvals: invite.allow_approvals,
            device_id: device_id.clone(),
        };
        records.devices.insert(
            device_id.clone(),
            Grant {
                info: RemoteDeviceInfo {
                    device_id: device_id.clone(),
                    name: name.to_owned(),
                    created_at: Utc::now().to_rfc3339(),
                    last_seen_at: None,
                    allow_write: credentials.allow_write,
                    allow_approvals: credentials.allow_approvals,
                },
                digest: digest(&credentials.bearer_token),
            },
        );
        if self.persist(&records.devices).is_err() {
            records.devices.remove(&device_id);
            return Err(AuthError::StorageUnavailable);
        }
        records.unflushed_revocations.clear();
        records.invites.remove(&key);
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
        let records = self.0.records.lock().unwrap();
        let grant = selector.and_then(|id| records.devices.get(id));
        let expected = grant.map(|g| &g.digest).unwrap_or(&[0; 32]);
        if !bool::from(presented.ct_eq(expected)) {
            return Err(AuthError::Unauthorized);
        }
        let info = &grant.ok_or(AuthError::Unauthorized)?.info;
        Ok(AuthenticatedDevice {
            device_id: info.device_id.clone(),
            allow_write: info.allow_write,
            allow_approvals: info.allow_approvals,
        })
    }

    pub fn devices(&self) -> Vec<RemoteDeviceInfo> {
        let records = self.0.records.lock().unwrap();
        let mut devices: Vec<_> = records.devices.values().map(|g| g.info.clone()).collect();
        devices.sort_unstable_by(|a, b| a.device_id.cmp(&b.device_id));
        devices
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
