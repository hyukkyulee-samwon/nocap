use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard},
};

use chat_protocol::{
    AlertCursor, ApplyOutcome, CookOrderProjection, HarnessThreadSummary, MobileAlert,
    OrderedThreadState, ProviderCapabilities, SubscribeTarget, ThreadRunStatus, ThreadSnapshot,
    WsServerMsg,
};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
        retry_in_ms: u64,
    },
    AuthRevoked,
    UpdateRequired,
    // The app offers a new pairing code while the tunnel is unreachable.
    RepairRequired {
        message: String,
    },
    Error {
        message: String,
    },
}

const UPDATE_REQUIRED: &str =
    "This app and your Mac run incompatible nocap versions. Update both to reconnect.";

#[derive(Debug, Clone, Serialize)]
pub struct CommandAckState {
    pub command_id: String,
    pub ok: bool,
    pub error: Option<String>,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteRecentSession {
    pub id: String,
    pub provider: String,
    pub title: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub resume_id: String,
    // False for a session only its desktop app can reopen. Older gateways list resumable ones only.
    #[serde(default = "yes")]
    pub cli_resumable: bool,
    #[serde(default)]
    pub message_count: u32,
    #[serde(default)]
    pub preview: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_activity: Option<String>,
}

fn yes() -> bool {
    true
}

/// A folder on the Mac offered when starting a new chat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentWorkspace {
    pub path: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub provider: String,
}

// A list entry from a newer gateway can be skipped without failing the whole poll.
fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned>(source: D) -> Result<Vec<T>, D::Error> {
    let entries = Option::<Vec<Value>>::deserialize(source)?.unwrap_or_default();
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteBootstrapDevice {
    #[serde(default)]
    pub allow_write: bool,
    #[serde(default)]
    pub allow_approvals: bool,
}

/// Body of `GET /api/remote/bootstrap`.
#[derive(Debug, Clone, Deserialize)]
pub struct RemoteBootstrap {
    #[serde(default)]
    pub device: Option<RemoteBootstrapDevice>,
    #[serde(default, deserialize_with = "readable")]
    pub capabilities: Vec<ProviderCapabilities>,
    #[serde(default, deserialize_with = "readable")]
    pub cook_order: Vec<CookOrderProjection>,
    #[serde(default, deserialize_with = "readable")]
    pub threads: Vec<HarnessThreadSummary>,
    // Gateways older than the recent-sessions list omit it.
    #[serde(default, deserialize_with = "readable")]
    pub recent_sessions: Vec<RemoteRecentSession>,
    // Gateways older than the workspace list omit it, and the UI derives one instead.
    #[serde(default, deserialize_with = "readable")]
    pub recent_cwds: Vec<RecentWorkspace>,
    #[serde(default)]
    pub alert_head: Option<AlertCursor>,
    #[serde(default, deserialize_with = "readable")]
    pub recent_alerts: Vec<MobileAlert>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MobileUiState {
    pub version: u64,
    pub connection: ConnectionStatus,
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_write: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_approvals: Option<bool>,
    pub epoch: Option<String>,
    pub capabilities: Vec<ProviderCapabilities>,
    pub cook_order: Vec<CookOrderProjection>,
    pub threads: Vec<HarnessThreadSummary>,
    #[serde(default)]
    pub recent_sessions: Vec<RemoteRecentSession>,
    #[serde(default)]
    pub recent_cwds: Vec<RecentWorkspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_head: Option<AlertCursor>,
    #[serde(default)]
    pub recent_alerts: Vec<MobileAlert>,
    pub selected_thread_id: Option<String>,
    pub active_snapshot: Option<ThreadSnapshot>,
    pub pending_approvals_total: usize,
    pub last_error: Option<String>,
    pub last_command_ack: Option<CommandAckState>,
}

// RFC 3339 offsets can move a timestamp across a month or year boundary.
// March-based Gregorian day numbers only need a common origin for comparison.
fn timestamp_key(time: &str) -> Option<(i64, &str)> {
    let number = |range: std::ops::Range<usize>| time.get(range)?.parse::<i64>().ok();
    let mut year = number(0..4)?;
    let month = number(5..7)?;
    let day = number(8..10)?;
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    let tail = time.get(19..)?;
    let zone = tail.find(['Z', '+', '-'])?;
    let fraction = tail[..zone]
        .strip_prefix('.')
        .unwrap_or("")
        .trim_end_matches('0');
    let offset = match &tail[zone..] {
        "Z" => 0,
        tz => {
            let hours = tz.get(1..3)?.parse::<i64>().ok()?;
            let minutes = tz.get(4..6)?.parse::<i64>().ok()?;
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            sign * (hours * 60 + minutes)
        }
    };
    year -= i64::from(month <= 2);
    let march_month = (month + 9) % 12;
    let days = 365 * year + year.div_euclid(4) - year.div_euclid(100)
        + year.div_euclid(400)
        + (153 * march_month + 2) / 5
        + day
        - 1;
    Some((
        days * 86400 + hour * 3600 + (minute - offset) * 60 + second,
        fraction,
    ))
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Timestamp<'a> {
    Raw(&'a str),
    Utc(i64, &'a str),
}

impl<'a> Timestamp<'a> {
    fn of(raw: &'a str) -> Self {
        timestamp_key(raw).map_or(Self::Raw(raw), |(seconds, fraction)| {
            Self::Utc(seconds, fraction)
        })
    }
}

impl MobileUiState {
    fn advance_alert_head(&mut self, stream_id: &str, seq: u64) -> bool {
        if let Some(head) = &mut self.alert_head
            && head.stream_id == stream_id
        {
            if seq <= head.seq {
                return false;
            }
            head.seq = seq;
        } else {
            self.recent_alerts.clear();
            self.alert_head = Some(AlertCursor {
                stream_id: stream_id.into(),
                seq,
            });
        }
        true
    }

    fn merge_alert(&mut self, alert: MobileAlert) -> bool {
        const CAPACITY: usize = 64;
        let head_changed = self.advance_alert_head(&alert.stream_id, alert.seq);
        // All retained entries belong to the current stream.
        let alerts = &mut self.recent_alerts;
        let Err(index) = alerts.binary_search_by_key(&alert.seq, |entry| entry.seq) else {
            return head_changed;
        };
        if index == 0 && alerts.len() == CAPACITY {
            return head_changed;
        }
        alerts.insert(index, alert);
        if alerts.len() > CAPACITY {
            alerts.remove(0);
        }
        true
    }

    fn sort_threads(&mut self) {
        fn key(t: &HarnessThreadSummary) -> (u8, Reverse<Timestamp<'_>>, &str) {
            let rank = match t.status {
                ThreadRunStatus::NeedsApproval => 0,
                ThreadRunStatus::Running | ThreadRunStatus::Stopping => 1,
                _ => 2,
            };
            let time = Timestamp::of(&t.updated_at);
            (rank, Reverse(time), &t.thread_id)
        }
        self.threads.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
        self.pending_approvals_total = self.threads.iter().fold(0usize, |total, t| {
            total.saturating_add(t.pending_approval_count)
        });
    }

    // The folders of the listed chats, most recent first, for a gateway that sends no
    // workspace list of its own.
    fn derive_recent_cwds(&mut self) {
        let open = self.threads.iter().map(|t| {
            (
                Timestamp::of(&t.updated_at),
                t.cwd.as_deref(),
                None,
                t.provider.as_str(),
            )
        });
        let recent = self.recent_sessions.iter().map(|s| {
            (
                Timestamp::of(s.updated_at.as_deref().unwrap_or_default()),
                s.cwd.as_deref(),
                s.project.as_deref(),
                s.provider.as_str(),
            )
        });
        let mut candidates: Vec<_> = open.chain(recent).collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        let mut seen = HashSet::new();
        let mut workspaces = Vec::new();
        for (_, path, project, provider) in candidates {
            let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
                continue;
            };
            if !seen.insert((path, provider)) {
                continue;
            }
            let folder = path.trim_end_matches('/').rsplit('/').next();
            let project = project.or(folder).unwrap_or_default().to_owned();
            workspaces.push(RecentWorkspace {
                path: path.to_owned(),
                project,
                provider: provider.to_owned(),
            });
        }
        self.recent_cwds = workspaces;
    }
}

#[derive(Default)]
struct Inner {
    ui: MobileUiState,
    ordered: HashMap<String, OrderedThreadState>,
    // Preserve the transcript for offline display until its replacement arrives.
    awaiting_snapshot: HashSet<String>,
    // Threads first seen on the socket since the last index. A bootstrap response
    // computed before they existed must not be read as their removal.
    discovered: HashSet<String>,
}

impl Inner {
    fn cursor(&self, id: &str) -> SubscribeTarget {
        let cached = self
            .ordered
            .get(id)
            .filter(|_| !self.awaiting_snapshot.contains(id));
        SubscribeTarget {
            thread_id: id.into(),
            epoch: cached.map(|s| s.epoch().into()),
            after_seq: cached.map_or(0, OrderedThreadState::last_seq),
        }
    }

    fn resync(&mut self, id: String) -> Vec<SubscribeTarget> {
        if self.awaiting_snapshot.insert(id.clone()) {
            self.ui.version += 1;
            vec![self.cursor(&id)]
        } else {
            Vec::new()
        }
    }

    fn update_summary(&mut self, summary: HarnessThreadSummary) {
        if let Some(old) = self
            .ui
            .threads
            .iter_mut()
            .find(|t| t.thread_id == summary.thread_id)
        {
            // Hello may describe a newer head than the replay currently being folded.
            if old.epoch == summary.epoch && old.last_seq > summary.last_seq {
                return;
            }
            *old = summary;
        } else {
            self.discovered.insert(summary.thread_id.clone());
            self.ui.threads.push(summary);
        }
    }

    fn forget(&mut self, id: &str) {
        self.ui.threads.retain(|t| t.thread_id != id);
        self.ordered.remove(id);
        self.awaiting_snapshot.remove(id);
        self.discovered.remove(id);
        if self.ui.selected_thread_id.as_deref() == Some(id) {
            self.ui.selected_thread_id = None;
        }
    }
}

#[derive(Default)]
pub struct MobileStateStore(Mutex<Inner>);

impl MobileStateStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn version(&self) -> u64 {
        self.lock().ui.version
    }

    pub(crate) fn begin_connection(&self, endpoint: String) {
        let mut inner = self.lock();
        if inner
            .ui
            .endpoint
            .as_ref()
            .is_some_and(|old| old != &endpoint)
        {
            let version = inner.ui.version;
            *inner = Inner::default();
            inner.ui.version = version;
        }
        inner.ui.endpoint = Some(endpoint);
        // A new connection may use a different paired device on the same endpoint.
        inner.ui.allow_write = None;
        inner.ui.allow_approvals = None;
        inner.ui.connection = ConnectionStatus::Connecting;
        inner.ui.last_error = None;
        inner.ui.version += 1;
    }

    pub fn set_connection(&self, status: ConnectionStatus) {
        let mut inner = self.lock();
        if status == ConnectionStatus::AuthRevoked && inner.ui.connection != status {
            let endpoint = inner.ui.endpoint.take();
            let version = inner.ui.version + 1;
            *inner = Inner::default();
            inner.ui = MobileUiState {
                endpoint,
                version,
                connection: status,
                last_error: Some("Device authorization revoked".into()),
                ..Default::default()
            };
            return;
        }
        let ui = &mut inner.ui;
        let clear_permissions = status != ConnectionStatus::Connected
            && (ui.allow_write.is_some() || ui.allow_approvals.is_some());
        let status_changed = ui.connection != status;
        if clear_permissions {
            ui.allow_write = None;
            ui.allow_approvals = None;
        }
        if status_changed {
            match &status {
                ConnectionStatus::Error { message } => ui.last_error = Some(message.clone()),
                ConnectionStatus::UpdateRequired => ui.last_error = Some(UPDATE_REQUIRED.into()),
                // The status itself drives the re-pairing prompt, so no banner competes with it.
                ConnectionStatus::Connected | ConnectionStatus::RepairRequired { .. } => {
                    ui.last_error = None
                }
                _ => {}
            }
            ui.connection = status;
        }
        if status_changed || clear_permissions {
            ui.version += 1;
        }
    }

    pub fn apply_server_msg(&self, msg: WsServerMsg) -> Vec<SubscribeTarget> {
        let mut inner = self.lock();
        match msg {
            WsServerMsg::Hello {
                epoch,
                capabilities,
                cook_order,
                threads,
                ..
            } => {
                if inner.ui.epoch.as_ref().is_some_and(|old| *old != epoch) {
                    inner.ordered.clear();
                    inner.awaiting_snapshot.clear();
                } else {
                    let heads: HashMap<_, _> = threads.iter().map(|t| (&t.thread_id, t)).collect();
                    inner.awaiting_snapshot.retain(|id| heads.contains_key(id));
                    inner.ordered.retain(|id, state| {
                        heads.get(id).is_some_and(|t| t.epoch == state.epoch())
                    });
                }
                inner.discovered.clear();
                inner.ui.epoch = Some(epoch);
                inner.ui.capabilities = capabilities;
                inner.ui.cook_order = cook_order;
                inner.ui.selected_thread_id = inner
                    .ui
                    .selected_thread_id
                    .take()
                    .filter(|id| threads.iter().any(|thread| &thread.thread_id == id));
                inner.ui.threads = threads;
                inner.ui.connection = ConnectionStatus::Connected;
                inner.ui.last_error = None;
            }
            WsServerMsg::Snapshot { snapshot } => {
                let id = snapshot.thread.thread_id.clone();
                let resync = inner.awaiting_snapshot.remove(&id);
                if !resync
                    && let Some(state) = inner.ordered.get_mut(&id)
                    && state.epoch() == snapshot.epoch
                {
                    if state.last_seq() > snapshot.seq || state.snapshot == snapshot {
                        return Vec::new();
                    }
                    if state.last_seq() == snapshot.seq {
                        // An authoritative correction at the same cursor keeps later buffered events.
                        let summary = snapshot.thread.clone();
                        state.snapshot = snapshot;
                        inner.update_summary(summary);
                        inner.ui.version += 1;
                        return Vec::new();
                    }
                }
                inner.update_summary(snapshot.thread.clone());
                inner
                    .ordered
                    .insert(id, OrderedThreadState::from_snapshot(snapshot));
            }
            WsServerMsg::Event { event } => {
                let id = event.thread_id.clone();
                if inner.awaiting_snapshot.contains(&id) {
                    return Vec::new();
                }
                let Some(state) = inner.ordered.get_mut(&id) else {
                    return inner.resync(id);
                };
                match state.apply_event(event) {
                    ApplyOutcome::Applied(_) => {
                        let summary = state.snapshot.thread.clone();
                        inner.update_summary(summary);
                    }
                    ApplyOutcome::NeedsResync => return inner.resync(id),
                    ApplyOutcome::BufferedOutOfOrder => {}
                    ApplyOutcome::DuplicateIgnored => return Vec::new(),
                }
            }
            WsServerMsg::HistoryExpired {
                thread_id,
                epoch,
                earliest_seq,
            } => {
                // A cold subscribe already has a snapshot on its way. A late reply
                // to its preceding cursor can also arrive after that snapshot.
                if inner
                    .ordered
                    .get(&thread_id)
                    .is_some_and(|state| state.epoch() != epoch || state.last_seq() < earliest_seq)
                {
                    return inner.resync(thread_id);
                }
                inner.awaiting_snapshot.insert(thread_id);
            }
            WsServerMsg::CommandAck {
                command_id,
                ok,
                error,
                thread_id,
                turn_id,
            } => {
                // A command that went through supersedes whatever failed before it.
                inner.ui.last_error = if ok { None } else { error.clone() };
                inner.ui.last_command_ack = Some(CommandAckState {
                    command_id,
                    ok,
                    error,
                    thread_id,
                    turn_id,
                });
            }
            WsServerMsg::CookOrderUpdated { cook_order } => inner.ui.cook_order = cook_order,
            WsServerMsg::MobileAlert { alert } => {
                if !inner.ui.merge_alert(alert) {
                    return Vec::new();
                }
            }
            // The app words each error from its code, in the phone's language. The
            // gateway's own message is English and written for logs.
            WsServerMsg::Error { code, message, .. } => {
                // The client normalizes the missing thread ID to `message`.
                if code == "thread_not_found" {
                    inner.forget(&message);
                }
                inner.ui.last_error = Some(if code.is_empty() { message } else { code });
            }
            WsServerMsg::Pong { .. } => return Vec::new(),
        }
        inner.ui.version += 1;
        Vec::new()
    }

    /// Folds a polled device and thread index into the live state. The index is authoritative
    /// for which threads exist; a thread the socket is streaming keeps its newer head.
    /// Returns whether the poll changed anything.
    pub fn apply_bootstrap(&self, bootstrap: RemoteBootstrap) -> bool {
        let mut inner = self.lock();
        let discovered = std::mem::take(&mut inner.discovered);
        let mut threads = Vec::with_capacity(bootstrap.threads.len());
        for polled in bootstrap.threads {
            let live = inner.ui.threads.iter().find(|t| {
                t.thread_id == polled.thread_id
                    && t.epoch == polled.epoch
                    && t.last_seq > polled.last_seq
            });
            threads.push(live.cloned().unwrap_or(polled));
        }
        let mut gone = Vec::new();
        for local in &inner.ui.threads {
            if threads.iter().any(|t| t.thread_id == local.thread_id) {
                continue;
            }
            if discovered.contains(&local.thread_id) {
                threads.push(local.clone());
            } else {
                gone.push(local.thread_id.clone());
            }
        }
        for id in &gone {
            inner.forget(id);
        }
        let (allow_write, allow_approvals) = bootstrap
            .device
            .map(|device| (device.allow_write, device.allow_approvals))
            .unzip();
        let ui = &mut inner.ui;
        let head = bootstrap.alert_head.as_ref();
        let mut alerts_changed = head.is_some_and(|h| ui.advance_alert_head(&h.stream_id, h.seq));
        let stream_id = head
            .map(|h| &h.stream_id)
            .or_else(|| bootstrap.recent_alerts.last().map(|alert| &alert.stream_id))
            .cloned();
        for alert in bootstrap.recent_alerts {
            if Some(&alert.stream_id) == stream_id.as_ref() {
                alerts_changed |= ui.merge_alert(alert);
            }
        }
        if alerts_changed
            || !gone.is_empty()
            || ui.threads != threads
            || ui.capabilities != bootstrap.capabilities
            || ui.cook_order != bootstrap.cook_order
            || ui.recent_sessions != bootstrap.recent_sessions
            || ui.recent_cwds != bootstrap.recent_cwds
            || ui.allow_write != allow_write
            || ui.allow_approvals != allow_approvals
        {
            ui.threads = threads;
            ui.capabilities = bootstrap.capabilities;
            ui.cook_order = bootstrap.cook_order;
            ui.recent_sessions = bootstrap.recent_sessions;
            ui.recent_cwds = bootstrap.recent_cwds;
            ui.allow_write = allow_write;
            ui.allow_approvals = allow_approvals;
            ui.version += 1;
            return true;
        }
        false
    }

    /// Whether any chat has a turn in flight, is waiting on an approval, or is actively running on Mac.
    pub(crate) fn busy(&self) -> bool {
        let inner = self.lock();
        inner
            .ui
            .threads
            .iter()
            .any(|t| !matches!(t.status, ThreadRunStatus::Idle | ThreadRunStatus::Error))
            || inner
                .ui
                .recent_sessions
                .iter()
                .any(|s| s.status.eq_ignore_ascii_case("active"))
    }

    /// Requests a fresh snapshot after an event for `thread_id` could not be read,
    /// since every later event would otherwise wait behind the missing sequence number.
    pub fn resync_thread(&self, thread_id: &str) -> Vec<SubscribeTarget> {
        let mut inner = self.lock();
        let targets = inner.resync(thread_id.into());
        if inner.ui.selected_thread_id.as_deref() == Some(thread_id) {
            targets
        } else {
            Vec::new()
        }
    }

    pub fn report_error(&self, message: &str) {
        let mut inner = self.lock();
        if inner.ui.last_error.as_deref() != Some(message) {
            inner.ui.last_error = Some(message.into());
            inner.ui.version += 1;
        }
    }

    /// Clears the error banner, including a rejected command that would refill it.
    pub fn dismiss_error(&self) {
        let mut inner = self.lock();
        let error = inner.ui.last_error.take().is_some();
        let rejected = inner.ui.last_command_ack.take_if(|ack| !ack.ok).is_some();
        if error || rejected {
            inner.ui.version += 1;
        }
    }

    pub fn select_thread(&self, thread_id: Option<String>) -> Option<SubscribeTarget> {
        let mut inner = self.lock();
        if inner.ui.selected_thread_id != thread_id {
            inner.ui.selected_thread_id = thread_id;
            inner.ui.version += 1;
        }
        inner
            .ui
            .selected_thread_id
            .as_ref()
            .map(|id| inner.cursor(id))
    }

    pub fn subscriptions_for_reconnect(&self) -> Vec<SubscribeTarget> {
        let inner = self.lock();
        inner
            .ui
            .selected_thread_id
            .iter()
            .map(|id| inner.cursor(id))
            .collect()
    }

    pub fn drain_snapshot_json(&self) -> String {
        let mut snapshot = {
            let inner = self.lock();
            let mut ui = inner.ui.clone();
            ui.active_snapshot = ui
                .selected_thread_id
                .as_ref()
                .and_then(|id| inner.ordered.get(id))
                .map(|s| s.snapshot.clone());
            ui
        };
        snapshot.sort_threads();
        if snapshot.recent_cwds.is_empty() {
            snapshot.derive_recent_cwds();
        }
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello, snapshot, summary};
    use serde_json::{Value, json};

    fn view(store: &MobileStateStore) -> Value {
        serde_json::from_str(&store.drain_snapshot_json()).unwrap()
    }

    fn ids(ui: &Value) -> Vec<&str> {
        let threads = ui["threads"].as_array().unwrap();
        let mut ids: Vec<_> = threads
            .iter()
            .map(|t| t["thread_id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        ids
    }

    fn bootstrap(threads: &[&str]) -> RemoteBootstrap {
        let threads: Vec<_> = threads.iter().map(|id| snapshot(id).thread).collect();
        serde_json::from_value(json!({
            "capabilities": [], "cook_order": [], "threads": threads,
        }))
        .unwrap()
    }

    fn ack(ok: bool) -> WsServerMsg {
        WsServerMsg::CommandAck {
            command_id: "cmd".into(),
            ok,
            error: (!ok).then(|| "Denied".into()),
            thread_id: None,
            turn_id: None,
        }
    }

    fn alert(stream: &str, seq: u64) -> MobileAlert {
        serde_json::from_value(json!({
            "stream_id": stream, "seq": seq, "id": format!("{stream}-{seq}"),
            "created_at_ms": 0, "category": "quota_reset", "title": "Quota reset",
            "body": "", "target": {"kind": "quotas"}
        }))
        .unwrap()
    }

    fn push_alert(store: &MobileStateStore, stream: &str, seq: u64) {
        store.apply_server_msg(WsServerMsg::MobileAlert {
            alert: alert(stream, seq),
        });
    }

    #[test]
    fn live_alerts_keep_the_latest_64_in_order_and_rotate_with_the_stream() {
        let store = MobileStateStore::default();
        for seq in (3..=66).rev() {
            push_alert(&store, "a", seq);
        }
        let version = store.version();
        push_alert(&store, "a", 2); // Already below the retained window.
        let mut duplicate = alert("a", 40);
        duplicate.body = "duplicate".into();
        store.apply_server_msg(WsServerMsg::MobileAlert { alert: duplicate });
        assert_eq!(store.version(), version);
        push_alert(&store, "a", 67);
        assert_eq!(store.version(), version + 1);
        let ui = view(&store);
        assert_eq!(ui["alert_head"], json!({"stream_id": "a", "seq": 67}));
        assert_eq!(
            ui["recent_alerts"],
            json!((4..=67).map(|s| alert("a", s)).collect::<Vec<_>>())
        );

        push_alert(&store, "b", 4);
        let ui = view(&store);
        assert_eq!(ui["alert_head"], json!({"stream_id": "b", "seq": 4}));
        assert_eq!(ui["recent_alerts"], json!([alert("b", 4)]));
    }

    #[test]
    fn bootstrap_backfills_alerts_and_wakes_once_for_each_visible_change() {
        let store = MobileStateStore::default();
        push_alert(&store, "a", 68);
        let mut recent = (1..=65)
            .rev()
            .map(|s| json!(alert("a", s)))
            .collect::<Vec<_>>();
        recent.extend([json!(alert("a", 65)), json!({"category": "future_kind"})]);
        let poll: RemoteBootstrap = serde_json::from_value(json!({
            "alert_head": {"stream_id": "a", "seq": 65}, "recent_alerts": recent
        }))
        .unwrap();
        let version = store.version();
        assert!(store.apply_bootstrap(poll.clone()));
        assert_eq!(store.version(), version + 1);
        assert!(!store.apply_bootstrap(poll));
        assert!(!store.apply_bootstrap(bootstrap(&[]))); // Older gateway omits both fields.
        let ui = view(&store);
        assert_eq!(ui["alert_head"], json!({"stream_id": "a", "seq": 68}));
        let retained = (3..=65)
            .chain([68])
            .map(|s| alert("a", s))
            .collect::<Vec<_>>();
        assert_eq!(ui["recent_alerts"], json!(retained));

        let mut poll = bootstrap(&[]);
        poll.alert_head = Some(AlertCursor {
            stream_id: "a".into(),
            seq: 70,
        });
        assert!(store.apply_bootstrap(poll.clone()));
        assert_eq!(store.version(), version + 2);
        assert_eq!(view(&store)["alert_head"]["seq"], 70);

        poll.alert_head = Some(AlertCursor {
            stream_id: "b".into(),
            seq: 2,
        });
        poll.recent_alerts = vec![alert("b", 1), alert("a", 68)];
        assert!(store.apply_bootstrap(poll.clone()));
        assert!(!store.apply_bootstrap(poll));
        assert_eq!(store.version(), version + 3);
        let ui = view(&store);
        assert_eq!(ui["alert_head"], json!({"stream_id": "b", "seq": 2}));
        assert_eq!(ui["recent_alerts"], json!([alert("b", 1)]));
    }

    #[test]
    fn bootstrap_updates_device_permissions_in_the_live_ui() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![]));
        let assert_permissions = |expected: Option<(bool, bool)>| {
            let ui = view(&store);
            let (write, approvals) = expected.map(|(w, a)| (json!(w), json!(a))).unzip();
            assert_eq!(ui.get("allow_write"), write.as_ref());
            assert_eq!(ui.get("allow_approvals"), approvals.as_ref());
        };
        assert_permissions(None);

        // Only the permission fields change between polls, so each toggle must bump
        // the UI version on its own. An empty device object defaults both to false.
        for (device, write, approvals) in [
            (json!({}), false, false),
            (json!({"allow_write": true}), true, false),
            (
                json!({"allow_write": true, "allow_approvals": true}),
                true,
                true,
            ),
            (json!({"allow_approvals": true}), false, true),
            (
                json!({"allow_write": false, "allow_approvals": false}),
                false,
                false,
            ),
        ] {
            let poll: RemoteBootstrap = serde_json::from_value(json!({
                "device": device, "capabilities": [], "cook_order": [], "threads": [],
            }))
            .unwrap();
            let version = store.version();
            store.apply_bootstrap(poll.clone());
            assert_permissions(Some((write, approvals)));
            assert_eq!(store.version(), version + 1);
            store.apply_bootstrap(poll);
            assert_eq!(store.version(), version + 1);
        }

        let last_poll = store.version();
        store.apply_bootstrap(bootstrap(&[]));
        assert_permissions(None);
        assert_eq!(store.version(), last_poll + 1);

        let mut poll = bootstrap(&[]);
        poll.device = Some(RemoteBootstrapDevice {
            allow_write: true,
            allow_approvals: true,
        });
        store.apply_bootstrap(poll.clone());
        store.set_connection(ConnectionStatus::Disconnected);
        assert_permissions(None);

        store.begin_connection("http://localhost".into());
        store.apply_server_msg(hello(vec![]));
        store.apply_bootstrap(poll);
        store.begin_connection("http://localhost".into());
        assert_permissions(None);
    }

    #[test]
    fn bootstrap_merges_the_index_and_recent_sessions_around_the_live_thread() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![
            snapshot("live").thread,
            snapshot("unshared").thread,
        ]));
        let mut streamed = snapshot("live");
        streamed.seq = 4;
        streamed.thread.last_seq = 4;
        streamed.thread.title = "Streamed ahead".into();
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: streamed });
        store.select_thread(Some("live".into()));

        let mut waiting = summary("waiting", "needs_approval", "2026-12-05T02:00:00Z");
        waiting.remote_shared = true;
        let polled: RemoteBootstrap = serde_json::from_value(json!({
            "capabilities": [],
            "cook_order": [{"rank": 1, "account_id": "acct", "provider": "claude",
                "label": "Claude", "tier_label": "Max", "urgency": "high", "headline": "Cook"}],
            // The poll saw `live` before the socket streamed it forward.
            "threads": [snapshot("live").thread, waiting],
            "recent_sessions": [
                {"id": "r1", "provider": "claude", "title": "Earlier", "cwd": "/work",
                    "model": "opus", "updated_at": "2026-12-04T00:00:00Z", "resume_id": "resume-1"},
                {"id": "r2", "provider": "codex", "title": "Bare", "resume_id": "resume-2"},
            ],
        }))
        .unwrap();
        store.apply_bootstrap(polled.clone());
        let ui = view(&store);
        assert_eq!(ids(&ui), ["live", "waiting"]);
        assert_eq!(ui["pending_approvals_total"], 2);
        assert_eq!(ui["cook_order"][0]["account_id"], "acct");
        assert_eq!(
            serde_json::from_value::<Vec<RemoteRecentSession>>(ui["recent_sessions"].clone())
                .unwrap(),
            polled.recent_sessions
        );
        assert!(ui["recent_sessions"][1]["cwd"].is_null());
        assert_eq!(ui["selected_thread_id"], "live");
        assert_eq!(ui["active_snapshot"]["seq"], 4);
        let live = &ui["threads"].as_array().unwrap()[1];
        assert_eq!(live["title"], "Streamed ahead");
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 4);

        // An unchanged poll is not a state change, and neither wakes nor redraws the UI.
        let version = store.version();
        store.apply_bootstrap(polled);
        assert_eq!(store.version(), version);

        // A gateway without the recent-sessions list still syncs the rest.
        store.apply_bootstrap(bootstrap(&["live"]));
        let ui = view(&store);
        assert_eq!(ids(&ui), ["live"]);
        assert!(ui["recent_sessions"].as_array().unwrap().is_empty());
        assert_eq!(ui["active_snapshot"]["seq"], 4);

        // Unsharing the open thread on the Mac closes it here.
        store.apply_bootstrap(bootstrap(&[]));
        let ui = view(&store);
        assert!(ui["selected_thread_id"].is_null() && ui["active_snapshot"].is_null());
        assert!(store.subscriptions_for_reconnect().is_empty());
    }

    #[test]
    fn a_poll_older_than_a_new_thread_does_not_remove_it() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![snapshot("old").thread]));
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: snapshot("created"),
        });
        store.select_thread(Some("created".into()));
        // This response was computed before the thread existed.
        store.apply_bootstrap(bootstrap(&["old"]));
        let ui = view(&store);
        assert_eq!(ids(&ui), ["created", "old"]);
        assert_eq!(ui["selected_thread_id"], "created");
        // The next response was requested after it, so its absence is real.
        store.apply_bootstrap(bootstrap(&["old"]));
        let ui = view(&store);
        assert_eq!(ids(&ui), ["old"]);
        assert!(ui["selected_thread_id"].is_null());
    }

    #[test]
    fn errors_clear_on_dismissal_and_on_the_next_accepted_command() {
        let store = MobileStateStore::default();
        store.apply_server_msg(ack(false));
        assert_eq!(view(&store)["last_error"], "Denied");
        store.apply_server_msg(ack(true));
        let ui = view(&store);
        assert!(ui["last_error"].is_null());
        assert_eq!(ui["last_command_ack"]["ok"], true);

        store.apply_server_msg(ack(false));
        let version = store.version();
        store.dismiss_error();
        let ui = view(&store);
        // The rejected ack would otherwise keep the banner on screen.
        assert!(ui["last_error"].is_null() && ui["last_command_ack"].is_null());
        assert!(store.version() > version);

        let version = store.version();
        store.dismiss_error();
        assert_eq!(store.version(), version);
        store.apply_server_msg(ack(true));
        store.dismiss_error();
        assert_eq!(view(&store)["last_command_ack"]["ok"], true);

        store.set_connection(ConnectionStatus::UpdateRequired);
        let ui = view(&store);
        assert_eq!(ui["connection"], json!({"status": "update_required"}));
        assert!(ui["last_error"].is_string());
    }

    #[test]
    fn thread_not_found_prunes_the_stale_thread_and_its_selection() {
        let not_found = |id: &str| -> WsServerMsg {
            serde_json::from_value(json!({
                "op": "error", "code": "thread_not_found", "message": id,
            }))
            .unwrap()
        };
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![
            snapshot("stale").thread,
            snapshot("kept").thread,
            snapshot("other").thread,
        ]));
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: snapshot("stale"),
        });
        store.select_thread(Some("stale".into()));
        store.apply_server_msg(not_found("stale"));
        let ui = view(&store);
        assert_eq!(ids(&ui), ["kept", "other"]);
        assert!(ui["selected_thread_id"].is_null() && ui["active_snapshot"].is_null());
        // The banner gets the code to word, never the raw thread id.
        assert_eq!(ui["last_error"], "thread_not_found");
        // The cached transcript is gone too, so a later thread of that id starts cold.
        assert_eq!(
            store.select_thread(Some("stale".into())).unwrap().epoch,
            None
        );

        store.select_thread(Some("kept".into()));
        store.apply_server_msg(not_found("other"));
        let ui = view(&store);
        assert_eq!(ids(&ui), ["kept"]);
        assert_eq!(ui["selected_thread_id"], "kept");

        // Other gateway errors leave the threads alone.
        store.apply_server_msg(
            serde_json::from_value(json!({
                "op": "error", "code": "invalid_message", "message": "kept",
            }))
            .unwrap(),
        );
        let ui = view(&store);
        assert_eq!(ids(&ui), ["kept"]);
        assert_eq!(ui["last_error"], "invalid_message");
    }

    #[test]
    fn a_gateway_error_reaches_the_ui_as_its_code() {
        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![snapshot("t").thread]));
        for (code, thread_id) in [
            ("approval_scope_required", Some("t")),
            ("cwd_not_found", None),
            ("some_code_from_a_newer_mac", None),
        ] {
            let version = store.version();
            store.apply_server_msg(WsServerMsg::Error {
                thread_id: thread_id.map(Into::into),
                code: code.into(),
                message: "English text meant for the gateway log".into(),
            });
            assert_eq!(view(&store)["last_error"], code);
            assert!(store.version() > version);
        }
        assert_eq!(ids(&view(&store)), ["t"]);
    }

    #[test]
    fn bootstrap_skips_unreadable_entries_and_keeps_their_neighbors() {
        let known = snapshot("known").thread;
        let mut future = json!(snapshot("future").thread);
        future["status"] = json!("future_status");
        let capability = json!({
            "provider": "codex", "available": true, "surface": "codex_app_server",
            "supports_streaming": true, "supports_steer": true, "supports_interrupt": true,
            "supports_approvals": true, "supports_live_settings": true, "observed_at": "",
        });
        let mut future_capability = capability.clone();
        future_capability["surface"] = json!("future_surface");
        let poll: RemoteBootstrap = serde_json::from_value(json!({
            "threads": [future, known],
            "capabilities": [future_capability, capability],
            "cook_order": [null, {"rank": 1, "account_id": "acct", "provider": "claude",
                "label": "Claude", "tier_label": "Max", "urgency": "high", "headline": "Cook"}],
        }))
        .unwrap();

        assert_eq!(poll.threads, [known]);
        assert_eq!(poll.capabilities.len(), 1);
        assert_eq!(
            poll.capabilities[0].surface,
            chat_protocol::HarnessSurface::CodexAppServer
        );
        assert_eq!(poll.cook_order.len(), 1);
        assert_eq!(poll.cook_order[0].account_id, "acct");
    }

    #[test]
    fn a_partial_bootstrap_decodes_and_still_offers_workspaces() {
        // Nothing but the device: every list defaults instead of failing the poll.
        let bare: RemoteBootstrap =
            serde_json::from_value(json!({"device": {"allow_write": true}})).unwrap();
        assert!(bare.capabilities.is_empty() && bare.cook_order.is_empty());
        assert!(bare.threads.is_empty() && bare.recent_sessions.is_empty());
        assert!(bare.recent_cwds.is_empty());
        let empty: RemoteBootstrap = serde_json::from_value(json!({})).unwrap();
        assert!(empty.device.is_none());

        let store = MobileStateStore::default();
        store.apply_server_msg(hello(vec![]));
        assert!(store.apply_bootstrap(bare));
        let ui = view(&store);
        assert_eq!(ui["allow_write"], true);
        assert_eq!(ui["recent_cwds"], json!([]));

        // An older gateway sends no workspace list, so one is derived from the chats it
        // does list: newest first, one entry per folder and provider.
        let mut open = summary("open", "idle", "2026-12-05T03:00:00Z");
        open.cwd = Some("/Users/me/nocap/".into());
        let polled: RemoteBootstrap = serde_json::from_value(json!({
            "threads": [open],
            "recent_sessions": [
                {"id": "r1", "provider": "claude", "title": "One", "cwd": "/Users/me/site",
                    "project": "Storefront", "resume_id": "a", "cli_resumable": false,
                    "message_count": 12, "preview": "Last reply"},
                {"id": "r2", "provider": "claude", "title": "Two", "cwd": "/Users/me/site",
                    "resume_id": "b"},
                {"id": "r3", "provider": "codex", "title": "Three", "cwd": "/Users/me/site",
                    "resume_id": "c"},
                {"id": "r4", "provider": "codex", "title": "No folder", "resume_id": "d"},
                // Neither of these is readable, and neither may cost the rest of the poll.
                {"id": "r5", "provider": "codex"},
                "garbage",
            ],
        }))
        .unwrap();
        assert_eq!(polled.recent_sessions.len(), 4);
        let first = &polled.recent_sessions[0];
        assert_eq!(first.project.as_deref(), Some("Storefront"));
        assert_eq!((first.cli_resumable, first.message_count), (false, 12));
        assert_eq!(first.preview.as_deref(), Some("Last reply"));
        // Fields an older gateway leaves out read as a resumable session.
        let second = &polled.recent_sessions[1];
        assert!(second.cli_resumable && second.message_count == 0 && second.preview.is_none());
        store.apply_bootstrap(polled);
        let ui = view(&store);
        assert_eq!(ui["recent_sessions"][0]["cli_resumable"], false);
        assert_eq!(ui["recent_sessions"][0]["preview"], "Last reply");
        assert_eq!(
            ui["recent_cwds"],
            json!([
                {"path": "/Users/me/nocap/", "project": "nocap", "provider": "codex"},
                {"path": "/Users/me/site", "project": "Storefront", "provider": "claude"},
                {"path": "/Users/me/site", "project": "site", "provider": "codex"},
            ])
        );

        // A gateway that sends the list is taken at its word, bar unreadable entries.
        let listed: RemoteBootstrap = serde_json::from_value(json!({
            "recent_cwds": [
                {"path": "/work/api", "project": "API", "provider": "antigravity"},
                {"path": "/work/bare"},
                {"project": "No path"},
            ],
        }))
        .unwrap();
        assert!(store.apply_bootstrap(listed.clone()));
        assert!(!store.apply_bootstrap(listed));
        assert_eq!(
            view(&store)["recent_cwds"],
            json!([
                {"path": "/work/api", "project": "API", "provider": "antigravity"},
                {"path": "/work/bare", "project": "", "provider": ""},
            ])
        );
        let nulled: RemoteBootstrap =
            serde_json::from_value(json!({"recent_sessions": null, "recent_cwds": null})).unwrap();
        assert!(nulled.recent_sessions.is_empty() && nulled.recent_cwds.is_empty());
    }

    #[test]
    fn revocation_discards_all_conversations_and_replay_cursors() {
        let store = MobileStateStore::default();
        store.apply_bootstrap(serde_json::from_value(json!({
            "threads": [snapshot("one").thread, snapshot("two").thread],
            "recent_sessions": [{"id":"archive","provider":"codex","title":"Old","resume_id":"r"}],
            "recent_cwds": [{"path":"/private-project"}]
        })).unwrap());
        for id in ["one", "two"] {
            store.apply_server_msg(WsServerMsg::Snapshot {
                snapshot: snapshot(id),
            });
        }
        store.select_thread(Some("two".into()));
        assert!(view(&store)["active_snapshot"].is_object());
        store.set_connection(ConnectionStatus::AuthRevoked);
        let ui = view(&store);
        assert_eq!(ui["connection"]["status"], "auth_revoked");
        for list in ["threads", "recent_sessions", "recent_cwds"] {
            assert_eq!(ui[list], json!([]));
        }
        assert!(ui["selected_thread_id"].is_null() && ui["active_snapshot"].is_null());
        assert!(store.subscriptions_for_reconnect().is_empty());
        let inner = store.lock();
        assert!(
            inner.ordered.is_empty()
                && inner.discovered.is_empty()
                && inner.awaiting_snapshot.is_empty()
        );
    }

    #[test]
    fn fallback_folders_compare_live_and_archived_timestamps_before_deduplication() {
        let store = MobileStateStore::default();
        let mut old = summary("urgent", "needs_approval", "2026-12-01T00:00:00Z");
        old.cwd = Some("/shared".into());
        let mut idle = summary("idle", "idle", "2026-12-04T01:00:00Z");
        idle.cwd = Some("/idle".into());
        store.apply_bootstrap(serde_json::from_value(json!({
            "threads": [old, idle],
            "recent_sessions": [
                {"id":"older","provider":"codex","title":"","resume_id":"a","cwd":"/shared","project":"Older",
                 "updated_at":"2026-12-04T09:30:00+09:00"},
                {"id":"latest","provider":"codex","title":"","resume_id":"b","cwd":"/shared","project":"Latest",
                 "updated_at":"2026-12-04T02:00:00Z"}
            ]
        })).unwrap());
        assert_eq!(
            view(&store)["recent_cwds"],
            json!([
                {"path":"/shared","provider":"codex","project":"Latest"},
                {"path":"/idle","provider":"codex","project":"idle"}
            ])
        );
    }

    #[test]
    fn a_vanished_endpoint_asks_for_pairing_again() {
        let store = MobileStateStore::default();
        store.report_error("command_queue_full");
        store.set_connection(ConnectionStatus::RepairRequired {
            message: "gone".into(),
        });
        let ui = view(&store);
        assert_eq!(
            ui["connection"],
            json!({"status": "repair_required", "message": "gone"})
        );
        // The status carries the prompt, so no stale banner sits on top of it.
        assert!(ui["last_error"].is_null());
    }

    #[test]
    fn cold_history_expiry_waits_for_the_promised_snapshot() {
        let store = MobileStateStore::default();
        store.select_thread(Some("t".into()));
        let expired = WsServerMsg::HistoryExpired {
            thread_id: "t".into(),
            epoch: "a".into(),
            earliest_seq: 10,
        };
        assert!(store.apply_server_msg(expired.clone()).is_empty());
        assert!(store.apply_server_msg(expired.clone()).is_empty());
        let mut fresh = snapshot("t");
        fresh.seq = 20;
        fresh.thread.last_seq = 20;
        store.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: fresh.clone(),
        });
        assert!(store.apply_server_msg(expired).is_empty());
        store.apply_server_msg(WsServerMsg::Snapshot { snapshot: fresh });
        assert_eq!(store.subscriptions_for_reconnect()[0].after_seq, 20);
    }

    #[test]
    fn hello_clears_a_missing_selection_even_in_the_same_epoch() {
        for epoch in ["a", "b"] {
            let store = MobileStateStore::default();
            store.apply_server_msg(hello(vec![snapshot("gone").thread]));
            store.select_thread(Some("gone".into()));
            let mut next = hello(vec![snapshot("other").thread]);
            if let WsServerMsg::Hello { epoch: value, .. } = &mut next {
                *value = epoch.into();
            }
            store.apply_server_msg(next);
            assert!(store.lock().ui.selected_thread_id.is_none());
            assert!(store.subscriptions_for_reconnect().is_empty());
        }
    }
}
