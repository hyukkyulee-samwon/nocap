use crate::{advisor, models::*, news, providers, store::Store};
use chrono::{DateTime, Local, Utc};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const SERVER_URL: &str = "http://127.0.0.1:4747";

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.0}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.0}K", n as f64 / 1_000.0)
    } else {
        format!("{n}")
    }
}

fn fmt_local_time(dt: DateTime<Utc>) -> String {
    let local: DateTime<Local> = dt.with_timezone(&Local);
    local.format("%b %d, %H:%M %Z").to_string()
}

fn fmt_countdown(dt: DateTime<Utc>) -> String {
    let mins = (dt - Utc::now()).num_minutes();
    if mins <= 0 {
        return "resetting".into();
    }
    let days = mins / 1440;
    let hours = (mins % 1440) / 60;
    let rem_mins = mins % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {rem_mins}m")
    } else {
        format!("{rem_mins}m")
    }
}

pub fn format_cook_order_text(dash: &DashboardResponse, task: Option<&str>) -> String {
    let tz_label = Local::now().format("%Z").to_string();
    let task_clean = task
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");

    let recs: Vec<&BurnRecommendation> = match &task_clean {
        Some(t) => dash
            .recommendations
            .iter()
            .filter(|r| r.task_tags.iter().any(|tag| tag.eq_ignore_ascii_case(t)))
            .collect(),
        None => dash.recommendations.iter().collect(),
    };

    if recs.is_empty() {
        return "No connected accounts found in nocap. Run local discovery or add an account at http://127.0.0.1:4747.".into();
    }

    let mut out = String::new();
    let header_task = task_clean
        .as_deref()
        .map(|t| format!(" (task: {t})"))
        .unwrap_or_default();

    out.push_str(&format!(
        "nocap Cook Order{header_task} · Local TZ: {tz_label}\n"
    ));
    out.push_str(&format!(
        "Portfolio: ~{} tok available (≈ ${:.0}) · {} Banked Resets ({} expiring <7d) · ${:.0}/mo\n\n",
        fmt_tokens(dash.summary.total_available_tokens),
        dash.summary.total_available_value_usd,
        dash.summary.total_banked_resets,
        dash.summary.expiring_banked_resets_7d,
        dash.summary.monthly_cost_usd
    ));

    for (idx, rec) in recs.iter().take(3).enumerate() {
        let rank_tag = if idx == 0 {
            "COOK FIRST (#1)".to_owned()
        } else {
            format!("NEXT (#{})", idx + 1)
        };
        let tok_str = rec
            .total_available_tokens
            .map(|n| format!("~{} tok", fmt_tokens(n)))
            .unwrap_or_else(|| "—".into());
        let val_str = rec
            .total_available_value_usd
            .filter(|v| *v > 0.0)
            .map(|v| format!(" (≈ ${:.0})", v))
            .unwrap_or_default();
        let wk_str = rec
            .weekly_remaining
            .map(|w| format!(" · Wk {:.0}%", w))
            .unwrap_or_default();
        let br_str = if rec.banked_count > 0 {
            format!(
                " · {} {}",
                rec.banked_count,
                if rec.banked_count == 1 {
                    "Banked Reset"
                } else {
                    "Banked Resets"
                }
            )
        } else {
            String::new()
        };

        out.push_str(&format!(
            "{rank_tag}: {} [{} · {}] — Score {:.0}\n",
            rec.label, rec.provider_name, rec.tier_label, rec.score
        ));
        out.push_str(&format!(
            "  Open in: {} · {}{}{}{}\n",
            rec.native_app_note, tok_str, val_str, wk_str, br_str
        ));
        if idx == 0 {
            out.push_str(&format!("  Why: {}\n", rec.headline));
            out.push_str(&format!("  Tip: {}\n", rec.action_tip));
        }

        if let Some(acc) = dash.accounts.iter().find(|a| a.id == rec.account_id) {
            if let Some(first_br) = acc.banked_resets.first() {
                if let Some(exp) = first_br.expires_at {
                    out.push_str(&format!(
                        "  Soonest expiry: {} in {} ({})\n",
                        first_br.label,
                        fmt_countdown(exp),
                        fmt_local_time(exp)
                    ));
                }
            }
        }
        out.push('\n');
    }

    if let Some(fc) = &dash.news.codex_forecast {
        if let (Some(p24), Some(p48)) = (fc.prob_24h, fc.prob_48h) {
            out.push_str(&format!(
                "Codex Reset Radar (codex-reset.com): 24h {p24}% · 48h {p48}%\n"
            ));
        }
    }

    out.trim_end().to_owned()
}

pub fn format_full_status_text(dash: &DashboardResponse) -> String {
    let tz_label = Local::now().format("%Z").to_string();
    let mut out = format_cook_order_text(dash, None);
    out.push_str(&format!("\n\n--- All Accounts (Local TZ: {tz_label}) ---\n"));

    for acc in &dash.accounts {
        let tok = acc
            .token_estimate
            .total_available_tokens
            .map(|n| format!("~{} tok", fmt_tokens(n)))
            .unwrap_or_else(|| "—".into());
        let val = acc
            .token_estimate
            .total_available_value_usd
            .filter(|v| *v > 0.0)
            .map(|v| format!(" ≈ ${:.0}", v))
            .unwrap_or_default();
        out.push_str(&format!(
            "\n• {} ({} · {}) — Score {:.0} · {}{}\n",
            acc.label, acc.provider_name, acc.token_estimate.tier_label, acc.burn_score, tok, val
        ));
        for w in &acc.windows {
            let pct = w
                .remaining_percent
                .map(|p| format!("{:.0}%", p))
                .unwrap_or_else(|| "—".into());
            let rst = w
                .resets_at
                .map(|dt| format!(" (resets in {} · {})", fmt_countdown(dt), fmt_local_time(dt)))
                .unwrap_or_default();
            out.push_str(&format!("    - {}: {pct}{rst}\n", w.label));
        }
        for br in &acc.banked_resets {
            let exp = br
                .expires_at
                .map(|dt| format!("expires in {} ({})", fmt_countdown(dt), fmt_local_time(dt)))
                .unwrap_or_else(|| "no expiry".into());
            out.push_str(&format!("    - {}: {exp}\n", br.label));
        }
    }

    if !dash.timeline.is_empty() {
        out.push_str(&format!("\n--- Upcoming 14d Deadlines ({tz_label}) ---\n"));
        for ev in dash.timeline.iter().take(8) {
            let d_str = if ev.days_from_now < 1.0 {
                "D-0".into()
            } else {
                format!("D-{:.0}", ev.days_from_now.ceil())
            };
            let when = if ev.kind == "renewal" {
                ev.at.format("%Y-%m-%d").to_string()
            } else {
                fmt_local_time(ev.at)
            };
            out.push_str(&format!(
                "• [{d_str}] {} — {} ({when}) · {}\n",
                ev.account_label, ev.title, ev.detail
            ));
        }
    }

    out.trim_end().to_owned()
}

pub fn print_skill_guide() {
    println!(
        r#"# nocap CLI Guide (v{})

Use `nocap` directly inside chat to tell the user which AI account (OpenAI Codex, Claude, Antigravity) to burn first — with all Banked Reset & quota expiry times automatically formatted in the user's local timezone.

## Commands
- `nocap cook` — Instant #1–#3 Cook Order with remaining tokens, dollar value at risk, native app to open, and soonest local-TZ expiry.
- `nocap cook --task <coding|agent|refactoring|reasoning|writing>` — Filter Cook Order by the user's current task.
- `nocap status` — Full quota breakdown for every connected account + 14-day local-TZ deadline agenda + codex-reset.com odds.
- `nocap refresh` — Force-sync live provider quotas & feeds, then print the updated Cook Order.
- `nocap open` — Open the visual dashboard (http://127.0.0.1:4747).

## Response Style
- Lead with **#1 COOK FIRST**: account name, plan tier, which native app to open, remaining tokens/value, and soonest local-TZ expiry.
- Mention #2 and #3 in one short line each.
- Never read or expose `~/Library/Application Support/token-radar/store.json`.

[nocap:skill] end of guide"#,
        env!("CARGO_PKG_VERSION")
    );
}

async fn fetch_text_for_client(
    task: Option<&str>,
    full: bool,
    force_refresh: bool,
) -> Result<String, String> {
    let http = providers::build_http_client();

    // Fast path: talk to local running nocap daemon (5ms response, warm cache)
    if force_refresh {
        let _ = http
            .post(format!("{SERVER_URL}/api/refresh"))
            .timeout(std::time::Duration::from_secs(12))
            .send()
            .await;
    }

    let mut query_params: Vec<(&str, &str)> = Vec::new();
    if let Some(t) = task.filter(|s| !s.trim().is_empty()) {
        query_params.push(("task", t.trim()));
    }
    if full {
        query_params.push(("full", "1"));
    }

    if let Ok(resp) = http
        .get(format!("{SERVER_URL}/api/cook"))
        .query(&query_params)
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(text) = resp.text().await {
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
    }

    // Offline fallback: compute directly from local vault even if daemon isn't running
    let store = Store::load();
    if force_refresh {
        let snapshot = store.snapshot().await;
        for mut acc in snapshot.accounts {
            if !acc.enabled || acc.credentials.is_none() {
                continue;
            }
            providers::sync_account(&http, &mut acc).await;
            let _ = store.upsert_account(acc).await;
        }
    }
    let persisted = store.snapshot().await;
    let news_snap = news::fetch_news(&http).await;
    let dash = advisor::build_dashboard(&persisted, news_snap);
    if full {
        Ok(format_full_status_text(&dash))
    } else {
        Ok(format_cook_order_text(&dash, task))
    }
}

pub async fn run_cli_cook(task: Option<String>, full: bool, force_refresh: bool) {
    match fetch_text_for_client(task.as_deref(), full, force_refresh).await {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("nocap error: {e}");
            std::process::exit(1);
        }
    }
}

/// Optional built-in MCP JSON-RPC 2.0 server over stdio (`nocap --mcp`).
pub async fn run_mcp_stdio() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");

        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }
        let id = id.unwrap();

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "nocap",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "nocap_cook_order",
                            "description": "Tell the user which AI subscription account (OpenAI Codex, Claude, Antigravity) to burn first based on expiring Banked Resets, weekly reset timing, real remaining tokens, and dollar value at risk. All expiry dates are shown in the user's local timezone.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "task": {
                                        "type": "string",
                                        "enum": ["all", "coding", "agent", "refactoring", "reasoning", "writing"],
                                        "description": "Optional task type to filter the cook order."
                                    },
                                    "refresh": {
                                        "type": "boolean",
                                        "description": "Force-refresh live provider quotas before ranking."
                                    }
                                }
                            }
                        },
                        {
                            "name": "nocap_status",
                            "description": "Get the full multi-account quota snapshot, Banked Reset local-timezone expiry dates, 14-day deadlines, and codex-reset.com global reset probability.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "refresh": {
                                        "type": "boolean",
                                        "description": "Force-refresh all connected accounts first."
                                    }
                                }
                            }
                        },
                        {
                            "name": "nocap_refresh",
                            "description": "Force-sync live quotas & reset radar across all connected Codex, Claude, and Antigravity accounts, then return the updated Cook Order.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {}
                            }
                        }
                    ]
                }
            }),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let tool_name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);

                let call_result = match tool_name {
                    "nocap_cook_order" => {
                        let task = args.get("task").and_then(|t| t.as_str());
                        let refresh = args.get("refresh").and_then(|r| r.as_bool()).unwrap_or(false);
                        fetch_text_for_client(task, false, refresh).await
                    }
                    "nocap_status" => {
                        let refresh = args.get("refresh").and_then(|r| r.as_bool()).unwrap_or(false);
                        fetch_text_for_client(None, true, refresh).await
                    }
                    "nocap_refresh" => fetch_text_for_client(None, false, true).await,
                    other => Err(format!("Unknown tool: {other}")),
                };

                match call_result {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": err }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        if let Ok(serialized) = serde_json::to_string(&response) {
            let _ = writeln!(stdout, "{serialized}");
            let _ = stdout.flush();
        }
    }
}
