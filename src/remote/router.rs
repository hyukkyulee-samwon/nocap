use super::{AuthenticatedDevice, RemoteAuthStore, auth::{AuthError, RateLimiter}};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Path, Query, Request, State, ws::{WebSocket, WebSocketUpgrade}},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chat_protocol::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque, future::{Future, pending}, net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr}, pin::Pin,
    sync::{Arc, Mutex}, time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, broadcast, watch};

pub type BridgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
macro_rules! ready { ($v:expr) => { Box::pin(async move { $v }) }; }

/// Adapter supplying public projections, opaque handles, remote-sharing/workspace policy,
/// and per-device scope checks for mutations and inbound WebSocket commands.
pub trait RemoteBridge: Send + Sync + 'static {
    fn advertised_endpoints(&self) -> BridgeFuture<'_, Vec<String>> { ready!(Vec::new()) }
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>>;
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>>;
    fn alert_head(&self) -> BridgeFuture<'_, AlertCursor> { ready!(AlertCursor { stream_id: String::new(), seq: 0 }) }
    fn bot_decision_revision(&self) -> u64 { 0 }
    fn recent_alerts(&self) -> BridgeFuture<'_, Vec<MobileAlert>> { ready!(Vec::new()) }
    fn quotas(&self, _: RemoteQuotasQuery) -> BridgeFuture<'_, Result<RemoteQuotas, String>> { ready!(Err("unavailable".into())) }
    fn refresh_quotas(&self, _: RemoteRefreshQuotasReq) -> BridgeFuture<'_, Result<RemoteActionReply, String>> { ready!(Err("unavailable".into())) }
    fn start_5h(&self, _: RemoteStart5hReq) -> BridgeFuture<'_, Result<RemoteActionReply, String>> { ready!(Err("unavailable".into())) }
    fn activate_account(&self, _: AuthenticatedDevice, req: RemoteActivateAccountReq) -> BridgeFuture<'_, Result<RemoteActionReply, String>> {
        Box::pin(async move {
            if req.provider != Provider::Codex { return Err("unavailable".into()); }
            self.activate_codex_account(req.account_id).await?;
            Ok(RemoteActionReply { ok: true, message: None, quotas: None })
        })
    }
    fn toggle_notifications(&self, _: RemoteToggleNotificationsReq) -> BridgeFuture<'_, Result<RemoteActionReply, String>> { ready!(Err("unavailable".into())) }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>>;
    fn thread_snooze(&self, _: AuthenticatedDevice, _: String, _: Option<SnoozeRequest>) -> BridgeFuture<'_, Result<i64, String>> { ready!(Err("unsupported".into())) }
    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>>;
    fn message_receipt(&self, _: AuthenticatedDevice, _: String, _: String) -> BridgeFuture<'_, Result<Value, String>> {
        ready!(Err("thread_not_found".into()))
    }
    fn recent_sessions(&self) -> BridgeFuture<'_, Vec<RemoteRecentSession>> { ready!(Vec::new()) }
    fn normalize_search_query(&self, q: &str) -> String { q.to_owned() }
    fn search_sessions(&self, q: RemoteSessionSearchQuery) -> BridgeFuture<'_, RemoteSessionSearchReply> {
        ready!(RemoteSessionSearchReply { query: q.q, hits: Vec::new(), truncated: false })
    }
    fn recent_cwds(&self) -> BridgeFuture<'_, Vec<RecentWorkspace>> { ready!(Vec::new()) }
    fn session_transcript<'a>(&'a self, _provider: Provider, _id: &'a str) -> BridgeFuture<'a, Result<RemoteSessionTranscript, String>> { ready!(Err("not_found".into())) }
    fn session_swarm<'a>(&'a self, _provider: Provider, _id: &'a str) -> BridgeFuture<'a, Result<Value, (StatusCode, String)>> {
        ready!(Err((StatusCode::NOT_FOUND, "not_found".into())))
    }
    fn queue_session_prompt(&self, _device: AuthenticatedDevice, _provider: Provider, _id: String, _prompt: String) -> BridgeFuture<'_, Result<String, String>> { ready!(Err("unsupported".into())) }
    fn close_thread<'a>(&'a self, _device: AuthenticatedDevice, _thread_id: &'a str) -> BridgeFuture<'a, Result<(), String>> { ready!(Err("thread_not_found".into())) }
    #[allow(clippy::too_many_arguments)]
    fn create_thread(&self, device: AuthenticatedDevice, provider: Provider, cwd: Option<String>, resume_id: Option<String>, settings: Option<ProviderSettings>, initial_prompt: Option<String>, command_id: String) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>>;
    fn create_thread_from_request(&self, device: AuthenticatedDevice, r: Create) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        if r.create_worktree || r.continue_from.is_some() { return ready!(Err("unsupported_thread_options".into())); }
        self.create_thread(device, r.provider, r.cwd, r.resume_id, r.settings, r.initial_prompt, r.command_id)
    }
    fn send_turn(&self, device: AuthenticatedDevice, thread_id: String, prompt: String, settings: Option<ProviderSettings>, command_id: String) -> BridgeFuture<'_, Result<Option<String>, String>>;
    /// `attachment_ids` are opaque ids returned by [`RemoteBridge::upload_attachment`] (never local paths).
    fn send_turn_with_attachments(&self, device: AuthenticatedDevice, thread_id: String, prompt: String, settings: Option<ProviderSettings>, attachment_ids: Vec<String>, command_id: String) -> BridgeFuture<'_, Result<Option<String>, String>> {
        if !attachment_ids.is_empty() { return ready!(Err("attachments_unsupported".into())); }
        self.send_turn(device, thread_id, prompt, settings, command_id)
    }
    fn upload_attachment(&self, _device: AuthenticatedDevice, _upload: AttachmentUpload) -> BridgeFuture<'_, Result<AttachmentUploadResponse, String>> { ready!(Err("attachments_unsupported".into())) }
    fn upload_attachment_raw(&self, _device: AuthenticatedDevice, _upload: RawAttachmentUpload) -> BridgeFuture<'_, Result<AttachmentUploadResponse, String>> { ready!(Err("attachments_unsupported".into())) }
    fn get_attachment(&self, _device: AuthenticatedDevice, _id: String, _headers: HeaderMap) -> BridgeFuture<'_, Response> { ready!(error(StatusCode::NOT_FOUND, "attachment_not_found")) }
    fn steer_turn(&self, device: AuthenticatedDevice, thread_id: String, expected_turn_id: String, prompt: String, command_id: String) -> BridgeFuture<'_, Result<(), String>>;
    /// `attachment_ids` are opaque ids returned by [`RemoteBridge::upload_attachment`] (never local paths).
    fn steer_turn_with_attachments(&self, device: AuthenticatedDevice, thread_id: String, expected_turn_id: String, prompt: String, attachment_ids: Vec<String>, command_id: String) -> BridgeFuture<'_, Result<(), String>> {
        if !attachment_ids.is_empty() { return ready!(Err("attachments_unsupported".into())); }
        self.steer_turn(device, thread_id, expected_turn_id, prompt, command_id)
    }
    fn interrupt_turn(&self, device: AuthenticatedDevice, thread_id: String, turn_id: Option<String>, command_id: String) -> BridgeFuture<'_, Result<(), String>>;
    fn resolve_approval(&self, device: AuthenticatedDevice, approval_id: String, resolution: ApprovalResolution) -> BridgeFuture<'_, Result<(), String>>;
    fn relay_preview(&self, _device: AuthenticatedDevice, _req: RemoteRelayPreviewReq) -> BridgeFuture<'_, Result<RemoteRelayPreview, String>> { ready!(Err("unavailable".into())) }
    fn relay_execute(&self, _device: AuthenticatedDevice, _req: RemoteRelayExecuteReq) -> BridgeFuture<'_, Result<RemoteRelayExecuteReply, String>> { ready!(Err("unavailable".into())) }
    fn thread_recovery(&self, _thread_id: String) -> BridgeFuture<'_, Result<ThreadRecoveryContext, String>> { ready!(Err("thread_not_found".into())) }
    fn recover_thread(&self, _device: AuthenticatedDevice, _thread_id: String, _req: ThreadRecoverReq) -> BridgeFuture<'_, Result<ThreadRecoverReply, String>> { ready!(Err("unavailable".into())) }
    fn dismiss_thread_recovery(&self, _device: AuthenticatedDevice, _thread_id: String) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> { ready!(Err("unavailable".into())) }
    fn remote_bots(&self) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_runs(&self, _bot_id: String, _limit: Option<i64>) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_dry_run(&self, _bot_id: String) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_needs_you(&self, _status: Option<String>) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_run(&self, _device: AuthenticatedDevice, _bot_id: String) -> BridgeFuture<'_, Result<(StatusCode, Value), (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_create_chat_bot(&self, _device: AuthenticatedDevice, _thread: String, _draft: ChatBotDraft) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_toggle(&self, _device: AuthenticatedDevice, _bot_id: String, _enabled: bool) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn remote_bot_respond_needs_you(&self, _device: AuthenticatedDevice, _item_id: String, _action_id: String, _note: Option<String>) -> BridgeFuture<'_, Result<Value, (StatusCode, Value)>> {
        ready!(Err((StatusCode::SERVICE_UNAVAILABLE, json!({"error": "gateway unavailable"}))))
    }
    fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> { ready!(Err("unavailable".into())) }
    fn handle_ws(&self, socket: WebSocket, device: AuthenticatedDevice, revoke_rx: broadcast::Receiver<String>) -> BridgeFuture<'_, ()>;
    fn handle_ws_with_shutdown(&self, socket: WebSocket, device: AuthenticatedDevice, revoke_rx: broadcast::Receiver<String>, _shutdown: Option<watch::Receiver<bool>>) -> BridgeFuture<'_, ()> {
        self.handle_ws(socket, device, revoke_rx)
    }
    fn handle_ws_with_proxy(
        &self,
        socket: WebSocket,
        device: AuthenticatedDevice,
        revoke_rx: broadcast::Receiver<String>,
        shutdown: Option<watch::Receiver<bool>>,
        _proxied: ProxiedBy,
    ) -> BridgeFuture<'_, ()> {
        self.handle_ws_with_shutdown(socket, device, revoke_rx, shutdown)
    }
}

const WS_CLOSE_GRACE: Duration = Duration::from_millis(250);
const BODY_LIMIT: usize = 512 * 1024;
/// Base64 of a 50 MiB attachment plus JSON framing; only the upload route accepts it.
const ATTACHMENT_BODY_LIMIT: usize = (50usize << 20).div_ceil(3) * 4 + 16_384;

#[allow(dead_code)]
#[derive(Deserialize)]
pub struct AttachmentUpload { pub name: String, pub mime: String, pub data_base64: String }

#[allow(dead_code)]
pub struct RawAttachmentUpload { pub name: String, pub mime: String, pub bytes: Vec<u8> }

const QUEUE_RECEIPT_TTL: Duration = Duration::from_secs(20 * 60);
const QUEUE_RECEIPT_CAP: usize = 256;

type Digest32 = [u8; 32];
/// Reply of a queued prompt: `None` until it succeeds. Held locked while the prompt is being queued.
type QueueOutcome = Arc<AsyncMutex<Option<String>>>;

#[optimize(speed)]
fn digest_parts(parts: &[&str]) -> Digest32 {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

struct QueueReceipt { key: Digest32, request: Digest32, created: Instant, outcome: QueueOutcome }

/// Remembers recent queue commands (oldest first) so a retried request is not queued twice.
#[derive(Default)]
pub(super) struct QueueReceipts(Mutex<VecDeque<QueueReceipt>>);

impl QueueReceipts {
    /// Returns the shared outcome for this command, or `None` if its id already names a different request.
    fn claim(&self, key: Digest32, request: Digest32, now: Instant) -> Option<QueueOutcome> {
        let mut receipts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        receipts.retain(|r| now.saturating_duration_since(r.created) < QUEUE_RECEIPT_TTL);
        if let Some(receipt) = receipts.iter_mut().find(|r| r.key == key) {
            if receipt.request != request {
                // An attempt that failed and is no longer running does not reserve its id.
                let abandoned = Arc::strong_count(&receipt.outcome) == 1
                    && receipt.outcome.try_lock().is_ok_and(|outcome| outcome.is_none());
                if !abandoned { return None; }
                receipt.request = request;
            }
            return Some(receipt.outcome.clone());
        }
        while receipts.len() >= QUEUE_RECEIPT_CAP { receipts.pop_front(); }
        let outcome = QueueOutcome::default();
        receipts.push_back(QueueReceipt { key, request, created: now, outcome: outcome.clone() });
        Some(outcome)
    }
}

#[derive(Clone)]
struct GatewayState { auth: RemoteAuthStore, bridge: Arc<dyn RemoteBridge>, pairing: Arc<RateLimiter>, queue_receipts: Arc<QueueReceipts> }
type S = State<GatewayState>;
type Device = Extension<AuthenticatedDevice>;

#[cfg(test)]
pub fn build_remote_router(auth: RemoteAuthStore, bridge: Arc<dyn RemoteBridge>) -> Router {
    build_remote_router_with_receipts(auth, bridge, Arc::default())
}

pub(super) fn build_remote_router_with_receipts(auth: RemoteAuthStore, bridge: Arc<dyn RemoteBridge>, queue_receipts: Arc<QueueReceipts>) -> Router {
    let state = GatewayState { auth, bridge, pairing: Arc::new(RateLimiter::new(5, 60, Duration::from_secs(60))), queue_receipts };
    let writes = Router::new()
        .route("/api/remote/threads", post(create_thread))
        .route("/api/remote/threads/{id}/turns", post(send_turn))
        .route("/api/remote/attachments", post(upload_attachment).layer(DefaultBodyLimit::max(ATTACHMENT_BODY_LIMIT)))
        .route("/api/remote/threads/{id}/steer", post(steer_turn))
        .route("/api/remote/threads/{id}/interrupt", post(interrupt_turn))
        .route("/api/remote/threads/{id}/snooze", post(set_thread_snooze))
        .route("/api/remote/threads/{id}/recover", post(recover_thread))
        .route("/api/remote/threads/{id}/recovery/dismiss", post(dismiss_thread_recovery))
        .route("/api/remote/threads/{id}", delete(close_thread))
        .route("/api/remote/accounts/activate-codex", post(activate))
        .route("/api/remote/quotas/refresh", post(refresh_quotas))
        .route("/api/remote/quotas/start-5h", post(start_5h))
        .route("/api/remote/accounts/activate", post(activate_account))
        .route("/api/remote/notifications", post(toggle_notifications))
        .route("/api/remote/relay/preview", post(relay_preview))
        .route("/api/remote/relay/execute", post(relay_execute))
        .route("/api/remote/sessions/{provider}/{id}/queue", post(queue_session_prompt))
        .route("/api/remote/threads/{id}/bot", post(remote_create_chat_bot).layer(DefaultBodyLimit::max(64 * 1024)))
        .route("/api/remote/bots/{id}/run", post(remote_trigger_bot_run))
        .route("/api/remote/bots/{id}/toggle", post(remote_toggle_bot))
        .route_layer(middleware::from_fn(require_write));
    let approvals = Router::new()
        .route("/api/remote/approvals/{id}", post(resolve_approval))
        .route("/api/remote/bots/needs-you/{item_id}/respond", post(remote_respond_bot_needs_you))
        .route_layer(middleware::from_fn(require_approvals));
    let compressed_json = Router::new()
        .route("/api/remote/health", get(|| async { Json(json!({"ok": true})) }))
        .route("/api/remote/quotas", get(quotas))
        .route("/api/remote/bootstrap", get(bootstrap))
        .route("/api/remote/sessions", get(recent_sessions))
        .route("/api/remote/sessions/search", get(search_sessions))
        .route("/api/remote/sessions/{provider}/{id}", get(session_transcript))
        .route("/api/remote/sessions/{provider}/{id}/swarm", get(session_swarm))
        .route("/api/remote/threads", get(list_threads))
        .route("/api/remote/threads/{id}", get(snapshot))
        .route("/api/remote/threads/{id}/receipts/{cmd}", get(message_receipt))
        .route("/api/remote/threads/{id}/snooze", get(get_thread_snooze))
        .route("/api/remote/threads/{id}/checks", get(thread_checks))
        .route("/api/remote/threads/{id}/recovery", get(thread_recovery))
        .route("/api/remote/bots", get(remote_list_bots))
        .route("/api/remote/bots/needs-you", get(remote_list_bot_needs_you))
        .route("/api/remote/bots/{id}/runs", get(remote_list_bot_runs))
        .route("/api/remote/bots/{id}/dry-run", get(remote_dry_run_bot).post(remote_dry_run_bot))
        .merge(writes).merge(approvals)
        .layer(tower_http::compression::CompressionLayer::new().gzip(true));
    let protected = Router::new()
        .merge(compressed_json)
        .route("/api/remote/attachments/{id}", get(get_attachment))
        .route("/ws/chat", get(chat))
        .route_layer(middleware::from_fn(reject_origin))
        .route_layer(middleware::from_fn_with_state(state.clone(), authenticate));
    let pairing = Router::new()
        .route("/api/remote/pair", post(pair))
        .route("/api/remote/pair/viewer", post(pair_viewer))
        .route_layer(middleware::from_fn_with_state(state.clone(), limit_pairing))
        .route_layer(middleware::from_fn(reject_origin));
    protected.merge(pairing)
        .fallback(|| async { error(StatusCode::NOT_FOUND, "not found") })
        .method_not_allowed_fallback(|| async { error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed") })
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn(serve_request))
        .with_state(state)
}

fn error(status: StatusCode, message: &'static str) -> Response { (status, Json(json!({"error": message}))).into_response() }
fn unauthorized() -> Response { error(StatusCode::UNAUTHORIZED, "unauthorized") }
fn unavailable() -> Response { error(StatusCode::SERVICE_UNAVAILABLE, "gateway unavailable") }
fn json<T: Serialize>(value: T) -> Response { Json(value).into_response() }

async fn stopped(signal: Option<watch::Receiver<bool>>) {
    match signal { Some(mut rx) => drop(rx.wait_for(|v| *v).await), None => pending().await }
}

#[inline]
async fn reject_origin(req: Request, next: Next) -> Response {
    if req.headers().get_all(header::ORIGIN).iter().any(|v| !v.is_empty()) { return error(StatusCode::FORBIDDEN, "origin forbidden"); }
    next.run(req).await
}

#[inline]
async fn serve_request(req: Request, next: Next) -> Response {
    let shutdown = req.extensions().get::<watch::Receiver<bool>>().cloned();
    let mut res = tokio::select! { biased; () = stopped(shutdown) => unavailable(), res = next.run(req) => res };
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

#[inline]
async fn authenticate(State(s): S, mut req: Request, next: Next) -> Response {
    let mut values = req.headers().get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next().and_then(|v| v.to_str().ok()), values.next()) else { return unauthorized(); };
    let revocations = s.auth.subscribe_revocations();
    let Ok(device) = s.auth.verify_bearer(&[value]) else { return unauthorized(); };
    if req.method() == Method::HEAD { return error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"); }
    let device_id = device.device_id.clone();
    req.headers_mut().remove(header::AUTHORIZATION);
    req.extensions_mut().insert(device);
    tokio::select! { biased; () = revoked(&s.auth, &device_id, revocations) => unauthorized(), res = next.run(req) => res }
}

#[inline]
async fn require_write(Extension(d): Device, req: Request, next: Next) -> Response {
    if !d.allow_write { return error(StatusCode::FORBIDDEN, "write access required"); }
    next.run(req).await
}
#[inline]
async fn require_approvals(Extension(d): Device, req: Request, next: Next) -> Response {
    if !d.allow_approvals { return error(StatusCode::FORBIDDEN, "approval access required"); }
    next.run(req).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxiedBy { Direct, Cloudflare, TailscaleServe }

fn pairing_source(peer: IpAddr, proxied: ProxiedBy, headers: &HeaderMap) -> IpAddr {
    if !peer.is_loopback() { return peer; }
    let parse = |v: &HeaderValue| v.to_str().ok()?.trim().parse::<IpAddr>().ok();
    let forwarded = || headers.get_all("x-forwarded-for").iter().next_back()?.to_str().ok()?.rsplit(',').next()?.trim().parse().ok();
    let client = match proxied {
        ProxiedBy::Direct => None,
        ProxiedBy::Cloudflare => headers.get("cf-connecting-ip").and_then(parse).or_else(forwarded),
        ProxiedBy::TailscaleServe => forwarded(),
    };
    match client {
        Some(IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & (!0u128 << 64))),
        },
        Some(ip) => ip,
        None => peer,
    }
}

#[inline]
async fn limit_pairing(State(s): S, req: Request, next: Next) -> Response {
    let ext = req.extensions();
    let peer = ext.get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |p| p.0.ip());
    let proxied = ext.get::<ProxiedBy>().copied().unwrap_or(ProxiedBy::Direct);
    if !s.pairing.allow_at(pairing_source(peer, proxied, req.headers()), Instant::now()) {
        return error(StatusCode::TOO_MANY_REQUESTS, "too many pairing attempts");
    }
    next.run(req).await
}

struct Payload<T>(T);
impl<St: Send + Sync, T: DeserializeOwned> FromRequest<St> for Payload<T> {
    type Rejection = Response;
    async fn from_request(req: Request, state: &St) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(req, state).await.map(|Json(t)| Self(t)).map_err(|e| error(e.status(), "invalid request body"))
    }
}

#[derive(Deserialize)]
struct Pair {
    code: String, device_name: String,
    #[serde(default)] client_nonce: Option<String>,
    #[serde(default)] replace_device_id: Option<String>,
    #[serde(default)] replace_proof: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewerInvite { code: String }

async fn pair_viewer(State(s): S, Payload(p): Payload<ViewerInvite>) -> Response {
    match tokio::task::spawn_blocking(move || s.auth.redeem_viewer(&p.code)).await {
        Ok(Ok(issued)) => json(issued),
        Ok(Err(AuthError::Unauthorized)) => unauthorized(),
        _ => unavailable(),
    }
}

async fn pair(State(s): S, Payload(p): Payload<Pair>) -> Response {
    let redeem = move || s.auth.redeem_invite_with_options(&p.code, &p.device_name, p.client_nonce.as_deref(), p.replace_device_id.as_deref().zip(p.replace_proof.as_deref()));
    match tokio::task::spawn_blocking(redeem).await {
        Ok(Ok(issued)) => json(issued),
        Ok(Err(AuthError::Unauthorized)) => unauthorized(),
        Ok(Err(AuthError::InvalidDeviceName)) => error(StatusCode::BAD_REQUEST, "invalid device name"),
        Ok(Err(AuthError::StorageUnavailable | AuthError::UnknownDevice)) | Err(_) => unavailable(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceScopes { #[serde(default)] pub allow_write: Option<bool>, #[serde(default)] pub allow_approvals: Option<bool> }

/// `PATCH /api/remote/devices/{id}` for the local desktop router (never mounted remotely).
pub async fn patch_device_scopes(auth: RemoteAuthStore, device_id: String, scopes: DeviceScopes) -> Response {
    let DeviceScopes { allow_write, allow_approvals } = scopes;
    if allow_write.is_none() && allow_approvals.is_none() {
        return error(StatusCode::BAD_REQUEST, "expected allow_write or allow_approvals");
    }
    match tokio::task::spawn_blocking(move || auth.update_device_scopes(&device_id, allow_write, allow_approvals)).await {
        Ok(Ok(device)) => json(device),
        Ok(Err(AuthError::UnknownDevice)) => error(StatusCode::NOT_FOUND, "device not found"),
        _ => error(StatusCode::SERVICE_UNAVAILABLE, "device storage unavailable"),
    }
}

async fn shared_threads(s: &GatewayState) -> Vec<HarnessThreadSummary> {
    let mut threads = s.bridge.list_threads().await;
    threads.retain(|t| t.remote_shared);
    threads
}

#[optimize(speed)]
fn if_none_match(headers: &HeaderMap, current_etag: &str) -> bool {
    #[optimize(speed)]
    fn strip_weak(s: &str) -> &str {
        s.trim().trim_prefix("W/")
    }
    let current = strip_weak(current_etag);
    headers.get_all(header::IF_NONE_MATCH).iter().any(|val| {
        val.to_str().ok().is_some_and(|raw| {
            raw.split(',').map(str::trim).any(|cand| cand == "*" || strip_weak(cand) == current)
        })
    })
}

struct HashWriter(Sha256);

impl std::io::Write for HashWriter {
    #[inline]
    #[optimize(speed)]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

/// Built field by field from the grant, so a field added to `AuthenticatedDevice` later does not reach the phone by itself.
#[derive(Serialize)]
struct BootstrapDevice { allow_approvals: bool, allow_write: bool, device_id: String }

/// Serialized straight from the bridge's projections. A `serde_json::Value` of it would copy every key and string of
/// every thread, CLI session, alert and slash command again on each poll.
#[derive(Serialize)]
struct Bootstrap {
    alert_head: AlertCursor,
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_decision_revision: Option<u64>,
    capabilities: Vec<ProviderCapabilities>,
    cook_order: Vec<CookOrderProjection>,
    device: BootstrapDevice,
    endpoints: Vec<String>,
    recent_alerts: Vec<MobileAlert>,
    recent_cwds: Vec<RecentWorkspace>,
    recent_sessions: Vec<RemoteRecentSession>,
    threads: Vec<HarnessThreadSummary>,
}

/// Covers every field except `observed_at`. Probe timestamps advance every 30s even when nothing changed, and idle
/// 60s polls must still hit 304.
#[optimize(speed)]
fn bootstrap_etag(payload: &mut Bootstrap) -> String {
    let observed: Vec<String> = payload.capabilities.iter_mut().map(|c| std::mem::take(&mut c.observed_at)).collect();
    let mut writer = HashWriter(Sha256::new());
    let _ = serde_json::to_writer(&mut writer, &*payload);
    for (cap, at) in payload.capabilities.iter_mut().zip(observed) { cap.observed_at = at; }
    format!("W/\"{:x}\"", writer.0.finalize())
}

async fn bootstrap(State(s): S, Extension(device): Device, headers: HeaderMap) -> Response {
    let alerts = async { (s.bridge.alert_head().await, s.bridge.recent_alerts().await) };
    let (capabilities, cook_order, threads, recent_sessions, recent_cwds, (mut alert_head, mut recent_alerts), endpoints) = tokio::join!(
        s.bridge.capabilities(), s.bridge.cook_order(), shared_threads(&s),
        s.bridge.recent_sessions(), s.bridge.recent_cwds(), alerts, s.bridge.advertised_endpoints(),
    );
    recent_alerts.retain(|alert| match &alert.target {
        MobileAlertTarget::Thread { thread_id, thread_epoch, .. } => threads.iter().any(|t| {
            t.thread_id == *thread_id && thread_epoch.as_ref().is_none_or(|e| *e == t.epoch)
        }),
        _ => true,
    });
    if let Some(last) = recent_alerts.last() { alert_head.seq = alert_head.seq.max(last.seq); }
    let revision = s.bridge.bot_decision_revision();
    let mut payload = Bootstrap {
        bot_decision_revision: (revision != 0).then_some(revision),
        alert_head, capabilities, cook_order,
        device: BootstrapDevice { allow_approvals: device.allow_approvals, allow_write: device.allow_write, device_id: device.device_id },
        endpoints, recent_alerts, recent_cwds, recent_sessions, threads,
    };
    let etag = bootstrap_etag(&mut payload);
    let mut res = if if_none_match(&headers, &etag) { StatusCode::NOT_MODIFIED.into_response() } else { json(payload) };
    if let Ok(etag) = HeaderValue::from_str(&etag) { res.headers_mut().insert(header::ETAG, etag); }
    // The payload is per device. Naming Accept-Encoding here also keeps CompressionLayer from adding its own Vary.
    res.headers_mut().insert(header::VARY, HeaderValue::from_static("Authorization, Accept-Encoding"));
    res
}

fn quota_response<T: Serialize>(result: Result<T, String>) -> Response {
    match result {
        Ok(data) => json(data),
        Err(r) if r == "unavailable" => unavailable(),
        Err(r) if r == "account_not_found" => error(StatusCode::NOT_FOUND, "account not found"),
        Err(_) => error(StatusCode::CONFLICT, "quota action failed"),
    }
}

async fn quotas(State(s): S, Query(q): Query<RemoteQuotasQuery>) -> Response { quota_response(s.bridge.quotas(q).await) }

macro_rules! quota_actions {
    ($($name:ident: $req:ty),* $(,)?) => {$(
        async fn $name(State(s): S, Payload(req): Payload<$req>) -> Response { quota_response(s.bridge.$name(req).await) }
    )*};
}
quota_actions! {
    refresh_quotas: RemoteRefreshQuotasReq, start_5h: RemoteStart5hReq,
    toggle_notifications: RemoteToggleNotificationsReq,
}

async fn recent_sessions(State(s): S) -> Response { json(s.bridge.recent_sessions().await) }

#[derive(Deserialize, Default)]
struct SearchSessionsParams {
    #[serde(default)] scope: SessionSearchScope,
    #[serde(default)] q: String,
    #[serde(default)] provider: Option<String>,
    #[serde(default)] limit: Option<usize>,
}

async fn search_sessions(State(s): S, Query(p): Query<SearchSessionsParams>) -> Response {
    let q: String = s.bridge.normalize_search_query(p.q.trim()).into_chars().take(200).collect();
    if q.is_empty() {
        return json(RemoteSessionSearchReply { query: String::new(), hits: Vec::new(), truncated: false });
    }
    let provider = p.provider.as_deref().map(str::trim).filter(|v| !v.is_empty()).and_then(|v| match v.to_ascii_lowercase().as_str() {
        "codex" => Some(Provider::Codex),
        "claude" => Some(Provider::Claude),
        "antigravity" | "agy" => Some(Provider::Antigravity),
        _ => None,
    });
    let limit = Some(p.limit.unwrap_or(30).clamp(1, 50));
    json(s.bridge.search_sessions(RemoteSessionSearchQuery { q, provider, limit, scope: p.scope }).await)
}

async fn session_transcript(State(s): S, Path((provider, id)): Path<(String, String)>) -> Response {
    if let Ok(p) = serde_json::from_value::<Provider>(Value::String(provider))
        && let Ok(t) = s.bridge.session_transcript(p, &id).await
        && t.provider == p
    { return json(t); }
    error(StatusCode::NOT_FOUND, "session not found")
}

async fn session_swarm(State(s): S, Path((provider, id)): Path<(String, String)>) -> Response {
    let Ok(p) = serde_json::from_value::<Provider>(Value::String(provider)) else {
        return error(StatusCode::NOT_FOUND, "session not found");
    };
    match s.bridge.session_swarm(p, &id).await {
        Ok(val) => json(val),
        Err((status, msg)) => (status, Json(json!({ "error": msg }))).into_response(),
    }
}

#[derive(Deserialize)]
struct QueueSessionPromptReq { prompt: String, #[serde(default)] command_id: Option<String> }

fn queue_response(result: Result<String, String>) -> Response {
    match result {
        Ok(message) => json(json!({ "ok": true, "message": message })),
        Err(e) if e == "not_found" => error(StatusCode::NOT_FOUND, "session not found"),
        Err(e) if e == "unsupported" => error(StatusCode::BAD_REQUEST, "unsupported"),
        Err(e) => {
            let (code, message) = queue_failure(&e);
            (StatusCode::CONFLICT, Json(json!({ "ok": false, "code": code, "error": message }))).into_response()
        }
    }
}

/// The code and message a phone may see for a failed queue command. The reasons matched here are the fixed ones from
/// `sessions::queue_codex_prompt_for_session`. Any other reason can be Codex's stderr, with local paths or credentials.
fn queue_failure(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "codex CLI is not installed on this Mac" => ("codex_not_installed", "The Codex CLI is not installed on this Mac."),
        "codex queue timed out" => ("queue_timed_out", "Codex did not confirm the message in time."),
        _ => ("queue_failed", "Could not queue the message to Codex."),
    }
}

async fn queue_session_prompt(
    State(s): S,
    Extension(dev): Device,
    Path((provider, id)): Path<(String, String)>,
    Json(req): Json<QueueSessionPromptReq>,
) -> Response {
    let Ok(p) = serde_json::from_value::<Provider>(Value::String(provider.clone())) else {
        return error(StatusCode::BAD_REQUEST, "invalid provider");
    };
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() { return error(StatusCode::BAD_REQUEST, "empty_prompt"); }
    if prompt.chars().count() > 16_384 { return error(StatusCode::BAD_REQUEST, "prompt_too_long"); }
    let Some(command_id) = req.command_id.as_deref().map(str::trim).filter(|c| !c.is_empty()) else {
        return queue_response(s.bridge.queue_session_prompt(dev, p, id, prompt).await);
    };
    let key = digest_parts(&[&dev.device_id, command_id]);
    let request = digest_parts(&[&provider, &id, &prompt]);
    let Some(outcome) = s.queue_receipts.claim(key, request, Instant::now()) else {
        return command_failed("command_id_conflict");
    };
    // Detached from the connection: a phone that drops off mid-request and retries must find the first result.
    let queued = tokio::spawn(async move {
        let mut outcome = outcome.lock().await;
        if let Some(message) = outcome.as_ref() { return Ok(message.clone()); }
        // Outliving the connection must not mean outliving the pairing.
        let (revocations, device_id) = (s.auth.subscribe_revocations(), dev.device_id.clone());
        if !s.auth.is_active(&device_id) { return Err("not_found".into()); }
        let message = tokio::select! {
            biased;
            () = revoked(&s.auth, &device_id, revocations) => return Err("not_found".into()),
            queued = s.bridge.queue_session_prompt(dev, p, id, prompt) => queued?,
        };
        *outcome = Some(message.clone());
        Ok(message)
    }).await;
    match queued {
        Ok(result) => queue_response(result),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "command failed"),
    }
}

async fn list_threads(State(s): S) -> Json<Vec<HarnessThreadSummary>> { Json(shared_threads(&s).await) }

async fn message_receipt(State(s): S, Extension(d): Device, Path((id, cmd)): Path<(String, String)>) -> Response {
    match s.bridge.message_receipt(d, id, cmd).await {
        Ok(receipt) => ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(receipt)).into_response(),
        Err(e) => command_failed(&e),
    }
}

async fn thread_checks(State(s): S, Path(id): Path<String>) -> Response {
    match s.bridge.get_snapshot(id.clone()).await {
        Some(snap) if snap.thread.remote_shared && snap.thread.thread_id == id => json(evidence::completion_evidence(&snap)),
        _ => error(StatusCode::NOT_FOUND, "thread_not_found"),
    }
}

async fn snapshot(State(s): S, Path(id): Path<String>) -> Response {
    match s.bridge.get_snapshot(id.clone()).await {
        Some(snap) if snap.thread.remote_shared && snap.thread.thread_id == id => json(snap),
        _ => error(StatusCode::NOT_FOUND, "thread_not_found"),
    }
}

const ATTACHMENT_ERRORS: &[&str] = &[
    "attachments_unsupported", "slash_attachments_unsupported", "attachment_not_found", "attachment_not_allowed", "too_many_attachments",
    "unsupported_image_type", "attachment_content_mismatch", "attachment_too_large", "invalid_base64", "empty_attachment",
    "attachment_write_failed", "gif_unsupported_for_gemini",
];

fn command_failed(reason: &str) -> Response {
    use StatusCode as C;
    if let Some(&code) = ATTACHMENT_ERRORS.iter().find(|c| **c == reason) { return error(C::BAD_REQUEST, code); }
    match reason {
        "forbidden" | "thread_not_found" | "approval_not_pending" => error(C::NOT_FOUND, "not found"),
        "permission_denied" => error(C::FORBIDDEN, "access denied"),
        "approval_scope_required" => error(C::FORBIDDEN, "approval access required"),
        "api_credit_mode_desktop_only" => error(C::FORBIDDEN, "api_credit_mode_desktop_only"),
        "worktree_create_failed" => error(C::INTERNAL_SERVER_ERROR, "worktree_create_failed"),
        "not_a_git_repo" => error(C::BAD_REQUEST, "not_a_git_repo"),
        "git_repo_has_no_commits" => error(C::BAD_REQUEST, "git_repo_has_no_commits"),
        "preview_required" => error(C::BAD_REQUEST, "preview_required"),
        "preview_expired" => error(C::BAD_REQUEST, "preview_expired"),
        "preview_mismatch" => error(C::BAD_REQUEST, "preview_mismatch"),
        "same_provider" => error(C::BAD_REQUEST, "same_provider"),
        "command_id_required" => error(C::BAD_REQUEST, "command_id_required"),
        "prompt_too_long" => error(C::BAD_REQUEST, "prompt_too_long"),
        "command_id_conflict" => error(C::CONFLICT, "command_id_conflict"),
        "command_unconfirmed" => error(C::CONFLICT, "command_unconfirmed"),
        "receipt_store_unavailable" => error(C::SERVICE_UNAVAILABLE, "receipt_store_unavailable"),
        "target_protected_capacity" => error(C::CONFLICT, "target_protected_capacity"),
        "target_banked_reset_required" => error(C::CONFLICT, "target_banked_reset_required"),
        "target_not_ready" => error(C::CONFLICT, "target_not_ready"),
        "not_interrupted" => error(C::CONFLICT, "not_interrupted"),
        "turn_active" => error(C::CONFLICT, "turn_active"),
        "relay_dispatch_failed" => error(C::BAD_GATEWAY, "relay_dispatch_failed"),
        _ => error(C::CONFLICT, "command failed"),
    }
}

fn ack(result: Result<(), String>) -> Response {
    match result { Ok(()) => json(json!({"ok": true})), Err(e) => command_failed(&e) }
}

#[derive(Deserialize)]
pub struct Create {
    pub provider: Provider, pub cwd: Option<String>, pub resume_id: Option<String>,
    #[serde(default)] pub continue_from: Option<ContinueFrom>,
    #[serde(default)] pub create_worktree: bool,
    pub settings: Option<ProviderSettings>, pub initial_prompt: Option<String>, pub command_id: String,
}

async fn create_thread(State(s): S, Extension(d): Device, Payload(p): Payload<Create>) -> Response {
    match s.bridge.create_thread_from_request(d, p).await {
        Ok(t) if t.remote_shared => json(t),
        Ok(_) => command_failed("thread_not_found"),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize)] struct AttachmentId { id: String }
#[derive(Deserialize)] struct RemoteAttachment { #[serde(default)] id: Option<String>, #[serde(default)] path: Option<String> }
impl RemoteAttachment { fn into_id(self) -> String { self.id.filter(|s| !s.is_empty()).or(self.path).unwrap_or_default() } }
#[derive(Deserialize)] struct Turn { #[serde(default)] attachments: Option<Vec<AttachmentId>>, prompt: String, settings: Option<ProviderSettings>, command_id: String }
#[derive(Deserialize)] struct Steer { #[serde(default)] attachments: Option<Vec<RemoteAttachment>>, expected_turn_id: String, prompt: String, command_id: String }
#[derive(Deserialize)] struct Interrupt { turn_id: Option<String>, command_id: String }
#[derive(Deserialize)] struct Activate { account_id: String }

/// Upload ids are bare file names inside the private attachment directory; anything path-like is refused.
fn valid_attachment_id(id: &str) -> bool {
    (1..=180).contains(&id.len())
        && !id.starts_with('.')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[optimize(speed)]
fn percent_decode_utf8(input: &str) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

async fn send_turn(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<Turn>) -> Response {
    let ids: Vec<String> = p.attachments.unwrap_or_default().into_iter().map(|a| a.id).collect();
    if !ids.iter().all(|i| valid_attachment_id(i)) { return error(StatusCode::BAD_REQUEST, "attachment_not_allowed"); }
    match s.bridge.send_turn_with_attachments(d, id, p.prompt, p.settings, ids, p.command_id).await {
        Ok(turn_id) => json(json!({"turn_id": turn_id})),
        Err(e) => command_failed(&e),
    }
}

async fn relay_preview(State(s): S, Extension(d): Device, Payload(p): Payload<RemoteRelayPreviewReq>) -> Response {
    match s.bridge.relay_preview(d, p).await {
        Ok(preview) => json(preview),
        Err(e) => command_failed(&e),
    }
}

async fn relay_execute(State(s): S, Extension(d): Device, Payload(p): Payload<RemoteRelayExecuteReq>) -> Response {
    match s.bridge.relay_execute(d, p).await {
        Ok(reply) => json(reply),
        Err(e) => command_failed(&e),
    }
}
#[derive(Deserialize)]
pub struct SnoozeRequest {
    pub epoch: String,
    pub minutes: u16,
    pub expected_until_ms: i64,
}

fn snooze_response(result: Result<i64, String>) -> Response {
    match result {
        Ok(until) => json(json!({ "until_ms": until })),
        Err(e) if e == "snooze_changed" => error(StatusCode::CONFLICT, "snooze_changed"),
        Err(e) if e == "session_notifications_disabled" => error(StatusCode::CONFLICT, "session_notifications_disabled"),
        Err(e) if e == "invalid_snooze" => error(StatusCode::BAD_REQUEST, "invalid_snooze"),
        Err(e) => command_failed(&e),
    }
}
async fn get_thread_snooze(State(s): S, Extension(d): Device, Path(id): Path<String>) -> Response {
    snooze_response(s.bridge.thread_snooze(d, id, None).await)
}
async fn set_thread_snooze(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<SnoozeRequest>) -> Response {
    snooze_response(s.bridge.thread_snooze(d, id, Some(p)).await)
}

async fn thread_recovery(State(s): S, Path(id): Path<String>) -> Response {
    match s.bridge.thread_recovery(id.clone()).await {
        Ok(ctx) if ctx.thread_id == id => json(ctx),
        Ok(_) => command_failed("thread_not_found"),
        Err(e) => command_failed(&e),
    }
}
async fn recover_thread(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<ThreadRecoverReq>) -> Response {
    if p.prompt.as_deref().is_some_and(|pr| pr.trim().chars().count() > 16_384) {
        return error(StatusCode::BAD_REQUEST, "prompt_too_long");
    }
    match s.bridge.recover_thread(d, id, p).await {
        Ok(reply) => json(reply),
        Err(e) => command_failed(&e),
    }
}
async fn dismiss_thread_recovery(State(s): S, Extension(d): Device, Path(id): Path<String>) -> Response {
    match s.bridge.dismiss_thread_recovery(d, id).await {
        Ok(thread) if thread.remote_shared => json(json!({ "ok": true, "thread": thread })),
        Ok(_) => command_failed("thread_not_found"),
        Err(e) => command_failed(&e),
    }
}

#[derive(Deserialize, Default)]
struct RemoteBotRunsParams { #[serde(default)] limit: Option<i64> }
#[derive(Deserialize, Default)]
struct RemoteBotNeedsYouParams { #[serde(default)] status: Option<String> }
#[derive(Deserialize)]
struct RemoteBotToggleReq { enabled: bool }
#[derive(Deserialize)]
struct RemoteBotRespondNeedsYouReq { action_id: String, #[serde(default)] note: Option<String> }

fn bot_bridge_response(res: Result<Value, (StatusCode, Value)>) -> Response {
    match res {
        Ok(val) => json(val),
        Err((status, body)) => (status, Json(body)).into_response(),
    }
}

async fn remote_list_bots(State(s): S) -> Response {
    bot_bridge_response(s.bridge.remote_bots().await)
}
async fn remote_list_bot_runs(State(s): S, Path(id): Path<String>, Query(q): Query<RemoteBotRunsParams>) -> Response {
    bot_bridge_response(s.bridge.remote_bot_runs(id, q.limit).await)
}
async fn remote_dry_run_bot(State(s): S, Path(id): Path<String>) -> Response {
    bot_bridge_response(s.bridge.remote_bot_dry_run(id).await)
}
async fn remote_list_bot_needs_you(State(s): S, Query(q): Query<RemoteBotNeedsYouParams>) -> Response {
    bot_bridge_response(s.bridge.remote_bot_needs_you(q.status).await)
}
async fn remote_trigger_bot_run(State(s): S, Extension(d): Device, Path(id): Path<String>) -> Response {
    match s.bridge.remote_bot_run(d, id).await {
        Ok((status, body)) => (status, Json(body)).into_response(),
        Err((status, body)) => (status, Json(body)).into_response(),
    }
}
/// A phone can save a reviewed prompt in a shared chat. Paths, credentials, permissions
/// and activation are deliberately absent from this wire format.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatBotDraft {
    pub epoch: String,
    pub provider: Provider,
    pub name: String,
    pub prompt: String,
    pub every_mins: Option<u32>,
    #[serde(default)]
    pub match_daily_limit: bool,
}

async fn remote_create_chat_bot(
    State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(draft): Payload<ChatBotDraft>,
) -> Response {
    if !d.allow_approvals { return error(StatusCode::FORBIDDEN, "approval access required"); }
    bot_bridge_response(s.bridge.remote_create_chat_bot(d, id, draft).await)
}

async fn remote_toggle_bot(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<RemoteBotToggleReq>) -> Response {
    bot_bridge_response(s.bridge.remote_bot_toggle(d, id, p.enabled).await)
}
async fn remote_respond_bot_needs_you(
    State(s): S,
    Extension(d): Device,
    Path(item_id): Path<String>,
    Payload(p): Payload<RemoteBotRespondNeedsYouReq>,
) -> Response {
    bot_bridge_response(s.bridge.remote_bot_respond_needs_you(d, item_id, p.action_id, p.note).await)
}
fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
        .unwrap_or(false)
}

async fn upload_attachment(State(s): S, Extension(d): Device, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    use StatusCode as C;
    // A named body is the file itself, even when the file is JSON; only unnamed JSON is the legacy envelope.
    let res = if !headers.contains_key("x-attachment-name") && is_json_content_type(&headers) {
        let Ok(p) = serde_json::from_slice::<AttachmentUpload>(&body) else {
            return error(C::BAD_REQUEST, "invalid request body");
        };
        s.bridge.upload_attachment(d, p).await
    } else {
        let name = headers
            .get("x-attachment-name")
            .and_then(|v| v.to_str().ok())
            .map(percent_decode_utf8)
            .unwrap_or_default();
        let mime = headers
            .get("x-attachment-mime")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.trim().is_empty())
            .or_else(|| headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()))
            .unwrap_or("")
            .to_owned();
        s.bridge.upload_attachment_raw(d, RawAttachmentUpload { name, mime, bytes: Vec::from(body) }).await
    };
    match res {
        Ok(f) => {
            let id = f.id.unwrap_or_else(|| f.path.rsplit('/').next().unwrap_or_default().to_owned());
            let mut obj = serde_json::json!({"id": id, "name": f.name, "size": f.size});
            if let Some(m) = f.mime { obj["mime"] = serde_json::json!(m); }
            if let Some(k) = f.kind { obj["kind"] = serde_json::json!(k); }
            json(obj)
        }
        Err(e) => match ATTACHMENT_ERRORS.iter().find(|c| **c == e) {
            Some(&c @ ("unsupported_image_type" | "attachment_content_mismatch")) => error(C::UNSUPPORTED_MEDIA_TYPE, c),
            Some(&c @ "attachment_too_large") => error(C::PAYLOAD_TOO_LARGE, c),
            Some(&c @ "attachment_write_failed") => error(C::INTERNAL_SERVER_ERROR, c),
            Some(&c) => error(C::BAD_REQUEST, c),
            None => error(C::INTERNAL_SERVER_ERROR, "attachment_write_failed"),
        },
    }
}

async fn get_attachment(State(s): S, Extension(d): Device, Path(id): Path<String>, headers: HeaderMap) -> Response {
    if !valid_attachment_id(&id) { return error(StatusCode::BAD_REQUEST, "attachment_not_allowed"); }
    s.bridge.get_attachment(d, id, headers).await
}
async fn steer_turn(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<Steer>) -> Response {
    let ids: Vec<String> = p.attachments.unwrap_or_default().into_iter().map(RemoteAttachment::into_id).collect();
    if !ids.iter().all(|i| valid_attachment_id(i)) { return error(StatusCode::BAD_REQUEST, "attachment_not_allowed"); }
    ack(s.bridge.steer_turn_with_attachments(d, id, p.expected_turn_id, p.prompt, ids, p.command_id).await)
}
async fn interrupt_turn(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<Interrupt>) -> Response {
    ack(s.bridge.interrupt_turn(d, id, p.turn_id, p.command_id).await)
}
async fn close_thread(State(s): S, Extension(d): Device, Path(id): Path<String>) -> Response { ack(s.bridge.close_thread(d, &id).await) }
async fn resolve_approval(State(s): S, Extension(d): Device, Path(id): Path<String>, Payload(p): Payload<ApprovalResolution>) -> Response {
    ack(s.bridge.resolve_approval(d, id, p).await)
}
async fn activate_account(State(s): S, Extension(dev): Device, Payload(req): Payload<RemoteActivateAccountReq>) -> Response {
    quota_response(s.bridge.activate_account(dev, req).await)
}
async fn activate(State(s): S, Extension(dev): Device, Payload(p): Payload<Activate>) -> Response {
    ack(s.bridge.activate_account(dev, RemoteActivateAccountReq { provider: Provider::Codex, account_id: p.account_id }).await.map(drop))
}

async fn revoked(auth: &RemoteAuthStore, device_id: &str, mut rx: broadcast::Receiver<String>) {
    loop {
        match rx.recv().await {
            Ok(id) if id != device_id => {}
            Err(broadcast::error::RecvError::Lagged(_)) if auth.is_active(device_id) => {}
            _ => return,
        }
    }
}

async fn chat(
    State(s): S,
    Extension(device): Device,
    shutdown: Option<Extension<watch::Receiver<bool>>>,
    proxied: Option<Extension<ProxiedBy>>,
    ws: WebSocketUpgrade,
) -> Response {
    let guard = s.auth.subscribe_revocations();
    let bridge_rx = guard.resubscribe();
    if !s.auth.is_active(&device.device_id) { return unauthorized(); }
    let device_id = device.device_id.clone();
    let proxied = proxied.map_or(ProxiedBy::Direct, |p| p.0);
    ws.max_message_size(BODY_LIMIT).max_frame_size(BODY_LIMIT).on_upgrade(move |socket| async move {
        let _ws_guard = s.auth.track_ws_connection(&device_id);
        let shutdown = shutdown.map(|s| s.0);
        let bridge = s.bridge.handle_ws_with_proxy(socket, device, bridge_rx, shutdown.clone(), proxied);
        tokio::pin!(bridge);
        tokio::select! {
            biased;
            () = stopped(shutdown.clone()) => {},
            () = revoked(&s.auth, &device_id, guard) => {},
            () = &mut bridge => return,
        }
        // Keep the gateway's receiver alive until the bridge flushes its close
        // frame, so the sidecar isn't torn down under the upgraded connection.
        let _ = tokio::time::timeout(WS_CLOSE_GRACE, &mut bridge).await;
        drop(shutdown);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse<T: DeserializeOwned>(v: Value) -> T { serde_json::from_value(v).unwrap() }

    /// A read-only phone and one shared chat that moved from Codex to Claude.
    fn payload() -> Bootstrap {
        Bootstrap {
            alert_head: AlertCursor { stream_id: "s1".into(), seq: 1 },
            bot_decision_revision: None,
            capabilities: vec![parse(json!({
                "provider": "claude", "available": true, "surface": "claude_stream_json", "supports_streaming": true,
                "supports_steer": true, "supports_interrupt": true, "supports_approvals": true, "supports_live_settings": true,
                "observed_at": "2026-12-23T01:00:00Z",
            }))],
            cook_order: Vec::new(),
            device: BootstrapDevice { allow_approvals: false, allow_write: false, device_id: "phone".into() },
            endpoints: Vec::new(),
            recent_alerts: Vec::new(),
            recent_cwds: Vec::new(),
            recent_sessions: Vec::new(),
            threads: vec![parse(json!({
                "thread_id": "t1", "provider": "claude", "title": "chat", "status": "running", "settings": { "provider": "claude" },
                "epoch": "e1", "last_seq": 7, "updated_at": "now", "remote_shared": true,
                "cli_sessions": [{ "provider": "codex", "settings": { "provider": "codex" }, "seen_item_id": "i1" }],
            }))],
        }
    }

    #[test]
    fn bootstrap_etag_ignores_observed_at_and_matches_weak_or_strong_headers() {
        let (mut p1, mut p2, mut p3) = (payload(), payload(), payload());
        p2.capabilities[0].observed_at = "2026-12-23T01:01:00Z".into();
        p3.capabilities[0].available = false;
        let (e1, e2, e3) = (bootstrap_etag(&mut p1), bootstrap_etag(&mut p2), bootstrap_etag(&mut p3));
        assert_eq!(e1, e2);
        assert_ne!(e1, e3);
        assert_eq!(p2.capabilities[0].observed_at, "2026-12-23T01:01:00Z", "the body still carries the probe time");

        let mut h = HeaderMap::new();
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&e1).unwrap());
        assert!(if_none_match(&h, &e2));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_str(e1.trim_prefix("W/")).unwrap());
        assert!(if_none_match(&h, &e2));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(if_none_match(&h, &e3));
    }

    #[test]
    fn bootstrap_etag_changes_with_every_section() {
        let changes: &[fn(&mut Bootstrap)] = &[
            |p| p.threads[0].last_seq += 1,
            |p| p.threads[0].cli_sessions[0].seen_item_id = Some("i2".into()),
            |p| p.threads[0].cli_sessions.clear(),
            |p| p.threads.clear(),
            |p| p.capabilities[0].cli_version = Some("2.0.0".into()),
            |p| p.cook_order.push(parse(json!({
                "rank": 1, "account_id": "a1", "provider": "claude", "label": "", "tier_label": "", "urgency": "", "headline": "",
            }))),
            |p| p.recent_sessions.push(parse(json!({ "id": "n1", "provider": "claude", "title": "", "resume_id": "r1" }))),
            |p| p.recent_cwds.push(parse(json!({ "path": "/work", "provider": "claude" }))),
            |p| p.recent_alerts.push(parse(json!({
                "stream_id": "s1", "seq": 1, "id": "a1", "created_at_ms": 0, "category": "quota_reset",
                "title": "", "body": "", "target": { "kind": "quotas" },
            }))),
            |p| p.alert_head.seq += 1,
            |p| p.bot_decision_revision = Some(1),
            |p| p.endpoints.push("https://fixture.invalid".into()),
            |p| p.device.allow_write = true,
            |p| p.device.allow_approvals = true,
            |p| p.device.device_id = "tablet".into(),
        ];
        let mut seen = std::collections::HashSet::from([bootstrap_etag(&mut payload())]);
        for (i, change) in changes.iter().enumerate() {
            let mut p = payload();
            change(&mut p);
            assert!(seen.insert(bootstrap_etag(&mut p)), "change {i} did not produce a new ETag");
        }
    }

    #[test]
    fn bootstrap_body_keeps_its_wire_shape() {
        let body: Value = serde_json::from_str(&serde_json::to_string(&payload()).unwrap()).unwrap();
        let sections: Vec<_> = body.as_object().unwrap().keys().collect();
        assert_eq!(sections, [
            "alert_head", "capabilities", "cook_order", "device", "endpoints", "recent_alerts", "recent_cwds", "recent_sessions", "threads",
        ]);
        assert_eq!(body["device"], json!({ "device_id": "phone", "allow_write": false, "allow_approvals": false }));
        // The CLI this chat left stays listed, and unset options stay absent instead of turning into null.
        assert_eq!(body["threads"], json!([{
            "thread_id": "t1", "provider": "claude", "title": "chat", "status": "running", "settings": { "provider": "claude" },
            "pending_approval_count": 0, "epoch": "e1", "last_seq": 7, "updated_at": "now", "remote_shared": true,
            "cli_sessions": [{ "provider": "codex", "settings": { "provider": "codex" }, "seen_item_id": "i1" }],
        }]));
    }

    #[tokio::test]
    async fn queue_replies_never_carry_codex_error_text() {
        let failed = |code: &str, message: &str| json!({ "ok": false, "code": code, "error": message });
        let generic = failed("queue_failed", "Could not queue the message to Codex.");
        let cases = [
            (Ok("queued"), StatusCode::OK, json!({ "ok": true, "message": "queued" })),
            (Err("not_found"), StatusCode::NOT_FOUND, json!({ "error": "session not found" })),
            (Err("unsupported"), StatusCode::BAD_REQUEST, json!({ "error": "unsupported" })),
            (Err("codex CLI is not installed on this Mac"), StatusCode::CONFLICT,
                failed("codex_not_installed", "The Codex CLI is not installed on this Mac.")),
            (Err("codex queue timed out"), StatusCode::CONFLICT,
                failed("queue_timed_out", "Codex did not confirm the message in time.")),
            // Whole-body equality below shows that nothing of the reason gets through.
            (Err("Error: cannot read /Users/x/.codex token=abc"), StatusCode::CONFLICT, generic.clone()),
            (Err("codex queue spawn failed: /Users/x/bin/codex"), StatusCode::CONFLICT, generic),
        ];
        for (result, status, body) in cases {
            let res = queue_response(result.map(str::to_owned).map_err(str::to_owned));
            assert_eq!(res.status(), status, "{result:?}");
            let bytes = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), body, "{result:?}");
        }
    }

    struct SwarmBridge;
    impl RemoteBridge for SwarmBridge {
        fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> { ready!(Vec::new()) }
        fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> { ready!(Vec::new()) }
        fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> { ready!(Vec::new()) }
        fn get_snapshot(&self, _: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> { ready!(None) }
        fn create_thread(&self, _: AuthenticatedDevice, _: Provider, _: Option<String>, _: Option<String>, _: Option<ProviderSettings>, _: Option<String>, _: String) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> { ready!(Err("unsupported".into())) }
        fn send_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: Option<ProviderSettings>, _: String) -> BridgeFuture<'_, Result<Option<String>, String>> { ready!(Err("unsupported".into())) }
        fn steer_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: String, _: String) -> BridgeFuture<'_, Result<(), String>> { ready!(Err("unsupported".into())) }
        fn interrupt_turn(&self, _: AuthenticatedDevice, _: String, _: Option<String>, _: String) -> BridgeFuture<'_, Result<(), String>> { ready!(Err("unsupported".into())) }
        fn resolve_approval(&self, _: AuthenticatedDevice, _: String, _: ApprovalResolution) -> BridgeFuture<'_, Result<(), String>> { ready!(Err("unsupported".into())) }
        fn handle_ws(&self, _: WebSocket, _: AuthenticatedDevice, _: broadcast::Receiver<String>) -> BridgeFuture<'_, ()> { ready!(()) }
        fn session_swarm<'a>(&'a self, provider: Provider, id: &'a str) -> BridgeFuture<'a, Result<Value, (StatusCode, String)>> {
            let id = id.to_owned();
            Box::pin(async move {
                if provider != Provider::Antigravity || id != "coord-1" {
                    return Err((StatusCode::NOT_FOUND, "not_found".into()));
                }
                Ok(json!({
                    "available": true,
                    "swarm_id": id,
                    "title": "Mobile Swarm",
                    "head": 2,
                    "members": [
                        { "name": "coordinator", "conversation_id": "coord-1", "role": "coordinator", "state": "waiting", "killed": false, "last_read_seq": 2 }
                    ],
                    "board": [
                        { "seq": 1, "agent": "coordinator", "text": "Kickoff", "mentions": [] }
                    ],
                    "screenshots": []
                }))
            })
        }
    }

    #[tokio::test]
    async fn remote_session_swarm_requires_auth_and_returns_snapshot() {
        use axum::{body::{Body, to_bytes}, extract::Request};
        async fn dispatch<S: axum::ServiceExt<Request>>(r: &mut S, req: Request) -> S::Response
        where S::Error: std::fmt::Debug { r.call(req).await.unwrap() }

        let auth = RemoteAuthStore::new();
        let phone = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, false, false).code, "Phone").unwrap();
        let mut service = build_remote_router(auth, Arc::new(SwarmBridge)).into_service::<Body>();

        let unauth = Request::get("/api/remote/sessions/antigravity/coord-1/swarm")
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(&mut service, unauth).await.status(), StatusCode::UNAUTHORIZED);

        let authed = Request::get("/api/remote/sessions/antigravity/coord-1/swarm")
            .header(header::AUTHORIZATION, format!("Bearer {}", phone.bearer_token))
            .body(Body::empty()).unwrap();
        let reply = dispatch(&mut service, authed).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 16_384).await.unwrap()).unwrap();
        assert_eq!(body["available"], json!(true));
        assert_eq!(body["swarm_id"], json!("coord-1"));
        assert_eq!(body["title"], json!("Mobile Swarm"));
        assert_eq!(body["members"][0]["name"], json!("coordinator"));
        assert_eq!(body["board"][0]["text"], json!("Kickoff"));

        let wrong_provider = Request::get("/api/remote/sessions/codex/coord-1/swarm")
            .header(header::AUTHORIZATION, format!("Bearer {}", phone.bearer_token))
            .body(Body::empty()).unwrap();
        assert_eq!(dispatch(&mut service, wrong_provider).await.status(), StatusCode::NOT_FOUND);
    }
}
