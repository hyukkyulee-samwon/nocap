use crate::{
    models::{AccountRecord, DailyQuotaDelta, PersistedStore, ProviderKind},
    store::{history_archive_path, write_json_atomic_0600},
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
#[cfg(not(test))]
use crate::recap;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow, collections::{BTreeMap, HashMap, HashSet, hash_map::DefaultHasher},
    fs::{self, File}, hash::{Hash, Hasher}, io::{BufRead, BufReader, Seek, SeekFrom},
    ops::Bound, path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}}, time::{Instant, SystemTime},
};

const HISTORY_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnalyticsRange { Days7, Days14, Days30, Days90, Days365, Days1095, All }
impl AnalyticsRange {
    pub fn from_str_lossy(raw: Option<&str>) -> Self {
        match raw.unwrap_or("30d").trim().to_ascii_lowercase().as_str() {
            "7d" | "7" | "1w" => Self::Days7,
            "14d" | "14" | "2w" => Self::Days14,
            "90d" | "90" | "3m" => Self::Days90,
            "365d" | "365" | "1y" | "year" => Self::Days365,
            "1095d" | "1095" | "3y" => Self::Days1095,
            "all" | "max" | "lifetime" => Self::All,
            _ => Self::Days30,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self { Self::Days7 => "7d", Self::Days14 => "14d", Self::Days30 => "30d", Self::Days90 => "90d", Self::Days365 => "365d", Self::Days1095 => "3y", Self::All => "all" }
    }
    pub fn lookback_days(&self) -> Option<i64> {
        match self { Self::Days7 => Some(7), Self::Days14 => Some(14), Self::Days30 => Some(30), Self::Days90 => Some(90), Self::Days365 => Some(365), Self::Days1095 => Some(1095), Self::All => None }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountEfficiencyRow {
    pub account_id: String, pub label: String, pub email: Option<String>,
    pub provider: ProviderKind, pub provider_name: String, pub tier_label: String,
    pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
    pub utilization_pct: Option<f64>, pub utilized_usd: f64, pub idle_usd: f64,
    pub status: String, pub tracked_days: u32, pub active_days: u32,
    pub full_burn_weeks: u32, pub is_estimated: bool, pub total_burned_pct: f64, pub expected_pct: f64,
}

#[derive(Debug, Clone)]
pub struct AccountAnalyticsInput {
    pub account_id: String, pub label: String, pub email: Option<String>,
    pub provider: ProviderKind, pub tier_label: String,
    pub monthly_subscription_usd: f64, pub weekly_capacity_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderSpendRow {
    pub provider: ProviderKind, pub provider_name: String, pub tokens: u64, pub local_tokens: u64,
    pub api_usd: f64, pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
    pub utilization_pct: Option<f64>, pub utilized_usd: f64, pub idle_usd: f64,
    pub active_days: u32, pub status: String, pub roi_multiplier: Option<f64>,
    pub net_savings_usd: f64, pub cost_per_session_usd: Option<f64>, pub sessions: usize,
    pub remote_tokens: u64, pub remote_api_usd: f64, pub fast_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSpendRow { pub project: String, pub provider: ProviderKind, pub tokens: u64, pub api_usd: f64, pub sessions: usize }

#[derive(Debug, Clone, Serialize)]
pub struct ModelSpendRow {
    pub model: String, pub provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub speed_tier: Option<String>,
    pub tokens: u64, pub api_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DailySpendBucket { pub date: String, pub tokens: u64, pub api_usd: f64 }

#[derive(Debug, Clone, Serialize)]
pub struct ChartSpendBucket { pub key: String, pub label: String, pub tokens: u64, pub api_usd: f64, pub granularity: String }

#[derive(Debug, Clone, Default, Serialize)]
pub struct UsageAnalytics {
    pub generated_at: DateTime<Utc>, pub range: String, pub period_days: u32, pub billed_months: f64,
    pub total_tokens_30d: u64, pub api_equivalent_usd_30d: f64,
    pub monthly_subscription_usd: f64, pub period_subscription_usd: f64,
    pub overall_utilization_pct: Option<f64>, pub total_utilized_usd: f64, pub total_idle_usd: f64,
    pub by_account: Vec<AccountEfficiencyRow>, pub roi_multiplier: Option<f64>, pub net_savings_usd: f64,
    pub total_sessions_30d: usize, pub remote_tokens_30d: u64, pub remote_api_usd_30d: f64,
    pub fast_tokens: u64, pub fast_api_usd: f64, pub archive_days: usize, pub archive_since: Option<String>,
    pub by_provider: Vec<ProviderSpendRow>, pub top_projects: Vec<ProjectSpendRow>, pub top_models: Vec<ModelSpendRow>,
    pub daily_14d: Vec<DailySpendBucket>, pub chart_buckets: Vec<ChartSpendBucket>,
}

// Persistent daily history archive (history.json)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
struct DailyProviderArchive {
    local_tokens: u64, local_api_usd: f64, sessions: usize,
    fast_tokens: u64, fast_api_usd: f64, monthly_sub_usd_snapshot: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct DailyModelArchive {
    provider: ProviderKind, model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] speed_tier: Option<String>,
    tokens: u64, api_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct DailyProjectArchive { provider: ProviderKind, project: String, tokens: u64, api_usd: f64, sessions: usize }

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DailyAccountArchive {
    provider: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] used_pct_delta: Option<f64>,
    monthly_sub_usd_snapshot: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct DailyArchive {
    accounts: HashMap<String, DailyAccountArchive>,
    providers: HashMap<ProviderKind, DailyProviderArchive>,
    models: HashMap<String, DailyModelArchive>,
    projects: HashMap<String, DailyProjectArchive>,
}

impl DailyArchive {
    fn codex_tokens(&self) -> u64 {
        self.providers.get(&ProviderKind::Codex).map_or(0, |p| p.local_tokens)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAnalyticsHistory {
    schema_version: u32,
    updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")] codex_complete_until: Option<DateTime<Utc>>,
    #[serde(default)] days: BTreeMap<String, DailyArchive>,
}

impl Default for PersistedAnalyticsHistory {
    fn default() -> Self { Self { schema_version: HISTORY_SCHEMA_VERSION, updated_at: Utc::now(), codex_complete_until: None, days: BTreeMap::new() } }
}

fn load_history_archive(path: &Path) -> (PersistedAnalyticsHistory, bool, bool) {
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Default::default(), true, true),
        Err(e) => { tracing::warn!("Failed to read history.json ({e}); skipping overwrite"); return (Default::default(), false, false); }
    };
    match serde_json::from_slice::<PersistedAnalyticsHistory>(&raw) {
        Ok(p) if p.schema_version > HISTORY_SCHEMA_VERSION => (p, false, false),
        Ok(p) => { let backfill = p.schema_version < 2 || p.days.is_empty(); (p, backfill, true) }
        Err(e) => {
            #[derive(Deserialize)]
            struct Version { schema_version: u32 }
            if serde_json::from_slice::<Version>(&raw).is_ok_and(|v| v.schema_version > HISTORY_SCHEMA_VERSION) {
                return (Default::default(), false, false);
            }
            let bak = path.with_extension(format!("json.corrupt-{}", uuid::Uuid::new_v4().simple()));
            // Another writer may already have replaced the damaged file.
            let ok = history_lock(path, "json.lock").is_ok_and(|_writer| {
                fs::read(path).is_ok_and(|current| current == raw) && fs::rename(path, &bak).is_ok()
            });
            tracing::warn!("Failed to parse history.json ({e}); backup={ok} at {}", bak.display());
            (Default::default(), true, ok)
        }
    }
}

/// Reads an archive without touching it. `None` if it is damaged or from a newer version.
fn read_good_archive(path: &Path) -> Option<PersistedAnalyticsHistory> {
    serde_json::from_slice(&fs::read(path).ok()?).ok().filter(|p: &PersistedAnalyticsHistory| p.schema_version <= HISTORY_SCHEMA_VERSION)
}

fn merge_daily_scan_into_history(
    history: &mut PersistedAnalyticsHistory, scanned: &BTreeMap<String, DailyArchive>,
    today_key: &str, provider_subs: &HashMap<ProviderKind, f64>, force_overwrite: bool,
) -> bool {
    let mut changed = false;
    for (day_key, fresh) in scanned {
        let is_today = day_key == today_key;
        if history.schema_version == 2 && !is_today && history.days.contains_key(day_key) { continue; }
        let better = |nt: u64, ot: u64, ns: usize, os: usize, nu: f64, ou: f64| {
            force_overwrite || is_today || nt > ot || ns > os || (nt == ot && (nu - ou).abs() > 0.05)
        };
        // Only the backed-up repair may lower Codex totals, even on the day of the upgrade.
        let entry = history.days.entry(day_key.clone()).or_default();
        for (&prov, fp) in &fresh.providers {
            let ex = entry.providers.entry(prov).or_default();
            let keep_max = prov == ProviderKind::Codex;
            if keep_max && fp.sessions > ex.sessions { ex.sessions = fp.sessions; changed = true; }
            if (!keep_max || fp.local_tokens >= ex.local_tokens) && better(fp.local_tokens, ex.local_tokens, fp.sessions, ex.sessions, fp.local_api_usd, ex.local_api_usd) {
                let mut next = fp.clone();
                if keep_max { next.sessions = next.sessions.max(ex.sessions); }
                if next.monthly_sub_usd_snapshot.is_none() { next.monthly_sub_usd_snapshot = ex.monthly_sub_usd_snapshot; }
                if *ex != next { *ex = next; changed = true; }
            }
        }
        for (k, fm) in &fresh.models {
            if entry.models.get(k).is_none_or(|ex| ex != fm && (fm.provider != ProviderKind::Codex || fm.tokens >= ex.tokens)
                && better(fm.tokens, ex.tokens, 0, 0, fm.api_usd, ex.api_usd)) {
                entry.models.insert(k.clone(), fm.clone()); changed = true;
            }
        }
        for (k, fp) in &fresh.projects {
            if fp.provider == ProviderKind::Codex && let Some(ex) = entry.projects.get_mut(k) {
                if fp.sessions > ex.sessions { ex.sessions = fp.sessions; changed = true; }
                if fp.tokens > ex.tokens || ((is_today || force_overwrite) && fp.tokens == ex.tokens && fp.api_usd != ex.api_usd) {
                    ex.tokens = fp.tokens; ex.api_usd = fp.api_usd; changed = true;
                }
            } else if entry.projects.get(k).is_none_or(|ex| ex != fp && (force_overwrite || is_today || fp.tokens > ex.tokens || fp.sessions > ex.sessions)) {
                entry.projects.insert(k.clone(), fp.clone()); changed = true;
            }
        }
    }
    if !provider_subs.is_empty() {
        let td = history.days.entry(today_key.to_owned()).or_default();
        for (&prov, &sub) in provider_subs {
            if sub > 0.0 {
                let pe = td.providers.entry(prov).or_default();
                if pe.monthly_sub_usd_snapshot != Some(round1(sub)) { pe.monthly_sub_usd_snapshot = Some(round1(sub)); changed = true; }
            }
        }
    }
    if changed || history.schema_version != HISTORY_SCHEMA_VERSION {
        history.schema_version = HISTORY_SCHEMA_VERSION; history.updated_at = Utc::now(); changed = true;
    }
    changed
}

// Pricing, multipliers, and fast date/string helpers

#[optimize(speed)]
pub fn model_pricing_per_million(provider: ProviderKind, model: &str) -> (f64, f64, f64, f64) {
    type PricingRow = (&'static [&'static str], (f64, f64, f64, f64));
    let m = model.to_ascii_lowercase();
    // (input, output, cache read, 5m cache write), first match wins. Claude, astra and sol checked 2026-12-25
    // against platform.claude.com/docs/en/about-claude/pricing and developers.openai.com/api/docs/pricing.
    const CLAUDE: &[PricingRow] = &[
        (&["fable-5-2"], (8.0, 40.0, 0.2, 10.0)),
        (&["fable-5-1"], (10.0, 50.0, 0.25, 12.5)),
        (&["fable-5"], (10.0, 50.0, 1.0, 12.5)),
        (&["fable"], (8.0, 40.0, 0.2, 10.0)),
        (&["opus-4-1", "opus-4-0", "claude-3-opus"], (15.0, 75.0, 1.5, 18.75)),
        (&["opus-5-5", "opus-5-6"], (4.0, 20.0, 0.2, 5.0)),
        (&["opus"], (5.0, 25.0, 0.5, 6.25)),
        (&["sonnet-5-5", "sonnet-5-6"], (2.0, 10.0, 0.1, 2.5)),
        (&["sonnet-5"], (2.0, 10.0, 0.2, 2.5)),
        (&["haiku-5"], (0.1, 0.5, 0.01, 0.125)), // Prompts up to 100k tokens. Longer ones cost 5x.
        (&["haiku"], (1.0, 5.0, 0.1, 1.25)),
    ];
    const CODEX: &[PricingRow] = &[
        (&["astra"], (8.0, 40.0, 0.40, 10.0)), (&["sol"], (2.0, 10.0, 0.10, 2.5)),
        (&["mini", "spark"], (0.4, 1.6, 0.08, 0.4)), (&["o3-pro", "gpt-5-pro"], (15.0, 60.0, 3.75, 15.0)),
    ];
    const AG: &[PricingRow] = &[
        (&["neon"], (3.0, 15.0, 0.15, 3.0)), (&["hydrogen"], (1.5, 7.5, 0.075, 1.875)), (&["flash"], (0.15, 0.6, 0.04, 0.15)),
    ];
    let pick = |tbl: &[PricingRow], def| tbl.iter().find(|(ks, _)| ks.iter().any(|k| m.contains(k))).map_or(def, |&(_, p)| p);
    match provider {
        ProviderKind::Claude => pick(CLAUDE, (3.0, 15.0, 0.3, 3.75)),
        ProviderKind::Codex => pick(CODEX, (2.0, 10.0, 0.25, 2.0)),
        ProviderKind::Antigravity if ["claude", "opus", "fable", "sonnet", "haiku"].iter().any(|k| m.contains(k)) => pick(CLAUDE, (3.0, 15.0, 0.3, 3.75)),
        ProviderKind::Antigravity => pick(AG, (1.25, 10.0, 0.31, 1.25)),
    }
}

#[optimize(speed)]
pub fn codex_tier_multiplier(tier: &str) -> (f64, Option<&'static str>) {
    match tier.trim().to_ascii_lowercase().as_str() {
        "priority" | "fast" => (2.0, Some("Fast 2×")),
        "ultrafast" => (3.0, Some("Ultrafast 3×")),
        "flex" | "batch" => (0.5, Some("Flex 0.5×")),
        _ => (1.0, None),
    }
}

#[optimize(speed)]
pub fn claude_speed_multiplier(speed: Option<&str>, service_tier: Option<&str>, inference_geo: Option<&str>) -> (f64, Option<&'static str>) {
    let (sp, st) = (speed.unwrap_or("").trim(), service_tier.unwrap_or("").trim());
    let (mut mult, label) = if sp.eq_ignore_ascii_case("fast") || st.eq_ignore_ascii_case("priority") { (2.0, Some("Fast 2×")) }
        else if st.eq_ignore_ascii_case("batch") { (0.5, Some("Batch 0.5×")) }
        else { (1.0, None) };
    if inference_geo.is_some_and(|g| g.trim().eq_ignore_ascii_case("us")) { mult *= 1.1; }
    (mult, label)
}

#[optimize(speed)]
pub(crate) fn estimate_cost_usd(provider: ProviderKind, model: &str, [i, o, cr, cw]: [u64; 4], speed: f64, long_ctx: bool) -> f64 {
    let (ip, op, crp, cwp) = model_pricing_per_million(provider, model);
    let (ilc, olc) = if long_ctx { (2.0, 1.5) } else { (1.0, 1.0) };
    (i as f64 * ip * ilc + o as f64 * op * olc + cr as f64 * crp * ilc + cw as f64 * cwp * ilc) / 1_000_000.0 * speed
}

#[optimize(speed)]
pub(crate) fn clean_model_name(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() { return "unknown".into(); }
    if let Some((prefix, tail)) = s.rsplit_once('-') && tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
        return prefix.to_owned();
    }
    s.to_owned()
}

fn project_name_from_cwd(cwd: Option<&str>) -> Option<String> {
    Path::new(cwd?.trim()).file_name()?.to_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

#[optimize(speed)]
fn parse_ymd(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' { return None; }
    let d = |i: usize| b[i].checked_sub(b'0').filter(|&v| v < 10).map(u32::from);
    NaiveDate::from_ymd_opt((d(0)? * 1000 + d(1)? * 100 + d(2)? * 10 + d(3)?) as i32, d(5)? * 10 + d(6)?, d(8)? * 10 + d(9)?)
}

#[optimize(speed)]
fn ymd_buf(date: NaiveDate) -> [u8; 10] {
    let (y, m, d) = (date.year().clamp(0, 9999) as u32, date.month(), date.day());
    [b'0' + (y / 1000) as u8, b'0' + ((y / 100) % 10) as u8, b'0' + ((y / 10) % 10) as u8, b'0' + (y % 10) as u8,
     b'-', b'0' + (m / 10) as u8, b'0' + (m % 10) as u8, b'-', b'0' + (d / 10) as u8, b'0' + (d % 10) as u8]
}

fn ymd_str(date: NaiveDate) -> String { std::str::from_utf8(&ymd_buf(date)).unwrap().to_owned() }
fn round1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }
fn model_archive_key(p: ProviderKind, m: &str, t: Option<&str>) -> String {
    match t { Some(t) => format!("{}|{m}|{t}", p.as_str()), None => format!("{}|{m}", p.as_str()) }
}
fn project_archive_key(p: ProviderKind, pr: &str) -> String { format!("{}|{pr}", p.as_str()) }

// Targeted streaming serde structs (skip unknown fields with zero heap allocation)

#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeUsage<'a> {
    input_tokens: Option<u64>, output_tokens: Option<u64>, cache_read_input_tokens: Option<u64>, cache_creation_input_tokens: Option<u64>,
    #[serde(borrow)] speed: Option<Cow<'a, str>>, #[serde(borrow)] service_tier: Option<Cow<'a, str>>, #[serde(borrow)] inference_geo: Option<Cow<'a, str>>,
}
#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeMessage<'a> { #[serde(borrow)] id: Option<Cow<'a, str>>, #[serde(borrow)] model: Option<Cow<'a, str>>, #[serde(borrow)] usage: Option<ClaudeUsage<'a>> }
#[derive(Deserialize, Default)] #[serde(default)]
struct ClaudeLine<'a> { #[serde(borrow)] cwd: Option<Cow<'a, str>>, #[serde(borrow)] timestamp: Option<Cow<'a, str>>, #[serde(borrow)] message: Option<ClaudeMessage<'a>> }
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexTokenUsage { input_tokens: Option<u64>, cached_input_tokens: Option<u64>, output_tokens: Option<u64>, total_tokens: Option<u64> }
impl CodexTokenUsage {
    fn counts(&self) -> [u64; 4] {
        let (input, output) = (self.input_tokens.unwrap_or(0), self.output_tokens.unwrap_or(0));
        [self.total_tokens.unwrap_or_else(|| input.saturating_add(output)), input, self.cached_input_tokens.unwrap_or(0), output]
    }
}
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexTokenInfo { total_token_usage: Option<CodexTokenUsage>, last_token_usage: Option<CodexTokenUsage> }
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexSettings<'a> { #[serde(borrow)] model: Option<Cow<'a, str>>, #[serde(borrow)] service_tier: Option<Cow<'a, str>> }
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>, #[serde(borrow)] cwd: Option<Cow<'a, str>>,
    #[serde(borrow)] model: Option<Cow<'a, str>>, #[serde(borrow)] service_tier: Option<Cow<'a, str>>,
    #[serde(borrow)] thread_settings: Option<CodexSettings<'a>>, info: Option<CodexTokenInfo>,
    history_base: Option<serde::de::IgnoredAny>, forked_from_id: Option<serde::de::IgnoredAny>,
    parent_thread_id: Option<serde::de::IgnoredAny>, subagent_history_start_ordinal: Option<serde::de::IgnoredAny>,
}
// A malformed timestamp must not discard a valid header or usage payload.
#[derive(Deserialize)]
#[serde(untagged)]
enum CodexTime<'a> { Text(#[serde(borrow)] Cow<'a, str>), Invalid(serde::de::IgnoredAny) }
#[derive(Deserialize, Default)] #[serde(default)]
struct CodexLine<'a> { #[serde(borrow)] timestamp: Option<CodexTime<'a>>, #[serde(rename = "type", borrow)] kind: Option<Cow<'a, str>>, #[serde(borrow)] payload: Option<CodexPayload<'a>> }
#[derive(Deserialize, Default)] #[serde(default)]
struct AgLine<'a> {
    #[serde(borrow)] created_at: Option<Cow<'a, str>>, #[serde(borrow)] model: Option<Cow<'a, str>>,
    input_tokens: Option<u64>, cache_read_tokens: Option<u64>, cache_write_tokens: Option<u64>, output_tokens: Option<u64>,
}

// Incremental JSONL transcript scanner & file cache

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp { modified: SystemTime, len: u64, #[cfg(unix)] dev: u64, #[cfg(unix)] ino: u64 }
impl FileStamp {
    fn from_metadata(m: fs::Metadata) -> Option<Self> {
        #[cfg(unix)] use std::os::unix::fs::MetadataExt;
        Some(Self { modified: m.modified().ok()?, len: m.len(), #[cfg(unix)] dev: m.dev(), #[cfg(unix)] ino: m.ino() })
    }
    fn of(path: &Path) -> Option<Self> { fs::metadata(path).ok().and_then(Self::from_metadata) }
    fn same_inode(&self, o: &Self) -> bool {
        #[cfg(unix)] { self.dev == o.dev && self.ino == o.ino }
        #[cfg(not(unix))] { let _ = o; true }
    }
}

fn is_zst(path: &Path) -> bool { path.extension().is_some_and(|e| e == "zst") }
fn codex_name(path: &Path) -> Option<&std::ffi::OsStr> {
    if is_zst(path) { path.file_stem() } else { path.file_name() }
}

fn collect_jsonl_files(root: &Path, depth: usize, allow_zst: bool, out: &mut Vec<(PathBuf, FileStamp)>) -> bool {
    if depth == 0 { return true; }
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else { complete = false; continue };
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { complete = false; continue };
        if kind.is_dir() || (kind.is_symlink() && path.is_dir()) { complete &= collect_jsonl_files(&path, depth - 1, allow_zst, out); }
        else if path.extension().is_some_and(|e| e == "jsonl") || (allow_zst && is_zst(&path) && path.with_extension("").extension().is_some_and(|e| e == "jsonl")) {
            let meta = if kind.is_symlink() { fs::metadata(&path) } else { entry.metadata() };
            // A file that has just been moved makes the list incomplete, a link without a target does not.
            complete &= meta.is_ok() || kind.is_symlink();
            if let Some(stamp) = meta.ok().filter(fs::Metadata::is_file).and_then(FileStamp::from_metadata) { out.push((path, stamp)); }
        }
    }
    complete
}

fn codex_files(home: &Path) -> (Vec<(PathBuf, FileStamp)>, bool) {
    let mut files = Vec::new();
    let complete = collect_jsonl_files(&home.join(".codex/sessions"), 5, true, &mut files)
        & collect_jsonl_files(&home.join(".codex/archived_sessions"), 4, true, &mut files);
    let mut unique = BTreeMap::<_, (PathBuf, FileStamp)>::new();
    for (path, stamp) in files {
        let compressed = is_zst(&path);
        let Some(name) = codex_name(&path) else { continue };
        if unique.get(name).is_none_or(|(other, old)| (!compressed, stamp.modified) > (!is_zst(other), old.modified)) {
            unique.insert(name.to_owned(), (path, stamp));
        }
    }
    (unique.into_values().collect(), complete)
}

fn moved_codex_file(home: &Path, path: &Path) -> Option<(PathBuf, FileStamp)> {
    let other = path.with_extension(if is_zst(path) { "" } else { "jsonl.zst" });
    if let Some(stamp) = FileStamp::of(&other) { return Some((other, stamp)); }
    codex_files(home).0.into_iter().find(|(p, _)| codex_name(p) == codex_name(path))
}

fn compressed_reader(file: File) -> std::io::Result<Box<dyn BufRead>> {
    // Prefer the real module in tests too. Two standalone quota test crates omit it.
    #[cfg(test)]
    #[allow(unused_imports)]
    use crate::*;
    recap::transcript_reader(file, true)
}

/// Reads lines as raw bytes, so a malformed one costs at most itself, never the rest of the transcript.
struct TranscriptLines<R> { reader: R, buf: Vec<u8>, bytes_read: u64, ended_with_nl: bool, failed: bool }
impl<R: BufRead> TranscriptLines<R> {
    fn new(reader: R) -> Self { Self { reader, buf: Vec::new(), bytes_read: 0, ended_with_nl: true, failed: false } }
    #[optimize(speed)]
    fn next(&mut self) -> Option<Cow<'_, str>> {
        self.buf.clear();
        match self.reader.read_until(b'\n', &mut self.buf) {
            Ok(0) => None,
            Ok(n) => {
                // Counted on the raw bytes, because lossy decoding changes the length.
                self.bytes_read += n as u64; self.ended_with_nl = self.buf.ends_with(b"\n");
                let line = self.buf.trim_suffix(b"\n").trim_suffix(b"\r");
                Some(std::str::from_utf8(line).map_or_else(|_| String::from_utf8_lossy(line), Cow::Borrowed))
            }
            Err(_) => { self.failed = true; None }
        }
    }
}

#[derive(Clone, PartialEq)]
struct Attribution { day: String, model: String, tier: Option<&'static str>, fast: bool, project: Option<String> }
#[derive(Clone)]
struct Charge { timestamp: Option<DateTime<Utc>>, tokens: u64, usd: f64, message: Option<Arc<str>>, output: u64 }
#[derive(Clone)]
struct DailyRun {
    key: Attribution, model_key: String, project_key: Option<String>, charges: Vec<Charge>, tokens: u64, usd: f64,
    earliest: Option<DateTime<Utc>>, latest: Option<DateTime<Utc>>, undated: bool, superseded: Vec<usize>,
}
impl DailyRun {
    fn new(provider: ProviderKind, key: Attribution) -> Self {
        Self {
            model_key: model_archive_key(provider, &key.model, key.tier),
            project_key: key.project.as_ref().map(|p| project_archive_key(provider, p)),
            key, charges: Vec::new(), tokens: 0, usd: 0.0, earliest: None, latest: None, undated: false, superseded: Vec::new(),
        }
    }
    #[optimize(speed)]
    fn push(&mut self, c: Charge) {
        if let Some(t) = c.timestamp { self.earliest = Some(self.earliest.map_or(t, |p| p.min(t))); self.latest = self.latest.max(Some(t)); }
        else { self.undated = true; }
        self.tokens = self.tokens.saturating_add(c.tokens); self.usd += c.usd; self.charges.push(c);
    }
    #[optimize(speed)]
    fn first_in_window(&self, cutoff: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        if self.earliest >= cutoff { return self.earliest; }
        self.charges.iter().filter_map(|c| c.timestamp).filter(|&t| Some(t) >= cutoff).min()
    }
    #[optimize(speed)]
    fn add_matching(&self, days: &mut BTreeMap<String, DailyArchive>, day: &str, provider: ProviderKind, cutoff: Option<DateTime<Utc>>) {
        if self.earliest.is_none_or(|t| Some(t) >= cutoff) && self.superseded.is_empty() {
            self.add_totals(days, day, provider, self.tokens, self.usd); return;
        }
        let (mut sup, mut tok, mut usd) = (self.superseded.iter().copied().peekable(), 0u64, 0.0);
        for (i, c) in self.charges.iter().enumerate() {
            if sup.next_if_eq(&i).is_none() && c.timestamp.is_none_or(|t| Some(t) >= cutoff) { tok = tok.saturating_add(c.tokens); usd += c.usd; }
        }
        self.add_totals(days, day, provider, tok, usd);
    }
    #[optimize(speed)]
    fn add_totals(&self, days: &mut BTreeMap<String, DailyArchive>, day_key: &str, provider: ProviderKind, tokens: u64, usd: f64) {
        if tokens == 0 && usd == 0.0 { return; }
        let day = days.entry(day_key.to_owned()).or_default();
        let p = day.providers.entry(provider).or_default();
        p.local_tokens = p.local_tokens.saturating_add(tokens); p.local_api_usd += usd;
        if self.key.fast { p.fast_tokens = p.fast_tokens.saturating_add(tokens); p.fast_api_usd += usd; }
        let m = day.models.entry(self.model_key.clone()).or_insert_with(|| DailyModelArchive { provider, model: self.key.model.clone(), speed_tier: self.key.tier.map(str::to_owned), tokens: 0, api_usd: 0.0 });
        m.tokens = m.tokens.saturating_add(tokens); m.api_usd += usd;
        if let (Some(key), Some(project)) = (&self.project_key, &self.key.project) {
            let pr = day.projects.entry(key.clone()).or_insert_with(|| DailyProjectArchive { provider, project: project.clone(), tokens: 0, api_usd: 0.0, sessions: 0 });
            pr.tokens = pr.tokens.saturating_add(tokens); pr.api_usd += usd;
        }
    }
}

#[derive(Default, Clone)]
struct CachedFileRollup {
    runs: Vec<DailyRun>, session_day: Option<String>, session_project: Option<String>,
    codex_inherited: Vec<DailyRun>,
    estimate: Option<DailyRun>, message_ids: HashSet<Arc<str>>,
    internal_revisions: bool,
}

impl CachedFileRollup {
    #[optimize(speed)]
    fn push(&mut self, provider: ProviderKind, key: Attribution, charge: Charge, new_ids: Option<&mut Vec<Arc<str>>>) {
        if let Some(id) = &charge.message {
            if self.message_ids.insert(id.clone()) {
                if let Some(out) = new_ids { out.push(id.clone()); }
            } else { self.internal_revisions = true; }
        }
        if self.runs.last().is_none_or(|r| r.key != key || r.charges[0].message.is_some() != charge.message.is_some()) {
            self.runs.push(DailyRun::new(provider, key));
        }
        self.runs.last_mut().unwrap().push(charge);
    }
    #[optimize(speed)]
    fn resolve_local_revisions(&mut self) {
        if !self.internal_revisions { return; }
        for run in &mut self.runs { run.superseded.clear(); }
        let (mut winners, mut superseded) = (HashMap::<&str, (usize, usize)>::new(), Vec::new());
        for (r, run) in self.runs.iter().enumerate() {
            for (i, c) in run.charges.iter().enumerate() {
                let Some(id) = &c.message else { continue };
                let prev = winners.entry(id).or_insert((r, i));
                if *prev == (r, i) { continue; }
                let earlier = &self.runs[prev.0].charges[prev.1];
                if c.output > earlier.output || c.tokens > earlier.tokens { superseded.push(*prev); *prev = (r, i); }
                else { superseded.push((r, i)); }
            }
        }
        superseded.sort_unstable();
        for (r, i) in superseded { self.runs[r].superseded.push(i); }
    }
}

/// The first row can be a row our usage filter otherwise skips. Remember
/// even an unreadable start so an append never establishes a new origin.
#[derive(Default)]
pub(crate) struct CodexHistory {
    seen_row: bool,
    start: Option<DateTime<Utc>>,
    pub(crate) inherited: Option<bool>,
}

impl CodexHistory {
    #[inline]
    pub(crate) fn observe_start(&mut self, line: &str) {
        if self.seen_row || line.is_empty() { return; }
        self.seen_row = true;
        #[derive(Deserialize)]
        struct RowTime<'a> { #[serde(borrow)] timestamp: Option<Cow<'a, str>> }
        self.start = if let Some(rest) = line.strip_prefix(r#"{"timestamp":""#) {
            parse_rfc3339_utc(rest.split_once('"').map(|(ts, _)| ts))
        } else {
            serde_json::from_str::<RowTime<'_>>(line).ok().and_then(|r| parse_rfc3339_utc(r.timestamp.as_deref()))
        };
    }

    #[inline]
    pub(crate) fn is_copy(&self, timestamp: Option<DateTime<Utc>>) -> bool {
        self.inherited == Some(true) && self.start.zip(timestamp)
            .is_some_and(|(start, ts)| ts >= start && ts - start < Duration::seconds(1))
    }
}

enum ParserState {
    Claude { cwd_seen: bool, project: String, is_subagent: bool },
    Codex { cwd: Option<String>, session_day: Option<String>, cur_model: String, cur_tier: String, history: CodexHistory, prev: Option<[u64; 4]> },
    Antigravity { mtime_day: String },
}

#[optimize(speed)]
fn parse_rfc3339_utc(s: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?).ok().map(|t| t.with_timezone(&Utc))
}

impl ParserState {
    fn new(provider: ProviderKind, path: &Path, stamp: FileStamp) -> Self {
        match provider {
            ProviderKind::Claude => Self::Claude { cwd_seen: false, project: "Claude".into(), is_subagent: path.components().any(|c| c.as_os_str() == "subagents") },
            ProviderKind::Codex => Self::Codex { cwd: None, session_day: None, cur_model: "gpt-6-codex".into(), cur_tier: "default".into(), history: CodexHistory::default(), prev: None },
            ProviderKind::Antigravity => Self::Antigravity { mtime_day: ymd_str(DateTime::<Utc>::from(stamp.modified).date_naive()) },
        }
    }

    #[optimize(speed)]
    fn feed<R: BufRead>(&mut self, lines: &mut TranscriptLines<R>, stamp: FileStamp, rollup: &mut CachedFileRollup, mut new_ids: Option<&mut Vec<Arc<str>>>) {
        match self {
            Self::Claude { cwd_seen, project, is_subagent } => {
                while let Some(line) = lines.next() {
                    if !line.contains("\"usage\"") && (!line.contains("\"cwd\"") || (*cwd_seen && !line.contains("\\u"))) { continue; }
                    let Ok(v) = serde_json::from_str::<ClaudeLine<'_>>(&line) else { continue };
                    if !*cwd_seen && let Some(cwd) = v.cwd.as_deref() {
                        *cwd_seen = true;
                        *project = project_name_from_cwd(Some(cwd)).unwrap_or_else(|| "Claude".into());
                    }
                    let (Some(ts), Some(msg)) = (parse_rfc3339_utc(v.timestamp.as_deref()), v.message) else { continue };
                    let raw_model = msg.model.as_deref().unwrap_or("claude-sonnet");
                    if raw_model.starts_with('<') { continue; }
                    let Some(u) = msg.usage else { continue };
                    let counts = [u.input_tokens.unwrap_or(0), u.output_tokens.unwrap_or(0), u.cache_read_input_tokens.unwrap_or(0), u.cache_creation_input_tokens.unwrap_or(0)];
                    let tokens: u64 = counts.iter().sum();
                    if tokens == 0 { continue; }
                    let model = clean_model_name(raw_model);
                    let (speed, tier) = claude_speed_multiplier(u.speed.as_deref(), u.service_tier.as_deref(), u.inference_geo.as_deref());
                    let usd = estimate_cost_usd(ProviderKind::Claude, &model, counts, speed, false);
                    rollup.push(
                        ProviderKind::Claude,
                        Attribution { day: ymd_str(ts.date_naive()), model, tier, fast: speed >= 1.5, project: Some(project.clone()) },
                        Charge { timestamp: Some(ts), tokens, usd, output: counts[1], message: msg.id.as_deref().map(Arc::from) },
                        new_ids.as_deref_mut(),
                    );
                }
                rollup.resolve_local_revisions();
                if !*is_subagent { rollup.session_project = Some(project.clone()); }
            }
            Self::Codex { cwd, session_day, cur_model, cur_tier, history, prev } => {
                while let Some(line) = lines.next() {
                    history.observe_start(&line);
                    if !line.contains("\"token_count\"") && !line.contains("\"session_meta\"")
                        && !line.contains("\"turn_context\"") && !line.contains("\"thread_settings_applied\"") { continue; }
                    let Ok(v) = serde_json::from_str::<CodexLine<'_>>(&line) else { continue };
                    let ts = match v.timestamp {
                        Some(CodexTime::Text(s)) => parse_rfc3339_utc(Some(&s)),
                        _ => None,
                    };
                    if session_day.is_none() && let Some(t) = ts { *session_day = Some(ymd_str(t.date_naive())); }
                    if history.inherited.is_none() && v.kind.as_deref() == Some("session_meta") {
                        history.inherited = Some(v.payload.as_ref().is_some_and(|p| p.history_base.is_some() || p.forked_from_id.is_some()
                            || p.parent_thread_id.is_some() || p.subagent_history_start_ordinal.is_some()));
                    }
                    let (top, Some(p)) = (v.kind.as_deref().unwrap_or(""), v.payload) else { continue };
                    let ptype = p.kind.as_deref().unwrap_or("");
                    if cwd.is_none() && let Some(c) = p.cwd { *cwd = Some(c.into_owned()); }
                    if top == "turn_context" {
                        if let Some(m) = p.model { *cur_model = clean_model_name(&m); }
                        if let Some(st) = p.service_tier { *cur_tier = st.into_owned(); }
                    } else if top == "event_msg" && ptype == "thread_settings_applied" && let Some(s) = p.thread_settings {
                        if let Some(m) = s.model { *cur_model = clean_model_name(&m); }
                        if let Some(st) = s.service_tier { *cur_tier = st.into_owned(); }
                    } else if top == "event_msg" && ptype == "token_count" && let Some(info) = p.info && let Some(tot) = info.total_token_usage {
                        if tot.total_tokens.is_none() && tot.input_tokens.is_none() && tot.output_tokens.is_none() { continue; }
                        let total = tot.counts();
                        let first = prev.is_none();
                        let copied = history.is_copy(ts);
                        let base = match (*prev, history.inherited, &info.last_token_usage) {
                            (Some(last), _, _) if total[0] <= last[0] => {
                                if copied { *prev = Some(total); }
                                continue;
                            }
                            (Some(last), _, _) => last,
                            (None, Some(true), Some(last)) if !copied => {
                                let counts = last.counts();
                                std::array::from_fn(|i| total[i].saturating_sub(counts[i]))
                            }
                            _ => [0; 4],
                        };
                        *prev = Some(total);
                        let delta = std::array::from_fn(|i| total[i].saturating_sub(base[i]));
                        let (mult, tier) = codex_tier_multiplier(cur_tier);
                        let long = info.last_token_usage.and_then(|l| l.input_tokens).unwrap_or(0) > 272_000;
                        let price = |[tokens, input, cached, output]: [u64; 4]| {
                            if tokens == 0 { 0.0 }
                            else if input > 0 || cached > 0 || output > 0 {
                                estimate_cost_usd(ProviderKind::Codex, cur_model, [input.saturating_sub(cached), output, cached, 0], mult, long)
                            } else { (tokens as f64 / 1_000_000.0) * 0.40 * mult }
                        };
                        let usd = price(delta);
                        let day = ts.map(|t| ymd_str(t.date_naive())).or_else(|| session_day.clone()).unwrap_or_default();
                        let key = Attribution { day, model: cur_model.clone(), tier, fast: mult > 1.01, project: None };
                        // Copied counters advance prev, but belong only to the old side
                        // of the repair. Keep the original day, model and tier for each.
                        if copied || (first && base != [0; 4]) {
                            let runs = &mut rollup.codex_inherited;
                            if runs.last().is_none_or(|r| r.key != key) { runs.push(DailyRun::new(ProviderKind::Codex, key.clone())); }
                            let extra = runs.last_mut().unwrap();
                            extra.tokens = extra.tokens.saturating_add(if copied { delta[0] } else { base[0] });
                            extra.usd += if copied { usd } else { price(total) - usd };
                        }
                        if copied || delta[0] == 0 { continue; }
                        rollup.push(ProviderKind::Codex, key, Charge { timestamp: ts, tokens: delta[0], usd, message: None, output: 0 }, None);
                    }
                }
                let project = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Codex".into());
                let pkey = project_archive_key(ProviderKind::Codex, &project);
                for run in rollup.runs.iter_mut().chain(&mut rollup.codex_inherited) {
                    if run.key.project.as_deref() != Some(project.as_str()) { run.project_key = Some(pkey.clone()); run.key.project = Some(project.clone()); }
                }
                rollup.session_day = session_day.clone();
                rollup.session_project = Some(project);
            }
            Self::Antigravity { mtime_day } => {
                let new_day = ymd_str(DateTime::<Utc>::from(stamp.modified).date_naive());
                *mtime_day = new_day.clone();
                while let Some(line) = lines.next() {
                    if !line.contains("_tokens") { continue; }
                    let Ok(v) = serde_json::from_str::<AgLine<'_>>(&line) else { continue };
                    let counts = [v.input_tokens.unwrap_or(0), v.output_tokens.unwrap_or(0), v.cache_read_tokens.unwrap_or(0), v.cache_write_tokens.unwrap_or(0)];
                    let tokens: u64 = counts.iter().sum();
                    if tokens == 0 { continue; }
                    let ts = parse_rfc3339_utc(v.created_at.as_deref());
                    let day = ts.map_or_else(|| new_day.clone(), |t| ymd_str(t.date_naive()));
                    let model = clean_model_name(v.model.as_deref().unwrap_or("gemini-4-neon"));
                    let usd = estimate_cost_usd(ProviderKind::Antigravity, &model, counts, 1.0, false);
                    rollup.push(ProviderKind::Antigravity, Attribution { day, model, tier: None, fast: false, project: None },
                        Charge { timestamp: ts, tokens, usd, message: None, output: counts[1] }, None);
                }
                rollup.estimate = (stamp.len > 0).then(|| {
                    let (tokens, model) = ((stamp.len / 3).max(500), "gemini-3-pro".to_owned());
                    let usd = estimate_cost_usd(ProviderKind::Antigravity, &model, [tokens * 8 / 10, tokens * 2 / 10, 0, 0], 1.0, false);
                    let mut run = DailyRun::new(ProviderKind::Antigravity, Attribution { day: new_day, model, tier: None, fast: false, project: None });
                    run.push(Charge { timestamp: None, tokens, usd, output: 0, message: None });
                    run
                });
            }
        }
    }
}

struct CachedTranscript { stamp: Option<FileStamp>, offset: u64, ended_with_nl: bool, state: ParserState, rollup: Arc<CachedFileRollup> }
/// Reusable while the sliding cutoff has not passed `first_expiry`, the oldest charge still inside the window.
struct CachedAggregate {
    data_gen: u64, selection_hash: u64, lookback: Option<i64>, today: NaiveDate,
    cutoff: Option<DateTime<Utc>>, first_expiry: Option<DateTime<Utc>>, days: Arc<BTreeMap<String, DailyArchive>>,
}

#[derive(Default)]
struct TranscriptCache {
    files: HashMap<PathBuf, CachedTranscript>,
    message_files: HashMap<Arc<str>, usize>,
    shared_ids: HashSet<Arc<str>>,
    data_gen: u64,
    last_agg: Option<CachedAggregate>,
    #[cfg(test)] parses: usize,
    #[cfg(test)] incremental_resumes: usize,
    #[cfg(test)] bytes_read: u64,
}

impl TranscriptCache {
    #[optimize(speed)]
    fn register_id(&mut self, id: &Arc<str>) {
        let c = self.message_files.entry(id.clone()).or_default();
        *c += 1;
        if *c == 2 { self.shared_ids.insert(id.clone()); }
    }

    #[optimize(speed)]
    fn forget(&mut self, entry: CachedTranscript) {
        self.data_gen = self.data_gen.wrapping_add(1);
        for id in &entry.rollup.message_ids {
            if let Some(c) = self.message_files.get_mut(id) {
                *c -= 1;
                if *c == 0 { self.message_files.remove(id); } else if *c == 1 { self.shared_ids.remove(id); }
            }
        }
    }

    fn can_resume(entry: &CachedTranscript, stamp: FileStamp) -> bool {
        let Some(prev) = entry.stamp else { return false };
        if !(stamp.len > prev.len && prev.same_inode(&stamp) && entry.offset > 0 && entry.offset == prev.len && entry.ended_with_nl) {
            return false;
        }
        !matches!(&entry.state, ParserState::Antigravity { mtime_day }
            if *mtime_day != ymd_str(DateTime::<Utc>::from(stamp.modified).date_naive()) && entry.rollup.runs.iter().any(|r| r.undated))
    }

    fn load_file(&mut self, path: &Path, provider: ProviderKind, stamp: FileStamp, resume: Option<CachedTranscript>) -> Option<CachedTranscript> {
        let mut file = File::open(path).ok()?;
        let is_resume = resume.is_some();
        let (mut entry, mut new_ids) = match resume {
            Some(e) => { if file.seek(SeekFrom::Start(e.offset)).is_err() { self.forget(e); return None; } (e, Some(Vec::new())) }
            None => (CachedTranscript { stamp: None, offset: 0, ended_with_nl: true, state: ParserState::new(provider, path, stamp), rollup: Arc::new(CachedFileRollup::default()) }, None),
        };
        let reader: Box<dyn BufRead> = if is_zst(path) {
            compressed_reader(file).inspect_err(|e| tracing::warn!("Cannot decode {}: {e}", path.display())).ok()?
        } else { Box::new(BufReader::with_capacity(64 * 1024, file)) };
        let mut lines = TranscriptLines::new(reader);
        entry.state.feed(&mut lines, stamp, Arc::make_mut(&mut entry.rollup), new_ids.as_mut());
        self.data_gen = self.data_gen.wrapping_add(1);
        #[cfg(test)] { self.parses += 1; self.bytes_read += lines.bytes_read; if is_resume { self.incremental_resumes += 1; } }
        if let Some(ids) = new_ids { for id in &ids { self.register_id(id); } }
        else { for id in &entry.rollup.message_ids { self.register_id(id); } }
        if lines.failed && is_zst(path) { tracing::warn!("Failed to read compressed transcript {}", path.display()); return None; }
        let stable = !lines.failed && FileStamp::of(path) == Some(stamp);
        entry.stamp = stable.then_some(stamp);
        entry.offset += lines.bytes_read;
        if !is_resume || lines.bytes_read > 0 { entry.ended_with_nl = lines.ended_with_nl; }
        Some(entry)
    }

    #[cfg(test)]
    fn scan(&mut self, home: &Path, now: DateTime<Utc>, lookback: Option<i64>) -> Arc<BTreeMap<String, DailyArchive>> {
        self.scan_with_codex(home, now, lookback, codex_files(home).0)
    }

    fn scan_with_codex(&mut self, home: &Path, now: DateTime<Utc>, lookback: Option<i64>, mut codex: Vec<(PathBuf, FileStamp)>) -> Arc<BTreeMap<String, DailyArchive>> {
        let (max_age, clock) = (lookback.map(|d| ((d + 2) as u64) * 86_400), SystemTime::now());
        let (mut previous, mut selected, mut sel_hasher) = (std::mem::take(&mut self.files), Vec::new(), DefaultHasher::new());
        for (provider, root, limit) in [(ProviderKind::Claude, ".claude/projects", 10_000), (ProviderKind::Codex, ".codex/sessions", 10_000), (ProviderKind::Antigravity, ".gemini", 1500)] {
            let mut files = Vec::new();
            if provider == ProviderKind::Antigravity {
                let mut by_id = BTreeMap::<_, (PathBuf, FileStamp)>::new();
                for store in ["antigravity-cli", "antigravity"] {
                    let Ok(entries) = fs::read_dir(home.join(root).join(store).join("brain")) else { continue };
                    for entry in entries.flatten() {
                        let path = entry.path().join(".system_generated/logs/transcript.jsonl");
                        let Some(stamp) = FileStamp::of(&path) else { continue };
                        let id = entry.file_name();
                        if by_id.get(&id).is_none_or(|(_, old)| stamp.modified > old.modified) {
                            by_id.insert(id, (path, stamp));
                        }
                    }
                }
                files.extend(by_id.into_values());
            } else if provider == ProviderKind::Codex {
                files = std::mem::take(&mut codex);
                files.retain(|(p, s)| !is_zst(p) || DateTime::<Utc>::from(s.modified).date_naive() == now.date_naive());
            } else { collect_jsonl_files(&home.join(root), 6, false, &mut files); }
            files.sort_by_key(|(_, s)| std::cmp::Reverse(s.modified));
            for (mut path, stamp) in files.into_iter().take(limit) {
                let mut cached = previous.remove(&path);
                let too_old = max_age.is_some_and(|lim| clock.duration_since(stamp.modified).is_ok_and(|a| a.as_secs() > lim));
                if let Some(entry) = cached.take() {
                    if entry.stamp == Some(stamp) { cached = Some(entry); }
                    else if !too_old && !is_zst(&path) && Self::can_resume(&entry, stamp) { cached = self.load_file(&path, provider, stamp, Some(entry)); }
                    else { self.forget(entry); }
                }
                if !too_old {
                    cached = cached.or_else(|| self.load_file(&path, provider, stamp, None));
                    if cached.is_none() && provider == ProviderKind::Codex && !path.exists() && let Some((moved, s)) = moved_codex_file(home, &path) {
                        path = moved;
                        cached = self.load_file(&path, provider, s, None);
                    }
                    if let Some(c) = &cached { (provider, &path).hash(&mut sel_hasher); selected.push((provider, c.rollup.clone())); }
                }
                if let Some(entry) = cached { self.files.insert(path, entry); }
            }
        }
        for entry in previous.into_values() { self.forget(entry); }
        let (selection_hash, today, cutoff) = (sel_hasher.finish(), now.date_naive(), lookback.map(|d| now - Duration::days(d)));
        if let Some(agg) = &self.last_agg && agg.data_gen == self.data_gen && agg.selection_hash == selection_hash && agg.lookback == lookback
            && agg.today == today && agg.cutoff <= cutoff && agg.first_expiry.is_none_or(|t| cutoff <= Some(t))
        {
            return Arc::clone(&agg.days);
        }
        let (days, first_expiry) = self.aggregate(&selected, today, cutoff);
        let days = Arc::new(days);
        self.last_agg = Some(CachedAggregate { data_gen: self.data_gen, selection_hash, lookback, today, cutoff, first_expiry, days: Arc::clone(&days) });
        days
    }

    #[optimize(speed)]
    fn aggregate(
        &self, selected: &[(ProviderKind, Arc<CachedFileRollup>)], today: NaiveDate, cutoff: Option<DateTime<Utc>>,
    ) -> (BTreeMap<String, DailyArchive>, Option<DateTime<Utc>>) {
        let today = ymd_str(today);
        let mut first_expiry: Option<DateTime<Utc>> = None;
        let (mut days, mut revisions, mut sessions, mut anonymous) =
            (BTreeMap::<String, DailyArchive>::new(), HashMap::<&str, (&DailyRun, &Charge)>::new(), Vec::new(), Vec::new());
        for (provider, file) in selected {
            let check_ids = !file.message_ids.is_disjoint(&self.shared_ids);
            let (mut primary_day, mut count_session) = (None, false);
            for run in &file.runs {
                // Choose the session day before clipping so a resumed chat counts only once.
                let day = if run.key.day.is_empty() { &today } else { &run.key.day };
                if primary_day.is_none() || (file.session_day.as_ref() == Some(day) && primary_day != Some(day)) {
                    primary_day = Some(day);
                    count_session = false;
                }
                if !run.undated && run.latest < cutoff { continue; }
                count_session |= primary_day == Some(day);
                if cutoff.is_some() && let Some(t) = run.first_in_window(cutoff) { first_expiry = Some(first_expiry.map_or(t, |p| p.min(t))); }
                if *provider == ProviderKind::Claude && run.charges[0].message.is_none() { anonymous.push((day, run)); }
                else if !check_ids { run.add_matching(&mut days, day, *provider, cutoff); }
                else {
                    for c in &run.charges {
                        if c.timestamp.is_some_and(|t| Some(t) < cutoff) { continue; }
                        let prev = revisions.entry(c.message.as_deref().unwrap()).or_insert((run, c));
                        if c.output > prev.1.output || c.tokens > prev.1.tokens { *prev = (run, c); }
                    }
                }
            }
            if primary_day.is_none() && let Some(est) = &file.estimate {
                est.add_matching(&mut days, &est.key.day, *provider, None);
                primary_day = Some(&est.key.day);
                count_session = true;
            }
            if count_session && let Some(day) = primary_day && (*provider != ProviderKind::Claude || file.session_project.is_some()) {
                sessions.push((*provider, day, file.session_project.as_deref()));
            }
        }
        let mut run_totals = HashMap::<*const DailyRun, (&DailyRun, u64, f64)>::new();
        for (run, c) in revisions.into_values() {
            let e = run_totals.entry(std::ptr::from_ref(run)).or_insert((run, 0, 0.0));
            e.1 = e.1.saturating_add(c.tokens); e.2 += c.usd;
        }
        for (run, tokens, usd) in run_totals.into_values() { run.add_totals(&mut days, &run.key.day, ProviderKind::Claude, tokens, usd); }
        for (day, run) in anonymous { run.add_matching(&mut days, day, ProviderKind::Claude, cutoff); }
        for (provider, day, project) in sessions {
            let entry = days.entry(day.clone()).or_default();
            entry.providers.entry(provider).or_default().sessions += 1;
            if let Some(project) = project && let Some(p) = entry.projects.get_mut(&project_archive_key(provider, project)) { p.sessions += 1; }
        }
        (days, first_expiry)
    }
}

fn scan_local_logs_by_day(home: &Path, now: DateTime<Utc>, lookback_days: Option<i64>, files: Vec<(PathBuf, FileStamp)>) -> Arc<BTreeMap<String, DailyArchive>> {
    static FILES: OnceLock<Mutex<TranscriptCache>> = OnceLock::new();
    FILES.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()).scan_with_codex(home, now, lookback_days, files)
}

/// File dates bound the search. Chats can begin before their file's last modification.
#[derive(Clone, Copy)]
struct CodexPass {
    started: DateTime<Utc>, previous: Option<DateTime<Utc>>, first_day: NaiveDate,
    today_tokens: u64,
}

#[derive(Default)]
struct CodexScan {
    days: BTreeMap<String, DailyArchive>, old: BTreeMap<String, DailyArchive>,
}

impl CodexPass {
    /// The archived days with Codex usage, oldest first.
    fn archived_days(history: &PersistedAnalyticsHistory) -> impl DoubleEndedIterator<Item = &str> {
        history.days.iter().filter(|(_, day)| {
            day.providers.get(&ProviderKind::Codex).is_some_and(|p| p.local_tokens > 0 || p.sessions > 0)
                || day.models.values().any(|m| m.provider == ProviderKind::Codex && m.tokens > 0)
                || day.projects.values().any(|p| p.provider == ProviderKind::Codex && p.tokens > 0)
        }).map(|(key, _)| key.as_str())
    }

    fn due(history: &mut PersistedAnalyticsHistory, files: &[(PathBuf, FileStamp)], started: DateTime<Utc>) -> Option<Self> {
        let (today, modified) = (started.date_naive(), |s: &FileStamp| DateTime::<Utc>::from(s.modified));
        if files.is_empty() { return None; }
        if history.codex_complete_until.is_none() && Self::archived_days(history).next().is_none() {
            // A restart during the first scan must resume it without repairing the new rows.
            history.codex_complete_until = Some(DateTime::UNIX_EPOCH);
        }
        let previous = history.codex_complete_until;
        let first_day = match previous {
            // Usage after today: the clock is behind, and nobody knows which days are over.
            None if Self::archived_days(history).next_back() > Some(ymd_str(today).as_str()) => return None,
            Some(until) if until != DateTime::UNIX_EPOCH => {
                if until.date_naive() >= today { return None; }
                let long_gap = until < started - Duration::days(35);
                if !files.iter().any(|(p, s)| (long_gap || is_zst(p)) && modified(s) > until) { return None; }
                until.date_naive()
            }
            _ => files.iter().map(|(_, s)| modified(s).date_naive()).min()?,
        };
        let today_tokens = history.days.get(&ymd_str(today)).map_or(0, DailyArchive::codex_tokens);
        Some(Self { started, previous, first_day, today_tokens })
    }

    /// Reads a chat under the name it has by now. `None` if it is gone or damaged.
    fn read(cache: &mut TranscriptCache, home: &Path, path: &Path) -> Option<CachedTranscript> {
        let (mut path, mut last) = (path.to_owned(), None);
        for _ in 0..3 {
            let stamp = if let Some(stamp) = FileStamp::of(&path) { stamp } else {
                let Some((moved, stamp)) = moved_codex_file(home, &path) else { break };
                path = moved;
                stamp
            };
            match cache.load_file(&path, ProviderKind::Codex, stamp, None) {
                Some(entry) if entry.stamp.is_some() => return Some(entry),
                None if FileStamp::of(&path) == Some(stamp) => break,
                entry => last = entry.or(last),
            }
        }
        // A chat in use. The normal scan picks up subsequent appends.
        last
    }

    fn scan(self, home: &Path, files: &[(PathBuf, FileStamp)]) -> Option<CodexScan> {
        let (mut cache, mut scan) = (TranscriptCache::default(), CodexScan::default());
        for (path, stamp) in files {
            if DateTime::<Utc>::from(stamp.modified).date_naive() < self.first_day { continue; }
            let Some(entry) = Self::read(&mut cache, home, path) else {
                if !home.join(".codex/sessions").is_dir() { return None; }
                tracing::warn!("Codex transcript {} is gone or damaged, its usage is not counted", path.display());
                continue;
            };
            let file = &entry.rollup;
            let mut primary = None;
            for run in &file.runs {
                let day = &run.key.day;
                if primary.is_none() || file.session_day.as_ref() == Some(day) { primary = Some(day); }
                run.add_totals(&mut scan.days, day, ProviderKind::Codex, run.tokens, run.usd);
                if self.previous.is_none() { run.add_totals(&mut scan.old, day, ProviderKind::Codex, run.tokens, run.usd); }
            }
            if self.previous.is_none() {
                for extra in &file.codex_inherited {
                    extra.add_totals(&mut scan.old, &extra.key.day, ProviderKind::Codex, extra.tokens, extra.usd);
                }
            }
            if let Some(day) = primary.and_then(|key| scan.days.get_mut(key)) {
                day.providers.entry(ProviderKind::Codex).or_default().sessions += 1;
                if let Some(project) = &file.session_project && let Some(p) = day.projects.get_mut(&project_archive_key(ProviderKind::Codex, project)) { p.sessions += 1; }
            }
        }
        let first = self.previous.map(|t| ymd_str(t.date_naive())).unwrap_or_default();
        let today = ymd_str(self.started.date_naive());
        // Only repair today when the archive held more than the corrected live tally.
        let current = scan.days.get(&today).map_or(0, DailyArchive::codex_tokens);
        let repair_today = self.today_tokens > current && scan.old.get(&today).is_some_and(|d| d.codex_tokens() > current);
        for days in [&mut scan.days, &mut scan.old] {
            days.retain(|day, _| !day.is_empty() && *day >= first && (*day < today || (repair_today && *day == today)));
        }
        Some(scan)
    }
}

// Efficiency, history caching, and pre-aggregated report cache

fn remote_provider_cost_usd(provider: ProviderKind, remote_tokens: u64, observed_local: Option<(u64, f64)>) -> f64 {
    let default_per_m = if provider == ProviderKind::Claude { 0.65 } else { 0.45 };
    let per_m = match observed_local {
        Some((tok, usd)) if tok >= 10_000_000 && usd > 0.0 => (usd / (tok as f64 / 1_000_000.0)).clamp(0.15, 3.50),
        _ => default_per_m,
    };
    (remote_tokens as f64 / 1_000_000.0) * per_m
}

fn integrate_step_subscription(prices: impl Iterator<Item = (NaiveDate, f64)>, initial: f64, start: NaiveDate, end: NaiveDate) -> f64 {
    let (mut price, mut cursor, mut total) = (initial, start, 0.0);
    for (day, new_price) in prices.take_while(|(d, _)| *d <= end) {
        if day > cursor { total += (day - cursor).num_days() as f64 * price; cursor = day; }
        price = new_price;
    }
    total + ((end - cursor).num_days() + 1) as f64 * price
}

fn period_subscription_for_provider(
    history: &PersistedAnalyticsHistory, provider: ProviderKind, current_monthly_usd: f64,
    range: AnalyticsRange, effective_start: NaiveDate, today: NaiveDate,
) -> (f64, f64) {
    if current_monthly_usd <= 0.0 || range == AnalyticsRange::Days30 { return (current_monthly_usd.max(0.0), 1.0); }
    if let Some(d @ (7 | 14)) = range.lookback_days() {
        let months = d as f64 / 30.4375;
        return (current_monthly_usd * months, round1(months));
    }
    let span = (today - effective_start).num_days().max(0) + 1;
    if span <= 31 { return (current_monthly_usd, 1.0); }
    let snaps = history.days.range(ymd_str(effective_start)..=ymd_str(today)).filter_map(|(k, da)| {
        let p = da.providers.get(&provider)?.monthly_sub_usd_snapshot?;
        (p > 0.0).then(|| Some((parse_ymd(k)?, p))).flatten()
    });
    (integrate_step_subscription(snaps, current_monthly_usd, effective_start, today) / 30.4375, round1(span as f64 / 30.4375).max(1.0))
}

fn is_valid_delta(d: &DailyQuotaDelta, today_key: &str) -> bool {
    d.date.as_str() <= today_key && parse_ymd(&d.date).is_some() && d.used_pct_delta.is_finite() && d.used_pct_delta >= 0.0
}

fn merge_account_history(history: &mut PersistedAnalyticsHistory, store: &PersistedStore, accounts: &[AccountAnalyticsInput], today: NaiveDate) -> bool {
    let today_key = ymd_str(today);
    let current_prices: HashMap<&str, f64> = accounts.iter().map(|a| (a.account_id.as_str(), a.monthly_subscription_usd.max(0.0))).collect();
    let mut recorded_prices: Option<HashMap<String, BTreeMap<String, f64>>> = None;
    let mut changed = false;
    // Retry interrupted moves and catch rows written late by a pre-sign-in scan.
    for (old, new) in &store.merged_account_ids {
        changed |= move_account_days(history, std::slice::from_ref(old), new);
    }
    for (id, ledger) in &store.usage_ledger {
        for delta in ledger.daily_deltas.iter().filter(|d| is_valid_delta(d, &today_key)) {
            let archived = history.days.get(&delta.date).and_then(|d| d.accounts.get(id));
            if archived.is_some_and(|e| e.monthly_sub_usd_snapshot.is_some() && e.used_pct_delta.is_some_and(|p| delta.used_pct_delta <= p)) { continue; }
            if recorded_prices.is_none() && archived.is_none_or(|e| e.monthly_sub_usd_snapshot.is_none()) {
                let mut map: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
                for (day, arch) in &history.days {
                    for (aid, acc) in &arch.accounts {
                        if let Some(p) = acc.monthly_sub_usd_snapshot {
                            let r = map.entry(aid.clone()).or_default();
                            if r.last_key_value().is_none_or(|(_, prev)| *prev != p) { r.insert(day.clone(), p); }
                        }
                    }
                }
                recorded_prices = Some(map);
            }
            let entry = history.days.entry(delta.date.clone()).or_default().accounts.entry(id.clone()).or_insert(
                DailyAccountArchive { provider: ledger.provider, used_pct_delta: None, monthly_sub_usd_snapshot: None },
            );
            if entry.used_pct_delta.is_none_or(|p| delta.used_pct_delta > p) { entry.used_pct_delta = Some(delta.used_pct_delta); changed = true; }
            if entry.monthly_sub_usd_snapshot.is_none() {
                let price = recorded_prices.as_ref().and_then(|m| m.get(id)).and_then(|r| {
                    r.range::<str, _>((Bound::Unbounded, Bound::Included(delta.date.as_str()))).next_back().or_else(|| r.first_key_value())
                }).map(|(_, &p)| p).or_else(|| current_prices.get(id.as_str()).copied());
                if let Some(price) = price { entry.monthly_sub_usd_snapshot = Some(price); changed = true; }
            }
        }
    }
    for acc in accounts {
        let entry = history.days.entry(today_key.clone()).or_default().accounts.entry(acc.account_id.clone()).or_insert(
            DailyAccountArchive { provider: acc.provider, used_pct_delta: None, monthly_sub_usd_snapshot: None },
        );
        let price = acc.monthly_subscription_usd.max(0.0);
        if entry.monthly_sub_usd_snapshot != Some(price) { entry.monthly_sub_usd_snapshot = Some(price); changed = true; }
    }
    changed
}

fn history_needs_merge(
    history: &PersistedAnalyticsHistory, store: &PersistedStore, accounts: &[AccountAnalyticsInput],
    provider_subs: &HashMap<ProviderKind, f64>, today_key: &str,
) -> bool {
    if history.schema_version != HISTORY_SCHEMA_VERSION { return true; }
    if !store.merged_account_ids.is_empty() && history.days.values().any(|day| {
        day.accounts.keys().any(|id| store.merged_account_ids.contains_key(id))
    }) { return true; }
    let td = history.days.get(today_key);
    provider_subs.iter().any(|(&p, &s)| s > 0.0 && td.and_then(|d| d.providers.get(&p)).and_then(|x| x.monthly_sub_usd_snapshot) != Some(round1(s)))
        || accounts.iter().any(|a| td.and_then(|d| d.accounts.get(&a.account_id)).and_then(|x| x.monthly_sub_usd_snapshot) != Some(a.monthly_subscription_usd.max(0.0)))
        || store.usage_ledger.iter().any(|(id, l)| l.daily_deltas.iter().filter(|d| is_valid_delta(d, today_key)).any(|d| {
            history.days.get(&d.date).and_then(|day| day.accounts.get(id))
                .is_none_or(|e| e.used_pct_delta.is_none_or(|p| d.used_pct_delta > p) || e.monthly_sub_usd_snapshot.is_none())
        }))
}

struct CachedHistory { scanned_at: Instant, history: Arc<PersistedAnalyticsHistory>, rev: u64, needs_write: bool, allow_persist: bool, disk: Option<FileStamp> }

static HISTORY_CACHE: Mutex<Option<CachedHistory>> = Mutex::new(None);

// Lock a stable sibling, since publishing history.json replaces its inode.
fn history_lock(path: &Path, extension: &str) -> std::io::Result<File> {
    if let Some(dir) = path.parent() { fs::create_dir_all(dir)?; }
    let file = File::options().read(true).write(true).create(true).truncate(false).open(path.with_extension(extension))?;
    file.try_lock()?;
    Ok(file)
}

// Account moves and background repairs can wait briefly for another process to finish saving.
fn wait_for_history_writer(path: &Path) -> Result<File, String> {
    let mut tries = 0;
    loop {
        match history_lock(path, "json.lock") {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && tries < 40 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            lock => return lock.map_err(|e| e.to_string()),
        }
    }
}

fn history_matches(path: &Path, expected: Option<FileStamp>) -> bool {
    match expected {
        Some(stamp) => FileStamp::of(path) == Some(stamp),
        None => matches!(path.try_exists(), Ok(false)),
    }
}

fn save_current_history(path: &Path, history: &PersistedAnalyticsHistory, disk: &mut Option<FileStamp>) -> bool {
    let Ok(_writer) = history_lock(path, "json.lock") else { return false };
    if !history_matches(path, *disk) { return false; }
    if let Err(e) = write_json_atomic_0600(path, history) {
        tracing::warn!("Failed to persist history.json: {e}");
        return false;
    }
    *disk = FileStamp::of(path);
    true
}

/// `copied` is the amount before an earlier run of the repair, so that nothing is taken off twice.
fn correct_codex_amount(tokens: &mut u64, usd: &mut f64, [old, new, copied]: [(u64, f64); 3]) -> bool {
    if old == new { return false; }
    let before = (*tokens, *usd);
    let from = if copied.0 > before.0 { copied } else { before };
    let rest = from.0.saturating_sub(old.0.saturating_sub(new.0));
    if from.0 > before.0 && rest >= before.0 { return false; }
    *tokens = new.0.max(rest);
    *usd = if *tokens == new.0 { new.1 } else { new.1.max(from.1 - (old.1 - new.1)) };
    before != (*tokens, *usd)
}

fn correct_codex_history(history: &mut PersistedAnalyticsHistory, pass: CodexPass, scan: &CodexScan, copy: Option<&PersistedAnalyticsHistory>) -> bool {
    let mut changed = false;
    let today = ymd_str(pass.started.date_naive());
    let (empty, zero) = (DailyArchive::default(), DailyProviderArchive::default());
    for (day, old) in &scan.old {
        let Some(saved) = history.days.get_mut(day) else { continue };
        if day == &today && saved.codex_tokens() != pass.today_tokens { continue; }
        // With only copied counters, unrelated projects may already explain the entire day.
        // Leave their model and fast-tier breakdown intact too.
        if !scan.days.contains_key(day) && saved.codex_tokens() > 0 {
            let unrelated = saved.projects.iter()
                .filter(|(k, p)| p.provider == ProviderKind::Codex && p.project != "Codex" && !old.projects.contains_key(*k))
                .fold(0u64, |sum, (_, p)| sum.saturating_add(p.tokens));
            if unrelated >= saved.codex_tokens() { continue; }
        }
        let sides = [old, scan.days.get(day).unwrap_or(&empty), copy.and_then(|c| c.days.get(day)).unwrap_or(&empty)];
        if let Some(p) = saved.providers.get_mut(&ProviderKind::Codex) {
            let rows = sides.map(|d| d.providers.get(&ProviderKind::Codex).unwrap_or(&zero));
            changed |= correct_codex_amount(&mut p.local_tokens, &mut p.local_api_usd, rows.map(|r| (r.local_tokens, r.local_api_usd)));
            changed |= correct_codex_amount(&mut p.fast_tokens, &mut p.fast_api_usd, rows.map(|r| (r.fast_tokens, r.fast_api_usd)));
        }
        for (k, m) in saved.models.iter_mut().filter(|(_, m)| m.provider == ProviderKind::Codex) {
            changed |= correct_codex_amount(&mut m.tokens, &mut m.api_usd, sides.map(|d| d.models.get(k).map_or((0, 0.0), |r| (r.tokens, r.api_usd))));
        }
        for (k, p) in saved.projects.iter_mut().filter(|(_, p)| p.provider == ProviderKind::Codex) {
            changed |= correct_codex_amount(&mut p.tokens, &mut p.api_usd, sides.map(|d| d.projects.get(k).map_or((0, 0.0), |r| (r.tokens, r.api_usd))));
        }
    }
    changed
}

// Inherited usage in a newly found fork cannot belong to a different, rotated project.
// Only enforce this lower bound during the one-time repair, after merging the live projects.
fn preserve_rotated_projects(day: &mut DailyArchive, live: &DailyArchive) {
    let Some(p) = day.providers.get_mut(&ProviderKind::Codex) else { return };
    let (mut tokens, mut usd, mut sessions) = (0u64, 0.0, 0usize);
    let mut rotated = false;
    for (key, project) in &day.projects {
        // The fallback name may refer to the same chat before its cwd was recorded.
        if project.provider != ProviderKind::Codex || project.project == "Codex" { continue; }
        rotated |= !live.projects.contains_key(key);
        tokens = tokens.saturating_add(project.tokens);
        usd += project.api_usd;
        sessions = sessions.saturating_add(project.sessions);
    }
    if !rotated || tokens <= p.local_tokens { return; }
    p.sessions = p.sessions.max(sessions);
    let mut models = day.models.values_mut().filter(|m| m.provider == ProviderKind::Codex);
    if let Some(model) = models.next() && models.next().is_none() && model.tokens == p.local_tokens {
        (model.tokens, model.api_usd) = (tokens, usd);
        if p.fast_tokens > 0 && p.fast_tokens == p.local_tokens { (p.fast_tokens, p.fast_api_usd) = (tokens, usd); }
    }
    (p.local_tokens, p.local_api_usd) = (tokens, usd);
}

/// Never overwrites `dest`, and never leaves half a copy there.
fn backup_codex_history(path: &Path, dest: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = fs::read(path)?;
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut opts = File::options();
    opts.write(true).create_new(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
    let mut file = opts.open(&tmp)?;
    let result = file.write_all(&bytes).and_then(|()| file.sync_all()).and_then(|()| fs::hard_link(&tmp, dest));
    drop(file);
    let _ = fs::remove_file(tmp);
    result
}

fn finish_codex_pass(
    path: &Path, cached: &mut CachedHistory, pass: CodexPass, scan: &CodexScan, now: DateTime<Utc>,
) -> Result<(), String> {
    if !cached.allow_persist || now < pass.started { return Ok(()); }
    let _writer = wait_for_history_writer(path)?;
    let disk = FileStamp::of(path);
    let mut history = if disk == cached.disk { (*cached.history).clone() } else {
        let Some(latest) = read_good_archive(path) else { return Ok(()) };
        latest
    };
    if history.codex_complete_until != pass.previous || !history_matches(path, disk) { return Ok(()); }
    if pass.previous.is_none() {
        let dest = path.with_extension("json.before-codex-fix");
        let copy = if dest.try_exists().map_err(|e| e.to_string())? {
            Some(read_good_archive(&dest).ok_or("the copy of history.json from an earlier repair cannot be read")?)
        } else { None };
        if correct_codex_history(&mut history, pass, scan, copy.as_ref()) && copy.is_none() { backup_codex_history(path, &dest).map_err(|e| e.to_string())?; }
    }
    history.codex_complete_until = Some(pass.started);
    merge_daily_scan_into_history(&mut history, &scan.days, &ymd_str(now.date_naive()), &HashMap::new(), false);
    // A day with only copied counters has an old total but no live row.
    let empty = DailyArchive::default();
    for (day, old) in &scan.old {
        let live = scan.days.get(day).unwrap_or(&empty);
        if live.codex_tokens() < old.codex_tokens() && let Some(saved) = history.days.get_mut(day) {
            preserve_rotated_projects(saved, live);
        }
    }
    history.updated_at = now;
    if !history_matches(path, disk) { return Ok(()); }
    write_json_atomic_0600(path, &history)?;
    cached.history = Arc::new(history);
    cached.disk = FileStamp::of(path);
    cached.rev = cached.rev.wrapping_add(1);
    cached.needs_write = false;
    Ok(())
}

/// After a failure the next start tries again, not the next scan.
static CODEX_PASS_FAILED: AtomicBool = AtomicBool::new(false);
/// An older nocap that runs next to this one drops `codex_complete_until` again and again, so the repair runs once per start.
static CODEX_REPAIR_TRIED: AtomicBool = AtomicBool::new(false);

fn start_codex_pass(path: &Path, home: &Path, pass: CodexPass, files: &[(PathBuf, FileStamp)]) {
    let repair = pass.previous.is_none();
    if CODEX_PASS_FAILED.load(Ordering::Relaxed) || (repair && CODEX_REPAIR_TRIED.load(Ordering::Relaxed)) { return; }
    let Ok(guard) = history_lock(path, "json.codex.lock") else { return };
    if repair { CODEX_REPAIR_TRIED.store(true, Ordering::Relaxed); }
    let (path, home, files) = (path.to_owned(), home.to_owned(), files.to_vec());
    let result = std::thread::Builder::new().name("codex-history".into()).spawn(move || {
        let _guard = guard;
        let result = pass.scan(&home, &files).ok_or_else(|| "~/.codex/sessions is gone".to_owned()).and_then(|scan| {
            let mut cache = HISTORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.as_mut().map_or(Ok(()), |cached| finish_codex_pass(&path, cached, pass, &scan, Utc::now()))
        });
        if let Err(e) = result {
            CODEX_PASS_FAILED.store(true, Ordering::Relaxed);
            tracing::warn!("Failed to complete Codex history, trying again at the next start: {e}");
        }
    });
    if let Err(e) = result { tracing::warn!("Failed to start Codex history scan: {e}"); }
}

fn ensure_fresh_history(
    store: &PersistedStore, accounts: &[AccountAnalyticsInput], provider_subs: &HashMap<ProviderKind, f64>, now: DateTime<Utc>,
) -> (Arc<PersistedAnalyticsHistory>, u64) {
    let mut cache = HISTORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let (today, today_key) = (now.date_naive(), ymd_str(now.date_naive()));
    let path = history_archive_path();
    let same_disk = cache.as_ref().is_some_and(|c| history_matches(&path, c.disk));
    let warm = same_disk && cache.as_ref().is_some_and(|c| c.scanned_at.elapsed().as_secs() < 45);
    if warm && let Some(c) = cache.as_ref() && !c.needs_write && !history_needs_merge(&c.history, store, accounts, provider_subs, &today_key) {
        return (Arc::clone(&c.history), c.rev);
    }
    let (scanned_at, mut history, mut rev, backfill, retry_write, allow_persist, mut disk) = match cache.take() {
        Some(c) if warm || (same_disk && c.allow_persist) => {
            let backfill = !warm && c.history.days.is_empty();
            (if warm { c.scanned_at } else { Instant::now() }, c.history, c.rev, backfill, c.needs_write, c.allow_persist, c.disk)
        }
        other => {
            let stamp = FileStamp::of(&path);
            let (h, backfill, allow_persist) = load_history_archive(&path);
            // A damaged archive has been moved aside by now.
            (Instant::now(), Arc::new(h), other.map_or(0u64, |c| c.rev).wrapping_add(1), backfill, false, allow_persist, stamp.filter(|_| path.exists()))
        }
    };
    let h_mut = Arc::make_mut(&mut history);
    let clock = Utc::now();
    let scanned = if !warm && let Some(home) = dirs::home_dir() {
        let (files, complete) = codex_files(&home);
        let pass = CodexPass::due(h_mut, &files, clock);
        if complete && allow_persist && history_matches(&path, disk) {
            if let Some(pass) = pass {
                start_codex_pass(&path, &home, pass, &files);
            } else if !files.is_empty() && h_mut.codex_complete_until.is_some_and(|t| t.date_naive() < clock.date_naive())
                && let Ok(_guard) = history_lock(&path, "json.codex.lock")
            {
                h_mut.codex_complete_until = Some(clock);
            }
        }
        scan_local_logs_by_day(&home, now, if backfill { None } else { Some(35) }, files)
    } else { Arc::default() };
    let changed = merge_daily_scan_into_history(h_mut, &scanned, &today_key, provider_subs, backfill)
        | merge_account_history(h_mut, store, accounts, today);
    if changed { rev = rev.wrapping_add(1); }
    let mut needs_write = false;
    if allow_persist && (changed || retry_write) {
        h_mut.updated_at = now;
        needs_write = !save_current_history(&path, h_mut, &mut disk);
    }
    *cache = Some(CachedHistory { scanned_at, history: Arc::clone(&history), rev, needs_write, allow_persist, disk });
    (history, rev)
}

fn move_account_days(history: &mut PersistedAnalyticsHistory, old_ids: &[String], new_id: &str) -> bool {
    let mut moved = false;
    for day in history.days.values_mut() {
        for old in old_ids {
            if let Some(entry) = day.accounts.remove(old) {
                // Both rows measure the same login, sometimes at different points in the day.
                day.accounts.entry(new_id.to_owned()).and_modify(|saved| {
                    if entry.used_pct_delta > saved.used_pct_delta { saved.used_pct_delta = entry.used_pct_delta; }
                    if saved.monthly_sub_usd_snapshot.is_none() { saved.monthly_sub_usd_snapshot = entry.monthly_sub_usd_snapshot; }
                }).or_insert(entry);
                moved = true;
            }
        }
    }
    moved
}

/// Hands the days of rows that a sign-in replaced to the new account. Left behind, they would be reported as a
/// second account and count the same subscription twice.
pub fn move_archived_days(old_ids: &[String], new_id: &str) {
    let mut cache = HISTORY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = update_archived_accounts(&history_archive_path(), cache.as_mut(), |h| move_account_days(h, old_ids, new_id)) {
        tracing::warn!("Failed to move account history: {e}");
    }
}

pub(crate) fn move_startup_history(path: &Path, moves: &[(String, String)]) {
    if moves.is_empty() { return; }
    if let Err(e) = update_archived_accounts(path, None, |history| {
        let mut changed = false;
        for (old, new) in moves { changed |= move_account_days(history, std::slice::from_ref(old), new); }
        changed
    }) {
        tracing::warn!("Failed to move account history: {e}");
    }
}

fn update_archived_accounts(
    path: &Path, cache: Option<&mut CachedHistory>, update: impl FnOnce(&mut PersistedAnalyticsHistory) -> bool,
) -> Result<(), String> {
    let _writer = wait_for_history_writer(path)?;
    if let Some(c) = cache.filter(|c| c.allow_persist && history_matches(path, c.disk)) {
        if update(Arc::make_mut(&mut c.history)) {
            c.rev = c.rev.wrapping_add(1);
            c.needs_write = true;
            write_json_atomic_0600(path, &*c.history)?;
            c.disk = FileStamp::of(path);
            c.needs_write = false;
        }
    } else if let Some(mut history) = read_good_archive(path) && update(&mut history) {
        write_json_atomic_0600(path, &history)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReportKey { history_rev: u64, range: AnalyticsRange, today_days: i32, input_hash: u64 }

#[derive(Default)]
struct ReportCache(Vec<(ReportKey, UsageAnalytics)>);

impl ReportCache {
    fn get(&self, key: ReportKey, now: DateTime<Utc>) -> Option<UsageAnalytics> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, r)| { let mut out = r.clone(); out.generated_at = now; out })
    }
    fn put(&mut self, key: ReportKey, report: UsageAnalytics) {
        if let Some((_, slot)) = self.0.iter_mut().find(|(k, _)| *k == key) { *slot = report; return; }
        if self.0.len() >= 8 { let _ = self.0.try_remove(0); }
        self.0.push((key, report));
    }
}

fn report_input_hash(
    store: &PersistedStore, monthly_sub_usd: f64, provider_subs: &HashMap<ProviderKind, f64>,
    accounts: &[AccountAnalyticsInput], now: DateTime<Utc>,
) -> u64 {
    let mut h = DefaultHasher::new();
    monthly_sub_usd.to_bits().hash(&mut h);
    for p in [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity] {
        provider_subs.get(&p).copied().unwrap_or(0.0).to_bits().hash(&mut h);
    }
    for a in accounts {
        (&a.account_id, &a.label, &a.email, a.provider, &a.tier_label, a.monthly_subscription_usd.to_bits(), a.weekly_capacity_tokens).hash(&mut h);
    }
    let mut seeds: Vec<_> = store.usage_ledger.iter()
        .filter(|(_, l)| l.seed_window_resets_at.is_some_and(|r| r > now) && l.seed_used_pct > 0.0)
        .map(|(id, l)| (id.as_str(), l.seed_used_pct.to_bits())).collect();
    seeds.sort_unstable(); seeds.hash(&mut h);
    let mut recs: Vec<_> = store.accounts.iter()
        .map(|a| (a.id.as_str(), a.label.as_str(), a.email.as_deref(), weekly_snapshot(a, now).map(f64::to_bits))).collect();
    recs.sort_unstable(); recs.hash(&mut h);
    h.finish()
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
    record.windows.iter()
        .filter(|w| w.resets_at.map_or_else(|| record.last_synced_at.is_none_or(|ts| ts > now - Duration::weeks(1)), |r| r > now))
        .filter(|w| crate::models::is_aggregate_weekly_window(w))
        .find_map(|w| w.used_percent.or_else(|| w.remaining_percent.map(|r| 100.0 - r)))
        .filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 100.0))
}

type AccountDays<'a> = BTreeMap<NaiveDate, &'a DailyAccountArchive>;

fn account_efficiency(
    input: &AccountAnalyticsInput, days: &AccountDays<'_>, start: NaiveDate,
    now: DateTime<Utc>, seed: f64, snapshot: Option<f64>, is_current: bool,
) -> AccountEfficiencyRow {
    let today = now.date_naive();
    let end = if is_current { today } else { days.last_key_value().map_or(today, |(&d, _)| d.min(today)) };
    let (mut first_delta, mut burned, mut active_days, mut weeks) = (None, 0.0, 0u32, HashMap::new());
    for (&day, arch) in days.range(start..=today) {
        if let Some(d) = arch.used_pct_delta {
            first_delta.get_or_insert(day); burned += d; active_days += u32::from(d > 0.5);
            *weeks.entry(day.iso_week()).or_insert(0.0) += d;
        }
    }
    let tracked_days = first_delta.map_or(u32::from(seed > 0.0 || snapshot.is_some()), |f| ((end - f).num_days().max(0) + 1) as u32);
    let uses_seed = tracked_days < 7 && seed > 0.0;
    let uses_snap = tracked_days < 7 && !uses_seed && snapshot.is_some_and(|p| p > burned || first_delta.is_none());
    if uses_seed { burned += seed; } else if uses_snap { burned = burned.max(snapshot.unwrap_or_default()); }
    let expected = if tracked_days == 0 { 0.0 }
        else if tracked_days < 7 && (uses_seed || uses_snap || burned >= 80.0) { 100.0 }
        else { (tracked_days as f64 / 7.0 * 100.0).max(14.3) };
    let pct = (expected > 0.0 && (burned > 0.0 || tracked_days >= 3)).then(|| round1((burned / expected * 100.0).min(500.0)));
    let status = if tracked_days < 3 && burned < 80.0 { "measuring" } else { efficiency_status(pct) };
    let dated_weeks = weeks.values().filter(|&&p| p >= 95.0).count() as u32;
    let undated_weeks = u32::from((uses_seed || uses_snap) && burned >= 95.0);
    let first = days.first_key_value().map_or(today, |(&d, _)| d);
    let prices = days.iter().filter_map(|(&d, a)| Some((d, a.monthly_sub_usd_snapshot?)));
    let initial = prices.clone().next().map_or(input.monthly_subscription_usd, |(_, p)| p);
    let (span_start, span) = (start.max(first), (end - start.max(first)).num_days() + 1);
    let period_sub = round1(integrate_step_subscription(prices, initial, span_start, end) / if span <= 31 { span as f64 } else { 30.4375 });
    let (utilized_usd, idle_usd) = if status == "measuring" { (0.0, 0.0) } else {
        let u = round1(period_sub * (pct.unwrap_or(0.0) / 100.0).min(1.0));
        (u, round1((period_sub - u).max(0.0)))
    };
    AccountEfficiencyRow {
        account_id: input.account_id.clone(), label: input.label.clone(), email: input.email.clone(),
        provider: input.provider, provider_name: input.provider.display_name().into(), tier_label: input.tier_label.clone(),
        monthly_subscription_usd: input.monthly_subscription_usd, period_subscription_usd: period_sub,
        utilization_pct: pct, utilized_usd, idle_usd, status: status.into(), tracked_days, active_days,
        full_burn_weeks: dated_weeks.max(undated_weeks), is_estimated: tracked_days < 7,
        total_burned_pct: round1(burned), expected_pct: round1(expected),
    }
}

fn weighted_utilization<'a>(rows: impl Iterator<Item = &'a AccountEfficiencyRow>, include_free: bool) -> Option<f64> {
    let (mut w, mut paid, mut sum, mut cnt) = (0.0, 0.0, 0.0, 0u32);
    for r in rows {
        if r.status != "measuring" && let Some(pct) = r.utilization_pct {
            let c = pct.min(100.0);
            w += c * r.period_subscription_usd; paid += r.period_subscription_usd; sum += c; cnt += 1;
        }
    }
    if paid > 0.0 { Some(round1(w / paid)) } else if include_free && cnt > 0 { Some(round1(sum / f64::from(cnt))) } else { None }
}

fn efficiency_order(a_st: &str, a_pct: Option<f64>, b_st: &str, b_pct: Option<f64>) -> std::cmp::Ordering {
    (a_st == "measuring").cmp(&(b_st == "measuring")).then_with(|| b_pct.partial_cmp(&a_pct).unwrap_or(std::cmp::Ordering::Equal))
}

fn sort_top<T>(mut v: Vec<T>, key: impl Fn(&T) -> f64, limit: usize) -> Vec<T> {
    v.sort_by(|a, b| key(b).partial_cmp(&key(a)).unwrap_or(std::cmp::Ordering::Equal));
    v.truncate(limit);
    v
}

pub fn compute_usage_analytics_with_accounts(
    store: &PersistedStore, range: AnalyticsRange, monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>, accounts: &[AccountAnalyticsInput],
) -> UsageAnalytics {
    static REPORTS: OnceLock<Mutex<ReportCache>> = OnceLock::new();
    let now = Utc::now();
    let (history, history_rev) = ensure_fresh_history(store, accounts, provider_subs, now);
    let key = ReportKey {
        history_rev, range, today_days: now.date_naive().num_days_from_ce(),
        input_hash: report_input_hash(store, monthly_sub_usd, provider_subs, accounts, now),
    };
    let cache = REPORTS.get_or_init(Mutex::default);
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(key, now) { return hit; }
    let report = report_from_history(store, range, monthly_sub_usd, provider_subs, accounts, now, &history);
    cache.lock().unwrap_or_else(|e| e.into_inner()).put(key, report.clone());
    report
}

fn report_from_history(
    store: &PersistedStore, range: AnalyticsRange, monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>, accounts: &[AccountAnalyticsInput],
    now: DateTime<Utc>, history: &PersistedAnalyticsHistory,
) -> UsageAnalytics {
    let today = now.date_naive();
    let (today_key, cutoff_7d) = (ymd_str(today), ymd_str(today - Duration::days(6)));
    let (mut archive_days, mut archive_since): (usize, Option<&str>) = (0, None);
    for (k, d) in &history.days {
        if k.as_str() <= today_key.as_str() && (!d.accounts.is_empty() || d.providers.values().any(|p| p.local_tokens > 0 || p.sessions > 0)) {
            archive_days += 1; archive_since.get_or_insert(k.as_str());
        }
    }
    let archive_since_date = archive_since.and_then(parse_ymd).unwrap_or(today);
    let range_start = range.lookback_days().map_or(archive_since_date, |d| today - Duration::days(d - 1));
    let effective_start = range_start.max(archive_since_date);
    let period_days = range.lookback_days().map_or_else(|| ((today - archive_since_date).num_days().max(0) + 1) as u32, |d| d as u32);

    let (mut provider_totals, mut project_totals, mut model_totals) = (
        HashMap::<ProviderKind, (u64, f64, usize, u64, f64)>::new(),
        HashMap::<(&str, ProviderKind), (u64, f64, usize)>::new(),
        HashMap::<(&str, ProviderKind, Option<&str>), (u64, f64)>::new(),
    );
    let (mut daily_totals, mut local_daily, mut local_7d, mut server_daily) = (
        HashMap::<&str, (u64, f64)>::new(), HashMap::<(ProviderKind, &str), u64>::new(),
        HashMap::<ProviderKind, u64>::new(), HashMap::<(ProviderKind, &str), u64>::new(),
    );
    let (mut account_days, mut active_days) = (HashMap::<&str, AccountDays<'_>>::new(), HashMap::<ProviderKind, HashSet<&str>>::new());
    let current: HashMap<_, _> = accounts.iter().map(|a| (a.account_id.as_str(), a)).collect();
    let records: HashMap<_, _> = store.accounts.iter().map(|a| (a.id.as_str(), a)).collect();

    for (day_key, da) in &history.days {
        let Some(date) = parse_ymd(day_key) else { continue };
        if date > today { continue; }
        let dk = day_key.as_str();
        for (id, acc) in &da.accounts {
            account_days.entry(id.as_str()).or_default().insert(date, acc);
            if date >= range_start && let Some(delta) = acc.used_pct_delta {
                if delta > 0.5 { active_days.entry(acc.provider).or_default().insert(dk); }
                if let Some(inp) = current.get(id.as_str()) {
                    let e = server_daily.entry((acc.provider, dk)).or_default();
                    *e = e.saturating_add((delta / 100.0 * inp.weekly_capacity_tokens as f64).round() as u64);
                }
            }
        }
        if date < range_start { continue; }
        for (&prov, p) in &da.providers {
            if p.local_tokens == 0 && p.sessions == 0 { continue; }
            active_days.entry(prov).or_default().insert(dk);
            let e = provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
            e.0 = e.0.saturating_add(p.local_tokens); e.1 += p.local_api_usd; e.2 += p.sessions;
            e.3 = e.3.saturating_add(p.fast_tokens); e.4 += p.fast_api_usd;
            let de = daily_totals.entry(dk).or_insert((0, 0.0));
            de.0 = de.0.saturating_add(p.local_tokens); de.1 += p.local_api_usd;
            let lp = local_daily.entry((prov, dk)).or_insert(0); *lp = lp.saturating_add(p.local_tokens);
            if dk >= cutoff_7d.as_str() { let w = local_7d.entry(prov).or_insert(0); *w = w.saturating_add(p.local_tokens); }
        }
        for m in da.models.values() {
            let e = model_totals.entry((&m.model, m.provider, m.speed_tier.as_deref())).or_insert((0, 0.0));
            e.0 = e.0.saturating_add(m.tokens); e.1 += m.api_usd;
        }
        for pr in da.projects.values() {
            let e = project_totals.entry((&pr.project, pr.provider)).or_insert((0, 0.0, 0));
            e.0 = e.0.saturating_add(pr.tokens); e.1 += pr.api_usd; e.2 += pr.sessions;
        }
    }
    for (&prov, &sub) in provider_subs { if sub > 0.0 { provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0)); } }

    let (mut by_account, mut seed_7d) = (Vec::new(), HashMap::<ProviderKind, u64>::new());
    for acc in accounts { account_days.entry(&acc.account_id).or_default(); }
    for (id, days) in account_days {
        let archived_input;
        let live = current.get(id).copied();
        let input = if let Some(inp) = live { inp } else if let Some((_, last)) = days.range(range_start..=today).next_back() {
            archived_input = AccountAnalyticsInput {
                account_id: id.into(), label: records.get(id).map_or(id, |a| &a.label).into(),
                email: records.get(id).and_then(|a| a.email.clone()), provider: last.provider, tier_label: "Archived".into(),
                monthly_subscription_usd: days.values().rev().find_map(|a| a.monthly_sub_usd_snapshot).unwrap_or(0.0), weekly_capacity_tokens: 0,
            };
            &archived_input
        } else { continue };
        let seed = store.usage_ledger.get(id).filter(|l| l.seed_window_resets_at.is_some_and(|r| r > now)).map_or(0.0, |l| l.seed_used_pct.max(0.0));
        let snap = live.and_then(|_| records.get(id)).and_then(|a| weekly_snapshot(a, now));
        if seed > 0.0 {
            let t = seed_7d.entry(input.provider).or_default();
            *t = t.saturating_add((seed / 100.0 * input.weekly_capacity_tokens as f64).round() as u64);
        }
        provider_totals.entry(input.provider).or_default();
        by_account.push(account_efficiency(input, &days, range_start, now, seed, snap, live.is_some()));
    }
    by_account.sort_by(|a, b| efficiency_order(&a.status, a.utilization_pct, &b.status, b.utilization_pct).then_with(|| a.account_id.cmp(&b.account_id)));

    let observed_local: HashMap<_, _> = provider_totals.iter().map(|(&p, &(t, u, _, _, _))| (p, (t, u))).collect();
    let mut remote_gap: HashMap<ProviderKind, u64> = HashMap::new();
    for ((prov, day), srv) in server_daily {
        let loc = local_daily.get(&(prov, day)).copied().unwrap_or(0);
        if srv > loc {
            let gap = srv - loc;
            let usd = remote_provider_cost_usd(prov, gap, observed_local.get(&prov).copied());
            *remote_gap.entry(prov).or_insert(0) += gap;
            let de = daily_totals.entry(day).or_insert((0, 0.0));
            de.0 = de.0.saturating_add(gap); de.1 += usd;
        }
    }
    for (prov, s_tok) in seed_7d {
        let l7 = local_7d.get(&prov).copied().unwrap_or(0);
        if s_tok > l7 { let e = remote_gap.entry(prov).or_insert(0); *e = e.saturating_add(s_tok - l7); }
    }
    let remote_by_provider: HashMap<_, _> = remote_gap.into_iter().filter(|&(_, g)| g > 0).map(|(prov, gap)| {
        let usd = remote_provider_cost_usd(prov, gap, observed_local.get(&prov).copied());
        let p = provider_totals.entry(prov).or_insert((0, 0.0, 0, 0, 0.0));
        p.0 = p.0.saturating_add(gap); p.1 += usd;
        (prov, (gap, round1(usd)))
    }).collect();

    let (mut total_period_sub, mut max_months, mut fast_tokens, mut fast_usd) = (0.0, 1.0f64, 0u64, 0.0);
    let mut by_provider: Vec<ProviderSpendRow> = provider_totals.into_iter().map(|(provider, (tokens, raw_usd, sessions, ft, fu))| {
        fast_tokens = fast_tokens.saturating_add(ft); fast_usd += fu;
        let (api_usd, monthly_sub) = (round1(raw_usd), round1(provider_subs.get(&provider).copied().unwrap_or(0.0)));
        let rows = by_account.iter().filter(|a| a.provider == provider);
        let utilization_pct = weighted_utilization(rows.clone(), true);
        let (utilized_usd, idle_usd) = (round1(rows.clone().map(|a| a.utilized_usd).sum()), round1(rows.clone().map(|a| a.idle_usd).sum()));
        let status = if rows.clone().all(|a| a.status == "measuring") { "measuring" } else { efficiency_status(utilization_pct) };
        let (psub, months) = if rows.clone().next().is_some() {
            (round1(rows.map(|a| a.period_subscription_usd).sum()), round1(((today - effective_start).num_days() + 1) as f64 / 30.4375).max(1.0))
        } else { period_subscription_for_provider(history, provider, monthly_sub, range, effective_start, today) };
        let period_sub = round1(psub);
        total_period_sub += period_sub; max_months = max_months.max(months);
        let (remote_tokens, remote_api_usd) = remote_by_provider.get(&provider).copied().unwrap_or((0, 0.0));
        ProviderSpendRow {
            provider, provider_name: provider.display_name().to_owned(), tokens, local_tokens: tokens.saturating_sub(remote_tokens),
            api_usd, monthly_subscription_usd: monthly_sub, period_subscription_usd: period_sub, utilization_pct, utilized_usd, idle_usd,
            active_days: active_days.get(&provider).map_or(0, |d| d.len() as u32), status: status.into(),
            roi_multiplier: (period_sub > 0.0).then(|| round1(api_usd / period_sub)), net_savings_usd: round1(api_usd - period_sub),
            cost_per_session_usd: (period_sub > 0.0 && sessions > 0).then(|| ((period_sub / sessions as f64) * 100.0).round() / 100.0),
            sessions, remote_tokens, remote_api_usd, fast_tokens: ft,
        }
    }).collect();
    by_provider.sort_by(|a, b| efficiency_order(&a.status, a.utilization_pct, &b.status, b.utilization_pct).then_with(|| a.provider.as_str().cmp(b.provider.as_str())));

    let top_projects = sort_top(project_totals.into_iter().map(|((p, prov), (tokens, usd, sessions))| ProjectSpendRow { project: p.to_owned(), provider: prov, tokens, api_usd: round1(usd), sessions }).collect(), |r| r.api_usd, 8);
    let top_models = sort_top(model_totals.into_iter().map(|((m, prov, tier), (tokens, usd))| ModelSpendRow { model: m.to_owned(), provider: prov, speed_tier: tier.map(str::to_owned), tokens, api_usd: round1(usd) }).collect(), |r| r.api_usd, 10);
    let daily_14d = (0..14).rev().map(|o| {
        let buf = ymd_buf(today - Duration::days(o)); let k = std::str::from_utf8(&buf).unwrap();
        let (tokens, usd) = daily_totals.get(k).copied().unwrap_or((0, 0.0));
        DailySpendBucket { date: k.to_owned(), tokens, api_usd: round1(usd) }
    }).collect();
    let chart_buckets = build_chart_buckets(range, &daily_totals, effective_start, today);
    let api_equivalent_usd_30d = round1(by_provider.iter().map(|p| p.api_usd).sum());
    let period_subscription_usd = round1(if total_period_sub > 0.0 { total_period_sub } else { monthly_sub_usd });
    UsageAnalytics {
        generated_at: now, range: range.as_str().to_owned(), period_days, billed_months: max_months,
        overall_utilization_pct: weighted_utilization(by_account.iter(), false),
        total_utilized_usd: round1(by_account.iter().map(|a| a.utilized_usd).sum()),
        total_idle_usd: round1(by_account.iter().map(|a| a.idle_usd).sum()),
        by_account, total_tokens_30d: by_provider.iter().map(|p| p.tokens).sum(), api_equivalent_usd_30d,
        monthly_subscription_usd: round1(monthly_sub_usd), period_subscription_usd,
        roi_multiplier: (period_subscription_usd > 0.0 && api_equivalent_usd_30d > 0.0).then(|| round1(api_equivalent_usd_30d / period_subscription_usd)),
        net_savings_usd: round1(api_equivalent_usd_30d - period_subscription_usd),
        total_sessions_30d: by_provider.iter().map(|p| p.sessions).sum(),
        remote_tokens_30d: by_provider.iter().map(|p| p.remote_tokens).sum(),
        remote_api_usd_30d: round1(by_provider.iter().map(|p| p.remote_api_usd).sum()),
        fast_tokens, fast_api_usd: round1(fast_usd), archive_days, archive_since: archive_since.map(str::to_owned),
        by_provider, top_projects, top_models, daily_14d, chart_buckets,
    }
}

fn build_chart_buckets(range: AnalyticsRange, daily: &HashMap<&str, (u64, f64)>, effective_start: NaiveDate, today: NaiveDate) -> Vec<ChartSpendBucket> {
    match range {
        AnalyticsRange::Days7 | AnalyticsRange::Days14 | AnalyticsRange::Days30 => {
            let n = if range == AnalyticsRange::Days7 { 7 } else { 14 };
            (0..n).rev().map(|o| {
                let d = today - Duration::days(o); let buf = ymd_buf(d); let key = std::str::from_utf8(&buf).unwrap();
                let (tokens, usd) = daily.get(key).copied().unwrap_or((0, 0.0));
                ChartSpendBucket { label: format!("{:02}/{:02}", d.month(), d.day()), key: key.to_owned(), tokens, api_usd: round1(usd), granularity: "day".into() }
            }).collect()
        }
        AnalyticsRange::Days90 => (0..13).rev().map(|w| {
            let ws = today - Duration::days(w * 7 + 6);
            let (tok, usd) = (0..7).fold((0u64, 0.0), |(t, u), o| {
                let buf = ymd_buf(ws + Duration::days(o));
                daily.get(std::str::from_utf8(&buf).unwrap()).map_or((t, u), |&(dt, du)| (t.saturating_add(dt), u + du))
            });
            ChartSpendBucket { key: ymd_str(ws), label: format!("{:02}/{:02}", ws.month(), ws.day()), tokens: tok, api_usd: round1(usd), granularity: "week".into() }
        }).collect(),
        AnalyticsRange::Days365 | AnalyticsRange::Days1095 | AnalyticsRange::All => {
            let mut monthly: BTreeMap<&str, (u64, f64)> = BTreeMap::new();
            for (&dk, &(t, u)) in daily { if let Some(ym) = dk.get(..7) { let e = monthly.entry(ym).or_insert((0, 0.0)); e.0 = e.0.saturating_add(t); e.1 += u; } }
            let first = effective_start.with_day(1).unwrap_or(effective_start);
            let mut cur = if range == AnalyticsRange::Days365 {
                let (mut y, mut m) = (today.year(), today.month() as i32 - 11);
                while m <= 0 { m += 12; y -= 1; }
                NaiveDate::from_ymd_opt(y, m as u32, 1).unwrap_or(today).min(first)
            } else { first };
            let mut keys = Vec::new();
            while cur <= today {
                keys.push(format!("{:04}-{:02}", cur.year(), cur.month()));
                let (ny, nm) = if cur.month() == 12 { (cur.year() + 1, 1) } else { (cur.year(), cur.month() + 1) };
                match NaiveDate::from_ymd_opt(ny, nm, 1) { Some(d) => cur = d, None => break }
            }
            keys.into_iter().map(|ym| {
                let (tokens, usd) = monthly.get(ym.as_str()).copied().unwrap_or((0, 0.0));
                ChartSpendBucket { label: ym.clone(), key: ym, tokens, api_usd: round1(usd), granularity: "month".into() }
            }).collect()
        }
    }
}

#[optimize(size)]
pub fn export_analytics_csv(a: &UsageAnalytics) -> String {
    const COLS: &[&str] = &[
        "section", "provider", "name", "speed_tier", "sessions", "tokens", "remote_tokens", "api_usd",
        "subscription_usd", "cost_per_session_usd", "roi_multiplier", "utilization_pct", "utilized_usd",
        "idle_usd", "status", "active_days", "account_id", "tier_label", "email", "monthly_subscription_usd",
        "tracked_days", "full_burn_weeks", "is_estimated", "total_burned_pct", "expected_pct",
    ];
    let mut out = String::with_capacity(4096);
    out.push('\u{FEFF}'); out.push_str(&COLS.join(",")); out.push('\n');
    let mut row = |fields: &[&str]| {
        for (i, f) in fields.iter().enumerate() {
            if i > 0 { out.push(','); }
            if f.contains([',', '"', '\n', '\r']) { out.push('"'); out.push_str(&f.replace('"', "\"\"")); out.push('"'); }
            else { out.push_str(f); }
        }
        for _ in fields.len()..COLS.len() { out.push(','); }
        out.push('\n');
    };
    let pct = |v: Option<f64>| v.map(|v| format!("{v:.1}")).unwrap_or_default();
    let cost = |v: Option<f64>| v.map(|v| format!("{v:.2}")).unwrap_or_default();
    row(&[
        "summary", "all", &format!("{} ({}d)", a.range, a.period_days), "", &a.total_sessions_30d.to_string(),
        &a.total_tokens_30d.to_string(), &a.remote_tokens_30d.to_string(), &format!("{:.2}", a.api_equivalent_usd_30d),
        &format!("{:.2}", a.period_subscription_usd),
        &cost((a.total_sessions_30d > 0 && a.period_subscription_usd > 0.0).then_some(a.period_subscription_usd / a.total_sessions_30d as f64)),
        &pct(a.roi_multiplier), &pct(a.overall_utilization_pct), &format!("{:.1}", a.total_utilized_usd), &format!("{:.1}", a.total_idle_usd),
    ]);
    for p in &a.by_provider {
        row(&["provider", p.provider.as_str(), &p.provider_name, "", &p.sessions.to_string(), &p.tokens.to_string(),
            &p.remote_tokens.to_string(), &format!("{:.2}", p.api_usd), &format!("{:.2}", p.period_subscription_usd),
            &cost(p.cost_per_session_usd), &pct(p.roi_multiplier), &pct(p.utilization_pct),
            &format!("{:.1}", p.utilized_usd), &format!("{:.1}", p.idle_usd), &p.status, &p.active_days.to_string()]);
    }
    for acc in &a.by_account {
        row(&["account", acc.provider.as_str(), &acc.label, "", "", "", "", "", &format!("{:.2}", acc.period_subscription_usd),
            "", "", &pct(acc.utilization_pct), &format!("{:.1}", acc.utilized_usd), &format!("{:.1}", acc.idle_usd),
            &acc.status, &acc.active_days.to_string(), &acc.account_id, &acc.tier_label, acc.email.as_deref().unwrap_or(""),
            &format!("{:.2}", acc.monthly_subscription_usd), &acc.tracked_days.to_string(), &acc.full_burn_weeks.to_string(),
            &acc.is_estimated.to_string(), &format!("{:.1}", acc.total_burned_pct), &format!("{:.1}", acc.expected_pct)]);
    }
    for m in &a.top_models { row(&["model", m.provider.as_str(), &m.model, m.speed_tier.as_deref().unwrap_or("Standard"), "0", &m.tokens.to_string(), "0", &format!("{:.2}", m.api_usd)]); }
    for p in &a.top_projects { row(&["project", p.provider.as_str(), &p.project, "", &p.sessions.to_string(), &p.tokens.to_string(), "0", &format!("{:.2}", p.api_usd)]); }
    for b in &a.chart_buckets { row(&["series", &b.granularity, &b.key, "", "0", &b.tokens.to_string(), "0", &format!("{:.2}", b.api_usd)]); }
    out
}

#[cfg(test)]
#[allow(dead_code)]
mod recap {
    use std::io::{self, BufRead, Read};

    pub(super) fn transcript_reader(file: std::fs::File, _: bool) -> io::Result<Box<dyn BufRead>> {
        let mut stream = ruzstd::decoding::StreamingDecoder::new(file).map_err(|e| io::Error::other(e.to_string()))?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes)?;
        let expected = stream.decoder.get_checksum_from_data();
        if expected.is_some() && expected != stream.decoder.get_calculated_checksum() { return Err(io::Error::other("checksum mismatch")); }
        Ok(Box::new(io::Cursor::new(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AccountUsageLedger;
    use std::io::Write;

    struct TranscriptFixture(PathBuf);
    impl TranscriptFixture {
        fn new() -> Self { Self(std::env::temp_dir().join(format!("nocap-analytics-{}", uuid::Uuid::new_v4()))) }
        fn write(&self, rel: &str, data: impl AsRef<[u8]>) -> PathBuf {
            let p = self.0.join(rel); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(&p, data).unwrap(); p
        }
        fn codex(&self, rel: &str, log: &str, modified: DateTime<Utc>) -> PathBuf {
            use ruzstd::encoding::{CompressionLevel, compress_to_vec};
            let data = if rel.ends_with(".zst") { compress_to_vec(log.as_bytes(), CompressionLevel::Fastest) } else { log.as_bytes().to_vec() };
            let path = self.write(&format!(".codex/{rel}"), data);
            File::open(&path).unwrap().set_modified(modified.into()).unwrap();
            path
        }
    }
    impl Drop for TranscriptFixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn fixture_now() -> DateTime<Utc> { "2026-12-06T12:00:00Z".parse().unwrap() }
    const CODEX_FIRST: &str = r#"{"timestamp":"2026-12-05T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":270000,"cached_input_tokens":180000,"output_tokens":30000,"total_tokens":300000},"last_token_usage":{"input_tokens":40000,"cached_input_tokens":15000,"output_tokens":10000,"total_tokens":50000}}}}"#;
    const CODEX_NEXT: &str = r#"{"timestamp":"2026-12-05T10:01:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":320000,"cached_input_tokens":200000,"output_tokens":40000,"total_tokens":360000}}}}"#;
    fn codex_log(marker: &str) -> String {
        format!("{{\"timestamp\":\"2026-12-05T09:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"/repo/app\"{marker}}}}}\n{CODEX_FIRST}\n{CODEX_NEXT}\n")
    }

    fn usage_row(ts: &str, total: u64, last: u64) -> String {
        serde_json::json!({"timestamp":ts,"type":"event_msg","payload":{"type":"token_count","info":{
            "total_token_usage":{"total_tokens":total},"last_token_usage":{"total_tokens":last}
        }}}).to_string()
    }

    #[test]
    fn copied_fork_advances_baseline_on_append_and_repairs_the_whole_prefix() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let meta = r#"{"timestamp":"2026-12-05T10:00:00.084Z","type":"session_meta","payload":{"id":"child","forked_from_id":"parent","parent_thread_id":"parent","subagent_history_start_ordinal":5,"cwd":"/repo/app"}}"#;
        let at = "2026-12-05T10:00:00.086Z";
        let path = fx.codex("sessions/child.jsonl", &format!("{meta}\n{}\n", usage_row(at, 200000, 200000)), now - Duration::days(1));
        let mut cache = TranscriptCache::default();
        assert!(cache.scan(&fx.0, now, None).is_empty());
        writeln!(File::options().append(true).open(&path).unwrap(), "{}", usage_row(at, 300000, 100000)).unwrap();
        assert!(cache.scan(&fx.0, now, None).is_empty());
        let started = r#"{"timestamp":"2026-12-05T10:00:00.140Z","type":"event_msg","payload":{"type":"task_started"}}"#;
        writeln!(File::options().append(true).open(&path).unwrap(), "{started}\n{}", usage_row("2026-12-05T10:00:10Z", 330000, 30000)).unwrap();
        File::open(&path).unwrap().set_modified((now - Duration::days(1)).into()).unwrap();
        let days = cache.scan(&fx.0, now, None);
        let day = "2026-12-05";
        assert_eq!(cache.incremental_resumes, 2);
        assert_eq!(days[day].providers[&ProviderKind::Codex].local_tokens, 30000);
        assert_eq!(serde_json::to_value(&*days).unwrap(), serde_json::to_value(&*TranscriptCache::default().scan(&fx.0, now, None)).unwrap());
        let pass = CodexPass { started: now, previous: None, today_tokens: 0, first_day: (now - Duration::days(1)).date_naive() };
        let scan = pass.scan(&fx.0, &codex_files(&fx.0).0).unwrap();
        let mut history = PersistedAnalyticsHistory { days: scan.old.clone(), ..Default::default() };
        assert_eq!(history.days[day].providers[&ProviderKind::Codex].local_tokens, 330000);
        assert!(correct_codex_history(&mut history, pass, &scan, None));
        let repaired = &history.days[day];
        assert_eq!(repaired.providers[&ProviderKind::Codex].local_tokens, 30000);
        assert_eq!(repaired.models["codex|gpt-6-codex"].tokens, 30000);
        assert_eq!(repaired.projects["codex|app"].tokens, 30000);
        assert!((repaired.providers[&ProviderKind::Codex].local_api_usd - 0.012).abs() < 1e-9);
    }

    #[test]
    fn all_copy_fork_repairs_full_first_total_and_following_tier_delta() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let at = "2026-12-05T10:00:00.084Z";
        let meta = serde_json::json!({"timestamp":at,"type":"session_meta","payload":{
            "cwd":"/repo/app","forked_from_id":"p","parent_thread_id":"p","subagent_history_start_ordinal":4}});
        let fast = serde_json::json!({"timestamp":at,"type":"turn_context","payload":{"model":"mini","service_tier":"priority"}});
        let log = format!("{meta}\n{}\n{fast}\n{}\n", usage_row(at, 480000, 14000), usage_row(at, 500000, 20000));
        fx.codex("sessions/copy.jsonl.zst", &log, now - Duration::days(1));
        let pass = CodexPass { started: now, previous: None, today_tokens: 0, first_day: (now - Duration::days(1)).date_naive() };
        let scan = pass.scan(&fx.0, &codex_files(&fx.0).0).unwrap();
        assert!(scan.days.is_empty());
        let mut history = PersistedAnalyticsHistory { days: scan.old.clone(), ..Default::default() };
        let day = "2026-12-05";
        let old = &history.days[day];
        let p = &old.providers[&ProviderKind::Codex];
        assert_eq!((p.local_tokens, p.fast_tokens), (500000, 20000));
        assert!((p.local_api_usd - 0.208).abs() < 1e-9);
        assert_eq!(old.models["codex|gpt-6-codex"].tokens, 480000);
        assert_eq!(old.models["codex|mini|Fast 2×"].tokens, 20000);
        assert_eq!(old.projects["codex|app"].tokens, 500000);
        assert!(correct_codex_history(&mut history, pass, &scan, None));
        let repaired = &history.days[day];
        let p = &repaired.providers[&ProviderKind::Codex];
        assert_eq!((p.local_tokens, p.fast_tokens, p.local_api_usd, p.fast_api_usd), (0, 0, 0.0, 0.0));
        assert!(repaired.models.values().all(|m| m.tokens == 0 && m.api_usd == 0.0));
        assert_eq!(repaired.projects["codex|app"].tokens, 0);
    }

    #[test]
    fn copied_charges_keep_their_utc_day_and_the_boundary_uses_the_last_total() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let meta = r#"{"timestamp":"2026-12-04T23:59:59.900Z","type":"session_meta","payload":{"parent_thread_id":"p"}}"#;
        let before = usage_row("2026-12-04T23:59:59.901Z", 20000, 2000);
        let after = usage_row("2026-12-05T00:00:00.899Z", 25000, 5000);
        // The first reported total after the copy covers more than one request.
        let own = usage_row("2026-12-05T00:00:00.900Z", 50000, 10000);
        fx.codex("sessions/boundary.jsonl", &format!("{meta}\n{before}\n{after}\n{own}\n"), now);
        let pass = CodexPass { started: now, previous: None, today_tokens: 0, first_day: (now - Duration::days(2)).date_naive() };
        let scan = pass.scan(&fx.0, &codex_files(&fx.0).0).unwrap();
        assert_eq!(scan.old["2026-12-04"].providers[&ProviderKind::Codex].local_tokens, 20000);
        assert_eq!(scan.old["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 30000);
        assert!(!scan.days.contains_key("2026-12-04"));
        assert_eq!(scan.days["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 25000);
    }

    #[test]
    fn codex_first_row_sets_the_window_and_later_headers_do_not_restart_it() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let start = r#"{"timestamp":"2026-12-05T10:00:00.500Z","type":"other"}"#;
        let first = r#"{"timestamp":"2026-12-05T10:00:01.100Z","type":"session_meta","payload":{"forked_from_id":"p"}}"#;
        let second = r#"{"timestamp":"2026-12-05T10:00:01.200Z","type":"session_meta","payload":{"id":"p"}}"#;
        let base = first.replace("forked_from_id", "history_base");
        let usage = usage_row("2026-12-05T10:00:01.500Z", 120, 120);
        let scan = |log: String| {
            fx.write(".codex/sessions/t.jsonl", log);
            TranscriptCache::default().scan(&fx.0, now, None)
        };
        let day = "2026-12-05";
        assert_eq!(scan(format!("{start}\n{first}\n{second}\n{usage}"))[day].providers[&ProviderKind::Codex].local_tokens, 120);
        let delta = usage_row("2026-12-05T10:00:03Z", 950, 350);
        assert_eq!(scan(format!("{base}\n{delta}"))[day].providers[&ProviderKind::Codex].local_tokens, 350);
        let early = usage_row("2026-12-05T10:00:01.499Z", 200, 10);
        assert!(scan(format!("{start}\n{first}\n{early}")).is_empty());
        assert_eq!(scan(format!("{start}\n{second}\n{first}\n{early}"))[day].providers[&ProviderKind::Codex].local_tokens, 200);
        let bad = usage_row("invalid", 300, 30);
        let undated = first.replace("2026-12-05T10:00:01.100Z", "invalid");
        assert_eq!(scan(format!("{undated}\n{bad}"))["2026-12-06"].providers[&ProviderKind::Codex].local_tokens, 30);
        let numeric = format!("{undated}\n{bad}").replace("\"invalid\"", "0");
        assert_eq!(scan(numeric)["2026-12-06"].providers[&ProviderKind::Codex].local_tokens, 30);
        assert_eq!(scan(format!("{{}}\n{first}\n{early}"))[day].providers[&ProviderKind::Codex].local_tokens, 10);
    }

    #[test]
    fn codex_inherited_counters_apply_only_to_the_first_total_even_on_append() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        for marker in [r#","forked_from_id":"id""#, r#","history_base":{}"#, r#","parent_thread_id":"id""#, r#","subagent_history_start_ordinal":0"#, "", r#","history_base":null"#] {
            let log = codex_log(marker);
            let marked = !marker.is_empty() && !marker.ends_with("null");
            let path = fx.write(".codex/sessions/s.jsonl", &log[..log.find(CODEX_NEXT).unwrap()]);
            let mut cache = TranscriptCache::default();
            assert_eq!(cache.scan(&fx.0, now, None)["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, if marked { 50_000 } else { 300_000 });
            writeln!(File::options().append(true).open(&path).unwrap(), "{CODEX_NEXT}").unwrap();
            let days = cache.scan(&fx.0, now, None);
            let p = &days["2026-12-05"].providers[&ProviderKind::Codex];
            assert_eq!((cache.incremental_resumes, p.local_tokens), (1, if marked { 110_000 } else { 360_000 }));
            assert!((p.local_api_usd - if marked { 0.31875 } else { 0.69 }).abs() < 1e-9);
            assert_eq!(serde_json::to_value(&*days).unwrap(), serde_json::to_value(&*TranscriptCache::default().scan(&fx.0, now, None)).unwrap());
        }
        let log = codex_log(r#","history_base":true"#).replace("last_token_usage", "missing");
        fx.write(".codex/sessions/s.jsonl", log);
        assert_eq!(TranscriptCache::default().scan(&fx.0, now, None)["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 360_000);
        let log = codex_log(r#","history_base":true"#);
        fx.write(".codex/sessions/s.jsonl", format!("{{\"type\":\"session_meta\",\"payload\":{{}}}}\n{log}"));
        assert_eq!(TranscriptCache::default().scan(&fx.0, now, None)["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 360_000);
    }

    fn account(id: &str, monthly: f64) -> AccountAnalyticsInput {
        AccountAnalyticsInput { account_id: id.into(), label: id.into(), email: None, provider: ProviderKind::Codex, tier_label: "Test plan".into(), monthly_subscription_usd: monthly, weekly_capacity_tokens: 0 }
    }
    fn ledger(deltas: &[(i64, f64)]) -> AccountUsageLedger {
        AccountUsageLedger {
            provider: ProviderKind::Codex, last_weekly_used_pct: None, last_weekly_resets_at: None,
            seed_used_pct: 0.0, seed_window_resets_at: None,
            daily_deltas: deltas.iter().map(|&(ago, d)| DailyQuotaDelta { date: ymd_str(fixture_now().date_naive() - Duration::days(ago)), used_pct_delta: d }).collect(),
        }
    }
    fn fixture_report(h: &mut PersistedAnalyticsHistory, s: &PersistedStore, inputs: &[AccountAnalyticsInput], range: AnalyticsRange) -> UsageAnalytics {
        let mut subs = HashMap::new();
        for i in inputs { *subs.entry(i.provider).or_default() += i.monthly_subscription_usd; }
        let now = fixture_now();
        merge_account_history(h, s, inputs, now.date_naive());
        report_from_history(s, range, subs.values().sum(), &subs, inputs, now, h)
    }

    #[test]
    fn codex_rejects_all_charges_from_a_frame_with_a_bad_checksum() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let log = codex_log("");
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 4, 0]; // Checksum flag, one final raw block.
        frame.extend_from_slice(&(((log.len() as u32) << 3) | 1).to_le_bytes()[..3]);
        frame.extend_from_slice(log.as_bytes());
        frame.extend_from_slice(&[0; 4]);
        let bad = fx.write(".codex/sessions/bad.jsonl.zst", frame);
        File::open(bad).unwrap().set_modified(now.into()).unwrap();
        assert!(TranscriptCache::default().scan(&fx.0, now, None).is_empty());
        fx.codex("sessions/ok.jsonl", &log, now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        let pass = CodexPass::due(&mut Default::default(), &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        assert_eq!(scan.days["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 360_000);
    }

    #[test]
    fn codex_background_scan_catches_up_whole_days_and_skips_old_compressed_files_on_the_hot_path() {
        let (fx, now, mut cache) = (TranscriptFixture::new(), fixture_now(), TranscriptCache::default());
        let week = now - Duration::days(7);
        let log = codex_log("").replace("2026-12-05", "2026-11-29");
        fx.codex("sessions/a.jsonl.zst", &log, week);
        let today = fx.codex("archived_sessions/b.jsonl.zst", &codex_log("").replace("2026-12-05", "2026-12-06"), now);
        let hot = cache.scan(&fx.0, now, None);
        assert_eq!((cache.parses, hot.len(), hot["2026-12-06"].providers[&ProviderKind::Codex].local_tokens), (1, 1, 360_000));
        let path = fx.0.join("history.json");
        let mut cached = fixture_cache(&path);
        let files = codex_files(&fx.0).0;
        let pass = due(&mut cached, &files, now).unwrap();
        assert_eq!(pass.first_day, week.date_naive());
        let scan = pass.scan(&fx.0, &files).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        let history = load_history_archive(&path).0;
        assert_eq!((history.days.len(), history.days["2026-11-29"].providers[&ProviderKind::Codex].local_tokens), (1, 360_000));
        assert_eq!(history.codex_complete_until, Some(now));
        assert!(due(&mut cached, &files, now).is_none());

        fs::remove_file(today).unwrap();
        fx.codex("archived_sessions/c.jsonl.zst", &log, week + Duration::hours(1));
        let plain = fx.codex("sessions/d.jsonl", &log, week - Duration::hours(1));
        let files = codex_files(&fx.0).0;
        write_json_atomic_0600(&path, &PersistedAnalyticsHistory { codex_complete_until: Some(week), ..history }).unwrap();
        let mut cached = fixture_cache(&path);
        let pass = due(&mut cached, &files, now).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &pass.scan(&fx.0, &files).unwrap(), now).unwrap();
        let p = &cached.history.days["2026-11-29"].providers[&ProviderKind::Codex];
        assert_eq!((p.local_tokens, p.sessions), (1_080_000, 3));
        assert!(due(&mut cached, &files, now + Duration::days(1)).is_none());
        // A deleted chat is left out, one that Codex has compressed in between is not.
        let scanned = || pass.scan(&fx.0, &files).map(|s| s.days["2026-11-29"].providers[&ProviderKind::Codex].local_tokens);
        fs::remove_file(plain).unwrap();
        assert_eq!(scanned(), Some(720_000));
        fx.codex("sessions/d.jsonl.zst", &log, week - Duration::hours(1));
        assert_eq!(scanned(), Some(1_080_000));
        #[cfg(unix)] {
            std::os::unix::fs::symlink(fx.0.join("gone"), fx.0.join(".codex/sessions/link.jsonl")).unwrap();
            assert_eq!(codex_files(&fx.0).0.len(), 3);
            assert!(codex_files(&fx.0).1);
        }
        fs::remove_dir_all(fx.0.join(".codex")).unwrap();
        assert_eq!(scanned(), None);
    }

    #[test]
    fn codex_backfill_includes_days_before_the_first_file_and_archive_dates() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let log = codex_log("").replacen("2026-12-05", "2026-11-20", 2);
        fx.codex("archived_sessions/long.jsonl.zst", &log, now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        for upgrade in [false, true] {
            let mut h = PersistedAnalyticsHistory::default();
            if upgrade {
                h.days.entry("2026-12-05".into()).or_default().providers.entry(ProviderKind::Codex).or_default().local_tokens = 60_000;
            }
            let pass = CodexPass::due(&mut h, &files, now).unwrap();
            let scan = pass.scan(&fx.0, &files).unwrap();
            let p = &scan.days["2026-11-20"].providers[&ProviderKind::Codex];
            assert_eq!((p.local_tokens, p.sessions), (300_000, 1));
            assert_eq!(scan.days["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 60_000);
        }
        let mut h = PersistedAnalyticsHistory { codex_complete_until: Some(now - Duration::days(50)), ..Default::default() };
        fx.codex("sessions/plain.jsonl", &codex_log("").replace("2026-12-05", "2026-10-27"), now - Duration::days(40));
        let plain: Vec<_> = codex_files(&fx.0).0.into_iter().filter(|(p, _)| !is_zst(p)).collect();
        let pass = CodexPass::due(&mut h, &plain, now).unwrap();
        assert_eq!(pass.scan(&fx.0, &plain).unwrap().days["2026-10-27"].providers[&ProviderKind::Codex].local_tokens, 360_000);
    }

    #[test]
    fn a_resumed_chat_keeps_one_session_when_the_first_day_leaves_the_scan() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let log = codex_log("").replace(CODEX_NEXT, &CODEX_NEXT.replace("2026-12-05", "2026-12-06"));
        fx.write(".codex/sessions/chat.jsonl", log);
        let mut cache = TranscriptCache::default();
        let mut h = PersistedAnalyticsHistory::default();
        for lookback in [None, Some(1)] {
            merge_daily_scan_into_history(&mut h, &cache.scan(&fx.0, now, lookback), "2026-12-06", &HashMap::new(), false);
        }
        let report = fixture_report(&mut h, &Default::default(), &[], AnalyticsRange::All);
        assert_eq!((report.total_tokens_30d, report.total_sessions_30d, report.top_projects[0].sessions), (360_000, 1, 1));
    }

    #[test]
    fn codex_first_pass_keeps_its_first_day_if_the_app_is_closed_in_the_middle() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        fx.codex("sessions/old.jsonl.zst", &codex_log("").replace("2026-12-05", "2026-11-29"), now - Duration::days(7));
        fx.codex("sessions/new.jsonl", &codex_log(""), now - Duration::days(1));
        let (path, files) = (fx.0.join("history.json"), codex_files(&fx.0).0);
        let mut history = PersistedAnalyticsHistory::default();
        assert!(CodexPass::due(&mut history, &files, now).is_some());
        // The normal scan saves what it sees, then the app is closed.
        merge_daily_scan_into_history(&mut history, &TranscriptCache::default().scan(&fx.0, now, None), "2026-12-06", &HashMap::new(), true);
        write_json_atomic_0600(&path, &history).unwrap();
        let mut cached = fixture_cache(&path);
        assert_eq!(cached.history.days.keys().collect::<Vec<_>>(), ["2026-12-05"]);
        let pass = due(&mut cached, &files, now).unwrap();
        assert_eq!(ymd_str(pass.first_day), "2026-11-29");
        finish_codex_pass(&path, &mut cached, pass, &pass.scan(&fx.0, &files).unwrap(), now).unwrap();
        for day in ["2026-11-29", "2026-12-05"] { assert_eq!(cached.history.days[day].providers[&ProviderKind::Codex].local_tokens, 360_000); }
        assert!(due(&mut cached, &files, now + Duration::days(1)).is_none());
    }

    fn fixture_cache(path: &Path) -> CachedHistory {
        let (history, _, allow_persist) = load_history_archive(path);
        CachedHistory { scanned_at: Instant::now(), history: Arc::new(history), rev: 1, needs_write: false, allow_persist, disk: FileStamp::of(path) }
    }
    fn due(cached: &mut CachedHistory, files: &[(PathBuf, FileStamp)], now: DateTime<Utc>) -> Option<CodexPass> {
        CodexPass::due(Arc::make_mut(&mut cached.history), files, now)
    }

    fn inflated_history(extra: u64, cost: f64) -> Vec<u8> {
        let (tokens, usd) = (360_000 + extra, 0.69 + cost);
        serde_json::to_vec(&serde_json::json!({
            "schema_version":3, "updated_at":"2026-12-06T10:00:00Z",
            "days":{
                "2026-12-05":{
                    "providers":{"codex":{"local_tokens":tokens,"local_api_usd":usd,"sessions":4,"monthly_sub_usd_snapshot":100.0},"claude":{"local_tokens":90}},
                    "models":{"codex|gpt-6-codex":{"provider":"codex","model":"gpt-6-codex","tokens":tokens,"api_usd":usd}},
                    "projects":{"codex|app":{"provider":"codex","project":"app","tokens":tokens,"api_usd":usd,"sessions":3}},
                    "accounts":{"keep":{"provider":"codex","used_pct_delta":33.0,"monthly_sub_usd_snapshot":100.0}}
                },
                "2026-12-06":{"providers":{"codex":{"local_tokens":999}}}
            }
        })).unwrap()
    }

    #[test]
    fn codex_repair_backs_up_once_and_preserves_deleted_usage_and_other_rows() {
        for (name, extra, cost) in [("sessions/a.jsonl", 0, 0.0), ("archived_sessions/a.jsonl.zst", 40_000, 0.5)] {
            let (fx, now) = (TranscriptFixture::new(), fixture_now());
            let original = inflated_history(extra, cost);
            let path = fx.write("history.json", &original);
            let mut cached = fixture_cache(&path);
            let mut stale = fixture_cache(&path);
            fx.codex(name, &codex_log(r#","forked_from_id":"id""#), now - Duration::hours(22));
            fx.codex("sessions/live.jsonl", &codex_log(r#","history_base":{}"#).replace("2026-12-05", "2026-12-06"), now);
            let files = codex_files(&fx.0).0;
            let pass = due(&mut cached, &files, now).unwrap();
            let scan = pass.scan(&fx.0, &files).unwrap();
            finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
            let saved = fs::read(&path).unwrap();
            let history = load_history_archive(&path).0;
            let day = &history.days["2026-12-05"];
            let (p, m, pr) = (&day.providers[&ProviderKind::Codex], &day.models["codex|gpt-6-codex"], &day.projects["codex|app"]);
            for (tokens, usd) in [(p.local_tokens, p.local_api_usd), (m.tokens, m.api_usd), (pr.tokens, pr.api_usd)] {
                assert_eq!(tokens, 110_000 + extra);
                assert!((usd - (0.31875 + cost)).abs() < 1e-9);
            }
            assert_eq!((p.sessions, pr.sessions, p.monthly_sub_usd_snapshot), (4, 3, Some(100.0)));
            assert_eq!((day.providers[&ProviderKind::Claude].local_tokens, day.accounts["keep"].used_pct_delta), (90, Some(33.0)));
            assert_eq!(history.days["2026-12-06"].providers[&ProviderKind::Codex].local_tokens, 999);
            assert!(due(&mut cached, &files, now + Duration::hours(1)).is_none());
            finish_codex_pass(&path, &mut stale, pass, &scan, now).unwrap();
            assert_eq!(fs::read(&path).unwrap(), saved);
            assert_eq!(fs::read(fx.0.join("history.json.before-codex-fix")).unwrap(), original);
        }
    }

    #[test]
    fn codex_repair_does_not_charge_a_fork_against_a_rotated_project() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let path = fx.write("history.json", inflated_history(0, 0.0));
        let mut cached = fixture_cache(&path);
        let log = codex_log(r#","forked_from_id":"id""#).replace("/repo/app", "/repo/other");
        fx.codex("archived_sessions/other.jsonl.zst", &log, now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        let pass = due(&mut cached, &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        let h = Arc::make_mut(&mut cached.history);
        assert!(!merge_daily_scan_into_history(h, &scan.days, "2026-12-06", &HashMap::new(), false));
        let day = &h.days["2026-12-05"];
        let p = &day.providers[&ProviderKind::Codex];
        assert_eq!((p.local_tokens, day.models["codex|gpt-6-codex"].tokens), (470_000, 470_000));
        assert!((p.local_api_usd - 1.00875).abs() < 1e-9);
    }

    #[test]
    fn copied_only_day_preserves_usage_from_an_unrelated_rotated_project() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let path = fx.write("history.json", inflated_history(0, 0.0));
        let mut cached = fixture_cache(&path);
        let log = codex_log(r#","forked_from_id":"id""#).replace("/repo/app", "/repo/other")
            .replace("09:00:00Z", "10:00:00Z").replace("10:01:00Z", "10:00:00.500Z");
        fx.codex("sessions/other.jsonl", &log, now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        let pass = due(&mut cached, &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        assert!(scan.days.is_empty());
        assert_eq!(scan.old["2026-12-05"].codex_tokens(), 360_000);
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        let day = &cached.history.days["2026-12-05"];
        assert_eq!(day.codex_tokens(), 360_000);
        assert_eq!(day.models["codex|gpt-6-codex"].tokens, 360_000);
        assert_eq!(day.projects["codex|app"].tokens, 360_000);
        assert!((day.providers[&ProviderKind::Codex].local_api_usd - 0.69).abs() < 1e-9);
    }

    #[test]
    fn copy_only_fork_cannot_erase_a_rotated_project_on_an_otherwise_empty_day() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let mut original: serde_json::Value = serde_json::from_slice(&inflated_history(0, 0.0)).unwrap();
        let models = &mut original["days"]["2026-12-05"]["models"];
        models["codex|gpt-6-codex"]["tokens"] = 300_000.into();
        models["codex|gpt-6-codex"]["api_usd"] = 0.60.into();
        models["codex|mini"] = serde_json::json!({"provider":"codex","model":"mini","tokens":60000,"api_usd":0.09});
        let path = fx.write("history.json", serde_json::to_vec(&original).unwrap());
        let mut cached = fixture_cache(&path);
        let at = "2026-12-05T10:00:00Z";
        let meta = serde_json::json!({"timestamp":at,"type":"session_meta","payload":{"cwd":"/repo/other","forked_from_id":"p"}});
        fx.codex("archived_sessions/other.jsonl.zst", &format!("{meta}\n{}\n", usage_row(at, 500_000, 500_000)), now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        let pass = due(&mut cached, &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        assert!(scan.days.is_empty());
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        let history = read_good_archive(&path).unwrap();
        let day = &history.days["2026-12-05"];
        let p = &day.providers[&ProviderKind::Codex];
        assert_eq!((p.local_tokens, p.local_api_usd), (360_000, 0.69));
        assert_eq!((day.models["codex|gpt-6-codex"].tokens, day.models["codex|mini"].tokens), (300_000, 60_000));

        // The older scan may already have included part of the copied prefix.
        let mut partial: serde_json::Value = serde_json::from_slice(&inflated_history(40_000, 0.016)).unwrap();
        let projects = &mut partial["days"]["2026-12-05"]["projects"];
        projects["codex|app"] = original["days"]["2026-12-05"]["projects"]["codex|app"].clone();
        projects["codex|other"] = serde_json::json!({"provider":"codex","project":"other","tokens":40000,"api_usd":0.016,"sessions":1});
        let path = fx.write("partial.json", serde_json::to_vec(&partial).unwrap());
        finish_codex_pass(&path, &mut fixture_cache(&path), pass, &scan, now).unwrap();
        let partial = read_good_archive(&path).unwrap();
        let day = &partial.days["2026-12-05"];
        assert_eq!((day.codex_tokens(), day.models["codex|gpt-6-codex"].tokens, day.projects["codex|other"].tokens), (360_000, 360_000, 0));
    }

    #[test]
    fn upgrade_day_waits_for_the_backup_and_preserves_rotated_usage() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now() - Duration::days(1));
        let mut original: serde_json::Value = serde_json::from_slice(&inflated_history(40_000, 0.5)).unwrap();
        original["days"].as_object_mut().unwrap().remove("2026-12-06");
        original["updated_at"] = now.to_rfc3339().into();
        let original = serde_json::to_vec(&original).unwrap();
        let path = fx.write("history.json", &original);
        fx.codex("sessions/a.jsonl", &codex_log(r#","history_base":{}"#), now);
        let files = codex_files(&fx.0).0;
        let mut cached = fixture_cache(&path);
        let pass = due(&mut cached, &files, now).unwrap();
        let hot = TranscriptCache::default().scan(&fx.0, now, None);
        assert!(!merge_daily_scan_into_history(Arc::make_mut(&mut cached.history), &hot, "2026-12-05", &HashMap::new(), false));
        finish_codex_pass(&path, &mut cached, pass, &pass.scan(&fx.0, &files).unwrap(), now).unwrap();
        assert_eq!(fs::read(fx.0.join("history.json.before-codex-fix")).unwrap(), original);
        let h = Arc::make_mut(&mut cached.history);
        assert!(!merge_daily_scan_into_history(h, &hot, "2026-12-05", &HashMap::new(), false));
        let day = &h.days["2026-12-05"];
        assert_eq!(day.providers[&ProviderKind::Codex].local_tokens, 150_000);
        assert_eq!(day.models["codex|gpt-6-codex"].tokens, 150_000);
        assert_eq!(day.projects["codex|app"].tokens, 150_000);
    }

    #[test]
    fn codex_repair_retries_only_with_a_safe_backup_and_current_archive() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let original = inflated_history(0, 0.0);
        let path = fx.write("history.json", &original);
        let mut cached = fixture_cache(&path);
        fx.codex("sessions/a.jsonl.zst", &codex_log(r#","history_base":{}"#), now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        // With the clock set back, the archive has usage after today.
        assert!(due(&mut cached, &files, now - Duration::days(1)).is_none());
        let pass = due(&mut cached, &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        let backup = fx.0.join("history.json.before-codex-fix");
        fs::create_dir(&backup).unwrap();
        assert!(finish_codex_pass(&path, &mut cached, pass, &scan, now).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(cached.history.codex_complete_until.is_none());
        fs::remove_dir(&backup).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &scan, now - Duration::seconds(1)).unwrap();
        assert!(!backup.exists());
        let mut changed = load_history_archive(&path).0;
        changed.schema_version = HISTORY_SCHEMA_VERSION + 1;
        write_json_atomic_0600(&path, &changed).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        assert!(!backup.exists() && !load_history_archive(&path).2);
        let newer = inflated_history(40_000, 0.5);
        fx.write("history.json", &newer);
        backup_codex_history(&path, &backup).unwrap();
        assert!(backup_codex_history(&path, &backup).is_err());
        // The app was closed after the copy. Later an older nocap drops the field, and may count the inherited usage again.
        for (archived, usd) in [(400_000, 1.19), (150_000, 0.81875), (360_000, 0.69)] {
            let mut archive: serde_json::Value = serde_json::from_slice(&newer).unwrap();
            let p = &mut archive["days"]["2026-12-05"]["providers"]["codex"];
            p["local_tokens"] = archived.into();
            p["local_api_usd"] = usd.into();
            fx.write("history.json", serde_json::to_vec(&archive).unwrap());
            let mut cached = fixture_cache(&path);
            let pass = due(&mut cached, &files, now).unwrap();
            finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
            let p = &cached.history.days["2026-12-05"].providers[&ProviderKind::Codex];
            assert_eq!(p.local_tokens, 150_000, "{archived}");
            assert!((p.local_api_usd - 0.81875).abs() < 1e-9, "{archived}");
            assert_eq!(fs::read(&backup).unwrap(), newer);
        }
    }

    #[test]
    fn damaged_history_is_kept_and_a_running_repair_does_not_touch_it() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let path = fx.write("history.json", inflated_history(0, 0.0));
        let mut cached = fixture_cache(&path);
        fx.codex("sessions/a.jsonl", &codex_log(r#","forked_from_id":"id""#), now - Duration::days(1));
        let files = codex_files(&fx.0).0;
        let pass = due(&mut cached, &files, now).unwrap();
        let scan = pass.scan(&fx.0, &files).unwrap();
        let damaged = &inflated_history(0, 0.0)[..200];
        fx.write("history.json", damaged);
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        assert_eq!(fs::read(&path).unwrap(), damaged);
        assert!(!fx.0.join("history.json.before-codex-fix").exists());

        let mut cached = fixture_cache(&path);
        let kept = fs::read_dir(&fx.0).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("history.json.corrupt-")).unwrap();
        assert_eq!(fs::read(kept.path()).unwrap(), damaged);
        assert!(cached.allow_persist && cached.history.days.is_empty() && cached.disk.is_none());
        let pass = due(&mut cached, &files, now).unwrap();
        finish_codex_pass(&path, &mut cached, pass, &scan, now).unwrap();
        assert_eq!(load_history_archive(&path).0.days["2026-12-05"].providers[&ProviderKind::Codex].local_tokens, 110_000);
    }

    #[test]
    fn workflow_agents_and_moving_codex_rollouts_count_once() {
        let (fx, now, mut cache) = (TranscriptFixture::new(), Utc::now(), TranscriptCache::default());
        let today = ymd_str(now.date_naive());
        fx.write(".claude/projects/app/id/subagents/workflows/work/agent-a.jsonl",
            r#"{"timestamp":"2026-12-06T10:00:00Z","message":{"usage":{"output_tokens":75}}}"#.replace("2026-12-06", &today));
        let log = codex_log("").replace("2026-12-05", &today);
        let check = |cache: &mut TranscriptCache| {
            let days = cache.scan(&fx.0, now, Some(35));
            let providers = &days[&today].providers;
            let (claude, codex) = (&providers[&ProviderKind::Claude], &providers[&ProviderKind::Codex]);
            assert_eq!((claude.local_tokens, claude.sessions, codex.local_tokens, codex.sessions), (75, 0, 360_000, 1));
        };
        let live = fx.codex("sessions/2026/12/06/a.jsonl", &log, now);
        check(&mut cache);
        let archived = fx.codex("archived_sessions/a.jsonl", &log, now);
        check(&mut cache);
        fs::remove_file(live).unwrap();
        check(&mut cache);
        let packed = fx.codex("sessions/a.jsonl.zst", &log.replace("360000", "900000"), now);
        check(&mut cache);
        fs::remove_file(packed).unwrap();
        fs::remove_file(archived).unwrap();
        let packed = fx.codex("sessions/a.jsonl.zst", &log, now);
        check(&mut cache);
        let files = codex_files(&fx.0).0;
        fs::rename(packed, fx.0.join(".codex/archived_sessions/a.jsonl.zst")).unwrap();
        let moved = TranscriptCache::default().scan_with_codex(&fx.0, now, Some(35), files);
        assert_eq!(moved[&today].providers[&ProviderKind::Codex].local_tokens, 360_000);
        check(&mut cache);

        let old = now - Duration::days(8);
        let (day, log) = (ymd_str(old.date_naive()), codex_log("").replace("2026-12-05", &ymd_str(old.date_naive())));
        let plain = fx.codex("sessions/old.jsonl", &log, old);
        let files = codex_files(&fx.0).0;
        fs::remove_file(plain).unwrap();
        fx.codex("sessions/old.jsonl.zst", &log, old);
        let packed = TranscriptCache::default().scan_with_codex(&fx.0, now, Some(35), files);
        assert_eq!(packed[&day].providers[&ProviderKind::Codex].local_tokens, 360_000);
    }

    #[test]
    fn antigravity_scan_counts_cli_and_keeps_the_newest_copy_per_conversation() {
        let (fx, now, mut cache) = (TranscriptFixture::new(), fixture_now(), TranscriptCache::default());
        let write = |store, id, data: &str, age| {
            let path = fx.write(&format!(".gemini/{store}/brain/{id}/.system_generated/logs/transcript.jsonl"), data);
            File::open(&path).unwrap().set_modified((now - Duration::seconds(age)).into()).unwrap();
            path
        };
        write("antigravity-cli", "cli", "{}", 1);
        let cli = write("antigravity-cli", "shared", r#"{"model":"gemini-4-neon","output_tokens":30}"#, 3);
        write("antigravity", "shared", r#"{"model":"gemini-4-neon","output_tokens":70}"#, 2);
        for expected in [70, 30] {
            let days = cache.scan(&fx.0, now, None);
            let day = &days["2026-12-06"];
            let p = &day.providers[&ProviderKind::Antigravity];
            assert_eq!((p.sessions, p.local_tokens), (2, 500 + expected));
            assert!(p.local_api_usd > 0.0);
            assert_eq!(day.models.values().find(|m| m.model == "gemini-4-neon").unwrap().tokens, expected);
            File::open(&cli).unwrap().set_modified(now.into()).unwrap();
        }
    }

    #[test]
    fn synthetic_transcript_refresh_timing() {
        let fx = TranscriptFixture::new();
        let usage = r#"{"cwd":"/fixture","timestamp":"2026-12-02T12:00:00Z","message":{"usage":{"output_tokens":10}}}"#;
        let output = format!(r#"{{"cwd":"/fixture","type":"tool_result","content":"{}"}}"#, "x".repeat(3900));
        let transcript = format!("{usage}\n{output}\n").repeat(64);
        for n in 0..32 { fx.write(&format!(".claude/projects/example/{n}.jsonl"), &transcript); }
        let active = fx.write(".claude/projects/example/active.jsonl", format!("{usage}\n"));
        let (now, mut cache) = (fixture_now(), TranscriptCache::default());
        let t0 = Instant::now(); let cold = cache.scan(&fx.0, now, None); let cold_t = t0.elapsed();
        let t1 = Instant::now(); let warm = cache.scan(&fx.0, now, Some(35)); let warm_t = t1.elapsed();
        let t1b = Instant::now(); let warm_hit = cache.scan(&fx.0, now, Some(35)); let hit_t = t1b.elapsed();
        writeln!(fs::OpenOptions::new().append(true).open(active).unwrap(), "{usage}\n{output}").unwrap();
        let t2 = Instant::now(); let changed = cache.scan(&fx.0, now, Some(35)); let chg_t = t2.elapsed();
        let tok = |d: &BTreeMap<String, DailyArchive>| d["2026-12-02"].providers[&ProviderKind::Claude].local_tokens;
        assert_eq!((tok(&cold), tok(&warm), tok(&warm_hit), tok(&changed), cache.parses, cache.incremental_resumes), ((32 * 64 + 1) * 10, (32 * 64 + 1) * 10, (32 * 64 + 1) * 10, (32 * 64 + 2) * 10, 34, 1));
        let history = PersistedAnalyticsHistory { days: (*changed).clone(), ..Default::default() };
        for range in [AnalyticsRange::Days30, AnalyticsRange::Days90, AnalyticsRange::Days365, AnalyticsRange::Days1095, AnalyticsRange::All] {
            let t = Instant::now();
            let r = report_from_history(&Default::default(), range, 0.0, &HashMap::new(), &[], now, &history);
            assert_eq!(r.total_tokens_30d, tok(&changed));
            eprintln!("{} report: {:?}", range.as_str(), t.elapsed());
        }
        eprintln!("synthetic scan (33 files): cold {cold_t:?}, warm {warm_t:?}, cached-agg {hit_t:?}, ~4KB append {chg_t:?}");
    }

    #[test]
    fn incremental_append_resumes_from_offset_and_report_cache_hits() {
        let fx = TranscriptFixture::new();
        let c1 = r#"{"cwd":"/repo/app","timestamp":"2026-12-05T10:00:00Z","message":{"id":"m1","model":"claude-sonnet-4","usage":{"input_tokens":100,"output_tokens":50}}}"#;
        let fill = format!(r#"{{"cwd":"/repo/app","type":"tool_result","content":"{}"}}"#, "y".repeat(4000));
        let cpath = fx.write(".claude/projects/app/s.jsonl", format!("{c1}\n{}\n", fill.repeat(100)));
        let xpath = fx.write(".codex/sessions/s.jsonl", concat!(
            r#"{"timestamp":"2026-12-05T09:00:00Z","type":"session_meta","payload":{"cwd":"/repo/cdx"}}"#, "\n",
            r#"{"timestamp":"2026-12-05T09:00:01Z","type":"turn_context","payload":{"model":"gpt-6.2-astra","service_tier":"priority"}}"#, "\n",
            r#"{"timestamp":"2026-12-05T09:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":1000},"last_token_usage":{"input_tokens":1000}}}}"#, "\n",
        ));
        let (now, mut cache) = (fixture_now(), TranscriptCache::default());
        let _ = cache.scan(&fx.0, now, None);
        let cold_bytes = cache.bytes_read;
        assert!(cold_bytes > 400_000);
        writeln!(fs::OpenOptions::new().append(true).open(&cpath).unwrap(), "{}", concat!(
            r#"{"timestamp":"2026-12-05T10:01:00Z","message":{"id":"m1","model":"claude-sonnet-4","usage":{"input_tokens":100,"output_tokens":90}}}"#, "\n",
            r#"{"timestamp":"2026-12-05T10:02:00Z","message":{"id":"m2","model":"claude-sonnet-4","usage":{"input_tokens":200,"output_tokens":10}}}"#,
        )).unwrap();
        writeln!(fs::OpenOptions::new().append(true).open(&xpath).unwrap(), r#"{{"timestamp":"2026-12-05T09:05:00Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":2500,"cached_input_tokens":500,"output_tokens":0,"total_tokens":2500}},"last_token_usage":{{"input_tokens":1500}}}}}}}}"#).unwrap();
        let inc = cache.scan(&fx.0, now, None);
        assert!(cache.bytes_read - cold_bytes < 2000 && cache.incremental_resumes == 2);
        let fresh = TranscriptCache::default().scan(&fx.0, now, None);
        assert_eq!((inc["2026-12-05"].providers[&ProviderKind::Claude].local_tokens, inc["2026-12-05"].providers[&ProviderKind::Codex].local_tokens), (400, 2500));
        assert_eq!(serde_json::to_value(&*inc).unwrap(), serde_json::to_value(&*fresh).unwrap());

        // Report cache sub-ms hit + revision invalidation
        let mut store = PersistedStore::default();
        store.usage_ledger.insert("a".into(), ledger(&[(6, 50.0), (1, 30.0)]));
        let (inputs, subs) = ([account("a", 200.0)], HashMap::from([(ProviderKind::Codex, 200.0)]));
        let mut h = PersistedAnalyticsHistory::default();
        merge_account_history(&mut h, &store, &inputs, now.date_naive());
        let mut rc = ReportCache::default();
        let k1 = ReportKey { history_rev: 1, range: AnalyticsRange::Days30, today_days: now.date_naive().num_days_from_ce(), input_hash: report_input_hash(&store, 200.0, &subs, &inputs, now) };
        let r1 = report_from_history(&store, AnalyticsRange::Days30, 200.0, &subs, &inputs, now, &h);
        rc.put(k1, r1.clone());
        let t = Instant::now();
        let hit = rc.get(k1, now + Duration::seconds(5)).unwrap();
        eprintln!("report cache hit: {:?}", t.elapsed());
        assert_eq!((hit.overall_utilization_pct, hit.generated_at), (r1.overall_utilization_pct, now + Duration::seconds(5)));
        assert!(rc.get(ReportKey { history_rev: 2, ..k1 }, now).is_none());
    }

    #[test]
    fn invalid_utf8_costs_only_its_own_line_and_keeps_offsets_exact() {
        type Row = fn(&str, u64) -> String;
        let providers: [(&str, Row); 3] = [
            (".claude/projects/app/s.jsonl", |note, n| format!(r#"{{"timestamp":"2026-12-05T10:00:00Z","message":{{"id":"m{n}","usage":{{"output_tokens":{n}}},"content":"{note}"}}}}"#)),
            (".codex/sessions/s.jsonl", |note, n| format!(r#"{{"timestamp":"2026-12-05T10:00:00Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{n}}}}},"note":"{note}"}}}}"#)),
            (".gemini/antigravity/brain/a/.system_generated/logs/transcript.jsonl", |note, n| format!(r#"{{"created_at":"2026-12-05T10:00:00Z","output_tokens":{n},"content":"{note}"}}"#)),
        ];
        // `@` stands for a byte that is not UTF-8. Usage rows: whole, a bad byte in the text, cut off by a crash, whole.
        let log = |row: Row, n: u64| -> Vec<u8> {
            let cut = row("cut off @", n * 4);
            let text = format!("{}\n@@ raw tool output \"usage\" \"token_count\" \"_tokens\"\n{}\n{}\n{}\n", row("", n), row("a @ b", n * 2), &cut[..=cut.find('@').unwrap()], row("", n * 8));
            text.bytes().map(|b| if b == b'@' { 0xff } else { b }).collect()
        };
        let (fx, now, mut cache) = (TranscriptFixture::new(), fixture_now(), TranscriptCache::default());
        let paths = providers.map(|(rel, row)| fx.write(rel, log(row, 1)));
        let on_disk = || paths.iter().map(|p| fs::metadata(p).unwrap().len()).sum::<u64>();
        let tokens = |days: &BTreeMap<String, DailyArchive>| [ProviderKind::Claude, ProviderKind::Codex, ProviderKind::Antigravity].map(|p| days["2026-12-05"].providers[&p].local_tokens);
        // Codex rows carry running totals, so its last one stands for them all. The second scan finds nothing to read again.
        for _ in 0..2 {
            assert_eq!(tokens(&cache.scan(&fx.0, now, None)), [1 + 2 + 8, 8, 1 + 2 + 8]);
            assert_eq!((cache.parses, cache.bytes_read), (3, on_disk()));
        }
        for (path, (_, row)) in paths.iter().zip(providers) {
            fs::OpenOptions::new().append(true).open(path).unwrap().write_all(&log(row, 16)).unwrap();
        }
        let resumed = cache.scan(&fx.0, now, None);
        assert_eq!(tokens(&resumed), [(1 + 2 + 8) * 17, 128, (1 + 2 + 8) * 17]);
        assert_eq!((cache.parses, cache.incremental_resumes, cache.bytes_read), (6, 3, on_disk()));
        let cold = TranscriptCache::default().scan(&fx.0, now, None);
        assert_eq!(serde_json::to_value(&*resumed).unwrap(), serde_json::to_value(&*cold).unwrap());
    }

    #[test]
    fn transcript_lines_decode_raw_bytes_and_still_report_read_errors() {
        // Starts with a whole character and ends inside one, with no newline after it.
        let raw = b"\xed\x95\x9c\r\n\xfftail\n\nend \xed\x95".as_slice();
        for capacity in [1, 4, 64 * 1024] {
            let mut lines = TranscriptLines::new(BufReader::with_capacity(capacity, raw));
            for expected in ["한", "\u{fffd}tail", "", "end \u{fffd}"] { assert_eq!(lines.next().as_deref(), Some(expected)); }
            assert!(lines.next().is_none());
            assert_eq!((lines.bytes_read, lines.ended_with_nl, lines.failed), (raw.len() as u64, false, false));
        }
        // An unreadable file, unlike a malformed line, must still be retried on the next scan.
        struct Unreadable;
        impl std::io::Read for Unreadable { fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> { Err(std::io::Error::other("unreadable")) } }
        let mut lines = TranscriptLines::new(BufReader::new(std::io::Read::chain(b"whole\npart".as_slice(), Unreadable)));
        assert_eq!(lines.next().as_deref(), Some("whole"));
        assert!(lines.next().is_none());
        assert_eq!((lines.bytes_read, lines.failed), (6, true));
    }

    #[test]
    fn cached_transcripts_match_cold_reports_and_cutoffs() {
        let (fx, now) = (TranscriptFixture::new(), fixture_now());
        let mut log = String::new();
        for (ago, tok) in [(1200, 1), (400, 2), (150, 4), (45, 8), (0, 16)] {
            log += &format!(r#"{{"timestamp":"{}","message":{{"id":"id-{ago}","usage":{{"input_tokens":{}}}}}}}"#, (now - Duration::days(ago)).to_rfc3339(), tok * 1_000_000);
            log.push('\n');
        }
        fx.write(".claude/projects/example/history.jsonl", &log);
        let mut cache = TranscriptCache::default();
        assert_eq!(cache.scan(&fx.0, now, Some(35)).len(), 1);
        let cold = TranscriptCache::default().scan(&fx.0, now, None);
        for (range, exp) in [(AnalyticsRange::Days30, 16), (AnalyticsRange::Days90, 24), (AnalyticsRange::Days365, 28), (AnalyticsRange::Days1095, 30), (AnalyticsRange::All, 31), (AnalyticsRange::Days30, 16)] {
            let days = cache.scan(&fx.0, now, None);
            assert_eq!(cache.parses, 1);
            let rep = |d: &BTreeMap<String, DailyArchive>| report_from_history(&Default::default(), range, 0.0, &HashMap::new(), &[], now, &PersistedAnalyticsHistory { days: d.clone(), ..Default::default() });
            let actual = rep(&days);
            assert_eq!((actual.total_tokens_30d, actual.api_equivalent_usd_30d, actual.total_sessions_30d, actual.daily_14d.last().unwrap().tokens), (exp * 1_000_000, exp as f64 * 3.0, usize::from(range == AnalyticsRange::All), 16_000_000));
            assert_eq!(serde_json::to_vec(&actual).unwrap(), serde_json::to_vec(&rep(&cold)).unwrap());
        }

        let fx2 = TranscriptFixture::new();
        let active = fx2.write(".claude/projects/example/active.jsonl", r#"{"cwd":"/fixture/app"}"#);
        let other = fx2.write(".claude/projects/example/subagents/other.jsonl", r#"{"timestamp":"2026-12-06T00:00:00Z","message":{"id":"shared","usage":{"input_tokens":20}}}"#);
        let mut c2 = TranscriptCache::default();
        let totals = |c: &mut TranscriptCache| { let p = &c.scan(&fx2.0, now, None)["2026-12-06"].providers[&ProviderKind::Claude]; (p.local_tokens, p.sessions) };
        assert_eq!((totals(&mut c2), c2.parses), ((20, 0), 2));
        let mut file = fs::OpenOptions::new().append(true).open(active).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        writeln!(file, "\n{{\"timestamp\":\"2026-12-06T01:00:00Z\",\"message\":{{\"id\":\"shared\",\"usage\":{{\"input_tokens\":40}}}}}}").unwrap();
        file.set_modified(modified).unwrap();
        assert_eq!((totals(&mut c2), c2.parses, c2.shared_ids.contains("shared")), ((40, 1), 3, true));
        fs::remove_file(other).unwrap();
        assert_eq!((totals(&mut c2), c2.parses, c2.files.len(), c2.shared_ids.is_empty()), ((40, 1), 3, 1, true));

        let fx3 = TranscriptFixture::new();
        fx3.write(".codex/sessions/mixed.jsonl", concat!(
            r#"{"type":"session_meta","timestamp":"2026-11-01T08:00:00Z","payload":{"cwd":"/tmp/old"}}"#, "\n",
            r#"{"type":"event_msg","timestamp":"2026-11-01T11:59:59Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":60}}}}"#, "\n",
            r#"{"type":"event_msg","timestamp":"2026-11-01T12:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":90}}}}"#, "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":100}}}}"#,
        ));
        fx3.write(".claude/projects/test/mixed.jsonl", concat!(
            r#"{"timestamp":"2026-10-31T00:00:00Z","message":{"id":"turn","usage":{"input_tokens":100}}}"#, "\n",
            r#"{"cwd":"/tmp/chosen"}"#, "\n",
            r#"{"timestamp":"2026-11-01T11:00:00Z","message":{"id":"turn","usage":{"input_tokens":80}}}"#, "\n",
            r#"{"timestamp":"2026-11-01T12:00:00Z","cwd":"/tmp/chosen","message":{"id":"turn","us\u0061ge":{"input_tokens":70}}}"#, "\n",
            r#"{"timestamp":"2026-11-01T11:59:59Z","message":{"usage":{"input_tokens":9}}}"#, "\n",
            r#"{"timestamp":"2026-11-01T12:00:00Z","message":{"usage":{"input_tokens":5}}}"#,
        ));
        let ag_path = fx3.write(".gemini/antigravity/brain/a/.system_generated/logs/transcript.jsonl", r#"{"created_at":"2026-11-01T11:59:59Z","model":"gemini-old","cache_write_tokens":27}"#);
        let mtime_day = ymd_str(DateTime::<Utc>::from(fs::metadata(ag_path).unwrap().modified().unwrap()).date_naive());
        let mut c3 = TranscriptCache::default();
        let all = c3.scan(&fx3.0, now, None);
        assert_eq!((all["2026-10-31"].providers[&ProviderKind::Claude].local_tokens, all["2026-11-01"].providers[&ProviderKind::Antigravity].local_tokens, all["2026-11-01"].providers[&ProviderKind::Codex].local_tokens), (100, 27, 100));
        let clip = c3.scan(&fx3.0, now, Some(35));
        assert_eq!((c3.parses, clip["2026-11-01"].providers[&ProviderKind::Codex].local_tokens, clip["2026-11-01"].providers[&ProviderKind::Codex].sessions), (3, 40, 1));
        // The winning revision and session are already archived on Oct 31. The dated AG usage needs no estimate.
        assert_eq!((clip["2026-11-01"].projects["claude|chosen"].sessions, clip["2026-11-01"].providers[&ProviderKind::Claude].local_tokens), (0, 5));
        assert!(clip.get(&mtime_day).is_none_or(|d| !d.providers.contains_key(&ProviderKind::Antigravity)));
        let mut h = PersistedAnalyticsHistory { days: (*all).clone(), ..Default::default() };
        assert!(!merge_daily_scan_into_history(&mut h, &clip, "2026-12-06", &HashMap::new(), false));
        let r = fixture_report(&mut h, &Default::default(), &[], AnalyticsRange::All);
        assert_eq!((r.total_tokens_30d, r.total_sessions_30d), (100 + 14 + 27 + 100, 3));

        let fx4 = TranscriptFixture::new();
        let up = fx4.write(".codex/sessions/undated.jsonl", r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":10}}}}"#);
        File::options().write(true).open(up).unwrap().set_modified(SystemTime::now() - std::time::Duration::from_secs(40 * 86400)).unwrap();
        let mut c4 = TranscriptCache::default();
        assert!(c4.scan(&fx4.0, now, Some(35)).is_empty() && c4.parses == 0);
        for offset in [0, 1] {
            let date = now + Duration::days(offset);
            let p = &c4.scan(&fx4.0, date, None)[&ymd_str(date.date_naive())].providers[&ProviderKind::Codex];
            assert_eq!((p.local_tokens, p.sessions, c4.parses, c4.scan(&fx4.0, date, Some(35)).is_empty()), (10, 1, 1, true));
        }
    }

    #[test]
    fn weekly_seed_uses_seven_utc_days_and_the_same_full_burn_threshold() {
        let now = fixture_now();
        let mut l = ledger(&[]);
        l.seed_used_pct = 96.0;
        l.seed_window_resets_at = Some(now + Duration::hours(1));
        let store = PersistedStore { usage_ledger: HashMap::from([("a".into(), l)]), ..Default::default() };
        let mut input = account("a", 100.0);
        input.weekly_capacity_tokens = 1_000;
        let mut h = PersistedAnalyticsHistory::default();
        for ago in [6, 7] {
            let day = h.days.entry(ymd_str(now.date_naive() - Duration::days(ago))).or_default();
            day.providers.entry(ProviderKind::Codex).or_default().local_tokens = 100;
        }
        for range in [AnalyticsRange::Days7, AnalyticsRange::Days30] {
            let r = fixture_report(&mut h, &store, std::slice::from_ref(&input), range);
            assert_eq!(r.remote_tokens_30d, 860);
            assert_eq!(r.by_account[0].full_burn_weeks, 1);
        }
    }

    #[test]
    fn efficiency_weighting_seeds_and_csv() {
        let (now, mut store) = (fixture_now(), PersistedStore::default());
        store.usage_ledger.insert("over".into(), ledger(&[(6, 65.0), (1, 75.0)]));
        let a = &fixture_report(&mut Default::default(), &store, &[account("over", 500.0)], AnalyticsRange::Days30).by_account[0];
        assert_eq!((a.tracked_days, a.active_days, a.full_burn_weeks, a.expected_pct, a.total_burned_pct, a.utilization_pct, a.utilized_usd, a.idle_usd, a.status.as_str(), a.is_estimated), (7, 2, 1, 100.0, 140.0, Some(140.0), 500.0, 0.0, "over_utilized", false));

        store.usage_ledger.clear();
        store.usage_ledger.insert("under".into(), ledger(&[(6, 10.0), (0, 25.0)]));
        let a = &fixture_report(&mut Default::default(), &store, &[account("under", 200.0)], AnalyticsRange::Days30).by_account[0];
        assert_eq!((a.utilization_pct, a.utilized_usd, a.idle_usd, a.status.as_str()), (Some(35.0), 70.0, 130.0, "under_used"));

        store.usage_ledger.clear();
        store.usage_ledger.insert("new".into(), ledger(&[(0, 10.0)]));
        store.usage_ledger.insert("est".into(), ledger(&[(6, 5.0)]));
        let mut new = account("new", 20.0); new.label = "A, \"quoted\" account".into();
        let r = fixture_report(&mut Default::default(), &store, &[new.clone(), account("est", 0.0)], AnalyticsRange::Days30);
        assert_eq!((r.by_account[1].account_id.as_str(), r.by_account[1].status.as_str(), r.by_account[1].tracked_days, r.by_account[1].expected_pct, r.by_account[1].is_estimated), ("new", "measuring", 1, 14.3, true));
        assert!(export_analytics_csv(&r).contains("account,codex,\"A, \"\"quoted\"\" account\""));
        store.usage_ledger.remove("est");
        assert_eq!(fixture_report(&mut Default::default(), &store, &[new], AnalyticsRange::Days30).by_provider[0].status, "measuring");

        store.usage_ledger.clear();
        store.usage_ledger.insert("many".into(), ledger(&[(6, 100.0), (5, 100.0), (4, 100.0), (3, 100.0), (2, 100.0), (1, 100.0)]));
        store.usage_ledger.insert("weeks".into(), ledger(&[(13, 96.0), (6, 95.0)]));
        let r = fixture_report(&mut Default::default(), &store, &[account("many", 200.0), account("weeks", 100.0)], AnalyticsRange::Days30);
        assert_eq!((r.by_account[0].total_burned_pct, r.by_account[0].utilization_pct, r.by_account[0].full_burn_weeks, r.by_account[0].utilized_usd, r.by_account[0].idle_usd), (600.0, Some(500.0), 1, 200.0, 0.0));
        assert_eq!((r.by_account[1].total_burned_pct, r.by_account[1].utilization_pct, r.by_account[1].full_burn_weeks), (191.0, Some(95.5), 2));

        store.usage_ledger.clear();
        store.usage_ledger.insert("a".into(), ledger(&[(6, 70.0), (0, 30.0)]));
        store.usage_ledger.insert("b".into(), ledger(&[(6, 20.0), (0, 30.0)]));
        let mut h = PersistedAnalyticsHistory::default();
        for ago in [0, 4] { h.days.entry(ymd_str(now.date_naive() - Duration::days(ago))).or_default().providers.entry(ProviderKind::Codex).or_default().sessions = 1; }
        let r = fixture_report(&mut h, &store, &[account("b", 200.0), account("a", 500.0)], AnalyticsRange::Days30);
        assert_eq!((r.by_provider[0].utilization_pct, r.by_provider[0].utilized_usd, r.by_provider[0].idle_usd, r.by_provider[0].active_days, r.by_provider[0].status.as_str(), r.overall_utilization_pct, r.period_subscription_usd), (Some(85.7), 600.0, 100.0, 3, "well_used", Some(85.7), 700.0));

        store.usage_ledger.clear();
        store.usage_ledger.insert("fa".into(), ledger(&[(6, 50.0)]));
        store.usage_ledger.insert("fb".into(), ledger(&[(6, 10.0)]));
        let r = fixture_report(&mut Default::default(), &store, &[account("fa", 0.0), account("fb", 0.0), account("paid", 200.0)], AnalyticsRange::Days30);
        assert_eq!((r.by_provider[0].utilization_pct, r.overall_utilization_pct, r.by_account.last().unwrap().status.as_str()), (Some(30.0), None, "measuring"));

        store.usage_ledger.clear();
        let (mut claude, mut cl) = (account("claude", 200.0), ledger(&[(6, 50.0)]));
        claude.provider = ProviderKind::Claude; cl.provider = ProviderKind::Claude;
        store.usage_ledger.insert("claude".into(), cl);
        store.usage_ledger.insert("codex".into(), ledger(&[(6, 100.0)]));
        store.usage_ledger.insert("free".into(), ledger(&[(6, 5.0)]));
        let r = fixture_report(&mut Default::default(), &store, &[claude, account("codex", 500.0), account("free", 0.0), account("unk", 1000.0)], AnalyticsRange::Days30);
        assert_eq!((r.by_provider.len(), r.by_provider[0].utilization_pct, r.by_provider[1].utilization_pct, r.overall_utilization_pct, r.total_utilized_usd, r.total_idle_usd), (2, Some(100.0), Some(50.0), Some(85.7), 600.0, 100.0));

        let mut rec: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"ultra","provider":"claude","source":"manual","label":"Ultra","enabled":true,
            "windows":[{"id":"seven_day_overage_included","label":"Fable Weekly","remaining_percent":0.0},{"id":"seven_day","label":"Weekly (7d)","remaining_percent":96.0}]
        })).unwrap();
        assert_eq!(weekly_snapshot(&rec, now), Some(4.0));
        rec.windows[1].resets_at = Some(now - Duration::seconds(1));
        assert_eq!(weekly_snapshot(&rec, now), None);

        store.usage_ledger.clear();
        let mut l = ledger(&[(0, 10.0)]); l.seed_used_pct = 75.0; l.seed_window_resets_at = Some(now + Duration::days(2));
        store.usage_ledger.insert("seeded".into(), l);
        store.accounts.push(serde_json::from_value(serde_json::json!({"id":"seeded","provider":"codex","source":"manual","label":"seeded","enabled":true,"windows":[{"id":"weekly","label":"Weekly","used_percent":85.0,"window_seconds":604800}]})).unwrap());
        let inputs = [account("seeded", 100.0)];
        let a = &fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30).by_account[0];
        assert_eq!((a.utilization_pct, a.total_burned_pct, a.expected_pct, a.tracked_days, a.active_days, a.status.as_str(), a.is_estimated), (Some(85.0), 85.0, 100.0, 1, 1, "well_used", true));
        store.usage_ledger.clear();
        let a = &fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30).by_account[0];
        assert_eq!((a.utilization_pct, a.active_days), (Some(85.0), 0));
        store.accounts.clear();
        store.usage_ledger.insert("seeded".into(), ledger(&[(0, 90.0)]));
        assert_eq!(fixture_report(&mut Default::default(), &store, &inputs, AnalyticsRange::Days30).by_account[0].utilization_pct, Some(90.0));
    }

    #[test]
    fn v2_history_upgrade_long_ranges_pricing_and_codex_deltas() {
        let path = std::env::temp_dir().join(format!("nocap-fixture-{}.json", uuid::Uuid::new_v4()));
        let local = serde_json::json!({"codex":{"local_tokens":400,"local_api_usd":3.0,"sessions":7,"fast_tokens":50,"fast_api_usd":1.0,"monthly_sub_usd_snapshot":100.0}});
        let v2 = serde_json::json!({"schema_version":2,"updated_at":"2026-11-30T00:00:00Z","days":{"2026-11-30":{"providers":local,"models":{},"projects":{}},"2020-01-01":{"providers":local,"models":{},"projects":{}}}});
        fs::write(&path, serde_json::to_vec(&v2).unwrap()).unwrap();
        let (mut history, backfill, _) = load_history_archive(&path);
        assert!(!backfill);
        let mut scan: BTreeMap<String, DailyArchive> = BTreeMap::new();
        scan.entry("2026-11-30".into()).or_default().providers.entry(ProviderKind::Codex).or_default().local_tokens = 1;
        assert!(merge_daily_scan_into_history(&mut history, &scan, "2026-12-06", &HashMap::new(), backfill));
        let (inputs, mut store) = ([account("archived", 200.0)], PersistedStore::default());
        store.usage_ledger.insert("archived".into(), ledger(&[(6, 20.0), (3, 30.0)]));
        assert!(merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        store.usage_ledger.insert("archived".into(), ledger(&[(6, 5.0), (3, 35.0), (0, 10.0)]));
        assert!(merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        assert!(!merge_account_history(&mut history, &store, &inputs, fixture_now().date_naive()));
        write_json_atomic_0600(&path, &history).unwrap();
        let (mut restored, backfill, _) = load_history_archive(&path);
        fs::remove_file(path).unwrap();
        assert!(!backfill && restored.schema_version == 3);
        let ser = serde_json::to_value(&restored).unwrap();
        for day in ["2020-01-01", "2026-11-30"] { for f in ["providers", "models", "projects"] { assert_eq!(ser["days"][day][f], v2["days"][day][f]); } }
        assert_eq!((ser["days"]["2026-11-30"]["accounts"]["archived"]["used_pct_delta"].as_f64(), ser["days"]["2026-12-06"]["accounts"]["archived"]["monthly_sub_usd_snapshot"].as_f64()), (Some(20.0), Some(200.0)));
        for range in [AnalyticsRange::Days365, AnalyticsRange::Days1095, AnalyticsRange::All] {
            let r = fixture_report(&mut restored, &PersistedStore::default(), &[], range);
            let a = &r.by_account[0];
            assert_eq!((a.utilization_pct, a.utilized_usd, a.idle_usd, r.overall_utilization_pct, r.by_provider[0].active_days), (Some(65.0), 130.0, 70.0, Some(65.0), 3 + u32::from(range == AnalyticsRange::All)));
        }

        let mut h2 = PersistedAnalyticsHistory::default();
        for (ago, delta, price) in [(1200, 50.0, 50.0), (400, 90.0, 100.0), (6, 35.0, 200.0), (0, 0.5, 200.0)] {
            h2.days.entry(ymd_str(fixture_now().date_naive() - Duration::days(ago))).or_default().accounts.insert("old".into(), DailyAccountArchive { provider: ProviderKind::Claude, used_pct_delta: Some(delta), monthly_sub_usd_snapshot: Some(price) });
        }
        for (range, days, burn, active, period) in [
            (AnalyticsRange::Days365, 7, 35.5, 1, (358.0 * 100.0 + 7.0 * 200.0) / 30.4375),
            (AnalyticsRange::from_str_lossy(Some("3y")), 401, 125.5, 2, (694.0 * 50.0 + 394.0 * 100.0 + 7.0 * 200.0) / 30.4375),
            (AnalyticsRange::All, 1201, 175.5, 3, (800.0 * 50.0 + 394.0 * 100.0 + 7.0 * 200.0) / 30.4375),
        ] {
            let r = fixture_report(&mut h2, &Default::default(), &[], range);
            let a = &r.by_account[0];
            assert_eq!((a.tracked_days, a.total_burned_pct, a.active_days, a.period_subscription_usd, r.by_provider[0].period_subscription_usd), (days, burn, active, round1(period), round1(period)));
        }

        for (p, m, exp) in [
            (ProviderKind::Codex, "gpt-6.2-astra", (8.0, 40.0, 0.40, 10.0)), (ProviderKind::Codex, "gpt-6.1-sol", (2.0, 10.0, 0.10, 2.5)),
            (ProviderKind::Claude, "claude-opus-5-5", (4.0, 20.0, 0.2, 5.0)), (ProviderKind::Claude, "claude-fable-5-2", (8.0, 40.0, 0.2, 10.0)),
            (ProviderKind::Claude, "claude-opus-5-6", (4.0, 20.0, 0.2, 5.0)), (ProviderKind::Claude, "claude-opus-5", (5.0, 25.0, 0.5, 6.25)),
            (ProviderKind::Claude, "claude-sonnet-5-6", (2.0, 10.0, 0.1, 2.5)), (ProviderKind::Claude, "claude-sonnet-4-6", (3.0, 15.0, 0.3, 3.75)),
            (ProviderKind::Claude, "claude-haiku-5-5", (0.1, 0.5, 0.01, 0.125)), (ProviderKind::Claude, "claude-haiku-4-5", (1.0, 5.0, 0.1, 1.25)),
            (ProviderKind::Antigravity, "claude-opus-5-6-high", (4.0, 20.0, 0.2, 5.0)),
            (ProviderKind::Claude, "claude-opus-4-1", (15.0, 75.0, 1.5, 18.75)), (ProviderKind::Antigravity, "gemini-4-neon-xhigh", (3.0, 15.0, 0.15, 3.0)),
            (ProviderKind::Antigravity, "gemini-4-hydrogen-tiered-high", (1.5, 7.5, 0.075, 1.875)),
        ] { assert_eq!(model_pricing_per_million(p, m), exp); }
        for (t, exp) in [("priority", (2.0, Some("Fast 2×"))), ("ultrafast", (3.0, Some("Ultrafast 3×"))), ("flex", (0.5, Some("Flex 0.5×"))), ("default", (1.0, None))] {
            assert_eq!(codex_tier_multiplier(t), exp);
        }
        assert_eq!(claude_speed_multiplier(Some("fast"), Some("standard"), Some("global")), (2.0, Some("Fast 2×")));
        let (us_fast, lbl) = claude_speed_multiplier(Some("fast"), None, Some("us"));
        assert!((us_fast - 2.2).abs() < 1e-6 && lbl == Some("Fast 2×"));

        let log = concat!(
            r#"{"timestamp":"2026-12-02T01:00:00Z","type":"session_meta","payload":{"cwd":"/Users/dev/my-app"}}"#, "\n",
            r#"{"timestamp":"2026-12-02T01:00:01Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-6.2-astra","service_tier":"priority"}}}"#, "\n",
            r#"{"timestamp":"2026-12-02T01:00:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":1000000},"last_token_usage":{"input_tokens":100000}}}}"#, "\n",
            r#"{"timestamp":"2026-12-02T01:00:11Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":1000000},"last_token_usage":{"input_tokens":100000}}}}"#, "\n",
            r#"{"timestamp":"2026-12-02T01:01:00Z","type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-6.2-sol","service_tier":"ultrafast"}}}"#, "\n",
            r#"{"timestamp":"2026-12-02T01:01:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2000000,"cached_input_tokens":0,"output_tokens":0,"total_tokens":2000000},"last_token_usage":{"input_tokens":300000}}}}"#, "\n",
        );
        let stamp = FileStamp { modified: SystemTime::UNIX_EPOCH, len: log.len() as u64, #[cfg(unix)] dev: 0, #[cfg(unix)] ino: 0 };
        let (mut ps, mut rollup) = (ParserState::new(ProviderKind::Codex, Path::new("s.jsonl"), stamp), CachedFileRollup::default());
        ps.feed(&mut TranscriptLines::new(log.as_bytes()), stamp, &mut rollup, None);
        assert_eq!((rollup.session_project.as_deref(), rollup.session_day.as_deref(), rollup.runs.len()), (Some("my-app"), Some("2026-12-02"), 2));
        assert_eq!((rollup.runs[0].key.model.as_str(), rollup.runs[0].key.tier), ("gpt-6.2-astra", Some("Fast 2×")));
        assert!((rollup.runs[0].usd - 16.0).abs() < 1e-6);
        assert_eq!((rollup.runs[1].key.model.as_str(), rollup.runs[1].key.tier), ("gpt-6.2-sol", Some("Ultrafast 3×")));
        assert!((rollup.runs[1].usd - 12.0).abs() < 1e-6);

        let mut hist = PersistedAnalyticsHistory::default();
        hist.days.entry("2026-11-10".into()).or_default().providers.insert(ProviderKind::Claude, DailyProviderArchive { local_tokens: 500_000_000, local_api_usd: 250.0, sessions: 12, fast_tokens: 0, fast_api_usd: 0.0, monthly_sub_usd_snapshot: Some(100.0) });
        let mut fresh: BTreeMap<String, DailyArchive> = BTreeMap::new();
        fresh.entry("2026-11-10".into()).or_default().providers.insert(ProviderKind::Claude, DailyProviderArchive { local_tokens: 50_000_000, local_api_usd: 25.0, sessions: 2, fast_tokens: 0, fast_api_usd: 0.0, monthly_sub_usd_snapshot: None });
        merge_daily_scan_into_history(&mut hist, &fresh, "2026-12-02", &HashMap::new(), false);
        let kept = &hist.days["2026-11-10"].providers[&ProviderKind::Claude];
        assert_eq!((kept.local_tokens, kept.sessions), (500_000_000, 12));
        assert!((remote_provider_cost_usd(ProviderKind::Codex, 1_000_000_000, Some((2_000_000_000, 2_400.0))) - 1200.0).abs() < 1.0);
    }

    #[test]
    fn archived_tracked_days_stops_at_final_archived_day_and_short_ranges_work() {
        let mut h = PersistedAnalyticsHistory::default();
        for (ago, delta) in [(21, 50.0), (15, 50.0)] {
            h.days.entry(ymd_str(fixture_now().date_naive() - Duration::days(ago))).or_default().accounts
                .insert("gone".into(), DailyAccountArchive { provider: ProviderKind::Codex, used_pct_delta: Some(delta), monthly_sub_usd_snapshot: Some(200.0) });
        }
        // Deleted account whose final archived day was 15 days ago stays at 7 tracked days (100% utilization), not 22.
        let r30 = fixture_report(&mut h, &Default::default(), &[], AnalyticsRange::Days30);
        let a = &r30.by_account[0];
        assert_eq!((a.tracked_days, a.active_days, a.utilization_pct, a.status.as_str()), (7, 2, Some(100.0), "over_utilized"));

        // 7d and 14d short ranges parse cleanly, emit expected bucket counts, and exclude older archived days.
        assert_eq!((AnalyticsRange::from_str_lossy(Some("7d")), AnalyticsRange::from_str_lossy(Some("14d"))), (AnalyticsRange::Days7, AnalyticsRange::Days14));
        let r7 = fixture_report(&mut h, &Default::default(), &[account("live", 100.0)], AnalyticsRange::Days7);
        let r14 = fixture_report(&mut h, &Default::default(), &[account("live", 100.0)], AnalyticsRange::Days14);
        assert_eq!((r7.range.as_str(), r7.chart_buckets.len(), r14.range.as_str(), r14.chart_buckets.len()), ("7d", 7, "14d", 14));
        assert!(r7.by_account.iter().all(|x| x.account_id != "gone") && r14.by_account.iter().all(|x| x.account_id != "gone"));
    }

    #[test]
    fn monthly_charts_keep_the_first_partial_month_of_the_report() {
        let today = fixture_now().date_naive();
        for range in [AnalyticsRange::Days365, AnalyticsRange::Days1095] {
            let start = today - Duration::days(range.lookback_days().unwrap() - 1);
            let mut h = PersistedAnalyticsHistory::default();
            for day in [start, today] {
                h.days.entry(ymd_str(day)).or_default().providers.entry(ProviderKind::Codex).or_default().local_tokens = 100;
            }
            let r = fixture_report(&mut h, &Default::default(), &[], range);
            assert_eq!(r.chart_buckets[0].key, &ymd_str(start)[..7]);
            assert_eq!(r.chart_buckets.iter().map(|b| b.tokens).sum::<u64>(), r.total_tokens_30d);
        }
    }

    #[test]
    fn a_late_archive_write_after_sign_in_is_folded_on_the_next_report() {
        let mut history = PersistedAnalyticsHistory::default();
        let today = fixture_now().date_naive();
        let store = PersistedStore { merged_account_ids: HashMap::from([("old".into(), "new".into())]), ..Default::default() };
        let accounts = [account("new", 100.0)];
        merge_account_history(&mut history, &store, &accounts, today);
        let needs_merge = |h: &PersistedAnalyticsHistory| history_needs_merge(h, &store, &accounts, &HashMap::new(), &ymd_str(today));
        assert!(!needs_merge(&history));
        history.days.entry("2026-12-02".into()).or_default().accounts.insert("old".into(), DailyAccountArchive {
            provider: accounts[0].provider, used_pct_delta: Some(80.0), monthly_sub_usd_snapshot: Some(100.0),
        });
        assert!(needs_merge(&history));
        assert!(merge_account_history(&mut history, &store, &accounts, today));
        assert!(!needs_merge(&history));
        let report = fixture_report(&mut history, &store, &accounts, AnalyticsRange::Days30);
        assert_eq!((report.by_account.len(), report.by_account[0].total_burned_pct, report.period_subscription_usd), (1, 80.0, 100.0));
    }

    #[test]
    fn account_move_preserves_overlap_and_pending_history_under_the_writer_lock() {
        let fx = TranscriptFixture::new();
        let path = fx.write("history.json", inflated_history(0, 0.0));
        let mut cached = fixture_cache(&path);
        let h = Arc::make_mut(&mut cached.history);
        let day = h.days.get_mut("2026-12-05").unwrap();
        day.accounts.insert("oauth".into(), DailyAccountArchive {
            provider: ProviderKind::Codex, used_pct_delta: Some(5.0), monthly_sub_usd_snapshot: None,
        });
        day.providers.get_mut(&ProviderKind::Claude).unwrap().local_tokens += 10;
        cached.needs_write = true;
        let old = ["keep".to_owned()];
        let transfer = |h: &mut PersistedAnalyticsHistory| move_account_days(h, &old, "oauth");
        let lock = path.with_extension("json.lock");
        fs::create_dir(&lock).unwrap();
        assert!(!save_current_history(&path, &cached.history, &mut cached.disk));
        assert!(update_archived_accounts(&path, Some(&mut cached), transfer).is_err());
        assert_eq!(fs::read(&path).unwrap(), inflated_history(0, 0.0));
        fs::remove_dir(lock).unwrap();
        update_archived_accounts(&path, Some(&mut cached), transfer).unwrap();
        let h = read_good_archive(&path).unwrap();
        let day = &h.days["2026-12-05"];
        assert_eq!((day.accounts.len(), day.accounts["oauth"].used_pct_delta, day.accounts["oauth"].monthly_sub_usd_snapshot), (1, Some(33.0), Some(100.0)));
        assert_eq!(day.providers[&ProviderKind::Claude].local_tokens, 100);
        assert!(!cached.needs_write && history_matches(&path, cached.disk));
    }

    #[test]
    fn history_recovery_leaves_locked_and_newer_archives_in_place() {
        let fx = TranscriptFixture::new();
        let path = fx.write("history.json", "broken");
        let writer = history_lock(&path, "json.lock").unwrap();
        assert!(!load_history_archive(&path).2);
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
        drop(writer);
        let newer = r#"{"schema_version":4,"new_days":[]}"#;
        fx.write("history.json", newer);
        assert!(!load_history_archive(&path).2);
        assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn a_sign_in_takes_over_the_archived_days_of_the_row_it_replaces() {
        let store = |id: &str| PersistedStore { usage_ledger: HashMap::from([(id.to_owned(), ledger(&[(60, 40.0), (30, 60.0), (3, 20.0)]))]), ..Default::default() };
        let mut h = PersistedAnalyticsHistory::default();
        let before = fixture_report(&mut h, &store("local"), &[account("local", 200.0)], AnalyticsRange::Days90);
        assert!(move_account_days(&mut h, &["local".to_owned()], "oauth"));
        let after = fixture_report(&mut h, &store("oauth"), &[account("oauth", 200.0)], AnalyticsRange::Days90);
        assert_eq!((after.by_account.len(), after.by_account[0].account_id.as_str()), (1, "oauth"));
        // 61 days of a $200 plan.
        assert_eq!((before.period_subscription_usd, after.period_subscription_usd), (400.8, 400.8));
    }

    #[test]
    #[ignore]
    fn bench_large_transcript_cold_warm_append_and_report_cache() {
        let fx = TranscriptFixture::new();
        let big_content = "z".repeat(8192);
        let usage = format!(r#"{{"cwd":"/bench","timestamp":"2026-12-05T12:00:00Z","message":{{"id":"m","model":"claude-opus-5-5","content":"{big_content}","usage":{{"input_tokens":500,"output_tokens":200}}}}}}"#);
        let body = format!("{usage}\n").repeat(200); // ~1.6 MB per file with realistic 8KB content on usage lines
        for n in 0..8 { fx.write(&format!(".claude/projects/bench/{n}.jsonl"), &body); }
        let active = fx.write(".claude/projects/bench/active.jsonl", &body);
        let (now, mut cache) = (fixture_now(), TranscriptCache::default());
        let t0 = Instant::now(); let _ = cache.scan(&fx.0, now, None); let cold_t = t0.elapsed();
        let t1 = Instant::now(); let _ = cache.scan(&fx.0, now, None); let warm_t = t1.elapsed();
        writeln!(fs::OpenOptions::new().append(true).open(&active).unwrap(), "{usage}").unwrap();
        let t2 = Instant::now(); let _ = cache.scan(&fx.0, now, None); let append_t = t2.elapsed();
        eprintln!("BENCH (~15MB realistic Claude logs): cold={cold_t:?}, warm_hit={warm_t:?}, 8KB_append_on_1.6MB={append_t:?}, resumes={}", cache.incremental_resumes);
    }
}
