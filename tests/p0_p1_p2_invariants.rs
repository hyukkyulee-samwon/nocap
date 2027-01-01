//! Cross-cutting P0, P1, and P2 security & invariant integration test suite.
//!
//! Offline, deterministic, synthetic fixtures only — never reads real user stores,
//! keychains, or live provider credentials.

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

use axum::{
    body::{Body, to_bytes},
    extract::{Request, ws::WebSocket},
    http::StatusCode,
};
use bots::{
    BotManager,
    gate::{GateContext, evaluate_gate},
    models::{
        ActiveHours, BotHost, BotPermissionMode, BotRunOutcome, BotRunTrigger, BotRuntimeState, BotSchedule,
        BotScheduleKind, BotSpec, BoxFuture, CreateBotRequest, DispatchRunOutcome, GateDenyReason, NeedsYouItem,
        QuotaGatePolicy, QuotaTriggerMode,
    },
    runner::{RunRequest, RunnerBins, build_cli_invocation, execute_bot_run},
    scheduler::{backoff_duration, compute_next_run, next_cron_after, parse_cron, plan_catch_up},
};
use chat_protocol::*;
use chrono::{DateTime, Duration, TimeZone, Timelike, Utc};
use harness::HarnessManager;
use models::{
    AccountRecord, AccountSource, ApiCreditAccountSummary, AutoRedeemBankedSettings, BankedResetCredit, BillingInfo,
    DashboardResponse, NewsSnapshot, NotificationSettings, PersistedStore, ProtectedCapacityPolicy, ProviderKind,
    QuotaWindow, Session5hMode,
};
use notifier::Notifier;
use remote::{AuthenticatedDevice, BridgeFuture, RemoteAuthStore, RemoteBridge, build_remote_router};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command as StdCommand,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration as StdDuration,
};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

const SYNTHETIC_ANTHROPIC_KEY: &str = "sk-ant-syntheticabcdefghijklmnopqrstuvwxyz012345";
const SYNTHETIC_OPENAI_KEY: &str = "sk-synthetic0123456789abcdefghijklmnop987654";
const SYNTHETIC_GITHUB_PAT: &str = "ghp_synthetic0123456789abcdefghijklmnopqrst";

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("nocap-inv-{prefix}-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn install_script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn install_fake_claude(&self, args_log: &Path) -> PathBuf {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *initialize*)\n      echo '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"c1\",\"response\":{{\"current_permission_mode\":\"default\"}}}}}}'\n      ;;\n  esac\ndone\n",
            args_log.display()
        );
        self.install_script("claude", &script)
    }

    fn harness_with_snapshots(&self, snaps: Vec<ThreadSnapshot>, claude_bin: Option<PathBuf>) -> HarnessManager {
        let persist = self.0.join("harness-threads.json");
        fs::write(&persist, json!({"version": 1, "threads": snaps}).to_string()).unwrap();
        let claude = claude_bin.unwrap_or_else(|| self.0.join("claude"));
        let mgr = HarnessManager::with_binaries(self.0.join("codex"), claude, self.0.join("agy"))
            .with_workspace_home(self.0.clone())
            .with_persistence(persist);
        mgr.set_rpc_timeout(StdDuration::from_secs(30));
        mgr
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn synthetic_account(
    id: &str,
    provider: ProviderKind,
    plan: &str,
    windows: Vec<QuotaWindow>,
    synced_at: Option<DateTime<Utc>>,
) -> AccountRecord {
    AccountRecord {
        id: id.into(),
        provider,
        source: AccountSource::OAuth,
        label: format!("{id}@fixture.invalid"),
        email: None,
        plan: Some(plan.into()),
        native_app_note: None,
        preferred_browser: None,
        task_tags: vec!["coding".into()],
        billing: BillingInfo::default(),
        manual_banked_resets: vec![],
        api_banked_resets: vec![],
        windows,
        extra_credits_balance: None,
        profile_stats: None,
        last_synced_at: synced_at,
        last_error: None,
        enabled: true,
        credentials: None,
        claimed_perks: vec![],
    }
}

fn weekly_window(remaining_pct: f64, resets_at: DateTime<Utc>) -> QuotaWindow {
    QuotaWindow {
        id: "seven_day".into(),
        label: "Weekly (7d)".into(),
        remaining_percent: Some(remaining_pct),
        used_percent: Some((100.0 - remaining_pct).clamp(0.0, 100.0)),
        window_seconds: Some(604_800),
        resets_at: Some(resets_at),
        extra_note: None,
    }
}

fn session_5h_window(remaining_pct: f64, resets_at: DateTime<Utc>) -> QuotaWindow {
    QuotaWindow {
        id: "five_hour".into(),
        label: "Session (5h)".into(),
        remaining_percent: Some(remaining_pct),
        used_percent: Some((100.0 - remaining_pct).clamp(0.0, 100.0)),
        window_seconds: Some(18_000),
        resets_at: Some(resets_at),
        extra_note: None,
    }
}

fn banked_credit(id: &str, source: &str, expires_at: DateTime<Utc>) -> BankedResetCredit {
    BankedResetCredit {
        id: id.into(),
        label: format!("Reset {id}"),
        expires_at: Some(expires_at),
        source: source.into(),
        grant_id: (source == "claude_api").then(|| format!("grant-{id}")),
        usable_now: Some(true),
        use_requires_limit: Some(false),
        effective_expires_at: None,
        cutoff_by_subscription: None,
        survival_policy: None,
        clears: vec![],
    }
}

fn base_snapshot(id: &str, provider: Provider, shared: bool, cwd: Option<String>) -> ThreadSnapshot {
    let thread = HarnessThreadSummary {
        thread_id: id.into(),
        native_resume_id: Some(format!("native-{id}")),
        provider,
        title: format!("Synthetic thread {id}"),
        cwd,
        status: ThreadRunStatus::Idle,
        active_turn_id: None,
        settings: ProviderSettings::default_for(provider),
        pending_approval_count: 0,
        epoch: "ep-fixture".into(),
        last_seq: 4,
        last_completed_seq: None, last_completed_turn_id: None,
        updated_at: "2026-12-19T12:00:00Z".into(),
        model: None,
        last_error: None,
        remote_shared: shared,
        api_credit_route: None,
        parent_thread_id: None,
        interrupted_reason: None,
        native_synced_at: None,
        native_synced_message_count: None,
        detached_from_native: false,
        cli_sessions: vec![], checkout_root: None,
    };
    ThreadSnapshot {
        epoch: thread.epoch.clone(),
        thread,
        items: vec![],
        pending_approvals: vec![],
        latest_diff: None,
        latest_plan: vec![],
        token_usage: None,
        rate_limit: None, account_switched: false,
        seq: 4,
    }
}

fn chat_msg(id: &str, role: ChatRole, turn_id: Option<&str>, text: &str) -> ChatItem {
    ChatItem {
        id: id.into(),
        role,
        kind: ChatItemKind::Message,
        text: text.into(),
        turn_id: turn_id.map(str::to_owned),
        title: None,
        status: Some("completed".into()),
        tool_name: None,
        command: None,
        cwd: None,
        diff: None,
        parent_tool_use_id: None,
        plan_steps: vec![],
        metadata: Value::Null,
        timestamp: "2026-12-19T12:00:00Z".into(),
    }
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = StdCommand::new("/usr/bin/git")
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args)
        .output()
        .expect("git invocation");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn base_bot_spec(cwd: &str) -> BotSpec {
    BotSpec {
        id: "bot-inv-1".into(),
        name: "Invariant Watch".into(),
        description: Some("Synthetic invariant test bot".into()),
        template_id: None,
        enabled: true,
        provider: Some(ProviderKind::Codex),
        account_id: None,
        model: None,
        cwd: cwd.into(),
        prompt: "Check build health and summarize failures.".into(),
        permission_mode: BotPermissionMode::ReadOnly,
        schedule: BotSchedule {
            schedule: BotScheduleKind::Cron {
                expr: "0 * * * *".into(),
            },
            active_hours: None,
            timezone: "UTC".into(),
            catch_up_missed: true,
        },
        gate: QuotaGatePolicy::default(),
        timeout_secs: 60,
        max_output_bytes: 8_192,
        notify_on_success: false,
        notify_on_needs_you: true,
        created_at: Utc.with_ymd_and_hms(2026, 12, 19, 0, 0, 0).unwrap(),
        updated_at: Utc.with_ymd_and_hms(2026, 12, 19, 0, 0, 0).unwrap(),
    }
}

struct MockBotHost {
    store: Arc<PersistedStore>,
    api_credits: Vec<ApiCreditAccountSummary>,
}

impl BotHost for MockBotHost {
    fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>> {
        let store = Arc::clone(&self.store);
        Box::pin(async move { store })
    }

    fn news_snapshot(&self) -> BoxFuture<'_, NewsSnapshot> {
        Box::pin(async { NewsSnapshot::default() })
    }

    fn api_credit_summaries(&self, _now: DateTime<Utc>) -> BoxFuture<'_, Vec<ApiCreditAccountSummary>> {
        let credits = self.api_credits.clone();
        Box::pin(async move { credits })
    }

    fn notify_bot_event(&self, _provider: Option<ProviderKind>, _title: &str, _body: &str, _action: &str) {}

    fn notify_needs_you(&self, _item: &NeedsYouItem) {}
}

// ============================================================================
// P0a — Relay Backend Guardrails
// ============================================================================

#[tokio::test]
async fn p0a_relay_execute_rejects_missing_blank_expired_and_mismatched_preview_id() {
    let ws = TempWorkspace::new("p0a-preview");
    let args_log = ws.path().join("claude-args.log");
    let claude = ws.install_fake_claude(&args_log);

    let mut snap = base_snapshot("src-codex", Provider::Codex, false, None);
    snap.items.push(chat_msg("u1", ChatRole::User, Some("t1"), "Refactor parser"));
    snap.items.push(chat_msg("a1", ChatRole::Assistant, Some("t1"), "Updated parser"));
    let harness = ws.harness_with_snapshots(vec![snap], Some(claude));
    let dash = advisor::build_dashboard(&PersistedStore::default(), NewsSnapshot::default(), "en");

    let base_exec = |preview_id: Option<String>| RemoteRelayExecuteReq {
        source_thread_id: Some("src-codex".into()),
        source_provider: Some(Provider::Codex),
        source_session_id: None,
        target_provider: Provider::Claude,
        cwd: None,
        included_section_ids: vec!["objective".into()],
        custom_prompt: None,
        create_worktree: false,
        preserve_remote_shared: None,
        preview_id,
    };

    // Missing preview_id -> preview_required
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &base_exec(None), false)
            .await
            .unwrap_err(),
        "preview_required"
    );

    // Whitespace-only preview_id -> preview_required
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &base_exec(Some("   ".into())), false)
            .await
            .unwrap_err(),
        "preview_required"
    );

    // Unknown/expired preview_id -> preview_expired
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &base_exec(Some("expired-id-000".into())), false)
            .await
            .unwrap_err(),
        "preview_expired"
    );

    // Real preview, then mismatched source_thread_id and mismatched source_provider -> preview_mismatch
    let preview = relay::build_relay_preview(
        &harness,
        &dash,
        &RemoteRelayPreviewReq {
            source_thread_id: Some("src-codex".into()),
            source_provider: None,
            source_session_id: None,
            target_provider: Some(Provider::Claude),
        },
        false,
    )
    .await
    .unwrap();
    let pid = preview.preview_id.expect("cached preview_id");

    let mut wrong_thread = base_exec(Some(pid.clone()));
    wrong_thread.source_thread_id = Some("other-thread".into());
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &wrong_thread, false)
            .await
            .unwrap_err(),
        "preview_mismatch"
    );

    let mut wrong_provider = base_exec(Some(pid.clone()));
    wrong_provider.source_provider = Some(Provider::Antigravity);
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &wrong_provider, false)
            .await
            .unwrap_err(),
        "preview_mismatch"
    );

    let mut same_provider = base_exec(Some(pid));
    same_provider.target_provider = Provider::Codex;
    assert_eq!(
        relay::execute_relay_handoff(&harness, &dash, &same_provider, false)
            .await
            .unwrap_err(),
        "same_provider"
    );

    // None of the rejected calls spawned the target CLI
    assert!(!args_log.exists(), "rejected relay execute must never spawn target CLI");
    harness.shutdown().await;
}

#[tokio::test]
async fn p0a_relay_execute_blocks_protected_capacity_and_banked_reset_and_allows_ready_alternative() {
    let ws = TempWorkspace::new("p0a-readiness");
    let args_log = ws.path().join("claude-args.log");
    let claude = ws.install_fake_claude(&args_log);

    let mut snap = base_snapshot("src-codex-2", Provider::Codex, false, None);
    snap.items.push(chat_msg("u1", ChatRole::User, Some("t1"), "Investigate build"));
    let harness = ws.harness_with_snapshots(vec![snap], Some(claude));

    let now = Utc::now();
    let preview_req = RemoteRelayPreviewReq {
        source_thread_id: Some("src-codex-2".into()),
        source_provider: None,
        source_session_id: None,
        target_provider: Some(Provider::Claude),
    };

    // Case A: Target provider under Protected Capacity with no alternative -> target_protected_capacity
    let protected_store = PersistedStore {
        accounts: vec![synthetic_account(
            "claude-protected",
            ProviderKind::Claude,
            "Max 5x",
            vec![weekly_window(20.0, now + Duration::days(3))],
            Some(now),
        )],
        protected_capacity: vec![ProtectedCapacityPolicy {
            provider: ProviderKind::Claude,
            protected_pct: 30.0,
            protected_until: Some(now + Duration::hours(12)),
            note: Some("Reserve for release".into()),
        }],
        ..Default::default()
    };
    let protected_dash: DashboardResponse = advisor::build_dashboard(&protected_store, NewsSnapshot::default(), "en");
    let p_a = relay::build_relay_preview(&harness, &protected_dash, &preview_req, false)
        .await
        .unwrap();
    let exec_a = RemoteRelayExecuteReq {
        source_thread_id: Some("src-codex-2".into()),
        source_provider: Some(Provider::Codex),
        source_session_id: None,
        target_provider: Provider::Claude,
        cwd: None,
        included_section_ids: vec!["objective".into()],
        custom_prompt: None,
        create_worktree: false,
        preserve_remote_shared: None,
        preview_id: p_a.preview_id,
    };
    assert_eq!(
        relay::execute_relay_handoff(&harness, &protected_dash, &exec_a, false)
            .await
            .unwrap_err(),
        "target_protected_capacity"
    );

    // Case B: Target provider at 0% with expiring Banked Reset and no ready alternative -> target_banked_reset_required
    let mut banked_acc = synthetic_account(
        "claude-banked",
        ProviderKind::Claude,
        "Max 5x",
        vec![weekly_window(0.0, now + Duration::days(4))],
        Some(now),
    );
    banked_acc
        .manual_banked_resets
        .push(banked_credit("br-1", "manual", now + Duration::hours(3)));
    let banked_store = PersistedStore {
        accounts: vec![banked_acc.clone()],
        ..Default::default()
    };
    let banked_dash = advisor::build_dashboard(&banked_store, NewsSnapshot::default(), "en");
    let p_b = relay::build_relay_preview(&harness, &banked_dash, &preview_req, false)
        .await
        .unwrap();
    let exec_b = RemoteRelayExecuteReq {
        preview_id: p_b.preview_id,
        ..exec_a.clone()
    };
    assert_eq!(
        relay::execute_relay_handoff(&harness, &banked_dash, &exec_b, false)
            .await
            .unwrap_err(),
        "target_banked_reset_required"
    );
    assert!(!args_log.exists(), "blocked relay readiness must not launch target CLI");

    // Case C: Same blocked primary account PLUS a ready alternative Claude account -> succeeds!
    let alt_ready = synthetic_account(
        "claude-ready-alt",
        ProviderKind::Claude,
        "Max 5x",
        vec![weekly_window(85.0, now + Duration::days(5))],
        Some(now),
    );
    let alt_store = PersistedStore {
        accounts: vec![banked_acc, alt_ready],
        ..Default::default()
    };
    let alt_dash = advisor::build_dashboard(&alt_store, NewsSnapshot::default(), "en");
    let p_c = relay::build_relay_preview(&harness, &alt_dash, &preview_req, false)
        .await
        .unwrap();
    let exec_c = RemoteRelayExecuteReq {
        preview_id: p_c.preview_id,
        ..exec_a
    };
    let reply = relay::execute_relay_handoff(&harness, &alt_dash, &exec_c, false)
        .await
        .expect("ready alternative account must allow relay execute");
    assert!(reply.ok);
    assert_eq!(reply.target_provider, Provider::Claude);
    assert!(reply.thread_id.is_some());

    harness.shutdown().await;
}

// ============================================================================
// P0b — Manual Banked-Reset Expiry Alerts (60m / 15m / 5m / 1m + Dedup)
// ============================================================================

#[test]
fn p0b_manual_banked_reset_expiry_alerts_fire_at_60m_15m_5m_1m_and_deduplicate() {
    let base = Utc.with_ymd_and_hms(2026, 12, 19, 6, 0, 0).unwrap();
    let exp = base + Duration::minutes(90);

    let mut codex = synthetic_account(
        "codex-manual-exp",
        ProviderKind::Codex,
        "Pro 200",
        vec![weekly_window(35.0, base + Duration::days(5))],
        Some(base),
    );
    codex.api_banked_resets.push(banked_credit("cdx-br-1", "codex_api", exp));

    let mut claude = synthetic_account(
        "claude-manual-exp",
        ProviderKind::Claude,
        "Max 5x",
        vec![weekly_window(40.0, base + Duration::days(4))],
        Some(base),
    );
    claude
        .manual_banked_resets
        .push(banked_credit("cld-br-1", "manual", exp));

    let settings = NotificationSettings::default();
    let auto_off = AutoRedeemBankedSettings {
        enabled: false,
        lead_minutes: 3,
        claude: true,
        codex: true,
    };
    let finalized = HashSet::new();
    let notifier = Notifier::new();
    let accounts = [codex.clone(), claude.clone()];

    for (mins_before, expected_tok, expect_urgent) in [
        (60i64, "1시간 뒤 만료", false),
        (15, "15분 뒤 만료", true),
        (5, "5분 뒤 만료", true),
        (1, "1분 뒤 만료", true),
    ] {
        let eval_at = exp - Duration::minutes(mins_before);
        let (fired, _) = notifier.evaluate_reset_timers_at(&accounts, &[], &auto_off, &finalized, &settings, eval_at);
        assert_eq!(
            fired.len(),
            2,
            "expected 2 manual expiry alerts (Codex + Claude) at -{mins_before}m, got {fired:?}"
        );
        for (title, body) in &fired {
            assert!(title.contains(expected_tok), "missing `{expected_tok}` in `{title}`");
            assert!(body.contains("자동 사용이 꺼져"), "missing manual hint in `{body}`");
            if expect_urgent {
                assert!(title.starts_with("🚨 ") && title.ends_with('!'), "expected urgent marker on `{title}`");
            } else {
                assert!(title.starts_with("⏰ "), "expected clock marker on `{title}`");
            }
        }

        // Exact re-evaluation must deduplicate (0 alerts)
        let (dup_exact, _) =
            notifier.evaluate_reset_timers_at(&accounts, &[], &auto_off, &finalized, &settings, eval_at);
        assert!(dup_exact.is_empty(), "exact re-eval at -{mins_before}m must dedup");

        // Jittered re-evaluation (+10s) must also deduplicate
        let (dup_jitter, _) = notifier.evaluate_reset_timers_at(
            &accounts,
            &[],
            &auto_off,
            &finalized,
            &settings,
            eval_at + Duration::seconds(10),
        );
        assert!(dup_jitter.is_empty(), "jittered re-eval at -{mins_before}m must dedup");
    }
}

// ============================================================================
// P1 — Manual 1-Click Interrupted Session Recovery
// ============================================================================

#[tokio::test]
async fn p1_interrupted_threads_never_auto_replay_and_clear_stale_approvals_on_restart() {
    let ws = TempWorkspace::new("p1-no-autoreplay");
    let spy_log = ws.path().join("spy-spawn.log");
    let spy_script = format!("#!/bin/sh\necho SPAWNED \"$*\" >> \"{}\"\nexit 0\n", spy_log.display());
    let claude = ws.install_script("claude", &spy_script);

    let mut snap = base_snapshot("t-crashed", Provider::Claude, true, None);
    snap.thread.status = ThreadRunStatus::NeedsApproval;
    snap.thread.active_turn_id = Some("turn-before-crash".into());
    snap.thread.pending_approval_count = 1;
    snap.pending_approvals.push(serde_json::from_value(json!({
        "approval_id": "stale-appr-1",
        "thread_id": "t-crashed",
        "provider": "claude",
        "kind": "command_execution",
        "title": "Run rm -rf",
        "command": "echo stale",
        "revision": 1,
        "created_at": "2026-12-19T11:55:00Z"
    })).unwrap());
    let mut running_item = chat_msg("item-running", ChatRole::Assistant, Some("turn-before-crash"), "Working...");
    running_item.status = Some("in_progress".into());
    snap.items.push(chat_msg("item-u", ChatRole::User, Some("turn-before-crash"), "Finish migration"));
    snap.items.push(running_item);

    // Simulate daemon restart by loading persisted active snapshot into a fresh HarnessManager
    let harness = ws.harness_with_snapshots(vec![snap], Some(claude));
    tokio::time::sleep(StdDuration::from_millis(60)).await;

    // HARD INVARIANT: Restart MUST NOT auto-replay or spawn any provider CLI
    assert!(
        !spy_log.exists(),
        "interrupted thread must NEVER auto-replay or spawn CLI on restart"
    );

    let restored = harness.get_snapshot("t-crashed").expect("restored snapshot");
    assert_eq!(restored.thread.status, ThreadRunStatus::Idle);
    assert_eq!(restored.thread.active_turn_id, None);
    assert_eq!(
        restored.thread.interrupted_reason.as_deref(),
        Some("interrupted_by_restart")
    );
    assert_eq!(restored.thread.pending_approval_count, 0);
    assert!(
        restored.pending_approvals.is_empty(),
        "stale approvals must be cleared and never restored"
    );
    assert_eq!(
        restored.items.last().and_then(|i| i.status.as_deref()),
        Some("interrupted")
    );

    harness.shutdown().await;
}

#[test]
fn p1_ordered_thread_state_tracks_transport_closed_and_clears_on_turn_started() {
    let snap = base_snapshot("t-transport", Provider::Codex, false, None);
    let mut ordered = OrderedThreadState::from_snapshot(snap);

    ordered.apply_event(HarnessEvent {
        v: PROTOCOL_VERSION,
        thread_id: "t-transport".into(),
        epoch: "ep-fixture".into(),
        seq: 5,
        provider: Provider::Codex,
        turn_id: Some("turn-1".into()),
        item_id: None,
        timestamp: "2026-12-19T12:01:00Z".into(),
        payload: HarnessEventPayload::TurnStarted {
            turn_id: "turn-1".into(),
            model: None,
        },
    });
    assert_eq!(ordered.snapshot.thread.interrupted_reason, None);

    ordered.apply_event(HarnessEvent {
        v: PROTOCOL_VERSION,
        thread_id: "t-transport".into(),
        epoch: "ep-fixture".into(),
        seq: 6,
        provider: Provider::Codex,
        turn_id: Some("turn-1".into()),
        item_id: None,
        timestamp: "2026-12-19T12:02:00Z".into(),
        payload: HarnessEventPayload::TurnCompleted {
            turn_id: "turn-1".into(),
            status: "failed".into(),
            error: Some("transport_closed".into()),
        },
    });
    assert_eq!(
        ordered.snapshot.thread.interrupted_reason.as_deref(),
        Some("transport_closed")
    );

    // Explicit next turn clears interrupted_reason
    ordered.apply_event(HarnessEvent {
        v: PROTOCOL_VERSION,
        thread_id: "t-transport".into(),
        epoch: "ep-fixture".into(),
        seq: 7,
        provider: Provider::Codex,
        turn_id: Some("turn-2".into()),
        item_id: None,
        timestamp: "2026-12-19T12:03:00Z".into(),
        payload: HarnessEventPayload::TurnStarted {
            turn_id: "turn-2".into(),
            model: None,
        },
    });
    assert_eq!(ordered.snapshot.thread.interrupted_reason, None);
}

#[tokio::test]
async fn p1_recovery_inspection_redacts_secrets_and_bounds_git_output() {
    let ws = TempWorkspace::new("p1-inspect");
    let repo = ws.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("tracked.txt"), "baseline\n").unwrap();
    run_git(&repo, &["add", "tracked.txt"]);
    run_git(&repo, &["commit", "-m", "init"]);

    // Create >48 dirty tracked/untracked files to verify status line bound (<= 48)
    for i in 0..60 {
        fs::write(repo.join(format!("file_{i:02}.txt")), format!("content {i}\n")).unwrap();
    }
    // Create a large diff across many tracked files to exercise bounded git diff --stat (<= 4 KiB)
    for i in 0..80 {
        fs::write(
            repo.join(format!("long_module_path_segment_for_diff_stat_bounding_{i:02}.rs")),
            "fn a() {}\n",
        )
        .unwrap();
    }
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "add tracked files"]);
    for i in 0..80 {
        fs::write(
            repo.join(format!("long_module_path_segment_for_diff_stat_bounding_{i:02}.rs")),
            "fn a() { let x = 1; }\nfn b() { let y = 2; }\n",
        )
        .unwrap();
    }

    // Create sensitive files that MUST be excluded from git status/diff
    fs::write(repo.join(".env"), format!("API_KEY={SYNTHETIC_OPENAI_KEY}\n")).unwrap();
    fs::write(repo.join(".env.local"), "SECRET=1\n").unwrap();
    fs::write(repo.join("cert.pem"), "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----\n").unwrap();
    fs::write(repo.join("tls.key"), "private\n").unwrap();
    for hidden in [".codex", ".claude", ".gemini"] {
        fs::create_dir_all(repo.join(hidden)).unwrap();
        fs::write(repo.join(hidden).join("credentials.json"), "{\"token\":\"secret\"}\n").unwrap();
    }

    let mut snap = base_snapshot(
        "t-secret",
        Provider::Claude,
        true,
        Some(repo.display().to_string()),
    );
    snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
    let noisy_prompt = format!(
        "Debug auth failure with {SYNTHETIC_ANTHROPIC_KEY} and {SYNTHETIC_OPENAI_KEY} for owner@example.com \
         -----BEGIN RSA PRIVATE KEY-----\nMIIE_SYNTHETIC_KEY_DATA\n-----END RSA PRIVATE KEY----- {}",
        "x".repeat(900)
    );
    snap.items.push(chat_msg("u1", ChatRole::User, Some("turn-9"), &noisy_prompt));

    let harness = ws.harness_with_snapshots(vec![snap], None);
    let ctx = recovery::build_recovery_context(&harness, "t-secret")
        .await
        .expect("recovery context");

    assert_eq!(ctx.thread_id, "t-secret");
    assert_eq!(ctx.reason, "interrupted_by_restart");
    assert!(ctx.stale_approvals_cleared);
    assert!(ctx.can_resume_native);

    let prompt_preview = ctx.last_prompt_preview.as_deref().expect("prompt preview");
    assert!(
        prompt_preview.chars().count() <= 601,
        "last_prompt_preview must be bounded <= 600 chars"
    );

    let wire = serde_json::to_string(&ctx).unwrap();
    for forbidden in [
        SYNTHETIC_ANTHROPIC_KEY,
        SYNTHETIC_OPENAI_KEY,
        "MIIE_SYNTHETIC_KEY_DATA",
        "owner@example.com",
        ".env",
        "cert.pem",
        "tls.key",
        ".codex",
        ".claude",
        ".gemini",
    ] {
        assert!(
            !wire.contains(forbidden),
            "recovery context leaked forbidden token `{forbidden}` in wire payload"
        );
    }

    let workspace = ctx.workspace.expect("git workspace inspected");
    assert_eq!(workspace.git_branch.as_deref(), Some("main"));
    assert!(workspace.git_revision.is_some());
    assert!(
        workspace.git_status_short.len() <= 48,
        "git_status_short must be bounded to <= 48 lines, got {}",
        workspace.git_status_short.len()
    );
    assert!(workspace.dirty_files >= 80);
    if let Some(diff_stat) = workspace.git_diff_stat.as_deref() {
        assert!(
            diff_stat.len() <= 4096 + 4,
            "git_diff_stat must be bounded to <= 4 KiB, got {} bytes",
            diff_stat.len()
        );
    }

    harness.shutdown().await;
}

struct RecoveryScopeSpyBridge {
    recovery_gets: AtomicUsize,
    recover_posts: AtomicUsize,
    dismiss_posts: AtomicUsize,
}

impl Default for RecoveryScopeSpyBridge {
    fn default() -> Self {
        Self {
            recovery_gets: AtomicUsize::new(0),
            recover_posts: AtomicUsize::new(0),
            dismiss_posts: AtomicUsize::new(0),
        }
    }
}

impl RemoteBridge for RecoveryScopeSpyBridge {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async { vec![] })
    }
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async { vec![] })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async { vec![] })
    }
    fn get_snapshot(&self, _: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async { None })
    }
    fn create_thread(
        &self,
        _: AuthenticatedDevice,
        _: Provider,
        _: Option<String>,
        _: Option<String>,
        _: Option<ProviderSettings>,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn send_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: Option<ProviderSettings>,
        _: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn steer_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn interrupt_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn resolve_approval(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn handle_ws(
        &self,
        _: WebSocket,
        _: AuthenticatedDevice,
        _: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async {})
    }
    fn thread_recovery(&self, thread_id: String) -> BridgeFuture<'_, Result<ThreadRecoveryContext, String>> {
        self.recovery_gets.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(ThreadRecoveryContext {
                thread_id,
                provider: Provider::Claude,
                reason: "interrupted_by_restart".into(),
                interrupted_at: "2026-12-19T12:00:00Z".into(),
                last_prompt_preview: Some("Continue work".into()),
                last_turn_id: Some("turn-1".into()),
                native_resume_id: Some("native-1".into()),
                cwd: None,
                workspace: None,
                suggested_resume_prompt: recovery::SUGGESTED_RESUME_PROMPT.into(),
                stale_approvals_cleared: true,
                can_resume_native: true,
            })
        })
    }
    fn recover_thread(
        &self,
        _: AuthenticatedDevice,
        thread_id: String,
        _: ThreadRecoverReq,
    ) -> BridgeFuture<'_, Result<ThreadRecoverReply, String>> {
        self.recover_posts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(ThreadRecoverReply {
                ok: true,
                thread_id,
                turn_id: Some("turn-recovered".into()),
                message: None,
            })
        })
    }
    fn dismiss_thread_recovery(
        &self,
        _: AuthenticatedDevice,
        thread_id: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        self.dismiss_posts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(base_snapshot(&thread_id, Provider::Claude, true, None).thread) })
    }
}

async fn send_router_request(
    router: axum::Router,
    method: &str,
    path: &str,
    bearer: &str,
    body: Value,
) -> (StatusCode, Value) {
    async fn dispatch<S: axum::ServiceExt<Request>>(mut service: S, req: Request) -> S::Response
    where
        S::Error: std::fmt::Debug,
    {
        service.call(req).await.unwrap()
    }
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {bearer}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = dispatch(router, req).await;
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 65_536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn p1_recovery_rejects_turn_active_empty_command_id_and_view_only_remote_scope() {
    let ws = TempWorkspace::new("p1-rejects");
    let args_log = ws.path().join("claude-args.log");
    let claude = ws.install_fake_claude(&args_log);

    let mut interrupted = base_snapshot("t-int", Provider::Claude, true, None);
    interrupted.thread.interrupted_reason = Some("interrupted_by_restart".into());

    let healthy = base_snapshot("t-idle", Provider::Claude, true, None);

    let mut running = base_snapshot("t-active", Provider::Claude, true, None);
    running.thread.interrupted_reason = Some("interrupted_by_restart".into());

    let harness = ws.harness_with_snapshots(vec![interrupted, healthy, running], Some(claude));

    // Empty / whitespace command_id -> command_id_required
    assert_eq!(
        recovery::recover_thread(
            &harness,
            "t-int",
            &ThreadRecoverReq {
                prompt: None,
                command_id: "   ".into(),
            },
        )
        .await
        .unwrap_err(),
        "command_id_required"
    );

    // Non-interrupted thread -> not_interrupted
    assert_eq!(
        recovery::build_recovery_context(&harness, "t-idle").await.unwrap_err(),
        "not_interrupted"
    );
    assert_eq!(
        recovery::recover_thread(
            &harness,
            "t-idle",
            &ThreadRecoverReq {
                prompt: None,
                command_id: "cmd-idle".into(),
            },
        )
        .await
        .unwrap_err(),
        "not_interrupted"
    );

    // Active turn -> turn_active
    harness.publish_event(
        "t-active",
        Some("turn-live"),
        HarnessEventPayload::TurnStarted {
            turn_id: "turn-live".into(),
            model: None,
        },
    );
    assert_eq!(
        recovery::recover_thread(
            &harness,
            "t-active",
            &ThreadRecoverReq {
                prompt: None,
                command_id: "cmd-active".into(),
            },
        )
        .await
        .unwrap_err(),
        "turn_active"
    );

    // Direct View-only remote harness scope -> permission_denied
    let view_only_harness = harness.with_remote_scope(false, false);
    assert_eq!(
        recovery::recover_thread(
            &view_only_harness,
            "t-int",
            &ThreadRecoverReq {
                prompt: None,
                command_id: "cmd-view-only".into(),
            },
        )
        .await
        .unwrap_err(),
        "permission_denied"
    );
    assert_eq!(
        recovery::dismiss_recovery(&view_only_harness, "t-int").unwrap_err(),
        "permission_denied"
    );

    // Full remote HTTP gateway router with View-only device token (allow_write=false, allow_approvals=false)
    let auth = RemoteAuthStore::new();
    let invite_view = auth.create_invite("https://fixture.invalid", 60, false, false);
    let view_token = auth
        .redeem_invite(&invite_view.code, "View-Only Phone")
        .unwrap()
        .bearer_token;
    let invite_write = auth.create_invite("https://fixture.invalid", 60, true, false);
    let write_token = auth
        .redeem_invite(&invite_write.code, "Chat Phone")
        .unwrap()
        .bearer_token;

    let bridge = Arc::new(RecoveryScopeSpyBridge::default());
    let app = build_remote_router(auth, bridge.clone());

    // View-only CAN inspect recovery context (read-only)
    let (st_get, _) = send_router_request(
        app.clone(),
        "GET",
        "/api/remote/threads/t-int/recovery",
        &view_token,
        Value::Null,
    )
    .await;
    assert_eq!(st_get, StatusCode::OK);
    assert_eq!(bridge.recovery_gets.load(Ordering::SeqCst), 1);

    // View-only MUST be rejected with 403 on recover and dismiss without touching bridge
    let (st_rec, _) = send_router_request(
        app.clone(),
        "POST",
        "/api/remote/threads/t-int/recover",
        &view_token,
        json!({"command_id": "cmd-1"}),
    )
    .await;
    assert_eq!(st_rec, StatusCode::FORBIDDEN);
    let (st_dis, _) = send_router_request(
        app.clone(),
        "POST",
        "/api/remote/threads/t-int/recovery/dismiss",
        &view_token,
        json!({}),
    )
    .await;
    assert_eq!(st_dis, StatusCode::FORBIDDEN);
    assert_eq!(bridge.recover_posts.load(Ordering::SeqCst), 0);
    assert_eq!(bridge.dismiss_posts.load(Ordering::SeqCst), 0);

    // Write-scoped device succeeds on recover and dismiss
    let (st_rec_ok, _) = send_router_request(
        app.clone(),
        "POST",
        "/api/remote/threads/t-int/recover",
        &write_token,
        json!({"command_id": "cmd-2"}),
    )
    .await;
    assert_eq!(st_rec_ok, StatusCode::OK);
    let (st_dis_ok, _) = send_router_request(
        app,
        "POST",
        "/api/remote/threads/t-int/recovery/dismiss",
        &write_token,
        json!({}),
    )
    .await;
    assert_eq!(st_dis_ok, StatusCode::OK);
    assert_eq!(bridge.recover_posts.load(Ordering::SeqCst), 1);
    assert_eq!(bridge.dismiss_posts.load(Ordering::SeqCst), 1);

    harness.shutdown().await;
}

#[tokio::test]
async fn p1_explicit_user_confirmed_recover_dispatches_same_thread_and_clears_interrupted_reason() {
    let ws = TempWorkspace::new("p1-recover-ok");
    let args_log = ws.path().join("claude-args.log");
    let claude = ws.install_fake_claude(&args_log);

    let mut snap = base_snapshot("t-resume", Provider::Claude, true, None);
    snap.thread.native_resume_id = Some("native-session-42".into());
    snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
    snap.thread.last_error = Some("interrupted_by_restart".into());

    let mut dismissable = base_snapshot("t-dismiss", Provider::Claude, true, None);
    dismissable.thread.interrupted_reason = Some("transport_closed".into());
    dismissable.thread.last_error = Some("transport_closed".into());

    let harness = ws.harness_with_snapshots(vec![snap, dismissable], Some(claude));

    // Dismiss clears interrupted_reason without spawning CLI
    let dismissed = recovery::dismiss_recovery(&harness, "t-dismiss").expect("dismiss succeeds");
    assert_eq!(dismissed.interrupted_reason, None);
    assert_eq!(dismissed.last_error, None);
    assert!(!args_log.exists(), "dismiss must never spawn provider CLI");

    // Explicit user-confirmed recover dispatches on the exact same thread & native_resume_id
    let reply = recovery::recover_thread(
        &harness,
        "t-resume",
        &ThreadRecoverReq {
            prompt: None,
            command_id: "cmd-confirm-recover-1".into(),
        },
    )
    .await
    .expect("explicit recovery must succeed");

    assert!(reply.ok);
    assert_eq!(reply.thread_id, "t-resume");
    assert!(reply.turn_id.is_some());

    let after = harness.get_snapshot("t-resume").expect("thread still exists");
    assert_eq!(after.thread.interrupted_reason, None);
    assert_eq!(after.thread.last_error, None);
    assert_eq!(after.thread.native_resume_id.as_deref(), Some("native-session-42"));

    let args = fs::read_to_string(&args_log).expect("claude args log");
    assert!(
        args.contains("native-session-42"),
        "recovery must reuse existing native_resume_id; args={args}"
    );

    harness.shutdown().await;
}

// ============================================================================
// P2 — Quota Gate, Scheduler, Zero-Injection Runner, and 0600 Persistence
// ============================================================================

#[test]
fn p2_gate_rejects_cook_order_trap_0pct_with_expiring_banked_reset() {
    let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap();
    let mut trap_acc = synthetic_account(
        "codex-cook-trap",
        ProviderKind::Codex,
        "Pro 200",
        vec![weekly_window(0.0, now + Duration::days(5))],
        Some(now - Duration::seconds(60)),
    );
    trap_acc
        .api_banked_resets
        .push(banked_credit("br-expiring", "codex_api", now + Duration::hours(2)));

    let store = PersistedStore {
        accounts: vec![trap_acc],
        ..Default::default()
    };

    // Confirm the Cook-Order trap actually gives this 0% account a high advisor score
    let dash = advisor::build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
    assert!(
        dash.recommendations
            .first()
            .is_some_and(|r| r.account_id == "codex-cook-trap" && r.score > 0.0),
        "fixture must reproduce the advisor Cook-Order trap"
    );

    let ctx = GateContext {
        store: &store,
        api_credits: &[],
        now,
        runs_today: 0,
        spend_today_usd: 0.0,
        is_running: false,
        backoff_until: None,
        bypass_schedule_checks: false,
    };

    // ScheduleOnly trigger MUST reject 0% + expiring Banked Reset
    let bot_sched = base_bot_spec("/tmp");
    let dec_sched = evaluate_gate(&bot_sched, &ctx);
    assert!(!dec_sched.admitted);
    assert_eq!(dec_sched.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));

    // Even ExpiringBankedReset trigger MUST reject when remaining quota is 0%
    let mut bot_banked = base_bot_spec("/tmp");
    bot_banked.gate.trigger = QuotaTriggerMode::ExpiringBankedReset { within_hours: 24 };
    let dec_banked = evaluate_gate(&bot_banked, &ctx);
    assert!(!dec_banked.admitted);
    assert_eq!(dec_banked.deny_reason, Some(GateDenyReason::QuotaDepletedOrBankedTrap));
}

#[test]
fn p2_gate_rejects_stale_and_unknown_quota_protected_capacity_and_daily_caps() {
    let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap();
    let bot = base_bot_spec("/tmp");

    // 1. Stale quota (> max_quota_age_secs = 900s) -> StaleQuota
    let stale_store = PersistedStore {
        accounts: vec![synthetic_account(
            "cdx-stale",
            ProviderKind::Codex,
            "Pro 200",
            vec![weekly_window(90.0, now + Duration::days(5))],
            Some(now - Duration::seconds(1_200)),
        )],
        ..Default::default()
    };
    let stale_dec = evaluate_gate(
        &bot,
        &GateContext {
            store: &stale_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!stale_dec.admitted);
    assert_eq!(stale_dec.deny_reason, Some(GateDenyReason::StaleQuota));

    // 2. Sync error / unknown quota -> denied (StaleQuota or UnknownQuota)
    let mut err_acc = synthetic_account(
        "cdx-err",
        ProviderKind::Codex,
        "Pro 200",
        vec![weekly_window(90.0, now + Duration::days(5))],
        Some(now - Duration::seconds(30)),
    );
    err_acc.last_error = Some("http_401".into());
    let err_store = PersistedStore {
        accounts: vec![err_acc],
        ..Default::default()
    };
    let err_dec = evaluate_gate(
        &bot,
        &GateContext {
            store: &err_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!err_dec.admitted);
    assert!(matches!(
        err_dec.deny_reason,
        Some(GateDenyReason::StaleQuota | GateDenyReason::UnknownQuota)
    ));

    // 3. Protected Capacity breach: 40% remaining - 25% protected - 10% safety_margin = 5% < 15% min_surplus
    let prot_store = PersistedStore {
        accounts: vec![synthetic_account(
            "cdx-prot",
            ProviderKind::Codex,
            "Pro 200",
            vec![weekly_window(40.0, now + Duration::days(5))],
            Some(now - Duration::seconds(30)),
        )],
        protected_capacity: vec![ProtectedCapacityPolicy {
            provider: ProviderKind::Codex,
            protected_pct: 25.0,
            protected_until: Some(now + Duration::hours(24)),
            note: None,
        }],
        ..Default::default()
    };
    let prot_dec = evaluate_gate(
        &bot,
        &GateContext {
            store: &prot_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!prot_dec.admitted);
    assert_eq!(prot_dec.deny_reason, Some(GateDenyReason::BelowProtectedCapacity));

    // Raising remaining to 55% gives surplus = 55 - 25 - 10 = 20% >= 15% -> ADMITTED
    let mut healthy_store = prot_store;
    healthy_store.accounts[0].windows[0].remaining_percent = Some(55.0);
    healthy_store.accounts[0].windows[0].used_percent = Some(45.0);
    let ok_dec = evaluate_gate(
        &bot,
        &GateContext {
            store: &healthy_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(ok_dec.admitted);
    assert_eq!(ok_dec.selected_account_id.as_deref(), Some("cdx-prot"));

    // 4. Daily run cap reached -> DailyRunCapReached
    let cap_dec = evaluate_gate(
        &bot,
        &GateContext {
            store: &healthy_store,
            api_credits: &[],
            now,
            runs_today: bot.gate.max_runs_per_day,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!cap_dec.admitted);
    assert_eq!(cap_dec.deny_reason, Some(GateDenyReason::DailyRunCapReached));

    // 5. Daily spend cap reached -> DailySpendCapReached
    let mut spend_bot = bot.clone();
    spend_bot.gate.max_daily_spend_usd = Some(5.0);
    let spend_dec = evaluate_gate(
        &spend_bot,
        &GateContext {
            store: &healthy_store,
            api_credits: &[],
            now,
            runs_today: 1,
            spend_today_usd: 5.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!spend_dec.admitted);
    assert_eq!(spend_dec.deny_reason, Some(GateDenyReason::DailySpendCapReached));

    // 6. Active hours / backoff / running / disabled guards
    let mut ah_bot = bot.clone();
    ah_bot.schedule.active_hours = Some(ActiveHours {
        start_hour: 12,
        end_hour: 18,
    });
    let ah_dec = evaluate_gate(
        &ah_bot,
        &GateContext {
            store: &healthy_store,
            api_credits: &[],
            now, // 10:00 UTC
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert_eq!(ah_dec.deny_reason, Some(GateDenyReason::OutsideActiveHours));
}

#[test]
fn p2_gate_skips_5h_check_on_weekly_only_accounts_and_enforces_on_capped_accounts() {
    let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap();

    // Capped account (Claude Max 5x with 5h window at 12% < require_5h_headroom(10) + safety_margin(10) = 20%)
    let capped = synthetic_account(
        "claude-capped-low5h",
        ProviderKind::Claude,
        "Max 5x",
        vec![
            session_5h_window(12.0, now + Duration::hours(2)),
            weekly_window(85.0, now + Duration::days(5)),
        ],
        Some(now - Duration::seconds(30)),
    );
    assert_eq!(capped.session_5h_mode(), Session5hMode::Capped);

    let mut claude_bot = base_bot_spec("/tmp");
    claude_bot.provider = Some(ProviderKind::Claude);
    let capped_store = PersistedStore {
        accounts: vec![capped],
        ..Default::default()
    };
    let capped_dec = evaluate_gate(
        &claude_bot,
        &GateContext {
            store: &capped_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(!capped_dec.admitted);
    assert_eq!(capped_dec.deny_reason, Some(GateDenyReason::Session5hHeadroomLow));

    // WeeklyOnly account (Codex Pro 200 OAuth with weekly window only, no 5h window) -> 5h check skipped!
    let weekly_only = synthetic_account(
        "codex-weekly-only",
        ProviderKind::Codex,
        "Pro 200",
        vec![weekly_window(85.0, now + Duration::days(5))],
        Some(now - Duration::seconds(30)),
    );
    assert_eq!(weekly_only.session_5h_mode(), Session5hMode::WeeklyOnly);

    let codex_bot = base_bot_spec("/tmp");
    let weekly_store = PersistedStore {
        accounts: vec![weekly_only],
        ..Default::default()
    };
    let weekly_dec = evaluate_gate(
        &codex_bot,
        &GateContext {
            store: &weekly_store,
            api_credits: &[],
            now,
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        },
    );
    assert!(weekly_dec.admitted, "WeeklyOnly account must skip 5h headroom check");
    assert_eq!(weekly_dec.selected_account_id.as_deref(), Some("codex-weekly-only"));
}

#[test]
fn p2_scheduler_pure_rust_cron_and_oneshot_sleep_catch_up() {
    // 1. Pure-Rust 5-field cron parsing & Sunday 0 == 7 parity
    let cron = parse_cron("*/15 9-17 * * 1-5").expect("valid weekday business-hours cron");
    let sat = Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap(); // Saturday
    let next_mon = next_cron_after(&cron, sat, "UTC").expect("next weekday slot");
    assert_eq!(next_mon, Utc.with_ymd_and_hms(2026, 12, 21, 9, 0, 0).unwrap());

    let sun0 = parse_cron("0 8 * * 0").expect("dow=0");
    let sun7 = parse_cron("0 8 * * 7").expect("dow=7");
    assert_eq!(
        next_cron_after(&sun0, sat, "UTC"),
        next_cron_after(&sun7, sat, "UTC")
    );
    assert!(parse_cron("invalid cron").is_err());
    assert!(parse_cron("60 * * * *").is_err());

    // Timezone offset support (+09:00 / Asia/Seoul): 09:00 KST == 00:00 UTC
    let kst_cron = parse_cron("0 9 * * *").unwrap();
    let before_kst = Utc.with_ymd_and_hms(2026, 12, 18, 23, 30, 0).unwrap();
    let kst_next = next_cron_after(&kst_cron, before_kst, "Asia/Seoul").unwrap();
    assert_eq!(kst_next.hour(), 0);
    assert_eq!(kst_next.minute(), 0);

    // ManualOnly yields Ok(None)
    let manual_sched = BotSchedule {
        schedule: BotScheduleKind::ManualOnly,
        ..Default::default()
    };
    assert_eq!(compute_next_run(&manual_sched, sat).unwrap(), None);

    // 2. 1-shot sleep catch-up: 6 hours of missed hourly runs collapse into AT MOST 1 CatchUp
    let now = Utc.with_ymd_and_hms(2026, 12, 19, 16, 10, 0).unwrap();
    let bot = base_bot_spec("/tmp");
    let mut rt = BotRuntimeState {
        next_run_at: Some(now - Duration::hours(6)),
        ..Default::default()
    };
    assert_eq!(plan_catch_up(&bot, &rt, now), Some(BotRunTrigger::CatchUp));

    // Advance next_run_at strictly past `now` -> no second catch-up fires
    let advanced = compute_next_run(&bot.schedule, now).unwrap().expect("next future slot");
    assert!(advanced > now);
    rt.next_run_at = Some(advanced);
    assert_eq!(plan_catch_up(&bot, &rt, now), None);

    // When catch_up_missed = false, stale missed slot does NOT trigger CatchUp
    let mut no_catchup_bot = bot.clone();
    no_catchup_bot.schedule.catch_up_missed = false;
    let stale_rt = BotRuntimeState {
        next_run_at: Some(now - Duration::hours(6)),
        ..Default::default()
    };
    assert_eq!(plan_catch_up(&no_catchup_bot, &stale_rt, now), None);

    // Fresh due slot within 120s grace triggers Scheduled
    let due_rt = BotRuntimeState {
        next_run_at: Some(now - Duration::seconds(30)),
        ..Default::default()
    };
    assert_eq!(plan_catch_up(&bot, &due_rt, now), Some(BotRunTrigger::Scheduled));

    // Bounded monotonic backoff capped at 60 minutes
    assert!(backoff_duration(1) <= backoff_duration(2));
    assert!(backoff_duration(2) <= backoff_duration(5));
    assert_eq!(backoff_duration(10), Duration::minutes(60));
}

#[test]
fn p2_runner_zero_injection_cli_argv_all_providers_and_modes() {
    let forbidden_flags = [
        "--system-prompt",
        "--append-system-prompt",
        "--system-prompt-file",
        "--resume",
        "--continue",
        "--mcp-config",
        "--add-dir",
    ];

    for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
        for mode in [BotPermissionMode::ReadOnly, BotPermissionMode::WorktreeWrite] {
            let argv = build_cli_invocation(
                provider,
                mode,
                Some("synthetic-model-1"),
                "/tmp/project",
                "Run unit tests only",
            );

            // ZERO system prompt / skill / session-mutation injection flags
            for arg in &argv {
                for forbidden in &forbidden_flags {
                    assert!(
                        arg != forbidden && !arg.starts_with(&format!("{forbidden}=")),
                        "Zero-Injection violation for {provider:?}/{mode:?}: found `{arg}` in {argv:?}"
                    );
                }
            }
            // Prompt MUST either follow `--` (Codex/Claude) or immediately follow trailing `-p` (Antigravity Go flags)
            // so leading dashes in prompts can never be parsed as CLI flags and no flags follow `-p`.
            if provider == ProviderKind::Antigravity {
                assert_eq!(
                    argv.get(argv.len().saturating_sub(2)..),
                    Some(["-p".to_owned(), "Run unit tests only".to_owned()].as_slice()),
                );
            } else {
                let sep_idx = argv.iter().position(|a| a == "--").expect("`--` separator required");
                assert_eq!(argv.get(sep_idx + 1).map(String::as_str), Some("Run unit tests only"));
            }

            match (provider, mode) {
                (ProviderKind::Codex, BotPermissionMode::ReadOnly) => {
                    assert!(argv.contains(&"exec".to_owned()));
                    assert!(argv.contains(&"--ephemeral".to_owned()));
                    assert!(argv.contains(&"read-only".to_owned()));
                }
                (ProviderKind::Codex, BotPermissionMode::WorktreeWrite) => {
                    assert!(argv.contains(&"--ephemeral".to_owned()));
                    assert!(argv.contains(&"workspace-write".to_owned()));
                }
                (ProviderKind::Claude, BotPermissionMode::ReadOnly) => {
                    assert!(argv.contains(&"-p".to_owned()));
                    assert!(argv.contains(&"--no-session-persistence".to_owned()));
                    assert!(argv.contains(&"plan".to_owned()));
                    assert!(argv.iter().any(|a| a.contains("disableRemoteControl")));
                }
                (ProviderKind::Claude, BotPermissionMode::WorktreeWrite) => {
                    assert!(argv.contains(&"--no-session-persistence".to_owned()));
                    assert!(argv.contains(&"acceptEdits".to_owned()));
                }
                (ProviderKind::Antigravity, BotPermissionMode::ReadOnly) => {
                    assert!(argv.contains(&"stream-json".to_owned()));
                    assert!(argv.contains(&"auto".to_owned()));
                    assert!(argv.contains(&"--sandbox".to_owned()));
                    assert!(argv.iter().any(|a| a.contains("write_file(*)")));
                }
                (ProviderKind::Antigravity, BotPermissionMode::WorktreeWrite) => {
                    assert!(argv.contains(&"stream-json".to_owned()));
                    assert!(argv.contains(&"auto".to_owned()));
                    assert!(argv.contains(&"--sandbox".to_owned()));
                    assert!(argv.iter().any(|a| a.contains("showHeadlessSessions") && !a.contains("write_file(*)")));
                }
            }
        }
    }
}

#[tokio::test]
async fn p2_runner_enforces_output_cap_vault_secret_redaction_and_env_scrubbing() {
    let ws = TempWorkspace::new("p2-runner");
    let fake_codex = ws.install_script(
        "codex",
        &format!(
            "#!/bin/sh\n\
             echo \"ENV_OPENAI=${{OPENAI_API_KEY:-UNSET}} ENV_CODEX=${{CODEX_API_KEY:-UNSET}}\"\n\
             echo \"LEAK1={SYNTHETIC_ANTHROPIC_KEY}\"\n\
             echo \"LEAK2={SYNTHETIC_OPENAI_KEY}\"\n\
             echo \"LEAK3={SYNTHETIC_GITHUB_PAT}\"\n\
             i=0\n\
             while [ $i -lt 4000 ]; do\n\
               echo \"line-$i-0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ\"\n\
               i=$((i + 1))\n\
             done\n\
             exit 0\n"
        ),
    );

    let mut bot = base_bot_spec(&ws.path().display().to_string());
    bot.max_output_bytes = 8_192;
    bot.timeout_secs = 30;

    let bins = RunnerBins {
        codex: fake_codex,
        claude: ws.path().join("claude"),
        agy: ws.path().join("agy"),
    };
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let exec = execute_bot_run(
        RunRequest {
            bot: bot.clone(),
            run_id: "run-inv-1".into(),
            trigger: BotRunTrigger::Manual,
            provider: ProviderKind::Codex,
            account_id: Some("cdx-1".into()),
            account_label: Some("cdx@fixture.invalid".into()),
            gate_snapshot: None,
        },
        &bins,
        cancel_rx,
    )
    .await;

    assert_eq!(exec.record.outcome, BotRunOutcome::Success);
    assert_eq!(exec.record.exit_code, Some(0));
    assert!(
        exec.record.output_redacted.len() <= bot.clamped_max_output_bytes() + 512,
        "output_redacted must be capped near max_output_bytes ({}), got {}",
        bot.clamped_max_output_bytes(),
        exec.record.output_redacted.len()
    );
    assert!(
        exec.record.redactions_applied >= 3,
        "Vault secret redaction must redact all synthetic keys, count={}",
        exec.record.redactions_applied
    );

    let combined = format!("{}\n{}", exec.record.summary, exec.record.output_redacted);
    for secret in [SYNTHETIC_ANTHROPIC_KEY, SYNTHETIC_OPENAI_KEY, SYNTHETIC_GITHUB_PAT] {
        assert!(
            !combined.contains(secret),
            "runner leaked raw secret `{secret}` into stored run record"
        );
    }
    assert!(
        exec.record.output_redacted.contains("ENV_OPENAI=UNSET")
            && exec.record.output_redacted.contains("ENV_CODEX=UNSET"),
        "runner must scrub provider API key env overrides before spawning CLI: {}",
        exec.record.output_redacted
    );
}

#[tokio::test]
async fn p2_persistence_enforces_0600_permissions_on_bots_json_and_bot_runs_json() {
    let ws = TempWorkspace::new("p2-perms");
    let data_dir = ws.path().join("data");
    fs::DirBuilder::new().mode(0o700).create(&data_dir).unwrap();

    let fake_codex = ws.install_script("codex", "#!/bin/sh\necho \"bot run ok\"\nexit 0\n");

    let now = Utc::now();
    let store = Arc::new(PersistedStore {
        accounts: vec![synthetic_account(
            "cdx-persist",
            ProviderKind::Codex,
            "Pro 200",
            vec![weekly_window(90.0, now + Duration::days(5))],
            Some(now - Duration::seconds(15)),
        )],
        ..Default::default()
    });
    let host: Arc<dyn BotHost> = Arc::new(MockBotHost {
        store,
        api_credits: vec![],
    });

    let mgr = BotManager::load(data_dir.clone(), host).with_bins(RunnerBins {
        codex: fake_codex,
        claude: ws.path().join("claude"),
        agy: ws.path().join("agy"),
    });

    let created = mgr
        .create_bot(CreateBotRequest {
            name: "Perms Check Bot".into(),
            provider: Some(ProviderKind::Codex),
            cwd: ws.path().display().to_string(),
            prompt: "Echo status".into(),
            permission_mode: BotPermissionMode::ReadOnly,
            schedule: BotSchedule {
                schedule: BotScheduleKind::ManualOnly,
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .expect("create_bot");

    let bots_json = data_dir.join("bots.json");
    assert!(bots_json.exists(), "bots.json must be persisted");
    let bots_mode = fs::metadata(&bots_json).unwrap().permissions().mode() & 0o777;
    assert_eq!(bots_mode, 0o600, "bots.json must have 0600 permissions, got {bots_mode:o}");

    let dispatch = mgr
        .dispatch_run(&created.spec.id, BotRunTrigger::Manual, true, false)
        .await
        .expect("dispatch_run");
    assert!(
        matches!(dispatch, DispatchRunOutcome::Started { .. }),
        "expected Started dispatch outcome, got {dispatch:?}"
    );

    // Wait for the quick fake CLI run to complete and persist bot_runs.json
    let bot_runs_json = data_dir.join("bot_runs.json");
    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(10);
    loop {
        if mgr.active_run_count() == 0 && bot_runs_json.exists() {
            let runs = mgr.list_runs(&created.spec.id, 10).await.unwrap();
            if !runs.runs.is_empty() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for fake bot run to finish and persist bot_runs.json"
        );
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    }

    let runs_mode = fs::metadata(&bot_runs_json).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        runs_mode, 0o600,
        "bot_runs.json must have 0600 permissions, got {runs_mode:o}"
    );

    // store.json must NEVER be created or mutated by BotManager
    assert!(
        !data_dir.join("store.json").exists(),
        "BotManager must keep bots state strictly separate from store.json"
    );

    mgr.shutdown();
}

// ============================================================================
// Fable Audit Regression Invariants (P1 Routing NaN+Depleted, P1/P2 Remote Bot
// 4-Tier Scope Matrix, Telegram 64B Callbacks, Needs-You Idempotency)
// ============================================================================

#[tokio::test]
async fn p1_routing_nan_sibling_never_hides_depleted_quota_window_or_admits_relay() {
    let now = Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();
    let opus_nan_window = QuotaWindow {
        id: "seven_day_opus".into(),
        label: "Opus Weekly (7d)".into(),
        remaining_percent: Some(f64::NAN),
        used_percent: None,
        window_seconds: Some(604_800),
        resets_at: Some(now + Duration::days(3)),
        extra_note: None,
    };
    let mut exhausted_claude = synthetic_account(
        "claude-nan-depleted",
        ProviderKind::Claude,
        "Max 5x",
        vec![
            weekly_window(0.0, now + Duration::days(3)),
            opus_nan_window,
            session_5h_window(85.0, now + Duration::hours(3)),
        ],
        Some(now - Duration::seconds(15)),
    );

    // Model-scoped Opus quota must report known + depleted (0.0%), never unknown or 85%.
    let mq = routing::resolve_record_model_quota(&exhausted_claude, Some("opus"));
    assert!(mq.is_known);
    assert!(mq.depleted);
    assert_eq!(mq.remaining_pct, Some(0.0));

    // Case A: Scoped Opus depleted (`0%`) + NaN Opus sibling while aggregate `seven_day` (`85%`)
    // keeps the account ranked in `dash.recommendations` even without Banked Resets:
    let mut scoped_opus_depleted = synthetic_account(
        "claude-scoped-opus-nan",
        ProviderKind::Claude,
        "Max 5x",
        vec![
            weekly_window(85.0, now + Duration::days(3)),
            QuotaWindow {
                id: "seven_day_opus".into(),
                label: "Opus Weekly (7d)".into(),
                remaining_percent: Some(0.0),
                used_percent: Some(100.0),
                window_seconds: Some(604_800),
                resets_at: Some(now + Duration::days(3)),
                extra_note: None,
            },
            QuotaWindow {
                id: "seven_day_opus_tier2".into(),
                label: "Opus Extended Weekly".into(),
                remaining_percent: Some(f64::NAN),
                used_percent: None,
                window_seconds: Some(604_800),
                resets_at: Some(now + Duration::days(3)),
                extra_note: None,
            },
            session_5h_window(85.0, now + Duration::hours(3)),
        ],
        Some(now - Duration::seconds(15)),
    );
    let scoped_dash = advisor::build_dashboard_at(
        &PersistedStore {
            accounts: vec![scoped_opus_depleted.clone()],
            ..Default::default()
        },
        NewsSnapshot::default(),
        "en",
        now,
    );
    assert_eq!(scoped_dash.recommendations.len(), 1);
    for model in [Some("opus".to_owned()), Some("claude-opus-4-6".to_owned())] {
        let plan = routing::plan_execution(
            &scoped_dash,
            &routing::RoutingQuery {
                provider: Some(ProviderKind::Claude),
                model,
                ..Default::default()
            },
        );
        assert!(
            !plan.ready_to_launch,
            "depleted Opus window paired with NaN Opus sibling must never fail open"
        );
        assert_eq!(plan.blocking_reason.as_deref(), Some("Quota exhausted"));
    }
    let _ = &mut scoped_opus_depleted;

    // Case B: `seven_day = 0%`, `seven_day_opus = NaN`, `five_hour = 85%` without Banked Reset
    // blocks both `plan_execution` and `execute_relay_handoff` (`target_not_ready`).
    let store = PersistedStore {
        accounts: vec![exhausted_claude.clone()],
        ..Default::default()
    };
    let dash = advisor::build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
    for model in [None, Some("opus".to_owned())] {
        let plan = routing::plan_execution(
            &dash,
            &routing::RoutingQuery {
                provider: Some(ProviderKind::Claude),
                model,
                ..Default::default()
            },
        );
        assert!(!plan.ready_to_launch);
    }

    // Relay readiness targeting Claude must also reject dispatch when the only Claude account is depleted+NaN.
    let ws = TempWorkspace::new("p1-routing-nan-relay");
    let args_log = ws.path().join("claude-args.log");
    let claude_bin = ws.install_fake_claude(&args_log);
    let mut src_snap = base_snapshot("src-cdx", Provider::Codex, false, None);
    src_snap
        .items
        .push(chat_msg("u1", ChatRole::User, Some("t1"), "Handoff check"));
    let harness = ws.harness_with_snapshots(vec![src_snap], Some(claude_bin));

    let preview = relay::build_relay_preview(
        &harness,
        &dash,
        &RemoteRelayPreviewReq {
            source_thread_id: Some("src-cdx".into()),
            source_provider: None,
            source_session_id: None,
            target_provider: Some(Provider::Claude),
        },
        false,
    )
    .await
    .unwrap();
    let exec_err = relay::execute_relay_handoff(
        &harness,
        &dash,
        &RemoteRelayExecuteReq {
            source_thread_id: Some("src-cdx".into()),
            source_provider: Some(Provider::Codex),
            source_session_id: None,
            target_provider: Provider::Claude,
            cwd: None,
            included_section_ids: vec!["objective".into()],
            custom_prompt: None,
            create_worktree: false,
            preserve_remote_shared: None,
            preview_id: preview.preview_id,
        },
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(exec_err, "target_not_ready");

    // Adding a usable Banked Reset still blocks launch and requires explicit Banked Reset redemption.
    exhausted_claude
        .manual_banked_resets
        .push(banked_credit("br-nan", "manual", now + Duration::hours(3)));
    let banked_dash = advisor::build_dashboard_at(
        &PersistedStore {
            accounts: vec![exhausted_claude],
            ..Default::default()
        },
        NewsSnapshot::default(),
        "en",
        now,
    );
    let banked_plan = routing::plan_execution(
        &banked_dash,
        &routing::RoutingQuery {
            provider: Some(ProviderKind::Claude),
            model: Some("opus".into()),
            ..Default::default()
        },
    );
    assert!(!banked_plan.ready_to_launch);
    assert_eq!(
        banked_plan.required_action.as_deref(),
        Some("Redeem Banked Reset")
    );
    assert!(!args_log.exists(), "blocked target must never launch CLI");
    harness.shutdown().await;
}

struct RemoteBotsMatrixBridge {
    bots: BotManager,
}

impl RemoteBotsMatrixBridge {
    fn map_err(err: bots::BotError) -> (StatusCode, Value) {
        let (status, body) = bots::api::map_bot_error(&err);
        (
            status,
            serde_json::to_value(body).unwrap_or_else(|_| json!({"error": "bot request failed"})),
        )
    }

    fn sanitize_gate_map(gate: &mut serde_json::Map<String, Value>) {
        if let Some(lbl) = gate
            .get("selected_account_label")
            .and_then(Value::as_str)
            .map(harness::mobile_alerts::public_text)
        {
            gate.insert("selected_account_label".into(), json!(lbl));
        }
        if let Some(cands) = gate.get_mut("candidates").and_then(Value::as_array_mut) {
            for cand in cands {
                if let Some(obj) = cand.as_object_mut() {
                    for k in ["label", "detail"] {
                        if let Some(v) = obj
                            .get(k)
                            .and_then(Value::as_str)
                            .map(harness::mobile_alerts::public_text)
                        {
                            obj.insert(k.into(), json!(v));
                        }
                    }
                }
            }
        }
    }

    fn sanitize_view(mut view: bots::BotView) -> Value {
        let folder = view
            .spec
            .cwd
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        view.spec.cwd = folder.clone();
        view.spec.prompt.clear();
        view.spec.name = harness::mobile_alerts::public_text(&view.spec.name);
        let mut val = serde_json::to_value(view).unwrap();
        if let Some(obj) = val.as_object_mut() {
            obj.insert("project".into(), json!(folder));
        }
        val
    }

    fn sanitize_run(mut rec: bots::BotRunRecord) -> Value {
        let wt_folder = rec.worktree_path.take().map(|p| {
            p.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        });
        rec.bot_name = harness::mobile_alerts::public_text(&rec.bot_name);
        rec.account_label = rec
            .account_label
            .map(|l| harness::mobile_alerts::public_text(&l));
        rec.summary = harness::mobile_alerts::public_text(&rec.summary);
        let mut val = serde_json::to_value(rec).unwrap();
        if let Some(obj) = val.as_object_mut() {
            if let Some(f) = wt_folder {
                obj.insert("worktree_folder".into(), json!(f));
            }
            if let Some(gate_obj) = obj.get_mut("gate_decision").and_then(Value::as_object_mut) {
                Self::sanitize_gate_map(gate_obj);
            }
        }
        val
    }

    fn sanitize_needs_you(mut item: NeedsYouItem) -> Value {
        let wt_folder = item.worktree_path.take().map(|p| {
            p.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        });
        item.bot_name = harness::mobile_alerts::public_text(&item.bot_name);
        item.title = harness::mobile_alerts::public_text(&item.title);
        item.summary = harness::mobile_alerts::public_text(&item.summary);
        let mut val = serde_json::to_value(item).unwrap();
        if let (Some(obj), Some(f)) = (val.as_object_mut(), wt_folder) {
            obj.insert("worktree_folder".into(), json!(f));
        }
        val
    }
}

impl RemoteBridge for RemoteBotsMatrixBridge {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async { vec![] })
    }
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async { vec![] })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async { vec![] })
    }
    fn get_snapshot(&self, _: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async { None })
    }
    fn create_thread(
        &self,
        _: AuthenticatedDevice,
        _: Provider,
        _: Option<String>,
        _: Option<String>,
        _: Option<ProviderSettings>,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn send_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: Option<ProviderSettings>,
        _: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn steer_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn interrupt_turn(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn resolve_approval(
        &self,
        _: AuthenticatedDevice,
        _: String,
        _: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async { Err("unsupported".into()) })
    }
    fn handle_ws(
        &self,
        _: WebSocket,
        _: AuthenticatedDevice,
        _: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async {})
    }
    fn remote_bots(&self) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let list = self.bots.list_bots().await;
            let ny = self.bots.list_needs_you(false).await;
            Ok(json!({
                "bots": list.bots.into_iter().map(Self::sanitize_view).collect::<Vec<_>>(),
                "needs_you": ny.items.into_iter().map(Self::sanitize_needs_you).collect::<Vec<_>>(),
                "active_run_count": list.active_run_count,
                "pending_needs_you_count": list.pending_needs_you_count,
            }))
        })
    }
    fn remote_bot_runs(&self, bot_id: String, limit: Option<i64>) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let id = bots::api::validate_resource_id(&bot_id, "bot id").map_err(Self::map_err)?;
            let clamped = bots::api::clamp_runs_limit(limit);
            let resp = self.bots.list_runs(&id, clamped).await.map_err(Self::map_err)?;
            Ok(json!({
                "bot_id": resp.bot_id,
                "runs": resp.runs.into_iter().map(Self::sanitize_run).collect::<Vec<_>>(),
            }))
        })
    }
    fn remote_bot_dry_run(&self, bot_id: String) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let id = bots::api::validate_resource_id(&bot_id, "bot id").map_err(Self::map_err)?;
            let report = self.bots.dry_run(&id).await.map_err(Self::map_err)?;
            let mut val = serde_json::to_value(report).unwrap();
            if let Some(obj) = val.as_object_mut() {
                Self::sanitize_gate_map(obj);
            }
            Ok(val)
        })
    }
    fn remote_bot_needs_you(&self, status: Option<String>) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            let include_resolved = bots::api::parse_needs_you_include_resolved(status.as_deref())
                .map_err(Self::map_err)?;
            let resp = self.bots.list_needs_you(include_resolved).await;
            Ok(json!({
                "items": resp.items.into_iter().map(Self::sanitize_needs_you).collect::<Vec<_>>(),
                "pending_count": resp.pending_count,
            }))
        })
    }
    fn remote_bot_run(
        &self,
        dev: AuthenticatedDevice,
        bot_id: String,
    ) -> BridgeFuture<'_, Result<(StatusCode, Value), (StatusCode, Value)>> {
        Box::pin(async move {
            if !dev.allow_write {
                return Err((StatusCode::FORBIDDEN, json!({"error": "write access required"})));
            }
            let id = bots::api::validate_resource_id(&bot_id, "bot id").map_err(Self::map_err)?;
            let existing = self.bots.get_bot(&id).await.map_err(Self::map_err)?;
            if existing.spec.permission_mode == BotPermissionMode::WorktreeWrite && !dev.allow_approvals {
                return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
            }
            let outcome = self
                .bots
                .dispatch_run(&id, BotRunTrigger::Manual, false, false)
                .await
                .map_err(Self::map_err)?;
            let (status, mut payload) = bots::api::map_dispatch_outcome(outcome);
            if let Some(obj) = payload.as_object_mut() {
                Self::sanitize_gate_map(obj);
                if let Some(g) = obj.get_mut("gate").and_then(Value::as_object_mut) {
                    Self::sanitize_gate_map(g);
                }
            }
            Ok((status, payload))
        })
    }
    fn remote_bot_toggle(
        &self,
        dev: AuthenticatedDevice,
        bot_id: String,
        enabled: bool,
    ) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            if !dev.allow_write {
                return Err((StatusCode::FORBIDDEN, json!({"error": "write access required"})));
            }
            let id = bots::api::validate_resource_id(&bot_id, "bot id").map_err(Self::map_err)?;
            if enabled {
                let existing = self.bots.get_bot(&id).await.map_err(Self::map_err)?;
                if existing.spec.permission_mode == BotPermissionMode::WorktreeWrite && !dev.allow_approvals {
                    return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
                }
            }
            let bot = self
                .bots
                .update_bot(
                    &id,
                    bots::UpdateBotRequest {
                        enabled: Some(enabled),
                        ..Default::default()
                    },
                )
                .await
                .map_err(Self::map_err)?;
            Ok(json!({
                "ok": true,
                "enabled": bot.spec.enabled,
                "bot": Self::sanitize_view(bot),
            }))
        })
    }
    fn remote_bot_respond_needs_you(
        &self,
        dev: AuthenticatedDevice,
        item_id: String,
        action_id: String,
        note: Option<String>,
    ) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        Box::pin(async move {
            if !dev.allow_approvals {
                return Err((StatusCode::FORBIDDEN, json!({"error": "approval access required"})));
            }
            let clean_id = bots::api::validate_resource_id(&item_id, "item_id").map_err(Self::map_err)?;
            let reply = self
                .bots
                .respond_needs_you(&clean_id, bots::RespondNeedsYouRequest { action_id, note })
                .await
                .map_err(Self::map_err)?;
            Ok(json!({
                "ok": reply.ok,
                "item": Self::sanitize_needs_you(reply.item),
                "message": reply.message,
            }))
        })
    }
}

#[tokio::test]
async fn p1_p2_remote_bots_4_tier_scope_matrix_and_payload_sanitization() {
    let ws = TempWorkspace::new("p1-p2-remote-bots-matrix");
    let data_dir = ws.path().join("data");
    let repo_dir = ws.path().join("secret-project-repo");
    fs::DirBuilder::new().mode(0o700).create(&data_dir).unwrap();
    fs::create_dir_all(&repo_dir).unwrap();
    run_git(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "initial"]);

    // Fake codex modifies tracked file when run inside a worktree so WorktreeWrite produces a NeedsYouItem.
    let fake_codex = ws.install_script(
        "codex",
        "#!/bin/sh\n\
         if [ -f lib.rs ]; then\n\
           echo 'pub fn v() -> i32 { 2 }' > lib.rs\n\
         fi\n\
         echo 'done'\n\
         exit 0\n",
    );

    let now = Utc::now();
    let store = Arc::new(PersistedStore {
        accounts: vec![synthetic_account(
            "cdx-matrix",
            ProviderKind::Codex,
            "Pro 200",
            vec![weekly_window(90.0, now + Duration::days(5))],
            Some(now - Duration::seconds(10)),
        )],
        ..Default::default()
    });
    let mgr = BotManager::load(
        data_dir,
        Arc::new(MockBotHost {
            store,
            api_credits: vec![],
        }),
    )
    .with_bins(RunnerBins {
        codex: fake_codex,
        claude: ws.path().join("claude"),
        agy: ws.path().join("agy"),
    });

    let ro_bot = mgr
        .create_bot(CreateBotRequest {
            name: "ReadOnly Watch".into(),
            provider: Some(ProviderKind::Codex),
            cwd: repo_dir.display().to_string(),
            prompt: format!("Check build with {SYNTHETIC_OPENAI_KEY}"),
            permission_mode: BotPermissionMode::ReadOnly,
            enabled: false,
            schedule: BotSchedule {
                schedule: BotScheduleKind::ManualOnly,
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();

    let ww_bot = mgr
        .create_bot(CreateBotRequest {
            name: "Worktree Fixer".into(),
            provider: Some(ProviderKind::Codex),
            cwd: repo_dir.display().to_string(),
            prompt: "Update lib.rs in isolated worktree".into(),
            permission_mode: BotPermissionMode::WorktreeWrite,
            enabled: false,
            schedule: BotSchedule {
                schedule: BotScheduleKind::ManualOnly,
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();

    let auth = RemoteAuthStore::new();
    let tier1_view = auth
        .redeem_invite(
            &auth.create_invite("https://fixture.invalid", 60, false, false).code,
            "Tier1-ViewOnly",
        )
        .unwrap()
        .bearer_token;
    let tier2_write = auth
        .redeem_invite(
            &auth.create_invite("https://fixture.invalid", 60, true, false).code,
            "Tier2-WriteOnly",
        )
        .unwrap()
        .bearer_token;
    let tier3_approver = auth
        .redeem_invite(
            &auth.create_invite("https://fixture.invalid", 60, true, true).code,
            "Tier3-FullApprover",
        )
        .unwrap()
        .bearer_token;

    let app = build_remote_router(auth, Arc::new(RemoteBotsMatrixBridge { bots: mgr.clone() }));

    // --- Tier 0: Unauthenticated / invalid bearer -> 401 across all endpoints ---
    for (method, path) in [
        ("GET", "/api/remote/bots".to_owned()),
        ("GET", format!("/api/remote/bots/{}/runs", ro_bot.spec.id)),
        ("POST", format!("/api/remote/bots/{}/dry-run", ro_bot.spec.id)),
        ("GET", "/api/remote/bots/needs-you".to_owned()),
        ("POST", format!("/api/remote/bots/{}/run", ro_bot.spec.id)),
        ("POST", format!("/api/remote/bots/{}/toggle", ro_bot.spec.id)),
        ("POST", "/api/remote/bots/needs-you/item-1/respond".to_owned()),
    ] {
        let (st, _) = send_router_request(app.clone(), method, &path, "invalid-token", json!({})).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "Tier 0 must reject {method} {path} with 401");
    }

    // --- Tier 1: View-Only (`allow_write=false, allow_approvals=false`) ---
    let (st_list, list_json) = send_router_request(app.clone(), "GET", "/api/remote/bots", &tier1_view, Value::Null).await;
    assert_eq!(st_list, StatusCode::OK);
    let list_wire = list_json.to_string();
    assert!(!list_wire.contains(SYNTHETIC_OPENAI_KEY), "remote bot list must never leak prompt secrets");
    assert!(
        !list_wire.contains(&ws.path().display().to_string()),
        "remote bot list must strip full host cwd path"
    );

    let (st_dry, dry_json) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/dry-run", ro_bot.spec.id),
        &tier1_view,
        json!({}),
    )
    .await;
    assert_eq!(st_dry, StatusCode::OK);
    assert!(
        !dry_json.to_string().contains("cdx-matrix@fixture.invalid"),
        "dry-run must mask account email via public_text"
    );

    // Tier 1 blocked on run, toggle, and needs-you respond
    let (st_t1_run, b_t1_run) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/run", ro_bot.spec.id),
        &tier1_view,
        json!({}),
    )
    .await;
    assert_eq!(st_t1_run, StatusCode::FORBIDDEN);
    assert_eq!(b_t1_run["error"], "write access required");

    let (st_t1_tog, _) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/toggle", ro_bot.spec.id),
        &tier1_view,
        json!({"enabled": true}),
    )
    .await;
    assert_eq!(st_t1_tog, StatusCode::FORBIDDEN);

    let (st_t1_ny, b_t1_ny) = send_router_request(
        app.clone(),
        "POST",
        "/api/remote/bots/needs-you/item-1/respond",
        &tier1_view,
        json!({"action_id": "dismiss"}),
    )
    .await;
    assert_eq!(st_t1_ny, StatusCode::FORBIDDEN);
    assert_eq!(b_t1_ny["error"], "approval access required");

    // --- Tier 2: Write-Only (`allow_write=true, allow_approvals=false`) ---
    // Allowed on ReadOnly bot toggle & run
    let (st_t2_ro_tog, _) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/toggle", ro_bot.spec.id),
        &tier2_write,
        json!({"enabled": true}),
    )
    .await;
    assert_eq!(st_t2_ro_tog, StatusCode::OK);

    let (st_t2_ro_run, _) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/run", ro_bot.spec.id),
        &tier2_write,
        json!({}),
    )
    .await;
    assert!(matches!(st_t2_ro_run, StatusCode::OK | StatusCode::ACCEPTED));

    // CRITICAL P1 #4: Tier 2 MUST BE BLOCKED with 403 `approval access required` on WorktreeWrite run & enable!
    let (st_t2_ww_run, b_t2_ww_run) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/run", ww_bot.spec.id),
        &tier2_write,
        json!({}),
    )
    .await;
    assert_eq!(st_t2_ww_run, StatusCode::FORBIDDEN);
    assert_eq!(b_t2_ww_run["error"], "approval access required");

    let (st_t2_ww_en, b_t2_ww_en) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/toggle", ww_bot.spec.id),
        &tier2_write,
        json!({"enabled": true}),
    )
    .await;
    assert_eq!(st_t2_ww_en, StatusCode::FORBIDDEN);
    assert_eq!(b_t2_ww_en["error"], "approval access required");

    // Tier 2 blocked on needs-you respond
    let (st_t2_ny, b_t2_ny) = send_router_request(
        app.clone(),
        "POST",
        "/api/remote/bots/needs-you/item-1/respond",
        &tier2_write,
        json!({"action_id": "dismiss"}),
    )
    .await;
    assert_eq!(st_t2_ny, StatusCode::FORBIDDEN);
    assert_eq!(b_t2_ny["error"], "approval access required");

    // --- Tier 3: Full Approver (`allow_write=true, allow_approvals=true`) ---
    let (st_t3_ww_en, _) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/toggle", ww_bot.spec.id),
        &tier3_approver,
        json!({"enabled": true}),
    )
    .await;
    assert_eq!(st_t3_ww_en, StatusCode::OK);

    let (st_t3_ww_run, _) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/{}/run", ww_bot.spec.id),
        &tier3_approver,
        json!({}),
    )
    .await;
    assert!(matches!(st_t3_ww_run, StatusCode::OK | StatusCode::ACCEPTED));

    // Wait for the fake runs to complete and verify run record gate_decision masking + Tier 3 needs-you respond
    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(10);
    let ny_id = loop {
        let ny = mgr.list_needs_you(false).await;
        if mgr.active_run_count() == 0 && !ny.items.is_empty() {
            break ny.items[0].id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for WorktreeWrite NeedsYou item"
        );
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    };

    let (st_runs, runs_json) = send_router_request(
        app.clone(),
        "GET",
        &format!("/api/remote/bots/{}/runs", ww_bot.spec.id),
        &tier1_view,
        Value::Null,
    )
    .await;
    assert_eq!(st_runs, StatusCode::OK);
    assert!(
        !runs_json.to_string().contains("cdx-matrix@fixture.invalid"),
        "remote run history must mask gate_decision account labels: {runs_json}"
    );

    let (st_t3_ny, ny_resp) = send_router_request(
        app.clone(),
        "POST",
        &format!("/api/remote/bots/needs-you/{ny_id}/respond"),
        &tier3_approver,
        json!({"action_id": "discard_worktree"}),
    )
    .await;
    assert_eq!(st_t3_ny, StatusCode::OK);
    assert_eq!(ny_resp["ok"], json!(true));

    // Desktop-only create/update/delete routes are NEVER exposed on remote router even for Tier 3
    for (method, path) in [
        ("POST", "/api/remote/bots".to_owned()),
        ("PATCH", format!("/api/remote/bots/{}", ro_bot.spec.id)),
        ("DELETE", format!("/api/remote/bots/{}", ro_bot.spec.id)),
    ] {
        let (st_crud, _) = send_router_request(app.clone(), method, &path, &tier3_approver, json!({})).await;
        assert!(
            matches!(st_crud, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
            "remote router must never expose desktop CRUD {method} {path}, got {st_crud}"
        );
    }

    mgr.shutdown();
}

#[test]
fn p2_telegram_bot_and_needs_you_callbacks_stay_within_64_bytes_and_authorize() {
    let long_bot_id = format!("bot-{}-{}", Uuid::new_v4(), "가나다라마바사".repeat(12));
    let long_item_id = format!("ny-{}-{}", Uuid::new_v4(), "worktree-review-segment".repeat(4));

    for action_id in ["merge_worktree", "discard_worktree", "dismiss", "snooze_4h", "acknowledge"] {
        let hash_cb = telegram::needs_you_callback_data(&long_item_id, action_id);
        assert_eq!(hash_cb.len(), 22);
        assert!(hash_cb.len() <= telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES);
        assert!(matches!(
            telegram::parse_bot_callback_data(&hash_cb),
            Some(telegram::BotTelegramCallback::NeedsYouHash(_))
        ));

        let direct_or_fallback = telegram::bot_ny_direct_callback_data(&long_item_id, action_id);
        assert!(
            direct_or_fallback.len() <= telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES,
            "bot_ny_direct_callback_data exceeded 64B: {}",
            direct_or_fallback.len()
        );
        assert!(telegram::parse_bot_callback_data(&direct_or_fallback).is_some());
    }

    let br_hash = telegram::bot_run_callback_data(&long_bot_id);
    assert_eq!(br_hash.len(), 22);
    assert!(br_hash.len() <= telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES);
    assert!(matches!(
        telegram::parse_bot_callback_data(&br_hash),
        Some(telegram::BotTelegramCallback::RunBotHash(_))
    ));

    let br_direct_fallback = telegram::bot_run_direct_callback_data(&long_bot_id);
    assert!(br_direct_fallback.len() <= telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES);

    let rd_hash = telegram::redeem_callback_data(&long_bot_id, &long_item_id);
    assert_eq!(rd_hash.len(), 22);
    assert!(rd_hash.len() <= telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES);

    // Forged >64B or malformed callback_data must fail closed.
    let oversized = format!("bot_run:{}", "a".repeat(64));
    assert!(oversized.len() > telegram::TELEGRAM_CALLBACK_DATA_MAX_BYTES);
    assert_eq!(telegram::parse_bot_callback_data(&oversized), None);
    assert_eq!(telegram::parse_bot_callback_data("cb:br:not16hex"), None);
    assert_eq!(telegram::parse_bot_callback_data("cb:ny:zzzzzzzzzzzzzzzz"), None);

    // Authorization check requires enabled + allow_remote_commands + exact paired chat_id.
    let cfg = models::TelegramSettings {
        enabled: true,
        bot_token: Some("123456:SYNTHETIC_TOKEN_VALUE_0000".into()),
        bot_username: Some("nocap_test_bot".into()),
        chat_id: Some(777_888),
        chat_label: Some("Owner".into()),
        notify_alerts: true,
        notify_sessions: true,
        allow_remote_commands: true,
    };
    assert!(telegram::is_authorized_remote_command(&cfg, 777_888));
    assert!(!telegram::is_authorized_remote_command(&cfg, 999_000));
    let mut remote_off = cfg.clone();
    remote_off.allow_remote_commands = false;
    assert!(!telegram::is_authorized_remote_command(&remote_off, 777_888));
    let mut disabled = cfg;
    disabled.enabled = false;
    assert!(!telegram::is_authorized_remote_command(&disabled, 777_888));
}

#[tokio::test]
async fn p2_respond_needs_you_enforces_single_resolution_idempotency_and_concurrent_conflict() {
    let ws = TempWorkspace::new("p2-ny-idempotency");
    let data_dir = ws.path().join("data");
    let repo_dir = ws.path().join("repo");
    fs::DirBuilder::new().mode(0o700).create(&data_dir).unwrap();
    fs::create_dir_all(&repo_dir).unwrap();
    run_git(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("app.txt"), "v1\n").unwrap();
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "v1"]);

    let fake_codex = ws.install_script(
        "codex",
        "#!/bin/sh\necho 'v2' > app.txt\nexit 0\n",
    );

    let now = Utc::now();
    let store = Arc::new(PersistedStore {
        accounts: vec![synthetic_account(
            "cdx-ny",
            ProviderKind::Codex,
            "Pro 200",
            vec![weekly_window(90.0, now + Duration::days(5))],
            Some(now - Duration::seconds(10)),
        )],
        ..Default::default()
    });
    let mgr = BotManager::load(
        data_dir,
        Arc::new(MockBotHost {
            store,
            api_credits: vec![],
        }),
    )
    .with_bins(RunnerBins {
        codex: fake_codex,
        claude: ws.path().join("claude"),
        agy: ws.path().join("agy"),
    });

    let bot = mgr
        .create_bot(CreateBotRequest {
            name: "Idempotency Bot".into(),
            provider: Some(ProviderKind::Codex),
            cwd: repo_dir.display().to_string(),
            prompt: "Edit app.txt".into(),
            permission_mode: BotPermissionMode::WorktreeWrite,
            schedule: BotSchedule {
                schedule: BotScheduleKind::ManualOnly,
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();

    mgr.dispatch_run(&bot.spec.id, BotRunTrigger::Manual, true, false)
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(10);
    let item = loop {
        let ny = mgr.list_needs_you(false).await;
        if mgr.active_run_count() == 0 && !ny.items.is_empty() {
            break ny.items[0].clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pending NeedsYouItem"
        );
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    };
    let wt_path = PathBuf::from(item.worktree_path.as_deref().expect("worktree_path present"));
    assert!(wt_path.exists(), "isolated worktree should exist before resolution");

    // Fire two concurrent respond_needs_you requests on the exact same pending item.
    let req1 = bots::RespondNeedsYouRequest {
        action_id: "discard_worktree".into(),
        note: Some("first".into()),
    };
    let req2 = bots::RespondNeedsYouRequest {
        action_id: "discard_worktree".into(),
        note: Some("duplicate".into()),
    };
    let (r1, r2) = tokio::join!(
        mgr.respond_needs_you(&item.id, req1),
        mgr.respond_needs_you(&item.id, req2),
    );
    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    assert_eq!(ok_count, 1, "exactly one concurrent respond_needs_you must succeed: r1={r1:?}, r2={r2:?}");
    let conflict = r1.err().or_else(|| r2.err()).expect("loser must return Conflict");
    assert!(
        matches!(conflict, bots::BotError::Conflict(_)),
        "concurrent duplicate resolution must fail with BotError::Conflict, got {conflict:?}"
    );

    // Subsequent sequential replay on the already-resolved item must also fail with BotError::Conflict.
    let replay = mgr
        .respond_needs_you(
            &item.id,
            bots::RespondNeedsYouRequest {
                action_id: "dismiss".into(),
                note: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(replay, bots::BotError::Conflict(_)));

    let after = mgr.list_needs_you(true).await;
    assert_eq!(after.pending_count, 0);
    let resolved = after.items.iter().find(|i| i.id == item.id).unwrap();
    assert_eq!(resolved.status, bots::NeedsYouStatus::Resolved);
    assert!(!wt_path.exists(), "discarded worktree directory must be removed");

    mgr.shutdown();
}
