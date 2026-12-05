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
    runtime::{Builder, Runtime},
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval, interval_at, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async,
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
type BootstrapFetch = Pin<Box<dyn Future<Output = Option<RemoteBootstrap>> + Send>>;
type BootstrapSource = dyn Fn() -> BootstrapFetch + Send + Sync;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
// Leave room for the HTTP round trip within the five-second permission sync window.
const BOOTSTRAP_INTERVAL: Duration = Duration::from_secs(4);
// How long a socket gets to answer the ping sent when the network changes.
const WAKE_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
// The gateway drops the socket on a frame above 64 KiB.
const MAX_COMMAND_BYTES: usize = 61_440;
const COMMAND_TOO_LARGE: &str = "That message is too large to send. Shorten it and try again.";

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

async fn send_within(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    msg: WsClientMsg,
    limit: Duration,
) -> Result<(), DisconnectReason> {
    let json = serde_json::to_string(&msg).map_err(|_| DisconnectReason::ServerClose)?;
    timeout(limit, socket.send(Message::Text(json.into())))
        .await
        .map_err(|_| DisconnectReason::TransientNetwork)?
        .map_err(classify_error)
}

async fn send(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    msg: WsClientMsg,
) -> Result<(), DisconnectReason> {
    send_within(socket, msg, HANDSHAKE_TIMEOUT).await
}

fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HANDSHAKE_TIMEOUT)
        .build()
}

fn remote_bootstrap(http_base: &str, auth: HeaderValue) -> reqwest::Result<Box<BootstrapSource>> {
    let client = http_client()?;
    let url = format!("{http_base}/api/remote/bootstrap");
    Ok(Box::new(move || {
        let request = client.get(&url).header(AUTHORIZATION, auth.clone());
        Box::pin(async move {
            let response = request.send().await.ok()?.error_for_status().ok()?;
            response.json().await.ok()
        })
    }))
}

// Resolves with the running fetch and stays pending while there is none.
async fn in_flight(fetch: &mut Option<BootstrapFetch>) -> Option<RemoteBootstrap> {
    match fetch {
        Some(running) => {
            let polled = running.await;
            *fetch = None;
            polled
        }
        None => pending().await,
    }
}

async fn subscribe(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    targets: Vec<SubscribeTarget>,
) -> Result<(), DisconnectReason> {
    if !targets.is_empty() {
        send(socket, WsClientMsg::Subscribe { targets }).await?;
    }
    Ok(())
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

    async fn session(
        &self,
        generation: u64,
        ws_url: &str,
        auth: &HeaderValue,
        policy: &mut BackoffPolicy,
        bootstrap: &BootstrapSource,
    ) -> Result<(), DisconnectReason> {
        let mut request = ws_url.into_client_request().map_err(classify_error)?;
        request.headers_mut().insert(AUTHORIZATION, auth.clone());
        let (socket, _) = loop {
            tokio::select! {
                dialed = timeout(HANDSHAKE_TIMEOUT, connect_async(request.clone())) => break dialed
                    .map_err(|_| DisconnectReason::TransientNetwork)?
                    .map_err(classify_error)?,
                // This dial may be routed over the network that just went away, so start
                // it over rather than wait out its timeout.
                _ = self.wake_reconnect.notified() => {
                    self.take_wake(policy);
                }
            }
        };
        self.exchange(generation, socket, policy, bootstrap).await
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
                send(socket, WsClientMsg::Unsubscribe { thread_ids }).await?;
            }
            *subscribed = next;
            subscribe(socket, targets).await?;
        }
        Ok(())
    }

    async fn exchange(
        &self,
        generation: u64,
        mut socket: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        policy: &mut BackoffPolicy,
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
        let mut subscribed = targets.first().map(|t| t.thread_id.clone());
        subscribe(&mut socket, targets).await?;
        let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // The socket streams only the subscribed thread. The bootstrap poll refreshes
        // device permissions along with the thread index, cook order and recent sessions.
        let mut poll = interval(BOOTSTRAP_INTERVAL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut fetch: Option<BootstrapFetch> = None;
        let mut idle_deadline = Instant::now() + IDLE_TIMEOUT;
        // The ping awaiting its pong after a network change, and when to give up on it.
        let mut probe: Option<(u64, Instant)> = None;
        loop {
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
                            let targets = self.current(generation, |_| self.state.apply_server_msg(msg))?;
                            subscribe(&mut socket, targets).await?;
                            if deselects {
                                self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                            }
                        }
                        Frame::UnreadableEvent(id) => {
                            let targets = self.current(generation, |_| self.state.resync_thread(&id))?;
                            subscribe(&mut socket, targets).await?;
                        }
                        Frame::Skip => {}
                    }
                }
                cmd = commands.recv() => {
                    send(&mut socket, cmd.ok_or(DisconnectReason::ManualDisconnect)?).await?;
                }
                changed = selected.changed() => {
                    changed.map_err(|_| DisconnectReason::ManualDisconnect)?;
                    self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                }
                _ = ping.tick() => {
                    send(&mut socket, WsClientMsg::Ping { ts: unix_millis() }).await?;
                }
                _ = poll.tick(), if fetch.is_none() => fetch = Some(bootstrap()),
                polled = in_flight(&mut fetch) => {
                    // A slow link gets a full interval of rest after each answer.
                    poll.reset();
                    if let Some(bootstrap) = polled {
                        self.current(generation, |_| self.state.apply_bootstrap(bootstrap))?;
                        // The index may have dropped the selected thread.
                        self.follow_selection(generation, &mut socket, &mut subscribed).await?;
                    }
                }
                _ = self.wake_reconnect.notified() => {
                    if probe.is_none() {
                        let ts = unix_millis();
                        send_within(&mut socket, WsClientMsg::Ping { ts }, WAKE_PROBE_TIMEOUT).await?;
                        probe = Some((ts, Instant::now() + WAKE_PROBE_TIMEOUT));
                    }
                }
                _ = sleep_until(deadline) => return Err(DisconnectReason::TransientNetwork),
            }
        }
    }

    async fn reconnect(&self, generation: u64, urls: NormalizedEndpoints, auth: HeaderValue) {
        // A wake from before this connection began has nothing left to interrupt.
        self.reset_backoff.store(false, Ordering::Release);
        let _ = self.wake_reconnect.notified().now_or_never();
        let Ok(bootstrap) = remote_bootstrap(&urls.http_base, auth.clone()) else {
            let _ = self.current(generation, |_| {
                self.state.set_connection(ConnectionStatus::Error {
                    message: "Could not initialize secure HTTP".into(),
                });
            });
            return;
        };
        let mut policy = BackoffPolicy::default();
        loop {
            let Err(reason) = self
                .session(generation, &urls.ws_url, &auth, &mut policy, &*bootstrap)
                .await
            else {
                return;
            };
            // A network change that this socket did not survive redials at once.
            let woken = self.take_wake(&mut policy);
            let delay = should_retry(reason).then(|| {
                let backoff_ms = policy.next_delay_ms();
                if woken { 0 } else { backoff_ms }
            });
            let status = match (reason, delay) {
                (_, Some(retry_in_ms)) => ConnectionStatus::Reconnecting {
                    attempt: policy.attempt(),
                    retry_in_ms,
                },
                (DisconnectReason::AuthRevoked, _) => ConnectionStatus::AuthRevoked,
                (DisconnectReason::UpdateRequired, _) => ConnectionStatus::UpdateRequired,
                (DisconnectReason::TlsError, _) => ConnectionStatus::Error {
                    message: "TLS verification failed".into(),
                },
                _ => ConnectionStatus::Disconnected,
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
            if bearer_token.is_empty() || !bearer_token.bytes().all(|b| b.is_ascii_graphic()) {
                return Err("Invalid device authorization".into());
            }
            let mut auth = HeaderValue::from_str(&format!("Bearer {bearer_token}"))
                .map_err(|_| "Invalid device authorization")?;
            auth.set_sensitive(true);
            Ok((urls, auth))
        });
        let result = match connection {
            Ok((urls, auth)) => {
                self.shared.state.begin_connection(urls.http_base.clone());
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
                        _ = shared.reconnect(generation, urls, auth) => {}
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
        let cmd = serde_json::from_str(json).map_err(|_| "Invalid WebSocket command")?;
        self.shared
            .control()
            .outbound
            .as_ref()
            .ok_or("Device is offline")?
            .try_send(cmd)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "Command queue is full".into(),
                mpsc::error::TrySendError::Closed(_) => "Device is offline".into(),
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

fn pair_http_client(resolve_override: Option<(&str, Ipv4Addr)>) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PAIR_ATTEMPT_TIMEOUT);
    if let Some((host, ip)) = resolve_override {
        builder = builder.resolve(host, SocketAddr::new(IpAddr::V4(ip), 443));
    }
    builder.build()
}

fn trycloudflare_host(http_base: &str) -> Option<String> {
    let url = Url::parse(http_base).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?;
    host.ends_with(".trycloudflare.com").then(|| host.to_owned())
}

async fn resolve_trycloudflare_doh(client: &reqwest::Client, host: &str) -> Option<Ipv4Addr> {
    let mut url = Url::parse("https://cloudflare-dns.com/dns-query").ok()?;
    url.query_pairs_mut()
        .append_pair("name", host)
        .append_pair("type", "A");
    let resp = client
        .get(url)
        .header("accept", "application/dns-json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    if body.get("Status").and_then(Value::as_u64) != Some(0) {
        return None;
    }
    body.get("Answer")?.as_array()?.iter().find_map(|entry| {
        if entry.get("type").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        entry.get("data")?.as_str()?.parse::<Ipv4Addr>().ok()
    })
}

fn is_retryable_pair_status(status: reqwest::StatusCode) -> bool {
    let code = status.as_u16();
    matches!(code, 502..=504 | 520..=530)
}

async fn pair_with_retries(
    endpoint: &str,
    invite_code: &str,
    device_name: &str,
    retry_delays: &[Duration],
) -> Result<PairResponse, String> {
    let urls = validate_endpoint_url(endpoint)?;
    let default_client =
        pair_http_client(None).map_err(|_| "Could not initialize secure HTTP")?;
    let mut active_client = default_client.clone();
    let cf_host = trycloudflare_host(&urls.http_base);
    let mut doh_pinned = false;
    let pair_url = format!("{}/api/remote/pair", urls.http_base);
    let body = json!({ "code": invite_code, "device_name": device_name });
    let total_attempts = retry_delays.len() + 1;
    for attempt in 0..total_attempts {
        match active_client.post(&pair_url).json(&body).send().await {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return response
                        .json()
                        .await
                        .map_err(|_| "Invalid pairing response".into());
                }
                if is_retryable_pair_status(status) && attempt < retry_delays.len() {
                    sleep(retry_delays[attempt]).await;
                    continue;
                }
                return Err(format!("Pairing rejected (HTTP {})", status.as_u16()));
            }
            Err(_) => {
                // If mobile / VPN DNS cached a 60s NXDOMAIN for a brand-new quick tunnel,
                // bypass stale local DNS via Cloudflare DoH while preserving full TLS verification.
                if !doh_pinned
                    && let Some(ref host) = cf_host
                    && let Some(ip) = resolve_trycloudflare_doh(&default_client, host).await
                    && let Ok(pinned) = pair_http_client(Some((host, ip)))
                {
                    active_client = pinned;
                    doh_pinned = true;
                }
                if attempt < retry_delays.len() {
                    sleep(retry_delays[attempt]).await;
                    continue;
                }
                return Err("Could not reach pairing endpoint".into());
            }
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

pub fn pair_device(endpoint: &str, invite_code: &str, device_name: &str) -> String {
    let run = || {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Could not start pairing runtime".to_string())?
            .block_on(pair(endpoint, invite_code, device_name))
    };
    let result = if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| scope.spawn(run).join())
            .unwrap_or_else(|_| Err("Pairing failed".into()))
    } else {
        run()
    };
    match result {
        Ok(response) => json!({"ok": true, "device_id": response.device_id, "bearer_token": response.bearer_token,
            "allow_write": response.allow_write, "allow_approvals": response.allow_approvals}),
        Err(error) => json!({"ok": false, "error": error}),
    }.to_string()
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
        let (a, b) = duplex(8192);
        let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        let shared = engine.shared.clone();
        let task = tokio::spawn(async move {
            let mut backoff = BackoffPolicy::seeded(2);
            shared.exchange(0, client, &mut backoff, &*bootstrap).await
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
            Box::pin(async move { gate.wait_for(Option::is_some).await.ok()?.clone() })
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
        assert!(ui(&engine)["last_error"].is_null());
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
            let result = shared
                .exchange(0, client, &mut backoff, &*no_bootstrap())
                .await;
            assert_eq!(backoff.attempt(), 0);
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
    async fn pair_retries_transient_530_then_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let responses = [
                "HTTP/1.1 530 Origin DNS Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
                "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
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
            for resp in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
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
        assert_eq!(err, "Pairing rejected (HTTP 401)");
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
