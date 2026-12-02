use crate::{
    models::{PersistedStore, ProviderKind},
    store::{history_archive_path, write_json_atomic_0600},
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Instant,
};

const HISTORY_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnalyticsRange {
    Days30,
    Days90,
    Days365,
    All,
}

impl AnalyticsRange {
    pub fn from_str_lossy(raw: Option<&str>) -> Self {
        match raw.unwrap_or("30d").trim().to_ascii_lowercase().as_str() {
            "90d" | "90" | "3m" => Self::Days90,
            "365d" | "365" | "1y" | "year" => Self::Days365,
            "all" | "max" | "3y" | "lifetime" => Self::All,
            _ => Self::Days30,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::Days365 => "365d",
            Self::All => "all",
        }
    }

    pub fn lookback_days(&self) -> Option<i64> {
        match self {
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::All => None,
        }
    }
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

#[derive(Debug, Clone, Serialize)]
pub struct UsageAnalytics {
    pub generated_at: DateTime<Utc>,
    pub range: String,
    pub period_days: u32,
    pub billed_months: f64,
    pub total_tokens_30d: u64,
    pub api_equivalent_usd_30d: f64,
    pub monthly_subscription_usd: f64,
    pub period_subscription_usd: f64,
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
    providers: HashMap<ProviderKind, DailyProviderArchive>,
    #[serde(default)]
    models: HashMap<String, DailyModelArchive>,
    #[serde(default)]
    projects: HashMap<String, DailyProjectArchive>,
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

fn load_history_archive(path: &Path) -> (PersistedAnalyticsHistory, bool) {
    if !path.exists() {
        return (PersistedAnalyticsHistory::default(), true);
    }
    match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<PersistedAnalyticsHistory>(&raw) {
            Ok(parsed) => {
                let needs_full_backfill =
                    parsed.schema_version < HISTORY_SCHEMA_VERSION || parsed.days.is_empty();
                if needs_full_backfill {
                    // Upgrade schema cleanly while keeping any pre-existing older days that may no longer be on disk
                    let mut upgraded = parsed;
                    upgraded.schema_version = HISTORY_SCHEMA_VERSION;
                    (upgraded, true)
                } else {
                    (parsed, false)
                }
            }
            Err(e) => {
                tracing::warn!("Failed to parse history.json: {e}; rebuilding from local logs");
                (PersistedAnalyticsHistory::default(), true)
            }
        },
        Err(_) => (PersistedAnalyticsHistory::default(), true),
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
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    speed_multiplier: f64,
    long_context_codex: bool,
) -> f64 {
    let (in_p, out_p, cr_p, cw_p) = model_pricing_per_million(provider, model);
    let (in_lc, out_lc) = if long_context_codex { (2.0, 1.5) } else { (1.0, 1.0) };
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
    if let Some((prefix, tail)) = s.rsplit_once('-') {
        if tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit()) {
            return prefix.to_owned();
        }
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

fn collect_jsonl_files(
    root: &Path,
    max_depth: usize,
    cutoff_secs: Option<u64>,
    out: &mut Vec<(PathBuf, std::time::SystemTime)>,
) {
    if max_depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let now_sys = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files(&p, max_depth - 1, cutoff_secs, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            if let Ok(meta) = fs::metadata(&p) {
                if let Ok(mtime) = meta.modified() {
                    if let Some(limit) = cutoff_secs {
                        if let Ok(age) = now_sys.duration_since(mtime) {
                            if age.as_secs() > limit {
                                continue;
                            }
                        }
                    }
                    out.push((p, mtime));
                }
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
    day_key: String,
    model: String,
    speed_tier: Option<&'static str>,
    is_fast_tier: bool,
    tokens: u64,
    usd: f64,
}

/// Parses a Codex rollout JSONL stream per-turn, tracking mid-session `model` and `service_tier`
/// (`default` / `priority` / `ultrafast` / `flex`) switches as well as >272K long-context turns.
fn parse_codex_rollout_reader<R: BufRead>(
    reader: R,
    cutoff_utc: Option<DateTime<Utc>>,
    fallback_day: &str,
) -> (Option<String>, Option<String>, Vec<CodexTurnDelta>) {
    let mut cwd: Option<String> = None;
    let mut session_day: Option<String> = None;
    let mut cur_model = "gpt-6-codex".to_owned();
    let mut cur_tier = "default".to_owned();
    let mut prev_total: u64 = 0;
    let mut prev_in: u64 = 0;
    let mut prev_cached: u64 = 0;
    let mut prev_out: u64 = 0;
    let mut deltas = Vec::new();

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("\"token_count\"")
            && !line.contains("\"session_meta\"")
            && !line.contains("\"turn_context\"")
            && !line.contains("\"thread_settings_applied\"")
        {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };

        let event_ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));

        if session_day.is_none() {
            if let Some(ts) = event_ts {
                session_day = Some(ts.format("%Y-%m-%d").to_string());
            }
        }

        let top_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = v.get("payload").unwrap_or(&v);
        let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

        if cwd.is_none() {
            if let Some(c) = payload.get("cwd").and_then(Value::as_str) {
                cwd = Some(c.to_owned());
            }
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
            let outp = tot.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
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

            if let (Some(cut), Some(ts)) = (cutoff_utc, event_ts) {
                if ts < cut {
                    continue;
                }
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
                    d_fresh,
                    d_out,
                    d_cached,
                    0,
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

            deltas.push(CodexTurnDelta {
                day_key,
                model: cur_model.clone(),
                speed_tier: tier_label,
                is_fast_tier,
                tokens: d_tt,
                usd,
            });
        }
    }

    (cwd, session_day, deltas)
}

/// Scans local Claude, Codex, and Antigravity logs into daily rollups.
/// When `lookback_days` is `None`, scans full on-disk history for initial archive backfill.
fn scan_local_logs_by_day(
    now: DateTime<Utc>,
    lookback_days: Option<i64>,
) -> BTreeMap<String, DailyArchive> {
    let mut days: BTreeMap<String, DailyArchive> = BTreeMap::new();
    let cutoff_utc = lookback_days.map(|d| now - Duration::days(d));
    let cutoff_secs = lookback_days.map(|d| ((d + 2) as u64) * 86_400);
    let fallback_day = now.format("%Y-%m-%d").to_string();

    let Some(home) = dirs::home_dir() else {
        return days;
    };

    // 1. Scan Claude Code JSONL logs (~/.claude/projects/*/*.jsonl AND */subagents/*.jsonl)
    let mut claude_files = Vec::new();
    collect_jsonl_files(&home.join(".claude/projects"), 5, cutoff_secs, &mut claude_files);
    claude_files.sort_by(|a, b| b.1.cmp(&a.1));

    struct ClaudeTurn {
        proj: String,
        model: String,
        speed_tier: Option<&'static str>,
        is_fast_tier: bool,
        day_key: String,
        total: u64,
        output: u64,
        usd: f64,
    }
    let mut claude_turns_by_id: HashMap<String, ClaudeTurn> = HashMap::new();
    let mut claude_turns_no_id: Vec<ClaudeTurn> = Vec::new();
    let mut claude_sessions_by_day: HashMap<String, usize> = HashMap::new();
    let mut claude_proj_sessions_by_day: HashMap<(String, String), usize> = HashMap::new();

    for (path, _) in claude_files.iter().take(2000) {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let is_subagent = path.components().any(|c| c.as_os_str() == "subagents");
        let reader = BufReader::new(file);
        let mut cwd: Option<String> = None;
        let mut first_turn_day: Option<String> = None;

        for line in reader.lines().map_while(Result::ok) {
            if !line.contains("\"usage\"") && !line.contains("\"cwd\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if cwd.is_none() {
                if let Some(c) = v.get("cwd").and_then(Value::as_str) {
                    cwd = Some(c.to_owned());
                }
            }
            let Some(ts_str) = v.get("timestamp").and_then(Value::as_str) else {
                continue;
            };
            let Ok(ts) = DateTime::parse_from_rfc3339(ts_str) else {
                continue;
            };
            let ts_utc = ts.with_timezone(&Utc);
            if let Some(cut) = cutoff_utc {
                if ts_utc < cut {
                    continue;
                }
            }
            let Some(msg) = v.get("message") else {
                continue;
            };
            let raw_model = msg
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("claude-sonnet");
            if raw_model.starts_with('<') {
                // Skip `<synthetic>` placeholder entries
                continue;
            }
            let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
                continue;
            };
            let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            let cache_read = usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write = usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total = input + output + cache_read + cache_write;
            if total == 0 {
                continue;
            }

            let day_key = ts_utc.format("%Y-%m-%d").to_string();
            if first_turn_day.is_none() {
                first_turn_day = Some(day_key.clone());
            }
            let model = clean_model_name(raw_model);
            let (speed_mult, speed_tier) = claude_speed_multiplier(
                usage.get("speed").and_then(Value::as_str),
                usage.get("service_tier").and_then(Value::as_str),
                usage.get("inference_geo").and_then(Value::as_str),
            );
            let usd = estimate_cost_usd(
                ProviderKind::Claude,
                &model,
                input,
                output,
                cache_read,
                cache_write,
                speed_mult,
                false,
            );
            let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Claude".into());
            let turn = ClaudeTurn {
                proj,
                model,
                speed_tier,
                is_fast_tier: speed_mult >= 1.5,
                day_key,
                total,
                output,
                usd,
            };
            if let Some(mid) = msg.get("id").and_then(Value::as_str) {
                let entry = claude_turns_by_id.get(mid);
                if entry.is_none_or(|prev| turn.output > prev.output || turn.total > prev.total) {
                    claude_turns_by_id.insert(mid.to_owned(), turn);
                }
            } else {
                claude_turns_no_id.push(turn);
            }
        }

        if let Some(day_key) = first_turn_day {
            if !is_subagent {
                *claude_sessions_by_day.entry(day_key.clone()).or_insert(0) += 1;
                let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Claude".into());
                *claude_proj_sessions_by_day
                    .entry((day_key, proj))
                    .or_insert(0) += 1;
            }
        }
    }

    for turn in claude_turns_by_id
        .into_values()
        .chain(claude_turns_no_id.into_iter())
    {
        let day_entry = days.entry(turn.day_key).or_default();
        let pe = day_entry.providers.entry(ProviderKind::Claude).or_default();
        pe.local_tokens = pe.local_tokens.saturating_add(turn.total);
        pe.local_api_usd += turn.usd;
        if turn.is_fast_tier {
            pe.fast_tokens = pe.fast_tokens.saturating_add(turn.total);
            pe.fast_api_usd += turn.usd;
        }

        let mk = model_archive_key(ProviderKind::Claude, &turn.model, turn.speed_tier);
        let me = day_entry.models.entry(mk).or_insert_with(|| DailyModelArchive {
            provider: ProviderKind::Claude,
            model: turn.model.clone(),
            speed_tier: turn.speed_tier.map(str::to_owned),
            tokens: 0,
            api_usd: 0.0,
        });
        me.tokens = me.tokens.saturating_add(turn.total);
        me.api_usd += turn.usd;

        let pk = project_archive_key(ProviderKind::Claude, &turn.proj);
        let pre = day_entry
            .projects
            .entry(pk)
            .or_insert_with(|| DailyProjectArchive {
                provider: ProviderKind::Claude,
                project: turn.proj.clone(),
                tokens: 0,
                api_usd: 0.0,
                sessions: 0,
            });
        pre.tokens = pre.tokens.saturating_add(turn.total);
        pre.api_usd += turn.usd;
    }
    for (day_key, cnt) in claude_sessions_by_day {
        let day_entry = days.entry(day_key).or_default();
        day_entry
            .providers
            .entry(ProviderKind::Claude)
            .or_default()
            .sessions += cnt;
    }
    for ((day_key, proj), cnt) in claude_proj_sessions_by_day {
        let day_entry = days.entry(day_key).or_default();
        let pk = project_archive_key(ProviderKind::Claude, &proj);
        if let Some(pre) = day_entry.projects.get_mut(&pk) {
            pre.sessions += cnt;
        }
    }

    // 2. Scan Codex rollout JSONL logs (~/.codex/sessions/YYYY/MM/DD/*.jsonl), per-turn model & service_tier
    let mut codex_files = Vec::new();
    collect_jsonl_files(&home.join(".codex/sessions"), 5, cutoff_secs, &mut codex_files);
    codex_files.sort_by(|a, b| b.1.cmp(&a.1));

    for (path, _) in codex_files.iter().take(2000) {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let (cwd, session_day, deltas) = parse_codex_rollout_reader(reader, cutoff_utc, &fallback_day);
        if deltas.is_empty() {
            continue;
        }
        let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Codex".into());
        let primary_day = session_day
            .filter(|d| deltas.iter().any(|t| &t.day_key == d))
            .unwrap_or_else(|| deltas[0].day_key.clone());

        for t in deltas {
            let day_entry = days.entry(t.day_key).or_default();
            let pe = day_entry.providers.entry(ProviderKind::Codex).or_default();
            pe.local_tokens = pe.local_tokens.saturating_add(t.tokens);
            pe.local_api_usd += t.usd;
            if t.is_fast_tier {
                pe.fast_tokens = pe.fast_tokens.saturating_add(t.tokens);
                pe.fast_api_usd += t.usd;
            }

            let mk = model_archive_key(ProviderKind::Codex, &t.model, t.speed_tier);
            let me = day_entry.models.entry(mk).or_insert_with(|| DailyModelArchive {
                provider: ProviderKind::Codex,
                model: t.model.clone(),
                speed_tier: t.speed_tier.map(str::to_owned),
                tokens: 0,
                api_usd: 0.0,
            });
            me.tokens = me.tokens.saturating_add(t.tokens);
            me.api_usd += t.usd;

            let pk = project_archive_key(ProviderKind::Codex, &proj);
            let pre = day_entry
                .projects
                .entry(pk)
                .or_insert_with(|| DailyProjectArchive {
                    provider: ProviderKind::Codex,
                    project: proj.clone(),
                    tokens: 0,
                    api_usd: 0.0,
                    sessions: 0,
                });
            pre.tokens = pre.tokens.saturating_add(t.tokens);
            pre.api_usd += t.usd;
        }

        let p_day_entry = days.entry(primary_day).or_default();
        p_day_entry
            .providers
            .entry(ProviderKind::Codex)
            .or_default()
            .sessions += 1;
        let pk = project_archive_key(ProviderKind::Codex, &proj);
        p_day_entry
            .projects
            .entry(pk)
            .or_insert_with(|| DailyProjectArchive {
                provider: ProviderKind::Codex,
                project: proj,
                tokens: 0,
                api_usd: 0.0,
                sessions: 0,
            })
            .sessions += 1;
    }

    // 3. Scan Antigravity transcripts (~/.gemini/antigravity/brain/*/.system_generated/logs/transcript.jsonl)
    let agy_root = home.join(".gemini/antigravity/brain");
    if let Ok(entries) = fs::read_dir(&agy_root) {
        let now_sys = std::time::SystemTime::now();
        let mut agy_files: Vec<(PathBuf, std::time::SystemTime, u64)> = Vec::new();
        for entry in entries.flatten() {
            let transcript = entry.path().join(".system_generated/logs/transcript.jsonl");
            let Ok(meta) = fs::metadata(&transcript) else {
                continue;
            };
            let Ok(mtime) = meta.modified() else {
                continue;
            };
            if let Some(limit) = cutoff_secs {
                if let Ok(age) = now_sys.duration_since(mtime) {
                    if age.as_secs() > limit {
                        continue;
                    }
                }
            }
            agy_files.push((transcript, mtime, meta.len()));
        }
        agy_files.sort_by(|a, b| b.1.cmp(&a.1));

        for (transcript, mtime, file_len) in agy_files.into_iter().take(1500) {
            let Ok(file) = File::open(&transcript) else {
                continue;
            };
            let mtime_day = DateTime::<Utc>::from(mtime).format("%Y-%m-%d").to_string();
            let reader = BufReader::new(file);
            let mut saw_real_tokens = false;
            let mut primary_day: Option<String> = None;

            for line in reader.lines().map_while(Result::ok) {
                if !line.contains("_tokens") {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let input = v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = v
                    .get("cache_read_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_write = v
                    .get("cache_write_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output = v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let total = input + cache_read + cache_write + output;
                if total == 0 {
                    continue;
                }
                let ts_utc = v
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| t.with_timezone(&Utc));
                if let (Some(cut), Some(t)) = (cutoff_utc, ts_utc) {
                    if t < cut {
                        continue;
                    }
                }

                saw_real_tokens = true;
                let day_key = ts_utc
                    .map(|t| t.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| mtime_day.clone());
                if primary_day.is_none() {
                    primary_day = Some(day_key.clone());
                }

                let model_name = clean_model_name(
                    v.get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("gemini-4-neon"),
                );
                let usd = estimate_cost_usd(
                    ProviderKind::Antigravity,
                    &model_name,
                    input,
                    output,
                    cache_read,
                    cache_write,
                    1.0,
                    false,
                );

                let day_entry = days.entry(day_key).or_default();
                let pe = day_entry
                    .providers
                    .entry(ProviderKind::Antigravity)
                    .or_default();
                pe.local_tokens = pe.local_tokens.saturating_add(total);
                pe.local_api_usd += usd;

                let mk = model_archive_key(ProviderKind::Antigravity, &model_name, None);
                let me = day_entry.models.entry(mk).or_insert_with(|| DailyModelArchive {
                    provider: ProviderKind::Antigravity,
                    model: model_name,
                    speed_tier: None,
                    tokens: 0,
                    api_usd: 0.0,
                });
                me.tokens = me.tokens.saturating_add(total);
                me.api_usd += usd;
            }

            if !saw_real_tokens && file_len > 0 {
                let est_tokens = (file_len / 3).max(500);
                let model_name = "gemini-3-pro".to_owned();
                let usd = estimate_cost_usd(
                    ProviderKind::Antigravity,
                    &model_name,
                    (est_tokens * 8) / 10,
                    (est_tokens * 2) / 10,
                    0,
                    0,
                    1.0,
                    false,
                );
                let day_entry = days.entry(mtime_day.clone()).or_default();
                let pe = day_entry
                    .providers
                    .entry(ProviderKind::Antigravity)
                    .or_default();
                pe.local_tokens = pe.local_tokens.saturating_add(est_tokens);
                pe.local_api_usd += usd;
                let mk = model_archive_key(ProviderKind::Antigravity, &model_name, None);
                let me = day_entry.models.entry(mk).or_insert_with(|| DailyModelArchive {
                    provider: ProviderKind::Antigravity,
                    model: model_name,
                    speed_tier: None,
                    tokens: 0,
                    api_usd: 0.0,
                });
                me.tokens = me.tokens.saturating_add(est_tokens);
                me.api_usd += usd;
                primary_day = Some(mtime_day);
            }

            if let Some(day_key) = primary_day {
                days.entry(day_key)
                    .or_default()
                    .providers
                    .entry(ProviderKind::Antigravity)
                    .or_default()
                    .sessions += 1;
            }
        }
    }

    days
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
        {
            if snap > 0.0 {
                last_known = snap;
            }
        }
        total_usd += last_known / 30.4375;
    }
    let months = ((span_days as f64) / 30.4375 * 10.0).round() / 10.0;
    (total_usd, months.max(1.0))
}

fn ensure_fresh_history(
    provider_subs: &HashMap<ProviderKind, f64>,
    sub_sig: (i64, i64, i64, i64, i64, u64),
) -> PersistedAnalyticsHistory {
    static HISTORY_CACHE: OnceLock<
        Mutex<(Instant, (i64, i64, i64, i64, i64, u64), PersistedAnalyticsHistory)>,
    > = OnceLock::new();

    if let Some(lock) = HISTORY_CACHE.get() {
        if let Ok(g) = lock.lock() {
            if g.0.elapsed().as_secs() < 45 && g.1 == sub_sig {
                return g.2.clone();
            }
        }
    }

    let now = Utc::now();
    let today_key = now.format("%Y-%m-%d").to_string();
    let path = history_archive_path();
    let (mut history, needs_full_backfill) = load_history_archive(&path);

    let lookback = if needs_full_backfill { None } else { Some(35) };
    let scanned = scan_local_logs_by_day(now, lookback);
    let changed = merge_daily_scan_into_history(
        &mut history,
        scanned,
        &today_key,
        provider_subs,
        needs_full_backfill,
    );
    if changed {
        if let Err(e) = write_json_atomic_0600(&path, &history) {
            tracing::warn!("Failed to persist history.json: {e}");
        }
    }

    let lock = HISTORY_CACHE.get_or_init(|| Mutex::new((Instant::now(), sub_sig, history.clone())));
    if let Ok(mut g) = lock.lock() {
        *g = (Instant::now(), sub_sig, history.clone());
    }
    history
}

pub fn compute_usage_analytics_for_range(
    store: &PersistedStore,
    range: AnalyticsRange,
    monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>,
    account_weekly_caps: &HashMap<String, (ProviderKind, u64)>,
) -> UsageAnalytics {
    let ledger_total_x10: i64 = store
        .usage_ledger
        .values()
        .map(|l| {
            let inc: f64 = l.daily_deltas.iter().map(|d| d.used_pct_delta).sum();
            ((l.seed_used_pct + inc) * 10.0).round() as i64
        })
        .sum();
    let caps_sum: u64 = account_weekly_caps
        .values()
        .fold(0u64, |acc, &(_, cap)| acc.saturating_add(cap / 1_000_000));
    let sub_sig = (
        (monthly_sub_usd * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Codex).copied().unwrap_or(0.0) * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Claude).copied().unwrap_or(0.0) * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Antigravity).copied().unwrap_or(0.0) * 10.0).round()
            as i64,
        ledger_total_x10,
        caps_sum,
    );

    let history = ensure_fresh_history(provider_subs, sub_sig);
    let now = Utc::now();
    let today = now.date_naive();
    let cutoff_7d_str = (now - Duration::days(7)).format("%Y-%m-%d").to_string();

    // Archive metadata (counts days with actual activity)
    let archive_dates: Vec<&String> = history
        .days
        .iter()
        .filter(|(_, d)| {
            d.providers
                .values()
                .any(|p| p.local_tokens > 0 || p.sessions > 0)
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
    let range_cutoff_str = range_start_date.format("%Y-%m-%d").to_string();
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

    for (day_key, da) in &history.days {
        if *day_key < range_cutoff_str {
            continue;
        }
        for (&prov, p) in &da.providers {
            if p.local_tokens == 0 && p.sessions == 0 {
                continue;
            }
            let e = provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
            e.0 = e.0.saturating_add(p.local_tokens);
            e.1 += p.local_api_usd;
            e.2 += p.sessions;
            e.3 = e.3.saturating_add(p.fast_tokens);
            e.4 += p.fast_api_usd;

            let de = daily_totals.entry(day_key.clone()).or_insert((0, 0.0));
            de.0 = de.0.saturating_add(p.local_tokens);
            de.1 += p.local_api_usd;

            let lp = local_daily_by_provider
                .entry((prov, day_key.clone()))
                .or_insert(0);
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
            let e = project_totals
                .entry((pr.project.clone(), pr.provider))
                .or_insert((0, 0.0, 0));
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

    // Reconcile server-side cross-device quota deltas across the selected range
    let mut server_daily_by_provider: HashMap<(ProviderKind, String), u64> = HashMap::new();
    let mut seed_7d_by_provider: HashMap<ProviderKind, u64> = HashMap::new();

    for (acc_id, ledger) in &store.usage_ledger {
        let Some(&(prov, weekly_cap)) = account_weekly_caps.get(acc_id) else {
            continue;
        };
        if weekly_cap == 0 {
            continue;
        }
        for d in &ledger.daily_deltas {
            if d.date >= range_cutoff_str && d.used_pct_delta > 0.0 {
                let est_tok = ((d.used_pct_delta / 100.0) * weekly_cap as f64).round() as u64;
                let e = server_daily_by_provider
                    .entry((prov, d.date.clone()))
                    .or_insert(0);
                *e = e.saturating_add(est_tok);
            }
        }
        let seed_in_window = ledger
            .seed_window_resets_at
            .map(|r| r > now)
            .unwrap_or(false);
        if ledger.seed_used_pct > 0.0 && seed_in_window {
            let est_seed = ((ledger.seed_used_pct / 100.0) * weekly_cap as f64).round() as u64;
            let e = seed_7d_by_provider.entry(prov).or_insert(0);
            *e = e.saturating_add(est_seed);
        }
    }

    let observed_local_by_provider: HashMap<ProviderKind, (u64, f64)> = provider_totals
        .iter()
        .map(|(&p, &(tok, usd, _, _, _))| (p, (tok, usd)))
        .collect();

    let mut remote_gap_by_provider: HashMap<ProviderKind, u64> = HashMap::new();
    for ((prov, day), server_day_tok) in server_daily_by_provider {
        let local_day_tok = local_daily_by_provider
            .get(&(prov, day.clone()))
            .copied()
            .unwrap_or(0);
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
        .map(
            |(provider, (total_tokens, raw_usd, sessions, fast_tok, fast_usd))| {
                total_fast_tokens = total_fast_tokens.saturating_add(fast_tok);
                total_fast_api_usd += fast_usd;
                let api_usd = (raw_usd * 10.0).round() / 10.0;
                let monthly_sub =
                    (provider_subs.get(&provider).copied().unwrap_or(0.0) * 10.0).round() / 10.0;
                let (period_sub_raw, months) = period_subscription_for_provider(
                    &history,
                    provider,
                    monthly_sub,
                    range,
                    effective_start,
                    today,
                );
                let period_sub = (period_sub_raw * 10.0).round() / 10.0;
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
                    roi_multiplier,
                    net_savings_usd,
                    cost_per_session_usd,
                    sessions,
                    remote_tokens,
                    remote_api_usd,
                    fast_tokens: fast_tok,
                }
            },
        )
        .collect();
    // Default backend order: lowest actual subscription cost per task first
    by_provider.sort_by(|a, b| {
        let ca = a.cost_per_session_usd.unwrap_or(f64::INFINITY);
        let cb = b.cost_per_session_usd.unwrap_or(f64::INFINITY);
        ca.partial_cmp(&cb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.sessions.cmp(&a.sessions))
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
    top_projects.sort_by(|a, b| {
        b.api_usd
            .partial_cmp(&a.api_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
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
    top_models.sort_by(|a, b| {
        b.api_usd
            .partial_cmp(&a.api_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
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
    let net_savings_usd = ((api_equivalent_usd_30d - period_subscription_usd) * 10.0).round() / 10.0;

    UsageAnalytics {
        generated_at: now,
        range: range.as_str().to_owned(),
        period_days,
        billed_months: max_billed_months,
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
        AnalyticsRange::Days365 | AnalyticsRange::All => {
            let mut monthly: BTreeMap<String, (u64, f64)> = BTreeMap::new();
            for (day_key, &(tok, usd)) in daily_totals {
                if day_key.len() >= 7 {
                    let ym = day_key[..7].to_owned();
                    let e = monthly.entry(ym).or_insert((0, 0.0));
                    e.0 = e.0.saturating_add(tok);
                    e.1 += usd;
                }
            }
            // Build contiguous month sequence (up to 12 months for 365d, up to 36 months for All)
            let max_months = if range == AnalyticsRange::Days365 { 12 } else { 36 };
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
    let mut out = String::from("\u{FEFF}"); // UTF-8 BOM for clean Excel / Numbers Korean rendering
    out.push_str("section,provider,name,speed_tier,sessions,tokens,remote_tokens,api_usd,subscription_usd,cost_per_session_usd,roi_multiplier\n");
    out.push_str(&format!(
        "summary,all,{} ({}d),, {},{},{},{:.2},{:.2},{},{}\n",
        a.range,
        a.period_days,
        a.total_sessions_30d,
        a.total_tokens_30d,
        a.remote_tokens_30d,
        a.api_equivalent_usd_30d,
        a.period_subscription_usd,
        if a.total_sessions_30d > 0 && a.period_subscription_usd > 0.0 {
            format!("{:.2}", a.period_subscription_usd / a.total_sessions_30d as f64)
        } else {
            String::new()
        },
        a.roi_multiplier.map(|v| format!("{v:.1}")).unwrap_or_default(),
    ));
    for p in &a.by_provider {
        out.push_str(&format!(
            "provider,{},\"{}\",,{},{},{},{:.2},{:.2},{},{}\n",
            p.provider.as_str(),
            p.provider_name.replace('"', "\"\""),
            p.sessions,
            p.tokens,
            p.remote_tokens,
            p.api_usd,
            p.period_subscription_usd,
            p.cost_per_session_usd.map(|v| format!("{v:.2}")).unwrap_or_default(),
            p.roi_multiplier.map(|v| format!("{v:.1}")).unwrap_or_default(),
        ));
    }
    for m in &a.top_models {
        out.push_str(&format!(
            "model,{},\"{}\",\"{}\",0,{},0,{:.2},,,\n",
            m.provider.as_str(),
            m.model.replace('"', "\"\""),
            m.speed_tier.as_deref().unwrap_or("Standard"),
            m.tokens,
            m.api_usd,
        ));
    }
    for pr in &a.top_projects {
        out.push_str(&format!(
            "project,{},\"{}\",,{},{},0,{:.2},,,\n",
            pr.provider.as_str(),
            pr.project.replace('"', "\"\""),
            pr.sessions,
            pr.tokens,
            pr.api_usd,
        ));
    }
    for b in &a.chart_buckets {
        out.push_str(&format!(
            "series,{},\"{}\",,0,{},0,{:.2},,,\n",
            b.granularity, b.key, b.tokens, b.api_usd
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
