pub mod api;
pub mod gate;
pub mod models;
pub mod runner;
pub mod scheduler;
pub mod templates;

#[allow(unused_imports)]
pub use models::*;
#[allow(unused_imports)]
pub use runner::RunnerBins;
#[allow(unused_imports)]
pub use scheduler::spawn_scheduler;

use chrono::{DateTime, Utc};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, RwLock as StdRwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, watch};
use uuid::Uuid;

use crate::models::{AccountRecord, PersistedStore, ProviderKind};

const BOTS_FILENAME: &str = "bots.json";
const BOT_RUNS_FILENAME: &str = "bot_runs.json";
const MAX_NEEDS_YOU_HISTORY: usize = 200;

struct ManagerState {
    bots_file: PersistedBotsFile,
    runs_file: PersistedBotRunsFile,
}

struct BotManagerInner {
    bots_path: PathBuf,
    runs_path: PathBuf,
    host: Arc<dyn BotHost>,
    state: AsyncMutex<ManagerState>,
    bins: StdRwLock<RunnerBins>,
    global_sem: Arc<Semaphore>,
    bot_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    resolving_items: StdMutex<HashSet<String>>,
    active_runs: AtomicUsize,
    pending_needs_you: AtomicUsize,
    generation: AtomicU64,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
}

#[derive(Clone)]
pub struct BotManager {
    inner: Arc<BotManagerInner>,
}

struct ActiveRunGuard {
    inner: Arc<BotManagerInner>,
}

impl ActiveRunGuard {
    fn acquire(inner: Arc<BotManagerInner>) -> Self {
        inner.active_runs.fetch_add(1, Ordering::AcqRel);
        inner.bump_generation();
        Self { inner }
    }
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.inner.active_runs.fetch_sub(1, Ordering::AcqRel);
        self.inner.bump_generation();
    }
}

struct ResolvingItemGuard {
    inner: Arc<BotManagerInner>,
    item_id: String,
}

impl ResolvingItemGuard {
    fn try_acquire(inner: &Arc<BotManagerInner>, item_id: &str) -> Result<Self, BotError> {
        let mut set = inner
            .resolving_items
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(item_id.to_owned()) {
            return Err(BotError::Conflict(
                "needs_you response already in progress".to_owned(),
            ));
        }
        Ok(Self {
            inner: Arc::clone(inner),
            item_id: item_id.to_owned(),
        })
    }
}

impl Drop for ResolvingItemGuard {
    fn drop(&mut self) {
        self.inner
            .resolving_items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.item_id);
    }
}

impl BotManagerInner {
    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn bot_lock_for(&self, bot_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.bot_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(bot_id.to_owned())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    fn remove_bot_lock(&self, bot_id: &str) {
        self.bot_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(bot_id);
    }

    fn refresh_pending_counter(&self, needs_you: &[NeedsYouItem]) -> usize {
        let pending = count_pending_needs_you(needs_you);
        self.pending_needs_you.store(pending, Ordering::Release);
        pending
    }
}

impl BotManager {
    pub fn load(data_dir: PathBuf, host: Arc<dyn BotHost>) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        let bots_path = data_dir.join(BOTS_FILENAME);
        let runs_path = data_dir.join(BOT_RUNS_FILENAME);

        let (mut bots_file, bots_load_failed) = load_json_with_backup::<PersistedBotsFile>(&bots_path, "bots.json");
        let (mut runs_file, runs_load_failed) = load_json_with_backup::<PersistedBotRunsFile>(&runs_path, "bot_runs.json");

        let mut bots_dirty = false;
        if bots_file.schema_version != BOTS_SCHEMA_VERSION {
            bots_file.schema_version = BOTS_SCHEMA_VERSION;
            if bots_path.exists() {
                bots_dirty = true;
            }
        }
        if runs_file.schema_version != BOTS_SCHEMA_VERSION {
            runs_file.schema_version = BOTS_SCHEMA_VERSION;
        }

        let now = Utc::now();
        let mut known_ids = HashSet::with_capacity(bots_file.bots.len());
        let mut bot_locks = HashMap::with_capacity(bots_file.bots.len());

        for spec in &mut bots_file.bots {
            *spec = spec.clone().normalized();
            known_ids.insert(spec.id.clone());
            bot_locks.insert(spec.id.clone(), Arc::new(AsyncMutex::new(())));
        }

        let before_rt_len = bots_file.runtime.len();
        bots_file.runtime.retain(|id, _| known_ids.contains(id));
        if bots_file.runtime.len() != before_rt_len {
            bots_dirty = true;
        }

        let pending_by_bot = count_pending_needs_you_by_bot(&bots_file.needs_you);
        for spec in &bots_file.bots {
            let pending_for_bot = pending_by_bot.get(&spec.id).copied().unwrap_or(0);
            let rt = bots_file.runtime.entry(spec.id.clone()).or_default();
            if rt.active_run_id.take().is_some() || rt.status == BotStatus::Running {
                rt.status = idle_or_needs_you_status(spec.enabled, pending_for_bot);
                bots_dirty = true;
            } else if !spec.enabled && rt.status != BotStatus::Paused {
                rt.status = BotStatus::Paused;
                rt.next_run_at = None;
                bots_dirty = true;
            }
            if spec.enabled
                && rt.next_run_at.is_none()
                && let Ok(Some(next)) = scheduler::compute_next_run(&spec.schedule, now)
            {
                rt.next_run_at = Some(next);
                bots_dirty = true;
            }
        }

        let before_runs_len = runs_file.runs.len();
        enforce_run_retention(&mut runs_file.runs);
        let runs_dirty = runs_file.runs.len() != before_runs_len;

        if bots_dirty && !bots_load_failed && bots_path.exists() {
            let _ = crate::store::write_json_atomic_0600(&bots_path, &bots_file);
        }
        if runs_dirty && !runs_load_failed && runs_path.exists() {
            let _ = crate::store::write_json_atomic_0600(&runs_path, &runs_file);
        }

        let initial_pending = count_pending_needs_you(&bots_file.needs_you);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        Self {
            inner: Arc::new(BotManagerInner {
                bots_path,
                runs_path,
                host,
                state: AsyncMutex::new(ManagerState {
                    bots_file,
                    runs_file,
                }),
                bins: StdRwLock::new(RunnerBins::default()),
                global_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_BOT_RUNS)),
                bot_locks: StdMutex::new(bot_locks),
                resolving_items: StdMutex::new(HashSet::new()),
                active_runs: AtomicUsize::new(0),
                pending_needs_you: AtomicUsize::new(initial_pending),
                generation: AtomicU64::new(1),
                cancel_tx,
                cancel_rx,
            }),
        }
    }

    #[allow(dead_code)]
    pub fn with_bins(self, bins: RunnerBins) -> Self {
        *self.inner.bins.write().unwrap_or_else(|e| e.into_inner()) = bins;
        self
    }

    pub fn active_run_count(&self) -> usize {
        self.inner.active_runs.load(Ordering::Acquire)
    }

    pub fn pending_needs_you_count_sync(&self) -> usize {
        self.inner.pending_needs_you.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    pub fn cancel_receiver(&self) -> watch::Receiver<bool> {
        self.inner.cancel_rx.clone()
    }

    pub fn shutdown(&self) {
        let _ = self.inner.cancel_tx.send(true);
    }

    pub async fn list_bots(&self) -> BotsListResponse {
        let guard = self.inner.state.lock().await;
        let now = Utc::now();
        let pending_by_bot = count_pending_needs_you_by_bot(&guard.bots_file.needs_you);
        let pending_total = count_pending_needs_you(&guard.bots_file.needs_you);
        let mut bots = Vec::with_capacity(guard.bots_file.bots.len());
        for spec in &guard.bots_file.bots {
            let mut rt = guard
                .bots_file
                .runtime
                .get(&spec.id)
                .cloned()
                .unwrap_or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            let pending_cnt = pending_by_bot.get(&spec.id).copied().unwrap_or(0);
            bots.push(rt.to_view(spec.clone(), pending_cnt));
        }
        BotsListResponse {
            bots,
            active_run_count: self.active_run_count(),
            pending_needs_you_count: pending_total,
        }
    }

    pub async fn get_bot(&self, id: &str) -> Result<BotView, BotError> {
        let guard = self.inner.state.lock().await;
        let spec = guard
            .bots_file
            .bots
            .iter()
            .find(|b| b.id == id)
            .ok_or(BotError::NotFound)?;
        let now = Utc::now();
        let mut rt = guard
            .bots_file
            .runtime
            .get(&spec.id)
            .cloned()
            .unwrap_or_default();
        rt.reset_daily_if_needed(&spec.schedule.timezone, now);
        let pending_cnt = count_pending_for_bot(&guard.bots_file.needs_you, &spec.id);
        Ok(rt.to_view(spec.clone(), pending_cnt))
    }

    pub async fn create_bot(&self, req: CreateBotRequest) -> Result<BotView, BotError> {
        let now = Utc::now();
        let raw_spec = spec_from_create_request(Uuid::new_v4().to_string(), req, now);
        let spec = validate_and_normalize_spec(raw_spec)?;
        let next_run_at = if spec.enabled {
            scheduler::compute_next_run(&spec.schedule, now).map_err(BotError::Validation)?
        } else {
            None
        };
        let rt = BotRuntimeState {
            status: if spec.enabled {
                BotStatus::Idle
            } else {
                BotStatus::Paused
            },
            next_run_at,
            day_bucket: Some(local_day_bucket(&spec.schedule.timezone, now)),
            ..Default::default()
        };

        let mut guard = self.inner.state.lock().await;
        let mut staged = guard.bots_file.clone();
        staged.schema_version = BOTS_SCHEMA_VERSION;
        staged.bots.push(spec.clone());
        staged.runtime.insert(spec.id.clone(), rt.clone());
        persist_bots_atomic(&self.inner.bots_path, &staged).await?;
        guard.bots_file = staged;
        let _ = self.inner.bot_lock_for(&spec.id);
        self.inner.bump_generation();
        Ok(rt.to_view(spec, 0))
    }

    pub async fn update_bot(&self, id: &str, req: UpdateBotRequest) -> Result<BotView, BotError> {
        let mut guard = self.inner.state.lock().await;
        let idx = guard
            .bots_file
            .bots
            .iter()
            .position(|b| b.id == id)
            .ok_or(BotError::NotFound)?;

        let prev = &guard.bots_file.bots[idx];
        let was_enabled = prev.enabled;
        let schedule_patched = req.schedule.is_some();

        let mut updated = prev.clone();
        if let Some(name) = req.name {
            updated.name = name;
        }
        if let Some(description) = req.description {
            updated.description = description;
        }
        if let Some(enabled) = req.enabled {
            updated.enabled = enabled;
        }
        if let Some(provider) = req.provider {
            updated.provider = provider;
        }
        if let Some(account_id) = req.account_id {
            updated.account_id = account_id;
        }
        if let Some(model) = req.model {
            updated.model = model;
        }
        if let Some(cwd) = req.cwd {
            updated.cwd = cwd;
        }
        if let Some(prompt) = req.prompt {
            updated.prompt = prompt;
        }
        if let Some(permission_mode) = req.permission_mode {
            updated.permission_mode = permission_mode;
        }
        if let Some(schedule) = req.schedule {
            updated.schedule = schedule;
        }
        if let Some(gate) = req.gate {
            updated.gate = gate;
        }
        if let Some(timeout_secs) = req.timeout_secs {
            updated.timeout_secs = timeout_secs;
        }
        if let Some(max_output_bytes) = req.max_output_bytes {
            updated.max_output_bytes = max_output_bytes;
        }
        if let Some(notify_on_success) = req.notify_on_success {
            updated.notify_on_success = notify_on_success;
        }
        if let Some(notify_on_needs_you) = req.notify_on_needs_you {
            updated.notify_on_needs_you = notify_on_needs_you;
        }

        let now = Utc::now();
        updated.updated_at = now;
        let spec = validate_and_normalize_spec(updated)?;
        let schedule_changed = schedule_patched || spec.schedule != prev.schedule;

        let pending_cnt = count_pending_for_bot(&guard.bots_file.needs_you, &spec.id);
        let mut rt = guard
            .bots_file
            .runtime
            .get(&spec.id)
            .cloned()
            .unwrap_or_default();
        rt.reset_daily_if_needed(&spec.schedule.timezone, now);

        if !spec.enabled {
            rt.next_run_at = None;
            if rt.active_run_id.is_none() {
                rt.status = BotStatus::Paused;
            }
        } else {
            if !was_enabled || schedule_changed || rt.next_run_at.is_none() {
                rt.next_run_at =
                    scheduler::compute_next_run(&spec.schedule, now).map_err(BotError::Validation)?;
            }
            if !was_enabled {
                rt.consecutive_failures = 0;
                rt.backoff_until = None;
                rt.last_gate_denial = None;
                if rt.active_run_id.is_none() {
                    rt.status = idle_or_needs_you_status(true, pending_cnt);
                }
            }
        }

        let mut staged = guard.bots_file.clone();
        staged.schema_version = BOTS_SCHEMA_VERSION;
        staged.bots[idx] = spec.clone();
        staged.runtime.insert(spec.id.clone(), rt.clone());
        persist_bots_atomic(&self.inner.bots_path, &staged).await?;
        guard.bots_file = staged;
        self.inner.bump_generation();
        Ok(rt.to_view(spec, pending_cnt))
    }

    pub async fn delete_bot(&self, id: &str) -> Result<(), BotError> {
        let mut guard = self.inner.state.lock().await;
        let idx = guard
            .bots_file
            .bots
            .iter()
            .position(|b| b.id == id)
            .ok_or(BotError::NotFound)?;

        if guard
            .bots_file
            .runtime
            .get(id)
            .is_some_and(|rt| rt.active_run_id.is_some())
        {
            return Err(BotError::Conflict(
                "cannot delete bot while a run is active".to_owned(),
            ));
        }

        let mut staged_bots = guard.bots_file.clone();
        staged_bots.schema_version = BOTS_SCHEMA_VERSION;
        staged_bots.bots.remove(idx);
        staged_bots.runtime.remove(id);
        staged_bots.needs_you.retain(|item| item.bot_id != id);
        persist_bots_atomic(&self.inner.bots_path, &staged_bots).await?;

        let had_runs = guard.runs_file.runs.iter().any(|r| r.bot_id == id);
        if had_runs {
            let mut staged_runs = guard.runs_file.clone();
            staged_runs.schema_version = BOTS_SCHEMA_VERSION;
            staged_runs.runs.retain(|r| r.bot_id != id);
            persist_runs_atomic(&self.inner.runs_path, &staged_runs).await?;
            guard.runs_file = staged_runs;
        }

        guard.bots_file = staged_bots;
        self.inner
            .refresh_pending_counter(&guard.bots_file.needs_you);
        self.inner.remove_bot_lock(id);
        self.inner.bump_generation();
        Ok(())
    }

    pub async fn list_runs(&self, bot_id: &str, limit: usize) -> Result<BotRunsResponse, BotError> {
        let guard = self.inner.state.lock().await;
        if !guard.bots_file.bots.iter().any(|b| b.id == bot_id) {
            return Err(BotError::NotFound);
        }
        let capped = if limit == 0 {
            20
        } else {
            limit.min(MAX_RUN_HISTORY_PER_BOT)
        };
        let mut total = 0usize;
        let mut runs = Vec::new();
        for run in guard.runs_file.runs.iter().filter(|r| r.bot_id == bot_id) {
            total += 1;
            if runs.len() < capped {
                runs.push(run.clone());
            }
        }
        Ok(BotRunsResponse {
            bot_id: bot_id.to_owned(),
            runs,
            total,
        })
    }

    pub async fn list_needs_you(&self, include_resolved: bool) -> NeedsYouListResponse {
        let guard = self.inner.state.lock().await;
        let pending_count = count_pending_needs_you(&guard.bots_file.needs_you);
        let items = if include_resolved {
            guard.bots_file.needs_you.clone()
        } else {
            guard
                .bots_file
                .needs_you
                .iter()
                .filter(|item| item.status == NeedsYouStatus::Pending)
                .cloned()
                .collect()
        };
        NeedsYouListResponse {
            items,
            pending_count,
        }
    }

    pub async fn respond_needs_you(
        &self,
        item_id: &str,
        req: RespondNeedsYouRequest,
    ) -> Result<RespondNeedsYouResponse, BotError> {
        let action_id = req.action_id.trim().to_owned();
        if action_id.is_empty() {
            return Err(BotError::Validation("action_id must not be empty".to_owned()));
        }

        let _item_guard = ResolvingItemGuard::try_acquire(&self.inner, item_id)?;

        let snapshot_item = {
            let guard = self.inner.state.lock().await;
            let item = guard
                .bots_file
                .needs_you
                .iter()
                .find(|i| i.id == item_id)
                .ok_or(BotError::NotFound)?;
            if item.status != NeedsYouStatus::Pending {
                return Err(BotError::Conflict(
                    "needs_you item is no longer pending".to_owned(),
                ));
            }
            item.clone()
        };

        let is_known_builtin = matches!(
            action_id.as_str(),
            "merge_worktree" | "discard_worktree" | "acknowledge" | "dismiss" | "snooze_4h"
        );
        let is_suggested = snapshot_item
            .suggested_actions
            .iter()
            .any(|a| a.id == action_id);
        if !is_known_builtin && !is_suggested {
            return Err(BotError::Validation(format!(
                "unsupported needs_you action_id: {action_id}"
            )));
        }

        let clean_note = req
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| crate::vault::redact_secrets_in_text(s).0);

        let (next_status, message, snooze_delta) = match action_id.as_str() {
            "merge_worktree" => {
                let wt_path = snapshot_item
                    .worktree_path
                    .clone()
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        BotError::Validation(
                            "needs_you item has no worktree_path to merge".to_owned(),
                        )
                    })?;
                let merge_res = tokio::task::spawn_blocking(move || {
                    let outcome =
                        crate::harness::worktree::merge_worktree_into_base(Path::new(&wt_path), None)?;
                    let _ = crate::harness::worktree::remove_worktree(&wt_path);
                    Ok::<String, String>(outcome.message)
                })
                .await
                .map_err(|e| BotError::Internal(format!("worktree merge task failed: {e}")))?;

                match merge_res {
                    Ok(msg) => (
                        NeedsYouStatus::Resolved,
                        Some(crate::vault::redact_secrets_in_text(&msg).0),
                        None,
                    ),
                    Err(err) => {
                        let safe_err = crate::vault::redact_secrets_in_text(&err).0;
                        return Err(BotError::Conflict(safe_err));
                    }
                }
            }
            "discard_worktree" => {
                let msg = if let Some(wt_path) = snapshot_item
                    .worktree_path
                    .clone()
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty())
                {
                    let remove_res = tokio::task::spawn_blocking(move || {
                        crate::harness::worktree::remove_worktree(&wt_path)
                    })
                    .await
                    .map_err(|e| BotError::Internal(format!("worktree remove task failed: {e}")))?;

                    match remove_res {
                        Ok(()) => "Worktree discarded and removed.".to_owned(),
                        Err(e) if e == "worktree_not_found" => {
                            "Worktree already absent; item marked discarded.".to_owned()
                        }
                        Err(e) => {
                            let safe_err = crate::vault::redact_secrets_in_text(&e).0;
                            return Err(BotError::Conflict(format!(
                                "failed to discard worktree: {safe_err}"
                            )));
                        }
                    }
                } else {
                    "Discarded.".to_owned()
                };
                (NeedsYouStatus::Resolved, Some(msg), None)
            }
            "dismiss" => (
                NeedsYouStatus::Dismissed,
                Some("Dismissed.".to_owned()),
                None,
            ),
            "snooze_4h" => (
                NeedsYouStatus::Pending,
                Some("Snoozed by 4 hours.".to_owned()),
                Some(chrono::Duration::hours(4)),
            ),
            _ => (
                NeedsYouStatus::Resolved,
                Some("Acknowledged.".to_owned()),
                None,
            ),
        };

        let now = Utc::now();
        let mut guard = self.inner.state.lock().await;
        let mut staged = guard.bots_file.clone();
        staged.schema_version = BOTS_SCHEMA_VERSION;
        let item = staged
            .needs_you
            .iter_mut()
            .find(|i| i.id == item_id)
            .ok_or(BotError::NotFound)?;
        if item.status != NeedsYouStatus::Pending {
            return Err(BotError::Conflict(
                "needs_you item is no longer pending".to_owned(),
            ));
        }

        if let Some(delta) = snooze_delta {
            let base = item.expires_at.filter(|&exp| exp > now).unwrap_or(now);
            item.expires_at = Some(base + delta);
            if clean_note.is_some() {
                item.note = clean_note;
            }
        } else {
            item.status = next_status;
            item.resolved_at = Some(now);
            item.resolved_action = Some(action_id);
            if clean_note.is_some() {
                item.note = clean_note;
            }
        }
        let bot_id = item.bot_id.clone();
        let updated_item = item.clone();

        sync_bot_needs_you_status(&mut staged, &bot_id);
        persist_bots_atomic(&self.inner.bots_path, &staged).await?;
        guard.bots_file = staged;
        self.inner
            .refresh_pending_counter(&guard.bots_file.needs_you);
        self.inner.bump_generation();

        Ok(RespondNeedsYouResponse {
            ok: true,
            item: updated_item,
            message,
        })
    }

    pub async fn expire_needs_you(&self, now: DateTime<Utc>) -> usize {
        let mut guard = self.inner.state.lock().await;
        let has_expirable = guard.bots_file.needs_you.iter().any(|item| {
            item.status == NeedsYouStatus::Pending
                && item.expires_at.is_some_and(|exp| exp <= now)
        });
        let needs_history_prune = guard.bots_file.needs_you.len() > MAX_NEEDS_YOU_HISTORY;
        if !has_expirable && !needs_history_prune {
            return 0;
        }

        let mut staged = guard.bots_file.clone();
        staged.schema_version = BOTS_SCHEMA_VERSION;
        let mut expired_count = 0usize;
        let mut affected_bots = HashSet::new();

        for item in &mut staged.needs_you {
            if item.status == NeedsYouStatus::Pending
                && item.expires_at.is_some_and(|exp| exp <= now)
            {
                item.status = NeedsYouStatus::Expired;
                item.resolved_at = Some(now);
                item.resolved_action = Some("expired".to_owned());
                affected_bots.insert(item.bot_id.clone());
                expired_count += 1;
            }
        }

        for bot_id in affected_bots {
            sync_bot_needs_you_status(&mut staged, &bot_id);
        }
        prune_needs_you_history(&mut staged.needs_you);

        if persist_bots_atomic(&self.inner.bots_path, &staged)
            .await
            .is_ok()
        {
            guard.bots_file = staged;
            self.inner
                .refresh_pending_counter(&guard.bots_file.needs_you);
            self.inner.bump_generation();
            expired_count
        } else {
            0
        }
    }

    pub async fn dry_run(&self, id: &str) -> Result<DryRunResponse, BotError> {
        let now = Utc::now();
        let (spec, rt) = {
            let guard = self.inner.state.lock().await;
            let spec = guard
                .bots_file
                .bots
                .iter()
                .find(|b| b.id == id)
                .cloned()
                .ok_or(BotError::NotFound)?;
            let mut rt = guard
                .bots_file
                .runtime
                .get(&spec.id)
                .cloned()
                .unwrap_or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            (spec, rt)
        };

        self.evaluate_dry_run_for_spec(&spec, &rt, now).await
    }

    pub async fn dry_run_draft(&self, req: CreateBotRequest) -> Result<DryRunResponse, BotError> {
        let now = Utc::now();
        let raw = spec_from_create_request("draft".to_owned(), req, now);
        validate_schedule(&raw.schedule)?;
        let spec = raw.normalized();
        let rt = BotRuntimeState::default();
        self.evaluate_dry_run_for_spec(&spec, &rt, now).await
    }

    async fn evaluate_dry_run_for_spec(
        &self,
        spec: &BotSpec,
        rt: &BotRuntimeState,
        now: DateTime<Utc>,
    ) -> Result<DryRunResponse, BotError> {
        let store = self.inner.host.store_snapshot().await;
        let api_credits = self.inner.host.api_credit_summaries(now).await;
        let ctx = gate::GateContext {
            store: &store,
            api_credits: &api_credits,
            now,
            runs_today: rt.runs_today,
            spend_today_usd: rt.spend_today_usd,
            is_running: rt.active_run_id.is_some(),
            backoff_until: rt.backoff_until,
            bypass_schedule_checks: false,
        };
        let gate_decision = gate::evaluate_gate(spec, &ctx);
        let next_scheduled_runs = preview_next_scheduled_runs(&spec.schedule, now, 5)?;
        Ok(DryRunResponse {
            gate: gate_decision,
            next_scheduled_runs,
        })
    }

    pub async fn dispatch_run(
        &self,
        id: &str,
        trigger: BotRunTrigger,
        bypass_schedule: bool,
        bypass_gate: bool,
    ) -> Result<DispatchRunOutcome, BotError> {
        if *self.inner.cancel_rx.borrow() {
            return Err(BotError::Conflict(
                "bot manager is shutting down".to_owned(),
            ));
        }

        let now = Utc::now();
        let (spec_snapshot, rt_snapshot, bot_lock) = {
            let guard = self.inner.state.lock().await;
            let spec = guard
                .bots_file
                .bots
                .iter()
                .find(|b| b.id == id)
                .cloned()
                .ok_or(BotError::NotFound)?;
            let mut rt = guard
                .bots_file
                .runtime
                .get(&spec.id)
                .cloned()
                .unwrap_or_default();
            if rt.active_run_id.is_some() {
                return Ok(DispatchRunOutcome::AlreadyRunning {
                    active_run_id: rt.active_run_id,
                });
            }
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            (spec, rt, self.inner.bot_lock_for(id))
        };

        let Ok(bot_guard) = bot_lock.try_lock_owned() else {
            let active_run_id = self
                .inner
                .state
                .lock()
                .await
                .bots_file
                .runtime
                .get(id)
                .and_then(|rt| rt.active_run_id.clone());
            return Ok(DispatchRunOutcome::AlreadyRunning { active_run_id });
        };

        let store = self.inner.host.store_snapshot().await;
        let api_credits = self.inner.host.api_credit_summaries(now).await;
        let gate_decision = {
            let ctx = gate::GateContext {
                store: &store,
                api_credits: &api_credits,
                now,
                runs_today: rt_snapshot.runs_today,
                spend_today_usd: rt_snapshot.spend_today_usd,
                is_running: false,
                backoff_until: if bypass_gate {
                    None
                } else {
                    rt_snapshot.backoff_until
                },
                bypass_schedule_checks: bypass_schedule || bypass_gate,
            };
            gate::evaluate_gate(&spec_snapshot, &ctx)
        };

        if !bypass_gate && !gate_decision.admitted {
            self.record_gate_denial(id, trigger, &gate_decision, now)
                .await;
            drop(bot_guard);
            return Ok(DispatchRunOutcome::Denied {
                gate: gate_decision,
            });
        }

        let (provider, account_id, account_label) =
            resolve_execution_target(&spec_snapshot, &gate_decision, &store);

        let Ok(sem_permit) = Arc::clone(&self.inner.global_sem).try_acquire_owned() else {
            drop(bot_guard);
            return Ok(DispatchRunOutcome::ConcurrencyLimited);
        };

        let run_id = Uuid::new_v4().to_string();
        let spec_for_run = {
            let mut guard = self.inner.state.lock().await;
            let Some(spec) = guard.bots_file.bots.iter().find(|b| b.id == id).cloned() else {
                return Err(BotError::NotFound);
            };
            if let Some(existing_active) = guard
                .bots_file
                .runtime
                .get(id)
                .and_then(|rt| rt.active_run_id.clone())
            {
                return Ok(DispatchRunOutcome::AlreadyRunning {
                    active_run_id: Some(existing_active),
                });
            }

            let mut staged = guard.bots_file.clone();
            staged.schema_version = BOTS_SCHEMA_VERSION;
            let rt = staged.runtime.entry(spec.id.clone()).or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            rt.active_run_id = Some(run_id.clone());
            rt.status = BotStatus::Running;
            rt.last_gate_denial = None;
            rt.runs_today = rt.runs_today.saturating_add(1);
            if spec.enabled && rt.next_run_at.is_none_or(|next| next <= now) {
                rt.next_run_at = scheduler::compute_next_run(&spec.schedule, now)
                    .ok()
                    .flatten();
            }
            persist_bots_atomic(&self.inner.bots_path, &staged).await?;
            guard.bots_file = staged;
            self.inner.bump_generation();
            spec
        };

        let active_guard = ActiveRunGuard::acquire(Arc::clone(&self.inner));
        let inner = Arc::clone(&self.inner);
        let cancel_rx = self.cancel_receiver();
        let bins = self
            .inner
            .bins
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let gate_for_task = gate_decision.clone();
        let run_id_for_task = run_id.clone();

        tokio::spawn(async move {
            let _bot_guard = bot_guard;
            let _sem_permit = sem_permit;
            let _active_guard = active_guard;

            let req = runner::RunRequest {
                bot: spec_for_run.clone(),
                run_id: run_id_for_task.clone(),
                trigger,
                provider,
                account_id,
                account_label,
                gate_snapshot: Some(gate_for_task.clone()),
            };
            let exec = runner::execute_bot_run(req, &bins, cancel_rx).await;
            finalize_bot_run(
                &inner,
                &spec_for_run,
                &run_id_for_task,
                trigger,
                provider,
                gate_for_task,
                exec,
            )
            .await;
        });

        Ok(DispatchRunOutcome::Started {
            run_id,
            gate: Some(gate_decision),
        })
    }

    async fn record_gate_denial(
        &self,
        bot_id: &str,
        trigger: BotRunTrigger,
        gate_decision: &GateDecision,
        now: DateTime<Utc>,
    ) {
        let mut guard = self.inner.state.lock().await;
        let Some(spec) = guard
            .bots_file
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .cloned()
        else {
            return;
        };

        let mut staged_bots = guard.bots_file.clone();
        staged_bots.schema_version = BOTS_SCHEMA_VERSION;
        let pending_cnt = count_pending_for_bot(&staged_bots.needs_you, bot_id);
        let rt = staged_bots.runtime.entry(bot_id.to_owned()).or_default();
        rt.reset_daily_if_needed(&spec.schedule.timezone, now);
        rt.last_gate_denial = gate_decision.deny_reason;
        rt.last_outcome = Some(BotRunOutcome::SkippedByGate);
        if rt.active_run_id.is_none() {
            rt.status = if !spec.enabled {
                BotStatus::Paused
            } else if pending_cnt > 0 {
                BotStatus::NeedsYou
            } else {
                BotStatus::BlockedByGate
            };
        }
        if spec.enabled
            && matches!(trigger, BotRunTrigger::Scheduled | BotRunTrigger::CatchUp)
            && rt.next_run_at.is_none_or(|next| next <= now)
        {
            rt.next_run_at = scheduler::compute_next_run(&spec.schedule, now)
                .ok()
                .flatten();
        }

        if trigger != BotRunTrigger::DryRun
            && gate_decision.deny_reason != Some(GateDenyReason::AlreadyRunning)
        {
            let reason_label = gate_decision
                .deny_reason
                .map_or("gate_denied", GateDenyReason::as_str);
            let skipped_record = BotRunRecord {
                id: Uuid::new_v4().to_string(),
                bot_id: spec.id.clone(),
                bot_name: spec.name.clone(),
                trigger,
                outcome: BotRunOutcome::SkippedByGate,
                provider: spec.provider,
                account_id: spec.account_id.clone(),
                account_label: None,
                model: spec.model.clone(),
                started_at: now,
                finished_at: Some(now),
                duration_ms: Some(0),
                exit_code: None,
                summary: format!("Skipped by quota gate ({reason_label})"),
                output_redacted: String::new(),
                diff_redacted: None,
                worktree_path: None,
                worktree_branch: None,
                redactions_applied: 0,
                est_cost_usd: None,
                needs_you_id: None,
                gate_decision: Some(gate_decision.clone()),
            };
            rt.last_run_at = Some(now);
            rt.last_run_id = Some(skipped_record.id.clone());

            let mut staged_runs = guard.runs_file.clone();
            staged_runs.schema_version = BOTS_SCHEMA_VERSION;
            staged_runs.runs.insert(0, skipped_record);
            enforce_run_retention(&mut staged_runs.runs);
            if persist_runs_atomic(&self.inner.runs_path, &staged_runs)
                .await
                .is_ok()
            {
                guard.runs_file = staged_runs;
            }
        }

        if persist_bots_atomic(&self.inner.bots_path, &staged_bots)
            .await
            .is_ok()
        {
            guard.bots_file = staged_bots;
            self.inner.bump_generation();
        }
    }

    pub async fn snapshot_for_scheduler(&self) -> Vec<(BotSpec, BotRuntimeState)> {
        let guard = self.inner.state.lock().await;
        let now = Utc::now();
        let mut out = Vec::with_capacity(guard.bots_file.bots.len());
        for spec in &guard.bots_file.bots {
            let mut rt = guard
                .bots_file
                .runtime
                .get(&spec.id)
                .cloned()
                .unwrap_or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            out.push((spec.clone(), rt));
        }
        out
    }

    pub async fn apply_scheduler_runtime(
        &self,
        bot_id: &str,
        rt: BotRuntimeState,
    ) -> Result<(), BotError> {
        let mut guard = self.inner.state.lock().await;
        let Some(spec) = guard.bots_file.bots.iter().find(|b| b.id == bot_id) else {
            return Err(BotError::NotFound);
        };

        let current = guard
            .bots_file
            .runtime
            .get(bot_id)
            .cloned()
            .unwrap_or_default();
        let mut merged = current.clone();
        merged.next_run_at = if spec.enabled && !matches!(spec.schedule.schedule, BotScheduleKind::ManualOnly) {
            rt.next_run_at
        } else {
            None
        };
        if rt.backoff_until.is_some() && merged.backoff_until.is_none() {
            merged.backoff_until = rt.backoff_until;
        }
        if runtime_eq(&current, &merged) {
            return Ok(());
        }

        let mut staged = guard.bots_file.clone();
        staged.schema_version = BOTS_SCHEMA_VERSION;
        staged.runtime.insert(bot_id.to_owned(), merged);
        persist_bots_atomic(&self.inner.bots_path, &staged).await?;
        guard.bots_file = staged;
        self.inner.bump_generation();
        Ok(())
    }
}

async fn finalize_bot_run(
    inner: &Arc<BotManagerInner>,
    bot_snapshot: &BotSpec,
    run_id: &str,
    trigger: BotRunTrigger,
    provider: ProviderKind,
    gate_snapshot: GateDecision,
    exec: runner::RunExecution,
) {
    let runner::RunExecution {
        mut record,
        needs_you,
        transient_failure,
    } = exec;

    if record.id.trim().is_empty() {
        record.id = run_id.to_owned();
    }
    record.bot_id = bot_snapshot.id.clone();
    if record.bot_name.trim().is_empty() {
        record.bot_name = bot_snapshot.name.clone();
    }
    record.trigger = trigger;
    if record.provider.is_none() {
        record.provider = Some(provider);
    }
    if record.gate_decision.is_none() {
        record.gate_decision = Some(gate_snapshot);
    }
    let finish_now = record.finished_at.unwrap_or_else(Utc::now);
    record.finished_at = Some(finish_now);

    let (clean_summary, red_s) = crate::vault::redact_secrets_in_text(&record.summary);
    record.summary = clean_summary;
    let (clean_output, red_o) = crate::vault::redact_secrets_in_text(&record.output_redacted);
    record.output_redacted = clean_output;
    let mut extra_redactions = (red_s + red_o) as usize;
    if let Some(raw_diff) = record.diff_redacted.take() {
        let (clean_diff, red_d) = crate::vault::redact_secrets_in_text(&raw_diff);
        extra_redactions = extra_redactions.saturating_add(red_d as usize);
        record.diff_redacted = Some(clean_diff);
    }
    record.redactions_applied = record.redactions_applied.saturating_add(extra_redactions);

    let prepared_needs_you = needs_you.map(|mut item| {
        if item.id.trim().is_empty() {
            item.id = Uuid::new_v4().to_string();
        }
        item.bot_id = bot_snapshot.id.clone();
        if item.bot_name.trim().is_empty() {
            item.bot_name = bot_snapshot.name.clone();
        }
        item.run_id = record.id.clone();
        item.status = NeedsYouStatus::Pending;
        if item.expires_at.is_none() {
            item.expires_at =
                Some(item.created_at + chrono::Duration::hours(NEEDS_YOU_TTL_HOURS));
        }
        item.title = crate::vault::redact_secrets_in_text(&item.title).0;
        item.summary = crate::vault::redact_secrets_in_text(&item.summary).0;
        item.diff_preview = item
            .diff_preview
            .map(|d| crate::vault::redact_secrets_in_text(&d).0);
        record.needs_you_id = Some(item.id.clone());
        item
    });

    let mut notify_ny: Option<NeedsYouItem> = None;
    let mut notify_success = false;

    {
        let mut guard = inner.state.lock().await;
        let current_spec = guard
            .bots_file
            .bots
            .iter()
            .find(|b| b.id == bot_snapshot.id)
            .cloned();

        let mut staged_runs = guard.runs_file.clone();
        staged_runs.schema_version = BOTS_SCHEMA_VERSION;
        if current_spec.is_some() {
            staged_runs.runs.insert(0, record.clone());
            enforce_run_retention(&mut staged_runs.runs);
            if let Err(err) = persist_runs_atomic(&inner.runs_path, &staged_runs).await {
                tracing::error!("Failed to persist bot_runs.json: {err}");
            } else {
                guard.runs_file = staged_runs;
            }
        }

        if let Some(spec) = current_spec {
            let mut staged_bots = guard.bots_file.clone();
            staged_bots.schema_version = BOTS_SCHEMA_VERSION;

            if let Some(ref ny_item) = prepared_needs_you {
                staged_bots.needs_you.insert(0, ny_item.clone());
                prune_needs_you_history(&mut staged_bots.needs_you);
                if spec.notify_on_needs_you {
                    notify_ny = Some(ny_item.clone());
                }
            } else if record.outcome == BotRunOutcome::Success && spec.notify_on_success {
                notify_success = true;
            }

            let pending_cnt = count_pending_for_bot(&staged_bots.needs_you, &spec.id);
            let rt = staged_bots.runtime.entry(spec.id.clone()).or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, finish_now);
            if rt.active_run_id.as_deref() == Some(run_id) {
                rt.active_run_id = None;
            }
            rt.last_run_at = Some(finish_now);
            rt.last_run_id = Some(record.id.clone());
            rt.last_outcome = Some(record.outcome);
            if let Some(cost) = record.est_cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
                rt.spend_today_usd += cost;
            }

            match record.outcome {
                BotRunOutcome::Success | BotRunOutcome::NeedsYou => {
                    rt.consecutive_failures = 0;
                    rt.backoff_until = None;
                    rt.last_error = None;
                    rt.status = idle_or_needs_you_status(spec.enabled, pending_cnt);
                }
                BotRunOutcome::Failed | BotRunOutcome::TimedOut => {
                    rt.last_error = Some(record.summary.clone());
                    if transient_failure || record.outcome == BotRunOutcome::TimedOut {
                        rt.consecutive_failures = rt.consecutive_failures.saturating_add(1);
                        let delay = scheduler::backoff_duration(rt.consecutive_failures);
                        rt.backoff_until = Some(finish_now + delay);
                    } else {
                        rt.consecutive_failures = rt.consecutive_failures.saturating_add(1);
                    }
                    rt.status = if spec.enabled {
                        BotStatus::Error
                    } else {
                        BotStatus::Paused
                    };
                }
                BotRunOutcome::Cancelled => {
                    rt.status = idle_or_needs_you_status(spec.enabled, pending_cnt);
                }
                BotRunOutcome::SkippedByGate => {
                    rt.status = if spec.enabled {
                        BotStatus::BlockedByGate
                    } else {
                        BotStatus::Paused
                    };
                }
            }

            if spec.enabled && rt.next_run_at.is_none_or(|next| next <= finish_now) {
                rt.next_run_at = scheduler::compute_next_run(&spec.schedule, finish_now)
                    .ok()
                    .flatten();
            }

            let persist_res = persist_bots_atomic(&inner.bots_path, &staged_bots).await;
            guard.bots_file = staged_bots;
            inner.refresh_pending_counter(&guard.bots_file.needs_you);
            inner.bump_generation();
            if let Err(err) = persist_res {
                tracing::error!("Failed to persist bots.json: {err}");
            }
        }
    }

    if let Some(ref item) = notify_ny {
        inner.host.notify_needs_you(item);
    } else if notify_success {
        let title = format!("Bot finished · {}", bot_snapshot.name);
        let action = format!("bot_run_done:{}", bot_snapshot.id);
        inner
            .host
            .notify_bot_event(record.provider, &title, &record.summary, &action);
    }
}

fn spec_from_create_request(id: String, req: CreateBotRequest, now: DateTime<Utc>) -> BotSpec {
    BotSpec {
        id,
        name: req.name,
        description: req.description,
        template_id: req.template_id,
        enabled: req.enabled,
        provider: req.provider,
        account_id: req.account_id,
        model: req.model,
        cwd: req.cwd,
        prompt: req.prompt,
        permission_mode: req.permission_mode,
        schedule: req.schedule,
        gate: req.gate,
        timeout_secs: req.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS),
        max_output_bytes: req.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
        notify_on_success: req.notify_on_success,
        notify_on_needs_you: req.notify_on_needs_you,
        created_at: now,
        updated_at: now,
    }
}

fn validate_and_normalize_spec(raw: BotSpec) -> Result<BotSpec, BotError> {
    if raw.name.trim().is_empty() {
        return Err(BotError::Validation(
            "bot name must not be empty".to_owned(),
        ));
    }
    if raw.cwd.trim().is_empty() || raw.cwd.contains('\0') {
        return Err(BotError::Validation("bot cwd must not be empty".to_owned()));
    }
    if raw.prompt.trim().is_empty() {
        return Err(BotError::Validation(
            "bot prompt must not be empty".to_owned(),
        ));
    }
    validate_schedule(&raw.schedule)?;
    Ok(raw.normalized())
}

fn validate_schedule(schedule: &BotSchedule) -> Result<(), BotError> {
    if let Some(hours) = schedule.active_hours
        && (hours.start_hour > 23 || hours.end_hour > 23)
    {
        return Err(BotError::Validation(
            "active_hours must be between 0 and 23".to_owned(),
        ));
    }
    match &schedule.schedule {
        BotScheduleKind::Cron { expr } => {
            let trimmed = expr.trim();
            if trimmed.is_empty() {
                return Err(BotError::Validation(
                    "cron expression must not be empty".to_owned(),
                ));
            }
            scheduler::parse_cron(trimmed)
                .map(|_| ())
                .map_err(|e| BotError::Validation(format!("invalid cron expression: {e}")))?;
        }
        BotScheduleKind::Interval { every_mins } => {
            if *every_mins == 0 || *every_mins > 43_200 {
                return Err(BotError::Validation(
                    "interval every_mins must be between 1 and 43200".to_owned(),
                ));
            }
        }
        BotScheduleKind::ManualOnly => {}
    }
    Ok(())
}

fn preview_next_scheduled_runs(
    schedule: &BotSchedule,
    from_utc: DateTime<Utc>,
    count: usize,
) -> Result<Vec<DateTime<Utc>>, BotError> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = from_utc;
    for _ in 0..count {
        match scheduler::compute_next_run(schedule, cursor).map_err(BotError::Validation)? {
            Some(next) if next > cursor => {
                out.push(next);
                cursor = next;
            }
            _ => break,
        }
    }
    Ok(out)
}

fn resolve_execution_target(
    spec: &BotSpec,
    gate_decision: &GateDecision,
    store: &PersistedStore,
) -> (ProviderKind, Option<String>, Option<String>) {
    if let Some(provider) = gate_decision.selected_provider {
        return (
            provider,
            gate_decision.selected_account_id.clone(),
            gate_decision.selected_account_label.clone(),
        );
    }

    if let Some(ref acc_id) = spec.account_id
        && let Some(acc) = store.accounts.iter().find(|a| &a.id == acc_id)
    {
        return (acc.provider, Some(acc.id.clone()), Some(acc.label.clone()));
    }

    if let Some(provider) = spec.provider {
        let matched: Option<&AccountRecord> = store
            .accounts
            .iter()
            .find(|a| a.enabled && a.provider == provider);
        return (
            provider,
            matched
                .map(|a| a.id.clone())
                .or_else(|| spec.account_id.clone()),
            matched.map(|a| a.label.clone()),
        );
    }

    if let Some(best) = gate_decision
        .candidates
        .iter()
        .max_by(|a, b| {
            a.remaining_pct
                .unwrap_or(-1.0)
                .total_cmp(&b.remaining_pct.unwrap_or(-1.0))
        })
    {
        return (
            best.provider,
            Some(best.account_id.clone()),
            Some(best.label.clone()),
        );
    }

    if let Some(acc) = store.accounts.iter().find(|a| a.enabled) {
        return (acc.provider, Some(acc.id.clone()), Some(acc.label.clone()));
    }

    (ProviderKind::Codex, spec.account_id.clone(), None)
}

fn truncate_utf8_compact(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let cut = s.floor_char_boundary(max_bytes);
    s.truncate(cut);
    s.push_str("\n…[archived]");
}

fn enforce_run_retention(runs: &mut Vec<BotRunRecord>) {
    runs.sort_by_key(|r| std::cmp::Reverse(r.started_at));
    let mut per_bot: HashMap<String, usize> = HashMap::new();
    runs.retain_mut(|record| {
        let count = per_bot.entry(record.bot_id.clone()).or_insert(0);
        if *count < MAX_RUN_HISTORY_PER_BOT {
            *count += 1;
            if *count > 3 {
                truncate_utf8_compact(&mut record.output_redacted, 4096);
                if let Some(ref mut diff) = record.diff_redacted {
                    truncate_utf8_compact(diff, 2048);
                }
            }
            true
        } else {
            false
        }
    });
    if runs.len() > MAX_RUN_HISTORY_TOTAL {
        runs.truncate(MAX_RUN_HISTORY_TOTAL);
    }
}

fn prune_needs_you_history(items: &mut Vec<NeedsYouItem>) {
    if items.len() <= MAX_NEEDS_YOU_HISTORY {
        return;
    }
    let pending_count = count_pending_needs_you(items);
    let mut non_pending_budget = MAX_NEEDS_YOU_HISTORY.saturating_sub(pending_count);
    items.retain(|item| {
        if item.status == NeedsYouStatus::Pending {
            true
        } else if non_pending_budget > 0 {
            non_pending_budget -= 1;
            true
        } else {
            false
        }
    });
}

fn count_pending_needs_you(items: &[NeedsYouItem]) -> usize {
    items
        .iter()
        .filter(|i| i.status == NeedsYouStatus::Pending)
        .count()
}

fn count_pending_for_bot(items: &[NeedsYouItem], bot_id: &str) -> usize {
    items
        .iter()
        .filter(|i| i.bot_id == bot_id && i.status == NeedsYouStatus::Pending)
        .count()
}

fn count_pending_needs_you_by_bot(items: &[NeedsYouItem]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for item in items.iter().filter(|i| i.status == NeedsYouStatus::Pending) {
        *counts.entry(item.bot_id.clone()).or_insert(0) += 1;
    }
    counts
}

fn idle_or_needs_you_status(enabled: bool, pending_needs_you: usize) -> BotStatus {
    if !enabled {
        BotStatus::Paused
    } else if pending_needs_you > 0 {
        BotStatus::NeedsYou
    } else {
        BotStatus::Idle
    }
}

fn sync_bot_needs_you_status(bots_file: &mut PersistedBotsFile, bot_id: &str) {
    let Some(spec) = bots_file.bots.iter().find(|b| b.id == bot_id) else {
        return;
    };
    let pending_cnt = count_pending_for_bot(&bots_file.needs_you, bot_id);
    if let Some(rt) = bots_file.runtime.get_mut(bot_id) {
        if rt.active_run_id.is_some() {
            rt.status = BotStatus::Running;
        } else if !spec.enabled {
            rt.status = BotStatus::Paused;
        } else if pending_cnt > 0 && rt.status != BotStatus::Error {
            rt.status = BotStatus::NeedsYou;
        } else if pending_cnt == 0 && rt.status == BotStatus::NeedsYou {
            rt.status = BotStatus::Idle;
        }
    }
}

#[allow(dead_code)]
fn merge_scheduler_runtime(current: &BotRuntimeState, incoming: BotRuntimeState) -> BotRuntimeState {
    if current.active_run_id.is_some() {
        let mut keep = current.clone();
        keep.next_run_at = incoming.next_run_at;
        if incoming.backoff_until.is_some() {
            keep.backoff_until = incoming.backoff_until;
        }
        return keep;
    }
    if let (Some(cur_last), Some(in_last)) = (current.last_run_at, incoming.last_run_at) {
        if cur_last > in_last {
            let mut keep = current.clone();
            keep.next_run_at = incoming.next_run_at;
            return keep;
        }
    } else if current.last_run_at.is_some() && incoming.last_run_at.is_none() {
        let mut keep = current.clone();
        keep.next_run_at = incoming.next_run_at;
        return keep;
    }
    incoming
}

fn runtime_eq(a: &BotRuntimeState, b: &BotRuntimeState) -> bool {
    a.status == b.status
        && a.next_run_at == b.next_run_at
        && a.last_run_at == b.last_run_at
        && a.last_run_id == b.last_run_id
        && a.last_outcome == b.last_outcome
        && a.last_error == b.last_error
        && a.last_gate_denial == b.last_gate_denial
        && a.active_run_id == b.active_run_id
        && a.runs_today == b.runs_today
        && (a.spend_today_usd - b.spend_today_usd).abs() <= f64::EPSILON
        && a.day_bucket == b.day_bucket
        && a.consecutive_failures == b.consecutive_failures
        && a.backoff_until == b.backoff_until
}

fn load_json_with_backup<T>(path: &Path, label: &str) -> (T, bool)
where
    T: serde::de::DeserializeOwned + Default,
{
    if !path.exists() {
        return (T::default(), false);
    }
    let backup_and_default = |tag: &str, err: &dyn std::fmt::Display| -> (T, bool) {
        tracing::error!("Failed to load {label} ({tag}): {err}; backing up");
        let bak = path.with_extension(format!("json.{tag}.{}.bak", Utc::now().timestamp()));
        let _ = std::fs::copy(path, bak);
        (T::default(), true)
    };
    match std::fs::read(path) {
        Ok(raw) => match serde_json::from_slice::<T>(&raw) {
            Ok(parsed) => (parsed, false),
            Err(err) => backup_and_default("corrupt", &err),
        },
        Err(err) => backup_and_default("readerr", &err),
    }
}

async fn persist_bots_atomic(path: &Path, data: &PersistedBotsFile) -> Result<(), BotError> {
    let target = path.to_path_buf();
    let payload = data.clone();
    tokio::task::spawn_blocking(move || crate::store::write_json_atomic_0600(&target, &payload))
        .await
        .map_err(|e| BotError::Internal(format!("bots.json persist join error: {e}")))?
        .map_err(|e| BotError::Internal(format!("failed to write bots.json: {e}")))
}

async fn persist_runs_atomic(path: &Path, data: &PersistedBotRunsFile) -> Result<(), BotError> {
    let target = path.to_path_buf();
    let payload = data.clone();
    tokio::task::spawn_blocking(move || crate::store::write_json_atomic_0600(&target, &payload))
        .await
        .map_err(|e| BotError::Internal(format!("bot_runs.json persist join error: {e}")))?
        .map_err(|e| BotError::Internal(format!("failed to write bot_runs.json: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        AccountSource, ApiCreditAccountSummary, BillingInfo, NewsSnapshot, QuotaWindow,
    };

    struct TestHost {
        store: StdRwLock<Arc<PersistedStore>>,
        events: StdMutex<Vec<String>>,
        needs_you_alerts: StdMutex<Vec<String>>,
    }

    impl TestHost {
        fn with_healthy_codex() -> Arc<Self> {
            let now = Utc::now();
            let acc = AccountRecord {
                id: "codex-1".to_owned(),
                provider: ProviderKind::Codex,
                source: AccountSource::LocalAuto,
                label: "Codex #1".to_owned(),
                email: None,
                plan: Some("Plus".to_owned()),
                native_app_note: None,
                preferred_browser: None,
                task_tags: Vec::new(),
                billing: BillingInfo::default(),
                manual_banked_resets: Vec::new(),
                api_banked_resets: Vec::new(),
                windows: vec![
                    QuotaWindow {
                        id: "seven_day".to_owned(),
                        label: "Weekly (7d)".to_owned(),
                        remaining_percent: Some(85.0),
                        used_percent: Some(15.0),
                        window_seconds: Some(604_800),
                        resets_at: Some(now + chrono::Duration::days(4)),
                        extra_note: None,
                    },
                    QuotaWindow {
                        id: "five_hour".to_owned(),
                        label: "Session (5h)".to_owned(),
                        remaining_percent: Some(90.0),
                        used_percent: Some(10.0),
                        window_seconds: Some(18_000),
                        resets_at: Some(now + chrono::Duration::hours(4)),
                        extra_note: None,
                    },
                ],
                extra_credits_balance: None,
                profile_stats: None,
                last_synced_at: Some(now),
                last_error: None,
                enabled: true,
                credentials: None,
                claimed_perks: Vec::new(),
            };
            let store = PersistedStore {
                ledger_version: 2,
                accounts: vec![acc],
                ..Default::default()
            };
            Arc::new(Self {
                store: StdRwLock::new(Arc::new(store)),
                events: StdMutex::new(Vec::new()),
                needs_you_alerts: StdMutex::new(Vec::new()),
            })
        }
    }

    impl BotHost for TestHost {
        fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>> {
            let snap = Arc::clone(&*self.store.read().unwrap());
            Box::pin(async move { snap })
        }

        fn news_snapshot(&self) -> BoxFuture<'_, NewsSnapshot> {
            Box::pin(async { NewsSnapshot::default() })
        }

        fn api_credit_summaries(
            &self,
            _now: DateTime<Utc>,
        ) -> BoxFuture<'_, Vec<ApiCreditAccountSummary>> {
            Box::pin(async { Vec::new() })
        }

        fn notify_bot_event(
            &self,
            _provider: Option<ProviderKind>,
            title: &str,
            _body: &str,
            action: &str,
        ) {
            self.events
                .lock()
                .unwrap()
                .push(format!("{title}|{action}"));
        }

        fn notify_needs_you(&self, item: &NeedsYouItem) {
            self.needs_you_alerts.lock().unwrap().push(item.id.clone());
        }
    }

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nocap-bots-{prefix}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_mock_cli(dir: &Path, name: &str, body: &str) -> RunnerBins {
        let script = dir.join(name);
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        RunnerBins {
            codex: script.clone(),
            claude: script.clone(),
            agy: script,
        }
    }

    fn sample_create_req(cwd: &str) -> CreateBotRequest {
        CreateBotRequest {
            name: "  Health Watch  ".to_owned(),
            cwd: cwd.to_owned(),
            prompt: "  Inspect build health  ".to_owned(),
            schedule: BotSchedule {
                schedule: BotScheduleKind::Cron {
                    expr: "0 */4 * * *".to_owned(),
                },
                active_hours: Some(ActiveHours {
                    start_hour: 9,
                    end_hour: 22,
                }),
                timezone: "UTC".to_owned(),
                catch_up_missed: true,
            },
            timeout_secs: Some(5),
            max_output_bytes: Some(1_000_000),
            gate: QuotaGatePolicy {
                max_runs_per_day: 99,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn crud_validates_clamps_and_persists_0600_without_touching_store_json() {
        let tmp = TempDirGuard::new("crud");
        let host: Arc<dyn BotHost> = TestHost::with_healthy_codex();
        let mgr = BotManager::load(tmp.path().to_path_buf(), Arc::clone(&host));

        // Validation errors on empty name, cwd, prompt, bad cron, zero interval
        let mut bad = sample_create_req("/tmp");
        bad.name = "   ".to_owned();
        assert!(matches!(
            mgr.create_bot(bad).await,
            Err(BotError::Validation(_))
        ));

        let mut bad_cron = sample_create_req("/tmp");
        bad_cron.schedule.schedule = BotScheduleKind::Cron {
            expr: "not a cron".to_owned(),
        };
        assert!(matches!(
            mgr.create_bot(bad_cron).await,
            Err(BotError::Validation(_))
        ));

        let mut bad_interval = sample_create_req("/tmp");
        bad_interval.schedule.schedule = BotScheduleKind::Interval { every_mins: 0 };
        assert!(matches!(
            mgr.create_bot(bad_interval).await,
            Err(BotError::Validation(_))
        ));

        // Valid creation clamps timeout, max_output_bytes, and max_runs_per_day
        let created = mgr
            .create_bot(sample_create_req(tmp.path().to_str().unwrap()))
            .await
            .unwrap();
        assert_eq!(created.spec.name, "Health Watch");
        assert_eq!(created.spec.prompt, "Inspect build health");
        assert_eq!(created.spec.timeout_secs, MIN_TIMEOUT_SECS);
        assert_eq!(created.spec.max_output_bytes, MAX_MAX_OUTPUT_BYTES);
        assert_eq!(created.spec.gate.max_runs_per_day, MAX_MAX_RUNS_PER_DAY);
        assert!(created.next_run_at.is_some());

        let bots_path = tmp.path().join("bots.json");
        assert!(bots_path.is_file());
        assert!(!tmp.path().join("store.json").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&bots_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "bots.json must have strict 0600 permissions");
        }

        // Update pause -> resume & double-option clear
        let paused = mgr
            .update_bot(
                &created.spec.id,
                UpdateBotRequest {
                    enabled: Some(false),
                    provider: Some(Some(ProviderKind::Codex)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(paused.status, BotStatus::Paused);
        assert!(paused.next_run_at.is_none());
        assert_eq!(paused.spec.provider, Some(ProviderKind::Codex));

        let resumed = mgr
            .update_bot(
                &created.spec.id,
                UpdateBotRequest {
                    enabled: Some(true),
                    provider: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed.status, BotStatus::Idle);
        assert!(resumed.next_run_at.is_some());
        assert_eq!(resumed.spec.provider, None);

        // Reload durability
        let reloaded = BotManager::load(tmp.path().to_path_buf(), host);
        assert_eq!(reloaded.list_bots().await.bots.len(), 1);
        reloaded.delete_bot(&created.spec.id).await.unwrap();
        assert!(matches!(
            reloaded.get_bot(&created.spec.id).await,
            Err(BotError::NotFound)
        ));
    }

    #[test]
    fn retention_prunes_per_bot_and_total_newest_first() {
        let base = Utc::now();
        let mut runs = Vec::new();
        for bot_idx in 0..12 {
            let bot_id = format!("bot-{bot_idx}");
            for i in 0..60 {
                runs.push(BotRunRecord {
                    id: format!("{bot_id}-run-{i}"),
                    bot_id: bot_id.clone(),
                    bot_name: bot_id.clone(),
                    started_at: base + chrono::Duration::seconds(i64::from(bot_idx * 100 + i)),
                    ..Default::default()
                });
            }
        }
        enforce_run_retention(&mut runs);
        assert_eq!(runs.len(), MAX_RUN_HISTORY_TOTAL);
        assert!(runs.windows(2).all(|w| w[0].started_at >= w[1].started_at));
        let mut counts: HashMap<String, usize> = HashMap::new();
        for r in &runs {
            *counts.entry(r.bot_id.clone()).or_insert(0) += 1;
        }
        assert!(counts.values().all(|&c| c <= MAX_RUN_HISTORY_PER_BOT));
    }

    #[tokio::test]
    async fn dispatch_enforces_per_bot_overlap_and_global_concurrency_semaphore() {
        let tmp = TempDirGuard::new("concurrency");
        let bins = write_mock_cli(tmp.path(), "mock-slow-cli.sh", "sleep 0.35\necho done");
        let host: Arc<dyn BotHost> = TestHost::with_healthy_codex();
        let mgr = BotManager::load(tmp.path().to_path_buf(), host).with_bins(bins);

        let mut ids = Vec::new();
        for idx in 0..3 {
            let mut req = sample_create_req(tmp.path().to_str().unwrap());
            req.name = format!("Bot #{idx}");
            req.schedule.active_hours = None;
            ids.push(mgr.create_bot(req).await.unwrap().spec.id);
        }

        let first = mgr
            .dispatch_run(&ids[0], BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(first, DispatchRunOutcome::Started { .. }));

        // Same bot overlap is rejected with AlreadyRunning
        let overlap = mgr
            .dispatch_run(&ids[0], BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(overlap, DispatchRunOutcome::AlreadyRunning { .. }));

        // Second distinct bot starts (fills MAX_CONCURRENT_BOT_RUNS = 2)
        let second = mgr
            .dispatch_run(&ids[1], BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(second, DispatchRunOutcome::Started { .. }));
        assert_eq!(mgr.active_run_count(), MAX_CONCURRENT_BOT_RUNS);

        // Third distinct bot hits global semaphore limit
        let third = mgr
            .dispatch_run(&ids[2], BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(third, DispatchRunOutcome::ConcurrencyLimited));

        // Wait for both active runs to finish and persist 0600 bot_runs.json
        for _ in 0..40 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(mgr.active_run_count(), 0);
        let runs_0 = mgr.list_runs(&ids[0], 10).await.unwrap();
        assert_eq!(runs_0.total, 1);

        let runs_path = tmp.path().join("bot_runs.json");
        assert!(runs_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&runs_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "bot_runs.json must have strict 0600 permissions");
        }
    }

    #[tokio::test]
    async fn needs_you_expiry_and_worktree_merge_or_discard() {
        let tmp = TempDirGuard::new("needs-you");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("/usr/bin/git")
                .arg("-C")
                .arg(dir)
                .args([
                    "-c",
                    "user.name=nocap",
                    "-c",
                    "user.email=nocap@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&repo_dir, &["init", "--quiet"]);
        std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "--quiet", "-m", "init"]);

        let wt_merge =
            crate::harness::worktree::create_worktree(repo_dir.to_str().unwrap(), Some("bot-fix"))
                .unwrap();
        std::fs::write(Path::new(&wt_merge.path).join("FIX.txt"), "merged!\n").unwrap();
        run_git(Path::new(&wt_merge.path), &["add", "."]);
        run_git(
            Path::new(&wt_merge.path),
            &["commit", "--quiet", "-m", "bot fix"],
        );

        let wt_discard = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("bot-discard"),
        )
        .unwrap();
        std::fs::write(Path::new(&wt_discard.path).join("DROP.txt"), "discard\n").unwrap();

        let host: Arc<dyn BotHost> = TestHost::with_healthy_codex();
        let data_dir = tmp.path().join("data");
        let mgr = BotManager::load(data_dir, host);
        let bot = mgr
            .create_bot(sample_create_req(repo_dir.to_str().unwrap()))
            .await
            .unwrap();

        let now = Utc::now();
        {
            let mut guard = mgr.inner.state.lock().await;
            guard.bots_file.needs_you = vec![
                NeedsYouItem {
                    id: "ny-merge".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r1".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Merge fix".to_owned(),
                    summary: "Added FIX.txt".to_owned(),
                    worktree_path: Some(wt_merge.path.clone()),
                    worktree_branch: wt_merge.branch.clone(),
                    created_at: now,
                    expires_at: Some(now + chrono::Duration::hours(24)),
                    ..Default::default()
                },
                NeedsYouItem {
                    id: "ny-discard".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r2".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Discard draft".to_owned(),
                    summary: "Added DROP.txt".to_owned(),
                    worktree_path: Some(wt_discard.path.clone()),
                    worktree_branch: wt_discard.branch.clone(),
                    created_at: now,
                    expires_at: Some(now + chrono::Duration::hours(24)),
                    ..Default::default()
                },
                NeedsYouItem {
                    id: "ny-exp".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r3".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Overdue".to_owned(),
                    summary: "Old alert".to_owned(),
                    created_at: now - chrono::Duration::hours(30),
                    expires_at: Some(now - chrono::Duration::minutes(5)),
                    ..Default::default()
                },
            ];
            if let Some(rt) = guard.bots_file.runtime.get_mut(&bot.spec.id) {
                rt.status = BotStatus::NeedsYou;
            }
            mgr.inner
                .refresh_pending_counter(&guard.bots_file.needs_you);
        }
        assert_eq!(mgr.pending_needs_you_count_sync(), 3);

        // Expire overdue item
        assert_eq!(mgr.expire_needs_you(now).await, 1);
        assert_eq!(mgr.pending_needs_you_count_sync(), 2);

        // Merge worktree into base
        let merged = mgr
            .respond_needs_you(
                "ny-merge",
                RespondNeedsYouRequest {
                    action_id: "merge_worktree".to_owned(),
                    note: Some("ship it".to_owned()),
                },
            )
            .await
            .unwrap();
        assert!(merged.ok);
        assert_eq!(merged.item.status, NeedsYouStatus::Resolved);
        assert!(repo_dir.join("FIX.txt").is_file());
        assert!(!Path::new(&wt_merge.path).exists());

        // Double response returns Conflict
        assert!(matches!(
            mgr.respond_needs_you(
                "ny-merge",
                RespondNeedsYouRequest {
                    action_id: "dismiss".to_owned(),
                    note: None,
                },
            )
            .await,
            Err(BotError::Conflict(_))
        ));

        // Discard unmerged worktree
        let discarded = mgr
            .respond_needs_you(
                "ny-discard",
                RespondNeedsYouRequest {
                    action_id: "discard_worktree".to_owned(),
                    note: None,
                },
            )
            .await
            .unwrap();
        assert!(discarded.ok);
        assert!(!repo_dir.join("DROP.txt").exists());
        assert!(!Path::new(&wt_discard.path).exists());
        assert_eq!(mgr.pending_needs_you_count_sync(), 0);
        assert_eq!(
            mgr.get_bot(&bot.spec.id).await.unwrap().status,
            BotStatus::Idle
        );
    }
}
