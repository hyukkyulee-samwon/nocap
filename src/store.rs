use crate::models::{
    AccountCredentials, AccountRecord, AccountSource, AccountUsageLedger, AutoStart5hSettings,
    DailyQuotaDelta, NotificationSettings, PersistedStore, PromoEvent, ProviderKind,
    TelegramSettings,
};
use chrono::{DateTime, Duration, Utc};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::RwLock;

pub struct Store {
    path: PathBuf,
    data: RwLock<PersistedStore>,
    load_failed: AtomicBool,
    write_seq: AtomicU64,
    persist_gate: Arc<StdMutex<u64>>,
}

impl Store {
    pub fn load() -> Self {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join("nocap");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("store.json");

        // Seamless one-time migration from legacy directory if needed
        if !path.exists() {
            let legacy = base.join("token-radar").join("store.json");
            if legacy.exists() {
                if std::fs::copy(&legacy, &path).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                    }
                }
            }
        }

        let mut load_failed = false;
        let mut data = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<PersistedStore>(&raw) {
                    Ok(parsed) => parsed,
                    Err(e) => {
                        tracing::error!("Failed to parse store.json: {e}; backing up corrupt file");
                        let bak = path.with_extension(format!("json.corrupt.{}.bak", Utc::now().timestamp()));
                        let _ = std::fs::copy(&path, &bak);
                        load_failed = true;
                        let mut def = PersistedStore::default();
                        def.ledger_version = 2;
                        def
                    }
                },
                Err(e) => {
                    tracing::error!("Failed to read store.json: {e}; refusing unguarded overwrites");
                    let bak = path.with_extension(format!("json.readerr.{}.bak", Utc::now().timestamp()));
                    let _ = std::fs::copy(&path, &bak);
                    load_failed = true;
                    let mut def = PersistedStore::default();
                    def.ledger_version = 2;
                    def
                }
            }
        } else {
            PersistedStore::default()
        };

        // One-time v2 ledger hygiene migration: clear pre-v1.2.24 rollover-glitch spikes
        // and cleanly re-seed from current account weekly windows.
        let mut dirty = false;
        if !load_failed && data.ledger_version < 2 {
            data.usage_ledger.clear();
            let now = Utc::now();
            let accounts_snapshot = data.accounts.clone();
            for acc in &accounts_snapshot {
                record_account_usage_delta(&mut data.usage_ledger, acc, now);
            }
            data.ledger_version = 2;
            dirty = true;
        }

        // Deduplicate Codex accounts that share the same ChatGPT workspace external_account_id
        // (e.g. an OAuth account later switched into ~/.codex/auth.json and re-discovered as codex-local-*)
        if !load_failed && dedup_codex_accounts(&mut data) {
            dirty = true;
        }

        if dirty && !load_failed {
            let _ = write_json_atomic_0600(&path, &data);
        }

        Self {
            path,
            data: RwLock::new(data),
            load_failed: AtomicBool::new(load_failed),
            write_seq: AtomicU64::new(0),
            persist_gate: Arc::new(StdMutex::new(0)),
        }
    }

    pub fn store_path(&self) -> &PathBuf {
        &self.path
    }

    async fn persist_locked(&self, data: &PersistedStore) -> Result<(), String> {
        if self.load_failed.load(Ordering::Acquire) {
            // Back up existing store.json before allowing any write after a startup read/parse error
            if self.path.exists() {
                let bak = self
                    .path
                    .with_extension(format!("json.recovery.{}.bak", Utc::now().timestamp()));
                if std::fs::copy(&self.path, &bak).is_err() {
                    return Err("store.json 복구 백업 실패로 덮어쓰기를 중단했습니다".into());
                }
            }
            self.load_failed.store(false, Ordering::Release);
        }
        let seq = self.write_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let path_owned = self.path.clone();
        let gate = Arc::clone(&self.persist_gate);
        tokio::task::spawn_blocking(move || {
            let mut latest = gate.lock().unwrap_or_else(|e| e.into_inner());
            if seq < *latest {
                // A newer snapshot already persisted while this task was queued/cancelled
                return Ok(());
            }
            write_raw_json_atomic_0600(&path_owned, &json)?;
            *latest = seq;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub async fn snapshot(&self) -> PersistedStore {
        self.data.read().await.clone()
    }

    pub async fn telegram_settings(&self) -> TelegramSettings {
        self.data.read().await.telegram.clone()
    }

    pub async fn notifications_enabled(&self) -> bool {
        self.data.read().await.notifications.enabled
    }

    pub async fn session_done_enabled(&self) -> bool {
        let g = self.data.read().await;
        g.notifications.enabled && g.notifications.session_done
    }

    pub async fn account_by_id(&self, id: &str) -> Option<AccountRecord> {
        let g = self.data.read().await;
        g.accounts.iter().find(|a| a.id == id).cloned()
    }

    pub async fn enabled_account_ids(&self) -> Vec<String> {
        let g = self.data.read().await;
        g.accounts
            .iter()
            .filter(|a| a.enabled)
            .map(|a| a.id.clone())
            .collect()
    }

    pub async fn upsert_account(&self, account: AccountRecord) -> Result<AccountRecord, String> {
        let mut guard = self.data.write().await;
        record_account_usage_delta(&mut guard.usage_ledger, &account, Utc::now());
        if let Some(existing) = guard.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account.clone();
        } else {
            guard.accounts.push(account.clone());
        }
        self.persist_locked(&guard).await?;
        Ok(account)
    }

    /// Safely merges background/manual sync output into an existing account without overwriting
    /// concurrent user edits (`label`, `billing`, `manual_banked_resets`, `task_tags`, `enabled`),
    /// without clobbering fresh out-of-band OAuth re-logins, and without resurrecting deleted accounts.
    pub async fn merge_sync_result(&self, synced: &AccountRecord) -> Result<Option<AccountRecord>, String> {
        self.merge_sync_result_guarded(synced, None, false).await
    }

    pub async fn merge_sync_result_guarded(
        &self,
        synced: &AccountRecord,
        pre_sync_creds: Option<&AccountCredentials>,
        check_pre_creds: bool,
    ) -> Result<Option<AccountRecord>, String> {
        let mut guard = self.data.write().await;
        let Some(idx) = guard.accounts.iter().position(|a| a.id == synced.id) else {
            return Ok(None);
        };
        let merged = {
            let existing = &mut guard.accounts[idx];
            existing.windows = synced.windows.clone();
            existing.api_banked_resets = synced.api_banked_resets.clone();
            existing.extra_credits_balance = synced.extra_credits_balance;
            existing.profile_stats = synced.profile_stats.clone();
            existing.last_synced_at = synced.last_synced_at;
            existing.last_error = synced.last_error.clone();
            if synced.plan.is_some() {
                existing.plan = synced.plan.clone();
            }
            if synced.email.is_some() {
                existing.email = synced.email.clone();
            }
            if synced.credentials.is_some()
                && (!check_pre_creds || existing.credentials.as_ref() == pre_sync_creds)
            {
                existing.credentials = synced.credentials.clone();
            }
            // Merge provider-synced billing renewal date & auto_renew unless user manually pinned it
            if existing.billing.renewal_source.as_deref() != Some("manual")
                && matches!(
                    synced.billing.renewal_source.as_deref(),
                    Some("api" | "api_anchor")
                )
            {
                existing.billing.renewal_day = synced.billing.renewal_day;
                existing.billing.next_renewal_date = synced.billing.next_renewal_date.clone();
                existing.billing.auto_renew = synced.billing.auto_renew;
                existing.billing.renewal_source = synced.billing.renewal_source.clone();
                if existing.billing.currency.is_none() && synced.billing.currency.is_some() {
                    existing.billing.currency = synced.billing.currency.clone();
                }
            }
            // Upgrade auto-generated default placeholder labels to synced email/label if user never renamed it
            let is_default_label = matches!(
                existing.label.as_str(),
                "Claude 로컬 계정" | "Claude Code 로컬 계정" | "Codex 로컬 계정" | "Antigravity 로컬 계정"
            );
            if is_default_label && synced.label != existing.label {
                existing.label = synced.label.clone();
            }
            existing.clone()
        };
        record_account_usage_delta(&mut guard.usage_ledger, &merged, Utc::now());
        self.persist_locked(&guard).await?;
        Ok(Some(merged))
    }

    /// Persists rotated OAuth credentials even when a downstream provider call returns an `Err`
    /// (e.g. `not_limited`), without overwriting fresh credentials if the user re-logged concurrently.
    pub async fn persist_rotated_credentials(
        &self,
        id: &str,
        pre_creds: Option<&AccountCredentials>,
        post_creds: Option<&AccountCredentials>,
    ) {
        if post_creds.is_none() || post_creds == pre_creds {
            return;
        }
        let mut guard = self.data.write().await;
        let Some(existing) = guard.accounts.iter_mut().find(|a| a.id == id) else {
            return;
        };
        if existing.credentials.as_ref() == pre_creds {
            existing.credentials = post_creds.cloned();
            let _ = self.persist_locked(&guard).await;
        }
    }

    pub async fn dedup_codex_now(&self) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        if dedup_codex_accounts(&mut guard) {
            self.persist_locked(&guard).await?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn update_account<F>(&self, id: &str, f: F) -> Result<Option<AccountRecord>, String>
    where
        F: FnOnce(&mut AccountRecord),
    {
        let mut guard = self.data.write().await;
        let updated = if let Some(acc) = guard.accounts.iter_mut().find(|a| a.id == id) {
            f(acc);
            Some(acc.clone())
        } else {
            None
        };
        if updated.is_some() {
            self.persist_locked(&guard).await?;
        }
        Ok(updated)
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.accounts.len();
        guard.accounts.retain(|a| a.id != id);
        let removed = guard.accounts.len() < before;
        if removed {
            guard.usage_ledger.remove(id);
            self.persist_locked(&guard).await?;
        }
        Ok(removed)
    }

    pub async fn add_promo_event(&self, event: PromoEvent) -> Result<PromoEvent, String> {
        let mut guard = self.data.write().await;
        guard.promo_events.push(event.clone());
        self.persist_locked(&guard).await?;
        Ok(event)
    }

    pub async fn delete_promo_event(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.promo_events.len();
        guard.promo_events.retain(|e| e.id != id);
        let removed = guard.promo_events.len() < before;
        if removed {
            self.persist_locked(&guard).await?;
        }
        Ok(removed)
    }

    pub async fn update_notifications(
        &self,
        settings: NotificationSettings,
    ) -> Result<NotificationSettings, String> {
        let mut guard = self.data.write().await;
        guard.notifications = settings.clone();
        self.persist_locked(&guard).await?;
        Ok(settings)
    }

    pub async fn update_auto_start_5h(
        &self,
        mut settings: AutoStart5hSettings,
    ) -> Result<AutoStart5hSettings, String> {
        settings.active_start_hour = settings.active_start_hour.min(23);
        settings.active_end_hour = settings.active_end_hour.min(23);
        let mut guard = self.data.write().await;
        guard.auto_start_5h = settings.clone();
        self.persist_locked(&guard).await?;
        Ok(settings)
    }

    pub async fn set_auto_failover_codex(&self, enabled: bool) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        guard.auto_failover_codex = enabled;
        self.persist_locked(&guard).await?;
        Ok(enabled)
    }

    pub async fn update_telegram(
        &self,
        settings: TelegramSettings,
    ) -> Result<TelegramSettings, String> {
        let mut guard = self.data.write().await;
        guard.telegram = settings.clone();
        self.persist_locked(&guard).await?;
        Ok(settings)
    }

    pub async fn set_menu_bar_mode(&self, mode: String) -> Result<String, String> {
        let normalized = match mode.as_str() {
            "overall" | "providers" | "cook_first" | "urgent_reset" => mode,
            _ => "overall".into(),
        };
        let mut guard = self.data.write().await;
        guard.menu_bar_mode = normalized.clone();
        self.persist_locked(&guard).await?;
        Ok(normalized)
    }

    pub async fn set_sync_interval_mins(&self, mins: u32) -> Result<u32, String> {
        let normalized = match mins {
            5 | 10 | 15 | 30 => mins,
            _ => 10,
        };
        let mut guard = self.data.write().await;
        guard.sync_interval_mins = normalized;
        self.persist_locked(&guard).await?;
        Ok(normalized)
    }
}

/// Writes a JSON file atomically using a unique temp file created directly with mode `0600`
/// (eliminating both the `0644 -> 0600` TOCTOU window and concurrent daemon/CLI `.tmp` collisions).
pub fn write_json_atomic_0600<T: serde::Serialize>(
    path: &std::path::Path,
    data: &T,
) -> Result<(), String> {
    let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    write_raw_json_atomic_0600(path, &json)
}

fn write_raw_json_atomic_0600(path: &std::path::Path, json: &str) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let unique_ext = format!(
        "json.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp = path.with_extension(unique_ext);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(json.as_bytes()).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

pub fn history_archive_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("nocap").join("history.json")
}

/// Removes duplicate Codex accounts that share the same `external_account_id`
/// (e.g. `codex-oauth-<id>` and `codex-local-<id>` created after switching `~/.codex/auth.json`).
/// Keeps the OAuth entry (or the one with custom billing/label) and merges useful metadata.
pub fn dedup_codex_accounts(store: &mut PersistedStore) -> bool {
    let mut by_ext: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, acc) in store.accounts.iter().enumerate() {
        if acc.provider == ProviderKind::Codex {
            if let Some(ext) = acc
                .credentials
                .as_ref()
                .and_then(|c| c.external_account_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                by_ext.entry(ext.to_owned()).or_default().push(idx);
            }
        }
    }

    let mut remove_indices: Vec<usize> = Vec::new();
    for (_ext, indices) in by_ext {
        if indices.len() <= 1 {
            continue;
        }
        // Prefer OAuth (owns refresh_token), then whichever has manual billing cost configured
        let keeper = *indices
            .iter()
            .max_by_key(|&&i| {
                let a = &store.accounts[i];
                let oauth_score = if a.source == AccountSource::OAuth { 10 } else { 0 };
                let billing_score = if a.billing.monthly_cost.is_some() { 4 } else { 0 };
                let reset_score = if !a.manual_banked_resets.is_empty() { 2 } else { 0 };
                oauth_score + billing_score + reset_score
            })
            .unwrap();

        for &idx in &indices {
            if idx == keeper {
                continue;
            }
            let dup = store.accounts[idx].clone();
            let keep = &mut store.accounts[keeper];
            if keep.email.is_none() {
                keep.email = dup.email;
            }
            if keep.billing.monthly_cost.is_none() && dup.billing.monthly_cost.is_some() {
                keep.billing = dup.billing;
            }
            if let (Some(kc), Some(dc)) = (keep.credentials.as_mut(), dup.credentials) {
                if kc.refresh_token.as_deref().unwrap_or("").is_empty() {
                    kc.refresh_token = dc.refresh_token;
                }
                if kc.id_token.as_deref().unwrap_or("").is_empty() {
                    kc.id_token = dc.id_token;
                }
            }
            store.usage_ledger.remove(&dup.id);
            remove_indices.push(idx);
        }
    }

    if remove_indices.is_empty() {
        return false;
    }
    remove_indices.sort_unstable_by(|a, b| b.cmp(a));
    for idx in remove_indices {
        store.accounts.remove(idx);
    }
    true
}

/// Track server-side cross-device weekly quota consumption by recording positive `used_percent`
/// increments across syncs (including across weekly window resets) into a rolling 31-day ledger.
pub fn record_account_usage_delta(
    ledgers: &mut HashMap<String, AccountUsageLedger>,
    account: &AccountRecord,
    now: DateTime<Utc>,
) {
    if !account.enabled {
        return;
    }
    let weekly = account
        .windows
        .iter()
        .find(|w| w.window_seconds.is_some_and(|s| s >= 86_400))
        .or_else(|| {
            account.windows.iter().find(|w| {
                let l = w.label.to_ascii_lowercase();
                l.contains("weekly") || l.contains("7d")
            })
        });
    let Some(win) = weekly else {
        return;
    };
    let Some(curr_used) = win
        .used_percent
        .or_else(|| win.remaining_percent.map(|r| (100.0 - r).clamp(0.0, 100.0)))
    else {
        return;
    };
    let curr_used = curr_used.clamp(0.0, 100.0);

    let entry = ledgers
        .entry(account.id.clone())
        .or_insert_with(|| AccountUsageLedger {
            provider: account.provider,
            last_weekly_used_pct: None,
            last_weekly_resets_at: None,
            seed_used_pct: 0.0,
            seed_window_resets_at: None,
            daily_deltas: Vec::new(),
        });
    entry.provider = account.provider;

    let mut delta = 0.0f64;
    match entry.last_weekly_used_pct {
        None => {
            // First observation: store current week's already-burned % in the initial seed
            // (reconciled against the current 7-day window's local logs instead of 30d total)
            entry.seed_used_pct = (curr_used * 100.0).round() / 100.0;
            entry.seed_window_resets_at = win.resets_at;
        }
        Some(prev_used) => {
            // Only treat as a weekly reset rollover when usage ACTUALLY dropped significantly
            // (never re-add full curr_used just because resets_at shifted on a plan tier change
            // or window reorder while curr_used >= prev_used!).
            let reset_advanced = match (entry.last_weekly_resets_at, win.resets_at) {
                (Some(prev_r), Some(curr_r)) => (curr_r - prev_r).num_hours() >= 12,
                _ => false,
            };
            if (reset_advanced && curr_used < prev_used) || curr_used + 5.0 < prev_used {
                // Weekly quota reset occurred -> count any new usage burned since reset
                delta = curr_used;
            } else if curr_used > prev_used + 0.05 {
                delta = curr_used - prev_used;
            }
        }
    }

    entry.last_weekly_used_pct = Some(curr_used);
    if win.resets_at.is_some() {
        entry.last_weekly_resets_at = win.resets_at;
    }

    if delta > 0.05 {
        let today_key = now.format("%Y-%m-%d").to_string();
        if let Some(bucket) = entry.daily_deltas.iter_mut().find(|d| d.date == today_key) {
            // Sanity cap: at most 100% of a weekly quota per single account per day
            bucket.used_pct_delta =
                ((bucket.used_pct_delta + delta).min(100.0) * 100.0).round() / 100.0;
        } else {
            entry.daily_deltas.push(DailyQuotaDelta {
                date: today_key,
                used_pct_delta: (delta.min(100.0) * 100.0).round() / 100.0,
            });
        }
    }

    // Keep up to 10 years of daily server quota deltas for multi-year (1y / 3y / all-time) ROI reports
    let cutoff = (now - Duration::days(3660)).format("%Y-%m-%d").to_string();
    entry.daily_deltas.retain(|d| d.date >= cutoff);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AccountSource, BillingInfo, ProviderKind, QuotaWindow};

    fn make_acc(used: f64, resets_at: DateTime<Utc>) -> AccountRecord {
        AccountRecord {
            id: "test-claude".into(),
            provider: ProviderKind::Claude,
            source: AccountSource::LocalAuto,
            label: "Claude".into(),
            email: None,
            plan: None,
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![QuotaWindow {
                id: "weekly".into(),
                label: "Weekly (7d)".into(),
                remaining_percent: Some(100.0 - used),
                used_percent: Some(used),
                window_seconds: Some(604_800),
                resets_at: Some(resets_at),
                extra_note: None,
            }],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
        }
    }

    #[test]
    fn quota_delta_tracks_increments_and_weekly_resets() {
        let now = Utc::now();
        let r1 = now + Duration::days(3);
        let r2 = now + Duration::days(10);
        let mut ledgers = HashMap::new();

        record_account_usage_delta(&mut ledgers, &make_acc(20.0, r1), now);
        record_account_usage_delta(&mut ledgers, &make_acc(35.0, r1), now);
        record_account_usage_delta(&mut ledgers, &make_acc(8.0, r2), now);

        let ledger = &ledgers["test-claude"];
        assert!((ledger.seed_used_pct - 20.0).abs() < 0.01);
        let inc_pct: f64 = ledger.daily_deltas.iter().map(|d| d.used_pct_delta).sum();
        assert!((inc_pct - 23.0).abs() < 0.01);
        assert!(((ledger.seed_used_pct + inc_pct) - 43.0).abs() < 0.01);
    }

    #[test]
    fn resets_at_shift_without_usage_drop_does_not_inflate_delta() {
        let now = Utc::now();
        let r1 = now + Duration::days(4);
        let r2 = now + Duration::days(6); // e.g. plan upgrade or clock shift
        let mut ledgers = HashMap::new();

        record_account_usage_delta(&mut ledgers, &make_acc(35.0, r1), now);
        // resets_at shifts by 2 days while used stays 35% -> delta MUST be 0, NOT +35%!
        record_account_usage_delta(&mut ledgers, &make_acc(35.0, r2), now);
        // used rises to 37% -> delta MUST be +2%, NOT +37%!
        record_account_usage_delta(&mut ledgers, &make_acc(37.0, r1), now);

        let ledger = &ledgers["test-claude"];
        let inc_pct: f64 = ledger.daily_deltas.iter().map(|d| d.used_pct_delta).sum();
        assert!((inc_pct - 2.0).abs() < 0.01, "Expected +2% delta, got {inc_pct}%");
    }
}
