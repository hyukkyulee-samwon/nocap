#[allow(dead_code)]
#[path = "../src/models.rs"]
mod models;
#[allow(dead_code)]
#[path = "../src/perks.rs"]
mod perks;

use ProviderKind::{Antigravity, Claude, Codex};
use chrono::{Duration, Local, NaiveDate, Utc};
use models::{
    AccountPerksSummary, AccountRecord, AccountSource, BillingInfo, PersistedStore, ProviderKind,
    PublicAccount, TokenEstimate,
};
use perks::{PerkError, PerkTier, PerkTier::*};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const COUNTRIES: [&str; 8] = ["KR", "US", "JP", "UK", "DE", "CA", "AU", "OTHER"];

// Each row fixes the input plan, the expected resolver variant, and its public wire key.
#[rustfmt::skip]
const TIERS: &[(ProviderKind, &str, PerkTier, &str)] = &[
    (Antigravity, "Free", GoogleFree, "google_free"),
    (Antigravity, "AI Plus", GoogleAiPlus, "google_ai_plus"),
    (Antigravity, "AI Pro", GoogleAiPro, "google_ai_pro"),
    (Antigravity, "Ultra 5x", GoogleUltra5x, "google_ultra_5x"),
    (Antigravity, "Ultra 20x", GoogleUltra20x, "google_ultra_20x"),
    (Antigravity, "Enterprise", GoogleEnterprise, "google_enterprise"),
    (Codex, "Free", OpenAiFree, "openai_free"),
    (Codex, "Go", OpenAiGo, "openai_go"),
    (Codex, "Plus", OpenAiPlus, "openai_plus"),
    (Codex, "Business", OpenAiBusiness, "openai_business"),
    (Codex, "Pro 100", OpenAiPro100, "openai_pro_100"),
    (Codex, "Pro 200", OpenAiPro200, "openai_pro_200"),
    (Codex, "Pro 500", OpenAiPro500, "openai_pro_500"),
    (Codex, "Enterprise", OpenAiEnterpriseEdu, "openai_enterprise_edu"),
    (Claude, "Free", ClaudeFree, "claude_free"),
    (Claude, "Pro", ClaudePro, "claude_pro"),
    (Claude, "Team", ClaudeTeam, "claude_team"),
    (Claude, "Max 5x", ClaudeMax, "claude_max"),
    (Claude, "Ultra", ClaudeUltra, "claude_ultra"),
    (Claude, "Enterprise", ClaudeEnterprise, "claude_enterprise"),
];

const A: &str = "available";
const C: &str = "caveat";
const U: &str = "unavailable_in_region";
const ALL: [&str; 8] = [A; 8];
const US_ONLY: [&str; 8] = [U, A, U, U, U, U, U, U];
const CAVEAT_OTHER: [&str; 8] = [A, A, A, A, A, A, A, C];
const YOUTUBE: [&str; 8] = [U, A, A, A, A, A, A, C];
const G_ULTRA: &[PerkTier] = &[GoogleUltra5x, GoogleUltra20x];
const G_PRO_UP: &[PerkTier] = &[GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const G_PLUS_UP: &[PerkTier] = &[GoogleAiPlus, GoogleAiPro, GoogleUltra5x, GoogleUltra20x];
const O_PRO: &[PerkTier] = &[OpenAiPro100, OpenAiPro200, OpenAiPro500];
const O_WORK: &[PerkTier] = &[
    OpenAiPlus,
    OpenAiBusiness,
    OpenAiPro100,
    OpenAiPro200,
    OpenAiPro500,
    OpenAiEnterpriseEdu,
];

// Hand-written eligibility and regional oracle. The eight columns follow COUNTRIES.
// Absence from a tier excludes the ID altogether, even where the region is supported.
#[rustfmt::skip]
const CATALOG: &[(&str, &[PerkTier], [&str; 8])] = &[
    ("google_api_credits", G_PRO_UP, ALL),
    ("google_one_storage", G_PLUS_UP, ALL),
    ("google_yt_premium_family", G_ULTRA, YOUTUBE),
    ("google_yt_premium_lite", &[GoogleAiPro], YOUTUBE),
    ("google_colab_ccu", G_PRO_UP, [C, A, A, A, A, A, A, C]),
    ("google_flow_credits", G_PLUS_UP, ALL),
    ("google_project_genie", G_ULTRA, ALL),
    ("google_health_premium", G_PRO_UP, CAVEAT_OTHER),
    ("google_home_premium", G_PRO_UP, [U, A, A, A, A, A, A, U]),
    ("google_store_cashback", G_PRO_UP, [U, A, U, A, A, A, A, U]),
    ("google_workspace_perks", G_PRO_UP, ALL),
    ("google_us_experimental", G_PRO_UP, US_ONLY),
    ("openai_api_credits", &[OpenAiBusiness, OpenAiPro100, OpenAiPro200, OpenAiPro500], CAVEAT_OTHER),
    ("openai_ad_free", O_WORK, ALL),
    ("openai_dots_agent", O_WORK, ALL),
    ("openai_wallet_checkout", O_PRO, US_ONLY),
    ("openai_chatgpt_health", &[OpenAiPlus, OpenAiPro100, OpenAiPro200, OpenAiPro500], US_ONLY),
    ("claude_api_credits", &[ClaudeTeam, ClaudeMax, ClaudeUltra], CAVEAT_OTHER),
    ("claude_office_browser_suite", &[ClaudePro, ClaudeTeam, ClaudeMax, ClaudeUltra, ClaudeEnterprise], ALL),
    ("claude_health_integrations", &[ClaudePro, ClaudeMax, ClaudeUltra], US_ONLY),
];

fn account(provider: ProviderKind, plan: &str, country: &str) -> AccountRecord {
    AccountRecord {
        id: "fixture-account-17".into(),
        provider,
        source: AccountSource::Manual,
        label: "Synthetic workspace".into(),
        email: Some("perks-canary-17@example.invalid".into()),
        plan: Some(plan.into()),
        native_app_note: None,
        preferred_browser: None,
        task_tags: vec![],
        billing: BillingInfo {
            country: Some(country.into()),
            ..Default::default()
        },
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

fn resolve(acc: &AccountRecord, ko: bool) -> AccountPerksSummary {
    perks::resolve_account_perks(acc, Some("JP"), Some("Asia/Seoul"), None, ko)
}

// Business and Team use a pooled allowance of unknown size. Distinguish these
// from both a known dollar amount and the absence of an API entitlement.
fn api_credit(tier: PerkTier) -> Option<(&'static str, Option<f64>, bool)> {
    match tier {
        GoogleAiPro => Some(("google_api_credits", Some(10.0), false)),
        GoogleUltra5x => Some(("google_api_credits", Some(40.0), false)),
        GoogleUltra20x => Some(("google_api_credits", Some(100.0), false)),
        OpenAiBusiness => Some(("openai_api_credits", None, true)),
        OpenAiPro100 => Some(("openai_api_credits", Some(100.0), true)),
        OpenAiPro200 => Some(("openai_api_credits", Some(200.0), true)),
        OpenAiPro500 => Some(("openai_api_credits", Some(500.0), true)),
        ClaudeTeam => Some(("claude_api_credits", None, true)),
        ClaudeMax => Some(("claude_api_credits", Some(100.0), true)),
        ClaudeUltra => Some(("claude_api_credits", Some(200.0), true)),
        GoogleFree | GoogleAiPlus | GoogleEnterprise | OpenAiFree | OpenAiGo | OpenAiPlus
        | OpenAiEnterpriseEdu | ClaudeFree | ClaudePro | ClaudeEnterprise => None,
    }
}

const ACTION_HOSTS: &[&str] = &[
    "aistudio.google.com",
    "console.cloud.google.com",
    "me.developers.google.com",
    "one.google.com",
    "colab.research.google.com",
    "flow.google.com",
    "labs.google",
    "home.google.com",
    "store.google.com",
    "platform.openai.com",
    "chatgpt.com",
    "claude.ai",
    "platform.claude.com",
];

fn assert_safe_action(raw: &str) {
    let parsed = url::Url::parse(raw).unwrap();
    assert_eq!(parsed.scheme(), "https", "{raw}");
    assert!(
        parsed.username().is_empty() && parsed.password().is_none(),
        "{raw}"
    );
    assert!(parsed.port().is_none(), "{raw}");
    let host = parsed.host_str().unwrap();
    assert!(ACTION_HOSTS.contains(&host), "{raw}");
    // URL parsers discard an explicit :443 and can discard empty userinfo.
    let (_, rest) = raw.split_once("://").unwrap();
    let authority = rest.split(['/', '?', '#']).next().unwrap();
    assert!(authority.eq_ignore_ascii_case(host), "{raw}");
    assert!(perks::validate_action_url(raw).is_ok(), "{raw}");
}

#[test]
fn provider_tier_country_and_language_matrix() {
    let mut reached = BTreeSet::new();
    for &(provider, plan, tier, key) in TIERS {
        let (resolved_tier, _, _) =
            perks::resolve_perk_tier(provider, Some(plan), None, None, None, false);
        assert_eq!(resolved_tier, tier, "{provider:?}/{plan}");
        for (col, country) in COUNTRIES.iter().copied().enumerate() {
            let acc = account(provider, plan, country);
            let mut expected: Vec<_> = CATALOG
                .iter()
                .filter(|(_, tiers, _)| tiers.contains(&tier))
                .map(|&(id, _, regions)| (id, regions[col]))
                .collect();
            expected.sort_unstable();

            for ko in [false, true] {
                let cell = format!("{key}/{country}/ko={ko}");
                let s = resolve(&acc, ko);
                assert_eq!(s.tier_key, key, "{cell}");
                assert!(!s.tier_ambiguous, "{cell}");
                assert_eq!(s.effective_country, country, "{cell}");
                assert_eq!(s.country_source, "account", "{cell}");
                assert_eq!(s.catalog_updated, "2026-12", "{cell}");

                let mut actual: Vec<_> = s
                    .items
                    .iter()
                    .map(|p| (p.id.as_str(), p.availability.as_str()))
                    .collect();
                actual.sort_unstable();
                assert_eq!(actual, expected, "{cell}"); // duplicate IDs also fail
                assert!(
                    !serde_json::to_string(&s)
                        .unwrap()
                        .to_lowercase()
                        .contains("sora"),
                    "{cell}"
                );

                let count = |state| expected.iter().filter(|(_, a)| *a == state).count();
                assert_eq!(
                    (s.available_count, s.caveat_count, s.unavailable_count),
                    (count(A), count(C), count(U)),
                    "{cell}"
                );

                for p in &s.items {
                    reached.insert(p.id.clone());
                    if p.availability == U || p.availability == C {
                        assert!(
                            p.availability_note
                                .as_deref()
                                .is_some_and(|n| !n.trim().is_empty()),
                            "{cell}/{} needs a region note",
                            p.id
                        );
                    }
                    assert!(!p.claimed, "{cell}/{}", p.id);
                    if let Some(url) = &p.action_url {
                        assert_safe_action(url);
                    }
                }

                let expected_actions = expected
                    .iter()
                    .filter(|(id, a)| {
                        *a != U
                            && matches!(
                                *id,
                                "google_api_credits"
                                    | "openai_api_credits"
                                    | "claude_api_credits"
                                    | "google_yt_premium_lite"
                                    | "google_yt_premium_family"
                            )
                    })
                    .count();
                assert_eq!(s.unclaimed_action_count, expected_actions, "{cell}");

                let credits: Vec<_> = s
                    .items
                    .iter()
                    .filter(|p| p.category == "api_credits")
                    .collect();
                let expected_credit = api_credit(tier);
                assert_eq!(
                    credits.len(),
                    usize::from(expected_credit.is_some()),
                    "{cell}"
                );
                if let Some((id, amount, resets)) = expected_credit {
                    let p = credits[0];
                    assert_eq!(p.id, id, "{cell}");
                    assert_eq!(p.estimated_monthly_usd, amount, "{cell}");
                    assert_eq!(p.resets_monthly, resets, "{cell}");
                    assert_eq!(p.claim_cadence, "one_time_auto_renew", "{cell}");
                    assert!(p.requires_claim && p.action_url.is_some(), "{cell}");
                }
                let monthly = expected_credit
                    .and_then(|(_, amount, _)| amount)
                    .unwrap_or(0.0);
                assert_eq!(s.monthly_api_credit_usd, monthly, "{cell}");
                let expiring = expected_credit
                    .filter(|(_, _, resets)| *resets)
                    .and_then(|(_, amount, _)| amount)
                    .unwrap_or(0.0);
                assert_eq!(s.expiring_monthly_credit_usd, expiring, "{cell}");
            }
        }
    }

    let mut expected_ids: Vec<_> = CATALOG.iter().map(|&(id, _, _)| id).collect();
    expected_ids.sort_unstable();
    let mut advertised = perks::catalog_perk_ids().to_vec();
    advertised.sort_unstable();
    assert_eq!(advertised, expected_ids, "advertised catalog");
    assert_eq!(
        reached.iter().map(String::as_str).collect::<Vec<_>>(),
        expected_ids,
        "IDs actually returned by the resolver"
    );
}

#[test]
fn aliases_prices_and_billing_plan_precedence() {
    let aliases = [
        (Antigravity, "Ultra 5x", None, None, GoogleUltra5x),
        (Antigravity, "20 TB", None, None, GoogleUltra5x),
        (Antigravity, "AI Max", None, None, GoogleUltra5x),
        (
            Antigravity,
            "Ultra",
            Some(119_000.0),
            Some("KRW"),
            GoogleUltra5x,
        ),
        (Antigravity, "Ultra 20x", None, None, GoogleUltra20x),
        (Antigravity, "30 TB", None, None, GoogleUltra20x),
        (Antigravity, "$250", None, None, GoogleUltra20x),
        (
            Antigravity,
            "Ultra",
            Some(300_000.0),
            Some("KRW"),
            GoogleUltra20x,
        ),
        (Codex, "Pro Max", None, None, OpenAiPro500),
        (Codex, "Edu", None, None, OpenAiEnterpriseEdu),
        (Claude, "Max 20x", None, None, ClaudeUltra),
    ];
    for (provider, plan, cost, currency, tier) in aliases {
        let canonical = TIERS.iter().find(|row| row.2 == tier).unwrap();
        for ko in [false, true] {
            for (raw, billing) in [(Some(plan), None), (Some("Free"), Some(plan))] {
                let (got, ambiguous, _) =
                    perks::resolve_perk_tier(provider, raw, billing, cost, currency, ko);
                assert_eq!(got, tier, "{provider:?}/{plan}");
                assert!(!ambiguous, "{provider:?}/{plan}");
                let mut acc = account(provider, raw.unwrap(), "KR");
                acc.billing.plan_name = billing.map(str::to_owned);
                acc.billing.monthly_cost = cost;
                acc.billing.currency = currency.map(str::to_owned);
                let summary = resolve(&acc, ko);
                assert_eq!(summary.tier_key, canonical.3, "{plan}");
                assert_eq!(
                    summary.items,
                    resolve(&account(provider, canonical.1, "KR"), ko).items,
                    "{plan} must grant the same entitlements as {}",
                    canonical.1
                );
            }
        }
    }
}

#[test]
fn google_ultra_price_identifies_tier_without_a_plan_label() {
    for (price, currency, tier) in [
        (119_000.0, "KRW", GoogleUltra5x),
        (300_000.0, "KRW", GoogleUltra20x),
        (250.0, "USD", GoogleUltra20x),
    ] {
        let (actual, _, _) =
            perks::resolve_perk_tier(Antigravity, None, None, Some(price), Some(currency), false);
        assert_eq!(actual, tier, "{price} {currency}");
    }
}

#[test]
fn action_urls_require_an_exact_https_authority() {
    for &host in ACTION_HOSTS {
        assert_safe_action(&format!("https://{host}/settings?tab=billing"));
    }
    for raw in [
        "http://claude.ai",
        "javascript:alert(1)",
        "https://evil.example",
        "https://user@claude.ai",
        "https://claude.ai:8443",
        "https://claude.ai:443",
        "https://user:pass@claude.ai",
        "https://claude.ai@evil.example",
        "https://claude.ai.evil.example",
        "https://sub.claude.ai",
        "//claude.ai",
    ] {
        assert!(perks::validate_action_url(raw).is_err(), "accepted {raw}");
    }
}

type Signal = (Option<&'static str>, Option<&'static str>);

// Input -> canonical meaning, specified independently for each source.
#[rustfmt::skip]
const COUNTRY_SIGNALS: &[Signal] = &[
    (None, None), (Some("XX"), None), (Some(" "), None), (Some("  kr "), Some("KR")),
    (Some("us"), Some("US")), (Some(" jp "), Some("JP")), (Some("gb"), Some("UK")),
    (Some("UK"), Some("UK")), (Some("DE"), Some("DE")), (Some("CA"), Some("CA")),
    (Some("AU"), Some("AU")), (Some("OTHER"), Some("OTHER")),
];
#[rustfmt::skip]
const CURRENCIES: &[Signal] = &[
    (None, None), (Some("USD"), None), (Some("usd"), None), (Some("$"), None),
    (Some("BTC"), None), (Some("KRW"), Some("KR")), (Some("₩"), Some("KR")),
    (Some("JPY"), Some("JP")), (Some("¥"), Some("JP")), (Some("GBP"), Some("UK")),
    (Some("£"), Some("UK")), (Some("CAD"), Some("CA")), (Some("AUD"), Some("AU")),
    (Some("EUR"), Some("DE")), (Some("€"), Some("DE")),
];
#[rustfmt::skip]
const TIME_ZONES: &[Signal] = &[
    (None, None), (Some("Pacific/Fiji"), None), (Some("America/Sao_Paulo"), None),
    (Some("Asia/Seoul"), Some("KR")), (Some("Asia/Tokyo"), Some("JP")),
    (Some("Europe/London"), Some("UK")), (Some("Europe/Berlin"), Some("DE")),
    (Some("America/Toronto"), Some("CA")), (Some("America/Vancouver"), Some("CA")),
    (Some("Australia/Sydney"), Some("AU")), (Some("America/New_York"), Some("US")),
    (Some("America/Indiana/Indianapolis"), Some("US")), (Some("Pacific/Honolulu"), Some("US")),
];

#[test]
fn country_inference_cartesian_product() {
    for &(billing, b) in COUNTRY_SIGNALS {
        for &(currency, c) in CURRENCIES {
            for &(default, d) in COUNTRY_SIGNALS {
                for &(tz, t) in TIME_ZONES {
                    let expected = b
                        .map(|v| (v, "account"))
                        .or(c.map(|v| (v, "currency")))
                        .or(d.map(|v| (v, "global")))
                        .or(t.map(|v| (v, "timezone")))
                        .unwrap_or(("OTHER", "fallback"));
                    assert_eq!(
                        perks::infer_country(billing, currency, default, tz),
                        expected,
                        "billing={billing:?}, currency={currency:?}, default={default:?}, tz={tz:?}"
                    );
                }
            }
        }
    }
    for &(raw, country) in COUNTRY_SIGNALS {
        if let Some(raw) = raw {
            assert_eq!(perks::normalize_country_code(raw), country, "{raw:?}");
        }
        for &(tz, inferred) in TIME_ZONES {
            assert_eq!(perks::infer_country_from_tz(tz), inferred, "{tz:?}");
            assert_eq!(
                perks::resolve_default_country(raw, tz),
                country.or(inferred).unwrap_or("OTHER"),
                "{raw:?}/{tz:?}"
            );
        }
    }
}

#[test]
fn usd_never_overrides_a_global_country() {
    let tz = Some("America/New_York");
    assert_eq!(
        perks::infer_country(None, Some("USD"), Some("KR"), tz),
        ("KR", "global")
    );
    assert_eq!(
        perks::infer_country(Some("XX"), Some("USD"), None, tz),
        ("US", "timezone")
    );
    let mut acc = account(Codex, "Pro 200", "XX");
    acc.billing.currency = Some("USD".into());
    let s = perks::resolve_account_perks(&acc, Some("KR"), tz, None, false);
    assert_eq!(
        (s.effective_country.as_str(), s.country_source.as_str()),
        ("KR", "global")
    );
    assert_eq!(
        s.items
            .iter()
            .find(|p| p.id == "openai_wallet_checkout")
            .unwrap()
            .availability,
        U
    );
}

const OPENAI_CREDIT: &str = "openai_api_credits";

#[test]
fn claiming_is_idempotent_account_scoped_and_persistent() {
    let mut acc = account(Codex, "Pro 200", "US");
    let mut other = acc.clone();
    other.id = "another-fixture-account".into();
    acc.claimed_perks.push("openai_wallet_checkout".into());
    let mut store = PersistedStore {
        accounts: vec![acc, other],
        ..Default::default()
    };

    for (claimed, changed) in [(true, true), (true, false), (false, true), (false, false)] {
        let acc = &mut store.accounts[0];
        assert_eq!(
            perks::toggle_claimed_perk(acc, OPENAI_CREDIT, claimed, None, None),
            Ok((OPENAI_CREDIT, changed))
        );
        // Cross a renewal and a persistence boundary before the next operation.
        acc.billing.next_renewal_date = Some("2031-05-19".into());
        store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        let acc = &store.accounts[0];
        assert_eq!(
            acc.claimed_perks
                .iter()
                .filter(|s| s.as_str() == OPENAI_CREDIT)
                .count(),
            usize::from(claimed)
        );
        assert!(
            acc.claimed_perks
                .iter()
                .any(|s| s == "openai_wallet_checkout")
        );
        assert_eq!(acc.claimed_perks.len(), 1 + usize::from(claimed));

        let s = resolve(acc, false);
        assert_eq!(
            s.items
                .iter()
                .find(|p| p.id == OPENAI_CREDIT)
                .unwrap()
                .claimed,
            claimed
        );
        assert_eq!(s.unclaimed_action_count, usize::from(!claimed));
        assert!(store.accounts[1].claimed_perks.is_empty());
        assert!(
            !resolve(&store.accounts[1], false)
                .items
                .iter()
                .find(|p| p.id == OPENAI_CREDIT)
                .unwrap()
                .claimed
        );
    }
}

#[test]
fn rejected_claims_leave_existing_state_intact() {
    let mut acc = account(Codex, "Pro 100", "KR");
    acc.claimed_perks = vec![OPENAI_CREDIT.into(), "openai_ad_free".into()];
    for (id, error) in [
        ("missing_synthetic_perk", PerkError::UnknownPerk),
        ("", PerkError::UnknownPerk),
        ("claude_api_credits", PerkError::NotEligibleForAccount),
        ("openai_wallet_checkout", PerkError::UnavailableInRegion),
    ] {
        let before = acc.claimed_perks.clone();
        assert_eq!(
            perks::toggle_claimed_perk(&mut acc, id, true, None, None),
            Err(error),
            "{id}"
        );
        assert_eq!(acc.claimed_perks, before, "{id}");
        assert_eq!(
            perks::lookup_account_perk_action(&acc, id, None, None),
            Err(error),
            "{id}"
        );
    }
    acc.plan = Some("Plus".into());
    let before = acc.claimed_perks.clone();
    assert_eq!(
        perks::toggle_claimed_perk(&mut acc, OPENAI_CREDIT, true, None, None),
        Err(PerkError::NotEligibleForAccount)
    );
    assert_eq!(acc.claimed_perks, before);
}

#[test]
fn claim_transitions_match_eligibility_and_previous_state() {
    for &(provider, plan, tier, _) in TIERS {
        for (col, country) in COUNTRIES.iter().copied().enumerate() {
            let base = account(provider, plan, country);
            for &(id, tiers, regions) in CATALOG {
                for previous in [false, true] {
                    let mut initial = base.clone();
                    if previous {
                        // A stored claim can predate a plan or billing-country change.
                        initial.claimed_perks.push(id.into());
                    }
                    for desired in [false, true] {
                        let mut acc = initial.clone();
                        let expected = if !tiers.contains(&tier) {
                            Err(PerkError::NotEligibleForAccount)
                        } else if desired && regions[col] == U {
                            Err(PerkError::UnavailableInRegion)
                        } else {
                            Ok((id, previous != desired))
                        };
                        let result = perks::toggle_claimed_perk(&mut acc, id, desired, None, None);
                        assert_eq!(
                            result, expected,
                            "{tier:?}/{country}/{id} {previous}->{desired}"
                        );
                        let stored = if expected.is_ok() { desired } else { previous };
                        let expected_ids = stored.then_some(id).into_iter().collect::<Vec<_>>();
                        assert_eq!(acc.claimed_perks, expected_ids, "{tier:?}/{country}/{id}");
                    }
                }
            }
        }
    }
}

#[test]
fn action_lookup_agrees_with_tier_region_and_summary() {
    for &(provider, plan, tier, _) in TIERS {
        for (col, country) in COUNTRIES.iter().copied().enumerate() {
            let acc = account(provider, plan, country);
            let s = resolve(&acc, false);
            for &(id, tiers, regions) in CATALOG {
                assert!(perks::is_valid_perk_id(id), "{id}");
                let result = perks::lookup_account_perk_action(&acc, id, None, None);
                let cell = format!("{plan}/{country}/{id}");
                if !tiers.contains(&tier) {
                    assert_eq!(result, Err(PerkError::NotEligibleForAccount), "{cell}");
                } else if regions[col] == U {
                    assert_eq!(result, Err(PerkError::UnavailableInRegion), "{cell}");
                } else {
                    let item = s.items.iter().find(|p| p.id == id).unwrap();
                    if let Some(url) = item.action_url.as_deref() {
                        let (canonical, action) = result.expect(&cell);
                        assert_eq!((canonical, action), (id, url), "{cell}");
                        assert_safe_action(action);
                    } else {
                        assert_eq!(result, Err(PerkError::NoActionUrl), "{cell}");
                    }
                }
            }
        }
    }
    assert!(!perks::is_valid_perk_id("missing_synthetic_perk"));
}

#[test]
fn legacy_store_round_trip_preserves_every_original_value() {
    // Literal wire data avoids taking a snapshot with the very serializer under test.
    let reset = json!({
        "id": "reset-a", "label": "synthetic reset", "source": "manual",
        "expires_at": "2030-03-19T02:00:00Z", "grant_id": "synthetic-grant",
        "usable_now": false, "use_requires_limit": true, "cutoff_by_subscription": true,
        "effective_expires_at": "2030-03-18T02:00:00Z", "survival_policy": "forfeited_on_cancel"
    });
    let mut api_reset = reset.clone();
    api_reset["id"] = json!("reset-b");
    api_reset["source"] = json!("codex_api");
    let legacy = json!({
        "accounts": [{
            "id": "old-1", "provider": "codex", "source": "manual", "label": "레거시 fixture",
            "email": "legacy-fixture@example.invalid", "plan": "Pro 100", "enabled": false,
            "native_app_note": "fixture cli", "preferred_browser": "firefox",
            "task_tags": ["testing", "unicode"],
            "billing": {
                "renewal_day": 19, "next_renewal_date": "2030-03-19", "auto_renew": false,
                "monthly_cost": 123.75, "currency": "USD", "plan_name": "synthetic-billing",
                "custom_weekly_tokens": 4123456, "renewal_source": "manual",
                "extra_credits_is_prepaid": true, "manual_promo_credits_usd": 7.25,
                "manual_promo_credits_expires_at": "2030-03-17"
            },
            "manual_banked_resets": [reset], "api_banked_resets": [api_reset],
            "windows": [{"id": "seven_day", "label": "fixture week", "remaining_percent": 63.5,
                "used_percent": 36.5, "window_seconds": 604800, "resets_at": "2030-03-18T12:00:00Z",
                "extra_note": "window note"}],
            "extra_credits_balance": 12.5,
            "profile_stats": {"current_window_tokens": 1234, "last_7d_tokens": 9876,
                "peak_daily_tokens": 4321, "calibrated_weekly_capacity": 50000,
                "daily_tokens_7d": [{"date": "2030-03-14", "tokens": 314}]},
            "last_synced_at": "2030-03-14T01:02:03Z", "last_error": "synthetic error",
            "credentials": {"access_token": "dummy-a", "refresh_token": "dummy-r", "id_token": "dummy-i",
                "external_account_id": "fixture-external", "expires_at": 1900000123, "project_id": "fixture-project"}
        }],
        "promo_events": [{"id": "promo-1", "provider": "claude", "title": "fixture promotion",
            "description": "synthetic description", "event_type": "fixture", "active": false,
            "starts_at": "2030-03-10T00:00:00Z", "expires_at": "2030-03-21T00:00:00Z",
            "url": "https://example.invalid/promo"}],
        "notifications": {"enabled": false, "banked_expiry_24h": false, "renewal_d3": false,
            "codex_reset_signal": false, "priority_change": false, "service_outage": false,
            "session_recovery": false, "session_done": false, "reset_countdown_enabled": false,
            "reset_countdown_minutes": [42, 7], "unused_quota_warning": false},
        "auto_start_5h": {"enabled": false, "active_start_hour": 8, "active_end_hour": 21,
            "claude": false, "antigravity": false, "codex": false},
        "auto_failover_codex": false, "menu_bar_mode": "remaining", "sync_interval_mins": 37,
        "telegram": {"enabled": true, "bot_token": "dummy-bot", "bot_username": "fixture-bot",
            "chat_id": 17, "chat_label": "fixture chat", "notify_alerts": false,
            "notify_sessions": false, "allow_remote_commands": false},
        "usage_ledger": {"old-1": {"provider": "codex", "last_weekly_used_pct": 21.5,
            "last_weekly_resets_at": "2030-03-19T12:00:00Z", "seed_used_pct": 9.25,
            "seed_window_resets_at": "2030-03-12T12:00:00Z",
            "daily_deltas": [{"date": "2030-03-13", "used_pct_delta": 2.5}]}},
        "ledger_version": 7
    });
    let parsed: PersistedStore = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(parsed.default_country, None);
    assert_eq!(parsed.accounts[0].billing.country, None);
    assert!(parsed.accounts[0].claimed_perks.is_empty());
    assert!(parsed.notifications.perk_credit_expiry);

    let mut round_trip = serde_json::to_value(parsed).unwrap();
    // Remove only additions permitted by the migration. Everything else, including
    // nested arrays and non-default flags, must survive with its original type.
    round_trip
        .as_object_mut()
        .unwrap()
        .remove("default_country");
    round_trip["accounts"][0]
        .as_object_mut()
        .unwrap()
        .remove("claimed_perks");
    round_trip["accounts"][0]["billing"]
        .as_object_mut()
        .unwrap()
        .remove("country");
    assert_eq!(
        round_trip["notifications"]
            .as_object_mut()
            .unwrap()
            .remove("perk_credit_expiry"),
        Some(Value::Bool(true))
    );
    assert_eq!(round_trip, legacy);
}

fn renewal_deadline(iso_date: &str) -> chrono::DateTime<Utc> {
    NaiveDate::parse_from_str(iso_date, "%Y-%m-%d")
        .unwrap()
        .and_hms_opt(23, 59, 0)
        .unwrap()
        .and_local_timezone(Local)
        .single()
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn expiry_window_includes_both_endpoints_and_excludes_outside_instants() {
    let date = "2031-04-19";
    let deadline = renewal_deadline(date);
    let acc = account(Codex, "Pro 200", "US");
    let summary = resolve(&acc, false);
    for day in -1..=36 {
        for seconds in [-60, 0, 60] {
            let delta = Duration::days(day) + Duration::seconds(seconds);
            for ko in [false, true] {
                let events = perks::perk_credit_expiry_events(
                    &acc,
                    &summary,
                    Some(date),
                    deadline - delta,
                    ko,
                );
                if !(Duration::zero()..=Duration::days(35)).contains(&delta) {
                    assert!(events.is_empty(), "{delta:?}: {events:?}");
                    continue;
                }
                assert_eq!(events.len(), 1, "{delta:?}/{ko}");
                let e = &events[0];
                assert_eq!(e.kind, "perk_credit_expiry");
                assert_eq!(e.at, deadline);
                assert_eq!(e.value_usd, Some(200.0));
                assert_eq!(e.account_id.as_deref(), Some(acc.id.as_str()));
                assert_eq!(e.provider, Some(Codex));
                assert_eq!(e.urgent, delta <= Duration::days(3));
                assert_eq!(e.policy_tag.as_deref(), Some("perk_monthly_reset"));
                assert!((e.days_from_now - delta.num_seconds() as f64 / 86400.0).abs() < 0.000_001);
            }
        }
    }
    for invalid in [None, Some(""), Some("2031-02-30"), Some("yesterday")] {
        assert!(
            perks::perk_credit_expiry_events(&acc, &summary, invalid, deadline, false).is_empty()
        );
    }
    let mut disabled = acc;
    disabled.enabled = false;
    assert!(
        perks::perk_credit_expiry_events(
            &disabled,
            &summary,
            Some(date),
            deadline - Duration::days(2),
            false
        )
        .is_empty()
    );
}

#[test]
fn expiry_tracks_each_eligible_item_and_uses_stable_account_perk_cycle_ids() {
    let date = "2031-04-19";
    let now = renewal_deadline(date) - Duration::days(2);
    let acc = account(Claude, "Ultra", "OTHER");
    let mut summary = resolve(&acc, false);
    let credit = summary
        .items
        .iter()
        .find(|p| p.id == "claude_api_credits")
        .unwrap()
        .clone();
    assert_eq!(credit.availability, C);
    // Deliberately mix eligibility states in one summary. Keep aggregates fixed:
    // event selection must inspect each item and preserve individual values.
    let mut available = credit.clone();
    available.id = "fixture-second-monthly-credit".into();
    available.estimated_monthly_usd = Some(17.5);
    available.availability = A.into();
    let mut blocked = available.clone();
    blocked.id = "fixture-blocked-credit".into();
    blocked.availability = U.into();
    let mut stacking = available.clone();
    stacking.id = "fixture-stacking-credit".into();
    stacking.resets_monthly = false;
    summary.items = vec![credit, blocked, available, stacking];
    let events = |acc: &AccountRecord, date: &str, ko| {
        perks::perk_credit_expiry_events(acc, &summary, Some(date), now, ko)
    };
    let baseline = events(&acc, date, false);
    assert_eq!(baseline.len(), 2);
    let mut ids = BTreeSet::new();
    for e in &baseline {
        assert_eq!(e.kind, "perk_credit_expiry");
        assert_eq!(e.at, renewal_deadline(date));
        assert!(ids.insert(e.id.clone()), "duplicate ID {}", e.id);
        let id = match e.value_usd {
            Some(200.0) => "claude_api_credits",
            Some(17.5) => "fixture-second-monthly-credit",
            amount => panic!("unexpected expiry amount {amount:?}"),
        };
        assert_eq!(e.id, format!("tl-perk-{}-{id}-{date}", acc.id));
    }
    for ko in [false, true] {
        assert_eq!(
            events(&acc, date, ko)
                .into_iter()
                .map(|e| e.id)
                .collect::<BTreeSet<_>>(),
            ids
        );
    }
    let mut other = acc.clone();
    other.id = "fixture-second-account".into();
    for distinct in [
        events(&other, date, false),
        events(&acc, "2031-05-19", false),
    ] {
        assert_eq!(distinct.len(), 2);
        for e in distinct {
            assert!(
                ids.insert(e.id),
                "event IDs must distinguish accounts and cycles"
            );
        }
    }
}

#[test]
fn google_api_grants_stack_while_flow_expires_at_renewal() {
    let date = "2031-04-19";
    for plan in ["AI Pro", "Ultra 5x", "Ultra 20x"] {
        let acc = account(Antigravity, plan, "KR");
        let s = resolve(&acc, false);
        let events = perks::perk_credit_expiry_events(
            &acc,
            &s,
            Some(date),
            renewal_deadline(date) - Duration::days(2),
            false,
        );
        assert_eq!(events.len(), 1, "{plan}");
        assert_eq!(events[0].kind, "perk_credit_expiry");
        assert_eq!(
            events[0].id,
            format!("tl-perk-{}-google_flow_credits-{date}", acc.id)
        );
    }
}

fn public_account(acc: AccountRecord, perks: AccountPerksSummary) -> PublicAccount {
    PublicAccount {
        id: acc.id,
        provider: acc.provider,
        provider_name: acc.provider.display_name().into(),
        source: acc.source,
        label: acc.label,
        email: acc.email,
        external_account_id: None,
        plan: acc.plan,
        native_app_note: String::new(),
        preferred_browser: None,
        task_tags: vec![],
        billing: acc.billing,
        next_renewal_iso: None,
        renewal_days_left: None,
        banked_resets: vec![],
        earliest_banked_expiry_hours: None,
        windows: vec![],
        session_5h_mode: None,
        extra_credits_balance: None,
        token_estimate: TokenEstimate {
            tier_label: "fixture tier".into(),
            effective_monthly_usd: 0.0,
            price_inferred: false,
            weekly_capacity_tokens: 0,
            remaining_weekly_tokens: None,
            banked_reset_tokens: 0,
            total_available_tokens: None,
            remaining_weekly_value_usd: None,
            banked_reset_value_usd: 0.0,
            total_available_value_usd: None,
            expiring_banked_7d_count: 0,
            expiring_banked_7d_tokens: 0,
            expiring_banked_7d_value_usd: 0.0,
            daily_burn_target_usd: None,
            actual_7d_tokens: None,
            estimation_source: "fixture".into(),
            burn_pace: None,
            burn_plan: None,
        },
        perks,
        api_credit_vault: None,
        last_synced_at: None,
        last_error: None,
        has_credentials: false,
        is_active_local: false,
        is_active_api_credit: false,
        enabled: acc.enabled,
        burn_score: 0.0,
        burn_reasons: vec![],
    }
}

#[test]
fn formatted_perks_do_not_disclose_email() {
    for ko in [false, true] {
        let cases = [
            (Antigravity, "AI Pro"),
            (Codex, "Pro 100"),
            (Claude, "Ultra"),
        ];
        let mut accounts = Vec::new();
        for (idx, (provider, plan)) in cases.into_iter().enumerate() {
            let mut acc = account(provider, plan, "KR");
            acc.id = format!("public-fixture-{idx}");
            // Exercise the unnamed-account display path as well.
            acc.label = if idx == 0 {
                String::new()
            } else {
                format!("Workspace {idx}")
            };
            acc.email = Some(format!("perks-canary-{idx}@example.invalid"));
            let s = resolve(&acc, ko);
            accounts.push(public_account(acc, s));
        }
        for region in [None, Some("KR")] {
            let text = perks::format_perks_text(&accounts, "KR", region, ko);
            assert!(!text.trim().is_empty());
            assert_ne!(text, perks::format_perks_text(&[], "KR", region, ko));
            assert!(!text.to_lowercase().contains("perks-canary"));
            assert!(!text.to_lowercase().contains("example.invalid"));
            let mut redacted = accounts.clone();
            for acc in &mut redacted {
                acc.email = None;
            }
            assert_eq!(text, perks::format_perks_text(&redacted, "KR", region, ko));
        }
    }
}
