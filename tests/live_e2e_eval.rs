//! Live end-to-end anti-gaming verification suite:
//! 1. Real installed `codex app-server` handshake + paged `model/list` via `HarnessManager`.
//! 2. Real TCP loopback `RemoteGateway` HTTP + WebSocket auth matrix (`401` / `403` / `404` / `101`).
//! 3. Live Korean delta streaming BEFORE turn completion + disconnect/reconnect exact `seq` replay + live revocation closing open WebSockets.

#[allow(dead_code)]
#[path = "../src/harness/mod.rs"]
mod harness;
#[allow(dead_code)]
#[path = "../src/remote/mod.rs"]
mod remote;

use axum::extract::ws::WebSocket;
use chat_protocol::{
    ApprovalResolution, CookOrderProjection, HarnessEventPayload, HarnessSurface,
    HarnessThreadSummary, Provider, ProviderCapabilities, ProviderSettings, SubscribeTarget,
    ThreadSnapshot, WsClientMsg, WsServerMsg,
};
use futures_util::{SinkExt, StreamExt};
use harness::HarnessManager;
use remote::{AuthenticatedDevice, BridgeFuture, RemoteAuthStore, RemoteBridge, RemoteGateway};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::broadcast,
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::tungstenite::{
    Message as WsMsg, client::IntoClientRequest, http::HeaderValue,
};

struct TempFixture(PathBuf);
impl TempFixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("nocap-live-e2e-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp fixture dir");
        Self(dir)
    }

    fn write_exec(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, body).expect("write fake executable");
        let mut perms = fs::metadata(&path).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod");
        path
    }
}
impl Drop for TempFixture {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

struct LiveBridge {
    harness: HarnessManager,
    auth: RemoteAuthStore,
}

impl LiveBridge {
    fn acting_for(&self, device: &AuthenticatedDevice) -> HarnessManager {
        self.harness
            .with_remote_scope(device.allow_write, device.allow_approvals)
    }
}

impl RemoteBridge for LiveBridge {
    fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> {
        Box::pin(async move { self.harness.probe_capabilities().await })
    }
    fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> {
        Box::pin(async move {
            vec![CookOrderProjection {
                rank: 1,
                account_id: "acct_fixture_codex".into(),
                provider: Provider::Codex,
                label: "Codex Fixture".into(),
                tier_label: "Pro Max".into(),
                urgency: "high".into(),
                session_remaining: Some(88.0),
                session_5h_mode: None,
                weekly_remaining: Some(92.0),
                headline: "Burn Codex first".into(),
                is_active_local: true,
            }]
        })
    }
    fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> {
        Box::pin(async move { self.harness.list_threads() })
    }
    fn get_snapshot(&self, thread_id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> {
        Box::pin(async move { self.harness.get_snapshot(&thread_id) })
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
            let r = self
                .acting_for(&device)
                .send_turn(&thread_id, &prompt, settings, &command_id)
                .await?;
            Ok(Some(r.turn_id))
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
    fn activate_codex_account(&self, account_id: String) -> BridgeFuture<'_, Result<String, String>> {
        Box::pin(async move { Ok(format!("activated:{account_id}")) })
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

fn find_real_codex() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home).join(".bun/bin/codex");
        if path.is_file() { return Some(path); }
    }
    for candidate in [
        "/opt/homebrew/bin/codex",
        "/usr/local/bin/codex",
    ] {
        if Path::new(candidate).is_file() {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

#[tokio::test]
async fn real_local_codex_app_server_handshake_and_model_list() {
    let Some(codex_bin) = find_real_codex() else {
        panic!("expected local codex executable for live handshake proof");
    };
    let manager = HarnessManager::with_binaries(codex_bin, "/nonexistent/claude", "/nonexistent/agy");
    let caps = timeout(Duration::from_secs(20), manager.probe_capabilities())
        .await
        .expect("probe_capabilities timed out");

    let codex_cap = caps
        .iter()
        .find(|c| c.provider == Provider::Codex)
        .expect("codex capability missing");
    assert!(
        codex_cap.available,
        "real codex app-server should be available: {:?}",
        codex_cap.unavailable_reason
    );
    assert_eq!(codex_cap.surface, HarnessSurface::CodexAppServer);
    assert!(
        !codex_cap.models.is_empty(),
        "real codex model/list should return live models"
    );
    assert!(
        codex_cap
            .models
            .iter()
            .any(|m| !m.supported_efforts.is_empty()),
        "models should expose real supported_efforts"
    );

    let agy_cap = caps
        .iter()
        .find(|c| c.provider == Provider::Antigravity)
        .expect("antigravity capability missing");
    assert!(!agy_cap.available);
    assert_eq!(agy_cap.surface, HarnessSurface::NativeFocusOnly);
    assert_eq!(agy_cap.unavailable_reason.as_deref(), Some("cli_missing"));

    manager.shutdown().await;
}

const STREAMING_CODEX_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, sys, time

def emit(obj):
    sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({"id": req_id, "result": {"userAgent": "fixture-codex/1.0"}})
    elif method == "initialized":
        continue
    elif method == "model/list":
        emit({"id": req_id, "result": {"data": [{
            "id": "gpt-6.2-astra",
            "model": "gpt-6.2-astra",
            "displayName": "GPT-6.2 Astra",
            "description": "Fixture",
            "defaultReasoningEffort": "high",
            "supportedReasoningEfforts": [{"reasoningEffort": "high", "description": "High"}],
            "serviceTiers": [{"id": "priority", "name": "Fast"}],
            "isDefault": True
        }]}})
    elif method == "thread/start":
        emit({"id": req_id, "result": {"thread": {"id": "thr_live_e2e"}}})
    elif method == "turn/start":
        tid = params["threadId"]
        turn_id = "turn_live_1"
        emit({"id": req_id, "result": {"turn": {"id": turn_id, "items": [], "status": "inProgress"}}})
        emit({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id, "items": [], "status": "inProgress"}}})
        # Emit first Korean delta immediately before approval/completion gate
        emit({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg_1", "delta": "안녕 "}})
        # Wait for interactive approval before finishing second half so client proves live mid-turn streaming!
        emit({"id": 77, "method": "item/commandExecution/requestApproval", "params": {
            "threadId": tid, "turnId": turn_id, "itemId": "cmd_1",
            "startedAtMs": 1000, "command": "echo hi", "cwd": "/tmp"
        }})
    elif req_id == 77 and "result" in msg:
        decision = msg["result"].get("decision")
        emit({"method": "item/agentMessage/delta", "params": {"threadId": "thr_live_e2e", "turnId": "turn_live_1", "itemId": "msg_1", "delta": f"승인:{decision} 🚀"}})
        emit({"method": "turn/completed", "params": {"threadId": "thr_live_e2e", "turn": {"id": "turn_live_1", "items": [], "status": "completed"}}})
"#;

type GatewaySocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_message(ws: &mut GatewaySocket, deadline: Instant, phase: &str) -> WsServerMsg {
    loop {
        let frame = match timeout_at(deadline, ws.next()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(err))) => panic!("{phase}: {err}"),
            Ok(None) => panic!("{phase}: socket closed"),
            Err(_) => panic!("{phase}: timed out"),
        };
        match frame {
            WsMsg::Text(text) => {
                return serde_json::from_str(&text)
                    .unwrap_or_else(|err| panic!("{phase}: invalid server message: {err}"));
            }
            WsMsg::Ping(_) | WsMsg::Pong(_) => continue,
            other => panic!("{phase}: unexpected WebSocket frame {other:?}"),
        }
    }
}

async fn next_update(
    ws: &mut GatewaySocket,
    deadline: Instant,
    gateway_epoch: &str,
    phase: &str,
) -> WsServerMsg {
    loop {
        match next_message(ws, deadline, phase).await {
            WsServerMsg::MobileAlert { .. } | WsServerMsg::ThreadsChanged => continue,
            // A capability probe finishing after the handshake can refresh Hello.
            WsServerMsg::Hello { epoch, .. } => assert_eq!(epoch, gateway_epoch),
            msg => return msg,
        }
    }
}

#[tokio::test]
async fn live_tcp_gateway_auth_korean_streaming_replay_and_revocation() {
    let fixture = TempFixture::new();
    let codex_script = fixture.write_exec("codex", STREAMING_CODEX_SCRIPT);
    let manager =
        HarnessManager::with_binaries(codex_script, "/nonexistent/claude", "/nonexistent/agy")
            .with_workspace_home(fixture.0.clone());

    let auth = RemoteAuthStore::new();
    let gateway = RemoteGateway::new(auth.clone());
    let bridge: Arc<dyn RemoteBridge> = Arc::new(LiveBridge {
        harness: manager.remote_only(),
        auth: auth.clone(),
    });

    let status = gateway
        .start("127.0.0.1".into(), 0, bridge)
        .await
        .expect("start remote gateway on ephemeral port");
    assert!(status.listening);
    let port = status.port;
    let base_http = format!("http://127.0.0.1:{port}");
    let base_ws = format!("ws://127.0.0.1:{port}/ws/chat");
    let http = reqwest::Client::new();

    // 1. Unauthenticated REST & WS MUST return 401
    let resp = http
        .get(format!("{base_http}/api/remote/bootstrap"))
        .send()
        .await
        .expect("bootstrap probe");
    assert_eq!(resp.status().as_u16(), 401);

    let ws_unauth = tokio_tungstenite::connect_async(&base_ws).await;
    match ws_unauth {
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            assert_eq!(resp.status().as_u16(), 401);
        }
        other => panic!("expected HTTP 401 on unauthenticated WS upgrade, got {other:?}"),
    }

    // 2. Local admin route MUST NOT exist on remote gateway (404)
    let admin_resp = http
        .get(format!("{base_http}/api/dashboard"))
        .send()
        .await
        .expect("admin route probe");
    assert_eq!(admin_resp.status().as_u16(), 404);

    // 3. Single-use pairing exchange
    assert!(gateway.create_pairing(&base_http, false, 120, true, true).await.is_err());
    let invite = gateway.create_pairing(&base_http, true, 120, true, true).await.unwrap();
    let pair_resp = http
        .post(format!("{base_http}/api/remote/pair"))
        .json(&json!({ "code": invite.code, "device_name": "Pixel 9 Pro" }))
        .send()
        .await
        .expect("pair request");
    assert_eq!(pair_resp.status().as_u16(), 200);
    let pair_json: Value = pair_resp.json().await.expect("pair json");
    let bearer = pair_json["bearer_token"]
        .as_str()
        .expect("bearer_token")
        .to_owned();
    let device_id = pair_json["device_id"]
        .as_str()
        .expect("device_id")
        .to_owned();

    // Replay of invite code MUST fail with 401
    let replay_resp = http
        .post(format!("{base_http}/api/remote/pair"))
        .json(&json!({ "code": invite.code, "device_name": "Attacker" }))
        .send()
        .await
        .expect("replay pair");
    assert_eq!(replay_resp.status().as_u16(), 401);

    // Non-empty Origin with valid bearer MUST be rejected (403)
    let origin_resp = http
        .get(format!("{base_http}/api/remote/health"))
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Origin", "https://evil.example")
        .send()
        .await
        .expect("origin check");
    assert_eq!(origin_resp.status().as_u16(), 403);

    // 4. Authenticated WebSocket connect -> Hello -> CreateThread -> Receive mid-turn Korean delta BEFORE completion!
    let mut ws_req = base_ws.clone().into_client_request().expect("ws req");
    ws_req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {bearer}")).expect("hdr"),
    );
    let (mut ws, resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("authenticated WS upgrade");
    assert_eq!(resp.status().as_u16(), 101);

    let hello = next_message(
        &mut ws,
        Instant::now() + Duration::from_secs(5),
        "initial Hello",
    )
    .await;
    let WsServerMsg::Hello {
        epoch: gateway_epoch,
        cook_order,
        ..
    } = hello
    else {
        panic!("expected Hello first, got {hello:?}");
    };
    assert_eq!(cook_order.len(), 1);
    assert_eq!(cook_order[0].rank, 1);

    // Create thread + start turn with prompt
    ws.send(WsMsg::Text(
        serde_json::to_string(&WsClientMsg::CreateThread {
            command_id: "cmd-create-1".into(),
            provider: Provider::Codex,
            cwd: None,
            resume_id: None,
            continue_from: None,
            create_worktree: false,
            settings: None,
            initial_prompt: Some("테스트".into()),
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    let ack = next_update(
        &mut ws,
        Instant::now() + Duration::from_secs(5),
        &gateway_epoch,
        "CreateThread",
    )
    .await;
    let thread_id = match ack {
        WsServerMsg::CommandAck {
            command_id,
            ok: true,
            error: None,
            thread_id: Some(id),
            ..
        } if command_id == "cmd-create-1" => id,
        other => panic!("expected successful cmd-create-1 acknowledgement, got {other:?}"),
    };

    // Subscribe and receive mid-turn Korean delta + interactive approval BEFORE turn completes!
    ws.send(WsMsg::Text(
        serde_json::to_string(&WsClientMsg::Subscribe {
            targets: vec![SubscribeTarget {
                thread_id: thread_id.clone(),
                epoch: None,
                after_seq: 0,
            }],
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    let first = next_update(
        &mut ws,
        deadline.min(Instant::now() + Duration::from_secs(4)),
        &gateway_epoch,
        "initial snapshot",
    )
    .await;
    let WsServerMsg::Snapshot { snapshot } = first else {
        panic!("expected initial thread snapshot, got {first:?}");
    };
    assert_eq!(snapshot.thread.thread_id, thread_id);
    let thread_epoch = snapshot.epoch;
    let mut last_seq = snapshot.seq;
    let mut saw_korean_mid_turn = snapshot.items.iter().any(|i| i.text.contains("안녕 "));
    let mut approval = snapshot.pending_approvals.into_iter().next();
    while !saw_korean_mid_turn || approval.is_none() {
        let msg = next_update(
            &mut ws,
            deadline.min(Instant::now() + Duration::from_secs(4)),
            &gateway_epoch,
            "mid-turn delta/approval",
        )
        .await;
        let WsServerMsg::Event { event } = msg else {
            panic!("expected mid-turn event, got {msg:?}");
        };
        assert_eq!(event.thread_id, thread_id);
        assert_eq!(event.epoch, thread_epoch);
        assert_eq!(event.seq, last_seq + 1);
        last_seq = event.seq;
        match event.payload {
            HarnessEventPayload::TextDelta { delta, .. } if delta.contains("안녕 ") => {
                saw_korean_mid_turn = true;
            }
            HarnessEventPayload::ApprovalOpened { approval: opened } => approval = Some(opened),
            HarnessEventPayload::TurnCompleted { .. } => panic!("turn completed before approval"),
            _ => {}
        }
    }
    assert!(saw_korean_mid_turn, "must stream Korean delta mid-turn before completion");
    let approval = approval.expect("must receive interactive approval");
    let approval_id = approval.approval_id;

    // 5. Simulate cellular drop: close WS, verify stale revision fails closed (409), then approve with exact revision!
    drop(ws.close(None).await);
    drop(ws);

    let stale_resp = http
        .post(format!("{base_http}/api/remote/approvals/{approval_id}"))
        .header("Authorization", format!("Bearer {bearer}"))
        .json(&ApprovalResolution {
            decision: "accept".into(),
            answers: None,
            updated_input: None,
            revision: Some(999_999),
        })
        .send()
        .await
        .expect("stale revision probe");
    assert_eq!(stale_resp.status().as_u16(), 409);

    let approve_resp = http
        .post(format!("{base_http}/api/remote/approvals/{approval_id}"))
        .header("Authorization", format!("Bearer {bearer}"))
        .json(&ApprovalResolution {
            decision: "accept".into(),
            answers: None,
            updated_input: None,
            revision: Some(approval.revision),
        })
        .send()
        .await
        .expect("resolve approval");
    assert_eq!(approve_resp.status().as_u16(), 200);

    // Reconnect WS from `last_seq` and verify exact replay of the second Korean delta + completion
    let mut ws_req2 = base_ws.clone().into_client_request().expect("ws req2");
    ws_req2.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {bearer}")).expect("hdr2"),
    );
    let (mut ws2, reconnect) = tokio_tungstenite::connect_async(ws_req2)
        .await
        .expect("reconnect WS");
    assert_eq!(reconnect.status().as_u16(), 101);
    let hello = next_message(
        &mut ws2,
        Instant::now() + Duration::from_secs(5),
        "reconnect Hello",
    )
    .await;
    let WsServerMsg::Hello { epoch, threads, .. } = hello else {
        panic!("expected reconnect Hello first, got {hello:?}");
    };
    assert_eq!(epoch, gateway_epoch);
    assert!(
        threads
            .iter()
            .any(|t| t.thread_id == thread_id && t.epoch == thread_epoch)
    );

    ws2.send(WsMsg::Text(
        serde_json::to_string(&WsClientMsg::Subscribe {
            targets: vec![SubscribeTarget {
                thread_id: thread_id.clone(),
                epoch: Some(thread_epoch.clone()),
                after_seq: last_seq,
            }],
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();

    let mut saw_second_half = false;
    let mut saw_completed = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while !saw_second_half || !saw_completed {
        let msg = next_update(
            &mut ws2,
            deadline.min(Instant::now() + Duration::from_secs(4)),
            &gateway_epoch,
            "replay",
        )
        .await;
        let WsServerMsg::Event { event } = msg else {
            panic!("expected replay event, got {msg:?}");
        };
        assert_eq!(event.thread_id, thread_id);
        assert_eq!(event.epoch, thread_epoch);
        assert_eq!(
            event.seq,
            last_seq + 1,
            "replay must advance without gaps or duplicates"
        );
        last_seq = event.seq;
        match event.payload {
            HarnessEventPayload::TextDelta { delta, .. } if delta == "승인:accept 🚀" => {
                saw_second_half = true;
            }
            HarnessEventPayload::TurnCompleted { status, .. } if status == "completed" => {
                assert!(
                    saw_second_half,
                    "completion must follow the approved Korean delta"
                );
                saw_completed = true;
            }
            _ => {}
        }
    }
    assert!(saw_second_half, "reconnected client must receive exact post-approval Korean delta");
    assert!(saw_completed, "reconnected client must receive TurnCompleted");

    // 6. Revoke device -> live open ws2 MUST close immediately, saying why (close code
    //    4401 "auth_revoked", which the phone reads as "pair again"), AND reconnect MUST return 401!
    assert!(auth.revoke_device(&device_id));
    let close = timeout(Duration::from_secs(3), async {
        while let Some(msg) = ws2.next().await {
            match msg {
                Ok(WsMsg::Close(frame)) => return frame,
                Err(_) => return None,
                _ => continue,
            }
        }
        None
    })
    .await
    .expect("revocation must close live WebSocket")
    .expect("revocation must close with a frame that names the reason");
    assert_eq!(u16::from(close.code), 4401);
    assert_eq!(close.reason.as_str(), "auth_revoked");

    let mut ws_req3 = base_ws.into_client_request().expect("ws req3");
    ws_req3.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {bearer}")).expect("hdr3"),
    );
    match tokio_tungstenite::connect_async(ws_req3).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => assert_eq!(r.status().as_u16(), 401),
        other => panic!("expected 401 after revocation, got {other:?}"),
    }

    gateway.stop().await;
    manager.shutdown().await;
}
