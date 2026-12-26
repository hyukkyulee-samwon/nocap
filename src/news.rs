use crate::models::{
    CodexResetForecast, NewsFeedItem, NewsSnapshot, ProviderKind, UpcomingGlobalReset,
};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};
use futures_util::future::join_all;
use reqwest::{Client, StatusCode, header};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration as StdDuration, Instant},
};

const USER_AGENT: &str = concat!(
    "nocap/", env!("CARGO_PKG_VERSION"),
    " (local-personal-dashboard; attribution: codex-reset.com, geminireset.app, claude-resets.com)"
);
const REDDIT_UA: &str = "nocap/1.0 (macos; personal quota monitor)";
const FEED_CACHE_TTL: StdDuration = StdDuration::from_secs(45);
const OFFICIAL_SOURCES: &[&str] = &["codex-reset.com", "geminireset.app", "claude-resets.com"];

struct CachedJson {
    etag: Option<String>,
    last_modified: Option<String>,
    body: Arc<Value>,
    fetched_at: Instant,
}

fn json_cache() -> &'static StdMutex<HashMap<String, CachedJson>> {
    static CACHE: OnceLock<StdMutex<HashMap<String, CachedJson>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

async fn fetch_json_cached(client: &Client, url: &str, ua: &str, timeout_secs: u64, ttl: StdDuration) -> Result<Arc<Value>, String> {
    let validators = {
        let g = json_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.get(url) {
            if c.fetched_at.elapsed() < ttl {
                return Ok(Arc::clone(&c.body));
            }
            Some((c.etag.clone(), c.last_modified.clone()))
        } else {
            None
        }
    };
    let mut req = client.get(url).header(header::USER_AGENT, ua).header(header::ACCEPT, "application/json").timeout(StdDuration::from_secs(timeout_secs));
    if let Some((et, lm)) = validators {
        if let Some(v) = et { req = req.header(header::IF_NONE_MATCH, v); }
        if let Some(v) = lm { req = req.header(header::IF_MODIFIED_SINCE, v); }
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if resp.status() == StatusCode::NOT_MODIFIED {
        let mut g = json_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.get_mut(url) {
            c.fetched_at = Instant::now();
            return Ok(Arc::clone(&c.body));
        }
    }
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let hdr = |name| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (etag, last_modified) = (hdr(header::ETAG), hdr(header::LAST_MODIFIED));
    let val = Arc::new(resp.json::<Value>().await.map_err(|e| e.to_string())?);
    json_cache().lock().unwrap_or_else(|e| e.into_inner())
        .insert(url.to_owned(), CachedJson { etag, last_modified, body: Arc::clone(&val), fetched_at: Instant::now() });
    Ok(val)
}

type FeedParser = fn(&Value) -> Vec<NewsFeedItem>;

pub async fn fetch_news(client: &Client) -> NewsSnapshot {
    let now = Utc::now();
    let mut snapshot = NewsSnapshot {
        fetched_at: Some(now), codex_forecast: None, feed_items: Vec::new(),
        upcoming_resets: Vec::new(), fetch_error: None,
    };
    // Primary provider feeds precede multi-provider ledger so richer primary copy wins dedup.
    let sources: &[(&str, &str, u64, FeedParser)] = &[
        ("https://codex-reset.com/api/feed", USER_AGENT, 8, parse_codex_feed),
        ("https://geminireset.app/api/v1/latest", USER_AGENT, 7, parse_gemini_reset),
        ("https://claude-resets.com/api/resets", USER_AGENT, 7, parse_multi_provider_reset_ledger),
        ("https://www.reddit.com/r/google_antigravity/new.json?limit=25", REDDIT_UA, 6, |v| parse_reddit_signals(v, "google_antigravity", ProviderKind::Antigravity)),
        ("https://www.reddit.com/r/ClaudeAI/new.json?limit=25", REDDIT_UA, 6, |v| parse_reddit_signals(v, "ClaudeAI", ProviderKind::Claude)),
    ];
    let (forecast_res, feed_results) = tokio::join!(
        fetch_json_cached(client, "https://codex-reset.com/api/forecast", USER_AGENT, 8, FEED_CACHE_TTL),
        join_all(sources.iter().map(|&(url, ua, secs, parse)| async move {
            fetch_json_cached(client, url, ua, secs, FEED_CACHE_TTL).await.map(|v| parse(&v))
        })),
    );

    let mut errors = Vec::new();
    match forecast_res.map(|v| parse_codex_forecast(&v)) {
        Ok(forecast) => {
            if let Some(sig) = extract_codex_official_signal(&forecast, now) {
                snapshot.upcoming_resets.push(sig);
            }
            snapshot.codex_forecast = Some(forecast);
        }
        Err(e) => errors.push(format!("codex-reset forecast: {e}")),
    }
    for (idx, res) in feed_results.into_iter().enumerate() {
        match res {
            Ok(items) => snapshot.feed_items.extend(items),
            Err(e) if idx == 0 => errors.push(format!("codex-reset feed: {e}")),
            Err(_) => {}
        }
    }

    dedup_and_merge_feed_items(&mut snapshot.feed_items);
    snapshot.feed_items.sort_by_cached_key(|item| {
        std::cmp::Reverse(item.published_at.as_deref().and_then(parse_feed_timestamp).map_or(0, |dt| dt.timestamp()))
    });
    for item in &snapshot.feed_items {
        let Some(prov) = item.provider else { continue };
        if !OFFICIAL_SOURCES.contains(&item.source.as_str()) || snapshot.upcoming_resets.iter().any(|u| u.provider == prov) {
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

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((idx, _)) => format!("{}…", &s[..idx]),
        None => s.to_owned(),
    }
}

fn sget<'a>(v: &'a Value, key: &str) -> Option<&'a str> { v.get(key).and_then(Value::as_str) }
fn sptr<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> { v.pointer(ptr).and_then(Value::as_str) }

fn parse_gemini_reset(v: &Value) -> Vec<NewsFeedItem> {
    let Some(l) = v.get("latest").filter(|x| x.is_object()) else { return vec![] };
    let title = sptr(l, "/title/en").or_else(|| sptr(l, "/title/ko")).unwrap_or("Gemini / Antigravity quota reset").trim().to_owned();
    let text = sptr(l, "/summary/en").or_else(|| sptr(l, "/summary/ko")).unwrap_or(&title).trim().to_owned();
    vec![NewsFeedItem {
        id: format!("geminireset-{}", sget(l, "id").unwrap_or("gemini-latest")),
        source: "geminireset.app".into(),
        provider: Some(ProviderKind::Antigravity),
        author: format!("Varun Mohan ({})", sget(l, "author").unwrap_or("@_mohansolo")),
        title, text,
        url: sget(l, "source").or_else(|| sget(l, "url")).map(str::to_owned),
        published_at: sget(l, "announcedAt").or_else(|| sget(l, "updatedAt")).map(str::to_owned),
        kind: "official".into(), is_reset_signal: true,
    }]
}

pub fn parse_feed_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?.and_hms_opt(12, 0, 0)
        .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
}

pub fn canonical_status_id(url: Option<&str>, id: &str) -> Option<String> {
    if let Some(tail) = url.and_then(|u| u.split_once("/status/").map(|(_, t)| t)) {
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 10 { return Some(digits); }
    }
    let stripped = ["geminireset-", "claudereset-claude-", "claudereset-gemini-", "claudereset-codex-", "claudereset-"]
        .iter().find_map(|p| id.strip_prefix(p)).unwrap_or(id);
    (stripped.len() >= 10 && stripped.bytes().all(|b| b.is_ascii_digit())).then(|| stripped.to_owned())
}

pub fn dedup_and_merge_feed_items(items: &mut Vec<NewsFeedItem>) {
    let (mut merged, mut seen): (Vec<NewsFeedItem>, HashMap<String, usize>) = (Vec::with_capacity(items.len()), HashMap::new());
    for item in items.drain(..) {
        if let Some(sid) = canonical_status_id(item.url.as_deref(), &item.id) {
            if let Some(&idx) = seen.get(&sid) {
                let ex = &mut merged[idx];
                ex.is_reset_signal |= item.is_reset_signal;
                if item.kind == "official" && ex.kind != "official" { ex.kind = "official".into(); }
                ex.published_at = ex.published_at.take().or(item.published_at);
                ex.url = ex.url.take().or(item.url);
                continue;
            }
            seen.insert(sid, merged.len());
        }
        merged.push(item);
    }
    *items = merged;
}

fn extract_x_handle(account: Option<&str>, url: Option<&str>) -> Option<String> {
    if let Some(a) = account.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(a.trim_start_matches('@').to_owned());
    }
    let u = url?;
    ["x.com/", "twitter.com/"].iter().find_map(|h| {
        let handle = u.split_once(h)?.1.split('/').next()?.trim();
        (!handle.is_empty() && !matches!(handle, "i" | "intent" | "search")).then(|| handle.trim_start_matches('@').to_owned())
    })
}

fn format_ledger_author(provider: ProviderKind, account: Option<&str>, url: Option<&str>) -> String {
    match extract_x_handle(account, url).as_deref() {
        Some("_mohansolo") => "Varun Mohan (@_mohansolo)".into(),
        Some("thsottiaux") => "Tibo (@thsottiaux)".into(),
        Some("ClaudeDevs") => "Claude (@ClaudeDevs)".into(),
        Some("bcherny") => "Boris Cherny (@bcherny)".into(),
        Some("OfficialLoganK") => "Logan Kilpatrick (@OfficialLoganK)".into(),
        Some(h) => format!("{} (@{h})", provider.display_name()),
        None => match provider {
            ProviderKind::Claude => "Claude (@ClaudeDevs)",
            ProviderKind::Antigravity => "Varun Mohan (@_mohansolo)",
            ProviderKind::Codex => "Tibo (@thsottiaux)",
        }.into(),
    }
}

pub fn parse_multi_provider_reset_ledger(v: &Value) -> Vec<NewsFeedItem> {
    let mut out = Vec::new();
    for (key, prov) in [("claude", ProviderKind::Claude), ("gemini", ProviderKind::Antigravity), ("codex", ProviderKind::Codex)] {
        let Some(events) = v.pointer(&format!("/providers/{key}/events")).and_then(Value::as_array) else { continue };
        for ev in events.iter().rev().take(5) {
            let note = sget(ev, "note").unwrap_or("").trim();
            if note.is_empty() { continue; }
            let is_reset = sget(ev, "kind").unwrap_or("reset").eq_ignore_ascii_case("reset");
            let (url, account, lower) = (sget(ev, "url").map(str::to_owned), sget(ev, "account"), note.to_ascii_lowercase());
            if key == "gemini"
                && !extract_x_handle(account, url.as_deref()).unwrap_or_default().eq_ignore_ascii_case("_mohansolo")
                && !["antigravity", "agy", "gemini"].iter().any(|k| lower.contains(k))
            {
                continue;
            }
            out.push(NewsFeedItem {
                id: format!("claudereset-{key}-{}", sget(ev, "id").unwrap_or_default()),
                source: "claude-resets.com".into(), provider: Some(prov),
                author: format_ledger_author(prov, account, url.as_deref()),
                title: truncate_chars(note, 78), text: note.to_owned(), url,
                published_at: sget(ev, "date").map(str::to_owned),
                kind: if is_reset { "official" } else { "policy" }.into(),
                is_reset_signal: is_reset || lower.contains("reset"),
            });
        }
    }
    out
}

pub fn extract_codex_official_signal(forecast: &CodexResetForecast, now: DateTime<Utc>) -> Option<UpcomingGlobalReset> {
    let v: Value = serde_json::from_str(forecast.official_signal.as_deref()?).ok()?;
    let summary = sget(&v, "summary").map(str::trim).filter(|s| !s.is_empty())?.to_owned();
    let score = v.pointer("/score/value").and_then(Value::as_i64).unwrap_or(80);
    if score < 55 { return None; }
    let rfc = |s: Option<&str>| s.and_then(|x| DateTime::parse_from_rfc3339(x).ok()).map(|d| d.with_timezone(&Utc));
    let announced_at = rfc(sget(&v, "at"));
    let target_at = rfc(sptr(&v, "/window/target_at")).or_else(|| announced_at.and_then(|a| parse_announced_reset_time(&summary, a)));
    let active_until = rfc(sptr(&v, "/window/end_at")).or_else(|| target_at.map(|t| t + Duration::hours(1)))?;
    (active_until > now).then(|| UpcomingGlobalReset {
        id: sget(&v, "alert_event_id").or_else(|| sget(&v, "tweet_id")).unwrap_or("codex-official-signal").to_owned(),
        provider: ProviderKind::Codex, author: "Tibo (@thsottiaux)".into(), summary,
        url: sget(&v, "url").map(str::to_owned), target_at, end_at: Some(active_until), announced_at, confidence: score,
        signal_type: sget(&v, "signal_type").or_else(|| sptr(&v, "/score/band")).unwrap_or("dated_commitment").to_owned(),
    })
}

fn has_future_reset_cue(lower: &str) -> bool {
    ["tomorrow", "tonight", "will reset", "upcoming", "around "].iter().any(|k| lower.contains(k))
        || (!lower.contains("yesterday") && (lower.trim_start().starts_with("reset at ") || lower.contains("global reset at ")))
        || lower.contains("next reset at ")
        || (lower.contains("in ") && (lower.contains("hour") || lower.contains("hr")))
}

/// What a text says outright, with or without a clock time: `Some(true)` the reset is done, `Some(false)` it is still to come.
fn stated_reset(lower: &str) -> Option<bool> {
    // A voucher names its end date, not the time of a reset.
    if lower.contains("banked") || lower.contains("usable until") { return None; }
    let words: Vec<_> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut stated = None;
    for rest in (0..words.len()).map(|i| &words[i..]) {
        match rest {
            ["has" | "have", "been", "reset", ..] | ["was" | "were" | "just", "reset", ..] | ["we", "ve", "reset", ..]
            | ["reset", "is", "done" | "live", ..] | ["reset", "done", ..] | ["is", "online", ..] | ["resetting", "now", ..] => return Some(true),
            ["tomorrow" | "tonight" | "scheduled" | "upcoming", ..] | ["later", "today", ..] | ["next", "week", ..]
            | ["will" | "ll", "reset", ..] | ["will" | "ll", "be", "reset", ..] | ["going", "to", "reset", ..] => stated = Some(false),
            ["in", after @ ..] => {
                let unit = match after {
                    ["a", "couple", "of", unit, ..] | ["a", "few", unit, ..] | ["a" | "an", unit, ..] => *unit,
                    // Also "30min" and "1-2 hours".
                    [n, ..] if n.starts_with(|c: char| c.is_ascii_digit()) =>
                        after.iter().map(|w| w.trim_start_matches(|c: char| c.is_ascii_digit())).find(|w| !w.is_empty()).unwrap_or_default(),
                    _ => "",
                };
                if matches!(unit, "min" | "mins" | "minute" | "minutes" | "hr" | "hrs" | "hour" | "hours") { stated = Some(false); }
            }
            _ => {}
        }
    }
    stated
}

pub fn is_immediate_official_reset(item: &NewsFeedItem) -> bool {
    if item.provider.is_none() || !item.is_reset_signal || item.kind != "official" || !OFFICIAL_SOURCES.contains(&item.source.as_str()) {
        return false;
    }
    let lower = item.text.to_ascii_lowercase();
    lower.contains("reset")
        && stated_reset(&lower).unwrap_or_else(|| !(has_future_reset_cue(&lower)
            && item.published_at.as_deref().and_then(parse_feed_timestamp)
                .is_some_and(|a| parse_announced_reset_time(&item.text, a).is_some())))
}

pub fn extract_upcoming_reset_from_feed_item(item: &NewsFeedItem, provider: ProviderKind, now: DateTime<Utc>) -> Option<UpcomingGlobalReset> {
    let lower = item.text.to_ascii_lowercase();
    if !lower.contains("reset") || lower.contains("banked") || lower.contains("usable until") {
        return None;
    }
    let announced_at = item.published_at.as_deref().and_then(parse_feed_timestamp)?;
    if (now - announced_at).num_hours() > 48 { return None; }
    let target_at = match stated_reset(&lower) {
        // A completed reset may be followed by a separate announcement.
        Some(true) => lower.split(['.', '!', '?', '\n'])
            .filter(|s| s.contains("reset") || s.contains("next one"))
            .find_map(|s| {
                // The next reset can follow the completed one in the same sentence.
                let s = if let Some(i) = s.find("next reset").or_else(|| s.find("next one"))
                    && stated_reset(&s[..i]) == Some(true) { &s[i..] } else { s };
                match stated_reset(s) {
                    Some(true) => None,
                    None if !has_future_reset_cue(s) => None,
                    _ => parse_announced_reset_time(s, announced_at),
                }
            })?,
        None if !has_future_reset_cue(&lower) => return None,
        _ => parse_announced_reset_time(&lower, announced_at)?,
    };
    let end_at = target_at + Duration::hours(1);
    (end_at > now).then(|| UpcomingGlobalReset {
        id: format!("feed-reset-{}", item.id), provider, author: item.author.clone(),
        summary: item.title.clone(), url: item.url.clone(), target_at: Some(target_at),
        end_at: Some(end_at), announced_at: Some(announced_at), confidence: 85, signal_type: "announced".into(),
    })
}

#[derive(Clone, Copy)]
enum ParsedTz { Fixed(i32), UsDst(i32) }

const TZ_MAP: &[(&str, ParsedTz)] = &[
    ("pst", ParsedTz::Fixed(-8 * 3600)), ("pdt", ParsedTz::Fixed(-7 * 3600)), ("pt", ParsedTz::UsDst(-8)),
    ("mst", ParsedTz::Fixed(-7 * 3600)), ("mdt", ParsedTz::Fixed(-6 * 3600)), ("mt", ParsedTz::UsDst(-7)),
    ("cst", ParsedTz::Fixed(-6 * 3600)), ("cdt", ParsedTz::Fixed(-5 * 3600)), ("ct", ParsedTz::UsDst(-6)),
    ("est", ParsedTz::Fixed(-5 * 3600)), ("edt", ParsedTz::Fixed(-4 * 3600)), ("et", ParsedTz::UsDst(-5)),
    ("utc", ParsedTz::Fixed(0)), ("gmt", ParsedTz::Fixed(0)), ("cet", ParsedTz::Fixed(3600)),
    ("cest", ParsedTz::Fixed(2 * 3600)), ("kst", ParsedTz::Fixed(9 * 3600)), ("jst", ParsedTz::Fixed(9 * 3600)),
];

pub fn parse_announced_reset_time(text: &str, announced_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let lower = text.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | '(' | ')')).filter(|s| !s.is_empty()).collect();
    for w in tokens.windows(3) {
        if w[0] == "in" && (w[2].starts_with("hour") || w[2].starts_with("hr"))
            && let Ok(hrs) = w[1].parse::<i64>() && (1..=72).contains(&hrs)
        {
            return Some(announced_at + Duration::hours(hrs));
        }
    }
    let (mut parsed_tz, mut parsed_hm) = (None, None);
    for (i, &tok) in tokens.iter().enumerate() {
        if let Some(&(_, tz)) = TZ_MAP.iter().find(|&&(k, _)| k == tok) {
            parsed_tz = Some(tz);
            if i >= 1 && let Some(hm) = parse_clock_token(tokens[i - 1]) { parsed_hm = Some(hm); break; }
            if i >= 2 && matches!(tokens[i - 1], "am" | "pm") && let Some(hm) = parse_clock_token(&format!("{}{}", tokens[i - 2], tokens[i - 1])) {
                parsed_hm = Some(hm);
                break;
            }
        }
    }
    if parsed_hm.is_none() && (tokens.contains(&"eod") || lower.contains("end of day")) {
        parsed_hm = Some((23, 59));
        parsed_tz.get_or_insert(ParsedTz::UsDst(-8));
    }
    let ((hour, min), tz) = (parsed_hm?, parsed_tz.unwrap_or(ParsedTz::UsDst(-8)));
    let ann_off = match tz { ParsedTz::Fixed(s) => s, ParsedTz::UsDst(h) => us_offset_secs_at_utc(announced_at, h) };
    let mut target_date = announced_at.with_timezone(&FixedOffset::east_opt(ann_off)?).date_naive();
    if lower.contains("tomorrow") { target_date += Duration::days(1); }
    let build = |date: NaiveDate| -> Option<DateTime<Utc>> {
        let off = match tz { ParsedTz::Fixed(s) => s, ParsedTz::UsDst(h) => us_offset_secs_for_local(date, hour, h) };
        FixedOffset::east_opt(off)?.from_local_datetime(&date.and_time(NaiveTime::from_hms_opt(hour, min, 0)?)).single().map(|d| d.with_timezone(&Utc))
    };
    let mut cand = build(target_date)?;
    if !lower.contains("tomorrow") && cand < announced_at - Duration::hours(1) {
        cand = build(target_date + Duration::days(1))?;
    }
    Some(cand)
}

fn nth_sunday(year: i32, month: u32, n: u32) -> Option<NaiveDate> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    NaiveDate::from_ymd_opt(year, month, 1 + (7 - first.weekday().num_days_from_sunday()) % 7 + (n - 1) * 7)
}

fn us_offset_secs_at_utc(dt: DateTime<Utc>, std_hrs: i32) -> i32 {
    let dst = match (nth_sunday(dt.year(), 3, 2), nth_sunday(dt.year(), 11, 1)) {
        (Some(sp), Some(fl)) => {
            let utc = |d: NaiveDate, h| DateTime::<Utc>::from_naive_utc_and_offset(d.and_hms_opt(h, 0, 0).unwrap(), Utc) - Duration::hours(std_hrs as i64);
            dt >= utc(sp, 2) && dt < utc(fl, 1)
        }
        _ => false,
    };
    (std_hrs + i32::from(dst)) * 3600
}

fn us_offset_secs_for_local(date: NaiveDate, local_hour: u32, std_hrs: i32) -> i32 {
    let dst = match (nth_sunday(date.year(), 3, 2), nth_sunday(date.year(), 11, 1)) {
        (Some(sp), Some(fl)) => (date > sp && date < fl) || (date == sp && local_hour >= 2) || (date == fl && local_hour < 2),
        _ => false,
    };
    (std_hrs + i32::from(dst)) * 3600
}

fn parse_clock_token(tok: &str) -> Option<(u32, u32)> {
    let (body, pm) = if let Some(b) = tok.strip_suffix("pm") { (b, Some(true)) }
        else if let Some(b) = tok.strip_suffix("am") { (b, Some(false)) }
        else if tok.contains(':') { (tok, None) } else { return None };
    let (hs, ms) = body.split_once(':').unwrap_or((body, "0"));
    let (mut h, m): (u32, u32) = (hs.parse().ok()?, ms.parse().ok()?);
    if m > 59 { return None; }
    match pm {
        Some(is_pm) => {
            if h == 0 || h > 12 { return None; }
            if is_pm && h != 12 { h += 12; } else if !is_pm && h == 12 { h = 0; }
        }
        None if h > 23 => return None,
        None => {}
    }
    Some((h, m))
}

fn parse_reddit_signals(v: &Value, sub: &str, provider: ProviderKind) -> Vec<NewsFeedItem> {
    const KW: &[&str] = &["reset", "quota", "limit", "2x", "bonus", "banked", "free reset", "refresh", "rate limit", "usage"];
    let Some(children) = v.pointer("/data/children").and_then(Value::as_array) else { return vec![] };
    let mut out = Vec::new();
    for d in children.iter().filter_map(|c| c.get("data")) {
        let title = sget(d, "title").unwrap_or("").trim();
        if title.is_empty() { continue; }
        let selftext = sget(d, "selftext").unwrap_or("").trim();
        let combined = format!("{} {}", title.to_lowercase(), selftext.to_lowercase());
        if !KW.iter().any(|k| combined.contains(k)) { continue; }
        let text = if selftext.is_empty() { title.to_owned() } else { format!("{title}\n{}", selftext.chars().take(160).collect::<String>()) };
        out.push(NewsFeedItem {
            id: format!("reddit-{sub}-{}", sget(d, "id").unwrap_or_default()),
            source: format!("r/{sub}"), provider: Some(provider), author: format!("r/{sub}"),
            title: title.to_owned(), text,
            url: sget(d, "permalink").map(|p| format!("https://www.reddit.com{p}")),
            published_at: d.get("created_utc").and_then(Value::as_f64).and_then(|t| DateTime::from_timestamp(t as i64, 0)).map(|dt| dt.to_rfc3339()),
            kind: "community".into(),
            is_reset_signal: ["reset", "2x", "bonus", "banked"].iter().any(|k| combined.contains(k)),
        });
        if out.len() >= 4 { break; }
    }
    out
}

fn parse_codex_forecast(v: &Value) -> CodexResetForecast {
    CodexResetForecast {
        updated_at: sget(v, "updated_at").map(str::to_owned),
        prob_24h: v.pointer("/probabilities/rounded_24h").and_then(Value::as_i64),
        prob_48h: v.pointer("/probabilities/rounded_48h").and_then(Value::as_i64),
        last_reset_at: sget(v, "last_reset_at").map(str::to_owned),
        age_days: v.get("age_days").and_then(Value::as_f64),
        recent_median_days: v.pointer("/cadence/recent_median_days").and_then(Value::as_f64),
        accelerating: v.pointer("/cadence/accelerating").and_then(Value::as_bool),
        state: sptr(v, "/context/state").map(str::to_owned),
        time_window_label: sptr(v, "/time_window/label").map(|l| format!("{l} UTC")),
        context_summary: sptr(v, "/context_copy/ko").or_else(|| sptr(v, "/context_copy/en")).map(str::to_owned),
        official_signal: v.get("official_signal").and_then(|s| match s {
            Value::Null => None, Value::String(t) => Some(t.clone()), other => Some(other.to_string()),
        }),
    }
}

fn parse_codex_feed(v: &Value) -> Vec<NewsFeedItem> {
    let (author, handle) = (sptr(v, "/profile/name").unwrap_or("Tibo (OpenAI Codex)"), sptr(v, "/profile/handle").unwrap_or("thsottiaux"));
    let Some(tweets) = v.get("tweets").and_then(Value::as_array) else { return vec![] };
    tweets.iter().take(10).filter_map(|t| {
        let text = sget(t, "text").unwrap_or_default();
        if text.is_empty() { return None; }
        let lower = text.to_lowercase();
        let confirmed = t.get("explicit_reset_claim").and_then(Value::as_bool).unwrap_or(false)
            || ["reset is done", "reset is live", "banked reset is online"].iter().any(|k| lower.contains(k))
            || (lower.contains("resetting") && lower.contains("quota"));
        let is_reset_signal = confirmed || sget(t, "tibo_lane").unwrap_or_default().contains("reset")
            || ["reset", "2x", "bonus", "limit"].iter().any(|k| lower.contains(k));
        Some(NewsFeedItem {
            id: sget(t, "id").unwrap_or_default().to_owned(), source: "codex-reset.com".into(),
            provider: Some(ProviderKind::Codex), author: format!("{author} (@{handle})"),
            title: truncate_chars(text.lines().next().unwrap_or(text), 72), text: text.to_owned(),
            url: sget(t, "url").map(str::to_owned), published_at: sget(t, "at").map(str::to_owned),
            kind: if confirmed { "official" } else { sget(t, "kind").unwrap_or("update") }.into(),
            is_reset_signal,
        })
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn dt(s: &str) -> DateTime<Utc> { DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc) }
    fn fi(id: &str, src: &str, prov: ProviderKind, text: &str, at: &str, kind: &str) -> NewsFeedItem {
        NewsFeedItem {
            id: id.into(), source: src.into(), provider: Some(prov), author: "A".into(),
            title: text.into(), text: text.into(), url: None, published_at: Some(at.into()),
            kind: kind.into(), is_reset_signal: true,
        }
    }

    #[test]
    fn future_resets_without_times_are_news_only_and_done_or_banked_resets_still_notify() {
        let at = "2026-12-01T06:19:52Z";
        let item = |text: &str| fi("r", "geminireset.app", ProviderKind::Antigravity, text, at, "official");
        for text in [
            "We will reset Gemini quota tomorrow.", "Tomorrow we reset again for everyone!",
            "Resetting limits in an hour", "Reset is scheduled for later today", "Reset tonight",
            "Reset later today", "Reset next week", "We will reset", "Limits will be reset",
            "Going to reset limits", "Upcoming reset", "Reset in a minute", "Reset in a few mins",
            "Reset in a couple of hours", "Reset in 10 min", "Reset in 30 minutes", "Reset in 30min", "Resetting in 1-2 hours",
            "We'll reset limits once the fix is out",
        ] {
            let signal = item(text);
            assert!(!is_immediate_official_reset(&signal), "{text}");
            assert!(extract_upcoming_reset_from_feed_item(&signal, ProviderKind::Antigravity, dt(at)).is_none(), "{text}");
        }
        for text in [
            "We just reset limits, thanks for the patience over the last hours",
            "Reset is done. The next one is scheduled for tomorrow.",
            "Everyone gets a banked reset, usable until tomorrow", "Reset in a Gemini session",
            "Reset around launch", "Reset in the last hour", "Unscheduled reset",
        ] { assert!(is_immediate_official_reset(&item(text)), "{text}"); }
        for done in ["has been reset", "have been reset", "was reset", "were reset", "just reset", "we've reset", "reset is done", "reset done", "reset is live", "is online", "resetting now"] {
            assert!(is_immediate_official_reset(&item(&format!("Next reset tomorrow. {done}."))), "{done}");
        }
        for text in ["Reset around 4pm PT", "Reset in the next hour at 4pm PT", "Banked reset, usable until tomorrow at 4pm PT", "Reset in 2 hrs"] {
            assert!(!is_immediate_official_reset(&item(text)), "{text}");
        }
        for text in ["Reset is done. The next one is scheduled for tomorrow at 4pm PST.", "Limits will be reset at 4pm PST tomorrow"] {
            let upcoming = extract_upcoming_reset_from_feed_item(&item(text), ProviderKind::Antigravity, dt(at)).unwrap();
            assert_eq!(upcoming.target_at.unwrap().to_rfc3339(), "2026-12-02T00:00:00+00:00", "{text}");
        }
    }

    #[test]
    fn a_clock_time_on_a_completed_reset_is_not_the_next_reset() {
        let at = "2026-12-01T06:19:52Z";
        let item = |text: &str| fi("r", "geminireset.app", ProviderKind::Antigravity, text, at, "official");
        let upcoming = |text| extract_upcoming_reset_from_feed_item(&item(text), ProviderKind::Antigravity, dt(at));
        for text in [
            "Limits have been reset around 4pm PT.", "Reset is done around 4pm PT.", "We've reset limits at 4pm PT.",
            "Limits were reset. We'll post details tomorrow at 7pm PT.", "Reset in a Gemini session. Details at 4pm PT.",
            "Yesterday's global reset at 4pm PT was the last one this week.", "Reset at 4pm PT yesterday.",
        ] {
            assert!(is_immediate_official_reset(&item(text)));
            assert!(upcoming(text).is_none(), "{text}");
        }
        let next = "Global reset at 4pm PT";
        assert!(!is_immediate_official_reset(&item(next)));
        assert_eq!(upcoming(next).unwrap().target_at, Some(dt("2026-12-02T00:00:00Z")));
        for both in [
            "Limits were reset around 4pm PT. The next one is scheduled for tomorrow at 7pm PT.",
            "Limits were reset, and the next one is scheduled for tomorrow at 7pm PT.",
            "Reset is done, next reset tomorrow at 7pm PT.",
        ] {
            assert_eq!(upcoming(both).unwrap().target_at, Some(dt("2026-12-02T03:00:00Z")), "{both}");
        }
    }

    #[test]
    fn parses_announced_reset_times_dst_and_upcoming_vs_immediate() {
        for (ann, txt, exp) in [
            ("2026-12-01T06:13:50Z", "Global reset tomorrow around 4pm PST. We're so back", "2026-12-02T00:00:00+00:00"),
            ("2026-03-05T18:00:00Z", "Global reset today around 4pm PT", "2026-03-06T00:00:00+00:00"),
            ("2026-03-08T06:00:00Z", "Global reset tomorrow around 4pm PT", "2026-03-08T23:00:00+00:00"),
            ("2026-03-15T18:00:00Z", "Global reset around 4pm PT", "2026-03-15T23:00:00+00:00"),
            ("2024-11-02T18:00:00Z", "Global reset around 4pm PT", "2024-11-02T23:00:00+00:00"),
            ("2026-11-01T18:00:00Z", "Global reset around 4pm PT", "2026-11-02T00:00:00+00:00"),
            ("2026-03-15T18:00:00Z", "Global reset around 4pm ET", "2026-03-15T20:00:00+00:00"),
        ] {
            assert_eq!(parse_announced_reset_time(txt, dt(ann)).unwrap().to_rfc3339(), exp);
        }
        let now = dt("2026-12-01T13:45:00Z");
        let past = fi("p", "geminireset.app", ProviderKind::Antigravity, "Resetting Gemini quota on AGY for all users.", "2026-12-01T06:19:52Z", "official");
        assert!(extract_upcoming_reset_from_feed_item(&past, ProviderKind::Antigravity, now).is_none());
        let fut = fi("f", "geminireset.app", ProviderKind::Antigravity, "Global reset tomorrow around 4pm PST!", "2026-12-01T06:19:52Z", "official");
        let sig = extract_upcoming_reset_from_feed_item(&fut, ProviderKind::Antigravity, now).unwrap();
        assert_eq!((sig.provider, sig.target_at.unwrap().to_rfc3339()), (ProviderKind::Antigravity, "2026-12-02T00:00:00+00:00".into()));
        let eod = fi("2127987172976529572", "codex-reset.com", ProviderKind::Codex, "Tomorrow, we reset again. Will just say that it will be by EOD.", "2026-12-02T04:44:12Z", "official");
        assert_eq!(extract_upcoming_reset_from_feed_item(&eod, ProviderKind::Codex, dt("2026-12-02T05:00:00Z")).unwrap().target_at.unwrap().to_rfc3339(), "2026-12-03T07:59:00+00:00");
        assert!(!is_immediate_official_reset(&eod));
    }

    #[test]
    fn multi_provider_ledger_ingests_antigravity_and_dedups_with_geminireset() {
        let ledger = serde_json::json!({"providers": {
            "claude": { "events": [
                { "id": "policy-1", "date": "2026-12-04T00:00:00Z", "kind": "policy", "note": "Usage policy clarification", "url": "https://x.com/ClaudeDevs/status/2129000000000000001" },
                { "id": "2120275296637321476", "date": "2026-11-10T21:59:58Z", "kind": "reset", "note": "One free full reset", "url": "https://x.com/ClaudeDevs/status/2120275296637321476" }
            ]},
            "gemini": { "events": [
                { "id": "2127648858826223888", "date": "2026-12-01T06:19:52Z", "kind": "reset", "url": "https://x.com/_mohansolo/status/2127648858826223888", "note": "Resetting Gemini quota on AGY" },
                { "id": "2129336314948681895", "date": "2026-12-05T22:05:13Z", "kind": "reset", "url": "https://x.com/_mohansolo/status/2129336314948681895", "note": "Antigravity 5M WAU! Resetting Gemini quota for everyone!" }
            ]},
            "codex": { "events": [
                { "id": "2128395632465576043", "date": "2026-12-03T07:47:17Z", "kind": "reset", "url": "https://x.com/thsottiaux/status/2128395632465576043", "note": "My dot just confirmed that the reset is done" }
            ]}
        }});
        let mut c1 = fi("2128395632465576043", "codex-reset.com", ProviderKind::Codex, "My dot just confirmed that the reset is done", "2026-12-03T07:47:17.000Z", "other");
        c1.url = Some("https://x.com/thsottiaux/status/2128395632465576043".into());
        let mut g1 = fi("geminireset-2127648858826223888", "geminireset.app", ProviderKind::Antigravity, "Resetting Gemini quota on AGY.", "2026-12-01T06:19:52.000Z", "official");
        g1.url = Some("https://x.com/_mohansolo/status/2127648858826223888".into());
        let mut items = vec![c1, g1];
        items.extend(parse_multi_provider_reset_ledger(&ledger));
        dedup_and_merge_feed_items(&mut items);

        let by_sid = |sid: &str| items.iter().filter(|i| canonical_status_id(i.url.as_deref(), &i.id).as_deref() == Some(sid)).collect::<Vec<_>>();
        assert_eq!(by_sid("2127648858826223888").len(), 1);
        let codex = by_sid("2128395632465576043")[0];
        assert!(codex.kind == "official" && is_immediate_official_reset(codex));
        let dec5 = by_sid("2129336314948681895")[0];
        assert_eq!((dec5.provider, dec5.author.as_str(), dec5.kind.as_str()), (Some(ProviderKind::Antigravity), "Varun Mohan (@_mohansolo)", "official"));
        assert!(dec5.is_reset_signal && is_immediate_official_reset(dec5));
        let pol = items.iter().find(|i| i.id.contains("policy-1")).unwrap();
        assert!(pol.kind == "policy" && !is_immediate_official_reset(pol));
    }

    #[tokio::test]
    async fn cached_json_uses_ttl_and_etag_304() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (addr, hits) = (listener.local_addr().unwrap(), Arc::new(AtomicUsize::new(0)));
        let hits_srv = hits.clone();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let resp = if String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase().contains("if-none-match: \"v1\"") {
                    "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}"
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let (client, url) = (Client::new(), format!("http://{addr}/feed"));
        let v1 = fetch_json_cached(&client, &url, USER_AGENT, 5, StdDuration::from_secs(60)).await.unwrap();
        assert_eq!(fetch_json_cached(&client, &url, USER_AGENT, 5, StdDuration::from_secs(60)).await.unwrap(), v1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(fetch_json_cached(&client, &url, USER_AGENT, 5, StdDuration::ZERO).await.unwrap(), v1);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }
}
