//! Regressions for quota routing, provider policy and store persistence. Everything runs on temp files and fixtures.
//! The modules are compiled in directly, so their own unit tests run in this binary too.
#[allow(dead_code)]
#[path = "../src/advisor.rs"]
mod advisor;
#[allow(dead_code)]
#[path = "../src/analytics.rs"]
mod analytics;
#[allow(dead_code)]
#[path = "../src/api_credits.rs"]
mod api_credits;
#[allow(dead_code)]
#[path = "../src/local_isolation.rs"]
mod local_isolation;
#[allow(dead_code)]
#[path = "../src/models.rs"]
mod models;
#[allow(dead_code)]
#[path = "../src/perks.rs"]
mod perks;
#[allow(dead_code)]
#[path = "../src/providers/mod.rs"]
mod providers;
#[allow(dead_code)]
#[path = "../src/routing.rs"]
mod routing;
#[allow(dead_code)]
#[path = "../src/store.rs"]
mod store;

use advisor::build_dashboard_at;
use analytics::estimate_cost_usd;
use chrono::{DateTime, Duration, TimeZone, Utc};
use models::*;
use proptest::prelude::*;
use providers::new_account;
use routing::{is_account_depleted_for_failover_at, resolve_model_quota_at, resolve_record_model_quota, resolve_record_model_quota_at};
use serde_json::json;
use std::collections::HashMap;
use store::{Store, record_account_usage_delta};

const WEEK_SECS: u64 = 604_800;

fn now() -> DateTime<Utc> { Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap() }

fn creds(access: &str, ext_id: &str) -> AccountCredentials {
    serde_json::from_value(json!({"access_token": access, "refresh_token": format!("refresh-{access}"), "external_account_id": ext_id})).unwrap()
}

fn account(id: &str, provider: ProviderKind) -> AccountRecord {
    new_account(id.into(), provider, AccountSource::OAuth, id.into(), Some(format!("{id}@example.test")), Some(creds("v1", &format!("ext-{id}"))))
}

fn window(id: &str, label: &str, remaining: f64, secs: u64, resets_in_hours: i64) -> QuotaWindow {
    QuotaWindow {
        id: id.into(), label: label.into(), remaining_percent: Some(remaining), used_percent: Some(100.0 - remaining),
        window_seconds: Some(secs), resets_at: Some(now() + Duration::hours(resets_in_hours)), extra_note: None,
    }
}

fn weekly(remaining: f64, resets_in_hours: i64) -> QuotaWindow { window("weekly", "Weekly (7d)", remaining, WEEK_SECS, resets_in_hours) }

/// An Antigravity account as `(5h, weekly)` remaining percentages per pool. Sessions reset in 2h, weeks in 72h.
fn antigravity(gemini: (f64, f64), claude: (f64, f64)) -> AccountRecord {
    let mut acc = account("agy", ProviderKind::Antigravity);
    acc.windows = vec![
        window("agy-0-0-gemini-session", "Gemini Session (5h)", gemini.0, 18_000, 2),
        window("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", gemini.1, WEEK_SECS, 72),
        window("agy-1-0-3p-session", "Claude (3P) Session (5h)", claude.0, 18_000, 2),
        window("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", claude.1, WEEK_SECS, 72),
    ];
    acc
}

fn dashboard(acc: AccountRecord) -> DashboardResponse {
    build_dashboard_at(&PersistedStore { accounts: vec![acc], ..Default::default() }, NewsSnapshot::default(), "en", now())
}

fn store_with(accounts: Vec<AccountRecord>) -> Store { Store::test_fixture(PersistedStore { accounts, ..Default::default() }) }

fn cleanup(store: &Store) { let _ = std::fs::remove_file(store.store_path()); }

fn as_json<T: serde::Serialize>(v: &T) -> serde_json::Value { serde_json::to_value(v).unwrap() }

/// A finished poll that changes every field a merge can write.
fn polled(acc: &AccountRecord, credentials: AccountCredentials) -> AccountRecord {
    let mut synced = acc.clone();
    synced.windows = vec![weekly(12.0, 48)];
    synced.api_banked_resets = vec![serde_json::from_value(json!({"id": "polled-grant", "label": "Banked Reset", "expires_at": null, "source": "codex_api"})).unwrap()];
    synced.plan = Some("Polled Plan".into());
    synced.email = Some("polled@example.test".into());
    synced.last_synced_at = Some(now());
    synced.last_error = Some("polled error".into());
    synced.credentials = Some(credentials);
    synced
}

// --- Guarded sync merge ---

#[tokio::test]
async fn guarded_merge_leaves_a_replaced_login_untouched() {
    let mut live = account("a", ProviderKind::Codex);
    live.windows = vec![weekly(80.0, 100)];
    live.credentials = Some(creds("new-login", "ext-new"));
    let store = store_with(vec![live.clone()]);
    let old = creds("old-login", "ext-old");

    let returned = store.merge_sync_result_guarded(&polled(&live, old.clone()), Some(&old), true).await.unwrap().unwrap();
    assert_eq!(as_json(&returned), as_json(&live), "the caller sees the live account, not the stale poll");
    assert_eq!(as_json(&store.account_by_id("a").await), as_json(&live));
    assert_eq!(store.generation(), 0, "nothing was written");
    assert!(!store.store_path().exists());

    // Signing out during the poll is a change of login as well.
    store.update_account("a", |a| a.credentials = None).await.unwrap();
    let signed_out = store.account_by_id("a").await;
    store.merge_sync_result_guarded(&polled(&live, old.clone()), Some(&old), true).await.unwrap();
    assert_eq!(as_json(&store.account_by_id("a").await), as_json(&signed_out));
    assert!(store.merge_sync_result_guarded(&polled(&account("gone", ProviderKind::Codex), old.clone()), Some(&old), true).await.unwrap().is_none());
    cleanup(&store);
}

#[tokio::test]
async fn guarded_merge_accepts_tokens_rotated_by_the_same_poll() {
    let live = account("a", ProviderKind::Claude);
    let (pre, rotated) = (live.credentials.clone().unwrap(), creds("v2", "ext-a"));
    let store = store_with(vec![live.clone()]);
    store.persist_rotated_credentials("a", Some(&pre), Some(&rotated)).await;
    assert_eq!(store.account_by_id("a").await.unwrap().credentials.as_ref(), Some(&rotated));

    let merged = store.merge_sync_result_guarded(&polled(&live, rotated.clone()), Some(&pre), true).await.unwrap().unwrap();
    assert_eq!((merged.plan.as_deref(), merged.windows[0].remaining_percent), (Some("Polled Plan"), Some(12.0)));
    assert_eq!(merged.credentials, Some(rotated));
    cleanup(&store);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// The merge is all or nothing, and it happens only for the login that was polled.
    #[test]
    fn guarded_merge_is_all_or_nothing(live in 0u8..3, pre in 0u8..3, post in 0u8..3) {
        let login = |v: u8| creds(&format!("login-{v}"), "ext-a");
        let mut acc = account("a", ProviderKind::Codex);
        acc.credentials = Some(login(live));
        let store = store_with(vec![acc.clone()]);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let after = rt.block_on(async {
            store.merge_sync_result_guarded(&polled(&acc, login(post)), Some(&login(pre)), true).await.unwrap();
            store.account_by_id("a").await.unwrap()
        });
        cleanup(&store);
        if live == pre || live == post {
            prop_assert_eq!(after.credentials, Some(login(post)));
            prop_assert_eq!((after.plan.as_deref(), after.last_error.as_deref(), after.api_banked_resets.len()), (Some("Polled Plan"), Some("polled error"), 1));
        } else {
            prop_assert_eq!(as_json(&after), as_json(&acc));
        }
    }
}

// --- Deleted-account tombstones ---

#[tokio::test]
async fn deleted_login_stays_deleted_until_the_user_signs_in_again() {
    let store = store_with(vec![account("a", ProviderKind::Codex)]);
    let removed = async |provider, ext, email| store.is_removed_login(provider, ext, email).await;
    assert!(!removed(ProviderKind::Codex, Some("ext-a"), Some("a@example.test")).await);
    assert!(!store.delete_account("missing").await.unwrap());
    assert!(store.snapshot().await.removed_login_grants.is_empty());

    assert!(store.delete_account("a").await.unwrap());
    assert!(removed(ProviderKind::Codex, Some(" ext-a "), None).await);
    assert!(!removed(ProviderKind::Codex, Some("ext-other"), Some("a@example.test")).await, "another workspace on the same email was not deleted");
    assert!(!removed(ProviderKind::Claude, Some("ext-a"), Some("a@example.test")).await, "tombstones are per provider");
    assert!(!removed(ProviderKind::Codex, Some("a@example.test"), Some("ext-a")).await, "ids and emails do not collide");
    assert!(!removed(ProviderKind::Codex, None, None).await && !removed(ProviderKind::Codex, Some(" "), Some("")).await);

    let on_disk = std::fs::read_to_string(store.store_path()).unwrap();
    assert!(on_disk.contains("removed_login_grants") && !on_disk.contains("ext-a") && !on_disk.contains("a@example.test"), "only hashes are saved");
    let reloaded: PersistedStore = serde_json::from_str(&on_disk).unwrap();
    assert!(reloaded.is_removed_login(ProviderKind::Codex, Some("ext-a"), None));

    let mut cleared = reloaded;
    assert!(cleared.clear_removed_login(ProviderKind::Codex, Some("ext-a"), Some("a@example.test")));
    assert!(!cleared.is_removed_login(ProviderKind::Codex, Some("ext-a"), Some("a@example.test")));
    assert!(!cleared.clear_removed_login(ProviderKind::Codex, Some("ext-a"), Some("a@example.test")));
    cleanup(&store);
}

#[tokio::test]
async fn a_manual_entry_on_the_same_email_does_not_keep_a_deleted_login_importable() {
    let mut manual = account("manual", ProviderKind::Antigravity);
    (manual.source, manual.credentials, manual.email) = (AccountSource::Manual, None, Some("g@example.test".into()));
    let store = store_with(vec![manual, account("g", ProviderKind::Antigravity)]);
    assert!(store.delete_account("g").await.unwrap());
    assert!(store.is_removed_login(ProviderKind::Antigravity, None, Some("g@example.test")).await);
    cleanup(&store);
}

#[tokio::test]
async fn a_switch_that_ends_after_a_deletion_does_not_name_the_deleted_account() {
    let store = store_with(vec![account("from", ProviderKind::Codex), account("other", ProviderKind::Codex)]);
    let mut late = audit(ProviderKind::Codex, "switched", "manual", 0);
    (late.to_account_id, late.to_label) = (Some("other".into()), Some("Other".into()));
    assert!(store.delete_account("from").await.unwrap());
    store.record_switch_audit(late).await.unwrap();
    let kept = &store.snapshot().await.switch_audit[0];
    assert_eq!((kept.from_account_id.as_deref(), kept.from_label.as_deref()), (None, None));
    assert_eq!((kept.to_account_id.as_deref(), kept.to_label.as_deref()), (Some("other"), Some("Other")));
    cleanup(&store);
}

#[tokio::test]
async fn deleting_a_manual_entry_does_not_block_a_real_login() {
    let mut manual = account("manual", ProviderKind::Claude);
    (manual.source, manual.credentials) = (AccountSource::Manual, None);
    let store = store_with(vec![manual, account("c", ProviderKind::Claude)]);
    assert!(store.delete_account("manual").await.unwrap());
    assert!(store.snapshot().await.removed_login_grants.is_empty());
    assert!(store.delete_account("c").await.unwrap());
    assert!(store.is_removed_login(ProviderKind::Claude, None, Some(" C@Example.TEST ")).await, "Claude can be found without its id");
    cleanup(&store);
}

#[tokio::test]
async fn deleting_an_account_takes_its_name_out_of_the_switch_history() {
    let store = store_with(vec![account("from", ProviderKind::Codex), account("other", ProviderKind::Codex)]);
    let mut there = audit(ProviderKind::Codex, "switched", "manual", 0);
    (there.to_account_id, there.to_label) = (Some("other".into()), Some("Other".into()));
    let mut back = there.clone();
    (back.from_account_id, back.from_label, back.to_account_id, back.to_label) = (there.to_account_id.clone(), there.to_label.clone(), there.from_account_id.clone(), there.from_label.clone());
    for r in [there, back] { store.record_switch_audit(r).await.unwrap(); }
    assert!(store.delete_account("from").await.unwrap());
    let kept = store.snapshot().await.switch_audit;
    let names: Vec<_> = kept.iter().map(|r| (r.from_account_id.as_deref(), r.from_label.as_deref(), r.to_account_id.as_deref(), r.to_label.as_deref())).collect();
    assert_eq!(names, [(None, None, Some("other"), Some("Other")), (Some("other"), Some("Other"), None, None)]);
    cleanup(&store);
}

#[tokio::test]
async fn saving_a_login_lifts_its_tombstone_but_a_manual_entry_does_not() {
    let store = store_with(vec![account("a", ProviderKind::Codex)]);
    assert!(store.delete_account("a").await.unwrap());
    let removed = async || store.is_removed_login(ProviderKind::Codex, Some("ext-a"), Some("a@example.test")).await;
    assert!(removed().await);

    let mut manual = account("manual", ProviderKind::Codex);
    manual.email = Some("a@example.test".into());
    manual.credentials = None;
    store.upsert_account(manual).await.unwrap();
    assert!(removed().await, "a manual entry holds no login");

    store.upsert_account(account("b", ProviderKind::Claude)).await.unwrap();
    assert!(removed().await, "another provider's login is unrelated");

    store.upsert_account(account("a", ProviderKind::Codex)).await.unwrap();
    assert!(!removed().await);
    cleanup(&store);
}

#[tokio::test]
async fn deleting_one_workspace_does_not_block_another_on_the_same_email() {
    let mut accounts = vec![account("team", ProviderKind::Claude), account("personal", ProviderKind::Claude), account("codex", ProviderKind::Codex)];
    for a in &mut accounts { a.email = Some("Shared@example.test".into()); }
    let store = store_with(accounts);
    store.delete_account("team").await.unwrap();
    assert!(store.is_removed_login(ProviderKind::Claude, Some("ext-team"), None).await);
    assert!(!store.is_removed_login(ProviderKind::Claude, Some("ext-personal"), Some("shared@example.test")).await);
    store.delete_account("personal").await.unwrap();
    assert!(store.is_removed_login(ProviderKind::Claude, None, Some("shared@example.test")).await, "the last account on the email takes it along");
    assert!(!store.is_removed_login(ProviderKind::Codex, None, Some("shared@example.test")).await);
    cleanup(&store);
}

#[test]
fn tombstones_are_deduplicated_and_capped() {
    let mut s = PersistedStore::default();
    for _ in 0..3 { s.record_removed_login(ProviderKind::Codex, Some("same"), Some("same@example.test"), now()); }
    assert_eq!(s.removed_login_grants.len(), 2);
    for i in 0..128 { s.record_removed_login(ProviderKind::Codex, Some(&format!("id-{i}")), None, now()); }
    assert_eq!(s.removed_login_grants.len(), 128);
    assert!(!s.is_removed_login(ProviderKind::Codex, Some("same"), None), "the oldest entries go first");
    assert!(s.is_removed_login(ProviderKind::Codex, Some("id-0"), None) && s.is_removed_login(ProviderKind::Codex, Some("id-127"), None));
}

#[test]
fn stores_written_before_these_fields_still_load() {
    let old: PersistedStore = serde_json::from_value(json!({"accounts": [], "promo_events": []})).unwrap();
    assert!(old.removed_login_grants.is_empty() && old.switch_audit.is_empty());
    let saved = as_json(&old);
    assert!(saved.get("removed_login_grants").is_none() && saved.get("switch_audit").is_none(), "empty lists are not written");
}

// --- Weekly usage ledger ---

fn ledger_after(steps: &[(f64, Option<i64>, i64)]) -> f64 {
    let (mut ledgers, mut acc) = (HashMap::new(), account("a", ProviderKind::Codex));
    for &(used, resets_in_hours, at_hours) in steps {
        let mut w = weekly(100.0 - used, 0);
        w.resets_at = resets_in_hours.map(|h| now() + Duration::hours(h));
        acc.windows = vec![w];
        record_account_usage_delta(&mut ledgers, &acc, now() + Duration::hours(at_hours));
    }
    ledgers["a"].daily_deltas.iter().map(|d| d.used_pct_delta).sum()
}

#[test]
fn a_mid_window_drop_only_moves_the_baseline() {
    // A plan upgrade: 60% of the small plan becomes 12% of the large one in the same window.
    assert_eq!(ledger_after(&[(60.0, Some(100), 0), (12.0, Some(100), 1)]), 0.0);
    assert_eq!(ledger_after(&[(60.0, Some(100), 0), (12.0, Some(100), 1), (15.0, Some(100), 2)]), 3.0, "later use counts from the new baseline");
    assert_eq!(ledger_after(&[(60.0, Some(100), 0), (12.0, Some(111), 1)]), 0.0, "a reset time that moved less than 12h is the same window");
    assert_eq!(ledger_after(&[(60.0, Some(100), 0), (12.0, None, 1)]), 0.0, "a missing reset time is not a rollover before the old one is due");
}

#[test]
fn a_real_rollover_charges_the_new_window() {
    assert_eq!(ledger_after(&[(60.0, Some(1), 0), (12.0, Some(169), 2)]), 12.0);
    assert_eq!(ledger_after(&[(60.0, Some(1), 0), (4.0, None, 2)]), 4.0, "the old window ended and the new one has no reset time yet");
    assert_eq!(ledger_after(&[(60.0, Some(1), 0), (0.0, Some(169), 2)]), 0.0);
}

proptest! {
    /// Inside one window the ledger equals the climbs and never charges a drop.
    #[test]
    fn ledger_counts_only_increases_within_a_window(used in prop::collection::vec(0u32..=100, 1..12)) {
        let steps: Vec<_> = used.iter().map(|&u| (f64::from(u), Some(100), 1)).collect();
        let climbs: u32 = used.windows(2).map(|p| p[1].saturating_sub(p[0])).sum();
        prop_assert!((ledger_after(&steps) - f64::from(climbs.min(100))).abs() < 0.01);
    }
}

// --- Elapsed windows ---

#[test]
fn an_elapsed_window_counts_as_refilled() {
    let mut w = weekly(0.0, 1);
    let reset = w.resets_at.unwrap();
    assert!(!w.is_elapsed_at(reset - Duration::seconds(1)) && w.is_elapsed_at(reset) && w.is_elapsed_at(reset + Duration::days(30)));
    assert_eq!((w.effective_remaining_pct_at(reset - Duration::seconds(1)), w.effective_remaining_pct_at(reset)), (Some(0.0), Some(100.0)));
    w.remaining_percent = None;
    w.used_percent = Some(70.0);
    assert_eq!(w.effective_remaining_pct_at(now()), Some(30.0));
    w.used_percent = Some(f64::NAN);
    assert_eq!((w.effective_remaining_pct_at(now()), w.effective_remaining_pct_at(reset)), (None, Some(100.0)));
    w.resets_at = None;
    assert!(!w.is_elapsed_at(now()));
}

#[test]
fn an_empty_account_whose_login_stopped_working_still_asks_for_failover() {
    let mut acc = account("c", ProviderKind::Codex);
    acc.windows = vec![weekly(0.0, -1)];
    assert!(!is_account_depleted_for_failover_at(&acc, None, now()), "its week is over, so it refilled");
    acc.last_error = Some("HTTP 401 Unauthorized".into());
    assert!(is_account_depleted_for_failover_at(&acc, None, now()), "no sync can confirm the refill");
    acc.last_error = Some("HTTP 429 Too Many Requests".into());
    assert!(!is_account_depleted_for_failover_at(&acc, None, now()));
}

#[test]
fn each_window_refills_on_its_own_before_the_pool_minimum() {
    let quota = |session: (f64, i64), week: (f64, i64)| {
        let mut acc = account("c", ProviderKind::Claude);
        acc.plan = Some("Pro".into());
        acc.windows = vec![window("five_hour", "Session (5h)", session.0, 18_000, session.1), window("seven_day", "Weekly (7d)", week.0, WEEK_SECS, week.1)];
        let q = resolve_record_model_quota_at(&acc, Some("claude-opus-5-6"), now());
        assert_eq!(is_account_depleted_for_failover_at(&acc, Some("claude-opus-5-6"), now()), q.depleted);
        (q.remaining_pct, q.depleted)
    };
    assert_eq!(quota((0.0, -1), (40.0, 72)), (Some(40.0), false), "only the session refilled");
    assert_eq!(quota((0.0, 2), (0.0, -1)), (Some(0.0), true), "a refilled week does not lift a live session limit");
    assert_eq!(quota((0.0, -1), (0.0, 72)), (Some(0.0), true));
    assert_eq!(quota((0.0, -1), (0.0, -1)), (Some(100.0), false));
}

#[test]
fn the_snapshot_reader_for_the_bot_gate_stays_raw() {
    let mut acc = account("c", ProviderKind::Codex);
    acc.windows = vec![weekly(0.0, -1)];
    assert!(resolve_record_model_quota(&acc, None).depleted);
    assert!(!resolve_record_model_quota_at(&acc, None, now()).depleted);
}

#[test]
fn a_dead_login_is_not_recommended_as_refilled() {
    let recommended = |error: Option<&str>, remaining| {
        let mut acc = account("a", ProviderKind::Codex);
        (acc.last_synced_at, acc.last_error) = (Some(now()), error.map(Into::into));
        acc.windows = vec![weekly(remaining, -1)];
        dashboard(acc).recommendations.first().map(|r| r.weekly_remaining)
    };
    assert_eq!(recommended(None, 0.0), Some(Some(100.0)));
    assert_eq!(recommended(Some("HTTP 429 Too Many Requests"), 0.0), Some(Some(100.0)), "a busy server says nothing about the login");
    assert_eq!(recommended(Some("HTTP 401 Unauthorized"), 0.0), None);
    assert_eq!(recommended(Some("HTTP 401 Unauthorized"), 40.0), Some(Some(40.0)), "the last known number stands");
}

#[test]
fn an_elapsed_weekly_window_does_not_ask_for_a_banked_reset() {
    let build = |resets_in_hours| {
        let mut acc = account("a", ProviderKind::Codex);
        (acc.plan, acc.last_synced_at) = (Some("Pro".into()), Some(now()));
        acc.windows = vec![weekly(0.0, resets_in_hours)];
        acc.api_banked_resets = vec![serde_json::from_value(json!({"id": "g", "label": "Banked Reset", "expires_at": now() + Duration::hours(20), "source": "codex_api"})).unwrap()];
        dashboard(acc)
    };
    let (live, elapsed) = (build(72), build(-1));
    let (live, elapsed) = (&live.recommendations[0], &elapsed.recommendations[0]);
    assert_eq!((live.weekly_remaining, elapsed.weekly_remaining), (Some(0.0), Some(100.0)));
    assert!(live.headline.contains("ready to trigger") && live.action_tip.starts_with("Trigger a Banked Reset"), "{live:?}");
    assert!(!elapsed.headline.contains("ready to trigger") && elapsed.action_tip.starts_with("Exhaust your current quota first"), "{elapsed:?}");
}

// --- Independent Antigravity pools ---

#[test]
fn antigravity_pools_do_not_block_each_other() {
    for (acc, gemini_ok, claude_ok) in [
        (antigravity((0.0, 80.0), (90.0, 70.0)), false, true),
        (antigravity((90.0, 70.0), (0.0, 80.0)), true, false),
        (antigravity((90.0, 0.0), (90.0, 70.0)), false, true),
        (antigravity((90.0, 70.0), (90.0, 0.0)), true, false),
        (antigravity((90.0, 70.0), (60.0, 50.0)), true, true),
        (antigravity((0.0, 70.0), (0.0, 50.0)), false, false),
    ] {
        let dash = dashboard(acc.clone());
        for (model, usable) in [("gemini-4-neon", gemini_ok), ("claude-opus-5-6", claude_ok), ("claude-sonnet-5-6", claude_ok), ("claude-opus-5-6-high", claude_ok)] {
            for q in [resolve_record_model_quota_at(&acc, Some(model), now()), resolve_model_quota_at(&dash.accounts[0], Some(model), now())] {
                assert_eq!((q.is_known, q.depleted), (true, !usable), "{model}: {q:?}");
            }
        }
        assert_eq!(is_account_depleted_for_failover_at(&acc, None, now()), !gemini_ok && !claude_ok);
        assert_eq!(dash.recommendations.len(), usize::from(gemini_ok || claude_ok), "one usable pool is enough to recommend the account");
        for rec in &dash.recommendations {
            assert!(rec.session_remaining.is_some_and(|p| p > 1.0) && rec.weekly_remaining.is_some_and(|p| p > 1.0), "{rec:?}");
        }
    }
}

#[test]
fn an_elapsed_antigravity_window_refills_only_its_own_pool() {
    let mut acc = antigravity((0.0, 80.0), (0.0, 70.0));
    acc.windows[0].resets_at = Some(now() - Duration::minutes(1));
    assert_eq!(resolve_record_model_quota_at(&acc, Some("gemini-4-neon"), now()).remaining_pct, Some(80.0));
    assert!(resolve_record_model_quota_at(&acc, Some("claude-sonnet-5-6"), now()).depleted);
}

proptest! {
    /// Asking for one family never depends on the other family's numbers.
    #[test]
    fn a_model_quota_reads_only_its_own_pool(g in (0.0..=100.0f64, 0.0..=100.0f64), c in (0.0..=100.0f64, 0.0..=100.0f64)) {
        let acc = antigravity(g, c);
        for (model, (session, week)) in [("gemini-4-neon", g), ("claude-opus-5-6", c)] {
            let q = resolve_record_model_quota_at(&acc, Some(model), now());
            prop_assert!((q.remaining_pct.unwrap() - session.min(week)).abs() < 1e-9);
        }
    }
}

// --- Switch audit ---

fn audit(provider: ProviderKind, outcome: &str, reason: &str, mins: i64) -> AccountSwitchAuditRecord {
    AccountSwitchAuditRecord {
        timestamp: now() + Duration::minutes(mins), provider,
        from_account_id: Some("from".into()), from_label: Some("From".into()), to_account_id: None, to_label: None,
        outcome: outcome.into(), reason: Some(reason.into()), verified: false,
    }
}

#[test]
fn repeated_skips_are_folded_for_fifteen_minutes() {
    use ProviderKind::{Claude, Codex};
    let mut s = PersistedStore::default();
    assert!(s.record_switch_audit(audit(Codex, "skipped", "no candidate", 0)));
    assert!(!s.record_switch_audit(audit(Codex, "skipped", "no candidate", 1)));
    assert!(s.record_switch_audit(audit(Claude, "skipped", "no candidate", 2)));
    assert!(!s.record_switch_audit(audit(Codex, "skipped", "no candidate", 14)), "another provider's skip in between does not matter");
    assert!(s.record_switch_audit(audit(Codex, "skipped", "no candidate", 15)));
    assert!(s.record_switch_audit(audit(Codex, "skipped", "cooldown", 16)), "a new reason is news");
    assert!(s.record_switch_audit(audit(Codex, "switched", "depleted", 17)));
    assert!(s.record_switch_audit(audit(Codex, "switched", "depleted", 18)), "real switches are never folded");
    assert!(s.record_switch_audit(audit(Codex, "skipped", "cooldown", 19)), "the same skip after a switch is a new event");
    assert_eq!(s.switch_audit.len(), 7);
}

#[test]
fn a_failover_that_keeps_failing_takes_one_slot() {
    use ProviderKind::{Claude, Codex};
    let mut s = PersistedStore::default();
    s.record_switch_audit(audit(Codex, "switched", "manual", 0));
    s.record_switch_audit(audit(Claude, "switched", "manual", 1));
    for i in 0..100 { assert!(s.record_switch_audit(audit(Codex, "failed", "auto_failover: keychain", 5 * i + 5))); }
    let seen: Vec<_> = s.switch_audit.iter().map(|r| (r.provider, r.outcome.as_str())).collect();
    assert_eq!(seen, [(Codex, "switched"), (Claude, "switched"), (Codex, "failed")]);
    assert_eq!(s.switch_audit[2].timestamp, now() + Duration::minutes(500), "the latest failure is the one shown");
    s.record_switch_audit(audit(Codex, "failed", "manual: 401", 501));
    assert_eq!(s.switch_audit.len(), 4, "a different failure is news");
}

#[tokio::test]
async fn switch_audit_is_capped_saved_and_summarized() {
    let store = store_with(vec![account("from", ProviderKind::Codex)]);
    assert_eq!(store.snapshot().await.auto_failover_status_summary(), AutoFailoverStatusSummary::default());
    for i in 0..70 { assert!(store.record_switch_audit(audit(ProviderKind::Codex, "switched", &format!("r{i}"), i)).await.unwrap()); }
    assert!(store.record_switch_audit(audit(ProviderKind::Claude, "skipped", "no candidate", 70)).await.unwrap());
    let generation = store.generation();
    assert!(!store.record_switch_audit(audit(ProviderKind::Claude, "skipped", "no candidate", 71)).await.unwrap());
    assert_eq!(store.generation(), generation, "a folded skip does not write");
    store.set_auto_failover_codex(true).await.unwrap();

    let saved: PersistedStore = serde_json::from_str(&std::fs::read_to_string(store.store_path()).unwrap()).unwrap();
    assert_eq!(saved.switch_audit.len(), 64);
    let summary = saved.auto_failover_status_summary();
    assert_eq!(summary.enabled_providers, [ProviderKind::Codex]);
    assert_eq!((summary.last_provider, summary.last_outcome.as_deref(), summary.last_reason.as_deref()), (Some(ProviderKind::Claude), Some("skipped"), Some("no candidate")));
    assert_eq!((summary.last_event_at, summary.last_from_label.as_deref(), summary.last_to_label, summary.last_verified), (Some(now() + Duration::minutes(70)), Some("From"), None, Some(false)));
    assert_eq!((summary.recent_events[1].reason.as_deref(), summary.recent_events[63].reason.as_deref()), (Some("r69"), Some("r7")), "newest first");
    cleanup(&store);
}

// --- Pricing ---

#[test]
fn token_cost_follows_the_published_price_per_model() {
    const M: u64 = 1_000_000;
    for (model, input, output, cache_read, cache_write) in [
        ("claude-fable-5-2", 8.0, 40.0, 0.2, 10.0),
        ("claude-fable-5-1", 10.0, 50.0, 0.25, 12.5),
        ("claude-fable-5", 10.0, 50.0, 1.0, 12.5),
        ("claude-opus-5-6", 4.0, 20.0, 0.2, 5.0),
        ("claude-opus-5-5", 4.0, 20.0, 0.2, 5.0),
        ("claude-opus-4-6-thinking", 5.0, 25.0, 0.5, 6.25),
        ("claude-sonnet-5-6", 2.0, 10.0, 0.1, 2.5),
        ("claude-sonnet-4-6", 3.0, 15.0, 0.3, 3.75),
        ("claude-haiku-5-5", 0.1, 0.5, 0.01, 0.125),
        ("claude-haiku-4-5-20251001", 1.0, 5.0, 0.1, 1.25),
        ("Claude-Opus-5-6", 4.0, 20.0, 0.2, 5.0),
        ("gpt-6.2-astra", 8.0, 40.0, 0.4, 10.0),
        ("gemini-4-neon", 3.0, 15.0, 0.15, 3.0),
    ] {
        for (counts, expected) in [([M, 0, 0, 0], input), ([0, M, 0, 0], output), ([0, 0, M, 0], cache_read), ([0, 0, 0, M], cache_write), ([M, M, M, M], input + output + cache_read + cache_write)] {
            let provider = if model.starts_with("gpt") { ProviderKind::Codex } else if model.starts_with("gemini") { ProviderKind::Antigravity } else { ProviderKind::Claude };
            let cost = estimate_cost_usd(provider, model, counts, 1.0, false);
            assert!((cost - expected).abs() < 1e-9, "{model} {counts:?}: {cost} != {expected}");
        }
    }
    assert_eq!(estimate_cost_usd(ProviderKind::Claude, "claude-opus-5-6", [0; 4], 1.0, false), 0.0);
}
