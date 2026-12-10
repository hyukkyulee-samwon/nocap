use crate::models::{ProviderKind, ServiceStatusItem};
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(7);
const GCP_PAGE: &str = "https://status.cloud.google.com";

#[derive(Deserialize)] struct StatusPageResp { status: Option<StatusPageInner> }
#[derive(Deserialize, Default)] struct StatusPageInner { indicator: Option<String>, description: Option<String> }
#[derive(Deserialize, Default)]
#[serde(default)]
struct GcpIncident { end: Option<String>, service_name: Option<String>, external_desc: Option<String>, severity: Option<String>, uri: Option<String> }

fn item(provider: ProviderKind, name: &str, indicator: &str, desc: impl Into<String>, url: impl Into<String>) -> ServiceStatusItem {
    ServiceStatusItem { provider, name: name.to_owned(), indicator: indicator.to_owned(), description: desc.into(), url: url.into(), updated_at: Utc::now() }
}

async fn fetch_statuspage(client: &Client, provider: ProviderKind, name: &str, api: &str, page: &str) -> ServiceStatusItem {
    let Ok(r) = client.get(api).timeout(TIMEOUT).header("Accept", "application/json").send().await else {
        return item(provider, name, "unknown", "Unable to reach status page", page);
    };
    let Ok(v) = r.json::<StatusPageResp>().await else {
        return item(provider, name, "unknown", "Status response parse error", page);
    };
    let s = v.status.unwrap_or_default();
    item(provider, name, s.indicator.as_deref().unwrap_or("unknown"), s.description.unwrap_or_else(|| "Unknown".into()), page)
}

fn resolve_gcp_gemini_status(incidents: Vec<GcpIncident>) -> ServiceStatusItem {
    incidents.into_iter()
        .filter(|i| !i.end.as_deref().is_some_and(|s| !s.trim().is_empty()))
        .find_map(|i| {
            let svc = i.service_name.as_deref().unwrap_or("").to_ascii_lowercase();
            let desc = i.external_desc.as_deref().unwrap_or("");
            let dl = desc.to_ascii_lowercase();
            if !(["gemini", "vertex", "generative"].iter().any(|k| svc.contains(k)) || dl.contains("gemini") || dl.contains("vertex ai")) {
                return None;
            }
            let ind = match i.severity.as_deref().unwrap_or("medium").to_ascii_lowercase().as_str() { "high" | "critical" => "major", _ => "minor" };
            let url = i.uri.as_deref().map(|u| format!("{GCP_PAGE}/{u}")).unwrap_or_else(|| GCP_PAGE.into());
            let clean = desc.lines().next().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Active Gemini / Vertex AI incident");
            Some(item(ProviderKind::Antigravity, "Google / Gemini", ind, clean, url))
        })
        .unwrap_or_else(|| item(ProviderKind::Antigravity, "Google / Gemini", "none", "All Systems Operational", GCP_PAGE))
}

async fn fetch_google_gemini_status(client: &Client) -> ServiceStatusItem {
    static CACHE: OnceLock<Mutex<Option<(String, ServiceStatusItem)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let etag = cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(t, _)| t.clone());
    let mut req = client.get("https://status.cloud.google.com/incidents.json").timeout(TIMEOUT).header("Accept", "application/json");
    if let Some(ref t) = etag { req = req.header("If-None-Match", t); }
    let Ok(r) = req.send().await else {
        return item(ProviderKind::Antigravity, "Google / Gemini", "unknown", "Unable to reach Google Cloud status", GCP_PAGE);
    };
    if r.status() == reqwest::StatusCode::NOT_MODIFIED {
        if let Some((_, cached)) = cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let mut out = cached.clone();
            out.updated_at = Utc::now();
            return out;
        }
    }
    let new_etag = r.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let Ok(arr) = r.json::<Vec<GcpIncident>>().await else {
        return item(ProviderKind::Antigravity, "Google / Gemini", "unknown", "Status response parse error", GCP_PAGE);
    };
    let res = resolve_gcp_gemini_status(arr);
    if let Some(t) = new_etag { *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((t, res.clone())); }
    res
}

pub async fn fetch_service_statuses(client: &Client) -> Vec<ServiceStatusItem> {
    let (openai, anthropic, google) = tokio::join!(
        fetch_statuspage(client, ProviderKind::Codex, "OpenAI / Codex", "https://status.openai.com/api/v2/status.json", "https://status.openai.com"),
        fetch_statuspage(client, ProviderKind::Claude, "Anthropic / Claude", "https://status.anthropic.com/api/v2/status.json", "https://status.anthropic.com"),
        fetch_google_gemini_status(client),
    );
    vec![openai, anthropic, google]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_all_active_gcp_incidents_past_index_40() {
        let mut incidents: Vec<GcpIncident> = (0..55).map(|i| GcpIncident {
            end: Some("2026-01-01T00:00:00Z".into()),
            service_name: Some(format!("Other Service {i}")),
            ..Default::default()
        }).collect();
        incidents.push(GcpIncident {
            end: None,
            service_name: Some("Vertex AI".into()),
            external_desc: Some("Gemini API elevated latency\nMore details".into()),
            severity: Some("high".into()),
            uri: Some("incidents/abc".into()),
        });
        let st = resolve_gcp_gemini_status(incidents);
        assert_eq!(st.indicator, "major");
        assert_eq!(st.description, "Gemini API elevated latency");
        assert_eq!(st.url, "https://status.cloud.google.com/incidents/abc");
    }
}
