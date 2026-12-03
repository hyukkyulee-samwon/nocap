pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::models::{AccountRecord, AccountSource, ProviderKind, QuotaWindow};
use chrono::{DateTime, Utc};
use reqwest::Client;

pub fn build_http_client() -> Client {
    Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .expect("failed to build HTTP client")
}

/// Formats reqwest transport errors into clear, human-friendly messages instead of raw URL dumps.
pub fn format_network_error(service: &str, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!("{service} 서버 응답 시간이 초과되었습니다 — 인터넷 연결 또는 VPN 상태를 확인해 주세요.")
    } else if err.is_connect() || err.is_request() {
        format!("{service} 서버에 연결할 수 없습니다 — 인터넷 연결(Wi-Fi/VPN)을 확인해 주세요.")
    } else {
        format!("{service} 조회 실패: {err}")
    }
}

/// Refreshes quota & banked resets for a single account record in-place.
pub async fn sync_account(client: &Client, account: &mut AccountRecord) {
    if account.source == AccountSource::Manual && account.credentials.is_none() {
        return;
    }

    let result = match account.provider {
        ProviderKind::Codex => codex::sync(client, account).await,
        ProviderKind::Claude => claude::sync(client, account).await,
        ProviderKind::Antigravity => antigravity::sync(client, account).await,
    };

    match result {
        Ok(()) => {
            account.last_synced_at = Some(Utc::now());
            account.last_error = None;
        }
        Err(err) => {
            account.last_error = Some(err);
        }
    }
}

/// Discovers locally signed-in accounts across Codex, Claude, and Antigravity (read-only).
pub async fn discover_local_accounts(client: &Client, include_keychain: bool) -> Vec<AccountRecord> {
    let mut found = Vec::new();

    if let Some(mut acc) = codex::discover_local() {
        sync_account(client, &mut acc).await;
        found.push(acc);
    }

    if let Some(acc) = antigravity::discover_local_rpc(client).await {
        found.push(acc);
    } else if include_keychain {
        if let Some(mut acc) = antigravity::discover_keychain().await {
            sync_account(client, &mut acc).await;
            found.push(acc);
        }
    }

    if let Some(mut acc) = claude::discover_local(include_keychain).await {
        sync_account(client, &mut acc).await;
        found.push(acc);
    }

    found
}

/// Returns true if a quota window represents a 5-hour rolling session bucket.
pub fn is_5h_session_window(w: &QuotaWindow) -> bool {
    let l = w.label.to_ascii_lowercase();
    if l.contains("spark") || l.contains("fable") {
        return false;
    }
    if let Some(secs) = w.window_seconds {
        if secs <= 21_600 {
            return true;
        }
    }
    l.contains("5h") || l.contains("session")
}

/// Returns true if a 5-hour rolling session window is completely idle (100% remaining and clock not running).
pub fn is_5h_window_idle(w: &QuotaWindow, now: DateTime<Utc>) -> bool {
    if !is_5h_session_window(w) {
        return false;
    }
    let rem_full = w.remaining_percent.is_some_and(|r| r >= 99.0);
    let clock_stopped = w.resets_at.is_none_or(|r| r <= now);
    rem_full && clock_stopped
}

/// Finds all idle 5h session windows on an account whose matching weekly limit is NOT exhausted.
/// Returns `(window_id, window_label)` pairs eligible for auto-start.
pub fn find_idle_5h_windows(account: &AccountRecord, now: DateTime<Utc>) -> Vec<(String, String)> {
    if !account.enabled {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in &account.windows {
        if !is_5h_window_idle(w, now) {
            continue;
        }
        // Check corresponding weekly bucket: skip if weekly quota is exhausted (<= 1%)
        let w_low = format!("{} {}", w.id, w.label).to_ascii_lowercase();
        let weekly_exhausted = if account.provider == ProviderKind::Antigravity {
            let is_3p = w_low.contains("3p") || w_low.contains("claude");
            account
                .windows
                .iter()
                .find(|other| {
                    let ol = format!("{} {}", other.id, other.label).to_ascii_lowercase();
                    other.window_seconds.is_some_and(|s| s >= 86_400)
                        && (if is_3p {
                            ol.contains("3p") || ol.contains("claude")
                        } else {
                            ol.contains("gemini")
                        })
                })
                .and_then(|other| other.remaining_percent)
                .is_some_and(|r| r <= 1.0)
        } else {
            account
                .windows
                .iter()
                .find(|other| {
                    let ol = other.label.to_ascii_lowercase();
                    (other.window_seconds.is_some_and(|s| s >= 86_400)
                        || ol.contains("weekly")
                        || ol.contains("7d"))
                        && !ol.contains("fable")
                        && !ol.contains("spark")
                })
                .and_then(|other| other.remaining_percent)
                .is_some_and(|r| r <= 1.0)
        };

        if !weekly_exhausted {
            out.push((w.id.clone(), w.label.clone()));
        }
    }
    out
}

/// Sends a minimal 1-token prompt to start the 5h rolling session timer for any of the 3 providers.
pub async fn start_5h_window(
    client: &Client,
    account: &mut AccountRecord,
    window_id: Option<&str>,
) -> Result<String, String> {
    match account.provider {
        ProviderKind::Claude => claude::start_5h_window(client, account).await,
        ProviderKind::Antigravity => antigravity::start_5h_window(client, account, window_id).await,
        ProviderKind::Codex => codex::start_5h_window(client, account).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BillingInfo;
    use chrono::Duration;

    fn sample_account(provider: ProviderKind, windows: Vec<QuotaWindow>) -> AccountRecord {
        AccountRecord {
            id: "acc-test".into(),
            provider,
            source: AccountSource::OAuth,
            label: "test".into(),
            email: None,
            plan: None,
            native_app_note: None,
            preferred_browser: None,
            task_tags: vec![],
            billing: BillingInfo::default(),
            manual_banked_resets: vec![],
            api_banked_resets: vec![],
            windows,
            extra_credits_balance: None,
            profile_stats: None,
            last_synced_at: None,
            last_error: None,
            enabled: true,
            credentials: None,
        }
    }

    #[test]
    fn finds_only_idle_unstarted_5h_windows_with_remaining_weekly_quota() {
        let now = Utc::now();

        // Antigravity: Gemini 5h already ticking, Claude (3P) 5h idle with 50% weekly left
        let agy = sample_account(
            ProviderKind::Antigravity,
            vec![
                QuotaWindow {
                    id: "agy-0-0-gemini-weekly".into(),
                    label: "Gemini Weekly (7d)".into(),
                    remaining_percent: Some(90.0),
                    used_percent: Some(10.0),
                    window_seconds: Some(604_800),
                    resets_at: Some(now + Duration::days(5)),
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-0-1-gemini-5h".into(),
                    label: "Gemini Session (5h)".into(),
                    remaining_percent: Some(100.0),
                    used_percent: Some(0.0),
                    window_seconds: Some(18_000),
                    resets_at: Some(now + Duration::hours(4)), // ALREADY TICKING!
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-1-0-3p-weekly".into(),
                    label: "Claude (3P) Weekly (7d)".into(),
                    remaining_percent: Some(50.0),
                    used_percent: Some(50.0),
                    window_seconds: Some(604_800),
                    resets_at: Some(now + Duration::days(5)),
                    extra_note: None,
                },
                QuotaWindow {
                    id: "agy-1-1-3p-5h".into(),
                    label: "Claude (3P) Session (5h)".into(),
                    remaining_percent: Some(100.0),
                    used_percent: Some(0.0),
                    window_seconds: Some(18_000),
                    resets_at: None, // IDLE!
                    extra_note: None,
                },
            ],
        );
        let idle = find_idle_5h_windows(&agy, now);
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].0, "agy-1-1-3p-5h");

        // Claude with exhausted weekly (0%) should NOT trigger 5h auto-start
        let claude_empty = sample_account(
            ProviderKind::Claude,
            vec![
                QuotaWindow {
                    id: "five_hour".into(),
                    label: "Session (5h)".into(),
                    remaining_percent: Some(100.0),
                    used_percent: Some(0.0),
                    window_seconds: Some(18_000),
                    resets_at: None,
                    extra_note: None,
                },
                QuotaWindow {
                    id: "seven_day".into(),
                    label: "Weekly (7d)".into(),
                    remaining_percent: Some(0.0),
                    used_percent: Some(100.0),
                    window_seconds: Some(604_800),
                    resets_at: Some(now + Duration::days(2)),
                    extra_note: None,
                },
            ],
        );
        assert!(find_idle_5h_windows(&claude_empty, now).is_empty());
    }
}
