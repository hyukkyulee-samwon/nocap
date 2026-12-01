use crate::models::{
    AccountRecord, AccountSource, AccountUsageLedger, AutoStart5hSettings, DailyQuotaDelta,
    NotificationSettings, PersistedStore, PromoEvent, ProviderKind, TelegramSettings,
};
use chrono::{DateTime, Duration, Utc};
use std::{collections::HashMap, path::PathBuf};
use tokio::sync::RwLock;

pub struct Store {
    path: PathBuf,
    data: RwLock<PersistedStore>,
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

        let mut data = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) => serde_json::from_str::<PersistedStore>(&raw).unwrap_or_default(),
                Err(_) => PersistedStore::default(),
            }
        } else {
            PersistedStore::default()
        };

        // One-time v2 ledger hygiene migration: clear pre-v1.2.24 rollover-glitch spikes
        // and cleanly re-seed from current account weekly windows.
        let mut dirty = false;
        if data.ledger_version < 2 {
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
        if dedup_codex_accounts(&mut data) {
            dirty = true;
        }

        if dirty {
            if let Ok(json) = serde_json::to_string_pretty(&data) {
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                    }
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }

        Self {
            path,
            data: RwLock::new(data),
        }
    }

    pub fn store_path(&self) -> &PathBuf {
        &self.path
    }

    async fn persist_locked(path: &PathBuf, data: &PersistedStore) -> Result<(), String> {
        let json = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn snapshot(&self) -> PersistedStore {
        self.data.read().await.clone()
    }

    pub async fn upsert_account(&self, account: AccountRecord) -> Result<AccountRecord, String> {
        let mut guard = self.data.write().await;
        record_account_usage_delta(&mut guard.usage_ledger, &account, Utc::now());
        if let Some(existing) = guard.accounts.iter_mut().find(|a| a.id == account.id) {
            *existing = account.clone();
        } else {
            guard.accounts.push(account.clone());
        }
        Self::persist_locked(&self.path, &guard).await?;
        Ok(account)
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
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(updated)
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.accounts.len();
        guard.accounts.retain(|a| a.id != id);
        let removed = guard.accounts.len() < before;
        if removed {
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(removed)
    }

    pub async fn add_promo_event(&self, event: PromoEvent) -> Result<PromoEvent, String> {
        let mut guard = self.data.write().await;
        guard.promo_events.push(event.clone());
        Self::persist_locked(&self.path, &guard).await?;
        Ok(event)
    }

    pub async fn delete_promo_event(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.promo_events.len();
        guard.promo_events.retain(|e| e.id != id);
        let removed = guard.promo_events.len() < before;
        if removed {
            Self::persist_locked(&self.path, &guard).await?;
        }
        Ok(removed)
    }

    pub async fn update_notifications(
        &self,
        settings: NotificationSettings,
    ) -> Result<NotificationSettings, String> {
        let mut guard = self.data.write().await;
        guard.notifications = settings.clone();
        Self::persist_locked(&self.path, &guard).await?;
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
        Self::persist_locked(&self.path, &guard).await?;
        Ok(settings)
    }

    pub async fn set_auto_failover_codex(&self, enabled: bool) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        guard.auto_failover_codex = enabled;
        Self::persist_locked(&self.path, &guard).await?;
        Ok(enabled)
    }

    pub async fn update_telegram(
        &self,
        settings: TelegramSettings,
    ) -> Result<TelegramSettings, String> {
        let mut guard = self.data.write().await;
        guard.telegram = settings.clone();
        Self::persist_locked(&self.path, &guard).await?;
        Ok(settings)
    }

    pub async fn set_menu_bar_mode(&self, mode: String) -> Result<String, String> {
        let normalized = match mode.as_str() {
            "overall" | "providers" | "cook_first" | "urgent_reset" => mode,
            _ => "overall".into(),
        };
        let mut guard = self.data.write().await;
        guard.menu_bar_mode = normalized.clone();
        Self::persist_locked(&self.path, &guard).await?;
        Ok(normalized)
    }

    pub async fn set_sync_interval_mins(&self, mins: u32) -> Result<u32, String> {
        let normalized = match mins {
            5 | 10 | 15 | 30 => mins,
            _ => 10,
        };
        let mut guard = self.data.write().await;
        guard.sync_interval_mins = normalized;
        Self::persist_locked(&self.path, &guard).await?;
        Ok(normalized)
    }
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

    let cutoff = (now - Duration::days(31)).format("%Y-%m-%d").to_string();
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
