//! Shared quota reconciliation, execution preflight and forward projections.
use crate::{advisor, models::*};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

const EMPTY_PCT: f64 = 1.0;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingQuery {
    pub task: Option<String>,
    pub model: Option<String>,
    #[serde(alias = "duration")]
    pub duration_mins: Option<u32>,
    pub provider: Option<ProviderKind>,
    #[serde(alias = "fallback")]
    pub allow_fallback: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct AccountModelQuota {
    pub remaining_pct: Option<f64>,
    pub pool_label: Option<String>,
    pub is_known: bool,
    pub depleted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapacityPrediction {
    pub duration_mins: u32,
    pub interruption_risk: String,
    pub confidence: String,
    pub estimated_burn_pct: Option<f64>,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExecutionPlan {
    pub selected: Option<BurnRecommendation>,
    pub matched_task: bool,
    pub fallback_used: bool,
    pub ready_to_launch: bool,
    pub required_action: Option<String>,
    pub blocking_reason: Option<String>,
    pub alternative: Option<BurnRecommendation>,
    pub capacity_prediction: Option<CapacityPrediction>,
    pub model_pool: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SequencerChannelPreview {
    pub provider: ProviderKind,
    pub session_5h_pct: Option<f64>,
    pub weekly_7d_pct: Option<f64>,
    pub resets_within_offset: bool,
    pub next_reset_label: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SequencerSimulation {
    pub offset_mins: i64,
    pub simulated_at: DateTime<Utc>,
    pub top_recommendation: Option<BurnRecommendation>,
    pub channels: Vec<SequencerChannelPreview>,
    pub events_crossed: Vec<String>,
    pub assumption_note: String,
}

fn percent_at(w: &QuotaWindow, now: Option<DateTime<Utc>>) -> Option<f64> {
    match now {
        Some(t) => w.effective_remaining_pct_at(t),
        None => w.raw_remaining_pct(),
    }
}

fn word(text: &str, needle: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|s| s.eq_ignore_ascii_case(needle))
}

fn tagged(w: &QuotaWindow, name: &str) -> bool {
    word(&w.id, name) || word(&w.label, name)
}

fn scope(text: &str) -> Option<&'static str> {
    ["opus", "sonnet", "haiku", "fable"]
        .into_iter()
        .find(|s| word(text, s))
}

// A session limit and a weekly limit in the same pool are simultaneous constraints.
// Across independent Antigravity pools, prefer a usable first-party pool.
#[derive(Default)]
struct Pool<'a> {
    label: Option<&'static str>,
    windows: Vec<&'a QuotaWindow>,
    now: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SwitchLimit<'a> {
    pub percent: u8,
    pub window: &'a QuotaWindow,
}

pub(crate) struct SwitchQuota<'a> {
    pub limit: Option<SwitchLimit<'a>>,
    pub lowest: Option<SwitchLimit<'a>>,
    pub remaining: Option<f64>,
}

// AccountCard hides resetting meters and displays positive fractions below one as <1%.
fn switch_reading(w: &QuotaWindow, now: Option<DateTime<Utc>>) -> Option<f64> {
    w.remaining_percent.filter(|n| (0.0..=100.0).contains(n) && !now.is_some_and(|t| w.is_elapsed_at(t) && *n < 99.0))
}

pub(crate) fn displayed_percent(raw: f64) -> u8 {
    if raw > 0.0 && raw < 1.0 { 1 } else { raw.round() as u8 }
}

impl SwitchLimit<'_> {
    pub fn display(self) -> String {
        if self.window.remaining_percent.is_some_and(|p| p > 0.0 && p < 1.0) { "<1%".into() }
        else { format!("{}%", self.percent) }
    }
}

impl<'a> Pool<'a> {
    fn switch_remaining(&self) -> Option<f64> {
        self.windows.iter().map(|w| switch_reading(w, self.now)).try_fold(100.0_f64, |n, p| Some(n.min(p?)))
            .filter(|_| !self.windows.is_empty())
    }

    fn lowest_meter(&self) -> Option<SwitchLimit<'a>> {
        self.windows.iter().copied().filter_map(|window| {
            let raw = switch_reading(window, self.now)?;
            let percent = displayed_percent(raw);
            Some(SwitchLimit { percent, window })
        }).min_by_key(|m| (m.percent, &m.window.id))
    }

    fn switch_quota(&self, threshold: u8) -> SwitchQuota<'a> {
        let meter = self.lowest_meter();
        SwitchQuota {
            limit: meter.filter(|m| m.percent <= threshold),
            lowest: meter,
            remaining: self.switch_remaining(),
        }
    }

    fn remaining(&self) -> Option<f64> {
        if self.windows.is_empty() {
            return None;
        }
        let mut min_pct: Option<f64> = None;
        for w in &self.windows {
            let p = percent_at(w, self.now)?;
            min_pct = Some(match min_pct {
                Some(cur) => cur.min(p),
                None => p,
            });
        }
        min_pct
    }

    fn depleted_windows(&self) -> impl Iterator<Item = &QuotaWindow> {
        self.windows
            .iter()
            .copied()
            .filter(move |w| percent_at(w, self.now).is_some_and(|v| v <= EMPTY_PCT))
    }

    fn has_depleted_window(&self) -> bool {
        self.depleted_windows().next().is_some()
    }

    fn has_usable_reset(&self, account: &PublicAccount, now: DateTime<Utc>) -> bool {
        account.banked_resets.is_empty()
            || account.banked_resets.iter().any(|b| {
                b.usable_now != Some(false)
                    && b.effective_expires_at.or(b.expires_at).is_none_or(|exp| exp > now)
                    && advisor::credit_clears_exhausted_windows(account.provider, b, self.depleted_windows())
            })
    }

    fn quota(&self) -> AccountModelQuota {
        let remaining_pct = self.remaining();
        let any_depleted = self.has_depleted_window();
        AccountModelQuota {
            remaining_pct: if remaining_pct.is_none() && any_depleted {
                self.windows
                    .iter()
                    .filter_map(|w| percent_at(w, self.now))
                    .min_by(f64::total_cmp)
            } else {
                remaining_pct
            },
            pool_label: self.label.map(str::to_owned),
            is_known: remaining_pct.is_some() || any_depleted,
            depleted: any_depleted,
        }
    }

    fn gauges(&self) -> (Option<f64>, Option<f64>) {
        let mut groups = [(None::<f64>, false); 2];
        for w in &self.windows {
            let (min_pct, unknown) = &mut groups[usize::from(has_5h_shape(w))];
            match percent_at(w, self.now) {
                Some(p) => *min_pct = Some(min_pct.map_or(p, |cur| cur.min(p))),
                None => *unknown = true,
            }
        }
        let [weekly, session] = groups.map(|(min_pct, unknown)| min_pct.filter(|_| !unknown));
        (session, weekly)
    }
}

/// The pool that limits `model` when switching accounts. An Antigravity account that reports no
/// window for that model family is judged by its overall quota.
fn switch_pool<'a>(provider: ProviderKind, windows: &'a [QuotaWindow], mode: Option<Session5hMode>, model: Option<&str>, now: DateTime<Utc>, threshold: u8) -> Pool<'a> {
    let pool = select_pool(provider, windows, mode, model, Some(now), Some(threshold));
    if provider == ProviderKind::Antigravity && model.is_some() && pool.windows.is_empty() {
        return select_pool(provider, windows, mode, None, Some(now), Some(threshold));
    }
    pool
}

pub(crate) fn switch_for_model<'a>(acc: &'a AccountRecord, threshold: u8, now: DateTime<Utc>, model: Option<&str>) -> SwitchQuota<'a> {
    switch_pool(acc.provider, &acc.windows, Some(acc.session_5h_mode()), model, now, threshold).switch_quota(threshold)
}

/// What is left in the scope of `model`. `None` when the readings do not show it.
pub(crate) fn scope_remaining(acc: &AccountRecord, model: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
    let pool = select_pool(acc.provider, &acc.windows, Some(acc.session_5h_mode()), model, Some(now), Some(0));
    // For a Claude login this label means only the shared limits were found. For Antigravity it names the 3P pool itself.
    pool.switch_remaining().filter(|_| model.is_none() || acc.provider == ProviderKind::Antigravity || pool.label != Some("Claude"))
}

pub(crate) fn public_switch_quota_at<'a>(acc: &'a PublicAccount, threshold: u8, now: DateTime<Utc>, model: Option<&str>) -> SwitchQuota<'a> {
    switch_pool(acc.provider, &acc.windows, acc.session_5h_mode, model, now, threshold).switch_quota(threshold)
}

pub(crate) fn switch_display(provider: ProviderKind, windows: &[QuotaWindow], mode: Option<Session5hMode>, settings: &AutoFailoverSettings, model: Option<&str>) -> String {
    let threshold = if settings.provider_enabled(provider) { settings.threshold_percent } else { DEFAULT_SWITCH_THRESHOLD };
    switch_pool(provider, windows, mode, model, Utc::now(), threshold)
        .lowest_meter().map_or_else(|| "—".into(), SwitchLimit::display)
}

pub(crate) fn antigravity_windows(windows: &[QuotaWindow], threshold: u8, now: DateTime<Utc>) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let pool = select_pool(ProviderKind::Antigravity, windows, None, None, Some(now), Some(threshold));
    let tightest = |weekly| pool.windows.iter().copied()
        .filter(|w| is_aggregate_weekly_window(w) == weekly)
        .min_by(|a, b| a.effective_remaining_pct_at(now).unwrap_or(101.).total_cmp(&b.effective_remaining_pct_at(now).unwrap_or(101.)));
    (tightest(false), tightest(true))
}

pub(crate) fn spare_remaining(provider: ProviderKind, windows: &[QuotaWindow], mode: Option<Session5hMode>, model: Option<&str>, now: DateTime<Utc>) -> Option<f64> {
    let available = |model| {
        let pool = select_pool(provider, windows, mode, model, Some(now), Some(0));
        if provider == ProviderKind::Claude && mode == Some(Session5hMode::Capped)
            && !pool.windows.iter().any(|w| is_primary_5h_window(w)) { return None; }
        pool.switch_remaining()
    };
    if provider == ProviderKind::Antigravity {
        // A known model can only use its own pool, even when the other one has more left.
        if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
            let pool = select_pool(provider, windows, mode, Some(m), Some(now), Some(0));
            if !pool.windows.is_empty() { return pool.switch_remaining(); }
        }
        if windows.iter().any(|w| ag_pool(w).is_some()) {
            return [available(Some("gemini")), available(Some("claude"))].into_iter().flatten().max_by(f64::total_cmp);
        }
        return available(None);
    }
    let general = available(None)?;
    Some(if model.is_some() { general.min(available(model)?) } else { general })
}

fn select_pool<'a>(
    provider: ProviderKind,
    windows: &'a [QuotaWindow],
    mode: Option<Session5hMode>,
    model: Option<&str>,
    now: Option<DateTime<Utc>>,
    switch_threshold: Option<u8>,
) -> Pool<'a> {
    let model = model.map(str::trim).filter(|s| !s.is_empty());
    let primary = |w: &QuotaWindow| is_primary_5h_window(w) || is_aggregate_weekly_window(w) || w.id == "cli-main";
    let usable = windows.iter().filter(|w| {
        !(mode == Some(Session5hMode::WeeklyOnly) && is_primary_5h_window(w))
            && !advisor::contains_ascii_icase(&w.label, "extra usage")
            && !w.id.eq_ignore_ascii_case("claude-extra-usage")
    });
    let make = |label, windows: Vec<_>| Pool {
        label: Some(label),
        windows,
        now,
    };
    let claude = |m| word(m, "claude") || scope(m).is_some();
    match provider {
        ProviderKind::Antigravity => {
            let family = |name| {
                let session = usable.clone().any(|w| ag_pool(w) == Some(name) && is_primary_5h_window(w));
                make(
                    name,
                    usable
                        .clone()
                        .filter(|w| {
                            ag_pool(w) == Some(name)
                                && (primary(w) || w.id.starts_with("cli-") || !session && w.window_seconds.is_none()
                                    || switch_threshold.is_none() && w.window_seconds.is_none_or(|s| s <= 21_600 || s >= 86_400))
                        })
                        .collect(),
                )
            };
            if let Some(m) = model {
                if word(m, "gemini") {
                    return family("Gemini");
                }
                // GPT models share the third-party pool. Outside account switching only GPT-OSS counts,
                // so that a request for a Codex model is never planned on an Antigravity account.
                let gpt = word(m, "gpt") && (switch_threshold.is_some() || word(m, "oss"));
                if claude(m) || word(m, "3p") || gpt {
                    return family("Claude");
                }
                return Pool::default();
            }
            let gemini = family("Gemini");
            let third_party = family("Claude");
            if gemini.windows.is_empty() && third_party.windows.is_empty() {
                return make("Antigravity", usable.filter(|w| primary(w)).collect());
            }
            [gemini, third_party]
                .into_iter()
                .filter(|p| !p.windows.is_empty())
                .min_by_key(|p| {
                    // A zero in just one pool must not relax the early-switch minimum.
                    if let Some(threshold) = switch_threshold {
                        let q = p.switch_quota(threshold);
                        return match q.limit {
                            Some(limit) => (2, std::cmp::Reverse(limit.percent)),
                            None => (u8::from(q.remaining.is_none()), std::cmp::Reverse(0)),
                        };
                    }
                    let rank = if p.has_depleted_window() { 2 } else { u8::from(p.remaining().is_none()) };
                    (rank, std::cmp::Reverse(0))
                })
                .unwrap_or_default()
        }
        ProviderKind::Claude => {
            if model.is_some_and(|m| !claude(m)) {
                return Pool::default();
            }
            let requested_scope = model.and_then(scope);
            let scoped = |w: &QuotaWindow| {
                scope(&w.id)
                    .or_else(|| scope(&w.label))
                    .or_else(|| (w.id == "seven_day_overage_included").then_some("fable"))
            };
            let mut pool = make("Claude", Vec::new());
            for w in usable {
                if let Some(tag) = scoped(w) {
                    if Some(tag) == requested_scope {
                        pool.label = Some(match tag {
                            "opus" => "Opus",
                            "sonnet" => "Sonnet",
                            "haiku" => "Haiku",
                            _ => "Fable",
                        });
                        pool.windows.push(w);
                    }
                } else if primary(w) {
                    pool.windows.push(w);
                }
            }
            pool
        }
        ProviderKind::Codex => {
            if model.is_some_and(|m| word(m, "spark")) {
                return make(
                    "Codex Spark",
                    usable.filter(|w| tagged(w, "spark")).collect(),
                );
            }
            if model.is_some_and(|m| {
                !["gpt", "codex", "o1", "o3", "o4"]
                    .iter()
                    .any(|tag| word(m, tag))
            }) {
                return Pool::default();
            }
            make(
                "Codex",
                usable
                    .filter(|w| {
                        !w.id.starts_with("codex-add-")
                            && !tagged(w, "spark")
                            && (primary(w)
                                || matches!(
                                    w.id.as_str(),
                                    "codex-primary"
                                        | "codex-secondary"
                                        | "primary_window"
                                        | "secondary_window"
                                ))
                    })
                    .collect(),
            )
        }
    }
}

pub(crate) fn default_pool_has_usable_reset(acc: &PublicAccount, now: DateTime<Utc>) -> bool {
    select_pool(acc.provider, &acc.windows, acc.session_5h_mode, None, Some(now), None)
        .has_usable_reset(acc, now)
}

#[optimize(speed)]
pub fn resolve_model_quota(
    acc: &PublicAccount,
    requested_model: Option<&str>,
) -> AccountModelQuota {
    resolve_model_quota_at(acc, requested_model, Utc::now())
}

pub fn resolve_model_quota_at(
    acc: &PublicAccount,
    requested_model: Option<&str>,
    now: DateTime<Utc>,
) -> AccountModelQuota {
    select_pool(acc.provider, &acc.windows, acc.session_5h_mode, requested_model, Some(now), None).quota()
}

/// Percentages exactly as last synced, for bots::gate, which reads the raw windows itself.
/// Use `resolve_record_model_quota_at` to count an elapsed window as refilled.
pub fn resolve_record_model_quota(
    acc: &AccountRecord,
    requested_model: Option<&str>,
) -> AccountModelQuota {
    select_pool(acc.provider, &acc.windows, Some(acc.session_5h_mode()), requested_model, None, None).quota()
}

pub fn resolve_record_model_quota_at(
    acc: &AccountRecord,
    requested_model: Option<&str>,
    now: DateTime<Utc>,
) -> AccountModelQuota {
    select_pool(acc.provider, &acc.windows, Some(acc.session_5h_mode()), requested_model, Some(now), None).quota()
}

#[allow(dead_code, reason = "Host failover entry point")]
pub fn is_account_depleted_for_failover(
    acc: &AccountRecord,
    requested_model: Option<&str>,
) -> bool {
    is_account_depleted_for_failover_at(acc, requested_model, Utc::now())
}

pub fn is_account_depleted_for_failover_at(
    acc: &AccountRecord,
    requested_model: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    // No sync can confirm a refill for a login that stopped working, so its last known numbers stand.
    if acc.last_error.as_deref().is_some_and(crate::models::is_auth_error) {
        resolve_record_model_quota(acc, requested_model).depleted
    } else {
        resolve_record_model_quota_at(acc, requested_model, now).depleted
    }
}

// Weekly percentage points, excluding hypothetical Banked Reset redemptions.
fn burn_pct(est: &TokenEstimate, mins: f64) -> Option<f64> {
    let daily = est.burn_pace.as_ref()?.avg_daily_tokens;
    (daily > 0 && est.weekly_capacity_tokens > 0)
        .then_some(100.0 * daily as f64 / est.weekly_capacity_tokens as f64 * (mins / 1440.0))
}

fn predict(
    acc: &PublicAccount,
    pool: &Pool<'_>,
    rec: &BurnRecommendation,
    now: DateTime<Utc>,
    mins: u32,
    blocked: bool,
) -> CapacityPrediction {
    let est = &acc.token_estimate;
    let burn = burn_pct(est, f64::from(mins));
    let mut prediction = CapacityPrediction {
        duration_mins: mins,
        interruption_risk: "unknown".into(),
        confidence: "low".into(),
        estimated_burn_pct: burn,
        detail: "Insufficient usage history or quota data.".into(),
    };
    if blocked {
        prediction.interruption_risk = "high".into();
        prediction.detail = "Launch is currently blocked.".into();
        return prediction;
    }
    let Some(burn) = burn else { return prediction };
    let mut pressure = 0.0_f64;
    let mut crossed = false;
    let mut known = false;
    let (session, weekly) = pool.gauges();
    for w in &pool.windows {
        let Some(rem) = percent_at(w, pool.now) else { continue };
        known = true;
        // The provider doesn't publish a token capacity for the shorter window.
        // Use a day's average consumption per 5h as a conservative proxy.
        let short = has_5h_shape(w);
        let demand = if short { burn * 24.0 / 5.0 } else { burn };
        let reserve = if short && weekly.is_some() {
            0.0
        } else {
            rec.protected_pct
        };
        let reset_fraction = w.resets_at.filter(|t| *t > now).map_or(1.0, |t| {
            ((t - now).as_seconds_f64() / (60.0 * f64::from(mins.max(1)))).min(1.0)
        });
        crossed |= reset_fraction < 1.0;
        let floor = reserve.max(EMPTY_PCT);
        pressure = pressure
            .max(demand * reset_fraction / (rem - floor).max(0.01))
            .max(demand * (1.0 - reset_fraction) / (100.0 - floor).max(0.01));
    }
    if !known {
        return prediction;
    }
    prediction.interruption_risk = if pressure >= 1.0 {
        "high"
    } else if pressure >= 0.5 {
        "medium"
    } else {
        "low"
    }
    .into();
    if session.is_none()
        && est
            .burn_pace
            .as_ref()
            .is_some_and(|p| p.daily_history.len() >= 3)
    {
        prediction.confidence = "medium".into();
    }
    prediction.detail = format!(
        "Estimated weekly burn {burn:.1}% in {mins} min.{}{}",
        if crossed {
            " Includes a scheduled refill."
        } else {
            ""
        },
        if session.is_some() {
            " 5h capacity is estimated."
        } else {
            ""
        }
    );
    prediction
}

impl RoutingQuery {
    pub(crate) fn task_filter(&self) -> Option<&str> {
        self.task
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("all"))
    }

    fn matches_task(&self, rec: &BurnRecommendation) -> bool {
        self.task_filter().is_none_or(|t| {
            rec.task_tags
                .iter()
                .any(|tag| tag.trim().eq_ignore_ascii_case(t))
        })
    }
}

struct Candidate<'a> {
    account: &'a PublicAccount,
    rec: BurnRecommendation,
    pool: Pool<'a>,
    block: Option<&'static str>,
    redeem: bool,
}

fn candidate<'a>(
    dash: &'a DashboardResponse,
    rec: &BurnRecommendation,
    query: &RoutingQuery,
) -> Option<Candidate<'a>> {
    if query.provider.is_some_and(|p| p != rec.provider) {
        return None;
    }
    let account = dash
        .accounts
        .iter()
        .find(|a| a.enabled && a.id == rec.account_id && a.provider == rec.provider)?;
    let model = query
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let pool = select_pool(
        account.provider,
        &account.windows,
        account.session_5h_mode,
        model,
        Some(dash.generated_at),
        None,
    );
    if model.is_some() && pool.windows.is_empty() {
        return None;
    }

    let mut rec = rec.clone();
    if !pool.windows.is_empty() {
        (rec.session_remaining, rec.weekly_remaining) = pool.gauges();
    }
    let depleted = pool.has_depleted_window()
        || [rec.session_remaining, rec.weekly_remaining]
            .into_iter()
            .flatten()
            .any(|p| p <= EMPTY_PCT);
    let remaining = if !pool.windows.is_empty() && pool.remaining().is_none() {
        depleted.then_some(0.0)
    } else {
        rec.weekly_remaining.or(rec.session_remaining)
    };
    if rec.protected_pct > 0.0 && model.is_some() {
        rec.eligible_remaining_pct = remaining.map(|p| (p - rec.protected_pct).max(0.0));
    }
    let protected = rec.eligible_remaining_pct.is_some_and(|p| p <= 0.0);
    let redeem = depleted
        && !protected
        && rec.banked_count > 0
        && pool.has_usable_reset(account, dash.generated_at);
    let block = if protected {
        Some("Protected capacity")
    } else if redeem {
        Some("Quota exhausted. A Banked Reset is required.")
    } else if depleted {
        Some("Quota exhausted")
    } else if remaining.is_none() {
        Some("Quota unknown")
    } else {
        None
    };
    Some(Candidate {
        account,
        rec,
        pool,
        block,
        redeem,
    })
}

// Use the same filtered order for the plan and the other rows printed by Cook Order.
fn candidates<'a>(
    dash: &'a DashboardResponse,
    query: &'a RoutingQuery,
    fallback: bool,
) -> impl Iterator<Item = Candidate<'a>> {
    dash.recommendations
        .iter()
        .filter(move |r| fallback || query.matches_task(r))
        .filter_map(move |r| candidate(dash, r, query))
}

pub(crate) fn next_recommendations<'a>(
    dash: &'a DashboardResponse,
    query: &'a RoutingQuery,
    plan: &'a ExecutionPlan,
) -> impl Iterator<Item = BurnRecommendation> + 'a {
    candidates(dash, query, plan.fallback_used)
        .filter(move |c| {
            plan.selected
                .as_ref()
                .is_some_and(|s| c.rec.account_id != s.account_id)
        })
        .map(|c| c.rec)
}

#[optimize(speed)]
pub fn plan_execution(dash: &DashboardResponse, query: &RoutingQuery) -> ExecutionPlan {
    let mut choices = candidates(dash, query, false).peekable();
    let matched_task = choices.peek().is_some();
    let fallback = !matched_task && query.task_filter().is_some() && query.allow_fallback;
    let mut choices = if fallback {
        candidates(dash, query, true).peekable()
    } else {
        choices
    };
    let Some(first) = choices.next() else {
        return ExecutionPlan {
            blocking_reason: Some(
                "No eligible account matches the requested task, provider and model.".into(),
            ),
            ..Default::default()
        };
    };
    let alternative = first
        .block
        .and_then(|_| choices.find(|c| c.block.is_none()).map(|c| c.rec));
    let capacity_prediction = query.duration_mins.map(|mins| {
        predict(
            first.account,
            &first.pool,
            &first.rec,
            dash.generated_at,
            mins,
            first.block.is_some(),
        )
    });
    ExecutionPlan {
        selected: Some(first.rec),
        matched_task,
        fallback_used: fallback,
        ready_to_launch: first.block.is_none(),
        required_action: first.redeem.then(|| "Redeem Banked Reset".into()),
        blocking_reason: first.block.map(str::to_owned),
        alternative,
        capacity_prediction,
        model_pool: first.pool.label.map(str::to_owned),
    }
}

#[allow(dead_code, reason = "Host sequencer entry point")]
pub fn simulate_dashboard_at_offset(
    store: &PersistedStore,
    news: &NewsSnapshot,
    lang: &str,
    now: DateTime<Utc>,
    offset_mins: i64,
) -> SequencerSimulation {
    let offset_mins = offset_mins.clamp(0, 1440);
    let simulated_at = now + Duration::minutes(offset_mins);
    let crossed = |at: DateTime<Utc>| now < at && at <= simulated_at;
    let ko = lang.eq_ignore_ascii_case("ko");
    // Only token estimates and session modes are read from the baseline; neither depends on news.
    let baseline = advisor::build_dashboard_at(store, NewsSnapshot::default(), lang, now);
    let mut projected = store.clone();
    let mut events = Vec::new();
    let mut resets = std::collections::HashSet::new();
    for acc in projected.accounts.iter_mut().filter(|a| a.enabled) {
        if acc.last_error.as_deref().is_some_and(is_auth_error) {
            // Keep the last known percentages, including across projected reset boundaries.
            for w in acc.windows.iter_mut().filter(|w| w.is_elapsed_at(simulated_at)) {
                w.resets_at = None;
            }
            continue;
        }
        let Some(current) = baseline.accounts.iter().find(|a| a.id == acc.id) else {
            continue;
        };
        let burn = burn_pct(&current.token_estimate, offset_mins as f64).unwrap_or(0.0);
        let policy = advisor::active_policy(&store.protected_capacity, acc.provider, now);
        let has_weekly = acc.windows.iter().any(is_aggregate_weekly_window);
        for w in &mut acc.windows {
            let named_ag = acc.provider == ProviderKind::Antigravity && ag_pool(w).is_some();
            let short = is_primary_5h_window(w) || (named_ag && has_5h_shape(w));
            if short && current.session_5h_mode == Some(Session5hMode::WeeklyOnly) {
                continue;
            }
            if !short && !is_aggregate_weekly_window(w) && w.window_seconds != Some(604_800)
                && !(named_ag && (has_weekly_shape(w) || w.window_seconds.is_none()))
            {
                continue;
            }
            let rem = if let Some(at) = w.resets_at.filter(|at| crossed(*at)) {
                resets.insert(acc.provider);
                let label = if ko { "리셋" } else { "reset" };
                events.push((
                    at,
                    format!("{} · {} {label}", acc.provider.display_name(), w.label),
                ));
                // A fresh session is idle until its next use. Weekly clocks keep running.
                w.resets_at = (!short).then(|| at + Duration::days(7));
                100.0
            } else if let Some(rem) = w.effective_remaining_pct_at(now) {
                // Start at the natural refill, then allow projected demand to reduce it.
                if w.is_elapsed_at(now) { w.resets_at = None; }
                let demand = if short { burn * 24.0 / 5.0 } else { burn };
                let reserve = policy
                    .filter(|_| !short || !has_weekly)
                    .map_or(0.0, |p| p.protected_pct);
                let after_release = policy
                    .and_then(|p| p.protected_until)
                    .filter(|t| crossed(*t))
                    .map_or(0.0, |end| {
                        (simulated_at - end).as_seconds_f64() / (offset_mins.max(1) as f64 * 60.0)
                    });
                (rem - demand)
                    .max(rem.min(reserve) - demand * after_release)
                    .max(0.0)
            } else {
                continue;
            };
            w.remaining_percent = Some(rem);
            w.used_percent = Some(100.0 - rem);
        }
    }
    for policy in &store.protected_capacity {
        if policy.protected_pct > 0.0
            && let Some(end) = policy.protected_until.filter(|t| crossed(*t))
        {
            let label = if ko {
                "보호 종료"
            } else {
                "protection ends"
            };
            events.push((end, format!("{} · {label}", policy.provider.display_name())));
        }
    }
    events.sort_by_key(|e| e.0);
    let events_crossed = events
        .into_iter()
        .map(|(at, event)| {
            format!(
                "{} · {event}",
                at.with_timezone(&chrono::Local).format("%H:%M")
            )
        })
        .collect();

    // Scoring reads only the first four feed items, and the simulation output carries no news.
    let scoring_news = NewsSnapshot {
        codex_forecast: news.codex_forecast.clone(),
        feed_items: news.feed_items.iter().take(4).cloned().collect(),
        upcoming_resets: news.upcoming_resets.clone(),
        ..Default::default()
    };
    let dash = advisor::build_dashboard_at(&projected, scoring_news, lang, simulated_at);
    let channels = [
        ProviderKind::Codex,
        ProviderKind::Claude,
        ProviderKind::Antigravity,
    ]
    .into_iter()
    .map(|provider| {
        let plan = plan_execution(
            &dash,
            &RoutingQuery {
                provider: Some(provider),
                ..Default::default()
            },
        );
        let acc = dash.accounts.iter().find(|a| {
            a.enabled
                && a.provider == provider
                && plan.selected.as_ref().is_none_or(|r| a.id == r.account_id)
        });
        let pool = acc
            .map(|a| select_pool(provider, &a.windows, a.session_5h_mode, None, Some(simulated_at), None))
            .unwrap_or_default();
        let (session_5h_pct, weekly_7d_pct) = pool.gauges();
        let next_reset_label = pool
            .windows
            .iter()
            .filter_map(|w| {
                w.resets_at
                    .filter(|t| *t > simulated_at)
                    .map(|t| (t, &w.label))
            })
            .min_by_key(|v| v.0)
            .map(|(t, label)| format!("{label} · {}", advisor::format_local_reset_ko_en(t, ko)));
        let status = if plan.ready_to_launch {
            "ready"
        } else if plan.required_action.is_some() {
            "banked_reset"
        } else if plan
            .selected
            .is_some_and(|r| r.eligible_remaining_pct == Some(0.0))
        {
            "protected"
        } else if pool.quota().depleted {
            "depleted"
        } else if acc.is_none() {
            "unavailable"
        } else {
            "unknown"
        };
        SequencerChannelPreview {
            provider,
            session_5h_pct,
            weekly_7d_pct,
            resets_within_offset: resets.contains(&provider),
            next_reset_label,
            status: status.into(),
        }
    })
    .collect();
    SequencerSimulation {
        offset_mins, simulated_at, top_recommendation: plan_execution(&dash, &RoutingQuery::default()).selected,
        channels, events_crossed,
        assumption_note: if ko { "예상 소진 속도를 적용합니다. 기록이 없으면 소진량은 0이며 예정된 리셋은 100%로 복구됩니다." }
            else { "Uses recent burn pace, zero burn without history, and 100% after scheduled resets. No Banked Resets redeemed." }.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProviderKind::{Antigravity, Claude, Codex};
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        "2030-01-12T11:00:00Z".parse().unwrap()
    }

    fn window(id: &str, label: &str, remaining: f64, minutes: i64) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: label.into(),
            remaining_percent: Some(remaining),
            used_percent: Some(100.0 - remaining),
            resets_at: Some(now() + Duration::minutes(minutes)),
            window_seconds: Some(if label.contains("5h") {
                18_000
            } else {
                604_800
            }),
            extra_note: None,
        }
    }

    fn account(provider: ProviderKind, rem: f64) -> AccountRecord {
        serde_json::from_value(json!({
            "id": provider.as_str(), "provider": provider, "label": "Fixture", "enabled": true,
            "source": "manual", "task_tags": ["test"], "windows": [window("weekly", "Weekly (7d)", rem, 3600)]
        })).unwrap()
    }

    fn dashboard(accounts: Vec<AccountRecord>) -> DashboardResponse {
        advisor::build_dashboard_at(
            &PersistedStore {
                accounts,
                ..Default::default()
            },
            NewsSnapshot::default(),
            "en",
            now(),
        )
    }

    fn dual() -> AccountRecord {
        let mut acc = account(Antigravity, 0.0);
        acc.windows = vec![
            window("agy-0-gemini-weekly", "Gemini Weekly (7d)", 0.0, 1200),
            window("agy-0-gemini-session", "Gemini Session (5h)", 0.0, 40),
            window("agy-1-3p-weekly", "Claude (3P) Weekly (7d)", 75.0, 3000),
            window("agy-1-3p-session", "Claude (3P) Session (5h)", 90.0, 120),
        ];
        acc
    }

    #[test]
    fn independent_pools_agree_for_dashboard_plan_and_failover() {
        let mut acc = dual();
        let dash = dashboard(vec![acc.clone()]);
        for model in [
            None,
            Some("CLAUDE"),
            Some("opus"),
            Some("claude-sonnet-4"),
            Some("gemini-3-pro"),
        ] {
            let gemini = model == Some("gemini-3-pro");
            let quota = resolve_model_quota(&dash.accounts[0], model);
            assert_eq!(resolve_record_model_quota(&acc, model), quota);
            assert_eq!(quota.remaining_pct, Some(if gemini { 0.0 } else { 75.0 }));
            assert_eq!(quota.depleted, gemini);
            assert_eq!(is_account_depleted_for_failover(&acc, model), gemini);
            let plan = plan_execution(
                &dash,
                &RoutingQuery {
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
            );
            assert_eq!(plan.ready_to_launch, !gemini);
            assert_eq!(plan.selected.unwrap().weekly_remaining, quota.remaining_pct);
        }
        acc.windows[2].remaining_percent = Some(1.0);
        assert!(is_account_depleted_for_failover(&acc, None));
        acc.windows[0].remaining_percent = Some(90.0);
        acc.windows[2].remaining_percent = Some(15.0);
        assert!(!is_account_depleted_for_failover(&acc, None));
        assert!(is_account_depleted_for_failover(&acc, Some("gemini")));
        assert!(!resolve_record_model_quota(&acc, Some("unknown")).is_known);
        assert!(!is_account_depleted_for_failover(&acc, Some("unknown")));
    }

    #[test]
    fn antigravity_switching_reads_the_pool_of_the_requested_model() {
        const GEMINI: Option<&str> = Some("gemini-4-neon-high");
        const OPUS: Option<&str> = Some("claude-opus-5-5-high");
        const GPT: Option<&str> = Some("gpt-oss-120b-medium");
        let limit = |acc: &AccountRecord, model| switch_for_model(acc, 5, now(), model).limit.map(|l| l.percent);
        let spare = |acc: &AccountRecord, model| spare_remaining(acc.provider, &acc.windows, Some(acc.session_5h_mode()), model, now());

        // Gemini is empty and the third-party pool has 75% left.
        let mut acc = dual();
        assert_eq!([None, GEMINI, OPUS, GPT].map(|m| limit(&acc, m)), [None, Some(0), None, None]);
        assert_eq!([None, GEMINI, OPUS, GPT].map(|m| spare(&acc, m)), [Some(75.0), Some(0.0), Some(75.0), Some(75.0)]);
        assert_eq!([GEMINI, OPUS, Some("mystery-1")].map(|m| scope_remaining(&acc, m, now())), [Some(0.0), Some(75.0), None]);
        // A model of no known family is judged by the overall quota.
        assert_eq!((limit(&acc, Some("mystery-1")), spare(&acc, Some("mystery-1"))), (None, Some(75.0)));

        // The other way round, a third-party chat must leave although Gemini has quota.
        for (w, left) in acc.windows.iter_mut().zip([80.0, 60.0, 3.0, 90.0]) {
            w.remaining_percent = Some(left);
        }
        assert_eq!([None, GEMINI, OPUS, GPT].map(|m| limit(&acc, m)), [None, None, Some(3), Some(3)]);
        assert_eq!([None, GEMINI, OPUS, GPT].map(|m| spare(&acc, m)), [Some(60.0), Some(60.0), Some(3.0), Some(3.0)]);

        // An unreadable pool stays unknown instead of borrowing from the other one.
        acc.windows[2].remaining_percent = None;
        assert_eq!((spare(&acc, OPUS), spare(&acc, GEMINI)), (None, Some(60.0)));

        // Without windows for the model, the overall quota counts.
        acc.windows.truncate(2);
        assert_eq!((limit(&acc, OPUS), spare(&acc, OPUS)), (None, Some(60.0)));
        let plain = account(Antigravity, 4.0);
        for model in [None, GEMINI, OPUS, GPT] {
            assert_eq!((limit(&plain, model), spare(&plain, model)), (Some(4), Some(4.0)));
        }
    }

    #[test]
    fn codex_models_are_never_planned_on_antigravity() {
        let dash = dashboard(vec![dual()]);
        let plan = |model: &str| plan_execution(&dash, &RoutingQuery { model: Some(model.into()), ..Default::default() });
        assert!(plan("gpt-5-codex").selected.is_none());
        let oss = plan("gpt-oss-120b");
        assert!(oss.ready_to_launch);
        assert_eq!(oss.selected.unwrap().weekly_remaining, Some(75.0));
    }

    #[test]
    fn antigravity_cli_limit_marks_exhaust_only_their_model_pool_even_with_5h_sessions() {
        let cli_mark = |scope: &str| QuotaWindow {
            id: format!("cli-{scope}"),
            label: String::new(),
            remaining_percent: Some(0.0),
            used_percent: None,
            window_seconds: None,
            resets_at: Some(now() + Duration::minutes(30)),
            extra_note: None,
        };
        let mut acc = dual();
        for w in &mut acc.windows {
            w.remaining_percent = Some(80.0);
        }
        acc.windows.push(cli_mark("claude"));
        fn limit<'a>(a: &'a AccountRecord, model: Option<&str>) -> Option<(u8, &'a str)> {
            switch_for_model(a, 5, now(), model).limit.map(|l| (l.percent, l.window.id.as_str()))
        }
        let spare = |a: &AccountRecord, model| spare_remaining(a.provider, &a.windows, Some(a.session_5h_mode()), model, now());
        for m in [Some("claude"), Some("claude-opus-5-5-high"), Some("gpt-oss-120b-medium"), Some("gpt-5"), Some("3p")] {
            assert_eq!(limit(&acc, m), Some((0, "cli-claude")), "{m:?}");
            assert_eq!(spare(&acc, m), Some(0.0), "{m:?}");
        }
        assert_eq!(limit(&acc, Some("gemini-4-neon-high")), None);
        assert_eq!(spare(&acc, Some("gemini-4-neon-high")), Some(80.0));
        assert_eq!(limit(&acc, None), None, "first-party Gemini pool remains usable when unscoped");

        acc.windows.pop();
        acc.windows.push(cli_mark("gemini"));
        assert_eq!(limit(&acc, Some("gemini-4-neon-high")), Some((0, "cli-gemini")));
        assert_eq!(spare(&acc, Some("gemini-4-neon-high")), Some(0.0));
        assert_eq!(limit(&acc, Some("claude-opus-5-5-high")), None);
        assert_eq!(spare(&acc, Some("claude-opus-5-5-high")), Some(80.0));
    }

    #[test]
    fn scoped_caps_bind_only_the_requested_model_and_aggregate_still_applies() {
        let mut acc = account(Claude, 70.0);
        acc.windows.extend([
            window("seven_day_opus", "Opus Weekly", 0.0, 700),
            window("seven_day_sonnet", "Sonnet Weekly", 45.0, 700),
        ]);
        let rem = |model| resolve_record_model_quota(&acc, model).remaining_pct;
        assert_eq!(rem(None), Some(70.0));
        assert_eq!(rem(Some("opus")), Some(0.0));
        assert_eq!(rem(Some("sonnet")), Some(45.0));
        assert_eq!(rem(Some("gemini")), None);
        acc.windows[0].remaining_percent = Some(20.0);
        assert_eq!(
            resolve_record_model_quota(&acc, Some("sonnet")).remaining_pct,
            Some(20.0)
        );
        assert!(acc.windows.try_remove(0).is_some());
        assert!(!resolve_record_model_quota(&acc, None).is_known);
    }

    #[test]
    fn every_returned_row_shows_the_requested_model_pool() {
        let claude = |id: &str, weekly, opus| {
            let mut acc = account(Claude, weekly);
            acc.id = id.into();
            acc.windows.push(window("seven_day_opus", "Opus Weekly", opus, 700));
            acc
        };
        let store = PersistedStore {
            accounts: vec![claude("a", 90.0, 0.0), claude("b", 80.0, 60.0), claude("c", 70.0, 45.0)],
            protected_capacity: vec![ProtectedCapacityPolicy {
                provider: Claude,
                protected_pct: 20.0,
                protected_until: None,
                note: None,
            }],
            ..Default::default()
        };
        let mut dash = advisor::build_dashboard_at(&store, NewsSnapshot::default(), "en", now());
        dash.recommendations.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        let shown =
            |r: &BurnRecommendation| (r.account_id.clone(), r.weekly_remaining, r.eligible_remaining_pct);
        let query = RoutingQuery { model: Some("opus".into()), ..Default::default() };

        let plan = plan_execution(&dash, &query);
        assert_eq!(plan.blocking_reason.as_deref(), Some("Protected capacity"));
        assert_eq!(shown(plan.selected.as_ref().unwrap()), ("a".into(), Some(0.0), Some(0.0)));
        assert_eq!(shown(plan.alternative.as_ref().unwrap()), ("b".into(), Some(60.0), Some(40.0)));
        let next: Vec<_> = next_recommendations(&dash, &query, &plan).map(|r| shown(&r)).collect();
        assert_eq!(next, [("b".into(), Some(60.0), Some(40.0)), ("c".into(), Some(45.0), Some(25.0))]);
        // The ranked rows still describe the account-wide pool.
        assert_eq!(shown(&dash.recommendations[1]), ("b".into(), Some(80.0), Some(60.0)));
    }

    #[test]
    fn codex_checks_both_primary_windows_and_ignores_additional_limits() {
        let mut acc = account(Codex, 35.0);
        acc.windows = vec![
            window("codex-primary", "Session (5h)", 33.0, 80),
            window("codex-secondary", "Weekly (7d)", 75.0, 600),
            window("codex-add-0-p", "Codex Spark Session (5h)", 0.0, 100),
        ];
        assert_eq!(
            resolve_record_model_quota(&acc, Some("gpt-5-codex")).remaining_pct,
            Some(33.0)
        );
        assert!(is_account_depleted_for_failover(&acc, Some("spark")));
        for i in 0..2 {
            let mut empty = acc.clone();
            empty.windows[i].remaining_percent = Some(1.0);
            assert!(is_account_depleted_for_failover(&empty, None));
        }
    }

    #[test]
    fn fallback_relaxes_only_task_when_explicit() {
        let dash = dashboard(vec![account(Codex, 80.0), account(Claude, 50.0)]);
        let mut query = RoutingQuery {
            task: Some("missing".into()),
            provider: Some(Claude),
            ..Default::default()
        };
        let plan = plan_execution(&dash, &query);
        assert!(plan.selected.is_none() && !plan.fallback_used && !plan.matched_task);
        query.allow_fallback = true;
        let plan = plan_execution(&dash, &query);
        assert_eq!(plan.selected.unwrap().provider, Claude);
        assert!(plan.fallback_used && !plan.matched_task);
        query.model = Some("gemini".into());
        assert!(plan_execution(&dash, &query).selected.is_none());
        query.model = None;
        query.task = Some(" TeSt ".into());
        assert!(plan_execution(&dash, &query).matched_task);
    }

    #[test]
    fn claude_reset_must_cover_every_depleted_window_in_the_requested_pool() {
        let mut acc = account(Claude, 0.0);
        acc.api_banked_resets = serde_json::from_value(json!([{
            "id": "grant", "source": "claude_api", "label": "Fable reset", "usable_now": true,
            "clears": ["five_hour", "seven_day_overage_included"], "expires_at": now() + Duration::hours(12)
        }])).unwrap();
        let query = RoutingQuery::default();
        let dash = dashboard(vec![acc.clone()]);
        assert_eq!(dash.summary.total_banked_resets, 1);
        assert!(dash.recommendations.is_empty());
        assert!(plan_execution(&dash, &query).required_action.is_none());

        let action = Some("Redeem Banked Reset");
        acc.api_banked_resets[0].clears.push("seven_day".into());
        let dash = dashboard(vec![acc.clone()]);
        assert_eq!(dash.recommendations.len(), 1);
        assert_eq!(plan_execution(&dash, &query).required_action.as_deref(), action);

        acc.windows[0] = window("seven_day", "Weekly (7d)", 60.0, 3600);
        acc.windows.push(window("five_hour", "Session (5h)", 0.0, 120));
        acc.api_banked_resets[0].clears = vec!["five_hour".into()];
        acc.windows.push(window("seven_day_overage_included", "Fable Weekly", 0.0, 3600));
        let dash = dashboard(vec![acc.clone()]);
        assert_eq!(plan_execution(&dash, &query).required_action.as_deref(), action);
        let fable = RoutingQuery { model: Some("fable".into()), ..Default::default() };
        assert!(plan_execution(&dash, &fable).required_action.is_none());
        acc.api_banked_resets[0].clears.push("seven_day_overage_included".into());
        assert_eq!(plan_execution(&dashboard(vec![acc.clone()]), &fable).required_action.as_deref(), action);
        acc.windows[1] = window("five_hour", "Session (5h)", 70.0, 120);
        assert_eq!(plan_execution(&dashboard(vec![acc]), &fable).required_action.as_deref(), action);
    }

    #[test]
    fn redemption_requires_action_and_offers_only_a_ready_matching_alternative() {
        let mut acc = account(Codex, 0.0);
        acc.manual_banked_resets = serde_json::from_value(json!([{
            "id": "grant", "source": "manual", "label": "Reset", "usable_now": true,
            "expires_at": now() + Duration::hours(2)
        }]))
        .unwrap();
        let mut dash = dashboard(vec![acc, account(Claude, 30.0)]);
        let query = RoutingQuery {
            task: Some("test".into()),
            ..Default::default()
        };
        let plan = plan_execution(&dash, &query);
        assert_eq!(plan.selected.unwrap().provider, Codex);
        assert!(!plan.ready_to_launch);
        assert_eq!(plan.required_action.as_deref(), Some("Redeem Banked Reset"));
        assert_eq!(plan.alternative.unwrap().provider, Claude);
        dash.recommendations[1].eligible_remaining_pct = Some(0.0);
        assert!(plan_execution(&dash, &query).alternative.is_none());
        dash.recommendations[0].task_tags.clear();
        let plan = plan_execution(&dash, &query);
        assert_eq!(plan.blocking_reason.as_deref(), Some("Protected capacity"));
        assert!(!plan.ready_to_launch);
    }

    #[test]
    fn duration_uses_pace_and_time_to_each_reset() {
        let mut dash = dashboard(vec![account(Codex, 21.0)]);
        let risk = |dash: &DashboardResponse, duration| {
            plan_execution(
                dash,
                &RoutingQuery {
                    duration_mins: Some(duration),
                    ..Default::default()
                },
            )
            .capacity_prediction
            .unwrap()
            .interruption_risk
        };
        assert_eq!(risk(&dash, 60), "unknown");
        let est = &mut dash.accounts[0].token_estimate;
        est.burn_pace = Some(BurnPace {
            avg_daily_tokens: est.weekly_capacity_tokens,
            required_daily_tokens: 0,
            projected_waste_tokens: 0,
            projected_days_to_empty: None,
            status: "over_burning".into(),
            daily_history: vec![],
        });
        assert_eq!(risk(&dash, 30), "low");
        assert_eq!(risk(&dash, 180), "medium");
        assert_eq!(risk(&dash, 360), "high");
        dash.accounts[0].windows[0].resets_at = Some(now() + Duration::minutes(30));
        assert_eq!(risk(&dash, 360), "low");
    }

    #[test]
    fn sequencer_is_read_only_and_recovers_at_the_boundary() {
        let mut acc = account(Codex, 0.0);
        acc.windows = vec![
            window("codex-primary", "Session (5h)", 0.0, 60),
            window("codex-secondary", "Weekly (7d)", 55.0, 600),
        ];
        let store = PersistedStore {
            accounts: vec![acc],
            ..Default::default()
        };
        let sim = |mins| {
            simulate_dashboard_at_offset(&store, &NewsSnapshot::default(), "en", now(), mins)
        };
        assert_eq!(sim(-1).offset_mins, 0);
        let before = sim(59);
        assert!(before.top_recommendation.is_none() && before.events_crossed.is_empty());
        let after = sim(60);
        let channel = &after.channels[0];
        assert!(channel.resets_within_offset && channel.next_reset_label.is_some());
        assert_eq!(
            (channel.session_5h_pct, channel.weekly_7d_pct),
            (Some(100.0), Some(55.0))
        );
        assert_eq!(after.events_crossed.len(), 1);
        assert_eq!(after.top_recommendation.unwrap().provider, Codex);
        let day = sim(9999);
        assert_eq!(day.offset_mins, 1440);
        assert_eq!(day.channels[0].weekly_7d_pct, Some(100.0));
        assert_eq!(store.accounts[0].windows[0].remaining_percent, Some(0.0));
    }

    #[test]
    fn sequencer_does_not_refill_rejected_logins_at_past_or_projected_resets() {
        let mut acc = account(Codex, 0.0);
        acc.last_error = Some("OAuth refresh HTTP 401".into());
        acc.windows = vec![
            window("five_hour", "Session (5h)", 0.0, -1),
            window("seven_day", "Weekly (7d)", 12.0, 60),
        ];
        let store = PersistedStore { accounts: vec![acc], ..Default::default() };
        let sim = simulate_dashboard_at_offset(&store, &NewsSnapshot::default(), "en", now(), 60);
        let channel = &sim.channels[0];
        assert_eq!((channel.session_5h_pct, channel.weekly_7d_pct), (Some(0.0), Some(12.0)));
        assert!(!channel.resets_within_offset && channel.next_reset_label.is_none());
        assert!(sim.events_crossed.is_empty() && sim.top_recommendation.is_none());
        assert!(store.accounts[0].windows.iter().all(|w| w.resets_at.is_some()));
    }

    #[test]
    fn sequencer_applies_burn_and_honors_a_reserve_until_expiry() {
        let mut store = PersistedStore {
            accounts: vec![account(Codex, 50.0)],
            ..Default::default()
        };
        store.usage_ledger.insert(
            "codex".into(),
            AccountUsageLedger {
                provider: Codex,
                last_weekly_used_pct: None,
                last_weekly_resets_at: None,
                seed_used_pct: 0.0,
                seed_window_resets_at: None,
                daily_deltas: vec![DailyQuotaDelta {
                    date: now().date_naive().to_string(),
                    used_pct_delta: 48.0,
                }],
            },
        );
        store.protected_capacity = serde_json::from_value(json!([{
            "provider":"codex", "protected_pct":45, "protected_until": now() + Duration::hours(6)
        }]))
        .unwrap();
        let sim = |mins| {
            simulate_dashboard_at_offset(&store, &NewsSnapshot::default(), "en", now(), mins)
        };
        let protected = sim(300);
        assert_eq!(protected.channels[0].weekly_7d_pct, Some(45.0));
        assert_eq!(protected.channels[0].status, "protected");
        let released = sim(420);
        assert_eq!(released.channels[0].weekly_7d_pct, Some(43.0));
        assert_eq!(released.channels[0].status, "ready");
    }

    #[test]
    fn nan_or_missing_binding_window_recovers_used_percent_or_fails_closed() {
        // 1. remaining_percent = NaN with valid used_percent = 95.0 recovers 5.0% instead of dropping window
        let mut acc_recover = account(Codex, 85.0);
        acc_recover.windows = vec![
            QuotaWindow {
                id: "seven_day".into(),
                label: "Weekly (7d)".into(),
                remaining_percent: Some(f64::NAN),
                used_percent: Some(95.0),
                window_seconds: Some(604_800),
                resets_at: Some(now() + Duration::hours(72)),
                extra_note: None,
            },
            window("five_hour", "Session (5h)", 85.0, 180),
        ];
        let q_recover = resolve_record_model_quota(&acc_recover, None);
        assert!(q_recover.is_known);
        assert_eq!(q_recover.remaining_pct, Some(5.0));
        assert!(!q_recover.depleted);

        // 2. remaining_percent = NaN and used_percent = None on weekly window MUST NOT admit on 5h window alone
        let mut acc_nan = acc_recover.clone();
        acc_nan.windows[0].used_percent = None;
        let q_nan = resolve_record_model_quota(&acc_nan, None);
        assert!(!q_nan.is_known);
        assert_eq!(q_nan.remaining_pct, None);
        assert!(!q_nan.depleted);

        let dash_nan = dashboard(vec![acc_nan]);
        let plan_nan = plan_execution(&dash_nan, &RoutingQuery::default());
        assert!(!plan_nan.ready_to_launch);
        assert_eq!(plan_nan.blocking_reason.as_deref(), Some("Quota unknown"));

        // 3. Scoped Opus window = NaN fails closed for Opus while Sonnet remains known
        let mut claude_scoped = account(Claude, 85.0);
        claude_scoped.windows.extend([
            QuotaWindow {
                id: "seven_day_opus".into(),
                label: "Opus Weekly".into(),
                remaining_percent: Some(f64::NAN),
                used_percent: None,
                window_seconds: Some(604_800),
                resets_at: Some(now() + Duration::hours(72)),
                extra_note: None,
            },
            window("seven_day_sonnet", "Sonnet Weekly", 60.0, 700),
        ]);
        let q_opus = resolve_record_model_quota(&claude_scoped, Some("opus"));
        assert!(!q_opus.is_known);
        assert_eq!(q_opus.remaining_pct, None);
        let q_sonnet = resolve_record_model_quota(&claude_scoped, Some("sonnet"));
        assert!(q_sonnet.is_known);
        assert_eq!(q_sonnet.remaining_pct, Some(60.0));
    }

    #[test]
    fn depleted_window_paired_with_nan_sibling_never_fails_open() {
        // Regression for P1 #2: `seven_day = 0%`, `seven_day_opus = NaN`, `five_hour = 85%`
        // wiped `weekly_remaining` to `None` in `Pool::gauges()`, which previously fell back
        // to `session_remaining = Some(85.0)` with `depleted = false` -> `ready_to_launch = true`.
        let mut claude_exhausted = account(Claude, 0.0);
        claude_exhausted.windows = vec![
            window("seven_day", "Weekly (7d)", 0.0, 3600),
            QuotaWindow {
                id: "seven_day_opus".into(),
                label: "Opus Weekly".into(),
                remaining_percent: Some(f64::NAN),
                used_percent: None,
                window_seconds: Some(604_800),
                resets_at: Some(now() + Duration::hours(72)),
                extra_note: None,
            },
            window("five_hour", "Session (5h)", 85.0, 180),
        ];

        let q_opus = resolve_record_model_quota(&claude_exhausted, Some("opus"));
        assert!(q_opus.is_known);
        assert!(q_opus.depleted);
        assert_eq!(q_opus.remaining_pct, Some(0.0));

        // 1) Scoped Opus depleted (`0%`) + NaN Opus sibling while aggregate `seven_day` (`85%`) keeps
        //    the account ranked in `dash.recommendations` even without Banked Resets:
        let mut opus_exhausted = account(Claude, 85.0);
        opus_exhausted.windows = vec![
            window("seven_day", "Weekly (7d)", 85.0, 3600),
            window("seven_day_opus", "Opus Weekly", 0.0, 3600),
            QuotaWindow {
                id: "seven_day_opus_tier2".into(),
                label: "Opus Extended Weekly".into(),
                remaining_percent: Some(f64::NAN),
                used_percent: None,
                window_seconds: Some(604_800),
                resets_at: Some(now() + Duration::hours(72)),
                extra_note: None,
            },
            window("five_hour", "Session (5h)", 85.0, 180),
        ];
        let dash_opus = dashboard(vec![opus_exhausted]);
        assert_eq!(dash_opus.recommendations.len(), 1);
        let plan_opus = plan_execution(
            &dash_opus,
            &RoutingQuery {
                provider: Some(Claude),
                model: Some("opus".into()),
                ..Default::default()
            },
        );
        assert!(
            !plan_opus.ready_to_launch,
            "exhausted Opus window paired with NaN Opus sibling must never fail open"
        );
        assert_eq!(plan_opus.blocking_reason.as_deref(), Some("Quota exhausted"));

        // 2) `seven_day = 0%`, `seven_day_opus = NaN`, `five_hour = 85%`:
        //    - Without Banked Reset: omitted from `recommendations`, so `ready_to_launch = false`.
        //    - With a usable Banked Reset: ranked #1 in `recommendations`; previously `depleted` was
        //      falsely `false` so `redeem` was `false` and `ready_to_launch` was `true`! Now blocked
        //      with `Redeem Banked Reset`.
        let dash_unbanked = dashboard(vec![claude_exhausted.clone()]);
        assert!(
            !plan_execution(
                &dash_unbanked,
                &RoutingQuery {
                    provider: Some(Claude),
                    model: Some("opus".into()),
                    ..Default::default()
                },
            )
            .ready_to_launch
        );

        claude_exhausted.manual_banked_resets = serde_json::from_value(json!([{
            "id": "br-opus",
            "source": "manual",
            "label": "Banked Reset",
            "usable_now": true,
            "expires_at": now() + Duration::hours(4)
        }]))
        .unwrap();
        let dash_banked = dashboard(vec![claude_exhausted.clone()]);
        assert_eq!(dash_banked.recommendations.len(), 1);
        let plan_banked = plan_execution(
            &dash_banked,
            &RoutingQuery {
                provider: Some(Claude),
                model: Some("opus".into()),
                ..Default::default()
            },
        );
        assert!(!plan_banked.ready_to_launch);
        assert_eq!(plan_banked.required_action.as_deref(), Some("Redeem Banked Reset"));
        assert_eq!(
            plan_banked.blocking_reason.as_deref(),
            Some("Quota exhausted. A Banked Reset is required.")
        );

        // Mirror case on 5h session group: leading NaN/None 5h sibling (so advisor still ranks the
        // account on its 85% weekly window) followed by a depleted 0% 5h window.
        let mut session_exhausted = account(Claude, 85.0);
        session_exhausted.windows = vec![
            window("seven_day", "Weekly (7d)", 85.0, 3600),
            QuotaWindow {
                id: "five_hour_alt".into(),
                label: "Primary Session (5h)".into(),
                remaining_percent: None,
                used_percent: None,
                window_seconds: Some(18_000),
                resets_at: Some(now() + Duration::hours(2)),
                extra_note: None,
            },
            window("five_hour", "Session (5h)", 0.0, 120),
        ];
        let dash_sess = dashboard(vec![session_exhausted]);
        assert_eq!(dash_sess.recommendations.len(), 1);
        let plan_sess = plan_execution(&dash_sess, &RoutingQuery::default());
        assert!(!plan_sess.ready_to_launch);
        assert_eq!(plan_sess.blocking_reason.as_deref(), Some("Quota exhausted"));
    }
}
