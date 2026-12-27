//! Quota-Gated Bot Admission Engine (`evaluate_gate`).
//!
//! Explicitly avoids the Cook Order recommendation trap (`src/advisor.rs:736-745`), where an
//! account at `0%` quota with an expiring Banked Reset receives a high urgency score (up to 95)
//! for human redemption. Background bots cannot redeem Banked Resets interactively and must NEVER
//! admit a depleted (`<= 1.0%`) account regardless of attached Banked Resets.

use chrono::{DateTime, Duration, Utc};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::advisor;
use crate::models::{
    AccountRecord, AccountSource, ApiCreditAccountSummary, BankedResetCredit, PersistedStore,
    ProviderKind, QuotaWindow, Session5hMode, is_aggregate_weekly_window, is_primary_5h_window,
};
use crate::providers;
use crate::routing::{AccountModelQuota, resolve_record_model_quota};

use super::models::{
    BotSpec, GateCandidateEval, GateDecision, GateDenyReason, MAX_BANKED_RESET_WITHIN_HOURS,
    QuotaTriggerMode, is_within_active_hours, saturating_add_utc,
};

/// Quota percentage at or below which an account/window is treated as depleted (`routing::EMPTY_PCT`).
const DEPLETED_PCT: f64 = 1.0;

/// Small floating-point tolerance for exact percentage and USD boundary comparisons.
const EPSILON: f64 = 1e-9;

/// Maximum tolerated forward timestamp jitter (`last_synced_at > now`) before treating quota sync
/// metadata as clock-skewed/stale and requiring a fresh sync.
const MAX_FUTURE_SYNC_SKEW_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct GateContext<'a> {
    pub store: &'a PersistedStore,
    pub api_credits: &'a [ApiCreditAccountSummary],
    pub now: DateTime<Utc>,
    pub runs_today: u32,
    pub spend_today_usd: f64,
    pub is_running: bool,
    pub backoff_until: Option<DateTime<Utc>>,
    pub bypass_schedule_checks: bool,
}

/// A missing provider means the CLI is logged out. A live login that we cannot
/// attribute to a stored account must never fall back to another account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalLogin {
    Account(String),
    UnmatchedLocalLogin,
}

pub type LocalLogins = HashMap<ProviderKind, LocalLogin>;

pub(super) fn local_logins(store: &PersistedStore) -> LocalLogins {
    #[cfg(test)]
    return resolve_local_logins(store, None, &Default::default(), None);

    #[cfg(not(test))]
    {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".codex")));
        let auth = home.and_then(|dir| match std::fs::read(dir.join("auth.json")) {
            Ok(raw) => Some(serde_json::from_slice(&raw).unwrap_or(serde_json::Value::Null)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(serde_json::Value::Null),
        });
        resolve_local_logins(
            store,
            auth.as_ref(),
            &providers::claude::read_active_local_full_identity(),
            providers::antigravity::cached_active_local_email().as_deref(),
        )
    }
}

fn resolve_local_logins(
    store: &PersistedStore,
    codex: Option<&serde_json::Value>,
    claude: &providers::claude::ActiveLocalIdentity,
    ag_email: Option<&str>,
) -> LocalLogins {
    use LocalLogin::{Account, UnmatchedLocalLogin};
    use providers::str_at;

    let mut logins = LocalLogins::new();
    if let Some(auth) = codex {
        // Explicit ChatGPT mode may retain an old key. In API-key mode even
        // leftover ChatGPT tokens do not identify the billed principal.
        let api_key = providers::codex::api_key_mode(auth);
        let tokens = auth.get("tokens");
        let claims;
        let id = if let Some(account) = str_at(tokens, "/account_id") {
            Some(account)
        } else {
            claims = str_at(tokens, "/id_token").and_then(providers::codex::decode_jwt_claims);
            str_at(claims.as_ref(), "/https:~1~1api.openai.com~1auth/chatgpt_account_id")
        };
        if api_key || !auth.is_object() {
            logins.insert(ProviderKind::Codex, UnmatchedLocalLogin);
        } else if let Some(id) = id {
            let mut matches = store.accounts.iter().filter(|a| {
                a.provider == ProviderKind::Codex
                    && a.credentials.as_ref().and_then(|c| c.external_account_id.as_deref()) == Some(id)
            });
            let login = match (matches.next(), matches.next()) {
                (Some(a), None) => Account(a.id.clone()),
                _ => UnmatchedLocalLogin,
            };
            logins.insert(ProviderKind::Codex, login);
        } else if str_at(tokens, "/access_token").is_some() || str_at(tokens, "/refresh_token").is_some() {
            logins.insert(ProviderKind::Codex, UnmatchedLocalLogin);
        }
    }
    if claude != &Default::default() {
        let id = advisor::resolve_active_claude_account_id(&store.accounts, claude);
        logins.insert(ProviderKind::Claude, id.map_or(UnmatchedLocalLogin, Account));
    }
    if let Some(email) = providers::nonempty(ag_email) {
        let id = advisor::resolve_active_antigravity_account_id(&store.accounts, Some(email));
        logins.insert(ProviderKind::Antigravity, id.map_or(UnmatchedLocalLogin, Account));
    }
    logins
}

#[allow(dead_code, reason = "BotManager supplies a single host snapshot for each decision")]
#[optimize(speed)]
pub fn evaluate_gate(bot: &BotSpec, ctx: &GateContext<'_>) -> GateDecision {
    evaluate_gate_with_active(bot, ctx, &local_logins(ctx.store))
}

pub(crate) fn is_inactive_principal(
    bot: &BotSpec,
    acc: &AccountRecord,
    logins: &LocalLogins,
) -> bool {
    !super::runner::requires_api_credit_proxy(bot)
        && logins.get(&acc.provider).is_some_and(|login| {
            !matches!(login, LocalLogin::Account(id) if id == &acc.id)
        })
}

/// Pure, deterministic quota admission check for scheduled and on-demand bot runs, bound to the
/// accounts in `logins` wherever a provider has an active local CLI login.
#[optimize(speed)]
pub fn evaluate_gate_with_active(
    bot: &BotSpec,
    ctx: &GateContext<'_>,
    logins: &LocalLogins,
) -> GateDecision {
    let safety_margin_pct = sanitize_pct(bot.gate.safety_margin_pct, 10.0);
    let min_surplus_pct = sanitize_pct(bot.gate.min_surplus_pct, 15.0);
    let require_5h_headroom_pct = sanitize_pct(bot.gate.require_5h_headroom_pct, 10.0);

    let bot_level_denial = check_bot_preconditions(bot, ctx);

    let evaluated: Vec<(GateCandidateEval, Option<DateTime<Utc>>)> = ctx
        .store
        .accounts
        .iter()
        .filter(|acc| matches_candidate_filter(acc, bot, ctx.now))
        .map(|acc| {
            evaluate_candidate(
                acc,
                bot,
                ctx,
                is_inactive_principal(bot, acc, logins),
                safety_margin_pct,
                min_surplus_pct,
                require_5h_headroom_pct,
            )
        })
        .collect();

    let winner = evaluated
        .iter()
        .filter(|(c, _)| c.admitted)
        .max_by(|a, b| compare_admitted_candidates(a, b))
        .map(|(best, _)| (best.provider, best.account_id.clone(), best.label.clone()));

    let candidates: Vec<GateCandidateEval> = evaluated.into_iter().map(|(c, _)| c).collect();

    if let Some(reason) = bot_level_denial {
        return GateDecision::deny(reason, candidates, ctx.now);
    }

    if candidates.is_empty() {
        return GateDecision::deny(GateDenyReason::NoMatchingAccounts, candidates, ctx.now);
    }

    if let Some((provider, account_id, label)) = winner {
        return GateDecision::allow(provider, account_id, label, candidates, ctx.now);
    }

    let primary_reason = candidates
        .iter()
        .filter_map(|c| c.deny_reason)
        .max_by_key(|r| deny_reason_specificity(*r))
        .unwrap_or(GateDenyReason::NoMatchingAccounts);

    GateDecision::deny(primary_reason, candidates, ctx.now)
}

pub(super) fn stale_quota_accounts(decision: &GateDecision) -> Vec<&str> {
    use GateDenyReason::*;
    if decision.admitted || matches!(decision.deny_reason, Some(
        BotDisabled | AlreadyRunning | InBackoff | OutsideActiveHours | DailyRunCapReached | DailySpendCapReached
    )) {
        return Vec::new();
    }
    // Another account's denial can outrank stale quota in the summary.
    let mut seen = HashSet::new();
    decision.candidates.iter()
        .filter(|c| c.deny_reason == Some(StaleQuota) && seen.insert(c.account_id.as_str()))
        .map(|c| c.account_id.as_str())
        .collect()
}

fn sanitize_pct(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        fallback
    }
}

fn check_bot_preconditions(bot: &BotSpec, ctx: &GateContext<'_>) -> Option<GateDenyReason> {
    if !bot.enabled {
        return Some(GateDenyReason::BotDisabled);
    }
    if ctx.is_running {
        return Some(GateDenyReason::AlreadyRunning);
    }
    if ctx.backoff_until.is_some_and(|until| until > ctx.now) {
        return Some(GateDenyReason::InBackoff);
    }
    if !ctx.bypass_schedule_checks
        && !is_within_active_hours(
            bot.schedule.active_hours.as_ref(),
            &bot.schedule.timezone,
            ctx.now,
        )
    {
        return Some(GateDenyReason::OutsideActiveHours);
    }
    if ctx.runs_today >= bot.gate.max_runs_per_day {
        return Some(GateDenyReason::DailyRunCapReached);
    }
    if let Some(max_spend) = bot.gate.max_daily_spend_usd
        && (!max_spend.is_finite()
            || max_spend < 0.0
            || !ctx.spend_today_usd.is_finite()
            || ctx.spend_today_usd < 0.0
            || ctx.spend_today_usd + EPSILON >= max_spend)
    {
        return Some(GateDenyReason::DailySpendCapReached);
    }
    None
}

pub(super) fn matches_candidate_filter(acc: &AccountRecord, bot: &BotSpec, now: DateTime<Utc>) -> bool {
    if !acc.enabled || advisor::subscription_end_at(&acc.billing, now).is_some_and(|end| end <= now) {
        return false;
    }
    if let Some(req_provider) = bot.provider
        && acc.provider != req_provider
    {
        return false;
    }
    if let Some(req_account_id) = bot
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && acc.id != req_account_id
    {
        return false;
    }
    bot.gate.allow_manual_accounts || acc.source != AccountSource::Manual
}

struct PoolGauges {
    remaining_pct: Option<f64>,
    session_5h_remaining_pct: Option<f64>,
    has_session_5h_window: bool,
}

fn window_percent(w: &QuotaWindow) -> Option<f64> {
    w.remaining_percent
        .filter(|p| p.is_finite())
        .or_else(|| w.used_percent.filter(|u| u.is_finite()).map(|u| 100.0 - u))
        .map(|p| p.clamp(0.0, 100.0))
}

fn has_word(text: &str, needle: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case(needle))
}

fn window_tagged(w: &QuotaWindow, needle: &str) -> bool {
    has_word(&w.id, needle) || has_word(&w.label, needle)
}

fn model_scope(text: &str) -> Option<&'static str> {
    ["opus", "sonnet", "haiku", "fable"]
        .into_iter()
        .find(|s| has_word(text, s))
}

fn antigravity_pool_name(w: &QuotaWindow) -> Option<&'static str> {
    if window_tagged(w, "gemini") {
        Some("Gemini")
    } else if window_tagged(w, "claude") || window_tagged(w, "3p") || model_scope(&w.label).is_some()
    {
        Some("Claude")
    } else {
        None
    }
}

/// Selects the quota windows backing the model pool resolved by `routing::resolve_record_model_quota`.
#[optimize(speed)]
fn select_pool_windows<'a>(
    acc: &'a AccountRecord,
    requested_model: Option<&str>,
    mq: &AccountModelQuota,
) -> Vec<&'a QuotaWindow> {
    let primary = |w: &QuotaWindow| is_primary_5h_window(w) || is_aggregate_weekly_window(w);
    let usable = acc
        .windows
        .iter()
        .filter(|w| !w.label.to_ascii_lowercase().contains("extra usage"));

    match acc.provider {
        ProviderKind::Antigravity => match mq.pool_label.as_deref() {
            Some(family @ ("Gemini" | "Claude")) => usable
                .filter(|w| {
                    antigravity_pool_name(w) == Some(family)
                        && (primary(w) || w.window_seconds.is_none())
                })
                .collect(),
            _ => usable.filter(|w| primary(w)).collect(),
        },
        ProviderKind::Claude => {
            let req_scope = requested_model.and_then(model_scope);
            usable
                .filter(|w| {
                    let win_scope = model_scope(&w.id)
                        .or_else(|| model_scope(&w.label))
                        .or_else(|| (w.id == "seven_day_overage_included").then_some("fable"));
                    if let Some(tag) = win_scope {
                        Some(tag) == req_scope
                    } else {
                        primary(w)
                    }
                })
                .collect()
        }
        ProviderKind::Codex => {
            if mq.pool_label.as_deref() == Some("Codex Spark") {
                usable.filter(|w| window_tagged(w, "spark")).collect()
            } else {
                usable
                    .filter(|w| {
                        !w.id.starts_with("codex-add-")
                            && !window_tagged(w, "spark")
                            && (primary(w)
                                || matches!(
                                    w.id.as_str(),
                                    "codex-primary"
                                        | "codex-secondary"
                                        | "primary_window"
                                        | "secondary_window"
                                ))
                    })
                    .collect()
            }
        }
    }
}

pub(super) fn above_reserve(store: &PersistedStore, acc: &AccountRecord, bot: &BotSpec, now: DateTime<Utc>) -> bool {
    let reserve = advisor::active_policy(&store.protected_capacity, acc.provider, now).map_or(0., |p| p.protected_pct);
    let model = bot.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let quota = resolve_record_model_quota(acc, model);
    !quota.depleted && extract_pool_gauges(acc, model, &quota).remaining_pct.is_none_or(|p| p > reserve)
}

/// Pool windows whose resets can actually change this account's admission: the 5h session window is
/// ignored on weekly-only accounts, and every window counts when the pool cannot be narrowed down.
fn reset_relevant_windows<'a>(
    acc: &'a AccountRecord,
    requested_model: Option<&str>,
    mq: &AccountModelQuota,
) -> Vec<&'a QuotaWindow> {
    let weekly_only = acc.session_5h_mode() == Session5hMode::WeeklyOnly;
    let keep = |w: &QuotaWindow| !(weekly_only && is_primary_5h_window(w));
    let mut windows = select_pool_windows(acc, requested_model, mq);
    windows.retain(|w| keep(w));
    if windows.is_empty() {
        windows = acc
            .windows
            .iter()
            .filter(|w| keep(w) && !w.label.to_ascii_lowercase().contains("extra usage"))
            .collect();
    }
    windows
}

/// The window's reset time has passed but the account has not been synced since, so the stored
/// percentage still describes the pre-reset window.
fn is_unsynced_past_reset(w: &QuotaWindow, acc: &AccountRecord, now: DateTime<Utc>) -> bool {
    w.resets_at
        .is_some_and(|r| r <= now && acc.last_synced_at.is_none_or(|synced| synced < r))
}

/// Earliest moment a quota reset could turn a denial of `bot` into an admission, across every
/// account the run is allowed to bill. A window whose reset already passed without a sync yields
/// `now`. Windows that already satisfy the gate are ignored unless none of them is blocking.
#[optimize(speed)]
pub fn earliest_quota_reset(
    bot: &BotSpec,
    store: &PersistedStore,
    logins: &LocalLogins,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let safety_margin_pct = sanitize_pct(bot.gate.safety_margin_pct, 10.0);
    let min_surplus_pct = sanitize_pct(bot.gate.min_surplus_pct, 15.0);
    let require_5h_headroom_pct = sanitize_pct(bot.gate.require_5h_headroom_pct, 10.0);
    let requested_model = bot.model.as_deref().map(str::trim).filter(|s| !s.is_empty());

    store
        .accounts
        .iter()
        .filter(|acc| matches_candidate_filter(acc, bot, now))
        .filter(|acc| !is_inactive_principal(bot, acc, logins))
        .filter_map(|acc| {
            let protected_pct = advisor::active_policy(&store.protected_capacity, acc.provider, now)
                .map_or(0.0, |p| p.protected_pct);
            let mq = resolve_record_model_quota(acc, requested_model);
            let windows = reset_relevant_windows(acc, requested_model, &mq);
            let subscription_end = advisor::subscription_end_at(&acc.billing, now);
            let session_only = windows.iter().all(|w| is_primary_5h_window(w));
            let is_blocking = |w: &QuotaWindow| {
                let Some(pct) = window_percent(w) else {
                    return false;
                };
                let is_5h = is_primary_5h_window(w);
                pct <= DEPLETED_PCT
                    || (is_5h && pct + EPSILON < require_5h_headroom_pct + safety_margin_pct)
                    || ((!is_5h || session_only)
                        && pct - protected_pct - safety_margin_pct + EPSILON < min_surplus_pct)
            };
            let reset_at = |w: &QuotaWindow| {
                if is_unsynced_past_reset(w, acc, now) {
                    Some(now)
                } else {
                    w.resets_at.filter(|&r| r > now && subscription_end.is_none_or(|end| r < end))
                }
            };
            let pool_reset = |pool_windows: &[&QuotaWindow], require_all_blocking: bool| {
                if pool_windows.iter().any(|w| is_unsynced_past_reset(w, acc, now)) {
                    return Some(now);
                }
                if require_all_blocking {
                    let pool_session_only = pool_windows.iter().all(|w| is_primary_5h_window(w));
                    let blocking: Vec<&QuotaWindow> = pool_windows
                        .iter()
                        .copied()
                        .filter(|w| {
                            let Some(pct) = window_percent(w) else {
                                return false;
                            };
                            let is_5h = is_primary_5h_window(w);
                            pct <= DEPLETED_PCT
                                || (is_5h
                                    && pct + EPSILON < require_5h_headroom_pct + safety_margin_pct)
                                || ((!is_5h || pool_session_only)
                                    && pct - protected_pct - safety_margin_pct + EPSILON
                                        < min_surplus_pct)
                        })
                        .collect();
                    if !blocking.is_empty() {
                        if blocking.iter().any(|w| reset_at(w).is_none()) {
                            return None;
                        }
                        return blocking.into_iter().filter_map(reset_at).max();
                    }
                    return pool_windows.iter().filter_map(|w| reset_at(w)).min();
                }
                pool_windows
                    .iter()
                    .filter(|w| is_blocking(w) || is_unsynced_past_reset(w, acc, now))
                    .filter_map(|w| reset_at(w))
                    .min()
                    .or_else(|| pool_windows.iter().filter_map(|w| reset_at(w)).min())
            };
            if acc.provider == ProviderKind::Antigravity && requested_model.is_none() {
                let weekly_only = acc.session_5h_mode() == Session5hMode::WeeklyOnly;
                let mut gemini_wins = Vec::new();
                let mut claude_wins = Vec::new();
                for w in acc.windows.iter().filter(|w| {
                    !(weekly_only && is_primary_5h_window(w))
                        && !w.label.to_ascii_lowercase().contains("extra usage")
                }) {
                    match antigravity_pool_name(w) {
                        Some("Gemini") => gemini_wins.push(w),
                        Some("Claude") => claude_wins.push(w),
                        _ => {}
                    }
                }
                if !gemini_wins.is_empty() && !claude_wins.is_empty() {
                    return [gemini_wins, claude_wins]
                        .into_iter()
                        .filter_map(|wins| pool_reset(&wins, true))
                        .min();
                }
            }
            pool_reset(&windows, false)
        })
        .min()
}

/// Extracts `(weekly_or_primary_remaining_pct, session_5h_remaining_pct)` from the exact model pool
/// resolved by `routing::resolve_record_model_quota`, preserving `mq.remaining_pct` whenever any
/// binding window in that pool is depleted (`<= 1.0%`).
#[optimize(speed)]
fn extract_pool_gauges(
    acc: &AccountRecord,
    requested_model: Option<&str>,
    mq: &AccountModelQuota,
) -> PoolGauges {
    let weekly_only = acc.session_5h_mode() == Session5hMode::WeeklyOnly;
    if !mq.is_known {
        return PoolGauges {
            remaining_pct: None,
            session_5h_remaining_pct: None,
            has_session_5h_window: false,
        };
    }
    if weekly_only {
        return PoolGauges {
            remaining_pct: mq.remaining_pct.filter(|p| p.is_finite()),
            session_5h_remaining_pct: None,
            has_session_5h_window: false,
        };
    }

    let pool_windows = select_pool_windows(acc, requested_model, mq);
    let has_session_5h_window = pool_windows.iter().any(|w| is_primary_5h_window(w));
    if mq.depleted {
        let session_5h_remaining_pct = if has_session_5h_window {
            let mut min_5h: Option<f64> = None;
            for w in pool_windows.iter().filter(|w| is_primary_5h_window(w)) {
                let Some(p) = window_percent(w) else {
                    min_5h = None;
                    break;
                };
                min_5h = Some(match min_5h {
                    Some(cur) => cur.min(p),
                    None => p,
                });
            }
            min_5h
        } else {
            None
        };
        return PoolGauges {
            remaining_pct: mq.remaining_pct.filter(|p| p.is_finite()),
            session_5h_remaining_pct,
            has_session_5h_window,
        };
    }

    if pool_windows.is_empty() || pool_windows.iter().any(|w| window_percent(w).is_none()) {
        return PoolGauges {
            remaining_pct: None,
            session_5h_remaining_pct: None,
            has_session_5h_window,
        };
    }

    let session_5h_remaining_pct = pool_windows
        .iter()
        .filter(|w| is_primary_5h_window(w))
        .filter_map(|w| window_percent(w))
        .min_by(f64::total_cmp);

    let non_session_remaining_pct = pool_windows
        .iter()
        .filter(|w| !is_primary_5h_window(w))
        .filter_map(|w| window_percent(w))
        .min_by(f64::total_cmp);

    let remaining_pct = non_session_remaining_pct
        .or(session_5h_remaining_pct)
        .or_else(|| mq.remaining_pct.filter(|p| p.is_finite()));

    PoolGauges {
        remaining_pct,
        session_5h_remaining_pct,
        has_session_5h_window,
    }
}

fn active_banked_resets(
    acc: &AccountRecord,
    now: DateTime<Utc>,
) -> impl Iterator<Item = (&BankedResetCredit, Option<DateTime<Utc>>)> {
    acc.api_banked_resets
        .iter()
        .chain(&acc.manual_banked_resets)
        .filter_map(move |b| {
            let eff = advisor::banked_deadline(acc, b, now);
            if b.expires_at.is_some_and(|e| e <= now) || eff.is_some_and(|e| e <= now) {
                None
            } else {
                Some((b, eff))
            }
        })
}

fn earliest_expiring_banked_within(
    acc: &AccountRecord,
    now: DateTime<Utc>,
    within_hours: u32,
) -> Option<DateTime<Utc>> {
    if within_hours == 0 {
        return None;
    }
    // `normalized()` caps this as well, but the gate accepts any spec, and a lookahead too long for
    // chrono must not end up denying every reset.
    let hours = within_hours.min(MAX_BANKED_RESET_WITHIN_HOURS);
    let deadline = saturating_add_utc(now, Duration::hours(i64::from(hours)));
    active_banked_resets(acc, now)
        .filter_map(|(_, exp)| exp.filter(|&e| e > now && e <= deadline))
        .min()
}

fn earliest_banked_or_weekly_reset(acc: &AccountRecord, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let banked = active_banked_resets(acc, now).filter_map(|(_, exp)| exp.filter(|&t| t > now));
    let weekly = acc
        .windows
        .iter()
        .filter(|w| is_aggregate_weekly_window(w))
        .filter_map(|w| w.resets_at.filter(|&t| t > now));
    banked.chain(weekly).min()
}

fn has_matching_idle_5h_window(
    acc: &AccountRecord,
    requested_model: Option<&str>,
    mq: &AccountModelQuota,
    now: DateTime<Utc>,
) -> bool {
    if acc.is_weekly_only() {
        return false;
    }
    let idle = providers::find_idle_5h_windows(acc, now);
    if idle.is_empty() {
        return false;
    }
    if acc.provider == ProviderKind::Antigravity
        && requested_model.is_some()
        && let Some(pool_name @ ("Gemini" | "Claude")) = mq.pool_label.as_deref()
    {
        return idle.iter().any(|(id, label)| {
            let is_claude = has_word(id, "claude")
                || has_word(id, "3p")
                || has_word(label, "claude")
                || has_word(label, "3p")
                || model_scope(label).is_some();
            let is_gemini = has_word(id, "gemini") || has_word(label, "gemini");
            match pool_name {
                "Gemini" => is_gemini || !is_claude,
                "Claude" => is_claude || !is_gemini,
                _ => true,
            }
        });
    }
    true
}

#[optimize(speed)]
fn evaluate_candidate(
    acc: &AccountRecord,
    bot: &BotSpec,
    ctx: &GateContext<'_>,
    inactive_principal: bool,
    safety_margin_pct: f64,
    min_surplus_pct: f64,
    require_5h_headroom_pct: f64,
) -> (GateCandidateEval, Option<DateTime<Utc>>) {
    let has_invalid_policy = ctx.store.protected_capacity.iter().any(|p| {
        p.provider == acc.provider
            && p.protected_until.is_none_or(|end| end > ctx.now)
            && (!p.protected_pct.is_finite() || p.protected_pct < 0.0)
    });
    let raw_protected_pct =
        advisor::active_policy(&ctx.store.protected_capacity, acc.provider, ctx.now)
            .map_or(0.0, |p| p.protected_pct);
    let protected_pct_finite = !has_invalid_policy && raw_protected_pct.is_finite();
    let protected_pct = if protected_pct_finite {
        raw_protected_pct.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let raw_age_secs = acc
        .last_synced_at
        .map(|synced| (ctx.now - synced).num_seconds());
    let future_skewed = raw_age_secs.is_some_and(|age| age < -MAX_FUTURE_SYNC_SKEW_SECS);
    let quota_age_secs = raw_age_secs.map(|age| {
        if (-MAX_FUTURE_SYNC_SKEW_SECS..0).contains(&age) {
            0
        } else {
            age
        }
    });
    let requested_model = bot.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mq = resolve_record_model_quota(acc, requested_model);
    let gauges = extract_pool_gauges(acc, requested_model, &mq);
    let surplus_pct = gauges
        .remaining_pct
        .filter(|rem| rem.is_finite() && protected_pct_finite)
        .map(|rem| rem - protected_pct - safety_margin_pct)
        .filter(|s| s.is_finite());
    let tie_reset = earliest_banked_or_weekly_reset(acc, ctx.now);

    let deny = |reason: GateDenyReason, detail: String| {
        (
            GateCandidateEval {
                account_id: acc.id.clone(),
                label: acc.label.clone(),
                provider: acc.provider,
                remaining_pct: gauges.remaining_pct.filter(|v| v.is_finite()),
                protected_pct,
                safety_margin_pct,
                surplus_pct,
                session_5h_remaining_pct: gauges.session_5h_remaining_pct.filter(|v| v.is_finite()),
                quota_age_secs,
                admitted: false,
                deny_reason: Some(reason),
                detail,
            },
            tie_reset,
        )
    };

    // 0. Active-principal binding: the spawned CLI bills the active local login, never this account.
    if inactive_principal {
        return deny(
            GateDenyReason::NoMatchingAccounts,
            "Denied: account is not the active local CLI login for this provider".to_owned(),
        );
    }

    // 1. Freshness & sync error check (including future `last_synced_at` clock-skew guard)
    if acc.last_error.is_some() {
        let reason = if acc.last_synced_at.is_none() || !mq.is_known {
            GateDenyReason::UnknownQuota
        } else {
            GateDenyReason::StaleQuota
        };
        return deny(
            reason,
            "Denied: account has an unresolved quota sync error".to_owned(),
        );
    }
    let Some(age_secs) = quota_age_secs else {
        return deny(
            GateDenyReason::UnknownQuota,
            "Denied: account quota has never been synced".to_owned(),
        );
    };
    if future_skewed || age_secs < 0 {
        return deny(
            GateDenyReason::StaleQuota,
            format!(
                "Denied: quota sync timestamp is {}s in the future (clock skew); refresh required",
                age_secs.saturating_neg()
            ),
        );
    }
    if age_secs as u64 > bot.gate.max_quota_age_secs {
        return deny(
            GateDenyReason::StaleQuota,
            format!(
                "Denied: quota age {}s exceeds max {}s",
                age_secs, bot.gate.max_quota_age_secs
            ),
        );
    }
    if !protected_pct_finite {
        return deny(
            GateDenyReason::UnknownQuota,
            "Denied: protected capacity policy percentage is non-finite".to_owned(),
        );
    }

    // 2. Known & non-depleted model pool check (explicit Cook-Order trap prevention!)
    if !mq.is_known {
        return deny(
            GateDenyReason::UnknownQuota,
            "Denied: requested model quota pool is unknown".to_owned(),
        );
    }
    // A window that reset after the last sync still shows its pre-reset percentage; neither a
    // depletion verdict nor an admission may rely on it until a fresh sync lands.
    if reset_relevant_windows(acc, requested_model, &mq)
        .iter()
        .any(|w| is_unsynced_past_reset(w, acc, ctx.now))
    {
        return deny(
            GateDenyReason::StaleQuota,
            "Denied: quota window reset time has passed; awaiting post-reset sync".to_owned(),
        );
    }
    let Some(rem) = gauges.remaining_pct.filter(|v| v.is_finite()) else {
        return deny(
            GateDenyReason::UnknownQuota,
            "Denied: remaining quota percentage is unavailable".to_owned(),
        );
    };
    if mq.depleted || rem <= DEPLETED_PCT {
        let banked_cnt = active_banked_resets(acc, ctx.now).count();
        let shown_rem = mq.remaining_pct.filter(|v| v.is_finite()).unwrap_or(rem);
        let detail = if banked_cnt > 0 {
            format!(
                "Denied: quota depleted ({:.1}% <= {:.1}%); {} active banked reset(s) ignored to prevent Cook-Order trap",
                shown_rem,
                DEPLETED_PCT,
                banked_cnt
            )
        } else {
            format!(
                "Denied: quota depleted ({:.1}% <= {:.1}%)",
                shown_rem,
                DEPLETED_PCT
            )
        };
        return deny(GateDenyReason::QuotaDepletedOrBankedTrap, detail);
    }

    // 3. Protected capacity + safety margin + minimum surplus check (with explicit finite guards)
    let surplus = rem - protected_pct - safety_margin_pct;
    if !rem.is_finite() || !surplus.is_finite() || !protected_pct.is_finite() {
        return deny(
            GateDenyReason::UnknownQuota,
            "Denied: quota or surplus percentage is non-finite".to_owned(),
        );
    }
    if surplus <= EPSILON || surplus + EPSILON < min_surplus_pct {
        return deny(
            GateDenyReason::BelowProtectedCapacity,
            format!(
                "Denied: surplus {:.1}% below required {:.1}% (remaining {:.1}%, protected {:.1}%, margin {:.1}%)",
                surplus, min_surplus_pct, rem, protected_pct, safety_margin_pct
            ),
        );
    }

    // 4. 5h session headroom check (skipped on WeeklyOnly accounts)
    if acc.session_5h_mode() != Session5hMode::WeeklyOnly && gauges.has_session_5h_window {
        let Some(rem_5h) = gauges.session_5h_remaining_pct.filter(|v| v.is_finite()) else {
            return deny(
                GateDenyReason::UnknownQuota,
                "Denied: 5h session remaining percentage is unknown".to_owned(),
            );
        };
        let required_5h = require_5h_headroom_pct + safety_margin_pct;
        if !rem_5h.is_finite() || !required_5h.is_finite() {
            return deny(
                GateDenyReason::UnknownQuota,
                "Denied: 5h session headroom percentage is non-finite".to_owned(),
            );
        }
        if rem_5h + EPSILON < required_5h {
            return deny(
                GateDenyReason::Session5hHeadroomLow,
                format!(
                    "Denied: 5h session remaining {:.1}% below required {:.1}% (headroom {:.1}% + margin {:.1}%)",
                    rem_5h, required_5h, require_5h_headroom_pct, safety_margin_pct
                ),
            );
        }
    }

    // 5. QuotaTriggerMode condition check
    match &bot.gate.trigger {
        QuotaTriggerMode::ScheduleOnly => {}
        QuotaTriggerMode::Idle5h => {
            if !has_matching_idle_5h_window(acc, requested_model, &mq, ctx.now) {
                return deny(
                    GateDenyReason::TriggerConditionUnmet,
                    "Denied: no idle unstarted 5h session window available".to_owned(),
                );
            }
        }
        QuotaTriggerMode::ExpiringBankedReset { within_hours } => {
            if surplus <= EPSILON
                || earliest_expiring_banked_within(acc, ctx.now, *within_hours).is_none()
            {
                return deny(
                    GateDenyReason::TriggerConditionUnmet,
                    format!(
                        "Denied: no banked reset expiring within {}h",
                        within_hours
                    ),
                );
            }
        }
        QuotaTriggerMode::ExpiringApiCredit {
            within_days,
            min_remaining_usd,
        } => {
            let min_usd = if min_remaining_usd.is_finite() && *min_remaining_usd >= 0.0 {
                *min_remaining_usd
            } else {
                0.0
            };
            let max_days = i64::from(*within_days);
            // The local proxy bills the active API credit account, and only speaks OpenAI/Anthropic.
            let has_active_credit = ctx
                .api_credits
                .iter()
                .any(|s| s.provider == acc.provider && s.is_active_api_credit);
            let matched = acc.provider != ProviderKind::Antigravity
                && ctx.api_credits.iter().any(|s| {
                    s.account_id == acc.id
                        && s.provider == acc.provider
                        && s.has_key
                        && (!has_active_credit || s.is_active_api_credit)
                        && !s.exhausted
                        && !s.over_allowance
                        && s.remaining_usd.is_finite()
                        && s.remaining_usd > EPSILON
                        && s.remaining_usd + EPSILON >= min_usd
                        && s.days_until_expiry
                            .is_some_and(|days| (0..=max_days).contains(&days))
                });
            if !matched {
                return deny(
                    GateDenyReason::TriggerConditionUnmet,
                    format!(
                        "Denied: no non-exhausted API credit >= ${:.2} expiring within {}d",
                        min_usd, within_days
                    ),
                );
            }
        }
    }

    let detail = format!(
        "Admitted: {:.1}% remaining, +{:.1}% surplus (protected {:.1}%, margin {:.1}%)",
        rem, surplus, protected_pct, safety_margin_pct
    );

    (
        GateCandidateEval {
            account_id: acc.id.clone(),
            label: acc.label.clone(),
            provider: acc.provider,
            remaining_pct: gauges.remaining_pct,
            protected_pct,
            safety_margin_pct,
            surplus_pct: Some(surplus),
            session_5h_remaining_pct: gauges.session_5h_remaining_pct,
            quota_age_secs,
            admitted: true,
            deny_reason: None,
            detail,
        },
        tie_reset,
    )
}

fn compare_admitted_candidates(
    (a, a_tie): &(GateCandidateEval, Option<DateTime<Utc>>),
    (b, b_tie): &(GateCandidateEval, Option<DateTime<Utc>>),
) -> Ordering {
    let sa = a.surplus_pct.filter(|v| v.is_finite()).unwrap_or(0.0);
    let sb = b.surplus_pct.filter(|v| v.is_finite()).unwrap_or(0.0);
    if (sa - sb).abs() > EPSILON {
        return sa.total_cmp(&sb);
    }
    let tie_cmp = match (a_tie, b_tie) {
        (Some(ta), Some(tb)) => tb.cmp(ta),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    };
    tie_cmp.then_with(|| b.account_id.cmp(&a.account_id))
}

fn deny_reason_specificity(reason: GateDenyReason) -> u8 {
    match reason {
        GateDenyReason::TriggerConditionUnmet => 6,
        GateDenyReason::Session5hHeadroomLow => 5,
        GateDenyReason::BelowProtectedCapacity => 4,
        GateDenyReason::QuotaDepletedOrBankedTrap => 3,
        GateDenyReason::StaleQuota => 2,
        GateDenyReason::UnknownQuota => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BillingInfo, NewsSnapshot, ProtectedCapacityPolicy};
    use crate::bots::models::{ActiveHours, BotSchedule, QuotaGatePolicy};
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 14, 0, 0)
            .single()
            .expect("valid test timestamp")
    }

    fn weekly_window(remaining: f64, reset_in_hours: i64) -> QuotaWindow {
        QuotaWindow {
            id: "seven_day".to_owned(),
            label: "Weekly (7d)".to_owned(),
            remaining_percent: Some(remaining),
            used_percent: Some((100.0 - remaining).clamp(0.0, 100.0)),
            window_seconds: Some(604_800),
            resets_at: Some(now() + Duration::hours(reset_in_hours)),
            extra_note: None,
        }
    }

    fn session_5h_window(id: &str, remaining: f64, resets_at: Option<DateTime<Utc>>) -> QuotaWindow {
        QuotaWindow {
            id: id.to_owned(),
            label: "Session (5h)".to_owned(),
            remaining_percent: Some(remaining),
            used_percent: Some((100.0 - remaining).clamp(0.0, 100.0)),
            window_seconds: Some(18_000),
            resets_at,
            extra_note: None,
        }
    }

    fn banked_reset(id: &str, expires_in_hours: i64) -> BankedResetCredit {
        BankedResetCredit {
            id: id.to_owned(),
            label: format!("Banked Reset {id}"),
            expires_at: Some(now() + Duration::hours(expires_in_hours)),
            source: "api".to_owned(),
            grant_id: None,
            usable_now: Some(true),
            use_requires_limit: Some(true),
            effective_expires_at: None,
            cutoff_by_subscription: None,
            survival_policy: None,
            clears: Vec::new(),
        }
    }

    fn make_account(
        id: &str,
        provider: ProviderKind,
        source: AccountSource,
        plan: Option<&str>,
        windows: Vec<QuotaWindow>,
    ) -> AccountRecord {
        AccountRecord {
            id: id.to_owned(),
            provider,
            source,
            label: format!("{id}-label"),
            email: None,
            plan: plan.map(str::to_owned),
            native_app_note: None,
            preferred_browser: None,
            task_tags: Vec::new(),
            billing: BillingInfo::default(),
            manual_banked_resets: Vec::new(),
            api_banked_resets: Vec::new(),
            windows,
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: Some(now() - Duration::seconds(60)),
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: Vec::new(),
        }
    }

    fn default_bot() -> BotSpec {
        BotSpec {
            id: "bot-test".to_owned(),
            name: "Health Watch".to_owned(),
            enabled: true,
            cwd: "/tmp/repo".to_owned(),
            prompt: "cargo test".to_owned(),
            schedule: BotSchedule {
                timezone: "UTC".to_owned(),
                ..Default::default()
            },
            gate: QuotaGatePolicy::default(),
            ..Default::default()
        }
    }

    fn default_ctx<'a>(
        store: &'a PersistedStore,
        api_credits: &'a [ApiCreditAccountSummary],
    ) -> GateContext<'a> {
        GateContext {
            store,
            api_credits,
            now: now(),
            runs_today: 0,
            spend_today_usd: 0.0,
            is_running: false,
            backoff_until: None,
            bypass_schedule_checks: false,
        }
    }

    #[test]
    fn ended_subscriptions_cannot_run_or_supply_a_wake_time_even_with_fresh_quota() {
        let bot = default_bot();
        let mut acc = make_account("ended", ProviderKind::Codex, AccountSource::OAuth, Some("Pro"), vec![weekly_window(90.0, 48)]);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some("2026-12-18".into());
        let mut store = PersistedStore { accounts: vec![acc], ..Default::default() };
        let logins = LocalLogins::default();
        let gate = evaluate_gate_with_active(&bot, &default_ctx(&store, &[]), &logins);
        assert!(!gate.admitted);
        assert!(super::super::resolve_execution_target(&bot, &gate, &store, &logins).is_none());
        store.accounts[0].windows = vec![weekly_window(0.0, 48)];
        assert_eq!(earliest_quota_reset(&bot, &store, &logins, now()), None);
        store.accounts[0].billing.next_renewal_date = Some("2026-12-21".into());
        assert_eq!(earliest_quota_reset(&bot, &store, &logins, now()), None);
        store.accounts[0].billing.auto_renew = true;
        assert_eq!(earliest_quota_reset(&bot, &store, &logins, now()), Some(now() + Duration::hours(48)));
    }

    #[test]
    fn unmatched_live_logins_block_backups_but_logged_out_clis_keep_the_fallback() {
        use serde_json::json;
        let bot = default_bot();
        let mut backup = make_account("backup", ProviderKind::Codex, AccountSource::OAuth,
            Some("Pro"), vec![weekly_window(90.0, 48)]);
        backup.credentials = Some(crate::models::AccountCredentials {
            external_account_id: Some("saved".into()), ..Default::default()
        });
        let store = PersistedStore { accounts: vec![backup], ..Default::default() };
        let ctx = default_ctx(&store, &[]);
        let resolve = |auth: &serde_json::Value| resolve_local_logins(&store, Some(auth), &Default::default(), None);
        for auth in [
            json!({"tokens":{"account_id":"deleted"}}),
            json!({"OPENAI_API_KEY":"synthetic"}),
            json!({"auth_mode":"apikey","tokens":{"account_id":"saved"}}),
            json!({"tokens":{"access_token":"unattributed"}}),
        ] {
            let logins = resolve(&auth);
            assert_eq!(logins[&ProviderKind::Codex], LocalLogin::UnmatchedLocalLogin);
            let decision = evaluate_gate_with_active(&bot, &ctx, &logins);
            assert_eq!(decision.deny_reason, Some(GateDenyReason::NoMatchingAccounts));
            assert_eq!(earliest_quota_reset(&bot, &store, &logins, now()), None);
            assert!(super::super::resolve_execution_target(&bot, &decision, &store, &logins).is_none());
        }
        let logged_out = resolve(&json!({"tokens":null, "OPENAI_API_KEY":null}));
        assert!(logged_out.is_empty());
        assert!(evaluate_gate_with_active(&bot, &ctx, &logged_out).admitted);
        let saved = resolve(&json!({"auth_mode":"chatgpt","OPENAI_API_KEY":"old","tokens":{"account_id":"saved"}}));
        assert_eq!(saved[&ProviderKind::Codex], LocalLogin::Account("backup".into()));
        let other = resolve_local_logins(&store, None, &providers::claude::ActiveLocalIdentity {
            account_uuid: Some("deleted".into()), ..Default::default()
        }, Some("deleted@example.invalid"));
        assert_eq!(other[&ProviderKind::Claude], LocalLogin::UnmatchedLocalLogin);
        assert_eq!(other[&ProviderKind::Antigravity], LocalLogin::UnmatchedLocalLogin);
        assert!(evaluate_gate_with_active(&bot, &ctx, &other).admitted);
    }

    #[test]
    fn cook_order_trap_never_admits_zero_quota_account_with_expiring_banked_reset() {
        // Account A has 0% weekly quota and an imminent expiring Banked Reset (2h left).
        // `advisor::build_dashboard_at` ranks it #1 in Cook Order so a human redeems the reset.
        // Background bots MUST reject it with `QuotaDepletedOrBankedTrap`.
        let mut trap_acc = make_account(
            "acc-trap",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(0.0, 96)],
        );
        trap_acc.api_banked_resets.push(banked_reset("br-urgent", 2));

        let store_only_trap = PersistedStore {
            accounts: vec![trap_acc.clone()],
            ..Default::default()
        };
        let dash = advisor::build_dashboard_at(
            &store_only_trap,
            NewsSnapshot::default(),
            "en",
            now(),
        );
        assert_eq!(dash.recommendations.len(), 1);
        assert_eq!(dash.recommendations[0].account_id, "acc-trap");
        assert!(
            dash.recommendations[0].score >= 60.0,
            "Cook Order scores 0% + 2h expiring Banked Reset urgently: {}",
            dash.recommendations[0].score
        );

        // 1. Standard ScheduleOnly bot rejects the 0% + expiring Banked Reset account.
        let mut bot = default_bot();
        let ctx = default_ctx(&store_only_trap, &[]);
        let decision = evaluate_gate(&bot, &ctx);
        assert!(!decision.admitted);
        assert_eq!(
            decision.deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );
        assert!(decision.selected_account_id.is_none());
        assert_eq!(decision.candidates.len(), 1);
        assert_eq!(
            decision.candidates[0].deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );
        assert!(!decision.candidates[0].admitted);

        // 2. Even when trigger is `ExpiringBankedReset`, 0% (and 1.0%) quota is NEVER admitted.
        bot.gate.trigger = QuotaTriggerMode::ExpiringBankedReset { within_hours: 24 };
        let decision_trigger = evaluate_gate(&bot, &ctx);
        assert!(!decision_trigger.admitted);
        assert_eq!(
            decision_trigger.deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );

        let mut boundary_1pct = trap_acc.clone();
        boundary_1pct.windows = vec![weekly_window(1.0, 96)];
        let store_1pct = PersistedStore {
            accounts: vec![boundary_1pct],
            ..Default::default()
        };
        let decision_1pct = evaluate_gate(&default_bot(), &default_ctx(&store_1pct, &[]));
        assert!(!decision_1pct.admitted);
        assert_eq!(
            decision_1pct.deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );

        // 3. When paired with a healthy 65%-quota account (ranked #2 by Cook Order),
        //    evaluate_gate rejects `acc-trap` and selects `acc-healthy`.
        let healthy_acc = make_account(
            "acc-healthy",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(65.0, 120)],
        );
        let store_two = PersistedStore {
            accounts: vec![trap_acc, healthy_acc],
            ..Default::default()
        };
        let dash_two = advisor::build_dashboard_at(
            &store_two,
            NewsSnapshot::default(),
            "en",
            now(),
        );
        assert_eq!(
            dash_two.recommendations[0].account_id, "acc-trap",
            "Cook Order ranks trap #1 above healthy account"
        );

        let decision_two = evaluate_gate(&default_bot(), &default_ctx(&store_two, &[]));
        assert!(decision_two.admitted);
        assert_eq!(
            decision_two.selected_account_id.as_deref(),
            Some("acc-healthy")
        );
        assert_eq!(decision_two.selected_provider, Some(ProviderKind::Codex));
        assert_eq!(
            decision_two.candidates[0].deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );
        assert!(decision_two.candidates[1].admitted);
    }

    #[test]
    fn enforces_freshness_unknown_and_sync_error_denials() {
        let bot = default_bot(); // max_quota_age_secs = 900

        // Stale sync (901s > 900s)
        let mut stale = make_account(
            "acc-stale",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(90.0, 72)],
        );
        stale.last_synced_at = Some(now() - Duration::seconds(901));
        let store_stale = PersistedStore {
            accounts: vec![stale],
            ..Default::default()
        };
        let dec_stale = evaluate_gate(&bot, &default_ctx(&store_stale, &[]));
        assert!(!dec_stale.admitted);
        assert_eq!(dec_stale.deny_reason, Some(GateDenyReason::StaleQuota));
        assert_eq!(dec_stale.candidates[0].quota_age_secs, Some(901));
        for reason in [GateDenyReason::BotDisabled, GateDenyReason::AlreadyRunning, GateDenyReason::InBackoff,
            GateDenyReason::OutsideActiveHours, GateDenyReason::DailyRunCapReached, GateDenyReason::DailySpendCapReached] {
            let denied = GateDecision::deny(reason, dec_stale.candidates.clone(), now());
            assert!(stale_quota_accounts(&denied).is_empty());
        }
        for reason in [GateDenyReason::QuotaDepletedOrBankedTrap, GateDenyReason::BelowProtectedCapacity,
            GateDenyReason::Session5hHeadroomLow, GateDenyReason::TriggerConditionUnmet] {
            let denied = GateDecision::deny(reason, dec_stale.candidates.clone(), now());
            assert_eq!(stale_quota_accounts(&denied), ["acc-stale"]);
        }

        // Exact boundary (900s == 900s) passes
        let mut exact_age = store_stale.accounts[0].clone();
        exact_age.last_synced_at = Some(now() - Duration::seconds(900));
        let store_exact = PersistedStore {
            accounts: vec![exact_age],
            ..Default::default()
        };
        assert!(evaluate_gate(&bot, &default_ctx(&store_exact, &[])).admitted);

        // Never synced -> UnknownQuota
        let mut unsynced = store_exact.accounts[0].clone();
        unsynced.last_synced_at = None;
        let store_unsynced = PersistedStore {
            accounts: vec![unsynced],
            ..Default::default()
        };
        let dec_unsynced = evaluate_gate(&bot, &default_ctx(&store_unsynced, &[]));
        assert!(!dec_unsynced.admitted);
        assert_eq!(dec_unsynced.deny_reason, Some(GateDenyReason::UnknownQuota));

        // Unresolved sync error with cached windows -> StaleQuota
        let mut sync_err = store_exact.accounts[0].clone();
        sync_err.last_error = Some("HTTP 503 upstream unavailable".to_owned());
        let store_err = PersistedStore {
            accounts: vec![sync_err],
            ..Default::default()
        };
        let dec_err = evaluate_gate(&bot, &default_ctx(&store_err, &[]));
        assert!(!dec_err.admitted);
        assert_eq!(dec_err.deny_reason, Some(GateDenyReason::StaleQuota));

        // Incompatible model for provider -> UnknownQuota
        let mut mismatched_model_bot = default_bot();
        mismatched_model_bot.model = Some("claude-sonnet-4-5".to_owned());
        let dec_unknown_pool = evaluate_gate(&mismatched_model_bot, &default_ctx(&store_exact, &[]));
        assert!(!dec_unknown_pool.admitted);
        assert_eq!(
            dec_unknown_pool.deny_reason,
            Some(GateDenyReason::UnknownQuota)
        );
    }

    #[test]
    fn enforces_protected_capacity_safety_margin_and_min_surplus() {
        let bot = default_bot(); // safety_margin = 10%, min_surplus = 15%

        // Active ProtectedCapacityPolicy = 30% -> requires >= 30 + 10 + 15 = 55%
        let acc_54 = make_account(
            "acc-54",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Ultra"),
            vec![weekly_window(54.0, 96)],
        );
        let mut store = PersistedStore {
            accounts: vec![acc_54],
            protected_capacity: vec![ProtectedCapacityPolicy {
                provider: ProviderKind::Claude,
                protected_pct: 30.0,
                protected_until: Some(now() + Duration::hours(4)),
                note: Some("Reserved for interactive work".to_owned()),
            }],
            ..Default::default()
        };

        let denied = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(!denied.admitted);
        assert_eq!(
            denied.deny_reason,
            Some(GateDenyReason::BelowProtectedCapacity)
        );
        assert_eq!(denied.candidates[0].protected_pct, 30.0);
        assert_eq!(denied.candidates[0].surplus_pct, Some(14.0));

        // At 55.0%, surplus is 15.0% >= 15.0% -> admitted
        store.accounts[0].windows = vec![weekly_window(55.0, 96)];
        let admitted = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(admitted.admitted);
        assert_eq!(admitted.candidates[0].surplus_pct, Some(15.0));

        // Expired ProtectedCapacityPolicy (`protected_until <= now`) is no longer active
        store.accounts[0].windows = vec![weekly_window(35.0, 96)];
        store.protected_capacity[0].protected_until = Some(now());
        let after_expiry = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(after_expiry.admitted);
        assert_eq!(after_expiry.candidates[0].protected_pct, 0.0);
        assert_eq!(after_expiry.candidates[0].surplus_pct, Some(25.0));

        // Even when min_surplus_pct == 0.0, surplus must still be strictly > 0.0
        let mut zero_min_bot = default_bot();
        zero_min_bot.gate.min_surplus_pct = 0.0;
        zero_min_bot.gate.safety_margin_pct = 10.0;
        store.protected_capacity[0].protected_until = None; // 30% active
        store.accounts[0].windows = vec![weekly_window(40.0, 96)]; // surplus == 0.0
        let zero_surplus = evaluate_gate(&zero_min_bot, &default_ctx(&store, &[]));
        assert!(!zero_surplus.admitted);
        assert_eq!(
            zero_surplus.deny_reason,
            Some(GateDenyReason::BelowProtectedCapacity)
        );
    }

    #[test]
    fn spark_session_counts_towards_the_reserve_at_launch() {
        let mut weekly = weekly_window(90., 24);
        weekly.id = "codex-add-spark-weekly".into();
        let acc = make_account("a", ProviderKind::Codex, AccountSource::OAuth, None,
            vec![session_5h_window("codex-add-spark", 25., None), weekly]);
        let mut store = PersistedStore { accounts: vec![acc], ..Default::default() };
        let bot = BotSpec { model: Some("spark".into()), ..default_bot() };
        assert!(above_reserve(&store, &store.accounts[0], &bot, now()));
        store.protected_capacity.push(ProtectedCapacityPolicy {
            provider: ProviderKind::Codex, protected_pct: 30., protected_until: None, note: None,
        });
        assert!(!above_reserve(&store, &store.accounts[0], &bot, now()));
        assert_eq!(evaluate_gate(&bot, &default_ctx(&store, &[])).deny_reason, Some(GateDenyReason::BelowProtectedCapacity));
    }

    #[test]
    fn enforces_bot_level_preconditions_in_strict_order_and_active_hours_bypass() {
        // now() is 2026-12-20T14:00:00Z (14:00 UTC)
        let store = PersistedStore {
            accounts: vec![make_account(
                "acc-1",
                ProviderKind::Codex,
                AccountSource::OAuth,
                Some("Pro"),
                vec![weekly_window(90.0, 72)],
            )],
            ..Default::default()
        };

        let mut bot = default_bot();
        bot.enabled = false;
        bot.schedule.timezone = "UTC".to_owned();
        bot.schedule.active_hours = Some(ActiveHours {
            start_hour: 22,
            end_hour: 6,
        }); // 14:00 UTC is outside 22..06
        bot.gate.max_runs_per_day = 3;
        bot.gate.max_daily_spend_usd = Some(2.50);

        let mut ctx = GateContext {
            store: &store,
            api_credits: &[],
            now: now(),
            runs_today: 3,
            spend_today_usd: 2.50,
            is_running: true,
            backoff_until: Some(now() + Duration::minutes(10)),
            bypass_schedule_checks: false,
        };

        // 1. disabled
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::BotDisabled)
        );
        bot.enabled = true;

        // 2. already running
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::AlreadyRunning)
        );
        ctx.is_running = false;

        // 3. backoff_until > now
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::InBackoff)
        );
        ctx.backoff_until = Some(now()); // expired backoff at `now` passes

        // 4. outside active hours (unless bypass_schedule_checks)
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::OutsideActiveHours)
        );
        ctx.bypass_schedule_checks = true;

        // 5. daily run cap
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::DailyRunCapReached)
        );
        ctx.runs_today = 2;

        // 6. daily spend cap
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::DailySpendCapReached)
        );
        ctx.spend_today_usd = 2.49;

        // All preconditions satisfied (with bypass_schedule_checks = true)
        let admitted = evaluate_gate(&bot, &ctx);
        assert!(admitted.admitted);
        assert_eq!(admitted.selected_account_id.as_deref(), Some("acc-1"));

        // Asia/Seoul (+09:00): 14:00 UTC == 23:00 KST, which IS inside 22..06 overnight window!
        ctx.bypass_schedule_checks = false;
        bot.schedule.timezone = "Asia/Seoul".to_owned();
        assert!(evaluate_gate(&bot, &ctx).admitted);
    }

    #[test]
    fn enforces_5h_headroom_on_capped_plans_and_skips_on_weekly_only_plans() {
        let bot = default_bot(); // require_5h_headroom = 10%, safety_margin = 10% -> needs >= 20% 5h

        // Capped Claude Max 5x with 85% weekly, 15% 5h -> denied with Session5hHeadroomLow
        let capped_low = make_account(
            "claude-capped",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Max 5x"),
            vec![
                session_5h_window("five_hour", 15.0, Some(now() + Duration::hours(2))),
                weekly_window(85.0, 96),
            ],
        );
        assert_eq!(capped_low.session_5h_mode(), Session5hMode::Capped);
        let store_low = PersistedStore {
            accounts: vec![capped_low],
            ..Default::default()
        };
        let dec_low = evaluate_gate(&bot, &default_ctx(&store_low, &[]));
        assert!(!dec_low.admitted);
        assert_eq!(
            dec_low.deny_reason,
            Some(GateDenyReason::Session5hHeadroomLow)
        );
        assert_eq!(dec_low.candidates[0].remaining_pct, Some(85.0));
        assert_eq!(dec_low.candidates[0].session_5h_remaining_pct, Some(15.0));

        // Capped Claude Max 5x with 20% 5h -> admitted
        let mut store_ok = store_low;
        store_ok.accounts[0].windows[0].remaining_percent = Some(20.0);
        assert!(evaluate_gate(&bot, &default_ctx(&store_ok, &[])).admitted);

        // A depleted session makes remaining_pct the pool minimum despite 85% weekly.
        store_ok.accounts[0].windows[0] = session_5h_window("five_hour", 0.0, Some(now() + Duration::hours(2)));
        let depleted = evaluate_gate(&bot, &default_ctx(&store_ok, &[]));
        assert!(!depleted.admitted);
        assert_eq!(depleted.candidates[0].remaining_pct, Some(0.0));
        assert_eq!(depleted.candidates[0].session_5h_remaining_pct, Some(0.0));

        // WeeklyOnly Claude Ultra & Codex Pro Max skip 5h headroom even when manual-session is 5%
        let claude_ultra = make_account(
            "claude-ultra",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Ultra"),
            vec![
                session_5h_window("manual-session", 5.0, None),
                weekly_window(80.0, 96),
            ],
        );
        assert_eq!(claude_ultra.session_5h_mode(), Session5hMode::WeeklyOnly);

        let codex_promax = make_account(
            "codex-promax",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro Max"),
            vec![
                session_5h_window("manual-session", 0.0, None),
                weekly_window(70.0, 96),
            ],
        );
        assert_eq!(codex_promax.session_5h_mode(), Session5hMode::WeeklyOnly);

        for acc in [claude_ultra, codex_promax] {
            let store = PersistedStore {
                accounts: vec![acc],
                ..Default::default()
            };
            let dec = evaluate_gate(&bot, &default_ctx(&store, &[]));
            assert!(dec.admitted);
            assert_eq!(dec.candidates[0].session_5h_remaining_pct, None);
        }
    }

    #[test]
    fn enforces_manual_account_opt_in_and_provider_account_filters() {
        let manual_acc = make_account(
            "manual-1",
            ProviderKind::Claude,
            AccountSource::Manual,
            Some("Ultra"),
            vec![weekly_window(90.0, 72)],
        );
        let store = PersistedStore {
            accounts: vec![manual_acc],
            ..Default::default()
        };

        let mut bot = default_bot();
        let denied = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(!denied.admitted);
        assert_eq!(
            denied.deny_reason,
            Some(GateDenyReason::NoMatchingAccounts)
        );
        assert!(denied.candidates.is_empty());

        bot.gate.allow_manual_accounts = true;
        let allowed = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(allowed.admitted);
        assert_eq!(allowed.selected_account_id.as_deref(), Some("manual-1"));

        // Provider mismatch -> NoMatchingAccounts
        bot.provider = Some(ProviderKind::Codex);
        assert_eq!(
            evaluate_gate(&bot, &default_ctx(&store, &[])).deny_reason,
            Some(GateDenyReason::NoMatchingAccounts)
        );
    }

    #[test]
    fn trigger_modes_idle_5h_expiring_banked_reset_and_expiring_api_credit() {
        // 1. Idle5h: requires unstarted 5h window (>= 99%, resets_at None or <= now) on non-WeeklyOnly
        let mut idle_bot = default_bot();
        idle_bot.gate.trigger = QuotaTriggerMode::Idle5h;

        let active_5h_acc = make_account(
            "claude-active-5h",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Max 5x"),
            vec![
                session_5h_window("five_hour", 100.0, Some(now() + Duration::hours(3))),
                weekly_window(85.0, 96),
            ],
        );
        let weekly_only_acc = make_account(
            "codex-weekly",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(90.0, 96)],
        );
        let store_unmet = PersistedStore {
            accounts: vec![active_5h_acc, weekly_only_acc],
            ..Default::default()
        };
        let dec_idle_unmet = evaluate_gate(&idle_bot, &default_ctx(&store_unmet, &[]));
        assert!(!dec_idle_unmet.admitted);
        assert_eq!(
            dec_idle_unmet.deny_reason,
            Some(GateDenyReason::TriggerConditionUnmet)
        );

        let idle_5h_acc = make_account(
            "claude-idle-5h",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Max 5x"),
            vec![
                session_5h_window("five_hour", 100.0, None),
                weekly_window(85.0, 96),
            ],
        );
        let store_idle_ok = PersistedStore {
            accounts: vec![idle_5h_acc],
            ..Default::default()
        };
        let dec_idle_ok = evaluate_gate(&idle_bot, &default_ctx(&store_idle_ok, &[]));
        assert!(dec_idle_ok.admitted);
        assert_eq!(
            dec_idle_ok.selected_account_id.as_deref(),
            Some("claude-idle-5h")
        );

        // 2. ExpiringBankedReset { within_hours: 24 }
        let mut banked_bot = default_bot();
        banked_bot.gate.trigger = QuotaTriggerMode::ExpiringBankedReset { within_hours: 24 };

        let mut far_banked = make_account(
            "codex-far",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(75.0, 96)],
        );
        far_banked.api_banked_resets.push(banked_reset("br-far", 48));
        let store_far = PersistedStore {
            accounts: vec![far_banked.clone()],
            ..Default::default()
        };
        assert_eq!(
            evaluate_gate(&banked_bot, &default_ctx(&store_far, &[])).deny_reason,
            Some(GateDenyReason::TriggerConditionUnmet)
        );

        let mut soon_banked = far_banked;
        soon_banked.id = "codex-soon".to_owned();
        soon_banked.manual_banked_resets.push(banked_reset("br-soon", 18));
        let store_soon = PersistedStore {
            accounts: vec![soon_banked],
            ..Default::default()
        };
        let dec_banked_ok = evaluate_gate(&banked_bot, &default_ctx(&store_soon, &[]));
        assert!(dec_banked_ok.admitted);
        assert_eq!(
            dec_banked_ok.selected_account_id.as_deref(),
            Some("codex-soon")
        );

        // 3. ExpiringApiCredit { within_days: 7, min_remaining_usd: 5.0 }
        let mut credit_bot = default_bot();
        credit_bot.gate.trigger = QuotaTriggerMode::ExpiringApiCredit {
            within_days: 7,
            min_remaining_usd: 5.0,
        };
        let credit_acc = make_account(
            "codex-credit",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(80.0, 96)],
        );
        let store_credit = PersistedStore {
            accounts: vec![credit_acc],
            ..Default::default()
        };

        let make_credit = |remaining_usd: f64, days: Option<i64>, exhausted: bool| {
            ApiCreditAccountSummary {
                account_id: "codex-credit".to_owned(),
                provider: ProviderKind::Codex,
                has_key: true,
                has_admin_key: false,
                is_active_api_credit: true,
                monthly_allowance_usd: 25.0,
                spent_usd: (25.0 - remaining_usd).max(0.0),
                remaining_usd,
                balance_source: "local_estimate".to_owned(),
                live_synced_at: None,
                resets_monthly: true,
                next_expiry_iso: Some("2026-12-25".to_owned()),
                days_until_expiry: days,
                exhausted,
                over_allowance: false,
                verified_models: Vec::new(),
            }
        };

        // Exhausted, low balance ($4.50), or too far out (10d) -> TriggerConditionUnmet
        for bad in [
            make_credit(12.0, Some(3), true),
            make_credit(4.5, Some(3), false),
            make_credit(12.0, Some(10), false),
            make_credit(12.0, Some(-1), false),
        ] {
            let dec = evaluate_gate(&credit_bot, &default_ctx(&store_credit, &[bad]));
            assert!(!dec.admitted);
            assert_eq!(dec.deny_reason, Some(GateDenyReason::TriggerConditionUnmet));
        }

        // Valid expiring credit ($12.00 remaining, 0 days = expires today) -> Admitted
        let valid_credit = [make_credit(12.0, Some(0), false)];
        let dec_credit_ok = evaluate_gate(&credit_bot, &default_ctx(&store_credit, &valid_credit));
        assert!(dec_credit_ok.admitted);
        assert_eq!(
            dec_credit_ok.selected_account_id.as_deref(),
            Some("codex-credit")
        );
    }

    #[test]
    fn expiring_reset_trigger_sees_claude_forfeiture_before_nominal_expiry() {
        let mut acc = make_account("ending", ProviderKind::Claude, AccountSource::OAuth, Some("Pro"), vec![]);
        acc.billing.auto_renew = false;
        acc.billing.next_renewal_date = Some("2026-12-21".into());
        let end = advisor::subscription_end_at(&acc.billing, now()).unwrap();
        acc.api_banked_resets.push(banked_reset("later", 120));
        assert_eq!(earliest_expiring_banked_within(&acc, end - Duration::hours(1), 2), Some(end));
        assert_eq!(earliest_expiring_banked_within(&acc, end, 168), None);
        // An older editor may have copied the previous cutoff to a manual reset.
        let mut saved = acc.api_banked_resets.pop().unwrap();
        saved.effective_expires_at = Some(end);
        saved.cutoff_by_subscription = Some(true);
        acc.manual_banked_resets.push(saved);
        acc.billing.auto_renew = true;
        assert_eq!(earliest_expiring_banked_within(&acc, end, 168), Some(now() + Duration::hours(120)));
        acc.billing.auto_renew = false;
        acc.provider = ProviderKind::Codex;
        assert_eq!(earliest_expiring_banked_within(&acc, end - Duration::hours(1), 2), None);
    }

    #[test]
    fn oversized_banked_reset_lookahead_admits_instead_of_overflowing() {
        // A spec that never went through the clamp in `QuotaGatePolicy::normalized`.
        let mut bot = default_bot();
        bot.gate.trigger = QuotaTriggerMode::ExpiringBankedReset {
            within_hours: u32::MAX,
        };
        let mut acc = make_account(
            "codex-banked",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(75.0, 96)],
        );
        acc.api_banked_resets.push(banked_reset("br-far", 24 * 30));
        let store = PersistedStore {
            accounts: vec![acc.clone()],
            ..Default::default()
        };
        let decision = evaluate_gate(&bot, &default_ctx(&store, &[]));
        assert!(decision.admitted, "{decision:?}");
        assert_eq!(
            decision.selected_account_id.as_deref(),
            Some("codex-banked")
        );

        // The lookahead itself saturates where `now + within_hours` leaves chrono's range.
        let (first, last) = (DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC);
        acc.api_banked_resets[0].expires_at = Some(last);
        let within = |now| earliest_expiring_banked_within(&acc, now, u32::MAX);
        assert_eq!(within(last - Duration::hours(1)), Some(last));
        assert_eq!(within(last), None, "already expired");
        assert_eq!(within(first), None, "further away than the cap");
    }

    #[test]
    fn gate_survives_clocks_at_both_ends_of_chronos_range() {
        let triggers = [
            QuotaTriggerMode::ScheduleOnly,
            QuotaTriggerMode::Idle5h,
            QuotaTriggerMode::ExpiringBankedReset {
                within_hours: u32::MAX,
            },
            QuotaTriggerMode::ExpiringApiCredit {
                within_days: u32::MAX,
                min_remaining_usd: 0.0,
            },
        ];
        let clocks = [DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC];
        for (now, resets_at) in clocks.into_iter().flat_map(|c| clocks.map(|r| (c, r))) {
            let session = session_5h_window("five_hour", 100.0, Some(resets_at));
            let weekly = QuotaWindow {
                resets_at: Some(resets_at),
                ..weekly_window(0.5, 96)
            };
            let mut acc = make_account(
                "claude-extreme",
                ProviderKind::Claude,
                AccountSource::OAuth,
                Some("Max 5x"),
                vec![session, weekly],
            );
            acc.last_synced_at = Some(now);
            acc.api_banked_resets.push(BankedResetCredit {
                expires_at: Some(resets_at),
                ..banked_reset("br-extreme", 1)
            });
            let store = PersistedStore {
                accounts: vec![acc],
                ..Default::default()
            };
            for trigger in triggers.clone() {
                let mut bot = default_bot();
                bot.gate.trigger = trigger;
                let ctx = GateContext {
                    now,
                    backoff_until: Some(resets_at),
                    ..default_ctx(&store, &[])
                };
                // Nothing left on the weekly window, so whatever the clock says this stays closed.
                assert!(!evaluate_gate(&bot, &ctx).admitted);
                let reset = earliest_quota_reset(&bot, &store, &LocalLogins::new(), now);
                assert!(reset.is_none_or(|at| at >= now));
            }
        }
    }

    #[test]
    fn selects_highest_surplus_and_breaks_ties_by_earliest_expiry_or_reset() {
        let bot = default_bot(); // safety_margin = 10%, min_surplus = 15%

        // Acc A: 70% remaining, 0% protected -> 60% surplus, resets in 72h
        let acc_a = make_account(
            "acc-a",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(70.0, 72)],
        );
        // Acc B: 85% remaining, 30% protected -> 45% surplus, resets in 12h
        let acc_b = make_account(
            "acc-b",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Ultra"),
            vec![weekly_window(85.0, 12)],
        );
        let store_surplus = PersistedStore {
            accounts: vec![acc_b, acc_a.clone()],
            protected_capacity: vec![ProtectedCapacityPolicy {
                provider: ProviderKind::Claude,
                protected_pct: 30.0,
                protected_until: None,
                note: None,
            }],
            ..Default::default()
        };
        // Acc A wins on higher surplus (60% > 45%)
        let dec_surplus = evaluate_gate(&bot, &default_ctx(&store_surplus, &[]));
        assert!(dec_surplus.admitted);
        assert_eq!(dec_surplus.selected_account_id.as_deref(), Some("acc-a"));

        // Tie-break: Acc C also has 70% remaining (60% surplus) on Codex, with an expiring banked reset in 8h (< 72h)
        let mut acc_c = make_account(
            "acc-c",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Pro"),
            vec![weekly_window(70.0, 96)],
        );
        acc_c.api_banked_resets.push(banked_reset("br-tie", 8));

        let store_tie = PersistedStore {
            accounts: vec![acc_a, acc_c],
            ..Default::default()
        };
        let dec_tie = evaluate_gate(&bot, &default_ctx(&store_tie, &[]));
        assert!(dec_tie.admitted);
        assert_eq!(dec_tie.selected_account_id.as_deref(), Some("acc-c"));
    }

    #[test]
    fn nan_binding_window_recovers_from_used_percent_or_fails_closed_unknown_quota() {
        let bot = default_bot();

        // 1. seven_day = NaN (used_percent = None) + five_hour = 85% -> fail closed with UnknownQuota
        let mut nan_weekly = make_account(
            "codex-nan-weekly",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Plus"),
            vec![
                QuotaWindow {
                    id: "seven_day".to_owned(),
                    label: "Weekly (7d)".to_owned(),
                    remaining_percent: Some(f64::NAN),
                    used_percent: None,
                    window_seconds: Some(604_800),
                    resets_at: Some(now() + Duration::hours(96)),
                    extra_note: None,
                },
                session_5h_window("five_hour", 85.0, Some(now() + Duration::hours(3))),
            ],
        );
        let store_nan = PersistedStore {
            accounts: vec![nan_weekly.clone()],
            ..Default::default()
        };
        let dec_nan = evaluate_gate(&bot, &default_ctx(&store_nan, &[]));
        assert!(!dec_nan.admitted);
        assert_eq!(dec_nan.deny_reason, Some(GateDenyReason::UnknownQuota));
        assert_eq!(dec_nan.candidates[0].remaining_pct, None);

        // 2. seven_day = NaN with finite used_percent = Some(95.0) -> recovers 5.0% -> BelowProtectedCapacity
        nan_weekly.windows[0].used_percent = Some(95.0);
        let store_recovered = PersistedStore {
            accounts: vec![nan_weekly],
            ..Default::default()
        };
        let dec_recovered = evaluate_gate(&bot, &default_ctx(&store_recovered, &[]));
        assert!(!dec_recovered.admitted);
        assert_eq!(
            dec_recovered.deny_reason,
            Some(GateDenyReason::BelowProtectedCapacity)
        );
        assert_eq!(dec_recovered.candidates[0].remaining_pct, Some(5.0));

        // 3. WeeklyOnly Claude with seven_day = 85% and seven_day_opus = NaN for Opus -> UnknownQuota
        let claude_opus_nan = make_account(
            "claude-opus-nan",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Ultra"),
            vec![
                weekly_window(85.0, 96),
                QuotaWindow {
                    id: "seven_day_opus".to_owned(),
                    label: "Opus Weekly".to_owned(),
                    remaining_percent: Some(f64::NAN),
                    used_percent: None,
                    window_seconds: Some(604_800),
                    resets_at: Some(now() + Duration::hours(96)),
                    extra_note: None,
                },
            ],
        );
        let store_opus = PersistedStore {
            accounts: vec![claude_opus_nan],
            ..Default::default()
        };
        let mut opus_bot = default_bot();
        opus_bot.provider = Some(ProviderKind::Claude);
        opus_bot.model = Some("claude-opus-4-6".to_owned());
        let dec_opus = evaluate_gate(&opus_bot, &default_ctx(&store_opus, &[]));
        assert!(!dec_opus.admitted);
        assert_eq!(dec_opus.deny_reason, Some(GateDenyReason::UnknownQuota));

        // 4. Depleted seven_day = 0.0% (+ banked reset) with NaN five_hour stays QuotaDepletedOrBankedTrap
        let mut depleted_with_nan_5h = make_account(
            "codex-depleted-nan5h",
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("Plus"),
            vec![
                weekly_window(0.0, 96),
                QuotaWindow {
                    id: "five_hour".to_owned(),
                    label: "Session (5h)".to_owned(),
                    remaining_percent: Some(f64::NAN),
                    used_percent: None,
                    window_seconds: Some(18_000),
                    resets_at: None,
                    extra_note: None,
                },
            ],
        );
        depleted_with_nan_5h
            .api_banked_resets
            .push(banked_reset("br-1", 2));
        let store_dep = PersistedStore {
            accounts: vec![depleted_with_nan_5h],
            ..Default::default()
        };
        let dec_dep = evaluate_gate(&bot, &default_ctx(&store_dep, &[]));
        assert!(!dec_dep.admitted);
        assert_eq!(
            dec_dep.deny_reason,
            Some(GateDenyReason::QuotaDepletedOrBankedTrap)
        );
    }

    #[test]
    fn daily_spend_cap_enforces_ieee754_epsilon_and_fails_closed_on_invalid_cap() {
        let store = PersistedStore {
            accounts: vec![make_account(
                "acc-spend",
                ProviderKind::Codex,
                AccountSource::OAuth,
                Some("Pro"),
                vec![weekly_window(90.0, 72)],
            )],
            ..Default::default()
        };

        // 0.1 + 0.7 == 0.7999999999999999 in IEEE-754 f64; must still hit 0.80 spend cap!
        let mut bot = default_bot();
        bot.gate.max_daily_spend_usd = Some(0.80);
        let mut ctx = default_ctx(&store, &[]);
        ctx.spend_today_usd = 0.1_f64 + 0.7_f64;
        assert!(ctx.spend_today_usd < 0.80);
        let dec_boundary = evaluate_gate(&bot, &ctx);
        assert!(!dec_boundary.admitted);
        assert_eq!(
            dec_boundary.deny_reason,
            Some(GateDenyReason::DailySpendCapReached)
        );

        // Non-finite or negative max_daily_spend_usd must fail closed (DailySpendCapReached), never unlimited!
        ctx.spend_today_usd = 0.0;
        for bad_cap in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, -1.0] {
            if bad_cap == f64::INFINITY {
                continue;
            }
            bot.gate.max_daily_spend_usd = Some(bad_cap);
            let dec = evaluate_gate(&bot, &ctx);
            assert!(
                !dec.admitted,
                "expected bad max_daily_spend_usd={bad_cap} to fail closed"
            );
            assert_eq!(dec.deny_reason, Some(GateDenyReason::DailySpendCapReached));
        }
        bot.gate.max_daily_spend_usd = Some(f64::INFINITY);
        assert_eq!(
            evaluate_gate(&bot, &ctx).deny_reason,
            Some(GateDenyReason::DailySpendCapReached)
        );
    }

    #[test]
    fn p2_nan_protected_capacity_and_future_last_synced_at_clock_skew_fail_closed() {
        let bot = default_bot();

        // 1. NaN protected_pct in ProtectedCapacityPolicy must fail closed with UnknownQuota (never admit!)
        let healthy = make_account(
            "acc-nan-prot",
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Ultra"),
            vec![weekly_window(90.0, 96)],
        );
        let store_nan_prot = PersistedStore {
            accounts: vec![healthy.clone()],
            protected_capacity: vec![ProtectedCapacityPolicy {
                provider: ProviderKind::Claude,
                protected_pct: f64::NAN,
                protected_until: None,
                note: None,
            }],
            ..Default::default()
        };
        let dec_nan_prot = evaluate_gate(&bot, &default_ctx(&store_nan_prot, &[]));
        assert!(
            !dec_nan_prot.admitted,
            "NaN protected_pct must never bypass positive deny checks"
        );
        assert_eq!(dec_nan_prot.deny_reason, Some(GateDenyReason::UnknownQuota));

        // 2. Future-skewed `last_synced_at` (> 60s ahead of `now`) must fail closed with StaleQuota
        let mut skewed = healthy.clone();
        skewed.last_synced_at = Some(now() + Duration::minutes(10));
        let store_skewed = PersistedStore {
            accounts: vec![skewed],
            ..Default::default()
        };
        let dec_skewed = evaluate_gate(&bot, &default_ctx(&store_skewed, &[]));
        assert!(!dec_skewed.admitted);
        assert_eq!(dec_skewed.deny_reason, Some(GateDenyReason::StaleQuota));

        // Sub-minute jitter (+15s) is clamped to 0s and still admitted cleanly
        let mut jitter = healthy;
        jitter.last_synced_at = Some(now() + Duration::seconds(15));
        let store_jitter = PersistedStore {
            accounts: vec![jitter],
            ..Default::default()
        };
        let dec_jitter = evaluate_gate(&bot, &default_ctx(&store_jitter, &[]));
        assert!(dec_jitter.admitted);
        assert_eq!(dec_jitter.candidates[0].quota_age_secs, Some(0));
    }
}
