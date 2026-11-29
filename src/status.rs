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
        .timeout(std::time::Duration::from_secs(4))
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

/// Polls OpenAI and Anthropic official Statuspage APIs in parallel (4s timeout).
pub async fn fetch_service_statuses(client: &Client) -> Vec<ServiceStatusItem> {
    let (openai, anthropic) = tokio::join!(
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
    );
    vec![openai, anthropic]
}
