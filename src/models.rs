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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub source: AccountSource,
    pub label: String,
    pub email: Option<String>,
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
    pub extra_credits_balance: Option<f64>,
    pub token_estimate: TokenEstimate,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub has_credentials: bool,
    pub is_active_local: bool,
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
    pub kind: String, // "banked_expiry" | "weekly_reset" | "renewal" | "promo_expiry"
    pub at: DateTime<Utc>,
    pub days_from_now: f64,
    pub provider: Option<ProviderKind>,
    pub account_id: Option<String>,
    pub account_label: String,
    pub title: String,
    pub detail: String,
    pub urgent: bool,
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
    pub weekly_remaining: Option<f64>,
    pub remaining_weekly_tokens: Option<u64>,
    pub total_available_tokens: Option<u64>,
    pub remaining_weekly_value_usd: Option<f64>,
    pub total_available_value_usd: Option<f64>,
    pub banked_count: usize,
    pub earliest_banked_expiry_hours: Option<f64>,
    pub renewal_days_left: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardSummary {
    pub total_accounts: usize,
    pub total_banked_resets: usize,
    pub expiring_banked_resets_72h: usize,
    pub expiring_banked_resets_7d: usize,
    pub upcoming_renewals_7d: usize,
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
    pub auto_failover_codex: bool,
    pub menu_bar_mode: String,
    pub sync_interval_mins: u32,
    pub service_status: Vec<ServiceStatusItem>,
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
}
