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
        let hello = WsServerMsg::Hello {
            v: PROTOCOL_VERSION,
            epoch: manager.0.epoch.clone(),
            capabilities: manager.probe_capabilities().await,
            cook_order,
            threads: manager.list_threads(),
        };
        if tx.send(hello).await.is_err() {
            return;
        }
        let mut subscriptions = HashMap::<String, AbortHandle>::new();
        let mut tasks = JoinSet::new();
        while let Some(Ok(frame)) = source.next().await {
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
        while let Some(msg) = rx.recv().await {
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
        epoch = Some(m.0.epoch.clone());
        loop {
            match live.recv().await {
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
