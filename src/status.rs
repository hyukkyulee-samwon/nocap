use crate::models::{ProviderKind, ServiceStatusItem};
use chrono::Utc;
use reqwest::Client;
use serde_json::Value;

async fn fetch_statuspage(
    client: &Client,
    provider: ProviderKind,
    name: &str,
    api_url: &str,
    page_url: &str,
) -> ServiceStatusItem {
    let resp = client
        .get(api_url)
        .timeout(std::time::Duration::from_secs(7))
        .header("Accept", "application/json")
        .send()
        .await;

    let Ok(r) = resp else {
        return ServiceStatusItem {
            provider,
            name: name.to_owned(),
            indicator: "unknown".into(),
            description: "Unable to reach status page".into(),
            url: page_url.to_owned(),
            updated_at: Utc::now(),
        };
    };
    let Ok(v) = r.json::<Value>().await else {
        return ServiceStatusItem {
            provider,
            name: name.to_owned(),
            indicator: "unknown".into(),
            description: "Status response parse error".into(),
            url: page_url.to_owned(),
            updated_at: Utc::now(),
        };
    };

    let indicator = v
        .pointer("/status/indicator")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let description = v
        .pointer("/status/description")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_owned();

    ServiceStatusItem {
        provider,
        name: name.to_owned(),
        indicator,
        description,
        url: page_url.to_owned(),
        updated_at: Utc::now(),
    }
}

async fn fetch_google_gemini_status(client: &Client) -> ServiceStatusItem {
    let page_url = "https://status.cloud.google.com";
    let resp = client
        .get("https://status.cloud.google.com/incidents.json")
        .timeout(std::time::Duration::from_secs(7))
        .header("Accept", "application/json")
        .send()
        .await;

    let Ok(r) = resp else {
        return ServiceStatusItem {
            provider: ProviderKind::Antigravity,
            name: "Google / Gemini".into(),
            indicator: "unknown".into(),
            description: "Unable to reach Google Cloud status".into(),
            url: page_url.into(),
            updated_at: Utc::now(),
        };
    };

    let Ok(arr) = r.json::<Vec<Value>>().await else {
        return ServiceStatusItem {
            provider: ProviderKind::Antigravity,
            name: "Google / Gemini".into(),
            indicator: "unknown".into(),
            description: "Status response parse error".into(),
            url: page_url.into(),
            updated_at: Utc::now(),
        };
    };

    // Find active (non-ended) incidents affecting Gemini / Vertex AI / Generative AI
    for inc in arr.iter().take(40) {
        let ended = inc
            .get("end")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if ended {
            continue;
        }
        let service = inc
            .get("service_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let desc = inc
            .get("external_desc")
            .and_then(Value::as_str)
            .unwrap_or("");
        let desc_low = desc.to_ascii_lowercase();
        if service.contains("gemini")
            || service.contains("vertex")
            || service.contains("generative")
            || desc_low.contains("gemini")
            || desc_low.contains("vertex ai")
        {
            let sev = inc
                .get("severity")
                .and_then(Value::as_str)
                .unwrap_or("medium")
                .to_ascii_lowercase();
            let indicator = match sev.as_str() {
                "high" | "critical" => "major",
                _ => "minor",
            };
            let uri = inc
                .get("uri")
                .and_then(Value::as_str)
                .map(|u| format!("{page_url}/{u}"))
                .unwrap_or_else(|| page_url.into());
            let clean_desc = if desc.trim().is_empty() {
                "Active Gemini / Vertex AI incident".to_owned()
            } else {
                desc.lines().next().unwrap_or(desc).trim().to_owned()
            };
            return ServiceStatusItem {
                provider: ProviderKind::Antigravity,
                name: "Google / Gemini".into(),
                indicator: indicator.into(),
                description: clean_desc,
                url: uri,
                updated_at: Utc::now(),
            };
        }
    }

    ServiceStatusItem {
        provider: ProviderKind::Antigravity,
        name: "Google / Gemini".into(),
        indicator: "none".into(),
        description: "All Systems Operational".into(),
        url: page_url.into(),
        updated_at: Utc::now(),
    }
}

/// Polls OpenAI, Anthropic, and Google Cloud (Gemini/Vertex) official status APIs in parallel.
pub async fn fetch_service_statuses(client: &Client) -> Vec<ServiceStatusItem> {
    let (openai, anthropic, google) = tokio::join!(
        fetch_statuspage(
            client,
            ProviderKind::Codex,
            "OpenAI / Codex",
            "https://status.openai.com/api/v2/status.json",
            "https://status.openai.com",
        ),
        fetch_statuspage(
            client,
            ProviderKind::Claude,
            "Anthropic / Claude",
            "https://status.anthropic.com/api/v2/status.json",
            "https://status.anthropic.com",
        ),
        fetch_google_gemini_status(client),
    );
    vec![openai, anthropic, google]
}
