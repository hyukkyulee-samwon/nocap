use crate::{
    analytics::clean_model_name,
    models::ProviderKind,
    sessions::CodexCards,
    recap::{
        DiscoveredFile, FileStamp, clean_human_text, codex_payload_is_headless, codex_prompt, codex_user_piece,
        discover_local_transcripts, parse_rfc3339_utc, provider_id, read_transcript_lines_checked, transcript_key,
    },
};
use chrono::{DateTime, Local, Utc};
use ruzstd::encoding::{CompressionLevel, compress};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const VAULT_SCHEMA_VERSION: u32 = 1;
const DEFAULT_SYNC_INTERVAL_MINS: u32 = 30;
const MAX_TURN_CHARS: usize = 32_768;
const MAX_PREVIEW_CHARS: usize = 110;
const MAX_TOOLS_PER_TURN: usize = 24;

static VAULT_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
static MANIFEST_CACHE: Mutex<Option<CachedManifest>> = Mutex::new(None);
/// Serializes corrupt-manifest recovery. Separate from the write lock, which sync already holds while loading.
static MANIFEST_RECOVERY_LOCK: Mutex<()> = Mutex::new(());

/// Last parsed manifest, valid only while the file's path, mtime, and length are unchanged.
struct CachedManifest {
    path: PathBuf,
    stamp: (SystemTime, u64),
    manifest: Arc<VaultManifest>,
}

fn vault_write_lock() -> &'static Mutex<()> {
    VAULT_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

// ============================================================================
// Public Data Structures
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultTurn {
    pub role: String, // "user" | "assistant"
    pub ts: DateTime<Utc>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSessionRecord {
    pub v: u32,
    pub session_key: String,
    pub provider: String,
    pub month: String, // "YYYY-MM" (local timezone of started_at)
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub user_turns: u32,
    pub assistant_turns: u32,
    pub tool_calls: u32,
    pub turns: Vec<VaultTurn>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSessionMeta {
    pub session_key: String,
    pub provider: String,
    pub month: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub user_turns: u32,
    pub assistant_turns: u32,
    pub tool_calls: u32,
    pub raw_bytes: u64,
    pub clean_bytes: u64,
    #[serde(default)]
    pub first_prompt: String,
    #[serde(default)]
    pub redactions: u64,
    /// True once the original provider app has rotated/deleted the source transcript,
    /// proving this session now survives exclusively inside nocap's Personal AI Vault.
    #[serde(default)]
    pub source_deleted: bool,
    #[serde(default)]
    pub source_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedFileStamp {
    modified_ms: i64,
    len: u64,
}

impl PersistedFileStamp {
    fn from_stamp(s: FileStamp) -> Self {
        let modified_ms = s
            .modified
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Self {
            modified_ms,
            len: s.len,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultManifest {
    pub schema_version: u32,
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    #[serde(default = "default_sync_interval_mins")]
    pub sync_interval_mins: u32,
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub last_sync_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_sync_ms: u64,
    #[serde(default)]
    pub total_redactions: u64,
    #[serde(default)]
    source_stamps: HashMap<String, PersistedFileStamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_moves: Vec<(String, String)>,
    #[serde(default)]
    pub sessions: BTreeMap<String, VaultSessionMeta>,
}

fn default_true() -> bool {
    true
}

fn default_sync_interval_mins() -> u32 {
    DEFAULT_SYNC_INTERVAL_MINS
}

impl Default for VaultManifest {
    fn default() -> Self {
        Self {
            schema_version: VAULT_SCHEMA_VERSION,
            auto_sync: true,
            sync_interval_mins: DEFAULT_SYNC_INTERVAL_MINS,
            redact_secrets: true,
            last_sync_at: None,
            last_sync_ms: 0,
            total_redactions: 0,
            source_stamps: HashMap::new(),
            pending_moves: Vec::new(),
            sessions: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultProviderStats {
    pub provider: String,
    pub sessions: usize,
    pub user_turns: u64,
    pub assistant_turns: u64,
    pub raw_bytes: u64,
    pub clean_bytes: u64,
    pub preserved_after_deletion: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultMonthShardInfo {
    pub month: String,
    pub sessions: usize,
    pub user_turns: u64,
    pub assistant_turns: u64,
    pub compressed_bytes: u64,
    pub clean_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultStatusResponse {
    pub vault_dir: String,
    pub auto_sync: bool,
    pub sync_interval_mins: u32,
    pub redact_secrets: bool,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_sync_ms: u64,
    pub total_sessions: usize,
    pub total_user_turns: u64,
    pub total_assistant_turns: u64,
    pub total_turns: u64,
    pub total_tool_calls: u64,
    pub preserved_after_deletion: usize,
    pub total_redactions: u64,
    pub raw_source_bytes: u64,
    pub clean_uncompressed_bytes: u64,
    pub compressed_disk_bytes: u64,
    pub compression_ratio: f64,
    pub since: Option<String>,
    pub until: Option<String>,
    pub providers: Vec<VaultProviderStats>,
    pub months: Vec<VaultMonthShardInfo>,
    pub recent_sessions: Vec<VaultSessionMeta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultSyncResult {
    pub scanned_files: usize,
    pub parsed_files: usize,
    pub skipped_unchanged: usize,
    pub new_sessions: usize,
    pub updated_sessions: usize,
    pub months_written: usize,
    pub redactions_applied: u64,
    pub sync_ms: u64,
    pub status: VaultStatusResponse,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultSearchHit {
    pub session_key: String,
    pub provider: String,
    pub month: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub project: Option<String>,
    pub models: Vec<String>,
    pub source_deleted: bool,
    pub role: String,
    pub turn_ts: DateTime<Utc>,
    pub snippet: String,
    pub user_turns: u32,
    pub assistant_turns: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultSearchResponse {
    pub query: String,
    pub total_hits: usize,
    pub searched_months: usize,
    pub search_ms: u64,
    pub hits: Vec<VaultSearchHit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultExportResult {
    pub format: String,
    pub file_path: String,
    pub sessions_exported: usize,
    pub turns_exported: usize,
    pub file_bytes: u64,
    pub export_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultExportFormat {
    SftJsonl,
    ArchiveJsonl,
}

impl VaultExportFormat {
    pub fn parse(raw: Option<&str>) -> Self {
        Self::parse_strict(&raw.unwrap_or_default().trim().to_ascii_lowercase()).unwrap_or(Self::SftJsonl)
    }

    pub fn parse_strict(raw: &str) -> Option<Self> {
        Some(match raw {
            "sft" | "sft_jsonl" => Self::SftJsonl,
            "archive" | "archive_jsonl" | "full" | "rag" => Self::ArchiveJsonl,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SftJsonl => "sft_jsonl",
            Self::ArchiveJsonl => "archive_jsonl",
        }
    }

    fn filename(&self) -> &'static str {
        match self {
            Self::SftJsonl => "nocap-personal-ai-sft.jsonl",
            Self::ArchiveJsonl => "nocap-personal-ai-archive.jsonl",
        }
    }
}

// ============================================================================
// Vault Paths & Secure File IO
// ============================================================================

pub fn default_vault_dir() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("nocap").join("vault")
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn set_private_file_perms(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

fn atomic_write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    write_then_rename(path, |f| f.write_all(bytes))
}

fn write_then_rename<T>(path: &Path, write: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("vault");
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    let written = (|| {
        let result = write(&mut f)?;
        f.flush()?;
        // The rename must never become durable before the bytes it points at.
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        Ok(result)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Moves a damaged vault file aside as `<name>.corrupt.<unix_ms>` so its bytes are never overwritten.
fn quarantine_corrupt_file(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("vault");
    let mut ts = Utc::now().timestamp_millis();
    loop {
        let dest = path.with_file_name(format!("{name}.corrupt.{ts}"));
        if dest.symlink_metadata().is_err() {
            fs::rename(path, &dest)?;
            set_private_file_perms(&dest);
            return Ok(dest);
        }
        ts += 1;
    }
}

fn manifest_path(vault_dir: &Path) -> PathBuf {
    vault_dir.join("manifest.json")
}

// The CLI and the app may sync the same vault. Hold the same lock from reading
// the settings and index through committing the last shard and manifest.
fn lock_vault_writer(vault_dir: &Path) -> io::Result<File> {
    ensure_private_dir(vault_dir)?;
    #[cfg(unix)]
    let file = File::open(vault_dir)?;
    #[cfg(not(unix))]
    let file = File::options().read(true).write(true).create(true).truncate(false)
        .open(vault_dir.join("manifest.lock"))?;
    file.lock()?;
    Ok(file)
}

fn months_dir(vault_dir: &Path) -> PathBuf {
    vault_dir.join("months")
}

fn month_shard_path(vault_dir: &Path, month: &str) -> PathBuf {
    months_dir(vault_dir).join(format!("{month}.jsonl.zst"))
}

pub fn load_manifest_at(vault_dir: &Path) -> VaultManifest {
    Arc::unwrap_or_clone(manifest_or_paused(vault_dir))
}

/// The scheduler and status endpoint cannot return I/O errors. Never persist this fallback.
fn manifest_or_paused(vault_dir: &Path) -> Arc<VaultManifest> {
    load_manifest_shared(vault_dir).unwrap_or_else(|e| {
        tracing::warn!("vault manifest unavailable; skipping auto-sync: {e}");
        Arc::new(VaultManifest { auto_sync: false, ..VaultManifest::default() })
    })
}

/// Modification time and length, used to tell whether a cached manifest is still current.
fn manifest_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    fs::metadata(path)
        .and_then(|md| Ok((md.modified()?, md.len())))
        .ok()
}

fn cache_manifest(path: PathBuf, stamp: Option<(SystemTime, u64)>, manifest: &Arc<VaultManifest>) {
    if let Some(stamp) = stamp {
        *MANIFEST_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedManifest {
            path,
            stamp,
            manifest: Arc::clone(manifest),
        });
    }
}

/// `Ok(None)` when the manifest does not exist; `Err` when it exists but is unreadable or malformed.
fn read_manifest_file(path: &Path) -> io::Result<Option<VaultManifest>> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn load_manifest_shared(vault_dir: &Path) -> io::Result<Arc<VaultManifest>> {
    load_manifest(vault_dir, None)
}

fn load_manifest(vault_dir: &Path, writer: Option<&File>) -> io::Result<Arc<VaultManifest>> {
    let path = manifest_path(vault_dir);
    // Stamp is taken before reading, so a concurrent rewrite can only cause a later re-read.
    let stamp = manifest_stamp(&path);
    // Writers must see another process's commit even on filesystems with coarse timestamps.
    if writer.is_none() && let Some(stamp) = stamp {
        let cache = MANIFEST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.as_ref()
            && cached.stamp == stamp
            && cached.path == path
        {
            return Ok(Arc::clone(&cached.manifest));
        }
    }
    match read_manifest_file(&path) {
        Ok(Some(manifest)) => {
            let manifest = Arc::new(manifest);
            if writer.is_none() { cache_manifest(path, stamp, &manifest); }
            Ok(manifest)
        }
        Ok(None) => {
            // A recovery in progress has moved the damaged file away and is about to save its replacement,
            // settings included. Wait for it rather than starting over with the defaults.
            let _guard = MANIFEST_RECOVERY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(manifest) = read_manifest_file(&path)? { return Ok(Arc::new(manifest)); }
            // Still none, but shards on disk means an earlier recovery could not save one. The next sync
            // writes it; saving here could overwrite a sync that is still in progress.
            Ok(Arc::new(rebuild_manifest_from_shards(vault_dir)))
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => {
            // Recovery also replaces the manifest, even when triggered by a read.
            let _guard = if writer.is_none() { Some(lock_vault_writer(vault_dir)?) } else { None };
            recover_corrupt_manifest(vault_dir, path)
        }
        Err(e) => Err(e),
    }
}

/// Quarantines a damaged `manifest.json` and rebuilds the session index from the month shards.
fn recover_corrupt_manifest(vault_dir: &Path, path: PathBuf) -> io::Result<Arc<VaultManifest>> {
    let _guard = MANIFEST_RECOVERY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Another thread may have finished recovery (or a sync may have saved) while we waited.
    let stamp = manifest_stamp(&path);
    match read_manifest_file(&path) {
        Ok(Some(manifest)) => {
            let manifest = Arc::new(manifest);
            cache_manifest(path, stamp, &manifest);
            return Ok(manifest);
        }
        Ok(None) => return Ok(Arc::new(rebuild_manifest_from_shards(vault_dir))),
        Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => {}
        Err(e) => return Err(e),
    }
    // Settings precede the bulky maps, so an opt-out usually survives truncation; keep honoring it.
    let mut head = Vec::new();
    File::open(&path)?.take(512).read_to_end(&mut head)?;
    let auto_sync_off = String::from_utf8_lossy(&head).replace(char::is_whitespace, "").contains("\"auto_sync\":false");
    let kept = quarantine_corrupt_file(&path)?;
    let mut manifest = rebuild_manifest_from_shards(vault_dir);
    manifest.auto_sync = !auto_sync_off;
    tracing::warn!(sessions = manifest.sessions.len(), "vault manifest was corrupt; quarantined it and rebuilt the index from month shards");
    if let Err(e) = save_manifest_at(vault_dir, &manifest) {
        // Without any manifest the next load would forget an opt-out from archiving, so recover again then.
        let _ = fs::rename(kept, &path);
        return Err(e);
    }
    Ok(Arc::new(manifest))
}

fn rebuild_manifest_from_shards(vault_dir: &Path) -> VaultManifest {
    let mut manifest = VaultManifest::default();
    let Ok(entries) = fs::read_dir(months_dir(vault_dir)) else {
        return manifest;
    };
    let mut months: Vec<String> = entries
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".jsonl.zst")?.to_owned()))
        .filter(|m| !m.starts_with('.'))
        .collect();
    months.sort();
    for month in months {
        for rec in salvage_month_shard(vault_dir, &month).0 {
            manifest
                .sessions
                .insert(rec.session_key.clone(), meta_from_record(&rec));
        }
    }
    manifest
}

/// A sync can commit month files before it gets to save the index. Only revisit
/// files written since the last completed sync. Never move an existing key here.
fn recover_unindexed_months(vault_dir: &Path, manifest: &mut VaultManifest) -> io::Result<()> {
    let dir = months_dir(vault_dir);
    let last = manifest.last_sync_at.map(SystemTime::from);
    // Editing a shard in place doesn't touch the directory mtime. Stat once per month,
    // and keep skipping the expensive decode for unchanged months.
    let mut unchanged = HashSet::new();
    // A pending move must verify the saved replacement before removing the original.
    let mut keep_stamps: HashSet<_> = manifest.pending_moves.iter().map(|(_, key)| key.clone()).collect();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    for entry in entries.into_iter().flatten() {
        let entry = entry?;
        let name = entry.file_name();
        let Some(month) = name.to_str().and_then(|s| s.strip_suffix(".jsonl.zst")) else { continue };
        if month.starts_with('.') { continue; }
        if let Some(last) = last && entry.metadata()?.modified()? < last {
            unchanged.insert(month.to_owned());
            continue;
        }
        let (records, damage) = salvage_month_shard(vault_dir, month);
        if let Some(e) = damage {
            if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) {
                // Never replace a readable record just because a different line was damaged.
                for rec in records {
                    if manifest.sessions.get(&rec.session_key).is_some_and(|m| m.month == month) {
                        keep_stamps.insert(rec.session_key);
                    }
                }
                continue; // The normal merge handles quarantine and salvage.
            }
            return Err(e);
        }
        for rec in records {
            if rec.month != month { continue; }
            let previous = manifest.sessions.get(&rec.session_key);
            if let Some(old) = previous
                && (old.month != month || rec.user_turns < old.user_turns || rec.assistant_turns < old.assistant_turns)
            {
                continue;
            }
            let mut meta = meta_from_record(&rec);
            if let Some(old) = previous {
                keep_stamps.insert(rec.session_key.clone());
                meta.source_paths.clone_from(&old.source_paths);
                meta.raw_bytes = old.raw_bytes.max(meta.raw_bytes);
                meta.redactions = old.redactions;
                meta.source_deleted = old.source_deleted;
            } else {
                meta.source_deleted = true;
            }
            manifest.sessions.insert(rec.session_key, meta);
        }
    }
    // A missing month or lost line must not leave the original transcript stamped as
    // archived forever. Keep the index entry even when its source is no longer available.
    for meta in manifest.sessions.values() {
        if !unchanged.contains(&meta.month) && !keep_stamps.contains(&meta.session_key) {
            for path in &meta.source_paths { manifest.source_stamps.remove(path); }
        }
    }
    Ok(())
}

/// Index entry for an archived record whose source transcript is not (or no longer) known.
fn meta_from_record(rec: &VaultSessionRecord) -> VaultSessionMeta {
    let clean_bytes = serialized_len(rec);
    VaultSessionMeta {
        session_key: rec.session_key.clone(),
        provider: rec.provider.clone(),
        month: rec.month.clone(),
        started_at: rec.started_at,
        ended_at: rec.ended_at,
        project: rec.project.clone(),
        models: rec.models.clone(),
        user_turns: rec.user_turns,
        assistant_turns: rec.assistant_turns,
        tool_calls: rec.tool_calls,
        raw_bytes: clean_bytes,
        clean_bytes,
        redactions: 0,
        first_prompt: rec
            .turns
            .iter()
            .find(|t| t.role == "user")
            .map(|t| preview_text(&t.text))
            .unwrap_or_default(),
        source_deleted: false,
        source_paths: Vec::new(),
    }
}

fn save_manifest_at(vault_dir: &Path, manifest: &VaultManifest) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let result = atomic_write_private(&manifest_path(vault_dir), &bytes);
    *MANIFEST_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    result
}

// ============================================================================
// Pure-Rust Zstandard Monthly Shard Read / Write
// ============================================================================

#[derive(Default)]
struct ByteCounter(u64);

impl Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_len(record: &VaultSessionRecord) -> u64 {
    let mut counter = ByteCounter::default();
    match serde_json::to_writer(&mut counter, record) {
        Ok(()) => counter.0,
        Err(_) => 0,
    }
}

fn for_each_shard_line(
    vault_dir: &Path,
    month: &str,
    on_line: impl FnMut(&str),
) -> io::Result<()> {
    match read_transcript_lines_checked(&month_shard_path(vault_dir, month), true, on_line) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Every record that still decodes, plus the first decode or parse failure if the shard is damaged.
fn salvage_month_shard(vault_dir: &Path, month: &str) -> (Vec<VaultSessionRecord>, Option<io::Error>) {
    let mut records = Vec::new();
    let mut bad_line: Option<io::Error> = None;
    let read = for_each_shard_line(vault_dir, month, |line| {
        match serde_json::from_str::<VaultSessionRecord>(line) {
            Ok(rec) => records.push(rec),
            Err(e) => {
                bad_line.get_or_insert_with(|| io::Error::new(io::ErrorKind::InvalidData, e));
            }
        }
    });
    (records, read.err().or(bad_line))
}

/// Reads a shard that is about to be rewritten. A damaged shard is moved aside first, and whatever
/// still decodes is carried over; the returned path is where the damaged original now lives.
fn read_month_shard_for_merge(
    vault_dir: &Path,
    month: &str,
) -> io::Result<(Vec<VaultSessionRecord>, Option<PathBuf>)> {
    let (salvaged, damage) = salvage_month_shard(vault_dir, month);
    let Some(err) = damage else { return Ok((salvaged, None)); };
    if !matches!(err.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) {
        return Err(err);
    }
    let quarantined = quarantine_corrupt_file(&month_shard_path(vault_dir, month))?;
    tracing::warn!(month, salvaged = salvaged.len(), "vault month shard was corrupt; quarantined it: {err}");
    Ok((salvaged, Some(quarantined)))
}

/// Serializes records one at a time, so compressing a month needs no second, full JSONL copy of it.
struct JsonlReader<'a> {
    records: std::vec::IntoIter<&'a VaultSessionRecord>,
    buf: Vec<u8>,
    pos: usize,
    /// ruzstd panics on source errors, so a failure ends the stream and the caller must check this.
    err: Option<serde_json::Error>,
}

impl Read for JsonlReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.buf.len() {
            if self.err.is_some() {
                return Ok(0);
            }
            let Some(record) = self.records.next() else {
                return Ok(0);
            };
            self.buf.clear();
            self.pos = 0;
            if let Err(e) = serde_json::to_writer(&mut self.buf, record) {
                self.buf.clear();
                self.err = Some(e);
                return Ok(0);
            }
            self.buf.push(b'\n');
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn write_month_shard(
    vault_dir: &Path,
    month: &str,
    sessions: &BTreeMap<String, VaultSessionRecord>,
) -> io::Result<u64> {
    ensure_private_dir(&months_dir(vault_dir))?;
    if sessions.is_empty() {
        return Ok(0);
    }

    let mut ordered: Vec<&VaultSessionRecord> = sessions.values().collect();
    ordered.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.session_key.cmp(&b.session_key))
    });

    let mut source = JsonlReader {
        records: ordered.into_iter(),
        buf: Vec::new(),
        pos: 0,
        err: None,
    };
    let mut compressed = Vec::new();
    compress(&mut source, &mut compressed, CompressionLevel::Fastest);
    if let Some(e) = source.err {
        return Err(io::Error::new(io::ErrorKind::InvalidData, e));
    }
    let len = compressed.len() as u64;
    atomic_write_private(&month_shard_path(vault_dir, month), &compressed)?;
    Ok(len)
}

// ============================================================================
// Text Cleaning & Secret Redaction
// ============================================================================

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// `(gate, [(prefix, min_tail_len)])`: every prefix in a group contains its gate, so one failed
/// gate scan rules out the whole group.
const SECRET_PREFIX_GROUPS: &[(&str, &[(&str, usize)])] = &[
    ("sk-", &[("sk-ant-", 20), ("sk-proj-", 20), ("sk-", 24)]),
    ("AIza", &[("AIza", 28)]),
    ("gh", &[("ghp_", 24), ("gho_", 24), ("ghu_", 24), ("ghs_", 24)]),
    ("github_pat_", &[("github_pat_", 24)]),
    ("xox", &[("xoxb-", 18), ("xoxp-", 18), ("xoxa-", 18), ("xoxr-", 18)]),
];

#[optimize(speed)]
fn redact_prefix_tokens<'a>(
    input: Cow<'a, str>,
    prefix: &str,
    min_tail_len: usize,
    hits: &mut u64,
) -> Cow<'a, str> {
    if !input.contains(prefix) {
        return input;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = input[i..].find(prefix) {
            let start = i + rel;
            let tail_start = start + prefix.len();
            let mut end = tail_start;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            if end - tail_start >= min_tail_len {
                out.push_str(&input[i..start]);
                out.push_str("[REDACTED_SECRET]");
                *hits += 1;
                i = end;
            } else {
                out.push_str(&input[i..tail_start]);
                i = tail_start;
            }
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    Cow::Owned(out)
}

fn redact_pem_blocks<'a>(input: Cow<'a, str>, hits: &mut u64) -> Cow<'a, str> {
    if !input.contains("PRIVATE KEY-----") {
        return input;
    }
    let mut s = input.into_owned();
    while let Some(start) = s.find("-----BEGIN ") {
        let Some(header_end_rel) = s[start..].find("PRIVATE KEY-----") else {
            break;
        };
        let search_end_from = start + header_end_rel + "PRIVATE KEY-----".len();
        if let Some(end_rel) = s[search_end_from..].find("-----END ") {
            let end_tag_start = search_end_from + end_rel;
            let end_pos = s[end_tag_start..]
                .find("-----")
                .and_then(|_| {
                    let after_prefix = end_tag_start + "-----END ".len();
                    s[after_prefix..].find("-----").map(|k| after_prefix + k + 5)
                })
                .unwrap_or(s.len());
            s.replace_range(start..end_pos, "[REDACTED_PRIVATE_KEY]");
            *hits += 1;
        } else {
            break;
        }
    }
    Cow::Owned(s)
}

fn redact_bearer_tokens<'a>(input: Cow<'a, str>, hits: &mut u64) -> Cow<'a, str> {
    if !input.contains("Bearer ") {
        return input;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = input[i..].find("Bearer ") {
            let start = i + rel;
            let tok_start = start + "Bearer ".len();
            let mut end = tok_start;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            if end - tok_start >= 24 {
                out.push_str(&input[i..tok_start]);
                out.push_str("[REDACTED_TOKEN]");
                *hits += 1;
                i = end;
            } else {
                out.push_str(&input[i..tok_start]);
                i = tok_start;
            }
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    Cow::Owned(out)
}

fn redact_telegram_bot_tokens<'a>(input: Cow<'a, str>, hits: &mut u64) -> Cow<'a, str> {
    if !input.contains(":AA") {
        return input;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = input[i..].find(":AA") {
            let colon = i + rel;
            // Scan backwards for 7..=12 ASCII digits
            let mut digits_start = colon;
            while digits_start > i && bytes[digits_start - 1].is_ascii_digit() {
                digits_start -= 1;
            }
            let digit_len = colon - digits_start;
            let mut end = colon + 3;
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            let tail_len = end - (colon + 1);
            if (7..=12).contains(&digit_len) && tail_len >= 28 {
                out.push_str(&input[i..digits_start]);
                out.push_str("[REDACTED_BOT_TOKEN]");
                *hits += 1;
                i = end;
            } else {
                out.push_str(&input[i..colon + 3]);
                i = colon + 3;
            }
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    Cow::Owned(out)
}

fn redact_aws_keys<'a>(input: Cow<'a, str>, hits: &mut u64) -> Cow<'a, str> {
    if !input.contains("AKIA") {
        return input;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = input[i..].find("AKIA") {
            let start = i + rel;
            let end = (start + 20).min(bytes.len());
            let tail = &bytes[start + 4..end];
            let valid_len = tail.len() == 16
                && tail
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            let boundary_ok =
                end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if valid_len && boundary_ok {
                out.push_str(&input[i..start]);
                out.push_str("[REDACTED_AWS_KEY]");
                *hits += 1;
                i = end;
            } else {
                out.push_str(&input[i..start + 4]);
                i = start + 4;
            }
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    Cow::Owned(out)
}

fn strip_inline_base64_data_uris(input: Cow<'_, str>) -> Cow<'_, str> {
    if !input.contains(";base64,") {
        return input;
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len().min(4096));
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(rel) = input[i..].find("data:") {
            let start = i + rel;
            let mut search_window_end = (start + 64).min(bytes.len());
            while search_window_end > start && !input.is_char_boundary(search_window_end) {
                search_window_end -= 1;
            }
            if let Some(b64_rel) = input[start..search_window_end].find(";base64,") {
                let b64_start = start + b64_rel + ";base64,".len();
                let mut end = b64_start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'+' | b'/' | b'=' | b'-' | b'_'))
                {
                    end += 1;
                }
                if end - b64_start >= 128 {
                    out.push_str(&input[i..start]);
                    out.push_str("[BASE64_MEDIA_OMITTED]");
                    i = end;
                    continue;
                }
            }
            out.push_str(&input[i..start + 5]);
            i = start + 5;
        } else {
            out.push_str(&input[i..]);
            break;
        }
    }
    Cow::Owned(out)
}

pub fn redact_secrets_in_text(raw: &str) -> (String, u64) {
    let (cleaned, hits) = redact_secrets_cow(Cow::Borrowed(raw));
    (cleaned.into_owned(), hits)
}

fn redact_secrets_cow(raw: Cow<'_, str>) -> (Cow<'_, str>, u64) {
    let mut hits = 0u64;
    let mut s = strip_inline_base64_data_uris(raw);
    s = redact_pem_blocks(s, &mut hits);
    for (gate, rules) in SECRET_PREFIX_GROUPS {
        if !s.contains(*gate) {
            continue;
        }
        for (prefix, min_tail) in *rules {
            s = redact_prefix_tokens(s, prefix, *min_tail, &mut hits);
        }
    }
    s = redact_aws_keys(s, &mut hits);
    s = redact_bearer_tokens(s, &mut hits);
    s = redact_telegram_bot_tokens(s, &mut hits);
    (s, hits)
}

fn redact_record(record: &mut VaultSessionRecord) {
    for turn in &mut record.turns {
        turn.text = redact_secrets_in_text(&turn.text).0;
    }
}

fn sanitize_turn_text(raw: &str, redact_secrets: bool) -> Option<(String, u64)> {
    let mut s = crate::sessions::compose_hangul(raw.trim());
    if s.is_empty() {
        return None;
    }
    let (cleaned, hits) = if redact_secrets {
        redact_secrets_cow(Cow::Owned(s))
    } else {
        (strip_inline_base64_data_uris(Cow::Owned(s)), 0)
    };
    s = cleaned.into_owned();

    if s.len() > MAX_TURN_CHARS
        && let Some((cut, _)) = s.char_indices().nth(MAX_TURN_CHARS)
    {
        let truncated = &s[..cut];
        let omitted_kb = (s.len() - cut) / 1024;
        s = format!(
            "{}\n\n[...truncated ~{} KB oversized block for Personal AI Vault...]",
            truncated.trim_end(),
            omitted_kb.max(1)
        );
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == s.len() {
        Some((s, hits))
    } else {
        Some((trimmed.to_owned(), hits))
    }
}

fn extract_project_basename(cwd: &str) -> Option<String> {
    let trimmed = cwd.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .map(crate::sessions::compose_hangul)?;
    let base = base.trim();
    if base.is_empty() || base == "Users" || base == "home" {
        None
    } else {
        Some(base.chars().take(64).collect())
    }
}

fn preview_text(text: &str) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = one_line.chars();
    let snippet: String = chars.by_ref().take(MAX_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        format!("{snippet}…")
    } else {
        snippet
    }
}

fn redact_preview(text: &str) -> String {
    let (mut clean, _) = redact_secrets_in_text(text);
    // A legacy preview may end before a key reaches the detector's minimum length.
    if let Some(prefix) = clean.strip_suffix('…') {
        if let Some(start) = prefix.rfind("-----BEGIN ")
            && prefix[start..].contains("PRIVATE KEY-----")
        {
            clean.replace_range(start.., "[REDACTED_PRIVATE_KEY]…");
            return clean;
        }
        let start = prefix.rfind(' ').map_or(0, |i| i + 1);
        let last = &prefix[start..];
        if SECRET_PREFIX_GROUPS.iter().any(|(_, rules)| rules.iter().any(|(p, _)| last.contains(p)))
            || last.contains("AKIA") || last.contains(":AA") || prefix[..start].ends_with("Bearer ")
        {
            clean.replace_range(start.., "[REDACTED_SECRET]…");
        }
    }
    clean
}

fn push_unique_tool(tools: &mut Vec<String>, name: &str) {
    let cleaned = name.trim();
    if cleaned.is_empty() || tools.len() >= MAX_TOOLS_PER_TURN {
        return;
    }
    if !tools.iter().any(|t| t == cleaned) {
        tools.push(cleaned.chars().take(48).collect());
    }
}

// ============================================================================
// Per-Provider Clean Transcript Extractors (User + Assistant + Metadata)
// ============================================================================

struct ExtractedSession {
    record: VaultSessionRecord,
    raw_bytes: u64,
    redactions: u64,
    source_path: String,
}

// Transcript rows are classified by their parsed `type` fields, never by searching the raw line: people
// paste transcripts, tool names, and JSON into chats. The types below stream over a row and drop
// everything they do not name (tool output, arguments, thinking, usage) without allocating it, and an
// unexpected JSON type yields "absent" instead of failing the row.

/// Visitor methods for JSON values that carry nothing we want.
macro_rules! skip_json {
    (scalars => $empty:expr) => {
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any JSON value") }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok($empty) }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok($empty) }
    };
    (string => $empty:expr) => {
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok($empty) }
    };
    (seq => $empty:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($empty)
        }
    };
    (map => $empty:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($empty)
        }
    };
}

/// A JSON string, borrowed from the line when it has no escapes.
#[derive(Default)]
struct LazyStr<'a>(Option<Cow<'a, str>>);

impl LazyStr<'_> {
    fn get(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for LazyStr<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(PhantomData<&'a str>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = LazyStr<'a>;
            skip_json!(scalars => LazyStr(None));
            skip_json!(seq => LazyStr(None));
            skip_json!(map => LazyStr(None));
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Self::Value, E> {
                Ok(LazyStr(Some(Cow::Borrowed(s))))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(LazyStr(Some(Cow::Owned(s.to_owned()))))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

/// A JSON object decoded as `T`.
struct LazyObj<T>(Option<T>);

impl<T> Default for LazyObj<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for LazyObj<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = LazyObj<T>;
            skip_json!(scalars => LazyObj(None));
            skip_json!(string => LazyObj(None));
            skip_json!(seq => LazyObj(None));
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(|v| LazyObj(Some(v)))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

/// A JSON array of objects; elements of another type keep their place as `LazyObj(None)`.
struct LazySeq<T>(Vec<LazyObj<T>>);

impl<T> Default for LazySeq<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for LazySeq<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = LazySeq<T>;
            skip_json!(scalars => LazySeq::default());
            skip_json!(string => LazySeq::default());
            skip_json!(map => LazySeq::default());
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(LazySeq(items))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

/// Message content: a plain string or an array of typed blocks.
#[derive(Default)]
enum LazyContent<'a> {
    Text(Cow<'a, str>),
    Blocks(Vec<LazyObj<ContentBlock<'a>>>),
    #[default]
    Other,
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(borrow, default)]
    id: LazyStr<'a>,
    #[serde(rename = "type", borrow, default)]
    kind: LazyStr<'a>,
    #[serde(borrow, default)]
    text: LazyStr<'a>,
    #[serde(borrow, default)]
    name: LazyStr<'a>,
}

impl<'de: 'a, 'a> Deserialize<'de> for LazyContent<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(PhantomData<&'a str>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = LazyContent<'a>;
            skip_json!(scalars => LazyContent::Other);
            skip_json!(map => LazyContent::Other);
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Self::Value, E> {
                Ok(LazyContent::Text(Cow::Borrowed(s)))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(LazyContent::Text(Cow::Owned(s.to_owned())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element()? {
                    blocks.push(block);
                }
                Ok(LazyContent::Blocks(blocks))
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

impl<'a> LazyContent<'a> {
    fn blocks(&self) -> impl Iterator<Item = &ContentBlock<'a>> {
        let blocks: &[LazyObj<ContentBlock<'a>>] = match self {
            Self::Blocks(blocks) => blocks,
            _ => &[],
        };
        blocks.iter().filter_map(|b| b.0.as_ref())
    }

    /// Text of the string content or of every block whose type passes `accept`, cleaned and joined.
    fn joined_text(
        &self,
        accept: impl Fn(&str) -> bool,
        clean: impl Fn(&str) -> Option<String>,
        separator: &str,
    ) -> Option<String> {
        if let Self::Text(s) = self {
            return clean(s);
        }
        let parts: Vec<String> = self
            .blocks()
            .filter(|b| accept(b.kind.get().unwrap_or("")))
            .filter_map(|b| b.text.get().and_then(&clean))
            .collect();
        (!parts.is_empty()).then(|| parts.join(separator))
    }

    /// What the person typed, without injected markup or tool output.
    fn user_text(&self, accept: impl Fn(&str) -> bool) -> Option<String> {
        self.joined_text(accept, clean_human_text, "\n")
    }

    fn assistant_text(&self, accept: impl Fn(&str) -> bool) -> Option<String> {
        let trimmed = |s: &str| Some(s.trim()).filter(|t| !t.is_empty()).map(str::to_owned);
        self.joined_text(accept, trimmed, "\n\n")
    }
}

/// Codex and Antigravity user content uses several text block types; only these are not the user's words.
fn is_user_text_block(kind: &str) -> bool {
    !matches!(kind, "tool_use" | "tool_result" | "thinking")
}

#[derive(Deserialize)]
struct ClaudeRow<'a> {
    #[serde(borrow, default)]
    uuid: LazyStr<'a>,
    #[serde(rename = "type", borrow, default)]
    kind: LazyStr<'a>,
    #[serde(rename = "sessionId", borrow, default)]
    session_id: LazyStr<'a>,
    #[serde(borrow, default)]
    cwd: LazyStr<'a>,
    #[serde(borrow, default)]
    timestamp: LazyStr<'a>,
    #[serde(rename = "isSidechain", default)]
    is_sidechain: Option<Value>,
    #[serde(rename = "isMeta", default)]
    is_meta: Option<Value>,
    #[serde(rename = "isCompactSummary", default)]
    is_compact_summary: Option<Value>,
    #[serde(borrow, default)]
    message: LazyObj<ClaudeMessage<'a>>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(borrow, default)]
    id: LazyStr<'a>,
    #[serde(borrow, default)]
    model: LazyStr<'a>,
    #[serde(borrow, default)]
    content: LazyContent<'a>,
}

#[derive(Deserialize)]
struct CodexRow<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LazyStr<'a>,
    #[serde(borrow, default)]
    timestamp: LazyStr<'a>,
    #[serde(borrow, default)]
    payload: LazyObj<CodexPayload<'a>>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(borrow, default)]
    call_id: LazyStr<'a>,
    #[serde(rename = "type", borrow, default)]
    kind: LazyStr<'a>,
    #[serde(borrow, default)]
    id: LazyStr<'a>,
    #[serde(borrow, default)]
    session_id: LazyStr<'a>,
    #[serde(borrow, default)]
    cwd: LazyStr<'a>,
    #[serde(borrow, default)]
    originator: LazyStr<'a>,
    #[serde(borrow, default)]
    thread_source: LazyStr<'a>,
    #[serde(default)]
    source: Option<Value>,
    #[serde(borrow, default)]
    model: LazyStr<'a>,
    #[serde(borrow, default)]
    role: LazyStr<'a>,
    #[serde(borrow, default)]
    name: LazyStr<'a>,
    #[serde(borrow, default)]
    message: LazyStr<'a>,
    #[serde(borrow, default)]
    content: LazyContent<'a>,
    #[serde(borrow, default)]
    thread_settings: LazyObj<CodexThreadSettings<'a>>,
}

impl CodexPayload<'_> {
    fn is_headless(&self) -> bool {
        codex_payload_is_headless(&serde_json::json!({
            "source": self.source,
            "originator": self.originator.get(),
            "thread_source": self.thread_source.get(),
        }))
    }
}

#[derive(Deserialize)]
struct CodexThreadSettings<'a> {
    #[serde(borrow, default)]
    model: LazyStr<'a>,
}

#[derive(Deserialize)]
struct AntigravityRow<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LazyStr<'a>,
    #[serde(borrow, default)]
    source: LazyStr<'a>,
    #[serde(borrow, default)]
    created_at: LazyStr<'a>,
    #[serde(borrow, default)]
    model: LazyStr<'a>,
    #[serde(borrow, default)]
    content: LazyContent<'a>,
    #[serde(borrow, default)]
    tool_calls: LazySeq<AntigravityToolCall<'a>>,
}

#[derive(Deserialize)]
struct AntigravityToolCall<'a> {
    #[serde(borrow, default)]
    name: LazyStr<'a>,
    #[serde(borrow, default)]
    function: LazyObj<AntigravityFunction<'a>>,
}

#[derive(Deserialize)]
struct AntigravityFunction<'a> {
    #[serde(borrow, default)]
    name: LazyStr<'a>,
}

fn extract_claude_vault_session(
    file: &DiscoveredFile,
    redact_secrets: bool,
) -> io::Result<Option<ExtractedSession>> {
    let fallback_ts = DateTime::<Utc>::from(file.stamp.modified);
    let mut is_subagent = file.path.components().any(|c| c.as_os_str() == "subagents");
    if is_subagent {
        return Ok(None);
    }
    let mut saw_main = false;
    let mut saw_sidechain = false;
    let mut session_id: Option<String> = None;
    let mut project: Option<String> = None;
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<VaultTurn> = Vec::new();
    let mut pending_tools: Vec<String> = Vec::new();
    let mut last_asst_msg_id: Option<String> = None;
    let mut seen_users = HashSet::new();
    let mut seen_calls = HashSet::new();
    let mut total_tool_calls = 0u32;
    let mut redactions = 0u64;

    read_transcript_lines_checked(&file.path, false, |line| {
        // Only a prefilter: every row that matters contains one of these. The parsed type decides.
        if !line.contains("\"user\"") && !line.contains("\"assistant\"") && !line.contains("\"attachment\"") {
            return;
        }
        let Ok(row) = serde_json::from_str::<ClaudeRow<'_>>(line) else {
            return;
        };
        let kind = row.kind.get().unwrap_or("");
        let queued = if kind == "attachment" {
            serde_json::from_str::<Value>(line).ok().as_ref().and_then(crate::sessions::queued_prompt)
        } else {
            None
        };
        if !matches!(kind, "user" | "assistant") && queued.is_none() {
            return;
        }
        if session_id.is_none()
            && let Some(sid) = row.session_id.get()
            && !sid.is_empty()
        {
            session_id = Some(sid.to_owned());
        }
        if project.is_none()
            && let Some(cwd) = row.cwd.get()
        {
            project = extract_project_basename(cwd);
        }
        let sidechain = row.is_sidechain.as_ref().and_then(Value::as_bool) == Some(true);
        let is_meta = row.is_meta.as_ref().and_then(Value::as_bool) == Some(true);
        if sidechain {
            saw_sidechain = true;
            return;
        }
        if is_meta {
            return;
        }
        saw_main = true;
        if row.is_compact_summary.as_ref().and_then(Value::as_bool) == Some(true) {
            return;
        }

        let ts = row
            .timestamp
            .get()
            .and_then(parse_rfc3339_utc)
            .unwrap_or(fallback_ts);
        if kind != "assistant" {
            // Tool results also arrive as user rows; their blocks are skipped, any typed text beside them is kept.
            if let Some(clean) = queued.or_else(|| row.message.0.as_ref()?.content.user_text(|k| k == "text"))
                && let Some((text, hits)) = sanitize_turn_text(&clean, redact_secrets)
            {
                if row.uuid.get().is_some_and(|id| !id.is_empty() && !seen_users.insert(id.to_owned())) {
                    return;
                }
                last_asst_msg_id = None;
                pending_tools.clear();
                redactions += hits;
                turns.push(VaultTurn {
                    role: "user".into(),
                    ts,
                    text,
                    model: None,
                    tools: Vec::new(),
                });
            }
        } else if let Some(msg) = &row.message.0 {
            let model = msg
                .model
                .get()
                .filter(|m| !m.starts_with('<') && !m.is_empty())
                .map(clean_model_name);
            if let Some(ref m) = model {
                models_set.insert(m.clone());
            }
            let msg_id = msg.id.get().map(str::to_owned);
            for tool in msg.content.blocks().filter(|b| b.kind.get() == Some("tool_use")) {
                if tool.id.get().is_some_and(|id| !id.is_empty() && !seen_calls.insert(id.to_owned())) {
                    continue;
                }
                total_tool_calls += 1;
                if let Some(name) = tool.name.get() {
                    push_unique_tool(&mut pending_tools, name);
                }
            }

            if let Some(rt) = msg.content.assistant_text(|k| k == "text")
                && let Some((text, hits)) = sanitize_turn_text(&rt, redact_secrets)
            {
                let same_msg = msg_id.is_some() && msg_id == last_asst_msg_id;
                if same_msg
                    && let Some(last) = turns.last_mut()
                    && last.role == "assistant"
                {
                    if !last.text.ends_with(&text) {
                        last.text.push_str("\n\n");
                        last.text.push_str(&text);
                        redactions += hits;
                    }
                    for t in pending_tools.drain(..) {
                        push_unique_tool(&mut last.tools, &t);
                    }
                    if last.model.is_none() {
                        last.model = model;
                    }
                } else {
                    let attached_tools = std::mem::take(&mut pending_tools);
                    redactions += hits;
                    turns.push(VaultTurn {
                        role: "assistant".into(),
                        ts,
                        text,
                        model,
                        tools: attached_tools,
                    });
                    last_asst_msg_id = msg_id;
                }
            } else if !pending_tools.is_empty()
                && msg_id.is_some()
                && msg_id == last_asst_msg_id
                && let Some(last) = turns.last_mut()
                && last.role == "assistant"
            {
                for t in pending_tools.drain(..) {
                    push_unique_tool(&mut last.tools, &t);
                }
            }
        }
    })?;

    if saw_sidechain && !saw_main {
        is_subagent = true;
    }
    if is_subagent {
        return Ok(None);
    }

    let sid = session_id.unwrap_or_else(|| {
        file.path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_owned()
    });
    Ok(finalize_session(
        transcript_key("claude", &file.path).unwrap_or_else(|| format!("claude:{sid}")),
        ProviderKind::Claude,
        project,
        models_set,
        turns,
        total_tool_calls,
        file.stamp.len,
        redactions,
        &file.path,
    ))
}

fn extract_codex_vault_session(
    file: &DiscoveredFile,
    redact_secrets: bool,
) -> io::Result<Option<ExtractedSession>> {
    let fallback_ts = DateTime::<Utc>::from(file.stamp.modified);
    let mut is_subagent = false;
    let mut session_id: Option<String> = None;
    let mut project: Option<String> = None;
    let mut cur_model: Option<String> = None;
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<VaultTurn> = Vec::new();
    let mut pending_tools: Vec<String> = Vec::new();
    let mut total_tool_calls = 0u32;
    let mut redactions = 0u64;
    let mut last_user = None;
    let mut last_assistant = None;
    let mut seen_calls = HashSet::new();
    let mut cards = CodexCards::default();

    read_transcript_lines_checked(&file.path, file.is_zst, |line| {
        // The session is already rejected; keep reading only so a damaged file is still reported.
        if is_subagent {
            return;
        }
        let Ok(row) = serde_json::from_str::<CodexRow<'_>>(line) else {
            return;
        };
        let top_type = row.kind.get().unwrap_or("");
        let payload = match row.payload.0 {
            Some(payload) => payload,
            // Early rollouts wrote metadata fields directly on the row.
            None if matches!(top_type, "session_meta" | "turn_context") => {
                match serde_json::from_str::<CodexPayload<'_>>(line) {
                    Ok(payload) => payload,
                    Err(_) => return,
                }
            }
            None => return,
        };
        let payload_type = payload.kind.get().unwrap_or("");
        let ts = row
            .timestamp
            .get()
            .and_then(parse_rfc3339_utc)
            .unwrap_or(fallback_ts);

        match top_type {
            "session_meta" => {
                if session_id.is_none() {
                    session_id = payload
                        .id
                        .get()
                        .or_else(|| payload.session_id.get())
                        .map(str::to_owned);
                }
                if project.is_none()
                    && let Some(cwd) = payload.cwd.get()
                {
                    project = extract_project_basename(cwd);
                }
                is_subagent |= payload.is_headless();
                if is_subagent {
                    turns = Vec::new();
                }
            }
            "turn_context" => {
                if let Some(m) = payload.model.get() {
                    let clean = clean_model_name(m);
                    models_set.insert(clean.clone());
                    cur_model = Some(clean);
                }
            }
            "event_msg" if payload_type == "thread_settings_applied" => {
                if let Some(m) = payload.thread_settings.0.as_ref().and_then(|s| s.model.get()) {
                    let clean = clean_model_name(m);
                    models_set.insert(clean.clone());
                    cur_model = Some(clean);
                }
            }
            "response_item"
                if matches!(
                    payload_type,
                    "custom_tool_call" | "function_call" | "local_shell_call" | "web_search_call" | "mcp_tool_call"
                ) =>
            {
                if payload.call_id.get().is_some_and(|id| !id.is_empty() && !seen_calls.insert(id.to_owned())) {
                    return;
                }
                total_tool_calls += 1;
                let name = payload.name.get().filter(|n| !n.trim().is_empty());
                let fallback = match payload_type {
                    "local_shell_call" => "shell",
                    "web_search_call" => "web_search",
                    _ => "",
                };
                push_unique_tool(&mut pending_tools, name.unwrap_or(fallback));
                last_assistant = None;
                if payload_type == "function_call"
                    && matches!(name, Some("request_user_input" | "request_user_input_async" | "send_message_to_user_async"))
                    && let Ok(row) = serde_json::from_str::<Value>(line)
                    && let Some(raw) = row.get("payload").and_then(|p| cards.observe_call(p))
                    && let Some((text, hits)) = sanitize_turn_text(&raw, redact_secrets)
                {
                    last_user = None;
                    redactions += hits;
                    turns.push(VaultTurn {
                        role: "assistant".into(), ts, text, model: cur_model.clone(),
                        tools: std::mem::take(&mut pending_tools),
                    });
                }
            }
            "response_item" | "event_msg" => {
                let user = match (top_type, payload_type, payload.role.get()) {
                    ("response_item", "function_call_output", _) if cards.contains(payload.call_id.get()) =>
                        serde_json::from_str::<Value>(line).ok().and_then(|v| cards.reply(v.get("payload")?, true)),
                    ("response_item", "message", Some("user")) =>
                        payload.content.joined_text(is_user_text_block, |s| codex_user_piece(s, true), "\n"),
                    ("event_msg", "user_message", _) => payload.message.get().and_then(|s| codex_user_piece(s, true)),
                    _ => None,
                };
                if let Some(user) = user {
                    last_user = codex_prompt(last_user.take(), top_type == "event_msg", user);
                    if let Some((_, clean)) = &last_user
                        && let Some((text, hits)) = sanitize_turn_text(clean, redact_secrets)
                    {
                        last_assistant = None;
                        pending_tools.clear();
                        redactions += hits;
                        turns.push(VaultTurn {
                            role: "user".into(),
                            ts,
                            text,
                            model: None,
                            tools: Vec::new(),
                        });
                    }
                }
                let assistant = match (top_type, payload_type, payload.role.get()) {
                    ("response_item", "message", Some("assistant")) =>
                        payload.content.assistant_text(|k| matches!(k, "output_text" | "text")),
                    ("event_msg", "agent_message", _) => payload.message.get().map(|s| s.trim().to_owned()),
                    _ => None,
                };
                let Some(raw) = assistant else { return };
                last_user = None;
                last_assistant = codex_prompt(last_assistant.take(), top_type == "event_msg", raw);
                if let Some((_, raw)) = &last_assistant
                    && let Some((text, hits)) = sanitize_turn_text(raw, redact_secrets)
                {
                    let attached_tools = std::mem::take(&mut pending_tools);
                    redactions += hits;
                    turns.push(VaultTurn {
                        role: "assistant".into(),
                        ts,
                        text,
                        model: cur_model.clone(),
                        tools: attached_tools,
                    });
                }
            }
            _ => {}
        }
    })?;

    if is_subagent {
        return Ok(None);
    }

    let raw_stem = file
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .trim_end_matches(".zst")
        .trim_end_matches(".jsonl")
        .to_owned();
    let sid = session_id.unwrap_or(raw_stem);

    Ok(finalize_session(
        transcript_key("codex", &file.path).unwrap_or_else(|| format!("codex:{sid}")),
        ProviderKind::Codex,
        project,
        models_set,
        turns,
        total_tool_calls,
        file.stamp.len,
        redactions,
        &file.path,
    ))
}

fn extract_antigravity_vault_session(
    file: &DiscoveredFile,
    redact_secrets: bool,
) -> io::Result<Option<ExtractedSession>> {
    let fallback_ts = DateTime::<Utc>::from(file.stamp.modified);
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut turns: Vec<VaultTurn> = Vec::new();
    let mut pending_tools: Vec<String> = Vec::new();
    let mut total_tool_calls = 0u32;
    let mut redactions = 0u64;

    read_transcript_lines_checked(&file.path, false, |line| {
        // Only a prefilter: the parsed type below decides.
        if !line.contains("\"USER_INPUT\"") && !line.contains("\"PLANNER_RESPONSE\"") {
            return;
        }
        let Ok(row) = serde_json::from_str::<AntigravityRow<'_>>(line) else {
            return;
        };
        let kind = row.kind.get().unwrap_or("");
        let ts = row
            .created_at
            .get()
            .and_then(parse_rfc3339_utc)
            .unwrap_or(fallback_ts);

        if kind == "USER_INPUT" {
            let injected = row.source.get().is_some_and(|src| src != "USER_EXPLICIT");
            if !injected
                && let Some(clean) = row.content.user_text(is_user_text_block)
                && let Some((text, hits)) = sanitize_turn_text(&clean, redact_secrets)
            {
                pending_tools.clear();
                redactions += hits;
                turns.push(VaultTurn {
                    role: "user".into(),
                    ts,
                    text,
                    model: None,
                    tools: Vec::new(),
                });
            }
        } else if kind == "PLANNER_RESPONSE" {
            let model = row
                .model
                .get()
                .filter(|m| !m.is_empty())
                .map(clean_model_name);
            if let Some(ref m) = model {
                models_set.insert(m.clone());
            }
            total_tool_calls += row.tool_calls.0.len() as u32;
            for call in row.tool_calls.0.iter().filter_map(|c| c.0.as_ref()) {
                let nested = || call.function.0.as_ref().and_then(|f| f.name.get());
                if let Some(name) = call.name.get().or_else(nested) {
                    push_unique_tool(&mut pending_tools, name);
                }
            }
            if let LazyContent::Text(raw) = &row.content
                && let Some((text, hits)) = sanitize_turn_text(raw, redact_secrets)
            {
                let attached_tools = std::mem::take(&mut pending_tools);
                redactions += hits;
                turns.push(VaultTurn {
                    role: "assistant".into(),
                    ts,
                    text,
                    model,
                    tools: attached_tools,
                });
            }
        }
    })?;

    let conv_id = file
        .path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or("unknown");

    Ok(finalize_session(
        format!("antigravity:{conv_id}"),
        ProviderKind::Antigravity,
        None,
        models_set,
        turns,
        total_tool_calls,
        file.stamp.len,
        redactions,
        &file.path,
    ))
}

#[allow(clippy::too_many_arguments)]
fn finalize_session(
    session_key: String,
    provider: ProviderKind,
    project: Option<String>,
    models_set: BTreeSet<String>,
    turns: Vec<VaultTurn>,
    tool_calls: u32,
    raw_bytes: u64,
    redactions: u64,
    source_path: &Path,
) -> Option<ExtractedSession> {
    let user_turns = turns.iter().filter(|t| t.role == "user").count() as u32;
    let assistant_turns = turns.iter().filter(|t| t.role == "assistant").count() as u32;
    if user_turns == 0 {
        return None;
    }
    let started_at = turns.first()?.ts;
    let ended_at = turns.last()?.ts;
    let month = started_at
        .with_timezone(&Local)
        .format("%Y-%m")
        .to_string();

    let record = VaultSessionRecord {
        v: VAULT_SCHEMA_VERSION,
        session_key,
        provider: provider_id(provider).to_owned(),
        month,
        started_at,
        ended_at,
        project,
        models: models_set.into_iter().collect(),
        user_turns,
        assistant_turns,
        tool_calls,
        turns,
    };

    Some(ExtractedSession {
        record,
        raw_bytes,
        redactions,
        source_path: source_path.to_string_lossy().into_owned(),
    })
}

fn extract_discovered_file(
    file: &DiscoveredFile,
    redact_secrets: bool,
) -> io::Result<Option<ExtractedSession>> {
    match file.provider {
        ProviderKind::Claude => extract_claude_vault_session(file, redact_secrets),
        ProviderKind::Codex => extract_codex_vault_session(file, redact_secrets),
        ProviderKind::Antigravity => extract_antigravity_vault_session(file, redact_secrets),
    }
}

// ============================================================================
// Sync, Status, Search, Session Reader, Export
// ============================================================================

pub fn sync_vault(force: bool) -> io::Result<VaultSyncResult> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let vault_dir = default_vault_dir();
    sync_vault_in(&home, &vault_dir, force)
}

fn foreign_key(meta: &VaultSessionMeta, path: &str) -> Option<String> {
    transcript_key(&meta.provider, Path::new(path)).filter(|key| key != &meta.session_key)
}

fn read_healthy_shard(vault_dir: &Path, month: &str) -> io::Result<BTreeMap<String, VaultSessionRecord>> {
    let (records, damage) = salvage_month_shard(vault_dir, month);
    match damage {
        Some(err) => Err(err),
        None => Ok(records.into_iter().map(|rec| (rec.session_key.clone(), rec)).collect()),
    }
}

/// Removes the old copies of chats that got a new month. The saved manifest must point at the new copy already.
fn finish_vault_moves(vault_dir: &Path, manifest: &mut VaultManifest, months_written: &mut HashSet<String>) {
    let sessions = &manifest.sessions;
    manifest.pending_moves.retain(|(month, key)| {
        let Some(meta) = sessions.get(key).filter(|meta| meta.month != *month) else { return false };
        match remove_moved_record(vault_dir, month, meta) {
            Ok(removed) => {
                if removed {
                    months_written.insert(month.clone());
                }
                false
            }
            Err(e) => {
                tracing::warn!(month, "vault keeps the old copy of a moved chat; will retry on the next sync: {e}");
                true
            }
        }
    });
}

fn remove_moved_record(vault_dir: &Path, month: &str, meta: &VaultSessionMeta) -> io::Result<bool> {
    if read_healthy_shard(vault_dir, &meta.month)?.get(&meta.session_key).is_none_or(|rec| {
        rec.user_turns < meta.user_turns || rec.assistant_turns < meta.assistant_turns
    }) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut old = read_healthy_shard(vault_dir, month)?;
    if old.remove(&meta.session_key).is_none() {
        return Ok(false);
    }
    if old.is_empty() {
        fs::remove_file(month_shard_path(vault_dir, month))?;
    } else {
        write_month_shard(vault_dir, month, &old)?;
    }
    Ok(true)
}

fn contains_turns(record: &VaultSessionRecord, old: &VaultSessionRecord) -> bool {
    let mut turns = record.turns.iter();
    old.turns.iter().all(|turn| turns.any(|t| t.role == turn.role && t.ts == turn.ts && t.text == turn.text))
}

/// A later timestamp (including a fallback to file mtime) is not proof of
/// completeness. Force still permits refreshing an equal-length transcript.
fn should_replace_record(next: &VaultSessionRecord, existing: &VaultSessionRecord, force: bool) -> bool {
    next.user_turns >= existing.user_turns && next.assistant_turns >= existing.assistant_turns
        && (next.turns.len() > existing.turns.len() || next.ended_at > existing.ended_at || force)
}

/// Gives an entry that older versions filled from several files back to the file it is named after.
fn repair_mixed_session(
    vault_dir: &Path,
    manifest: &mut VaultManifest,
    months_written: &mut HashSet<String>,
    mut ex: ExtractedSession,
    source_paths: Vec<String>,
) -> io::Result<()> {
    let key = ex.record.session_key.clone();
    let meta = manifest.sessions[&key].clone();
    let mut kept = Vec::new();
    let mut unsaved = Vec::new();
    for path in &meta.source_paths {
        let Some(foreign) = foreign_key(&meta, path) else { continue };
        let shard = manifest.sessions.get(&foreign).map(|saved| read_healthy_shard(vault_dir, &saved.month)).transpose()?;
        match shard.and_then(|mut shard| shard.remove(&foreign)) {
            Some(record) => kept.push(record),
            None => unsaved.push((path, foreign)),
        }
    }
    unsaved.sort_by_key(|(path, _)| Path::new(*path).file_name());

    // The month of the file itself may hold an earlier copy that the entry no longer points to.
    for month in BTreeSet::from([meta.month.clone(), ex.record.month.clone()]).into_iter().rev() {
        let mut shard = read_healthy_shard(vault_dir, &month)?;
        let Some(prior) = shard.get(&key) else { continue };
        if kept.iter().chain([&ex.record]).any(|rec| contains_turns(rec, prior)) {
            continue;
        }
        // A surviving segment may have lost its tail. Restore only a unique match.
        let mut prior = prior.clone();
        let mut clipped = kept.iter().filter(|r| r.month == month && contains_turns(&prior, r));
        let paths = if let Some(short) = clipped.next()
            && clipped.next().is_none() && !contains_turns(&prior, &ex.record)
        {
            prior.session_key.clone_from(&short.session_key);
            manifest.sessions[&short.session_key].source_paths.clone()
        } else if let Some((path, foreign)) = unsaved.pop() {
            unsaved.retain(|(_, other)| *other != foreign);
            prior.session_key = foreign;
            vec![path.clone()]
        } else if contains_turns(&prior, &ex.record)
            && !kept.iter().chain([&ex.record]).flat_map(|rec| &rec.turns).any(|turn| turn.ts == prior.ended_at)
        {
            // The file has lost its end since it was archived.
            ex.record = prior;
            ex.redactions = meta.redactions;
            continue;
        } else {
            // Neither source explains these turns. Replacing the old key would erase them.
            prior.session_key = format!("{key}:preserved:{month}");
            if let Some(saved) = shard.get(&prior.session_key) {
                if contains_turns(saved, &prior) { continue; }
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            Vec::new()
        };
        let mut saved = meta_from_record(&prior);
        saved.source_deleted = paths.is_empty();
        saved.source_paths = paths;
        saved.raw_bytes = meta.raw_bytes;
        saved.redactions = meta.redactions;
        shard.insert(prior.session_key.clone(), prior.clone());
        write_month_shard(vault_dir, &month, &shard)?;
        months_written.insert(month);
        manifest.sessions.insert(prior.session_key.clone(), saved);
        kept.push(prior);
    }

    // The next write overwrites the old record, so the index must know where its turns are by then.
    save_manifest_at(vault_dir, manifest)?;
    let mut shard = read_healthy_shard(vault_dir, &ex.record.month)?;
    let mut repaired = meta_from_record(&ex.record);
    repaired.source_paths = source_paths;
    repaired.raw_bytes = ex.raw_bytes;
    repaired.redactions = ex.redactions;
    shard.insert(key.clone(), ex.record);
    write_month_shard(vault_dir, &repaired.month, &shard)?;
    months_written.insert(repaired.month.clone());
    manifest.total_redactions = manifest.total_redactions.saturating_add(ex.redactions.saturating_sub(meta.redactions));
    if meta.month != repaired.month {
        manifest.pending_moves.push((meta.month, key.clone()));
    }
    manifest.sessions.insert(key, repaired);
    Ok(())
}

pub fn sync_vault_in(home: &Path, vault_dir: &Path, force: bool) -> io::Result<VaultSyncResult> {
    let _guard = vault_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let started = Instant::now();
    let writer = lock_vault_writer(vault_dir)?;

    let mut manifest = Arc::unwrap_or_clone(load_manifest(vault_dir, Some(&writer))?);
    recover_unindexed_months(vault_dir, &mut manifest)?;
    let mut months_written = HashSet::new();
    finish_vault_moves(vault_dir, &mut manifest, &mut months_written);
    let redact_secrets = manifest.redact_secrets;

    let mut discovered = discover_local_transcripts(home);
    let scanned_files = discovered.len();

    let existing_paths: HashSet<String> = discovered
        .iter()
        .map(|f| f.path.to_string_lossy().into_owned())
        .collect();

    let mut mixed = HashSet::new();
    let mut refresh = HashSet::new();
    for meta in manifest.sessions.values() {
        for path in &meta.source_paths {
            if let Some(foreign) = foreign_key(meta, path) {
                mixed.insert(meta.session_key.clone());
                if !manifest.sessions.contains_key(&foreign) {
                    refresh.insert(foreign);
                }
            }
        }
    }
    if !mixed.is_empty() {
        for key in &mixed {
            for path in &manifest.sessions[key].source_paths {
                if foreign_key(&manifest.sessions[key], path).is_none() {
                    manifest.source_stamps.remove(path);
                }
            }
        }
        for file in &discovered {
            if transcript_key(provider_id(file.provider), &file.path)
                .is_some_and(|key| mixed.contains(&key) || refresh.contains(&key))
            {
                manifest.source_stamps.remove(&*file.path.to_string_lossy());
            }
        }
    }

    // Determine which files need parsing (incremental stamp check unless `force`)
    let mut to_parse: Vec<DiscoveredFile> = Vec::new();
    let mut skipped_unchanged = 0usize;
    for f in discovered.drain(..) {
        let key = f.path.to_string_lossy().into_owned();
        let stamp = PersistedFileStamp::from_stamp(f.stamp);
        if !force && manifest.source_stamps.get(&key) == Some(&stamp) {
            skipped_unchanged += 1;
        } else {
            to_parse.push(f);
        }
    }

    // LPT schedule: parse largest files first across cores
    to_parse.sort_by_key(|a| std::cmp::Reverse(a.stamp.len));
    let parsed_files = to_parse.len();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8)
        .min(parsed_files.max(1));
    let next_idx = AtomicUsize::new(0);
    type ParsedFile = (String, PersistedFileStamp, io::Result<Option<ExtractedSession>>);
    let parsed_results: Mutex<Vec<ParsedFile>> = Mutex::new(Vec::with_capacity(parsed_files));

    if !to_parse.is_empty() {
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    let mut local_out = Vec::new();
                    loop {
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        if i >= to_parse.len() {
                            break;
                        }
                        let file = &to_parse[i];
                        let path_key = file.path.to_string_lossy().into_owned();
                        let stamp = PersistedFileStamp::from_stamp(file.stamp);
                        let extracted = extract_discovered_file(file, redact_secrets);
                        local_out.push((path_key, stamp, extracted));
                    }
                    if !local_out.is_empty() {
                        parsed_results
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .extend(local_out);
                    }
                });
            }
        });
    }

    let extracted_items = parsed_results.into_inner().unwrap_or_else(|e| e.into_inner());
    let previous_redactions = manifest.total_redactions;
    let mut by_key: HashMap<String, Vec<ExtractedSession>> = HashMap::new();
    let mut repairs: BTreeMap<String, Vec<ExtractedSession>> = BTreeMap::new();
    let mut dirty_months: BTreeMap<String, Vec<ExtractedSession>> = BTreeMap::new();

    for (path_key, stamp, extracted) in extracted_items {
        let maybe_session = match extracted {
            Ok(session) => {
                manifest.source_stamps.insert(path_key, stamp);
                session
            }
            // Leave unreadable files unstamped so the next pass retries them.
            Err(e) => {
                tracing::warn!("vault could not read a transcript; will retry on the next sync: {e}");
                manifest.source_stamps.remove(&path_key);
                None
            }
        };
        if let Some(mut ex) = maybe_session {
            if mixed.contains(&ex.record.session_key) {
                // Let the loop below set a damaged month aside before the repair reads it.
                let meta = &manifest.sessions[&ex.record.session_key];
                let saved = meta.source_paths.iter().filter_map(|path| manifest.sessions.get(&foreign_key(meta, path)?));
                for month in saved.map(|m| &m.month).chain([&meta.month, &ex.record.month]) {
                    dirty_months.entry(month.clone()).or_default();
                }
                repairs.entry(ex.record.session_key.clone()).or_default().push(ex);
                continue;
            }
            if let Some(meta) = manifest.sessions.get(&ex.record.session_key) {
                ex.record.month.clone_from(&meta.month);
                dirty_months.entry(meta.month.clone()).or_default().push(ex);
            } else {
                by_key.entry(ex.record.session_key.clone()).or_default().push(ex);
            }
        }
    }

    // Compare active and archived copies in one shard even if the shorter
    // copy starts in another month. For a new key prefer the fullest copy.
    for mut copies in by_key.into_values() {
        copies.sort_unstable_by_key(|ex| std::cmp::Reverse(ex.record.turns.len()));
        let month = copies[0].record.month.clone();
        let incoming = dirty_months.entry(month.clone()).or_default();
        for mut ex in copies {
            ex.record.month.clone_from(&month);
            incoming.push(ex);
        }
    }

    let mut new_sessions = 0usize;
    let mut updated_sessions = 0usize;

    for (month, incoming) in dirty_months {
        let (existing, quarantined) = read_month_shard_for_merge(vault_dir, &month)?;
        let mut shard_map: BTreeMap<String, VaultSessionRecord> = existing
            .into_iter()
            .map(|r| (r.session_key.clone(), r))
            .collect();
        // The quarantined shard is gone from its usual path, so it must be written back.
        let mut shard_changed = quarantined.is_some();

        for ex in incoming {
            let key = ex.record.session_key.clone();
            let should_write = match shard_map.get(&key) {
                None => {
                    if manifest.sessions.contains_key(&key) {
                        updated_sessions += 1;
                    } else {
                        new_sessions += 1;
                    }
                    true
                }
                Some(existing) => {
                    if should_replace_record(&ex.record, existing, force) {
                        updated_sessions += 1;
                        true
                    } else {
                        false
                    }
                }
            };

            if should_write {
                // Restore even a surviving fragment, but never let a shortened source
                // lower the index's threshold for replacing an earlier, complete export.
                if let Some(previous) = manifest.sessions.get_mut(&key)
                    && (ex.record.user_turns < previous.user_turns || ex.record.assistant_turns < previous.assistant_turns)
                {
                    if !previous.source_paths.contains(&ex.source_path) {
                        previous.source_paths.push(ex.source_path);
                    }
                    shard_map.insert(key, ex.record);
                    shard_changed = true;
                    continue;
                }
                let mut meta = meta_from_record(&ex.record);
                meta.raw_bytes = ex.raw_bytes;
                meta.redactions = ex.redactions;
                let mut added = ex.redactions;
                if let Some(previous) = manifest.sessions.get(&key) {
                    meta.raw_bytes = meta.raw_bytes.max(previous.raw_bytes);
                    meta.source_paths.clone_from(&previous.source_paths);
                    added = added.saturating_sub(previous.redactions);
                }
                if !meta.source_paths.contains(&ex.source_path) {
                    meta.source_paths.push(ex.source_path);
                }
                manifest.total_redactions = manifest.total_redactions.saturating_add(added);
                manifest.sessions.insert(key.clone(), meta);
                shard_map.insert(key, ex.record);
                shard_changed = true;
            } else if let Some(existing) = shard_map.get(&key) {
                // A transcript can move to archived_sessions without changing its turns.
                let meta = manifest
                    .sessions
                    .entry(key)
                    .or_insert_with(|| meta_from_record(existing));
                if !meta.source_paths.contains(&ex.source_path) {
                    meta.source_paths.push(ex.source_path);
                    meta.raw_bytes = meta.raw_bytes.max(ex.raw_bytes);
                }
            }
        }

        if quarantined.is_some() {
            // Records lost to corruption can be archived again wherever their transcript still exists.
            for meta in manifest.sessions.values() {
                if meta.month == month && !shard_map.contains_key(&meta.session_key) {
                    for path in &meta.source_paths {
                        manifest.source_stamps.remove(path);
                    }
                }
            }
        }

        if shard_changed {
            if let Err(e) = write_month_shard(vault_dir, &month, &shard_map) {
                // Put the damaged original back so the next pass can still salvage it.
                if let Some(original) = &quarantined {
                    let _ = fs::rename(original, month_shard_path(vault_dir, &month));
                }
                return Err(e);
            }
            months_written.insert(month);
        }
    }

    for owners in repairs.into_values() {
        let paths = owners.iter().map(|ex| ex.source_path.clone()).collect();
        let Some(ex) = owners.into_iter().reduce(|best, next| {
            if should_replace_record(&next.record, &best.record, force) { next } else { best }
        }) else { continue };
        let count = manifest.sessions.len();
        match repair_mixed_session(vault_dir, &mut manifest, &mut months_written, ex, paths) {
            Ok(()) => updated_sessions += 1,
            Err(e) => tracing::warn!("vault could not separate the files of a chat; will retry on the next sync: {e}"),
        }
        new_sessions += manifest.sessions.len() - count;
    }

    // Mark sessions whose original provider source files have been deleted/rotated away.
    // NEVER delete them from the Vault!
    for meta in manifest.sessions.values_mut() {
        if meta.source_paths.is_empty() {
            continue;
        }
        let any_alive = meta
            .source_paths
            .iter()
            .any(|p| foreign_key(meta, p).is_none() && (existing_paths.contains(p) || Path::new(p).exists()));
        meta.source_deleted = !any_alive;
    }

    // Prune stale stamps for files that no longer exist on disk (session data stays forever!)
    manifest
        .source_stamps
        .retain(|path_key, _| existing_paths.contains(path_key));

    let sync_ms = started.elapsed().as_millis() as u64;
    manifest.last_sync_at = Some(Utc::now());
    manifest.last_sync_ms = sync_ms;
    save_manifest_at(vault_dir, &manifest)?;
    if !manifest.pending_moves.is_empty() {
        finish_vault_moves(vault_dir, &mut manifest, &mut months_written);
        save_manifest_at(vault_dir, &manifest)?;
    }

    let status = build_status_response(vault_dir, &manifest);
    Ok(VaultSyncResult {
        scanned_files,
        parsed_files,
        skipped_unchanged,
        new_sessions,
        updated_sessions,
        months_written: months_written.len(),
        redactions_applied: manifest.total_redactions.saturating_sub(previous_redactions),
        sync_ms,
        status,
    })
}

pub fn get_vault_status() -> VaultStatusResponse {
    let vault_dir = default_vault_dir();
    get_vault_status_at(&vault_dir)
}

pub fn get_vault_status_at(vault_dir: &Path) -> VaultStatusResponse {
    let manifest = manifest_or_paused(vault_dir);
    build_status_response(vault_dir, &manifest)
}

pub fn update_vault_settings(
    auto_sync: Option<bool>,
    redact_secrets: Option<bool>,
    sync_interval_mins: Option<u32>,
) -> io::Result<VaultStatusResponse> {
    let vault_dir = default_vault_dir();
    update_vault_settings_at(&vault_dir, auto_sync, redact_secrets, sync_interval_mins)
}

pub fn update_vault_settings_at(
    vault_dir: &Path,
    auto_sync: Option<bool>,
    redact_secrets: Option<bool>,
    sync_interval_mins: Option<u32>,
) -> io::Result<VaultStatusResponse> {
    let _guard = vault_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let writer = lock_vault_writer(vault_dir)?;
    let mut manifest = Arc::unwrap_or_clone(load_manifest(vault_dir, Some(&writer))?);
    if let Some(v) = auto_sync {
        manifest.auto_sync = v;
    }
    if let Some(v) = redact_secrets {
        manifest.redact_secrets = v;
    }
    if let Some(mins) = sync_interval_mins {
        manifest.sync_interval_mins = mins.clamp(5, 1440);
    }
    save_manifest_at(vault_dir, &manifest)?;
    Ok(build_status_response(vault_dir, &manifest))
}

fn build_status_response(vault_dir: &Path, manifest: &VaultManifest) -> VaultStatusResponse {
    let mut total_user_turns = 0u64;
    let mut total_assistant_turns = 0u64;
    let mut total_tool_calls = 0u64;
    let mut preserved_after_deletion = 0usize;
    let mut raw_source_bytes = 0u64;
    let mut clean_uncompressed_bytes = 0u64;
    let mut min_ts: Option<DateTime<Utc>> = None;
    let mut max_ts: Option<DateTime<Utc>> = None;

    let mut by_provider: BTreeMap<&str, VaultProviderStats> = BTreeMap::new();
    let mut by_month: BTreeMap<&str, VaultMonthShardInfo> = BTreeMap::new();

    for m in manifest.sessions.values() {
        total_user_turns += m.user_turns as u64;
        total_assistant_turns += m.assistant_turns as u64;
        total_tool_calls += m.tool_calls as u64;
        if m.source_deleted {
            preserved_after_deletion += 1;
        }
        raw_source_bytes += m.raw_bytes;
        clean_uncompressed_bytes += m.clean_bytes;
        min_ts = Some(min_ts.map_or(m.started_at, |cur| cur.min(m.started_at)));
        max_ts = Some(max_ts.map_or(m.ended_at, |cur| cur.max(m.ended_at)));

        let p_entry = by_provider
            .entry(m.provider.as_str())
            .or_insert_with(|| VaultProviderStats {
                provider: m.provider.clone(),
                sessions: 0,
                user_turns: 0,
                assistant_turns: 0,
                raw_bytes: 0,
                clean_bytes: 0,
                preserved_after_deletion: 0,
            });
        p_entry.sessions += 1;
        p_entry.user_turns += m.user_turns as u64;
        p_entry.assistant_turns += m.assistant_turns as u64;
        p_entry.raw_bytes += m.raw_bytes;
        p_entry.clean_bytes += m.clean_bytes;
        if m.source_deleted {
            p_entry.preserved_after_deletion += 1;
        }

        let mo_entry = by_month
            .entry(m.month.as_str())
            .or_insert_with(|| VaultMonthShardInfo {
                month: m.month.clone(),
                sessions: 0,
                user_turns: 0,
                assistant_turns: 0,
                compressed_bytes: 0,
                clean_bytes: 0,
            });
        mo_entry.sessions += 1;
        mo_entry.user_turns += m.user_turns as u64;
        mo_entry.assistant_turns += m.assistant_turns as u64;
        mo_entry.clean_bytes += m.clean_bytes;
    }

    let mut compressed_disk_bytes = 0u64;
    for (month, info) in &mut by_month {
        let shard = month_shard_path(vault_dir, month);
        let len = fs::metadata(&shard).map(|md| md.len()).unwrap_or(0);
        info.compressed_bytes = len;
        compressed_disk_bytes += len;
    }
    // Include manifest.json overhead in total disk bytes
    let manifest_bytes = fs::metadata(manifest_path(vault_dir))
        .map(|md| md.len())
        .unwrap_or(0);
    let total_disk_bytes = compressed_disk_bytes + manifest_bytes;

    let compression_ratio = if compressed_disk_bytes > 0 && raw_source_bytes > 0 {
        (raw_source_bytes as f64 / compressed_disk_bytes as f64 * 10.0).round() / 10.0
    } else {
        0.0
    };

    let mut providers: Vec<VaultProviderStats> = by_provider.into_values().collect();
    providers.sort_by_key(|a| std::cmp::Reverse(a.sessions));

    let mut months: Vec<VaultMonthShardInfo> = by_month.into_values().collect();
    months.sort_by(|a, b| b.month.cmp(&a.month));

    let mut newest_first: Vec<&VaultSessionMeta> = manifest.sessions.values().collect();
    newest_first.sort_by_key(|a| std::cmp::Reverse(a.ended_at));
    let mut counts = HashMap::new();
    let mut recent_sessions: Vec<VaultSessionMeta> = newest_first.into_iter().filter(|&m| {
        let count = counts.entry(m.provider.as_str()).or_insert(0);
        *count += 1;
        *count <= 20
    }).cloned().collect();
    if manifest.redact_secrets {
        for meta in &mut recent_sessions {
            meta.first_prompt = redact_preview(&meta.first_prompt);
        }
    }

    VaultStatusResponse {
        vault_dir: vault_dir.to_string_lossy().into_owned(),
        auto_sync: manifest.auto_sync,
        sync_interval_mins: manifest.sync_interval_mins,
        redact_secrets: manifest.redact_secrets,
        last_sync_at: manifest.last_sync_at,
        last_sync_ms: manifest.last_sync_ms,
        total_sessions: manifest.sessions.len(),
        total_user_turns,
        total_assistant_turns,
        total_turns: total_user_turns + total_assistant_turns,
        total_tool_calls,
        preserved_after_deletion,
        total_redactions: manifest.total_redactions,
        raw_source_bytes,
        clean_uncompressed_bytes,
        compressed_disk_bytes: total_disk_bytes,
        compression_ratio,
        since: min_ts.map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string()),
        until: max_ts.map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string()),
        providers,
        months,
        recent_sessions,
    }
}

pub fn get_vault_session(session_key: &str) -> io::Result<Option<VaultSessionRecord>> {
    get_vault_session_at(&default_vault_dir(), session_key)
}

pub fn get_vault_session_at(
    vault_dir: &Path,
    session_key: &str,
) -> io::Result<Option<VaultSessionRecord>> {
    let manifest = load_manifest_shared(vault_dir)?;
    let Some(meta) = manifest.sessions.get(session_key) else {
        return Ok(None);
    };
    let quoted_key = serde_json::to_string(session_key).unwrap_or_default();
    let mut found: Option<VaultSessionRecord> = None;
    let read = for_each_shard_line(vault_dir, &meta.month, |line| {
        if found.is_none() && line.contains(&quoted_key) {
            found = serde_json::from_str::<VaultSessionRecord>(line)
                .ok()
                .filter(|r| r.session_key == session_key);
        }
    });
    // Damage elsewhere in the shard does not matter once the requested session was read.
    if found.is_none() {
        read?;
    }
    if manifest.redact_secrets && let Some(record) = &mut found {
        redact_record(record);
    }
    Ok(found)
}

/// Lowercases one char at a time. `ς` folds to `σ` because `str::to_lowercase` picks between them by
/// context, which would make a query and its match disagree.
fn fold_case(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|l| if l == 'ς' { 'σ' } else { l })
}

fn make_snippet(text: &str, query: &str) -> String {
    let query: String = query.chars().flat_map(fold_case).collect();
    let chars: Vec<char> = text.chars().collect();
    // Lowercasing can lengthen a char ('İ' becomes two), so remember where each one starts in `lower`.
    let mut lower = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(chars.len());
    for &c in &chars {
        starts.push(lower.len());
        lower.extend(fold_case(c));
    }
    let Some(byte_pos) = lower.find(&query).filter(|_| !query.is_empty()) else {
        return preview_text(text);
    };
    // Index of the source char whose lowercase form covers a byte of `lower`.
    let char_at = |byte: usize| starts.partition_point(|&s| s <= byte).saturating_sub(1);
    let match_start = char_at(byte_pos);
    let match_end = char_at(byte_pos + query.len() - 1) + 1;
    let end = (match_end + 88).min(chars.len());
    let start = match_start.saturating_sub(42).min(end);
    let mut s: String = chars[start..end].iter().collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        s.insert(0, '…');
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

pub fn search_vault(
    query: &str,
    provider_filter: Option<&str>,
    limit: usize,
) -> io::Result<VaultSearchResponse> {
    search_vault_at(&default_vault_dir(), query, provider_filter, limit)
}

// A chat may continue for months after the date that determined its shard and file order.
type MonthMatches = (usize, BTreeMap<(DateTime<Utc>, usize), (VaultSessionRecord, VaultTurn)>);

// Older indexes could use one key for two different transcripts. Only a committed
// repair has accounted for the old copy's turns and scheduled its removal.
fn is_replaced_copy(manifest: &VaultManifest, month: &str, key: &str) -> bool {
    !manifest.pending_moves.is_empty()
        && manifest.sessions.get(key).is_some_and(|m| m.month != month)
        && manifest.pending_moves.iter().any(|(old, id)| old == month && id == key)
}

fn search_month_shard(
    vault_dir: &Path,
    manifest: &VaultManifest,
    month: &str,
    provider: Option<&str>,
    limit: usize,
    matches: &impl Fn(&str) -> bool,
    project_matches: &impl Fn(&str) -> bool,
) -> MonthMatches {
    let mut total = 0usize;
    let mut newest = BTreeMap::new();
    let read = for_each_shard_line(vault_dir, month, |line| {
        let Ok(mut rec) = serde_json::from_str::<VaultSessionRecord>(line) else {
            return;
        };
        if provider.is_some_and(|p| rec.provider != p) || is_replaced_copy(manifest, month, &rec.session_key) {
            return;
        }

        // Use the latest matching user turn, falling back to the latest assistant match.
        let mut matched_turn: Option<usize> = None;
        for (i, turn) in rec.turns.iter().enumerate().rev() {
            if turn.role == "user" {
                if matches(&turn.text) { matched_turn = Some(i); break; }
            } else if matched_turn.is_none() && matches(&turn.text) {
                matched_turn = Some(i);
            }
        }
        if matched_turn.is_none()
            && !rec.turns.is_empty()
            && rec.project.as_deref().is_some_and(project_matches)
        {
            matched_turn = Some(0);
        }

        if let Some(i) = matched_turn {
            total += 1;
            let turn = rec.turns.swap_remove(i);
            rec.turns = Vec::new();
            newest.insert((turn.ts, total), (rec, turn));
            if newest.len() > limit { newest.pop_first(); }
        }
    });
    if let Err(e) = read {
        tracing::warn!(month, "vault search only covers the readable part of a damaged shard: {e}");
    }
    (total, newest)
}

pub fn search_vault_at(
    vault_dir: &Path,
    query: &str,
    provider_filter: Option<&str>,
    limit: usize,
) -> io::Result<VaultSearchResponse> {
    let started = Instant::now();
    let manifest = load_manifest_shared(vault_dir)?;
    let trimmed = crate::sessions::compose_hangul(query.trim());
    let limit = limit.clamp(1, 100);
    if trimmed.is_empty() {
        return Ok(VaultSearchResponse {
            query: String::new(),
            total_hits: 0,
            searched_months: 0,
            search_ms: 0,
            hits: Vec::new(),
        });
    }
    let q_lower = trimmed.to_lowercase();
    let prov = provider_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
        .map(str::to_ascii_lowercase);

    // Search newest months first for instant relevance
    let months: Vec<&str> = manifest
        .sessions
        .values()
        .map(|m| m.month.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .rev()
        .collect();
    let searched_months = months.len();

    // Hangul syllables, digits, and spaces have no case mappings, so such queries match directly.
    let caseless = q_lower
        .chars()
        .all(|c| matches!(c, '가'..='힣' | '0'..='9' | ' '));
    let contains = |text: &str| {
        if caseless {
            text.contains(&q_lower)
        } else {
            text.to_lowercase().contains(&q_lower)
        }
    };
    // Only a mask can introduce a match that was absent from the original.
    // Avoid running every redactor on every turn for ordinary searches.
    let matches_mask = q_lower.contains(['[', ']']) || [
        "redacted_secret", "redacted_token", "redacted_private_key", "redacted_aws_key",
        "redacted_bot_token", "base64_media_omitted",
    ].iter().any(|mask| mask.contains(&q_lower));
    let text_matches = |text: &str| {
        if !manifest.redact_secrets { return contains(text); }
        if !matches_mask && !contains(text) { return false; }
        match redact_secrets_cow(Cow::Borrowed(text)).0 {
            Cow::Borrowed(_) => !matches_mask || contains(text),
            Cow::Owned(masked) => contains(&masked),
        }
    };

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8)
        .min(months.len());
    let next_idx = AtomicUsize::new(0);
    let month_results: Mutex<Vec<(usize, MonthMatches)>> =
        Mutex::new(Vec::with_capacity(months.len()));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(month) = months.get(i) else {
                        break;
                    };
                    let found =
                        search_month_shard(vault_dir, &manifest, month, prov.as_deref(), limit, &text_matches, &contains);
                    month_results
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((i, found));
                }
            });
        }
    });
    let mut month_results = month_results.into_inner().unwrap_or_else(|e| e.into_inner());
    month_results.sort_by_key(|(i, _)| *i);

    let total_hits = month_results.iter().map(|(_, (total, _))| *total).sum();
    let mut matches: Vec<_> = month_results.into_iter().flat_map(|(_, (_, newest))| newest.into_values().rev()).collect();
    matches.sort_by_key(|(_, turn)| std::cmp::Reverse(turn.ts));
    let mut hits = Vec::new();
    for (rec, mut turn) in matches.into_iter().take(limit) {
        // Mask the entire matched turn before the snippet can cut through a key.
        if manifest.redact_secrets {
            turn.text = redact_secrets_in_text(&turn.text).0;
        }
        let source_deleted = manifest
            .sessions
            .get(&rec.session_key)
            .is_some_and(|m| m.source_deleted);
        hits.push(VaultSearchHit {
            session_key: rec.session_key,
            provider: rec.provider,
            month: rec.month,
            started_at: rec.started_at,
            ended_at: rec.ended_at,
            project: rec.project,
            models: rec.models,
            source_deleted,
            role: turn.role,
            turn_ts: turn.ts,
            snippet: make_snippet(&turn.text, &q_lower),
            user_turns: rec.user_turns,
            assistant_turns: rec.assistant_turns,
        });
    }

    Ok(VaultSearchResponse {
        query: trimmed,
        total_hits,
        searched_months,
        search_ms: started.elapsed().as_millis() as u64,
        hits,
    })
}

pub fn export_vault_to_downloads(format: VaultExportFormat) -> io::Result<VaultExportResult> {
    let downloads = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."));
    let date_tag = Local::now().format("%Y-%m-%d").to_string();
    let out_dir = downloads.join(format!("nocap-vault-{date_tag}"));
    export_vault_to_dir(&default_vault_dir(), &out_dir, format)
}

#[optimize(size)]
pub fn export_vault_to_dir(
    vault_dir: &Path,
    out_dir: &Path,
    format: VaultExportFormat,
) -> io::Result<VaultExportResult> {
    let started = Instant::now();
    // A sync can temporarily move a month aside. Serialize exports with it,
    // redaction changes and other exports replacing the same daily file.
    let writer = lock_vault_writer(vault_dir)?;
    let manifest = load_manifest(vault_dir, Some(&writer))?;
    fs::create_dir_all(out_dir)?;

    let out_path = out_dir.join(format.filename());
    let (sessions_exported, turns_exported) = write_then_rename(&out_path, |file| {
        write_export(vault_dir, &manifest, format, file, out_path.try_exists()?)
    })?;
    Ok(VaultExportResult {
        format: format.as_str().to_owned(),
        file_path: out_path.to_string_lossy().into_owned(),
        sessions_exported,
        turns_exported,
        file_bytes: fs::metadata(&out_path).map_or(0, |m| m.len()),
        export_ms: started.elapsed().as_millis() as u64,
    })
}

fn write_export(
    vault_dir: &Path,
    manifest: &VaultManifest,
    format: VaultExportFormat,
    file: &mut File,
    replacing: bool,
) -> io::Result<(usize, usize)> {
    let mut writer = BufWriter::with_capacity(256 * 1024, file);

    let months: BTreeSet<String> = manifest.sessions.values().map(|m| m.month.clone()).collect();
    let mut sessions_exported = 0usize;
    let mut turns_exported = 0usize;
    let mut missing = if replacing { manifest.sessions.keys().collect::<HashSet<_>>() } else { HashSet::new() };

    for month in months {
        let (records, damage) = salvage_month_shard(vault_dir, &month);
        if let Some(e) = damage {
            if replacing {
                return Err(e);
            }
            tracing::warn!(month, "vault export only includes the readable part of a damaged shard: {e}");
        }
        for mut rec in records {
            if is_replaced_copy(manifest, &month, &rec.session_key) { continue; }
            if replacing && manifest.sessions.get(&rec.session_key).is_some_and(|m| {
                m.month == month && rec.user_turns >= m.user_turns && rec.assistant_turns >= m.assistant_turns
            }) {
                missing.remove(&rec.session_key);
            }
            if manifest.redact_secrets {
                redact_record(&mut rec);
            }
            match format {
                VaultExportFormat::ArchiveJsonl => {
                    serde_json::to_writer(&mut writer, &rec)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    writer.write_all(b"\n")?;
                    sessions_exported += 1;
                    turns_exported += rec.turns.len();
                }
                VaultExportFormat::SftJsonl => {
                    // Merge consecutive same-role turns so the output strictly alternates
                    // user -> assistant for standard ChatML / OpenAI / Unsloth / MLX SFT pipelines.
                    let mut messages: Vec<serde_json::Value> = Vec::new();
                    let mut last_role: Option<String> = None;
                    let mut buf_text = String::new();

                    let flush = |role: &mut Option<String>,
                                 buf: &mut String,
                                 out: &mut Vec<serde_json::Value>| {
                        if let Some(r) = role.take() {
                            let t = buf.trim();
                            if !t.is_empty() {
                                out.push(serde_json::json!({
                                    "role": r,
                                    "content": t,
                                }));
                            }
                            buf.clear();
                        }
                    };

                    for turn in &rec.turns {
                        if last_role.is_none() && turn.role != "user" {
                            continue; // SFT conversations must start with a user turn
                        }
                        if last_role.as_deref() == Some(turn.role.as_str()) {
                            buf_text.push_str("\n\n");
                            buf_text.push_str(&turn.text);
                        } else {
                            flush(&mut last_role, &mut buf_text, &mut messages);
                            last_role = Some(turn.role.clone());
                            buf_text.push_str(&turn.text);
                        }
                    }
                    flush(&mut last_role, &mut buf_text, &mut messages);

                    // Drop trailing unanswered user turn for clean SFT training pairs
                    while messages
                        .last()
                        .and_then(|m| m.get("role"))
                        .and_then(Value::as_str)
                        == Some("user")
                    {
                        messages.pop();
                    }

                    if messages.len() >= 2 {
                        let count = messages.len();
                        let row = serde_json::json!({
                            "messages": messages,
                            "metadata": {
                                "session_key": rec.session_key,
                                "provider": rec.provider,
                                "models": rec.models,
                                "project": rec.project,
                                "started_at": rec.started_at,
                            }
                        });
                        serde_json::to_writer(&mut writer, &row)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                        writer.write_all(b"\n")?;
                        sessions_exported += 1;
                        turns_exported += count;
                    }
                }
            }
        }
    }

    if !missing.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "incomplete vault; kept previous export"));
    }
    writer.flush()?;
    Ok((sessions_exported, turns_exported))
}

/// Decompress raw zstd bytes in tests or helpers.
#[allow(dead_code)]
fn decompress_zstd_bytes(compressed: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(compressed)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("zstd decode: {e}")))?;
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::compress_to_vec;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nocap-vault-test-{}-{}-{}",
            tag,
            std::process::id(),
            TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn repeated_codex_turns_survive_with_and_without_mirrors() {
        let home = temp_test_dir("repeats");
        let sessions = home.join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"계속"}]}}"#;
        let event = r#"{"type":"event_msg","payload":{"type":"user_message","message":"계속"}}"#;
        let reply = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"네"}}"#;
        let context = r#"{"type":"turn_context","payload":{"model":"gpt-6-codex"}}"#;
        for rows in [vec![user], vec![event, user], vec![user, event], vec![user, context, event]] {
            let exchange = format!("{}\n{reply}\n", rows.join("\n"));
            fs::write(sessions.join("chat.jsonl"), exchange.repeat(2)).unwrap();
            let file = discover_local_transcripts(&home).pop().unwrap();
            let rec = extract_codex_vault_session(&file, true).unwrap().unwrap().record;
            assert_eq!((rec.user_turns, rec.assistant_turns), (2, 2));
            assert_eq!(rec.turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["계속", "네", "계속", "네"]);
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn vault_keeps_repeated_messages_and_card_answers_but_not_duplicate_calls() {
        let home = temp_test_dir("mirrors");
        let dir = home.join("vault");
        let (path, _) = rollout_paths(&home);
        let call = r#"{"type":"response_item","payload":{"type":"function_call","call_id":"c","name":"request_user_input","arguments":"{\"questions\":[{\"id\":\"q\",\"question\":\"Which?\"}]}"}}"#;
        let answer = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"{\"answers\":{\"q\":{\"answers\":[\"blue\"]}}}"}}"#;
        let event = r#"{"type":"event_msg","payload":{"type":"agent_message","message":"OK"}}"#;
        let reply = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"OK"}}"#;
        fs::write(path, [call, call, answer, answer, event, reply, event, reply].join("\n")).unwrap();
        let project = home.join(".claude/projects/demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("one.jsonl"), concat!(
            r#"{"type":"user","uuid":"a","message":{"content":"go"}}"#, "\n",
            r#"{"type":"user","uuid":"a","message":{"content":"go"}}"#, "\n",
            r#"{"type":"user","uuid":"b","message":{"content":"go"}}"#, "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t"},{"type":"tool_use","id":"t"}]}}"#, "\n",
        )).unwrap();
        let ag = home.join(".gemini/antigravity/brain/chat/.system_generated/logs");
        fs::create_dir_all(&ag).unwrap();
        fs::write(ag.join("transcript.jsonl"), concat!(
            r#"{"type":"USER_INPUT","content":"again"}"#, "\n",
            r#"{"type":"USER_INPUT","content":"again"}"#, "\n",
            r#"{"type":"PLANNER_RESPONSE","content":"OK"}"#, "\n",
            r#"{"type":"PLANNER_RESPONSE","content":"OK"}"#, "\n",
        )).unwrap();
        let status = sync_vault_in(&home, &dir, false).unwrap().status;
        assert_eq!((status.total_user_turns, status.total_assistant_turns, status.total_tool_calls), (5, 5, 2));
        let rec = get_vault_session_at(&dir, &format!("codex:{THREAD}")).unwrap().unwrap();
        assert_eq!(rec.turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["Which?", "> Which?\nblue", "OK", "OK"]);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn vault_keeps_queued_prompts_and_quoted_question_replies() {
        let home = temp_test_dir("queued");
        let dir = home.join("vault");
        let claude = home.join(".claude/projects/demo");
        let codex = home.join(".codex/sessions");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&codex).unwrap();
        fs::write(claude.join("one.jsonl"), concat!(
            r#"{"type":"user","message":{"content":"first"}}"#, "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit"}]}}"#, "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"skip"}]}}"#, "\n",
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":"queued"}}"#, "\n",
            r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"skip"}}"#, "\n",
            r#"{"type":"attachment","isMeta":true,"attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"peer"},"prompt":"skip"}}"#, "\n",
            r#"{"type":"user","message":{"content":"[Request interrupted by user]"}}"#, "\n",
            r#"{"type":"assistant","message":{"content":"last"}}"#, "\n"
        )).unwrap();
        let block = "<send_user_message_question_reply>\n[{\"question\":\"Which?\\nWhy?\",\"answer\":\"one\"},{\"question\":\"Next?\",\"answer\":\"two\"}]\n</send_user_message_question_reply>";
        let row = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":block}});
        let bad = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"<send_user_message_question_reply>bad</send_user_message_question_reply>"}});
        fs::write(codex.join("two.jsonl"), format!("{row}\n{bad}")).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let rec = get_vault_session_at(&dir, "claude:one").unwrap().unwrap();
        assert_eq!(rec.turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["first", "queued", "last"]);
        let rec = get_vault_session_at(&dir, "codex:two").unwrap().unwrap();
        assert_eq!(rec.user_turns, 1);
        assert_eq!(rec.turns[0].text, "> Which?\n> Why?\none\n\n> Next?\ntwo");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn claude_compaction_is_not_a_user_turn_even_for_an_archived_sdk_run() {
        let home = temp_test_dir("compact");
        let dir = home.join(".claude/projects/demo");
        fs::create_dir_all(&dir).unwrap();
        let first = r#"{"type":"user","entrypoint":"sdk-cli","message":{"content":"hello"}}"#;
        let summary = serde_json::json!({"type":"user","isCompactSummary":true,"message":{"content":"x".repeat(9000)}});
        fs::write(dir.join("sdk.jsonl"), format!("{first}\n{summary}\n")).unwrap();
        let file = discover_local_transcripts(&home).pop().unwrap();
        let rec = extract_claude_vault_session(&file, true).unwrap().unwrap().record;
        assert_eq!(rec.user_turns, 1);
        assert_eq!(rec.turns[0].text, "hello");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn recent_sessions_take_twenty_per_provider_in_time_order() {
        let home = temp_test_dir("recent");
        let dir = home.join("vault");
        let codex = home.join(".codex/sessions");
        let claude = home.join(".claude/projects/demo");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&claude).unwrap();
        for i in 1..=25 {
            let data = rollout(&format!("2026-11-{i:02}"), "hello", 1).replace(THREAD, &i.to_string());
            fs::write(codex.join(format!("{i}.jsonl")), data).unwrap();
        }
        fs::write(claude.join("old.jsonl"), r#"{"type":"user","timestamp":"2026-10-01T10:00:00Z","message":{"content":"old"}}"#).unwrap();
        let rows = sync_vault_in(&home, &dir, false).unwrap().status.recent_sessions;
        assert_eq!(rows.len(), 21);
        assert!(rows.windows(2).all(|pair| pair[0].ended_at > pair[1].ended_at));
        assert_eq!(rows[19].session_key, "codex:6");
        assert_eq!(rows[20].session_key, "claude:old");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn manifest_io_errors_pause_sync_without_quarantining_or_overwriting() {
        let dir = temp_test_dir("manifest-io");
        let path = manifest_path(&dir);
        fs::create_dir(&path).unwrap(); // A repeatable OS read error even as root.
        let kind = fs::read_to_string(&path).unwrap_err().kind();
        assert_eq!(load_manifest_shared(&dir).unwrap_err().kind(), kind);
        assert_eq!(recover_corrupt_manifest(&dir, path.clone()).unwrap_err().kind(), kind);
        assert!(!load_manifest_at(&dir).auto_sync);
        assert!(!get_vault_status_at(&dir).auto_sync);
        assert_eq!(sync_vault_in(&dir, &dir, false).unwrap_err().kind(), kind);
        assert_eq!(update_vault_settings_at(&dir, Some(true), None, None).unwrap_err().kind(), kind);
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name() != "manifest.lock").count(), 1);
        fs::remove_dir(&path).unwrap();
        fs::write(&path, r#"{"schema_version":1,"auto_sync":false,"sessions":"#).unwrap();
        assert!(!load_manifest_shared(&dir).unwrap().auto_sync);
        assert!(!read_manifest_file(&path).unwrap().unwrap().auto_sync);
        fs::remove_dir_all(dir).unwrap();
    }

    const THREAD: &str = "11111111-1111-4111-8111-111111111111";
    const PART: &str = "22222222-2222-4222-8222-222222222222";

    fn rollout_paths(home: &Path) -> (PathBuf, PathBuf) {
        let dir = home.join(".codex/sessions");
        fs::create_dir_all(&dir).unwrap();
        (dir.join(format!("rollout-2026-11-10T10-00-00-{THREAD}.jsonl")),
         dir.join(format!("rollout-2026-12-11T10-00-00-{THREAD}_{PART}.jsonl")))
    }

    fn rollout(day: &str, label: &str, count: usize) -> String {
        let meta = serde_json::json!({"type":"session_meta","payload":{"id":THREAD}});
        let mut data = format!("{meta}\n");
        for i in 1..=count {
            for kind in ["user_message", "agent_message"] {
                let row = serde_json::json!({"type":"event_msg","timestamp":format!("{day}T10:00:0{i}Z"),
                    "payload":{"type":kind,"message":format!("{label}-{kind}-{i}")}});
                data.push_str(&format!("{row}\n"));
            }
        }
        data
    }

    #[test]
    fn first_sync_compares_active_and_archived_copies_across_months() {
        let home = temp_test_dir("copies");
        let dir = home.join("vault");
        let (first, _) = rollout_paths(&home);
        let archive = home.join(".codex/archived_sessions");
        fs::create_dir_all(&archive).unwrap();
        let tail = rollout("2026-12-10", "tail", 1);
        fs::write(&first, format!("{}{tail}", rollout("2026-11-10", "start", 2))).unwrap();
        fs::write(archive.join(first.file_name().unwrap()), tail).unwrap();
        let sync = sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!((sync.new_sessions, sync.status.total_turns), (1, 6));
        assert_eq!(search_vault_at(&dir, "tail", None, 10).unwrap().total_hits, 1);
        let index = load_manifest_at(&dir);
        let meta = &index.sessions[&format!("codex:{THREAD}")];
        assert_eq!(meta.month, "2026-11");
        assert_eq!(meta.source_paths.len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn newer_or_forced_sync_cannot_replace_missing_turns() {
        let home = temp_test_dir("shortened");
        let dir = home.join("vault");
        let (path, _) = rollout_paths(&home);
        fs::write(&path, rollout("2026-11-10", "first", 4)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let read = || get_vault_session_at(&dir, &format!("codex:{THREAD}")).unwrap().unwrap();
        let saved = read();
        for (data, force) in [
            (rollout("2026-11-20", "cut", 1), false),
            (rollout("2026-12-11", "tail", 2), false),
            (rollout("2026-11-25", "cut", 1), true),
        ] {
            fs::write(&path, data).unwrap();
            sync_vault_in(&home, &dir, force).unwrap();
            assert_eq!(read().turns, saved.turns);
        }
        fs::write(&path, rollout("2026-11-10", "first", 5)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!(read().turns.len(), 10);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn vault_writers_read_the_settings_after_the_other_process_commits() {
        let home = temp_test_dir("writers");
        let dir = home.join("vault");
        let writer = lock_vault_writer(&dir).unwrap();
        let path = manifest_path(&dir);
        let mut settings = VaultManifest { sync_interval_mins: 15, ..Default::default() };
        save_manifest_at(&dir, &settings).unwrap();
        let fixed = UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        File::options().write(true).open(&path).unwrap().set_modified(fixed).unwrap();
        let stamp = manifest_stamp(&path).unwrap();
        assert_eq!(load_manifest_shared(&dir).unwrap().sync_interval_mins, 15);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let result = sync_vault_in(&home, &dir, false);
                tx.send(result.unwrap().status.sync_interval_mins).unwrap();
            });
            assert!(matches!(rx.recv_timeout(std::time::Duration::from_millis(100)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            // Simulate an external commit without invalidating this process's cache.
            settings.sync_interval_mins = 30;
            atomic_write_private(&path, &serde_json::to_vec_pretty(&settings).unwrap()).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(stamp.0).unwrap();
            assert_eq!(manifest_stamp(&path), Some(stamp));
            drop(writer);
            assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), 30);
        });
        assert_eq!(load_manifest_at(&dir).sync_interval_mins, 30);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn sync_recovers_committed_months_after_an_interrupted_index_write() {
        let home = temp_test_dir("interrupted");
        let dir = home.join("vault");
        let (first, next) = rollout_paths(&home);
        fs::write(&first, rollout("2026-11-10", "first", 1)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let mut before = load_manifest_at(&dir);
        before.last_sync_at = Some(DateTime::<Utc>::from(UNIX_EPOCH));
        fs::write(&first, rollout("2026-11-10", "first", 3)).unwrap();
        fs::write(&next, rollout("2026-12-10", "later", 2)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        save_manifest_at(&dir, &before).unwrap();
        fs::remove_file(first).unwrap();
        fs::remove_file(next).unwrap();
        let status = sync_vault_in(&home, &dir, false).unwrap().status;
        assert_eq!((status.total_sessions, status.total_turns, status.preserved_after_deletion), (2, 10, 2));
        assert_eq!(search_vault_at(&dir, "later", None, 10).unwrap().total_hits, 1);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn incremental_sync_restores_a_lost_month_without_new_messages() {
        let home = temp_test_dir("lost-month");
        let dir = home.join("vault");
        let (first, second) = rollout_paths(&home);
        fs::write(first, rollout("2026-11-10", "복구", 2)).unwrap();
        fs::write(second, rollout("2026-12-10", "other", 1)).unwrap();
        let sync = || sync_vault_in(&home, &dir, false).unwrap();
        sync();
        let shard = month_shard_path(&dir, "2026-11");
        for damage in ["truncated", "missing"] {
            if damage == "truncated" {
                fs::write(&shard, b"broken").unwrap();
                File::options().write(true).open(&shard).unwrap()
                    .set_modified(SystemTime::now() + std::time::Duration::from_secs(1)).unwrap();
            } else {
                fs::remove_file(&shard).unwrap();
            }
            let result = sync();
            assert_eq!((result.parsed_files, result.skipped_unchanged), (1, 1));
            assert_eq!((result.new_sessions, result.updated_sessions), (0, 1));
            assert_eq!(search_vault_at(&dir, "복구", None, 10).unwrap().total_hits, 1);
            assert_eq!(sync().parsed_files, 0);
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rebuilding_from_a_rotated_transcript_cannot_replace_the_last_full_export() {
        let home = temp_test_dir("rotated-source");
        let dir = home.join("vault");
        let (first, _) = rollout_paths(&home);
        let sync = || sync_vault_in(&home, &dir, false).unwrap();
        let export = || export_vault_to_dir(&dir, &home.join("out"), VaultExportFormat::ArchiveJsonl);
        let full = rollout("2026-11-10", "start", 3);
        fs::write(&first, &full).unwrap();
        sync();
        let path = export().unwrap().file_path;
        let original = fs::read(&path).unwrap();
        fs::write(&first, rollout("2026-11-10", "start", 1)).unwrap();
        sync();
        fs::remove_file(month_shard_path(&dir, "2026-11")).unwrap();
        sync();
        let key = format!("codex:{THREAD}");
        assert_eq!(get_vault_session_at(&dir, &key).unwrap().unwrap().turns.len(), 2);
        assert!(export().is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::write(first, full).unwrap();
        sync();
        assert_eq!(export().unwrap().turns_exported, 6);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn export_waits_for_a_month_being_replaced_and_uses_the_committed_settings() {
        let home = temp_test_dir("export-during-write");
        let dir = home.join("vault");
        let (first, _) = rollout_paths(&home);
        let secret = "sk-proj-ABCDEFGHIJ1234567890abcdefghij";
        fs::write(first, rollout("2026-11-10", secret, 1)).unwrap();
        update_vault_settings_at(&dir, None, Some(false), None).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let writer = lock_vault_writer(&dir).unwrap();
        let shard = month_shard_path(&dir, "2026-11");
        let aside = dir.join("aside");
        fs::rename(&shard, &aside).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                tx.send(export_vault_to_dir(&dir, &home.join("out"), VaultExportFormat::ArchiveJsonl)).unwrap();
            });
            assert!(matches!(rx.recv_timeout(std::time::Duration::from_millis(100)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            fs::rename(&aside, &shard).unwrap();
            let mut settings = load_manifest_at(&dir);
            settings.redact_secrets = true;
            save_manifest_at(&dir, &settings).unwrap();
            drop(writer);
            let exported = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
            let text = fs::read_to_string(exported.file_path).unwrap();
            assert!(text.contains("[REDACTED_SECRET]") && !text.contains(secret));
        });
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn incomplete_export_keeps_the_previous_file() {
        let home = temp_test_dir("failed-write");
        let dir = home.join("vault");
        let (first, _) = rollout_paths(&home);
        fs::write(first, rollout("2026-11-10", "first", 2)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let export = || export_vault_to_dir(&dir, &home.join("out"), VaultExportFormat::ArchiveJsonl);
        let path = export().unwrap().file_path;
        let bytes = fs::read(&path).unwrap();
        let shard = month_shard_path(&dir, "2026-11");
        let mut damaged = fs::read(&shard).unwrap();
        let mut short = read_healthy_shard(&dir, "2026-11").unwrap();
        let rec = short.values_mut().next().unwrap();
        rec.turns.truncate(2);
        rec.user_turns = 1;
        rec.assistant_turns = 1;
        write_month_shard(&dir, "2026-11", &short).unwrap();
        assert!(export().is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        File::options().write(true).open(&shard).unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(1)).unwrap();
        assert_eq!(sync_vault_in(&home, &dir, false).unwrap().updated_sessions, 1);
        assert_eq!(export().unwrap().turns_exported, 4);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&shard, &damaged).unwrap();
        assert!(export().is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_segments_archive_independently_within_and_across_months() {
        for day in ["2026-11-11", "2026-12-11"] {
            let home = temp_test_dir("segments");
            let dir = home.join("vault");
            let (first, next) = rollout_paths(&home);
            fs::write(first, rollout("2026-11-10", "first", 5)).unwrap();
            sync_vault_in(&home, &dir, false).unwrap();
            fs::write(next, rollout(day, "next", 1)).unwrap();
            let result = sync_vault_in(&home, &dir, false).unwrap();
            assert_eq!(result.status.total_sessions, 2);
            for (id, count) in [(THREAD.to_owned(), 10), (format!("{THREAD}_{PART}"), 2)] {
                let rec = get_vault_session_at(&dir, &format!("codex:{id}")).unwrap().unwrap();
                assert_eq!(rec.turns.len(), count);
            }
            assert_eq!(search_vault_at(&dir, "first-user_message-2", None, 10).unwrap().total_hits, 1);
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn claude_fork_and_original_survive_either_sync_order_and_source_deletion() {
        for fork_first in [false, true] {
            let home = temp_test_dir("fork");
            let dir = home.join("vault");
            let project = home.join(".claude/projects/demo");
            fs::create_dir_all(&project).unwrap();
            let original = project.join(format!("{THREAD}.jsonl"));
            let fork = project.join(format!("{PART}.jsonl"));
            let exchange = |id: &str, i: usize| {
                let user = serde_json::json!({"type":"user","sessionId":id,"message":{"content":format!("prompt {i}")}});
                let reply = serde_json::json!({"type":"assistant","sessionId":id,"message":{"content":format!("reply {i}")}});
                format!("{user}\n{reply}\n")
            };
            let data = (1..=4).map(|i| exchange(THREAD, i)).collect::<String>();
            let fork_data = format!("{}{}", exchange(THREAD, 1), exchange(PART, 5));
            let mut files = [(&original, data), (&fork, fork_data)];
            if fork_first { files.reverse(); }
            for (path, text) in files {
                fs::write(path, text).unwrap();
                sync_vault_in(&home, &dir, false).unwrap();
            }
            fs::remove_file(&original).unwrap();
            let sync = sync_vault_in(&home, &dir, false).unwrap();
            assert_eq!((sync.status.total_sessions, sync.status.preserved_after_deletion), (2, 1));
            for (id, count) in [(THREAD, 8), (PART, 4)] {
                let rec = get_vault_session_at(&dir, &format!("claude:{id}")).unwrap().unwrap();
                assert_eq!(rec.turns.len(), count);
            }
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn mixed_vault_entries_repair_once_without_losing_missing_sources() {
        for missing in ["neither", "owner", "foreign", "empty", "unreadable", "malformed", "cut", "cut-foreign", "diverged", "damaged", "same-month", "duplicate"] {
            let home = temp_test_dir("mixed");
            let dir = home.join("vault");
            let (first, next) = rollout_paths(&home);
            let owner = format!("codex:{THREAD}");
            let foreign = format!("{owner}_{PART}");
            fs::write(&first, rollout("2026-11-10", "first", 5)).unwrap();
            let day = if missing == "same-month" { "2026-11-11" } else { "2026-12-11" };
            let count = if matches!(missing, "same-month" | "cut-foreign") { 6 } else { 1 };
            fs::write(&next, rollout(day, "next", count)).unwrap();
            sync_vault_in(&home, &dir, false).unwrap();

            // Recreate the old key collision, including the original month's unindexed copy.
            let mut index = load_manifest_at(&dir);
            let mut mixed = index.sessions.remove(&foreign).unwrap();
            mixed.session_key = owner.clone();
            mixed.source_paths.push(first.to_string_lossy().into_owned());
            let mut shard = read_healthy_shard(&dir, &mixed.month).unwrap();
            let mut prior = shard.remove(&foreign).unwrap();
            prior.session_key = owner.clone();
            shard.insert(owner.clone(), prior.clone());
            write_month_shard(&dir, &mixed.month, &shard).unwrap();
            index.sessions.insert(owner.clone(), mixed.clone());
            save_manifest_at(&dir, &index).unwrap();

            match missing {
                "duplicate" => {
                    let archive = home.join(".codex/archived_sessions");
                    fs::create_dir_all(&archive).unwrap();
                    fs::write(archive.join(first.file_name().unwrap()), rollout("2026-11-10", "first", 1)).unwrap();
                }
                "owner" => fs::remove_file(&first).unwrap(),
                "foreign" => fs::remove_file(&next).unwrap(),
                "empty" => fs::write(&next, "{}\n").unwrap(),
                "unreadable" => {
                    let frame = compress_to_vec(&fs::read(&first).unwrap()[..], CompressionLevel::Fastest);
                    fs::write(first.with_extension("jsonl.zst"), &frame[..frame.len() / 2]).unwrap();
                    fs::remove_file(&first).unwrap();
                }
                "malformed" => fs::write(&first, format!("{}broken\n", rollout("2026-11-10", "first", 5))).unwrap(),
                // The month of the first file still holds all of its ten turns.
                "cut" => fs::write(&first, rollout("2026-11-10", "first", 1)).unwrap(),
                "cut-foreign" => fs::write(&next, rollout(day, "next", 1)).unwrap(),
                "diverged" => fs::write(&next, rollout(day, "different", 2)).unwrap(),
                "damaged" => fs::write(month_shard_path(&dir, "2026-11"), "broken").unwrap(),
                _ => {}
            }
            let sync = sync_vault_in(&home, &dir, false).unwrap();
            let extra = usize::from(missing == "diverged");
            assert_eq!(sync.status.total_sessions, 2 + extra);
            let current = load_manifest_at(&dir);
            let rec = get_vault_session_at(&dir, &owner).unwrap().unwrap();
            let saved = get_vault_session_at(&dir, &foreign).unwrap().unwrap();
            if missing == "diverged" {
                assert_eq!(saved.turns.len(), 4);
                let found = search_vault_at(&dir, "next-user_message-1", None, 10).unwrap();
                assert_eq!(found.total_hits, 1);
                let kept = get_vault_session_at(&dir, &found.hits[0].session_key).unwrap().unwrap();
                assert_eq!(kept.turns, prior.turns);
            } else {
                assert_eq!(saved.turns, prior.turns);
            }
            assert_eq!(current.sessions[&foreign].source_deleted, missing == "foreign");
            assert_eq!(current.sessions[&owner].source_deleted, matches!(missing, "owner" | "unreadable"));
            if matches!(missing, "owner" | "unreadable") {
                assert_eq!(rec.turns, prior.turns);
                assert_eq!(current.sessions[&owner].source_paths, mixed.source_paths);
            } else {
                assert_eq!((sync.updated_sessions, sync.new_sessions), (1, 1 + extra));
                assert_eq!(rec.turns.len(), 10);
                let paths = &current.sessions[&owner].source_paths;
                assert_eq!(paths.len(), if missing == "duplicate" { 2 } else { 1 });
                assert!(paths.iter().all(|p| Path::new(p).file_name() == first.file_name()));
                if mixed.month != rec.month {
                    assert!(!read_healthy_shard(&dir, &mixed.month).unwrap().contains_key(&owner));
                }
                let again = sync_vault_in(&home, &dir, false).unwrap();
                assert_eq!((again.parsed_files, again.months_written), (0, 0));
            }
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn vault_search_limits_by_matched_turn_time_even_for_chats_started_in_an_older_month() {
        for day in ["2026-11-15", "2026-12-15"] {
            let home = temp_test_dir("search-latest");
            let dir = home.join("vault");
            let (first, next) = rollout_paths(&home);
            let mut chat = rollout("2026-11-10", "찾기 begin", 1);
            chat.push_str(&rollout("2026-12-20", "찾기", 1).lines().skip(1).collect::<Vec<_>>().join("\n"));
            chat.push('\n');
            fs::write(first, chat).unwrap();
            fs::write(next, rollout(day, "찾기", 1)).unwrap();
            sync_vault_in(&home, &dir, false).unwrap();
            let hits = search_vault_at(&dir, "찾기", None, 1).unwrap();
            assert_eq!((hits.total_hits, hits.hits.len()), (2, 1));
            assert_eq!(hits.hits[0].session_key, format!("codex:{THREAD}"));
            assert_eq!(hits.hits[0].role, "user");
            assert_eq!(hits.hits[0].turn_ts.to_rfc3339(), "2026-12-20T10:00:01+00:00");
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn interrupted_month_move_checks_the_replacement_before_cleanup() {
        let home = temp_test_dir("pending-move");
        let dir = home.join("vault");
        let (first, next) = rollout_paths(&home);
        fs::write(first, rollout("2026-11-10", "first", 5)).unwrap();
        fs::write(next, rollout("2026-12-11", "next", 1)).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        let mut index = load_manifest_at(&dir);
        let owner = format!("codex:{THREAD}");
        let foreign = format!("{owner}_{PART}");
        let old_month = "2026-12";
        let mut old = read_healthy_shard(&dir, old_month).unwrap();
        let mut stale = old[&foreign].clone();
        stale.session_key = owner.clone();
        let mut legacy = stale.clone();
        legacy.turns[0].text = "legacy turn".into();
        old.insert(owner.clone(), legacy);
        write_month_shard(&dir, old_month, &old).unwrap();
        assert_eq!(search_vault_at(&dir, "legacy turn", None, 10).unwrap().total_hits, 1);
        let legacy_export = export_vault_to_dir(&dir, &home.join("legacy"), VaultExportFormat::ArchiveJsonl).unwrap();
        assert!(fs::read_to_string(legacy_export.file_path).unwrap().contains("legacy turn"));
        old.insert(owner.clone(), stale);
        write_month_shard(&dir, old_month, &old).unwrap();
        index.pending_moves.push((old_month.into(), owner.clone()));
        save_manifest_at(&dir, &index).unwrap();

        assert_eq!(search_vault_at(&dir, "next", None, 10).unwrap().total_hits, 1);
        for format in [VaultExportFormat::ArchiveJsonl, VaultExportFormat::SftJsonl] {
            let result = export_vault_to_dir(&dir, &home.join("out"), format).unwrap();
            assert_eq!((result.sessions_exported, result.turns_exported), (2, 12));
        }

        let destination = month_shard_path(&dir, "2026-11");
        fs::rename(&destination, dir.join("offline")).unwrap();
        fs::write(home.join(".codex/sessions/other.jsonl"), rollout("2026-12-12", "other", 1).replace(THREAD, "other")).unwrap();
        assert_eq!(sync_vault_in(&home, &dir, false).unwrap().new_sessions, 1);
        assert_eq!(load_manifest_at(&dir).pending_moves.len(), 1);
        assert!(read_healthy_shard(&dir, old_month).unwrap().contains_key(&owner));
        let mut partial = old[&owner].clone();
        partial.month = "2026-11".into();
        write_month_shard(&dir, "2026-11", &BTreeMap::from([(owner.clone(), partial)])).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!(load_manifest_at(&dir).pending_moves.len(), 1);
        assert!(read_healthy_shard(&dir, old_month).unwrap().contains_key(&owner));
        fs::rename(dir.join("offline"), destination).unwrap();
        sync_vault_in(&home, &dir, false).unwrap();
        assert!(load_manifest_at(&dir).pending_moves.is_empty());
        assert!(!read_healthy_shard(&dir, old_month).unwrap().contains_key(&owner));
        assert_eq!(get_vault_session_at(&dir, &owner).unwrap().unwrap().turns.len(), 10);
        assert_eq!(get_vault_session_at(&dir, &foreign).unwrap().unwrap().turns.len(), 2);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn active_compressed_rollouts_archive_and_relink_in_either_direction() {
        let home = temp_test_dir("compression");
        let dir = home.join("vault");
        let (plain, _) = rollout_paths(&home);
        let compressed = plain.with_extension("jsonl.zst");
        let text = rollout("2026-11-10", "only", 2);
        let frame = compress_to_vec(text.as_bytes(), CompressionLevel::Fastest);
        let key = format!("codex:{THREAD}");
        fs::write(&compressed, &frame).unwrap();
        let first = sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!((first.new_sessions, first.status.total_sessions), (1, 1));
        assert_eq!(get_vault_session_at(&dir, &key).unwrap().unwrap().turns.len(), 4);
        let relink = || {
            let sync = sync_vault_in(&home, &dir, false).unwrap();
            assert_eq!((sync.status.total_sessions, sync.months_written, sync.status.preserved_after_deletion), (1, 0, 0));
            assert_eq!(sync.scanned_files, 1);
        };
        fs::write(&plain, &text).unwrap();
        fs::remove_file(&compressed).unwrap();
        relink();
        let mut legacy = load_manifest_at(&dir);
        let meta = legacy.sessions.get_mut(&key).unwrap();
        meta.source_paths.retain(|p| p.ends_with(".jsonl"));
        meta.source_deleted = true;
        save_manifest_at(&dir, &legacy).unwrap();
        fs::write(&compressed, &frame).unwrap();
        fs::remove_file(&plain).unwrap();
        relink();
        fs::write(&plain, &text).unwrap();
        relink();
        fs::remove_file(&compressed).unwrap();
        relink();
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn moved_codex_transcript_relinks_without_rewriting_the_shard() {
        let home = temp_test_dir("moved");
        let dir = home.join("vault");
        let original = home.join(".codex/sessions/rollout-moved.jsonl");
        let archived = home.join(".codex/archived_sessions/rollout-moved.jsonl");
        for file in [&original, &archived] { fs::create_dir_all(file.parent().unwrap()).unwrap(); }
        let transcript = concat!(
            r#"{"timestamp":"2026-10-05T08:00:00Z","type":"session_meta","payload":{"id":"moved"}}"#, "\n",
            r#"{"timestamp":"2026-10-05T08:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"hello"}}"#, "\n"
        );
        fs::write(&original, transcript).unwrap();
        assert_eq!(sync_vault_in(&home, &dir, false).unwrap().new_sessions, 1);
        fs::rename(&original, &archived).unwrap();
        fs::write(&archived, format!("{transcript}\n")).unwrap();
        let sync = sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!((sync.months_written, sync.status.preserved_after_deletion), (0, 0));
        let manifest = load_manifest_at(&dir);
        let meta = &manifest.sessions["codex:moved"];
        assert_eq!(meta.source_paths, [original.to_str().unwrap(), archived.to_str().unwrap()]);
        assert_eq!(meta.raw_bytes, fs::metadata(&archived).unwrap().len());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shard_salvage_keeps_complete_records_before_a_broken_block() {
        let dir = temp_test_dir("salvage");
        let month = "2026-11";
        fs::create_dir_all(months_dir(&dir)).unwrap();
        let record = serde_json::json!({
            "v":1, "session_key":"codex:kept", "provider":"codex", "month":month,
            "started_at":Utc::now(), "ended_at":Utc::now(), "user_turns":0,
            "assistant_turns":0, "tool_calls":0, "turns":[]
        });
        let raw = format!("{record}\n{record}"); // The second record lacks a line terminator.
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 4, 0]; // with checksum
        frame.extend_from_slice(&((raw.len() as u32) << 3).to_le_bytes()[..3]);
        frame.extend_from_slice(raw.as_bytes());
        frame.extend_from_slice(&[9, 0, 0]); // truncated final block
        fs::write(month_shard_path(&dir, month), &frame).unwrap();
        let (records, kept) = read_month_shard_for_merge(&dir, month).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_key, "codex:kept");
        assert_eq!(fs::read(kept.unwrap()).unwrap(), frame);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn headless_codex_rollout_is_not_archived_and_is_skipped_next_sync() {
        let home = temp_test_dir("headless");
        let dir = home.join("vault");
        let sessions = home.join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(
            sessions.join("rollout-headless.jsonl"),
            concat!(
                r#"{"timestamp":"2026-10-05T08:00:00Z","type":"session_meta","payload":{"id":"headless"}}"#, "\n",
                r#"{"timestamp":"2026-10-05T08:00:01Z","type":"event_msg","payload":{"type":"user_message","message":"before"}}"#, "\n",
                r#"{"timestamp":"2026-10-05T08:00:02Z","type":"session_meta","payload":{"id":"headless","originator":"codex_exec"}}"#, "\n",
                r#"{"timestamp":"2026-10-05T08:00:03Z","type":"event_msg","payload":{"type":"user_message","message":"after"}}"#, "\n"
            ),
        )
        .unwrap();

        let first = sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!((first.scanned_files, first.parsed_files), (1, 1));
        assert_eq!((first.new_sessions, first.months_written), (0, 0));
        assert_eq!(first.status.total_sessions, 0);

        let second = sync_vault_in(&home, &dir, false).unwrap();
        assert_eq!((second.parsed_files, second.skipped_unchanged), (0, 1));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn month_shard_streams_records_larger_than_a_zstd_block() {
        let dir = temp_test_dir("stream");
        let month = "2026-11";
        let base: DateTime<Utc> = "2026-11-15T10:00:00Z".parse().unwrap();
        let record = |key: &str, minute: i64, lines: usize| {
            let ts = base + chrono::Duration::minutes(minute);
            VaultSessionRecord {
                v: VAULT_SCHEMA_VERSION,
                session_key: key.to_owned(),
                provider: "codex".to_owned(),
                month: month.to_owned(),
                started_at: ts,
                ended_at: ts,
                project: None,
                models: Vec::new(),
                user_turns: 1,
                assistant_turns: 0,
                tool_calls: 0,
                turns: vec![VaultTurn {
                    role: "user".to_owned(),
                    ts,
                    text: (0..lines).map(|i| format!("{key} 기록 {i}\n")).collect(),
                    model: None,
                    tools: Vec::new(),
                }],
            }
        };
        // Expected shard order is by start time, which differs from the map's key order.
        let ordered = [
            record("codex:c", 0, 10),
            record("codex:a", 1, 20_000),
            record("codex:b", 2, 3_000),
        ];
        assert!(serialized_len(&ordered[1]) > 128 * 1024);
        let mut expected = Vec::new();
        for rec in &ordered {
            serde_json::to_writer(&mut expected, rec).unwrap();
            expected.push(b'\n');
        }
        let sessions: BTreeMap<String, VaultSessionRecord> = ordered
            .iter()
            .map(|rec| (rec.session_key.clone(), rec.clone()))
            .collect();

        let written = write_month_shard(&dir, month, &sessions).unwrap();
        let compressed = fs::read(month_shard_path(&dir, month)).unwrap();
        assert_eq!(written, compressed.len() as u64);
        let decoded = decompress_zstd_bytes(&compressed).unwrap();
        assert!(
            decoded == expected,
            "decoded shard differs from the expected JSONL"
        );

        let (records, damage) = salvage_month_shard(&dir, month);
        assert!(damage.is_none(), "{damage:?}");
        let keys: Vec<&str> = records.iter().map(|rec| rec.session_key.as_str()).collect();
        assert_eq!(keys, ["codex:c", "codex:a", "codex:b"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn zstd_roundtrip_handles_small_korean_and_multiblock_payloads() {
        let mut big = String::new();
        for i in 0..2500 {
            big.push_str(&format!(
                "{{\"i\":{i},\"text\":\"나만의 개인 AI를 위한 영구 로컬 아카이브 테스트 line {i}\"}}\n"
            ));
        }
        assert!(big.len() > 200_000, "should exercise multi-128KB blocks");
        let compressed = compress_to_vec(big.as_bytes(), CompressionLevel::Fastest);
        assert!(
            compressed.len() < big.len() / 5,
            "expected >5x compression on repetitive jsonl, got {} -> {}",
            big.len(),
            compressed.len()
        );
        let roundtrip = decompress_zstd_bytes(&compressed).unwrap();
        assert_eq!(roundtrip, big.as_bytes());
    }

    #[test]
    fn vault_only_counts_new_masks_on_stored_turns() {
        let home = temp_test_dir("redaction-count");
        let dir = home.join("vault");
        let (path, _) = rollout_paths(&home);
        let mut text = concat!(
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"sk-proj-ABCDEFGHIJ1234567890abcdefghij"}}"#, "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":"sk-proj-ABCDEFGHIJ1234567890abcdefghij"}}"#, "\n"
        ).to_owned();
        for i in 0..5 {
            text.push_str(&format!("{}\n", serde_json::json!({"type":"event_msg","payload":{"type":"agent_message","message":format!("reply {i}")}})));
            fs::write(&path, &text).unwrap();
            let result = sync_vault_in(&home, &dir, false).unwrap();
            assert_eq!(result.redactions_applied, u64::from(i == 0));
            assert_eq!(result.status.total_redactions, 1);
            assert_eq!(result.status.recent_sessions[0].redactions, 1);
        }
        assert_eq!(sync_vault_in(&home, &dir, true).unwrap().redactions_applied, 0);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn enabling_redaction_protects_all_reads_of_old_unmasked_chats() {
        let home = temp_test_dir("redaction-toggle");
        let dir = home.join("vault");
        let (path, _) = rollout_paths(&home);
        let secret = "sk-proj-ABCDEFGHIJ1234567890abcdefghij";
        fs::write(&path, rollout("2026-11-10", &format!("rotate {secret}"), 1)).unwrap();
        update_vault_settings_at(&dir, None, Some(false), None).unwrap();
        let sync = sync_vault_in(&home, &dir, false).unwrap();
        assert!(sync.status.recent_sessions[0].first_prompt.contains(secret));
        let shard = month_shard_path(&dir, "2026-11");
        let bytes = fs::read(&shard).unwrap();
        let mut legacy: Value = serde_json::from_slice(&fs::read(manifest_path(&dir)).unwrap()).unwrap();
        let key = format!("codex:{THREAD}");
        legacy["sessions"][&key].as_object_mut().unwrap().remove("redactions");
        legacy["sessions"][&key]["project"] = "desk-organizer-application-suite".into();
        fs::write(manifest_path(&dir), legacy.to_string()).unwrap();
        let status = update_vault_settings_at(&dir, None, Some(true), None).unwrap();
        assert!(status.recent_sessions[0].first_prompt.contains("[REDACTED_SECRET]"));
        assert_eq!(status.recent_sessions[0].project.as_deref(), Some("desk-organizer-application-suite"));
        let rec = get_vault_session_at(&dir, &key).unwrap().unwrap();
        assert!(rec.turns.iter().all(|turn| !turn.text.contains(secret)));
        let search = search_vault_at(&dir, "rotate", None, 20).unwrap();
        assert!(search.hits[0].snippet.contains("[REDACTED_SECRET]"));
        assert_eq!(search_vault_at(&dir, "ABCDEFGHIJ", None, 20).unwrap().total_hits, 0);
        assert_eq!(search_vault_at(&dir, "REDACTED_SECRET", None, 20).unwrap().total_hits, 1);
        for format in [VaultExportFormat::ArchiveJsonl, VaultExportFormat::SftJsonl] {
            let result = export_vault_to_dir(&dir, &home.join("export"), format).unwrap();
            let text = fs::read_to_string(result.file_path).unwrap();
            assert!(text.contains("[REDACTED_SECRET]") && !text.contains(secret));
        }
        assert_eq!(fs::read(&shard).unwrap(), bytes);
        update_vault_settings_at(&dir, None, Some(false), None).unwrap();
        assert!(get_vault_session_at(&dir, &key).unwrap().unwrap().turns[0].text.contains(secret));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn enabling_redaction_masks_keys_cut_short_by_the_preview() {
        let home = temp_test_dir("redaction-preview");
        let dir = home.join("vault");
        let (path, next) = rollout_paths(&home);
        let secret = "sk-proj-ABCDEFGHIJ1234567890abcdefghij";
        let pem = "-----BEGIN PRIVATE KEY----- exposed";
        fs::write(path, rollout("2026-11-10", &format!("{} {secret}", "x".repeat(90)), 1)).unwrap();
        fs::write(next, rollout("2026-12-10", &format!("{} {pem} {} -----END PRIVATE KEY-----", "x".repeat(65), "x".repeat(60)), 1)).unwrap();
        update_vault_settings_at(&dir, None, Some(false), None).unwrap();
        let prior = sync_vault_in(&home, &dir, false).unwrap().status;
        assert!(prior.recent_sessions[0].first_prompt.contains("exposed"));
        assert!(prior.recent_sessions[1].first_prompt.contains("ABCDEFGHIJ"));
        let masked = update_vault_settings_at(&dir, None, Some(true), None).unwrap();
        assert!(!masked.recent_sessions[0].first_prompt.contains("exposed"));
        assert!(!masked.recent_sessions[1].first_prompt.contains("ABCDEFGHIJ"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn secret_redaction_scrubs_api_keys_and_preserves_normal_text() {
        let sample = concat!(
            "이 설정 봐줘: ANTHROPIC=sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456 ",
            "OPENAI=sk-proj-ABCDEFGHIJ1234567890abcdefghij ",
            "GOOGLE=AIzaSyD1234567890abcdefghijklmnopqrs ",
            "GH=ghp_1234567890abcdefghijklmnopqrstuv ",
            "AWS=AKIAIOSFODNN7EXAMPLE ",
            "TG=123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw ",
            "HDR=Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9abcdef ",
            "normal_code=let x = 42;"
        );
        let (cleaned, hits) = redact_secrets_in_text(sample);
        assert!(hits >= 7, "expected >=7 redactions, got {hits}: {cleaned}");
        assert!(!cleaned.contains("sk-ant-api03"));
        assert!(!cleaned.contains("sk-proj-"));
        assert!(!cleaned.contains("AIzaSyD"));
        assert!(!cleaned.contains("ghp_1234"));
        assert!(!cleaned.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!cleaned.contains("AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"));
        assert!(!cleaned.contains("eyJhbGciOiJIUzI1NiIs"));
        assert!(cleaned.contains("normal_code=let x = 42;"));
        assert!(cleaned.contains("이 설정 봐줘:"));

        // Regression test: Hangul UTF-8 multi-byte chars crossing start+64 after "data:" with ";base64," later in string
        let hangul_edge = format!(
            "참고 data: 여기 한글이 아주 길게 이어져서 64바이트 경계에 정확히 걸리도록 테스트합니다 그리고 뒤에 data:image/png;base64,{}",
            "A".repeat(200)
        );
        let (stripped, _) = redact_secrets_in_text(&hangul_edge);
        assert!(stripped.contains("[BASE64_MEDIA_OMITTED]"));
        assert!(stripped.contains("참고 data: 여기 한글이"));
    }

    #[test]
    fn vault_sync_preserves_sessions_after_source_deletion_and_exports_sft() {
        let root = temp_test_dir("e2e");
        let home = root.join("home");
        let vault_dir = root.join("vault");
        let export_dir = root.join("export");

        // 1. Create synthetic Claude, Codex (.jsonl.zst), and Antigravity transcripts
        let claude_dir = home.join(".claude/projects/demo-proj");
        fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("sess-claude-1.jsonl");
        fs::write(
            &claude_file,
            concat!(
                "{\"type\":\"user\",\"sessionId\":\"c-1\",\"cwd\":\"/Users/me/nocap\",\"timestamp\":\"2026-11-15T10:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"러스트로 개인 AI 볼트 만들어줘 sk-ant-api03-1234567890abcdefghijklmnop\"}}\n",
                "{\"type\":\"assistant\",\"sessionId\":\"c-1\",\"timestamp\":\"2026-11-15T10:00:05Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-4-5\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"secret thought\"},{\"type\":\"tool_use\",\"name\":\"Edit\",\"input\":{\"huge\":\"ignored\"}}]}}\n",
                "{\"type\":\"user\",\"sessionId\":\"c-1\",\"timestamp\":\"2026-11-15T10:00:06Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"MEGA HUGE TOOL OUTPUT THAT MUST BE STRIPPED\"}]}}\n",
                "{\"type\":\"assistant\",\"sessionId\":\"c-1\",\"timestamp\":\"2026-11-15T10:00:10Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-4-5\",\"content\":[{\"type\":\"text\",\"text\":\"네, zstd 월별 샤드로 깔끔하게 구현했습니다!\"}]}}\n"
            ),
        )
        .unwrap();

        let codex_arch = home.join(".codex/archived_sessions");
        fs::create_dir_all(&codex_arch).unwrap();
        let codex_jsonl = concat!(
            "{\"timestamp\":\"2026-10-05T08:00:00Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"x-1\",\"cwd\":\"/Users/me/my-app\"}}\n",
            "{\"timestamp\":\"2026-10-05T08:00:01Z\",\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6-codex\"}}\n",
            "{\"timestamp\":\"2026-10-05T08:00:02Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"성능 최적화 해줘\"}}\n",
            "{\"timestamp\":\"2026-10-05T08:00:02Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"성능 최적화 해줘\"}]}}\n",
            "{\"timestamp\":\"2026-10-05T08:00:08Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"병렬 스캐너로 10배 빠르게 개선했습니다.\"}]}}\n"
        );
        let codex_zst_path = codex_arch.join("rollout-x1.jsonl.zst");
        fs::write(
            &codex_zst_path,
            compress_to_vec(codex_jsonl.as_bytes(), CompressionLevel::Fastest),
        )
        .unwrap();

        let ag_logs = home.join(".gemini/antigravity/brain/ag-uuid-1/.system_generated/logs");
        fs::create_dir_all(&ag_logs).unwrap();
        fs::write(
            ag_logs.join("transcript.jsonl"),
            concat!(
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"created_at\":\"2026-12-09T12:00:00Z\",\"content\":\"<USER_REQUEST>애니메이션 추가해줘</USER_REQUEST>\"}\n",
                "{\"type\":\"GENERIC\",\"source\":\"MODEL\",\"created_at\":\"2026-12-09T12:00:02Z\",\"content\":\"HUGE GENERIC TOOL DUMP\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon\",\"created_at\":\"2026-12-09T12:00:05Z\",\"content\":\"Ken Burns와 60fps 파티클 모션을 반영했습니다!\",\"tool_calls\":[{\"name\":\"edit_file\"}]}\n"
            ),
        )
        .unwrap();

        // 2. First sync archives all 3 sessions cleanly
        let r1 = sync_vault_in(&home, &vault_dir, false).unwrap();
        assert_eq!(r1.scanned_files, 3);
        assert_eq!(r1.parsed_files, 3);
        assert_eq!(r1.new_sessions, 3);
        assert_eq!(r1.status.total_sessions, 3);
        assert_eq!(r1.status.preserved_after_deletion, 0);
        assert!(r1.redactions_applied >= 1);

        // Verify Claude session redacted secret & stripped tool_result
        let c_rec = get_vault_session_at(&vault_dir, "claude:c-1")
            .unwrap()
            .expect("claude session present");
        assert_eq!(c_rec.turns.len(), 2);
        assert!(c_rec.turns[0].text.contains("[REDACTED_SECRET]"));
        assert!(!c_rec.turns[0].text.contains("sk-ant-api03"));
        assert_eq!(c_rec.turns[1].tools, vec!["Edit"]);

        // Verify Codex deduplicated user_message + response_item
        let x_rec = get_vault_session_at(&vault_dir, "codex:x-1")
            .unwrap()
            .expect("codex session present");
        assert_eq!(x_rec.user_turns, 1);
        assert_eq!(x_rec.assistant_turns, 1);

        // 3. Second sync with no changes skips all files (incremental!)
        let r2 = sync_vault_in(&home, &vault_dir, false).unwrap();
        assert_eq!(r2.parsed_files, 0);
        assert_eq!(r2.skipped_unchanged, 3);
        assert_eq!(r2.months_written, 0);

        // 4. Delete original Claude & Codex source files (simulating app log rotation!)
        fs::remove_file(&claude_file).unwrap();
        fs::remove_file(&codex_zst_path).unwrap();

        let r3 = sync_vault_in(&home, &vault_dir, false).unwrap();
        assert_eq!(r3.status.total_sessions, 3, "Vault must NEVER lose deleted sessions");
        assert_eq!(r3.status.preserved_after_deletion, 2);

        // 5. Search still finds deleted session content!
        let search = search_vault_at(&vault_dir, "볼트", None, 20).unwrap();
        assert_eq!(search.total_hits, 1);
        assert_eq!(search.hits[0].session_key, "claude:c-1");
        assert!(search.hits[0].source_deleted);

        // 6. Export SFT JSONL & verify ChatML structure
        let exp = export_vault_to_dir(&vault_dir, &export_dir, VaultExportFormat::SftJsonl).unwrap();
        assert_eq!(exp.sessions_exported, 3);
        assert_eq!(exp.turns_exported, 6);
        let sft_raw = fs::read_to_string(&exp.file_path).unwrap();
        let lines: Vec<&str> = sft_raw.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in lines {
            let v: Value = serde_json::from_str(line).unwrap();
            let msgs = v["messages"].as_array().unwrap();
            assert_eq!(msgs[0]["role"], "user");
            assert_eq!(msgs[1]["role"], "assistant");
        }

        let _ = fs::remove_dir_all(&root);
    }
}
