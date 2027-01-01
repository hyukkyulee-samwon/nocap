//! Bots engine, quota-reset queue, principal binding, relay and recovery integration tests.
//!
//! Offline, deterministic, synthetic fixtures only — never reads real user stores, keychains,
//! proxy tokens, or live provider credentials.

#![allow(dead_code)]

#[path = "../src/advisor.rs"]
mod advisor;
#[path = "../src/analytics.rs"]
mod analytics;
#[path = "../src/api_credits.rs"]
mod api_credits;
#[path = "../src/bots/mod.rs"]
mod bots;
#[path = "../src/harness/mod.rs"]
mod harness;
#[path = "../src/local_isolation.rs"]
mod local_isolation;
#[path = "../src/models.rs"]
mod models;
#[path = "../src/news.rs"]
mod news;
#[path = "../src/notifier.rs"]
mod notifier;
#[path = "../src/perks.rs"]
mod perks;
#[path = "../src/providers/mod.rs"]
mod providers;
#[path = "../src/recap.rs"]
mod recap;
#[path = "../src/recovery.rs"]
mod recovery;
#[path = "../src/relay.rs"]
mod relay;
#[path = "../src/remote/mod.rs"]
mod remote;
#[path = "../src/routing.rs"]
mod routing;
#[path = "../src/session_rich.rs"]
mod session_rich;
#[path = "../src/sessions.rs"]
mod sessions;
#[path = "../src/store.rs"]
mod store;
#[path = "../src/telegram.rs"]
mod telegram;
#[path = "../src/vault.rs"]
mod vault;

/// Minimal `chat_api` provider conversion bridge expected by `src/notifier.rs` and `src/relay.rs`.
mod chat_api {
    use crate::models::ProviderKind;
    use chat_protocol::Provider;

    pub(crate) fn map_provider(kind: ProviderKind) -> Provider {
        match kind {
            ProviderKind::Codex => Provider::Codex,
            ProviderKind::Claude => Provider::Claude,
            ProviderKind::Antigravity => Provider::Antigravity,
        }
    }

    pub(crate) fn provider_kind(provider: Provider) -> ProviderKind {
        match provider {
            Provider::Codex => ProviderKind::Codex,
            Provider::Claude => ProviderKind::Claude,
            Provider::Antigravity => ProviderKind::Antigravity,
        }
    }

    pub(crate) mod desktop_harness {
        pub(crate) fn attachment_display_name(_: &str) -> Option<String> { None }
    }
}

// Pure crate-root auto-redeem helpers expected by `src/notifier.rs` (mirrors `src/main.rs`).
const AUTO_REDEEM_MIN_USED_PERCENT: f64 = 1.0;

pub(crate) fn auto_redeem_credit_key(
    account: &models::AccountRecord,
    credit: &models::BankedResetCredit,
) -> Option<String> {
    let exp_ts = credit.expires_at?.timestamp();
    match account.provider {
        models::ProviderKind::Claude if credit.source == "claude_api" => Some(format!(
            "claude:{}:{}:{exp_ts}",
            account.id,
            credit
                .grant_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())?
        )),
        models::ProviderKind::Codex if credit.source == "codex_api" => {
            (!credit.id.trim().is_empty()).then(|| format!("codex:{}:{}:{exp_ts}", account.id, credit.id.trim()))
        }
        _ => None,
    }
}

pub(crate) fn credit_requires_limit_unmet(p: models::ProviderKind, c: &models::BankedResetCredit) -> bool {
    p == models::ProviderKind::Claude && c.usable_now == Some(false) && c.use_requires_limit != Some(false)
}

fn window_used_percent(w: &models::QuotaWindow) -> Option<f64> {
    w.used_percent
        .or_else(|| w.remaining_percent.map(|r| (100.0 - r).clamp(0.0, 100.0)))
        .map(|u| u.clamp(0.0, 100.0))
}

fn is_non_resettable_overage_window(w: &models::QuotaWindow) -> bool {
    w.id.eq_ignore_ascii_case("claude-extra-usage") || w.label.to_ascii_lowercase().contains("extra usage")
}

fn window_matches_claude_clear_key(w: &models::QuotaWindow, clear_key: &str) -> bool {
    if is_non_resettable_overage_window(w) {
        return false;
    }
    let (id, label) = (w.id.to_ascii_lowercase(), w.label.to_ascii_lowercase());
    match clear_key {
        "five_hour" => id == "five_hour" || models::is_primary_5h_window(w),
        "seven_day" => id == "seven_day" || models::is_aggregate_weekly_window(w),
        "seven_day_opus" => id == "seven_day_opus" || id.contains("opus") || label.contains("opus"),
        "seven_day_sonnet" => id == "seven_day_sonnet" || id.contains("sonnet") || label.contains("sonnet"),
        "seven_day_overage_included" => {
            id.contains("fable") || id.contains("overage_included") || label.contains("fable")
        }
        "seven_day_cowork" => id == "seven_day_cowork" || id.contains("cowork") || label.contains("cowork"),
        "seven_day_oauth_apps" => id == "seven_day_oauth_apps" || id.contains("oauth") || label.contains("oauth"),
        other => {
            let n = other.to_ascii_lowercase();
            id == n || id.contains(&n) || label.contains(&n)
        }
    }
}

pub(crate) fn credit_redeemable_usage_windows(
    account: &models::AccountRecord,
    credit: &models::BankedResetCredit,
) -> Vec<(String, f64)> {
    const KNOWN: &[&str] = &[
        "five_hour",
        "seven_day",
        "seven_day_opus",
        "seven_day_sonnet",
        "seven_day_overage_included",
        "seven_day_cowork",
        "seven_day_oauth_apps",
    ];
    let candidates: Vec<&models::QuotaWindow> = match account.provider {
        models::ProviderKind::Claude if !credit.clears.is_empty() => {
            let m: Vec<_> = account
                .windows
                .iter()
                .filter(|w| credit.clears.iter().any(|k| window_matches_claude_clear_key(w, k)))
                .collect();
            if m.is_empty() && credit.clears.iter().any(|k| !KNOWN.contains(&k.as_str())) {
                account
                    .windows
                    .iter()
                    .filter(|w| !is_non_resettable_overage_window(w))
                    .collect()
            } else {
                m
            }
        }
        models::ProviderKind::Claude | models::ProviderKind::Codex => account
            .windows
            .iter()
            .filter(|w| !is_non_resettable_overage_window(w))
            .collect(),
        models::ProviderKind::Antigravity => Vec::new(),
    };
    candidates
        .into_iter()
        .filter_map(|w| {
            window_used_percent(w)
                .filter(|&u| u >= AUTO_REDEEM_MIN_USED_PERCENT)
                .map(|u| (w.label.clone(), u))
        })
        .collect()
}

pub(crate) fn format_usage_summary(used_windows: &[(String, f64)]) -> String {
    used_windows
        .iter()
        .map(|(l, u)| format!("{l} {:.0}% 사용", u.round()))
        .collect::<Vec<_>>()
        .join(" · ")
}

// ============================================================================
// Shared Synthetic Fixtures
// ============================================================================

use bots::{
    BotManager,
    gate::{GateContext, LocalLogin, LocalLogins, earliest_quota_reset, evaluate_gate, evaluate_gate_with_active},
    models::{
        BotError, BotHost, BotPermissionMode, BotRunOutcome, BotRunRecord, BotRunTrigger, BotRuntimeState, BotSchedule,
        BotScheduleKind, BotSpec, BotStatus, BoxFuture, CreateBotRequest, DispatchRunOutcome, GateDecision,
        GateDenyReason, NeedsYouItem, NeedsYouStatus, QuotaGatePolicy, QuotaTriggerMode, RunNowRequest,
        UpdateBotRequest,
    },
    runner::{
        RunRequest, RunnerBins, capture_worktree_gitfile, execute_bot_run_with_proxy_token,
        inspect_worktree_changes_with, run_git_with_bin, validate_and_canonicalize_bot_cwd, validate_bot_model,
    },
    scheduler::{run_tick_with_clock, spawn_scheduler},
};
use chat_protocol::{
    ChatItem, ChatItemKind, ChatRole, HarnessThreadSummary, Provider, ProviderSettings, RemoteRelayExecuteReq,
    RemoteRelayPreviewReq, ThreadRunStatus, ThreadSnapshot,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use harness::HarnessManager;
use models::{
    AccountRecord, AccountSource, ApiCreditAccountSummary, BankedResetCredit, BillingInfo, DashboardResponse,
    NewsSnapshot, PersistedStore, ProtectedCapacityPolicy, ProviderKind, QuotaWindow,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command as StdCommand,
    sync::{Arc, Mutex, RwLock},
    time::{Duration as StdDuration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

const PROXY_TOKEN: &str = "nocap-synthetic-proxy-token-0123456789abcdef";
const NOT_ACTIVE_DETAIL: &str = "Denied: account is not the active local CLI login for this provider";

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("nocap-dec25-{prefix}-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn cli(&self, body: &str) -> RunnerBins {
        let script = self.script("fake-cli.sh", body);
        RunnerBins { codex: script.clone(), claude: script.clone(), agy: script }
    }

    fn dir(&self, name: &str) -> String {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn git_repo(&self) -> String {
        let repo = self.dir("repo");
        run_git(&repo, &["init", "--quiet"]);
        fs::write(Path::new(&repo).join("README.md"), "base\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "--quiet", "-m", "init"]);
        repo
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_git(cwd: &str, args: &[&str]) {
    let out = StdCommand::new("/usr/bin/git")
        .current_dir(cwd)
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git invocation");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
}

/// Worktrees nocap still keeps for `repo`.
fn live_worktrees(repo: &str) -> usize {
    fs::read_dir(Path::new(repo).join(".nocap-worktrees"))
        .map_or(0, |dir| dir.flatten().filter(|e| e.path().is_dir()).count())
}

fn account(id: &str, provider: ProviderKind, remaining_pct: f64, resets_at: DateTime<Utc>) -> AccountRecord {
    AccountRecord {
        id: id.into(),
        provider,
        source: AccountSource::OAuth,
        label: format!("{id}@fixture.invalid"),
        email: None,
        plan: Some(if provider == ProviderKind::Claude { "Max 5x" } else { "Pro 200" }.into()),
        native_app_note: None,
        preferred_browser: None,
        task_tags: vec!["coding".into()],
        billing: BillingInfo::default(),
        manual_banked_resets: vec![],
        api_banked_resets: vec![],
        windows: vec![QuotaWindow {
            id: "seven_day".into(),
            label: "Weekly (7d)".into(),
            remaining_percent: Some(remaining_pct),
            used_percent: Some(100.0 - remaining_pct),
            window_seconds: Some(604_800),
            resets_at: Some(resets_at),
            extra_note: None,
        }],
        extra_credits_balance: None,
        profile_stats: None,
        last_synced_at: Some(Utc::now()),
        last_error: None,
        enabled: true,
        credentials: None,
        claimed_perks: vec![],
    }
}

fn store_of(accounts: Vec<AccountRecord>) -> PersistedStore {
    PersistedStore { accounts, ..Default::default() }
}

fn banked_credit(expires_at: DateTime<Utc>) -> BankedResetCredit {
    BankedResetCredit {
        id: "br-1".into(),
        label: "Reset".into(),
        expires_at: Some(expires_at),
        source: "manual".into(),
        grant_id: None,
        usable_now: Some(true),
        use_requires_limit: Some(false),
        effective_expires_at: None,
        cutoff_by_subscription: None,
        survival_policy: None,
        clears: vec![],
    }
}

fn reserve(provider: ProviderKind, pct: f64, now: DateTime<Utc>) -> ProtectedCapacityPolicy {
    ProtectedCapacityPolicy {
        provider,
        protected_pct: pct,
        protected_until: Some(now + Duration::hours(12)),
        note: None,
    }
}

fn api_credit(account_id: &str, provider: ProviderKind) -> ApiCreditAccountSummary {
    ApiCreditAccountSummary {
        account_id: account_id.into(),
        provider,
        has_key: true,
        has_admin_key: false,
        is_active_api_credit: true,
        monthly_allowance_usd: 25.0,
        spent_usd: 5.0,
        remaining_usd: 20.0,
        balance_source: "local_estimate".into(),
        live_synced_at: None,
        resets_monthly: true,
        next_expiry_iso: None,
        days_until_expiry: Some(2),
        exhausted: false,
        over_allowance: false,
        verified_models: vec![],
    }
}

fn credit_trigger() -> QuotaTriggerMode {
    QuotaTriggerMode::ExpiringApiCredit { within_days: 7, min_remaining_usd: 1.0 }
}

fn ids(list: &[&str]) -> LocalLogins {
    list.iter()
        .map(|s| {
            let p = if s.contains("claude") { ProviderKind::Claude } else { ProviderKind::Codex };
            (p, LocalLogin::Account((*s).to_owned()))
        })
        .collect()
}

fn schedule(kind: BotScheduleKind) -> BotSchedule {
    BotSchedule { schedule: kind, active_hours: None, timezone: "UTC".into(), catch_up_missed: true }
}

fn bot_spec(cwd: &str) -> BotSpec {
    BotSpec {
        id: "bot-dec25".into(),
        name: "Dec25 Bot".into(),
        enabled: true,
        provider: Some(ProviderKind::Codex),
        cwd: cwd.into(),
        prompt: "Check build health.".into(),
        schedule: schedule(BotScheduleKind::ManualOnly),
        ..Default::default()
    }
}

fn create_req(cwd: &str) -> CreateBotRequest {
    CreateBotRequest {
        name: "Dec25 Bot".into(),
        enabled: true,
        provider: Some(ProviderKind::Codex),
        cwd: cwd.into(),
        prompt: "Check build health.".into(),
        schedule: schedule(BotScheduleKind::ManualOnly),
        gate: QuotaGatePolicy { max_runs_per_day: 20, ..Default::default() },
        notify_on_needs_you: true,
        ..Default::default()
    }
}

fn disable() -> UpdateBotRequest {
    UpdateBotRequest { enabled: Some(false), ..Default::default() }
}

fn gate_ctx(store: &PersistedStore, now: DateTime<Utc>) -> GateContext<'_> {
    GateContext {
        store,
        api_credits: &[],
        now,
        runs_today: 0,
        spend_today_usd: 0.0,
        is_running: false,
        backoff_until: None,
        bypass_schedule_checks: false,
    }
}

/// Host double that overrides everything that could otherwise touch the real machine.
#[derive(Default)]
struct FakeHost {
    store: RwLock<Arc<PersistedStore>>,
    active: LocalLogins,
    credits: Vec<ApiCreditAccountSummary>,
    token: Option<String>,
    panic_on_token: bool,
    alerts: Mutex<Vec<String>>,
    retracted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn with(store: PersistedStore) -> Self {
        Self { store: RwLock::new(Arc::new(store)), ..Default::default() }
    }

    fn set_store(&self, store: PersistedStore) {
        *self.store.write().unwrap() = Arc::new(store);
    }

    fn alerts(&self) -> Vec<String> {
        self.alerts.lock().unwrap().clone()
    }

    fn retracted(&self) -> Vec<String> {
        self.retracted.lock().unwrap().clone()
    }
}

impl BotHost for FakeHost {
    fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>> {
        let store = Arc::clone(&self.store.read().unwrap());
        Box::pin(async move { store })
    }

    fn news_snapshot(&self) -> BoxFuture<'_, NewsSnapshot> {
        Box::pin(async { NewsSnapshot::default() })
    }

    fn api_credit_summaries(&self, _now: DateTime<Utc>) -> BoxFuture<'_, Vec<ApiCreditAccountSummary>> {
        let credits = self.credits.clone();
        Box::pin(async move { credits })
    }

    fn notify_bot_event(&self, _provider: Option<ProviderKind>, _title: &str, _body: &str, _action: &str) {}

    fn notify_needs_you(&self, item: &NeedsYouItem) {
        self.alerts.lock().unwrap().push(item.id.clone());
    }

    fn retract_needs_you(&self, item_id: &str) {
        self.retracted.lock().unwrap().push(item_id.to_owned());
    }

    fn local_logins(&self, _store: &PersistedStore) -> LocalLogins {
        self.active.clone()
    }

    fn api_proxy_token(&self) -> Option<String> {
        assert!(!self.panic_on_token, "synthetic panic inside the bot task");
        self.token.clone()
    }
}

fn manager(ws: &TempWorkspace, host: &Arc<FakeHost>, bins: RunnerBins) -> Arc<BotManager> {
    let host: Arc<dyn BotHost> = host.clone();
    Arc::new(BotManager::load(ws.path().join("data"), host).with_bins(bins))
}

fn healthy_host() -> Arc<FakeHost> {
    let reset = Utc::now() + Duration::days(4);
    Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 85.0, reset)])))
}

async fn wait_idle(mgr: &BotManager) {
    let deadline = Instant::now() + StdDuration::from_secs(30);
    while mgr.active_run_count() > 0 {
        assert!(Instant::now() < deadline, "bot runs must finish");
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
}

async fn dispatch(mgr: &BotManager, id: &str) -> DispatchRunOutcome {
    mgr.dispatch_run(id, BotRunTrigger::Manual, false, false).await.unwrap()
}

/// Dispatches a run that must start, waits for it, and returns its record.
async fn run_to_end(mgr: &BotManager, id: &str) -> BotRunRecord {
    let outcome = dispatch(mgr, id).await;
    assert!(matches!(outcome, DispatchRunOutcome::Started { .. }), "{outcome:?}");
    wait_idle(mgr).await;
    mgr.list_runs(id, 1).await.unwrap().runs.remove(0)
}

fn denial(outcome: DispatchRunOutcome) -> GateDecision {
    match outcome {
        DispatchRunOutcome::Denied { gate } => gate,
        other => panic!("expected a denial, got {other:?}"),
    }
}

fn run_request(bot: BotSpec, provider: ProviderKind) -> RunRequest {
    RunRequest {
        bot,
        run_id: "run-dec25".into(),
        trigger: BotRunTrigger::Manual,
        provider,
        account_id: None,
        account_label: None,
        gate_snapshot: None,
    }
}

// ============================================================================
// 1. Active-principal binding, API credit safety, metering, panic isolation
// ============================================================================

#[test]
fn gate_binds_to_the_active_local_login_and_never_picks_an_inactive_backup() {
    let now = Utc::now();
    let (a_reset, b_reset) = (now + Duration::hours(3), now + Duration::hours(1));
    let mut store = store_of(vec![
        account("a", ProviderKind::Codex, 0.0, a_reset),
        account("b", ProviderKind::Codex, 85.0, b_reset),
    ]);
    let mut bot = bot_spec("/tmp");
    let a_active = ids(&["a"]);

    // Active A is empty, so A's reason wins even though inactive B has plenty.
    let depleted = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &a_active);
    assert!(!depleted.admitted);
    assert_eq!(depleted.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));
    let b = depleted.candidates.iter().find(|c| c.account_id == "b").unwrap();
    assert_eq!(b.deny_reason, Some(GateDenyReason::NoMatchingAccounts));
    assert_eq!(b.detail, NOT_ACTIVE_DETAIL);
    // B resets sooner, but that would not help.
    assert_eq!(earliest_quota_reset(&bot, &store, &a_active, now), Some(a_reset));

    // Active A is below its reserve.
    store.accounts[0] = account("a", ProviderKind::Codex, 20.0, a_reset);
    store.protected_capacity = vec![reserve(ProviderKind::Codex, 30.0, now)];
    let protected = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &a_active);
    assert_eq!(protected.deny_reason, Some(GateDenyReason::BelowProtectedCapacity));
    store.protected_capacity.clear();

    // A healthy active A is chosen over a fuller B.
    store.accounts[0] = account("a", ProviderKind::Codex, 60.0, a_reset);
    let healthy = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &a_active);
    assert_eq!(healthy.selected_account_id.as_deref(), Some("a"));

    // Pinning B cannot work while A is the live login.
    bot.account_id = Some("b".into());
    let pinned = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &a_active);
    assert_eq!(pinned.deny_reason, Some(GateDenyReason::NoMatchingAccounts));
    assert_eq!(pinned.candidates[0].detail, NOT_ACTIVE_DETAIL);
    assert_eq!(earliest_quota_reset(&bot, &store, &a_active, now), None);
    bot.account_id = None;

    // Without an active login on this provider, the existing selection still applies.
    store.accounts[0] = account("a", ProviderKind::Codex, 0.0, a_reset);
    for active in [ids(&[]), ids(&["some-claude-account"])] {
        let fallback = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &active);
        assert_eq!(fallback.selected_account_id.as_deref(), Some("b"));
    }
    assert_eq!(evaluate_gate(&bot, &gate_ctx(&store, now)).selected_account_id.as_deref(), Some("b"));

    // Disabling A in nocap does not log the CLI out of it: a run admitted for B would still bill A.
    store.accounts[0].enabled = false;
    let disabled = evaluate_gate_with_active(&bot, &gate_ctx(&store, now), &a_active);
    assert_eq!((disabled.admitted, disabled.deny_reason), (false, Some(GateDenyReason::NoMatchingAccounts)));
    assert_eq!(disabled.candidates.iter().find(|c| c.account_id == "b").unwrap().detail, NOT_ACTIVE_DETAIL);
}

#[tokio::test]
async fn manager_uses_the_hosts_active_login_even_when_the_gate_is_bypassed() {
    let ws = TempWorkspace::new("principal");
    let now = Utc::now();
    let host = Arc::new(FakeHost {
        active: ids(&["a"]),
        ..FakeHost::with(store_of(vec![
            account("a", ProviderKind::Codex, 0.0, now + Duration::hours(3)),
            account("b", ProviderKind::Codex, 85.0, now + Duration::days(4)),
        ]))
    });
    let marker = ws.path().join("spawned");
    let mgr = manager(&ws, &host, ws.cli(&format!("touch '{}'", marker.display())));
    let id = mgr.create_bot(create_req(&ws.dir("work"))).await.unwrap().spec.id;

    let gate = denial(dispatch(&mgr, &id).await);
    assert_eq!(gate.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));
    let bypassed = mgr.dispatch_run(&id, BotRunTrigger::Manual, true, true).await.unwrap();
    assert_eq!(denial(bypassed).deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));

    let pin = UpdateBotRequest { account_id: Some(Some("b".into())), ..Default::default() };
    mgr.update_bot(&id, pin).await.unwrap();
    let bypassed = mgr.dispatch_run(&id, BotRunTrigger::Manual, true, true).await.unwrap();
    assert_eq!(denial(bypassed).deny_reason, Some(GateDenyReason::NoMatchingAccounts));
    assert!(!marker.exists(), "no CLI may start against the wrong login");
}

#[test]
fn api_credit_gate_requires_a_key_on_the_active_credit_account_and_a_proxied_provider() {
    let now = Utc::now();
    let reset = now + Duration::days(4);
    let mut bot = bot_spec("/tmp");
    bot.gate.trigger = credit_trigger();
    let decide = |bot: &BotSpec, provider: ProviderKind, credits: &[ApiCreditAccountSummary]| {
        let store = store_of(vec![account("a", provider, 85.0, reset), account("b", provider, 85.0, reset)]);
        let ctx = GateContext { api_credits: credits, ..gate_ctx(&store, now) };
        // The live CLI login is irrelevant for credit runs.
        evaluate_gate_with_active(bot, &ctx, &ids(&["b"]))
    };

    let codex = ProviderKind::Codex;
    let ok = decide(&bot, codex, &[api_credit("a", codex)]);
    assert_eq!(ok.selected_account_id.as_deref(), Some("a"));

    let keyless = ApiCreditAccountSummary { has_key: false, ..api_credit("a", codex) };
    assert!(!decide(&bot, codex, &[keyless]).admitted);

    // The proxy bills the active credit account, so an inactive one must not be admitted instead.
    let inactive = ApiCreditAccountSummary { is_active_api_credit: false, ..api_credit("a", codex) };
    let active_but_empty = ApiCreditAccountSummary { exhausted: true, ..api_credit("b", codex) };
    assert!(!decide(&bot, codex, &[inactive.clone(), active_but_empty]).admitted);
    assert!(decide(&bot, codex, &[inactive]).admitted, "no account is marked active");

    let agy = ProviderKind::Antigravity;
    bot.provider = Some(agy);
    assert!(!decide(&bot, agy, &[api_credit("a", agy)]).admitted);
}

#[tokio::test]
async fn api_credit_runs_fail_closed_without_a_proxy_token_or_on_antigravity() {
    let ws = TempWorkspace::new("credit-closed");
    let marker = ws.path().join("spawned");
    let bins = ws.cli(&format!("touch '{}'", marker.display()));
    let mut bot = bot_spec(&ws.dir("work"));
    bot.gate.trigger = credit_trigger();

    for (provider, token) in [
        (ProviderKind::Codex, None),
        (ProviderKind::Claude, None),
        (ProviderKind::Codex, Some("   ")),
        (ProviderKind::Antigravity, Some(PROXY_TOKEN)),
    ] {
        let (_tx, rx) = watch::channel(false);
        let req = run_request(bot.clone(), provider);
        let exec = execute_bot_run_with_proxy_token(req, &bins, rx, token.map(str::to_owned)).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Failed);
        assert!(!exec.transient_failure);
        assert_eq!(exec.record.est_cost_usd, None);
        let summary = &exec.record.summary;
        assert!(summary.contains("refusing to silently burn subscription CLI quota"), "{summary}");
    }
    assert!(!marker.exists(), "the CLI must never be launched");

    // Same through the manager.
    let host = Arc::new(FakeHost {
        credits: vec![api_credit("a", ProviderKind::Codex)],
        ..FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 85.0, Utc::now() + Duration::days(4))]))
    });
    let mgr = manager(&ws, &host, bins);
    let mut req = create_req(&ws.dir("work"));
    req.gate.trigger = credit_trigger();
    let id = mgr.create_bot(req).await.unwrap().spec.id;
    assert_eq!(run_to_end(&mgr, &id).await.outcome, BotRunOutcome::Failed);
    assert!(!marker.exists());
}

#[tokio::test]
async fn api_credit_runs_go_through_the_local_proxy_and_scrub_its_token() {
    let ws = TempWorkspace::new("credit-proxy");
    let mut bot = bot_spec(&ws.dir("work"));
    bot.gate.trigger = credit_trigger();

    for (provider, base_var, key_var, base) in [
        (ProviderKind::Codex, "OPENAI_BASE_URL", "OPENAI_API_KEY", api_credits::LOCAL_PROXY_OPENAI_BASE),
        (ProviderKind::Claude, "ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY", api_credits::LOCAL_PROXY_ANTHROPIC_BASE),
    ] {
        let bins = ws.cli(&format!(
            "case \"${key_var}\" in nocap_bot_*) echo key-matches ;; esac\n\
             [ \"${key_var}\" != '{PROXY_TOKEN}' ] && echo raw-token-hidden\n\
             [ \"${base_var}\" = '{base}' ] && echo base-matches\n\
             echo \"leak ${key_var}\"\necho \"leak ${key_var}\" >&2"
        ));
        let (_tx, rx) = watch::channel(false);
        let req = run_request(bot.clone(), provider);
        let exec = execute_bot_run_with_proxy_token(req, &bins, rx, Some(PROXY_TOKEN.into())).await;
        let output = &exec.record.output_redacted;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success, "{output}");
        assert!(output.contains("key-matches") && output.contains("raw-token-hidden") && output.contains("base-matches"), "{output}");
        let wire = serde_json::to_string(&exec.record).unwrap();
        assert!(!wire.contains(PROXY_TOKEN) && !wire.contains("nocap_bot_"), "{wire}");
    }

    // Ordinary subscription runs never see the token.
    bot.gate.trigger = QuotaTriggerMode::ScheduleOnly;
    let bins = ws.cli("echo \"key=[$OPENAI_API_KEY] base=[$OPENAI_BASE_URL]\"");
    let (_tx, rx) = watch::channel(false);
    let req = run_request(bot, ProviderKind::Codex);
    let exec = execute_bot_run_with_proxy_token(req, &bins, rx, Some(PROXY_TOKEN.into())).await;
    let output = &exec.record.output_redacted;
    assert!(!output.contains(PROXY_TOKEN) && !output.contains(api_credits::LOCAL_PROXY_OPENAI_BASE), "{output}");
}

#[tokio::test]
async fn run_costs_are_metered_and_enforce_the_daily_spend_cap() {
    let ws = TempWorkspace::new("spend");
    // Whatever a bot prints is model output. Numbers in it are not its bill, in either direction.
    for (stdout, cap) in [
        (r#"{"type":"result","total_cost_usd":100}"#, 0.000_001),
        (r#"{"usage":{"input_tokens":200000,"output_tokens":50000},"cost_usd":0.000000001}"#, 0.000_001),
        ("plain text answer", 0.000_001),
    ] {
        let host = healthy_host();
        let mgr = manager(&ws, &host, ws.cli(&format!("echo '{stdout}'")));
        let mut req = create_req(&ws.dir("work"));
        req.gate.max_daily_spend_usd = Some(cap);
        let id = mgr.create_bot(req).await.unwrap().spec.id;

        let run = run_to_end(&mgr, &id).await;
        let cost = run.est_cost_usd.expect("finished runs are metered");
        assert!(cost > 0.000_001 && cost < 0.01, "{stdout}: {cost}");
        let spent = mgr.get_bot(&id).await.unwrap().spend_today_usd;
        assert!((spent - cost).abs() < 1e-9, "{stdout}: spent {spent}, cost {cost}");
        assert!(spent >= cap, "{stdout}: {spent}");

        let gate = denial(dispatch(&mgr, &id).await);
        assert_eq!(gate.deny_reason, Some(GateDenyReason::DailySpendCapReached), "{stdout}");
    }
}

#[test]
fn a_backward_clock_jump_never_reopens_a_spent_day() {
    let at = |day, hour| Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap();
    let mut rt = BotRuntimeState {
        day_bucket: Some("2026-12-25".into()),
        runs_today: 4,
        spend_today_usd: 1.5,
        ..Default::default()
    };
    for now in [at(25, 1), at(24, 23), at(1, 0)] {
        rt.reset_daily_if_needed("UTC", now);
        assert_eq!((rt.runs_today, rt.spend_today_usd), (4, 1.5));
        assert_eq!(rt.day_bucket.as_deref(), Some("2026-12-25"));
    }
    rt.reset_daily_if_needed("UTC", at(26, 0));
    assert_eq!((rt.runs_today, rt.spend_today_usd), (0, 0.0));
    assert_eq!(rt.day_bucket.as_deref(), Some("2026-12-26"));

    // An unreadable bucket is replaced instead of blocking resets forever.
    rt.day_bucket = Some("not-a-day".into());
    rt.runs_today = 9;
    rt.reset_daily_if_needed("UTC", at(26, 1));
    assert_eq!((rt.runs_today, rt.day_bucket.as_deref()), (0, Some("2026-12-26")));
}

#[tokio::test]
async fn a_panicking_run_is_finalized_as_failed_and_releases_the_bot() {
    let ws = TempWorkspace::new("panic");
    let host = Arc::new(FakeHost {
        credits: vec![api_credit("a", ProviderKind::Codex)],
        panic_on_token: true,
        ..FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 85.0, Utc::now() + Duration::days(4))]))
    });
    let mgr = manager(&ws, &host, ws.cli("echo unreachable"));
    let mut req = create_req(&ws.dir("work"));
    req.gate.trigger = credit_trigger();
    let id = mgr.create_bot(req).await.unwrap().spec.id;

    // More rounds than there are concurrency permits: none may leak, nor may the bot stay running.
    for round in 1..=3 {
        let run = run_to_end(&mgr, &id).await;
        assert_eq!(run.outcome, BotRunOutcome::Failed);
        assert_eq!(run.summary, "Bot execution task panicked");
        let view = mgr.get_bot(&id).await.unwrap();
        assert_eq!(view.status, BotStatus::Error);
        assert_eq!(view.consecutive_failures, round);
        assert_eq!(view.backoff_until, None, "a panic is not a transient failure");
    }
}

// ============================================================================
// 2. Quota-reset queue
// ============================================================================

#[test]
fn a_window_that_reset_since_the_last_sync_is_stale_not_depleted() {
    let now = Utc::now();
    let bot = bot_spec("/tmp");
    let mut acc = account("a", ProviderKind::Codex, 0.0, now - Duration::minutes(1));
    acc.last_synced_at = Some(now - Duration::minutes(5));
    let mut store = store_of(vec![acc]);
    let unsynced = evaluate_gate(&bot, &gate_ctx(&store, now));
    assert_eq!(unsynced.deny_reason, Some(GateDenyReason::StaleQuota));
    assert_eq!(earliest_quota_reset(&bot, &store, &ids(&[]), now), Some(now));

    // Still empty in a sync taken after the reset: really depleted.
    store.accounts[0].last_synced_at = Some(now - Duration::seconds(10));
    let synced = evaluate_gate(&bot, &gate_ctx(&store, now));
    assert_eq!(synced.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));
}

#[tokio::test]
async fn denied_runs_are_held_until_just_after_the_reset_only_when_that_helps() {
    let ws = TempWorkspace::new("hold");
    let now = Utc::now();
    let reset = now + Duration::hours(1);
    let wake = reset + Duration::seconds(15);
    let host = Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 0.0, reset)])));
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    let cwd = ws.dir("work");

    let id = mgr.create_bot(create_req(&cwd)).await.unwrap().spec.id;
    let (outcome, held) = mgr.run_now(&id, &RunNowRequest::default()).await.unwrap();
    denial(outcome);
    assert_eq!(held, None);
    assert_eq!(mgr.get_bot(&id).await.unwrap().deferred_until, None);

    let defer = RunNowRequest { defer_until_reset: true, ..Default::default() };
    let (outcome, held) = mgr.run_now(&id, &defer).await.unwrap();
    denial(outcome);
    assert_eq!(held, Some(wake));
    let view = mgr.get_bot(&id).await.unwrap();
    assert_eq!(view.deferred_until, Some(wake));
    assert_eq!(view.deferred_reason.as_deref(), Some("quota_depleted_or_banked_trap"));

    // Held runs survive a restart, and pausing the bot drops them.
    let reloaded = manager(&ws, &host, ws.cli("echo ok"));
    assert_eq!(reloaded.get_bot(&id).await.unwrap().deferred_until, Some(wake));
    let paused = mgr.update_bot(&id, disable()).await.unwrap();
    assert_eq!((paused.deferred_until, paused.deferred_reason), (None, None));

    // Scheduled runs are held only when the reset comes before their next regular slot.
    for (every_mins, expected) in [(240, Some(wake)), (30, None)] {
        let mut req = create_req(&cwd);
        req.schedule = schedule(BotScheduleKind::Interval { every_mins });
        let id = mgr.create_bot(req).await.unwrap().spec.id;
        let outcome = mgr.dispatch_run_at(&id, BotRunTrigger::Scheduled, false, false, now).await.unwrap();
        denial(outcome);
        assert_eq!(mgr.get_bot(&id).await.unwrap().deferred_until, expected, "every {every_mins}m");
    }

    // Requests from older clients, without the flag, still parse.
    let legacy: RunNowRequest = serde_json::from_value(json!({"bypass_schedule": true, "bypass_gate": false})).unwrap();
    assert!(!legacy.defer_until_reset);
}

#[tokio::test]
async fn run_endpoint_reports_when_a_denied_run_will_be_retried() {
    let ws = TempWorkspace::new("run-api");
    let reset = Utc::now() + Duration::hours(1);
    let host = Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 0.0, reset)])));
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    let id = mgr.create_bot(create_req(&ws.dir("work"))).await.unwrap().spec.id;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/{id}/run", listener.local_addr().unwrap());
    let app = bots::api::router(Arc::clone(&mgr));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let mut bodies = Vec::new();
    for body in [json!({}), json!({"defer_until_reset": true})] {
        let resp = client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        bodies.push(resp.json::<Value>().await.unwrap());
    }
    server.abort();
    for body in &bodies {
        assert_eq!(body["started"], false);
        assert_eq!(body["gate"]["deny_reason"], "quota_depleted_or_banked_trap");
    }
    assert!(bodies[0].get("deferred_until").is_none());
    assert_eq!(bodies[1]["deferred_until"], json!(reset + Duration::seconds(15)));
}

async fn held_count(mgr: &BotManager) -> usize {
    mgr.list_bots().await.bots.iter().filter(|b| b.deferred_until.is_some()).count()
}

async fn hold_six_bots(ws: &TempWorkspace, mgr: &BotManager) {
    let defer = RunNowRequest { defer_until_reset: true, ..Default::default() };
    for _ in 0..6 {
        let id = mgr.create_bot(create_req(&ws.dir("work"))).await.unwrap().spec.id;
        let (_, held) = mgr.run_now(&id, &defer).await.unwrap();
        assert!(held.is_some());
    }
    assert_eq!(held_count(mgr).await, 6);
}

#[tokio::test]
async fn held_runs_drain_two_per_ten_seconds_after_the_reset() {
    let ws = TempWorkspace::new("pacer");
    let reset = Utc::now() + Duration::hours(1);
    let host = Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 0.0, reset)])));
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    hold_six_bots(&ws, &mgr).await;

    let mono = Instant::now();
    let early = run_tick_with_clock(&mgr, reset + Duration::seconds(5), || mono).await;
    assert_eq!((early, held_count(&mgr).await), (None, 6), "still inside the settling buffer");

    let after = reset + Duration::seconds(20);
    let mut refreshed = account("a", ProviderKind::Codex, 100.0, reset + Duration::days(7));
    refreshed.last_synced_at = Some(after);
    host.set_store(store_of(vec![refreshed]));

    // (monotonic offset, runs still held afterwards)
    for (offset, still_held) in [(0, 4), (3, 4), (10, 2), (19, 2), (20, 0)] {
        let wait = run_tick_with_clock(&mgr, after, || mono + StdDuration::from_secs(offset)).await;
        wait_idle(&mgr).await;
        assert_eq!(held_count(&mgr).await, still_held, "at +{offset}s");
        assert_eq!(wait.is_some(), still_held > 0, "at +{offset}s");
        for bot in mgr.list_bots().await.bots.iter().filter(|b| b.deferred_until.is_some()) {
            assert_eq!(bot.deferred_until, Some(reset + Duration::seconds(15)));
        }
    }
    for bot in mgr.list_bots().await.bots {
        assert_eq!(bot.last_outcome, Some(BotRunOutcome::Success));
        assert_eq!(bot.runs_today, 1);
    }
}

#[tokio::test]
async fn a_quota_update_wakes_held_runs_early_but_still_paced() {
    let ws = TempWorkspace::new("notify");
    let now = Utc::now();
    let reset = now + Duration::hours(5);
    let host = Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 0.0, reset)])));
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    hold_six_bots(&ws, &mgr).await;

    // An update that changes nothing leaves every run held.
    mgr.notify_quota_updated();
    let notifier = mgr.quota_wake_notifier();
    tokio::time::timeout(StdDuration::from_secs(1), notifier.notified()).await.expect("wake signal");
    let mono = Instant::now();
    run_tick_with_clock(&mgr, now + Duration::seconds(1), || mono).await;
    assert_eq!((mgr.active_run_count(), held_count(&mgr).await), (0, 6));

    host.set_store(store_of(vec![account("a", ProviderKind::Codex, 90.0, reset)]));
    mgr.notify_quota_updated();
    let mut samples = 0;
    let wait = run_tick_with_clock(&mgr, now + Duration::seconds(2), || {
        samples += 1;
        mono
    }).await;
    assert!(samples >= 2, "each held run must sample its actual launch time");
    wait_idle(&mgr).await;
    assert!(wait.is_some());
    assert_eq!(held_count(&mgr).await, 4);
    // The rest follow without another notification.
    run_tick_with_clock(&mgr, now + Duration::seconds(12), || mono + StdDuration::from_secs(10)).await;
    wait_idle(&mgr).await;
    assert_eq!(held_count(&mgr).await, 2);
}

#[tokio::test]
async fn the_scheduler_loop_reacts_to_a_quota_update_between_ticks() {
    let ws = TempWorkspace::new("loop");
    let reset = Utc::now() + Duration::hours(5);
    let host = Arc::new(FakeHost::with(store_of(vec![account("a", ProviderKind::Codex, 0.0, reset)])));
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    let id = mgr.create_bot(create_req(&ws.dir("work"))).await.unwrap().spec.id;
    let defer = RunNowRequest { defer_until_reset: true, ..Default::default() };
    mgr.run_now(&id, &defer).await.unwrap();

    let scheduler = spawn_scheduler(Arc::clone(&mgr));
    tokio::time::sleep(StdDuration::from_millis(300)).await; // first tick
    assert!(mgr.get_bot(&id).await.unwrap().deferred_until.is_some());

    host.set_store(store_of(vec![account("a", ProviderKind::Codex, 90.0, reset)]));
    mgr.notify_quota_updated();
    let woke = async {
        while mgr.get_bot(&id).await.unwrap().last_outcome != Some(BotRunOutcome::Success) {
            tokio::time::sleep(StdDuration::from_millis(20)).await;
        }
    };
    // Well before the next regular 15s tick.
    tokio::time::timeout(StdDuration::from_secs(10), woke).await.expect("held run starts promptly");
    mgr.shutdown();
    tokio::time::timeout(StdDuration::from_secs(5), scheduler).await.expect("scheduler stops").unwrap();
}

// ============================================================================
// 3. Relay
// ============================================================================

fn source_snapshot() -> ThreadSnapshot {
    let thread = HarnessThreadSummary {
        thread_id: "src-codex".into(),
        native_resume_id: Some("native-src".into()),
        provider: Provider::Codex,
        title: "Synthetic thread".into(),
        cwd: None,
        status: ThreadRunStatus::Idle,
        active_turn_id: None,
        settings: ProviderSettings::default_for(Provider::Codex),
        pending_approval_count: 0,
        epoch: "ep-fixture".into(),
        last_seq: 1,
        last_completed_seq: None, last_completed_turn_id: None,
        updated_at: "2026-12-25T12:00:00Z".into(),
        model: None,
        last_error: None,
        remote_shared: false,
        api_credit_route: None,
        parent_thread_id: None,
        interrupted_reason: None,
        native_synced_at: None,
        native_synced_message_count: None,
        detached_from_native: false,
        cli_sessions: vec![], checkout_root: None,
    };
    let message = ChatItem {
        id: "u1".into(),
        role: ChatRole::User,
        kind: ChatItemKind::Message,
        text: "Refactor the parser".into(),
        turn_id: Some("t1".into()),
        title: None,
        status: Some("completed".into()),
        tool_name: None,
        command: None,
        cwd: None,
        diff: None,
        parent_tool_use_id: None,
        plan_steps: vec![],
        metadata: Value::Null,
        timestamp: "2026-12-25T12:00:00Z".into(),
    };
    ThreadSnapshot {
        epoch: thread.epoch.clone(),
        thread,
        items: vec![message],
        pending_approvals: vec![],
        latest_diff: None,
        latest_plan: vec![],
        token_usage: None,
        rate_limit: None, account_switched: false,
        seq: 1,
    }
}

fn relay_harness(ws: &TempWorkspace) -> HarnessManager {
    let persist = ws.path().join("threads.json");
    fs::write(&persist, json!({"version": 1, "threads": [source_snapshot()]}).to_string()).unwrap();
    let claude = ws.script(
        "claude",
        r#"read -r _
echo '{"type":"control_response","response":{"subtype":"success","request_id":"c1","response":{"current_permission_mode":"default"}}}'
while read -r _; do :; done"#,
    );
    let harness = HarnessManager::with_binaries(ws.path().join("codex"), claude, ws.path().join("agy"))
        .with_workspace_home(ws.path().to_path_buf())
        .with_persistence(persist);
    harness.set_rpc_timeout(StdDuration::from_secs(60));
    harness
}

fn claude_dashboard(store: &PersistedStore, active: Option<&str>) -> DashboardResponse {
    let mut dash = advisor::build_dashboard(store, NewsSnapshot::default(), "en");
    for acc in &mut dash.accounts {
        acc.is_active_local = active == Some(acc.id.as_str());
    }
    dash
}

async fn relay_request(harness: &HarnessManager, dash: &DashboardResponse, cwd: &Path) -> RemoteRelayExecuteReq {
    let preview = RemoteRelayPreviewReq {
        source_thread_id: Some("src-codex".into()),
        source_provider: None,
        source_session_id: None,
        target_provider: Some(Provider::Claude),
    };
    let preview = relay::build_relay_preview(harness, dash, &preview, false).await.unwrap();
    RemoteRelayExecuteReq {
        source_thread_id: Some("src-codex".into()),
        source_provider: Some(Provider::Codex),
        source_session_id: None,
        target_provider: Provider::Claude,
        cwd: Some(cwd.to_string_lossy().into_owned()),
        included_section_ids: vec!["objective".into()],
        custom_prompt: Some("Continue".into()),
        create_worktree: false,
        preserve_remote_shared: None,
        preview_id: preview.preview_id,
    }
}

#[tokio::test]
async fn relay_retry_replays_the_launched_thread_and_refuses_changed_requests() {
    let ws = TempWorkspace::new("relay-retry");
    let harness = relay_harness(&ws);
    let now = Utc::now();
    let mut store = store_of(vec![account("a", ProviderKind::Claude, 80.0, now + Duration::days(3))]);
    let ready = claude_dashboard(&store, Some("a"));
    let req = relay_request(&harness, &ready, ws.path()).await;

    let first = relay::execute_relay_handoff(&harness, &ready, &req, false).await.unwrap();
    assert!(first.ok && first.thread_id.is_some());
    assert_eq!(harness.list_threads().len(), 2);

    // The reply was lost and the quota ran out meanwhile; the retry still finds its thread.
    store.accounts[0] = account("a", ProviderKind::Claude, 0.0, now + Duration::days(3));
    let empty = claude_dashboard(&store, Some("a"));
    let retry = relay::execute_relay_handoff(&harness, &empty, &req, false).await.unwrap();
    assert_eq!(retry.thread_id, first.thread_id);

    let mutations: [fn(&mut RemoteRelayExecuteReq); 3] = [
        |r| r.target_provider = Provider::Antigravity,
        |r| r.custom_prompt = Some("Do something else".into()),
        |r| r.included_section_ids.clear(),
    ];
    for mutate in mutations {
        let mut changed = req.clone();
        mutate(&mut changed);
        let err = relay::execute_relay_handoff(&harness, &ready, &changed, false).await.unwrap_err();
        assert_eq!(err, "preview_expired");
    }
    assert_eq!(harness.list_threads().len(), 2, "one launch in total");

    // A new launch does need quota.
    let fresh = relay_request(&harness, &empty, ws.path()).await;
    let err = relay::execute_relay_handoff(&harness, &empty, &fresh, false).await.unwrap_err();
    assert_eq!(err, "target_not_ready");
    assert_eq!(harness.list_threads().len(), 2);
    harness.shutdown().await;
}

#[test]
fn relay_readiness_judges_the_active_login_not_a_healthy_backup() {
    let now = Utc::now();
    let reset = now + Duration::days(3);
    let check = |a_pct: f64, reserve_pct: f64, banked: bool, active: Option<&str>| {
        let mut a = account("a", ProviderKind::Claude, a_pct, reset);
        if banked {
            a.manual_banked_resets.push(banked_credit(now + Duration::hours(3)));
        }
        let mut store = store_of(vec![a, account("b", ProviderKind::Claude, 90.0, reset)]);
        if reserve_pct > 0.0 {
            store.protected_capacity = vec![reserve(ProviderKind::Claude, reserve_pct, now)];
        }
        relay::check_target_dispatch_readiness(&claude_dashboard(&store, active), Provider::Claude)
    };
    let err = |reason: &str| Err(reason.to_owned());

    assert_eq!(check(0.0, 0.0, false, Some("a")), err("target_not_ready"));
    assert_eq!(check(0.0, 0.0, true, Some("a")), err("target_banked_reset_required"));
    assert_eq!(check(20.0, 30.0, false, Some("a")), err("target_protected_capacity"));
    // Empty is empty, reserve or not.
    assert_eq!(check(0.0, 30.0, false, Some("a")), err("target_not_ready"));
    assert_eq!(check(0.0, 30.0, true, Some("a")), err("target_banked_reset_required"));

    assert_eq!(check(80.0, 30.0, false, Some("a")), Ok(()));

    // Disabled in nocap, but still the login the CLI would use.
    let mut store = store_of(vec![account("a", ProviderKind::Claude, 80.0, reset), account("b", ProviderKind::Claude, 90.0, reset)]);
    store.accounts[0].enabled = false;
    let ready = |active| relay::check_target_dispatch_readiness(&claude_dashboard(&store, active), Provider::Claude);
    assert_eq!((ready(Some("a")), ready(Some("b"))), (err("target_not_ready"), Ok(())));
    let mut only = store_of(vec![account("a", ProviderKind::Claude, 80.0, reset)]);
    only.accounts[0].enabled = false;
    let alone = |active| relay::check_target_dispatch_readiness(&claude_dashboard(&only, active), Provider::Claude);
    assert_eq!((alone(Some("a")), alone(None)), (err("target_not_ready"), Ok(())), "no enabled account is no way around it");
    assert_eq!(check(0.0, 0.0, false, Some("b")), Ok(()));
    assert_eq!(check(0.0, 0.0, false, None), Ok(()), "no active login keeps the fallback");
}

// ============================================================================
// 4. Needs You retraction, signals, cwd and model hardening
// ============================================================================

#[tokio::test]
async fn disabling_deleting_or_expiring_retracts_pending_items_but_disabling_keeps_the_work() {
    let ws = TempWorkspace::new("retract");
    let repo = ws.git_repo();
    let host = healthy_host();
    let mgr = manager(&ws, &host, ws.cli("echo change > NEW.txt"));

    for how in ["disable", "delete", "expire"] {
        let mut req = create_req(&repo);
        req.permission_mode = BotPermissionMode::WorktreeWrite;
        let id = mgr.create_bot(req).await.unwrap().spec.id;
        let run = run_to_end(&mgr, &id).await;
        assert_eq!(run.outcome, BotRunOutcome::NeedsYou, "{}", run.summary);
        let item = run.needs_you_id.unwrap();
        assert_eq!(host.alerts().last(), Some(&item));
        assert_eq!((mgr.pending_needs_you_count_sync(), live_worktrees(&repo)), (1, 1));

        match how {
            "disable" => drop(mgr.update_bot(&id, disable()).await.unwrap()),
            "delete" => mgr.delete_bot(&id).await.unwrap(),
            _ => assert_eq!(mgr.expire_needs_you(Utc::now() + Duration::days(30)).await, 1),
        }
        assert_eq!(host.retracted().last(), Some(&item), "{how}");
        let kept_worktrees = usize::from(how == "disable");
        assert_eq!((mgr.pending_needs_you_count_sync(), live_worktrees(&repo)), (0, kept_worktrees), "{how}");
        let items = mgr.list_needs_you(true).await.items;
        let kept = items.iter().find(|i| i.id == item).map(|i| i.status);
        assert_eq!(kept, (how != "delete").then_some(NeedsYouStatus::Expired), "{how}");
        if how == "disable" {
            assert_eq!(mgr.expire_needs_you(Utc::now() + Duration::days(30)).await, 0);
            assert_eq!(live_worktrees(&repo), 1, "a switched-off bot's work is never aged out by the tick");
            mgr.delete_bot(&id).await.unwrap();
            assert_eq!(live_worktrees(&repo), 0);
        }
    }
    assert_eq!(host.retracted().len(), 3, "each item is retracted exactly once");
}

#[tokio::test]
async fn disabling_mid_run_keeps_the_work_unannounced_and_deleting_mid_run_is_refused() {
    let ws = TempWorkspace::new("mid-run");
    let repo = ws.git_repo();
    let (started, finish) = (ws.path().join("started"), ws.path().join("finish"));
    let host = healthy_host();
    let mgr = manager(
        &ws,
        &host,
        ws.cli(&format!(
            "echo change > NEW.txt\ntouch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.02; done",
            started.display(),
            finish.display()
        )),
    );
    let mut req = create_req(&repo);
    req.permission_mode = BotPermissionMode::WorktreeWrite;
    let id = mgr.create_bot(req).await.unwrap().spec.id;
    assert!(matches!(dispatch(&mgr, &id).await, DispatchRunOutcome::Started { .. }));
    let deadline = Instant::now() + StdDuration::from_secs(20);
    while !started.exists() {
        assert!(Instant::now() < deadline, "CLI must start");
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }

    assert!(matches!(mgr.delete_bot(&id).await, Err(BotError::Conflict(_))));
    mgr.update_bot(&id, disable()).await.unwrap();
    fs::write(&finish, "").unwrap();
    wait_idle(&mgr).await;

    assert!(host.alerts().is_empty() && mgr.list_needs_you(true).await.items.is_empty());
    let run = mgr.list_runs(&id, 1).await.unwrap().runs.remove(0);
    assert_eq!((run.outcome, run.needs_you_id), (BotRunOutcome::Cancelled, None));
    let kept = run.worktree_path.expect("the run says where its work is");
    assert!(Path::new(&kept).join("NEW.txt").exists());
    assert_eq!(mgr.get_bot(&id).await.unwrap().status, BotStatus::Paused);
    mgr.delete_bot(&id).await.unwrap();
    assert_eq!(live_worktrees(&repo), 0);
}

#[tokio::test]
async fn a_signal_killed_cli_is_a_named_permanent_failure() {
    let ws = TempWorkspace::new("cli-signal");
    let bot = bot_spec(&ws.dir("work"));
    for (sig, name) in [("TERM", "SIGTERM"), ("SEGV", "SIGSEGV"), ("KILL", "SIGKILL")] {
        let bins = ws.cli(&format!("kill -{sig} $$"));
        let (_tx, rx) = watch::channel(false);
        let req = run_request(bot.clone(), ProviderKind::Codex);
        let exec = execute_bot_run_with_proxy_token(req, &bins, rx, None).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Failed);
        assert_eq!(exec.record.exit_code, None);
        assert!(!exec.transient_failure, "{name}");
        assert!(exec.record.summary.contains(name), "{}", exec.record.summary);
    }

    // An ordinary non-zero exit stays retryable.
    let (_tx, rx) = watch::channel(false);
    let req = run_request(bot, ProviderKind::Codex);
    let exec = execute_bot_run_with_proxy_token(req, &ws.cli("exit 3"), rx, None).await;
    assert!(exec.transient_failure);
}

#[tokio::test]
async fn a_failed_worktree_inspection_reports_the_error_instead_of_inventing_changes() {
    let ws = TempWorkspace::new("git-signal");
    let repo = ws.git_repo();
    let killed_git = ws.script("git", "kill -TERM $$");
    let wt = harness::worktree::create_worktree(&repo, Some("inspect")).unwrap();
    let gitfile = capture_worktree_gitfile(Path::new(&wt.path));
    let changes = inspect_worktree_changes_with(Path::new(&wt.path), "HEAD", gitfile.as_deref(), |dir, args| {
        if args.first() == Some(&"status") {
            run_git_with_bin(&killed_git, dir, args)
        } else {
            Ok("0\n".into())
        }
    });
    assert_eq!(changes.inspection_error.as_deref(), Some("git status was killed by SIGTERM"));
    assert_eq!((changes.dirty_files, changes.has_changes(), changes.tampered), (0, false, false));
    harness::worktree::remove_worktree_force(&wt.path).unwrap();

    // End to end: git cannot read the index the CLI left behind.
    let host = healthy_host();
    let mgr = manager(
        &ws,
        &host,
        ws.cli("gitdir=$(sed -n 's/^gitdir: //p' .git)\nprintf corrupt > \"$gitdir/index\"\necho done"),
    );
    let mut req = create_req(&repo);
    req.permission_mode = BotPermissionMode::WorktreeWrite;
    let id = mgr.create_bot(req).await.unwrap().spec.id;
    let run = run_to_end(&mgr, &id).await;
    assert_eq!(run.outcome, BotRunOutcome::Failed);
    assert!(run.summary.contains("Worktree inspection failed: git status"), "{}", run.summary);
    assert_eq!((run.needs_you_id, run.diff_redacted), (None, None));
    assert!(host.alerts().is_empty() && mgr.list_needs_you(true).await.items.is_empty());
    assert_eq!(mgr.get_bot(&id).await.unwrap().backoff_until, None, "not transient");
}

/// Whether `pid` still exists, including as an unreaped zombie.
fn pid_exists(pid: i32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: signal 0 only checks for existence.
    unsafe { kill(pid, 0) == 0 }
}

#[tokio::test]
async fn recovery_reaps_git_children_and_discards_output_of_killed_ones() {
    let ws = TempWorkspace::new("recovery-git");
    let pid_file = ws.path().join("pid");
    for (body, expected) in [
        ("echo partial; kill -TERM $$", None),
        ("echo partial; exit 128", None),
        ("echo complete", Some("complete\n")),
        // Endless output is cut at the limit, on a line boundary, by killing git.
        ("while :; do echo line; done", Some("line\nline\nline\n")),
    ] {
        let git = ws.script("git", &format!("echo $$ > '{}'\n{body}", pid_file.display()));
        let cmd = tokio::process::Command::new(git);
        let run = recovery::collect_git_output(cmd, 17);
        let output = tokio::time::timeout(StdDuration::from_secs(20), run).await.expect("bounded");
        assert_eq!(output.as_deref(), expected, "{body}");
        let pid = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(!pid_exists(pid), "{body}: git must be reaped");
    }
}

#[test]
fn bot_cwd_rejects_credential_trees_and_bare_personal_folders() {
    let reject = |cwd: &str| validate_and_canonicalize_bot_cwd(cwd, None).unwrap_err();
    for cwd in [
        "~/.ssh",
        "~/.aws",
        "~/.gnupg/private-keys-v1.d",
        "~/.codex",
        "~/.codex/sessions",
        "~/.claude",
        "~/.claude/projects/x",
        "~/.gemini",
        "~/.kube",
        "~/.docker",
        "~/.config",
        "~/.config/gh",
        "~/Library",
        "~/Library/Caches/some-app",
        "~/project/../.codex",
        "~",
    ] {
        let err = reject(cwd);
        assert!(err.contains("credential folders"), "{cwd}: {err}");
    }
    for name in ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"] {
        for cwd in [format!("~/{name}"), format!("~/{name}/")] {
            let err = reject(&cwd);
            assert!(err.contains("top-level personal folder"), "{cwd}: {err}");
        }
        // Projects inside are fine; this one is only turned down because it does not exist.
        let inside = format!("~/{name}/nocap-missing-{}/my-repo", Uuid::new_v4());
        assert_eq!(reject(&inside), "bot cwd must be an existing directory");
    }

    let ws = TempWorkspace::new("cwd");
    let work = ws.dir("work");
    assert_eq!(validate_and_canonicalize_bot_cwd(&work, None), Ok(fs::canonicalize(&work).unwrap()));
    let data = ws.dir("data");
    assert!(validate_and_canonicalize_bot_cwd(&data, Some(Path::new(&data))).is_err());
}

#[tokio::test]
async fn bot_model_rejects_flags_and_control_characters_on_create_and_update() {
    let bad = ["-oProxyCommand=touch /tmp/x", "--dangerously-skip-permissions", "  -m", "gpt\n5", "gpt\u{7}5"];
    for model in bad {
        assert!(validate_bot_model(Some(model)).is_err(), "{model:?}");
    }
    assert_eq!(validate_bot_model(Some(" gpt-5.6 ")), Ok(Some("gpt-5.6".into())));
    assert_eq!(validate_bot_model(Some("  ")), Ok(None));
    assert_eq!(validate_bot_model(None), Ok(None));

    let ws = TempWorkspace::new("model");
    let host = healthy_host();
    let mgr = manager(&ws, &host, ws.cli("echo ok"));
    let mut req = create_req(&ws.dir("work"));
    req.model = Some("gpt-5.6".into());
    let id = mgr.create_bot(req.clone()).await.unwrap().spec.id;
    for model in bad {
        req.model = Some(model.into());
        assert!(matches!(mgr.create_bot(req.clone()).await, Err(BotError::Validation(_))), "{model:?}");
        let update = UpdateBotRequest { model: Some(Some(model.into())), ..Default::default() };
        assert!(matches!(mgr.update_bot(&id, update).await, Err(BotError::Validation(_))), "{model:?}");
    }
    assert_eq!(mgr.get_bot(&id).await.unwrap().spec.model.as_deref(), Some("gpt-5.6"));
}

#[tokio::test]
async fn agent_cli_previews_and_registers_the_same_schedule_through_the_local_router() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let ws = TempWorkspace::new("agent-registration");
    let mgr = Arc::new(BotManager::load(ws.path().join("data"), healthy_host()));
    let app = axum::Router::new().nest("/api/bots", bots::api::router(mgr.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let draft = serde_json::json!({
        "name": "Memo review", "cwd": ws.dir("work"), "prompt": "새 메모만 요약해줘.",
        "schedule": {"schedule": {"kind":"interval", "every_mins":15}, "catch_up_missed":false},
        "gate": {"max_runs_per_day":96}
    });
    for preview in [true, false] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_nocap"));
        command.env("NOCAP_BOTS_API_URL", &base).args(["bots", "create", "--json"]);
        if preview { command.arg("--dry-run"); }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(draft.to_string().as_bytes()).await.unwrap();
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(!reply.to_string().contains("새 메모만"));
        let list = mgr.list_bots().await;
        if preview {
            assert!(reply["admitted"].is_boolean());
            assert!(list.bots.is_empty());
        } else {
            assert_eq!(list.bots.len(), 1);
            let spec = &list.bots[0].spec;
            assert_eq!(reply["id"], spec.id);
            assert_eq!(spec.prompt, "새 메모만 요약해줘.");
            assert_eq!(spec.gate.max_runs_per_day, 96);
            assert_eq!(serde_json::json!(spec.schedule.schedule), draft["schedule"]["schedule"]);
            assert_eq!(spec.permission_mode, BotPermissionMode::ReadOnly);
        }
        assert_eq!(list.active_run_count, 0);
    }
    server.abort();
}
