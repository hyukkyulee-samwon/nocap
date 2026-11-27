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

    account.last_synced_at = Some(Utc::now());
    match result {
        Ok(()) => {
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
