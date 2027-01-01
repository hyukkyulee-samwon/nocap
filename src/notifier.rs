use crate::advisor::format_local_reset_ko_en;
use crate::harness::mobile_alerts::MobileAlertBus;
use crate::models::{
    AccountRecord, AccountSource, AutoRedeemBankedSettings, BankedResetCredit, DashboardResponse,
    NotificationSettings, ProviderKind, PublicAccount, Session5hMode, UpcomingGlobalReset,
    is_aggregate_weekly_window, is_auth_error, is_primary_5h_window,
};
use chat_protocol::{MobileAlertCategory, MobileAlertTarget};
use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration as StdDuration, Instant},
};

pub const NOTIFICATION_HISTORY_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationSessionTarget {
    pub provider: ProviderKind,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deep_link_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_profile_dir: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationCategory {
    Quota,
    Session,
    System,
}

impl NotificationCategory {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "quota" => Some(Self::Quota),
            "session" => Some(Self::Session),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

pub fn classify_notification(
    title: &str,
    action: &str,
    session_target: Option<&NotificationSessionTarget>,
) -> NotificationCategory {
    if session_target.is_some()
        || action == "open_session_chat"
        || action == "open_sessions"
        || action.starts_with("open_thread:")
        || action == "open_bots"
        || action.starts_with("bot_needs_you:")
        || action.starts_with("bot_run_done:")
    {
        return NotificationCategory::Session;
    }
    if matches!(action, "open_update" | "open_account_switching") || action.starts_with("switch_account:") {
        return NotificationCategory::System;
    }
    if title.contains("작업 완료") || title.contains("승인 필요") || title.contains("에이전트 작업") {
        return NotificationCategory::Session;
    }
    if title.contains("서비스 장애")
        || title.contains("서비스 정상 복구")
        || title.contains("계정 자동 전환")
        || title.contains("자동 페일오버")
        || title.contains("Automatic account switching")
        || title.contains("수동 전환 가능")
        || title.contains("Remote Control")
        || title.contains("알림 테스트")
        || title.to_ascii_lowercase().contains("available")
    {
        return NotificationCategory::System;
    }
    NotificationCategory::Quota
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationHistoryItem {
    pub id: String,
    pub title: String,
    pub body: String,
    pub action: String,
    pub category: NotificationCategory,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub read: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_target: Option<NotificationSessionTarget>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct NotificationCategoryCounts {
    pub quota: usize,
    pub session: usize,
    pub system: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotificationHistoryResponse {
    pub items: Vec<NotificationHistoryItem>,
    pub total: usize,
    pub unread_count: usize,
    pub category_counts: NotificationCategoryCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedNotificationHistory {
    #[serde(default)]
    items: Vec<NotificationHistoryItem>,
}

#[derive(Default)]
struct NotificationHistoryInner {
    items: VecDeque<NotificationHistoryItem>,
    write_seq: u64,
}

impl NotificationHistoryInner {
    fn unread_count(&self) -> usize {
        self.items.iter().filter(|item| !item.read).count()
    }

    fn category_counts(&self) -> NotificationCategoryCounts {
        let mut counts = NotificationCategoryCounts::default();
        for item in &self.items {
            match item.category {
                NotificationCategory::Quota => counts.quota += 1,
                NotificationCategory::Session => counts.session += 1,
                NotificationCategory::System => counts.system += 1,
            }
        }
        counts
    }

    /// Allocates the monotonic persistence sequence number INSIDE the `inner` mutex so
    /// snapshot ordering and sequence ordering can never diverge across concurrent mutations.
    fn next_snapshot(&mut self, has_path: bool) -> Option<(u64, Vec<NotificationHistoryItem>)> {
        if !has_path {
            return None;
        }
        self.write_seq = self.write_seq.saturating_add(1);
        Some((self.write_seq, self.items.iter().cloned().collect()))
    }

    fn restore_removed(&mut self, removed: Vec<NotificationHistoryItem>) {
        if removed.is_empty() {
            return;
        }
        let existing: HashSet<String> = self.items.iter().map(|i| i.id.clone()).collect();
        for item in removed {
            if !existing.contains(&item.id) {
                self.items.push_back(item);
            }
        }
        let mut sorted: Vec<_> = self.items.drain(..).collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        sorted.truncate(NOTIFICATION_HISTORY_LIMIT);
        self.items = VecDeque::from(sorted);
    }
}

pub struct NotificationHistoryStore {
    path: Option<PathBuf>,
    inner: Arc<StdMutex<NotificationHistoryInner>>,
    revision: AtomicU64,
    load_failed: Arc<AtomicBool>,
    persist_gate: Arc<StdMutex<u64>>,
    record_queued: Arc<AtomicBool>,
}

impl NotificationHistoryStore {
    #[optimize(size)]
    pub fn load_at(path: PathBuf) -> Self {
        let mut items = VecDeque::new();
        let mut load_failed = false;
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
                    Ok(serde_json::Value::Object(mut obj)) => {
                        if let Some(serde_json::Value::Array(arr)) = obj.remove("items") {
                            let total_raw = arr.len();
                            let mut parsed: Vec<NotificationHistoryItem> = arr
                                .into_iter()
                                .filter_map(|v| serde_json::from_value(v).ok())
                                .collect();
                            if parsed.len() < total_raw {
                                tracing::warn!(
                                    "Skipped {} malformed entries while loading notification_history.json",
                                    total_raw - parsed.len()
                                );
                            }
                            parsed.truncate(NOTIFICATION_HISTORY_LIMIT);
                            items = VecDeque::from(parsed);
                        } else {
                            tracing::error!(
                                "Missing items array in notification_history.json; backing up corrupt file"
                            );
                            let bak = path.with_extension(format!(
                                "json.corrupt.{}.bak",
                                Utc::now().timestamp()
                            ));
                            let _ = std::fs::copy(&path, &bak);
                        }
                    }
                    Ok(_) | Err(_) => {
                        tracing::error!(
                            "Failed to parse notification_history.json; backing up corrupt file"
                        );
                        let bak = path.with_extension(format!(
                            "json.corrupt.{}.bak",
                            Utc::now().timestamp()
                        ));
                        let _ = std::fs::copy(&path, &bak);
                    }
                },
                Err(e) => {
                    tracing::error!(
                        "Failed to read notification_history.json: {e}; refusing unguarded overwrites"
                    );
                    load_failed = true;
                }
            }
        }
        let swept = sweep_stale_history_tmp(&path, HISTORY_TMP_ORPHAN_AGE);
        if swept > 0 {
            tracing::info!("Removed {swept} stale notification_history.json temp file(s)");
        }
        Self {
            path: Some(path),
            inner: Arc::new(StdMutex::new(NotificationHistoryInner { items, write_seq: 0 })),
            revision: AtomicU64::new(0),
            load_failed: Arc::new(AtomicBool::new(load_failed)),
            persist_gate: Arc::new(StdMutex::new(0)),
            record_queued: Arc::new(AtomicBool::new(false)),
        }
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            inner: Arc::new(StdMutex::new(NotificationHistoryInner::default())),
            revision: AtomicU64::new(0),
            load_failed: Arc::new(AtomicBool::new(false)),
            persist_gate: Arc::new(StdMutex::new(0)),
            record_queued: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn generation(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn record(&self, item: NotificationHistoryItem) {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.items.push_front(item);
            guard.items.truncate(NOTIFICATION_HISTORY_LIMIT);
            self.revision.fetch_add(1, Ordering::Release);
            if self.path.is_some() {
                guard.write_seq = guard.write_seq.saturating_add(1);
            }
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        // A queued job snapshots the latest state when it runs, so bursts share one write.
        if self.record_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let queued = Arc::clone(&self.record_queued);
        let gate = Arc::clone(&self.persist_gate);
        let load_failed = Arc::clone(&self.load_failed);
        let write_job = move || {
            queued.swap(false, Ordering::AcqRel);
            let persisted = *gate.lock().unwrap_or_else(|e| e.into_inner());
            let (seq, items) = {
                let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.write_seq <= persisted {
                    return;
                }
                (guard.write_seq, guard.items.iter().cloned().collect())
            };
            if let Err(e) = persist_history_snapshot(&path, seq, &gate, &load_failed, items) {
                tracing::warn!("Failed to persist notification_history.json: {e}");
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(write_job);
        } else {
            write_job();
        }
    }

    async fn flush_snapshot(
        &self,
        seq: u64,
        items: Vec<NotificationHistoryItem>,
    ) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let gate = Arc::clone(&self.persist_gate);
        let load_failed = Arc::clone(&self.load_failed);
        tokio::task::spawn_blocking(move || {
            persist_history_snapshot(&path, seq, &gate, &load_failed, items)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub fn unread_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unread_count()
    }

    pub fn list(
        &self,
        category: Option<NotificationCategory>,
        limit: usize,
    ) -> NotificationHistoryResponse {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cap = limit.clamp(1, NOTIFICATION_HISTORY_LIMIT);
        let items = guard
            .items
            .iter()
            .filter(|item| category.is_none_or(|cat| item.category == cat))
            .take(cap)
            .cloned()
            .collect();
        NotificationHistoryResponse {
            items,
            total: guard.items.len(),
            unread_count: guard.unread_count(),
            category_counts: guard.category_counts(),
        }
    }

    pub async fn mark_read(
        &self,
        id: Option<&str>,
        all: bool,
    ) -> Result<(usize, usize), String> {
        let (flipped_ids, unread, snapshot) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut flipped_ids = Vec::new();
            if all {
                for item in &mut guard.items {
                    if !item.read {
                        item.read = true;
                        flipped_ids.push(item.id.clone());
                    }
                }
            } else if let Some(target_id) = id {
                for item in &mut guard.items {
                    if item.id == target_id && !item.read {
                        item.read = true;
                        flipped_ids.push(item.id.clone());
                    }
                }
            }
            if !flipped_ids.is_empty() {
                self.revision.fetch_add(1, Ordering::Release);
            }
            let unread = guard.unread_count();
            let snapshot = if !flipped_ids.is_empty() {
                guard.next_snapshot(self.path.is_some())
            } else {
                None
            };
            (flipped_ids, unread, snapshot)
        };
        let updated = flipped_ids.len();
        if let Some((seq, items)) = snapshot
            && let Err(e) = self.flush_snapshot(seq, items).await
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let flipped_set: HashSet<&str> = flipped_ids.iter().map(String::as_str).collect();
            for item in &mut guard.items {
                if flipped_set.contains(item.id.as_str()) {
                    item.read = false;
                }
            }
            self.revision.fetch_add(1, Ordering::Release);
            return Err(e);
        }
        Ok((updated, unread))
    }

    pub async fn delete_one(
        &self,
        id: &str,
    ) -> Result<Option<(usize, usize, NotificationCategoryCounts)>, String> {
        let outcome = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            let mut kept = VecDeque::with_capacity(guard.items.len());
            for item in guard.items.drain(..) {
                if item.id == id {
                    removed.push(item);
                } else {
                    kept.push_back(item);
                }
            }
            guard.items = kept;
            if removed.is_empty() {
                None
            } else {
                self.revision.fetch_add(1, Ordering::Release);
                let total = guard.items.len();
                let unread = guard.unread_count();
                let counts = guard.category_counts();
                let snapshot = guard.next_snapshot(self.path.is_some());
                Some((removed, total, unread, counts, snapshot))
            }
        };
        let Some((removed, total, unread, counts, snapshot)) = outcome else {
            return Ok(None);
        };
        if let Some((seq, items)) = snapshot
            && let Err(e) = self.flush_snapshot(seq, items).await
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.restore_removed(removed);
            self.revision.fetch_add(1, Ordering::Release);
            return Err(e);
        }
        Ok(Some((total, unread, counts)))
    }

    pub async fn delete_many(
        &self,
        ids: &[String],
    ) -> Result<(usize, usize, usize, NotificationCategoryCounts), String> {
        let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let (removed, total, unread, counts, snapshot) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            if !id_set.is_empty() {
                let mut kept = VecDeque::with_capacity(guard.items.len());
                for item in guard.items.drain(..) {
                    if id_set.contains(item.id.as_str()) {
                        removed.push(item);
                    } else {
                        kept.push_back(item);
                    }
                }
                guard.items = kept;
            }
            if !removed.is_empty() {
                self.revision.fetch_add(1, Ordering::Release);
            }
            let total = guard.items.len();
            let unread = guard.unread_count();
            let counts = guard.category_counts();
            let snapshot = if !removed.is_empty() {
                guard.next_snapshot(self.path.is_some())
            } else {
                None
            };
            (removed, total, unread, counts, snapshot)
        };
        let deleted = removed.len();
        if let Some((seq, items)) = snapshot
            && let Err(e) = self.flush_snapshot(seq, items).await
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.restore_removed(removed);
            self.revision.fetch_add(1, Ordering::Release);
            return Err(e);
        }
        Ok((deleted, total, unread, counts))
    }

    pub async fn clear(
        &self,
        category: Option<NotificationCategory>,
    ) -> Result<(usize, usize, usize, NotificationCategoryCounts), String> {
        let (removed, total, unread, counts, snapshot) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            match category {
                Some(cat) => {
                    let mut kept = VecDeque::with_capacity(guard.items.len());
                    for item in guard.items.drain(..) {
                        if item.category == cat {
                            removed.push(item);
                        } else {
                            kept.push_back(item);
                        }
                    }
                    guard.items = kept;
                }
                None => {
                    removed.extend(guard.items.drain(..));
                }
            }
            if !removed.is_empty() {
                self.revision.fetch_add(1, Ordering::Release);
            }
            let total = guard.items.len();
            let unread = guard.unread_count();
            let counts = guard.category_counts();
            let snapshot = if !removed.is_empty() {
                guard.next_snapshot(self.path.is_some())
            } else {
                None
            };
            (removed, total, unread, counts, snapshot)
        };
        let deleted = removed.len();
        if let Some((seq, items)) = snapshot
            && let Err(e) = self.flush_snapshot(seq, items).await
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.restore_removed(removed);
            self.revision.fetch_add(1, Ordering::Release);
            return Err(e);
        }
        Ok((deleted, total, unread, counts))
    }
}

/// Far longer than any write takes, so another live process never loses a temp file it is still using.
const HISTORY_TMP_ORPHAN_AGE: StdDuration = StdDuration::from_secs(24 * 3600);

/// Deletes temp files that a crashed process left beside `path`, and returns how many were removed.
/// Only regular files named the way `store::write_json_atomic_0600` names them are considered.
fn sweep_stale_history_tmp(path: &std::path::Path, min_age: StdDuration) -> usize {
    let prefix = path.with_extension("json.");
    let (Some(dir), Some(prefix)) = (
        path.parent(),
        prefix.file_name().and_then(|name| name.to_str()),
    ) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let is_foreign_tmp = name
            .to_str()
            .and_then(|name| {
                name.strip_prefix(prefix)?
                    .strip_suffix(".tmp")?
                    .split_once('.')
            })
            .is_some_and(|(pid, id)| {
                pid.parse::<u32>().is_ok_and(|pid| pid != std::process::id())
                    && id.len() == 32
                    && uuid::Uuid::try_parse(id).is_ok()
            });
        // `DirEntry::metadata` does not follow symlinks, so `is_file` rejects them too.
        if is_foreign_tmp
            && let Ok(meta) = entry.metadata()
            && meta.is_file()
            && let Ok(modified) = meta.modified()
            && now.duration_since(modified).is_ok_and(|age| age >= min_age)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

fn persist_history_snapshot(
    path: &std::path::Path,
    seq: u64,
    gate: &StdMutex<u64>,
    load_failed: &AtomicBool,
    items: Vec<NotificationHistoryItem>,
) -> Result<(), String> {
    let mut latest = gate.lock().unwrap_or_else(|e| e.into_inner());
    if seq <= *latest {
        return Ok(());
    }
    if load_failed.load(Ordering::Acquire) {
        if path.exists() {
            let bak = path.with_extension(format!(
                "json.readerr.{}.bak",
                Utc::now().timestamp()
            ));
            if std::fs::copy(path, &bak).is_err() {
                return Err("notification_history.json 복구 백업 실패로 덮어쓰기를 중단했습니다".into());
            }
        }
        load_failed.store(false, Ordering::Release);
    }
    let payload = PersistedNotificationHistory { items };
    crate::store::write_json_atomic_0600(path, &payload)?;
    *latest = seq;
    Ok(())
}

fn history_sink() -> &'static StdMutex<Option<Arc<NotificationHistoryStore>>> {
    static SINK: OnceLock<StdMutex<Option<Arc<NotificationHistoryStore>>>> = OnceLock::new();
    SINK.get_or_init(|| StdMutex::new(None))
}

/// Registers the persistent in-app notification history store so every emitted notification
/// is automatically logged into nocap's history.
pub fn init_history_store(store: Arc<NotificationHistoryStore>) {
    if let Ok(mut guard) = history_sink().lock() {
        *guard = Some(store);
    }
}

// Labels can be identical or change when a grant is used. Only an opaque id goes to the shell.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct ResetNotice {
    id: String,
    outcome: bool,
}

impl ResetNotice {
    pub(crate) fn new(account: &AccountRecord, credit: &BankedResetCredit, outcome: bool) -> Self {
        use sha2::{Digest, Sha256};
        // Claude's per-row id includes a list index that moves when another grant expires.
        let key = crate::auto_redeem_credit_key(account, credit).unwrap_or_else(||
            format!("{}\0{}\0{}\0{}", account.provider.as_str(), account.id, credit.source, credit.id));
        Self { id: format!("{:x}", Sha256::digest(key)), outcome }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingNotification {
    pub id: String,
    pub created_at_ms: i64,
    pub title: String,
    pub body: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_target: Option<NotificationSessionTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset: Option<ResetNotice>,
    #[serde(skip)]
    priority: bool,
}

#[derive(Default)]
struct PendingQueue {
    items: VecDeque<PendingNotification>,
    recent: HashMap<(String, String, String, Option<ResetNotice>), Instant>,
}

const QUEUE_LIMIT: usize = 20;
const BURST_DEDUP_WINDOW: StdDuration = StdDuration::from_secs(5);
const BATCH_COALESCE_LIMIT: usize = 3;

fn pending_queue() -> &'static StdMutex<PendingQueue> {
    static QUEUE: OnceLock<StdMutex<PendingQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| StdMutex::new(PendingQueue::default()))
}

pub fn enqueue_notification(title: &str, body: &str, action: &str) {
    enqueue_notification_with_target(title, body, action, None, None, true);
}

pub fn enqueue_switch(title: &str, body: &str, action: &str) {
    // The caller deduplicates by account and window. Different accounts may have identical labels.
    enqueue_notification_with_target(title, body, action, None, None, false);
}

pub fn enqueue_session_notification(title: &str, body: &str, target: NotificationSessionTarget) {
    enqueue_notification_with_target(title, body, "open_session_chat", Some(target), None, true);
}

fn enqueue_reset_notification(reset: ResetNotice, title: &str, body: &str) {
    enqueue_notification_with_target(title, body, "open_dashboard", None, Some(reset), true);
}

// Two chats can finish with the same title and description in the same poll.
fn notification_destination(action: &str, session: Option<&NotificationSessionTarget>) -> String {
    match session {
        Some(target) => format!("{action}:{:?}:{}", target.provider, target.session_id),
        None => action.to_owned(),
    }
}

fn enqueue_notification_with_target(
    title: &str,
    body: &str,
    action: &str,
    session_target: Option<NotificationSessionTarget>,
    reset: Option<ResetNotice>,
    dedup: bool,
) {
    let emitted = {
        let mut q = pending_queue().lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if q.recent.len() > 64 {
            q.recent.retain(|_, t| now.duration_since(*t) < BURST_DEDUP_WINDOW);
        }
        let destination = notification_destination(action, session_target.as_ref());
        let key = (destination, title.to_owned(), body.to_owned(), reset.clone());
        if dedup && q.recent.get(&key).is_some_and(|t| now.duration_since(*t) < BURST_DEDUP_WINDOW) {
            None
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            if dedup {
                q.recent.insert(key, now);
            }
            if let Some(outcome) = reset.as_ref().filter(|r| r.outcome) {
                q.items.retain(|item| item.reset.as_ref().is_none_or(|r| r.outcome || r.id != outcome.id));
            }
            if q.items.len() >= QUEUE_LIMIT {
                let evict_idx = q.items.iter().position(|n| !n.priority && n.reset.as_ref().is_none_or(|r| !r.outcome)).unwrap_or(0);
                q.items.remove(evict_idx);
            }
            let created_at = Utc::now();
            q.items.push_back(PendingNotification {
                id: id.clone(),
                created_at_ms: created_at.timestamp_millis(),
                title: title.to_owned(),
                body: body.to_owned(),
                action: action.to_owned(),
                session_target: session_target.clone(),
                priority: !dedup,
                reset,
            });
            Some((id, session_target, created_at))
        }
    };
    if let Some((id, session_target, created_at)) = emitted {
        let sink = history_sink().lock().ok().and_then(|g| g.clone());
        if let Some(history) = sink {
            let category = classify_notification(title, action, session_target.as_ref());
            history.record(NotificationHistoryItem {
                id,
                title: title.to_owned(),
                body: body.to_owned(),
                action: action.to_owned(),
                category,
                created_at,
                read: false,
                session_target,
            });
        }
        crate::telegram::forward_notification(title, body, action);
    }
}

/// Preserve every banked-reset body, including its account and credit. Summarize only ordinary alerts.
fn coalesce_alerts(alerts: Vec<(String, String)>) -> Vec<(String, String)> {
    if alerts.len() <= BATCH_COALESCE_LIMIT {
        return alerts;
    }
    let (mut priority, normal): (Vec<_>, Vec<_>) = alerts.into_iter().partition(|(t, _)| t.contains("리셋권"));
    let keep = (BATCH_COALESCE_LIMIT - 1).saturating_sub(priority.len());
    if normal.len() <= keep + 1 {
        priority.extend(normal);
    } else {
        let mut rest = normal.into_iter();
        priority.extend(rest.by_ref().take(keep));
        let count = rest.len();
        let summary = rest.map(|(t, _)| t).collect::<Vec<_>>().join(" · ");
        priority.push((format!("🔔 nocap 추가 알림 {count}건"), summary));
    }
    priority
}

/// Drops notifications for `action` that no client has fetched yet. The history entry stays.
pub fn retract_pending_notifications(action: &str) {
    pending_queue().lock().unwrap_or_else(|e| e.into_inner()).items.retain(|n| n.action != action);
}

pub fn retract_suggestions(provider: ProviderKind) {
    let prefix = format!("switch_account:{}:", provider.as_str());
    pending_queue().lock().unwrap_or_else(|e| e.into_inner()).items.retain(|n| !n.action.starts_with(&prefix));
}

pub fn drain_pending_notifications() -> Vec<PendingNotification> {
    pending_queue().lock().unwrap_or_else(|e| e.into_inner()).items.drain(..).collect()
}

#[derive(Default)]
struct NotifierState {
    sent: HashMap<String, DateTime<Utc>>,
    known_accounts: HashSet<String>,
    prev_session: HashMap<(String, String), f64>,
    prev_weekly: HashMap<String, (f64, Option<DateTime<Utc>>)>,
    seen_official_resets: Option<HashSet<String>>,
    prev_top_rec: Option<(String, f64)>,
    prev_service_status: HashMap<String, String>,
    prev_banked_counts: HashMap<String, usize>,
    prev_extra_credits: HashMap<String, f64>,
}

// Match the longest known id so that "local-2" never inherits or loses "local" alerts.
fn sent_account<'a>(key: &str, known: &'a HashSet<String>) -> Option<(&'static str, &'a str)> {
    for prefix in [
        "extra-credits-burn-", "priority-top-", "recovery-", "banked-grant-", "banked-24h-",
        "banked-auto-pre-", "banked-auto-missed-", "banked-exp-pre-", "sub-end-", "renewal-",
        "perk-credit-", "countdown-", "evap-5h-", "evap-7d-",
    ] {
        let Some(rest) = key.strip_prefix(prefix) else { continue };
        let id = known.iter().map(String::as_str).filter(|id| {
            rest.strip_prefix(*id).is_some_and(|tail| match prefix {
                "extra-credits-burn-" | "priority-top-" => tail.is_empty(),
                "recovery-" => tail.starts_with("::"),
                _ => tail.starts_with('-'),
            })
        }).max_by_key(|id| id.len())?;
        return Some((prefix, id));
    }
    None
}

impl NotifierState {
    fn prune_deleted_accounts(&mut self, live: &HashSet<&str>) {
        let deleted: Vec<String> = self.known_accounts.iter().filter(|id| !live.contains(id.as_str())).cloned().collect();
        for &id in live {
            if !self.known_accounts.contains(id) { self.known_accounts.insert(id.to_owned()); }
        }
        if deleted.is_empty() { return; }
        self.sent.retain(|k, _| sent_account(k, &self.known_accounts).is_none_or(|(_, id)| live.contains(id)));
        for id in &deleted { self.known_accounts.remove(id); }
        self.prev_session.retain(|(aid, _), _| live.contains(aid.as_str()));
        self.prev_weekly.retain(|k, _| k.split_once("::").is_some_and(|(aid, _)| live.contains(aid)));
        self.prev_banked_counts.retain(|aid, _| live.contains(aid.as_str()));
        self.prev_extra_credits.retain(|aid, _| live.contains(aid.as_str()));
        if self.prev_top_rec.as_ref().is_some_and(|(id, _)| !live.contains(id.as_str())) {
            self.prev_top_rec = None;
        }
    }

    fn should_fire(&mut self, key: &str, now: DateTime<Utc>, cooldown_hours: i64) -> bool {
        if self.sent.len() > 256 {
            self.sent.retain(|_, ts| (now - *ts).num_hours() < 72);
        }
        if let Some(&last) = self.sent.get(key) {
            let elapsed = now - last;
            if elapsed >= Duration::zero() && elapsed < Duration::hours(cooldown_hours) {
                return false;
            }
        }
        self.sent.insert(key.to_owned(), now);
        true
    }

    fn should_fire_bucketed(&mut self, prefix: &str, bucket: i64, suffix: &str, now: DateTime<Utc>, cooldown_hours: i64) -> bool {
        if self.sent.len() > 256 {
            self.sent.retain(|_, ts| (now - *ts).num_hours() < 72);
        }
        for b in [bucket - 1, bucket, bucket + 1] {
            let key = format!("{prefix}-{b}{suffix}");
            if let Some(&last) = self.sent.get(&key) {
                let elapsed = now - last;
                if elapsed >= Duration::zero() && elapsed < Duration::hours(cooldown_hours) {
                    return false;
                }
            }
        }
        self.sent.insert(format!("{prefix}-{bucket}{suffix}"), now);
        true
    }
}

pub struct Notifier {
    pub(crate) ko: AtomicBool,
    mobile: Arc<MobileAlertBus>,
    state: StdMutex<NotifierState>,
}

impl Notifier {
    #[cfg(test)]
    pub fn new() -> Self { Self::with_mobile_alerts(Arc::default(), true) }

    pub fn with_mobile_alerts(mobile: Arc<MobileAlertBus>, ko: bool) -> Self {
        Self { ko: ko.into(), mobile, state: StdMutex::default() }
    }

    // Both timer ticks and dashboard refreshes prune removed ids. Move cooldowns before either runs.
    pub(crate) fn move_account_cooldowns(&self, moves: &HashMap<String, String>) {
        if moves.is_empty() { return; }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !moves.keys().any(|old| st.known_accounts.contains(old)) { return; }
        if let Some((id, _)) = &mut st.prev_top_rec && let Some(new) = moves.get(id) { id.clone_from(new); }
        for (key, at) in std::mem::take(&mut st.sent) {
            let key = match sent_account(&key, &st.known_accounts) {
                Some((prefix, old)) if moves.contains_key(old) => {
                    format!("{prefix}{}{}", moves[old], &key[prefix.len() + old.len()..])
                }
                _ => key,
            };
            let last = st.sent.entry(key).or_insert(at);
            *last = (*last).max(at);
        }
    }

    fn publish_quota(&self, provider: Option<ProviderKind>, title: &str, body: &str) {
        self.mobile.publish(MobileAlertCategory::QuotaReset, provider.map(crate::chat_api::map_provider), title, body, MobileAlertTarget::Quotas);
    }

    pub fn timer_started(&self, account: &AccountRecord, window: &str) {
        self.publish_quota(Some(account.provider), "⏱️ 5h 타이머 시동", &format!("{} · {}", account.label, window));
    }

    /// Emit an auto-redeem lifecycle alert to ALL delivery channels:
    /// MobileAlertBus (Android push), macOS notification queue, Notification History, and Telegram.
    pub(crate) fn auto_redeem_event(&self, provider: ProviderKind, title: &str, body: &str, reset: ResetNotice) {
        self.publish_quota(Some(provider), title, body);
        enqueue_reset_notification(reset, title, body);
    }

    fn quota_alert(&self, provider: ProviderKind, title: String, body: String) -> (String, String) {
        self.publish_quota(Some(provider), &title, &body);
        (title, body)
    }

    pub async fn send_test(&self) -> Result<(), String> {
        self.publish_quota(None, "nocap 알림 테스트", "모바일 쿼터 알림이 연결되었습니다.");
        enqueue_notification_with_target(
            "nocap 알림 테스트",
            "글로벌 리셋 예고, 소진 1순위 변경, 리셋권 만료, 서비스 장애 알림을 이렇게 바로 받습니다.",
            "open_dashboard",
            None,
            None,
            false,
        );
        Ok(())
    }

    pub async fn evaluate(&self, dashboard: &DashboardResponse, settings: &NotificationSettings) {
        for (title, body) in coalesce_alerts(self.evaluate_at(dashboard, settings, Utc::now())) {
            enqueue_notification(&title, &body, "open_dashboard");
        }
    }

    fn evaluate_at(&self, dashboard: &DashboardResponse, settings: &NotificationSettings, now: DateTime<Utc>) -> Vec<(String, String)> {
        self.mobile.set_session_done_enabled(settings.enabled && settings.session_done);
        if !settings.enabled {
            return Vec::new();
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let live: HashSet<&str> = dashboard.accounts.iter().map(|a| a.id.as_str()).collect();
        st.prune_deleted_accounts(&live);
        let mut fired = Vec::new();
        for acc in &dashboard.accounts {
            self.eval_account(&mut st, acc, &dashboard.auto_redeem_banked, settings, now, &mut fired);
        }
        if settings.codex_reset_signal { self.eval_global_resets(&mut st, dashboard, now, &mut fired); }
        if settings.priority_change { self.eval_priority_shift(&mut st, dashboard, now, &mut fired); }
        if settings.service_outage { self.eval_service_status(&mut st, dashboard, now, &mut fired); }
        fired
    }

    fn eval_account(&self, st: &mut NotifierState, acc: &PublicAccount, auto_redeem: &AutoRedeemBankedSettings, settings: &NotificationSettings, now: DateTime<Utc>, fired: &mut Vec<(String, String)>) {
        let weekly_only = acc.session_5h_mode == Some(Session5hMode::WeeklyOnly);
        let session_ids: Vec<&str> = acc.windows.iter().filter(|w| !weekly_only && is_primary_5h_window(w)).map(|w| w.id.as_str()).collect();
        if acc.last_error.is_none() {
            st.prev_session.retain(|(aid, wid), _| aid != &acc.id || session_ids.contains(&wid.as_str()));
        }
        if !acc.enabled { return; }

        let curr_banked = acc.banked_resets.len();
        let prev_banked = st.prev_banked_counts.insert(acc.id.clone(), curr_banked);
        let banked_redeemed = prev_banked.is_some_and(|p| curr_banked < p);

        if settings.banked_expiry_24h {
            if let Some(prev) = prev_banked && curr_banked > prev && st.should_fire(&format!("banked-grant-{}-{curr_banked}", acc.id), now, 12) {
                fired.push(self.quota_alert(acc.provider,
                    format!("🎁 새 리셋권 지급 · {}", acc.provider_name),
                    format!("{}에 Banked Reset +{}개 추가됨 (총 {curr_banked}개 보유) — 만료일을 확인하세요!", acc.label, curr_banked - prev)));
            }
            for cutoff in [false, true] {
                let Some(at) = acc.banked_resets.iter()
                    .filter(|b| b.cutoff_by_subscription.unwrap_or(false) == cutoff)
                    .filter_map(|b| b.effective_expires_at.or(b.expires_at))
                    .filter(|&at| at > now).min() else { continue };
                let rem = at - now;
                let bucket = (at.timestamp() + 1800) / 3600;
                if rem > Duration::hours(24) || !st.should_fire_bucketed(&format!("banked-24h-{}-{cutoff}", acc.id), bucket, "", now, 12) { continue; }
                let hrs = (rem.num_seconds() as f64 / 3600.0).max(1.0);
                let armed_auto = !cutoff
                    && auto_redeem.provider_enabled(acc.provider)
                    && acc.source != AccountSource::Manual
                    && acc.banked_resets.iter().any(|b| {
                        !b.cutoff_by_subscription.unwrap_or(false)
                            && b.effective_expires_at.or(b.expires_at) == Some(at)
                            && match acc.provider {
                                ProviderKind::Codex => b.source == "codex_api" && !b.id.trim().is_empty(),
                                ProviderKind::Claude => b.source == "claude_api" && b.grant_id.as_deref().is_some_and(|g| !g.trim().is_empty()),
                                ProviderKind::Antigravity => false,
                            }
                    });
                let (title, body) = if cutoff {
                    (format!("🚨 구독 종료로 리셋권 24시간 내 소멸 · {}", acc.label),
                     format!("{} 구독이 약 {hrs:.0}시간 뒤 종료되며 미사용 Claude 리셋권이 강제 소멸됩니다. 현재 한도를 소진하고 바로 발동하세요!", acc.token_estimate.tier_label))
                } else if armed_auto {
                    let lead = auto_redeem.normalized_lead_minutes();
                    let trigger_clock = (at - Duration::minutes(i64::from(lead))).with_timezone(&Local).format("%H:%M").to_string();
                    (format!("⏰ 리셋권 24시간 내 만료 · {}", acc.label),
                     format!("{} Banked Reset이 약 {hrs:.0}시간 뒤 소멸됩니다. 만료 {lead}분 전({trigger_clock}) 자동 사용이 예약되어 있으며, 1시간·15분·5분·1분 전에 미리 알려드립니다.", acc.token_estimate.tier_label))
                } else {
                    (format!("⏰ 리셋권 24시간 내 만료 · {}", acc.label),
                     format!("{} Banked Reset이 약 {hrs:.0}시간 뒤 소멸됩니다. 현재 한도를 소진하고 발동하세요!", acc.token_estimate.tier_label))
                };
                fired.push(self.quota_alert(acc.provider, title, body));
            }
        }

        if settings.renewal_d3 && let Some(days) = acc.renewal_days_left {
            let ending = !acc.billing.auto_renew;
            let claude_risk = acc.provider == ProviderKind::Claude && !acc.banked_resets.is_empty();
            let window = if ending && claude_risk { 5 } else { 3 };
            if (0..=window).contains(&days)
                && st.should_fire(&format!("{}-{}-{}", if ending { "sub-end" } else { "renewal" }, acc.id, acc.next_renewal_iso.as_deref().unwrap_or("")), now, 24)
            {
                let (prov, tier, n) = (&acc.provider_name, &acc.token_estimate.tier_label, acc.banked_resets.len());
                let (title, body) = if ending {
                    let detail = if claude_risk {
                        format!("{prov} ({tier}) 구독이 {days}일 뒤 종료됩니다. 남은 주간 쿼터와 미사용 리셋권 {n}장이 종료 즉시 소멸하므로 지금 소진하세요!")
                    } else if acc.provider == ProviderKind::Codex && n > 0 {
                        format!("{prov} ({tier}) 구독이 {days}일 뒤 종료됩니다. 남은 유료 주간 한도를 먼저 소진하세요 (보유 리셋권 {n}장은 자체 만료 전 재구독 시 유지).")
                    } else {
                        format!("{prov} ({tier}) 구독이 {days}일 뒤 자동 갱신 없이 종료됩니다. 종료 전 남은 유료 쿼터와 크레딧을 소진하세요.")
                    };
                    (format!("🔴 구독 종료 D-{days} · {}", acc.label), detail)
                } else {
                    (format!("💳 재결제 D-{days} · {}", acc.label), format!("{prov} ({tier}) 구독이 {days}일 뒤 갱신됩니다. 결제 전 잔여 쿼터를 확인하세요."))
                };
                fired.push(self.quota_alert(acc.provider, title, body));
            }
        }

        if settings.perk_credit_expiry { self.eval_perk_credits(st, acc, now, fired); }

        if let Some(curr_cr) = acc.extra_credits_balance && let Some(prev) = st.prev_extra_credits.insert(acc.id.clone(), curr_cr) {
            let at_zero = acc.windows.iter().any(|w| (is_aggregate_weekly_window(w) || (!weekly_only && is_primary_5h_window(w))) && w.remaining_percent.is_some_and(|r| r <= 1.0));
            let is_claude = acc.provider == ProviderKind::Claude;
            let (thresh, cd, burned) = (if is_claude { 0.50 } else { 10.0 }, if is_claude { 1 } else { 2 }, prev - curr_cr);
            if at_zero && burned >= thresh && st.should_fire(&format!("extra-credits-burn-{}", acc.id), now, cd) {
                let (kind, cost, balance) = if is_claude {
                    ("Extra Usage", format!("-${burned:.2}"), format!("${curr_cr:.2}"))
                } else {
                    ("Extra Credits", format!("-{burned:.0} cr"), format!("{curr_cr:.0} cr"))
                };
                let (title, body) = if self.ko.load(Ordering::Relaxed) {
                    (format!("💳 {kind} 차감 경고 · {}", acc.label), format!("한도가 낮아 추가 요금이 발생했습니다. {cost} 차감 · 잔여 {balance}"))
                } else {
                    (format!("💳 {kind} charge · {}", acc.label), format!("Quota is low. {cost} charged · {balance} left"))
                };
                fired.push(self.quota_alert(acc.provider, title, body));
            }
        }

        if settings.session_recovery && acc.last_error.is_none() {
            for w in acc.windows.iter().filter(|w| !weekly_only && is_primary_5h_window(w)) {
                if let Some(curr) = w.remaining_percent
                    && let Some(p) = st.prev_session.insert((acc.id.clone(), w.id.clone()), curr)
                    && p <= 15.0 && curr >= 95.0 && st.should_fire(&format!("recovery-{}::{}", acc.id, w.id), now, 3)
                {
                    fired.push(self.quota_alert(acc.provider, format!("✅ {} 복구 · {}", w.label, acc.label), format!("{} {} 한도가 {curr:.0}%로 복구되었습니다.", acc.provider_name, w.label)));
                }
            }
        }

        for w in acc.windows.iter().filter(|w| is_aggregate_weekly_window(w)) {
            let Some(curr) = w.remaining_percent else { continue };
            let prev = st.prev_weekly.insert(format!("{}::{}", acc.id, w.id), (curr, w.resets_at));
            if settings.codex_reset_signal && !banked_redeemed && let Some((prev_rem, Some(prev_at))) = prev {
                let hrs = (prev_at - now).num_hours();
                if prev_rem <= 75.0 && curr >= 98.0 && (curr - prev_rem) >= 25.0 && hrs >= 2 {
                    let wl = w.label.to_ascii_lowercase();
                    let fam = if wl.contains("3p") || (acc.provider == ProviderKind::Antigravity && wl.contains("claude")) { "3p" } else { "main" };
                    if st.should_fire(&format!("early-global-reset-{:?}-{fam}", acc.provider), now, 6) {
                        fired.push(self.quota_alert(acc.provider,
                            format!("🎉 {} 조기 주간 리셋 감지 (글로벌 리셋 추정)", acc.provider_name),
                            format!("{} ({}) 한도가 예정 리셋보다 약 {hrs}시간 일찍 {prev_rem:.0}% → {curr:.0}%로 복구되었습니다!", acc.label, w.label)));
                    }
                }
            }
        }
    }

    fn eval_global_resets(&self, st: &mut NotifierState, dashboard: &DashboardResponse, now: DateTime<Utc>, fired: &mut Vec<(String, String)>) {
        for ur in &dashboard.news.upcoming_resets {
            if ur.confidence >= 70 && ur.end_at.or(ur.target_at).is_some_and(|u| u > now) && st.should_fire(&format!("global-reset-{}", ur.id), now, 48) {
                let local_time = ur.target_at.map(|t| format_local_reset_ko_en(t, true)).unwrap_or_else(|| "곧 예정".into());
                if ur.target_at.is_some_and(|t| t > now) {
                    self.publish_quota(Some(ur.provider), "공식 글로벌 리셋 예고", &format!("{} · {local_time}", ur.provider.display_name()));
                }
                fired.push((
                    format!("🚨 {} 공식 글로벌 리셋 예고 ({local_time})", ur.provider.display_name()),
                    format!("{} — \"{}\" · 리셋 전 남은 토큰을 지금 풀소진하세요!", ur.author, ur.summary),
                ));
            }
        }
        if !dashboard.news.feed_items.is_empty() {
            let upcoming_ids: HashSet<String> = dashboard.news.upcoming_resets.iter()
                .filter_map(|ur| crate::news::canonical_status_id(ur.url.as_deref(), &ur.id)).collect();
            let max_age = if st.seen_official_resets.is_none() { 6 * 3600 } else { 48 * 3600 };
            let mut to_notify = Vec::new();
            {
                let seen = st.seen_official_resets.get_or_insert_with(HashSet::new);
                for item in dashboard.news.feed_items.iter().filter(|i| crate::news::is_immediate_official_reset(i)) {
                    let (Some(prov), Some(pub_at)) = (item.provider, item.published_at.as_deref().and_then(crate::news::parse_feed_timestamp)) else { continue };
                    let canon = crate::news::canonical_status_id(item.url.as_deref(), &item.id).unwrap_or_else(|| item.id.clone());
                    if !upcoming_ids.contains(&canon) && seen.insert(canon.clone()) && (-300..=max_age).contains(&(now - pub_at).num_seconds()) {
                        to_notify.push((item, prov, canon));
                    }
                }
            }
            for (item, prov, canon) in to_notify {
                if st.should_fire(&format!("official-reset-{canon}"), now, 72) {
                    let lower = item.text.to_ascii_lowercase();
                    fired.push(if lower.contains("banked") || lower.contains("usable until") {
                        (format!("🎁 {} 공식 리셋권 공지", prov.display_name()), format!("{} — \"{}\"", item.author, item.title))
                    } else {
                        (format!("🎉 {} 공식 글로벌 리셋 발동!", prov.display_name()), format!("{} — \"{}\" · 쿼터가 초기화되었으니 새로고침 후 확인하세요.", item.author, item.title))
                    });
                }
            }
        }
        if let Some(prob) = dashboard.news.codex_forecast.as_ref().and_then(|f| f.prob_24h)
            && prob >= 50 && st.should_fire("codex-prob-50", now, 12)
        {
            fired.push((format!("📡 Codex 글로벌 리셋 확률 {prob}%"), "codex-reset.com 24h 리셋 확률이 높습니다 — 남은 Codex 쿼터를 먼저 소진하세요.".into()));
        }
    }

    fn eval_priority_shift(&self, st: &mut NotifierState, dashboard: &DashboardResponse, now: DateTime<Utc>, fired: &mut Vec<(String, String)>) {
        let Some(top) = dashboard.recommendations.first() else { return };
        if let Some((prev_id, prev_score)) = st.prev_top_rec.replace((top.account_id.clone(), top.score))
            && prev_id != top.account_id && top.score >= 45.0
            && (top.urgency == "critical" || (top.score - prev_score).abs() >= 5.0)
            && st.should_fire(&format!("priority-top-{}", top.account_id), now, 2)
        {
            self.publish_quota(Some(top.provider), "🔥 소진 1순위 변경", &format!("{} · {}", top.provider_name, top.label));
            fired.push((format!("🔥 소진 1순위 변경 → {} ({})", top.provider_name, top.tier_label), format!("{} · {}", top.label, top.headline)));
        }
    }

    fn eval_service_status(&self, st: &mut NotifierState, dashboard: &DashboardResponse, now: DateTime<Utc>, fired: &mut Vec<(String, String)>) {
        let is_bad = |s: &str| matches!(s, "minor" | "major" | "critical");
        for item in &dashboard.service_status {
            let curr = item.indicator.to_lowercase();
            if curr == "unknown" || curr.is_empty() { continue; }
            let prev = st.prev_service_status.insert(item.name.clone(), curr.clone());
            let was_bad = prev.as_deref().is_some_and(is_bad);
            if is_bad(&curr) && !was_bad && (prev.is_some() || matches!(curr.as_str(), "major" | "critical"))
                && st.should_fire(&format!("outage-{}-{curr}", item.name), now, 4)
            {
                fired.push((format!("⚠️ {} 서비스 장애 감지", item.name), format!("{} — 안정화될 때까지 다른 AI 계정을 먼저 사용하세요.", item.description)));
            } else if !is_bad(&curr) && was_bad && curr == "none" && st.should_fire(&format!("recovered-{}", item.name), now, 2) {
                fired.push((format!("✅ {} 서비스 정상 복구", item.name), "모든 시스템이 정상 작동 중입니다.".into()));
            }
        }
    }

    fn eval_perk_credits(&self, st: &mut NotifierState, acc: &PublicAccount, now: DateTime<Utc>, fired: &mut Vec<(String, String)>) {
        let mut credits = acc.perks.items.iter()
            .filter(|i| i.resets_monthly && i.category == "api_credits" && i.availability != "unavailable_in_region")
            .peekable();
        if credits.peek().is_none() { return; }
        let Some(renewal) = acc.next_renewal_iso.as_deref().and_then(|s| s.parse::<chrono::NaiveDate>().ok()) else { return };
        let today = now.with_timezone(&Local).date_naive();
        let date = crate::api_credits::monthly_credit_date(&acc.billing, renewal, today, true);
        let days = (date - today).num_days();
        if !(0..=3).contains(&days) { return; }
        let when = if days == 0 { "오늘".into() } else { format!("D-{days}") };
        let who = format!("{} ({})", crate::harness::mobile_alerts::public_text(&acc.label), acc.token_estimate.tier_label);
        for item in credits {
            let state = if item.claimed { "claimed" } else { "unclaimed" };
            if !st.should_fire(&format!("perk-credit-{}-{}-{state}-{date}", acc.id, item.id), now, 24) { continue; }
            let usd = item.estimated_monthly_usd;
            let (title, body) = if item.claimed {
                let amt = usd.map(|v| format!(" ${v:.0}")).unwrap_or_default();
                let det = usd.map_or_else(|| "이번 달 미사용 팀 공유(풀) API 크레딧 잔액은".to_owned(), |v| format!("이번 달 미사용 API 크레딧(${v:.0})은"));
                (format!("🎁 {} 월간 API 크레딧{amt} 소멸 {when}", acc.provider_name), format!("{who} — {det} 이월되지 않고 초기화일({date})에 소멸됩니다. 그 전에 소진하세요."))
            } else {
                let amt = usd.map(|v| format!("(${v:.0}/월)")).unwrap_or_default();
                (format!("🎁 {} 월간 API 크레딧 미연동 ({when})", acc.provider_name), format!("{who} — 매달 자동 지급되는 API 크레딧{amt}이 아직 1회 연동 전입니다. 초기화일({date}) 전 연동하면 매달 자동 적립됩니다."))
            };
            fired.push(self.quota_alert(acc.provider, title, body));
        }
    }

    pub async fn evaluate_reset_timers(
        &self,
        accounts: &[AccountRecord],
        upcoming_resets: &[UpcomingGlobalReset],
        auto_redeem: &AutoRedeemBankedSettings,
        finalized_redeem_keys: &HashSet<String>,
        settings: &NotificationSettings,
    ) -> Vec<String> {
        let mut banked = Vec::new();
        let (notifications, refresh_ids) = self.collect_reset_timers(
            accounts, upcoming_resets, auto_redeem, finalized_redeem_keys, settings, Utc::now(), &mut banked,
        );
        for (title, body) in coalesce_alerts(notifications) {
            enqueue_notification(&title, &body, "open_dashboard");
        }
        for (reset, (title, body)) in banked {
            enqueue_reset_notification(reset, &title, &body);
        }
        refresh_ids
    }

    #[cfg(test)]
    pub(crate) fn evaluate_reset_timers_at(
        &self,
        accounts: &[AccountRecord],
        upcoming_resets: &[UpcomingGlobalReset],
        auto_redeem: &AutoRedeemBankedSettings,
        finalized_redeem_keys: &HashSet<String>,
        settings: &NotificationSettings,
        now: DateTime<Utc>,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let mut banked = Vec::new();
        let (mut fired, refresh) = self.collect_reset_timers(
            accounts, upcoming_resets, auto_redeem, finalized_redeem_keys, settings, now, &mut banked,
        );
        fired.extend(banked.into_iter().map(|(_, alert)| alert));
        (fired, refresh)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_reset_timers(
        &self,
        accounts: &[AccountRecord],
        upcoming_resets: &[UpcomingGlobalReset],
        auto_redeem: &AutoRedeemBankedSettings,
        finalized_redeem_keys: &HashSet<String>,
        settings: &NotificationSettings,
        now: DateTime<Utc>,
        banked: &mut Vec<(ResetNotice, (String, String))>,
    ) -> (Vec<(String, String)>, Vec<String>) {
        self.mobile.set_session_done_enabled(settings.enabled && settings.session_done);
        if !settings.enabled {
            return (Vec::new(), Vec::new());
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let live: HashSet<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
        st.prune_deleted_accounts(&live);
        let (mut fired, mut refresh_ids, mut refresh_seen) = (Vec::new(), Vec::new(), HashSet::new());

        for acc in accounts.iter().filter(|a| a.enabled) {
            let (provider, weekly_only) = (acc.provider.display_name(), acc.is_weekly_only());
            for win in &acc.windows {
                let (Some(rem), Some(reset_at)) = (win.remaining_percent, win.resets_at) else { continue };
                let (is_sess, is_wk) = (!weekly_only && is_primary_5h_window(win), is_aggregate_weekly_window(win));
                if !is_sess && !is_wk { continue; }
                let (secs_left, clock) = ((reset_at - now).num_seconds(), reset_at.with_timezone(&Local).format("%H:%M").to_string());
                let (bucket, win_short) = (reset_at.timestamp() / if is_sess { 600 } else { 3600 }, if is_sess { "5h 세션" } else { "주간 한도" });

                if settings.reset_countdown_enabled && rem <= 5.0 {
                    for &(m, label) in &[(60u32, "1시간"), (30, "30분"), (15, "15분"), (5, "5분"), (1, "1분"), (0, "")] {
                        if !settings.reset_countdown_minutes.contains(&m) || !in_countdown_window(secs_left, m)
                            || (m == 0 && (now < reset_at || acc.last_error.as_deref().is_some_and(is_auth_error)))
                            || !st.should_fire(&format!("countdown-{}-{}-{bucket}-{m}", acc.id, win.id), now, 24)
                        {
                            continue;
                        }
                        if m == 0 {
                            let (title, body) = if self.ko.load(Ordering::Relaxed) {
                                (format!("⏱ {provider} · {win_short} 리셋 시간"), format!("{} ({}) 한도를 다시 확인합니다.", acc.label, win.label))
                            } else {
                                let win_short = if is_sess { "5h session" } else { "Weekly limit" };
                                (format!("⏱ {provider} · {win_short} reset due"), format!("Checking quota for {} ({}).", acc.label, win.label))
                            };
                            fired.push(self.quota_alert(acc.provider, title, body));
                            if is_sess { st.sent.insert(format!("recovery-{}::{}", acc.id, win.id), now); }
                            if refresh_seen.insert(acc.id.clone()) { refresh_ids.push(acc.id.clone()); }
                        } else {
                            let bang = if m <= 5 { "!" } else { "" };
                            fired.push(self.quota_alert(acc.provider, format!("⏳ {provider} · {win_short} {label} 뒤 리셋{bang}"), format!("{} ({}) · {clock}에 초기화됩니다. (현재 {rem:.0}% 대기 중)", acc.label, win.label)));
                        }
                    }
                }
                if settings.unused_quota_warning && (20.0..99.0).contains(&rem) {
                    if is_sess && in_countdown_window(secs_left, 60) && st.should_fire(&format!("evap-5h-{}-{}-{bucket}-60", acc.id, win.id), now, 24) {
                        fired.push(self.quota_alert(acc.provider, format!("🔥 {provider} · 5h 세션 잔여 {rem:.0}% 곧 초기화"), format!("{} ({}) · 1시간 뒤({clock}) 리셋됩니다. 남는 한도를 지금 소진하세요.", acc.label, win.label)));
                    } else if is_wk {
                        for (hrs, lo, hi, word) in [(24u32, 84_600i64, 86_460i64, "24시간 뒤"), (6, 20_700, 21_660, "6시간 뒤")] {
                            if (lo..=hi).contains(&secs_left) && st.should_fire(&format!("evap-7d-{}-{}-{bucket}-{hrs}", acc.id, win.id), now, 24) {
                                fired.push(self.quota_alert(acc.provider, format!("🔥 {provider} · 주간 잔여 {rem:.0}% · {word} 증발"), format!("{} ({}, {clock} 초기화) · 증발 전 남은 주간 한도를 우선 사용하세요.", acc.label, win.label)));
                            }
                        }
                    }
                }
            }

            self.eval_banked_reset_countdown(&mut st, acc, auto_redeem, finalized_redeem_keys, settings.banked_expiry_24h, now, banked);
        }
        if settings.codex_reset_signal {
            for ur in upcoming_resets.iter().filter(|u| u.confidence >= 70) {
                if let Some(target) = ur.target_at && (7_080..=7_260).contains(&(target - now).num_seconds())
                    && st.should_fire(&format!("global-reset-2h-{}", ur.id), now, 24)
                {
                    let lt = format_local_reset_ko_en(target, true);
                    fired.push(self.quota_alert(ur.provider, format!("⏰ 2시간 뒤 {} 공식 글로벌 리셋!", ur.provider.display_name()), format!("{lt}에 무료 초기화됩니다 — 남은 토큰을 마지막으로 풀소진하세요!")));
                }
            }
        }
        (fired, refresh_ids)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_banked_reset_countdown(
        &self,
        st: &mut NotifierState,
        acc: &AccountRecord,
        auto_redeem: &AutoRedeemBankedSettings,
        finalized_redeem_keys: &HashSet<String>,
        manual_expiry_enabled: bool,
        now: DateTime<Utc>,
        fired: &mut Vec<(ResetNotice, (String, String))>,
    ) {
        let provider = acc.provider.display_name();
        let lead = auto_redeem.normalized_lead_minutes();
        let auto_enabled_for_acc = acc.source != AccountSource::Manual && auto_redeem.provider_enabled(acc.provider);

        let mut credits: Vec<_> = acc.api_banked_resets.iter().map(|c| (c, true))
            .chain(acc.manual_banked_resets.iter().map(|c| (c, false)))
            .filter_map(|(c, api)| Some((crate::advisor::banked_deadline(acc, c, now)?, c, api)))
            .collect();
        credits.sort_by_key(|(exp, ..)| *exp);

        for (exp, credit, is_api) in credits {
            let cid = credit.id.trim();
            let trigger = crate::advisor::banked_auto_trigger(credit, lead, exp);
            let auto_key = (is_api && auto_enabled_for_acc)
                .then(|| crate::auto_redeem_credit_key(acc, credit))
                .flatten();
            if let Some(ref key) = auto_key && finalized_redeem_keys.contains(key) {
                continue;
            }

            if exp <= now {
                if auto_key.is_some() && trigger.is_some() && (now - exp) <= Duration::hours(6) {
                    let exp_clock = exp.with_timezone(&Local).format("%H:%M").to_string();
                    let bucket = (exp.timestamp() + 300) / 600;
                    if st.should_fire_bucketed(&format!("banked-auto-missed-{}-{cid}", acc.id), bucket, "", now, 24) {
                        fired.push((ResetNotice::new(acc, credit, true), self.quota_alert(
                            acc.provider,
                            format!("❌ 리셋권 자동 사용 놓침 · {provider}"),
                            format!("{} — {} 만료 시각({exp_clock})을 지나 자동 사용을 실행하지 못했습니다. (잠자기·종료·오프라인 상태)", acc.label, credit.label),
                        )));
                    }
                }
                continue;
            }

            if auto_key.is_some() && let Some(trigger_at) = trigger {
                let lead = ((exp - trigger_at).num_milliseconds() + 59_999) / 60_000;
                let secs_to_trigger = (trigger_at - now).num_seconds();
                let trigger_clock = trigger_at.with_timezone(&Local).format("%H:%M").to_string();
                let exp_clock = exp.with_timezone(&Local).format("%H:%M").to_string();
                let bucket = (trigger_at.timestamp() + 300) / 600;
                for &(m, label) in &[(60u32, "1시간"), (15, "15분"), (5, "5분"), (1, "1분")] {
                    if !in_countdown_window(secs_to_trigger, m)
                        || !st.should_fire_bucketed(&format!("banked-auto-pre-{}-{cid}", acc.id), bucket, &format!("-{m}"), now, 24)
                    {
                        continue;
                    }
                    let (title, body) = if crate::credit_requires_limit_unmet(acc.provider, credit) {
                        (
                            format!("⚠️ {provider} · 리셋권 자동 사용 {label} 전 (한도 미도달)"),
                            format!("{} — {} · {trigger_clock} 자동 사용 예정(만료 {lead}분 전)이나 0% 한도 도달이 필요합니다. 소진하지 않으면 건너뜁니다.", acc.label, credit.label),
                        )
                    } else {
                        let used = crate::credit_redeemable_usage_windows(acc, credit);
                        if used.is_empty() {
                            (
                                format!("ℹ️ {provider} · 리셋권 자동 사용 {label} 전 (사용량 0%)"),
                                format!("{} — {} · {trigger_clock} 자동 사용 예정(만료 {lead}분 전)이나 현재 초기화할 사용량이 0%입니다. 사용량이 없으면 건너뜁니다.", acc.label, credit.label),
                            )
                        } else {
                            let usage = crate::format_usage_summary(&used);
                            let bang = if m <= 5 { "!" } else { "" };
                            (
                                format!("⏳ {provider} · 리셋권 {label} 뒤 자동 사용{bang}"),
                                format!("{} — {} · {trigger_clock}(만료 {exp_clock}의 {lead}분 전) 자동 적용 준비 완료 ({usage} · Mac 켜짐·잠자기 해제 유지 필요)", acc.label, credit.label),
                            )
                        }
                    };
                    fired.push((ResetNotice::new(acc, credit, false), self.quota_alert(acc.provider, title, body)));
                }
            } else if manual_expiry_enabled {
                let secs_left = (exp - now).num_seconds();
                let exp_clock = exp.with_timezone(&Local).format("%H:%M").to_string();
                let bucket = (exp.timestamp() + 300) / 600;
                for &(m, label) in &[(60u32, "1시간"), (15, "15분"), (5, "5분"), (1, "1분")] {
                    if !in_countdown_window(secs_left, m)
                        || !st.should_fire_bucketed(&format!("banked-exp-pre-{}-{cid}", acc.id), bucket, &format!("-{m}"), now, 24)
                    {
                        continue;
                    }
                    let (icon, bang) = if m <= 15 { ("🚨", "!") } else { ("⏰", "") };
                    let title = format!("{icon} {provider} · 리셋권 {label} 뒤 만료{bang}");
                    let body = if credit.expires_at != Some(exp) {
                        format!("{} — {} · {exp_clock}", acc.label, credit.label)
                    } else {
                        format!("{} — {} · {exp_clock}에 소멸됩니다. 자동 사용이 꺼져 있으니 지금 수동으로 발동하세요!", acc.label, credit.label)
                    };
                    fired.push((ResetNotice::new(acc, credit, false), self.quota_alert(acc.provider, title, body)));
                }
            }
        }
    }
}

fn in_countdown_window(s: i64, m: u32) -> bool {
    match m {
        60 => (3_480..=3_615).contains(&s), 30 => (1_680..=1_815).contains(&s), 15 => (810..=915).contains(&s),
        5 => (240..=315).contains(&s), 1 => (20..=75).contains(&s), 0 => (-120..=0).contains(&s), _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advisor::build_dashboard;
    use crate::models::{AccountSource, BankedResetCredit, BillingInfo, NewsFeedItem, NewsSnapshot, PersistedStore, QuotaWindow, ServiceStatusItem};

    fn make_acc(rem: f64, wsecs: u64, label: &str, reset_s: i64) -> AccountRecord {
        let now = Utc::now();
        AccountRecord {
            id: "acc-1".into(), provider: ProviderKind::Claude, source: AccountSource::OAuth, label: "test@example.com".into(),
            email: None, plan: Some("Max 5x".into()), native_app_note: None, preferred_browser: None, task_tags: vec![],
            billing: BillingInfo::default(), manual_banked_resets: vec![], api_banked_resets: vec![],
            windows: vec![QuotaWindow { id: "w1".into(), label: label.into(), remaining_percent: Some(rem), used_percent: Some(100.0 - rem), window_seconds: Some(wsecs), resets_at: Some(now + Duration::seconds(reset_s)), extra_note: None }],
            extra_credits_balance: None, profile_stats: None, last_synced_at: Some(now), last_error: None, enabled: true, credentials: None, claimed_perks: vec![],
        }
    }
    fn banked(id: &str, exp: Option<DateTime<Utc>>, eff: Option<DateTime<Utc>>, cutoff: Option<bool>) -> BankedResetCredit {
        BankedResetCredit { id: id.into(), label: "R".into(), source: "manual".into(), expires_at: exp, effective_expires_at: eff, cutoff_by_subscription: cutoff, grant_id: None, survival_policy: None, usable_now: None, use_requires_limit: None, clears: vec![] }
    }
    fn sub_dash(provider: ProviderKind, days: i64) -> DashboardResponse {
        let now = DateTime::UNIX_EPOCH;
        let (end, exp, cut) = (now + Duration::days(days), now + Duration::days(30), provider == ProviderKind::Claude);
        let eff = if cut { end } else { exp };
        let mut rec = make_acc(50.0, 604_800, "Weekly (7d)", 604_800);
        (rec.provider, rec.billing.auto_renew) = (provider, false);
        let mut d = build_dashboard(&PersistedStore { accounts: vec![rec], ..Default::default() }, NewsSnapshot::default(), "ko");
        d.generated_at = now;
        let a = &mut d.accounts[0];
        (a.renewal_days_left, a.next_renewal_iso, a.earliest_banked_expiry_hours) = (Some(days), Some(end.date_naive().to_string()), Some((eff - now).num_hours() as f64));
        a.banked_resets.push(banked("reset", Some(exp), Some(eff), Some(cut)));
        d
    }
    fn perk_dash(provider: ProviderKind, plan: &str, renewal: DateTime<Utc>, now: DateTime<Utc>, claimed: &[&str]) -> DashboardResponse {
        let mut rec = make_acc(50.0, 604_800, "Weekly (7d)", 604_800);
        (rec.id, rec.label, rec.provider, rec.plan, rec.billing.auto_renew, rec.billing.country) = ("perk-acc".into(), "perk-fixture@example.invalid".into(), provider, Some(plan.into()), true, Some("US".into()));
        rec.claimed_perks = claimed.iter().map(|s| (*s).to_owned()).collect();
        let perks = crate::perks::resolve_account_perks(&rec, Some("US"), None, None, true);
        let mut d = build_dashboard(&PersistedStore { accounts: vec![rec], ..Default::default() }, NewsSnapshot::default(), "ko");
        d.generated_at = now;
        set_ren(&mut d, renewal, now);
        d.accounts[0].perks = perks;
        d
    }
    fn set_ren(d: &mut DashboardResponse, ren: DateTime<Utc>, now: DateTime<Utc>) {
        let date = ren.with_timezone(&Local).date_naive();
        d.accounts[0].next_renewal_iso = Some(date.to_string());
        d.accounts[0].renewal_days_left = Some((date - now.with_timezone(&Local).date_naive()).num_days());
    }
    fn perk_alerts(a: &[(String, String)]) -> Vec<&(String, String)> { a.iter().filter(|(t, _)| t.starts_with("🎁 ") && t.contains("API 크레딧")).collect() }
    fn svc(ind: &str, desc: &str, at: DateTime<Utc>) -> ServiceStatusItem {
        ServiceStatusItem { provider: ProviderKind::Claude, name: "Claude".into(), indicator: ind.into(), description: desc.into(), url: "https://status.claude.com".into(), updated_at: at }
    }

    #[test]
    fn identical_completion_text_only_coalesces_for_the_same_destination() {
        let mut target = NotificationSessionTarget {
            provider: ProviderKind::Claude, session_id: "first".into(), resume_id: None,
            cwd: None, bundle_id: None, deep_link_url: None, claude_profile_dir: None,
        };
        let key = |t: &NotificationSessionTarget| notification_destination("open_session_chat", Some(t));
        let first = key(&target);
        target.cwd = Some("/example".into());
        assert_eq!(first, key(&target));
        target.session_id = "second".into();
        assert_ne!(first, key(&target));
        target.session_id = "first".into();
        target.provider = ProviderKind::Codex;
        assert_ne!(first, key(&target));
        assert_ne!(notification_destination("open_thread:a", None), notification_destination("open_thread:b", None));
    }

    #[test]
    fn chat_completions_follow_both_notification_switches_on_refresh_and_timer_ticks() {
        let n = Notifier::new();
        let d = build_dashboard(&PersistedStore::default(), NewsSnapshot::default(), "ko");
        for (enabled, session_done) in [(false, true), (true, true), (true, false), (true, true)] {
            let settings = NotificationSettings { enabled, session_done, ..Default::default() };
            n.evaluate_at(&d, &settings, d.generated_at);
            assert_eq!(n.mobile.session_done_enabled(), enabled && session_done);
            n.mobile.set_session_done_enabled(!(enabled && session_done));
            n.evaluate_reset_timers_at(&[], &[], &Default::default(), &HashSet::new(), &settings, d.generated_at);
            assert_eq!(n.mobile.session_done_enabled(), enabled && session_done);
        }
    }

    #[test]
    fn simultaneous_reset_alerts_keep_their_account_details_on_wake() {
        let resets: Vec<_> = (1..=4).map(|i| ("🚨 Claude · 리셋권 1분 뒤 만료!".to_owned(), format!("A{i} — Reset"))).collect();
        assert_eq!(coalesce_alerts(resets.clone()), resets);
        let mut mixed = vec![("T1".into(), "B1".into()), ("T2".into(), "B2".into())];
        mixed.extend(resets.clone());
        let alerts = coalesce_alerts(mixed);
        assert_eq!(&alerts[..4], resets.as_slice());
        assert_eq!(alerts[4].1, "T1 · T2");
    }

    #[test]
    fn subscription_end_banked_cutoff_and_master_disabled_toggle() {
        let s = NotificationSettings::default();
        let n = Notifier::new();
        let mut d = sub_dash(ProviderKind::Claude, 5);
        let now = d.generated_at;
        // Master toggle OFF must emit zero desktop/mobile alerts and burn zero dedup keys
        let off = NotificationSettings { enabled: false, ..Default::default() };
        assert!(n.evaluate_at(&d, &off, now).is_empty() && n.mobile.recent_alerts(8).is_empty());

        d.accounts[0].renewal_days_left = Some(6);
        assert!(n.evaluate_at(&d, &s, now - Duration::days(1)).is_empty());
        d.accounts[0].renewal_days_left = Some(5);
        let a = n.evaluate_at(&d, &s, now);
        assert!(a.len() == 1 && a[0].0.contains("구독 종료 D-5") && a[0].1.contains("리셋권 1장이 종료 즉시 소멸"));
        assert_eq!(n.mobile.recent_alerts(8).len(), 1);
        assert!(n.evaluate_at(&d, &s, now).is_empty());

        let n = Notifier::new();
        let mut d = sub_dash(ProviderKind::Codex, 3);
        d.accounts[0].renewal_days_left = Some(4);
        assert!(n.evaluate_at(&d, &s, now - Duration::days(1)).is_empty());
        (d.accounts[0].renewal_days_left, d.accounts[0].billing.auto_renew) = (Some(3), true);
        assert!(n.evaluate_at(&d, &s, now)[0].0.contains("재결제 D-3"));
        d.accounts[0].billing.auto_renew = false;
        let a = n.evaluate_at(&d, &s, now);
        assert!(a[0].0.contains("구독 종료 D-3") && a[0].1.contains("리셋권 1장은 자체 만료 전 재구독 시 유지"));
        assert!(n.evaluate_at(&d, &s, now).is_empty());

        let n = Notifier::new();
        let nr = NotificationSettings { renewal_d3: false, perk_credit_expiry: false, ..Default::default() };
        let mut d = sub_dash(ProviderKind::Claude, 1);
        d.accounts[0].banked_resets.push(banked("ord", Some(now + Duration::hours(1)), None, None));
        let e = n.evaluate_at(&d, &nr, now - Duration::seconds(1));
        assert!(e.len() == 1 && e[0].0.contains("리셋권 24시간 내 만료") && e[0].1.contains("약 1시간"));
        let c = n.evaluate_at(&d, &nr, now);
        assert!(c.len() == 1 && c[0].0.contains("구독 종료로 리셋권 24시간 내 소멸") && c[0].1.contains("약 24시간") && c[0].1.contains("강제 소멸"));
        assert!(n.evaluate_at(&d, &nr, now).is_empty());
    }

    #[test]
    fn monthly_credit_alerts_follow_the_timeline_between_yearly_renewals() {
        let mut acc = make_acc(50.0, 604_800, "Weekly", 604_800);
        acc.billing.country = Some("US".into());
        acc.billing.next_renewal_date = Some("2028-08-31".into());
        acc.claimed_perks.push("claude_api_credits".into());
        let store = PersistedStore { accounts: vec![acc], ..Default::default() };
        let n = Notifier::new();
        let settings = NotificationSettings::default();
        for (day, expected) in [(25, None), (26, Some("D-3")), (29, Some("오늘"))] {
            let now = chrono::NaiveDate::from_ymd_opt(2028, 2, day).unwrap().and_hms_opt(12, 0, 0).unwrap().and_local_timezone(Local).unwrap().to_utc();
            let dash = crate::advisor::build_dashboard_at(&store, NewsSnapshot::default(), "ko", now);
            assert_eq!(dash.accounts[0].next_renewal_iso.as_deref(), Some("2028-08-31"));
            let fired = n.evaluate_at(&dash, &settings, now);
            if let Some(when) = expected {
                assert_eq!(fired.len(), 1);
                assert!(fired[0].0.ends_with(when) && fired[0].1.contains("2028-02-29"));
                assert!(n.evaluate_at(&dash, &settings, now).is_empty());
            } else { assert!(fired.is_empty()); }
        }
    }

    #[test]
    fn perk_credit_expiry_lifecycle_unclaimed_pooled_and_filters() {
        let s = NotificationSettings::default();
        let ren = DateTime::UNIX_EPOCH + Duration::days(40);
        let d = |k: i64| ren - Duration::days(k);
        let n = Notifier::new();
        assert!(perk_alerts(&n.evaluate_at(&perk_dash(ProviderKind::Codex, "Pro 200", ren, d(4), &["openai_api_credits"]), &s, d(4))).is_empty());
        let mut dash = perk_dash(ProviderKind::Codex, "Pro 200", ren, d(3), &["openai_api_credits"]);
        let a = n.evaluate_at(&dash, &s, d(3));
        assert!(a.len() == 2 && a.iter().any(|(t, _)| t.contains("재결제 D-3")));
        let p = perk_alerts(&a)[0];
        assert!(p.0.contains("월간 API 크레딧 $200 소멸 D-3") && p.1.contains("미사용 API 크레딧($200)은 이월되지 않고") && p.1.contains(&ren.with_timezone(&Local).date_naive().to_string()));
        assert!(!p.0.contains("perk-fixture@example.invalid") && !p.1.contains("perk-fixture@example.invalid"));
        assert!(perk_alerts(&n.evaluate_at(&dash, &s, d(3))).is_empty());
        assert!(perk_alerts(&n.evaluate_at(&dash, &s, d(3) + Duration::hours(12))).is_empty());
        set_ren(&mut dash, ren, d(0));
        assert!(perk_alerts(&n.evaluate_at(&dash, &s, d(0)))[0].0.ends_with("소멸 오늘"));
        dash.accounts[0].renewal_days_left = Some(-1);
        assert!(perk_alerts(&n.evaluate_at(&dash, &s, d(-1) + Duration::days(2))).is_empty());
        let next = ren + Duration::days(30);
        set_ren(&mut dash, next, next - Duration::days(3));
        assert_eq!(perk_alerts(&n.evaluate_at(&dash, &s, next - Duration::days(3))).len(), 1);

        let nr = NotificationSettings { renewal_d3: false, ..Default::default() };
        let u = Notifier::new().evaluate_at(&perk_dash(ProviderKind::Claude, "Max 5x", ren, d(3), &[]), &nr, d(3));
        assert!(u[0].0.contains("Claude 월간 API 크레딧 미연동 (D-3)") && u[0].1.contains("API 크레딧($100/월)이 아직 1회 연동 전입니다"));
        let pool = Notifier::new().evaluate_at(&perk_dash(ProviderKind::Claude, "Team", ren, d(3), &["claude_api_credits"]), &nr, d(3));
        assert!(pool[0].0.contains("월간 API 크레딧 소멸 D-3") && pool[0].1.contains("팀 공유(풀) API 크레딧") && !pool[0].0.contains('$'));

        let off = NotificationSettings { perk_credit_expiry: false, ..Default::default() };
        let a_off = Notifier::new().evaluate_at(&perk_dash(ProviderKind::Codex, "Pro 200", ren, d(3), &["openai_api_credits"]), &off, d(3));
        assert!(a_off.len() == 1 && a_off[0].0.contains("재결제 D-3"));
        let gd = perk_dash(ProviderKind::Antigravity, "Ultra 20x", ren, d(3), &["google_api_credits"]);
        assert!(!gd.accounts[0].perks.items.iter().find(|p| p.id == "google_api_credits").unwrap().resets_monthly);
        assert!(perk_alerts(&Notifier::new().evaluate_at(&gd, &s, d(3))).is_empty());
        let mut rd = perk_dash(ProviderKind::Codex, "Pro 200", ren, d(3), &["openai_api_credits"]);
        rd.accounts[0].perks.items.iter_mut().filter(|p| p.id == "openai_api_credits").for_each(|p| p.availability = "unavailable_in_region".into());
        assert!(perk_alerts(&Notifier::new().evaluate_at(&rd, &s, d(3))).is_empty());
    }

    #[test]
    fn reset_timers_countdown_evaporation_and_0m_guard() {
        let (s, base, ar, fin) = (NotificationSettings::default(), Utc::now(), AutoRedeemBankedSettings::default(), HashSet::new());
        let n = Notifier::new();
        let mut acc = make_acc(0.0, 18_000, "Session (5h)", 3600);
        acc.windows[0].resets_at = Some(base + Duration::milliseconds(3_600_500));
        for (off, exp, ref_id) in [(2700, Some("15분"), false), (2715, None, false), (3300, Some("5분"), false), (3540, Some("1분"), false),
            (3600, None, false), (3602, Some("리셋 시간"), true)] {
            let (f, r) = n.evaluate_reset_timers_at(std::slice::from_ref(&acc), &[], &ar, &fin, &s, base + Duration::seconds(off));
            assert_eq!(exp.is_some(), f.len() == 1);
            if let Some(tok) = exp { assert!(f[0].0.contains(tok)); }
            assert_eq!(!r.is_empty(), ref_id);
        }
        let mob = n.mobile.recent_alerts(32);
        assert!(mob.len() == 4 && mob.iter().all(|a| a.category == MobileAlertCategory::QuotaReset && a.target == MobileAlertTarget::Quotas && !a.body.contains("@example.com")));

        let failed = Notifier::new();
        acc.last_error = Some("HTTP 401".into());
        let at = acc.windows[0].resets_at.unwrap();
        assert!(failed.evaluate_reset_timers_at(std::slice::from_ref(&acc), &[], &ar, &fin, &s, at).0.is_empty());
        acc.last_error = Some("HTTP 429".into());
        let alerts = failed.evaluate_reset_timers_at(std::slice::from_ref(&acc), &[], &ar, &fin, &s, at).0;
        assert_eq!(alerts.len(), 1);
        assert!(!alerts[0].1.contains("작업을 재개"));
        let en = Notifier::new();
        en.ko.store(false, Ordering::Relaxed);
        let alerts = en.evaluate_reset_timers_at(&[acc], &[], &ar, &fin, &s, at).0;
        assert!(alerts[0].0.contains("5h session reset due"));
        assert!(alerts[0].1.contains("Checking quota"));

        let mut wait = make_acc(0.0, 18_000, "Session (5h)", 10);
        wait.windows[0].resets_at = Some(base + Duration::seconds(10));
        assert!(Notifier::new().evaluate_reset_timers_at(&[wait], &[], &ar, &fin, &s, base).0.is_empty());

        let n = Notifier::new();
        let mut avail = make_acc(55.0, 18_000, "Session (5h)", 3600);
        avail.windows[0].resets_at = Some(base + Duration::seconds(3600));
        assert!(n.evaluate_reset_timers_at(&[avail.clone()], &[], &ar, &fin, &s, base).0[0].0.contains("55%"));
        for off in [2700, 3300, 3540] { assert!(n.evaluate_reset_timers_at(&[avail.clone()], &[], &ar, &fin, &s, base + Duration::seconds(off)).0.is_empty()); }
        let mut idle = make_acc(100.0, 18_000, "Session (5h)", 3600);
        (idle.id, idle.windows[0].resets_at) = ("acc-idle".into(), Some(base + Duration::seconds(3600)));
        assert!(n.evaluate_reset_timers_at(&[idle], &[], &ar, &fin, &s, base).0.is_empty());

        let n = Notifier::new();
        let mut wk = make_acc(68.0, 604_800, "Weekly (7d)", 86_400);
        wk.windows[0].resets_at = Some(base + Duration::seconds(86_400));
        assert!(n.evaluate_reset_timers_at(&[wk.clone()], &[], &ar, &fin, &s, base).0[0].0.contains("24시간"));
        assert!(n.evaluate_reset_timers_at(&[wk], &[], &ar, &fin, &s, base + Duration::seconds(64_800)).0[0].0.contains("6시간"));
    }

    #[test]
    fn banked_reset_pre_redeem_countdown_jitter_guard_and_mobile_delivery() {
        let s = NotificationSettings::default();
        let ar = AutoRedeemBankedSettings { enabled: true, lead_minutes: 3, claude: true, codex: true };
        let base = DateTime::parse_from_rfc3339("2026-12-13T06:00:00Z").unwrap().with_timezone(&Utc);
        let exp = base + Duration::minutes(63); // trigger at base + 60m
        let fin = HashSet::new();

        // 1) Armed Codex credit with 71% weekly usage fires 60m, 15m, 5m, 1m pre-trigger notices to both desktop & mobile
        let mut codex = make_acc(29.0, 604_800, "Weekly (7d)", 5 * 86_400);
        codex.id = "codex-pre".into();
        codex.provider = ProviderKind::Codex;
        codex.label = "owner@example.com".into();
        codex.api_banked_resets = vec![BankedResetCredit {
            id: "br-codex-1".into(), label: "Codex Banked Reset #1".into(), source: "codex_api".into(),
            expires_at: Some(exp), effective_expires_at: None, cutoff_by_subscription: None,
            grant_id: None, survival_policy: None, usable_now: Some(true), use_requires_limit: Some(false), clears: vec![],
        }];
        let n = Notifier::new();
        for (mins_into, expect_tok) in [(0, "1시간"), (45, "15분"), (55, "5분"), (59, "1분")] {
            let (f, _) = n.evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &fin, &s, base + Duration::minutes(mins_into));
            assert_eq!(f.len(), 1, "expected 1 pre-redeem alert at +{mins_into}m, got {f:?}");
            assert!(f[0].0.contains(expect_tok) && f[0].0.contains("자동 사용"));
            assert!(f[0].1.contains("자동 적용 준비 완료") && f[0].1.contains("71% 사용"));
            // Second tick with +/- 4s timestamp jitter (even across a bucket boundary) must NOT duplicate
            let mut jittered = codex.clone();
            jittered.api_banked_resets[0].expires_at = Some(exp + Duration::seconds(4));
            assert!(n.evaluate_reset_timers_at(&[jittered], &[], &ar, &fin, &s, base + Duration::minutes(mins_into) + Duration::seconds(15)).0.is_empty());
        }
        let mob = n.mobile.recent_alerts(16);
        assert_eq!(mob.len(), 4);
        assert!(mob.iter().all(|a| a.category == MobileAlertCategory::QuotaReset && !a.body.contains("owner@example.com")));

        // 1b) Armed pre-alerts fire even if banked_expiry_24h is turned off (as long as master notifications + auto_redeem are ON)
        let s_no_24h = NotificationSettings { banked_expiry_24h: false, ..s.clone() };
        let (f_auto_only, _) = Notifier::new().evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &fin, &s_no_24h, base + Duration::minutes(55));
        assert!(f_auto_only.len() == 1 && f_auto_only[0].0.contains("5분 뒤 자동 사용"));

        // 1c) Missed trigger window (expired within 6h while unfinalized) emits terminal missed alert once
        let n_miss = Notifier::new();
        let (f_miss, _) = n_miss.evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &fin, &s, exp + Duration::minutes(20));
        assert!(f_miss.len() == 1 && f_miss[0].0.contains("자동 사용 놓침"));
        assert!(n_miss.evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &fin, &s, exp + Duration::minutes(25)).0.is_empty());

        // 2) Finalized credit suppresses all pre-redeem and missed notifications
        let mut finalized = HashSet::new();
        finalized.insert(crate::auto_redeem_credit_key(&codex, &codex.api_banked_resets[0]).unwrap());
        assert!(Notifier::new().evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &finalized, &s, base + Duration::minutes(55)).0.is_empty());
        assert!(Notifier::new().evaluate_reset_timers_at(&[codex.clone()], &[], &ar, &finalized, &s, exp + Duration::minutes(20)).0.is_empty());

        // 3) 0% usage warns early that auto-redeem will skip; Claude limit-unmet warns early too
        let mut unused = codex.clone();
        unused.windows[0].remaining_percent = Some(100.0);
        unused.windows[0].used_percent = Some(0.0);
        let (f_zero, _) = Notifier::new().evaluate_reset_timers_at(&[unused], &[], &ar, &fin, &s, base + Duration::minutes(55));
        assert!(f_zero.len() == 1 && f_zero[0].0.contains("사용량 0%") && f_zero[0].1.contains("건너뜁니다"));

        let mut claude_locked = make_acc(30.0, 604_800, "Weekly (7d)", 5 * 86_400);
        claude_locked.id = "claude-locked".into();
        claude_locked.api_banked_resets = vec![BankedResetCredit {
            id: "br-c".into(), label: "Claude Reset".into(), source: "claude_api".into(),
            expires_at: Some(exp), effective_expires_at: None, cutoff_by_subscription: None,
            grant_id: Some("grant-1".into()), survival_policy: None, usable_now: Some(false), use_requires_limit: Some(true), clears: vec!["seven_day".into()],
        }];
        let (f_lock, _) = Notifier::new().evaluate_reset_timers_at(&[claude_locked], &[], &ar, &fin, &s, base + Duration::minutes(55));
        assert!(f_lock.len() == 1 && f_lock[0].0.contains("한도 미도달") && f_lock[0].1.contains("0% 한도 도달"));

        // 4) Auto-redeem OFF (and manual credits) fall back to manual expiry warnings (60m/15m/5m/1m before expiry)
        let ar_off = AutoRedeemBankedSettings { enabled: false, ..ar };
        let n_man = Notifier::new();
        for (mins_left, expect_icon, expect_tok) in [
            (60, "⏰", "1시간 뒤 만료"),
            (15, "🚨", "15분 뒤 만료!"),
            (5, "🚨", "5분 뒤 만료!"),
            (1, "🚨", "1분 뒤 만료!"),
        ] {
            let tick = exp - Duration::minutes(mins_left);
            let (f_man, _) = n_man.evaluate_reset_timers_at(&[codex.clone()], &[], &ar_off, &fin, &s, tick);
            assert_eq!(f_man.len(), 1, "expected 1 manual expiry alert at -{mins_left}m, got {f_man:?}");
            assert!(
                f_man[0].0.starts_with(expect_icon)
                    && f_man[0].0.contains("OpenAI Codex · 리셋권")
                    && f_man[0].0.contains(expect_tok),
                "unexpected manual expiry title at -{mins_left}m: {}",
                f_man[0].0
            );
            assert!(
                f_man[0].1.contains("Codex Banked Reset #1")
                    && f_man[0].1.contains("자동 사용이 꺼져 있으니 지금 수동으로 발동하세요!"),
                "unexpected manual expiry body at -{mins_left}m: {}",
                f_man[0].1
            );
            // Exact re-evaluation and +/-4s jittered re-evaluation must deduplicate
            assert!(n_man.evaluate_reset_timers_at(&[codex.clone()], &[], &ar_off, &fin, &s, tick).0.is_empty());
            let mut jittered = codex.clone();
            jittered.api_banked_resets[0].expires_at = Some(exp + Duration::seconds(4));
            assert!(n_man.evaluate_reset_timers_at(&[jittered], &[], &ar_off, &fin, &s, tick + Duration::seconds(10)).0.is_empty());
        }
        // Manual credit (even when auto-redeem is globally ON) also fires 1m manual expiry alert and deduplicates
        let mut manual_acc = codex.clone();
        manual_acc.id = "codex-manual-1m".into();
        manual_acc.api_banked_resets.clear();
        manual_acc.manual_banked_resets = vec![banked("man-1", Some(exp), None, None)];
        let n_man_credit = Notifier::new();
        let (f_man_1m, _) = n_man_credit.evaluate_reset_timers_at(&[manual_acc.clone()], &[], &ar, &fin, &s, exp - Duration::minutes(1));
        assert_eq!(f_man_1m.len(), 1);
        assert!(f_man_1m[0].0.contains("🚨 OpenAI Codex · 리셋권 1분 뒤 만료!"));
        assert!(f_man_1m[0].1.contains("자동 사용이 꺼져 있으니 지금 수동으로 발동하세요!"));
        assert!(n_man_credit.evaluate_reset_timers_at(&[manual_acc], &[], &ar, &fin, &s, exp - Duration::minutes(1) + Duration::seconds(5)).0.is_empty());

        // 5) banked-24h dedup stays stable across HH:30 boundary jitter
        let boundary = (Utc::now() + Duration::days(2)).date_naive().and_hms_opt(6, 29, 58).unwrap().and_utc();
        let mut codex_b = codex.clone();
        codex_b.api_banked_resets[0].expires_at = Some(boundary);
        let n24 = Notifier::new();
        let mut st = PersistedStore { accounts: vec![codex_b], auto_redeem_banked: ar.clone(), ..Default::default() };
        let d1 = build_dashboard(&st, NewsSnapshot::default(), "ko");
        let a1 = n24.evaluate_at(&d1, &s, boundary - Duration::hours(10));
        assert_eq!(a1.len(), 1);
        assert!(a1[0].1.contains("자동 사용이 예약되어 있으며"));
        st.accounts[0].api_banked_resets[0].expires_at = Some(boundary + Duration::seconds(5));
        let d2 = build_dashboard(&st, NewsSnapshot::default(), "ko");
        assert!(n24.evaluate_at(&d2, &s, boundary - Duration::hours(9)).is_empty());

        // 6) Identical display text can represent distinct accounts and credits. Only the
        // redeemed credit loses its reminders, even if the account was renamed.
        let n_ev = Notifier::new();
        let _ = drain_pending_notifications();
        let mut same_label = codex.clone();
        let mut other = codex.api_banked_resets[0].clone();
        other.id = "br-codex-2".into();
        same_label.api_banked_resets.push(other.clone());
        let mut second = codex.clone();
        second.id = "codex-second".into();
        let mut claude = codex.clone();
        claude.provider = ProviderKind::Claude;
        claude.id = "claude-second".into();
        claude.api_banked_resets[0].source = "claude_api".into();
        claude.api_banked_resets[0].grant_id = Some("grant".into());
        let mut timers = Vec::new();
        Notifier::new().collect_reset_timers(
            &[same_label, second.clone(), claude.clone()], &[], &ar, &fin, &s,
            base + Duration::minutes(55), &mut timers,
        );
        assert_eq!(timers.len(), 4);
        for (reset, (title, body)) in timers {
            enqueue_reset_notification(reset, &title, &body);
        }
        let manual = banked("man-1", Some(exp), None, None);
        enqueue_reset_notification(
            ResetNotice::new(&codex, &manual, false),
            "🚨 OpenAI Codex · 리셋권 1분 뒤 만료!",
            "owner@example.com — Manual Reset · 15:00에 소멸됩니다.",
        );
        n_ev.auto_redeem_event(
            ProviderKind::Codex,
            "✅ 리셋권 자동 사용 완료 · OpenAI Codex",
            "renamed@example.com — Codex Banked Reset #1 만료 약 3분 전 자동 적용 완료!",
            ResetNotice::new(&codex, &codex.api_banked_resets[0], true),
        );
        let after_outcome = drain_pending_notifications();
        let contains = |a: &AccountRecord, c: &BankedResetCredit, outcome| after_outcome.iter().any(|p| p.reset == Some(ResetNotice::new(a, c, outcome)));
        assert!(!contains(&codex, &codex.api_banked_resets[0], false));
        assert!(contains(&codex, &codex.api_banked_resets[0], true));
        assert!(contains(&codex, &other, false));
        assert!(contains(&codex, &manual, false));
        assert!(contains(&second, &second.api_banked_resets[0], false));
        claude.api_banked_resets[0].id = "shifted".into();
        assert!(contains(&claude, &claude.api_banked_resets[0], false));
        assert!(!serde_json::to_string(&after_outcome).unwrap().contains("br-codex-1"));

        n_ev.auto_redeem_event(
            ProviderKind::Codex,
            "⏭️ 리셋권 자동 사용 건너뜀 · OpenAI Codex",
            "second@example.com — Codex Banked Reset #2 만료 직전 확인 결과 사용량 0%",
            ResetNotice::new(&second, &second.api_banked_resets[0], true),
        );
        for i in 0..25 {
            enqueue_notification(&format!("세션 완료 {i}"), &format!("body {i}"), "open_sessions");
        }
        let mob_ev = n_ev.mobile.recent_alerts(4);
        assert_eq!(mob_ev.len(), 2);
        assert!(mob_ev.iter().any(|a| a.title.contains("자동 사용 완료") && !a.body.contains("renamed@example.com")));
        assert!(mob_ev.iter().any(|a| a.title.contains("자동 사용 건너뜀") && !a.body.contains("second@example.com")));
        let queued = drain_pending_notifications();
        assert!(queued.iter().any(|p| p.title.contains("자동 사용 건너뜀")), "outcome must survive queue eviction");

        // 7) coalesce_alerts prioritizes banked-reset alerts over general alerts
        let coalesced = coalesce_alerts(vec![
            ("일반 알림 1".into(), "b1".into()),
            ("일반 알림 2".into(), "b2".into()),
            ("일반 알림 3".into(), "b3".into()),
            ("⏳ OpenAI Codex · 리셋권 5분 뒤 자동 사용!".into(), "important".into()),
        ]);
        assert!(coalesced[0].0.contains("리셋권 5분 뒤 자동 사용"));

        // 8) Two distinct credits on the same account expiring 10 minutes apart (adjacent 10m buckets)
        // must NOT suppress each other's 1m pre-redeem or manual expiry alerts.
        let exp_a = base + Duration::minutes(20);
        let exp_b = base + Duration::minutes(30); // +10m => bucket + 1
        let mut two_credits = make_acc(25.0, 604_800, "Weekly (7d)", 5 * 86_400);
        two_credits.id = "codex-two-credits".into();
        two_credits.provider = ProviderKind::Codex;
        two_credits.api_banked_resets = vec![
            BankedResetCredit {
                id: "br-a".into(),
                label: "Reset #A".into(),
                source: "codex_api".into(),
                expires_at: Some(exp_a),
                effective_expires_at: None,
                cutoff_by_subscription: None,
                grant_id: None,
                survival_policy: None,
                usable_now: Some(true),
                use_requires_limit: Some(false),
                clears: vec![],
            },
            BankedResetCredit {
                id: "br-b".into(),
                label: "Reset #B".into(),
                source: "codex_api".into(),
                expires_at: Some(exp_b),
                effective_expires_at: None,
                cutoff_by_subscription: None,
                grant_id: None,
                survival_policy: None,
                usable_now: Some(true),
                use_requires_limit: Some(false),
                clears: vec![],
            },
        ];

        // Manual expiry 1m alert for both credits 10m apart
        let n_adj_man = Notifier::new();
        let (f_a_man, _) = n_adj_man.evaluate_reset_timers_at(
            &[two_credits.clone()],
            &[],
            &ar_off,
            &fin,
            &s,
            exp_a - Duration::minutes(1),
        );
        assert_eq!(f_a_man.len(), 1);
        assert!(f_a_man[0].1.contains("Reset #A"));
        let (f_b_man, _) = n_adj_man.evaluate_reset_timers_at(
            &[two_credits.clone()],
            &[],
            &ar_off,
            &fin,
            &s,
            exp_b - Duration::minutes(1),
        );
        assert_eq!(f_b_man.len(), 1, "second credit 10m later must not be suppressed by first credit's bucket");
        assert!(f_b_man[0].1.contains("Reset #B"));

        // Auto-redeem 1m pre-alert + missed alert for both credits 10m apart:
        // At `exp_b - 4m` (`exp_a + 6m`), unfinalized `br-a` emits its `자동 사용 놓침` alert
        // while `br-b` independently emits its `1분 뒤 자동 사용!` pre-alert.
        let ar_on = AutoRedeemBankedSettings { enabled: true, lead_minutes: 3, claude: true, codex: true };
        let n_adj_auto = Notifier::new();
        let (f_a_auto, _) = n_adj_auto.evaluate_reset_timers_at(
            &[two_credits.clone()],
            &[],
            &ar_on,
            &fin,
            &s,
            exp_a - Duration::minutes(4), // 1m before trigger_at (exp_a - 3m)
        );
        assert_eq!(f_a_auto.len(), 1);
        assert!(f_a_auto[0].1.contains("Reset #A"));
        let (f_b_auto, _) = n_adj_auto.evaluate_reset_timers_at(
            &[two_credits.clone()],
            &[],
            &ar_on,
            &fin,
            &s,
            exp_b - Duration::minutes(4), // 1m before trigger_at (exp_b - 3m), 6m after exp_a
        );
        assert_eq!(f_b_auto.len(), 2);
        assert!(
            f_b_auto.iter().any(|(t, b)| t.contains("자동 사용 놓침") && b.contains("Reset #A")),
            "expected missed alert for unfinalized Reset #A: {f_b_auto:?}"
        );
        assert!(
            f_b_auto.iter().any(|(t, b)| t.contains("1분 뒤 자동 사용") && b.contains("Reset #B")),
            "second credit 10m later must fire its own 1m auto-redeem alert: {f_b_auto:?}"
        );
        // And 15m later (`exp_b + 11m`), unfinalized `br-b` also fires its own `자동 사용 놓침` alert
        // (not suppressed by `br-a`'s earlier missed alert in the adjacent bucket!).
        let (f_b_missed, _) = n_adj_auto.evaluate_reset_timers_at(
            &[two_credits],
            &[],
            &ar_on,
            &fin,
            &s,
            exp_b + Duration::minutes(6),
        );
        assert_eq!(f_b_missed.len(), 1, "second credit missed alert must not be suppressed by first credit");
        assert!(f_b_missed[0].0.contains("자동 사용 놓침") && f_b_missed[0].1.contains("Reset #B"));
    }

    #[test]
    fn priority_outage_recovery_extra_usage_and_baseline_pruning() {
        let (s, base) = (NotificationSettings::default(), Utc::now());
        let n = Notifier::new();
        let mut claude = make_acc(60.0, 604_800, "Weekly (7d)", 20 * 3600);
        claude.id = "claude-1".into();
        let mut codex = make_acc(80.0, 604_800, "Weekly (7d)", 5 * 86_400);
        (codex.id, codex.provider, codex.plan) = ("codex-1".into(), ProviderKind::Codex, Some("Pro".into()));
        let store = PersistedStore { accounts: vec![claude, codex], ..Default::default() };
        let mut d1 = build_dashboard(&store, NewsSnapshot::default(), "ko");
        d1.service_status = vec![svc("none", "OK", base)];
        assert!(n.evaluate_at(&d1, &s, base).is_empty());

        let mut news = NewsSnapshot::default();
        news.upcoming_resets.push(UpcomingGlobalReset {
            id: "sig-codex".into(), provider: ProviderKind::Codex, author: "Tibo (@thsottiaux)".into(),
            summary: "Global reset tomorrow around 4pm PST".into(), url: None,
            target_at: Some(base + Duration::hours(10)), end_at: Some(base + Duration::hours(12)),
            announced_at: Some(base), confidence: 93, signal_type: "dated_commitment".into(),
        });
        let mut d2 = build_dashboard(&store, news.clone(), "ko");
        d2.service_status = vec![svc("minor", "Elevated errors", base + Duration::minutes(10))];
        let a2 = n.evaluate_at(&d2, &s, base + Duration::minutes(10));
        for k in ["공식 글로벌 리셋 예고", "소진 1순위 변경", "서비스 장애 감지"] { assert!(a2.iter().any(|(t, _)| t.contains(k))); }
        let mob = n.mobile.recent_alerts(32);
        assert!(mob.len() == 2 && !serde_json::to_string(&mob).unwrap().contains("Global reset tomorrow"));

        let mut d3 = build_dashboard(&store, news.clone(), "ko");
        d3.service_status = vec![svc("none", "OK", base + Duration::minutes(25))];
        assert!(n.evaluate_at(&d3, &s, base + Duration::minutes(25)).iter().any(|(t, _)| t.contains("서비스 정상 복구")));
        assert_eq!(n.mobile.recent_alerts(32), mob);
        assert!(n.evaluate_reset_timers_at(&store.accounts, &news.upcoming_resets, &AutoRedeemBankedSettings::default(), &HashSet::new(), &s, base + Duration::hours(8)).0.iter().any(|(t, _)| t.contains("2시간 뒤") && t.contains("공식 글로벌 리셋")));

        for (plan, ws, wid, rem, expect) in [("Max 5x", 18_000, "w1", 0.0, true), ("Ultra", 604_800, "seven_day", 0.0, true), ("Ultra", 604_800, "seven_day", 96.0, false)] {
            let n = Notifier::new();
            let mut acc = make_acc(rem, ws, if ws == 18_000 { "Session (5h)" } else { "Weekly (7d)" }, 3600);
            (acc.plan, acc.windows[0].id, acc.extra_credits_balance) = (Some(plan.into()), wid.into(), Some(50.0));
            if plan == "Ultra" { acc.windows.insert(0, QuotaWindow { id: "seven_day_sonnet".into(), label: "Sonnet".into(), remaining_percent: Some(0.0), used_percent: Some(100.0), ..acc.windows[0].clone() }); }
            let mut dash = build_dashboard(&PersistedStore { accounts: vec![acc], ..Default::default() }, NewsSnapshot::default(), "ko");
            n.evaluate_at(&dash, &s, base);
            dash.accounts[0].extra_credits_balance = Some(49.25);
            let ex: Vec<_> = n.evaluate_at(&dash, &s, base + Duration::minutes(5)).into_iter().filter(|(t, _)| t.contains("Extra Usage")).collect();
            assert_eq!(!ex.is_empty(), expect);
            if expect { assert!(ex[0].1.contains("-$0.75") && n.mobile.recent_alerts(8).len() == 1); }
        }

        for plan in ["Ultra", "Max 5x"] {
            let n = Notifier::new();
            let mut acc = make_acc(10.0, 18_000, "Session (5h)", 3600);
            acc.windows[0].id = "five_hour".into();
            let mut st = PersistedStore { accounts: vec![acc], ..Default::default() };
            let key = ("acc-1".into(), "five_hour".into());
            n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, base);
            let mut sess = st.accounts[0].windows.pop().unwrap();
            (st.accounts[0].windows, st.accounts[0].plan, st.accounts[0].last_error) = (make_acc(96.0, 604_800, "Weekly (7d)", 604_800).windows, Some(plan.into()), Some("err".into()));
            n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, base);
            assert_eq!(n.state.lock().unwrap().prev_session.get(&key), Some(&10.0));
            st.accounts[0].last_error = None;
            assert!(!n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, base).iter().any(|(t, _)| t.contains("복구")));
            assert!(!n.state.lock().unwrap().prev_session.contains_key(&key));
            sess.remaining_percent = Some(100.0);
            st.accounts[0].windows.push(sess);
            assert!(!n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, base).iter().any(|(t, _)| t.contains("복구")));
            assert_eq!(n.state.lock().unwrap().prev_session.get(&key), Some(&100.0));
        }
    }

    #[tokio::test]
    async fn immediate_official_resets_remote_filter_early_jump_and_coalesce() {
        let s = NotificationSettings::default();
        let base = DateTime::parse_from_rfc3339("2026-12-06T00:35:00Z").unwrap().with_timezone(&Utc);
        let n = Notifier::new();
        let news: NewsSnapshot = serde_json::from_value(serde_json::json!({
            "feed_items": [], "codex_forecast": {"prob_24h": 80},
            "upcoming_resets": [{"id": "u", "provider": "codex", "author": "f", "summary": "s", "end_at": base + Duration::days(1), "confidence": 90, "signal_type": "f"}]
        })).unwrap();
        assert_eq!(n.evaluate_at(&build_dashboard(&PersistedStore::default(), news, "ko"), &s, base).len(), 2);
        assert!(n.mobile.recent_alerts(32).is_empty());

        let n = Notifier::new();
        let mk_fi = |id: &str, src: &str, p: ProviderKind, t: &str, url: Option<&str>, at: &str, k: &str| NewsFeedItem {
            id: id.into(), source: src.into(), provider: Some(p), author: "A".into(), title: t.into(), text: t.into(),
            url: url.map(str::to_owned), published_at: Some(at.into()), kind: k.into(), is_reset_signal: true,
        };
        let mut n1 = NewsSnapshot {
            feed_items: vec![
                mk_fi("claudereset-gemini-2129336314948681895", "claude-resets.com", ProviderKind::Antigravity, "Resetting Gemini quota for everyone!", Some("https://x.com/_mohansolo/status/2129336314948681895"), "2026-12-05T22:05:13Z", "official"),
                mk_fi("geminireset-2127648858826223888", "geminireset.app", ProviderKind::Antigravity, "Resetting Gemini quota on AGY", Some("https://x.com/_mohansolo/status/2127648858826223888"), "2026-12-01T06:19:52Z", "official"),
                mk_fi("claudereset-claude-policy-1", "claude-resets.com", ProviderKind::Claude, "Policy reset", None, "2026-12-06T00:10:00Z", "policy"),
            ], ..Default::default()
        };
        let a1 = n.evaluate_at(&build_dashboard(&PersistedStore::default(), n1.clone(), "ko"), &s, base);
        assert!(a1.len() == 1 && a1[0].0.contains("Antigravity") && a1[0].0.contains("공식 글로벌 리셋 발동"));
        (n1.feed_items[0].id, n1.feed_items[0].source) = ("geminireset-2129336314948681895".into(), "geminireset.app".into());
        assert!(n.evaluate_at(&build_dashboard(&PersistedStore::default(), n1.clone(), "ko"), &s, base + Duration::minutes(10)).is_empty());
        n1.feed_items.insert(0, mk_fi("claudereset-codex-2129500000000000001", "claude-resets.com", ProviderKind::Codex, "Reset is done", Some("https://x.com/thsottiaux/status/2129500000000000001"), &(base - Duration::hours(10)).to_rfc3339(), "official"));
        let a3 = n.evaluate_at(&build_dashboard(&PersistedStore::default(), n1, "ko"), &s, base + Duration::minutes(20));
        assert!(a3.len() == 1 && a3[0].0.contains("Codex") && a3[0].0.contains("공식 글로벌 리셋 발동"));
        assert!(n.mobile.recent_alerts(32).is_empty());
        n.send_test().await.unwrap();
        assert_eq!(n.mobile.recent_alerts(32).len(), 1);

        let n = Notifier::new();
        let t0 = Utc::now();
        let mut agy = make_acc(42.0, 604_800, "Gemini Weekly (7d)", 72 * 3600);
        (agy.id, agy.provider, agy.windows[0].resets_at) = ("agy-1".into(), ProviderKind::Antigravity, Some(t0 + Duration::hours(72)));
        let mut cb = make_acc(30.0, 604_800, "Weekly (7d)", 48 * 3600);
        (cb.id, cb.provider, cb.windows[0].resets_at) = ("cb".into(), ProviderKind::Codex, Some(t0 + Duration::hours(48)));
        cb.api_banked_resets.push(banked("b1", Some(t0 + Duration::days(7)), None, None));
        let mut cs = make_acc(20.0, 604_800, "Weekly (7d)", 600);
        (cs.id, cs.windows[0].resets_at) = ("cs".into(), Some(t0 + Duration::minutes(10)));
        let mut st = PersistedStore { accounts: vec![agy, cb, cs], ..Default::default() };
        assert!(n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, t0).is_empty());
        let t2 = t0 + Duration::minutes(15);
        for acc in st.accounts.iter_mut().take(3) { acc.windows[0].remaining_percent = Some(100.0); }
        st.accounts[0].windows[0].resets_at = Some(t2 + Duration::days(7));
        st.accounts[1].api_banked_resets.clear();
        st.accounts[2].windows[0].resets_at = Some(t2 + Duration::days(7));
        let early: Vec<_> = n.evaluate_at(&build_dashboard(&st, NewsSnapshot::default(), "ko"), &s, t2).into_iter().filter(|(t, _)| t.contains("조기 주간 리셋 감지")).collect();
        assert!(early.len() == 1 && early[0].0.contains("Antigravity") && early[0].1.contains("42% → 100%"));

        let c = coalesce_alerts((1..=5).map(|i| (format!("T{i}"), format!("B{i}"))).collect());
        assert!(c.len() == 3 && c[2].0.contains("3건") && c[2].1.contains("T5"));
    }

    #[test]
    fn sign_in_preserves_renewal_and_countdown_cooldowns_across_timer_ticks() {
        let n = Notifier::new();
        let s = NotificationSettings { priority_change: false, perk_credit_expiry: false, reset_countdown_minutes: vec![5], ..Default::default() };
        let mut dash = sub_dash(ProviderKind::Codex, 3);
        dash.accounts[0].billing.auto_renew = true;
        let now = dash.generated_at;
        assert_eq!(n.evaluate_at(&dash, &s, now).len(), 1);
        let mut acc = make_acc(0.0, 18_000, "Session (5h)", 300);
        acc.provider = ProviderKind::Codex;
        acc.windows[0].resets_at = Some(now + Duration::minutes(5));
        let tick = |a: &AccountRecord| n.evaluate_reset_timers_at(std::slice::from_ref(a), &[], &Default::default(), &HashSet::new(), &s, now).0;
        assert_eq!(tick(&acc).len(), 1);
        n.move_account_cooldowns(&HashMap::from([(acc.id.clone(), "oauth".into())]));
        acc.id = "oauth".into();
        dash.accounts[0].id = acc.id.clone();
        assert!(tick(&acc).is_empty());
        assert!(n.evaluate_at(&dash, &s, now).is_empty());
        assert_eq!(n.mobile.recent_alerts(8).len(), 2);
        assert_eq!(n.evaluate_at(&dash, &s, now + Duration::hours(24)).len(), 1);
    }

    #[test]
    fn cooldown_merge_keeps_the_newest_timestamp_and_other_cards_with_a_shared_prefix() {
        let n = Notifier::new();
        let now = Utc::now();
        let earlier = now - Duration::hours(1);
        {
            let mut st = n.state.lock().unwrap();
            st.prune_deleted_accounts(&HashSet::from(["local", "local-2", "oauth"]));
            st.sent.insert("renewal-local-2027-01-01".into(), now);
            st.sent.insert("renewal-local-2-2027-01-01".into(), earlier);
            st.sent.insert("renewal-oauth-2027-01-01".into(), earlier);
        }
        n.move_account_cooldowns(&HashMap::from([("local".into(), "oauth".into())]));
        let mut st = n.state.lock().unwrap();
        st.prune_deleted_accounts(&HashSet::from(["local-2", "oauth"]));
        assert_eq!(st.sent.len(), 2);
        assert_eq!(st.sent["renewal-oauth-2027-01-01"], now);
        assert_eq!(st.sent["renewal-local-2-2027-01-01"], earlier);
    }

    #[test]
    fn prunes_stale_baseline_and_cooldown_keys_for_deleted_accounts() {
        let s = NotificationSettings::default();
        let n = Notifier::new();
        let now = Utc::now();
        let mut a1 = make_acc(10.0, 18_000, "Session (5h)", 3600);
        (a1.id, a1.extra_credits_balance) = ("acc-del".into(), Some(20.0));
        a1.windows.push(QuotaWindow { id: "w7".into(), label: "Weekly (7d)".into(), remaining_percent: Some(50.0), used_percent: Some(50.0), window_seconds: Some(604_800), resets_at: Some(now + Duration::days(3)), extra_note: None });
        let mut a2 = make_acc(50.0, 18_000, "Session (5h)", 3600);
        (a2.id, a2.extra_credits_balance) = ("acc-keep".into(), Some(15.0));

        let d1 = build_dashboard(&PersistedStore { accounts: vec![a1, a2.clone()], ..Default::default() }, NewsSnapshot::default(), "ko");
        n.evaluate_at(&d1, &s, now);
        {
            let mut st = n.state.lock().unwrap();
            st.sent.insert("recovery-acc-del::w1".into(), now);
            st.sent.insert("extra-credits-burn-acc-del".into(), now);
            st.sent.insert("countdown-acc-del-w1-1-5".into(), now);
            st.sent.insert("recovery-acc-keep::w1".into(), now);
            st.sent.insert("codex-prob-50".into(), now);
            st.prev_top_rec = Some(("acc-del".into(), 90.0));
        }

        // Delete acc-del; keep only acc-keep.
        let d2 = build_dashboard(&PersistedStore { accounts: vec![a2], ..Default::default() }, NewsSnapshot::default(), "ko");
        n.evaluate_at(&d2, &s, now + Duration::minutes(1));

        let st = n.state.lock().unwrap();
        assert!(!st.prev_session.keys().any(|(id, _)| id == "acc-del") && st.prev_session.keys().any(|(id, _)| id == "acc-keep"));
        assert!(!st.prev_weekly.keys().any(|k| k.starts_with("acc-del::")));
        assert!(!st.prev_banked_counts.contains_key("acc-del") && st.prev_banked_counts.contains_key("acc-keep"));
        assert!(!st.prev_extra_credits.contains_key("acc-del") && st.prev_extra_credits.contains_key("acc-keep"));
        assert_ne!(st.prev_top_rec.as_ref().map(|(id, _)| id.as_str()), Some("acc-del"));
        assert!(!st.sent.contains_key("recovery-acc-del::w1") && !st.sent.contains_key("extra-credits-burn-acc-del") && !st.sent.contains_key("countdown-acc-del-w1-1-5"));
        assert!(st.sent.contains_key("recovery-acc-keep::w1") && st.sent.contains_key("codex-prob-50"));
    }

    #[test]
    fn classify_notification_covers_quota_session_and_system() {
        assert_eq!(
            classify_notification("🚨 Codex 공식 글로벌 리셋 예고", "open_dashboard", None),
            NotificationCategory::Quota
        );
        assert_eq!(
            classify_notification("⏱️ 5h 타이머 자동 시동 · Claude", "open_dashboard", None),
            NotificationCategory::Quota
        );
        assert_eq!(
            classify_notification("✅ Codex 작업 완료 · nocap", "open_session_chat", None),
            NotificationCategory::Session
        );
        assert_eq!(
            classify_notification("🔐 승인 필요", "open_thread:abc-123", None),
            NotificationCategory::Session
        );
        assert_eq!(
            classify_notification("✅ 에이전트 작업 4건 완료", "open_sessions", None),
            NotificationCategory::Session
        );
        assert_eq!(
            classify_notification("nocap v1.9.0 available", "open_update", None),
            NotificationCategory::System
        );
        assert_eq!(
            classify_notification("⚠️ OpenAI 서비스 장애 감지", "open_dashboard", None),
            NotificationCategory::System
        );
        assert_eq!(
            classify_notification("nocap 알림 테스트", "open_dashboard", None),
            NotificationCategory::System
        );
        assert_eq!(classify_notification("Service", "open_account_switching", None), NotificationCategory::System);
        for title in ["⚡ Claude · Automatic account switching", "⚡ Claude · 계정 자동 전환", "⚡ Claude · 자동 페일오버"] {
            assert_eq!(classify_notification(title, "open_dashboard", None), NotificationCategory::System);
        }
        assert_eq!(
            classify_notification("⚡ Claude 0% 한도 소진 · 수동 전환 가능", "switch_account:claude:acc-2", None),
            NotificationCategory::System
        );
    }

    #[tokio::test]
    async fn notification_history_persists_reads_and_deletes_across_restarts() {
        let dir = std::env::temp_dir().join(format!("nocap-notif-hist-{}", uuid::Uuid::new_v4()));
        let path = dir.join("notification_history.json");
        let store = NotificationHistoryStore::load_at(path.clone());

        let t0 = Utc::now() - Duration::minutes(10);
        let mk = |id: &str, title: &str, action: &str, cat: NotificationCategory, mins: i64| {
            NotificationHistoryItem {
                id: id.into(),
                title: title.into(),
                body: format!("body-{id}"),
                action: action.into(),
                category: cat,
                created_at: t0 + Duration::minutes(mins),
                read: false,
                session_target: None,
            }
        };

        store.record(mk("n1", "Quota reset", "open_dashboard", NotificationCategory::Quota, 1));
        store.record(mk("n2", "Session done", "open_thread:t1", NotificationCategory::Session, 2));
        store.record(mk("n3", "Service outage", "open_dashboard", NotificationCategory::System, 3));
        store.record(mk("n4", "5h recovery", "open_dashboard", NotificationCategory::Quota, 4));
        assert!(store.generation() >= 4);

        let listed = store.list(None, 50);
        assert_eq!(listed.total, 4);
        assert_eq!(listed.unread_count, 4);
        assert_eq!(
            listed.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["n4", "n3", "n2", "n1"]
        );
        assert_eq!(listed.category_counts.quota, 2);
        assert_eq!(listed.category_counts.session, 1);
        assert_eq!(listed.category_counts.system, 1);

        let only_quota = store.list(Some(NotificationCategory::Quota), 50);
        assert_eq!(only_quota.items.len(), 2);
        assert_eq!(only_quota.total, 4);

        let gen_before_read = store.generation();
        let (updated, unread) = store.mark_read(Some("n4"), false).await.unwrap();
        assert_eq!(updated, 1);
        assert_eq!(unread, 3);
        assert!(store.generation() > gen_before_read);

        let del = store.delete_one("n3").await.unwrap().expect("n3 existed");
        assert_eq!(del.0, 3);
        assert_eq!(del.1, 2);
        assert_eq!(del.2.system, 0);
        assert!(store.delete_one("missing").await.unwrap().is_none());

        let reloaded = NotificationHistoryStore::load_at(path.clone());
        let after_reload = reloaded.list(None, 50);
        assert_eq!(
            after_reload.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["n4", "n2", "n1"]
        );
        assert!(after_reload.items[0].read);
        assert_eq!(after_reload.unread_count, 2);

        let (all_updated, unread_after) = reloaded.mark_read(None, true).await.unwrap();
        assert_eq!(all_updated, 2);
        assert_eq!(unread_after, 0);

        let (batch_del, total_after_batch, _, _) = reloaded
            .delete_many(&["n2".into(), "nonexistent".into()])
            .await
            .unwrap();
        assert_eq!(batch_del, 1);
        assert_eq!(total_after_batch, 2);

        let (cat_del, total_after_cat, _, _) = reloaded
            .clear(Some(NotificationCategory::Quota))
            .await
            .unwrap();
        assert_eq!(cat_del, 2);
        assert_eq!(total_after_cat, 0);

        let reloaded_empty = NotificationHistoryStore::load_at(path.clone());
        assert_eq!(reloaded_empty.list(None, 50).total, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notification_history_enforces_ring_limit_and_recovers_corrupt_file() {
        let store = NotificationHistoryStore::in_memory();
        for idx in 0..(NOTIFICATION_HISTORY_LIMIT + 25) {
            store.record(NotificationHistoryItem {
                id: format!("id-{idx}"),
                title: format!("Title {idx}"),
                body: "body".into(),
                action: "open_dashboard".into(),
                category: NotificationCategory::Quota,
                created_at: Utc::now(),
                read: false,
                session_target: None,
            });
        }
        let res = store.list(None, NOTIFICATION_HISTORY_LIMIT + 10);
        assert_eq!(res.total, NOTIFICATION_HISTORY_LIMIT);
        assert_eq!(res.items.first().unwrap().id, format!("id-{}", NOTIFICATION_HISTORY_LIMIT + 24));
        assert_eq!(res.items.last().unwrap().id, "id-25");

        let dir = std::env::temp_dir().join(format!("nocap-notif-corrupt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notification_history.json");
        std::fs::write(&path, "{ not valid json").unwrap();
        let recovered = NotificationHistoryStore::load_at(path);
        assert_eq!(recovered.list(None, 10).total, 0);
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt."))
            .collect();
        assert_eq!(backups.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn notification_history_skips_malformed_item_and_serializes_concurrent_writes() {
        let dir = std::env::temp_dir().join(format!("nocap-notif-resilient-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notification_history.json");

        // One malformed entry alongside a valid entry: valid item must survive.
        let valid_item = NotificationHistoryItem {
            id: "good-1".into(),
            title: "Valid alert".into(),
            body: "Still readable".into(),
            action: "open_dashboard".into(),
            category: NotificationCategory::Quota,
            created_at: Utc::now(),
            read: false,
            session_target: None,
        };
        let raw = serde_json::json!({
            "items": [
                valid_item,
                { "id": "bad-1", "title": "Future enum", "category": "unknown_future_cat" }
            ]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
        let store = Arc::new(NotificationHistoryStore::load_at(path.clone()));
        let listed = store.list(None, 20);
        assert_eq!(listed.total, 1);
        assert_eq!(listed.items[0].id, "good-1");

        // Concurrent record() burst + clear(): disk state must match final in-memory state (never resurrect cleared items).
        let mut handles = Vec::new();
        for idx in 0..20 {
            let st = Arc::clone(&store);
            handles.push(tokio::spawn(async move {
                st.record(NotificationHistoryItem {
                    id: format!("conc-{idx}"),
                    title: format!("Burst {idx}"),
                    body: "b".into(),
                    action: "open_dashboard".into(),
                    category: NotificationCategory::Quota,
                    created_at: Utc::now(),
                    read: false,
                    session_target: None,
                });
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        store.clear(None).await.unwrap();
        // Wait briefly for any queued record spawn_blocking tasks to run and verify gate rejected stale seqs.
        tokio::time::sleep(StdDuration::from_millis(80)).await;
        let reloaded = NotificationHistoryStore::load_at(path.clone());
        assert_eq!(reloaded.list(None, 50).total, 0, "Cleared history must never be resurrected by earlier record snapshots");

        // Verify load_failed guard refuses unguarded overwrite when unreadable path cannot be backed up.
        let unreadable_dir = dir.join("unreadable-dir");
        std::fs::create_dir_all(&unreadable_dir).unwrap();
        // Passing a directory path causes read_to_string to fail (EISDIR) -> load_failed = true
        let failed_store = NotificationHistoryStore::load_at(unreadable_dir.clone());
        failed_store.record(NotificationHistoryItem {
            id: "x".into(),
            title: "t".into(),
            body: "b".into(),
            action: "open_dashboard".into(),
            category: NotificationCategory::System,
            created_at: Utc::now(),
            read: false,
            session_target: None,
        });
        assert!(failed_store.mark_read(Some("x"), false).await.is_err());
        // Rollback must restore read=false on persist error
        assert_eq!(failed_store.unread_count(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_tmp_sweep_removes_only_old_foreign_orphans() {
        let dir = std::env::temp_dir().join(format!("nocap-notif-sweep-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notification_history.json");
        let now = std::time::SystemTime::now();
        let old = now - HISTORY_TMP_ORPHAN_AGE - StdDuration::from_secs(60);
        let create = |name: &str, modified: std::time::SystemTime| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_modified(modified).unwrap();
        };
        let own_pid = std::process::id();
        let foreign_pid = own_pid.wrapping_add(1);
        let id = uuid::Uuid::new_v4().simple();
        let fresh_id = uuid::Uuid::new_v4().simple();

        let orphan = format!("notification_history.json.{foreign_pid}.{id}.tmp");
        let fresh = format!("notification_history.json.{foreign_pid}.{fresh_id}.tmp");
        let kept_old = [
            format!("notification_history.json.{own_pid}.{id}.tmp"),
            format!("notification_history.json.{foreign_pid}.not-a-uuid.tmp"),
            format!("store.json.{foreign_pid}.{id}.tmp"),
            "notification_history.json.corrupt.1700000000.bak".to_owned(),
        ];
        create(&fresh, now);
        for name in &kept_old {
            create(name, old);
        }

        create(&orphan, old);
        assert_eq!(sweep_stale_history_tmp(&path, HISTORY_TMP_ORPHAN_AGE), 1);
        assert!(!dir.join(&orphan).exists());

        // Loading the store runs the same sweep.
        create(&orphan, old);
        let _store = NotificationHistoryStore::load_at(path);
        assert!(!dir.join(&orphan).exists());

        for name in kept_old.iter().chain([&fresh]) {
            assert!(dir.join(name).exists(), "{name} must be kept");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_tmp_sweep_skips_directories_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("nocap-notif-sweep-{}", uuid::Uuid::new_v4()));
        let path = dir.join("notification_history.json");
        let foreign_pid = std::process::id().wrapping_add(1);
        let tmp_path = || {
            let id = uuid::Uuid::new_v4().simple();
            dir.join(format!("notification_history.json.{foreign_pid}.{id}.tmp"))
        };
        let subdir = tmp_path();
        std::fs::create_dir_all(&subdir).unwrap();
        #[cfg(unix)]
        let (target, link) = (dir.join("target.json"), tmp_path());
        #[cfg(unix)]
        {
            std::fs::write(&target, "keep me").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
        }

        assert_eq!(sweep_stale_history_tmp(&path, StdDuration::ZERO), 0);
        assert!(subdir.is_dir());
        #[cfg(unix)]
        {
            assert!(link.is_symlink());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn send_test_bypasses_burst_dedup_and_records_each_click() {
        let store = Arc::new(NotificationHistoryStore::in_memory());
        let prev = history_sink().lock().unwrap().replace(Arc::clone(&store));
        let notifier = Notifier::new();
        notifier.send_test().await.unwrap();
        notifier.send_test().await.unwrap();
        *history_sink().lock().unwrap() = prev;
        let listed = store.list(None, 10);
        assert_eq!(listed.total, 2, "Repeated test alerts within 5s should both record");
        assert!(listed.items.iter().all(|i| i.category == NotificationCategory::System));
    }
}
