//! Deterministic state-machine fuzzers and property tests for nocap's account, quota and bot-queue rules.
//!
//! Each domain has step engines with their own reference model. An engine is driven twice: by seeded
//! `Xoshiro256**` traces, and by `proptest!`, which shrinks whatever fails. Everything is offline: stores live
//! in the temp dir, times are synthetic, and the bot host is a fake that never looks at a real login.
//!
//! A failure prints the domain, the `seed` and every decoded step. To replay one seeded trace:
//! `DEC25_SEED=0x… cargo test --test dec25_opus56_proptest_invariants <test name>`
//!
//! `known_gaps` pins behaviour that falls short of the intended rule. Those tests describe what the code does
//! today; when one fails because the code got better, move its case into the strict engine.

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

/// Fails the current step. The trace runner adds the domain, the seed and all steps.
macro_rules! ensure {
    ($cond:expr, $($why:tt)+) => {
        if !($cond) {
            return Err(format!($($why)+));
        }
    };
}

// ---------------------------------------------------------------------------------------------------------
// Seeded randomness, the trace runner and shared fixtures
// ---------------------------------------------------------------------------------------------------------

mod support {
    use crate::{
        models::{AccountRecord, AccountSource, BankedResetCredit, BillingInfo, PersistedStore, ProviderKind, QuotaWindow},
        store::Store,
    };
    use chrono::{DateTime, Utc};
    use futures_util::future::BoxFuture;
    use proptest::test_runner::{Config, RngSeed, TestCaseError};
    use std::{
        any::Any,
        collections::BTreeMap,
        fmt::{Debug, Write as _},
        ops::{Deref, RangeInclusive},
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        task::Poll,
        time::Instant,
    };

    /// Traces per seeded fuzzer.
    pub const TRACES: usize = 512;

    pub struct SplitMix64(pub u64);

    impl SplitMix64 {
        pub fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
    }

    pub struct Xoshiro256StarStar(pub [u64; 4]);

    impl Xoshiro256StarStar {
        pub fn seeded(seed: u64) -> Self {
            let mut state = SplitMix64(seed);
            Self([state.next_u64(), state.next_u64(), state.next_u64(), state.next_u64()])
        }

        pub fn next_u64(&mut self) -> u64 {
            let s = &mut self.0;
            let out = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
            let t = s[1] << 17;
            s[2] ^= s[0];
            s[3] ^= s[1];
            s[1] ^= s[2];
            s[0] ^= s[3];
            s[2] ^= t;
            s[3] = s[3].rotate_left(45);
            out
        }

        pub fn between(&mut self, range: &RangeInclusive<usize>) -> usize {
            range.start() + (self.next_u64() % (range.end() - range.start() + 1) as u64) as usize
        }
    }

    /// Splits one `u64` into small choices. Zero picks the first option everywhere, which is what proptest
    /// shrinks towards.
    pub struct Choices(pub u64);

    impl Choices {
        pub fn pick(&mut self, options: u64) -> u64 {
            let choice = self.0 % options;
            self.0 /= options;
            choice
        }

        pub fn index(&mut self, options: usize) -> usize {
            self.pick(options as u64) as usize
        }

        pub fn one_of<T: Copy>(&mut self, options: &[T]) -> T {
            options[self.index(options.len())]
        }

        pub fn flag(&mut self) -> bool {
            self.pick(2) == 1
        }
    }

    /// Where a trace is, and what the traces so far have covered.
    #[derive(Default)]
    pub struct Trace {
        pub step: usize,
        pub traces: usize,
        pub steps: usize,
        replay: bool,
        hits: BTreeMap<&'static str, u64>,
    }

    impl Trace {
        pub fn hit(&mut self, case: &'static str) {
            *self.hits.entry(case).or_default() += 1;
        }

        fn absorb(&mut self, other: Trace) {
            self.traces += other.traces;
            self.steps += other.steps;
            for (case, n) in other.hits {
                *self.hits.entry(case).or_default() += n;
            }
        }

        /// A green run proves nothing about a case that never came up.
        pub fn require(&self, cases: &[(&'static str, u64)]) {
            for &(case, least) in cases.iter().filter(|_| !self.replay) {
                let n = self.hits.get(case).copied().unwrap_or(0);
                assert!(n >= least, "`{case}` came up {n} times, expected at least {least}: {:?}", self.hits);
            }
        }
    }

    fn report<O: Debug>(domain: &str, seed: Option<u64>, ops: &[O], step: usize, why: &str) -> String {
        let mut out = format!("[{domain}] failed at step {step}: {why}\n");
        let _ = match seed {
            Some(seed) => writeln!(out, "seed: {seed:#018x} (replay with DEC25_SEED={seed:#x})"),
            None => writeln!(out, "found by proptest, steps already shrunk"),
        };
        for (i, op) in ops.iter().enumerate() {
            let _ = writeln!(out, "{} {i:>3}  {op:?}", if i == step { ">>" } else { "  " });
        }
        out
    }

    fn panic_text(payload: &(dyn Any + Send)) -> String {
        let text = payload.downcast_ref::<String>().map(String::as_str);
        format!("panicked: {}", text.or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("(no message)"))
    }

    fn replay_seed() -> Option<u64> {
        let raw = std::env::var("DEC25_SEED").ok()?;
        let hex = raw.trim().trim_start_matches("0x").replace('_', "");
        Some(u64::from_str_radix(&hex, 16).expect("DEC25_SEED must be the hex seed from a failure report"))
    }

    /// Runs seeded traces on all cores. Panics with the report of the lowest failing trace, so the reported
    /// seed does not depend on scheduling.
    pub fn fuzz<O: Debug>(
        domain: &'static str,
        base_seed: u64,
        traces: usize,
        steps: RangeInclusive<usize>,
        decode: impl Fn(u64) -> O + Sync,
        engine: impl Fn(&[O], &mut Trace) -> Result<(), String> + Sync,
    ) -> Trace {
        let replay = replay_seed();
        let seeds: Vec<u64> = replay.map_or_else(
            || {
                let mut seeds = SplitMix64(base_seed);
                (0..traces).map(|_| seeds.next_u64()).collect()
            },
            |seed| vec![seed],
        );
        // The mounted modules bring their own tests, some with tight timeouts. Leave them most of the machine.
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get() / 3).clamp(1, 4).min(seeds.len());
        let (next, started) = (AtomicUsize::new(0), Instant::now());
        let (total, failure) = (Mutex::new(Trace::default()), Mutex::new(None::<(usize, String)>));
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut seen = Trace::default();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&seed) = seeds.get(i) else { break };
                        if failure.lock().unwrap().as_ref().is_some_and(|(at, _)| i > *at) {
                            break;
                        }
                        let mut rng = Xoshiro256StarStar::seeded(seed);
                        let ops: Vec<O> = (0..rng.between(&steps)).map(|_| decode(rng.next_u64())).collect();
                        seen.step = 0;
                        let why = match catch_unwind(AssertUnwindSafe(|| engine(&ops, &mut seen))) {
                            Ok(Ok(())) => {
                                seen.traces += 1;
                                seen.steps += ops.len();
                                continue;
                            }
                            Ok(Err(why)) => why,
                            Err(payload) => panic_text(payload.as_ref()),
                        };
                        let mut lowest = failure.lock().unwrap();
                        if lowest.as_ref().is_none_or(|(at, _)| i < *at) {
                            *lowest = Some((i, report(domain, Some(seed), &ops, seen.step, &why)));
                        }
                    }
                    total.lock().unwrap().absorb(seen);
                });
            }
        });
        if let Some((_, report)) = failure.into_inner().unwrap() {
            panic!("{report}");
        }
        let mut total = total.into_inner().unwrap();
        total.replay = replay.is_some();
        println!("[{domain}] {} traces, {} steps in {:.2?}: {:?}", total.traces, total.steps, started.elapsed(), total.hits);
        total
    }

    /// Fixed seed and no regression files, so runs repeat exactly and leave the work tree alone.
    pub fn config(cases: u32) -> Config {
        Config {
            cases,
            failure_persistence: None,
            rng_seed: RngSeed::Fixed(0x6E6F_6361_7032_3525),
            max_shrink_iters: 4_096,
            ..Config::default()
        }
    }

    /// Runs one proptest case through the same engine as the seeded traces.
    pub fn check<O: Debug>(
        domain: &'static str,
        raw: &[u64],
        decode: impl Fn(u64) -> O,
        engine: impl Fn(&[O], &mut Trace) -> Result<(), String>,
    ) -> Result<(), TestCaseError> {
        let ops: Vec<O> = raw.iter().map(|&bits| decode(bits)).collect();
        let mut trace = Trace::default();
        engine(&ops, &mut trace).map_err(|why| TestCaseError::fail(report(domain, None, &ops, trace.step, &why)))
    }

    /// What a single poll of a store call shows.
    pub enum FirstPoll<T> {
        /// Finished at once: nothing was written and `generation` stays.
        Unchanged(T),
        /// Waiting for the flush: the change is applied and will raise `generation` by one.
        Committed(BoxFuture<'static, T>),
    }

    /// Polls a store call exactly once. `Store` applies a mutation on its first poll and then only waits for the
    /// disk, so every step of a trace can be checked without a flush per step.
    pub async fn first_poll<T: Send + 'static>(call: impl Future<Output = T> + Send + 'static) -> FirstPoll<T> {
        let mut call: BoxFuture<'static, T> = Box::pin(call);
        match futures_util::poll!(&mut call) {
            Poll::Ready(reply) => FirstPoll::Unchanged(reply),
            Poll::Pending => FirstPoll::Committed(call),
        }
    }

    pub fn on_one_thread<F: Future>(work: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().expect("test runtime").block_on(work)
    }

    /// A store in the temp dir whose file goes away with it, also when a check fails.
    pub struct ScratchStore(Arc<Store>);

    impl ScratchStore {
        pub fn new(data: PersistedStore) -> Self {
            Self(Arc::new(Store::test_fixture(data)))
        }

        pub fn share(&self) -> Arc<Store> {
            Arc::clone(&self.0)
        }
    }

    impl Deref for ScratchStore {
        type Target = Store;
        fn deref(&self) -> &Store {
            &self.0
        }
    }

    impl Drop for ScratchStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.store_path());
        }
    }

    /// 2030-01-07 09:00:00 UTC.
    pub fn t0() -> DateTime<Utc> {
        DateTime::from_timestamp(1_894_006_800, 0).unwrap()
    }

    pub fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).expect("fixture serializes")
    }

    /// The top-level fields in which two records differ.
    pub fn differences(got: &serde_json::Value, want: &serde_json::Value) -> String {
        let (Some(got), Some(want)) = (got.as_object(), want.as_object()) else {
            return format!("got {got}, want {want}");
        };
        let keys: std::collections::BTreeSet<_> = got.keys().chain(want.keys()).collect();
        let differs = keys.into_iter().filter(|k| got.get(*k) != want.get(*k));
        differs.map(|k| format!("\n    {k}: got {:?}, want {:?}", got.get(k), want.get(k))).collect()
    }

    pub fn account(id: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            id: id.into(),
            provider,
            source: AccountSource::OAuth,
            label: id.into(),
            email: None,
            plan: None,
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows: vec![],
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: vec![],
        }
    }

    pub fn window(id: &str, label: &str, seconds: u64, left: f64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: label.into(),
            remaining_percent: Some(left),
            used_percent: Some(100.0 - left),
            window_seconds: Some(seconds),
            resets_at,
            extra_note: None,
        }
    }

    pub fn banked_reset(id: &str, expires_at: DateTime<Utc>, usable_now: Option<bool>) -> BankedResetCredit {
        BankedResetCredit {
            id: id.into(),
            label: "Reset".into(),
            expires_at: Some(expires_at),
            source: "manual".into(),
            grant_id: None,
            usable_now,
            use_requires_limit: None,
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: vec![],
        }
    }

    /// Published test vectors. Without them a typo in the generator would silently change every trace.
    #[test]
    fn generators_match_their_reference_output() {
        let mut split = SplitMix64(0);
        let got = [split.next_u64(), split.next_u64(), split.next_u64()];
        assert_eq!(got, [0xE220_A839_7B1D_CDAF, 0x6E78_9E6A_A1B9_65F4, 0x06C4_5D18_8009_454F]);
        let mut xoshiro = Xoshiro256StarStar([1, 2, 3, 4]);
        let got = [xoshiro.next_u64(), xoshiro.next_u64(), xoshiro.next_u64(), xoshiro.next_u64()];
        assert_eq!(got, [11_520, 0, 1_509_978_240, 1_215_971_899_390_074_240]);
    }

    #[test]
    fn a_failing_trace_reports_its_seed_and_steps() {
        let failure = catch_unwind(|| {
            fuzz("demo", 7, 8, 3..=3, |bits| bits % 10, |_, trace| {
                trace.step = 1;
                Err("broken".into())
            })
        });
        let payload = failure.err().expect("the engine always fails");
        let text = payload.downcast_ref::<String>().expect("report text");
        let first = SplitMix64(7).next_u64();
        assert!(text.contains(&format!("seed: {first:#018x}")), "{text}");
        assert!(text.starts_with("[demo] failed at step 1: broken") && text.contains(">>   1  "), "{text}");
    }
}

// ---------------------------------------------------------------------------------------------------------
// 1. Guarded sync merge and credential rotation
// ---------------------------------------------------------------------------------------------------------

mod d1_guarded_sync {
    use crate::{
        models::{AccountCredentials, AccountRecord, BillingInfo, PersistedStore, ProviderKind, QuotaWindow, UsageProfileStats},
        store::Store,
        support::*,
    };
    use chrono::Duration;
    use futures_util::{FutureExt, future::BoxFuture};
    use proptest::prelude::*;
    use std::{collections::BTreeSet, sync::Arc};

    const DOMAIN: &str = "D1 guarded sync merge";
    const ACCOUNTS: [(&str, ProviderKind); 3] = [
        ("claude-main", ProviderKind::Claude),
        ("codex-main", ProviderKind::Codex),
        ("agy-main", ProviderKind::Antigravity),
    ];
    const POLL_SLOTS: usize = 4;
    const DEFAULT_LABEL: &str = "Claude 로컬 계정";
    const SOURCES: [Option<&str>; 6] =
        [None, Some("api_anchor"), Some("api"), Some("claude_web"), Some("play_store"), Some("manual")];
    const POLL_ERRORS: [&str; 3] = ["HTTP 401 Unauthorized", "HTTP 429 Too Many Requests", "operation timed out"];

    /// What a caller does with a token it had to refresh while polling.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Persist {
        No,
        Yes,
        /// `start_verified_5h_window` saves the token first and then polls against it.
        YesAndRebase,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Relogin {
        SavedAgain,
        ReplacedInPlace,
        BackToPrevious,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Answer {
        Full,
        WithoutEmailAndPlan,
        Failed(&'static str),
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Edit {
        Rename,
        DefaultLabel,
        ToggleEnabled,
        TagsAndManualReset,
    }

    #[derive(Debug, Clone, Copy)]
    enum Op {
        StartPoll { slot: usize, acct: usize },
        InFlightTokenRotation { slot: usize, persist: Persist },
        FinishPollGuarded { slot: usize, answer: Answer, billing: Option<&'static str> },
        WeeklyOnlyPlanSync { slot: usize, failed: bool },
        AccountSwitchOrReOAuth { acct: usize, how: Relogin },
        SignOut { acct: usize },
        DeleteAccount { acct: usize },
        BillingSourceMutation { acct: usize, source: Option<&'static str> },
        UserEdit { acct: usize, edit: Edit },
    }

    fn decode(bits: u64) -> Op {
        let mut c = Choices(bits);
        let kind = c.pick(32);
        // Two busy accounts and a quiet one, so polls really overlap.
        let (slot, acct) = (c.index(POLL_SLOTS), c.one_of(&[0, 0, 1, 1, 2]));
        match kind {
            0..=8 => Op::StartPoll { slot, acct },
            9..=13 => Op::InFlightTokenRotation { slot, persist: c.one_of(&[Persist::No, Persist::Yes, Persist::YesAndRebase]) },
            14..=21 => {
                let answer = match c.pick(6) {
                    0..=2 => Answer::Full,
                    3 | 4 => Answer::WithoutEmailAndPlan,
                    _ => Answer::Failed(c.one_of(&POLL_ERRORS)),
                };
                Op::FinishPollGuarded { slot, answer, billing: c.one_of(&SOURCES) }
            }
            22 | 23 => Op::WeeklyOnlyPlanSync { slot, failed: c.flag() },
            24 | 25 => {
                Op::AccountSwitchOrReOAuth { acct, how: c.one_of(&[Relogin::SavedAgain, Relogin::ReplacedInPlace, Relogin::BackToPrevious]) }
            }
            26 => Op::SignOut { acct },
            27 => Op::DeleteAccount { acct },
            28..=30 => Op::BillingSourceMutation { acct, source: c.one_of(&SOURCES) },
            _ => Op::UserEdit { acct, edit: c.one_of(&[Edit::Rename, Edit::DefaultLabel, Edit::ToggleEnabled, Edit::TagsAndManualReset]) },
        }
    }

    /// One link in a login's rotation chain. Both numbers are unique in a trace and only go up.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Token {
        login: u32,
        rev: u32,
    }

    fn credentials(token: Token) -> AccountCredentials {
        AccountCredentials {
            access_token: Some(format!("access-{}-{}", token.login, token.rev)),
            refresh_token: Some(format!("refresh-{}-{}", token.login, token.rev)),
            id_token: None,
            external_account_id: Some(format!("login-{}", token.login)),
            expires_at: Some(1_900_000_000 + i64::from(token.rev)),
            project_id: None,
        }
    }

    /// Writes what a provider answers for `login`. Every value names that login, so a record that mixes two
    /// logins gives itself away without knowing the merge rules.
    fn show(acc: &mut AccountRecord, login: u32, sample: u32, weekly_only: bool) {
        let left = 100.0 - f64::from(sample * 7 % 90);
        let resets_at = Some(t0() + Duration::hours(24 + i64::from(sample)));
        let metered = |id: &str, label: &str, seconds: u64| QuotaWindow {
            extra_note: Some(format!("login-{login}")),
            ..window(id, label, seconds, left, resets_at)
        };
        let weekly = metered("seven_day", "Weekly (7d)", 604_800);
        acc.windows = if weekly_only {
            vec![weekly, metered("manual-session", "Session (5h)", 18_000)]
        } else {
            vec![metered("five_hour", "Session (5h)", 18_000), weekly]
        };
        acc.email = Some(format!("login-{login}@fixture.invalid"));
        acc.plan = Some(format!("{} login-{login}", if weekly_only { "Ultra" } else { "Team" }));
        acc.api_banked_resets = vec![banked_reset(&format!("login-{login}"), t0() + Duration::days(9), None)];
        acc.extra_credits_balance = Some(f64::from(login * 1_000 + sample % 1_000));
        acc.profile_stats = Some(UsageProfileStats { current_window_tokens: Some(u64::from(login)), ..Default::default() });
        acc.last_synced_at = Some(t0() + Duration::seconds(i64::from(sample)));
        acc.last_error = None;
    }

    fn logins_named_by(acc: &AccountRecord) -> BTreeSet<u32> {
        let named = |text: &str| {
            let digits = text.split("login-").nth(1)?.split(|c: char| !c.is_ascii_digit()).next()?;
            digits.parse().ok()
        };
        let mut logins: BTreeSet<u32> = [&acc.email, &acc.plan].into_iter().flatten().filter_map(|text| named(text)).collect();
        logins.extend(acc.windows.iter().filter_map(|w| named(w.extra_note.as_deref()?)));
        logins.extend(acc.api_banked_resets.iter().filter_map(|b| named(&b.id)));
        logins.extend(acc.credentials.iter().filter_map(|c| named(c.external_account_id.as_deref()?)));
        logins.extend(acc.extra_credits_balance.map(|b| b as u32 / 1_000));
        logins.extend(acc.profile_stats.iter().filter_map(|s| s.current_window_tokens).map(|t| t as u32));
        logins
    }

    /// Who may replace whose renewal date: a stronger or equal source wins.
    fn authority(source: Option<&str>) -> u8 {
        match source {
            None => 0,
            Some("api_anchor") => 1,
            Some("manual") => 3,
            Some(_) => 2,
        }
    }

    fn merged_billing(live: &BillingInfo, polled: &BillingInfo) -> BillingInfo {
        let source = polled.renewal_source.as_deref();
        // Polls only ever learn a renewal date from the provider's API.
        if !matches!(source, Some("api" | "api_anchor")) || authority(source) < authority(live.renewal_source.as_deref()) {
            return live.clone();
        }
        BillingInfo {
            renewal_day: polled.renewal_day,
            next_renewal_date: polled.next_renewal_date.clone(),
            auto_renew: polled.auto_renew,
            renewal_source: polled.renewal_source.clone(),
            currency: live.currency.clone().or_else(|| polled.currency.clone()),
            ..live.clone()
        }
    }

    /// The record after an accepted poll. Whatever is not listed belongs to the user and stays.
    fn merged(live: &AccountRecord, polled: &AccountRecord, session_limit_is_gone: bool) -> AccountRecord {
        let mut windows = polled.windows.clone();
        windows.retain(|w| !session_limit_is_gone || w.window_seconds != Some(18_000));
        AccountRecord {
            windows,
            api_banked_resets: polled.api_banked_resets.clone(),
            extra_credits_balance: polled.extra_credits_balance,
            profile_stats: polled.profile_stats.clone(),
            last_synced_at: polled.last_synced_at,
            last_error: polled.last_error.clone(),
            plan: polled.plan.clone().or_else(|| live.plan.clone()),
            email: polled.email.clone().or_else(|| live.email.clone()),
            credentials: polled.credentials.clone().or_else(|| live.credentials.clone()),
            billing: merged_billing(&live.billing, &polled.billing),
            label: if live.label == DEFAULT_LABEL { &polled.label } else { &live.label }.clone(),
            ..live.clone()
        }
    }

    fn weekly_used(acc: &AccountRecord) -> Option<f64> {
        acc.windows.iter().find(|w| w.id == "seven_day")?.used_percent
    }

    struct Saved {
        record: AccountRecord,
        token: Option<Token>,
        /// The login whose data the record shows. A sign-out keeps the data.
        login: u32,
        /// Usage baseline the ledger should hold.
        ledger_used: Option<f64>,
    }

    struct InFlight {
        acct: usize,
        pre: Option<Token>,
        token: Option<Token>,
        login: u32,
        work: AccountRecord,
        rotated: bool,
        /// Nothing but this poll has changed the account's token since it started.
        undisturbed: bool,
    }

    type Reply = Result<Option<AccountRecord>, String>;

    struct Machine {
        store: ScratchStore,
        accounts: [Option<Saved>; 3],
        previous: [Option<(Token, AccountRecord)>; 3],
        polls: [Option<InFlight>; POLL_SLOTS],
        counter: u32,
        commits: u64,
        unflushed: Vec<(&'static str, BoxFuture<'static, Reply>, Option<serde_json::Value>)>,
    }

    impl Machine {
        fn new() -> Self {
            Self {
                store: ScratchStore::new(PersistedStore::default()),
                accounts: [None, None, None],
                previous: [None, None, None],
                polls: [None, None, None, None],
                counter: 0,
                commits: 0,
                unflushed: Vec::new(),
            }
        }

        fn next(&mut self) -> u32 {
            self.counter += 1;
            self.counter
        }

        fn new_token(&mut self) -> Token {
            Token { login: self.next(), rev: self.next() }
        }

        /// The record the store's next mutation would start from, flushed or not.
        fn staged(&self, acct: usize) -> Option<AccountRecord> {
            let probe = self.store.update_account_if_changed(ACCOUNTS[acct].0, |a| (a.clone(), false));
            probe.now_or_never().expect("reading must not wait").expect("reading cannot fail")
        }

        /// Makes a store call and checks at once whether it was applied or rejected.
        async fn call(
            &mut self,
            what: &'static str,
            call: impl Future<Output = Reply> + Send + 'static,
            should_commit: bool,
            answer: Option<&AccountRecord>,
        ) -> Result<(), String> {
            let want = answer.map(json);
            match first_poll(call).await {
                FirstPoll::Unchanged(got) => {
                    ensure!(!should_commit, "{what} changed nothing but should have been applied");
                    let got = got?.as_ref().map(json);
                    ensure!(got == want, "{what} answered {got:?} instead of {want:?}");
                }
                FirstPoll::Committed(call) => {
                    ensure!(should_commit, "{what} was committed (generation +1) but should have been rejected");
                    self.commits += 1;
                    self.unflushed.push((what, call, want));
                }
            }
            Ok(())
        }

        fn open_poll(&self, from: usize) -> Option<usize> {
            (0..POLL_SLOTS).map(|i| (from + i) % POLL_SLOTS).find(|&slot| self.polls[slot].is_some())
        }

        fn disturb_polls(&mut self, acct: usize) {
            for poll in self.polls.iter_mut().flatten().filter(|p| p.acct == acct) {
                poll.undisturbed = false;
            }
        }

        async fn save(&mut self, acct: usize, token: Token, record: AccountRecord) -> Result<(), String> {
            let ledger_used = if record.enabled { weekly_used(&record) } else { None };
            let kept = self.accounts[acct].as_ref().and_then(|a| a.ledger_used);
            let (store, sent) = (self.store.share(), record.clone());
            self.call("upsert_account", async move { store.upsert_account(sent).await.map(Some) }, true, Some(&record)).await?;
            self.accounts[acct] = Some(Saved { record, token: Some(token), login: token.login, ledger_used: ledger_used.or(kept) });
            Ok(())
        }

        /// A user or import change to a saved account. Unknown accounts are left alone.
        async fn update(
            &mut self,
            acct: usize,
            what: &'static str,
            change: impl Fn(&mut AccountRecord) + Send + Sync + 'static,
        ) -> Result<bool, String> {
            let after = self.accounts[acct].as_ref().map(|saved| {
                let mut record = saved.record.clone();
                change(&mut record);
                record
            });
            let store = self.store.share();
            let call = async move { store.update_account(ACCOUNTS[acct].0, |a| change(a)).await };
            self.call(what, call, after.is_some(), after.as_ref()).await?;
            let (Some(saved), Some(after)) = (&mut self.accounts[acct], after) else { return Ok(false) };
            saved.record = after;
            Ok(true)
        }

        async fn apply(&mut self, op: Op, trace: &mut Trace) -> Result<(), String> {
            match op {
                Op::StartPoll { slot, acct } => {
                    let Some(work) = self.staged(acct) else { return Ok(()) };
                    // With every slot busy, the client drops the poll that was in this one.
                    let free = (0..POLL_SLOTS).map(|i| (slot + i) % POLL_SLOTS).find(|&s| self.polls[s].is_none());
                    let slot = free.unwrap_or(slot);
                    let saved = self.accounts[acct].as_ref().ok_or("the store has an account the model does not")?;
                    let (token, login) = (saved.token, saved.login);
                    self.polls[slot] =
                        Some(InFlight { acct, pre: token, token, login, work, rotated: false, undisturbed: true });
                }
                Op::InFlightTokenRotation { slot, persist } => self.rotate(slot, persist, trace).await?,
                Op::FinishPollGuarded { slot, answer, billing } => self.finish(slot, answer, billing, false, trace).await?,
                Op::WeeklyOnlyPlanSync { slot, failed } => {
                    let answer = if failed { Answer::Failed(POLL_ERRORS[2]) } else { Answer::Full };
                    self.finish(slot, answer, None, true, trace).await?;
                }
                Op::AccountSwitchOrReOAuth { acct, how } => self.relogin(acct, how, trace).await?,
                Op::SignOut { acct } => {
                    if self.update(acct, "sign-out", |a| a.credentials = None).await? {
                        self.accounts[acct].as_mut().expect("just updated").token = None;
                        self.disturb_polls(acct);
                    }
                }
                Op::DeleteAccount { acct } => {
                    let (store, exists) = (self.store.share(), self.accounts[acct].is_some());
                    let call = async move { store.delete_account(ACCOUNTS[acct].0).await.map(|_| None) };
                    self.call("delete_account", call, exists, None).await?;
                    self.accounts[acct] = None;
                    self.disturb_polls(acct);
                }
                Op::BillingSourceMutation { acct, source } => {
                    let n = self.next();
                    let change = move |a: &mut AccountRecord| {
                        a.billing.renewal_source = source.map(str::to_owned);
                        a.billing.renewal_day = source.map(|_| (n % 28 + 1) as u8);
                        a.billing.next_renewal_date = source.map(|_| format!("user-{n}"));
                        a.billing.auto_renew = n % 3 == 0;
                        a.billing.monthly_cost = Some(f64::from(n));
                    };
                    self.update(acct, "billing edit", change).await?;
                }
                Op::UserEdit { acct, edit } => {
                    let n = self.next();
                    let change = move |a: &mut AccountRecord| match edit {
                        Edit::Rename => a.label = format!("renamed-{n}"),
                        Edit::DefaultLabel => a.label = DEFAULT_LABEL.into(),
                        Edit::ToggleEnabled => a.enabled = !a.enabled,
                        Edit::TagsAndManualReset => {
                            a.task_tags = vec![format!("tag-{n}")];
                            a.manual_banked_resets = vec![banked_reset(&format!("user-{n}"), t0() + Duration::days(3), None)];
                        }
                    };
                    self.update(acct, "user edit", change).await?;
                }
            }
            Ok(())
        }

        /// The provider rejects the poll's token and hands out a new one. Callers do this at most once per `pre`;
        /// `known_gaps` covers the exception.
        async fn rotate(&mut self, slot: usize, persist: Persist, trace: &mut Trace) -> Result<(), String> {
            let rev = self.next();
            let Some(slot) = self.open_poll(slot) else { return Ok(()) };
            let poll = self.polls[slot].as_mut().expect("open poll");
            let (Some(old), false) = (poll.token, poll.rotated) else { return Ok(()) };
            let new = Token { rev, ..old };
            poll.token = Some(new);
            poll.work.credentials = Some(credentials(new));
            poll.rotated = true;
            if persist == Persist::No {
                return Ok(());
            }
            let (acct, pre) = (poll.acct, poll.pre);
            if persist == Persist::YesAndRebase {
                (poll.pre, poll.rotated) = (Some(new), false);
            }
            let lands = self.accounts[acct].as_ref().is_some_and(|a| a.token == pre);
            let (store, before, after) = (self.store.share(), pre.map(credentials), credentials(new));
            let call = async move {
                store.persist_rotated_credentials(ACCOUNTS[acct].0, before.as_ref(), Some(&after)).await;
                Ok(None)
            };
            self.call("persist_rotated_credentials", call, lands, None).await?;
            if lands {
                for other in self.polls.iter_mut().enumerate().filter(|(i, _)| *i != slot).filter_map(|(_, p)| p.as_mut()) {
                    other.undisturbed &= other.acct != acct;
                }
                let saved = self.accounts[acct].as_mut().expect("the token landed here");
                saved.token = Some(new);
                saved.record.credentials = Some(credentials(new));
                trace.hit("rotation persisted in flight");
            } else {
                trace.hit("late rotation refused");
            }
            Ok(())
        }

        async fn relogin(&mut self, acct: usize, how: Relogin, trace: &mut Trace) -> Result<(), String> {
            let (token, sample) = (self.new_token(), self.next());
            let outgoing = self.accounts[acct].as_ref().and_then(|a| Some((a.token?, a.record.clone())));
            match (how, self.accounts[acct].is_some(), self.previous[acct].take()) {
                (Relogin::ReplacedInPlace, true, _) => {
                    let change = move |a: &mut AccountRecord| {
                        show(a, token.login, sample, false);
                        a.credentials = Some(credentials(token));
                    };
                    self.update(acct, "re-login in place", change).await?;
                    let saved = self.accounts[acct].as_mut().expect("just updated");
                    (saved.token, saved.login) = (Some(token), token.login);
                    trace.hit("login replaced in place");
                }
                (Relogin::BackToPrevious, true, Some((token, record))) => {
                    self.save(acct, token, record).await?;
                    trace.hit("switched back to the previous login");
                }
                _ => {
                    let mut record = account(ACCOUNTS[acct].0, ACCOUNTS[acct].1);
                    show(&mut record, token.login, sample, false);
                    record.credentials = Some(credentials(token));
                    self.save(acct, token, record).await?;
                    trace.hit("login saved");
                }
            }
            self.previous[acct] = outgoing;
            self.disturb_polls(acct);
            Ok(())
        }

        /// What the poll brings home. Its billing starts as the copy taken when the poll began.
        fn polled(&mut self, poll: &InFlight, answer: Answer, billing: Option<&'static str>, weekly_only: bool) -> AccountRecord {
            let sample = self.next();
            let mut polled = poll.work.clone();
            let error = match answer {
                _ if poll.token.is_none() => Some("토큰이 없어 재로그인이 필요합니다"),
                Answer::Failed(error) => Some(error),
                Answer::Full | Answer::WithoutEmailAndPlan => None,
            };
            if poll.token.is_some() && (weekly_only || error.is_none()) {
                show(&mut polled, poll.login, sample, weekly_only);
            }
            polled.last_error = error.map(str::to_owned);
            if answer == Answer::WithoutEmailAndPlan {
                (polled.email, polled.plan) = (None, None);
            }
            if let Some(source) = billing {
                polled.billing.renewal_source = Some(source.into());
                polled.billing.renewal_day = Some((sample % 28 + 1) as u8);
                polled.billing.next_renewal_date = Some(format!("poll-{sample}"));
                polled.billing.auto_renew = sample % 2 == 0;
                polled.billing.currency = Some("USD".into());
            }
            polled
        }

        async fn finish(
            &mut self,
            slot: usize,
            answer: Answer,
            billing: Option<&'static str>,
            weekly_only: bool,
            trace: &mut Trace,
        ) -> Result<(), String> {
            let Some(poll) = self.open_poll(slot).and_then(|slot| self.polls[slot].take()) else { return Ok(()) };
            let polled = self.polled(&poll, answer, billing, weekly_only);
            let live = self.accounts[poll.acct].as_ref();
            let accepted = live.is_some_and(|a| a.token == poll.pre || a.token == poll.token);
            if let Some(live) = live.filter(|a| accepted && a.login != poll.login) {
                // Two signed-out states look alike, see `known_gaps`. Nothing in the app signs a saved account out.
                ensure!(live.token.is_none() && poll.token.is_none(), "one token cannot belong to two logins");
                trace.hit("skipped: signed out twice");
                return Ok(());
            }
            trace.hit(match live {
                None => "ignored: account deleted",
                Some(_) if accepted && poll.token == poll.pre => "accepted: same token",
                Some(live) if accepted && live.token == poll.token => "accepted: own rotation, already persisted",
                Some(_) if accepted => "accepted: own rotation, first seen here",
                Some(live) if live.token.is_none() => "rejected: signed out meanwhile",
                Some(live) if live.login != poll.login => "rejected: login replaced meanwhile",
                Some(_) => "rejected: token rotated by someone else",
            });
            ensure!(accepted || !poll.undisturbed, "the model would drop a poll that nobody interfered with");

            let session_limit_is_gone = weekly_only && polled.last_error.is_none() && poll.acct != 2;
            let after = live.map(|a| if accepted { merged(&a.record, &polled, session_limit_is_gone) } else { a.record.clone() });
            if let (Some(live), Some(after), true) = (live, &after, accepted) {
                let (had, polled_from) = (live.record.billing.renewal_source.as_deref(), polled.billing.renewal_source.as_deref());
                let kept = json(&live.record.billing) == json(&after.billing);
                match (had, polled_from) {
                    (Some("manual"), Some("api" | "api_anchor")) => {
                        ensure!(kept, "a poll replaced a renewal date the user entered");
                        trace.hit("billing: manual kept");
                    }
                    (Some("api" | "claude_web" | "play_store"), Some("api_anchor")) => {
                        ensure!(kept, "an estimated renewal date replaced an exact one");
                        trace.hit("billing: exact kept over estimate");
                    }
                    (_, Some("api" | "api_anchor")) => trace.hit("billing: taken from the poll"),
                    _ => ensure!(kept, "a poll changed billing it knows nothing about"),
                }
                if session_limit_is_gone {
                    trace.hit("stale 5h window dropped");
                }
            }

            let (store, pre) = (self.store.share(), poll.pre.map(credentials));
            let call = async move { store.merge_sync_result_guarded(&polled, pre.as_ref(), true).await };
            self.call("merge_sync_result_guarded", call, accepted, after.as_ref()).await?;
            let (Some(saved), Some(after), true) = (&mut self.accounts[poll.acct], after, accepted) else { return Ok(()) };
            if after.enabled {
                saved.ledger_used = weekly_used(&after).or(saved.ledger_used);
            }
            saved.record = after;
            let token = poll.token.or(saved.token);
            ensure!(token.map(|t| t.rev) >= saved.token.map(|t| t.rev), "an accepted poll moved the token backwards");
            if token != saved.token {
                saved.token = token;
                self.disturb_polls(poll.acct);
            }
            Ok(())
        }

        fn verify(&self) -> Result<(), String> {
            for (acct, saved) in self.accounts.iter().enumerate() {
                let (id, got) = (ACCOUNTS[acct].0, self.staged(acct));
                ensure!(got.is_some() == saved.is_some(), "{id}: saved = {}, expected {}", got.is_some(), saved.is_some());
                let (Some(got), Some(saved)) = (got, saved) else { continue };
                let (got_json, want_json) = (json(&got), json(&saved.record));
                ensure!(got_json == want_json, "{id} differs from the model:{}", differences(&got_json, &want_json));
                let logins = logins_named_by(&got);
                ensure!(logins == BTreeSet::from([saved.login]), "{id} mixes logins {logins:?}, expected only {}", saved.login);
            }
            Ok(())
        }

        /// Waits for everything committed so far to reach the disk.
        async fn flush(&mut self) -> Result<(), String> {
            for (what, call, want) in std::mem::take(&mut self.unflushed) {
                let got = call.await?.as_ref().map(json);
                ensure!(got == want, "{what} answered {got:?} instead of {want:?}");
            }
            let generation = self.store.generation();
            ensure!(generation == self.commits, "generation is {generation} after {} accepted changes", self.commits);
            Ok(())
        }

        /// Ends a trace with one more poll per account that a new login overtakes, now against the flushed store.
        async fn finish_with_overtaken_polls(&mut self, trace: &mut Trace) -> Result<(), String> {
            self.polls = [None, None, None, None];
            for acct in 0..ACCOUNTS.len() {
                self.apply(Op::StartPoll { slot: acct, acct }, trace).await?;
                if self.counter % 2 == 0 {
                    self.apply(Op::InFlightTokenRotation { slot: acct, persist: Persist::No }, trace).await?;
                }
                self.apply(Op::AccountSwitchOrReOAuth { acct, how: Relogin::SavedAgain }, trace).await?;
            }
            self.verify()?;
            self.flush().await?;

            let (snapshot, path) = (self.store.snapshot_arc().await, self.store.store_path().clone());
            let on_disk = std::fs::read(&path).map_err(|e| e.to_string())?;
            let reloaded: PersistedStore = serde_json::from_slice(&on_disk).map_err(|e| e.to_string())?;
            for (acct, saved) in self.accounts.iter().enumerate() {
                let (id, saved) = (ACCOUNTS[acct].0, saved.as_ref().expect("every account was just saved"));
                for store in [&*snapshot, &reloaded] {
                    let got = store.accounts.iter().find(|a| a.id == id).ok_or("a saved account is missing")?;
                    ensure!(json(got) == json(&saved.record), "{id} was not persisted as merged");
                    let used = store.usage_ledger.get(id).and_then(|l| l.last_weekly_used_pct);
                    ensure!(used == saved.ledger_used, "{id}: ledger baseline {used:?}, expected {:?}", saved.ledger_used);
                }
            }

            let generation = self.store.generation();
            for slot in 0..POLL_SLOTS {
                self.apply(Op::FinishPollGuarded { slot, answer: Answer::Full, billing: Some("api") }, trace).await?;
                ensure!(self.store.generation() == generation, "a rejected poll raised the generation");
            }
            ensure!(self.unflushed.is_empty(), "a rejected poll is waiting for a flush");
            ensure!(Arc::ptr_eq(&snapshot, &self.store.snapshot_arc().await), "a rejected poll replaced the snapshot");
            ensure!(std::fs::read(&path).is_ok_and(|now| now == on_disk), "a rejected poll rewrote the file");
            Ok(())
        }
    }

    fn run(ops: &[Op], trace: &mut Trace, to_disk: bool) -> Result<(), String> {
        on_one_thread(async {
            let mut machine = Machine::new();
            for acct in 0..ACCOUNTS.len() {
                machine.relogin(acct, Relogin::SavedAgain, trace).await?;
            }
            for (step, &op) in ops.iter().enumerate() {
                trace.step = step;
                machine.apply(op, trace).await?;
                machine.verify()?;
            }
            trace.step = ops.len();
            if to_disk { machine.finish_with_overtaken_polls(trace).await } else { Ok(()) }
        })
    }

    #[test]
    fn stale_polls_never_overwrite_a_newer_login() {
        let seen = fuzz(DOMAIN, 0xD1_2025_1225, TRACES, 24..=72, decode, |ops, trace| run(ops, trace, true));
        seen.require(&[
            ("accepted: same token", 500),
            ("accepted: own rotation, already persisted", 100),
            ("accepted: own rotation, first seen here", 100),
            ("rejected: login replaced meanwhile", 500),
            ("rejected: signed out meanwhile", 50),
            ("rejected: token rotated by someone else", 100),
            ("ignored: account deleted", 50),
            ("late rotation refused", 50),
            ("billing: manual kept", 25),
            ("billing: exact kept over estimate", 50),
            ("billing: taken from the poll", 200),
            ("stale 5h window dropped", 50),
        ]);
    }

    proptest! {
        #![proptest_config(config(500))]

        #[test]
        fn any_interleaving_of_polls_and_logins_merges_all_or_nothing(raw in prop::collection::vec(any::<u64>(), 1..64)) {
            check(DOMAIN, &raw, decode, |ops, trace| run(ops, trace, false))?;
        }
    }

    /// Every live source against every source a poll can carry, so no pair depends on the fuzzer's luck.
    #[test]
    fn renewal_dates_follow_source_precedence_for_every_pair() {
        on_one_thread(async {
            for had in SOURCES {
                for polled in SOURCES {
                    let mut machine = Machine::new();
                    let mut trace = Trace::default();
                    let ops = [
                        Op::AccountSwitchOrReOAuth { acct: 0, how: Relogin::SavedAgain },
                        Op::StartPoll { slot: 0, acct: 0 },
                        Op::BillingSourceMutation { acct: 0, source: had },
                        Op::FinishPollGuarded { slot: 0, answer: Answer::Full, billing: polled },
                    ];
                    for op in ops {
                        machine.apply(op, &mut trace).await.unwrap_or_else(|why| panic!("{had:?} <- {polled:?}: {why}"));
                    }
                    machine.verify().unwrap_or_else(|why| panic!("{had:?} <- {polled:?}: {why}"));
                    let billing = machine.staged(0).unwrap().billing;
                    let replaced = billing.next_renewal_date.as_deref().is_some_and(|d| d.starts_with("poll-"));
                    let expected = match polled {
                        Some("api") => had != Some("manual"),
                        Some("api_anchor") => matches!(had, None | Some("api_anchor")),
                        _ => false,
                    };
                    assert_eq!(replaced, expected, "{had:?} <- {polled:?}");
                }
            }
        });
    }

    /// Two gaps in the credential guard, see the module docs of the test binary.
    mod known_gaps {
        use super::*;

        async fn saved(store: &Store, token: Token) -> AccountRecord {
            let mut record = account("claude-main", ProviderKind::Claude);
            show(&mut record, token.login, token.rev, false);
            record.credentials = Some(credentials(token));
            store.upsert_account(record).await.unwrap()
        }

        /// `src/main.rs` persists the token a failed redeem rotated and then syncs again, but still merges against
        /// the credentials from before the redeem. If that second sync rotates too, the newest token is dropped.
        #[test]
        fn a_second_rotation_is_lost_unless_the_caller_rebases() {
            on_one_thread(async {
                let [first, second, third] = [1, 2, 3].map(|rev| Token { login: 1, rev });
                for rebased in [false, true] {
                    let store = ScratchStore::new(PersistedStore::default());
                    let mut poll = saved(&store, first).await;
                    let persisted = store.persist_rotated_credentials("claude-main", Some(&credentials(first)), Some(&credentials(second))).await;
                    assert!(persisted);
                    poll.credentials = Some(credentials(third));
                    let pre = credentials(if rebased { second } else { first });
                    let live = store.merge_sync_result_guarded(&poll, Some(&pre), true).await.unwrap().unwrap();
                    let kept = if rebased { third } else { second };
                    assert_eq!(live.credentials, Some(credentials(kept)), "rebased = {rebased}");
                }
            });
        }

        /// The guard compares credentials, and "none" equals "none" even with another login in between.
        #[test]
        fn a_poll_from_an_earlier_signed_out_state_is_accepted() {
            on_one_thread(async {
                let store = ScratchStore::new(PersistedStore::default());
                saved(&store, Token { login: 1, rev: 1 }).await;
                let poll = store.update_account("claude-main", |a| a.credentials = None).await.unwrap().unwrap();
                saved(&store, Token { login: 2, rev: 2 }).await;
                store.update_account("claude-main", |a| a.credentials = None).await.unwrap();
                let live = store.merge_sync_result_guarded(&poll, None, true).await.unwrap().unwrap();
                assert_eq!(logins_named_by(&live), BTreeSet::from([2]), "login 1's stale signed-out poll was rejected");
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// 2. Removed-login tombstones and the account lifecycle
// ---------------------------------------------------------------------------------------------------------

mod d2_tombstones {
    use crate::{
        models::{
            AccountCredentials, AccountRecord, AccountSource, AccountSwitchAuditRecord, PersistedStore, ProviderKind,
            RemovedLoginGrant,
        },
        store::Store,
        support::*,
    };
    use chrono::{DateTime, Duration, Utc};
    use futures_util::future::BoxFuture;
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};
    use std::{
        collections::{BTreeMap, HashSet, VecDeque},
        sync::{Arc, OnceLock},
    };

    const PROVIDERS: [ProviderKind; 3] = [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity];
    const MAX_GRANTS: usize = 128;
    const MAX_AUDIT: usize = 64;
    const OUTCOMES: [&str; 5] = ["switched", "failed", "FAILED", "skipped", "Skip: cooling down"];
    const REASONS: [&str; 2] = ["manual", "auto_failover: no_backup"];

    /// `sha256("nocap:removed-login:v1:{provider}:{kind}:{value}")` over the trimmed id or the trimmed, lowercased
    /// email. Written out from the documented format instead of calling the code under test.
    fn digest(provider: ProviderKind, kind: &str, value: &str) -> String {
        format!("{:x}", Sha256::digest(format!("nocap:removed-login:v1:{}:{kind}:{value}", provider.as_str())))
    }

    /// The two bounded lists in the store, as they should look. Oldest entries first.
    #[derive(Default)]
    struct Lists {
        grants: Vec<(ProviderKind, String)>,
        audit: VecDeque<AccountSwitchAuditRecord>,
    }

    impl Lists {
        fn has(&self, provider: ProviderKind, digest: &str) -> bool {
            self.grants.iter().any(|(p, d)| *p == provider && d == digest)
        }

        fn lift(&mut self, provider: ProviderKind, digest: &str) {
            self.grants.retain(|(p, d)| *p != provider || d != digest);
        }

        fn block(&mut self, provider: ProviderKind, digest: &str) {
            self.lift(provider, digest);
            self.grants.push((provider, digest.to_owned()));
            if self.grants.len() > MAX_GRANTS {
                self.grants.remove(0);
            }
        }

        /// Repeats are judged against the provider's latest entry only. Returns whether anything was stored.
        fn record(&mut self, new: AccountSwitchAuditRecord, trace: &mut Trace) -> bool {
            let latest = (0..self.audit.len()).rev().find(|&i| self.audit[i].provider == new.provider);
            let what = |r: &AccountSwitchAuditRecord| {
                (r.outcome.clone(), r.reason.clone(), r.from_account_id.clone(), r.to_account_id.clone())
            };
            if let Some(at) = latest.filter(|&i| what(&self.audit[i]) == what(&new)) {
                let since = new.timestamp - self.audit[at].timestamp;
                if new.outcome.to_ascii_lowercase().starts_with("skip") {
                    if since >= Duration::zero() && since < Duration::minutes(15) {
                        trace.hit("audit: skip folded");
                        return false;
                    }
                    trace.hit("audit: skip outside its 15 minutes");
                } else if new.outcome.eq_ignore_ascii_case("failed") {
                    self.audit.remove(at);
                    trace.hit("audit: failure took over its slot");
                }
            }
            self.audit.push_back(new);
            if self.audit.len() > MAX_AUDIT {
                self.audit.pop_front();
                trace.hit("audit: oldest dropped at 64");
            }
            true
        }

        fn matches(&self, store: &PersistedStore) -> Result<(), String> {
            let grants: Vec<_> = store.removed_login_grants.iter().map(|g| (g.provider, g.identity_sha256.clone())).collect();
            ensure!(grants == self.grants, "tombstones are {grants:?}\nexpected {:?}", self.grants);
            ensure!(store.switch_audit == self.audit, "switch audit is {:#?}\nexpected {:#?}", store.switch_audit, self.audit);
            Ok(())
        }
    }

    // ----- Accounts come and go in a real store -----

    const LIFECYCLE: &str = "D2 account lifecycle";
    /// This many traces share a store and advance together, so one flush settles a step of all of them. Each
    /// has at most 7 identities of its own, which keeps them clear of the shared 128-entry cap.
    const LANES: usize = 16;

    /// A way to save an account. `Shared` and `Solo` stand for the lane's two email addresses.
    struct Shape {
        key: &'static str,
        other_provider: bool,
        ext: Option<&'static str>,
        email: Option<&'static str>,
        source: AccountSource,
    }

    const SHAPES: [Shape; 8] = {
        use AccountSource::{LocalAuto, Manual, OAuth};
        [
            Shape { key: "ws-a", other_provider: false, ext: Some("A"), email: Some("Shared"), source: OAuth },
            Shape { key: "ws-b", other_provider: false, ext: Some("B"), email: Some("Shared"), source: LocalAuto },
            Shape { key: "ws-a-copy", other_provider: false, ext: Some("A"), email: Some("Shared"), source: LocalAuto },
            Shape { key: "email-only", other_provider: false, ext: None, email: Some("Solo"), source: OAuth },
            Shape { key: "ext-only", other_provider: false, ext: Some("C"), email: None, source: LocalAuto },
            Shape { key: "elsewhere", other_provider: true, ext: Some("A"), email: Some("Shared"), source: OAuth },
            Shape { key: "manual-shared", other_provider: false, ext: None, email: Some("Shared"), source: Manual },
            Shape { key: "manual-solo", other_provider: false, ext: None, email: Some("Solo"), source: Manual },
        ]
    };

    type PerShape = [bool; SHAPES.len()];

    fn provider(lane: usize, shape: usize) -> ProviderKind {
        PROVIDERS[(lane + usize::from(SHAPES[shape].other_provider)) % 3]
    }

    fn holds_login(shape: usize) -> bool {
        SHAPES[shape].source != AccountSource::Manual
    }

    fn id(lane: usize, shape: usize) -> String {
        format!("lane{lane}-{}", SHAPES[shape].key)
    }

    fn ext(lane: usize, shape: usize) -> Option<String> {
        SHAPES[shape].ext.map(|e| format!("Ws-{lane}-{e}"))
    }

    fn email(lane: usize, shape: usize) -> Option<String> {
        SHAPES[shape].email.map(|e| format!("{e}.{lane}@Example.TEST"))
    }

    /// The same login as another source might spell it: stray whitespace, and any case in the email.
    fn spelled(lane: usize, shape: usize, spelling: usize) -> (Option<String>, Option<String>) {
        let (ext, email) = (ext(lane, shape), email(lane, shape));
        match spelling {
            0 => (ext, email),
            1 => (ext.map(|e| format!(" {e} ")), email.map(|e| format!("{e} "))),
            2 => (ext.map(|e| format!("\t{e}")), email.map(|e| e.to_ascii_lowercase())),
            _ => (ext.map(|e| format!("{e}\n")), email.map(|e| format!("  {}", e.to_ascii_uppercase()))),
        }
    }

    fn record(lane: usize, shape: usize, source: AccountSource, spelling: usize) -> AccountRecord {
        let (ext, email) = spelled(lane, shape, spelling);
        AccountRecord {
            source,
            label: email.clone().or_else(|| ext.clone()).expect("every shape has an identity"),
            email,
            windows: vec![window("seven_day", "Weekly (7d)", 604_800, 50.0, None)],
            credentials: holds_login(shape).then(|| AccountCredentials {
                access_token: Some("token".into()),
                external_account_id: ext,
                ..Default::default()
            }),
            ..account(&id(lane, shape), provider(lane, shape))
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Op {
        /// OAuth, a scan the user asked for, or a manual entry.
        Save { shape: usize, spelling: usize },
        Delete { shape: usize },
        /// What a startup scan does with a login it finds on this Mac.
        PassiveScan { shape: usize, spelling: usize },
        /// A poll that outlived its account.
        LateSync { shape: usize },
        /// A switch that finishes now. Its accounts may have been deleted while it ran.
        SwitchAudit { from: usize, to: Option<usize>, outcome: &'static str, reason: &'static str, minutes: i64 },
        /// The provider's latest entry once more, as the failover pass does every tick.
        RepeatAudit { minutes: i64 },
    }

    fn decode(bits: u64) -> Op {
        let mut c = Choices(bits);
        let kind = c.pick(20);
        let (shape, spelling) = (c.index(SHAPES.len()), c.index(4));
        match kind {
            0..=5 => Op::Save { shape, spelling },
            6..=10 => Op::Delete { shape },
            11..=13 => Op::PassiveScan { shape, spelling },
            14 => Op::LateSync { shape },
            15..=17 => Op::SwitchAudit {
                from: shape,
                to: c.flag().then(|| c.index(SHAPES.len())),
                outcome: c.one_of(&OUTCOMES),
                reason: c.one_of(&REASONS),
                minutes: c.one_of(&[0, 1, 4]),
            },
            _ => Op::RepeatAudit { minutes: c.one_of(&[0, 1, 9, 10, 11, -30]) },
        }
    }

    fn decode_round(bits: u64) -> Vec<Op> {
        let mut lanes = SplitMix64(bits);
        (0..LANES).map(|_| decode(lanes.next_u64())).collect()
    }

    type UnflushedCommit = (usize, BoxFuture<'static, Result<bool, String>>, bool);

    struct Lifecycle {
        store: ScratchStore,
        lists: Lists,
        saved: Vec<PerShape>,
        /// What the store said about each login after the previous round.
        blocked: Vec<PerShape>,
        identities: Vec<Vec<Vec<(&'static str, String)>>>,
        commits: u64,
        unflushed: Vec<UnflushedCommit>,
    }

    impl Lifecycle {
        fn new(lanes: usize) -> Self {
            // Workspace id first, as the store records them.
            let identities = |lane, shape| {
                let p = provider(lane, shape);
                let ext = ext(lane, shape).map(|v| ("ext", digest(p, "ext", &v)));
                let email = email(lane, shape).map(|v| ("email", digest(p, "email", &v.to_ascii_lowercase())));
                ext.into_iter().chain(email).collect()
            };
            Self {
                store: ScratchStore::new(PersistedStore::default()),
                lists: Lists::default(),
                saved: vec![[false; SHAPES.len()]; lanes],
                blocked: vec![[false; SHAPES.len()]; lanes],
                identities: (0..lanes).map(|lane| (0..SHAPES.len()).map(|shape| identities(lane, shape)).collect()).collect(),
                commits: 0,
                unflushed: Vec::new(),
            }
        }

        async fn call(
            &mut self,
            lane: usize,
            should_commit: bool,
            want: bool,
            call: impl Future<Output = Result<bool, String>> + Send + 'static,
        ) -> Result<(), String> {
            match first_poll(call).await {
                FirstPoll::Unchanged(got) => {
                    ensure!(!should_commit, "changed nothing but should have been applied");
                    ensure!(got? == want, "answered {}, expected {want}", !want);
                }
                FirstPoll::Committed(call) => {
                    ensure!(should_commit, "was committed but should have changed nothing");
                    self.commits += 1;
                    self.unflushed.push((lane, call, want));
                }
            }
            Ok(())
        }

        async fn save(&mut self, lane: usize, shape: usize, source: AccountSource, spelling: usize) -> Result<(), String> {
            if holds_login(shape) {
                for (_, digest) in &self.identities[lane][shape] {
                    self.lists.lift(provider(lane, shape), digest);
                }
            }
            self.saved[lane][shape] = true;
            let (store, saved) = (self.store.share(), record(lane, shape, source, spelling));
            self.call(lane, true, true, async move { store.upsert_account(saved).await.map(|_| true) }).await
        }

        async fn delete(&mut self, lane: usize, shape: usize, trace: &mut Trace) -> Result<(), String> {
            let existed = std::mem::replace(&mut self.saved[lane][shape], false);
            if existed {
                let gone = id(lane, shape);
                for r in &mut self.lists.audit {
                    if r.from_account_id.as_ref() == Some(&gone) {
                        (r.from_account_id, r.from_label) = (None, None);
                        trace.hit("audit: scrubbed on delete");
                    }
                    if r.to_account_id.as_ref() == Some(&gone) {
                        (r.to_account_id, r.to_label) = (None, None);
                    }
                }
            }
            if existed && holds_login(shape) {
                // A Codex login is its workspace: other workspaces on the same email were not deleted.
                let workspace_only = provider(lane, shape) == ProviderKind::Codex && SHAPES[shape].ext.is_some();
                for (kind, digest) in self.identities[lane][shape].clone() {
                    let in_use = (0..SHAPES.len()).any(|other| {
                        self.saved[lane][other]
                            && holds_login(other)
                            && self.identities[lane][other].iter().any(|(_, d)| *d == digest)
                    });
                    if in_use {
                        trace.hit(if kind == "email" { "kept importable: email in use" } else { "kept importable: id in use" });
                    } else if !(workspace_only && kind == "email") {
                        self.lists.block(provider(lane, shape), &digest);
                    }
                }
            }
            let (store, gone) = (self.store.share(), id(lane, shape));
            self.call(lane, existed, existed, async move { store.delete_account(&gone).await }).await
        }

        async fn audit(&mut self, lane: usize, mut record: AccountSwitchAuditRecord, trace: &mut Trace) -> Result<(), String> {
            let (store, sent) = (self.store.share(), record.clone());
            // An account that is gone by now must not be named again.
            let known: HashSet<String> = (0..SHAPES.len()).filter(|&s| self.saved[lane][s]).map(|s| id(lane, s)).collect();
            let gone = |id: &Option<String>| id.as_ref().is_some_and(|id| id.starts_with(&format!("lane{lane}-")) && !known.contains(id));
            if gone(&record.from_account_id) {
                (record.from_account_id, record.from_label) = (None, None);
                trace.hit("audit: late record scrubbed");
            }
            if gone(&record.to_account_id) {
                (record.to_account_id, record.to_label) = (None, None);
            }
            let stored = self.lists.record(record, trace);
            self.call(lane, stored, stored, async move { store.record_switch_audit(sent).await }).await
        }

        async fn apply(&mut self, lane: usize, op: Op, now: DateTime<Utc>, trace: &mut Trace) -> Result<(), String> {
            match op {
                Op::Save { shape, spelling } => {
                    if self.blocked[lane][shape] {
                        trace.hit(if holds_login(shape) { "sign-in lifted a tombstone" } else { "manual entry saved" });
                    }
                    self.save(lane, shape, SHAPES[shape].source, spelling).await
                }
                Op::Delete { shape } => {
                    if self.saved[lane][shape] {
                        trace.hit(if holds_login(shape) { "login deleted" } else { "manual entry deleted" });
                    }
                    self.delete(lane, shape, trace).await
                }
                Op::PassiveScan { shape, spelling } => {
                    let (ext, email) = spelled(lane, shape, spelling);
                    let blocked = self.store.is_removed_login(provider(lane, shape), ext.as_deref(), email.as_deref()).await;
                    ensure!(blocked == self.blocked[lane][shape], "the scan saw blocked = {blocked}");
                    if !holds_login(shape) || self.saved[lane][shape] {
                        return Ok(());
                    }
                    trace.hit(if blocked { "scan skipped a deleted login" } else { "scan imported a login" });
                    if blocked { Ok(()) } else { self.save(lane, shape, AccountSource::LocalAuto, spelling).await }
                }
                Op::LateSync { shape } => {
                    if self.saved[lane][shape] {
                        return Ok(());
                    }
                    trace.hit("late sync ignored");
                    let (store, polled) = (self.store.share(), record(lane, shape, SHAPES[shape].source, 0));
                    let call = async move {
                        let merged = store.merge_sync_result_guarded(&polled, polled.credentials.as_ref(), true).await?;
                        store.persist_rotated_credentials(&polled.id, None, Some(&AccountCredentials::default())).await;
                        Ok(merged.is_some())
                    };
                    self.call(lane, false, false, call).await
                }
                Op::SwitchAudit { from, to, outcome, reason, minutes } => {
                    let named = |shape: usize| (Some(id(lane, shape)), email(lane, shape).or_else(|| ext(lane, shape)));
                    let ((from_account_id, from_label), (to_account_id, to_label)) =
                        (named(from), to.map_or((None, None), named));
                    let record = AccountSwitchAuditRecord {
                        timestamp: now + Duration::minutes(minutes),
                        provider: provider(lane, 0),
                        from_account_id,
                        from_label,
                        to_account_id,
                        to_label,
                        outcome: outcome.into(),
                        reason: Some(reason.into()),
                        verified: outcome == "switched",
                    };
                    self.audit(lane, record, trace).await
                }
                Op::RepeatAudit { minutes } => {
                    let latest = self.lists.audit.iter().rev().find(|r| r.provider == provider(lane, 0));
                    let Some(latest) = latest.cloned() else { return Ok(()) };
                    self.audit(lane, AccountSwitchAuditRecord { timestamp: now + Duration::minutes(minutes), ..latest }, trace).await
                }
            }
        }

        /// The rules in plain words, against what the reloaded store answers before and after one step.
        fn obeys(&self, lane: usize, op: Op, was_saved: bool, after: &PerShape) -> Result<(), String> {
            let before = &self.blocked[lane];
            let changed = |other: bool| {
                (0..SHAPES.len()).find(|&s| holds_login(s) && SHAPES[s].other_provider == other && before[s] != after[s])
            };
            for shape in (0..SHAPES.len()).filter(|&s| holds_login(s) && self.saved[lane][s]) {
                ensure!(!after[shape], "`{}` is still saved but blocked", SHAPES[shape].key);
            }
            match op {
                Op::Save { shape, .. } | Op::Delete { shape } if holds_login(shape) => {
                    let other = changed(!SHAPES[shape].other_provider).map(|s| SHAPES[s].key);
                    ensure!(other.is_none(), "touched `{}` of another provider", other.unwrap_or_default());
                    let twin = (0..SHAPES.len()).any(|s| {
                        s != shape
                            && self.saved[lane][s]
                            && holds_login(s)
                            && SHAPES[s].other_provider == SHAPES[shape].other_provider
                            && if SHAPES[shape].ext.is_some() { SHAPES[s].ext == SHAPES[shape].ext } else { SHAPES[s].email == SHAPES[shape].email }
                    });
                    if was_saved && matches!(op, Op::Delete { .. }) {
                        ensure!(after[shape] != twin, "blocked = {} although a saved twin = {twin}", after[shape]);
                    }
                }
                Op::PassiveScan { .. } => {}
                _ => ensure!(before == after, "changed which logins are blocked: {before:?} -> {after:?}"),
            }
            Ok(())
        }

        /// Nothing outside the saved accounts may still name a deleted one.
        fn forgets(&self, lane: usize, text: &str) -> Result<(), String> {
            for shape in (0..SHAPES.len()).filter(|&s| !self.saved[lane][s]) {
                let account = format!("\"{}\"", id(lane, shape));
                ensure!(!text.contains(&account), "deleted account {account} is still named");
                let held = |value: &String| {
                    (0..SHAPES.len()).any(|s| {
                        self.saved[lane][s] && [ext(lane, s), email(lane, s)].iter().flatten().any(|v| v == value)
                    })
                };
                for value in [ext(lane, shape), email(lane, shape)].into_iter().flatten().filter(|v| !held(v)) {
                    ensure!(!text.contains(&value.to_ascii_lowercase()), "`{value}` was deleted but is still stored in clear text");
                }
            }
            Ok(())
        }

        async fn settle(&mut self, round: usize, ops: &[Op], was_saved: &[bool], last: bool) -> Result<(), (usize, String)> {
            for (lane, call, want) in std::mem::take(&mut self.unflushed) {
                let got = call.await.map_err(|why| (lane, why))?;
                if got != want {
                    return Err((lane, format!("answered {got}, expected {want}")));
                }
            }
            let everyone = |why| (usize::MAX, why);
            let snapshot = self.store.snapshot_arc().await;
            self.lists.matches(&snapshot).map_err(everyone)?;
            if self.store.generation() != self.commits {
                return Err(everyone(format!("generation {} after {} changes", self.store.generation(), self.commits)));
            }
            if self.commits == 0 {
                return Ok(());
            }
            let text = std::fs::read_to_string(self.store.store_path()).map_err(|e| everyone(e.to_string()))?;
            let reloaded: PersistedStore = serde_json::from_str(&text).map_err(|e| everyone(e.to_string()))?;
            self.lists.matches(&reloaded).map_err(everyone)?;
            holds_only_digests(&text).map_err(everyone)?;

            let ids: HashSet<&str> = reloaded.accounts.iter().map(|a| a.id.as_str()).collect();
            let audit = serde_json::to_string(&reloaded.switch_audit).map_err(|e| everyone(e.to_string()))?;
            let searched = if last { text } else { audit }.to_ascii_lowercase();
            for (lane, &op) in ops.iter().enumerate() {
                let mut after = [false; SHAPES.len()];
                for shape in 0..SHAPES.len() {
                    if ids.contains(id(lane, shape).as_str()) != self.saved[lane][shape] {
                        return Err((lane, format!("`{}` should be saved = {}", SHAPES[shape].key, self.saved[lane][shape])));
                    }
                    let (p, spelling) = (provider(lane, shape), (round + lane + shape) % 4);
                    let (ext, email) = spelled(lane, shape, spelling);
                    after[shape] = reloaded.is_removed_login(p, ext.as_deref(), email.as_deref());
                    let live = snapshot.is_removed_login(p, ext.as_deref(), email.as_deref());
                    let expected = self.identities[lane][shape].iter().any(|(_, digest)| self.lists.has(p, digest));
                    if (after[shape], live) != (expected, expected) {
                        let why = format!("`{}` blocked: reloaded {}, live {live}, expected {expected}", SHAPES[shape].key, after[shape]);
                        return Err((lane, why));
                    }
                }
                self.obeys(lane, op, was_saved[lane], &after).and_then(|()| self.forgets(lane, &searched)).map_err(|why| (lane, why))?;
                self.blocked[lane] = after;
            }
            Ok(())
        }
    }

    /// The tombstones exactly as they are on disk.
    fn holds_only_digests(text: &str) -> Result<(), String> {
        let Some((_, rest)) = text.split_once("\"removed_login_grants\":[") else { return Ok(()) };
        let (section, _) = rest.split_once(']').ok_or("unterminated tombstone list")?;
        let grants: Vec<BTreeMap<String, serde_json::Value>> =
            serde_json::from_str(&format!("[{section}]")).map_err(|e| e.to_string())?;
        for grant in &grants {
            let fields: Vec<&str> = grant.keys().map(String::as_str).collect();
            ensure!(fields == ["identity_sha256", "provider", "removed_at"], "a tombstone stores {fields:?}");
            let digest = grant["identity_sha256"].as_str().unwrap_or_default();
            let hex = digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            ensure!(hex, "`{digest}` is not a SHA-256 digest");
        }
        let section = section.to_ascii_lowercase();
        ensure!(!section.contains("example.test") && !section.contains("ws-"), "a tombstone names a login in clear text");
        Ok(())
    }

    fn run_lifecycle(rounds: &[Vec<Op>], trace: &mut Trace) -> Result<(), String> {
        let blame = |lane: usize, step: usize, why: String| {
            if lane == usize::MAX {
                return why;
            }
            let steps: String = rounds[..=step].iter().enumerate().map(|(i, r)| format!("\n    {i:>3}  {:?}", r[lane])).collect();
            format!("lane {lane}: {why}\n  steps of this lane:{steps}\n  all lanes:")
        };
        on_one_thread(async {
            let mut state = Lifecycle::new(rounds.first().map_or(0, Vec::len));
            for (step, ops) in rounds.iter().enumerate() {
                trace.step = step;
                let now = t0() + Duration::minutes(5 * step as i64);
                let was_saved: Vec<bool> = (ops.iter().enumerate())
                    .map(|(lane, op)| matches!(*op, Op::Delete { shape } if state.saved[lane][shape]))
                    .collect();
                for (lane, &op) in ops.iter().enumerate() {
                    state.apply(lane, op, now, trace).await.map_err(|why| blame(lane, step, why))?;
                }
                let last = step + 1 == rounds.len();
                state.settle(step, ops, &was_saved, last).await.map_err(|(lane, why)| blame(lane, step, why))?;
            }
            Ok(())
        })
    }

    #[test]
    fn deleted_logins_stay_away_until_the_user_signs_in_again() {
        let seen = fuzz(LIFECYCLE, 0xD2_2025_1225, TRACES / LANES, 20..=28, decode_round, run_lifecycle);
        println!("[{LIFECYCLE}] {} account traces ({LANES} per store)", seen.traces * LANES);
        seen.require(&[
            ("login deleted", 500),
            ("manual entry deleted", 100),
            ("manual entry saved", 25),
            ("sign-in lifted a tombstone", 200),
            ("scan skipped a deleted login", 100),
            ("scan imported a login", 100),
            ("kept importable: email in use", 100),
            ("kept importable: id in use", 50),
            ("late sync ignored", 100),
            ("audit: scrubbed on delete", 100),
            ("audit: late record scrubbed", 200),
            ("audit: skip folded", 25),
            ("audit: failure took over its slot", 25),
        ]);
    }

    proptest! {
        // Each step waits for the disk, so this block stays small. The pure lists below get 500 cases.
        #![proptest_config(config(32))]

        #[test]
        fn one_account_lifecycle_shrinks(raw in prop::collection::vec(any::<u64>(), 1..20)) {
            check(LIFECYCLE, &raw, |bits| vec![decode(bits)], run_lifecycle)?;
        }
    }

    // ----- The bounded lists on their own -----

    const LISTS: &str = "D2 bounded lists";
    const POOL: usize = 48;

    #[derive(Debug, Clone, Copy)]
    enum ListOp {
        Remove { provider: ProviderKind, ext: Option<usize>, email: Option<usize>, spelling: usize },
        SignIn { provider: ProviderKind, ext: Option<usize>, email: Option<usize> },
        Audit { provider: ProviderKind, outcome: &'static str, reason: &'static str, from: usize, seconds: i64 },
    }

    fn decode_list(bits: u64) -> ListOp {
        let mut c = Choices(bits);
        let (kind, provider) = (c.pick(8), c.one_of(&PROVIDERS));
        let ext = (c.pick(5) != 4).then(|| c.index(POOL));
        let email = (c.pick(5) != 4).then(|| c.index(POOL));
        match kind {
            0..=3 => ListOp::Remove { provider, ext, email, spelling: c.index(3) },
            4 => ListOp::SignIn { provider, ext, email },
            _ => ListOp::Audit {
                provider,
                outcome: c.one_of(&OUTCOMES),
                reason: c.one_of(&REASONS),
                from: c.index(2),
                // Around the 15 minute edge, one second either side, and a clock that jumps back.
                seconds: c.one_of(&[0, 60, 899, 900, 901, -1]),
            },
        }
    }

    /// Hashing dominates these traces in a debug build, so the expected digests are computed once.
    fn known_digest(provider: ProviderKind, kind: usize, n: usize) -> &'static str {
        static DIGESTS: OnceLock<Vec<String>> = OnceLock::new();
        let all = DIGESTS.get_or_init(|| {
            let of = |p, kind, n| if kind == 0 { digest(p, "ext", &format!("Ws-{n}")) } else { digest(p, "email", &format!("user{n}@example.test")) };
            PROVIDERS.iter().flat_map(|&p| (0..2).flat_map(move |kind| (0..POOL).map(move |n| of(p, kind, n)))).collect()
        });
        let p = PROVIDERS.iter().position(|&p| p == provider).expect("known provider");
        &all[(p * 2 + kind) * POOL + n]
    }

    fn run_lists(ops: &[ListOp], trace: &mut Trace) -> Result<(), String> {
        let (mut store, mut lists, mut now) = (PersistedStore::default(), Lists::default(), t0());
        // Start close to the cap, or short traces would never reach it.
        for n in 0..MAX_GRANTS - 8 {
            let (provider, identity_sha256) = (PROVIDERS[n % 3], format!("{n:064x}"));
            lists.grants.push((provider, identity_sha256.clone()));
            store.removed_login_grants.push_back(RemovedLoginGrant { provider, identity_sha256, removed_at: now });
        }
        for (step, &op) in ops.iter().enumerate() {
            trace.step = step;
            match op {
                ListOp::Remove { provider, ext, email, spelling } => {
                    let ext_text = ext.map(|n| ["Ws-{}", " Ws-{} ", "Ws-{}\n"][spelling].replace("{}", &n.to_string()));
                    let email_text = email.map(|n| ["user{}@example.test", "User{}@Example.TEST ", " USER{}@EXAMPLE.TEST"][spelling].replace("{}", &n.to_string()));
                    let full = lists.grants.len() == MAX_GRANTS;
                    store.record_removed_login(provider, ext_text.as_deref(), email_text.as_deref(), now);
                    for (kind, n) in [(0, ext), (1, email)] {
                        let Some(n) = n else { continue };
                        if lists.has(provider, known_digest(provider, kind, n)) {
                            trace.hit("repeat moved to the back");
                        } else if full {
                            trace.hit("oldest tombstone evicted at 128");
                        }
                        lists.block(provider, known_digest(provider, kind, n));
                    }
                    let blocked = store.is_removed_login(provider, ext_text.as_deref(), email_text.as_deref());
                    ensure!(blocked == (ext.is_some() || email.is_some()), "just removed, yet blocked = {blocked}");
                }
                ListOp::SignIn { provider, ext, email } => {
                    let (ext_text, email_text) = (ext.map(|n| format!("Ws-{n}")), email.map(|n| format!("user{n}@example.test")));
                    let before = lists.grants.len();
                    for (kind, n) in [(0, ext), (1, email)] {
                        if let Some(n) = n {
                            lists.lift(provider, known_digest(provider, kind, n));
                        }
                    }
                    let lifted = store.clear_removed_login(provider, ext_text.as_deref(), email_text.as_deref());
                    ensure!(lifted == (lists.grants.len() < before), "reported lifted = {lifted}");
                    ensure!(!store.is_removed_login(provider, ext_text.as_deref(), email_text.as_deref()), "still blocked after signing in");
                }
                ListOp::Audit { provider, outcome, reason, from, seconds } => {
                    now += Duration::seconds(seconds);
                    let record = AccountSwitchAuditRecord {
                        timestamp: now,
                        provider,
                        from_account_id: Some(format!("account-{from}")),
                        from_label: None,
                        to_account_id: None,
                        to_label: None,
                        outcome: outcome.into(),
                        reason: Some(reason.into()),
                        verified: false,
                    };
                    let (stored, expected) = (store.record_switch_audit(record.clone()), lists.record(record, trace));
                    ensure!(stored == expected, "stored = {stored}, expected {expected}");
                }
            }
            lists.matches(&store)?;
            ensure!(store.removed_login_grants.len() <= MAX_GRANTS && store.switch_audit.len() <= MAX_AUDIT, "a list outgrew its cap");
        }
        Ok(())
    }

    #[test]
    fn tombstones_and_switch_audit_keep_their_order_and_caps() {
        let seen = fuzz(LISTS, 0xD2_0128_0064, TRACES, 40..=240, decode_list, run_lists);
        seen.require(&[
            ("repeat moved to the back", 500),
            ("oldest tombstone evicted at 128", 5_000),
            ("audit: skip folded", 100),
            ("audit: skip outside its 15 minutes", 200),
            ("audit: failure took over its slot", 200),
            ("audit: oldest dropped at 64", 200),
        ]);
    }

    proptest! {
        #![proptest_config(config(500))]

        #[test]
        fn any_order_of_removals_sign_ins_and_switches_matches_the_reference(raw in prop::collection::vec(any::<u64>(), 1..100)) {
            check(LISTS, &raw, decode_list, run_lists)?;
        }
    }

    mod known_gaps {
        use super::*;

        async fn is_blocked(store: &Store, email: &str) -> bool {
            store.is_removed_login(ProviderKind::Antigravity, None, Some(email)).await
        }

        /// Antigravity logins found through the local RPC are saved as `LocalAuto` without credentials. Deleting one
        /// leaves a tombstone, but only a save *with* credentials lifts it, so scanning for it again on purpose
        /// brings the account back and keeps the tombstone.
        #[test]
        fn a_requested_rescan_keeps_the_tombstone_of_a_login_without_credentials() {
            on_one_thread(async {
                let store = ScratchStore::new(PersistedStore::default());
                let found = AccountRecord {
                    source: AccountSource::LocalAuto,
                    email: Some("rpc@example.test".into()),
                    ..account("antigravity-local-rpc", ProviderKind::Antigravity)
                };
                store.upsert_account(found.clone()).await.unwrap();
                assert!(store.delete_account(&found.id).await.unwrap() && is_blocked(&store, "rpc@example.test").await);
                store.upsert_account(found.clone()).await.unwrap();
                assert!(store.account_by_id(&found.id).await.is_some());
                assert!(!is_blocked(&store, "rpc@example.test").await, "a rescan now lifts the tombstone");
            });
        }

        /// The one way back today is a sign-in, which does carry credentials.
        #[test]
        fn a_sign_in_lifts_it() {
            on_one_thread(async {
                let store: Arc<Store> = Arc::new(Store::test_fixture(PersistedStore::default()));
                let mut login = AccountRecord { email: Some("rpc@example.test".into()), ..account("agy", ProviderKind::Antigravity) };
                store.upsert_account(login.clone()).await.unwrap();
                store.delete_account("agy").await.unwrap();
                login.credentials = Some(AccountCredentials::default());
                store.upsert_account(login).await.unwrap();
                assert!(!is_blocked(&store, "rpc@example.test").await);
                std::fs::remove_file(store.store_path()).unwrap();
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// 3. Elapsed windows, and plan changes in the middle of one
// ---------------------------------------------------------------------------------------------------------

mod d3_quota_clock {
    use crate::{
        advisor::build_dashboard_at,
        bots::{
            gate::{GateContext, evaluate_gate_with_active},
            models::{BotSpec, GateDenyReason},
        },
        models::{
            AccountRecord, AccountUsageLedger, NewsSnapshot, PersistedStore, ProviderKind, QuotaWindow, is_auth_error,
            is_rate_limit_error,
        },
        routing::{
            AccountModelQuota, is_account_depleted_for_failover_at, resolve_model_quota_at, resolve_record_model_quota,
            resolve_record_model_quota_at,
        },
        store::record_account_usage_delta,
        support::*,
    };
    use chrono::{DateTime, Duration, Utc};
    use proptest::prelude::*;
    use std::collections::{BTreeMap, HashMap};

    const H5: u64 = 18_000;
    const D7: u64 = 604_800;
    /// At or below this percentage a window counts as empty.
    const EMPTY: f64 = 1.0;

    /// The saved login stopped working, so no sync can confirm a refill.
    const LOGIN_ERRORS: [&str; 6] = [
        "HTTP 401",
        "HTTP 403 Forbidden",
        "Unauthorized",
        "refresh token expired",
        "토큰이 만료되었습니다",
        "Codex 토큰 갱신 거부 (HTTP 400 Bad Request)",
    ];
    /// The login is fine. Several mention tokens or 401 all the same.
    const OTHER_ERRORS: [&str; 9] = [
        "HTTP 429 Too Many Requests",
        "rate limit exceeded while refreshing the token",
        "429: upstream said 401 Unauthorized",
        "Codex 토큰 갱신 시간이 초과되었습니다",
        "Claude 토큰 서버에 연결할 수 없습니다",
        "refresh timed out",
        "connection refused",
        "dns error: failed to lookup address",
        "HTTP 500 Internal Server Error",
    ];

    // ----- Windows run out while nobody syncs -----

    const CLOCK: &str = "D3 quota clock";

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Pool {
        /// The plan's own 5h and weekly limits.
        Plan,
        Opus,
        Sonnet,
        Fable,
        Spark,
        Gemini,
        ThirdParty,
    }

    struct Meter {
        id: &'static str,
        label: &'static str,
        seconds: u64,
        pool: Pool,
    }

    fn meters(provider: ProviderKind) -> &'static [Meter] {
        match provider {
            ProviderKind::Claude => &[
                Meter { id: "five_hour", label: "Session (5h)", seconds: H5, pool: Pool::Plan },
                Meter { id: "seven_day", label: "Weekly (7d)", seconds: D7, pool: Pool::Plan },
                Meter { id: "seven_day_opus", label: "Opus Weekly", seconds: D7, pool: Pool::Opus },
                Meter { id: "seven_day_sonnet", label: "Sonnet Weekly", seconds: D7, pool: Pool::Sonnet },
                Meter { id: "claude-fable-weekly", label: "Fable Weekly", seconds: D7, pool: Pool::Fable },
            ],
            ProviderKind::Codex => &[
                Meter { id: "codex-primary", label: "Session (5h)", seconds: H5, pool: Pool::Plan },
                Meter { id: "codex-secondary", label: "Weekly (7d)", seconds: D7, pool: Pool::Plan },
                Meter { id: "codex-add-0-p", label: "Codex Spark Session", seconds: H5, pool: Pool::Spark },
                Meter { id: "codex-add-0-s", label: "Codex Spark Weekly", seconds: D7, pool: Pool::Spark },
            ],
            ProviderKind::Antigravity => &[
                Meter { id: "agy-0-0-gemini-weekly", label: "Gemini Weekly (7d)", seconds: D7, pool: Pool::Gemini },
                Meter { id: "agy-0-1-gemini-session", label: "Gemini Session (5h)", seconds: H5, pool: Pool::Gemini },
                Meter { id: "agy-1-0-3p-weekly", label: "Claude (3P) Weekly (7d)", seconds: D7, pool: Pool::ThirdParty },
                Meter { id: "agy-1-1-3p-session", label: "Claude (3P) Session (5h)", seconds: H5, pool: Pool::ThirdParty },
            ],
        }
    }

    /// Model names to ask about, each with the pools that limit it together. `None` is whichever pool serves a
    /// request that names no model.
    fn questions(provider: ProviderKind) -> &'static [(Option<&'static str>, Option<&'static [Pool]>)] {
        match provider {
            ProviderKind::Claude => &[
                (None, None),
                (Some("claude-haiku-5-5"), Some(&[Pool::Plan])),
                (Some("claude-opus-5-6"), Some(&[Pool::Plan, Pool::Opus])),
                (Some("claude-sonnet-5-6"), Some(&[Pool::Plan, Pool::Sonnet])),
                (Some("claude-fable-5-2"), Some(&[Pool::Plan, Pool::Fable])),
                (Some("gemini-3-pro"), Some(&[])),
            ],
            ProviderKind::Codex => &[
                (None, None),
                (Some("gpt-5.6-codex"), Some(&[Pool::Plan])),
                (Some("gpt-5.6-codex-spark"), Some(&[Pool::Spark])),
                (Some("claude-opus-5-6"), Some(&[])),
            ],
            ProviderKind::Antigravity => &[
                (None, None),
                (Some("gemini-3-pro"), Some(&[Pool::Gemini])),
                (Some("claude-opus-5-6"), Some(&[Pool::ThirdParty])),
                (Some("mystery-1"), Some(&[])),
            ],
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum Op {
        /// A good poll that finds one window at `left` percent.
        Burn { meter: usize, left: f64 },
        /// Jumps to a window's reset, to the millisecond before it or to the one after.
        WaitForReset { meter: usize, ms: i64 },
        Wait { hours: i64 },
        /// A good poll. Refilled windows get their next reset time now, or only once they are used.
        Sync { idle: bool },
        /// The numbers stay as they are, only the error is new.
        FailedPoll { error: &'static str },
        BankedReset { hours: i64, usable: Option<bool> },
        NewAccount { provider: ProviderKind, weekly_only: bool },
    }

    fn decode(bits: u64) -> Op {
        let mut c = Choices(bits);
        let kind = c.pick(24);
        let meter = c.index(20);
        match kind {
            0..=7 => Op::Burn { meter, left: c.one_of(&[0.0, 0.4, 1.0, 1.01, 20.0, 64.0]) },
            8..=12 => Op::WaitForReset { meter, ms: c.one_of(&[0, -1, 1]) },
            13 | 14 => Op::Wait { hours: c.one_of(&[1, 5, 26]) },
            15 => Op::Sync { idle: c.flag() },
            16 | 17 => Op::FailedPoll { error: c.one_of(&LOGIN_ERRORS) },
            18 | 19 => Op::FailedPoll { error: c.one_of(&OTHER_ERRORS) },
            20..=22 => Op::BankedReset { hours: c.one_of(&[3, 20, 200]), usable: c.one_of(&[Some(true), None, Some(false)]) },
            _ => Op::NewAccount {
                provider: c.one_of(&[ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity]),
                weekly_only: c.flag(),
            },
        }
    }

    struct Reading {
        meter: &'static Meter,
        left: f64,
        resets_at: Option<DateTime<Utc>>,
    }

    struct Clock {
        provider: ProviderKind,
        weekly_only: bool,
        readings: Vec<Reading>,
        banked: Vec<(DateTime<Utc>, Option<bool>)>,
        error: Option<&'static str>,
        synced_at: DateTime<Utc>,
        now: DateTime<Utc>,
    }

    impl Clock {
        fn new(provider: ProviderKind, weekly_only: bool, now: DateTime<Utc>) -> Self {
            let weekly_only = weekly_only && provider != ProviderKind::Antigravity;
            let limited = |m: &&Meter| !(weekly_only && m.pool == Pool::Plan && m.seconds == H5);
            let reading = |meter: &'static Meter| Reading {
                meter,
                left: 100.0,
                resets_at: Some(now + Duration::seconds(meter.seconds as i64)),
            };
            let readings = meters(provider).iter().filter(limited).map(reading).collect();
            Self { provider, weekly_only, readings, banked: vec![], error: None, synced_at: now, now }
        }

        fn elapsed(&self, r: &Reading) -> bool {
            r.resets_at.is_some_and(|at| at <= self.now)
        }

        /// What a window holds now. The clock only refills it if a sync could confirm that.
        fn level(&self, r: &Reading, trust_the_clock: bool) -> f64 {
            if trust_the_clock && self.elapsed(r) { 100.0 } else { r.left }
        }

        fn limits(&self, pools: &[Pool]) -> Vec<&Reading> {
            self.readings.iter().filter(|r| pools.contains(&r.meter.pool)).collect()
        }

        fn tightest(&self, pools: &[Pool], trust_the_clock: bool) -> Option<f64> {
            self.limits(pools).into_iter().map(|r| self.level(r, trust_the_clock)).min_by(f64::total_cmp)
        }

        /// The first pool with anything left, or the first one if all are empty.
        fn default_pool(&self, trust_the_clock: bool) -> Pool {
            let pools: &[Pool] =
                if self.provider == ProviderKind::Antigravity { &[Pool::Gemini, Pool::ThirdParty] } else { &[Pool::Plan] };
            let usable = |p: &&Pool| self.tightest(&[**p], trust_the_clock).is_some_and(|left| left > EMPTY);
            *pools.iter().find(usable).unwrap_or(&pools[0])
        }

        fn sync(&mut self, idle: bool) {
            let now = self.now;
            for r in self.readings.iter_mut().filter(|r| r.resets_at.is_some_and(|at| at <= now)) {
                (r.left, r.resets_at) = (100.0, (!idle).then(|| now + Duration::seconds(r.meter.seconds as i64)));
            }
            (self.synced_at, self.error) = (now, None);
        }

        fn apply(&mut self, op: Op) {
            let meters = self.readings.len();
            match op {
                Op::Burn { meter, left } => {
                    self.sync(false);
                    let r = &mut self.readings[meter % meters];
                    r.left = left;
                    r.resets_at = r.resets_at.or(Some(self.now + Duration::seconds(r.meter.seconds as i64)));
                }
                Op::WaitForReset { meter, ms } => {
                    if let Some(at) = self.readings[meter % meters].resets_at {
                        self.now = self.now.max(at + Duration::milliseconds(ms));
                    }
                }
                Op::Wait { hours } => self.now += Duration::hours(hours),
                Op::Sync { idle } => self.sync(idle),
                Op::FailedPoll { error } => self.error = Some(error),
                // Antigravity has no Banked Resets.
                Op::BankedReset { hours, usable } if self.provider != ProviderKind::Antigravity => {
                    self.banked = vec![(self.now + Duration::hours(hours), usable)];
                }
                Op::BankedReset { .. } => {}
                Op::NewAccount { provider, weekly_only } => *self = Self::new(provider, weekly_only, self.now),
            }
        }

        fn record(&self) -> AccountRecord {
            let plan = match (self.provider, self.weekly_only) {
                (ProviderKind::Claude, true) => "Ultra",
                (ProviderKind::Claude, false) => "Max 5x",
                (ProviderKind::Codex, true) => "Pro 200",
                (ProviderKind::Codex, false) => "Plus",
                (ProviderKind::Antigravity, _) => "AI Pro",
            };
            let banked = |(i, &(at, usable)): (usize, &(DateTime<Utc>, Option<bool>))| banked_reset(&format!("reset-{i}"), at, usable);
            AccountRecord {
                plan: Some(plan.into()),
                windows: (self.readings.iter())
                    .map(|r| window(r.meter.id, r.meter.label, r.meter.seconds, r.left, r.resets_at))
                    .collect(),
                manual_banked_resets: self.banked.iter().enumerate().map(banked).collect(),
                last_synced_at: Some(self.synced_at),
                last_error: self.error.map(str::to_owned),
                ..account("metered", self.provider)
            }
        }

        fn verify(&self, trace: &mut Trace) -> Result<(), String> {
            let (acc, now) = (self.record(), self.now);
            let login_works = !self.error.is_some_and(|e| LOGIN_ERRORS.contains(&e));
            let store = PersistedStore { accounts: vec![acc.clone()], ..Default::default() };
            let dashboard = build_dashboard_at(&store, NewsSnapshot::default(), "en", now);
            let [shown] = dashboard.accounts.as_slice() else { return Err("the dashboard lost the account".into()) };

            for &(model, pools) in questions(self.provider) {
                let default = [self.default_pool(login_works)];
                let expected = |trust: bool| {
                    let left = pools.map_or_else(|| self.tightest(&[self.default_pool(trust)], trust), |p| self.tightest(p, trust));
                    (left, left.is_some_and(|left| left <= EMPTY), left.is_some())
                };
                let agrees = |what: &str, got: AccountModelQuota, trust: bool| {
                    let got = (got.remaining_pct, got.depleted, got.is_known);
                    ensure!(got == expected(trust), "{what}({model:?}) = {got:?}, expected {:?}", expected(trust));
                    Ok(())
                };
                // The gate builds on the raw numbers. They must not move with the clock.
                agrees("resolve_record_model_quota", resolve_record_model_quota(&acc, model), false)?;
                agrees("resolve_record_model_quota_at", resolve_record_model_quota_at(&acc, model, now), true)?;
                agrees("resolve_model_quota_at", resolve_model_quota_at(shown, model, now), login_works)?;
                let failover = is_account_depleted_for_failover_at(&acc, model, now);
                ensure!(failover == expected(login_works).1, "failover({model:?}) = {failover} for error {:?}", self.error);

                // The same rule in plain words.
                let limits = self.limits(pools.unwrap_or(&default));
                let empty: Vec<_> = limits.iter().filter(|r| r.left <= EMPTY).collect();
                if !empty.is_empty() && empty.iter().all(|r| self.elapsed(r)) {
                    ensure!(failover != login_works, "every empty window has reset, yet failover({model:?}) = {failover}");
                    trace.hit(match (login_works, self.error) {
                        (true, None) if empty.iter().any(|r| r.resets_at == Some(now)) => "refilled exactly at the reset",
                        (true, None) => "refilled by the clock",
                        (true, Some(_)) => "refilled in spite of a server or network error",
                        (false, _) => "broken login keeps its last numbers",
                    });
                }
                if login_works && !limits.is_empty() && limits.iter().all(|r| self.elapsed(r)) {
                    let left = resolve_record_model_quota_at(&acc, model, now).remaining_pct;
                    ensure!(left == Some(100.0), "every window has reset, yet {left:?} is left for {model:?}");
                }
            }
            self.verify_advice(&dashboard, login_works, trace)?;
            self.verify_gate(&store, trace)
        }

        fn verify_advice(&self, dashboard: &crate::models::DashboardResponse, login_works: bool, trace: &mut Trace) -> Result<(), String> {
            let pool = [self.default_pool(login_works)];
            let level = |seconds| self.limits(&pool).into_iter().find(|r| r.meter.seconds == seconds).map(|r| self.level(r, login_works));
            let usable = self.tightest(&pool, login_works).is_some_and(|left| left > EMPTY);
            let advice = dashboard.recommendations.first();
            let spend_a_reset = advice
                .is_some_and(|r| r.headline.contains("ready to trigger") || r.action_tip.starts_with("Trigger a Banked Reset"));
            if let Some(r) = advice {
                let (got, want) = ((r.session_remaining, r.weekly_remaining), (level(H5), level(D7)));
                ensure!(got == want, "the advice shows (5h, weekly) = {got:?}, expected {want:?}");
            }
            if usable {
                ensure!(advice.is_some(), "an account with quota left is not recommended");
                ensure!(!spend_a_reset, "advised to spend a Banked Reset although every window has quota: {advice:?}");
            } else {
                ensure!(advice.is_none() || spend_a_reset, "an empty account is recommended as if it had quota: {advice:?}");
            }
            let weekly_is_over = self.limits(&pool).iter().any(|r| r.meter.seconds == D7 && self.elapsed(r));
            ensure!(!(spend_a_reset && weekly_is_over), "advised to spend a Banked Reset on a week that is already over");
            if spend_a_reset {
                trace.hit("Banked Reset advised for a window that is really empty");
            } else if usable && !self.banked.is_empty() && self.limits(&pool).iter().any(|r| r.left <= EMPTY) {
                trace.hit("no Banked Reset advice once the window is over");
            }
            Ok(())
        }

        /// The gate starts processes, so it waits for a sync instead of trusting the clock.
        fn verify_gate(&self, store: &PersistedStore, trace: &mut Trace) -> Result<(), String> {
            let bot = BotSpec { provider: Some(self.provider), ..Default::default() };
            let ctx = GateContext {
                store,
                api_credits: &[],
                now: self.now,
                runs_today: 0,
                spend_today_usd: 0.0,
                is_running: false,
                backoff_until: None,
                bypass_schedule_checks: false,
            };
            let decision = evaluate_gate_with_active(
                &bot,
                &ctx,
                &crate::bots::gate::LocalLogins::from([(
                    store.accounts[0].provider,
                    crate::bots::gate::LocalLogin::Account(store.accounts[0].id.clone()),
                )]),
            );
            let [read] = decision.candidates.as_slice() else { return Err("the gate lost the account".into()) };
            let pool = [self.default_pool(false)];
            let tightest = self.tightest(&pool, false);
            let weekly = self.limits(&pool).into_iter().find(|r| r.meter.seconds == D7).map(|r| r.left);
            let raw = tightest.filter(|left| *left <= EMPTY).or(weekly);
            ensure!(read.remaining_pct == raw, "the gate read {:?}, last synced was {raw:?}", read.remaining_pct);

            let unconfirmed = |r: &&Reading| r.resets_at.is_some_and(|at| at <= self.now && self.synced_at < at);
            if self.limits(&pool).iter().any(unconfirmed) {
                ensure!(
                    decision.deny_reason == Some(GateDenyReason::StaleQuota),
                    "a reset without a sync gave admitted = {}, {:?}",
                    decision.admitted,
                    decision.deny_reason
                );
                trace.hit("gate waits for the sync after a reset");
            }
            if decision.admitted {
                ensure!(tightest.is_some_and(|left| left > EMPTY) && self.error.is_none(), "admitted at {tightest:?}, error {:?}", self.error);
                trace.hit("gate admitted");
            }
            Ok(())
        }
    }

    fn run_clock(ops: &[Op], trace: &mut Trace) -> Result<(), String> {
        let mut clock = Clock::new(ProviderKind::Claude, false, t0());
        for (step, &op) in ops.iter().enumerate() {
            trace.step = step;
            clock.apply(op);
            clock.verify(trace)?;
        }
        Ok(())
    }

    #[test]
    fn elapsed_windows_refill_working_logins_only() {
        let seen = fuzz(CLOCK, 0xD3_2025_1225, TRACES, 16..=48, decode, run_clock);
        seen.require(&[
            ("refilled exactly at the reset", 200),
            ("refilled by the clock", 500),
            ("refilled in spite of a server or network error", 500),
            ("broken login keeps its last numbers", 500),
            ("Banked Reset advised for a window that is really empty", 100),
            ("no Banked Reset advice once the window is over", 100),
            ("gate waits for the sync after a reset", 1_000),
            ("gate admitted", 100),
        ]);
    }

    // ----- What a sync adds to the usage ledger -----

    const LEDGER: &str = "D3 usage ledger";

    #[derive(Debug, Clone, Copy)]
    enum ResetTime {
        Unchanged,
        LaterBySeconds(i64),
        TwoDaysEarlier,
        Omitted,
    }

    #[derive(Debug, Clone, Copy)]
    enum NewWindow {
        ResetsTwelveHoursLater,
        ResetsAWeekLater,
        /// A fresh window has no reset time until its first use. Seen this long after the old one ended.
        WithoutResetTime { minutes_after: i64 },
    }

    #[derive(Debug, Clone, Copy)]
    enum UsageOp {
        Climb { by: u32 },
        /// The plan grew: the same work is a smaller share of it.
        PlanUpgrade { to: u32, reset: ResetTime },
        Rollover { used: u32, seen_as: NewWindow },
        /// Used while the account is switched off in nocap.
        Unwatched { by: u32 },
        WithoutWeeklyWindow,
        NextDay,
    }

    fn decode_usage(bits: u64) -> UsageOp {
        let mut c = Choices(bits);
        let kind = c.pick(14);
        let quarters = c.pick(400) as u32;
        match kind {
            0..=4 => UsageOp::Climb { by: quarters % 120 },
            5..=7 => UsageOp::PlanUpgrade {
                to: quarters,
                reset: c.one_of(&[
                    ResetTime::Unchanged,
                    ResetTime::LaterBySeconds(60),
                    ResetTime::LaterBySeconds(12 * 3_600 - 1),
                    ResetTime::TwoDaysEarlier,
                    ResetTime::Omitted,
                ]),
            },
            8..=10 => UsageOp::Rollover {
                used: quarters,
                seen_as: c.one_of(&[
                    NewWindow::ResetsAWeekLater,
                    NewWindow::ResetsTwelveHoursLater,
                    NewWindow::WithoutResetTime { minutes_after: 0 },
                    NewWindow::WithoutResetTime { minutes_after: 95 },
                ]),
            },
            11 => UsageOp::Unwatched { by: quarters % 60 },
            12 => UsageOp::WithoutWeeklyWindow,
            _ => UsageOp::NextDay,
        }
    }

    /// Usage is counted in quarter percents. They are exact in binary, so the checks need no tolerance.
    fn percent(quarters: u32) -> f64 {
        f64::from(quarters) / 4.0
    }

    struct Usage {
        provider: ProviderKind,
        books: HashMap<String, AccountUsageLedger>,
        now: DateTime<Utc>,
        /// What the provider would answer now.
        used: u32,
        resets_at: DateTime<Utc>,
        /// What the last recorded sample showed.
        seen: u32,
        /// Set after a new window came without a reset time, until the provider names one.
        reset_is_unknown: bool,
        spent: BTreeMap<String, u32>,
    }

    impl Usage {
        fn new(provider: ProviderKind) -> Self {
            let (now, used) = (t0(), 80);
            let resets_at = now + Duration::days(5);
            let mut usage = Self {
                provider,
                books: HashMap::new(),
                now,
                used,
                resets_at,
                seen: used,
                reset_is_unknown: false,
                spent: BTreeMap::new(),
            };
            usage.sample(true, true, Some(resets_at));
            usage
        }

        /// Records what the provider answers now. A model's own weekly cap comes first and must not be mistaken for
        /// the plan's.
        fn sample(&mut self, enabled: bool, weekly: bool, resets_at: Option<DateTime<Utc>>) {
            let mut windows = vec![
                window("claude-fable-weekly", "Fable Weekly", D7, 3.0, Some(self.resets_at)),
                window("five_hour", "Session (5h)", H5, 50.0, Some(self.now + Duration::hours(2))),
            ];
            if weekly {
                windows.push(window("seven_day", "Weekly (7d)", D7, 100.0 - percent(self.used), resets_at));
            }
            let acc = AccountRecord { enabled, windows, ..account("metered", self.provider) };
            record_account_usage_delta(&mut self.books, &acc, self.now);
        }

        /// A recorded sample that should add `charge` to today.
        fn observe(&mut self, resets_at: Option<DateTime<Utc>>, charge: u32, trace: &mut Trace) {
            self.sample(true, true, resets_at);
            self.seen = self.used;
            if charge > 0 {
                let today = self.spent.entry(self.now.format("%Y-%m-%d").to_string()).or_default();
                if *today + charge > 400 {
                    trace.hit("a day is capped at 100 %");
                }
                *today = (*today + charge).min(400);
            }
        }

        fn climb(&mut self, by: u32, trace: &mut Trace) {
            if std::mem::take(&mut self.reset_is_unknown) {
                self.resets_at = self.now + Duration::days(7);
            }
            self.used = (self.used + by).min(400);
            let charge = self.used - self.seen.min(self.used);
            self.observe(Some(self.resets_at), charge, trace);
        }

        fn roll_over(&mut self, used: u32, seen_as: NewWindow, trace: &mut Trace) {
            // A new window that is already fuller than the old one is covered by `known_gaps`.
            self.used = used % self.seen.max(1);
            let resets_at = match seen_as {
                NewWindow::ResetsTwelveHoursLater => Some(self.resets_at + Duration::hours(12)),
                NewWindow::ResetsAWeekLater => Some(self.resets_at + Duration::days(7)),
                NewWindow::WithoutResetTime { minutes_after } => {
                    self.now = self.now.max(self.resets_at + Duration::minutes(minutes_after));
                    if minutes_after == 0 {
                        trace.hit("rollover seen exactly at the reset");
                    }
                    None
                }
            };
            (self.resets_at, self.reset_is_unknown) = (resets_at.unwrap_or(self.resets_at), resets_at.is_none());
            trace.hit("rollover charged in full");
            self.observe(resets_at, self.used, trace);
        }

        fn apply(&mut self, op: UsageOp, trace: &mut Trace) {
            match op {
                // Before a new window has a reset time it has no use to speak of, so the next sample climbs.
                UsageOp::PlanUpgrade { .. } | UsageOp::Rollover { .. } if self.reset_is_unknown => self.climb(1, trace),
                UsageOp::Climb { by } => self.climb(by, trace),
                UsageOp::PlanUpgrade { to, reset } => {
                    if self.seen == 0 {
                        return self.climb(1, trace);
                    }
                    self.used = to % self.seen;
                    let resets_at = match reset {
                        ResetTime::Unchanged => Some(self.resets_at),
                        ResetTime::LaterBySeconds(s) => Some(self.resets_at + Duration::seconds(s)),
                        ResetTime::TwoDaysEarlier => Some(self.resets_at - Duration::days(2)).filter(|at| *at > self.now),
                        ResetTime::Omitted => None,
                    };
                    self.resets_at = resets_at.unwrap_or(self.resets_at);
                    trace.hit(if resets_at.is_some() { "upgrade costs nothing" } else { "upgrade without a reset time costs nothing" });
                    self.observe(resets_at, 0, trace);
                }
                UsageOp::Rollover { used, seen_as } => self.roll_over(used, seen_as, trace),
                UsageOp::Unwatched { by } => {
                    self.used = (self.used + by).min(400);
                    self.sample(false, true, Some(self.resets_at));
                }
                UsageOp::WithoutWeeklyWindow => self.sample(true, false, None),
                UsageOp::NextDay if !self.reset_is_unknown && self.now + Duration::days(1) >= self.resets_at => {
                    self.roll_over(12, NewWindow::ResetsAWeekLater, trace);
                }
                UsageOp::NextDay => {
                    self.now += Duration::days(1);
                    self.climb(0, trace);
                }
            }
        }

        fn verify(&self) -> Result<(), String> {
            let book = self.books.get("metered").ok_or("nothing was recorded")?;
            let (got, want) = (book.last_weekly_used_pct, Some(percent(self.seen)));
            ensure!(got == want, "the baseline is {got:?}, last seen was {want:?}");
            ensure!(book.seed_used_pct == 20.0, "the first sample changed to {}", book.seed_used_pct);
            let got: BTreeMap<_, _> = book.daily_deltas.iter().map(|d| (d.date.clone(), d.used_pct_delta)).collect();
            let want: BTreeMap<_, _> = self.spent.iter().map(|(day, quarters)| (day.clone(), percent(*quarters))).collect();
            ensure!(got == want, "spending is {got:?}\nexpected {want:?}");
            Ok(())
        }
    }

    fn run_usage(ops: &[UsageOp], trace: &mut Trace) -> Result<(), String> {
        for provider in [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity] {
            let mut usage = Usage::new(provider);
            let mut upgraded = false;
            for (step, &op) in ops.iter().enumerate() {
                trace.step = step;
                let before = usage.seen;
                usage.apply(op, trace);
                usage.verify().map_err(|why| format!("{}: {why}", provider.as_str()))?;
                if upgraded && matches!(op, UsageOp::Climb { .. }) && usage.seen > before {
                    trace.hit("climb after an upgrade charged from the new baseline");
                }
                upgraded = matches!(op, UsageOp::PlanUpgrade { .. });
            }
        }
        Ok(())
    }

    #[test]
    fn plan_upgrades_are_free_and_new_weeks_are_charged_in_full() {
        let seen = fuzz(LEDGER, 0xD3_0050_0012, TRACES, 24..=80, decode_usage, run_usage);
        seen.require(&[
            ("upgrade costs nothing", 1_000),
            ("upgrade without a reset time costs nothing", 500),
            ("climb after an upgrade charged from the new baseline", 500),
            ("rollover charged in full", 1_000),
            ("rollover seen exactly at the reset", 200),
            ("a day is capped at 100 %", 50),
        ]);
    }

    proptest! {
        #![proptest_config(config(500))]

        #[test]
        fn any_order_of_burns_waits_and_errors_reads_the_right_level(raw in prop::collection::vec(any::<u64>(), 1..24)) {
            check(CLOCK, &raw, decode, run_clock)?;
        }

        #[test]
        fn any_usage_history_adds_up(raw in prop::collection::vec(any::<u64>(), 1..64)) {
            check(LEDGER, &raw, decode_usage, run_usage)?;
        }

        /// Whatever a provider sends, an elapsed window reads 100 % and a running one stays within 0 to 100 %.
        #[test]
        fn a_window_is_full_from_its_reset_time_on(
            left in prop::option::of(any::<f64>()),
            used in prop::option::of(any::<f64>()),
            ms_to_reset in prop::option::of(prop_oneof![Just(0_i64), Just(1), Just(-1), -604_800_000..=604_800_000_i64]),
        ) {
            let now = t0();
            let resets_at = ms_to_reset.map(|ms| now + Duration::milliseconds(ms));
            let w = QuotaWindow { remaining_percent: left, used_percent: used, ..window("seven_day", "Weekly (7d)", D7, 0.0, resets_at) };
            let elapsed = ms_to_reset.is_some_and(|ms| ms <= 0);
            prop_assert_eq!(w.is_elapsed_at(now), elapsed);
            let synced = left.filter(|p| p.is_finite()).or_else(|| used.filter(|p| p.is_finite()).map(|p| 100.0 - p));
            let expected = if elapsed { Some(100.0) } else { synced.map(|p| p.clamp(0.0, 100.0)) };
            prop_assert_eq!(w.effective_remaining_pct_at(now), expected);
        }

        /// Only an error that says the login is broken may freeze its numbers.
        #[test]
        fn rate_limits_and_timeouts_outrank_login_errors(
            login in prop::sample::select(&LOGIN_ERRORS[..]),
            other in prop::sample::select(vec!["429", "Too Many Requests", "Rate Limit", "timed out", "Timeout", "connection refused", "DNS error", "시간이 초과", "연결할 수 없습니다"]),
            noise in "[ a-zA-Z:_-]{0,12}",
            login_first in any::<bool>(),
            shout in any::<bool>(),
        ) {
            let cased = |text: String| if shout { text.to_uppercase() } else { text };
            let alone = cased(format!("{noise}{login}"));
            prop_assert!(is_auth_error(&alone), "{}", alone);
            let both = cased(if login_first { format!("{login}{noise}{other}") } else { format!("{other}{noise}{login}") });
            prop_assert!(!is_auth_error(&both), "{}", both);
            let limited = ["429", "Too Many Requests", "Rate Limit"].contains(&other);
            prop_assert_eq!(is_rate_limit_error(&both), limited);
        }
    }

    #[test]
    fn every_listed_error_is_classified_as_listed() {
        for error in LOGIN_ERRORS {
            assert!(is_auth_error(error) && !is_rate_limit_error(error), "{error}");
        }
        for error in OTHER_ERRORS {
            assert!(!is_auth_error(error), "{error}");
        }
    }

    mod known_gaps {
        use super::*;

        fn advice(five_hour: (f64, i64), weekly: (f64, i64)) -> Option<String> {
            let at = |hours| Some(t0() + Duration::hours(hours));
            let acc = AccountRecord {
                plan: Some("Max 5x".into()),
                windows: vec![
                    window("five_hour", "Session (5h)", H5, five_hour.0, at(five_hour.1)),
                    window("seven_day", "Weekly (7d)", D7, weekly.0, at(weekly.1)),
                ],
                manual_banked_resets: vec![banked_reset("reset", t0() + Duration::hours(20), Some(true))],
                last_synced_at: at(-6),
                last_error: Some("HTTP 401".into()),
                ..account("broken", ProviderKind::Claude)
            };
            let store = PersistedStore { accounts: vec![acc], ..Default::default() };
            let dashboard = build_dashboard_at(&store, NewsSnapshot::default(), "en", t0());
            dashboard.recommendations.into_iter().next().map(|r| r.headline)
        }

        /// `src/advisor.rs` holds back the Banked Reset advice for a broken login whose week is over, but has no
        /// such check for its 5h window: it advises spending a reset on a session that has already reset.
        #[test]
        fn a_broken_login_is_told_to_spend_a_reset_on_a_finished_session() {
            assert_eq!(advice((60.0, 2), (0.0, -1)), None, "a finished week");
            assert_eq!(advice((0.0, -1), (60.0, 72)), None, "a finished session gets no advice either");
            let active = advice((0.0, 2), (60.0, 72)).expect("an active empty session still gets advice");
            assert!(active.contains("ready to trigger"), "{active}");
        }

        fn spent(samples: &[(f64, Option<i64>)]) -> f64 {
            let mut books = HashMap::new();
            for &(used, reset_in_hours) in samples {
                let resets_at = reset_in_hours.map(|h| t0() + Duration::hours(h));
                let windows = vec![window("seven_day", "Weekly (7d)", D7, 100.0 - used, resets_at)];
                let acc = AccountRecord { windows, ..account("metered", ProviderKind::Claude) };
                record_account_usage_delta(&mut books, &acc, t0());
            }
            books["metered"].daily_deltas.iter().map(|d| d.used_pct_delta).sum()
        }

        /// A new week should be charged in full. When it is already fuller than the old one was, only the
        /// difference is: a reset time that moved cannot be told apart from a new week.
        #[test]
        fn a_new_week_that_starts_higher_is_undercharged() {
            assert_eq!(spent(&[(20.0, Some(1)), (8.0, Some(169))]), 8.0, "lower than before: charged in full");
            assert_eq!(spent(&[(20.0, Some(1)), (60.0, Some(169))]), 60.0, "60 of the new week are charged");
        }

        /// After a new week was seen without a reset time, the old one stays on the books as elapsed, so every
        /// further drop without a reset time looks like yet another week.
        #[test]
        fn drops_without_a_reset_time_are_charged_again() {
            assert_eq!(spent(&[(30.0, Some(0)), (10.0, None)]), 10.0, "the new week");
            assert_eq!(spent(&[(30.0, Some(0)), (10.0, None), (5.0, None)]), 10.0, "the second drop is free");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// 4. Paced wakes after a quota reset, and the login that pays for a bot run
// ---------------------------------------------------------------------------------------------------------

mod d4_wake_queue {
    use crate::{
        advisor::build_dashboard_at,
        bots::{
            BotManager,
            gate::{GateContext, earliest_quota_reset, evaluate_gate_with_active},
            models::{
                BotHost, BotRuntimeState, BotSchedule, BotScheduleKind, BotSpec, BoxFuture, DispatchRunOutcome, GateDecision,
                NeedsYouItem, PersistedBotsFile, QuotaGatePolicy, RunNowRequest, UpdateBotRequest,
            },
            runner::RunnerBins,
            scheduler::{DueAction, WakePacer, plan_due_action, run_tick_with_clock},
        },
        models::{AccountRecord, ApiCreditAccountSummary, NewsSnapshot, PersistedStore, ProtectedCapacityPolicy, ProviderKind},
        relay::check_target_dispatch_readiness,
        support::*,
    };
    use chrono::{DateTime, Duration, Utc};
    use proptest::prelude::*;
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::{Arc, Mutex, RwLock},
        time::{Duration as StdDuration, Instant},
    };

    const PROVIDERS: [ProviderKind; 3] = [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity];
    const IDS: [&str; 3] = ["main", "backup", "drained"];
    /// Bot `i` is pinned to `PINS[i % 3]`.
    const PINS: [Option<&str>; 3] = [None, Some("main"), Some(" backup ")];
    const WINDOW_MS: u64 = 10_000;

    #[derive(Debug, Clone, Copy)]
    enum Op {
        /// A sync that finds this much left.
        Spend { acct: usize, weekly: bool, left: f64 },
        /// The account's weekly reset passes and nobody syncs.
        ReachReset { acct: usize, extra_secs: i64 },
        Sync { acct: usize },
        ToggleAccount { acct: usize },
        SwitchLogin { to: Option<usize> },
        Reserve { pct: f64 },
        PauseOrResume { bot: usize },
        Ask { bot: usize, force: bool },
        Tick { ms: u64 },
    }

    fn decode(bits: u64) -> Op {
        let mut c = Choices(bits);
        let kind = c.pick(20);
        let (acct, bot) = (c.one_of(&[0, 0, 1, 2]), c.index(45));
        match kind {
            0..=6 => Op::Tick { ms: c.one_of(&[0, 1, 2_500, 5_000, 9_999, 10_000, 15_000]) },
            7 | 8 => Op::Spend { acct, weekly: c.flag(), left: c.one_of(&[0.0, 1.0, 12.0, 19.0, 24.0, 25.0, 60.0]) },
            9 => Op::ReachReset { acct, extra_secs: c.one_of(&[0, 14, 15, 60]) },
            10..=12 => Op::Sync { acct },
            13 | 14 => Op::ToggleAccount { acct },
            15 => Op::SwitchLogin { to: c.one_of(&[Some(0), Some(1), Some(2), None]) },
            16 => Op::Reserve { pct: c.one_of(&[0.0, 30.0, 80.0]) },
            17 => Op::PauseOrResume { bot },
            _ => Op::Ask { bot, force: c.flag() },
        }
    }

    #[derive(Debug, Clone)]
    struct Acct {
        enabled: bool,
        week: f64,
        week_resets: DateTime<Utc>,
        session: f64,
        session_resets: DateTime<Utc>,
        synced_at: DateTime<Utc>,
    }

    /// The accounts of one provider and the login its CLI uses.
    #[derive(Clone)]
    struct World {
        provider: ProviderKind,
        accounts: [Acct; 3],
        active: Option<usize>,
        reserve: f64,
        now: DateTime<Utc>,
    }

    impl World {
        /// `main` is signed in and empty until its reset in five minutes. `backup` is healthy.
        fn new(provider: ProviderKind, now: DateTime<Utc>) -> Self {
            let acct = |week: f64, resets_in: Duration| Acct {
                enabled: true,
                week,
                week_resets: now + resets_in,
                session: 90.0,
                session_resets: now + Duration::hours(4),
                synced_at: now,
            };
            let accounts = [acct(0.0, Duration::minutes(5)), acct(95.0, Duration::hours(90)), acct(0.0, Duration::hours(50))];
            Self { provider, accounts, active: Some(0), reserve: 0.0, now }
        }

        fn heal(&mut self) {
            let fresh = Self::new(self.provider, self.now).accounts[1].clone();
            (self.accounts[0], self.active, self.reserve) = (fresh, Some(0), 0.0);
        }

        fn sync(&mut self, acct: usize) {
            let (now, a) = (self.now, &mut self.accounts[acct]);
            if a.week_resets <= now {
                (a.week, a.week_resets) = (100.0, now + Duration::days(7));
            }
            if a.session_resets <= now {
                (a.session, a.session_resets) = (100.0, now + Duration::hours(5));
            }
            a.synced_at = now;
        }

        fn apply(&mut self, op: Op) {
            match op {
                Op::Spend { acct, weekly, left } => {
                    self.sync(acct);
                    let a = &mut self.accounts[acct];
                    *(if weekly { &mut a.week } else { &mut a.session }) = left;
                }
                Op::ReachReset { acct, extra_secs } => {
                    // Only a reset within the hour, or every other account would go stale too.
                    let at = self.accounts[acct].week_resets + Duration::seconds(extra_secs);
                    if at > self.now && at < self.now + Duration::hours(1) {
                        self.now = at;
                    }
                }
                Op::Sync { acct } => self.sync(acct),
                Op::ToggleAccount { acct } => self.accounts[acct].enabled ^= true,
                Op::SwitchLogin { to } => self.active = to,
                Op::Reserve { pct } => self.reserve = pct,
                Op::PauseOrResume { .. } | Op::Ask { .. } | Op::Tick { .. } => {}
            }
        }

        fn store(&self) -> PersistedStore {
            let [session, week] = match self.provider {
                ProviderKind::Claude => [("five_hour", "Session (5h)"), ("seven_day", "Weekly (7d)")],
                ProviderKind::Codex => [("codex-primary", "Session (5h)"), ("codex-secondary", "Weekly (7d)")],
                ProviderKind::Antigravity => {
                    [("agy-0-1-gemini-session", "Gemini Session (5h)"), ("agy-0-0-gemini-weekly", "Gemini Weekly (7d)")]
                }
            };
            let record = |(id, a): (&&str, &Acct)| AccountRecord {
                enabled: a.enabled,
                windows: vec![
                    window(session.0, session.1, 18_000, a.session, Some(a.session_resets)),
                    window(week.0, week.1, 604_800, a.week, Some(a.week_resets)),
                ],
                last_synced_at: Some(a.synced_at),
                ..account(id, self.provider)
            };
            let policy = ProtectedCapacityPolicy { provider: self.provider, protected_pct: self.reserve, protected_until: None, note: None };
            PersistedStore {
                accounts: IDS.iter().zip(&self.accounts).map(record).collect(),
                protected_capacity: if self.reserve > 0.0 { vec![policy] } else { vec![] },
                ..Default::default()
            }
        }

        fn active_ids(&self) -> crate::bots::gate::LocalLogins {
            self.active
                .map(|i| (self.provider, crate::bots::gate::LocalLogin::Account(IDS[i].to_owned())))
                .into_iter()
                .collect()
        }

        fn decide(&self, spec: &BotSpec) -> GateDecision {
            let ctx = GateContext {
                store: &self.store(),
                api_credits: &[],
                now: self.now,
                runs_today: 0,
                spend_today_usd: 0.0,
                is_running: false,
                backoff_until: None,
                bypass_schedule_checks: false,
            };
            evaluate_gate_with_active(spec, &ctx, &self.active_ids())
        }

        /// When a run denied now should be retried: 15 s after the earliest reset that could help.
        fn hold(&self, spec: &BotSpec) -> Option<DateTime<Utc>> {
            earliest_quota_reset(spec, &self.store(), &self.active_ids(), self.now).map(|at| at + Duration::seconds(15))
        }

        /// Accounts a run may bill at all: enabled, matching the pin, and the signed-in one if there is one.
        fn billable(&self, pin: Option<&str>) -> Vec<usize> {
            let matches = |i: &usize| pin.is_none_or(|p| p.trim() == IDS[*i]) && self.active.is_none_or(|a| a == *i);
            (0..IDS.len()).filter(|&i| self.accounts[i].enabled).filter(matches).collect()
        }

        fn is_confirmed(&self, i: usize) -> bool {
            let a = &self.accounts[i];
            self.now - a.synced_at <= Duration::minutes(15) && a.week_resets > self.now && a.session_resets > self.now
        }

        /// Billable accounts with confirmed quota: 25 % above the reserve in the week and 20 % in the session.
        fn allowed(&self, pin: Option<&str>) -> Vec<usize> {
            let enough = |i: &usize| self.accounts[*i].week - self.reserve >= 25.0 && self.accounts[*i].session >= 20.0;
            self.billable(pin).into_iter().filter(|&i| self.is_confirmed(i)).filter(enough).collect()
        }

        fn verify(&self, trace: &mut Trace) -> Result<(), String> {
            for (i, pin) in PINS.into_iter().enumerate() {
                let (spec, allowed) = (spec(i, self.provider, ""), self.allowed(pin));
                let decision = self.decide(&spec);
                ensure!(decision.admitted != allowed.is_empty(), "pin {pin:?}: gate said {decision:?}, allowed {allowed:?}");
                if let Some(id) = &decision.selected_account_id {
                    ensure!(allowed.iter().any(|&a| IDS[a] == id), "pin {pin:?} would bill `{id}`, allowed {allowed:?}");
                    trace.hit("run admitted");
                } else if self.active.is_some_and(|a| a != 1) && self.accounts[1].enabled && self.accounts[1].week >= 90.0 {
                    trace.hit("denied although a backup is healthy");
                }

                // No reset is overlooked: syncing just before the promised time must not already admit the run.
                let promised = self.hold(&spec).map(|at| at - Duration::seconds(15));
                ensure!(promised.is_none_or(|at| at >= self.now), "the next reset is in the past: {promised:?}");
                let billable = self.billable(pin);
                ensure!(promised.is_some() != billable.is_empty(), "pin {pin:?}: next reset {promised:?} for {billable:?}");
                let confirmed = billable.iter().all(|&a| self.is_confirmed(a));
                if let Some(at) = promised.filter(|at| allowed.is_empty() && confirmed && *at > self.now) {
                    let mut before = Self { now: at - Duration::milliseconds(1), ..self.clone() };
                    (0..IDS.len()).for_each(|a| before.sync(a));
                    ensure!(!before.decide(&spec).admitted, "pin {pin:?} is held until {at}, but quota is back earlier");
                    trace.hit("next reset is the earliest that helps");
                }
            }
            self.verify_relay(trace)
        }

        /// A handoff runs on the signed-in login too, but may count a finished window as refilled.
        fn verify_relay(&self, trace: &mut Trace) -> Result<(), String> {
            let mut dashboard = build_dashboard_at(&self.store(), NewsSnapshot::default(), "en", self.now);
            for a in &mut dashboard.accounts {
                a.is_active_local = self.active.is_some_and(|i| IDS[i] == a.id);
            }
            let ready = check_target_dispatch_readiness(&dashboard, crate::chat_api::map_provider(self.provider));
            let level = |left: f64, resets: DateTime<Utc>| if resets <= self.now { 100.0 } else { left };
            let usable = |a: &Acct| {
                let (week, session) = (level(a.week, a.week_resets), level(a.session, a.session_resets));
                a.enabled && week > 1.0 && session > 1.0 && week > self.reserve
            };
            let expected = match self.active {
                Some(i) => usable(&self.accounts[i]),
                None => !self.accounts.iter().any(|a| a.enabled) || self.accounts.iter().any(usable),
            };
            ensure!(ready.is_ok() == expected, "relay said {ready:?}, expected ready = {expected}: {:?}", self.accounts);
            trace.hit(if expected { "relay ready" } else { "relay refused" });
            Ok(())
        }
    }

    fn spec(i: usize, provider: ProviderKind, cwd: &str) -> BotSpec {
        let name = format!("bot-{i:02}");
        BotSpec {
            id: name.clone(),
            name: name.clone(),
            provider: Some(provider),
            account_id: PINS[i % 3].map(str::to_owned),
            cwd: cwd.into(),
            prompt: name,
            schedule: BotSchedule {
                schedule: BotScheduleKind::ManualOnly,
                active_hours: None,
                timezone: "UTC".into(),
                catch_up_missed: true,
            },
            gate: QuotaGatePolicy { max_runs_per_day: 48, ..Default::default() },
            ..Default::default()
        }
    }

    /// At most two wakes in every half-open 10 s interval, whichever one you pick.
    fn paced(wakes: &[u64]) -> Result<(), String> {
        for three in wakes.windows(3) {
            ensure!(three[2] - three[0] >= WINDOW_MS, "three held runs were woken within 10 s: {three:?} ms");
        }
        Ok(())
    }

    fn recent(wakes: &[u64], now: u64) -> Vec<u64> {
        wakes.iter().copied().filter(|w| now - w < WINDOW_MS).collect()
    }

    // ----- The queue rebuilt from its pure parts -----

    const QUEUE: &str = "D4 gate and wake queue";

    struct Queue {
        bots: Vec<(BotSpec, BotRuntimeState)>,
        pacer: WakePacer,
        base: Instant,
        ms: u64,
        wakes: Vec<u64>,
    }

    impl Queue {
        fn tick(&mut self, world: &World, trace: &mut Trace) -> Result<(), String> {
            let admitted: Vec<bool> = (0..3).map(|i| world.decide(&spec(i, world.provider, "")).admitted).collect();
            let mut due = Vec::new();
            for (i, (spec, rt)) in self.bots.iter().enumerate() {
                let plan = plan_due_action(spec, rt, world.now);
                let is_due = spec.enabled && rt.deferred_until.is_some_and(|at| at <= world.now);
                ensure!(matches!(plan, DueAction::Dispatch { .. }) == is_due, "bot {i} held until {:?}: {plan:?}", rt.deferred_until);
                if is_due || (spec.enabled && rt.deferred_until.is_some() && admitted[i % 3]) {
                    due.push((rt.deferred_until, i));
                }
            }
            due.sort();
            for (_, i) in due {
                let recent = recent(&self.wakes, self.ms);
                match self.pacer.try_acquire(self.base + StdDuration::from_millis(self.ms)) {
                    Ok(()) => ensure!(recent.len() < 2, "a third wake within 10 s of {recent:?} ms"),
                    Err(wait) => {
                        ensure!(recent.len() == 2, "refused a wake with {} in the last 10 s", recent.len());
                        let free_in = StdDuration::from_millis(WINDOW_MS - (self.ms - recent[0]));
                        ensure!(wait == free_in && !wait.is_zero(), "told to wait {wait:?}, a slot frees in {free_in:?}");
                        trace.hit("wake paced");
                        break;
                    }
                }
                self.wakes.push(self.ms);
                let (spec, rt) = &mut self.bots[i];
                rt.deferred_until = if admitted[i % 3] { None } else { world.hold(spec) };
                trace.hit(if admitted[i % 3] { "held run started" } else { "held run denied again" });
            }
            paced(&self.wakes)
        }
    }

    fn run_pure(ops: &[Op], trace: &mut Trace) -> Result<(), String> {
        let mut world = World::new(PROVIDERS[ops.len() % 3], t0());
        // Two of three bots can use `main`, so 10 to 30 of them wait for its reset.
        let count = 15 + ops.len() % 31;
        let held = |i| {
            let spec = spec(i, world.provider, "");
            let deferred_until = world.hold(&spec);
            (spec, BotRuntimeState { deferred_until, ..Default::default() })
        };
        let bots = (0..count).map(held).collect();
        let mut queue = Queue { bots, pacer: WakePacer::default(), base: Instant::now(), ms: 0, wakes: vec![] };
        for (step, &op) in ops.iter().enumerate() {
            trace.step = step;
            world.apply(op);
            match op {
                Op::Tick { ms } => {
                    (queue.ms, world.now) = (queue.ms + ms, world.now + Duration::milliseconds(ms as i64));
                    queue.tick(&world, trace)?;
                }
                Op::PauseOrResume { bot } => {
                    let (spec, rt) = &mut queue.bots[bot % count];
                    (spec.enabled, rt.deferred_until) = (!spec.enabled, None);
                }
                Op::Ask { bot, .. } => {
                    let (spec, rt) = &mut queue.bots[bot % count];
                    if spec.enabled && !world.decide(spec).admitted {
                        rt.deferred_until = world.hold(spec).or(rt.deferred_until);
                    }
                }
                _ => world.verify(trace)?,
            }
        }
        // With quota back, the queue empties two at a time and nobody is forgotten.
        world.heal();
        let waiting = queue.bots.iter().filter(|(spec, rt)| spec.enabled && rt.deferred_until.is_some()).count();
        for _ in 0..waiting.div_ceil(2) + 1 {
            (queue.ms, world.now) = (queue.ms + WINDOW_MS, world.now + Duration::seconds(10));
            queue.tick(&world, trace)?;
        }
        let stuck = queue.bots.iter().enumerate().find(|(i, (spec, rt))| i % 3 != 2 && spec.enabled && rt.deferred_until.is_some());
        ensure!(stuck.is_none(), "bot {:?} is still waiting", stuck.map(|(i, _)| i));
        Ok(())
    }

    #[test]
    fn bursts_wake_two_at_a_time_on_the_right_login() {
        let seen = fuzz(QUEUE, 0xD4_2025_1225, TRACES, 12..=36, decode, run_pure);
        seen.require(&[
            ("wake paced", 1_000),
            ("held run started", 2_000),
            ("held run denied again", 200),
            ("run admitted", 1_000),
            ("denied although a backup is healthy", 1_000),
            ("next reset is the earliest that helps", 500),
            ("relay ready", 500),
            ("relay refused", 500),
        ]);
    }

    fn run_pacer(gaps: &[u64], _: &mut Trace) -> Result<(), String> {
        let (base, mut pacer, mut now, mut wakes) = (Instant::now(), WakePacer::default(), 0, Vec::new());
        for gap in gaps {
            now += gap;
            let recent = recent(&wakes, now);
            match pacer.try_acquire(base + StdDuration::from_millis(now)) {
                Ok(()) => {
                    ensure!(recent.len() < 2, "granted at {now} after {recent:?}");
                    wakes.push(now);
                }
                Err(wait) => {
                    let free_in = recent.first().map(|first| StdDuration::from_millis(WINDOW_MS - (now - first)));
                    ensure!(recent.len() == 2 && Some(wait) == free_in && !wait.is_zero(), "refused at {now} for {wait:?} after {recent:?}");
                }
            }
        }
        paced(&wakes)
    }

    fn decode_gap(bits: u64) -> u64 {
        let mut c = Choices(bits);
        match c.pick(3) {
            0 => c.one_of(&[0, 1, 4_999, 5_000, 9_999, 10_000, 10_001]),
            _ => c.pick(12_000),
        }
    }

    #[test]
    fn no_ten_second_window_ever_holds_three_wakes() {
        fuzz("D4 wake pacer", 0xD4_0002_0010, TRACES, 30..=200, decode_gap, run_pacer);
    }

    proptest! {
        #![proptest_config(config(500))]

        #[test]
        fn any_arrival_times_are_paced(raw in prop::collection::vec(any::<u64>(), 1..120)) {
            check("D4 wake pacer", &raw, decode_gap, run_pacer)?;
        }

        #[test]
        fn any_burst_drains_on_the_right_login(raw in prop::collection::vec(any::<u64>(), 1..12)) {
            check(QUEUE, &raw, decode, run_pure)?;
        }
    }

    // ----- The real BotManager, with a CLI that logs which login it ran on -----

    struct FakeHost {
        store: RwLock<Arc<PersistedStore>>,
        active: Mutex<crate::bots::gate::LocalLogins>,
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
            Box::pin(async { Vec::new() })
        }
        fn notify_bot_event(&self, _provider: Option<ProviderKind>, _title: &str, _body: &str, _action: &str) {}
        fn notify_needs_you(&self, _item: &NeedsYouItem) {}
        fn retract_needs_you(&self, _item_id: &str) {}
        fn local_logins(&self, _store: &PersistedStore) -> crate::bots::gate::LocalLogins {
            self.active.lock().unwrap().clone()
        }
        fn api_proxy_token(&self) -> Option<String> {
            None
        }
    }

    struct Bench {
        dir: PathBuf,
        host: Arc<FakeHost>,
        mgr: Arc<BotManager>,
        world: World,
        base: Instant,
        ms: u64,
        wakes: Vec<u64>,
        logged: usize,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Bench {
        /// All bots start out held for `main`'s reset, as `run_now` with `defer_until_reset` leaves them.
        fn new(provider: ProviderKind, bots: usize) -> Self {
            let dir = std::env::temp_dir().join(format!("nocap-dec25-wakes-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(dir.join("data")).unwrap();
            std::fs::create_dir(dir.join("work")).unwrap();
            let (cli, at) = (dir.join("cli.sh"), dir.display());
            let script = format!(
                "#!/bin/sh\nfor last in \"$@\"; do :; done\nIFS= read -r login < '{at}/login'\nprintf '%s|%s\\n' \"$last\" \"$login\" >> '{at}/runs.log'\n"
            );
            std::fs::write(&cli, script).unwrap();
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();

            let (world, cwd) = (World::new(provider, Utc::now()), dir.join("work").to_string_lossy().into_owned());
            let bots: Vec<BotSpec> = (0..bots).map(|i| spec(i, provider, &cwd)).collect();
            let held = |s: &BotSpec| (s.id.clone(), BotRuntimeState { deferred_until: world.hold(s), ..Default::default() });
            let file = PersistedBotsFile { runtime: bots.iter().map(held).collect(), bots, ..Default::default() };
            std::fs::write(dir.join("data/bots.json"), serde_json::to_vec(&file).unwrap()).unwrap();
            let host = Arc::new(FakeHost { store: RwLock::new(Arc::new(world.store())), active: Mutex::new(world.active_ids()) });
            let bins = RunnerBins { codex: cli.clone(), claude: cli.clone(), agy: cli };
            let mgr = Arc::new(BotManager::load(dir.join("data"), host.clone() as Arc<dyn BotHost>).with_bins(bins));
            let bench = Self { dir, host, mgr, world, base: Instant::now(), ms: 0, wakes: vec![], logged: 0 };
            bench.publish();
            bench
        }

        fn publish(&self) {
            *self.host.store.write().unwrap() = Arc::new(self.world.store());
            *self.host.active.lock().unwrap() = self.world.active_ids();
            let login = self.world.active.map_or("none", |i| IDS[i]);
            std::fs::write(self.dir.join("login"), format!("{login}\n")).unwrap();
        }

        /// Waits for running bots and returns what the CLI logged since the last call.
        async fn new_runs(&mut self) -> Result<Vec<(usize, String)>, String> {
            let deadline = Instant::now() + StdDuration::from_secs(30);
            while self.mgr.active_run_count() > 0 {
                ensure!(Instant::now() < deadline, "a run did not finish within 30 s");
                tokio::time::sleep(StdDuration::from_millis(2)).await;
            }
            let log = std::fs::read_to_string(self.dir.join("runs.log")).unwrap_or_default();
            let lines = log.lines().skip(self.logged).filter_map(|line| line.strip_prefix("bot-")?.split_once('|'));
            let runs: Vec<_> = lines.filter_map(|(bot, login)| Some((bot.parse().ok()?, login.to_owned()))).collect();
            self.logged += runs.len();
            Ok(runs)
        }

        fn ran_on_the_right_login(&self, runs: &[(usize, String)]) -> Result<(), String> {
            for (bot, login) in runs {
                let (pin, allowed) = (PINS[bot % 3], self.world.allowed(PINS[bot % 3]));
                ensure!(!allowed.is_empty(), "bot {bot} (pin {pin:?}) ran on `{login}`: {:?}", self.world.accounts);
                ensure!(login == self.world.active.map_or("none", |i| IDS[i]), "bot {bot} ran on `{login}`");
            }
            Ok(())
        }

        async fn tick(&mut self, after_ms: u64, trace: &mut Trace) -> Result<(), String> {
            self.ms += after_ms;
            self.world.now += Duration::milliseconds(after_ms as i64);
            let now = self.world.now;
            let before = self.mgr.snapshot_for_scheduler_at(now).await;
            let wait = run_tick_with_clock(&self.mgr, now, || self.base + StdDuration::from_millis(self.ms)).await;
            let runs = self.new_runs().await?;
            let after = self.mgr.snapshot_for_scheduler_at(now).await;

            let state = |rt: &BotRuntimeState| (rt.deferred_until, rt.last_run_id.clone());
            let changed = before.iter().zip(&after).filter(|((_, b), (_, a))| b.deferred_until.is_some() && state(b) != state(a));
            let (woken, room) = (changed.count(), 2 - recent(&self.wakes, self.ms).len());
            self.wakes.extend(std::iter::repeat_n(self.ms, woken));
            paced(&self.wakes)?;
            ensure!(woken <= room && runs.len() <= woken, "woke {woken}, ran {}, room for {room}", runs.len());
            self.ran_on_the_right_login(&runs)?;
            if let Some(wait) = wait {
                ensure!(!wait.is_zero() && wait <= StdDuration::from_secs(10), "told to come back in {wait:?}");
                trace.hit("more held runs wait for their turn");
            }
            let due: Vec<_> = (before.iter().enumerate())
                .filter(|(_, (s, rt))| s.enabled && rt.deferred_until.is_some_and(|at| at <= now))
                .map(|(i, _)| !self.world.allowed(PINS[i % 3]).is_empty())
                .collect();
            if due.iter().all(|allowed| *allowed) {
                ensure!(runs.len() >= due.len().min(room), "{} runs were due with room for {room}, {} ran", due.len(), runs.len());
            }
            runs.iter().for_each(|_| trace.hit("held run started"));
            if self.world.active == Some(0) && !self.world.accounts[0].enabled {
                trace.hit("tick while the signed-in login is disabled");
            }
            Ok(())
        }

        async fn ask(&mut self, bot: usize, force: bool, trace: &mut Trace) -> Result<(), String> {
            let req = RunNowRequest { bypass_schedule: force, bypass_gate: force, defer_until_reset: !force };
            let asked = self.mgr.run_now_at(&format!("bot-{bot:02}"), &req, self.world.now).await;
            let (outcome, _) = asked.map_err(|e| format!("{e:?}"))?;
            let runs = self.new_runs().await?;
            let started = matches!(outcome, DispatchRunOutcome::Started { .. });
            ensure!(runs.len() == usize::from(started), "started = {started}, but the CLI ran {} times", runs.len());
            if !force {
                return self.ran_on_the_right_login(&runs);
            }
            // Forcing skips freshness and margins, never the login itself. For the reserve see `known_gaps`.
            if let (true, Some(i)) = (started, self.world.active) {
                let (a, pin) = (&self.world.accounts[i], PINS[bot % 3]);
                let pinned_here = pin.is_none_or(|p| p.trim() == IDS[i]);
                ensure!(a.enabled && a.week > 1.0 && a.session > 1.0 && pinned_here, "forced bot {bot} (pin {pin:?}) ran on {}: {a:?}", IDS[i]);
                trace.hit("forced run started");
            } else if !started {
                trace.hit("forced run refused");
            }
            Ok(())
        }
    }

    async fn run_bots(ops: &[Op], trace: &mut Trace) -> Result<(), String> {
        let count = 15 + ops.iter().map(|op| format!("{op:?}").len()).sum::<usize>() % 31;
        let mut bench = Bench::new(PROVIDERS[count % 3], count);
        let hold = bench.world.accounts[0].week_resets + Duration::seconds(15);
        let req = RunNowRequest { defer_until_reset: true, ..Default::default() };
        let (_, held) = bench.mgr.run_now_at("bot-00", &req, bench.world.now).await.map_err(|e| format!("{e:?}"))?;
        ensure!(held == Some(hold), "a denied run is held until {held:?}, expected {hold}");

        for (step, &op) in ops.iter().enumerate() {
            trace.step = step;
            bench.world.apply(op);
            bench.publish();
            match op {
                Op::Tick { ms } => bench.tick(ms, trace).await?,
                Op::Ask { bot, force } => bench.ask(bot % count, force, trace).await?,
                Op::PauseOrResume { bot } => {
                    let id = format!("bot-{:02}", bot % count);
                    let enabled = bench.mgr.get_bot(&id).await.map_err(|e| format!("{e:?}"))?.spec.enabled;
                    let req = UpdateBotRequest { enabled: Some(!enabled), ..Default::default() };
                    bench.mgr.update_bot(&id, req).await.map_err(|e| format!("{e:?}"))?;
                }
                Op::Sync { .. } | Op::SwitchLogin { .. } => bench.mgr.notify_quota_updated(),
                _ => {}
            }
            if !matches!(op, Op::Tick { .. }) {
                bench.tick(3_000, trace).await?;
            }
        }
        // One signal has to be enough: later ticks see no newer sync and still take two more each.
        bench.world.heal();
        bench.publish();
        bench.mgr.notify_quota_updated();
        let is_held = |(spec, rt): &(BotSpec, BotRuntimeState)| spec.enabled && rt.deferred_until.is_some();
        let waiting = bench.mgr.snapshot_for_scheduler_at(bench.world.now).await.iter().filter(|b| is_held(b)).count();
        for _ in 0..waiting.div_ceil(2) + 1 {
            bench.tick(WINDOW_MS, trace).await?;
        }
        let left = bench.mgr.snapshot_for_scheduler_at(bench.world.now).await;
        let stuck = left.iter().enumerate().find(|(i, b)| i % 3 != 2 && is_held(b)).map(|(i, _)| i);
        ensure!(stuck.is_none(), "bot {stuck:?} is still held after {waiting} waited");
        Ok(())
    }

    #[test]
    fn the_real_scheduler_drains_bursts_two_per_ten_seconds() {
        let seen = fuzz("D4 BotManager bursts", 0xD4_0B07_5EED, 12, 6..=10, decode, |ops, trace| on_one_thread(run_bots(ops, trace)));
        seen.require(&[("held run started", 60), ("more held runs wait for their turn", 30)]);
    }

    mod known_gaps {
        use super::*;

        /// `src/bots/mod.rs` lets `bypass_gate` skip every denial except a paused bot and empty quota, so a forced
        /// run spends capacity the user has reserved.
        #[test]
        fn a_forced_run_ignores_the_protected_reserve() {
            on_one_thread(async {
                let mut bench = Bench::new(ProviderKind::Claude, 1);
                bench.world.heal();
                bench.world.reserve = 80.0;
                bench.publish();
                for force in [false, true] {
                    let req = RunNowRequest { bypass_schedule: force, bypass_gate: force, defer_until_reset: false };
                    let (outcome, _) = bench.mgr.run_now_at("bot-00", &req, bench.world.now).await.unwrap();
                    let started = matches!(outcome, DispatchRunOutcome::Started { .. });
                    assert_eq!((started, bench.new_runs().await.unwrap().len()), (false, 0), "force = {force}: reserve is enforced");
                    assert!(matches!(outcome, DispatchRunOutcome::Denied { ref gate } if gate.deny_reason == Some(crate::bots::GateDenyReason::BelowProtectedCapacity)));
                }
            });
        }

        /// A held run whose turn comes while its login is disabled is dropped, not held again.
        #[test]
        fn a_due_run_is_dropped_while_its_login_is_disabled() {
            on_one_thread(async {
                let (mut bench, mut trace) = (Bench::new(ProviderKind::Claude, 1), Trace::default());
                bench.world.accounts[0].enabled = false;
                bench.publish();
                bench.tick(6 * 60_000, &mut trace).await.unwrap();
                bench.world.heal();
                bench.publish();
                bench.mgr.notify_quota_updated();
                bench.tick(WINDOW_MS, &mut trace).await.unwrap();
                assert_eq!(bench.logged, 1, "the run survived until its login was enabled again");
            });
        }

        /// With both Antigravity pools empty, only Gemini's reset is considered, although the gate would admit the
        /// run as soon as the Claude pool is back.
        #[test]
        fn an_earlier_reset_of_the_other_antigravity_pool_is_overlooked() {
            let at = |minutes| Some(t0() + Duration::minutes(minutes));
            let windows = vec![
                window("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", 604_800, 0.0, at(7_200)),
                window("agy-0-1-gemini-session", "Gemini Session (5h)", 18_000, 90.0, at(200)),
                window("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", 604_800, 80.0, at(7_000)),
                window("agy-1-1-3p-session", "Claude (3P) Session (5h)", 18_000, 0.0, at(40)),
            ];
            let acc = AccountRecord { windows, last_synced_at: at(0), ..account("main", ProviderKind::Antigravity) };
            let store = PersistedStore { accounts: vec![acc], ..Default::default() };
            let next = earliest_quota_reset(&spec(0, ProviderKind::Antigravity, ""), &store, &crate::bots::gate::LocalLogins::new(), t0());
            assert_eq!(next, at(40), "the Claude pool's reset in 40 minutes");
        }
    }
}
