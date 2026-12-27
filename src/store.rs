use crate::models::{
    AccountCredentials, AccountRecord, AccountSource, AccountSwitchAuditRecord, AccountUsageLedger, ApiCreditVaultMeta,
    AutoFailoverPatch, AutoFailoverSettings, AutoRedeemBankedSettings, AutoStart5hSettings, BillingInfo, DailyQuotaDelta,
    NotificationSettings, PersistedStore, PromoEvent, ProviderKind, TelegramSettings,
};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock, atomic::{AtomicBool, AtomicU64, Ordering}},
};
use tokio::sync::oneshot;

#[derive(Debug)] pub enum ActivateApiCreditError { NotFound, Ineligible(ApiCreditPinReason), Persist(String) }
#[derive(Debug)] pub enum ApiCreditPinReason { Disabled, MissingKey, NoAllowance, Exhausted }

impl ActivateApiCreditError {
    pub fn message(&self, lang: &str) -> String {
        use ApiCreditPinReason::*;
        let ko = lang == "ko";
        let (en, kr) = match self {
            Self::NotFound => ("Account not found.", "계정을 찾을 수 없습니다."),
            Self::Ineligible(Disabled) => ("A disabled account cannot be pinned.", "비활성화된 계정은 API 우선 계정으로 지정할 수 없습니다."),
            Self::Ineligible(MissingKey) => ("Register this account's API key in macOS Keychain first.", "먼저 이 계정의 API 키를 macOS Keychain에 등록해 주세요."),
            Self::Ineligible(NoAllowance) => ("This account has no monthly free API credits.", "월간 무료 API 크레딧이 없는 계정입니다."),
            Self::Ineligible(Exhausted) => ("This account has exhausted its free credits for this cycle.", "이번 주기 무료 크레딧이 소진되었거나 한도에 도달한 계정입니다."),
            Self::Persist(d) => return if ko { format!("API 우선 계정 설정을 저장하지 못했습니다. {d}") } else { format!("Could not save API credit pin settings. {d}") },
        };
        if ko { kr } else { en }.to_owned()
    }
}

struct CommitQueue {
    staged: Option<Arc<PersistedStore>>,
    next_seq: u64,
    flushing: bool,
    waiters: Vec<oneshot::Sender<Result<(), String>>>,
}

struct StoreInner {
    path: PathBuf,
    disk_hash: StdMutex<Option<[u8; 32]>>,
    data: StdRwLock<Arc<PersistedStore>>,
    generation: AtomicU64,
    load_failed: AtomicBool,
    /// The legacy store exists but could not be migrated. Saving would create `store.json` and hide it for good.
    legacy_pending: bool,
    commit: StdMutex<CommitQueue>,
}

#[cfg(test)]
impl Drop for StoreInner {
    fn drop(&mut self) {
        // Each test fixture has its own random filename in the shared temp directory.
        if self.path.file_name().is_some_and(|s| s.as_encoded_bytes().starts_with(b"nocap-store-test-")) {
            let _ = std::fs::remove_file(self.path.with_extension("json.lock"));
        }
    }
}

pub struct Store {
    inner: Arc<StoreInner>,
    failover_policy: tokio::sync::Mutex<()>,
    on_session_done_change: Option<Box<dyn Fn(bool) + Send + Sync>>,
}

impl Store {
    pub fn load() -> Self {
        match env_data_dir() {
            Some(dir) => Self::load_from_dir(dir, None),
            None => Self::load_from_base(dirs::config_dir().unwrap_or_else(|| PathBuf::from("."))),
        }
    }

    fn load_from_base(base: PathBuf) -> Self {
        Self::load_from_dir(base.join("nocap"), Some(base.join("token-radar").join("store.json")))
    }

    fn load_from_dir(dir: PathBuf, legacy: Option<PathBuf>) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("store.json");
        let writer = store_writer(&path);
        let mut disk_hash = None;
        let mut legacy_pending = false;
        if matches!(path.try_exists(), Ok(false))
            && let Some(leg) = legacy.filter(|p| !matches!(p.try_exists(), Ok(false)))
            && let Err(e) = writer.as_ref().map_err(String::clone)
                .and_then(|_| read_store(&leg).map_err(|e| e.to_string())).and_then(|raw| publish_0600(&path, &path, &raw))
        {
            tracing::error!("Failed to migrate the legacy store.json: {e}");
            // Another process may have migrated it in the meantime.
            legacy_pending = !matches!(path.try_exists(), Ok(true));
        }
        let mut load_failed = legacy_pending;
        let mut data = if !matches!(path.try_exists(), Ok(false)) {
            let fallback = |tag: &str, err: &dyn std::fmt::Display, lf: &mut bool| {
                tracing::error!("Failed to load store.json ({tag}): {err}; backing up");
                if let Err(e) = backup_store(&path, tag) { tracing::error!("Failed to back up store.json ({tag}): {e}"); }
                *lf = true;
                PersistedStore { ledger_version: 2, ..Default::default() }
            };
            match read_store(&path) {
                Ok(raw) => {
                    disk_hash = Some(Sha256::digest(&raw).into());
                    serde_json::from_slice(&raw).unwrap_or_else(|e| fallback("corrupt", &json_error_position(&e), &mut load_failed))
                }
                Err(e) => fallback("readerr", &e, &mut load_failed),
            }
        } else { PersistedStore::default() };

        let mut dirty = false;
        if !load_failed && data.ledger_version < 2 {
            data.usage_ledger.clear();
            let now = Utc::now();
            for acc in &data.accounts { record_account_usage_delta(&mut data.usage_ledger, acc, now); }
            data.ledger_version = 2;
            dirty = true;
        }
        let mut account_moves = Vec::new();
        if !load_failed {
            account_moves = merge_codex_duplicates(&mut data);
            dirty |= !account_moves.is_empty();
            let today = chrono::Local::now().date_naive();
            for acc in &mut data.accounts { dirty |= acc.billing.pin_manual_end_date(today); }
        }
        let prev_pins = data.active_api_accounts.len();
        data.active_api_accounts.retain(|provider, id| {
            data.accounts.iter().any(|a| a.id == *id && a.enabled && a.provider == *provider)
                && data.api_credit_vaults.get(id).is_some_and(|m| m.has_key)
        });
        dirty |= data.active_api_accounts.len() != prev_pins;
        if dirty && !load_failed && writer.is_ok() && let Ok(hash) = write_store_locked(&path, &data) {
            disk_hash = Some(hash);
            crate::analytics::move_startup_history(&dir.join("history.json"), &account_moves);
        }
        drop(writer);
        if load_failed {
            // An orphan may be the only good copy left. Under a `.bak` name, later sweeps leave it alone.
            for tmp in stale_store_tmps(&dir, TMP_QUARANTINE_AGE) {
                let mut kept = tmp.clone().into_os_string();
                kept.push(".bak");
                if let Err(e) = std::fs::rename(&tmp, &kept) { tracing::warn!("Could not keep a store.json temp file as a backup: {e}"); }
            }
        } else {
            let swept = sweep_stale_store_tmp(&dir, TMP_ORPHAN_AGE);
            if swept > 0 { tracing::info!("Removed {swept} stale store.json temp file(s)"); }
        }
        Self::from_data(path, data, disk_hash, load_failed, legacy_pending)
    }

    #[cfg(test)]
    pub(crate) fn test_fixture(data: PersistedStore) -> Self {
        Self::from_data(std::env::temp_dir().join(format!("nocap-store-test-{}.json", uuid::Uuid::new_v4())), data, None, false, false)
    }

    fn from_data(path: PathBuf, data: PersistedStore, disk_hash: Option<[u8; 32]>, load_failed: bool, legacy_pending: bool) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                path, disk_hash: StdMutex::new(disk_hash), data: StdRwLock::new(Arc::new(data)), generation: AtomicU64::new(0),
                load_failed: AtomicBool::new(load_failed), legacy_pending,
                commit: StdMutex::new(CommitQueue { staged: None, next_seq: 0, flushing: false, waiters: Vec::new() }),
            }),
            failover_policy: tokio::sync::Mutex::new(()), on_session_done_change: None,
        }
    }

    pub(crate) fn read_arc(&self) -> Arc<PersistedStore> { Arc::clone(&*self.inner.data.read().unwrap_or_else(|e| e.into_inner())) }
    pub fn store_path(&self) -> &PathBuf { &self.inner.path }
    pub(crate) fn load_failed(&self) -> bool { self.inner.load_failed.load(Ordering::Acquire) }
    pub async fn snapshot(&self) -> PersistedStore { (*self.read_arc()).clone() }
    pub async fn snapshot_arc(&self) -> Arc<PersistedStore> { self.read_arc() }
    pub fn generation(&self) -> u64 { self.inner.generation.load(Ordering::Acquire) }
    pub async fn telegram_settings(&self) -> TelegramSettings { self.read_arc().telegram.clone() }
    pub async fn notifications_enabled(&self) -> bool { self.read_arc().notifications.enabled }
    pub fn session_done_enabled(&self) -> bool { let g = self.read_arc(); g.notifications.enabled && g.notifications.session_done }
    pub fn bind_session_done(&mut self, apply: impl Fn(bool) + Send + Sync + 'static) {
        apply(self.session_done_enabled());
        self.on_session_done_change = Some(Box::new(apply));
    }
    pub async fn account_by_id(&self, id: &str) -> Option<AccountRecord> { self.read_arc().accounts.iter().find(|a| a.id == id).cloned() }
    pub async fn enabled_account_ids(&self) -> Vec<String> { self.read_arc().accounts.iter().filter(|a| a.enabled).map(|a| a.id.clone()).collect() }

    async fn mutate_try<T, E>(&self, f: impl FnOnce(&mut PersistedStore) -> Result<(T, bool), E>, map_err: impl FnOnce(String) -> E) -> Result<T, E> {
        let (out, rx) = {
            let mut q = self.inner.commit.lock().unwrap_or_else(|e| e.into_inner());
            let had_staged = q.staged.is_some();
            let mut draft = q.staged.take().unwrap_or_else(|| self.read_arc());
            let (out, changed) = match f(Arc::make_mut(&mut draft)) {
                Ok(v) => v,
                Err(e) => { if had_staged { q.staged = Some(draft); } return Err(e); }
            };
            if !changed {
                if had_staged { q.staged = Some(draft); }
                return Ok(out);
            }
            sanitize_persisted_store(Arc::make_mut(&mut draft));
            q.staged = Some(draft);
            q.next_seq += 1;
            let (tx, rx) = oneshot::channel();
            q.waiters.push(tx);
            if !q.flushing { q.flushing = true; tokio::spawn(run_flusher(Arc::clone(&self.inner))); }
            (out, rx)
        };
        rx.await.unwrap_or_else(|_| Err("store persist flusher dropped".into())).map(|()| out).map_err(|err| {
            // A rejected stale write can still publish the other process's notification settings.
            if let Some(apply) = &self.on_session_done_change { apply(self.session_done_enabled()); }
            map_err(err)
        })
    }

    async fn mutate<T>(&self, f: impl FnOnce(&mut PersistedStore) -> T) -> Result<T, String> {
        self.mutate_try(|s| Ok((f(s), true)), std::convert::identity).await
    }
    async fn mutate_if<T>(&self, f: impl FnOnce(&mut PersistedStore) -> (T, bool)) -> Result<T, String> {
        self.mutate_try(|s| Ok(f(s)), std::convert::identity).await
    }

    pub async fn upsert_account(&self, account: AccountRecord) -> Result<AccountRecord, String> {
        self.mutate(|s| upsert_account_in(s, account)).await
    }

    pub async fn save_discovered_account(&self, mut account: AccountRecord, previous: Option<&AccountRecord>, startup: bool) -> Result<bool, String> {
        self.mutate_if(|s| {
            // A deletion or sign-in can already be staged while the last published snapshot still has the old card.
            let live = s.accounts.iter().find(|a| a.id == account.id);
            // Only an explicit scan can restore a removed login or replace an unreadable store.
            if startup && (self.load_failed() || live.is_some() || s.is_removed_login(account.provider, login_id(&account), account.email.as_deref())) {
                return (false, false);
            }
            match (previous, live) {
                (Some(prev), Some(now)) if prev.source == now.source && prev.credentials == now.credentials => {
                    // Billing callbacks and perk changes can arrive while discovery is polling.
                    let mut billing = now.billing.clone();
                    if prev.billing == now.billing {
                        merge_synced_billing(&mut billing, &account.billing);
                    }
                    account.billing = billing;
                    account.claimed_perks.clone_from(&now.claimed_perks);
                    if now.plan != prev.plan { account.plan.clone_from(&now.plan); }
                }
                (None, None) if !s.accounts.iter().any(|a| a.source == AccountSource::OAuth && same_login(a, &account)) => {}
                _ => return (false, false),
            }
            upsert_account_in(s, account);
            (true, true)
        }).await
    }

    pub async fn save_oauth_account(&self, synced: AccountRecord, explicit_label: bool) -> Result<(AccountRecord, Vec<String>), String> {
        self.mutate(|s| {
            let mut prior = s.accounts.iter().find(|a| a.id == synced.id).cloned();
            let locals: Vec<_> = s.accounts.extract_if(.., |a| a.source == AccountSource::LocalAuto && a.id != synced.id
                && !has_saved_key(&s.api_credit_vaults, &a.id) && same_login(a, &synced)).collect();
            let mut removed = Vec::new();
            for local in locals {
                move_account_history(s, &local.id, &synced.id);
                removed.push(local.id.clone());
                if let Some(keep) = &mut prior { fill_account_gaps(keep, &local); }
                else { prior = Some(local); }
            }
            let account = if let Some(mut keep) = prior {
                keep.id = synced.id.clone();
                keep.source = AccountSource::OAuth;
                // Without an e-mail the new label is a stopgap ("Codex 계정"), which says less than the old address.
                if explicit_label || !has_custom_label(&keep) && (synced.label.contains('@') || !keep.label.contains('@')) { keep.label = synced.label.clone(); }
                // A workspace can be shared. Never give a different user the prior user's cached grants.
                if synced.last_error.is_some() && synced.last_synced_at.is_none()
                    && keep.email.as_deref().zip(synced.email.as_deref()).is_none_or(|(a, b)| a.trim().eq_ignore_ascii_case(b.trim()))
                    && login_id(&keep).zip(login_id(&synced)).is_none_or(|(a, b)| a == b)
                {
                    keep.credentials = synced.credentials;
                    if synced.email.is_some() { keep.email = synced.email; }
                    keep.last_error = synced.last_error;
                } else {
                    merge_synced_fields(&mut keep, &synced);
                }
                keep
            } else { synced };
            (upsert_account_in(s, account), removed)
        }).await
    }

    pub async fn merge_sync_result(&self, synced: &AccountRecord) -> Result<Option<AccountRecord>, String> {
        self.merge_sync_result_guarded(synced, None, false).await
    }

    pub async fn merge_sync_result_guarded(&self, synced: &AccountRecord, pre_sync_creds: Option<&AccountCredentials>, check_pre_creds: bool) -> Result<Option<AccountRecord>, String> {
        self.mutate_if(|s| {
            let Some(ex) = s.accounts.iter_mut().find(|a| a.id == synced.id) else { return (None, false); };
            // The poll belongs to the login it started with. `persist_rotated_credentials` may already have
            // saved that login's rotated tokens, so the poll's own credentials are accepted as well.
            let same_unauthenticated_identity = |live: &AccountRecord, incoming: &AccountRecord| {
                match (
                    live.email.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    incoming.email.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => true,
                }
            };
            let same_login = if ex.credentials.is_none() && pre_sync_creds.is_none() {
                same_unauthenticated_identity(ex, synced)
            } else {
                ex.credentials.as_ref() == pre_sync_creds || ex.credentials == synced.credentials
            };
            if check_pre_creds && !same_login { return (Some(ex.clone()), false); }
            merge_synced_fields(ex, synced);
            let merged = ex.clone();
            record_account_usage_delta(&mut s.usage_ledger, &merged, Utc::now());
            (Some(merged), true)
        }).await
    }

    pub async fn persist_rotated_credentials(&self, id: &str, pre_creds: Option<&AccountCredentials>, post_creds: Option<&AccountCredentials>) -> bool {
        if post_creds.is_none() || post_creds == pre_creds { return false; }
        self.mutate_if(|s| {
            let changed = s.accounts.iter_mut().find(|a| a.id == id && a.credentials.as_ref() == pre_creds)
                .map(|a| a.credentials = post_creds.cloned()).is_some();
            (changed, changed)
        }).await.unwrap_or(false)
    }

    pub async fn update_account<F: FnOnce(&mut AccountRecord)>(&self, id: &str, f: F) -> Result<Option<AccountRecord>, String> {
        self.update_account_if_changed(id, |acc| { f(acc); (acc.clone(), true) }).await
    }

    pub async fn update_account_if_changed<T>(&self, id: &str, update: impl FnOnce(&mut AccountRecord) -> (T, bool)) -> Result<Option<T>, String> {
        self.mutate_if(|s| match s.accounts.iter_mut().find(|a| a.id == id) {
            Some(acc) => {
                let weekly = |a: &AccountRecord| a.windows.iter()
                    .find(|w| crate::models::is_aggregate_weekly_window(w))
                    .map(|w| (w.used_percent, w.remaining_percent, w.resets_at));
                let manual = acc.source == AccountSource::Manual && acc.credentials.is_none();
                let before = if manual { weekly(acc) } else { None };
                let (res, ch) = update(acc);
                // Manual cards never get a provider poll to record changes to their weekly reading.
                if ch && manual && before != weekly(acc) {
                    record_account_usage_delta(&mut s.usage_ledger, acc, Utc::now());
                }
                (Some(res), ch)
            }
            None => (None, false),
        }).await
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        self.mutate_if(|s| {
            let Some(idx) = s.accounts.iter().position(|a| a.id == id) else { return (false, false) };
            let gone = s.accounts.remove(idx);
            s.merged_account_ids.retain(|old, new| old != id && new != id);
            s.usage_ledger.remove(id);
            s.manual_switch_holds.retain(|_, held| held != id);
            s.held_models.retain(|p, _| s.manual_switch_holds.contains_key(p));
            s.switch_reports.remove(id);
            s.api_credit_vaults.remove(id);
            s.active_api_accounts.retain(|_, v| v != id);
            // A manual entry holds no login: it neither keeps one importable nor has one to keep away.
            let holds_login = |a: &AccountRecord| a.source != AccountSource::Manual || a.credentials.is_some();
            // An identity that another saved account still uses (a second workspace on the same email) stays importable.
            let ext_id = |a: &AccountRecord| a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()).map(|v| v.trim().to_owned());
            let email = |a: &AccountRecord| a.email.as_deref().map(|v| v.trim().to_ascii_lowercase());
            let unshared = |key: &dyn Fn(&AccountRecord) -> Option<String>| {
                key(&gone).filter(|v| !s.accounts.iter().any(|a| holds_login(a) && a.provider == gone.provider && key(a).as_ref() == Some(v)))
            };
            // A Codex login is its workspace id. Another workspace on the same email was not deleted.
            let by_id_only = gone.provider == ProviderKind::Codex && ext_id(&gone).is_some_and(|v| !v.is_empty());
            let (ext_id, email) = (unshared(&ext_id), if by_id_only { None } else { unshared(&email) });
            if holds_login(&gone) {
                s.record_removed_login(gone.provider, ext_id.as_deref(), email.as_deref(), Utc::now());
            }
            // The switch history keeps the event but not whose account it was: labels are often the email.
            for r in &mut s.switch_audit {
                if r.from_account_id.as_deref() == Some(id) { (r.from_account_id, r.from_label) = (None, None); }
                if r.to_account_id.as_deref() == Some(id) { (r.to_account_id, r.to_label) = (None, None); }
            }
            (true, true)
        }).await
    }

    pub async fn is_removed_login(&self, provider: ProviderKind, external_id: Option<&str>, email: Option<&str>) -> bool {
        self.read_arc().is_removed_login(provider, external_id, email)
    }

    #[allow(dead_code)]
    pub async fn record_switch_audit(&self, record: AccountSwitchAuditRecord) -> Result<bool, String> {
        self.record_switch(record, false, None).await
    }

    pub async fn record_switch(&self, record: AccountSwitchAuditRecord, hold: bool, key: Option<(String, i64)>) -> Result<bool, String> {
        self.record_login_switch(record, hold, key, None).await
    }

    pub async fn record_login_switch(&self, mut record: AccountSwitchAuditRecord, hold: bool, report_key: Option<(String, i64)>, model: Option<&str>) -> Result<bool, String> {
        self.mutate_if(|s| {
            // An account deleted while the switch was running must not be named again.
            let gone = |id: &Option<String>| id.as_ref().is_some_and(|id| !s.accounts.iter().any(|a| a.id == *id));
            if gone(&record.from_account_id) { (record.from_account_id, record.from_label) = (None, None); }
            if gone(&record.to_account_id) { (record.to_account_id, record.to_label) = (None, None); }
            if record.outcome == "switched" {
                s.manual_switch_holds.remove(&record.provider);
                s.held_models.remove(&record.provider);
                if hold && let Some(id) = &record.to_account_id {
                    s.manual_switch_holds.insert(record.provider, id.clone());
                    if let Some(m) = model { s.held_models.insert(record.provider, m.to_owned()); }
                }
            }
            let mut notify = report_key.is_none() || s.notifications.enabled;
            if let (Some((pool, reset)), Some(id)) = (report_key, &record.from_account_id) {
                let reports = s.switch_reports.entry(id.clone()).or_default();
                let key = format!("{}:{pool}", record.outcome);
                let sent = format!("sent:{key}");
                // Providers adjust reset estimates. Keep the original deadline until the window ends.
                let learned_reset = reset != 0 && reports.get(&key) == Some(&0);
                let new_case = reports.get(&key).is_none_or(|&old|
                    old != reset && old != 0 && old <= record.timestamp.timestamp());
                if new_case {
                    reports.insert(key, reset);
                    reports.remove(&sent);
                } else if learned_reset {
                    reports.insert(key, reset);
                }
                notify &= !reports.contains_key(&sent);
                if notify { reports.insert(sent, reset); }
                let changed = new_case || s.switch_audit.iter().rev().find(|r| r.provider == record.provider)
                    .is_none_or(|r| r.outcome != record.outcome || r.from_account_id != record.from_account_id
                        || r.to_account_id != record.to_account_id || r.reason != record.reason);
                let retry = !changed && record.outcome == "failed" && record.to_account_id.is_some();
                if changed { s.push_switch_audit(record); }
                else if retry { s.record_switch_audit(record); }
                return (notify, changed || retry || learned_reset || notify);
            }
            let changed = s.record_switch_audit(record);
            (changed && notify, changed)
        }).await
    }

    pub async fn clear_switch_reports(&self, recovered: &[String]) -> Result<(), String> {
        self.mutate_if(|s| {
            let before = s.switch_reports.len();
            for id in recovered { s.switch_reports.remove(id); }
            ((), before != s.switch_reports.len())
        }).await
    }

    pub async fn clear_switch_hold(&self, provider: ProviderKind, id: &str) -> Result<(), String> {
        self.mutate_if(|s| {
            if s.manual_switch_holds.get(&provider).is_none_or(|held| held != id) { return ((), false); }
            s.manual_switch_holds.remove(&provider);
            s.held_models.remove(&provider);
            ((), true)
        }).await
    }

    pub async fn update_api_credit_vault<F: FnOnce(&mut Option<ApiCreditVaultMeta>) -> T, T>(&self, account_id: &str, update: F) -> Result<T, String> {
        self.mutate_try(|s| {
            let before = s.api_credit_vaults.get(account_id).cloned();
            let mut entry = before.clone();
            let out = update(&mut entry);
            if entry.is_some() && !s.accounts.iter().any(|a| a.id == account_id) { return Err("account not found".into()); }
            if entry == before { return Ok((out, false)); }
            let has_key = entry.as_ref().is_some_and(|m| m.has_key);
            match entry {
                Some(meta) => { s.api_credit_vaults.insert(account_id.to_owned(), meta); }
                None => { s.api_credit_vaults.remove(account_id); }
            }
            if !has_key { s.active_api_accounts.retain(|_, v| v != account_id); }
            Ok((out, true))
        }, std::convert::identity).await
    }

    pub async fn activate_api_credit_account(&self, account_id: &str, now: DateTime<Utc>) -> Result<ProviderKind, ActivateApiCreditError> {
        use ActivateApiCreditError::{Ineligible, NotFound, Persist};
        self.mutate_try(|s| {
            let acc = s.accounts.iter().find(|a| a.id == account_id).ok_or(NotFound)?;
            if !acc.enabled { return Err(Ineligible(ApiCreditPinReason::Disabled)); }
            let meta = s.api_credit_vaults.get(account_id).filter(|m| m.has_key).ok_or(Ineligible(ApiCreditPinReason::MissingKey))?;
            let (allowance, exhausted) = crate::api_credits::account_credit_limits(acc, s, meta, now);
            if allowance <= 0.0 { return Err(Ineligible(ApiCreditPinReason::NoAllowance)); }
            if exhausted { return Err(Ineligible(ApiCreditPinReason::Exhausted)); }
            let provider = acc.provider;
            let changed = s.active_api_accounts.get(&provider).map(String::as_str) != Some(account_id);
            if changed { s.active_api_accounts.insert(provider, account_id.to_owned()); }
            Ok((provider, changed))
        }, Persist).await
    }

    pub async fn clear_api_credit_pin(&self, account_id: &str) -> Result<bool, ActivateApiCreditError> {
        use ActivateApiCreditError::{NotFound, Persist};
        self.mutate_try(|s| {
            if !s.accounts.iter().any(|a| a.id == account_id) { return Err(NotFound); }
            let before = s.active_api_accounts.len();
            s.active_api_accounts.retain(|_, v| v != account_id);
            let changed = s.active_api_accounts.len() != before;
            Ok((changed, changed))
        }, Persist).await
    }

    pub async fn add_promo_event(&self, v: PromoEvent) -> Result<PromoEvent, String> { self.mutate(|s| { s.promo_events.push(v.clone()); v }).await }
    pub async fn delete_promo_event(&self, id: &str) -> Result<bool, String> {
        self.mutate_if(|s| { let n = s.promo_events.len(); s.promo_events.retain(|e| e.id != id); let r = s.promo_events.len() < n; (r, r) }).await
    }
    pub async fn update_notifications(&self, v: NotificationSettings) -> Result<NotificationSettings, String> {
        let saved = self.mutate(|s| { s.notifications = v.clone(); v }).await?;
        if let Some(apply) = &self.on_session_done_change { apply(self.session_done_enabled()); }
        Ok(saved)
    }
    pub async fn update_auto_start_5h(&self, mut v: AutoStart5hSettings) -> Result<AutoStart5hSettings, String> {
        (v.active_start_hour, v.active_end_hour) = (v.active_start_hour.min(23), v.active_end_hour.min(23));
        self.mutate(|s| { s.auto_start_5h = v.clone(); v }).await
    }
    pub async fn update_auto_redeem_banked(&self, mut v: AutoRedeemBankedSettings) -> Result<AutoRedeemBankedSettings, String> {
        v.lead_minutes = v.normalized_lead_minutes();
        self.mutate(|s| { s.auto_redeem_banked = v.clone(); v }).await
    }
    // A settings save must not finish between the final policy check and the local login write.
    pub(crate) async fn lock_failover_policy(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.failover_policy.lock().await
    }
    pub async fn update_protected_capacity(&self, policies: Vec<crate::models::ProtectedCapacityPolicy>) -> Result<Vec<crate::models::ProtectedCapacityPolicy>, String> {
        let mut by_provider: Vec<crate::models::ProtectedCapacityPolicy> = Vec::new();
        for mut p in policies {
            p.protected_pct = if p.protected_pct.is_finite() { p.protected_pct.clamp(0.0, 80.0).round() } else { 0.0 };
            if p.protected_pct <= 0.0 {
                by_provider.retain(|existing| existing.provider != p.provider);
            } else if let Some(existing) = by_provider.iter_mut().find(|existing| existing.provider == p.provider) {
                *existing = p;
            } else {
                by_provider.push(p);
            }
        }
        let _guard = self.lock_failover_policy().await;
        self.mutate(|s| { s.protected_capacity = by_provider.clone(); by_provider }).await
    }
    pub async fn update_preferences(&self, menu: Option<String>, interval: Option<u32>, patch: Option<AutoFailoverPatch>, legacy: Option<bool>) -> Result<AutoFailoverSettings, String> {
        let _guard = self.lock_failover_policy().await;
        if self.load_failed() { return Err("account_store_unavailable".into()); }
        self.mutate(|s| {
            if let Some(mode) = menu {
                s.menu_bar_mode = match mode.as_str() { "overall" | "providers" | "cook_first" | "urgent_reset" => mode, _ => "overall".into() };
            }
            if let Some(mins) = interval { s.sync_interval_mins = match mins { 5 | 10 | 15 | 30 => mins, _ => 10 }; }
            let cfg = &mut s.auto_failover;
            if let Some(p) = patch {
                if let Some(v) = p.enabled { cfg.enabled = v; }
                if let Some(v) = p.codex { cfg.codex = v; }
                if let Some(v) = p.claude { cfg.claude = v; }
                if let Some(v) = p.antigravity { cfg.antigravity = v; }
                if let Some(v) = p.threshold_percent { cfg.threshold_percent = v; }
            } else if let Some(v) = legacy {
                if v && !cfg.enabled { cfg.claude = false; cfg.antigravity = false; }
                cfg.codex = v;
                if v || !cfg.claude && !cfg.antigravity { cfg.enabled = v; }
            }
            s.auto_failover_codex = cfg.provider_enabled(ProviderKind::Codex);
            cfg.clone()
        }).await
    }

    pub async fn update_auto_failover(&self, patch: AutoFailoverPatch) -> Result<AutoFailoverSettings, String> {
        self.update_preferences(None, None, Some(patch), None).await
    }

    #[cfg(test)]
    pub async fn set_auto_failover_codex(&self, v: bool) -> Result<bool, String> {
        Ok(self.update_preferences(None, None, None, Some(v)).await?.codex)
    }
    pub async fn update_telegram(&self, v: TelegramSettings) -> Result<TelegramSettings, String> { self.mutate(|s| { s.telegram = v.clone(); v }).await }
    #[cfg(test)]
    pub async fn set_sync_interval_mins(&self, mins: u32) -> Result<u32, String> {
        let v = match mins { 5 | 10 | 15 | 30 => mins, _ => 10 };
        self.mutate(|s| { s.sync_interval_mins = v; v }).await
    }
    pub async fn set_default_country(&self, v: Option<String>) -> Result<Option<String>, String> { self.mutate(|s| { s.default_country = v.clone(); v }).await }
}

async fn run_flusher(inner: Arc<StoreInner>) {
    loop {
        let (snap, batch_seq, waiters) = {
            let mut q = inner.commit.lock().unwrap_or_else(|e| e.into_inner());
            if q.waiters.is_empty() { q.staged = None; q.flushing = false; return; }
            (q.staged.clone().expect("staged snapshot missing"), q.next_seq, std::mem::take(&mut q.waiters))
        };
        let (inner_bg, snap_bg) = (Arc::clone(&inner), Arc::clone(&snap));
        let res = tokio::task::spawn_blocking(move || persist_snapshot_blocking(&inner_bg, &snap_bg))
            .await.unwrap_or_else(|e| Err(e.to_string()));
        let mut q = inner.commit.lock().unwrap_or_else(|e| e.into_inner());
        match res {
            Ok(()) => {
                *inner.data.write().unwrap_or_else(|e| e.into_inner()) = snap;
                inner.load_failed.store(false, Ordering::Release);
                inner.generation.store(batch_seq, Ordering::Release);
                let done = q.waiters.is_empty();
                if done { q.staged = None; q.flushing = false; }
                drop(q);
                for tx in waiters { let _ = tx.send(Ok(())); }
                if done { return; }
            }
            Err(err) => {
                let extra = std::mem::take(&mut q.waiters);
                (q.staged, q.flushing) = (None, false);
                drop(q);
                for tx in waiters.into_iter().chain(extra) { let _ = tx.send(Err(err.clone())); }
                return;
            }
        }
    }
}

// Lock a stable sibling. Publishing a new snapshot replaces the store inode.
fn store_writer(path: &Path) -> Result<std::fs::File, String> {
    let file = std::fs::File::options().read(true).write(true).create(true).truncate(false)
        .open(path.with_extension("json.lock")).map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

fn write_store_locked(path: &Path, data: &PersistedStore) -> Result<[u8; 32], String> {
    let raw = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    publish_0600(path, path, &raw)?;
    Ok(Sha256::digest(&raw).into())
}

fn persist_snapshot_blocking(inner: &StoreInner, snap: &PersistedStore) -> Result<(), String> {
    if inner.legacy_pending {
        return Err("이전 token-radar/store.json을 옮기지 못해 저장을 중단했습니다. 파일 권한과 디스크 공간을 확인한 뒤 다시 실행해 주세요.".into());
    }
    let _writer = store_writer(&inner.path)?;
    let mut expected = inner.disk_hash.lock().unwrap_or_else(|e| e.into_inner());
    let current = match read_store(&inner.path) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let actual = current.as_ref().map(|bytes| Sha256::digest(bytes).into());
    if actual != *expected {
        // Reject every draft based on the old snapshot. The next edit can use the other writer's data.
        if let Some(raw) = current && let Ok(latest) = serde_json::from_slice::<PersistedStore>(&raw) {
            *inner.data.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(latest);
            inner.generation.fetch_add(1, Ordering::Release);
            inner.load_failed.store(false, Ordering::Release);
            *expected = actual;
        }
        return Err("Account data changed in another process. Reload and retry. / 다른 프로세스에서 계정 정보가 변경되었습니다. 새로고침 후 다시 시도해 주세요.".into());
    }
    if inner.load_failed.load(Ordering::Acquire) && current.is_some() && let Err(e) = backup_store(&inner.path, "recovery") {
        tracing::error!("Failed to back up store.json (recovery): {e}");
        return Err("store.json 복구 백업 실패로 덮어쓰기를 중단했습니다".into());
    }
    *expected = Some(write_store_locked(&inner.path, snap)?);
    Ok(())
}

pub fn write_json_atomic_0600<T: serde::Serialize>(path: &Path, data: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    publish_0600(path, path, &bytes)
}

/// Writes `bytes` to a new 0600 temp file and renames it onto `dest`, which must be in the same directory as `store`.
/// The temp file is named after `store`, never after `dest`: the sweeps here and in `notifier` match that name.
fn publish_0600(store: &Path, dest: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = store.parent() { let _ = std::fs::create_dir_all(parent); }
    let tmp = store.with_extension(format!("json.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4().simple()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
    let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    drop(file);
    std::fs::rename(&tmp, dest).map_err(|e| { let _ = std::fs::remove_file(&tmp); e.to_string() })
}

/// Copies the store byte for byte to a 0600 `store.json.<tag>.<unix_s>.bak`. `fs::copy` would keep a looser source mode.
fn backup_store(path: &Path, tag: &str) -> Result<(), String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    publish_0600(path, &path.with_extension(format!("json.{tag}.{}.bak", Utc::now().timestamp())), &raw)
}

/// Reads the store, first taking away any access that group or others have to it.
fn read_store(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = file.metadata()
            && meta.is_file()
            && meta.permissions().mode() & 0o077 != 0
            && let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(0o600))
        {
            tracing::warn!("Could not restrict store.json to its owner: {e}");
        }
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    Ok(raw)
}

/// Where parsing failed. The error's own message can quote a value from the file, which may be a credential.
fn json_error_position(e: &serde_json::Error) -> String {
    format!("{:?} error at line {} column {}", e.classify(), e.line(), e.column())
}

/// Far longer than any write takes, so another live process never loses a temp file it is still using.
const TMP_ORPHAN_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Shorter than `TMP_ORPHAN_AGE` because the file is only renamed: a writer that is still alive gets an error, not a loss.
const TMP_QUARANTINE_AGE: std::time::Duration = std::time::Duration::from_secs(60);

/// Deletes `store.json` temp files that a crashed process left in `dir`, and returns how many were removed.
fn sweep_stale_store_tmp(dir: &Path, min_age: std::time::Duration) -> usize {
    stale_store_tmps(dir, min_age).iter().filter(|tmp| std::fs::remove_file(tmp).is_ok()).count()
}

/// `store.json` temp files of other processes that are at least `min_age` old.
/// Only regular files named the way `publish_0600` names them are considered.
fn stale_store_tmps(dir: &Path, min_age: std::time::Duration) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let now = std::time::SystemTime::now();
    let mut stale = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let is_foreign_tmp = name.to_str()
            .and_then(|n| n.strip_prefix("store.json.")?.strip_suffix(".tmp")?.split_once('.'))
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
        {
            stale.push(entry.path());
        }
    }
    stale
}

fn env_data_dir() -> Option<PathBuf> { std::env::var_os("NOCAP_DATA_DIR").filter(|v| !v.is_empty()).map(PathBuf::from) }

pub fn history_archive_path() -> PathBuf {
    env_data_dir().unwrap_or_else(|| dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("nocap")).join("history.json")
}

fn upsert_account_in(s: &mut PersistedStore, mut account: AccountRecord) -> AccountRecord {
    sanitize_account(&mut account);
    s.merged_account_ids.remove(&account.id);
    // Saving a login again is the user's way to undo its deletion. A manual entry holds no login.
    if account.source != AccountSource::Manual || account.credentials.is_some() {
        let ext_id = account.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
        s.clear_removed_login(account.provider, ext_id, account.email.as_deref());
    }
    record_account_usage_delta(&mut s.usage_ledger, &account, Utc::now());
    if let Some(ex) = s.accounts.iter_mut().find(|a| a.id == account.id) { *ex = account.clone(); }
    else { s.accounts.push(account.clone()); }
    account
}

fn merge_synced_fields(ex: &mut AccountRecord, synced: &AccountRecord) {
    ex.windows = synced.windows.clone();
    if synced.last_error.is_none() && synced.is_weekly_only() {
        ex.windows.retain(|w| !matches!(w.id.as_str(), "manual-session" | "five_hour"));
    }
    ex.api_banked_resets = synced.api_banked_resets.clone();
    ex.extra_credits_balance = synced.extra_credits_balance;
    ex.profile_stats = synced.profile_stats.clone();
    ex.last_synced_at = synced.last_synced_at;
    ex.last_error = synced.last_error.clone();
    if synced.plan.is_some() { ex.plan = synced.plan.clone(); }
    if synced.email.is_some() { ex.email = synced.email.clone(); }
    if synced.credentials.is_some() {
        ex.credentials = synced.credentials.clone();
    }
    merge_synced_billing(&mut ex.billing, &synced.billing);
    if matches!(ex.label.as_str(), "Claude 로컬 계정" | "Claude Code 로컬 계정" | "Codex 로컬 계정" | "Antigravity 로컬 계정") && synced.label != ex.label {
        ex.label = synced.label.clone();
    }
}

fn merge_synced_billing(ex: &mut BillingInfo, synced: &BillingInfo) {
    let src = ex.renewal_source.as_deref();
    let merge_billing = match synced.renewal_source.as_deref() {
        Some("api") => src != Some("manual"),
        Some("api_anchor") => matches!(src, None | Some("api_anchor")),
        _ => false,
    };
    if merge_billing {
        ex.renewal_day = synced.renewal_day;
        ex.subscription_ends_at = synced.subscription_ends_at;
        ex.sync_auto_renew(synced.auto_renew, false);
        ex.renewal_source = synced.renewal_source.clone();
        if ex.auto_renew || synced.next_renewal_date.is_some() {
            ex.next_renewal_date = synced.next_renewal_date.clone();
        } else if ex.next_renewal_date.is_none() {
            ex.pin_manual_end_date(chrono::Local::now().date_naive());
        }
        if ex.currency.is_none() && synced.currency.is_some() { ex.currency = synced.currency.clone(); }
    }
}

fn login_id(a: &AccountRecord) -> Option<&str> {
    a.credentials.as_ref()?.external_account_id.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

fn same_login(a: &AccountRecord, b: &AccountRecord) -> bool {
    if a.provider != b.provider { return false; }
    let same_id = login_id(a).is_some_and(|id| Some(id) == login_id(b));
    let same_email = a.email.as_deref().zip(b.email.as_deref()).is_some_and(|(a, b)| !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()));
    match a.provider {
        ProviderKind::Codex => same_id,
        ProviderKind::Antigravity => same_email,
        ProviderKind::Claude => same_email && same_id,
    }
}

fn has_saved_key(vaults: &HashMap<String, ApiCreditVaultMeta>, id: &str) -> bool {
    vaults.get(id).is_some_and(|v| v.has_key || v.has_admin_key)
}

fn has_custom_label(a: &AccountRecord) -> bool {
    let label = a.label.trim();
    !matches!(label, "" | "Claude 로컬 계정" | "Claude Code 로컬 계정" | "Codex 로컬 계정" | "OpenAI Codex 로컬 계정" | "Antigravity 로컬 계정")
        && !a.email.as_deref().is_some_and(|e| label.eq_ignore_ascii_case(e.trim()))
}

/// Whether the note is one that nocap itself writes: `new_account`, or the edit dialog when it saves an untouched one.
fn has_default_note(a: &AccountRecord) -> bool {
    a.native_app_note.as_deref().map(str::trim).is_none_or(|note| {
        matches!(note, "" | "Codex 앱 / CLI" | "Claude Code / 웹" | "Antigravity 앱 (Neon / Claude)") || note == a.provider.default_native_app()
    })
}

fn fill_account_gaps(keep: &mut AccountRecord, dup: &AccountRecord) {
    if keep.source == AccountSource::LocalAuto && dup.source == AccountSource::LocalAuto { keep.enabled &= dup.enabled; }
    if !has_custom_label(keep) && has_custom_label(dup) { keep.label = dup.label.clone(); }
    if keep.email.is_none() { keep.email = dup.email.clone(); }
    if has_default_note(keep) && !has_default_note(dup) { keep.native_app_note = dup.native_app_note.clone(); }
    if keep.preferred_browser.is_none() { keep.preferred_browser = dup.preferred_browser.clone(); }
    if (keep.task_tags.is_empty() || keep.task_tags == keep.provider.default_task_tags()) && !dup.task_tags.is_empty() { keep.task_tags = dup.task_tags.clone(); }
    for reset in &dup.manual_banked_resets {
        if !keep.manual_banked_resets.iter().any(|r| r.id == reset.id) { keep.manual_banked_resets.push(reset.clone()); }
    }
    for perk in &dup.claimed_perks {
        if !keep.claimed_perks.contains(perk) { keep.claimed_perks.push(perk.clone()); }
    }
    let (a, b) = (&mut keep.billing, &dup.billing);
    // A price keeps its own currency. None stands for US dollars.
    if a.monthly_cost.is_none() && (b.monthly_cost.is_some() || a.currency.is_none()) {
        a.monthly_cost = b.monthly_cost;
        a.currency = b.currency.clone();
    }
    a.custom_weekly_tokens = a.custom_weekly_tokens.or(b.custom_weekly_tokens);
    if a.country.is_none() { a.country = b.country.clone(); }
    if a.plan_name.is_none() { a.plan_name = b.plan_name.clone(); }
    if a.manual_promo_credits_usd.is_none() {
        a.manual_promo_credits_usd = b.manual_promo_credits_usd;
        a.manual_promo_credits_expires_at = b.manual_promo_credits_expires_at.clone();
    }
    if a.renewal_source.is_none() && a.renewal_day.is_none() && a.next_renewal_date.is_none()
        || matches!(a.renewal_source.as_deref(), Some("api" | "api_anchor")) && b.renewal_source.as_deref() == Some("manual")
    {
        a.renewal_day = b.renewal_day;
        a.next_renewal_date = b.next_renewal_date.clone();
        a.renewal_source = b.renewal_source.clone();
        a.subscription_ends_at = b.subscription_ends_at;
        // Whether the plan renews or ends on that date belongs to the date.
        if b.renewal_day.is_some() || b.next_renewal_date.is_some() { a.sync_auto_renew(b.auto_renew, false); }
    }
    if !a.manual_auto_renew && b.manual_auto_renew { a.auto_renew = b.auto_renew; a.manual_auto_renew = true; }
    a.extra_credits_is_prepaid |= b.extra_credits_is_prepaid;
}

fn move_account_history(s: &mut PersistedStore, old: &str, new: &str) {
    if old == new { return; }
    s.merged_account_ids.remove(new);
    for target in s.merged_account_ids.values_mut() {
        if target == old { *target = new.to_owned(); }
    }
    s.merged_account_ids.insert(old.to_owned(), new.to_owned());
    if let Some(ledger) = s.usage_ledger.remove(old) {
        if let Some(keep) = s.usage_ledger.get_mut(new) {
            // Two cards sampled the same usage. Keep the larger observation on overlapping days.
            let mut days: std::collections::BTreeMap<_, _> = keep.daily_deltas.drain(..).map(|d| (d.date, d.used_pct_delta)).collect();
            for d in ledger.daily_deltas {
                let value = days.entry(d.date).or_default();
                *value = (*value).max(d.used_pct_delta);
            }
            keep.daily_deltas = days.into_iter().map(|(date, used_pct_delta)| DailyQuotaDelta { date, used_pct_delta }).collect();
            // The later card's starting reading can already include the earlier card's deltas.
            if keep.seed_window_resets_at.is_some() && keep.seed_window_resets_at == ledger.seed_window_resets_at {
                keep.seed_used_pct = keep.seed_used_pct.min(ledger.seed_used_pct);
            }
            // One copy may already have recorded the first poll of the new week.
            if let Some(used) = ledger.last_weekly_used_pct {
                let now = Utc::now();
                let newer_week = keep.last_weekly_resets_at.zip(ledger.last_weekly_resets_at)
                    .is_some_and(|(prev, next)| (prev <= now && next > now) || (next - prev).num_hours() >= 144);
                if newer_week || (ledger.last_weekly_resets_at == keep.last_weekly_resets_at && Some(used) > keep.last_weekly_used_pct) {
                    keep.last_weekly_resets_at = ledger.last_weekly_resets_at;
                    keep.last_weekly_used_pct = Some(used);
                }
            }
        } else {
            s.usage_ledger.insert(new.to_owned(), ledger);
        }
    }
    // `delete_account` takes the name of a deleted account out of the switch history by its id.
    for held in s.manual_switch_holds.values_mut() { if held == old { *held = new.to_owned(); } }
    if let Some(reports) = s.switch_reports.remove(old) { s.switch_reports.entry(new.to_owned()).or_insert(reports); }
    for r in &mut s.switch_audit {
        for id in [&mut r.from_account_id, &mut r.to_account_id] { if id.as_deref() == Some(old) { *id = Some(new.to_owned()); } }
    }
    // Also without a key the record holds what this credit month has cost so far.
    if let Some(meta) = s.api_credit_vaults.remove(old) { s.api_credit_vaults.entry(new.to_owned()).or_insert(meta); }
    s.active_api_accounts.retain(|_, v| v.as_str() != old);
}

#[cfg(test)]
pub fn dedup_codex_accounts(store: &mut PersistedStore) -> bool {
    !merge_codex_duplicates(store).is_empty()
}

fn merge_codex_duplicates(store: &mut PersistedStore) -> Vec<(String, String)> {
    let mut by_ext: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, acc) in store.accounts.iter().enumerate().filter(|(_, a)| a.provider == ProviderKind::Codex) {
        if let Some(ext) = login_id(acc) {
            by_ext.entry(ext.to_owned()).or_default().push(idx);
        }
    }
    let mut remove_indices = Vec::new();
    let mut moves = Vec::new();
    for indices in by_ext.into_values().filter(|v| v.len() > 1) {
        let keeper = *indices.iter().max_by_key(|&&i| {
            let a = &store.accounts[i];
            let score = (a.source == AccountSource::OAuth) as u8 * 10 + a.billing.monthly_cost.is_some() as u8 * 4 + (!a.manual_banked_resets.is_empty()) as u8 * 2;
            (score, has_saved_key(&store.api_credit_vaults, &a.id))
        }).unwrap();
        for &idx in &indices {
            if idx == keeper || has_saved_key(&store.api_credit_vaults, &store.accounts[idx].id) { continue; }
            let dup = store.accounts[idx].clone();
            let keep = &mut store.accounts[keeper];
            fill_account_gaps(keep, &dup);
            if let (Some(kc), Some(dc)) = (keep.credentials.as_mut(), dup.credentials) {
                if kc.refresh_token.as_deref().unwrap_or("").is_empty() { kc.refresh_token = dc.refresh_token; }
                if kc.id_token.as_deref().unwrap_or("").is_empty() { kc.id_token = dc.id_token; }
            }
            let keep_id = keep.id.clone();
            move_account_history(store, &dup.id, &keep_id);
            moves.push((dup.id, keep_id));
            remove_indices.push(idx);
        }
    }
    remove_indices.sort_unstable_by(|a, b| b.cmp(a));
    remove_indices.dedup();
    for idx in remove_indices { let _ = store.accounts.try_remove(idx); }
    moves
}

fn clear_non_finite(v: &mut Option<f64>) {
    if v.is_some_and(|x| !x.is_finite()) { *v = None; }
}

fn zero_non_finite(v: &mut f64) {
    if !v.is_finite() { *v = 0.0; }
}

fn sanitize_account(acc: &mut AccountRecord) {
    clear_non_finite(&mut acc.extra_credits_balance);
    clear_non_finite(&mut acc.billing.monthly_cost);
    clear_non_finite(&mut acc.billing.manual_promo_credits_usd);
    for w in &mut acc.windows {
        clear_non_finite(&mut w.remaining_percent);
        clear_non_finite(&mut w.used_percent);
    }
}

fn sanitize_persisted_store(store: &mut PersistedStore) {
    for acc in &mut store.accounts { sanitize_account(acc); }
    for ledger in store.usage_ledger.values_mut() {
        clear_non_finite(&mut ledger.last_weekly_used_pct);
        zero_non_finite(&mut ledger.seed_used_pct);
        ledger.daily_deltas.retain(|d| d.used_pct_delta.is_finite());
    }
    for meta in store.api_credit_vaults.values_mut() {
        zero_non_finite(&mut meta.spent_usd);
        clear_non_finite(&mut meta.live_spent_usd);
        clear_non_finite(&mut meta.live_remaining_usd);
        clear_non_finite(&mut meta.live_total_usd);
        zero_non_finite(&mut meta.live_baseline_local_spent_usd);
        clear_non_finite(&mut meta.live_first_admin_spent_usd);
        clear_non_finite(&mut meta.live_latest_admin_spent_usd);
    }
    for p in &mut store.protected_capacity {
        zero_non_finite(&mut p.protected_pct);
    }
}

pub fn record_account_usage_delta(ledgers: &mut HashMap<String, AccountUsageLedger>, account: &AccountRecord, now: DateTime<Utc>) {
    if !account.enabled { return; }
    let Some(win) = account.windows.iter().find(|w| crate::models::is_aggregate_weekly_window(w)) else { return; };
    let Some(curr_used) = win.used_percent.filter(|v| v.is_finite())
        .or_else(|| win.remaining_percent.filter(|v| v.is_finite()).map(|r| 100.0 - r))
        .map(|u| u.clamp(0.0, 100.0)) else { return; };

    let entry = ledgers.entry(account.id.clone()).or_insert_with(|| AccountUsageLedger {
        provider: account.provider, last_weekly_used_pct: None, last_weekly_resets_at: None,
        seed_used_pct: 0.0, seed_window_resets_at: None, daily_deltas: Vec::new(),
    });
    entry.provider = account.provider;
    zero_non_finite(&mut entry.seed_used_pct);

    let mut delta = 0.0;
    let mut clear_resets_at = false;
    match entry.last_weekly_used_pct.filter(|v| v.is_finite()) {
        None => { entry.seed_used_pct = (curr_used * 100.0).round() / 100.0; entry.seed_window_resets_at = win.resets_at; }
        Some(prev) => {
            let definite_new_week = match (entry.last_weekly_resets_at, win.resets_at) {
                (Some(p), Some(c)) => (p <= now && c > now) || (c - p).num_hours() >= 144,
                (Some(p), None) if p <= now => { clear_resets_at = true; true }
                _ => false,
            };
            let shifted_forward = match (entry.last_weekly_resets_at, win.resets_at) {
                (Some(p), Some(c)) => (c - p).num_hours() >= 12,
                _ => false,
            };
            // A definite new week charges its full usage even if already above the prior week's last reading.
            // A moderate reset-time shift (12h..144h) counts as a reset only if usage dropped; a drop inside
            // the same window means a larger plan, so only the baseline moves.
            if definite_new_week || (shifted_forward && curr_used < prev) { delta = curr_used; }
            else if curr_used > prev + 0.05 { delta = curr_used - prev; }
            else if curr_used > prev { return; }
        }
    }
    entry.last_weekly_used_pct = Some(curr_used);
    if win.resets_at.is_some() { entry.last_weekly_resets_at = win.resets_at; }
    else if clear_resets_at { entry.last_weekly_resets_at = None; }
    if delta > 0.05 {
        let today = now.format("%Y-%m-%d").to_string();
        if let Some(b) = entry.daily_deltas.iter_mut().find(|d| d.date == today) {
            b.used_pct_delta = ((b.used_pct_delta + delta).min(100.0) * 100.0).round() / 100.0;
        } else {
            entry.daily_deltas.push(DailyQuotaDelta { date: today, used_pct_delta: (delta.min(100.0) * 100.0).round() / 100.0 });
        }
    }
    let cutoff = (now - Duration::days(3660)).format("%Y-%m-%d").to_string();
    entry.daily_deltas.retain(|d| d.date >= cutoff);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::QuotaWindow;

    fn make_acc(used: f64, resets_at: DateTime<Utc>) -> AccountRecord {
        AccountRecord {
            id: "test-claude".into(), provider: ProviderKind::Claude, source: AccountSource::LocalAuto,
            label: "Claude".into(), email: None, plan: None, native_app_note: None, preferred_browser: None,
            task_tags: vec![], billing: BillingInfo::default(), manual_banked_resets: vec![], api_banked_resets: vec![],
            windows: vec![QuotaWindow {
                id: "seven_day".into(), label: "Weekly (7d)".into(), remaining_percent: Some(100.0 - used),
                used_percent: Some(used), window_seconds: Some(604_800), resets_at: Some(resets_at), extra_note: None,
            }],
            extra_credits_balance: None, profile_stats: None, last_synced_at: None, last_error: None,
            enabled: true, credentials: None, claimed_perks: vec![],
        }
    }

    fn fixture_store(account: AccountRecord) -> Store {
        Store::test_fixture(PersistedStore { accounts: vec![account], ..Default::default() })
    }

    #[tokio::test]
    async fn vault_update_rejects_missing_account_and_rolls_back_failed_write() {
        let acc = make_acc(0.0, Utc::now());
        let id = acc.id.clone();
        let store = fixture_store(acc);
        let keyed = ApiCreditVaultMeta { has_key: true, ..Default::default() };
        assert_eq!(store.update_api_credit_vault("deleted", |s| *s = Some(keyed.clone())).await.unwrap_err(), "account not found");
        assert!(store.snapshot().await.api_credit_vaults.is_empty() && !store.store_path().exists());

        std::fs::create_dir(store.store_path()).unwrap();
        assert!(store.update_api_credit_vault(&id, |s| *s = Some(keyed.clone())).await.is_err());
        assert!(store.snapshot().await.api_credit_vaults.is_empty() && store.generation() == 0);
        {
            let mut guard = store.inner.data.write().unwrap();
            let d = Arc::make_mut(&mut *guard);
            d.api_credit_vaults.insert(id.clone(), keyed.clone());
            d.active_api_accounts.insert(ProviderKind::Claude, id.clone());
        }
        assert!(store.update_api_credit_vault(&id, |s| *s = None).await.is_err());
        let snap = store.snapshot_arc().await;
        assert_eq!((&snap.api_credit_vaults[&id], &snap.active_api_accounts[&ProviderKind::Claude]), (&keyed, &id));
        std::fs::remove_dir(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn load_pins_only_user_selected_end_dates_and_saves_them_once() {
        let base = temp_base();
        let path = base.join("store.json");
        let account = |id: &str, source: &str, manual_auto_renew, auto_renew| {
            let mut acc = make_acc(0.0, Utc::now());
            acc.id = id.into();
            acc.billing = BillingInfo { renewal_day: Some(15), renewal_source: Some(source.into()), manual_auto_renew, auto_renew, ..Default::default() };
            acc
        };
        let accounts = vec![
            account("legacy", "manual", false, false),
            account("toggled", "api_anchor", true, false),
            account("provider", "api_anchor", false, false),
            account("renewing", "manual", true, true),
        ];
        let end = accounts[0].billing.next_renewal_from_day(chrono::Local::now().date_naive()).unwrap().to_string();
        write_json_atomic_0600(&path, &PersistedStore { accounts, ledger_version: 2, ..Default::default() }).unwrap();
        let dates = |s: &PersistedStore| s.accounts.iter().map(|a| a.billing.next_renewal_date.clone()).collect::<Vec<_>>();
        let first = Store::load_from_dir(base.clone(), None).snapshot().await;
        assert_eq!(dates(&first), [Some(end.clone()), Some(end), None, None]);
        let disk: PersistedStore = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(dates(&disk), dates(&first));
        let second = Store::load_from_dir(base.clone(), None).snapshot().await;
        assert_eq!(dates(&second), dates(&first));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn load_persists_only_enabled_existing_keyed_pins() {
        for (exists, enabled, has_key, valid) in [(false, true, true, false), (true, false, true, false), (true, true, false, false), (true, true, true, true)] {
            let base = std::env::temp_dir().join(format!("nocap-pin-test-{}", uuid::Uuid::new_v4()));
            let path = base.join("nocap/store.json");
            let mut data = PersistedStore { ledger_version: 2, ..Default::default() };
            let mut acc = make_acc(0.0, Utc::now());
            let id = acc.id.clone();
            acc.enabled = enabled;
            if exists { data.accounts.push(acc); }
            data.api_credit_vaults.insert(id.clone(), ApiCreditVaultMeta { has_key, ..Default::default() });
            data.active_api_accounts.insert(ProviderKind::Claude, id);
            write_json_atomic_0600(&path, &data).unwrap();
            let store = Store::load_from_base(base.clone());
            let pins = store.snapshot().await.active_api_accounts;
            assert_eq!(pins.contains_key(&ProviderKind::Claude), valid);
            let disk: PersistedStore = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(disk.active_api_accounts, pins);
            std::fs::remove_dir_all(base).unwrap();
        }
    }

    fn login(id: &str, provider: ProviderKind, source: AccountSource, org: Option<&str>) -> AccountRecord {
        AccountRecord {
            id: id.into(), provider, source, email: Some("me@example.test".into()), label: "me@example.test".into(),
            credentials: Some(AccountCredentials { external_account_id: org.map(str::to_owned), ..Default::default() }),
            ..make_acc(10.0, Utc::now())
        }
    }

    #[tokio::test]
    async fn a_stale_process_cannot_restore_a_deleted_login_and_can_retry_an_edit() {
        let dir = temp_base();
        let owner = Store::load_from_dir(dir.clone(), None);
        let acc = login("old", ProviderKind::Codex, AccountSource::OAuth, Some("ws"));
        owner.upsert_account(acc.clone()).await.unwrap();
        let mut stale = Store::load_from_dir(dir.clone(), None);
        let alerts = Arc::new(AtomicBool::default());
        let bound = Arc::clone(&alerts);
        stale.bind_session_done(move |v| bound.store(v, Ordering::Release));
        assert!(alerts.load(Ordering::Acquire));
        assert!(owner.delete_account(&acc.id).await.unwrap());
        owner.update_notifications(NotificationSettings { session_done: false, ..Default::default() }).await.unwrap();
        assert!(stale.set_sync_interval_mins(30).await.is_err());
        assert!(!alerts.load(Ordering::Acquire));
        assert!(stale.account_by_id(&acc.id).await.is_none());
        assert!(stale.merge_sync_result(&acc).await.unwrap().is_none());
        stale.set_sync_interval_mins(30).await.unwrap();
        let disk = Store::load_from_dir(dir.clone(), None).snapshot().await;
        assert!(disk.accounts.is_empty() && disk.is_removed_login(ProviderKind::Codex, Some("ws"), None));
        assert_eq!(disk.sync_interval_mins, 30);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn discovery_cannot_overwrite_a_pending_delete_or_sign_in() {
        let local = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        let store = fixture_store(local.clone());
        let (deleted, saved) = tokio::join!(biased;
            store.delete_account(&local.id),
            store.save_discovered_account(local.clone(), Some(&local), false),
        );
        assert!(deleted.unwrap() && !saved.unwrap());
        assert!(store.snapshot().await.accounts.is_empty());
        assert!(!store.save_discovered_account(local.clone(), None, true).await.unwrap());
        assert!(store.save_discovered_account(local.clone(), None, false).await.unwrap());
        let oauth = login("oauth", ProviderKind::Codex, AccountSource::OAuth, Some("ws"));
        let (signed_in, saved) = tokio::join!(biased;
            store.save_oauth_account(oauth, false),
            store.save_discovered_account(local.clone(), Some(&local), false),
        );
        assert_eq!(signed_in.unwrap().1, ["local"]);
        assert!(!saved.unwrap() && store.account_by_id("local").await.is_none());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn rediscovery_keeps_a_fresh_cancellation_unless_billing_changed_during_the_poll() {
        let mut local = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        local.billing.monthly_cost = Some(200.0);
        let store = fixture_store(local.clone());
        let mut scan = local.clone();
        scan.billing.renewal_source = Some("api".into());
        scan.billing.renewal_day = Some(31);
        scan.billing.auto_renew = false;
        scan.billing.next_renewal_date = Some("2026-12-31".into());
        assert!(store.save_discovered_account(scan.clone(), Some(&local), false).await.unwrap());
        assert_eq!(store.account_by_id("local").await.unwrap().billing, scan.billing);

        store.update_account("local", |a| {
            a.billing.next_renewal_date = Some("2027-01-07".into());
            a.billing.renewal_source = Some("manual".into());
        }).await.unwrap();
        assert!(store.save_discovered_account(scan.clone(), Some(&scan), false).await.unwrap());
        let saved = store.account_by_id("local").await.unwrap();
        assert_eq!(saved.billing.next_renewal_date.as_deref(), Some("2027-01-07"));
        assert_eq!(saved.billing.monthly_cost, Some(200.0));
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn rediscovery_pins_a_manual_cancellation_when_the_first_anchor_arrives() {
        let mut local = login("local", ProviderKind::Claude, AccountSource::LocalAuto, Some("org"));
        local.billing.apply_edit(Some(false), None);
        let store = fixture_store(local.clone());
        let mut scan = local.clone();
        scan.billing.renewal_source = Some("api_anchor".into());
        scan.billing.renewal_day = Some(31);
        let end = scan.billing.next_renewal_from_day(chrono::Local::now().date_naive());
        assert!(store.save_discovered_account(scan, Some(&local), false).await.unwrap());
        let saved = store.account_by_id("local").await.unwrap();
        assert_eq!(saved.billing.stored_renewal_date(), end);
        assert!(!saved.billing.auto_renew && saved.billing.manual_auto_renew);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn rediscovery_keeps_billing_and_perks_saved_during_the_scan() {
        let local = login("local", ProviderKind::Antigravity, AccountSource::LocalAuto, None);
        let store = fixture_store(local.clone());
        let (edit, scan) = tokio::join!(biased;
            store.update_account("local", |a| {
                a.billing.renewal_day = Some(19);
                a.billing.renewal_source = Some("play_store".into());
                a.plan = Some("Ultra".into());
                a.claimed_perks.push("google_api_credits".into());
            }),
            store.save_discovered_account(local.clone(), Some(&local), false),
        );
        edit.unwrap().unwrap();
        assert!(scan.unwrap());
        let saved = store.account_by_id("local").await.unwrap();
        assert_eq!((saved.billing.renewal_day, saved.plan.as_deref()), (Some(19), Some("Ultra")));
        assert_eq!(saved.claimed_perks, ["google_api_credits"]);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn sign_in_keeps_unarchived_days_and_forgets_moves_on_id_reuse() {
        let local = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        let mut oauth = login("oauth", ProviderKind::Codex, AccountSource::OAuth, Some("ws"));
        oauth.windows[0].resets_at = local.windows[0].resets_at;
        let now = Utc::now();
        let mut data = PersistedStore { accounts: vec![local.clone(), oauth.clone()], ..Default::default() };
        let day = |ago, used_pct_delta| DailyQuotaDelta { date: (now - Duration::days(ago)).date_naive().to_string(), used_pct_delta };
        for (a, days) in [(&local, vec![day(4, 5.0), day(3, 10.0)]), (&oauth, vec![day(3, 6.0), day(2, 8.0)])] {
            record_account_usage_delta(&mut data.usage_ledger, a, now);
            data.usage_ledger.get_mut(&a.id).unwrap().daily_deltas = days;
        }
        data.usage_ledger.get_mut("local").unwrap().last_weekly_used_pct = Some(25.0);
        oauth.windows[0].used_percent = Some(25.0);
        let store = Store::test_fixture(data);
        store.save_oauth_account(oauth, false).await.unwrap();
        let saved: PersistedStore = serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap();
        assert_eq!(saved.merged_account_ids["local"], "oauth");
        assert_eq!(saved.usage_ledger["oauth"].daily_deltas.iter().map(|d| d.used_pct_delta).collect::<Vec<_>>(), [5.0, 10.0, 8.0]);
        store.upsert_account(local).await.unwrap();
        assert!(store.snapshot().await.merged_account_ids.is_empty());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn merged_weekly_usage_counts_the_initial_reading_and_the_first_poll_after_reset_once() {
        let now = Utc::now();
        let reset = now + Duration::days(5);
        for prior_reset in [reset, reset - Duration::weeks(1)] {
            let mut data = PersistedStore::default();
            let start = now - Duration::days(3);
            let mut local = make_acc(10.0, prior_reset);
            record_account_usage_delta(&mut data.usage_ledger, &local, start);
            local.windows[0].resets_at = Some(reset);
            local.windows[0].used_percent = Some(30.0);
            record_account_usage_delta(&mut data.usage_ledger, &local, now);
            let mut oauth = make_acc(30.0, prior_reset);
            oauth.id = "oauth".into();
            record_account_usage_delta(&mut data.usage_ledger, &oauth, if prior_reset == reset { now } else { start });
            move_account_history(&mut data, &local.id, &oauth.id);
            oauth.windows[0].resets_at = Some(reset);
            record_account_usage_delta(&mut data.usage_ledger, &oauth, now);
            let merged = &data.usage_ledger["oauth"];
            assert_eq!(merged.daily_deltas.len(), 1);
            let seed = if merged.seed_window_resets_at == Some(reset) { merged.seed_used_pct } else { 0.0 };
            assert_eq!(merged.daily_deltas[0].used_pct_delta + seed, 30.0);
        }
    }

    #[tokio::test]
    async fn sign_in_keeps_last_known_quota_when_the_first_refresh_fails() {
        let mut prior = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        let last = Utc::now() - Duration::minutes(30);
        prior.last_synced_at = Some(last);
        prior.extra_credits_balance = Some(8.0);
        prior.api_banked_resets.push(serde_json::from_value(serde_json::json!({
            "id": "reset", "label": "Reset", "source": "codex_api", "expires_at": null
        })).unwrap());
        let store = fixture_store(prior);
        let mut synced = login("oauth", ProviderKind::Codex, AccountSource::OAuth, Some("ws"));
        synced.credentials.as_mut().unwrap().access_token = Some("new".into());
        synced.windows.clear();
        synced.last_error = Some("HTTP 429".into());
        let (saved, removed) = store.save_oauth_account(synced.clone(), false).await.unwrap();
        assert_eq!(removed, ["local"]);
        assert_eq!(saved.credentials, synced.credentials);
        assert_eq!(saved.last_error, synced.last_error);
        assert_eq!((saved.last_synced_at, saved.extra_credits_balance), (Some(last), Some(8.0)));
        assert_eq!(saved.windows[0].used_percent, Some(10.0));
        assert_eq!(saved.api_banked_resets[0].id, "reset");
        let retry = fixture_store(saved);
        let fresh = AccountRecord { last_error: None, last_synced_at: Some(Utc::now()), ..synced.clone() };
        let (fresh, _) = retry.save_oauth_account(fresh, false).await.unwrap();
        assert!(fresh.api_banked_resets.is_empty() && fresh.windows.is_empty());
        std::fs::remove_file(retry.store_path()).unwrap();
        synced.email = Some("other@example.test".into());
        let (other, _) = store.save_oauth_account(synced, false).await.unwrap();
        assert!(other.api_banked_resets.is_empty() && other.windows.is_empty());
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn a_manual_end_is_pinned_when_sync_first_finds_the_billing_day() {
        let mut saved = make_acc(10.0, Utc::now());
        saved.billing.apply_edit(Some(false), None);
        let mut synced = saved.clone();
        synced.billing.renewal_source = Some("api_anchor".into());
        synced.billing.renewal_day = Some(31);
        let end = synced.billing.next_renewal_from_day(chrono::Local::now().date_naive()).unwrap();
        merge_synced_fields(&mut saved, &synced);
        assert_eq!(saved.billing.stored_renewal_date(), Some(end));
        assert!(!saved.billing.auto_renew);
    }

    #[tokio::test]
    async fn sign_in_leaves_other_or_unknown_claude_organizations_alone() {
        for (old, new) in [(Some("a"), Some("b")), (Some("a"), None), (None, Some("b")), (None, None)] {
            let store = fixture_store(login("local", ProviderKind::Claude, AccountSource::LocalAuto, old));
            let synced = login("claude-oauth-uuid", ProviderKind::Claude, AccountSource::OAuth, new);
            assert!(store.save_oauth_account(synced, false).await.unwrap().1.is_empty());
            assert_eq!(store.snapshot_arc().await.accounts.len(), 2);
            std::fs::remove_file(store.store_path()).unwrap();
        }
    }

    #[tokio::test]
    async fn sign_in_does_not_remove_manual_or_keyed_rows_or_another_workspace() {
        let local = |id, org| login(id, ProviderKind::Codex, AccountSource::LocalAuto, Some(org));
        let mut data = PersistedStore {
            accounts: vec![login("manual", ProviderKind::Codex, AccountSource::Manual, Some("ws")),
                local("key", "ws"), local("admin", "ws"), local("other", "ws-2"), local("old", "ws")], ..Default::default()
        };
        data.api_credit_vaults.insert("key".into(), ApiCreditVaultMeta { has_key: true, ..Default::default() });
        data.api_credit_vaults.insert("admin".into(), ApiCreditVaultMeta { has_admin_key: true, ..Default::default() });
        let store = Store::test_fixture(data);
        let mut synced = login("codex-oauth-ws", ProviderKind::Codex, AccountSource::OAuth, Some("ws"));
        synced.label = "new@example.test".into();
        synced.email = Some(synced.label.clone());
        let (saved, removed) = store.save_oauth_account(synced, false).await.unwrap();
        assert_eq!(removed, ["old"]);
        assert_eq!(saved.label, "new@example.test");
        let snap = store.snapshot_arc().await;
        assert_eq!(snap.accounts.len(), 5);
        assert!(snap.api_credit_vaults["key"].has_key && snap.api_credit_vaults["admin"].has_admin_key);
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn existing_oauth_edits_and_ledger_win_and_a_dialog_label_overrides_both_rows() {
        let mut local = login("local", ProviderKind::Antigravity, AccountSource::LocalAuto, None);
        local.label = "Old".into();
        local.billing.monthly_cost = Some(20.0);
        local.preferred_browser = Some("firefox".into());
        let synced = login("oauth", ProviderKind::Antigravity, AccountSource::OAuth, None);
        let mut prior = synced.clone();
        prior.label = "Personal".into();
        prior.billing.monthly_cost = Some(30.0);
        prior.windows[0].used_percent = Some(8.0);
        let mut data = PersistedStore::default();
        for row in [&local, &prior] { record_account_usage_delta(&mut data.usage_ledger, row, Utc::now()); }
        for (id, spent_usd) in [("local", 5.0), ("oauth", 7.0)] { data.api_credit_vaults.insert(id.into(), ApiCreditVaultMeta { spent_usd, ..Default::default() }); }
        data.accounts = vec![local.clone(), prior];
        let store = Store::test_fixture(data);
        let (saved, removed) = store.save_oauth_account(synced.clone(), false).await.unwrap();
        assert_eq!(removed, ["local"]);
        assert_eq!((saved.label.as_str(), saved.billing.monthly_cost, saved.preferred_browser.as_deref()), ("Personal", Some(30.0), Some("firefox")));
        let snap = store.snapshot_arc().await;
        assert_eq!((snap.accounts.len(), snap.usage_ledger.len(), snap.usage_ledger["oauth"].seed_used_pct), (1, 1, 8.0));
        assert_eq!((snap.api_credit_vaults.len(), snap.api_credit_vaults["oauth"].spent_usd), (1, 7.0));
        store.upsert_account(local).await.unwrap();
        let mut typed = synced;
        typed.label = "New label".into();
        assert_eq!(store.save_oauth_account(typed, true).await.unwrap().0.label, "New label");
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn startup_moves_only_the_archived_rows_of_merged_codex_logins() {
        let base = temp_base();
        let accounts = vec![
            login("old", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws")),
            login("codex-oauth-ws", ProviderKind::Codex, AccountSource::OAuth, Some("ws")),
        ];
        write_json_atomic_0600(&base.join("store.json"), &PersistedStore { accounts, ledger_version: 2, ..Default::default() }).unwrap();
        let path = base.join("history.json");
        let row = serde_json::json!({"provider":"codex","monthly_sub_usd_snapshot":100.0});
        write_json_atomic_0600(&path, &serde_json::json!({
            "schema_version":3, "updated_at":"2026-12-05T10:00:00Z",
            "days":{"2026-12-05":{"accounts":{"old":row,"codex-oauth-ws":row,"codex-local-ws":row}}}
        })).unwrap();
        let store = Store::load_from_dir(base.clone(), None);
        assert_eq!(store.read_arc().accounts.len(), 1);
        let archive: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(archive["days"]["2026-12-05"]["accounts"], serde_json::json!({"codex-oauth-ws":row,"codex-local-ws":row}));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn codex_dedup_keeps_local_edits_and_moves_history_when_the_oauth_row_has_gaps() {
        let mut local = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        local.label = "Work".into();
        local.preferred_browser = Some("firefox".into());
        local.task_tags = vec!["custom".into()];
        local.native_app_note = Some("Office".into());
        let mut data = PersistedStore::default();
        record_account_usage_delta(&mut data.usage_ledger, &local, Utc::now());
        let spent = ApiCreditVaultMeta { cycle_key: Some("2026-12-05".into()), spent_usd: 95.0, ..Default::default() };
        data.api_credit_vaults.insert("local".into(), spent.clone());
        data.accounts = vec![local, login("oauth", ProviderKind::Codex, AccountSource::OAuth, Some("ws"))];
        assert!(dedup_codex_accounts(&mut data));
        let kept = &data.accounts[0];
        assert_eq!((kept.id.as_str(), kept.label.as_str()), ("oauth", "Work"));
        assert_eq!((kept.native_app_note.as_deref(), kept.preferred_browser.as_deref()), (Some("Office"), Some("firefox")));
        assert_eq!(kept.task_tags, ["custom"]);
        assert_eq!((data.usage_ledger.len(), data.usage_ledger["oauth"].seed_used_pct), (1, 10.0));
        assert_eq!(data.api_credit_vaults, HashMap::from([("oauth".to_owned(), spent)]), "a deleted key's spending stays with the login");
    }

    #[test]
    fn dedup_keeps_keychain_ids_metadata_and_their_pin_addressable() {
        let keyed = |id: &str| ApiCreditVaultMeta { has_key: true, key_hint: Some(format!("fixture-{id}")), input_tokens: 123, ..Default::default() };
        let account = |id: &str, source: AccountSource| {
            let mut acc = make_acc(0.0, Utc::now());
            (acc.id, acc.provider, acc.source) = (id.to_owned(), ProviderKind::Codex, source);
            acc.credentials = Some(AccountCredentials { external_account_id: Some("shared".into()), ..Default::default() });
            acc
        };
        let mut data = PersistedStore {
            accounts: vec![account("vault", AccountSource::LocalAuto), account("empty", AccountSource::LocalAuto)],
            ..Default::default()
        };
        data.api_credit_vaults.insert("vault".into(), keyed("vault"));
        data.active_api_accounts.insert(ProviderKind::Codex, "vault".into());
        assert!(dedup_codex_accounts(&mut data) && data.accounts.len() == 1 && data.accounts[0].id == "vault");
        data.accounts.extend([account("canonical", AccountSource::OAuth), account("unkeyed", AccountSource::LocalAuto)]);
        assert!(dedup_codex_accounts(&mut data));
        for both_keyed in [false, true] {
            if both_keyed { data.api_credit_vaults.insert("canonical".into(), keyed("canonical")); }
            assert!(!dedup_codex_accounts(&mut data) && data.accounts.len() == 2);
            assert!(data.accounts.iter().any(|a| a.id == "canonical" && a.source == AccountSource::OAuth));
            assert!(data.accounts.iter().any(|a| a.id == "vault"));
            assert_eq!((&data.api_credit_vaults["vault"], data.active_api_accounts[&ProviderKind::Codex].as_str()), (&keyed("vault"), "vault"));
        }
    }

    #[tokio::test]
    async fn billing_sync_respects_manual_and_exact_source_precedence() {
        let mut existing = make_acc(20.0, Utc::now());
        (existing.billing.renewal_day, existing.billing.next_renewal_date, existing.billing.auto_renew) = (Some(5), Some("2027-01-05".into()), false);
        let store = fixture_store(existing.clone());
        for source in [None, Some("api_anchor"), Some("api"), Some("claude_web"), Some("play_store"), Some("manual")] {
            for incoming in ["api_anchor", "api"] {
                existing.billing.renewal_source = source.map(str::to_owned);
                store.upsert_account(existing.clone()).await.unwrap();
                let mut synced = existing.clone();
                (synced.billing.renewal_source, synced.billing.renewal_day, synced.billing.next_renewal_date, synced.billing.auto_renew) =
                    (Some(incoming.into()), Some(28), (incoming == "api").then(|| "2026-12-28".into()), true);
                let merged = store.merge_sync_result_guarded(&synced, None, true).await.unwrap().unwrap();
                let exp = match source {
                    Some("manual") => &existing.billing,
                    Some("claude_web" | "play_store" | "api") if incoming == "api_anchor" => &existing.billing,
                    _ => &synced.billing,
                };
                assert_eq!((&merged.billing.renewal_source, merged.billing.renewal_day, &merged.billing.next_renewal_date, merged.billing.auto_renew),
                    (&exp.renewal_source, exp.renewal_day, &exp.next_renewal_date, exp.auto_renew), "{source:?} <- {incoming}");
            }
        }
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn small_usage_samples_accumulate_with_fast_polling() {
        let now = Utc::now();
        let mut ledgers = HashMap::new();
        for used in [94.44, 94.48, 94.52] {
            record_account_usage_delta(&mut ledgers, &make_acc(used, now + Duration::days(3)), now);
        }
        let total = ledgers["test-claude"].daily_deltas.iter().map(|d| d.used_pct_delta).sum::<f64>();
        assert!((total - 0.08).abs() < 0.001);
    }

    #[test]
    fn quota_delta_tracks_resets_fable_and_reset_shifts() {
        let now = Utc::now();
        let mut ledgers = HashMap::new();
        for (used, reset) in [(20.0, now + Duration::days(3)), (35.0, now + Duration::days(3)), (8.0, now + Duration::days(10))] {
            record_account_usage_delta(&mut ledgers, &make_acc(used, reset), now);
        }
        let l = &ledgers["test-claude"];
        assert!((l.seed_used_pct - 20.0).abs() < 0.01 && (l.daily_deltas.iter().map(|d| d.used_pct_delta).sum::<f64>() - 23.0).abs() < 0.01);

        let reset = now + Duration::days(4);
        let mut acc = make_acc(20.0, reset);
        acc.windows.insert(0, QuotaWindow {
            id: "claude-fable-weekly".into(), label: "Fable Weekly".into(), used_percent: Some(90.0),
            remaining_percent: Some(10.0), resets_at: Some(now + Duration::days(2)), ..acc.windows[0].clone()
        });
        let mut ledgers = HashMap::new();
        record_account_usage_delta(&mut ledgers, &acc, now);
        (acc.windows[0].used_percent, acc.windows[0].remaining_percent) = (Some(5.0), Some(95.0));
        (acc.windows[1].used_percent, acc.windows[1].remaining_percent) = (Some(35.0), Some(65.0));
        record_account_usage_delta(&mut ledgers, &acc, now);
        acc.windows.pop();
        record_account_usage_delta(&mut ledgers, &acc, now);
        let l = &ledgers[&acc.id];
        assert_eq!((l.seed_used_pct, l.last_weekly_used_pct, l.seed_window_resets_at, l.last_weekly_resets_at, l.daily_deltas.len(), l.daily_deltas[0].used_pct_delta),
            (20.0, Some(35.0), Some(reset), Some(reset), 1, 15.0));

        let mut ledgers = HashMap::new();
        for (used, reset) in [(35.0, now + Duration::days(4)), (35.0, now + Duration::days(6)), (37.0, now + Duration::days(4))] {
            record_account_usage_delta(&mut ledgers, &make_acc(used, reset), now);
        }
        assert!((ledgers["test-claude"].daily_deltas.iter().map(|d| d.used_pct_delta).sum::<f64>() - 2.0).abs() < 0.01);
    }

    #[tokio::test]
    async fn successful_weekly_only_sync_removes_stale_sessions_from_disk() {
        let mut synced = make_acc(20.0, Utc::now() + Duration::days(4));
        synced.plan = Some("Ultra".into());
        let mut existing = synced.clone();
        let five_hour = QuotaWindow {
            id: "five_hour".into(), label: "Session (5h)".into(), window_seconds: Some(18_000),
            used_percent: Some(0.0), remaining_percent: Some(100.0), resets_at: None, extra_note: None,
        };
        existing.windows.push(five_hour.clone());
        synced.windows.push(QuotaWindow { id: "manual-session".into(), ..five_hour.clone() });
        let store = fixture_store(existing);
        assert!(synced.is_weekly_only());
        let merged = store.merge_sync_result(&synced).await.unwrap().unwrap();
        let persisted: PersistedStore = serde_json::from_slice(&std::fs::read(store.store_path()).unwrap()).unwrap();
        for a in [&merged, &persisted.accounts[0]] { assert_eq!((a.windows.len(), a.windows[0].id.as_str()), (1, "seven_day")); }
        synced.last_error = Some("fixture sync error".into());
        assert!(store.merge_sync_result(&synced).await.unwrap().unwrap().windows.iter().any(|w| w.id == "manual-session"));
        synced.last_error = None;
        synced.windows.push(five_hour);
        assert!(store.merge_sync_result(&synced).await.unwrap().unwrap().windows.iter().any(|w| w.id == "five_hour"));
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[tokio::test]
    async fn snapshot_arc_is_o1_and_group_commit_coalesces_concurrent_writes() {
        let store = Arc::new(Store::test_fixture(PersistedStore::default()));
        assert!(Arc::ptr_eq(&store.snapshot_arc().await, &store.snapshot_arc().await) && store.generation() == 0);
        let mut tasks = tokio::task::JoinSet::new();
        for i in 0..16u32 {
            let st = Arc::clone(&store);
            tasks.spawn(async move {
                let mut acc = make_acc(f64::from(i), Utc::now());
                acc.id = format!("acc-{i}");
                st.upsert_account(acc).await.unwrap();
            });
        }
        while let Some(r) = tasks.join_next().await { r.unwrap(); }
        assert!(store.generation() >= 16 && store.snapshot_arc().await.accounts.len() == 16);
        let raw = std::fs::read(store.store_path()).unwrap();
        let disk: PersistedStore = serde_json::from_slice(&raw).unwrap();
        assert_eq!(disk.accounts.len(), 16);
        assert!(!raw.contains(&b'\n'), "expected compact JSON on disk");
        std::fs::remove_file(store.store_path()).unwrap();
    }

    #[test]
    fn codex_dedup_merges_and_removes_multiple_duplicates_safely() {
        let mk_codex = |id: &str, src: AccountSource, ext: &str, cost: Option<f64>| AccountRecord {
            id: id.into(),
            provider: ProviderKind::Codex,
            source: src,
            label: id.into(),
            email: Some("Dev@Example.com".into()),
            billing: BillingInfo { monthly_cost: cost, ..Default::default() },
            credentials: Some(AccountCredentials { external_account_id: Some(ext.into()), ..Default::default() }),
            ..make_acc(10.0, Utc::now())
        };
        let mut store = PersistedStore {
            accounts: vec![
                mk_codex("cdx-local", AccountSource::LocalAuto, "org-1", Some(200.0)),
                mk_codex("cdx-oauth-1", AccountSource::OAuth, "org-1", None),
                mk_codex("cdx-oauth-2", AccountSource::OAuth, "org-1", None),
            ],
            ..Default::default()
        };
        assert!(dedup_codex_accounts(&mut store));
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].source, AccountSource::OAuth);
        assert_eq!(store.accounts[0].billing.monthly_cost, Some(200.0));
        assert!(!dedup_codex_accounts(&mut store));
    }

    fn temp_base() -> PathBuf { std::env::temp_dir().join(format!("nocap-store-test-{}", uuid::Uuid::new_v4())) }

    #[tokio::test]
    async fn load_failure_distinguishes_a_missing_store_from_damaged_data() {
        let dir = temp_base();
        assert!(!Store::load_from_dir(dir.clone(), None).load_failed());
        std::fs::write(dir.join("store.json"), b"{").unwrap();
        #[cfg(unix)]
        assert!(Store::load_from_dir(dir.join("store.json"), None).load_failed(), "the account store path is inaccessible");
        let store = Store::load_from_dir(dir.clone(), None);
        let acc = login("local", ProviderKind::Codex, AccountSource::LocalAuto, Some("ws"));
        assert!(!store.save_discovered_account(acc, None, true).await.unwrap());
        assert!(store.load_failed());
        assert!(store.update_auto_failover(Default::default()).await.is_err());
        assert_eq!(std::fs::read(store.store_path()).unwrap(), b"{");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Indented, unlike what the app writes, so a copy can be told apart from a rewrite.
    #[cfg(unix)]
    fn indented_store() -> Vec<u8> { serde_json::to_vec_pretty(&PersistedStore { ledger_version: 2, ..Default::default() }).unwrap() }

    #[cfg(unix)]
    fn write_with_mode(path: &Path, bytes: &[u8], mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Files in `dir` whose name starts with `prefix` and ends with `suffix`.
    #[cfg(unix)]
    fn files_named(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix)))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn legacy_migration_copies_the_bytes_into_a_private_store() {
        let base = temp_base();
        let raw = indented_store();
        let legacy = base.join("token-radar/store.json");
        write_with_mode(&legacy, &raw, 0o644);
        let store = Store::load_from_base(base.clone());
        assert_eq!((std::fs::read(&legacy).unwrap(), mode_of(&legacy)), (raw.clone(), 0o600));
        assert_eq!(store.store_path(), &base.join("nocap/store.json"));
        assert_eq!((std::fs::read(store.store_path()).unwrap(), mode_of(store.store_path())), (raw, 0o600));
        assert!(files_named(&base.join("nocap"), "store.json.", ".tmp").is_empty());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[tokio::test]
    async fn failed_legacy_migration_blocks_saves_and_is_retried() {
        let base = temp_base();
        let (path, legacy) = (base.join("nocap/store.json"), base.join("token-radar/store.json"));
        // A directory exists but cannot be read as a file.
        std::fs::create_dir_all(&legacy).unwrap();
        let store = Store::load_from_base(base.clone());
        assert!(store.set_sync_interval_mins(15).await.is_err());
        assert!(!path.exists(), "an empty store.json would hide the legacy store");

        std::fs::remove_dir(&legacy).unwrap();
        write_json_atomic_0600(&legacy, &PersistedStore { ledger_version: 2, sync_interval_mins: 30, ..Default::default() }).unwrap();
        let store = Store::load_from_base(base.clone());
        assert_eq!(store.snapshot().await.sync_interval_mins, 30);
        assert_eq!(store.set_sync_interval_mins(15).await.unwrap(), 15);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn loading_makes_a_readable_store_private() {
        let base = temp_base();
        let (path, raw) = (base.join("store.json"), indented_store());
        write_with_mode(&path, &raw, 0o644);
        let _store = Store::load_from_dir(base.clone(), None);
        assert_eq!((std::fs::read(&path).unwrap(), mode_of(&path)), (raw, 0o600));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn corrupt_and_recovery_backups_are_private_exact_copies() {
        let base = temp_base();
        let path = base.join("store.json");
        let raw = br#"{"accounts":"sk-secret"}"#;
        write_with_mode(&path, raw, 0o644);
        let orphan = base.join(format!("store.json.{}.{}.tmp", std::process::id().wrapping_add(1), uuid::Uuid::new_v4().simple()));
        let old = std::time::SystemTime::now() - TMP_ORPHAN_AGE - std::time::Duration::from_secs(60);
        std::fs::File::create(&orphan).unwrap().set_modified(old).unwrap();

        let store = Store::load_from_dir(base.clone(), None);
        assert!(!orphan.exists() && files_named(&base, "store.json.", ".tmp.bak").len() == 1, "a failed load must set the orphan aside");

        // The recovery backup must not take over a loose mode either.
        write_with_mode(&path, raw, 0o644);
        assert_eq!(store.set_sync_interval_mins(15).await.unwrap(), 15);
        for tag in ["corrupt", "recovery"] {
            let baks = files_named(&base, &format!("store.json.{tag}."), ".bak");
            assert_eq!(baks.len(), 1, "{tag}");
            assert_eq!((std::fs::read(&baks[0]).unwrap().as_slice(), mode_of(&baks[0])), (raw.as_slice(), 0o600), "{tag}");
        }
        let disk: PersistedStore = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!((disk.sync_interval_mins, mode_of(&path)), (15, 0o600));

        // The next good load sweeps, and must not take the copy that was set aside.
        let _store = Store::load_from_dir(base.clone(), None);
        assert_eq!(files_named(&base, "store.json.", ".tmp.bak").len(), 1);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn parse_errors_are_logged_without_the_quoted_value() {
        let e = serde_json::from_str::<PersistedStore>(r#"{"accounts":"sk-secret"}"#).unwrap_err();
        assert!(e.to_string().contains("sk-secret"), "serde_json quotes the value, which is why it is not logged");
        let logged = json_error_position(&e);
        assert!(logged.starts_with("Data error at line 1 column ") && !logged.contains("sk-secret"), "{logged}");
    }

    #[test]
    fn store_tmp_sweep_removes_only_old_foreign_orphans() {
        let dir = temp_base();
        std::fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now();
        let old = now - TMP_ORPHAN_AGE - std::time::Duration::from_secs(60);
        let create = |name: &str, modified: std::time::SystemTime| {
            std::fs::File::create(dir.join(name)).unwrap().set_modified(modified).unwrap();
        };
        let own_pid = std::process::id();
        let foreign_pid = own_pid.wrapping_add(1);
        let (id, fresh_id) = (uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());

        let orphan = format!("store.json.{foreign_pid}.{id}.tmp");
        let fresh = format!("store.json.{foreign_pid}.{fresh_id}.tmp");
        let kept_old = [
            format!("store.json.{own_pid}.{id}.tmp"),
            format!("store.json.{foreign_pid}.not-a-uuid.tmp"),
            format!("bots.json.{foreign_pid}.{id}.tmp"),
            "store.json.corrupt.1700000000.bak".to_owned(),
        ];
        create(&fresh, now);
        for name in &kept_old { create(name, old); }

        create(&orphan, old);
        assert_eq!(sweep_stale_store_tmp(&dir, TMP_ORPHAN_AGE), 1);
        assert!(!dir.join(&orphan).exists());

        // Loading the store runs the same sweep.
        create(&orphan, old);
        let _store = Store::load_from_dir(dir.clone(), None);
        assert!(!dir.join(&orphan).exists());

        for name in kept_old.iter().chain([&fresh]) { assert!(dir.join(name).exists(), "{name} must be kept"); }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_tmp_sweep_skips_directories_and_symlinks() {
        let dir = temp_base();
        let foreign_pid = std::process::id().wrapping_add(1);
        let tmp_path = || dir.join(format!("store.json.{foreign_pid}.{}.tmp", uuid::Uuid::new_v4().simple()));
        let subdir = tmp_path();
        std::fs::create_dir_all(&subdir).unwrap();
        #[cfg(unix)]
        let (target, link) = (dir.join("target.json"), tmp_path());
        #[cfg(unix)]
        {
            std::fs::write(&target, "keep me").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
        }

        assert_eq!(sweep_stale_store_tmp(&dir, std::time::Duration::ZERO), 0);
        assert!(subdir.is_dir());
        #[cfg(unix)]
        {
            assert!(link.is_symlink());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
