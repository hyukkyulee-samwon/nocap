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

/// Controls how a provider sync interacts with freshness skipping and 429 backoff guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Periodic background polling: skips recently-synced accounts and honors full 429 cooldowns.
    Auto,
    /// Triggered by a cached window `resets_at` passing: bypasses freshness skip, still honors 429 cooldowns.
    Reset,
    /// Explicit user-initiated refresh: bypasses freshness skip, honors only brief anti-spam 429 guard.
    Manual,
}

/// Refreshes quota & banked resets for a single account record in-place.
pub async fn sync_account(client: &Client, account: &mut AccountRecord) {
    let _ = sync_account_with_mode(client, account, SyncMode::Manual).await;
}

/// Refreshes quota & banked resets for a single account with mode-aware rate-limit handling.
/// Returns `true` when an upstream refresh was attempted (success or error), or `false` if skipped.
pub async fn sync_account_with_mode(
    client: &Client,
    account: &mut AccountRecord,
    mode: SyncMode,
) -> bool {
    if account.source == AccountSource::Manual && account.credentials.is_none() {
        return false;
    }

    let result = match account.provider {
        ProviderKind::Codex => codex::sync(client, account).await.map(|()| true),
        ProviderKind::Claude => claude::sync_with_mode(client, account, mode).await,
        ProviderKind::Antigravity => antigravity::sync(client, account).await.map(|()| true),
    };

    match result {
        Ok(true) => {
            account.last_synced_at = Some(Utc::now());
            account.last_error = None;
            true
        }
        Ok(false) => false,
        Err(err) => {
            account.last_error = Some(err);
            true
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
    crate::models::is_primary_5h_window(w)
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
    if !account.enabled || account.is_weekly_only() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in &account.windows {
        if (account.credentials.is_some() && w.id == "manual-session") || !is_5h_window_idle(w, now)
        {
            continue;
        }
        // Check corresponding weekly bucket: skip if weekly quota is exhausted (<= 1%)
        let weekly_exhausted = if account.provider == ProviderKind::Antigravity {
            let w_low = format!("{} {}", w.id, w.label).to_ascii_lowercase();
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
                .find(|other| crate::models::is_aggregate_weekly_window(other))
                .and_then(|other| other.remaining_percent)
                .is_some_and(|r| r <= 1.0)
        };

        if !weekly_exhausted {
            out.push((w.id.clone(), w.label.clone()));
        }
    }
    out
}

const WEEKLY_ONLY_START_ERROR: &str =
    "이 계정은 5시간 세션 한도가 없는 주간 전용 플랜이라 5h 타이머를 시동할 수 없습니다.";

/// Sends a minimal 1-token prompt to start the 5h rolling session timer for any of the 3 providers.
pub async fn start_5h_window(
    client: &Client,
    account: &mut AccountRecord,
    window_id: Option<&str>,
) -> Result<String, String> {
    if account.is_weekly_only() {
        return Err(WEEKLY_ONLY_START_ERROR.into());
    }
    match account.provider {
        ProviderKind::Claude => claude::start_5h_window(client, account).await,
        ProviderKind::Antigravity => antigravity::start_5h_window(client, account, window_id).await,
        ProviderKind::Codex => codex::start_5h_window(client, account).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BillingInfo, Session5hMode};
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
            claimed_perks: vec![],
        }
    }

    fn window(id: &str, label: &str, seconds: u64, remaining: f64) -> QuotaWindow {
        QuotaWindow {
            id: id.into(),
            label: label.into(),
            remaining_percent: Some(remaining),
            used_percent: Some(100.0 - remaining),
            window_seconds: Some(seconds),
            resets_at: None,
            extra_note: None,
        }
    }

    #[tokio::test]
    async fn codex_weekly_only_plans_reject_timer_start() {
        let client = Client::new();
        for plan in ["Pro", "Pro Max"] {
            let mut account = sample_account(
                ProviderKind::Codex,
                vec![
                    window("weekly", "Weekly", 604_800, 75.0),
                    window("manual-session", "Session (5h)", 18_000, 100.0),
                ],
            );
            account.plan = Some(plan.into());
            assert_eq!(account.session_5h_mode(), Session5hMode::WeeklyOnly);
            assert!(find_idle_5h_windows(&account, Utc::now()).is_empty());
            assert_eq!(
                start_5h_window(&client, &mut account, Some("manual-session")).await,
                Err(WEEKLY_ONLY_START_ERROR.into())
            );
        }
    }

    #[test]
    fn manual_session_is_eligible_only_on_unconnected_enabled_accounts() {
        let now = Utc::now();
        let mut account = sample_account(
            ProviderKind::Claude,
            vec![window("manual-session", "Session (5h)", 18_000, 100.0)],
        );
        account.source = AccountSource::Manual;
        account.plan = Some("Max 5x".into());
        assert_eq!(find_idle_5h_windows(&account, now).len(), 1);
        account.enabled = false;
        assert!(find_idle_5h_windows(&account, now).is_empty());
        account.enabled = true;
        account.credentials = Some(serde_json::from_value(serde_json::json!({})).unwrap());
        assert_eq!(account.session_5h_mode(), Session5hMode::Capped);
        assert!(find_idle_5h_windows(&account, now).is_empty());
    }

    #[test]
    fn scoped_windows_cannot_block_or_mask_the_aggregate_weekly_limit() {
        let now = Utc::now();
        for scope in ["Fable", "Opus", "Sonnet", "Spark", "OAuth Apps"] {
            let mut account = sample_account(
                ProviderKind::Claude,
                vec![
                    window("scoped", &format!("{scope} Weekly"), 604_800, 0.0),
                    window("five_hour", "Session (5h)", 18_000, 100.0),
                ],
            );
            assert_eq!(find_idle_5h_windows(&account, now).len(), 1, "{scope}");
            account.windows[0].remaining_percent = Some(100.0);
            account.windows.push(window("seven_day", "Weekly", 604_800, 0.0));
            assert!(find_idle_5h_windows(&account, now).is_empty(), "{scope}");
        }
    }

    #[test]
    fn finds_only_idle_unstarted_5h_windows_with_remaining_weekly_quota() {
        let now = Utc::now();

        // Antigravity: Gemini 5h already ticking, Claude (3P) 5h idle with 50% weekly left
        let mut agy = sample_account(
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
        assert_eq!(agy.session_5h_mode(), Session5hMode::Capped);
        agy.windows[1].resets_at = None;
        assert_eq!(find_idle_5h_windows(&agy, now).len(), 2);
        for (gemini_weekly, claude_weekly, expected) in [
            (0.0, 50.0, "agy-1-1-3p-5h"),
            (90.0, 0.0, "agy-0-1-gemini-5h"),
        ] {
            agy.windows[0].remaining_percent = Some(gemini_weekly);
            agy.windows[2].remaining_percent = Some(claude_weekly);
            let idle = find_idle_5h_windows(&agy, now);
            assert_eq!(idle.len(), 1);
            assert_eq!(idle[0].0, expected);
        }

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
