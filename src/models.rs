use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Antigravity,
    Codex,
    Claude,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::Codex => "OpenAI Codex",
            Self::Claude => "Claude",
        }
    }

    pub fn default_native_app(&self) -> &'static str {
        match self {
            Self::Antigravity => "Antigravity App (Gemini / Claude)",
            Self::Codex => "Codex App / CLI",
            Self::Claude => "Claude Code / Web",
        }
    }

    pub fn default_task_tags(&self) -> Vec<String> {
        match self {
            Self::Antigravity => vec!["coding".into(), "agent".into()],
            Self::Codex => vec!["coding".into(), "refactoring".into()],
            Self::Claude => vec!["reasoning".into(), "writing".into(), "coding".into()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountSource {
    LocalAuto,
    OAuth,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCredentials {
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub external_account_id: Option<String>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BankedResetCredit {
    pub id: String,
    pub label: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub source: String, // "codex_api" | "claude_api" | "manual"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_now: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_requires_limit: Option<bool>,
    /// Computed effective expiry when non-renewing subscription forfeits the reset earlier (Claude)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_expires_at: Option<DateTime<Utc>>,
    /// True when effective_expires_at was pulled forward by subscription cancellation/non-renewal
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_by_subscription: Option<bool>,
    /// Provider survival policy on cancel: "forfeited_on_cancel" | "survives_on_resubscribe" | "locked_on_cancel"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survival_policy: Option<String>,
    /// Optional raw window keys cleared by this reset credit (e.g. Claude `cedar_ember.grants[].clears`:
    /// `["five_hour", "seven_day", "seven_day_overage_included"]`). Empty means all primary quota windows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clears: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Session5hMode {
    /// Confirmed weekly-only plan/account with no 5-hour rolling session limit
    /// (e.g., Claude Ultra $200, weekly-only Codex Pro / Pro Max).
    WeeklyOnly,
    /// Account has a 5-hour rolling session limit (e.g., Claude Pro / Max 5x,
    /// Antigravity, or any account reporting a live provider 5h window).
    Capped,
    /// Cannot yet be confirmed (e.g., unsynced/empty payload or ambiguous legacy tier).
    Unknown,
}

impl Session5hMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WeeklyOnly => "weekly_only",
            Self::Capped => "capped",
            Self::Unknown => "unknown",
        }
    }
}

/// Returns true for model/app-scoped secondary windows (Fable, Spark, Sonnet, Opus, OAuth Apps, Cowork)
/// that must never be mistaken for an account's aggregate weekly quota or primary 5h session window.
pub fn is_scoped_secondary_window(w: &QuotaWindow) -> bool {
    let id = w.id.to_ascii_lowercase();
    let l = w.label.to_ascii_lowercase();
    l.contains("spark")
        || id.contains("spark")
        || l.contains("fable")
        || id.contains("fable")
        || id.contains("overage_included")
        || l.contains("sonnet")
        || id.contains("sonnet")
        || l.contains("opus")
        || id.contains("opus")
        || l.contains("oauth apps")
        || id.contains("oauth_apps")
        || l.contains("cowork")
        || id.contains("cowork")
}

/// Returns true if a quota window represents a primary 5-hour rolling session bucket.
pub fn is_primary_5h_window(w: &QuotaWindow) -> bool {
    if is_scoped_secondary_window(w) {
        return false;
    }
    let id = w.id.to_ascii_lowercase();
    let l = w.label.to_ascii_lowercase();
    id == "five_hour"
        || w.window_seconds.is_some_and(|s| s <= 21_600)
        || l.contains("5h")
        || l.contains("session")
}

/// Returns true for a live provider-reported 5h window (excluding synthetic manual-session entries).
pub fn is_provider_5h_window(w: &QuotaWindow) -> bool {
    is_primary_5h_window(w) && w.id != "manual-session"
}

/// Returns true if a quota window represents an account's aggregate weekly (7d) quota bucket,
/// explicitly excluding scoped secondary caps (Fable, Spark, Sonnet, Opus, OAuth Apps, Cowork).
pub fn is_aggregate_weekly_window(w: &QuotaWindow) -> bool {
    if is_scoped_secondary_window(w) || is_primary_5h_window(w) {
        return false;
    }
    let id = w.id.to_ascii_lowercase();
    let l = w.label.to_ascii_lowercase();
    id == "seven_day"
        || w.window_seconds.is_some_and(|s| s >= 86_400)
        || l.contains("weekly")
        || l.contains("7d")
}

pub fn claude_plan_is_explicit_ultra(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    [plan, billing_plan]
        .into_iter()
        .flatten()
        .any(|s| s.to_ascii_lowercase().contains("ultra"))
}

pub fn billing_monthly_cost_usd(monthly_cost: Option<f64>, currency: Option<&str>) -> Option<f64> {
    monthly_cost.map(|cost| match currency.map(str::trim) {
        Some(c) if c.eq_ignore_ascii_case("krw") || c == "₩" => cost / 1450.0,
        _ => cost,
    })
}

pub fn claude_plan_is_200_tier(
    plan: Option<&str>,
    billing_plan: Option<&str>,
    monthly_cost_usd: Option<f64>,
) -> bool {
    if claude_plan_is_explicit_ultra(plan, billing_plan) {
        return true;
    }
    if monthly_cost_usd.is_some_and(|c| c >= 190.0) {
        return true;
    }
    [plan, billing_plan].into_iter().flatten().any(|s| {
        let low = s.to_ascii_lowercase().replace('×', "x");
        low.contains("20x") || low.contains("200")
    })
}

fn codex_plan_is_weekly_only_tier(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    [plan, billing_plan].into_iter().flatten().any(|s| {
        let low = s.trim().to_ascii_lowercase();
        if low.is_empty() || low.contains("plus") {
            return false;
        }
        low.contains("promax")
            || low.contains("pro max")
            || low.contains("pro_max")
            || low.contains("500")
            || low.contains("200")
            || low == "pro"
            || low.starts_with("pro ")
            || low.ends_with(" pro")
            || low.contains("codex pro")
    })
}

fn claude_plan_is_known_5h_capped(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    if claude_plan_is_explicit_ultra(plan, billing_plan) {
        return false;
    }
    [plan, billing_plan].into_iter().flatten().any(|s| {
        let low = s.trim().to_ascii_lowercase().replace('×', "x");
        if low.is_empty() || low.contains("20x") || low.contains("200") {
            return false;
        }
        low.contains("pro")
            || low.contains("5x")
            || low.contains("100")
            || low.contains("team")
            || low.contains("enterprise")
            || low == "max"
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub id: String,
    pub label: String,
    pub remaining_percent: Option<f64>,
    pub used_percent: Option<f64>,
    pub window_seconds: Option<u64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub extra_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyTokenBucket {
    pub date: String, // YYYY-MM-DD
    pub tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageProfileStats {
    pub current_window_tokens: Option<u64>,
    pub last_7d_tokens: Option<u64>,
    pub peak_daily_tokens: Option<u64>,
    pub calibrated_weekly_capacity: Option<u64>,
    #[serde(default)]
    pub daily_tokens_7d: Vec<DailyTokenBucket>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingInfo {
    pub renewal_day: Option<u8>,
    pub next_renewal_date: Option<String>,
    pub monthly_cost: Option<f64>,
    pub currency: Option<String>,
    pub plan_name: Option<String>,
    #[serde(default)]
    pub custom_weekly_tokens: Option<u64>,
    #[serde(default = "default_true")]
    pub auto_renew: bool,
    /// Origin of renewal_day / next_renewal_date: "api" (exact provider API),
    /// "api_anchor" (subscription_created_at anchor), "manual" (user edited), or None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewal_source: Option<String>,
    /// When true, API-detected `extra_credits_balance` represents prepaid/promotional credits
    /// (not a postpaid spend limit) and contributes to pre-expiry burn urgency.
    #[serde(default)]
    pub extra_credits_is_prepaid: bool,
    /// Optional manually tracked prepaid / promotional credits (USD)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_promo_credits_usd: Option<f64>,
    /// Optional expiry date (`YYYY-MM-DD`) for manually tracked prepaid / promotional credits
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_promo_credits_expires_at: Option<String>,
    /// Optional per-account billing country override ("KR" | "US" | "JP" | "UK" | "DE" | "CA" | "AU" | "OTHER")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

impl Default for BillingInfo {
    fn default() -> Self {
        Self {
            renewal_day: None,
            next_renewal_date: None,
            monthly_cost: None,
            currency: None,
            plan_name: None,
            custom_weekly_tokens: None,
            auto_renew: true,
            renewal_source: None,
            extra_credits_is_prepaid: false,
            manual_promo_credits_usd: None,
            manual_promo_credits_expires_at: None,
            country: None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_reset_countdown_minutes() -> Vec<u32> {
    vec![60, 30, 15, 5, 1, 0]
}

fn default_auto_start_hour() -> u8 {
    7
}

fn default_auto_end_hour() -> u8 {
    22
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoStart5hSettings {
    /// Master switch: automatically send a tiny 1-token ping to start idle 5h rolling session timers
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Local clock hour (0..=23) when auto-start window opens (default: 07:00)
    #[serde(default = "default_auto_start_hour")]
    pub active_start_hour: u8,
    /// Local clock hour (0..=23) when auto-start window closes (default: 22:00)
    #[serde(default = "default_auto_end_hour")]
    pub active_end_hour: u8,
    #[serde(default = "default_true")]
    pub claude: bool,
    #[serde(default = "default_true")]
    pub antigravity: bool,
    #[serde(default = "default_true")]
    pub codex: bool,
}

impl Default for AutoStart5hSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            active_start_hour: default_auto_start_hour(),
            active_end_hour: default_auto_end_hour(),
            claude: true,
            antigravity: true,
            codex: true,
        }
    }
}

fn default_auto_redeem_lead_minutes() -> u32 {
    3
}

/// Automatically redeems an expiring Claude/Codex API Banked Reset right before its exact expiry
/// when at least one covered quota window has usage >= 1%.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoRedeemBankedSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Minutes before exact API expiry to auto-redeem (clamped 1..=60, default 3).
    #[serde(default = "default_auto_redeem_lead_minutes")]
    pub lead_minutes: u32,
    #[serde(default = "default_true")]
    pub claude: bool,
    #[serde(default = "default_true")]
    pub codex: bool,
}

impl AutoRedeemBankedSettings {
    pub fn normalized_lead_minutes(&self) -> u32 {
        self.lead_minutes.clamp(1, 60)
    }

    pub fn provider_enabled(&self, provider: ProviderKind) -> bool {
        if !self.enabled {
            return false;
        }
        match provider {
            ProviderKind::Claude => self.claude,
            ProviderKind::Codex => self.codex,
            ProviderKind::Antigravity => false,
        }
    }
}

impl Default for AutoRedeemBankedSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            lead_minutes: default_auto_redeem_lead_minutes(),
            claude: true,
            codex: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelegramSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bot_token: Option<String>,
    #[serde(default)]
    pub bot_username: Option<String>,
    #[serde(default)]
    pub chat_id: Option<i64>,
    #[serde(default)]
    pub chat_label: Option<String>,
    #[serde(default = "default_true")]
    pub notify_alerts: bool,
    #[serde(default = "default_true")]
    pub notify_sessions: bool,
    #[serde(default = "default_true")]
    pub allow_remote_commands: bool,
}

impl Default for TelegramSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bot_token: None,
            bot_username: None,
            chat_id: None,
            chat_label: None,
            notify_alerts: true,
            notify_sessions: true,
            allow_remote_commands: true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicTelegramStatus {
    pub enabled: bool,
    pub connected: bool,
    pub pairing: bool,
    pub bot_username: Option<String>,
    pub deep_link: Option<String>,
    pub chat_label: Option<String>,
    pub chat_id_masked: Option<String>,
    pub notify_alerts: bool,
    pub notify_sessions: bool,
    pub allow_remote_commands: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub banked_expiry_24h: bool,
    #[serde(default = "default_true")]
    pub renewal_d3: bool,
    #[serde(default = "default_true")]
    pub codex_reset_signal: bool,
    /// Alert when #1 Burn Priority switches to a different account (e.g. global reset, urgent expiry, 5h bottleneck)
    #[serde(default = "default_true")]
    pub priority_change: bool,
    /// Alert when OpenAI / Claude / Google service status degrades or recovers
    #[serde(default = "default_true")]
    pub service_outage: bool,
    #[serde(default = "default_true")]
    pub session_recovery: bool,
    /// Alert when an active AI coding session (Claude/Codex/Antigravity) finishes working
    #[serde(default = "default_true")]
    pub session_done: bool,
    /// Waiting-mode countdown when a quota window is depleted (<= 5%): 60m/30m/15m/5m/1m/done
    #[serde(default = "default_true")]
    pub reset_countdown_enabled: bool,
    #[serde(default = "default_reset_countdown_minutes")]
    pub reset_countdown_minutes: Vec<u32>,
    /// Unused-quota evaporation warning when substantial quota remains (20%..99%):
    /// 5h session 1h before reset, weekly 24h & 6h before reset.
    #[serde(default = "default_true")]
    pub unused_quota_warning: bool,
    /// D-3 reminder before billing renewal for non-rollover monthly subscription perk credits (e.g. OpenAI/Claude API credits)
    #[serde(default = "default_true")]
    pub perk_credit_expiry: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            banked_expiry_24h: true,
            renewal_d3: true,
            codex_reset_signal: true,
            priority_change: true,
            service_outage: true,
            session_recovery: true,
            session_done: true,
            reset_countdown_enabled: true,
            reset_countdown_minutes: default_reset_countdown_minutes(),
            unused_quota_warning: true,
            perk_credit_expiry: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    pub provider: ProviderKind,
    pub source: AccountSource,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub native_app_note: Option<String>,
    /// Optional per-account macOS browser ID ("comet" | "firefox" | "chrome" | "brave" | "safari" | "arc" | "dia" | "edge" | "zen")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_browser: Option<String>,
    #[serde(default)]
    pub task_tags: Vec<String>,
    #[serde(default)]
    pub billing: BillingInfo,
    #[serde(default)]
    pub manual_banked_resets: Vec<BankedResetCredit>,
    #[serde(default)]
    pub api_banked_resets: Vec<BankedResetCredit>,
    #[serde(default)]
    pub windows: Vec<QuotaWindow>,
    #[serde(default)]
    pub extra_credits_balance: Option<f64>,
    #[serde(default)]
    pub profile_stats: Option<UsageProfileStats>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub credentials: Option<AccountCredentials>,
    /// Static catalog perk IDs marked as linked/claimed by the user (e.g. "openai_api_credits", "claude_api_credits")
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claimed_perks: Vec<String>,
}

impl AccountRecord {
    /// Single-source-of-truth 5h rolling session capability resolver used across providers,
    /// timer dispatch, advisor, notifier, CLI/MCP, web, macOS, and Android.
    pub fn session_5h_mode(&self) -> Session5hMode {
        // Live provider-reported 5h telemetry always overrides stale plan labels.
        if self.windows.iter().any(is_provider_5h_window) {
            return Session5hMode::Capped;
        }
        let has_agg_weekly = self.windows.iter().any(is_aggregate_weekly_window);
        match self.provider {
            ProviderKind::Claude => {
                if claude_plan_is_explicit_ultra(
                    self.plan.as_deref(),
                    self.billing.plan_name.as_deref(),
                ) {
                    return Session5hMode::WeeklyOnly;
                }
                if self.source == AccountSource::Manual
                    && self.windows.iter().any(is_primary_5h_window)
                {
                    return Session5hMode::Capped;
                }
                if claude_plan_is_known_5h_capped(
                    self.plan.as_deref(),
                    self.billing.plan_name.as_deref(),
                ) {
                    return Session5hMode::Capped;
                }
                let cost_usd = billing_monthly_cost_usd(
                    self.billing.monthly_cost,
                    self.billing.currency.as_deref(),
                );
                if claude_plan_is_200_tier(
                    self.plan.as_deref(),
                    self.billing.plan_name.as_deref(),
                    cost_usd,
                ) && has_agg_weekly
                    && self.last_error.is_none()
                {
                    return Session5hMode::WeeklyOnly;
                }
                Session5hMode::Unknown
            }
            ProviderKind::Codex => {
                if self.source == AccountSource::Manual
                    && self.windows.iter().any(is_primary_5h_window)
                {
                    return Session5hMode::Capped;
                }
                if self.source == AccountSource::Manual {
                    if has_agg_weekly
                        && codex_plan_is_weekly_only_tier(
                            self.plan.as_deref(),
                            self.billing.plan_name.as_deref(),
                        )
                    {
                        return Session5hMode::WeeklyOnly;
                    }
                    return Session5hMode::Unknown;
                }
                if has_agg_weekly && self.last_error.is_none() {
                    return Session5hMode::WeeklyOnly;
                }
                Session5hMode::Unknown
            }
            ProviderKind::Antigravity => {
                if self.windows.iter().any(is_primary_5h_window) || has_agg_weekly {
                    Session5hMode::Capped
                } else {
                    Session5hMode::Unknown
                }
            }
        }
    }

    pub fn is_weekly_only(&self) -> bool {
        self.session_5h_mode() == Session5hMode::WeeklyOnly
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnPace {
    /// Average daily tokens burned over the last 7 days
    pub avg_daily_tokens: u64,
    /// Daily tokens required to finish current weekly window before reset
    pub required_daily_tokens: u64,
    /// Tokens projected to evaporate unused at weekly reset if current pace continues
    pub projected_waste_tokens: u64,
    /// Days until hitting 0% at current pace (if over-burning)
    pub projected_days_to_empty: Option<f64>,
    /// "under_burning" | "on_track" | "over_burning"
    pub status: String,
    /// Last 7 days daily token buckets for sparkline
    pub daily_history: Vec<DailyTokenBucket>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnPlan {
    /// Binding deadline timestamp producing peak required daily burn pressure
    pub deadline_at: Option<DateTime<Utc>>,
    /// Binding deadline reason: "banked_expiry" | "banked_and_weekly" | "subscription_end" | "credit_expiry" | "weekly_reset"
    pub deadline_kind: Option<String>,
    /// Total USD to burn by `deadline_at` (firm + conditional)
    pub must_burn_usd: f64,
    /// Total tokens corresponding to `must_burn_usd`
    pub must_burn_tokens: u64,
    /// Firm expiring USD (current weekly + Claude forfeited resets + expiring resets + prepaid credits)
    pub firm_usd: f64,
    /// Conditional USD (Codex banked resets that survive only if resubscribed before their own expiry)
    pub conditional_usd: f64,
    /// Number of banked resets counted in `must_burn_usd`
    pub banked_included: usize,
    /// Peak required daily burn rate ($/day) across all upcoming deadlines
    pub pressure_usd_per_day: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TokenEstimate {
    pub tier_label: String,
    pub effective_monthly_usd: f64,
    pub price_inferred: bool,
    pub weekly_capacity_tokens: u64,
    pub remaining_weekly_tokens: Option<u64>,
    pub banked_reset_tokens: u64,
    pub total_available_tokens: Option<u64>,
    pub remaining_weekly_value_usd: Option<f64>,
    pub banked_reset_value_usd: f64,
    pub total_available_value_usd: Option<f64>,
    pub expiring_banked_7d_count: usize,
    pub expiring_banked_7d_tokens: u64,
    pub expiring_banked_7d_value_usd: f64,
    pub daily_burn_target_usd: Option<f64>,
    pub actual_7d_tokens: Option<u64>,
    pub estimation_source: String,
    pub burn_pace: Option<BurnPace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burn_plan: Option<BurnPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubscriptionPerk {
    pub id: String,
    /// "api_credits" | "storage" | "media" | "compute" | "ecosystem" | "productivity"
    pub category: String,
    pub title: String,
    pub summary: String,
    /// "available" | "caveat" | "unavailable_in_region"
    pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_note: Option<String>,
    /// "automatic" | "one_time_auto_renew" | "monthly_manual"
    pub claim_cadence: String,
    pub requires_claim: bool,
    pub claimed: bool,
    pub resets_monthly: bool,
    pub family_shareable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct AccountPerksSummary {
    pub tier_key: String,
    pub tier_ambiguous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_hint: Option<String>,
    pub effective_country: String,
    /// "account" | "currency" | "global" | "timezone" | "fallback"
    pub country_source: String,
    pub catalog_updated: String,
    pub available_count: usize,
    pub caveat_count: usize,
    pub unavailable_count: usize,
    pub unclaimed_action_count: usize,
    pub monthly_api_credit_usd: f64,
    pub expiring_monthly_credit_usd: f64,
    #[serde(default)]
    pub items: Vec<SubscriptionPerk>,
}

/// Safe metadata for a user-registered API key stored in macOS Keychain.
/// Raw API keys are NEVER persisted in `store.json` or returned by any API.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiCreditVaultMeta {
    pub has_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Active billing cycle key (e.g. "2026-12-11" or "2026-12") so monthly spend auto-resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_key: Option<String>,
    #[serde(default)]
    pub spent_usd: f64,
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhausted_cycle_key: Option<String>,
    /// Computed live when building PublicAccount (not relied upon from disk).
    #[serde(default)]
    pub exhausted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_models: Vec<String>,
    /// Whether an optional organization Admin API Key (`sk-admin-...` / `sk-ant-admin...`) is stored in Keychain.
    #[serde(default)]
    pub has_admin_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_key_hint: Option<String>,
    /// Live-synced cycle spend in USD (from Admin Costs API or Web Console).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_spent_usd: Option<f64>,
    /// Live-synced remaining credit balance in USD (from Web Console Credit Grants / Billing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_remaining_usd: Option<f64>,
    /// Optional total granted credit pool observed on Web Console (e.g. $500 or Google 12-mo rollover).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_total_usd: Option<f64>,
    /// Cycle key for which `live_*` values were synced (prevents stale numbers leaking into next cycle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_cycle_key: Option<String>,
    /// Source of live balance/spend: `"web_console"` | `"admin_api"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_balance_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_synced_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_sync_error: Option<String>,
    /// Snapshot of local `spent_usd` when `live_*` was recorded, so subsequent local calls add delta without double-counting.
    #[serde(default)]
    pub live_baseline_local_spent_usd: f64,
}

/// Safe, token-free API credit summary projected into `DashboardResponse` for the Quotas and Sessions UI.
#[derive(Debug, Clone, Serialize)]
pub struct ApiCreditAccountSummary {
    pub account_id: String,
    pub provider: ProviderKind,
    pub has_key: bool,
    pub has_admin_key: bool,
    pub is_active_api_credit: bool,
    pub monthly_allowance_usd: f64,
    pub spent_usd: f64,
    pub remaining_usd: f64,
    /// `"web_console"` | `"admin_api"` | `"local_estimate"`
    pub balance_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_synced_at: Option<DateTime<Utc>>,
    pub resets_monthly: bool,
    pub next_expiry_iso: Option<String>,
    pub days_until_expiry: Option<i64>,
    pub exhausted: bool,
    pub over_allowance: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub source: AccountSource,
    pub label: String,
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_account_id: Option<String>,
    pub plan: Option<String>,
    pub native_app_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_browser: Option<String>,
    pub task_tags: Vec<String>,
    pub billing: BillingInfo,
    pub next_renewal_iso: Option<String>,
    pub renewal_days_left: Option<i64>,
    pub banked_resets: Vec<BankedResetCredit>,
    pub earliest_banked_expiry_hours: Option<f64>,
    pub windows: Vec<QuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_5h_mode: Option<Session5hMode>,
    pub extra_credits_balance: Option<f64>,
    pub token_estimate: TokenEstimate,
    #[serde(default)]
    pub perks: AccountPerksSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_credit_vault: Option<ApiCreditVaultMeta>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub has_credentials: bool,
    pub is_active_local: bool,
    #[serde(default)]
    pub is_active_api_credit: bool,
    pub enabled: bool,
    pub burn_score: f64,
    pub burn_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledBrowser {
    pub id: String,
    pub name: String,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimelineEvent {
    pub id: String,
    pub kind: String, // "banked_expiry" | "weekly_reset" | "renewal" | "subscription_end" | "credit_expiry" | "global_reset" | "promo_expiry"
    pub at: DateTime<Utc>,
    pub days_from_now: f64,
    pub provider: Option<ProviderKind>,
    pub account_id: Option<String>,
    pub account_label: String,
    pub title: String,
    pub detail: String,
    pub urgent: bool,
    /// Original nominal timestamp before subscription-end pull-forward (e.g. Claude banked reset)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal_at: Option<DateTime<Utc>>,
    /// Estimated USD value at risk at this event
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_usd: Option<f64>,
    /// Estimated tokens associated with this event
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Remaining quota percentage (for weekly reset spans)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    /// Policy tag: "forfeit_on_cancel" | "survives_on_resubscribe" | "credits_locked" | "prepaid_at_risk" | "auto_renew"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_tag: Option<String>,
    /// Localized policy explanation for tooltips / CLI
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromoEvent {
    pub id: String,
    pub provider: Option<ProviderKind>,
    pub title: String,
    pub description: String,
    pub event_type: String,
    pub starts_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub url: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexResetForecast {
    pub updated_at: Option<String>,
    pub prob_24h: Option<i64>,
    pub prob_48h: Option<i64>,
    pub last_reset_at: Option<String>,
    pub age_days: Option<f64>,
    pub recent_median_days: Option<f64>,
    pub accelerating: Option<bool>,
    pub state: Option<String>,
    pub time_window_label: Option<String>,
    pub context_summary: Option<String>,
    pub official_signal: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsFeedItem {
    pub id: String,
    pub source: String,
    pub provider: Option<ProviderKind>,
    pub author: String,
    pub title: String,
    pub text: String,
    pub url: Option<String>,
    pub published_at: Option<String>,
    pub kind: String,
    pub is_reset_signal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpcomingGlobalReset {
    pub id: String,
    pub provider: ProviderKind,
    pub author: String,
    pub summary: String,
    pub url: Option<String>,
    /// Exact scheduled global reset timestamp in UTC (rendered in the user's local timezone)
    pub target_at: Option<DateTime<Utc>>,
    /// End of announced reset window — once past, no longer boosts priority
    pub end_at: Option<DateTime<Utc>>,
    pub announced_at: Option<DateTime<Utc>>,
    pub confidence: i64,
    pub signal_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NewsSnapshot {
    pub fetched_at: Option<DateTime<Utc>>,
    pub codex_forecast: Option<CodexResetForecast>,
    pub feed_items: Vec<NewsFeedItem>,
    #[serde(default)]
    pub upcoming_resets: Vec<UpcomingGlobalReset>,
    pub fetch_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnRecommendation {
    pub rank: usize,
    pub account_id: String,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub label: String,
    pub email: Option<String>,
    pub tier_label: String,
    pub native_app_note: String,
    pub task_tags: Vec<String>,
    pub score: f64,
    pub urgency: String,
    pub headline: String,
    pub action_tip: String,
    pub reasons: Vec<String>,
    pub session_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_5h_mode: Option<Session5hMode>,
    pub weekly_remaining: Option<f64>,
    pub remaining_weekly_tokens: Option<u64>,
    pub total_available_tokens: Option<u64>,
    pub remaining_weekly_value_usd: Option<f64>,
    pub total_available_value_usd: Option<f64>,
    pub banked_count: usize,
    pub earliest_banked_expiry_hours: Option<f64>,
    pub renewal_days_left: Option<i64>,
    pub auto_renew: bool,
    pub subscription_cutoff_risk: bool,
    pub surviving_banked_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardSummary {
    pub total_accounts: usize,
    pub total_banked_resets: usize,
    pub expiring_banked_resets_72h: usize,
    pub expiring_banked_resets_7d: usize,
    pub upcoming_renewals_7d: usize,
    pub ending_subscriptions_7d: usize,
    pub ending_subscriptions_14d: usize,
    pub total_remaining_tokens: u64,
    pub total_banked_tokens: u64,
    pub total_available_tokens: u64,
    pub total_remaining_weekly_value_usd: f64,
    pub total_available_value_usd: f64,
    pub monthly_cost_krw: f64,
    pub monthly_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceStatusItem {
    pub provider: ProviderKind,
    pub name: String,
    /// "none" | "minor" | "major" | "critical" | "unknown"
    pub indicator: String,
    pub description: String,
    pub url: String,
    pub updated_at: DateTime<Utc>,
}

fn default_menu_bar_mode() -> String {
    "overall".into()
}

fn default_sync_interval_mins() -> u32 {
    10
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardResponse {
    pub generated_at: DateTime<Utc>,
    pub summary: DashboardSummary,
    pub recommendations: Vec<BurnRecommendation>,
    pub timeline: Vec<TimelineEvent>,
    pub accounts: Vec<PublicAccount>,
    pub news: NewsSnapshot,
    pub promo_events: Vec<PromoEvent>,
    pub notifications: NotificationSettings,
    pub auto_start_5h: AutoStart5hSettings,
    pub auto_redeem_banked: AutoRedeemBankedSettings,
    #[serde(default)]
    pub keep_awake_for_banked_redeem: bool,
    pub auto_failover_codex: bool,
    pub menu_bar_mode: String,
    pub sync_interval_mins: u32,
    pub service_status: Vec<ServiceStatusItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_country: Option<String>,
    pub resolved_default_country: String,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub active_api_accounts: std::collections::HashMap<ProviderKind, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_credit_summaries: Vec<ApiCreditAccountSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyQuotaDelta {
    /// YYYY-MM-DD (UTC)
    pub date: String,
    /// Accumulated positive weekly-window used_percent deltas observed from server APIs on this date
    pub used_pct_delta: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountUsageLedger {
    pub provider: ProviderKind,
    pub last_weekly_used_pct: Option<f64>,
    pub last_weekly_resets_at: Option<DateTime<Utc>>,
    /// Initial seed captured on first observation of an account (represents usage across the
    /// current 7-day window prior to incremental tracking)
    #[serde(default)]
    pub seed_used_pct: f64,
    #[serde(default)]
    pub seed_window_resets_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub daily_deltas: Vec<DailyQuotaDelta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedStore {
    pub accounts: Vec<AccountRecord>,
    pub promo_events: Vec<PromoEvent>,
    #[serde(default)]
    pub notifications: NotificationSettings,
    #[serde(default)]
    pub auto_start_5h: AutoStart5hSettings,
    #[serde(default)]
    pub auto_redeem_banked: AutoRedeemBankedSettings,
    #[serde(default = "default_true")]
    pub auto_failover_codex: bool,
    #[serde(default)]
    pub telegram: TelegramSettings,
    #[serde(default = "default_menu_bar_mode")]
    pub menu_bar_mode: String,
    #[serde(default = "default_sync_interval_mins")]
    pub sync_interval_mins: u32,
    #[serde(default)]
    pub usage_ledger: std::collections::HashMap<String, AccountUsageLedger>,
    #[serde(default)]
    pub ledger_version: u32,
    /// Optional global default country code ("KR" | "US" | "JP" | "UK" | "DE" | "CA" | "AU" | "OTHER")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_country: Option<String>,
    /// Safe metadata (masked hint, cycle spend, verified models) for Keychain-backed API credit keys.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub api_credit_vaults: std::collections::HashMap<String, ApiCreditVaultMeta>,
    /// User-pinned priority API credit account ID per provider (sticky; bypassed automatically on exhaustion/cooldown).
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub active_api_accounts: std::collections::HashMap<ProviderKind, String>,
}

#[cfg(test)]
mod session_mode_tests {
    use super::*;

    fn mk_acc(
        provider: ProviderKind,
        source: AccountSource,
        plan: Option<&str>,
        billing: BillingInfo,
        windows: Vec<QuotaWindow>,
    ) -> AccountRecord {
        AccountRecord {
            id: "acc-test".into(),
            provider,
            source,
            label: "Test".into(),
            email: None,
            plan: plan.map(str::to_owned),
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing,
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows,
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
            claimed_perks: vec![],
        }
    }

    fn weekly_win() -> QuotaWindow {
        QuotaWindow {
            id: "seven_day".into(),
            label: "Weekly (7d)".into(),
            remaining_percent: Some(90.0),
            used_percent: Some(10.0),
            window_seconds: Some(604_800),
            resets_at: None,
            extra_note: None,
        }
    }

    fn manual_5h_win() -> QuotaWindow {
        QuotaWindow {
            id: "manual-session".into(),
            label: "Session (5h)".into(),
            remaining_percent: Some(50.0),
            used_percent: Some(50.0),
            window_seconds: Some(18_000),
            resets_at: None,
            extra_note: None,
        }
    }

    #[test]
    fn krw_priced_claude_pro_and_max_5x_stay_capped_not_weekly_only() {
        let pro_krw = mk_acc(
            ProviderKind::Claude,
            AccountSource::Manual,
            Some("Pro"),
            BillingInfo {
                monthly_cost: Some(29_000.0),
                currency: Some("KRW".into()),
                ..Default::default()
            },
            vec![manual_5h_win(), weekly_win()],
        );
        assert_eq!(pro_krw.session_5h_mode(), Session5hMode::Capped);

        let max5x_krw_missing_5h = mk_acc(
            ProviderKind::Claude,
            AccountSource::OAuth,
            Some("Max 5x"),
            BillingInfo {
                monthly_cost: Some(149_000.0),
                currency: Some("KRW".into()),
                ..Default::default()
            },
            vec![weekly_win()],
        );
        assert_eq!(max5x_krw_missing_5h.session_5h_mode(), Session5hMode::Capped);

        // KRW 290,000 (~$200) unnamed synced weekly-only Claude resolves WeeklyOnly
        let ultra_krw_unnamed = mk_acc(
            ProviderKind::Claude,
            AccountSource::OAuth,
            None,
            BillingInfo {
                monthly_cost: Some(290_000.0),
                currency: Some("KRW".into()),
                ..Default::default()
            },
            vec![weekly_win()],
        );
        assert_eq!(ultra_krw_unnamed.session_5h_mode(), Session5hMode::WeeklyOnly);
    }

    #[test]
    fn manual_codex_plus_without_5h_is_not_locked_as_weekly_only() {
        let manual_plus = mk_acc(
            ProviderKind::Codex,
            AccountSource::Manual,
            Some("Plus"),
            BillingInfo::default(),
            vec![weekly_win()],
        );
        assert_eq!(manual_plus.session_5h_mode(), Session5hMode::Unknown);

        let manual_promax = mk_acc(
            ProviderKind::Codex,
            AccountSource::Manual,
            Some("Pro Max"),
            BillingInfo::default(),
            vec![weekly_win()],
        );
        assert_eq!(manual_promax.session_5h_mode(), Session5hMode::WeeklyOnly);

        let oauth_codex_weekly = mk_acc(
            ProviderKind::Codex,
            AccountSource::OAuth,
            Some("promax"),
            BillingInfo::default(),
            vec![weekly_win()],
        );
        assert_eq!(oauth_codex_weekly.session_5h_mode(), Session5hMode::WeeklyOnly);
    }
}
