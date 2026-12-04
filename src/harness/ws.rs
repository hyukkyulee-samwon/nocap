use super::*;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::task::{AbortHandle, JoinSet};

pub async fn handle_harness_ws(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: Vec<CookOrderProjection>,
    allow_write: bool,
    allow_approvals: bool,
    mut revoke_rx: Option<broadcast::Receiver<String>>,
    device_id: Option<String>,
) {
    let manager = if device_id.is_some() {
        manager.remote_only()
    } else {
        manager
    };
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<WsServerMsg>(256);
    let revoked = async {
        let (Some(revocations), Some(device)) = (revoke_rx.as_mut(), device_id) else {
            return std::future::pending::<()>().await;
        };
        loop {
            match revocations.recv().await {
                Ok(id) if id != device => continue,
                // Lost revocations can include this device.
                _ => return,
            }
        }
    };
    let read = async {
        let mut tasks = JoinSet::new();
        let hello = |capabilities| WsServerMsg::Hello {
            v: PROTOCOL_VERSION,
            epoch: manager.inner.epoch.clone(),
            capabilities,
            cook_order: cook_order.clone(),
            threads: manager.list_threads(),
        };
        // Keep the handshake progressing even while a command waits for the same CLI.
        let (complete, mut probe) = oneshot::channel();
        let probe_manager = manager.clone();
        tasks.spawn(async move {
            let _ = complete.send(probe_manager.probe_capabilities().await);
        });
        let fast = timeout(Duration::from_millis(750), &mut probe).await;
        let mut probing = fast.is_err();
        let capabilities = fast
            .ok()
            .and_then(|result| result.ok())
            .or_else(|| manager.cached_capabilities(false))
            .unwrap_or_default();
        if tx.send(hello(capabilities)).await.is_err() {
            return;
        }
        let mut subscriptions = HashMap::<String, AbortHandle>::new();
        loop {
            let frame = tokio::select! {
                caps = &mut probe, if probing => {
                    probing = false;
                    if let Ok(caps) = caps && tx.send(hello(caps)).await.is_err() { break; }
                    continue;
                }
                frame = source.next() => match frame { Some(Ok(frame)) => frame, _ => break },
            };
            while tasks.try_join_next().is_some() {}
            let data = match frame {
                Message::Text(data) => data,
                Message::Close(_) => break,
                _ => continue,
            };
            let result = match serde_json::from_str::<WsClientMsg>(&data) {
                Ok(WsClientMsg::Ping { ts }) => Some(WsServerMsg::Pong { ts }),
                Ok(WsClientMsg::Unsubscribe { thread_ids }) => {
                    for id in thread_ids {
                        if let Some(task) = subscriptions.remove(&id) {
                            task.abort();
                        }
                    }
                    None
                }
                Ok(WsClientMsg::Subscribe { targets }) => {
                    for target in targets {
                        let id = target.thread_id.clone();
                        if let Some(task) = subscriptions.remove(&id) {
                            task.abort();
                        }
                        subscriptions
                            .insert(id, tasks.spawn(stream(manager.clone(), tx.clone(), target)));
                    }
                    None
                }
                Ok(cmd) => Some(command(&manager, cmd, allow_write, allow_approvals).await),
                Err(_) => Some(WsServerMsg::Error {
                    code: "invalid_message".into(),
                    message: "Invalid client message".into(),
                }),
            };
            if let Some(msg) = result
                && tx.send(msg).await.is_err()
            {
                break;
            }
        }
    };
    let write = async {
        while let Some(mut msg) = rx.recv().await {
            // Recheck queued frames at the socket boundary after a desktop unshare.
            if manager.remote_only {
                let id = match &mut msg {
                    WsServerMsg::Hello { threads, .. } => {
                        *threads = manager.list_threads();
                        None
                    }
                    WsServerMsg::Snapshot { snapshot } => Some(&snapshot.thread.thread_id),
                    WsServerMsg::HistoryExpired { thread_id, .. } => Some(&*thread_id),
                    WsServerMsg::Event { event } => Some(&event.thread_id),
                    _ => None,
                };
                if id.is_some_and(|id| manager.ensure_visible(id).is_err()) {
                    continue;
                }
            }
            let Ok(data) = serde_json::to_string(&msg) else {
                break;
            };
            if !matches!(
                timeout(RPC_TIMEOUT, sink.send(Message::Text(data.into()))).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    };
    tokio::select! {
        biased;
        _ = revoked => {}
        _ = write => {}
        _ = read => {}
    }
    let _ = timeout(Duration::from_millis(200), sink.close()).await;
}
async fn stream(m: HarnessManager, tx: mpsc::Sender<WsServerMsg>, target: SubscribeTarget) {
    let id = target.thread_id;
    let Some(mut live) = m.subscribe_thread(&id) else {
        let _ = tx
            .send(WsServerMsg::Error {
                code: "thread_not_found".into(),
                message: id,
            })
            .await;
        return;
    };
    let mut cursor = target.after_seq;
    let mut epoch = target.epoch;
    loop {
        match m.replay_since(&id, epoch.as_deref(), cursor) {
            ReplayResult::NotFound => return,
            ReplayResult::Events(events) if epoch.is_some() || cursor > 0 => {
                for event in events {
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
                    return;
                };
                cursor = snapshot.seq;
                if tx.send(WsServerMsg::Snapshot { snapshot }).await.is_err() {
                    return;
                }
            }
        }
        epoch = Some(m.inner.epoch.clone());
        loop {
            match live.recv().await {
                Ok(ref event)
                    if m.remote_only
                        && (m.ensure_visible(&id).is_err()
                            || matches!(&event.payload, Payload::ThreadUpdated { thread } if !thread.remote_shared)) =>
                {
                    return;
                }
                Ok(event) if event.seq <= cursor => continue,
                Ok(event) if event.seq == cursor + 1 => {
                    cursor = event.seq;
                    if tx.send(WsServerMsg::Event { event }).await.is_err() {
                        return;
                    }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}
async fn command(
    m: &HarnessManager,
    cmd: WsClientMsg,
    write: bool,
    approvals: bool,
) -> WsServerMsg {
    let (command_id, tid) = match &cmd {
        WsClientMsg::CreateThread { command_id, .. }
        | WsClientMsg::ResolveApproval { command_id, .. } => (command_id.clone(), None),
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
        } => (command_id.clone(), Some(thread_id.clone())),
        _ => {
            return WsServerMsg::Error {
                code: "invalid_command".into(),
                message: "Expected a mutation".into(),
            };
        }
    };
    let permitted = if matches!(cmd, WsClientMsg::ResolveApproval { .. }) {
        approvals
    } else {
        write
    };
    let result = if !permitted {
        Err("permission_denied".into())
    } else {
        match cmd {
            WsClientMsg::CreateThread {
                provider,
                cwd,
                resume_id,
                settings,
                initial_prompt,
                ..
            } => m
                .create_thread(
                    provider,
                    cwd,
                    resume_id,
                    settings,
                    initial_prompt,
                    &command_id,
                )
                .await
                .map(|t| (Some(t.thread_id), t.active_turn_id)),
            WsClientMsg::SendTurn {
                thread_id,
                prompt,
                settings,
                ..
            } => m
                .send_turn(&thread_id, &prompt, settings, &command_id)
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
            _ => Err("invalid_command".into()),
        }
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
