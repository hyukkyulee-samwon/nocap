use std::{
    collections::{HashMap, HashSet},
    future::{Future, pending},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, Weak, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use chat_protocol::{
    HarnessEvent, PROTOCOL_VERSION, Provider, RemoteActivateAccountReq, RemoteRefreshQuotasReq,
    RemoteSessionDelta, RemoteSessionTranscript, RemoteStart5hReq, RemoteToggleNotificationsReq,
    SubscribeTarget, ThreadSnapshot, WsClientMsg, WsServerMsg,
};
use futures_util::{FutureExt, SinkExt, StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    runtime::{Builder, Runtime},
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls, connect_async,
    tungstenite::{Bytes, Error as WsError, Message, client::IntoClientRequest, error::TlsError as WsTlsError, http::{HeaderValue, header::AUTHORIZATION}},
};
use url::{Host, Url};
use crate::{
    pairing_proof::pairing_replace_proof,
    reconnect::{BackoffPolicy, DisconnectReason, should_retry},
    state::{ConnectionStatus, MobileStateStore, RemoteBootstrap},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEndpoints { pub http_base: String, pub ws_url: String }

pub fn validate_endpoint_url(endpoint: &str) -> Result<NormalizedEndpoints, String> {
    let mut url = Url::parse(endpoint.trim()).map_err(|_| "Invalid endpoint URL")?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err("Endpoint cannot include user information, a query, or a fragment".into());
    }
    let host = url.host().ok_or("Endpoint requires a host")?;
    let ws_scheme = match url.scheme() {
        "https" => "wss",
        "http" => {
            let local = match host {
                Host::Domain(name) => name == "localhost",
                Host::Ipv6(ip) => ip.is_loopback(),
                Host::Ipv4(ip) => { let [a, b, ..] = ip.octets(); ip.is_loopback() || ip == Ipv4Addr::new(10, 0, 2, 2) || (a == 100 && (64..128).contains(&b)) }
            };
            if !local { return Err("Cleartext HTTP requires loopback, the emulator host, or a Tailscale address".into()); }
            "ws"
        }
        _ => return Err("Endpoint requires HTTP or HTTPS".into()),
    };
    let http_base = url.as_str().trim_end_matches('/').to_string();
    url.set_scheme(ws_scheme).map_err(|_| "Invalid WebSocket endpoint")?;
    Ok(NormalizedEndpoints { ws_url: format!("{}/ws/chat", url.as_str().trim_end_matches('/')), http_base })
}

pub(crate) fn normalize_endpoints<'a>(lines: impl IntoIterator<Item = &'a str>) -> Result<Vec<NormalizedEndpoints>, String> {
    let mut candidates = Vec::new();
    let mut first_error = None;
    for line in lines.into_iter().map(str::trim).filter(|s| !s.is_empty()) {
        match validate_endpoint_url(line) {
            Ok(urls) => if !candidates.contains(&urls) { candidates.push(urls); },
            Err(error) => { first_error.get_or_insert(error); }
        }
    }
    if candidates.is_empty() { return Err(first_error.unwrap_or_else(|| "Invalid endpoint URL".into())); }
    Ok(candidates)
}

type OnChange = Arc<dyn Fn(u64) + Send + Sync>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollError { Unauthorized, Unavailable }
#[derive(Debug)]
enum BootstrapOutcome { Updated(Box<RemoteBootstrap>), Unchanged }
type Polled = Result<BootstrapOutcome, PollError>;
type BootstrapFetch = Pin<Box<dyn Future<Output = Polled> + Send>>;
type BootstrapSource = dyn Fn() -> BootstrapFetch + Send + Sync;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a foreground dial may stay unanswered before the next paired address is tried beside it.
const SPARE_DIAL_DELAY: Duration = Duration::from_millis(500);
const PING_INTERVAL: Duration = Duration::from_secs(45);
const IDLE_TIMEOUT: Duration = Duration::from_secs(105);
const BG_PROXIED_IDLE_TIMEOUT: Duration = Duration::from_secs(210);
const BG_DIRECT_PING_INTERVAL: Duration = Duration::from_secs(210);
const BG_DIRECT_IDLE_TIMEOUT: Duration = Duration::from_secs(450);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const BOOTSTRAP_INTERVAL: Duration = Duration::from_secs(6);
const BOOTSTRAP_IDLE_INTERVAL: Duration = Duration::from_secs(60);
const GAP_REPAIR_DELAY: Duration = Duration::from_millis(500);
const WAKE_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const DOH_URL: &str = "https://cloudflare-dns.com/dns-query";
const DOH_TIMEOUT: Duration = Duration::from_secs(6);
const PIN_TTL: Duration = Duration::from_secs(120);
const PAIR_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(6);
const PAIR_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(1_000), Duration::from_millis(1_500), Duration::from_millis(2_000),
    Duration::from_millis(2_000), Duration::from_millis(2_500),
];
const GONE_ANSWERS: u32 = 2;
const GONE_NXDOMAINS: u32 = 3;
const MAX_CACHED_TUNNELS: usize = 8;
const MAX_COMMAND_BYTES: usize = 61_440;
const MAX_WS_BATCH: usize = 32;
const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ATTACHMENT_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
const MAX_ATTACHMENT_DOWNLOAD_BYTES: u64 = 55 * 1024 * 1024;
const MAX_REMOTE_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_PAIR_BODY_BYTES: usize = 1024 * 1024;
const MAX_PROBE_BODY_BYTES: usize = 64 * 1024;
const COMMAND_TOO_LARGE: (&str, &str) = ("command_too_large", "That message is too large to send. Shorten it and try again.");
const INVALID_COMMAND: (&str, &str) = ("invalid_command", "Invalid WebSocket command");
const DEVICE_OFFLINE: (&str, &str) = ("device_offline", "Device is offline");
const QUEUE_FULL: (&str, &str) = ("command_queue_full", "Command queue is full");

static SHARED_RT: OnceLock<Result<Runtime, String>> = OnceLock::new();
static SHARED_HTTP: Mutex<Option<Arc<reqwest::Client>>> = Mutex::new(None);
static PINNED_HTTP: LazyLock<Mutex<HashMap<(String, SocketAddr), reqwest::Client>>> = LazyLock::new(Mutex::default);
static TUNNEL_PINS: LazyLock<Mutex<HashMap<String, (Ipv4Addr, Instant)>>> = LazyLock::new(Mutex::default);
static ENGINES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

fn shared_runtime() -> Result<&'static Runtime, String> {
    SHARED_RT.get_or_init(|| {
        Builder::new_multi_thread().worker_threads(1).thread_name("nocap-mobile-net").enable_all().build()
            .map_err(|_| "Could not start mobile networking runtime".into())
    }).as_ref().map_err(Clone::clone)
}

fn build_http_client(pin: Option<(&str, SocketAddr)>) -> reqwest::Result<reqwest::Client> {
    let mut b = reqwest::Client::builder().use_rustls_tls().no_proxy().redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5)).pool_idle_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(8);
    if let Some((host, addr)) = pin { b = b.resolve(host, addr); }
    b.build()
}

fn shared_http_client() -> Result<Arc<reqwest::Client>, String> {
    let mut pool = SHARED_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(client) = &*pool { return Ok(client.clone()); }
    let client = Arc::new(build_http_client(None).map_err(|_| "Could not initialize secure HTTP")?);
    *pool = Some(client.clone());
    Ok(client)
}

fn reset_http_clients() {
    let fresh = build_http_client(None).ok().map(Arc::new);
    let mut pool = SHARED_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    TUNNEL_PINS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    PINNED_HTTP.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *pool = fresh;
    crate::bots::reset_bots_http_client();
}

fn pinned_http_client(host: &str, addr: SocketAddr) -> reqwest::Result<reqwest::Client> {
    let key = (host.to_owned(), addr);
    let mut pool = PINNED_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = pool.get(&key) { return Ok(c.clone()); }
    let client = build_http_client(Some((host, addr)))?;
    if pool.len() >= MAX_CACHED_TUNNELS && let Some(evict) = pool.keys().next().cloned() { pool.remove(&evict); }
    pool.insert(key, client.clone());
    Ok(client)
}

fn rustls_error<E: std::error::Error + 'static>(_w: fn(E) -> WsTlsError, error: &std::io::Error) -> Option<&E> {
    error.get_ref()?.downcast_ref()
}
fn certificate_rejected(error: &std::io::Error) -> bool {
    rustls_error(WsTlsError::Rustls, error).is_some_and(|tls| format!("{tls:?}").starts_with("InvalidCertificate"))
}
fn http_certificate_rejected(error: &reqwest::Error) -> bool {
    let mut cause = std::error::Error::source(error);
    while let Some(err) = cause {
        if err.downcast_ref::<std::io::Error>().is_some_and(certificate_rejected) { return true; }
        cause = err.source();
    }
    false
}
fn http_transport_err(error: &reqwest::Error) -> &'static str {
    if http_certificate_rejected(error) { "tls_verification_failed" } else { "mac_unreachable" }
}

#[derive(Deserialize)]
struct RevocationBody<'a> { op: Option<&'a str>, code: Option<&'a str>, error: Option<&'a str> }
fn revocation_body(bytes: &[u8]) -> bool {
    let Ok(b) = serde_json::from_slice::<RevocationBody<'_>>(bytes) else { return false };
    matches!(if b.op == Some("error") { b.code } else { b.error }, Some("auth_revoked" | "unauthorized"))
}

async fn forbidden_revoked(resp: reqwest::Response) -> bool {
    read_bounded_body(resp, 4096).await.is_ok_and(|body| revocation_body(&body))
}

#[derive(Debug)]
pub(crate) enum BodyError { TooLarge, Transport(reqwest::Error) }

/// Reads a body chunk by chunk and stops as soon as it passes `max_bytes`. `chunk` yields bytes after
/// gzip decoding, so the limit also holds for compressed replies, which report no usable length.
pub(crate) async fn read_bounded_body(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, BodyError> {
    let declared = resp.content_length().unwrap_or(0);
    if declared > max_bytes as u64 { return Err(BodyError::TooLarge); }
    let mut body = Vec::with_capacity(declared as usize);
    while let Some(chunk) = resp.chunk().await.map_err(BodyError::Transport)? {
        if chunk.len() > max_bytes - body.len() { return Err(BodyError::TooLarge); }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn read_remote_json(resp: reqwest::Response) -> Result<Value, String> {
    match read_bounded_body(resp, MAX_REMOTE_BODY_BYTES).await {
        Ok(body) => serde_json::from_slice(&body).map_err(|_| "invalid_response".into()),
        Err(BodyError::TooLarge) => Err("response_too_large".into()),
        Err(BodyError::Transport(_)) => Err("invalid_response".into()),
    }
}

/// Edge or gateway replies that say nothing about the request itself, so a read may use another path.
pub(crate) fn path_failure(status: reqwest::StatusCode) -> bool { matches!(status.as_u16(), 502 | 503 | 504 | 530) }

/// Cloudflare sends 530 with 1033 (no tunnel attached) or 1016 (no origin address) before it has
/// anywhere to forward a request. Only then is it certain that the Mac did not act on a mutation.
pub(crate) fn rejected_at_edge(status: reqwest::StatusCode, body: &[u8]) -> bool {
    status.as_u16() == 530 && body.windows(4).any(|w| w == b"1033" || w == b"1016")
}

fn classify_error(error: WsError) -> DisconnectReason {
    match error {
        WsError::Io(ref e) if certificate_rejected(e) => DisconnectReason::TlsError,
        WsError::Tls(_) => DisconnectReason::TlsError,
        WsError::AlreadyClosed | WsError::ConnectionClosed => DisconnectReason::ServerClose,
        _ => DisconnectReason::TransientNetwork,
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
enum Frame { Msg(WsServerMsg), UnreadableEvent(String), UnreadableSessionSnapshot, Skip }

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum HotOp { Event, Snapshot, SessionSnapshot, SessionDelta }

/// High-volume and transcript-sized frames, decoded without the intermediate tree that
/// `WsServerMsg`'s internal tag requires. Other ops fail on `op` and use the general path.
#[derive(Deserialize)]
struct HotFrame {
    op: HotOp,
    event: Option<HarnessEvent>,
    snapshot: Option<ThreadSnapshot>,
    transcript: Option<RemoteSessionTranscript>,
    delta: Option<RemoteSessionDelta>,
}

#[optimize(speed)]
fn decode_msg(data: &[u8]) -> Option<WsServerMsg> {
    let data = data.trim_prefix(b"\xef\xbb\xbf".as_slice());
    let hot = serde_json::from_slice::<HotFrame>(data).ok().and_then(|f| match f.op {
        HotOp::Event => f.event.map(|event| WsServerMsg::Event { event }),
        HotOp::Snapshot => f.snapshot.map(|snapshot| WsServerMsg::Snapshot { snapshot }),
        HotOp::SessionSnapshot => f.transcript.map(|transcript| WsServerMsg::SessionSnapshot { transcript }),
        HotOp::SessionDelta => f.delta.map(|delta| WsServerMsg::SessionDelta { delta }),
    });
    hot.or_else(|| serde_json::from_slice(data).ok())
}

fn unreadable(data: &[u8]) -> Result<Frame, DisconnectReason> {
    let Ok(value) = serde_json::from_slice::<Value>(data) else { return Ok(Frame::Skip) };
    match value["op"].as_str() {
        Some("hello") => {
            // Keep compatible rows when newer enum variants prevent strict decoding.
            let Some(v) = value["v"].as_u64() else { return Ok(Frame::Skip) };
            if v != u64::from(PROTOCOL_VERSION) { return Err(DisconnectReason::UpdateRequired); }
            let Some(epoch) = value["epoch"].as_str() else { return Ok(Frame::Skip) };
            fn rows<T: serde::de::DeserializeOwned>(list: &Value) -> Vec<T> {
                list.as_array().into_iter().flatten().filter_map(|row| T::deserialize(row).ok()).collect()
            }
            Ok(Frame::Msg(WsServerMsg::Hello {
                v: PROTOCOL_VERSION, epoch: epoch.into(), capabilities: rows(&value["capabilities"]),
                cook_order: rows(&value["cook_order"]), threads: rows(&value["threads"]),
            }))
        }
        Some("event") => Ok(value["event"]["thread_id"].as_str().map_or(Frame::Skip, |id| Frame::UnreadableEvent(id.into()))),
        Some("session_snapshot") | Some("session_delta") => Ok(Frame::UnreadableSessionSnapshot),
        _ => Ok(Frame::Skip),
    }
}

#[optimize(speed)]
fn decode(frame: Option<Result<Message, WsError>>) -> Result<Frame, DisconnectReason> {
    let frame = frame.ok_or(DisconnectReason::ServerClose)?.map_err(classify_error)?;
    let data = match &frame {
        Message::Text(t) => t.as_bytes(),
        Message::Binary(b) => b.as_ref(),
        Message::Close(Some(c)) if u16::from(c.code) == 4401 => return Err(DisconnectReason::AuthRevoked),
        Message::Close(_) => return Err(DisconnectReason::ServerClose),
        _ => return Ok(Frame::Skip),
    };
    let data = data.trim_prefix(b"\xef\xbb\xbf".as_slice());
    let Some(msg) = decode_msg(data) else { return unreadable(data); };
    if let WsServerMsg::Hello { v, .. } = &msg && *v != PROTOCOL_VERSION {
        return Err(DisconnectReason::UpdateRequired);
    }
    Ok(Frame::Msg(msg))
}

/// Cleartext endpoints are limited to loopback and tailnet addresses, so every HTTPS endpoint is
/// terminated by a proxy (Cloudflare, Tailscale Serve, nginx) that may drop idle WebSockets after 60s.
fn behind_proxy(urls: &NormalizedEndpoints) -> bool { urls.http_base.starts_with("https://") }

fn ping_and_idle(background: bool, proxied: bool) -> (Duration, Duration) {
    match (background, proxied) {
        (false, _) => (PING_INTERVAL, IDLE_TIMEOUT),
        (true, true) => (PING_INTERVAL, BG_PROXIED_IDLE_TIMEOUT),
        (true, false) => (BG_DIRECT_PING_INTERVAL, BG_DIRECT_IDLE_TIMEOUT),
    }
}
fn unix_millis() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn slept_through_with(last_seen: SystemTime, now: SystemTime, idle_timeout: Duration) -> bool { now.duration_since(last_seen).is_ok_and(|g| g > idle_timeout) }
#[cfg(test)]
fn slept_through(last_seen: SystemTime, now: SystemTime) -> bool { slept_through_with(last_seen, now, IDLE_TIMEOUT) }
fn poll_rest(changed: bool, busy: bool) -> Duration { if changed || busy { BOOTSTRAP_INTERVAL } else { BOOTSTRAP_IDLE_INTERVAL } }

fn bearer_header(bearer_token: &str) -> Result<HeaderValue, String> {
    if bearer_token.is_empty() || !bearer_token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid device authorization".into());
    }
    let mut auth = HeaderValue::from_str(&format!("Bearer {bearer_token}")).map_err(|_| "Invalid device authorization")?;
    auth.set_sensitive(true);
    Ok(auth)
}

#[derive(Debug, Clone)]
struct Tunnel { host: String, port: u16, doh_url: String }

impl Tunnel {
    fn of(http_base: &str) -> Option<Self> {
        let url = Url::parse(http_base).ok()?;
        let host = (url.scheme() == "https").then(|| url.host_str()).flatten()?;
        host.ends_with(".trycloudflare.com").then(|| Self { host: host.to_owned(), port: url.port_or_known_default().unwrap_or(443), doh_url: DOH_URL.into() })
    }
    fn cached_ip(&self) -> Option<Ipv4Addr> {
        TUNNEL_PINS.lock().unwrap_or_else(|e| e.into_inner()).get(&self.host).filter(|(_, s)| s.elapsed() < PIN_TTL).map(|(ip, _)| *ip)
    }
    fn remember(&self, ip: Ipv4Addr) {
        let mut pins = TUNNEL_PINS.lock().unwrap_or_else(|e| e.into_inner());
        pins.retain(|_, (_, s)| s.elapsed() < PIN_TTL);
        pins.insert(self.host.clone(), (ip, Instant::now()));
        if pins.len() > MAX_CACHED_TUNNELS && let Some(old) = pins.iter().min_by_key(|(_, (_, s))| *s).map(|(h, _)| h.clone()) { pins.remove(&old); }
    }
    fn observe_response(&self, tried: Ipv4Addr, status: Option<reqwest::StatusCode>) -> bool {
        let failed = status.is_none_or(|s| s.is_server_error());
        if failed { self.forget(tried); }
        failed
    }
    fn forget(&self, tried: Ipv4Addr) {
        let mut pins = TUNNEL_PINS.lock().unwrap_or_else(|e| e.into_inner());
        if pins.get(&self.host).is_some_and(|(ip, _)| *ip == tried) { pins.remove(&self.host); }
        PINNED_HTTP.lock().unwrap_or_else(|e| e.into_inner()).remove(&(self.host.clone(), self.pinned(tried)));
    }
    fn pinned(&self, ip: Ipv4Addr) -> SocketAddr { SocketAddr::new(IpAddr::V4(ip), self.port) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DohOutcome { Resolved(Ipv4Addr), NxDomain, Error }

fn read_doh(body: &Value) -> DohOutcome {
    match body["Status"].as_u64() {
        Some(3) => DohOutcome::NxDomain,
        Some(0) => body["Answer"].as_array().into_iter().flatten()
            .filter(|e| e["type"].as_u64() == Some(1))
            .find_map(|e| e["data"].as_str()?.parse().ok())
            .map_or(DohOutcome::Error, DohOutcome::Resolved),
        _ => DohOutcome::Error,
    }
}

async fn send_http(request: reqwest::RequestBuilder, _pin: Option<Ipv4Addr>) -> reqwest::Result<reqwest::Response> {
    #[cfg(test)]
    if let Some(req) = request.try_clone() && let Some(response) = fixtures::send(req.build()?, _pin).await {
        return response;
    }
    request.send().await
}

async fn refresh_tunnel_pin(tunnel: &Tunnel, tried: Option<Ipv4Addr>) -> DohOutcome {
    let Ok(client) = shared_http_client() else { return DohOutcome::Error };
    let ans = async {
        let mut url = Url::parse(&tunnel.doh_url).ok()?;
        url.query_pairs_mut().append_pair("name", &tunnel.host).append_pair("type", "A");
        let req = client.get(url).header("accept", "application/dns-json").timeout(DOH_TIMEOUT);
        let resp = timeout(DOH_TIMEOUT, send_http(req, None)).await.ok()?.ok()?;
        let body = read_bounded_body(resp.status().is_success().then_some(resp)?, MAX_PROBE_BODY_BYTES).await.ok()?;
        serde_json::from_slice::<Value>(&body).ok()
    };
    let outcome = ans.await.as_ref().map_or(DohOutcome::Error, read_doh);
    // A lookup started on the previous network must not repopulate its cleared pins.
    let pool = SHARED_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if !pool.as_ref().is_some_and(|current| Arc::ptr_eq(current, &client)) { return DohOutcome::Error; }
    if let DohOutcome::Resolved(ip) = outcome && Some(ip) != tried { tunnel.remember(ip); }
    outcome
}

struct Http { plain: Arc<reqwest::Client>, tunnel: Option<Tunnel>, limit: Duration }

/// Keep the bots connection pool, but share the live tunnel's DNS pins and fallback.
pub(crate) async fn send_bot_http(
    plain: Arc<reqwest::Client>, url: &str, limit: Duration, is_read: bool,
    build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
) -> reqwest::Result<reqwest::Response> {
    let http = Http { plain, tunnel: Tunnel::of(url), limit };
    if is_read { http.send(build).await } else { http.send_mutation(build).await }
}

impl Http {
    fn new(tunnel: Option<Tunnel>, limit: Duration) -> Result<Self, String> {
        Ok(Self { plain: shared_http_client()?, tunnel, limit })
    }
    async fn send_once(&self, ip: Option<Ipv4Addr>, req: &impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
        let Some((tunnel, ip)) = self.tunnel.as_ref().zip(ip) else { return send_http(req(&self.plain).timeout(self.limit), None).await; };
        let client = pinned_http_client(&tunnel.host, tunnel.pinned(ip))?;
        let resp = send_http(req(&client).timeout(self.limit), Some(ip)).await;
        tunnel.observe_response(ip, resp.as_ref().ok().map(reqwest::Response::status));
        resp
    }
    async fn send(&self, req: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
        let ip = self.tunnel.as_ref().and_then(Tunnel::cached_ip);
        let err = match self.send_once(ip, &req).await { Ok(r) => return Ok(r), Err(e) => e };
        if ip.is_none() && !http_certificate_rejected(&err)
            && let Some(t) = &self.tunnel
            && let DohOutcome::Resolved(ip) = refresh_tunnel_pin(t, None).await
        {
            return self.send_once(Some(ip), &req).await;
        }
        Err(err)
    }
    /// Resolves the tunnel pin up front, because a mutation is never sent a second time on this path.
    async fn send_mutation(&self, req: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
        let mut ip = self.tunnel.as_ref().and_then(Tunnel::cached_ip);
        if ip.is_none() && let Some(t) = &self.tunnel && let DohOutcome::Resolved(r) = refresh_tunnel_pin(t, None).await {
            ip = Some(r);
        }
        self.send_once(ip, &req).await
    }
}

/// Paths that may receive `auth`, best first: the one carrying the live WebSocket, the caller's own
/// endpoints, then the remaining addresses of that same pairing. An address outside the paired route
/// is never added, so the bearer goes only where the WebSocket would already send it.
fn trusted_bases(endpoint: &str, auth: &HeaderValue) -> Result<Vec<String>, String> {
    let given = normalize_endpoints(endpoint.split('\n'))?;
    let engines: Vec<Arc<Shared>> = ENGINES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    let (mut live, mut spares) = (Vec::new(), Vec::new());
    for engine in engines {
        let control = engine.control();
        let Some(route) = control.route.as_ref().filter(|r| r.auth == *auth) else { continue };
        if control.outbound.is_some() { live.push(route.active().http_base.clone()); }
        spares.extend(route.candidates.iter().map(|c| c.http_base.clone()));
    }
    let mut seen = HashSet::new();
    Ok(live.into_iter().chain(given.into_iter().map(|c| c.http_base)).chain(spares).filter(|b| seen.insert(b.clone())).collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat { Safe, OnlyIfUndelivered }

enum ReplyError {
    Transport(reqwest::Error),
    Final(&'static str),
}

async fn remote_bytes(resp: reqwest::Response) -> Result<(reqwest::StatusCode, Vec<u8>), ReplyError> {
    let status = resp.status();
    let bytes = match read_bounded_body(resp, MAX_REMOTE_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(BodyError::TooLarge) => return Err(ReplyError::Final("response_too_large")),
        Err(BodyError::Transport(err)) if status.is_success() => return Err(ReplyError::Transport(err)),
        // An error status (particularly a denial) is definitive even without its optional detail.
        Err(BodyError::Transport(_)) => Vec::new(),
    };
    Ok((status, bytes))
}

/// Tries the paths one after another, never two at once. A read moves on after any path failure.
/// REST mutations carry no command id for the Mac to deduplicate, so they move on only when the
/// request provably never left: no connection was made, or Cloudflare reported no attached tunnel.
async fn send_across<T, F: Future<Output = Result<T, ReplyError>>>(
    bases: &[String], limit: Duration, repeat: Repeat,
    request: impl Fn(&reqwest::Client, &str) -> reqwest::RequestBuilder,
    receive: impl Fn(reqwest::Response) -> F,
) -> Result<T, String> {
    let mut first_failure = None;
    for (i, base) in bases.iter().enumerate() {
        let http = Http::new(Tunnel::of(base), limit)?;
        let build = |client: &reqwest::Client| request(client, base);
        let sent = match repeat {
            Repeat::Safe => http.send(build).await,
            Repeat::OnlyIfUndelivered => http.send_mutation(build).await,
        };
        let (failure, undelivered) = match sent {
            Ok(resp) if repeat == Repeat::OnlyIfUndelivered && resp.status().as_u16() == 530 && i + 1 < bases.len() => {
                let status = resp.status();
                let body = read_bounded_body(resp, MAX_PROBE_BODY_BYTES).await.unwrap_or_default();
                (Err("http_530".to_owned()), rejected_at_edge(status, &body))
            }
            Ok(resp) => {
                let retry_status = repeat == Repeat::Safe && path_failure(resp.status());
                // Headers alone don't complete a read. A broken stream can still use the next path.
                match receive(resp).await {
                    Ok(reply) if retry_status => (Ok(reply), false),
                    Ok(reply) => return Ok(reply),
                    Err(ReplyError::Transport(_)) if repeat == Repeat::OnlyIfUndelivered => return Err("invalid_response".into()),
                    Err(ReplyError::Transport(err)) => (Err(http_transport_err(&err).to_owned()), false),
                    Err(ReplyError::Final(code)) => return Err(code.into()),
                }
            }
            Err(error) => (Err(http_transport_err(&error).to_owned()), error.is_connect()),
        };
        if repeat == Repeat::OnlyIfUndelivered && !undelivered { return failure; }
        // The preferred path's own answer explains the outcome best if no other path works.
        first_failure.get_or_insert(failure);
    }
    first_failure.unwrap_or_else(|| Err("mac_unreachable".into()))
}

fn remote_bootstrap(http_base: &str, auth: HeaderValue, tunnel: Option<Tunnel>) -> Box<BootstrapSource> {
    let url = format!("{http_base}/api/remote/bootstrap");
    let cached_etag: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    Box::new(move || {
        let (tunnel, url, auth, cached_etag) = (tunnel.clone(), url.clone(), auth.clone(), cached_etag.clone());
        Box::pin(async move {
            // A WebSocket may survive a network change. Pick up the current pool on every poll.
            let http = Http::new(tunnel, HANDSHAKE_TIMEOUT).map_err(|_| PollError::Unavailable)?;
            let sent_etag = cached_etag.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let resp = http.send(|c| {
                let mut req = c.get(&url).header(AUTHORIZATION, &auth);
                if let Some(etag) = sent_etag.as_deref() {
                    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                }
                req
            }).await.map_err(|_| PollError::Unavailable)?;
            match resp.status().as_u16() {
                401 => Err(PollError::Unauthorized),
                304 if sent_etag.is_some() => Ok(BootstrapOutcome::Unchanged),
                200..300 => {
                    let next_etag = resp.headers()
                        .get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let body = read_bounded_body(resp, MAX_REMOTE_BODY_BYTES).await.map_err(|_| PollError::Unavailable)?;
                    let parsed: RemoteBootstrap = serde_json::from_slice(&body).map_err(|_| PollError::Unavailable)?;
                    // A later 304 must refer to the list just parsed, never to an older one.
                    *cached_etag.lock().unwrap_or_else(|e| e.into_inner()) = next_etag;
                    Ok(BootstrapOutcome::Updated(Box::new(parsed)))
                }
                _ => Err(PollError::Unavailable),
            }
        })
    })
}

enum Socket {
    Tcp(WebSocketStream<MaybeTlsStream<TcpStream>>),
    #[cfg(test)]
    Memory(WebSocketStream<MaybeTlsStream<tokio::io::DuplexStream>>),
}

async fn dial(req: tokio_tungstenite::tungstenite::handshake::client::Request, pinned: Option<SocketAddr>) -> Result<Socket, Box<WsError>> {
    #[cfg(test)]
    if let Some(stream) = fixtures::connect(pinned.map(|a| a.port()).or_else(|| req.uri().port_u16())) {
        let stream = stream.map_err(|e| Box::new(WsError::Io(e)))?;
        return client_async_tls(req, stream).await.map(|(s, _)| Socket::Memory(s)).map_err(Box::new);
    }
    let res = match pinned {
        Some(addr) => match TcpStream::connect(addr).await { Ok(s) => client_async_tls(req, s).await, Err(e) => Err(WsError::Io(e)) },
        None => connect_async(req).await,
    };
    res.map(|(s, _)| Socket::Tcp(s)).map_err(Box::new)
}

struct Route {
    candidates: Vec<NormalizedEndpoints>,
    active_idx: usize,
    auth: HeaderValue,
    tunnels: HashMap<usize, Tunnel>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("candidates", &self.candidates)
            .field("active_idx", &self.active_idx)
            .field_with("auth", |f| f.write_str("<redacted>"))
            .field("tunnels", &self.tunnels)
            .finish()
    }
}

#[derive(Clone)]
struct DialTarget { urls: NormalizedEndpoints, auth: HeaderValue, tunnel: Option<Tunnel> }

impl std::fmt::Debug for DialTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialTarget")
            .field("urls", &self.urls)
            .field_with("auth", |f| f.write_str("<redacted>"))
            .field("tunnel", &self.tunnel)
            .finish()
    }
}

impl Route {
    fn new(endpoint: &str, bearer: &str) -> Result<Self, String> {
        let candidates = normalize_endpoints(endpoint.split('\n'))?;
        let mut route = Self { candidates: Vec::new(), active_idx: 0, auth: bearer_header(bearer)?, tunnels: HashMap::new() };
        route.merge(candidates);
        Ok(route)
    }

    // Append only, keeping the active index and per-candidate outage history stable.
    fn merge(&mut self, candidates: Vec<NormalizedEndpoints>) {
        for urls in candidates {
            if self.candidates.contains(&urls) { continue; }
            if let Some(tunnel) = Tunnel::of(&urls.http_base) {
                self.tunnels.insert(self.candidates.len(), tunnel);
            }
            self.candidates.push(urls);
        }
    }

    /// Adopts the address list the Mac reported over an authenticated bootstrap. Quick Tunnel names
    /// change on every restart, so a newly advertised one replaces all others except the one in use.
    fn adopt_advertised(&mut self, advertised: Vec<NormalizedEndpoints>) {
        let quick = |urls: &NormalizedEndpoints| Tunnel::of(&urls.http_base).is_some();
        if advertised.iter().any(quick) {
            let mut tunnels = std::mem::take(&mut self.tunnels);
            let mut active_idx = 0;
            for (i, urls) in std::mem::take(&mut self.candidates).into_iter().enumerate() {
                let active = i == self.active_idx;
                if !active && quick(&urls) && !advertised.contains(&urls) { continue; }
                if active { active_idx = self.candidates.len(); }
                if let Some(tunnel) = tunnels.remove(&i) { self.tunnels.insert(self.candidates.len(), tunnel); }
                self.candidates.push(urls);
            }
            self.active_idx = active_idx;
        }
        self.merge(advertised);
    }

    fn same_or_superset(&self, incoming: &[NormalizedEndpoints]) -> bool {
        !incoming.is_empty() && incoming.iter().all(|c| self.candidates.contains(c))
    }

    fn active(&self) -> &NormalizedEndpoints { &self.candidates[self.active_idx] }

    /// The active candidate, then the spares that the current sweep has not tried yet.
    fn dial_order(&self, already_failed: usize) -> Vec<(usize, DialTarget)> {
        let count = self.candidates.len();
        (0..count.saturating_sub(already_failed).max(1)).map(|n| (self.active_idx + n) % count).map(|i| {
            (i, DialTarget { urls: self.candidates[i].clone(), auth: self.auth.clone(), tunnel: self.tunnels.get(&i).cloned() })
        }).collect()
    }
}

#[derive(Default)]
struct Sweep { failed: usize, gone: usize, tls_failed: bool }

impl Sweep {
    fn retry(&mut self, route: &mut Route, reason: DisconnectReason, policy: &mut BackoffPolicy, background: bool) -> Option<u64> {
        if reason == DisconnectReason::ServerClose {
            *self = Self::default();
            return Some(policy.next_delay_for_mode(reason, background));
        }
        if !should_retry(reason) && reason != DisconnectReason::EndpointGone { return None; }
        let count = route.candidates.len();
        self.failed += 1;
        self.gone += usize::from(reason == DisconnectReason::EndpointGone);
        self.tls_failed |= reason == DisconnectReason::TlsError;
        if self.gone == count { return None; }
        route.active_idx = (route.active_idx + 1) % count;
        if self.failed < count { return Some(0); }

        // Back off once per failed sweep. An individual dead tunnel cannot end a pairing.
        let delay = policy.next_delay_for_mode(if self.tls_failed { DisconnectReason::TlsError } else { DisconnectReason::TransientNetwork }, background);
        *self = Self::default();
        Some(delay)
    }
}

fn gone_status(status: reqwest::StatusCode) -> bool {
    // Only HTTP 404 confirms an endpoint is gone. Cloudflare returns HTTP 530
    // (Error 1033) whenever the Mac sleeps or cloudflared is reconnecting, even
    // though the exact same Quick Tunnel URL recovers once the Mac wakes.
    status == reqwest::StatusCode::NOT_FOUND
}

#[derive(Debug, Default, Clone, Copy)]
struct Outage { consecutive_nxdomain: u32, gone: u32, answered: bool, tried_ip: Option<Ipv4Addr> }

impl Outage {
    fn confirmed_nxdomain(&mut self, outcome: DohOutcome) -> bool {
        self.consecutive_nxdomain = if outcome == DohOutcome::NxDomain { self.consecutive_nxdomain.saturating_add(1) } else { 0 };
        self.consecutive_nxdomain >= GONE_NXDOMAINS
    }
    fn dial_failed(&mut self, error: &WsError, tunnel: Option<&Tunnel>) {
        let status = match error { WsError::Http(r) => Some(r.status()), _ => None };
        if let Some((ip, t)) = self.tried_ip.zip(tunnel) { t.observe_response(ip, status); }
        self.answered = status.is_some();
        self.gone = if status.is_some_and(gone_status) {
            self.gone.saturating_add(1)
        } else { 0 };
    }
}

/// Completes one authenticated WebSocket handshake. Dropping the future closes its connection, and no
/// command is sent on a socket before `exchange` owns it.
async fn handshake(target: DialTarget, mut outage: Outage) -> (Outage, Result<Socket, DisconnectReason>) {
    outage.answered = false;
    let mut unauthorized = false;
    loop {
        let mut req = match target.urls.ws_url.as_str().into_client_request() {
            Ok(req) => req,
            Err(e) => return (outage, Err(classify_error(e))),
        };
        req.headers_mut().insert(AUTHORIZATION, target.auth.clone());
        outage.tried_ip = target.tunnel.as_ref().and_then(Tunnel::cached_ip);
        let pinned = outage.tried_ip.zip(target.tunnel.as_ref()).map(|(ip, t)| t.pinned(ip));
        match timeout(HANDSHAKE_TIMEOUT, dial(req, pinned)).await {
            Ok(Ok(socket)) => return (Outage { answered: true, ..Default::default() }, Ok(socket)),
            Ok(Err(e)) => {
                outage.dial_failed(&e, target.tunnel.as_ref());
                if matches!(&*e, WsError::Http(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED) {
                    if unauthorized { return (outage, Err(DisconnectReason::AuthRevoked)); }
                    // Confirm on this same endpoint before discarding a valid pairing.
                    unauthorized = true;
                    continue;
                }
                return (outage, Err(classify_error(*e)));
            }
            Err(_) => {
                if let Some((ip, t)) = outage.tried_ip.zip(target.tunnel.as_ref()) { t.forget(ip); }
                outage.gone = 0;
                return (outage, Err(DisconnectReason::TransientNetwork));
            }
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum Race {
    Won(usize, Socket),
    /// Every attempted candidate, in dial order.
    Lost(Vec<(usize, DisconnectReason)>),
    Interrupted,
}

struct SessionLiveness { idle_timeout: Duration, idle_deadline: Instant, wake_probe: Option<(u64, Instant)> }
impl SessionLiveness {
    fn deadline(&self) -> Instant { self.wake_probe.map_or(self.idle_deadline, |(_, by)| by) }
    fn received(&mut self, frame: &Frame, now: Instant) -> bool {
        self.idle_deadline = now + self.idle_timeout;
        self.wake_probe.take_if(|(id, _)| !matches!(frame, Frame::Msg(WsServerMsg::Pong { ts }) if ts != id)).is_some()
    }
    fn transition_idle_timeout(
        &mut self,
        new_idle: Duration,
        last_seen: &mut SystemTime,
        wall_now: SystemTime,
        mono_now: Instant,
    ) -> bool {
        if slept_through_with(*last_seen, wall_now, self.idle_timeout) {
            return true;
        }
        *last_seen = wall_now;
        self.idle_timeout = new_idle;
        self.idle_deadline = mono_now + new_idle;
        false
    }
}

async fn in_flight(fetch: &mut Option<BootstrapFetch>) -> Polled {
    match fetch {
        Some(running) => { let r = running.await; *fetch = None; r }
        None => pending().await,
    }
}

fn bootstrap_retry_delay(background: bool, retries: u32) -> Duration {
    if background {
        Duration::from_secs((15u64 << retries.min(5)).min(300))
    } else {
        Duration::from_secs((BOOTSTRAP_INTERVAL.as_secs() << retries.min(4)).min(BOOTSTRAP_IDLE_INTERVAL.as_secs()))
    }
}

#[derive(Default)]
struct Control {
    shut_down: bool, manually_disconnected: bool, route: Option<Route>,
    task: Option<JoinHandle<()>>, cancel: Option<oneshot::Sender<()>>,
    outbound: Option<mpsc::Sender<String>>, selection: Option<watch::Sender<()>>,
}

impl Control {
    fn running(&self) -> bool { self.cancel.is_some() && self.task.as_ref().is_some_and(|t| !t.is_finished()) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PowerMode {
    background: bool,
    network_available: bool,
    network_epoch: u64,
    approval_sync: u64,
}

impl Default for PowerMode {
    fn default() -> Self {
        Self { background: false, network_available: true, network_epoch: 0, approval_sync: 0 }
    }
}

async fn wait_network_lost(mode_rx: &mut watch::Receiver<PowerMode>, dial_epoch: u64) {
    loop {
        let m = *mode_rx.borrow_and_update();
        if !m.network_available || m.network_epoch != dial_epoch {
            return;
        }
        if mode_rx.changed().await.is_err() {
            pending::<()>().await;
        }
    }
}

struct Shared {
    generation: AtomicU64,
    control: Mutex<Control>,
    state: MobileStateStore,
    last_bootstrap_ms: AtomicU64,
    on_change: OnChange,
    reset_backoff: AtomicBool,
    wake_reconnect: Notify,
    resume_probe: Notify,
    power_tx: watch::Sender<PowerMode>,
}

impl Shared {
    fn power_mode(&self) -> PowerMode { *self.power_tx.borrow() }
    fn control(&self) -> MutexGuard<'_, Control> { self.control.lock().unwrap_or_else(|e| e.into_inner()) }
    fn wake(&self) { self.reset_backoff.store(true, Ordering::Release); self.wake_reconnect.notify_one(); }
    fn take_wake(&self, policy: &mut BackoffPolicy) -> bool {
        let woken = self.reset_backoff.swap(false, Ordering::AcqRel);
        if woken { policy.reset(); }
        woken
    }
    fn cancel(&self, control: &mut Control) -> u64 {
        let g = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        control.cancel.take();
        (control.outbound, control.selection) = (None, None);
        g
    }
    fn update(&self, f: impl FnOnce(&MobileStateStore)) {
        let before = self.state.version();
        f(&self.state);
        let v = self.state.version();
        if v != before { (self.on_change)(v); }
    }
    fn current<T>(&self, generation: u64, f: impl FnOnce(&mut Control) -> T) -> Result<T, DisconnectReason> {
        let mut control = self.control();
        if self.generation.load(Ordering::Relaxed) != generation { return Err(DisconnectReason::ManualDisconnect); }
        let before = self.state.version();
        let res = f(&mut control);
        let v = self.state.version();
        drop(control);
        if v != before { (self.on_change)(v); }
        Ok(res)
    }
    async fn backoff(&self, delay_ms: u64, policy: &mut BackoffPolicy, mode_rx: &mut watch::Receiver<PowerMode>, dial_epoch: u64) -> bool {
        let prev = *mode_rx.borrow_and_update();
        if !prev.network_available {
            return false;
        }
        if prev.network_epoch != dial_epoch {
            policy.reset();
            return true;
        }
        let deadline = Instant::now() + Duration::from_millis(delay_ms);
        loop {
            tokio::select! {
                _ = sleep_until(deadline) => return self.take_wake(policy),
                _ = self.wake_reconnect.notified() => return self.take_wake(policy),
                res = mode_rx.changed() => {
                    if res.is_err() { return false; }
                    let next = *mode_rx.borrow_and_update();
                    if !next.network_available {
                        return false;
                    }
                    // Power changes can coalesce. A return to the foreground wakes even a brief detour.
                    if next.network_epoch != dial_epoch || !next.background {
                        policy.reset();
                        return true;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_network_interruption(
        &self,
        generation: u64,
        mode: PowerMode,
        dial_epoch: u64,
        reason: DisconnectReason,
        policy: &mut BackoffPolicy,
        outages: &mut Vec<Outage>,
        sweep: &mut Sweep,
    ) -> bool {
        if !should_retry(reason) {
            return false;
        }
        if !mode.network_available {
            let _ = self.current(generation, |c| {
                (c.outbound, c.selection) = (None, None);
                self.state.set_connection(ConnectionStatus::Disconnected);
            });
            return true;
        }
        if mode.network_epoch != dial_epoch {
            reset_http_clients();
            policy.reset();
            outages.clear();
            *sweep = Sweep::default();
            let _ = self.take_wake(policy);
            let _ = self.wake_reconnect.notified().now_or_never();
            let _ = self.current(generation, |c| {
                (c.outbound, c.selection) = (None, None);
                if let Some(route) = &c.route {
                    self.state.set_connection_details(
                        ConnectionStatus::Connecting,
                        Some(&route.active().http_base),
                        None,
                    );
                }
            });
            return true;
        }
        false
    }
    async fn send_raw_within(&self, sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, json: String, limit: Duration) -> Result<(), DisconnectReason> {
        tokio::select! {
            biased;
            sent = timeout(limit, sock.send(Message::Text(json.into()))) => sent.map_err(|_| DisconnectReason::TransientNetwork)?.map_err(classify_error),
            _ = self.wake_reconnect.notified() => { self.reset_backoff.store(true, Ordering::Release); Err(DisconnectReason::TransientNetwork) }
        }
    }
    async fn send_within(&self, sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, msg: WsClientMsg, limit: Duration) -> Result<(), DisconnectReason> {
        let json = serde_json::to_string(&msg).map_err(|_| DisconnectReason::ServerClose)?;
        self.send_raw_within(sock, json, limit).await
    }
    async fn send(&self, sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, msg: WsClientMsg) -> Result<(), DisconnectReason> {
        self.send_within(sock, msg, WRITE_TIMEOUT).await
    }
    async fn subscribe(&self, sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, subscribed: Option<&str>, mut targets: Vec<SubscribeTarget>) -> Result<(), DisconnectReason> {
        // A repair can race a selection change. Only follow_selection may switch the live stream.
        targets.retain(|t| Some(t.thread_id.as_str()) == subscribed);
        if !targets.is_empty() { self.send(sock, WsClientMsg::Subscribe { targets }).await?; }
        Ok(())
    }

    /// Dials the first target and, while it stays unanswered in the foreground, adds one spare every
    /// `SPARE_DIAL_DELAY`. The first completed handshake wins and the other attempts are dropped.
    async fn race(&self, targets: &[(usize, DialTarget)], outages: &mut [Outage], mode_rx: &mut watch::Receiver<PowerMode>, dial_epoch: u64) -> Race {
        let attempt = |order: usize, outages: &[Outage]| {
            let (idx, target) = targets[order].clone();
            let dialing = handshake(target, outages[idx]);
            async move { (order, idx, dialing.await) }
        };
        outages[targets[0].0].answered = false;
        let (mut dials, mut launched, mut lost) = (FuturesUnordered::new(), 1, Vec::new());
        dials.push(attempt(0, outages));
        let mut next_spare = Instant::now() + SPARE_DIAL_DELAY;
        loop {
            let mode = *mode_rx.borrow_and_update();
            if !mode.network_available || mode.network_epoch != dial_epoch { return Race::Interrupted; }
            tokio::select! {
                Some((order, idx, (outage, result))) = dials.next() => {
                    outages[idx] = outage;
                    match result {
                        Ok(socket) => return Race::Won(idx, socket),
                        Err(reason) => {
                            lost.push((order, idx, reason));
                            // A spare's terminal answer waits for the others, because the path in use may only be slow.
                            if dials.is_empty() || (order == 0 && !should_retry(reason)) { break; }
                        }
                    }
                }
                // Background dials stay sequential so that a retry wakes one radio path at a time.
                _ = sleep_until(next_spare), if !mode.background && launched < targets.len() => {
                    dials.push(attempt(launched, outages));
                    launched += 1;
                    next_spare = Instant::now() + SPARE_DIAL_DELAY;
                }
                Ok(()) = mode_rx.changed() => {}
                _ = self.wake_reconnect.notified() => return Race::Interrupted,
            }
        }
        lost.sort_unstable_by_key(|(order, ..)| *order);
        Race::Lost(lost.into_iter().map(|(_, idx, reason)| (idx, reason)).collect())
    }

    async fn run_session(&self, generation: u64, target: &DialTarget, socket: Socket, policy: &mut BackoffPolicy, dial_epoch: u64) -> Result<(), DisconnectReason> {
        let bootstrap = remote_bootstrap(&target.urls.http_base, target.auth.clone(), target.tunnel.clone());
        let proxied = behind_proxy(&target.urls);
        match socket {
            Socket::Tcp(s) => self.exchange(generation, s, policy, &*bootstrap, proxied, dial_epoch).await,
            #[cfg(test)]
            Socket::Memory(s) => self.exchange(generation, s, policy, &*bootstrap, proxied, dial_epoch).await,
        }
    }

    async fn diagnose(&self, tunnel: &Tunnel, http: &Http, http_base: &str, outage: &mut Outage, reason: &mut DisconnectReason) -> bool {
        if outage.answered {
            if outage.gone < GONE_ANSWERS { outage.consecutive_nxdomain = 0; return false; }
            let url = format!("{http_base}/api/remote/health");
            let req = |c: &reqwest::Client| c.get(&url);
            let health = tokio::select! {
                res = http.send_once(outage.tried_ip, &req) => res,
                _ = self.wake_reconnect.notified() => return false,
            };
            if let Ok(resp) = health {
                outage.consecutive_nxdomain = 0;
                if gone_status(resp.status()) { *reason = DisconnectReason::EndpointGone; } else { outage.gone = 0; }
                return false;
            }
        }
        let outcome = tokio::select! {
            o = refresh_tunnel_pin(tunnel, outage.tried_ip) => o,
            _ = self.wake_reconnect.notified() => DohOutcome::Error,
        };
        if outage.confirmed_nxdomain(outcome) { *reason = DisconnectReason::EndpointGone; }
        else if let DohOutcome::Resolved(ip) = outcome && Some(ip) != outage.tried_ip { return true; }
        false
    }

    async fn follow_selection(&self, generation: u64, sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, subscribed: &mut Option<String>, background: bool) -> Result<(), DisconnectReason> {
        let (targets, deferred) = if background {
            (Vec::new(), false)
        } else {
            self.current(generation, |_| self.state.selection_targets())?
        };
        let next = targets.first().map(|t| t.thread_id.clone());
        if next != *subscribed {
            if let Some(id) = subscribed.take() { self.send(sock, WsClientMsg::Unsubscribe { thread_ids: vec![id] }).await?; }
            *subscribed = next;
        } else if !deferred {
            return Ok(());
        }
        self.subscribe(sock, subscribed.as_deref(), targets).await
    }

    async fn follow_watch(
        &self,
        generation: u64,
        sock: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        watched: &mut Option<(Provider, String, u64)>,
        background: bool,
    ) -> Result<(), DisconnectReason> {
        let next = if background {
            None
        } else {
            self.current(generation, |_| self.state.watch_subscription())?
        };
        if next != *watched {
            if let Some((provider, session_id, _)) = watched.take() {
                self.send(sock, WsClientMsg::UnwatchSession { provider, session_id }).await?;
            }
            if let Some((provider, session_id, version)) = next {
                *watched = Some((provider, session_id.clone(), version));
                // Every watch request is answered with a full snapshot, which settles a pending resync.
                self.state.take_watch_resync();
                self.send(sock, WsClientMsg::WatchSession { provider, session_id, supports_delta: true }).await?;
            }
        }
        Ok(())
    }

    async fn exchange(&self, generation: u64, mut sock: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>, policy: &mut BackoffPolicy, bootstrap: &BootstrapSource, proxied: bool, dial_epoch: u64) -> Result<(), DisconnectReason> {
        let mut mode_rx = self.power_tx.subscribe();
        let cur = *mode_rx.borrow_and_update();
        if !cur.network_available || cur.network_epoch != dial_epoch {
            return Err(DisconnectReason::TransientNetwork);
        }
        let greeting = timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match decode(sock.next().await)? {
                    Frame::Msg(m @ WsServerMsg::Hello { .. }) => return Ok(m),
                    Frame::Msg(_) => return Err(DisconnectReason::ServerClose),
                    Frame::UnreadableEvent(_) | Frame::UnreadableSessionSnapshot | Frame::Skip => {}
                }
            }
        });
        let hello = tokio::select! {
            res = greeting => res.map_err(|_| DisconnectReason::TransientNetwork)??,
            _ = wait_network_lost(&mut mode_rx, dial_epoch) => return Err(DisconnectReason::TransientNetwork),
            _ = self.wake_reconnect.notified() => return Err(DisconnectReason::TransientNetwork),
        };
        let mut mode = *mode_rx.borrow_and_update();
        if !mode.network_available || mode.network_epoch != dial_epoch {
            return Err(DisconnectReason::TransientNetwork);
        }
        let ((out, mut commands), (selection, mut selected)) = (mpsc::channel(128), watch::channel(()));
        let targets = self.current(generation, |c| {
            (c.outbound, c.selection) = (Some(out), Some(selection));
            self.last_bootstrap_ms.store(0, Ordering::Relaxed);
            self.state.apply_server_msg(hello);
            self.state.subscriptions_for_reconnect()
        })?;
        policy.reset();
        let mut subscribed = if mode.background { None } else { targets.first().map(|t| t.thread_id.clone()) };
        let mut watched = None;
        if !mode.background {
            self.subscribe(&mut sock, subscribed.as_deref(), targets).await?;
        }
        self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
        let (ping_iv, idle_timeout) = ping_and_idle(mode.background, proxied);
        let mut ping = interval_at(Instant::now() + ping_iv, ping_iv);
        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let (mut next_poll, mut repoll, mut fetch) = (Instant::now(), false, None::<BootstrapFetch>);
        let mut bootstrapped = false;
        let mut bg_bootstrap_pending = true;
        let mut bootstrap_retries: u32 = 0;
        let mut unauthorized = false;
        let mut watch_resyncs: u32 = 0;
        let mut gap_repair_deadline: Option<Instant> = None;
        let mut liveness = SessionLiveness { idle_timeout, idle_deadline: Instant::now() + idle_timeout, wake_probe: None };
        let (mut probe_id, mut last_seen) = (0u64, SystemTime::now());
        loop {
            let now = SystemTime::now();
            if slept_through_with(last_seen, now, liveness.idle_timeout) { self.reset_backoff.store(true, Ordering::Release); return Err(DisconnectReason::TransientNetwork); }
            last_seen = now;
            let mut probe = false;
            tokio::select! {
                first = sock.next() => {
                    let mut frames = Vec::with_capacity(1);
                    frames.push(decode(first)?);
                    let mut trailing_err = None;
                    while frames.len() < MAX_WS_BATCH {
                        let Some(next) = sock.next().now_or_never() else { break };
                        match decode(next) { Ok(f) => frames.push(f), Err(e) => { trailing_err = Some(e); break; } }
                    }
                    let recv_at = Instant::now();
                    for f in &frames { if liveness.received(f, recv_at) { self.reset_backoff.store(false, Ordering::Release); } }
                    let (targets, deselects, epoch_changed, ack_seen, list_changed, has_gaps) = self.current(generation, |_| {
                        let (mut targets, mut deselects, mut epoch_changed, mut ack_seen, mut list_changed) = (Vec::new(), false, false, false, false);
                        for f in frames {
                            match f {
                                Frame::Msg(WsServerMsg::Pong { .. }) | Frame::Skip => {}
                                Frame::Msg(WsServerMsg::ThreadsChanged) => list_changed = true,
                                Frame::Msg(msg) if matches!(&msg, WsServerMsg::Error { code, .. } if code == "session_not_found") => {
                                    if let Some(previous) = watched.take() && Some(previous) == self.state.watch_subscription() {
                                        self.state.apply_server_msg(msg);
                                    }
                                }
                                Frame::Msg(msg) => {
                                    let prev_epoch = matches!(msg, WsServerMsg::Hello { .. }).then(|| self.state.current_epoch());
                                    if matches!(&msg, WsServerMsg::Hello { .. }) || matches!(&msg, WsServerMsg::Error { code, .. } if code == "thread_not_found") { deselects = true; }
                                    if matches!(msg, WsServerMsg::CommandAck { .. }) { ack_seen = true; }
                                    let snapshot_revision = match &msg { WsServerMsg::SessionSnapshot { transcript } => Some(transcript.revision), _ => None };
                                    targets.extend(self.state.apply_server_msg(msg));
                                    // A rejected snapshot settles nothing, so it must not refill the resync budget.
                                    if snapshot_revision.is_some() && snapshot_revision == self.state.watched_revision() { watch_resyncs = 0; }
                                    if let Some(prev) = prev_epoch && prev != self.state.current_epoch() { epoch_changed = true; }
                                }
                                Frame::UnreadableEvent(id) => targets.extend(self.state.resync_thread(&id)),
                                Frame::UnreadableSessionSnapshot => {
                                    if watched.is_some() && watched == self.state.watch_subscription() {
                                        self.state.end_session_watch();
                                    }
                                }
                            }
                        }
                        (targets, deselects, epoch_changed, ack_seen, list_changed, self.state.has_gap_buffered())
                    })?;
                    if has_gaps {
                        gap_repair_deadline.get_or_insert_with(|| Instant::now() + GAP_REPAIR_DELAY);
                    } else {
                        gap_repair_deadline = None;
                    }
                    if ack_seen { next_poll = Instant::now(); repoll = fetch.is_some(); bg_bootstrap_pending = true; }
                    // In the background nobody looks at the list, and coming back loads it. A load on its way can be from before the change.
                    if list_changed && (!mode.background || fetch.is_some()) { next_poll = Instant::now(); repoll = fetch.is_some(); }
                    if let Some(err) = trailing_err { return Err(err); }
                    if !mode.background {
                        self.subscribe(&mut sock, subscribed.as_deref(), targets).await?;
                    }
                    if epoch_changed {
                        fetch = None;
                        repoll = false;
                        bootstrapped = false;
                        unauthorized = false;
                        next_poll = Instant::now();
                        bg_bootstrap_pending = true;
                        bootstrap_retries = 0;
                        subscribed = None;
                        watched = None;
                        watch_resyncs = 0;
                        self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
                    } else if !mode.background && watch_resyncs < 2 && self.state.take_watch_resync() {
                        watch_resyncs = watch_resyncs.saturating_add(1);
                        watched = None;
                        self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
                    }
                    if deselects { self.follow_selection(generation, &mut sock, &mut subscribed, mode.background).await?; }
                }
                _ = async { sleep_until(gap_repair_deadline.unwrap()).await }, if gap_repair_deadline.is_some() => {
                    gap_repair_deadline = None;
                    if !mode.background {
                        let targets = self.current(generation, |_| self.state.resync_gap_buffered())?;
                        self.subscribe(&mut sock, subscribed.as_deref(), targets).await?;
                    }
                }
                cmd = commands.recv() => self.send_raw_within(&mut sock, cmd.ok_or(DisconnectReason::ManualDisconnect)?, WRITE_TIMEOUT).await?,
                changed = selected.changed() => {
                    changed.map_err(|_| DisconnectReason::ManualDisconnect)?;
                    self.follow_selection(generation, &mut sock, &mut subscribed, mode.background).await?;
                    self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
                }
                changed = mode_rx.changed() => {
                    if changed.is_err() { continue; }
                    let next_mode = *mode_rx.borrow_and_update();
                    if !next_mode.network_available || next_mode.network_epoch != dial_epoch {
                        return Err(DisconnectReason::TransientNetwork);
                    }
                    // A brief background stay can coalesce back to foreground. Keep any post-ack poll
                    // owed after the current fetch, even when that fetch also covers the resume.
                    if !next_mode.background {
                        next_poll = Instant::now();
                        bootstrap_retries = 0;
                    }
                    if next_mode.approval_sync != mode.approval_sync {
                        // A poll already in flight may have read the index before the notification tap.
                        fetch = None;
                        next_poll = Instant::now();
                        repoll = false;
                    }
                    if next_mode.background != mode.background {
                        let (new_ping, new_idle) = ping_and_idle(next_mode.background, proxied);
                        let wall_now = SystemTime::now();
                        let mono_now = Instant::now();
                        if liveness.transition_idle_timeout(new_idle, &mut last_seen, wall_now, mono_now) {
                            self.reset_backoff.store(true, Ordering::Release);
                            return Err(DisconnectReason::TransientNetwork);
                        }
                        mode = next_mode;
                        ping = interval_at(mono_now + new_ping, new_ping);
                        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
                        if mode.background {
                            bg_bootstrap_pending = !bootstrapped || fetch.is_some() || repoll || unauthorized || bootstrap_retries > 0;
                        }
                        self.follow_selection(generation, &mut sock, &mut subscribed, mode.background).await?;
                        self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
                    } else {
                        mode = next_mode;
                    }
                }
                _ = ping.tick() => self.send(&mut sock, WsClientMsg::Ping { ts: unix_millis() }).await?,
                _ = sleep_until(next_poll), if fetch.is_none() && (!mode.background || bg_bootstrap_pending) => {
                    fetch = Some(bootstrap());
                    repoll = false;
                }
                polled = in_flight(&mut fetch) => {
                    if matches!(polled, Err(PollError::Unauthorized)) {
                        if unauthorized { return Err(DisconnectReason::AuthRevoked); }
                        unauthorized = true;
                        bg_bootstrap_pending = true;
                        next_poll = Instant::now();
                        continue;
                    }
                    unauthorized = false;
                    let (changed, retry_delay) = match polled {
                        Ok(BootstrapOutcome::Unchanged) => {
                            bootstrapped = true;
                            bg_bootstrap_pending = repoll;
                            bootstrap_retries = 0;
                            if self.current(generation, |_| {
                                self.last_bootstrap_ms.store(unix_millis(), Ordering::Relaxed);
                                let evicted = self.state.note_bootstrap_unchanged();
                                self.state.confirm_approval_sync(mode.approval_sync);
                                evicted
                            })? {
                                self.follow_selection(generation, &mut sock, &mut subscribed, mode.background).await?;
                            }
                            (false, None)
                        }
                        Ok(BootstrapOutcome::Updated(b)) => {
                            bootstrapped = true;
                            bg_bootstrap_pending = repoll;
                            bootstrap_retries = 0;
                            let (c, stale_targets) = self.current(generation, |control| {
                                let (c, endpoints) = self.state.apply_bootstrap_with_endpoints(*b);
                                self.state.confirm_approval_sync(mode.approval_sync);
                                self.last_bootstrap_ms.store(unix_millis(), Ordering::Relaxed);
                                if let Some(route) = &mut control.route { route.adopt_advertised(endpoints); }
                                let stale = if mode.background { Vec::new() } else { self.state.stale_selected_resync() };
                                (c, stale)
                            })?;
                            if !mode.background {
                                self.subscribe(&mut sock, subscribed.as_deref(), stale_targets).await?;
                            }
                            self.follow_selection(generation, &mut sock, &mut subscribed, mode.background).await?;
                            self.follow_watch(generation, &mut sock, &mut watched, mode.background).await?;
                            (c, None)
                        }
                        Err(_) if !mode.background || bg_bootstrap_pending => {
                            let d = bootstrap_retry_delay(mode.background, bootstrap_retries);
                            bootstrap_retries = bootstrap_retries.saturating_add(1);
                            (false, Some(d))
                        }
                        Err(_) => (false, None),
                    };
                    next_poll = Instant::now() + if repoll {
                        Duration::ZERO
                    } else if let Some(delay) = retry_delay {
                        delay
                    } else {
                        poll_rest(changed, self.state.busy())
                    };
                }
                _ = self.resume_probe.notified() => probe = true,
                _ = self.wake_reconnect.notified() => {
                    fetch = None;
                    repoll = false;
                    bootstrapped = false;
                    unauthorized = false;
                    next_poll = Instant::now();
                    bg_bootstrap_pending = true;
                    bootstrap_retries = 0;
                    probe = true;
                }
                _ = sleep_until(liveness.deadline()) => return Err(DisconnectReason::TransientNetwork),
            }
            if probe && liveness.wake_probe.is_none() {
                probe_id += 1;
                self.send_within(&mut sock, WsClientMsg::Ping { ts: probe_id }, WAKE_PROBE_TIMEOUT).await?;
                self.reset_backoff.store(true, Ordering::Release);
                liveness.wake_probe = Some((probe_id, Instant::now() + WAKE_PROBE_TIMEOUT));
            }
        }
    }

    async fn reconnect(&self, generation: u64) {
        self.reset_backoff.store(false, Ordering::Release);
        let _ = self.wake_reconnect.notified().now_or_never();
        let mut mode_rx = self.power_tx.subscribe();
        let (mut policy, mut sweep) = (BackoffPolicy::default(), Sweep::default());
        let mut outages = Vec::new();
        'sweep: loop {
            if !mode_rx.borrow_and_update().network_available {
                let _ = self.current(generation, |_| {
                    self.state.set_connection(ConnectionStatus::Disconnected);
                });
                while !mode_rx.borrow_and_update().network_available {
                    if mode_rx.changed().await.is_err() { return; }
                }
                reset_http_clients();
                policy.reset();
                outages.clear();
                sweep = Sweep::default();
                let _ = self.take_wake(&mut policy);
                let _ = self.wake_reconnect.notified().now_or_never();
                let _ = self.current(generation, |c| {
                    if let Some(route) = &c.route {
                        self.state.set_connection_details(
                            ConnectionStatus::Connecting,
                            Some(&route.active().http_base),
                            None,
                        );
                    }
                });
            }
            // Bootstrap may have changed the candidates during the previous exchange.
            let Ok(Some((targets, count))) = self.current(generation, |c| {
                c.route.as_ref().map(|r| (r.dial_order(sweep.failed), r.candidates.len()))
            }) else { return };
            outages.resize_with(count, Outage::default);
            let dial_epoch = mode_rx.borrow_and_update().network_epoch;
            let primary = targets[0].0;
            let failures = match self.race(&targets, &mut outages, &mut mode_rx, dial_epoch).await {
                Race::Won(idx, socket) => {
                    let Some((_, target)) = targets.iter().find(|(i, _)| *i == idx) else { return };
                    let promoted = self.current(generation, |c| if idx != primary && let Some(route) = &mut c.route {
                        route.active_idx = idx;
                        self.state.set_active_endpoint(&target.urls.http_base);
                    });
                    if promoted.is_err() { return; }
                    let Err(reason) = self.run_session(generation, target, socket, &mut policy, dial_epoch).await else { return };
                    vec![(idx, reason)]
                }
                Race::Lost(failures) => failures,
                Race::Interrupted => vec![(primary, DisconnectReason::TransientNetwork)],
            };
            // Candidates that failed side by side are settled in dial order, as if tried one by one.
            for (idx, mut reason) in failures {
                let Some((_, target)) = targets.iter().find(|(i, _)| *i == idx) else { continue 'sweep };
                let answered = outages[idx].answered;
                let cur_mode = *mode_rx.borrow_and_update();
                if self.handle_network_interruption(generation, cur_mode, dial_epoch, reason, &mut policy, &mut outages, &mut sweep) {
                    continue 'sweep;
                }
                // Don't wait for a DNS probe before trying an untested fallback.
                let repinned = if reason == DisconnectReason::TransientNetwork
                    && (count == 1 || policy.attempt() > 0 || answered)
                    && !self.reset_backoff.load(Ordering::Acquire)
                    && self.power_mode().network_available
                    && let Some(t) = &target.tunnel
                    && let Ok(doh) = Http::new(Some(t.clone()), DOH_TIMEOUT)
                {
                    let outage = &mut outages[idx];
                    tokio::select! {
                        r = self.diagnose(t, &doh, &target.urls.http_base, outage, &mut reason) => r,
                        _ = wait_network_lost(&mut mode_rx, dial_epoch) => false,
                    }
                } else {
                    false
                };
                let post_diag_mode = *mode_rx.borrow_and_update();
                if self.handle_network_interruption(generation, post_diag_mode, dial_epoch, reason, &mut policy, &mut outages, &mut sweep) {
                    continue 'sweep;
                }
                let background = self.power_mode().background;
                let mut fresh_sweep = false;
                let delay = self.current(generation, |c| {
                    let route = c.route.as_mut()?;
                    let had_live_session = c.outbound.is_some();
                    let woken = self.take_wake(&mut policy);
                    if woken || had_live_session {
                        // A successful Hello or a new network starts a fresh sweep.
                        outages.clear();
                        sweep = Sweep::default();
                        fresh_sweep = true;
                    }
                    (c.outbound, c.selection) = (None, None);
                    let tls_failed = sweep.tls_failed || reason == DisconnectReason::TlsError;
                    let delay = if (woken && (should_retry(reason) || reason == DisconnectReason::EndpointGone))
                        || (repinned && route.candidates.len() == 1)
                    {
                        if woken && !had_live_session && route.candidates.len() > 1 {
                            // Advance past a failing candidate so rapid network callbacks cannot pin the loop to a dead tunnel.
                            route.active_idx = (route.active_idx + 1) % route.candidates.len();
                        }
                        Some(0)
                    } else {
                        sweep.retry(route, reason, &mut policy, background)
                    };
                    if let Some(retry_in_ms) = delay {
                        let status = ConnectionStatus::Reconnecting { attempt: policy.attempt(), retry_in_ms };
                        let error = match reason {
                            _ if tls_failed => Some("tls_verification_failed"),
                            DisconnectReason::TransientNetwork | DisconnectReason::EndpointGone => Some("mac_unreachable"),
                            _ => None,
                        };
                        self.state.set_connection_details(status, Some(&route.active().http_base), error);
                    } else {
                        c.cancel.take();
                        if matches!(reason, DisconnectReason::AuthRevoked | DisconnectReason::UpdateRequired) { c.route = None; }
                        self.state.set_connection(reason.terminal_status());
                    }
                    delay
                });
                let Ok(Some(ms)) = delay else { return };
                if ms > 0 {
                    if self.backoff(ms, &mut policy, &mut mode_rx, dial_epoch).await {
                        reset_http_clients();
                        outages.clear();
                        sweep = Sweep::default();
                    }
                    continue 'sweep;
                }
                if fresh_sweep { continue 'sweep; }
            }
        }
    }
}

pub struct MobileCoreEngine { shared: Arc<Shared> }

impl std::fmt::Debug for MobileCoreEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MobileCoreEngine")
            .field("generation", &self.shared.generation.load(Ordering::Relaxed))
            .field("power_mode", &self.shared.power_mode())
            .field_with("state_version", |f| write!(f, "{}", self.shared.state.version()))
            .finish()
    }
}

impl MobileCoreEngine {
    pub fn new(on_change: OnChange) -> Result<Self, String> {
        let _ = shared_runtime()?;
        let (power_tx, _) = watch::channel(PowerMode::default());
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(0), control: Mutex::default(), state: MobileStateStore::default(),
            last_bootstrap_ms: AtomicU64::new(0),
            resume_probe: Notify::new(),
            on_change, reset_backoff: AtomicBool::new(false), wake_reconnect: Notify::new(), power_tx,
        });
        let mut engines = ENGINES.lock().unwrap_or_else(|e| e.into_inner());
        engines.retain(|e| e.strong_count() > 0);
        engines.push(Arc::downgrade(&shared));
        drop(engines);
        Ok(Self { shared })
    }

    pub(crate) fn request_approval_sync(&self) -> u64 {
        let mut ticket = 0;
        self.shared.power_tx.send_modify(|mode| {
            mode.approval_sync += 1;
            ticket = mode.approval_sync;
        });
        ticket
    }

    pub fn set_background(&self, background: bool) {
        self.shared.power_tx.send_if_modified(|mode| {
            if mode.background == background {
                return false;
            }
            mode.background.toggle();
            true
        });
    }

    pub fn set_network_available(&self, available: bool) {
        self.shared.power_tx.send_if_modified(|mode| {
            if mode.network_available == available {
                return false;
            }
            mode.network_available.toggle();
            if !available {
                mode.network_epoch = mode.network_epoch.wrapping_add(1);
            }
            true
        });
    }

    pub fn connect(&self, endpoint: &str, bearer_token: &str) -> Result<(), String> {
        let rt = shared_runtime()?;
        let mut control = self.shared.control();
        if control.shut_down { return Err("Mobile core has shut down".into()); }
        control.manually_disconnected = false;
        let result = match Route::new(endpoint, bearer_token) {
            Ok(route) if control.running() && control.route.as_ref().is_some_and(|r| {
                r.auth == route.auth && (r.same_or_superset(&route.candidates) || route.candidates.contains(r.active()))
            }) => {
                if let Some(current) = control.route.as_mut() {
                    current.merge(route.candidates);
                }
                if !self.shared.power_mode().network_available {
                    self.shared.state.set_connection(ConnectionStatus::Disconnected);
                    let v = self.shared.state.version();
                    drop(control);
                    (self.shared.on_change)(v);
                    return Ok(());
                }
                drop(control);
                self.network_changed();
                return Ok(());
            }
            Ok(route) => { self.start(rt, &mut control, route); Ok(()) }
            Err(message) => {
                self.shared.cancel(&mut control);
                control.route = None;
                self.shared.state.set_connection(ConnectionStatus::Error { message: message.clone() });
                Err(message)
            }
        };
        let v = self.shared.state.version();
        drop(control);
        (self.shared.on_change)(v);
        result
    }

    fn start(&self, rt: &Runtime, control: &mut Control, route: Route) {
        let generation = self.shared.cancel(control);
        self.shared.state.begin_connection(route.active().http_base.clone());
        control.route = Some(route);
        let (shared, previous, (cancel, cancelled)) = (self.shared.clone(), control.task.take(), oneshot::channel());
        control.cancel = Some(cancel);
        control.task = Some(rt.spawn(async move {
            if let Some(prev) = previous { drop(prev.await); }
            tokio::select! { biased; _ = cancelled => {}, _ = shared.reconnect(generation) => {} }
        }));
    }

    fn stop(&self, shut_down: bool) {
        let mut control = self.shared.control();
        if shut_down { if control.shut_down { return; } control.shut_down = true; }
        control.manually_disconnected = true;
        control.route = None;
        self.shared.cancel(&mut control);
        if shut_down && let Some(task) = control.task.take() { task.abort(); }
        let before = self.shared.state.version();
        self.shared.state.set_connection(ConnectionStatus::Disconnected);
        let v = self.shared.state.version();
        drop(control);
        if v != before { (self.shared.on_change)(v); }
    }

    pub fn disconnect(&self) { self.stop(false); }
    pub fn shutdown(&self) { self.stop(true); }
    pub fn dismiss_error(&self) { self.shared.update(MobileStateStore::dismiss_error); }
    pub(crate) fn last_bootstrap_ms(&self) -> u64 { self.shared.last_bootstrap_ms.load(Ordering::Relaxed) }
    pub(crate) fn drain_snapshot_arc(&self) -> Arc<String> { self.shared.state.drain_snapshot_arc() }
    pub fn drain_snapshot_json(&self) -> String { self.shared.state.drain_snapshot_json() }
    pub fn pair_device(ep: &str, code: &str, name: &str) -> String { Self::pair_device_replacing(ep, code, name, None) }
    #[optimize(size)]
pub fn fetch_session_transcript(ep: &str, bearer: &str, provider: &str, session_id: &str) -> String {
        fetch_session_transcript(ep, bearer, provider, session_id)
    }

    pub(crate) fn probe_connection(&self) {
        if self.shared.control().outbound.is_some() { self.shared.resume_probe.notify_one(); }
    }

    pub fn network_changed(&self) {
        reset_http_clients();
        let Ok(rt) = shared_runtime() else { return };
        let mut control = self.shared.control();
        if control.shut_down || control.manually_disconnected { return; }
        if control.running() {
            self.shared.wake();
        } else if let Some(route) = control.route.take() {
            self.start(rt, &mut control, route);
            let v = self.shared.state.version();
            drop(control);
            (self.shared.on_change)(v);
        }
    }

    pub fn send_command_json(&self, json: &str) -> Result<(), String> {
        self.queue_command(json).map_err(|(_, message)| message.into())
    }

    pub(crate) fn queue_command(&self, json: &str) -> Result<(), (&'static str, &'static str)> {
        if json.len() > MAX_COMMAND_BYTES {
            self.shared.update(|s| s.report_error(COMMAND_TOO_LARGE.0));
            return Err(COMMAND_TOO_LARGE);
        }
        let queued = match serde_json::from_str::<WsClientMsg>(json) {
            Ok(_) => match &self.shared.control().outbound {
                Some(tx) => tx.try_send(json.to_owned()).map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => QUEUE_FULL,
                    mpsc::error::TrySendError::Closed(_) => DEVICE_OFFLINE,
                }),
                None => Err(DEVICE_OFFLINE),
            },
            Err(_) => Err(INVALID_COMMAND),
        };
        queued.inspect_err(|(code, _)| self.shared.update(|s| s.report_error(code)))
    }

    pub fn select_thread(&self, thread_id: &str) {
        let control = self.shared.control();
        let before = self.shared.state.version();
        self.shared.state.select_thread((!thread_id.is_empty()).then(|| thread_id.into()));
        let v = self.shared.state.version();
        if v != before {
            if let Some(sel) = &control.selection { sel.send_replace(()); }
            drop(control);
            (self.shared.on_change)(v);
        }
    }

    pub fn watch_session(&self, provider: &str, session_id: &str) {
        let target = if session_id.trim().is_empty() {
            None
        } else {
            let p = match provider.trim().to_ascii_lowercase().as_str() {
                "codex" => Some(Provider::Codex),
                "claude" => Some(Provider::Claude),
                "antigravity" => Some(Provider::Antigravity),
                _ => None,
            };
            p.map(|p| (p, session_id.trim().to_owned()))
        };
        let control = self.shared.control();
        let before = self.shared.state.version();
        self.shared.state.watch_session(target);
        let v = self.shared.state.version();
        if v != before {
            if let Some(sel) = &control.selection { sel.send_replace(()); }
            drop(control);
            (self.shared.on_change)(v);
        }
    }

    #[optimize(size)]
    pub fn pair_device_replacing(ep: &str, code: &str, name: &str, replace_bearer: Option<&str>) -> String {
        json_result(run_blocking(async {
            let urls = validate_endpoint_url(ep)?;
            let http = Http::new(Tunnel::of(&urls.http_base), PAIR_ATTEMPT_TIMEOUT)?;
            let r = pair_with_retries(&http, &urls.http_base, code, name, replace_bearer, &PAIR_RETRY_DELAYS).await?;
            Ok(json!({"ok": true, "device_id": r.device_id, "bearer_token": r.bearer_token, "allow_write": r.allow_write, "allow_approvals": r.allow_approvals}))
        }))
    }
}

impl Drop for MobileCoreEngine { fn drop(&mut self) { self.shutdown(); } }

#[derive(Deserialize, Serialize)]
struct PairResponse { device_id: String, bearer_token: String, allow_write: bool, allow_approvals: bool }

#[optimize(size)]
fn json_result(res: Result<Value, String>) -> String {
    res.unwrap_or_else(|error| json!({"ok": false, "error": error})).to_string()
}

async fn read_pair_response(resp: reqwest::Response) -> Result<Option<PairResponse>, String> {
    let status = resp.status();
    if status.is_success() {
        let bytes = match read_bounded_body(resp, MAX_PAIR_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(BodyError::TooLarge) => return Err("Invalid pairing response".into()),
            Err(BodyError::Transport(_)) => return Ok(None),
        };
        return match serde_json::from_slice(&bytes) {
            Ok(creds) => Ok(Some(creds)),
            Err(e) if e.is_eof() => Ok(None),
            Err(_) => Err("Invalid pairing response".into()),
        };
    }
    if status.is_server_error() { return Ok(None); }
    match status {
        reqwest::StatusCode::FORBIDDEN => if forbidden_revoked(resp).await { Err("pairing_rejected".into()) } else { Ok(None) },
        reqwest::StatusCode::TOO_MANY_REQUESTS => Err("Too many pairing attempts. Wait a minute and try again.".into()),
        reqwest::StatusCode::BAD_REQUEST => {
            let body = read_bounded_body(resp, MAX_PAIR_BODY_BYTES).await.unwrap_or_default();
            let detail = String::from_utf8_lossy(&body);
            if detail.contains("device_name") || detail.contains("device name") { Err("Invalid device name. Choose another name and try again.".into()) }
            else { Err("pairing_rejected".into()) }
        }
        _ if status.is_client_error() => Err("pairing_rejected".into()),
        _ => Err("mac_unreachable".into()),
    }
}

fn pairing_request(invite_code: &str, device_name: &str, replace_bearer: Option<&str>) -> Value {
    let mut body = json!({ "code": invite_code.trim(), "device_name": device_name, "client_nonce": format!("{:032x}", rand::random::<u128>()) });
    if let Some((id, proof)) = pairing_replace_proof(invite_code, replace_bearer) {
        (body["replace_device_id"], body["replace_proof"]) = (json!(id), json!(proof));
    }
    body
}

async fn pair_with_retries(http: &Http, base: &str, code: &str, name: &str, replace_bearer: Option<&str>, delays: &[Duration]) -> Result<PairResponse, String> {
    let (url, body) = (format!("{base}/api/remote/pair"), pairing_request(code, name, replace_bearer));
    for attempt in 0..=delays.len() {
        match http.send(|c| c.post(&url).json(&body)).await {
            Ok(resp) => if let Some(creds) = read_pair_response(resp).await? { return Ok(creds); },
            Err(err) if http_certificate_rejected(&err) => return Err("tls_verification_failed".into()),
            Err(_) => {}
        }
        if let Some(d) = delays.get(attempt) { sleep(*d).await; }
    }
    Err("Could not reach pairing endpoint".into())
}

fn run_blocking<T: Send>(request: impl Future<Output = Result<T, String>> + Send) -> Result<T, String> {
    let rt = shared_runtime()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(|| rt.block_on(request)).join()).unwrap_or_else(|_| Err("Request failed".into()))
    } else {
        rt.block_on(request)
    }
}

pub fn pair_device(ep: &str, code: &str, name: &str) -> String { MobileCoreEngine::pair_device(ep, code, name) }

/// Percent-encodes `segments` below `/api/remote`, ready to append to any candidate base.
fn remote_path(segments: &[&str]) -> Result<String, String> {
    let mut url = Url::parse("http://localhost/api/remote").map_err(|_| "Invalid endpoint URL")?;
    url.path_segments_mut().map_err(|_| "Invalid endpoint URL")?.extend(segments);
    Ok(url.path().to_owned())
}

#[optimize(size)]
pub fn fetch_session_transcript(ep: &str, bearer: &str, provider: &str, session_id: &str) -> String {
    json_result(run_blocking(async {
        let auth = bearer_header(bearer)?;
        let bases = trusted_bases(ep, &auth)?;
        if provider.is_empty() || session_id.is_empty() { return Err("session_unavailable".into()); }
        let path = remote_path(&["sessions", provider, session_id])?;
        let (status, bytes) = send_across(&bases, HANDSHAKE_TIMEOUT, Repeat::Safe, |c, base| {
            c.get(format!("{base}{path}")).header(AUTHORIZATION, &auth)
        }, |resp| async move {
            let status = resp.status();
            if status.is_success() { return remote_bytes(resp).await; }
            if status == reqwest::StatusCode::FORBIDDEN && forbidden_revoked(resp).await {
                return Err(ReplyError::Final("auth_revoked"));
            }
            Ok((status, Vec::new()))
        }).await?;
        match status.as_u16() {
            200..300 => {}
            401 => return Err("auth_revoked".into()),
            404 | 410 => return Err("session_unavailable".into()),
            s => return Err(format!("http_{s}")),
        }
        match serde_json::from_slice(&bytes).map_err(|_| "invalid_response")? {
            transcript @ Value::Object(_) => Ok(json!({"ok": true, "transcript": transcript})),
            _ => Err("invalid_response".into()),
        }
    }))
}

enum RemoteRequest<'a> {
    Quotas { lang: &'a str, range: &'a str },
    SearchSessions { query: &'a str, provider: &'a str, limit: &'a str, scope: &'a str },
    Action { route: &'static str, body: Value },
}

impl RemoteRequest<'_> {
    #[optimize(size)]
    fn execute(&self, ep: &str, bearer: &str, timeout_secs: u64) -> String {
        json_result(run_blocking(async {
            let auth = bearer_header(bearer)?;
            let (bases, limit) = (trusted_bases(ep, &auth)?, Duration::from_secs(timeout_secs));
            let get = async |path: &str| send_across(&bases, limit, Repeat::Safe, |c, base| {
                c.get(format!("{base}{path}")).header(AUTHORIZATION, &auth)
            }, remote_bytes).await;
            let (status, bytes) = match self {
                Self::Quotas { lang, range } => {
                    let q = url::form_urlencoded::Serializer::new(String::new()).append_pair("lang", lang).append_pair("range", range).finish();
                    get(&format!("/api/remote/quotas?{q}")).await?
                }
                Self::SearchSessions { query, provider, limit, scope } => {
                    let q = {
                        let mut ser = url::form_urlencoded::Serializer::new(String::new());
                        ser.append_pair("q", query);
                        ser.append_pair("scope", scope);
                        if !provider.is_empty() { ser.append_pair("provider", provider); }
                        if !limit.is_empty() { ser.append_pair("limit", limit); }
                        ser.finish()
                    };
                    let path = format!("/api/remote/sessions/search?{q}");
                    let first = get(&path).await?;
                    if path_failure(first.0) {
                        sleep(Duration::from_millis(250)).await;
                        get(&path).await?
                    } else {
                        first
                    }
                }
                Self::Action { route, body } => send_across(&bases, limit, Repeat::OnlyIfUndelivered, |c, base| {
                    c.post(format!("{base}/api/remote/{route}")).header(AUTHORIZATION, &auth).json(body)
                }, remote_bytes).await?,
            };
            self.parse_reply(status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }))
    }

    #[optimize(size)]
    fn parse_reply(&self, status: reqwest::StatusCode, body: Value) -> Result<Value, String> {
        // A gateway error can race an activation already running on the Mac.
        if status.is_server_error() && matches!(self, Self::Action { route: "accounts/activate", .. }) {
            return Err(format!("http_{}", status.as_u16()));
        }
        if !status.is_success() || body["ok"] == false {
            if let Some(err) = body["error"].as_str().or_else(|| body["message"].as_str()) { return Err(err.into()); }
            let forbidden = if matches!(self, Self::Action { .. }) { "write access required" } else { "access denied" };
            return Err(match status.as_u16() { 401 => "unauthorized".into(), 403 => forbidden.into(), 200..300 => "action_failed".into(), c => format!("http_{c}") });
        }
        match self {
            Self::Quotas { .. } if body["generated_at"].is_string() => Ok(json!({"ok": true, "quotas": body})),
            Self::SearchSessions { .. } if body["hits"].is_array() => Ok(json!({"ok": true, "search": body})),
            Self::Action { .. } if body["ok"] == true => Ok(body),
            _ => Err("invalid_response".into()),
        }
    }
}

fn nonempty(v: &str) -> Option<String> { (!v.is_empty()).then(|| v.to_owned()) }

pub fn search_remote_sessions(ep: &str, b: &str, query: &str, provider: &str, limit: &str, scope: &str) -> String {
    RemoteRequest::SearchSessions { query, provider, limit, scope }.execute(ep, b, 15)
}
pub fn fetch_remote_quotas(ep: &str, b: &str, lang: &str, range: &str) -> String {
    RemoteRequest::Quotas { lang, range }.execute(ep, b, 25)
}
pub fn refresh_remote_quotas(ep: &str, b: &str, account_id: &str, lang: &str, range: &str) -> String {
    RemoteRequest::Action { route: "quotas/refresh", body: json!(RemoteRefreshQuotasReq { account_id: nonempty(account_id), lang: nonempty(lang), range: nonempty(range) }) }.execute(ep, b, 45)
}
pub fn start_remote_5h(ep: &str, b: &str, account_id: &str, window_id: &str, lang: &str, range: &str) -> String {
    RemoteRequest::Action { route: "quotas/start-5h", body: json!(RemoteStart5hReq { account_id: account_id.into(), window_id: nonempty(window_id), lang: nonempty(lang), range: nonempty(range) }) }.execute(ep, b, 45)
}
pub fn activate_remote_account(ep: &str, b: &str, provider: &str, account_id: &str) -> String {
    let Ok(provider) = serde_json::from_value(json!(provider)) else { return json!({"ok": false, "error": "invalid_provider"}).to_string(); };
    RemoteRequest::Action { route: "accounts/activate", body: json!(RemoteActivateAccountReq { provider, account_id: account_id.into() }) }.execute(ep, b, 25)
}
pub fn toggle_remote_notifications(ep: &str, b: &str, enabled: bool) -> String {
    RemoteRequest::Action { route: "notifications", body: json!(RemoteToggleNotificationsReq { enabled }) }.execute(ep, b, 15)
}

fn is_valid_attachment_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 180
        && !id.starts_with('.')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn percent_encode_attachment_name(name: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let trimmed = name.trim();
    let src = if trimmed.is_empty() { "attachment" } else { trimmed };
    let mut out = String::with_capacity(src.len());
    for b in src.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn sanitize_attachment_mime(mime: &str) -> String {
    let base = mime.trim();
    if !base.is_empty()
        && base.len() <= 256
        && base.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && HeaderValue::from_str(base).is_ok()
    {
        base.to_owned()
    } else {
        "application/octet-stream".to_owned()
    }
}

fn infer_attachment_kind(mime: &str, name: &str) -> &'static str {
    let head = mime
        .as_bytes()
        .split_once(|&b| b == b';')
        .and_then(|(h, _)| std::str::from_utf8(h).ok())
        .unwrap_or(mime);
    let norm = head.trim().to_ascii_lowercase();
    if norm.starts_with("image/") { return "image"; }
    if norm.starts_with("video/") { return "video"; }
    if norm.starts_with("audio/") { return "audio"; }
    if norm == "application/pdf" { return "pdf"; }
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "heif" | "bmp" | "svg" => "image",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "3gp" | "m4v" => "video",
        "mp3" | "m4a" | "aac" | "wav" | "ogg" | "flac" | "opus" | "amr" => "audio",
        "pdf" => "pdf",
        _ => "file",
    }
}

#[optimize(size)]
pub fn upload_remote_attachment(ep: &str, bearer: &str, file_path: &str, file_name: &str, mime: &str) -> String {
    json_result(run_blocking(async {
        let auth = bearer_header(bearer)?;
        let bases = trusted_bases(ep, &auth)?;
        let path = std::path::Path::new(file_path);
        let meta = std::fs::metadata(path).map_err(|_| "file_not_found".to_owned())?;
        if !meta.is_file() { return Err("invalid_file".into()); }
        let file_len = meta.len();
        if file_len == 0 { return Err("empty_file".into()); }
        if file_len > MAX_ATTACHMENT_UPLOAD_BYTES { return Err("attachment_too_large".into()); }
        let bytes = std::fs::read(path).map_err(|_| "file_read_failed".to_owned())?;
        if bytes.is_empty() { return Err("empty_file".into()); }
        if bytes.len() as u64 > MAX_ATTACHMENT_UPLOAD_BYTES { return Err("attachment_too_large".into()); }
        let actual_size = bytes.len() as u64;

        let clean_name = file_name.trim().trim_prefix('/');
        let display_name = if clean_name.is_empty() {
            path.file_name().and_then(|n| n.to_str()).unwrap_or("attachment")
        } else {
            clean_name
        };
        let encoded_name = percent_encode_attachment_name(display_name);
        let clean_mime = sanitize_attachment_mime(mime);
        let content_type = HeaderValue::from_str(&clean_mime).map_err(|_| "invalid_mime".to_owned())?;
        let name_header = HeaderValue::from_str(&encoded_name).map_err(|_| "invalid_name".to_owned())?;
        let bytes = Bytes::from(bytes);
        let resp = send_across(&bases, ATTACHMENT_TIMEOUT, Repeat::OnlyIfUndelivered, |c, base| {
            c.post(format!("{base}/api/remote/attachments"))
                .header(AUTHORIZATION, &auth)
                .header(reqwest::header::CONTENT_TYPE, &content_type)
                .header("x-attachment-name", &name_header)
                .header("x-attachment-mime", &content_type)
                .body(bytes.clone())
        }, |resp| std::future::ready(Ok(resp))).await?;
        let status = resp.status();
        match status.as_u16() {
            200..300 => {}
            401 => return Err("auth_revoked".into()),
            403 => return Err(if forbidden_revoked(resp).await { "auth_revoked" } else { "write access required" }.into()),
            413 => return Err("attachment_too_large".into()),
            s => {
                let err_body = read_remote_json(resp).await.unwrap_or(Value::Null);
                if let Some(msg) = err_body["error"].as_str().or_else(|| err_body["message"].as_str()) {
                    return Err(msg.into());
                }
                return Err(format!("http_{s}"));
            }
        }
        let body = read_remote_json(resp).await?;
        let id = body["id"].as_str().filter(|s| is_valid_attachment_id(s)).ok_or_else(|| "invalid_response".to_owned())?;
        let out_name = body["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(display_name);
        let out_mime = body["mime"].as_str().filter(|s| !s.is_empty()).unwrap_or(&clean_mime);
        let out_size = body["size"].as_u64().unwrap_or(actual_size);
        let out_kind = body["kind"].as_str().filter(|s| !s.is_empty()).unwrap_or_else(|| infer_attachment_kind(out_mime, out_name));
        Ok(json!({
            "ok": true,
            "id": id,
            "name": out_name,
            "mime": out_mime,
            "size": out_size,
            "kind": out_kind,
        }))
    }))
}

/// Each candidate writes a fresh temporary file. Only a complete download replaces the destination.
#[optimize(size)]
async fn save_attachment(mut resp: reqwest::Response, dest: &std::path::Path) -> Result<u64, ReplyError> {
    use std::io::Write;
    let write_failed = |_| ReplyError::Final("file_write_failed");
    if resp.content_length().is_some_and(|n| n > MAX_ATTACHMENT_DOWNLOAD_BYTES) {
        return Err(ReplyError::Final("attachment_too_large"));
    }
    let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent).map_err(write_failed)?;
    let base_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("attachment");
    let tmp_path = parent.join(format!(".{base_name}.tmp-{}-{}", std::process::id(), rand::random::<u64>()));
    let mut file = std::fs::File::create(&tmp_path).map_err(write_failed)?;
    let result = async {
        let mut total = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(ReplyError::Transport)? {
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_ATTACHMENT_DOWNLOAD_BYTES {
                return Err(ReplyError::Final("attachment_too_large"));
            }
            file.write_all(&chunk).map_err(write_failed)?;
        }
        file.flush().map_err(write_failed)?;
        drop(file);
        std::fs::rename(&tmp_path, dest).map_err(write_failed)?;
        Ok(total)
    }.await;
    if result.is_err() { let _ = std::fs::remove_file(&tmp_path); }
    result
}

#[optimize(size)]
pub fn download_remote_attachment(ep: &str, bearer: &str, attachment_id: &str, dest_path: &str) -> String {
    json_result(run_blocking(async {
        let auth = bearer_header(bearer)?;
        let bases = trusted_bases(ep, &auth)?;
        if !is_valid_attachment_id(attachment_id) { return Err("invalid_attachment_id".into()); }
        let dest_trimmed = dest_path.trim();
        if dest_trimmed.is_empty() { return Err("invalid_destination".into()); }
        let dest = std::path::Path::new(dest_trimmed);
        // The id is limited to unreserved characters above, so it needs no escaping.
        let result = send_across(&bases, ATTACHMENT_TIMEOUT, Repeat::Safe, |c, base| {
            c.get(format!("{base}/api/remote/attachments/{attachment_id}")).header(AUTHORIZATION, &auth)
        }, |resp| async move {
            if !resp.status().is_success() { return Ok(Err(resp)); }
            save_attachment(resp, dest).await.map(Ok)
        }).await?;
        match result {
            Ok(total) => Ok(json!({ "ok": true, "path": dest_trimmed, "size": total })),
            Err(resp) => Err(match resp.status().as_u16() {
                401 => "auth_revoked".into(),
                403 => if forbidden_revoked(resp).await { "auth_revoked" } else { "http_403" }.into(),
                404 | 410 => "attachment_not_found".into(),
                413 => "attachment_too_large".into(),
                s => format!("http_{s}"),
            }),
        }
    }))
}

/// The in-memory HTTP fixtures receive the whole exchange at once. Preserve response headers
/// and treat an early EOF as a failed exchange, just as the TCP body reader does.
#[cfg(test)]
pub(crate) fn fixture_response(reply: &str) -> Option<reqwest::Response> {
    use tokio_tungstenite::tungstenite::http::Response;
    let (head, body) = reply.split_once("\r\n\r\n")?;
    let status = head.split_ascii_whitespace().nth(1)?.parse::<u16>().ok()?;
    let mut response = Response::builder().status(status);
    for line in head.lines().skip(1) {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") && value.trim().parse::<usize>().ok()? > body.len() {
            return None;
        }
        response = response.header(name, value.trim());
    }
    Some(response.body(body.to_owned()).ok()?.into())
}

// Keep the loopback integration tests runnable in sandboxes that deny bind(2).
// Only PermissionDenied selects duplex streams. On normal hosts use real TCP and reqwest.
#[cfg(test)]
mod fixtures {
    use super::*;
    use std::{io, sync::atomic::AtomicU16};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio_tungstenite::tungstenite::http::Response;

    static PORTS: LazyLock<Mutex<HashMap<u16, mpsc::UnboundedSender<DuplexStream>>>> = LazyLock::new(Mutex::default);
    static NEXT_PORT: AtomicU16 = AtomicU16::new(30_000);

    pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
    impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
    pub enum Listener {
        Tcp(tokio::net::TcpListener),
        Memory(SocketAddr, mpsc::UnboundedReceiver<DuplexStream>),
    }
    impl Listener {
        pub async fn bind() -> Self {
            match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                Ok(l) => Self::Tcp(l),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Self::memory(),
                Err(e) => panic!("loopback fixture: {e}"),
            }
        }
        pub fn memory() -> Self {
            let port = NEXT_PORT.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = mpsc::unbounded_channel();
            PORTS.lock().unwrap().insert(port, tx);
            Self::Memory((Ipv4Addr::LOCALHOST, port).into(), rx)
        }
        pub fn addr(&self) -> SocketAddr {
            match self { Self::Tcp(l) => l.local_addr().unwrap(), Self::Memory(addr, _) => *addr }
        }
        pub async fn accept(&mut self) -> io::Result<BufReader<Box<dyn Stream>>> {
            let stream: Box<dyn Stream> = match self {
                Self::Tcp(l) => Box::new(l.accept().await?.0),
                Self::Memory(_, rx) => Box::new(rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?),
            };
            Ok(BufReader::new(stream))
        }
    }

    pub fn connect(port: Option<u16>) -> Option<io::Result<DuplexStream>> {
        let tx = PORTS.lock().unwrap().get(&port?)?.clone();
        let (client, server) = duplex(65_536);
        Some(tx.send(server).map(|_| client).map_err(|_| io::ErrorKind::ConnectionRefused.into()))
    }

    // Our synthetic HTTP servers only use fixed-length, connection-close responses.
    pub async fn send(req: reqwest::Request, pin: Option<Ipv4Addr>) -> Option<reqwest::Result<reqwest::Response>> {
        let url = req.url();
        // As in the bots fixture, let reqwest classify a refused connection before any bytes were sent.
        let mut stream = connect(url.port())?.ok()?;
        let exchange = async {
            if pin != Some(Ipv4Addr::LOCALHOST) && url.host_str() != Some("127.0.0.1") { return None; }
            let body = req.body().and_then(reqwest::Body::as_bytes).unwrap_or_default();
            let mut head = format!("{} {} HTTP/1.1\r\n", req.method(), &url[url::Position::BeforePath..]);
            for (name, value) in req.headers() { head.push_str(&format!("{name}: {}\r\n", value.to_str().ok()?)); }
            head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
            stream.write_all(head.as_bytes()).await.ok()?;
            stream.write_all(body).await.ok()?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.ok()?;
            fixture_response(&reply)
        };
        Some(match exchange.await {
            Some(response) => Ok(response),
            None => reqwest::Response::from(Response::builder().status(502).body("").unwrap()).error_for_status(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello, snapshot};
    use fixtures::Listener;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio_tungstenite::{accept_async, tungstenite::{http::Response, protocol::{CloseFrame, Role}}};

    type Session = JoinHandle<Result<(), DisconnectReason>>;
    impl Route { fn target(&self) -> DialTarget { self.dial_order(0).swap_remove(0).1 } }
    // Network-change tests invalidate process-wide caches used by the tunnel fixtures.
    static CACHE_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    fn no_bootstrap() -> Box<BootstrapSource> { Box::new(|| Box::pin(pending())) }
    fn ui(e: &MobileCoreEngine) -> Value { serde_json::from_str(&e.drain_snapshot_json()).unwrap() }
    fn port_of(base: &str) -> u16 { Url::parse(base).unwrap().port().unwrap() }
    fn drain(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> { std::iter::from_fn(|| rx.try_recv().ok()).collect() }
    fn cold(id: &str) -> WsClientMsg { WsClientMsg::Subscribe { targets: vec![SubscribeTarget { thread_id: id.into(), epoch: None, after_seq: 0 }] } }
    fn engine_viewing(id: &str) -> MobileCoreEngine {
        let e = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        e.shared.state.apply_server_msg(WsServerMsg::Snapshot { snapshot: snapshot(id) });
        e.select_thread(id);
        e
    }
    async fn link_buffering(buf: usize, e: &MobileCoreEngine, bs: Box<BootstrapSource>) -> (WebSocketStream<DuplexStream>, Session) {
        let (a, b) = duplex(buf);
        let (client, peer) = (WebSocketStream::from_raw_socket(a, Role::Client, None).await, WebSocketStream::from_raw_socket(b, Role::Server, None).await);
        let shared = e.shared.clone();
        let dial_epoch = shared.power_mode().network_epoch;
        (peer, tokio::spawn(async move { shared.exchange(0, client, &mut BackoffPolicy::seeded(2), &*bs, false, dial_epoch).await }))
    }
    async fn link(e: &MobileCoreEngine, bs: Box<BootstrapSource>) -> (WebSocketStream<DuplexStream>, Session) { link_buffering(8192, e, bs).await }
    async fn eventually(e: &MobileCoreEngine, done: impl Fn(&Value) -> bool) -> Value {
        timeout(Duration::from_secs(8), async { loop { let s = ui(e); if done(&s) { return s; } sleep(Duration::from_millis(10)).await; } }).await.expect("timeout")
    }
    async fn incoming(peer: &mut WebSocketStream<DuplexStream>) -> WsClientMsg {
        serde_json::from_slice(&timeout(Duration::from_secs(2), peer.next()).await.unwrap().unwrap().unwrap().into_data()).unwrap()
    }
    async fn push(peer: &mut WebSocketStream<DuplexStream>, msg: WsServerMsg) { peer.send(Message::text(serde_json::to_string(&msg).unwrap())).await.unwrap(); }
    async fn push_raw(peer: &mut WebSocketStream<DuplexStream>, frame: Value) { peer.send(Message::text(frame.to_string())).await.unwrap(); }
    fn http_reply(status: &str, body: &Value) -> String {
        let b = body.to_string();
        format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}", b.len())
    }
    async fn canned(reply: String) -> (String, mpsc::UnboundedReceiver<String>) {
        let mut l = Listener::bind().await;
        let (base, (seen, reqs)) = (format!("http://{}", l.addr()), mpsc::unbounded_channel());
        tokio::spawn(async move {
            while let Ok(mut s) = l.accept().await {
                let (reply, seen) = (reply.clone(), seen.clone());
                tokio::spawn(async move {
                    let (mut head, mut chunk) = (Vec::new(), [0; 1024]);
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut chunk).await { Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]), _ => return }
                    }
                    drop(seen.send(String::from_utf8_lossy(&head).into_owned()));
                    drop(s.write_all(reply.as_bytes()).await);
                    drop(s.shutdown().await);
                });
            }
        });
        (base, reqs)
    }
    async fn gateway(greeting: Value, index: Value) -> (String, mpsc::UnboundedReceiver<String>) {
        gateway_after(vec![], greeting, index).await
    }
    async fn gateway_after(initial: Vec<String>, greeting: Value, index: Value) -> (String, mpsc::UnboundedReceiver<String>) {
        let mut l = Listener::bind().await;
        let (ep, (seen, reqs)) = (format!("http://{}", l.addr()), mpsc::unbounded_channel());
        tokio::spawn(async move {
            let mut replies = initial.into_iter();
            while let Ok(mut s) = l.accept().await {
                let reply = replies.next();
                let (greeting, index, seen) = (greeting.to_string(), index.to_string(), seen.clone());
                tokio::spawn(async move {
                    let head = s.fill_buf().await.unwrap();
                    let len = head.len();
                    let hs = String::from_utf8_lossy(head).to_lowercase();
                    drop(seen.send(hs.clone()));
                    if let Some(reply) = reply {
                        s.read_exact(&mut vec![0; len]).await.unwrap();
                        s.write_all(reply.as_bytes()).await.unwrap();
                    } else if hs.starts_with("get /api/remote/bootstrap ") {
                        let r = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{index}", index.len());
                        s.read_exact(&mut vec![0; len]).await.unwrap(); s.write_all(r.as_bytes()).await.unwrap(); drop(s.shutdown().await);
                    } else {
                        let mut sock = accept_async(s).await.unwrap();
                        sock.send(Message::text(greeting)).await.unwrap();
                        while sock.next().await.is_some_and(|f| f.is_ok()) {}
                    }
                });
            }
        });
        (ep, reqs)
    }
    async fn refused() -> String { format!("http://{}", Listener::bind().await.addr()) }
    fn tunnel_route(base: &str, doh: &str, pinned_port: u16) -> Route {
        let mut route = Route::new(base, "device-token").unwrap();
        route.tunnels.insert(0, Tunnel { host: format!("fixture-{}.trycloudflare.com", port_of(doh)), port: pinned_port, doh_url: format!("{doh}/dns-query") });
        route
    }
    fn start_route(engine: &MobileCoreEngine, route: Route) {
        engine.start(shared_runtime().unwrap(), &mut engine.shared.control(), route);
    }

    #[test]
    fn route_normalizes_deduplicates_and_backs_off_once_per_sweep() {
        let input = "\n https://One.trycloudflare.com:443/ \r\nnot a url\nhttp://outside.example\n\
                     http://100.64.0.2:4748/\nhttps://one.trycloudflare.com\n  \n";
        let mut route = Route::new(input, "fixture").unwrap();
        assert_eq!(route.active_idx, 0);
        assert_eq!(route.active().http_base, "https://one.trycloudflare.com");
        assert_eq!(route.candidates.len(), 2);
        assert_eq!(route.candidates[1].ws_url, "ws://100.64.0.2:4748/ws/chat");
        for invalid in ["", "   \n\r", "http://example.net\nhttps://example.org/?private"] {
            assert!(Route::new(invalid, "fixture").is_err());
        }
        let mut sweep = Sweep::default();
        let mut policy = BackoffPolicy::seeded(4);
        assert_eq!(sweep.retry(&mut route, DisconnectReason::TlsError, &mut policy, false), Some(0));
        assert_eq!((route.active_idx, policy.attempt()), (1, 0));
        assert_eq!(sweep.retry(&mut route, DisconnectReason::TlsError, &mut policy, false), Some(30_000));
        assert_eq!((route.active_idx, policy.attempt()), (0, 1));
        for attempt in 2..=4 {
            assert_eq!(sweep.retry(&mut route, DisconnectReason::EndpointGone, &mut policy, false), Some(0));
            assert!(sweep.retry(&mut route, DisconnectReason::TransientNetwork, &mut policy, false).is_some());
            assert_eq!((route.active_idx, policy.attempt()), (0, attempt));
        }
        assert_eq!(sweep.retry(&mut route, DisconnectReason::EndpointGone, &mut policy, false), Some(0));
        assert_eq!(sweep.retry(&mut route, DisconnectReason::EndpointGone, &mut policy, false), None);
    }

    #[tokio::test]
    async fn quick_tunnel_530_fails_over_and_learns_a_replacement_from_bootstrap() {
        let (edge, mut attempts) = canned(http_reply("530 Origin DNS Error", &json!({"code":1033}))).await;
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status":3}))).await;
        let mut fallback = Listener::bind().await;
        let second = format!("http://{}", fallback.addr());
        let greeting = serde_json::to_value(hello(vec![snapshot("t").thread])).unwrap();
        let (third, mut requests) = gateway(greeting.clone(), json!({"threads":[snapshot("t").thread]})).await;
        let engine = engine_viewing("t");
        let route = tunnel_route(&format!("{edge}/\ninvalid\n{second}\n{edge}"), &doh, port_of(&edge));
        start_route(&engine, route);
        let stream = timeout(Duration::from_secs(2), fallback.accept()).await.unwrap().unwrap();
        let mut peer = accept_async(stream).await.unwrap();
        peer.send(Message::text(greeting.to_string())).await.unwrap();
        let mut http = timeout(Duration::from_secs(2), fallback.accept()).await.unwrap().unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") { assert_ne!(http.read_line(&mut head).await.unwrap(), 0); }
        assert!(head.starts_with("GET /api/remote/bootstrap "));
        let bootstrap = json!({"threads": [snapshot("t").thread], "endpoints": [
            format!("{third}/"), "http://outside.invalid", second, third
        ]});
        http.write_all(http_reply("200 OK", &bootstrap).as_bytes()).await.unwrap();
        drop(http);
        let state = eventually(&engine, |u| u["advertised_endpoints"].is_array()).await;
        assert_eq!(state["connection"]["status"], "connected");
        assert_eq!(state["endpoint"], second);
        assert_eq!(state["advertised_endpoints"], json!([third, second]));
        assert_eq!(state["selected_thread_id"], "t");
        assert_eq!(drain(&mut attempts).len(), 1);
        assert!(drain(&mut lookups).is_empty());
        assert_eq!(engine.shared.control().route.as_ref().unwrap().candidates.len(), 3);

        // Drop the fallback without a close frame. The learned address is next in order.
        drop(peer);
        let state = eventually(&engine, |u| u["endpoint"] == third && u["connection"]["status"] == "connected").await;
        assert_eq!(state["selected_thread_id"], "t");
        assert!(state["last_error"].is_null() && attempts.try_recv().is_err());
        assert!(requests.try_recv().unwrap().starts_with("get /ws/chat "));
        assert_eq!(engine.shared.generation.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn confirmed_gone_plus_unreachable_is_retryable_but_two_dead_tunnels_need_repair() {
        let (doh, _) = canned(http_reply("200 OK", &json!({"Status":3}))).await;
        let (edge, mut requests) = canned(http_reply("404 Not Found", &json!({}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        start_route(&engine, tunnel_route(&format!("{edge}\n{}", refused().await), &doh, port_of(&edge)));
        let state = eventually(&engine, |u| u["connection"]["attempt"].as_u64().unwrap_or(0) >= 2).await;
        assert!(drain(&mut requests).iter().any(|h| h.starts_with("GET /api/remote/health ")));
        assert_eq!(state["connection"]["status"], "reconnecting");
        assert_eq!(state["last_error"], "mac_unreachable");
        assert!(engine.shared.control().running());
        engine.shutdown();

        let (other, mut checks) = canned(http_reply("404 Not Found", &json!({}))).await;
        let mut route = tunnel_route(&format!("{edge}\n{other}"), &doh, port_of(&edge));
        route.tunnels.insert(1, tunnel_route(&other, &doh, port_of(&other)).target().tunnel.unwrap());
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        start_route(&engine, route);
        let state = eventually(&engine, |u| u["connection"]["status"] == "repair_required").await;
        assert_eq!(state["connection"]["message"], "endpoint_gone");
        for reqs in [&mut requests, &mut checks] {
            assert!(drain(reqs).iter().any(|h| h.starts_with("GET /api/remote/health ")));
        }
    }

    #[tokio::test]
    async fn repeated_connect_preserves_the_socket_and_sticky_fallback() {
        let (first, mut failed) = canned(http_reply("503 Unavailable", &json!({}))).await;
        let (second, mut requests) = gateway(serde_json::to_value(hello(vec![])).unwrap(), json!({})).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let input = format!("{first}\n{second}");
        engine.connect(&input, "fixture").unwrap();
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        let generation = || engine.shared.generation.load(Ordering::Relaxed);
        let original = engine.shared.control().outbound.clone().unwrap();
        let _cache = CACHE_TEST.lock().await;
        engine.connect(&format!(" {first}/\n{second}\n{first}"), "fixture").unwrap();
        assert_eq!(generation(), 1);
        assert_eq!(ui(&engine)["endpoint"], second);
        assert!(original.same_channel(engine.shared.control().outbound.as_ref().unwrap()));
        // Reordered or pruned subset with the same bearer must also preserve the live socket.
        engine.connect(&format!("{second}\n{first}"), "fixture").unwrap();
        engine.connect(&second, "fixture").unwrap();
        assert_eq!(generation(), 1);
        assert!(original.same_channel(engine.shared.control().outbound.as_ref().unwrap()));
        let task = engine.shared.control().task.take().unwrap();
        task.abort();
        drop(task.await);
        engine.network_changed();
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(generation(), 2);
        assert_eq!(drain(&mut failed).len(), 1);
        assert_eq!(drain(&mut requests).iter().filter(|r| r.starts_with("get /ws/chat ")).count(), 2);
        engine.connect(&input, "changed-fixture").unwrap();
        assert_eq!(generation(), 3);
        engine.shutdown();
    }

    #[tokio::test]
    async fn network_change_replaces_the_http_pool_and_discards_both_pin_caches() {
        let _cache = CACHE_TEST.lock().await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut tunnel = Tunnel::of("https://network-change.trycloudflare.com").unwrap();
        let mut doh = Listener::bind().await;
        tunnel.doh_url = format!("http://{}/dns-query", doh.addr());
        let ip = Ipv4Addr::LOCALHOST;
        tunnel.remember(ip);
        pinned_http_client(&tunnel.host, tunnel.pinned(ip)).unwrap();
        let before = shared_http_client().unwrap();
        assert!(Arc::ptr_eq(&before, &shared_http_client().unwrap()));
        assert!(tunnel.cached_ip().is_some() && !PINNED_HTTP.lock().unwrap().is_empty());
        let old_tunnel = tunnel.clone();
        let lookup = tokio::spawn(async move { refresh_tunnel_pin(&old_tunnel, None).await });
        let mut request = timeout(Duration::from_secs(2), doh.accept()).await.unwrap().unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") { assert_ne!(request.read_line(&mut head).await.unwrap(), 0); }
        engine.network_changed();
        assert!(TUNNEL_PINS.lock().unwrap().is_empty() && PINNED_HTTP.lock().unwrap().is_empty());
        assert!(!Arc::ptr_eq(&before, &shared_http_client().unwrap()));
        let late = http_reply("200 OK", &json!({"Status": 0, "Answer": [{"type": 1, "data": "127.0.0.1"}]}));
        request.write_all(late.as_bytes()).await.unwrap();
        drop(request);
        assert_eq!(lookup.await.unwrap(), DohOutcome::Error);
        assert!(tunnel.cached_ip().is_none());
    }

    #[tokio::test]
    async fn bot_list_and_actions_use_the_live_quick_tunnel_pin() {
        let _cache = CACHE_TEST.lock().await;
        // The in-memory HTTPS fixture accepts a hostname only with a loopback pin.
        let mut mac = Listener::memory();
        let base = format!("https://bots.trycloudflare.com:{}", mac.addr().port());
        let tunnel = Tunnel::of(&base).unwrap();
        tunnel.remember(Ipv4Addr::LOCALHOST);
        let replies = tokio::task::spawn_blocking(move || [
            crate::bots::fetch_remote_bots(&base, "fixture"),
            crate::bots::trigger_remote_bot_run(&base, "fixture", "a"),
        ]);
        for path in ["GET /api/remote/bots ", "POST /api/remote/bots/a/run "] {
            let mut stream = timeout(Duration::from_secs(2), mac.accept()).await.unwrap().unwrap();
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(path));
            stream.write_all(http_reply("200 OK", &json!({"bots":[], "started":true})).as_bytes()).await.unwrap();
        }
        for reply in replies.await.unwrap() {
            assert_eq!(serde_json::from_str::<Value>(&reply).unwrap()["ok"], true);
        }
        tunnel.forget(Ipv4Addr::LOCALHOST);
    }

    #[tokio::test]
    async fn tls_failure_reports_the_slow_retry_and_can_use_an_immediate_fallback() {
        let _cache = CACHE_TEST.lock().await;
        let listener = Listener::bind().await;
        // Rustls rejects a DNS label beginning with a hyphen, before sending a handshake.
        let invalid_name = format!("https://-invalid.trycloudflare.com:{}", listener.addr().port());
        let tunnel = Tunnel::of(&invalid_name).unwrap();
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        tunnel.remember(Ipv4Addr::LOCALHOST);
        engine.connect(&invalid_name, "fixture").unwrap();
        let state = eventually(&engine, |u| u["connection"]["status"] == "reconnecting").await;
        assert_eq!(state["last_error"], "tls_verification_failed");
        assert_eq!(state["connection"]["retry_in_ms"], 30_000);
        assert!(engine.shared.control().running());

        let (fallback, _) = gateway(serde_json::to_value(hello(vec![])).unwrap(), json!({})).await;
        tunnel.remember(Ipv4Addr::LOCALHOST);
        engine.connect(&format!("{invalid_name}\n{fallback}"), "fixture").unwrap();
        let state = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(state["endpoint"], fallback);
        assert!(state["last_error"].is_null());
    }

    #[tokio::test]
    async fn only_consecutive_401s_revoke_a_pairing() {
        let unauthorized = http_reply("401 Unauthorized", &json!({}));
        let (mac, mut reqs) = gateway_after(vec![unauthorized.clone(), http_reply("503 Unavailable", &json!({})), unauthorized.clone()],
            serde_json::to_value(hello(vec![])).unwrap(), json!({})).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&mac, "fixture").unwrap();
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(drain(&mut reqs).iter().filter(|r| r.starts_with("get /ws/chat ")).count(), 4);
        let (revoked, mut hits) = canned(unauthorized).await;
        engine.connect(&revoked, "fixture").unwrap();
        eventually(&engine, |u| u["connection"]["status"] == "auth_revoked").await;
        assert_eq!(drain(&mut hits).len(), 2);
        assert!(engine.shared.control().route.is_none());

        let engine = engine_viewing("t");
        let polls = AtomicU64::new(0);
        let source: Box<BootstrapSource> = Box::new(move || {
            let n = polls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                if n.is_multiple_of(2) { return Err(PollError::Unauthorized); }
                Ok(BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({"device":{"allow_write": n == 1}, "threads":[snapshot("t").thread]})).unwrap())))
            })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        eventually(&engine, |u| u["allow_write"] == true).await;
        push(&mut peer, WsServerMsg::CommandAck { command_id: "ack".into(), ok: true, error: None, thread_id: None, turn_id: None }).await;
        eventually(&engine, |u| u["allow_write"] == false).await;
        assert!(!task.is_finished() && ui(&engine)["connection"]["status"] == "connected");
    }

    #[test]
    fn quota_errors_ws_classification_and_tunnel_invariants() {
        use reqwest::StatusCode;
        use DohOutcome::{Error, NxDomain, Resolved};
        let fetch = RemoteRequest::Quotas { lang: "ko", range: "30d" };
        let search_req = RemoteRequest::SearchSessions { query: "세로바", provider: "", limit: "50", scope: "overview" };
        let action = RemoteRequest::Action { route: "quotas/refresh", body: json!({}) };
        let activate = RemoteRequest::Action { route: "accounts/activate", body: json!({}) };
        let unavailable = json!({"error": "gateway unavailable"});
        assert_eq!(activate.parse_reply(StatusCode::SERVICE_UNAVAILABLE, unavailable.clone()), Err("http_503".into()));
        assert_eq!(action.parse_reply(StatusCode::SERVICE_UNAVAILABLE, unavailable), Err("gateway unavailable".into()));
        assert_eq!(activate.parse_reply(StatusCode::FORBIDDEN, json!({"error":"auth_revoked"})), Err("auth_revoked".into()));
        assert_eq!(search_req.parse_reply(StatusCode::FORBIDDEN, Value::Null), Err("access denied".into()));
        assert_eq!(fetch.parse_reply(StatusCode::FORBIDDEN, Value::Null), Err("access denied".into()));
        let quotas = json!({"generated_at": "now", "future_field": 123});
        let reply = json!({"ok": true, "quotas": quotas});
        assert_eq!(fetch.parse_reply(StatusCode::OK, quotas), Ok(reply.clone()));
        for b in [reply, json!({"ok": true, "message": "activated"})] { assert_eq!(action.parse_reply(StatusCode::OK, b.clone()), Ok(b)); }
        for req in [&fetch, &action] { for bad in [Value::Null, json!({})] { assert_eq!(req.parse_reply(StatusCode::OK, bad), Err("invalid_response".into())); } }
        for (st, body, err) in [
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}), "unauthorized"), (StatusCode::UNAUTHORIZED, Value::Null, "unauthorized"),
            (StatusCode::FORBIDDEN, json!({"error": "write access required"}), "write access required"), (StatusCode::FORBIDDEN, json!({"error": "auth_revoked"}), "auth_revoked"),
            (StatusCode::BAD_GATEWAY, Value::Null, "http_502"), (StatusCode::OK, json!({"ok": false, "message": "window unavailable"}), "window unavailable"),
        ] { assert_eq!(action.parse_reply(st, body), Err(err.into())); }
        for st in [401, 403, 503] {
            assert_eq!(classify_error(WsError::Http(Response::builder().status(st).body(None).unwrap())), DisconnectReason::TransientNetwork);
        }
        assert_eq!(classify_error(WsError::Tls(WsTlsError::InvalidDnsName)), DisconnectReason::TlsError);
        assert_eq!(classify_error(WsError::Io(std::io::Error::from(std::io::ErrorKind::InvalidData))), DisconnectReason::TransientNetwork);
        for (body, rev) in [("<html>Unauth</html>", false), (r#"{"error":"origin forbidden"}"#, false), (r#"{"error":"unauthorized"}"#, true), (r#"{"op":"error","code":"auth_revoked"}"#, true)] {
            assert_eq!(revocation_body(body.as_bytes()), rev);
            assert_eq!(classify_error(WsError::Http(Response::builder().status(403).body(Some(body.as_bytes().to_vec())).unwrap())), DisconnectReason::TransientNetwork);
        }
        for (c, r) in [(4401, DisconnectReason::AuthRevoked), (4403, DisconnectReason::ServerClose)] {
            assert_eq!(decode(Some(Ok(Message::Close(Some(CloseFrame { code: c.into(), reason: "".into() }))))), Err(r));
        }
        assert!(matches!(decode(Some(Ok(Message::text(r#"{"op":"error","code":"auth_revoked","message":"revoked"}"#)))), Ok(Frame::Msg(WsServerMsg::Error { .. }))));

        let tunnel = Tunnel::of("https://calm-river.trycloudflare.com").unwrap();
        assert_eq!((tunnel.host.as_str(), tunnel.pinned(Ipv4Addr::new(104, 16, 0, 1)).to_string(), tunnel.doh_url.as_str()),
            ("calm-river.trycloudflare.com", "104.16.0.1:443".into(), DOH_URL));
        assert_eq!(Tunnel::of("https://calm-river.trycloudflare.com:8443").unwrap().pinned(Ipv4Addr::LOCALHOST).port(), 8443);
        for other in ["http://100.64.0.1:4747", "https://mac.example.com", "https://trycloudflare.com.example.net"] { assert!(Tunnel::of(other).is_none()); }
        for (endpoint, proxied) in [("https://calm-river.trycloudflare.com", true), ("https://mac.example.com", true), ("https://mac.tail1234.ts.net", true),
            ("http://100.64.0.1:4747", false), ("http://127.0.0.1:4747", false)] {
            assert_eq!(behind_proxy(&validate_endpoint_url(endpoint).unwrap()), proxied, "{endpoint}");
        }
        assert_eq!(read_doh(&json!({"Status": 0, "Answer": [{"type": 5, "data": "e."}, {"type": 1, "data": "104.16.230.132"}]})), Resolved(Ipv4Addr::new(104, 16, 230, 132)));
        assert_eq!(read_doh(&json!({"Status": 3})), NxDomain);
        for u in [json!({"Status": 2}), json!({"Status": 0}), json!({"Status": 0, "Answer": [{"type": 1, "data": "bad"}]}), json!({"login": "portal"})] { assert_eq!(read_doh(&u), Error); }

        let mut outage = Outage::default();
        for o in [Error, Error, NxDomain, NxDomain, Error, NxDomain, Resolved(Ipv4Addr::LOCALHOST), NxDomain, NxDomain] { assert!(!outage.confirmed_nxdomain(o)); }
        assert!(outage.confirmed_nxdomain(NxDomain));
        let mut outage = Outage::default();
        for code in [404, 530, 530, 530] { outage.dial_failed(&WsError::Http(Response::builder().status(code).body(None).unwrap()), None); assert!(outage.answered && outage.gone == u32::from(code == 404)); }
        for _ in 1..=GONE_ANSWERS {
            outage.dial_failed(&WsError::Http(Response::builder().status(530).body(None).unwrap()), Some(&tunnel));
            assert_eq!(outage.gone, 0);
        }
        for count in 1..=GONE_ANSWERS {
            outage.dial_failed(&WsError::Http(Response::builder().status(404).body(None).unwrap()), Some(&tunnel));
            assert_eq!(outage.gone, count);
        }

        let cache = CACHE_TEST.blocking_lock();
        let (paired, dialing) = (Tunnel::of("https://cache-expiry.trycloudflare.com").unwrap(), Tunnel::of("https://cache-expiry.trycloudflare.com").unwrap());
        let (ip, new_ip) = (Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2));
        for st in [500, 502, 503, 504, 530] {
            paired.remember(ip); assert_eq!(dialing.cached_ip(), Some(ip));
            let mut o = Outage { tried_ip: Some(ip), ..Default::default() };
            o.dial_failed(&WsError::Http(Response::builder().status(st).body(None).unwrap()), Some(&dialing));
            assert_eq!(dialing.cached_ip(), None);
        }
        paired.remember(new_ip); dialing.observe_response(ip, Some(StatusCode::BAD_GATEWAY)); assert_eq!(dialing.cached_ip(), Some(new_ip));
        TUNNEL_PINS.lock().unwrap().get_mut(&paired.host).unwrap().1 = Instant::now() - PIN_TTL;
        assert!(dialing.cached_ip().is_none());
        drop(cache);

        let now = Instant::now();
        let mut live = SessionLiveness { idle_timeout: IDLE_TIMEOUT, idle_deadline: now + Duration::from_millis(100), wake_probe: Some((2, now + WAKE_PROBE_TIMEOUT)) };
        let inc = now + Duration::from_secs(1);
        assert!(live.deadline() == now + WAKE_PROBE_TIMEOUT && !live.received(&Frame::Msg(WsServerMsg::Pong { ts: 1 }), inc));
        for f in [Frame::Msg(WsServerMsg::Pong { ts: 2 }), Frame::Msg(hello(vec![])), Frame::Skip] {
            live.wake_probe = Some((2, now + WAKE_PROBE_TIMEOUT));
            assert!(live.received(&f, inc) && live.deadline() == inc + IDLE_TIMEOUT);
        }
        assert_eq!(ping_and_idle(false, false), (Duration::from_secs(45), Duration::from_secs(105)));
        assert_eq!(ping_and_idle(false, true), (Duration::from_secs(45), Duration::from_secs(105)));
        assert_eq!(ping_and_idle(true, true), (Duration::from_secs(45), Duration::from_secs(210)));
        assert_eq!(ping_and_idle(true, false), (Duration::from_secs(210), Duration::from_secs(450)));
        let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert!(!slept_through(t0, t0) && !slept_through(t0, t0 + IDLE_TIMEOUT) && !slept_through(t0, t0 - Duration::from_secs(8 * 3600)));
        assert!(slept_through(t0, t0 + IDLE_TIMEOUT + Duration::from_secs(1)) && slept_through(t0, t0 + Duration::from_secs(8 * 3600)));
        assert!(poll_rest(false, false) == BOOTSTRAP_IDLE_INTERVAL && poll_rest(true, false) == BOOTSTRAP_INTERVAL && poll_rest(false, true) == BOOTSTRAP_INTERVAL);
        let frame = |v: Value| Some(Ok(Message::text(v.to_string())));
        let mut newer = serde_json::to_value(hello(vec![])).unwrap(); newer["v"] = json!(PROTOCOL_VERSION + 1);
        assert_eq!(decode(frame(newer)), Err(DisconnectReason::UpdateRequired));
        assert_eq!(decode(frame(json!({"op": "hello", "v": PROTOCOL_VERSION, "epoch": 7}))), Ok(Frame::Skip));
        let mut future = json!({"op": "hello", "v": PROTOCOL_VERSION, "epoch": "a",
            "capabilities": [{"provider": "future"}], "threads": [snapshot("ok").thread, {"status": "future"}]});
        assert_eq!(decode(frame(future.clone())), Ok(Frame::Msg(hello(vec![snapshot("ok").thread]))));
        future["v"] = json!(PROTOCOL_VERSION + 1);
        assert_eq!(decode(frame(future)), Err(DisconnectReason::UpdateRequired));
        assert_eq!(decode(frame(json!({"op": "later"}))), Ok(Frame::Skip));
        assert!(matches!(decode(frame(serde_json::to_value(hello(vec![])).unwrap())), Ok(Frame::Msg(WsServerMsg::Hello { .. }))));
    }

    #[test]
    fn direct_frame_decoding_matches_the_tagged_enum() {
        let event = json!({"v": 1, "epoch": "a", "seq": 1, "thread_id": "t", "provider": "codex", "timestamp": "",
            "payload": {"kind": "text_delta", "item_id": "m", "delta": "안녕 \"🚀\"\n"}});
        let session = json!({"id": "s", "provider": "claude", "title": "Fixture", "revision": 3});
        for value in [
            json!({"op": "event", "event": event}),
            json!({"op": "event", "event": event, "later": [1, null]}),
            json!({"op": "snapshot", "snapshot": snapshot("t")}),
            json!({"op": "session_snapshot", "transcript": session}),
            json!({"op": "session_delta", "delta": session}),
            json!({"op": "pong", "ts": 7}),
        ] {
            let text = value.to_string();
            let expected = serde_json::from_str::<WsServerMsg>(&text).unwrap();
            assert_eq!(decode(Some(Ok(Message::text(text)))), Ok(Frame::Msg(expected)));
        }
        let mut unknown = event;
        unknown["payload"] = json!({"kind": "future_kind"});
        for (value, frame) in [
            (json!({"op": "event", "event": unknown}), Frame::UnreadableEvent("t".into())),
            (json!({"op": "event"}), Frame::Skip),
            (json!({"op": "session_delta", "delta": null}), Frame::UnreadableSessionSnapshot),
        ] {
            assert_eq!(decode(Some(Ok(Message::text(value.to_string())))), Ok(frame));
        }
    }

    #[test]
    fn command_limits_rejections_shutdown_and_pairing_payload() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let cmd = |n: usize| json!({"op": "send_turn", "command_id": "c", "thread_id": "t", "prompt": "x".repeat(n)}).to_string();
        let overhead = cmd(0).len();
        let largest = cmd(MAX_COMMAND_BYTES - overhead);
        assert_eq!((largest.len(), engine.send_command_json(&largest).unwrap_err().as_str()), (61_440, "Device is offline"));
        engine.dismiss_error();
        assert_eq!(engine.send_command_json(&cmd(MAX_COMMAND_BYTES - overhead + 1)).unwrap_err(), COMMAND_TOO_LARGE.1);
        assert_eq!(ui(&engine)["last_error"], "command_too_large");
        engine.dismiss_error();
        assert!(ui(&engine)["last_error"].is_null());

        let mut changes = engine.shared.state.version();
        for (c, err, code) in [("{not json", "Invalid WebSocket command", "invalid_command"), (r#"{"op":"teleport"}"#, "Invalid WebSocket command", "invalid_command"), (r#"{"op":"ping","ts":1}"#, "Device is offline", "device_offline")] {
            assert_eq!(engine.send_command_json(c).unwrap_err(), err);
            assert_eq!(ui(&engine)["last_error"], code);
            engine.dismiss_error();
            assert!(engine.shared.state.version() > changes);
            changes = engine.shared.state.version();
        }
        let err = engine.connect("http://example.com/?private-marker", "unused").unwrap_err();
        assert!(!err.contains("private-marker") && ui(&engine)["connection"]["status"] == "error" && ui(&engine)["endpoint"].is_null());
        engine.shutdown(); engine.shutdown();
        assert!(engine.connect("http://localhost", "unused").is_err());
        let reply: Value = serde_json::from_str(&pair_device("http://example.com", "unused", "Phone")).unwrap();
        assert!(reply["ok"] == false && reply["error"].is_string());

        let mut legacy = pairing_request(" invite ", "Phone", None); legacy.as_object_mut().unwrap().remove("client_nonce");
        assert_eq!(legacy, json!({"code":"invite","device_name":"Phone"}));
        for old in [Some(" "), Some("legacy-format")] { let mut b = pairing_request("invite", "Phone", old); b.as_object_mut().unwrap().remove("client_nonce"); assert_eq!(b, legacy); }
        let b = pairing_request("invite", "Phone", Some(" ncp_device.test-secret "));
        assert!(b["replace_device_id"] == "device" && b["replace_proof"] == "1d7a7338fe6b1e31c31ce0d6000d235c083f4a9ccaa9cbd25ca82d40744cf865" && !b.to_string().contains("test-secret"));
    }

    #[tokio::test]
    async fn oversized_utf8_command_returns_a_size_code_without_a_socket_write() {
        let engine = engine_viewing("t");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let command = json!({"op": "send_turn", "command_id": "c", "thread_id": "t",
            "prompt": "가".repeat(MAX_COMMAND_BYTES / 3)}).to_string();
        assert_eq!(engine.queue_command(&command).unwrap_err().0, "command_too_large");
        assert_eq!(ui(&engine)["last_error"], "command_too_large");
        engine.send_command_json(r#"{"op":"ping","ts":7}"#).unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 7 });
        task.abort();
    }

    #[tokio::test]
    async fn wake_restart_plaintext_tls_newer_frames_and_epoch_resubscribe() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let (_peer, task) = link(&engine, no_bootstrap()).await;
        engine.shared.wake();
        assert!(timeout(Duration::from_secs(1), task).await.unwrap().unwrap() == Err(DisconnectReason::TransientNetwork) && engine.shared.reset_backoff.load(Ordering::Acquire));

        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect("http://127.0.0.1:9", "fixture").unwrap();
        engine.shared.control().task.as_ref().unwrap().abort();
        timeout(Duration::from_secs(2), async { while !engine.shared.control().task.as_ref().unwrap().is_finished() { tokio::task::yield_now().await; } }).await.unwrap();
        let cur_gen = || engine.shared.generation.load(Ordering::Relaxed);
        let prev = cur_gen();
        let cache = CACHE_TEST.lock().await;
        engine.network_changed(); assert_eq!(cur_gen(), prev + 1);
        engine.network_changed(); assert_eq!(cur_gen(), prev + 1);
        engine.disconnect(); let stopped = cur_gen(); engine.network_changed();
        drop(cache);
        assert!(cur_gen() == stopped && ui(&engine)["connection"]["status"] == "disconnected");

        let mut listener = Listener::bind().await;
        let port = listener.addr().port();
        tokio::spawn(async move {
            let mut p = listener.accept().await.unwrap();
            drop(p.read(&mut [0; 4096]).await); drop(p.write_all(b"HTTP/1.1 302 Found\r\n\r\n").await); drop(p.shutdown().await);
        });
        let req = format!("wss://127.0.0.1:{port}/ws/chat").into_client_request().unwrap();
        let Err(err) = timeout(Duration::from_secs(5), dial(req, None)).await.unwrap() else { panic!("expected rustls error") };
        let WsError::Io(e) = *err else { panic!("expected rustls io error") };
        assert!(e.kind() == std::io::ErrorKind::InvalidData && rustls_error(WsTlsError::Rustls, &e).is_some() && !certificate_rejected(&e) && classify_error(WsError::Io(e)) == DisconnectReason::TransientNetwork);

        // Newer Mac frames skipped, unreadable event resyncs, mid-session epoch Hello re-subscribes.
        let engine = engine_viewing("t");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        peer.send(Message::text("not json")).await.unwrap();
        push_raw(&mut peer, json!({"op": "quota_forecast", "rank": 1})).await;
        push_raw(&mut peer, json!({"op": "snapshot", "snapshot": {"layout": "next"}})).await;
        push_raw(&mut peer, json!({"op": "event", "event": {"v": PROTOCOL_VERSION, "thread_id": "t", "epoch": "a", "seq": 1, "provider": "codex", "timestamp": "2026-12-05T01:00:00Z", "payload": {"kind": "hologram"}}})).await;
        assert_eq!(incoming(&mut peer).await, cold("t"));
        engine.send_command_json(r#"{"op":"ping","ts":42}"#).unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 42 });
        let mut next_hello = hello(vec![snapshot("t").thread]);
        if let WsServerMsg::Hello { epoch, .. } = &mut next_hello { *epoch = "b".into(); }
        push(&mut peer, next_hello).await;
        assert_eq!(incoming(&mut peer).await, cold("t"));
        assert!(!task.is_finished() && ui(&engine)["connection"]["status"] == "connected");

        for frame in [json!({"op": "error", "code": "thread_not_found", "message": "Closed.", "thread_id": "t"}), json!({"op": "error", "code": "thread_not_found", "message": "t"})] {
            let engine = engine_viewing("t");
            let (mut peer, _task) = link(&engine, no_bootstrap()).await;
            push(&mut peer, hello(vec![snapshot("t").thread, snapshot("kept").thread])).await;
            assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
            push_raw(&mut peer, frame).await;
            assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t".into()] });
            assert!(ui(&engine)["selected_thread_id"].is_null() && ui(&engine)["threads"].as_array().unwrap().len() == 1 && ui(&engine)["threads"][0]["thread_id"] == "kept");
            engine.select_thread("t");
            assert_eq!(incoming(&mut peer).await, cold("t"));
        }
    }

    #[tokio::test]
    async fn unreadable_and_missing_watches_publish_fallback_and_recover() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.watch_session("claude", "s");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![])).await;
        let watch = WsClientMsg::WatchSession { provider: Provider::Claude, session_id: "s".into(), supports_delta: true };
        assert_eq!(incoming(&mut peer).await, watch);
        let active = json!({"op": "session_snapshot", "transcript": {
            "provider": "claude", "id": "s", "title": "Fixture", "status": "active", "revision": 1
        }});
        push_raw(&mut peer, active.clone()).await;
        eventually(&engine, |u| u["watched_session"]["revision"] == 1).await;
        push_raw(&mut peer, json!({"op": "session_snapshot", "transcript": {"revision": "invalid"}})).await;
        let failed = eventually(&engine, |u| u["watched_session_ended"] == true).await;
        assert!(failed["last_error"].is_null());
        push_raw(&mut peer, active.clone()).await;
        eventually(&engine, |u| u.get("watched_session_ended").is_none()).await;

        push_raw(&mut peer, json!({"op": "session_snapshot", "transcript": null})).await;
        eventually(&engine, |u| u["watched_session_ended"] == true).await;
        engine.watch_session("", "");
        engine.watch_session("claude", "s");
        assert_eq!(incoming(&mut peer).await, WsClientMsg::UnwatchSession { provider: Provider::Claude, session_id: "s".into() });
        assert_eq!(incoming(&mut peer).await, watch);
        push_raw(&mut peer, active).await;
        eventually(&engine, |u| u["watched_session"]["revision"] == 1).await;

        push_raw(&mut peer, json!({"op": "error", "code": "session_not_found", "message": "Session is gone"})).await;
        eventually(&engine, |u| u["watched_session_ended"] == true).await;
        // Navigation can coalesce before exchange observes the intermediate unwatch.
        engine.watch_session("", "");
        engine.watch_session("claude", "s");
        assert_eq!(incoming(&mut peer).await, watch);
        assert!(ui(&engine).get("watched_session_ended").is_none());
        task.abort();
    }

    #[tokio::test]
    async fn epoch_change_discards_in_flight_bootstrap() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let (requests, mut polls) = mpsc::unbounded_channel();
        let source: Box<BootstrapSource> = Box::new(move || {
            let (tx, rx) = oneshot::channel();
            requests.send(tx).unwrap();
            Box::pin(async { rx.await.map(Box::new).map(BootstrapOutcome::Updated).map_err(|_| PollError::Unavailable) })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![])).await;
        let previous = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let mut restart = hello(vec![]);
        if let WsServerMsg::Hello { epoch, .. } = &mut restart { *epoch = "b".into(); }
        push(&mut peer, restart).await;
        let fresh = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        assert!(previous.is_closed());
        fresh.send(serde_json::from_value(json!({"device": {"allow_write": true}})).unwrap()).unwrap();
        eventually(&engine, |u| u["epoch"] == "b" && u["allow_write"] == true).await;
        task.abort();
    }

    #[tokio::test]
    async fn bootstrap_polling_command_ack_repoll_and_unauthorized_revocation() {
        let engine = engine_viewing("t");
        let index: RemoteBootstrap = serde_json::from_value(json!({
            "device": {"allow_write": false, "allow_approvals": true},
            "threads": [snapshot("t").thread, snapshot("shared-later").thread],
            "recent_sessions": [{"id": "r1", "provider": "claude", "title": "Earlier", "resume_id": "resume-1"}],
        })).unwrap();
        let (response, gate) = watch::channel(None::<RemoteBootstrap>);
        let source: Box<BootstrapSource> = Box::new(move || {
            let mut g = gate.clone();
            Box::pin(async move { g.wait_for(Option::is_some).await.ok().and_then(|v| v.clone()).map(Box::new).map(BootstrapOutcome::Updated).ok_or(PollError::Unavailable) })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        engine.send_command_json(r#"{"op":"ping","ts":7}"#).unwrap();
        assert!(incoming(&mut peer).await == WsClientMsg::Ping { ts: 7 } && ui(&engine)["recent_sessions"].as_array().unwrap().is_empty());
        response.send_replace(Some(index.clone()));
        let s = eventually(&engine, |u| u["threads"].as_array().unwrap().len() == 2).await;
        assert!(s["recent_sessions"][0]["resume_id"] == "resume-1" && s["allow_write"] == false && s["allow_approvals"] == true);
        let mut updated = index;
        (updated.device.as_mut().unwrap().allow_write, updated.device.as_mut().unwrap().allow_approvals) = (true, false);
        response.send_replace(Some(updated));
        assert!(eventually(&engine, |u| u["allow_write"] == true).await["allow_approvals"] == false && !task.is_finished());

        let engine = engine_viewing("t");
        let polls = Arc::new(AtomicU64::new(0));
        let c = polls.clone();
        let src: Box<BootstrapSource> = Box::new(move || { c.fetch_add(1, Ordering::SeqCst); Box::pin(async { serde_json::from_value(json!({"threads": [snapshot("t").thread]})).map(Box::new).map(BootstrapOutcome::Updated).map_err(|_| PollError::Unavailable) }) });
        let (mut peer, task) = link(&engine, src).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        sleep(Duration::from_millis(300)).await; assert_eq!(polls.load(Ordering::SeqCst), 1);
        push(&mut peer, WsServerMsg::CommandAck { command_id: "c".into(), ok: true, error: None, thread_id: Some("t".into()), turn_id: None }).await;
        sleep(Duration::from_millis(300)).await; assert!(polls.load(Ordering::SeqCst) == 2 && !task.is_finished());

        for (status, exp) in [("401 Unauthorized", Some(DisconnectReason::AuthRevoked)), ("403 Forbidden", None), ("503 Service Unavailable", None)] {
            let (mac, mut reqs) = canned(http_reply(status, &json!({}))).await;
            let engine = engine_viewing("t");
            let (mut peer, task) = link(&engine, remote_bootstrap(&mac, bearer_header("device-token").unwrap(), None)).await;
            push(&mut peer, hello(vec![snapshot("t").thread])).await;
            let head = timeout(Duration::from_secs(2), reqs.recv()).await.unwrap().unwrap();
            assert!(head.starts_with("GET /api/remote/bootstrap ") && head.contains("authorization: Bearer device-token\r\n"));
            let ended = timeout(Duration::from_millis(500), task).await;
            match exp {
                Some(r) => {
                    assert_eq!(ended.unwrap().unwrap(), Err(r));
                    assert_eq!(drain(&mut reqs).len(), 1, "requires a second 401");
                }
                None => assert!(ended.is_err()),
            }
        }
    }

    #[tokio::test]
    async fn network_probe_blocked_write_and_write_timeout() {
        let engine = engine_viewing("t");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let flagged = || engine.shared.reset_backoff.load(Ordering::Acquire);
        engine.shared.wake();
        let WsClientMsg::Ping { ts } = incoming(&mut peer).await else { panic!("expected ping") };
        push(&mut peer, WsServerMsg::Pong { ts }).await;
        sleep(WAKE_PROBE_TIMEOUT + Duration::from_millis(200)).await;
        assert!(!task.is_finished() && !flagged());
        engine.shared.wake();
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Ping { .. }));
        assert_eq!(timeout(WAKE_PROBE_TIMEOUT + Duration::from_secs(1), task).await.unwrap().unwrap(), Err(DisconnectReason::TransientNetwork));
        let mut policy = BackoffPolicy::seeded(1);
        for _ in 0..6 { policy.next_delay_ms(); }
        assert!(engine.shared.take_wake(&mut policy) && policy.attempt() == 0);
        for _ in 0..6 { policy.next_delay_ms(); }
        let mut mode_rx = engine.shared.power_tx.subscribe();
        let dial_epoch = mode_rx.borrow().network_epoch;
        timeout(Duration::from_secs(2), async { tokio::join!(engine.shared.backoff(30_000, &mut policy, &mut mode_rx, dial_epoch), async { sleep(Duration::from_millis(50)).await; engine.shared.wake(); }) }).await.unwrap();
        assert!(policy.attempt() == 0 && !flagged());

        let engine = engine_viewing("t");
        let (mut peer, task) = link_buffering(16, &engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        sleep(Duration::from_millis(100)).await;
        assert_eq!((0..200).find_map(|_| engine.send_command_json(r#"{"op":"ping","ts":1}"#).err()).as_deref(), Some("Command queue is full"));
        assert_eq!(ui(&engine)["last_error"], "command_queue_full");
        let started = Instant::now();
        engine.shared.wake();
        assert!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap() == Err(DisconnectReason::TransientNetwork) && started.elapsed() < WRITE_TIMEOUT / 2);
        assert!(engine.shared.take_wake(&mut BackoffPolicy::seeded(1)));

        let engine = engine_viewing("t");
        let (mut peer, task) = link_buffering(16, &engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        let started = Instant::now();
        assert!(timeout(WRITE_TIMEOUT + Duration::from_secs(2), task).await.unwrap().unwrap() == Err(DisconnectReason::TransientNetwork) && started.elapsed() >= WRITE_TIMEOUT - Duration::from_millis(500));
    }

    #[tokio::test]
    async fn doh_lookups_tunnel_repair_and_pairing_handoff() {
        let (doh, mut asked) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let cache = CACHE_TEST.lock().await;
        let tunnel = tunnel_route("http://127.0.0.1:9", &doh, 443).target().tunnel.unwrap();
        assert_eq!(refresh_tunnel_pin(&tunnel, None).await, DohOutcome::NxDomain);
        let head = asked.recv().await.unwrap();
        assert!(head.starts_with(&format!("GET /dns-query?name={}&type=A ", tunnel.host)) && head.contains("accept: application/dns-json\r\n"));
        for d in [canned(http_reply("502 Bad Gateway", &json!({"Status": 3}))).await.0, refused().await] {
            assert_eq!(refresh_tunnel_pin(&tunnel_route("http://127.0.0.1:9", &d, 443).target().tunnel.unwrap(), None).await, DohOutcome::Error);
        }
        drop(cache);

        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        for status in ["200 OK", "401 Unauthorized", "403 Forbidden", "502 Bad Gateway"] {
            let (edge, mut reqs) = canned(http_reply(status, &json!({}))).await;
            let t = tunnel_route(&edge, &doh, port_of(&edge)).target().tunnel.unwrap();
            let http = Http::new(Some(t.clone()), DOH_TIMEOUT).unwrap();
            let mut outage = Outage::default();
            for _ in 0..2 { outage.dial_failed(&WsError::Http(Response::builder().status(404).body(None).unwrap()), Some(&t)); }
            let mut reason = DisconnectReason::TransientNetwork;
            assert!(!engine.shared.diagnose(&t, &http, &edge, &mut outage, &mut reason).await && reason == DisconnectReason::TransientNetwork);
            assert!(reqs.try_recv().unwrap().starts_with("GET /api/remote/health "));
        }
        assert!(lookups.try_recv().is_err());

        let (edge, mut upgrades) = gateway_after(vec![http_reply("404 Not Found", &json!({})); 3], serde_json::to_value(hello(vec![])).unwrap(), json!({})).await;
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 0}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.shared.state.report_error("device_offline");
        let route = tunnel_route(&edge, &doh, 9);
        let tunnel = route.target().tunnel.unwrap();
        start_route(&engine, route);
        let s = eventually(&engine, |u| u["connection"]["status"] == "repair_required").await;
        let ups = drain(&mut upgrades);
        assert!(s["connection"]["message"] == "endpoint_gone" && s["last_error"].is_null() && ups.len() == 3 && ups[0].starts_with("get /ws/chat ") && ups[2].starts_with("get /api/remote/health ") && drain(&mut lookups).is_empty());
        assert!(engine.send_command_json(r#"{"op":"ping","ts":1}"#).is_err());
        let cache = CACHE_TEST.lock().await;
        tunnel.remember(Ipv4Addr::LOCALHOST); engine.network_changed();
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert!(engine.shared.generation.load(Ordering::Relaxed) == 2 && upgrades.try_recv().unwrap().starts_with("get /ws/chat "));

        // Pairing DoH handoff -> WS + bootstrap.
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status":0, "Answer":[{"type":1,"data":"127.0.0.1"}]}))).await;
        let (pair_srv, mut pairs) = canned(http_reply("200 OK", &json!({"device_id":"test","bearer_token":"fixture","allow_write":false,"allow_approvals":false}))).await;
        let (mac, mut reqs) = gateway(serde_json::to_value(hello(vec![])).unwrap(), json!({})).await;
        let (plain_ws, mut missed) = canned(http_reply("503 Unavailable", &json!({}))).await;
        let mut route = tunnel_route(&plain_ws, &doh, port_of(&mac));
        route.tunnels.get_mut(&0).unwrap().host = "pairing-handoff.invalid".into();
        let tunnel = &route.tunnels[&0];
        let mut pairing = Http::new(Some(tunnel.clone()), PAIR_ATTEMPT_TIMEOUT).unwrap();
        pairing.plain = build_http_client(Some((&tunnel.host, "[::1]:0".parse().unwrap()))).unwrap().into();
        pair_with_retries(&pairing, &format!("http://{}:{}", tunnel.host, port_of(&pair_srv)), "invite", "Phone", None, &[]).await.unwrap();
        assert!(pairs.try_recv().unwrap().starts_with("POST /api/remote/pair ") && tunnel.cached_ip() == Some(Ipv4Addr::LOCALHOST));
        route.candidates[0].http_base = format!("http://{}:{}", tunnel.host, port_of(&mac));
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        start_route(&engine, route);
        timeout(Duration::from_secs(3), async {
            assert!(reqs.recv().await.unwrap().starts_with("get /ws/chat "));
            assert!(reqs.recv().await.unwrap().starts_with("get /api/remote/bootstrap "));
        }).await.unwrap();
        assert!(missed.try_recv().is_err() && drain(&mut lookups).len() == 1);
        engine.shutdown();
        drop(cache);

        // 530 happens while a Mac sleeps or cloudflared reconnects, so single-endpoint Quick Tunnels keep retrying;
        // 404 confirms a dead Quick Tunnel and triggers repair_required.
        let (doh3, _) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        for (reply_status, is_tunnel, expect_repair) in [
            ("530 Origin DNS Error", true, false),
            ("530 Origin DNS Error", false, false),
            ("404 Not Found", true, true),
        ] {
            let (edge, mut ups) = canned(http_reply(reply_status, &json!({}))).await;
            let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
            let mut route = tunnel_route(&edge, &doh3, 443);
            if !is_tunnel { route.tunnels.clear(); }
            start_route(&engine, route);
            if expect_repair {
                eventually(&engine, |s| s["connection"]["status"] == "repair_required").await;
                let requests = drain(&mut ups);
                assert_eq!(requests.len(), 3);
                assert!(requests[2].starts_with("GET /api/remote/health "));
            } else {
                eventually(&engine, |s| s["connection"]["attempt"].as_u64().unwrap_or(0) >= 3).await;
                assert!(drain(&mut ups).iter().all(|h| h.starts_with("GET /ws/chat ")));
                assert_eq!(ui(&engine)["connection"]["status"], "reconnecting");
            }
            engine.shutdown();
        }
        let _cache = CACHE_TEST.lock().await;
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let route = tunnel_route(&refused().await, &doh, 443);
        start_route(&engine, route);
        eventually(&engine, |s| s["connection"]["status"] == "repair_required").await;
        assert!(ui(&engine)["connection"]["status"] == "repair_required" && drain(&mut lookups).len() == GONE_NXDOMAINS as usize);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resolver_bypass_connect_sync_stalled_dial_update_and_transcript() {
        let cache = CACHE_TEST.lock().await;
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 0, "Answer": [{"type": 1, "data": "127.0.0.1"}]}))).await;
        let (mac, mut reqs) = gateway(serde_json::to_value(hello(vec![snapshot("t").thread])).unwrap(), json!({})).await;
        let engine = Arc::new(MobileCoreEngine::new(Arc::new(|_| {})).unwrap());
        let route = tunnel_route(&refused().await, &doh, port_of(&mac));
        let started = Instant::now();
        start_route(&engine, route);
        let s = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert!(s["threads"][0]["thread_id"] == "t" && started.elapsed() < Duration::from_millis(900));
        let head = reqs.recv().await.unwrap();
        assert!(head.starts_with("get /ws/chat ") && head.contains("authorization: bearer device-token\r\n") && !drain(&mut lookups).is_empty());
        engine.shutdown();
        drop(cache);

        let index = json!({"threads": [snapshot("t").thread], "cook_order": [{"rank": 1, "account_id": "acct", "provider": "codex", "label": "Codex", "tier_label": "Pro", "urgency": "high", "headline": "Cook"}],
            "recent_sessions": [{"id": "r1", "provider": "codex", "title": "Earlier", "cwd": "/work", "updated_at": "2026-12-05T00:00:00Z", "resume_id": "resume-1"}]});
        let (ep, mut reqs) = gateway(serde_json::to_value(hello(vec![])).unwrap(), index).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&ep, "device-token").unwrap();
        let s = eventually(&engine, |u| u["recent_sessions"][0].is_object()).await;
        assert!(s["connection"]["status"] == "connected" && s["recent_sessions"][0]["resume_id"] == "resume-1" && s["cook_order"][0]["account_id"] == "acct");
        let mut heads = [reqs.recv().await.unwrap(), reqs.recv().await.unwrap()]; heads.sort();
        assert!(heads[0].starts_with("get /api/remote/bootstrap ") && heads[1].starts_with("get /ws/chat ") && heads.iter().all(|h| h.contains("authorization: bearer device-token\r\n")));
        engine.shutdown();

        let mut l = Listener::bind().await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&format!("http://{}", l.addr()), "device-token").unwrap();
        let mut init = l.accept().await.unwrap();
        assert!(init.read(&mut [0; 2048]).await.unwrap() > 0);
        init.write_all(http_reply("503 Unavailable", &json!({})).as_bytes()).await.unwrap(); init.shutdown().await.unwrap();
        let _stalled = timeout(Duration::from_secs(3), l.accept()).await.unwrap().unwrap();
        { let _cache = CACHE_TEST.lock().await; engine.network_changed(); }
        assert!(timeout(Duration::from_secs(2), l.accept()).await.is_ok());
        engine.shutdown();

        let mut g = serde_json::to_value(hello(vec![])).unwrap(); g["v"] = json!(PROTOCOL_VERSION + 1);
        let (ep, mut reqs) = gateway(g, json!({})).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&ep, "device-token").unwrap();
        assert!(eventually(&engine, |u| u["connection"]["status"] == "update_required").await["last_error"].as_str().unwrap().contains("Update"));
        let task = engine.shared.control().task.take().unwrap();
        timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        { let _cache = CACHE_TEST.lock().await; engine.network_changed(); }
        sleep(Duration::from_millis(200)).await;
        assert!(reqs.recv().await.unwrap().starts_with("get /ws/chat ") && reqs.try_recv().is_err());
        engine.shutdown();

        // Session transcript success + error codes.
        let tr = json!({"id": "sess 1/2", "provider": "claude", "title": "Earlier", "items": [{"id": "m1", "kind": "future", "text": "안녕하세요"}]});
        let (mac, mut reqs) = canned(http_reply("200 OK", &tr)).await;
        assert_eq!(serde_json::from_str::<Value>(&fetch_session_transcript(&mac, "transcript-token", "claude", "sess 1/2")).unwrap(), json!({"ok": true, "transcript": tr}));
        assert!(reqs.recv().await.unwrap().starts_with("GET /api/remote/sessions/claude/sess%201%2F2 "));
        assert_eq!(serde_json::from_str::<Value>(&MobileCoreEngine::fetch_session_transcript(&mac, "transcript-token", "codex", "s")).unwrap()["ok"], true);
        let failed = |r: String| { let v: Value = serde_json::from_str(&r).unwrap(); assert!(v["ok"] == false && v.get("transcript").is_none()); v["error"].as_str().unwrap().to_owned() };
        for (st, body, code) in [("404 Not Found", json!({}), "session_unavailable"), ("401 Unauthorized", json!({}), "auth_revoked"),
            ("403 Forbidden", json!({}), "http_403"), ("403 Forbidden", json!({"error":"auth_revoked"}), "auth_revoked"),
            ("500 Internal Server Error", json!({}), "http_500"), ("200 OK", json!(["bad"]), "invalid_response")] {
            let (mac, _) = canned(http_reply(st, &body)).await;
            assert_eq!(failed(fetch_session_transcript(&mac, "transcript-token", "claude", "s1")), code, "{st}");
        }
        assert_eq!(failed(fetch_session_transcript(&refused().await, "transcript-token", "claude", "s1")), "mac_unreachable");
        let (mac, mut reqs) = canned(http_reply("200 OK", &json!({}))).await;
        assert_eq!(failed(fetch_session_transcript(&mac, "transcript-token", "claude", "")), "session_unavailable");
        assert_eq!(failed(fetch_session_transcript(&mac, "", "claude", "s1")), "Invalid device authorization");
        assert!(failed(fetch_session_transcript("http://example.com", "transcript-token", "claude", "s1")).contains("Cleartext") && reqs.try_recv().is_err());
    }

    #[tokio::test]
    async fn standalone_preview_keeps_only_the_mac_watch_after_a_late_expiry() {
        let engine = engine_viewing("a");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("a").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        engine.select_thread("");
        engine.watch_session("codex", "b");
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["a".into()] });
        assert_eq!(incoming(&mut peer).await, WsClientMsg::WatchSession {
            provider: Provider::Codex, session_id: "b".into(), supports_delta: true,
        });
        push(&mut peer, WsServerMsg::HistoryExpired { thread_id: "a".into(), epoch: "a".into(), earliest_seq: 9 }).await;
        push_raw(&mut peer, json!({"op": "session_snapshot", "transcript": {"provider": "codex", "id": "b", "title": "Desktop"}})).await;
        let shown = eventually(&engine, |u| u["watched_session"]["id"] == "b").await;
        assert!(shown["selected_thread_id"].is_null() && shown["active_snapshot"].is_null());
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::UnwatchSession { provider: Provider::Codex, session_id: "b".into() });
        task.abort();
    }

    #[tokio::test]
    async fn late_expiry_and_snapshot_do_not_restart_the_previous_stream() {
        let engine = engine_viewing("a");
        let mut cached = snapshot("a");
        (cached.seq, cached.thread.last_seq) = (7, 7);
        engine.shared.state.apply_server_msg(WsServerMsg::Snapshot { snapshot: cached.clone() });
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![cached.thread.clone(), snapshot("b").thread])).await;
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Subscribe { targets: vec![
            SubscribeTarget { thread_id: "a".into(), epoch: Some("a".into()), after_seq: 7 }
        ] });
        engine.select_thread("b");
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["a".into()] });
        assert_eq!(incoming(&mut peer).await, cold("b"));

        push(&mut peer, WsServerMsg::HistoryExpired { thread_id: "a".into(), epoch: "a".into(), earliest_seq: 9 }).await;
        (cached.seq, cached.thread.last_seq) = (11, 11);
        push(&mut peer, WsServerMsg::Snapshot { snapshot: cached }).await;
        eventually(&engine, |u| u["threads"].as_array().unwrap().iter().any(|t| t["last_seq"] == 11)).await;
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["b".into()] });
        task.abort();
    }

    #[tokio::test]
    async fn coalesced_return_repairs_an_invalid_cursor_once_unless_a_snapshot_arrived() {
        let event = |seq| WsServerMsg::Event { event: HarnessEvent {
            v: PROTOCOL_VERSION, epoch: "next".into(), seq, thread_id: "a".into(), provider: Provider::Codex,
            turn_id: None, item_id: None, timestamp: "now".into(),
            payload: chat_protocol::HarnessEventPayload::TextDelta { item_id: "msg".into(), delta: "x".into() },
        }};
        for (away, late_snapshot) in [("", false), ("b", false), ("b", true)] {
            let engine = engine_viewing("a");
            let mut cached = snapshot("a");
            (cached.seq, cached.thread.last_seq) = (7, 7);
            engine.shared.state.apply_server_msg(WsServerMsg::Snapshot { snapshot: cached.clone() });
            let (mut peer, task) = link(&engine, no_bootstrap()).await;
            push(&mut peer, hello(vec![cached.thread.clone(), snapshot("b").thread])).await;
            assert_eq!(incoming(&mut peer).await, WsClientMsg::Subscribe { targets: vec![
                SubscribeTarget { thread_id: "a".into(), epoch: Some("a".into()), after_seq: 7 }
            ] });

            // Apply the frame between selections without yielding to the selection receiver.
            (cached.epoch, cached.thread.epoch) = ("next".into(), "next".into());
            (cached.seq, cached.thread.last_seq) = (8, 8);
            let fresh = WsServerMsg::Snapshot { snapshot: cached };
            engine.select_thread(away);
            assert!(engine.shared.state.apply_server_msg(event(8)).is_empty());
            if late_snapshot { engine.shared.state.apply_server_msg(fresh.clone()); }
            engine.select_thread("a");
            if !late_snapshot { assert_eq!(incoming(&mut peer).await, cold("a")); }

            // A watch change also follows selection. It must not request another snapshot.
            engine.watch_session("codex", "preview");
            assert!(matches!(incoming(&mut peer).await, WsClientMsg::WatchSession { .. }));
            if !late_snapshot { push(&mut peer, fresh).await; }
            push(&mut peer, event(9)).await;
            eventually(&engine, |u| u["active_snapshot"]["seq"] == 9).await;
            task.abort();
        }
    }

    #[tokio::test]
    async fn websocket_resume_fence_and_pairing_retries() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut cache = snapshot("t"); (cache.seq, cache.thread.last_seq) = (7, 7);
        let mut head = cache.thread.clone(); head.last_seq = 11;
        engine.shared.state.apply_server_msg(WsServerMsg::Snapshot { snapshot: cache });
        engine.select_thread("t");
        let before = ui(&engine);
        let (a, b) = duplex(8192);
        let (client, mut peer) = (WebSocketStream::from_raw_socket(a, Role::Client, None).await, WebSocketStream::from_raw_socket(b, Role::Server, None).await);
        let shared = engine.shared.clone();
        let task = tokio::spawn(async move {
            let mut bo = BackoffPolicy::seeded(2); bo.next_delay_ms();
            let dial_epoch = shared.power_mode().network_epoch;
            let res = shared.exchange(0, client, &mut bo, &*no_bootstrap(), false, dial_epoch).await;
            assert_eq!(bo.attempt(), 0); res
        });
        assert!(engine.send_command_json(r#"{"op":"ping","ts":1}"#).is_err());
        push(&mut peer, hello(vec![head])).await;
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Subscribe { targets: vec![SubscribeTarget { thread_id: "t".into(), epoch: Some("a".into()), after_seq: 7 }] });
        assert!(engine.send_command_json("invalid").is_err());
        engine.send_command_json(r#"{"op":"ping","ts":42}"#).unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 42 });
        push(&mut peer, WsServerMsg::HistoryExpired { thread_id: "t".into(), epoch: "a".into(), earliest_seq: 9 }).await;
        assert_eq!(incoming(&mut peer).await, cold("t"));
        engine.select_thread("other");
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t".into()] });
        assert_eq!(incoming(&mut peer).await, cold("other"));
        engine.select_thread("t"); engine.disconnect();
        assert_eq!(engine.shared.current(0, |_| panic!("stale gen")), Err(DisconnectReason::ManualDisconnect));
        assert!(ui(&engine)["active_snapshot"] == before["active_snapshot"] && ui(&engine)["connection"]["status"] == "disconnected");
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Err(DisconnectReason::ManualDisconnect));

        // Pairing response classification & retries.
        let reply = |st, b: &'static str| Response::builder().status(st).body(b).unwrap().into();
        for (st, b, exp) in [(429, "", "Too many pairing attempts. Wait a minute and try again."),
            (400, r#"{"error":"invalid device name"}"#, "Invalid device name. Choose another name and try again."),
            (400, r#"{"error":"invalid_device_name"}"#, "Invalid device name. Choose another name and try again."),
            (401, "", "pairing_rejected"), (200, "{}", "Invalid pairing response")] {
            assert_eq!(read_pair_response(reply(st, b)).await.err().as_deref(), Some(exp));
        }
        for (st, b) in [(530, ""), (200, r#"{"device_id":"truncated"#)] { assert!(read_pair_response(reply(st, b)).await.unwrap().is_none()); }

        let mut l = Listener::bind().await; let addr = l.addr();
        let srv = tokio::spawn(async move {
            let ok = r#"{"device_id":"dev-1","bearer_token":"tok-1","allow_write":true,"allow_approvals":false}"#;
            let resps = [
                "HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                "HTTP/1.1 200 OK\r\nContent-Length: 80\r\nConnection: close\r\n\r\n{".to_owned(),
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}", ok.len()),
            ];
            let mut first_nonce = None;
            for resp in resps {
                let mut s = l.accept().await.unwrap();
                let (mut r, mut h) = (BufReader::new(&mut s), String::new());
                while !h.ends_with("\r\n\r\n") { assert_ne!(r.read_line(&mut h).await.unwrap(), 0); }
                let len: usize = h.lines().find_map(|l| { let (n, v) = l.split_once(':')?; n.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().unwrap()) }).unwrap();
                let mut buf = vec![0; len]; r.read_exact(&mut buf).await.unwrap();
                let body: Value = serde_json::from_slice(&buf).unwrap();
                assert!(body["replace_device_id"] == "device" && body["replace_proof"] == "1d7a7338fe6b1e31c31ce0d6000d235c083f4a9ccaa9cbd25ca82d40744cf865" && !body.to_string().contains("test-secret"));
                let nonce = body["client_nonce"].as_str().unwrap();
                assert!(nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()) && first_nonce.get_or_insert_with(|| nonce.to_owned()) == nonce);
                drop(s.write_all(resp.as_bytes()).await);
            }
        });
        let p = pair_with_retries(&Http::new(None, PAIR_ATTEMPT_TIMEOUT).unwrap(), &format!("http://{addr}"), "invite", "Phone", Some("ncp_device.test-secret"), &[Duration::from_millis(10); 3]).await.unwrap();
        assert!(p.device_id == "dev-1" && p.bearer_token == "tok-1" && p.allow_write && !p.allow_approvals);
        srv.await.unwrap();

        let mut l = Listener::bind().await; let addr = l.addr();
        let hits = Arc::new(AtomicU64::new(0)); let h = hits.clone();
        let srv = tokio::spawn(async move {
            while let Ok(mut s) = l.accept().await { h.fetch_add(1, Ordering::SeqCst); drop(s.read(&mut [0u8; 1024]).await); drop(s.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await); }
        });
        assert!(pair_with_retries(&Http::new(None, PAIR_ATTEMPT_TIMEOUT).unwrap(), &format!("http://{addr}"), "bad", "Phone", None, &[Duration::from_millis(10); 2]).await.err().as_deref() == Some("pairing_rejected") && hits.load(Ordering::SeqCst) == 1);
        srv.abort();

        let mut l = Listener::bind().await; let addr = l.addr();
        let hits = Arc::new(AtomicU64::new(0)); let h = hits.clone();
        let srv = tokio::spawn(async move { while let Ok(s) = l.accept().await { h.fetch_add(1, Ordering::SeqCst); drop(s); } });
        assert!(pair_with_retries(&Http::new(None, PAIR_ATTEMPT_TIMEOUT).unwrap(), &format!("http://{addr}"), "abc123", "Phone", None, &[Duration::from_millis(10); 2]).await.err().as_deref() == Some("Could not reach pairing endpoint") && hits.load(Ordering::SeqCst) == 3);
        srv.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn attachment_validation_upload_and_download() {
        assert!(is_valid_attachment_id("att_123-abc.png"));
        assert!(is_valid_attachment_id(&"a".repeat(180)));
        for bad in ["", ".hidden", "../evil", "a/b", "a\\b", "a b", "한글", &"a".repeat(181)] {
            assert!(!is_valid_attachment_id(bad), "expected invalid id: {bad}");
        }
        assert_eq!(percent_encode_attachment_name("hello world.png"), "hello%20world.png");
        assert_eq!(percent_encode_attachment_name("메모.m4a"), "%EB%A9%94%EB%AA%A8.m4a");
        assert_eq!(percent_encode_attachment_name("   "), "attachment");

        let dir = std::env::temp_dir().join(format!("nocap-att-test-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let src_empty = dir.join("empty.bin");
        std::fs::write(&src_empty, b"").unwrap();
        let empty_res: Value = serde_json::from_str(&upload_remote_attachment("http://127.0.0.1:9", "tok", src_empty.to_str().unwrap(), "empty.bin", "application/octet-stream")).unwrap();
        assert_eq!(empty_res["ok"], false);
        assert_eq!(empty_res["error"], "empty_file");

        let src_file = dir.join("sample.bin");
        let payload = b"hello-attachment-bytes";
        std::fs::write(&src_file, payload).unwrap();

        let (mut upload_srv, mut upload_reqs) = (Listener::bind().await, mpsc::unbounded_channel::<(String, Vec<u8>)>());
        let upload_base = format!("http://{}", upload_srv.addr());
        let tx = upload_reqs.0.clone();
        let up_task = tokio::spawn(async move {
            let mut s = upload_srv.accept().await.unwrap();
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") { assert_ne!(s.read_line(&mut head).await.unwrap(), 0); }
            let len: usize = head.lines().find_map(|l| {
                let (n, v) = l.split_once(':')?;
                n.eq_ignore_ascii_case("content-length").then(|| v.trim().parse().unwrap())
            }).unwrap();
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).await.unwrap();
            drop(tx.send((head, body)));
            let resp = json!({"id": "att_01.png", "name": "사진.png", "mime": "image/png", "size": len, "kind": "image"});
            drop(s.write_all(http_reply("200 OK", &resp).as_bytes()).await);
            drop(s.shutdown().await);
        });

        let up_json: Value = serde_json::from_str(&upload_remote_attachment(&upload_base, "device-tok", src_file.to_str().unwrap(), "사진.png", "image/png")).unwrap();
        up_task.await.unwrap();
        assert_eq!(up_json["ok"], true);
        assert_eq!(up_json["id"], "att_01.png");
        assert_eq!(up_json["kind"], "image");
        assert!(up_json.get("path").is_none());
        let (head, body) = upload_reqs.1.recv().await.unwrap();
        let lower = head.to_ascii_lowercase();
        assert!(lower.starts_with("post /api/remote/attachments "));
        assert!(lower.contains("authorization: bearer device-tok\r\n"));
        assert!(lower.contains("content-type: image/png\r\n"));
        assert!(lower.contains("x-attachment-mime: image/png\r\n"));
        assert!(lower.contains("x-attachment-name: %ec%82%ac%ec%a7%84.png\r\n"));
        assert_eq!(body, payload);

        let dest_bad = dir.join("bad.bin");
        let bad_dl: Value = serde_json::from_str(&download_remote_attachment(&upload_base, "device-tok", "../secret", dest_bad.to_str().unwrap())).unwrap();
        assert_eq!(bad_dl["ok"], false);
        assert_eq!(bad_dl["error"], "invalid_attachment_id");

        let mut dl_srv = Listener::bind().await;
        let dl_base = format!("http://{}", dl_srv.addr());
        let dl_task = tokio::spawn(async move {
            let mut s = dl_srv.accept().await.unwrap();
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") { assert_ne!(s.read_line(&mut head).await.unwrap(), 0); }
            assert!(head.starts_with("GET /api/remote/attachments/att_01.png "));
            let hdr = format!("HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", payload.len());
            drop(s.write_all(hdr.as_bytes()).await);
            drop(s.write_all(payload).await);
            drop(s.shutdown().await);
        });
        let dest = dir.join("nested").join("att_01.png");
        let dl_json: Value = serde_json::from_str(&download_remote_attachment(&dl_base, "device-tok", "att_01.png", dest.to_str().unwrap())).unwrap();
        dl_task.await.unwrap();
        assert_eq!(dl_json["ok"], true);
        assert_eq!(dl_json["size"], payload.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), payload);

        let (nf_base, _) = canned(http_reply("404 Not Found", &json!({}))).await;
        let nf_json: Value = serde_json::from_str(&download_remote_attachment(&nf_base, "device-tok", "att_missing", dir.join("miss.bin").to_str().unwrap())).unwrap();
        assert_eq!(nf_json["ok"], false);
        assert_eq!(nf_json["error"], "attachment_not_found");

        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn background_mode_unsubscribes_and_stops_bootstrap_polling() {
        let engine = engine_viewing("t1");
        let polls = Arc::new(AtomicU64::new(0));
        let p = polls.clone();
        let bs: Box<BootstrapSource> = Box::new(move || {
            p.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({
                    "capabilities": [], "cook_order": [], "threads": [snapshot("t1").thread]
                })).unwrap())))
            })
        });
        let expected_sub = WsClientMsg::Subscribe { targets: vec![SubscribeTarget { thread_id: "t1".into(), epoch: Some("a".into()), after_seq: 0 }] };
        let (mut peer, task) = link(&engine, bs).await;
        push(&mut peer, hello(vec![snapshot("t1").thread])).await;
        assert_eq!(incoming(&mut peer).await, expected_sub);
        timeout(Duration::from_secs(2), async {
            while polls.load(Ordering::SeqCst) < 1 { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();

        // Enter background: unsubscribes active thread and stops periodic HTTP bootstrap polls.
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t1".into()] });
        let count_bg = polls.load(Ordering::SeqCst);
        sleep(Duration::from_millis(120)).await;
        assert_eq!(polls.load(Ordering::SeqCst), count_bg);

        // Return to foreground: re-subscribes and triggers bootstrap refresh immediately.
        engine.set_background(false);
        assert_eq!(incoming(&mut peer).await, expected_sub);
        timeout(Duration::from_secs(2), async {
            while polls.load(Ordering::SeqCst) <= count_bg { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();

        sleep(Duration::from_millis(250)).await;
        engine.probe_connection();
        let WsClientMsg::Ping { ts } = incoming(&mut peer).await else { panic!("expected resume probe") };
        push(&mut peer, WsServerMsg::Pong { ts }).await;
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t1".into()] });
        sleep(Duration::from_millis(50)).await;
        assert_eq!(polls.load(Ordering::SeqCst), count_bg + 1);

        engine.disconnect();
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Err(DisconnectReason::ManualDisconnect));
    }

    fn controlled_bootstrap() -> (Box<BootstrapSource>, mpsc::UnboundedReceiver<oneshot::Sender<Polled>>) {
        let (requests, polls) = mpsc::unbounded_channel();
        let source: Box<BootstrapSource> = Box::new(move || {
            let (reply, pending) = oneshot::channel::<Polled>();
            requests.send(reply).unwrap();
            Box::pin(async move { pending.await.unwrap() })
        });
        (source, polls)
    }

    #[tokio::test]
    async fn a_changed_list_is_loaded_at_once_but_not_in_the_background() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let (source, mut polls) = controlled_bootstrap();
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![])).await;
        let next = async |polls: &mut mpsc::UnboundedReceiver<oneshot::Sender<Polled>>| timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let none = async |polls: &mut mpsc::UnboundedReceiver<oneshot::Sender<Polled>>| timeout(Duration::from_millis(100), polls.recv()).await.is_err();
        next(&mut polls).await.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
        assert!(none(&mut polls).await, "idle");
        push(&mut peer, WsServerMsg::ThreadsChanged).await;
        let held = next(&mut polls).await;
        // The answer on its way can be from before the change.
        push(&mut peer, WsServerMsg::ThreadsChanged).await;
        assert!(none(&mut polls).await, "one at a time");
        held.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
        let index = serde_json::from_value(json!({"threads": [snapshot("new").thread]})).unwrap();
        next(&mut polls).await.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).unwrap();
        eventually(&engine, |u| u["threads"][0]["thread_id"] == "new").await;
        engine.set_background(true);
        sleep(Duration::from_millis(50)).await;
        push(&mut peer, WsServerMsg::ThreadsChanged).await;
        assert!(none(&mut polls).await, "nobody looks at it");
        engine.set_background(false);
        let held = next(&mut polls).await;
        engine.set_background(true);
        sleep(Duration::from_millis(50)).await;
        push(&mut peer, WsServerMsg::ThreadsChanged).await;
        assert!(none(&mut polls).await, "one at a time");
        engine.set_background(false);
        held.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
        next(&mut polls).await.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn resume_preserves_the_repoll_for_a_background_close_ack() {
        let engine = engine_viewing("kept");
        let (source, mut polls) = controlled_bootstrap();
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("kept").thread, snapshot("a").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let held = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        engine.set_background(true);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { .. }));
        push(&mut peer, WsServerMsg::CommandAck {
            command_id: "close".into(), ok: true, error: None, thread_id: Some("a".into()), turn_id: None,
        }).await;
        eventually(&engine, |u| u["last_command_ack"]["command_id"] == "close").await;
        engine.set_background(false);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        assert_eq!(ui(&engine)["threads"].as_array().unwrap().len(), 2);
        held.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
        let fresh = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let index = serde_json::from_value(json!({"threads": [snapshot("kept").thread]})).unwrap();
        fresh.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).unwrap();
        let after = eventually(&engine, |u| u["threads"].as_array().unwrap().len() == 1).await;
        assert_eq!(after["threads"][0]["thread_id"], "kept");
        assert!(timeout(Duration::from_millis(50), polls.recv()).await.is_err());
        task.abort();
    }

    #[tokio::test]
    async fn coalesced_background_and_foreground_refresh_once_with_a_separate_probe() {
        for early_probe in [true, false] {
            let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
            let (source, mut polls) = controlled_bootstrap();
            let (mut peer, task) = link(&engine, source).await;
            push(&mut peer, hello(vec![])).await;
            let initial = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
            initial.send(Ok(BootstrapOutcome::Unchanged)).unwrap();
            eventually(&engine, |_| engine.last_bootstrap_ms() > 0).await;

            // No yield between the two writes on this single-thread runtime.
            engine.set_background(true);
            engine.set_background(false);
            let mut probe = async || {
                engine.probe_connection();
                let WsClientMsg::Ping { ts } = incoming(&mut peer).await else { panic!("expected resume probe") };
                push(&mut peer, WsServerMsg::Pong { ts }).await;
            };
            if early_probe { probe().await; }
            let foreground = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
            let index = serde_json::from_value(json!({"threads": [snapshot("new").thread]})).unwrap();
            foreground.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).unwrap();
            eventually(&engine, |u| u["threads"][0]["thread_id"] == "new").await;
            if !early_probe { probe().await; }
            assert!(timeout(Duration::from_millis(50), polls.recv()).await.is_err());
            assert!(peer.next().now_or_never().is_none());
            task.abort();
        }
    }

    #[tokio::test]
    async fn resume_probe_keeps_a_pending_foreground_poll_but_a_network_change_replaces_it() {
        let engine = engine_viewing("t");
        let (source, mut polls) = controlled_bootstrap();
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let initial = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let index = serde_json::from_value(json!({"threads": [snapshot("t").thread]})).unwrap();
        assert!(initial.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).is_ok());
        eventually(&engine, |_| engine.last_bootstrap_ms() > 0).await;
        engine.set_background(true);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { .. }));
        engine.set_background(false);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let mut foreground = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        engine.probe_connection();
        let WsClientMsg::Ping { ts } = incoming(&mut peer).await else { panic!("expected resume probe") };
        assert!(!foreground.is_closed() && polls.try_recv().is_err());
        push(&mut peer, WsServerMsg::Pong { ts }).await;
        engine.shared.wake();
        timeout(Duration::from_secs(2), foreground.closed()).await.unwrap();
        let _replacement = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn approval_sync_requires_a_post_request_poll_even_on_a_retained_connection() {
        let engine = engine_viewing("t");
        let (requests, mut polls) = mpsc::unbounded_channel();
        let source: Box<BootstrapSource> = Box::new(move || {
            let (reply, pending) = oneshot::channel::<Polled>();
            requests.send(reply).unwrap();
            Box::pin(async move { pending.await.unwrap() })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let initial = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let index = serde_json::from_value(json!({"threads": [snapshot("t").thread]})).unwrap();
        assert!(initial.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).is_ok());
        eventually(&engine, |_| engine.last_bootstrap_ms() > 0).await;
        engine.set_background(true);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { .. }));
        let resume = engine.request_approval_sync();
        engine.set_background(false);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let mut previous = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let tap = engine.request_approval_sync();
        assert!(tap > resume);
        timeout(Duration::from_secs(2), previous.closed()).await.unwrap();
        let fresh = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let cached = ui(&engine);
        assert_eq!(cached["approval_sync"], 0);
        assert_eq!(cached["active_snapshot"]["thread"]["thread_id"], "t");
        assert!(fresh.send(Ok(BootstrapOutcome::Unchanged)).is_ok());
        let confirmed = eventually(&engine, |s| s["approval_sync"] == tap).await;
        assert_ne!(confirmed["version"], cached["version"]);
        let next = engine.request_approval_sync();
        let changed = timeout(Duration::from_secs(2), polls.recv()).await.unwrap().unwrap();
        let mut head = snapshot("t").thread;
        head.last_seq = 13;
        let index = serde_json::from_value(json!({"threads": [head]})).unwrap();
        assert!(changed.send(Ok(BootstrapOutcome::Updated(Box::new(index)))).is_ok());
        let confirmed = eventually(&engine, |s| s["approval_sync"] == next).await;
        assert_eq!(confirmed["threads"][0]["last_seq"], 13);
        task.abort();
    }

    #[tokio::test]
    async fn offline_network_parks_reconnect_loop_with_zero_dials() {
        let mut listener = Listener::bind().await;
        let addr = listener.addr();
        let dials = Arc::new(AtomicU64::new(0));
        let d = dials.clone();
        let srv = tokio::spawn(async move {
            while let Ok(stream) = listener.accept().await {
                d.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    drop(ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await);
                    while ws.next().await.is_some() {}
                }
            }
        });

        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.set_network_available(false);
        engine.connect(&format!("http://{addr}"), "fixture-token").unwrap();
        let s = eventually(&engine, |u| u["connection"]["status"] == "disconnected").await;
        assert_eq!(s["connection"]["status"], "disconnected");
        sleep(Duration::from_millis(200)).await;
        assert_eq!(dials.load(Ordering::SeqCst), 0);

        engine.set_network_available(true);
        let connected = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(connected["connection"]["status"], "connected");
        assert_eq!(dials.load(Ordering::SeqCst), 1);
        engine.disconnect();
        srv.abort();
    }

    #[tokio::test]
    async fn network_loss_exits_live_exchange_immediately() {
        let engine = engine_viewing("t1");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t1").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        assert_eq!(ui(&engine)["connection"]["status"], "connected");

        engine.set_network_available(false);
        assert_eq!(timeout(Duration::from_secs(1), task).await.unwrap().unwrap(), Err(DisconnectReason::TransientNetwork));
    }

    #[tokio::test]
    async fn network_loss_during_hello_exits_immediately() {
        let engine = engine_viewing("t1");
        let (_peer, task) = link(&engine, no_bootstrap()).await;
        sleep(Duration::from_millis(30)).await;
        engine.set_network_available(false);
        assert_eq!(timeout(Duration::from_secs(1), task).await.unwrap().unwrap(), Err(DisconnectReason::TransientNetwork));
    }

    #[tokio::test]
    async fn background_bootstrap_confirms_401_and_retries_after_unavailable() {
        // First 401 in background must trigger the confirming second request and revoke.
        let engine = engine_viewing("t1");
        engine.set_background(true);
        let calls = Arc::new(AtomicU64::new(0));
        let c = calls.clone();
        let src_401: Box<BootstrapSource> = Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(PollError::Unauthorized) })
        });
        let (mut peer, task) = link(&engine, src_401).await;
        push(&mut peer, hello(vec![snapshot("t1").thread])).await;
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Err(DisconnectReason::AuthRevoked));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Unavailable must not clear bg_bootstrap_pending; returning to foreground/wake retries immediately.
        let engine = engine_viewing("t2");
        engine.set_background(true);
        let attempts = Arc::new(AtomicU64::new(0));
        let a = attempts.clone();
        let src_flaky: Box<BootstrapSource> = Box::new(move || {
            let n = a.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if n == 0 {
                    Err(PollError::Unavailable)
                } else {
                    Ok(BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({
                        "capabilities": [], "cook_order": [], "threads": [snapshot("t2").thread]
                    })).unwrap())))
                }
            })
        });
        let (mut peer, task) = link(&engine, src_flaky).await;
        push(&mut peer, hello(vec![snapshot("t2").thread])).await;
        timeout(Duration::from_secs(2), async {
            while attempts.load(Ordering::SeqCst) < 1 { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
        // Enter foreground -> clears retry backoff and succeeds; returning to background must not start extra poll.
        engine.set_background(false);
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        timeout(Duration::from_secs(2), async {
            while attempts.load(Ordering::SeqCst) < 2 { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
        sleep(Duration::from_millis(50)).await;
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t2".into()] });
        let settled = attempts.load(Ordering::SeqCst);
        sleep(Duration::from_millis(120)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), settled);
        engine.disconnect();
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Err(DisconnectReason::ManualDisconnect));
    }

    #[test]
    fn bootstrap_retry_delay_backs_off_in_foreground_and_background() {
        let fg: Vec<Duration> = (0..=5).map(|r| bootstrap_retry_delay(false, r)).collect();
        assert_eq!(fg, [6, 12, 24, 48, 60, 60].map(Duration::from_secs));
        let bg: Vec<Duration> = (0..=5).map(|r| bootstrap_retry_delay(true, r)).collect();
        assert_eq!(bg, [15, 30, 60, 120, 240, 300].map(Duration::from_secs));
    }

    #[test]
    fn mode_transition_checks_old_timeout_and_resets_last_seen() {
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mono_now = Instant::now();

        // BG direct (450s) -> FG (105s) after 180s idle must NOT be treated as sleep.
        let mut last_seen = t0;
        let mut liveness = SessionLiveness {
            idle_timeout: BG_DIRECT_IDLE_TIMEOUT,
            idle_deadline: mono_now + BG_DIRECT_IDLE_TIMEOUT,
            wake_probe: None,
        };
        let wall_now = t0 + Duration::from_secs(180);
        assert!(!liveness.transition_idle_timeout(IDLE_TIMEOUT, &mut last_seen, wall_now, mono_now));
        assert_eq!(last_seen, wall_now);
        assert_eq!(liveness.idle_timeout, IDLE_TIMEOUT);
        assert_eq!(liveness.idle_deadline, mono_now + IDLE_TIMEOUT);
        assert!(!slept_through_with(last_seen, wall_now + Duration::from_secs(1), liveness.idle_timeout));

        // Exceeding the old BG timeout on BG -> FG transition must report sleep.
        let mut last_seen_bg = t0;
        let mut liveness_bg = SessionLiveness {
            idle_timeout: BG_DIRECT_IDLE_TIMEOUT,
            idle_deadline: mono_now + BG_DIRECT_IDLE_TIMEOUT,
            wake_probe: None,
        };
        assert!(liveness_bg.transition_idle_timeout(
            IDLE_TIMEOUT,
            &mut last_seen_bg,
            t0 + BG_DIRECT_IDLE_TIMEOUT + Duration::from_secs(1),
            mono_now,
        ));

        // Exceeding the old FG timeout on FG -> BG transition must report sleep.
        let mut last_seen_fg = t0;
        let mut liveness_fg = SessionLiveness {
            idle_timeout: IDLE_TIMEOUT,
            idle_deadline: mono_now + IDLE_TIMEOUT,
            wake_probe: None,
        };
        assert!(liveness_fg.transition_idle_timeout(
            BG_DIRECT_IDLE_TIMEOUT,
            &mut last_seen_fg,
            t0 + IDLE_TIMEOUT + Duration::from_secs(1),
            mono_now,
        ));
    }

    #[tokio::test]
    async fn foreground_failed_bootstrap_still_retries_after_entering_background() {
        let engine = engine_viewing("t3");
        let attempts = Arc::new(AtomicU64::new(0));
        let a = attempts.clone();
        let src_flaky: Box<BootstrapSource> = Box::new(move || {
            let n = a.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if n == 0 {
                    Err(PollError::Unavailable)
                } else {
                    Ok(BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({
                        "capabilities": [], "cook_order": [], "threads": [snapshot("t3").thread]
                    })).unwrap())))
                }
            })
        });
        let (mut peer, task) = link(&engine, src_flaky).await;
        push(&mut peer, hello(vec![snapshot("t3").thread])).await;
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));

        timeout(Duration::from_secs(2), async {
            while attempts.load(Ordering::SeqCst) < 1 { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
        sleep(Duration::from_millis(50)).await;

        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["t3".into()] });

        timeout(Duration::from_secs(9), async {
            while attempts.load(Ordering::SeqCst) < 2 { sleep(Duration::from_millis(25)).await; }
        }).await.unwrap();
        sleep(Duration::from_millis(120)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        engine.disconnect();
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Err(DisconnectReason::ManualDisconnect));
    }

    #[tokio::test]
    async fn unpark_publishes_connecting_and_duplicate_available_keeps_primary_candidate() {
        let mut primary = Listener::bind().await;
        let primary_addr = primary.addr();
        let primary_url = format!("http://{primary_addr}");
        let primary_dials = Arc::new(AtomicU64::new(0));
        let pd = primary_dials.clone();
        let primary_srv = tokio::spawn(async move {
            while let Ok(stream) = primary.accept().await {
                let pd = pd.clone();
                tokio::spawn(async move {
                    // Slow, but inside `SPARE_DIAL_DELAY`.
                    sleep(Duration::from_millis(250)).await;
                    if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                        pd.fetch_add(1, Ordering::SeqCst);
                        drop(ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await);
                        while ws.next().await.is_some() {}
                    }
                });
            }
        });

        let mut fallback = Listener::bind().await;
        let fallback_addr = fallback.addr();
        let fallback_url = format!("http://{fallback_addr}");
        let fallback_dials = Arc::new(AtomicU64::new(0));
        let fd = fallback_dials.clone();
        let fallback_srv = tokio::spawn(async move {
            while let Ok(stream) = fallback.accept().await {
                fd.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    drop(ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await);
                    while ws.next().await.is_some() {}
                }
            }
        });

        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.set_network_available(false);
        engine.connect(&format!("{primary_url}\n{fallback_url}"), "fixture-token").unwrap();
        let parked = eventually(&engine, |u| u["connection"]["status"] == "disconnected").await;
        assert_eq!(parked["connection"]["status"], "disconnected");
        sleep(Duration::from_millis(120)).await;
        assert_eq!(primary_dials.load(Ordering::SeqCst), 0);
        assert_eq!(fallback_dials.load(Ordering::SeqCst), 0);

        engine.set_network_available(true);
        let connecting = eventually(&engine, |u| u["connection"]["status"] == "connecting").await;
        assert_eq!(connecting["connection"]["status"], "connecting");
        assert_eq!(connecting["endpoint"], primary_url);

        // Duplicate availability signals during handshake must not cancel the dial or advance active_idx.
        sleep(Duration::from_millis(60)).await;
        engine.set_network_available(true);
        sleep(Duration::from_millis(60)).await;
        engine.set_network_available(true);

        let connected = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(connected["endpoint"], primary_url);
        assert_eq!(primary_dials.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_dials.load(Ordering::SeqCst), 0);
        engine.disconnect();
        primary_srv.abort();
        fallback_srv.abort();
    }

    #[tokio::test]
    async fn rapid_offline_online_bounce_restarts_live_session_without_shifting_candidate() {
        let mut primary = Listener::bind().await;
        let primary_addr = primary.addr();
        let primary_url = format!("http://{primary_addr}");
        let primary_dials = Arc::new(AtomicU64::new(0));
        let pd = primary_dials.clone();
        let primary_srv = tokio::spawn(async move {
            while let Ok(stream) = primary.accept().await {
                let pd = pd.clone();
                tokio::spawn(async move {
                    if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                        pd.fetch_add(1, Ordering::SeqCst);
                        drop(ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await);
                        while ws.next().await.is_some() {}
                    }
                });
            }
        });

        let mut fallback = Listener::bind().await;
        let fallback_addr = fallback.addr();
        let fallback_url = format!("http://{fallback_addr}");
        let fallback_dials = Arc::new(AtomicU64::new(0));
        let fd = fallback_dials.clone();
        let fallback_srv = tokio::spawn(async move {
            while let Ok(stream) = fallback.accept().await {
                fd.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    drop(ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await);
                    while ws.next().await.is_some() {}
                }
            }
        });

        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&format!("{primary_url}\n{fallback_url}"), "fixture-token").unwrap();
        let first = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(first["endpoint"], primary_url);
        assert_eq!(primary_dials.load(Ordering::SeqCst), 1);

        // Synchronous offline -> online bounce must still restart the live session on primary.
        engine.set_network_available(false);
        engine.set_network_available(true);

        timeout(Duration::from_secs(3), async {
            while primary_dials.load(Ordering::SeqCst) < 2 { sleep(Duration::from_millis(10)).await; }
        }).await.unwrap();
        let second = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(second["endpoint"], primary_url);
        assert_eq!(primary_dials.load(Ordering::SeqCst), 2);
        assert_eq!(fallback_dials.load(Ordering::SeqCst), 0);
        engine.disconnect();
        primary_srv.abort();
        fallback_srv.abort();
    }

    #[tokio::test]
    async fn background_keeps_backoff_pending_until_foreground_wakes_it() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut mode_rx = engine.shared.power_tx.subscribe();
        let mut policy = BackoffPolicy::seeded(1);
        policy.next_delay_ms();
        {
            let mut waiting = std::pin::pin!(engine.shared.backoff(30_000, &mut policy, &mut mode_rx, 0));
            assert!(waiting.as_mut().now_or_never().is_none());
            engine.set_background(true);
            assert!(waiting.as_mut().now_or_never().is_none());
            engine.set_background(false);
            assert_eq!(waiting.as_mut().now_or_never(), Some(true));
        }
        assert_eq!(policy.attempt(), 0);
    }

    #[tokio::test]
    async fn backoff_exits_immediately_on_prior_network_bounce_or_offline() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut mode_rx = engine.shared.power_tx.subscribe();
        let dial_epoch = mode_rx.borrow().network_epoch;
        let mut policy = BackoffPolicy::seeded(1);
        for _ in 0..4 { policy.next_delay_ms(); }
        assert!(policy.attempt() > 0);

        // Bounce completes before backoff() starts: must return true immediately and reset policy.
        engine.set_network_available(false);
        engine.set_network_available(true);
        let woke = timeout(
            Duration::from_millis(500),
            engine.shared.backoff(30_000, &mut policy, &mut mode_rx, dial_epoch),
        ).await.unwrap();
        assert!(woke);
        assert_eq!(policy.attempt(), 0);

        // Going offline before backoff() starts: must return false immediately so reconnect() parks.
        engine.set_network_available(false);
        let woke_offline = timeout(
            Duration::from_millis(500),
            engine.shared.backoff(30_000, &mut policy, &mut mode_rx, dial_epoch),
        ).await.unwrap();
        assert!(!woke_offline);
    }

    #[tokio::test]
    async fn remote_bootstrap_sends_if_none_match_and_handles_304_not_modified() {
        let mut listener = Listener::bind().await;
        let addr = listener.addr();
        let seen_if_none_match = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen = seen_if_none_match.clone();
        let srv = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for i in 0..2 {
                let mut sock = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let inm = req.lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("if-none-match:").map(|_| l.split_once(':').unwrap().1.trim().to_owned()));
                seen.lock().unwrap().push(inm);
                let reply = if i == 0 {
                    let body = json!({"threads": []}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: W/\"abc123\"\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 304 Not Modified\r\netag: W/\"abc123\"\r\nconnection: close\r\n\r\n".into()
                };
                sock.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let bs = remote_bootstrap(&format!("http://{addr}"), bearer_header("fixture-token").unwrap(), None);
        assert!(matches!(bs().await, Ok(BootstrapOutcome::Updated(_))));
        assert!(matches!(bs().await, Ok(BootstrapOutcome::Unchanged)));
        srv.await.unwrap();
        assert_eq!(*seen_if_none_match.lock().unwrap(), vec![None, Some("W/\"abc123\"".into())]);
    }

    #[tokio::test]
    async fn session_delta_base_mismatch_triggers_rewatch_for_fresh_snapshot() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.watch_session("claude", "s");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![])).await;
        let watch = WsClientMsg::WatchSession { provider: Provider::Claude, session_id: "s".into(), supports_delta: true };
        assert_eq!(incoming(&mut peer).await, watch);

        // Delta arrives with no baseline -> core must re-send WatchSession to get a full snapshot.
        push_raw(&mut peer, json!({
            "op": "session_delta",
            "delta": {
                "provider": "claude", "id": "s", "title": "Fixture", "status": "active",
                "revision": 2, "base_revision": 1, "base_item_count": 1, "drop_prefix": 0, "keep_len": 1, "items": []
            }
        })).await;
        assert_eq!(incoming(&mut peer).await, watch);
        push_raw(&mut peer, json!({
            "op": "session_snapshot",
            "transcript": { "provider": "claude", "id": "s", "title": "Fixture", "status": "active", "revision": 2, "items": [] }
        })).await;
        eventually(&engine, |u| u["watched_session"]["revision"] == 2).await;
        task.abort();
    }

    const MATCH: usize = 258;
    /// A gzip member holding `matches * MATCH + 1` zero bytes in one fixed-Huffman block.
    fn gzip_zeros(matches: usize) -> Vec<u8> {
        let (mut out, mut acc, mut bits) = (vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255], 0u32, 0);
        // Codes are listed bit-reversed: final block, fixed codes, literal 0, then (length 258, distance 1).
        let codes = [(1, 1), (1, 2), (0x0c, 8)].into_iter().chain(std::iter::repeat_n((0xa3, 13), matches)).chain([(0, 7), (0, 7)]);
        for (code, len) in codes {
            acc |= code << bits;
            bits += len;
            while bits >= 8 { out.push(acc as u8); acc >>= 8; bits -= 8; }
        }
        let size = matches * MATCH + 1;
        let crc = !(0..size).fold(!0u32, |crc, _| (0..8).fold(crc, |c, _| if c & 1 == 1 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 }));
        out.extend(crc.to_le_bytes());
        out.extend((size as u32).to_le_bytes());
        out
    }
    /// Serves a gzip body without a length. With `hold`, the end is withheld and the connection stays open.
    async fn gzip_server(status: &'static str, body: Vec<u8>, hold: bool) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let _ = sock.read(&mut [0; 4096]).await;
                    let _ = sock.write_all(format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-encoding: gzip\r\nconnection: close\r\n\r\n").as_bytes()).await;
                    let _ = sock.write_all(&body[..body.len() - if hold { 32 } else { 0 }]).await;
                    if hold { let _ = sock.read(&mut [0; 1]).await; }
                });
            }
        });
        base
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn gzip_replies_are_capped_by_their_inflated_size() {
        let within = gzip_zeros(1_000);
        let served = gzip_server("200 OK", within.clone(), false).await;
        let get = async |base: &str| shared_http_client().unwrap().get(base).send().await.unwrap();
        let resp = get(&served).await;
        assert_eq!(resp.content_length(), None, "inflated size is unknown in advance");
        assert_eq!(read_bounded_body(resp, 1_000 * MATCH + 1).await.unwrap(), vec![0; 1_000 * MATCH + 1]);
        assert!(within.len() < 2_000);
        assert!(matches!(read_bounded_body(get(&served).await, 1_000 * MATCH).await, Err(BodyError::TooLarge)));

        // The compressed bytes stay far below the limit and the reply never ends, so only a running count can stop it.
        let bomb = gzip_zeros(MAX_REMOTE_BODY_BYTES / MATCH + 1_000);
        assert!(bomb.len() < MAX_REMOTE_BODY_BYTES / 100);
        let ok = gzip_server("200 OK", bomb.clone(), true).await;
        let failed = gzip_server("500 Internal Server Error", bomb.clone(), true).await;
        let file = std::env::temp_dir().join(format!("nocap-gzip-test-{}", rand::random::<u64>()));
        std::fs::write(&file, b"payload").unwrap();
        let replies = timeout(Duration::from_secs(15), tokio::task::spawn_blocking({
            let (ok, failed, file) = (ok.clone(), failed.clone(), file.to_str().unwrap().to_owned());
            move || [
                fetch_session_transcript(&ok, "gzip-token", "claude", "s"),
                fetch_remote_quotas(&ok, "gzip-token", "ko", "30d"),
                refresh_remote_quotas(&ok, "gzip-token", "", "", ""),
                search_remote_sessions(&ok, "gzip-token", "q", "", "", "all"),
                upload_remote_attachment(&ok, "gzip-token", &file, "a.bin", ""),
                upload_remote_attachment(&failed, "gzip-token", &file, "a.bin", ""),
            ]
        })).await.unwrap().unwrap();
        let _ = std::fs::remove_file(&file);
        let errors: Vec<String> = replies.iter().map(|r| serde_json::from_str::<Value>(r).unwrap()["error"].as_str().unwrap().to_owned()).collect();
        assert_eq!(errors, ["response_too_large", "response_too_large", "response_too_large", "response_too_large", "response_too_large", "http_500"]);
        let poll = remote_bootstrap(&ok, bearer_header("gzip-token").unwrap(), None);
        assert!(matches!(timeout(Duration::from_secs(5), poll()).await.unwrap(), Err(PollError::Unavailable)));

        for (status, expected) in [("200 OK", "Invalid pairing response"), ("400 Bad Request", "pairing_rejected")] {
            let pair = gzip_server(status, gzip_zeros(MAX_PAIR_BODY_BYTES / MATCH + 1_000), true).await;
            let read = timeout(Duration::from_secs(5), async { read_pair_response(get(&pair).await).await }).await.unwrap();
            assert_eq!(read.err().as_deref(), Some(expected));
        }

        // A declared length over the limit is refused before any of it is read.
        let declared = reqwest::Response::from(Response::builder().body(vec![b' '; 65]).unwrap());
        assert!(matches!(read_bounded_body(declared, 64).await, Err(BodyError::TooLarge)));
    }

    #[tokio::test]
    async fn unchanged_poll_advances_freshness_without_publishing_another_snapshot() {
        let engine = engine_viewing("t");
        let polls = AtomicU64::new(0);
        let source: Box<BootstrapSource> = Box::new(move || {
            let n = polls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                Ok(if n == 0 {
                    BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({"threads": [snapshot("t").thread]})).unwrap()))
                } else {
                    BootstrapOutcome::Unchanged
                })
            })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        eventually(&engine, |_| engine.last_bootstrap_ms() > 0).await;
        let first = engine.last_bootstrap_ms();
        let version = engine.shared.state.version();
        sleep(Duration::from_millis(10)).await;
        // An ack requests the next poll immediately. Only the ack should change the state version.
        push(&mut peer, WsServerMsg::CommandAck { command_id: "c".into(), ok: true, error: None, thread_id: None, turn_id: None }).await;
        eventually(&engine, |_| engine.last_bootstrap_ms() > first).await;
        assert_eq!(engine.shared.state.version(), version + 1);
        task.abort();
    }

    #[tokio::test]
    async fn not_modified_poll_evicts_a_vanished_thread_and_unsubscribes_it() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let polls = Arc::new(AtomicU64::new(0));
        let p = polls.clone();
        let source: Box<BootstrapSource> = Box::new(move || {
            let n = p.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Ok(if n == 0 { BootstrapOutcome::Updated(Box::new(serde_json::from_value(json!({"threads": [snapshot("kept").thread]})).unwrap())) } else { BootstrapOutcome::Unchanged })
            })
        });
        // Discovered over the socket before the first poll, which does not list it.
        let ids = |u: &Value| u["threads"].as_array().unwrap().iter().map(|t| t["thread_id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("kept").thread])).await;
        push(&mut peer, WsServerMsg::Snapshot { snapshot: snapshot("ghost") }).await;
        eventually(&engine, |u| ids(u).len() == 2).await;
        engine.select_thread("ghost");
        assert!(matches!(incoming(&mut peer).await, WsClientMsg::Subscribe { .. }));
        let ack = || WsServerMsg::CommandAck { command_id: "c".into(), ok: true, error: None, thread_id: None, turn_id: None };
        for _ in 0..3 {
            if ids(&ui(&engine)).len() == 1 { break; }
            let before = polls.load(Ordering::SeqCst);
            push(&mut peer, ack()).await;
            timeout(Duration::from_secs(2), async { while polls.load(Ordering::SeqCst) == before { sleep(Duration::from_millis(5)).await; } }).await.unwrap();
            sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(ids(&ui(&engine)), ["kept"]);
        assert!(ui(&engine)["selected_thread_id"].is_null());
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Unsubscribe { thread_ids: vec!["ghost".into()] });
        task.abort();
    }

    #[tokio::test]
    async fn watch_resync_survives_the_background_and_is_settled_by_the_next_watch() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.watch_session("claude", "s");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![])).await;
        let watch = WsClientMsg::WatchSession { provider: Provider::Claude, session_id: "s".into(), supports_delta: true };
        assert_eq!(incoming(&mut peer).await, watch);
        engine.set_background(true);
        assert_eq!(incoming(&mut peer).await, WsClientMsg::UnwatchSession { provider: Provider::Claude, session_id: "s".into() });

        // A delta already in flight arrives after the unwatch and has no baseline.
        let orphan = json!({"op": "session_delta", "delta": {
            "provider": "claude", "id": "s", "title": "Fixture", "status": "active",
            "revision": 2, "base_revision": 1, "base_item_count": 1, "drop_prefix": 0, "keep_len": 1, "items": []
        }});
        push_raw(&mut peer, orphan.clone()).await;
        push(&mut peer, WsServerMsg::CookOrderUpdated { cook_order: vec![] }).await;
        sleep(Duration::from_millis(100)).await;
        assert!(engine.shared.state.take_watch_resync(), "the request must outlive the background");
        push_raw(&mut peer, orphan.clone()).await;
        sleep(Duration::from_millis(100)).await;

        engine.set_background(false);
        assert_eq!(incoming(&mut peer).await, watch);
        assert!(!engine.shared.state.take_watch_resync());
        // Snapshots that are refused as older than the polled revision do not refill the resync budget.
        engine.shared.state.apply_bootstrap(serde_json::from_value(json!({"recent_sessions": [
            {"id": "s", "provider": "claude", "title": "Fixture", "resume_id": "s", "status": "active", "revision": 9}
        ]})).unwrap());
        let mut rewatched = 0;
        for _ in 0..4 {
            push_raw(&mut peer, orphan.clone()).await;
            push_raw(&mut peer, json!({"op": "session_snapshot", "transcript": {"provider": "claude", "id": "s", "title": "Fixture", "revision": 2}})).await;
            if let Ok(Some(Ok(frame))) = timeout(Duration::from_millis(200), peer.next()).await {
                assert_eq!(serde_json::from_slice::<WsClientMsg>(&frame.into_data()).unwrap(), watch);
                rewatched += 1;
            }
        }
        assert_eq!(rewatched, 2);
        push_raw(&mut peer, json!({"op": "session_snapshot", "transcript": {"provider": "claude", "id": "s", "title": "Fixture", "revision": 9}})).await;
        eventually(&engine, |u| u["watched_session"]["revision"] == 9).await;
        assert!(!engine.shared.state.take_watch_resync());
        task.abort();
    }

    #[test]
    fn a_new_quick_tunnel_replaces_stale_ones_but_not_the_path_in_use() {
        let urls = |list: &[&str]| normalize_endpoints(list.iter().copied()).unwrap();
        let bases = |r: &Route| r.candidates.iter().map(|c| c.http_base.clone()).collect::<Vec<_>>();
        let (one, two, three) = ("https://one.trycloudflare.com", "https://two.trycloudflare.com", "https://three.trycloudflare.com");
        let (tail, own) = ("http://100.64.0.2:4748", "https://mac.example.com");
        let mut route = Route::new(&[one, tail, two, own].join("\n"), "fixture").unwrap();
        route.active_idx = 2;
        // Without a Quick Tunnel in the list nothing supersedes the old names. They may still recover.
        route.adopt_advertised(urls(&[tail]));
        assert_eq!((bases(&route), route.active_idx), ([one, tail, two, own].map(String::from).to_vec(), 2));
        route.adopt_advertised(Vec::new());
        assert_eq!(route.candidates.len(), 4);

        route.adopt_advertised(urls(&[three, tail]));
        assert_eq!(bases(&route), [tail, two, own, three]);
        assert_eq!(route.active().http_base, two);
        let hosts: Vec<_> = route.dial_order(0).into_iter().map(|(i, t)| (i, t.tunnel.map(|t| t.host))).collect();
        assert_eq!(hosts, [(1, Some("two.trycloudflare.com".into())), (2, None), (3, Some("three.trycloudflare.com".into())), (0, None)]);

        // Once another path is in use, the old tunnel goes too, however often the Mac rotates.
        route.active_idx = 0;
        for i in 0..20 { route.adopt_advertised(urls(&[&format!("https://rotated-{i}.trycloudflare.com"), tail])); }
        assert_eq!(bases(&route), [tail, own, "https://rotated-19.trycloudflare.com"]);
        assert_eq!((route.active_idx, route.tunnels.len()), (0, 1));
        assert_eq!(route.dial_order(2).iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0]);
    }

    /// Accepts connections and reads the request but never answers. Reports each request and each hang-up.
    async fn silent() -> (String, mpsc::UnboundedReceiver<String>) {
        let mut l = Listener::bind().await;
        let (base, (seen, events)) = (format!("http://{}", l.addr()), mpsc::unbounded_channel());
        tokio::spawn(async move {
            while let Ok(mut s) = l.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut chunk = [0; 4096];
                    while let Ok(n) = s.read(&mut chunk).await {
                        if n == 0 { break; }
                        let _ = seen.send(String::from_utf8_lossy(&chunk[..n]).into_owned());
                    }
                    let _ = seen.send("closed".into());
                });
            }
        });
        (base, events)
    }

    #[tokio::test]
    async fn a_silent_path_fails_over_within_a_second_and_its_dial_is_dropped() {
        let (hanging, mut dead) = silent().await;
        let mut spare = Listener::bind().await;
        let spare_url = format!("http://{}", spare.addr());
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let started = Instant::now();
        engine.connect(&format!("{hanging}\n{spare_url}"), "race-token").unwrap();
        let mut peer = accept_async(timeout(Duration::from_secs(2), spare.accept()).await.unwrap().unwrap()).await.unwrap();
        assert!(started.elapsed() >= SPARE_DIAL_DELAY - Duration::from_millis(20) && started.elapsed() < Duration::from_secs(1));
        peer.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await.unwrap();
        let s = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(s["endpoint"], spare_url);
        assert!(s["last_error"].is_null());
        assert_eq!(engine.shared.control().route.as_ref().unwrap().active_idx, 1);

        // The command reaches the winner alone. The other path saw one handshake and then a hang-up.
        engine.send_command_json(r#"{"op":"send_turn","command_id":"once","thread_id":"t","prompt":"hi"}"#).unwrap();
        let command = timeout(Duration::from_secs(2), peer.next()).await.unwrap().unwrap().unwrap();
        assert!(command.to_text().unwrap().contains("\"once\""));
        assert!(timeout(Duration::from_secs(2), dead.recv()).await.unwrap().unwrap().starts_with("GET /ws/chat "));
        assert_eq!(timeout(Duration::from_secs(2), dead.recv()).await.unwrap().unwrap(), "closed");
        assert!(dead.try_recv().is_err());
        engine.shutdown();
    }

    #[tokio::test]
    async fn a_slow_path_outlives_a_refusing_spare_and_background_dials_stay_single() {
        // The spare rejects the bearer twice while the primary is still completing its handshake.
        let mut slow = Listener::bind().await;
        let slow_url = format!("http://{}", slow.addr());
        tokio::spawn(async move {
            let stream = slow.accept().await.unwrap();
            sleep(Duration::from_millis(1_200)).await;
            let mut ws = accept_async(stream).await.unwrap();
            ws.send(Message::text(serde_json::to_string(&hello(vec![])).unwrap())).await.unwrap();
            while ws.next().await.is_some_and(|f| f.is_ok()) {}
        });
        let (refusing, mut refused_dials) = canned(http_reply("401 Unauthorized", &json!({}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&format!("{slow_url}\n{refusing}"), "slow-token").unwrap();
        let s = eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        assert_eq!(s["endpoint"], slow_url);
        assert_eq!(drain(&mut refused_dials).len(), 2);
        engine.shutdown();

        let (hanging, mut first) = silent().await;
        let (other, mut second) = silent().await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.set_background(true);
        engine.connect(&format!("{hanging}\n{other}"), "background-token").unwrap();
        assert!(timeout(Duration::from_secs(2), first.recv()).await.unwrap().unwrap().starts_with("GET /ws/chat "));
        sleep(SPARE_DIAL_DELAY * 2).await;
        assert!(second.try_recv().is_err());
        // Returning to the foreground adds the spare to the dial that is already waiting.
        engine.set_background(false);
        assert!(timeout(Duration::from_secs(1), second.recv()).await.unwrap().unwrap().starts_with("GET /ws/chat "));
        assert!(first.try_recv().is_err());
        engine.shutdown();
    }

    #[tokio::test]
    async fn parallel_failures_count_once_per_sweep() {
        // Both answer 503, but only after the spare has joined. That is one failed sweep, not two.
        let slow_failure = async || {
            let mut l = Listener::bind().await;
            let (base, hits) = (format!("http://{}", l.addr()), Arc::new(AtomicU64::new(0)));
            let h = hits.clone();
            tokio::spawn(async move {
                while let Ok(mut s) = l.accept().await {
                    h.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        let _ = s.read(&mut [0; 2048]).await;
                        sleep(Duration::from_millis(700)).await;
                        let _ = s.write_all(http_reply("503 Unavailable", &json!({})).as_bytes()).await;
                        let _ = s.shutdown().await;
                    });
                }
            });
            (base, hits)
        };
        let ((a, a_hits), (b, b_hits)) = (slow_failure().await, slow_failure().await);
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&format!("{a}\n{b}"), "sweep-token").unwrap();
        let s = eventually(&engine, |u| u["connection"]["attempt"].as_u64().unwrap_or(0) >= 1).await;
        assert_eq!((s["connection"]["attempt"].as_u64(), s["last_error"].as_str(), s["endpoint"].as_str()), (Some(1), Some("mac_unreachable"), Some(a.as_str())));
        // The next sweep may already have redialed the first path, but not yet the second.
        assert!(a_hits.load(Ordering::SeqCst) <= 2 && b_hits.load(Ordering::SeqCst) == 1);
        engine.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rest_calls_prefer_the_live_path_and_stay_inside_the_pairing() {
        let index = json!({"threads": []});
        let (live, mut live_reqs) = gateway(serde_json::to_value(hello(vec![])).unwrap(), index).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let stale = refused().await;
        engine.connect(&format!("{stale}\n{live}"), "paired-token").unwrap();
        eventually(&engine, |u| u["connection"]["status"] == "connected").await;
        let auth = |token: &str| bearer_header(token).unwrap();
        assert_eq!(trusted_bases(&stale, &auth("paired-token")).unwrap(), [live.clone(), stale.clone()]);
        assert_eq!(trusted_bases("https://typed.example", &auth("paired-token")).unwrap(), [live.clone(), "https://typed.example".into(), stale.clone()]);
        // Another pairing's bearer never travels to this Mac's addresses.
        assert_eq!(trusted_bases(&stale, &auth("other-token")).unwrap(), std::slice::from_ref(&stale));
        drain(&mut live_reqs);
        assert_eq!(serde_json::from_str::<Value>(&fetch_session_transcript(&stale, "other-token", "claude", "s")).unwrap()["error"], "mac_unreachable");
        assert!(live_reqs.try_recv().is_err());
        engine.shutdown();
        assert_eq!(trusted_bases(&stale, &auth("paired-token")).unwrap(), [stale]);
        assert!(trusted_bases("http://example.com", &auth("paired-token")).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interrupted_success_bodies_fail_over_but_oversized_replies_and_mutations_do_not() {
        let (cut, _) = canned("HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{".into()).await;
        let payload = json!({"generated_at": "now", "hits": [], "items": []});
        let (good, mut seen) = canned(http_reply("200 OK", &payload)).await;
        let bases = format!("{cut}\n{good}");
        let parse = |r: String| serde_json::from_str::<Value>(&r).unwrap();
        assert_eq!(parse(fetch_session_transcript(&bases, "read-token", "codex", "s"))["transcript"], payload);
        assert_eq!(parse(fetch_remote_quotas(&bases, "read-token", "ko", "30d"))["quotas"], payload);
        assert_eq!(parse(search_remote_sessions(&bases, "read-token", "q", "", "", "all"))["search"], payload);
        let dest = std::env::temp_dir().join(format!("nocap-retry-{}", rand::random::<u64>()));
        assert_eq!(parse(download_remote_attachment(&bases, "read-token", "file.bin", dest.to_str().unwrap()))["ok"], true);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), payload.to_string());
        std::fs::remove_file(dest).unwrap();
        assert_eq!(drain(&mut seen).len(), 4);

        assert_eq!(parse(refresh_remote_quotas(&bases, "write-token", "", "", ""))["ok"], false);
        let (big, _) = canned(http_reply("200 OK", &json!("x".repeat(MAX_REMOTE_BODY_BYTES)))).await;
        let oversized = parse(fetch_remote_quotas(&format!("{big}\n{good}"), "read-token", "ko", "30d"));
        assert_eq!(oversized["error"], "response_too_large");
        assert!(seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_try_every_path_and_mutations_stop_once_they_may_have_arrived() {
        let quotas = json!({"generated_at": "now"});
        let (good, mut good_reqs) = canned(http_reply("200 OK", &quotas)).await;
        let read = |bases: &[&str]| serde_json::from_str::<Value>(&fetch_remote_quotas(&bases.join("\n"), "read-token", "ko", "30d")).unwrap();
        for status in ["502 Bad Gateway", "503 Unavailable", "504 Timeout", "530 Origin DNS Error"] {
            let (bad, mut bad_reqs) = canned(http_reply(status, &json!({"code": 1033}))).await;
            assert_eq!(read(&[&bad, &good]), json!({"ok": true, "quotas": quotas}), "{status}");
            assert_eq!((drain(&mut bad_reqs).len(), drain(&mut good_reqs).len()), (1, 1));
        }
        let (busy, _) = canned(http_reply("503 Unavailable", &json!({"error": "gateway unavailable"}))).await;
        assert_eq!(read(&[&busy, &refused().await])["error"], "gateway unavailable");
        // A definite answer is final.
        let (denied, _) = canned(http_reply("403 Forbidden", &json!({}))).await;
        assert_eq!(read(&[&denied, &good])["error"], "access denied");
        assert!(good_reqs.try_recv().is_err());

        let file = std::env::temp_dir().join(format!("nocap-failover-test-{}", rand::random::<u64>()));
        std::fs::write(&file, b"payload").unwrap();
        let (accepting, mut posts) = canned(http_reply("200 OK", &json!({"ok": true, "id": "att_1.bin"}))).await;
        let mutate = |first: &str| {
            let bases = format!("{first}\n{accepting}");
            [refresh_remote_quotas(&bases, "write-token", "", "", ""), upload_remote_attachment(&bases, "write-token", file.to_str().unwrap(), "a.bin", "")]
                .map(|r| serde_json::from_str::<Value>(&r).unwrap())
        };
        // Nothing was listening, or Cloudflare had no tunnel to forward to: the second path gets the only copy.
        let (no_tunnel, _) = canned(http_reply("530 Origin DNS Error", &json!({"code": 1033}))).await;
        for first in [refused().await, no_tunnel] {
            assert!(mutate(&first).iter().all(|r| r["ok"] == true));
            assert_eq!(drain(&mut posts).len(), 2);
        }
        // The Mac may have acted, so no other path is tried.
        let (dropping, mut dropped) = canned(String::new()).await;
        let (gateway_error, _) = canned(http_reply("502 Bad Gateway", &json!({}))).await;
        let (unexplained, _) = canned(http_reply("530 Origin DNS Error", &json!({}))).await;
        for (first, error) in [(&dropping, "mac_unreachable"), (&gateway_error, "http_502"), (&unexplained, "http_530")] {
            assert!(mutate(first).iter().all(|r| r["error"] == error), "{error}");
            assert!(posts.try_recv().is_err());
        }
        assert_eq!(drain(&mut dropped).len(), 2);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn rust_1_101_bom_trim_prefix_bool_toggle_and_redacted_debug() {
        // `[u8]::trim_prefix` strips optional UTF-8 BOM on incoming binary WebSocket frames.
        let mut raw = b"\xef\xbb\xbf".to_vec();
        raw.extend_from_slice(br#"{"op":"pong","ts":101}"#);
        assert_eq!(decode_msg(&raw), Some(WsServerMsg::Pong { ts: 101 }));

        // `<[u8]>::split_once` strips MIME parameters before kind inference.
        assert_eq!(infer_attachment_kind("image/png; charset=binary", "blob"), "image");
        assert_eq!(infer_attachment_kind("application/octet-stream; q=1", "clip.mp4"), "video");

        // `bool::toggle` in power/network transitions + `DebugStruct::field_with` credential redaction.
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.set_background(true);
        assert!(engine.shared.power_mode().background);
        engine.set_background(false);
        assert!(!engine.shared.power_mode().background);

        let route = Route::new("http://127.0.0.1:4748", "ncp_secret.private-token").unwrap();
        let route_dbg = format!("{route:?}");
        let target_dbg = format!("{:?}", route.target());
        assert!(route_dbg.contains("auth: <redacted>") && !route_dbg.contains("private-token"));
        assert!(target_dbg.contains("auth: <redacted>") && !target_dbg.contains("private-token"));
        assert!(format!("{engine:?}").contains("state_version: 0"));
    }
}
