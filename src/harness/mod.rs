//! Local runtime for the three official CLI transports.
mod antigravity;
mod claude;
mod codex;
pub mod ws;

use antigravity::AntigravityManager;
use chat_protocol::*;
use chrono::Utc;
use claude::ClaudeManager;
use codex::CodexSupervisor;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{broadcast, mpsc, oneshot, watch},
    time::{Instant, timeout},
};
use uuid::Uuid;

const HISTORY: usize = 2048;
const RECEIPTS: usize = 512;
const STDERR_CAP: usize = 64 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
type Result<T> = std::result::Result<T, String>;
type Payload = HarnessEventPayload;

fn cli_dirs() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = dirs::home_dir() {
        paths.extend(
            [".local/bin", ".bun/bin", ".npm-global/bin", ".cargo/bin"].map(|dir| home.join(dir)),
        );
    }
    paths.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path).filter(|dir| dir.is_absolute()));
    }
    paths
}

fn cli_binary(bin: &Path) -> Option<PathBuf> {
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if bin.components().count() > 1 {
        return executable(bin).then(|| bin.to_owned());
    }
    cli_dirs()
        .into_iter()
        .map(|dir| dir.join(bin))
        .find(|p| executable(p))
}

fn cli_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    if let Ok(path) = std::env::join_paths(cli_dirs()) {
        cmd.env("PATH", path);
    }
    cmd.env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    cmd
}

fn resolve_cwd(cwd: Option<String>) -> Result<Option<String>> {
    let Some(cwd) = cwd.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let path = if let Ok(rest) = Path::new(&cwd).strip_prefix("~") {
        dirs::home_dir()
            .ok_or("cannot resolve home directory")?
            .join(rest)
    } else {
        PathBuf::from(&cwd)
    };
    if !path.is_dir() {
        return Err(format!(
            "cwd is not an existing directory: {}",
            path.display()
        ));
    }
    let path = std::path::absolute(path).map_err(|e| format!("could not resolve cwd: {e}"))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

fn now() -> String {
    Utc::now().to_rfc3339()
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn string(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().map(str::to_owned)
}
fn array(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn item(id: String, turn: Option<&str>, kind: ChatItemKind, native: Value) -> ChatItem {
    ChatItem {
        id,
        turn_id: turn.map(str::to_owned),
        role: ChatRole::Assistant,
        kind,
        text: String::new(),
        title: None,
        status: None,
        tool_name: None,
        command: None,
        cwd: None,
        diff: None,
        parent_tool_use_id: None,
        plan_steps: vec![],
        metadata: native,
        timestamp: now(),
    }
}
fn capability(provider: Provider, surface: HarnessSurface) -> ProviderCapabilities {
    ProviderCapabilities {
        provider,
        surface,
        available: true,
        cli_version: None,
        unavailable_reason: None,
        install_hint: None,
        supports_streaming: true,
        supports_steer: provider == Provider::Codex,
        supports_approvals: provider != Provider::Antigravity,
        supports_interrupt: provider != Provider::Antigravity,
        supports_live_settings: provider == Provider::Claude,
        models: vec![],
        permission_modes: vec![],
        approval_policies: vec![],
        sandbox_modes: vec![],
        slash_commands: vec![],
        observed_at: now(),
    }
}
fn unavailable(mut cap: ProviderCapabilities, reason: String) -> ProviderCapabilities {
    cap.available = false;
    cap.unavailable_reason = Some(reason);
    cap.supports_streaming = false;
    cap.supports_approvals = false;
    cap.supports_interrupt = false;
    cap.supports_steer = false;
    cap.supports_live_settings = false;
    cap
}
fn usage(v: &Value) -> TurnTokenUsage {
    let count = |keys: &[&str]| keys.iter().find_map(|k| v[*k].as_u64()).unwrap_or_default();
    let input = count(&["input_tokens", "inputTokens"]);
    let output = count(&["output_tokens", "outputTokens"]);
    TurnTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: count(&[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cachedInputTokens",
        ]),
        reasoning_tokens: count(&["thinking_tokens", "reasoningOutputTokens"]),
        total_tokens: v["total_tokens"]
            .as_u64()
            .or(v["totalTokens"].as_u64())
            .unwrap_or(input.saturating_add(output)),
        model_context_window: None,
        total_cost_usd: None,
    }
}

struct Reply {
    sender: oneshot::Sender<Result<Value>>,
    starting_thread: Option<String>,
}
type WriteFrame = (Value, oneshot::Sender<Result<()>>);

/// Every writer, reader, RPC table and approval belongs to exactly one generation.
struct Pipe {
    generation: String,
    writer: mpsc::Sender<WriteFrame>,
    pending: Mutex<HashMap<String, Reply>>,
    next: AtomicU64,
    revision: AtomicU64,
    retired: AtomicBool,
    stop: watch::Sender<bool>,
    reaped: watch::Receiver<bool>,
    stderr: Mutex<VecDeque<u8>>,
}
impl Pipe {
    fn alive(&self) -> bool {
        !*self.stop.borrow()
    }
    fn spawn(
        mut cmd: Command,
        owner: &HarnessManager,
        thread: Option<&str>,
        mut frame: impl FnMut(&HarnessManager, &Arc<Pipe>, Value) + Send + 'static,
    ) -> Result<Arc<Self>> {
        if owner.inner.closed.load(Ordering::Acquire) {
            return Err("shutdown".into());
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut stdin = child.stdin.take().ok_or("missing stdin")?;
        let stdout = child.stdout.take().ok_or("missing stdout")?;
        let mut stderr = child.stderr.take().ok_or("missing stderr")?;
        let (writer, mut writes) = mpsc::channel::<WriteFrame>(256);
        let (stop, mut stopping) = watch::channel(false);
        let (done, reaped) = watch::channel(false);
        let pipe = Arc::new(Self {
            generation: uid(),
            writer,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
            revision: AtomicU64::new(1),
            retired: AtomicBool::default(),
            stop,
            reaped,
            stderr: Mutex::new(VecDeque::with_capacity(STDERR_CAP)),
        });
        let weak = Arc::downgrade(&owner.inner);
        {
            let mut children = lock(&owner.inner.children);
            if owner.inner.closed.load(Ordering::Acquire) {
                return Err("shutdown".into());
            }
            children.insert(pipe.generation.clone(), pipe.clone());
        }
        if let Some(thread) = thread {
            owner.bind(thread, &pipe, None);
        }
        let p = pipe.clone();
        let write_task = tokio::spawn(async move {
            while let Some((msg, ack)) = writes.recv().await {
                let mut bytes = msg.to_string().into_bytes();
                bytes.push(b'\n');
                let result = stdin.write_all(&bytes).await.map_err(|e| e.to_string());
                let failed = result.is_err();
                let _ = ack.send(result);
                if failed {
                    p.stop.send_replace(true);
                    break;
                }
            }
        });
        let p = pipe.clone();
        let drain = tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut tail = lock(&p.stderr);
                let overflow = (tail.len() + n).saturating_sub(STDERR_CAP);
                tail.drain(..overflow);
                tail.extend(&buf[..n]);
            }
        });
        let p = pipe.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                tokio::select! { biased;
                    _ = stopping.changed() => break,
                    line = lines.next_line() => match line {
                        Ok(Some(s)) => {
                            let Some(owner)=weak.upgrade() else {break};
                            if let Ok(msg)=serde_json::from_str(&s) { frame(&HarnessManager::local(owner), &p,msg); }
                            else { break; }
                        },
                        _ => break,
                    }
                }
            }
            p.stop.send_replace(true);
            lock(&p.pending).clear();
            if let Some(owner) = weak.upgrade() {
                HarnessManager::local(owner).disconnected(&p);
            }
            write_task.abort();
            let _ = child.start_kill();
            let _ = child.wait().await;
            drain.abort();
            done.send_replace(true);
            if let Some(owner) = weak.upgrade() {
                lock(&owner.children).remove(&p.generation);
            }
        });
        Ok(pipe)
    }
    async fn send(&self, msg: Value) -> Result<()> {
        if !self.alive() {
            return Err("transport_closed".into());
        }
        let (tx, rx) = oneshot::channel();
        timeout(RPC_TIMEOUT, async {
            self.writer
                .send((msg, tx))
                .await
                .map_err(|_| "transport_closed")?;
            rx.await.map_err(|_| "transport_closed")?
        })
        .await
        .map_err(|_| {
            self.stop.send_replace(true);
            "write_timeout"
        })?
    }
    async fn rpc(&self, key: String, msg: Value) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        let starting_thread = (msg["method"] == "turn/start")
            .then(|| string(&msg["params"], "threadId"))
            .flatten();
        lock(&self.pending).insert(
            key.clone(),
            Reply {
                sender: tx,
                starting_thread,
            },
        );
        let result = timeout(RPC_TIMEOUT, async {
            self.send(msg).await?;
            rx.await.map_err(|_| "transport_closed")?
        })
        .await
        .unwrap_or_else(|_| Err("rpc_timeout".into()));
        lock(&self.pending).remove(&key);
        if result
            .as_ref()
            .is_err_and(|e| e == "rpc_timeout" || e == "write_timeout")
        {
            self.stop.send_replace(true);
        }
        result
    }
    fn reply(&self, key: &str, result: Result<Value>, m: &HarnessManager) {
        let pending = lock(&self.pending).remove(key);
        if let Some(waiter) = pending {
            if let (Some(id), Ok(v)) = (waiter.starting_thread, &result)
                && let Some(turn) = v["turn"]["id"].as_str()
            {
                m.publish_event(
                    &id,
                    Some(turn),
                    Payload::TurnStarted {
                        turn_id: turn.into(),
                        model: None,
                    },
                );
            }
            let _ = waiter.sender.send(result);
        }
    }
    async fn close(&self) {
        self.stop.send_replace(true);
        let _ = self.reaped.clone().wait_for(|done| *done).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDispatchReceipt {
    pub thread_id: String,
    pub turn_id: String,
}
#[derive(Debug)]
pub enum ReplayResult {
    Events(Vec<HarnessEvent>),
    HistoryExpired { epoch: String, earliest_seq: u64 },
    NotFound,
}

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;
#[derive(Clone)]
enum Receipt {
    Created(Box<HarnessThreadSummary>),
    Turn(TurnDispatchReceipt),
    ApprovalResolved(String),
    Done,
}
type ReceiptTx = watch::Sender<Option<Result<Receipt>>>;
type ReceiptRx = watch::Receiver<Option<Result<Receipt>>>;
#[derive(Default)]
struct Commands {
    entries: HashMap<String, ([u8; 32], ReceiptRx)>,
    order: VecDeque<String>,
}
impl Commands {
    fn reserve(&mut self, id: &str, fingerprint: String) -> Result<(ReceiptRx, Option<ReceiptTx>)> {
        use sha2::{Digest, Sha256};
        let fingerprint: [u8; 32] = Sha256::digest(fingerprint.as_bytes()).into();
        if let Some((original, rx)) = self.entries.get(id) {
            if *original != fingerprint {
                return Err("command_id_conflict".into());
            }
            return Ok((rx.clone(), None));
        }
        if self.entries.len() == RECEIPTS {
            let i = self
                .order
                .iter()
                .position(|id| {
                    self.entries
                        .get(id)
                        .is_some_and(|(_, rx)| rx.borrow().is_some())
                })
                .ok_or("command_queue_full")?;
            if let Some(old) = self.order.remove(i) {
                self.entries.remove(&old);
            }
        }
        let (tx, rx) = watch::channel(None);
        self.entries
            .insert(id.to_owned(), (fingerprint, rx.clone()));
        self.order.push_back(id.into());
        Ok((rx, Some(tx)))
    }
}
async fn receipt(mut rx: ReceiptRx) -> Result<Receipt> {
    rx.wait_for(Option::is_some)
        .await
        .map_err(|_| "dispatch_cancelled")?
        .clone()
        .ok_or("dispatch_cancelled")?
}

struct ThreadRuntime {
    ready: bool,
    state: OrderedThreadState,
    history: VecDeque<HarnessEvent>,
    events: broadcast::Sender<HarnessEvent>,
    commands: Commands,
    jobs: mpsc::Sender<Job>,
    generation: String,
    native_id: Option<String>,
    last_started: Option<String>,
    codex_applied: Option<CodexSettings>,
}
struct PendingApproval {
    generation: String,
    thread: String,
    native: Value,
    revision: u64,
    deadline: Instant,
    permissions: Option<Value>,
    claude_questions: Option<Vec<UserInputQuestion>>,
    cancelled: Arc<AtomicBool>,
    options: Vec<ApprovalOption>,
    tx: oneshot::Sender<ApprovalResolution>,
}
#[derive(Default)]
struct ApprovalRegistry {
    pending: Mutex<HashMap<String, PendingApproval>>,
}

struct Inner {
    epoch: String,
    codex: CodexSupervisor,
    claude: ClaudeManager,
    antigravity: AntigravityManager,
    threads: RwLock<HashMap<String, ThreadRuntime>>,
    // Orders committing a reducer update and broadcasting it after releasing the state lock.
    publication: Mutex<()>,
    approvals: ApprovalRegistry,
    global_commands: Mutex<Commands>,
    children: Mutex<HashMap<String, Arc<Pipe>>>,
    capability_cache: Mutex<Option<(Instant, Vec<ProviderCapabilities>)>>,
    probing: tokio::sync::Mutex<()>,
    closed: AtomicBool,
}
impl Drop for Inner {
    fn drop(&mut self) {
        for p in lock(&self.children).values() {
            p.stop.send_replace(true);
        }
    }
}
#[derive(Clone)]
pub struct HarnessManager {
    inner: Arc<Inner>,
    remote_only: bool,
}
impl Default for HarnessManager {
    fn default() -> Self {
        Self::new()
    }
}
impl HarnessManager {
    fn local(inner: Arc<Inner>) -> Self {
        Self {
            inner,
            remote_only: false,
        }
    }

    pub fn new() -> Self {
        let resolve =
            |name: &str| cli_binary(Path::new(name)).unwrap_or_else(|| PathBuf::from(name));
        Self::with_binaries(resolve("codex"), resolve("claude"), resolve("agy"))
    }
    pub fn with_binaries(
        codex_bin: impl Into<PathBuf>,
        claude_bin: impl Into<PathBuf>,
        agy_bin: impl Into<PathBuf>,
    ) -> Self {
        Self::local(Arc::new(Inner {
            epoch: uid(),
            codex: CodexSupervisor::new(codex_bin.into()),
            claude: ClaudeManager::new(claude_bin.into()),
            antigravity: AntigravityManager::new(agy_bin.into()),
            threads: RwLock::default(),
            publication: Mutex::default(),
            approvals: ApprovalRegistry::default(),
            global_commands: Mutex::default(),
            children: Mutex::default(),
            capability_cache: Mutex::default(),
            probing: tokio::sync::Mutex::default(),
            closed: AtomicBool::new(false),
        }))
    }
    fn threads(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, ThreadRuntime>> {
        self.inner.threads.read().unwrap_or_else(|e| e.into_inner())
    }
    fn threads_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, ThreadRuntime>> {
        self.inner
            .threads
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }
    pub fn remote_only(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            remote_only: true,
        }
    }

    fn visible(&self, thread: &ThreadRuntime) -> bool {
        !self.remote_only || (thread.ready && thread.state.snapshot.thread.remote_shared)
    }

    fn ensure_visible(&self, id: &str) -> Result<()> {
        if self.threads().get(id).is_some_and(|t| self.visible(t)) {
            Ok(())
        } else {
            Err("thread_not_found".into())
        }
    }

    fn cached_capabilities(&self, fresh: bool) -> Option<Vec<ProviderCapabilities>> {
        lock(&self.inner.capability_cache)
            .as_ref()
            .filter(|(at, _)| !fresh || at.elapsed() < Duration::from_secs(30))
            .map(|(_, caps)| caps.clone())
    }

    pub async fn probe_capabilities(&self) -> Vec<ProviderCapabilities> {
        if let Some(caps) = self.cached_capabilities(true) {
            return caps;
        }
        let _guard = self.inner.probing.lock().await;
        if let Some(caps) = self.cached_capabilities(true) {
            return caps;
        }
        self.refresh_capabilities().await
    }

    pub async fn probe_capabilities_fresh(&self) -> Vec<ProviderCapabilities> {
        let _guard = self.inner.probing.lock().await;
        self.refresh_capabilities().await
    }

    async fn refresh_capabilities(&self) -> Vec<ProviderCapabilities> {
        let _guard = self.inner.codex.lifecycle.read().await;
        let (cx, cl) = tokio::join!(self.inner.codex.probe(self), self.inner.claude.probe());
        let caps = vec![cx, cl, self.inner.antigravity.probe()];
        *lock(&self.inner.capability_cache) = Some((Instant::now(), caps.clone()));
        caps
    }

    pub fn list_threads(&self) -> Vec<HarnessThreadSummary> {
        let mut list: Vec<_> = self
            .threads()
            .values()
            .filter(|t| t.ready && self.visible(t))
            .map(|t| t.state.snapshot.thread.clone())
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }
    pub fn get_snapshot(&self, id: &str) -> Option<ThreadSnapshot> {
        self.threads()
            .get(id)
            .filter(|t| self.visible(t))
            .map(|t| t.state.snapshot.clone())
    }
    fn summary(&self, id: &str) -> Result<HarnessThreadSummary> {
        self.threads()
            .get(id)
            .filter(|r| self.visible(r))
            .map(|r| r.state.snapshot.thread.clone())
            .ok_or_else(|| "thread_not_found".into())
    }
    pub fn set_remote_shared(&self, id: &str, shared: bool) -> Result<HarnessThreadSummary> {
        if self.remote_only {
            return Err("forbidden".into());
        }
        self.modify_summary(id, |t| t.remote_shared = shared);
        self.summary(id)
    }
    fn pipe(&self, id: &str) -> Result<Arc<Pipe>> {
        let generation = self
            .threads()
            .get(id)
            .filter(|t| self.visible(t))
            .ok_or("thread_not_found")?
            .generation
            .clone();
        lock(&self.inner.children)
            .get(&generation)
            .filter(|p| p.alive())
            .cloned()
            .ok_or_else(|| "transport_closed".into())
    }
    fn native_id(&self, id: &str) -> Option<String> {
        self.threads().get(id).and_then(|r| r.native_id.clone())
    }
    fn bind(&self, id: &str, p: &Pipe, native: Option<String>) {
        if let Some(r) = self.threads_mut().get_mut(id) {
            r.generation = p.generation.clone();
            if native.is_some() {
                r.native_id = native;
            }
        }
    }
    fn belongs(&self, id: &str, p: &Pipe) -> bool {
        self.threads()
            .get(id)
            .is_some_and(|r| r.generation == p.generation)
    }
    pub fn subscribe_thread(&self, id: &str) -> Option<broadcast::Receiver<HarnessEvent>> {
        self.threads()
            .get(id)
            .filter(|r| self.visible(r))
            .map(|r| r.events.subscribe())
    }
    pub fn replay_since(&self, id: &str, epoch: Option<&str>, after_seq: u64) -> ReplayResult {
        let threads = self.threads();
        let Some(r) = threads.get(id).filter(|r| self.visible(r)) else {
            return ReplayResult::NotFound;
        };
        let earliest = r.history.front().map_or(1, |e| e.seq);
        if epoch.is_some_and(|ep| ep != self.inner.epoch)
            || after_seq.saturating_add(1) < earliest
            || after_seq > r.state.last_seq()
        {
            return ReplayResult::HistoryExpired {
                epoch: self.inner.epoch.clone(),
                earliest_seq: earliest,
            };
        }
        ReplayResult::Events(
            r.history
                .iter()
                .filter(|e| e.seq > after_seq)
                .cloned()
                .collect(),
        )
    }
    pub fn publish_event(&self, id: &str, turn: Option<&str>, payload: Payload) {
        self.publish(id, turn, |_| Some(payload))
    }
    fn publish(
        &self,
        id: &str,
        turn: Option<&str>,
        make: impl FnOnce(&mut ThreadRuntime) -> Option<Payload>,
    ) {
        let _order = lock(&self.inner.publication);
        let (tx, event) = {
            let mut threads = self.threads_mut();
            let Some(r) = threads.get_mut(id) else { return };
            let Some(payload) = make(r) else { return };
            let item_id = match &payload {
                Payload::ItemUpserted { item } => Some(&item.id),
                Payload::TextDelta { item_id, .. }
                | Payload::CommandOutputDelta { item_id, .. }
                | Payload::ReasoningDelta { item_id, .. } => Some(item_id),
                _ => None,
            }
            .cloned();
            match &payload {
                Payload::TurnStarted { turn_id, .. } => {
                    if r.last_started.as_ref() == Some(turn_id) {
                        return;
                    }
                    r.last_started = Some(turn_id.clone());
                }
                Payload::TurnCompleted { turn_id, .. } => {
                    if r.state
                        .snapshot
                        .thread
                        .active_turn_id
                        .as_ref()
                        .is_none_or(|active| active == turn_id)
                    {
                        r.last_started = Some(turn_id.clone());
                    }
                    for a in &r.state.snapshot.pending_approvals {
                        if a.turn_id.as_ref() == Some(turn_id)
                            && let Some(pending) =
                                lock(&self.inner.approvals.pending).remove(&a.approval_id)
                        {
                            pending.cancelled.store(true, Ordering::Release);
                        }
                    }
                }
                _ => {}
            }
            let event = HarnessEvent {
                v: PROTOCOL_VERSION,
                epoch: self.inner.epoch.clone(),
                seq: r.state.last_seq() + 1,
                thread_id: id.into(),
                provider: r.state.snapshot.thread.provider,
                turn_id: turn.map(str::to_owned),
                item_id,
                timestamp: now(),
                payload,
            };
            r.state.apply_event(event.clone());
            if r.history.len() == HISTORY {
                r.history.pop_front();
            }
            r.history.push_back(event.clone());
            (r.events.clone(), event)
        };
        let _ = tx.send(event);
    }
    fn modify_summary(&self, id: &str, f: impl FnOnce(&mut HarnessThreadSummary)) {
        self.publish(id, None, |r| {
            let mut thread = r.state.snapshot.thread.clone();
            f(&mut thread);
            thread.updated_at = now();
            Some(Payload::ThreadUpdated { thread })
        })
    }
    fn insert(
        &self,
        thread: HarnessThreadSummary,
        native: Option<String>,
        generation: String,
    ) -> Result<()> {
        let mut threads = self.threads_mut();
        if threads.contains_key(&thread.thread_id) {
            return Err("thread_already_open".into());
        }
        let (jobs, mut rx) = mpsc::channel::<Job>(RECEIPTS);
        tokio::spawn(async move {
            while let Some(job) = rx.recv().await {
                job.await;
            }
        });
        let codex_applied = match &thread.settings {
            ProviderSettings::Codex(settings) => Some(settings.clone()),
            _ => None,
        };
        threads.insert(
            thread.thread_id.clone(),
            ThreadRuntime {
                ready: false,
                state: OrderedThreadState::from_snapshot(ThreadSnapshot {
                    thread,
                    epoch: self.inner.epoch.clone(),
                    seq: 0,
                    items: vec![],
                    pending_approvals: vec![],
                    latest_plan: vec![],
                    latest_diff: None,
                    token_usage: None,
                    rate_limit: None,
                }),
                history: VecDeque::with_capacity(HISTORY),
                events: broadcast::channel(HISTORY).0,
                commands: Commands::default(),
                jobs,
                generation,
                native_id: native,
                last_started: None,
                codex_applied,
            },
        );
        Ok(())
    }
    async fn dispatch<F>(&self, id: &str, cmd: &str, args: Value, job: F) -> Result<Receipt>
    where
        F: Future<Output = Result<Receipt>> + Send + 'static,
    {
        let rx = {
            let mut threads = self.threads_mut();
            let r = threads.get_mut(id).ok_or("thread_not_found")?;
            if !self.visible(r) {
                return Err("thread_not_found".into());
            }
            if !r.ready {
                return Err("thread_initializing".into());
            }
            let (rx, tx) = r.commands.reserve(cmd, args.to_string())?;
            if let Some(tx) = tx {
                let manager = self.clone();
                let id = id.to_owned();
                r.jobs
                    .try_send(Box::pin(async move {
                        let result = match manager.ensure_visible(&id) {
                            Ok(()) => job.await,
                            Err(e) => Err(e),
                        };
                        tx.send_replace(Some(result));
                    }))
                    .map_err(|_| "command_queue_full")?;
            }
            rx
        };
        let result = receipt(rx).await?;
        self.ensure_visible(id)?;
        Ok(result)
    }
    pub async fn create_thread(
        &self,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        let settings = settings.unwrap_or_else(|| ProviderSettings::default_for(provider));
        if settings.provider() != provider {
            return Err("settings_provider_mismatch".into());
        }
        let cwd = resolve_cwd(cwd)?;
        if self.remote_only
            && let Some(native) = &resume_id
            && self.threads().values().any(|t| {
                t.state.snapshot.thread.provider == provider
                    && t.native_id.as_ref() == Some(native)
                    && !self.visible(t)
            })
        {
            return Err("thread_not_found".into());
        }
        let args = json!([
            self.remote_only,
            provider,
            cwd,
            resume_id,
            settings,
            initial_prompt
        ])
        .to_string();
        let (rx, tx) = lock(&self.inner.global_commands).reserve(command_id, args)?;
        if let Some(tx) = tx {
            let m = self.clone();
            tokio::spawn(async move {
                let res = m.create(cwd, resume_id, settings, initial_prompt).await;
                tx.send_replace(Some(res.map(Box::new).map(Receipt::Created)));
            });
        }
        match receipt(rx).await? {
            Receipt::Created(t) => {
                self.ensure_visible(&t.thread_id)?;
                Ok(*t)
            }
            _ => Err("command_id_conflict".into()),
        }
    }
    async fn create(
        &self,
        cwd: Option<String>,
        resume: Option<String>,
        settings: ProviderSettings,
        prompt: Option<String>,
    ) -> Result<HarnessThreadSummary> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("shutdown".into());
        }
        let provider = settings.provider();
        let mut id = uid();
        let mut generation = String::new();
        let mut native = resume.clone();
        let mut model = settings.model().map(str::to_owned);
        let mut history = Value::Null;
        let codex_guard = if provider == Provider::Codex {
            Some(self.inner.codex.lifecycle.read().await)
        } else {
            None
        };
        if let ProviderSettings::Codex(s) = &settings {
            let p = self.inner.codex.connection(self).await?;
            let result = codex::open(&p, cwd.as_deref(), resume.as_deref(), s).await?;
            id = string(&result["thread"], "id").ok_or("missing thread.id")?;
            history = result["thread"]["turns"].clone();
            model = string(&result, "model").or(model);
            native = Some(id.clone());
            generation = p.generation.clone();
        }
        let thread = HarnessThreadSummary {
            thread_id: id.clone(),
            provider,
            title: prompt
                .as_deref()
                .map(|s| s.chars().take(80).collect())
                .unwrap_or_else(|| provider.display_name().into()),
            cwd: cwd.clone(),
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: settings.clone(),
            pending_approval_count: 0,
            epoch: self.inner.epoch.clone(),
            last_seq: 0,
            updated_at: now(),
            model,
            last_error: None,
            remote_shared: true,
        };
        self.insert(thread.clone(), native, generation)?;
        self.publish_event(&id, None, Payload::ThreadUpdated { thread });
        let launched = match &settings {
            ProviderSettings::Claude(s) => {
                self.inner
                    .claude
                    .launch(self, &id, cwd.as_deref(), resume.as_deref(), s)
                    .await
            }
            ProviderSettings::Antigravity(s) => {
                self.inner
                    .antigravity
                    .launch(self, &id, cwd.as_deref(), resume.as_deref(), s)
            }
            _ => {
                codex::restore(self, &id, &history);
                Ok(())
            }
        };
        if let Err(e) = launched {
            self.threads_mut().remove(&id);
            return Err(e);
        }
        self.threads_mut()
            .get_mut(&id)
            .ok_or("thread_not_found")?
            .ready = true;
        drop(codex_guard);
        if let Some(prompt) = prompt {
            self.send_turn(&id, &prompt, None, &uid()).await?;
        }
        self.summary(&id)
    }
    pub async fn send_turn(
        &self,
        id: &str,
        prompt: &str,
        settings: Option<ProviderSettings>,
        cmd: &str,
    ) -> Result<TurnDispatchReceipt> {
        let args = json!(["send", prompt, settings]);
        let m = self.clone();
        let tid = id.to_owned();
        let prompt = prompt.to_owned();
        let result = self
            .dispatch(id, cmd, args, async move {
                let turn = m.start_turn(&tid, &prompt, settings).await?;
                Ok(Receipt::Turn(TurnDispatchReceipt {
                    thread_id: tid,
                    turn_id: turn,
                }))
            })
            .await?;
        match result {
            Receipt::Turn(turn) => Ok(turn),
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn start_turn(
        &self,
        id: &str,
        prompt: &str,
        settings: Option<ProviderSettings>,
    ) -> Result<String> {
        if self.summary(id)?.active_turn_id.is_some() {
            return Err("turn_active".into());
        }
        if let Some(settings) = settings {
            self.apply_settings(id, settings).await?;
        }
        let thread = self.summary(id)?;
        let cwd = thread.cwd.as_deref();
        if let ProviderSettings::Codex(settings) = &thread.settings {
            let _guard = self.inner.codex.lifecycle.read().await;
            let pipe = self.inner.codex.connection(self).await?;
            if !self.belongs(id, &pipe) {
                let restored = codex::open(&pipe, cwd, Some(id), settings).await?;
                if restored["thread"]["id"] != id {
                    return Err("resume_id_mismatch".into());
                }
                self.bind(id, &pipe, Some(id.into()));
            }
            let previous = self
                .threads()
                .get(id)
                .and_then(|t| t.codex_applied.clone())
                .unwrap_or_default();
            let turn = codex::start(self, &pipe, id, prompt, cwd, settings, &previous).await?;
            if let Some(t) = self.threads_mut().get_mut(id) {
                t.codex_applied = Some(settings.clone());
            }
            return Ok(turn);
        }
        let pipe = match self.pipe(id) {
            Ok(pipe) => pipe,
            Err(_) => {
                let resume = self.native_id(id);
                if resume.is_none()
                    && self
                        .threads()
                        .get(id)
                        .is_some_and(|r| r.last_started.is_some())
                {
                    return Err("session_unavailable".into());
                }
                match &thread.settings {
                    ProviderSettings::Claude(s) => {
                        self.inner
                            .claude
                            .launch(self, id, cwd, resume.as_deref(), s)
                            .await?
                    }
                    ProviderSettings::Antigravity(s) => self.inner.antigravity.launch(
                        self,
                        id,
                        cwd,
                        Some(resume.as_deref().ok_or("session_unavailable")?),
                        s,
                    )?,
                    _ => return Err("unsupported_provider".into()),
                }
                self.pipe(id)?
            }
        };
        self.ensure_visible(id)?;
        let turn = uid();
        self.publish_event(
            id,
            Some(&turn),
            Payload::TurnStarted {
                turn_id: turn.clone(),
                model: thread.model,
            },
        );
        let mut user = item(uid(), Some(&turn), ChatItemKind::Message, Value::Null);
        user.role = ChatRole::User;
        user.text = prompt.into();
        self.publish_event(id, Some(&turn), Payload::ItemUpserted { item: user });
        let msg = match thread.provider {
            Provider::Claude => {
                json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":prompt}]},"parent_tool_use_id":null})
            }
            _ => json!({"event":"user","message":{"content":prompt}}),
        };
        if let Err(e) = pipe.send(msg).await {
            self.finish(id, &turn, "failed", Some(e.clone()));
            return Err(e);
        }
        Ok(turn)
    }

    fn finish(&self, id: &str, turn: &str, status: &str, error: Option<String>) {
        self.publish_event(
            id,
            Some(turn),
            Payload::TurnCompleted {
                turn_id: turn.into(),
                status: status.into(),
                error,
            },
        )
    }
    pub async fn steer_turn(
        &self,
        id: &str,
        expected: &str,
        prompt: &str,
        cmd: &str,
    ) -> Result<()> {
        let m = self.clone();
        let tid = id.to_owned();
        let turn = expected.to_owned();
        let input = prompt.to_owned();
        let args = json!(["steer", expected, prompt]);
        self.dispatch(id,cmd,args,async move {
            let thread=m.summary(&tid)?;
            if thread.provider!=Provider::Codex{return Err("steer_unsupported".into())}
            if thread.active_turn_id.as_ref()!=Some(&turn){return Err("turn_mismatch".into())}
            let pipe=m.pipe(&tid)?;
            let params=json!({"threadId":tid,"expectedTurnId":turn,"input":[{"type":"text","text":input}]});
            codex::call(&pipe,"turn/steer",params).await?;
            Ok(Receipt::Done)
        }).await.map(|_|())
    }
    pub async fn interrupt_turn(&self, id: &str, turn: Option<&str>, cmd: &str) -> Result<()> {
        let m = self.clone();
        let tid = id.to_owned();
        let expected = turn.map(str::to_owned);
        self.dispatch(id, cmd, json!(["interrupt", turn]), async move {
            let t = m.summary(&tid)?;
            let active = t.active_turn_id.ok_or("no_active_turn")?;
            if expected.is_some_and(|s| s != active) {
                return Err("turn_mismatch".into());
            }
            let p = m.pipe(&tid)?;
            match t.provider {
                Provider::Codex => {
                    codex::call(
                        &p,
                        "turn/interrupt",
                        json!({"threadId":tid,"turnId":active}),
                    )
                    .await?;
                }
                Provider::Claude => {
                    claude::control(&p, json!({"subtype":"interrupt"})).await?;
                }
                _ => return Err("interrupt_unsupported".into()),
            }
            m.publish(&tid, Some(&active), |r| {
                let mut thread = r.state.snapshot.thread.clone();
                if thread.active_turn_id.as_ref() != Some(&active) {
                    return None;
                }
                thread.status = ThreadRunStatus::Stopping;
                Some(Payload::ThreadUpdated { thread })
            });
            Ok(Receipt::Done)
        })
        .await
        .map(|_| ())
    }
    async fn apply_settings(&self, id: &str, settings: ProviderSettings) -> Result<()> {
        let t = self.summary(id)?;
        match (&t.settings, &settings) {
            (ProviderSettings::Claude(old), ProviderSettings::Claude(new)) => {
                claude::live_settings(self, id, old, new).await?;
            }
            (ProviderSettings::Codex(_), ProviderSettings::Codex(s)) => {
                codex::sandbox(s)?;
            }
            (ProviderSettings::Antigravity(old), ProviderSettings::Antigravity(new))
                if old == new => {}
            (ProviderSettings::Antigravity(_), ProviderSettings::Antigravity(_)) => {
                return Err("restart_required".into());
            }
            _ => return Err("settings_provider_mismatch".into()),
        }
        self.modify_summary(id, |t| {
            t.model = settings.model().map(str::to_owned);
            t.settings = settings;
        });
        Ok(())
    }
    pub async fn update_settings(
        &self,
        id: &str,
        settings: ProviderSettings,
    ) -> Result<HarnessThreadSummary> {
        self.settings_command(id, settings, &uid()).await
    }
    async fn settings_command(
        &self,
        id: &str,
        settings: ProviderSettings,
        cmd: &str,
    ) -> Result<HarnessThreadSummary> {
        let m = self.clone();
        let tid = id.to_owned();
        match self
            .dispatch(id, cmd, json!(["settings", settings]), async move {
                m.apply_settings(&tid, settings).await?;
                Ok(Receipt::Created(Box::new(m.summary(&tid)?)))
            })
            .await?
        {
            Receipt::Created(t) => Ok(*t),
            _ => Err("command_id_conflict".into()),
        }
    }
    async fn approval_command(
        &self,
        id: &str,
        resolution: ApprovalResolution,
        cmd: &str,
    ) -> Result<()> {
        let args = json!(["resolve", self.remote_only, id, resolution]).to_string();
        let (rx, tx) = lock(&self.inner.global_commands).reserve(cmd, args)?;
        if let Some(tx) = tx {
            tx.send_replace(Some(
                self.resolve_owned_approval(id, resolution)
                    .map(Receipt::ApprovalResolved),
            ));
        }
        match receipt(rx).await? {
            Receipt::ApprovalResolved(thread_id) => self.ensure_visible(&thread_id),
            _ => Err("command_id_conflict".into()),
        }
    }
    pub fn resolve_approval(&self, id: &str, resolution: ApprovalResolution) -> Result<()> {
        self.resolve_owned_approval(id, resolution).map(|_| ())
    }
    fn resolve_owned_approval(&self, id: &str, resolution: ApprovalResolution) -> Result<String> {
        let (thread, decision) = {
            let threads = self.threads();
            let mut pending = lock(&self.inner.approvals.pending);
            let a = pending.get(id).ok_or(if self.remote_only {
                "thread_not_found"
            } else {
                "approval_not_pending"
            })?;
            if !threads.get(&a.thread).is_some_and(|t| self.visible(t)) {
                return Err("thread_not_found".into());
            }
            if resolution.revision != Some(a.revision)
                || !a.options.iter().any(|o| o.id == resolution.decision)
            {
                return Err("invalid_approval_decision".into());
            }
            if resolution.decision == "accept"
                && let Some(questions) = &a.claude_questions
            {
                claude::validate_answers(questions, &resolution)?;
            }
            if let (Some(requested), Some(grant)) = (&a.permissions, &resolution.updated_input)
                && (!grant.is_object() || !permission_subset(grant, requested))
            {
                return Err("unrequested_permissions".into());
            }
            if !threads
                .get(&a.thread)
                .is_some_and(|t| t.generation == a.generation)
                || Instant::now() >= a.deadline
                || !lock(&self.inner.children)
                    .get(&a.generation)
                    .is_some_and(|p| p.alive())
            {
                return Err("approval_expired".into());
            }
            let a = pending.remove(id).ok_or("approval_not_pending")?;
            let decision = resolution.decision.clone();
            a.tx.send(resolution).map_err(|_| "approval_closed")?;
            (a.thread, decision)
        };
        self.publish_event(
            &thread,
            None,
            Payload::ApprovalResolved {
                approval_id: id.into(),
                decision,
            },
        );
        Ok(thread)
    }
    fn cancel_native(&self, p: &Pipe, native: &Value, thread: Option<&str>) {
        let mut pending = lock(&self.inner.approvals.pending);
        let id = pending
            .iter()
            .find(|(_, a)| {
                a.generation == p.generation
                    && a.native == *native
                    && thread.is_none_or(|t| a.thread == t)
            })
            .map(|(id, _)| id.clone());
        let Some((id, a)) = id.and_then(|id| pending.remove(&id).map(|a| (id, a))) else {
            return;
        };
        a.cancelled.store(true, Ordering::Release);
        drop(a.tx);
        drop(pending);
        self.publish_event(
            &a.thread,
            None,
            Payload::ApprovalResolved {
                approval_id: id,
                decision: "cancel".into(),
            },
        );
    }
    fn disconnected(&self, p: &Pipe) {
        let threads: Vec<_> = self
            .threads()
            .iter()
            .filter(|(_, r)| r.generation == p.generation)
            .map(|(id, r)| (id.clone(), r.state.snapshot.thread.active_turn_id.clone()))
            .collect();
        for (id, turn) in threads {
            let native: Vec<_> = lock(&self.inner.approvals.pending)
                .values()
                .filter(|a| a.generation == p.generation && a.thread == id)
                .map(|a| a.native.clone())
                .collect();
            for n in native {
                self.cancel_native(p, &n, Some(&id));
            }
            if let Some(turn) = turn {
                self.publish(&id, Some(&turn), |r| {
                    if r.generation != p.generation
                        || r.state.snapshot.thread.active_turn_id.as_ref() != Some(&turn)
                    {
                        return None;
                    }
                    Some(Payload::TurnCompleted {
                        turn_id: turn.clone(),
                        status: "failed".into(),
                        error: Some("transport_closed".into()),
                    })
                });
            }
        }
    }
    fn approval(
        &self,
        p: &Arc<Pipe>,
        native: Value,
        mut a: ApprovalRequest,
        lifetime: Duration,
        reply: impl FnOnce(Option<ApprovalResolution>) -> Value + Send + 'static,
    ) {
        self.cancel_native(p, &native, Some(&a.thread_id));
        a.revision = p.revision.fetch_add(1, Ordering::Relaxed);
        let id = a.approval_id.clone();
        let thread = a.thread_id.clone();
        let (tx, mut rx) = oneshot::channel();
        let deadline = Instant::now() + lifetime.min(APPROVAL_TIMEOUT);
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = PendingApproval {
            cancelled: cancelled.clone(),
            claude_questions: (a.provider == Provider::Claude && a.kind == ApprovalKind::UserInput)
                .then(|| a.questions.clone()),
            permissions: if a.kind == ApprovalKind::Permissions {
                a.tool_input.clone()
            } else {
                None
            },
            generation: p.generation.clone(),
            thread: thread.clone(),
            native,
            revision: a.revision,
            deadline,
            options: a.options.clone(),
            tx,
        };
        let mut opened = false;
        self.publish(&thread, a.turn_id.clone().as_deref(), |r| {
            if r.generation != p.generation
                || !p.alive()
                || a.turn_id.is_some() && r.state.snapshot.thread.active_turn_id != a.turn_id
            {
                return None;
            }
            lock(&self.inner.approvals.pending).insert(id.clone(), pending);
            opened = true;
            Some(Payload::ApprovalOpened { approval: a })
        });
        let owner = Arc::downgrade(&self.inner);
        let p = p.clone();
        tokio::spawn(async move {
            let decision = if opened {
                let received = tokio::select! {
                    biased;
                    r=&mut rx=>Some(r),
                    _=tokio::time::sleep_until(deadline)=>{
                        let inner=owner.upgrade();
                        let expired=inner.as_ref().is_some_and(|i|lock(&i.approvals.pending).remove(&id).is_some());
                        if expired && let Some(inner)=inner {
                            HarnessManager::local(inner).publish_event(&thread,None,Payload::ApprovalResolved{approval_id:id,decision:"decline".into()});
                            None
                        } else {
                            // Another task claimed the entry first. Honor its terminal decision.
                            Some(rx.await)
                        }
                    }
                };
                match received {
                    Some(Ok(d)) => Some(d),
                    Some(Err(_)) if cancelled.load(Ordering::Acquire) => return,
                    _ => None,
                }
            } else {
                None
            };
            let _ = p.send(reply(decision)).await;
        });
    }
    pub async fn reset_codex_runtime(&self) {
        let _guard = self.inner.codex.lifecycle.write().await;
        *lock(&self.inner.capability_cache) = None;
        self.inner.codex.retire(self).await;
    }

    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        let pipes: Vec<_> = lock(&self.inner.children).values().cloned().collect();
        for p in &pipes {
            p.stop.send_replace(true);
        }
        for p in pipes {
            p.close().await;
        }
    }
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn stderr_bytes(&self, id: &str) -> Result<usize> {
        Ok(lock(&self.pipe(id)?.stderr).len())
    }
}
fn request(
    thread: &str,
    turn: Option<String>,
    provider: Provider,
    kind: ApprovalKind,
    title: &str,
) -> ApprovalRequest {
    let mut decisions = vec!["accept", "decline", "cancel"];
    if provider == Provider::Codex
        && matches!(
            kind,
            ApprovalKind::CommandExecution | ApprovalKind::FileChange | ApprovalKind::Permissions
        )
    {
        decisions.insert(1, "accept_session");
    }
    ApprovalRequest {
        approval_id: uid(),
        thread_id: thread.into(),
        turn_id: turn,
        item_id: None,
        provider,
        kind,
        title: title.into(),
        description: None,
        command: None,
        cwd: None,
        diff: None,
        tool_name: None,
        tool_input: None,
        questions: vec![],
        options: decisions
            .into_iter()
            .map(|s| ApprovalOption {
                id: s.into(),
                label: s.replace('_', " "),
                style: if s == "accept" {
                    "primary"
                } else {
                    "secondary"
                }
                .into(),
            })
            .collect(),
        revision: 1,
        created_at: now(),
    }
}

// Keep each permission domain intact, including its deny rules and scan limits.
// The client can grant either requested domain independently, or omit both.
fn permission_subset(chosen: &Value, requested: &Value) -> bool {
    chosen
        .as_object()
        .is_some_and(|fields| fields.iter().all(|(k, v)| requested.get(k) == Some(v)))
}
