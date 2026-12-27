use chrono::{DateTime, Datelike, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind { Antigravity, Codex, Claude }

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self { Self::Antigravity => "antigravity", Self::Codex => "codex", Self::Claude => "claude" }
    }
    pub fn display_name(&self) -> &'static str {
        match self { Self::Antigravity => "Antigravity", Self::Codex => "OpenAI Codex", Self::Claude => "Claude" }
    }
    pub fn default_native_app(&self) -> &'static str {
        match self { Self::Antigravity => "Antigravity App (Gemini / Claude)", Self::Codex => "Codex App / CLI", Self::Claude => "Claude Code / Web" }
    }
    pub fn default_task_tags(&self) -> Vec<String> {
        let tags: &[&str] = match self { Self::Antigravity => &["coding", "agent"], Self::Codex => &["coding", "refactoring"], Self::Claude => &["reasoning", "writing", "coding"] };
        tags.iter().map(|s| (*s).to_owned()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountSource { LocalAuto, OAuth, Manual }

fn fmt_redacted_opt(opt: &Option<String>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match opt {
        Some(_) => f.write_str("Some(<redacted>)"),
        None => f.write_str("None"),
    }
}

#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountCredentials {
    pub access_token: Option<String>, pub refresh_token: Option<String>, pub id_token: Option<String>,
    pub external_account_id: Option<String>, pub expires_at: Option<i64>, pub project_id: Option<String>,
}

impl std::fmt::Debug for AccountCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountCredentials")
            .field_with("access_token", |f| fmt_redacted_opt(&self.access_token, f))
            .field_with("refresh_token", |f| fmt_redacted_opt(&self.refresh_token, f))
            .field_with("id_token", |f| fmt_redacted_opt(&self.id_token, f))
            .field("external_account_id", &self.external_account_id)
            .field("expires_at", &self.expires_at)
            .field("project_id", &self.project_id)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BankedResetCredit {
    pub id: String, pub label: String, pub expires_at: Option<DateTime<Utc>>, pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub grant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub usable_now: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub use_requires_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub effective_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cutoff_by_subscription: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub survival_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub clears: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Session5hMode { WeeklyOnly, Capped, Unknown }

impl Session5hMode {
    pub fn as_str(self) -> &'static str {
        match self { Self::WeeklyOnly => "weekly_only", Self::Capped => "capped", Self::Unknown => "unknown" }
    }
}

pub(crate) fn is_rate_limit_error(e: &str) -> bool { let l = e.to_ascii_lowercase(); l.contains("429") || l.contains("too many requests") || l.contains("rate limit") }

/// The saved login no longer works, as opposed to a busy or unreachable server.
pub(crate) fn is_auth_error(error: &str) -> bool {
    if is_rate_limit_error(error) { return false; }
    let lower = error.to_ascii_lowercase();
    !lower.contains("http 5")
        && !["시간이 초과", "연결할 수 없습니다", "timed out", "timeout", "connection refused", "dns error"].iter().any(|s| lower.contains(s))
        && ["401", "403", "토큰", "refresh", "unauthorized"].iter().any(|s| lower.contains(s))
}

/// Only explicit sign-in failures warrant asking the user to reconnect.
pub(crate) fn login_rejected(error: &str) -> bool {
    if is_rate_limit_error(error) { return false; }
    let lower = error.to_ascii_lowercase();
    !["http 5", "시간이 초과", "연결할 수 없습니다", "timed out", "timeout", "connection refused", "dns error", "토큰 갱신을 보류"]
        .iter().any(|s| lower.contains(s))
        && ["http 401", "토큰 갱신 거부 (http 400", "재로그인", "oauth 토큰이 없습니다", "claude api http 403"]
            .iter().any(|s| lower.contains(s))
}

#[inline]
#[optimize(speed)]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

pub fn is_scoped_secondary_window(w: &QuotaWindow) -> bool {
    let (id, l) = (w.id.as_str(), w.label.as_str());
    ["spark", "fable", "sonnet", "opus", "haiku", "cowork"].iter().any(|k| contains_ignore_ascii_case(id, k) || contains_ignore_ascii_case(l, k))
        || contains_ignore_ascii_case(id, "overage_included") || contains_ignore_ascii_case(id, "oauth_apps") || contains_ignore_ascii_case(l, "oauth apps")
}

pub(crate) fn has_5h_shape(w: &QuotaWindow) -> bool {
    w.id.eq_ignore_ascii_case("five_hour")
        || w.window_seconds.is_some_and(|s| s <= 21_600)
        || contains_ignore_ascii_case(&w.label, "5h") || contains_ignore_ascii_case(&w.label, "session")
}

pub(crate) fn has_weekly_shape(w: &QuotaWindow) -> bool {
    w.id.eq_ignore_ascii_case("seven_day")
        || w.window_seconds.is_some_and(|s| s >= 86_400)
        || contains_ignore_ascii_case(&w.label, "weekly") || contains_ignore_ascii_case(&w.label, "7d")
}

pub fn is_primary_5h_window(w: &QuotaWindow) -> bool { has_5h_shape(w) && !is_scoped_secondary_window(w) }

pub fn is_provider_5h_window(w: &QuotaWindow) -> bool { is_primary_5h_window(w) && w.id != "manual-session" }

pub fn is_aggregate_weekly_window(w: &QuotaWindow) -> bool {
    has_weekly_shape(w) && !has_5h_shape(w) && !is_scoped_secondary_window(w)
}

pub(crate) fn window_cadence_rank(w: &QuotaWindow) -> u8 {
    match w.window_seconds {
        Some(s) if s <= 21_600 => 0,
        Some(s) if s >= 86_400 => 2,
        Some(_) => 1,
        None if has_5h_shape(w) => 0,
        None if has_weekly_shape(w) => 2,
        None => 3,
    }
}

fn prefixed_group_idx(id: &str, prefix: &str, require_second_num: bool) -> Option<usize> {
    let rest = id.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &id[prefix.len()..])?;
    let (first, after) = rest.split_once('-')?;
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) { return None; }
    if require_second_num && !after.split_once('-').is_some_and(|(b, _)| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    first.parse().ok()
}

fn strip_trailing_cadence(s: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "(5h)", "(7d)", "(5-hour)", "(7-day)", "(5 hour)", "(7 day)", "(session)", "(weekly)",
        "five_hour", "seven_day", "5-hour", "7-day", "5_hour", "7_day", "5 hour", "7 day", "session", "weekly", "5h", "7d",
    ];
    let is_sep = |c: char| c.is_whitespace() || matches!(c, '-' | '_' | ':' | '/' | '·');
    let mut cur = s.trim_matches(is_sep);
    while let Some(&suf) = SUFFIXES.iter().find(|&&suf| {
        cur.len() >= suf.len() && cur.as_bytes()[cur.len() - suf.len()..].eq_ignore_ascii_case(suf.as_bytes()) && {
            let p = &cur[..cur.len() - suf.len()];
            p.is_empty() || suf.starts_with('(') || p.chars().next_back().is_some_and(|c| is_sep(c) || c == ')')
        }
    }) {
        cur = cur[..cur.len() - suf.len()].trim_end_matches(is_sep);
    }
    cur
}

fn strip_leading_id_cadence(id: &str) -> &str {
    ["five_hour_", "seven_day_", "five-hour-", "seven-day-", "session_", "weekly_", "session-", "weekly-"]
        .into_iter().find_map(|p| (id.len() >= p.len() && id.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())).then(|| &id[p.len()..]))
        .unwrap_or(id)
}

/// Orders quota windows for display so primary `Session (5h)` always precedes primary `Weekly (7d)`,
/// while scoped/secondary families remain after primary windows in their first-seen family order
/// with `5h`/session before `7d`/weekly within each family.
pub fn sort_windows_for_display(windows: &mut [QuotaWindow]) {
    if windows.len() <= 1 { return; }
    let mut families: Vec<String> = Vec::new();
    windows.sort_by_cached_key(|w| {
        let cadence = window_cadence_rank(w);
        if w.id.eq_ignore_ascii_case("claude-extra-usage") || contains_ignore_ascii_case(&w.label, "extra usage") {
            return (2u8, 0usize, cadence);
        }
        let agy_gi = prefixed_group_idx(&w.id, "agy-", true);
        let pool = ag_pool(w);
        let secondary = is_scoped_secondary_window(w) || pool == Some("Claude")
            || contains_ignore_ascii_case(&w.id, "codex-add-")
            || contains_ignore_ascii_case(&w.id, "gpt-oss") || contains_ignore_ascii_case(&w.label, "gpt-oss")
            || (agy_gi.is_some_and(|gi| gi > 0) && pool != Some("Gemini"));
        if !secondary && (is_primary_5h_window(w) || is_aggregate_weekly_window(w)) {
            return (0, 0, cadence);
        }
        let stripped = strip_trailing_cadence(&w.label);
        let fam = if let Some(gi) = agy_gi { format!("agy:{gi}") }
            else if let Some(i) = prefixed_group_idx(&w.id, "codex-add-", false) { format!("codex-add:{i}") }
            else if !stripped.is_empty() { format!("lbl:{}", stripped.to_ascii_lowercase()) }
            else { format!("id:{}", strip_trailing_cadence(strip_leading_id_cadence(&w.id)).to_ascii_lowercase()) };
        let fi = families.iter().position(|f| f == &fam).unwrap_or_else(|| { families.push(fam); families.len() - 1 });
        (1, fi, cadence)
    });
}

pub fn claude_plan_is_explicit_ultra(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    [plan, billing_plan].into_iter().flatten().any(|s| s.to_ascii_lowercase().contains("ultra"))
}

pub const KRW_PER_USD: f64 = 1450.0;
pub fn is_krw_currency(currency: Option<&str>) -> bool { currency.map(str::trim).is_some_and(|c| c.eq_ignore_ascii_case("krw") || c == "₩") }
pub fn billing_monthly_cost_usd(monthly_cost: Option<f64>, currency: Option<&str>) -> Option<f64> {
    monthly_cost.map(|c| if is_krw_currency(currency) { c / KRW_PER_USD } else { c })
}

pub fn claude_plan_is_200_tier(plan: Option<&str>, billing_plan: Option<&str>, monthly_cost_usd: Option<f64>) -> bool {
    claude_plan_is_explicit_ultra(plan, billing_plan)
        || monthly_cost_usd.is_some_and(|c| c >= 190.0)
        || [plan, billing_plan].into_iter().flatten().any(|s| { let low = s.to_ascii_lowercase().replace('×', "x"); low.contains("20x") || low.contains("200") })
}

/// OpenAI's own code for the $100 Pro plan. The Codex CLI names `prolite` "Pro 100", `pro` "Pro 200" and `promax` "Pro 500".
pub fn codex_plan_is_pro_100(plan: &str) -> bool {
    let low: String = plan.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    !low.contains("business") && low.contains("prolite")
}

fn codex_plan_is_weekly_only_tier(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    [plan, billing_plan].into_iter().flatten().any(|s| {
        let low = s.trim().to_ascii_lowercase();
        !low.is_empty() && !low.contains("plus")
            && (["promax", "pro max", "pro_max", "500", "200", "codex pro"].iter().any(|k| low.contains(k))
                || codex_plan_is_pro_100(&low) || low == "pro" || low.starts_with("pro ") || low.ends_with(" pro"))
    })
}

fn claude_plan_is_known_5h_capped(plan: Option<&str>, billing_plan: Option<&str>) -> bool {
    !claude_plan_is_explicit_ultra(plan, billing_plan) && [plan, billing_plan].into_iter().flatten().any(|s| {
        let low = s.trim().to_ascii_lowercase().replace('×', "x");
        !low.is_empty() && !low.contains("20x") && !low.contains("200")
            && (["pro", "5x", "100", "team", "enterprise"].iter().any(|k| low.contains(k)) || low == "max")
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub id: String, pub label: String, pub remaining_percent: Option<f64>, pub used_percent: Option<f64>,
    pub window_seconds: Option<u64>, pub resets_at: Option<DateTime<Utc>>, pub extra_note: Option<String>,
}

impl QuotaWindow {
    pub fn is_elapsed_at(&self, now: DateTime<Utc>) -> bool {
        self.resets_at.is_some_and(|r| r <= now)
    }

    /// An elapsed window has refilled even if the last sync still shows its old percentage.
    pub fn effective_remaining_pct_at(&self, now: DateTime<Utc>) -> Option<f64> {
        if self.is_elapsed_at(now) { return Some(100.0); }
        self.raw_remaining_pct()
    }

    pub(crate) fn raw_remaining_pct(&self) -> Option<f64> {
        self.remaining_percent.filter(|p| p.is_finite())
            .or_else(|| self.used_percent.filter(|p| p.is_finite()).map(|p| 100.0 - p))
            .map(|p| p.clamp(0.0, 100.0))
    }
}

pub(crate) fn is_antigravity_3p(name: &str) -> bool {
    ["claude", "3p", "opus", "sonnet", "haiku", "fable"].iter().any(|tag| contains_ignore_ascii_case(name, tag))
}

/// Antigravity meters Gemini and third-party (Claude) models in independent pools.
pub(crate) fn ag_pool(w: &QuotaWindow) -> Option<&'static str> {
    if contains_ignore_ascii_case(&w.id, "gemini") || contains_ignore_ascii_case(&w.label, "gemini") {
        Some("Gemini")
    } else if is_antigravity_3p(&w.id) || is_antigravity_3p(&w.label) {
        Some("Claude")
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyTokenBucket { pub date: String, pub tokens: u64 }

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UsageProfileStats {
    pub current_window_tokens: Option<u64>, pub last_7d_tokens: Option<u64>,
    pub peak_daily_tokens: Option<u64>, pub calibrated_weekly_capacity: Option<u64>,
    pub daily_tokens_7d: Vec<DailyTokenBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BillingInfo {
    pub renewal_day: Option<u8>, pub next_renewal_date: Option<String>, pub monthly_cost: Option<f64>,
    pub currency: Option<String>, pub plan_name: Option<String>, pub custom_weekly_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub subscription_ends_at: Option<DateTime<Utc>>,
    pub auto_renew: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")] pub manual_auto_renew: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub renewal_source: Option<String>,
    pub extra_credits_is_prepaid: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub manual_promo_credits_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub manual_promo_credits_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub country: Option<String>,
}

impl Default for BillingInfo {
    fn default() -> Self {
        Self {
            renewal_day: None, next_renewal_date: None, monthly_cost: None, currency: None, plan_name: None,
            custom_weekly_tokens: None, subscription_ends_at: None, auto_renew: true, manual_auto_renew: false, renewal_source: None, extra_credits_is_prepaid: false,
            manual_promo_credits_usd: None, manual_promo_credits_expires_at: None, country: None,
        }
    }
}

impl BillingInfo {
    pub(crate) fn stored_renewal_date(&self) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(self.next_renewal_date.as_deref()?.trim(), "%Y-%m-%d").ok()
    }

    pub(crate) fn next_renewal_from_day(&self, today: NaiveDate) -> Option<NaiveDate> {
        let day = self.renewal_day?.clamp(1, 31) as u32;
        let in_month = |date: NaiveDate| (1..=day).rev().find_map(|d| date.with_day(d));
        let candidate = in_month(today)?;
        if candidate >= today { Some(candidate) } else { in_month(today.checked_add_months(chrono::Months::new(1))?) }
    }

    pub(crate) fn pin_manual_end_date(&mut self, today: NaiveDate) -> bool {
        if self.auto_renew || self.next_renewal_date.is_some()
            || !(self.manual_auto_renew || self.renewal_source.as_deref() == Some("manual")) { return false; }
        let Some(end) = self.next_renewal_from_day(today) else { return false };
        self.next_renewal_date = Some(end.to_string());
        true
    }

    pub fn apply_edit(&mut self, auto_renew: Option<bool>, billing: Option<Self>) {
        self.apply_edit_at(auto_renew, billing, Local::now().date_naive());
    }

    pub(crate) fn apply_edit_at(&mut self, auto_renew: Option<bool>, billing: Option<Self>, today: NaiveDate) {
        let saved_date = self.next_renewal_date.clone();
        if let Some(mut b) = billing {
            let date_changed = b.renewal_day != self.renewal_day || b.next_renewal_date != self.next_renewal_date;
            // A saved date hides the day, so a date that only came from the old day must not outlive a new one.
            if b.renewal_day.is_some() && b.renewal_day != self.renewal_day && b.next_renewal_date == self.next_renewal_date
                && self.stored_renewal_date().is_some_and(|d| self.next_renewal_from_day(today) == Some(d))
            {
                b.next_renewal_date = None;
            }
            // An open editor may still hold the renewal choice from before the last sync.
            b.auto_renew = self.auto_renew;
            b.manual_auto_renew = self.manual_auto_renew;
            if b.renewal_day.is_none() && b.next_renewal_date.is_none() {
                b.renewal_source = None;
            } else if b.renewal_source.is_none() {
                b.renewal_source = if date_changed { Some("manual".into()) } else { self.renewal_source.clone() };
            }
            *self = b;
        }
        if let Some(value) = auto_renew && value != self.auto_renew {
            // A past date typed in this edit is the real end; only an untouched one is outdated.
            if !value && self.renewal_day.is_some() && self.next_renewal_date == saved_date
                && self.stored_renewal_date().is_some_and(|d| d < today)
            {
                self.next_renewal_date = None;
            }
            self.auto_renew = value;
            self.manual_auto_renew = true;
        }
        self.pin_manual_end_date(today);
    }

    pub fn reset_renewal(&mut self) {
        self.subscription_ends_at = None;
        self.renewal_day = None;
        self.next_renewal_date = None;
        self.renewal_source = None;
        self.manual_auto_renew = false;
    }

    pub fn sync_auto_renew(&mut self, value: bool, force: bool) {
        if force { self.manual_auto_renew = false; }
        if !self.manual_auto_renew { self.auto_renew = value; }
    }
}

fn default_menu_bar_mode() -> String { "overall".into() }
fn default_sync_interval_mins() -> u32 { 10 }
fn is_default_auto_redeem_banked(v: &AutoRedeemBankedSettings) -> bool { *v == AutoRedeemBankedSettings::default() }
fn is_default_auto_failover(v: &AutoFailoverSettings) -> bool { *v == AutoFailoverSettings::default() }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoStart5hSettings {
    pub enabled: bool, pub active_start_hour: u8, pub active_end_hour: u8,
    pub claude: bool, pub antigravity: bool, pub codex: bool,
}

impl Default for AutoStart5hSettings {
    fn default() -> Self { Self { enabled: true, active_start_hour: 7, active_end_hour: 22, claude: true, antigravity: true, codex: true } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoRedeemBankedSettings { pub enabled: bool, pub lead_minutes: u32, pub claude: bool, pub codex: bool }

impl AutoRedeemBankedSettings {
    pub fn normalized_lead_minutes(&self) -> u32 { self.lead_minutes.clamp(1, 30) }
    pub fn provider_enabled(&self, provider: ProviderKind) -> bool {
        self.enabled && match provider { ProviderKind::Claude => self.claude, ProviderKind::Codex => self.codex, ProviderKind::Antigravity => false }
    }
}

impl Default for AutoRedeemBankedSettings {
    fn default() -> Self { Self { enabled: true, lead_minutes: 3, claude: true, codex: true } }
}

pub const SWITCH_THRESHOLDS: [u8; 5] = [0, 1, 3, 5, 10];
pub const DEFAULT_SWITCH_THRESHOLD: u8 = 1;

fn saved_threshold<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_f64().map_or(DEFAULT_SWITCH_THRESHOLD, |n| {
        SWITCH_THRESHOLDS.into_iter().rev().find(|&v| f64::from(v) <= n).unwrap_or(0)
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoFailoverSettings {
    pub enabled: bool,
    pub codex: bool,
    pub claude: bool,
    pub antigravity: bool,
    #[serde(deserialize_with = "saved_threshold")]
    pub threshold_percent: u8,
}

impl Default for AutoFailoverSettings {
    fn default() -> Self {
        Self { enabled: false, codex: false, claude: false, antigravity: false, threshold_percent: DEFAULT_SWITCH_THRESHOLD }
    }
}

fn saved_settings<'de, D: serde::Deserializer<'de>>(d: D) -> Result<AutoFailoverSettings, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

fn saved_audit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<VecDeque<AccountSwitchAuditRecord>, D::Error> {
    let rows = serde_json::Value::deserialize(d)?;
    Ok(rows.as_array().into_iter().flatten().rev().filter_map(|row| serde_json::from_value(row.clone()).ok())
        .take(MAX_SWITCH_AUDIT_RECORDS).collect::<Vec<_>>().into_iter().rev().collect())
}

#[derive(Deserialize, Default)]
pub struct AutoFailoverPatch {
    pub enabled: Option<bool>,
    pub codex: Option<bool>,
    pub claude: Option<bool>,
    pub antigravity: Option<bool>,
    #[serde(default, deserialize_with = "requested_threshold")] pub threshold_percent: Option<u8>,
}

fn requested_threshold<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    let n = u8::deserialize(d)?;
    SWITCH_THRESHOLDS.contains(&n).then_some(Some(n)).ok_or_else(|| serde::de::Error::custom("threshold_percent"))
}

impl AutoFailoverSettings {
    pub fn provider_enabled(&self, provider: ProviderKind) -> bool {
        self.enabled && match provider {
            ProviderKind::Codex => self.codex,
            ProviderKind::Claude => self.claude,
            ProviderKind::Antigravity => self.antigravity,
        }
    }
    pub fn any_provider_enabled(&self) -> bool {
        self.enabled && (self.codex || self.claude || self.antigravity)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TelegramSettings {
    pub enabled: bool, pub bot_token: Option<String>, pub bot_username: Option<String>,
    pub chat_id: Option<i64>, pub chat_label: Option<String>,
    pub notify_alerts: bool, pub notify_sessions: bool, pub allow_remote_commands: bool,
}

impl std::fmt::Debug for TelegramSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramSettings")
            .field("enabled", &self.enabled)
            .field_with("bot_token", |f| fmt_redacted_opt(&self.bot_token, f))
            .field("bot_username", &self.bot_username)
            .field("chat_id", &self.chat_id)
            .field("chat_label", &self.chat_label)
            .field("notify_alerts", &self.notify_alerts)
            .field("notify_sessions", &self.notify_sessions)
            .field("allow_remote_commands", &self.allow_remote_commands)
            .finish()
    }
}

impl Default for TelegramSettings {
    fn default() -> Self {
        Self { enabled: false, bot_token: None, bot_username: None, chat_id: None, chat_label: None, notify_alerts: true, notify_sessions: true, allow_remote_commands: true }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicTelegramStatus {
    pub enabled: bool, pub connected: bool, pub pairing: bool, #[serde(default)] pub pairing_expired: bool, pub bot_username: Option<String>,
    pub deep_link: Option<String>, pub chat_label: Option<String>, pub chat_id_masked: Option<String>,
    pub notify_alerts: bool, pub notify_sessions: bool, pub allow_remote_commands: bool, pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub enabled: bool, pub banked_expiry_24h: bool, pub renewal_d3: bool, pub codex_reset_signal: bool,
    pub priority_change: bool, pub service_outage: bool, pub session_recovery: bool, pub session_done: bool,
    pub reset_countdown_enabled: bool, pub reset_countdown_minutes: Vec<u32>,
    pub unused_quota_warning: bool, pub perk_credit_expiry: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true, banked_expiry_24h: true, renewal_d3: true, codex_reset_signal: true, priority_change: true,
            service_outage: true, session_recovery: true, session_done: true, reset_countdown_enabled: true,
            reset_countdown_minutes: vec![60, 30, 15, 5, 1, 0], unused_quota_warning: true, perk_credit_expiry: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String, pub provider: ProviderKind, pub source: AccountSource, pub label: String,
    pub email: Option<String>, pub plan: Option<String>, pub native_app_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub preferred_browser: Option<String>,
    #[serde(default)] pub task_tags: Vec<String>,
    #[serde(default)] pub billing: BillingInfo,
    #[serde(default)] pub manual_banked_resets: Vec<BankedResetCredit>,
    #[serde(default)] pub api_banked_resets: Vec<BankedResetCredit>,
    #[serde(default)] pub windows: Vec<QuotaWindow>,
    #[serde(default)] pub extra_credits_balance: Option<f64>,
    #[serde(default)] pub profile_stats: Option<UsageProfileStats>,
    pub last_synced_at: Option<DateTime<Utc>>, pub last_error: Option<String>, pub enabled: bool,
    #[serde(default)] pub credentials: Option<AccountCredentials>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub claimed_perks: Vec<String>,
}

impl AccountRecord {
    pub fn session_5h_mode(&self) -> Session5hMode {
        if self.windows.iter().any(is_provider_5h_window) { return Session5hMode::Capped; }
        let has_weekly = self.windows.iter().any(is_aggregate_weekly_window);
        let (plan, bp) = (self.plan.as_deref(), self.billing.plan_name.as_deref());
        let (manual, has_5h) = (self.source == AccountSource::Manual, self.windows.iter().any(is_primary_5h_window));
        match self.provider {
            ProviderKind::Claude => {
                if claude_plan_is_explicit_ultra(plan, bp) { Session5hMode::WeeklyOnly }
                else if (manual && has_5h) || claude_plan_is_known_5h_capped(plan, bp) { Session5hMode::Capped }
                else if claude_plan_is_200_tier(plan, bp, billing_monthly_cost_usd(self.billing.monthly_cost, self.billing.currency.as_deref()))
                    && has_weekly && self.last_error.is_none() { Session5hMode::WeeklyOnly }
                else { Session5hMode::Unknown }
            }
            ProviderKind::Codex => {
                if manual && has_5h { Session5hMode::Capped }
                else if manual { if has_weekly && codex_plan_is_weekly_only_tier(plan, bp) { Session5hMode::WeeklyOnly } else { Session5hMode::Unknown } }
                else if has_weekly && self.last_error.is_none() { Session5hMode::WeeklyOnly }
                else { Session5hMode::Unknown }
            }
            ProviderKind::Antigravity => if has_5h || has_weekly { Session5hMode::Capped } else { Session5hMode::Unknown },
        }
    }
    pub fn is_weekly_only(&self) -> bool { self.session_5h_mode() == Session5hMode::WeeklyOnly }
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnPace {
    pub avg_daily_tokens: u64, pub required_daily_tokens: u64, pub projected_waste_tokens: u64,
    pub projected_days_to_empty: Option<f64>, pub status: String, pub daily_history: Vec<DailyTokenBucket>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnPlan {
    pub deadline_at: Option<DateTime<Utc>>, pub deadline_kind: Option<String>, pub must_burn_usd: f64,
    pub must_burn_tokens: u64, pub firm_usd: f64, pub conditional_usd: f64,
    pub banked_included: usize, pub pressure_usd_per_day: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TokenEstimate {
    pub tier_label: String, pub effective_monthly_usd: f64, pub price_inferred: bool,
    pub weekly_capacity_tokens: u64, pub remaining_weekly_tokens: Option<u64>,
    pub banked_reset_tokens: u64, pub total_available_tokens: Option<u64>,
    pub remaining_weekly_value_usd: Option<f64>, pub banked_reset_value_usd: f64,
    pub total_available_value_usd: Option<f64>, pub expiring_banked_7d_count: usize,
    pub expiring_banked_7d_tokens: u64, pub expiring_banked_7d_value_usd: f64,
    pub daily_burn_target_usd: Option<f64>, pub actual_7d_tokens: Option<u64>,
    pub estimation_source: String, pub burn_pace: Option<BurnPace>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub burn_plan: Option<BurnPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubscriptionPerk {
    pub id: String, pub category: String, pub title: String, pub summary: String, pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub availability_note: Option<String>,
    pub claim_cadence: String, pub requires_claim: bool, pub claimed: bool,
    pub resets_monthly: bool, pub family_shareable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub setup_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub action_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub estimated_monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct AccountPerksSummary {
    pub tier_key: String, pub tier_ambiguous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tier_hint: Option<String>,
    pub effective_country: String, pub country_source: String, pub catalog_updated: String,
    pub available_count: usize, pub caveat_count: usize, pub unavailable_count: usize,
    pub unclaimed_action_count: usize, pub monthly_api_credit_usd: f64, pub expiring_monthly_credit_usd: f64,
    #[serde(default)] pub items: Vec<SubscriptionPerk>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApiCreditVaultMeta {
    pub has_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub key_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub verified_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cycle_key: Option<String>,
    #[serde(default)] pub spent_usd: f64,
    #[serde(default)] pub request_count: u64,
    #[serde(default)] pub input_tokens: u64,
    #[serde(default)] pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub exhausted_cycle_key: Option<String>,
    #[serde(default)] pub exhausted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub verified_models: Vec<String>,
    #[serde(default)] pub has_admin_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub admin_key_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_spent_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_remaining_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_total_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_cycle_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_balance_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_synced_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_sync_error: Option<String>,
    #[serde(default)] pub live_baseline_local_spent_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_first_admin_spent_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_latest_admin_spent_usd: Option<f64>,
    // Order overlapping reads without extending the web balance's six-hour lifetime.
    #[serde(skip)] pub last_admin_read: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiCreditAccountSummary {
    pub account_id: String, pub provider: ProviderKind, pub has_key: bool, pub has_admin_key: bool,
    pub is_active_api_credit: bool, pub monthly_allowance_usd: f64, pub spent_usd: f64, pub remaining_usd: f64,
    pub balance_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_synced_at: Option<DateTime<Utc>>,
    pub resets_monthly: bool, pub next_expiry_iso: Option<String>, pub days_until_expiry: Option<i64>,
    pub exhausted: bool, pub over_allowance: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub verified_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicAccount {
    pub id: String, pub provider: ProviderKind, pub provider_name: String, pub source: AccountSource,
    pub label: String, pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub external_account_id: Option<String>,
    pub plan: Option<String>, pub native_app_note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub preferred_browser: Option<String>,
    pub task_tags: Vec<String>, pub billing: BillingInfo,
    pub next_renewal_iso: Option<String>, pub renewal_days_left: Option<i64>,
    pub banked_resets: Vec<BankedResetCredit>, pub earliest_banked_expiry_hours: Option<f64>,
    pub windows: Vec<QuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub session_5h_mode: Option<Session5hMode>,
    pub extra_credits_balance: Option<f64>, pub token_estimate: TokenEstimate,
    #[serde(default)] pub perks: AccountPerksSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub api_credit_vault: Option<ApiCreditVaultMeta>,
    pub last_synced_at: Option<DateTime<Utc>>, pub last_error: Option<String>,
    pub has_credentials: bool, pub is_active_local: bool,
    #[serde(default)] pub is_active_api_credit: bool,
    pub enabled: bool, pub burn_score: f64, pub burn_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledBrowser { pub id: String, pub name: String, pub installed: bool }

#[derive(Debug, Clone, Serialize)]
pub struct TimelineEvent {
    pub id: String, pub kind: String, pub at: DateTime<Utc>, pub days_from_now: f64,
    pub provider: Option<ProviderKind>, pub account_id: Option<String>, pub account_label: String,
    pub title: String, pub detail: String, pub urgent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub nominal_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub value_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub remaining_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub policy_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub policy_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromoEvent {
    pub id: String, pub provider: Option<ProviderKind>, pub title: String, pub description: String,
    pub event_type: String, pub starts_at: Option<DateTime<Utc>>, pub expires_at: Option<DateTime<Utc>>,
    pub url: Option<String>, pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexResetForecast {
    pub updated_at: Option<String>, pub prob_24h: Option<i64>, pub prob_48h: Option<i64>,
    pub last_reset_at: Option<String>, pub age_days: Option<f64>, pub recent_median_days: Option<f64>,
    pub accelerating: Option<bool>, pub state: Option<String>, pub time_window_label: Option<String>,
    pub context_summary: Option<String>, pub official_signal: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsFeedItem {
    pub id: String, pub source: String, pub provider: Option<ProviderKind>, pub author: String,
    pub title: String, pub text: String, pub url: Option<String>, pub published_at: Option<String>,
    pub kind: String, pub is_reset_signal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpcomingGlobalReset {
    pub id: String, pub provider: ProviderKind, pub author: String, pub summary: String,
    pub url: Option<String>, pub target_at: Option<DateTime<Utc>>, pub end_at: Option<DateTime<Utc>>,
    pub announced_at: Option<DateTime<Utc>>, pub confidence: i64, pub signal_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NewsSnapshot {
    pub fetched_at: Option<DateTime<Utc>>, pub codex_forecast: Option<CodexResetForecast>,
    pub feed_items: Vec<NewsFeedItem>, pub upcoming_resets: Vec<UpcomingGlobalReset>, pub fetch_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BurnRecommendation {
    pub rank: usize, pub account_id: String, pub provider: ProviderKind, pub provider_name: String,
    pub label: String, pub email: Option<String>, pub tier_label: String, pub native_app_note: String,
    pub task_tags: Vec<String>, pub score: f64, pub urgency: String, pub headline: String,
    pub action_tip: String, pub reasons: Vec<String>, pub session_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub session_5h_mode: Option<Session5hMode>,
    pub weekly_remaining: Option<f64>, pub remaining_weekly_tokens: Option<u64>,
    pub total_available_tokens: Option<u64>, pub remaining_weekly_value_usd: Option<f64>,
    pub total_available_value_usd: Option<f64>, pub banked_count: usize,
    pub earliest_banked_expiry_hours: Option<f64>, pub renewal_days_left: Option<i64>,
    pub auto_renew: bool, pub subscription_cutoff_risk: bool, pub surviving_banked_count: usize,
    #[serde(default)] pub protected_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub eligible_remaining_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub policy_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProtectedCapacityPolicy {
    pub provider: ProviderKind,
    #[serde(default)] pub protected_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub protected_until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardSummary {
    pub total_accounts: usize, pub total_banked_resets: usize, pub expiring_banked_resets_72h: usize,
    pub expiring_banked_resets_7d: usize, pub upcoming_renewals_7d: usize,
    pub ending_subscriptions_7d: usize, pub ending_subscriptions_14d: usize,
    pub total_remaining_tokens: u64, pub total_banked_tokens: u64, pub total_available_tokens: u64,
    pub total_remaining_weekly_value_usd: f64, pub total_available_value_usd: f64,
    pub monthly_cost_krw: f64, pub monthly_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceStatusItem {
    pub provider: ProviderKind, pub name: String, pub indicator: String,
    pub description: String, pub url: String, pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DashboardResponse {
    pub generated_at: DateTime<Utc>, pub summary: DashboardSummary,
    pub recommendations: Vec<BurnRecommendation>, pub timeline: Vec<TimelineEvent>,
    pub accounts: Vec<PublicAccount>, pub news: NewsSnapshot, pub promo_events: Vec<PromoEvent>,
    pub notifications: NotificationSettings, pub auto_start_5h: AutoStart5hSettings,
    pub auto_redeem_banked: AutoRedeemBankedSettings,
    pub auto_failover: AutoFailoverSettings,
    #[serde(default)] pub keep_awake_for_banked_redeem: bool,
    pub auto_failover_codex: bool, pub menu_bar_mode: String, pub sync_interval_mins: u32,
    pub service_status: Vec<ServiceStatusItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub default_country: Option<String>,
    pub resolved_default_country: String,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub active_api_accounts: HashMap<ProviderKind, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub api_credit_summaries: Vec<ApiCreditAccountSummary>,
    #[serde(default)] pub unread_notifications_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub protected_capacity: Vec<ProtectedCapacityPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bots_active_runs: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub bots_pending_needs_you: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct AutoRedeemStatusSummary {
    pub armed_count: usize, pub keep_awake_active: bool,
    pub next_credit_label: Option<String>, pub next_account_label: Option<String>, pub next_provider: Option<ProviderKind>,
    pub next_expires_at: Option<DateTime<Utc>>, pub next_trigger_at: Option<DateTime<Utc>>,
    pub next_usable_now: bool, pub next_has_usage: bool, pub next_skip_reason: Option<String>,
    pub last_attempt_at: Option<DateTime<Utc>>, pub last_attempt_outcome: Option<String>, pub last_attempt_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_provider: Option<ProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_credit_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_attempt_detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyQuotaDelta { pub date: String, pub used_pct_delta: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountUsageLedger {
    pub provider: ProviderKind, pub last_weekly_used_pct: Option<f64>,
    pub last_weekly_resets_at: Option<DateTime<Utc>>,
    #[serde(default)] pub seed_used_pct: f64,
    #[serde(default)] pub seed_window_resets_at: Option<DateTime<Utc>>,
    #[serde(default)] pub daily_deltas: Vec<DailyQuotaDelta>,
}

const MAX_REMOVED_LOGIN_GRANTS: usize = 128;
const MAX_SWITCH_AUDIT_RECORDS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedLoginGrant {
    pub provider: ProviderKind,
    pub identity_sha256: String,
    pub removed_at: DateTime<Utc>,
}

fn removed_login_hashes(provider: ProviderKind, external_id: Option<&str>, email: Option<&str>) -> impl Iterator<Item = String> {
    let hash = |kind: &str, value: &str| {
        let key = format!("nocap:removed-login:v1:{}:{kind}:{value}", provider.as_str());
        format!("{:x}", Sha256::digest(key))
    };
    [
        external_id.map(str::trim).filter(|s| !s.is_empty()).map(|s| hash("ext", s)),
        email.map(str::trim).filter(|s| !s.is_empty()).map(|s| hash("email", &s.to_ascii_lowercase())),
    ].into_iter().flatten()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSwitchAuditRecord {
    pub timestamp: DateTime<Utc>,
    pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_label: Option<String>,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub verified: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFailoverStatusSummary {
    #[serde(default)] pub enabled_providers: Vec<ProviderKind>,
    #[serde(default)] pub last_event_at: Option<DateTime<Utc>>,
    #[serde(default)] pub last_outcome: Option<String>,
    #[serde(default)] pub last_reason: Option<String>,
    #[serde(default)] pub last_provider: Option<ProviderKind>,
    #[serde(default)] pub last_from_label: Option<String>,
    #[serde(default)] pub last_to_label: Option<String>,
    #[serde(default)] pub last_verified: Option<bool>,
    #[serde(default)] pub recent_events: Vec<AccountSwitchAuditRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistedStore {
    pub accounts: Vec<AccountRecord>, pub promo_events: Vec<PromoEvent>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")] pub removed_login_grants: VecDeque<RemovedLoginGrant>,
    #[serde(default, deserialize_with = "saved_audit", skip_serializing_if = "VecDeque::is_empty")] pub switch_audit: VecDeque<AccountSwitchAuditRecord>,
    #[serde(default)] pub notifications: NotificationSettings,
    #[serde(default)] pub auto_start_5h: AutoStart5hSettings,
    #[serde(default, skip_serializing_if = "is_default_auto_redeem_banked")] pub auto_redeem_banked: AutoRedeemBankedSettings,
    #[serde(default, deserialize_with = "saved_settings", skip_serializing_if = "is_default_auto_failover")] pub auto_failover: AutoFailoverSettings,
    #[serde(default)] pub auto_failover_codex: bool,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub manual_switch_holds: HashMap<ProviderKind, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub held_models: HashMap<ProviderKind, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub switch_reports: HashMap<String, HashMap<String, i64>>,
    #[serde(default)] pub telegram: TelegramSettings,
    #[serde(default = "default_menu_bar_mode")] pub menu_bar_mode: String,
    #[serde(default = "default_sync_interval_mins")] pub sync_interval_mins: u32,
    #[serde(default)] pub usage_ledger: HashMap<String, AccountUsageLedger>,
    // A history writer can outlive the sign-in that replaced a local card.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub merged_account_ids: HashMap<String, String>,
    #[serde(default)] pub ledger_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub default_country: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub api_credit_vaults: HashMap<String, ApiCreditVaultMeta>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")] pub active_api_accounts: HashMap<ProviderKind, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub protected_capacity: Vec<ProtectedCapacityPolicy>,
}

impl PersistedStore {
    /// Remembers a deleted login by hash so that discovery cannot silently add it back.
    pub fn record_removed_login(&mut self, provider: ProviderKind, external_id: Option<&str>, email: Option<&str>, now: DateTime<Utc>) {
        for identity_sha256 in removed_login_hashes(provider, external_id, email) {
            self.removed_login_grants.retain(|g| g.provider != provider || g.identity_sha256 != identity_sha256);
            self.removed_login_grants.push_back(RemovedLoginGrant { provider, identity_sha256, removed_at: now });
        }
        while self.removed_login_grants.len() > MAX_REMOVED_LOGIN_GRANTS { self.removed_login_grants.pop_front(); }
    }

    /// True when either identity was deleted. Callers check this only for logins that are not in `accounts`.
    pub fn is_removed_login(&self, provider: ProviderKind, external_id: Option<&str>, email: Option<&str>) -> bool {
        removed_login_hashes(provider, external_id, email).any(|hash| {
            self.removed_login_grants.iter().any(|g| g.provider == provider && g.identity_sha256 == hash)
        })
    }

    pub fn clear_removed_login(&mut self, provider: ProviderKind, external_id: Option<&str>, email: Option<&str>) -> bool {
        let before = self.removed_login_grants.len();
        for hash in removed_login_hashes(provider, external_id, email) {
            self.removed_login_grants.retain(|g| g.provider != provider || g.identity_sha256 != hash);
        }
        before != self.removed_login_grants.len()
    }

    /// Returns false when a repeated skip was folded into the provider's previous record. The failover pass
    /// visits every provider each tick, so repeats are compared per provider to keep skips from evicting switches.
    /// A repeated failure replaces the previous record, so a failover that keeps failing takes one slot.
    pub fn record_switch_audit(&mut self, record: AccountSwitchAuditRecord) -> bool {
        let is_skip = record.outcome.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("skip"));
        let is_failure = record.outcome.eq_ignore_ascii_case("failed");
        if (is_skip || is_failure) && let Some(at) = self.switch_audit.iter().rposition(|r| r.provider == record.provider)
            && let prev = &self.switch_audit[at]
            && (&record.outcome, &record.reason, &record.from_account_id, &record.to_account_id)
                == (&prev.outcome, &prev.reason, &prev.from_account_id, &prev.to_account_id)
        {
            if is_failure {
                self.switch_audit.remove(at);
            } else if (chrono::Duration::zero()..chrono::Duration::minutes(15)).contains(&(record.timestamp - prev.timestamp)) {
                return false;
            }
        }
        self.push_switch_audit(record);
        true
    }

    pub(crate) fn push_switch_audit(&mut self, record: AccountSwitchAuditRecord) {
        self.switch_audit.push_back(record);
        while self.switch_audit.len() > MAX_SWITCH_AUDIT_RECORDS { self.switch_audit.pop_front(); }
    }

    /// `recent_events` is newest first.
    pub fn auto_failover_status_summary(&self) -> AutoFailoverStatusSummary {
        let last = self.switch_audit.back();
        AutoFailoverStatusSummary {
            enabled_providers: [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity]
                .into_iter().filter(|&p| self.auto_failover_enabled(p)).collect(),
            last_event_at: last.map(|r| r.timestamp),
            last_outcome: last.map(|r| r.outcome.clone()),
            last_reason: last.and_then(|r| r.reason.clone()),
            last_provider: last.map(|r| r.provider),
            last_from_label: last.and_then(|r| r.from_label.clone()),
            last_to_label: last.and_then(|r| r.to_label.clone()),
            last_verified: last.map(|r| r.verified),
            recent_events: self.switch_audit.iter().rev().cloned().collect(),
        }
    }

    /// Returns whether automatic account switching is enabled for the provider.
    /// Defaults to manual (false) across all providers unless explicitly opted in.
    pub fn auto_failover_enabled(&self, provider: ProviderKind) -> bool {
        self.auto_failover.provider_enabled(provider)
    }
}

#[cfg(test)]
mod session_mode_tests {
    use super::*;

    #[test]
    fn login_warning_requires_a_rejected_or_missing_login() {
        for error in [
            "Claude API HTTP 401 Unauthorized", "Claude API HTTP 403 Forbidden", "Claude OAuth 토큰이 없습니다",
            "Claude 토큰 갱신 거부 (HTTP 400 Bad Request)", "Claude refresh token이 없어 재로그인이 필요합니다",
            "Refresh token이 없어 재로그인이 필요합니다", "Codex 토큰 갱신 거부 (HTTP 400 Bad Request)",
            "Codex 토큰 갱신 거부 (HTTP 401 Unauthorized)", "Antigravity OAuth 토큰이 없습니다",
            "Google refresh token 없음 — 재로그인 필요", "Google 토큰 갱신 거부 (HTTP 400 Bad Request)",
        ] {
            assert!(login_rejected(error), "{error}");
        }
        for error in [
            "Claude API HTTP 429 Too Many Requests", "HTTP 503", "요청 시간이 초과되었습니다", "토큰 갱신을 보류했습니다",
            "Google 토큰 갱신 거부 (HTTP 503)", "Claude API HTTP 400 Bad Request", "HTTP 403 Forbidden",
            "OAuth refresh failed: connection refused", "refresh timeout", "rate limit",
        ] {
            assert!(!login_rejected(error), "{error}");
        }
    }

    #[test]
    fn oauth_refresh_outages_are_not_login_rejections() {
        for status in [500, 502, 503, 504] {
            assert!(!is_auth_error(&format!("OAuth refresh failed (HTTP {status})")));
            assert!(!is_auth_error(&format!("토큰 갱신 실패 (http {status})")));
        }
        assert!(is_auth_error("OAuth refresh failed (HTTP 401)"));
    }

    fn mk_acc(provider: ProviderKind, source: AccountSource, plan: Option<&str>, krw: Option<f64>, has_5h: bool) -> AccountRecord {
        let mut windows = vec![QuotaWindow {
            id: "seven_day".into(), label: "Weekly (7d)".into(), remaining_percent: Some(90.0),
            used_percent: Some(10.0), window_seconds: Some(604_800), resets_at: None, extra_note: None,
        }];
        if has_5h {
            windows.insert(0, QuotaWindow {
                id: "manual-session".into(), label: "Session (5h)".into(), remaining_percent: Some(50.0),
                used_percent: Some(50.0), window_seconds: Some(18_000), resets_at: None, extra_note: None,
            });
        }
        AccountRecord {
            id: "acc-test".into(), provider, source, label: "Test".into(), email: None,
            plan: plan.map(str::to_owned), native_app_note: None, preferred_browser: None, task_tags: vec![],
            billing: BillingInfo { monthly_cost: krw, currency: krw.map(|_| "KRW".into()), ..Default::default() },
            manual_banked_resets: vec![], api_banked_resets: vec![], windows, extra_credits_balance: None,
            profile_stats: None, last_synced_at: None, last_error: None, enabled: true, credentials: None, claimed_perks: vec![],
        }
    }

    #[test]
    fn session_5h_mode_resolution_table() {
        use AccountSource::{Manual, OAuth};
        use ProviderKind::{Claude, Codex};
        use Session5hMode::{Capped, Unknown, WeeklyOnly};
        for (p, s, plan, krw, has_5h, expected) in [
            (Claude, Manual, Some("Pro"), Some(29_000.0), true, Capped),
            (Claude, OAuth, Some("Max 5x"), Some(149_000.0), false, Capped),
            (Claude, OAuth, None, Some(290_000.0), false, WeeklyOnly),
            (Codex, Manual, Some("Plus"), None, false, Unknown),
            (Codex, Manual, Some("prolite"), None, false, WeeklyOnly),
            (Codex, Manual, Some("Pro Max"), None, false, WeeklyOnly),
            (Codex, OAuth, Some("promax"), None, false, WeeklyOnly),
        ] {
            assert_eq!(mk_acc(p, s, plan, krw, has_5h).session_5h_mode(), expected);
        }
    }

    #[test]
    fn fx_rate_lead_clamp_and_failover_toggles_roundtrip() {
        assert_eq!(KRW_PER_USD, 1450.0);
        assert!((billing_monthly_cost_usd(Some(29_000.0), Some(" krw ")).unwrap() - 20.0).abs() < 1e-9);
        assert!((billing_monthly_cost_usd(Some(145_000.0), Some("₩")).unwrap() - 100.0).abs() < 1e-9);
        assert!((billing_monthly_cost_usd(Some(20.0), Some("USD")).unwrap() - 20.0).abs() < 1e-9);

        assert_eq!(AutoRedeemBankedSettings { lead_minutes: 0, ..Default::default() }.normalized_lead_minutes(), 1);
        assert_eq!(AutoRedeemBankedSettings::default().normalized_lead_minutes(), 3);
        assert_eq!(AutoRedeemBankedSettings { lead_minutes: 99, ..Default::default() }.normalized_lead_minutes(), 30);

        // Legacy JSON without structured auto_failover safely defaults to manual (OFF) for all providers
        let mut s: PersistedStore = serde_json::from_str(r#"{"accounts":[],"promo_events":[],"auto_failover_codex":true}"#).unwrap();
        assert!(!s.auto_failover_enabled(ProviderKind::Codex) && !s.auto_failover_enabled(ProviderKind::Claude) && !s.auto_failover_enabled(ProviderKind::Antigravity));
        let wire = serde_json::to_string(&s).unwrap();
        assert!(!wire.contains("\"auto_failover\":") && !wire.contains("auto_failover_claude") && !wire.contains("auto_failover_antigravity"));
        // Master OFF keeps per-provider selections saved without activating any provider
        s.auto_failover = AutoFailoverSettings { enabled: false, codex: true, claude: true, antigravity: false, ..Default::default() };
        assert!(!s.auto_failover_enabled(ProviderKind::Codex) && !s.auto_failover_enabled(ProviderKind::Claude) && !s.auto_failover_enabled(ProviderKind::Antigravity));
        // Enabling master activates only the selected providers
        s.auto_failover.enabled = true;
        assert!(s.auto_failover_enabled(ProviderKind::Codex) && s.auto_failover_enabled(ProviderKind::Claude) && !s.auto_failover_enabled(ProviderKind::Antigravity));
        s.auto_failover.claude = false;
        assert!(s.auto_failover_enabled(ProviderKind::Codex) && !s.auto_failover_enabled(ProviderKind::Claude));
        let roundtrip: PersistedStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(roundtrip.auto_failover, s.auto_failover);
    }

    #[test]
    fn debug_redacts_account_credentials_and_telegram_bot_token() {
        let creds = AccountCredentials {
            access_token: Some("sk-secret-access-token".into()),
            refresh_token: Some("rt-secret-refresh-token".into()),
            id_token: None,
            external_account_id: Some("acct_public_123".into()),
            expires_at: Some(1_900_000_000),
            project_id: None,
        };
        let dbg_creds = format!("{creds:?}");
        assert!(!dbg_creds.contains("sk-secret") && !dbg_creds.contains("rt-secret"));
        assert!(dbg_creds.contains("access_token: Some(<redacted>)"));
        assert!(dbg_creds.contains("id_token: None"));
        assert!(dbg_creds.contains("acct_public_123"));

        let tg = TelegramSettings {
            enabled: true,
            bot_token: Some("123456789:AAH_super_secret_bot_token".into()),
            bot_username: Some("nocap_bot".into()),
            ..Default::default()
        };
        let dbg_tg = format!("{tg:?}");
        assert!(!dbg_tg.contains("AAH_super_secret"));
        assert!(dbg_tg.contains("bot_token: Some(<redacted>)") && dbg_tg.contains("nocap_bot"));
    }

    #[test]
    fn sort_windows_for_display_places_5h_before_7d_within_primary_and_scoped_families() {
        let win = |id: &str, label: &str, secs: Option<u64>| QuotaWindow {
            id: id.into(), label: label.into(), remaining_percent: Some(80.0),
            used_percent: Some(20.0), window_seconds: secs, resets_at: None, extra_note: None,
        };

        // Antigravity cached order: Weekly before Session in both Gemini and Claude (3P) groups
        let mut agy = vec![
            win("agy-0-0-gemini-weekly", "Gemini Weekly (7d)", Some(604_800)),
            win("agy-0-1-gemini-session", "Gemini Session (5h)", Some(18_000)),
            win("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)", Some(604_800)),
            win("agy-1-1-3p-session", "Claude (3P) Session (5h)", Some(18_000)),
        ];
        sort_windows_for_display(&mut agy);
        assert_eq!(
            agy.iter().map(|w| (w.id.as_str(), w.label.as_str())).collect::<Vec<_>>(),
            vec![
                ("agy-0-1-gemini-session", "Gemini Session (5h)"),
                ("agy-0-0-gemini-weekly", "Gemini Weekly (7d)"),
                ("agy-1-1-3p-session", "Claude (3P) Session (5h)"),
                ("agy-1-0-3p-weekly", "Claude (3P) Weekly (7d)"),
            ],
        );

        // Codex order: scoped Spark Session must never lift above primary Weekly (7d)
        let mut codex = vec![
            win("codex-primary", "Session (5h)", Some(18_000)),
            win("codex-secondary", "Weekly (7d)", Some(604_800)),
            win("codex-add-0-p", "Codex Spark Session", Some(18_000)),
            win("codex-add-0-s", "Codex Spark Weekly", Some(604_800)),
        ];
        sort_windows_for_display(&mut codex);
        assert_eq!(
            codex.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec!["Session (5h)", "Weekly (7d)", "Codex Spark Session", "Codex Spark Weekly"],
        );

        // Reversed Codex + multiple scoped families + Claude Extra Usage stay cleanly grouped
        let mut mixed = vec![
            win("claude-extra-usage", "Extra Usage ($12.00 left)", None),
            win("seven_day_opus", "Opus Weekly", Some(604_800)),
            win("seven_day", "Weekly (7d)", Some(604_800)),
            win("sp-wk", "Codex Spark Weekly", Some(604_800)),
            win("five_hour", "Session (5h)", Some(18_000)),
            win("seven_day_sonnet", "Sonnet Weekly", Some(604_800)),
            win("sp-5h", "Codex Spark Session", Some(18_000)),
        ];
        sort_windows_for_display(&mut mixed);
        assert_eq!(
            mixed.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec![
                "Session (5h)",
                "Weekly (7d)",
                "Opus Weekly",
                "Codex Spark Session",
                "Codex Spark Weekly",
                "Sonnet Weekly",
                "Extra Usage ($12.00 left)",
            ],
        );
    }
}
