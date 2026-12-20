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
        let _ = fs::remove_dir_all(&self.0);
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
        last_completed_seq: None,
        updated_at: "2026-12-19T12:00:00Z".into(),
        model: None,
        last_error: None,
        remote_shared: shared,
        api_credit_route: None,
        parent_thread_id: None,
        interrupted_reason: None,
    };
    ThreadSnapshot {
        epoch: thread.epoch.clone(),
        thread,
        items: vec![],
        pending_approvals: vec![],
        latest_diff: None,
        latest_plan: vec![],
        token_usage: None,
        rate_limit: None,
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
            // Prompt MUST appear after `--` separator so leading dashes can never be parsed as flags
            let sep_idx = argv.iter().position(|a| a == "--").expect("`--` separator required");
            assert_eq!(argv.get(sep_idx + 1).map(String::as_str), Some("Run unit tests only"));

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
                    assert!(argv.contains(&"-p".to_owned()));
                    assert!(argv.contains(&"plan".to_owned()));
                    assert!(argv.contains(&"--sandbox".to_owned()));
                }
                (ProviderKind::Antigravity, BotPermissionMode::WorktreeWrite) => {
                    assert!(argv.contains(&"-p".to_owned()));
                    assert!(argv.contains(&"accept-edits".to_owned()));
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
