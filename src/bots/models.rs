use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, TimeZone, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::models::{ApiCreditAccountSummary, NewsSnapshot, PersistedStore, ProviderKind};

pub const BOTS_SCHEMA_VERSION: u32 = 1;
pub const MAX_RUN_HISTORY_PER_BOT: usize = 50;
pub const MAX_RUN_HISTORY_TOTAL: usize = 500;
pub const MAX_CONCURRENT_BOT_RUNS: usize = 2;

pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
pub const MIN_TIMEOUT_SECS: u64 = 15;
pub const MAX_TIMEOUT_SECS: u64 = 1800;

pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 65_536;
pub const MIN_MAX_OUTPUT_BYTES: usize = 4_096;
pub const MAX_MAX_OUTPUT_BYTES: usize = 262_144;

pub const DEFAULT_MAX_RUNS_PER_DAY: u32 = 6;
pub const MIN_MAX_RUNS_PER_DAY: u32 = 1;
/// Allow an explicit full day of quarter-hour checks. The default remains six.
pub const MAX_MAX_RUNS_PER_DAY: u32 = 96;

pub const DEFAULT_MAX_QUOTA_AGE_SECS: u64 = 900;
pub const MIN_MAX_QUOTA_AGE_SECS: u64 = 60;
pub const MAX_MAX_QUOTA_AGE_SECS: u64 = 86_400;

/// Longest `ExpiringBankedReset` lookahead (10 years); anything beyond means "whenever it expires".
pub const MAX_BANKED_RESET_WITHIN_HOURS: u32 = 24 * 365 * 10;

pub const NEEDS_YOU_TTL_HOURS: i64 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotPermissionMode {
    #[default]
    ReadOnly,
    WorktreeWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotScheduleKind {
    Cron { expr: String },
    Interval { every_mins: u32 },
    #[default]
    ManualOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveHours {
    pub start_hour: u8,
    pub end_hour: u8,
}

impl ActiveHours {
    pub fn normalized(self) -> Self {
        Self {
            start_hour: self.start_hour.min(23),
            end_hour: self.end_hour.min(23),
        }
    }

    /// Returns whether `hour` (0..=23) falls inside the half-open window `[start_hour, end_hour)`.
    /// Supports midnight wrap-around (e.g., 22..6 matches 22, 23, 0, 1, 2, 3, 4, 5).
    /// When `start_hour == end_hour`, all 24 hours are treated as active.
    #[inline]
    pub fn contains_hour(self, hour: u8) -> bool {
        let h = hour.min(23);
        let start = self.start_hour.min(23);
        let end = self.end_hour.min(23);
        if start == end {
            true
        } else if start < end {
            h >= start && h < end
        } else {
            h >= start || h < end
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotSchedule {
    pub schedule: BotScheduleKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_hours: Option<ActiveHours>,
    pub timezone: String,
    pub catch_up_missed: bool,
}

impl Default for BotSchedule {
    fn default() -> Self {
        Self {
            schedule: BotScheduleKind::ManualOnly,
            active_hours: None,
            timezone: "local".to_owned(),
            catch_up_missed: true,
        }
    }
}

impl BotSchedule {
    pub fn normalized(mut self) -> Self {
        self.timezone = if self.timezone.trim().is_empty() {
            "local".to_owned()
        } else {
            self.timezone.trim().to_owned()
        };
        self.active_hours = self.active_hours.map(ActiveHours::normalized);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuotaTriggerMode {
    #[default]
    ScheduleOnly,
    #[serde(rename = "idle_5h", alias = "idle5h")]
    Idle5h,
    ExpiringBankedReset {
        within_hours: u32,
    },
    ExpiringApiCredit {
        within_days: u32,
        min_remaining_usd: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuotaGatePolicy {
    pub max_quota_age_secs: u64,
    pub min_surplus_pct: f64,
    pub safety_margin_pct: f64,
    pub require_5h_headroom_pct: f64,
    pub trigger: QuotaTriggerMode,
    pub max_runs_per_day: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_daily_spend_usd: Option<f64>,
    pub allow_manual_accounts: bool,
}

impl Default for QuotaGatePolicy {
    fn default() -> Self {
        Self {
            max_quota_age_secs: DEFAULT_MAX_QUOTA_AGE_SECS,
            min_surplus_pct: 15.0,
            safety_margin_pct: 10.0,
            require_5h_headroom_pct: 10.0,
            trigger: QuotaTriggerMode::ScheduleOnly,
            max_runs_per_day: DEFAULT_MAX_RUNS_PER_DAY,
            max_daily_spend_usd: None,
            allow_manual_accounts: false,
        }
    }
}

impl QuotaGatePolicy {
    pub fn normalized(mut self) -> Self {
        let d = Self::default();
        self.max_quota_age_secs = self
            .max_quota_age_secs
            .clamp(MIN_MAX_QUOTA_AGE_SECS, MAX_MAX_QUOTA_AGE_SECS);
        self.min_surplus_pct = clamp_pct_or(self.min_surplus_pct, d.min_surplus_pct);
        self.safety_margin_pct = clamp_pct_or(self.safety_margin_pct, d.safety_margin_pct);
        self.require_5h_headroom_pct =
            clamp_pct_or(self.require_5h_headroom_pct, d.require_5h_headroom_pct);
        self.max_runs_per_day = self
            .max_runs_per_day
            .clamp(MIN_MAX_RUNS_PER_DAY, MAX_MAX_RUNS_PER_DAY);
        self.max_daily_spend_usd = self
            .max_daily_spend_usd
            .filter(|v| v.is_finite() && *v >= 0.0);
        match &mut self.trigger {
            QuotaTriggerMode::ExpiringBankedReset { within_hours } => {
                *within_hours = (*within_hours).min(MAX_BANKED_RESET_WITHIN_HOURS);
            }
            QuotaTriggerMode::ExpiringApiCredit {
                min_remaining_usd, ..
            } if !min_remaining_usd.is_finite() || *min_remaining_usd < 0.0 => {
                *min_remaining_usd = 0.0;
            }
            _ => {}
        }
        self
    }
}

fn clamp_pct_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotStatus {
    #[default]
    Idle,
    Running,
    Paused,
    BlockedByGate,
    NeedsYou,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRunOutcome {
    Success,
    NeedsYou,
    SkippedByGate,
    Failed,
    TimedOut,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRunTrigger {
    Scheduled,
    CatchUp,
    Manual,
    DryRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouStatus {
    #[default]
    Pending,
    Resolved,
    Dismissed,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BotSpec {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cwd: String,
    pub prompt: String,
    pub permission_mode: BotPermissionMode,
    pub schedule: BotSchedule,
    pub gate: QuotaGatePolicy,
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    pub notify_on_success: bool,
    pub notify_on_needs_you: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Default for BotSpec {
    fn default() -> Self {
        let now = Utc::now();
        Self {
            id: String::new(),
            name: String::new(),
            description: None,
            template_id: None,
            enabled: true,
            provider: None,
            account_id: None,
            model: None,
            cwd: String::new(),
            prompt: String::new(),
            permission_mode: BotPermissionMode::ReadOnly,
            schedule: BotSchedule::default(),
            gate: QuotaGatePolicy::default(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            notify_on_success: false,
            notify_on_needs_you: true,
            created_at: now,
            updated_at: now,
        }
    }
}

impl BotSpec {
    pub fn clamped_timeout_secs(&self) -> u64 {
        self.timeout_secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS)
    }

    pub fn clamped_max_output_bytes(&self) -> usize {
        self.max_output_bytes
            .clamp(MIN_MAX_OUTPUT_BYTES, MAX_MAX_OUTPUT_BYTES)
    }

    pub fn normalized(mut self) -> Self {
        self.name = self.name.trim().to_owned();
        self.description = self
            .description
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self.template_id = self
            .template_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self.account_id = self
            .account_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self.model = self
            .model
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self.cwd = self.cwd.trim().to_owned();
        self.prompt = self.prompt.trim().to_owned();
        self.schedule = self.schedule.normalized();
        self.gate = self.gate.normalized();
        self.timeout_secs = self.clamped_timeout_secs();
        self.max_output_bytes = self.clamped_max_output_bytes();
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateDenyReason {
    QuotaDepletedOrBankedTrap,
    BelowProtectedCapacity,
    StaleQuota,
    UnknownQuota,
    #[serde(rename = "session_5h_headroom_low", alias = "session5h_headroom_low")]
    Session5hHeadroomLow,
    TriggerConditionUnmet,
    OutsideActiveHours,
    DailyRunCapReached,
    DailySpendCapReached,
    AlreadyRunning,
    InBackoff,
    BotDisabled,
    NoMatchingAccounts,
}

impl GateDenyReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::QuotaDepletedOrBankedTrap => "quota_depleted_or_banked_trap",
            Self::BelowProtectedCapacity => "below_protected_capacity",
            Self::StaleQuota => "stale_quota",
            Self::UnknownQuota => "unknown_quota",
            Self::Session5hHeadroomLow => "session_5h_headroom_low",
            Self::TriggerConditionUnmet => "trigger_condition_unmet",
            Self::OutsideActiveHours => "outside_active_hours",
            Self::DailyRunCapReached => "daily_run_cap_reached",
            Self::DailySpendCapReached => "daily_spend_cap_reached",
            Self::AlreadyRunning => "already_running",
            Self::InBackoff => "in_backoff",
            Self::BotDisabled => "bot_disabled",
            Self::NoMatchingAccounts => "no_matching_accounts",
        }
    }
}

impl fmt::Display for GateDenyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateCandidateEval {
    pub account_id: String,
    pub label: String,
    pub provider: ProviderKind,
    pub remaining_pct: Option<f64>,
    pub protected_pct: f64,
    pub safety_margin_pct: f64,
    pub surplus_pct: Option<f64>,
    pub session_5h_remaining_pct: Option<f64>,
    pub quota_age_secs: Option<i64>,
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_reason: Option<GateDenyReason>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateDecision {
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_reason: Option<GateDenyReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_provider: Option<ProviderKind>,
    #[serde(default)]
    pub candidates: Vec<GateCandidateEval>,
    pub evaluated_at: DateTime<Utc>,
}

impl GateDecision {
    pub fn deny(
        reason: GateDenyReason,
        candidates: Vec<GateCandidateEval>,
        evaluated_at: DateTime<Utc>,
    ) -> Self {
        Self {
            admitted: false,
            deny_reason: Some(reason),
            selected_account_id: None,
            selected_account_label: None,
            selected_provider: None,
            candidates,
            evaluated_at,
        }
    }

    pub fn allow(
        provider: ProviderKind,
        account_id: String,
        account_label: String,
        candidates: Vec<GateCandidateEval>,
        evaluated_at: DateTime<Utc>,
    ) -> Self {
        Self {
            admitted: true,
            deny_reason: None,
            selected_account_id: Some(account_id),
            selected_account_label: Some(account_label),
            selected_provider: Some(provider),
            candidates,
            evaluated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunResponse {
    #[serde(flatten)]
    pub gate: GateDecision,
    #[serde(default)]
    pub next_scheduled_runs: Vec<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRuntimeState {
    pub status: BotStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<BotRunOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_gate_denial: Option<GateDenyReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<String>,
    /// Durable recovery information, captured before the CLI can edit its checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_worktree_project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_worktree_gitfile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_worktree_provider: Option<ProviderKind>,
    pub runs_today: u32,
    pub spend_today_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day_bucket: Option<String>,
    pub consecutive_failures: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff_until: Option<DateTime<Utc>>,
    /// When set, a quota-denied run is held (not dropped) until this post-reset wake time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_until: Option<DateTime<Utc>>,
    /// `GateDenyReason::as_str()` of the denial that caused `deferred_until`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_reason: Option<String>,
}

impl BotRuntimeState {
    /// Rolls the daily counters over only when the local calendar day moves forward (or the stored
    /// bucket is missing/malformed). A backward wall-clock jump never re-opens a spent day.
    pub fn reset_daily_if_needed(&mut self, tz: &str, now: DateTime<Utc>) {
        let today = local_day_bucket(tz, now);
        if self
            .day_bucket
            .as_deref()
            .is_none_or(|prev| !is_valid_day_bucket(prev) || today.as_str() > prev)
        {
            self.day_bucket = Some(today);
            self.runs_today = 0;
            self.spend_today_usd = 0.0;
        }
    }

    /// Drops any held post-reset run.
    pub fn clear_deferral(&mut self) {
        self.deferred_until = None;
        self.deferred_reason = None;
    }

    pub fn to_view(&self, spec: BotSpec, pending_needs_you_count: usize) -> BotView {
        // Pausing lets the current run finish, so a paused bot can still be running.
        let status = if self.active_run_id.is_some() {
            BotStatus::Running
        } else if !spec.enabled {
            BotStatus::Paused
        } else if pending_needs_you_count > 0 && self.status != BotStatus::Error {
            BotStatus::NeedsYou
        } else {
            self.status
        };
        BotView {
            spec,
            status,
            next_run_at: self.next_run_at,
            last_run_at: self.last_run_at,
            last_outcome: self.last_outcome,
            last_error: self.last_error.clone(),
            runs_today: self.runs_today,
            spend_today_usd: self.spend_today_usd,
            consecutive_failures: self.consecutive_failures,
            backoff_until: self.backoff_until,
            pending_needs_you_count,
            last_gate_denial: self.last_gate_denial,
            deferred_until: self.deferred_until,
            deferred_reason: self.deferred_reason.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BotRunRecord {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub trigger: BotRunTrigger,
    pub outcome: BotRunOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub summary: String,
    pub output_redacted: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_redacted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    pub redactions_applied: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub est_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_you_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_decision: Option<GateDecision>,
}

impl Default for BotRunRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            bot_id: String::new(),
            bot_name: String::new(),
            trigger: BotRunTrigger::Manual,
            outcome: BotRunOutcome::Failed,
            provider: None,
            account_id: None,
            account_label: None,
            model: None,
            started_at: Utc::now(),
            finished_at: None,
            duration_ms: None,
            exit_code: None,
            summary: String::new(),
            output_redacted: String::new(),
            diff_redacted: None,
            worktree_path: None,
            worktree_branch: None,
            redactions_applied: 0,
            est_cost_usd: None,
            needs_you_id: None,
            gate_decision: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouActionStyle {
    Primary,
    #[default]
    Secondary,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouAction {
    pub id: String,
    pub label_en: String,
    pub label_ko: String,
    #[serde(default)]
    pub style: NeedsYouActionStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NeedsYouItem {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    /// Folder at dispatch time, since the bot can be edited while review is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub run_id: String,
    pub provider: ProviderKind,
    pub status: NeedsYouStatus,
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_gitfile: Option<String>,
    pub suggested_actions: Vec<NeedsYouAction>,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Default for NeedsYouItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            bot_id: String::new(),
            bot_name: String::new(),
            project: None,
            run_id: String::new(),
            provider: ProviderKind::Codex,
            status: NeedsYouStatus::Pending,
            title: String::new(),
            summary: String::new(),
            diff_preview: None,
            worktree_branch: None,
            worktree_path: None,
            expected_gitfile: None,
            suggested_actions: Vec::new(),
            created_at: Utc::now(),
            expires_at: None,
            resolved_at: None,
            resolved_action: None,
            note: None,
        }
    }
}

fn default_template_timeout_secs() -> u64 {
    600
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotTemplate {
    pub id: String,
    pub name_en: String,
    pub name_ko: String,
    pub summary_en: String,
    pub summary_ko: String,
    pub default_permission: BotPermissionMode,
    pub default_schedule: BotSchedule,
    pub default_gate: QuotaGatePolicy,
    #[serde(default = "default_template_timeout_secs")]
    pub default_timeout_secs: u64,
    pub prompt_en: String,
    pub prompt_ko: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateBotRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cwd: String,
    pub prompt: String,
    pub permission_mode: BotPermissionMode,
    pub schedule: BotSchedule,
    pub gate: QuotaGatePolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
    pub notify_on_success: bool,
    pub notify_on_needs_you: bool,
}

impl Default for CreateBotRequest {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: None,
            template_id: None,
            enabled: true,
            provider: None,
            account_id: None,
            model: None,
            cwd: String::new(),
            prompt: String::new(),
            permission_mode: BotPermissionMode::ReadOnly,
            schedule: BotSchedule::default(),
            gate: QuotaGatePolicy::default(),
            timeout_secs: None,
            max_output_bytes: None,
            notify_on_success: false,
            notify_on_needs_you: true,
        }
    }
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateBotRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub provider: Option<Option<ProviderKind>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub account_id: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub model: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<BotPermissionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<BotSchedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<QuotaGatePolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_on_success: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_on_needs_you: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotView {
    pub spec: BotSpec,
    pub status: BotStatus,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_outcome: Option<BotRunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub runs_today: u32,
    pub spend_today_usd: f64,
    pub consecutive_failures: u32,
    pub backoff_until: Option<DateTime<Utc>>,
    pub pending_needs_you_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gate_denial: Option<GateDenyReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotsListResponse {
    pub bots: Vec<BotView>,
    pub active_run_count: usize,
    pub pending_needs_you_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunNowRequest {
    pub bypass_schedule: bool,
    pub bypass_gate: bool,
    /// When the gate denies the run for quota, hold it until the next reset instead of dropping it.
    #[serde(default)]
    pub defer_until_reset: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DispatchRunOutcome {
    Started {
        run_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gate: Option<GateDecision>,
    },
    Denied {
        gate: GateDecision,
    },
    AlreadyRunning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_run_id: Option<String>,
    },
    ConcurrencyLimited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRunsResponse {
    pub bot_id: String,
    pub runs: Vec<BotRunRecord>,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeedsYouListResponse {
    pub items: Vec<NeedsYouItem>,
    pub pending_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondNeedsYouRequest {
    pub action_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RespondNeedsYouResponse {
    pub ok: bool,
    pub item: NeedsYouItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBotsFile {
    pub schema_version: u32,
    pub bots: Vec<BotSpec>,
    pub runtime: HashMap<String, BotRuntimeState>,
    pub needs_you: Vec<NeedsYouItem>,
}

impl Default for PersistedBotsFile {
    fn default() -> Self {
        Self {
            schema_version: BOTS_SCHEMA_VERSION,
            bots: Vec::new(),
            runtime: HashMap::new(),
            needs_you: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBotRunsFile {
    pub schema_version: u32,
    pub runs: Vec<BotRunRecord>,
}

impl Default for PersistedBotRunsFile {
    fn default() -> Self {
        Self {
            schema_version: BOTS_SCHEMA_VERSION,
            runs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotError {
    NotFound,
    Conflict(String),
    Validation(String),
    Internal(String),
}

impl fmt::Display for BotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("bot resource not found"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::Validation(msg) => write!(f, "validation error: {msg}"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for BotError {}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait BotHost: Send + Sync + 'static {
    fn report_login_limit(&self, _: ProviderKind, _: &str, _: Option<&str>) {}
    fn store_snapshot(&self) -> BoxFuture<'_, Arc<PersistedStore>>;
    fn refresh_account_quota<'a>(&'a self, _account_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    #[allow(dead_code)]
    fn news_snapshot(&self) -> BoxFuture<'_, NewsSnapshot>;
    fn api_credit_summaries(&self, now: DateTime<Utc>) -> BoxFuture<'_, Vec<ApiCreditAccountSummary>>;
    fn notify_bot_event(&self, provider: Option<ProviderKind>, title: &str, body: &str, action: &str);
    fn notify_needs_you(&self, item: &NeedsYouItem);

    /// Withdraws a previously surfaced "Needs You" prompt that can no longer be acted on.
    fn retract_needs_you(&self, _item_id: &str) {}

    fn local_logins(&self, store: &PersistedStore) -> super::gate::LocalLogins {
        super::gate::local_logins(store)
    }

    /// Bearer token for nocap's local API credit proxy, when one has been provisioned.
    fn api_proxy_token(&self) -> Option<String> {
        crate::api_credits::read_persisted_proxy_token()
    }
}

/// `at + delta`, pinned to the ends of chrono's range where the `+` operator would panic.
pub(crate) fn saturating_add_utc(at: DateTime<Utc>, delta: chrono::Duration) -> DateTime<Utc> {
    at.checked_add_signed(delta)
        .unwrap_or(if delta < chrono::Duration::zero() {
            DateTime::<Utc>::MIN_UTC
        } else {
            DateTime::<Utc>::MAX_UTC
        })
}

/// Returns whether `tz` is `"local"` (or empty, which normalizes to `"local"`), UTC/GMT,
/// a valid fixed numeric offset (`±HH`, `±HHMM`, `±HH:MM`, optionally prefixed by case-insensitive
/// `UTC`/`GMT`), or a supported IANA timezone name.
pub fn is_valid_timezone(tz: &str) -> bool {
    let raw = tz.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("local") {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "utc" | "gmt" | "z" | "etc/utc" | "etc/gmt"
    ) {
        return true;
    }
    if parse_fixed_offset(raw).is_some() {
        return true;
    }
    resolve_common_iana(&lower, Utc::now()).is_some()
}

/// Resolves a timezone label (`"local"`, `"utc"`, `"±HH:MM"`, `"±HHMM"`, `"±HH"`, or common IANA
/// zone names) into a `chrono::FixedOffset` at `now`, falling back to the machine's local offset.
#[optimize(speed)]
pub fn resolve_tz_offset(tz: &str, now: DateTime<Utc>) -> FixedOffset {
    let raw = tz.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("local") {
        return *now.with_timezone(&Local).offset();
    }
    if ["utc", "gmt", "z", "etc/utc", "etc/gmt"]
        .iter()
        .any(|alias| raw.eq_ignore_ascii_case(alias))
    {
        return FixedOffset::east_opt(0).expect("zero offset valid");
    }

    if let Some(offset) = parse_fixed_offset(raw) {
        return offset;
    }

    if let Some(offset) = resolve_common_iana(&raw.to_ascii_lowercase(), now) {
        return offset;
    }

    *now.with_timezone(&Local).offset()
}

/// Returns whether `now` falls inside `hours` when evaluated in timezone `tz`.
/// If `hours` is `None`, all times are active.
#[optimize(speed)]
pub fn is_within_active_hours(hours: Option<&ActiveHours>, tz: &str, now: DateTime<Utc>) -> bool {
    let Some(active) = hours else {
        return true;
    };
    let offset = resolve_tz_offset(tz, now);
    let local_hour = now.with_timezone(&offset).hour() as u8;
    active.contains_hour(local_hour)
}

/// Whether `bucket` is a well-formed `YYYY-MM-DD` day as produced by [`local_day_bucket`].
fn is_valid_day_bucket(bucket: &str) -> bool {
    bucket.len() == 10 && NaiveDate::parse_from_str(bucket, "%Y-%m-%d").is_ok()
}

/// Formats the local calendar day (`YYYY-MM-DD`) in `tz` for daily quota/run rollover tracking.
pub fn local_day_bucket(tz: &str, now: DateTime<Utc>) -> String {
    let offset = resolve_tz_offset(tz, now);
    now.with_timezone(&offset).format("%Y-%m-%d").to_string()
}

#[optimize(speed)]
fn parse_fixed_offset(raw: &str) -> Option<FixedOffset> {
    let trimmed = raw.trim();
    let stripped = match trimmed.get(..3) {
        Some(prefix)
            if prefix.eq_ignore_ascii_case("utc") || prefix.eq_ignore_ascii_case("gmt") =>
        {
            trimmed[3..].trim()
        }
        _ => trimmed,
    };

    let (sign, rest) = stripped
        .strip_prefix('+')
        .map(|r| (1i32, r))
        .or_else(|| stripped.strip_prefix('-').map(|r| (-1i32, r)))?;

    if rest.is_empty() {
        return None;
    }

    let (hours, mins): (i32, i32) = if let Some((h_str, m_str)) = rest.split_once(':') {
        if h_str.is_empty() || h_str.len() > 2 || m_str.len() != 2 {
            return None;
        }
        (h_str.parse().ok()?, m_str.parse().ok()?)
    } else if rest.len() == 4 && rest.chars().all(|c| c.is_ascii_digit()) {
        (rest[..2].parse().ok()?, rest[2..].parse().ok()?)
    } else if (rest.len() == 1 || rest.len() == 2) && rest.chars().all(|c| c.is_ascii_digit()) {
        (rest.parse().ok()?, 0)
    } else {
        return None;
    };

    if !(0..=23).contains(&hours) || !(0..=59).contains(&mins) {
        return None;
    }
    let total_secs = hours * 3600 + mins * 60;
    if sign >= 0 {
        FixedOffset::east_opt(total_secs)
    } else {
        FixedOffset::west_opt(total_secs)
    }
}

#[optimize(size)]
fn resolve_common_iana(lower: &str, now: DateTime<Utc>) -> Option<FixedOffset> {
    let hours_mins = match lower {
        // Fixed-offset Asian / Middle East / Pacific zones
        "asia/seoul" | "kst" | "asia/tokyo" | "jst" => (9, 0),
        "asia/shanghai"
        | "asia/hong_kong"
        | "asia/singapore"
        | "asia/taipei"
        | "asia/manila"
        | "australia/perth" => (8, 0),
        "asia/bangkok" | "asia/ho_chi_minh" | "asia/jakarta" => (7, 0),
        "asia/kolkata" | "asia/calcutta" | "ist" => (5, 30),
        "asia/dubai" => (4, 0),
        "pacific/honolulu" | "hst" => (-10, 0),
        "america/phoenix" => (-7, 0),
        "america/sao_paulo" => (-3, 0),

        // Explicit standard / daylight abbreviations
        "pst" => (-8, 0),
        "pdt" | "mst" => (-7, 0),
        "mdt" | "cst" => (-6, 0),
        "cdt" | "est" => (-5, 0),
        "edt" => (-4, 0),
        "cet" => (1, 0),
        "cest" => (2, 0),

        // US DST-observing zones (2nd Sunday in March 02:00 local -> 1st Sunday in November 02:00 local)
        "america/los_angeles" | "us/pacific" | "america/vancouver" => {
            if is_us_dst(now, -8) { (-7, 0) } else { (-8, 0) }
        }
        "america/denver" | "us/mountain" => {
            if is_us_dst(now, -7) { (-6, 0) } else { (-7, 0) }
        }
        "america/chicago" | "us/central" => {
            if is_us_dst(now, -6) { (-5, 0) } else { (-6, 0) }
        }
        "america/new_york" | "us/eastern" | "america/toronto" => {
            if is_us_dst(now, -5) { (-4, 0) } else { (-5, 0) }
        }

        // EU / UK DST-observing zones (last Sunday in March 01:00 UTC -> last Sunday in October 01:00 UTC)
        "europe/london" | "europe/dublin" | "europe/lisbon" => {
            if is_eu_dst(now) { (1, 0) } else { (0, 0) }
        }
        "europe/berlin"
        | "europe/paris"
        | "europe/amsterdam"
        | "europe/madrid"
        | "europe/rome"
        | "europe/zurich"
        | "europe/stockholm"
        | "europe/warsaw" => {
            if is_eu_dst(now) { (2, 0) } else { (1, 0) }
        }
        "europe/helsinki" | "europe/athens" => {
            if is_eu_dst(now) { (3, 0) } else { (2, 0) }
        }

        // Southern hemisphere (AU/NZ standard fallback + approximate DST: 1st Sun Oct -> 1st Sun Apr)
        "australia/sydney" | "australia/melbourne" => {
            if is_au_dst(now, 10) { (11, 0) } else { (10, 0) }
        }
        "pacific/auckland" => {
            if is_nz_dst(now) { (13, 0) } else { (12, 0) }
        }

        _ => return None,
    };

    let (h, m): (i32, i32) = hours_mins;
    let total_secs = h.abs() * 3600 + m * 60;
    if h >= 0 {
        FixedOffset::east_opt(total_secs)
    } else {
        FixedOffset::west_opt(total_secs)
    }
}

fn nth_sunday(year: i32, month: u32, nth: u32) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let offset = (7 - first.weekday().num_days_from_sunday()) % 7;
    let day = 1 + offset + (nth - 1) * 7;
    NaiveDate::from_ymd_opt(year, month, day)
}

fn last_sunday(year: i32, month: u32) -> Option<NaiveDate> {
    let next_month = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let last_day = next_month.pred_opt()?;
    let back = last_day.weekday().num_days_from_sunday();
    NaiveDate::from_ymd_opt(year, month, last_day.day() - back)
}

fn is_us_dst(now: DateTime<Utc>, std_offset_hours: i32) -> bool {
    let year = now.year();
    let Some(start_date) = nth_sunday(year, 3, 2) else {
        return false;
    };
    let Some(end_date) = nth_sunday(year, 11, 1) else {
        return false;
    };
    let Some(start_naive) = start_date.and_hms_opt(2, 0, 0) else {
        return false;
    };
    let Some(end_naive) = end_date.and_hms_opt(2, 0, 0) else {
        return false;
    };
    // 02:00 standard time -> UTC by subtracting std_offset_hours (which is negative)
    let start_utc = Utc.from_utc_datetime(&start_naive) - chrono::Duration::hours(std_offset_hours as i64);
    // 02:00 daylight time -> UTC by subtracting (std_offset_hours + 1)
    let end_utc = Utc.from_utc_datetime(&end_naive) - chrono::Duration::hours((std_offset_hours + 1) as i64);
    now >= start_utc && now < end_utc
}

fn is_eu_dst(now: DateTime<Utc>) -> bool {
    let year = now.year();
    let Some(start_date) = last_sunday(year, 3) else {
        return false;
    };
    let Some(end_date) = last_sunday(year, 10) else {
        return false;
    };
    let Some(start_naive) = start_date.and_hms_opt(1, 0, 0) else {
        return false;
    };
    let Some(end_naive) = end_date.and_hms_opt(1, 0, 0) else {
        return false;
    };
    let start_utc = Utc.from_utc_datetime(&start_naive);
    let end_utc = Utc.from_utc_datetime(&end_naive);
    now >= start_utc && now < end_utc
}

fn is_au_dst(now: DateTime<Utc>, std_offset_hours: i32) -> bool {
    let year = now.year();
    let Some(end_date) = nth_sunday(year, 4, 1) else {
        return false;
    };
    let Some(start_date) = nth_sunday(year, 10, 1) else {
        return false;
    };
    let Some(end_naive) = end_date.and_hms_opt(3, 0, 0) else {
        return false;
    };
    let Some(start_naive) = start_date.and_hms_opt(2, 0, 0) else {
        return false;
    };
    let end_utc = Utc.from_utc_datetime(&end_naive) - chrono::Duration::hours((std_offset_hours + 1) as i64);
    let start_utc = Utc.from_utc_datetime(&start_naive) - chrono::Duration::hours(std_offset_hours as i64);
    now < end_utc || now >= start_utc
}

fn is_nz_dst(now: DateTime<Utc>) -> bool {
    let year = now.year();
    let Some(end_date) = nth_sunday(year, 4, 1) else {
        return false;
    };
    let Some(start_date) = last_sunday(year, 9) else {
        return false;
    };
    let Some(end_naive) = end_date.and_hms_opt(3, 0, 0) else {
        return false;
    };
    let Some(start_naive) = start_date.and_hms_opt(2, 0, 0) else {
        return false;
    };
    let end_utc = Utc.from_utc_datetime(&end_naive) - chrono::Duration::hours(13);
    let start_utc = Utc.from_utc_datetime(&start_naive) - chrono::Duration::hours(12);
    now < end_utc || now >= start_utc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn defaults_match_contract() {
        assert_eq!(BOTS_SCHEMA_VERSION, 1);
        assert_eq!(MAX_RUN_HISTORY_PER_BOT, 50);
        assert_eq!(MAX_RUN_HISTORY_TOTAL, 500);
        assert_eq!(MAX_CONCURRENT_BOT_RUNS, 2);
        assert_eq!(DEFAULT_TIMEOUT_SECS, 300);
        assert_eq!(DEFAULT_MAX_OUTPUT_BYTES, 65_536);

        let sched = BotSchedule::default();
        assert_eq!(sched.schedule, BotScheduleKind::ManualOnly);
        assert_eq!(sched.timezone, "local");
        assert!(sched.catch_up_missed);
        assert!(sched.active_hours.is_none());

        let gate = QuotaGatePolicy::default();
        assert_eq!(gate.max_quota_age_secs, 900);
        assert_eq!(gate.min_surplus_pct, 15.0);
        assert_eq!(gate.safety_margin_pct, 10.0);
        assert_eq!(gate.require_5h_headroom_pct, 10.0);
        assert_eq!(gate.trigger, QuotaTriggerMode::ScheduleOnly);
        assert_eq!(gate.max_runs_per_day, 6);
        assert!(gate.max_daily_spend_usd.is_none());
        assert!(!gate.allow_manual_accounts);

        let spec = BotSpec::default();
        assert_eq!(spec.permission_mode, BotPermissionMode::ReadOnly);
        assert_eq!(spec.timeout_secs, 300);
        assert_eq!(spec.max_output_bytes, 65_536);
        assert!(spec.enabled);
        assert!(!spec.notify_on_success);
        assert!(spec.notify_on_needs_you);

        let bots_file = PersistedBotsFile::default();
        assert_eq!(bots_file.schema_version, 1);
        let runs_file = PersistedBotRunsFile::default();
        assert_eq!(runs_file.schema_version, 1);
    }

    #[test]
    fn clamping_and_normalization_bounds() {
        let mut spec = BotSpec {
            name: "  Build Watch  ".into(),
            description: Some("   ".into()),
            cwd: "  /repo ".into(),
            prompt: "  Run tests  ".into(),
            timeout_secs: 5,
            max_output_bytes: 128,
            schedule: BotSchedule {
                schedule: BotScheduleKind::Interval { every_mins: 30 },
                active_hours: Some(ActiveHours {
                    start_hour: 25,
                    end_hour: 30,
                }),
                timezone: "   ".into(),
                catch_up_missed: true,
            },
            gate: QuotaGatePolicy {
                max_quota_age_secs: 10,
                min_surplus_pct: f64::NAN,
                safety_margin_pct: 150.0,
                require_5h_headroom_pct: -5.0,
                trigger: QuotaTriggerMode::ExpiringApiCredit {
                    within_days: 3,
                    min_remaining_usd: -12.0,
                },
                max_runs_per_day: 0,
                max_daily_spend_usd: Some(-1.0),
                allow_manual_accounts: false,
            },
            ..Default::default()
        };

        spec = spec.normalized();
        assert_eq!(spec.name, "Build Watch");
        assert!(spec.description.is_none());
        assert_eq!(spec.cwd, "/repo");
        assert_eq!(spec.prompt, "Run tests");
        assert_eq!(spec.timeout_secs, MIN_TIMEOUT_SECS);
        assert_eq!(spec.max_output_bytes, MIN_MAX_OUTPUT_BYTES);
        assert_eq!(spec.schedule.timezone, "local");
        assert_eq!(
            spec.schedule.active_hours,
            Some(ActiveHours {
                start_hour: 23,
                end_hour: 23
            })
        );
        assert_eq!(spec.gate.max_quota_age_secs, MIN_MAX_QUOTA_AGE_SECS);
        assert_eq!(spec.gate.min_surplus_pct, 15.0);
        assert_eq!(spec.gate.safety_margin_pct, 100.0);
        assert_eq!(spec.gate.require_5h_headroom_pct, 0.0);
        assert_eq!(spec.gate.max_runs_per_day, MIN_MAX_RUNS_PER_DAY);
        assert!(spec.gate.max_daily_spend_usd.is_none());
        assert_eq!(
            spec.gate.trigger,
            QuotaTriggerMode::ExpiringApiCredit {
                within_days: 3,
                min_remaining_usd: 0.0
            }
        );

        spec.timeout_secs = 99_999;
        spec.max_output_bytes = 9_999_999;
        spec.gate.max_runs_per_day = 999;
        spec.gate.max_quota_age_secs = 999_999;
        let upper = spec.normalized();
        assert_eq!(upper.timeout_secs, MAX_TIMEOUT_SECS);
        assert_eq!(upper.max_output_bytes, MAX_MAX_OUTPUT_BYTES);
        assert_eq!(upper.gate.max_runs_per_day, MAX_MAX_RUNS_PER_DAY);
        assert_eq!(upper.gate.max_quota_age_secs, MAX_MAX_QUOTA_AGE_SECS);
    }

    #[test]
    fn banked_reset_lookahead_is_capped_at_ten_years() {
        const MAX: u32 = MAX_BANKED_RESET_WITHIN_HOURS;
        for (given, kept) in [(0, 0), (24, 24), (MAX, MAX), (MAX + 1, MAX), (u32::MAX, MAX)] {
            let policy = QuotaGatePolicy {
                trigger: QuotaTriggerMode::ExpiringBankedReset {
                    within_hours: given,
                },
                ..Default::default()
            };
            assert_eq!(
                policy.normalized().trigger,
                QuotaTriggerMode::ExpiringBankedReset { within_hours: kept }
            );
        }
    }

    #[test]
    fn saturating_add_utc_stops_at_the_ends_of_chronos_range() {
        let (first, last) = (DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC);
        let now = utc(2026, 12, 20, 14, 0);
        let day = chrono::Duration::days(1);
        assert_eq!(saturating_add_utc(now, day), utc(2026, 12, 21, 14, 0));
        assert_eq!(saturating_add_utc(now, -day), utc(2026, 12, 19, 14, 0));
        assert_eq!(saturating_add_utc(last, day), last);
        assert_eq!(saturating_add_utc(first, -day), first);
        assert_eq!(saturating_add_utc(now, chrono::Duration::MAX), last);
        assert_eq!(saturating_add_utc(now, chrono::Duration::MIN), first);
    }

    #[test]
    fn active_hours_standard_wraparound_and_all_day() {
        let daytime = ActiveHours {
            start_hour: 9,
            end_hour: 18,
        };
        assert!(!daytime.contains_hour(8));
        assert!(daytime.contains_hour(9));
        assert!(daytime.contains_hour(17));
        assert!(!daytime.contains_hour(18));

        let overnight = ActiveHours {
            start_hour: 22,
            end_hour: 6,
        };
        assert!(!overnight.contains_hour(21));
        assert!(overnight.contains_hour(22));
        assert!(overnight.contains_hour(23));
        assert!(overnight.contains_hour(0));
        assert!(overnight.contains_hour(5));
        assert!(!overnight.contains_hour(6));
        assert!(!overnight.contains_hour(14));

        let full_day = ActiveHours {
            start_hour: 8,
            end_hour: 8,
        };
        for h in 0..24 {
            assert!(full_day.contains_hour(h));
        }

        // 13:30 UTC == 22:30 Asia/Seoul (+09:00) -> inside 22..06 overnight window
        assert!(is_within_active_hours(
            Some(&overnight),
            "Asia/Seoul",
            utc(2026, 6, 15, 13, 30)
        ));
        // 21:30 UTC == 06:30 Asia/Seoul (+09:00) -> outside 22..06 overnight window
        assert!(!is_within_active_hours(
            Some(&overnight),
            "Asia/Seoul",
            utc(2026, 6, 15, 21, 30)
        ));
        assert!(is_within_active_hours(None, "UTC", utc(2026, 6, 15, 3, 0)));
    }

    #[test]
    fn timezone_offset_parsing_and_iana() {
        let winter = utc(2026, 1, 15, 12, 0);
        let summer = utc(2026, 7, 15, 12, 0);

        assert_eq!(resolve_tz_offset("UTC", winter).local_minus_utc(), 0);
        assert_eq!(resolve_tz_offset("gmt", winter).local_minus_utc(), 0);
        assert_eq!(resolve_tz_offset("+09:00", winter).local_minus_utc(), 9 * 3600);
        assert_eq!(resolve_tz_offset("-05:00", winter).local_minus_utc(), -5 * 3600);
        assert_eq!(
            resolve_tz_offset("+0530", winter).local_minus_utc(),
            5 * 3600 + 30 * 60
        );
        assert_eq!(
            resolve_tz_offset("UTC+9", winter).local_minus_utc(),
            9 * 3600
        );
        assert_eq!(
            resolve_tz_offset("Asia/Seoul", winter).local_minus_utc(),
            9 * 3600
        );
        assert_eq!(
            resolve_tz_offset("Asia/Kolkata", winter).local_minus_utc(),
            5 * 3600 + 30 * 60
        );
        // US DST
        assert_eq!(
            resolve_tz_offset("America/New_York", winter).local_minus_utc(),
            -5 * 3600
        );
        assert_eq!(
            resolve_tz_offset("America/New_York", summer).local_minus_utc(),
            -4 * 3600
        );
        // EU DST
        assert_eq!(
            resolve_tz_offset("Europe/Berlin", winter).local_minus_utc(),
            3600
        );
        assert_eq!(
            resolve_tz_offset("Europe/Berlin", summer).local_minus_utc(),
            2 * 3600
        );
        // Local & invalid fallback
        let expected_local = *winter.with_timezone(&Local).offset();
        assert_eq!(resolve_tz_offset("local", winter), expected_local);
        assert_eq!(resolve_tz_offset("Mars/Olympus", winter), expected_local);
        assert_eq!(resolve_tz_offset("+99:00", winter), expected_local);

        assert_eq!(
            local_day_bucket("Asia/Seoul", utc(2026, 12, 19, 16, 0)),
            "2026-12-20"
        );
    }

    #[test]
    fn serde_roundtrips_and_wire_contract() {
        let now = utc(2026, 12, 20, 8, 30);

        // Tagged enums
        let sched = BotScheduleKind::Cron {
            expr: "0 */4 * * *".into(),
        };
        let sched_json = serde_json::to_value(&sched).unwrap();
        assert_eq!(sched_json["kind"], "cron");
        assert_eq!(sched_json["expr"], "0 */4 * * *");
        assert_eq!(
            serde_json::from_value::<BotScheduleKind>(sched_json).unwrap(),
            sched
        );

        let trigger = QuotaTriggerMode::ExpiringBankedReset { within_hours: 12 };
        let trigger_json = serde_json::to_value(&trigger).unwrap();
        assert_eq!(trigger_json["kind"], "expiring_banked_reset");
        assert_eq!(trigger_json["within_hours"], 12);
        assert_eq!(
            serde_json::from_value::<QuotaTriggerMode>(trigger_json).unwrap(),
            trigger
        );

        // GateDenyReason & QuotaTriggerMode snake_case parity (including digit-adjacent tags)
        let idle5h_json = serde_json::to_value(&QuotaTriggerMode::Idle5h).unwrap();
        assert_eq!(idle5h_json["kind"], "idle_5h");
        assert_eq!(
            serde_json::from_str::<QuotaTriggerMode>(r#"{"kind":"idle_5h"}"#).unwrap(),
            QuotaTriggerMode::Idle5h
        );
        assert_eq!(
            serde_json::from_str::<QuotaTriggerMode>(r#"{"kind":"idle5h"}"#).unwrap(),
            QuotaTriggerMode::Idle5h
        );

        let deny_json = serde_json::to_string(&GateDenyReason::QuotaDepletedOrBankedTrap).unwrap();
        assert_eq!(deny_json, "\"quota_depleted_or_banked_trap\"");
        assert_eq!(
            serde_json::from_str::<GateDenyReason>(&deny_json).unwrap(),
            GateDenyReason::QuotaDepletedOrBankedTrap
        );

        let deny_5h_json = serde_json::to_string(&GateDenyReason::Session5hHeadroomLow).unwrap();
        assert_eq!(deny_5h_json, "\"session_5h_headroom_low\"");
        assert_eq!(
            deny_5h_json,
            format!("\"{}\"", GateDenyReason::Session5hHeadroomLow.as_str())
        );
        assert_eq!(
            serde_json::from_str::<GateDenyReason>("\"session_5h_headroom_low\"").unwrap(),
            GateDenyReason::Session5hHeadroomLow
        );
        assert_eq!(
            serde_json::from_str::<GateDenyReason>("\"session5h_headroom_low\"").unwrap(),
            GateDenyReason::Session5hHeadroomLow
        );

        // DryRunResponse flatten wire parity with #30 §0
        let dry = DryRunResponse {
            gate: GateDecision::allow(
                ProviderKind::Codex,
                "acc-1".into(),
                "Codex #1".into(),
                vec![GateCandidateEval {
                    account_id: "acc-1".into(),
                    label: "Codex #1".into(),
                    provider: ProviderKind::Codex,
                    remaining_pct: Some(80.0),
                    protected_pct: 20.0,
                    safety_margin_pct: 10.0,
                    surplus_pct: Some(50.0),
                    session_5h_remaining_pct: Some(75.0),
                    quota_age_secs: Some(45),
                    admitted: true,
                    deny_reason: None,
                    detail: "surplus 50.0%".into(),
                }],
                now,
            ),
            next_scheduled_runs: vec![utc(2026, 12, 20, 12, 0)],
        };
        let dry_val = serde_json::to_value(&dry).unwrap();
        assert_eq!(dry_val["admitted"], true);
        assert_eq!(dry_val["selected_account_id"], "acc-1");
        assert_eq!(dry_val["selected_provider"], "codex");
        assert_eq!(dry_val["next_scheduled_runs"].as_array().unwrap().len(), 1);
        assert_eq!(dry_val["candidates"][0]["label"], "Codex #1");
        let dry_back: DryRunResponse = serde_json::from_value(dry_val).unwrap();
        assert_eq!(dry_back, dry);

        // NeedsYouAction style + NeedsYouItem roundtrip
        let item = NeedsYouItem {
            id: "ny-1".into(),
            bot_id: "bot-1".into(),
            bot_name: "Docs Drift".into(),
            project: Some("docs".into()),
            run_id: "run-1".into(),
            provider: ProviderKind::Claude,
            status: NeedsYouStatus::Pending,
            title: "Worktree changes ready".into(),
            summary: "Updated README.md".into(),
            diff_preview: Some("+1 -1 README.md".into()),
            worktree_branch: Some("nocap/bot-1".into()),
            worktree_path: Some("/tmp/wt".into()),
            expected_gitfile: None,
            suggested_actions: vec![
                NeedsYouAction {
                    id: "merge_worktree".into(),
                    label_en: "Merge".into(),
                    label_ko: "병합".into(),
                    style: NeedsYouActionStyle::Primary,
                },
                NeedsYouAction {
                    id: "discard_worktree".into(),
                    label_en: "Discard".into(),
                    label_ko: "폐기".into(),
                    style: NeedsYouActionStyle::Danger,
                },
            ],
            created_at: now,
            expires_at: Some(now + chrono::Duration::hours(NEEDS_YOU_TTL_HOURS)),
            resolved_at: None,
            resolved_action: None,
            note: None,
        };
        let item_val = serde_json::to_value(&item).unwrap();
        assert_eq!(item_val["suggested_actions"][0]["style"], "primary");
        assert_eq!(item_val["suggested_actions"][1]["style"], "danger");
        let item_back: NeedsYouItem = serde_json::from_value(item_val).unwrap();
        assert_eq!(item_back.id, "ny-1");
        assert_eq!(item_back.project.as_deref(), Some("docs"));
        assert_eq!(item_back.suggested_actions.len(), 2);

        // UpdateBotRequest double-option semantics: omitted vs null vs value
        let patch_omit: UpdateBotRequest = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert_eq!(patch_omit.enabled, Some(false));
        assert_eq!(patch_omit.provider, None);
        assert_eq!(patch_omit.description, None);

        let patch_clear: UpdateBotRequest =
            serde_json::from_str(r#"{"provider":null,"model":null}"#).unwrap();
        assert_eq!(patch_clear.provider, Some(None));
        assert_eq!(patch_clear.model, Some(None));

        let patch_set: UpdateBotRequest =
            serde_json::from_str(r#"{"provider":"claude","model":"claude-sonnet-4-5"}"#).unwrap();
        assert_eq!(patch_set.provider, Some(Some(ProviderKind::Claude)));
        assert_eq!(patch_set.model, Some(Some("claude-sonnet-4-5".into())));

        // Persisted files roundtrip
        let persisted = PersistedBotsFile {
            schema_version: BOTS_SCHEMA_VERSION,
            bots: vec![BotSpec {
                id: "b1".into(),
                name: "Test".into(),
                cwd: "/repo".into(),
                prompt: "cargo test".into(),
                ..Default::default()
            }],
            runtime: HashMap::from([("b1".into(), BotRuntimeState::default())]),
            needs_you: vec![item],
        };
        let persisted_json = serde_json::to_string(&persisted).unwrap();
        let persisted_back: PersistedBotsFile = serde_json::from_str(&persisted_json).unwrap();
        assert_eq!(persisted_back.schema_version, BOTS_SCHEMA_VERSION);
        assert_eq!(persisted_back.bots.len(), 1);
        assert_eq!(persisted_back.needs_you.len(), 1);
        assert!(persisted_back.runtime["b1"].active_worktree_path.is_none());
        let active = BotRuntimeState {
            active_worktree_path: Some("/repo/.nocap-worktrees/fixture".into()),
            active_worktree_gitfile: Some("gitdir: private".into()),
            active_worktree_provider: Some(ProviderKind::Claude),
            ..Default::default()
        };
        let saved = serde_json::to_value(&active).unwrap();
        assert_eq!(saved["active_worktree_provider"], "claude");
        let view = serde_json::to_value(active.to_view(BotSpec::default(), 0)).unwrap();
        assert!(view.get("active_worktree_gitfile").is_none());
    }

    #[test]
    fn runtime_state_daily_rollover_and_view_status() {
        let mut rt = BotRuntimeState {
            status: BotStatus::Idle,
            runs_today: 4,
            spend_today_usd: 1.25,
            day_bucket: Some("2026-12-19".into()),
            ..Default::default()
        };
        // Still 2026-12-19 in UTC
        rt.reset_daily_if_needed("UTC", utc(2026, 12, 19, 23, 59));
        assert_eq!(rt.runs_today, 4);
        assert_eq!(rt.spend_today_usd, 1.25);

        // Rolls over at midnight UTC
        rt.reset_daily_if_needed("UTC", utc(2026, 12, 20, 0, 0));
        assert_eq!(rt.runs_today, 0);
        assert_eq!(rt.spend_today_usd, 0.0);
        assert_eq!(rt.day_bucket.as_deref(), Some("2026-12-20"));

        let mut spec = BotSpec {
            id: "b1".into(),
            enabled: true,
            ..Default::default()
        };
        let view_ny = rt.to_view(spec.clone(), 2);
        assert_eq!(view_ny.status, BotStatus::NeedsYou);
        assert_eq!(view_ny.pending_needs_you_count, 2);

        spec.enabled = false;
        let view_paused = rt.to_view(spec.clone(), 2);
        assert_eq!(view_paused.status, BotStatus::Paused);

        // Paused mid-run: still running until the run ends.
        rt.active_run_id = Some("run-1".into());
        assert_eq!(rt.to_view(spec, 0).status, BotStatus::Running);
    }

    #[test]
    fn timezone_validation_accepts_known_and_case_insensitive_offsets_and_rejects_unknown() {
        let sample_ts = utc(2026, 6, 15, 12, 0);
        for valid in [
            "",
            "   ",
            "local",
            "LOCAL",
            "UTC",
            "utc",
            "gmt",
            "Etc/UTC",
            "+09:00",
            "-05:00",
            "Utc+05:30",
            "Gmt-4",
            "Asia/Seoul",
            "America/New_York",
            "Europe/Berlin",
        ] {
            assert!(
                is_valid_timezone(valid),
                "expected timezone '{valid}' to be valid"
            );
        }
        assert_eq!(
            resolve_tz_offset("Utc+05:30", sample_ts).local_minus_utc(),
            5 * 3600 + 30 * 60
        );
        assert_eq!(
            resolve_tz_offset("Gmt-4", sample_ts).local_minus_utc(),
            -4 * 3600
        );

        for invalid in [
            "+99:00",
            "UTC+25:00",
            "Mars/Olympus",
            "America/NewYork",
            "NotATimezone",
        ] {
            assert!(
                !is_valid_timezone(invalid),
                "expected timezone '{invalid}' to be rejected"
            );
        }
    }
}
