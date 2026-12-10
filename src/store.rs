use crate::models::{
    AccountCredentials, AccountRecord, AccountSource, AccountUsageLedger, AutoRedeemBankedSettings,
    AutoStart5hSettings, DailyQuotaDelta, NotificationSettings, PersistedStore, PromoEvent,
    ProviderKind, TelegramSettings,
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

#[derive(Debug)]
pub enum ActivateApiCreditError {
    NotFound,
    Ineligible(ApiCreditPinReason),
    Persist(String),
}

#[derive(Debug)]
pub enum ApiCreditPinReason {
    Disabled,
    MissingKey,
    NoAllowance,
    Exhausted,
}

impl ActivateApiCreditError {
    pub fn message(&self, lang: &str) -> String {
        use ApiCreditPinReason::*;
        let ko = lang == "ko";
        let (en, kr) = match self {
            Self::NotFound => ("Account not found.", "계정을 찾을 수 없습니다."),
            Self::Ineligible(Disabled) => (
                "A disabled account cannot be pinned.",
                "비활성화된 계정은 API 우선 계정으로 지정할 수 없습니다.",
            ),
            Self::Ineligible(MissingKey) => (
                "Register this account's API key in macOS Keychain first.",
                "먼저 이 계정의 API 키를 macOS Keychain에 등록해 주세요.",
            ),
            Self::Ineligible(NoAllowance) => (
                "This account has no monthly free API credits.",
                "월간 무료 API 크레딧이 없는 계정입니다.",
            ),
            Self::Ineligible(Exhausted) => (
                "This account has exhausted its free credits for this cycle.",
                "이번 주기 무료 크레딧이 소진되었거나 한도에 도달한 계정입니다.",
            ),
            Self::Persist(detail) => {
                return if ko {
                    format!("API 우선 계정 설정을 저장하지 못했습니다. {detail}")
                } else {
                    format!("Could not save API credit pin settings. {detail}")
                };
            }
        };
        if ko { kr } else { en }.to_owned()
    }
}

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
        Self::load_from_base(base)
    }

    fn load_from_base(base: PathBuf) -> Self {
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

        let previous_pins = data.active_api_accounts.len();
        data.active_api_accounts.retain(|provider, id| {
            data.accounts
                .iter()
                .any(|a| a.id == *id && a.enabled && a.provider == *provider)
                && data
                    .api_credit_vaults
                    .get(id)
                    .is_some_and(|meta| meta.has_key)
        });
        dirty |= data.active_api_accounts.len() != previous_pins;

        if dirty && !load_failed {
            let _ = write_json_atomic_0600(&path, &data);
        }

        Self::from_data(path, data, load_failed)
    }

    #[cfg(test)]
    pub(crate) fn test_fixture(data: PersistedStore) -> Self {
        let path =
            std::env::temp_dir().join(format!("nocap-store-test-{}.json", uuid::Uuid::new_v4()));
        Self::from_data(path, data, false)
    }

    fn from_data(path: PathBuf, data: PersistedStore, load_failed: bool) -> Self {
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

    /// Cheap shared read-only snapshot (no deep clone once store internals are Arc-backed).
    pub async fn snapshot_arc(&self) -> Arc<PersistedStore> {
        Arc::new(self.data.read().await.clone())
    }

    /// Monotonic counter bumped on every committed mutation; use as a cache key.
    pub fn generation(&self) -> u64 {
        self.write_seq.load(Ordering::Acquire)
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
            if synced.last_error.is_none() && synced.is_weekly_only() {
                existing
                    .windows
                    .retain(|w| !matches!(w.id.as_str(), "manual-session" | "five_hour"));
            }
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
            let source = existing.billing.renewal_source.as_deref();
            let merge_billing = match synced.billing.renewal_source.as_deref() {
                Some("api") => source != Some("manual"),
                Some("api_anchor") => matches!(source, None | Some("api_anchor")),
                _ => false,
            };
            if merge_billing {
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
        self.update_account_if_changed(id, |account| {
            f(account);
            (account.clone(), true)
        })
        .await
    }

    /// Check and update the same account under the write lock. The callback reports
    /// whether it changed the account so read-only polling outcomes skip persistence.
    pub async fn update_account_if_changed<T>(
        &self,
        id: &str,
        update: impl FnOnce(&mut AccountRecord) -> (T, bool),
    ) -> Result<Option<T>, String> {
        let mut guard = self.data.write().await;
        let Some(account) = guard.accounts.iter_mut().find(|a| a.id == id) else {
            return Ok(None);
        };
        let (result, changed) = update(account);
        if changed {
            self.persist_locked(&guard).await?;
        }
        Ok(Some(result))
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        let mut guard = self.data.write().await;
        let before = guard.accounts.len();
        guard.accounts.retain(|a| a.id != id);
        let removed = guard.accounts.len() < before;
        if removed {
            guard.usage_ledger.remove(id);
            guard.api_credit_vaults.remove(id);
            guard.active_api_accounts.retain(|_, v| v != id);
            self.persist_locked(&guard).await?;
        }
        Ok(removed)
    }

    pub async fn update_api_credit_vault<F, T>(
        &self,
        account_id: &str,
        update: F,
    ) -> Result<T, String>
    where
        F: FnOnce(&mut Option<crate::models::ApiCreditVaultMeta>) -> T,
    {
        let mut guard = self.data.write().await;
        let before = guard.api_credit_vaults.get(account_id).cloned();
        let mut entry = before.clone();
        let out = update(&mut entry);
        if entry.is_some() && !guard.accounts.iter().any(|a| a.id == account_id) {
            return Err("account not found".into());
        }
        if entry == before {
            return Ok(out);
        }
        let has_key = entry.as_ref().is_some_and(|m| m.has_key);
        let previous_pins = guard.active_api_accounts.clone();
        match entry {
            Some(meta) => {
                guard.api_credit_vaults.insert(account_id.to_owned(), meta);
            }
            None => {
                guard.api_credit_vaults.remove(account_id);
            }
        }
        if !has_key {
            guard.active_api_accounts.retain(|_, v| v != account_id);
        }
        if let Err(error) = self.persist_locked(&guard).await {
            guard.api_credit_vaults.remove(account_id);
            guard
                .api_credit_vaults
                .extend(before.map(|meta| (account_id.to_owned(), meta)));
            guard.active_api_accounts = previous_pins;
            return Err(error);
        }
        Ok(out)
    }

    pub async fn activate_api_credit_account(
        &self,
        account_id: &str,
        now: DateTime<Utc>,
    ) -> Result<crate::models::ProviderKind, ActivateApiCreditError> {
        let mut guard = self.data.write().await;
        let Some(acc) = guard.accounts.iter().find(|a| a.id == account_id) else {
            return Err(ActivateApiCreditError::NotFound);
        };
        use ActivateApiCreditError::Ineligible;
        if !acc.enabled {
            return Err(Ineligible(ApiCreditPinReason::Disabled));
        }
        let Some(meta) = guard
            .api_credit_vaults
            .get(account_id)
            .filter(|m| m.has_key)
        else {
            return Err(Ineligible(ApiCreditPinReason::MissingKey));
        };
        let (allowance, exhausted) =
            crate::api_credits::account_credit_limits(acc, &guard, meta, now);
        if allowance <= 0.0 {
            return Err(Ineligible(ApiCreditPinReason::NoAllowance));
        }
        if exhausted {
            return Err(Ineligible(ApiCreditPinReason::Exhausted));
        }
        let provider = acc.provider;
        let changed =
            guard.active_api_accounts.get(&provider).map(String::as_str) != Some(account_id);
        if changed {
            let previous = guard
                .active_api_accounts
                .insert(provider, account_id.to_owned());
            if let Err(error) = self.persist_locked(&guard).await {
                guard.active_api_accounts.remove(&provider);
                guard
                    .active_api_accounts
                    .extend(previous.map(|id| (provider, id)));
                return Err(ActivateApiCreditError::Persist(error));
            }
        }
        Ok(provider)
    }

    pub async fn clear_api_credit_pin(
        &self,
        account_id: &str,
    ) -> Result<bool, ActivateApiCreditError> {
        let mut guard = self.data.write().await;
        if !guard.accounts.iter().any(|acc| acc.id == account_id) {
            return Err(ActivateApiCreditError::NotFound);
        }
        let previous = guard.active_api_accounts.clone();
        guard.active_api_accounts.retain(|_, v| v != account_id);
        if guard.active_api_accounts.len() == previous.len() {
            return Ok(false);
        }
        if let Err(error) = self.persist_locked(&guard).await {
            guard.active_api_accounts = previous;
            return Err(ActivateApiCreditError::Persist(error));
        }
        Ok(true)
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

    pub async fn update_auto_redeem_banked(
        &self,
        mut settings: AutoRedeemBankedSettings,
    ) -> Result<AutoRedeemBankedSettings, String> {
        settings.lead_minutes = settings.normalized_lead_minutes();
        let mut guard = self.data.write().await;
        guard.auto_redeem_banked = settings.clone();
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

    pub async fn set_default_country(
        &self,
        country: Option<String>,
    ) -> Result<Option<String>, String> {
        let mut guard = self.data.write().await;
        guard.default_country = country.clone();
        self.persist_locked(&guard).await?;
        Ok(country)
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
                let oauth_score = if a.source == AccountSource::OAuth {
                    10
                } else {
                    0
                };
                let billing_score = if a.billing.monthly_cost.is_some() {
                    4
                } else {
                    0
                };
                let reset_score = if !a.manual_banked_resets.is_empty() {
                    2
                } else {
                    0
                };
                (
                    oauth_score + billing_score + reset_score,
                    store
                        .api_credit_vaults
                        .get(&a.id)
                        .is_some_and(|v| v.has_key),
                )
            })
            .unwrap();

        for &idx in &indices {
            if idx == keeper {
                continue;
            }
            let dup = store.accounts[idx].clone();
            let keep = &mut store.accounts[keeper];
            // The account ID is also the Keychain address. Keep a separately keyed
            // duplicate when merging it would invalidate that address or the canonical OAuth ID.
            if store
                .api_credit_vaults
                .get(&dup.id)
                .is_some_and(|v| v.has_key)
            {
                continue;
            }
            if keep.email.is_none() {
                keep.email = dup.email;
            }
            if keep.billing.monthly_cost.is_none() && dup.billing.monthly_cost.is_some() {
                let keep_country = keep.billing.country.clone();
                keep.billing = dup.billing;
                if keep.billing.country.is_none() {
                    keep.billing.country = keep_country;
                }
            } else if keep.billing.country.is_none() && dup.billing.country.is_some() {
                keep.billing.country = dup.billing.country;
            }
            for perk_id in dup.claimed_perks {
                if !keep.claimed_perks.contains(&perk_id) {
                    keep.claimed_perks.push(perk_id);
                }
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
            store.api_credit_vaults.remove(&dup.id);
            store.active_api_accounts.retain(|_, v| v != &dup.id);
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
    let Some(win) = account
        .windows
        .iter()
        .find(|w| crate::models::is_aggregate_weekly_window(w))
    else {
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
                id: "seven_day".into(),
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
            claimed_perks: vec![],
        }
    }

    fn fixture_store(account: AccountRecord) -> Store {
        Store::test_fixture(PersistedStore {
            accounts: vec![account],
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn vault_update_rejects_missing_account_and_rolls_back_failed_write() {
        let acc = make_acc(0.0, Utc::now());
        let id = acc.id.clone();
        let store = fixture_store(acc);
        let keyed = crate::models::ApiCreditVaultMeta {
            has_key: true,
            ..Default::default()
        };
        let missing = store
            .update_api_credit_vault("deleted", |slot| *slot = Some(keyed.clone()))
            .await;
        assert_eq!(missing.unwrap_err(), "account not found");
        assert!(store.snapshot().await.api_credit_vaults.is_empty());
        assert!(!store.path.exists());

        // A directory at the destination forces the final atomic rename to fail.
        std::fs::create_dir(&store.path).unwrap();
        assert!(
            store
                .update_api_credit_vault(&id, |slot| *slot = Some(keyed.clone()))
                .await
                .is_err()
        );
        assert!(store.snapshot().await.api_credit_vaults.is_empty());
        {
            let mut data = store.data.write().await;
            data.api_credit_vaults.insert(id.clone(), keyed.clone());
            data.active_api_accounts
                .insert(ProviderKind::Claude, id.clone());
        }
        assert!(
            store
                .update_api_credit_vault(&id, |slot| *slot = None)
                .await
                .is_err()
        );
        let snapshot = store.snapshot().await;
        assert_eq!(snapshot.api_credit_vaults[&id], keyed);
        assert_eq!(snapshot.active_api_accounts[&ProviderKind::Claude], id);
        std::fs::remove_dir(&store.path).unwrap();
    }

    #[tokio::test]
    async fn load_persists_only_enabled_existing_keyed_pins() {
        for (exists, enabled, has_key, valid) in [
            (false, true, true, false),
            (true, false, true, false),
            (true, true, false, false),
            (true, true, true, true),
        ] {
            let base =
                std::env::temp_dir().join(format!("nocap-pin-test-{}", uuid::Uuid::new_v4()));
            let path = base.join("nocap/store.json");
            let mut data = PersistedStore {
                ledger_version: 2,
                ..Default::default()
            };
            let mut acc = make_acc(0.0, Utc::now());
            let id = acc.id.clone();
            acc.enabled = enabled;
            if exists {
                data.accounts.push(acc);
            }
            data.api_credit_vaults.insert(
                id.clone(),
                crate::models::ApiCreditVaultMeta {
                    has_key,
                    ..Default::default()
                },
            );
            data.active_api_accounts.insert(ProviderKind::Claude, id);
            write_json_atomic_0600(&path, &data).unwrap();
            let store = Store::load_from_base(base.clone());
            let pins = store.snapshot().await.active_api_accounts;
            assert_eq!(pins.contains_key(&ProviderKind::Claude), valid);
            let disk: PersistedStore =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(disk.active_api_accounts, pins);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn dedup_keeps_keychain_ids_metadata_and_their_pin_addressable() {
        use crate::models::ApiCreditVaultMeta;
        let keyed = |id: &str| ApiCreditVaultMeta {
            has_key: true,
            key_hint: Some(format!("fixture-{id}")),
            input_tokens: 123,
            ..Default::default()
        };
        let account = |id: &str, source: AccountSource| {
            let mut acc = make_acc(0.0, Utc::now());
            acc.id = id.to_owned();
            acc.provider = ProviderKind::Codex;
            acc.source = source;
            acc.credentials = Some(
                serde_json::from_value(serde_json::json!({"external_account_id":"shared"}))
                    .unwrap(),
            );
            acc
        };
        let mut data = PersistedStore::default();
        data.accounts = vec![
            account("vault", AccountSource::LocalAuto),
            account("empty", AccountSource::LocalAuto),
        ];
        data.api_credit_vaults
            .insert("vault".into(), keyed("vault"));
        data.active_api_accounts
            .insert(ProviderKind::Codex, "vault".into());
        assert!(dedup_codex_accounts(&mut data));
        assert_eq!(data.accounts.len(), 1);
        assert_eq!(data.accounts[0].id, "vault");
        data.accounts
            .push(account("canonical", AccountSource::OAuth));
        data.accounts
            .push(account("unkeyed", AccountSource::LocalAuto));
        assert!(dedup_codex_accounts(&mut data));
        for both_keyed in [false, true] {
            if both_keyed {
                data.api_credit_vaults
                    .insert("canonical".into(), keyed("canonical"));
            }
            assert!(!dedup_codex_accounts(&mut data));
            assert_eq!(data.accounts.len(), 2);
            assert!(
                data.accounts
                    .iter()
                    .any(|a| a.id == "canonical" && a.source == AccountSource::OAuth)
            );
            assert!(data.accounts.iter().any(|a| a.id == "vault"));
            assert_eq!(data.api_credit_vaults["vault"], keyed("vault"));
            assert_eq!(data.active_api_accounts[&ProviderKind::Codex], "vault");
        }
    }

    #[tokio::test]
    async fn billing_sync_respects_manual_and_exact_source_precedence() {
        let mut existing = make_acc(20.0, Utc::now());
        existing.billing.renewal_day = Some(5);
        existing.billing.next_renewal_date = Some("2027-01-05".into());
        existing.billing.auto_renew = false;
        let store = fixture_store(existing.clone());
        for source in [
            None,
            Some("api_anchor"),
            Some("api"),
            Some("claude_web"),
            Some("play_store"),
            Some("manual"),
        ] {
            for incoming in ["api_anchor", "api"] {
                existing.billing.renewal_source = source.map(str::to_owned);
                store.upsert_account(existing.clone()).await.unwrap();
                let mut synced = existing.clone();
                synced.billing.renewal_source = Some(incoming.into());
                synced.billing.renewal_day = Some(28);
                synced.billing.next_renewal_date = (incoming == "api").then(|| "2026-12-28".into());
                synced.billing.auto_renew = true;

                let merged = store
                    .merge_sync_result_guarded(&synced, None, true)
                    .await
                    .unwrap()
                    .unwrap();
                let expected = match source {
                    Some("manual") => &existing.billing,
                    Some("claude_web" | "play_store" | "api") if incoming == "api_anchor" => {
                        &existing.billing
                    }
                    _ => &synced.billing,
                };
                assert_eq!(
                    merged.billing.renewal_source, expected.renewal_source,
                    "{source:?} <- {incoming}"
                );
                assert_eq!(merged.billing.renewal_day, expected.renewal_day);
                assert_eq!(merged.billing.next_renewal_date, expected.next_renewal_date);
                assert_eq!(merged.billing.auto_renew, expected.auto_renew);
            }
        }
        std::fs::remove_file(&store.path).unwrap();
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
    fn ledger_uses_seven_day_even_when_fable_is_first() {
        let now = Utc::now();
        let reset = now + Duration::days(4);
        let mut account = make_acc(20.0, reset);
        let fable = QuotaWindow {
            id: "claude-fable-weekly".into(),
            label: "Fable Weekly".into(),
            used_percent: Some(90.0),
            remaining_percent: Some(10.0),
            resets_at: Some(now + Duration::days(2)),
            ..account.windows[0].clone()
        };
        account.windows.insert(0, fable);
        let mut ledgers = HashMap::new();
        record_account_usage_delta(&mut ledgers, &account, now);
        account.windows[0].used_percent = Some(5.0);
        account.windows[0].remaining_percent = Some(95.0);
        account.windows[1].used_percent = Some(35.0);
        account.windows[1].remaining_percent = Some(65.0);
        record_account_usage_delta(&mut ledgers, &account, now);
        account.windows.pop();
        record_account_usage_delta(&mut ledgers, &account, now);

        let ledger = &ledgers[&account.id];
        assert_eq!(ledger.seed_used_pct, 20.0);
        assert_eq!(ledger.last_weekly_used_pct, Some(35.0));
        assert_eq!(ledger.seed_window_resets_at, Some(reset));
        assert_eq!(ledger.last_weekly_resets_at, Some(reset));
        assert_eq!(ledger.daily_deltas.len(), 1);
        assert_eq!(ledger.daily_deltas[0].used_pct_delta, 15.0);
    }

    #[tokio::test]
    async fn successful_weekly_only_sync_removes_stale_sessions_from_disk() {
        let mut synced = make_acc(20.0, Utc::now() + Duration::days(4));
        synced.plan = Some("Ultra".into());
        let mut existing = synced.clone();
        let five_hour = QuotaWindow {
            id: "five_hour".into(),
            label: "Session (5h)".into(),
            window_seconds: Some(18_000),
            used_percent: Some(0.0),
            remaining_percent: Some(100.0),
            resets_at: None,
            extra_note: None,
        };
        existing.windows.push(five_hour.clone());
        synced.windows.push(QuotaWindow {
            id: "manual-session".into(),
            ..five_hour.clone()
        });
        let store = fixture_store(existing);

        assert!(synced.is_weekly_only());
        let merged = store.merge_sync_result(&synced).await.unwrap().unwrap();
        let persisted: PersistedStore =
            serde_json::from_slice(&std::fs::read(&store.path).unwrap()).unwrap();
        for account in [&merged, &persisted.accounts[0]] {
            assert_eq!(account.windows.len(), 1);
            assert_eq!(account.windows[0].id, "seven_day");
        }

        synced.last_error = Some("fixture sync error".into());
        let failed = store.merge_sync_result(&synced).await.unwrap().unwrap();
        assert!(failed.windows.iter().any(|w| w.id == "manual-session"));
        synced.last_error = None;
        synced.windows.push(five_hour);
        let capped = store.merge_sync_result(&synced).await.unwrap().unwrap();
        assert!(capped.windows.iter().any(|w| w.id == "five_hour"));
        std::fs::remove_file(&store.path).unwrap();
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
