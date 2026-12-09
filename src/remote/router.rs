use super::{
    AuthenticatedDevice, RemoteAuthStore,
    auth::{AuthError, RateLimiter},
};
use axum::{
    Extension, Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequest, Path, Query, Request, State,
        ws::{WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chat_protocol::*;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    future::{Future, pending},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, watch};

pub type BridgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The adapter supplies public projections and opaque account handles. It must
/// enforce remote sharing and workspace policy at dispatch (including approval
/// lookup), and apply the device scopes to every inbound WebSocket command.
///
/// Every mutation names the device it acts for. The router has already checked the
/// scope each route needs. The adapter still has to hold the device to its scopes
/// for what a request carries, such as settings that would let an agent run with
/// nobody approving.
pub trait RemoteBridge: Send + Sync + 'static {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>>;
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>>;
    fn alert_head(&self) -> BridgeFuture<'_, AlertCursor> {
        Box::pin(async {
            AlertCursor {
                stream_id: String::new(),
                seq: 0,
            }
        })
    }
    fn recent_alerts(&self) -> BridgeFuture<'_, Vec<MobileAlert>> {
        Box::pin(async { Vec::new() })
    }
    fn quotas(&self, _: RemoteQuotasQuery) -> BridgeFuture<'_, Result<RemoteQuotas, String>> {
        Box::pin(async { Err("unavailable".into()) })
    }
    fn refresh_quotas(
        &self,
        _: RemoteRefreshQuotasReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async { Err("unavailable".into()) })
    }
    fn start_5h(&self, _: RemoteStart5hReq) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async { Err("unavailable".into()) })
    }
    fn activate_account(
        &self,
        _: RemoteActivateAccountReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async { Err("unavailable".into()) })
    }
    fn toggle_notifications(
        &self,
        _: RemoteToggleNotificationsReq,
    ) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async { Err("unavailable".into()) })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>>;
    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>>;
    /// Native desktop sessions a device may resume, newest first. Never includes a
    /// session whose thread the desktop chose not to share.
    fn recent_sessions(&self) -> BridgeFuture<'_, Vec<RemoteRecentSession>> {
        Box::pin(async { Vec::new() })
    }
    /// Mac workspace folders for the device's new-chat picker, most recent first.
    /// Like `recent_sessions`, it never reveals an unshared thread's folder.
    fn recent_cwds(&self) -> BridgeFuture<'_, Vec<RecentWorkspace>> {
        Box::pin(async { Vec::new() })
    }
    /// A read-only transcript of one native desktop session. Background workers and
    /// sessions the desktop did not share answer `not_found`, as an unknown ID does.
    fn session_transcript<'a>(
        &'a self,
        provider: Provider,
        id: &'a str,
    ) -> BridgeFuture<'a, Result<RemoteSessionTranscript, String>> {
        let _ = (provider, id);
        Box::pin(async { Err("not_found".into()) })
    }
    /// Close a shared thread for good on behalf of a device holding the write scope.
    fn close_thread<'a>(
        &'a self,
        device: AuthenticatedDevice,
        thread_id: &'a str,
    ) -> BridgeFuture<'a, Result<(), String>> {
        let _ = (device, thread_id);
        Box::pin(async { Err("thread_not_found".into()) })
    }
    #[allow(clippy::too_many_arguments)]
    fn create_thread(
        &self,
        device: AuthenticatedDevice,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>>;
    fn create_thread_from_request(
        &self,
        device: AuthenticatedDevice,
        request: Create,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        if request.create_worktree || request.continue_from.is_some() {
            return Box::pin(async { Err("unsupported_thread_options".into()) });
        }
        self.create_thread(
            device,
            request.provider,
            request.cwd,
            request.resume_id,
            request.settings,
            request.initial_prompt,
            request.command_id,
        )
    }
    fn send_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        prompt: String,
        settings: Option<ProviderSettings>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>>;
    fn steer_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        expected_turn_id: String,
        prompt: String,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn interrupt_turn(
        &self,
        device: AuthenticatedDevice,
        thread_id: String,
        turn_id: Option<String>,
        command_id: String,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn resolve_approval(
        &self,
        device: AuthenticatedDevice,
        approval_id: String,
        resolution: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>>;
    fn activate_codex_account(
        &self,
        account_id: String,
    ) -> BridgeFuture<'_, Result<String, String>>;
    fn handle_ws(
        &self,
        socket: WebSocket,
        device: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()>;
}

/// How long a bridge gets to close a revoked device's socket by itself.
const REVOCATION_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone)]
struct GatewayState {
    auth: RemoteAuthStore,
    bridge: Arc<dyn RemoteBridge>,
    pairing: Arc<RateLimiter>,
}

pub fn build_remote_router(auth: RemoteAuthStore, bridge: Arc<dyn RemoteBridge>) -> Router {
    let state = GatewayState {
        auth,
        bridge,
        pairing: Arc::new(RateLimiter::new(5, 60, Duration::from_secs(60))),
    };
    let writes = Router::new()
        .route("/api/remote/threads", post(create_thread))
        .route("/api/remote/threads/{id}/turns", post(send_turn))
        .route("/api/remote/threads/{id}/steer", post(steer_turn))
        .route("/api/remote/threads/{id}/interrupt", post(interrupt_turn))
        .route("/api/remote/threads/{id}", delete(close_thread))
        .route("/api/remote/accounts/activate-codex", post(activate))
        .route("/api/remote/quotas/refresh", post(refresh_quotas))
        .route("/api/remote/quotas/start-5h", post(start_5h))
        .route("/api/remote/accounts/activate", post(activate_account))
        .route("/api/remote/notifications", post(toggle_notifications))
        .route_layer(middleware::from_fn(require_write));
    let approvals = Router::new()
        .route("/api/remote/approvals/{id}", post(resolve_approval))
        .route_layer(middleware::from_fn(require_approvals));
    let protected = Router::new()
        .route(
            "/api/remote/health",
            get(|| async { Json(json!({"ok": true})) }),
        )
        .route("/api/remote/quotas", get(quotas))
        .route("/api/remote/bootstrap", get(bootstrap))
        .route("/api/remote/sessions", get(recent_sessions))
        .route(
            "/api/remote/sessions/{provider}/{id}",
            get(session_transcript),
        )
        .route("/api/remote/threads", get(list_threads))
        .route("/api/remote/threads/{id}", get(snapshot))
        .route("/ws/chat", get(chat))
        .merge(writes)
        .merge(approvals)
        .route_layer(middleware::from_fn(reject_origin))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    let pairing = Router::new()
        .route("/api/remote/pair", post(pair))
        .route_layer(middleware::from_fn_with_state(state.clone(), limit_pairing))
        .route_layer(middleware::from_fn(reject_origin));
    protected
        .merge(pairing)
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not found") })
        .method_not_allowed_fallback(|| async {
            error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn(serve_request))
        .with_state(state)
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn unauthorized() -> Response {
    error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "gateway unavailable")
}

async fn stopped(signal: Option<watch::Receiver<bool>>) {
    if let Some(mut rx) = signal {
        let _ = rx.wait_for(|v| *v).await;
    } else {
        pending::<()>().await;
    }
}

async fn reject_origin(req: Request, next: Next) -> Response {
    if req
        .headers()
        .get_all(header::ORIGIN)
        .iter()
        .any(|v| !v.is_empty())
    {
        error(StatusCode::FORBIDDEN, "origin forbidden")
    } else {
        next.run(req).await
    }
}

async fn serve_request(req: Request, next: Next) -> Response {
    let shutdown = req.extensions().get::<watch::Receiver<bool>>().cloned();
    let mut response = tokio::select! {
        biased;
        () = stopped(shutdown) => unavailable(),
        response = next.run(req) => response,
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn authenticate(State(s): State<GatewayState>, mut req: Request, next: Next) -> Response {
    let mut values = req.headers().get_all(header::AUTHORIZATION).iter();
    let Some(value) = values.next().and_then(|v| v.to_str().ok()) else {
        return unauthorized();
    };
    if values.next().is_some() {
        return unauthorized();
    }
    let revocations = s.auth.subscribe_revocations();
    let Ok(device) = s.auth.verify_bearer(&[value]) else {
        return unauthorized();
    };
    if req.method() == Method::HEAD {
        return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let device_id = device.device_id.clone();
    req.headers_mut().remove(header::AUTHORIZATION);
    req.extensions_mut().insert(device);
    tokio::select! {
        biased;
        () = revoked(&s.auth, &device_id, revocations) => unauthorized(),
        response = next.run(req) => response,
    }
}

async fn require_write(
    Extension(device): Extension<AuthenticatedDevice>,
    req: Request,
    next: Next,
) -> Response {
    if device.allow_write {
        next.run(req).await
    } else {
        error(StatusCode::FORBIDDEN, "write access required")
    }
}

async fn require_approvals(
    Extension(device): Extension<AuthenticatedDevice>,
    req: Request,
    next: Next,
) -> Response {
    if device.allow_approvals {
        next.run(req).await
    } else {
        error(StatusCode::FORBIDDEN, "approval access required")
    }
}

/// The proxy this gateway started in front of its loopback listener, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxiedBy {
    Direct,
    Cloudflare,
    TailscaleServe,
}

/// The address a pairing attempt is charged to. Forwarding headers are untrusted,
/// with one exception: behind a managed tunnel every request arrives from loopback,
/// which would let anyone holding the URL exhaust the one shared budget. Only then,
/// and only for the header that proxy itself writes, the header names the client.
fn pairing_source(peer: IpAddr, proxied: ProxiedBy, headers: &HeaderMap) -> IpAddr {
    if !peer.is_loopback() {
        return peer;
    }
    let parse = |value: &HeaderValue| value.to_str().ok()?.trim().parse::<IpAddr>().ok();
    // A proxy appends to this list, so only the last hop is its own statement.
    let forwarded = || {
        let last = headers.get_all("x-forwarded-for").iter().next_back()?;
        last.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()
    };
    let client = match proxied {
        ProxiedBy::Direct => None,
        ProxiedBy::Cloudflare => headers
            .get("cf-connecting-ip")
            .and_then(parse)
            .or_else(forwarded),
        ProxiedBy::TailscaleServe => forwarded(),
    };
    match client {
        // One IPv6 subscriber holds a whole /64, so it shares one budget.
        Some(IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
            Some(ip) => IpAddr::V4(ip),
            None => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & (!0u128 << 64))),
        },
        Some(ip) => ip,
        None => peer,
    }
}

async fn limit_pairing(State(s): State<GatewayState>, req: Request, next: Next) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let proxied = req.extensions().get::<ProxiedBy>().copied();
    let ip = pairing_source(peer, proxied.unwrap_or(ProxiedBy::Direct), req.headers());
    if !s.pairing.allow_at(ip, Instant::now()) {
        return error(StatusCode::TOO_MANY_REQUESTS, "too many pairing attempts");
    }
    next.run(req).await
}

// Axum JSON diagnostics can contain input fragments. Return only fixed messages.
struct Payload<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Payload<T> {
    type Rejection = Response;
    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(t)| Self(t))
            .map_err(|e| error(e.status(), "invalid request body"))
    }
}

#[derive(Deserialize)]
struct Pair {
    code: String,
    device_name: String,
    #[serde(default)]
    client_nonce: Option<String>,
    #[serde(default)]
    replace_device_id: Option<String>,
    #[serde(default)]
    replace_proof: Option<String>,
}

async fn pair(State(s): State<GatewayState>, Payload(p): Payload<Pair>) -> Response {
    match tokio::task::spawn_blocking(move || {
        s.auth.redeem_invite_with_options(
            &p.code,
            &p.device_name,
            p.client_nonce.as_deref(),
            p.replace_device_id.as_deref().zip(p.replace_proof.as_deref()),
        )
    }).await {
        Ok(Ok(issued)) => Json(issued).into_response(),
        Ok(Err(AuthError::Unauthorized)) => unauthorized(),
        Ok(Err(AuthError::InvalidDeviceName)) => {
            error(StatusCode::BAD_REQUEST, "invalid device name")
        }
        Ok(Err(AuthError::StorageUnavailable | AuthError::UnknownDevice)) | Err(_) => unavailable(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceScopes {
    #[serde(default)]
    pub allow_write: Option<bool>,
    #[serde(default)]
    pub allow_approvals: Option<bool>,
}

/// `PATCH /api/remote/devices/{id}` for the desktop's own router. It is never mounted
/// on the remote listener: a device must not be able to edit a grant, its own included.
/// Answers with the updated `RemoteDeviceInfo`. The device's open socket and its next
/// request already act under the new scopes.
pub async fn patch_device_scopes(
    auth: RemoteAuthStore,
    device_id: String,
    scopes: DeviceScopes,
) -> Response {
    if scopes.allow_write.is_none() && scopes.allow_approvals.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "expected allow_write or allow_approvals",
        );
    }
    let update = move || {
        auth.update_device_scopes(&device_id, scopes.allow_write, scopes.allow_approvals)
    };
    match tokio::task::spawn_blocking(update).await {
        Ok(Ok(device)) => Json(device).into_response(),
        Ok(Err(AuthError::UnknownDevice)) => error(StatusCode::NOT_FOUND, "device not found"),
        _ => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "device storage unavailable",
        ),
    }
}

async fn shared_threads(s: &GatewayState) -> Vec<HarnessThreadSummary> {
    let mut threads = s.bridge.list_threads().await;
    threads.retain(|t| t.remote_shared);
    threads
}

async fn bootstrap(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
) -> Json<Value> {
    let (capabilities, cook_order, threads, recent_sessions, recent_cwds) = tokio::join!(
        s.bridge.capabilities(),
        s.bridge.cook_order(),
        shared_threads(&s),
        s.bridge.recent_sessions(),
        s.bridge.recent_cwds()
    );
    let mut alert_head = s.bridge.alert_head().await;
    let mut recent_alerts = s.bridge.recent_alerts().await;
    recent_alerts.retain(|alert| match &alert.target {
        MobileAlertTarget::Thread {
            thread_id,
            thread_epoch,
            ..
        } => threads.iter().any(|thread| {
            thread.thread_id == *thread_id
                && thread_epoch
                    .as_ref()
                    .is_none_or(|epoch| *epoch == thread.epoch)
        }),
        _ => true,
    });
    // A publish between the two bridge reads may already be in the returned tail.
    if let Some(last) = recent_alerts.last() {
        alert_head.seq = alert_head.seq.max(last.seq);
    }
    // The scopes can change after pairing. This is where the device learns its current ones.
    let device = json!({
        "device_id": device.device_id,
        "allow_write": device.allow_write,
        "allow_approvals": device.allow_approvals,
    });
    Json(json!({
        "capabilities": capabilities,
        "cook_order": cook_order,
        "threads": threads,
        "recent_sessions": recent_sessions,
        "recent_cwds": recent_cwds,
        "alert_head": alert_head,
        "recent_alerts": recent_alerts,
        "device": device,
    }))
}

fn quota_response<T: serde::Serialize>(result: Result<T, String>) -> Response {
    match result {
        Ok(data) => Json(data).into_response(),
        Err(reason) if reason == "unavailable" => unavailable(),
        Err(reason) if reason == "account_not_found" => {
            error(StatusCode::NOT_FOUND, "account not found")
        }
        Err(_) => error(StatusCode::CONFLICT, "quota action failed"),
    }
}

async fn quotas(State(s): State<GatewayState>, Query(q): Query<RemoteQuotasQuery>) -> Response {
    quota_response(s.bridge.quotas(q).await)
}

async fn refresh_quotas(
    State(s): State<GatewayState>,
    Payload(req): Payload<RemoteRefreshQuotasReq>,
) -> Response {
    quota_response(s.bridge.refresh_quotas(req).await)
}

async fn start_5h(
    State(s): State<GatewayState>,
    Payload(req): Payload<RemoteStart5hReq>,
) -> Response {
    quota_response(s.bridge.start_5h(req).await)
}

async fn activate_account(
    State(s): State<GatewayState>,
    Payload(req): Payload<RemoteActivateAccountReq>,
) -> Response {
    quota_response(s.bridge.activate_account(req).await)
}

async fn toggle_notifications(
    State(s): State<GatewayState>,
    Payload(req): Payload<RemoteToggleNotificationsReq>,
) -> Response {
    quota_response(s.bridge.toggle_notifications(req).await)
}

async fn recent_sessions(State(s): State<GatewayState>) -> Response {
    Json(s.bridge.recent_sessions().await).into_response()
}

/// A read-only transcript of one desktop session. An unknown provider, an unknown ID
/// and a session the bridge keeps private are indistinguishable to the device.
async fn session_transcript(
    State(s): State<GatewayState>,
    Path((provider, id)): Path<(String, String)>,
) -> Response {
    let not_found = || error(StatusCode::NOT_FOUND, "session not found");
    let Ok(provider) = serde_json::from_value::<Provider>(Value::String(provider)) else {
        return not_found();
    };
    match s.bridge.session_transcript(provider, &id).await {
        Ok(transcript) if transcript.provider == provider => Json(transcript).into_response(),
        _ => not_found(),
    }
}

async fn list_threads(State(s): State<GatewayState>) -> Json<Vec<HarnessThreadSummary>> {
    Json(shared_threads(&s).await)
}

async fn snapshot(State(s): State<GatewayState>, Path(id): Path<String>) -> Response {
    match s.bridge.get_snapshot(id.clone()).await {
        Some(snapshot) if snapshot.thread.remote_shared && snapshot.thread.thread_id == id => {
            Json(snapshot).into_response()
        }
        _ => error(StatusCode::NOT_FOUND, "thread_not_found"),
    }
}

fn command_failed(reason: &str) -> Response {
    match reason {
        "forbidden" | "thread_not_found" | "approval_not_pending" => {
            error(StatusCode::NOT_FOUND, "not found")
        }
        // The request asked for more than the device's scopes cover.
        "permission_denied" => error(StatusCode::FORBIDDEN, "access denied"),
        "approval_scope_required" => error(StatusCode::FORBIDDEN, "approval access required"),
        "api_credit_mode_desktop_only" => error(StatusCode::FORBIDDEN, "api_credit_mode_desktop_only"),
        "worktree_create_failed" => error(StatusCode::INTERNAL_SERVER_ERROR, "worktree_create_failed"),
        "not_a_git_repo" => error(StatusCode::BAD_REQUEST, "not_a_git_repo"),
        "git_repo_has_no_commits" => error(StatusCode::BAD_REQUEST, "git_repo_has_no_commits"),
        _ => error(StatusCode::CONFLICT, "command failed"),
    }
}

fn ack(result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)]
pub struct Create {
    pub provider: Provider,
    pub cwd: Option<String>,
    pub resume_id: Option<String>,
    #[serde(default)]
    pub continue_from: Option<ContinueFrom>,
    #[serde(default)]
    pub create_worktree: bool,
    pub settings: Option<ProviderSettings>,
    pub initial_prompt: Option<String>,
    pub command_id: String,
}

async fn create_thread(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Payload(p): Payload<Create>,
) -> Response {
    match s
        .bridge
        .create_thread_from_request(device, p)
        .await
    {
        Ok(thread) if thread.remote_shared => Json(thread).into_response(),
        Ok(_) => command_failed("thread_not_found"),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)]
struct Turn {
    attachments: Option<Vec<serde::de::IgnoredAny>>,
    prompt: String,
    settings: Option<ProviderSettings>,
    command_id: String,
}

async fn send_turn(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Path(id): Path<String>,
    Payload(p): Payload<Turn>,
) -> Response {
    if p.attachments.is_some_and(|items| !items.is_empty()) {
        return error(StatusCode::BAD_REQUEST, "attachments_unsupported");
    }
    match s
        .bridge
        .send_turn(device, id, p.prompt, p.settings, p.command_id)
        .await
    {
        Ok(turn_id) => Json(json!({"turn_id": turn_id})).into_response(),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)]
struct Steer {
    expected_turn_id: String,
    prompt: String,
    command_id: String,
}

async fn steer_turn(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Path(id): Path<String>,
    Payload(p): Payload<Steer>,
) -> Response {
    ack(s
        .bridge
        .steer_turn(device, id, p.expected_turn_id, p.prompt, p.command_id)
        .await)
}

#[derive(Deserialize)]
struct Interrupt {
    turn_id: Option<String>,
    command_id: String,
}

async fn interrupt_turn(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Path(id): Path<String>,
    Payload(p): Payload<Interrupt>,
) -> Response {
    ack(s
        .bridge
        .interrupt_turn(device, id, p.turn_id, p.command_id)
        .await)
}

async fn close_thread(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Path(id): Path<String>,
) -> Response {
    ack(s.bridge.close_thread(device, &id).await)
}

async fn resolve_approval(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    Path(id): Path<String>,
    Payload(p): Payload<ApprovalResolution>,
) -> Response {
    ack(s.bridge.resolve_approval(device, id, p).await)
}

#[derive(Deserialize)]
struct Activate {
    account_id: String,
}

async fn activate(State(s): State<GatewayState>, Payload(p): Payload<Activate>) -> Response {
    ack(s
        .bridge
        .activate_codex_account(p.account_id)
        .await
        .map(|_| ()))
}

async fn revoked(auth: &RemoteAuthStore, device_id: &str, mut rx: broadcast::Receiver<String>) {
    loop {
        match rx.recv().await {
            Ok(id) if id != device_id => continue,
            Err(broadcast::error::RecvError::Lagged(_)) if auth.is_active(device_id) => continue,
            _ => return,
        }
    }
}

async fn chat(
    State(s): State<GatewayState>,
    Extension(device): Extension<AuthenticatedDevice>,
    shutdown: Option<Extension<watch::Receiver<bool>>>,
    ws: WebSocketUpgrade,
) -> Response {
    // Subscribe before rechecking liveness to cover revocation between
    // middleware verification, the HTTP upgrade, and the bridge's first poll.
    let guard = s.auth.subscribe_revocations();
    let bridge_rx = guard.resubscribe();
    if !s.auth.is_active(&device.device_id) {
        return unauthorized();
    }
    let device_id = device.device_id.clone();
    ws.max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| async move {
            let _ws_guard = s.auth.track_ws_connection(&device_id);
            let bridge = s.bridge.handle_ws(socket, device, bridge_rx);
            tokio::pin!(bridge);
            tokio::select! {
                biased;
                () = stopped(shutdown.map(|s| s.0)) => {},
                () = revoked(&s.auth, &device_id, guard) => {
                    // The bridge hears the same revocation. Give it a moment to tell
                    // the client why (close code 4401) before the socket is dropped.
                    let _ = tokio::time::timeout(REVOCATION_GRACE, &mut bridge).await;
                },
                () = &mut bridge => {},
            }
        })
}
