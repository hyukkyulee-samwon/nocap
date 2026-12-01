use crate::models::{PersistedStore, ProviderKind};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Instant,
};

#[derive(Debug, Clone, Serialize)]
pub struct ProviderSpendRow {
    pub provider: ProviderKind,
    pub provider_name: String,
    pub tokens: u64,
    pub api_usd: f64,
    pub monthly_subscription_usd: f64,
    pub roi_multiplier: Option<f64>,
    pub net_savings_usd: f64,
    pub sessions: usize,
    /// Unlogged cross-device (web/mobile/other-PC) tokens inferred from server quota-delta tracking
    pub remote_tokens: u64,
    pub remote_api_usd: f64,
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
pub struct UsageAnalytics {
    pub generated_at: DateTime<Utc>,
    pub period_days: u32,
    pub total_tokens_30d: u64,
    pub api_equivalent_usd_30d: f64,
    pub monthly_subscription_usd: f64,
    pub roi_multiplier: Option<f64>,
    pub net_savings_usd: f64,
    pub total_sessions_30d: usize,
    pub remote_tokens_30d: u64,
    pub remote_api_usd_30d: f64,
    pub by_provider: Vec<ProviderSpendRow>,
    pub top_projects: Vec<ProjectSpendRow>,
    pub top_models: Vec<ModelSpendRow>,
    pub daily_14d: Vec<DailySpendBucket>,
}

/// Pricing per 1M tokens: (input_usd, output_usd, cache_read_usd, cache_write_usd)
fn model_pricing_per_million(provider: ProviderKind, model: &str) -> (f64, f64, f64, f64) {
    let m = model.to_ascii_lowercase();
    match provider {
        ProviderKind::Claude => {
            if m.contains("opus-4-1") || m.contains("opus-4-0") || m.contains("claude-3-opus") {
                // Legacy Opus 3 / 4.0 / 4.1 pricing
                (15.0, 75.0, 1.5, 18.75)
            } else if m.contains("opus") {
                // Modern Opus 4.5 / 4.6 / 5.x pricing ($5 in / $25 out / $0.50 cache_read / $6.25 cache_write)
                (5.0, 25.0, 0.5, 6.25)
            } else if m.contains("haiku") {
                (0.8, 4.0, 0.08, 1.0)
            } else {
                // Sonnet 4 / 4.5 / Fable / default
                (3.0, 15.0, 0.3, 3.75)
            }
        }
        ProviderKind::Codex => {
            if m.contains("mini") || m.contains("spark") {
                (0.4, 1.6, 0.08, 0.4)
            } else if m.contains("o3-pro") || m.contains("gpt-5-pro") {
                (15.0, 60.0, 3.75, 15.0)
            } else {
                // GPT-5 / GPT-6 / Codex standard
                (2.0, 10.0, 0.25, 2.0)
            }
        }
        ProviderKind::Antigravity => {
            if m.contains("claude") && (m.contains("opus-4-1") || m.contains("opus-4-0")) {
                (15.0, 75.0, 1.5, 18.75)
            } else if m.contains("claude") && m.contains("opus") {
                (5.0, 25.0, 0.5, 6.25)
            } else if m.contains("claude") {
                (3.0, 15.0, 0.3, 3.75)
            } else if m.contains("flash") {
                (0.15, 0.6, 0.04, 0.15)
            } else {
                // Gemini 2.5 / 3 / 4 Pro
                (1.25, 10.0, 0.31, 1.25)
            }
        }
    }
}

fn estimate_cost_usd(
    provider: ProviderKind,
    model: &str,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
) -> f64 {
    let (in_p, out_p, cr_p, cw_p) = model_pricing_per_million(provider, model);
    (input as f64 * in_p
        + output as f64 * out_p
        + cache_read as f64 * cr_p
        + cache_write as f64 * cw_p)
        / 1_000_000.0
}

/// Conservative blended USD per 1M tokens for Codex aggregate totals (~94% cache reads, ~5% fresh input, ~1% output ≈ $0.44/M).
fn blended_codex_cost_usd(tokens: u64) -> f64 {
    (tokens as f64 / 1_000_000.0) * 0.40
}

fn clean_model_name(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "unknown".into();
    }
    // Strip verbose date suffixes like -20250514 or -20251101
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

fn collect_recent_jsonl(
    root: &Path,
    max_depth: usize,
    cutoff_secs: u64,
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
            collect_recent_jsonl(&p, max_depth - 1, cutoff_secs, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            if let Ok(meta) = fs::metadata(&p) {
                if let Ok(mtime) = meta.modified() {
                    if let Ok(age) = now_sys.duration_since(mtime) {
                        if age.as_secs() <= cutoff_secs {
                            out.push((p, mtime));
                        }
                    } else {
                        out.push((p, mtime));
                    }
                }
            }
        }
    }
}

/// Price cross-device remote tokens using the user's own observed local $/M rate for that
/// provider when available (clamped to realistic cache-heavy agent bounds), falling back to
/// realistic cache-discounted rates (~92-95% cached input in real coding agent workloads).
fn remote_provider_cost_usd(
    provider: ProviderKind,
    remote_tokens: u64,
    observed_local: Option<(u64, f64)>,
) -> f64 {
    let default_per_m = match provider {
        ProviderKind::Codex => 0.35,
        ProviderKind::Claude => 0.55,
        ProviderKind::Antigravity => 0.40,
    };
    let per_m = match observed_local {
        Some((tok, usd)) if tok >= 10_000_000 && usd > 0.0 => {
            (usd / (tok as f64 / 1_000_000.0)).clamp(0.20, 0.85)
        }
        _ => default_per_m,
    };
    (remote_tokens as f64 / 1_000_000.0) * per_m
}

pub fn compute_usage_analytics(
    store: &PersistedStore,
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
        (provider_subs.get(&ProviderKind::Antigravity).copied().unwrap_or(0.0) * 10.0).round() as i64,
        ledger_total_x10,
        caps_sum,
    );
    static CACHE: OnceLock<Mutex<(Instant, (i64, i64, i64, i64, i64, u64), UsageAnalytics)>> =
        OnceLock::new();
    if let Some(lock) = CACHE.get() {
        if let Ok(g) = lock.lock() {
            if g.0.elapsed().as_secs() < 45 && g.1 == sub_sig {
                return g.2.clone();
            }
        }
    }

    let now = Utc::now();
    let cutoff_30d = now - Duration::days(30);
    let cutoff_7d_str = (now - Duration::days(7)).format("%Y-%m-%d").to_string();
    let cutoff_secs = 31 * 86400;

    let mut provider_totals: HashMap<ProviderKind, (u64, f64, usize)> = HashMap::new();
    let mut project_totals: HashMap<(String, ProviderKind), (u64, f64, usize)> = HashMap::new();
    let mut model_totals: HashMap<(String, ProviderKind), (u64, f64)> = HashMap::new();
    let mut daily_totals: HashMap<String, (u64, f64)> = HashMap::new();
    let mut local_daily_by_provider: HashMap<(ProviderKind, String), u64> = HashMap::new();
    let mut local_7d_by_provider: HashMap<ProviderKind, u64> = HashMap::new();

    if let Some(home) = dirs::home_dir() {
        // 1. Scan Claude Code JSONL logs (~/.claude/projects/*/*.jsonl AND */subagents/*.jsonl)
        // Globally deduplicate by `message.id` (keeping max output/total) so streaming chunks
        // and forked/resumed sessions are never double-counted, while counting only top-level
        // user conversations toward session count (keeping $/session honest).
        let mut claude_files = Vec::new();
        collect_recent_jsonl(&home.join(".claude/projects"), 5, cutoff_secs, &mut claude_files);
        claude_files.sort_by(|a, b| b.1.cmp(&a.1));

        struct ClaudeTurn {
            proj: String,
            model: String,
            day_key: String,
            total: u64,
            output: u64,
            usd: f64,
        }
        let mut claude_turns_by_id: HashMap<String, ClaudeTurn> = HashMap::new();
        let mut claude_turns_no_id: Vec<ClaudeTurn> = Vec::new();
        let mut claude_top_sessions: usize = 0;
        let mut claude_proj_sessions: HashMap<String, usize> = HashMap::new();

        for (path, _) in claude_files.iter().take(600) {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let is_subagent = path
                .components()
                .any(|c| c.as_os_str() == "subagents");
            let reader = BufReader::new(file);
            let mut cwd: Option<String> = None;
            let mut file_has_turns = false;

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
                if ts_utc < cutoff_30d {
                    continue;
                }
                let Some(msg) = v.get("message") else {
                    continue;
                };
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
                file_has_turns = true;
                let model = clean_model_name(
                    msg.get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("claude-sonnet"),
                );
                let usd = estimate_cost_usd(
                    ProviderKind::Claude,
                    &model,
                    input,
                    output,
                    cache_read,
                    cache_write,
                );
                let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Claude".into());
                let turn = ClaudeTurn {
                    proj,
                    model,
                    day_key: ts_utc.format("%Y-%m-%d").to_string(),
                    total,
                    output,
                    usd,
                };
                if let Some(mid) = msg.get("id").and_then(Value::as_str) {
                    let entry = claude_turns_by_id.get(mid);
                    if entry.is_none_or(|prev| turn.output > prev.output || turn.total > prev.total)
                    {
                        claude_turns_by_id.insert(mid.to_owned(), turn);
                    }
                } else {
                    claude_turns_no_id.push(turn);
                }
            }

            if file_has_turns && !is_subagent {
                claude_top_sessions += 1;
                let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Claude".into());
                *claude_proj_sessions.entry(proj).or_insert(0) += 1;
            }
        }

        for turn in claude_turns_by_id
            .into_values()
            .chain(claude_turns_no_id.into_iter())
        {
            let p_entry = provider_totals
                .entry(ProviderKind::Claude)
                .or_insert((0, 0.0, 0));
            p_entry.0 = p_entry.0.saturating_add(turn.total);
            p_entry.1 += turn.usd;

            let pr_entry = project_totals
                .entry((turn.proj, ProviderKind::Claude))
                .or_insert((0, 0.0, 0));
            pr_entry.0 = pr_entry.0.saturating_add(turn.total);
            pr_entry.1 += turn.usd;

            let d_entry = daily_totals.entry(turn.day_key.clone()).or_insert((0, 0.0));
            d_entry.0 = d_entry.0.saturating_add(turn.total);
            d_entry.1 += turn.usd;
            if turn.day_key >= cutoff_7d_str {
                let w7 = local_7d_by_provider.entry(ProviderKind::Claude).or_insert(0);
                *w7 = w7.saturating_add(turn.total);
            }
            let lp = local_daily_by_provider
                .entry((ProviderKind::Claude, turn.day_key))
                .or_insert(0);
            *lp = lp.saturating_add(turn.total);

            let m_entry = model_totals
                .entry((turn.model, ProviderKind::Claude))
                .or_insert((0, 0.0));
            m_entry.0 = m_entry.0.saturating_add(turn.total);
            m_entry.1 += turn.usd;
        }
        if let Some(p_entry) = provider_totals.get_mut(&ProviderKind::Claude) {
            p_entry.2 = claude_top_sessions;
        }
        for (proj, cnt) in claude_proj_sessions {
            if let Some(pr_entry) = project_totals.get_mut(&(proj, ProviderKind::Claude)) {
                pr_entry.2 = cnt;
            }
        }

        // 2. Scan Codex rollout JSONL logs (~/.codex/sessions/YYYY/MM/DD/*.jsonl), newest-first
        let mut codex_files = Vec::new();
        collect_recent_jsonl(&home.join(".codex/sessions"), 5, cutoff_secs, &mut codex_files);
        codex_files.sort_by(|a, b| b.1.cmp(&a.1));

        for (path, _) in codex_files.iter().take(250) {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let reader = BufReader::new(file);
            let mut cwd: Option<String> = None;
            let mut model: Option<String> = None;
            let mut session_day: Option<String> = None;
            let mut max_in: u64 = 0;
            let mut max_cached: u64 = 0;
            let mut max_out: u64 = 0;
            let mut max_total: u64 = 0;

            for line in reader.lines().map_while(Result::ok) {
                if !line.contains("\"token_count\"")
                    && !line.contains("\"session_meta\"")
                    && !line.contains("\"turn_context\"")
                {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if session_day.is_none() {
                    if let Some(ts_str) = v.get("timestamp").and_then(Value::as_str) {
                        if let Ok(ts) = DateTime::parse_from_rfc3339(ts_str) {
                            let ts_utc = ts.with_timezone(&Utc);
                            if ts_utc < cutoff_30d {
                                break;
                            }
                            session_day = Some(ts_utc.format("%Y-%m-%d").to_string());
                        }
                    }
                }
                let payload = v.get("payload").unwrap_or(&v);
                if cwd.is_none() {
                    if let Some(c) = payload.get("cwd").and_then(Value::as_str) {
                        cwd = Some(c.to_owned());
                    }
                }
                if model.is_none() {
                    if let Some(m) = payload
                        .get("model")
                        .or_else(|| payload.pointer("/info/model"))
                        .and_then(Value::as_str)
                    {
                        model = Some(clean_model_name(m));
                    }
                }
                if let Some(tot) = payload.pointer("/info/total_token_usage").and_then(Value::as_object) {
                    let inp = tot.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let cached = tot
                        .get("cached_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let outp = tot.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                    let tt = tot
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(inp + outp);
                    if tt >= max_total {
                        max_total = tt;
                        max_in = inp.saturating_sub(cached);
                        max_cached = cached;
                        // OpenAI output_tokens already includes reasoning_output_tokens
                        max_out = outp;
                    }
                }
            }

            if max_total > 0 {
                let model_name = model.unwrap_or_else(|| "gpt-5-codex".into());
                let usd = if max_in + max_cached + max_out > 0 {
                    estimate_cost_usd(ProviderKind::Codex, &model_name, max_in, max_out, max_cached, 0)
                } else {
                    blended_codex_cost_usd(max_total)
                };

                let p_entry = provider_totals
                    .entry(ProviderKind::Codex)
                    .or_insert((0, 0.0, 0));
                p_entry.0 = p_entry.0.saturating_add(max_total);
                p_entry.1 += usd;
                p_entry.2 += 1;

                let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Codex".into());
                let pr_entry = project_totals
                    .entry((proj, ProviderKind::Codex))
                    .or_insert((0, 0.0, 0));
                pr_entry.0 = pr_entry.0.saturating_add(max_total);
                pr_entry.1 += usd;
                pr_entry.2 += 1;

                let m_entry = model_totals
                    .entry((model_name, ProviderKind::Codex))
                    .or_insert((0, 0.0));
                m_entry.0 = m_entry.0.saturating_add(max_total);
                m_entry.1 += usd;

                let day_key = session_day.unwrap_or_else(|| now.format("%Y-%m-%d").to_string());
                let d_entry = daily_totals.entry(day_key.clone()).or_insert((0, 0.0));
                d_entry.0 = d_entry.0.saturating_add(max_total);
                d_entry.1 += usd;
                if day_key >= cutoff_7d_str {
                    let w7 = local_7d_by_provider.entry(ProviderKind::Codex).or_insert(0);
                    *w7 = w7.saturating_add(max_total);
                }
                let lp = local_daily_by_provider
                    .entry((ProviderKind::Codex, day_key))
                    .or_insert(0);
                *lp = lp.saturating_add(max_total);
            }
        }

        // 3. Scan Antigravity transcripts and sum REAL per-step input/cache_read/cache_write/output tokens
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
                if let Ok(age) = now_sys.duration_since(mtime) {
                    if age.as_secs() > cutoff_secs {
                        continue;
                    }
                }
                agy_files.push((transcript, mtime, meta.len()));
            }
            // Scan newest sessions first (up to 300) so recent heavy sessions are never skipped
            agy_files.sort_by(|a, b| b.1.cmp(&a.1));

            for (transcript, _mtime, file_len) in agy_files.into_iter().take(300) {
                let Ok(file) = File::open(&transcript) else {
                    continue;
                };
                let reader = BufReader::new(file);
                let mut sess_tokens: u64 = 0;
                let mut sess_usd: f64 = 0.0;
                let mut saw_real_tokens = false;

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
                    if let Some(t) = ts_utc {
                        if t < cutoff_30d {
                            continue;
                        }
                    }

                    saw_real_tokens = true;
                    let model_name = clean_model_name(
                        v.get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("gemini-3-pro"),
                    );
                    let usd = estimate_cost_usd(
                        ProviderKind::Antigravity,
                        &model_name,
                        input,
                        output,
                        cache_read,
                        cache_write,
                    );

                    sess_tokens = sess_tokens.saturating_add(total);
                    sess_usd += usd;

                    let m_entry = model_totals
                        .entry((model_name, ProviderKind::Antigravity))
                        .or_insert((0, 0.0));
                    m_entry.0 = m_entry.0.saturating_add(total);
                    m_entry.1 += usd;

                    let day_key = ts_utc
                        .unwrap_or(now)
                        .format("%Y-%m-%d")
                        .to_string();
                    let d_entry = daily_totals.entry(day_key.clone()).or_insert((0, 0.0));
                    d_entry.0 = d_entry.0.saturating_add(total);
                    d_entry.1 += usd;
                    if day_key >= cutoff_7d_str {
                        let w7 = local_7d_by_provider
                            .entry(ProviderKind::Antigravity)
                            .or_insert(0);
                        *w7 = w7.saturating_add(total);
                    }
                    let lp = local_daily_by_provider
                        .entry((ProviderKind::Antigravity, day_key))
                        .or_insert(0);
                    *lp = lp.saturating_add(total);
                }

                // Fallback only if an older transcript had zero explicit token telemetry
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
                    );
                    sess_tokens = est_tokens;
                    sess_usd = usd;
                    let m_entry = model_totals
                        .entry((model_name, ProviderKind::Antigravity))
                        .or_insert((0, 0.0));
                    m_entry.0 = m_entry.0.saturating_add(est_tokens);
                    m_entry.1 += usd;
                }

                if sess_tokens > 0 {
                    let p_entry = provider_totals
                        .entry(ProviderKind::Antigravity)
                        .or_insert((0, 0.0, 0));
                    p_entry.0 = p_entry.0.saturating_add(sess_tokens);
                    p_entry.1 += sess_usd;
                    p_entry.2 += 1;
                }
            }
        }
    }

    // Ensure any paid provider with a monthly subscription appears even if 0 local sessions were logged
    for (&prov, &sub) in provider_subs {
        if sub > 0.0 {
            provider_totals.entry(prov).or_insert((0, 0.0, 0));
        }
    }

    // Reconcile server-side cross-device quota deltas (web / mobile / other PCs) PER DAY
    // + initial current-week seed against the last 7d of local logs — so remote Codex, Claude,
    // and Antigravity usage is captured IMMEDIATELY without waiting 30 days!
    let cutoff_str = cutoff_30d.format("%Y-%m-%d").to_string();
    let mut server_daily_by_provider: HashMap<(ProviderKind, String), u64> = HashMap::new();
    let mut seed_7d_by_provider: HashMap<ProviderKind, u64> = HashMap::new();

    for (acc_id, ledger) in &store.usage_ledger {
        let Some(&(prov, weekly_cap)) = account_weekly_caps.get(acc_id) else {
            continue;
        };
        if weekly_cap == 0 {
            continue;
        }
        // 1. Incremental per-day deltas captured since tracking started
        for d in &ledger.daily_deltas {
            if d.date >= cutoff_str && d.used_pct_delta > 0.0 {
                let est_tok = ((d.used_pct_delta / 100.0) * weekly_cap as f64).round() as u64;
                let e = server_daily_by_provider
                    .entry((prov, d.date.clone()))
                    .or_insert(0);
                *e = e.saturating_add(est_tok);
            }
        }
        // 2. Day-1 initial seed (only while its weekly window is STILL active; prevents phantom remote gaps after 7d!)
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
        .map(|(&p, &(tok, usd, _))| (p, (tok, usd)))
        .collect();

    let mut remote_gap_by_provider: HashMap<ProviderKind, u64> = HashMap::new();

    // Per-day remote gaps (immediately catches remote burn on any day, even when 30d local total is huge!)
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
            let d_entry = daily_totals.entry(day).or_insert((0, 0.0));
            d_entry.0 = d_entry.0.saturating_add(gap);
            d_entry.1 += gap_usd;
        }
    }

    // Current-week initial seed gap (reconciled against last 7d local logs)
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
        let p_entry = provider_totals.entry(prov).or_insert((0, 0.0, 0));
        p_entry.0 = p_entry.0.saturating_add(gap);
        p_entry.1 += gap_usd;
        remote_by_provider.insert(prov, (gap, (gap_usd * 10.0).round() / 10.0));
    }

    let mut by_provider: Vec<ProviderSpendRow> = provider_totals
        .into_iter()
        .map(|(provider, (tokens, raw_usd, sessions))| {
            let api_usd = (raw_usd * 10.0).round() / 10.0;
            let sub_usd = (provider_subs.get(&provider).copied().unwrap_or(0.0) * 10.0).round() / 10.0;
            let roi_multiplier = if sub_usd > 0.0 {
                Some(((api_usd / sub_usd) * 10.0).round() / 10.0)
            } else {
                None
            };
            let net_savings_usd = ((api_usd - sub_usd) * 10.0).round() / 10.0;
            let (remote_tokens, remote_api_usd) =
                remote_by_provider.get(&provider).copied().unwrap_or((0, 0.0));
            ProviderSpendRow {
                provider,
                provider_name: provider.display_name().to_owned(),
                tokens,
                api_usd,
                monthly_subscription_usd: sub_usd,
                roi_multiplier,
                net_savings_usd,
                sessions,
                remote_tokens,
                remote_api_usd,
            }
        })
        .collect();
    by_provider.sort_by(|a, b| b.api_usd.partial_cmp(&a.api_usd).unwrap_or(std::cmp::Ordering::Equal));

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
    top_projects.sort_by(|a, b| b.api_usd.partial_cmp(&a.api_usd).unwrap_or(std::cmp::Ordering::Equal));
    top_projects.truncate(6);

    let mut top_models: Vec<ModelSpendRow> = model_totals
        .into_iter()
        .map(|((model, provider), (tokens, api_usd))| ModelSpendRow {
            model,
            provider,
            tokens,
            api_usd: (api_usd * 10.0).round() / 10.0,
        })
        .collect();
    top_models.sort_by(|a, b| b.api_usd.partial_cmp(&a.api_usd).unwrap_or(std::cmp::Ordering::Equal));
    top_models.truncate(6);

    let mut daily_14d = Vec::with_capacity(14);
    let today = now.date_naive();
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

    let total_tokens_30d: u64 = by_provider.iter().map(|p| p.tokens).sum();
    let api_equivalent_usd_30d: f64 =
        (by_provider.iter().map(|p| p.api_usd).sum::<f64>() * 10.0).round() / 10.0;
    let total_sessions_30d: usize = by_provider.iter().map(|p| p.sessions).sum();
    let remote_tokens_30d: u64 = by_provider.iter().map(|p| p.remote_tokens).sum();
    let remote_api_usd_30d: f64 =
        (by_provider.iter().map(|p| p.remote_api_usd).sum::<f64>() * 10.0).round() / 10.0;
    let roi_multiplier = if monthly_sub_usd > 0.0 && api_equivalent_usd_30d > 0.0 {
        Some(((api_equivalent_usd_30d / monthly_sub_usd) * 10.0).round() / 10.0)
    } else {
        None
    };
    let net_savings_usd = ((api_equivalent_usd_30d - monthly_sub_usd) * 10.0).round() / 10.0;

    let result = UsageAnalytics {
        generated_at: now,
        period_days: 30,
        total_tokens_30d,
        api_equivalent_usd_30d,
        monthly_subscription_usd: (monthly_sub_usd * 10.0).round() / 10.0,
        roi_multiplier,
        net_savings_usd,
        total_sessions_30d,
        remote_tokens_30d,
        remote_api_usd_30d,
        by_provider,
        top_projects,
        top_models,
        daily_14d,
    };

    let lock = CACHE.get_or_init(|| Mutex::new((Instant::now(), sub_sig, result.clone())));
    if let Ok(mut g) = lock.lock() {
        *g = (Instant::now(), sub_sig, result.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modern_opus_uses_5_25_pricing_while_legacy_opus_4_1_uses_15_75() {
        let modern = model_pricing_per_million(ProviderKind::Claude, "claude-opus-5-5");
        assert_eq!(modern, (5.0, 25.0, 0.5, 6.25));

        let legacy = model_pricing_per_million(ProviderKind::Claude, "claude-opus-4-1");
        assert_eq!(legacy, (15.0, 75.0, 1.5, 18.75));
    }

    #[test]
    fn remote_cost_uses_observed_local_rate_instead_of_inflated_fallback() {
        // User's local Codex rate is $0.33/M (1B tokens = $330)
        let usd = remote_provider_cost_usd(
            ProviderKind::Codex,
            1_000_000_000,
            Some((2_000_000_000, 660.0)),
        );
        assert!((usd - 330.0).abs() < 1.0, "Expected ~$330, got {usd}");
    }
}
