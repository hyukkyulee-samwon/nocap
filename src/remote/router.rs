use super::{
    AuthenticatedDevice, RemoteAuthStore, RemoteBridge,
    auth::{AuthError, RateLimiter},
};
use axum::{
    Extension, Json, Router,
    extract::{
        ConnectInfo, DefaultBodyLimit, FromRequest, Path, Request, State, ws::WebSocketUpgrade,
    },
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chat_protocol::{ApprovalResolution, HarnessThreadSummary, Provider, ProviderSettings};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    future::pending,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, watch};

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
        .route("/api/remote/accounts/activate-codex", post(activate))
        .route_layer(middleware::from_fn(require_write));
    let approvals = Router::new()
        .route("/api/remote/approvals/{id}", post(resolve_approval))
        .route_layer(middleware::from_fn(require_approvals));
    let protected = Router::new()
        .route(
            "/api/remote/health",
            get(|| async { Json(json!({"ok": true})) }),
        )
        .route("/api/remote/bootstrap", get(bootstrap))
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

async fn limit_pairing(State(s): State<GatewayState>, req: Request, next: Next) -> Response {
    // A reverse proxy shares one transport-peer budget. Forwarding headers are untrusted.
    let ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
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
}

async fn pair(State(s): State<GatewayState>, Payload(p): Payload<Pair>) -> Response {
    match tokio::task::spawn_blocking(move || s.auth.redeem_invite(&p.code, &p.device_name)).await {
        Ok(Ok(issued)) => Json(issued).into_response(),
        Ok(Err(AuthError::Unauthorized)) => unauthorized(),
        Ok(Err(AuthError::InvalidDeviceName)) => {
            error(StatusCode::BAD_REQUEST, "invalid device name")
        }
        Ok(Err(AuthError::StorageUnavailable)) | Err(_) => unavailable(),
    }
}

async fn shared_threads(s: &GatewayState) -> Vec<HarnessThreadSummary> {
    let mut threads = s.bridge.list_threads().await;
    threads.retain(|t| t.remote_shared);
    threads
}

async fn bootstrap(State(s): State<GatewayState>) -> Json<Value> {
    let (capabilities, cook_order, threads) = tokio::join!(
        s.bridge.capabilities(),
        s.bridge.cook_order(),
        shared_threads(&s)
    );
    Json(json!({ "capabilities": capabilities, "cook_order": cook_order, "threads": threads }))
}

async fn list_threads(State(s): State<GatewayState>) -> Json<Vec<HarnessThreadSummary>> {
    Json(shared_threads(&s).await)
}

async fn snapshot(State(s): State<GatewayState>, Path(id): Path<String>) -> Response {
    match s.bridge.get_snapshot(id.clone()).await {
        Some(snapshot) if snapshot.thread.remote_shared && snapshot.thread.thread_id == id => {
            Json(snapshot).into_response()
        }
        _ => error(StatusCode::NOT_FOUND, "thread not found"),
    }
}

fn command_failed(reason: &str) -> Response {
    if matches!(
        reason,
        "forbidden" | "thread_not_found" | "approval_not_pending"
    ) {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    error(StatusCode::CONFLICT, "command failed")
}

fn ack(result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)]
struct Create {
    provider: Provider,
    cwd: Option<String>,
    resume_id: Option<String>,
    settings: Option<ProviderSettings>,
    initial_prompt: Option<String>,
    command_id: String,
}

async fn create_thread(State(s): State<GatewayState>, Payload(p): Payload<Create>) -> Response {
    match s
        .bridge
        .create_thread(
            p.provider,
            p.cwd,
            p.resume_id,
            p.settings,
            p.initial_prompt,
            p.command_id,
        )
        .await
    {
        Ok(thread) if thread.remote_shared => Json(thread).into_response(),
        Ok(_) => command_failed("thread_not_found"),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)]
struct Turn {
    prompt: String,
    settings: Option<ProviderSettings>,
    command_id: String,
}

async fn send_turn(
    State(s): State<GatewayState>,
    Path(id): Path<String>,
    Payload(p): Payload<Turn>,
) -> Response {
    match s
        .bridge
        .send_turn(id, p.prompt, p.settings, p.command_id)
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
    Path(id): Path<String>,
    Payload(p): Payload<Steer>,
) -> Response {
    ack(s
        .bridge
        .steer_turn(id, p.expected_turn_id, p.prompt, p.command_id)
        .await)
}

#[derive(Deserialize)]
struct Interrupt {
    turn_id: Option<String>,
    command_id: String,
}

async fn interrupt_turn(
    State(s): State<GatewayState>,
    Path(id): Path<String>,
    Payload(p): Payload<Interrupt>,
) -> Response {
    ack(s.bridge.interrupt_turn(id, p.turn_id, p.command_id).await)
}

async fn resolve_approval(
    State(s): State<GatewayState>,
    Path(id): Path<String>,
    Payload(p): Payload<ApprovalResolution>,
) -> Response {
    ack(s.bridge.resolve_approval(id, p).await)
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
            tokio::select! {
                biased;
                () = stopped(shutdown.map(|s| s.0)) => {},
                () = revoked(&s.auth, &device_id, guard) => {},
                () = async { s.bridge.handle_ws(socket, device, bridge_rx).await } => {},
            }
        })
}
