pub mod antigravity;
pub mod claude;
pub mod codex;

use crate::models::{AccountRecord, AccountSource, ProviderKind};
use chrono::Utc;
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
