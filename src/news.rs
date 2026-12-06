use crate::models::{
    CodexResetForecast, NewsFeedItem, NewsSnapshot, ProviderKind, UpcomingGlobalReset,
};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;

const USER_AGENT: &str = "nocap/1.3 (local-personal-dashboard; attribution: codex-reset.com, geminireset.app, claude-resets.com)";

pub async fn fetch_news(client: &Client) -> NewsSnapshot {
    let now = Utc::now();
    let mut snapshot = NewsSnapshot {
        fetched_at: Some(now),
        codex_forecast: None,
        feed_items: Vec::new(),
        upcoming_resets: Vec::new(),
        fetch_error: None,
    };

    let (forecast_res, feed_res, gemini_reset_res, ledger_res, agy_reddit, claude_reddit) = tokio::join!(
        fetch_codex_forecast(client),
        fetch_codex_feed(client),
        fetch_gemini_reset_feed(client),
        fetch_multi_provider_reset_ledger(client),
        fetch_reddit_signals(client, "google_antigravity", ProviderKind::Antigravity),
        fetch_reddit_signals(client, "ClaudeAI", ProviderKind::Claude),
    );

    let mut errors = Vec::new();

    match forecast_res {
        Ok(forecast) => {
            if let Some(sig) = extract_codex_official_signal(&forecast, now) {
                snapshot.upcoming_resets.push(sig);
            }
            snapshot.codex_forecast = Some(forecast);
        }
        Err(e) => errors.push(format!("codex-reset forecast: {e}")),
    }

    // Ingest primary provider feeds first so canonical tweet dedup keeps richer primary copy
    // while inheriting official-reset verification & missing newer events from claude-resets.com.
    match feed_res {
        Ok(items) => snapshot.feed_items.extend(items),
        Err(e) => errors.push(format!("codex-reset feed: {e}")),
    }

    if let Ok(items) = gemini_reset_res {
        snapshot.feed_items.extend(items);
    }
    if let Ok(items) = ledger_res {
        snapshot.feed_items.extend(items);
    }
    if let Ok(items) = agy_reddit {
        snapshot.feed_items.extend(items);
    }
    if let Ok(items) = claude_reddit {
        snapshot.feed_items.extend(items);
    }

    dedup_and_merge_feed_items(&mut snapshot.feed_items);

    // Sort combined feed newest-first by parsed UTC timestamp (handles mixed offsets & YYYY-MM-DD)
    snapshot.feed_items.sort_by(|a, b| {
        let ts_a = a
            .published_at
            .as_deref()
            .and_then(parse_feed_timestamp)
            .map(|dt| dt.timestamp())
            .unwrap_or(0);
        let ts_b = b
            .published_at
            .as_deref()
            .and_then(parse_feed_timestamp)
            .map(|dt| dt.timestamp())
            .unwrap_or(0);
        ts_b.cmp(&ts_a)
    });

    // Also detect any pre-announced UPCOMING global reset in official feed items across ALL 3 providers
    // (Codex @thsottiaux, Antigravity @_mohansolo, Claude @ClaudeDevs) without duplicating structured signals.
    for item in &snapshot.feed_items {
        let Some(prov) = item.provider else { continue };
        // Only trust official reset feeds/authors for priority-changing signals (avoid noisy Reddit speculation)
        let is_official_source = matches!(
            item.source.as_str(),
            "codex-reset.com" | "geminireset.app" | "claude-resets.com"
        );
        if !is_official_source {
            continue;
        }
        if snapshot.upcoming_resets.iter().any(|u| u.provider == prov) {
            continue;
        }
        if let Some(sig) = extract_upcoming_reset_from_feed_item(item, prov, now) {
            snapshot.upcoming_resets.push(sig);
        }
    }

    if !errors.is_empty() && snapshot.codex_forecast.is_none() && snapshot.feed_items.is_empty() {
        snapshot.fetch_error = Some(errors.join("; "));
    }

    snapshot
}

/// Official Google Antigravity / Gemini quota reset feed (`@_mohansolo`, Varun Mohan) via geminireset.app
async fn fetch_gemini_reset_feed(client: &Client) -> Result<Vec<NewsFeedItem>, String> {
    let resp = client
        .get("https://geminireset.app/api/v1/latest")
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("geminireset HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let Some(latest) = v.get("latest").filter(|x| x.is_object()) else {
        return Ok(vec![]);
    };
    let id = latest
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("gemini-latest");
    let author = latest
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or("@_mohansolo");
    let title = latest
        .pointer("/title/en")
        .or_else(|| latest.pointer("/title/ko"))
        .and_then(Value::as_str)
        .unwrap_or("Gemini / Antigravity quota reset")
        .trim()
        .to_owned();
    let summary = latest
        .pointer("/summary/en")
        .or_else(|| latest.pointer("/summary/ko"))
        .and_then(Value::as_str)
        .unwrap_or(&title)
        .trim()
        .to_owned();
    let url = latest
        .get("source")
        .or_else(|| latest.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let published_at = latest
        .get("announcedAt")
        .or_else(|| latest.get("updatedAt"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    Ok(vec![NewsFeedItem {
        id: format!("geminireset-{id}"),
        source: "geminireset.app".into(),
        provider: Some(ProviderKind::Antigravity),
        author: format!("Varun Mohan ({author})"),
        title,
        text: summary,
        url,
        published_at,
        kind: "official".into(),
        is_reset_signal: true,
    }])
}

/// Parses RFC3339 or `YYYY-MM-DD` feed timestamps into UTC.
pub fn parse_feed_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw.trim()) {
        return Some(dt.with_timezone(&Utc));
    }
    chrono::NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(12, 0, 0))
        .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
}

/// Extracts a canonical X/Twitter status snowflake ID from a post URL or provider-prefixed item ID
/// so overlapping reset trackers (`geminireset.app`, `codex-reset.com`, `claude-resets.com`) merge cleanly.
pub fn canonical_status_id(url: Option<&str>, id: &str) -> Option<String> {
    if let Some(u) = url
        && let Some(pos) = u.find("/status/")
    {
        let tail = &u[pos + "/status/".len()..];
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 10 {
            return Some(digits);
        }
    }
    let stripped = id
        .strip_prefix("geminireset-")
        .or_else(|| id.strip_prefix("claudereset-claude-"))
        .or_else(|| id.strip_prefix("claudereset-gemini-"))
        .or_else(|| id.strip_prefix("claudereset-codex-"))
        .or_else(|| id.strip_prefix("claudereset-"))
        .unwrap_or(id);
    if stripped.len() >= 10 && stripped.bytes().all(|b| b.is_ascii_digit()) {
        return Some(stripped.to_owned());
    }
    None
}

/// Deduplicates feed items that refer to the same canonical X/Twitter status ID while preserving
/// the primary provider feed's copy and inheriting official reset confirmation from secondary ledgers.
pub fn dedup_and_merge_feed_items(items: &mut Vec<NewsFeedItem>) {
    let mut merged: Vec<NewsFeedItem> = Vec::with_capacity(items.len());
    let mut seen_by_status: HashMap<String, usize> = HashMap::new();

    for item in items.drain(..) {
        if let Some(status_id) = canonical_status_id(item.url.as_deref(), &item.id) {
            if let Some(&idx) = seen_by_status.get(&status_id) {
                let existing = &mut merged[idx];
                existing.is_reset_signal |= item.is_reset_signal;
                if item.kind == "official" && existing.kind != "official" {
                    existing.kind = "official".into();
                }
                if existing.published_at.is_none() {
                    existing.published_at = item.published_at;
                }
                if existing.url.is_none() {
                    existing.url = item.url;
                }
                continue;
            }
            seen_by_status.insert(status_id, merged.len());
        }
        merged.push(item);
    }

    *items = merged;
}

fn extract_x_handle(account: Option<&str>, url: Option<&str>) -> Option<String> {
    if let Some(acct) = account.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(acct.trim_start_matches('@').to_owned());
    }
    let u = url?;
    for host in ["x.com/", "twitter.com/"] {
        if let Some(pos) = u.find(host) {
            let rest = &u[pos + host.len()..];
            let handle = rest.split('/').next().unwrap_or("").trim();
            if !handle.is_empty() && !matches!(handle, "i" | "intent" | "search") {
                return Some(handle.trim_start_matches('@').to_owned());
            }
        }
    }
    None
}

fn format_ledger_author(
    provider: ProviderKind,
    account: Option<&str>,
    url: Option<&str>,
) -> String {
    let handle = extract_x_handle(account, url);
    match handle.as_deref() {
        Some("_mohansolo") => "Varun Mohan (@_mohansolo)".into(),
        Some("thsottiaux") => "Tibo (@thsottiaux)".into(),
        Some("ClaudeDevs") => "Claude (@ClaudeDevs)".into(),
        Some("bcherny") => "Boris Cherny (@bcherny)".into(),
        Some("OfficialLoganK") => "Logan Kilpatrick (@OfficialLoganK)".into(),
        Some(h) => format!("{} (@{h})", provider.display_name()),
        None => match provider {
            ProviderKind::Claude => "Claude (@ClaudeDevs)".into(),
            ProviderKind::Antigravity => "Varun Mohan (@_mohansolo)".into(),
            ProviderKind::Codex => "Tibo (@thsottiaux)".into(),
        },
    }
}

/// Parses the multi-provider reset ledger (`claude`, `gemini` -> Antigravity, `codex`)
/// returned by `https://claude-resets.com/api/resets`.
pub fn parse_multi_provider_reset_ledger(v: &Value) -> Vec<NewsFeedItem> {
    let mut out = Vec::new();
    let specs = [
        ("claude", ProviderKind::Claude),
        ("gemini", ProviderKind::Antigravity),
        ("codex", ProviderKind::Codex),
    ];

    for (prov_key, provider) in specs {
        let Some(events) = v
            .pointer(&format!("/providers/{prov_key}/events"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for ev in events.iter().rev().take(5) {
            let id = ev.get("id").and_then(Value::as_str).unwrap_or_default();
            let note = ev.get("note").and_then(Value::as_str).unwrap_or("").trim();
            if note.is_empty() {
                continue;
            }
            let raw_kind = ev.get("kind").and_then(Value::as_str).unwrap_or("reset");
            let is_reset_event = raw_kind.eq_ignore_ascii_case("reset");
            let url = ev.get("url").and_then(Value::as_str).map(str::to_owned);
            let account = ev.get("account").and_then(Value::as_str);

            // Guard `gemini` ledger items so only Antigravity / official Gemini quota resets map to Antigravity
            if prov_key == "gemini" {
                let lower_note = note.to_ascii_lowercase();
                let handle = extract_x_handle(account, url.as_deref()).unwrap_or_default();
                let is_agy_relevant = handle.eq_ignore_ascii_case("_mohansolo")
                    || lower_note.contains("antigravity")
                    || lower_note.contains("agy")
                    || lower_note.contains("gemini");
                if !is_agy_relevant {
                    continue;
                }
            }

            let title = if note.chars().count() > 78 {
                format!("{}…", note.chars().take(78).collect::<String>())
            } else {
                note.to_owned()
            };
            let author = format_ledger_author(provider, account, url.as_deref());

            out.push(NewsFeedItem {
                id: format!("claudereset-{prov_key}-{id}"),
                source: "claude-resets.com".into(),
                provider: Some(provider),
                author,
                title,
                text: note.to_owned(),
                url,
                published_at: ev.get("date").and_then(Value::as_str).map(str::to_owned),
                kind: if is_reset_event {
                    "official".into()
                } else {
                    "policy".into()
                },
                is_reset_signal: is_reset_event || note.to_ascii_lowercase().contains("reset"),
            });
        }
    }

    out
}

/// Multi-provider curated + upstream reset ledger (`claude`, `gemini`/Antigravity, `codex`)
/// via `claude-resets.com/api/resets`. Ensures Antigravity & Codex resets are caught even if
/// `geminireset.app` or `codex-reset.com` lags behind.
async fn fetch_multi_provider_reset_ledger(client: &Client) -> Result<Vec<NewsFeedItem>, String> {
    let resp = client
        .get("https://claude-resets.com/api/resets")
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("claude-resets HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(parse_multi_provider_reset_ledger(&v))
}

/// Parses structured `official_signal` JSON from codex-reset.com/api/forecast.
/// Only returns an active UPCOMING reset (`end_at > now` or `target_at + 1h > now`).
pub fn extract_codex_official_signal(
    forecast: &CodexResetForecast,
    now: DateTime<Utc>,
) -> Option<UpcomingGlobalReset> {
    let raw = forecast.official_signal.as_deref()?;
    let v: Value = serde_json::from_str(raw).ok()?;

    let summary = v
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let score = v
        .pointer("/score/value")
        .and_then(Value::as_i64)
        .unwrap_or(80);
    if score < 55 {
        return None;
    }

    let announced_at = v
        .get("at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc));
    let target_at = v
        .pointer("/window/target_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| announced_at.and_then(|a| parse_announced_reset_time(&summary, a)));
    let end_at = v
        .pointer("/window/end_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| target_at.map(|t| t + Duration::hours(1)));

    // Only boost while the announced reset window has NOT yet passed!
    let active_until = end_at.or_else(|| target_at.map(|t| t + Duration::hours(1)))?;
    if active_until <= now {
        return None;
    }

    let id = v
        .get("alert_event_id")
        .or_else(|| v.get("tweet_id"))
        .and_then(Value::as_str)
        .unwrap_or("codex-official-signal")
        .to_owned();
    let signal_type = v
        .get("signal_type")
        .or_else(|| v.pointer("/score/band"))
        .and_then(Value::as_str)
        .unwrap_or("dated_commitment")
        .to_owned();

    Some(UpcomingGlobalReset {
        id,
        provider: ProviderKind::Codex,
        author: "Tibo (@thsottiaux)".into(),
        summary,
        url: v.get("url").and_then(Value::as_str).map(str::to_owned),
        target_at,
        end_at: Some(active_until),
        announced_at,
        confidence: score,
        signal_type,
    })
}

fn has_future_reset_cue(lower: &str) -> bool {
    lower.contains("tomorrow")
        || lower.contains("tonight")
        || lower.contains("will reset")
        || lower.contains("scheduled")
        || lower.contains("upcoming")
        || lower.contains("around ")
        || (lower.contains("in ") && (lower.contains("hour") || lower.contains("hr")))
}

/// Returns true when a feed item is an official **immediate / active** global reset or banked-reset
/// announcement (e.g., `"Resetting Gemini quota for everyone!"` or `"Banked reset is online"`),
/// as opposed to a purely future pre-announcement (which belongs in `upcoming_resets`).
pub fn is_immediate_official_reset(item: &NewsFeedItem) -> bool {
    if item.provider.is_none() || !item.is_reset_signal || item.kind != "official" {
        return false;
    }
    let is_official_source = matches!(
        item.source.as_str(),
        "codex-reset.com" | "geminireset.app" | "claude-resets.com"
    );
    if !is_official_source {
        return false;
    }
    let lower = item.text.to_ascii_lowercase();
    if !lower.contains("reset") {
        return false;
    }
    // Pure future-scheduled pre-announcements (e.g. "Global reset tomorrow around 4pm PST")
    // are handled via `upcoming_resets` instead of firing an immediate "just reset" alert.
    if has_future_reset_cue(&lower)
        && let Some(announced_at) = item
            .published_at
            .as_deref()
            .and_then(parse_feed_timestamp)
        && parse_announced_reset_time(&item.text, announced_at).is_some()
    {
        return false;
    }
    true
}

/// Detects pre-announced UPCOMING global resets from official feed posts (Codex, Antigravity, Claude)
/// and converts mentioned PST/PDT/PT/EST/EDT/ET/UTC times into exact UTC timestamps.
/// Already-completed resets (no future schedule) are intentionally ignored here since live usage reflects them.
pub fn extract_upcoming_reset_from_feed_item(
    item: &NewsFeedItem,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> Option<UpcomingGlobalReset> {
    let lower = item.text.to_ascii_lowercase();
    if !lower.contains("reset") {
        return None;
    }
    // Reject already-completed / past-tense notices (usage API already reflects completed resets!)
    if lower.contains("is online")
        || lower.contains("has been reset")
        || lower.contains("was reset")
        || lower.contains("just reset")
        || lower.contains("banked reset")
    {
        return None;
    }

    let announced_at = item
        .published_at
        .as_deref()
        .and_then(parse_feed_timestamp)?;

    // Ignore announcements older than 48h
    if (now - announced_at).num_hours() > 48 {
        return None;
    }

    if !has_future_reset_cue(&lower) {
        return None;
    }

    let target_at = parse_announced_reset_time(&item.text, announced_at)?;
    let end_at = target_at + Duration::hours(1);
    if end_at <= now {
        return None;
    }

    Some(UpcomingGlobalReset {
        id: format!("feed-reset-{}", item.id),
        provider,
        author: item.author.clone(),
        summary: item.title.clone(),
        url: item.url.clone(),
        target_at: Some(target_at),
        end_at: Some(end_at),
        announced_at: Some(announced_at),
        confidence: 85,
        signal_type: "announced".into(),
    })
}

/// Parses relative / timezone-qualified clock mentions in reset announcements into exact UTC:
/// e.g. `"Global reset tomorrow around 4pm PST"` posted at `2026-12-01T06:13:50Z`
/// -> `2026-12-02T00:00:00Z` (`2026-12-01 16:00 PST` = `2026-12-02 09:00 KST`).
pub fn parse_announced_reset_time(text: &str, announced_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = text.to_ascii_lowercase();
    let tokens: Vec<String> = lower
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | '(' | ')'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    // Case 1: "in N hours" / "in N hrs"
    for w in tokens.windows(3) {
        if w[0] == "in" && (w[2].starts_with("hour") || w[2].starts_with("hr")) {
            if let Ok(hrs) = w[1].parse::<i64>() {
                if (1..=72).contains(&hrs) {
                    return Some(announced_at + Duration::hours(hrs));
                }
            }
        }
    }

    // Case 2: "<hour>[:<min>](am|pm) <tz>" (e.g. "4pm pst", "4:30pm pt", "18:00 utc")
    #[derive(Clone, Copy)]
    enum ParsedTz {
        Fixed(i32),
        UsDst(i32), // standard UTC offset hours (e.g. -8 for PT, -5 for ET); adds +1h during US DST
    }

    let mut parsed_tz: Option<ParsedTz> = None;
    let mut parsed_hm: Option<(u32, u32)> = None;

    for (i, tok) in tokens.iter().enumerate() {
        let maybe_tz = match tok.as_str() {
            "pst" => Some(ParsedTz::Fixed(-8 * 3600)),
            "pdt" => Some(ParsedTz::Fixed(-7 * 3600)),
            "pt" => Some(ParsedTz::UsDst(-8)),
            "mst" => Some(ParsedTz::Fixed(-7 * 3600)),
            "mdt" => Some(ParsedTz::Fixed(-6 * 3600)),
            "mt" => Some(ParsedTz::UsDst(-7)),
            "cst" => Some(ParsedTz::Fixed(-6 * 3600)),
            "cdt" => Some(ParsedTz::Fixed(-5 * 3600)),
            "ct" => Some(ParsedTz::UsDst(-6)),
            "est" => Some(ParsedTz::Fixed(-5 * 3600)),
            "edt" => Some(ParsedTz::Fixed(-4 * 3600)),
            "et" => Some(ParsedTz::UsDst(-5)),
            "utc" | "gmt" => Some(ParsedTz::Fixed(0)),
            "cet" => Some(ParsedTz::Fixed(3600)),
            "cest" => Some(ParsedTz::Fixed(2 * 3600)),
            "kst" | "jst" => Some(ParsedTz::Fixed(9 * 3600)),
            _ => None,
        };
        if let Some(tz) = maybe_tz {
            parsed_tz = Some(tz);
            // Look 1 or 2 tokens backward for time like "4pm", "4:30pm", or "4" + "pm"
            if i >= 1 {
                if let Some(hm) = parse_clock_token(&tokens[i - 1]) {
                    parsed_hm = Some(hm);
                    break;
                }
            }
            if i >= 2 && matches!(tokens[i - 1].as_str(), "am" | "pm") {
                if let Some(hm) = parse_clock_token(&format!("{}{}", tokens[i - 2], tokens[i - 1])) {
                    parsed_hm = Some(hm);
                    break;
                }
            }
        }
    }

    // Case 3: "by EOD" / "end of day" (e.g. "Tomorrow, we reset again... by EOD") -> 23:59 PT
    if parsed_hm.is_none()
        && (tokens.iter().any(|t| t == "eod") || lower.contains("end of day"))
    {
        parsed_hm = Some((23, 59));
        if parsed_tz.is_none() {
            parsed_tz = Some(ParsedTz::UsDst(-8));
        }
    }

    let (hour, min) = parsed_hm?;
    let tz = parsed_tz.unwrap_or(ParsedTz::UsDst(-8));
    let announced_offset_secs = match tz {
        ParsedTz::Fixed(secs) => secs,
        ParsedTz::UsDst(std_hrs) => us_offset_secs_at_utc(announced_at, std_hrs),
    };
    let announced_offset = FixedOffset::east_opt(announced_offset_secs)?;
    let announced_in_tz = announced_at.with_timezone(&announced_offset);
    let mut target_date = announced_in_tz.date_naive();
    if lower.contains("tomorrow") {
        target_date += Duration::days(1);
    }

    let build_candidate = |date: NaiveDate| -> Option<DateTime<Utc>> {
        let target_offset_secs = match tz {
            ParsedTz::Fixed(secs) => secs,
            ParsedTz::UsDst(std_hrs) => us_offset_secs_for_local(date, hour, std_hrs),
        };
        let target_offset = FixedOffset::east_opt(target_offset_secs)?;
        let naive_dt = date.and_time(NaiveTime::from_hms_opt(hour, min, 0)?);
        target_offset
            .from_local_datetime(&naive_dt)
            .single()
            .map(|d| d.with_timezone(&Utc))
    };

    let mut candidate = build_candidate(target_date)?;
    // If "today"/unspecified clock already passed by >1h relative to announced_at, roll +1 day
    // (re-evaluating DST offset on the rolled date in case it crosses a DST transition day).
    if !lower.contains("tomorrow") && candidate < announced_at - Duration::hours(1) {
        candidate = build_candidate(target_date + Duration::days(1))?;
    }
    Some(candidate)
}

/// Returns the Nth Sunday (1-indexed) of `month` in `year`.
fn nth_sunday(year: i32, month: u32, n: u32) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let days_until_sun = (7 - first.weekday().num_days_from_sunday()) % 7;
    NaiveDate::from_ymd_opt(year, month, 1 + days_until_sun + (n - 1) * 7)
}

/// Exact US DST rule (2nd Sunday of March 02:00 local -> 1st Sunday of November 02:00 local)
/// evaluated for a UTC instant.
fn us_offset_secs_at_utc(dt_utc: DateTime<Utc>, std_offset_hours: i32) -> i32 {
    let year = dt_utc.year();
    let is_dst = match (nth_sunday(year, 3, 2), nth_sunday(year, 11, 1)) {
        (Some(spring_date), Some(fall_date)) => {
            let spring_naive = spring_date
                .and_hms_opt(2, 0, 0)
                .unwrap_or_else(|| spring_date.and_hms_opt(0, 0, 0).unwrap());
            let fall_naive = fall_date
                .and_hms_opt(1, 0, 0)
                .unwrap_or_else(|| fall_date.and_hms_opt(0, 0, 0).unwrap());
            let spring_utc = DateTime::<Utc>::from_naive_utc_and_offset(spring_naive, Utc)
                - Duration::hours(std_offset_hours as i64);
            let fall_utc = DateTime::<Utc>::from_naive_utc_and_offset(fall_naive, Utc)
                - Duration::hours(std_offset_hours as i64);
            dt_utc >= spring_utc && dt_utc < fall_utc
        }
        _ => false,
    };
    (if is_dst {
        std_offset_hours + 1
    } else {
        std_offset_hours
    }) * 3600
}

/// Exact US DST rule evaluated for a target local calendar date and hour.
fn us_offset_secs_for_local(date: NaiveDate, local_hour: u32, std_offset_hours: i32) -> i32 {
    let year = date.year();
    let is_dst = match (nth_sunday(year, 3, 2), nth_sunday(year, 11, 1)) {
        (Some(spring_date), Some(fall_date)) => {
            if date > spring_date && date < fall_date {
                true
            } else if date == spring_date {
                local_hour >= 2
            } else if date == fall_date {
                local_hour < 2
            } else {
                false
            }
        }
        _ => false,
    };
    (if is_dst {
        std_offset_hours + 1
    } else {
        std_offset_hours
    }) * 3600
}

fn parse_clock_token(tok: &str) -> Option<(u32, u32)> {
    let (body, is_pm, is_am) = if let Some(b) = tok.strip_suffix("pm") {
        (b, true, false)
    } else if let Some(b) = tok.strip_suffix("am") {
        (b, false, true)
    } else if tok.contains(':') {
        (tok, false, false)
    } else {
        return None;
    };

    let (h_str, m_str) = match body.split_once(':') {
        Some((h, m)) => (h, m),
        None => (body, "0"),
    };
    let mut h: u32 = h_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if m > 59 {
        return None;
    }
    if is_pm {
        if h == 0 || h > 12 {
            return None;
        }
        if h != 12 {
            h += 12;
        }
    } else if is_am {
        if h == 0 || h > 12 {
            return None;
        }
        if h == 12 {
            h = 0;
        }
    } else if h > 23 {
        return None;
    }
    Some((h, m))
}

async fn fetch_reddit_signals(
    client: &Client,
    subreddit: &str,
    provider: ProviderKind,
) -> Result<Vec<NewsFeedItem>, String> {
    let url = format!("https://www.reddit.com/r/{subreddit}/new.json?limit=25");
    let resp = client
        .get(&url)
        .header("User-Agent", "nocap/1.0 (macos; personal quota monitor)")
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("Reddit HTTP {}", resp.status()));
    }

    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let children = v
        .pointer("/data/children")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let keywords = [
        "reset",
        "quota",
        "limit",
        "2x",
        "bonus",
        "banked",
        "free reset",
        "refresh",
        "rate limit",
        "usage",
    ];

    let mut out = Vec::new();
    for c in children {
        let Some(d) = c.get("data") else { continue };
        let title = d.get("title").and_then(Value::as_str).unwrap_or("").trim();
        if title.is_empty() {
            continue;
        }
        let selftext = d.get("selftext").and_then(Value::as_str).unwrap_or("").trim();
        let combined = format!("{} {}", title.to_lowercase(), selftext.to_lowercase());
        if !keywords.iter().any(|kw| combined.contains(kw)) {
            continue;
        }
        let id = d
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let permalink = d
            .get("permalink")
            .and_then(Value::as_str)
            .map(|p| format!("https://www.reddit.com{p}"));
        let created_utc = d.get("created_utc").and_then(Value::as_f64);
        let published_at = created_utc
            .and_then(|ts| chrono::DateTime::from_timestamp(ts as i64, 0))
            .map(|dt| dt.to_rfc3339());

        let is_reset_signal = combined.contains("reset")
            || combined.contains("2x")
            || combined.contains("bonus")
            || combined.contains("banked");

        let snippet = if selftext.is_empty() {
            title.to_owned()
        } else {
            let trimmed: String = selftext.chars().take(160).collect();
            format!("{title}\n{trimmed}")
        };

        out.push(NewsFeedItem {
            id: format!("reddit-{subreddit}-{id}"),
            source: format!("r/{subreddit}"),
            provider: Some(provider),
            author: format!("r/{subreddit}"),
            title: title.to_owned(),
            text: snippet,
            url: permalink,
            published_at,
            kind: "community".into(),
            is_reset_signal,
        });

        if out.len() >= 4 {
            break;
        }
    }
    Ok(out)
}

async fn fetch_codex_forecast(client: &Client) -> Result<CodexResetForecast, String> {
    let resp = client
        .get("https://codex-reset.com/api/forecast")
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let v: Value = resp.json().await.map_err(|e| e.to_string())?;

    let prob_24h = v
        .pointer("/probabilities/rounded_24h")
        .and_then(Value::as_i64);
    let prob_48h = v
        .pointer("/probabilities/rounded_48h")
        .and_then(Value::as_i64);

    let context_summary = v
        .pointer("/context_copy/ko")
        .or_else(|| v.pointer("/context_copy/en"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let official_signal = v.get("official_signal").and_then(|s| {
        if s.is_null() {
            None
        } else if let Some(txt) = s.as_str() {
            Some(txt.to_owned())
        } else {
            Some(s.to_string())
        }
    });

    Ok(CodexResetForecast {
        updated_at: v.get("updated_at").and_then(Value::as_str).map(str::to_owned),
        prob_24h,
        prob_48h,
        last_reset_at: v
            .get("last_reset_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
        age_days: v.get("age_days").and_then(Value::as_f64),
        recent_median_days: v
            .pointer("/cadence/recent_median_days")
            .and_then(Value::as_f64),
        accelerating: v
            .pointer("/cadence/accelerating")
            .and_then(Value::as_bool),
        state: v
            .pointer("/context/state")
            .and_then(Value::as_str)
            .map(str::to_owned),
        time_window_label: v
            .pointer("/time_window/label")
            .and_then(Value::as_str)
            .map(|l| format!("{l} UTC")),
        context_summary,
        official_signal,
    })
}

async fn fetch_codex_feed(client: &Client) -> Result<Vec<NewsFeedItem>, String> {
    let resp = client
        .get("https://codex-reset.com/api/feed")
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }

    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let author = v
        .pointer("/profile/name")
        .and_then(Value::as_str)
        .unwrap_or("Tibo (OpenAI Codex)");
    let handle = v
        .pointer("/profile/handle")
        .and_then(Value::as_str)
        .unwrap_or("thsottiaux");

    let tweets = v
        .get("tweets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::new();
    for t in tweets.into_iter().take(10) {
        let id = t
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let text = t
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if text.is_empty() {
            continue;
        }
        let mut kind = t
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("update")
            .to_owned();
        let lane = t
            .get("tibo_lane")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let explicit_reset = t
            .get("explicit_reset_claim")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let lower = text.to_lowercase();
        let confirmed_live_reset = explicit_reset
            || lower.contains("reset is done")
            || lower.contains("reset is live")
            || lower.contains("banked reset is online")
            || (lower.contains("resetting") && lower.contains("quota"));
        if confirmed_live_reset {
            kind = "official".into();
        }
        let is_reset_signal = confirmed_live_reset
            || lane.contains("reset")
            || lower.contains("banked reset")
            || lower.contains("reset")
            || lower.contains("2x")
            || lower.contains("bonus")
            || lower.contains("limit");

        let first_line = text.lines().next().unwrap_or(&text);
        let title = if first_line.chars().count() > 72 {
            format!("{}…", first_line.chars().take(72).collect::<String>())
        } else {
            first_line.to_owned()
        };

        items.push(NewsFeedItem {
            id,
            source: "codex-reset.com".into(),
            provider: Some(ProviderKind::Codex),
            author: format!("{author} (@{handle})"),
            title,
            text,
            url: t.get("url").and_then(Value::as_str).map(str::to_owned),
            published_at: t.get("at").and_then(Value::as_str).map(str::to_owned),
            kind,
            is_reset_signal,
        });
    }

    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pst_tomorrow_reset_announcement_to_exact_utc() {
        // Tibo tweeted at 2026-12-01T06:13:50Z (= 2026-11-30 22:13 PST)
        // "tomorrow around 4pm PST" -> 2026-12-01 16:00 PST -> 2026-12-02T00:00:00Z (= Dec 2 09:00 KST!)
        let announced = DateTime::parse_from_rfc3339("2026-12-01T06:13:50Z")
            .unwrap()
            .with_timezone(&Utc);
        let parsed = parse_announced_reset_time(
            "Global reset tomorrow around 4pm PST. We're so back",
            announced,
        )
        .expect("should parse 4pm PST tomorrow");
        assert_eq!(parsed.to_rfc3339(), "2026-12-02T00:00:00+00:00");
    }

    #[test]
    fn handles_us_dst_transitions_accurately_for_pt_and_et() {
        // 2026 US DST: starts 2026-03-08 (2nd Sun of Mar), ends 2026-11-01 (1st Sun of Nov)

        // 1. Before DST starts (2026-03-05 16:00 PT -> PST UTC-8 -> 2026-03-06T00:00:00Z)
        let mar5 = DateTime::parse_from_rfc3339("2026-03-05T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p1 = parse_announced_reset_time("Global reset today around 4pm PT", mar5).unwrap();
        assert_eq!(p1.to_rfc3339(), "2026-03-06T00:00:00+00:00");

        // 2. Spring-forward eve: posted 2026-03-07 22:00 PST (= 2026-03-08T06:00:00Z)
        //    "tomorrow around 4pm PT" -> 2026-03-08 16:00 PDT (UTC-7!) -> 2026-03-08T23:00:00Z
        let spring_eve = DateTime::parse_from_rfc3339("2026-03-08T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p2 = parse_announced_reset_time("Global reset tomorrow around 4pm PT", spring_eve)
            .unwrap();
        assert_eq!(p2.to_rfc3339(), "2026-03-08T23:00:00+00:00");

        // 3. Mid-March after DST starts (previously broken by 4..=10 month check!)
        //    2026-03-15 16:00 PT -> PDT UTC-7 -> 2026-03-15T23:00:00Z (= Mar 16 08:00 KST)
        let mar15 = DateTime::parse_from_rfc3339("2026-03-15T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p3 = parse_announced_reset_time("Global reset around 4pm PT", mar15).unwrap();
        assert_eq!(p3.to_rfc3339(), "2026-03-15T23:00:00+00:00");

        // 4. Early November BEFORE 1st Sunday (2024-11-02; 1st Sun is Nov 3, 2024)
        //    2024-11-02 16:00 PT -> still PDT UTC-7 -> 2024-11-02T23:00:00Z
        let nov2_2024 = DateTime::parse_from_rfc3339("2024-11-02T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p4 = parse_announced_reset_time("Global reset around 4pm PT", nov2_2024).unwrap();
        assert_eq!(p4.to_rfc3339(), "2024-11-02T23:00:00+00:00");

        // 5. Fall-back day after 2am (2026-11-01 16:00 PT -> PST UTC-8 -> 2026-11-02T00:00:00Z)
        let nov1_2026 = DateTime::parse_from_rfc3339("2026-11-01T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let p5 = parse_announced_reset_time("Global reset around 4pm PT", nov1_2026).unwrap();
        assert_eq!(p5.to_rfc3339(), "2026-11-02T00:00:00+00:00");

        // 6. ET in March after DST starts (EDT UTC-4): 2026-03-15 16:00 ET -> 20:00 UTC
        let p6 = parse_announced_reset_time("Global reset around 4pm ET", mar15).unwrap();
        assert_eq!(p6.to_rfc3339(), "2026-03-15T20:00:00+00:00");
    }

    #[test]
    fn ignores_completed_or_expired_resets_and_keeps_upcoming_ones() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T13:45:00Z")
            .unwrap()
            .with_timezone(&Utc);

        // Already-completed Antigravity reset notice (no future schedule) -> NOT upcoming
        let past_item = NewsFeedItem {
            id: "agy-done".into(),
            source: "geminireset.app".into(),
            provider: Some(ProviderKind::Antigravity),
            author: "Varun Mohan (@_mohansolo)".into(),
            title: "Gemini quota reset on Antigravity for all users".into(),
            text: "Post announces resetting Gemini quota on AGY for all users.".into(),
            url: None,
            published_at: Some("2026-12-01T06:19:52Z".into()),
            kind: "official".into(),
            is_reset_signal: true,
        };
        assert!(extract_upcoming_reset_from_feed_item(
            &past_item,
            ProviderKind::Antigravity,
            now
        )
        .is_none());

        // Pre-announced upcoming Antigravity reset tomorrow 4pm PST -> detected!
        let future_item = NewsFeedItem {
            id: "agy-future".into(),
            source: "geminireset.app".into(),
            provider: Some(ProviderKind::Antigravity),
            author: "Varun Mohan (@_mohansolo)".into(),
            title: "Global reset tomorrow around 4pm PST".into(),
            text: "Global reset tomorrow around 4pm PST for all Antigravity users!".into(),
            url: None,
            published_at: Some("2026-12-01T06:19:52Z".into()),
            kind: "official".into(),
            is_reset_signal: true,
        };
        let sig = extract_upcoming_reset_from_feed_item(
            &future_item,
            ProviderKind::Antigravity,
            now,
        )
        .expect("should detect upcoming Antigravity reset");
        assert_eq!(sig.provider, ProviderKind::Antigravity);
        assert_eq!(
            sig.target_at.unwrap().to_rfc3339(),
            "2026-12-02T00:00:00+00:00"
        );
    }

    #[test]
    fn multi_provider_ledger_ingests_antigravity_and_dedups_with_geminireset() {
        let ledger_json: Value = serde_json::json!({
            "providers": {
                "claude": {
                    "events": [
                        {
                            "id": "policy-1",
                            "date": "2026-12-04T00:00:00Z",
                            "kind": "policy",
                            "note": "Usage policy clarification for Team plans",
                            "url": "https://x.com/ClaudeDevs/status/2129000000000000001"
                        },
                        {
                            "id": "2120275296637321476",
                            "date": "2026-11-10T21:59:58Z",
                            "kind": "reset",
                            "resetType": "banked",
                            "note": "One free full reset for all Pro, Max, Ultra and Team users, usable until December 10.",
                            "url": "https://x.com/ClaudeDevs/status/2120275296637321476"
                        }
                    ]
                },
                "gemini": {
                    "events": [
                        {
                            "id": "2127648858826223888",
                            "date": "2026-12-01T06:19:52Z",
                            "kind": "reset",
                            "resetType": "regular",
                            "url": "https://x.com/_mohansolo/status/2127648858826223888",
                            "note": "Resetting Gemini quota on AGY for all users 🚀"
                        },
                        {
                            "id": "2129336314948681895",
                            "date": "2026-12-05T22:05:13Z",
                            "kind": "reset",
                            "resetType": "regular",
                            "url": "https://x.com/_mohansolo/status/2129336314948681895",
                            "note": "Antigravity is growing quickly, just hit 5 million weekly active users 🚀 Resetting Gemini quota for everyone!"
                        }
                    ]
                },
                "codex": {
                    "events": [
                        {
                            "id": "2128395632465576043",
                            "date": "2026-12-03T07:47:17Z",
                            "kind": "reset",
                            "resetType": "regular",
                            "url": "https://x.com/thsottiaux/status/2128395632465576043",
                            "note": "My dot just confirmed that the reset is done"
                        }
                    ]
                }
            }
        });

        let mut items = vec![
            // Primary codex-reset.com feed item (kind="other") for same Codex status ID
            NewsFeedItem {
                id: "2128395632465576043".into(),
                source: "codex-reset.com".into(),
                provider: Some(ProviderKind::Codex),
                author: "Tibo (@thsottiaux)".into(),
                title: "My dot just confirmed that the reset is done".into(),
                text: "My dot just confirmed that the reset is done".into(),
                url: Some("https://x.com/thsottiaux/status/2128395632465576043".into()),
                published_at: Some("2026-12-03T07:47:17.000Z".into()),
                kind: "other".into(),
                is_reset_signal: true,
            },
            // Stale geminireset.app Dec 1 item
            NewsFeedItem {
                id: "geminireset-2127648858826223888".into(),
                source: "geminireset.app".into(),
                provider: Some(ProviderKind::Antigravity),
                author: "Varun Mohan (@_mohansolo)".into(),
                title: "Antigravity Global Gemini Quota Reset".into(),
                text: "Resetting Gemini quota on AGY for all users.".into(),
                url: Some("https://x.com/_mohansolo/status/2127648858826223888".into()),
                published_at: Some("2026-12-01T06:19:52.000Z".into()),
                kind: "official".into(),
                is_reset_signal: true,
            },
        ];

        items.extend(parse_multi_provider_reset_ledger(&ledger_json));
        dedup_and_merge_feed_items(&mut items);

        // Dec 1 Antigravity status must appear only once (deduped across geminireset.app & claude-resets.com)
        assert_eq!(
            items
                .iter()
                .filter(|i| canonical_status_id(i.url.as_deref(), &i.id).as_deref()
                    == Some("2127648858826223888"))
                .count(),
            1
        );
        // Dec 3 Codex status must appear once and be promoted to kind="official"
        let codex_item = items
            .iter()
            .find(|i| {
                canonical_status_id(i.url.as_deref(), &i.id).as_deref()
                    == Some("2128395632465576043")
            })
            .expect("codex reset item present");
        assert_eq!(codex_item.kind, "official");
        assert!(is_immediate_official_reset(codex_item));

        // Dec 5 Antigravity 5M WAU reset MUST be ingested as immediate official Antigravity reset!
        let dec5 = items
            .iter()
            .find(|i| {
                canonical_status_id(i.url.as_deref(), &i.id).as_deref()
                    == Some("2129336314948681895")
            })
            .expect("Dec 5 Antigravity reset ingested from multi-provider ledger");
        assert_eq!(dec5.provider, Some(ProviderKind::Antigravity));
        assert_eq!(dec5.author, "Varun Mohan (@_mohansolo)");
        assert_eq!(dec5.kind, "official");
        assert!(dec5.is_reset_signal);
        assert!(is_immediate_official_reset(dec5));

        // Claude policy note must NOT be classified as an immediate reset alert
        let policy = items
            .iter()
            .find(|i| i.id.contains("policy-1"))
            .expect("policy item present");
        assert_eq!(policy.kind, "policy");
        assert!(!is_immediate_official_reset(policy));
    }

    #[test]
    fn parses_tomorrow_by_eod_as_upcoming_and_not_immediate() {
        let now = DateTime::parse_from_rfc3339("2026-12-02T05:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let item = NewsFeedItem {
            id: "2127987172976529572".into(),
            source: "codex-reset.com".into(),
            provider: Some(ProviderKind::Codex),
            author: "Tibo (@thsottiaux)".into(),
            title: "Tomorrow, we reset again by EOD".into(),
            text: "Took a while longer to propagate, but all done. Tomorrow, we reset again. Will just say that it will be by EOD and not a specific time.".into(),
            url: Some("https://x.com/thsottiaux/status/2127987172976529572".into()),
            published_at: Some("2026-12-02T04:44:12Z".into()),
            kind: "official".into(),
            is_reset_signal: true,
        };
        let upcoming = extract_upcoming_reset_from_feed_item(&item, ProviderKind::Codex, now)
            .expect("should parse tomorrow by EOD as upcoming reset");
        // 2026-12-02T04:44Z = 2026-12-01 20:44 PST -> tomorrow 23:59 PST = 2026-12-03T07:59:00Z
        assert_eq!(
            upcoming.target_at.unwrap().to_rfc3339(),
            "2026-12-03T07:59:00+00:00"
        );
        assert!(!is_immediate_official_reset(&item));
    }
}
