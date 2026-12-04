use std::{
    net::Ipv4Addr,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use chat_protocol::{PROTOCOL_VERSION, SubscribeTarget, WsClientMsg, WsServerMsg};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::{Builder, Runtime},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, interval_at, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async,
    tungstenite::{
        Error as WsError, Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};
use url::{Host, Url};

use crate::{
    reconnect::{BackoffPolicy, DisconnectReason, should_retry},
    state::{ConnectionStatus, MobileStateStore},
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

type Notify = Arc<dyn Fn(u64) + Send + Sync>;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

fn classify_error(error: WsError) -> DisconnectReason {
    match error {
        WsError::Http(response) if matches!(response.status().as_u16(), 401 | 403) => {
            DisconnectReason::AuthRevoked
        }
        // tokio-rustls wraps certificate validation failures in io::Error.
        WsError::Io(ref e) if e.kind() == std::io::ErrorKind::InvalidData => {
            DisconnectReason::TlsError
        }
        WsError::Tls(_) => DisconnectReason::TlsError,
        WsError::AlreadyClosed | WsError::ConnectionClosed => DisconnectReason::ServerClose,
        _ => DisconnectReason::TransientNetwork,
    }
}

fn decode(
    frame: Option<Result<Message, WsError>>,
) -> Result<Option<WsServerMsg>, DisconnectReason> {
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
        _ => return Ok(None),
    };
    let msg = serde_json::from_slice(data).map_err(|_| DisconnectReason::ServerClose)?;
    if matches!(&msg, WsServerMsg::Error { code, .. } if matches!(code.as_str(), "auth_revoked" | "unauthorized"))
    {
        return Err(DisconnectReason::AuthRevoked);
    }
    Ok(Some(msg))
}

async fn send(
    socket: &mut WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
    msg: WsClientMsg,
) -> Result<(), DisconnectReason> {
    let json = serde_json::to_string(&msg).map_err(|_| DisconnectReason::ServerClose)?;
    timeout(HANDSHAKE_TIMEOUT, socket.send(Message::Text(json.into())))
        .await
        .map_err(|_| DisconnectReason::TransientNetwork)?
        .map_err(classify_error)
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
    on_change: Notify,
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

    async fn session(
        &self,
        generation: u64,
        ws_url: &str,
        auth: &HeaderValue,
        policy: &mut BackoffPolicy,
    ) -> Result<(), DisconnectReason> {
        let mut request = ws_url.into_client_request().map_err(classify_error)?;
        request.headers_mut().insert(AUTHORIZATION, auth.clone());
        let (socket, _) = timeout(HANDSHAKE_TIMEOUT, connect_async(request))
            .await
            .map_err(|_| DisconnectReason::TransientNetwork)?
            .map_err(classify_error)?;
        self.exchange(generation, socket, policy).await
    }

    async fn exchange(
        &self,
        generation: u64,
        mut socket: WebSocketStream<impl AsyncRead + AsyncWrite + Unpin>,
        policy: &mut BackoffPolicy,
    ) -> Result<(), DisconnectReason> {
        let hello = timeout(HANDSHAKE_TIMEOUT, async {
            loop {
                match decode(socket.next().await)? {
                    Some(
                        msg @ WsServerMsg::Hello {
                            v: PROTOCOL_VERSION,
                            ..
                        },
                    ) => return Ok(msg),
                    Some(_) => return Err(DisconnectReason::ServerClose),
                    None => continue,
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
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut idle_deadline = Instant::now() + IDLE_TIMEOUT;
        loop {
            tokio::select! {
                frame = socket.next() => {
                    if let Some(msg) = decode(frame)? {
                        let targets = self.current(generation, |_| self.state.apply_server_msg(msg))?;
                        subscribe(&mut socket, targets).await?;
                    }
                    idle_deadline = Instant::now() + IDLE_TIMEOUT;
                }
                cmd = commands.recv() => {
                    send(&mut socket, cmd.ok_or(DisconnectReason::ManualDisconnect)?).await?;
                }
                changed = selected.changed() => {
                    changed.map_err(|_| DisconnectReason::ManualDisconnect)?;
                    let targets = self.current(generation, |_| self.state.subscriptions_for_reconnect())?;
                    let next = targets.first().map(|t| t.thread_id.clone());
                    if next != subscribed {
                        if let Some(id) = subscribed.take() {
                            send(&mut socket, WsClientMsg::Unsubscribe { thread_ids: vec![id] }).await?;
                        }
                        subscribed = next;
                        subscribe(&mut socket, targets).await?;
                    }
                }
                _ = ping.tick() => {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                    send(&mut socket, WsClientMsg::Ping { ts }).await?;
                }
                _ = sleep_until(idle_deadline) => return Err(DisconnectReason::TransientNetwork),
            }
        }
    }

    async fn reconnect(&self, generation: u64, ws_url: String, auth: HeaderValue) {
        let mut policy = BackoffPolicy::default();
        loop {
            let Err(reason) = self.session(generation, &ws_url, &auth, &mut policy).await else {
                return;
            };
            let delay = should_retry(reason).then(|| policy.next_delay_ms());
            let status = match (reason, delay) {
                (_, Some(retry_in_ms)) => ConnectionStatus::Reconnecting {
                    attempt: policy.attempt(),
                    retry_in_ms,
                },
                (DisconnectReason::AuthRevoked, _) => ConnectionStatus::AuthRevoked,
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
            sleep(Duration::from_millis(ms)).await;
        }
    }
}

pub struct MobileCoreEngine {
    runtime: Mutex<Option<Runtime>>,
    shared: Arc<Shared>,
}

impl MobileCoreEngine {
    pub fn new(on_change: Notify) -> Result<Self, String> {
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
                self.shared.state.begin_connection(urls.http_base);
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
                        _ = shared.reconnect(generation, urls.ws_url, auth) => {}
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

    pub fn send_command_json(&self, json: &str) -> Result<(), String> {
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

async fn pair(
    endpoint: &str,
    invite_code: &str,
    device_name: &str,
) -> Result<PairResponse, String> {
    let urls = validate_endpoint_url(endpoint)?;
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HANDSHAKE_TIMEOUT)
        .build()
        .map_err(|_| "Could not initialize secure HTTP")?;
    let response = client
        .post(format!("{}/api/remote/pair", urls.http_base))
        .json(&json!({ "code": invite_code, "device_name": device_name }))
        .send()
        .await
        .map_err(|_| "Could not reach pairing endpoint")?;
    if !response.status().is_success() {
        return Err(format!(
            "Pairing rejected (HTTP {})",
            response.status().as_u16()
        ));
    }
    response
        .json()
        .await
        .map_err(|_| "Invalid pairing response".into())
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
    use serde_json::Value;
    use tokio::io::{DuplexStream, duplex};
    use tokio_tungstenite::tungstenite::{http::Response, protocol::Role};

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
        let tls_error = std::io::Error::from(std::io::ErrorKind::InvalidData);
        assert_eq!(
            classify_error(WsError::Io(tls_error)),
            DisconnectReason::TlsError
        );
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
            let result = shared.exchange(0, client, &mut backoff).await;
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
}
