use crate::models::{CodexResetForecast, NewsFeedItem, NewsSnapshot, ProviderKind};
use chrono::Utc;
use reqwest::Client;
use serde_json::Value;

const USER_AGENT: &str = "nocap/1.0 (local-personal-dashboard; attribution: codex-reset.com)";

pub async fn fetch_news(client: &Client) -> NewsSnapshot {
    let now = Utc::now();
    let mut snapshot = NewsSnapshot {
        fetched_at: Some(now),
        codex_forecast: None,
        feed_items: Vec::new(),
        fetch_error: None,
    };

    let (forecast_res, feed_res, agy_reddit, claude_reddit) = tokio::join!(
        fetch_codex_forecast(client),
        fetch_codex_feed(client),
        fetch_reddit_signals(client, "google_antigravity", ProviderKind::Antigravity),
        fetch_reddit_signals(client, "ClaudeAI", ProviderKind::Claude),
    );

    let mut errors = Vec::new();

    match forecast_res {
        Ok(forecast) => snapshot.codex_forecast = Some(forecast),
        Err(e) => errors.push(format!("codex-reset forecast: {e}")),
    }

    match feed_res {
        Ok(items) => snapshot.feed_items.extend(items),
        Err(e) => errors.push(format!("codex-reset feed: {e}")),
    }

    if let Ok(items) = agy_reddit {
        snapshot.feed_items.extend(items);
    }
    if let Ok(items) = claude_reddit {
        snapshot.feed_items.extend(items);
    }

    // Sort combined feed newest-first by RFC3339 timestamp string
    snapshot
        .feed_items
        .sort_by(|a, b| b.published_at.cmp(&a.published_at));

    if !errors.is_empty() && snapshot.codex_forecast.is_none() && snapshot.feed_items.is_empty() {
        snapshot.fetch_error = Some(errors.join("; "));
    }

    snapshot
}

async fn fetch_reddit_signals(
    client: &Client,
    subreddit: &str,
    provider: ProviderKind,
) -> Result<Vec<NewsFeedItem>, String> {
    let url = format!("https://www.reddit.com/r/{subreddit}/new.json?limit=25");
    let resp = client
        .get(&url)
        .header("User-Agent", "TokenRadar/1.0 (macos; personal quota monitor)")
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
        let kind = t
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
        let is_reset_signal = explicit_reset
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
