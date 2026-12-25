//! Rust 1.101.0 contracts, and property tests for the rules behind bugs this repository has already fixed once.
//!
//! `nocap` has no library target, so the modules under test are compiled in directly and their own unit tests run in
//! this binary too. To run only the tests below, filter by `quota::`, `store_sync::`, `vault_archive::` or `toolchain::`.
//! Seeds are fixed, fixtures are synthetic, and files only go to temporary directories: the tests below never open the
//! user's real store, vault, Keychain or transcripts.
//!
//! Tests named `known_defect_*` fail today and are ignored. Remove `#[ignore]` together with the defect.
#![allow(dead_code)]

#[path = "../src/advisor.rs"]
mod advisor;
#[path = "../src/analytics.rs"]
mod analytics;
#[path = "../src/api_credits.rs"]
mod api_credits;
#[path = "../src/local_isolation.rs"]
mod local_isolation;
#[path = "../src/models.rs"]
mod models;
#[path = "../src/perks.rs"]
mod perks;
#[path = "../src/providers/mod.rs"]
mod providers;
#[path = "../src/recap.rs"]
mod recap;
#[path = "../src/routing.rs"]
mod routing;
#[path = "../src/session_rich.rs"]
mod session_rich;
#[path = "../src/sessions.rs"]
mod sessions;
#[path = "../src/store.rs"]
mod store;
#[path = "../src/vault.rs"]
mod vault;

/// The one harness type that `sessions` names. Compiling the real harness would pull in most of the crate.
mod harness {
    pub mod ws {
        #[derive(Debug, PartialEq, Eq)]
        pub struct SessionStamp {
            pub path: std::path::PathBuf,
            pub modified: std::time::SystemTime,
            pub len: u64,
            pub identity: (u64, u64),
            pub active_run: bool,
        }
    }
}

use proptest::{prelude::*, test_runner::{RngAlgorithm, RngSeed}};
use std::{fs, path::PathBuf};

/// Fixed seed and no regression files: a failure replays as is, and a run leaves nothing in the repository.
fn cases(count: u32) -> ProptestConfig {
    ProptestConfig {
        rng_seed: RngSeed::Fixed(0x1010_2024_5eed),
        rng_algorithm: RngAlgorithm::ChaCha,
        failure_persistence: None,
        fork: false,
        timeout: 0,
        ..ProptestConfig::with_cases(count)
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nocap-opus56-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, rel: &str) -> PathBuf { self.0.join(rel) }
    fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

/// Dashboard scoring, execution planning, Banked Resets and protected capacity.
mod quota {
    use super::cases;
    use crate::{
        advisor::build_dashboard_at,
        models::{AccountSource::{LocalAuto, Manual, OAuth}, ProviderKind::{Antigravity, Claude, Codex}, *},
        providers::new_account,
        routing::{
            RoutingQuery, is_account_depleted_for_failover_at, plan_execution, resolve_record_model_quota_at,
            simulate_dashboard_at_offset,
        },
    };
    use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
    use proptest::{collection::vec, option, prelude::*, sample::{Index, select}};
    use serde_json::{Value, json};
    use std::collections::{BTreeMap, HashMap};

    /// At or below this percentage a meter counts as empty.
    const EMPTY: f64 = 1.0;
    const DEAD_LOGIN: &str = "HTTP 401 Unauthorized";

    fn now() -> DateTime<Utc> { Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap() }
    fn mins(m: i64) -> DateTime<Utc> { now() + Duration::minutes(m) }
    fn today() -> NaiveDate { now().with_timezone(&Local).date_naive() }
    fn iso(days: i64) -> String { (today() + Duration::days(days)).format("%Y-%m-%d").to_string() }

    /// One provider meter as the last poll reported it. `resets_in` is in minutes.
    #[derive(Debug, Clone, Copy)]
    struct Gauge { remaining: Option<f64>, used: Option<f64>, resets_in: Option<i64> }

    impl Gauge {
        /// What the numbers alone say. A non-finite one is no reading, and one out of range stops at the bound.
        fn reported(self) -> Option<f64> {
            let finite = |p: Option<f64>| p.filter(|p| p.is_finite());
            finite(self.remaining).or_else(|| finite(self.used).map(|u| 100.0 - u)).map(|p| p.clamp(0.0, 100.0))
        }
        /// A passed reset means a full meter, unless the login is dead and no poll can confirm the refill.
        fn reads(self, dead: bool) -> Option<f64> {
            if !dead && self.resets_in.is_some_and(|m| m <= 0) { Some(100.0) } else { self.reported() }
        }
        fn window(self, id: &str, label: &str, window_seconds: Option<u64>) -> QuotaWindow {
            QuotaWindow {
                id: id.into(), label: label.into(), remaining_percent: self.remaining, used_percent: self.used,
                window_seconds, resets_at: self.resets_in.map(mins), extra_note: None,
            }
        }
    }

    /// Meters that limit the same models. Only Antigravity has a second pool and per-model buckets.
    #[derive(Debug, Clone, Copy, Default)]
    struct Pool { session: Option<Gauge>, weekly: Option<Gauge>, bucket: Option<Gauge> }

    impl Pool {
        fn gauges(&self) -> impl Iterator<Item = Gauge> { [self.session, self.weekly, self.bucket].into_iter().flatten() }
        fn is_absent(&self) -> bool { self.gauges().next().is_none() }
        /// (5h, weekly) as the advisor judges them. A per-model bucket stands in for a missing 5h meter.
        fn reads(&self, dead: bool) -> (Option<f64>, Option<f64>) {
            (self.session.or(self.bucket).and_then(|g| g.reads(dead)), self.weekly.and_then(|g| g.reads(dead)))
        }
        /// Some meter is at 0%, so nothing can run on this pool.
        fn is_dry(&self, dead: bool) -> bool { self.gauges().any(|g| g.reads(dead).is_some_and(|p| p <= EMPTY)) }
        /// Every meter is readable and has quota left, so a launch can be promised.
        fn is_open(&self, dead: bool) -> bool {
            !self.is_absent() && self.gauges().all(|g| g.reads(dead).is_some_and(|p| p > EMPTY))
        }
        fn map(self, f: impl Fn(Gauge) -> Gauge) -> Self {
            Self { session: self.session.map(&f), weekly: self.weekly.map(&f), bucket: self.bucket.map(&f) }
        }
        fn windows(&self, provider: ProviderKind, second: bool) -> Vec<QuotaWindow> {
            let names = match (provider, second) {
                (Codex, _) => [("codex-primary", "Session (5h)"), ("codex-secondary", "Weekly (7d)"), ("", "")],
                (Claude, _) => [("five_hour", "Session (5h)"), ("seven_day", "Weekly (7d)"), ("", "")],
                (Antigravity, false) => [
                    ("agy-0-0-gemini-session", "Gemini Session (5h)"), ("agy-0-1-gemini-weekly", "Gemini Weekly (7d)"), ("agy-m-0", "gemini-3-pro"),
                ],
                (Antigravity, true) => [
                    ("agy-1-0-3p-session", "Claude (3P) Session (5h)"), ("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)"), ("agy-m-1", "claude-sonnet-4-6"),
                ],
            };
            let meters = [(self.session, Some(18_000)), (self.weekly, Some(604_800)), (self.bucket, None)];
            meters.into_iter().zip(names).filter_map(|((g, secs), (id, label))| Some(g?.window(id, label, secs))).collect()
        }
    }

    /// When a Banked Reset expires, in minutes. The rules change at the end of the paid period, so many sit near it.
    #[derive(Debug, Clone, Copy)]
    enum Expiry { Never, In(i64), FromPaidEnd(i64) }

    #[derive(Debug, Clone, Copy)]
    struct Reset { expiry: Expiry, usable_now: Option<bool>, manual: bool }

    /// An account in the terms the rules are stated in. The methods below say what those rules demand, without calling the
    /// code under test. `cost_usd` says whether it is billed in won, `promo` is dollars and days left, `renews_in` is days,
    /// `daily_burn` is weekly percent per day from today back, and `scoped` is a limit for one model only.
    #[derive(Debug, Clone)]
    struct Spec {
        provider: ProviderKind, source: AccountSource, enabled: bool, synced: bool, error: Option<&'static str>,
        plan: Option<&'static str>, cost_usd: Option<(u32, bool)>, auto_renew: bool, renews_in: Option<i64>,
        balance: Option<f64>, prepaid: bool, promo: Option<(u16, i64)>, daily_burn: Vec<u8>, capacity: Option<u64>, calibrated: Option<u64>,
        pools: [Pool; 2], scoped: Option<Gauge>, resets: Vec<Reset>,
    }

    impl Spec {
        fn is_dead(&self) -> bool { self.error == Some(DEAD_LOGIN) }
        /// End of the paid period, 23:59 local time, once the user has cancelled.
        fn paid_until(&self) -> Option<DateTime<Utc>> {
            let day = today() + Duration::days(self.renews_in.filter(|_| !self.auto_renew)?);
            let end = day.and_hms_opt(23, 59, 0)?.and_local_timezone(Local).earliest();
            Some(end.map_or_else(|| day.and_hms_opt(12, 0, 0).unwrap().and_utc(), |t| t.with_timezone(&Utc)))
        }
        fn has_ended(&self) -> bool { self.paid_until().is_some_and(|end| end <= now()) }
        fn expires_at(&self, reset: Reset) -> Option<DateTime<Utc>> {
            match reset.expiry {
                Expiry::Never => None,
                Expiry::In(m) => Some(mins(m)),
                Expiry::FromPaidEnd(m) => Some(self.paid_until().unwrap_or_else(|| mins(20_000)) + Duration::minutes(m)),
            }
        }
        /// Banked Resets still worth something, with their real deadline and whether cancelling caused it.
        fn live_resets(&self) -> Vec<(Reset, Option<DateTime<Utc>>, bool)> {
            self.resets.iter().map(|&r| {
                let own = self.expires_at(r);
                // Only Claude forfeits them with the subscription. Codex keeps them and Antigravity locks them.
                let cut = self.paid_until().filter(|end| self.provider == Claude && own.is_none_or(|own| own > *end));
                (r, cut.or(own), cut.is_some())
            }).filter(|(r, at, _)| self.expires_at(*r).is_none_or(|own| own > now()) && at.is_none_or(|at| at > now())).collect()
        }
        fn present_pools(&self) -> impl Iterator<Item = &Pool> { self.pools.iter().filter(|p| !p.is_absent()) }
        /// (5h, weekly) of the pool to judge: one with quota left, else an unreadable one, else a dry one.
        fn reads(&self) -> (Option<f64>, Option<f64>) {
            self.present_pools().map(|p| p.reads(self.is_dead())).min_by_key(|&(session, weekly)| {
                match [session, weekly].into_iter().flatten().reduce(f64::min) {
                    Some(tightest) if tightest <= EMPTY => 2,
                    Some(_) => 0,
                    None => 1,
                }
            }).unwrap_or_default()
        }
        fn is_exhausted(&self) -> bool {
            let (session, weekly) = self.reads();
            [session, weekly].into_iter().flatten().any(|p| p <= EMPTY)
        }
        fn is_usable(&self) -> bool {
            let has_quota_data = if self.present_pools().next().is_some() { true }
                else if self.scoped.is_some() { false }
                else { self.error.is_none() && (self.source == Manual || !self.synced) };
            self.enabled && !self.has_ended() && has_quota_data && !self.is_exhausted()
        }
        /// An exhausted account may still be recommended, but only to redeem one of these.
        fn could_redeem(&self) -> bool {
            self.enabled && !self.has_ended() && self.live_resets().iter().any(|(r, ..)| r.usable_now != Some(false))
        }
        fn is_launchable(&self) -> bool { self.enabled && !self.has_ended() && self.pools.iter().any(|p| p.is_open(self.is_dead())) }

        fn windows(&self) -> Vec<QuotaWindow> {
            let scoped = self.scoped.map(|g| match self.provider {
                Codex => g.window("codex-add-0-p", "Codex Spark Session", Some(18_000)),
                _ => g.window("seven_day_opus", "Opus Weekly", Some(604_800)),
            });
            self.pools.iter().zip([false, true]).flat_map(|(p, second)| p.windows(self.provider, second)).chain(scoped).collect()
        }
        fn record(&self, i: usize) -> AccountRecord {
            let credentials = (self.source != Manual).then(AccountCredentials::default);
            let credit = |(n, &r): (usize, &Reset)| BankedResetCredit {
                id: format!("reset-{n}"), label: "Banked Reset".into(), expires_at: self.expires_at(r), source: "fixture".into(),
                grant_id: None, usable_now: r.usable_now, use_requires_limit: None, effective_expires_at: None,
                cutoff_by_subscription: None, survival_policy: None, clears: vec![],
            };
            let of = |manual| self.resets.iter().enumerate().filter(|(_, r)| r.manual == manual).map(credit).collect();
            AccountRecord {
                enabled: self.enabled, last_error: self.error.map(Into::into), last_synced_at: self.synced.then(now),
                plan: self.plan.map(Into::into), windows: self.windows(), extra_credits_balance: self.balance,
                manual_banked_resets: of(true), api_banked_resets: of(false),
                profile_stats: self.calibrated.map(|tokens| UsageProfileStats { calibrated_weekly_capacity: Some(tokens), ..Default::default() }),
                billing: BillingInfo {
                    monthly_cost: self.cost_usd.map(|(usd, krw)| f64::from(usd) * if krw { KRW_PER_USD } else { 1.0 }),
                    currency: self.cost_usd.map(|(_, krw)| if krw { "KRW" } else { "USD" }.into()),
                    auto_renew: self.auto_renew, next_renewal_date: self.renews_in.map(iso),
                    custom_weekly_tokens: self.capacity, extra_credits_is_prepaid: self.prepaid,
                    manual_promo_credits_usd: self.promo.map(|(usd, _)| f64::from(usd)),
                    manual_promo_credits_expires_at: self.promo.map(|(_, days)| iso(days)),
                    ..Default::default()
                },
                ..new_account(format!("acct-{i}"), self.provider, self.source, format!("Account {i}"), None, credentials)
            }
        }
        fn ledger(&self) -> AccountUsageLedger {
            AccountUsageLedger {
                provider: self.provider, last_weekly_used_pct: None, last_weekly_resets_at: None, seed_used_pct: 0.0, seed_window_resets_at: None,
                daily_deltas: (0i64..).zip(&self.daily_burn).map(|(ago, &pct)| DailyQuotaDelta {
                    date: (now() - Duration::days(ago)).format("%Y-%m-%d").to_string(), used_pct_delta: f64::from(pct),
                }).collect(),
            }
        }
    }

    fn percent() -> impl Strategy<Value = Option<f64>> {
        prop_oneof![
            8 => (0.0..=100.0f64).prop_map(Some),
            4 => select(vec![0.0, EMPTY, EMPTY, EMPTY + f64::EPSILON, 5.0, 100.0]).prop_map(Some),
            2 => select(vec![-0.0, -12.5, 100.01, 250.0, f64::MAX, f64::MIN]).prop_map(Some),
            2 => select(vec![f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY]).prop_map(Some),
            2 => Just(None),
        ]
    }
    // Boxed from here on. Unboxed, one account's value tree is large enough to overflow a test thread's stack.
    fn gauge() -> BoxedStrategy<Gauge> {
        let resets_in = prop_oneof![
            2 => (-20_000i64..0).prop_map(Some), 1 => Just(Some(0)), 3 => (1i64..=720).prop_map(Some),
            4 => (720i64..=10_080).prop_map(Some), 2 => Just(None),
        ];
        (percent(), percent(), resets_in).prop_map(|(remaining, used, resets_in)| Gauge { remaining, used, resets_in }).boxed()
    }
    fn pool() -> BoxedStrategy<Pool> {
        (option::weighted(0.6, gauge()), option::weighted(0.75, gauge()), option::weighted(0.2, gauge()))
            .prop_map(|(session, weekly, bucket)| Pool { session, weekly, bucket }).boxed()
    }
    fn reset() -> BoxedStrategy<Reset> {
        let expiry = prop_oneof![
            1 => Just(Expiry::Never), 3 => (-7_200i64..=72_000).prop_map(Expiry::In),
            3 => (-1i64..=1).prop_map(Expiry::FromPaidEnd), 2 => (-20_000i64..=20_000).prop_map(Expiry::FromPaidEnd),
        ];
        (expiry, option::of(any::<bool>()), any::<bool>()).prop_map(|(expiry, usable_now, manual)| Reset { expiry, usable_now, manual }).boxed()
    }
    fn provider() -> impl Strategy<Value = ProviderKind> { select(vec![Codex, Claude, Antigravity]) }
    fn spec() -> BoxedStrategy<Spec> {
        let login = (
            provider(), select(vec![OAuth, LocalAuto, Manual]), prop::bool::weighted(0.9), any::<bool>(),
            option::weighted(0.3, select(vec![DEAD_LOGIN, "HTTP 429 Too Many Requests", "request timed out"])),
        );
        let plans = vec!["pro", "plus", "Max 20x", "max 5×", "team", "Claude Ultra", "Google AI Ultra", "30 TB", "free", ""];
        let billing = (
            option::of(select(plans)), option::weighted(0.6, (0u32..=600, any::<bool>())), any::<bool>(), option::weighted(0.8, -3i64..=40),
            option::weighted(0.3, select(vec![f64::NAN, -3.0, 0.0, 12.5, 500.0])), any::<bool>(), option::weighted(0.3, (0u16..=300, -3i64..=40)),
        );
        // Accounts of one tier share the average of their calibrated capacities.
        let usage = (vec(0u8..=60, 0..=9), option::weighted(0.2, 0u64..=10_000_000_000_000), option::weighted(0.3, 0u64..=50_000_000_000));
        let resets = prop_oneof![Just(vec![]), vec(reset(), 1..=4)];
        (login, billing, usage, [pool(), pool()], option::weighted(0.2, gauge()), resets).prop_map(
            |((provider, source, enabled, synced, error), (plan, cost_usd, auto_renew, renews_in, balance, prepaid, promo), (daily_burn, capacity, calibrated), pools, scoped, resets)| {
                let (pools, scoped) = if provider == Antigravity { (pools, None) } else { ([Pool { bucket: None, ..pools[0] }, Pool::default()], scoped) };
                Spec {
                    provider, source, enabled, synced, error, plan, cost_usd, auto_renew, renews_in, balance, prepaid, promo,
                    daily_burn, capacity, calibrated, pools, scoped, resets,
                }
            },
        ).boxed()
    }
    fn policy() -> impl Strategy<Value = ProtectedCapacityPolicy> {
        (provider(), 0u32..=80, option::weighted(0.8, -120i64..=600)).prop_map(|(provider, pct, until)| ProtectedCapacityPolicy {
            provider, protected_pct: f64::from(pct), protected_until: until.map(mins), note: None,
        })
    }
    fn news() -> impl Strategy<Value = NewsSnapshot> {
        let at = || option::of((-600i64..=6_000).prop_map(mins));
        (vec((provider(), at(), at()), 0..=2), option::of((0i64..=100, 0i64..=100))).prop_map(|(resets, odds)| NewsSnapshot {
            codex_forecast: odds.map(|(day, two_days)| serde_json::from_value(json!({"prob_24h": day, "prob_48h": two_days})).unwrap()),
            upcoming_resets: resets.into_iter().enumerate().map(|(i, (provider, target_at, end_at))| UpcomingGlobalReset {
                id: format!("global-{i}"), provider, author: "fixture".into(), summary: "Reset".into(), url: None,
                target_at, end_at, announced_at: None, confidence: 90, signal_type: "official".into(),
            }).collect(),
            ..Default::default()
        })
    }

    fn store_of(specs: &[Spec]) -> PersistedStore {
        PersistedStore {
            accounts: specs.iter().enumerate().map(|(i, s)| s.record(i)).collect(),
            usage_ledger: specs.iter().enumerate().map(|(i, s)| (format!("acct-{i}"), s.ledger())).collect(),
            ..Default::default()
        }
    }
    fn at(store: &PersistedStore, moment: DateTime<Utc>) -> DashboardResponse { build_dashboard_at(store, NewsSnapshot::default(), "en", moment) }
    /// Drops the two fields that only repeat what the provider sent, broken numbers included.
    fn without_echoes(mut dash: DashboardResponse) -> DashboardResponse {
        for acc in &mut dash.accounts { (acc.windows, acc.extra_credits_balance) = (vec![], None); }
        dash
    }
    /// Searches the `Debug` output, so a number added to any of these types later is covered too.
    fn non_finite(value: &impl std::fmt::Debug) -> Option<String> {
        let is_bad = |field: &&str| field.split(|c: char| !c.is_alphanumeric()).any(|word| matches!(word, "NaN" | "inf"));
        format!("{value:?}").split([',', '{', '}']).find(is_bad).map(str::to_owned)
    }

    proptest! {
        #![proptest_config(cases(192))]

        #[test]
        fn arbitrary_pools_never_panic_or_yield_a_non_finite_number(
            specs in vec(spec(), 0..=5), policies in vec(policy(), 0..=3), news in news(), ko in any::<bool>(), offset in -60i64..=1_500,
        ) {
            let store = PersistedStore { protected_capacity: policies, ..store_of(&specs) };
            let lang = if ko { "ko" } else { "en" };
            let dash = build_dashboard_at(&store, news.clone(), lang, now());
            let plan = plan_execution(&dash, &RoutingQuery { duration_mins: Some(90), ..Default::default() });
            let later = simulate_dashboard_at_offset(&store, &news, lang, now(), offset);
            prop_assert!(dash.recommendations.iter().map(|r| r.score).chain(dash.accounts.iter().map(|a| a.burn_score)).all(|s| (0.0..=100.0).contains(&s)));
            prop_assert!(dash.timeline.is_sorted_by_key(|e| e.at));
            prop_assert!(dash.timeline.iter().all(|e| (0.0..=35.0).contains(&e.days_from_now)));
            prop_assert_eq!(non_finite(&(without_echoes(dash), plan, later)), None);
        }

        #[test]
        fn the_cook_order_always_puts_usable_quota_above_an_exhausted_account(specs in vec(spec(), 1..=6)) {
            let dash = at(&store_of(&specs), now());
            let listed: HashMap<&str, &BurnRecommendation> = dash.recommendations.iter().map(|r| (r.account_id.as_str(), r)).collect();
            prop_assert_eq!(listed.len(), dash.recommendations.len(), "an account is listed twice");
            prop_assert!(dash.recommendations.iter().map(|r| r.rank).eq(1..=listed.len()));
            prop_assert!(dash.recommendations.is_sorted_by(|a, b| a.score >= b.score));
            prop_assert!(dash.accounts.is_sorted_by(|a, b| a.burn_score >= b.burn_score));

            let place = |i: usize| listed.get(format!("acct-{i}").as_str()).map_or(usize::MAX, |r| r.rank);
            for (i, spec) in specs.iter().enumerate() {
                match listed.get(format!("acct-{i}").as_str()) {
                    Some(rec) if spec.is_usable() => prop_assert_eq!((rec.session_remaining, rec.weekly_remaining), spec.reads()),
                    // Redeeming a Banked Reset is the one thing an exhausted account is good for, and it may come first.
                    Some(_) => prop_assert!(spec.is_exhausted() && spec.could_redeem(), "account {} has nothing to offer", i),
                    None => prop_assert!(!spec.is_usable(), "usable account {} is missing", i),
                }
                for (j, other) in specs.iter().enumerate() {
                    if spec.is_usable() && other.is_exhausted() && !other.could_redeem() {
                        prop_assert!(place(i) < place(j), "exhausted account {} is not below usable account {}", j, i);
                    }
                }
            }
        }

        #[test]
        fn a_launch_is_promised_exactly_when_quota_is_known_and_left(specs in vec(spec(), 1..=6)) {
            let mut dash = at(&store_of(&specs), now());
            let plan = plan_execution(&dash, &RoutingQuery::default());
            prop_assert_eq!(plan.ready_to_launch || plan.alternative.is_some(), specs.iter().any(Spec::is_launchable));

            for rec in std::mem::take(&mut dash.recommendations) {
                let spec = &specs[rec.account_id["acct-".len()..].parse::<usize>().unwrap()];
                dash.recommendations = vec![rec];
                let plan = plan_execution(&dash, &RoutingQuery::default());
                prop_assert_eq!(plan.ready_to_launch, spec.is_launchable());
                if !spec.is_usable() { prop_assert_eq!(plan.required_action.as_deref(), Some("Redeem Banked Reset")); }
            }
            // Automatic failover leaves an account only when each of its pools has an empty meter.
            for spec in &specs {
                let dry = spec.present_pools().next().is_some() && spec.present_pools().all(|p| p.is_dry(spec.is_dead()));
                prop_assert_eq!(is_account_depleted_for_failover_at(&spec.record(0), None, now()), dry);
            }
        }

        #[test]
        fn a_broken_percentage_is_no_reading_and_an_outlier_stops_at_the_bound(specs in vec(spec(), 1..=4)) {
            let advice = |specs: &[Spec]| {
                let store = store_of(specs);
                let dash = at(&store, now());
                let plans = [None, Some(Codex), Some(Claude), Some(Antigravity)].map(|provider| {
                    plan_execution(&dash, &RoutingQuery { provider, duration_mins: Some(60), ..Default::default() })
                });
                let later = simulate_dashboard_at_offset(&store, &NewsSnapshot::default(), "en", now(), 300);
                json!({"dash": without_echoes(dash), "plans": plans, "later": later})
            };
            let plain = |g: Gauge| Gauge { remaining: g.reported(), used: None, ..g };
            let cleaned: Vec<Spec> = specs.iter().map(|s| Spec { pools: s.pools.map(|p| p.map(plain)), scoped: s.scoped.map(plain), ..s.clone() }).collect();
            prop_assert_eq!(advice(&specs), advice(&cleaned));
        }

        #[test]
        fn the_order_of_accounts_in_the_store_never_changes_the_advice(specs in vec(spec(), 2..=6), turn in any::<Index>(), flip in any::<bool>()) {
            let verdicts = |store: &PersistedStore| {
                let dash = without_echoes(at(store, now()));
                let mut by_id: BTreeMap<String, Vec<Value>> = dash.accounts.iter().map(|a| (a.id.clone(), vec![json!(a)])).collect();
                for mut rec in dash.recommendations {
                    rec.rank = 0; // Equal scores may swap places.
                    by_id.get_mut(&rec.account_id).unwrap().push(json!(rec));
                }
                (by_id, json!(dash.summary))
            };
            let store = store_of(&specs);
            let mut moved = store.clone();
            moved.accounts.rotate_left(turn.index(specs.len()));
            if flip { moved.accounts.reverse(); }
            prop_assert_eq!(verdicts(&store), verdicts(&moved));
        }

        #[test]
        fn banked_resets_follow_each_providers_cancellation_rule(any in spec(), resets in vec(reset(), 1..=4), cancelled in prop::bool::weighted(0.8)) {
            let spec = Spec { resets, auto_renew: any.auto_renew && !cancelled, ..any };
            let dash = at(&store_of(std::slice::from_ref(&spec)), now());
            let (account, live) = (&dash.accounts[0], spec.live_resets());
            let mut got: Vec<_> = account.banked_resets.iter().map(|b| (b.effective_expires_at, b.cutoff_by_subscription)).collect();
            prop_assert!(got.is_sorted_by_key(|(at, _)| *at), "the next one to expire comes first");
            let mut want: Vec<_> = live.iter().map(|&(_, at, cut)| (at, Some(cut))).collect();
            got.sort();
            want.sort();
            prop_assert_eq!(got, want);

            let est = &account.token_estimate;
            if spec.has_ended() {
                prop_assert!(dash.recommendations.is_empty(), "nothing can be used after the paid period");
                prop_assert_eq!((est.total_available_tokens, est.total_available_value_usd), (Some(0), Some(0.0)));
                prop_assert!(est.burn_plan.is_none());
            }
            if let Some(rec) = dash.recommendations.first() {
                let outlives = |own: Option<DateTime<Utc>>| spec.paid_until().is_some_and(|end| own.is_none_or(|own| own > end));
                let surviving = live.iter().filter(|(r, ..)| spec.provider == Codex && outlives(spec.expires_at(*r))).count();
                prop_assert_eq!((rec.banked_count, rec.surviving_banked_count), (live.len(), surviving));
            }
            if let Some(plan) = &est.burn_plan {
                let deadline = plan.deadline_at.unwrap();
                prop_assert!((plan.must_burn_usd - plan.firm_usd - plan.conditional_usd).abs() < 0.16, "{:?}", plan);
                prop_assert!(plan.banked_included <= live.len() && deadline > now(), "{:?}", plan);
                // Quota that ends with the subscription cannot be planned for later. A promo credit has its own date.
                if spec.provider != Antigravity && spec.promo.is_none() {
                    prop_assert!(spec.paid_until().is_none_or(|end| deadline <= end), "{:?}", plan);
                }
            }
        }

        #[test]
        fn antigravity_pools_never_lend_or_borrow_quota(gemini in pool(), claude in pool(), other in pool(), dead in any::<bool>()) {
            let record = |gemini: Pool, claude: Pool| {
                let mut acc = new_account("agy".into(), Antigravity, OAuth, "Antigravity".into(), None, None);
                acc.windows = [gemini.windows(Antigravity, false), claude.windows(Antigravity, true)].concat();
                acc.last_error = dead.then(|| DEAD_LOGIN.into());
                acc
            };
            for (model, own, swapped) in [
                ("gemini-3-pro", gemini, record(gemini, other)), ("claude-opus-4-6", claude, record(other, claude)),
            ] {
                let acc = record(gemini, claude);
                let quota = resolve_record_model_quota_at(&acc, Some(model), now());
                prop_assert_eq!(&quota, &resolve_record_model_quota_at(&swapped, Some(model), now()));

                // One empty meter blocks the pool even if the one next to it cannot be read.
                let readings: Vec<Option<f64>> = own.gauges().map(|g| g.reads(false)).collect();
                let lowest = readings.iter().flatten().copied().reduce(f64::min);
                let known = own.is_dry(false) || (!readings.is_empty() && readings.iter().all(Option::is_some));
                prop_assert_eq!((quota.depleted, quota.is_known, quota.remaining_pct), (own.is_dry(false), known, lowest.filter(|_| known)));
                prop_assert_eq!(is_account_depleted_for_failover_at(&acc, Some(model), now()), own.is_dry(dead));
            }
        }
    }

    proptest! {
        #![proptest_config(cases(64))]

        #[test]
        fn protected_capacity_is_released_step_by_step_and_never_late(
            specs in vec(spec(), 1..=3), policies in vec(policy(), 0..=4), left in 2u32..=100,
        ) {
            // Right now: the strongest running policy of the provider counts, and more protection never raises a score.
            let strongest = |provider, moment| {
                let running = |p: &&ProtectedCapacityPolicy| p.provider == provider && p.protected_until.is_none_or(|end| end > moment);
                policies.iter().filter(running).map(|p| p.protected_pct).fold(0.0, f64::max)
            };
            let with = |base: &PersistedStore, policies: &[ProtectedCapacityPolicy]| PersistedStore { protected_capacity: policies.to_vec(), ..base.clone() };
            let halved: Vec<_> = policies.iter().map(|p| ProtectedCapacityPolicy { protected_pct: p.protected_pct / 2.0, ..p.clone() }).collect();
            let store = store_of(&specs);
            let [open, half, full] = [&[][..], &halved, &policies].map(|p| at(&with(&store, p), now()));
            let scores = |dash: &DashboardResponse| dash.accounts.iter().map(|a| (a.id.clone(), a.burn_score)).collect::<BTreeMap<_, _>>();
            for ((a, b), c) in scores(&open).values().zip(scores(&half).values()).zip(scores(&full).values()) {
                prop_assert!(a >= b && b >= c, "{} {} {}", a, b, c);
            }
            for rec in &full.recommendations {
                let held = strongest(rec.provider, now());
                let reading = rec.weekly_remaining.or(rec.session_remaining);
                prop_assert_eq!(rec.protected_pct, held);
                prop_assert_eq!(rec.eligible_remaining_pct, reading.filter(|_| held > 0.0).map(|r| (r - held).max(0.0)));
            }

            // Over time: on accounts whose quota stands still, every deadline can only free capacity.
            let left = f64::from(left);
            let still = [Codex, Claude, Antigravity].map(|provider| {
                let mut acc = new_account(format!("{provider:?}"), provider, OAuth, "Still".into(), None, None);
                let weekly = Some(Gauge { remaining: Some(left), used: None, resets_in: None });
                acc.windows = Pool { weekly, ..Default::default() }.windows(provider, false);
                acc
            });
            let still = with(&PersistedStore { accounts: still.to_vec(), ..Default::default() }, &policies);
            let mut moments: Vec<_> = policies.iter().filter_map(|p| p.protected_until).flat_map(|end| [end - Duration::minutes(1), end]).chain([now()]).collect();
            moments.sort();
            let mut before: BTreeMap<String, (f64, f64)> = BTreeMap::new();
            for moment in moments {
                let dash = at(&still, moment);
                prop_assert_eq!(dash.recommendations.len(), 3);
                for rec in &dash.recommendations {
                    let held = strongest(rec.provider, moment);
                    prop_assert_eq!(rec.protected_pct, held);
                    let (was_held, was_score) = before.insert(rec.account_id.clone(), (held, rec.score)).unwrap_or((f64::MAX, 0.0));
                    prop_assert!(held <= was_held && rec.score >= was_score);
                    let plan = plan_execution(&dash, &RoutingQuery { provider: Some(rec.provider), ..Default::default() });
                    prop_assert_eq!(plan.ready_to_launch, left > held, "{:?}", plan.blocking_reason);
                }
            }

            // From the last deadline on, nothing in the dashboard remembers that there was a policy.
            let temporary: Vec<_> = policies.iter().filter(|p| p.protected_until.is_some()).cloned().collect();
            if let Some(last) = temporary.iter().filter_map(|p| p.protected_until).max() {
                let moment = last.max(now());
                prop_assert_eq!(json!(at(&with(&store, &temporary), moment)), json!(at(&store, moment)));
            }
        }
    }

    /// Fails today. `score_account` in src/advisor.rs lifts a score to 5..=25 only if it is exactly 0. An account with a
    /// little value at stake therefore scores less than one with next to none, and less than the 1 to 3 points of an
    /// exhausted one. The Cook Order leaves exhausted accounts out, but the account list sorts all of them by this score.
    #[test]
    #[ignore = "known defect in src/advisor.rs"]
    fn known_defect_more_quota_can_rank_below_less_and_below_none() {
        let claude_pro = |id: &str, left: f64| {
            let weekly = Some(Gauge { remaining: Some(left), used: None, resets_in: Some(5 * 1_440) });
            let mut acc = new_account(id.into(), Claude, OAuth, id.into(), None, None);
            acc.plan = Some("Pro".into());
            acc.windows = Pool { weekly, ..Default::default() }.windows(Claude, false);
            acc
        };
        let accounts = vec![claude_pro("exhausted", 0.0), claude_pro("6% left", 6.0), claude_pro("40% left", 40.0)];
        let dash = at(&PersistedStore { accounts, ..Default::default() }, now());
        let order: Vec<&str> = dash.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(order, ["40% left", "6% left", "exhausted"]);
    }
}

/// Polls, sign-ins, deletions and duplicates racing on the real store.
mod store_sync {
    use super::cases;
    use crate::{
        models::{AccountSource::{LocalAuto, Manual, OAuth}, ProviderKind::{Antigravity, Claude, Codex}, *},
        providers::new_account,
        store::{Store, dedup_codex_accounts},
    };
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use futures_util::future::{LocalBoxFuture, join_all};
    use proptest::{array::uniform6, collection::vec, option, prelude::*, sample::select};
    use serde::Serialize;
    use serde_json::{Value, json};
    use std::{collections::{BTreeMap, BTreeSet}, fs, iter};

    struct Login { provider: ProviderKind, id: &'static str, workspace: Option<&'static str>, email: &'static str, manual: bool }

    const fn login(provider: ProviderKind, id: &'static str, workspace: Option<&'static str>, email: &'static str) -> Login {
        Login { provider, id, workspace, email, manual: false }
    }

    /// Identities overlap on purpose: two Codex workspaces and two Claude organizations share an email each, and the
    /// manual note about the Antigravity email holds no login at all.
    const LOGINS: [Login; 6] = [
        login(Codex, "codex-a", Some("ws-alpha"), "codex@example.test"),
        login(Codex, "codex-b", Some("ws-beta"), "codex@example.test"),
        login(Claude, "claude-a", Some("org-alpha"), "claude@example.test"),
        login(Claude, "claude-b", Some("org-beta"), "claude@example.test"),
        login(Antigravity, "agy-a", None, "agy@example.test"),
        Login { manual: true, ..login(Antigravity, "agy-note", None, "agy@example.test") },
    ];

    #[derive(Debug, Clone, Copy)]
    enum Action {
        StartPoll,
        /// The provider hands a running poll new tokens. `saved` stores them before the poll is done.
        Rotate { saved: bool },
        FinishPoll { newest: bool },
        SignIn,
        Delete,
        RecordSwitch { to: usize },
    }
    type Step = (usize, Action);

    struct Poll { login: usize, began_with: Option<AccountCredentials>, record: AccountRecord }

    /// What the store has to hold, kept beside it while a script runs.
    #[derive(Default)]
    struct World {
        live: BTreeMap<usize, AccountRecord>,
        polls: Vec<Poll>,
        finished: Vec<(AccountRecord, Option<AccountCredentials>)>,
        /// Identities that startup discovery must not bring back.
        removed: BTreeSet<(&'static str, &'static str)>,
        /// Logins whose last decision was a deletion.
        deleted: BTreeSet<usize>,
        minted: [i64; LOGINS.len()],
        newest_expiry: [i64; LOGINS.len()],
    }

    type Pending<'a> = LocalBoxFuture<'a, Result<(), String>>;

    fn same<T: Serialize>(what: &str, got: &T, want: &T) -> Result<(), String> {
        let (got, want) = (json!(got), json!(want));
        if got == want { Ok(()) } else { Err(format!("{what}: got {got}, expected {want}")) }
    }

    fn epoch() -> DateTime<Utc> { Utc.with_ymd_and_hms(2026, 12, 25, 9, 0, 0).unwrap() }

    /// Every field a poll writes, different for every `n`.
    fn stamp(record: &mut AccountRecord, n: i64) {
        record.windows = vec![QuotaWindow {
            id: "weekly".into(), label: "Weekly (7d)".into(), remaining_percent: Some((n % 100) as f64), used_percent: Some((100 - n % 100) as f64),
            window_seconds: Some(604_800), resets_at: Some(epoch() + Duration::hours(n)), extra_note: None,
        }];
        record.plan = Some(format!("Plan {n}"));
        record.last_synced_at = Some(epoch() + Duration::minutes(n));
    }

    impl World {
        /// Starts with some logins saved. The store has never heard of the others, which is not the same as deleted.
        fn new(known: [bool; LOGINS.len()]) -> Self {
            let mut world = Self::default();
            for (login, _) in known.into_iter().enumerate().filter(|(_, known)| *known) { world.sign_in(login); }
            world
        }
        fn store(&self) -> Disk {
            Disk(Store::test_fixture(PersistedStore { accounts: self.live.values().cloned().collect(), ..Default::default() }))
        }
        fn mint(&mut self, login: usize) -> i64 {
            self.minted[login] += 1;
            self.minted[login]
        }
        /// Tokens minted later also expire later, as with every provider here.
        fn tokens(&mut self, login: usize) -> Option<AccountCredentials> {
            let (who, n) = (&LOGINS[login], self.mint(login));
            (!who.manual).then(|| AccountCredentials {
                access_token: Some(format!("access-{}-{n}", who.id)), refresh_token: Some(format!("refresh-{}-{n}", who.id)),
                external_account_id: who.workspace.map(Into::into), expires_at: Some(1_800_000_000 + n * 3_600), ..Default::default()
            })
        }
        fn is_removed(&self, who: &Login) -> bool {
            self.removed.iter().any(|&(p, identity)| p == who.provider.as_str() && (Some(identity) == who.workspace || identity == who.email))
        }
        fn sign_in(&mut self, login: usize) -> AccountRecord {
            let who = &LOGINS[login];
            let source = if who.manual { Manual } else { OAuth };
            let mut record = new_account(who.id.into(), who.provider, source, who.email.into(), Some(who.email.into()), self.tokens(login));
            stamp(&mut record, self.minted[login]);
            if !who.manual {
                self.removed.retain(|&(p, identity)| p != who.provider.as_str() || (Some(identity) != who.workspace && identity != who.email));
            }
            self.deleted.remove(&login);
            self.live.insert(login, record.clone());
            record
        }
        fn delete(&mut self, login: usize) -> bool {
            let who = &LOGINS[login];
            let existed = self.live.remove(&login).is_some();
            if existed && !who.manual {
                self.deleted.insert(login);
                self.removed.extend(who.workspace.map(|w| (who.provider.as_str(), w)));
                // A Codex login is its workspace. Elsewhere the email counts too, unless another saved login uses it.
                let email_in_use = self.live.keys().map(|&l| &LOGINS[l]).any(|l| !l.manual && l.provider == who.provider && l.email == who.email);
                if !(who.provider == Codex && who.workspace.is_some()) && !email_in_use { self.removed.insert((who.provider.as_str(), who.email)); }
            }
            existed
        }

        /// Applies one step to the model and returns the store call for it, which checks its own answer.
        fn step<'a>(&mut self, store: &'a Store, (login, action): Step) -> Option<Pending<'a>> {
            let who = &LOGINS[login];
            match action {
                Action::StartPoll => {
                    let record = self.live.get(&login).filter(|_| !who.manual)?.clone();
                    self.polls.push(Poll { login, began_with: record.credentials.clone(), record });
                    None
                }
                Action::Rotate { saved } => {
                    let tokens = self.tokens(login);
                    let poll = self.polls.iter_mut().find(|p| p.login == login && p.record.credentials == p.began_with)?;
                    poll.record.credentials.clone_from(&tokens);
                    let began_with = poll.began_with.clone();
                    if !saved { return None; }
                    if let Some(live) = self.live.get_mut(&login).filter(|l| l.credentials == began_with) { live.credentials.clone_from(&tokens); }
                    Some(Box::pin(async move {
                        store.persist_rotated_credentials(who.id, began_with.as_ref(), tokens.as_ref()).await;
                        Ok(())
                    }))
                }
                Action::FinishPoll { newest } => {
                    let mine = |p: &Poll| p.login == login;
                    let nth = if newest { self.polls.iter().rposition(mine) } else { self.polls.iter().position(mine) }?;
                    let Poll { began_with, record: mut synced, .. } = self.polls.remove(nth);
                    stamp(&mut synced, self.mint(login));
                    // The answer belongs to the login that asked: the one still saved, or the one it rotated into.
                    if let Some(live) = self.live.get_mut(&login)
                        && (live.credentials == began_with || live.credentials == synced.credentials)
                    {
                        *live = synced.clone();
                    }
                    self.finished.push((synced.clone(), began_with.clone()));
                    let want = self.live.get(&login).cloned();
                    Some(Box::pin(async move { same("finished poll", &store.merge_sync_result_guarded(&synced, began_with.as_ref(), true).await?, &want) }))
                }
                Action::SignIn => {
                    let record = self.sign_in(login);
                    Some(Box::pin(async move { same("sign-in", &store.upsert_account(record.clone()).await?, &record) }))
                }
                Action::Delete => {
                    let existed = self.delete(login);
                    Some(Box::pin(async move { same("deletion", &store.delete_account(who.id).await?, &existed) }))
                }
                Action::RecordSwitch { to } => {
                    let to = &LOGINS[to];
                    let record = AccountSwitchAuditRecord {
                        timestamp: epoch(), provider: who.provider, from_account_id: Some(who.id.into()), from_label: Some(who.email.into()),
                        to_account_id: Some(to.id.into()), to_label: Some(to.email.into()), outcome: "switched".into(), reason: None, verified: true,
                    };
                    Some(Box::pin(async move { store.record_switch_audit(record).await.map(drop) }))
                }
            }
        }

        /// Runs the steps in order. Each call edits the staged data when first polled and then waits for one shared write.
        async fn play(&mut self, store: &Store, steps: impl IntoIterator<Item = Step>) -> Result<(), String> {
            let calls: Vec<_> = steps.into_iter().filter_map(|step| self.step(store, step)).collect();
            join_all(calls).await.into_iter().collect::<Result<(), String>>()?;
            self.check(store).await
        }

        /// What `discover_accounts` does at startup with a login it finds on this computer.
        async fn import_at_startup(&mut self, store: &Store, login: usize) -> Result<(), String> {
            let who = &LOGINS[login];
            if who.manual || self.live.contains_key(&login) || store.is_removed_login(who.provider, who.workspace, Some(who.email)).await { return Ok(()); }
            self.play(store, [(login, Action::SignIn)]).await
        }

        async fn check(&mut self, store: &Store) -> Result<(), String> {
            let data = store.snapshot_arc().await;
            let saved: BTreeMap<&str, &AccountRecord> = data.accounts.iter().map(|a| (a.id.as_str(), a)).collect();
            same("accounts", &saved, &self.live.values().map(|a| (a.id.as_str(), a)).collect())?;
            same("number of accounts", &data.accounts.len(), &saved.len())?;
            let raw = if store.generation() == 0 { String::new() } else { fs::read_to_string(store.store_path()).map_err(|e| e.to_string())? };
            if !raw.is_empty() { same("file on disk", &serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())?, &json!(*data))?; }

            for (i, who) in LOGINS.iter().enumerate() {
                if !who.manual {
                    let removed = data.is_removed_login(who.provider, who.workspace, Some(who.email));
                    same(&format!("{} stays deleted", who.id), &removed, &self.is_removed(who))?;
                    if self.deleted.contains(&i) && !removed { return Err(format!("{} could be imported again", who.id)); }
                }
                if let Some(expiry) = saved.get(who.id).and_then(|a| a.credentials.as_ref()?.expires_at) {
                    if expiry < self.newest_expiry[i] { return Err(format!("{} went back to an older token", who.id)); }
                    self.newest_expiry[i] = expiry;
                }
                if !self.live.contains_key(&i) {
                    let email = (!self.live.keys().any(|&l| LOGINS[l].email == who.email)).then_some(who.email);
                    let traces = [Some(who.id), who.workspace, email];
                    if let Some(left) = traces.into_iter().flatten().find(|t| raw.contains(t)) { return Err(format!("{} is gone, but {left} is still in the file", who.id)); }
                }
            }
            Ok(())
        }
    }

    /// A store on a temporary file, removed again even when a case fails.
    struct Disk(Store);
    impl Drop for Disk {
        fn drop(&mut self) { let _ = fs::remove_file(self.0.store_path()); }
    }

    fn run<T>(future: impl Future<Output = T>) -> T { tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future) }

    fn action() -> impl Strategy<Value = Action> {
        prop_oneof![
            4 => Just(Action::StartPoll), 3 => any::<bool>().prop_map(|saved| Action::Rotate { saved }),
            4 => any::<bool>().prop_map(|newest| Action::FinishPoll { newest }), 2 => Just(Action::SignIn), 2 => Just(Action::Delete),
        ]
    }
    fn known() -> impl Strategy<Value = [bool; LOGINS.len()]> { uniform6(prop::bool::weighted(0.7)) }
    fn step() -> impl Strategy<Value = Step> {
        let switch = (0..LOGINS.len()).prop_map(|to| Action::RecordSwitch { to });
        (0..LOGINS.len(), prop_oneof![9 => action(), 1 => switch])
    }
    /// One script per login, and two different ways to interleave them.
    fn interleavings() -> impl Strategy<Value = (Vec<Vec<Action>>, Vec<usize>, Vec<usize>)> {
        vec(vec(action(), 0..=4), LOGINS.len()).prop_flat_map(|scripts| {
            let turns: Vec<usize> = scripts.iter().enumerate().flat_map(|(login, s)| iter::repeat_n(login, s.len())).collect();
            (Just(scripts), Just(turns.clone()).prop_shuffle(), Just(turns).prop_shuffle())
        })
    }

    /// One saved copy of a Codex login. `workspace` is what the token claims, sometimes padded or missing.
    #[derive(Debug, Clone)]
    struct Duplicate { workspace: Option<&'static str>, source: AccountSource, cost: Option<u32>, reset: bool, keyed: bool, refresh: Option<&'static str> }

    fn duplicate() -> impl Strategy<Value = Duplicate> {
        let workspace = option::weighted(0.9, select(vec!["ws-alpha", " ws-alpha ", "ws-beta", "ws-gamma", "", "  "]));
        let refresh = option::weighted(0.8, select(vec!["", "refresh"]));
        (workspace, select(vec![OAuth, LocalAuto, Manual]), option::of(0u32..=200), any::<bool>(), prop::bool::weighted(0.2), refresh)
            .prop_map(|(workspace, source, cost, reset, keyed, refresh)| Duplicate { workspace, source, cost, reset, keyed, refresh })
    }

    proptest! {
        // A round of steps shares one write, and every write waits for the disk. More steps are cheaper than more cases.
        #![proptest_config(cases(32))]

        #[test]
        fn a_late_poll_never_undoes_a_deletion_or_a_newer_login(
            known in known(), rounds in vec((vec(step(), 8..=28), option::of(0..LOGINS.len())), 1..=2),
        ) {
            let mut world = World::new(known);
            let disk = world.store();
            let store = &disk.0;
            run(async {
                for (steps, import) in rounds {
                    world.play(store, steps).await?;
                    if let Some(login) = import { world.import_at_startup(store, login).await?; }
                }
                // Everything is deleted, and only then do all answers arrive, whether for the first or the second time.
                world.play(store, (0..LOGINS.len()).map(|login| (login, Action::Delete))).await?;
                let late = std::mem::take(&mut world.polls).into_iter().map(|p| (p.record, p.began_with)).chain(std::mem::take(&mut world.finished));
                let before = (store.generation(), fs::read(store.store_path()).ok());
                for (synced, began_with) in late {
                    same("late poll", &store.merge_sync_result_guarded(&synced, began_with.as_ref(), true).await?, &None)?;
                    same("late unguarded poll", &store.merge_sync_result(&synced).await?, &None)?;
                    store.persist_rotated_credentials(&synced.id, began_with.as_ref(), synced.credentials.as_ref()).await;
                    same("second deletion", &store.delete_account(&synced.id).await?, &false)?;
                }
                same("store after late answers", &(store.generation(), fs::read(store.store_path()).ok()), &before)?;
                world.check(store).await
            }).map_err(TestCaseError::fail)?;
        }

        #[test]
        fn how_different_accounts_interleave_never_matters(known in known(), (scripts, first, second) in interleavings()) {
            let outcome = |turns: Vec<usize>| run(async {
                let mut world = World::new(known);
                let disk = world.store();
                let mut scripts: Vec<_> = scripts.iter().map(|s| s.iter().copied()).collect();
                world.play(&disk.0, turns.into_iter().map(|login| (login, scripts[login].next().unwrap()))).await?;
                let data = disk.0.snapshot().await;
                let accounts: BTreeMap<String, Value> = data.accounts.iter().map(|a| (a.id.clone(), json!(a))).collect();
                let tombstones: BTreeSet<_> = data.removed_login_grants.iter().map(|g| (g.provider.as_str(), g.identity_sha256.clone())).collect();
                Ok::<_, String>((accounts, tombstones))
            }).map_err(TestCaseError::fail);
            prop_assert_eq!(outcome(first)?, outcome(second)?);
        }
    }

    proptest! {
        #![proptest_config(cases(128))]

        #[test]
        fn folding_codex_duplicates_keeps_one_login_per_workspace_and_never_mixes_tokens(copies in vec(duplicate(), 0..=7)) {
            let mut before = PersistedStore::default();
            for (i, copy) in copies.iter().enumerate() {
                let id = format!("copy-{i}");
                let tokens = AccountCredentials {
                    access_token: Some(format!("access-{i}")), refresh_token: copy.refresh.map(|r| if r.is_empty() { String::new() } else { format!("{r}-{i}") }),
                    external_account_id: copy.workspace.map(Into::into), expires_at: Some(1_800_000_000 + i as i64), ..Default::default()
                };
                let mut acc = new_account(id.clone(), Codex, copy.source, format!("Copy {i}"), None, Some(tokens));
                acc.billing.monthly_cost = copy.cost.map(f64::from);
                if copy.reset { acc.manual_banked_resets = vec![serde_json::from_value(json!({"id": "r", "label": "r", "expires_at": null, "source": "manual"})).unwrap()]; }
                record_everywhere(&mut before, acc, copy.keyed);
            }
            // The same identifier at another provider is another login.
            let claude = AccountCredentials { external_account_id: Some("ws-alpha".into()), ..Default::default() };
            record_everywhere(&mut before, new_account("claude".into(), Claude, OAuth, "Claude".into(), None, Some(claude)), false);

            let mut after = before.clone();
            let folded = dedup_codex_accounts(&mut after);
            prop_assert_eq!(folded, after.accounts.len() < before.accounts.len());
            let mut again = after.clone();
            prop_assert!(!dedup_codex_accounts(&mut again), "folding twice changes nothing");
            prop_assert_eq!(json!(again), json!(after));

            let workspace = |a: &AccountRecord| a.credentials.as_ref()?.external_account_id.as_deref().map(str::trim).filter(|w| !w.is_empty() && a.provider == Codex).map(str::to_owned);
            let keyed = |a: &AccountRecord| before.api_credit_vaults[&a.id].has_key;
            for name in ["ws-alpha", "ws-beta", "ws-gamma"] {
                let of = |s: &PersistedStore| s.accounts.iter().filter(|a| workspace(a).as_deref() == Some(name)).map(|a| (a.id.clone(), keyed(a))).collect::<Vec<_>>();
                let (had, has) = (of(&before), of(&after));
                prop_assert_eq!(had.is_empty(), has.is_empty(), "{} lost its login", name);
                prop_assert!(has.iter().filter(|(_, keyed)| !keyed).count() <= 1);
                prop_assert_eq!(had.iter().filter(|(_, keyed)| *keyed).count(), has.iter().filter(|(_, keyed)| *keyed).count(), "a copy with an API key is never dropped");
            }
            // Survivors keep their order and their own access token and expiry. Only a missing refresh token is filled in.
            let mut originals = before.accounts.iter();
            for kept in &after.accounts {
                let own = originals.find(|o| o.id == kept.id).expect("order changed");
                let (got, had) = (kept.credentials.as_ref().unwrap(), own.credentials.as_ref().unwrap());
                prop_assert_eq!((&got.access_token, got.expires_at, &got.external_account_id), (&had.access_token, had.expires_at, &had.external_account_id));
                if got.refresh_token != had.refresh_token {
                    prop_assert!(had.refresh_token.as_deref().unwrap_or("").is_empty());
                    prop_assert!(before.accounts.iter().any(|o| workspace(o) == workspace(own) && o.credentials.as_ref().unwrap().refresh_token == got.refresh_token));
                }
                if workspace(own).is_none() { prop_assert_eq!(json!(kept), json!(own)); }
            }
            // Nothing keeps pointing at a dropped copy.
            let ids: BTreeSet<&String> = after.accounts.iter().map(|a| &a.id).collect();
            prop_assert!(after.usage_ledger.keys().chain(after.api_credit_vaults.keys()).chain(after.active_api_accounts.values()).all(|id| ids.contains(id)));
        }
    }

    /// Fails today. `record_account_usage_delta` in src/store.rs starts an account's ledger with the reported percentage.
    /// JSON writes NaN as `null`, which is no `f64`, so the next start takes the whole file for corrupt and begins with an
    /// empty store. Antigravity can report it: `parse_summary_windows` accepts a `remainingFraction` of "NaN".
    #[test]
    #[ignore = "known defect in src/store.rs"]
    fn known_defect_one_nan_percentage_makes_the_whole_store_unreadable() {
        let mut record = World::default().sign_in(4);
        record.windows[0].used_percent = Some(f64::NAN);
        let disk = Disk(Store::test_fixture(PersistedStore::default()));
        run(disk.0.upsert_account(record)).unwrap();
        serde_json::from_slice::<PersistedStore>(&fs::read(disk.0.store_path()).unwrap()).unwrap();
    }

    /// Adds an account together with everything the store files under its id.
    fn record_everywhere(store: &mut PersistedStore, acc: AccountRecord, has_key: bool) {
        store.usage_ledger.insert(acc.id.clone(), AccountUsageLedger {
            provider: acc.provider, last_weekly_used_pct: Some(1.0), last_weekly_resets_at: None, seed_used_pct: 1.0, seed_window_resets_at: None, daily_deltas: vec![],
        });
        store.api_credit_vaults.insert(acc.id.clone(), ApiCreditVaultMeta { has_key, ..Default::default() });
        store.active_api_accounts.insert(acc.provider, acc.id.clone());
        store.accounts.push(acc);
    }
}

/// Archive search, secret redaction and recovery from damaged files.
mod vault_archive {
    use super::{TempDir, cases};
    use crate::{
        sessions::compose_hangul,
        vault::{self, VaultExportFormat},
    };
    use proptest::{collection::vec, option, prelude::*, sample::{Index, select}, strategy::Union};
    use ruzstd::{decoding::StreamingDecoder, encoding::{CompressionLevel, compress_to_vec}};
    use serde_json::{Value, json};
    use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read, os::unix::fs::PermissionsExt, path::PathBuf};

    const SHARD: &str = "vault/months/2026-11.jsonl.zst";
    const INDEX: &str = "vault/manifest.json";

    /// Letters whose lowercase form is longer or shorter in chars or bytes, Hangul in both forms, and clusters.
    const TRICKY: &[&str] = &[
        "İ", "ß", "ẞ", "ﬁ", "ŉ", "ǰ", "ΐ", "Σ", "ς", "σ", "Ⱥ", "ⱥ", "\u{212a}", "\u{212b}", "가", "각", "힣", "한글 검색", "ᄒ", "ᅡ", "ᆫ", "ㅎ",
        "👩‍👩‍👧‍👦", "🏳️‍🌈", "🇰🇷", "e\u{301}", "\u{307}", "\u{200d}", "\u{feff}", "\u{3000}", "\u{a0}", "\n", "\t", "  ",
    ];

    fn prose(pieces: std::ops::RangeInclusive<usize>) -> impl Strategy<Value = String> {
        // `<` would start markup, which user turns are cleaned of.
        let stray = any::<char>().prop_filter("markup", |c| *c != '<').prop_map(String::from);
        vec(prop_oneof![5 => select(TRICKY).prop_map(str::to_owned), 3 => "[a-zA-Z]{1,9} ?", 1 => stray], pieces).prop_map(|p| p.concat())
    }
    /// Hangul syllables as separate Jamo, the way macOS file names and some pasted text spell them.
    fn decompose_hangul(text: &str) -> String {
        text.chars().flat_map(|c| {
            let jamo = ('가'..='힣').contains(&c).then(|| {
                let n = c as u32 - 0xac00;
                [Some(0x1100 + n / 588), Some(0x1161 + n % 588 / 28), (n % 28 > 0).then_some(0x11a7 + n % 28)].map(|j| j.and_then(char::from_u32))
            });
            jamo.unwrap_or([Some(c), None, None]).into_iter().flatten()
        }).collect()
    }
    fn fold(text: &str) -> String { text.chars().flat_map(char::to_lowercase).collect() }
    fn one_line(text: &str) -> String { text.split_whitespace().collect::<Vec<_>>().join(" ") }

    fn turn(second: usize, role: &str, text: &str) -> Value { json!({"role": role, "ts": format!("2026-11-15T10:00:{second:02}Z"), "text": text}) }
    fn record(key: &str, turns: &[Value]) -> Value {
        json!({
            "v": 1, "session_key": key, "provider": "codex", "month": "2026-11", "started_at": "2026-11-15T10:00:00Z", "ended_at": "2026-11-15T10:00:59Z",
            "user_turns": 1, "assistant_turns": turns.len() - 1, "tool_calls": 0, "turns": turns,
        })
    }
    fn jsonl(rows: impl IntoIterator<Item = Value>) -> String { rows.into_iter().map(|r| format!("{r}\n")).collect() }
    fn zst(text: &str) -> Vec<u8> { compress_to_vec(text.as_bytes(), CompressionLevel::Fastest) }

    /// Every record that decodes and parses, by session, and whether anything in the file is damaged.
    fn decode(bytes: &[u8]) -> (BTreeMap<String, Value>, bool) {
        let (mut text, mut damaged) = (Vec::new(), false);
        match StreamingDecoder::new(bytes) {
            Ok(mut decoder) => {
                damaged |= decoder.read_to_end(&mut text).is_err();
                let expected = decoder.decoder.get_checksum_from_data();
                damaged |= expected.is_some() && expected != decoder.decoder.get_calculated_checksum();
            }
            Err(_) => damaged = true,
        }
        let mut records = BTreeMap::new();
        for line in String::from_utf8_lossy(&text).lines().filter(|l| !l.is_empty()) {
            match serde_json::from_str::<vault::VaultSessionRecord>(line) {
                Ok(rec) => { records.insert(rec.session_key.clone(), json!(rec)); }
                Err(_) => damaged = true,
            }
        }
        (records, damaged)
    }

    proptest! {
        #![proptest_config(cases(128))]

        #[test]
        fn snippets_survive_letters_that_change_length_when_lowercased(
            raw in prose(1..=120), picks in vec((any::<Index>(), 1usize..=24, 0u8..=3), 1..=4),
        ) {
            // The archive composes Hangul before it stores a turn.
            let text = compose_hangul(raw.trim());
            prop_assume!(!text.is_empty());
            let t = TempDir::new();
            t.write(SHARD, zst(&jsonl([record("codex:s", &[turn(0, "user", &text)])])));

            let chars: Vec<char> = text.chars().collect();
            for (from, len, case) in picks {
                let from = from.index(chars.len());
                let slice: String = chars[from..(from + len).min(chars.len())].iter().collect();
                let query = match case { 1 => slice.to_uppercase(), 2 => slice.to_lowercase(), _ => slice };
                let typed = if case == 3 { decompose_hangul(&query) } else { query.clone() };
                let found = vault::search_vault_at(&t.path("vault"), &typed, None, 10).unwrap();
                prop_assert_eq!(found.total_hits, found.hits.len());

                let wanted = fold(query.trim());
                // Whether a capital sigma becomes σ or ς depends on its neighbours, so a cut-out piece may differ.
                if !text.contains('Σ') && !query.contains('Σ') {
                    prop_assert_eq!(found.total_hits == 1, !wanted.is_empty() && fold(&text).contains(&wanted), "{:?}", query);
                }
                if let Some(hit) = found.hits.first() {
                    let snippet = &hit.snippet;
                    prop_assert!(snippet.chars().count() <= 42 + wanted.chars().count() + 88 + 2, "{:?}", snippet);
                    let loose = |s: &str| fold(&one_line(s)).replace('ς', "σ");
                    prop_assert!(loose(snippet).contains(&loose(&query)), "{:?} is not in {:?}", query, snippet);
                    prop_assert!(one_line(&text).contains(snippet.trim_matches('…')), "{:?} is not from the text", snippet);
                }
            }
        }
    }

    const SECRET: &str = "[REDACTED_SECRET]";
    /// Text that stays, then the shape of the secret, then its marker. The shortest forms sit at the documented minimum.
    const SHAPES: &[(&str, &str, &str)] = &[
        ("", "sk-ant-api03-[A-Za-z0-9_-]{20,95}", SECRET),
        ("", "sk-ant-[A-Za-z0-9_-]{20}", SECRET),
        ("", "sk-proj-[A-Za-z0-9_-]{20,156}", SECRET),
        ("", "sk-[A-Za-z0-9]{24,48}", SECRET),
        ("", "sk-svcacct-[A-Za-z0-9_-]{24,90}", SECRET),
        ("", "AIza[A-Za-z0-9_-]{28,35}", SECRET),
        ("", "gh[pous]_[A-Za-z0-9]{24,36}", SECRET),
        ("", "github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59}", SECRET),
        ("", "xox[bpar]-[0-9]{10}-[A-Za-z0-9]{24}", SECRET),
        ("", "AKIA[A-Z0-9]{16}", "[REDACTED_AWS_KEY]"),
        ("Bearer ", "[A-Za-z0-9_.-]{24,120}", "[REDACTED_TOKEN]"),
        ("", "[1-9][0-9]{6,11}:AA[A-Za-z0-9_-]{27,33}", "[REDACTED_BOT_TOKEN]"),
        ("", "-----BEGIN RSA PRIVATE KEY-----\n([A-Za-z0-9+/]{64}\n){1,4}-----END RSA PRIVATE KEY-----", "[REDACTED_PRIVATE_KEY]"),
    ];

    /// A message as the user typed it, what may be stored of it, and the secrets that may not.
    #[derive(Debug, Clone)]
    struct Message { raw: String, clean: String, secrets: Vec<String> }

    fn message() -> impl Strategy<Value = Message> {
        let secret = Union::new(SHAPES.iter().map(|&(keeps, shape, marker)| shape.prop_map(move |s| (keeps, s, marker)).boxed()));
        // Any of these ends a token, multi-byte characters included.
        let glue = || select(vec![" ", "\n", "\"", "'", ",", ";", ")", "}", "=\"", "가", "İ", "🙂", "\u{301}"]);
        // Too short or incomplete to be a credential, so they have to stay readable.
        let lookalike = select(vec!["", "sk-learn ", "ghp_short ", "AIza ", "AKIA1234 ", "Bearer me ", "1234567:AA ", "sk-ant-api03 "]);
        vec((prose(0..=8), lookalike, glue(), secret, glue()), 1..=3).prop_map(|parts| {
            let mut m = Message { raw: "Rotate ".into(), clean: "Rotate ".into(), secrets: vec![] };
            for (text, lookalike, before, (keeps, secret, marker), after) in parts {
                m.raw.extend([&text, lookalike, before, keeps, &secret, after]);
                m.clean.extend([&text, lookalike, before, keeps, marker, after]);
                m.secrets.push(secret);
            }
            m.raw.push_str("done");
            m.clean.push_str("done");
            m
        })
    }
    /// The first run of eight secret characters found in `text`. The start of a secret does not count, because prefixes
    /// such as `github_pat_` are public.
    fn leaked<'a>(text: &str, secrets: &'a [String]) -> Option<&'a str> {
        let body = |s: &'a String| s[12..].lines().filter(|l| !l.contains("PRIVATE KEY"));
        secrets.iter().flat_map(body).flat_map(|l| (0..l.len().saturating_sub(7)).map(move |i| &l[i..i + 8])).find(|part| text.contains(part))
    }

    proptest! {
        #![proptest_config(cases(192))]

        #[test]
        fn every_secret_is_replaced_and_nothing_else_is(m in message()) {
            let (clean, hits) = vault::redact_secrets_in_text(&m.raw);
            prop_assert_eq!(&clean, &m.clean);
            prop_assert_eq!(hits, m.secrets.len() as u64);
            prop_assert_eq!(vault::redact_secrets_in_text(&clean), (clean.clone(), 0), "redacting twice changes nothing");
        }
    }

    /// Codex transcript with one user turn and one answer.
    fn codex_transcript(id: &str, ask: &str, answer: &str) -> String {
        let message = |role: &str, kind: &str, text: &str| json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]});
        let rows = [("session_meta", json!({"id": id, "cwd": "/fixture/app"})), ("response_item", message("user", "input_text", ask)), ("response_item", message("assistant", "output_text", answer))];
        jsonl(rows.into_iter().enumerate().map(|(s, (kind, payload))| json!({"timestamp": format!("2026-11-15T11:00:{s:02}Z"), "type": kind, "payload": payload})))
    }
    fn claude_transcript(id: &str, ask: &str, answer: &str) -> String {
        jsonl([("user", json!(ask)), ("assistant", json!([{"type": "text", "text": answer}]))].into_iter().enumerate().map(|(s, (role, content))| {
            json!({"type": role, "sessionId": id, "cwd": "/fixture/app", "timestamp": format!("2026-11-15T10:00:{s:02}Z"),
                "message": {"role": role, "id": format!("m{s}"), "model": "claude-fixture", "content": content}})
        }))
    }
    fn sync(t: &TempDir) -> vault::VaultSyncResult { vault::sync_vault_in(&t.path("home"), &t.path("vault"), false).unwrap() }
    fn export(t: &TempDir, format: VaultExportFormat) -> String {
        fs::read_to_string(vault::export_vault_to_dir(&t.path("vault"), &t.path("out"), format).unwrap().file_path).unwrap()
    }
    /// Damaged versions of a vault file that were moved out of the way.
    fn set_aside(t: &TempDir, rel: &str) -> Vec<PathBuf> {
        let file = t.path(rel);
        let prefix = format!("{}.corrupt.", file.display());
        fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_str().unwrap().starts_with(&prefix)).collect()
    }

    proptest! {
        #![proptest_config(cases(8))]

        #[test]
        fn no_secret_reaches_the_archive_the_index_search_or_an_export(
            [ask, answer, other] in [message(), message(), message()], filler in prop_oneof![Just(0usize), 32_500usize..=32_760],
        ) {
            let t = TempDir::new();
            t.write("home/.codex/sessions/a.jsonl", codex_transcript("a", &ask.raw, &answer.raw));
            // Long turns are cut near 32,768 characters. A secret on that line must not be cut into a readable half.
            t.write("home/.claude/projects/demo/b.jsonl", claude_transcript("b", &other.raw, &format!("{}{}", "word ".repeat(filler / 5), answer.raw)));
            let secrets = [&ask, &answer, &other, &answer].map(|m| m.secrets.clone()).concat();
            let count = secrets.len() as u64;
            prop_assert_eq!(sync(&t).redactions_applied, count);
            prop_assert_eq!(vault::load_manifest_at(&t.path("vault")).total_redactions, count);

            let archived = vault::get_vault_session_at(&t.path("vault"), "codex:a").unwrap().unwrap();
            prop_assert_eq!(&archived.turns[0].text, &compose_hangul(&ask.clean));
            prop_assert_eq!(&archived.turns[1].text, &compose_hangul(&answer.clean));
            let found = vault::search_vault_at(&t.path("vault"), "rotate", None, 10).unwrap();
            prop_assert_eq!(found.total_hits, 2);
            for secret in &secrets {
                prop_assert_eq!(vault::search_vault_at(&t.path("vault"), &secret[secret.len() - 16..], None, 10).unwrap().total_hits, 0);
            }
            let (records, damaged) = decode(&fs::read(t.path(SHARD)).unwrap());
            prop_assert!(!damaged);
            for (place, text) in [
                ("shard", json!(records).to_string()), ("index", fs::read_to_string(t.path(INDEX)).unwrap()),
                ("search", json!(found).to_string()), ("archive export", export(&t, VaultExportFormat::ArchiveJsonl)), ("training export", export(&t, VaultExportFormat::SftJsonl)),
            ] {
                prop_assert_eq!(leaked(&text, &secrets), None, "{}", place);
            }
        }
    }

    #[derive(Debug, Clone)]
    enum Damage { Cut(Index), Flip(Index, u8), Overwrite(Index, Vec<u8>), Replace(Vec<u8>), BadLine(Index, &'static str) }

    impl Damage {
        fn apply(&self, shard: &[u8]) -> Vec<u8> {
            let mut bytes = shard.to_vec();
            match self {
                Self::Cut(at) => bytes.truncate(at.index(shard.len())),
                Self::Flip(at, mask) => bytes[at.index(shard.len())] ^= mask,
                Self::Overwrite(at, with) => bytes.iter_mut().skip(at.index(shard.len())).zip(with).for_each(|(b, w)| *b = *w),
                Self::Replace(with) => bytes.clone_from(with),
                Self::BadLine(at, line) => {
                    let mut text = String::new();
                    StreamingDecoder::new(shard).unwrap().read_to_string(&mut text).unwrap();
                    let mut lines: Vec<&str> = text.lines().collect();
                    lines.insert(at.index(lines.len() + 1), line);
                    bytes = zst(&(lines.join("\n") + "\n"));
                }
            }
            bytes
        }
    }
    fn damage() -> impl Strategy<Value = Damage> {
        prop_oneof![
            any::<Index>().prop_map(Damage::Cut),
            (any::<Index>(), 1u8..).prop_map(|(at, mask)| Damage::Flip(at, mask)),
            (any::<Index>(), vec(any::<u8>(), 1..=32)).prop_map(|(at, with)| Damage::Overwrite(at, with)),
            vec(any::<u8>(), 0..=200).prop_map(Damage::Replace),
            (any::<Index>(), select(vec!["{", "not json", "{\"v\":1}", "[]"])).prop_map(|(at, line)| Damage::BadLine(at, line)),
        ]
    }

    proptest! {
        #![proptest_config(cases(16))]

        #[test]
        fn a_damaged_month_is_set_aside_whole_and_everything_readable_is_kept(
            asks in vec(prose(1..=40), 2..=5), rotated in vec(any::<bool>(), 5), damage in damage(),
        ) {
            let t = TempDir::new();
            let source = |i: usize| format!("home/.codex/sessions/s{i}.jsonl");
            for (i, ask) in asks.iter().enumerate() { t.write(&source(i), codex_transcript(&format!("s{i}"), &format!("Ask {ask}"), &format!("Answer {i}"))); }
            sync(&t);
            let (original, _) = decode(&fs::read(t.path(SHARD)).unwrap());
            prop_assert_eq!(original.len(), asks.len());
            // Some transcripts are gone by now, so the archive is the only copy.
            let gone: BTreeSet<String> = (0..asks.len()).filter(|&i| rotated[i]).map(|i| { fs::remove_file(t.path(&source(i))).unwrap(); format!("codex:s{i}") }).collect();

            let bytes = damage.apply(&fs::read(t.path(SHARD)).unwrap());
            fs::set_permissions(t.write(SHARD, &bytes), fs::Permissions::from_mode(0o644)).unwrap();
            let (readable, damaged) = decode(&bytes);

            // Reading never touches the damaged file, and shows whatever can still be read.
            let exported: BTreeMap<String, Value> = export(&t, VaultExportFormat::ArchiveJsonl).lines().map(|l| serde_json::from_str(l).unwrap())
                .map(|rec: Value| (rec["session_key"].as_str().unwrap().to_owned(), rec)).collect();
            prop_assert_eq!(&exported, &readable);
            vault::search_vault_at(&t.path("vault"), "answer", None, 10).unwrap();
            prop_assert_eq!(&fs::read(t.path(SHARD)).unwrap(), &bytes);
            prop_assert!(set_aside(&t, SHARD).is_empty());

            // The next session of that month needs a rewrite, which has to keep the damaged bytes and the readable records.
            t.write("home/.codex/sessions/new.jsonl", codex_transcript("new", "Ask something new", "Answer new"));
            sync(&t);
            let (repaired, still_damaged) = decode(&fs::read(t.path(SHARD)).unwrap());
            prop_assert!(!still_damaged && repaired.contains_key("codex:new"));
            for (key, rec) in &readable { prop_assert_eq!(repaired.get(key), Some(rec), "{} was readable", key); }
            let kept = set_aside(&t, SHARD);
            prop_assert_eq!(kept.len(), usize::from(damaged));
            for path in &kept {
                prop_assert_eq!(&fs::read(path).unwrap(), &bytes);
                prop_assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
            }

            // Whatever was lost comes back from its transcript, and the damaged file is not set aside again. A record that
            // still parses counts as readable, even if the damage changed a letter in it.
            sync(&t);
            let (healed, _) = decode(&fs::read(t.path(SHARD)).unwrap());
            for (key, rec) in original.iter().filter(|(key, _)| !gone.contains(*key)) {
                prop_assert_eq!(healed.get(key), Some(readable.get(key).unwrap_or(rec)), "{} still has its transcript", key);
            }
            prop_assert_eq!(set_aside(&t, SHARD), kept);
            // A session that only the damaged file holds stays listed.
            let index = vault::load_manifest_at(&t.path("vault")).sessions;
            prop_assert!(original.keys().all(|key| index.contains_key(key)));
        }

        #[test]
        fn a_damaged_index_is_set_aside_whole_and_rebuilt_from_the_months(
            asks in vec(prose(1..=20), 1..=4), auto_sync in any::<bool>(), cut in any::<Index>(), garbage in option::weighted(0.3, vec(any::<u8>(), 0..=64)),
        ) {
            let t = TempDir::new();
            t.write(SHARD, zst(&jsonl(asks.iter().enumerate().map(|(i, ask)| record(&format!("codex:s{i}"), &[turn(0, "user", &format!("Ask {ask}"))])))));
            let mut index = vault::load_manifest_at(&t.path("vault"));
            prop_assert_eq!(index.sessions.len(), asks.len());
            index.auto_sync = auto_sync;
            let healthy = serde_json::to_vec_pretty(&index).unwrap();
            let damaged = garbage.unwrap_or_else(|| healthy[..cut.index(healthy.len())].to_vec());
            t.write(INDEX, &damaged);
            // The second load finds the repaired index and leaves the damaged one alone.
            for _ in 0..2 {
                let rebuilt = vault::load_manifest_at(&t.path("vault"));
                prop_assert!(rebuilt.sessions.keys().eq(index.sessions.keys()));
                // Turning auto-sync off is the user's choice, so it counts for as long as it can be read.
                prop_assert_eq!(rebuilt.auto_sync, !String::from_utf8_lossy(&damaged).contains("\"auto_sync\": false"));
                let kept = set_aside(&t, INDEX);
                prop_assert_eq!(kept.len(), 1);
                prop_assert_eq!(&fs::read(&kept[0]).unwrap(), &damaged);
            }
        }
    }

    /// The intact zstd blocks of a cut file, closed with an empty last block so that a reader delivers all of them.
    fn intact_blocks(cut: &[u8]) -> Vec<u8> {
        let flags = cut[4];
        let single_segment = flags & 0x20 != 0;
        let dictionary = [0, 1, 2, 4][usize::from(flags & 3)];
        let content_size = [usize::from(single_segment), 2, 4, 8][usize::from(flags >> 6)];
        let mut end = 5 + usize::from(!single_segment) + dictionary + content_size;
        while let Some(&[a, b, c]) = cut.get(end..).and_then(|rest| rest.first_chunk()) {
            // Bit 0 marks the last block and bits 1-2 hold its type. Type 1 repeats a single byte.
            let header = u32::from_le_bytes([a, b, c, 0]);
            let length = if (header >> 1) & 3 == 1 { 1 } else { (header >> 3) as usize };
            if header & 1 == 1 || end + 3 + length > cut.len() { break; }
            end += 3 + length;
        }
        let mut frame = cut[..end].to_vec();
        frame[4] &= !0x04; // No checksum follows.
        frame.extend([1, 0, 0]);
        frame
    }

    /// Fails today. The zstd reader keeps back the last 128 KB it decoded until the file is complete, and
    /// `read_transcript_lines_checked` in src/recap.rs stops at the error, so the records right before a cut are not
    /// carried over. They are only left in the file that was set aside.
    #[test]
    #[ignore = "known defect in src/recap.rs"]
    fn known_defect_readable_records_right_before_a_cut_are_not_carried_over() {
        // Random words hardly compress, so this month takes several blocks.
        let mut state = 1u64;
        let mut word = || { state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1); format!("{:x} ", state >> 16) };
        let shard = zst(&jsonl((0..40).map(|i| record(&format!("codex:{i:02}"), &[turn(0, "user", &(0..900).map(|_| word()).collect::<String>())]))));
        let cut = &shard[..shard.len() * 9 / 10];
        let t = TempDir::new();
        t.write(SHARD, cut);
        assert_eq!(vault::load_manifest_at(&t.path("vault")).sessions.len(), decode(&intact_blocks(cut)).0.len());
    }
}

/// What the manifest asks of the compiler, and proof that this compiler delivers it.
mod toolchain {
    use super::{TempDir, cases};
    use proptest::{array::{uniform4, uniform8}, prelude::*};
    use std::{cell::Cell, collections::BTreeMap, fs, num::NonZero, path::{Path, PathBuf}, process::{Command, Output, Stdio}, sync::SyncView, thread};

    const MANIFEST: &str = include_str!("../Cargo.toml");
    const MSRV: &str = "1.101.0";

    /// The `key = value` pairs of one table. The manifests here keep each pair on one line.
    fn table(manifest: &str, name: &str) -> BTreeMap<String, String> {
        let mut pairs = BTreeMap::new();
        let mut inside = false;
        for line in manifest.lines().map(str::trim) {
            if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                inside = header == name;
            } else if inside && let Some((key, value)) = line.split_once('=') {
                pairs.insert(key.trim().to_owned(), value.trim().trim_matches('"').to_owned());
            }
        }
        pairs
    }
    /// A tool of the toolchain that built this test, whatever `PATH` says.
    fn tool(name: &str) -> PathBuf { Path::new(env!("CARGO")).with_file_name(name) }
    /// Runs all commands side by side.
    fn run_all<const N: usize>(commands: [&mut Command; N]) -> [Output; N] {
        commands.map(|c| c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()).map(|child| child.wait_with_output().unwrap())
    }

    #[test]
    fn every_workspace_crate_inherits_the_msrv_and_the_lints() {
        assert_eq!(table(MANIFEST, "workspace.package")["rust-version"], MSRV);
        assert_eq!(env!("CARGO_PKG_RUST_VERSION"), MSRV);
        let members = MANIFEST.split_once("\nmembers = [").unwrap().1.split_once(']').unwrap().0;
        let members: Vec<&str> = members.split(',').map(|m| m.trim().trim_matches('"')).filter(|m| !m.is_empty()).collect();
        assert!(members.contains(&".") && members.len() >= 3, "{members:?}");
        for member in members {
            let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(member).join("Cargo.toml")).unwrap();
            let package = table(&manifest, "package");
            assert_eq!(package.get("rust-version.workspace").map(String::as_str), Some("true"), "{member}");
            assert_eq!(package.get("edition.workspace").map(String::as_str), Some("true"), "{member}");
            assert_eq!(table(&manifest, "lints").get("workspace").map(String::as_str), Some("true"), "{member}");
        }
    }

    #[test]
    fn the_configured_lints_reject_a_guard_that_is_dropped_at_once() {
        let lints = table(MANIFEST, "workspace.lints.rust");
        assert_eq!((lints["let_underscore_drop_guard"].as_str(), lints["let_underscore_lock"].as_str()), ("deny", "deny"));
        let t = TempDir::new();
        let rustc = |name: &str, body: &str| {
            let source = t.write(&format!("{name}.rs"), format!("use std::{{mem::DropGuard, sync::Mutex}};\npub fn f(m: &Mutex<u32>) {{ {body} }}\n"));
            let mut command = Command::new(tool("rustc"));
            // Warnings are errors too, so a lint name this compiler does not know would fail the good source.
            command.args(["--edition=2024", "--crate-type=lib", "--emit=metadata", "-Dwarnings"]).arg("--out-dir").arg(&t.0).arg(source);
            for (lint, level) in &lints { command.arg(format!("--{level}={lint}")); }
            command
        };
        let [good, guard, lock] = run_all([
            &mut rustc("good", "let _guard = DropGuard::new((), |()| ()); let _lock = m.lock();"),
            &mut rustc("guard", "let _ = DropGuard::new((), |()| ()); let _lock = m.lock();"),
            &mut rustc("lock", "let _guard = DropGuard::new((), |()| ()); let _ = m.lock();"),
        ]);
        let text = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(good.status.success(), "{}", text(&good));
        assert!(!guard.status.success() && text(&guard).contains("non-binding let on a `DropGuard`"), "{}", text(&guard));
        assert!(!lock.status.success() && text(&lock).contains("non-binding let on a synchronization lock"), "{}", text(&lock));
    }

    #[test]
    fn a_release_binary_does_not_name_the_directory_it_was_built_in() {
        let release = table(MANIFEST, "profile.release");
        assert_eq!(release["trim-paths"], "object");
        // Code from outside the workspace is compiled by absolute path, like every crate in the registry.
        let t = TempDir::new();
        t.write("outside/Cargo.toml", "[package]\nname = \"outside\"\nversion = \"0.0.0\"\nedition = \"2024\"\n");
        t.write("outside/src/lib.rs", "pub fn here() -> &'static str { file!() }\n");
        let build = |name: &str, trim_paths: &str| {
            let profile = format!("[profile.release]\nopt-level = 0\nstrip = \"{}\"\ntrim-paths = \"{trim_paths}\"\n", release["strip"]);
            t.write(&format!("{name}/src/main.rs"), "fn main() { println!(\"{}\", outside::here()); }\n");
            let manifest = t.write(&format!("{name}/Cargo.toml"), format!(
                "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[workspace]\n[dependencies]\noutside = {{ path = \"../outside\" }}\n{profile}"
            ));
            let mut command = Command::new(tool("cargo"));
            command.args(["build", "--release", "--offline", "--quiet", "--manifest-path"]).arg(manifest).arg("--target-dir").arg(t.path(&format!("{name}/target")));
            command.env_remove("CARGO_BUILD_TARGET"); // It would move the binary.
            command
        };
        for built in run_all([&mut build("trimmed", &release["trim-paths"]), &mut build("control", "none")]) {
            assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        }
        let here = t.0.file_name().unwrap().as_encoded_bytes();
        let names_it = |name: &str| fs::read(t.path(&format!("{name}/target/release/probe"))).unwrap().windows(here.len()).any(|w| w == here);
        assert!(names_it("control"), "without trimming the path is there, so its absence means something");
        assert!(!names_it("trimmed"));
    }

    /// The same function under each `optimize` mode. A mode may change speed and size, never the result.
    macro_rules! tightest_share {
        ($($name:ident $(#[$mode:meta])?),+) => {
            $($(#[$mode])? fn $name(meters: &[(u32, NonZero<u32>)]) -> Option<u32> {
                meters.iter().map(|&(used, limit)| 100u32.saturating_sub((u64::from(used) * 100 / u64::from(limit.get())).min(100) as u32)).min()
            })+
        };
    }
    tightest_share!(plain, fast #[optimize(speed)], small #[optimize(size)]);

    #[test]
    fn a_sync_view_is_shareable_whatever_it_holds() {
        fn shareable<T: Send + Sync>(value: T) -> T { value }
        // A bare `Cell` is not `Sync`. The view allows it because only `&mut` reaches the contents.
        let mut tallies = shareable([0u32; 4].map(|n| SyncView::new(Cell::new(n))));
        thread::scope(|scope| {
            for (tally, rounds) in tallies.iter_mut().zip(1..) {
                let tally = tally.as_mut();
                scope.spawn(move || (0..rounds).for_each(|_| tally.set(tally.get() + 1)));
            }
        });
        assert_eq!(tallies.map(|t| t.into_inner().into_inner()), [1, 2, 3, 4]);
    }

    proptest! {
        #![proptest_config(cases(256))]

        #[test]
        fn an_array_becomes_non_zero_as_a_whole_or_not_at_all(
            raw in uniform8(prop_oneof![1 => Just(0i64), 9 => any::<i64>()]), counts in uniform4(1u32..),
        ) {
            let whole = <[NonZero<i64>; 8]>::try_from(raw);
            prop_assert_eq!(whole.is_ok(), !raw.contains(&0));
            if let Ok(whole) = whole { prop_assert_eq!(<[i64; 8]>::from(whole), raw); }
            prop_assert!(<[NonZero<i64>; 0]>::try_from([0i64; 0]).is_ok(), "an empty array has no zero");
            let limits = <[NonZero<u32>; 4]>::try_from(counts).unwrap();
            prop_assert_eq!(<[u32; 4]>::from(limits), counts);

            let meters: Vec<_> = raw.iter().map(|&n| n as u32).zip(limits.into_iter().cycle()).collect();
            prop_assert_eq!((fast(&meters), small(&meters)), (plain(&meters), plain(&meters)));
        }
    }
}
