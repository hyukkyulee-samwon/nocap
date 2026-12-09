use super::*;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use std::task::Poll;
use tokio::{
    sync::Semaphore,
    task::{AbortHandle, JoinSet},
    time::MissedTickBehavior,
};

/// Idle tunnels drop quiet connections, so the server pings well inside their timeout.
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// A peer that sent nothing for this long, not even a pong, is gone.
const PONG_TIMEOUT: Duration = Duration::from_secs(60);
const HELLO_BUDGET: Duration = Duration::from_millis(750);
const MAX_SUBSCRIPTIONS: usize = 64;
const MAX_THREAD_ID: usize = 128;
/// Commands one connection may have waiting for their acknowledgement.
const MAX_COMMANDS: usize = 32;
/// Tells the client its grant is gone and it has to pair again.
const CLOSE_AUTH_REVOKED: u16 = 4401;
const THREAD_GONE: &str = "Thread not found or no longer shared";

/// The paired device behind a remote socket. Desktop sockets pass `None`.
pub struct WsDevice {
    pub id: String,
    pub revocations: broadcast::Receiver<String>,
    /// Read again for every command, so a scope edit applies without a reconnect.
    /// `None` means the grant no longer exists.
    pub scope: Box<dyn Fn() -> Option<RemoteScope> + Send + Sync>,
}

fn thread_gone(id: String) -> WsServerMsg {
    WsServerMsg::Error {
        thread_id: Some(id),
        code: "thread_not_found".into(),
        message: THREAD_GONE.into(),
    }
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

pub async fn serve_ws(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: impl Future<Output = Vec<CookOrderProjection>> + Send,
    device: Option<WsDevice>,
) {
    let (device_id, mut revocations, scope) = match device {
        Some(device) => (Some(device.id), Some(device.revocations), Some(device.scope)),
        None => (None, None, None),
    };
    // Reads never need a scope. Each command acts with the scopes the device holds then.
    let view = if scope.is_some() {
        manager.remote_only()
    } else {
        manager.clone()
    };
    let acting = || match &scope {
        Some(scope) => {
            let held = scope().unwrap_or(RemoteScope {
                write: false,
                approvals: false,
            });
            manager.with_remote_scope(held.write, held.approvals)
        }
        None => manager.clone(),
    };
    let mut alerts = device_id
        .as_ref()
        .map(|_| manager.mobile_alerts().subscribe());
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<WsServerMsg>(256);
    // Hello leads this queue so even a ping sent during the upgrade follows Hello.
    let (control_tx, mut control_rx) = mpsc::channel::<WsServerMsg>(8);
    let heard = Mutex::new(Instant::now());
    // Resolves to whether this device's grant was withdrawn.
    let revoked = async {
        let (Some(revocations), Some(device)) = (revocations.as_mut(), &device_id) else {
            return std::future::pending::<bool>().await;
        };
        loop {
            match revocations.recv().await {
                Ok(id) if id == *device => return true,
                Ok(_) => continue,
                // A lost notice may have been this device's.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if scope.as_ref().is_some_and(|scope| scope().is_none()) {
                        return true;
                    }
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
        // Keep the handshake progressing even while a command waits for the same CLI.
        let (complete, mut probe) = oneshot::channel();
        let probe_manager = view.clone();
        tasks.spawn(async move {
            let _ = complete.send(probe_manager.probe_capabilities().await);
        });
        tokio::pin!(cook_order);
        let (fast, order) = tokio::join!(
            timeout(HELLO_BUDGET, &mut probe),
            timeout(HELLO_BUDGET, &mut cook_order),
        );
        let mut awaiting_order = order.is_err();
        let mut order = order.unwrap_or_default();
        let mut probing = fast.is_err();
        let capabilities = fast
            .ok()
            .and_then(|result| result.ok())
            .or_else(|| view.cached_capabilities(false))
            .unwrap_or_default();
        if control_tx.send(hello(capabilities, &order)).await.is_err() {
            return;
        }
        let mut subscriptions = HashMap::<String, AbortHandle>::new();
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
                result = async { alerts.as_mut().unwrap().recv().await }, if alerts.is_some() => {
                    match result {
                        Ok(alert) => {
                            if tx.send(WsServerMsg::MobileAlert { alert }).await.is_err() { break; }
                        }
                        // Reconnect/bootstrap restores the retained tail after an overrun.
                        Err(_) => break,
                    }
                    continue;
                }
                frame = source.next() => match frame { Some(Ok(frame)) => frame, _ => break },
            };
            while tasks.try_join_next().is_some() {}
            // Any frame proves the peer is there, including the pong to our ping.
            *lock(&heard) = Instant::now();
            let data = match frame {
                Message::Text(data) => data,
                Message::Close(_) => break,
                _ => continue,
            };
            let mut replies = Vec::new();
            match serde_json::from_str::<WsClientMsg>(&data) {
                Ok(WsClientMsg::Ping { ts }) => replies.push(WsServerMsg::Pong { ts }),
                Ok(WsClientMsg::Unsubscribe { thread_ids }) => {
                    for id in thread_ids {
                        if let Some(task) = subscriptions.remove(&id) {
                            task.abort();
                        }
                    }
                }
                Ok(WsClientMsg::Subscribe { targets }) => {
                    for target in targets {
                        let id = target.thread_id.clone();
                        if let Some(task) = subscriptions.remove(&id) {
                            task.abort();
                        }
                        subscriptions.retain(|_, task| !task.is_finished());
                        if id.len() > MAX_THREAD_ID {
                            replies.push(thread_gone(id));
                        } else if subscriptions.len() >= MAX_SUBSCRIPTIONS {
                            replies.push(WsServerMsg::Error {
                                thread_id: None,
                                code: "subscription_limit".into(),
                                message: "Too many thread subscriptions on this connection".into(),
                            });
                        } else {
                            let task = tasks.spawn(stream(view.clone(), tx.clone(), target));
                            subscriptions.insert(id, task);
                        }
                    }
                }
                Ok(cmd) => match slots.clone().try_acquire_owned() {
                    Ok(slot) => {
                        // Run the command up to its first wait right here. That is where
                        // it takes its place in the thread's queue, so commands keep the
                        // order they arrived in. Waiting for the result must not hold up
                        // pings, subscriptions, interrupts or approvals behind it.
                        let mut pending = Box::pin(command(acting(), cmd));
                        let first =
                            std::future::poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx)));
                        match first.await {
                            Poll::Ready(ack) => replies.push(ack),
                            Poll::Pending => {
                                let tx = tx.clone();
                                tasks.spawn(async move {
                                    let _slot = slot;
                                    let ack = pending.await;
                                    let _ = tx.send(ack).await;
                                });
                            }
                        }
                    }
                    Err(_) => replies.push(match target(&cmd) {
                        Some((command_id, thread_id)) => WsServerMsg::CommandAck {
                            command_id,
                            ok: false,
                            error: Some("command_queue_full".into()),
                            thread_id,
                            turn_id: None,
                        },
                        None => invalid_command(),
                    }),
                },
                Err(_) => replies.push(WsServerMsg::Error {
                    thread_id: None,
                    code: "invalid_message".into(),
                    message: "Invalid client message".into(),
                }),
            }
            for msg in replies {
                if control_tx.send(msg).await.is_err() {
                    break 'socket;
                }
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
                Some(control) = control_rx.recv() => Some(control),
                Some(event) = rx.recv() => Some(event),
            };
            let frame = match outgoing {
                None => {
                    if lock(&heard).elapsed() >= PONG_TIMEOUT {
                        break;
                    }
                    Message::Ping(Default::default())
                }
                Some(mut msg) => {
                    // Recheck queued frames at the socket boundary after a desktop unshare.
                    if view.is_remote() {
                        let id = match &mut msg {
                            WsServerMsg::Hello { threads, .. } => {
                                *threads = view.list_threads();
                                None
                            }
                            WsServerMsg::MobileAlert { alert } => {
                                if !view.alert_visible(alert)
                                    || scope.as_ref().and_then(|scope| scope()).is_none()
                                {
                                    continue;
                                }
                                None
                            }
                            WsServerMsg::Snapshot { snapshot } => Some(&snapshot.thread.thread_id),
                            WsServerMsg::HistoryExpired { thread_id, .. } => Some(&*thread_id),
                            WsServerMsg::Event { event } => Some(&event.thread_id),
                            _ => None,
                        };
                        if id.is_some_and(|id| view.ensure_visible(id).is_err()) {
                            continue;
                        }
                    }
                    let Ok(data) = serde_json::to_string(&msg) else {
                        break;
                    };
                    Message::Text(data.into())
                }
            };
            if !matches!(
                timeout(RPC_TIMEOUT, sink.send(frame)).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    let revoked = tokio::select! {
        biased;
        revoked = revoked => revoked,
        _ = read => false,
        _ = write => false,
    };
    let _ = timeout(Duration::from_millis(200), async {
        if revoked {
            let frame = CloseFrame {
                code: CLOSE_AUTH_REVOKED,
                reason: "auth_revoked".into(),
            };
            let _ = sink.send(Message::Close(Some(frame))).await;
        }
        let _ = sink.close().await;
    })
    .await;
}
async fn stream(m: HarnessManager, tx: mpsc::Sender<WsServerMsg>, target: SubscribeTarget) {
    let id = target.thread_id;
    let Some(mut live) = m.subscribe_thread(&id) else {
        let _ = tx.send(thread_gone(id)).await;
        return;
    };
    let mut cursor = target.after_seq;
    let mut epoch = target.epoch;
    'subscription: loop {
        match m.replay_since(&id, epoch.as_deref(), cursor) {
            ReplayResult::NotFound => break,
            ReplayResult::Events(events) if epoch.is_some() || cursor > 0 => {
                for event in events {
                    epoch = Some(event.epoch.clone());
                    cursor = event.seq;
                    if tx.send(WsServerMsg::Event { event }).await.is_err() {
                        return;
                    }
                }
            }
            other => {
                if let ReplayResult::HistoryExpired {
                    epoch,
                    earliest_seq,
                } = other
                    && tx
                        .send(WsServerMsg::HistoryExpired {
                            thread_id: id.clone(),
                            epoch,
                            earliest_seq,
                        })
                        .await
                        .is_err()
                {
                    return;
                }
                let Some(snapshot) = m.get_snapshot(&id) else {
                    break;
                };
                epoch = Some(snapshot.epoch.clone());
                cursor = snapshot.seq;
                if tx.send(WsServerMsg::Snapshot { snapshot }).await.is_err() {
                    return;
                }
            }
        }
        loop {
            match live.recv().await {
                Ok(ref event)
                    if m.is_remote()
                        && (m.ensure_visible(&id).is_err()
                            || matches!(&event.payload, Payload::ThreadUpdated { thread } if !thread.remote_shared)) =>
                {
                    break 'subscription;
                }
                Ok(event) if event.seq <= cursor => continue,
                Ok(event) if event.seq == cursor + 1 => {
                    epoch = Some(event.epoch.clone());
                    cursor = event.seq;
                    if tx.send(WsServerMsg::Event { event }).await.is_err() {
                        return;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => break 'subscription,
            }
        }
    }
    // The thread was unshared or closed under the subscription. Without this the client
    // keeps a dead subscription and shows a thread that will never update again.
    let _ = tx.send(thread_gone(id)).await;
}
fn invalid_command() -> WsServerMsg {
    WsServerMsg::Error {
        thread_id: None,
        code: "invalid_command".into(),
        message: "Expected a mutation".into(),
    }
}
/// The command ID and thread a mutation names.
fn target(cmd: &WsClientMsg) -> Option<(String, Option<String>)> {
    match cmd {
        WsClientMsg::CreateThread { command_id, .. }
        | WsClientMsg::ResolveApproval { command_id, .. } => Some((command_id.clone(), None)),
        WsClientMsg::SendTurn {
            command_id,
            thread_id,
            ..
        }
        | WsClientMsg::SteerTurn {
            command_id,
            thread_id,
            ..
        }
        | WsClientMsg::InterruptTurn {
            command_id,
            thread_id,
            ..
        }
        | WsClientMsg::UpdateSettings {
            command_id,
            thread_id,
            ..
        }
        | WsClientMsg::CloseThread {
            command_id,
            thread_id,
        } => Some((command_id.clone(), Some(thread_id.clone()))),
        _ => None,
    }
}
/// The manager refuses what the device's scopes do not cover.
async fn command(m: HarnessManager, cmd: WsClientMsg) -> WsServerMsg {
    let Some((command_id, tid)) = target(&cmd) else {
        return invalid_command();
    };
    let result = match cmd {
        WsClientMsg::CreateThread {
            provider,
            cwd,
            resume_id,
            continue_from,
            settings,
            initial_prompt,
            create_worktree,
            ..
        } => m
            .create_thread_with_worktree(
                provider,
                cwd,
                resume_id,
                continue_from,
                settings,
                initial_prompt,
                create_worktree,
                &command_id,
            )
            .await
            .map(|t| (Some(t.thread_id), t.active_turn_id)),
        WsClientMsg::SendTurn {
            thread_id,
            prompt,
            settings,
            attachments,
            ..
        } => m
            .send_turn_with_attachments(&thread_id, &prompt, settings, &attachments, &command_id)
            .await
            .map(|t| (Some(t.thread_id), Some(t.turn_id))),
        WsClientMsg::SteerTurn {
            thread_id,
            expected_turn_id,
            prompt,
            ..
        } => m
            .steer_turn(&thread_id, &expected_turn_id, &prompt, &command_id)
            .await
            .map(|()| (tid.clone(), Some(expected_turn_id))),
        WsClientMsg::InterruptTurn {
            thread_id, turn_id, ..
        } => m
            .interrupt_turn(&thread_id, turn_id.as_deref(), &command_id)
            .await
            .map(|()| (tid.clone(), turn_id)),
        WsClientMsg::UpdateSettings {
            thread_id,
            settings,
            ..
        } => m
            .settings_command(&thread_id, settings, &command_id)
            .await
            .map(|t| (tid.clone(), t.active_turn_id)),
        WsClientMsg::ResolveApproval {
            approval_id,
            resolution,
            ..
        } => m
            .approval_command(&approval_id, resolution, &command_id)
            .await
            .map(|()| (None, None)),
        WsClientMsg::CloseThread { thread_id, .. } => m
            .close_command(&thread_id, &command_id)
            .await
            .map(|()| (tid.clone(), None)),
        _ => Err("invalid_command".into()),
    };
    match result {
        Ok((thread_id, turn_id)) => WsServerMsg::CommandAck {
            command_id,
            ok: true,
            error: None,
            thread_id,
            turn_id,
        },
        Err(error) => WsServerMsg::CommandAck {
            command_id,
            ok: false,
            error: Some(error),
            thread_id: tid,
            turn_id: None,
        },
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
        fn local_addr(&self) -> std::io::Result<()> {
            Ok(())
        }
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
        let app = Router::new().route(
            "/ws/chat",
            get({
                let manager = manager.clone();
                move |upgrade: WebSocketUpgrade| {
                    let manager = manager.clone();
                    let device = WsDevice {
                        id: "reader".into(),
                        revocations: revoke.subscribe(),
                        scope: Box::new(|| {
                            Some(RemoteScope {
                                write: false,
                                approvals: false,
                            })
                        }),
                    };
                    async move {
                        upgrade.on_upgrade(move |ws| {
                            handle_harness_ws(ws, manager, vec![], Some(device))
                        })
                    }
                }
            }),
        );
        let (client, server) = tokio::io::duplex(8192);
        let serving =
            tokio::spawn(
                async move { axum::serve(OneConnection(Some(server)), app).await.unwrap() },
            );
        let (mut socket, _) =
            tokio_tungstenite::client_async("ws://fixture.invalid/ws/chat", client)
                .await
                .unwrap();
        async fn next(
            socket: &mut tokio_tungstenite::WebSocketStream<DuplexStream>,
        ) -> WsServerMsg {
            let frame = timeout(Duration::from_secs(2), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }
        assert!(matches!(next(&mut socket).await, WsServerMsg::Hello { .. }));
        assert!(manager.has_native_session(Provider::Claude, "transcript", Some("native-id")));
        manager.finish("chat", "fast", "completed", None);
        assert!(matches!(next(&mut socket).await,
            WsServerMsg::MobileAlert { alert } if alert.category == MobileAlertCategory::SessionDone && alert.seq == 1));

        manager.set_remote_shared("chat", false).unwrap();
        manager.finish("chat", "private", "completed", None);
        // Simulate an already queued notification arriving after an unshare.
        manager.mobile_alerts().publish(
            MobileAlertCategory::ApprovalNeeded,
            None,
            "private",
            "",
            MobileAlertTarget::Thread {
                thread_id: "chat".into(),
                thread_epoch: Some("epoch".into()),
                approval_id: Some("id".into()),
            },
        );
        let quota = manager.mobile_alerts().publish(
            MobileAlertCategory::QuotaReset,
            None,
            "reset",
            "",
            MobileAlertTarget::Quotas,
        );
        assert!(
            matches!(next(&mut socket).await, WsServerMsg::MobileAlert { alert } if alert == quota && alert.seq == 3)
        );
        serving.abort();
    }
}
