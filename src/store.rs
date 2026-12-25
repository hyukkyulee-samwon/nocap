use crate::models::{
    AccountCredentials, AccountRecord, AccountSource, AccountSwitchAuditRecord, AccountUsageLedger, ApiCreditVaultMeta,
    AutoFailoverSettings, AutoRedeemBankedSettings, AutoStart5hSettings, DailyQuotaDelta,
    NotificationSettings, PersistedStore, PromoEvent, ProviderKind, TelegramSettings,
};
use chrono::{DateTime, Duration, Utc};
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
    data: StdRwLock<Arc<PersistedStore>>,
    generation: AtomicU64,
    load_failed: AtomicBool,
    commit: StdMutex<CommitQueue>,
}

pub struct Store { inner: Arc<StoreInner> }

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
        if !path.exists()
            && let Some(leg) = legacy.filter(|p| p.exists())
            && std::fs::copy(&leg, &path).is_ok()
        {
            #[cfg(unix)]
            { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)); }
        }
        let mut load_failed = false;
        let mut data = if path.exists() {
            let fallback = |tag: &str, err: &dyn std::fmt::Display, lf: &mut bool| {
                tracing::error!("Failed to load store.json ({tag}): {err}; backing up");
                let _ = std::fs::copy(&path, path.with_extension(format!("json.{tag}.{}.bak", Utc::now().timestamp())));
                *lf = true;
                PersistedStore { ledger_version: 2, ..Default::default() }
            };
            match std::fs::read(&path) {
                Ok(raw) => serde_json::from_slice(&raw).unwrap_or_else(|e| fallback("corrupt", &e, &mut load_failed)),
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
        if !load_failed && dedup_codex_accounts(&mut data) { dirty = true; }
        let prev_pins = data.active_api_accounts.len();
        data.active_api_accounts.retain(|provider, id| {
            data.accounts.iter().any(|a| a.id == *id && a.enabled && a.provider == *provider)
                && data.api_credit_vaults.get(id).is_some_and(|m| m.has_key)
        });
        dirty |= data.active_api_accounts.len() != prev_pins;
        if dirty && !load_failed { let _ = write_json_atomic_0600(&path, &data); }
        Self::from_data(path, data, load_failed)
    }

    #[cfg(test)]
    pub(crate) fn test_fixture(data: PersistedStore) -> Self {
        Self::from_data(std::env::temp_dir().join(format!("nocap-store-test-{}.json", uuid::Uuid::new_v4())), data, false)
    }

    fn from_data(path: PathBuf, data: PersistedStore, load_failed: bool) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                path, data: StdRwLock::new(Arc::new(data)), generation: AtomicU64::new(0),
                load_failed: AtomicBool::new(load_failed),
                commit: StdMutex::new(CommitQueue { staged: None, next_seq: 0, flushing: false, waiters: Vec::new() }),
            }),
        }
    }

    fn read_arc(&self) -> Arc<PersistedStore> { Arc::clone(&*self.inner.data.read().unwrap_or_else(|e| e.into_inner())) }
    pub fn store_path(&self) -> &PathBuf { &self.inner.path }
    pub async fn snapshot(&self) -> PersistedStore { (*self.read_arc()).clone() }
    pub async fn snapshot_arc(&self) -> Arc<PersistedStore> { self.read_arc() }
    pub fn generation(&self) -> u64 { self.inner.generation.load(Ordering::Acquire) }
    pub async fn telegram_settings(&self) -> TelegramSettings { self.read_arc().telegram.clone() }
    pub async fn notifications_enabled(&self) -> bool { self.read_arc().notifications.enabled }
    pub async fn session_done_enabled(&self) -> bool { let g = self.read_arc(); g.notifications.enabled && g.notifications.session_done }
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
        rx.await.unwrap_or_else(|_| Err("store persist flusher dropped".into())).map(|()| out).map_err(map_err)
    }

    async fn mutate<T>(&self, f: impl FnOnce(&mut PersistedStore) -> T) -> Result<T, String> {
        self.mutate_try(|s| Ok((f(s), true)), std::convert::identity).await
    }
    async fn mutate_if<T>(&self, f: impl FnOnce(&mut PersistedStore) -> (T, bool)) -> Result<T, String> {
        self.mutate_try(|s| Ok(f(s)), std::convert::identity).await
    }

    pub async fn upsert_account(&self, mut account: AccountRecord) -> Result<AccountRecord, String> {
        sanitize_account(&mut account);
        self.mutate(|s| {
            // Saving a login again is the user's way to undo its deletion. A manual entry holds no login.
            if account.source != AccountSource::Manual || account.credentials.is_some() {
                let ext_id = account.credentials.as_ref().and_then(|c| c.external_account_id.as_deref());
                s.clear_removed_login(account.provider, ext_id, account.email.as_deref());
            }
            record_account_usage_delta(&mut s.usage_ledger, &account, Utc::now());
            if let Some(ex) = s.accounts.iter_mut().find(|a| a.id == account.id) { *ex = account.clone(); }
            else { s.accounts.push(account.clone()); }
            account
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
            let src = ex.billing.renewal_source.as_deref();
            let merge_billing = match synced.billing.renewal_source.as_deref() {
                Some("api") => src != Some("manual"),
                Some("api_anchor") => matches!(src, None | Some("api_anchor")),
                _ => false,
            };
            if merge_billing {
                ex.billing.renewal_day = synced.billing.renewal_day;
                ex.billing.next_renewal_date = synced.billing.next_renewal_date.clone();
                ex.billing.auto_renew = synced.billing.auto_renew;
                ex.billing.renewal_source = synced.billing.renewal_source.clone();
                if ex.billing.currency.is_none() && synced.billing.currency.is_some() { ex.billing.currency = synced.billing.currency.clone(); }
            }
            if matches!(ex.label.as_str(), "Claude 로컬 계정" | "Claude Code 로컬 계정" | "Codex 로컬 계정" | "Antigravity 로컬 계정") && synced.label != ex.label {
                ex.label = synced.label.clone();
            }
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

    pub async fn dedup_codex_now(&self) -> Result<bool, String> {
        self.mutate_if(|s| { let d = dedup_codex_accounts(s); (d, d) }).await
    }

    pub async fn update_account<F: FnOnce(&mut AccountRecord)>(&self, id: &str, f: F) -> Result<Option<AccountRecord>, String> {
        self.update_account_if_changed(id, |acc| { f(acc); (acc.clone(), true) }).await
    }

    pub async fn update_account_if_changed<T>(&self, id: &str, update: impl FnOnce(&mut AccountRecord) -> (T, bool)) -> Result<Option<T>, String> {
        self.mutate_if(|s| match s.accounts.iter_mut().find(|a| a.id == id) {
            Some(acc) => { let (res, ch) = update(acc); (Some(res), ch) }
            None => (None, false),
        }).await
    }

    pub async fn delete_account(&self, id: &str) -> Result<bool, String> {
        self.mutate_if(|s| {
            let Some(idx) = s.accounts.iter().position(|a| a.id == id) else { return (false, false) };
            let gone = s.accounts.remove(idx);
            s.usage_ledger.remove(id);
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

    pub async fn record_switch_audit(&self, mut record: AccountSwitchAuditRecord) -> Result<bool, String> {
        self.mutate_if(|s| {
            // An account deleted while the switch was running must not be named again.
            let gone = |id: &Option<String>| id.as_ref().is_some_and(|id| !s.accounts.iter().any(|a| a.id == *id));
            if gone(&record.from_account_id) { (record.from_account_id, record.from_label) = (None, None); }
            if gone(&record.to_account_id) { (record.to_account_id, record.to_label) = (None, None); }
            let changed = s.record_switch_audit(record);
            (changed, changed)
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
    pub async fn update_notifications(&self, v: NotificationSettings) -> Result<NotificationSettings, String> { self.mutate(|s| { s.notifications = v.clone(); v }).await }
    pub async fn update_auto_start_5h(&self, mut v: AutoStart5hSettings) -> Result<AutoStart5hSettings, String> {
        (v.active_start_hour, v.active_end_hour) = (v.active_start_hour.min(23), v.active_end_hour.min(23));
        self.mutate(|s| { s.auto_start_5h = v.clone(); v }).await
    }
    pub async fn update_auto_redeem_banked(&self, mut v: AutoRedeemBankedSettings) -> Result<AutoRedeemBankedSettings, String> {
        v.lead_minutes = v.normalized_lead_minutes();
        self.mutate(|s| { s.auto_redeem_banked = v.clone(); v }).await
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
        self.mutate(|s| { s.protected_capacity = by_provider.clone(); by_provider }).await
    }
    pub async fn update_auto_failover(&self, v: AutoFailoverSettings) -> Result<AutoFailoverSettings, String> {
        self.mutate(|s| {
            s.auto_failover = v.clone();
            s.auto_failover_codex = v.provider_enabled(ProviderKind::Codex);
            v
        }).await
    }
    pub async fn set_auto_failover_codex(&self, v: bool) -> Result<bool, String> {
        self.mutate(|s| {
            s.auto_failover.codex = v;
            if v { s.auto_failover.enabled = true; }
            else if !s.auto_failover.claude && !s.auto_failover.antigravity { s.auto_failover.enabled = false; }
            s.auto_failover_codex = s.auto_failover.provider_enabled(ProviderKind::Codex);
            s.auto_failover_codex
        }).await
    }
    pub async fn update_telegram(&self, v: TelegramSettings) -> Result<TelegramSettings, String> { self.mutate(|s| { s.telegram = v.clone(); v }).await }
    pub async fn set_menu_bar_mode(&self, mode: String) -> Result<String, String> {
        let v = match mode.as_str() { "overall" | "providers" | "cook_first" | "urgent_reset" => mode, _ => "overall".into() };
        self.mutate(|s| { s.menu_bar_mode = v.clone(); v }).await
    }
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

fn persist_snapshot_blocking(inner: &StoreInner, snap: &PersistedStore) -> Result<(), String> {
    if inner.load_failed.load(Ordering::Acquire) {
        if inner.path.exists() {
            let bak = inner.path.with_extension(format!("json.recovery.{}.bak", Utc::now().timestamp()));
            if std::fs::copy(&inner.path, &bak).is_err() {
                return Err("store.json 복구 백업 실패로 덮어쓰기를 중단했습니다".into());
            }
        }
        inner.load_failed.store(false, Ordering::Release);
    }
    write_json_atomic_0600(&inner.path, snap)
}

pub fn write_json_atomic_0600<T: serde::Serialize>(path: &Path, data: &T) -> Result<(), String> {
    use std::io::Write;
    let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), uuid::Uuid::new_v4().simple()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
    let mut file = opts.open(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| { let _ = std::fs::remove_file(&tmp); e.to_string() })
}

fn env_data_dir() -> Option<PathBuf> { std::env::var_os("NOCAP_DATA_DIR").filter(|v| !v.is_empty()).map(PathBuf::from) }

pub fn history_archive_path() -> PathBuf {
    env_data_dir().unwrap_or_else(|| dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("nocap")).join("history.json")
}

pub fn dedup_codex_accounts(store: &mut PersistedStore) -> bool {
    let mut by_ext: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, acc) in store.accounts.iter().enumerate().filter(|(_, a)| a.provider == ProviderKind::Codex) {
        if let Some(ext) = acc.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
            by_ext.entry(ext.to_owned()).or_default().push(idx);
        }
    }
    let mut remove_indices = Vec::new();
    for indices in by_ext.into_values().filter(|v| v.len() > 1) {
        let keeper = *indices.iter().max_by_key(|&&i| {
            let a = &store.accounts[i];
            let score = (a.source == AccountSource::OAuth) as u8 * 10 + a.billing.monthly_cost.is_some() as u8 * 4 + (!a.manual_banked_resets.is_empty()) as u8 * 2;
            (score, store.api_credit_vaults.get(&a.id).is_some_and(|v| v.has_key))
        }).unwrap();
        for &idx in &indices {
            if idx == keeper || store.api_credit_vaults.get(&store.accounts[idx].id).is_some_and(|v| v.has_key) { continue; }
            let dup = store.accounts[idx].clone();
            let keep = &mut store.accounts[keeper];
            if keep.email.is_none() { keep.email = dup.email; }
            if keep.billing.monthly_cost.is_none() && dup.billing.monthly_cost.is_some() {
                let keep_country = keep.billing.country.clone();
                keep.billing = dup.billing;
                if keep.billing.country.is_none() { keep.billing.country = keep_country; }
            } else if keep.billing.country.is_none() && dup.billing.country.is_some() {
                keep.billing.country = dup.billing.country;
            }
            for p in dup.claimed_perks { if !keep.claimed_perks.contains(&p) { keep.claimed_perks.push(p); } }
            if let (Some(kc), Some(dc)) = (keep.credentials.as_mut(), dup.credentials) {
                if kc.refresh_token.as_deref().unwrap_or("").is_empty() { kc.refresh_token = dc.refresh_token; }
                if kc.id_token.as_deref().unwrap_or("").is_empty() { kc.id_token = dc.id_token; }
            }
            store.usage_ledger.remove(&dup.id);
            store.api_credit_vaults.remove(&dup.id);
            store.active_api_accounts.retain(|_, v| v != &dup.id);
            remove_indices.push(idx);
        }
    }
    if remove_indices.is_empty() { return false; }
    remove_indices.sort_unstable_by(|a, b| b.cmp(a));
    remove_indices.dedup();
    for idx in remove_indices { let _ = store.accounts.try_remove(idx); }
    true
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
    use crate::models::{BillingInfo, QuotaWindow};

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
}
