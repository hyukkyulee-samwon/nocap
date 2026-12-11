use super::*;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use futures_util::{SinkExt, StreamExt};
use std::task::Poll;
use tokio::{
    sync::Semaphore,
    task::{AbortHandle, JoinSet},
    time::MissedTickBehavior,
};

const PING_INTERVAL: Duration = Duration::from_secs(30);
const PONG_TIMEOUT: Duration = Duration::from_secs(60);
const HELLO_BUDGET: Duration = Duration::from_millis(750);
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(400);
const WATCH_ACTIVE_RECHECK_TICKS: u32 = 5;
const MAX_SUBSCRIPTIONS: usize = 64;
const MAX_THREAD_ID: usize = 128;
const MAX_COMMANDS: usize = 32;
const CLOSE_AUTH_REVOKED: u16 = 4401;

pub type SessionStamp = (u128, u64, bool);

#[derive(Clone)]
pub struct SessionWatcher {
    pub stamp: Arc<dyn Fn(Provider, &str) -> Option<SessionStamp> + Send + Sync>,
    pub load: Arc<dyn Fn(&HarnessManager, Provider, &str, bool) -> Option<RemoteSessionTranscript> + Send + Sync>,
}

pub struct WsDevice {
    pub id: String,
    pub revocations: broadcast::Receiver<String>,
    pub scope: Box<dyn Fn() -> Option<RemoteScope> + Send + Sync>,
}

enum Outgoing {
    Msg(WsServerMsg),
    Wire { thread_id: Arc<str>, frame: Utf8Bytes },
}

fn ws_err(thread_id: Option<String>, code: &str, msg: &str) -> WsServerMsg {
    WsServerMsg::Error { thread_id, code: code.into(), message: msg.into() }
}
fn thread_gone(id: String) -> WsServerMsg {
    ws_err(Some(id), "thread_not_found", "Thread not found or no longer shared")
}

#[allow(dead_code)]
pub async fn handle_harness_ws(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: Vec<CookOrderProjection>,
    device: Option<WsDevice>,
) {
    serve_ws(socket, manager, std::future::ready(cook_order), device).await;
}

#[allow(dead_code)]
pub async fn serve_ws(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: impl Future<Output = Vec<CookOrderProjection>> + Send,
    device: Option<WsDevice>,
) {
    serve_ws_with_watcher(socket, manager, cook_order, device, None).await;
}

pub async fn serve_ws_with_watcher(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: impl Future<Output = Vec<CookOrderProjection>> + Send,
    device: Option<WsDevice>,
    watcher: Option<SessionWatcher>,
) {
    let (device_id, mut revocations, scope) = match device {
        Some(d) => (Some(d.id), Some(d.revocations), Some(d.scope)),
        None => (None, None, None),
    };
    let view = if scope.is_some() { manager.remote_only() } else { manager.clone() };
    let acting = || match &scope {
        Some(s) => {
            let held = s().unwrap_or(RemoteScope { write: false, approvals: false });
            manager.with_remote_scope(held.write, held.approvals)
        }
        None => manager.clone(),
    };
    let mut alerts = device_id.as_ref().map(|_| manager.mobile_alerts().subscribe());
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Outgoing>(256);
    let (control_tx, mut control_rx) = mpsc::channel::<WsServerMsg>(8);
    let heard = Mutex::new(Instant::now());

    let revoked = async {
        let (Some(rev), Some(dev)) = (revocations.as_mut(), &device_id) else {
            return std::future::pending::<bool>().await;
        };
        loop {
            match rev.recv().await {
                Ok(id) if id == *dev => return true,
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if scope.as_ref().is_some_and(|s| s().is_none()) { return true; }
                }
                Err(broadcast::error::RecvError::Closed) => return false,
            }
        }
    };

    let read = async {
        let mut tasks = JoinSet::new();
        let hello = |capabilities, order: &[CookOrderProjection]| WsServerMsg::Hello {
            v: PROTOCOL_VERSION,
            epoch: view.inner.epoch.clone(),
            capabilities,
            cook_order: order.to_vec(),
            threads: view.list_threads(),
        };
        let (complete, mut probe) = oneshot::channel();
        let pm = view.clone();
        tasks.spawn(async move { let _ = complete.send(pm.probe_capabilities().await); });
        tokio::pin!(cook_order);
        let (fast, order) = tokio::join!(timeout(HELLO_BUDGET, &mut probe), timeout(HELLO_BUDGET, &mut cook_order));
        let (mut awaiting_order, mut probing) = (order.is_err(), fast.is_err());
        let mut order = order.unwrap_or_default();
        let caps = fast.ok().and_then(|r| r.ok()).or_else(|| view.cached_capabilities(false)).unwrap_or_default();
        if control_tx.send(hello(caps, &order)).await.is_err() { return; }

        let mut subs = HashMap::<String, AbortHandle>::new();
        let mut session_watch: Option<AbortHandle> = None;
        let slots = Arc::new(Semaphore::new(MAX_COMMANDS));
        'socket: loop {
            let frame = tokio::select! {
                caps = &mut probe, if probing => {
                    probing = false;
                    if let Ok(caps) = caps && control_tx.send(hello(caps, &order)).await.is_err() { break; }
                    continue;
                }
                ready = &mut cook_order, if awaiting_order => {
                    awaiting_order = false;
                    order = ready;
                    if control_tx.send(WsServerMsg::CookOrderUpdated { cook_order: order.clone() }).await.is_err() { break; }
                    continue;
                }
                res = async { alerts.as_mut().unwrap().recv().await }, if alerts.is_some() => {
                    match res {
                        Ok(alert) => {
                            if tx.send(Outgoing::Msg(WsServerMsg::MobileAlert { alert })).await.is_err() { break; }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                    continue;
                }
                frame = source.next() => match frame { Some(Ok(f)) => f, _ => break },
            };
            while tasks.try_join_next().is_some() {}
            *lock(&heard) = Instant::now();
            let data = match frame {
                Message::Text(d) => d,
                Message::Close(_) => break,
                _ => continue,
            };
            let mut replies = Vec::new();
            match serde_json::from_str::<WsClientMsg>(&data) {
                Ok(WsClientMsg::Ping { ts }) => replies.push(WsServerMsg::Pong { ts }),
                Ok(WsClientMsg::Unsubscribe { thread_ids }) => {
                    for id in thread_ids { if let Some(t) = subs.remove(&id) { t.abort(); } }
                }
                Ok(WsClientMsg::UnwatchSession { .. }) => {
                    if let Some(h) = session_watch.take() { h.abort(); }
                }
                Ok(WsClientMsg::WatchSession { provider, session_id }) => {
                    if let Some(h) = session_watch.take() { h.abort(); }
                    if session_id.is_empty() || session_id.len() > MAX_THREAD_ID {
                        replies.push(ws_err(None, "session_not_found", "Invalid session id"));
                    } else if let Some(w) = watcher.clone() {
                        session_watch = Some(tasks.spawn(watch_session(
                            view.clone(),
                            tx.clone(),
                            w,
                            provider,
                            session_id,
                            view.is_remote(),
                        )));
                    } else {
                        replies.push(ws_err(None, "session_not_found", "Session watching unavailable"));
                    }
                }
                Ok(WsClientMsg::Subscribe { targets }) => {
                    for target in targets {
                        let id = target.thread_id.clone();
                        if let Some(t) = subs.remove(&id) { t.abort(); }
                        subs.retain(|_, t| !t.is_finished());
                        if id.len() > MAX_THREAD_ID {
                            replies.push(thread_gone(id));
                        } else if subs.len() >= MAX_SUBSCRIPTIONS {
                            replies.push(ws_err(None, "subscription_limit", "Too many thread subscriptions on this connection"));
                        } else {
                            subs.insert(id, tasks.spawn(stream(view.clone(), tx.clone(), target)));
                        }
                    }
                }
                Ok(cmd) => match slots.clone().try_acquire_owned() {
                    Ok(slot) => {
                        let mut pending = Box::pin(command(acting(), cmd));
                        match std::future::poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx))).await {
                            Poll::Ready(ack) => replies.push(ack),
                            Poll::Pending => {
                                let tx = tx.clone();
                                tasks.spawn(async move {
                                    let _slot = slot;
                                    let _ = tx.send(Outgoing::Msg(pending.await)).await;
                                });
                            }
                        }
                    }
                    Err(_) => replies.push(match target(&cmd) {
                        Some((command_id, thread_id)) => WsServerMsg::CommandAck {
                            command_id, ok: false, error: Some("command_queue_full".into()), thread_id, turn_id: None,
                        },
                        None => ws_err(None, "invalid_command", "Expected a mutation"),
                    }),
                },
                Err(_) => replies.push(ws_err(None, "invalid_message", "Invalid client message")),
            }
            for msg in replies {
                if control_tx.send(msg).await.is_err() { break 'socket; }
            }
        }
    };

    let write = async {
        let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let outgoing = tokio::select! {
                biased;
                _ = ping.tick() => None,
                Some(ctrl) = control_rx.recv() => Some(Outgoing::Msg(ctrl)),
                Some(ev) = rx.recv() => Some(ev),
            };
            let frame = match outgoing {
                None => {
                    if lock(&heard).elapsed() >= PONG_TIMEOUT { break; }
                    Message::Ping(Default::default())
                }
                Some(Outgoing::Wire { thread_id, frame }) => {
                    if view.is_remote() && view.ensure_visible(&thread_id).is_err() { continue; }
                    Message::Text(frame)
                }
                Some(Outgoing::Msg(mut msg)) => {
                    if view.is_remote() {
                        let id = match &mut msg {
                            WsServerMsg::Hello { threads, .. } => { *threads = view.list_threads(); None }
                            WsServerMsg::MobileAlert { alert } => {
                                if !view.alert_visible(alert) || scope.as_ref().and_then(|s| s()).is_none() {
                                    continue;
                                }
                                None
                            }
                            WsServerMsg::Snapshot { snapshot } => Some(&snapshot.thread.thread_id),
                            WsServerMsg::HistoryExpired { thread_id, .. } => Some(&*thread_id),
                            WsServerMsg::Event { event } => Some(&event.thread_id),
                            _ => None,
                        };
                        if id.is_some_and(|id| view.ensure_visible(id).is_err()) { continue; }
                    }
                    let Ok(data) = serde_json::to_string(&msg) else { break };
                    Message::Text(data.into())
                }
            };
            if !matches!(timeout(RPC_TIMEOUT, sink.send(frame)).await, Ok(Ok(()))) { break; }
        }
    };

    let revoked = tokio::select! {
        biased;
        r = revoked => r,
        _ = read => false,
        _ = write => false,
    };
    let _ = timeout(Duration::from_millis(200), async {
        if revoked {
            let _ = sink.send(Message::Close(Some(CloseFrame { code: CLOSE_AUTH_REVOKED, reason: "auth_revoked".into() }))).await;
        }
        let _ = sink.close().await;
    })
    .await;
}

async fn stream(m: HarnessManager, tx: mpsc::Sender<Outgoing>, target: SubscribeTarget) {
    let id = target.thread_id;
    let Some(mut live) = m.subscribe_wire(&id) else {
        let _ = tx.send(Outgoing::Msg(thread_gone(id))).await;
        return;
    };
    let mut cursor = target.after_seq;
    let mut epoch = target.epoch;
    'sub: loop {
        match m.replay_since(&id, epoch.as_deref(), cursor) {
            ReplayResult::NotFound => break,
            ReplayResult::Events(events) if epoch.is_some() || cursor > 0 => {
                for event in events {
                    epoch = Some(event.epoch.clone());
                    cursor = event.seq;
                    if tx.send(Outgoing::Msg(WsServerMsg::Event { event })).await.is_err() { return; }
                }
            }
            other => {
                if let ReplayResult::HistoryExpired { epoch, earliest_seq } = other
                    && tx.send(Outgoing::Msg(WsServerMsg::HistoryExpired { thread_id: id.clone(), epoch, earliest_seq })).await.is_err()
                {
                    return;
                }
                let Some(snapshot) = m.get_snapshot(&id) else { break };
                epoch = Some(snapshot.epoch.clone());
                cursor = snapshot.seq;
                if tx.send(Outgoing::Msg(WsServerMsg::Snapshot { snapshot })).await.is_err() { return; }
            }
        }
        loop {
            match live.recv().await {
                Ok(ref ev) if m.is_remote() && (m.ensure_visible(&id).is_err() || ev.unshared) => break 'sub,
                Ok(ev) if ev.seq <= cursor => continue,
                Ok(ev) if ev.seq == cursor + 1 => {
                    epoch = Some(ev.epoch.to_string());
                    cursor = ev.seq;
                    if tx.send(Outgoing::Wire { thread_id: ev.thread_id, frame: ev.frame }).await.is_err() { return; }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => break 'sub,
            }
        }
    }
    let _ = tx.send(Outgoing::Msg(thread_gone(id))).await;
}

async fn watch_session(
    view: HarnessManager,
    tx: mpsc::Sender<Outgoing>,
    watcher: SessionWatcher,
    provider: Provider,
    session_id: String,
    is_remote: bool,
) {
    let fetch = |w: SessionWatcher, v: HarnessManager, sid: String| {
        tokio::task::spawn_blocking(move || {
            let stamp = (w.stamp)(provider, &sid);
            let transcript = (w.load)(&v, provider, &sid, is_remote);
            (stamp, transcript)
        })
    };

    let Ok((mut last_stamp, Some(initial))) = fetch(watcher.clone(), view.clone(), session_id.clone()).await else {
        let _ = tx.send(Outgoing::Msg(ws_err(None, "session_not_found", "Session not found or no longer shared"))).await;
        return;
    };
    let fingerprint = |tr: &RemoteSessionTranscript| {
        (tr.revision, tr.status.clone(), tr.turn_completed, tr.live_activity.clone(), tr.items.len())
    };
    let mut last_fp = fingerprint(&initial);
    let mut last_was_active = initial.status == "active" || !initial.turn_completed;
    if tx.send(Outgoing::Msg(WsServerMsg::SessionSnapshot { transcript: initial })).await.is_err() {
        return;
    }

    let mut tick = tokio::time::interval_at(Instant::now() + WATCH_POLL_INTERVAL, WATCH_POLL_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut ticks_since_refresh: u32 = 0;

    loop {
        tick.tick().await;
        ticks_since_refresh = ticks_since_refresh.saturating_add(1);
        let stamp_fn = watcher.stamp.clone();
        let sid_clone = session_id.clone();
        let Ok(stamp) = tokio::task::spawn_blocking(move || (stamp_fn)(provider, &sid_clone)).await else {
            return;
        };
        let should_reload = stamp != last_stamp || (last_was_active && ticks_since_refresh >= WATCH_ACTIVE_RECHECK_TICKS);
        if !should_reload {
            continue;
        }
        ticks_since_refresh = 0;
        last_stamp = stamp;
        let load_fn = watcher.load.clone();
        let v_clone = view.clone();
        let sid_clone = session_id.clone();
        let Ok(Some(tr)) = tokio::task::spawn_blocking(move || (load_fn)(&v_clone, provider, &sid_clone, is_remote)).await else {
            let _ = tx.send(Outgoing::Msg(ws_err(None, "session_not_found", "Session not found or no longer shared"))).await;
            return;
        };
        last_was_active = tr.status == "active" || !tr.turn_completed;
        let fp = fingerprint(&tr);
        if fp != last_fp {
            last_fp = fp;
            if tx.send(Outgoing::Msg(WsServerMsg::SessionSnapshot { transcript: tr })).await.is_err() {
                return;
            }
        }
    }
}

fn target(cmd: &WsClientMsg) -> Option<(String, Option<String>)> {
    match cmd {
        WsClientMsg::CreateThread { command_id, .. } | WsClientMsg::ResolveApproval { command_id, .. } => {
            Some((command_id.clone(), None))
        }
        WsClientMsg::SendTurn { command_id, thread_id, .. }
        | WsClientMsg::SteerTurn { command_id, thread_id, .. }
        | WsClientMsg::InterruptTurn { command_id, thread_id, .. }
        | WsClientMsg::UpdateSettings { command_id, thread_id, .. }
        | WsClientMsg::CloseThread { command_id, thread_id } => Some((command_id.clone(), Some(thread_id.clone()))),
        _ => None,
    }
}

async fn command(m: HarnessManager, cmd: WsClientMsg) -> WsServerMsg {
    let Some((command_id, tid)) = target(&cmd) else {
        return ws_err(None, "invalid_command", "Expected a mutation");
    };
    let result = match cmd {
        WsClientMsg::CreateThread { provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree, .. } => {
            m.create_thread_with_worktree(provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree, &command_id)
                .await
                .map(|t| (Some(t.thread_id), t.active_turn_id))
        }
        WsClientMsg::SendTurn { thread_id, prompt, settings, attachments, .. } => {
            m.send_turn_with_attachments(&thread_id, &prompt, settings, &attachments, &command_id)
                .await
                .map(|t| (Some(t.thread_id), Some(t.turn_id)))
        }
        WsClientMsg::SteerTurn { thread_id, expected_turn_id, prompt, .. } => {
            m.steer_turn(&thread_id, &expected_turn_id, &prompt, &command_id).await.map(|()| (tid.clone(), Some(expected_turn_id)))
        }
        WsClientMsg::InterruptTurn { thread_id, turn_id, .. } => {
            m.interrupt_turn(&thread_id, turn_id.as_deref(), &command_id).await.map(|()| (tid.clone(), turn_id))
        }
        WsClientMsg::UpdateSettings { thread_id, settings, .. } => {
            m.settings_command(&thread_id, settings, &command_id).await.map(|t| (tid.clone(), t.active_turn_id))
        }
        WsClientMsg::ResolveApproval { approval_id, resolution, .. } => {
            m.approval_command(&approval_id, resolution, &command_id).await.map(|()| (None, None))
        }
        WsClientMsg::CloseThread { thread_id, .. } => {
            m.close_command(&thread_id, &command_id).await.map(|()| (tid.clone(), None))
        }
        _ => Err("invalid_command".into()),
    };
    match result {
        Ok((thread_id, turn_id)) => WsServerMsg::CommandAck { command_id, ok: true, error: None, thread_id, turn_id },
        Err(error) => WsServerMsg::CommandAck { command_id, ok: false, error: Some(error), thread_id: tid, turn_id: None },
    }
}

#[cfg(test)]
mod mobile_alert_tests {
    use super::*;
    use axum::{Router, extract::WebSocketUpgrade, routing::get};
    use tokio::io::DuplexStream;

    struct OneConnection(Option<DuplexStream>);
    impl axum::serve::Listener for OneConnection {
        type Io = DuplexStream;
        type Addr = ();
        async fn accept(&mut self) -> (DuplexStream, ()) {
            match self.0.take() {
                Some(io) => (io, ()),
                None => std::future::pending().await,
            }
        }
        fn local_addr(&self) -> std::io::Result<()> { Ok(()) }
    }

    #[tokio::test]
    async fn remote_quotas_alerts_stream_shared_events_after_hello() {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        *lock(&manager.inner.capability_cache) = Some((Instant::now(), vec![]));
        let chat: HarnessThreadSummary = serde_json::from_value(json!({
            "thread_id":"chat", "native_resume_id":"native-id", "epoch":"epoch",
            "provider":"claude", "title":"private prompt", "status":"idle",
            "settings":ProviderSettings::default_for(Provider::Claude),
            "pending_approval_count":0, "last_seq":0, "updated_at":"now", "remote_shared":true
        }))
        .unwrap();
        manager.insert(chat, "fixture".into()).unwrap();
        manager.threads_mut().get_mut("chat").unwrap().ready = true;
        let (revoke, _) = broadcast::channel::<String>(8);
        let app = Router::new().route("/ws/chat", get({
            let m = manager.clone();
            move |upgrade: WebSocketUpgrade| {
                let m = m.clone();
                let device = WsDevice {
                    id: "reader".into(),
                    revocations: revoke.subscribe(),
                    scope: Box::new(|| Some(RemoteScope { write: false, approvals: false })),
                };
                async move { upgrade.on_upgrade(move |ws| handle_harness_ws(ws, m, vec![], Some(device))) }
            }
        }));
        let (client, server) = tokio::io::duplex(8192);
        let serving = tokio::spawn(async move { axum::serve(OneConnection(Some(server)), app).await.unwrap() });
        let (mut socket, _) = tokio_tungstenite::client_async("ws://fixture.invalid/ws/chat", client).await.unwrap();
        let next = async |s: &mut tokio_tungstenite::WebSocketStream<DuplexStream>| -> WsServerMsg {
            let f = timeout(Duration::from_secs(2), s.next()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(f.to_text().unwrap()).unwrap()
        };
        assert!(matches!(next(&mut socket).await, WsServerMsg::Hello { .. }));
        assert!(manager.has_native_session(Provider::Claude, "transcript", Some("native-id")));
        manager.finish("chat", "fast", "completed", None);
        assert!(matches!(next(&mut socket).await,
            WsServerMsg::MobileAlert { alert } if alert.category == MobileAlertCategory::SessionDone && alert.seq == 1));

        manager.set_remote_shared("chat", false).unwrap();
        manager.finish("chat", "private", "completed", None);
        manager.mobile_alerts().publish(
            MobileAlertCategory::ApprovalNeeded, None, "private", "",
            MobileAlertTarget::Thread { thread_id: "chat".into(), thread_epoch: Some("epoch".into()), approval_id: Some("id".into()) },
        );
        let quota = manager.mobile_alerts().publish(MobileAlertCategory::QuotaReset, None, "reset", "", MobileAlertTarget::Quotas);
        assert!(matches!(next(&mut socket).await, WsServerMsg::MobileAlert { alert } if alert == quota && alert.seq == 3));
        serving.abort();
    }

    #[tokio::test]
    async fn watch_session_pushes_initial_and_live_session_snapshots() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        *lock(&manager.inner.capability_cache) = Some((Instant::now(), vec![]));
        let rev = Arc::new(AtomicU64::new(1));
        let rev_stamp = rev.clone();
        let rev_load = rev.clone();
        let watcher = SessionWatcher {
            stamp: Arc::new(move |_, id| (id == "conv-1").then(|| (rev_stamp.load(Ordering::SeqCst) as u128, 100, false))),
            load: Arc::new(move |_, p, id, _| {
                if id != "conv-1" { return None; }
                let r = rev_load.load(Ordering::SeqCst);
                Some(RemoteSessionTranscript {
                    id: id.into(), provider: p, title: "Watch test".into(), cwd: None, project: None,
                    cli_resumable: false, status: if r == 1 { "active" } else { "recent" }.into(),
                    turn_completed: r > 1, active_run: false, live_activity: (r == 1).then(|| "Running".into()),
                    updated_at: Some("2026-12-11T00:00:00Z".into()), revision: r, latest_plan: vec![], items: vec![],
                })
            }),
        };
        let app = Router::new().route("/ws/chat", get({
            let m = manager.clone();
            move |upgrade: WebSocketUpgrade| {
                let (m, w) = (m.clone(), watcher.clone());
                async move { upgrade.on_upgrade(move |ws| serve_ws_with_watcher(ws, m, std::future::ready(vec![]), None, Some(w))) }
            }
        }));
        let (client, server) = tokio::io::duplex(8192);
        let serving = tokio::spawn(async move { axum::serve(OneConnection(Some(server)), app).await.unwrap() });
        let (mut socket, _) = tokio_tungstenite::client_async("ws://fixture.invalid/ws/chat", client).await.unwrap();
        let next = async |s: &mut tokio_tungstenite::WebSocketStream<DuplexStream>| -> WsServerMsg {
            let f = timeout(Duration::from_secs(3), s.next()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(f.to_text().unwrap()).unwrap()
        };
        assert!(matches!(next(&mut socket).await, WsServerMsg::Hello { .. }));
        let watch_msg = serde_json::to_string(&WsClientMsg::WatchSession { provider: Provider::Antigravity, session_id: "conv-1".into() }).unwrap();
        socket.send(tokio_tungstenite::tungstenite::Message::Text(watch_msg.into())).await.unwrap();
        assert!(matches!(next(&mut socket).await, WsServerMsg::SessionSnapshot { transcript } if transcript.revision == 1 && !transcript.turn_completed));
        rev.store(2, Ordering::SeqCst);
        assert!(matches!(next(&mut socket).await, WsServerMsg::SessionSnapshot { transcript } if transcript.revision == 2 && transcript.turn_completed && transcript.status == "recent"));
        serving.abort();
    }
}
