use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard},
};

use chat_protocol::{
    ApplyOutcome, CookOrderProjection, HarnessThreadSummary, OrderedThreadState,
    ProviderCapabilities, SubscribeTarget, ThreadRunStatus, ThreadSnapshot, WsServerMsg,
};
use serde::Serialize;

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
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandAckState {
    pub command_id: String,
    pub ok: bool,
    pub error: Option<String>,
    pub thread_id: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MobileUiState {
    pub version: u64,
    pub connection: ConnectionStatus,
    pub endpoint: Option<String>,
    pub epoch: Option<String>,
    pub capabilities: Vec<ProviderCapabilities>,
    pub cook_order: Vec<CookOrderProjection>,
    pub threads: Vec<HarnessThreadSummary>,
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

impl MobileUiState {
    fn sort_threads(&mut self) {
        fn key(t: &HarnessThreadSummary) -> (u8, Reverse<Timestamp<'_>>, &str) {
            let rank = match t.status {
                ThreadRunStatus::NeedsApproval => 0,
                ThreadRunStatus::Running | ThreadRunStatus::Stopping => 1,
                _ => 2,
            };
            let time = timestamp_key(&t.updated_at)
                .map_or(Timestamp::Raw(&t.updated_at), |(seconds, fraction)| {
                    Timestamp::Utc(seconds, fraction)
                });
            (rank, Reverse(time), &t.thread_id)
        }
        self.threads.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
        self.pending_approvals_total = self.threads.iter().fold(0usize, |total, t| {
            total.saturating_add(t.pending_approval_count)
        });
    }
}

#[derive(Default)]
struct Inner {
    ui: MobileUiState,
    ordered: HashMap<String, OrderedThreadState>,
    // Preserve the transcript for offline display until its replacement arrives.
    awaiting_snapshot: HashSet<String>,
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
            self.ui.threads.push(summary);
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
        inner.ui.connection = ConnectionStatus::Connecting;
        inner.ui.last_error = None;
        inner.ui.version += 1;
    }

    pub fn set_connection(&self, status: ConnectionStatus) {
        let mut inner = self.lock();
        if inner.ui.connection != status {
            match &status {
                ConnectionStatus::Error { message } => inner.ui.last_error = Some(message.clone()),
                ConnectionStatus::AuthRevoked => {
                    inner.ui.last_error = Some("Device authorization revoked".into())
                }
                ConnectionStatus::Connected => inner.ui.last_error = None,
                _ => {}
            }
            inner.ui.connection = status;
            inner.ui.version += 1;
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
                if !ok {
                    inner.ui.last_error.clone_from(&error);
                }
                inner.ui.last_command_ack = Some(CommandAckState {
                    command_id,
                    ok,
                    error,
                    thread_id,
                    turn_id,
                });
            }
            WsServerMsg::CookOrderUpdated { cook_order } => inner.ui.cook_order = cook_order,
            WsServerMsg::Error { message, .. } => inner.ui.last_error = Some(message),
            WsServerMsg::Pong { .. } => return Vec::new(),
        }
        inner.ui.version += 1;
        Vec::new()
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
        serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello, snapshot};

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
