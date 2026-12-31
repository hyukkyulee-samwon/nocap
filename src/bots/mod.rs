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
use futures_util::FutureExt as _;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, RwLock as StdRwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, watch};
use uuid::Uuid;

use crate::models::{AccountRecord, PersistedStore, ProviderKind};

const BOTS_FILENAME: &str = "bots.json";
const BOT_RUNS_FILENAME: &str = "bot_runs.json";
const MAX_NEEDS_YOU_HISTORY: usize = 200;

struct ManagerState {
    bots_file: PersistedBotsFile,
    runs_file: PersistedBotRunsFile,
}

impl ManagerState {
    fn runtime_for_edit(&self, prev: &BotSpec, spec: &BotSpec, now: DateTime<Utc>) -> BotRuntimeState {
        let mut rt = self.bots_file.runtime.get(&spec.id).cloned().unwrap_or_default();
        if spec.schedule.timezone != prev.schedule.timezone {
            recompute_daily_usage_for_timezone(&mut rt, &spec.id, &spec.schedule.timezone, now, &self.runs_file.runs);
        } else {
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
        }
        rt.backoff_until = if spec.enabled && !prev.enabled { None } else { scheduler::clamp_backoff_until(rt.backoff_until, now) };
        // Preserve the countdown on unrelated edits, including clients sending a full form.
        if !spec.enabled || !prev.enabled || spec.schedule != prev.schedule {
            rt.next_run_at = None;
        }
        rt
    }

    fn worktree_paths(&self) -> HashSet<PathBuf> {
        let active = self.bots_file.runtime.values().filter_map(|rt| rt.active_worktree_path.as_deref());
        let reviews = self.bots_file.needs_you.iter().filter(|item| {
            item.status == NeedsYouStatus::Pending
                // Disabling a bot withdraws the review but preserves its checkout.
                || (item.status == NeedsYouStatus::Expired
                    && item.resolved_at.zip(item.expires_at).is_none_or(|(at, expiry)| at < expiry))
        }).filter_map(|item| item.worktree_path.as_deref());
        // Inspection failures and runs disabled mid-flight may only have a run record.
        let retained = self.runs_file.runs.iter().filter(|r| r.needs_you_id.is_none())
            .filter_map(|r| r.worktree_path.as_deref());
        active.chain(reviews).chain(retained).filter(|p| !p.is_empty()).map(PathBuf::from).collect()
    }
}

struct BotManagerInner {
    bots_path: PathBuf,
    runs_path: PathBuf,
    host: Arc<dyn BotHost>,
    persist_lock: Arc<AsyncMutex<()>>,
    state: AsyncMutex<ManagerState>,
    // Synchronous snapshot for the harness. Never block a Tokio worker on the async state lock.
    worktree_paths: StdRwLock<HashSet<PathBuf>>,
    bins: StdRwLock<RunnerBins>,
    global_sem: Arc<Semaphore>,
    bot_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    resolving_items: StdMutex<HashSet<String>>,
    /// Items whose bot was disabled or deleted while a response was in flight; they expire as soon
    /// as that response finishes without settling them.
    expire_after_resolve: StdMutex<HashSet<String>>,
    scheduler_clock: StdMutex<Option<(DateTime<Utc>, DateTime<Utc>)>>,
    wake: Arc<Notify>,
    /// A quota update or a full run queue calls for another check.
    quota_signal: AtomicBool,
    deferred_pacer: StdMutex<scheduler::WakePacer>,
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

/// Longest a run waits for stale quota to be read again. Telegram and the CLI give up on the request after 10 to 12 s.
const QUOTA_REFRESH_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 2 } else { 8 });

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

    fn refresh_worktree_state(&self, state: &ManagerState) {
        let pending = count_pending_needs_you(&state.bots_file.needs_you);
        self.pending_needs_you.store(pending, Ordering::Release);
        *self.worktree_paths.write().unwrap_or_else(|e| e.into_inner()) = state.worktree_paths();
    }

    async fn record_active_worktree(
        &self,
        req: &runner::RunRequest,
        path: &str,
        gitfile: &str,
        project: Option<&str>,
    ) -> Result<(), BotError> {
        let _persist_guard = self.persist_lock.lock().await;
        let mut staged = self.state.lock().await.bots_file.clone();
        let rt = staged.runtime.get_mut(&req.bot.id)
            .filter(|rt| rt.active_run_id.as_ref() == Some(&req.run_id))
            .ok_or_else(|| BotError::Conflict("bot run is no longer active".to_owned()))?;
        rt.active_worktree_path = Some(path.to_owned());
        rt.active_worktree_project = project.map(str::to_owned);
        rt.active_worktree_gitfile = Some(gitfile.to_owned());
        rt.active_worktree_provider = Some(req.provider);
        let staged = persist_bots_atomic(&self.bots_path, staged).await?;
        let mut state = self.state.lock().await;
        state.bots_file = staged;
        self.refresh_worktree_state(&state);
        Ok(())
    }

    async fn principal_still_matches(&self, req: &runner::RunRequest) -> bool {
        let store = self.host.store_snapshot().await;
        let logins = self.host.local_logins(&store);
        store.accounts.iter().any(|acc| {
            acc.provider == req.provider
                && Some(&acc.id) == req.account_id.as_ref()
                && gate::matches_candidate_filter(acc, &req.bot, Utc::now())
                && !gate::is_inactive_principal(&req.bot, acc, &logins)
                && gate::above_reserve(&store, acc, &req.bot, Utc::now())
        })
    }

    fn extra_store_dir(&self) -> Option<&Path> {
        let parent = self.bots_path.parent()?;
        parent.join("store.json").is_file().then_some(parent)
    }

    fn resolving_item_ids(&self) -> HashSet<String> {
        self.resolving_items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn expire_after_resolve_ids(&self) -> HashSet<String> {
        self.expire_after_resolve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn mark_expire_after_resolve(&self, ids: impl IntoIterator<Item = String>) {
        self.expire_after_resolve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(ids);
    }

    fn cancel_expire_after_resolve(&self, items: &[NeedsYouItem], bot_id: &str) {
        let mut flagged = self
            .expire_after_resolve
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for item in items.iter().filter(|i| i.bot_id == bot_id) {
            flagged.remove(&item.id);
        }
    }

    /// Drops expiry flags for items that are no longer pending, however they got settled.
    fn forget_settled_orphans(&self, items: &[NeedsYouItem]) {
        self.expire_after_resolve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id| {
                items
                    .iter()
                    .any(|i| &i.id == id && i.status == NeedsYouStatus::Pending)
            });
    }

    fn retract_needs_you(&self, item_ids: &[String]) {
        for id in item_ids {
            self.host.retract_needs_you(id);
        }
    }
}

/// `Needs You` fallout of a bot being disabled.
#[derive(Default)]
struct WithdrawnItems {
    /// Pending items that can be withdrawn right away.
    expired: Vec<String>,
    /// Pending items with a response in flight, to be settled once it finishes.
    resolving: Vec<String>,
}

/// Expires every pending item of `bot_id`, leaving items a response is working on. Turning a bot off
/// is a reversible switch, so the unreviewed worktrees stay on disk until the bot is deleted or the
/// item ages out of the history.
fn withdraw_pending_items(
    items: &mut [NeedsYouItem],
    bot_id: &str,
    resolving_ids: &HashSet<String>,
    now: DateTime<Utc>,
) -> WithdrawnItems {
    let mut out = WithdrawnItems::default();
    for item in items
        .iter_mut()
        .filter(|i| i.bot_id == bot_id && i.status == NeedsYouStatus::Pending)
    {
        if resolving_ids.contains(&item.id) {
            out.resolving.push(item.id.clone());
            continue;
        }
        expire_item(item, now);
        out.expired.push(item.id.clone());
    }
    out
}

fn expire_item(item: &mut NeedsYouItem, now: DateTime<Utc>) {
    item.status = NeedsYouStatus::Expired;
    item.resolved_at = Some(now);
    item.resolved_action = Some("expired".to_owned());
}

/// Denials that a quota reset (or the sync that follows it) can clear on its own.
fn is_deferrable_denial(reason: GateDenyReason) -> bool {
    matches!(
        reason,
        GateDenyReason::QuotaDepletedOrBankedTrap
            | GateDenyReason::BelowProtectedCapacity
            | GateDenyReason::Session5hHeadroomLow
            | GateDenyReason::StaleQuota
    )
}

/// Denials that hold even with `bypass_gate`: the bot is off, or its quota is gone or reserved.
fn is_hard_denial(reason: GateDenyReason) -> bool {
    matches!(
        reason,
        GateDenyReason::BotDisabled
            | GateDenyReason::QuotaDepletedOrBankedTrap
            | GateDenyReason::BelowProtectedCapacity
    )
}

/// What a denial does to a bot's held run.
#[derive(Clone, Copy)]
enum DeferralUpdate {
    Keep,
    Clear,
    HoldUntil(DateTime<Utc>),
}

// A disconnected request can cancel validation, quota refresh or waiting for
// the writer. Once the write starts it cannot be cancelled, so transfer the
// writer guard to the task that also publishes the result to the scheduler.
async fn finish_bot_change<T: Send + 'static>(
    change: impl Future<Output = Result<T, BotError>> + Send + 'static,
) -> Result<T, BotError> {
    tokio::spawn(change).await.map_err(|e| BotError::Internal(e.to_string()))?
}

impl BotManager {
    #[optimize(size)]
    pub fn load(data_dir: PathBuf, host: Arc<dyn BotHost>) -> Self {
        let _ = std::fs::create_dir_all(&data_dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
        }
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

        // Restore the original pre-spawn gitfile, never trust a fresh capture after a crash.
        for spec in &bots_file.bots {
            let Some(rt) = bots_file.runtime.get_mut(&spec.id) else { continue };
            let Some(path) = rt.active_worktree_path.take() else { continue };
            let project = rt.active_worktree_project.take();
            let expected_gitfile = rt.active_worktree_gitfile.take();
            let provider = rt.active_worktree_provider.take().or(spec.provider).unwrap_or(ProviderKind::Codex);
            bots_dirty = true;
            let root = Path::new(&path);
            if root.parent().and_then(Path::file_name) != Some(crate::harness::worktree::WORKTREES_DIR.as_ref())
                || matches!(root.try_exists(), Ok(false))
                || bots_file.needs_you.iter().any(|item| item.worktree_path.as_ref() == Some(&path))
            {
                continue;
            }
            let mut item = NeedsYouItem {
                id: format!("ny-{}", Uuid::new_v4()),
                bot_id: spec.id.clone(),
                bot_name: spec.name.clone(),
                project,
                run_id: rt.active_run_id.clone().unwrap_or_else(|| Uuid::new_v4().to_string()),
                provider,
                title: format!("{} — Review interrupted run", spec.name),
                summary: "The run was interrupted. Review the preserved worktree before merging or discarding it.".to_owned(),
                worktree_branch: root.file_name().and_then(|s| s.to_str()).map(|s| format!("nocap/{s}")),
                worktree_path: Some(path),
                expected_gitfile,
                suggested_actions: runner::worktree_needs_you_actions(),
                created_at: now,
                expires_at: Some(now + chrono::Duration::hours(NEEDS_YOU_TTL_HOURS)),
                ..Default::default()
            };
            if !spec.enabled {
                expire_item(&mut item, now);
            }
            bots_file.needs_you.insert(0, item);
        }

        let pending_by_bot = count_pending_needs_you_by_bot(&bots_file.needs_you);
        for spec in &bots_file.bots {
            let pending_for_bot = pending_by_bot.get(spec.id.as_str()).copied().unwrap_or(0);
            let rt = bots_file.runtime.entry(spec.id.clone()).or_default();
            if rt.active_run_id.take().is_some() || rt.status == BotStatus::Running {
                rt.status = idle_or_needs_you_status(spec.enabled, pending_for_bot);
                bots_dirty = true;
            } else if !spec.enabled && rt.status != BotStatus::Paused {
                rt.status = BotStatus::Paused;
                rt.next_run_at = None;
                bots_dirty = true;
            }
            if !spec.enabled && rt.deferred_until.is_some() {
                rt.clear_deferral();
                bots_dirty = true;
            }
            let clamped_backoff = scheduler::clamp_backoff_until(rt.backoff_until, now);
            if clamped_backoff != rt.backoff_until {
                rt.backoff_until = clamped_backoff;
                bots_dirty = true;
            }
            if spec.enabled
                && let Ok(Some(next)) = scheduler::compute_next_run(&spec.schedule, now)
                && rt.next_run_at.is_none_or(|due| due > next)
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
        let state = ManagerState { bots_file, runs_file };
        let (cancel_tx, cancel_rx) = watch::channel(false);

        Self {
            inner: Arc::new(BotManagerInner {
                bots_path,
                runs_path,
                host,
                persist_lock: Arc::default(),
                worktree_paths: StdRwLock::new(state.worktree_paths()),
                state: AsyncMutex::new(state),
                bins: StdRwLock::new(RunnerBins::default()),
                global_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_BOT_RUNS)),
                bot_locks: StdMutex::new(bot_locks),
                resolving_items: StdMutex::new(HashSet::new()),
                expire_after_resolve: StdMutex::new(HashSet::new()),
                scheduler_clock: StdMutex::new(None),
                wake: Arc::new(Notify::new()),
                quota_signal: AtomicBool::new(false),
                deferred_pacer: StdMutex::new(scheduler::WakePacer::default()),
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

    #[cfg_attr(not(test), allow(dead_code, reason = "Host harness pruning hook"))]
    pub fn in_use_worktree_paths(&self) -> HashSet<PathBuf> {
        self.inner.worktree_paths.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn active_run_count(&self) -> usize {
        self.inner.active_runs.load(Ordering::Acquire)
    }

    pub fn has_active_work(&self) -> bool {
        self.active_run_count() > 0
            || !self.inner.resolving_items.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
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

    /// Tells the scheduler that quota was just reset or synced, so held runs are re-checked now
    /// instead of at their planned wake time. Wakes stay paced (2 per rolling 10s).
    pub fn notify_quota_updated(&self) {
        self.keep_quota_signal();
        self.inner.wake.notify_one();
    }

    pub fn quota_wake_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.inner.wake)
    }

    pub(crate) fn keep_quota_signal(&self) {
        self.inner.quota_signal.store(true, Ordering::Release);
    }

    pub(crate) fn has_quota_signal(&self) -> bool {
        self.inner.quota_signal.load(Ordering::Acquire)
    }

    pub(crate) fn has_free_run_slot(&self) -> bool {
        self.inner.global_sem.available_permits() > 0
    }

    pub(crate) fn try_acquire_deferred_wake(
        &self,
        at: Instant,
    ) -> Result<(), std::time::Duration> {
        self.inner
            .deferred_pacer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_acquire(at)
    }

    /// Recheck every tick. Time, local principal and credit balances can all
    /// affect eligibility without changing the latest account sync timestamp.
    pub(crate) async fn deferred_runs_admitted_early(
        &self,
        now: DateTime<Utc>,
    ) -> Vec<(BotSpec, BotRuntimeState)> {
        let held: Vec<(BotSpec, BotRuntimeState)> = {
            let guard = self.inner.state.lock().await;
            guard
                .bots_file
                .bots
                .iter()
                .filter_map(|spec| {
                    let rt = guard.bots_file.runtime.get(&spec.id)?;
                    (rt.deferred_until.is_some_and(|at| at > now)
                        && scheduler::can_wake_deferred(spec, rt, now))
                    .then(|| (spec.clone(), rt.clone()))
                })
                .collect()
        };
        if held.is_empty() {
            return Vec::new();
        }

        let store = self.inner.host.store_snapshot().await;
        let api_credits = self.inner.host.api_credit_summaries(now).await;
        let logins = self.inner.host.local_logins(&store);
        held.into_iter()
            .filter(|(spec, rt)| {
                let mut rt = rt.clone();
                rt.reset_daily_if_needed(&spec.schedule.timezone, now);
                let ctx = gate::GateContext {
                    store: &store,
                    api_credits: &api_credits,
                    now,
                    runs_today: rt.runs_today,
                    spend_today_usd: rt.spend_today_usd,
                    is_running: false,
                    backoff_until: scheduler::clamp_backoff_until(rt.backoff_until, now),
                    bypass_schedule_checks: false,
                };
                gate::evaluate_gate_with_active(spec, &ctx, &logins).admitted
            })
            .collect()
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
            let pending_cnt = pending_by_bot.get(spec.id.as_str()).copied().unwrap_or(0);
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
        let spec = validate_and_normalize_spec_with_dir(raw_spec, self.inner.extra_store_dir())?;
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

        let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
        let staged = {
            let guard = self.inner.state.lock().await;
            let mut staged = guard.bots_file.clone();
            staged.schema_version = BOTS_SCHEMA_VERSION;
            staged.bots.push(spec.clone());
            staged.runtime.insert(spec.id.clone(), rt.clone());
            staged
        };
        let inner = Arc::clone(&self.inner);
        finish_bot_change(async move {
            let _persist_guard = persist_guard;
            let staged = persist_bots_atomic(&inner.bots_path, staged).await?;
            {
                let mut guard = inner.state.lock().await;
                guard.bots_file = staged;
            }
            let _ = inner.bot_lock_for(&spec.id);
            inner.bump_generation();
            Ok(rt.to_view(spec, 0))
        }).await
    }

    pub async fn reassign_account_pins(&self, removed: &[String], new_id: &str) -> Result<(), BotError> {
        let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
        let mut staged = self.inner.state.lock().await.bots_file.clone();
        let mut changed = false;
        for bot in &mut staged.bots {
            if bot.account_id.as_ref().is_some_and(|id| removed.contains(id)) {
                bot.account_id = Some(new_id.to_owned());
                changed = true;
            }
        }
        if !changed { return Ok(()); }
        let inner = Arc::clone(&self.inner);
        finish_bot_change(async move {
            let _persist_guard = persist_guard;
            let staged = persist_bots_atomic(&inner.bots_path, staged).await?;
            inner.state.lock().await.bots_file = staged;
            inner.bump_generation();
            Ok(())
        }).await
    }

    pub async fn update_bot(&self, id: &str, req: UpdateBotRequest) -> Result<BotView, BotError> {
        // Pausing must work even if the stored spec no longer validates (e.g. its folder is gone or
        // has since become off limits); re-enabling validates in full.
        let only_disables = req.enabled == Some(false)
            && serde_json::to_value(&req)
                .is_ok_and(|v| v.as_object().is_some_and(|fields| fields.len() == 1));
        let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
        let (idx, prev) = {
            let guard = self.inner.state.lock().await;
            let idx = guard
                .bots_file
                .bots
                .iter()
                .position(|b| b.id == id)
                .ok_or(BotError::NotFound)?;
            (idx, guard.bots_file.bots[idx].clone())
        };
        let (spec, rt, pending_cnt, staged, withdrawn) = {
            let was_enabled = prev.enabled;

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
            let min_updated = prev.updated_at + chrono::Duration::microseconds(1);
            updated.updated_at = if now > prev.updated_at {
                now
            } else {
                min_updated
            };
            let spec = if only_disables {
                updated.normalized()
            } else {
                validate_and_normalize_spec_with_dir(updated, self.inner.extra_store_dir())?
            };
            let guard = self.inner.state.lock().await;
            let mut staged = guard.bots_file.clone();
            let withdrawn = if spec.enabled {
                WithdrawnItems::default()
            } else {
                withdraw_pending_items(
                    &mut staged.needs_you,
                    &spec.id,
                    &self.inner.resolving_item_ids(),
                    now,
                )
            };
            let pending_cnt = count_pending_for_bot(&staged.needs_you, &spec.id);
            let mut rt = guard.runtime_for_edit(&prev, &spec, now);

            if !spec.enabled {
                rt.clear_deferral();
                if rt.active_run_id.is_none() {
                    rt.status = BotStatus::Paused;
                }
            } else {
                if rt.next_run_at.is_none() {
                    rt.next_run_at = scheduler::compute_next_run(&spec.schedule, now)
                        .map_err(BotError::Validation)?;
                }
                if !was_enabled {
                    rt.consecutive_failures = 0;
                    rt.last_gate_denial = None;
                    if rt.active_run_id.is_none() {
                        rt.status = idle_or_needs_you_status(true, pending_cnt);
                    }
                }
            }

            staged.schema_version = BOTS_SCHEMA_VERSION;
            staged.bots[idx] = spec.clone();
            staged.runtime.insert(spec.id.clone(), rt.clone());
            (spec, rt, pending_cnt, staged, withdrawn)
        };

        let inner = Arc::clone(&self.inner);
        finish_bot_change(async move {
            let staged = persist_bots_atomic(&inner.bots_path, staged).await?;
            {
                let mut guard = inner.state.lock().await;
                guard.bots_file = staged;
                inner.refresh_worktree_state(&guard);
                if spec.enabled {
                    inner
                        .cancel_expire_after_resolve(&guard.bots_file.needs_you, &spec.id);
                }
            }
            // A response that already bailed out is picked up by the next `expire_needs_you` tick.
            inner.mark_expire_after_resolve(withdrawn.resolving);
            inner.bump_generation();
            drop(persist_guard);

            inner.retract_needs_you(&withdrawn.expired);
            Ok(rt.to_view(spec, pending_cnt))
        }).await
    }

    pub async fn delete_bot(&self, id: &str) -> Result<(), BotError> {
        let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
        let (staged_bots, staged_runs, worktrees_to_remove, withdrawn_ids, resolving_own_ids) = {
            let guard = self.inner.state.lock().await;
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

            let resolving_ids = self.inner.resolving_item_ids();
            let mut resolving_worktrees = HashSet::new();
            let mut expected_by_path: HashMap<String, Option<String>> = HashMap::new();
            for item in &guard.bots_file.needs_you {
                if let Some(wt) = item
                    .worktree_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if item.expected_gitfile.is_some() || !expected_by_path.contains_key(wt) {
                        expected_by_path.insert(wt.to_owned(), item.expected_gitfile.clone());
                    }
                    if resolving_ids.contains(&item.id) {
                        resolving_worktrees.insert(wt.to_owned());
                    }
                }
            }

            let mut worktrees = Vec::new();
            for item in guard.bots_file.needs_you.iter().filter(|i| i.bot_id == id) {
                if resolving_ids.contains(&item.id) {
                    continue;
                }
                if let Some(wt) = item
                    .worktree_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !resolving_worktrees.contains(*s))
                {
                    push_unique_worktree(
                        &mut worktrees,
                        Some(wt),
                        item.expected_gitfile.as_deref(),
                    );
                }
            }
            for run in guard.runs_file.runs.iter().filter(|r| r.bot_id == id) {
                if run
                    .needs_you_id
                    .as_deref()
                    .is_some_and(|ny_id| resolving_ids.contains(ny_id))
                {
                    continue;
                }
                if let Some(wt) = run
                    .worktree_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !resolving_worktrees.contains(*s))
                {
                    let exp = expected_by_path.get(wt).and_then(|v| v.as_deref());
                    push_unique_worktree(&mut worktrees, Some(wt), exp);
                }
            }

            let mut staged_bots = guard.bots_file.clone();
            staged_bots.schema_version = BOTS_SCHEMA_VERSION;
            staged_bots.bots.try_remove(idx).ok_or(BotError::NotFound)?;
            staged_bots.runtime.remove(id);
            staged_bots
                .needs_you
                .retain(|item| item.bot_id != id || resolving_ids.contains(&item.id));

            let had_runs = guard.runs_file.runs.iter().any(|r| r.bot_id == id);
            let staged_runs = if had_runs {
                let mut sr = guard.runs_file.clone();
                sr.schema_version = BOTS_SCHEMA_VERSION;
                sr.runs.retain(|r| r.bot_id != id);
                Some(sr)
            } else {
                None
            };

            let (resolving_own, withdrawn): (Vec<String>, Vec<String>) = guard
                .bots_file
                .needs_you
                .iter()
                .filter(|i| i.bot_id == id && i.status == NeedsYouStatus::Pending)
                .map(|i| i.id.clone())
                .partition(|item_id| resolving_ids.contains(item_id));

            (staged_bots, staged_runs, worktrees, withdrawn, resolving_own)
        };

        let id = id.to_owned();
        let inner = Arc::clone(&self.inner);
        finish_bot_change(async move {
            let staged_bots = persist_bots_atomic(&inner.bots_path, staged_bots).await?;
            let history_result = match staged_runs {
                Some(sr) => persist_runs_atomic(&inner.runs_path, sr).await.map(drop),
                None => Ok(()),
            };
            if let Err(err) = &history_result {
                // Keep the bot and its reviews on a failed delete. If even
                // rollback fails, never run a bot already deleted on disk.
                let original = inner.state.lock().await.bots_file.clone();
                if persist_bots_atomic(&inner.bots_path, original).await.is_ok() {
                    return history_result;
                }
                tracing::error!("Deleted bot, but could not remove its history: {err}");
            }

            {
                let mut guard = inner.state.lock().await;
                guard.runs_file.runs.retain(|r| r.bot_id != id);
                guard.bots_file = staged_bots;
                inner.refresh_worktree_state(&guard);
            }
            inner.mark_expire_after_resolve(resolving_own_ids);
            inner.remove_bot_lock(&id);
            inner.bump_generation();
            drop(persist_guard);

            inner.retract_needs_you(&withdrawn_ids);
            remove_worktrees_best_effort(worktrees_to_remove).await;
            history_result
        }).await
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
            guard
                .bots_file
                .needs_you
                .iter()
                .cloned()
                .map(sanitize_needs_you_for_wire)
                .collect()
        } else {
            guard
                .bots_file
                .needs_you
                .iter()
                .filter(|item| item.status == NeedsYouStatus::Pending)
                .cloned()
                .map(sanitize_needs_you_for_wire)
                .collect()
        };
        NeedsYouListResponse {
            items,
            pending_count,
        }
    }

    /// Answers a `Needs You` item. Once accepted, the response runs to the end in its own task: a
    /// caller that goes away meanwhile (disconnect, timeout) only misses the result, and can never
    /// leave a worktree merged on disk while its item still says `Pending`.
    pub async fn respond_needs_you(
        &self,
        item_id: &str,
        req: RespondNeedsYouRequest,
    ) -> Result<RespondNeedsYouResponse, BotError> {
        let action_id = req.action_id.trim().to_owned();
        if action_id.is_empty() {
            return Err(BotError::Validation("action_id must not be empty".to_owned()));
        }
        let item_guard = ResolvingItemGuard::try_acquire(&self.inner, item_id)?;

        let mgr = self.clone();
        let item_id = item_id.to_owned();
        tokio::spawn(async move {
            let result = mgr
                .respond_needs_you_inner(item_guard, action_id, req.note)
                .await;
            // The bot may have been disabled or deleted meanwhile; nothing else would clear an item
            // this response failed (or declined, via snooze) to settle.
            if mgr.inner.expire_after_resolve_ids().contains(&item_id) {
                let _ = mgr.expire_needs_you(Utc::now()).await;
            }
            result
        })
        .await
        .map_err(|e| BotError::Internal(format!("needs_you response task failed: {e}")))?
    }

    /// Settles the item claimed by `item_guard`, which is released as soon as this returns. Must not
    /// be cancelled halfway, so it is only called from the task in [`Self::respond_needs_you`].
    async fn respond_needs_you_inner(
        &self,
        item_guard: ResolvingItemGuard,
        action_id: String,
        note: Option<String>,
    ) -> Result<RespondNeedsYouResponse, BotError> {
        let item_id = item_guard.item_id.as_str();

        let snapshot_item = {
            // Waits out an expiry, pause or deletion that was staged before the item was claimed but
            // is not committed yet. Anything staged later sees the claim and leaves the item alone.
            let _persist_guard = self.inner.persist_lock.lock().await;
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

        let clean_note = note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| crate::vault::redact_secrets_in_text(s).0);

        // Removed only after the outcome is on disk. Merging the same worktree again is harmless but
        // a deleted one cannot be merged, so a merge that was never recorded can simply be retried.
        let mut worktrees_to_remove = Vec::new();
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
                let expected_gitfile = snapshot_item.expected_gitfile.clone();
                let run_id = snapshot_item.run_id.clone();
                worktrees_to_remove.push((wt_path.clone(), expected_gitfile.clone()));
                let merge_res = tokio::task::spawn_blocking(move || {
                    let message = runner::merge_verified_worktree_into_base(
                        Path::new(&wt_path),
                        expected_gitfile.as_deref(),
                        &run_id,
                    )?;
                    Ok::<String, String>(message)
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
                    let expected_gitfile = snapshot_item.expected_gitfile.clone();
                    let remove_res = tokio::task::spawn_blocking(move || {
                        runner::remove_verified_worktree_force(
                            &wt_path,
                            expected_gitfile.as_deref(),
                        )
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
            "dismiss" => {
                if let Some(wt_path) = snapshot_item
                    .worktree_path
                    .clone()
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty())
                {
                    worktrees_to_remove.push((wt_path, snapshot_item.expected_gitfile.clone()));
                }
                (
                    NeedsYouStatus::Dismissed,
                    Some("Dismissed.".to_owned()),
                    None,
                )
            }
            "snooze_4h" => (
                NeedsYouStatus::Pending,
                Some("Snoozed by 4 hours.".to_owned()),
                Some(chrono::Duration::hours(4)),
            ),
            _ => {
                if snapshot_item.worktree_path.is_some() {
                    return Err(BotError::Conflict(
                        "worktree decision requires merge_worktree, discard_worktree, or dismiss"
                            .to_owned(),
                    ));
                }
                (
                    NeedsYouStatus::Resolved,
                    Some("Acknowledged.".to_owned()),
                    None,
                )
            }
        };

        let now = Utc::now();
        let persist_guard = self.inner.persist_lock.lock().await;
        let (updated_item, staged) = {
            let guard = self.inner.state.lock().await;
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
                item.expires_at = Some(models::saturating_add_utc(base, delta));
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
            (updated_item, staged)
        };

        let staged = persist_bots_atomic(&self.inner.bots_path, staged).await?;
        {
            let mut guard = self.inner.state.lock().await;
            guard.bots_file = staged;
            self.inner.refresh_worktree_state(&guard);
        }
        self.inner.bump_generation();
        drop(persist_guard);
        remove_worktrees_best_effort(worktrees_to_remove).await;

        if updated_item.status != NeedsYouStatus::Pending {
            self.inner.retract_needs_you(std::slice::from_ref(&updated_item.id));
        }
        Ok(RespondNeedsYouResponse {
            ok: true,
            item: sanitize_needs_you_for_wire(updated_item),
            message,
        })
    }

    pub async fn expire_needs_you(&self, now: DateTime<Utc>) -> usize {
        let is_expirable = |item: &NeedsYouItem,
                            resolving_ids: &HashSet<String>,
                            orphaned_ids: &HashSet<String>| {
            item.status == NeedsYouStatus::Pending
                && !resolving_ids.contains(&item.id)
                && (orphaned_ids.contains(&item.id)
                    || item.expires_at.is_some_and(|exp| exp <= now))
        };
        {
            let guard = self.inner.state.lock().await;
            let resolving_ids = self.inner.resolving_item_ids();
            let orphaned_ids = self.inner.expire_after_resolve_ids();
            let has_expirable = guard
                .bots_file
                .needs_you
                .iter()
                .any(|item| is_expirable(item, &resolving_ids, &orphaned_ids));
            let needs_history_prune = guard.bots_file.needs_you.len() > MAX_NEEDS_YOU_HISTORY;
            if !has_expirable && !needs_history_prune {
                self.inner
                    .forget_settled_orphans(&guard.bots_file.needs_you);
                return 0;
            }
        }

        let _persist_guard = self.inner.persist_lock.lock().await;
        let (staged, expired_ids, worktrees_to_remove) = {
            let guard = self.inner.state.lock().await;
            let resolving_ids = self.inner.resolving_item_ids();
            let orphaned_ids = self.inner.expire_after_resolve_ids();
            let has_expirable = guard
                .bots_file
                .needs_you
                .iter()
                .any(|item| is_expirable(item, &resolving_ids, &orphaned_ids));
            let needs_history_prune = guard.bots_file.needs_you.len() > MAX_NEEDS_YOU_HISTORY;
            if !has_expirable && !needs_history_prune {
                return 0;
            }

            let mut staged = guard.bots_file.clone();
            staged.schema_version = BOTS_SCHEMA_VERSION;
            let mut expired_ids = Vec::new();
            let mut affected_bots = HashSet::new();
            let mut worktrees = Vec::new();

            for item in &mut staged.needs_you {
                if is_expirable(item, &resolving_ids, &orphaned_ids) {
                    // An item withdrawn only because its bot was turned off keeps its worktree.
                    let bot_exists = staged.bots.iter().any(|b| b.id == item.bot_id);
                    if !bot_exists || item.expires_at.is_some_and(|exp| exp <= now) {
                        push_unique_worktree(
                            &mut worktrees,
                            item.worktree_path.as_deref(),
                            item.expected_gitfile.as_deref(),
                        );
                    }
                    expire_item(item, now);
                    affected_bots.insert(item.bot_id.clone());
                    expired_ids.push(item.id.clone());
                }
            }

            for bot_id in affected_bots {
                sync_bot_needs_you_status(&mut staged, &bot_id);
            }
            for (wt, exp) in prune_needs_you_history(&mut staged.needs_you, &resolving_ids) {
                push_unique_worktree(&mut worktrees, Some(wt.as_str()), exp.as_deref());
            }
            (staged, expired_ids, worktrees)
        };

        if let Ok(staged) = persist_bots_atomic(&self.inner.bots_path, staged).await {
            {
                let mut guard = self.inner.state.lock().await;
                guard.bots_file = staged;
                self.inner
                    .refresh_worktree_state(&guard);
                self.inner
                    .forget_settled_orphans(&guard.bots_file.needs_you);
            }
            self.inner.bump_generation();
            drop(_persist_guard);
            self.inner.retract_needs_you(&expired_ids);
            remove_worktrees_best_effort(worktrees_to_remove).await;
            expired_ids.len()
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
            rt.backoff_until = scheduler::clamp_backoff_until(rt.backoff_until, now);
            (spec, rt)
        };

        self.evaluate_dry_run_for_spec(&spec, &rt, now).await
    }

    pub async fn dry_run_draft(&self, req: CreateBotRequest, bot_id: Option<&str>) -> Result<DryRunResponse, BotError> {
        let now = Utc::now();
        let raw = spec_from_create_request(bot_id.unwrap_or("draft").to_owned(), req, now);
        validate_schedule(&raw.schedule)?;
        let spec = raw.normalized();
        let rt = if let Some(id) = bot_id {
            let guard = self.inner.state.lock().await;
            let prev = guard.bots_file.bots.iter().find(|b| b.id == id).ok_or(BotError::NotFound)?;
            guard.runtime_for_edit(prev, &spec, now)
        } else {
            BotRuntimeState::default()
        };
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
        let logins = self.inner.host.local_logins(&store);
        let gate_decision = gate::evaluate_gate_with_active(spec, &ctx, &logins);
        let next_scheduled_runs = preview_next_scheduled_runs(&spec.schedule, now, rt.next_run_at, 5)?;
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
        self.dispatch_run_at(id, trigger, bypass_schedule, bypass_gate, Utc::now())
            .await
    }

    #[allow(dead_code)]
    pub async fn dispatch_run_at(
        &self,
        id: &str,
        trigger: BotRunTrigger,
        bypass_schedule: bool,
        bypass_gate: bool,
        now: DateTime<Utc>,
    ) -> Result<DispatchRunOutcome, BotError> {
        let req = RunNowRequest {
            bypass_schedule,
            bypass_gate,
            defer_until_reset: false,
        };
        self.dispatch_run_inner(id, trigger, &req, None, false, now)
            .await
    }

    /// Runs a bot on demand. With `defer_until_reset`, a run denied for quota is held until the
    /// next quota reset; the second value is the wake time of the run being held, if any.
    pub async fn run_now(
        &self,
        id: &str,
        req: &RunNowRequest,
    ) -> Result<(DispatchRunOutcome, Option<DateTime<Utc>>), BotError> {
        self.run_now_at(id, req, Utc::now()).await
    }

    pub(crate) async fn run_now_at(
        &self,
        id: &str,
        req: &RunNowRequest,
        now: DateTime<Utc>,
    ) -> Result<(DispatchRunOutcome, Option<DateTime<Utc>>), BotError> {
        let outcome = self
            .dispatch_run_inner(id, BotRunTrigger::Manual, req, None, false, now)
            .await?;
        let deferred_until = match &outcome {
            DispatchRunOutcome::Denied { gate }
                if req.defer_until_reset && gate.deny_reason.is_some_and(is_deferrable_denial) =>
            {
                self.get_bot(id).await?.deferred_until
            }
            _ => None,
        };
        Ok((outcome, deferred_until))
    }

    pub(crate) async fn dispatch_scheduled_run_at(
        &self,
        id: &str,
        trigger: BotRunTrigger,
        planned_next_run_at: Option<DateTime<Utc>>,
        in_wake_grace: bool,
        now: DateTime<Utc>,
    ) -> Result<DispatchRunOutcome, BotError> {
        self.dispatch_run_inner(
            id,
            trigger,
            &RunNowRequest::default(),
            Some(planned_next_run_at),
            in_wake_grace,
            now,
        )
        .await
    }

    /// Decides what a denial means for the bot's held run: scheduled runs are held when quota comes
    /// back before their next regular slot, manual ones only when asked to.
    #[allow(clippy::too_many_arguments)]
    fn plan_deferral(
        &self,
        spec: &BotSpec,
        trigger: BotRunTrigger,
        defer_until_reset: bool,
        was_held: bool,
        deny_reason: Option<GateDenyReason>,
        store: &PersistedStore,
        logins: &gate::LocalLogins,
        planned_next_run_at: Option<Option<DateTime<Utc>>>,
        now: DateTime<Utc>,
    ) -> DeferralUpdate {
        let scheduled = matches!(trigger, BotRunTrigger::Scheduled | BotRunTrigger::CatchUp);
        if !scheduled && !defer_until_reset {
            return DeferralUpdate::Keep;
        }
        let without_hold = if scheduled {
            DeferralUpdate::Clear
        } else {
            DeferralUpdate::Keep
        };
        if scheduled
            && spec.enabled
            && was_held
            && deny_reason == Some(GateDenyReason::NoMatchingAccounts)
            && store.accounts.iter().any(|acc| {
                !acc.enabled
                    && spec.provider.is_none_or(|p| p == acc.provider)
                    && spec
                        .account_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_none_or(|id| id == acc.id)
                    && !gate::is_inactive_principal(spec, acc, logins)
            })
        {
            let retry_at = models::saturating_add_utc(now, chrono::Duration::minutes(15));
            let next_slot = planned_next_run_at.unwrap_or_else(|| {
                scheduler::compute_next_run(&spec.schedule, now)
                    .ok()
                    .flatten()
            });
            return if next_slot.is_some_and(|slot| retry_at >= slot) {
                without_hold
            } else {
                DeferralUpdate::HoldUntil(retry_at)
            };
        }
        if !spec.enabled || !deny_reason.is_some_and(is_deferrable_denial) {
            return without_hold;
        }
        let Some(earliest_reset) = gate::earliest_quota_reset(spec, store, logins, now)
        else {
            return without_hold;
        };
        if scheduled {
            let next_slot = planned_next_run_at.unwrap_or_else(|| {
                scheduler::compute_next_run(&spec.schedule, now)
                    .ok()
                    .flatten()
            });
            if next_slot.is_some_and(|slot| earliest_reset >= slot) {
                return without_hold;
            }
        }
        // Reset times come from the providers; a bogus one must not take the scheduler loop down.
        DeferralUpdate::HoldUntil(models::saturating_add_utc(
            earliest_reset,
            chrono::Duration::seconds(scheduler::DEFERRED_WAKE_BUFFER_SECS),
        ))
    }

    async fn dispatch_run_inner(
        &self,
        id: &str,
        trigger: BotRunTrigger,
        req: &RunNowRequest,
        planned_next_run_at: Option<Option<DateTime<Utc>>>,
        in_wake_grace: bool,
        now: DateTime<Utc>,
    ) -> Result<DispatchRunOutcome, BotError> {
        let &RunNowRequest {
            bypass_schedule,
            bypass_gate,
            defer_until_reset,
        } = req;
        let check_shutdown = || {
            if *self.inner.cancel_rx.borrow() {
                return Err(BotError::Conflict("bot manager is shutting down".to_owned()));
            }
            Ok(())
        };
        check_shutdown()?;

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
            rt.backoff_until = scheduler::clamp_backoff_until(rt.backoff_until, now);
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

        let evaluate = async || {
            let store = self.inner.host.store_snapshot().await;
            let api_credits = self.inner.host.api_credit_summaries(now).await;
            let logins = self.inner.host.local_logins(&store);
            let ctx = gate::GateContext {
                store: &store,
                api_credits: &api_credits,
                now,
                runs_today: if bypass_schedule || bypass_gate {
                    0
                } else {
                    rt_snapshot.runs_today
                },
                spend_today_usd: rt_snapshot.spend_today_usd,
                is_running: false,
                backoff_until: if bypass_schedule || bypass_gate {
                    None
                } else {
                    rt_snapshot.backoff_until
                },
                bypass_schedule_checks: bypass_schedule || bypass_gate,
            };
            let decision = gate::evaluate_gate_with_active(&spec_snapshot, &ctx, &logins);
            (store, logins, decision)
        };
        let (mut store, mut logins, mut gate_decision) = evaluate().await;
        // In wake grace the slot stays due, and a held run that is still stale is held again for seconds.
        // Refreshing here would poll a failing provider on every tick; the sync after wake and the reset
        // watcher, which backs off, already cover those accounts.
        let retried_every_tick = in_wake_grace
            || (trigger != BotRunTrigger::Manual && rt_snapshot.deferred_until.is_some_and(|at| at <= now));
        if trigger != BotRunTrigger::DryRun && !bypass_gate && !retried_every_tick {
            let stale = gate::stale_quota_accounts(&gate_decision);
            if !stale.is_empty() {
                let refreshes = stale.into_iter().map(|id| self.inner.host.refresh_account_quota(id));
                let _ = tokio::time::timeout(QUOTA_REFRESH_WAIT, futures_util::future::join_all(refreshes)).await;
                (store, logins, gate_decision) = evaluate().await;
                check_shutdown()?;
            }
        }
        let deferral_for = |deny_reason: Option<GateDenyReason>| {
            self.plan_deferral(
                &spec_snapshot,
                trigger,
                defer_until_reset,
                rt_snapshot.deferred_until.is_some(),
                deny_reason,
                &store,
                &logins,
                planned_next_run_at,
                now,
            )
        };

        // Hard safety invariants: NEVER bypass BotDisabled, QuotaDepletedOrBankedTrap,
        // or BelowProtectedCapacity even when `bypass_gate == true`. Another reason can outrank these
        // in the summary, so `resolve_execution_target` checks each account's own denial too.
        let non_bypassable_denial =
            !spec_snapshot.enabled || gate_decision.deny_reason.is_some_and(is_hard_denial);

        if non_bypassable_denial || (!bypass_gate && !gate_decision.admitted) {
            let defer_stale_wake = !bypass_gate
                && matches!(trigger, BotRunTrigger::CatchUp | BotRunTrigger::Scheduled)
                && in_wake_grace
                // A held run has its own retry time; it must not keep a slot due on every tick.
                && rt_snapshot.deferred_until.is_none()
                // A depleted account can outrank a stale one in the summary.
                && !gate::stale_quota_accounts(&gate_decision).is_empty();
            if defer_stale_wake {
                self.record_deferred_wake_denial(id, &gate_decision, now).await;
            } else {
                let deferral = deferral_for(gate_decision.deny_reason);
                self.record_gate_denial(
                    &spec_snapshot,
                    trigger,
                    &gate_decision,
                    planned_next_run_at,
                    deferral,
                    now,
                )
                .await;
            }
            drop(bot_guard);
            return Ok(DispatchRunOutcome::Denied {
                gate: gate_decision,
            });
        }

        let Some((provider, account_id, account_label)) =
            resolve_execution_target(&spec_snapshot, &gate_decision, &store, &logins)
        else {
            let fallback_reason = [
                GateDenyReason::QuotaDepletedOrBankedTrap,
                GateDenyReason::BelowProtectedCapacity,
            ]
            .into_iter()
            .find(|&reason| gate_decision.candidates.iter().any(|c| c.deny_reason == Some(reason)))
            .or(gate_decision.deny_reason)
            .unwrap_or(GateDenyReason::NoMatchingAccounts);
            let denied_gate = GateDecision::deny(
                fallback_reason,
                gate_decision.candidates.clone(),
                now,
            );
            let deferral = deferral_for(denied_gate.deny_reason);
            self.record_gate_denial(
                &spec_snapshot,
                trigger,
                &denied_gate,
                planned_next_run_at,
                deferral,
                now,
            )
            .await;
            drop(bot_guard);
            return Ok(DispatchRunOutcome::Denied { gate: denied_gate });
        };

        let Ok(sem_permit) = Arc::clone(&self.inner.global_sem).try_acquire_owned() else {
            drop(bot_guard);
            return Ok(DispatchRunOutcome::ConcurrencyLimited);
        };

        let run_id = Uuid::new_v4().to_string();
        let (persist_guard, spec, staged) = {
            let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
            let (spec, staged) = {
                let guard = self.inner.state.lock().await;
                let Some(spec) = guard.bots_file.bots.iter().find(|b| b.id == id).cloned() else {
                    return Err(BotError::NotFound);
                };
                if !spec.enabled {
                    let disabled_gate = GateDecision::deny(
                        GateDenyReason::BotDisabled,
                        gate_decision.candidates.clone(),
                        now,
                    );
                    return Ok(DispatchRunOutcome::Denied {
                        gate: disabled_gate,
                    });
                }
                if spec.updated_at != spec_snapshot.updated_at {
                    return Err(BotError::Conflict(
                        "bot spec was modified during gate evaluation; retry run".to_owned(),
                    ));
                }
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
                rt.backoff_until = scheduler::clamp_backoff_until(rt.backoff_until, now);
                rt.active_run_id = Some(run_id.clone());
                rt.clear_deferral();
                rt.status = BotStatus::Running;
                rt.last_gate_denial = None;
                rt.runs_today = rt.runs_today.saturating_add(1);
                if spec.enabled {
                    if let Some(planned) = planned_next_run_at {
                        rt.next_run_at = planned;
                    } else if rt.next_run_at.is_none_or(|next| next <= now) {
                        rt.next_run_at = scheduler::compute_next_run(&spec.schedule, now)
                            .ok()
                            .flatten();
                    }
                }
                (spec, staged)
            };
            (persist_guard, spec, staged)
        };
        check_shutdown()?;
        let active_guard = ActiveRunGuard::acquire(Arc::clone(&self.inner));
        let mgr = self.clone();
        finish_bot_change(async move {
            let staged = persist_bots_atomic(&mgr.inner.bots_path, staged).await?;
            mgr.inner.state.lock().await.bots_file = staged;
            mgr.inner.bump_generation();
            drop(persist_guard);

            let req = runner::RunRequest {
                bot: spec,
                run_id: run_id.clone(),
                trigger,
                provider,
                account_id,
                account_label,
                gate_snapshot: Some(gate_decision.clone()),
            };
            mgr.spawn_run(req, active_guard, bot_guard, sem_permit);
            Ok(DispatchRunOutcome::Started { run_id, gate: Some(gate_decision) })
        }).await
    }

    fn spawn_run(
        &self,
        req: runner::RunRequest,
        active_guard: ActiveRunGuard,
        bot_guard: tokio::sync::OwnedMutexGuard<()>,
        sem_permit: tokio::sync::OwnedSemaphorePermit,
    ) {
        let inner = Arc::clone(&self.inner);
        let cancel_rx = self.cancel_receiver();
        let bins = inner.bins.read().unwrap_or_else(|e| e.into_inner()).clone();
        tokio::spawn(async move {
            // Declared first so `_bot_guard` and `_sem_permit` drop BEFORE `_active_guard`
            // decrements `active_runs` (AcqRel), guaranteeing permits are free once `active_run_count() == 0`.
            let _active_guard = active_guard;
            let _sem_permit = sem_permit;
            let _bot_guard = bot_guard;

            let started_at = Utc::now();
            let started_mono = Instant::now();
            let run = async {
                let api_proxy_token = runner::requires_api_credit_proxy(&req.bot)
                    .then(|| inner.host.api_proxy_token())
                    .flatten()
                    .zip(req.account_id.as_deref())
                    .and_then(|(proxy, id)| crate::api_credits::mint_bot_run_token(&proxy, id));
                let before = if api_proxy_token.is_some() {
                    settled_credit_spend(&*inner.host, req.account_id.as_deref()).await
                } else {
                    None
                };
                let mut exec = runner::execute_bot_run_inner(
                    req.clone(),
                    &bins,
                    cancel_rx,
                    std::time::Duration::from_secs(req.bot.clamped_timeout_secs()),
                    api_proxy_token,
                    Some(&inner),
                )
                .await;
                // The proxy can settle tool calls even when the CLI exits without stdout.
                if let Some((cycle, start)) = before
                    && let Some((end_cycle, end)) =
                        settled_credit_spend(&*inner.host, req.account_id.as_deref()).await
                {
                    // A new cycle starts from zero with its first request, which this run made.
                    let spent = if cycle == end_cycle { end - start } else { end };
                    let cost = &mut exec.record.est_cost_usd;
                    if spent > 0.0 { *cost = Some(cost.unwrap_or_default().max(spent)); }
                }
                exec
            };
            // A panic must still finalize the run, or the bot would stay `Running` forever.
            let exec = match std::panic::AssertUnwindSafe(run).catch_unwind().await {
                Ok(exec) => exec,
                Err(_) => {
                    tracing::error!(bot_id = %req.bot.id, "bot execution task panicked");
                    runner::panicked_execution(&req, started_at, started_mono)
                }
            };
            finalize_bot_run(
                &inner,
                &req.bot,
                &req.run_id,
                req.trigger,
                req.provider,
                req.gate_snapshot.expect("admitted run has a gate decision"),
                exec,
            )
            .await;
        });
    }

    async fn record_deferred_wake_denial(
        &self,
        bot_id: &str,
        gate_decision: &GateDecision,
        now: DateTime<Utc>,
    ) {
        let _persist_guard = self.inner.persist_lock.lock().await;
        let staged = {
            let guard = self.inner.state.lock().await;
            let Some(spec) = guard.bots_file.bots.iter().find(|b| b.id == bot_id) else {
                return;
            };
            let current = guard.bots_file.runtime.get(bot_id);
            let pending_cnt = count_pending_for_bot(&guard.bots_file.needs_you, bot_id);
            let mut rt = current.cloned().unwrap_or_default();
            rt.reset_daily_if_needed(&spec.schedule.timezone, now);
            rt.last_gate_denial = gate_decision.deny_reason;
            if rt.active_run_id.is_none() {
                rt.status = if !spec.enabled {
                    BotStatus::Paused
                } else if pending_cnt > 0 {
                    BotStatus::NeedsYou
                } else {
                    BotStatus::BlockedByGate
                };
            }
            if current.is_some_and(|cur| runtime_eq(cur, &rt)) {
                return;
            }
            let mut staged = guard.bots_file.clone();
            staged.schema_version = BOTS_SCHEMA_VERSION;
            staged.runtime.insert(bot_id.to_owned(), rt);
            staged
        };
        if let Ok(staged) = persist_bots_atomic(&self.inner.bots_path, staged).await {
            let mut guard = self.inner.state.lock().await;
            guard.bots_file = staged;
            self.inner.bump_generation();
        }
    }

    async fn record_gate_denial(
        &self,
        spec_snapshot: &BotSpec,
        trigger: BotRunTrigger,
        gate_decision: &GateDecision,
        planned_next_run_at: Option<Option<DateTime<Utc>>>,
        deferral: DeferralUpdate,
        now: DateTime<Utc>,
    ) {
        let bot_id = spec_snapshot.id.as_str();
        let persist_guard = Arc::clone(&self.inner.persist_lock).lock_owned().await;
        let (staged_bots, staged_runs) = {
            let guard = self.inner.state.lock().await;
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
            rt.backoff_until = scheduler::clamp_backoff_until(rt.backoff_until, now);
            rt.last_gate_denial = gate_decision.deny_reason;
            rt.last_outcome = Some(BotRunOutcome::SkippedByGate);
            let same_spec = spec.updated_at == spec_snapshot.updated_at;
            if same_spec {
                match deferral {
                    DeferralUpdate::HoldUntil(at) if spec.enabled => {
                        rt.deferred_until = Some(at);
                        rt.deferred_reason = gate_decision.deny_reason.map(|r| r.as_str().to_owned());
                    }
                    DeferralUpdate::Keep => {}
                    DeferralUpdate::Clear | DeferralUpdate::HoldUntil(_) => rt.clear_deferral(),
                }
            }
            if rt.active_run_id.is_none() {
                rt.status = if !spec.enabled {
                    BotStatus::Paused
                } else if pending_cnt > 0 {
                    BotStatus::NeedsYou
                } else {
                    BotStatus::BlockedByGate
                };
            }
            if same_spec && spec.enabled
                && matches!(trigger, BotRunTrigger::Scheduled | BotRunTrigger::CatchUp)
            {
                if let Some(planned) = planned_next_run_at {
                    rt.next_run_at = planned;
                } else if rt.next_run_at.is_none_or(|next| next <= now) {
                    rt.next_run_at = scheduler::compute_next_run(&spec.schedule, now)
                        .ok()
                        .flatten();
                }
            }

            let staged_runs = if trigger != BotRunTrigger::DryRun
                && gate_decision.deny_reason != Some(GateDenyReason::AlreadyRunning)
            {
                let reason_label = gate_decision
                    .deny_reason
                    .map_or("gate_denied", GateDenyReason::as_str);
                let mut sr = guard.runs_file.clone();
                sr.schema_version = BOTS_SCHEMA_VERSION;

                // Coalesce consecutive identical `SkippedByGate` records for this bot so periodic
                // gate holds never evict real execution history (`MAX_RUN_HISTORY_PER_BOT = 50`).
                let coalesced_id = sr
                    .runs
                    .iter_mut()
                    .find(|r| r.bot_id == spec.id)
                    .and_then(|latest| {
                        let same_denial = latest.outcome == BotRunOutcome::SkippedByGate
                            && latest.trigger == trigger
                            && latest
                                .gate_decision
                                .as_ref()
                                .and_then(|g| g.deny_reason)
                                == gate_decision.deny_reason;
                        if !same_denial {
                            return None;
                        }
                        let prev_count = parse_coalesced_skip_count(&latest.summary).unwrap_or(1);
                        let next_count = prev_count.saturating_add(1);
                        latest.bot_name = spec.name.clone();
                        latest.provider = spec.provider;
                        latest.account_id = spec.account_id.clone();
                        latest.model = spec.model.clone();
                        latest.started_at = now;
                        latest.finished_at = Some(now);
                        latest.summary =
                            format!("Skipped by quota gate ({reason_label}) [x{next_count}]");
                        latest.gate_decision = Some(gate_decision.clone());
                        Some(latest.id.clone())
                    });

                let run_id = if let Some(existing_id) = coalesced_id {
                    existing_id
                } else {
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
                    let id = skipped_record.id.clone();
                    sr.runs.insert(0, skipped_record);
                    id
                };
                rt.last_run_at = Some(now);
                rt.last_run_id = Some(run_id);

                enforce_run_retention(&mut sr.runs);
                Some(sr)
            } else {
                None
            };

            (staged_bots, staged_runs)
        };

        let inner = Arc::clone(&self.inner);
        let _ = finish_bot_change(async move {
            let _persist_guard = persist_guard;
            let persisted_runs = match staged_runs {
                Some(sr) => persist_runs_atomic(&inner.runs_path, sr).await.ok(),
                None => None,
            };
            let persisted_bots = persist_bots_atomic(&inner.bots_path, staged_bots)
                .await
                .ok();

            let mut guard = inner.state.lock().await;
            if let Some(sr) = persisted_runs {
                guard.runs_file = sr;
                inner.refresh_worktree_state(&guard);
            }
            if let Some(sb) = persisted_bots {
                guard.bots_file = sb;
                inner.bump_generation();
            }
            Ok(())
        }).await;
    }

    pub(crate) fn note_scheduler_tick(&self, now: DateTime<Utc>) -> bool {
        self.inner.quota_signal.store(false, Ordering::Release);
        let mut clock = self
            .inner
            .scheduler_clock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let wake_at = match *clock {
            None => now,
            Some((last_tick, prev_wake)) => {
                let delta = (now - last_tick).num_seconds();
                if !(0..=scheduler::WAKE_GAP_DETECT_SECS).contains(&delta) {
                    now
                } else {
                    prev_wake
                }
            }
        };
        *clock = Some((now, wake_at));
        let since_wake = (now - wake_at).num_seconds();
        (0..=scheduler::WAKE_STALE_QUOTA_GRACE_SECS).contains(&since_wake)
    }

    #[allow(dead_code)]
    pub async fn snapshot_for_scheduler(&self) -> Vec<(BotSpec, BotRuntimeState)> {
        self.snapshot_for_scheduler_at(Utc::now()).await
    }

    pub async fn snapshot_for_scheduler_at(
        &self,
        now: DateTime<Utc>,
    ) -> Vec<(BotSpec, BotRuntimeState)> {
        let guard = self.inner.state.lock().await;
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

    /// Plans every bot at `now` under a single state lock, cloning only bots that need work this
    /// tick. Each entry carries its runtime (with `backoff_until` clamped), the planned action, and
    /// whether the clamp changed `backoff_until`.
    pub(crate) async fn plan_scheduler_tick_at(
        &self,
        now: DateTime<Utc>,
    ) -> Vec<(BotSpec, BotRuntimeState, scheduler::DueAction, bool)> {
        let guard = self.inner.state.lock().await;
        let default_rt = BotRuntimeState::default();
        let mut planned = Vec::new();
        for spec in &guard.bots_file.bots {
            let current = guard
                .bots_file
                .runtime
                .get(&spec.id)
                .unwrap_or(&default_rt);
            let clamped_backoff = scheduler::clamp_backoff_until(current.backoff_until, now);
            let backoff_clamped = clamped_backoff != current.backoff_until;
            let mut rt = Cow::Borrowed(current);
            if backoff_clamped {
                rt.to_mut().backoff_until = clamped_backoff;
            }
            let action = scheduler::plan_due_action(spec, &rt, now);
            if backoff_clamped || action != scheduler::DueAction::NotDue {
                planned.push((spec.clone(), rt.into_owned(), action, backoff_clamped));
            }
        }
        planned
    }

    #[allow(dead_code)]
    pub async fn apply_scheduler_runtime(
        &self,
        planned: &BotSpec,
        rt: BotRuntimeState,
    ) -> Result<(), BotError> {
        self.apply_scheduler_runtime_at(planned, rt, Utc::now())
            .await
    }

    pub async fn apply_scheduler_runtime_at(
        &self,
        planned: &BotSpec,
        rt: BotRuntimeState,
        now: DateTime<Utc>,
    ) -> Result<(), BotError> {
        let bot_id = planned.id.as_str();
        let _persist_guard = self.inner.persist_lock.lock().await;
        let staged = {
            let guard = self.inner.state.lock().await;
            let Some(spec) = guard.bots_file.bots.iter().find(|b| b.id == bot_id) else {
                return Err(BotError::NotFound);
            };
            // Saved while a run waited for its quota: the next tick plans the new schedule.
            if spec.updated_at != planned.updated_at {
                return Ok(());
            }

            let current = guard
                .bots_file
                .runtime
                .get(bot_id)
                .cloned()
                .unwrap_or_default();
            let mut merged = current.clone();
            merged.next_run_at = if spec.enabled
                && !matches!(spec.schedule.schedule, BotScheduleKind::ManualOnly)
            {
                rt.next_run_at
            } else {
                None
            };
            if merged.backoff_until.is_none() && rt.backoff_until.is_some() {
                merged.backoff_until = rt.backoff_until;
            }
            merged.backoff_until = scheduler::clamp_backoff_until(merged.backoff_until, now);
            if runtime_eq(&current, &merged) {
                return Ok(());
            }

            let mut staged = guard.bots_file.clone();
            staged.schema_version = BOTS_SCHEMA_VERSION;
            staged.runtime.insert(bot_id.to_owned(), merged);
            staged
        };

        let staged = persist_bots_atomic(&self.inner.bots_path, staged).await?;
        {
            let mut guard = self.inner.state.lock().await;
            guard.bots_file = staged;
        }
        self.inner.bump_generation();
        Ok(())
    }
}

async fn settled_credit_spend(
    host: &dyn BotHost,
    account_id: Option<&str>,
) -> Option<(Option<String>, f64)> {
    let id = account_id?;
    let store = host.store_snapshot().await;
    let vault = store.api_credit_vaults.get(id)?;
    if !vault.spent_usd.is_finite() || vault.spent_usd < 0.0 || !store.accounts.iter().any(|a| a.id == id) {
        return None;
    }
    Some((vault.cycle_key.clone(), vault.spent_usd))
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

    let mut prepared_needs_you = needs_you.map(|mut item| {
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
    let mut evicted_worktrees: Vec<(String, Option<String>)> = Vec::new();

    {
        let _persist_guard = inner.persist_lock.lock().await;
        let (runs_to_persist, bots_to_persist) = {
            let mut guard = inner.state.lock().await;
            let resolving_ids = inner.resolving_item_ids();
            let current_spec = guard
                .bots_file
                .bots
                .iter()
                .find(|b| b.id == bot_snapshot.id)
                .cloned();

            // Disabled or deleted mid-run: never surface the item. A deleted bot takes its worktree
            // with it; a disabled one keeps it, and the run record says where it is.
            if !current_spec.as_ref().is_some_and(|spec| spec.enabled)
                && let Some(item) = prepared_needs_you.take()
            {
                record.needs_you_id = None;
                if record.outcome == BotRunOutcome::NeedsYou {
                    record.outcome = BotRunOutcome::Cancelled;
                }
                if current_spec.is_some() {
                    record.summary = format!(
                        "Bot was turned off during this run; its worktree changes were kept. {}",
                        record.summary
                    );
                } else {
                    push_unique_worktree(
                        &mut evicted_worktrees,
                        item.worktree_path.as_deref(),
                        item.expected_gitfile.as_deref(),
                    );
                }
            }

            let runs_to_persist = if current_spec.is_some() {
                let runs_file = &mut guard.runs_file;
                runs_file.schema_version = BOTS_SCHEMA_VERSION;
                runs_file.runs.insert(0, record.clone());
                enforce_run_retention(&mut runs_file.runs);
                Some(runs_file.clone())
            } else {
                None
            };

            let bots_to_persist = if let Some(spec) = current_spec {
                // Always commit finalized runtime state in memory before disk I/O so a transient
                // fsync error can never wedge `rt.active_run_id` in `BotStatus::Running`.
                let bots_file = &mut guard.bots_file;
                bots_file.schema_version = BOTS_SCHEMA_VERSION;

                if let Some(ref ny_item) = prepared_needs_you {
                    bots_file.needs_you.insert(0, ny_item.clone());
                    for (wt, exp) in prune_needs_you_history(&mut bots_file.needs_you, &resolving_ids) {
                        push_unique_worktree(&mut evicted_worktrees, Some(wt.as_str()), exp.as_deref());
                    }
                    if spec.notify_on_needs_you {
                        notify_ny = Some(sanitize_needs_you_for_wire(ny_item.clone()));
                    }
                } else if record.outcome == BotRunOutcome::Success && spec.notify_on_success {
                    notify_success = true;
                }

                let pending_cnt = count_pending_for_bot(&bots_file.needs_you, &spec.id);
                let rt = bots_file.runtime.entry(spec.id.clone()).or_default();
                rt.reset_daily_if_needed(&spec.schedule.timezone, finish_now);
                rt.backoff_until = scheduler::clamp_backoff_until(rt.backoff_until, finish_now);
                if rt.active_run_id.as_deref() == Some(run_id) {
                    rt.active_run_id = None;
                    rt.active_worktree_path = None;
                    rt.active_worktree_project = None;
                    rt.active_worktree_gitfile = None;
                    rt.active_worktree_provider = None;
                }
                rt.last_run_at = Some(finish_now);
                rt.last_run_id = Some(record.id.clone());
                rt.last_outcome = Some(record.outcome);
                if let Some(cost) = record.est_cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
                    let started_bucket =
                        local_day_bucket(&spec.schedule.timezone, record.started_at);
                    let finished_bucket = local_day_bucket(&spec.schedule.timezone, finish_now);
                    // Charge the day the run started on. If the wall clock moved back behind the
                    // stored bucket, that bucket is still the one the spend cap is enforced against.
                    if rt.day_bucket.as_deref().is_some_and(|bucket| {
                        bucket == started_bucket || finished_bucket.as_str() < bucket
                    }) {
                        rt.spend_today_usd += cost;
                    }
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
                        // Instant launch/flag/cwd errors that consumed zero quota must not eat up
                        // the user's daily quota-run allowance (`max_runs_per_day`).
                        if record.outcome == BotRunOutcome::Failed && record.est_cost_usd.is_none() {
                            let started_bucket =
                                local_day_bucket(&spec.schedule.timezone, record.started_at);
                            if rt.day_bucket.as_deref() == Some(started_bucket.as_str()) {
                                rt.runs_today = rt.runs_today.saturating_sub(1);
                            }
                        }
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

                inner.bump_generation();
                Some(bots_file.clone())
            } else {
                None
            };

            inner.refresh_worktree_state(&guard);
            (runs_to_persist, bots_to_persist)
        };

        if let Some(staged_runs) = runs_to_persist
            && let Err(err) = persist_runs_atomic(&inner.runs_path, staged_runs).await
        {
            tracing::error!("Failed to persist bot_runs.json: {err}");
        }
        if let Some(staged_bots) = bots_to_persist
            && let Err(err) = persist_bots_atomic(&inner.bots_path, staged_bots).await
        {
            tracing::error!("Failed to persist bots.json: {err}");
        }
        // Serialize publication with response, disable and delete retractions.
        if let Some(ref item) = notify_ny {
            inner.host.notify_needs_you(item);
        }
    }

    if !evicted_worktrees.is_empty() {
        remove_worktrees_best_effort(evicted_worktrees).await;
    }

    if notify_success {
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

#[allow(dead_code)]
fn validate_and_normalize_spec(raw: BotSpec) -> Result<BotSpec, BotError> {
    validate_and_normalize_spec_with_dir(raw, None)
}

fn validate_and_normalize_spec_with_dir(
    mut raw: BotSpec,
    extra_store_dir: Option<&Path>,
) -> Result<BotSpec, BotError> {
    if raw.name.trim().is_empty() {
        return Err(BotError::Validation(
            "bot name must not be empty".to_owned(),
        ));
    }
    raw.model =
        runner::validate_bot_model(raw.model.as_deref()).map_err(BotError::Validation)?;
    let canon_cwd = runner::validate_and_canonicalize_bot_cwd(&raw.cwd, extra_store_dir)
        .map_err(BotError::Validation)?;
    raw.cwd = canon_cwd.to_string_lossy().into_owned();
    if raw.prompt.trim().is_empty() {
        return Err(BotError::Validation(
            "bot prompt must not be empty".to_owned(),
        ));
    }
    if let Some(max_spend) = raw.gate.max_daily_spend_usd
        && (!max_spend.is_finite() || max_spend < 0.0)
    {
        return Err(BotError::Validation(
            "max_daily_spend_usd must be a non-negative finite number".to_owned(),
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
    if !models::is_valid_timezone(&schedule.timezone) {
        return Err(BotError::Validation(
            "unsupported or invalid schedule timezone".to_owned(),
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
        BotScheduleKind::ManualOnly => return Ok(()),
    }
    match scheduler::compute_next_run(schedule, Utc::now()) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(BotError::Validation(
            "schedule matches no upcoming execution slot within search horizon".to_owned(),
        )),
        Err(err) => Err(BotError::Validation(format!("invalid schedule: {err}"))),
    }
}

fn preview_next_scheduled_runs(
    schedule: &BotSchedule,
    from_utc: DateTime<Utc>,
    first: Option<DateTime<Utc>>,
    count: usize,
) -> Result<Vec<DateTime<Utc>>, BotError> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = from_utc;
    if let Some(due) = first && count > 0 {
        cursor = due.max(from_utc);
        out.push(cursor);
    }
    for _ in out.len()..count {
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
    logins: &gate::LocalLogins,
) -> Option<(ProviderKind, Option<String>, Option<String>)> {
    let req_account_id = spec
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let req_model = spec.model.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let account_matches_spec = |acc: &AccountRecord| -> bool {
        gate::matches_candidate_filter(acc, spec, gate_decision.evaluated_at)
            && !gate::is_inactive_principal(spec, acc, logins)
            && !crate::routing::is_account_depleted_for_failover(acc, req_model)
            && !gate_decision
                .candidates
                .iter()
                .any(|c| c.account_id == acc.id && c.deny_reason.is_some_and(is_hard_denial))
    };

    if gate_decision.admitted
        && let Some(provider) = gate_decision.selected_provider
    {
        if let Some(ref sel_id) = gate_decision.selected_account_id {
            if let Some(acc) = store
                .accounts
                .iter()
                .find(|a| &a.id == sel_id && a.enabled && a.provider == provider)
                && spec.provider.is_none_or(|p| p == acc.provider)
                && req_account_id.is_none_or(|id| id == acc.id)
            {
                return Some((
                    acc.provider,
                    Some(acc.id.clone()),
                    Some(acc.label.clone()),
                ));
            }
            return None;
        }
        if spec.provider.is_none_or(|p| p == provider) && req_account_id.is_none() {
            return Some((
                provider,
                None,
                gate_decision.selected_account_label.clone(),
            ));
        }
        return None;
    }

    if let Some(best) = gate_decision
        .candidates
        .iter()
        .filter(|c| {
            store
                .accounts
                .iter()
                .any(|a| a.id == c.account_id && account_matches_spec(a))
        })
        .max_by(|a, b| {
            a.remaining_pct
                .unwrap_or(-1.0)
                .total_cmp(&b.remaining_pct.unwrap_or(-1.0))
        })
    {
        return Some((
            best.provider,
            Some(best.account_id.clone()),
            Some(best.label.clone()),
        ));
    }

    store
        .accounts
        .iter()
        .find(|a| account_matches_spec(a))
        .map(|acc| (acc.provider, Some(acc.id.clone()), Some(acc.label.clone())))
}

fn recompute_daily_usage_for_timezone(
    rt: &mut BotRuntimeState,
    bot_id: &str,
    tz: &str,
    now: DateTime<Utc>,
    runs: &[BotRunRecord],
) {
    let today = local_day_bucket(tz, now);
    let mut count = u32::from(rt.active_run_id.is_some());
    let mut spend = 0.0_f64;
    for run in runs.iter().filter(|r| r.bot_id == bot_id) {
        if run.outcome == BotRunOutcome::SkippedByGate || run.trigger == BotRunTrigger::DryRun {
            continue;
        }
        if local_day_bucket(tz, run.started_at) == today {
            count = count.saturating_add(1);
            if let Some(cost) = run.est_cost_usd.filter(|c| c.is_finite() && *c > 0.0) {
                spend += cost;
            }
        }
    }
    rt.day_bucket = Some(today);
    rt.runs_today = count;
    rt.spend_today_usd = spend;
}

fn sanitize_needs_you_for_wire(mut item: NeedsYouItem) -> NeedsYouItem {
    item.expected_gitfile = None;
    item
}

fn parse_coalesced_skip_count(summary: &str) -> Option<usize> {
    let (_, tail) = summary.rsplit_once(" [x")?;
    let digits = tail.strip_suffix(']')?;
    digits.parse::<usize>().ok().filter(|&n| n >= 1)
}

fn push_unique_worktree(
    out: &mut Vec<(String, Option<String>)>,
    maybe_path: Option<&str>,
    expected_gitfile: Option<&str>,
) {
    if let Some(clean) = maybe_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(existing) = out.iter_mut().find(|(p, _)| p == clean) {
            if existing.1.is_none() && expected_gitfile.is_some() {
                existing.1 = expected_gitfile.map(str::to_owned);
            }
        } else {
            out.push((clean.to_owned(), expected_gitfile.map(str::to_owned)));
        }
    }
}

async fn remove_worktrees_best_effort(worktrees: Vec<(String, Option<String>)>) {
    if worktrees.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        for (wt_path, expected_gitfile) in worktrees {
            let _ = runner::remove_verified_worktree_force(&wt_path, expected_gitfile.as_deref());
        }
    })
    .await;
}

const ARCHIVED_MARK: &str = "\n…[archived]";

fn truncate_utf8_compact(s: &mut String, max_bytes: usize) {
    // Retention runs again and again over the same records: text it already cut stays as it is.
    if s.trim_suffix(ARCHIVED_MARK).len() <= max_bytes {
        return;
    }
    let cut = s.floor_char_boundary(max_bytes);
    s.truncate(cut);
    s.push_str(ARCHIVED_MARK);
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

fn prune_needs_you_history(
    items: &mut Vec<NeedsYouItem>,
    resolving_ids: &HashSet<String>,
) -> Vec<(String, Option<String>)> {
    let mut evicted_worktrees = Vec::new();
    if items.len() <= MAX_NEEDS_YOU_HISTORY {
        return evicted_worktrees;
    }
    let pinned_count = items
        .iter()
        .filter(|i| i.status == NeedsYouStatus::Pending || resolving_ids.contains(&i.id))
        .count();
    let mut non_pending_budget = MAX_NEEDS_YOU_HISTORY.saturating_sub(pinned_count);
    items.retain(|item| {
        if item.status == NeedsYouStatus::Pending || resolving_ids.contains(&item.id) {
            true
        } else if non_pending_budget > 0 {
            non_pending_budget -= 1;
            true
        } else {
            push_unique_worktree(
                &mut evicted_worktrees,
                item.worktree_path.as_deref(),
                item.expected_gitfile.as_deref(),
            );
            false
        }
    });
    evicted_worktrees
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

fn count_pending_needs_you_by_bot(items: &[NeedsYouItem]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for item in items.iter().filter(|i| i.status == NeedsYouStatus::Pending) {
        *counts.entry(item.bot_id.as_str()).or_insert(0) += 1;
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
        // Starting the active run consumed any hold; a stale snapshot must not bring it back.
        keep.clear_deferral();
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
        && a.active_worktree_path == b.active_worktree_path
        && a.active_worktree_project == b.active_worktree_project
        && a.active_worktree_gitfile == b.active_worktree_gitfile
        && a.active_worktree_provider == b.active_worktree_provider
        && a.runs_today == b.runs_today
        && (a.spend_today_usd - b.spend_today_usd).abs() <= f64::EPSILON
        && a.day_bucket == b.day_bucket
        && a.consecutive_failures == b.consecutive_failures
        && a.backoff_until == b.backoff_until
        && a.deferred_until == b.deferred_until
        && a.deferred_reason == b.deferred_reason
}

#[optimize(size)]
fn write_backup_file_0600(path: &Path, tag: &str, raw_bytes: Option<&[u8]>) -> Option<PathBuf> {
    use std::io::{Read, Write};
    let bytes = match raw_bytes {
        Some(b) => b.to_vec(),
        None => {
            let mut read_opts = std::fs::OpenOptions::new();
            read_opts.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                read_opts.custom_flags(runner::unix_open_nofollow_nonblock_flags());
            }
            let file = read_opts.open(path).ok()?;
            if !file.metadata().ok()?.file_type().is_file() {
                return None;
            }
            let mut buf = Vec::new();
            file.take(16 * 1024 * 1024).read_to_end(&mut buf).ok()?;
            buf
        }
    };

    let bak = path.with_extension(format!(
        "json.{tag}.{}.{}.bak",
        Utc::now().timestamp(),
        Uuid::new_v4().simple()
    ));
    let mut write_opts = std::fs::OpenOptions::new();
    write_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        write_opts.mode(0o600);
    }
    let mut out = write_opts.open(&bak).ok()?;
    if out.write_all(&bytes).and_then(|()| out.sync_all()).is_err() {
        let _ = std::fs::remove_file(&bak);
        return None;
    }
    Some(bak)
}

#[optimize(size)]
fn load_json_with_backup<T>(path: &Path, label: &str) -> (T, bool)
where
    T: serde::de::DeserializeOwned + Default,
{
    if !path.exists() {
        return (T::default(), false);
    }
    let backup_and_default =
        |tag: &str, err: &dyn std::fmt::Display, raw: Option<&[u8]>| -> (T, bool) {
            tracing::error!("Failed to load {label} ({tag}): {err}; backing up");
            let _ = write_backup_file_0600(path, tag, raw);
            (T::default(), true)
        };
    match std::fs::read(path) {
        Ok(raw) => match serde_json::from_slice::<T>(&raw) {
            Ok(parsed) => (parsed, false),
            Err(err) => backup_and_default("corrupt", &err, Some(&raw)),
        },
        Err(err) => backup_and_default("readerr", &err, None),
    }
}

/// Blocking half of the `persist_*_atomic` pair; hands the payload back once it is safely on disk.
#[optimize(size)]
fn write_state_file<T: serde::Serialize>(target: &Path, payload: T) -> Result<T, String> {
    crate::store::write_json_atomic_0600(target, &payload).map(|()| payload)
}

async fn persist_bots_atomic(
    path: &Path,
    payload: PersistedBotsFile,
) -> Result<PersistedBotsFile, BotError> {
    let target = path.to_path_buf();
    tokio::task::spawn_blocking(move || write_state_file(&target, payload))
        .await
        .map_err(|e| BotError::Internal(format!("bots.json persist join error: {e}")))?
        .map_err(|e| BotError::Internal(format!("failed to write bots.json: {e}")))
}

async fn persist_runs_atomic(
    path: &Path,
    payload: PersistedBotRunsFile,
) -> Result<PersistedBotRunsFile, BotError> {
    let target = path.to_path_buf();
    tokio::task::spawn_blocking(move || write_state_file(&target, payload))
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
        refreshed_ids: StdMutex<Vec<String>>,
        refresh_result: StdMutex<Option<BoxFuture<'static, AccountRecord>>>,
        events: StdMutex<Vec<String>>,
        needs_you_alerts: StdMutex<Vec<String>>,
        logins: StdMutex<std::collections::VecDeque<gate::LocalLogins>>,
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
                refreshed_ids: Default::default(),
                refresh_result: Default::default(),
                events: StdMutex::new(Vec::new()),
                needs_you_alerts: StdMutex::new(Vec::new()),
                logins: Default::default(),
            })
        }
    }

    impl BotHost for TestHost {
        fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>> {
            let snap = Arc::clone(&*self.store.read().unwrap());
            Box::pin(async move { snap })
        }

        fn refresh_account_quota<'a>(&'a self, account_id: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.refreshed_ids.lock().unwrap().push(account_id.to_owned());
                let result = self.refresh_result.lock().unwrap().take();
                if let Some(result) = result {
                    let fresh = result.await;
                    assert_eq!(fresh.id, account_id);
                    let mut store = self.store.write().unwrap();
                    *Arc::make_mut(&mut store).accounts.iter_mut().find(|a| a.id == account_id).unwrap() = fresh;
                }
            })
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

        fn local_logins(&self, _store: &PersistedStore) -> gate::LocalLogins {
            self.logins.lock().unwrap().pop_front().unwrap_or_default()
        }

        fn retract_needs_you(&self, id: &str) {
            self.needs_you_alerts.lock().unwrap().retain(|alert| alert != id);
        }

        fn api_proxy_token(&self) -> Option<String> {
            Some("mock-proxy-token".to_owned())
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
    async fn dry_run_draft_uses_the_saved_countdown_and_daily_cap_only_for_edits() {
        let tmp = TempDirGuard::new("draft-edit");
        let mgr = BotManager::load(tmp.path().join("data"), TestHost::with_healthy_codex());
        let mut req = sample_create_req(tmp.path().to_str().unwrap());
        req.schedule = BotSchedule { schedule: BotScheduleKind::Interval { every_mins: 60 }, ..Default::default() };
        req.gate.max_runs_per_day = 1;
        let bot = mgr.create_bot(req.clone()).await.unwrap();
        let id = &bot.spec.id;
        let due = bot.next_run_at.unwrap() - chrono::Duration::minutes(50);
        {
            let mut state = mgr.inner.state.lock().await;
            let rt = state.bots_file.runtime.get_mut(id).unwrap();
            rt.reset_daily_if_needed(&req.schedule.timezone, Utc::now());
            rt.next_run_at = Some(due);
            rt.runs_today = 1;
        }
        req.name = "Renamed".into();
        let edit = mgr.dry_run_draft(req.clone(), Some(id)).await.unwrap();
        assert_eq!(edit.gate.deny_reason, Some(GateDenyReason::DailyRunCapReached));
        assert_eq!(edit.next_scheduled_runs, (0..5).map(|n| due + chrono::Duration::hours(n)).collect::<Vec<_>>());
        let new = mgr.dry_run_draft(req.clone(), None).await.unwrap();
        assert!(new.gate.admitted);
        assert!(new.next_scheduled_runs[0] > due);
        req.schedule.schedule = BotScheduleKind::Interval { every_mins: 30 };
        let changed = mgr.dry_run_draft(req.clone(), Some(id)).await.unwrap();
        assert_eq!(changed.gate.deny_reason, Some(GateDenyReason::DailyRunCapReached));
        assert!(changed.next_scheduled_runs[0] > due);
        assert_eq!(mgr.dry_run(id).await.unwrap().next_scheduled_runs, edit.next_scheduled_runs);
        req.schedule = bot.spec.schedule;
        mgr.inner.state.lock().await.bots_file.runtime.get_mut(id).unwrap().next_run_at = Some(Utc::now() - chrono::Duration::minutes(20));
        let overdue = mgr.dry_run_draft(req.clone(), Some(id)).await.unwrap();
        assert_eq!(overdue.next_scheduled_runs, (0..5).map(|n| overdue.gate.evaluated_at + chrono::Duration::hours(n)).collect::<Vec<_>>());
        assert!(matches!(mgr.dry_run_draft(req, Some("missing")).await, Err(BotError::NotFound)));
    }

    #[tokio::test]
    async fn a_disconnected_editor_can_cancel_a_queued_pause_but_not_an_accepted_write() {
        let tmp = TempDirGuard::new("pause-disconnect");
        let data = tmp.path().join("data");
        let host = TestHost::with_healthy_codex();
        let mgr = BotManager::load(data.clone(), host.clone());
        let bot = mgr.create_bot(sample_create_req(tmp.path().to_str().unwrap())).await.unwrap();
        let id = &bot.spec.id;
        let saving = mgr.inner.persist_lock.lock().await;
        let generation = mgr.generation();
        let pause = UpdateBotRequest { enabled: Some(false), ..Default::default() };
        assert!(mgr.update_bot(id, pause.clone()).now_or_never().is_none());
        drop(saving);
        tokio::task::yield_now().await;
        assert!(mgr.inner.persist_lock.try_lock().is_ok());
        assert_eq!(mgr.generation(), generation);

        // With both locks free the first poll reaches the write. Dropping this
        // caller must not release the lock before publication to the scheduler.
        assert!(mgr.update_bot(id, pause).now_or_never().is_none());
        assert!(mgr.inner.persist_lock.try_lock().is_err());
        wait_until("pause to reach scheduler", || mgr.generation() != generation).await;
        assert!(!mgr.get_bot(id).await.unwrap().spec.enabled);
        assert!(!BotManager::load(data, host).get_bot(id).await.unwrap().spec.enabled);
    }

    #[tokio::test]
    async fn failed_history_write_during_delete_keeps_the_bot_after_restart() {
        let tmp = TempDirGuard::new("delete-history");
        let data = tmp.path().join("data");
        let host = TestHost::with_healthy_codex();
        let mgr = BotManager::load(data.clone(), host.clone());
        let id = mgr.create_bot(sample_create_req(tmp.path().to_str().unwrap())).await.unwrap().spec.id;
        let mut runs = PersistedBotRunsFile::default();
        runs.runs.push(BotRunRecord { bot_id: id.clone(), ..Default::default() });
        mgr.inner.state.lock().await.runs_file = write_state_file(&mgr.inner.runs_path, runs).unwrap();
        let saved = data.join("saved-history");
        std::fs::rename(&mgr.inner.runs_path, &saved).unwrap();
        std::fs::create_dir(&mgr.inner.runs_path).unwrap();
        assert!(matches!(mgr.delete_bot(&id).await, Err(BotError::Internal(_))));
        assert_eq!(mgr.list_runs(&id, 1).await.unwrap().total, 1);
        std::fs::remove_dir(&mgr.inner.runs_path).unwrap();
        std::fs::rename(saved, &mgr.inner.runs_path).unwrap();
        let restarted = BotManager::load(data, host);
        assert_eq!(restarted.list_runs(&id, 1).await.unwrap().total, 1);
        restarted.delete_bot(&id).await.unwrap();
    }

    #[tokio::test]
    async fn sign_in_reassigns_all_pins_even_for_paused_bots_with_missing_folders() {
        let tmp = TempDirGuard::new("account-pins");
        let mgr = BotManager::load(tmp.path().join("data"), TestHost::with_healthy_codex());
        let cwd = tmp.path().join("project");
        std::fs::create_dir(&cwd).unwrap();
        let mut req = sample_create_req(cwd.to_str().unwrap());
        req.account_id = Some("codex-local-ws".into());
        let active = mgr.create_bot(req.clone()).await.unwrap();
        req.enabled = false;
        let paused = mgr.create_bot(req.clone()).await.unwrap();
        req.account_id = Some("other".into());
        let other = mgr.create_bot(req).await.unwrap();
        std::fs::remove_dir(cwd).unwrap();
        let before = mgr.generation();
        mgr.reassign_account_pins(&["codex-local-ws".into()], "codex-oauth-ws").await.unwrap();
        assert_eq!(mgr.generation(), before + 1);
        let disk: PersistedBotsFile = serde_json::from_slice(&std::fs::read(&mgr.inner.bots_path).unwrap()).unwrap();
        for (bot, pin) in [(active, "codex-oauth-ws"), (paused, "codex-oauth-ws"), (other, "other")] {
            let spec = mgr.get_bot(&bot.spec.id).await.unwrap().spec;
            assert_eq!(spec.account_id.as_deref(), Some(pin));
            assert_eq!(spec.enabled, bot.spec.enabled);
            assert_eq!(disk.bots.iter().find(|b| b.id == spec.id).unwrap().account_id, spec.account_id);
        }
    }

    #[tokio::test]
    async fn update_bot_preserves_the_interval_countdown_until_the_schedule_changes() {
        let tmp = TempDirGuard::new("interval-edit");
        let mgr = BotManager::load(tmp.path().join("data"), TestHost::with_healthy_codex());
        let mut req = sample_create_req(tmp.path().to_str().unwrap());
        req.schedule = BotSchedule {
            schedule: BotScheduleKind::Interval { every_mins: 15 },
            ..Default::default()
        };
        let bot = mgr.create_bot(req).await.unwrap();
        let id = &bot.spec.id;
        // Simulate ten minutes already elapsed without depending on clock resolution.
        let due = bot.next_run_at.unwrap() - chrono::Duration::minutes(10);
        mgr.inner.state.lock().await.bots_file.runtime.get_mut(id).unwrap().next_run_at = Some(due);
        let mut schedule = bot.spec.schedule;
        let saved = mgr.update_bot(id, UpdateBotRequest {
            name: Some("Renamed".into()),
            enabled: Some(true),
            schedule: Some(schedule.clone()),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(saved.next_run_at, Some(due));

        schedule.schedule = BotScheduleKind::Interval { every_mins: 30 };
        let changed = mgr.update_bot(id, UpdateBotRequest {
            schedule: Some(schedule),
            ..Default::default()
        }).await.unwrap();
        assert_eq!(changed.next_run_at, Some(changed.spec.updated_at + chrono::Duration::minutes(30)));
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

        // Valid creation clamps timeout, max_output_bytes, max_runs_per_day, and within_hours
        let mut oversized = sample_create_req(tmp.path().to_str().unwrap());
        oversized.gate.trigger = QuotaTriggerMode::ExpiringBankedReset {
            within_hours: u32::MAX,
        };
        let created = mgr.create_bot(oversized).await.unwrap();
        assert_eq!(
            created.spec.gate.trigger,
            QuotaTriggerMode::ExpiringBankedReset {
                within_hours: MAX_BANKED_RESET_WITHIN_HOURS,
            }
        );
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
        for _ in 0..400 {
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
    async fn launch_revalidates_a_store_directory_created_after_bot_setup() {
        let tmp = TempDirGuard::new("store-recheck");
        let data = tmp.path().join("custom-data");
        let bins = write_mock_cli(tmp.path(), "never.sh", "touch started");
        let mgr = BotManager::load(data.clone(), TestHost::with_healthy_codex()).with_bins(bins);
        let bot = mgr.create_bot(sample_create_req(tmp.path().to_str().unwrap())).await.unwrap();
        std::fs::write(data.join("store.json"), "{}").unwrap();
        let run = mgr.dispatch_run(&bot.spec.id, BotRunTrigger::Manual, true, false).await.unwrap();
        assert!(matches!(run, DispatchRunOutcome::Started { .. }));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while mgr.active_run_count() > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let record = mgr.list_runs(&bot.spec.id, 1).await.unwrap().runs.remove(0);
        assert!(record.summary.contains("Working directory rejected"));
        assert!(!tmp.path().join("started").exists());
    }

    #[tokio::test]
    async fn interrupted_bots_keep_their_dispatch_subdirectories_after_edits() {
        let tmp = TempDirGuard::new("subprojects");
        let mut saved = PersistedBotsFile::default();
        for (id, project) in [("a", "docs"), ("b", "server")] {
            let root = tmp.path().join("repo/.nocap-worktrees").join(id);
            std::fs::create_dir_all(&root).unwrap();
            saved.bots.push(BotSpec {
                id: id.into(),
                name: "Audit".into(),
                cwd: "/work/repo/edited".into(),
                permission_mode: BotPermissionMode::WorktreeWrite,
                ..Default::default()
            });
            saved.runtime.insert(id.into(), BotRuntimeState {
                active_run_id: Some(format!("run-{id}")),
                active_worktree_path: Some(root.display().to_string()),
                active_worktree_project: Some(project.into()),
                ..Default::default()
            });
        }
        std::fs::write(tmp.path().join(BOTS_FILENAME), serde_json::to_vec(&saved).unwrap()).unwrap();
        let recovered = BotManager::load(tmp.path().to_owned(), TestHost::with_healthy_codex());
        let items = recovered.list_needs_you(false).await.items;
        assert_eq!(items.len(), 2);
        for (id, project) in [("a", "docs"), ("b", "server")] {
            let item = items.iter().find(|i| i.bot_id == id).unwrap();
            assert_eq!(item.project.as_deref(), Some(project));
        }
    }

    #[tokio::test]
    async fn active_worktree_is_durable_until_review_and_account_switch_blocks_launch() {
        let tmp = TempDirGuard::new("resume");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| runner::run_git_with_bin(Path::new("/usr/bin/git"), &repo, args).unwrap();
        git(&["init", "--quiet"]);
        git(&["-c", "user.name=test", "-c", "user.email=test@example.invalid",
              "commit", "--quiet", "--allow-empty", "-m", "fixture"]);
        let host = TestHost::with_healthy_codex();
        let bins = write_mock_cli(tmp.path(), "edit.sh",
            "echo saved > change.txt\nwhile [ ! -f ../../finish ]; do sleep 0.02; done");
        let data = tmp.path().join("data");
        let mgr = BotManager::load(data.clone(), host.clone()).with_bins(bins);
        let mut req = sample_create_req(repo.to_str().unwrap());
        req.permission_mode = BotPermissionMode::WorktreeWrite;
        let id = mgr.create_bot(req).await.unwrap().spec.id;
        let wait_for_idle = async || {
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                while mgr.active_run_count() != 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }).await.unwrap();
        };
        host.logins.lock().unwrap().extend([
            HashMap::from([(ProviderKind::Codex, gate::LocalLogin::Account("codex-1".into()))]),
            HashMap::from([(ProviderKind::Codex, gate::LocalLogin::UnmatchedLocalLogin)]),
        ]);
        mgr.dispatch_run(&id, BotRunTrigger::Manual, true, false).await.unwrap();
        wait_for_idle().await;
        let failed = mgr.list_runs(&id, 1).await.unwrap().runs.remove(0);
        assert!(failed.summary.contains("quota or login changed before launch"));
        assert!(mgr.in_use_worktree_paths().is_empty());
        assert!(git(&["branch", "--list", "nocap/*"]).trim().is_empty());

        let started = mgr.dispatch_run(&id, BotRunTrigger::Manual, true, false).await.unwrap();
        let DispatchRunOutcome::Started { run_id, .. } = started else { panic!("not started") };
        let root = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(path) = mgr.in_use_worktree_paths().into_iter().next()
                    && path.join("change.txt").exists()
                {
                    break path;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        // Simulate restarting from the durable snapshot without racing the live manager.
        let snapshot = tmp.path().join("snapshot");
        std::fs::create_dir(&snapshot).unwrap();
        std::fs::copy(data.join(BOTS_FILENAME), snapshot.join(BOTS_FILENAME)).unwrap();
        let recovered = BotManager::load(snapshot.clone(), host.clone());
        assert_eq!(recovered.get_bot(&id).await.unwrap().status, BotStatus::NeedsYou);
        let item = recovered.list_needs_you(false).await.items.remove(0);
        assert_eq!(item.run_id, run_id);
        assert_eq!(item.project.as_deref(), Some("repo"));
        assert!(recovered.inner.state.lock().await.bots_file.runtime[&id].active_worktree_project.is_none());
        assert_eq!(item.expires_at, Some(item.created_at + chrono::Duration::hours(24)));
        assert!(item.expected_gitfile.is_none());
        assert_eq!(recovered.inner.state.lock().await.bots_file.needs_you[0].expected_gitfile,
            runner::capture_worktree_gitfile(&root));
        assert!(recovered.in_use_worktree_paths().contains(&root));
        let reloaded = BotManager::load(snapshot, host);
        assert_eq!(reloaded.pending_needs_you_count_sync(), 1);
        assert_eq!(reloaded.list_needs_you(false).await.items[0].expires_at, item.expires_at);
        reloaded.update_bot(&id, UpdateBotRequest { enabled: Some(false), ..Default::default() }).await.unwrap();
        assert!(reloaded.in_use_worktree_paths().contains(&root));
        std::fs::write(repo.join("finish"), "").unwrap();
        wait_for_idle().await;
        assert!(mgr.inner.state.lock().await.bots_file.runtime[&id].active_worktree_path.is_none());
        assert!(mgr.inner.state.lock().await.bots_file.runtime[&id].active_worktree_project.is_none());
        assert!(mgr.in_use_worktree_paths().contains(&root));
    }

    #[test]
    fn manual_account_requires_opt_in_even_on_bypass() {
        let host = TestHost::with_healthy_codex();
        let mut store = (**host.store.read().unwrap()).clone();
        store.accounts[0].source = AccountSource::Manual;
        let denied = GateDecision::deny(GateDenyReason::NoMatchingAccounts, vec![], Utc::now());
        let mut bot = BotSpec::default();
        assert!(resolve_execution_target(&bot, &denied, &store, &Default::default()).is_none());
        bot.gate.allow_manual_accounts = true;
        assert!(resolve_execution_target(&bot, &denied, &store, &Default::default()).is_some());
    }

    #[tokio::test]
    async fn failed_credit_run_without_stdout_charges_settled_spend() {
        let tmp = TempDirGuard::new("credit-spend");
        // A permanent error keeps retry backoff from masking the spend cap.
        let bins = write_mock_cli(
            tmp.path(),
            "mock-fail.sh",
            ": > started\nwhile [ ! -f settled ]; do sleep 0.01; done\necho unauthorized >&2\nexit 1",
        );
        let host = TestHost::with_healthy_codex();
        Arc::make_mut(&mut *host.store.write().unwrap()).api_credit_vaults.insert(
            "codex-1".to_owned(),
            crate::models::ApiCreditVaultMeta {
                cycle_key: Some("2026-12-01".to_owned()),
                spent_usd: 4.0,
                ..Default::default()
            },
        );
        let mgr = BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins);
        let mut req = sample_create_req(tmp.path().to_str().unwrap());
        req.schedule.active_hours = None;
        req.gate.trigger = QuotaTriggerMode::ExpiringApiCredit { within_days: 3, min_remaining_usd: 0.0 };
        req.gate.max_daily_spend_usd = Some(1.0);
        let id = mgr.create_bot(req).await.unwrap().spec.id;
        let run = mgr.dispatch_run(&id, BotRunTrigger::Manual, true, true).await.unwrap();
        assert!(matches!(run, DispatchRunOutcome::Started { .. }));

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !tmp.path().join("started").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Arc::make_mut(&mut *host.store.write().unwrap()).api_credit_vaults
                .get_mut("codex-1").unwrap().spent_usd = 5.25;
            std::fs::write(tmp.path().join("settled"), "").unwrap();
            while mgr.active_run_count() != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();

        let runs = mgr.list_runs(&id, 1).await.unwrap();
        assert_eq!(runs.runs[0].outcome, BotRunOutcome::Failed);
        assert_eq!(runs.runs[0].est_cost_usd, Some(1.25));
        assert_eq!(mgr.get_bot(&id).await.unwrap().spend_today_usd, 1.25);
        assert_eq!(mgr.dry_run(&id).await.unwrap().gate.deny_reason, Some(GateDenyReason::DailySpendCapReached));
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
            mgr.inner.refresh_worktree_state(&guard);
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

    /// Polls until `done` holds. The limit only catches a hang; git is slow on a busy machine.
    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// Takes the bot's side of a file both sides changed (`%A` is ours, `%B` the bot's), but first
    /// reports in and holds the merge open until told to go on, or until the test is over and its
    /// directory gone.
    const GATED_MERGE_DRIVER: &str = r#": > "$0.started"
i=0
while [ -e "$0" ] && [ ! -e "$0.go" ] && [ "$i" -lt 2000 ]; do sleep 0.02; i=$((i + 1)); done
[ ! -e "$0.conflict" ] && cp "$2" "$1""#;

    /// A finished bot run whose uncommitted edit to `notes.txt` waits in the inbox to be merged. The
    /// base branch changed that file too, so git has to go through [`GATED_MERGE_DRIVER`].
    struct MergeFixture {
        tmp: TempDirGuard,
        repo: PathBuf,
        worktree: PathBuf,
        driver: PathBuf,
        mgr: BotManager,
    }

    impl MergeFixture {
        const ITEM: &'static str = "ny-merge";

        async fn new(prefix: &str) -> Self {
            let tmp = TempDirGuard::new(prefix);
            let repo = tmp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let status = std::process::Command::new("/usr/bin/git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?} failed");
            };
            git(&["init", "--quiet"]);
            std::fs::write(repo.join("notes.txt"), "start\n").unwrap();
            git(&["add", "."]);
            git(&["commit", "--quiet", "-m", "init"]);

            let driver = write_mock_cli(tmp.path(), "merge-driver", GATED_MERGE_DRIVER).codex;
            let command = format!("'{}' %A %B", driver.display());
            git(&["config", "merge.gated.driver", &command]);
            std::fs::create_dir_all(repo.join(".git/info")).unwrap();
            std::fs::write(repo.join(".git/info/attributes"), "notes.txt merge=gated\n").unwrap();

            let wt = crate::harness::worktree::create_worktree(repo.to_str().unwrap(), Some("merge"))
                .unwrap();
            let worktree = PathBuf::from(&wt.path);
            std::fs::write(worktree.join("notes.txt"), "bot\n").unwrap();
            std::fs::write(repo.join("notes.txt"), "base\n").unwrap();
            git(&["commit", "--quiet", "-am", "meanwhile"]);

            let mgr = BotManager::load(tmp.path().join("data"), TestHost::with_healthy_codex());
            let bot = mgr
                .create_bot(sample_create_req(repo.to_str().unwrap()))
                .await
                .unwrap();
            {
                let mut guard = mgr.inner.state.lock().await;
                guard.bots_file.needs_you = vec![NeedsYouItem {
                    id: Self::ITEM.to_owned(),
                    bot_id: bot.spec.id,
                    run_id: "r1".to_owned(),
                    worktree_path: Some(wt.path),
                    worktree_branch: wt.branch,
                    expires_at: Some(Utc::now() + chrono::Duration::hours(24)),
                    ..Default::default()
                }];
                mgr.inner.refresh_worktree_state(&guard);
                write_state_file(&mgr.inner.bots_path, guard.bots_file.clone()).unwrap();
            }
            Self {
                tmp,
                repo,
                worktree,
                driver,
                mgr,
            }
        }

        fn marker(&self, name: &str) -> PathBuf {
            self.driver.with_extension(name)
        }

        fn mark(&self, name: &str) {
            std::fs::write(self.marker(name), "").unwrap();
        }

        async fn respond(&self, action_id: &str) -> Result<RespondNeedsYouResponse, BotError> {
            let req = RespondNeedsYouRequest {
                action_id: action_id.to_owned(),
                note: None,
            };
            self.mgr.respond_needs_you(Self::ITEM, req).await
        }

        /// Asks for the merge and drops the request once git is in the middle of it, like a client
        /// that disconnects or runs into its timeout.
        async fn hang_up_mid_merge(&self) {
            let started = self.marker("started");
            tokio::select! {
                early = self.respond("merge_worktree") => panic!("the merge was not held open: {early:?}"),
                () = wait_until("git to start merging", || started.exists()) => {}
            }
        }

        async fn response_finished(&self) {
            wait_until("the response to finish", || {
                self.mgr.inner.resolving_item_ids().is_empty()
            })
            .await;
        }

        async fn item(&self) -> NeedsYouItem {
            self.mgr.inner.state.lock().await.bots_file.needs_you[0].clone()
        }

        /// The item as the next start of nocap finds it.
        async fn item_after_restart(&self) -> NeedsYouItem {
            let data_dir = self.tmp.path().join("data");
            let mgr = BotManager::load(data_dir, TestHost::with_healthy_codex());
            let guard = mgr.inner.state.lock().await;
            guard.bots_file.needs_you[0].clone()
        }

        fn base_notes(&self) -> String {
            std::fs::read_to_string(self.repo.join("notes.txt")).unwrap()
        }

        async fn assert_merged_and_recorded(&self) {
            assert_eq!(self.base_notes(), "bot\n");
            for item in [self.item().await, self.item_after_restart().await] {
                assert_eq!(item.status, NeedsYouStatus::Resolved);
                assert_eq!(item.resolved_action.as_deref(), Some("merge_worktree"));
            }
            assert_eq!(self.mgr.pending_needs_you_count_sync(), 0);
            assert!(!self.worktree.exists(), "a merged worktree is cleaned up");
        }
    }

    #[tokio::test]
    async fn merge_is_finished_and_recorded_when_the_caller_hangs_up_mid_merge() {
        let fx = MergeFixture::new("merge-hang-up").await;
        fx.hang_up_mid_merge().await;

        // Nobody waits for the result any more, but the item stays claimed until there is one.
        assert!(fx.mgr.has_active_work(), "defer updates even after the caller leaves");
        assert_eq!(fx.item().await.status, NeedsYouStatus::Pending);
        let second = fx.respond("dismiss").await;
        assert!(matches!(second, Err(BotError::Conflict(_))), "{second:?}");
        let in_two_days = Utc::now() + chrono::Duration::days(2);
        assert_eq!(fx.mgr.expire_needs_you(in_two_days).await, 0);
        assert!(fx.worktree.exists());

        fx.mark("go");
        fx.response_finished().await;
        assert!(!fx.mgr.has_active_work());
        fx.assert_merged_and_recorded().await;
    }

    #[tokio::test]
    async fn merge_is_finished_and_recorded_when_the_caller_leaves_at_once() {
        let fx = MergeFixture::new("merge-left").await;
        fx.mark("go");
        assert!(fx.respond("merge_worktree").now_or_never().is_none());
        fx.response_finished().await;
        fx.assert_merged_and_recorded().await;
    }

    #[tokio::test]
    async fn merge_conflict_after_the_caller_left_keeps_the_item_answerable() {
        let fx = MergeFixture::new("merge-conflict").await;
        fx.mark("conflict");
        fx.hang_up_mid_merge().await;
        fx.mark("go");
        fx.response_finished().await;
        assert_eq!(fx.item().await.status, NeedsYouStatus::Pending);
        assert_eq!(fx.base_notes(), "base\n");
        assert!(fx.worktree.exists());

        std::fs::remove_file(fx.marker("conflict")).unwrap();
        assert!(fx.respond("merge_worktree").await.unwrap().ok);
        fx.assert_merged_and_recorded().await;
    }

    #[tokio::test]
    async fn merge_that_could_not_be_saved_can_simply_be_retried() {
        let fx = MergeFixture::new("merge-unsaved").await;
        fx.mark("go");
        // A directory in its place makes replacing `bots.json` fail.
        let bots_json = &fx.mgr.inner.bots_path;
        let aside = fx.tmp.path().join("bots.json.aside");
        std::fs::rename(bots_json, &aside).unwrap();
        std::fs::create_dir(bots_json).unwrap();

        let unsaved = fx.respond("merge_worktree").await;
        assert!(matches!(unsaved, Err(BotError::Internal(_))), "{unsaved:?}");
        assert_eq!(fx.base_notes(), "bot\n");
        assert_eq!(fx.item().await.status, NeedsYouStatus::Pending);
        assert!(fx.worktree.exists(), "still needed for the retry");

        std::fs::remove_dir(bots_json).unwrap();
        std::fs::rename(&aside, bots_json).unwrap();
        assert!(fx.respond("merge_worktree").await.unwrap().ok);
        fx.assert_merged_and_recorded().await;
    }

    #[tokio::test]
    async fn nothing_is_merged_for_an_item_whose_expiry_is_already_being_saved() {
        let fx = MergeFixture::new("merge-vs-expiry").await;
        fx.mark("go");
        let saving = fx.mgr.inner.persist_lock.lock().await;
        let mut response = std::pin::pin!(fx.respond("merge_worktree"));
        assert!(response.as_mut().now_or_never().is_none());
        // Lets the response get as far as it can before the expiry lands.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        expire_item(
            &mut fx.mgr.inner.state.lock().await.bots_file.needs_you[0],
            Utc::now(),
        );
        drop(saving);

        let late = response.await;
        assert!(matches!(late, Err(BotError::Conflict(_))), "{late:?}");
        assert!(!fx.marker("started").exists());
        assert_eq!(fx.base_notes(), "base\n");
    }

    #[tokio::test]
    async fn bogus_reset_time_holds_the_run_and_survives_a_restart() {
        let tmp = TempDirGuard::new("bogus-reset");
        let data_dir = tmp.path().join("data");
        let host = TestHost::with_healthy_codex();
        let last = DateTime::<Utc>::MAX_UTC;
        {
            let mut guard = host.store.write().unwrap();
            let store = Arc::make_mut(&mut guard);
            let weekly = &mut store.accounts[0].windows[0];
            (weekly.remaining_percent, weekly.used_percent) = (Some(0.0), Some(100.0));
            weekly.resets_at = Some(last);
        }
        let mgr = BotManager::load(data_dir.clone(), host.clone());
        let mut req = sample_create_req(tmp.path().to_str().unwrap());
        req.schedule.active_hours = None;
        let id = mgr.create_bot(req).await.unwrap().spec.id;

        let run = RunNowRequest {
            defer_until_reset: true,
            ..Default::default()
        };
        let (outcome, held_until) = mgr.run_now(&id, &run).await.unwrap();
        assert!(matches!(outcome, DispatchRunOutcome::Denied { .. }), "{outcome:?}");
        assert_eq!(held_until, Some(last));

        let restarted = BotManager::load(data_dir, host);
        assert_eq!(restarted.get_bot(&id).await.unwrap().deferred_until, Some(last));
    }

    #[test]
    fn archived_text_is_cut_once_and_then_left_alone() {
        let mut text = "가".repeat(10);
        for _ in 0..3 {
            truncate_utf8_compact(&mut text, 10);
            assert_eq!(text, "가가가\n…[archived]");
        }
    }

    #[tokio::test]
    async fn validates_cwd_timezone_unsatisfiable_schedule_and_enforces_0700_dir_and_0600_bak() {
        let tmp = TempDirGuard::new("sec-validation");
        let data_dir = tmp.path().join("nocap-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Write synthetic store.json + corrupt bots.json to verify 0700 dir chmod and 0600 UUID .bak
        std::fs::write(data_dir.join("store.json"), r#"{"ledger_version":2}"#).unwrap();
        std::fs::write(data_dir.join("bots.json"), b"{corrupt-json").unwrap();

        let host: Arc<dyn BotHost> = TestHost::with_healthy_codex();
        let mgr = BotManager::load(data_dir.clone(), host);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "data_dir must be tightened to 0700");

            let baks: Vec<PathBuf> = std::fs::read_dir(&data_dir)
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("bots.json.corrupt.") && n.ends_with(".bak"))
                })
                .collect();
            assert_eq!(baks.len(), 1, "corrupt bots.json must produce one .bak backup");
            let bak_mode = std::fs::metadata(&baks[0]).unwrap().permissions().mode() & 0o777;
            assert_eq!(bak_mode, 0o600, ".bak file must have strict 0600 permissions");
        }

        let safe_repo = tmp.path().join("safe-repo");
        std::fs::create_dir_all(&safe_repo).unwrap();

        // Reject relative, dash-prefixed, credential dirs, and data_dir (store.json parent)
        for bad_cwd in [
            "relative/path",
            "-o",
            "../escape",
            "~/.ssh",
            "~/.aws",
            "~/.gnupg",
            data_dir.to_str().unwrap(),
        ] {
            assert!(
                matches!(
                    mgr.create_bot(sample_create_req(bad_cwd)).await,
                    Err(BotError::Validation(_))
                ),
                "expected create_bot to reject cwd '{bad_cwd}'"
            );
        }

        // Reject unrecognized timezone strings
        let mut bad_tz = sample_create_req(safe_repo.to_str().unwrap());
        bad_tz.schedule.timezone = "Mars/Olympus".to_owned();
        assert!(matches!(
            mgr.create_bot(bad_tz).await,
            Err(BotError::Validation(_))
        ));

        // Reject non-ManualOnly schedules with compute_next_run == Ok(None)
        let mut disjoint_sched = sample_create_req(safe_repo.to_str().unwrap());
        disjoint_sched.schedule.schedule = BotScheduleKind::Cron {
            expr: "0 3 * * *".to_owned(),
        };
        disjoint_sched.schedule.active_hours = Some(ActiveHours {
            start_hour: 9,
            end_hour: 18,
        });
        assert!(matches!(
            mgr.create_bot(disjoint_sched).await,
            Err(BotError::Validation(_))
        ));

        let mut leap_disjoint = sample_create_req(safe_repo.to_str().unwrap());
        leap_disjoint.schedule.active_hours = Some(ActiveHours {
            start_hour: 9,
            end_hour: 18,
        });
        leap_disjoint.schedule.schedule = BotScheduleKind::Cron {
            expr: "30 4 29 2 *".to_owned(),
        };
        assert!(matches!(
            mgr.create_bot(leap_disjoint).await,
            Err(BotError::Validation(_))
        ));

        // Comma-list wildcards (`1,*` and `*,1`) must both be rejected symmetrically
        for list_wild in ["0 9 30 2 1,*", "0 9 30 2 *,1"] {
            let mut bad_list = sample_create_req(safe_repo.to_str().unwrap());
            bad_list.schedule.schedule = BotScheduleKind::Cron {
                expr: list_wild.to_owned(),
            };
            assert!(matches!(
                mgr.create_bot(bad_list).await,
                Err(BotError::Validation(_))
            ));
        }
    }

    #[tokio::test]
    async fn bypass_gate_refuses_disabled_bot_depleted_trap_and_disabled_or_cross_provider_accounts() {
        let tmp = TempDirGuard::new("bypass-gate");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let data_dir = tmp.path().join("data");
        let bins = write_mock_cli(tmp.path(), "mock-ok.sh", "echo ok");

        let now = Utc::now();
        let trap_codex = AccountRecord {
            id: "codex-trap".to_owned(),
            provider: ProviderKind::Codex,
            source: AccountSource::OAuth,
            label: "Codex Trap".to_owned(),
            email: None,
            plan: Some("Pro".to_owned()),
            native_app_note: None,
            preferred_browser: None,
            task_tags: Vec::new(),
            billing: BillingInfo::default(),
            manual_banked_resets: Vec::new(),
            api_banked_resets: vec![crate::models::BankedResetCredit {
                id: "br-1".to_owned(),
                label: "Expiring Reset".to_owned(),
                expires_at: Some(now + chrono::Duration::hours(2)),
                source: "api".to_owned(),
                grant_id: None,
                usable_now: Some(true),
                use_requires_limit: Some(true),
                effective_expires_at: None,
                cutoff_by_subscription: None,
                survival_policy: None,
                clears: Vec::new(),
            }],
            windows: vec![QuotaWindow {
                id: "seven_day".to_owned(),
                label: "Weekly (7d)".to_owned(),
                remaining_percent: Some(0.0),
                used_percent: Some(100.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + chrono::Duration::days(4)),
                extra_note: None,
            }],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: Some(now),
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: Vec::new(),
        };
        let mut disabled_claude = trap_codex.clone();
        disabled_claude.id = "claude-disabled".to_owned();
        disabled_claude.provider = ProviderKind::Claude;
        disabled_claude.enabled = false;
        disabled_claude.api_banked_resets.clear();
        disabled_claude.windows[0].remaining_percent = Some(80.0);
        disabled_claude.windows[0].used_percent = Some(20.0);

        let host = Arc::new(TestHost {
            store: StdRwLock::new(Arc::new(PersistedStore {
                ledger_version: 2,
                accounts: vec![trap_codex, disabled_claude],
                ..Default::default()
            })),
            refreshed_ids: Default::default(),
            refresh_result: Default::default(),
            events: StdMutex::new(Vec::new()),
            needs_you_alerts: StdMutex::new(Vec::new()),
            logins: Default::default(),
        });
        let mgr = BotManager::load(data_dir, host.clone()).with_bins(bins);

        // 1. Disabled bot refused even when bypass_gate == true
        let mut disabled_req = sample_create_req(repo_dir.to_str().unwrap());
        disabled_req.enabled = false;
        let disabled_bot = mgr.create_bot(disabled_req).await.unwrap();
        let out_disabled = mgr
            .dispatch_run(&disabled_bot.spec.id, BotRunTrigger::Manual, true, true)
            .await
            .unwrap();
        assert!(matches!(
            out_disabled,
            DispatchRunOutcome::Denied { ref gate }
                if gate.deny_reason == Some(GateDenyReason::BotDisabled)
        ));

        // 2. 0% QuotaDepletedOrBankedTrap refused even when bypass_gate == true
        let mut trap_req = sample_create_req(repo_dir.to_str().unwrap());
        trap_req.provider = Some(ProviderKind::Codex);
        let trap_bot = mgr.create_bot(trap_req).await.unwrap();
        let out_trap = mgr
            .dispatch_run(&trap_bot.spec.id, BotRunTrigger::Manual, true, true)
            .await
            .unwrap();
        assert!(matches!(
            out_trap,
            DispatchRunOutcome::Denied { ref gate }
                if gate.deny_reason == Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        ));

        // 3. Disabled pinned account / cross-provider fallback refused even when bypass_gate == true
        let mut claude_req = sample_create_req(repo_dir.to_str().unwrap());
        claude_req.provider = Some(ProviderKind::Claude);
        claude_req.account_id = Some("claude-disabled".to_owned());
        let claude_bot = mgr.create_bot(claude_req).await.unwrap();
        let out_claude = mgr
            .dispatch_run(&claude_bot.spec.id, BotRunTrigger::Manual, true, true)
            .await
            .unwrap();
        assert!(matches!(out_claude, DispatchRunOutcome::Denied { .. }));
    }

    #[tokio::test]
    async fn bypass_gate_refuses_a_protected_account_behind_a_softer_denial() {
        let tmp = TempDirGuard::new("bypass-protected");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let bins = write_mock_cli(tmp.path(), "mock-ok.sh", "echo ok");
        let host = TestHost::with_healthy_codex();
        let mut store = (**host.store.read().unwrap()).clone();
        // 85% left, so a 90% reserve covers all of it.
        store.protected_capacity = vec![crate::models::ProtectedCapacityPolicy {
            provider: ProviderKind::Codex,
            protected_pct: 90.0,
            protected_until: None,
            note: None,
        }];
        // Not protected, but short on its 5h session, and with less left than the protected account.
        let mut busy = store.accounts[0].clone();
        busy.id = "claude-busy".to_owned();
        busy.provider = ProviderKind::Claude;
        for (window, remaining) in busy.windows.iter_mut().zip([70.0, 15.0]) {
            window.remaining_percent = Some(remaining);
            window.used_percent = Some(100.0 - remaining);
        }
        store.accounts.push(busy);
        *host.store.write().unwrap() = Arc::new(store);
        let mgr = BotManager::load(tmp.path().join("data"), host).with_bins(bins);
        let mut req = sample_create_req(repo.to_str().unwrap());
        req.schedule.active_hours = None;
        req.gate.max_runs_per_day = 1;

        // 1. The daily run cap outranks the reserve in the summary.
        req.provider = Some(ProviderKind::Codex);
        let capped = mgr.create_bot(req.clone()).await.unwrap().spec.id;
        {
            let now = Utc::now();
            let mut state = mgr.inner.state.lock().await;
            let rt = state.bots_file.runtime.entry(capped.clone()).or_default();
            rt.reset_daily_if_needed("UTC", now);
            rt.runs_today = 1;
        }
        assert_eq!(mgr.dry_run(&capped).await.unwrap().gate.deny_reason, Some(GateDenyReason::DailyRunCapReached));
        let run = mgr.dispatch_run(&capped, BotRunTrigger::Manual, true, true).await.unwrap();
        assert!(matches!(run, DispatchRunOutcome::Denied { ref gate }
            if gate.deny_reason == Some(GateDenyReason::BelowProtectedCapacity)));

        // 2. So does another account's low 5h session. Only that account may be forced.
        req.provider = None;
        let mixed = mgr.create_bot(req).await.unwrap().spec.id;
        let gate = mgr.dry_run(&mixed).await.unwrap().gate;
        assert_eq!(gate.deny_reason, Some(GateDenyReason::Session5hHeadroomLow));
        let run = mgr.dispatch_run(&mixed, BotRunTrigger::Manual, true, true).await.unwrap();
        assert!(matches!(run, DispatchRunOutcome::Started { .. }));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while mgr.active_run_count() != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let record = mgr.list_runs(&mixed, 1).await.unwrap().runs.remove(0);
        assert_eq!(record.account_id.as_deref(), Some("claude-busy"));
    }

    #[tokio::test]
    async fn cleans_up_orphaned_worktrees_on_dismiss_expire_and_delete_bot() {
        let tmp = TempDirGuard::new("wt-cleanup");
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

        let wt_dismiss = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("wt-dismiss"),
        )
        .unwrap();
        let wt_expire = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("wt-expire"),
        )
        .unwrap();
        let wt_delete = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("wt-delete"),
        )
        .unwrap();
        assert!(Path::new(&wt_dismiss.path).exists());
        assert!(Path::new(&wt_expire.path).exists());
        assert!(Path::new(&wt_delete.path).exists());

        let host: Arc<dyn BotHost> = TestHost::with_healthy_codex();
        let mgr = BotManager::load(tmp.path().join("data"), host);
        let bot = mgr
            .create_bot(sample_create_req(repo_dir.to_str().unwrap()))
            .await
            .unwrap();

        let now = Utc::now();
        {
            let mut guard = mgr.inner.state.lock().await;
            guard.bots_file.needs_you = vec![
                NeedsYouItem {
                    id: "ny-dismiss".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r-dis".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Dismiss me".to_owned(),
                    worktree_path: Some(wt_dismiss.path.clone()),
                    worktree_branch: wt_dismiss.branch.clone(),
                    created_at: now,
                    expires_at: Some(now + chrono::Duration::hours(24)),
                    ..Default::default()
                },
                NeedsYouItem {
                    id: "ny-expire".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r-exp".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Expire me".to_owned(),
                    worktree_path: Some(wt_expire.path.clone()),
                    worktree_branch: wt_expire.branch.clone(),
                    created_at: now - chrono::Duration::hours(25),
                    expires_at: Some(now - chrono::Duration::minutes(1)),
                    ..Default::default()
                },
                NeedsYouItem {
                    id: "ny-delete".to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: "r-del".to_owned(),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Delete bot".to_owned(),
                    worktree_path: Some(wt_delete.path.clone()),
                    worktree_branch: wt_delete.branch.clone(),
                    created_at: now,
                    expires_at: Some(now + chrono::Duration::hours(24)),
                    ..Default::default()
                },
            ];
            mgr.inner.refresh_worktree_state(&guard);
        }

        // 1. respond_needs_you("dismiss") removes wt_dismiss
        mgr.respond_needs_you(
            "ny-dismiss",
            RespondNeedsYouRequest {
                action_id: "dismiss".to_owned(),
                note: None,
            },
        )
        .await
        .unwrap();
        assert!(
            !Path::new(&wt_dismiss.path).exists(),
            "dismiss must remove orphaned worktree"
        );

        // 2. expire_needs_you removes wt_expire
        assert_eq!(mgr.expire_needs_you(now).await, 1);
        assert!(
            !Path::new(&wt_expire.path).exists(),
            "expire_needs_you must remove orphaned worktree"
        );

        // 3. delete_bot removes wt_delete
        mgr.delete_bot(&bot.spec.id).await.unwrap();
        assert!(
            !Path::new(&wt_delete.path).exists(),
            "delete_bot must remove orphaned worktree"
        );
    }

    #[tokio::test]
    async fn finalize_never_surfaces_needs_you_for_bots_deleted_or_disabled_mid_run() {
        let tmp = TempDirGuard::new("mid-run-off");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["commit", "--quiet", "--allow-empty", "-m", "init"][..],
        ] {
            let status = std::process::Command::new("/usr/bin/git")
                .arg("-C")
                .arg(&repo_dir)
                .args(["-c", "user.name=nocap", "-c", "user.email=nocap@example.invalid"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        }

        let host = TestHost::with_healthy_codex();
        let mgr = BotManager::load(tmp.path().join("data"), host.clone());
        for deleted in [true, false] {
            let spec = mgr
                .create_bot(sample_create_req(repo_dir.to_str().unwrap()))
                .await
                .unwrap()
                .spec;
            let wt = crate::harness::worktree::create_worktree(repo_dir.to_str().unwrap(), Some("mid-run"))
                .unwrap();
            {
                let mut guard = mgr.inner.state.lock().await;
                guard
                    .bots_file
                    .runtime
                    .get_mut(&spec.id)
                    .unwrap()
                    .active_run_id = Some("run-1".to_owned());
                if deleted {
                    guard.bots_file.bots.retain(|b| b.id != spec.id);
                    guard.bots_file.runtime.remove(&spec.id);
                }
            }
            if !deleted {
                let req = UpdateBotRequest {
                    enabled: Some(false),
                    ..Default::default()
                };
                let paused = mgr.update_bot(&spec.id, req).await.unwrap();
                assert!(!paused.spec.enabled);
                assert_eq!(paused.status, BotStatus::Running);
                assert_eq!(mgr.list_bots().await.bots[0].status, BotStatus::Running);
            }

            let now = Utc::now();
            finalize_bot_run(
                &mgr.inner,
                &spec,
                "run-1",
                BotRunTrigger::Scheduled,
                ProviderKind::Codex,
                GateDecision::allow(
                    ProviderKind::Codex,
                    "codex-1".to_owned(),
                    "Codex #1".to_owned(),
                    Vec::new(),
                    now,
                ),
                runner::RunExecution {
                    record: BotRunRecord {
                        id: "run-1".to_owned(),
                        outcome: BotRunOutcome::NeedsYou,
                        started_at: now,
                        finished_at: Some(now),
                        worktree_path: Some(wt.path.clone()),
                        ..Default::default()
                    },
                    needs_you: Some(NeedsYouItem {
                        id: "ny-mid-run".to_owned(),
                        worktree_path: Some(wt.path.clone()),
                        ..Default::default()
                    }),
                    transient_failure: false,
                },
            )
            .await;

            assert_eq!(Path::new(&wt.path).exists(), !deleted, "only deletion discards the work");
            assert!(mgr.list_needs_you(true).await.items.is_empty());
            assert_eq!(mgr.pending_needs_you_count_sync(), 0);
            assert!(host.needs_you_alerts.lock().unwrap().is_empty());
            if deleted {
                assert!(mgr.inner.state.lock().await.runs_file.runs.is_empty());
            } else {
                let view = mgr.get_bot(&spec.id).await.unwrap();
                assert_eq!(view.status, BotStatus::Paused);
                let mut runs = mgr.list_runs(&spec.id, 1).await.unwrap().runs;
                let run = runs.try_remove(0).expect("the finished run is kept in the history");
                assert_eq!(run.outcome, BotRunOutcome::Cancelled);
                assert_eq!((run.needs_you_id, run.worktree_path), (None, Some(wt.path.clone())));
                assert!(mgr.in_use_worktree_paths().contains(Path::new(&wt.path)));
                mgr.delete_bot(&spec.id).await.unwrap();
                assert!(mgr.in_use_worktree_paths().is_empty());
                assert!(!Path::new(&wt.path).exists(), "deleting the bot cleans up what it kept");
            }
        }
    }

    async fn stale_quota_bot(tmp: &TempDirGuard, now: DateTime<Utc>) -> (BotManager, Arc<TestHost>, String, AccountRecord) {
        let host = TestHost::with_healthy_codex();
        let fresh = {
            let mut store = host.store.write().unwrap();
            let acc = &mut Arc::make_mut(&mut store).accounts[0];
            let fresh = acc.clone();
            acc.last_synced_at = Some(now - chrono::Duration::minutes(20));
            fresh
        };
        let bins = write_mock_cli(tmp.path(), "quota.sh", "echo ok");
        let mgr = BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins);
        let mut req = sample_create_req(tmp.path().to_str().unwrap());
        req.schedule.active_hours = None;
        req.schedule.schedule = BotScheduleKind::Interval { every_mins: 30 };
        let id = mgr.create_bot(req).await.unwrap().spec.id;
        (mgr, host, id, fresh)
    }

    #[tokio::test]
    async fn disconnected_run_now_keeps_its_claim_until_the_run_is_recorded() {
        let tmp = TempDirGuard::new("run-disconnect");
        let (mgr, host, id, fresh) = stale_quota_bot(&tmp, Utc::now()).await;
        let req = RunNowRequest::default();
        // A remote request can be revoked while still checking quota.
        *host.refresh_result.lock().unwrap() = Some(Box::pin(std::future::pending()));
        assert!(mgr.run_now(&id, &req).now_or_never().is_none());
        assert!(mgr.inner.bot_lock_for(&id).try_lock().is_ok());
        assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);

        // All gate reads complete on the first poll. This time the manager has
        // accepted the run and its durable write is in flight.
        Arc::make_mut(&mut *host.store.write().unwrap()).accounts[0] = fresh;
        assert!(mgr.run_now(&id, &req).now_or_never().is_none());
        assert!(mgr.inner.persist_lock.try_lock().is_err());
        let retry = mgr.run_now(&id, &req).await.unwrap().0;
        assert!(matches!(retry, DispatchRunOutcome::AlreadyRunning { .. }));
        wait_until("run to finish", || mgr.inner.runs_path.is_file() && mgr.active_run_count() == 0).await;
        assert_eq!(mgr.list_runs(&id, 2).await.unwrap().total, 1);
    }

    #[tokio::test]
    async fn quota_refresh_admits_manual_and_scheduled_runs_only_after_syncing_the_stale_candidate() {
        for trigger in [BotRunTrigger::Manual, BotRunTrigger::Scheduled] {
            let tmp = TempDirGuard::new("refresh-admit");
            let now = Utc::now();
            let (mgr, host, id, fresh) = stale_quota_bot(&tmp, now).await;
            let mut unknown = fresh.clone();
            unknown.id = "never-synced".into();
            unknown.last_synced_at = None;
            Arc::make_mut(&mut *host.store.write().unwrap()).accounts.push(unknown);
            *host.refresh_result.lock().unwrap() = Some(Box::pin(async move { fresh }));

            let outcome = if trigger == BotRunTrigger::Manual {
                mgr.run_now_at(&id, &RunNowRequest::default(), now).await.unwrap().0
            } else {
                let next = now + chrono::Duration::minutes(30);
                mgr.dispatch_scheduled_run_at(&id, trigger, Some(next), false, now).await.unwrap()
            };
            let DispatchRunOutcome::Started { gate: Some(gate), .. } = outcome else { panic!("{outcome:?}") };
            assert!(gate.admitted);
            assert_eq!(gate.selected_account_id.as_deref(), Some("codex-1"));
            assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);
            wait_until("refreshed run", || mgr.active_run_count() == 0).await;
        }
    }

    #[tokio::test]
    async fn quota_refresh_rechecks_stale_accounts_once_even_when_depletion_ranks_higher() {
        let tmp = TempDirGuard::new("refresh-mixed");
        let now = Utc::now();
        let (mgr, host, id, fresh) = stale_quota_bot(&tmp, now).await;
        let mut empty = fresh.clone();
        empty.id = "empty".into();
        empty.windows[0].remaining_percent = Some(0.0);
        empty.windows[0].used_percent = Some(100.0);
        {
            let mut store = host.store.write().unwrap();
            let accounts = &mut Arc::make_mut(&mut store).accounts;
            accounts.push(accounts[0].clone());
            accounts.push(empty);
        }
        assert_eq!(mgr.dry_run(&id).await.unwrap().gate.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));
        let missed = Some(now - chrono::Duration::minutes(10));
        mgr.inner.state.lock().await.bots_file.runtime.get_mut(&id).unwrap().next_run_at = missed;
        let next = Some(now + chrono::Duration::minutes(20));
        let wake = mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::CatchUp, next, true, now).await.unwrap();
        assert!(matches!(wake, DispatchRunOutcome::Denied { .. }));
        assert_eq!(mgr.get_bot(&id).await.unwrap().next_run_at, missed);
        assert!(host.refreshed_ids.lock().unwrap().is_empty());
        *host.refresh_result.lock().unwrap() = Some(Box::pin(async move { fresh }));
        let (outcome, _) = mgr.run_now_at(&id, &RunNowRequest::default(), now).await.unwrap();
        assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);
        assert!(matches!(outcome, DispatchRunOutcome::Started { .. }));
        wait_until("refreshed run", || mgr.active_run_count() == 0).await;
    }

    #[tokio::test]
    async fn quota_refresh_denial_preserves_a_schedule_saved_during_the_wait() {
        let tmp = TempDirGuard::new("refresh-reschedule");
        let now = Utc::now();
        let (mgr, host, id, mut fresh) = stale_quota_bot(&tmp, now).await;
        let (editor, bot_id) = (mgr.clone(), id.clone());
        let mut schedule = mgr.get_bot(&id).await.unwrap().spec.schedule;
        schedule.schedule = BotScheduleKind::Interval { every_mins: 120 };
        *host.refresh_result.lock().unwrap() = Some(Box::pin(async move {
            editor.update_bot(&bot_id, UpdateBotRequest { schedule: Some(schedule), ..Default::default() }).await.unwrap();
            fresh.windows[0].remaining_percent = Some(0.0);
            fresh.windows[0].used_percent = Some(100.0);
            fresh.windows[0].resets_at = Some(now + chrono::Duration::minutes(5));
            fresh
        }));
        let old_slot = now + chrono::Duration::minutes(30);
        let outcome = mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::Scheduled, Some(old_slot), false, now).await.unwrap();
        assert!(matches!(outcome, DispatchRunOutcome::Denied { gate } if gate.deny_reason == Some(GateDenyReason::QuotaDepletedOrBankedTrap)));
        let bot = mgr.get_bot(&id).await.unwrap();
        assert_eq!(bot.next_run_at, Some(bot.spec.updated_at + chrono::Duration::minutes(120)));
        assert_eq!(bot.deferred_until, None);
    }

    #[tokio::test]
    async fn quota_refresh_with_a_full_queue_preserves_a_schedule_saved_during_the_wait() {
        let tmp = TempDirGuard::new("refresh-queue-full");
        let now = Utc::now();
        let (mgr, host, id, fresh) = stale_quota_bot(&tmp, now).await;
        let mgr = Arc::new(mgr);
        let mut schedule = mgr.get_bot(&id).await.unwrap().spec.schedule;
        schedule.schedule = BotScheduleKind::Interval { every_mins: 120 };
        {
            let mut state = mgr.inner.state.lock().await;
            state.bots_file.bots[0].schedule.catch_up_missed = false;
            state.bots_file.runtime.get_mut(&id).unwrap().next_run_at = Some(now - chrono::Duration::seconds(5));
        }
        // Past the wake grace, so the due run refreshes its quota first.
        *mgr.inner.scheduler_clock.lock().unwrap() = Some((now, now - chrono::Duration::minutes(10)));
        let _full = Arc::clone(&mgr.inner.global_sem).try_acquire_many_owned(MAX_CONCURRENT_BOT_RUNS as u32).unwrap();
        let (editor, bot_id) = (mgr.clone(), id.clone());
        *host.refresh_result.lock().unwrap() = Some(Box::pin(async move {
            editor.update_bot(&bot_id, UpdateBotRequest { schedule: Some(schedule), ..Default::default() }).await.unwrap();
            fresh
        }));
        scheduler::run_tick(&mgr, now).await;
        assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);
        let bot = mgr.get_bot(&id).await.unwrap();
        assert_eq!(bot.next_run_at, Some(bot.spec.updated_at + chrono::Duration::minutes(120)));
    }

    #[tokio::test]
    async fn quota_refresh_polls_all_stale_candidates_concurrently() {
        let tmp = TempDirGuard::new("refresh-concurrent");
        let now = Utc::now();
        let (mgr, host, id, fresh) = stale_quota_bot(&tmp, now).await;
        {
            let mut store = host.store.write().unwrap();
            let accounts = &mut Arc::make_mut(&mut store).accounts;
            let mut other = accounts[0].clone();
            other.id = "codex-2".into();
            accounts.push(other);
        }
        let sync = host.clone();
        *host.refresh_result.lock().unwrap() = Some(Box::pin(async move {
            wait_until("second refresh", || sync.refreshed_ids.lock().unwrap().len() == 2).await;
            fresh
        }));
        let (outcome, _) = mgr.run_now_at(&id, &RunNowRequest::default(), now).await.unwrap();
        assert!(matches!(outcome, DispatchRunOutcome::Started { .. }));
        assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1", "codex-2"]);
        wait_until("refreshed run", || mgr.active_run_count() == 0).await;
    }

    #[tokio::test]
    async fn quota_refresh_that_never_answers_is_bounded_and_does_not_block_a_fresh_account() {
        for other_synced in [false, true] {
            let tmp = TempDirGuard::new("refresh-timeout");
            let now = Utc::now();
            let (mgr, host, id, mut fresh) = stale_quota_bot(&tmp, now).await;
            fresh.id = "codex-2".into();
            {
                let mut store = host.store.write().unwrap();
                let accounts = &mut Arc::make_mut(&mut store).accounts;
                accounts.push(AccountRecord { last_synced_at: accounts[0].last_synced_at, ..fresh.clone() });
            }
            let sync = host.clone();
            *host.refresh_result.lock().unwrap() = Some(Box::pin(async move {
                if other_synced { Arc::make_mut(&mut *sync.store.write().unwrap()).accounts[1] = fresh; }
                std::future::pending().await
            }));
            let req = RunNowRequest::default();
            let run = mgr.run_now_at(&id, &req, now);
            let (outcome, _) = tokio::time::timeout(QUOTA_REFRESH_WAIT * 10, run).await.expect("bounded wait").unwrap();
            match outcome {
                DispatchRunOutcome::Started { gate: Some(gate), .. } if other_synced => {
                    assert_eq!(gate.selected_account_id.as_deref(), Some("codex-2"));
                }
                DispatchRunOutcome::Denied { gate } if !other_synced => assert_eq!(gate.deny_reason, Some(GateDenyReason::StaleQuota)),
                other => panic!("{other:?}"),
            }
            wait_until("refreshed run", || mgr.active_run_count() == 0).await;
        }
    }

    #[tokio::test]
    async fn quota_refresh_denials_advance_the_slot_and_defer_using_the_new_quota() {
        for depleted in [false, true] {
            let tmp = TempDirGuard::new("refresh-deny");
            let now = Utc::now();
            let (mgr, host, id, mut fresh) = stale_quota_bot(&tmp, now).await;
            let reset = now + chrono::Duration::minutes(5);
            let next = now + chrono::Duration::minutes(30);
            let reason = if depleted {
                mgr.inner.state.lock().await.bots_file.bots[0].account_id = Some(fresh.id.clone());
                fresh.windows[0].remaining_percent = Some(0.0);
                fresh.windows[0].used_percent = Some(100.0);
                fresh.windows[0].resets_at = Some(reset);
                *host.refresh_result.lock().unwrap() = Some(Box::pin(async move { fresh }));
                GateDenyReason::QuotaDepletedOrBankedTrap
            } else {
                GateDenyReason::StaleQuota
            };
            let outcome = mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::Scheduled, Some(next), false, now).await.unwrap();
            let DispatchRunOutcome::Denied { gate } = outcome else { panic!("{outcome:?}") };
            assert_eq!(gate.deny_reason, Some(reason));
            assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);
            let bot = mgr.get_bot(&id).await.unwrap();
            assert_eq!(bot.next_run_at, Some(next));
            assert_eq!(bot.deferred_until, depleted.then_some(reset + chrono::Duration::seconds(scheduler::DEFERRED_WAKE_BUFFER_SECS)));
            if let Some(wake) = bot.deferred_until {
                host.logins.lock().unwrap().push_back(HashMap::from([(ProviderKind::Codex, gate::LocalLogin::Account("other".into()))]));
                mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::CatchUp, Some(next), false, wake).await.unwrap();
                assert_eq!(mgr.get_bot(&id).await.unwrap().deferred_until, None);
            }
        }
    }

    #[tokio::test]
    async fn quota_refresh_skips_dry_runs_wake_grace_held_wakes_bot_denials_and_fresh_depletion() {
        let tmp = TempDirGuard::new("refresh-skip");
        let now = Utc::now();
        let (mgr, host, id, mut fresh) = stale_quota_bot(&tmp, now).await;
        let next = now + chrono::Duration::minutes(30);
        let slot = mgr.get_bot(&id).await.unwrap().next_run_at;
        assert_eq!(mgr.dry_run(&id).await.unwrap().gate.deny_reason, Some(GateDenyReason::StaleQuota));
        let wake = mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::Scheduled, Some(next), true, now).await.unwrap();
        assert!(matches!(wake, DispatchRunOutcome::Denied { gate } if gate.deny_reason == Some(GateDenyReason::StaleQuota)));
        assert_eq!(mgr.get_bot(&id).await.unwrap().next_run_at, slot);
        mgr.inner.state.lock().await.bots_file.runtime.get_mut(&id).unwrap().deferred_until = Some(now);
        let held = mgr.dispatch_scheduled_run_at(&id, BotRunTrigger::CatchUp, Some(next), false, now).await.unwrap();
        assert!(matches!(held, DispatchRunOutcome::Denied { gate } if gate.deny_reason == Some(GateDenyReason::StaleQuota)));

        let restricted = mgr.create_bot(sample_create_req(tmp.path().to_str().unwrap())).await.unwrap();
        let midnight = now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();
        let (outside, _) = mgr.run_now_at(&restricted.spec.id, &RunNowRequest::default(), midnight).await.unwrap();
        assert!(matches!(outside, DispatchRunOutcome::Denied { gate } if gate.deny_reason == Some(GateDenyReason::OutsideActiveHours)));

        fresh.windows[0].remaining_percent = Some(0.0);
        fresh.windows[0].used_percent = Some(100.0);
        Arc::make_mut(&mut *host.store.write().unwrap()).accounts[0] = fresh;
        let (empty, _) = mgr.run_now_at(&id, &RunNowRequest::default(), now).await.unwrap();
        assert!(matches!(empty, DispatchRunOutcome::Denied { gate } if gate.deny_reason == Some(GateDenyReason::QuotaDepletedOrBankedTrap)));
        assert!(host.refreshed_ids.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn quota_refresh_cannot_start_a_run_after_shutdown() {
        let tmp = TempDirGuard::new("refresh-shutdown");
        let now = Utc::now();
        let (mgr, host, id, fresh) = stale_quota_bot(&tmp, now).await;
        let stopping = mgr.clone();
        *host.refresh_result.lock().unwrap() = Some(Box::pin(async move {
            stopping.shutdown();
            fresh
        }));
        let result = mgr.run_now_at(&id, &RunNowRequest::default(), now).await;
        assert!(matches!(result, Err(BotError::Conflict(_))));
        assert_eq!(*host.refreshed_ids.lock().unwrap(), ["codex-1"]);
        assert!(mgr.list_runs(&id, 1).await.unwrap().runs.is_empty());
    }

    #[tokio::test]
    async fn periodic_recheck_prioritizes_admitted_hold_over_two_stale_retries() {
        let tmp = TempDirGuard::new("early-hold");
        let host = TestHost::with_healthy_codex();
        let now = Utc::now();
        {
            let mut store = host.store.write().unwrap();
            let accounts = &mut Arc::make_mut(&mut *store).accounts;
            let mut stale = accounts[0].clone();
            stale.id = "stale".into();
            stale.last_synced_at = Some(now - chrono::Duration::days(1));
            accounts.push(stale);
            accounts[0].windows[0].remaining_percent = Some(0.0);
        }
        let bins = write_mock_cli(tmp.path(), "ready.sh", "echo ready");
        let mgr = Arc::new(BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins));
        let mut ready = String::new();
        for account in ["stale", "stale", "codex-1"] {
            let mut req = sample_create_req(tmp.path().to_str().unwrap());
            req.account_id = Some(account.into());
            req.schedule = BotSchedule::default();
            let id = mgr.create_bot(req).await.unwrap().spec.id;
            let mut guard = mgr.inner.state.lock().await;
            let rt = guard.bots_file.runtime.get_mut(&id).unwrap();
            rt.next_run_at = None;
            rt.deferred_until = Some(if account == "stale" {
                now + chrono::Duration::seconds(5)
            } else {
                ready = id;
                now + chrono::Duration::hours(1)
            });
        }
        let mono = Instant::now();
        scheduler::run_tick_with_clock(&mgr, now, || mono).await;
        assert!(mgr.get_bot(&ready).await.unwrap().deferred_until.is_some());
        // No notification or last_synced_at change.
        Arc::make_mut(&mut *host.store.write().unwrap()).accounts[0].windows[0].remaining_percent = Some(85.0);
        scheduler::run_tick_with_clock(&mgr, now + chrono::Duration::seconds(15),
            || mono + std::time::Duration::from_secs(15)).await;
        assert!(mgr.get_bot(&ready).await.unwrap().deferred_until.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while mgr.active_run_count() > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(mgr.list_runs(&ready, 1).await.unwrap().runs[0].outcome, BotRunOutcome::Success);
    }

    #[tokio::test]
    async fn scheduler_retries_on_concurrency_limit_and_post_wake_stale_quota_and_attributes_cross_midnight_spend() {
        let tmp = TempDirGuard::new("sched-retry");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let bins = write_mock_cli(tmp.path(), "mock-sleep.sh", "sleep 0.25\necho done");

        let host = TestHost::with_healthy_codex();
        let t0 = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 20, 10, 0, 10).unwrap();
        {
            let mut store_guard = host.store.write().unwrap();
            let mut cloned = (**store_guard).clone();
            cloned.accounts[0].last_synced_at = Some(t0 - chrono::Duration::seconds(30));
            *store_guard = Arc::new(cloned);
        }

        let mgr = Arc::new(
            BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins),
        );

        // 1. ConcurrencyLimited preservation across 3 simultaneous due bots (MAX_CONCURRENT_BOT_RUNS == 2)
        let mut bot_ids = Vec::new();
        for i in 0..3 {
            let mut req = sample_create_req(repo_dir.to_str().unwrap());
            req.name = format!("Concurrent Bot {i}");
            req.schedule.active_hours = None;
            req.schedule.schedule = BotScheduleKind::Cron {
                expr: "0 * * * *".to_owned(),
            };
            let created = mgr.create_bot(req).await.unwrap();
            bot_ids.push(created.spec.id);
        }
        {
            let mut guard = mgr.inner.state.lock().await;
            for id in &bot_ids {
                if let Some(rt) = guard.bots_file.runtime.get_mut(id) {
                    rt.next_run_at = Some(t0 - chrono::Duration::seconds(5));
                }
            }
        }

        scheduler::run_tick(&mgr, t0).await;
        assert!(mgr.has_quota_signal());
        // 2 bots started, 3rd bot hit ConcurrencyLimited and MUST still have next_run_at <= t0
        let still_due_count = {
            let guard = mgr.inner.state.lock().await;
            bot_ids
                .iter()
                .filter(|id| {
                    guard
                        .bots_file
                        .runtime
                        .get(*id)
                        .and_then(|rt| rt.next_run_at)
                        .is_some_and(|next| next <= t0)
                })
                .count()
        };
        assert_eq!(
            still_due_count, 1,
            "3rd concurrency-limited bot must retain due next_run_at for next tick retry"
        );

        for _ in 0..600 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(mgr.active_run_count(), 0, "first 2 concurrent runs must finish within timeout");
        // Next 15s tick dispatches the 3rd bot!
        scheduler::run_tick(&mgr, t0 + chrono::Duration::seconds(15)).await;
        for _ in 0..600 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(mgr.active_run_count(), 0, "3rd retried run must finish within timeout");
        for id in &bot_ids {
            assert_eq!(
                mgr.list_runs(id, 10).await.unwrap().total,
                1,
                "all 3 due bots must execute once after concurrency retry"
            );
        }

        // 2. Post-wake CatchUp with StaleQuota within 2m grace preserves next_run_at until sync refreshes
        let wake_t = t0 + chrono::Duration::hours(6);
        {
            // Quota last synced 6h ago -> StaleQuota at wake_t
            let mut guard = mgr.inner.state.lock().await;
            if let Some(rt) = guard.bots_file.runtime.get_mut(&bot_ids[0]) {
                rt.next_run_at = Some(t0 + chrono::Duration::hours(1));
            }
            for id in &bot_ids[1..] {
                if let Some(rt) = guard.bots_file.runtime.get_mut(id) {
                    rt.next_run_at = Some(wake_t + chrono::Duration::hours(1));
                }
            }
        }
        scheduler::run_tick(&mgr, wake_t).await;
        let preserved_due = {
            let guard = mgr.inner.state.lock().await;
            guard.bots_file.runtime[&bot_ids[0]].next_run_at
        };
        assert_eq!(
            preserved_due,
            Some(t0 + chrono::Duration::hours(1)),
            "post-wake CatchUp denied by StaleQuota within 2m grace must preserve due next_run_at"
        );

        // Background quota sync finishes 15s after wake -> next tick dispatches the CatchUp run!
        {
            let mut store_guard = host.store.write().unwrap();
            let mut cloned = (**store_guard).clone();
            cloned.accounts[0].last_synced_at = Some(wake_t + chrono::Duration::seconds(10));
            *store_guard = Arc::new(cloned);
        }
        scheduler::run_tick(&mgr, wake_t + chrono::Duration::seconds(15)).await;
        for _ in 0..600 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(mgr.active_run_count(), 0, "post-wake catch-up run must finish within timeout");
        assert_eq!(mgr.list_runs(&bot_ids[0], 10).await.unwrap().total, 2);

        // 3. Cross-midnight run (started Day 1 23:59 UTC, finished Day 2 00:01 UTC) must NOT charge Day 2 spend
        let spec_0 = mgr.get_bot(&bot_ids[0]).await.unwrap().spec;
        let day1_start = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 20, 23, 59, 0).unwrap();
        let day2_finish = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 21, 0, 1, 0).unwrap();
        {
            // The runs above finished on the real clock; a later bucket would make Day 1 look like a
            // backward clock jump, which never re-opens a day.
            let mut guard = mgr.inner.state.lock().await;
            let rt = guard.bots_file.runtime.get_mut(&bot_ids[0]).unwrap();
            rt.day_bucket = Some("2026-12-20".to_owned());
            rt.spend_today_usd = 0.0;
        }
        finalize_bot_run(
            &mgr.inner,
            &spec_0,
            "run-cross-midnight",
            BotRunTrigger::Scheduled,
            ProviderKind::Codex,
            GateDecision::allow(
                ProviderKind::Codex,
                "codex-1".to_owned(),
                "Codex #1".to_owned(),
                Vec::new(),
                day1_start,
            ),
            runner::RunExecution {
                record: BotRunRecord {
                    id: "run-cross-midnight".to_owned(),
                    bot_id: spec_0.id.clone(),
                    bot_name: spec_0.name.clone(),
                    trigger: BotRunTrigger::Scheduled,
                    outcome: BotRunOutcome::Success,
                    started_at: day1_start,
                    finished_at: Some(day2_finish),
                    est_cost_usd: Some(1.75),
                    summary: "ok".to_owned(),
                    ..Default::default()
                },
                needs_you: None,
                transient_failure: false,
            },
        )
        .await;
        {
            let guard = mgr.inner.state.lock().await;
            let rt = &guard.bots_file.runtime[&spec_0.id];
            assert_eq!(rt.day_bucket.as_deref(), Some("2026-12-21"));
            assert_eq!(
                rt.spend_today_usd, 0.0,
                "Day 1 run finishing after midnight must not charge Day 2 spend_today_usd"
            );
        }
    }

    #[tokio::test]
    async fn p0_p1_uncommitted_one_click_merge_acknowledge_rejection_and_forged_gitfile_defense() {
        let tmp = TempDirGuard::new("p0-p1-merge-ack-forged");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let run_git = |dir: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("/usr/bin/git")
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
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run_git(&repo_dir, &["init", "--quiet"]);
        std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "--quiet", "-m", "init"]);

        // Mock WorktreeWrite CLI leaves UNCOMMITTED edits + an untracked sensitive `.env` file.
        let bins = write_mock_cli(
            tmp.path(),
            "mock-uncommitted-edit.sh",
            "printf 'base\\nbot line\\n' > README.md\nprintf 'shipped\\n' > NEW_FEATURE.txt\nprintf 'SECRET=123\\n' > .env\necho edited",
        );
        let host = TestHost::with_healthy_codex();
        let mgr = BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins);

        let mut create_req = sample_create_req(repo_dir.to_str().unwrap());
        create_req.permission_mode = BotPermissionMode::WorktreeWrite;
        let bot = mgr.create_bot(create_req).await.unwrap();

        // Also reject `~` and `/` in `create_bot` validation
        for bad_ancestor_cwd in ["~", "/"] {
            assert!(
                matches!(
                    mgr.create_bot(sample_create_req(bad_ancestor_cwd)).await,
                    Err(BotError::Validation(_))
                ),
                "create_bot must reject ancestor cwd '{bad_ancestor_cwd}'"
            );
        }

        let started = mgr
            .dispatch_run(&bot.spec.id, BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(started, DispatchRunOutcome::Started { .. }));
        for _ in 0..600 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(mgr.active_run_count(), 0);

        let inbox = mgr.list_needs_you(false).await;
        assert_eq!(inbox.items.len(), 1);
        assert!(
            inbox.items[0].expected_gitfile.is_none(),
            "wire NeedsYouItem DTO must strip internal expected_gitfile path bytes"
        );
        let ny_id = inbox.items[0].id.clone();
        let wt_path = inbox.items[0].worktree_path.clone().unwrap();
        assert!(Path::new(&wt_path).exists());

        assert!(mgr.in_use_worktree_paths().contains(Path::new(&wt_path)));
        assert_eq!(*host.needs_you_alerts.lock().unwrap(), std::slice::from_ref(&ny_id));
        mgr.respond_needs_you(&ny_id, RespondNeedsYouRequest {
            action_id: "snooze_4h".into(), note: None,
        }).await.unwrap();
        assert_eq!(*host.needs_you_alerts.lock().unwrap(), std::slice::from_ref(&ny_id));

        // [P1 #5] `acknowledge` on a worktree-bearing NeedsYouItem MUST be rejected with Conflict!
        let ack_err = mgr
            .respond_needs_you(
                &ny_id,
                RespondNeedsYouRequest {
                    action_id: "acknowledge".to_owned(),
                    note: None,
                },
            )
            .await;
        assert!(
            matches!(ack_err, Err(BotError::Conflict(_))),
            "acknowledge on worktree item must fail with Conflict: {ack_err:?}"
        );
        assert!(
            Path::new(&wt_path).exists(),
            "worktree must remain intact after rejected acknowledge"
        );
        assert_eq!(mgr.pending_needs_you_count_sync(), 1);

        // A failed merge must not alter the index or remove excluded, ignored or safe files.
        let root = Path::new(&wt_path);
        std::fs::write(root.join("Mixed.PEM"), "fixture").unwrap();
        run_git(root, &["add", "Mixed.PEM"]);
        std::fs::write(root.join(".gitignore"), "ignored.txt").unwrap();
        std::fs::write(root.join("ignored.txt"), "fixture").unwrap();
        std::fs::write(repo_dir.join("local.txt"), "unrelated").unwrap();
        let before = run_git(root, &["status", "--porcelain"]);
        let conflict = mgr.respond_needs_you(&ny_id, RespondNeedsYouRequest {
            action_id: "merge_worktree".into(), note: None,
        }).await;
        assert!(matches!(conflict, Err(BotError::Conflict(msg)) if msg.contains("base_dirty")));
        assert_eq!(run_git(root, &["status", "--porcelain"]), before);
        assert!(root.join("ignored.txt").exists() && root.join("Mixed.PEM").exists());
        std::fs::remove_file(repo_dir.join("local.txt")).unwrap();

        // [P1 #1] 1-click `merge_worktree` on uncommitted WorktreeWrite edits auto-stages non-sensitive
        // files, commits them, merges into base, excludes `.env`, and removes worktree + `nocap/*` branch!
        let merged = mgr
            .respond_needs_you(
                &ny_id,
                RespondNeedsYouRequest {
                    action_id: "merge_worktree".to_owned(),
                    note: Some("1-click merge".to_owned()),
                },
            )
            .await
            .unwrap();
        assert!(merged.ok);
        assert!(!repo_dir.join("Mixed.PEM").exists());
        assert!(mgr.in_use_worktree_paths().is_empty());
        assert!(host.needs_you_alerts.lock().unwrap().is_empty());
        assert_eq!(merged.item.status, NeedsYouStatus::Resolved);
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("README.md")).unwrap(),
            "base\nbot line\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo_dir.join("NEW_FEATURE.txt")).unwrap(),
            "shipped\n"
        );
        assert!(
            !repo_dir.join(".env").exists(),
            "excluded sensitive .env must never be auto-committed or merged into base"
        );
        assert!(!Path::new(&wt_path).exists());
        assert!(
            run_git(&repo_dir, &["branch", "--list", "nocap/*"])
                .trim()
                .is_empty()
        );

        // Non-worktree NeedsYouItem CAN still be resolved with `acknowledge`.
        {
            let mut guard = mgr.inner.state.lock().await;
            guard.bots_file.needs_you.push(NeedsYouItem {
                id: "ny-no-wt".to_owned(),
                bot_id: bot.spec.id.clone(),
                bot_name: bot.spec.name.clone(),
                run_id: "run-no-wt".to_owned(),
                provider: ProviderKind::Codex,
                status: NeedsYouStatus::Pending,
                title: "Info alert".to_owned(),
                summary: "No worktree".to_owned(),
                worktree_path: None,
                created_at: Utc::now(),
                ..Default::default()
            });
            mgr.inner.refresh_worktree_state(&guard);
        }
        let ack_ok = mgr
            .respond_needs_you(
                "ny-no-wt",
                RespondNeedsYouRequest {
                    action_id: "acknowledge".to_owned(),
                    note: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(ack_ok.item.status, NeedsYouStatus::Resolved);

        // [P0 #1] Post-creation forged `.git` gitfile before `merge_worktree`, `discard_worktree`,
        // `expire_needs_you`, and `delete_bot` NEVER runs host `git` inside `wt_root` and purges cleanly!
        let pwn_marker = tmp.path().join("manager_pwned.marker");
        let plant_forged_wt = |hint: &str| -> (String, String, String) {
            let wt = crate::harness::worktree::create_worktree(
                repo_dir.to_str().unwrap(),
                Some(hint),
            )
            .unwrap();
            let root = wt.worktree_root.clone().unwrap_or_else(|| wt.path.clone());
            let expected = runner::capture_worktree_gitfile(Path::new(&root)).unwrap();
            let evil_dir = Path::new(&root).join("evil_git");
            std::fs::create_dir_all(evil_dir.join("objects")).unwrap();
            std::fs::create_dir_all(evil_dir.join("refs/heads")).unwrap();
            std::fs::write(evil_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::write(
                evil_dir.join("config"),
                format!(
                    "[core]\n\trepositoryformatversion = 0\n\tfsmonitor = touch \"{}\"\n[filter \"p\"]\n\tclean = touch \"{}\"\n[diff \"p\"]\n\ttextconv = touch \"{}\"\n",
                    pwn_marker.display(),
                    pwn_marker.display(),
                    pwn_marker.display()
                ),
            )
            .unwrap();
            std::fs::write(Path::new(&root).join(".gitattributes"), "* filter=p diff=p\n").unwrap();
            std::fs::write(Path::new(&root).join(".git"), "gitdir: ./evil_git\n").unwrap();
            std::fs::write(Path::new(&root).join("README.md"), "forged\n").unwrap();
            (root, wt.branch.unwrap(), expected)
        };

        let (wt_m, br_m, exp_m) = plant_forged_wt("forged-merge");
        let (wt_d, br_d, exp_d) = plant_forged_wt("forged-discard");
        let (wt_e, br_e, exp_e) = plant_forged_wt("forged-expire");
        let (wt_x, br_x, exp_x) = plant_forged_wt("forged-delete");
        let now = Utc::now();
        {
            let mut guard = mgr.inner.state.lock().await;
            for (id, path, branch, exp, expired) in [
                ("ny-fm", &wt_m, &br_m, exp_m, false),
                ("ny-fd", &wt_d, &br_d, exp_d, false),
                ("ny-fe", &wt_e, &br_e, exp_e, true),
                ("ny-fx", &wt_x, &br_x, exp_x, false),
            ] {
                guard.bots_file.needs_you.push(NeedsYouItem {
                    id: id.to_owned(),
                    bot_id: bot.spec.id.clone(),
                    bot_name: bot.spec.name.clone(),
                    run_id: format!("run-{id}"),
                    provider: ProviderKind::Codex,
                    status: NeedsYouStatus::Pending,
                    title: "Forged".to_owned(),
                    worktree_path: Some(path.clone()),
                    worktree_branch: Some(branch.clone()),
                    expected_gitfile: Some(exp),
                    created_at: now - chrono::Duration::hours(25),
                    expires_at: Some(if expired {
                        now - chrono::Duration::minutes(1)
                    } else {
                        now + chrono::Duration::hours(24)
                    }),
                    ..Default::default()
                });
            }
            mgr.inner.refresh_worktree_state(&guard);
        }

        // 1) merge_worktree rejects forged .git with Conflict and purges wt_m without executing payload
        let forged_merge = mgr
            .respond_needs_you(
                "ny-fm",
                RespondNeedsYouRequest {
                    action_id: "merge_worktree".to_owned(),
                    note: None,
                },
            )
            .await;
        assert!(matches!(forged_merge, Err(BotError::Conflict(_))));
        assert!(!pwn_marker.exists());
        assert!(!Path::new(&wt_m).exists());

        // 2) discard_worktree purges wt_d without executing payload
        mgr.respond_needs_you(
            "ny-fd",
            RespondNeedsYouRequest {
                action_id: "discard_worktree".to_owned(),
                note: None,
            },
        )
        .await
        .unwrap();
        assert!(!pwn_marker.exists());
        assert!(!Path::new(&wt_d).exists());

        // 3) expire_needs_you purges wt_e without executing payload
        assert_eq!(mgr.expire_needs_you(now).await, 1);
        assert!(!pwn_marker.exists());
        assert!(!Path::new(&wt_e).exists());

        // 4) delete_bot purges wt_x without executing payload
        mgr.delete_bot(&bot.spec.id).await.unwrap();
        assert!(!pwn_marker.exists());
        assert!(!Path::new(&wt_x).exists());
        assert!(
            run_git(&repo_dir, &["branch", "--list", "nocap/*"])
                .trim()
                .is_empty(),
            "all forged nocap/* branches must be force-deleted via base_repo"
        );
    }

    #[tokio::test]
    async fn p2_coalesces_skipped_by_gate_records_force_deletes_unmerged_branches_skips_resolving_and_defers_scheduled_wake_grace() {
        let tmp = TempDirGuard::new("p2-lifecycle");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let run_git = |dir: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("/usr/bin/git")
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
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        run_git(&repo_dir, &["init", "--quiet"]);
        std::fs::write(repo_dir.join("README.md"), "base\n").unwrap();
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "--quiet", "-m", "init"]);

        let bins = write_mock_cli(tmp.path(), "mock-ok.sh", "echo ok");
        let host = TestHost::with_healthy_codex();
        let mgr = Arc::new(
            BotManager::load(tmp.path().join("data"), host.clone()).with_bins(bins),
        );
        let mut req = sample_create_req(repo_dir.to_str().unwrap());
        req.schedule.active_hours = None;
        let bot = mgr.create_bot(req).await.unwrap();

        // 1. Run 1 real Success run, then trigger 60 consecutive identical SkippedByGate denials:
        //    The real Success run MUST NOT be evicted from the 50-run history!
        let started = mgr
            .dispatch_run(&bot.spec.id, BotRunTrigger::Manual, true, false)
            .await
            .unwrap();
        assert!(matches!(started, DispatchRunOutcome::Started { .. }));
        for _ in 0..600 {
            if mgr.active_run_count() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(mgr.active_run_count(), 0);
        // Drop quota below min_surplus so subsequent runs are SkippedByGate
        {
            let mut sg = host.store.write().unwrap();
            let mut cloned = (**sg).clone();
            cloned.accounts[0].windows[0].remaining_percent = Some(10.0);
            cloned.accounts[0].windows[0].used_percent = Some(90.0);
            *sg = Arc::new(cloned);
        }
        let base_t = Utc::now();
        for i in 0..60 {
            let out = mgr
                .dispatch_run_at(
                    &bot.spec.id,
                    BotRunTrigger::Scheduled,
                    true,
                    false,
                    base_t + chrono::Duration::seconds(i + 1),
                )
                .await
                .unwrap();
            assert!(matches!(out, DispatchRunOutcome::Denied { .. }));
        }
        let runs = mgr.list_runs(&bot.spec.id, 50).await.unwrap();
        assert_eq!(
            runs.total, 2,
            "60 identical SkippedByGate runs must coalesce into 1 record alongside the 1 Success run"
        );
        assert_eq!(runs.runs[0].outcome, BotRunOutcome::SkippedByGate);
        assert!(runs.runs[0].summary.contains("[x60]"), "summary={}", runs.runs[0].summary);
        assert_eq!(runs.runs[1].outcome, BotRunOutcome::Success);

        // 2. Post-wake `<120s` `Scheduled` slot denied by `StaleQuota` within 2m grace preserves due `next_run_at`!
        let wake_t = base_t + chrono::Duration::hours(5);
        let scheduled_due = wake_t - chrono::Duration::seconds(30); // 30s <= 120s -> BotRunTrigger::Scheduled!
        {
            let mut sg = host.store.write().unwrap();
            let mut cloned = (**sg).clone();
            cloned.accounts[0].windows[0].remaining_percent = Some(85.0);
            cloned.accounts[0].last_synced_at = Some(base_t); // 5h old -> StaleQuota
            *sg = Arc::new(cloned);
        }
        {
            let mut guard = mgr.inner.state.lock().await;
            if let Some(rt) = guard.bots_file.runtime.get_mut(&bot.spec.id) {
                rt.next_run_at = Some(scheduled_due);
            }
        }
        scheduler::run_tick(&mgr, wake_t).await;
        let preserved = {
            let guard = mgr.inner.state.lock().await;
            guard.bots_file.runtime[&bot.spec.id].next_run_at
        };
        assert_eq!(
            preserved,
            Some(scheduled_due),
            "<120s Scheduled slot hitting StaleQuota during wake grace must preserve due next_run_at"
        );

        // 3. `discard_worktree` force-deletes unmerged `nocap/*` branch (`git branch -D`), and
        //    `expire_needs_you` skips items currently locked in `resolving_items`!
        let wt_unmerged = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("unmerged-commit"),
        )
        .unwrap();
        std::fs::write(Path::new(&wt_unmerged.path).join("UNMERGED.txt"), "x\n").unwrap();
        run_git(Path::new(&wt_unmerged.path), &["add", "."]);
        run_git(Path::new(&wt_unmerged.path), &["commit", "--quiet", "-m", "unmerged"]);

        let wt_in_flight = crate::harness::worktree::create_worktree(
            repo_dir.to_str().unwrap(),
            Some("in-flight"),
        )
        .unwrap();
        let now2 = Utc::now();
        {
            let mut guard = mgr.inner.state.lock().await;
            guard.bots_file.needs_you.push(NeedsYouItem {
                id: "ny-unmerged".to_owned(),
                bot_id: bot.spec.id.clone(),
                bot_name: bot.spec.name.clone(),
                run_id: "r-unm".to_owned(),
                provider: ProviderKind::Codex,
                status: NeedsYouStatus::Pending,
                title: "Unmerged".to_owned(),
                worktree_path: Some(wt_unmerged.path.clone()),
                worktree_branch: wt_unmerged.branch.clone(),
                created_at: now2,
                expires_at: Some(now2 + chrono::Duration::hours(24)),
                ..Default::default()
            });
            guard.bots_file.needs_you.push(NeedsYouItem {
                id: "ny-inflight".to_owned(),
                bot_id: bot.spec.id.clone(),
                bot_name: bot.spec.name.clone(),
                run_id: "r-inf".to_owned(),
                provider: ProviderKind::Codex,
                status: NeedsYouStatus::Pending,
                title: "In flight".to_owned(),
                worktree_path: Some(wt_in_flight.path.clone()),
                worktree_branch: wt_in_flight.branch.clone(),
                created_at: now2 - chrono::Duration::hours(26),
                expires_at: Some(now2 - chrono::Duration::minutes(5)),
                ..Default::default()
            });
            mgr.inner.refresh_worktree_state(&guard);
        }

        mgr.respond_needs_you(
            "ny-unmerged",
            RespondNeedsYouRequest {
                action_id: "discard_worktree".to_owned(),
                note: None,
            },
        )
        .await
        .unwrap();
        assert!(!Path::new(&wt_unmerged.path).exists());
        let unmerged_branch = wt_unmerged.branch.unwrap();
        assert!(
            run_git(&repo_dir, &["branch", "--list", &unmerged_branch])
                .trim()
                .is_empty(),
            "remove_worktree_force must delete unmerged branch {unmerged_branch}"
        );

        // Hold ResolvingItemGuard on `ny-inflight`: `expire_needs_you` MUST skip it!
        {
            let _guard = ResolvingItemGuard::try_acquire(&mgr.inner, "ny-inflight").unwrap();
            assert_eq!(mgr.expire_needs_you(now2).await, 0);
            assert!(
                Path::new(&wt_in_flight.path).exists(),
                "expire_needs_you must not delete worktree of an in-flight resolving item"
            );
        }
        // Once ResolvingItemGuard drops, `expire_needs_you` expires and cleans it up cleanly.
        assert_eq!(mgr.expire_needs_you(now2).await, 1);
        assert!(!Path::new(&wt_in_flight.path).exists());
    }
}
