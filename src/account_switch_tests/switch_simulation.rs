use super::*;
use chrono::Duration as Span;
use proptest::{sample::select, strategy::{Strategy, ValueTree}, test_runner::{Config, RngAlgorithm, RngSeed, TestRunner}};
use std::collections::BTreeMap;

const START: DateTime<Utc> = DateTime::from_timestamp(4_102_444_800, 0).unwrap();

// The fixture stores a session and a week together for each independent pool.
fn card(p: f64) -> u8 {
    if p == 0.0 { 0 } else { (p + 0.5).floor().max(1.0) as u8 }
}

fn meter(a: &AccountRecord) -> Option<u8> {
    a.windows.as_chunks::<2>().0.iter().try_fold(0, |best, pool| {
        Some(best.max(pool.iter().filter_map(|w| w.remaining_percent.map(card)).min()?))
    })
}

fn available(a: &AccountRecord) -> Option<f64> {
    a.windows.as_chunks::<2>().0.iter().filter_map(|pool| {
        Some(pool[0].remaining_percent?.min(pool[1].remaining_percent?))
    }).max_by(f64::total_cmp)
}

fn event(s: &PersistedStore, now: DateTime<Utc>, from: usize, to: Option<usize>, reason: &str) -> AccountSwitchAuditRecord {
    AccountSwitchAuditRecord {
        timestamp: now, provider: s.accounts[from].provider, from_account_id: Some(s.accounts[from].id.clone()),
        from_label: None, to_account_id: to.map(|i| s.accounts[i].id.clone()), to_label: None,
        outcome: if to.is_some() { "switched" } else { "skipped" }.into(), reason: Some(reason.into()), verified: to.is_some(),
    }
}

#[derive(Debug, PartialEq)]
enum Decision {
    Stay,
    Switch(usize),
    NoSpare(String, DateTime<Utc>, bool),
}

async fn look(s: &mut PersistedStore, now: DateTime<Utc>, from: usize, hand: Option<usize>) -> Decision {
    let active = hand.unwrap_or(from);
    let provider = s.accounts[active].provider;
    // The activation guard uses wall time. The audit, pause and window deadlines use simulated time.
    let wall = Utc::now();
    for a in &mut s.accounts {
        // A failed spare observation in this fixture has no recent good sample for the offline fallback.
        a.last_synced_at = Some(if a.last_error.is_some() { wall - Span::minutes(31) } else { wall });
    }
    let store = Store::test_fixture(std::mem::take(s));
    if let Some(to) = hand {
        let snap = store.read_arc();
        let hold = should_hold_manual_switch(&snap.accounts[to], snap.auto_failover.threshold_percent, now);
        store.record_switch(event(&snap, now, from, hand, "manual"), hold, None).await.unwrap();
    }
    release_recovered_switch_holds(&store, provider).await;
    let snap = store.read_arc();
    let source = &snap.accounts[active];
    let mut decision = Decision::Stay;
    if !snap.auto_failover_enabled(provider) {
        // A pending automatic check must also be rejected if the user turned switching off.
        let target = &snap.accounts[(active + 1) % snap.accounts.len()];
        let check = VerifiedSwitch { wait_for_idle: false, policy: None, marks: &[], from: &source.id, target, model: None };
        assert!(guard_failover_activation(&store, target, Some(&check)).await.is_err());
    } else if let Some(limit) = model_limit(&snap, &source.id, now, None)
        && remaining_pause(&snap, provider, now, Some(limit.percent)).is_zero()
    {
        assert_eq!(meter(source), Some(limit.percent));
        assert_eq!(limit.window.remaining_percent.map(card), Some(limit.percent));
        let mut cache = (*snap).clone();
        for a in &mut cache.accounts {
            a.last_synced_at = Some(now);
            if a.last_error.as_deref() == Some("timeout") { a.last_error = None; }
        }
        let dash = advisor::build_dashboard_at(&cache, NewsSnapshot::default(), "en", now);
        let cur = dash.accounts.iter().find(|a| a.id == source.id).unwrap();
        let rule = BackupRule::new(snap.auto_failover.threshold_percent, limit.percent);
        let mut checked = HashSet::new();
        let backup = checked_failover_backup(&cache, cur, now, rule, &NewsSnapshot::default(), |id| {
            assert!(checked.insert(id.clone()));
            let fresh = snap.accounts.iter().find(|a| a.id == id).unwrap();
            std::future::ready((fresh.last_error.as_deref() != Some("timeout")).then(|| fresh.clone()))
        }).await;
        if let Some(target) = backup {
            let check = VerifiedSwitch { wait_for_idle: false, policy: None, marks: &[], from: &source.id, target: &target, model: None };
            assert!(checked.contains(&target.id));
            assert!(guard_failover_activation(&store, &target, Some(&check)).await.unwrap().is_some());
            let to = snap.accounts.iter().position(|a| a.id == target.id).unwrap();
            store.record_switch(event(&snap, now, active, Some(to), "auto_failover"), false, None).await.unwrap();
            decision = Decision::Switch(to);
        } else {
            let audit = event(&snap, now, active, None, "auto_failover: no_backup");
            let sent = store.record_switch(audit, false, Some(switch_report_key(limit))).await.unwrap();
            decision = Decision::NoSpare(limit.window.id.clone(), limit.window.resets_at.unwrap(), sent);
        }
    }
    *s = store.snapshot().await;
    if store.generation() > 0 { std::fs::remove_file(store.store_path()).unwrap(); }
    decision
}

async fn simulate_day(provider: ProviderKind, threshold: u8, day: u64, faults: &mut BTreeMap<&'static str, String>) {
    let seed = 0x5eed_0000 + 1000 * provider as u64 + 10 * u64::from(threshold) + day;
    let mut rng = TestRunner::new(Config {
        rng_seed: RngSeed::Fixed(seed), rng_algorithm: RngAlgorithm::ChaCha, failure_persistence: None, ..Config::default()
    });
    let count = 2 + day as usize % 3;
    let pools: usize = if provider == ProviderKind::Antigravity { 2 } else { 1 };
    let reserve = [0., 7., 15.][day as usize / 3];
    let start = START;
    let mut s = PersistedStore {
        auto_failover: AutoFailoverSettings { enabled: true, codex: true, claude: true, antigravity: true, threshold_percent: threshold },
        protected_capacity: vec![ProtectedCapacityPolicy { provider, protected_pct: reserve, protected_until: None, note: None }],
        ..Default::default()
    };
    let mut levels = [[100.0_f64; 4]; 4];
    for (i, row) in levels.iter_mut().enumerate().take(count) {
        let mut a = account(&i.to_string(), provider);
        a.email = Some(format!("{i}@example.test"));
        a.credentials.as_mut().unwrap().expires_at = None;
        a.credentials.as_mut().unwrap().external_account_id = Some(a.id.clone());
        for (j, level) in row.iter_mut().enumerate().take(pools * 2) {
            let pool = if pools == 1 { "main" } else if j < 2 { "gemini" } else { "3p" };
            let (name, minutes): (&str, i64) = if j % 2 == 0 { ("session", 300) } else { ("weekly", 10080) };
            let reset = (1..=minutes).new_tree(&mut rng).unwrap().current();
            *level = select(vec![0., 0.4, 1.49, 3., 5., 6., 10., 19.99, 20., 50., 100.]).new_tree(&mut rng).unwrap().current();
            a.windows.push(qwin(&format!("{pool}-{name}"), name, Some(minutes as u64 * 60), *level, Some(start + Span::minutes(reset))));
        }
        s.accounts.push(a);
    }
    let mut now = start;
    let (mut active, mut held, mut paused_until) = (0usize, false, start);
    let (mut previous, mut switches) = (None, 0);
    let mut provider_on = true;
    let (mut reported, mut depleted) = (HashSet::new(), HashSet::new());
    let steps = (select(vec![1i64, 4, 5, 10, 30, 60, 90]), 0..count, 0u8..20, 0..pools,
        0u8..40, 0u8..12, 0..count, 0..(pools * 2));
    while now < start + Span::days(1) {
        let (minutes, i, action, pool, burn, error, hidden, window) = steps.new_tree(&mut rng).unwrap().current();
        for (idx, a) in s.accounts.iter_mut().enumerate() {
            for (j, w) in a.windows.iter_mut().enumerate() {
                let reset = w.resets_at.as_mut().unwrap();
                let level = &mut levels[idx][j];
                if *reset <= now {
                    *reset += Span::seconds(w.window_seconds.unwrap() as i64);
                    *level = 100.;
                    if previous == Some(idx) { previous = None; }
                }
                if idx == active && j / 2 == pool {
                    *level = (*level - f64::from(burn) / if j % 2 == 0 { 1. } else { 12. }).max(0.);
                }
                w.remaining_percent = (error > 2 || (idx, j) != (hidden, window)).then_some(*level);
                w.used_percent = w.remaining_percent.map(|p| 100. - p);
                if card(*level) <= threshold { depleted.insert((idx, j, *reset)); }
            }
            a.last_error = match error {
                3 if idx == i => Some("timeout".into()),
                4 if idx == i => Some("HTTP 429".into()),
                5 if idx == i && idx != active => Some("HTTP 401".into()),
                _ => None,
            };
        }
        let a = &mut s.accounts[i];
        match action {
            0 => s.auto_failover.enabled = !s.auto_failover.enabled,
            1 if i != active => a.enabled = !a.enabled,
            2 if i != active => a.credentials = None,
            3 if i != active => {
                a.billing.auto_renew = false;
                a.billing.renewal_source = Some("api".into());
                a.billing.subscription_ends_at = Some(DateTime::UNIX_EPOCH);
            }
            7 => {
                provider_on = !provider_on;
                match provider {
                    ProviderKind::Codex => s.auto_failover.codex = provider_on,
                    ProviderKind::Claude => s.auto_failover.claude = provider_on,
                    ProviderKind::Antigravity => s.auto_failover.antigravity = provider_on,
                }
            }
            _ => {}
        }
        let hand = ((4..=6).contains(&action) && i != active && a.enabled && a.credentials.is_some()
            && a.last_error.is_none() && a.billing.subscription_ends_at.is_none()).then_some(i);
        let from = active;
        if let Some(to) = hand {
            active = to;
            previous = None;
            held = meter(&s.accounts[to]).is_some_and(|p| p > 0 && p <= threshold);
        }
        let source = &s.accounts[active];
        let pct = meter(source);
        let fresh = source.last_error.is_none();
        if fresh && (pct == Some(0) || available(source).is_some_and(|r| card(r) > threshold)) { held = false; }
        let due = s.auto_failover.enabled && provider_on && (now >= paused_until && !held || pct == Some(0)) && pct.is_some_and(|p| p <= threshold);
        let eligible: Vec<_> = s.accounts.iter().enumerate().filter_map(|(idx, b)| {
            let rest = available(b)? - reserve;
            (idx != active && !(previous == Some(idx) && meter(b).is_some_and(|p| p <= threshold)) && b.enabled && b.credentials.is_some() && b.last_error.is_none()
                && b.billing.subscription_ends_at.is_none() && rest > 5.
                && (pct == Some(0) || rest >= f64::from(2 * threshold))).then_some(idx)
        }).collect();
        let result = look(&mut s, now, from, hand).await;
        let trace = || format!("{provider:?} threshold={threshold} seed={seed} minute={} active={active} pct={pct:?} held={held} eligible={eligible:?} result={result:?}", (now - start).num_minutes());
        assert_eq!(s.manual_switch_holds.get(&provider), held.then_some(&s.accounts[active].id), "{}", trace());
        match &result {
            Decision::Stay => assert!(!due, "{}", trace()),
            Decision::Switch(to) => {
                assert!(due && eligible.contains(to), "{}", trace());
                if previous == Some(*to) { faults.entry("return without reset").or_insert_with(trace); }
                previous = Some(active);
                switches += 1;
                paused_until = now + Span::minutes(5);
                active = *to;
            }
            Decision::NoSpare(id, reset, sent) => {
                assert!(due && eligible.is_empty(), "{}", trace());
                let key = (active, id.clone(), *reset);
                if *sent {
                    if !reported.insert(key) { faults.entry("duplicate report").or_insert_with(trace); }
                } else if !reported.contains(&key) {
                    faults.entry("missed window").or_insert_with(trace);
                }
            }
        }
        now += Span::minutes(minutes);
    }
    if switches > 0 && switches > depleted.len() {
        faults.entry("daily switch count").or_insert_with(|| format!("{provider:?} threshold={threshold} seed={seed} switches={switches} windows={}", depleted.len()));
    }
}

#[tokio::test]
async fn random_days() {
    let mut faults = BTreeMap::new();
    for provider in SWITCH_PROVIDERS {
        for threshold in [0u8, 1, 3, 5, 10] {
            for day in 0..9 {
                simulate_day(provider, threshold, day, &mut faults).await;
            }
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

#[tokio::test]
async fn no_return_before_reset() {
    let mut s = switching_store(ProviderKind::Codex, 10, 6.);
    let mut third = account("third", ProviderKind::Codex);
    third.windows = s.accounts[1].windows.clone();
    third.credentials.as_mut().unwrap().expires_at = None;
    third.credentials.as_mut().unwrap().external_account_id = Some("third".into());
    s.accounts.push(third);
    for a in &mut s.accounts {
        a.windows[0].resets_at = Some(START + Span::days(1));
        a.windows.push(qwin("five_hour", "Session", Some(18000), 100., Some(START + Span::hours(5))));
    }
    for (minute, from, remaining, to) in [(0, 0, 20., 1), (4, 1, 0., 2)] {
        s.accounts[1].windows[0].remaining_percent = Some(remaining);
        s.accounts[1].windows[0].used_percent = Some(100. - remaining);
        s.accounts[2].enabled = minute >= 4;
        assert_eq!(look(&mut s, START + Span::minutes(minute), from, None).await, Decision::Switch(to));
    }
}

#[tokio::test]
async fn one_report_per_window() {
    let mut s = switching_store(ProviderKind::Codex, 5, 5.);
    s.accounts[1].enabled = false;
    let (week, session) = (START + Span::days(1), START + Span::hours(5));
    s.accounts[0].windows[0].resets_at = Some(week);
    s.accounts[0].windows.push(qwin("five_hour", "Session", Some(18000), 20., Some(session)));
    assert_eq!(look(&mut s, START, 0, None).await, Decision::NoSpare("weekly".into(), week, true));

    let mut second = s.clone();
    second.accounts[0].windows[1] = qwin("five_hour", "Session", Some(18000), 0., Some(session));
    let other_window = look(&mut second, START + Span::minutes(1), 0, None).await;

    s.auto_failover.threshold_percent = 0;
    assert_eq!(look(&mut s, START + Span::minutes(1), 0, None).await, Decision::Stay);
    s.accounts[0].windows[0] = qwin("weekly", "Weekly", Some(604800), 0., Some(week));
    let same_window = look(&mut s, START + Span::minutes(2), 0, None).await;
    assert_eq!([other_window, same_window], [
        Decision::NoSpare("five_hour".into(), session, true),
        Decision::NoSpare("weekly".into(), week, false),
    ]);
}

#[tokio::test]
async fn other_pool_refills_during_same_week() {
    let mut s = switching_store(ProviderKind::Antigravity, 1, 1.);
    s.accounts[1].enabled = false;
    let week = START + Span::days(1);
    let mut alerts = Vec::new();
    for (minute, remaining, reset) in [(0, 0., 1), (1, 100., 301), (2, 0., 301)] {
        s.accounts[0].windows = vec![
            qwin("gemini-session", "Session", Some(18000), 100., Some(START + Span::hours(5))),
            qwin("gemini-weekly", "Weekly", Some(604800), 1., Some(week)),
            qwin("3p-session", "Session", Some(18000), remaining, Some(START + Span::minutes(reset))),
            qwin("3p-weekly", "Weekly", Some(604800), 100., Some(week)),
        ];
        if let Decision::NoSpare(id, deadline, true) = look(&mut s, START + Span::minutes(minute), 0, None).await {
            alerts.push((id, deadline));
        }
    }
    assert_eq!(alerts, [("gemini-weekly".to_owned(), week)]);
}
