use std::{cmp::Reverse, collections::{HashMap, HashSet}, sync::{Arc, Mutex, MutexGuard}};
use chat_protocol::{
    AlertCursor, ApplyOutcome, ChatItem, ChatItemKind, CookOrderProjection, HarnessEvent, HarnessThreadSummary, MobileAlert,
    MobileAlertTarget, OrderedThreadState, Provider, ProviderCapabilities, RemoteSessionTranscript, SubscribeTarget,
    ThreadRunStatus, ThreadSnapshot, WsServerMsg,
};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;
use crate::client::{NormalizedEndpoints, normalize_endpoints};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectionStatus {
    #[default]
    Disconnected, Connecting, Connected,
    Reconnecting { attempt: u32, retry_in_ms: u64 },
    AuthRevoked, UpdateRequired,
    RepairRequired { message: String },
    Error { message: String },
}

const UPDATE_REQUIRED: &str = "This app and your Mac run incompatible nocap versions. Update both to reconnect.";

#[derive(Debug, Clone, Serialize)]
pub struct CommandAckState {
    pub command_id: String, pub ok: bool, pub error: Option<String>,
    pub thread_id: Option<String>, pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteRecentSession {
    pub id: String, pub provider: String, pub title: String,
    #[serde(default)] pub cwd: Option<String>,
    #[serde(default)] pub project: Option<String>,
    #[serde(default)] pub model: Option<String>,
    #[serde(default)] pub updated_at: Option<String>,
    pub resume_id: String,
    #[serde(default = "yes")] pub cli_resumable: bool,
    #[serde(default)] pub message_count: u32,
    #[serde(default)] pub preview: Option<String>,
    #[serde(default)] pub status: String,
    #[serde(default)] pub turn_completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_activity: Option<String>,
    #[serde(default)] pub revision: u64,
}
fn yes() -> bool { true }
fn is_false(v: &bool) -> bool { !*v }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentWorkspace {
    pub path: String,
    #[serde(default)] pub project: String,
    #[serde(default)] pub provider: String,
}

fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned>(source: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<Value>>::deserialize(source)?.unwrap_or_default().into_iter().filter_map(|e| serde_json::from_value(e).ok()).collect())
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteBootstrapDevice {
    #[serde(default)] pub allow_write: bool,
    #[serde(default)] pub allow_approvals: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteBootstrap {
    #[serde(default)] pub endpoints: Vec<String>,
    #[serde(default)] pub device: Option<RemoteBootstrapDevice>,
    #[serde(default, deserialize_with = "readable")] pub capabilities: Vec<ProviderCapabilities>,
    #[serde(default, deserialize_with = "readable")] pub cook_order: Vec<CookOrderProjection>,
    #[serde(default, deserialize_with = "readable")] pub threads: Vec<HarnessThreadSummary>,
    #[serde(default, deserialize_with = "readable")] pub recent_sessions: Vec<RemoteRecentSession>,
    #[serde(default, deserialize_with = "readable")] pub recent_cwds: Vec<RecentWorkspace>,
    #[serde(default)] pub alert_head: Option<AlertCursor>,
    #[serde(default)] pub bot_decision_revision: Option<u64>,
    #[serde(default, deserialize_with = "readable")] pub recent_alerts: Vec<MobileAlert>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalHead {
    epoch: String,
    seq: u64,
    ids: Vec<String>,
}

impl RemoteBootstrap {
    // The Mac filters out resolved requests. Only a complete set from this poll (before merging
    // with socket history) identifies the pending requests of a thread we aren't subscribed to.
    fn approval_heads(&self) -> HashMap<String, ApprovalHead> {
        let mut heads = HashMap::new();
        let Some(cursor) = &self.alert_head else { return heads };
        for thread in self.threads.iter().filter(|t| t.pending_approval_count > 0) {
            let mut ids = Vec::new();
            for alert in &self.recent_alerts {
                if let MobileAlertTarget::Thread { thread_id, thread_epoch: Some(epoch), approval_id: Some(id) } = &alert.target
                    && alert.stream_id == cursor.stream_id && alert.seq <= cursor.seq
                    && *thread_id == thread.thread_id && *epoch == thread.epoch
                    && alert.approval_opened_seq.is_some_and(|seq| seq <= thread.last_seq)
                {
                    ids.push(id.clone());
                }
            }
            ids.sort_unstable();
            ids.dedup();
            if ids.len() == thread.pending_approval_count {
                heads.insert(thread.thread_id.clone(), ApprovalHead { epoch: thread.epoch.clone(), seq: thread.last_seq, ids });
            }
        }
        heads
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MobileUiState {
    pub version: u64,
    pub connection: ConnectionStatus,
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub advertised_endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub allow_write: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub allow_approvals: Option<bool>,
    pub epoch: Option<String>,
    pub capabilities: Vec<ProviderCapabilities>,
    pub cook_order: Vec<CookOrderProjection>,
    pub threads: Vec<HarnessThreadSummary>,
    #[serde(default)] pub recent_sessions: Vec<RemoteRecentSession>,
    #[serde(default)] pub recent_cwds: Vec<RecentWorkspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub alert_head: Option<AlertCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bot_decision_revision: Option<u64>,
    pub approval_sync: u64,
    #[serde(skip_serializing_if = "HashMap::is_empty")] pub approval_heads: HashMap<String, ApprovalHead>,
    #[serde(default)] pub recent_alerts: Vec<MobileAlert>,
    pub selected_thread_id: Option<String>,
    pub active_snapshot: Option<ThreadSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub watched_session: Option<RemoteSessionTranscript>,
    #[serde(default, skip_serializing_if = "is_false")] pub watched_session_ended: bool,
    pub pending_approvals_total: usize,
    pub last_error: Option<String>,
    pub last_command_ack: Option<CommandAckState>,
}

// Zero-clone borrowed projection matching `MobileUiState`'s exact wire schema.
#[derive(Serialize)]
struct UiSnapshotView<'a> {
    version: u64,
    connection: &'a ConnectionStatus,
    endpoint: &'a Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub advertised_endpoints: &'a Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")] allow_write: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")] allow_approvals: Option<bool>,
    epoch: &'a Option<String>,
    capabilities: &'a [ProviderCapabilities],
    cook_order: &'a [CookOrderProjection],
    threads: &'a [HarnessThreadSummary],
    recent_sessions: &'a [RemoteRecentSession],
    recent_cwds: &'a [RecentWorkspace],
    #[serde(skip_serializing_if = "Option::is_none")] alert_head: &'a Option<AlertCursor>,
    #[serde(skip_serializing_if = "Option::is_none")] bot_decision_revision: Option<u64>,
    approval_sync: u64,
    #[serde(skip_serializing_if = "HashMap::is_empty")] approval_heads: &'a HashMap<String, ApprovalHead>,
    recent_alerts: &'a [MobileAlert],
    selected_thread_id: &'a Option<String>,
    active_snapshot: Option<&'a ThreadSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")] watched_session: &'a Option<RemoteSessionTranscript>,
    #[serde(default, skip_serializing_if = "is_false")] pub watched_session_ended: bool,
    pending_approvals_total: usize,
    last_error: &'a Option<String>,
    last_command_ack: &'a Option<CommandAckState>,
}

#[optimize(speed)]
fn timestamp_key(time: &str) -> Option<(i64, &str)> {
    let n = |r: std::ops::Range<usize>| time.get(r)?.parse::<i64>().ok();
    let (mut y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let tail = time.get(19..)?;
    let z = tail.find(['Z', '+', '-'])?;
    let frac = tail[..z].strip_prefix('.').unwrap_or("").trim_end_matches('0');
    let offset = match &tail[z..] {
        "Z" => 0,
        tz => (if tz.starts_with('-') { -1 } else { 1 }) * (tz.get(1..3)?.parse::<i64>().ok()? * 60 + tz.get(4..6)?.parse::<i64>().ok()?),
    };
    y -= i64::from(mo <= 2);
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    Some((days * 86400 + h * 3600 + (mi - offset) * 60 + s, frac))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Timestamp<'a> { Raw(&'a str), Utc(i64, &'a str) }
impl<'a> Timestamp<'a> {
    fn of(raw: &'a str) -> Self { timestamp_key(raw).map_or(Self::Raw(raw), |(s, f)| Self::Utc(s, f)) }
}

#[optimize(speed)]
fn sort_thread_summaries(threads: &mut [HarnessThreadSummary]) -> usize {
    fn key(t: &HarnessThreadSummary) -> (u8, Reverse<Timestamp<'_>>, &str) {
        let rank = match t.status { ThreadRunStatus::NeedsApproval => 0, ThreadRunStatus::Running | ThreadRunStatus::Stopping => 1, _ => 2 };
        (rank, Reverse(Timestamp::of(&t.updated_at)), &t.thread_id)
    }
    threads.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
    threads.iter().fold(0usize, |acc, t| acc.saturating_add(t.pending_approval_count))
}

fn derive_workspaces(threads: &[HarnessThreadSummary], sessions: &[RemoteRecentSession]) -> Vec<RecentWorkspace> {
    let mut cands: Vec<_> = threads.iter().map(|t| (Timestamp::of(&t.updated_at), t.cwd.as_deref(), None, t.provider.as_str()))
        .chain(sessions.iter().map(|s| (Timestamp::of(s.updated_at.as_deref().unwrap_or_default()), s.cwd.as_deref(), s.project.as_deref(), s.provider.as_str())))
        .collect();
    cands.sort_by(|a, b| b.0.cmp(&a.0));
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for (_, path, project, provider) in cands {
        let Some(path) = path.map(str::trim).filter(|p| !p.is_empty()) else { continue };
        if !seen.insert((path, provider)) { continue; }
        let trimmed = path.trim_end_matches('/');
        let project = project
            .or_else(|| {
                trimmed
                    .as_bytes()
                    .rsplit_once(|&b| b == b'/')
                    .and_then(|(_, base)| std::str::from_utf8(base).ok())
                    .or(Some(trimmed))
            })
            .unwrap_or_default()
            .to_owned();
        out.push(RecentWorkspace { path: path.to_owned(), project, provider: provider.to_owned() });
    }
    out
}

impl MobileUiState {
    fn advance_alert_head(&mut self, stream_id: &str, seq: u64) -> bool {
        if let Some(head) = &mut self.alert_head && head.stream_id == stream_id {
            if seq <= head.seq { return false; }
            head.seq = seq;
        } else {
            self.recent_alerts.clear();
            self.alert_head = Some(AlertCursor { stream_id: stream_id.into(), seq });
        }
        true
    }

    #[optimize(speed)]
    fn merge_alert(&mut self, alert: MobileAlert) -> bool {
        const CAP: usize = 64;
        let head_changed = self.advance_alert_head(&alert.stream_id, alert.seq);
        let Err(idx) = self.recent_alerts.binary_search_by_key(&alert.seq, |e| e.seq) else { return head_changed };
        if idx == 0 && self.recent_alerts.len() == CAP { return head_changed; }
        self.recent_alerts.insert(idx, alert);
        if self.recent_alerts.len() > CAP {
            self.recent_alerts.try_remove(0);
        }
        true
    }
}

enum SnapshotWait { Deferred, Requested }

#[derive(Default)]
struct Inner {
    ui: MobileUiState,
    has_bootstrap_order: bool,
    awaiting_initial_order: bool,
    ordered: HashMap<String, OrderedThreadState>,
    awaiting_snapshot: HashMap<String, SnapshotWait>,
    // Threads missing an event, with copies of the later events their reducer is holding. Replacing the
    // snapshot discards the reducer's own buffer, and the Mac has already sent those events.
    gap_buffered: HashMap<String, Vec<HarnessEvent>>,
    discovered: HashSet<String>,
    // Kept through one poll that did not list them. The next poll without them, 200 or 304, evicts them.
    grace_evict_on_next_poll: HashSet<String>,
    watch_target: Option<(Provider, String)>,
    watch_version: u64,
    needs_watch_resync: bool,
    accepted_sessions: HashMap<(String, String), AcceptedSessionStatus>,
    threads_dirty: bool,
    cwds_dirty: bool,
    derived_cwds: Vec<RecentWorkspace>,
    cached_json: Option<(u64, Arc<String>)>,
    // Length of the last JSON handed to the app. The next one is nearly the same size.
    json_len: usize,
    // Chats the connection was told to follow, latest last. The last one is the only one it can still be following.
    opened: Vec<String>,
}

const MAX_ACCEPTED_SESSIONS: usize = 256;

#[derive(Clone)]
struct AcceptedSessionStatus {
    revision: u64,
    // A newer legacy poll can advance the status without supplying a new revision.
    highest_revision: u64,
    preview: Option<String>,
    status: String,
    turn_completed: bool,
    live_activity: Option<String>,
    updated_at: Option<String>,
    last_watched: u64,
}

impl AcceptedSessionStatus {
    fn from_row(row: &RemoteRecentSession, highest_revision: u64, last_watched: u64) -> Self {
        Self {
            revision: row.revision, highest_revision: highest_revision.max(row.revision),
            preview: row.preview.clone(),
            status: row.status.clone(), turn_completed: row.turn_completed,
            live_activity: row.live_activity.clone(), updated_at: row.updated_at.clone(), last_watched,
        }
    }

    fn apply_to(&self, row: &mut RemoteRecentSession) {
        row.revision = self.revision;
        row.preview.clone_from(&self.preview);
        row.status.clone_from(&self.status);
        row.turn_completed = self.turn_completed;
        row.live_activity.clone_from(&self.live_activity);
        if self.updated_at.is_some() { row.updated_at.clone_from(&self.updated_at); }
    }

    fn supersedes_poll(&self, row: &RemoteRecentSession) -> bool {
        if row.revision > 0 { return self.highest_revision >= row.revision; }
        match (&self.updated_at, &row.updated_at) {
            (Some(accepted), Some(polled)) => Timestamp::of(accepted) >= Timestamp::of(polled),
            (Some(_), None) => true,
            (None, None) if self.highest_revision > 0 => true,
            (None, _) => self.turn_completed && !row.turn_completed,
        }
    }
}

impl RemoteRecentSession {
    fn keys(&self) -> impl Iterator<Item = (String, String)> + '_ {
        std::iter::once(&self.id)
            .chain(Some(&self.resume_id).filter(|id| !id.is_empty() && *id != &self.id))
            .map(|id| (self.provider.to_ascii_lowercase(), id.clone()))
    }
}

/// Collapses whitespace and keeps the first `limit` characters without scanning the rest.
fn preview_text(text: &str, limit: usize) -> String {
    let (mut out, mut left) = (String::new(), limit);
    for word in text.split_whitespace() {
        let separator = if out.is_empty() { "" } else { " " };
        for c in separator.chars().chain(word.chars()) {
            if left == 0 { return out; }
            out.push(c);
            left -= 1;
        }
    }
    out
}

/// What idle chats may keep in full, by estimate. The open chat and the one opened before it do not count.
/// Fits one very large swarm chat or a couple dozen ordinary ones.
const MAX_IDLE_SNAPSHOT_BYTES: usize = 32 << 20;
/// What a chat past that budget keeps, so that it opens on its newest items while the rest is fetched again.
const IDLE_TAIL_BYTES: usize = 128 << 10;

/// Estimated heap size. A map allocates nodes of eleven entries, so small objects cost far more than their text.
fn value_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Array(list) => list.iter().map(|v| size_of::<Value>() + value_bytes(v)).sum(),
        Value::Object(map) => map.len().div_ceil(11) * 640 + map.iter().map(|(key, v)| key.len() + value_bytes(v)).sum::<usize>(),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

fn item_bytes(item: &ChatItem) -> usize {
    size_of::<ChatItem>() + item.text.len() + item.diff.as_deref().map_or(0, str::len)
        + item.command.as_deref().map_or(0, str::len) + value_bytes(&item.metadata)
}

fn snapshot_bytes(snapshot: &ThreadSnapshot) -> usize {
    snapshot.latest_diff.as_deref().map_or(0, str::len) + snapshot.items.iter().map(item_bytes).sum::<usize>()
}

/// Keeps a chat's newest items, at least one. The sequence number is reset because the app takes a snapshot that
/// has caught up with its thread for complete, and would conclude that a sent message never arrived.
fn shortened(mut snapshot: ThreadSnapshot) -> ThreadSnapshot {
    let mut room = IDLE_TAIL_BYTES;
    let fitting = snapshot.items.iter().rev()
        .take_while(|item| {
            let left = room.checked_sub(item_bytes(item));
            room = left.unwrap_or(0);
            left.is_some()
        })
        .count();
    let cut = snapshot.items.len().saturating_sub(fitting.max(1));
    snapshot.items.drain(..cut);
    snapshot.items.shrink_to_fit();
    snapshot.latest_diff = None;
    snapshot.seq = 0;
    snapshot
}

#[optimize(speed)]
fn update_summary_in(
    ui: &mut MobileUiState, discovered: &mut HashSet<String>,
    threads_dirty: &mut bool, cwds_dirty: &mut bool, summary: &HarnessThreadSummary,
) {
    if let Some(old) = ui.threads.iter_mut().find(|t| t.thread_id == summary.thread_id) {
        if old.epoch == summary.epoch && old.last_seq > summary.last_seq { return; }
        if old.status != summary.status || old.updated_at != summary.updated_at || old.pending_approval_count != summary.pending_approval_count {
            *threads_dirty = true;
        }
        if old.cwd != summary.cwd || old.updated_at != summary.updated_at { *cwds_dirty = true; }
        // Streaming events only advance these two fields, so reuse their storage before cloning the row.
        old.last_seq = summary.last_seq;
        if old.updated_at != summary.updated_at { old.updated_at.clone_from(&summary.updated_at); }
        if *old != *summary { *old = summary.clone(); }
    } else {
        discovered.insert(summary.thread_id.clone());
        ui.threads.push(summary.clone());
        *threads_dirty = true;
        *cwds_dirty = true;
    }
}

impl Inner {
    fn bump(&mut self) { self.ui.version += 1; self.cached_json = None; }
    fn ensure_threads_sorted(&mut self) {
        if self.threads_dirty {
            self.ui.pending_approvals_total = sort_thread_summaries(&mut self.ui.threads);
            self.threads_dirty = false;
        }
    }
    fn cursor(&self, id: &str) -> SubscribeTarget {
        let cached = self.ordered.get(id).filter(|_| !self.awaiting_snapshot.contains_key(id));
        SubscribeTarget { thread_id: id.into(), epoch: cached.map(|s| s.epoch().into()), after_seq: cached.map_or(0, OrderedThreadState::last_seq) }
    }
    fn resync(&mut self, id: String) -> Vec<SubscribeTarget> {
        // A late frame invalidates the cached cursor even after the user left the chat.
        let std::collections::hash_map::Entry::Vacant(wait) = self.awaiting_snapshot.entry(id.clone()) else { return Vec::new() };
        if self.ui.selected_thread_id.as_ref() != Some(&id) {
            wait.insert(SnapshotWait::Deferred);
            return Vec::new();
        }
        wait.insert(SnapshotWait::Requested);
        self.bump();
        vec![self.cursor(&id)]
    }
    /// Runs when the connection turns to another chat. Chats opened before the last two stay whole while they fit
    /// in `budget`, latest first, and the others are shortened. A shortened chat waits for a snapshot, so what still
    /// arrives for it is dropped and opening it again subscribes without a cursor.
    fn follow_selected(&mut self, budget: usize) {
        let Some(id) = &self.ui.selected_thread_id else { return };
        if self.opened.last() == Some(id) { return; }
        self.opened.retain(|open| open != id && self.ordered.contains_key(open));
        self.opened.push(id.clone());
        let settled = self.opened.len().saturating_sub(2);
        let mut idle: Vec<_> = self.ordered.iter()
            .filter(|(id, _)| !self.gap_buffered.contains_key(*id))
            .map(|(id, st)| (self.opened.iter().position(|open| open == id), id, st))
            .filter(|(at, ..)| at.is_none_or(|at| at < settled))
            .collect();
        idle.sort_unstable_by_key(|(at, ..)| Reverse(*at));
        let mut room = budget;
        let past: Vec<String> = idle.into_iter().filter_map(|(_, id, st)| {
            let bytes = snapshot_bytes(&st.snapshot);
            if bytes > room.max(IDLE_TAIL_BYTES) { return Some(id.clone()); }
            room = room.saturating_sub(bytes);
            None
        }).collect();
        for id in past {
            let Some(st) = self.ordered.remove(&id) else { continue };
            self.ordered.insert(id.clone(), OrderedThreadState::from_snapshot(shortened(st.snapshot)));
            self.awaiting_snapshot.insert(id, SnapshotWait::Deferred);
        }
    }
    fn forget(&mut self, id: &str) {
        self.ui.threads.retain(|t| t.thread_id != id);
        self.ordered.remove(id);
        self.awaiting_snapshot.remove(id);
        self.gap_buffered.remove(id);
        self.discovered.remove(id);
        self.grace_evict_on_next_poll.remove(id);
        if self.ui.selected_thread_id.as_deref() == Some(id) { self.ui.selected_thread_id = None; }
        self.threads_dirty = true;
        self.cwds_dirty = true;
    }

    fn remember_session(&mut self, key: (String, String), status: &AcceptedSessionStatus) {
        if self.accepted_sessions.len() == MAX_ACCEPTED_SESSIONS && !self.accepted_sessions.contains_key(&key) {
            // A long inbox poll must not evict the history of sessions the user watched.
            if status.last_watched == 0 { return; }
            if let Some((oldest, _)) = self.accepted_sessions.iter().min_by_key(|(_, s)| s.last_watched) {
                let oldest = oldest.clone();
                self.accepted_sessions.remove(&oldest);
            }
        }
        self.accepted_sessions.insert(key, status.clone());
    }

    fn reconcile_recent(&mut self, row: &mut RemoteRecentSession) {
        let prior = row.keys().filter_map(|key| self.accepted_sessions.get(&key))
            .max_by_key(|s| (s.highest_revision, s.last_watched));
        let accepted = match prior {
            Some(prior) if prior.supersedes_poll(row) => {
                // Equal revisions may carry a better server snippet. Older polls must keep the accepted one.
                let older = row.revision < prior.highest_revision ||
                    row.updated_at.as_deref().map(Timestamp::of) < prior.updated_at.as_deref().map(Timestamp::of);
                let mut accepted = prior.clone();
                if !older { accepted.preview.clone_from(&row.preview); }
                accepted.apply_to(row);
                accepted
            }
            Some(prior) => AcceptedSessionStatus::from_row(row, prior.highest_revision, prior.last_watched),
            None if row.revision > 0 => AcceptedSessionStatus::from_row(row, 0, 0),
            None => return,
        };
        for key in row.keys() { self.remember_session(key, &accepted); }
    }

    /// Returns the accepted-session key when a watched frame is neither foreign nor stale.
    fn admitted_session_key(&self, provider: Provider, id: &str, revision: u64, updated_at: Option<&str>) -> Option<(String, String)> {
        if !self.watch_target.as_ref().is_some_and(|(p, watched)| *p == provider && watched.as_str() == id) {
            return None;
        }
        let key = (provider.as_str().to_owned(), id.to_owned());
        let row = self.ui.recent_sessions.iter().find(|row| {
            row.provider.eq_ignore_ascii_case(&key.0) && (row.id == key.1 || row.resume_id == key.1)
        });
        let prior = self.accepted_sessions.get(&key);
        let floor = prior.map_or(0, |s| s.highest_revision).max(row.map_or(0, |r| r.revision));
        if revision < floor { return None; }
        if let Some(prior) = prior
            && prior.revision == 0 && revision == prior.highest_revision
            && let (Some(previous), Some(incoming)) = (prior.updated_at.as_deref(), updated_at)
            && Timestamp::of(previous) > Timestamp::of(incoming)
        {
            return None;
        }
        Some(key)
    }

    fn accept_transcript(&mut self, tr: RemoteSessionTranscript) -> bool {
        let Some(key) = self.admitted_session_key(tr.provider, &tr.id, tr.revision, tr.updated_at.as_deref()) else { return false };
        let changed = self.ui.watched_session_ended || self.ui.watched_session.as_ref() != Some(&tr);
        self.install_transcript(key, tr, changed)
    }

    fn install_transcript(&mut self, key: (String, String), tr: RemoteSessionTranscript, mut changed: bool) -> bool {
        let row = self.ui.recent_sessions.iter_mut().find(|row| {
            row.provider.eq_ignore_ascii_case(&key.0) && (row.id == tr.id || row.resume_id == tr.id)
        });
        let prior = self.accepted_sessions.get(&key);
        let accepted = AcceptedSessionStatus {
            revision: tr.revision, highest_revision: tr.revision, status: tr.status.clone(),
            preview: tr.items.iter().rev().find(|it| it.kind == ChatItemKind::Message && !it.text.trim().is_empty())
                .map(|msg| preview_text(&msg.text, 160))
                .or_else(|| row.as_ref()?.preview.clone()).or_else(|| prior?.preview.clone()),
            turn_completed: tr.turn_completed, live_activity: tr.live_activity.clone(),
            updated_at: tr.updated_at.clone().or_else(|| row.as_ref()?.updated_at.clone())
                .or_else(|| prior?.updated_at.clone()),
            last_watched: self.ui.version + 1,
        };
        if let Some(row) = row {
            let before = row.clone();
            accepted.apply_to(row);
            changed |= *row != before;
            self.cwds_dirty |= row.updated_at != before.updated_at;
            let alias = row.keys().find(|alias| *alias != key);
            if let Some(alias) = alias { self.remember_session(alias, &accepted); }
        }
        self.remember_session(key, &accepted);
        self.needs_watch_resync = false;
        self.ui.watched_session_ended = false;
        self.ui.watched_session = Some(tr);
        changed
    }
}

#[derive(Default)]
pub struct MobileStateStore(Mutex<Inner>);

impl std::fmt::Debug for MobileStateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        f.debug_struct("MobileStateStore")
            .field("version", &inner.ui.version)
            .field("connection", &inner.ui.connection)
            .field("selected_thread_id", &inner.ui.selected_thread_id)
            .field_with("threads", |f| write!(f, "{} cached", inner.ui.threads.len()))
            .finish()
    }
}

impl MobileStateStore {
    fn lock(&self) -> MutexGuard<'_, Inner> { self.0.lock().unwrap_or_else(|e| e.into_inner()) }
    pub fn version(&self) -> u64 { self.lock().ui.version }
    pub(crate) fn current_epoch(&self) -> Option<String> { self.lock().ui.epoch.clone() }

    pub(crate) fn begin_connection(&self, endpoint: String) {
        let mut inner = self.lock();
        if inner.ui.endpoint.as_ref().is_some_and(|old| old != &endpoint) {
            let v = inner.ui.version;
            *inner = Inner::default();
            inner.ui.version = v;
        }
        inner.ui.endpoint = Some(endpoint);
        inner.ui.allow_write = None;
        inner.ui.allow_approvals = None;
        inner.ui.connection = ConnectionStatus::Connecting;
        inner.ui.last_error = None;
        inner.bump();
    }

    pub fn set_connection(&self, status: ConnectionStatus) {
        self.set_connection_details(status, None, None);
    }

    // Switching paths to the same Mac must preserve the selected thread and replay cursors.
    pub(crate) fn set_connection_details(&self, status: ConnectionStatus, active: Option<&str>, error: Option<&str>) {
        let mut inner = self.lock();
        if status == ConnectionStatus::AuthRevoked && inner.ui.connection != status {
            let (endpoint, version) = (inner.ui.endpoint.take(), inner.ui.version + 1);
            *inner = Inner::default();
            inner.ui = MobileUiState { endpoint, version, connection: status, last_error: Some("Device authorization revoked".into()), ..Default::default() };
            return;
        }
        let clear_perms = status != ConnectionStatus::Connected && (inner.ui.allow_write.is_some() || inner.ui.allow_approvals.is_some());
        let mut changed = inner.ui.connection != status;
        if let Some(endpoint) = active && inner.ui.endpoint.as_deref() != Some(endpoint) {
            inner.ui.endpoint = Some(endpoint.into());
            changed = true;
        }
        if let Some(error) = error && inner.ui.last_error.as_deref() != Some(error) {
            inner.ui.last_error = Some(error.into());
            changed = true;
        }
        if clear_perms { (inner.ui.allow_write, inner.ui.allow_approvals) = (None, None); }
        if changed {
            match &status {
                ConnectionStatus::Error { message } => inner.ui.last_error = Some(message.clone()),
                ConnectionStatus::UpdateRequired => inner.ui.last_error = Some(UPDATE_REQUIRED.into()),
                ConnectionStatus::Connected | ConnectionStatus::RepairRequired { .. } => inner.ui.last_error = None,
                _ => {}
            }
            inner.ui.connection = status;
        }
        if changed || clear_perms { inner.bump(); }
    }

    /// Publishes the path that won a parallel dial, keeping the selected thread and replay cursors.
    pub(crate) fn set_active_endpoint(&self, endpoint: &str) {
        let mut inner = self.lock();
        if inner.ui.endpoint.as_deref() != Some(endpoint) {
            inner.ui.endpoint = Some(endpoint.into());
            inner.bump();
        }
    }

    #[optimize(speed)]
    pub fn apply_server_msg(&self, msg: WsServerMsg) -> Vec<SubscribeTarget> {
        let mut inner = self.lock();
        match msg {
            WsServerMsg::Hello { epoch, capabilities, cook_order, threads, .. } => {
                if inner.ui.connection != ConnectionStatus::Connected || inner.ui.epoch.as_ref() != Some(&epoch) {
                    inner.has_bootstrap_order = false;
                    inner.awaiting_initial_order = cook_order.is_empty();
                    // The new greeting has thread summaries but no live approval grant.
                    inner.ui.approval_sync = 0;
                    inner.ui.approval_heads.clear();
                }
                if inner.ui.epoch.as_ref().is_some_and(|old| *old != epoch) {
                    inner.ui.watched_session = None;
                    inner.ui.watched_session_ended = false;
                    inner.needs_watch_resync = false;
                    inner.accepted_sessions.clear();
                    for row in &mut inner.ui.recent_sessions { row.revision = 0; }
                    inner.ordered.clear();
                    inner.awaiting_snapshot.clear();
                    inner.gap_buffered.clear();
                    inner.discovered.clear();
                } else {
                    let heads: HashMap<_, _> = threads.iter().map(|t| (&t.thread_id, t)).collect();
                    inner.awaiting_snapshot.retain(|id, _| heads.contains_key(id));
                    inner.gap_buffered.retain(|id, _| heads.contains_key(id));
                    inner.ordered.retain(|id, st| heads.get(id).is_some_and(|t| t.epoch == st.epoch()));
                    if inner.ui.epoch.is_none() {
                        inner.discovered.clear();
                    } else {
                        inner.discovered.retain(|id| heads.contains_key(id));
                    }
                }
                inner.grace_evict_on_next_poll.clear();
                inner.ui.selected_thread_id = inner.ui.selected_thread_id.take().filter(|id| threads.iter().any(|t| &t.thread_id == id));
                // The capability probe repeats the order captured at connection time.
                if !inner.has_bootstrap_order { inner.ui.cook_order = cook_order; }
                (inner.ui.epoch, inner.ui.capabilities, inner.ui.threads) = (Some(epoch), capabilities, threads);
                (inner.ui.connection, inner.ui.last_error) = (ConnectionStatus::Connected, None);
                (inner.threads_dirty, inner.cwds_dirty) = (true, true);
            }
            WsServerMsg::Snapshot { snapshot } => {
                let id = snapshot.thread.thread_id.clone();
                if inner.ordered.get(&id).is_some_and(|st| st.epoch() == snapshot.epoch && st.last_seq() > snapshot.seq) {
                    return Vec::new();
                }
                let resync = inner.awaiting_snapshot.remove(&id).is_some();
                if !resync && let Some(st) = inner.ordered.get_mut(&id) && st.epoch() == snapshot.epoch {
                    if st.snapshot == snapshot { return Vec::new(); }
                    if st.last_seq() == snapshot.seq {
                        st.refresh_snapshot(snapshot);
                        let Inner { ui, ordered, discovered, threads_dirty, cwds_dirty, .. } = &mut *inner;
                        if let Some(st) = ordered.get(&id) { update_summary_in(ui, discovered, threads_dirty, cwds_dirty, &st.snapshot.thread); }
                        inner.bump();
                        return Vec::new();
                    }
                }
                let Inner { ui, ordered, gap_buffered, discovered, threads_dirty, cwds_dirty, .. } = &mut *inner;
                let mut held = gap_buffered.remove(&id).unwrap_or_default();
                let mut st = OrderedThreadState::from_snapshot(snapshot);
                // Replay what this snapshot does not cover. Events still behind a gap keep the repair armed.
                held.retain(|e| e.epoch == st.epoch() && e.seq > st.last_seq());
                for event in &held { st.apply_event(event.clone()); }
                held.retain(|e| e.seq > st.last_seq());
                if !held.is_empty() { gap_buffered.insert(id.clone(), held); }
                update_summary_in(ui, discovered, threads_dirty, cwds_dirty, &st.snapshot.thread);
                ordered.insert(id, st);
            }
            WsServerMsg::SessionSnapshot { transcript } => {
                if !inner.accept_transcript(transcript) { return Vec::new(); }
            }
            WsServerMsg::SessionDelta { delta } => {
                if !inner.watch_target.as_ref().is_some_and(|(p, id)| *p == delta.provider && id == &delta.id) {
                    return Vec::new();
                }
                if inner.ui.watched_session.as_ref().is_some_and(|cur| delta.revision < cur.revision) {
                    return Vec::new();
                }
                if !inner.ui.watched_session.as_ref().is_some_and(|cur| cur.accepts_delta(&delta)) {
                    inner.needs_watch_resync = true;
                    return Vec::new();
                }
                let Some(key) = inner.admitted_session_key(delta.provider, &delta.id, delta.revision, delta.updated_at.as_deref()) else {
                    // A poll has already reported a newer revision than this delta reaches.
                    inner.needs_watch_resync = true;
                    return Vec::new();
                };
                let Some(mut transcript) = inner.ui.watched_session.take() else { return Vec::new() };
                let changed = transcript.apply_delta_in_place(delta).unwrap_or(false) || inner.ui.watched_session_ended;
                if !inner.install_transcript(key, transcript, changed) { return Vec::new(); }
            }
            WsServerMsg::Event { event } => {
                if inner.awaiting_snapshot.contains_key(&event.thread_id) { return Vec::new(); }
                if !inner.ordered.contains_key(&event.thread_id) { return inner.resync(event.thread_id); }
                let Inner { ui, ordered, gap_buffered, discovered, threads_dirty, cwds_dirty, .. } = &mut *inner;
                let st = ordered.get_mut(&event.thread_id).unwrap();
                let ahead = (event.seq > st.last_seq().saturating_add(1)).then(|| event.clone());
                match st.apply_event(event) {
                    ApplyOutcome::Applied(_) => {
                        if st.buffered_gap_len() == 0 {
                            gap_buffered.remove(&st.snapshot.thread.thread_id);
                        } else if let Some(held) = gap_buffered.get_mut(&st.snapshot.thread.thread_id) {
                            held.retain(|e| e.seq > st.last_seq());
                        }
                        update_summary_in(ui, discovered, threads_dirty, cwds_dirty, &st.snapshot.thread);
                    }
                    ApplyOutcome::NeedsResync => {
                        let id = st.snapshot.thread.thread_id.clone();
                        gap_buffered.remove(&id);
                        return inner.resync(id);
                    }
                    ApplyOutcome::BufferedOutOfOrder => {
                        gap_buffered.entry(st.snapshot.thread.thread_id.clone()).or_default().extend(ahead);
                    }
                    ApplyOutcome::DuplicateIgnored => return Vec::new(),
                }
            }
            WsServerMsg::HistoryExpired { thread_id, epoch, earliest_seq } => {
                inner.gap_buffered.remove(&thread_id);
                if inner.ordered.get(&thread_id).is_some_and(|s| s.epoch() != epoch || s.last_seq() < earliest_seq) {
                    return inner.resync(thread_id);
                }
                inner.awaiting_snapshot.insert(thread_id, SnapshotWait::Requested);
            }
            WsServerMsg::CommandAck { command_id, ok, error, thread_id, turn_id } => {
                inner.ui.last_error = if ok { None } else { error.clone() };
                inner.ui.last_command_ack = Some(CommandAckState { command_id, ok, error, thread_id, turn_id });
            }
            WsServerMsg::CookOrderUpdated { cook_order } => {
                if std::mem::take(&mut inner.awaiting_initial_order) && inner.has_bootstrap_order { return Vec::new(); }
                inner.ui.cook_order = cook_order;
            }
            WsServerMsg::MobileAlert { alert } => if !inner.ui.merge_alert(alert) { return Vec::new(); },
            // The connection loads the list again.
            WsServerMsg::ThreadsChanged => return Vec::new(),
            WsServerMsg::Error { code, .. } if code == "session_not_found" => {
                inner.ui.watched_session_ended = true;
            }
            WsServerMsg::Error { thread_id, code, message } => {
                if code == "thread_not_found" { inner.forget(thread_id.as_deref().unwrap_or(&message)); }
                inner.ui.last_error = Some(if code.is_empty() { message } else { code });
            }
            WsServerMsg::Pong { .. } => return Vec::new(),
        }
        inner.bump();
        Vec::new()
    }

    pub fn apply_bootstrap(&self, bootstrap: RemoteBootstrap) -> bool {
        self.apply_bootstrap_with_endpoints(bootstrap).0
    }

    // Even a 304 must wake a screen waiting for confirmation. Ordinary idle polls stay silent.
    pub(crate) fn confirm_approval_sync(&self, ticket: u64) {
        let mut inner = self.lock();
        if ticket > inner.ui.approval_sync {
            inner.ui.approval_sync = ticket;
            inner.bump();
        }
    }

    pub(crate) fn apply_bootstrap_with_endpoints(&self, bootstrap: RemoteBootstrap) -> (bool, Vec<NormalizedEndpoints>) {
        let endpoints = normalize_endpoints(bootstrap.endpoints.iter().map(String::as_str)).unwrap_or_default();
        let approval_heads = bootstrap.approval_heads();
        let mut inner = self.lock();
        inner.has_bootstrap_order = true;
        let endpoints_changed = !bootstrap.endpoints.is_empty()
            && !inner.ui.advertised_endpoints.iter().eq(endpoints.iter().map(|e| &e.http_base));
        if endpoints_changed {
            inner.ui.advertised_endpoints = endpoints.iter().map(|e| e.http_base.clone()).collect();
        }
        let discovered = std::mem::take(&mut inner.discovered);
        inner.ensure_threads_sorted();
        let existing: HashMap<&str, usize> = inner.ui.threads.iter().enumerate().map(|(i, t)| (t.thread_id.as_str(), i)).collect();
        let (mut seen_ids, mut threads) = (HashSet::with_capacity(bootstrap.threads.len()), Vec::with_capacity(bootstrap.threads.len()));
        for polled in bootstrap.threads {
            seen_ids.insert(polled.thread_id.clone());
            let live = existing.get(polled.thread_id.as_str()).map(|&i| &inner.ui.threads[i])
                .filter(|t| t.epoch == polled.epoch && t.last_seq > polled.last_seq);
            threads.push(live.cloned().unwrap_or(polled));
        }
        let (mut gone, mut grace) = (Vec::new(), HashSet::new());
        for local in &inner.ui.threads {
            if seen_ids.contains(&local.thread_id) { continue; }
            if discovered.contains(&local.thread_id) {
                threads.push(local.clone());
                grace.insert(local.thread_id.clone());
            } else {
                gone.push(local.thread_id.clone());
            }
        }
        for id in &gone { inner.forget(id); }
        inner.grace_evict_on_next_poll = grace;
        let pending_total = sort_thread_summaries(&mut threads);
        let (allow_write, allow_approvals) = bootstrap.device.map(|d| (d.allow_write, d.allow_approvals)).unzip();
        let head = bootstrap.alert_head.as_ref();
        let mut alerts_changed = head.is_some_and(|h| inner.ui.advance_alert_head(&h.stream_id, h.seq));
        if inner.ui.approval_heads != approval_heads {
            inner.ui.approval_heads = approval_heads;
            alerts_changed = true;
        }
        if inner.ui.bot_decision_revision != bootstrap.bot_decision_revision {
            inner.ui.bot_decision_revision = bootstrap.bot_decision_revision;
            alerts_changed = true;
        }
        let stream_id = head.map(|h| &h.stream_id).or_else(|| bootstrap.recent_alerts.last().map(|a| &a.stream_id)).cloned();
        for alert in bootstrap.recent_alerts {
            if Some(&alert.stream_id) == stream_id.as_ref() { alerts_changed |= inner.ui.merge_alert(alert); }
        }
        let mut recent_sessions = bootstrap.recent_sessions;
        for row in &mut recent_sessions { inner.reconcile_recent(row); }
        let (tc, sc, cc) = (inner.ui.threads != threads, inner.ui.recent_sessions != recent_sessions, inner.ui.recent_cwds != bootstrap.recent_cwds);
        if endpoints_changed || alerts_changed || !gone.is_empty() || tc || sc || cc || inner.ui.capabilities != bootstrap.capabilities
            || inner.ui.cook_order != bootstrap.cook_order || inner.ui.allow_write != allow_write || inner.ui.allow_approvals != allow_approvals
        {
            (inner.ui.threads, inner.ui.pending_approvals_total, inner.threads_dirty) = (threads, pending_total, false);
            (inner.ui.capabilities, inner.ui.cook_order, inner.ui.recent_sessions, inner.ui.recent_cwds) =
                (bootstrap.capabilities, bootstrap.cook_order, recent_sessions, bootstrap.recent_cwds);
            (inner.ui.allow_write, inner.ui.allow_approvals) = (allow_write, allow_approvals);
            if tc || sc || cc || !gone.is_empty() { inner.cwds_dirty = true; }
            inner.bump();
            return (true, endpoints);
        }
        (false, endpoints)
    }

    /// A 304 repeats the previous thread list, so it ages threads missing from that list exactly like
    /// an identical 200 would. Returns whether any thread was evicted.
    pub(crate) fn note_bootstrap_unchanged(&self) -> bool {
        let mut inner = self.lock();
        let discovered = std::mem::take(&mut inner.discovered);
        let expired = std::mem::replace(&mut inner.grace_evict_on_next_poll, discovered);
        for id in &expired { inner.forget(id); }
        if !expired.is_empty() { inner.bump(); }
        !expired.is_empty()
    }

    pub(crate) fn busy(&self) -> bool {
        let inner = self.lock();
        inner.ui.threads.iter().any(|t| !matches!(t.status, ThreadRunStatus::Idle | ThreadRunStatus::Error))
            || inner.ui.recent_sessions.iter().any(|s| s.status.eq_ignore_ascii_case("active") && !s.turn_completed)
    }

    pub fn watch_session(&self, target: Option<(Provider, String)>) {
        let mut inner = self.lock();
        if inner.watch_target != target {
            let keep_cached = target.as_ref().is_some_and(|(p, id)| {
                inner.ui.watched_session.as_ref().is_some_and(|w| w.provider == *p && w.id == *id)
            });
            if !keep_cached {
                inner.ui.watched_session = None;
            }
            inner.ui.watched_session_ended = false;
            inner.needs_watch_resync = false;
            inner.watch_target = target;
            inner.bump();
            inner.watch_version = inner.ui.version;
        }
    }

    pub(crate) fn end_session_watch(&self) {
        let mut inner = self.lock();
        inner.needs_watch_resync = false;
        inner.ui.watched_session_ended = true;
        inner.bump();
    }

    pub(crate) fn take_watch_resync(&self) -> bool {
        std::mem::take(&mut self.lock().needs_watch_resync)
    }

    pub(crate) fn watched_revision(&self) -> Option<u64> {
        self.lock().ui.watched_session.as_ref().map(|w| w.revision)
    }

    pub fn watched_target(&self) -> Option<(Provider, String)> {
        self.lock().watch_target.clone()
    }

    pub(crate) fn watch_subscription(&self) -> Option<(Provider, String, u64)> {
        let inner = self.lock();
        inner.watch_target.as_ref().map(|(p, id)| (*p, id.clone(), inner.watch_version))
    }

    pub fn has_gap_buffered(&self) -> bool {
        !self.lock().gap_buffered.is_empty()
    }

    pub fn resync_gap_buffered(&self) -> Vec<SubscribeTarget> {
        let mut inner = self.lock();
        let buffered: Vec<String> = inner.gap_buffered.drain().map(|(id, _)| id).collect();
        let selected = inner.ui.selected_thread_id.clone();
        let mut targets = Vec::new();
        for id in buffered {
            if selected.as_deref() == Some(id.as_str()) {
                targets.extend(inner.resync(id));
            }
        }
        targets
    }

    /// Detects when HTTP bootstrap reports a newer head (`last_seq`, `epoch`, or settled `Idle` status)
    /// than the cached live snapshot for the currently selected thread, and triggers a resync.
    pub fn stale_selected_resync(&self) -> Vec<SubscribeTarget> {
        let mut inner = self.lock();
        let Some(id) = inner.ui.selected_thread_id.clone() else { return Vec::new() };
        if inner.awaiting_snapshot.contains_key(&id) { return Vec::new(); }
        let Some(summary) = inner.ui.threads.iter().find(|t| t.thread_id == id) else { return Vec::new() };
        let Some(st) = inner.ordered.get(&id) else { return Vec::new() };
        let behind = summary.epoch != st.epoch()
            || summary.last_seq > st.last_seq()
            || (summary.status == ThreadRunStatus::Idle && st.snapshot.thread.status != ThreadRunStatus::Idle);
        if behind { inner.resync(id) } else { Vec::new() }
    }

    pub fn resync_thread(&self, thread_id: &str) -> Vec<SubscribeTarget> {
        self.lock().resync(thread_id.into())
    }

    pub fn report_error(&self, message: &str) {
        let mut inner = self.lock();
        if inner.ui.last_error.as_deref() != Some(message) { inner.ui.last_error = Some(message.into()); inner.bump(); }
    }

    pub fn dismiss_error(&self) {
        let mut inner = self.lock();
        if inner.ui.last_error.take().is_some() | inner.ui.last_command_ack.take_if(|a| !a.ok).is_some() { inner.bump(); }
    }

    pub fn select_thread(&self, thread_id: Option<String>) -> Option<SubscribeTarget> {
        let mut inner = self.lock();
        if inner.ui.selected_thread_id != thread_id { inner.ui.selected_thread_id = thread_id; inner.bump(); }
        inner.ui.selected_thread_id.as_ref().map(|id| inner.cursor(id))
    }

    /// What to follow on this connection. The caller moves its subscription here, so this is also where the chats
    /// left behind are brought within their budget.
    pub fn subscriptions_for_reconnect(&self) -> Vec<SubscribeTarget> {
        self.selection_targets().0
    }

    /// Selection notifications can coalesce back to the same chat. Request a deferred repair once
    /// even if the socket never switched away from it.
    pub(crate) fn selection_targets(&self) -> (Vec<SubscribeTarget>, bool) {
        let mut inner = self.lock();
        inner.follow_selected(MAX_IDLE_SNAPSHOT_BYTES);
        let Some(id) = &inner.ui.selected_thread_id else { return (Vec::new(), false) };
        let target = inner.cursor(id);
        let deferred = inner.awaiting_snapshot.get_mut(&target.thread_id).is_some_and(|wait| {
            matches!(std::mem::replace(wait, SnapshotWait::Requested), SnapshotWait::Deferred)
        });
        (vec![target], deferred)
    }

    #[optimize(speed)]
    pub(crate) fn drain_snapshot_arc(&self) -> Arc<String> {
        let mut inner = self.lock();
        if let Some((v, ref json)) = inner.cached_json && v == inner.ui.version { return Arc::clone(json); }
        inner.ensure_threads_sorted();
        if inner.ui.recent_cwds.is_empty() && inner.cwds_dirty {
            inner.derived_cwds = derive_workspaces(&inner.ui.threads, &inner.ui.recent_sessions);
            inner.cwds_dirty = false;
        }
        let ui = &inner.ui;
        let view = UiSnapshotView {
            version: ui.version, connection: &ui.connection, endpoint: &ui.endpoint, advertised_endpoints: &ui.advertised_endpoints,
            allow_write: ui.allow_write, allow_approvals: ui.allow_approvals, epoch: &ui.epoch,
            capabilities: &ui.capabilities, cook_order: &ui.cook_order, threads: &ui.threads,
            recent_sessions: &ui.recent_sessions,
            recent_cwds: if ui.recent_cwds.is_empty() { &inner.derived_cwds } else { &ui.recent_cwds },
            alert_head: &ui.alert_head, recent_alerts: &ui.recent_alerts,
            bot_decision_revision: ui.bot_decision_revision,
            approval_sync: ui.approval_sync,
            approval_heads: &ui.approval_heads,
            selected_thread_id: &ui.selected_thread_id,
            active_snapshot: ui.selected_thread_id.as_deref().and_then(|id| inner.ordered.get(id)).map(|s| &s.snapshot),
            watched_session: &ui.watched_session, watched_session_ended: ui.watched_session_ended,
            pending_approvals_total: ui.pending_approvals_total, last_error: &ui.last_error, last_command_ack: &ui.last_command_ack,
        };
        // Growing from nothing would copy a large state several times over and leave up to half of the buffer unused.
        let mut buf = Vec::with_capacity(inner.json_len + inner.json_len / 8);
        let text = serde_json::to_writer(&mut buf, &view).ok().and_then(|()| String::from_utf8(buf).ok());
        let mut json = text.unwrap_or_else(|| "{}".into());
        // A small chat must not keep the buffer of a large one.
        if json.capacity() / 2 > json.len() { json.shrink_to_fit(); }
        let (version, arc) = (ui.version, Arc::new(json));
        inner.json_len = arc.len();
        inner.cached_json = Some((version, Arc::clone(&arc)));
        arc
    }

    pub fn drain_snapshot_json(&self) -> String { (*self.drain_snapshot_arc()).clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello, snapshot, summary};
    use proptest::prelude::*;
    use serde_json::{Value, json};

    fn view(store: &MobileStateStore) -> Value { serde_json::from_str(&store.drain_snapshot_json()).unwrap() }
    fn ids(ui: &Value) -> Vec<&str> {
        let mut out: Vec<_> = ui["threads"].as_array().unwrap().iter().map(|t| t["thread_id"].as_str().unwrap()).collect();
        out.sort_unstable();
        out
    }
    fn bootstrap(threads: &[&str]) -> RemoteBootstrap {
        let t: Vec<_> = threads.iter().map(|id| snapshot(id).thread).collect();
        serde_json::from_value(json!({"capabilities": [], "cook_order": [], "threads": t})).unwrap()
    }

    #[test]
    fn delayed_greeting_cannot_undo_a_bootstrapped_account_change() {
        let store = MobileStateStore::default();
        let order = |id: &str| vec![serde_json::from_value(json!({
            "rank": 1, "account_id": id, "provider": "codex", "label": id, "tier_label": "Pro",
            "urgency": "normal", "headline": "Cook", "is_active_local": true,
        })).unwrap()];
        let mut greeting = hello(vec![]);
        if let WsServerMsg::Hello { cook_order, .. } = &mut greeting { *cook_order = order("A"); }
        store.apply_server_msg(greeting.clone());
        let mut poll = bootstrap(&[]);
        poll.cook_order = order("B");
        store.apply_bootstrap(poll.clone());
        store.apply_server_msg(greeting.clone());
        store.note_bootstrap_unchanged();
        assert_eq!(view(&store)["cook_order"][0]["account_id"], "B");
        store.set_connection(ConnectionStatus::Disconnected);
        store.apply_server_msg(greeting);
        assert_eq!(view(&store)["cook_order"][0]["account_id"], "A");
        store.set_connection(ConnectionStatus::Disconnected);
        store.apply_server_msg(hello(vec![]));
        store.apply_bootstrap(poll);
        store.apply_server_msg(WsServerMsg::CookOrderUpdated { cook_order: order("A") });
        assert_eq!(view(&store)["cook_order"][0]["account_id"], "B");
        store.apply_server_msg(WsServerMsg::CookOrderUpdated { cook_order: order("C") });
        assert_eq!(view(&store)["cook_order"][0]["account_id"], "C");
    }

    #[test]
    fn bootstrap_advertises_normalized_paths_without_switching_the_active_endpoint() {
        let store = MobileStateStore::default();
        store.begin_connection("http://100.65.1.2:4748".into());
        assert!(bootstrap(&[]).endpoints.is_empty());
        assert!(view(&store).get("advertised_endpoints").is_none());
        let poll: RemoteBootstrap = serde_json::from_value(json!({"endpoints": [
            " https://New.trycloudflare.com:443/ ", "http://outside.example", "",
            "http://100.65.1.2:4748/", "https://new.trycloudflare.com", "https://host.invalid/?secret"
        ]})).unwrap();
        let expected = json!(["https://new.trycloudflare.com", "http://100.65.1.2:4748"]);
        assert!(store.apply_bootstrap(poll.clone()));
        assert_eq!(view(&store)["advertised_endpoints"], expected);
        assert_eq!(serde_json::to_value(&store.lock().ui).unwrap()["advertised_endpoints"], expected);
        assert_eq!(view(&store)["endpoint"], "http://100.65.1.2:4748");
        let v = store.version();
        assert!(!store.apply_bootstrap(poll) && !store.apply_bootstrap(bootstrap(&[])));
        assert_eq!(store.version(), v);
        let mut rotated = bootstrap(&[]);
        rotated.endpoints = vec!["https://next.trycloudflare.com/".into()];
        assert!(store.apply_bootstrap(rotated));
        assert_eq!(view(&store)["advertised_endpoints"], json!(["https://next.trycloudflare.com"]));
        store.begin_connection("https://different.example".into());
        assert!(view(&store).get("advertised_endpoints").is_none());
    }

    fn ack(ok: bool) -> WsServerMsg {
        WsServerMsg::CommandAck { command_id: "cmd".into(), ok, error: (!ok).then(|| "Denied".into()), thread_id: None, turn_id: None }
    }
    fn alert(stream: &str, seq: u64) -> MobileAlert {
        serde_json::from_value(json!({"stream_id": stream, "seq": seq, "id": format!("{stream}-{seq}"),
            "created_at_ms": 0, "category": "quota_reset", "title": "Quota reset", "body": "", "target": {"kind": "quotas"}})).unwrap()
    }
    fn push_alert(store: &MobileStateStore, stream: &str, seq: u64) {
        store.apply_server_msg(WsServerMsg::MobileAlert { alert: alert(stream, seq) });
    }

    #[test]
    fn approval_decisions_advance_the_snapshot_independently_of_alert_delivery() {
        let store = MobileStateStore::default();
        let mut chat = snapshot("t");
        (chat.seq, chat.thread.last_seq) = (10, 10);
        store.apply_server_msg(hello(vec![chat.thread.clone()]));
        store.select_thread(Some("t".into()));
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: chat });
        let event = |seq, payload| WsServerMsg::Event { event: HarnessEvent {
            v: 1, epoch: "a".into(), seq, thread_id: "t".into(), provider: Provider::Codex,
            turn_id: None, item_id: None, timestamp: "now".into(), payload,
        }};
        for (seq, id) in [(11, "A"), (12, "B")] {
            store.apply_server_msg(WsServerMsg::MobileAlert { alert: serde_json::from_value(json!({
                "stream_id":"alerts","seq":seq + 50,"id":id,"created_at_ms":0,"category":"approval_needed",
                "title":"Review","body":"","approval_opened_seq":seq,
                "target":{"kind":"thread","thread_id":"t","thread_epoch":"a","approval_id":id}
            })).unwrap() });
            assert_eq!(view(&store)["active_snapshot"]["seq"], seq - 1);
            store.apply_server_msg(event(seq, chat_protocol::HarnessEventPayload::ApprovalOpened {
                approval: serde_json::from_value(json!({
                    "approval_id":id,"thread_id":"t","provider":"codex","kind":"tool_use","title":id,"revision":1,"created_at":"now"
                })).unwrap(),
            }));
        }
        let before = view(&store);
        assert_eq!(before["recent_alerts"][1]["approval_opened_seq"], 12);
        for (seq, id, decision) in [(13, "A", "accept"), (14, "B", "timeout")] {
            store.apply_server_msg(event(seq, chat_protocol::HarnessEventPayload::ApprovalResolved {
                approval_id: id.into(), decision: decision.into(),
            }));
            let ui = view(&store);
            assert_eq!(ui["recent_alerts"], before["recent_alerts"]);
            let pending = ui["active_snapshot"]["pending_approvals"].as_array().unwrap();
            if id == "A" { assert_eq!(pending.len(), 1); assert_eq!(pending[0]["approval_id"], "B"); }
            else { assert!(pending.is_empty()); }
        }
    }

    #[test]
    fn reconnect_waits_for_the_new_approval_grant() {
        let store = MobileStateStore::default();
        let greeting = hello(vec![snapshot("t").thread]);
        store.apply_server_msg(greeting.clone());
        store.confirm_approval_sync(1);
        store.apply_server_msg(greeting.clone());
        assert_eq!(view(&store)["approval_sync"], 1);
        store.set_connection(ConnectionStatus::Disconnected);
        store.apply_server_msg(greeting);
        assert_eq!(view(&store)["approval_sync"], 0);
        store.confirm_approval_sync(1);
        assert_eq!(view(&store)["approval_sync"], 1);
    }

    #[test]
    fn only_complete_polled_approval_sets_identify_unselected_requests() {
        let store = MobileStateStore::default();
        let mut poll = bootstrap(&["t", "other"]);
        store.apply_server_msg(hello(poll.threads.clone()));
        store.select_thread(Some("other".into()));
        let approval = |id: &str, seq: u64| serde_json::from_value::<MobileAlert>(json!({
            "stream_id":"mac","seq":seq + 50,"id":id,"created_at_ms":0,"category":"approval_needed",
            "title":"Review","body":"","approval_opened_seq":seq,
            "target":{"kind":"thread","thread_id":"t","thread_epoch":"a","approval_id":id}
        })).unwrap();
        let (a, b) = (approval("A", 11), approval("B", 12));
        for alert in [b.clone(), a.clone()] { store.apply_server_msg(WsServerMsg::MobileAlert { alert }); }
        poll.alert_head = Some(AlertCursor { stream_id: "mac".into(), seq: 62 });
        poll.threads[0].last_seq = 11;
        poll.threads[0].pending_approval_count = 1;
        poll.recent_alerts = vec![b.clone()];
        store.apply_bootstrap(poll.clone());
        assert!(view(&store)["approval_heads"].is_null());
        poll.threads[0].last_seq = 12;
        poll.threads[0].pending_approval_count = 2;
        poll.recent_alerts.push(b);
        store.apply_bootstrap(poll.clone());
        assert!(view(&store)["approval_heads"].is_null());
        poll.recent_alerts[0] = a;
        assert!(store.apply_bootstrap(poll.clone()));
        assert_eq!(view(&store)["approval_heads"]["t"]["ids"], json!(["A", "B"]));
        poll.threads[0].last_seq = 13;
        poll.threads[0].pending_approval_count = 1;
        poll.recent_alerts.remove(0);
        assert!(store.apply_bootstrap(poll.clone()));
        let ui = view(&store);
        assert_eq!(ui["approval_heads"]["t"], json!({"epoch":"a","seq":13,"ids":["B"]}));
        assert_eq!(ui["recent_alerts"].as_array().unwrap().len(), 2);
        assert_eq!(ui["selected_thread_id"], "other");
        poll.threads[0].last_seq = 14;
        poll.threads[0].pending_approval_count = 0;
        poll.recent_alerts.clear();
        store.apply_bootstrap(poll);
        assert!(view(&store)["approval_heads"].is_null());
    }

    #[test]
    fn bot_retraction_reaches_the_ui_without_rewinding_the_live_alert_cursor() {
        let store = MobileStateStore::default();
        let mut poll: RemoteBootstrap = serde_json::from_value(json!({
            "alert_head": {"stream_id":"a","seq":5},
            "recent_alerts": [alert("a", 4), {
                "stream_id":"a","seq":5,"id":"decision","created_at_ms":0,"category":"approval_needed",
                "title":"Review","body":"","target":{"kind":"bots","needs_you_id":"pending"}
            }]
        })).unwrap();
        assert!(store.apply_bootstrap(poll.clone()));
        poll.alert_head.as_mut().unwrap().seq = 4;
        poll.recent_alerts.pop();
        poll.bot_decision_revision = Some(1);
        assert!(store.apply_bootstrap(poll.clone()));
        let ui = view(&store);
        assert_eq!(ui["alert_head"]["seq"], 5);
        assert_eq!(ui["bot_decision_revision"], 1);
        assert!(!store.apply_bootstrap(poll));
    }

    #[test]
    fn alerts_window_backfill_and_permissions() {
        let store = MobileStateStore::default();
        for seq in (3..=66).rev() { push_alert(&store, "a", seq); }
        let v = store.version();
        push_alert(&store, "a", 2);
        let mut dup = alert("a", 40); dup.body = "dup".into();
        store.apply_server_msg(WsServerMsg::MobileAlert { alert: dup });
        assert_eq!(store.version(), v);
        push_alert(&store, "a", 67);
        assert_eq!(store.version(), v + 1);
        let ui = view(&store);
        assert_eq!((&ui["alert_head"], &ui["recent_alerts"]), (&json!({"stream_id": "a", "seq": 67}), &json!((4..=67).map(|s| alert("a", s)).collect::<Vec<_>>())));
        push_alert(&store, "b", 4);
        assert_eq!((&view(&store)["alert_head"], &view(&store)["recent_alerts"]), (&json!({"stream_id": "b", "seq": 4}), &json!([alert("b", 4)])));

        // Bootstrap alert backfill + rotation.
        let store = MobileStateStore::default();
        push_alert(&store, "a", 68);
        let mut recent: Vec<_> = (1..=65).rev().map(|s| json!(alert("a", s))).collect();
        recent.extend([json!(alert("a", 65)), json!({"category": "future_kind"})]);
        let poll: RemoteBootstrap = serde_json::from_value(json!({"alert_head": {"stream_id": "a", "seq": 65}, "recent_alerts": recent})).unwrap();
        let v = store.version();
        assert!(store.apply_bootstrap(poll.clone()) && store.version() == v + 1 && !store.apply_bootstrap(poll) && !store.apply_bootstrap(bootstrap(&[])));
        assert_eq!((&view(&store)["alert_head"], &view(&store)["recent_alerts"]),
            (&json!({"stream_id": "a", "seq": 68}), &json!((3..=65).chain([68]).map(|s| alert("a", s)).collect::<Vec<_>>())));
        let mut poll = bootstrap(&[]);
        poll.alert_head = Some(AlertCursor { stream_id: "a".into(), seq: 70 });
        assert!(store.apply_bootstrap(poll.clone()) && view(&store)["alert_head"]["seq"] == 70);
        poll.alert_head = Some(AlertCursor { stream_id: "b".into(), seq: 2 });
        poll.recent_alerts = vec![alert("b", 1), alert("a", 68)];
        assert!(store.apply_bootstrap(poll.clone()) && !store.apply_bootstrap(poll));
        assert_eq!((&view(&store)["alert_head"], &view(&store)["recent_alerts"]), (&json!({"stream_id": "b", "seq": 2}), &json!([alert("b", 1)])));

        // Device permissions toggling & clearing on disconnect/reconnect.
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![]));
        let check = |exp: Option<(bool, bool)>| {
            let ui = view(&store);
            let (w, a) = exp.map(|(w, a)| (json!(w), json!(a))).unzip();
            assert_eq!((ui.get("allow_write"), ui.get("allow_approvals")), (w.as_ref(), a.as_ref()));
        };
        check(None);
        for (dev, w, a) in [(json!({}), false, false), (json!({"allow_write": true}), true, false),
            (json!({"allow_write": true, "allow_approvals": true}), true, true), (json!({"allow_approvals": true}), false, true),
            (json!({"allow_write": false, "allow_approvals": false}), false, false)] {
            let p: RemoteBootstrap = serde_json::from_value(json!({"device": dev})).unwrap();
            let v = store.version();
            store.apply_bootstrap(p.clone()); check(Some((w, a))); assert_eq!(store.version(), v + 1);
            store.apply_bootstrap(p); assert_eq!(store.version(), v + 1);
        }
        let v = store.version();
        store.apply_bootstrap(bootstrap(&[])); check(None); assert_eq!(store.version(), v + 1);
        let mut p = bootstrap(&[]); p.device = Some(RemoteBootstrapDevice { allow_write: true, allow_approvals: true });
        store.apply_bootstrap(p.clone()); store.set_connection(ConnectionStatus::Disconnected); check(None);
        store.begin_connection("http://localhost".into()); store.apply_server_msg(hello(vec![])); store.apply_bootstrap(p);
        store.begin_connection("http://localhost".into()); check(None);
    }

    #[test]
    fn bootstrap_merge_discovered_protection_and_errors() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![snapshot("live").thread, snapshot("unshared").thread]));
        let mut streamed = snapshot("live"); (streamed.seq, streamed.thread.last_seq, streamed.thread.title) = (4, 4, "Streamed ahead".into());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: streamed });
        store.select_thread(Some("live".into()));
        let mut waiting = summary("waiting", "needs_approval", "2026-12-05T02:00:00Z"); waiting.remote_shared = true;
        let polled: RemoteBootstrap = serde_json::from_value(json!({
            "cook_order": [{"rank": 1, "account_id": "acct", "provider": "claude", "label": "Claude", "tier_label": "Max", "urgency": "high", "headline": "Cook"}],
            "threads": [snapshot("live").thread, waiting],
            "recent_sessions": [
                {"id": "r1", "provider": "claude", "title": "Earlier", "cwd": "/work", "model": "opus", "updated_at": "2026-12-04T00:00:00Z", "resume_id": "resume-1"},
                {"id": "r2", "provider": "codex", "title": "Bare", "resume_id": "resume-2"},
            ],
        })).unwrap();
        store.apply_bootstrap(polled.clone());
        let ui = view(&store);
        assert!(ids(&ui) == ["live", "waiting"] && ui["pending_approvals_total"] == 2 && ui["cook_order"][0]["account_id"] == "acct"
            && ui["selected_thread_id"] == "live" && ui["active_snapshot"]["seq"] == 4 && ui["threads"][1]["title"] == "Streamed ahead"
            && ui["recent_sessions"][1]["cwd"].is_null() && store.subscriptions_for_reconnect()[0].after_seq == 4);
        assert_eq!(serde_json::from_value::<Vec<RemoteRecentSession>>(ui["recent_sessions"].clone()).unwrap(), polled.recent_sessions);
        let v = store.version();
        store.apply_bootstrap(polled);
        assert!(store.version() == v && Arc::ptr_eq(&store.drain_snapshot_arc(), &store.drain_snapshot_arc()));
        store.apply_bootstrap(bootstrap(&["live"]));
        assert!(ids(&view(&store)) == ["live"] && view(&store)["recent_sessions"].as_array().unwrap().is_empty() && view(&store)["active_snapshot"]["seq"] == 4);
        store.apply_bootstrap(bootstrap(&[]));
        assert!(view(&store)["selected_thread_id"].is_null() && view(&store)["active_snapshot"].is_null() && store.subscriptions_for_reconnect().is_empty());

        // Newly discovered thread survives one older poll (even across a same-epoch capability Hello), then is removed on the next.
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![snapshot("old").thread]));
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot("created") });
        store.select_thread(Some("created".into()));
        store.apply_server_msg(hello(vec![snapshot("old").thread, snapshot("created").thread]));
        store.apply_bootstrap(bootstrap(&["old"]));
        assert!(ids(&view(&store)) == ["created", "old"] && view(&store)["selected_thread_id"] == "created");
        store.apply_bootstrap(bootstrap(&["old"]));
        assert!(ids(&view(&store)) == ["old"] && view(&store)["selected_thread_id"].is_null());

        // Error dismissal, thread_not_found pruning, and gateway codes.
        let store = MobileStateStore::default();
        store.apply_server_msg(ack(false)); assert_eq!(view(&store)["last_error"], "Denied");
        store.apply_server_msg(ack(true)); assert!(view(&store)["last_error"].is_null() && view(&store)["last_command_ack"]["ok"] == true);
        store.apply_server_msg(ack(false)); let v = store.version(); store.dismiss_error();
        assert!(view(&store)["last_error"].is_null() && view(&store)["last_command_ack"].is_null() && store.version() > v);
        let v = store.version(); store.dismiss_error(); assert_eq!(store.version(), v);
        store.apply_server_msg(ack(true)); store.dismiss_error(); assert_eq!(view(&store)["last_command_ack"]["ok"], true);
        store.set_connection(ConnectionStatus::UpdateRequired);
        assert!(view(&store)["connection"] == json!({"status": "update_required"}) && view(&store)["last_error"].is_string());

        let nf = |id: &str| WsServerMsg::Error { thread_id: None, code: "thread_not_found".into(), message: id.into() };
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![snapshot("stale").thread, snapshot("kept").thread, snapshot("other").thread]));
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot("stale") });
        store.select_thread(Some("stale".into()));
        store.apply_server_msg(WsServerMsg::Error {
            thread_id: Some("stale".into()), code: "thread_not_found".into(), message: "Thread is gone".into()
        });
        assert!(ids(&view(&store)) == ["kept", "other"] && view(&store)["selected_thread_id"].is_null() && view(&store)["last_error"] == "thread_not_found");
        assert_eq!(store.select_thread(Some("stale".into())).unwrap().epoch, None);
        store.select_thread(Some("kept".into()));
        store.apply_server_msg(nf("other"));
        assert!(ids(&view(&store)) == ["kept"] && view(&store)["selected_thread_id"] == "kept");
        for (code, tid) in [("invalid_message", None), ("approval_scope_required", Some("kept")), ("cwd_not_found", None), ("newer_code", None)] {
            let v = store.version();
            store.apply_server_msg(WsServerMsg::Error { thread_id: tid.map(Into::into), code: code.into(), message: "kept".into() });
            assert!(view(&store)["last_error"] == code && store.version() > v && ids(&view(&store)) == ["kept"]);
        }
    }

    #[test]
    fn partial_bootstrap_workspaces_revocation_repair_and_expiry() {
        let known = snapshot("known").thread;
        let mut future = json!(snapshot("future").thread); future["status"] = json!("future_status");
        let cap = json!({"provider": "codex", "available": true, "surface": "codex_app_server",
            "supports_streaming": true, "supports_steer": true, "supports_interrupt": true,
            "supports_approvals": true, "supports_live_settings": true, "observed_at": ""});
        let mut fcap = cap.clone(); fcap["surface"] = json!("future_surface");
        let poll: RemoteBootstrap = serde_json::from_value(json!({
            "threads": [future, known], "capabilities": [fcap, cap],
            "cook_order": [null, {"rank": 1, "account_id": "acct", "provider": "claude", "label": "Claude", "tier_label": "Max", "urgency": "high", "headline": "Cook"}],
        })).unwrap();
        assert!(poll.threads == [known] && poll.capabilities.len() == 1 && poll.capabilities[0].surface == chat_protocol::HarnessSurface::CodexAppServer && poll.cook_order[0].account_id == "acct");

        let bare: RemoteBootstrap = serde_json::from_value(json!({"device": {"allow_write": true}})).unwrap();
        assert!(bare.capabilities.is_empty() && bare.threads.is_empty() && bare.recent_cwds.is_empty());
        assert!(serde_json::from_value::<RemoteBootstrap>(json!({})).unwrap().device.is_none());
        let nulled: RemoteBootstrap = serde_json::from_value(json!({"recent_sessions": null, "recent_cwds": null})).unwrap();
        assert!(nulled.recent_sessions.is_empty() && nulled.recent_cwds.is_empty());

        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![]));
        assert!(store.apply_bootstrap(bare) && view(&store)["allow_write"] == true && view(&store)["recent_cwds"] == json!([]));
        let mut open = summary("open", "idle", "2026-12-05T03:00:00Z"); open.cwd = Some("/Users/me/nocap/".into());
        let polled: RemoteBootstrap = serde_json::from_value(json!({
            "threads": [open],
            "recent_sessions": [
                {"id": "r1", "provider": "claude", "title": "One", "cwd": "/Users/me/site", "project": "Storefront", "resume_id": "a", "cli_resumable": false, "message_count": 12, "preview": "Last reply"},
                {"id": "r2", "provider": "claude", "title": "Two", "cwd": "/Users/me/site", "resume_id": "b"},
                {"id": "r3", "provider": "codex", "title": "Three", "cwd": "/Users/me/site", "resume_id": "c"},
                {"id": "r4", "provider": "codex", "title": "No folder", "resume_id": "d"}, {"id": "r5", "provider": "codex"}, "garbage",
            ],
        })).unwrap();
        assert!(polled.recent_sessions.len() == 4 && !polled.recent_sessions[0].cli_resumable && polled.recent_sessions[0].message_count == 12 && polled.recent_sessions[1].cli_resumable);
        store.apply_bootstrap(polled);
        assert_eq!(view(&store)["recent_cwds"], json!([
            {"path": "/Users/me/nocap/", "project": "nocap", "provider": "codex"},
            {"path": "/Users/me/site", "project": "Storefront", "provider": "claude"},
            {"path": "/Users/me/site", "project": "site", "provider": "codex"},
        ]));
        let listed: RemoteBootstrap = serde_json::from_value(json!({
            "recent_cwds": [{"path": "/work/api", "project": "API", "provider": "antigravity"}, {"path": "/work/bare"}, {"project": "No path"}],
        })).unwrap();
        assert!(store.apply_bootstrap(listed.clone()) && !store.apply_bootstrap(listed));
        assert_eq!(view(&store)["recent_cwds"], json!([{"path": "/work/api", "project": "API", "provider": "antigravity"}, {"path": "/work/bare", "project": "", "provider": ""}]));

        // Live vs archived timestamp comparison before dedup.
        let store = MobileStateStore::default();
        let (mut old, mut idle) = (summary("urgent", "needs_approval", "2026-12-01T00:00:00Z"), summary("idle", "idle", "2026-12-04T01:00:00Z"));
        (old.cwd, idle.cwd) = (Some("/shared".into()), Some("/idle".into()));
        store.apply_bootstrap(serde_json::from_value(json!({
            "threads": [old, idle],
            "recent_sessions": [
                {"id":"older","provider":"codex","title":"","resume_id":"a","cwd":"/shared","project":"Older","updated_at":"2026-12-04T09:30:00+09:00"},
                {"id":"latest","provider":"codex","title":"","resume_id":"b","cwd":"/shared","project":"Latest","updated_at":"2026-12-04T02:00:00Z"}
            ]
        })).unwrap());
        assert_eq!(view(&store)["recent_cwds"], json!([{"path":"/shared","provider":"codex","project":"Latest"},{"path":"/idle","provider":"codex","project":"idle"}]));

        // Revocation, repair, cold expiry, and hello deselection.
        let store = MobileStateStore::default();
        store.apply_bootstrap(serde_json::from_value(json!({
            "threads": [snapshot("one").thread, snapshot("two").thread],
            "recent_sessions": [{"id":"archive","provider":"codex","title":"Old","resume_id":"r"}],
            "recent_cwds": [{"path":"/private-project"}]
        })).unwrap());
        for id in ["one", "two"] { store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot(id) }); }
        store.select_thread(Some("two".into()));
        store.set_connection(ConnectionStatus::AuthRevoked);
        let ui = view(&store);
        assert!(ui["connection"]["status"] == "auth_revoked" && ui["threads"] == json!([]) && ui["recent_sessions"] == json!([]) && ui["recent_cwds"] == json!([]));
        assert!(ui["selected_thread_id"].is_null() && ui["active_snapshot"].is_null() && store.subscriptions_for_reconnect().is_empty());
        { let inner = store.lock(); assert!(inner.ordered.is_empty() && inner.discovered.is_empty() && inner.awaiting_snapshot.is_empty()); }

        store.report_error("command_queue_full");
        store.set_connection(ConnectionStatus::RepairRequired { message: "gone".into() });
        assert!(view(&store)["connection"] == json!({"status": "repair_required", "message": "gone"}) && view(&store)["last_error"].is_null());

        let store = MobileStateStore::default();
        store.select_thread(Some("t".into()));
        let exp = WsServerMsg::HistoryExpired { thread_id: "t".into(), epoch: "a".into(), earliest_seq: 10 };
        assert!(store.apply_server_msg(exp.clone()).is_empty() && store.apply_server_msg(exp.clone()).is_empty());
        let mut fresh = snapshot("t"); (fresh.seq, fresh.thread.last_seq) = (20, 20);
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: fresh.clone() });
        assert!(store.apply_server_msg(exp).is_empty());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: fresh });
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 20);

        for epoch in ["a", "b"] {
            let store = MobileStateStore::default();
            store.apply_server_msg(hello(vec![snapshot("gone").thread]));
            store.select_thread(Some("gone".into()));
            let mut next = hello(vec![snapshot("other").thread]);
            if let WsServerMsg::Hello { epoch: v, .. } = &mut next { *v = epoch.into(); }
            store.apply_server_msg(next);
            assert!(store.lock().ui.selected_thread_id.is_none() && store.subscriptions_for_reconnect().is_empty());
        }
    }

    #[test]
    fn watched_session_snapshot_syncs_recent_row_guards_revisions_and_survives_stale_bootstrap() {
        let store = MobileStateStore::default();
        store.apply_bootstrap(serde_json::from_value(json!({
            "recent_sessions": [{
                "id": "conv-1", "provider": "antigravity", "title": "AG Chat", "resume_id": "conv-1",
                "status": "active", "turn_completed": false, "live_activity": "Running build",
                "updated_at": "2026-12-11T10:00:00Z"
            }]
        })).unwrap());
        assert!(store.busy());

        store.watch_session(Some((Provider::Antigravity, "conv-1".into())));
        let mk_tr = |rev: u64, status: &str, done: bool| RemoteSessionTranscript {
            id: "conv-1".into(), provider: Provider::Antigravity, title: "AG Chat".into(),
            cwd: None, project: None, cli_resumable: false, status: status.into(),
            turn_completed: done, active_run: false, live_activity: None, updated_at: Some("2026-12-11T10:00:05Z".into()),
            revision: rev, latest_plan: vec![], items: vec![],
        };
        store.apply_server_msg(WsServerMsg::SessionSnapshot { transcript: mk_tr(20, "recent", true) });
        let ui = view(&store);
        assert_eq!(ui["watched_session"]["revision"], 20);
        assert_eq!(ui["recent_sessions"][0]["status"], "recent");
        assert_eq!(ui["recent_sessions"][0]["turn_completed"], true);
        assert!(!store.busy());

        // Older revision is rejected.
        store.apply_server_msg(WsServerMsg::SessionSnapshot { transcript: mk_tr(10, "active", false) });
        assert_eq!(view(&store)["watched_session"]["revision"], 20);

        // Stale HTTP bootstrap cannot revert watched_session back to active.
        store.apply_bootstrap(serde_json::from_value(json!({
            "recent_sessions": [{
                "id": "conv-1", "provider": "antigravity", "title": "AG Chat", "resume_id": "conv-1",
                "status": "active", "turn_completed": false, "live_activity": "Old step",
                "updated_at": "2026-12-11T10:00:00Z"
            }]
        })).unwrap());
        assert_eq!(view(&store)["recent_sessions"][0]["status"], "recent");
        assert_eq!(view(&store)["recent_sessions"][0]["turn_completed"], true);
    }

    const EARLIER: &str = "2026-12-11T10:00:00Z";
    const ENDED: &str = "2026-12-11T10:00:05Z";
    const LATER: &str = "2026-12-11T19:00:06+09:00";

    fn active_poll(revision: u64, updated_at: &str) -> RemoteBootstrap {
        serde_json::from_value(json!({"recent_sessions": [{
            "id": "listed", "provider": "ClAuDe", "title": "Fixture", "resume_id": "resume",
            "status": "active", "live_activity": "Reading", "updated_at": updated_at, "revision": revision
        }]})).unwrap()
    }

    fn completed(id: &str, revision: u64) -> WsServerMsg {
        serde_json::from_value(json!({"op": "session_snapshot", "transcript": {
            "id": id, "provider": "claude", "title": "Fixture", "status": "recent",
            "turn_completed": true, "updated_at": ENDED, "revision": revision
        }})).unwrap()
    }

    fn watch(store: &MobileStateStore, id: &str) {
        store.watch_session(Some((Provider::Claude, id.into())));
    }

    #[test]
    fn unwatched_completion_survives_delayed_polls_and_stale_rewatch() {
        for (done_rev, poll_rev, poll_time) in [(20, 19, LATER), (20, 20, EARLIER), (20, 0, ENDED), (0, 0, EARLIER)] {
            let store = MobileStateStore::default();
            store.apply_bootstrap(active_poll(0, EARLIER));
            watch(&store, "resume");
            let WsServerMsg::SessionSnapshot { mut transcript } = completed("resume", done_rev) else { unreachable!() };
            transcript.items.push(serde_json::from_value(json!({
                "id": "final", "role": "assistant", "kind": "message", "text": "Final  reply", "timestamp": ENDED
            })).unwrap());
            store.apply_server_msg(WsServerMsg::SessionSnapshot { transcript });
            assert!(!store.busy());
            let row = view(&store)["recent_sessions"][0].clone();
            assert_eq!(row["status"], "recent");
            assert_eq!(row["revision"], done_rev);
            assert_eq!(row["turn_completed"], true);
            assert_eq!(row["updated_at"], ENDED);
            assert_eq!(row["preview"], "Final reply");
            assert!(row.get("live_activity").is_none());

            store.watch_session(None);
            let mut delayed = active_poll(poll_rev, poll_time);
            delayed.recent_sessions[0].preview = Some("Earlier reply".into());
            store.apply_bootstrap(delayed);
            let ui = view(&store);
            assert!(ui.get("watched_session").is_none());
            assert_eq!(ui["recent_sessions"][0], row);
            if done_rev > 0 {
                let mut equivalent = active_poll(done_rev, ENDED);
                equivalent.recent_sessions[0].preview = Some("Server preview".into());
                store.apply_bootstrap(equivalent);
                assert_eq!(view(&store)["recent_sessions"][0]["preview"], "Server preview");
                watch(&store, "listed");
                let version = store.version();
                for msg in [completed("listed", 19), completed("listed", 0), completed("other", 30)] {
                    store.apply_server_msg(msg);
                    assert_eq!(store.version(), version);
                }
            }
            let mut newer = active_poll(21, LATER);
            newer.recent_sessions[0].preview = Some("Next reply".into());
            store.apply_bootstrap(newer);
            assert_eq!(view(&store)["recent_sessions"][0]["preview"], "Next reply");
        }
    }

    #[test]
    fn newer_polled_turn_replaces_completion_and_fences_late_frames() {
        for (revision, updated_at) in [(21, EARLIER), (0, LATER)] {
            let store = MobileStateStore::default();
            watch(&store, "resume");
            store.apply_server_msg(completed("resume", 20));
            store.watch_session(None);
            let newer = active_poll(revision, updated_at);
            store.apply_bootstrap(newer.clone());
            assert!(store.busy());
            let active = view(&store)["recent_sessions"][0].clone();
            assert_eq!(active, json!(newer.recent_sessions[0]));
            assert!(!store.apply_bootstrap(newer));
            store.apply_bootstrap(active_poll(0, "2026-12-11T09:59:00Z"));
            assert_eq!(view(&store)["recent_sessions"][0], active);
            watch(&store, "listed");
            for stale in [0, 19, 20] {
                store.apply_server_msg(completed("listed", stale));
                assert!(view(&store).get("watched_session").is_none());
            }
        }
    }

    #[test]
    fn watch_failure_wakes_ui_and_resets_on_recovery_or_navigation() {
        let store = MobileStateStore::default();
        watch(&store, "resume");
        store.apply_server_msg(completed("resume", 10));
        let missing = WsServerMsg::Error {
            thread_id: None, code: "session_not_found".into(), message: "Session unavailable".into()
        };
        let version = store.version();
        store.apply_server_msg(missing.clone());
        assert!(store.version() > version);
        let failed = view(&store);
        assert_eq!(failed["watched_session_ended"], true);
        assert!(failed["last_error"].is_null());
        store.apply_server_msg(completed("resume", 0));
        assert_eq!(view(&store), failed);
        store.apply_server_msg(completed("resume", 10));
        assert!(view(&store).get("watched_session_ended").is_none());
        store.report_error("existing_error");
        store.apply_server_msg(missing.clone());
        assert_eq!(view(&store)["last_error"], "existing_error");
        watch(&store, "other");
        assert!(view(&store).get("watched_session_ended").is_none());
        store.apply_server_msg(missing);
        store.watch_session(None);
        assert!(view(&store).get("watched_session_ended").is_none());
    }

    #[test]
    fn revision_history_is_bounded_and_scoped_to_epoch_endpoint_and_authorization() {
        let store = MobileStateStore::default();
        store.begin_connection("https://one.example".into());
        store.apply_server_msg(hello(vec![]));
        for i in 0..=MAX_ACCEPTED_SESSIONS {
            let id = format!("session-{i}");
            watch(&store, &id);
            store.apply_server_msg(completed(&id, 20));
        }
        assert_eq!(store.lock().accepted_sessions.len(), MAX_ACCEPTED_SESSIONS);
        store.apply_bootstrap(active_poll(0, EARLIER));
        watch(&store, "resume");
        store.apply_server_msg(completed("resume", 20));
        store.apply_server_msg(hello(vec![]));
        assert_eq!(view(&store)["watched_session"]["revision"], 20);
        store.end_session_watch();

        let mut restart = hello(vec![]);
        if let WsServerMsg::Hello { epoch, .. } = &mut restart { *epoch = "b".into(); }
        store.apply_server_msg(restart);
        assert!(store.lock().accepted_sessions.is_empty());
        let ui = view(&store);
        assert!(ui.get("watched_session").is_none() && ui.get("watched_session_ended").is_none());
        store.apply_server_msg(completed("resume", 1));
        assert_eq!(view(&store)["watched_session"]["revision"], 1);
        assert_eq!(view(&store)["recent_sessions"][0]["revision"], 1);

        store.begin_connection("https://one.example".into());
        assert!(!store.lock().accepted_sessions.is_empty());
        store.begin_connection("https://two.example".into());
        assert!(store.lock().accepted_sessions.is_empty());
        watch(&store, "resume");
        store.apply_server_msg(completed("resume", 2));
        store.set_connection(ConnectionStatus::AuthRevoked);
        assert!(store.lock().accepted_sessions.is_empty());
    }

    #[test]
    fn a_304_ends_the_grace_of_threads_missing_from_the_last_list() {
        let ghost_store = || {
            let store = MobileStateStore::default();
            store.apply_server_msg(hello(vec![snapshot("old").thread]));
            store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot("ghost") });
            store.select_thread(Some("ghost".into()));
            store.apply_bootstrap(bootstrap(&["old"]));
            assert_eq!(ids(&view(&store)), ["ghost", "old"]);
            store
        };
        // 200 -> 304 behaves like 200 -> 200.
        let store = ghost_store();
        let version = store.version();
        assert!(store.note_bootstrap_unchanged() && store.version() == version + 1);
        assert!(ids(&view(&store)) == ["old"] && view(&store)["selected_thread_id"].is_null() && store.subscriptions_for_reconnect().is_empty());
        assert!(!store.note_bootstrap_unchanged() && store.version() == version + 1);

        // A thread first seen after the last 200 also gets exactly one poll of grace.
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot("late") });
        assert!(!store.note_bootstrap_unchanged());
        assert_eq!(ids(&view(&store)), ["late", "old"]);
        assert!(store.note_bootstrap_unchanged());
        assert_eq!(ids(&view(&store)), ["old"]);

        // Being listed by a later 200 or by a new Hello makes the thread permanent again.
        let store = ghost_store();
        store.apply_bootstrap(bootstrap(&["old", "ghost"]));
        assert!(!store.note_bootstrap_unchanged());
        let store = ghost_store();
        store.apply_server_msg(hello(vec![snapshot("old").thread, snapshot("ghost").thread]));
        assert!(!store.note_bootstrap_unchanged());
        assert_eq!(ids(&view(&store)), ["ghost", "old"]);
    }

    #[test]
    fn a_polled_revision_ahead_of_a_delta_requests_a_fresh_snapshot() {
        let store = MobileStateStore::default();
        watch(&store, "resume");
        store.apply_server_msg(completed("resume", 20));
        let delta: WsServerMsg = serde_json::from_value(json!({"op": "session_delta", "delta": {
            "provider": "claude", "id": "resume", "title": "Fixture", "status": "recent", "updated_at": ENDED,
            "revision": 21, "base_revision": 20, "base_item_count": 0, "drop_prefix": 0, "keep_len": 0, "items": []
        }})).unwrap();
        store.apply_bootstrap(active_poll(22, LATER));
        let row = view(&store)["recent_sessions"][0].clone();
        store.apply_server_msg(delta);
        assert_eq!(store.watched_revision(), Some(20));
        assert!(store.take_watch_resync(), "a dropped delta must not leave the transcript behind");
        assert_eq!(view(&store)["recent_sessions"][0], row);
        store.apply_server_msg(completed("resume", 22));
        assert_eq!(store.watched_revision(), Some(22));
        assert!(!store.take_watch_resync());
    }

    #[test]
    fn preview_text_matches_collapse_then_truncate() {
        for text in ["", "  \n ", "one", " 안녕  하세요\n🚀\tnocap ", "a b c d e f g", "abcdefgh ij"] {
            for limit in 0..12 {
                let expected: String = text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into_chars()
                    .take(limit)
                    .collect();
                assert_eq!(preview_text(text, limit), expected);
            }
        }
        let store = MobileStateStore::default();
        assert!(format!("{store:?}").contains("threads: 0 cached"));
    }

    #[test]
    fn older_thread_snapshot_does_not_consume_pending_resync() {
        let store = MobileStateStore::default();
        let mut head = snapshot("t");
        head.seq = 5;
        head.thread.last_seq = 5;
        store.select_thread(Some("t".into()));
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: head.clone() });
        store.resync_thread("t");
        let version = store.version();
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot("t") });
        assert_eq!(store.version(), version);
        assert_eq!(view(&store)["active_snapshot"]["seq"], 5);
        assert_eq!(store.subscriptions_for_reconnect()[0].epoch, None);
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: head });
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 5);
        store.resync_thread("t");
        let mut restarted = snapshot("t");
        restarted.epoch = "b".into();
        restarted.thread.epoch = "b".into();
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: restarted });
        let cursor = &store.subscriptions_for_reconnect()[0];
        assert_eq!((cursor.epoch.as_deref(), cursor.after_seq), (Some("b"), 0));
    }

    #[test]
    fn stale_bootstrap_head_and_gap_buffer_trigger_resync() {
        let store = MobileStateStore::default();
        let mut s = snapshot("t1");
        (s.seq, s.thread.last_seq, s.thread.status) = (2, 2, ThreadRunStatus::Running);
        store.apply_server_msg(hello(vec![s.thread.clone()]));
        store.select_thread(Some("t1".into()));
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: s.clone() });

        // Out-of-order event seq=4 buffers and arms gap_buffered.
        let ev4 = chat_protocol::HarnessEvent {
            v: 1, epoch: s.epoch.clone(), seq: 4, thread_id: "t1".into(), provider: Provider::Codex,
            turn_id: None, item_id: None, timestamp: "now".into(),
            payload: chat_protocol::HarnessEventPayload::TurnCompleted { turn_id: "turn-1".into(), status: "completed".into(), error: None },
        };
        store.apply_server_msg(WsServerMsg::Event { event: ev4 });
        assert!(store.has_gap_buffered());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: s.clone() });
        assert!(store.has_gap_buffered());
        let repair = store.resync_gap_buffered();
        assert_eq!(repair.len(), 1);
        assert_eq!(repair[0].thread_id, "t1");
        assert!(!store.has_gap_buffered());

        // Clear awaiting_snapshot with fresh snapshot at seq=2, then bootstrap reports seq=5 idle.
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: s.clone() });
        let mut head = s.thread.clone();
        (head.last_seq, head.status) = (5, ThreadRunStatus::Idle);
        store.apply_bootstrap(serde_json::from_value(json!({ "threads": [head] })).unwrap());
        let stale = store.stale_selected_resync();
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].thread_id, "t1");
    }

    fn delta(seq: u64) -> WsServerMsg {
        serde_json::from_value(json!({"op": "event", "event": {
            "v": chat_protocol::PROTOCOL_VERSION, "thread_id": "t", "epoch": "a", "seq": seq, "provider": "codex",
            "timestamp": format!("2026-12-05T01:00:{seq:02}Z"),
            "payload": {"kind": "text_delta", "item_id": "msg", "delta": format!("{seq};")}
        }})).unwrap()
    }

    /// What the Mac holds after `seq` events, folded by the reducer both sides share.
    fn mac_snapshot(seq: u64) -> ThreadSnapshot {
        let mut st = OrderedThreadState::from_snapshot(snapshot("t"));
        for s in 1..=seq {
            let WsServerMsg::Event { event } = delta(s) else { unreachable!() };
            assert_eq!(st.apply_event(event), ApplyOutcome::Applied(1));
        }
        st.snapshot
    }

    /// The reducer's `(last_seq, buffered_gap_len)` for thread "t", which the copies kept for replay must match.
    fn progress(store: &MobileStateStore) -> (u64, usize) {
        let inner = store.lock();
        let st = &inner.ordered["t"];
        assert_eq!(inner.gap_buffered.get("t").map_or(0, Vec::len), st.buffered_gap_len());
        (st.last_seq(), st.buffered_gap_len())
    }

    /// A chat at sequence 7 whose items each take a quarter of what a shortened chat may keep.
    fn chat(id: &str, items: usize) -> ThreadSnapshot {
        let mut s = snapshot(id);
        (s.seq, s.thread.last_seq) = (7, 7);
        s.items = (0..items).map(|n| serde_json::from_value(json!({
            "id": format!("{id}-{n}"), "role": "assistant", "kind": "message",
            "text": "x".repeat(IDLE_TAIL_BYTES / 4), "timestamp": "2026-12-05T00:00:00Z"
        })).unwrap()).collect();
        s
    }

    /// Turns to a chat as the connection loop does, leaving `budget` bytes for the idle ones.
    fn open(store: &MobileStateStore, id: &str, budget: usize) -> SubscribeTarget {
        store.select_thread(Some(id.into()));
        store.lock().follow_selected(budget);
        store.subscriptions_for_reconnect().remove(0)
    }

    fn visit(store: &MobileStateStore, ids: &[&str], budget: usize) {
        for id in ids {
            open(store, id, budget);
            store.apply_server_msg(WsServerMsg::Snapshot { snapshot: chat(id, 8) });
        }
    }

    fn kept(store: &MobileStateStore, id: &str) -> usize { store.lock().ordered[id].snapshot.items.len() }

    #[test]
    fn size_estimates_count_every_metadata_object() {
        assert_eq!(value_bytes(&json!({"a": {"b": "xyz"}, "c": [1, null]})), 2 * 640 + 3 + 3 + 2 * size_of::<Value>());
    }

    #[test]
    fn idle_chats_past_their_budget_keep_only_their_newest_items() {
        let store = MobileStateStore::default();
        visit(&store, &["a", "b", "c", "d"], snapshot_bytes(&chat("a", 8)));
        // "d" is open, "c" was opened before it, and the budget holds one more: the latest of the rest.
        assert_eq!(["a", "b", "c", "d"].map(|id| kept(&store, id)), [3, 8, 8, 8]);
        assert_eq!(store.lock().ordered["a"].snapshot.items, chat("a", 8).items[5..]);
    }

    #[test]
    fn a_shortened_chat_opens_on_its_tail_and_asks_for_one_full_snapshot() {
        let store = MobileStateStore::default();
        visit(&store, &["a", "b", "c"], 0);
        assert_eq!(open(&store, "a", 0), SubscribeTarget { thread_id: "a".into(), epoch: None, after_seq: 0 });
        let ui = view(&store);
        assert_eq!(ui["active_snapshot"]["items"], json!(chat("a", 8).items[5..]));
        assert_eq!((&ui["active_snapshot"]["seq"], &ui["active_snapshot"]["thread"]["last_seq"]), (&json!(0), &json!(7)));
        // The Mac sends this ahead of the snapshot. Asking again would download it twice.
        let expired = WsServerMsg::HistoryExpired { thread_id: "a".into(), epoch: "a".into(), earliest_seq: 5 };
        assert!(store.apply_server_msg(expired).is_empty());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: chat("a", 8) });
        assert_eq!(view(&store)["active_snapshot"], json!(chat("a", 8)));
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 7);
    }

    #[test]
    fn late_repairs_at_home_only_invalidate_the_next_cursor() {
        let WsServerMsg::Event { mut event } = delta(8) else { unreachable!() };
        event.epoch = "other".into();
        for msg in [
            WsServerMsg::HistoryExpired { thread_id: "t".into(), epoch: "a".into(), earliest_seq: 9 },
            WsServerMsg::Event { event },
        ] {
            let store = MobileStateStore::default();
            store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac_snapshot(7) });
            assert_eq!(store.select_thread(Some("t".into())).unwrap().after_seq, 7);
            store.select_thread(None);
            assert!(store.apply_server_msg(msg).is_empty());
            assert!(store.subscriptions_for_reconnect().is_empty());
            assert_eq!(store.select_thread(Some("t".into())).unwrap(),
                SubscribeTarget { thread_id: "t".into(), epoch: None, after_seq: 0 });
        }
    }

    #[test]
    fn late_events_reach_the_previous_chat_and_ask_nothing_for_a_shortened_one() {
        let store = MobileStateStore::default();
        visit(&store, &["t", "b"], 0);
        assert!(store.apply_server_msg(delta(8)).is_empty());
        assert_eq!(kept(&store, "t"), 9);
        visit(&store, &["c"], 0);
        let version = store.version();
        assert!(store.apply_server_msg(delta(9)).is_empty());
        assert_eq!((store.version(), kept(&store, "t")), (version, 4));
    }

    #[test]
    fn a_chat_is_not_shortened_while_a_gap_in_it_is_being_repaired() {
        let store = MobileStateStore::default();
        visit(&store, &["t"], 0);
        // Event 8 is missing, so 9 is held.
        store.apply_server_msg(delta(9));
        visit(&store, &["b", "c"], 0);
        assert_eq!((kept(&store, "t"), kept(&store, "b")), (8, 8));
        // The repair only asks for the open chat, so for this one it ends here.
        assert!(store.resync_gap_buffered().is_empty());
        visit(&store, &["d"], 0);
        assert_eq!((kept(&store, "t"), kept(&store, "b")), (3, 3));
        assert_eq!(store.lock().ordered["t"].buffered_gap_len(), 0);
    }

    #[test]
    fn shortening_changes_neither_the_version_nor_the_json() {
        let store = MobileStateStore::default();
        visit(&store, &["a", "b"], 0);
        store.select_thread(Some("c".into()));
        let before = store.drain_snapshot_arc();
        store.lock().follow_selected(0);
        assert_eq!(kept(&store, "a"), 3);
        assert!(Arc::ptr_eq(&before, &store.drain_snapshot_arc()));
        store.lock().cached_json = None;
        assert_eq!(before, store.drain_snapshot_arc());
    }

    #[test]
    fn a_shortened_chat_survives_a_reconnect_and_goes_with_its_thread() {
        let store = MobileStateStore::default();
        visit(&store, &["a", "b", "c"], 0);
        let listed = |ids: &[&str]| hello(ids.iter().map(|id| chat(id, 0).thread).collect());
        store.apply_server_msg(listed(&["a", "b", "c"]));
        assert_eq!((kept(&store, "a"), open(&store, "a", 0).epoch), (3, None));
        store.apply_server_msg(listed(&["b", "c"]));
        let inner = store.lock();
        assert!(!inner.ordered.contains_key("a") && !inner.awaiting_snapshot.contains_key("a"));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// A Mac goes on with four chats while the phone turns from one to another and loses its socket. The Mac
        /// answers a subscription as `stream` in its `ws.rs` does.
        #[test]
        fn the_open_chat_always_catches_up_and_idle_ones_stay_within_their_budget(
            budget in prop::sample::select(vec![0, snapshot_bytes(&chat("a", 7)), usize::MAX]),
            steps in prop::collection::vec((0..3u8, 0..4usize, any::<bool>()), 1..40),
        ) {
            let ids = ["a", "b", "c", "d"];
            let store = MobileStateStore::default();
            let mut mac = ids.map(|id| OrderedThreadState::from_snapshot(chat(id, 5)));
            let mut log = ids.map(|_| Vec::new());
            let (mut selected, mut previous, mut subscribed) = (None, None, None);
            // Chats whose stream has brought every event so far. Frames of those the phone left may still arrive.
            let mut unbroken = [false; 4];
            for (step, i, late) in steps {
                if step == 0 {
                    open(&store, ids[i], budget);
                    if selected != Some(i) { (selected, previous) = (Some(i), selected); }
                } else {
                    let WsServerMsg::Event { mut event } = delta(mac[i].last_seq() + 1) else { unreachable!() };
                    event.thread_id = ids[i].into();
                    mac[i].apply_event(event.clone());
                    log[i].push(WsServerMsg::Event { event: event.clone() });
                    // Step 2 loses the socket before the event gets through.
                    unbroken[i] &= step == 1 && (late || subscribed == Some(i));
                    if unbroken[i] {
                        let ev = WsServerMsg::Event { event };
                        prop_assert!(store.apply_server_msg(ev).is_empty());
                    }
                }
                if step == 2 {
                    store.apply_server_msg(hello(mac.iter().map(|st| st.snapshot.thread.clone()).collect()));
                    (subscribed, unbroken) = (None, [false; 4]);
                }
                if let Some(i) = selected && let Some(target) = store.subscriptions_for_reconnect().pop() && subscribed != selected {
                    (subscribed, unbroken[i]) = (selected, true);
                    let reply = if target.epoch.is_some() { log[i][target.after_seq as usize - 7..].to_vec() } else {
                        let expired = WsServerMsg::HistoryExpired { thread_id: target.thread_id, epoch: "a".into(), earliest_seq: 8 };
                        vec![expired, WsServerMsg::Snapshot { snapshot: mac[i].snapshot.clone() }]
                    };
                    for msg in reply { prop_assert!(store.apply_server_msg(msg).is_empty()); }
                }
                let inner = store.lock();
                if let Some(i) = selected { prop_assert!(inner.ordered[ids[i]].snapshot == mac[i].snapshot, "the open chat is behind"); }
                let whole: usize = (0..4).filter(|i| selected != Some(*i) && previous != Some(*i))
                    .filter_map(|i| inner.ordered.get(ids[i])).map(|st| snapshot_bytes(&st.snapshot))
                    .filter(|bytes| *bytes > IDLE_TAIL_BYTES).sum();
                prop_assert!(whole <= budget, "{whole} bytes of idle chats");
            }
        }
    }

    #[test]
    fn the_drained_json_is_sized_from_the_last_one() {
        let store = MobileStateStore::default();
        visit(&store, &["t"], 0);
        store.drain_snapshot_arc();
        store.apply_server_msg(delta(8));
        let large = store.drain_snapshot_arc();
        assert!(large.capacity() <= large.len() + large.len() / 4);
        {
            let mut inner = store.lock();
            (inner.cached_json, inner.json_len) = (None, 0);
        }
        assert_eq!(large, store.drain_snapshot_arc());
        store.select_thread(None);
        let small = store.drain_snapshot_arc();
        assert!(small.len() < large.len() / 100 && small.capacity() <= 2 * small.len());
    }

    #[test]
    fn newer_snapshot_applies_the_event_buffered_past_it() {
        let gapped = |buffered: u64| {
            let store = MobileStateStore::default();
            store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac_snapshot(2) });
            store.select_thread(Some("t".into()));
            store.apply_server_msg(delta(buffered));
            assert!(progress(&store) == (2, 1) && store.has_gap_buffered());
            store
        };

        // Snapshot 3 closes the gap, so event 4 applies at once and there is nothing left to repair.
        let store = gapped(4);
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac_snapshot(3) });
        assert_eq!(progress(&store), (4, 0));
        assert!(!store.has_gap_buffered());
        let ui = view(&store);
        assert_eq!(ui["active_snapshot"], json!(mac_snapshot(4)));
        assert_eq!(ui["threads"], json!([mac_snapshot(4).thread]));
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 4);
        // The stream that sent snapshot 3 continues with event 4, which must not apply twice.
        let version = store.version();
        store.apply_server_msg(delta(4));
        assert_eq!(store.version(), version);

        // Event 4 is still missing after snapshot 3, so event 5 stays buffered and the repair stays armed.
        let store = gapped(5);
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac_snapshot(3) });
        assert_eq!(progress(&store), (3, 1));
        assert!(store.has_gap_buffered());
        assert_eq!(view(&store)["active_snapshot"], json!(mac_snapshot(3)));
        store.apply_server_msg(delta(4));
        assert_eq!(progress(&store), (5, 0));
        assert!(!store.has_gap_buffered());
        assert_eq!(view(&store)["active_snapshot"], json!(mac_snapshot(5)));

        // A restarted thread numbers its events afresh, so nothing buffered may cross into the new epoch.
        let store = gapped(4);
        let mut restarted = mac_snapshot(3);
        (restarted.epoch, restarted.thread.epoch) = ("b".into(), "b".into());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: restarted.clone() });
        assert_eq!(progress(&store), (3, 0));
        assert!(!store.has_gap_buffered());
        assert_eq!(view(&store)["active_snapshot"], json!(restarted));
    }

    #[test]
    fn snapshots_drop_only_the_buffered_events_they_cover() {
        // Buffer every subset of events 4..=8 at seq 2, then apply every pair of snapshots up to 9.
        let mac: Vec<_> = (0..=9).map(mac_snapshot).collect();
        for mask in 0u32..32 {
            let buffered: Vec<u64> = (4..=8).filter(|seq| mask >> (seq - 4) & 1 == 1).collect();
            for (first, second) in (2..=9).flat_map(|a| (2..=9).map(move |b| (a, b))) {
                let store = MobileStateStore::default();
                store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac[2].clone() });
                // Reverse delivery buffers every event, even those that are contiguous with each other.
                for &seq in buffered.iter().rev() { store.apply_server_msg(delta(seq)); }
                let mut last = 2;
                for head in [first, second] {
                    store.apply_server_msg(WsServerMsg::Snapshot { snapshot: mac[head as usize].clone() });
                    last = last.max(head);
                    while buffered.contains(&(last + 1)) { last += 1; }
                    let waiting = buffered.iter().filter(|&&seq| seq > last).count();
                    let case = format!("buffered {buffered:?}, snapshots {first} then {second}, now at {head}");
                    assert_eq!(progress(&store), (last, waiting), "{case}");
                    assert_eq!(store.has_gap_buffered(), waiting > 0, "{case}");
                    assert_eq!(store.lock().ordered["t"].snapshot, mac[last as usize], "{case}");
                }
                // Closing the gaps one by one also drains the buffer in parts.
                for seq in 3..=9 {
                    store.apply_server_msg(delta(seq));
                    assert!(progress(&store).0 >= seq);
                }
                assert_eq!(progress(&store), (9, 0));
                assert!(!store.has_gap_buffered());
                assert_eq!(store.lock().ordered["t"].snapshot, mac[9]);
            }
        }
    }

    #[test]
    fn session_delta_applies_rolling_updates_ignores_stale_and_requests_resync_on_mismatch() {
        use chat_protocol::{ChatItem, ChatRole};
        let store = MobileStateStore::default();
        store.watch_session(Some((Provider::Claude, "sess-1".into())));
        let mk_item = |id: &str, text: &str| ChatItem {
            id: id.into(), turn_id: None, role: ChatRole::Assistant, kind: ChatItemKind::Message,
            text: text.into(), title: None, status: None, tool_name: None, command: None, cwd: None,
            diff: None, parent_tool_use_id: None, plan_steps: vec![], metadata: Value::Null,
            timestamp: "2026-12-23T00:00:00Z".into(),
        };
        let mk_tr = |rev: u64, items: Vec<ChatItem>| RemoteSessionTranscript {
            id: "sess-1".into(), provider: Provider::Claude, title: "Watch".into(),
            cwd: None, project: None, cli_resumable: true, status: "active".into(),
            turn_completed: false, active_run: true, live_activity: None,
            updated_at: Some("2026-12-23T00:00:00Z".into()), revision: rev,
            latest_plan: vec![], items,
        };

        // Missing baseline triggers resync.
        let orphan_base = mk_tr(1, vec![mk_item("a", "1")]);
        let orphan_next = mk_tr(2, vec![mk_item("a", "1"), mk_item("b", "2")]);
        let orphan_delta = orphan_base.diff_to(&orphan_next).unwrap();
        store.apply_server_msg(WsServerMsg::SessionDelta { delta: orphan_delta.clone() });
        assert!(store.take_watch_resync());
        assert!(!store.take_watch_resync());

        // Seed snapshot, then apply rolling delta.
        let items0 = vec![mk_item("a", "1"), mk_item("b", "2"), mk_item("c", "3")];
        let s0 = mk_tr(1, items0.clone());
        store.apply_server_msg(WsServerMsg::SessionSnapshot { transcript: s0.clone() });
        let s1 = mk_tr(2, vec![items0[1].clone(), items0[2].clone(), mk_item("d", "4")]);
        let d1 = s0.diff_to(&s1).unwrap();
        store.apply_server_msg(WsServerMsg::SessionDelta { delta: d1 });
        let ui = view(&store);
        assert_eq!(ui["watched_session"]["revision"], 2);
        assert_eq!(ui["watched_session"]["items"].as_array().unwrap().len(), 3);
        assert_eq!(ui["watched_session"]["items"][0]["id"], "b");
        assert_eq!(ui["watched_session"]["items"][2]["id"], "d");
        assert!(!store.take_watch_resync());

        // Stale delta (rev < 2) and unwatched session delta are ignored without resync.
        let mut stale = orphan_delta;
        stale.revision = 1;
        store.apply_server_msg(WsServerMsg::SessionDelta { delta: stale });
        assert!(!store.take_watch_resync());
        let mut wrong_id = s1.diff_to(&mk_tr(3, vec![items0[2].clone(), mk_item("d", "4")])).unwrap();
        wrong_id.id = "other".into();
        store.apply_server_msg(WsServerMsg::SessionDelta { delta: wrong_id });
        assert!(!store.take_watch_resync());

        // Mismatched base_revision requests resync.
        let mut bad_base = s0.diff_to(&mk_tr(3, vec![items0[1].clone(), mk_item("e", "5")])).unwrap();
        bad_base.base_revision = 99;
        store.apply_server_msg(WsServerMsg::SessionDelta { delta: bad_base });
        assert!(store.take_watch_resync());
    }
}
