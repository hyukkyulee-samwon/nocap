use std::{
    future::{Future, pending},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use chat_protocol::{PROTOCOL_VERSION, SubscribeTarget, WsClientMsg, WsServerMsg};
use futures_util::{FutureExt, SinkExt, StreamExt};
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
    tungstenite::{
        Error as WsError, Message,
        client::IntoClientRequest,
        error::TlsError as WsTlsError,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};
use url::{Host, Url};

use crate::{
    reconnect::{BackoffPolicy, DisconnectReason, should_retry},
    state::{ConnectionStatus, MobileStateStore, RemoteBootstrap},
};

#[derive(Debug, PartialEq, Eq)]
pub struct NormalizedEndpoints {
    pub http_base: String,
    pub ws_url: String,
}

pub fn validate_endpoint_url(endpoint: &str) -> Result<NormalizedEndpoints, String> {
    let mut url = Url::parse(endpoint.trim()).map_err(|_| "Invalid endpoint URL")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Endpoint cannot include user information, a query, or a fragment".into());
    }
    let host = url.host().ok_or("Endpoint requires a host")?;
    let ws_scheme = match url.scheme() {
        "https" => "wss",
        "http" => {
            let local = match host {
                Host::Domain(name) => name == "localhost",
                Host::Ipv6(ip) => ip.is_loopback(),
                Host::Ipv4(ip) => {
                    let [first, second, ..] = ip.octets();
                    ip.is_loopback()
                        || ip == Ipv4Addr::new(10, 0, 2, 2)
                        || (first == 100 && (64..128).contains(&second))
                }
            };
            if !local {
                return Err(
                    "Cleartext HTTP requires loopback, the emulator host, or a Tailscale address"
                        .into(),
                );
            }
            "ws"
        }
        _ => return Err("Endpoint requires HTTP or HTTPS".into()),
    };
    let http_base = url.as_str().trim_end_matches('/').to_string();
    url.set_scheme(ws_scheme)
        .map_err(|_| "Invalid WebSocket endpoint")?;
    let ws_url = format!("{}/ws/chat", url.as_str().trim_end_matches('/'));
    Ok(NormalizedEndpoints { http_base, ws_url })
}

type OnChange = Arc<dyn Fn(u64) + Send + Sync>;
// Why a bootstrap poll brought nothing back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollError {
    // The Mac no longer accepts this device's token.
    Unauthorized,
    Unavailable,
}

type Polled = Result<RemoteBootstrap, PollError>;
type BootstrapFetch = Pin<Box<dyn Future<Output = Polled> + Send>>;
type BootstrapSource = dyn Fn() -> BootstrapFetch + Send + Sync;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
// How long one frame may take to leave. A healthy socket writes at once, so a longer
// wait means the radio is wedged and the socket is better replaced.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
// While a chat is running or the index just changed, leave room for the HTTP round
// trip within the five-second permission sync window.
const BOOTSTRAP_INTERVAL: Duration = Duration::from_secs(4);
// With nothing running and nothing new, the radio gets to rest between polls.
const BOOTSTRAP_IDLE_INTERVAL: Duration = Duration::from_secs(15);
// How long a socket gets to answer the ping sent when the network changes. Slow 5G
// and VPN links routinely need a few seconds right after the app is resumed.
const WAKE_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const DOH_URL: &str = "https://cloudflare-dns.com/dns-query";
const DOH_TIMEOUT: Duration = Duration::from_secs(6);
// A quick tunnel answering this many upgrades in a row with 404 has been rotated away.
const GONE_ANSWERS: u32 = 2;
// A brand-new tunnel can be missing from DNS for a moment, so its absence only counts
// once this many dials in a row have failed.
const GONE_DIALS: u32 = 3;
// The gateway drops the socket on a frame above 64 KiB.
const MAX_COMMAND_BYTES: usize = 61_440;
const COMMAND_TOO_LARGE: &str = "That message is too large to send. Shorten it and try again.";
// Each rejection is an error code for the app to word, paired with the text returned to the caller.
const INVALID_COMMAND: (&str, &str) = ("invalid_command", "Invalid WebSocket command");
const DEVICE_OFFLINE: (&str, &str) = ("device_offline", "Device is offline");
const QUEUE_FULL: (&str, &str) = ("command_queue_full", "Command queue is full");

// `rustls` is only a transitive dependency, so its error type is named through
// tungstenite's wrapper for it and its variant through the derived `Debug` name.
fn rustls_error<E: std::error::Error + 'static>(
    _wrapper: fn(E) -> WsTlsError,
    error: &std::io::Error,
) -> Option<&E> {
    error.get_ref()?.downcast_ref()
}

fn certificate_rejected(error: &std::io::Error) -> bool {
    rustls_error(WsTlsError::Rustls, error)
        .is_some_and(|tls| format!("{tls:?}").starts_with("InvalidCertificate"))
}

fn http_certificate_rejected(error: &reqwest::Error) -> bool {
    let mut cause = std::error::Error::source(error);
    while let Some(err) = cause {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(certificate_rejected)
        {
            return true;
        }
        cause = err.source();
    }
    false
}

fn classify_error(error: WsError) -> DisconnectReason {
    match error {
        WsError::Http(response) if matches!(response.status().as_u16(), 401 | 403) => {
            DisconnectReason::AuthRevoked
        }
        // tokio-rustls reports every handshake failure as an InvalidData io::Error.
        // Only a rejected certificate is final; a captive portal answering in
        // plaintext fails the same way and clears up once the network does.
        WsError::Io(ref e) if certificate_rejected(e) => DisconnectReason::TlsError,
        WsError::Tls(_) => DisconnectReason::TlsError,
        WsError::AlreadyClosed | WsError::ConnectionClosed => DisconnectReason::ServerClose,
        _ => DisconnectReason::TransientNetwork,
    }
}

// Nearly every frame is a `Msg`, so boxing it would add an allocation per streamed delta.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
enum Frame {
    Msg(WsServerMsg),
    // An event this build cannot read leaves a hole in its thread's sequence.
    UnreadableEvent(String),
    Skip,
}

fn decode(frame: Option<Result<Message, WsError>>) -> Result<Frame, DisconnectReason> {
    let frame = frame
        .ok_or(DisconnectReason::ServerClose)?
        .map_err(classify_error)?;
    let data = match &frame {
        Message::Text(text) => text.as_bytes(),
        Message::Binary(bytes) => bytes.as_ref(),
        Message::Close(Some(close)) if matches!(u16::from(close.code), 4401 | 4403) => {
            return Err(DisconnectReason::AuthRevoked);
        }
        Message::Close(_) => return Err(DisconnectReason::ServerClose),
        _ => return Ok(Frame::Skip),
    };
    let Ok(mut msg) = serde_json::from_slice(data) else {
        return unreadable(data);
    };
    match &mut msg {
        WsServerMsg::Hello { v, .. } if *v != PROTOCOL_VERSION => {
            return Err(DisconnectReason::UpdateRequired);
        }
        WsServerMsg::Error { code, .. }
            if matches!(code.as_str(), "auth_revoked" | "unauthorized") =>
        {
            return Err(DisconnectReason::AuthRevoked);
        }
        // Prefer the explicit ID on newer gateways, even when the shared protocol
        // type doesn't expose it yet. Older gateways put the ID in `message`.
        WsServerMsg::Error { code, message, .. } if code == "thread_not_found" => {
            let raw: Value = serde_json::from_slice(data).unwrap_or_default();
            if let Some(id) = raw["thread_id"].as_str() {
                *message = id.into();
            }
        }
        _ => {}
    }
    Ok(Frame::Msg(msg))
}

// A newer Mac may send frames this build does not know. Dropping the socket over one
// would replay it on every reconnect, so only the Hello decides compatibility.
fn unreadable(data: &[u8]) -> Result<Frame, DisconnectReason> {
    let raw: Value = serde_json::from_slice(data).unwrap_or_default();
    match raw["op"].as_str() {
        Some("hello") => Err(DisconnectReason::UpdateRequired),
        Some("event") => Ok(raw["event"]["thread_id"]
            .as_str()
            .map_or(Frame::Skip, |id| Frame::UnreadableEvent(id.into()))),
        _ => Ok(Frame::Skip),
    }
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// Android's monotonic clock stops in Doze while the wall clock keeps going, so a gap
// here means the device slept through the timers that would have noticed a dead socket.
fn slept_through(last_seen: SystemTime, now: SystemTime) -> bool {
    now.duration_since(last_seen)
        .is_ok_and(|gap| gap > IDLE_TIMEOUT)
}

fn poll_rest(changed: bool, busy: bool) -> Duration {
    if changed || busy {
        BOOTSTRAP_INTERVAL
    } else {
        BOOTSTRAP_IDLE_INTERVAL
    }
}

fn http_client(
    limit: Duration,
    pin: Option<(&str, SocketAddr)>,
) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(limit);
    if let Some((host, addr)) = pin {
        builder = builder.resolve(host, addr);
    }
    builder.build()
}

fn bearer_header(bearer_token: &str) -> Result<HeaderValue, String> {
    if bearer_token.is_empty() || !bearer_token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid device authorization".into());
    }
    let mut auth = HeaderValue::from_str(&format!("Bearer {bearer_token}"))
        .map_err(|_| "Invalid device authorization")?;
    auth.set_sensitive(true);
    Ok(auth)
}

/// A Cloudflare quick tunnel: the one kind of address that can vanish for good, and
/// the one whose name is also looked up over DoH when the local resolver fails.
#[derive(Debug, Clone)]
struct Tunnel {
    host: String,
    port: u16,
    doh_url: String,
}

impl Tunnel {
    fn of(http_base: &str) -> Option<Self> {
        let url = Url::parse(http_base).ok()?;
        if url.scheme() != "https" {
            return None;
        }
        let host = url.host_str()?;
        host.ends_with(".trycloudflare.com").then(|| Self {
            host: host.to_owned(),
            port: url.port_or_known_default().unwrap_or(443),
            doh_url: DOH_URL.into(),
        })
    }

    fn pinned(&self, ip: Ipv4Addr) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(ip), self.port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DohOutcome {
    Resolved(Ipv4Addr),
    // The name does not exist anywhere, as opposed to a stale answer from a local resolver.
    NxDomain,
    Error,
}

fn read_doh(body: &Value) -> DohOutcome {
    match body["Status"].as_u64() {
        Some(3) => DohOutcome::NxDomain,
        Some(0) => body["Answer"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["type"].as_u64() == Some(1))
            .find_map(|entry| entry["data"].as_str()?.parse().ok())
            .map_or(DohOutcome::Error, DohOutcome::Resolved),
        _ => DohOutcome::Error,
    }
}

async fn resolve_trycloudflare_doh(client: &reqwest::Client, tunnel: &Tunnel) -> DohOutcome {
    let answer = async {
        let mut url = Url::parse(&tunnel.doh_url).ok()?;
        url.query_pairs_mut()
            .append_pair("name", &tunnel.host)
            .append_pair("type", "A");
        let request = client.get(url).header("accept", "application/dns-json");
        let response = timeout(DOH_TIMEOUT, request.send()).await.ok()?.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json::<Value>().await.ok()
    };
    answer.await.as_ref().map_or(DohOutcome::Error, read_doh)
}

/// Authorized GETs to the Mac. When the local resolver cannot find a quick tunnel that
/// DoH can, requests go to the DoH address instead, with TLS still verifying the name.
struct Http {
    plain: reqwest::Client,
    pinned: Mutex<Option<reqwest::Client>>,
    tunnel: Option<Tunnel>,
}

impl Http {
    fn new(tunnel: Option<Tunnel>) -> reqwest::Result<Self> {
        Ok(Self {
            plain: http_client(HANDSHAKE_TIMEOUT, None)?,
            pinned: Mutex::default(),
            tunnel,
        })
    }

    fn pin(&self) -> MutexGuard<'_, Option<reqwest::Client>> {
        self.pinned.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn get(&self, url: &str, auth: &HeaderValue) -> reqwest::Result<reqwest::Response> {
        let get = |client: &reqwest::Client| client.get(url).header(AUTHORIZATION, auth).send();
        let pinned = self.pin().clone();
        let failed = match get(pinned.as_ref().unwrap_or(&self.plain)).await {
            Ok(response) => return Ok(response),
            Err(failed) => failed,
        };
        if pinned.is_some() {
            // The address may have moved, so the next request starts from the resolver again.
            *self.pin() = None;
            return Err(failed);
        }
        if http_certificate_rejected(&failed) {
            return Err(failed);
        }
        let Some(tunnel) = &self.tunnel else {
            return Err(failed);
        };
        let DohOutcome::Resolved(ip) = resolve_trycloudflare_doh(&self.plain, tunnel).await else {
            return Err(failed);
        };
        let pin = Some((tunnel.host.as_str(), tunnel.pinned(ip)));
        let Ok(client) = http_client(HANDSHAKE_TIMEOUT, pin) else {
            return Err(failed);
        };
        let response = get(&client).await?;
        *self.pin() = Some(client);
        Ok(response)
    }
}

fn remote_bootstrap(
    http_base: &str,
    auth: HeaderValue,
    tunnel: Option<Tunnel>,
) -> reqwest::Result<Box<BootstrapSource>> {
    let http = Arc::new(Http::new(tunnel)?);
    let url = format!("{http_base}/api/remote/bootstrap");
    Ok(Box::new(move || {
        let (http, url, auth) = (http.clone(), url.clone(), auth.clone());
        Box::pin(async move {
            let response = http.get(&url, &auth).await;
            let response = response.map_err(|_| PollError::Unavailable)?;
            match response.status().as_u16() {
                401 | 403 => Err(PollError::Unauthorized),
                200..300 => response.json().await.map_err(|_| PollError::Unavailable),
                _ => Err(PollError::Unavailable),
            }
        })
    }))
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

// Dialing a pinned address skips the resolver only: the request still names the
// tunnel, so SNI and certificate verification are the same as for a plain dial.
async fn dial(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    pinned: Option<SocketAddr>,
) -> Result<Socket, Box<WsError>> {
    let dialed = match pinned {
        Some(addr) => match TcpStream::connect(addr).await {
            Ok(stream) => client_async_tls(request, stream).await,
            Err(error) => Err(WsError::Io(error)),
        },
        None => connect_async(request).await,
    };
    dialed.map(|(socket, _)| socket).map_err(Box::new)
}

/// Where a connection goes and how it signs in.
struct Route {
    urls: NormalizedEndpoints,
    auth: HeaderValue,
    tunnel: Option<Tunnel>,
}

/// What has gone wrong since the Mac last greeted this device.
#[derive(Debug, Default)]
struct Outage {
    dials: u32,
    // Upgrades in a row that the tunnel's edge answered with 404.
    gone: u32,
    // The last dial reached something that spoke HTTP, so DNS is not the problem.
    answered: bool,
    // The address DoH gave for the tunnel, used for the next dial.
    pin: Option<Ipv4Addr>,
}

impl Outage {
    fn dial_failed(&mut self, error: &WsError) {
        let status = match error {
            WsError::Http(response) => Some(response.status().as_u16()),
            _ => None,
        };
        self.answered = status.is_some();
        self.gone = match status {
            Some(404) => self.gone.saturating_add(1),
            _ => 0,
        };
    }
}

// Resolves with the running fetch and stays pending while there is none.
async fn in_flight(fetch: &mut Option<BootstrapFetch>) -> Polled {
    match fetch {
        Some(running) => {
            let polled = running.await;
            *fetch = None;
            polled
        }
        None => pending().await,
    }
}

#[derive(Default)]
struct Control {
    task: Option<JoinHandle<()>>,
    cancel: Option<oneshot::Sender<()>>,
    outbound: Option<mpsc::Sender<WsClientMsg>>,
    selection: Option<watch::Sender<()>>,
}

struct Shared {
    generation: AtomicU64,
    control: Mutex<Control>,
    state: MobileStateStore,
    on_change: OnChange,
    // Set with every wake and cleared once the connection task has acted on it.
    reset_backoff: AtomicBool,
    wake_reconnect: Notify,
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Both the generation test and the mutation run under the same gate as connect/disconnect.
    fn current<T>(
        &self,
        generation: u64,
        f: impl FnOnce(&mut Control) -> T,
    ) -> Result<T, DisconnectReason> {
        let mut control = self.control();
        if self.generation.load(Ordering::Relaxed) != generation {
            return Err(DisconnectReason::ManualDisconnect);
        }
        let before = self.state.version();
        let result = f(&mut control);
        let version = self.state.version();
        drop(control);
        if version != before {
            (self.on_change)(version);
        }
        Ok(result)
    }

    fn cancel(&self, control: &mut Control) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        control.cancel.take(); // Dropping the sender wakes the generation's outer select.
        control.outbound = None;
        control.selection = None;
        generation
    }

    fn update(&self, f: impl FnOnce(&MobileStateStore)) {
        let before = self.state.version();
        f(&self.state);
        let version = self.state.version();
        if version != before {
            (self.on_change)(version);
        }
    }

    fn take_wake(&self, policy: &mut BackoffPolicy) -> bool {
        let woken = self.reset_backoff.swap(false, Ordering::AcqRel);
        if woken {
            policy.reset();
        }
        woken
    }

    async fn backoff(&self, delay_ms: u64, policy: &mut BackoffPolicy) {
        tokio::select! {
            _ = sleep(Duration::from_millis(delay_ms)) => {}
            _ = self.wake_reconnect.notified() => {}
        }
        self.take_wake(policy);
    }

    async fn send_within(
        &self,
        socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        msg: WsClientMsg,
        limit: Duration,
    ) -> Result<(), DisconnectReason> {
        let json = serde_json::to_string(&msg).map_err(|_| DisconnectReason::ServerClose)?;
        tokio::select! {
            // A write that completes at once wins, leaving the wake for the probe.
            biased;
            sent = timeout(limit, socket.send(Message::Text(json.into()))) => sent
                .map_err(|_| DisconnectReason::TransientNetwork)?
                .map_err(classify_error),
            // A write still blocked when the network changes is stuck on the old route.
            // The wake flag stays set, so the redial that follows is immediate.
            _ = self.wake_reconnect.notified() => Err(DisconnectReason::TransientNetwork),
        }
    }

    async fn send(
        &self,
        socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        msg: WsClientMsg,
    ) -> Result<(), DisconnectReason> {
        self.send_within(socket, msg, WRITE_TIMEOUT).await
    }

    async fn subscribe(
        &self,
        socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        targets: Vec<SubscribeTarget>,
    ) -> Result<(), DisconnectReason> {
        if !targets.is_empty() {
            self.send(socket, WsClientMsg::Subscribe { targets })
                .await?;
        }
        Ok(())
    }

    async fn session(
        &self,
        generation: u64,
        route: &Route,
        policy: &mut BackoffPolicy,
        outage: &mut Outage,
        bootstrap: &BootstrapSource,
    ) -> Result<(), DisconnectReason> {
        let ws_url = route.urls.ws_url.as_str();
        let mut request = ws_url.into_client_request().map_err(classify_error)?;
        let auth = route.auth.clone();
        request.headers_mut().insert(AUTHORIZATION, auth);
        let pinned = outage
            .pin
            .zip(route.tunnel.as_ref())
            .map(|(ip, tunnel)| tunnel.pinned(ip));
        outage.dials = outage.dials.saturating_add(1);
        outage.answered = false;
        let socket = loop {
            tokio::select! {
                dialed = timeout(HANDSHAKE_TIMEOUT, dial(request.clone(), pinned)) => match dialed {
                    Ok(Ok(socket)) => break socket,
                    Ok(Err(error)) => {
                        outage.dial_failed(&error);
                        return Err(classify_error(*error));
                    }
                    Err(_) => {
                        outage.gone = 0;
                        return Err(DisconnectReason::TransientNetwork);
                    }
                },
                // This dial may be routed over the network that just went away, so start
                // it over rather than wait out its timeout.
                _ = self.wake_reconnect.notified() => {
                    self.take_wake(policy);
                }
            }
        };
        outage.answered = true;
        outage.gone = 0;
        self.exchange(generation, socket, policy, outage, bootstrap)
            .await
    }

    // Decides what a failed dial to a quick tunnel means: a tunnel that is gone for
    // good, one the local resolver merely cannot find yet, or an ordinary outage.
    // Returns whether DoH supplied a fresh address worth dialing at once.
    async fn diagnose(
        &self,
        tunnel: &Tunnel,
        doh: &reqwest::Client,
        outage: &mut Outage,
        reason: &mut DisconnectReason,
    ) -> bool {
        if outage.gone >= GONE_ANSWERS {
            *reason = DisconnectReason::EndpointGone;
            return false;
        }
        if outage.answered {
            return false;
        }
        let tried = outage.pin.take();
        let outcome = tokio::select! {
            outcome = resolve_trycloudflare_doh(doh, tunnel) => outcome,
            // The lookup may be stuck on the network that just went away.
            _ = self.wake_reconnect.notified() => DohOutcome::Error,
        };
        match outcome {
            // An address that just failed is not pinned twice in a row, so the
            // resolver gets its turn again.
            DohOutcome::Resolved(ip) if tried != Some(ip) => {
                outage.pin = Some(ip);
                return true;
            }
            DohOutcome::NxDomain if outage.dials >= GONE_DIALS => {
                *reason = DisconnectReason::EndpointGone;
            }
            _ => {}
        }
        false
    }

    async fn follow_selection(
        &self,
        generation: u64,
        socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        subscribed: &mut Option<String>,
    ) -> Result<(), DisconnectReason> {
        let targets = self.current(generation, |_| self.state.subscriptions_for_reconnect())?;
        let next = targets.first().map(|t| t.thread_id.clone());
        if next != *subscribed {
            if let Some(id) = subscribed.take() {
                let thread_ids = vec![id];
                self.send(socket, WsClientMsg::Unsubscribe { thread_ids })
                    .await?;
            }
            *subscribed = next;
            self.subscribe(socket, targets).await?;
        }
        Ok(())
    }

    async fn exchange(
        &self,
        generation: u64,
        mut socket: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        policy: &mut BackoffPolicy,
        outage: &mut Outage,
        bootstrap: &BootstrapSource,
    ) -> Result<(), DisconnectReason> {
        // A wake that lands here stays pending and probes the socket once it is greeted.
        let hello = timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match decode(socket.next().await)? {
                    Frame::Msg(msg @ WsServerMsg::Hello { .. }) => return Ok(msg),
                    Frame::Msg(_) => return Err(DisconnectReason::ServerClose),
                    Frame::UnreadableEvent(_) | Frame::Skip => continue,
                }
            }
        })
        .await
        .map_err(|_| DisconnectReason::TransientNetwork)??;
        let (out, mut commands) = mpsc::channel(128);
        let (selection, mut selected) = watch::channel(());
        let targets = self.current(generation, |control| {
            control.outbound = Some(out);
            control.selection = Some(selection);
            self.state.apply_server_msg(hello);
            self.state.subscriptions_for_reconnect()
        })?;
        policy.reset();
        *outage = Outage::default();
        let mut subscribed = targets.first().map(|t| t.thread_id.clone());
        self.subscribe(&mut socket, targets).await?;
        let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // The socket streams only the subscribed thread. The bootstrap poll refreshes
        // device permissions along with the thread index, cook order and recent sessions.
        // The first poll follows the greeting at once.
        let mut next_poll = Instant::now();
        // A command was acknowledged while a fetch that may predate it was in flight.
        let mut repoll = false;
        let mut fetch: Option<BootstrapFetch> = None;
        let mut idle_deadline = Instant::now() + IDLE_TIMEOUT;
        // The ping awaiting its pong after a network change, and when to give up on it.
        let mut probe: Option<(u64, Instant)> = None;
        let mut last_seen = SystemTime::now();
        loop {
            // Every arm below fires well within the idle timeout while the device is awake.
            let now = SystemTime::now();
            if slept_through(last_seen, now) {
                // The Mac gave up on this socket long ago. Redial without a backoff.
                self.reset_backoff.store(true, Ordering::Release);
                return Err(DisconnectReason::TransientNetwork);
            }
            last_seen = now;
            let deadline = probe.map_or(idle_deadline, |(_, by)| by.min(idle_deadline));
            tokio::select! {
                frame = socket.next() => {
                    let frame = decode(frame)?;
                    idle_deadline = Instant::now() + IDLE_TIMEOUT;
                    match frame {
                        // Frames buffered before the network changed prove nothing; only
                        // the probe's own pong shows that this socket still works.
                        Frame::Msg(WsServerMsg::Pong { ts }) => {
                            if probe.is_some_and(|(sent, _)| sent == ts) {
                                probe = None;
                                self.reset_backoff.store(false, Ordering::Release);
                            }
                        }
                        Frame::Msg(msg) => {
                            // Both of these can drop the selected thread from the store.
                            let deselects = match &msg {
                                WsServerMsg::Hello { .. } => true,
                                WsServerMsg::Error { code, .. } => code == "thread_not_found",
                                _ => false,
                            };
                            // An accepted command changes the index, so look right away.
                            if matches!(msg, WsServerMsg::CommandAck { .. }) {
                                next_poll = Instant::now();
                                repoll = fetch.is_some();
                            }
                            let targets = self.current(generation, |_| self.state.apply_server_msg(msg))?;
                            self.subscribe(&mut socket, targets).await?;
                            if deselects {
                                self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                            }
                        }
                        Frame::UnreadableEvent(id) => {
                            let targets = self.current(generation, |_| self.state.resync_thread(&id))?;
                            self.subscribe(&mut socket, targets).await?;
                        }
                        Frame::Skip => {}
                    }
                }
                cmd = commands.recv() => {
                    self.send(&mut socket, cmd.ok_or(DisconnectReason::ManualDisconnect)?).await?;
                }
                changed = selected.changed() => {
                    changed.map_err(|_| DisconnectReason::ManualDisconnect)?;
                    self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                }
                _ = ping.tick() => {
                    self.send(&mut socket, WsClientMsg::Ping { ts: unix_millis() }).await?;
                }
                _ = sleep_until(next_poll), if fetch.is_none() => {
                    fetch = Some(bootstrap());
                    repoll = false;
                }
                polled = in_flight(&mut fetch) => {
                    let changed = match polled {
                        Ok(bootstrap) => {
                            let changed = self.current(generation, |_| self.state.apply_bootstrap(bootstrap))?;
                            // The index may have dropped the selected thread.
                            self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                            changed
                        }
                        // The socket would go on streaming to a device the Mac has unpaired.
                        Err(PollError::Unauthorized) => return Err(DisconnectReason::AuthRevoked),
                        Err(PollError::Unavailable) => false,
                    };
                    // A slow link gets a full interval of rest after each answer.
                    let rest = if repoll { Duration::ZERO } else { poll_rest(changed, self.state.busy()) };
                    next_poll = Instant::now() + rest;
                }
                _ = self.wake_reconnect.notified() => {
                    if probe.is_none() {
                        let ts = unix_millis();
                        self.send_within(&mut socket, WsClientMsg::Ping { ts }, WAKE_PROBE_TIMEOUT).await?;
                        probe = Some((ts, Instant::now() + WAKE_PROBE_TIMEOUT));
                    }
                }
                _ = sleep_until(deadline) => return Err(DisconnectReason::TransientNetwork),
            }
        }
    }

    async fn reconnect(&self, generation: u64, route: Route) {
        // A wake from before this connection began has nothing left to interrupt.
        self.reset_backoff.store(false, Ordering::Release);
        let _ = self.wake_reconnect.notified().now_or_never();
        let bootstrap = remote_bootstrap(
            &route.urls.http_base,
            route.auth.clone(),
            route.tunnel.clone(),
        );
        let (Ok(bootstrap), Ok(doh)) = (bootstrap, http_client(DOH_TIMEOUT, None)) else {
            let _ = self.current(generation, |_| {
                self.state.set_connection(ConnectionStatus::Error {
                    message: "Could not initialize secure HTTP".into(),
                });
            });
            return;
        };
        let mut policy = BackoffPolicy::default();
        let mut outage = Outage::default();
        loop {
            let Err(mut reason) = self
                .session(generation, &route, &mut policy, &mut outage, &*bootstrap)
                .await
            else {
                return;
            };
            // Only a dial that never reached the greeting says anything about the address.
            let repinned = match &route.tunnel {
                Some(tunnel) if should_retry(reason) && outage.dials > 0 => {
                    self.diagnose(tunnel, &doh, &mut outage, &mut reason).await
                }
                _ => false,
            };
            // A network change that this socket did not survive redials at once.
            let woken = self.take_wake(&mut policy);
            let delay = should_retry(reason).then(|| {
                let backoff_ms = policy.next_delay_ms();
                if woken || repinned { 0 } else { backoff_ms }
            });
            let status = match delay {
                Some(retry_in_ms) => ConnectionStatus::Reconnecting {
                    attempt: policy.attempt(),
                    retry_in_ms,
                },
                None => reason.terminal_status(),
            };
            if self
                .current(generation, |control| {
                    control.outbound = None;
                    control.selection = None;
                    self.state.set_connection(status);
                })
                .is_err()
            {
                return;
            }
            let Some(ms) = delay else { return };
            self.backoff(ms, &mut policy).await;
        }
    }
}

pub struct MobileCoreEngine {
    runtime: Mutex<Option<Runtime>>,
    shared: Arc<Shared>,
}

impl MobileCoreEngine {
    pub fn new(on_change: OnChange) -> Result<Self, String> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| "Could not start mobile networking runtime")?;
        Ok(Self {
            runtime: Mutex::new(Some(runtime)),
            shared: Arc::new(Shared {
                generation: AtomicU64::new(0),
                control: Mutex::default(),
                state: MobileStateStore::default(),
                on_change,
                reset_backoff: AtomicBool::new(false),
                wake_reconnect: Notify::new(),
            }),
        })
    }

    pub fn connect(&self, endpoint: &str, bearer_token: &str) -> Result<(), String> {
        let runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let rt = runtime.as_ref().ok_or("Mobile core has shut down")?;
        let mut control = self.shared.control();
        let generation = self.shared.cancel(&mut control);
        let connection = validate_endpoint_url(endpoint).and_then(|urls| {
            let auth = bearer_header(bearer_token)?;
            let tunnel = Tunnel::of(&urls.http_base);
            Ok(Route { urls, auth, tunnel })
        });
        let result = match connection {
            Ok(route) => {
                let endpoint = route.urls.http_base.clone();
                self.shared.state.begin_connection(endpoint);
                let shared = self.shared.clone();
                let previous = control.task.take();
                let (cancel, cancelled) = oneshot::channel();
                control.cancel = Some(cancel);
                control.task = Some(rt.spawn(async move {
                    // Joining the predecessor also fences its socket writes across rapid replacements.
                    if let Some(previous) = previous {
                        let _ = previous.await;
                    }
                    tokio::select! {
                        biased;
                        _ = cancelled => {}
                        _ = shared.reconnect(generation, route) => {}
                    }
                }));
                Ok(())
            }
            Err(message) => {
                self.shared.state.set_connection(ConnectionStatus::Error {
                    message: message.clone(),
                });
                Err(message)
            }
        };
        let version = self.shared.state.version();
        drop(control);
        drop(runtime);
        (self.shared.on_change)(version);
        result
    }

    pub fn disconnect(&self) {
        let mut control = self.shared.control();
        self.shared.cancel(&mut control);
        let before = self.shared.state.version();
        self.shared
            .state
            .set_connection(ConnectionStatus::Disconnected);
        let version = self.shared.state.version();
        drop(control);
        if version != before {
            (self.shared.on_change)(version);
        }
    }

    /// Call when the device's network changes or the app returns to the foreground.
    /// A pending retry starts now from the shortest backoff, and a live socket has
    /// to answer a ping within `WAKE_PROBE_TIMEOUT` or is replaced.
    pub fn network_changed(&self) {
        self.shared.reset_backoff.store(true, Ordering::Release);
        self.shared.wake_reconnect.notify_one();
    }

    pub fn dismiss_error(&self) {
        self.shared.update(MobileStateStore::dismiss_error);
    }

    pub fn send_command_json(&self, json: &str) -> Result<(), String> {
        if json.len() > MAX_COMMAND_BYTES {
            self.shared
                .update(|state| state.report_error(COMMAND_TOO_LARGE));
            return Err(COMMAND_TOO_LARGE.into());
        }
        let queued = match serde_json::from_str(json) {
            Ok(cmd) => match &self.shared.control().outbound {
                Some(outbound) => outbound.try_send(cmd).map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => QUEUE_FULL,
                    mpsc::error::TrySendError::Closed(_) => DEVICE_OFFLINE,
                }),
                None => Err(DEVICE_OFFLINE),
            },
            Err(_) => Err(INVALID_COMMAND),
        };
        // The caller only learns that the command failed. The UI state says why.
        queued.map_err(|(code, message)| {
            self.shared.update(|state| state.report_error(code));
            message.into()
        })
    }

    pub fn select_thread(&self, thread_id: &str) {
        let control = self.shared.control();
        let before = self.shared.state.version();
        self.shared
            .state
            .select_thread((!thread_id.is_empty()).then(|| thread_id.into()));
        let version = self.shared.state.version();
        if version != before {
            if let Some(selection) = &control.selection {
                selection.send_replace(());
            }
            drop(control);
            (self.shared.on_change)(version);
        }
    }

    pub fn drain_snapshot_json(&self) -> String {
        self.shared.state.drain_snapshot_json()
    }

    pub fn pair_device(endpoint: &str, invite_code: &str, device_name: &str) -> String {
        pair_device(endpoint, invite_code, device_name)
    }

    pub fn fetch_session_transcript(
        endpoint: &str,
        bearer_token: &str,
        provider: &str,
        session_id: &str,
    ) -> String {
        fetch_session_transcript(endpoint, bearer_token, provider, session_id)
    }

    pub fn shutdown(&self) {
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(rt) = runtime {
            self.disconnect();
            rt.shutdown_background();
        }
    }
}

impl Drop for MobileCoreEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Deserialize, Serialize)]
struct PairResponse {
    device_id: String,
    bearer_token: String,
    allow_write: bool,
    allow_approvals: bool,
}

const PAIR_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(6);
const PAIR_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(1_000),
    Duration::from_millis(1_500),
    Duration::from_millis(2_000),
    Duration::from_millis(2_000),
    Duration::from_millis(2_500),
];

fn is_retryable_pair_status(status: reqwest::StatusCode) -> bool {
    let code = status.as_u16();
    matches!(code, 502..=504 | 520..=530)
}

// An absent result means the request can be replayed with its original nonce.
async fn read_pair_response(response: reqwest::Response) -> Result<Option<PairResponse>, String> {
    let status = response.status();
    if status.is_success() {
        let Ok(bytes) = response.bytes().await else {
            return Ok(None);
        };
        return match serde_json::from_slice(&bytes) {
            Ok(credentials) => Ok(Some(credentials)),
            Err(e) if e.is_eof() => Ok(None),
            Err(_) => Err("Invalid pairing response".into()),
        };
    }
    if is_retryable_pair_status(status) {
        return Ok(None);
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("Too many pairing attempts. Wait a minute and try again.".into());
    }
    if status == reqwest::StatusCode::BAD_REQUEST {
        let detail = response.text().await.unwrap_or_default();
        if detail.contains("device_name") || detail.contains("device name") {
            return Err("Invalid device name. Choose another name and try again.".into());
        }
    }
    Err(if status.is_client_error() {
        "pairing_rejected"
    } else {
        "mac_unreachable"
    }
    .into())
}

async fn pair_with_retries(
    endpoint: &str,
    invite_code: &str,
    device_name: &str,
    retry_delays: &[Duration],
) -> Result<PairResponse, String> {
    let urls = validate_endpoint_url(endpoint)?;
    let default_client =
        http_client(PAIR_ATTEMPT_TIMEOUT, None).map_err(|_| "Could not initialize secure HTTP")?;
    let mut active_client = default_client.clone();
    let tunnel = Tunnel::of(&urls.http_base);
    let mut doh_pinned = false;
    let pair_url = format!("{}/api/remote/pair", urls.http_base);
    let nonce = format!("{:032x}", rand::random::<u128>());
    let body = json!({ "code": invite_code, "device_name": device_name, "client_nonce": nonce });
    let total_attempts = retry_delays.len() + 1;
    for attempt in 0..total_attempts {
        match active_client.post(&pair_url).json(&body).send().await {
            Ok(response) => {
                if let Some(credentials) = read_pair_response(response).await? {
                    return Ok(credentials);
                }
            }
            Err(error) if http_certificate_rejected(&error) => {
                return Err("tls_verification_failed".into());
            }
            Err(_) => {
                // If mobile / VPN DNS cached a 60s NXDOMAIN for a brand-new quick tunnel,
                // bypass stale local DNS via Cloudflare DoH while preserving full TLS verification.
                if !doh_pinned
                    && let Some(tunnel) = &tunnel
                    && let DohOutcome::Resolved(ip) =
                        resolve_trycloudflare_doh(&default_client, tunnel).await
                    && let Ok(pinned) = http_client(
                        PAIR_ATTEMPT_TIMEOUT,
                        Some((&tunnel.host, tunnel.pinned(ip))),
                    )
                {
                    active_client = pinned;
                    doh_pinned = true;
                }
            }
        }
        if let Some(delay) = retry_delays.get(attempt) {
            sleep(*delay).await;
        }
    }
    Err("Could not reach pairing endpoint".into())
}

async fn pair(
    endpoint: &str,
    invite_code: &str,
    device_name: &str,
) -> Result<PairResponse, String> {
    pair_with_retries(endpoint, invite_code, device_name, &PAIR_RETRY_DELAYS).await
}

// Runs one request to completion for a JNI call, which may arrive on any thread.
fn run_blocking<T: Send>(
    request: impl Future<Output = Result<T, String>> + Send,
) -> Result<T, String> {
    let run = || {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Could not start networking runtime".to_string())?
            .block_on(request)
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| scope.spawn(run).join())
            .unwrap_or_else(|_| Err("Request failed".into()))
    } else {
        run()
    }
}

pub fn pair_device(endpoint: &str, invite_code: &str, device_name: &str) -> String {
    match run_blocking(pair(endpoint, invite_code, device_name)) {
        Ok(response) => json!({"ok": true, "device_id": response.device_id, "bearer_token": response.bearer_token,
            "allow_write": response.allow_write, "allow_approvals": response.allow_approvals}),
        Err(error) => json!({"ok": false, "error": error}),
    }.to_string()
}

// The transcript is handed to the app as the Mac sent it, so a build of the app
// newer than this core still sees every field.
async fn session_transcript(
    endpoint: &str,
    bearer_token: &str,
    provider: &str,
    session_id: &str,
) -> Result<Value, String> {
    let urls = validate_endpoint_url(endpoint)?;
    let auth = bearer_header(bearer_token)?;
    if provider.is_empty() || session_id.is_empty() {
        return Err("session_unavailable".into());
    }
    let mut url = Url::parse(&urls.http_base).map_err(|_| "Invalid endpoint URL")?;
    // Each segment is percent-encoded, so an ID cannot reach another route.
    url.path_segments_mut()
        .map_err(|_| "Invalid endpoint URL")?
        .pop_if_empty()
        .extend(["api", "remote", "sessions", provider, session_id]);
    let http =
        Http::new(Tunnel::of(&urls.http_base)).map_err(|_| "Could not initialize secure HTTP")?;
    let response = http.get(url.as_str(), &auth).await;
    let response = response.map_err(|error| {
        if http_certificate_rejected(&error) {
            "tls_verification_failed"
        } else {
            "mac_unreachable"
        }
    })?;
    match response.status().as_u16() {
        200..300 => {}
        401 | 403 => return Err("auth_revoked".into()),
        404 | 410 => return Err("session_unavailable".into()),
        status => return Err(format!("http_{status}")),
    }
    match response.json().await {
        Ok(transcript @ Value::Object(_)) => Ok(transcript),
        _ => Err("invalid_response".into()),
    }
}

/// Fetches the read-only transcript of a recent session. Returns
/// `{"ok":true,"transcript":…}` or `{"ok":false,"error":…}` with an error code.
pub fn fetch_session_transcript(
    endpoint: &str,
    bearer_token: &str,
    provider: &str,
    session_id: &str,
) -> String {
    let request = session_transcript(endpoint, bearer_token, provider, session_id);
    match run_blocking(request) {
        Ok(transcript) => json!({"ok": true, "transcript": transcript}),
        Err(error) => json!({"ok": false, "error": error}),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{hello, snapshot};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        net::{TcpListener, TcpStream},
    };
    use tokio_tungstenite::{
        accept_async,
        tungstenite::{http::Response, protocol::Role},
    };

    #[test]
    fn trust_and_authorization_failures_stop_retries() {
        for (status, expected) in [
            (401, DisconnectReason::AuthRevoked),
            (403, DisconnectReason::AuthRevoked),
            (503, DisconnectReason::TransientNetwork),
        ] {
            let response = Response::builder().status(status).body(None).unwrap();
            assert_eq!(classify_error(WsError::Http(response)), expected);
        }
        assert_eq!(
            classify_error(WsError::Tls(WsTlsError::InvalidDnsName)),
            DisconnectReason::TlsError
        );
        let garbage = std::io::Error::from(std::io::ErrorKind::InvalidData);
        assert_eq!(
            classify_error(WsError::Io(garbage)),
            DisconnectReason::TransientNetwork
        );
    }

    #[tokio::test]
    async fn a_plaintext_answer_to_the_tls_handshake_is_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut portal, _) = listener.accept().await.unwrap();
            let _ = portal.read(&mut [0; 4096]).await;
            let _ = portal.write_all(b"HTTP/1.1 302 Found\r\n\r\n").await;
            let _ = portal.shutdown().await;
        });
        let dialed = timeout(
            Duration::from_secs(5),
            connect_async(format!("wss://127.0.0.1:{port}/ws/chat")),
        );
        let Err(WsError::Io(error)) = dialed.await.unwrap() else {
            panic!("the handshake should fail inside rustls");
        };
        // The same wrapped rustls error type carries certificate rejections.
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(rustls_error(WsTlsError::Rustls, &error).is_some());
        assert!(!certificate_rejected(&error));
        assert_eq!(
            classify_error(WsError::Io(error)),
            DisconnectReason::TransientNetwork
        );
    }

    fn no_bootstrap() -> Box<BootstrapSource> {
        Box::new(|| Box::pin(pending()))
    }

    type Session = JoinHandle<Result<(), DisconnectReason>>;

    async fn link(
        engine: &MobileCoreEngine,
        bootstrap: Box<BootstrapSource>,
    ) -> (WebSocketStream<DuplexStream>, Session) {
        link_buffering(8192, engine, bootstrap).await
    }

    // `buffer` is how many bytes either side can write before the other has to read.
    async fn link_buffering(
        buffer: usize,
        engine: &MobileCoreEngine,
        bootstrap: Box<BootstrapSource>,
    ) -> (WebSocketStream<DuplexStream>, Session) {
        let (a, b) = duplex(buffer);
        let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let shared = engine.shared.clone();
        let task = tokio::spawn(async move {
            let mut backoff = BackoffPolicy::seeded(2);
            let mut outage = Outage::default();
            shared
                .exchange(0, client, &mut backoff, &mut outage, &*bootstrap)
                .await
        });
        (peer, task)
    }

    fn engine_viewing(id: &str) -> MobileCoreEngine {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.shared.state.apply_server_msg(WsServerMsg::Snapshot {
            snapshot: snapshot(id),
        });
        engine.select_thread(id);
        engine
    }

    fn ui(engine: &MobileCoreEngine) -> Value {
        serde_json::from_str(&engine.drain_snapshot_json()).unwrap()
    }

    async fn eventually(engine: &MobileCoreEngine, done: impl Fn(&Value) -> bool) -> Value {
        timeout(Duration::from_secs(5), async {
            loop {
                let state = ui(engine);
                if done(&state) {
                    return state;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("state never reached the expected shape")
    }

    fn cold(id: &str) -> WsClientMsg {
        WsClientMsg::Subscribe {
            targets: vec![SubscribeTarget {
                thread_id: id.into(),
                epoch: None,
                after_seq: 0,
            }],
        }
    }

    async fn incoming(peer: &mut WebSocketStream<DuplexStream>) -> WsClientMsg {
        let frame = timeout(Duration::from_secs(2), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_slice(&frame.into_data()).unwrap()
    }

    async fn push(peer: &mut WebSocketStream<DuplexStream>, msg: WsServerMsg) {
        peer.send(Message::text(serde_json::to_string(&msg).unwrap()))
            .await
            .unwrap();
    }

    async fn push_raw(peer: &mut WebSocketStream<DuplexStream>, frame: Value) {
        peer.send(Message::text(frame.to_string())).await.unwrap();
    }

    #[tokio::test]
    async fn frames_from_a_newer_mac_are_skipped_without_dropping_the_socket() {
        let engine = engine_viewing("t");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe { .. }
        ));
        peer.send(Message::text("not json")).await.unwrap();
        push_raw(&mut peer, json!({"op": "quota_forecast", "rank": 1})).await;
        push_raw(
            &mut peer,
            json!({"op": "snapshot", "snapshot": {"layout": "next"}}),
        )
        .await;
        // The store cannot count past an event it never saw, so it asks for the thread again.
        push_raw(
            &mut peer,
            json!({"op": "event", "event": {
                "v": PROTOCOL_VERSION, "thread_id": "t", "epoch": "a", "seq": 1,
                "provider": "codex", "timestamp": "2026-12-05T01:00:00Z",
                "payload": {"kind": "hologram", "frames": 3}
            }}),
        )
        .await;
        assert_eq!(incoming(&mut peer).await, cold("t"));
        engine
            .send_command_json(r#"{"op":"ping","ts":42}"#)
            .unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 42 });
        assert!(!task.is_finished());
        assert_eq!(ui(&engine)["connection"]["status"], "connected");
    }

    #[test]
    fn only_a_hello_decides_protocol_compatibility() {
        let frame = |value: Value| Some(Ok(Message::text(value.to_string())));
        let mut newer = serde_json::to_value(hello(vec![])).unwrap();
        newer["v"] = json!(PROTOCOL_VERSION + 1);
        assert_eq!(decode(frame(newer)), Err(DisconnectReason::UpdateRequired));
        // A Hello this build cannot even parse comes from an incompatible Mac too.
        let reshaped = json!({"op": "hello", "v": PROTOCOL_VERSION, "epoch": 7});
        assert_eq!(
            decode(frame(reshaped)),
            Err(DisconnectReason::UpdateRequired)
        );
        assert_eq!(decode(frame(json!({"op": "later"}))), Ok(Frame::Skip));
        assert!(matches!(
            decode(frame(serde_json::to_value(hello(vec![])).unwrap())),
            Ok(Frame::Msg(WsServerMsg::Hello { .. }))
        ));
    }

    #[tokio::test]
    async fn a_missing_thread_is_pruned_and_unsubscribed() {
        for frame in [
            json!({"op": "error", "code": "thread_not_found",
                "message": "That session was closed.", "thread_id": "t"}),
            json!({"op": "error", "code": "thread_not_found", "message": "t"}),
        ] {
            let engine = engine_viewing("t");
            let (mut peer, _task) = link(&engine, no_bootstrap()).await;
            push(
                &mut peer,
                hello(vec![snapshot("t").thread, snapshot("kept").thread]),
            )
            .await;
            assert!(matches!(
                incoming(&mut peer).await,
                WsClientMsg::Subscribe { .. }
            ));
            push_raw(&mut peer, frame).await;
            assert_eq!(
                incoming(&mut peer).await,
                WsClientMsg::Unsubscribe {
                    thread_ids: vec!["t".into()]
                }
            );
            let state = ui(&engine);
            assert!(state["selected_thread_id"].is_null());
            assert_eq!(state["threads"].as_array().unwrap().len(), 1);
            assert_eq!(state["threads"][0]["thread_id"], "kept");
            // Selecting the thread again must subscribe again rather than look unchanged.
            engine.select_thread("t");
            assert_eq!(incoming(&mut peer).await, cold("t"));
        }
    }

    #[tokio::test]
    async fn bootstrap_is_polled_after_hello_without_holding_up_the_socket() {
        let engine = engine_viewing("t");
        let index: RemoteBootstrap = serde_json::from_value(json!({
            "device": {"allow_write": false, "allow_approvals": true},
            "capabilities": [], "cook_order": [],
            "threads": [snapshot("t").thread, snapshot("shared-later").thread],
            "recent_sessions": [{"id": "r1", "provider": "claude", "title": "Earlier",
                "resume_id": "resume-1"}],
        }))
        .unwrap();
        let (response, gate) = watch::channel(None::<RemoteBootstrap>);
        let source: Box<BootstrapSource> = Box::new(move || {
            let mut gate = gate.clone();
            Box::pin(async move {
                let index = gate.wait_for(Option::is_some).await.ok();
                index
                    .and_then(|index| index.clone())
                    .ok_or(PollError::Unavailable)
            })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe { .. }
        ));
        // The fetch is still in flight, and commands keep flowing meanwhile.
        engine.send_command_json(r#"{"op":"ping","ts":7}"#).unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 7 });
        assert!(
            ui(&engine)["recent_sessions"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        response.send_replace(Some(index.clone()));
        let state = eventually(&engine, |ui| ui["threads"].as_array().unwrap().len() == 2).await;
        assert_eq!(state["recent_sessions"][0]["resume_id"], "resume-1");
        assert_eq!(state["selected_thread_id"], "t");
        assert_eq!(state["active_snapshot"]["thread"]["thread_id"], "t");
        assert_eq!(state["allow_write"], false);
        assert_eq!(state["allow_approvals"], true);

        let mut updated = index;
        let device = updated.device.as_mut().unwrap();
        device.allow_write = true;
        device.allow_approvals = false;
        response.send_replace(Some(updated));
        let state = eventually(&engine, |ui| ui["allow_write"] == true).await;
        assert_eq!(state["allow_approvals"], false);
        assert_eq!(state["connection"]["status"], "connected");
        assert!(!task.is_finished());
    }

    #[tokio::test]
    async fn network_change_probes_the_socket_and_wakes_the_backoff() {
        let engine = engine_viewing("t");
        let (mut peer, task) = link(&engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe { .. }
        ));
        let flagged = || engine.shared.reset_backoff.load(Ordering::Acquire);

        // A socket that answers the probe is kept, and backoff goes back to normal.
        engine.network_changed();
        let WsClientMsg::Ping { ts } = incoming(&mut peer).await else {
            panic!("a network change should ping at once");
        };
        push(&mut peer, WsServerMsg::Pong { ts }).await;
        sleep(WAKE_PROBE_TIMEOUT + Duration::from_millis(200)).await;
        assert!(!task.is_finished());
        assert!(!flagged());

        // A socket that stays silent is dropped within the probe window, and the
        // pending wake makes the redial immediate.
        engine.network_changed();
        assert!(matches!(
            incoming(&mut peer).await,
            WsClientMsg::Ping { .. }
        ));
        let ended = timeout(WAKE_PROBE_TIMEOUT + Duration::from_secs(1), task).await;
        assert_eq!(
            ended.unwrap().unwrap(),
            Err(DisconnectReason::TransientNetwork)
        );
        let mut policy = BackoffPolicy::seeded(1);
        let escalate = |policy: &mut BackoffPolicy| {
            for _ in 0..6 {
                policy.next_delay_ms();
            }
        };
        escalate(&mut policy);
        assert!(engine.shared.take_wake(&mut policy));
        assert_eq!(policy.attempt(), 0);

        // A retry already sleeping out a long backoff starts over at once.
        escalate(&mut policy);
        let wake = async {
            sleep(Duration::from_millis(50)).await;
            engine.network_changed();
        };
        let asleep = engine.shared.backoff(30_000, &mut policy);
        timeout(Duration::from_secs(2), async { tokio::join!(asleep, wake) })
            .await
            .expect("the backoff sleep was not interrupted");
        assert_eq!(policy.attempt(), 0);
        assert!(!flagged());
    }

    #[test]
    fn oversized_commands_are_rejected_before_they_reach_the_socket() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let command = |prompt_len: usize| {
            json!({"op": "send_turn", "command_id": "c", "thread_id": "t",
                "prompt": "x".repeat(prompt_len)})
            .to_string()
        };
        let overhead = command(0).len();
        let largest = command(MAX_COMMAND_BYTES - overhead);
        assert_eq!(largest.len(), 61_440);
        assert_eq!(
            engine.send_command_json(&largest).unwrap_err(),
            "Device is offline"
        );
        engine.dismiss_error();
        let oversized = command(MAX_COMMAND_BYTES - overhead + 1);
        assert_eq!(
            engine.send_command_json(&oversized).unwrap_err(),
            COMMAND_TOO_LARGE
        );
        assert_eq!(ui(&engine)["last_error"], COMMAND_TOO_LARGE);
        engine.dismiss_error();
        assert!(ui(&engine)["last_error"].is_null());
    }

    // A loopback stand-in for the Mac gateway: one port answering the bootstrap GET
    // and upgrading everything else to a WebSocket that opens with `greeting`.
    async fn gateway(greeting: Value, index: Value) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (greeting, index, seen) =
                    (greeting.to_string(), index.to_string(), seen.clone());
                tokio::spawn(serve(stream, greeting, index, seen));
            }
        });
        (endpoint, requests)
    }

    async fn serve(
        mut stream: TcpStream,
        greeting: String,
        index: String,
        seen: mpsc::UnboundedSender<String>,
    ) {
        let mut head = [0; 2048];
        let mut len = 0;
        while !head[..len].windows(4).any(|w| w == b"\r\n\r\n") {
            len = stream.peek(&mut head).await.unwrap();
            sleep(Duration::from_millis(1)).await;
        }
        let head = String::from_utf8_lossy(&head[..len]).to_lowercase();
        let _ = seen.send(head.clone());
        if head.starts_with("get /api/remote/bootstrap ") {
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{index}",
                index.len()
            );
            stream.read_exact(&mut vec![0; len]).await.unwrap();
            stream.write_all(reply.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        } else {
            let mut socket = accept_async(stream).await.unwrap();
            socket.send(Message::text(greeting)).await.unwrap();
            while socket.next().await.is_some_and(|frame| frame.is_ok()) {}
        }
    }

    // A loopback server that reads one request head per connection, answers it with
    // `reply` and hangs up. Yields the base URL and every head it was sent.
    async fn canned(reply: String) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (seen, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (reply, seen) = (reply.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(read) if read > 0 => head.extend_from_slice(&chunk[..read]),
                            _ => return,
                        }
                    }
                    let _ = seen.send(String::from_utf8_lossy(&head).into_owned());
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (base, requests)
    }

    fn http_reply(status: &str, body: &Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    // An address on this machine that refuses every connection.
    async fn refused() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    }

    fn port_of(base: &str) -> u16 {
        Url::parse(base).unwrap().port().unwrap()
    }

    // Stands in for a quick tunnel: dials go to `base`, name lookups to the DoH
    // server at `doh`, and an address DoH supplies is dialed on `pinned_port`.
    fn tunnel_route(base: &str, doh: &str, pinned_port: u16) -> Route {
        Route {
            urls: validate_endpoint_url(base).unwrap(),
            auth: bearer_header("device-token").unwrap(),
            tunnel: Some(Tunnel {
                host: "rotated-away.trycloudflare.com".into(),
                port: pinned_port,
                doh_url: format!("{doh}/dns-query"),
            }),
        }
    }

    fn drain(requests: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
        std::iter::from_fn(|| requests.try_recv().ok()).collect()
    }

    const REPAIR: Duration = Duration::from_secs(15);

    #[test]
    fn only_https_quick_tunnels_are_treated_as_tunnels() {
        let tunnel = Tunnel::of("https://calm-river.trycloudflare.com").unwrap();
        assert_eq!(tunnel.host, "calm-river.trycloudflare.com");
        assert_eq!(
            tunnel.pinned(Ipv4Addr::new(104, 16, 0, 1)).to_string(),
            "104.16.0.1:443"
        );
        let custom = Tunnel::of("https://calm-river.trycloudflare.com:8443").unwrap();
        assert_eq!(custom.pinned(Ipv4Addr::LOCALHOST).port(), 8443);
        assert_eq!(tunnel.doh_url, "https://cloudflare-dns.com/dns-query");
        for other in [
            "http://100.64.0.1:4747",
            "https://mac.example.com",
            "https://trycloudflare.com.example.net",
        ] {
            assert!(Tunnel::of(other).is_none(), "{other}");
        }
    }

    #[test]
    fn doh_answers_tell_a_missing_name_from_a_failed_lookup() {
        let resolved = json!({"Status": 0, "Answer": [
            {"name": "x.trycloudflare.com", "type": 5, "data": "edge.example."},
            {"name": "x.trycloudflare.com", "type": 1, "data": "104.16.230.132"},
        ]});
        assert_eq!(
            read_doh(&resolved),
            DohOutcome::Resolved(Ipv4Addr::new(104, 16, 230, 132))
        );
        assert_eq!(read_doh(&json!({"Status": 3})), DohOutcome::NxDomain);
        // A server failure, an answer without an address and a reply that is not DNS
        // JSON at all say nothing about whether the name exists.
        for unclear in [
            json!({"Status": 2}),
            json!({"Status": 0}),
            json!({"Status": 0, "Answer": [{"type": 1, "data": "not an address"}]}),
            json!({"login": "captive portal"}),
        ] {
            assert_eq!(read_doh(&unclear), DohOutcome::Error, "{unclear}");
        }
    }

    #[tokio::test]
    async fn doh_lookups_ask_for_the_tunnel_name_and_survive_a_dead_resolver() {
        let (doh, mut asked) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let client = http_client(DOH_TIMEOUT, None).unwrap();
        let route = tunnel_route("http://127.0.0.1:9", &doh, 443);
        let tunnel = route.tunnel.unwrap();
        assert_eq!(
            resolve_trycloudflare_doh(&client, &tunnel).await,
            DohOutcome::NxDomain
        );
        let head = asked.recv().await.unwrap();
        assert!(
            head.starts_with("GET /dns-query?name=rotated-away.trycloudflare.com&type=A "),
            "{head}"
        );
        assert!(head.contains("accept: application/dns-json\r\n"));

        let (broken, _) = canned(http_reply("502 Bad Gateway", &json!({"Status": 3}))).await;
        for doh in [broken, refused().await] {
            let route = tunnel_route("http://127.0.0.1:9", &doh, 443);
            let outcome = resolve_trycloudflare_doh(&client, &route.tunnel.unwrap()).await;
            assert_eq!(outcome, DohOutcome::Error);
        }
    }

    #[test]
    fn repeated_530_responses_reset_the_missing_tunnel_evidence() {
        let mut outage = Outage::default();
        for code in [404, 530, 530, 530] {
            let response = Response::builder().status(code).body(None).unwrap();
            outage.dial_failed(&WsError::Http(response));
            assert!(outage.answered);
            assert_eq!(outage.gone, u32::from(code == 404));
        }
    }

    #[tokio::test]
    async fn repeated_tunnel_404s_require_repair() {
        let status = "404 Not Found";
        let (edge, mut upgrades) = canned(http_reply(status, &json!({}))).await;
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 0}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.shared.state.report_error("device_offline");
        let route = tunnel_route(&edge, &doh, 443);
        timeout(REPAIR, engine.shared.reconnect(0, route))
            .await
            .expect("the dead tunnel was dialed forever");
        let state = ui(&engine);
        assert_eq!(state["connection"]["status"], "repair_required");
        assert_eq!(state["connection"]["message"], "endpoint_gone");
        assert!(state["last_error"].is_null());
        let upgrades = drain(&mut upgrades);
        assert_eq!(upgrades.len(), 2, "{status}");
        assert!(upgrades[0].starts_with("GET /ws/chat "));
        // The edge answered, so the name plainly resolves and DoH is left alone.
        assert!(drain(&mut lookups).is_empty());
        assert!(engine.send_command_json(r#"{"op":"ping","ts":1}"#).is_err());
    }

    #[tokio::test]
    async fn other_gateway_answers_and_plain_hosts_keep_retrying() {
        // Repeated 530s can be a transient origin or tunnel outage.
        let (edge, mut upgrades) = canned(http_reply("530 Origin DNS Error", &json!({}))).await;
        let (doh, _lookups) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let route = tunnel_route(&edge, &doh, 443);
        let retrying = timeout(Duration::from_secs(4), engine.shared.reconnect(0, route));
        assert!(retrying.await.is_err());
        assert!(drain(&mut upgrades).len() >= 3);
        assert_eq!(ui(&engine)["connection"]["status"], "reconnecting");

        // An address that is not a quick tunnel never asks for pairing again.
        let (edge, mut upgrades) = canned(http_reply("530 Origin DNS Error", &json!({}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut route = tunnel_route(&edge, &doh, 443);
        route.tunnel = None;
        let retrying = timeout(Duration::from_secs(4), engine.shared.reconnect(0, route));
        assert!(retrying.await.is_err());
        assert!(drain(&mut upgrades).len() >= 3);
        assert_eq!(ui(&engine)["connection"]["status"], "reconnecting");
    }

    #[tokio::test]
    async fn a_tunnel_missing_from_dns_ends_in_repair_required_after_three_dials() {
        let (doh, mut lookups) = canned(http_reply("200 OK", &json!({"Status": 3}))).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let route = tunnel_route(&refused().await, &doh, 443);
        timeout(REPAIR, engine.shared.reconnect(0, route))
            .await
            .expect("the dead tunnel was dialed forever");
        assert_eq!(ui(&engine)["connection"]["status"], "repair_required");
        // One lookup per failed dial, and the first two absences are not believed yet.
        assert_eq!(drain(&mut lookups).len(), GONE_DIALS as usize);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stale_local_resolver_is_bypassed_through_the_doh_address() {
        let answer = json!({"Status": 0, "Answer": [{"type": 1, "data": "127.0.0.1"}]});
        let (doh, mut lookups) = canned(http_reply("200 OK", &answer)).await;
        let greeting = serde_json::to_value(hello(vec![snapshot("t").thread])).unwrap();
        let (mac, mut requests) = gateway(greeting, json!({})).await;
        let engine = Arc::new(MobileCoreEngine::new(Arc::new(|_| {})).unwrap());
        // The plain dial is refused, as with a resolver that lost the tunnel's name.
        let route = tunnel_route(&refused().await, &doh, port_of(&mac));
        let (shared, started) = (engine.shared.clone(), Instant::now());
        let task = tokio::spawn(async move { shared.reconnect(0, route).await });
        let state = eventually(&engine, |ui| ui["connection"]["status"] == "connected").await;
        assert_eq!(state["threads"][0]["thread_id"], "t");
        // The pinned dial follows the lookup at once rather than after a backoff.
        assert!(started.elapsed() < Duration::from_millis(900));
        let head = requests.recv().await.unwrap();
        assert!(head.starts_with("get /ws/chat "));
        assert!(head.contains("authorization: bearer device-token\r\n"));
        assert!(!drain(&mut lookups).is_empty());
        task.abort();
    }

    #[tokio::test]
    async fn a_blocked_write_still_honors_network_changed() {
        let engine = engine_viewing("t");
        // The peer never reads, so the subscription cannot leave the client.
        let (mut peer, task) = link_buffering(16, &engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        eventually(&engine, |ui| ui["connection"]["status"] == "connected").await;
        sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished());

        // Commands pile up behind the stuck frame until the queue says so.
        let ping = r#"{"op":"ping","ts":1}"#;
        let refusal = (0..200).find_map(|_| engine.send_command_json(ping).err());
        assert_eq!(refusal.unwrap(), "Command queue is full");
        assert_eq!(ui(&engine)["last_error"], "command_queue_full");

        let started = Instant::now();
        engine.network_changed();
        let ended = timeout(Duration::from_secs(2), task).await;
        assert_eq!(
            ended
                .expect("the blocked write outlived the network change")
                .unwrap(),
            Err(DisconnectReason::TransientNetwork)
        );
        assert!(started.elapsed() < WRITE_TIMEOUT / 2);
        // The wake is still pending for the redial, which therefore skips its backoff.
        let mut policy = BackoffPolicy::seeded(1);
        assert!(engine.shared.take_wake(&mut policy));
    }

    #[tokio::test]
    async fn a_write_nobody_reads_is_given_up_after_the_write_timeout() {
        let engine = engine_viewing("t");
        let (mut peer, task) = link_buffering(16, &engine, no_bootstrap()).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        let started = Instant::now();
        let ended = timeout(WRITE_TIMEOUT + Duration::from_secs(2), task).await;
        assert_eq!(
            ended.expect("the write was never abandoned").unwrap(),
            Err(DisconnectReason::TransientNetwork)
        );
        assert!(started.elapsed() >= WRITE_TIMEOUT - Duration::from_millis(500));
    }

    #[test]
    fn rejected_commands_tell_the_ui_why() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut changes = engine.shared.state.version();
        for (command, error, code) in [
            ("{not json", "Invalid WebSocket command", "invalid_command"),
            (
                r#"{"op":"teleport"}"#,
                "Invalid WebSocket command",
                "invalid_command",
            ),
            (
                r#"{"op":"ping","ts":1}"#,
                "Device is offline",
                "device_offline",
            ),
        ] {
            assert_eq!(engine.send_command_json(command).unwrap_err(), error);
            assert_eq!(ui(&engine)["last_error"], code);
            engine.dismiss_error();
            assert!(engine.shared.state.version() > changes);
            changes = engine.shared.state.version();
        }
    }

    #[test]
    fn a_wall_clock_jump_past_the_idle_timeout_means_the_device_slept() {
        let before = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert!(!slept_through(before, before));
        assert!(!slept_through(before, before + IDLE_TIMEOUT));
        assert!(slept_through(
            before,
            before + IDLE_TIMEOUT + Duration::from_secs(1)
        ));
        assert!(slept_through(
            before,
            before + Duration::from_secs(8 * 3600)
        ));
        // A clock set backwards is not a nap.
        assert!(!slept_through(
            before,
            before - Duration::from_secs(8 * 3600)
        ));
    }

    #[test]
    fn polling_rests_longer_once_nothing_is_happening() {
        assert_eq!(poll_rest(false, false), BOOTSTRAP_IDLE_INTERVAL);
        for (changed, busy) in [(true, false), (false, true), (true, true)] {
            assert_eq!(poll_rest(changed, busy), BOOTSTRAP_INTERVAL);
        }
        assert_eq!(BOOTSTRAP_INTERVAL, Duration::from_secs(4));
        assert_eq!(BOOTSTRAP_IDLE_INTERVAL, Duration::from_secs(15));
        assert_eq!(WAKE_PROBE_TIMEOUT, Duration::from_secs(4));
        assert_eq!(WRITE_TIMEOUT, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_command_ack_polls_the_bootstrap_again_at_once() {
        let engine = engine_viewing("t");
        let polls = Arc::new(AtomicU64::new(0));
        let counted = polls.clone();
        let source: Box<BootstrapSource> = Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                serde_json::from_value(json!({"threads": [snapshot("t").thread]}))
                    .map_err(|_| PollError::Unavailable)
            })
        });
        let (mut peer, task) = link(&engine, source).await;
        push(&mut peer, hello(vec![snapshot("t").thread])).await;
        assert!(matches!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe { .. }
        ));
        // The greeting is followed by one poll, and then the interval has to pass.
        sleep(Duration::from_millis(300)).await;
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        push(
            &mut peer,
            WsServerMsg::CommandAck {
                command_id: "c".into(),
                ok: true,
                error: None,
                thread_id: Some("t".into()),
                turn_id: None,
            },
        )
        .await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        assert!(!task.is_finished());
    }

    #[tokio::test]
    async fn a_bootstrap_refused_as_unauthorized_ends_in_auth_revoked() {
        for (status, expected) in [
            ("401 Unauthorized", Some(DisconnectReason::AuthRevoked)),
            ("403 Forbidden", Some(DisconnectReason::AuthRevoked)),
            // Anything else is an outage the next poll may be past.
            ("503 Service Unavailable", None),
        ] {
            let (mac, mut requests) = canned(http_reply(status, &json!({}))).await;
            let auth = bearer_header("device-token").unwrap();
            let source = remote_bootstrap(&mac, auth, None).unwrap();
            let engine = engine_viewing("t");
            let (mut peer, task) = link(&engine, source).await;
            push(&mut peer, hello(vec![snapshot("t").thread])).await;
            let head = timeout(Duration::from_secs(2), requests.recv()).await;
            let head = head.unwrap().unwrap();
            assert!(head.starts_with("GET /api/remote/bootstrap "));
            assert!(head.contains("authorization: Bearer device-token\r\n"));
            let ended = timeout(Duration::from_millis(500), task).await;
            match expected {
                Some(reason) => assert_eq!(ended.unwrap().unwrap(), Err(reason), "{status}"),
                None => assert!(ended.is_err(), "{status}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_session_transcript_returns_the_transcript_from_the_mac() {
        let transcript = json!({
            "id": "sess 1/2", "provider": "claude", "title": "Earlier chat",
            "cwd": "/Users/me/site", "project": "Storefront", "cli_resumable": false,
            "items": [{"id": "m1", "kind": "from_a_newer_mac", "text": "안녕하세요"}],
        });
        let (mac, mut requests) = canned(http_reply("200 OK", &transcript)).await;
        let reply = fetch_session_transcript(&mac, "device-token", "claude", "sess 1/2");
        let reply: Value = serde_json::from_str(&reply).unwrap();
        // Fields this core does not model reach the app untouched.
        assert_eq!(reply, json!({"ok": true, "transcript": transcript}));
        let head = requests.recv().await.unwrap();
        assert!(
            head.starts_with("GET /api/remote/sessions/claude/sess%201%2F2 "),
            "{head}"
        );
        assert!(head.contains("authorization: Bearer device-token\r\n"));

        // The engine-level entry point used by the JNI bridge is the same call.
        let reply = MobileCoreEngine::fetch_session_transcript(&mac, "device-token", "codex", "s");
        assert_eq!(serde_json::from_str::<Value>(&reply).unwrap()["ok"], true);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_session_transcript_reports_failures_as_error_codes() {
        let failed = |reply: String| {
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["ok"], false);
            assert!(reply.get("transcript").is_none());
            reply["error"].as_str().unwrap().to_owned()
        };
        for (status, body, code) in [
            ("404 Not Found", json!({}), "session_unavailable"),
            ("401 Unauthorized", json!({}), "auth_revoked"),
            ("403 Forbidden", json!({}), "auth_revoked"),
            ("500 Internal Server Error", json!({}), "http_500"),
            (
                "200 OK",
                json!(["not", "a", "transcript"]),
                "invalid_response",
            ),
        ] {
            let (mac, _requests) = canned(http_reply(status, &body)).await;
            let reply = fetch_session_transcript(&mac, "device-token", "claude", "s1");
            assert_eq!(failed(reply), code, "{status}");
        }
        let gone = refused().await;
        let reply = fetch_session_transcript(&gone, "device-token", "claude", "s1");
        assert_eq!(failed(reply), "mac_unreachable");
        let (mac, mut requests) = canned(http_reply("200 OK", &json!({}))).await;
        // Nothing is sent for arguments that cannot name a session or sign in.
        assert_eq!(
            failed(fetch_session_transcript(&mac, "device-token", "claude", "")),
            "session_unavailable"
        );
        assert_eq!(
            failed(fetch_session_transcript(&mac, "", "claude", "s1")),
            "Invalid device authorization"
        );
        let insecure =
            fetch_session_transcript("http://example.com", "device-token", "claude", "s1");
        assert!(failed(insecure).contains("Cleartext"));
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn connect_syncs_the_bootstrap_index_with_the_device_token() {
        let index = json!({
            "capabilities": [], "threads": [snapshot("t").thread],
            "cook_order": [{"rank": 1, "account_id": "acct", "provider": "codex",
                "label": "Codex", "tier_label": "Pro", "urgency": "high", "headline": "Cook"}],
            "recent_sessions": [{"id": "r1", "provider": "codex", "title": "Earlier",
                "cwd": "/work", "updated_at": "2026-12-05T00:00:00Z", "resume_id": "resume-1"}],
        });
        let greeting = serde_json::to_value(hello(vec![])).unwrap();
        let (endpoint, mut requests) = gateway(greeting, index).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&endpoint, "device-token").unwrap();
        let state = eventually(&engine, |ui| ui["recent_sessions"][0].is_object()).await;
        assert_eq!(state["connection"]["status"], "connected");
        assert_eq!(state["recent_sessions"][0]["resume_id"], "resume-1");
        assert_eq!(state["recent_sessions"][0]["cwd"], "/work");
        assert!(state["recent_sessions"][0]["model"].is_null());
        assert_eq!(state["cook_order"][0]["account_id"], "acct");
        assert_eq!(state["threads"][0]["thread_id"], "t");
        let mut heads = vec![
            requests.recv().await.unwrap(),
            requests.recv().await.unwrap(),
        ];
        heads.sort();
        assert!(heads[0].starts_with("get /api/remote/bootstrap "));
        assert!(heads[1].starts_with("get /ws/chat "));
        for head in heads {
            assert!(head.contains("authorization: bearer device-token\r\n"));
        }
        engine.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn network_change_restarts_a_dial_that_is_going_nowhere() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&endpoint, "device-token").unwrap();
        // The peer accepts the connection and then never answers the upgrade.
        let (_stalled, _) = listener.accept().await.unwrap();
        engine.network_changed();
        let redial = timeout(Duration::from_secs(2), listener.accept()).await;
        assert!(redial.is_ok(), "the stalled dial was left to time out");
        assert_eq!(ui(&engine)["connection"]["status"], "connecting");
        engine.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_incompatible_mac_ends_in_update_required_without_redialing() {
        let mut greeting = serde_json::to_value(hello(vec![])).unwrap();
        greeting["v"] = json!(PROTOCOL_VERSION + 1);
        let (endpoint, mut requests) = gateway(greeting, json!({})).await;
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        engine.connect(&endpoint, "device-token").unwrap();
        let state = eventually(&engine, |ui| {
            ui["connection"]["status"] == "update_required"
        })
        .await;
        assert_eq!(state["connection"], json!({"status": "update_required"}));
        assert!(state["last_error"].as_str().unwrap().contains("Update"));
        let task = engine.shared.control().task.take().unwrap();
        timeout(Duration::from_secs(2), task)
            .await
            .expect("the connection task kept running")
            .unwrap();
        // A wake must not revive a connection that needs an update.
        engine.network_changed();
        sleep(Duration::from_millis(200)).await;
        assert!(requests.recv().await.unwrap().starts_with("get /ws/chat "));
        assert!(requests.try_recv().is_err());
        assert_eq!(ui(&engine)["connection"]["status"], "update_required");
        engine.shutdown();
    }

    #[tokio::test]
    async fn websocket_hello_resume_command_resync_and_generation_fence() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let mut cache = snapshot("t");
        cache.seq = 7;
        cache.thread.last_seq = 7;
        let mut head = cache.thread.clone();
        head.last_seq = 11;
        engine
            .shared
            .state
            .apply_server_msg(WsServerMsg::Snapshot { snapshot: cache });
        engine.select_thread("t");
        let before = engine.drain_snapshot_json();
        let (a, b) = duplex(8192);
        let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let mut peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let shared = engine.shared.clone();
        let task = tokio::spawn(async move {
            let mut backoff = BackoffPolicy::seeded(2);
            backoff.next_delay_ms();
            // The greeting ends the outage along with the backoff.
            let mut outage = Outage {
                dials: 2,
                pin: Some(Ipv4Addr::LOCALHOST),
                ..Outage::default()
            };
            let result = shared
                .exchange(0, client, &mut backoff, &mut outage, &*no_bootstrap())
                .await;
            assert_eq!(backoff.attempt(), 0);
            assert_eq!((outage.dials, outage.pin), (0, None));
            result
        });
        assert!(engine.send_command_json(r#"{"op":"ping","ts":1}"#).is_err());
        push(&mut peer, hello(vec![head])).await;
        let resumed = SubscribeTarget {
            thread_id: "t".into(),
            epoch: Some("a".into()),
            after_seq: 7,
        };
        assert_eq!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe {
                targets: vec![resumed]
            }
        );
        assert!(engine.send_command_json("invalid").is_err());
        engine
            .send_command_json(r#"{"op":"ping","ts":42}"#)
            .unwrap();
        assert_eq!(incoming(&mut peer).await, WsClientMsg::Ping { ts: 42 });
        push(
            &mut peer,
            WsServerMsg::HistoryExpired {
                thread_id: "t".into(),
                epoch: "a".into(),
                earliest_seq: 9,
            },
        )
        .await;
        let cold = |id: &str| SubscribeTarget {
            thread_id: id.into(),
            epoch: None,
            after_seq: 0,
        };
        assert_eq!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe {
                targets: vec![cold("t")]
            }
        );
        engine.select_thread("other");
        assert_eq!(
            incoming(&mut peer).await,
            WsClientMsg::Unsubscribe {
                thread_ids: vec!["t".into()]
            }
        );
        assert_eq!(
            incoming(&mut peer).await,
            WsClientMsg::Subscribe {
                targets: vec![cold("other")]
            }
        );
        engine.select_thread("t");
        engine.disconnect();
        assert_eq!(
            engine
                .shared
                .current(0, |_| panic!("stale generation applied")),
            Err(DisconnectReason::ManualDisconnect)
        );
        let after: Value = serde_json::from_str(&engine.drain_snapshot_json()).unwrap();
        assert_eq!(
            after["active_snapshot"],
            serde_json::from_str::<Value>(&before).unwrap()["active_snapshot"]
        );
        assert_eq!(after["connection"]["status"], "disconnected");
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            Err(DisconnectReason::ManualDisconnect)
        );
    }

    #[test]
    fn invalid_connection_reports_a_sanitized_error_and_shutdown_is_terminal() {
        let engine = MobileCoreEngine::new(Arc::new(|_| {})).unwrap();
        let error = engine
            .connect("http://example.com/?private-marker", "unused")
            .unwrap_err();
        assert!(!error.contains("private-marker"));
        let ui: Value = serde_json::from_str(&engine.drain_snapshot_json()).unwrap();
        assert_eq!(ui["connection"]["status"], "error");
        assert_eq!(ui["last_error"], error);
        assert!(ui["endpoint"].is_null());
        engine.shutdown();
        engine.shutdown();
        assert!(engine.connect("http://localhost", "unused").is_err());
        let reply: Value =
            serde_json::from_str(&pair_device("http://example.com", "unused", "Phone")).unwrap();
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].is_string());
    }

    #[tokio::test]
    async fn pair_response_distinguishes_retryable_and_terminal_errors() {
        let reply = |status, body: &'static str| {
            Response::builder()
                .status(status)
                .body(body)
                .unwrap()
                .into()
        };
        for (status, body, expected) in [
            (
                429,
                "",
                "Too many pairing attempts. Wait a minute and try again.",
            ),
            (
                400,
                r#"{"error":"invalid device name"}"#,
                "Invalid device name. Choose another name and try again.",
            ),
            (
                400,
                r#"{"error":"invalid_device_name"}"#,
                "Invalid device name. Choose another name and try again.",
            ),
            (401, "", "pairing_rejected"),
            (200, "{}", "Invalid pairing response"),
        ] {
            assert_eq!(
                read_pair_response(reply(status, body))
                    .await
                    .err()
                    .as_deref(),
                Some(expected)
            );
        }
        for (status, body) in [(530, ""), (200, r#"{"device_id":"truncated"#)] {
            assert!(
                read_pair_response(reply(status, body))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn pair_retries_transient_530_then_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
                "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
                "HTTP/1.1 200 OK\r\nContent-Length: 80\r\nConnection: close\r\n\r\n{"
                    .to_owned(),
                {
                    let body = r#"{"device_id":"dev-1","bearer_token":"tok-1","allow_write":true,"allow_approvals":false}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                },
            ];
            let mut first_nonce = None;
            for resp in responses {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
                }
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; length];
                reader.read_exact(&mut body).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                let nonce = body["client_nonce"].as_str().unwrap();
                assert_eq!(nonce.len(), 32);
                assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
                assert_eq!(first_nonce.get_or_insert_with(|| nonce.to_owned()), nonce);
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        let delays = [
            Duration::from_millis(10),
            Duration::from_millis(10),
            Duration::from_millis(10),
        ];
        let paired = pair_with_retries(&format!("http://{addr}"), "abc123", "Phone", &delays)
            .await
            .unwrap();
        assert_eq!(paired.device_id, "dev-1");
        assert_eq!(paired.bearer_token, "tok-1");
        assert!(paired.allow_write);
        assert!(!paired.allow_approvals);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pair_does_not_retry_unauthorized_401() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_server = hits.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                hits_server.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        let delays = [Duration::from_millis(10), Duration::from_millis(10)];
        let err = pair_with_retries(&format!("http://{addr}"), "bad-code", "Phone", &delays)
            .await
            .err()
            .unwrap();
        assert_eq!(err, "pairing_rejected");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn pair_retries_transport_error_then_exhausts() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let hits_server = hits.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                hits_server.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        let delays = [Duration::from_millis(10), Duration::from_millis(10)];
        let err = pair_with_retries(&format!("http://{addr}"), "abc123", "Phone", &delays)
            .await
            .err()
            .unwrap();
        assert_eq!(err, "Could not reach pairing endpoint");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        server.abort();
    }
}
