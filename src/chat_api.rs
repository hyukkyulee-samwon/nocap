use crate::{
    AppState, activate_codex_internal, build_dashboard_full, harness, is_allowed_origin, models,
    remote::{self, AuthenticatedDevice, BridgeFuture, RemoteBridge},
};
use axum::{
    Json,
    extract::{
        Path, State,
        ws::{WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use chat_protocol::{
    ApprovalResolution, CookOrderProjection, HarnessThreadSummary, Provider, ProviderCapabilities,
    ProviderSettings, RemoteRecentSession, RemoteStatus, ThreadSnapshot,
};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

fn map_provider(kind: models::ProviderKind) -> Provider {
    match kind {
        models::ProviderKind::Codex => Provider::Codex,
        models::ProviderKind::Claude => Provider::Claude,
        models::ProviderKind::Antigravity => Provider::Antigravity,
    }
}

/// Projects strictly non-secret Cook Order quota summaries for desktop WS & paired mobile clients.
pub async fn project_cook_order(state: &AppState) -> Vec<CookOrderProjection> {
    let dash = build_dashboard_full(state, "en").await;
    let active_by_id: std::collections::HashMap<&str, bool> = dash
        .accounts
        .iter()
        .map(|a| (a.id.as_str(), a.is_active_local))
        .collect();

    dash.recommendations
        .into_iter()
        .map(|rec| CookOrderProjection {
            rank: rec.rank,
            is_active_local: active_by_id
                .get(rec.account_id.as_str())
                .copied()
                .unwrap_or(false),
            account_id: rec.account_id,
            provider: map_provider(rec.provider),
            label: rec.label,
            tier_label: rec.tier_label,
            urgency: rec.urgency,
            session_remaining: rec.session_remaining,
            weekly_remaining: rec.weekly_remaining,
            headline: rec.headline,
        })
        .collect()
}

/// Recent native sessions offered to a paired device.
const RECENT_SESSIONS: usize = 40;

struct AppRemoteBridge {
    state: std::sync::Weak<AppState>,
    /// The read-only remote view. Mutations go through `acting_for`.
    harness: harness::HarnessManager,
    auth: remote::RemoteAuthStore,
}

impl AppRemoteBridge {
    /// A handle limited to what this device's scopes allow.
    fn acting_for(&self, device: &AuthenticatedDevice) -> harness::HarnessManager {
        self.harness
            .with_remote_scope(device.allow_write, device.allow_approvals)
    }
}

/// Project native sessions for a paired device: title, workspace, model and the ID to
/// resume with. Message text, account details and background workers stay behind, and
/// so does any session `may_resume` refuses (one open in a thread the desktop unshared).
fn project_recent_sessions(
    sessions: Vec<crate::sessions::SessionSummary>,
    may_resume: impl Fn(Provider, &str) -> bool,
) -> Vec<RemoteRecentSession> {
    sessions
        .into_iter()
        .filter(|session| !session.is_background_worker)
        .filter_map(|session| {
            let provider = map_provider(session.provider);
            let resume_id = session.resume_id?;
            if !harness::valid_resume_id(&resume_id) || !may_resume(provider, &resume_id) {
                return None;
            }
            Some(RemoteRecentSession {
                id: session.id,
                provider,
                title: session.title,
                cwd: session.cwd,
                project: session.project,
                model: session.model,
                updated_at: Some(session.updated_at.to_rfc3339()),
                resume_id,
                cli_resumable: session.cli_resumable,
                message_count: session.message_count as u32,
                preview: session.last_assistant_message.or(session.last_user_message).map(|s| s.chars().take(160).collect()),
            })
        })
        .take(RECENT_SESSIONS)
        .collect()
}

impl RemoteBridge for AppRemoteBridge {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async move { self.harness.probe_capabilities().await })
    }

    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async move {
            match self.state.upgrade() {
                Some(state) => project_cook_order(&state).await,
                None => Vec::new(),
            }
        })
    }

    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async move { self.harness.list_threads() })
    }

    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async move { self.harness.get_snapshot(&thread_id) })
    }

    fn recent_sessions(&self) -> BridgeFuture<'_, Vec<RemoteRecentSession>> {
        Box::pin(async move {
            let listed = tokio::task::spawn_blocking(|| {
                crate::sessions::list_unified_sessions(RECENT_SESSIONS)
            });
            let sessions = listed.await.unwrap_or_default();
            project_recent_sessions(sessions, |provider, id| {
                self.harness.may_resume(provider, id)
            })
        })
    }

    fn create_thread(
        &self,
        device: AuthenticatedDevice,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .create_thread(
                    provider,
                    cwd,
                    resume_id,
                    settings,
                    initial_prompt,
                    &command_id,
                )
                .await
        })
    }

    fn send_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        prompt: String,
        settings: Option<ProviderSettings>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        Box::pin(async move {
            let receipt = self
                .acting_for(&device)
                .send_turn(&thread_id, &prompt, settings, &command_id)
                .await?;
            Ok(Some(receipt.turn_id))
        })
    }

    fn steer_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        expected_turn_id: String,
        prompt: String,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .steer_turn(&thread_id, &expected_turn_id, &prompt, &command_id)
                .await
        })
    }

    fn interrupt_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        turn_id: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .interrupt_turn(&thread_id, turn_id.as_deref(), &command_id)
                .await
        })
    }

    fn resolve_approval(
        &self,
        device: AuthenticatedDevice,
        approval_id: String,
        resolution: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.acting_for(&device)
                .resolve_approval(&approval_id, resolution)
        })
    }

    fn activate_codex_account(
        &self,
        account_id: String,
    ) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let state = self.state.upgrade().ok_or("gateway stopped")?;
            let (label, _, _) = activate_codex_internal(&state, &account_id).await?;
            Ok(label)
        })
    }

    fn handle_ws(
        &self,
        socket: WebSocket,
        device: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async move {
            let cook = self.cook_order().await;
            let (auth, id) = (self.auth.clone(), device.device_id.clone());
            // Looked up per command, so a scope edit on the desktop applies at once.
            let scope = move || {
                auth.device(&id).map(|device| harness::RemoteScope {
                    write: device.allow_write,
                    approvals: device.allow_approvals,
                })
            };
            harness::ws::handle_harness_ws(
                socket,
                self.harness.clone(),
                cook,
                Some(harness::ws::WsDevice {
                    id: device.device_id,
                    revocations: revoke_rx,
                    scope: Box::new(scope),
                }),
            )
            .await;
        })
    }
}

pub async fn ws_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !is_allowed_origin(origin)
    {
        return (StatusCode::FORBIDDEN, "Forbidden origin").into_response();
    }
    ws.max_message_size(2 * 1024 * 1024)
        .on_upgrade(move |socket| async move {
            let cook = project_cook_order(&state).await;
            harness::ws::handle_harness_ws(socket, state.harness.clone(), cook, None).await;
        })
        .into_response()
}

pub async fn get_harness_capabilities(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.harness.probe_capabilities_fresh().await)
}

pub async fn get_harness_threads(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.harness.list_threads())
}

#[derive(Deserialize)]
pub struct CreateThreadReq {
    pub provider: Provider,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub resume_id: Option<String>,
    #[serde(default)]
    pub settings: Option<ProviderSettings>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_thread(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateThreadReq>,
) -> impl IntoResponse {
    let cmd_id = req
        .command_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    match state
        .harness
        .create_thread(
            req.provider,
            req.cwd,
            req.resume_id,
            req.settings,
            req.initial_prompt,
            &cmd_id,
        )
        .await
    {
        Ok(thread) => Json(thread).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

pub async fn get_harness_thread_snapshot(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.harness.get_snapshot(&id) {
        Some(snapshot) => Json(snapshot).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "thread not found" })),
        )
            .into_response(),
    }
}

/// Close a thread for good: stop its turn, release its CLI process and forget it.
pub async fn delete_harness_thread(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.harness.close_thread(&id).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SendTurnReq {
    pub prompt: String,
    #[serde(default)]
    pub settings: Option<ProviderSettings>,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_turn(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SendTurnReq>,
) -> impl IntoResponse {
    let cmd_id = req
        .command_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    match state
        .harness
        .send_turn(&id, &req.prompt, req.settings, &cmd_id)
        .await
    {
        Ok(receipt) => Json(serde_json::json!({
            "ok": true,
            "thread_id": receipt.thread_id,
            "turn_id": receipt.turn_id,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SteerTurnReq {
    pub expected_turn_id: String,
    pub prompt: String,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_steer(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SteerTurnReq>,
) -> impl IntoResponse {
    let cmd_id = req
        .command_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    match state
        .harness
        .steer_turn(&id, &req.expected_turn_id, &req.prompt, &cmd_id)
        .await
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct InterruptTurnReq {
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub command_id: Option<String>,
}

pub async fn post_harness_interrupt(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<InterruptTurnReq>,
) -> impl IntoResponse {
    let cmd_id = req
        .command_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    match state
        .harness
        .interrupt_turn(&id, req.turn_id.as_deref(), &cmd_id)
        .await
    {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct ShareThreadReq {
    #[serde(alias = "shared")]
    remote_shared: bool,
}

pub async fn patch_harness_share(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ShareThreadReq>,
) -> impl IntoResponse {
    match state.harness.set_remote_shared(&id, req.remote_shared) {
        Ok(thread) => Json(thread).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct UpdateSettingsReq {
    pub settings: ProviderSettings,
}

pub async fn patch_harness_settings(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateSettingsReq>,
) -> impl IntoResponse {
    match state.harness.update_settings(&id, req.settings).await {
        Ok(thread) => Json(thread).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

pub async fn post_harness_approval(
    State(state): State<Arc<AppState>>,
    Path(approval_id): Path<String>,
    Json(resolution): Json<ApprovalResolution>,
) -> impl IntoResponse {
    match state.harness.resolve_approval(&approval_id, resolution) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn enriched_remote_status(state: &AppState) -> RemoteStatus {
    let mut status = state.remote.status();
    if status.tunnel_url.is_none()
        && status.tailscale_ip.is_none()
        && let Some(ts) = remote::detect_tailscale().await
    {
        status.tailscale_ip = Some(ts.ipv4.to_string());
        status.tailscale_dns = ts.dns_name;
        if status.suggested_endpoint.is_none() {
            status.suggested_endpoint = status
                .tailscale_dns
                .as_ref()
                .map(|dns| format!("https://{dns}"))
                .or_else(|| {
                    status
                        .tailscale_ip
                        .as_ref()
                        .map(|ip| format!("http://{ip}:{}", status.port))
                });
        }
    }
    status
}

pub async fn get_remote_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(enriched_remote_status(&state).await)
}

#[derive(Deserialize, Default)]
pub struct EnableRemoteReq {
    #[serde(default)]
    pub bind_addr: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub tunnel: Option<String>,
}

pub async fn post_remote_enable(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EnableRemoteReq>,
) -> impl IntoResponse {
    let bind_addr = req
        .bind_addr
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let port = req.port.unwrap_or(4748);
    let bridge: Arc<dyn RemoteBridge> = Arc::new(AppRemoteBridge {
        harness: state.harness.remote_only(),
        auth: state.remote.auth.clone(),
        state: Arc::downgrade(&state),
    });
    let result = match req.tunnel {
        None => state.remote.start(bind_addr, port, bridge).await,
        Some(name) => match remote::TunnelMode::parse(&name) {
            Ok(mode) => {
                state
                    .remote
                    .start_with_tunnel(bind_addr, port, bridge, mode)
                    .await
            }
            Err(err) => Err(err),
        },
    };
    match result {
        Ok(status) => Json(status).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err })),
        )
            .into_response(),
    }
}

pub async fn post_remote_disable(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.remote.stop().await)
}

#[derive(Deserialize, Default)]
pub struct CreatePairingReq {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub allow_loopback: bool,
    #[serde(default)]
    pub allow_write: Option<bool>,
    #[serde(default)]
    pub allow_approvals: Option<bool>,
}

pub async fn post_remote_pairing(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreatePairingReq>,
) -> impl IntoResponse {
    let status = enriched_remote_status(&state).await;
    let endpoint = req
        .endpoint
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or(status.tunnel_url)
        .or(status.suggested_endpoint)
        .unwrap_or_else(|| {
            let host = status.bind_address;
            if host.contains(':') {
                format!("http://[{host}]:{}", status.port)
            } else {
                format!("http://{host}:{}", status.port)
            }
        });
    let ttl_secs = req.ttl_secs.unwrap_or(300).clamp(30, 900);
    let allow_write = req.allow_write.unwrap_or(false);
    let allow_approvals = req.allow_approvals.unwrap_or(false);
    match state
        .remote
        .create_pairing(
            &endpoint,
            req.allow_loopback,
            ttl_secs,
            allow_write,
            allow_approvals,
        )
        .await
    {
        Ok(invite) => Json(invite).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": err})),
        )
            .into_response(),
    }
}

pub async fn delete_remote_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
) -> impl IntoResponse {
    let ok = state.remote.auth.revoke_device(&device_id);
    let status = enriched_remote_status(&state).await;
    Json(serde_json::json!({ "ok": ok, "status": status }))
}

/// Edit a paired device's scopes in place. The device keeps its token, and its open
/// socket and next request act under the new scopes straight away.
pub async fn patch_remote_device(
    State(state): State<Arc<AppState>>,
    Path(device_id): Path<String>,
    Json(scopes): Json<remote::router::DeviceScopes>,
) -> impl IntoResponse {
    remote::router::patch_device_scopes(state.remote.auth.clone(), device_id, scopes).await
}

pub async fn api_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "endpoint not found" })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionSummary;

    fn session(id: &str, resume_id: Option<&str>, provider: models::ProviderKind) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            resume_id: resume_id.map(str::to_owned),
            provider,
            provider_name: "fixture".into(),
            title: format!("title {id}"),
            project: Some("project".into()),
            cwd: Some("/work".into()),
            last_user_message: Some("private user text".into()),
            last_assistant_message: Some("private assistant text".into()),
            updated_at: chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            status: "idle".into(),
            message_count: 3,
            model: Some("m".into()),
            native_app: "fixture".into(),
            profile_label: None,
            is_background_worker: false,
            turn_completed: true,
            cli_resumable: true,
        }
    }

    #[test]
    fn recent_sessions_expose_only_resumable_shared_metadata() {
        use models::ProviderKind::{Antigravity, Claude, Codex};
        let mut worker = session("worker", Some("worker-1"), Claude);
        worker.is_background_worker = true;
        let mut sessions = vec![
            session("a", Some("0199-abc"), Codex),
            session("b", Some("--dangerously-skip-permissions"), Claude),
            session("c", None, Claude),
            worker,
            session("d", Some("unshared"), Claude),
            session("e", Some("conv_1"), Antigravity),
        ];
        sessions.extend((0..60).map(|i| session(&format!("n{i}"), Some("many"), Codex)));
        let projected =
            project_recent_sessions(sessions, |provider, id| {
                !(provider == Provider::Claude && id == "unshared")
            });
        assert_eq!(projected.len(), RECENT_SESSIONS);
        let ids: Vec<_> = projected.iter().take(3).map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "e", "n0"]);
        assert_eq!(
            projected[0],
            RemoteRecentSession {
                id: "a".into(),
                provider: Provider::Codex,
                title: "title a".into(),
                cwd: Some("/work".into()),
                project: Some("project".into()),
                model: Some("m".into()),
                updated_at: Some("2023-11-14T22:13:20+00:00".into()),
                resume_id: "0199-abc".into(),
                cli_resumable: true,
                message_count: 1,
                preview: Some("private user".into()),
            }
        );
        assert_eq!(projected[1].provider, Provider::Antigravity);
        let wire = serde_json::to_string(&projected).unwrap();
        assert!(wire.contains("\"cli_resumable\":true"));
    }
}
