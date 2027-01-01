#[path = "../src/remote/mod.rs"]
mod remote;
#[allow(dead_code)]
#[path = "../src/harness/mod.rs"]
mod harness;

use axum::{
    Extension,
    extract::{ConnectInfo, ws::WebSocket},
    serve::Listener,
};
use chat_protocol::*;
use futures_util::{SinkExt, StreamExt};
use remote::{
    AuthenticatedDevice, BridgeFuture, REMOTE_CONFIG_FILE, RemoteAuthStore, RemoteBridge,
    RemoteConfig, RemoteGateway,
    auth::{AuthError, MAX_ENTRIES, PairedCredentials, RateLimiter},
    build_remote_router,
    router::{DeviceScopes, ProxiedBy, patch_device_scopes},
};
use serde_json::{Value, json};
use std::{
    future::pending,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    sync::{Barrier, broadcast, mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{client_async, tungstenite::client::IntoClientRequest};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

const PRIVATE: &str = "fixture-private-field-canary";

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!("nocap-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn thread(id: &str) -> HarnessThreadSummary {
    HarnessThreadSummary {
        thread_id: id.into(),
        native_resume_id: None,
        provider: Provider::Codex,
        title: id.into(),
        cwd: None,
        status: ThreadRunStatus::Idle,
        active_turn_id: None,
        settings: ProviderSettings::default_for(Provider::Codex),
        pending_approval_count: 0,
        epoch: "epoch".into(),
        last_seq: 1,
        last_completed_seq: None, last_completed_turn_id: None,
        updated_at: "now".into(),
        model: None,
        last_error: None,
        remote_shared: id == "shared",
        api_credit_route: None,
        parent_thread_id: None,
        interrupted_reason: None,
        native_synced_at: None,
        native_synced_message_count: None,
        detached_from_native: false,
        cli_sessions: vec![], checkout_root: None,
    }
}

#[derive(Default)]
struct Spy {
    calls: AtomicUsize,
    create_options: Mutex<Option<(Option<ContinueFrom>, bool)>>,
    /// The device the gateway named for the last mutation.
    acted_for: Mutex<Option<AuthenticatedDevice>>,
    /// Close a revoked socket the way the real bridge does, instead of ignoring it.
    announces_revocation: AtomicBool,
}

impl Spy {
    fn called(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn acting(&self, device: AuthenticatedDevice) {
        self.called();
        *self.acted_for.lock().unwrap() = Some(device);
    }
    fn acted_for(&self) -> AuthenticatedDevice {
        self.acted_for.lock().unwrap().clone().unwrap()
    }
}

impl RemoteBridge for Spy {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        self.called();
        Box::pin(async { Vec::new() })
    }
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        self.called();
        Box::pin(async {
            vec![CookOrderProjection {
                rank: 1,
                account_id: "alias".into(),
                provider: Provider::Codex,
                label: "Work".into(),
                tier_label: "tier".into(),
                urgency: "normal".into(),
                session_remaining: Some(44.0),
                session_5h_mode: None,
                weekly_remaining: None,
                headline: "Ready".into(),
                is_active_local: true,
            }]
        })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        self.called();
        Box::pin(async { vec![thread("shared"), thread(PRIVATE)] })
    }
    fn get_snapshot(&self, id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        self.called();
        Box::pin(async move {
            Some(ThreadSnapshot {
                thread: thread(&id),
                items: vec![],
                pending_approvals: vec![],
                latest_diff: None,
                latest_plan: vec![],
                token_usage: None,
                rate_limit: None, account_switched: false,
                epoch: "epoch".into(),
                seq: 1,
            })
        })
    }
    fn recent_sessions(&self) -> BridgeFuture<'_, Vec<RemoteRecentSession>> {
        self.called();
        Box::pin(async {
            vec![RemoteRecentSession {
                id: "native-1".into(),
                provider: Provider::Claude,
                title: "Fix the flaky test".into(),
                cwd: Some("/work/app".into()),
                project: Some("app".into()),
                model: Some("opus".into()),
                updated_at: Some("2026-12-05T00:00:00+00:00".into()),
                resume_id: "session-1".into(),
                cli_resumable: true,
                message_count: 4,
                preview: None,
                status: "idle".into(),
                turn_completed: true,
                live_activity: None,
                revision: 0,
            }]
        })
    }
    fn recent_cwds(&self) -> BridgeFuture<'_, Vec<RecentWorkspace>> {
        self.called();
        Box::pin(async {
            vec![RecentWorkspace {
                path: "/work/app".into(),
                project: "app".into(),
                provider: Provider::Claude,
            }]
        })
    }
    fn session_transcript<'a>(
        &'a self,
        provider: Provider,
        id: &'a str,
    ) -> BridgeFuture<'a, Result<RemoteSessionTranscript, String>> {
        self.called();
        Box::pin(async move {
            // "worker" stands in for a session the desktop keeps private.
            if provider != Provider::Claude || id != "native-1" {
                return Err(if id == "worker" { PRIVATE } else { "not_found" }.into());
            }
            Ok(RemoteSessionTranscript {
                id: id.into(),
                provider,
                title: "Fix the flaky test".into(),
                cwd: Some("/work/app".into()),
                project: Some("app".into()),
                cli_resumable: false,
                status: "idle".into(),
                turn_completed: true,
                active_run: false,
                live_activity: None,
                updated_at: Some("2026-12-05T00:00:00+00:00".into()),
                revision: 1,
                latest_plan: vec![],
                items: vec![ChatItem {
                    id: "native-1-0".into(),
                    turn_id: None,
                    role: ChatRole::User,
                    kind: ChatItemKind::Message,
                    text: "why does it flake?".into(),
                    title: None,
                    status: None,
                    tool_name: None,
                    command: None,
                    cwd: None,
                    diff: None,
                    parent_tool_use_id: None,
                    plan_steps: vec![],
                    metadata: Value::Null,
                    timestamp: "2026-12-05T00:00:00+00:00".into(),
                }],
            })
        })
    }
    fn close_thread<'a>(
        &'a self,
        device: AuthenticatedDevice,
        thread_id: &'a str,
    ) -> BridgeFuture<'a, Result<(), String>> {
        self.acting(device);
        Box::pin(async move {
            if thread_id == "shared" {
                Ok(())
            } else {
                Err("thread_not_found".into())
            }
        })
    }
    fn create_thread(
        &self,
        device: AuthenticatedDevice,
        _: Provider,
        _: Option<String>,
        _: Option<String>,
        settings: Option<ProviderSettings>,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        // Stands in for the harness policy: settings are refused without the approvals scope.
        let refused = settings.is_some() && !device.allow_approvals;
        self.acting(device);
        Box::pin(async move {
            if refused {
                Err("approval_scope_required".into())
            } else {
                Ok(thread("shared"))
            }
        })
    }
    fn create_thread_from_request(
        &self, device: AuthenticatedDevice, request: remote::router::Create,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        *self.create_options.lock().unwrap() = Some((request.continue_from, request.create_worktree));
        self.create_thread(device, request.provider, request.cwd, request.resume_id,
            request.settings, request.initial_prompt, request.command_id)
    }
    fn send_turn(
        &self,
        device: AuthenticatedDevice,
        _: String,
        _: String,
        _: Option<ProviderSettings>,
        _: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        self.acting(device);
        Box::pin(async { Ok(Some("turn".into())) })
    }
    fn steer_turn(
        &self,
        device: AuthenticatedDevice,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.acting(device);
        Box::pin(async { Ok(()) })
    }
    fn interrupt_turn(
        &self,
        device: AuthenticatedDevice,
        _: String,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.acting(device);
        Box::pin(async { Err(PRIVATE.into()) })
    }
    fn resolve_approval(
        &self,
        device: AuthenticatedDevice,
        _: String,
        _: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.acting(device);
        Box::pin(async { Ok(()) })
    }
    fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> {
        self.called();
        Box::pin(async { Ok(PRIVATE.into()) })
    }
    fn handle_ws(
        &self,
        mut socket: WebSocket,
        device: AuthenticatedDevice,
        mut rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        use axum::extract::ws::{CloseFrame, Message};
        Box::pin(async move {
            self.called();
            socket
                .send(Message::Text(device.device_id.clone().into()))
                .await
                .unwrap();
            if self.announces_revocation.load(Ordering::SeqCst) {
                while rx.recv().await.is_ok_and(|id| id != device.device_id) {}
                let frame = CloseFrame {
                    code: 4401,
                    reason: "auth_revoked".into(),
                };
                drop(socket.send(Message::Close(Some(frame))).await);
                return;
            }
            // Deliberately ignore revocations here to exercise gateway-owned cancellation.
            while socket.recv().await.is_some() {}
        })
    }
}

struct MemoryListener(mpsc::Receiver<DuplexStream>);

impl Listener for MemoryListener {
    type Io = DuplexStream;
    type Addr = ();
    async fn accept(&mut self) -> (Self::Io, ()) {
        match self.0.recv().await {
            Some(io) => (io, ()),
            None => pending().await,
        }
    }
    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

const PEER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345);

struct App {
    auth: RemoteAuthStore,
    spy: Arc<Spy>,
    connections: mpsc::Sender<DuplexStream>,
    shutdown: watch::Sender<bool>,
    server: JoinHandle<()>,
}

struct Reply {
    status: u16,
    headers: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

impl App {
    fn new() -> Self {
        Self::serving(|auth, spy| build_remote_router(auth, spy))
    }

    /// The remote listener as the gateway builds it behind a managed tunnel.
    fn proxied(by: ProxiedBy) -> Self {
        Self::serving(move |auth, spy| build_remote_router(auth, spy).layer(Extension(by)))
    }

    /// The desktop's own device administration. The desktop mounts this handler on
    /// its local router, never on the remote listener.
    fn desktop_admin() -> Self {
        use axum::{Json, extract::Path, routing::patch};
        Self::serving(|auth, _| {
            let edit = move |Path(id): Path<String>, Json(scopes): Json<DeviceScopes>| {
                patch_device_scopes(auth.clone(), id, scopes)
            };
            axum::Router::new().route("/api/remote/devices/{device_id}", patch(edit))
        })
    }

    fn serving(build: impl FnOnce(RemoteAuthStore, Arc<Spy>) -> axum::Router) -> Self {
        let auth = RemoteAuthStore::new();
        let spy = Arc::new(Spy::default());
        let (shutdown, stopped) = watch::channel(false);
        let router = build(auth.clone(), spy.clone())
            .layer(Extension(ConnectInfo(PEER)))
            .layer(Extension(stopped));
        let (connections, rx) = mpsc::channel(8);
        let server =
            tokio::spawn(async move { axum::serve(MemoryListener(rx), router).await.unwrap() });
        Self {
            auth,
            spy,
            connections,
            shutdown,
            server,
        }
    }

    async fn connect(&self) -> DuplexStream {
        let (client, server) = duplex(64 * 1024);
        self.connections.send(server).await.unwrap();
        client
    }

    async fn open_ws(&self, device: &PairedCredentials) -> WebSocketStream<DuplexStream> {
        let mut request = "ws://fixture.invalid/ws/chat".into_client_request().unwrap();
        let value = format!("Bearer {}", device.bearer_token).parse().unwrap();
        request.headers_mut().insert("Authorization", value);
        let (mut ws, _) = client_async(request, self.connect().await).await.unwrap();
        let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(first.as_str(), device.device_id);
        ws
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Reply {
        let mut client = self.connect().await;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: fixture.invalid\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (key, value) in headers {
            request.push_str(&format!("{key}: {value}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(body);
        client.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        timeout(Duration::from_secs(3), client.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        Reply {
            status,
            headers: headers.to_ascii_lowercase(),
            body: body.to_owned(),
        }
    }

    fn pair(&self, write: bool, approvals: bool) -> PairedCredentials {
        let invite = self
            .auth
            .create_invite("https://fixture.invalid", 60, write, approvals);
        self.auth
            .redeem_invite(&invite.code, "fixture device")
            .unwrap()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invite_has_one_winner_across_sixteen_concurrent_redeemers() {
    let auth = RemoteAuthStore::new();
    let invite = auth.create_invite("https://fixture.invalid", 60, true, false);
    let start = Arc::new(Barrier::new(16));
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (auth, start, code) = (auth.clone(), start.clone(), invite.code.clone());
        tasks.push(tokio::spawn(async move {
            start.wait().await;
            auth.redeem_invite(&code, "fixture device")
        }));
    }
    let mut winners = 0;
    let mut rejected = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(_) => winners += 1,
            Err(AuthError::Unauthorized) => rejected += 1,
            Err(err) => panic!("unexpected error {err}"),
        }
    }
    assert_eq!((winners, rejected), (1, 15));
    assert_eq!(auth.devices().len(), 1);
}

#[test]
fn new_pairing_invalidates_the_previous_unredeemed_invite() {
    let auth = RemoteAuthStore::new();
    let first = auth.create_invite("https://fixture.invalid", 60, true, true);
    let replacement = auth.create_invite("https://fixture.invalid", 60, false, false);
    assert!(matches!(
        auth.redeem_invite(&first.code, "old QR"),
        Err(AuthError::Unauthorized)
    ));
    let paired = auth.redeem_invite(&replacement.code, "new QR").unwrap();
    let device = auth.device(&paired.device_id).unwrap();
    assert!(!device.allow_write && !device.allow_approvals);
}

#[tokio::test]
async fn same_client_can_retry_a_lost_pairing_response() {
    let app = App::new();
    let invite = app.auth.create_invite("https://fixture.invalid", 300, true, false);
    let pair = async |name: &str, nonce: &str| {
        let body = json!({"device_name":name, "code":invite.code, "client_nonce":nonce}).to_string();
        app.request("POST", "/api/remote/pair", &[], &body).await
    };
    let nonce = "synthetic-nonce-1";
    let first = pair("phone", nonce).await;
    assert_eq!(first.status, 200);
    assert_eq!(pair("phone", "synthetic-nonce-2").await.status, 401);
    assert_eq!(pair("other", nonce).await.status, 401);
    let retry = pair("phone", nonce).await;
    assert_eq!(retry.status, 200);
    assert_eq!(first.json(), retry.json());
    assert_eq!(app.auth.devices().len(), 1);
    assert!(app.auth.revoke_device(first.json()["device_id"].as_str().unwrap()));
    assert_eq!(pair("phone", nonce).await.status, 401);
}

fn replacement_proof(code: &str, old_id: &str, bearer: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut bytes = b"nocap pairing replace v1".to_vec();
    bytes.extend(Sha256::digest(code.as_bytes()));
    bytes.extend(old_id.as_bytes());
    bytes.extend(Sha256::digest(bearer.as_bytes()));
    format!("{:x}", Sha256::digest(bytes))
}

#[tokio::test]
async fn replacing_a_device_rotates_the_grant_closes_its_socket_and_allows_a_retry() {
    let app = App::new();
    app.spy.announces_revocation.store(true, Ordering::SeqCst);
    let old = app.pair(true, false);
    let mut ws = app.open_ws(&old).await;
    let mut revoked = app.auth.subscribe_revocations();
    let invite = app.auth.create_invite("https://rotated.invalid", 60, false, true);
    let request = json!({
        "code": invite.code, "device_name": "fixture device", "client_nonce": "synthetic-nonce-1",
        "replace_device_id": old.device_id,
        "replace_proof": replacement_proof(&invite.code, &old.device_id, &old.bearer_token),
    }).to_string();
    let first = app.request("POST", "/api/remote/pair", &[], &request).await;
    assert_eq!(first.status, 200);
    assert!(!first.body.contains(&old.bearer_token));
    let issued = first.json();
    let header = format!("Bearer {}", issued["bearer_token"].as_str().unwrap());
    let new = app.auth.verify_bearer(&[&header]).unwrap();
    assert_eq!(issued["device_id"], new.device_id);
    assert_ne!(old.device_id, new.device_id);
    assert!(!new.allow_write && new.allow_approvals);
    assert_eq!(
        app.auth.verify_bearer(&[&format!("Bearer {}", old.bearer_token)]),
        Err(AuthError::Unauthorized)
    );
    assert_eq!(revoked.try_recv().unwrap(), old.device_id);
    let close = timeout(Duration::from_secs(1), ws.next()).await.unwrap();
    assert!(matches!(close, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 4401));
    let retry = app.request("POST", "/api/remote/pair", &[], &request).await;
    assert_eq!(retry.status, 200);
    assert!(issued == retry.json());
    assert!(matches!(revoked.try_recv(), Err(broadcast::error::TryRecvError::Empty)));
    let devices = app.auth.devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, new.device_id);
    assert!(!devices[0].connected);
}

#[test]
fn unproven_replacements_pair_independently_and_leave_the_old_grant_active() {
    let auth = RemoteAuthStore::new();
    let invite = auth.create_invite("https://fixture.invalid", 60, true, false);
    let old = auth.redeem_invite(&invite.code, "same name").unwrap();
    let mut revoked = auth.subscribe_revocations();
    for id in [old.device_id.as_str(), "unknown"] {
        let invite = auth.create_invite("https://fixture.invalid", 60, false, true);
        let proof = replacement_proof(&invite.code, id, "unrelated fixture bearer");
        let new = auth.redeem_invite_with_options(&invite.code, "same name", None, Some((id, &proof))).unwrap();
        assert_ne!(new.device_id, old.device_id);
        assert!(!auth.verify_bearer(&[&format!("Bearer {}", new.bearer_token)]).unwrap().allow_write);
    }
    assert_eq!(auth.devices().len(), 3);
    assert!(auth.verify_bearer(&[&format!("Bearer {}", old.bearer_token)]).unwrap().allow_write);
    assert!(matches!(revoked.try_recv(), Err(broadcast::error::TryRecvError::Empty)));
}

#[test]
fn connection_guards_count_each_socket_independently() {
    let auth = RemoteAuthStore::new();
    let invite = auth.create_invite("https://fixture.invalid", 60, false, false);
    let id = auth.redeem_invite(&invite.code, "device").unwrap().device_id;
    assert!(!auth.devices()[0].connected);
    let a = auth.track_ws_connection(&id);
    assert!(auth.devices()[0].connected);
    let b = auth.track_ws_connection(&id);
    assert!(auth.update_device_scopes(&id, Some(true), None).unwrap().connected);
    drop(a);
    assert!(auth.devices()[0].connected);
    drop(b);
    assert!(!auth.devices()[0].connected);
}

#[tokio::test]
async fn a_remote_upgrade_tracks_presence_until_the_peer_disconnects() {
    let app = App::new();
    let device = app.pair(false, false);
    assert!(!app.auth.devices()[0].connected);
    let ws = app.open_ws(&device).await;
    assert!(app.auth.devices()[0].connected);
    drop(ws);
    eventually("the disconnected peer is offline", || !app.auth.devices()[0].connected).await;
}

#[tokio::test]
async fn slow_cook_order_allows_hello_and_pong_preempts_stream_replay() {
    use axum::{Router, extract::WebSocketUpgrade, routing::get};
    use std::{fs, os::unix::fs::PermissionsExt};

    let fixture = Fixture::new();
    let cli = fixture.0.join("agy");
    fs::write(&cli, "#!/bin/sh\n[ \"$1\" = models ] && exit 0\necho '{\"event\":\"init\"}'\nexec cat >/dev/null\n").unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let missing = fixture.0.join("missing");
    let manager = harness::HarnessManager::with_binaries(&missing, &missing, cli)
        .with_workspace_home(fixture.0.clone());
    manager.probe_capabilities().await;
    let thread = manager.create_thread(Provider::Antigravity, None, None, None, None, "create").await.unwrap();
    let (ready, cook) = watch::channel(None);
    let m = manager.clone();
    let app = App::serving(move |_, _| {
        Router::new().route("/", get(move |upgrade: WebSocketUpgrade| {
            let (m, mut cook) = (m.clone(), cook.clone());
            async move {
                upgrade.on_upgrade(move |socket| harness::ws::serve_ws(socket, m, async move {
                    cook.wait_for(Option::is_some).await.unwrap().clone().unwrap()
                }, None))
            }
        }))
    });
    let (mut ws, _) = client_async("ws://fixture.invalid/", app.connect().await).await.unwrap();
    async fn recv(ws: &mut WebSocketStream<DuplexStream>) -> WsServerMsg {
        let frame = ws.next().await.unwrap().unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }
    let hello = timeout(Duration::from_secs(2), recv(&mut ws)).await.unwrap();
    assert!(matches!(hello, WsServerMsg::Hello { cook_order, .. } if cook_order.is_empty()));
    let order = app.spy.cook_order().await;
    ready.send(Some(order.clone())).unwrap();
    assert_eq!(timeout(Duration::from_secs(2), recv(&mut ws)).await.unwrap(), WsServerMsg::CookOrderUpdated { cook_order: order });

    // A 64 KiB duplex transport holds only a few of these frames. Leave the
    // writer backpressured with hundreds more events ready behind them.
    for _ in 0..512 {
        manager.publish_event(&thread.thread_id, None, HarnessEventPayload::DiffUpdated { diff: "x".repeat(8192) });
    }
    let subscribe = json!({"op":"subscribe","targets":[{
        "thread_id":thread.thread_id, "epoch":thread.epoch, "after_seq":thread.last_seq
    }]});
    ws.send(Message::Text(subscribe.to_string().into())).await.unwrap();
    assert!(matches!(recv(&mut ws).await, WsServerMsg::Event { .. }));
    ws.send(Message::Text(r#"{"op":"ping","ts":42}"#.into())).await.unwrap();
    timeout(Duration::from_secs(4), async {
        for _ in 0..16 {
            match recv(&mut ws).await {
                WsServerMsg::Pong { ts: 42 } => return,
                WsServerMsg::Event { .. } => {}
                other => panic!("unexpected frame during replay: {other:?}"),
            }
        }
        panic!("pong queued behind streaming events");
    }).await.unwrap();
    drop(ws);
    manager.shutdown().await;
}

#[tokio::test]
async fn expired_invite_is_rejected() {
    let auth = RemoteAuthStore::new();
    let invite = auth.create_invite("https://fixture.invalid", 1, true, true);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(matches!(
        auth.redeem_invite(&invite.code, "fixture device"),
        Err(AuthError::Unauthorized)
    ));
    assert!(auth.devices().is_empty());
}

const ROUTES: &[(&str, &str)] = &[
    ("GET", "/api/remote/health"),
    ("GET", "/api/remote/bootstrap"),
    ("GET", "/api/remote/sessions"),
    ("GET", "/api/remote/sessions/claude/native-1"),
    ("GET", "/api/remote/threads"),
    ("POST", "/api/remote/threads"),
    ("GET", "/api/remote/threads/shared"),
    ("DELETE", "/api/remote/threads/shared"),
    ("POST", "/api/remote/threads/shared/turns"),
    ("POST", "/api/remote/threads/shared/steer"),
    ("POST", "/api/remote/threads/shared/interrupt"),
    ("POST", "/api/remote/approvals/review"),
    ("POST", "/api/remote/accounts/activate-codex"),
    ("GET", "/ws/chat"),
];

#[tokio::test]
async fn every_protected_route_rejects_bad_auth_before_dispatch() {
    let app = App::new();
    let active = app.pair(true, true);
    let revoked = app.pair(true, true);
    let mut revocations = app.auth.subscribe_revocations();
    let revoked_header = format!("Bearer {}", revoked.bearer_token);
    assert!(app.auth.verify_bearer(&[&revoked_header]).is_ok());
    assert!(app.auth.revoke_device(&revoked.device_id));
    assert_eq!(revocations.try_recv().unwrap(), revoked.device_id);
    assert_eq!(
        app.auth.verify_bearer(&[&revoked_header]),
        Err(AuthError::Unauthorized)
    );
    let valid = format!("Bearer {}", active.bearer_token);
    let bad_scheme = format!("bearer {}", active.bearer_token);
    let wrong = format!("Bearer ncp_{}.{}", active.device_id, "A".repeat(43));
    let unknown = format!("Bearer ncp_{}.{}", "B".repeat(22), "A".repeat(43));
    let too_long = format!("Bearer {}", "A".repeat(513));
    let joined = format!("{valid}, {valid}");
    let cases: &[&[&str]] = &[
        &[],
        &[""],
        &["Bearer"],
        &[&bad_scheme],
        &[&joined],
        &[&valid, &valid],
        &[&wrong],
        &[&unknown],
        &[&too_long],
        &[&revoked_header],
    ];
    for values in cases {
        assert_eq!(app.auth.verify_bearer(values), Err(AuthError::Unauthorized));
        let headers: Vec<_> = values.iter().map(|&v| ("Authorization", v)).collect();
        for &(method, path) in ROUTES {
            let response = app.request(method, path, &headers, "{").await;
            assert_eq!(response.status, 401, "{method} {path}");
            assert_eq!(response.json(), json!({"error":"unauthorized"}));
        }
    }

    let path = format!("/api/remote/bootstrap?access_token={}", active.bearer_token);
    let response = app
        .request(
            "GET",
            &path,
            &[("Cookie", &valid), ("X-Forwarded-For", "127.0.0.1")],
            "",
        )
        .await;
    assert_eq!(response.status, 401);
    assert_eq!(app.spy.count(), 0);
}

#[tokio::test]
async fn scopes_apply_before_body_decoding_and_approval_is_independent() {
    let app = App::new();
    let readonly = format!("Bearer {}", app.pair(false, false).bearer_token);
    let write = format!("Bearer {}", app.pair(true, false).bearer_token);
    let approve = format!("Bearer {}", app.pair(false, true).bearer_token);
    for &(method, path) in ROUTES
        .iter()
        .filter(|(method, _)| matches!(*method, "POST" | "DELETE"))
    {
        let response = app
            .request(method, path, &[("Authorization", &readonly)], "{")
            .await;
        assert_eq!(response.status, 403, "{method} {path}");
        let other_scope = if path.contains("/approvals/") {
            &write
        } else {
            &approve
        };
        assert_eq!(
            app.request(method, path, &[("Authorization", other_scope)], "{")
                .await
                .status,
            403
        );
    }
    assert_eq!(app.spy.count(), 0);
    assert_eq!(
        app.request(
            "GET",
            "/api/remote/threads",
            &[("Authorization", &readonly)],
            ""
        )
        .await
        .status,
        200
    );
    assert_eq!(
        app.request(
            "POST",
            "/api/remote/approvals/review",
            &[("Authorization", &approve)],
            r#"{"decision":"decline"}"#
        )
        .await
        .status,
        200
    );
    assert_eq!(app.spy.count(), 2);
}

#[tokio::test]
async fn public_projection_and_command_responses_are_scoped() {
    let app = App::new();
    let bearer = format!("Bearer {}", app.pair(true, true).bearer_token);
    let headers = [("Authorization", bearer.as_str())];
    let bootstrap = app
        .request("GET", "/api/remote/bootstrap", &headers, "")
        .await;
    assert_eq!(bootstrap.status, 200);
    assert!(!bootstrap.body.contains(PRIVATE));
    assert_eq!(bootstrap.json()["threads"].as_array().unwrap().len(), 1);
    assert_eq!(bootstrap.json()["cook_order"][0]["account_id"], "alias");
    assert!(bootstrap.headers.contains("cache-control: no-store"));
    let private_path = format!("/api/remote/threads/{PRIVATE}");
    let snapshot = app.request("GET", &private_path, &headers, "").await;
    assert_eq!(snapshot.status, 404);
    assert!(!snapshot.body.contains(PRIVATE));

    for (method, path, body, status) in [
        ("GET", "/api/remote/health", "", 200),
        ("GET", "/api/remote/threads/shared", "", 200),
        (
            "POST",
            "/api/remote/threads",
            r#"{"provider":"codex","command_id":"c1"}"#,
            200,
        ),
        (
            "POST",
            "/api/remote/threads/shared/turns",
            r#"{"prompt":"fixture","command_id":"c2"}"#,
            200,
        ),
        (
            "POST",
            "/api/remote/threads/shared/steer",
            r#"{"expected_turn_id":"turn","prompt":"fixture","command_id":"c3"}"#,
            200,
        ),
        (
            "POST",
            "/api/remote/threads/shared/interrupt",
            r#"{"turn_id":"turn","command_id":"c4"}"#,
            409,
        ),
        (
            "POST",
            "/api/remote/accounts/activate-codex",
            r#"{"account_id":"alias"}"#,
            200,
        ),
    ] {
        let reply = app.request(method, path, &headers, body).await;
        assert_eq!(reply.status, status, "{path}");
        assert!(!reply.body.contains(PRIVATE));
    }

    let request = json!({"provider":"codex","command_id":"isolate","create_worktree":true,
        "continue_from":{"provider":"claude","session_id":"past"}});
    let reply = app.request("POST", "/api/remote/threads", &headers, &request.to_string()).await;
    assert_eq!(reply.status, 200);
    let (from, isolate) = app.spy.create_options.lock().unwrap().clone().unwrap();
    assert!(isolate);
    let from = from.unwrap();
    assert_eq!((from.provider, from.session_id.as_str()), (Provider::Claude, "past"));

    let invalid = json!({"provider": PRIVATE, "command_id":"c5"}).to_string();
    let reply = app
        .request("POST", "/api/remote/threads", &headers, &invalid)
        .await;
    assert_eq!(reply.status, 422);
    assert!(!reply.body.contains(PRIVATE));
    for path in [
        "/",
        "/index.html",
        "/api/health",
        "/api/discover",
        "/api/oauth/start",
        "/api/remote/devices",
        "/api/refresh",
        "/store.json",
    ] {
        let reply = app.request("GET", path, &headers, "").await;
        assert_eq!(reply.status, 404);
        assert_eq!(reply.json(), json!({"error":"not found"}));
    }
}

#[tokio::test]
async fn nonempty_origins_are_denied_even_with_a_valid_grant_or_invitation() {
    let app = App::new();
    let auth = format!("Bearer {}", app.pair(true, true).bearer_token);
    let invite = app
        .auth
        .create_invite("https://fixture.invalid", 60, false, false);
    let body = json!({"code":invite.code,"device_name":"fixture"}).to_string();
    let headers = [
        ("Authorization", auth.as_str()),
        ("Origin", ""),
        ("Origin", "null"),
    ];
    for &(method, path) in ROUTES.iter().chain(&[("POST", "/api/remote/pair")]) {
        let reply = app.request(method, path, &headers, &body).await;
        assert_eq!(reply.status, 403);
        assert!(!reply.headers.contains("access-control-allow-origin"));
    }
    assert_eq!(app.spy.count(), 0);
    let reply = app.request("POST", "/api/remote/pair", &[], &body).await;
    assert_eq!(reply.status, 200);
    let issued = reply.json();
    assert_eq!(issued.as_object().unwrap().len(), 4);
    assert_eq!(issued["allow_write"], false);
    assert_eq!(issued["allow_approvals"], false);
    let header = format!("Bearer {}", issued["bearer_token"].as_str().unwrap());
    assert_eq!(
        app.auth.verify_bearer(&[&header]).unwrap().device_id,
        issued["device_id"]
    );
    assert_eq!(
        app.request("POST", "/api/remote/pair", &[], &body)
            .await
            .status,
        401
    );
}

#[tokio::test]
async fn pairing_budget_runs_before_json_and_ignores_forwarded_addresses() {
    let app = App::new();
    for i in 1..=6 {
        let addr = format!("192.0.2.{i}");
        let reply = app
            .request(
                "POST",
                "/api/remote/pair",
                &[("X-Forwarded-For", &addr)],
                "{",
            )
            .await;
        assert_eq!(reply.status, if i <= 5 { 400 } else { 429 });
    }
    assert_eq!(app.spy.count(), 0);
}

#[test]
fn rate_limiter_bounds_burst_refills_and_evicts_the_stalest_source() {
    let epoch = Instant::now();
    let period = Duration::from_secs(12);
    let limiter = RateLimiter::new(2, 3, period);
    let ip = |n| IpAddr::V4(Ipv4Addr::from(n));
    assert!(limiter.allow_at(ip(1), epoch));
    assert!(limiter.allow_at(ip(1), epoch));
    assert!(!limiter.allow_at(ip(1), epoch));
    assert!(limiter.allow_at(ip(2), epoch));
    assert!(!limiter.allow_at(ip(3), epoch)); // global
    assert!(!limiter.allow_at(ip(1), epoch + Duration::from_secs(4))); // source
    assert!(limiter.allow_at(ip(1), epoch + Duration::from_secs(6)));
    assert!(limiter.allow_at(ip(3), epoch + period));
    assert!(limiter.allow_at(ip(3), epoch + period));
    assert!(!limiter.allow_at(ip(3), epoch + period));

    let limiter = RateLimiter::new(1, 4096, Duration::from_secs(3600));
    for i in 0..=MAX_ENTRIES as u32 {
        assert!(limiter.allow_at(ip(i), epoch + Duration::from_millis(i.into())));
        assert!(limiter.source_count() <= MAX_ENTRIES);
    }
    let now = epoch + Duration::from_secs(2);
    assert_eq!(limiter.source_count(), MAX_ENTRIES);
    assert!(!limiter.allow_at(ip(1), now));
    assert!(limiter.allow_at(ip(0), now)); // oldest source had been evicted
}

#[tokio::test]
async fn websocket_upgrade_and_live_revocation_use_the_production_router() {
    use tokio_tungstenite::tungstenite::Error;
    let app = App::new();
    let first = app.pair(false, false);
    let second = app.pair(true, true);
    let request = |auth: Option<&PairedCredentials>| {
        let mut request = "ws://fixture.invalid/ws/chat"
            .into_client_request()
            .unwrap();
        if let Some(auth) = auth {
            let value = format!("Bearer {}", auth.bearer_token).parse().unwrap();
            request.headers_mut().insert("Authorization", value);
        }
        request
    };
    let Err(Error::Http(response)) = client_async(request(None), app.connect().await).await else {
        panic!("expected an HTTP authentication rejection");
    };
    assert_eq!(response.status(), 401);
    assert_eq!(app.spy.count(), 0);
    let open = |device| {
        let request = request(Some(device));
        async {
            let (mut ws, response) = client_async(request, app.connect().await).await.unwrap();
            assert_eq!(response.status(), 101);
            let id = ws.next().await.unwrap().unwrap().into_text().unwrap();
            (ws, id)
        }
    };
    let (mut a, id) = open(&first).await;
    assert_eq!(id.as_str(), first.device_id);
    let (mut b, id) = open(&second).await;
    assert_eq!(id.as_str(), second.device_id);
    assert!(app.auth.revoke_device(&first.device_id));
    let closed = timeout(Duration::from_secs(1), a.next()).await.unwrap();
    assert!(closed.is_none_or(|msg| msg.is_err() || msg.unwrap().is_close()));
    let Err(Error::Http(response)) = client_async(request(Some(&first)), app.connect().await).await
    else {
        panic!("expected a revoked device to fail the upgrade");
    };
    assert_eq!(response.status(), 401);
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    b.send(Message::Ping(vec![1, 2, 3].into())).await.unwrap();
    assert!(
        timeout(Duration::from_secs(1), b.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_pong()
    );
    app.shutdown.send_replace(true);
    let closed = timeout(Duration::from_secs(1), b.next()).await.unwrap();
    assert!(closed.is_none_or(|msg| msg.is_err() || msg.unwrap().is_close()));
    assert_eq!(app.spy.count(), 2);
}

#[tokio::test]
async fn default_status_and_errors_never_expose_the_issued_secret() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let gateway = RemoteGateway::default();
    let default = gateway.status();
    assert!(!default.enabled && !default.listening);
    assert_eq!(default.port, 4748);
    assert_eq!(default.bind_address, "127.0.0.1");
    let endpoint = "https://fixture.invalid/mobile?label=A+B&n=1";
    let invite = gateway.auth.create_invite(endpoint, 60, false, true);
    assert_eq!(URL_SAFE_NO_PAD.decode(&invite.invite_id).unwrap().len(), 16);
    assert_eq!(URL_SAFE_NO_PAD.decode(&invite.code).unwrap().len(), 16);
    let uri = url::Url::parse(&invite.pair_uri).unwrap();
    assert_eq!(uri.scheme(), "nocap");
    assert_eq!(uri.host_str(), Some("pair"));
    assert_eq!(
        uri.query_pairs().collect::<Vec<_>>(),
        [
            ("v".into(), "1".into()),
            ("endpoint".into(), endpoint.into()),
            ("code".into(), invite.code.as_str().into())
        ]
    );
    let paired = gateway
        .auth
        .redeem_invite(&invite.code, "fixture device")
        .unwrap();
    let secret = paired
        .bearer_token
        .strip_prefix(&format!("ncp_{}.", paired.device_id))
        .unwrap();
    assert_eq!(URL_SAFE_NO_PAD.decode(secret).unwrap().len(), 32);
    let device = gateway
        .auth
        .verify_bearer(&[&format!("Bearer {}", paired.bearer_token)])
        .unwrap();

    let spy = Arc::new(Spy::default());
    for (addr, port) in [(secret, 4748), ("0.0.0.0", 4748), ("127.0.0.1", 4747)] {
        let error = gateway
            .start(addr.to_owned(), port, spy.clone())
            .await
            .unwrap_err();
        assert!(!error.contains(secret));
    }
    assert!(
        gateway
            .create_pairing(endpoint, false, 60, false, false)
            .await
            .is_err()
    );
    let unredeemed = gateway.auth.create_invite(endpoint, 60, false, false);
    let status = gateway.stop().await;
    assert!(
        gateway
            .auth
            .redeem_invite(&unredeemed.code, "fixture")
            .is_err()
    );
    assert!(!status.enabled && !status.listening);
    assert_eq!(status.devices.len(), 1);
    let err = gateway
        .auth
        .verify_bearer(&[&format!("Bearer {secret}")])
        .unwrap_err();
    for output in [
        serde_json::to_string(&status).unwrap(),
        serde_json::to_string(&invite).unwrap(),
        format!(
            "{invite:?} {status:?} {paired:?} {device:?} {:?} {err:?} {err}",
            gateway.auth
        ),
    ] {
        assert!(!output.contains(secret));
    }
}

#[cfg(unix)]
#[test]
fn private_persistence_round_trip_contains_only_the_digest_and_public_metadata() {
    use sha2::{Digest, Sha256};
    use std::{fs, os::unix::fs::PermissionsExt};
    let fixture = Fixture::new();
    let active_dir = fixture.0.join("active");
    let path = active_dir.join("devices.json");
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let invite = auth.create_invite("https://fixture.invalid", 60, false, true);
    assert!(matches!(
        auth.redeem_invite(&invite.code, "fixture"),
        Err(AuthError::StorageUnavailable)
    ));
    assert!(auth.devices().is_empty());
    fs::create_dir(&active_dir).unwrap();
    let issued = auth.redeem_invite(&invite.code, "fixture device").unwrap();
    let bytes = fs::read_to_string(&path).unwrap();
    let record: Value = serde_json::from_str(&bytes).unwrap();
    let digest: [u8; 32] = Sha256::digest(&issued.bearer_token).into();
    assert_eq!(record[&issued.device_id]["digest"], json!(digest));
    assert!(!bytes.contains(issued.bearer_token.split_once('.').unwrap().1));
    assert!(!bytes.contains(&invite.code));
    assert!(!bytes.contains(&invite.invite_id));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let header = format!("Bearer {}", issued.bearer_token);
    let device = auth.verify_bearer(&[&header]).unwrap();
    assert!(!device.allow_write && device.allow_approvals);
    let other = auth.create_invite("https://fixture.invalid", 60, false, false);
    let removed = auth.redeem_invite(&other.code, "other phone").unwrap();
    assert!(auth.revoke_device(&removed.device_id));
    let offline_dir = fixture.0.join("offline");
    fs::rename(&active_dir, &offline_dir).unwrap();
    let mut rx = auth.subscribe_revocations();
    assert!(!auth.revoke_device(&issued.device_id)); // disk did not acknowledge the change
    assert_eq!(rx.try_recv().unwrap(), issued.device_id);
    assert!(auth.revoke_device(&removed.device_id)); // This removal was already durable.
    assert!(!auth.revoke_device(&issued.device_id));
    assert!(rx.try_recv().is_err());
    assert_eq!(auth.verify_bearer(&[&header]), Err(AuthError::Unauthorized));
    fs::rename(offline_dir, active_dir).unwrap();
    assert!(auth.revoke_device(&issued.device_id));
    assert!(auth.revoke_device(&issued.device_id)); // Retry after a lost response.
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    assert!(auth.revoke_device(&issued.device_id));
    assert!(!RemoteAuthStore::new().revoke_device(&issued.device_id));
    assert_eq!(auth.verify_bearer(&[&header]), Err(AuthError::Unauthorized));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(RemoteAuthStore::with_persistence(&path).is_err());
}

#[test]
fn legacy_and_stale_presence_load_offline_and_live_scopes_persist_offline() {
    let fixture = Fixture::new();
    let path = fixture.0.join("devices.json");
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let invite = auth.create_invite("https://fixture.invalid", 60, false, false);
    let id = auth.redeem_invite(&invite.code, "device").unwrap().device_id;
    drop(auth);
    let read = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
    let mut saved = read();
    for connected in [None, Some(true)] {
        let info = saved[&id]["info"].as_object_mut().unwrap();
        if let Some(value) = connected {
            info.insert("connected".into(), json!(value));
        } else {
            info.remove("connected");
        }
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        let auth = RemoteAuthStore::with_persistence(&path).unwrap();
        assert!(!auth.devices()[0].connected);
        let _guard = auth.track_ws_connection(&id);
        assert!(auth.update_device_scopes(&id, Some(true), None).unwrap().connected);
        assert_eq!(read()[&id]["info"]["connected"], false);
    }
}

#[test]
fn failed_replacement_restores_the_grant_and_leaves_the_invite_redeemable() {
    let fixture = Fixture::new();
    let active = fixture.0.join("active");
    let offline = fixture.0.join("offline");
    std::fs::create_dir(&active).unwrap();
    let path = active.join("devices.json");
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let invite = auth.create_invite("https://fixture.invalid", 60, true, true);
    let old = auth.redeem_invite(&invite.code, "device").unwrap();
    let invite = auth.create_invite("https://rotated.invalid", 60, false, false);
    let proof = replacement_proof(&invite.code, &old.device_id, &old.bearer_token);
    let redeem = || auth.redeem_invite_with_options(
        &invite.code, "device", Some("synthetic-nonce-1"), Some((&old.device_id, &proof))
    );
    let mut revoked = auth.subscribe_revocations();
    std::fs::rename(&active, &offline).unwrap();
    assert!(matches!(redeem(), Err(AuthError::StorageUnavailable)));
    assert_eq!(auth.devices().len(), 1);
    assert_eq!(auth.devices()[0].device_id, old.device_id);
    assert!(matches!(revoked.try_recv(), Err(broadcast::error::TryRecvError::Empty)));
    std::fs::rename(&offline, &active).unwrap();
    let old_header = format!("Bearer {}", old.bearer_token);
    assert!(auth.verify_bearer(&[&old_header]).is_ok());
    let new = redeem().unwrap();
    assert_eq!(revoked.try_recv().unwrap(), old.device_id);
    let reopened = RemoteAuthStore::with_persistence(&path).unwrap();
    assert_eq!(reopened.verify_bearer(&[&old_header]), Err(AuthError::Unauthorized));
    assert_eq!(reopened.devices().len(), 1);
    assert_eq!(reopened.devices()[0].device_id, new.device_id);
}

#[tokio::test]
async fn revocation_cancels_a_write_waiting_for_its_body() {
    let app = App::new();
    let grant = app.pair(true, false);
    let body = r#"{"command_id":"fixture","prompt":"fixture"}"#;
    let headers = format!(
        "POST /api/remote/threads/shared/turns HTTP/1.1\r\nHost: fixture.invalid\r\nAuthorization: Bearer {}\r\nConnection: close\r\nExpect: 100-continue\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        grant.bearer_token,
        body.len()
    );
    let mut client = app.connect().await;
    client.write_all(headers.as_bytes()).await.unwrap();
    // Hyper emits 100 Continue only after the request body is first polled.
    let mut interim = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    timeout(Duration::from_secs(2), client.read_exact(&mut interim))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    assert!(app.auth.revoke_device(&grant.device_id));
    client.write_all(body.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(2), client.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 401 "));
    assert_eq!(app.spy.count(), 0);
}

#[test]
fn tailscale_discovery_parses_synthetic_cli_output() {
    let ip = b"100.64.0.7\n";
    let status = br#"{"Self":{"DNSName":"mac.tailnet.example."}}"#;
    let info = remote::parse_tailscale(ip, status).unwrap();
    assert_eq!(info.ipv4, Ipv4Addr::new(100, 64, 0, 7));
    assert_eq!(info.dns_name.as_deref(), Some("mac.tailnet.example"));
    assert!(remote::parse_tailscale(b"bad address", status).is_none());
    assert!(remote::parse_tailscale(ip, b"invalid json").is_none());
    for status in [
        br#"{"Self":{}}"#.as_slice(),
        br#"{"Self":{"DNSName":"bad/path"}}"#,
    ] {
        assert!(
            remote::parse_tailscale(ip, status)
                .unwrap()
                .dns_name
                .is_none()
        );
    }
}

#[tokio::test]
async fn bootstrap_and_sessions_list_recent_desktop_sessions_for_any_paired_device() {
    let app = App::new();
    let paired = app.pair(false, false);
    let bearer = format!("Bearer {}", paired.bearer_token);
    let headers = [("Authorization", bearer.as_str())];
    let expected = json!([{
        "id": "native-1", "provider": "claude", "title": "Fix the flaky test",
        "cwd": "/work/app", "project": "app", "model": "opus",
        "updated_at": "2026-12-05T00:00:00+00:00", "resume_id": "session-1",
        "cli_resumable": true, "message_count": 4, "status": "idle", "turn_completed": true
    }]);
    let bootstrap = app
        .request("GET", "/api/remote/bootstrap", &headers, "")
        .await;
    assert_eq!(bootstrap.status, 200);
    let body = bootstrap.json();
    assert_eq!(body["recent_sessions"], expected);
    // The folders for the new-chat picker arrive with the same poll.
    assert_eq!(
        body["recent_cwds"],
        json!([{"path": "/work/app", "project": "app", "provider": "claude"}])
    );
    // The device also learns the scopes it holds right now.
    assert_eq!(
        body["device"],
        json!({"device_id": paired.device_id, "allow_write": false, "allow_approvals": false})
    );
    assert_eq!(body["threads"].as_array().unwrap().len(), 1);
    assert!(!bootstrap.body.contains(PRIVATE));
    let sessions = app
        .request("GET", "/api/remote/sessions", &headers, "")
        .await;
    assert_eq!(sessions.status, 200);
    assert_eq!(sessions.json(), expected);
    assert!(sessions.headers.contains("cache-control: no-store"));
    // Listing is a read. Nothing about it can be written.
    let post = app
        .request("POST", "/api/remote/sessions", &headers, "{}")
        .await;
    assert_eq!(post.status, 405);
}

#[tokio::test]
async fn patch_devices_edits_scopes_in_place_on_the_desktop_router() {
    let app = App::desktop_admin();
    let paired = app.pair(true, true);
    let path = format!("/api/remote/devices/{}", paired.device_id);
    let bearer = format!("Bearer {}", paired.bearer_token);

    // One scope can change while the other keeps its value.
    let reply = app
        .request("PATCH", &path, &[], r#"{"allow_approvals":false}"#)
        .await;
    assert_eq!(reply.status, 200);
    let device: RemoteDeviceInfo = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(device.device_id, paired.device_id);
    assert_eq!(device.name, "fixture device");
    assert!(device.allow_write && !device.allow_approvals);
    assert_eq!(reply.json()["connected"], false);
    assert_eq!(reply.json().as_object().unwrap().len(), 6);
    assert!(!reply.body.contains(paired.bearer_token.split_once('.').unwrap().1));
    // The same token now carries the new scopes. No new pairing is needed.
    let now = app.auth.verify_bearer(&[&bearer]).unwrap();
    assert!(now.allow_write && !now.allow_approvals);
    assert_eq!(app.auth.device(&paired.device_id), Some(now));
    assert!(!app.auth.devices()[0].allow_approvals);

    let reply = app
        .request(
            "PATCH",
            &path,
            &[],
            r#"{"allow_write":false,"allow_approvals":true}"#,
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["allow_write"], false);
    assert_eq!(reply.json()["allow_approvals"], true);

    let reply = app
        .request("PATCH", &path, &[], r#"{"allow_write":true}"#)
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["allow_write"], true);
    assert_eq!(reply.json()["allow_approvals"], true);

    for (path, body, status) in [
        (path.as_str(), "{}", 400),
        (path.as_str(), r#"{"allow_write":"yes"}"#, 422),
        (path.as_str(), r#"{"allow_write":true,"name":"renamed"}"#, 422),
        (
            "/api/remote/devices/unknown",
            r#"{"allow_write":true}"#,
            404,
        ),
    ] {
        let reply = app.request("PATCH", path, &[], body).await;
        assert_eq!(reply.status, status, "{body}");
    }
    let unchanged = app.auth.device(&paired.device_id).unwrap();
    assert!(unchanged.allow_write && unchanged.allow_approvals);
    assert_eq!(app.auth.devices().len(), 1);
}

#[tokio::test]
async fn a_scope_edit_reaches_the_device_with_its_next_remote_request() {
    let app = App::new();
    let paired = app.pair(true, true);
    let bearer = format!("Bearer {}", paired.bearer_token);
    let headers = [("Authorization", bearer.as_str())];
    let create = r#"{"provider":"claude","command_id":"c1","settings":{"provider":"claude","permission_mode":"bypassPermissions"}}"#;
    let post = |body: &'static str| app.request("POST", "/api/remote/threads", &headers, body);
    assert_eq!(post(create).await.status, 200);
    assert!(app.spy.acted_for().allow_approvals);

    // The approvals scope is withdrawn: the bridge is told so with the very next
    // request, and its refusal reaches the device as 403 rather than a vague 409.
    app.auth
        .update_device_scopes(&paired.device_id, None, Some(false))
        .unwrap();
    let refused = post(create).await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json(), json!({"error":"approval access required"}));
    let device = app.spy.acted_for();
    assert_eq!(device.device_id, paired.device_id);
    assert!(device.allow_write && !device.allow_approvals);
    assert_eq!(
        post(r#"{"provider":"claude","command_id":"c2"}"#).await.status,
        200
    );
    let approve = app
        .request(
            "POST",
            "/api/remote/approvals/review",
            &headers,
            r#"{"decision":"accept"}"#,
        )
        .await;
    assert_eq!(approve.status, 403);

    // Then the write scope goes too. The route refuses before the bridge is asked.
    app.auth
        .update_device_scopes(&paired.device_id, Some(false), None)
        .unwrap();
    let calls = app.spy.count();
    let refused = post(r#"{"provider":"claude","command_id":"c3"}"#).await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json(), json!({"error":"write access required"}));
    assert_eq!(app.spy.count(), calls);
    let bootstrap = app
        .request("GET", "/api/remote/bootstrap", &headers, "")
        .await;
    assert_eq!(bootstrap.json()["device"]["allow_write"], false);

    // A paired device cannot edit a grant, its own included: the route is desktop-only.
    let path = format!("/api/remote/devices/{}", paired.device_id);
    let reply = app
        .request("PATCH", &path, &headers, r#"{"allow_write":true}"#)
        .await;
    assert_eq!(reply.status, 404);
    assert!(!app.auth.device(&paired.device_id).unwrap().allow_write);
    assert_eq!(
        app.auth
            .update_device_scopes("unknown", Some(true), None)
            .unwrap_err(),
        AuthError::UnknownDevice
    );
}

#[cfg(unix)]
#[test]
fn scope_edits_and_last_seen_persist_and_a_failed_write_never_widens_a_grant() {
    use std::fs;
    let fixture = Fixture::new();
    let active = fixture.0.join("active");
    fs::create_dir(&active).unwrap();
    let path = active.join("devices.json");
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let invite = auth.create_invite("https://fixture.invalid", 60, true, false);
    let issued = auth.redeem_invite(&invite.code, "fixture device").unwrap();
    let header = format!("Bearer {}", issued.bearer_token);
    assert_eq!(auth.devices()[0].last_seen_at, None);

    // Being seen is recorded, and reaches the disk.
    auth.verify_bearer(&[&header]).unwrap();
    let seen = auth.devices()[0].last_seen_at.clone().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(&seen).is_ok());
    let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored[&issued.device_id]["info"]["last_seen_at"], seen);

    let updated = auth
        .update_device_scopes(&issued.device_id, Some(false), Some(true))
        .unwrap();
    assert!(!updated.allow_write && updated.allow_approvals);
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let device = auth.verify_bearer(&[&header]).unwrap();
    assert!(!device.allow_write && device.allow_approvals);
    assert!(auth.devices()[0].last_seen_at.is_some());

    // With the disk gone, a wider grant is refused outright and a narrower one still
    // applies in memory. Neither leaves the device holding more than was intended.
    let offline = fixture.0.join("offline");
    fs::rename(&active, &offline).unwrap();
    assert_eq!(
        auth.update_device_scopes(&issued.device_id, Some(true), Some(false)),
        Err(AuthError::StorageUnavailable)
    );
    let device = auth.device(&issued.device_id).unwrap();
    assert!(!device.allow_write && !device.allow_approvals);
    fs::rename(&offline, &active).unwrap();
    let updated = auth
        .update_device_scopes(&issued.device_id, Some(true), None)
        .unwrap();
    assert!(updated.allow_write && !updated.allow_approvals);
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let device = auth.device(&issued.device_id).unwrap();
    assert!(device.allow_write && !device.allow_approvals);
}

#[tokio::test]
async fn a_revoked_socket_is_closed_with_4401_through_the_production_router() {
    let app = App::new();
    app.spy.announces_revocation.store(true, Ordering::SeqCst);
    let kept = app.pair(true, true);
    let revoked = app.pair(true, true);
    let mut other = app.open_ws(&kept).await;
    let mut ws = app.open_ws(&revoked).await;
    assert!(app.auth.revoke_device(&revoked.device_id));
    // The gateway cancels the socket itself, but first lets the bridge say why. The
    // phone tells "pair again" from "reconnect" by this close code.
    let Some(Ok(Message::Close(Some(close)))) =
        timeout(Duration::from_secs(1), ws.next()).await.unwrap()
    else {
        panic!("expected a close frame that names the revocation");
    };
    assert_eq!(u16::from(close.code), 4401);
    assert_eq!(close.reason.as_str(), "auth_revoked");
    // Another device's socket is untouched.
    assert!(
        timeout(Duration::from_millis(400), other.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pairing_budget_is_per_client_behind_a_managed_tunnel() {
    // Every tunnelled request arrives from loopback. Charged to that one address,
    // five attempts a minute from anyone holding the URL would block all pairing.
    let app = App::proxied(ProxiedBy::Cloudflare);
    let attempt = |headers: &'static [(&'static str, &'static str)]| async {
        app.request("POST", "/api/remote/pair", headers, "{")
            .await
            .status
    };
    for _ in 0..5 {
        assert_eq!(attempt(&[("CF-Connecting-IP", "198.51.100.7")]).await, 400);
    }
    assert_eq!(attempt(&[("CF-Connecting-IP", "198.51.100.7")]).await, 429);
    // Another client still has its own budget, and so does one seen through a
    // forwarding list: only the hop the proxy appended counts.
    assert_eq!(attempt(&[("CF-Connecting-IP", "198.51.100.8")]).await, 400);
    let spoofed: &[(&str, &str)] = &[("X-Forwarded-For", "203.0.113.1, 198.51.100.7")];
    assert_eq!(attempt(spoofed).await, 429);
    assert_eq!(
        attempt(&[("X-Forwarded-For", "198.51.100.7, 203.0.113.9")]).await,
        400
    );
    // One IPv6 subscriber holds a whole /64 and gets one budget for it.
    for _ in 0..5 {
        assert_eq!(attempt(&[("CF-Connecting-IP", "2001:db8:1:2::1")]).await, 400);
    }
    assert_eq!(
        attempt(&[("CF-Connecting-IP", "2001:db8:1:2:ffff::9")]).await,
        429
    );
    // An unusable header falls back to the transport peer. The key is never empty.
    for _ in 0..5 {
        assert_eq!(attempt(&[("CF-Connecting-IP", "not-an-address")]).await, 400);
    }
    assert_eq!(attempt(&[("CF-Connecting-IP", "")]).await, 429);
    assert_eq!(attempt(&[]).await, 429);
    assert_eq!(app.spy.count(), 0);

    // Tailscale Serve names the client in the forwarding list only.
    let app = App::proxied(ProxiedBy::TailscaleServe);
    for i in 0..6 {
        let headers = [
            ("CF-Connecting-IP", "198.51.100.200"),
            ("X-Forwarded-For", "100.64.0.9"),
        ];
        let status = app
            .request("POST", "/api/remote/pair", &headers, "{")
            .await
            .status;
        assert_eq!(status, if i < 5 { 400 } else { 429 });
    }
}

#[test]
fn an_unloadable_grants_file_is_reported_until_fixed() {
    let gateway = RemoteGateway::default();
    assert_eq!(gateway.status().last_error, None);
    gateway.set_storage_error("Paired devices could not be loaded".into());
    assert_eq!(
        gateway.status().last_error.as_deref(),
        Some("Paired devices could not be loaded")
    );
}

#[tokio::test]
async fn a_paired_device_reads_a_session_transcript_and_nothing_else_can() {
    let app = App::new();
    let bearer = format!("Bearer {}", app.pair(false, false).bearer_token);
    let headers = [("Authorization", bearer.as_str())];
    let path = "/api/remote/sessions/claude/native-1";

    // A read-only device may read it: no write scope is involved.
    let transcript = app.request("GET", path, &headers, "").await;
    assert_eq!(transcript.status, 200);
    assert!(transcript.headers.contains("cache-control: no-store"));
    assert_eq!(
        transcript.json(),
        json!({
            "id": "native-1", "provider": "claude", "title": "Fix the flaky test",
            "cwd": "/work/app", "project": "app", "cli_resumable": false,
            "status": "idle", "turn_completed": true, "updated_at": "2026-12-05T00:00:00+00:00",
            "revision": 1,
            "items": [{
                "id": "native-1-0", "role": "user", "kind": "message",
                "text": "why does it flake?", "timestamp": "2026-12-05T00:00:00+00:00"
            }]
        })
    );
    let calls = app.spy.count();

    // Without a grant, or from a browser page, the bridge is never asked.
    assert_eq!(app.request("GET", path, &[], "").await.status, 401);
    let wrong = format!("Bearer ncp_{}.{}", "B".repeat(22), "A".repeat(43));
    let denied = app
        .request("GET", path, &[("Authorization", &wrong)], "")
        .await;
    assert_eq!(denied.status, 401);
    assert_eq!(denied.json(), json!({"error": "unauthorized"}));
    let cross_site = [headers[0], ("Origin", "https://evil.invalid")];
    assert_eq!(app.request("GET", path, &cross_site, "").await.status, 403);
    // A provider that does not exist is not a bridge question either.
    let unknown_provider = app
        .request("GET", "/api/remote/sessions/gemini/native-1", &headers, "")
        .await;
    assert_eq!(unknown_provider.status, 404);
    assert_eq!(app.spy.count(), calls);

    // An unknown session and a private one look the same, and neither echoes the bridge.
    for missing in [
        "/api/remote/sessions/claude/nope",
        "/api/remote/sessions/claude/worker",
        "/api/remote/sessions/codex/native-1",
    ] {
        let reply = app.request("GET", missing, &headers, "").await;
        assert_eq!(reply.status, 404, "{missing}");
        assert_eq!(reply.json(), json!({"error": "session not found"}));
        assert!(!reply.body.contains(PRIVATE));
    }
    // A transcript is read-only.
    for method in ["POST", "DELETE", "PUT"] {
        assert_eq!(app.request(method, path, &headers, "{}").await.status, 405);
    }
}

#[tokio::test]
async fn closing_a_thread_needs_the_write_scope_and_names_the_device() {
    let app = App::new();
    let readonly = format!("Bearer {}", app.pair(false, true).bearer_token);
    let writer = app.pair(true, false);
    let write = format!("Bearer {}", writer.bearer_token);
    let path = "/api/remote/threads/shared";

    let refused = app
        .request("DELETE", path, &[("Authorization", &readonly)], "")
        .await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json(), json!({"error": "write access required"}));
    assert_eq!(app.request("DELETE", path, &[], "").await.status, 401);
    assert_eq!(app.spy.count(), 0);

    let closed = app
        .request("DELETE", path, &[("Authorization", &write)], "")
        .await;
    assert_eq!(closed.status, 200);
    assert_eq!(closed.json(), json!({"ok": true}));
    let device = app.spy.acted_for();
    assert_eq!(device.device_id, writer.device_id);
    assert!(device.allow_write && !device.allow_approvals);

    // A thread the device cannot see is simply not there.
    let hidden = format!("/api/remote/threads/{PRIVATE}");
    let missing = app
        .request("DELETE", &hidden, &[("Authorization", &write)], "")
        .await;
    assert_eq!(missing.status, 404);
    assert!(!missing.body.contains(PRIVATE));
    // Reading the same path still works beside the new method.
    let snapshot = app
        .request("GET", path, &[("Authorization", &readonly)], "")
        .await;
    assert_eq!(snapshot.status, 200);
}

fn config_fixture(enabled: bool) -> (std::path::PathBuf, RemoteConfig) {
    let directory = std::env::temp_dir().join(format!("nocap-fixture-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let config = RemoteConfig {
        enabled,
        bind_addr: "127.0.0.1".into(),
        // Any free port: the fixture must not collide with a real gateway.
        port: 0,
        tunnel: "none".into(),
    };
    let path = directory.join(REMOTE_CONFIG_FILE);
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    (path, config)
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let waited = timeout(Duration::from_secs(5), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

#[test]
fn remote_config_loads_saved_settings_and_restores_nothing_from_a_bad_file() {
    let (path, config) = config_fixture(true);
    assert_eq!(REMOTE_CONFIG_FILE, "remote_config.json");
    assert_eq!(RemoteConfig::load(&path), Some(config));
    assert!(RemoteConfig::load(&path).unwrap().tunnel_mode().is_ok());

    // Only `enabled` is required: the rest falls back to the standard listener.
    std::fs::write(&path, r#"{"enabled":true}"#).unwrap();
    let minimal = RemoteConfig::load(&path).unwrap();
    assert_eq!(minimal, RemoteConfig { enabled: true, ..RemoteConfig::default() });
    assert_eq!(
        (minimal.bind_addr.as_str(), minimal.port, minimal.tunnel.as_str()),
        ("127.0.0.1", 4748, "none")
    );
    assert!(!RemoteConfig::default().enabled);

    std::fs::write(&path, r#"{"enabled":true,"tunnel":"public"}"#).unwrap();
    assert!(RemoteConfig::load(&path).unwrap().tunnel_mode().is_err());
    for damaged in ["", "{", "[]", r#"{"enabled":"yes"}"#] {
        std::fs::write(&path, damaged).unwrap();
        assert_eq!(RemoteConfig::load(&path), None, "{damaged}");
    }
    let directory = path.parent().unwrap();
    assert_eq!(RemoteConfig::load(&directory.join("missing.json")), None);
    std::fs::remove_dir_all(directory).unwrap();

    // 2s, 4s, 8s, 15s, then slower, and never rarer than every two minutes.
    let delays: Vec<_> = (0..=9).map(|n| remote::restore_backoff(n).as_secs()).collect();
    assert_eq!(delays, [2, 2, 4, 8, 15, 30, 60, 120, 120, 120]);
    assert_eq!(remote::restore_backoff(u32::MAX).as_secs(), 120);
}

#[tokio::test]
async fn a_saved_gateway_is_restored_at_boot_and_restarted_until_the_user_disables_it() {
    let (path, mut config) = config_fixture(true);
    let gateway = Arc::new(RemoteGateway::new(RemoteAuthStore::new()));
    assert!(!gateway.is_enabled());
    let bridge = || Some(Arc::new(Spy::default()) as Arc<dyn RemoteBridge>);
    let supervisor = tokio::spawn(remote::supervise(gateway.clone(), path.clone(), bridge));

    // Boot: nobody called enable, the saved settings alone bring the listener back.
    eventually("the gateway is restored", || gateway.is_enabled()).await;
    let restored = gateway.status();
    assert!(restored.listening && restored.last_error.is_none());
    assert_eq!(restored.bind_address, "127.0.0.1");
    assert_eq!(restored.tunnel_mode.as_deref(), Some("none"));

    // The listener goes down while the settings still say enabled (a crash, or the
    // process's own shutdown path, which never rewrites the file): it comes back.
    gateway.stop().await;
    assert_eq!(RemoteConfig::load(&path), Some(config.clone()));
    eventually("the gateway is restarted", || gateway.is_enabled()).await;

    // The user disables it: saved first, then stopped. It stays down.
    config.enabled = false;
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    gateway.stop().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!gateway.is_enabled());
    assert!(!supervisor.is_finished());
    supervisor.abort();

    // Ensuring a disabled gateway starts nothing; an enabled one that is down starts now.
    let spy = || Arc::new(Spy::default()) as Arc<dyn RemoteBridge>;
    assert!(!gateway.ensure(&config, spy()).await.unwrap().enabled);
    config.enabled = true;
    let ensured = gateway.ensure(&config, spy()).await.unwrap();
    assert!(ensured.enabled && ensured.listening);
    // Asking again leaves the running listener in place.
    assert_eq!(gateway.ensure(&config, spy()).await.unwrap().port, ensured.port);
    gateway.stop().await;
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn the_supervisor_leaves_a_disabled_gateway_alone_and_ends_with_the_app() {
    // Never enabled: nothing is started at boot.
    let (path, _) = config_fixture(false);
    let gateway = Arc::new(RemoteGateway::new(RemoteAuthStore::new()));
    let asked = Arc::new(AtomicUsize::new(0));
    let counting = asked.clone();
    let bridge = move || {
        counting.fetch_add(1, Ordering::SeqCst);
        None
    };
    let supervisor = tokio::spawn(remote::supervise(gateway.clone(), path.clone(), bridge));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!gateway.is_enabled() && !supervisor.is_finished());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    supervisor.abort();
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

    // Enabled, but the app is already shutting down (no bridge): the supervisor ends.
    let (path, _) = config_fixture(true);
    let counting = asked.clone();
    let bridge = move || {
        counting.fetch_add(1, Ordering::SeqCst);
        None
    };
    timeout(
        Duration::from_secs(3),
        remote::supervise(gateway.clone(), path.clone(), bridge),
    )
    .await
    .expect("the supervisor outlived the app");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!gateway.is_enabled());
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[cfg(unix)]
fn cloudflare_sidecar_fixture() -> Fixture {
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::temp_dir().join(format!(
        "nc-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();

    let bridge_file = root.join("bridge_origin.txt");
    let script = format!(
        r#"#!/usr/bin/env python3
import http.server, json, sys
args = sys.argv[1:]
metrics = args[args.index("--metrics") + 1]
origin = args[args.index("--url") + 1]
open({bridge_file:?}, "w").write(origin)
host, port = metrics.split(":")
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        body = json.dumps({{"hostname": "unit-unix-persist.trycloudflare.com"}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
srv = http.server.HTTPServer((host, int(port)), H)
sys.stderr.write("INF | https://unit-unix-persist.trycloudflare.com |\n")
sys.stderr.write("INF Registered tunnel connection connIndex=0\n")
sys.stderr.flush()
srv.serve_forever()
"#
    );
    write_fake_cli(&root.join("fake-cloudflared"), &script);
    Fixture(root)
}

#[cfg(unix)]
fn write_fake_cli(path: &std::path::Path, script: &str) {
    // Write via a short-lived child so no write FD leaks across exec.
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", r#"cat > "$0" && chmod 700 "$0""#])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = writer.stdin.take().unwrap();
        stdin.write_all(script.as_bytes()).unwrap();
    }
    assert!(writer.wait().unwrap().success());
}

#[cfg(unix)]
fn cloudflare_gateway(root: &std::path::Path) -> RemoteGateway {
    let auth = RemoteAuthStore::with_persistence(&root.join("remote_devices.json")).unwrap();
    let mut gw = RemoteGateway::new(auth);
    gw.sidecar_binary = Some(std::path::PathBuf::from(env!("CARGO_BIN_EXE_nocap")));
    gw.cloudflared_binary = Some(root.join("fake-cloudflared"));
    gw.skip_external_cloudflare_probe = true;
    gw
}

#[cfg(unix)]
fn tunnel_pid_alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[cfg(unix)]
#[tokio::test]
async fn cloudflare_unix_socket_sidecar_survives_app_restart_locks_port_and_reaps_on_disable() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = cloudflare_sidecar_fixture();
    let root = &fixture.0;
    let bridge_file = root.join("bridge_origin.txt");

    // Occupy port 4748 equivalent (`occupied_port`) to prove Cloudflare mode never touches TCP!
    let occupied_tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let occupied_port = occupied_tcp.local_addr().unwrap().port();

    let sidecar_path = root.join("quick_tunnel.json");
    let expected_sock = root.join("run").join("remote.sock");

    let gw1 = cloudflare_gateway(root);
    let spy1 = Arc::new(Spy::default());
    let status1 = gw1
        .start_with_tunnel(
            "127.0.0.1".into(),
            occupied_port,
            spy1.clone(),
            remote::TunnelMode::Cloudflare,
        )
        .await
        .expect("unix-socket cloudflare start failed");
    assert!(status1.enabled && status1.listening);
    assert_eq!(status1.bind_address, "unix:remote.sock");
    assert_eq!(
        status1.tunnel_url.as_deref(),
        Some("https://unit-unix-persist.trycloudflare.com")
    );

    // Socket directory is 0700 and socket file is 0600.
    let dir_mode = std::fs::symlink_metadata(root.join("run"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let sock_mode = std::fs::symlink_metadata(&expected_sock)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    let bridge_origin = std::fs::read_to_string(&bridge_file).unwrap();
    let bridge_addr: SocketAddr = bridge_origin
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap();

    // Pair a device and verify BOTH HTTP (with CF-Connecting-IP) and WebSocket upgrade
    // round-trip through `--tunnel-sidecar` -> `remote.sock` -> Axum router!
    let invite = gw1.auth.create_invite(
        "https://unit-unix-persist.trycloudflare.com",
        120,
        true,
        true,
    );
    let creds = gw1.auth.redeem_invite(&invite.code, "Phone").unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let boot = client
        .get(format!("http://{bridge_addr}/api/remote/bootstrap"))
        .header("Authorization", format!("Bearer {}", creds.bearer_token))
        .header("CF-Connecting-IP", "198.51.100.42")
        .send()
        .await
        .unwrap();
    assert_eq!(boot.status(), 200);

    // Verify WebSocket 101 Switching Protocols over `--tunnel-sidecar` -> `remote.sock`!
    let mut ws_req = format!("ws://{bridge_addr}/ws/chat")
        .into_client_request()
        .unwrap();
    ws_req.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", creds.bearer_token).parse().unwrap(),
    );
    let tcp_ws = tokio::net::TcpStream::connect(bridge_addr).await.unwrap();
    let (mut ws_stream, ws_resp) = client_async(ws_req, tcp_ws).await.unwrap();
    assert_eq!(ws_resp.status(), 101);
    drop(ws_stream.close(None).await);

    // Record sidecar & cloudflared PIDs from quick_tunnel.json.
    let saved_meta: Value =
        serde_json::from_slice(&std::fs::read(&sidecar_path).unwrap()).unwrap();
    let sidecar_pid = saved_meta["pid"].as_u64().unwrap() as u32;
    let cf_pid = saved_meta["cloudflared_pid"].as_u64().unwrap() as u32;
    assert!(sidecar_pid > 1 && cf_pid > 1);

    // Simulate Cmd+Q app exit (`shutdown_for_process_exit`):
    // 1) `remote.sock` is unlinked!
    // 2) Sidecar + cloudflared stay alive AND hold `bridge_addr` locked (`EADDRINUSE`)!
    // 3) Requests while closed get clean 503 `nocap_app_is_closed`!
    gw1.shutdown_for_process_exit().await;
    drop(gw1);
    assert!(!expected_sock.exists(), "remote.sock should be unlinked while app is closed");
    assert!(
        tokio::net::TcpListener::bind(bridge_addr).await.is_err(),
        "sidecar bridge port must remain locked against other local servers while app is closed"
    );
    let while_closed = client
        .get(format!("http://{bridge_addr}/api/remote/bootstrap"))
        .send()
        .await
        .unwrap();
    assert_eq!(while_closed.status(), 503);

    // Simulate app relaunch: adopts the exact same running sidecar & URL in 0ms without respawning!
    let gw2 = cloudflare_gateway(root);
    let spy2 = Arc::new(Spy::default());
    let status2 = gw2
        .start_with_tunnel(
            "127.0.0.1".into(),
            occupied_port,
            spy2.clone(),
            remote::TunnelMode::Cloudflare,
        )
        .await
        .expect("relaunch adopt failed");
    assert_eq!(
        status2.tunnel_url.as_deref(),
        Some("https://unit-unix-persist.trycloudflare.com")
    );
    let saved_meta2: Value =
        serde_json::from_slice(&std::fs::read(&sidecar_path).unwrap()).unwrap();
    assert_eq!(saved_meta2["pid"].as_u64().unwrap() as u32, sidecar_pid);
    assert_eq!(saved_meta2["cloudflared_pid"].as_u64().unwrap() as u32, cf_pid);

    //Previously paired phone works immediately on relaunch without re-pairing!
    let boot2 = client
        .get(format!("http://{bridge_addr}/api/remote/bootstrap"))
        .header("Authorization", format!("Bearer {}", creds.bearer_token))
        .send()
        .await
        .unwrap();
    assert_eq!(boot2.status(), 200);

    // Explicit disable (`stop()`) reaps BOTH sidecar and cloudflared and removes quick_tunnel.json!
    gw2.stop().await;
    assert!(!sidecar_path.exists());
    assert!(!expected_sock.exists());
    for pid in [sidecar_pid, cf_pid] {
        assert!(!tunnel_pid_alive(pid), "pid {pid} survived explicit disable");
    }

    drop(occupied_tcp);
}

#[cfg(unix)]
#[tokio::test]
async fn cloudflare_switch_keeps_the_live_tunnel_until_tailscale_serve_succeeds() {
    let _serial = remote::SERVE_ROUTES.lock().await;
    let fixture = cloudflare_sidecar_fixture();
    let root = &fixture.0;
    let mut gw = cloudflare_gateway(root);
    let fake_ts = root.join("fake-tailscale");
    write_fake_cli(&fake_ts, r#"#!/bin/sh
set -eu
cd "${0%/*}"
case "$*" in
  'ip -4') echo '100.64.1.2' ;;
  'status --json --peers=false') echo '{"Self":{"DNSName":"mac.test."},"CertDomains":["mac.test"]}' ;;
  'serve status --json') cat config ;;
  'serve --bg http://127.0.0.1:'*) printf '{"Web":{"mac.test:443":{"Handlers":{"/":{"Proxy":"%s"}}}}}\n' "$3" > config ;;
  'serve --https=443 --set-path=/ off') echo '{}' > config ;;
  *) exit 2 ;;
esac
"#);
    let config = root.join("config");
    std::fs::write(&config, r#"{"TCP":{"443":{"HTTPS":true}}}"#).unwrap();
    let bridge = Arc::new(Spy::default());
    let before = gw.start_with_tunnel("127.0.0.1".into(), 0, bridge.clone(), remote::TunnelMode::Cloudflare).await.unwrap();
    gw.tailscale_binary = Some(fake_ts);
    let endpoint = before.tunnel_url.as_deref().unwrap();
    let invite = gw.create_pairing(endpoint, false, 120, true, true).await.unwrap();
    let sidecar = root.join("quick_tunnel.json");
    let last_url = root.join("quick_tunnel_last_url.txt");
    let pids = || {
        let meta: Value = serde_json::from_slice(&std::fs::read(&sidecar).ok()?).ok()?;
        Some([meta["pid"].as_u64()? as u32, meta["cloudflared_pid"].as_u64()? as u32])
    };
    let original = pids().unwrap();
    let switch = || gw.start_with_tunnel("127.0.0.1".into(), 0, bridge.clone(), remote::TunnelMode::TailscaleServe);
    let conflict = switch().await;
    let unchanged = gw.status();
    let saved_url = std::fs::read_to_string(&last_url).ok();
    let still_running = pids() == Some(original) && original.into_iter().all(tunnel_pid_alive);
    let invite_valid = gw.auth.redeem_invite(&invite.code, "Phone").is_ok();
    let next = gw.auth.create_invite(endpoint, 120, true, true);

    std::fs::write(&config, "{}").unwrap();
    let success = switch().await;
    let reaped = !sidecar.exists() && !last_url.exists() && !original.into_iter().any(tunnel_pid_alive);
    let invite_cleared = gw.auth.redeem_invite(&next.code, "Phone 2").is_err();
    gw.stop().await;

    assert!(conflict.unwrap_err().contains("port 443 is already in use"));
    assert!(unchanged.enabled && unchanged.listening && still_running && invite_valid);
    assert_eq!(unchanged.bind_address, before.bind_address);
    assert_eq!(unchanged.tunnel_url, before.tunnel_url);
    assert_eq!(unchanged.last_error, before.last_error);
    assert_eq!(unchanged.tailscale_dns, before.tailscale_dns);
    assert_eq!(saved_url, before.tunnel_url);
    let switched = success.unwrap();
    assert!(switched.enabled && switched.listening && reaped && invite_cleared);
    assert_eq!(switched.tunnel_url.as_deref(), Some("https://mac.test"));
    assert_eq!(switched.tunnel_mode.as_deref(), Some("tailscale_serve"));
}

#[test]
fn session_action_requests_preserve_scope_and_limits() {
    use remote::router::{ChatBotDraft,SnoozeRequest};
    let s: SnoozeRequest = serde_json::from_value(serde_json::json!({
        "epoch":"v1","minutes":15,"expected_until_ms":42
    })).unwrap();
    assert_eq!((s.epoch.as_str(), s.minutes, s.expected_until_ms), ("v1",15,42));
    let b: ChatBotDraft = serde_json::from_value(serde_json::json!({
        "epoch":"v1","provider":"codex","name":"monitor","prompt":"check","every_mins":15
    })).unwrap();
    assert_eq!((b.epoch.as_str(), b.name.as_str(), b.prompt.as_str()), ("v1","monitor","check"));
    assert_eq!((b.provider,b.every_mins,b.match_daily_limit), (Provider::Codex,Some(15),false));
}

#[tokio::test]
async fn desktop_viewer_never_inherits_mobile_write_and_approval_grants() {
    let app = App::new();
    let invite = app.auth.create_invite("https://fixture.invalid", 300, true, true);
    let body = json!({"code":invite.code}).to_string();
    let first = app.request("POST", "/api/remote/pair/viewer", &[], &body).await;
    assert_eq!(first.status, 200);
    let paired = first.json();
    assert_eq!(paired["allow_write"], false);
    assert_eq!(paired["allow_approvals"], false);
    let device = app.auth.device(paired["device_id"].as_str().unwrap()).unwrap();
    assert!(!device.allow_write && !device.allow_approvals);
    assert_eq!(app.request("POST", "/api/remote/pair/viewer", &[], &body).await.status, 401);
}
