use crate::models::{PersistedStore, ProviderKind};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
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
            if m.contains("opus") {
                (15.0, 75.0, 1.5, 18.75)
            } else if m.contains("haiku") {
                (0.8, 4.0, 0.08, 1.0)
            } else {
                // Sonnet 4 / 4.5 / default
                (3.0, 15.0, 0.3, 3.75)
            }
        }
        ProviderKind::Codex => {
            if m.contains("mini") || m.contains("spark") {
                (0.4, 1.6, 0.08, 0.4)
            } else if m.contains("o3-pro") || m.contains("gpt-5-pro") {
                (15.0, 60.0, 3.75, 15.0)
            } else {
                // GPT-5 / Codex / o3 standard
                (2.0, 10.0, 0.25, 2.0)
            }
        }
        ProviderKind::Antigravity => {
            if m.contains("claude") && m.contains("opus") {
                (15.0, 75.0, 1.5, 18.75)
            } else if m.contains("claude") {
                (3.0, 15.0, 0.3, 3.75)
            } else if m.contains("flash") {
                (0.15, 0.6, 0.04, 0.15)
            } else {
                // Gemini 2.5 / 3 Pro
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

/// Conservative blended USD per 1M tokens for Codex aggregate totals (heavily cached ~85% cache reads).
fn blended_codex_cost_usd(tokens: u64) -> f64 {
    // Typical Codex coding session: ~82% cached input ($0.25/M), ~13% uncached input ($2/M), ~5% output ($10/M) ≈ $0.96/M
    (tokens as f64 / 1_000_000.0) * 0.96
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

fn collect_recent_jsonl(root: &Path, max_depth: usize, cutoff_secs: u64, out: &mut Vec<PathBuf>) {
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
                            out.push(p);
                        }
                    } else {
                        out.push(p);
                    }
                }
            }
        }
    }
}

pub fn compute_usage_analytics(
    store: &PersistedStore,
    monthly_sub_usd: f64,
    provider_subs: &HashMap<ProviderKind, f64>,
) -> UsageAnalytics {
    let sub_sig = (
        (monthly_sub_usd * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Codex).copied().unwrap_or(0.0) * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Claude).copied().unwrap_or(0.0) * 10.0).round() as i64,
        (provider_subs.get(&ProviderKind::Antigravity).copied().unwrap_or(0.0) * 10.0).round() as i64,
    );
    static CACHE: OnceLock<Mutex<(Instant, (i64, i64, i64, i64), UsageAnalytics)>> = OnceLock::new();
    if let Some(lock) = CACHE.get() {
        if let Ok(g) = lock.lock() {
            if g.0.elapsed().as_secs() < 45 && g.1 == sub_sig {
                return g.2.clone();
            }
        }
    }

    let now = Utc::now();
    let cutoff_30d = now - Duration::days(30);
    let cutoff_secs = 31 * 86400;

    let mut provider_totals: HashMap<ProviderKind, (u64, f64, usize)> = HashMap::new();
    let mut project_totals: HashMap<(String, ProviderKind), (u64, f64, usize)> = HashMap::new();
    let mut model_totals: HashMap<(String, ProviderKind), (u64, f64)> = HashMap::new();
    let mut daily_totals: HashMap<String, (u64, f64)> = HashMap::new();

    if let Some(home) = dirs::home_dir() {
        // 1. Scan Claude Code JSONL logs (~/.claude/projects/*/*.jsonl)
        let mut claude_files = Vec::new();
        collect_recent_jsonl(&home.join(".claude/projects"), 3, cutoff_secs, &mut claude_files);
        for path in claude_files.iter().take(250) {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let reader = BufReader::new(file);
            let mut cwd: Option<String> = None;
            let mut sess_tokens: u64 = 0;
            let mut sess_usd: f64 = 0.0;
            let mut seen_req_ids: HashSet<String> = HashSet::new();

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
                // Deduplicate streaming assistant chunks sharing the same message id
                if let Some(mid) = msg.get("id").and_then(Value::as_str) {
                    if !seen_req_ids.insert(mid.to_owned()) {
                        continue;
                    }
                }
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
                sess_tokens = sess_tokens.saturating_add(total);
                sess_usd += usd;

                let day_key = ts_utc.format("%Y-%m-%d").to_string();
                let d_entry = daily_totals.entry(day_key).or_insert((0, 0.0));
                d_entry.0 = d_entry.0.saturating_add(total);
                d_entry.1 += usd;

                let m_entry = model_totals
                    .entry((model, ProviderKind::Claude))
                    .or_insert((0, 0.0));
                m_entry.0 = m_entry.0.saturating_add(total);
                m_entry.1 += usd;
            }

            if sess_tokens > 0 {
                let p_entry = provider_totals
                    .entry(ProviderKind::Claude)
                    .or_insert((0, 0.0, 0));
                p_entry.0 = p_entry.0.saturating_add(sess_tokens);
                p_entry.1 += sess_usd;
                p_entry.2 += 1;

                let proj = project_name_from_cwd(cwd.as_deref()).unwrap_or_else(|| "Claude".into());
                let pr_entry = project_totals
                    .entry((proj, ProviderKind::Claude))
                    .or_insert((0, 0.0, 0));
                pr_entry.0 = pr_entry.0.saturating_add(sess_tokens);
                pr_entry.1 += sess_usd;
                pr_entry.2 += 1;
            }
        }

        // 2. Scan Codex rollout JSONL logs (~/.codex/sessions/YYYY/MM/DD/*.jsonl)
        let mut codex_files = Vec::new();
        collect_recent_jsonl(&home.join(".codex/sessions"), 5, cutoff_secs, &mut codex_files);
        let mut codex_scanned_tokens: u64 = 0;

        for path in codex_files.iter().take(250) {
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
                    let rsn = tot
                        .get("reasoning_output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let tt = tot
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(inp + outp);
                    if tt >= max_total {
                        max_total = tt;
                        max_in = inp.saturating_sub(cached);
                        max_cached = cached;
                        max_out = outp.saturating_add(rsn);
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
                codex_scanned_tokens = codex_scanned_tokens.saturating_add(max_total);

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
                let d_entry = daily_totals.entry(day_key).or_insert((0, 0.0));
                d_entry.0 = d_entry.0.saturating_add(max_total);
                d_entry.1 += usd;
            }
        }

        // Supplement Codex with API profile_stats if local rollout scan saw fewer tokens than OpenAI's official 7d profile_stats
        let api_codex_7d: u64 = store
            .accounts
            .iter()
            .filter(|a| a.enabled && a.provider == ProviderKind::Codex)
            .filter_map(|a| a.profile_stats.as_ref().and_then(|s| s.last_7d_tokens))
            .sum();
        if api_codex_7d > codex_scanned_tokens {
            let delta = api_codex_7d - codex_scanned_tokens;
            let delta_usd = blended_codex_cost_usd(delta);
            let p_entry = provider_totals
                .entry(ProviderKind::Codex)
                .or_insert((0, 0.0, 0));
            p_entry.0 = p_entry.0.saturating_add(delta);
            p_entry.1 += delta_usd;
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
                    let d_entry = daily_totals.entry(day_key).or_insert((0, 0.0));
                    d_entry.0 = d_entry.0.saturating_add(total);
                    d_entry.1 += usd;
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
            ProviderSpendRow {
                provider,
                provider_name: provider.display_name().to_owned(),
                tokens,
                api_usd,
                monthly_subscription_usd: sub_usd,
                roi_multiplier,
                net_savings_usd,
                sessions,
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
