use super::*;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use futures_util::{SinkExt, StreamExt};
use std::{task::Poll, time::SystemTime};
use tokio::{
    sync::Semaphore,
    task::{AbortHandle, JoinSet},
    time::MissedTickBehavior,
};

const PING_INTERVAL: Duration = Duration::from_secs(240);
const PONG_TIMEOUT: Duration = Duration::from_secs(360);
const HEARTBEAT_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const PROXY_PING_INTERVAL: Duration = Duration::from_secs(65);
const PROXY_HEARTBEAT_CHECK_INTERVAL: Duration = Duration::from_secs(20);
const PROXY_PONG_TIMEOUT: Duration = Duration::from_secs(180);
const SLEEP_WALL_MIN_MONO: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WsHeartbeat {
    pub ping_interval: Duration,
    pub check_interval: Duration,
    pub pong_timeout: Duration,
}

impl WsHeartbeat {
    pub const fn direct() -> Self {
        Self {
            ping_interval: PING_INTERVAL,
            check_interval: HEARTBEAT_CHECK_INTERVAL,
            pong_timeout: PONG_TIMEOUT,
        }
    }

    pub const fn cloudflare_proxy() -> Self {
        Self {
            ping_interval: PROXY_PING_INTERVAL,
            check_interval: PROXY_HEARTBEAT_CHECK_INTERVAL,
            pong_timeout: PROXY_PONG_TIMEOUT,
        }
    }
}
pub(super) const HELLO_BUDGET: Duration = Duration::from_millis(750);
/// Between two notes that the list of chats has changed. Each makes the phone load it.
const ROSTER_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 2_000 });
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(400);
const WATCH_ACTIVE_RECHECK_TICKS: u32 = 5;
const REMOTE_WATCH_POLL_INTERVAL: Duration = Duration::from_millis(1_500);
const REMOTE_WATCH_ACTIVE_RECHECK_TICKS: u32 = 3;
const WATCH_MISS_TOLERANCE: u32 = 3;
const MAX_SUBSCRIPTIONS: usize = 64;
const MAX_THREAD_ID: usize = 128;
const MAX_COMMANDS: usize = 32;
const MAX_UNFLUSHED_FRAMES: usize = 64;
const MAX_UNFLUSHED_BYTES: usize = 32 * 1024;
const CLOSE_AUTH_REVOKED: u16 = 4401;

struct LastHeard {
    monotonic: Instant,
    wall: SystemTime,
}

impl LastHeard {
    fn now() -> Self { Self { monotonic: Instant::now(), wall: SystemTime::now() } }

    fn expired(&self, pong_timeout: Duration) -> bool {
        // On macOS the monotonic clock can pause while the machine sleeps.
        // Require a minimal monotonic window so a sudden forward NTP step while
        // awake lets the next ping/pong succeed instead of dropping every socket.
        let mono = self.monotonic.elapsed();
        mono >= pong_timeout || (mono >= SLEEP_WALL_MIN_MONO && self.wall.elapsed().is_ok_and(|age| age >= pong_timeout))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionStamp {
    pub path: PathBuf,
    pub modified: std::time::SystemTime,
    pub len: u64,
    pub identity: (u64, u64),
    pub active_run: bool,
}

pub struct WatchedTranscript {
    pub transcript: RemoteSessionTranscript,
    pub resume_id: Option<String>,
}

pub type SessionStampFn = Arc<dyn Fn(Provider, &str) -> Option<SessionStamp> + Send + Sync>;
pub type SessionLoadFn =
    Arc<dyn Fn(&HarnessManager, Provider, &str, bool) -> Option<WatchedTranscript> + Send + Sync>;

#[derive(Clone)]
pub struct SessionWatcher {
    pub stamp: SessionStampFn,
    pub load: SessionLoadFn,
}

pub struct WsDevice {
    pub id: String,
    pub revocations: broadcast::Receiver<String>,
    pub scope: Box<dyn Fn() -> Option<RemoteScope> + Send + Sync>,
}

pub type ResolveAttachment = Arc<dyn Fn(String) -> futures_util::future::BoxFuture<'static, Option<String>> + Send + Sync>;

#[derive(Debug)]
enum Outgoing {
    // Boxed because a `WsServerMsg` takes 840 bytes and every queued delta would need a slot that large.
    Msg(Box<WsServerMsg>),
    Watch { generation: u64, resume_id: Option<String>, msg: Box<WsServerMsg> },
    Wire { thread_id: Arc<str>, frame: Utf8Bytes },
}

/// A message about `thread_id`, serialized by the sending task. The writer still checks that the thread is visible.
fn thread_frame(thread_id: &Arc<str>, msg: &WsServerMsg) -> Option<Outgoing> {
    let frame = serde_json::to_string(msg).ok()?.into();
    Some(Outgoing::Wire { thread_id: thread_id.clone(), frame })
}

#[inline]
#[optimize(speed)]
fn watch_frame_visible(view: &HarnessManager, current: u64, generation: u64, resume_id: Option<&str>, msg: &WsServerMsg) -> bool {
    if generation != current { return false; }
    if view.is_remote() {
        let target = match msg {
            WsServerMsg::SessionSnapshot { transcript } => Some((transcript.provider, transcript.id.as_str())),
            WsServerMsg::SessionDelta { delta } => Some((delta.provider, delta.id.as_str())),
            _ => None,
        };
        if let Some((provider, id)) = target {
            return view.may_resume(provider, id)
                && resume_id.is_none_or(|rid| rid == id || view.may_resume(provider, rid));
        }
    }
    true
}

fn ws_err(thread_id: Option<String>, code: &str, msg: &str) -> WsServerMsg {
    WsServerMsg::Error { thread_id, code: code.into(), message: msg.into() }
}
fn thread_gone(id: String) -> WsServerMsg {
    ws_err(Some(id), "thread_not_found", "Thread not found or no longer shared")
}
/// The chat that a message was meant for, even when the rest of it cannot be read.
fn named_thread(data: &str) -> Option<String> {
    let msg: Value = serde_json::from_str(data).ok()?;
    msg["thread_id"].as_str().filter(|id| id.len() <= MAX_THREAD_ID).map(Into::into)
}
/// `session_not_found` names no session, so clients apply it to whichever one they watch. Always tagged with its watch, so
/// the writer drops it once the client has moved on.
fn watch_failed(generation: u64, reason: &str) -> Outgoing {
    Outgoing::Watch { generation, resume_id: None, msg: Box::new(ws_err(None, "session_not_found", reason)) }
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
    serve_ws_with_shutdown(socket, manager, cook_order, device, watcher, None).await;
}

pub async fn serve_ws_with_shutdown(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: impl Future<Output = Vec<CookOrderProjection>> + Send,
    device: Option<WsDevice>,
    watcher: Option<SessionWatcher>,
    shutdown: Option<watch::Receiver<bool>>,
) {
    serve_ws_with_heartbeat(socket, manager, cook_order, device, watcher, shutdown, WsHeartbeat::direct(), None).await;
}

#[allow(clippy::too_many_arguments)]
pub async fn serve_ws_with_heartbeat(
    socket: WebSocket,
    manager: HarnessManager,
    cook_order: impl Future<Output = Vec<CookOrderProjection>> + Send,
    device: Option<WsDevice>,
    watcher: Option<SessionWatcher>,
    shutdown: Option<watch::Receiver<bool>>,
    heartbeat: WsHeartbeat,
    resolve_attachment: Option<ResolveAttachment>,
) {
    let (device_id, mut revocations, scope) = match device {
        Some(d) => (Some(d.id), Some(d.revocations), Some(d.scope)),
        None => (None, None, None),
    };
    let view = if scope.is_some() { manager.remote_only() } else { manager.clone() };
    let acting = || match &scope {
        Some(s) => {
            let held = s().unwrap_or(RemoteScope { write: false, approvals: false });
            manager.with_remote_device(held.write, held.approvals, device_id.as_deref().unwrap_or_default())
        }
        None => manager.clone(),
    };
    let mut alerts = device_id.as_ref().map(|_| manager.mobile_alerts().subscribe());
    let (mut roster, mut roster_due) = (device_id.as_ref().map(|_| manager.inner.roster.subscribe()), Instant::now());
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Outgoing>(256);
    let (control_tx, mut control_rx) = mpsc::channel::<Box<WsServerMsg>>(8);
    let heard = Mutex::new(LastHeard::now());
    let watch_generation = Arc::new(AtomicU64::new(0));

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
        let hello = |capabilities, order: &[CookOrderProjection]| Box::new(WsServerMsg::Hello {
            v: PROTOCOL_VERSION,
            epoch: view.inner.epoch.clone(),
            capabilities,
            cook_order: order.to_vec(),
            threads: view.list_threads(),
        });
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
        let mut session_watch: Option<(Provider, String, AbortHandle)> = None;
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
                    if control_tx.send(Box::new(WsServerMsg::CookOrderUpdated { cook_order: order.clone() })).await.is_err() { break; }
                    continue;
                }
                res = async { alerts.as_mut().unwrap().recv().await }, if alerts.is_some() => {
                    match res {
                        Ok(alert) => {
                            if tx.send(Outgoing::Msg(Box::new(WsServerMsg::MobileAlert { alert }))).await.is_err() { break; }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                    continue;
                }
                res = async {
                    tokio::time::sleep_until(roster_due).await;
                    roster.as_mut().unwrap().changed().await
                }, if roster.is_some() => {
                    if res.is_err() { break; }
                    roster_due = Instant::now() + ROSTER_INTERVAL;
                    if tx.send(Outgoing::Msg(Box::new(WsServerMsg::ThreadsChanged))).await.is_err() { break; }
                    continue;
                }
                frame = source.next() => match frame { Some(Ok(f)) => f, _ => break },
            };
            while tasks.try_join_next().is_some() {}
            *lock(&heard) = LastHeard::now();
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
                Ok(WsClientMsg::UnwatchSession { provider, session_id }) => {
                    if session_watch.as_ref().is_some_and(|(p, id, _)| *p == provider && *id == session_id)
                        && let Some((_, _, handle)) = session_watch.take()
                    {
                        watch_generation.fetch_add(1, Ordering::AcqRel);
                        handle.abort();
                    }
                }
                Ok(WsClientMsg::WatchSession { provider, session_id, supports_delta }) => {
                    let generation = watch_generation.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some((_, _, handle)) = session_watch.take() { handle.abort(); }
                    let rejected = if session_id.is_empty() || session_id.len() > MAX_THREAD_ID {
                        Some("Invalid session id")
                    } else if let Some(w) = watcher.clone() {
                        let handle = tasks.spawn(watch_session(
                            view.clone(),
                            tx.clone(),
                            w,
                            provider,
                            session_id.clone(),
                            generation,
                            watch_generation.clone(),
                            supports_delta,
                        ));
                        session_watch = Some((provider, session_id, handle));
                        None
                    } else {
                        Some("Session watching unavailable")
                    };
                    if let Some(reason) = rejected && tx.send(watch_failed(generation, reason)).await.is_err() { break; }
                }
                Ok(WsClientMsg::Subscribe { targets }) => {
                    for target in targets {
                        let id = target.thread_id.clone();
                        if let Some(t) = subs.remove(&id) { t.abort(); }
                        subs.retain(|_, t| !t.is_finished());
                        if id.len() > MAX_THREAD_ID {
                            replies.push(thread_gone(id));
                        } else if subs.len() >= MAX_SUBSCRIPTIONS {
                            replies.push(ws_err(Some(id), "subscription_limit","Too many thread subscriptions on this connection"));
                        } else {
                            subs.insert(id, tasks.spawn(stream(view.clone(), tx.clone(), target)));
                        }
                    }
                }
                Ok(cmd) => match slots.clone().try_acquire_owned() {
                    Ok(slot) => {
                        let mut pending = Box::pin(command(acting(), cmd, resolve_attachment.clone()));
                        match std::future::poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx))).await {
                            Poll::Ready(ack) => replies.push(ack),
                            Poll::Pending => {
                                let tx = tx.clone();
                                tasks.spawn(async move {
                                    let _slot = slot;
                                    let _ = tx.send(Outgoing::Msg(Box::new(pending.await))).await;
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
                Err(_) => replies.push(ws_err(named_thread(&data), "invalid_message", "Invalid client message")),
            }
            for msg in replies {
                if control_tx.send(Box::new(msg)).await.is_err() { break 'socket; }
            }
        }
    };

    let write = async {
        let mut ping = tokio::time::interval_at(Instant::now() + heartbeat.check_interval, heartbeat.check_interval);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut unflushed = 0usize;
        let mut unflushed_bytes = 0usize;
        loop {
            if unflushed > 0 && (unflushed >= MAX_UNFLUSHED_FRAMES || unflushed_bytes >= MAX_UNFLUSHED_BYTES || (control_rx.is_empty() && rx.is_empty())) {
                if !matches!(timeout(RPC_TIMEOUT, sink.flush()).await, Ok(Ok(()))) { break; }
                unflushed = 0;
                unflushed_bytes = 0;
            }
            let (is_ctrl, outgoing) = tokio::select! {
                biased;
                _ = ping.tick() => (true, None),
                Some(ctrl) = control_rx.recv() => (true, Some(Outgoing::Msg(ctrl))),
                Some(ev) = rx.recv() => (false, Some(ev)),
            };
            let frame = match outgoing {
                None => {
                    let elapsed = {
                        let h = lock(&heard);
                        if h.expired(heartbeat.pong_timeout) { break; }
                        h.monotonic.elapsed()
                    };
                    if elapsed < heartbeat.ping_interval { continue; }
                    Message::Ping(Default::default())
                }
                Some(Outgoing::Wire { thread_id, frame }) => {
                    if view.is_remote() && view.ensure_visible(&thread_id).is_err() { continue; }
                    Message::Text(frame)
                }
                Some(Outgoing::Watch { generation, resume_id, msg }) => {
                    if !watch_frame_visible(&view, watch_generation.load(Ordering::Acquire), generation, resume_id.as_deref(), &msg) {
                        continue;
                    }
                    let Ok(data) = serde_json::to_string(&msg) else { break };
                    Message::Text(data.into())
                }
                Some(Outgoing::Msg(mut msg)) => {
                    if view.is_remote() {
                        let id = match &mut *msg {
                            WsServerMsg::Hello { threads, .. } => { *threads = view.list_threads(); None }
                            WsServerMsg::MobileAlert { alert } => {
                                if !view.alert_visible(alert) || scope.as_ref().and_then(|s| s()).is_none() {
                                    continue;
                                }
                                None
                            }
                            // `stream` sends these three as `Wire`. Any other sender still has to pass the check.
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
            let frame_len = match &frame {
                Message::Text(t) => t.len(),
                Message::Binary(b) => b.len(),
                _ => 0,
            };
            if !matches!(timeout(RPC_TIMEOUT, sink.feed(frame)).await, Ok(Ok(()))) { break; }
            unflushed += 1;
            unflushed_bytes += frame_len;
            if is_ctrl {
                if !matches!(timeout(RPC_TIMEOUT, sink.flush()).await, Ok(Ok(()))) { break; }
                unflushed = 0;
                unflushed_bytes = 0;
            }
        }
    };

    let stopped = async {
        match shutdown {
            Some(mut rx) => drop(rx.wait_for(|v| *v).await),
            None => std::future::pending().await,
        }
    };
    let close = tokio::select! {
        biased;
        r = revoked => r.then_some(CloseFrame { code: CLOSE_AUTH_REVOKED, reason: "auth_revoked".into() }),
        () = stopped => Some(CloseFrame { code: axum::extract::ws::close_code::AWAY, reason: "gateway_shutdown".into() }),
        _ = read => None,
        _ = write => None,
    };
    let _ = timeout(Duration::from_millis(200), async {
        if let Some(frame) = close { let _ = sink.send(Message::Close(Some(frame))).await; }
        let _ = sink.close().await;
    })
    .await;
}

#[inline]
async fn stream(m: HarnessManager, tx: mpsc::Sender<Outgoing>, target: SubscribeTarget) {
    let id = target.thread_id;
    let Some(mut live) = m.subscribe_wire(&id) else {
        let _ = tx.send(Outgoing::Msg(Box::new(thread_gone(id)))).await;
        return;
    };
    let thread_id: Arc<str> = Arc::from(id.as_str());
    let mut cursor = target.after_seq;
    let mut epoch = target.epoch;
    'sub: loop {
        let resuming = epoch.is_some() || cursor > 0;
        match m.replay(&id, epoch.as_deref(), cursor, resuming) {
            ReplayResult::NotFound => break,
            ReplayResult::Events(events) if resuming => {
                for event in events {
                    if epoch.as_ref() != Some(&event.epoch) { epoch = Some(event.epoch.clone()); }
                    cursor = event.seq;
                    let Some(frame) = thread_frame(&thread_id, &WsServerMsg::Event { event }) else { return };
                    if tx.send(frame).await.is_err() { return; }
                }
            }
            other => {
                if let ReplayResult::HistoryExpired { epoch, earliest_seq } = other {
                    let expired = thread_frame(&thread_id, &WsServerMsg::HistoryExpired { thread_id: id.clone(), epoch, earliest_seq });
                    let Some(frame) = expired else { return };
                    if tx.send(frame).await.is_err() { return; }
                }
                let Some(snapshot) = m.get_snapshot(&id) else { break };
                epoch = Some(snapshot.epoch.clone());
                cursor = snapshot.seq;
                let Some(frame) = thread_frame(&thread_id, &WsServerMsg::Snapshot { snapshot }) else { return };
                if tx.send(frame).await.is_err() { return; }
            }
        }
        loop {
            match live.recv().await {
                Ok(ref ev) if m.is_remote() && (m.ensure_visible(&id).is_err() || ev.unshared) => break 'sub,
                Ok(ev) if ev.seq <= cursor => continue,
                Ok(ev) if ev.seq == cursor + 1 => {
                    if epoch.as_deref() != Some(&*ev.epoch) { epoch = Some(ev.epoch.to_string()); }
                    cursor = ev.seq;
                    if tx.send(Outgoing::Wire { thread_id: ev.thread_id, frame: ev.frame }).await.is_err() { return; }
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => break,
                Err(broadcast::error::RecvError::Closed) => break 'sub,
            }
        }
    }
    let _ = tx.send(Outgoing::Msg(Box::new(thread_gone(id)))).await;
}

#[allow(clippy::too_many_arguments)]
async fn watch_session(
    view: HarnessManager,
    tx: mpsc::Sender<Outgoing>,
    watcher: SessionWatcher,
    provider: Provider,
    session_id: String,
    generation: u64,
    active_generation: Arc<AtomicU64>,
    supports_delta: bool,
) {
    let mut last_stamp = None;
    let mut last_sent: Option<RemoteSessionTranscript> = None;
    let mut last_was_active = false;
    let mut ticks_since_refresh = 0u32;
    let mut misses = 0;
    let (poll_interval, recheck_ticks) = if view.is_remote() {
        (REMOTE_WATCH_POLL_INTERVAL, REMOTE_WATCH_ACTIVE_RECHECK_TICKS)
    } else {
        (WATCH_POLL_INTERVAL, WATCH_ACTIVE_RECHECK_TICKS)
    };
    let mut tick = tokio::time::interval(poll_interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if active_generation.load(Ordering::Acquire) != generation { return; }
        ticks_since_refresh = ticks_since_refresh.saturating_add(1);
        let stamp_fn = watcher.stamp.clone();
        let sid = session_id.clone();
        let Ok(stamp) = tokio::task::spawn_blocking(move || stamp_fn(provider, &sid)).await else { return };
        if active_generation.load(Ordering::Acquire) != generation { return; }
        let changed = stamp != last_stamp;
        let refresh_due = last_was_active && ticks_since_refresh >= recheck_ticks;
        if last_sent.is_some() && misses == 0 && !changed && !refresh_due { continue; }
        ticks_since_refresh = 0;
        let load = watcher.load.clone();
        let v = view.clone();
        let sid = session_id.clone();
        let Ok(result) = tokio::task::spawn_blocking(move || load(&v, provider, &sid, v.is_remote())).await else { return };
        if active_generation.load(Ordering::Acquire) != generation { return; }
        let Some(WatchedTranscript { transcript, resume_id }) = result else {
            misses += 1;
            if misses <= WATCH_MISS_TOLERANCE { continue; }
            if active_generation.load(Ordering::Acquire) != generation { return; }
            let _ = tx.send(watch_failed(generation, "Session not found or no longer shared")).await;
            return;
        };
        misses = 0;
        last_stamp = stamp;
        last_was_active = transcript.status == "active";
        if last_sent.as_ref() == Some(&transcript) {
            continue;
        }
        let msg = if supports_delta
            && let Some(prev) = last_sent.as_ref()
            && let Some(delta) = prev.diff_to(&transcript)
        {
            WsServerMsg::SessionDelta { delta }
        } else {
            WsServerMsg::SessionSnapshot { transcript: transcript.clone() }
        };
        // The writer would drop this frame, so the client must not be sent a delta on top of it later.
        if !watch_frame_visible(&view, generation, generation, resume_id.as_deref(), &msg) {
            last_sent = None;
            continue;
        }
        last_sent = Some(transcript);
        if active_generation.load(Ordering::Acquire) != generation { return; }
        if tx.send(Outgoing::Watch { generation, resume_id, msg: Box::new(msg) }).await.is_err() { return; }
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
        | WsClientMsg::CloseThread { command_id, thread_id }
        | WsClientMsg::CloseEmptyThread { command_id, thread_id, .. } => Some((command_id.clone(), Some(thread_id.clone()))),
        _ => None,
    }
}

async fn resolve_remote_attachments(
    m: &HarnessManager,
    attachments: &mut [AttachmentRef],
    resolve_attachment: Option<&ResolveAttachment>,
) -> std::result::Result<(), String> {
    if m.is_remote() {
        for a in attachments {
            if !super::valid_attachment_id(&a.path) { return Err("attachment_not_allowed".into()); }
            let resolve = resolve_attachment.ok_or("attachment_not_found")?;
            a.path = resolve(std::mem::take(&mut a.path)).await.ok_or("attachment_not_found")?;
        }
    }
    Ok(())
}

pub(crate) async fn command(m: HarnessManager, cmd: WsClientMsg, resolve_attachment: Option<ResolveAttachment>) -> WsServerMsg {
    let Some((command_id, tid)) = target(&cmd) else {
        return ws_err(None, "invalid_command", "Expected a mutation");
    };
    let result = match cmd {
        WsClientMsg::CreateThread { provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree, .. } => {
            m.create_thread_with_worktree(provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree, &command_id)
                .await
                .map(|t| (Some(t.thread_id), t.active_turn_id))
        }
        WsClientMsg::SendTurn { thread_id, prompt, settings, mut attachments, .. } => async {
            resolve_remote_attachments(&m, &mut attachments, resolve_attachment.as_ref()).await?;
            m.send_turn_with_attachments(&thread_id, &prompt, settings, &attachments, &command_id)
                .await
                .map(|t| (Some(t.thread_id), Some(t.turn_id)))
        }.await,
        WsClientMsg::SteerTurn { thread_id, expected_turn_id, prompt, mut attachments, .. } => async {
            resolve_remote_attachments(&m, &mut attachments, resolve_attachment.as_ref()).await?;
            m.steer_turn_with_attachments(&thread_id, &expected_turn_id, &prompt, &attachments, &command_id)
                .await
                .map(|()| (tid.clone(), Some(expected_turn_id)))
        }.await,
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
            m.close_command(&thread_id, &command_id, None).await.map(|()| (tid.clone(), None))
        }
        WsClientMsg::CloseEmptyThread { thread_id, epoch, .. } => {
            m.close_command(&thread_id, &command_id, Some(&epoch)).await.map(|()| (tid.clone(), None))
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

    #[test]
    fn heartbeat_counts_mac_sleep_and_handles_backward_clock_changes() {
        let mut heard = LastHeard::now();
        assert!(!heard.expired(PONG_TIMEOUT));
        // Sudden forward NTP clock jump while awake (mono < 10s) must not drop healthy sockets.
        heard.wall -= PONG_TIMEOUT;
        assert!(!heard.expired(PONG_TIMEOUT));
        // Once monotonic age crosses SLEEP_WALL_MIN_MONO, wall-clock sleep timeout expires promptly.
        heard.monotonic -= SLEEP_WALL_MIN_MONO;
        assert!(heard.expired(PONG_TIMEOUT));
        heard.wall = SystemTime::now() + PONG_TIMEOUT;
        assert!(!heard.expired(PONG_TIMEOUT));
        heard.monotonic -= PONG_TIMEOUT;
        assert!(heard.expired(PONG_TIMEOUT));

        let proxy = WsHeartbeat::cloudflare_proxy();
        assert!(proxy.ping_interval + proxy.check_interval < Duration::from_secs(100));
    }

    #[tokio::test]
    async fn gateway_shutdown_sends_going_away_before_eof() {
        use tokio_tungstenite::tungstenite::{Message as Frame, protocol::frame::coding::CloseCode};
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        *lock(&manager.inner.capability_cache) = Some((Instant::now(), vec![]));
        let (shutdown, rx) = watch::channel(false);
        let app = Router::new().route("/ws/chat", get(move |upgrade: WebSocketUpgrade| {
            let (manager, rx) = (manager.clone(), rx.clone());
            async move {
                upgrade.on_upgrade(move |ws| serve_ws_with_shutdown(ws, manager, std::future::ready(vec![]), None, None, Some(rx)))
            }
        }));
        let (client, server) = tokio::io::duplex(8192);
        let serving = tokio::spawn(async move { axum::serve(OneConnection(Some(server)), app).await.unwrap() });
        let (mut socket, _) = tokio_tungstenite::client_async("ws://fixture.invalid/ws/chat", client).await.unwrap();
        assert!(matches!(socket.next().await, Some(Ok(Frame::Text(_)))));
        shutdown.send_replace(true);
        let frame = timeout(Duration::from_secs(1), socket.next()).await.unwrap().unwrap().unwrap();
        assert!(matches!(frame, Frame::Close(Some(f)) if f.code == CloseCode::Away));
        serving.abort();
    }

    fn add_chat(manager: &HarnessManager, id: &str, shared: bool) {
        let chat: HarnessThreadSummary = serde_json::from_value(json!({
            "thread_id":id, "native_resume_id":format!("native-{id}"), "epoch":"epoch",
            "provider":"claude", "title":"private prompt", "status":"idle",
            "settings":ProviderSettings::default_for(Provider::Claude),
            "pending_approval_count":0, "last_seq":0, "updated_at":"now", "remote_shared":shared
        }))
        .unwrap();
        manager.insert(chat, format!("fixture-{id}")).unwrap();
        manager.threads_mut().get_mut(id).unwrap().ready = true;
    }

    /// A phone that is connected to `manager`, after the greeting.
    async fn phone(manager: &HarnessManager) -> (tokio_tungstenite::WebSocketStream<DuplexStream>, tokio::task::JoinHandle<()>) {
        *lock(&manager.inner.capability_cache) = Some((Instant::now(), vec![]));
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
        assert!(matches!(told(&mut socket).await, WsServerMsg::Hello { .. }));
        (socket, serving)
    }

    async fn told(phone: &mut tokio_tungstenite::WebSocketStream<DuplexStream>) -> WsServerMsg {
        let frame = timeout(Duration::from_secs(5), phone.next()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_phone_is_told_that_its_list_of_chats_has_changed() {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        add_chat(&manager, "chat", true);
        add_chat(&manager, "own", false);
        let (mut phone, serving) = phone(&manager).await;
        let quiet = async |phone: &mut tokio_tungstenite::WebSocketStream<DuplexStream>| timeout(ROSTER_INTERVAL * 2, phone.next()).await.is_err();
        assert!(quiet(&mut phone).await, "nothing has happened");

        // All changes that follow right after the first are told together.
        let started = Instant::now();
        manager.publish_event("chat", Some("turn"), Payload::TurnStarted { turn_id: "turn".into(), model: None });
        assert_eq!(told(&mut phone).await, WsServerMsg::ThreadsChanged);
        for title in ["a", "b", "c"] { manager.modify_summary("chat", |t| t.title = title.into()); }
        assert_eq!(told(&mut phone).await, WsServerMsg::ThreadsChanged);
        assert!(started.elapsed() >= ROSTER_INTERVAL && quiet(&mut phone).await);

        // Neither what a chat says nor what happens in one that is not shared.
        manager.publish_event("chat", Some("turn"), Payload::TextDelta { item_id: "i".into(), delta: "word".into() });
        manager.modify_summary("own", |t| t.title = "secret".into());
        assert!(quiet(&mut phone).await);
        for shared in [true, false] {
            manager.set_remote_shared("own", shared).unwrap();
            assert_eq!(told(&mut phone).await, WsServerMsg::ThreadsChanged, "shared: {shared}");
        }
        manager.discard("chat", "epoch", false).await.unwrap();
        assert_eq!(told(&mut phone).await, WsServerMsg::ThreadsChanged);
        assert!(manager.remote_only().list_threads().is_empty());
        serving.abort();
    }

    #[tokio::test]
    async fn remote_quotas_alerts_stream_shared_events_after_hello() {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        add_chat(&manager, "chat", true);
        let (mut socket, serving) = phone(&manager).await;
        let next = async |s: &mut _| loop { match told(s).await { WsServerMsg::ThreadsChanged => {} msg => break msg } };
        assert!(manager.has_native_session(Provider::Claude, "transcript", Some("native-chat")));
        manager.finish("chat", "fast", "completed", None);
        assert!(matches!(next(&mut socket).await,
            WsServerMsg::MobileAlert { alert } if alert.category == MobileAlertCategory::SessionDone && alert.seq == 1));

        let frame = WsServerMsg::SessionSnapshot { transcript: fixture_transcript(Provider::Claude, "transcript", 2).transcript };
        let remote = manager.remote_only();
        assert!(watch_frame_visible(&remote, 2, 2, Some("native-chat"), &frame));
        assert!(!watch_frame_visible(&remote, 2, 1, Some("native-chat"), &frame));
        manager.set_remote_shared("chat", false).unwrap();
        assert!(!watch_frame_visible(&remote, 2, 2, Some("native-chat"), &frame));
        assert!(watch_frame_visible(&manager, 2, 2, Some("native-chat"), &frame));
        manager.finish("chat", "private", "completed", None);
        manager.mobile_alerts().publish(
            MobileAlertCategory::ApprovalNeeded, None, "private", "",
            MobileAlertTarget::Thread { thread_id: "chat".into(), thread_epoch: Some("epoch".into()), approval_id: Some("id".into()) },
        );
        let quota = manager.mobile_alerts().publish(MobileAlertCategory::QuotaReset, None, "reset", "", MobileAlertTarget::Quotas);
        assert!(matches!(next(&mut socket).await, WsServerMsg::MobileAlert { alert } if alert == quota && alert.seq == 3));
        serving.abort();
    }

    fn fixture_stamp(id: &str, version: u64) -> SessionStamp {
        SessionStamp { path: id.into(), modified: std::time::UNIX_EPOCH, len: version, identity: (0, 1), active_run: false }
    }

    fn fixture_transcript(provider: Provider, id: &str, revision: u64) -> WatchedTranscript {
        WatchedTranscript {
            resume_id: Some(id.into()),
            transcript: RemoteSessionTranscript {
                id: id.into(), provider, title: "Watch test".into(), cwd: None, project: None,
                cli_resumable: false, status: if revision == 1 { "active" } else { "recent" }.into(),
                turn_completed: revision > 1, active_run: false, live_activity: (revision == 1).then(|| "Running".into()),
                updated_at: Some("2026-12-11T00:00:00Z".into()), revision, latest_plan: vec![], items: vec![],
            },
        }
    }

    /// The generation and message of a watch frame, or whatever arrived instead.
    fn watched(out: Option<Outgoing>) -> std::result::Result<(u64, WsServerMsg), Option<Outgoing>> {
        match out { Some(Outgoing::Watch { generation, msg, .. }) => Ok((generation, *msg)), other => Err(other) }
    }

    #[tokio::test]
    async fn watch_session_retries_consecutive_misses_and_resets_budget_on_success() {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        let attempts = Arc::new(AtomicU64::new(0));
        let loads = attempts.clone();
        let stamp_attempts = attempts.clone();
        let watcher = SessionWatcher {
            // Each replacement has one stamp across all three misses and its successful retry.
            stamp: Arc::new(move |_, id| Some(fixture_stamp(id, stamp_attempts.load(Ordering::Relaxed) / 4))),
            load: Arc::new(move |_, provider, id, _| {
                match loads.fetch_add(1, Ordering::Relaxed) {
                    3 => Some(fixture_transcript(provider, id, 1)),
                    7 => Some(fixture_transcript(provider, id, 2)),
                    _ => None,
                }
            }),
        };
        let (tx, mut rx) = mpsc::channel(4);
        let active_gen = Arc::new(AtomicU64::new(12));
        let watch = tokio::spawn(watch_session(manager, tx, watcher, Provider::Claude, "fixture".into(), 12, active_gen, false));
        for revision in [1, 2] {
            let frame = timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
            assert!(matches!(watched(frame), Ok((12, WsServerMsg::SessionSnapshot { transcript })) if transcript.revision == revision));
        }
        let error = timeout(Duration::from_secs(5), rx.recv()).await.unwrap();
        assert!(matches!(watched(error), Ok((12, WsServerMsg::Error { code, .. })) if code == "session_not_found"));
        watch.await.unwrap();
        assert_eq!(attempts.load(Ordering::Relaxed), 12);
    }

    type Client = tokio_tungstenite::WebSocketStream<DuplexStream>;

    async fn next(s: &mut Client) -> WsServerMsg {
        let f = timeout(Duration::from_secs(3), s.next()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(f.to_text().unwrap()).unwrap()
    }

    async fn send(s: &mut Client, cmd: WsClientMsg) {
        let data = serde_json::to_string(&cmd).unwrap();
        s.send(tokio_tungstenite::tungstenite::Message::Text(data.into())).await.unwrap();
    }

    /// A greeted client. The server's writer stalls while more than 8 KiB wait for the client to read.
    async fn watch_client(watcher: SessionWatcher) -> (Client, tokio::task::JoinHandle<()>) {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        *lock(&manager.inner.capability_cache) = Some((Instant::now(), vec![]));
        let app = Router::new().route("/ws/chat", get(move |upgrade: WebSocketUpgrade| {
            let (m, w) = (manager.clone(), watcher.clone());
            async move { upgrade.on_upgrade(move |ws| serve_ws_with_watcher(ws, m, std::future::ready(vec![]), None, Some(w))) }
        }));
        let (client, server) = tokio::io::duplex(8192);
        let serving = tokio::spawn(async move { axum::serve(OneConnection(Some(server)), app).await.unwrap() });
        let (mut socket, _) = tokio_tungstenite::client_async("ws://fixture.invalid/ws/chat", client).await.unwrap();
        assert!(matches!(told(&mut socket).await, WsServerMsg::Hello { .. }));
        (socket, serving)
    }

    /// Clients apply `session_not_found` to whichever session they watch when it arrives, so switching must silence the
    /// session left behind whether its failing load is still running or its error already waits behind a slow socket.
    #[tokio::test]
    async fn rapid_rewatch_never_reports_the_previous_session_as_missing() {
        // The first load of `a` succeeds; this many later, the miss tolerance is used up.
        const LAST_LOAD: u64 = WATCH_MISS_TOLERANCE as u64 + 1;
        let watch = |id: &str| WsClientMsg::WatchSession { provider: Provider::Claude, session_id: id.into(), supports_delta: false };
        let answer = async |s: &mut Client| match next(s).await {
            WsServerMsg::SessionSnapshot { transcript } => transcript.id,
            WsServerMsg::Error { code, .. } => code,
            other => panic!("unexpected {other:?}"),
        };
        let loaded = async |loads: &AtomicU64, count: u64| {
            let reached = async { while loads.load(Ordering::SeqCst) < count { tokio::time::sleep(Duration::from_millis(5)).await; } };
            timeout(Duration::from_secs(5), reached).await.unwrap();
            // Let the watch task act on a load that has just returned.
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let switch = async |load_in_flight: bool| {
            let (a_loads, b_loads) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let (a, b, stamps) = (a_loads.clone(), b_loads.clone(), a_loads.clone());
            let (mut socket, serving) = watch_client(SessionWatcher {
                // Each load changes the stamp, so `a` is loaded again on every poll.
                stamp: Arc::new(move |_, id| Some(fixture_stamp(id, stamps.load(Ordering::SeqCst)))),
                load: Arc::new(move |_, provider, id, _| {
                    let mut found = fixture_transcript(provider, id, 1);
                    if id == "b" { b.fetch_add(1, Ordering::SeqCst); return Some(found); }
                    // Too large to finish sending until the client reads, which stalls every later frame.
                    found.transcript.title = "a".repeat(64 * 1024);
                    let load = a.fetch_add(1, Ordering::SeqCst);
                    let give_up = Instant::now() + Duration::from_secs(5);
                    while load_in_flight && load == LAST_LOAD && b.load(Ordering::SeqCst) == 0 && Instant::now() < give_up {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    (load == 0).then_some(found)
                }),
            })
            .await;
            send(&mut socket, watch("a")).await;
            loaded(&a_loads, LAST_LOAD + 1).await;
            send(&mut socket, watch("b")).await;
            loaded(&b_loads, 1).await;
            assert_eq!(answer(&mut socket).await, "a", "sent before the switch");
            assert_eq!(answer(&mut socket).await, "b", "load in flight: {load_in_flight}");

            // An id rejected without a load is superseded the same way, but still reported to a client that stays on it.
            for id in ["", "b"] { send(&mut socket, watch(id)).await; }
            assert_eq!(answer(&mut socket).await, "b", "rejected id");
            send(&mut socket, watch("")).await;
            assert_eq!(answer(&mut socket).await, "session_not_found");
            serving.abort();
        };
        tokio::join!(switch(false), switch(true));
    }

    #[tokio::test]
    async fn watch_session_pushes_initial_and_live_session_snapshots() {
        let rev = Arc::new(AtomicU64::new(1));
        let rev_stamp = rev.clone();
        let rev_load = rev.clone();
        let (mut socket, serving) = watch_client(SessionWatcher {
            stamp: Arc::new(move |_, id| Some(fixture_stamp(id, rev_stamp.load(Ordering::SeqCst)))),
            load: Arc::new(move |_, p, id, _| Some(fixture_transcript(p, id, rev_load.load(Ordering::SeqCst)))),
        })
        .await;
        let provider = Provider::Antigravity;
        for id in ["conv-1", "conv-2"] {
            send(&mut socket, WsClientMsg::WatchSession { provider, session_id: id.into(), supports_delta: false }).await;
            assert!(matches!(next(&mut socket).await, WsServerMsg::SessionSnapshot { transcript }
                if transcript.id == id && transcript.revision == 1 && !transcript.turn_completed));
        }
        send(&mut socket, WsClientMsg::UnwatchSession { provider, session_id: "conv-1".into() }).await;
        send(&mut socket, WsClientMsg::UnwatchSession { provider: Provider::Claude, session_id: "conv-2".into() }).await;
        send(&mut socket, WsClientMsg::Ping { ts: 1 }).await;
        assert!(matches!(next(&mut socket).await, WsServerMsg::Pong { ts: 1 }));
        rev.store(2, Ordering::SeqCst);
        assert!(matches!(next(&mut socket).await, WsServerMsg::SessionSnapshot { transcript } if transcript.id == "conv-2" && transcript.revision == 2 && transcript.turn_completed && transcript.status == "recent"));
        serving.abort();
    }

    #[tokio::test]
    async fn errors_name_the_chat_they_are_about() {
        let (mut socket, serving) = watch_client(SessionWatcher { stamp: Arc::new(|_, _| None), load: Arc::new(|_, _, _, _| None) }).await;
        for (sent, about) in [
            (r#"{"op":"send_turn","command_id":"c","thread_id":"chat","prompt":1}"#, Some("chat")),
            (r#"{"op":"steer_turn","command_id":"c","thread_id":"chat","prompt":"no turn"}"#, Some("chat")),
            (r#"{"op":"send_turn","command_id":"c"}"#, None),
            ("not json", None),
        ] {
            socket.send(tokio_tungstenite::tungstenite::Message::Text(sent.into())).await.unwrap();
            assert_eq!(next(&mut socket).await, ws_err(about.map(Into::into), "invalid_message", "Invalid client message"), "{sent}");
        }
        send(&mut socket, WsClientMsg::SteerTurn {
            command_id: "steer".into(), thread_id: "gone".into(), expected_turn_id: "turn".into(), prompt: "hi".into(), attachments: vec![],
        }).await;
        assert!(matches!(next(&mut socket).await,
            WsServerMsg::CommandAck { ok: false, error: Some(_), thread_id: Some(id), .. } if id == "gone"));

        // The last target is one more than a connection may follow.
        let targets = (0..=MAX_SUBSCRIPTIONS).map(|i| SubscribeTarget { thread_id: format!("t{i}"), epoch: None, after_seq: 0 }).collect();
        send(&mut socket, WsClientMsg::Subscribe { targets }).await;
        let refused = loop {
            match next(&mut socket).await {
                WsServerMsg::Error { thread_id, code, .. } if code == "subscription_limit" => break thread_id,
                WsServerMsg::Error { code, .. } if code == "thread_not_found" => {}
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(refused, Some(format!("t{MAX_SUBSCRIPTIONS}")));
        serving.abort();
    }

    #[tokio::test]
    async fn remote_ws_send_turn_rejects_invalid_attachment_ids() {
        let manager = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_remote_scope(true, false);
        for bad in ["../secret.png", "/tmp/nocap-attachments/a.png", ".hidden.png", "a/b.png", ""] {
            for msg in [
                WsClientMsg::SendTurn {
                    command_id: "cmd-1".into(),
                    thread_id: "t-1".into(),
                    prompt: "hi".into(),
                    settings: None,
                    attachments: vec![AttachmentRef { path: bad.into(), mime: None }],
                },
                WsClientMsg::SteerTurn {
                    command_id: "cmd-1".into(),
                    thread_id: "t-1".into(),
                    expected_turn_id: "turn-1".into(),
                    prompt: "hi".into(),
                    attachments: vec![AttachmentRef { path: bad.into(), mime: None }],
                },
            ] {
                let reply = command(manager.clone(), msg, None).await;
                assert_eq!(
                    reply,
                    WsServerMsg::CommandAck {
                        command_id: "cmd-1".into(),
                        ok: false,
                        error: Some("attachment_not_allowed".into()),
                        thread_id: Some("t-1".into()),
                        turn_id: None,
                    },
                    "bad id: {bad}"
                );
            }
        }
        // An authorized bare ID reaches thread lookup for both SendTurn and SteerTurn.
        let resolver: ResolveAttachment = Arc::new(|id| Box::pin(async move { Some(id) }));
        let ok_id_reply = command(
            manager.clone(),
            WsClientMsg::SendTurn {
                command_id: "cmd-2".into(),
                thread_id: "t-missing".into(),
                prompt: "hi".into(),
                settings: None,
                attachments: vec![AttachmentRef { path: "123e4567-e89b-12d3-a456-426614174000-photo.png".into(), mime: None }],
            },
            Some(resolver.clone()),
        ).await;
        assert!(matches!(ok_id_reply, WsServerMsg::CommandAck { ok: false, error: Some(e), .. } if e == "thread_not_found"));
        let ok_steer_reply = command(
            manager,
            WsClientMsg::SteerTurn {
                command_id: "cmd-3".into(),
                thread_id: "t-missing".into(),
                expected_turn_id: "turn-1".into(),
                prompt: "hi".into(),
                attachments: vec![AttachmentRef { path: "123e4567-e89b-12d3-a456-426614174000-photo.png".into(), mime: None }],
            },
            Some(resolver),
        ).await;
        assert!(matches!(ok_steer_reply, WsServerMsg::CommandAck { ok: false, error: Some(e), .. } if e == "thread_not_found"));
    }

    #[tokio::test]
    async fn watch_session_sends_delta_when_opted_in_and_skips_identical_transcripts() {
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        let stamp_ver = Arc::new(AtomicU64::new(1));
        let step = Arc::new(AtomicU64::new(0));
        let sv = stamp_ver.clone();
        let st = step.clone();
        let item = |id: &str, text: &str| ChatItem {
            id: id.into(), turn_id: None, role: ChatRole::Assistant, kind: ChatItemKind::Message,
            text: text.into(), title: None, status: None, tool_name: None, command: None, cwd: None,
            diff: None, parent_tool_use_id: None, plan_steps: vec![], metadata: serde_json::Value::Null,
            timestamp: "2026-12-23T00:00:00Z".into(),
        };
        let mk_tr = move |provider: Provider, id: &str, rev: u64, count: usize| WatchedTranscript {
            resume_id: Some(id.into()),
            transcript: RemoteSessionTranscript {
                id: id.into(), provider, title: "Delta test".into(), cwd: None, project: None,
                cli_resumable: true, status: "active".into(), turn_completed: false, active_run: true,
                live_activity: Some("Working".into()), updated_at: Some("2026-12-23T00:00:00Z".into()),
                revision: rev, latest_plan: vec![],
                items: (0..count).map(|i| item(&format!("m{i}"), &format!("body {i}"))).collect(),
            },
        };
        let watcher = SessionWatcher {
            stamp: Arc::new(move |_, id| Some(fixture_stamp(id, sv.load(Ordering::SeqCst)))),
            load: Arc::new(move |_, p, id, _| {
                let s = st.load(Ordering::SeqCst);
                let (rev, count) = match s {
                    0 => (1, 2),
                    1 => (1, 2), // Bumped stamp, identical transcript -> must be skipped!
                    _ => (2, 3), // Appended 1 item -> must emit SessionDelta!
                };
                Some(mk_tr(p, id, rev, count))
            }),
        };
        let (tx, mut rx) = mpsc::channel(8);
        let active_gen = Arc::new(AtomicU64::new(9));
        let watch = tokio::spawn(watch_session(manager.clone(), tx, watcher, Provider::Claude, "sess-delta".into(), 9, active_gen, true));

        let first = watched(timeout(Duration::from_secs(3), rx.recv()).await.unwrap());
        let Ok((9, WsServerMsg::SessionSnapshot { transcript: base })) = first else {
            panic!("expected initial SessionSnapshot, got {first:?}");
        };
        assert_eq!((base.revision, base.items.len()), (1, 2));

        // Bump file stamp without changing transcript content: must NOT retransmit.
        step.store(1, Ordering::SeqCst);
        stamp_ver.store(2, Ordering::SeqCst);
        let skipped = timeout(Duration::from_millis(650), rx.recv()).await;
        assert!(skipped.is_err(), "identical transcript must not be resent: {skipped:?}");

        // Append one item: must send compact SessionDelta reconstructing exact transcript.
        step.store(2, Ordering::SeqCst);
        stamp_ver.store(3, Ordering::SeqCst);
        let second = watched(timeout(Duration::from_secs(3), rx.recv()).await.unwrap());
        let Ok((9, WsServerMsg::SessionDelta { delta })) = second else {
            panic!("expected SessionDelta, got {second:?}");
        };
        assert_eq!((delta.base_revision, delta.base_item_count, delta.drop_prefix, delta.keep_len, delta.items.len()), (1, 2, 0, 2, 1));
        let rebuilt = base.apply_delta(&delta).unwrap();
        assert_eq!((rebuilt.revision, rebuilt.items.len()), (2, 3));
        assert_eq!(rebuilt.items[2].id, "m2");

        // A watcher whose session is hidden sends nothing, then starts over with a snapshot.
        let hidden: HarnessThreadSummary = serde_json::from_value(json!({
            "thread_id": "hidden", "native_resume_id": "sess-hidden", "epoch": "epoch",
            "provider": "claude", "title": "hidden", "status": "idle",
            "settings": ProviderSettings::default_for(Provider::Claude),
            "pending_approval_count": 0, "last_seq": 0, "updated_at": "now", "remote_shared": true
        })).unwrap();
        manager.insert(hidden, "fixture".into()).unwrap();
        manager.threads_mut().get_mut("hidden").unwrap().ready = true;
        let count = Arc::new(AtomicU64::new(1));
        let (c1, c2) = (count.clone(), count.clone());
        let watcher = SessionWatcher {
            stamp: Arc::new(move |_, id| Some(fixture_stamp(id, c1.load(Ordering::SeqCst)))),
            load: Arc::new(move |_, p, id, _| { let n = c2.load(Ordering::SeqCst); Some(mk_tr(p, id, n, n as usize)) }),
        };
        let (tx, mut frames) = mpsc::channel(8);
        let remote_active_gen = Arc::new(AtomicU64::new(9));
        let remote_watch = tokio::spawn(watch_session(manager.remote_only(), tx, watcher, Provider::Claude, "sess-hidden".into(), 9, remote_active_gen, true));
        let share = |shared: bool| manager.modify_summary("hidden", |t| t.remote_shared = shared);
        let mut next = async || match timeout(Duration::from_secs(5), frames.recv()).await.map(watched) {
            Ok(Ok((_, WsServerMsg::SessionSnapshot { transcript }))) => ("snapshot", transcript.items.len()),
            Ok(Ok((_, WsServerMsg::SessionDelta { delta }))) => ("delta", delta.items.len()),
            other => panic!("unexpected frame {other:?}"),
        };
        assert_eq!(next().await, ("snapshot", 1));
        count.store(2, Ordering::SeqCst);
        assert_eq!(next().await, ("delta", 1));
        share(false);
        count.store(3, Ordering::SeqCst);
        tokio::time::sleep(REMOTE_WATCH_POLL_INTERVAL * 2).await;
        share(true);
        assert_eq!(next().await, ("snapshot", 3));
        remote_watch.abort();

        // Remote visibility guard must also enforce may_resume on SessionDelta.
        let private_chat: HarnessThreadSummary = serde_json::from_value(json!({
            "thread_id": "priv-delta", "native_resume_id": "sess-delta", "epoch": "epoch",
            "provider": "claude", "title": "private", "status": "idle",
            "settings": ProviderSettings::default_for(Provider::Claude),
            "pending_approval_count": 0, "last_seq": 0, "updated_at": "now", "remote_shared": false
        })).unwrap();
        manager.insert(private_chat, "fixture".into()).unwrap();
        let remote_view = manager.remote_only();
        assert!(!watch_frame_visible(&remote_view, 9, 9, Some("sess-delta"), &WsServerMsg::SessionDelta { delta: delta.clone() }));
        manager.threads_mut().get_mut("priv-delta").unwrap().ready = true;
        manager.modify_summary("priv-delta", |t| t.remote_shared = true);
        assert!(watch_frame_visible(&remote_view, 9, 9, Some("sess-delta"), &WsServerMsg::SessionDelta { delta }));

        watch.abort();
    }

    #[tokio::test]
    async fn a_subscription_sends_the_same_bytes_live_and_replayed() {
        assert!(size_of::<Outgoing>() <= 64, "box large messages, or every queued delta pays for them");
        let manager = HarnessManager::with_binaries("unused", "unused", "unused");
        let chat: HarnessThreadSummary = serde_json::from_value(json!({
            "thread_id": "chat", "native_resume_id": "native-id", "epoch": "epoch",
            "provider": "claude", "title": "t", "status": "idle",
            "settings": ProviderSettings::default_for(Provider::Claude),
            "pending_approval_count": 0, "last_seq": 0, "updated_at": "now", "remote_shared": true
        })).unwrap();
        manager.insert(chat, "fixture".into()).unwrap();
        manager.threads_mut().get_mut("chat").unwrap().ready = true;
        let say = |text: &str| {
            manager.publish_event("chat", Some("turn"), HarnessEventPayload::TextDelta { item_id: "item".into(), delta: text.into() });
        };
        let snapshot = || serde_json::to_string(&WsServerMsg::Snapshot { snapshot: manager.get_snapshot("chat").unwrap() }).unwrap();
        let subscribe = |epoch: Option<&str>, after_seq: u64| {
            let (tx, rx) = mpsc::channel(8);
            let target = SubscribeTarget { thread_id: "chat".into(), epoch: epoch.map(Into::into), after_seq };
            tokio::spawn(stream(manager.clone(), tx, target));
            rx
        };
        let next = async |rx: &mut mpsc::Receiver<Outgoing>| match timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(Outgoing::Wire { thread_id, frame })) if &*thread_id == "chat" => frame.to_string(),
            other => panic!("expected a serialized frame, got {other:?}"),
        };

        say("one");
        let mut live = subscribe(None, 0);
        assert_eq!(next(&mut live).await, snapshot());
        say("two");
        let sent_live = next(&mut live).await;
        let mut replayed = subscribe(Some("epoch"), 1);
        assert_eq!(next(&mut replayed).await, sent_live);

        let mut expired = subscribe(Some("old"), 1);
        assert_eq!(next(&mut expired).await, r#"{"op":"history_expired","thread_id":"chat","epoch":"epoch","earliest_seq":1}"#);
        assert_eq!(next(&mut expired).await, snapshot());
    }
}
