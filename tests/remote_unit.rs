#[path = "../src/remote/mod.rs"]
mod remote;

use axum::{
    Extension,
    extract::{ConnectInfo, ws::WebSocket},
    serve::Listener,
};
use chat_protocol::*;
use futures_util::StreamExt;
use remote::{
    AuthenticatedDevice, BridgeFuture, RemoteAuthStore, RemoteBridge, RemoteGateway,
    auth::{AuthError, MAX_ENTRIES, PairedCredentials, RateLimiter},
    build_remote_router,
};
use serde_json::{Value, json};
use std::{
    future::pending,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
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

const PRIVATE: &str = "fixture-private-field-canary";

fn thread(id: &str) -> HarnessThreadSummary {
    HarnessThreadSummary {
        thread_id: id.into(),
        provider: Provider::Codex,
        title: id.into(),
        cwd: None,
        status: ThreadRunStatus::Idle,
        active_turn_id: None,
        settings: ProviderSettings::default_for(Provider::Codex),
        pending_approval_count: 0,
        epoch: "epoch".into(),
        last_seq: 1,
        updated_at: "now".into(),
        model: None,
        last_error: None,
        remote_shared: id == "shared",
    }
}

#[derive(Default)]
struct Spy(AtomicUsize);

impl Spy {
    fn called(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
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
                rate_limit: None,
                epoch: "epoch".into(),
                seq: 1,
            })
        })
    }
    fn create_thread(
        &self,
        _: Provider,
        _: Option<String>,
        _: Option<String>,
        _: Option<ProviderSettings>,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
        self.called();
        Box::pin(async { Ok(thread("shared")) })
    }
    fn send_turn(
        &self,
        _: String,
        _: String,
        _: Option<ProviderSettings>,
        _: String,
    ) -> BridgeFuture<'_, Result<Option<String>, String>> {
        self.called();
        Box::pin(async { Ok(Some("turn".into())) })
    }
    fn steer_turn(
        &self,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.called();
        Box::pin(async { Ok(()) })
    }
    fn interrupt_turn(
        &self,
        _: String,
        _: Option<String>,
        _: String,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.called();
        Box::pin(async { Err(PRIVATE.into()) })
    }
    fn resolve_approval(
        &self,
        _: String,
        _: ApprovalResolution,
    ) -> BridgeFuture<'_, Result<(), String>> {
        self.called();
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
        _rx: broadcast::Receiver<String>,
    ) -> BridgeFuture<'_, ()> {
        Box::pin(async move {
            self.called();
            socket
                .send(axum::extract::ws::Message::Text(device.device_id.into()))
                .await
                .unwrap();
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
        let auth = RemoteAuthStore::new();
        let spy = Arc::new(Spy::default());
        let (shutdown, stopped) = watch::channel(false);
        let router = build_remote_router(auth.clone(), spy.clone())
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
    ("GET", "/api/remote/threads"),
    ("POST", "/api/remote/threads"),
    ("GET", "/api/remote/threads/shared"),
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
    for &(method, path) in ROUTES.iter().filter(|(method, _)| *method == "POST") {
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
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
    };
    let directory = std::env::temp_dir().join(format!("nocap-fixture-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(directory);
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
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    let header = format!("Bearer {}", issued.bearer_token);
    let device = auth.verify_bearer(&[&header]).unwrap();
    assert!(!device.allow_write && device.allow_approvals);
    let offline_dir = fixture.0.join("offline");
    fs::rename(&active_dir, &offline_dir).unwrap();
    let mut rx = auth.subscribe_revocations();
    assert!(!auth.revoke_device(&issued.device_id)); // disk did not acknowledge the change
    assert_eq!(rx.try_recv().unwrap(), issued.device_id);
    assert_eq!(auth.verify_bearer(&[&header]), Err(AuthError::Unauthorized));
    fs::rename(offline_dir, active_dir).unwrap();
    assert!(auth.revoke_device(&issued.device_id));
    drop(auth);
    let auth = RemoteAuthStore::with_persistence(&path).unwrap();
    assert_eq!(auth.verify_bearer(&[&header]), Err(AuthError::Unauthorized));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(RemoteAuthStore::with_persistence(&path).is_err());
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
