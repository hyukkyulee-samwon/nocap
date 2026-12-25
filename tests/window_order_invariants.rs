//! Exhaustive permutation, edge-case, and property-based invariant suite for quota window
//! display ordering, primary vs. scoped-secondary classification, weekly-only mode detection,
//! and end-to-end dashboard/routing projections.
//!
//! Offline, deterministic, synthetic fixtures only — never reads real user stores,
//! keychains, or live provider credentials.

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

mod window_order_invariants {
    use crate::advisor::build_dashboard_at;
    use crate::models::*;
    use crate::providers::new_account;
    use crate::routing::{resolve_model_quota_at, resolve_record_model_quota_at};
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    const FIVE_HOURS_SECS: u64 = 18_000;
    const SEVEN_DAYS_SECS: u64 = 604_800;

    fn fixture_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap()
    }

    fn win(
        id: &str,
        label: &str,
        remaining_percent: Option<f64>,
        window_seconds: Option<u64>,
        resets_at: Option<DateTime<Utc>>,
    ) -> QuotaWindow {
        let used_percent = remaining_percent
            .filter(|p| p.is_finite())
            .map(|r| (100.0 - r).clamp(0.0, 100.0));
        QuotaWindow {
            id: id.to_owned(),
            label: label.to_owned(),
            remaining_percent,
            used_percent,
            window_seconds,
            resets_at,
            extra_note: None,
        }
    }

    fn opt_f64_bits_eq(a: Option<f64>, b: Option<f64>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
            _ => false,
        }
    }

    fn window_structurally_eq(a: &QuotaWindow, b: &QuotaWindow) -> bool {
        a.id == b.id
            && a.label == b.label
            && opt_f64_bits_eq(a.remaining_percent, b.remaining_percent)
            && opt_f64_bits_eq(a.used_percent, b.used_percent)
            && a.window_seconds == b.window_seconds
            && a.resets_at == b.resets_at
            && a.extra_note == b.extra_note
    }

    fn windows_structurally_eq(a: &[QuotaWindow], b: &[QuotaWindow]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(lhs, rhs)| window_structurally_eq(lhs, rhs))
    }

    #[track_caller]
    fn assert_sort_is_idempotent(windows: &[QuotaWindow]) -> Vec<QuotaWindow> {
        let mut once = windows.to_vec();
        sort_windows_for_display(&mut once);
        let mut twice = once.clone();
        sort_windows_for_display(&mut twice);
        assert!(
            windows_structurally_eq(&once, &twice),
            "sort_windows_for_display must be idempotent:\n  once:  {:?}\n  twice: {:?}",
            once.iter().map(|w| (&w.id, &w.label)).collect::<Vec<_>>(),
            twice.iter().map(|w| (&w.id, &w.label)).collect::<Vec<_>>(),
        );
        once
    }

    /// Generates all `n!` index permutations of `0..n` deterministically via Heap's algorithm.
    fn all_index_permutations(n: usize) -> Vec<Vec<usize>> {
        let mut cur: Vec<usize> = (0..n).collect();
        let mut out = Vec::new();
        fn generate(k: usize, arr: &mut [usize], out: &mut Vec<Vec<usize>>) {
            if k <= 1 {
                out.push(arr.to_vec());
                return;
            }
            generate(k - 1, arr, out);
            for i in 0..(k - 1) {
                if k.is_multiple_of(2) {
                    arr.swap(i, k - 1);
                } else {
                    arr.swap(0, k - 1);
                }
                generate(k - 1, arr, out);
            }
        }
        if n == 0 {
            out.push(Vec::new());
        } else {
            generate(n, &mut cur, &mut out);
        }
        out
    }

    fn permute_windows(base: &[QuotaWindow], perm: &[usize]) -> Vec<QuotaWindow> {
        perm.iter().map(|&i| base[i].clone()).collect()
    }

    fn labels(windows: &[QuotaWindow]) -> Vec<&str> {
        windows.iter().map(|w| w.label.as_str()).collect()
    }

    fn ids(windows: &[QuotaWindow]) -> Vec<&str> {
        windows.iter().map(|w| w.id.as_str()).collect()
    }

    fn make_account(
        id: &str,
        provider: ProviderKind,
        source: AccountSource,
        plan: Option<&str>,
        windows: Vec<QuotaWindow>,
    ) -> AccountRecord {
        let mut acc = new_account(
            id.to_owned(),
            provider,
            source,
            format!("Synthetic {id}"),
            None,
            Some(AccountCredentials {
                access_token: Some(format!("synthetic-token-{id}")),
                refresh_token: Some(format!("synthetic-refresh-{id}")),
                external_account_id: Some(format!("ext-{id}")),
                ..Default::default()
            }),
        );
        acc.plan = plan.map(str::to_owned);
        acc.windows = windows;
        acc.last_synced_at = Some(fixture_now());
        acc
    }

    fn build_single_account_dashboard(acc: AccountRecord, lang: &str) -> DashboardResponse {
        build_dashboard_at(
            &PersistedStore {
                accounts: vec![acc],
                ..Default::default()
            },
            NewsSnapshot::default(),
            lang,
            fixture_now(),
        )
    }

    // ============================================================================
    // 1. Exhaustive Antigravity Permutations: Gemini (5h -> 7d) -> Claude 3P (5h -> 7d)
    // ============================================================================

    #[test]
    fn antigravity_dual_pool_all_24_permutations_across_three_id_schemes() {
        let now = fixture_now();
        let schemes: [Vec<QuotaWindow>; 3] = [
            // Standard summary group indices: group 0 = Gemini, group 1 = Claude (3P)
            vec![
                win("agy-0-0-gemini-session", "Gemini Session (5h)", Some(88.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
                win("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", Some(62.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(90))),
                win("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(95.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(3))),
                win("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(74.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(110))),
            ],
            // Reversed API group indices: group 0 = Claude (3P), group 1 = Gemini
            vec![
                win("agy-1-1-gemini-session", "Gemini Session (5h)", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1))),
                win("agy-1-0-gemini-weekly", "Gemini Weekly (7d)", Some(40.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(48))),
                win("agy-0-1-3p-session", "Claude (3P) Session (5h)", Some(100.0), Some(FIVE_HOURS_SECS), None),
                win("agy-0-0-3p-weekly", "Claude (3P) Weekly (7d)", Some(85.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
            ],
            // Non-`agy-*` label-driven IDs (cached/manual/online fixtures)
            vec![
                win("gemini-5h", "Gemini Session (5h)", Some(51.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(4))),
                win("gemini-weekly", "Gemini Weekly (7d)", Some(33.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(36))),
                win("3p-5h", "Claude (3P) Session (5h)", Some(79.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
                win("3p-weekly", "Claude (3P) Weekly (7d)", Some(91.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(140))),
            ],
        ];

        let perms = all_index_permutations(4);
        assert_eq!(perms.len(), 24);

        for (scheme_idx, canonical) in schemes.iter().enumerate() {
            for perm in &perms {
                let input = permute_windows(canonical, perm);
                let sorted = assert_sort_is_idempotent(&input);
                assert_eq!(
                    labels(&sorted),
                    vec![
                        "Gemini Session (5h)",
                        "Gemini Weekly (7d)",
                        "Claude (3P) Session (5h)",
                        "Claude (3P) Weekly (7d)",
                    ],
                    "scheme {scheme_idx}, perm {perm:?} failed canonical Antigravity ordering",
                );
            }
        }
    }

    #[test]
    fn antigravity_six_window_multi_family_all_720_permutations() {
        let now = fixture_now();
        let base = vec![
            win("agy-0-0-gemini-session", "Gemini Session (5h)", Some(92.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
            win("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", Some(71.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(84))),
            win("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(64.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1))),
            win("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(55.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(72))),
            win("agy-2-0-gpt-oss-session", "GPT-OSS Session (5h)", Some(100.0), Some(FIVE_HOURS_SECS), None),
            win("agy-2-1-gpt-oss-weekly", "GPT-OSS Weekly (7d)", Some(90.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(100))),
        ];

        let perms = all_index_permutations(6);
        assert_eq!(perms.len(), 720);

        for perm in &perms {
            let input = permute_windows(&base, perm);
            let first_3p_pos = perm.iter().position(|&i| i == 2 || i == 3).unwrap();
            let first_oss_pos = perm.iter().position(|&i| i == 4 || i == 5).unwrap();

            let sorted = assert_sort_is_idempotent(&input);
            let got = labels(&sorted);

            assert_eq!(got[0], "Gemini Session (5h)", "perm {perm:?}");
            assert_eq!(got[1], "Gemini Weekly (7d)", "perm {perm:?}");

            if first_3p_pos < first_oss_pos {
                assert_eq!(
                    &got[2..6],
                    &[
                        "Claude (3P) Session (5h)",
                        "Claude (3P) Weekly (7d)",
                        "GPT-OSS Session (5h)",
                        "GPT-OSS Weekly (7d)",
                    ],
                    "perm {perm:?}",
                );
            } else {
                assert_eq!(
                    &got[2..6],
                    &[
                        "GPT-OSS Session (5h)",
                        "GPT-OSS Weekly (7d)",
                        "Claude (3P) Session (5h)",
                        "Claude (3P) Weekly (7d)",
                    ],
                    "perm {perm:?}",
                );
            }
        }
    }

    #[test]
    fn antigravity_model_buckets_without_window_length_preserve_provider_order() {
        let buckets = vec![
            win("agy-m-0", "gemini-3-pro", Some(80.0), None, None),
            win("agy-m-1", "claude-opus-5-6", Some(70.0), None, None),
            win("agy-m-2", "gemini-3-flash", Some(90.0), None, None),
            win("agy-m-3", "claude-sonnet-5-6", Some(85.0), None, None),
        ];
        for perm in all_index_permutations(4) {
            let input = permute_windows(&buckets, &perm);
            let expected = ids(&input).into_iter().map(str::to_owned).collect::<Vec<_>>();
            let sorted = assert_sort_is_idempotent(&input);
            assert_eq!(
                sorted.iter().map(|w| w.id.clone()).collect::<Vec<_>>(),
                expected,
            );
        }
    }

    // ============================================================================
    // 2. Exhaustive Codex + Codex Spark Isolation Permutations (24x2 + 720 = 768)
    // ============================================================================

    #[test]
    fn codex_primary_and_spark_all_24_permutations_including_swapped_primary_secondary_ids() {
        let now = fixture_now();
        let variants: [Vec<QuotaWindow>; 2] = [
            // Typical Plus/Pro: primary_window = 5h, secondary_window = 7d
            vec![
                win("codex-primary", "Session (5h)", Some(75.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(3))),
                win("codex-secondary", "Weekly (7d)", Some(52.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(110))),
                win("codex-add-0-p", "Codex Spark Session", Some(100.0), Some(FIVE_HOURS_SECS), Some(now + Duration::minutes(15))),
                win("codex-add-0-s", "Codex Spark Weekly", Some(0.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(12))),
            ],
            // Inverted API slot assignment: codex-primary = 604_800s ("Weekly"), codex-secondary = 18_000s ("Session (5h)")
            vec![
                win("codex-secondary", "Session (5h)", Some(15.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(4))),
                win("codex-primary", "Weekly", Some(88.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(96))),
                win("codex-add-0-p", "Codex Spark Session", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::minutes(5))),
                win("codex-add-0-s", "Codex Spark Weekly", Some(100.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(5))),
            ],
        ];

        let perms = all_index_permutations(4);
        assert_eq!(perms.len(), 24);

        for (v_idx, canonical) in variants.iter().enumerate() {
            let expected_labels = labels(canonical);
            for perm in &perms {
                let input = permute_windows(canonical, perm);
                let sorted = assert_sort_is_idempotent(&input);
                assert_eq!(
                    labels(&sorted),
                    expected_labels,
                    "variant {v_idx}, perm {perm:?}: Codex Spark must never jump above primary Weekly",
                );
            }
        }
    }

    #[test]
    fn codex_multi_spark_families_all_720_permutations_never_jump_above_primary_weekly() {
        let now = fixture_now();
        // Deliberately give Spark windows earlier resets and extreme 0%/100% quotas to verify
        // neither reset urgency nor remaining_percent ever lifts Spark above primary Weekly (7d).
        let base = vec![
            win("codex-primary", "Session (5h)", Some(60.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(4))),
            win("codex-secondary", "Weekly (7d)", Some(99.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(160))),
            win("codex-add-0-p", "Codex Spark Session", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::minutes(3))),
            win("codex-add-0-s", "Codex Spark Weekly", Some(2.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::minutes(10))),
            win("spark-53-5h", "GPT-5.3-Codex-Spark Session (5h)", Some(100.0), Some(FIVE_HOURS_SECS), None),
            win("spark-53-7d", "GPT-5.3-Codex-Spark Weekly (7d)", Some(100.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(1))),
        ];

        let perms = all_index_permutations(6);
        assert_eq!(perms.len(), 720);

        for perm in &perms {
            let input = permute_windows(&base, perm);
            let first_add0 = perm.iter().position(|&i| i == 2 || i == 3).unwrap();
            let first_sp53 = perm.iter().position(|&i| i == 4 || i == 5).unwrap();

            let sorted = assert_sort_is_idempotent(&input);
            let got = labels(&sorted);

            assert_eq!(got[0], "Session (5h)", "perm {perm:?}");
            assert_eq!(got[1], "Weekly (7d)", "perm {perm:?}");
            assert!(
                sorted[2..].iter().all(is_scoped_secondary_window),
                "perm {perm:?}: all Spark windows must stay isolated after index 1",
            );

            if first_add0 < first_sp53 {
                assert_eq!(
                    &got[2..6],
                    &[
                        "Codex Spark Session",
                        "Codex Spark Weekly",
                        "GPT-5.3-Codex-Spark Session (5h)",
                        "GPT-5.3-Codex-Spark Weekly (7d)",
                    ],
                    "perm {perm:?}",
                );
            } else {
                assert_eq!(
                    &got[2..6],
                    &[
                        "GPT-5.3-Codex-Spark Session (5h)",
                        "GPT-5.3-Codex-Spark Weekly (7d)",
                        "Codex Spark Session",
                        "Codex Spark Weekly",
                    ],
                    "perm {perm:?}",
                );
            }
        }
    }

    #[test]
    fn every_codex_720_permutation_produces_identical_advisor_score_and_recommendation() {
        let now = fixture_now();
        let base = vec![
            win("codex-primary", "Session (5h)", Some(78.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(3))),
            win("codex-secondary", "Weekly (7d)", Some(58.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(60))),
            win("codex-add-0-p", "Codex Spark Session", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1))),
            win("codex-add-0-s", "Codex Spark Weekly", Some(0.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(20))),
            win("spark-53-5h", "GPT-5.3-Codex-Spark Session (5h)", Some(100.0), Some(FIVE_HOURS_SECS), None),
            win("spark-53-7d", "GPT-5.3-Codex-Spark Weekly (7d)", Some(100.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(80))),
        ];
        let accounts: Vec<AccountRecord> = all_index_permutations(6)
            .into_iter()
            .enumerate()
            .map(|(i, perm)| {
                make_account(
                    &format!("cdx-{i}"),
                    ProviderKind::Codex,
                    AccountSource::OAuth,
                    Some("pro"),
                    permute_windows(&base, &perm),
                )
            })
            .collect();

        let dash = build_dashboard_at(
            &PersistedStore {
                accounts,
                ..Default::default()
            },
            NewsSnapshot::default(),
            "en",
            now,
        );
        assert_eq!(dash.accounts.len(), 720);
        assert_eq!(dash.recommendations.len(), 720);
        let ref_rec = &dash.recommendations[0];
        for rec in &dash.recommendations {
            assert_eq!((rec.session_remaining, rec.weekly_remaining), (Some(78.0), Some(58.0)));
            assert_eq!((rec.score, &rec.headline, &rec.reasons), (ref_rec.score, &ref_rec.headline, &ref_rec.reasons));
        }
        for acc in &dash.accounts {
            assert_eq!(&labels(&acc.windows)[..2], &["Session (5h)", "Weekly (7d)"]);
        }
    }

    // ============================================================================
    // 3. Exhaustive Claude 1P & 7! = 5,040 Multi-Secondary-Family Permutations
    // ============================================================================

    #[test]
    fn claude_scoped_weeklies_and_extra_usage_all_720_permutations() {
        let now = fixture_now();
        let base = vec![
            win("five_hour", "Session (5h)", Some(44.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
            win("seven_day", "Weekly (7d)", Some(68.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(95))),
            win("seven_day_opus", "Opus Weekly", Some(30.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(95))),
            win("seven_day_sonnet", "Sonnet Weekly", Some(85.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(95))),
            win("claude-fable-weekly", "Fable Weekly", Some(12.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(95))),
            win("claude-extra-usage", "Extra Usage ($18.50 left)", Some(74.0), None, None),
        ];

        let perms = all_index_permutations(6);
        assert_eq!(perms.len(), 720);

        for perm in &perms {
            let input = permute_windows(&base, perm);
            let expected_scoped: Vec<&str> = perm
                .iter()
                .copied()
                .filter(|&i| matches!(i, 2..=4))
                .map(|i| base[i].label.as_str())
                .collect();

            let sorted = assert_sort_is_idempotent(&input);
            let got = labels(&sorted);

            assert_eq!(got[0], "Session (5h)", "perm {perm:?}");
            assert_eq!(got[1], "Weekly (7d)", "perm {perm:?}");
            assert_eq!(&got[2..5], expected_scoped.as_slice(), "perm {perm:?}");
            assert_eq!(got[5], "Extra Usage ($18.50 left)", "perm {perm:?}");
        }
    }

    #[test]
    fn three_secondary_pairs_plus_extra_usage_stay_grouped_in_all_5040_permutations() {
        let base = vec![
            win("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(80.0), Some(FIVE_HOURS_SECS), None),
            win("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(70.0), Some(SEVEN_DAYS_SECS), None),
            win("sonnet-5h", "Sonnet Session (5h)", Some(60.0), Some(FIVE_HOURS_SECS), None),
            win("seven_day_sonnet", "Sonnet Weekly", Some(50.0), Some(SEVEN_DAYS_SECS), None),
            win("codex-add-0-p", "Codex Spark Session", Some(90.0), Some(FIVE_HOURS_SECS), None),
            win("codex-add-0-s", "Codex Spark Weekly", Some(85.0), Some(SEVEN_DAYS_SECS), None),
            win("claude-extra-usage", "Extra Usage ($12.00 left)", Some(75.0), None, None),
        ];

        let perms = all_index_permutations(7);
        assert_eq!(perms.len(), 5_040);
        let mut family_orders: BTreeMap<[String; 3], usize> = BTreeMap::new();

        for perm in &perms {
            let input = permute_windows(&base, perm);
            let sorted = assert_sort_is_idempotent(&input);
            assert_eq!(sorted[6].id, "claude-extra-usage");
            for (short_id, long_id) in [
                ("agy-1-0-3p-session", "agy-1-1-3p-weekly"),
                ("sonnet-5h", "seven_day_sonnet"),
                ("codex-add-0-p", "codex-add-0-s"),
            ] {
                let s_pos = sorted.iter().position(|w| w.id == short_id).unwrap();
                let l_pos = sorted.iter().position(|w| w.id == long_id).unwrap();
                assert_eq!(s_pos + 1, l_pos, "{short_id} must sit immediately before {long_id}");
            }
            let fam_heads = [sorted[0].id.clone(), sorted[2].id.clone(), sorted[4].id.clone()];
            *family_orders.entry(fam_heads).or_insert(0) += 1;
        }
        // Symmetry check: 3! = 6 distinct family orders, each appearing in exactly 5040 / 6 = 840 permutations.
        assert_eq!(family_orders.len(), 6);
        assert!(family_orders.values().all(|&count| count == 840));
    }

    // ============================================================================
    // 4. Weekly-Only Accounts & Spark / Scoped Secondary Isolation
    // ============================================================================

    #[test]
    fn weekly_only_codex_with_spark_5h_and_7d_keeps_weekly_only_mode_and_primary_weekly_first() {
        let now = fixture_now();
        let base = vec![
            win("codex-primary", "Weekly", Some(82.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(72))),
            win("codex-add-0-p", "Codex Spark Session", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1))),
            win("codex-add-0-s", "Codex Spark Weekly", Some(0.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(48))),
        ];

        for perm in all_index_permutations(3) {
            let permuted = permute_windows(&base, &perm);
            let sorted = assert_sort_is_idempotent(&permuted);
            assert_eq!(
                labels(&sorted),
                vec!["Weekly", "Codex Spark Session", "Codex Spark Weekly"],
                "Spark Session (5h) must never precede Weekly on a weekly-only Codex account (perm {perm:?})",
            );

            for (source, plan) in [
                (AccountSource::OAuth, Some("pro")),
                (AccountSource::OAuth, Some("promax")),
                (AccountSource::LocalAuto, Some("Pro Max")),
                (AccountSource::Manual, Some("Pro Max")),
                (AccountSource::Manual, Some("Codex Pro $200")),
            ] {
                let acc = make_account("cdx-wo", ProviderKind::Codex, source, plan, permuted.clone());
                assert_eq!(acc.session_5h_mode(), Session5hMode::WeeklyOnly, "{source:?} {plan:?}");
                assert!(acc.is_weekly_only(), "{source:?} {plan:?}");

                // Default routing ignores depleted Spark windows; explicit Spark query hits Spark pool.
                let default_q = resolve_record_model_quota_at(&acc, None, now);
                assert_eq!((default_q.remaining_pct, default_q.depleted), (Some(82.0), false));
                let gpt_q = resolve_record_model_quota_at(&acc, Some("gpt-5.4"), now);
                assert_eq!((gpt_q.remaining_pct, gpt_q.depleted), (Some(82.0), false));
                let spark_q = resolve_record_model_quota_at(&acc, Some("gpt-5.3-codex-spark"), now);
                assert_eq!((spark_q.remaining_pct, spark_q.depleted), (Some(0.0), true));

                let dash = build_single_account_dashboard(acc, "en");
                assert_eq!(dash.accounts.len(), 1);
                assert_eq!(
                    labels(&dash.accounts[0].windows),
                    vec!["Weekly", "Codex Spark Session", "Codex Spark Weekly"],
                );
                assert_eq!(dash.accounts[0].session_5h_mode, Some(Session5hMode::WeeklyOnly));
                assert_eq!(dash.recommendations.len(), 1, "0% Spark must not hide usable 82% Weekly Codex account");
                assert_eq!(dash.recommendations[0].session_remaining, None);
                assert_eq!(dash.recommendations[0].weekly_remaining, Some(82.0));
            }
        }
    }

    #[test]
    fn weekly_only_claude_ultra_and_200_tier_strips_stale_5h_and_orders_scoped_weeklies() {
        let now = fixture_now();
        let scoped_set = vec![
            win("seven_day", "Weekly (7d)", Some(91.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
            win("seven_day_opus", "Opus Weekly", Some(50.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
            win("seven_day_sonnet", "Sonnet Weekly", Some(96.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
            win("claude-extra-usage", "Extra Usage ($40.00 left)", Some(80.0), None, None),
        ];

        for perm in all_index_permutations(4) {
            let input = permute_windows(&scoped_set, &perm);
            let sorted = assert_sort_is_idempotent(&input);
            assert_eq!(sorted[0].label, "Weekly (7d)");
            assert_eq!(sorted[3].label, "Extra Usage ($40.00 left)");
        }

        // Explicit Ultra drops stale `manual-session` in dashboard projection while preserving scoped windows.
        let mut ultra = make_account(
            "cld-ultra",
            ProviderKind::Claude,
            AccountSource::Manual,
            Some("Claude Ultra"),
            vec![
                win("claude-extra-usage", "Extra Usage ($40.00 left)", Some(80.0), None, None),
                win("seven_day_sonnet", "Sonnet Weekly", Some(96.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
                win("manual-session", "Session (5h)", Some(15.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
                win("seven_day", "Weekly (7d)", Some(91.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
            ],
        );
        assert_eq!(ultra.session_5h_mode(), Session5hMode::WeeklyOnly);
        assert!(ultra.is_weekly_only());
        let dash = build_single_account_dashboard(ultra.clone(), "ko");
        assert_eq!(
            labels(&dash.accounts[0].windows),
            vec!["Weekly (7d)", "Sonnet Weekly", "Extra Usage ($40.00 left)"],
        );
        assert_eq!(dash.recommendations[0].session_remaining, None);
        assert_eq!(dash.recommendations[0].weekly_remaining, Some(91.0));

        // KRW 290,000 (~$200) without explicit plan string and no provider 5h window resolves to WeeklyOnly.
        ultra.source = AccountSource::OAuth;
        ultra.plan = None;
        ultra.billing.monthly_cost = Some(290_000.0);
        ultra.billing.currency = Some("KRW".to_owned());
        ultra.windows.retain(|w| w.id != "manual-session");
        assert_eq!(ultra.session_5h_mode(), Session5hMode::WeeklyOnly);
    }

    #[test]
    fn antigravity_weekly_only_and_3p_only_subsets_preserve_canonical_order() {
        let now = fixture_now();
        // Dual weekly-only (no 5h buckets emitted): Antigravity reports Capped once any primary window exists
        let mut dual_weekly = vec![
            win("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", Some(88.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(80))),
            win("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", Some(66.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(60))),
        ];
        let acc = make_account("agy-wk", ProviderKind::Antigravity, AccountSource::OAuth, Some("AI Ultra"), dual_weekly.clone());
        assert_eq!(acc.session_5h_mode(), Session5hMode::Capped);
        sort_windows_for_display(&mut dual_weekly);
        assert_eq!(labels(&dual_weekly), vec!["Gemini Weekly (7d)", "Claude (3P) Weekly (7d)"]);

        // 3P-only account (Gemini buckets disabled): still orders 3P Session (5h) -> 3P Weekly (7d)
        let only_3p = vec![
            win("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(72.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(70))),
            win("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(90.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(3))),
        ];
        let sorted_3p = assert_sort_is_idempotent(&only_3p);
        assert_eq!(labels(&sorted_3p), vec!["Claude (3P) Session (5h)", "Claude (3P) Weekly (7d)"]);
    }

    // ============================================================================
    // 5. Public Window Classifier & Pool Failover / Routing Invariants
    // ============================================================================

    #[test]
    fn public_window_classification_predicates_enforce_primary_vs_secondary_boundaries() {
        type WindowCase = (&'static str, &'static str, Option<u64>, bool, bool, bool, bool);
        let cases: &[WindowCase] = &[
            // (id, label, secs, scoped_secondary, primary_5h, provider_5h, aggregate_weekly)
            ("five_hour", "Session (5h)", Some(FIVE_HOURS_SECS), false, true, true, false),
            ("manual-session", "Session (5h)", Some(FIVE_HOURS_SECS), false, true, false, false),
            ("seven_day", "Weekly (7d)", Some(SEVEN_DAYS_SECS), false, false, false, true),
            ("codex-primary", "Session (5h)", Some(FIVE_HOURS_SECS), false, true, true, false),
            ("codex-secondary", "Weekly (7d)", Some(SEVEN_DAYS_SECS), false, false, false, true),
            ("codex-primary", "Weekly", Some(SEVEN_DAYS_SECS), false, false, false, true),
            // Codex Spark variants are ALWAYS scoped secondary — never primary 5h or aggregate weekly
            ("codex-add-0-p", "Codex Spark Session", Some(FIVE_HOURS_SECS), true, false, false, false),
            ("codex-add-0-s", "Codex Spark Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("spark-5h", "GPT-5.3-Codex-Spark (5h)", Some(FIVE_HOURS_SECS), true, false, false, false),
            ("spark-7d", "GPT-5.3-Codex-Spark (7d)", Some(SEVEN_DAYS_SECS), true, false, false, false),
            // Claude scoped model / app windows are ALWAYS scoped secondary
            ("seven_day_opus", "Opus Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("seven_day_sonnet", "Sonnet Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("seven_day_overage_included", "Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("claude-fable-weekly", "Fable Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("seven_day_oauth_apps", "Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("custom-oauth", "OAuth Apps Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            ("seven_day_cowork", "Cowork Weekly", Some(SEVEN_DAYS_SECS), true, false, false, false),
            // Antigravity Gemini & Claude (3P): "3p" stays OUT of is_scoped_secondary_window so Start 5h
            // and 3P-only pool fallback remain operable, while sort_windows_for_display groups 3P after Gemini.
            ("agy-0-0-gemini-session", "Gemini Session (5h)", Some(FIVE_HOURS_SECS), false, true, true, false),
            ("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", Some(SEVEN_DAYS_SECS), false, false, false, true),
            ("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(FIVE_HOURS_SECS), false, true, true, false),
            ("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(SEVEN_DAYS_SECS), false, false, false, true),
        ];

        for &(id, label, secs, exp_scoped, exp_p5h, exp_prov5h, exp_wk) in cases {
            let w = win(id, label, Some(50.0), secs, None);
            assert_eq!(is_scoped_secondary_window(&w), exp_scoped, "scoped({id}, {label})");
            assert_eq!(is_primary_5h_window(&w), exp_p5h, "primary_5h({id}, {label})");
            assert_eq!(is_provider_5h_window(&w), exp_prov5h, "provider_5h({id}, {label})");
            assert_eq!(is_aggregate_weekly_window(&w), exp_wk, "agg_weekly({id}, {label})");
        }
    }

    #[test]
    fn dashboard_and_routing_isolate_depleted_pool_without_altering_display_window_order() {
        let now = fixture_now();
        // Antigravity with Gemini 5h at 0% (depleted) and Claude (3P) at 80%/75%, stored completely reversed.
        let agy = make_account(
            "agy-dual",
            ProviderKind::Antigravity,
            AccountSource::OAuth,
            Some("Google AI Ultra"),
            vec![
                win("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(75.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(90))),
                win("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", Some(60.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(50))),
                win("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(80.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(3))),
                win("agy-0-0-gemini-session", "Gemini Session (5h)", Some(0.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(2))),
            ],
        );
        let dash = build_single_account_dashboard(agy, "ko");
        let pub_acc = &dash.accounts[0];

        assert_eq!(
            labels(&pub_acc.windows),
            vec![
                "Gemini Session (5h)",
                "Gemini Weekly (7d)",
                "Claude (3P) Session (5h)",
                "Claude (3P) Weekly (7d)",
            ],
        );
        assert_eq!(dash.recommendations.len(), 1);
        assert_eq!(dash.recommendations[0].session_remaining, Some(80.0));
        assert_eq!(dash.recommendations[0].weekly_remaining, Some(75.0));

        let any_pool = resolve_model_quota_at(pub_acc, None, now);
        assert_eq!((any_pool.pool_label.as_deref(), any_pool.remaining_pct, any_pool.depleted), (Some("Claude"), Some(75.0), false));
        let gemini_pool = resolve_model_quota_at(pub_acc, Some("gemini-3-pro"), now);
        assert_eq!((gemini_pool.pool_label.as_deref(), gemini_pool.remaining_pct, gemini_pool.depleted), (Some("Gemini"), Some(0.0), true));
        let claude_pool = resolve_model_quota_at(pub_acc, Some("claude-opus-5-6"), now);
        assert_eq!((claude_pool.pool_label.as_deref(), claude_pool.remaining_pct, claude_pool.depleted), (Some("Claude"), Some(75.0), false));

        // Conversely, on Codex: primary Weekly at 0% with Spark at 100% MUST report default Codex depleted!
        let cdx_depleted = make_account(
            "cdx-empty",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("plus"),
            vec![
                win("codex-add-0-p", "Codex Spark Session", Some(100.0), Some(FIVE_HOURS_SECS), None),
                win("codex-add-0-s", "Codex Spark Weekly", Some(100.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(120))),
                win("codex-secondary", "Weekly (7d)", Some(0.0), Some(SEVEN_DAYS_SECS), Some(now + Duration::hours(40))),
                win("codex-primary", "Session (5h)", Some(90.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(4))),
            ],
        );
        let cdx_dash = build_single_account_dashboard(cdx_depleted, "en");
        let cdx_pub = &cdx_dash.accounts[0];
        assert_eq!(
            labels(&cdx_pub.windows),
            vec!["Session (5h)", "Weekly (7d)", "Codex Spark Session", "Codex Spark Weekly"],
        );
        assert!(
            cdx_dash.recommendations.is_empty(),
            "100% Codex Spark must never rescue a Codex account whose primary Weekly (7d) is 0%",
        );
        let cdx_default_q = resolve_model_quota_at(cdx_pub, None, now);
        assert!(cdx_default_q.depleted && cdx_default_q.remaining_pct == Some(0.0));
        let cdx_spark_q = resolve_model_quota_at(cdx_pub, Some("codex-spark"), now);
        assert!(!cdx_spark_q.depleted && cdx_spark_q.remaining_pct == Some(100.0));
    }

    // ============================================================================
    // 6. Malformed Labels, Boundary Seconds, Extreme Floats, and Tie-Break Stability
    // ============================================================================

    #[test]
    fn cadence_boundary_seconds_order_monotonically_across_all_24_permutations() {
        let family_windows = vec![
            win("codex-add-0-r0", "Codex Spark", Some(50.0), Some(21_600), None),
            win("codex-add-0-r1", "Codex Spark", Some(50.0), Some(21_601), None),
            win("codex-add-0-r2", "Codex Spark", Some(50.0), Some(86_400), None),
            win("codex-add-0-r3", "Codex Spark", Some(50.0), None, None),
        ];

        for perm in all_index_permutations(4) {
            let input = permute_windows(&family_windows, &perm);
            let sorted = assert_sort_is_idempotent(&input);
            assert_eq!(
                ids(&sorted),
                vec!["codex-add-0-r0", "codex-add-0-r1", "codex-add-0-r2", "codex-add-0-r3"],
                "cadence boundary ranks failed for perm {perm:?}",
            );
        }

        // Explicit `window_seconds` overrides contradicting text in `label` for cadence ranking.
        let contradicting = vec![
            win("codex-add-0-long", "Codex Spark Session", Some(50.0), Some(SEVEN_DAYS_SECS), None),
            win("codex-add-0-short", "Codex Spark Weekly", Some(50.0), Some(FIVE_HOURS_SECS), None),
        ];
        let sorted = assert_sort_is_idempotent(&contradicting);
        assert_eq!(ids(&sorted), vec!["codex-add-0-short", "codex-add-0-long"]);
    }

    #[test]
    fn tie_break_stability_preserves_original_relative_order_within_every_tier_and_cadence() {
        let input = vec![
            win("extra-a", "Extra Usage ($5.00 left)", Some(25.0), None, None),
            win("spark-7d-a", "Codex Spark Weekly", Some(10.0), Some(SEVEN_DAYS_SECS), None),
            win("prim-7d-a", "Weekly (7d)", Some(30.0), Some(SEVEN_DAYS_SECS), None),
            win("prim-5h-a", "Session (5h)", Some(80.0), Some(FIVE_HOURS_SECS), None),
            win("spark-7d-b", "Codex Spark Weekly (7d)", Some(90.0), Some(SEVEN_DAYS_SECS), None),
            win("prim-5h-b", "Gemini Session (5h)", Some(20.0), Some(FIVE_HOURS_SECS), None),
            win("extra-b", "Extra Usage ($10.00 left)", Some(50.0), None, None),
            win("prim-7d-b", "Gemini Weekly (7d)", Some(60.0), Some(SEVEN_DAYS_SECS), None),
            win("spark-5h-a", "Codex Spark Session (5h)", Some(40.0), Some(FIVE_HOURS_SECS), None),
            win("spark-5h-b", "Codex Spark Session", Some(70.0), Some(FIVE_HOURS_SECS), None),
        ];

        let sorted = assert_sort_is_idempotent(&input);
        assert_eq!(
            ids(&sorted),
            vec![
                "prim-5h-a",
                "prim-5h-b",
                "prim-7d-a",
                "prim-7d-b",
                "spark-5h-a",
                "spark-5h-b",
                "spark-7d-a",
                "spark-7d-b",
                "extra-a",
                "extra-b",
            ],
        );
    }

    #[test]
    fn malformed_empty_case_variant_unicode_and_nan_windows_never_panic_and_keep_invariants() {
        let now = fixture_now();
        let mut empty: Vec<QuotaWindow> = Vec::new();
        sort_windows_for_display(&mut empty);
        assert!(empty.is_empty());

        let single = vec![win("", "", None, None, None)];
        assert_eq!(assert_sort_is_idempotent(&single).len(), 1);

        let gnarly = vec![
            win("CLAUDE-EXTRA-USAGE", "eXtRa uSaGe", Some(f64::NAN), None, None),
            win("", "", None, None, None),
            win("   ", " · - _ : / ", Some(f64::INFINITY), None, None),
            win("agy-m-0", "주간 커스텀 버킷 🔥", Some(-45.0), None, Some(now - Duration::minutes(5))),
            win("c3p-wk", "cLaUdE (3P) wEeKlY (7D)", Some(150.0), Some(SEVEN_DAYS_SECS), None),
            win("gem-wk", "gEmInI wEeKlY (7D)", Some(55.0), Some(SEVEN_DAYS_SECS), None),
            win("c3p-5h", "CLAUDE (3P) SESSION (5H)", Some(f64::NEG_INFINITY), Some(0), None),
            win("gem-5h", "gEmInI sEsSiOn (5H)", Some(95.0), None, None),
        ];

        let sorted = assert_sort_is_idempotent(&gnarly);
        assert_eq!(
            ids(&sorted),
            vec![
                "gem-5h",
                "gem-wk",
                "",
                "   ",
                "agy-m-0",
                "c3p-5h",
                "c3p-wk",
                "CLAUDE-EXTRA-USAGE",
            ],
        );

        let mut nan_w = win("nan", "Session (5h)", Some(f64::NAN), Some(FIVE_HOURS_SECS), None);
        nan_w.used_percent = Some(35.0);
        assert_eq!(nan_w.effective_remaining_pct_at(now), Some(65.0));

        let over_w = win("over", "Session (5h)", Some(180.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1)));
        assert_eq!(over_w.effective_remaining_pct_at(now), Some(100.0));
        let under_w = win("under", "Session (5h)", Some(-12.0), Some(FIVE_HOURS_SECS), Some(now + Duration::hours(1)));
        assert_eq!(under_w.effective_remaining_pct_at(now), Some(0.0));

        let elapsed_w = win("elapsed", "Session (5h)", Some(0.0), Some(FIVE_HOURS_SECS), Some(now));
        assert!(elapsed_w.is_elapsed_at(now));
        assert_eq!(elapsed_w.effective_remaining_pct_at(now), Some(100.0));
    }

    // ============================================================================
    // 7. Property-Based Fuzzing (512 Proptest Cases, Zero Filesystem Persistence)
    // ============================================================================

    fn is_extra_usage_spec(w: &QuotaWindow) -> bool {
        w.id.eq_ignore_ascii_case("claude-extra-usage")
            || w.label.to_ascii_lowercase().contains("extra usage")
    }

    fn is_secondary_spec(w: &QuotaWindow) -> bool {
        let id = w.id.to_ascii_lowercase();
        let lbl = w.label.to_ascii_lowercase();
        is_scoped_secondary_window(w)
            || ["claude", "3p", "opus", "sonnet", "haiku", "fable", "gpt-oss"]
                .iter()
                .any(|t| id.contains(t) || lbl.contains(t))
            || id.contains("codex-add-")
            || ((id.starts_with("agy-1-") || id.starts_with("agy-2-"))
                && !id.contains("gemini")
                && !lbl.contains("gemini"))
    }

    fn spec_tier(w: &QuotaWindow) -> u8 {
        if is_extra_usage_spec(w) {
            2
        } else if !is_secondary_spec(w) && (is_primary_5h_window(w) || is_aggregate_weekly_window(w)) {
            0
        } else {
            1
        }
    }

    fn spec_cadence(w: &QuotaWindow) -> u8 {
        match w.window_seconds {
            Some(s) if s <= 21_600 => 0,
            Some(s) if s >= 86_400 => 2,
            Some(_) => 1,
            None => {
                let id = w.id.to_ascii_lowercase();
                let lbl = w.label.to_ascii_lowercase();
                if id == "five_hour" || lbl.contains("5h") || lbl.contains("session") {
                    0
                } else if id == "seven_day" || lbl.contains("weekly") || lbl.contains("7d") {
                    2
                } else {
                    3
                }
            }
        }
    }

    fn arb_quota_window(index_salt: usize) -> impl Strategy<Value = QuotaWindow> {
        let template = prop_oneof![
            Just(("five_hour", "Session (5h)", Some(FIVE_HOURS_SECS))),
            Just(("seven_day", "Weekly (7d)", Some(SEVEN_DAYS_SECS))),
            Just(("agy-0-0-gemini-session", "Gemini Session (5h)", Some(FIVE_HOURS_SECS))),
            Just(("agy-0-1-gemini-weekly", "Gemini Weekly (7d)", Some(SEVEN_DAYS_SECS))),
            Just(("agy-1-0-3p-session", "Claude (3P) Session (5h)", Some(FIVE_HOURS_SECS))),
            Just(("agy-1-1-3p-weekly", "Claude (3P) Weekly (7d)", Some(SEVEN_DAYS_SECS))),
            Just(("codex-primary", "Session (5h)", Some(FIVE_HOURS_SECS))),
            Just(("codex-secondary", "Weekly (7d)", Some(SEVEN_DAYS_SECS))),
            Just(("codex-add-0-p", "Codex Spark Session", Some(FIVE_HOURS_SECS))),
            Just(("codex-add-0-s", "Codex Spark Weekly", Some(SEVEN_DAYS_SECS))),
            Just(("spark-model-5h", "GPT-5.3-Codex-Spark Session (5h)", Some(FIVE_HOURS_SECS))),
            Just(("spark-model-7d", "GPT-5.3-Codex-Spark Weekly (7d)", Some(SEVEN_DAYS_SECS))),
            Just(("seven_day_opus", "Opus Weekly", Some(SEVEN_DAYS_SECS))),
            Just(("seven_day_sonnet", "Sonnet Weekly", Some(SEVEN_DAYS_SECS))),
            Just(("claude-fable-weekly", "Fable Weekly", Some(SEVEN_DAYS_SECS))),
            Just(("seven_day_oauth_apps", "OAuth Apps Weekly", Some(SEVEN_DAYS_SECS))),
            Just(("agy-m-bucket", "model-bucket-raw", None)),
            Just(("mid-cadence", "Custom Mid Window", Some(43_200))),
            Just(("claude-extra-usage", "Extra Usage ($9.00 left)", None)),
            Just(("", "", None)),
        ];
        let pct = prop_oneof![
            Just(None),
            Just(Some(0.0)),
            Just(Some(100.0)),
            Just(Some(f64::NAN)),
            (-20.0f64..130.0f64).prop_map(Some),
        ];
        let reset_offset = prop_oneof![Just(None), (-120i64..240i64).prop_map(Some)];

        (template, pct, reset_offset).prop_map(move |((base_id, label, secs), rem, off)| {
            let mut w = win(
                base_id,
                label,
                rem,
                secs,
                off.map(|h| fixture_now() + Duration::hours(h)),
            );
            w.extra_note = Some(format!("pos:{index_salt}"));
            w
        })
    }

    fn arb_window_vec() -> impl Strategy<Value = Vec<QuotaWindow>> {
        (0usize..=14).prop_flat_map(|len| {
            let strats: Vec<_> = (0..len).map(arb_quota_window).collect();
            strats
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn proptest_window_ordering_idempotence_tier_isolation_and_stability(windows in arb_window_vec()) {
            let sorted = assert_sort_is_idempotent(&windows);

            // 1. Exact multiset preservation via unique `pos:{i}` tag
            prop_assert_eq!(sorted.len(), windows.len());
            let mut seen_tags: Vec<&str> = sorted.iter().filter_map(|w| w.extra_note.as_deref()).collect();
            seen_tags.sort_unstable();
            let mut orig_tags: Vec<&str> = windows.iter().filter_map(|w| w.extra_note.as_deref()).collect();
            orig_tags.sort_unstable();
            prop_assert_eq!(seen_tags, orig_tags);

            // 2. Monotonic tier partitioning: Primary (0) -> Secondary/Scoped (1) -> Extra Usage (2).
            let tiers: Vec<u8> = sorted.iter().map(spec_tier).collect();
            for pair in tiers.windows(2) {
                prop_assert!(pair[0] <= pair[1], "tier inversion in {:?}", labels(&sorted));
            }

            // 3. Within Tier 0 (display primary) and Tier 2 (Extra Usage), cadence is non-decreasing
            //    and ties preserve original input position (`pos:{idx}`).
            for target_tier in [0u8, 2u8] {
                let group: Vec<(u8, usize)> = sorted
                    .iter()
                    .filter(|w| spec_tier(w) == target_tier)
                    .map(|w| {
                        let pos: usize = w
                            .extra_note
                            .as_deref()
                            .and_then(|s| s.strip_prefix("pos:"))
                            .and_then(|n| n.parse().ok())
                            .unwrap();
                        (spec_cadence(w), pos)
                    })
                    .collect();
                for pair in group.windows(2) {
                    prop_assert!(
                        pair[0] <= pair[1],
                        "tier {target_tier} cadence/tie-break violation: {:?}",
                        group
                    );
                }
            }

            // 4. Canonical pair invariants whenever both members of a pair exist.
            for (session_lbl, weekly_lbl) in [
                ("Gemini Session (5h)", "Gemini Weekly (7d)"),
                ("Claude (3P) Session (5h)", "Claude (3P) Weekly (7d)"),
                ("Codex Spark Session", "Codex Spark Weekly"),
                ("GPT-5.3-Codex-Spark Session (5h)", "GPT-5.3-Codex-Spark Weekly (7d)"),
            ] {
                let last_session = sorted.iter().rposition(|w| w.label == session_lbl);
                let first_weekly = sorted.iter().position(|w| w.label == weekly_lbl);
                if let (Some(s_idx), Some(w_idx)) = (last_session, first_weekly) {
                    prop_assert!(
                        s_idx < w_idx,
                        "{session_lbl} (at {s_idx}) must precede {weekly_lbl} (at {w_idx}) in {:?}",
                        labels(&sorted),
                    );
                }
            }
        }
    }
}
