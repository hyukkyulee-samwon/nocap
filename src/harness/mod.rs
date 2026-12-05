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
    os::unix::fs::{MetadataExt, PermissionsExt},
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
/// One thread/resume reply carries a whole transcript on a single line.
const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 2048;
const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const REAP_INTERVAL: Duration = Duration::from_secs(60);
/// The decision given to a provider reply when nobody answered in time.
const TIMEOUT_DECISION: &str = "timeout";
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

fn resolve_cwd(cwd: Option<String>, remote: bool) -> Result<Option<String>> {
    let cwd = match cwd.filter(|s| !s.trim().is_empty()) {
        Some(cwd) => cwd,
        None if remote => ".".into(),
        None => return Ok(None),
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
    if remote {
        let path = path
            .canonicalize()
            .map_err(|e| format!("could not resolve cwd: {e}"))?;
        let home = dirs::home_dir()
            .ok_or("cannot resolve home directory")?
            .canonicalize()
            .map_err(|e| format!("could not resolve home directory: {e}"))?;
        // Directory identity also covers case-insensitive names and macOS volume aliases.
        let directory = path
            .metadata()
            .map_err(|e| format!("could not inspect cwd: {e}"))?;
        for ancestor in home.ancestors() {
            let parent = ancestor
                .metadata()
                .map_err(|e| format!("could not inspect home ancestor: {e}"))?;
            if (directory.dev(), directory.ino()) == (parent.dev(), parent.ino()) {
                return Err("remote_cwd_not_allowed".into());
            }
        }
        return path
            .into_os_string()
            .into_string()
            .map(Some)
            .map_err(|_| "remote_cwd_not_allowed".into());
    }
    let path = std::path::absolute(path).map_err(|e| format!("could not resolve cwd: {e}"))?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

/// The scopes of the paired device a manager handle acts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteScope {
    pub write: bool,
    pub approvals: bool,
}

/// `^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$`. A session ID can never be read as a CLI flag.
pub fn valid_resume_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
}

fn valid_cli_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value.chars().all(|c| c.is_ascii_graphic())
}

/// Values that become CLI arguments. Codex settings travel as JSON-RPC parameters.
fn validate_settings(settings: &ProviderSettings) -> Result<()> {
    let (values, tools): (Vec<&Option<String>>, &[String]) = match settings {
        ProviderSettings::Claude(s) => (
            vec![&s.model, &s.effort, &s.permission_mode],
            &s.allowed_tools,
        ),
        ProviderSettings::Antigravity(s) => {
            if s.effort
                .as_deref()
                .is_some_and(|e| !antigravity::EFFORTS.contains(&e))
                || s.mode
                    .as_deref()
                    .is_some_and(|m| !m.is_empty() && !antigravity::MODES.contains(&m))
            {
                return Err("invalid_settings".into());
            }
            (vec![&s.model], &[])
        }
        ProviderSettings::Codex(_) => return Ok(()),
    };
    let tool = |t: &String| {
        !t.trim().is_empty()
            && t.len() <= 256
            && !t.starts_with('-')
            && !t.chars().any(char::is_control)
    };
    if values.into_iter().flatten().all(|v| valid_cli_value(v)) && tools.iter().all(tool) {
        Ok(())
    } else {
        Err("invalid_settings".into())
    }
}

/// Settings that let an agent act with nobody approving. A device needs the approvals scope
/// to request them. Anything outside the listed attended values counts as unattended.
fn unattended(settings: &ProviderSettings) -> bool {
    match settings {
        ProviderSettings::Claude(s) => {
            !matches!(s.permission_mode.as_deref(), None | Some("default" | "plan"))
                || !s.allowed_tools.is_empty()
        }
        ProviderSettings::Codex(s) => {
            !matches!(
                s.approval_policy.as_deref(),
                None | Some("untrusted" | "on-request" | "on-failure")
            ) || !matches!(
                s.sandbox_mode.as_deref(),
                None | Some("read-only" | "workspace-write")
            )
        }
        ProviderSettings::Antigravity(s) => {
            matches!(s.mode.as_deref(), Some("auto" | "accept-edits"))
        }
    }
}

/// Whether `new` could grant more than `old`. Each order runs from strictest to loosest
/// and an unlisted value ranks loosest. `None` is a default this code cannot see, so
/// only the strictest value is known to be no looser than it.
fn loosens(old: &ProviderSettings, new: &ProviderSettings) -> bool {
    fn looser(order: &[&str], old: Option<&str>, new: Option<&str>) -> bool {
        let rank = |value: &str| order.iter().position(|known| *known == value);
        match (old, new) {
            _ if old == new => false,
            (_, None) => true,
            (None, Some(new)) => rank(new) != Some(0),
            (Some(old), Some(new)) => match (rank(old), rank(new)) {
                (Some(old), Some(new)) => new > old,
                (_, new) => new.is_none(),
            },
        }
    }
    match (old, new) {
        (ProviderSettings::Claude(old), ProviderSettings::Claude(new)) => {
            let mode = |s: &ClaudeSettings| s.permission_mode.clone().unwrap_or("default".into());
            looser(&["plan", "default"], Some(&mode(old)), Some(&mode(new)))
                || new
                    .allowed_tools
                    .iter()
                    .any(|tool| !old.allowed_tools.contains(tool))
        }
        (ProviderSettings::Codex(old), ProviderSettings::Codex(new)) => {
            looser(
                &["untrusted", "on-request", "on-failure", "never"],
                old.approval_policy.as_deref(),
                new.approval_policy.as_deref(),
            ) || looser(
                &["read-only", "workspace-write", "danger-full-access"],
                old.sandbox_mode.as_deref(),
                new.sandbox_mode.as_deref(),
            )
        }
        (ProviderSettings::Antigravity(old), ProviderSettings::Antigravity(new)) => {
            fn mode(s: &AntigravitySettings) -> &str {
                s.mode
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default")
            }
            looser(
                &["plan", "default", "accept-edits", "auto"],
                Some(mode(old)),
                Some(mode(new)),
            )
        }
        _ => false,
    }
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
        supports_interrupt: true,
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
    /// The end of what the CLI wrote to stderr, such as a login or flag error.
    fn stderr_tail(&self) -> Option<String> {
        let tail = lock(&self.stderr);
        let bytes: Vec<u8> = tail
            .iter()
            .skip(tail.len().saturating_sub(STDERR_TAIL))
            .copied()
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == char::REPLACEMENT_CHARACTER);
        (!text.is_empty()).then(|| text.to_owned())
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
        let previous = thread.map(|id| owner.generation(id)).transpose()?;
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
        let bound = thread
            .zip(previous)
            .is_none_or(|(id, previous)| owner.replace_generation(id, &previous, &pipe));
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
        let mut drain = tokio::spawn(async move {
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
            let mut stdout = BufReader::new(stdout);
            let mut line = Vec::new();
            // The rest of an oversized line is dropped up to its newline.
            let mut skipping = false;
            let exited = loop {
                if line.capacity() > 1024 * 1024 {
                    line = Vec::new();
                }
                line.clear();
                let mut limited = (&mut stdout).take(MAX_LINE as u64);
                let read = tokio::select! { biased;
                    _ = stopping.changed() => break false,
                    read = limited.read_until(b'\n', &mut line) => read,
                };
                if !matches!(read, Ok(n) if n > 0) {
                    break true;
                }
                let truncated = !line.ends_with(b"\n") && line.len() >= MAX_LINE;
                if std::mem::replace(&mut skipping, truncated) || truncated {
                    continue;
                }
                // A stray log line or blank line on stdout must not take down the transport.
                let Ok(msg) = serde_json::from_slice(&line) else {
                    continue;
                };
                let Some(owner) = weak.upgrade() else {
                    break false;
                };
                frame(&HarnessManager::local(owner), &p, msg);
            };
            p.stop.send_replace(true);
            lock(&p.pending).clear();
            if exited {
                // Let the last stderr bytes arrive so the failure can say why.
                let _ = timeout(Duration::from_millis(250), &mut drain).await;
            }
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
        if !bound {
            pipe.stop.send_replace(true);
            return Err("thread_not_found".into());
        }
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
        // A slow reply fails this call only. Other threads may share the pipe, and a
        // handshake caller closes the pipe itself. A stalled write already stopped it.
        lock(&self.pending).remove(&key);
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
    /// Forget a reservation whose job never started, so the same ID can be retried.
    fn release(&mut self, id: &str) {
        self.entries.remove(id);
        self.order.retain(|known| known != id);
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
    closing: bool,
    state: OrderedThreadState,
    history: VecDeque<HarnessEvent>,
    events: broadcast::Sender<HarnessEvent>,
    commands: Commands,
    jobs: mpsc::Sender<Job>,
    generation: String,
    last_started: Option<String>,
    codex_applied: Option<CodexSettings>,
    last_activity: Instant,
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
    codex_create: tokio::sync::Mutex<()>,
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
    reaping: AtomicBool,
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
    /// `None` is the desktop owner. A remote handle sees shared threads only.
    remote_scope: Option<RemoteScope>,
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
            remote_scope: None,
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
            codex_create: Default::default(),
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
            reaping: AtomicBool::new(false),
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
    /// A read-only remote view: shared threads only, and no mutations.
    pub fn remote_only(&self) -> Self {
        self.with_remote_scope(false, false)
    }

    /// A handle that acts for a paired device holding exactly these scopes.
    pub fn with_remote_scope(&self, write: bool, approvals: bool) -> Self {
        Self {
            inner: self.inner.clone(),
            remote_scope: Some(RemoteScope { write, approvals }),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote_scope.is_some()
    }

    fn require_write(&self) -> Result<()> {
        match self.remote_scope {
            Some(RemoteScope { write: false, .. }) => Err("permission_denied".into()),
            _ => Ok(()),
        }
    }

    fn require_approvals(&self) -> Result<()> {
        match self.remote_scope {
            Some(RemoteScope {
                approvals: false, ..
            }) => Err("permission_denied".into()),
            _ => Ok(()),
        }
    }

    fn lacks_approvals(&self) -> bool {
        self.remote_scope.is_some_and(|scope| !scope.approvals)
    }

    fn pin_remote_defaults(&self, settings: &mut ProviderSettings) {
        if !self.lacks_approvals() {
            return;
        }
        match settings {
            ProviderSettings::Claude(s) => {
                s.permission_mode.get_or_insert_with(|| "default".into());
            }
            ProviderSettings::Codex(s) => {
                s.approval_policy.get_or_insert_with(|| "on-request".into());
                s.sandbox_mode
                    .get_or_insert_with(|| "workspace-write".into());
            }
            ProviderSettings::Antigravity(s) => {
                // All three spellings omit --mode at launch. Plan is explicit.
                if matches!(s.mode.as_deref(), None | Some("" | "default")) {
                    s.mode = Some("plan".into());
                }
            }
        }
    }

    fn authorize_turn(&self, current: &ProviderSettings) -> Result<()> {
        if self.lacks_approvals() && unattended(current) {
            return Err("approval_scope_required".into());
        }
        Ok(())
    }

    /// A device without the approvals scope must not arrange for nobody to be asked:
    /// neither by requesting unattended settings, nor by loosening a thread's own.
    fn authorize_settings(
        &self,
        current: Option<&ProviderSettings>,
        requested: &ProviderSettings,
    ) -> Result<()> {
        if !self.lacks_approvals() {
            return Ok(());
        }
        if matches!(requested, ProviderSettings::Antigravity(_)) && unattended(requested) {
            return Err("approval_scope_required".into());
        }
        let allowed = match current {
            // Keeping or tightening what the thread already has is not an escalation.
            Some(current) => !loosens(current, requested),
            None => !unattended(requested),
        };
        if allowed {
            Ok(())
        } else {
            Err("approval_scope_required".into())
        }
    }

    fn visible(&self, thread: &ThreadRuntime) -> bool {
        !thread.closing && (!self.is_remote() || (thread.ready && thread.state.snapshot.thread.remote_shared))
    }

    /// Whether this handle may resume a native session. One that is open here as a
    /// thread the desktop did not share stays out of reach.
    pub fn may_resume(&self, provider: Provider, native: &str) -> bool {
        !self.threads().values().any(|t| {
            t.state.snapshot.thread.provider == provider
                && t.state.snapshot.thread.native_resume_id.as_deref() == Some(native)
                && !self.visible(t)
        })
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
        let (cx, cl, agy) = tokio::join!(
            self.inner.codex.probe(self),
            self.inner.claude.probe(),
            self.inner.antigravity.probe()
        );
        let caps = vec![cx, cl, agy];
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
        if self.is_remote() {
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
        self.threads()
            .get(id)
            .and_then(|r| r.state.snapshot.thread.native_resume_id.clone())
    }
    fn generation(&self, id: &str) -> Result<String> {
        self.threads()
            .get(id)
            .filter(|r| !r.closing)
            .map(|r| r.generation.clone())
            .ok_or_else(|| "thread_not_found".into())
    }
    fn replace_generation(&self, id: &str, previous: &str, p: &Pipe) -> bool {
        let mut threads = self.threads_mut();
        let Some(r) = threads.get_mut(id).filter(|r| !r.closing && r.generation == previous) else {
            return false;
        };
        r.generation = p.generation.clone();
        true
    }
    // A dedicated CLI may announce its native session after a close or replacement.
    fn bind(&self, id: &str, p: &Pipe, native: Option<String>) -> bool {
        let mut threads = self.threads_mut();
        let accepted = threads.get(id).is_some_and(|r| {
            !r.closing && r.generation == p.generation
                && !threads.iter().any(|(other_id, other)| {
                    let other = &other.state.snapshot.thread;
                    other_id != id
                        && other.provider == r.state.snapshot.thread.provider
                        && native.is_some()
                        && other.native_resume_id == native
                })
        });
        if !accepted {
            p.stop.send_replace(true);
            return false;
        }
        if native.is_some() {
            threads
                .get_mut(id)
                .unwrap()
                .state
                .snapshot
                .thread
                .native_resume_id = native;
        }
        true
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
            r.last_activity = Instant::now();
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
    fn insert(&self, thread: HarnessThreadSummary, generation: String) -> Result<()> {
        let mut threads = self.threads_mut();
        if threads.contains_key(&thread.thread_id)
            || threads.values().any(|r| {
                let open = &r.state.snapshot.thread;
                thread.native_resume_id.is_some()
                    && thread.provider == open.provider
                    && thread.native_resume_id == open.native_resume_id
            })
        {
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
                closing: false,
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
                last_started: None,
                codex_applied,
                last_activity: Instant::now(),
            },
        );
        drop(threads);
        self.start_reaper();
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
                let queued = r.jobs.try_send(Box::pin(async move {
                    let result = match manager.ensure_visible(&id) {
                        Ok(()) => job.await,
                        Err(e) => Err(e),
                    };
                    tx.send_replace(Some(result));
                }));
                if queued.is_err() {
                    // The job and its sender are gone. Keeping the ID would answer every
                    // retry with `dispatch_cancelled` and could never be evicted.
                    r.commands.release(cmd);
                    return Err("command_queue_full".into());
                }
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
        self.require_write()?;
        let mut settings = settings.unwrap_or_else(|| ProviderSettings::default_for(provider));
        self.pin_remote_defaults(&mut settings);
        if settings.provider() != provider {
            return Err("settings_provider_mismatch".into());
        }
        // The ID becomes a CLI argument. It must never parse as a flag.
        if resume_id.as_deref().is_some_and(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&settings)?;
        self.authorize_settings(None, &settings)?;
        let cwd = resolve_cwd(cwd, self.is_remote())?;
        if let Some(native) = &resume_id
            && !self.may_resume(provider, native)
        {
            return Err("thread_not_found".into());
        }
        let scope = self.remote_scope.map(|s| (s.write, s.approvals));
        let args = json!([
            scope,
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
        let create_guard = if provider == Provider::Codex {
            Some(self.inner.codex_create.lock().await)
        } else {
            None
        };
        if let ProviderSettings::Codex(s) = &settings {
            if resume
                .as_ref()
                .is_some_and(|id| self.threads().contains_key(id))
            {
                return Err("thread_already_open".into());
            }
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
            native_resume_id: native,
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
        self.insert(thread.clone(), generation)?;
        drop(create_guard);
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
                    .await
            }
            _ => {
                codex::restore(self, &id, &history);
                Ok(())
            }
        };
        if let Err(e) = launched {
            self.discard(&id).await;
            return Err(e);
        }
        self.threads_mut()
            .get_mut(&id)
            .filter(|r| !r.closing)
            .ok_or("thread_not_found")?
            .ready = true;
        drop(codex_guard);
        if let Some(prompt) = prompt
            && let Err(e) = self.send_turn(&id, &prompt, None, &uid()).await
        {
            // The caller gets no thread ID with this error and could never reach the thread.
            self.discard(&id).await;
            return Err(e);
        }
        self.summary(&id)
    }

    /// Remove a thread, withdraw its approvals and stop the process only it uses.
    async fn discard(&self, id: &str) {
        // Keep the native conversation reserved until its dedicated child has exited.
        let pipe = {
            let mut threads = self.threads_mut();
            let Some(thread) = threads.get_mut(id).filter(|r| !r.closing) else {
                return;
            };
            thread.closing = true;
            if thread.state.snapshot.thread.provider == Provider::Codex {
                None // The app-server is shared.
            } else {
                lock(&self.inner.children).get(&thread.generation).cloned()
            }
        };
        lock(&self.inner.approvals.pending).retain(|_, a| {
            if a.thread == id {
                a.cancelled.store(true, Ordering::Release);
            }
            a.thread != id
        });
        if let Some(pipe) = pipe {
            // A disconnected HTTP caller must not leave the conversation reserved.
            let m = self.clone();
            let id = id.to_owned();
            let _ = tokio::spawn(async move {
                pipe.close().await;
                m.threads_mut().remove(&id);
            }).await;
        } else {
            self.threads_mut().remove(id);
        }
    }

    /// Close a thread for good and release its CLI process, history and snapshot.
    /// A running turn is stopped first. Only the desktop owner may do this.
    pub async fn close_thread(&self, id: &str) -> Result<()> {
        if self.is_remote() {
            return Err("forbidden".into());
        }
        let thread = self.summary(id)?;
        if thread.provider == Provider::Codex
            && let Some(turn) = &thread.active_turn_id
            && let Ok(pipe) = self.pipe(id)
        {
            // Unanswered approvals would otherwise hold the turn open inside the app-server.
            let _ = codex::call(
                &pipe,
                "turn/interrupt",
                json!({"threadId":id,"turnId":turn}),
            )
            .await;
        }
        self.discard(id).await;
        Ok(())
    }

    fn start_reaper(&self) {
        if self.inner.reaping.swap(true, Ordering::AcqRel) {
            return;
        }
        let owner = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(REAP_INTERVAL).await;
                let Some(inner) = owner.upgrade() else { return };
                if inner.closed.load(Ordering::Acquire) {
                    return;
                }
                HarnessManager::local(inner).reap_idle(IDLE_TIMEOUT);
            }
        });
    }

    /// Stop the dedicated CLI process of every thread that has been quiet for `idle`.
    /// The thread, its transcript and its native session ID stay, so the next turn
    /// relaunches the CLI with `--resume`. Returns how many threads were queued.
    pub fn reap_idle(&self, idle: Duration) -> usize {
        let quiet = move |t: &ThreadRuntime| {
            let s = &t.state.snapshot;
            t.ready
                && s.thread.provider != Provider::Codex
                && s.thread.active_turn_id.is_none()
                && s.pending_approvals.is_empty()
                && t.last_activity.elapsed() >= idle
        };
        let children = lock(&self.inner.children).clone();
        let mut queued = 0;
        for (id, t) in self.threads().iter() {
            if !quiet(t) || !children.get(&t.generation).is_some_and(|p| p.alive()) {
                continue;
            }
            let (m, id) = (self.clone(), id.clone());
            // The thread's own queue orders this against a turn that is about to start.
            let job: Job = Box::pin(async move {
                let pipe = {
                    let threads = m.threads();
                    let Some(t) = threads.get(&id).filter(|t| quiet(t)) else {
                        return;
                    };
                    lock(&m.inner.children).get(&t.generation).cloned()
                };
                if let Some(pipe) = pipe {
                    pipe.close().await;
                }
            });
            queued += usize::from(t.jobs.try_send(job).is_ok());
        }
        queued
    }
    pub async fn send_turn(
        &self,
        id: &str,
        prompt: &str,
        settings: Option<ProviderSettings>,
        cmd: &str,
    ) -> Result<TurnDispatchReceipt> {
        self.require_write()?;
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
        let mut thread = self.summary(id)?;
        self.authorize_turn(&thread.settings)?;
        if thread.active_turn_id.is_some() {
            return Err("turn_active".into());
        }
        let requested = settings.is_some();
        let mut next = settings.unwrap_or_else(|| thread.settings.clone());
        self.pin_remote_defaults(&mut next);
        if requested || next != thread.settings {
            self.apply_settings(id, next).await?;
            thread = self.summary(id)?;
        }
        let cwd = thread.cwd.as_deref();
        if let ProviderSettings::Codex(settings) = &thread.settings {
            let _guard = self.inner.codex.lifecycle.read().await;
            let pipe = self.inner.codex.connection(self).await?;
            if !self.belongs(id, &pipe) {
                let previous = self.generation(id)?;
                let restored = codex::open(&pipe, cwd, Some(id), settings).await?;
                if restored["thread"]["id"] != id {
                    return Err("resume_id_mismatch".into());
                }
                if !self.replace_generation(id, &previous, &pipe) {
                    return Err("thread_not_found".into());
                }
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
                    ProviderSettings::Antigravity(s) => {
                        // A process that died before `init` left no conversation to resume.
                        self.inner
                            .antigravity
                            .launch(self, id, cwd, resume.as_deref(), s)
                            .await?
                    }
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
        self.require_write()?;
        let m = self.clone();
        let tid = id.to_owned();
        let turn = expected.to_owned();
        let input = prompt.to_owned();
        let args = json!(["steer", expected, prompt]);
        self.dispatch(id, cmd, args, async move {
            let thread = m.summary(&tid)?;
            m.authorize_turn(&thread.settings)?;
            if thread.provider != Provider::Codex {
                return Err("steer_unsupported".into());
            }
            if thread.active_turn_id.as_ref() != Some(&turn) {
                return Err("turn_mismatch".into());
            }
            if m.lacks_approvals() {
                // Settings edits during a turn only affect the next Codex turn.
                let threads = m.threads();
                let applied = threads.get(&tid).and_then(|t| t.codex_applied.as_ref())
                    .ok_or("approval_scope_required")?;
                if applied.approval_policy.is_none() || applied.sandbox_mode.is_none() {
                    return Err("approval_scope_required".into());
                }
                m.authorize_turn(&ProviderSettings::Codex(applied.clone()))?;
            }
            let pipe = m.pipe(&tid)?;
            let params = json!({"threadId":tid,"expectedTurnId":turn,"input":[{"type":"text","text":input}]});
            codex::call(&pipe, "turn/steer", params).await?;
            Ok(Receipt::Done)
        }).await.map(|_| ())
    }
    pub async fn interrupt_turn(&self, id: &str, turn: Option<&str>, cmd: &str) -> Result<()> {
        self.require_write()?;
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
            // Publish first: the reader may see the turn end before the request returns,
            // and it reports the turn as interrupted only while the thread is stopping.
            let mut previous = None;
            m.publish(&tid, Some(&active), |r| {
                let mut thread = r.state.snapshot.thread.clone();
                if thread.active_turn_id.as_ref() != Some(&active) {
                    return None;
                }
                previous = Some(std::mem::replace(
                    &mut thread.status,
                    ThreadRunStatus::Stopping,
                ));
                Some(Payload::ThreadUpdated { thread })
            });
            let stopped = match t.provider {
                Provider::Codex => codex::call(
                    &p,
                    "turn/interrupt",
                    json!({"threadId":tid,"turnId":active}),
                )
                .await
                .map(|_| ()),
                Provider::Claude => {
                    match claude::control(&p, json!({"subtype":"interrupt"})).await {
                        // A CLI that no longer answers is stopped the hard way.
                        Err(e) if e == "rpc_timeout" => {
                            p.close().await;
                            Ok(())
                        }
                        other => other.map(|_| ()),
                    }
                }
                // agy has no interrupt request. Ending the process ends the turn, and
                // the next turn resumes the conversation in a new one.
                Provider::Antigravity => {
                    p.close().await;
                    Ok(())
                }
            };
            if let Err(e) = stopped {
                m.publish(&tid, Some(&active), |r| {
                    let mut thread = r.state.snapshot.thread.clone();
                    if thread.active_turn_id.as_ref() != Some(&active)
                        || thread.status != ThreadRunStatus::Stopping
                    {
                        return None;
                    }
                    thread.status = previous?;
                    Some(Payload::ThreadUpdated { thread })
                });
                return Err(e);
            }
            Ok(Receipt::Done)
        })
        .await
        .map(|_| ())
    }
    async fn apply_settings(&self, id: &str, mut settings: ProviderSettings) -> Result<()> {
        let t = self.summary(id)?;
        let mut baseline = t.settings.clone();
        self.pin_remote_defaults(&mut baseline);
        self.pin_remote_defaults(&mut settings);
        validate_settings(&settings)?;
        self.authorize_settings(Some(&baseline), &settings)?;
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
                if t.active_turn_id.is_some() {
                    return Err("turn_active".into());
                }
                if let Ok(pipe) = self.pipe(id) {
                    pipe.close().await;
                }
            }
            _ => return Err("settings_provider_mismatch".into()),
        }
        self.modify_summary(id, |t| {
            // An unset model keeps running on the one the CLI reported.
            if let Some(model) = settings.model() {
                t.model = Some(model.into());
            }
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
        self.require_write()?;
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
        self.require_approvals()?;
        let args = json!(["resolve", self.is_remote(), id, resolution]).to_string();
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
        self.require_approvals()?;
        let (thread, decision) = {
            let threads = self.threads();
            let mut pending = lock(&self.inner.approvals.pending);
            let a = pending.get(id).ok_or(if self.is_remote() {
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
                    // A requested stop ends the process for agy and for a CLI that hung.
                    if r.state.snapshot.thread.status == ThreadRunStatus::Stopping {
                        return Some(Payload::TurnCompleted {
                            turn_id: turn.clone(),
                            status: "interrupted".into(),
                            error: None,
                        });
                    }
                    let error = match p.stderr_tail() {
                        Some(tail) => format!("transport_closed: {tail}"),
                        None => "transport_closed".into(),
                    };
                    Some(Payload::TurnCompleted {
                        turn_id: turn.clone(),
                        status: "failed".into(),
                        error: Some(error),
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
                            HarnessManager::local(inner).publish_event(&thread,None,Payload::ApprovalResolved{approval_id:id,decision:TIMEOUT_DECISION.into()});
                            // Nobody declined. The provider reply says so and ends the turn.
                            Some(Ok(ApprovalResolution{decision:TIMEOUT_DECISION.into(),answers:None,updated_input:None,revision:None}))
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
