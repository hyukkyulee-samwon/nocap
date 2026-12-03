use crate::{
    models::{AccountRecord, PersistedStore, ProviderKind},
    store::{history_archive_path, write_json_atomic_0600},
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, SystemTime},
};

const HISTORY_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnalyticsRange {
    Days30,
    Days90,
    Days365,
    Days1095,
    All,
}

impl AnalyticsRange {
    pub fn from_str_lossy(raw: Option<&str>) -> Self {
        match raw.unwrap_or("30d").trim().to_ascii_lowercase().as_str() {
            "90d" | "90" | "3m" => Self::Days90,
            "365d" | "365" | "1y" | "year" => Self::Days365,
            "1095d" | "1095" | "3y" => Self::Days1095,
            "all" | "max" | "lifetime" => Self::All,
            _ => Self::Days30,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::Days365 => "365d",
            Self::Days1095 => "3y",
            Self::All => "all",
        }
    }

    pub fn lookback_days(&self) -> Option<i64> {
        match self {
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::Days1095 => Some(1095),
            Self::All => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountEfficiencyRow {
    pub account_id: String,
    pub label: String,
    pub email: Option<String>,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub tier_label: String,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    pub utilization_pct: Option<f64>,
    pub utilized_usd: f64,
    pub idle_usd: f64,
    pub status: String,
    pub tracked_days: u32,
    pub active_days: u32,
    pub full_burn_weeks: u32,
    pub is_estimated: bool,
    pub total_burned_pct: f64,
    pub expected_pct: f64,
}

#[derive(Debug, Clone)]
pub struct AccountAnalyticsInput {
    pub account_id: String,
    pub label: String,
    pub email: Option<String>,
    pub provider: ProviderKind,
    pub tier_label: String,
    pub monthly_subscription_usd: f64,
    pub weekly_capacity_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderSpendRow {
    pub provider: ProviderKind,
    pub provider_name: String,
    pub tokens: u64,
    pub local_tokens: u64,
    pub api_usd: f64,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    pub utilization_pct: Option<f64>,
    pub utilized_usd: f64,
    pub idle_usd: f64,
    pub active_days: u32,
    pub status: String,
    pub roi_multiplier: Option<f64>,
    pub net_savings_usd: f64,
    pub cost_per_session_usd: Option<f64>,
    pub sessions: usize,
    /// Unlogged cross-device (web/mobile/other-PC) tokens inferred from server quota-delta tracking
    pub remote_tokens: u64,
    pub remote_api_usd: f64,
    /// Local tokens executed under Fast (2x) or Ultrafast (3x) speed tiers
    pub fast_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSpendRow {
    pub project: String,
    pub provider: ProviderKind,
    pub tokens: u64,
    pub api_usd: f64,
    pub sessions: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelSpendRow {
    pub model: String,
    pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_tier: Option<String>,
    pub tokens: u64,
    pub api_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DailySpendBucket {
    pub date: String,
    pub tokens: u64,
    pub api_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChartSpendBucket {
    pub key: String,
    pub label: String,
    pub tokens: u64,
    pub api_usd: f64,
    pub granularity: String, // "day" | "week" | "month"
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UsageAnalytics {
    pub generated_at: DateTime<Utc>,
    pub range: String,
    pub period_days: u32,
    pub billed_months: f64,
    pub total_tokens_30d: u64,
    pub api_equivalent_usd_30d: f64,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
    pub overall_utilization_pct: Option<f64>,
    pub total_utilized_usd: f64,
    pub total_idle_usd: f64,
    pub by_account: Vec<AccountEfficiencyRow>,
    pub roi_multiplier: Option<f64>,
    pub net_savings_usd: f64,
    pub total_sessions_30d: usize,
    pub remote_tokens_30d: u64,
    pub remote_api_usd_30d: f64,
    pub fast_tokens: u64,
    pub fast_api_usd: f64,
    pub archive_days: usize,
    pub archive_since: Option<String>,
    pub by_provider: Vec<ProviderSpendRow>,
    pub top_projects: Vec<ProjectSpendRow>,
    pub top_models: Vec<ModelSpendRow>,
    pub daily_14d: Vec<DailySpendBucket>,
    pub chart_buckets: Vec<ChartSpendBucket>,
}

// ============================================================================
// Persistent Local Daily History Archive (~/Library/Application Support/nocap/history.json)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DailyProviderArchive {
    local_tokens: u64,
    local_api_usd: f64,
    sessions: usize,
    #[serde(default)]
    fast_tokens: u64,
    #[serde(default)]
    fast_api_usd: f64,
    #[serde(default)]
    monthly_sub_usd_snapshot: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyModelArchive {
    provider: ProviderKind,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speed_tier: Option<String>,
    tokens: u64,
    api_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyProjectArchive {
    provider: ProviderKind,
    project: String,
    tokens: u64,
    api_usd: f64,
    sessions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DailyArchive {
    #[serde(default)]
    accounts: HashMap<String, DailyAccountArchive>,
    #[serde(default)]
    providers: HashMap<ProviderKind, DailyProviderArchive>,
    #[serde(default)]
    models: HashMap<String, DailyModelArchive>,
    #[serde(default)]
    projects: HashMap<String, DailyProjectArchive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyAccountArchive {
    provider: ProviderKind,
    // A price observation alone supplies no evidence of quota use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_pct_delta: Option<f64>,
    monthly_sub_usd_snapshot: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAnalyticsHistory {
    schema_version: u32,
    updated_at: DateTime<Utc>,
    #[serde(default)]
    days: BTreeMap<String, DailyArchive>,
}

impl Default for PersistedAnalyticsHistory {
    fn default() -> Self {
        Self {
            schema_version: HISTORY_SCHEMA_VERSION,
            updated_at: Utc::now(),
            days: BTreeMap::new(),
        }
    }
}

fn load_history_archive(path: &Path) -> (PersistedAnalyticsHistory, bool, bool) {
    if !path.exists() {
        return (PersistedAnalyticsHistory::default(), true, true);
    }
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<PersistedAnalyticsHistory>(&raw) {
            Ok(parsed) => {
                // V3 only adds account records. V2 local rollups are already complete.
                let needs_full_backfill = parsed.schema_version < 2 || parsed.days.is_empty();
                (parsed, needs_full_backfill, true)
            }
            Err(e) => {
                let bak = path.with_extension(format!("json.corrupt-{}", Utc::now().timestamp()));
                let backed_up = fs::rename(path, &bak).is_ok();
                tracing::warn!(
                    "Failed to parse history.json ({e}); backup={} at {}",
                    backed_up,
                    bak.display()
                );
                // Never overwrite corrupt history.json if backing it up failed
                (PersistedAnalyticsHistory::default(), true, backed_up)
            }
        },
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                (PersistedAnalyticsHistory::default(), true, true)
            } else {
                tracing::warn!("Failed to read history.json ({e}); skipping overwrite");
                (PersistedAnalyticsHistory::default(), false, false)
            }
        }
    }
}

/// Merges freshly scanned daily local rollups into the permanent archive.
/// - For `today` or when `force_overwrite` is true (schema upgrade / initial backfill), replaces scanned days cleanly.
/// - For past days during incremental refreshes, preserves existing archived values if local logs rotated/shrank
///   so 1-year / 3-year reports NEVER lose historical data when Claude/Codex/Antigravity cleans old logs.
fn merge_daily_scan_into_history(
    history: &mut PersistedAnalyticsHistory,
    scanned: BTreeMap<String, DailyArchive>,
    today_key: &str,
    provider_subs: &HashMap<ProviderKind, f64>,
    force_overwrite: bool,
) -> bool {
    let mut changed = false;

    for (day_key, fresh_day) in scanned {
        let is_today = day_key == today_key;
        if history.schema_version == 2 && history.days.contains_key(&day_key) {
            // V2 local rollups may be the only remaining copy after log rotation.
            continue;
        }
        let entry = history.days.entry(day_key.clone()).or_default();

        for (prov, fresh_p) in fresh_day.providers {
            let existing_p = entry.providers.entry(prov).or_default();
            let should_update = force_overwrite
                || is_today
                || fresh_p.local_tokens > existing_p.local_tokens
                || fresh_p.sessions > existing_p.sessions
                || (fresh_p.local_tokens == existing_p.local_tokens
                    && (fresh_p.local_api_usd - existing_p.local_api_usd).abs() > 0.05);
            if should_update {
                let kept_sub = existing_p.monthly_sub_usd_snapshot;
                *existing_p = fresh_p;
                if existing_p.monthly_sub_usd_snapshot.is_none() {
                    existing_p.monthly_sub_usd_snapshot = kept_sub;
                }
                changed = true;
            }
        }

        for (m_key, fresh_m) in fresh_day.models {
            match entry.models.get_mut(&m_key) {
                Some(existing_m) => {
                    if force_overwrite
                        || is_today
                        || fresh_m.tokens > existing_m.tokens
                        || (fresh_m.tokens == existing_m.tokens
                            && (fresh_m.api_usd - existing_m.api_usd).abs() > 0.05)
                    {
                        *existing_m = fresh_m;
                        changed = true;
                    }
                }
                None => {
                    entry.models.insert(m_key, fresh_m);
                    changed = true;
                }
            }
        }

        for (p_key, fresh_pr) in fresh_day.projects {
            match entry.projects.get_mut(&p_key) {
                Some(existing_pr) => {
                    if force_overwrite
                        || is_today
                        || fresh_pr.tokens > existing_pr.tokens
                        || fresh_pr.sessions > existing_pr.sessions
                    {
                        *existing_pr = fresh_pr;
                        changed = true;
                    }
                }
                None => {
                    entry.projects.insert(p_key, fresh_pr);
                    changed = true;
                }
            }
        }
    }

    // Stamp today's monthly subscription snapshot per provider so multi-year reports remember historical plan prices
    if !provider_subs.is_empty() {
        let today_entry = history.days.entry(today_key.to_owned()).or_default();
        for (&prov, &sub) in provider_subs {
            if sub > 0.0 {
                let pe = today_entry.providers.entry(prov).or_default();
                let rounded = (sub * 10.0).round() / 10.0;
                if pe.monthly_sub_usd_snapshot != Some(rounded) {
                    pe.monthly_sub_usd_snapshot = Some(rounded);
                    changed = true;
                }
            }
        }
    }

    if changed || history.schema_version != HISTORY_SCHEMA_VERSION {
        history.schema_version = HISTORY_SCHEMA_VERSION;
        history.updated_at = Utc::now();
        changed = true;
    }
    changed
}

// ============================================================================
// 2026 Base Model Pricing + Fast / Priority / Ultrafast Multipliers
// ============================================================================

/// Base Standard API pricing per 1M tokens: (input_usd, output_usd, cache_read_usd, cache_write_usd)
pub fn model_pricing_per_million(provider: ProviderKind, model: &str) -> (f64, f64, f64, f64) {
    let m = model.to_ascii_lowercase();
    match provider {
        ProviderKind::Claude => {
            if m.contains("fable") {
                // Claude Fable 5.x flagship reasoning ($8 in / $40 out / $0.80 cache_read / $10 cache_write)
                (8.0, 40.0, 0.8, 10.0)
            } else if m.contains("opus-4-1") || m.contains("opus-4-0") || m.contains("claude-3-opus") {
                // Legacy Opus 3 / 4.0 / 4.1 pricing
                (15.0, 75.0, 1.5, 18.75)
            } else if m.contains("opus-5") {
                // Claude Opus 5.5 standard pricing ($4 in / $20 out / $0.40 cache_read / $5 cache_write)
                (4.0, 20.0, 0.4, 5.0)
            } else if m.contains("opus") {
                // Claude Opus 4.5 / 4.6 / 4.8 pricing ($5 in / $25 out / $0.50 cache_read / $6.25 cache_write)
                (5.0, 25.0, 0.5, 6.25)
            } else if m.contains("haiku") {
                (0.8, 4.0, 0.08, 1.0)
            } else {
                // Sonnet 4 / 4.5 / default
                (3.0, 15.0, 0.3, 3.75)
            }
        }
        ProviderKind::Codex => {
            if m.contains("astra") {
                // GPT-6 / GPT-6.2 Astra flagship reasoning ($8 in / $40 out / $0.40 cached)
                (8.0, 40.0, 0.40, 8.0)
            } else if m.contains("sol") {
                // GPT-6.1 / GPT-6.2 Sol efficient tier ($2 in / $10 out / $0.10 cached)
                (2.0, 10.0, 0.10, 2.0)
            } else if m.contains("mini") || m.contains("spark") {
                (0.4, 1.6, 0.08, 0.4)
            } else if m.contains("o3-pro") || m.contains("gpt-5-pro") {
                (15.0, 60.0, 3.75, 15.0)
            } else {
                // GPT-5 / generic Codex standard fallback
                (2.0, 10.0, 0.25, 2.0)
            }
        }
        ProviderKind::Antigravity => {
            if m.contains("claude") || m.contains("opus") || m.contains("fable") || m.contains("sonnet") {
                model_pricing_per_million(ProviderKind::Claude, model)
            } else if m.contains("neon") {
                // Gemini 4 Neon ($3 in / $15 out / $0.15 cached / $3 cache_write)
                (3.0, 15.0, 0.15, 3.0)
            } else if m.contains("hydrogen") {
                // Gemini 4 Hydrogen ($1.50 in / $7.50 out / $0.075 cached / $1.875 cache_write)
                (1.5, 7.5, 0.075, 1.875)
            } else if m.contains("flash") {
                (0.15, 0.6, 0.04, 0.15)
            } else {
                // Gemini 2.5 / 3 Pro
                (1.25, 10.0, 0.31, 1.25)
            }
        }
    }
}

/// OpenAI Codex `service_tier` multiplier:
/// - `default` / `standard` -> 1x
/// - `priority` / `fast` -> 2x
/// - `ultrafast` -> 3x (promo tier)
/// - `flex` / `batch` -> 0.5x
pub fn codex_tier_multiplier(tier: &str) -> (f64, Option<&'static str>) {
    match tier.trim().to_ascii_lowercase().as_str() {
        "priority" | "fast" => (2.0, Some("Fast 2×")),
        "ultrafast" => (3.0, Some("Ultrafast 3×")),
        "flex" | "batch" => (0.5, Some("Flex 0.5×")),
        _ => (1.0, None),
    }
}

/// Anthropic Claude `speed` / `service_tier` / `inference_geo` multiplier:
/// - `speed: "fast"` or `service_tier: "priority"` -> 2x
/// - `service_tier: "batch"` -> 0.5x
/// - `inference_geo: "us"` -> 1.1x (stacks on top of speed multiplier)
pub fn claude_speed_multiplier(
    speed: Option<&str>,
    service_tier: Option<&str>,
    inference_geo: Option<&str>,
) -> (f64, Option<&'static str>) {
    let sp = speed.unwrap_or("").trim().to_ascii_lowercase();
    let st = service_tier.unwrap_or("").trim().to_ascii_lowercase();
    let (mut mult, label) = if sp == "fast" || st == "priority" {
        (2.0, Some("Fast 2×"))
    } else if st == "batch" {
        (0.5, Some("Batch 0.5×"))
    } else {
        (1.0, None)
    };
    if inference_geo
        .map(|g| g.trim().eq_ignore_ascii_case("us"))
        .unwrap_or(false)
    {
        mult *= 1.1;
    }
    (mult, label)
}

fn estimate_cost_usd(
    provider: ProviderKind,
    model: &str,
    [input, output, cache_read, cache_write]: [u64; 4],
    speed_multiplier: f64,
    long_context_codex: bool,
) -> f64 {
    let (in_p, out_p, cr_p, cw_p) = model_pricing_per_million(provider, model);
    let (in_lc, out_lc) = if long_context_codex {
        (2.0, 1.5)
    } else {
        (1.0, 1.0)
    };
    let base = (input as f64 * in_p * in_lc
        + output as f64 * out_p * out_lc
        + cache_read as f64 * cr_p * in_lc
        + cache_write as f64 * cw_p * in_lc)
        / 1_000_000.0;
    base * speed_multiplier
}

fn clean_model_name(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "unknown".into();
    }
    if let Some((prefix, tail)) = s.rsplit_once('-')
        && tail.len() == 8
        && tail.chars().all(|c| c.is_ascii_digit())
    {
        return prefix.to_owned();
    }
    s.to_owned()
}

fn project_name_from_cwd(cwd: Option<&str>) -> Option<String> {
    let raw = cwd?.trim();
    if raw.is_empty() {
        return None;
    }
    let name = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(name.to_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
}

impl FileStamp {
    fn from_metadata(metadata: fs::Metadata) -> Option<Self> {
        Some(Self {
            modified: metadata.modified().ok()?,
            len: metadata.len(),
        })
    }
}

fn collect_jsonl_files(root: &Path, depth: usize, out: &mut Vec<(PathBuf, FileStamp)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
            collect_jsonl_files(&path, depth - 1, out);
        } else if path.extension().is_some_and(|e| e == "jsonl")
            && let Some(stamp) = fs::metadata(&path).ok().and_then(FileStamp::from_metadata)
        {
            out.push((path, stamp));
        }
    }
}

// The same buffer serves even exceptionally long tool-output lines. A failed read
// retains the old scanner's partial result for this request only.
struct TranscriptLines<R> {
    reader: R,
    buf: String,
    failed: bool,
}

impl<R: BufRead> TranscriptLines<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: String::new(),
            failed: false,
        }
    }

    fn next(&mut self) -> Option<&str> {
        self.buf.clear();
        match self.reader.read_line(&mut self.buf) {
            Ok(0) => None,
            Ok(_) => Some(&self.buf),
            Err(_) => {
                self.failed = true;
                None
            }
        }
    }
}

fn model_archive_key(provider: ProviderKind, model: &str, speed_tier: Option<&str>) -> String {
    match speed_tier {
        Some(t) => format!("{}|{}|{}", provider.as_str(), model, t),
        None => format!("{}|{}", provider.as_str(), model),
    }
}

fn project_archive_key(provider: ProviderKind, project: &str) -> String {
    format!("{}|{}", provider.as_str(), project)
}

#[derive(Debug, Clone)]
struct CodexTurnDelta {
    timestamp: Option<DateTime<Utc>>,
    day_key: String,
    model: String,
    speed_tier: Option<&'static str>,
    is_fast_tier: bool,
    tokens: u64,
    usd: f64,
}

/// Parses a Codex rollout JSONL stream per-turn, tracking mid-session `model` and `service_tier`
/// (`default` / `priority` / `ultrafast` / `flex`) switches as well as >272K long-context turns.
#[cfg(test)]
fn parse_codex_rollout_reader<R: BufRead>(
    reader: R,
    cutoff_utc: Option<DateTime<Utc>>,
    fallback_day: &str,
) -> (Option<String>, Option<String>, Vec<CodexTurnDelta>) {
    let mut deltas = Vec::new();
    let (cwd, day) = parse_codex_lines(
        &mut TranscriptLines::new(reader),
        cutoff_utc,
        fallback_day,
        |d| deltas.push(d),
    );
    (cwd, day, deltas)
}

fn parse_codex_lines<R: BufRead>(
    lines: &mut TranscriptLines<R>,
    cutoff_utc: Option<DateTime<Utc>>,
    fallback_day: &str,
    mut on_delta: impl FnMut(CodexTurnDelta),
) -> (Option<String>, Option<String>) {
    let mut cwd: Option<String> = None;
    let mut session_day: Option<String> = None;
    let mut cur_model = "gpt-6-codex".to_owned();
    let mut cur_tier = "default".to_owned();
    let mut prev_total: u64 = 0;
    let mut prev_in: u64 = 0;
    let mut prev_cached: u64 = 0;
    let mut prev_out: u64 = 0;

    while let Some(line) = lines.next() {
        if !line.contains("\"token_count\"")
            && !line.contains("\"session_meta\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"thread_settings_applied\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };

        let event_ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));

        if session_day.is_none()
            && let Some(ts) = event_ts
        {
            session_day = Some(ts.date_naive().to_string());
        }

        let top_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = v.get("payload").unwrap_or(&v);
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

        if cwd.is_none()
            && let Some(c) = payload.get("cwd").and_then(Value::as_str)
        {
            cwd = Some(c.to_owned());
        }

        if top_type == "turn_context" {
            if let Some(m) = payload.get("model").and_then(Value::as_str) {
                cur_model = clean_model_name(m);
            }
            if let Some(st) = payload.get("service_tier").and_then(Value::as_str) {
                cur_tier = st.to_owned();
            }
        } else if top_type == "event_msg" && payload_type == "thread_settings_applied" {
            if let Some(ts) = payload.get("thread_settings").and_then(Value::as_object) {
                if let Some(m) = ts.get("model").and_then(Value::as_str) {
                    cur_model = clean_model_name(m);
                }
                if let Some(st) = ts.get("service_tier").and_then(Value::as_str) {
                    cur_tier = st.to_owned();
                }
            }
        } else if top_type == "event_msg" && payload_type == "token_count" {
            let Some(tot) = payload
                .pointer("/info/total_token_usage")
                .and_then(Value::as_object)
            else {
                continue;
            };
            let inp = tot.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            let cached = tot
                .get("cached_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let outp = tot
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let tt = tot
                .get("total_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(inp.saturating_add(outp));
            if tt <= prev_total {
                continue;
            }
            let d_tt = tt - prev_total;
            let d_inp = inp.saturating_sub(prev_in);
            let d_cached = cached.saturating_sub(prev_cached);
            let d_out = outp.saturating_sub(prev_out);
            let d_fresh = d_inp.saturating_sub(d_cached);
            prev_total = tt;
            prev_in = inp;
            prev_cached = cached;
            prev_out = outp;

            if let (Some(cut), Some(ts)) = (cutoff_utc, event_ts)
                && ts < cut
            {
                continue;
            }

            let last_in = payload
                .pointer("/info/last_token_usage/input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let is_long_ctx = last_in > 272_000;
            let (tier_mult, tier_label) = codex_tier_multiplier(&cur_tier);
            let is_fast_tier = tier_mult > 1.01;
            let usd = if d_fresh + d_cached + d_out > 0 {
                estimate_cost_usd(
                    ProviderKind::Codex,
                    &cur_model,
                    [d_fresh, d_out, d_cached, 0],
                    tier_mult,
                    is_long_ctx,
                )
            } else {
                (d_tt as f64 / 1_000_000.0) * 0.40 * tier_mult
            };

            let day_key = event_ts
                .map(|t| t.format("%Y-%m-%d").to_string())
                .or_else(|| session_day.clone())
                .unwrap_or_else(|| fallback_day.to_owned());

            on_delta(CodexTurnDelta {
                timestamp: event_ts,
                day_key,
                model: cur_model.clone(),
                speed_tier: tier_label,
                is_fast_tier,
                tokens: d_tt,
                usd,
            });
        }
    }

    (cwd, session_day)
}

// Consecutive turns with the same day and attribution share one set of archive
// keys. Keep the individual charges for an intraday cutoff and for adding costs
// to a nonempty bucket in the original floating-point order.
#[derive(PartialEq)]
struct Attribution {
    day: String,
    model: String,
    tier: Option<&'static str>,
    fast: bool,
    project: Option<String>,
}

struct Charge {
    timestamp: Option<DateTime<Utc>>,
    tokens: u64,
    usd: f64,
    // Claude streaming revisions may refer to a message in another file.
    message: Option<Arc<str>>,
    output: u64,
}

struct DailyRun {
    key: Attribution,
    model_key: String,
    project_key: Option<String>,
    charges: Vec<Charge>,
    tokens: u64,
    usd: f64,
    earliest: Option<DateTime<Utc>>,
    latest: Option<DateTime<Utc>>,
    undated: bool,
    superseded: Vec<usize>,
}

impl DailyRun {
    fn new(provider: ProviderKind, key: Attribution) -> Self {
        Self {
            model_key: model_archive_key(provider, &key.model, key.tier),
            project_key: key
                .project
                .as_ref()
                .map(|p| project_archive_key(provider, p)),
            key,
            charges: Vec::new(),
            tokens: 0,
            usd: 0.0,
            earliest: None,
            latest: None,
            undated: false,
            superseded: Vec::new(),
        }
    }

    fn push(&mut self, charge: Charge) {
        if let Some(t) = charge.timestamp {
            self.earliest = Some(self.earliest.map_or(t, |prev| prev.min(t)));
            self.latest = self.latest.max(Some(t));
        } else {
            self.undated = true;
        }
        self.tokens = self.tokens.saturating_add(charge.tokens);
        self.usd += charge.usd;
        self.charges.push(charge);
    }

    fn add_matching(
        &self,
        days: &mut BTreeMap<String, DailyArchive>,
        day: &str,
        provider: ProviderKind,
        cutoff: Option<DateTime<Utc>>,
    ) {
        let whole = self.earliest.is_none_or(|t| Some(t) >= cutoff);
        if whole && self.superseded.is_empty() {
            self.add_charges(
                days,
                day,
                provider,
                self.charges.iter(),
                Some((self.tokens, self.usd)),
            );
        } else {
            let mut superseded = self.superseded.iter().copied().peekable();
            let eligible = self.charges.iter().enumerate().filter_map(move |(i, c)| {
                let hidden = superseded.next_if_eq(&i).is_some();
                (!hidden && c.timestamp.is_none_or(|t| Some(t) >= cutoff)).then_some(c)
            });
            self.add_charges(days, day, provider, eligible, None);
        }
    }

    fn add_charges<'a>(
        &self,
        days: &mut BTreeMap<String, DailyArchive>,
        day_key: &str,
        provider: ProviderKind,
        charges: impl Iterator<Item = &'a Charge> + Clone,
        totals: Option<(u64, f64)>,
    ) {
        let (tokens, usd) = totals.unwrap_or_else(|| {
            charges.clone().fold((0u64, 0.0), |(n, usd), c| {
                (n.saturating_add(c.tokens), usd + c.usd)
            })
        });
        if tokens == 0 {
            return;
        }
        let add_usd = |initial: f64| {
            if initial == 0.0 {
                usd
            } else {
                charges.clone().fold(initial, |usd, c| usd + c.usd)
            }
        };
        let day = days.entry(day_key.to_owned()).or_default();
        let p = day.providers.entry(provider).or_default();
        p.local_tokens = p.local_tokens.saturating_add(tokens);
        p.local_api_usd = add_usd(p.local_api_usd);
        if self.key.fast {
            p.fast_tokens = p.fast_tokens.saturating_add(tokens);
            p.fast_api_usd = add_usd(p.fast_api_usd);
        }
        let m = day
            .models
            .entry(self.model_key.clone())
            .or_insert_with(|| DailyModelArchive {
                provider,
                model: self.key.model.clone(),
                speed_tier: self.key.tier.map(str::to_owned),
                tokens: 0,
                api_usd: 0.0,
            });
        m.tokens = m.tokens.saturating_add(tokens);
        m.api_usd = add_usd(m.api_usd);
        if let (Some(key), Some(project)) = (&self.project_key, &self.key.project) {
            let p = day
                .projects
                .entry(key.clone())
                .or_insert_with(|| DailyProjectArchive {
                    provider,
                    project: project.clone(),
                    tokens: 0,
                    api_usd: 0.0,
                    sessions: 0,
                });
            p.tokens = p.tokens.saturating_add(tokens);
            p.api_usd = add_usd(p.api_usd);
        }
    }
}

#[derive(Default)]
struct CachedFileRollup {
    runs: Vec<DailyRun>,
    session_day: Option<String>,
    session_project: Option<String>,
    estimate: Option<DailyRun>,
    message_ids: HashSet<Arc<str>>,
    internal_revisions: bool,
    earliest_revision: Option<DateTime<Utc>>,
}

impl CachedFileRollup {
    fn push(&mut self, provider: ProviderKind, key: Attribution, charge: Charge) {
        if let Some(id) = &charge.message
            && !self.message_ids.insert(id.clone())
        {
            self.internal_revisions = true;
        }
        if self.runs.last().is_none_or(|r| {
            r.key != key || r.charges[0].message.is_some() != charge.message.is_some()
        }) {
            self.runs.push(DailyRun::new(provider, key));
        }
        self.runs.last_mut().unwrap().push(charge);
    }

    fn resolve_local_revisions(&mut self) {
        if !self.internal_revisions {
            return;
        }
        self.earliest_revision = self.runs.iter().filter_map(|r| r.earliest).min();
        let mut winners = HashMap::<&str, (usize, usize)>::new();
        let mut superseded = Vec::new();
        for (r, run) in self.runs.iter().enumerate() {
            for (i, c) in run.charges.iter().enumerate() {
                let Some(id) = &c.message else { continue };
                let prev = winners.entry(id).or_insert((r, i));
                if *prev == (r, i) {
                    continue;
                }
                let earlier = &self.runs[prev.0].charges[prev.1];
                if c.output > earlier.output || c.tokens > earlier.tokens {
                    superseded.push(*prev);
                    *prev = (r, i);
                } else {
                    superseded.push((r, i));
                }
            }
        }
        // Record positions in transcript order for a linear merge on cache hits.
        superseded.sort_unstable();
        for (r, i) in superseded {
            self.runs[r].superseded.push(i);
        }
    }
}

fn parse_claude<R: BufRead>(lines: &mut TranscriptLines<R>, path: &Path) -> CachedFileRollup {
    let mut rollup = CachedFileRollup::default();
    let mut cwd_seen = false;
    let mut project = "Claude".to_owned();
    while let Some(line) = lines.next() {
        // After discovering cwd, ordinary tool messages carrying just cwd can
        // skip the DOM too. A Unicode escape could spell a usage key.
        if !line.contains("\"usage\"")
            && (!line.contains("\"cwd\"") || (cwd_seen && !line.contains("\\u")))
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !cwd_seen && let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
            cwd_seen = true;
            project = project_name_from_cwd(Some(cwd)).unwrap_or_else(|| "Claude".into());
        }
        let Some(ts) = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        else {
            continue;
        };
        let Some(msg) = v.get("message") else {
            continue;
        };
        let raw_model = msg
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("claude-sonnet");
        if raw_model.starts_with('<') {
            continue;
        }
        let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
            continue;
        };
        let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let input = count("input_tokens");
        let output = count("output_tokens");
        let read = count("cache_read_input_tokens");
        let write = count("cache_creation_input_tokens");
        let tokens = input + output + read + write;
        if tokens == 0 {
            continue;
        }
        let model = clean_model_name(raw_model);
        let (speed, tier) = claude_speed_multiplier(
            usage.get("speed").and_then(Value::as_str),
            usage.get("service_tier").and_then(Value::as_str),
            usage.get("inference_geo").and_then(Value::as_str),
        );
        let provider = ProviderKind::Claude;
        let usd = estimate_cost_usd(provider, &model, [input, output, read, write], speed, false);
        let ts = ts.with_timezone(&Utc);
        rollup.push(
            provider,
            Attribution {
                day: ts.date_naive().to_string(),
                model,
                tier,
                fast: speed >= 1.5,
                project: Some(project.clone()),
            },
            Charge {
                timestamp: Some(ts),
                tokens,
                usd,
                output,
                message: msg.get("id").and_then(Value::as_str).map(Arc::from),
            },
        );
    }
    rollup.resolve_local_revisions();
    if !path.components().any(|c| c.as_os_str() == "subagents") {
        rollup.session_project = Some(project);
    }
    rollup
}

fn parse_codex<R: BufRead>(lines: &mut TranscriptLines<R>) -> CachedFileRollup {
    // An empty day marks an undated turn before the first timestamp. Resolve
    // that marker at refresh time, since an unchanged file can survive midnight.
    let provider = ProviderKind::Codex;
    let mut rollup = CachedFileRollup::default();
    let (cwd, day) = parse_codex_lines(lines, None, "", |delta| {
        rollup.push(
            provider,
            Attribution {
                day: delta.day_key,
                model: delta.model,
                tier: delta.speed_tier,
                fast: delta.is_fast_tier,
                project: None,
            },
            Charge {
                timestamp: delta.timestamp,
                tokens: delta.tokens,
                usd: delta.usd,
                message: None,
                output: 0,
            },
        );
    });
    let project = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Codex".into());
    for run in &mut rollup.runs {
        run.project_key = Some(project_archive_key(provider, &project));
        run.key.project = Some(project.clone());
    }
    rollup.session_day = day;
    rollup.session_project = Some(project);
    rollup
}

fn parse_antigravity<R: BufRead>(
    lines: &mut TranscriptLines<R>,
    stamp: FileStamp,
) -> CachedFileRollup {
    let mut rollup = CachedFileRollup::default();
    let mtime_day = DateTime::<Utc>::from(stamp.modified)
        .date_naive()
        .to_string();
    let provider = ProviderKind::Antigravity;
    while let Some(line) = lines.next() {
        if !line.contains("_tokens") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let count = |key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
        let input = count("input_tokens");
        let read = count("cache_read_tokens");
        let write = count("cache_write_tokens");
        let output = count("output_tokens");
        let tokens = input + read + write + output;
        if tokens == 0 {
            continue;
        }
        let ts = v
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        let day = ts.map_or_else(|| mtime_day.clone(), |t| t.date_naive().to_string());
        let model = clean_model_name(
            v.get("model")
                .and_then(Value::as_str)
                .unwrap_or("gemini-4-neon"),
        );
        let usd = estimate_cost_usd(provider, &model, [input, output, read, write], 1.0, false);
        rollup.push(
            provider,
            Attribution {
                day,
                model,
                tier: None,
                fast: false,
                project: None,
            },
            Charge {
                timestamp: ts,
                tokens,
                usd,
                message: None,
                output,
            },
        );
    }
    if stamp.len > 0 {
        let tokens = (stamp.len / 3).max(500);
        let model = "gemini-3-pro".to_owned();
        let usd = estimate_cost_usd(
            provider,
            &model,
            [tokens * 8 / 10, tokens * 2 / 10, 0, 0],
            1.0,
            false,
        );
        let mut run = DailyRun::new(
            provider,
            Attribution {
                day: mtime_day,
                model,
                tier: None,
                fast: false,
                project: None,
            },
        );
        run.push(Charge {
            timestamp: None,
            tokens,
            usd,
            output: 0,
            message: None,
        });
        rollup.estimate = Some(run);
    }
    rollup
}

struct CachedTranscript {
    stamp: Option<FileStamp>,
    rollup: Arc<CachedFileRollup>,
}

#[derive(Default)]
struct TranscriptCache {
    files: HashMap<PathBuf, CachedTranscript>,
    // Track collisions incrementally. Files with exclusively unique message IDs
    // can use their day/model rollups directly, including on warm scans.
    message_files: HashMap<Arc<str>, usize>,
    shared_ids: HashSet<Arc<str>>,
    #[cfg(test)]
    parses: usize,
}

impl TranscriptCache {
    fn forget(&mut self, entry: CachedTranscript) {
        for id in &entry.rollup.message_ids {
            let count = self.message_files.get_mut(id).unwrap();
            *count -= 1;
            match *count {
                0 => {
                    self.message_files.remove(id);
                }
                1 => {
                    self.shared_ids.remove(id);
                }
                _ => {}
            }
        }
    }

    fn read(
        &mut self,
        path: &Path,
        provider: ProviderKind,
        stamp: FileStamp,
    ) -> Option<CachedTranscript> {
        let file = File::open(path).ok()?;
        let mut lines = TranscriptLines::new(BufReader::with_capacity(64 * 1024, file));
        let rollup = match provider {
            ProviderKind::Codex => parse_codex(&mut lines),
            ProviderKind::Claude => parse_claude(&mut lines, path),
            ProviderKind::Antigravity => parse_antigravity(&mut lines, stamp),
        };
        #[cfg(test)]
        {
            self.parses += 1;
        }
        let stable = !lines.failed
            && lines
                .reader
                .get_ref()
                .metadata()
                .ok()
                .and_then(FileStamp::from_metadata)
                == Some(stamp);
        for id in &rollup.message_ids {
            let count = self.message_files.entry(id.clone()).or_default();
            *count += 1;
            if *count == 2 {
                self.shared_ids.insert(id.clone());
            }
        }
        Some(CachedTranscript {
            stamp: stable.then_some(stamp),
            rollup: Arc::new(rollup),
        })
    }

    fn scan(
        &mut self,
        home: &Path,
        now: DateTime<Utc>,
        lookback: Option<i64>,
    ) -> BTreeMap<String, DailyArchive> {
        let max_age = lookback.map(|d| ((d + 2) as u64) * 86_400);
        let clock = SystemTime::now();
        let mut previous = std::mem::take(&mut self.files);
        let mut selected = Vec::new();
        for (provider, root, limit) in [
            (ProviderKind::Claude, ".claude/projects", 2000),
            (ProviderKind::Codex, ".codex/sessions", 2000),
            (ProviderKind::Antigravity, ".gemini/antigravity/brain", 1500),
        ] {
            let mut files = Vec::new();
            if provider == ProviderKind::Antigravity {
                if let Ok(entries) = fs::read_dir(home.join(root)) {
                    for entry in entries.flatten() {
                        let path = entry.path().join(".system_generated/logs/transcript.jsonl");
                        if let Some(stamp) =
                            fs::metadata(&path).ok().and_then(FileStamp::from_metadata)
                        {
                            files.push((path, stamp));
                        }
                    }
                }
            } else {
                collect_jsonl_files(&home.join(root), 5, &mut files);
            }
            files.sort_by_key(|(_, stamp)| std::cmp::Reverse(stamp.modified));
            // Age eligibility is monotonic in this order, so capping before
            // filtering selects the same files and bounds retained entries.
            for (path, stamp) in files.into_iter().take(limit) {
                let mut cached = previous.remove(&path);
                if cached.as_ref().is_some_and(|c| c.stamp != Some(stamp)) {
                    self.forget(cached.take().unwrap());
                }
                let too_old = max_age.is_some_and(|limit| {
                    clock
                        .duration_since(stamp.modified)
                        .is_ok_and(|age| age.as_secs() > limit)
                });
                if !too_old {
                    cached = cached.or_else(|| self.read(&path, provider, stamp));
                    if let Some(c) = &cached {
                        selected.push((provider, c.rollup.clone()));
                    }
                }
                if let Some(entry) = cached {
                    self.files.insert(path, entry);
                }
            }
        }
        for entry in previous.into_values() {
            self.forget(entry);
        }
        self.aggregate(&selected, now, lookback)
    }

    fn aggregate(
        &self,
        selected: &[(ProviderKind, Arc<CachedFileRollup>)],
        now: DateTime<Utc>,
        lookback: Option<i64>,
    ) -> BTreeMap<String, DailyArchive> {
        let cutoff = lookback.map(|d| now - Duration::days(d));
        let today = now.date_naive().to_string();
        let mut days = BTreeMap::<String, DailyArchive>::new();
        let mut revisions = HashMap::<&str, (&DailyRun, &Charge)>::new();
        let mut sessions = Vec::new();
        let mut anonymous = Vec::new();
        for (provider, file) in selected {
            // A cutoff through a locally deduplicated stream, or a competing
            // file, requires replaying the original revision order.
            let check_ids = file.earliest_revision.is_some_and(|t| Some(t) < cutoff)
                || !file.message_ids.is_disjoint(&self.shared_ids);
            let mut primary_day = None;
            for run in &file.runs {
                if !run.undated && run.latest < cutoff {
                    continue;
                }
                let day = if run.key.day.is_empty() {
                    &today
                } else {
                    &run.key.day
                };
                // Runs stay in transcript order, including nonchronological logs.
                if primary_day.is_none() || file.session_day.as_ref() == Some(day) {
                    primary_day = Some(day);
                }
                if *provider == ProviderKind::Claude && run.charges[0].message.is_none() {
                    anonymous.push((day, run));
                } else if !check_ids {
                    run.add_matching(&mut days, day, *provider, cutoff);
                } else {
                    for c in &run.charges {
                        if c.timestamp.is_some_and(|t| Some(t) < cutoff) {
                            continue;
                        }
                        let id = c.message.as_deref().unwrap();
                        let prev = revisions.entry(id).or_insert((run, c));
                        if c.output > prev.1.output || c.tokens > prev.1.tokens {
                            *prev = (run, c);
                        }
                    }
                }
            }
            if primary_day.is_none()
                && let Some(est) = &file.estimate
            {
                est.add_matching(&mut days, &est.key.day, *provider, None);
                primary_day = Some(&est.key.day);
            }
            if let Some(day) = primary_day
                && (*provider != ProviderKind::Claude || file.session_project.is_some())
            {
                sessions.push((*provider, day, file.session_project.as_deref()));
            }
        }
        for (run, c) in revisions.into_values() {
            run.add_charges(
                &mut days,
                &run.key.day,
                ProviderKind::Claude,
                std::iter::once(c),
                Some((c.tokens, c.usd)),
            );
        }
        for (day, run) in anonymous {
            run.add_matching(&mut days, day, ProviderKind::Claude, cutoff);
        }
        for (provider, day, project) in sessions {
            let entry = days.entry(day.clone()).or_default();
            entry.providers.entry(provider).or_default().sessions += 1;
            if let Some(project) = project
                && let Some(p) = entry
                    .projects
                    .get_mut(&project_archive_key(provider, project))
            {
                p.sessions += 1;
            }
        }
        days
    }
}

fn scan_local_logs_by_day(
    now: DateTime<Utc>,
    lookback_days: Option<i64>,
) -> BTreeMap<String, DailyArchive> {
    static FILES: OnceLock<Mutex<TranscriptCache>> = OnceLock::new();
    let Some(home) = dirs::home_dir() else {
        return BTreeMap::new();
    };
    FILES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .scan(&home, now, lookback_days)
}

/// Price cross-device remote tokens using the user's own observed local $/M rate for that
/// provider when available (allowing Fast/Ultrafast mixed workloads up to $3.50/M), falling back to
/// realistic cache-discounted rates (~92-95% cached input in real coding agent workloads).
fn remote_provider_cost_usd(
    provider: ProviderKind,
    remote_tokens: u64,
    observed_local: Option<(u64, f64)>,
) -> f64 {
    let default_per_m = match provider {
        ProviderKind::Codex => 0.45,
        ProviderKind::Claude => 0.65,
        ProviderKind::Antigravity => 0.45,
    };
    let per_m = match observed_local {
        Some((tok, usd)) if tok >= 10_000_000 && usd > 0.0 => {
            (usd / (tok as f64 / 1_000_000.0)).clamp(0.15, 3.50)
        }
        _ => default_per_m,
    };
    (remote_tokens as f64 / 1_000_000.0) * per_m
}

fn period_subscription_for_provider(
    history: &PersistedAnalyticsHistory,
    provider: ProviderKind,
    current_monthly_usd: f64,
    range: AnalyticsRange,
    effective_start: NaiveDate,
    today: NaiveDate,
) -> (f64, f64) {
    if current_monthly_usd <= 0.0 {
        return (0.0, 1.0);
    }
    if range == AnalyticsRange::Days30 {
        return (current_monthly_usd, 1.0);
    }
    let span_days = (today - effective_start).num_days().max(0) + 1;
    if span_days <= 31 {
        return (current_monthly_usd, 1.0);
    }

    // Sum daily accrued subscription across active archived span using historical plan snapshots when recorded
    let mut last_known = current_monthly_usd;
    let mut total_usd = 0.0;
    for offset in 0..span_days {
        let d = effective_start + Duration::days(offset);
        let key = d.format("%Y-%m-%d").to_string();
        if let Some(snap) = history
            .days
            .get(&key)
            .and_then(|da| da.providers.get(&provider))
            .and_then(|p| p.monthly_sub_usd_snapshot)
            && snap > 0.0
        {
            last_known = snap;
        }
        total_usd += last_known / 30.4375;
    }
    let months = ((span_days as f64) / 30.4375 * 10.0).round() / 10.0;
    (total_usd, months.max(1.0))
}

/// Merge every available ledger day, even when the caller only requested a short report.
fn merge_account_history(
    history: &mut PersistedAnalyticsHistory,
    store: &PersistedStore,
    accounts: &[AccountAnalyticsInput],
    today: NaiveDate,
) -> bool {
    let today_key = today.to_string();
    let current_prices: HashMap<_, _> = accounts
        .iter()
        .map(|a| (a.account_id.as_str(), a.monthly_subscription_usd.max(0.0)))
        .collect();
    let mut recorded_prices: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
    for (day, archive) in &history.days {
        for (id, account) in &archive.accounts {
            if let Some(price) = account.monthly_sub_usd_snapshot {
                let rates = recorded_prices.entry(id.clone()).or_default();
                if rates.last_key_value().is_none_or(|(_, previous)| *previous != price) {
                    rates.insert(day.clone(), price);
                }
            }
        }
    }
    let mut changed = false;
    for (id, ledger) in &store.usage_ledger {
        for delta in &ledger.daily_deltas {
            if delta.date > today_key
                || NaiveDate::parse_from_str(&delta.date, "%Y-%m-%d").is_err()
                || !delta.used_pct_delta.is_finite()
                || delta.used_pct_delta < 0.0
            {
                continue;
            }
            let day = history.days.entry(delta.date.clone()).or_default();
            let entry = day.accounts.entry(id.clone()).or_insert(DailyAccountArchive {
                provider: ledger.provider,
                used_pct_delta: None,
                monthly_sub_usd_snapshot: None,
            });
            if entry.used_pct_delta.is_none_or(|prior| delta.used_pct_delta > prior) {
                entry.used_pct_delta = Some(delta.used_pct_delta);
                changed = true;
            }
            if entry.monthly_sub_usd_snapshot.is_none() {
                // On initial backfill the earliest observed plan is our estimate
                // for older days. Later refreshes preserve the archived price.
                let price = recorded_prices
                    .get(id)
                    .and_then(|rates| {
                        rates
                            .range(..=delta.date.clone())
                            .next_back()
                            .or_else(|| rates.first_key_value())
                    })
                    .map(|(_, &price)| price)
                    .or_else(|| current_prices.get(id.as_str()).copied());
                if let Some(price) = price {
                    entry.monthly_sub_usd_snapshot = Some(price);
                    changed = true;
                }
            }
        }
    }
    for account in accounts {
        let day = history.days.entry(today_key.clone()).or_default();
        let entry = day.accounts.entry(account.account_id.clone()).or_insert(DailyAccountArchive {
            provider: account.provider,
            used_pct_delta: None,
            monthly_sub_usd_snapshot: None,
        });
        let price = account.monthly_subscription_usd.max(0.0);
        if entry.monthly_sub_usd_snapshot != Some(price) {
            entry.monthly_sub_usd_snapshot = Some(price);
            changed = true;
        }
    }
    changed
}

struct CachedHistory {
    scanned_at: Instant,
    history: PersistedAnalyticsHistory,
    needs_write: bool,
    allow_persist: bool,
}

fn ensure_fresh_history(
    store: &PersistedStore,
    accounts: &[AccountAnalyticsInput],
    provider_subs: &HashMap<ProviderKind, f64>,
    now: DateTime<Utc>,
) -> PersistedAnalyticsHistory {
    // Serialize refreshes so concurrent ranges cannot overwrite one another's archive updates.
    // Cache the expensive local scan, but merge new quota observations on every request.
    static CACHE: OnceLock<Mutex<Option<CachedHistory>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    let today = now.date_naive();
    let path = history_archive_path();
    let existing = cache.take();
    let (scanned_at, mut history, scanned, backfill, retry_write, allow_persist) = match existing {
        Some(c) if c.scanned_at.elapsed().as_secs() < 45 => (
            c.scanned_at,
            c.history,
            BTreeMap::new(),
            false,
            c.needs_write,
            c.allow_persist,
        ),
        Some(c) if c.needs_write => {
            let scan = scan_local_logs_by_day(now, Some(35));
            (Instant::now(), c.history, scan, false, true, c.allow_persist)
        }
        _ => {
            let (history, backfill, allow_persist) = load_history_archive(&path);
            let scan = scan_local_logs_by_day(now, if backfill { None } else { Some(35) });
            (Instant::now(), history, scan, backfill, false, allow_persist)
        }
    };
    let local_changed = merge_daily_scan_into_history(
        &mut history,
        scanned,
        &today.to_string(),
        provider_subs,
        backfill,
    );
    let quota_changed = merge_account_history(&mut history, store, accounts, today);
    let mut needs_write = false;
    if allow_persist && (local_changed || quota_changed || retry_write) {
        history.updated_at = now;
        if let Err(e) = write_json_atomic_0600(&path, &history) {
            tracing::warn!("Failed to persist history.json: {e}");
            needs_write = true;
        }
    }
    *cache = Some(CachedHistory {
        scanned_at,
        history: history.clone(),
        needs_write,
        allow_persist,
    });
    history
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn efficiency_status(pct: Option<f64>) -> &'static str {
    match pct {
        None => "measuring",
        Some(p) if p >= 100.0 => "over_utilized",
        Some(p) if p >= 80.0 => "well_used",
        Some(p) if p >= 50.0 => "moderate",
        Some(_) => "under_used",
    }
}

fn weekly_snapshot(record: &AccountRecord, now: DateTime<Utc>) -> Option<f64> {
    record
        .windows
        .iter()
        .filter(|w| match w.resets_at {
            Some(reset) => reset > now,
            None => record.last_synced_at.is_none_or(|ts| ts > now - Duration::weeks(1)),
        })
        .filter(|w| {
            w.window_seconds == Some(604800) || {
                let label = w.label.to_ascii_lowercase();
                label.contains("weekly") || label.contains("7d")
            }
        })
        .find_map(|w| w.used_percent.or_else(|| w.remaining_percent.map(|r| 100.0 - r)))
        .filter(|p| p.is_finite())
        .map(|p| p.clamp(0.0, 100.0))
}

type AccountDays<'a> = BTreeMap<NaiveDate, &'a DailyAccountArchive>;

/// Use the last observed price until the next change. Before the first price
/// observation the earliest known price is the available backfill estimate.
fn account_period_subscription(
    days: &AccountDays<'_>,
    start: NaiveDate,
    end: NaiveDate,
    monthly: f64,
) -> f64 {
    let prices = days.iter().filter_map(|(&day, a)| Some((day, a.monthly_sub_usd_snapshot?)));
    let mut price = prices.clone().next().map_or(monthly, |(_, p)| p);
    let mut cursor = start;
    let mut total = 0.0;
    for (day, new_price) in prices.take_while(|(day, _)| *day <= end) {
        if day > cursor {
            total += (day - cursor).num_days() as f64 * price;
            cursor = day;
        }
        price = new_price;
    }
    total += ((end - cursor).num_days() + 1) as f64 * price;
    // Retain the existing one-month reporting basis for spans up to 31 days.
    let span = (end - start).num_days() + 1;
    round1(total / if span <= 31 { span as f64 } else { 30.4375 })
}

fn account_efficiency(
    input: &AccountAnalyticsInput,
    days: &AccountDays<'_>,
    start: NaiveDate,
    now: DateTime<Utc>,
    seed: f64,
    snapshot: Option<f64>,
    is_current: bool,
) -> AccountEfficiencyRow {
    let today = now.date_naive();
    let mut first_delta = None;
    let mut burned = 0.0;
    let mut active_days = 0;
    let mut weeks = HashMap::new();
    for (&day, archived) in days.range(start..=today) {
        if let Some(delta) = archived.used_pct_delta {
            first_delta.get_or_insert(day);
            burned += delta;
            active_days += u32::from(delta > 0.5);
            *weeks.entry(day.iso_week()).or_insert(0.0) += delta;
        }
    }
    let tracked_days = first_delta.map_or(u32::from(seed > 0.0 || snapshot.is_some()), |first| {
        ((today - first).num_days() + 1) as u32
    });
    let uses_seed = tracked_days < 7 && seed > 0.0;
    let uses_snapshot = tracked_days < 7
        && !uses_seed
        && snapshot.is_some_and(|p| p > burned || first_delta.is_none());
    if uses_seed {
        burned += seed;
    } else if uses_snapshot {
        burned = burned.max(snapshot.unwrap_or_default());
    }
    let expected = if tracked_days == 0 {
        0.0
    } else if tracked_days < 7 && (uses_seed || uses_snapshot || burned >= 80.0) {
        100.0
    } else {
        (tracked_days as f64 / 7.0 * 100.0).max(14.3)
    };
    let pct = (expected > 0.0 && (burned > 0.0 || tracked_days >= 3))
        .then(|| round1((burned / expected * 100.0).min(500.0)));
    let status =
        if tracked_days < 3 && burned < 80.0 { "measuring" } else { efficiency_status(pct) };
    let dated_burn_weeks = weeks.values().filter(|&&p| p >= 95.0).count() as u32;
    let undated_burn_weeks = if uses_seed || uses_snapshot {
        // The initial window has no daily attribution.
        ((burned / 98.0).floor() as u32).min(tracked_days.div_ceil(7))
    } else {
        0
    };

    let first = days.first_key_value().map_or(today, |(&day, _)| day);
    let end = if is_current { today } else { days.last_key_value().map_or(today, |(&day, _)| day) };
    let period_subscription_usd =
        account_period_subscription(days, start.max(first), end, input.monthly_subscription_usd);
    let (utilized_usd, idle_usd) = if status == "measuring" {
        (0.0, 0.0)
    } else {
        let u = round1(period_subscription_usd * (pct.unwrap_or(0.0) / 100.0).min(1.0));
        (u, round1((period_subscription_usd - u).max(0.0)))
    };
    AccountEfficiencyRow {
        account_id: input.account_id.clone(),
        label: input.label.clone(),
        email: input.email.clone(),
        provider: input.provider,
        provider_name: input.provider.display_name().into(),
        tier_label: input.tier_label.clone(),
        monthly_subscription_usd: input.monthly_subscription_usd,
        period_subscription_usd,
        utilization_pct: pct,
        utilized_usd,
        idle_usd,
        status: status.into(),
        tracked_days,
        active_days,
        full_burn_weeks: dated_burn_weeks.max(undated_burn_weeks),
        is_estimated: tracked_days < 7,
        total_burned_pct: round1(burned),
        expected_pct: round1(expected),
    }
}

fn weighted_utilization<'a>(
    rows: impl Iterator<Item = &'a AccountEfficiencyRow>,
    include_free: bool,
) -> Option<f64> {
    let (mut weighted, mut paid, mut sum, mut count) = (0.0, 0.0, 0.0, 0);
    for row in rows {
        if row.status == "measuring" {
            continue;
        }
        if let Some(pct) = row.utilization_pct {
            // Cap individual account contribution at 100% inside multi-account rollups
            // so a 200% over-burner never masks a $200 sibling account sitting at 0%!
            let capped = pct.min(100.0);
            weighted += capped * row.period_subscription_usd;
            paid += row.period_subscription_usd;
            sum += capped;
            count += 1;
        }
    }
    if paid > 0.0 {
        Some(round1(weighted / paid))
    } else if include_free && count > 0 {
        Some(round1(sum / f64::from(count)))
    } else {
        None
    }
}

fn efficiency_order(
    a_status: &str,
    a_pct: Option<f64>,
    b_status: &str,
    b_pct: Option<f64>,
) -> std::cmp::Ordering {
    (a_status == "measuring")
        .cmp(&(b_status == "measuring"))
        .then_with(|| b_pct.partial_cmp(&a_pct).unwrap_or(std::cmp::Ordering::Equal))
}

/// Builds a report using the caller's per-account plan prices and weekly capacities.
/// Historical quota changes and plan prices are archived regardless of the requested range.
pub fn compute_usage_analytics_with_accounts(
    store: &PersistedStore,
    range: AnalyticsRange,
    monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>,
    accounts: &[AccountAnalyticsInput],
) -> UsageAnalytics {
    let now = Utc::now();
    let history = ensure_fresh_history(store, accounts, provider_subs, now);
    report_from_history(store, range, monthly_sub_usd, provider_subs, accounts, now, &history)
}

/// The archive supplied here already includes the per-day maxima of the live ledger.
fn report_from_history(
    store: &PersistedStore,
    range: AnalyticsRange,
    monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>,
    accounts: &[AccountAnalyticsInput],
    now: DateTime<Utc>,
    history: &PersistedAnalyticsHistory,
) -> UsageAnalytics {
    let today = now.date_naive();
    let cutoff_7d_str = (now - Duration::days(7)).format("%Y-%m-%d").to_string();

    let today_key = today.to_string();
    // Include quota-only accounts when determining the extent of the archive.
    let archive_dates: Vec<&String> = history
        .days
        .iter()
        .filter(|(key, d)| {
            key.as_str() <= today_key.as_str()
                && (!d.accounts.is_empty()
                    || d.providers.values().any(|p| p.local_tokens > 0 || p.sessions > 0))
        })
        .map(|(k, _)| k)
        .collect();
    let archive_days = archive_dates.len();
    let archive_since = archive_dates.first().map(|s| (*s).clone());
    let archive_since_date = archive_since
        .as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .unwrap_or(today);

    let range_start_date = match range.lookback_days() {
        Some(d) => today - Duration::days(d - 1),
        None => archive_since_date,
    };
    let effective_start = range_start_date.max(archive_since_date);
    let period_days: u32 = match range.lookback_days() {
        Some(d) => d as u32,
        None => ((today - archive_since_date).num_days().max(0) + 1) as u32,
    };

    // Aggregate local metrics from permanent daily archive over the selected range
    // provider -> (local_tokens, local_api_usd, sessions, fast_tokens, fast_api_usd)
    let mut provider_totals: HashMap<ProviderKind, (u64, f64, usize, u64, f64)> = HashMap::new();
    let mut project_totals: HashMap<(String, ProviderKind), (u64, f64, usize)> = HashMap::new();
    let mut model_totals: HashMap<(String, ProviderKind, Option<String>), (u64, f64)> =
        HashMap::new();
    let mut daily_totals: HashMap<String, (u64, f64)> = HashMap::new();
    let mut local_daily_by_provider: HashMap<(ProviderKind, String), u64> = HashMap::new();
    let mut local_7d_by_provider: HashMap<ProviderKind, u64> = HashMap::new();

    let current: HashMap<_, _> = accounts.iter().map(|a| (a.account_id.as_str(), a)).collect();
    let records: HashMap<_, _> = store.accounts.iter().map(|a| (a.id.as_str(), a)).collect();
    let mut account_days: HashMap<&str, AccountDays> = HashMap::new();
    let mut active_days: HashMap<ProviderKind, HashSet<&str>> = HashMap::new();
    let mut server_daily_by_provider: HashMap<(ProviderKind, String), u64> = HashMap::new();

    for (day_key, da) in &history.days {
        let Ok(date) = NaiveDate::parse_from_str(day_key, "%Y-%m-%d") else { continue };
        if date > today {
            continue;
        }
        for (id, account) in &da.accounts {
            account_days.entry(id).or_default().insert(date, account);
            if date < range_start_date {
                continue;
            }
            if let Some(delta) = account.used_pct_delta {
                if delta > 0.5 {
                    active_days.entry(account.provider).or_default().insert(day_key);
                }
                if let Some(input) = current.get(id.as_str()) {
                    let tokens =
                        (delta / 100.0 * input.weekly_capacity_tokens as f64).round() as u64;
                    let e = server_daily_by_provider
                        .entry((account.provider, day_key.clone()))
                        .or_default();
                    *e = e.saturating_add(tokens);
                }
            }
        }
        if date < range_start_date {
            continue;
        }
        for (&prov, p) in &da.providers {
            if p.local_tokens == 0 && p.sessions == 0 {
                continue;
            }
            active_days.entry(prov).or_default().insert(day_key);
            let e = provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
            e.0 = e.0.saturating_add(p.local_tokens);
            e.1 += p.local_api_usd;
            e.2 += p.sessions;
            e.3 = e.3.saturating_add(p.fast_tokens);
            e.4 += p.fast_api_usd;

            let de = daily_totals.entry(day_key.clone()).or_insert((0, 0.0));
            de.0 = de.0.saturating_add(p.local_tokens);
            de.1 += p.local_api_usd;

            let lp = local_daily_by_provider.entry((prov, day_key.clone())).or_insert(0);
            *lp = lp.saturating_add(p.local_tokens);

            if *day_key >= cutoff_7d_str {
                let w7 = local_7d_by_provider.entry(prov).or_insert(0);
                *w7 = w7.saturating_add(p.local_tokens);
            }
        }
        for m in da.models.values() {
            let e = model_totals
                .entry((m.model.clone(), m.provider, m.speed_tier.clone()))
                .or_insert((0, 0.0));
            e.0 = e.0.saturating_add(m.tokens);
            e.1 += m.api_usd;
        }
        for pr in da.projects.values() {
            let e = project_totals.entry((pr.project.clone(), pr.provider)).or_insert((0, 0.0, 0));
            e.0 = e.0.saturating_add(pr.tokens);
            e.1 += pr.api_usd;
            e.2 += pr.sessions;
        }
    }

    for (&prov, &sub) in provider_subs {
        if sub > 0.0 {
            provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
        }
    }

    let mut by_account = Vec::new();
    let mut seed_7d_by_provider: HashMap<ProviderKind, u64> = HashMap::new();
    for account in accounts {
        account_days.entry(&account.account_id).or_default();
    }
    for (id, days) in account_days {
        let archived_input;
        let live = current.get(id).copied();
        let input = if let Some(input) = live {
            input
        } else if let Some((_, last)) = days.range(range_start_date..=today).next_back() {
            archived_input = AccountAnalyticsInput {
                account_id: id.into(),
                label: records.get(id).map_or(id, |a| &a.label).into(),
                email: records.get(id).and_then(|a| a.email.clone()),
                provider: last.provider,
                tier_label: "Archived".into(),
                monthly_subscription_usd: days.values().rev()
                    .find_map(|a| a.monthly_sub_usd_snapshot).unwrap_or(0.0),
                weekly_capacity_tokens: 0,
            };
            &archived_input
        } else {
            continue;
        };
        let seed = store
            .usage_ledger
            .get(id)
            .filter(|l| l.seed_window_resets_at.is_some_and(|r| r > now))
            .map_or(0.0, |l| l.seed_used_pct.max(0.0));
        let snapshot = live.and_then(|_| records.get(id)).and_then(|a| weekly_snapshot(a, now));
        if seed > 0.0 {
            let tokens = (seed / 100.0 * input.weekly_capacity_tokens as f64).round() as u64;
            let total = seed_7d_by_provider.entry(input.provider).or_default();
            *total = total.saturating_add(tokens);
        }
        provider_totals.entry(input.provider).or_default();
        by_account.push(account_efficiency(
            input,
            &days,
            range_start_date,
            now,
            seed,
            snapshot,
            live.is_some(),
        ));
    }
    by_account.sort_by(|a, b| {
        efficiency_order(&a.status, a.utilization_pct, &b.status, b.utilization_pct)
            .then_with(|| a.account_id.cmp(&b.account_id))
    });

    let observed_local_by_provider: HashMap<ProviderKind, (u64, f64)> =
        provider_totals.iter().map(|(&p, &(tok, usd, _, _, _))| (p, (tok, usd))).collect();

    let mut remote_gap_by_provider: HashMap<ProviderKind, u64> = HashMap::new();
    for ((prov, day), server_day_tok) in server_daily_by_provider {
        let local_day_tok = local_daily_by_provider.get(&(prov, day.clone())).copied().unwrap_or(0);
        if server_day_tok > local_day_tok {
            let gap = server_day_tok - local_day_tok;
            let gap_usd =
                remote_provider_cost_usd(prov, gap, observed_local_by_provider.get(&prov).copied());
            let e = remote_gap_by_provider.entry(prov).or_insert(0);
            *e = e.saturating_add(gap);
            let de = daily_totals.entry(day).or_insert((0, 0.0));
            de.0 = de.0.saturating_add(gap);
            de.1 += gap_usd;
        }
    }
    for (prov, seed_tok) in seed_7d_by_provider {
        let local_7d = local_7d_by_provider.get(&prov).copied().unwrap_or(0);
        if seed_tok > local_7d {
            let gap = seed_tok - local_7d;
            let e = remote_gap_by_provider.entry(prov).or_insert(0);
            *e = e.saturating_add(gap);
        }
    }

    let mut remote_by_provider: HashMap<ProviderKind, (u64, f64)> = HashMap::new();
    for (prov, gap) in remote_gap_by_provider {
        if gap == 0 {
            continue;
        }
        let gap_usd =
            remote_provider_cost_usd(prov, gap, observed_local_by_provider.get(&prov).copied());
        let p_entry = provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
        p_entry.0 = p_entry.0.saturating_add(gap);
        p_entry.1 += gap_usd;
        remote_by_provider.insert(prov, (gap, (gap_usd * 10.0).round() / 10.0));
    }

    let mut total_period_sub = 0.0;
    let mut max_billed_months = 1.0f64;
    let mut total_fast_tokens: u64 = 0;
    let mut total_fast_api_usd: f64 = 0.0;

    let mut by_provider: Vec<ProviderSpendRow> = provider_totals
        .into_iter()
        .map(|(provider, (total_tokens, raw_usd, sessions, fast_tok, fast_usd))| {
            total_fast_tokens = total_fast_tokens.saturating_add(fast_tok);
            total_fast_api_usd += fast_usd;
            let api_usd = (raw_usd * 10.0).round() / 10.0;
            let monthly_sub =
                (provider_subs.get(&provider).copied().unwrap_or(0.0) * 10.0).round() / 10.0;
            let rows = by_account.iter().filter(|a| a.provider == provider);
            let utilization_pct = weighted_utilization(rows.clone(), true);
            let utilized_usd = round1(rows.clone().map(|a| a.utilized_usd).sum());
            let idle_usd = round1(rows.clone().map(|a| a.idle_usd).sum());
            let status = if rows.clone().all(|a| a.status == "measuring") {
                "measuring"
            } else {
                efficiency_status(utilization_pct)
            };
            let (period_sub, months) = if rows.clone().next().is_some() {
                let span = (today - effective_start).num_days() + 1;
                (
                    round1(rows.map(|a| a.period_subscription_usd).sum()),
                    round1(span as f64 / 30.4375).max(1.0),
                )
            } else {
                period_subscription_for_provider(
                    history,
                    provider,
                    monthly_sub,
                    range,
                    effective_start,
                    today,
                )
            };
            let period_sub = round1(period_sub);
            total_period_sub += period_sub;
            max_billed_months = max_billed_months.max(months);

            let roi_multiplier = if period_sub > 0.0 {
                Some(((api_usd / period_sub) * 10.0).round() / 10.0)
            } else {
                None
            };
            let net_savings_usd = ((api_usd - period_sub) * 10.0).round() / 10.0;
            let cost_per_session_usd = if period_sub > 0.0 && sessions > 0 {
                Some(((period_sub / sessions as f64) * 100.0).round() / 100.0)
            } else {
                None
            };
            let (remote_tokens, remote_api_usd) =
                remote_by_provider.get(&provider).copied().unwrap_or((0, 0.0));
            let local_tokens = total_tokens.saturating_sub(remote_tokens);

            ProviderSpendRow {
                provider,
                provider_name: provider.display_name().to_owned(),
                tokens: total_tokens,
                local_tokens,
                api_usd,
                monthly_subscription_usd: monthly_sub,
                period_subscription_usd: period_sub,
                utilization_pct,
                utilized_usd,
                idle_usd,
                active_days: active_days.get(&provider).map_or(0, |days| days.len() as u32),
                status: status.into(),
                roi_multiplier,
                net_savings_usd,
                cost_per_session_usd,
                sessions,
                remote_tokens,
                remote_api_usd,
                fast_tokens: fast_tok,
            }
        })
        .collect();
    by_provider.sort_by(|a, b| {
        efficiency_order(&a.status, a.utilization_pct, &b.status, b.utilization_pct)
            .then_with(|| a.provider.as_str().cmp(b.provider.as_str()))
    });

    let mut top_projects: Vec<ProjectSpendRow> = project_totals
        .into_iter()
        .map(|((project, provider), (tokens, api_usd, sessions))| ProjectSpendRow {
            project,
            provider,
            tokens,
            api_usd: (api_usd * 10.0).round() / 10.0,
            sessions,
        })
        .collect();
    top_projects
        .sort_by(|a, b| b.api_usd.partial_cmp(&a.api_usd).unwrap_or(std::cmp::Ordering::Equal));
    top_projects.truncate(8);

    let mut top_models: Vec<ModelSpendRow> = model_totals
        .into_iter()
        .map(|((model, provider, speed_tier), (tokens, api_usd))| ModelSpendRow {
            model,
            provider,
            speed_tier,
            tokens,
            api_usd: (api_usd * 10.0).round() / 10.0,
        })
        .collect();
    top_models
        .sort_by(|a, b| b.api_usd.partial_cmp(&a.api_usd).unwrap_or(std::cmp::Ordering::Equal));
    top_models.truncate(10);

    // Daily 14d strip (kept for compatibility)
    let mut daily_14d = Vec::with_capacity(14);
    for offset in (0..14).rev() {
        let d = today - Duration::days(offset);
        let key = d.format("%Y-%m-%d").to_string();
        let (tokens, usd) = daily_totals.get(&key).copied().unwrap_or((0, 0.0));
        daily_14d.push(DailySpendBucket {
            date: key,
            tokens,
            api_usd: (usd * 10.0).round() / 10.0,
        });
    }

    // Range-adaptive chart buckets (daily for 30d, weekly for 90d, monthly for 365d / all)
    let chart_buckets = build_chart_buckets(range, &daily_totals, effective_start, today);

    let total_tokens_30d: u64 = by_provider.iter().map(|p| p.tokens).sum();
    let api_equivalent_usd_30d: f64 =
        (by_provider.iter().map(|p| p.api_usd).sum::<f64>() * 10.0).round() / 10.0;
    let total_sessions_30d: usize = by_provider.iter().map(|p| p.sessions).sum();
    let remote_tokens_30d: u64 = by_provider.iter().map(|p| p.remote_tokens).sum();
    let remote_api_usd_30d: f64 =
        (by_provider.iter().map(|p| p.remote_api_usd).sum::<f64>() * 10.0).round() / 10.0;
    let period_subscription_usd = if total_period_sub > 0.0 {
        (total_period_sub * 10.0).round() / 10.0
    } else {
        (monthly_sub_usd * 10.0).round() / 10.0
    };
    let roi_multiplier = if period_subscription_usd > 0.0 && api_equivalent_usd_30d > 0.0 {
        Some(((api_equivalent_usd_30d / period_subscription_usd) * 10.0).round() / 10.0)
    } else {
        None
    };
    let net_savings_usd =
        ((api_equivalent_usd_30d - period_subscription_usd) * 10.0).round() / 10.0;

    UsageAnalytics {
        generated_at: now,
        range: range.as_str().to_owned(),
        period_days,
        billed_months: max_billed_months,
        overall_utilization_pct: weighted_utilization(by_account.iter(), false),
        total_utilized_usd: round1(by_account.iter().map(|a| a.utilized_usd).sum()),
        total_idle_usd: round1(by_account.iter().map(|a| a.idle_usd).sum()),
        by_account,
        total_tokens_30d,
        api_equivalent_usd_30d,
        monthly_subscription_usd: (monthly_sub_usd * 10.0).round() / 10.0,
        period_subscription_usd,
        roi_multiplier,
        net_savings_usd,
        total_sessions_30d,
        remote_tokens_30d,
        remote_api_usd_30d,
        fast_tokens: total_fast_tokens,
        fast_api_usd: (total_fast_api_usd * 10.0).round() / 10.0,
        archive_days,
        archive_since,
        by_provider,
        top_projects,
        top_models,
        daily_14d,
        chart_buckets,
    }
}

fn build_chart_buckets(
    range: AnalyticsRange,
    daily_totals: &HashMap<String, (u64, f64)>,
    effective_start: NaiveDate,
    today: NaiveDate,
) -> Vec<ChartSpendBucket> {
    match range {
        AnalyticsRange::Days30 => (0..14)
            .rev()
            .map(|offset| {
                let d = today - Duration::days(offset);
                let key = d.format("%Y-%m-%d").to_string();
                let (tokens, usd) = daily_totals.get(&key).copied().unwrap_or((0, 0.0));
                ChartSpendBucket {
                    label: d.format("%m/%d").to_string(),
                    key,
                    tokens,
                    api_usd: (usd * 10.0).round() / 10.0,
                    granularity: "day".into(),
                }
            })
            .collect(),
        AnalyticsRange::Days90 => {
            let mut out = Vec::with_capacity(13);
            for w in (0..13).rev() {
                let week_end = today - Duration::days(w * 7);
                let week_start = week_end - Duration::days(6);
                let mut tok = 0u64;
                let mut usd = 0.0f64;
                for offset in 0..7 {
                    let d = week_start + Duration::days(offset);
                    let key = d.format("%Y-%m-%d").to_string();
                    if let Some(&(t, u)) = daily_totals.get(&key) {
                        tok = tok.saturating_add(t);
                        usd += u;
                    }
                }
                out.push(ChartSpendBucket {
                    key: week_start.format("%Y-%m-%d").to_string(),
                    label: week_start.format("%m/%d").to_string(),
                    tokens: tok,
                    api_usd: (usd * 10.0).round() / 10.0,
                    granularity: "week".into(),
                });
            }
            out
        }
        AnalyticsRange::Days365 | AnalyticsRange::Days1095 | AnalyticsRange::All => {
            let mut monthly: BTreeMap<String, (u64, f64)> = BTreeMap::new();
            for (day_key, &(tok, usd)) in daily_totals {
                if day_key.len() >= 7 {
                    let ym = day_key[..7].to_owned();
                    let e = monthly.entry(ym).or_insert((0, 0.0));
                    e.0 = e.0.saturating_add(tok);
                    e.1 += usd;
                }
            }
            // All-time charts include every archived month.
            let max_months = match range {
                AnalyticsRange::Days365 => 12,
                AnalyticsRange::Days1095 => 36,
                _ => usize::MAX,
            };
            let start_ym = if range == AnalyticsRange::Days365 {
                let mut y = today.year();
                let mut m = today.month() as i32 - 11;
                while m <= 0 {
                    m += 12;
                    y -= 1;
                }
                NaiveDate::from_ymd_opt(y, m as u32, 1).unwrap_or(today)
            } else {
                NaiveDate::from_ymd_opt(effective_start.year(), effective_start.month(), 1)
                    .unwrap_or(today)
            };
            let mut cursor = start_ym;
            let mut keys = Vec::new();
            while cursor <= today {
                keys.push(cursor.format("%Y-%m").to_string());
                let (ny, nm) = if cursor.month() == 12 {
                    (cursor.year() + 1, 1)
                } else {
                    (cursor.year(), cursor.month() + 1)
                };
                cursor = match NaiveDate::from_ymd_opt(ny, nm, 1) {
                    Some(d) => d,
                    None => break,
                };
            }
            if keys.len() > max_months {
                keys = keys.split_off(keys.len() - max_months);
            }
            keys.into_iter()
                .map(|ym| {
                    let (tokens, usd) = monthly.get(&ym).copied().unwrap_or((0, 0.0));
                    ChartSpendBucket {
                        label: ym.clone(),
                        key: ym,
                        tokens,
                        api_usd: (usd * 10.0).round() / 10.0,
                        granularity: "month".into(),
                    }
                })
                .collect()
        }
    }
}

pub fn export_analytics_csv(a: &UsageAnalytics) -> String {
    let columns = [
        "section",
        "provider",
        "name",
        "speed_tier",
        "sessions",
        "tokens",
        "remote_tokens",
        "api_usd",
        "subscription_usd",
        "cost_per_session_usd",
        "roi_multiplier",
        "utilization_pct",
        "utilized_usd",
        "idle_usd",
        "status",
        "active_days",
        "account_id",
        "tier_label",
        "email",
        "monthly_subscription_usd",
        "tracked_days",
        "full_burn_weeks",
        "is_estimated",
        "total_burned_pct",
        "expected_pct",
    ];
    let mut out = format!("\u{FEFF}{}\n", columns.join(","));
    let mut row = |fields: &[&str]| {
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if field.contains([',', '"', '\n', '\r']) {
                out.push('"');
                out.push_str(&field.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(field);
            }
        }
        for _ in fields.len()..columns.len() {
            out.push(',');
        }
        out.push('\n');
    };
    let pct = |v: Option<f64>| v.map(|v| format!("{v:.1}")).unwrap_or_default();
    let cost = |v: Option<f64>| v.map(|v| format!("{v:.2}")).unwrap_or_default();
    row(&[
        "summary",
        "all",
        &format!("{} ({}d)", a.range, a.period_days),
        "",
        &a.total_sessions_30d.to_string(),
        &a.total_tokens_30d.to_string(),
        &a.remote_tokens_30d.to_string(),
        &format!("{:.2}", a.api_equivalent_usd_30d),
        &format!("{:.2}", a.period_subscription_usd),
        &cost(
            (a.total_sessions_30d > 0 && a.period_subscription_usd > 0.0)
                .then(|| a.period_subscription_usd / a.total_sessions_30d as f64),
        ),
        &pct(a.roi_multiplier),
        &pct(a.overall_utilization_pct),
        &format!("{:.1}", a.total_utilized_usd),
        &format!("{:.1}", a.total_idle_usd),
    ]);
    for p in &a.by_provider {
        row(&[
            "provider",
            p.provider.as_str(),
            &p.provider_name,
            "",
            &p.sessions.to_string(),
            &p.tokens.to_string(),
            &p.remote_tokens.to_string(),
            &format!("{:.2}", p.api_usd),
            &format!("{:.2}", p.period_subscription_usd),
            &cost(p.cost_per_session_usd),
            &pct(p.roi_multiplier),
            &pct(p.utilization_pct),
            &format!("{:.1}", p.utilized_usd),
            &format!("{:.1}", p.idle_usd),
            &p.status,
            &p.active_days.to_string(),
        ]);
    }
    for acc in &a.by_account {
        row(&[
            "account",
            acc.provider.as_str(),
            &acc.label,
            "",
            "",
            "",
            "",
            "",
            &format!("{:.2}", acc.period_subscription_usd),
            "",
            "",
            &pct(acc.utilization_pct),
            &format!("{:.1}", acc.utilized_usd),
            &format!("{:.1}", acc.idle_usd),
            &acc.status,
            &acc.active_days.to_string(),
            &acc.account_id,
            &acc.tier_label,
            acc.email.as_deref().unwrap_or(""),
            &format!("{:.2}", acc.monthly_subscription_usd),
            &acc.tracked_days.to_string(),
            &acc.full_burn_weeks.to_string(),
            &acc.is_estimated.to_string(),
            &format!("{:.1}", acc.total_burned_pct),
            &format!("{:.1}", acc.expected_pct),
        ]);
    }
    for m in &a.top_models {
        row(&[
            "model",
            m.provider.as_str(),
            &m.model,
            m.speed_tier.as_deref().unwrap_or("Standard"),
            "0",
            &m.tokens.to_string(),
            "0",
            &format!("{:.2}", m.api_usd),
        ]);
    }
    for p in &a.top_projects {
        row(&[
            "project",
            p.provider.as_str(),
            &p.project,
            "",
            &p.sessions.to_string(),
            &p.tokens.to_string(),
            "0",
            &format!("{:.2}", p.api_usd),
        ]);
    }
    for b in &a.chart_buckets {
        row(&[
            "series",
            &b.granularity,
            &b.key,
            "",
            "0",
            &b.tokens.to_string(),
            "0",
            &format!("{:.2}", b.api_usd),
        ]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::models::{AccountUsageLedger, DailyQuotaDelta};

    struct TranscriptFixture(PathBuf);

    impl TranscriptFixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("nocap-analytics-{}", uuid::Uuid::new_v4())))
        }

        fn write(&self, relative: &str, data: &str) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            path
        }
    }

    impl Drop for TranscriptFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn synthetic_transcript_refresh_timing() {
        use std::io::Write;
        let fixture = TranscriptFixture::new();
        let usage = r#"{"cwd":"/fixture","timestamp":"2026-12-02T12:00:00Z","message":{"usage":{"output_tokens":10}}}"#;
        let output = format!(
            r#"{{"cwd":"/fixture","type":"tool_result","content":"{}"}}"#,
            "x".repeat(3900)
        );
        let transcript = format!("{usage}\n{output}\n").repeat(64);
        for n in 0..32 {
            fixture.write(&format!(".claude/projects/example/{n}.jsonl"), &transcript);
        }
        let active = fixture.write(".claude/projects/example/active.jsonl", usage);
        let now = fixture_now();
        let start = Instant::now();
        let mut cache = TranscriptCache::default();
        let cold = cache.scan(&fixture.0, now, None);
        let cold_time = start.elapsed();
        let start = Instant::now();
        let warm = cache.scan(&fixture.0, now, Some(35));
        let warm_time = start.elapsed();
        let mut f = fs::OpenOptions::new().append(true).open(active).unwrap();
        writeln!(f, "\n{usage}\n{output}").unwrap();
        let start = Instant::now();
        let changed = cache.scan(&fixture.0, now, Some(35));
        let changed_time = start.elapsed();
        let read = |days: &BTreeMap<String, DailyArchive>| {
            days["2026-12-02"].providers[&ProviderKind::Claude].local_tokens
        };
        assert_eq!(read(&cold), (32 * 64 + 1) * 10);
        assert_eq!(read(&warm), read(&cold));
        assert_eq!(read(&changed), read(&warm) + 10);
        assert_eq!(cache.parses, 34);
        let history = PersistedAnalyticsHistory {
            days: changed,
            ..Default::default()
        };
        for range in [
            AnalyticsRange::Days30,
            AnalyticsRange::Days90,
            AnalyticsRange::Days365,
            AnalyticsRange::Days1095,
            AnalyticsRange::All,
        ] {
            let start = Instant::now();
            let report = report_from_history(
                &Default::default(),
                range,
                0.0,
                &HashMap::new(),
                &[],
                now,
                &history,
            );
            let elapsed = start.elapsed();
            assert_eq!(report.total_tokens_30d, read(&warm) + 10);
            eprintln!("{} report from daily archive: {elapsed:?}", range.as_str());
        }
        eprintln!(
            "synthetic scan (97 files): cold {cold_time:?}, unchanged {warm_time:?}, ~4 KB append {changed_time:?}"
        );
    }

    #[test]
    fn cached_transcripts_match_cold_reports_for_every_range() {
        let fixture = TranscriptFixture::new();
        let now = fixture_now();
        let mut log = String::new();
        for (ago, tokens) in [(1200, 1), (400, 2), (150, 4), (45, 8), (0, 16)] {
            let ts = now - Duration::days(ago);
            let tokens = tokens * 1_000_000;
            log += &format!(
                r#"{{"timestamp":"{}","message":{{"id":"id-{ago}","usage":{{"input_tokens":{tokens}}}}}}}"#,
                ts.to_rfc3339()
            );
            log.push('\n');
        }
        fixture.write(".claude/projects/example/history.jsonl", &log);
        let mut cache = TranscriptCache::default();
        // A short initial scan must cache even the out-of-range events in this file.
        let short = cache.scan(&fixture.0, now, Some(35));
        assert_eq!(short.len(), 1);
        let cold = TranscriptCache::default().scan(&fixture.0, now, None);
        for (range, expected) in [
            (AnalyticsRange::Days30, 16),
            (AnalyticsRange::Days90, 24),
            (AnalyticsRange::Days365, 28),
            (AnalyticsRange::Days1095, 30),
            (AnalyticsRange::All, 31),
            (AnalyticsRange::Days30, 16),
        ] {
            let days = cache.scan(&fixture.0, now, None);
            assert_eq!(cache.parses, 1);
            let report = |days| {
                let history = PersistedAnalyticsHistory {
                    days,
                    ..Default::default()
                };
                report_from_history(
                    &Default::default(),
                    range,
                    0.0,
                    &HashMap::new(),
                    &[],
                    now,
                    &history,
                )
            };
            let actual = report(days);
            assert_eq!(actual.total_tokens_30d, expected * 1_000_000);
            assert_eq!(actual.api_equivalent_usd_30d, expected as f64 * 3.0);
            assert_eq!(
                actual.total_sessions_30d,
                usize::from(range == AnalyticsRange::All)
            );
            assert_eq!(actual.daily_14d.last().unwrap().tokens, 16_000_000);
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&report(cold.clone())).unwrap()
            );
        }
    }

    #[test]
    fn same_mtime_append_reparses_only_the_changed_file_and_prunes_deleted_files() {
        use std::io::Write;
        let fixture = TranscriptFixture::new();
        let active = fixture.write(
            ".claude/projects/example/active.jsonl",
            r#"{"cwd":"/fixture/app"}"#,
        );
        let other = fixture.write(".claude/projects/example/subagents/other.jsonl",
            r#"{"timestamp":"2026-12-06T00:00:00Z","message":{"id":"shared","usage":{"input_tokens":20}}}"#);
        let mut cache = TranscriptCache::default();
        let now = fixture_now();
        let totals = |cache: &mut TranscriptCache| {
            let days = cache.scan(&fixture.0, now, None);
            let p = &days["2026-12-06"].providers[&ProviderKind::Claude];
            (p.local_tokens, p.sessions)
        };
        assert_eq!(totals(&mut cache), (20, 0));
        assert_eq!(cache.parses, 2);
        let mut file = fs::OpenOptions::new().append(true).open(active).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        writeln!(file).unwrap();
        let revision = r#"{"timestamp":"2026-12-06T01:00:00Z","message":{"id":"shared","usage":{"input_tokens":40}}}"#;
        writeln!(file, "{revision}").unwrap();
        file.set_modified(modified).unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
        assert_eq!(totals(&mut cache), (40, 1));
        assert_eq!(cache.parses, 3);
        assert!(cache.shared_ids.contains("shared"));
        fs::remove_file(other).unwrap();
        assert_eq!(totals(&mut cache), (40, 1));
        assert_eq!(cache.parses, 3);
        assert_eq!(cache.files.len(), 1);
        assert!(cache.shared_ids.is_empty());
    }

    #[test]
    fn cached_cutoffs_keep_session_attribution_and_antigravity_estimates() {
        let fixture = TranscriptFixture::new();
        let codex = ProviderKind::Codex;
        let claude = ProviderKind::Claude;
        let ag = ProviderKind::Antigravity;
        fixture.write(".codex/sessions/mixed.jsonl", r#"{"type":"session_meta","timestamp":"2026-11-01T08:00:00Z","payload":{"cwd":"/tmp/old"}}
{"type":"event_msg","timestamp":"2026-11-01T11:59:59Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":60}}}}
{"type":"event_msg","timestamp":"2026-11-01T12:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":90}}}}
{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":100}}}}"#);
        fixture.write(".claude/projects/test/mixed.jsonl", r#"{"timestamp":"2026-10-31T00:00:00Z","message":{"id":"turn","usage":{"input_tokens":100}}}
{"cwd":"/tmp/chosen"}
{"timestamp":"2026-11-01T11:00:00Z","message":{"id":"turn","usage":{"input_tokens":80}}}
{"timestamp":"2026-11-01T12:00:00Z","cwd":"/tmp/chosen","message":{"id":"turn","us\u0061ge":{"input_tokens":70}}}
{"timestamp":"2026-11-01T11:59:59Z","message":{"usage":{"input_tokens":9}}}
{"timestamp":"2026-11-01T12:00:00Z","message":{"usage":{"input_tokens":5}}}"#);
        let path = fixture.write(
            ".gemini/antigravity/brain/a/.system_generated/logs/transcript.jsonl",
            r#"{"created_at":"2026-11-01T11:59:59Z","model":"gemini-old","cache_write_tokens":27}"#,
        );
        let mtime_day = DateTime::<Utc>::from(fs::metadata(path).unwrap().modified().unwrap())
            .date_naive()
            .to_string();
        let mut cache = TranscriptCache::default();
        let now = fixture_now();
        let all = cache.scan(&fixture.0, now, None);
        assert_eq!(all["2026-10-31"].providers[&claude].local_tokens, 100);
        assert_eq!(all["2026-11-01"].providers[&ag].local_tokens, 27);
        assert_eq!(all["2026-11-01"].providers[&codex].local_tokens, 100);
        let clipped = cache.scan(&fixture.0, now, Some(35));
        let day = &clipped["2026-11-01"];
        assert_eq!(cache.parses, 3);
        assert_eq!(
            (
                day.providers[&codex].local_tokens,
                day.providers[&codex].sessions
            ),
            (40, 1)
        );
        assert_eq!(day.projects["claude|chosen"].sessions, 1);
        assert_eq!(day.providers[&claude].local_tokens, 75);
        let estimate = &clipped[&mtime_day].providers[&ag];
        assert_eq!((estimate.local_tokens, estimate.sessions), (500, 1));
    }

    #[test]
    fn mtime_eligibility_and_undated_codex_turns_follow_each_refresh() {
        let fixture = TranscriptFixture::new();
        let path = fixture.write(".codex/sessions/undated.jsonl", r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":10}}}}"#);
        let old = SystemTime::now() - std::time::Duration::from_secs(40 * 86400);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let now = fixture_now();
        let mut cache = TranscriptCache::default();
        assert!(cache.scan(&fixture.0, now, Some(35)).is_empty());
        assert_eq!(cache.parses, 0);
        for offset in [0, 1] {
            let date = now + Duration::days(offset);
            let days = cache.scan(&fixture.0, date, None);
            let p = &days[&date.date_naive().to_string()].providers[&ProviderKind::Codex];
            assert_eq!((p.local_tokens, p.sessions), (10, 1));
            assert_eq!(cache.parses, 1);
            assert!(cache.scan(&fixture.0, date, Some(35)).is_empty());
        }
    }

    fn fixture_now() -> DateTime<Utc> {
        "2026-12-06T12:00:00Z".parse().unwrap() // Sunday
    }

    fn account(id: &str, monthly: f64) -> AccountAnalyticsInput {
        AccountAnalyticsInput {
            account_id: id.into(),
            label: id.into(),
            email: None,
            provider: ProviderKind::Codex,
            tier_label: "Test plan".into(),
            monthly_subscription_usd: monthly,
            weekly_capacity_tokens: 0,
        }
    }

    fn ledger(deltas: &[(i64, f64)]) -> AccountUsageLedger {
        AccountUsageLedger {
            provider: ProviderKind::Codex,
            last_weekly_used_pct: None,
            last_weekly_resets_at: None,
            seed_used_pct: 0.0,
            seed_window_resets_at: None,
            daily_deltas: deltas
                .iter()
                .map(|&(ago, delta)| DailyQuotaDelta {
                    date: (fixture_now().date_naive() - Duration::days(ago)).to_string(),
                    used_pct_delta: delta,
                })
                .collect(),
        }
    }

    fn fixture_report(
        history: &mut PersistedAnalyticsHistory,
        store: &PersistedStore,
        inputs: &[AccountAnalyticsInput],
        range: AnalyticsRange,
    ) -> UsageAnalytics {
        let mut subs = HashMap::new();
        for input in inputs {
            *subs.entry(input.provider).or_default() += input.monthly_subscription_usd;
        }
        let now = fixture_now();
        merge_account_history(history, store, inputs, now.date_naive());
        report_from_history(store, range, subs.values().sum(), &subs, inputs, now, history)
    }

    #[test]
    fn over_utilized_account_caps_dollars_at_the_subscription_price() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("over".into(), ledger(&[(6, 65.0), (1, 75.0)]));
        let report = fixture_report(
            &mut Default::default(),
            &store,
            &[account("over", 500.0)],
            AnalyticsRange::Days30,
        );
        let a = &report.by_account[0];
        assert_eq!((a.tracked_days, a.active_days, a.full_burn_weeks), (7, 2, 1));
        assert_eq!((a.expected_pct, a.total_burned_pct), (100.0, 140.0));
        assert_eq!(a.utilization_pct, Some(140.0));
        assert_eq!((a.utilized_usd, a.idle_usd), (500.0, 0.0));
        assert_eq!(a.status, "over_utilized");
        assert!(!a.is_estimated);
    }

    #[test]
    fn under_utilized_account_splits_the_paid_dollars() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("under".into(), ledger(&[(6, 10.0), (0, 25.0)]));
        let report = fixture_report(
            &mut Default::default(),
            &store,
            &[account("under", 200.0)],
            AnalyticsRange::Days30,
        );
        let a = &report.by_account[0];
        assert_eq!(a.utilization_pct, Some(35.0));
        assert_eq!((a.utilized_usd, a.idle_usd), (70.0, 130.0));
        assert_eq!(a.status, "under_used");
    }

    #[test]
    fn provider_weights_by_subscription_and_counts_distinct_activity_dates() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("a".into(), ledger(&[(6, 70.0), (0, 30.0)]));
        store.usage_ledger.insert("b".into(), ledger(&[(6, 20.0), (0, 30.0)]));
        let mut history = PersistedAnalyticsHistory::default();
        for ago in [0, 4] {
            let day = (fixture_now().date_naive() - Duration::days(ago)).to_string();
            history
                .days
                .entry(day)
                .or_default()
                .providers
                .entry(ProviderKind::Codex)
                .or_default()
                .sessions = 1;
        }
        let report = fixture_report(
            &mut history,
            &store,
            &[account("b", 200.0), account("a", 500.0)],
            AnalyticsRange::Days30,
        );
        let p = &report.by_provider[0];
        assert_eq!(p.utilization_pct, Some(85.7));
        assert_eq!((p.utilized_usd, p.idle_usd, p.active_days), (600.0, 100.0, 3));
        assert_eq!(p.status, "well_used");
        assert_eq!(report.by_account[0].account_id, "a");
        assert_eq!(report.overall_utilization_pct, Some(85.7));
        assert_eq!((report.total_utilized_usd, report.total_idle_usd), (600.0, 100.0));
        assert_eq!(report.period_subscription_usd, 700.0);
    }

    #[test]
    fn new_account_is_measuring_and_sorts_after_established_accounts() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("new".into(), ledger(&[(0, 10.0)]));
        store.usage_ledger.insert("established".into(), ledger(&[(6, 5.0)]));
        let mut new = account("new", 20.0);
        new.label = "A, \"quoted\" account".into();
        let report = fixture_report(
            &mut Default::default(),
            &store,
            &[new.clone(), account("established", 0.0)],
            AnalyticsRange::Days30,
        );
        let a = &report.by_account[1];
        assert_eq!(
            (a.account_id.as_str(), a.status.as_str(), a.tracked_days),
            ("new", "measuring", 1)
        );
        assert_eq!(a.expected_pct, 14.3);
        assert!(a.is_estimated);
        let csv = export_analytics_csv(&report);
        assert!(csv.contains("account,codex,\"A, \"\"quoted\"\" account\""));
        store.usage_ledger.remove("established");
        let new_only =
            fixture_report(&mut Default::default(), &store, &[new], AnalyticsRange::Days30);
        assert_eq!(new_only.by_provider[0].status, "measuring");
    }

    #[test]
    fn active_seed_and_weekly_snapshot_never_double_count_or_extrapolate_early_burns() {
        let mut store = PersistedStore::default();
        let mut l = ledger(&[(0, 10.0)]);
        l.seed_used_pct = 75.0;
        l.seed_window_resets_at = Some(fixture_now() + Duration::days(2));
        store.usage_ledger.insert("seeded".into(), l);
        store.accounts.push(serde_json::from_value(serde_json::json!({
            "id": "seeded", "provider":"codex", "source":"manual", "label":"seeded", "enabled":true,
            "windows":[{"id":"weekly", "label":"Weekly", "used_percent":85.0,"window_seconds":604800}]
        })).unwrap());
        let inputs = [account("seeded", 100.0)];
        let report =
            fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30);
        let a = &report.by_account[0];
        assert_eq!(
            (a.utilization_pct, a.total_burned_pct, a.expected_pct),
            (Some(85.0), 85.0, 100.0)
        );
        assert_eq!((a.tracked_days, a.active_days, a.status.as_str()), (1, 1, "well_used"));
        assert!(a.is_estimated);

        store.usage_ledger.clear();
        let snapshot =
            fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30);
        let a = &snapshot.by_account[0];
        assert_eq!((a.utilization_pct, a.active_days), (Some(85.0), 0));
        store.accounts.clear();
        store.usage_ledger.insert("seeded".into(), ledger(&[(0, 90.0)]));
        let early =
            fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30);
        assert_eq!(early.by_account[0].utilization_pct, Some(90.0));
    }

    #[test]
    fn free_plans_use_a_provider_mean_and_missing_data_contributes_no_weight() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("free_a".into(), ledger(&[(6, 50.0)]));
        store.usage_ledger.insert("free_b".into(), ledger(&[(6, 10.0)]));
        let inputs = [account("free_a", 0.0), account("free_b", 0.0), account("paid", 200.0)];
        let report =
            fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30);
        assert_eq!(report.by_provider[0].utilization_pct, Some(30.0));
        assert_eq!(report.overall_utilization_pct, None);
        let unknown = report.by_account.last().unwrap();
        assert_eq!(
            (unknown.utilization_pct, unknown.status.as_str(), unknown.tracked_days),
            (None, "measuring", 0)
        );
        assert_eq!((unknown.utilized_usd, unknown.idle_usd), (0.0, 0.0));
    }

    #[test]
    fn overall_weights_paid_accounts_with_data_across_providers() {
        let mut store = PersistedStore::default();
        let mut claude = account("claude", 200.0);
        claude.provider = ProviderKind::Claude;
        let mut claude_ledger = ledger(&[(6, 50.0)]);
        claude_ledger.provider = claude.provider;
        store.usage_ledger.insert("claude".into(), claude_ledger);
        store.usage_ledger.insert("codex".into(), ledger(&[(6, 100.0)]));
        store.usage_ledger.insert("free".into(), ledger(&[(6, 5.0)]));
        let inputs =
            [claude, account("codex", 500.0), account("free", 0.0), account("unknown", 1000.0)];
        let report =
            fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30);
        assert_eq!(report.by_provider.len(), 2);
        assert_eq!(report.by_provider[0].utilization_pct, Some(100.0));
        assert_eq!(report.by_provider[1].utilization_pct, Some(50.0));
        assert_eq!(report.overall_utilization_pct, Some(85.7));
        assert_eq!((report.total_utilized_usd, report.total_idle_usd), (600.0, 100.0));
    }

    #[test]
    fn cap_outliers_and_count_full_burns_by_iso_week() {
        let mut store = PersistedStore::default();
        store.usage_ledger.insert(
            "many".into(),
            ledger(&[(6, 100.0), (5, 100.0), (4, 100.0), (3, 100.0), (2, 100.0), (1, 100.0)]),
        );
        store.usage_ledger.insert("weeks".into(), ledger(&[(13, 96.0), (6, 95.0)]));
        let report = fixture_report(
            &mut Default::default(),
            &store,
            &[account("many", 200.0), account("weeks", 100.0)],
            AnalyticsRange::Days30,
        );
        let many = &report.by_account[0];
        assert_eq!(
            (many.total_burned_pct, many.utilization_pct, many.full_burn_weeks),
            (600.0, Some(500.0), 1)
        );
        assert_eq!((many.utilized_usd, many.idle_usd), (200.0, 0.0));
        let weeks = &report.by_account[1];
        assert_eq!(
            (weeks.total_burned_pct, weeks.utilization_pct, weeks.full_burn_weeks),
            (191.0, Some(95.5), 2)
        );
    }

    #[test]
    fn v2_history_survives_upgrade_ledger_replay_and_account_removal() {
        let path =
            std::env::temp_dir().join(format!("nocap-fixture-{}.json", uuid::Uuid::new_v4()));
        let local = serde_json::json!({"codex":{
            "local_tokens":400, "local_api_usd":3.0, "sessions":7,
            "fast_tokens":50, "fast_api_usd":1.0, "monthly_sub_usd_snapshot":100.0
        }});
        let v2 = serde_json::json!({
            "schema_version":2, "updated_at":"2026-11-30T00:00:00Z",
            "days":{
                "2026-11-30":{"providers":local,"models":{},"projects":{}},
                "2020-01-01":{"providers":local,"models":{},"projects":{}}
            }
        });
        fs::write(&path, serde_json::to_vec(&v2).unwrap()).unwrap();
        let (mut history, backfill, _) = load_history_archive(&path);
        assert!(!backfill);
        let mut scan = BTreeMap::new();
        let mut shrunk = DailyArchive::default();
        shrunk.providers.entry(ProviderKind::Codex).or_default().local_tokens = 1;
        scan.insert("2026-11-30".into(), shrunk);
        assert!(merge_daily_scan_into_history(
            &mut history,
            scan,
            "2026-12-06",
            &HashMap::new(),
            backfill
        ));

        let inputs = [account("archived", 200.0)];
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("archived".into(), ledger(&[(6, 20.0), (3, 30.0)]));
        assert!(merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        store.usage_ledger.insert("archived".into(), ledger(&[(6, 5.0), (3, 35.0), (0, 10.0)]));
        assert!(merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        assert!(!merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        write_json_atomic_0600(&path, &history).unwrap();
        let (mut restored, backfill, _) = load_history_archive(&path);
        fs::remove_file(path).unwrap();
        assert!(!backfill);
        assert_eq!(restored.schema_version, 3);
        let serialized = serde_json::to_value(&restored).unwrap();
        for day in ["2020-01-01", "2026-11-30"] {
            for field in ["providers", "models", "projects"] {
                assert_eq!(serialized["days"][day][field], v2["days"][day][field]);
            }
        }
        assert_eq!(
            serialized["days"]["2026-11-30"]["accounts"]["archived"]["used_pct_delta"],
            20.0
        );
        assert_eq!(
            serialized["days"]["2026-12-06"]["accounts"]["archived"]["monthly_sub_usd_snapshot"],
            200.0
        );
        for range in [AnalyticsRange::Days365, AnalyticsRange::Days1095, AnalyticsRange::All] {
            let report = fixture_report(&mut restored, &PersistedStore::default(), &[], range);
            let a = &report.by_account[0];
            assert_eq!((a.utilization_pct, a.utilized_usd, a.idle_usd), (Some(65.0), 130.0, 70.0));
            assert_eq!(report.overall_utilization_pct, Some(65.0));
            assert_eq!(
                report.by_provider[0].active_days,
                3 + u32::from(range == AnalyticsRange::All)
            );
        }
    }

    #[test]
    fn long_ranges_apply_cutoffs_and_historical_prices_after_deletion() {
        let mut history = PersistedAnalyticsHistory::default();
        for (ago, delta, price) in
            [(1200, 50.0, 50.0), (400, 90.0, 100.0), (6, 35.0, 200.0), (0, 0.5, 200.0)]
        {
            let key = (fixture_now().date_naive() - Duration::days(ago)).to_string();
            history.days.entry(key).or_default().accounts.insert(
                "old".into(),
                DailyAccountArchive {
                    provider: ProviderKind::Claude,
                    used_pct_delta: Some(delta),
                    monthly_sub_usd_snapshot: Some(price),
                },
            );
        }
        for (range, days, burn, active, period) in [
            (AnalyticsRange::Days365, 7, 35.5, 1, (358.0 * 100.0 + 7.0 * 200.0) / 30.4375),
            (
                AnalyticsRange::from_str_lossy(Some("3y")),
                401,
                125.5,
                2,
                (694.0 * 50.0 + 394.0 * 100.0 + 7.0 * 200.0) / 30.4375,
            ),
            (
                AnalyticsRange::All,
                1201,
                175.5,
                3,
                (800.0 * 50.0 + 394.0 * 100.0 + 7.0 * 200.0) / 30.4375,
            ),
        ] {
            let report = fixture_report(&mut history, &Default::default(), &[], range);
            let a = &report.by_account[0];
            assert_eq!((a.tracked_days, a.total_burned_pct, a.active_days), (days, burn, active));
            assert_eq!(a.period_subscription_usd, round1(period));
            assert_eq!(report.by_provider[0].period_subscription_usd, a.period_subscription_usd);
        }
    }

    #[test]
    fn model_pricing_covers_2026_models_and_legacy_tiers() {
        assert_eq!(
            model_pricing_per_million(ProviderKind::Codex, "gpt-6.2-astra"),
            (8.0, 40.0, 0.40, 8.0)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Codex, "gpt-6.1-sol"),
            (2.0, 10.0, 0.10, 2.0)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Claude, "claude-opus-5-5"),
            (4.0, 20.0, 0.4, 5.0)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Claude, "claude-fable-5-2"),
            (8.0, 40.0, 0.8, 10.0)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Claude, "claude-opus-4-1"),
            (15.0, 75.0, 1.5, 18.75)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Antigravity, "gemini-4-neon-xhigh"),
            (3.0, 15.0, 0.15, 3.0)
        );
        assert_eq!(
            model_pricing_per_million(ProviderKind::Antigravity, "gemini-4-hydrogen-tiered-high"),
            (1.5, 7.5, 0.075, 1.875)
        );
    }

    #[test]
    fn speed_tier_multipliers_apply_fast_and_ultrafast_correctly() {
        assert_eq!(codex_tier_multiplier("priority"), (2.0, Some("Fast 2×")));
        assert_eq!(codex_tier_multiplier("ultrafast"), (3.0, Some("Ultrafast 3×")));
        assert_eq!(codex_tier_multiplier("flex"), (0.5, Some("Flex 0.5×")));
        assert_eq!(codex_tier_multiplier("default"), (1.0, None));

        assert_eq!(
            claude_speed_multiplier(Some("fast"), Some("standard"), Some("global")),
            (2.0, Some("Fast 2×"))
        );
        let (us_fast, lbl) = claude_speed_multiplier(Some("fast"), None, Some("us"));
        assert!((us_fast - 2.2).abs() < 1e-6);
        assert_eq!(lbl, Some("Fast 2×"));
    }

    #[test]
    fn codex_per_turn_delta_tracks_mid_session_model_and_tier_switches() {
        let log = r#"{"timestamp":"2026-12-02T01:00:00Z","type":"session_meta","payload":{"cwd":"/Users/dev/my-app"}}
{"timestamp":"2026-12-02T01:00:01Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-6.2-astra","service_tier":"priority"}}}
{"timestamp":"2026-12-02T01:00:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":1000000},"last_token_usage":{"input_tokens":100000}}}}
{"timestamp":"2026-12-02T01:00:11Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":1000000},"last_token_usage":{"input_tokens":100000}}}}
{"timestamp":"2026-12-02T01:01:00Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-6.2-sol","service_tier":"ultrafast"}}}
{"timestamp":"2026-12-02T01:01:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":2000000},"last_token_usage":{"input_tokens":300000}}}}
"#;
        let (cwd, day, deltas) =
            parse_codex_rollout_reader(std::io::Cursor::new(log.as_bytes()), None, "2026-12-02");
        assert_eq!(cwd.as_deref(), Some("/Users/dev/my-app"));
        assert_eq!(day.as_deref(), Some("2026-12-02"));
        // Duplicate token_count line must be deduplicated -> exactly 2 turns
        assert_eq!(deltas.len(), 2);
        // Turn 1: 1M fresh input on gpt-6.2-astra ($8/M) * Fast 2x = $16.00
        assert_eq!(deltas[0].model, "gpt-6.2-astra");
        assert_eq!(deltas[0].speed_tier, Some("Fast 2×"));
        assert!((deltas[0].usd - 16.0).abs() < 1e-6);
        // Turn 2: 1M fresh input on gpt-6.2-sol ($2/M) * long-context (>272k -> 2x) * Ultrafast 3x = $12.00
        assert_eq!(deltas[1].model, "gpt-6.2-sol");
        assert_eq!(deltas[1].speed_tier, Some("Ultrafast 3×"));
        assert!((deltas[1].usd - 12.0).abs() < 1e-6);
    }

    #[test]
    fn history_merge_preserves_past_days_when_logs_are_deleted() {
        let mut hist = PersistedAnalyticsHistory::default();
        let mut old_day = DailyArchive::default();
        old_day.providers.insert(
            ProviderKind::Claude,
            DailyProviderArchive {
                local_tokens: 500_000_000,
                local_api_usd: 250.0,
                sessions: 12,
                fast_tokens: 0,
                fast_api_usd: 0.0,
                monthly_sub_usd_snapshot: Some(100.0),
            },
        );
        hist.days.insert("2026-11-10".into(), old_day);

        // Simulate Claude rotating old logs -> fresh scan sees only 50M tokens on 2026-11-10
        let mut fresh = BTreeMap::new();
        let mut shrunk_day = DailyArchive::default();
        shrunk_day.providers.insert(
            ProviderKind::Claude,
            DailyProviderArchive {
                local_tokens: 50_000_000,
                local_api_usd: 25.0,
                sessions: 2,
                fast_tokens: 0,
                fast_api_usd: 0.0,
                monthly_sub_usd_snapshot: None,
            },
        );
        fresh.insert("2026-11-10".into(), shrunk_day);

        merge_daily_scan_into_history(&mut hist, fresh, "2026-12-02", &HashMap::new(), false);
        let kept = hist.days.get("2026-11-10").unwrap().providers.get(&ProviderKind::Claude).unwrap();
        assert_eq!(kept.local_tokens, 500_000_000);
        assert_eq!(kept.sessions, 12);
    }

    #[test]
    fn remote_cost_uses_observed_local_rate_including_fast_tiers() {
        // User's local Codex mixed Fast/Ultrafast rate is $1.20/M (1B tokens = $1,200)
        let usd = remote_provider_cost_usd(
            ProviderKind::Codex,
            1_000_000_000,
            Some((2_000_000_000, 2_400.0)),
        );
        assert!((usd - 1200.0).abs() < 1.0, "Expected ~$1200, got {usd}");
    }
}
