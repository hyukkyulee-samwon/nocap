//! Local runtime for the three official CLI transports and native API agent mode.
mod antigravity;
pub(crate) mod api_agent;
#[allow(unused_imports)]
pub use api_agent::{NativeApiError, NativeApiModelRequest, NativeApiModelResponse, NativeApiRunner, NativeApiStreamChunk, NativeApiToolCall};
mod claude;
mod codex;
pub mod commands;
mod receipts;
#[path = "../mobile_alerts.rs"]
pub mod mobile_alerts;
pub mod worktree;
#[allow(unused_imports)]
pub use worktree::{ManagedWorktreeInfo, WorktreeMergeOutcome};
pub mod ws;

use antigravity::AntigravityManager;
use axum::extract::ws::Utf8Bytes;
use chat_protocol::*;
use chrono::Utc;
use claude::ClaudeManager;
use codex::CodexSupervisor;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write as _,
    future::Future,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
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
// Cold CLI starts can take several seconds while other agents are running.
const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 2048;
const IDLE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// The limit for a CLI that has started work which goes on after its turn.
const BACKGROUND_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long the output of a CLI that has exited may stay open, e.g. held by a process it left behind.
const EXIT_GRACE: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(2) };
const GRACEFUL_CLOSE_TIMEOUT: Duration = if cfg!(test) { Duration::from_millis(250) } else { Duration::from_secs(2) };
const REAP_INTERVAL: Duration = Duration::from_secs(60);
/// How long a CLI process that is about to be replaced is left alone after its last output.
const TRANSCRIPT_GRACE: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(1) };
const TIMEOUT_DECISION: &str = "timeout";
const REMOTE_WORKSPACE: &str = "nocap-workspace";
pub(crate) const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(20);
const PREAMBLE_BYTES: usize = 48 * 1024;
const PREAMBLE_TURNS: usize = 40;
const PREAMBLE_TURN_CHARS: usize = 4000;
const CLI_SWITCH: &str = "cli_switch";
const CONTINUE_PROMPT: &str = "이전 대화에 이어서 계속 진행해 주세요.";
const LONG_TURN: Duration = Duration::from_secs(20);
const NOTIFY_APPROVAL_MIN: Duration = Duration::from_secs(10);
const ATTACHMENT_DIR: &str = "nocap-attachments";
const ATTACHED: &str = "[Attached ";
const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 8;
const PERSIST_VERSION: u32 = 1;
const PERSIST_MAX_THREADS: usize = 64;
const PERSIST_MAX_ITEMS: usize = 200;
const PERSIST_MAX_TEXT_BYTES: usize = 64 * 1024;
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);

type Result<T> = std::result::Result<T, String>;
type Payload = HarnessEventPayload;

pub(super) fn allow_login_shell_env_key(key: &str) -> bool {
    let valid = !key.is_empty()
        && key.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return false;
    }
    if key.starts_with("DYLD_")
        || key.starts_with("LD_")
        || key.starts_with("NOCAP_")
        || key.starts_with("CODEX_SANDBOX")
    {
        return false;
    }
    !matches!(
        key,
        "_"
            | "PWD"
            | "OLDPWD"
            | "SHLVL"
            | "TERM"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            | "TERM_SESSION_ID"
            | "ITERM_SESSION_ID"
            | "ITERM_PROFILE"
            | "TMUX"
            | "TMUX_PANE"
            | "STY"
            | "WINDOWID"
            | "COLORTERM"
            | "LC_TERMINAL"
            | "LC_TERMINAL_VERSION"
            | "TMPDIR"
            | "LANG"
            | "LC_ALL"
            | "SECURITYSESSIONID"
            | "XPC_FLAGS"
            | "XPC_SERVICE_NAME"
            | "__CFBundleIdentifier"
            | "__CF_USER_TEXT_ENCODING"
            | "COMMAND_MODE"
            | "Apple_PubSub_Socket_Render"
            | "CLAUDECODE"
            | "CLAUDE_CODE_ENTRYPOINT"
            | "CLAUDE_CODE_SSE_PORT"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "CLAUDE_CODE_USE_BEDROCK"
            | "CLAUDE_CODE_USE_VERTEX"
            | "CLAUDE_CODE_USE_FOUNDRY"
    )
}

pub(crate) fn login_shell_env() -> &'static HashMap<String, String> {
    static EMPTY: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(HashMap::new);
    #[cfg(all(unix, not(test)))]
    {
        static ENV: OnceLock<HashMap<String, String>> = OnceLock::new();
        static RETRY_AFTER: Mutex<Option<Instant>> = Mutex::new(None);
        if let Some(env) = ENV.get() { return env; }
        let mut retry = RETRY_AFTER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(env) = ENV.get() { return env; }
        if retry.is_some_and(|at| Instant::now() < at) { return &EMPTY; }
        let (send, recv) = std::sync::mpsc::channel::<()>();
        let _ = std::thread::Builder::new().spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async {
                const MARKER: &[u8] = b"\0__NOCAP_ENV__\0";
                let script = "builtin printf '\\0__NOCAP_ENV__\\0'; exec /usr/bin/env -0";
                let Ok(child) = Command::new("/bin/zsh")
                    .args(["-lic", script])
                    .stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped())
                    .kill_on_drop(true).spawn() else { return };
                // A slow shell goes on after the wait below, so that the next caller has its answer.
                if let Ok(Ok(out)) = timeout(Duration::from_secs(20), child.wait_with_output()).await
                    && out.status.success()
                    && let Some(pos) = out.stdout.windows(MARKER.len()).rposition(|w| w == MARKER)
                {
                    let tail = &out.stdout[pos + MARKER.len()..];
                    let env: HashMap<_, _> = tail.split(|&b| b == 0)
                        .filter_map(|p| std::str::from_utf8(p).ok()?.split_once('='))
                        .filter(|(k, v)| !v.is_empty() && allow_login_shell_env_key(k))
                        .map(|(k, v)| (k.to_owned(), v.to_owned()))
                        .collect();
                    if !env.is_empty() { let _ = ENV.set(env); }
                    let _ = send.send(());
                }
            });
        });
        let _ = recv.recv_timeout(Duration::from_millis(1500));
        if let Some(env) = ENV.get() { return env; }
        *retry = Some(Instant::now() + Duration::from_secs(60));
    }
    &EMPTY
}

pub(crate) fn cli_dirs() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let push_unique = |list: &mut Vec<PathBuf>, dir: PathBuf| {
        if dir.is_absolute() && !list.contains(&dir) {
            list.push(dir);
        }
    };
    if let Some(path) = login_shell_env().get("PATH") {
        for dir in std::env::split_paths(path) {
            push_unique(&mut paths, dir);
        }
    }
    if let Some(home) = dirs::home_dir() {
        for d in [".local/bin", ".bun/bin", ".npm-global/bin", ".cargo/bin"] {
            push_unique(&mut paths, home.join(d));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            push_unique(&mut paths, dir);
        }
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        push_unique(&mut paths, PathBuf::from(d));
    }
    paths
}

fn cli_binary(bin: &Path) -> Option<PathBuf> {
    let exec = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if bin.components().count() > 1 {
        return exec(bin).then(|| bin.to_owned());
    }
    cli_dirs().into_iter().map(|d| d.join(bin)).find(|p| exec(p))
}

/// Identifies the on-disk CLI a process was launched from, so an update can be noticed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryFingerprint {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    len: u64,
}
fn binary_fingerprint(bin: &Path) -> Option<BinaryFingerprint> {
    let resolved = cli_binary(bin)?;
    let path = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let meta = std::fs::metadata(&path).ok()?;
    Some(BinaryFingerprint { modified: meta.modified().ok(), len: meta.len(), path })
}

fn cli_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    let login_env = login_shell_env();
    for (k, v) in login_env {
        if k != "PATH" && std::env::var_os(k).is_none() {
            cmd.env(k, v);
        }
    }
    static JOINED_PATH: OnceLock<std::ffi::OsString> = OnceLock::new();
    if let Some(path) = JOINED_PATH.get() {
        cmd.env("PATH", path);
    } else if let Ok(path) = std::env::join_paths(cli_dirs()) {
        cmd.env("PATH", &path);
        if !login_env.is_empty() { let _ = JOINED_PATH.set(path); }
    }
    cmd.env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    cmd
}

/// Bridge to the embedding binary's session archive and notification queue (with stand-ins for standalone tests).
mod host {
    use chat_protocol::Provider;

    pub(super) struct PriorSession {
        pub title: String,
        pub cwd: Option<String>,
        pub messages: Vec<(bool, String, Option<String>)>,
        pub updated_at: Option<String>,
        pub message_count: Option<u32>,
    }

    pub(super) struct NativeSessionStamp {
        pub updated_at: chrono::DateTime<chrono::Utc>,
        pub message_count: u32,
        pub active: bool,
    }

    #[allow(dead_code)]
    mod sessions {
        pub struct Summary {
            pub title: String,
            pub cwd: Option<String>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
            pub message_count: usize,
            pub status: String,
            pub turn_completed: bool,
        }
        pub struct Message { pub role: String, pub text: String, pub timestamp: Option<String> }
        pub struct Detail { pub summary: Summary, pub messages: Vec<Message> }
        pub fn get_session_for_continuation(_: chat_protocol::Provider, _: &str) -> Option<Detail> { None }
        pub fn get_session_summary(_: chat_protocol::Provider, _: &str) -> Option<Summary> { None }
    }
    #[allow(dead_code)]
    mod notifier {
        pub fn enqueue_notification(_: &str, _: &str, _: &str) {}
    }
    #[allow(dead_code)]
    mod chat_api {
        pub mod desktop_harness {
            pub fn attachment_display_name(_: &str) -> Option<String> { None }
        }
    }

    pub(super) fn attachment_display_name(id: &str) -> Option<String> {
        #[allow(unused_imports)]
        use crate::*;
        chat_api::desktop_harness::attachment_display_name(id)
    }

    pub(super) fn rollout_stem(dir: &std::path::Path, id: &str, depth: usize) -> Option<String> {
        std::fs::read_dir(dir).ok()?.flatten().filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            if kind.is_dir() && depth > 1 {
                return rollout_stem(&path, id, depth - 1);
            }
            if !kind.is_file() { return None; }
            let name = path.file_name()?.to_str()?;
            let stem = name.strip_suffix(".jsonl").or_else(|| name.strip_suffix(".jsonl.zst"))?;
            (super::codex_thread_id(stem) == id).then(|| stem.to_owned())
        }).max()
    }

    fn codex_session_roots() -> Vec<std::path::PathBuf> {
        let mut roots = Vec::new();
        let mut push_home = |raw: &std::path::Path| {
            let dir = raw.join("sessions");
            if !roots.contains(&dir) {
                roots.push(dir);
            }
        };
        if !cfg!(test) {
            if let Some(val) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
                push_home(std::path::Path::new(&val));
            } else if let Some(val) = super::login_shell_env().get("CODEX_HOME").filter(|v| !v.trim().is_empty()) {
                push_home(std::path::Path::new(val));
            }
        }
        if let Some(home) = dirs::home_dir() {
            push_home(&home.join(".codex"));
        }
        roots
    }

    pub(super) fn session(provider: Provider, id: &str) -> Option<PriorSession> {
        #[allow(unused_imports)]
        use crate::*;
        let kind = serde_json::from_value(serde_json::Value::from(provider.as_str())).ok()?;
        let detail = sessions::get_session_for_continuation(kind, id).or_else(|| {
            if provider != Provider::Codex { return None; }
            let native = super::codex_thread_id(id);
            if native != id { return sessions::get_session_for_continuation(kind, native); }
            uuid::Uuid::parse_str(id).ok()?;
            let stem = codex_session_roots().into_iter().find_map(|dir| rollout_stem(&dir, id, 4))?;
            sessions::get_session_for_continuation(kind, &stem)
        })?;
        Some(PriorSession {
            title: detail.summary.title,
            cwd: detail.summary.cwd,
            messages: detail.messages.into_iter().map(|m| (m.role == "user", m.text, m.timestamp)).collect(),
            updated_at: Some(detail.summary.updated_at.to_rfc3339()),
            message_count: u32::try_from(detail.summary.message_count).ok(),
        })
    }

    pub(super) fn session_stamp(provider: Provider, id: &str) -> Option<NativeSessionStamp> {
        #[allow(unused_imports)]
        use crate::*;
        let kind = serde_json::from_value(serde_json::Value::from(provider.as_str())).ok()?;
        let summary = sessions::get_session_summary(kind, id).or_else(|| {
            if provider != Provider::Codex { return None; }
            let native = super::codex_thread_id(id);
            if native != id { return sessions::get_session_summary(kind, native); }
            uuid::Uuid::parse_str(id).ok()?;
            let stem = codex_session_roots().into_iter().find_map(|dir| rollout_stem(&dir, id, 4))?;
            sessions::get_session_summary(kind, &stem)
        })?;
        Some(NativeSessionStamp {
            updated_at: summary.updated_at,
            message_count: u32::try_from(summary.message_count).unwrap_or(u32::MAX),
            active: summary.status == "active" && !summary.turn_completed,
        })
    }

    pub(super) fn notify(title: &str, body: &str, action: &str) {
        #[allow(unused_imports)]
        use crate::*;
        notifier::enqueue_notification(title, body, action);
    }
}

#[cfg(test)]
pub(crate) fn archive_texts_for_test(id: &str) -> Option<Vec<String>> {
    Some(host::session(Provider::Codex, id)?.messages.into_iter().map(|(_, text, _)| text).collect())
}

fn worktree_repo(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let end = ["/.claude/worktrees/", "/.nocap-worktrees/"].iter().filter_map(|m| text.find(m)).min()?;
    (!text[..end].is_empty()).then(|| PathBuf::from(&text[..end]))
}

fn remote_workspace(home: &Path) -> Result<PathBuf> {
    let dir = home.join(REMOTE_WORKSPACE);
    std::fs::create_dir_all(&dir).map_err(|_| "cwd_not_found")?;
    Ok(dir)
}

#[cfg(test)]
#[allow(dead_code)]
pub fn resolve_cwd(cwd: Option<String>, remote: bool) -> Result<Option<String>> {
    locate_cwd(cwd, remote, false, dirs::home_dir().as_deref()).map(|(cwd, _)| cwd)
}

/// Whether `path` is in `~/Library`, where apps keep their data, logins and caches. The cloud drives macOS mounts there
/// (iCloud, Dropbox, Google Drive, OneDrive) hold ordinary folders, so those do not count. `path` must be canonical.
pub(super) fn in_app_data(path: &Path, home: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| p.metadata().ok().map(|m| (m.dev(), m.ino()));
    let library = id(&home.join("Library"));
    let Some(top) = path.ancestors().find(|p| library.is_some() && id(p) == library) else { return false };
    let mut inside = path.strip_prefix(top).unwrap_or(path).iter();
    let cloud = inside.next().is_some_and(|dir| dir == "Mobile Documents" || dir == "CloudStorage") && inside.next().is_some();
    !cloud
}

fn locate_cwd(cwd: Option<String>, remote: bool, resuming: bool, home: Option<&Path>) -> Result<(Option<String>, bool)> {
    let user_home = home;
    let home = || home.ok_or("cwd_not_found");
    let mut moved = false;
    let path = match cwd.filter(|s| !s.trim().is_empty()) {
        None if remote => remote_workspace(home()?)?,
        None if std::env::current_dir().is_ok_and(|c| {
            c.ancestors().any(|d| d.ends_with("Contents") && d.parent().and_then(Path::extension).is_some_and(|e| e == "app"))
        }) => return Ok((Some(home()?.to_string_lossy().into_owned()), false)),
        None => return Ok((None, false)),
        Some(cwd) => {
            let path = match Path::new(&cwd).strip_prefix("~") {
                Ok(rest) => home()?.join(rest),
                Err(_) => PathBuf::from(&cwd),
            };
            if path.is_dir() {
                path
            } else if !resuming {
                return Err("cwd_not_found".into());
            } else {
                moved = true;
                match worktree_repo(&path).filter(|r| r.is_dir()) {
                    Some(repo) => repo,
                    None if remote => remote_workspace(home()?)?,
                    None => home()?.to_owned(),
                }
            }
        }
    };
    if remote {
        let path = path.canonicalize().map_err(|_| "cwd_not_found")?;
        let home = home()?.canonicalize().map_err(|_| "cwd_not_found")?;
        let relative = path.strip_prefix(&home).map_err(|_| "remote_cwd_not_allowed")?;
        let mut parts = relative.iter().peekable();
        let first = parts.next().ok_or("remote_cwd_not_allowed")?.as_encoded_bytes();
        if first.starts_with(b".") || first.eq_ignore_ascii_case(b"Library") {
            return Err("remote_cwd_not_allowed".into());
        }
        while let Some(part) = parts.next() {
            if part == ".nocap-worktrees" || (part == ".claude" && parts.next_if(|n| *n == "worktrees").is_some()) {
                continue;
            }
            if part.as_encoded_bytes().starts_with(b".") {
                return Err("remote_cwd_not_allowed".into());
            }
        }
        return path.into_os_string().into_string().map(|p| (Some(p), moved)).map_err(|_| "remote_cwd_not_allowed".into());
    }
    if user_home.is_some_and(|home| path.canonicalize().is_ok_and(|p| in_app_data(&p, home))) {
        return Err("remote_cwd_not_allowed".into());
    }
    let path = std::path::absolute(path).map_err(|_| "cwd_not_found")?;
    Ok((Some(path.to_string_lossy().into_owned()), moved))
}

async fn isolated_cwd(cwd: Option<String>, prompt: Option<String>) -> Result<(String, String)> {
    let cwd = cwd.ok_or("not_a_git_repo")?;
    let info = tokio::task::spawn_blocking(move || worktree::create_worktree(&cwd, prompt.as_deref()))
        .await
        .map_err(|_| "worktree_create_failed")??;
    let root = info.worktree_root.unwrap_or_else(|| info.path.clone());
    Ok((info.path, root))
}

fn codex_thread_id(id: &str) -> &str {
    let stem = id.rsplit_once('_').filter(|(_, segment)| segment.len() == 36 && Uuid::parse_str(segment).is_ok())
        .map_or(id, |(stem, _)| stem);
    stem.len()
        .checked_sub(36)
        .filter(|_| id.starts_with("rollout-"))
        .and_then(|at| stem.get(at..))
        .filter(|tail| Uuid::parse_str(tail).is_ok())
        .unwrap_or(id)
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.into(),
    }
}

fn fork_title(title: &str) -> String {
    const PREFIX: &str = "[브랜치]";
    let mut base = title.trim();
    while let Some(rest) = base.strip_prefix(PREFIX) { base = rest.trim_start(); }
    let base = base.lines().next().unwrap_or_default().trim_end();
    if base.is_empty() { return PREFIX.into(); }
    // Codex reports at most 80 characters in thread/name/updated.
    format!("{PREFIX} {base}").chars().take(80).collect()
}

#[optimize(speed)]
fn compact_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(4096));
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let mut count = 1usize;
        while chars.next_if_eq(&c).is_some() {
            count += 1;
        }
        if count >= 1024 {
            let _ = write!(out, "[{c:?} × {count}]");
        } else {
            out.extend(std::iter::repeat_n(c, count));
        }
    }
    out
}

fn snapshot_messages(snapshot: &ThreadSnapshot) -> impl DoubleEndedIterator<Item = (bool, &str)> { messages_in(&snapshot.items) }

/// Local commands, their replies and subagent messages stay out of copied conversations.
pub(crate) fn message_items(items: &[ChatItem]) -> impl DoubleEndedIterator<Item = &ChatItem> {
    items.iter()
        .filter(|i| i.kind == ChatItemKind::Message && i.parent_tool_use_id.is_none())
        .filter(|i| !i.id.starts_with("local:") && !i.text.trim().is_empty())
        .filter(|i| i.role == ChatRole::User || (i.role == ChatRole::Assistant && i.metadata["agent_id"].is_null() && i.metadata["message"]["model"] != "<synthetic>"))
}

fn messages_in(items: &[ChatItem]) -> impl DoubleEndedIterator<Item = (bool, &str)> {
    message_items(items).map(|i| (i.role == ChatRole::User, i.text.as_str()))
}

fn prior_from_snapshot(snapshot: &ThreadSnapshot) -> host::PriorSession {
    let prior = |i: &ChatItem| (i.role == ChatRole::User, clip(&i.text, PREAMBLE_TURN_CHARS), Some(i.timestamp.clone()));
    let mut earlier = message_items(&snapshot.items);
    let mut messages: Vec<_> = earlier.by_ref().rev().take(PREAMBLE_TURNS).map(prior).collect();
    // Keep both requests even after a long run of assistant messages.
    if let Some(first) = earlier.find(|i| i.role == ChatRole::User) {
        if !messages.iter().any(|m| m.0) && let Some(last) = earlier.rfind(|i| i.role == ChatRole::User) {
            messages.push(prior(last));
        }
        messages.push(prior(first));
    }
    messages.reverse();
    host::PriorSession {
        title: snapshot.thread.title.clone(),
        cwd: snapshot.thread.cwd.clone(),
        messages,
        updated_at: None,
        message_count: None,
    }
}

/// The turns worth handing over, oldest first, with their place in `messages`. The last request, the last answer and
/// the first request go in before anything else, then the rest from the newest back for as long as there is room.
fn pick_turns(messages: &[(bool, &str)]) -> Vec<(usize, String)> {
    let last = |user: bool| messages.iter().rposition(|(u, _)| *u == user);
    let first_request = messages.iter().position(|(u, _)| *u);
    let foremost: Vec<usize> = [last(true), last(false), first_request].into_iter().flatten().collect();
    let mut budget = PREAMBLE_BYTES;
    let mut picked: Vec<(usize, String)> = Vec::new();
    for at in foremost.iter().copied().chain((0..messages.len()).rev().filter(|at| !foremost.contains(at))) {
        if picked.len() == PREAMBLE_TURNS { break; }
        let (user, text) = messages[at];
        let text = clip(text, PREAMBLE_TURN_CHARS);
        if text.is_empty() || picked.iter().any(|(n, _)| *n == at) { continue; }
        let turn = format!("[{}]\n{text}", if user { "User" } else { "Assistant" });
        if turn.len() > budget { break; }
        budget -= turn.len();
        picked.push((at, compact_runs(&turn)));
    }
    picked.sort_by_key(|(at, _)| *at);
    picked
}

fn earlier_turns(intro: &str, title: &str, cwd: Option<&str>, messages: &[(bool, &str)]) -> String {
    let mut out = format!("{intro}\nTitle: {}\n", clip(title, 120));
    if let Some(cwd) = cwd.filter(|c| !c.trim().is_empty()) {
        let _ = writeln!(out, "Folder: {}", clip(cwd, 240));
    }
    out.push_str("\n--- earlier conversation ---\n");
    let mut next = 0;
    for (n, (at, turn)) in pick_turns(messages).into_iter().enumerate() {
        if n > 0 { out.push_str("\n\n"); }
        if at > next { let _ = write!(out, "[{} earlier messages left out]\n\n", at - next); }
        out.push_str(&turn);
        next = at + 1;
    }
    out.push_str("\n--- end of earlier conversation ---\n\n");
    out
}

/// What the CLI now in charge of `snapshot` has to be told before its next turn: everything after `seen`, the last chat
/// item it knows of, or the whole chat if it is new here. `None` when it missed nothing.
fn handover(snapshot: &ThreadSnapshot, seen: Option<&str>) -> Option<String> {
    // Only the oldest items are ever dropped from a saved chat, so all that is left came after a missing one.
    let from = seen.and_then(|id| snapshot.items.iter().rposition(|i| i.id == id)).map_or(0, |at| at + 1);
    let messages: Vec<_> = messages_in(&snapshot.items[from..]).collect();
    if messages.is_empty() { return None; }
    let intro = if seen.is_some() {
        "Another assistant carried this chat on since your last turn. What you missed follows as background, not as new requests. The folder already holds whatever was done."
    } else {
        "You are taking over this chat from another assistant. Its earlier turns follow as background, not as new requests. The folder already holds whatever was done."
    };
    Some(earlier_turns(intro, &snapshot.thread.title, snapshot.thread.cwd.as_deref(), &messages))
}

fn continuation_preamble(provider: Provider, prior: &host::PriorSession) -> String {
    let messages: Vec<_> = prior.messages.iter().map(|(user, text, _)| (*user, text.as_str())).collect();
    let intro = format!(
        "This chat continues an earlier {} conversation. Its recent turns follow as context. Do not answer them again.",
        provider.display_name()
    );
    earlier_turns(&intro, &prior.title, prior.cwd.as_deref(), &messages)
}

fn continuation_from_snapshot(snapshot: &ThreadSnapshot) -> Option<String> {
    let prior = prior_from_snapshot(snapshot);
    (!prior.messages.is_empty()).then(|| continuation_preamble(snapshot.thread.provider, &prior))
}

const DIVERGENCE_GRACE_SECS: i64 = 15;

#[derive(Debug, Clone)]
pub struct ObservedNativeSession {
    pub provider: Provider,
    pub id: String,
    pub resume_id: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub message_count: u32,
    pub active: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DetachSessionResp {
    pub thread: HarnessThreadSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_provider: Option<Provider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_session_id: Option<String>,
}

fn parse_rfc3339_utc(raw: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
    raw.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|t| t.to_utc())
}

fn is_externally_diverged(
    baseline_at: Option<&str>,
    baseline_msg_count: Option<u32>,
    disk_updated_at: chrono::DateTime<chrono::Utc>,
    disk_msg_count: u32,
    disk_active: bool,
    different_provider: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let baseline_ts = parse_rfc3339_utc(baseline_at);
    if disk_active {
        return different_provider
            || baseline_ts.is_none_or(|b| (disk_updated_at - b).num_seconds() > 3 || (now - b).num_seconds() > 10);
    }
    if baseline_msg_count.is_some_and(|c| disk_msg_count > c) {
        return true;
    }
    if baseline_ts.is_some_and(|b| (disk_updated_at - b).num_seconds() > DIVERGENCE_GRACE_SECS) {
        return true;
    }
    false
}

fn fallback_item_timestamp(items: &[ChatItem], seen_item_id: Option<&str>) -> Option<String> {
    if let Some(sid) = seen_item_id {
        if let Some(it) = items.iter().find(|i| i.id == sid)
            && parse_rfc3339_utc(Some(&it.timestamp)).is_some()
        {
            return Some(it.timestamp.clone());
        }
        return None;
    }
    items.iter().rev()
        .find(|i| !i.id.starts_with("local:") && parse_rfc3339_utc(Some(&i.timestamp)).is_some())
        .map(|i| i.timestamp.clone())
}

fn fallback_cli_session_timestamp(items: &[ChatItem], provider: Provider, seen_item_id: Option<&str>) -> Option<String> {
    if let Some(ts) = seen_item_id.and_then(|sid| fallback_item_timestamp(items, Some(sid))) {
        return Some(ts);
    }
    items.iter().rev()
        .find(|i| i.title.as_deref() == Some(CLI_SWITCH) && i.metadata["from"].as_str() == Some(provider.as_str()) && parse_rfc3339_utc(Some(&i.timestamp)).is_some())
        .map(|i| i.timestamp.clone())
        .or_else(|| items.iter().find(|i| !i.id.starts_with("local:") && parse_rfc3339_utc(Some(&i.timestamp)).is_some()).map(|i| i.timestamp.clone()))
}

fn backfill_divergence_baselines(snap: &mut ThreadSnapshot) {
    let items = &snap.items;
    for c in &mut snap.thread.cli_sessions {
        if !c.detached && c.native_resume_id.is_some() && c.last_seen_at.is_none() {
            c.last_seen_at = fallback_cli_session_timestamp(items, c.provider, c.seen_item_id.as_deref());
        }
    }
    if snap.thread.native_resume_id.is_some()
        && !snap.thread.detached_from_native
        && snap.thread.native_synced_at.is_none()
        && !api_agent::enabled(&snap.thread.settings)
    {
        snap.thread.native_synced_at = fallback_item_timestamp(items, None)
            .or_else(|| parse_rfc3339_utc(Some(&snap.thread.updated_at)).map(|_| snap.thread.updated_at.clone()));
    }
}

/// Whether `native` is a session of this chat, be it the one in use or one a CLI left here before another took over.
fn owns_session(thread: &HarnessThreadSummary, provider: Provider, native: &str) -> bool {
    (thread.provider == provider && thread.native_resume_id.as_deref() == Some(native))
        || thread.cli_sessions.iter().any(|s| !s.detached && s.provider == provider && s.native_resume_id.as_deref() == Some(native))
}

fn completion_title(provider: Provider) -> String { format!("✅ {} 응답 완료", provider.display_name()) }

#[allow(dead_code)]
pub fn is_completion_notice(title: &str) -> bool {
    [Provider::Claude, Provider::Codex, Provider::Antigravity].into_iter().any(|p| title == completion_title(p))
}

fn approval_summary(a: &ApprovalRequest) -> String {
    let cmd = a.command.as_deref().or_else(|| a.tool_input.as_ref().and_then(|i| i["command"].as_str()));
    if let Some(cmd) = cmd {
        let mut words = cmd.split_whitespace();
        let prog = words.next().unwrap_or_default();
        let prog = prog.rsplit('/').next().unwrap_or(prog);
        if !prog.is_empty() && prog.len() <= 24 && prog.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
            return match words.next().filter(|s| matches!((prog, *s),
                ("git", "status" | "diff" | "commit" | "push" | "pull" | "checkout" | "branch" | "log")
                | ("cargo", "test" | "build" | "check" | "clippy")
                | ("npm" | "bun" | "pnpm", "run" | "test" | "build" | "install")
                | ("docker", "ps" | "build" | "compose")
            )) {
                Some(sub) => format!("{prog} {sub}"),
                None => prog.into(),
            };
        }
    }
    match a.kind {
        ApprovalKind::CommandExecution => "명령 실행".into(),
        ApprovalKind::FileChange => "파일 변경".into(),
        ApprovalKind::Permissions => "권한 요청".into(),
        ApprovalKind::UserInput => "질문에 답변 필요".into(),
        ApprovalKind::McpElicitation => "MCP 입력 요청".into(),
        ApprovalKind::ToolUse => clip(a.tool_name.as_deref().unwrap_or(&a.title), 40),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteScope {
    pub write: bool,
    pub approvals: bool,
}

pub fn valid_resume_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
}

/// Every reasoning level a provider is known to use, weakest first.
const EFFORT_ORDER: [&str; 8] = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"];

/// The level to use when `wanted` was chosen, perhaps for another model: itself if offered, else the strongest offered
/// one below it, else the weakest one above. `None` if nothing is offered. A level nocap cannot rank is left as it is.
fn clamp_effort<'a>(offered: impl Iterator<Item = &'a str> + Clone, wanted: &'a str) -> Option<&'a str> {
    let rank = |level: &str| EFFORT_ORDER.iter().position(|k| *k == level);
    offered.clone().next()?;
    let Some(limit) = rank(wanted) else { return Some(wanted) };
    let ranked = offered.filter_map(|level| Some((rank(level)?, level)));
    ranked.clone().filter(|(at, _)| *at <= limit).max().or_else(|| ranked.min()).map(|(_, level)| level)
}

/// [`clamp_effort`] against what `catalog` advertises for `model` (its default model if `None`). The saved setting is
/// never changed, only what is sent. `None` means the model takes no effort. A model the catalog does not list, or a
/// catalog from a CLI too old to advertise efforts at all, settles nothing, so `wanted` is sent as chosen.
fn resolve_effort(catalog: &[ModelOption], model: Option<&str>, wanted: Option<&str>) -> Option<String> {
    let wanted = wanted?;
    let find = |id: &str| catalog.iter().find(|m| m.id == id);
    let known = match model {
        Some(id) => find(id).or_else(|| find(id.split_once('[')?.0)), // `claude-fable-5-2[1m]`
        None => catalog.iter().find(|m| m.is_default),
    };
    match known.filter(|_| catalog.iter().any(|m| !m.supported_efforts.is_empty())) {
        Some(m) => clamp_effort(m.supported_efforts.iter().map(String::as_str), wanted).map(str::to_owned),
        None => Some(wanted.to_owned()),
    }
}

fn valid_cli_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.starts_with('-') && value.chars().all(|c| c.is_ascii_graphic())
}

fn validate_settings(settings: &ProviderSettings) -> Result<()> {
    if settings.api_credit_account_id().is_some_and(|id| !valid_resume_id(id)) {
        return Err("invalid_settings".into());
    }
    let (values, tools): (Vec<&Option<String>>, &[String]) = match settings {
        ProviderSettings::Claude(s) => (
            vec![&s.model, &s.effort, &s.permission_mode, &s.api_credit_account_id],
            &s.allowed_tools,
        ),
        ProviderSettings::Antigravity(s) => {
            let bad_effort = s.effort.as_deref().is_some_and(|e| !antigravity::EFFORTS.contains(&e));
            let bad_mode = s.mode.as_deref().is_some_and(|m| {
                let native = s.api_credit_account_id.is_some() && matches!(m, "ask" | "bypass-permissions");
                !m.is_empty() && !antigravity::MODES.contains(&m) && !native
            });
            if bad_effort || bad_mode {
                return Err("invalid_settings".into());
            }
            (vec![&s.model], &[])
        }
        ProviderSettings::Codex(s) => {
            if s.api_credit_account_id.is_some() {
                codex::sandbox(s)?;
                if !matches!(s.approval_policy.as_deref(), None | Some("default" | "never" | "on-request" | "untrusted" | "on-failure")) {
                    return Err("invalid_settings".into());
                }
            }
            return Ok(());
        }
    };
    let tool = |t: &String| !t.trim().is_empty() && t.len() <= 256 && !t.starts_with('-') && !t.chars().any(char::is_control);
    if values.into_iter().flatten().all(|v| valid_cli_value(v)) && tools.iter().all(tool) {
        Ok(())
    } else {
        Err("invalid_settings".into())
    }
}

fn unattended(settings: &ProviderSettings) -> bool {
    match settings {
        ProviderSettings::Claude(s) => {
            !matches!(s.permission_mode.as_deref(), None | Some("default" | "plan")) || !s.allowed_tools.is_empty()
        }
        ProviderSettings::Codex(s) => {
            !matches!(s.approval_policy.as_deref(), None | Some("untrusted" | "on-request" | "on-failure"))
                || !matches!(s.sandbox_mode.as_deref(), None | Some("read-only" | "workspace-write"))
        }
        ProviderSettings::Antigravity(s) => {
            matches!(s.mode.as_deref(), Some("auto" | "accept-edits" | "bypass-permissions"))
        }
    }
}

fn loosens(old: &ProviderSettings, new: &ProviderSettings) -> bool {
    fn looser(order: &[&str], old: Option<&str>, new: Option<&str>) -> bool {
        let rank = |v: &str| order.iter().position(|k| *k == v);
        match (old, new) {
            _ if old == new => false,
            (_, None) => true,
            (None, Some(n)) => rank(n) != Some(0),
            (Some(o), Some(n)) => match (rank(o), rank(n)) {
                (Some(o), Some(n)) => n > o,
                (_, n) => n.is_none(),
            },
        }
    }
    match (old, new) {
        (ProviderSettings::Claude(o), ProviderSettings::Claude(n)) => {
            looser(&["plan", "default"], Some(o.permission_mode.as_deref().unwrap_or("default")), Some(n.permission_mode.as_deref().unwrap_or("default")))
                || n.allowed_tools.iter().any(|t| !o.allowed_tools.contains(t))
        }
        (ProviderSettings::Codex(o), ProviderSettings::Codex(n)) => {
            looser(&["untrusted", "on-request", "on-failure", "never"], o.approval_policy.as_deref(), n.approval_policy.as_deref())
                || looser(&["read-only", "workspace-write", "danger-full-access"], o.sandbox_mode.as_deref(), n.sandbox_mode.as_deref())
        }
        (ProviderSettings::Antigravity(o), ProviderSettings::Antigravity(n)) => {
            fn mode(s: &AntigravitySettings) -> &str { s.mode.as_deref().filter(|m| !m.is_empty()).unwrap_or("default") }
            looser(&["plan", "default", "accept-edits", "auto"], Some(mode(o)), Some(mode(n)))
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttachmentKind {
    Image,
    Audio,
    Video,
    Document,
    File,
}

impl AttachmentKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Document => "document",
            Self::File => "file",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Attachment {
    pub(super) id: String,
    pub(super) path: String,
    pub(super) name: String,
    pub(super) mime: &'static str,
    pub(super) size: u64,
    pub(super) kind: AttachmentKind,
}

impl Attachment {
    pub(super) fn is_raster_image(&self) -> bool {
        matches!(self.mime, "image/png" | "image/jpeg" | "image/webp" | "image/gif")
    }

    pub(super) fn text_note(&self) -> String {
        format!(
            "{ATTACHED}{}: {} ({}, {}, {} bytes)]",
            self.kind.as_str(), self.path, self.name, self.mime, self.size
        )
    }
}

fn strip_uuid_prefix(id: &str) -> String {
    let bytes = id.as_bytes();
    if bytes.len() > 37 && bytes[36] == b'-' && Uuid::parse_str(&id[..36]).is_ok() {
        id[37..].to_owned()
    } else {
        id.to_owned()
    }
}

pub(super) fn attachment_metadata_json(attachments: &[Attachment], remote: bool) -> Value {
    json!({
        "attachments": attachments.iter().map(|a| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), json!(a.id));
            if !remote {
                obj.insert("path".into(), json!(a.path));
            }
            obj.insert("name".into(), json!(a.name));
            obj.insert("mime".into(), json!(a.mime));
            obj.insert("size".into(), json!(a.size));
            obj.insert("kind".into(), json!(a.kind.as_str()));
            Value::Object(obj)
        }).collect::<Vec<_>>()
    })
}

pub(super) fn with_attachment_notes(text: &str, notes: &[String]) -> String {
    if notes.is_empty() {
        return text.to_owned();
    }
    let prefix = notes.join("\n");
    if text.is_empty() {
        prefix
    } else {
        format!("{prefix}\n{text}")
    }
}

fn valid_attachment_id(id: &str) -> bool {
    (1..=180).contains(&id.len())
        && !id.starts_with('.')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn attachment_mime_and_kind(path: &Path) -> Option<(&'static str, AttachmentKind)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        // Images
        "png" => ("image/png", AttachmentKind::Image),
        "jpg" | "jpeg" => ("image/jpeg", AttachmentKind::Image),
        "webp" => ("image/webp", AttachmentKind::Image),
        "gif" => ("image/gif", AttachmentKind::Image),
        "heic" => ("image/heic", AttachmentKind::Image),
        "heif" => ("image/heif", AttachmentKind::Image),
        "avif" => ("image/avif", AttachmentKind::Image),
        "bmp" => ("image/bmp", AttachmentKind::Image),
        "tif" | "tiff" => ("image/tiff", AttachmentKind::Image),
        // Audio
        "m4a" => ("audio/mp4", AttachmentKind::Audio),
        "mp3" => ("audio/mpeg", AttachmentKind::Audio),
        "wav" => ("audio/wav", AttachmentKind::Audio),
        "ogg" | "oga" => ("audio/ogg", AttachmentKind::Audio),
        "opus" => ("audio/opus", AttachmentKind::Audio),
        "weba" => ("audio/webm", AttachmentKind::Audio),
        "aac" => ("audio/aac", AttachmentKind::Audio),
        "flac" => ("audio/flac", AttachmentKind::Audio),
        "amr" => ("audio/amr", AttachmentKind::Audio),
        // Video
        "mp4" | "m4v" => ("video/mp4", AttachmentKind::Video),
        "mov" => ("video/quicktime", AttachmentKind::Video),
        "webm" => ("video/webm", AttachmentKind::Video),
        "mkv" => ("video/x-matroska", AttachmentKind::Video),
        "3gp" => ("video/3gpp", AttachmentKind::Video),
        "avi" => ("video/x-msvideo", AttachmentKind::Video),
        // Documents
        "pdf" => ("application/pdf", AttachmentKind::Document),
        "docx" => ("application/vnd.openxmlformats-officedocument.wordprocessingml.document", AttachmentKind::Document),
        "xlsx" => ("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", AttachmentKind::Document),
        "pptx" => ("application/vnd.openxmlformats-officedocument.presentationml.presentation", AttachmentKind::Document),
        "doc" => ("application/msword", AttachmentKind::Document),
        "xls" => ("application/vnd.ms-excel", AttachmentKind::Document),
        "ppt" => ("application/vnd.ms-powerpoint", AttachmentKind::Document),
        // Text / Code
        "txt" | "log" => ("text/plain", AttachmentKind::File),
        "md" => ("text/markdown", AttachmentKind::File),
        "csv" => ("text/csv", AttachmentKind::File),
        "tsv" => ("text/tab-separated-values", AttachmentKind::File),
        "json" => ("application/json", AttachmentKind::File),
        "xml" => ("application/xml", AttachmentKind::File),
        "yaml" | "yml" => ("application/yaml", AttachmentKind::File),
        "py" => ("text/x-python", AttachmentKind::File),
        "js" | "jsx" => ("text/javascript", AttachmentKind::File),
        "ts" | "tsx" => ("application/typescript", AttachmentKind::File),
        "css" => ("text/css", AttachmentKind::File),
        "html" | "htm" => ("text/html", AttachmentKind::File),
        "sql" => ("application/sql", AttachmentKind::File),
        "sh" => ("application/x-sh", AttachmentKind::File),
        "rs" | "swift" | "kt" | "java" | "go" | "c" | "cpp" | "h" | "toml" | "ini" => ("text/plain", AttachmentKind::File),
        // Archives
        "zip" => ("application/zip", AttachmentKind::File),
        "gz" => ("application/gzip", AttachmentKind::File),
        "tar" => ("application/x-tar", AttachmentKind::File),
        "7z" => ("application/x-7z-compressed", AttachmentKind::File),
        _ => return None,
    })
}

fn validate_attachments(attachments: &[AttachmentRef]) -> Result<Vec<Attachment>> {
    if attachments.is_empty() { return Ok(Vec::new()); }
    if attachments.len() > MAX_ATTACHMENTS { return Err("too_many_attachments".into()); }
    let root = std::env::temp_dir().join(ATTACHMENT_DIR).canonicalize().map_err(|_| "attachment_not_found")?;
    attachments.iter().map(|a| {
        let given = Path::new(&a.path);
        if !given.is_absolute() { return Err("attachment_not_allowed".into()); }
        let meta = given.symlink_metadata().map_err(|_| "attachment_not_found")?;
        let path = given.canonicalize().map_err(|_| "attachment_not_found")?;
        if !meta.is_file() || path == root || !path.starts_with(&root) {
            return Err("attachment_not_allowed".into());
        }
        let (mime, kind) = attachment_mime_and_kind(&path).ok_or("unsupported_image_type")?;
        let size = meta.len();
        if size > MAX_ATTACHMENT_BYTES { return Err("attachment_too_large".into()); }
        let id = path.file_name().and_then(|n| n.to_str()).ok_or("attachment_not_allowed")?.to_owned();
        let name = host::attachment_display_name(&id).unwrap_or_else(|| strip_uuid_prefix(&id));
        Ok(Attachment {
            id,
            path: path.into_os_string().into_string().map_err(|_| "attachment_not_allowed")?,
            name,
            mime,
            size,
            kind,
        })
    }).collect()
}

fn now() -> String { Utc::now().to_rfc3339() }
fn uid() -> String { Uuid::new_v4().to_string() }
fn string(v: &Value, k: &str) -> Option<String> { v[k].as_str().map(str::to_owned) }
fn array(v: &Value) -> impl Iterator<Item = &Value> { v.as_array().into_iter().flatten() }
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }

fn item(id: String, turn: Option<&str>, kind: ChatItemKind, native: Value) -> ChatItem {
    ChatItem {
        id, turn_id: turn.map(str::to_owned), role: ChatRole::Assistant, kind, text: String::new(),
        title: None, status: None, tool_name: None, command: None, cwd: None, diff: None,
        parent_tool_use_id: None, plan_steps: vec![], metadata: native, timestamp: now(),
    }
}

fn capability(provider: Provider, surface: HarnessSurface) -> ProviderCapabilities {
    ProviderCapabilities {
        provider, surface, available: true, cli_version: None, unavailable_reason: None, install_hint: None,
        supports_streaming: true, supports_steer: true, supports_approvals: true, supports_interrupt: true,
        supports_live_settings: provider == Provider::Claude,
        models: vec![], models_stale: false, permission_modes: vec![], approval_policies: vec![], sandbox_modes: vec![],
        slash_commands: vec![], slash_command_entries: vec![], observed_at: now(),
    }
}

async fn command_catalog(provider: Provider, home: Option<PathBuf>, live: Vec<String>) -> (Vec<String>, Vec<SlashCommandInfo>) {
    command_catalog_with_entries(provider, home, Vec::new(), live).await
}

async fn command_catalog_with_entries(
    provider: Provider,
    home: Option<PathBuf>,
    live_entries: Vec<SlashCommandInfo>,
    live: Vec<String>,
) -> (Vec<String>, Vec<SlashCommandInfo>) {
    let entries = commands::command_entries_with_live(provider, home, None, live_entries, live).await;
    let names = entries.iter().cloned().map(commands::legacy_command_name).collect();
    (names, entries)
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
    let (input, output) = (count(&["input_tokens", "inputTokens"]), count(&["output_tokens", "outputTokens"]));
    TurnTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: count(&["cache_read_input_tokens", "cache_read_tokens", "cachedInputTokens", "cachedReadTokens"]),
        reasoning_tokens: count(&["thinking_tokens", "reasoningOutputTokens", "thoughtTokens"]),
        total_tokens: v["total_tokens"].as_u64().or(v["totalTokens"].as_u64()).unwrap_or(input.saturating_add(output)),
        model_context_window: None,
        total_cost_usd: None,
    }
}

struct Reply {
    sender: oneshot::Sender<Result<Value>>,
    starting_thread: Option<String>,
    side_question: bool,
}
type WriteFrame = (Value, oneshot::Sender<Result<()>>);

struct ClaudeApiToken {
    token: String,
    revoke: Option<ClaudeApiRevokeHook>,
}
impl Drop for ClaudeApiToken {
    fn drop(&mut self) {
        if let Some(revoke) = &self.revoke {
            revoke(std::mem::take(&mut self.token));
        }
    }
}

enum PipeOwner<'a> {
    Codex,
    Antigravity(&'a str),
    Claude(&'a str, Option<ClaudeApiToken>),
}

struct ClaudeProcessGroup(i32);
impl Drop for ClaudeProcessGroup {
    fn drop(&mut self) {
        unsafe extern "C" { fn kill(pid: i32, sig: i32) -> i32; }
        if self.0 > 1 {
            unsafe { kill(-self.0, 9) };
        }
    }
}

fn track_background(work: &mut HashSet<String>, frame: &Value) {
    let result = &frame["tool_use_result"];
    if frame["type"] == "user"
        && (result["isAsync"] == true || result["status"] == "async_launched"
            || result["backgroundTaskId"].is_string() || result["backgroundOutputPath"].is_string())
    {
        let id = result["backgroundTaskId"].as_str().or_else(|| result["agentId"].as_str())
            .or_else(|| frame["tool_use_id"].as_str())
            .or_else(|| array(&frame["message"]["content"]).find_map(|b| b["tool_use_id"].as_str()));
        work.insert(id.unwrap_or("unknown").to_owned());
    } else if frame["type"] == "system" && frame["subtype"] == "task_notification"
        && !frame["task_id"].as_str().is_some_and(|id| work.remove(id))
        && !frame["tool_use_id"].as_str().is_some_and(|id| work.remove(id)) {
        work.remove("unknown");
    }
}

/// Percent left (`None`: used up), model, and when the CLI says the limit resets.
type LoginLimitHook = Box<dyn Fn(Option<f64>, Option<&str>, Option<chrono::DateTime<Utc>>) + Send + Sync>;
type BindLogin = Box<dyn Fn(Provider) -> Option<LoginLimitHook> + Send + Sync>;

fn limit_reset(window: &Value) -> Option<chrono::DateTime<Utc>> {
    let at = &window["resetsAt"];
    at.as_i64().and_then(|s| chrono::DateTime::from_timestamp(s, 0)).or_else(|| at.as_str()?.parse().ok())
}

#[cfg(test)]
fn watch_login_limits(m: &HarnessManager) -> mpsc::UnboundedReceiver<(Provider, Option<f64>, Option<i64>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    m.set_login_limit_hook(move |provider| {
        let tx = tx.clone();
        Some(Box::new(move |meter, _, reset| { let _ = tx.send((provider, meter, reset.map(|t| t.timestamp()))); }))
    });
    rx
}

// Call only for provider errors, never for transcript, tool or assistant output.
fn usage_limit_error(error: &Value) -> bool {
    let code = |v: &Value| matches!(v.as_str(), Some("usageLimitExceeded" | "usage_limit_exceeded" | "usage_limit_reached"
        | "quota_exceeded" | "QUOTA_EXCEEDED"));
    if code(error) || code(&error["code"]) || code(&error["type"]) || code(&error["status"]) { return true; }
    let Some(message) = error.as_str().or_else(|| error["message"].as_str()) else { return false; };
    usage_limit_message(message)
}

fn usage_limit_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.trim() == "usage limit" || ["usage limit reached", "usage limit exceeded", "hit your usage limit", "quota exceeded", "quota exhausted", "quota reached",
        "exhausted your quota", "hit your limit", "hit your session limit", "hit your weekly limit"]
        .iter().any(|s| message.contains(s))
}

/// Dropped without [`Self::done`], the login stayed as it was and its processes keep working.
pub struct LoginChange<'a>(&'a AtomicU64);
impl LoginChange<'_> {
    #[allow(dead_code)] // Standalone test crates include `harness` without `main.rs`.
    pub fn done(self) {
        self.0.fetch_add(1, Ordering::AcqRel);
        std::mem::forget(self);
    }
}
impl Drop for LoginChange<'_> {
    fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); }
}

struct Pipe {
    login: Option<(Arc<AtomicU64>, u64)>,
    login_limit: Option<LoginLimitHook>,
    login_disabled: AtomicBool,
    native_work: Mutex<HashSet<String>>,
    codex_aliases: Mutex<HashMap<String, String>>,
    has_codex_aliases: AtomicBool,
    generation: String,
    binary: Option<BinaryFingerprint>,
    claude_api_token: Mutex<Option<ClaudeApiToken>>,
    writer: mpsc::Sender<WriteFrame>,
    pending: Mutex<HashMap<String, Reply>>,
    next: AtomicU64,
    revision: AtomicU64,
    retired: AtomicBool,
    background: AtomicBool,
    stop: watch::Sender<bool>,
    graceful_stop: watch::Sender<bool>,
    reaped: watch::Receiver<bool>,
    stderr: Mutex<VecDeque<u8>>,
    patience: Arc<AtomicU64>,
}
impl Pipe {
    fn old_login(&self) -> bool {
        self.login.as_ref().is_some_and(|(counter, start)| counter.load(Ordering::Acquire) != *start)
            && !self.login_disabled.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    fn report_login_limit(&self) {
        self.report_login_meter(None, None, None);
    }

    fn report_login_meter(&self, remaining: Option<f64>, model: Option<&str>, reset: Option<chrono::DateTime<Utc>>) {
        if !self.old_login() && !self.retired.load(Ordering::Acquire) && !self.login_disabled.load(Ordering::Acquire)
            && let Some(hook) = &self.login_limit { hook(remaining, model, reset); }
    }

    fn patience(&self) -> Duration { Duration::from_millis(self.patience.load(Ordering::Relaxed)) }
    fn alive(&self) -> bool { !*self.stop.borrow() && !*self.graceful_stop.borrow() }
    /// Whether anyone still waits for a reply. Never blocks, as [`Self::reply`] can take `threads` while it holds `pending`.
    fn in_flight(&self) -> bool {
        let pending = match self.pending.try_lock() {
            Ok(q) => q,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return true,
        };
        !pending.values().all(|r| r.sender.is_closed())
    }
    /// Whether the CLI at `bin` is no longer the one this process was launched from.
    fn outdated(&self, bin: &Path) -> bool {
        self.binary.as_ref().zip(binary_fingerprint(bin)).is_some_and(|(ran, now)| *ran != now)
    }

    fn stderr_tail(&self) -> Option<String> {
        let tail = lock(&self.stderr);
        let bytes: Vec<u8> = tail.iter().skip(tail.len().saturating_sub(STDERR_TAIL)).copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == char::REPLACEMENT_CHARACTER);
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn spawn(
        mut cmd: Command,
        owner: &HarnessManager,
        binding: PipeOwner<'_>,
        mut frame: impl FnMut(&HarnessManager, &Arc<Pipe>, Value) + Send + 'static,
    ) -> Result<Arc<Self>> {
        if owner.inner.closed.load(Ordering::Acquire) { return Err("shutdown".into()); }
        let is_claude = matches!(binding, PipeOwner::Claude(..));
        let (thread, claude_api_token, provider) = match binding {
            PipeOwner::Codex => (None, None, Provider::Codex),
            PipeOwner::Antigravity(id) => (Some(id), None, Provider::Antigravity),
            PipeOwner::Claude(id, token) => (Some(id), token, Provider::Claude),
        };
        let previous = thread.map(|id| owner.generation(id)).transpose()?;
        if is_claude { cmd.process_group(0); }
        let binary = binary_fingerprint(Path::new(cmd.as_std().get_program()));
        let login = claude_api_token.is_none().then(|| {
            let counter = &owner.inner.logins[provider as usize];
            (counter.clone(), counter.load(Ordering::Acquire))
        });
        let login_limit = login.as_ref().and_then(|_| owner.inner.bind_login.get()?(provider));
        let mut child = cmd
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true).spawn().map_err(|e| e.to_string())?;
        let group = is_claude.then(|| child.id().ok_or("missing child pid").map(|p| ClaudeProcessGroup(p as i32))).transpose()?;
        let (mut stdin, stdout, mut stderr) = (
            child.stdin.take().ok_or("missing stdin")?,
            child.stdout.take().ok_or("missing stdout")?,
            child.stderr.take().ok_or("missing stderr")?,
        );
        let (writer, mut writes) = mpsc::channel::<WriteFrame>(256);
        let (stop, mut stopping) = watch::channel(false);
        let mut stop_child = stop.subscribe();
        let (graceful_stop, _) = watch::channel(false);
        let mut graceful_child = graceful_stop.subscribe();
        let mut graceful_write = graceful_stop.subscribe();
        let (done, reaped) = watch::channel(false);
        let pipe = Arc::new(Self {
            login, login_limit,
            login_disabled: AtomicBool::new(false),
            native_work: Mutex::default(),
            codex_aliases: Mutex::default(),
            has_codex_aliases: AtomicBool::new(false),
            generation: uid(),
            binary,
            claude_api_token: Mutex::new(claude_api_token),
            writer,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
            revision: AtomicU64::new(1),
            retired: AtomicBool::default(),
            // Antigravity does not tell which of its tools go on running after a turn.
            background: AtomicBool::new(!is_claude),
            stop,
            graceful_stop,
            reaped,
            stderr: Mutex::new(VecDeque::new()),
            patience: owner.inner.patience.clone(),
        });
        let weak = Arc::downgrade(&owner.inner);
        {
            let mut children = lock(&owner.inner.children);
            if owner.inner.closed.load(Ordering::Acquire) { return Err("shutdown".into()); }
            children.insert(pipe.generation.clone(), pipe.clone());
        }
        owner.start_reaper();
        let bound = thread.zip(previous).is_none_or(|(id, prev)| owner.replace_generation(id, &prev, &pipe));
        let p = pipe.clone();
        let reap = tokio::spawn(async move {
            async fn wait_true(rx: &mut watch::Receiver<bool>) {
                while !*rx.borrow_and_update() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            }
            let exited = tokio::select! {
                biased;
                _ = wait_true(&mut stop_child) => false,
                _ = child.wait() => true,
                _ = wait_true(&mut graceful_child) => {
                    tokio::select! {
                        biased;
                        _ = wait_true(&mut stop_child) => false,
                        res = timeout(GRACEFUL_CLOSE_TIMEOUT, child.wait()) => res.is_ok(),
                    }
                }
            };
            drop(group);
            if !exited {
                let _ = child.start_kill();
                let _ = child.wait().await;
                p.stop.send_replace(true);
            } else {
                let _ = child.wait().await;
                if timeout(EXIT_GRACE, wait_true(&mut stop_child)).await.is_err() {
                    p.stop.send_replace(true);
                }
            }
        });
        let p = pipe.clone();
        let write_task = tokio::spawn(async move {
            let mut buf = Vec::with_capacity(4096);
            loop {
                let next = tokio::select! {
                    biased;
                    _ = graceful_write.wait_for(|g| *g) => None,
                    item = writes.recv() => item,
                };
                let Some((msg, ack)) = next else { break };
                if buf.capacity() > 1024 * 1024 { buf = Vec::with_capacity(4096); }
                buf.clear();
                let res = serde_json::to_writer(&mut buf, &msg)
                    .map_err(|e| e.to_string())
                    .map(|()| buf.push(b'\n'));
                let result = match res {
                    Ok(()) => stdin.write_all(&buf).await.map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                };
                let failed = result.is_err();
                let _ = ack.send(result);
                if failed { p.stop.send_replace(true); break; }
            }
            let _ = stdin.shutdown().await;
            drop(stdin);
        });
        let p = pipe.clone();
        let mut drain = tokio::spawn(async move {
            let mut buf = [0u8; 8192];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 { break; }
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
            let mut skipping = false;
            let exited = loop {
                if line.capacity() > 1024 * 1024 { line = Vec::new(); }
                line.clear();
                let mut limited = (&mut stdout).take(MAX_LINE as u64);
                let read = tokio::select! { biased;
                    _ = stopping.changed() => break false,
                    r = limited.read_until(b'\n', &mut line) => r,
                };
                if !matches!(read, Ok(n) if n > 0) { break true; }
                let truncated = !line.ends_with(b"\n") && line.len() >= MAX_LINE;
                if std::mem::replace(&mut skipping, truncated) || truncated { continue; }
                let Ok(mut msg) = serde_json::from_slice::<Value>(&line) else { continue };
                let Some(owner) = weak.upgrade() else { break false };
                if p.has_codex_aliases.load(Ordering::Relaxed) {
                    let aliases = lock(&p.codex_aliases);
                    for ptr in ["/params/threadId", "/result/reviewThreadId"] {
                        if let Some(val) = msg.pointer_mut(ptr)
                            && let Some(native) = val.as_str()
                            && let Some((public, _)) = aliases.iter().find(|(_, n)| n.as_str() == native)
                        {
                            *val = json!(public);
                        }
                    }
                }
                if is_claude {
                    let mut work = lock(&p.native_work);
                    track_background(&mut work, &msg);
                    p.background.store(!work.is_empty(), Ordering::Release);
                }
                frame(&HarnessManager::local(owner), &p, msg);
            };
            p.stop.send_replace(true);
            lock(&p.pending).clear();
            if exited { let _ = timeout(Duration::from_millis(250), &mut drain).await; }
            if let Some(owner) = weak.upgrade() { HarnessManager::local(owner).disconnected(&p); }
            drop(lock(&p.claude_api_token).take());
            write_task.abort();
            let _ = reap.await;
            drain.abort();
            done.send_replace(true);
            if let Some(owner) = weak.upgrade() { lock(&owner.children).remove(&p.generation); }
        });
        if !bound {
            drop(lock(&pipe.claude_api_token).take());
            pipe.stop.send_replace(true);
            return Err("thread_not_found".into());
        }
        Ok(pipe)
    }

    async fn with_patience(&self, fut: impl Future<Output = Result<()>>) -> Result<()> {
        timeout(self.patience(), fut).await.map_err(|_| { self.stop.send_replace(true); "write_timeout" })?
    }
    async fn send(&self, msg: Value) -> Result<()> { self.with_patience(self.write_frame(msg)).await }
    fn enqueue(&self, msg: Value) -> Result<oneshot::Receiver<Result<()>>> {
        let (tx, rx) = oneshot::channel();
        self.writer.try_send((msg, tx)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "write_queue_full",
            mpsc::error::TrySendError::Closed(_) => "transport_closed",
        })?;
        Ok(rx)
    }
    async fn written(&self, rx: oneshot::Receiver<Result<()>>) -> Result<()> {
        self.with_patience(async { rx.await.map_err(|_| "transport_closed")? }).await
    }

    async fn write_frame(&self, msg: Value) -> Result<()> {
        if !self.alive() { return Err("transport_closed".into()); }
        let (tx, rx) = oneshot::channel();
        self.writer.send((msg, tx)).await.map_err(|_| "transport_closed")?;
        rx.await.map_err(|_| "transport_closed")?
    }

    async fn rpc(&self, key: String, msg: Value) -> Result<Value> {
        self.rpc_within(key, msg, self.patience()).await
    }

    async fn rpc_within(&self, key: String, mut msg: Value, patience: Duration) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        let starting_thread = (msg["method"] == "turn/start").then(|| string(&msg["params"], "threadId")).flatten();
        if self.has_codex_aliases.load(Ordering::Relaxed)
            && let Some(val) = msg.pointer_mut("/params/threadId")
            && let Some(native) = val.as_str().and_then(|id| lock(&self.codex_aliases).get(id).cloned())
        {
            *val = json!(native);
        }
        let side_question = msg["request"]["subtype"] == "side_question";
        lock(&self.pending).insert(key.clone(), Reply { sender: tx, starting_thread, side_question });
        let result = timeout(patience, async {
            self.write_frame(msg).await?;
            rx.await.map_err(|_| "transport_closed")?
        })
        .await
        .unwrap_or_else(|_| Err("rpc_timeout".into()));
        lock(&self.pending).remove(&key);
        result
    }

    fn reply(&self, key: &str, result: Result<Value>, m: &HarnessManager) {
        if let Some(waiter) = lock(&self.pending).remove(key) {
            if let (Some(id), Ok(v)) = (waiter.starting_thread, &result)
                && let Some(turn) = v["turn"]["id"].as_str()
            {
                m.publish_event(&id, Some(turn), Payload::TurnStarted { turn_id: turn.into(), model: None });
            }
            let _ = waiter.sender.send(result);
        }
    }

    async fn close(&self) {
        self.stop.send_replace(true);
        let _ = self.reaped.clone().wait_for(|done| *done).await;
    }

    pub(crate) async fn close_gracefully(&self) {
        self.graceful_stop.send_replace(true);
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

#[derive(Clone)]
pub(super) struct WireEvent {
    pub seq: u64,
    pub epoch: Arc<str>,
    pub thread_id: Arc<str>,
    pub unshared: bool,
    pub frame: Utf8Bytes,
}

#[derive(serde::Serialize)]
struct WsEventFrame<'a> {
    op: &'static str,
    event: &'a HarnessEvent,
}

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;
#[derive(Clone)]
enum Receipt {
    Created(Box<HarnessThreadSummary>),
    Turn(TurnDispatchReceipt),
    ApprovalResolved(String),
    Command(Box<ThreadCommandResponse>),
    SideAnswer(SideQuestionResponse),
    Detached(Box<DetachSessionResp>),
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
    fn pending(&self) -> bool {
        self.entries.values().any(|(_, rx)| rx.borrow().is_none())
    }

    fn reserve(&mut self, id: &str, fingerprint: String) -> Result<(ReceiptRx, Option<ReceiptTx>)> {
        use sha2::{Digest, Sha256};
        let fp: [u8; 32] = Sha256::digest(fingerprint.as_bytes()).into();
        if let Some((orig, rx)) = self.entries.get(id) {
            return if *orig != fp { Err("command_id_conflict".into()) } else { Ok((rx.clone(), None)) };
        }
        if self.entries.len() == RECEIPTS {
            let i = self.order.iter()
                .position(|k| self.entries.get(k).is_some_and(|(_, rx)| rx.borrow().is_some()))
                .ok_or("command_queue_full")?;
            if let Some(old) = self.order.remove(i) { self.entries.remove(&old); }
        }
        let (tx, rx) = watch::channel(None);
        self.entries.insert(id.to_owned(), (fp, rx.clone()));
        self.order.push_back(id.into());
        Ok((rx, Some(tx)))
    }
    fn release(&mut self, id: &str) {
        self.entries.remove(id);
        self.order.retain(|k| k != id);
    }
}

async fn receipt(mut rx: ReceiptRx) -> Result<Receipt> {
    rx.wait_for(Option::is_some).await.map_err(|_| "dispatch_cancelled")?.clone().ok_or("dispatch_cancelled")?
}

struct PendingCodexAttachments {
    prompt: String,
    turn_id: Option<String>,
    item_id: Option<String>,
    metadata: Value,
    notes: String,
}

struct ThreadRuntime {
    native_history: api_agent::NativeThreadHistory,
    native_cancel: Option<watch::Sender<bool>>,
    ready: bool,
    closing: bool,
    state: OrderedThreadState,
    history: VecDeque<Arc<HarnessEvent>>,
    events: OnceLock<broadcast::Sender<HarnessEvent>>,
    remote_events: OnceLock<broadcast::Sender<HarnessEvent>>,
    ws_events: OnceLock<broadcast::Sender<WireEvent>>,
    remote_ws_events: OnceLock<broadcast::Sender<WireEvent>>,
    epoch_arc: Arc<str>,
    thread_id_arc: Arc<str>,
    commands: Commands,
    jobs: OnceLock<mpsc::Sender<Job>>,
    launch_lock: Arc<tokio::sync::Mutex<()>>,
    generation: String,
    /// When it began, the login of its process, and the model if a limit refused it.
    login_turn: Option<(Instant, u64, Option<String>)>,
    last_started: Option<String>,
    codex_applied: Option<CodexSettings>,
    pending_codex_attachments: Option<PendingCodexAttachments>,
    pending_codex_steer_attachments: VecDeque<PendingCodexAttachments>,
    /// The Codex turn that is over unless its `turn/completed` or a sign that it goes on arrives first.
    codex_settling: Option<codex::Settling>,
    /// The last Codex turn ended without its `turn/completed`, which is ignored should it still arrive.
    codex_settled: VecDeque<String>,
    agy_stream: antigravity::StreamTurn,
    last_activity: Instant,
    preamble: Option<String>,
    waiting_for_prompt: bool,
    /// A new CLI may assign an ID before it has received anything it can resume.
    native_unstarted: bool,
    sent_preamble: Option<String>,
    turn_clock: Option<(String, Instant)>,
    alerted_turns: HashSet<String>,
}
impl ThreadRuntime {
    fn has_no_turn(&self) -> bool {
        let snap = &self.state.snapshot;
        self.last_started.is_none() && snap.thread.last_completed_seq.is_none() && snap.items.iter().all(|i| i.turn_id.is_none())
    }

    /// Whether there is a conversation to copy. What nocap itself answered, such as `/status`, is none.
    fn has_conversation(&self) -> bool {
        message_items(&self.state.snapshot.items).next().is_some()
    }

    fn job_tx(&self) -> &mpsc::Sender<Job> {
        self.jobs.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel::<Job>(RECEIPTS);
            tokio::spawn(async move { while let Some(job) = rx.recv().await { job.await; } });
            tx
        })
    }
}

struct Persistence {
    path: PathBuf,
    // Only turns running in the file we opened, never old recovery cards or later pipe failures.
    restart_candidates: Mutex<Vec<(String, String)>>,
    finalized: AtomicBool,
    dirty: AtomicBool,
    scheduled: AtomicBool,
    /// Held for a whole collect + write, so it also serializes writers.
    encoded: Mutex<HashMap<String, EncodedThread>>,
}

/// A thread's on-disk JSON, reusable until its `(epoch, seq)` moves.
struct EncodedThread {
    epoch: String,
    seq: u64,
    json: Vec<u8>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct PersistedThreadsFile {
    version: u32,
    threads: Vec<ThreadSnapshot>,
    #[serde(default)]
    pending_continuations: HashMap<String, String>,
    #[serde(default)]
    unstarted_sessions: HashMap<String, bool>,
}

#[cfg(not(test))]
fn default_persistence_path() -> Option<PathBuf> {
    let dir = std::env::var_os("NOCAP_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("nocap")))?;
    Some(dir.join("harness-threads.json"))
}

fn cap_bytes(s: &mut String, max: usize) {
    if s.len() > max {
        s.truncate(s.floor_char_boundary(max));
    }
}

fn cap_value(v: &mut Value, max: usize) {
    match v {
        Value::String(s) => cap_bytes(s, max),
        Value::Array(a) => a.iter_mut().for_each(|v| cap_value(v, max)),
        Value::Object(o) => o.values_mut().for_each(|v| cap_value(v, max)),
        _ => {}
    }
}

fn snapshot_for_disk(live: &ThreadSnapshot) -> ThreadSnapshot {
    let mut snap = ThreadSnapshot {
        thread: live.thread.clone(),
        items: live.items[live.items.len().saturating_sub(PERSIST_MAX_ITEMS)..].to_vec(),
        pending_approvals: live.pending_approvals.clone(),
        latest_diff: live.latest_diff.clone(),
        latest_plan: live.latest_plan.clone(),
        token_usage: live.token_usage.clone(),
        rate_limit: live.rate_limit.clone(),
        account_switched: live.account_switched,
        epoch: live.epoch.clone(),
        seq: live.seq,
    };
    for item in &mut snap.items {
        cap_bytes(&mut item.text, PERSIST_MAX_TEXT_BYTES);
        if let Some(d) = &mut item.diff { cap_bytes(d, PERSIST_MAX_TEXT_BYTES); }
        cap_value(&mut item.metadata, PERSIST_MAX_TEXT_BYTES);
    }
    if let Some(d) = &mut snap.latest_diff { cap_bytes(d, PERSIST_MAX_TEXT_BYTES); }
    snap
}

fn sanitize_restored_snapshot(mut snap: ThreadSnapshot) -> ThreadSnapshot {
    let epoch = uid();
    snap.epoch = epoch.clone();
    snap.thread.epoch = epoch;
    snap.thread.last_seq = snap.seq;
    let was_active = snap.thread.active_turn_id.is_some()
        || matches!(snap.thread.status, ThreadRunStatus::Running | ThreadRunStatus::Stopping | ThreadRunStatus::NeedsApproval)
        || !snap.pending_approvals.is_empty();
    if was_active {
        snap.thread.active_turn_id = None;
        snap.thread.status = ThreadRunStatus::Idle;
        snap.thread.pending_approval_count = 0;
        snap.pending_approvals.clear();
        snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        if snap.thread.last_error.is_none() {
            snap.thread.last_error = Some("interrupted_by_restart".into());
        }
        let running = |s: &str| s.eq_ignore_ascii_case("in_progress")
            || s.eq_ignore_ascii_case("inprogress")
            || s.eq_ignore_ascii_case("running")
            || s.eq_ignore_ascii_case("active");
        for item in &mut snap.items {
            if item.status.as_deref().is_some_and(running) {
                item.status = Some("interrupted".into());
            }
        }
        for step in snap.latest_plan.iter_mut().chain(snap.items.iter_mut().flat_map(|i| &mut i.plan_steps)) {
            if running(&step.status) { step.status = "interrupted".into(); }
        }
    }
    snap.items.shrink_to_fit();
    snap
}

/// The threads saved at `path`. A corrupt file is copied to `<path>.corrupt.<unix_s>.bak`, then read thread by thread so
/// that a damaged or truncated entry costs no earlier one. The flag reports that copy: the file can be rewritten cleanly.
#[optimize(size)]
fn read_persisted_threads(path: &Path) -> (PersistedThreadsFile, bool) {
    struct SalvageThreads<'a>(&'a mut Vec<Box<serde_json::value::RawValue>>);
    impl<'de> serde::de::DeserializeSeed<'de> for SalvageThreads<'_> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> std::result::Result<(), D::Error> {
            struct Seq<'a>(&'a mut Vec<Box<serde_json::value::RawValue>>);
            impl<'de> serde::de::Visitor<'de> for Seq<'_> {
                type Value = ();
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("a threads array") }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
                    while let Some(raw) = seq.next_element::<Box<serde_json::value::RawValue>>()? {
                        self.0.push(raw);
                    }
                    Ok(())
                }
            }
            deserializer.deserialize_seq(Seq(self.0))
        }
    }
    struct FileVisitor<'a>(&'a mut Vec<Box<serde_json::value::RawValue>>);
    impl<'de> serde::de::Visitor<'de> for FileVisitor<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("persisted threads object") }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key == "threads" {
                    map.next_value_seed(SalvageThreads(self.0))?;
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }

    let bytes = std::fs::read(path).unwrap_or_default();
    if bytes.is_empty() { return Default::default(); }
    if let Ok(mut file) = serde_json::from_slice::<PersistedThreadsFile>(&bytes) {
        file.threads.truncate(PERSIST_MAX_THREADS);
        return (file, false);
    }

    let mut stamp = Utc::now().timestamp();
    let backup = loop {
        let free = path.with_added_extension(format!("corrupt.{stamp}.bak"));
        if free.symlink_metadata().is_err() { break free; }
        stamp += 1;
    };
    let backed_up = write_private_file(&backup, &bytes);

    // Lossy + streaming RawValue seed: neither invalid UTF-8 nor a torn trailing entry discards intact prefix threads.
    let lossy = String::from_utf8_lossy(&bytes);
    let mut saved = Vec::new();
    let mut de = serde_json::Deserializer::from_str(&lossy);
    let _ = serde::Deserializer::deserialize_map(&mut de, FileVisitor(&mut saved));
    let threads: Vec<ThreadSnapshot> = saved.iter()
        .filter_map(|raw| serde_json::from_str(raw.get()).ok())
        .take(PERSIST_MAX_THREADS)
        .collect();
    // Parse errors stay out of the log: they can quote the conversation.
    match &backed_up {
        Ok(()) => tracing::warn!(saved = saved.len(), recovered = threads.len(), "saved chats were corrupt; kept a copy at {}", backup.display()),
        Err(e) => tracing::error!(saved = saved.len(), recovered = threads.len(), "saved chats were corrupt and could not be backed up: {e}"),
    }
    (PersistedThreadsFile { threads, ..Default::default() }, backed_up.is_ok())
}

/// Atomically replaces `path` with `bytes` through a `0o600` temp file + rename, so readers never see a torn file.
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("persist_mkdir: {e}"))?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("harness-threads.json");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", uid()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("persist_write: {e}"));
    }
    Ok(())
}

fn mask_account_label(thread: &mut HarnessThreadSummary) {
    if let Some(route) = &mut thread.api_credit_route {
        route.account_label = mobile_alerts::public_text(&route.account_label);
    }
}
/// Metadata entries that can name a file on this Mac: nocap's own attachment list and Codex's native message parts.
const PATH_LISTS: [&str; 2] = ["attachments", "content"];
fn item_has_attachment_paths(item: &ChatItem) -> bool {
    item.text.contains(ATTACHED)
        || PATH_LISTS.iter().any(|k| array(&item.metadata[k]).any(|e| e.get("path").is_some() || e["text"].as_str().is_some_and(|t| t.contains(ATTACHED))))
}
/// Shortens the host path in every attachment note to its file name, which is also the attachment's id.
fn redact_attachment_notes(text: &mut String) {
    let mut from = 0;
    while let Some(at) = text[from..].find(ATTACHED).map(|i| from + i) {
        from = at + ATTACHED.len();
        let note = text[from..].lines().next().unwrap_or_default();
        let Some(path) = note.find(": ").map(|i| i + 2).filter(|i| note[*i..].starts_with(['/', '~'])) else { continue };
        let end = match note.find(" bytes)]") { Some(size) => note[..size].rfind(" ("), None => note.find(']') };
        let end = end.filter(|e| *e > path).unwrap_or(note.len());
        if let Some(slash) = note[path..end].rfind('/') { text.replace_range(from + path..=from + path + slash, ""); }
    }
}
fn sanitize_remote_item_metadata(item: &mut ChatItem) {
    redact_attachment_notes(&mut item.text);
    if let Some(arr) = item.metadata.get_mut("attachments").and_then(Value::as_array_mut) {
        for entry in arr {
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("path");
            }
        }
    }
    for part in item.metadata.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(Value::String(path)) = part.get_mut("path") && let Some(slash) = path.rfind('/') { path.replace_range(..=slash, ""); }
        if let Some(Value::String(text)) = part.get_mut("text") { redact_attachment_notes(text); }
    }
}
fn sanitize_remote_snapshot(snap: &mut ThreadSnapshot) {
    for item in &mut snap.items {
        sanitize_remote_item_metadata(item);
    }
}
fn sanitize_remote_event(event: &mut HarnessEvent) {
    match &mut event.payload {
        Payload::ThreadUpdated { thread } => mask_account_label(thread),
        Payload::ItemUpserted { item } => sanitize_remote_item_metadata(item),
        _ => {}
    }
}
fn mask_event_account_label(event: &mut HarnessEvent) {
    sanitize_remote_event(event);
}

#[derive(serde::Deserialize)]
pub struct CreateThreadReq {
    pub provider: Provider,
    pub cwd: Option<String>,
    pub resume_id: Option<String>,
    pub continue_from: Option<ContinueFrom>,
    pub settings: Option<ProviderSettings>,
    pub initial_prompt: Option<String>,
    pub command_id: Option<String>,
    #[serde(default)]
    pub create_worktree: bool,
    /// With `continue_from` and no prompt: open the chat idle instead of asking the CLI to carry on.
    #[serde(default)]
    pub wait_for_prompt: bool,
    /// A desktop attachment send can also wait for a prompt without being a fork.
    #[serde(default)]
    pub fork: bool,
}

struct NewThread {
    cwd: Option<String>,
    resume: Option<String>,
    moved: bool,
    continue_from: Option<ContinueFrom>,
    settings: ProviderSettings,
    prompt: Option<String>,
    wait_for_prompt: bool,
    fork: bool,
    parent_thread_id: Option<String>,
    remote_shared: bool,
}

struct PendingApproval {
    api_turn: Option<String>,
    generation: String,
    thread: String,
    native: Value,
    revision: u64,
    deadline: Option<Instant>,
    permissions: Option<Value>,
    claude_questions: Option<Vec<UserInputQuestion>>,
    cancelled: Arc<AtomicBool>,
    options: Vec<ApprovalOption>,
    denial: Value,
    tx: oneshot::Sender<Option<ApprovalResolution>>,
}

#[derive(Default)]
struct ApprovalRegistry {
    pending: Mutex<HashMap<String, PendingApproval>>,
}

#[derive(Clone)]
pub struct ClaudeApiLaunchEnv {
    pub account_id: String,
    pub api_key_or_token: String,
    pub base_url: Option<String>,
    pub tracked_by_proxy: bool,
}

impl std::fmt::Debug for ClaudeApiLaunchEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeApiLaunchEnv")
            .field("account_id", &self.account_id)
            .field_with("api_key_or_token", |f| {
                write!(f, "<redacted {}B>", self.api_key_or_token.len())
            })
            .field("base_url", &self.base_url)
            .field("tracked_by_proxy", &self.tracked_by_proxy)
            .finish()
    }
}

pub type ClaudeApiKeyResolver = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = std::result::Result<ClaudeApiLaunchEnv, String>> + Send>>
        + Send
        + Sync,
>;
pub type ClaudeApiSpendHook = Arc<dyn Fn(String, String, u64, u64, f64) + Send + Sync>;
pub type ClaudeApiRevokeHook = Arc<dyn Fn(String) + Send + Sync>;
type ProtectedWorktreesProvider = Arc<dyn Fn() -> HashSet<PathBuf> + Send + Sync>;

struct Inner {
    mobile_alerts: Arc<mobile_alerts::MobileAlertBus>,
    workspace_home: Option<PathBuf>,
    epoch: String,
    codex: CodexSupervisor,
    codex_create: tokio::sync::Mutex<()>,
    claude: ClaudeManager,
    antigravity: AntigravityManager,
    threads: RwLock<HashMap<String, ThreadRuntime>>,
    protected_worktrees: RwLock<Option<ProtectedWorktreesProvider>>,
    publication: Mutex<()>,
    /// Moves whenever a phone's list of chats is out of date.
    roster: watch::Sender<u64>,
    approvals: ApprovalRegistry,
    global_commands: Mutex<Commands>,
    children: Mutex<HashMap<String, Arc<Pipe>>>,
    capability_cache: Mutex<Option<(Instant, Vec<ProviderCapabilities>)>>,
    probing: tokio::sync::Mutex<()>,
    closed: AtomicBool,
    reaping: AtomicBool,
    patience: Arc<AtomicU64>,
    logins: [Arc<AtomicU64>; 3],
    bind_login: OnceLock<BindLogin>,
    native_api_runner: RwLock<Option<NativeApiRunner>>,
    native_file_edits: Mutex<()>,
    claude_api_key_resolver: Mutex<Option<ClaudeApiKeyResolver>>,
    claude_api_spend_hook: Mutex<Option<ClaudeApiSpendHook>>,
    claude_api_revoke_hook: Mutex<Option<ClaudeApiRevokeHook>>,
    claude_token_revoke: Mutex<Option<ClaudeApiRevokeHook>>,
    claude_api_accounts: Mutex<HashMap<String, (String, f64)>>,
    persistence: OnceLock<Persistence>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        for p in lock(&self.children).values() { p.stop.send_replace(true); }
    }
}

#[derive(Clone)]
pub struct HarnessManager {
    inner: Arc<Inner>,
    remote_scope: Option<RemoteScope>,
    device: Option<Arc<str>>,
}
impl Default for HarnessManager {
    fn default() -> Self { Self::new() }
}
impl HarnessManager {
    fn local(inner: Arc<Inner>) -> Self { Self { inner, remote_scope: None, device: None } }

    pub fn new() -> Self {
        let resolve = |n: &str| cli_binary(Path::new(n)).unwrap_or_else(|| PathBuf::from(n));
        let mgr = Self::with_binaries(resolve("codex"), resolve("claude"), resolve("agy"));
        #[cfg(not(test))]
        if let Some(path) = default_persistence_path() {
            mgr.configure_persistence(path);
        }
        mgr
    }

    #[allow(dead_code)]
    pub fn with_persistence_path(path: impl Into<PathBuf>) -> Self {
        let resolve = |n: &str| cli_binary(Path::new(n)).unwrap_or_else(|| PathBuf::from(n));
        Self::with_binaries(resolve("codex"), resolve("claude"), resolve("agy")).with_persistence(path)
    }

    #[allow(dead_code)]
    pub fn with_persistence(self, path: impl Into<PathBuf>) -> Self {
        self.configure_persistence(path.into());
        self
    }

    pub fn with_binaries(codex_bin: impl Into<PathBuf>, claude_bin: impl Into<PathBuf>, agy_bin: impl Into<PathBuf>) -> Self {
        Self::local(Arc::new(Inner {
            mobile_alerts: Arc::default(),
            workspace_home: dirs::home_dir(),
            epoch: uid(),
            codex_create: Default::default(),
            codex: CodexSupervisor::new(codex_bin.into()),
            claude: ClaudeManager::new(claude_bin.into()),
            antigravity: AntigravityManager::new(agy_bin.into()),
            threads: RwLock::default(),
            protected_worktrees: RwLock::default(),
            publication: Mutex::default(),
            roster: watch::Sender::new(0),
            approvals: ApprovalRegistry::default(),
            global_commands: Mutex::default(),
            children: Mutex::default(),
            capability_cache: Mutex::default(),
            probing: tokio::sync::Mutex::default(),
            closed: AtomicBool::new(false),
            reaping: AtomicBool::new(false),
            patience: Arc::new(AtomicU64::new(RPC_TIMEOUT.as_millis() as u64)),
            logins: Default::default(),
            bind_login: OnceLock::new(),
            native_api_runner: RwLock::default(),
            native_file_edits: Mutex::default(),
            claude_api_key_resolver: Mutex::default(),
            claude_api_spend_hook: Mutex::default(),
            claude_api_revoke_hook: Mutex::default(),
            claude_token_revoke: Mutex::default(),
            claude_api_accounts: Mutex::default(),
            persistence: OnceLock::new(),
        }))
    }

    fn configure_persistence(&self, path: PathBuf) {
        let _ = self.inner.persistence.set(Persistence {
            path: path.clone(),
            restart_candidates: Mutex::default(),
            finalized: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            scheduled: AtomicBool::new(false),
            encoded: Mutex::default(),
        });
        self.inner.claude.configure_cache_path(path.with_file_name("claude-models-cache.json"));
        *lock(&self.inner.capability_cache) = None;
        self.restore_persisted_threads(&path);
    }

    fn restore_persisted_threads(&self, path: &Path) {
        let (mut loaded, repair) = read_persisted_threads(path);
        // Refresh older snapshots before taking the thread lock. Never touch disk during stream updates.
        let mut roots = HashMap::new();
        for snap in &mut loaded.threads {
            snap.thread.checkout_root = snap.thread.cwd.as_deref().and_then(|cwd| {
                roots.entry(cwd.to_owned()).or_insert_with(|| worktree::checkout_root(cwd)).clone()
            });
        }
        let mut threads = self.threads_mut();
        let mut candidates = Vec::new();
        for raw in loaded.threads {
            let id = raw.thread.thread_id.clone();
            if id.is_empty() || threads.contains_key(&id) { continue; }
            // Inspect before sanitizing. Stopping and approval states lose their distinction afterwards.
            let resume = !repair && raw.thread.status == ThreadRunStatus::Running
                && raw.thread.active_turn_id.as_deref().is_some_and(|id| !id.is_empty())
                && raw.pending_approvals.is_empty() && raw.thread.pending_approval_count == 0
                && raw.thread.interrupted_reason.is_none() && raw.thread.last_error.is_none();
            let mut snap = sanitize_restored_snapshot(raw);
            if resume { candidates.push((id.clone(), snap.epoch.clone())); }
            backfill_divergence_baselines(&mut snap);
            let mut native_history = api_agent::NativeThreadHistory::default();
            let mut preamble = None;
            let mut waiting_for_prompt = false;
            let mut no_turn = snap.thread.last_completed_seq.is_none();
            let pending = loaded.pending_continuations.remove(&id).filter(|p| p.len() <= PERSIST_MAX_TEXT_BYTES);
            if api_agent::enabled(&snap.thread.settings) {
                native_history.seed(snap.thread.provider, snapshot_messages(&snap));
            } else if let Some(waiting) = snap.thread.cli_sessions.iter().find(|s| s.provider == snap.thread.provider) {
                // The saved snapshot may have dropped messages since the switch.
                preamble = pending.filter(|p| !p.is_empty() && snap.items.len() >= PERSIST_MAX_ITEMS)
                    .or_else(|| handover(&snap, waiting.seen_item_id.as_deref()));
                no_turn = waiting.native_resume_id.is_none();
            } else if let Some(pending) = pending {
                preamble = (!pending.is_empty()).then_some(pending);
                waiting_for_prompt = true;
            } else if snap.thread.native_resume_id.is_none() {
                preamble = continuation_from_snapshot(&snap);
                waiting_for_prompt = preamble.is_some();
            }
            // Older files only saved the text. A reply or a Codex echo since the last switch proves the turn reached the CLI.
            let native_unstarted = (waiting_for_prompt || preamble.is_some()) && (snap.thread.native_resume_id.is_none()
                || loaded.unstarted_sessions.get(&id).copied().unwrap_or_else(|| {
                    no_turn && !snap.items.iter().rev().take_while(|i| i.title.as_deref() != Some(CLI_SWITCH))
                        .any(|i| i.turn_id.is_some() && (snap.thread.provider == Provider::Codex || i.role == ChatRole::Assistant))
                }));
            let codex_applied = match &snap.thread.settings { ProviderSettings::Codex(s) => Some(s.clone()), _ => None };
            let epoch_arc: Arc<str> = Arc::from(snap.epoch.as_str());
            let thread_id_arc: Arc<str> = Arc::from(id.as_str());
            threads.insert(id, ThreadRuntime {
                native_history,
                native_cancel: None,
                ready: true,
                closing: false,
                state: OrderedThreadState::from_snapshot(snap),
                history: VecDeque::new(),
                events: OnceLock::new(),
                remote_events: OnceLock::new(),
                ws_events: OnceLock::new(),
                remote_ws_events: OnceLock::new(),
                epoch_arc,
                thread_id_arc,
                commands: Commands::default(),
                jobs: OnceLock::new(),
                launch_lock: Arc::default(),
                generation: uid(),
                login_turn: None, last_started: None,
                codex_applied,
                pending_codex_attachments: None,
                pending_codex_steer_attachments: VecDeque::new(),
                codex_settling: None,
                codex_settled: VecDeque::new(),
                agy_stream: Default::default(),
                last_activity: Instant::now(),
                preamble,
                waiting_for_prompt,
                native_unstarted,
                sent_preamble: None,
                turn_clock: None,
                alerted_turns: HashSet::new(),
            });
        }
        drop(threads);
        if let Some(p) = self.inner.persistence.get() { *lock(&p.restart_candidates) = candidates; }
        // Otherwise every restart before the next save would back up the same damage again.
        if repair { self.schedule_persist(); }
    }

    /// Ids to persist, newest first, plus copies of only those snapshots `encoded` does not already hold.
    fn collect_persisted(
        &self, encoded: &HashMap<String, EncodedThread>, pending: &mut HashMap<String, String>,
        unstarted: &mut HashMap<String, bool>,
    ) -> (Vec<String>, Vec<ThreadSnapshot>) {
        let threads = self.threads();
        let mut ready: Vec<_> = threads.values().filter(|r| r.ready && !r.closing).collect();
        ready.sort_by(|a, b| b.state.snapshot.thread.updated_at.cmp(&a.state.snapshot.thread.updated_at));
        ready.truncate(PERSIST_MAX_THREADS);
        let mut order = Vec::with_capacity(ready.len());
        let mut changed = Vec::new();
        for r in ready {
            let snap = &r.state.snapshot;
            let id = &snap.thread.thread_id;
            order.push(id.clone());
            // A fresh CLI can already have a native ID before it has received the source conversation, and one that
            // comes back from API mode has missed a part. An empty value marks a Codex session without a rollout yet.
            // At the limit a restored chat may already have lost the start of the handover.
            let trimmed_handover = snap.items.len() >= PERSIST_MAX_ITEMS && r.preamble.is_some()
                && !api_agent::enabled(&snap.thread.settings) && snap.thread.cli_sessions.iter().any(|s| s.provider == snap.thread.provider);
            if r.waiting_for_prompt || trimmed_handover {
                pending.insert(id.clone(), r.preamble.clone().unwrap_or_default());
            }
            if (r.waiting_for_prompt || r.preamble.is_some()) && snap.thread.native_resume_id.is_some() {
                unstarted.insert(id.clone(), r.native_unstarted);
            }
            if encoded.get(id).is_none_or(|e| e.seq != snap.seq || e.epoch != snap.epoch) {
                changed.push(snapshot_for_disk(snap));
            }
        }
        (order, changed)
    }

    fn persist_blocking(&self) -> Result<()> {
        let Some(p) = self.inner.persistence.get() else { return Ok(()) };
        let mut encoded = lock(&p.encoded);
        if p.finalized.load(Ordering::Acquire) { return Ok(()); }
        let final_write = self.inner.closed.load(Ordering::Acquire);
        let mut pending = HashMap::new();
        let mut unstarted = HashMap::new();
        let (order, changed) = self.collect_persisted(&encoded, &mut pending, &mut unstarted);
        for snap in changed {
            let mut json = serde_json::to_vec(&snap).map_err(|e| format!("persist_encode: {e}"))?;
            json.shrink_to_fit();
            encoded.insert(snap.thread.thread_id, EncodedThread { epoch: snap.epoch, seq: snap.seq, json });
        }
        encoded.retain(|id, _| order.contains(id));
        let mut bytes = format!("{{\"version\":{PERSIST_VERSION},\"threads\":[").into_bytes();
        bytes.reserve(encoded.values().map(|e| e.json.len() + 1).sum::<usize>() + 2);
        for (i, thread) in order.iter().filter_map(|id| encoded.get(id)).enumerate() {
            if i > 0 { bytes.push(b','); }
            bytes.extend_from_slice(&thread.json);
        }
        bytes.push(b']');
        if !pending.is_empty() {
            bytes.extend_from_slice(b",\"pending_continuations\":");
            serde_json::to_writer(&mut bytes, &pending).map_err(|e| format!("persist_encode: {e}"))?;
        }
        if !unstarted.is_empty() {
            bytes.extend_from_slice(b",\"unstarted_sessions\":");
            serde_json::to_writer(&mut bytes, &unstarted).map_err(|e| format!("persist_encode: {e}"))?;
        }
        bytes.push(b'}');
        write_private_file(&p.path, &bytes)?;
        if final_write { p.finalized.store(true, Ordering::Release); }
        Ok(())
    }

    /// Claim the startup work only once and durably clear the old active turns before starting new ones.
    pub(crate) async fn take_restart_candidates(&self) -> Result<Vec<(String, String)>> {
        if self.is_remote() { return Err("permission_denied".into()); }
        let Some(p) = self.inner.persistence.get() else { return Ok(Vec::new()) };
        let candidates = std::mem::take(&mut *lock(&p.restart_candidates));
        if !candidates.is_empty() { self.flush_persistence().await?; }
        Ok(candidates)
    }

    /// Check again inside the same per-thread queue used by messages, switches and interrupts.
    pub(crate) async fn resume_restart_turn(&self, id: &str, epoch: String, prompt: &'static str) -> Result<()> {
        if self.is_remote() { return Err("permission_denied".into()); }
        let (m, tid) = (self.clone(), id.to_owned());
        self.dispatch(id, &uid(), json!(["restart", epoch]), async move {
            let t = m.summary(&tid)?;
            if m.inner.closed.load(Ordering::Acquire) || t.epoch != epoch || t.status != ThreadRunStatus::Idle
                || t.active_turn_id.is_some() || t.pending_approval_count != 0
                || t.interrupted_reason.as_deref() != Some("interrupted_by_restart")
            {
                return Err("not_interrupted".into());
            }
            let turn = m.start_turn(&tid, prompt, None, &[]).await?;
            Ok(Receipt::Turn(TurnDispatchReceipt { thread_id: tid, turn_id: turn }))
        }).await?;
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn flush_persistence(&self) -> Result<()> {
        let Some(p) = self.inner.persistence.get() else { return Ok(()) };
        p.dirty.store(false, Ordering::Release);
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || HarnessManager::local(inner).persist_blocking())
            .await
            .map_err(|_| "persist_task_failed")?
    }

    fn schedule_persist(&self) {
        let Some(p) = self.inner.persistence.get() else { return };
        p.dirty.store(true, Ordering::Release);
        if p.scheduled.swap(true, Ordering::AcqRel) { return; }
        let weak = Arc::downgrade(&self.inner);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                loop {
                    tokio::time::sleep(PERSIST_DEBOUNCE).await;
                    let Some(inner) = weak.upgrade() else { return };
                    let Some(p) = inner.persistence.get() else { return };
                    p.dirty.store(false, Ordering::Release);
                    let _ = HarnessManager::local(inner.clone()).flush_persistence().await;
                    if !p.dirty.load(Ordering::Acquire) {
                        p.scheduled.store(false, Ordering::Release);
                        if !p.dirty.load(Ordering::Acquire) || p.scheduled.swap(true, Ordering::AcqRel) {
                            return;
                        }
                    }
                }
            });
        } else {
            p.dirty.store(false, Ordering::Release);
            p.scheduled.store(false, Ordering::Release);
            let _ = self.persist_blocking();
        }
    }

    #[allow(dead_code)]
    pub fn active_turn_count(&self) -> usize {
        self.threads().values().filter(|r| {
            !r.closing && (r.state.snapshot.thread.active_turn_id.is_some()
                || matches!(r.state.snapshot.thread.status, ThreadRunStatus::Running | ThreadRunStatus::Stopping | ThreadRunStatus::NeedsApproval))
        }).count()
    }

    /// Called on a blocking worker, without holding the harness locks.
    #[allow(dead_code)]
    pub fn set_protected_worktrees_provider(&self, provider: ProtectedWorktreesProvider) {
        *self.inner.protected_worktrees.write().unwrap_or_else(|e| e.into_inner()) = Some(provider);
    }

    fn protected_worktrees(&self) -> HashSet<PathBuf> {
        let provider = self.inner.protected_worktrees.read().unwrap_or_else(|e| e.into_inner()).clone();
        provider.map_or_else(HashSet::new, |paths| paths())
    }

    fn active_worktree_map(&self) -> HashMap<PathBuf, String> {
        let mut active: HashMap<_, _> = self.threads().values()
            .filter(|r| !r.closing)
            .filter_map(|r| r.state.snapshot.thread.cwd.as_deref().map(|c| (PathBuf::from(c), r.state.snapshot.thread.thread_id.clone())))
            .collect();
        // An empty id reserves the path without inventing a chat thread for a bot.
        for path in self.protected_worktrees() { active.entry(path).or_default(); }
        active
    }

    #[allow(dead_code)]
    pub(crate) fn remove_unprotected_worktree(&self, path: &str) -> Result<()> {
        worktree::remove_unprotected_worktree(path, &self.protected_worktrees())
    }

    #[allow(dead_code)]
    pub async fn list_managed_worktrees(&self, repo_root: &Path) -> Result<Vec<worktree::ManagedWorktreeInfo>> {
        let (root, manager) = (repo_root.to_path_buf(), self.clone());
        tokio::task::spawn_blocking(move || worktree::list_managed_worktrees(&root, &manager.active_worktree_map()))
            .await
            .map_err(|_| "worktree_task_failed")?
    }

    #[allow(dead_code)]
    pub async fn merge_worktree_into_base(&self, worktree_path: &Path, base_branch: Option<&str>) -> Result<worktree::WorktreeMergeOutcome> {
        let (path, base) = (worktree_path.to_path_buf(), base_branch.map(str::to_owned));
        tokio::task::spawn_blocking(move || worktree::merge_worktree_into_base(&path, base.as_deref()))
            .await
            .map_err(|_| "worktree_task_failed")?
    }

    #[allow(dead_code)]
    pub async fn prune_orphan_worktrees(&self, repo_root: &Path) -> Result<Vec<String>> {
        let (root, manager) = (repo_root.to_path_buf(), self.clone());
        tokio::task::spawn_blocking(move || worktree::prune_orphan_worktrees(&root, &manager.active_worktree_map()))
            .await
            .map_err(|_| "worktree_task_failed")?
    }

    #[allow(dead_code)]
    pub fn set_native_api_runner(&self, runner: NativeApiRunner) {
        *self.inner.native_api_runner.write().unwrap_or_else(|e| e.into_inner()) = Some(runner);
    }

    #[allow(dead_code)]
    pub fn set_claude_api_hooks(&self, resolver: ClaudeApiKeyResolver, spend_hook: ClaudeApiSpendHook, revoke_hook: ClaudeApiRevokeHook) {
        *lock(&self.inner.claude_api_key_resolver) = Some(resolver);
        *lock(&self.inner.claude_api_spend_hook) = Some(spend_hook);
        *lock(&self.inner.claude_api_revoke_hook) = Some(revoke_hook);
    }

    #[allow(dead_code)]
    pub fn set_login_limit_hook(&self, bind: impl Fn(Provider) -> Option<LoginLimitHook> + Send + Sync + 'static) {
        let _ = self.inner.bind_login.set(Box::new(bind));
    }

    #[allow(dead_code)]
    pub fn set_claude_token_revoke_hook(&self, hook: Arc<dyn Fn(String) + Send + Sync>) {
        *lock(&self.inner.claude_token_revoke) = Some(hook);
    }

    #[allow(dead_code)]
    pub fn record_claude_api_route(&self, thread_id: &str, account_id: String, account_label: String, failovers: usize) {
        self.publish(thread_id, None, |r| {
            let mut t = r.state.snapshot.thread.clone();
            if t.provider != Provider::Claude { return None; }
            if let Some(p) = lock(&self.inner.children).get(&r.generation) { p.login_disabled.store(true, Ordering::Release); }
            t.api_credit_route = Some(ApiCreditRouteInfo {
                turn_id: t.active_turn_id.clone().unwrap_or_default(),
                account_id, account_label, failovers,
            });
            t.updated_at = now();
            Some(Payload::ThreadUpdated { thread: t })
        });
    }

    pub(super) async fn resolve_claude_api_key(&self, thread_id: &str, selector: &str) -> Result<ClaudeApiLaunchEnv> {
        let resolver = lock(&self.inner.claude_api_key_resolver).clone().ok_or("claude_api_key_resolver_unconfigured")?;
        resolver(thread_id.to_owned(), selector.to_owned()).await
    }

    pub(super) fn revoke_claude_api_session(&self, thread_id: &str) {
        lock(&self.inner.claude_api_accounts).remove(thread_id);
        if let Some(hook) = lock(&self.inner.claude_api_revoke_hook).clone() {
            hook(thread_id.to_owned());
        }
    }

    pub(super) fn reset_thread_claude_api_account(&self, thread_id: &str, account_id: Option<String>) {
        let mut map = lock(&self.inner.claude_api_accounts);
        match account_id {
            Some(aid) => { map.insert(thread_id.to_owned(), (aid, 0.0)); }
            None => { map.remove(thread_id); }
        }
    }

    pub(super) fn record_claude_api_turn_spend(&self, thread_id: &str, model: &str, input_tokens: u64, output_tokens: u64, cumulative_cost_usd: Option<f64>) {
        let Some(hook) = lock(&self.inner.claude_api_spend_hook).clone() else { return };
        let (acct_id, delta) = {
            let mut map = lock(&self.inner.claude_api_accounts);
            let Some((aid, prev)) = map.get_mut(thread_id) else { return };
            let d = match cumulative_cost_usd {
                Some(total) if total >= *prev => { let diff = total - *prev; *prev = total; diff }
                Some(total) if total > 0.0 => { *prev = total; total }
                _ => 0.0,
            };
            (aid.clone(), d)
        };
        if delta > 0.0 || (cumulative_cost_usd.is_none() && (input_tokens > 0 || output_tokens > 0)) {
            hook(acct_id, model.to_owned(), input_tokens, output_tokens, delta);
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn with_workspace_home(mut self, home: PathBuf) -> Self {
        Arc::get_mut(&mut self.inner).expect("new manager").workspace_home = Some(home);
        self
    }

    fn threads(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, ThreadRuntime>> {
        self.inner.threads.read().unwrap_or_else(|e| e.into_inner())
    }
    fn threads_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, ThreadRuntime>> {
        self.inner.threads.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Has the phones load their list again. What happens in a chat that is not shared with them does not concern them.
    fn roster_changed(&self, shared: bool) {
        if shared { self.inner.roster.send_modify(|n| *n = n.wrapping_add(1)); }
    }

    pub fn remote_only(&self) -> Self { self.with_remote_scope(false, false) }
    pub fn with_remote_scope(&self, write: bool, approvals: bool) -> Self {
        Self { inner: self.inner.clone(), remote_scope: Some(RemoteScope { write, approvals }), device: self.device.clone() }
    }
    pub(crate) fn with_remote_device(&self, write: bool, approvals: bool, id: &str) -> Self {
        Self { device: Some(id.into()), ..self.with_remote_scope(write, approvals) }
    }
    pub fn is_remote(&self) -> bool { self.remote_scope.is_some() }
    #[allow(dead_code)]
    pub fn live_commands(&self, provider: Provider) -> Vec<String> {
        if provider == Provider::Claude { self.inner.claude.live_commands() } else { Vec::new() }
    }
    #[allow(dead_code)]
    pub fn live_command_entries(&self, provider: Provider) -> Vec<SlashCommandInfo> {
        match provider {
            Provider::Claude => self.inner.claude.live_command_entries(),
            Provider::Antigravity => self.inner.antigravity.live_command_entries(),
            Provider::Codex => Vec::new(),
        }
    }

    pub fn discover_commands_for(&self, provider: Provider, cwd: Option<&str>) -> Vec<SlashCommandInfo> {
        let home = self.inner.workspace_home.as_deref();
        match provider {
            Provider::Claude => {
                let live = self.inner.claude.live_commands_for(cwd);
                let entries = self.inner.claude.live_command_entries_for(cwd);
                commands::discover_under_with_entries_and_disabled(
                    Provider::Claude,
                    home,
                    cwd,
                    &live,
                    &entries,
                    &HashSet::new(),
                )
            }
            Provider::Codex => {
                let (entries, disabled) = self.inner.codex.cached_live_commands(cwd);
                commands::discover_under_with_entries_and_disabled(
                    Provider::Codex,
                    home,
                    cwd,
                    &[],
                    &entries,
                    &disabled,
                )
            }
            Provider::Antigravity => {
                let entries = self.inner.antigravity.live_command_entries();
                commands::discover_under_with_entries_and_disabled(
                    Provider::Antigravity,
                    home,
                    cwd,
                    &[],
                    &entries,
                    &HashSet::new(),
                )
            }
        }
    }

    pub async fn discover_commands_live(&self, provider: Provider, cwd: Option<&str>) -> Vec<SlashCommandInfo> {
        if provider == Provider::Codex && cwd.is_some_and(|c| !c.trim().is_empty()) {
            self.inner.codex.refresh_live_skills(cwd).await;
        }
        let mgr = self.clone();
        let cwd_owned = cwd.map(str::to_owned);
        tokio::task::spawn_blocking(move || mgr.discover_commands_for(provider, cwd_owned.as_deref()))
            .await
            .unwrap_or_default()
    }

    fn validate_attachments(&self, attachments: &[AttachmentRef]) -> Result<Vec<Attachment>> {
        validate_attachments(attachments)
    }

    pub(crate) fn require_write(&self) -> Result<()> {
        if matches!(self.remote_scope, Some(RemoteScope { write: false, .. })) { Err("permission_denied".into()) } else { Ok(()) }
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn workspace_home(&self) -> Option<&Path> {
        self.inner.workspace_home.as_deref()
    }

    #[cfg_attr(test, allow(dead_code))] // Standalone harness tests omit the relay module.
    pub(crate) fn relay_workspace(&self, cwd: &str) -> Option<String> {
        if cwd.trim().is_empty() { return None; }
        locate_cwd(Some(cwd.to_owned()), self.is_remote(), false, self.inner.workspace_home.as_deref()).ok()?.0
    }
    fn require_approvals(&self) -> Result<()> {
        if matches!(self.remote_scope, Some(RemoteScope { approvals: false, .. })) { Err("permission_denied".into()) } else { Ok(()) }
    }
    pub(crate) fn lacks_approvals(&self) -> bool { self.remote_scope.is_some_and(|s| !s.approvals) }

    fn pin_remote_defaults(&self, settings: &mut ProviderSettings) {
        if !self.lacks_approvals() { return; }
        match settings {
            ProviderSettings::Claude(s) => { s.permission_mode.get_or_insert_with(|| "default".into()); }
            ProviderSettings::Codex(s) => {
                s.approval_policy.get_or_insert_with(|| "on-request".into());
                s.sandbox_mode.get_or_insert_with(|| "workspace-write".into());
            }
            ProviderSettings::Antigravity(s) if matches!(s.mode.as_deref(), None | Some("" | "default")) => {
                s.mode = Some("plan".into());
            }
            ProviderSettings::Antigravity(_) => {}
        }
    }

    fn authorize_turn(&self, current: &ProviderSettings) -> Result<()> {
        if self.is_remote() && current.api_credit_account_id().is_some() { return Err("api_credit_mode_desktop_only".into()); }
        if self.lacks_approvals() && unattended(current) { return Err("approval_scope_required".into()); }
        Ok(())
    }

    fn authorize_settings(&self, current: Option<&ProviderSettings>, requested: &ProviderSettings) -> Result<()> {
        if self.is_remote() && requested.api_credit_account_id().is_some() { return Err("api_credit_mode_desktop_only".into()); }
        if !self.lacks_approvals() { return Ok(()); }
        if matches!(requested, ProviderSettings::Antigravity(_)) && unattended(requested) {
            return Err("approval_scope_required".into());
        }
        let allowed = match current { Some(c) => !loosens(c, requested), None => !unattended(requested) };
        if allowed { Ok(()) } else { Err("approval_scope_required".into()) }
    }

    fn visible(&self, thread: &ThreadRuntime) -> bool {
        !thread.closing && (!self.is_remote() || (thread.ready && thread.state.snapshot.thread.remote_shared))
    }

    pub fn may_resume(&self, provider: Provider, native: &str) -> bool {
        let threads = self.threads();
        if let Some(t) = threads.get(native) {
            let thread = &t.state.snapshot.thread;
            if !thread.detached_from_native || thread.native_resume_id.as_deref() == Some(native) {
                return (thread.provider == provider || owns_session(thread, provider, native)) && self.visible(t);
            }
        }
        let native = if provider == Provider::Codex { codex_thread_id(native) } else { native };
        !threads.values().any(|t| owns_session(&t.state.snapshot.thread, provider, native) && !self.visible(t))
    }

    pub fn mobile_alerts(&self) -> &Arc<mobile_alerts::MobileAlertBus> { &self.inner.mobile_alerts }

    pub fn alert_visible(&self, alert: &MobileAlert) -> bool {
        match &alert.target {
            MobileAlertTarget::Thread { thread_id, thread_epoch, approval_id } => self.threads().get(thread_id).is_some_and(|r| {
                r.ready && !r.closing && r.state.snapshot.thread.remote_shared
                    && thread_epoch.as_ref().is_none_or(|e| *e == r.state.snapshot.epoch)
                    && approval_id.as_ref().is_none_or(|id| r.state.snapshot.pending_approvals.iter().any(|a| a.approval_id == *id))
            }),
            MobileAlertTarget::Inbox => alert.session_id.as_deref().is_none_or(|id| {
                alert.provider.is_some_and(|provider| !self.has_native_session(provider, id, None))
            }),
            MobileAlertTarget::Quotas | MobileAlertTarget::Bots { .. } => true,
        }
    }

    pub fn snoozed_native_session(&self, provider: Provider, session_id: &str, resume: Option<&str>) -> bool {
        let raw = resume.unwrap_or(session_id);
        let native = if provider == Provider::Codex { codex_thread_id(raw) } else { raw };
        self.threads().values().any(|r| {
            let t = &r.state.snapshot.thread;
            ((t.provider == provider && !t.detached_from_native && t.thread_id == session_id) || owns_session(t, provider, native))
                && self.mobile_alerts().snoozes.muted(&t.thread_id)
        })
    }

    pub fn has_native_session(&self, provider: Provider, session_id: &str, resume: Option<&str>) -> bool {
        let raw = resume.unwrap_or(session_id);
        let native = if provider == Provider::Codex { codex_thread_id(raw) } else { raw };
        self.threads().values().any(|r| {
            let t = &r.state.snapshot.thread;
            (t.provider == provider && !t.detached_from_native && t.thread_id == session_id) || owns_session(t, provider, native)
        })
    }

    /// Only the current turn sends a completion. Idle chats and previous CLIs can run independently on disk.
    pub fn running_native_session(&self, provider: Provider, session_id: &str, resume: Option<&str>) -> bool {
        let raw = resume.unwrap_or(session_id);
        let native = if provider == Provider::Codex { codex_thread_id(raw) } else { raw };
        self.threads().values().any(|r| {
            let t = &r.state.snapshot.thread;
            // The built-in API agent keeps the CLI's resume ID without writing its transcript.
            t.active_turn_id.is_some() && t.provider == provider && !api_agent::enabled(&t.settings)
                && [session_id, native].into_iter().any(|id| t.thread_id == id || t.native_resume_id.as_deref() == Some(id))
        })
    }

    pub(crate) fn ensure_visible(&self, id: &str) -> Result<()> {
        if self.threads().get(id).is_some_and(|t| self.visible(t)) { Ok(()) } else { Err("thread_not_found".into()) }
    }

    fn cached_capabilities(&self, fresh: bool) -> Option<Vec<ProviderCapabilities>> {
        lock(&self.inner.capability_cache)
            .as_ref()
            .filter(|(at, _)| !fresh || at.elapsed() < Duration::from_secs(30))
            .map(|(_, caps)| caps.clone())
    }

    pub async fn probe_capabilities(&self) -> Vec<ProviderCapabilities> {
        if let Some(caps) = self.cached_capabilities(true) { return caps; }
        let _guard = self.inner.probing.lock().await;
        if let Some(caps) = self.cached_capabilities(true) { return caps; }
        self.refresh_capabilities(false).await
    }

    /// The phone's entire bootstrap times out in 20 seconds. As for Hello, let a slow probe
    /// finish in the background so the next poll can use its result.
    pub(crate) async fn bootstrap_capabilities(&self) -> Vec<ProviderCapabilities> {
        if let Some(caps) = self.cached_capabilities(true) { return caps; }
        let m = self.clone();
        let probe = tokio::spawn(async move { m.probe_capabilities().await });
        match timeout(ws::HELLO_BUDGET, probe).await {
            Ok(Ok(caps)) => caps,
            _ => self.cached_capabilities(false).unwrap_or_default(),
        }
    }

    pub async fn probe_capabilities_fresh(&self) -> Vec<ProviderCapabilities> {
        let _guard = self.inner.probing.lock().await;
        self.refresh_capabilities(true).await
    }

    /// `force` re-runs live model discovery (e.g. Claude's `initialize` probe) even when a recent result is cached.
    async fn refresh_capabilities(&self, force: bool) -> Vec<ProviderCapabilities> {
        // Before the read guard: retiring an outdated app-server needs `lifecycle` exclusively.
        self.inner.codex.retire_if_updated(self).await;
        let _guard = self.inner.codex.lifecycle.read().await;
        let (cx, cl, agy) = tokio::join!(
            self.inner.codex.probe_with_force(self, force),
            self.inner.claude.probe(self.inner.workspace_home.clone(), force),
            self.inner.antigravity.probe(self.inner.workspace_home.clone()),
        );
        let caps = vec![cx, cl, agy];
        *lock(&self.inner.capability_cache) = Some((Instant::now(), caps.clone()));
        caps
    }

    pub fn list_threads(&self) -> Vec<HarnessThreadSummary> {
        let mut list: Vec<_> = self.threads().values()
            .filter(|t| t.ready && self.visible(t))
            .map(|t| self.project_summary(t.state.snapshot.thread.clone()))
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }

    pub fn get_snapshot(&self, id: &str) -> Option<ThreadSnapshot> {
        self.threads().get(id).filter(|t| self.visible(t)).map(|t| {
            let mut snap = t.state.snapshot.clone();
            snap.thread = self.project_summary(snap.thread);
            if self.is_remote() {
                sanitize_remote_snapshot(&mut snap);
            }
            snap
        })
    }

    fn project_summary(&self, mut thread: HarnessThreadSummary) -> HarnessThreadSummary {
        if self.is_remote() { mask_account_label(&mut thread); }
        thread
    }

    fn summary(&self, id: &str) -> Result<HarnessThreadSummary> {
        self.threads().get(id).filter(|r| self.visible(r)).map(|r| r.state.snapshot.thread.clone()).ok_or_else(|| "thread_not_found".into())
    }

    pub fn thread_snooze(&self, id: &str, change: Option<(&str, u16, i64)>) -> Result<i64> {
        let thread = self.summary(id)?;
        let reminders = &self.mobile_alerts().snoozes;
        let Some((epoch, minutes, expected)) = change else { return Ok(reminders.until(id)); };
        self.require_write()?;
        if thread.epoch != epoch { return Err("snooze_changed".into()); }
        if minutes != 0 && !self.mobile_alerts().session_done_enabled() {
            return Err("session_notifications_disabled".into());
        }
        reminders.update(id, minutes, expected)
    }

    pub fn deliver_session_reminders(&self) {
        self.deliver_session_reminders_with(host::notify);
    }

    fn deliver_session_reminders_with(&self, mut notify: impl FnMut(&str, &str, &str)) {
        let bus = self.mobile_alerts();
        // Claiming removes the persisted deadline. Keep pending reminders
        // available for cancellation or delivery when notifications resume.
        if !bus.session_done_enabled() { return; }
        for id in bus.snoozes.claim_due(chrono::Utc::now().timestamp_millis()) {
            let Ok(thread) = self.summary(&id) else { continue; };
            if !bus.session_done_enabled() || bus.snoozes.muted(&id) { continue; }
            let title = "세션 리마인더";
            let body = "나중에 보기로 한 대화를 확인하세요.";
            notify(title, body, &format!("open_thread:{id}"));
            if thread.remote_shared {
                bus.publish(chat_protocol::MobileAlertCategory::SessionDone, Some(thread.provider), title, body,
                    chat_protocol::MobileAlertTarget::Thread { thread_id: id, thread_epoch: Some(thread.epoch), approval_id: None });
            }
        }
    }

    pub fn set_remote_shared(&self, id: &str, shared: bool) -> Result<HarnessThreadSummary> {
        if self.is_remote() { return Err("forbidden".into()); }
        self.modify_summary(id, |t| t.remote_shared = shared);
        self.summary(id)
    }

    pub fn dismiss_interrupted(&self, id: &str) -> Result<HarnessThreadSummary> {
        self.require_write()?;
        self.ensure_visible(id)?;
        self.modify_summary(id, |t| {
            t.interrupted_reason = None;
            if matches!(t.last_error.as_deref(), Some("interrupted_by_restart" | "transport_closed")) {
                t.last_error = None;
            }
        });
        self.summary(id).map(|t| self.project_summary(t))
    }

    fn pipe(&self, id: &str) -> Result<Arc<Pipe>> {
        let generation = self.threads().get(id).filter(|t| self.visible(t)).ok_or("thread_not_found")?.generation.clone();
        lock(&self.inner.children).get(&generation).filter(|p| p.alive()).cloned().ok_or_else(|| "transport_closed".into())
    }

    fn native_id(&self, id: &str) -> Option<String> {
        let threads = self.threads();
        let r = threads.get(id)?;
        if r.native_unstarted { return None; }
        r.state.snapshot.thread.native_resume_id.clone()
    }

    fn generation(&self, id: &str) -> Result<String> {
        self.threads().get(id).filter(|r| !r.closing).map(|r| r.generation.clone()).ok_or_else(|| "thread_not_found".into())
    }

    fn replace_generation(&self, id: &str, previous: &str, p: &Pipe) -> bool {
        let mut threads = self.threads_mut();
        let Some(r) = threads.get_mut(id).filter(|r| !r.closing && r.generation == previous) else { return false };
        r.generation = p.generation.clone();
        true
    }

    fn bind(&self, id: &str, p: &Pipe, native: Option<String>) -> bool {
        let mut threads = self.threads_mut();
        let accepted = threads.get(id).is_some_and(|r| {
            !r.closing && r.generation == p.generation
                && !threads.iter().any(|(oid, o)| {
                    oid != id && native.as_deref().is_some_and(|n| owns_session(&o.state.snapshot.thread, r.state.snapshot.thread.provider, n))
                })
        });
        if !accepted {
            p.stop.send_replace(true);
            return false;
        }
        let Some(r) = threads.get_mut(id).filter(|_| native.is_some()) else { return true };
        let changed = r.state.snapshot.thread.native_resume_id != native;
        r.state.snapshot.thread.native_resume_id = native;
        drop(threads);
        if changed { self.modify_summary(id, |_| {}); }
        true
    }

    fn belongs(&self, id: &str, p: &Pipe) -> bool {
        self.threads().get(id).is_some_and(|r| r.generation == p.generation)
    }

    #[allow(dead_code)]
    pub fn subscribe_thread(&self, id: &str) -> Option<broadcast::Receiver<HarnessEvent>> {
        self.threads().get(id).filter(|r| self.visible(r)).map(|r| {
            if self.is_remote() {
                r.remote_events.get_or_init(|| broadcast::channel(HISTORY).0).subscribe()
            } else {
                r.events.get_or_init(|| broadcast::channel(HISTORY).0).subscribe()
            }
        })
    }

    pub(super) fn subscribe_wire(&self, id: &str) -> Option<broadcast::Receiver<WireEvent>> {
        self.threads().get(id).filter(|r| self.visible(r)).map(|r| {
            if self.is_remote() {
                r.remote_ws_events.get_or_init(|| broadcast::channel(HISTORY).0).subscribe()
            } else {
                r.ws_events.get_or_init(|| broadcast::channel(HISTORY).0).subscribe()
            }
        })
    }

    #[allow(dead_code)]
    pub fn replay_since(&self, id: &str, epoch: Option<&str>, after_seq: u64) -> ReplayResult {
        self.replay(id, epoch, after_seq, true)
    }

    /// `collect: false` only checks that the cursor is still replayable and returns no events.
    #[optimize(speed)]
    fn replay(&self, id: &str, epoch: Option<&str>, after_seq: u64, collect: bool) -> ReplayResult {
        let shared: Vec<Arc<HarnessEvent>> = {
            let threads = self.threads();
            let Some(r) = threads.get(id).filter(|r| self.visible(r)) else { return ReplayResult::NotFound };
            let earliest = r.history.front().map_or(r.state.last_seq().saturating_add(1), |e| e.seq);
            if epoch.is_some_and(|ep| ep != r.state.snapshot.epoch)
                || after_seq.saturating_add(1) < earliest
                || after_seq > r.state.last_seq()
            {
                return ReplayResult::HistoryExpired { epoch: r.state.snapshot.epoch.clone(), earliest_seq: earliest };
            }
            if !collect { return ReplayResult::Events(Vec::new()); }
            let start = r.history.partition_point(|e| e.seq <= after_seq);
            r.history.range(start..).cloned().collect()
        };
        ReplayResult::Events(
            shared.into_iter().map(|event| {
                let mut ev = Arc::unwrap_or_clone(event);
                if self.is_remote() { mask_event_account_label(&mut ev); }
                ev
            }).collect(),
        )
    }

    pub fn publish_event(&self, id: &str, turn: Option<&str>, payload: Payload) {
        self.publish(id, turn, |_| Some(payload))
    }

    fn recover_codex_prompt(&self, id: &str, turn: Option<&str>) {
        self.publish(id, turn, |r| {
            let pending = r.pending_codex_attachments.as_mut()?;
            if pending.item_id.is_some() || turn.zip(pending.turn_id.as_deref()).is_some_and(|(t, expected)| t != expected) { return None; }
            if pending.turn_id.is_none() { pending.turn_id = turn.map(str::to_owned); }
            let turn_id = pending.turn_id.as_deref()?;
            let mut user = item(uid(), Some(turn_id), ChatItemKind::Message, json!({"unconfirmed_echo":true}));
            user.role = ChatRole::User;
            user.text = std::mem::take(&mut pending.prompt);
            Some(Payload::ItemUpserted { item: user })
        });
    }

    #[optimize(speed)]
    fn publish(&self, id: &str, turn: Option<&str>, make: impl FnOnce(&mut ThreadRuntime) -> Option<Payload>) {
        let _order = lock(&self.inner.publication);
        let (mut finished, mut retired) = (None, false);
        let listed;
        let (local_tx, remote_tx, ws_tx, remote_ws_tx, epoch_arc, tid_arc, event, should_persist) = {
            let mut threads = self.threads_mut();
            let Some(r) = threads.get_mut(id) else { return };
            let Some(mut payload) = make(r) else { return };
            let item_id = match &payload {
                Payload::ItemUpserted { item } => Some(&item.id),
                Payload::TextDelta { item_id, .. } | Payload::CommandOutputDelta { item_id, .. } | Payload::ReasoningDelta { item_id, .. } => Some(item_id),
                _ => None,
            }.cloned();
            if let Payload::ItemUpserted { item } = &mut payload && item.role == ChatRole::User {
                let mut text = item.text.as_str();
                let matched_pending = if r.pending_codex_attachments.as_ref().is_some_and(|p| p.item_id.as_deref() == Some(item.id.as_str())) {
                    r.pending_codex_attachments.as_mut()
                } else if let Some(idx) = r.pending_codex_steer_attachments.iter().position(|p| p.item_id.as_deref() == Some(item.id.as_str())) {
                    r.pending_codex_steer_attachments.get_mut(idx)
                } else if let Some(idx) = r.pending_codex_steer_attachments.iter().position(|p| {
                    p.item_id.is_none()
                        && p.turn_id.as_deref().is_some_and(|att_turn| turn == Some(att_turn) || item.turn_id.as_deref() == Some(att_turn))
                        && text.ends_with(&p.prompt)
                }) {
                    r.pending_codex_steer_attachments.get_mut(idx)
                } else if r.pending_codex_attachments.as_ref().is_some_and(|p| {
                    p.item_id.is_none()
                        && p.turn_id.as_deref().is_some_and(|att_turn| turn == Some(att_turn) || item.turn_id.as_deref() == Some(att_turn))
                        && (r.pending_codex_steer_attachments.is_empty() || text.ends_with(&p.prompt))
                }) {
                    r.pending_codex_attachments.as_mut()
                } else {
                    r.pending_codex_steer_attachments.iter_mut().find(|p| {
                        p.item_id.is_none()
                            && p.turn_id.as_deref().is_some_and(|att_turn| turn == Some(att_turn) || item.turn_id.as_deref() == Some(att_turn))
                    })
                };
                if let Some(pending) = matched_pending {
                    pending.item_id.get_or_insert_with(|| item.id.clone());
                    if pending.metadata["attachments"].is_array() && let Some(obj) = item.metadata.as_object_mut() {
                        obj.insert("attachments".into(), pending.metadata["attachments"].clone());
                    } else if pending.metadata["attachments"].is_array() {
                        item.metadata = pending.metadata.clone();
                    }
                    // Codex echoes non-image notes before the handover and the user's text.
                    text = text.strip_prefix(pending.notes.as_str()).unwrap_or(text);
                }
                if let Some(sent) = &r.sent_preamble { text = text.strip_prefix(sent.as_str()).unwrap_or(text); }
                // A steer has its own user item in the same turn.
                if r.state.snapshot.items.iter().rev().any(|i| i.role == ChatRole::User && i.turn_id == item.turn_id
                    && i.metadata["unconfirmed_echo"] == true && (i.text == text
                        || text.starts_with(ATTACHED) && text.ends_with(&i.text))) { return; }
                if text.len() != item.text.len() { item.text = text.to_owned(); }
            }
            match &payload {
                Payload::TurnStarted { turn_id, .. } => {
                    if r.last_started.as_ref() == Some(turn_id) { return; }
                    if matches!(r.state.snapshot.thread.provider, Provider::Codex | Provider::Antigravity)
                        && !api_agent::enabled(&r.state.snapshot.thread.settings)
                    {
                        r.native_unstarted = false;
                        if r.preamble.is_none() { r.waiting_for_prompt = false; }
                    }
                    r.agy_stream = Default::default();
                    if let Some(pending) = &mut r.pending_codex_attachments { pending.turn_id.get_or_insert_with(|| turn_id.clone()); }
                    r.last_started = Some(turn_id.clone());
                    self.note_login_turn(r, None);
                    r.turn_clock = Some((turn_id.clone(), Instant::now()));
                }
                Payload::TurnCompleted { turn_id, status, .. } => {
                    if r.pending_codex_attachments.as_ref().is_some_and(|a| a.turn_id.as_ref() == Some(turn_id)) {
                        r.pending_codex_attachments = None;
                    }
                    r.pending_codex_steer_attachments.retain(|a| a.turn_id.as_ref() != Some(turn_id));
                    let thread = &r.state.snapshot.thread;
                    if let Some((_, started)) = r.turn_clock.take_if(|(run, _)| run == turn_id)
                        && status == "completed" && started.elapsed() >= LONG_TURN
                    {
                        finished = Some((thread.provider, thread.title.clone()));
                    }
                    let current = thread.active_turn_id.as_ref().is_none_or(|a| a == turn_id);
                    if current {
                        retired = thread.provider != Provider::Codex
                            && lock(&self.inner.children).get(&r.generation).is_some_and(|p| p.old_login());
                        r.last_started = Some(turn_id.clone());
                    }
                    for a in &r.state.snapshot.pending_approvals {
                        let own = a.turn_id.as_ref() == Some(turn_id);
                        if (own || (current && a.turn_id.is_none()))
                            && let Some(p) = lock(&self.inner.approvals.pending).remove(&a.approval_id)
                            && own
                        {
                            p.cancelled.store(true, Ordering::Release);
                        }
                    }
                }
                _ => {}
            }
            let event = Arc::new(HarnessEvent {
                v: PROTOCOL_VERSION,
                epoch: r.state.snapshot.epoch.clone(),
                seq: r.state.last_seq() + 1,
                thread_id: id.into(),
                provider: r.state.snapshot.thread.provider,
                turn_id: turn.map(str::to_owned),
                item_id,
                // A provider-wide change must not move every idle chat to the top of the list.
                timestamp: if matches!(&payload, Payload::RateLimitUpdated { rate_limit } if rate_limit.status == "account_switched") {
                    r.state.snapshot.thread.updated_at.clone()
                } else { now() },
                payload,
            });
            if !r.closing {
                self.mobile_alerts().publish_thread_event(&r.state.snapshot.thread, &mut r.alerted_turns, &event.payload);
            }
            let was_shared = r.state.snapshot.thread.remote_shared;
            r.state.apply_event_ref(&event);
            listed = r.ready && !r.closing && (was_shared || r.state.snapshot.thread.remote_shared)
                && matches!(&event.payload, Payload::ThreadUpdated { .. } | Payload::TurnStarted { .. } | Payload::TurnCompleted { .. }
                    | Payload::ApprovalOpened { .. } | Payload::ApprovalResolved { .. });
            r.last_activity = Instant::now();
            // Deltas reach disk with the next non-delta event or the shutdown flush, not with a rewrite of their own.
            let is_delta = matches!(&event.payload, Payload::TextDelta { .. } | Payload::ReasoningDelta { .. } | Payload::CommandOutputDelta { .. });
            let should_persist = r.ready && !r.closing && !is_delta;
            if r.history.len() == HISTORY { r.history.pop_front(); }
            r.history.push_back(event.clone());
            let local_tx = r.events.get().filter(|t| t.receiver_count() > 0).cloned();
            let remote_tx = r.remote_events.get().filter(|t| t.receiver_count() > 0).cloned();
            let ws_tx = r.ws_events.get().filter(|t| t.receiver_count() > 0).cloned();
            let remote_ws_tx = r.remote_ws_events.get().filter(|t| t.receiver_count() > 0).cloned();
            (local_tx, remote_tx, ws_tx, remote_ws_tx, r.epoch_arc.clone(), r.thread_id_arc.clone(), event, should_persist)
        };
        if ws_tx.is_some() || remote_ws_tx.is_some() {
            let unshared = matches!(&event.payload, Payload::ThreadUpdated { thread } if !thread.remote_shared);
            let needs_mask = matches!(&event.payload, Payload::ThreadUpdated { thread } if thread.api_credit_route.is_some())
                || matches!(&event.payload, Payload::ItemUpserted { item } if item_has_attachment_paths(item));
            let local_frame = (ws_tx.is_some() || (remote_ws_tx.is_some() && !needs_mask))
                .then(|| serde_json::to_string(&WsEventFrame { op: "event", event: &event }).ok().map(Utf8Bytes::from))
                .flatten();
            if let (Some(tx), Some(frame)) = (ws_tx, local_frame.as_ref()) {
                let _ = tx.send(WireEvent { seq: event.seq, epoch: epoch_arc.clone(), thread_id: tid_arc.clone(), unshared, frame: frame.clone() });
            }
            if let Some(tx) = remote_ws_tx {
                let frame = if needs_mask {
                    let mut masked = HarnessEvent::clone(&event);
                    mask_event_account_label(&mut masked);
                    serde_json::to_string(&WsEventFrame { op: "event", event: &masked }).ok().map(Utf8Bytes::from)
                } else {
                    local_frame
                };
                if let Some(frame) = frame {
                    let _ = tx.send(WireEvent { seq: event.seq, epoch: epoch_arc, thread_id: tid_arc, unshared, frame });
                }
            }
        }
        if let Some(tx) = remote_tx {
            let mut masked = HarnessEvent::clone(&event);
            mask_event_account_label(&mut masked);
            let _ = tx.send(masked);
        }
        if let Some(tx) = local_tx { let _ = tx.send(HarnessEvent::clone(&event)); }
        drop(_order);
        self.roster_changed(listed);
        if should_persist {
            self.schedule_persist();
        }
        if retired { self.queue_stale_close(id); }
        if let Some((provider, title)) = finished && self.mobile_alerts().session_done_enabled() && !self.mobile_alerts().snoozes.muted(id) {
            host::notify(&completion_title(provider), &clip(&title, 120), &format!("open_thread:{id}"));
        }
    }

    fn modify_summary(&self, id: &str, f: impl FnOnce(&mut HarnessThreadSummary)) {
        self.publish(id, None, |r| {
            let mut thread = r.state.snapshot.thread.clone();
            f(&mut thread);
            thread.updated_at = now();
            Some(Payload::ThreadUpdated { thread })
        })
    }

    #[cfg(test)]
    fn insert(&self, thread: HarnessThreadSummary, generation: String) -> Result<()> {
        self.insert_with_source(thread, generation, None).map(|_| ())
    }

    fn source_shared(threads: &HashMap<String, ThreadRuntime>, source: &HarnessThreadSummary) -> bool {
        // A reopened chat may reuse the same ID with a different sharing setting.
        let live = threads.get(&source.thread_id).filter(|r| !r.closing && r.state.snapshot.epoch == source.epoch);
        live.map_or(source.remote_shared, |r| r.state.snapshot.thread.remote_shared)
    }

    fn insert_with_source(
        &self, mut thread: HarnessThreadSummary, generation: String, source: Option<&HarnessThreadSummary>,
    ) -> Result<HarnessThreadSummary> {
        let mut threads = self.threads_mut();
        if self.inner.closed.load(Ordering::Acquire) { return Err("shutdown".into()); }
        if threads.contains_key(&thread.thread_id) || threads.values().any(|r| {
            thread.native_resume_id.as_deref().is_some_and(|n| owns_session(&r.state.snapshot.thread, thread.provider, n))
        }) {
            return Err("thread_already_open".into());
        }
        if let Some(source) = source { thread.remote_shared &= Self::source_shared(&threads, source); }
        let codex_applied = match &thread.settings { ProviderSettings::Codex(s) => Some(s.clone()), _ => None };
        let epoch_arc: Arc<str> = Arc::from(thread.epoch.as_str());
        let thread_id_arc: Arc<str> = Arc::from(thread.thread_id.as_str());
        threads.insert(thread.thread_id.clone(), ThreadRuntime {
            native_history: Default::default(),
            native_cancel: None,
            ready: false,
            closing: false,
            state: OrderedThreadState::from_snapshot(ThreadSnapshot {
                epoch: thread.epoch.clone(), thread: thread.clone(), seq: 0, items: vec![], pending_approvals: vec![],
                latest_plan: vec![], latest_diff: None, token_usage: None, rate_limit: None, account_switched: false,
            }),
            history: VecDeque::new(),
            events: OnceLock::new(),
            remote_events: OnceLock::new(),
            ws_events: OnceLock::new(),
            remote_ws_events: OnceLock::new(),
            epoch_arc,
            thread_id_arc,
            commands: Commands::default(),
            jobs: OnceLock::new(),
            launch_lock: Arc::default(),
            generation,
            login_turn: None, last_started: None,
            codex_applied,
            pending_codex_attachments: None,
            pending_codex_steer_attachments: VecDeque::new(),
            codex_settling: None,
            codex_settled: VecDeque::new(),
            agy_stream: Default::default(),
            last_activity: Instant::now(),
            preamble: None,
            waiting_for_prompt: false,
            native_unstarted: false,
            sent_preamble: None,
            turn_clock: None,
            alerted_turns: HashSet::new(),
        });
        Ok(thread)
    }

    async fn dispatch<F>(&self, id: &str, cmd: &str, args: Value, job: F) -> Result<Receipt>
    where
        F: Future<Output = Result<Receipt>> + Send + 'static,
    {
        let fingerprint = args.to_string();
        // A thread command (notably fork) is one operation across devices.
        // Recheck visibility on replay instead of creating another child on a different device.
        let key = if args[0] == "command" { receipts::thread_command_key(cmd) } else { self.command_key(cmd) };
        let ticket = match args[0].as_str() {
            Some("send" | "steer") => self.reservation(&key, Some(id), &fingerprint),
            Some("command") if matches!(args[1].as_str(), Some("fork" | "side" | "compact" | "review")) =>
                self.reservation(&key, Some(id), &fingerprint),
            _ => None,
        };
        let rx = {
            let mut threads = self.threads_mut();
            let r = threads.get_mut(id).filter(|r| self.visible(r)).ok_or("thread_not_found")?;
            if !r.ready { return Err("thread_initializing".into()); }
            let (rx, tx) = r.commands.reserve(&key, fingerprint)?;
            if let Some(tx) = tx {
                let (m, tid, epoch) = (self.clone(), id.to_owned(), r.state.snapshot.epoch.clone());
                if r.job_tx().try_send(Box::pin(async move {
                    let res = match m.summary(&tid) {
                        Ok(t) if t.epoch == epoch => m.recorded(ticket, job).await,
                        Ok(_) => Err("thread_not_found".into()),
                        Err(e) => Err(e),
                    };
                    tx.send_replace(Some(res));
                })).is_err() {
                    r.commands.release(&key);
                    return Err("command_queue_full".into());
                }
            }
            rx
        };
        let res = receipt(rx).await?;
        self.ensure_visible(id)?;
        Ok(res)
    }

    pub async fn create_thread(
        &self, provider: Provider, cwd: Option<String>, resume_id: Option<String>,
        settings: Option<ProviderSettings>, initial_prompt: Option<String>, command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        self.create_thread_with_worktree(provider, cwd, resume_id, None, settings, initial_prompt, false, command_id).await
    }

    #[allow(dead_code, clippy::too_many_arguments)]
    pub async fn create_thread_ext(
        &self, provider: Provider, cwd: Option<String>, resume_id: Option<String>, continue_from: Option<ContinueFrom>,
        settings: Option<ProviderSettings>, initial_prompt: Option<String>, command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        self.create_thread_with_worktree(provider, cwd, resume_id, continue_from, settings, initial_prompt, false, command_id).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_thread_with_worktree(
        &self, provider: Provider, cwd: Option<String>, resume_id: Option<String>, continue_from: Option<ContinueFrom>,
        settings: Option<ProviderSettings>, initial_prompt: Option<String>, create_worktree: bool, command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        // Phone forks have no wait_for_prompt flag. Only a side question starts a turn.
        let wait_for_prompt = continue_from.is_some() && initial_prompt.as_ref().is_none_or(|p| p.trim().is_empty());
        let initial_prompt = initial_prompt.filter(|_| !wait_for_prompt);
        self.create_thread_from(CreateThreadReq {
            provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree,
            command_id: Some(command_id.to_owned()), wait_for_prompt, fork: wait_for_prompt,
        }).await
    }

    pub async fn create_thread_from(&self, req: CreateThreadReq) -> Result<HarnessThreadSummary> {
        self.create_with_metadata(req, None, true, false).await
    }

    /// A relay starts with only the reviewed prompt. Resuming or seeding history
    /// here would silently include content excluded from the handoff.
    #[cfg_attr(test, allow(dead_code))]
    pub async fn create_relay_thread(
        &self, req: CreateThreadReq, parent_thread_id: Option<String>, remote_shared: bool,
    ) -> Result<HarnessThreadSummary> {
        if req.resume_id.is_some() || req.continue_from.is_some() { return Err("invalid_relay_source".into()); }
        if self.is_remote() {
            if !remote_shared { return Err("permission_denied".into()); }
            if let Some(id) = parent_thread_id.as_deref() { self.ensure_visible(id)?; }
        }
        self.create_with_metadata(req, parent_thread_id, remote_shared, false).await
    }

    async fn create_with_metadata(
        &self, req: CreateThreadReq, parent_thread_id: Option<String>, remote_shared: bool, ephemeral: bool,
    ) -> Result<HarnessThreadSummary> {
        self.require_write()?;
        let CreateThreadReq { provider, cwd, resume_id, continue_from, settings, initial_prompt, create_worktree, command_id, wait_for_prompt, fork } = req;
        let track = command_id.is_some() && !ephemeral;
        let command_id = self.command_key(&command_id.unwrap_or_else(uid));
        let mut settings = settings.unwrap_or_else(|| ProviderSettings::default_for(provider));
        self.pin_remote_defaults(&mut settings);
        if settings.provider() != provider { return Err("settings_provider_mismatch".into()); }
        if api_agent::enabled(&settings) && resume_id.is_some() {
            self.authorize_settings(None, &settings)?;
            return Err("native_resume_unsupported_in_api_mode".into());
        }
        let resume_id = resume_id.filter(|_| continue_from.is_none());
        if [resume_id.as_deref(), continue_from.as_ref().map(|f| f.session_id.as_str())]
            .into_iter().flatten().any(|id| !valid_resume_id(id))
        {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&settings)?;
        self.authorize_settings(None, &settings)?;
        let past = resume_id.is_some() || continue_from.is_some();
        let native = resume_id.as_deref().map(|id| if provider == Provider::Codex { codex_thread_id(id) } else { id });
        if native.is_some_and(|n| !self.may_resume(provider, n))
            || continue_from.as_ref().is_some_and(|f| !self.may_resume(f.provider, &f.session_id))
        {
            return Err("thread_not_found".into());
        }
        let cwd = if api_agent::enabled(&settings) {
            Some(api_agent::workspace_async(cwd).await?.into_os_string().into_string().map_err(|_| "workspace_required")?)
        } else {
            cwd.filter(|d| !d.trim().is_empty())
        };
        let (cwd, moved) = if cwd.is_none() && native.is_some() {
            (None, false)
        } else {
            locate_cwd(cwd, self.is_remote(), past, self.inner.workspace_home.as_deref())?
        };
        let isolate = create_worktree && resume_id.is_none();
        let scope = self.remote_scope.map(|s| (s.write, s.approvals));
        let args = json!([scope, provider, cwd, native, continue_from, settings, initial_prompt, isolate, parent_thread_id, remote_shared, wait_for_prompt, fork]).to_string();
        let ticket = if track { self.reservation(&command_id, None, &args) } else { None };
        let (rx, tx) = lock(&self.inner.global_commands).reserve(&command_id, args)?;
        if let Some(tx) = tx {
            let m = self.clone();
            let mut new = NewThread {
                cwd, resume: resume_id, moved, continue_from, settings, prompt: initial_prompt, wait_for_prompt, fork, parent_thread_id, remote_shared,
            };
            tokio::spawn(async move {
                let mut made = None;
                let res = m.recorded(ticket, async {
                    if isolate {
                        let (path, root) = isolated_cwd(new.cwd.take(), new.prompt.clone()).await?;
                        made = Some(root);
                        new.cwd = if m.is_remote() {
                            locate_cwd(Some(path), true, false, m.inner.workspace_home.as_deref())?.0
                        } else {
                            Some(path)
                        };
                    }
                    m.create(new, ephemeral).await.map(Box::new).map(Receipt::Created)
                }).await;
                if let (Err(_), Some(path)) = (&res, made) {
                    let _ = tokio::task::spawn_blocking(move || worktree::remove_worktree(&path)).await;
                }
                tx.send_replace(Some(res));
            });
        }
        match receipt(rx).await? {
            Receipt::Created(t) => {
                if self.summary(&t.thread_id)?.epoch != t.epoch { return Err("thread_not_found".into()); }
                Ok(self.project_summary(*t))
            }
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn archived(provider: Provider, id: &str) -> Option<host::PriorSession> {
        let id = id.to_owned();
        timeout(ARCHIVE_TIMEOUT, tokio::task::spawn_blocking(move || host::session(provider, &id))).await.ok()?.ok()?
    }

    async fn continuation_source(&self, from: &ContinueFrom) -> Result<(host::PriorSession, Option<HarnessThreadSummary>)> {
        if let Some(r) = self.threads().get(&from.session_id) {
            let snap = &r.state.snapshot;
            if !self.visible(r) || snap.thread.provider != from.provider { return Err("thread_not_found".into()); }
            return Ok((prior_from_snapshot(snap), Some(snap.thread.clone())));
        }
        let prior = Self::archived(from.provider, &from.session_id).await;
        if !self.may_resume(from.provider, &from.session_id) { return Err("thread_not_found".into()); }
        Ok((prior.ok_or("session_unavailable")?, None))
    }

    fn seed_history(&self, id: &str, prior: &host::PriorSession) {
        if let Some(r) = self.threads_mut().get_mut(id)
            && api_agent::enabled(&r.state.snapshot.thread.settings)
        {
            r.native_history.seed(r.state.snapshot.thread.provider, prior.messages.iter().map(|(u, t, _)| (*u, t.as_str())));
        }
        for (n, (user, text, timestamp)) in prior.messages.iter().filter(|(_, t, _)| !t.trim().is_empty()).enumerate() {
            let mut i = item(format!("hist:{n}"), None, ChatItemKind::Message, Value::Null);
            if *user { i.role = ChatRole::User; }
            if let Some(ts) = timestamp && chrono::DateTime::parse_from_rfc3339(ts).is_ok() { i.timestamp.clone_from(ts); }
            i.text = text.clone();
            i.status = Some("completed".into());
            self.publish_event(id, None, Payload::ItemUpserted { item: i });
        }
    }

    async fn launch_cli(&self, id: &str, cwd: Option<&str>, resume: Option<&str>, settings: &ProviderSettings) -> Result<()> {
        match settings {
            ProviderSettings::Claude(s) => self.inner.claude.launch(self, id, cwd, resume, s).await,
            ProviderSettings::Antigravity(s) => self.inner.antigravity.launch(self, id, cwd, resume, s).await,
            ProviderSettings::Codex(_) => Err("unsupported_provider".into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new_summary(
        thread_id: String, native_resume_id: Option<String>, provider: Provider, title: String,
        cwd: Option<String>, settings: ProviderSettings, model: Option<String>, remote_shared: bool,
    ) -> HarnessThreadSummary {
        HarnessThreadSummary {
            checkout_root: cwd.as_deref().and_then(worktree::checkout_root),
            thread_id, native_resume_id, provider, title, cwd, status: ThreadRunStatus::Idle,
            active_turn_id: None, settings, pending_approval_count: 0, epoch: uid(), last_seq: 0,
            last_completed_seq: None, last_completed_turn_id: None, updated_at: now(), model, last_error: None, remote_shared,
            api_credit_route: None, parent_thread_id: None, interrupted_reason: None,
            native_synced_at: None, native_synced_message_count: None, detached_from_native: false,
            cli_sessions: vec![],
        }
    }

    async fn create(&self, new: NewThread, ephemeral: bool) -> Result<HarnessThreadSummary> {
        if self.inner.closed.load(Ordering::Acquire) { return Err("shutdown".into()); }
        let NewThread { mut cwd, resume, mut moved, continue_from, mut settings, prompt, wait_for_prompt, fork, parent_thread_id, remote_shared } = new;
        let mut prompt = prompt.filter(|p| !p.trim().is_empty());
        let provider = settings.provider();
        let recover_cwd = cwd.is_none() && resume.is_some();
        let mut reopened = None;
        if let Some(archive_id) = resume.as_deref().filter(|_| recover_cwd) {
            reopened = Self::archived(provider, archive_id).await;
            (cwd, moved) = locate_cwd(reopened.as_ref().and_then(|p| p.cwd.clone()), self.is_remote(), true, self.inner.workspace_home.as_deref())?;
            if !self.may_resume(provider, archive_id) { return Err("thread_not_found".into()); }
        }
        let (mut prior, mut preamble, mut source) = (None, None, None);
        if let Some(from) = &continue_from {
            let (earlier, live) = self.continuation_source(from).await?;
            source = live;
            preamble = Some(continuation_preamble(from.provider, &earlier));
            if !wait_for_prompt { prompt.get_or_insert_with(|| CONTINUE_PROMPT.into()); }
            prior = Some(earlier);
        }
        let native_api = api_agent::enabled(&settings);
        if provider == Provider::Codex && !native_api { self.inner.codex.retire_if_updated(self).await; }
        let (mut id, mut generation, mut native, mut model, mut history) = (uid(), uid(), resume.clone(), settings.model().map(str::to_owned), Value::Null);
        let codex_guard = if provider == Provider::Codex && !native_api { Some(self.inner.codex.lifecycle.read().await) } else { None };
        let create_guard = if provider == Provider::Codex && !native_api { Some(self.inner.codex_create.lock().await) } else { None };
        if !native_api && let ProviderSettings::Codex(s) = &mut settings {
            let resume = resume.as_deref().map(codex_thread_id);
            // Reject duplicate resumes before thread/resume can attach a second event
            // stream or change settings on an already running, aliased conversation.
            if let Some(id) = resume {
                let threads = self.threads();
                if threads.contains_key(id) || threads.values().any(|r| owns_session(&r.state.snapshot.thread, provider, id)) {
                    return Err("thread_already_open".into());
                }
            }
            let p = self.inner.codex.connection(self).await?;
            if resume.is_some_and(|id| lock(&p.codex_aliases).values().any(|native| native == id)) {
                return Err("thread_already_open".into());
            }
            let result = codex::open(self, &p, cwd.as_deref(), resume, None, s, ephemeral).await?;
            if resume.is_none() { codex::hydrate_started(&result, s); }
            id = string(&result["thread"], "id").ok_or("missing thread.id")?;
            history = result["thread"]["turns"].clone();
            model = string(&result, "model").or(model);
            native = Some(id.clone());
            generation = p.generation.clone();
        }
        let titled = |p: Option<&host::PriorSession>| p.map(|p| clip(&p.title, 80)).filter(|t| !t.is_empty());
        // A resumed session keeps its own name, which is known only once it is open.
        let title = titled(prior.as_ref())
            .or_else(|| prompt.as_deref().filter(|_| resume.is_none()).map(|s| s.chars().take(80).collect()))
            .unwrap_or_else(|| provider.display_name().into());
        let title = if fork && prior.is_some() && !ephemeral { fork_title(&title) } else { title };
        let mut thread = Self::new_summary(id.clone(), native, provider, title, cwd.clone(), settings.clone(), model, remote_shared);
        thread.parent_thread_id = parent_thread_id;
        let remote_parent = thread.parent_thread_id.clone().filter(|_| self.is_remote());
        let epoch = thread.epoch.clone();
        let thread = self.insert_with_source(thread, generation, source.as_ref())?;
        let recheck = source.as_ref().filter(|_| thread.remote_shared && !native_api && provider != Provider::Codex);
        if ephemeral { self.inner.codex.note_ephemeral(&id); }
        drop(create_guard);
        self.publish_event(&id, None, Payload::ThreadUpdated { thread });
        let cwd = cwd.as_deref();
        let launched = match &settings {
            _ if native_api => Ok(()),
            ProviderSettings::Codex(_) => {
                codex::restore(self, &id, &history);
                if let Some(archive_id) = resume.clone() {
                    let stamp = timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || {
                        host::session_stamp(Provider::Codex, &archive_id)
                    })).await.ok().and_then(std::result::Result::ok).flatten();
                    if let Some(stamp) = stamp {
                        self.modify_summary(&id, |t| {
                            t.native_synced_at = Some(stamp.updated_at.to_rfc3339());
                            t.native_synced_message_count = Some(stamp.message_count);
                        });
                    }
                }
                Ok(())
            }
            _ => {
                let fetch = async { match &resume { Some(n) if !recover_cwd => Self::archived(provider, n).await, _ => reopened } };
                let (mut launched, reopened) = tokio::join!(self.launch_cli(&id, cwd, resume.as_deref(), &settings), fetch);
                let mut fell_back_to_fresh = false;
                if launched.is_err() && moved && provider == Provider::Claude && reopened.is_some() {
                    fell_back_to_fresh = true;
                    self.modify_summary(&id, |t| {
                        t.native_resume_id = None;
                        t.native_synced_at = None;
                        t.native_synced_message_count = None;
                    });
                    launched = self.launch_cli(&id, cwd, None, &settings).await;
                    preamble = reopened.as_ref().map(|e| continuation_preamble(provider, e));
                }
                if let Some(ref p) = reopened {
                    let new_title = titled(Some(p));
                    let (synced_at, synced_count) = if !fell_back_to_fresh {
                        (p.updated_at.clone(), p.message_count)
                    } else {
                        (None, None)
                    };
                    if new_title.is_some() || synced_at.is_some() {
                        self.modify_summary(&id, |t| {
                            if let Some(title) = new_title { t.title = title; }
                            if synced_at.is_some() {
                                t.native_synced_at = synced_at;
                                t.native_synced_message_count = synced_count;
                            }
                        });
                    }
                }
                prior = reopened.or(prior);
                launched
            }
        };
        // The source may have been unshared during the provider handshake.
        let launched = launched.and_then(|()| remote_parent.as_deref().map_or(Ok(()), |id| self.ensure_visible(id)));
        if let Err(e) = launched {
            let _ = Self::local(self.inner.clone()).discard(&id, &epoch, false).await;
            return Err(e);
        }
        // Claude and Antigravity do their handshake after insertion, before the history is copied.
        if recheck.is_some_and(|s| !Self::source_shared(&self.threads(), s)) {
            self.modify_summary(&id, |t| t.remote_shared = false);
        }
        if let Some(prior) = &prior { self.seed_history(&id, prior); }
        let shared = {
            let mut threads = self.threads_mut();
            let r = threads.get_mut(&id).filter(|r| !r.closing).ok_or("thread_not_found")?;
            // A failed Claude resume can also leave a fresh CLI waiting for history.
            r.waiting_for_prompt = !native_api && (preamble.is_some()
                || (provider == Provider::Codex && resume.is_none() && r.last_started.is_none()));
            r.native_unstarted = r.waiting_for_prompt;
            r.preamble = preamble;
            r.ready = true;
            r.state.snapshot.thread.remote_shared
        };
        self.roster_changed(shared);
        self.schedule_persist();
        drop(codex_guard);
        if let Some(prompt) = prompt && let Err(e) = self.send_turn(&id, &prompt, None, &uid()).await {
            let _ = Self::local(self.inner.clone()).discard(&id, &epoch, false).await;
            return Err(e);
        }
        self.summary(&id)
    }

    async fn discard(&self, id: &str, epoch: &str, only_empty: bool) -> Result<()> {
        let current = self.summary(id)?;
        if current.epoch != epoch { return Err("thread_not_found".into()); }
        if !only_empty && api_agent::enabled(&current.settings) { self.stop_native_turn(id).await; }
        let pipe = {
            let mut threads = self.threads_mut();
            let r = threads.get_mut(id).filter(|r| self.visible(r) && r.state.snapshot.epoch == epoch).ok_or("thread_not_found")?;
            // Check after queued starts and under the same lock that marks the chat closing.
            if only_empty {
                let snap = &r.state.snapshot;
                let t = &snap.thread;
                if t.status != ThreadRunStatus::Idle || t.active_turn_id.is_some() || t.pending_approval_count != 0
                    || !snap.pending_approvals.is_empty() || !snap.items.is_empty() || !r.has_no_turn()
                    || t.interrupted_reason.is_some() || t.last_error.is_some()
                {
                    return Err("close_confirmation_required".into());
                }
            }
            r.closing = true;
            let pipe = lock(&self.inner.children).get(&r.generation).cloned();
            if let Some(pipe) = &pipe {
                lock(&pipe.codex_aliases).remove(id);
            }
            if let Some(cancel) = r.native_cancel.take() { cancel.send_replace(true); }
            r.native_history = Default::default();
            pipe
        };
        self.roster_changed(current.remote_shared);
        lock(&self.inner.approvals.pending).retain(|_, a| {
            if a.thread == id { a.cancelled.store(true, Ordering::Release); }
            a.thread != id
        });
        self.revoke_claude_api_session(id);
        if current.provider == Provider::Codex {
            self.threads_mut().remove(id);
            self.schedule_persist(); // Not only after the wait for a Codex that may be silent.
            if let Some(pipe) = pipe {
                codex::stop_if_retired(self, &pipe);
                if let Some(native) = &current.native_resume_id { self.inner.codex.unsubscribe_thread(self, &pipe, native).await; }
            }
        } else if let Some(pipe) = pipe {
            let (m, tid) = (self.clone(), id.to_owned());
            let _ = tokio::spawn(async move { pipe.close().await; m.threads_mut().remove(&tid); }).await;
        } else {
            self.threads_mut().remove(id);
        }
        self.schedule_persist();
        Ok(())
    }

    pub async fn close_thread(&self, id: &str) -> Result<()> { self.close_command(id, &uid(), None).await }

    async fn close_command(&self, id: &str, cmd: &str, empty_epoch: Option<&str>) -> Result<()> {
        self.require_write()?;
        let cmd = &self.command_key(cmd);
        let rx = {
            let mut commands = lock(&self.inner.global_commands);
            let (rx, tx) = commands.reserve(cmd, json!(["close", self.is_remote(), id, empty_epoch]).to_string())?;
            if let Some(tx) = tx {
                let threads = self.threads();
                let Some(thread) = threads.get(id).filter(|r| self.visible(r)) else {
                    commands.release(cmd);
                    return Err("thread_not_found".into());
                };
                if !thread.ready {
                    commands.release(cmd);
                    return Err("thread_initializing".into());
                }
                let (m, tid) = (self.clone(), id.to_owned());
                let epoch = empty_epoch.unwrap_or(&thread.state.snapshot.epoch).to_owned();
                let only_empty = empty_epoch.is_some();
                if thread.job_tx().try_send(Box::pin(async move {
                    let res = if only_empty { m.discard(&tid, &epoch, true).await } else { m.close_runtime(&tid, &epoch).await };
                    tx.send_replace(Some(res.map(|()| Receipt::Done)));
                })).is_err() {
                    commands.release(cmd);
                    return Err("command_queue_full".into());
                }
            }
            rx
        };
        receipt(rx).await.map(|_| ())
    }

    async fn close_runtime(&self, id: &str, epoch: &str) -> Result<()> {
        let thread = self.summary(id)?;
        if thread.epoch != epoch { return Err("thread_not_found".into()); }
        if !api_agent::enabled(&thread.settings) && thread.provider == Provider::Codex && let Some(turn) = thread.active_turn_id {
            let pipe = self.pipe(id)?;
            codex::call(&pipe, "turn/interrupt", json!({"threadId":id,"turnId":turn})).await?;
        }
        self.discard(id, epoch, false).await
    }

    fn start_reaper(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        if self.inner.reaping.swap(true, Ordering::AcqRel) { return; }
        let owner = Arc::downgrade(&self.inner);
        handle.spawn(async move {
            loop {
                tokio::time::sleep(REAP_INTERVAL).await;
                let Some(inner) = owner.upgrade() else { return };
                if inner.closed.load(Ordering::Acquire) { return; }
                let m = HarnessManager::local(inner);
                m.reap_idle(IDLE_TIMEOUT);
                // The longer limit, as one app-server serves every chat and nothing tracks whether it still has background work.
                m.inner.codex.reap_if_idle(&m, BACKGROUND_IDLE_TIMEOUT).await;
            }
        });
    }

    pub fn reap_idle(&self, idle: Duration) -> usize {
        let quiet = move |t: &ThreadRuntime, p: &Pipe| {
            let s = &t.state.snapshot;
            let limit = if p.background.load(Ordering::Relaxed) { idle.max(BACKGROUND_IDLE_TIMEOUT) } else { idle };
            t.ready && !t.closing && s.thread.provider != Provider::Codex && s.thread.active_turn_id.is_none()
                && s.pending_approvals.is_empty() && (s.thread.native_resume_id.is_some() || t.last_started.is_none())
                && t.last_activity.elapsed() >= limit && !p.in_flight()
        };
        let mut queued = 0;
        let threads = self.threads();
        let children = lock(&self.inner.children);
        for (id, t) in threads.iter() {
            if !children.get(&t.generation).is_some_and(|p| p.alive() && quiet(t, p)) { continue; }
            let (m, tid) = (self.clone(), id.clone());
            let job: Job = Box::pin(async move {
                let pipe = {
                    let threads = m.threads();
                    let Some(t) = threads.get(&tid) else { return };
                    lock(&m.inner.children).get(&t.generation).filter(|p| quiet(t, p)).cloned()
                };
                if let Some(pipe) = pipe {
                    pipe.close_gracefully().await;
                    m.revoke_claude_api_session(&tid);
                }
            });
            queued += usize::from(t.job_tx().try_send(job).is_ok());
        }
        drop(children);
        drop(threads);
        // A pipe whose monitor panicked. One that is only being torn down stays, as `shutdown` and `discard` wait for it.
        let dead: Vec<_> = lock(&self.inner.children).extract_if(|_, p| p.reaped.has_changed().is_err()).collect();
        for (_, p) in dead { p.stop.send_replace(true); }
        queued
    }

    /// Closes an idle thread's CLI process if it was retired or its binary has since been replaced, so the next turn
    /// relaunches it with the conversation's own id. A conversation that cannot be resumed keeps its process.
    async fn close_stale_pipe(&self, id: &str) {
        let idle = || {
            let threads = self.threads();
            let r = threads.get(id).filter(|r| r.ready && !r.closing)?;
            let t = &r.state.snapshot.thread;
            let bin = match t.provider {
                Provider::Claude => self.inner.claude.bin(),
                Provider::Antigravity => self.inner.antigravity.bin(),
                Provider::Codex => return None,
            };
            let resumable = t.native_resume_id.is_some() || r.last_started.is_none();
            if !resumable || t.active_turn_id.is_some() || !r.state.snapshot.pending_approvals.is_empty() { return None; }
            let pipe = lock(&self.inner.children).get(&r.generation).filter(|p| p.alive()).cloned()?;
            if pipe.in_flight() || t.provider == Provider::Claude && pipe.background.load(Ordering::Acquire) { return None; }
            Some((pipe, bin, r.last_activity + TRANSCRIPT_GRACE))
        };
        let Some((pipe, bin, settled)) = idle() else { return };
        if !pipe.old_login() && !pipe.outdated(bin) { return; }
        // The CLI may still be writing the turn that just ended to the transcript it will be resumed from.
        tokio::time::sleep_until(settled).await;
        if idle().is_some_and(|(p, ..)| Arc::ptr_eq(&p, &pipe)) {
            pipe.close_gracefully().await;
            self.revoke_claude_api_session(id);
        }
    }

    /// Queues [`Self::close_stale_pipe`] behind whatever the thread is already doing.
    fn queue_stale_close(&self, id: &str) {
        let (m, tid) = (Self::local(self.inner.clone()), id.to_owned());
        if let Some(r) = self.threads().get(id) {
            let _ = r.job_tx().try_send(Box::pin(async move { m.close_stale_pipe(&tid).await }));
        }
    }

    #[allow(dead_code)]
    fn thread_model(&self, id: &str) -> Option<String> {
        let threads = self.threads();
        let t = &threads.get(id)?.state.snapshot.thread;
        t.settings.model().map(str::to_owned).or_else(|| t.model.clone())
    }

    fn uses_login(&self, t: &HarnessThreadSummary, provider: Provider) -> bool {
        t.provider == provider && t.api_credit_route.is_none() && t.settings.api_credit_account_id().is_none()
            && (provider != Provider::Codex || !lock(&self.inner.codex.ephemeral).contains(&t.thread_id))
    }

    /// The process may be gone when the login changes, so the turn itself remembers which login it used.
    fn note_login_turn(&self, r: &mut ThreadRuntime, refused: Option<String>) {
        let login = lock(&self.inner.children).get(&r.generation).and_then(|p| p.login.as_ref().map(|(_, start)| *start))
            .unwrap_or_else(|| self.inner.logins[r.state.snapshot.thread.provider as usize].load(Ordering::Acquire));
        r.login_turn = Some((Instant::now(), login, refused));
    }

    #[allow(dead_code)]
    pub fn login_model(&self, provider: Provider) -> Option<String> {
        self.threads().values().filter_map(|r| {
            let (at, login, refused) = r.login_turn.as_ref()?;
            let t = &r.state.snapshot.thread;
            (!r.closing && at.elapsed() < Duration::from_secs(1800) && self.uses_login(t, provider)
                && *login == self.inner.logins[provider as usize].load(Ordering::Acquire))
                .then_some((*at, refused, t))
        }).max_by_key(|(at, ..)| *at).and_then(|(_, refused, t)| {
            refused.clone().or_else(|| t.model.clone()).or_else(|| t.settings.model().map(str::to_owned))
        })
    }

    #[allow(dead_code)]
    pub fn running_login_turn(&self, provider: Provider) -> bool {
        self.threads().values().any(|r| {
            let t = &r.state.snapshot.thread;
            t.active_turn_id.is_some() && r.state.snapshot.pending_approvals.is_empty() && self.uses_login(t, provider)
                && lock(&self.inner.children).get(&r.generation).is_none_or(|p| {
                    // The outgoing login still counts during the switch's final idle check.
                    p.login.as_ref().is_some_and(|(counter, start)| counter.load(Ordering::Acquire) / 2 == start / 2)
                })
        })
    }

    /// Returns as soon as no turn of `provider`'s subscription login is running.
    #[allow(dead_code)]
    pub async fn login_turn_ended(&self, provider: Provider) {
        while self.running_login_turn(provider) { tokio::time::sleep(Duration::from_millis(250)).await; }
    }

    #[allow(dead_code)]
    pub async fn begin_login_change(&self, provider: Provider) -> LoginChange<'_> {
        let counter = &self.inner.logins[provider as usize];
        counter.fetch_add(1, Ordering::AcqRel);
        LoginChange(counter)
    }

    /// Makes later `provider` turns run in fresh CLI processes, e.g. after its login changed. No thread is closed and
    /// no resume id is lost: idle processes stop now and are relaunched on demand, running turns finish first.
    /// Threads billed to an API credit account do not use the login and keep their process.
    #[allow(dead_code)] // Standalone test crates include `harness` without `main.rs`.
    pub async fn retire_provider_pipes(&self, provider: Provider) {
        let counter = &self.inner.logins[provider as usize];
        if counter.load(Ordering::Acquire).is_multiple_of(2) { counter.fetch_add(2, Ordering::AcqRel); }
        *lock(&self.inner.capability_cache) = None;
        if provider == Provider::Codex { return self.inner.codex.retire_old_login(self); }
        for id in self.login_threads(provider) { self.queue_stale_close(&id); }
    }

    fn login_threads(&self, provider: Provider) -> Vec<String> {
        self.threads().iter().filter(|(_, r)| self.uses_login(&r.state.snapshot.thread, provider))
            .map(|(id, _)| id.clone()).collect()
    }

    #[allow(dead_code)] // Some test crates build the harness without the server.
    pub fn login_verified(&self, provider: Provider) {
        for id in self.login_threads(provider) {
            self.publish_event(&id, None, Payload::RateLimitUpdated { rate_limit: LiveRateLimit {
                status: "account_switched".into(), window_label: None, utilization: None, resets_at: None,
            }});
        }
    }

    pub async fn send_turn(&self, id: &str, prompt: &str, settings: Option<ProviderSettings>, cmd: &str) -> Result<TurnDispatchReceipt> {
        self.send_turn_with_attachments(id, prompt, settings, &[], cmd).await
    }

    pub async fn send_turn_with_attachments(
        &self, id: &str, prompt: &str, settings: Option<ProviderSettings>, attachments: &[AttachmentRef], cmd: &str,
    ) -> Result<TurnDispatchReceipt> {
        self.require_write()?;
        let args = json!(["send", prompt, settings, attachments]);
        let (m, tid, prompt, attachments) = (self.clone(), id.to_owned(), prompt.to_owned(), attachments.to_vec());
        match self.dispatch(id, cmd, args, async move {
            let turn = m.start_turn(&tid, &prompt, settings, &attachments).await?;
            m.name_untitled(&tid, &prompt);
            Ok(Receipt::Turn(TurnDispatchReceipt { thread_id: tid, turn_id: turn }))
        }).await? {
            Receipt::Turn(turn) => Ok(turn),
            _ => Err("command_id_conflict".into()),
        }
    }

    /// A chat opened without a prompt is called after its CLI until its first message names it.
    fn name_untitled(&self, id: &str, prompt: &str) {
        let title = clip(prompt.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default(), 80);
        let untitled = |t: &HarnessThreadSummary| [Provider::Codex, Provider::Claude, Provider::Antigravity].iter().any(|p| t.title == p.display_name());
        if title.is_empty() || commands::is_slash_command(prompt) || !self.summary(id).is_ok_and(|t| untitled(&t)) { return; }
        self.modify_summary(id, |t| if untitled(t) { t.title = title.clone(); });
    }

    async fn start_turn(&self, id: &str, prompt: &str, mut settings: Option<ProviderSettings>, attachments: &[AttachmentRef]) -> Result<String> {
        let mut thread = self.summary(id)?;
        let next = settings.as_ref().unwrap_or(&thread.settings);
        self.authorize_turn(next)?;
        if next != &thread.settings && thread.settings.api_credit_account_id().is_none() {
            self.authorize_turn(&thread.settings)?;
        }
        if thread.active_turn_id.is_some() { return Err("turn_active".into()); }
        if api_agent::enabled(next) {
            api_agent::workspace_async(thread.cwd.clone()).await?;
            let images = self.validate_attachments(attachments)?;
            if let Some(settings) = settings {
                self.apply_settings(id, settings).await?;
                thread = self.summary(id)?;
            }
            return self.start_native_turn(thread, prompt, &images).await;
        }
        let mut prompt = prompt;
        let trimmed = prompt.trim();
        let plan_rest = matches!(thread.provider, Provider::Claude | Provider::Antigravity)
            .then(|| trimmed.strip_prefix('/'))
            .flatten()
            .and_then(|s| {
                let (name, args) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
                name.eq_ignore_ascii_case("plan").then_some(args.trim())
            });
        if let Some(rest) = plan_rest {
            let images = self.validate_attachments(attachments)?;
            let mut plan_settings = settings.take().unwrap_or_else(|| thread.settings.clone());
            match &mut plan_settings {
                ProviderSettings::Claude(s) => s.permission_mode = Some("plan".into()),
                ProviderSettings::Antigravity(s) => s.mode = Some("plan".into()),
                ProviderSettings::Codex(_) => {}
            }
            self.apply_settings(id, plan_settings).await?;
            if rest.is_empty() && images.is_empty() {
                return Ok(self.publish_local_slash_turn(id, trimmed, "Switched to **Plan** mode.".into()));
            }
            prompt = rest;
            thread = self.summary(id)?;
        }
        if !attachments.is_empty() {
            self.try_handle_inline_slash(id, &thread, prompt, true, false).await?;
        }
        let images = self.validate_attachments(attachments)?;
        let requested = settings.is_some();
        let mut next = settings.unwrap_or_else(|| thread.settings.clone());
        self.pin_remote_defaults(&mut next);
        let before = (requested || next != thread.settings).then(|| (thread.settings.clone(), thread.model.clone()));
        if before.is_some() {
            self.apply_settings(id, next).await?;
            thread = self.summary(id)?;
        }
        if images.is_empty() && let Some(local_turn) = self.try_handle_inline_slash(id, &thread, prompt, false, false).await? {
            return Ok(local_turn);
        }
        let cwd = thread.cwd.as_deref();
        if let ProviderSettings::Codex(settings) = &thread.settings {
            let started = async {
                self.inner.codex.retire_if_updated(self).await;
                let _guard = self.inner.codex.lifecycle.read().await;
                let pipe = self.codex_pipe(id, cwd, settings).await?;
                let previous = self.threads().get(id).and_then(|t| t.codex_applied.clone()).unwrap_or_default();
                let skills = codex::mentioned_skills(&pipe, cwd, prompt).await;
                let (said, used_preamble) = self.outgoing(&thread, prompt).await;
                let (input, notes) = codex::input(&said, &images, &skills);
                let pending = Some(PendingCodexAttachments {
                    prompt: prompt.into(),
                    turn_id: None, item_id: None, metadata: attachment_metadata_json(&images, false), notes,
                });
                // Before the request: Codex can echo the user message ahead of our handling of the reply.
                if let Some(t) = self.threads_mut().get_mut(id) {
                    t.pending_codex_steer_attachments.clear();
                    t.pending_codex_attachments = pending;
                }
                codex::start(self, &pipe, id, input, cwd, settings, &previous).await.map(|turn| (turn, used_preamble))
            };
            return match started.await {
                Ok((turn, used_preamble)) => {
                    if let Some(t) = self.threads_mut().get_mut(id) {
                        t.codex_applied = Some(settings.clone());
                    }
                    if used_preamble { self.handed_over(id); }
                    Ok(turn)
                }
                Err(e) => {
                    if let Some(t) = self.threads_mut().get_mut(id) {
                        t.pending_codex_attachments = None;
                        t.pending_codex_steer_attachments.clear();
                    }
                    if let Some((settings, model)) = before && !api_agent::enabled(&settings) {
                        self.modify_summary(id, |t| { t.settings = settings; t.model = model; });
                    }
                    Err(e)
                }
            };
        }
        self.close_stale_pipe(id).await;
        let mut pipe = self.turn_pipe(&thread).await?;
        thread = self.summary(id)?;
        let (said, used_preamble) = self.outgoing(&thread, prompt).await;
        self.ensure_visible(id)?;
        enum OutgoingTurn { Json(Value), AcpBlocks(Vec<Value>) }
        let msg = match thread.provider {
            Provider::Claude if images.is_empty() => OutgoingTurn::Json(claude_user(&said, &[])?),
            Provider::Claude => {
                let (s, imgs) = (said.clone(), images.clone());
                OutgoingTurn::Json(tokio::task::spawn_blocking(move || claude_user(&s, &imgs)).await.map_err(|_| "attachment_not_found")??)
            }
            Provider::Antigravity if self.inner.antigravity.is_acp(&pipe) => {
                let (supports_images, supports_audio) = self.inner.antigravity.acp_capabilities(&pipe);
                if images.is_empty() {
                    OutgoingTurn::AcpBlocks(acp_attachment_blocks(&said, &[], supports_images, supports_audio)?)
                } else {
                    let (s, imgs) = (said.clone(), images.clone());
                    OutgoingTurn::AcpBlocks(
                        tokio::task::spawn_blocking(move || acp_attachment_blocks(&s, &imgs, supports_images, supports_audio))
                            .await
                            .map_err(|_| "attachment_not_found")??,
                    )
                }
            }
            Provider::Antigravity if !images.is_empty() => {
                let notes: Vec<String> = images.iter().map(Attachment::text_note).collect();
                let content = with_attachment_notes(&said, &notes);
                OutgoingTurn::Json(json!({"event":"user","message":{"content":content}}))
            }
            _ => OutgoingTurn::Json(json!({"event":"user","message":{"content":said}})),
        };
        if pipe.old_login() {
            pipe = self.turn_pipe(&thread).await?;
            if pipe.old_login() { return Err("turn_in_progress".into()); }
        }
        let turn = uid();
        let mut first = false;
        self.publish(id, Some(&turn), |r| {
            first = r.last_started.is_none();
            Some(Payload::TurnStarted { turn_id: turn.clone(), model: thread.model })
        });
        let mut user = item(uid(), Some(&turn), ChatItemKind::Message, Value::Null);
        user.role = ChatRole::User;
        user.text = prompt.into();
        if !images.is_empty() {
            user.metadata = attachment_metadata_json(&images, false);
        }
        self.publish_event(id, Some(&turn), Payload::ItemUpserted { item: user });
        let sent = match msg {
            OutgoingTurn::Json(m) => pipe.send(m).await,
            OutgoingTurn::AcpBlocks(b) => self.inner.antigravity.send_acp_turn_blocks(&pipe, &turn, b).await,
        };
        if let Err(e) = sent {
            self.finish_failed(id, &turn, &e);
            // A failed first write left no conversation that a retry would need to resume.
            if first && let Some(r) = self.threads_mut().get_mut(id) && r.last_started.as_ref() == Some(&turn) {
                r.last_started = None;
            }
            return Err(e);
        }
        if used_preamble { self.handed_over(id); }
        else if let Some(r) = self.threads_mut().get_mut(id) {
            if r.preamble.is_none() { r.waiting_for_prompt = false; }
            r.native_unstarted = false;
        }
        Ok(turn)
    }

    async fn turn_pipe(&self, thread: &HarnessThreadSummary) -> Result<Arc<Pipe>> {
        let id = &thread.thread_id;
        let launch_lock = self.threads().get(id).filter(|r| self.visible(r)).map(|r| r.launch_lock.clone()).ok_or("thread_not_found")?;
        let _launch_guard = launch_lock.lock().await;
        let thread = self.summary(id)?;
        let resume = self.native_id(id);
        if let Ok(pipe) = self.pipe(id) {
            if !pipe.old_login() { return Ok(pipe); }
            if resume.is_none() && self.threads().get(id).is_some_and(|r| {
                let recent = r.state.snapshot.items.rsplit(|i| i.title.as_deref() == Some(CLI_SWITCH)).next().unwrap_or_default();
                r.preamble.is_none() && !r.waiting_for_prompt && message_items(recent).any(|i| i.role == ChatRole::Assistant)
            }) {
                return Err("switched_session_unavailable".into());
            }
            if thread.pending_approval_count > 0 { return Err("turn_in_progress".into()); }
            let _ = timeout(Duration::from_secs(60), async {
                while lock(&pipe.pending).values().any(|r| r.side_question && !r.sender.is_closed()) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }).await;
            pipe.close_gracefully().await;
        } else if resume.is_none() && self.threads().get(id).is_some_and(|r| !r.waiting_for_prompt && r.preamble.is_none() && r.last_started.is_some()) {
            return Err("session_unavailable".into());
        }
        let cwd = thread.cwd.as_deref();
        if let Err(e) = self.launch_cli(id, cwd, resume.as_deref(), &thread.settings).await {
            let Some(kept) = self.forget_session(id) else { return Err(e) };
            if self.launch_cli(id, cwd, None, &thread.settings).await.is_err() {
                self.recall_session(id, kept);
                return Err(e);
            }
        }
        self.pipe(id)
    }

    fn publish_local_slash_turn(&self, id: &str, prompt: &str, reply: String) -> String {
        let receipt = format!("local:{}", uid());
        self.publish_local_item(id, format!("{receipt}:user"), ChatRole::User, prompt.into());
        self.publish_local_item(id, format!("{receipt}:reply"), ChatRole::Assistant, reply);
        receipt
    }

    fn publish_local_item(&self, id: &str, item_id: String, role: ChatRole, text: String) {
        let mut msg = item(item_id, None, ChatItemKind::Message, Value::Null);
        msg.role = role;
        msg.text = text;
        msg.status = Some("completed".into());
        self.publish_event(id, None, Payload::ItemUpserted { item: msg });
    }

    fn provider_label(p: Provider) -> &'static str {
        match p { Provider::Codex => "OpenAI Codex", Provider::Claude => "Claude Code", Provider::Antigravity => "Google Antigravity" }
    }

    fn format_status_markdown(&self, id: &str, thread: &HarnessThreadSummary, usage_only: bool) -> String {
        let (token_usage, rate_limit) = self.threads().get(id).filter(|t| self.visible(t))
            .map(|t| (t.state.snapshot.token_usage.clone(), t.state.snapshot.rate_limit.clone()))
            .unwrap_or_default();
        let pname = Self::provider_label(thread.provider);
        let mut lines = vec![format!("## {pname} {}", if usage_only { "Usage" } else { "Status" }), String::new()];
        if !usage_only {
            let model = thread.model.as_deref().or_else(|| thread.settings.model()).unwrap_or("default");
            lines.push(format!("- **Model**: `{model}`"));
            match &thread.settings {
                ProviderSettings::Codex(s) => {
                    for (lbl, val) in [("Effort", &s.effort), ("Speed tier", &s.service_tier), ("Approval policy", &s.approval_policy), ("Sandbox", &s.sandbox_mode)] {
                        if let Some(v) = val { lines.push(format!("- **{lbl}**: `{v}`")); }
                    }
                }
                ProviderSettings::Claude(s) => {
                    if let Some(e) = &s.effort { lines.push(format!("- **Effort**: `{e}`")); }
                    lines.push(format!("- **Permission mode**: `{}`", s.permission_mode.as_deref().unwrap_or("default")));
                }
                ProviderSettings::Antigravity(s) => {
                    if let Some(e) = &s.effort { lines.push(format!("- **Effort**: `{e}`")); }
                    lines.push(format!("- **Mode**: `{}`", s.mode.as_deref().unwrap_or("default")));
                }
            }
            if let Some(cwd) = &thread.cwd { lines.push(format!("- **Workspace**: `{cwd}`")); }
            lines.push(format!("- **Session ID**: `{}`", thread.native_resume_id.as_deref().unwrap_or(&thread.thread_id)));
        }
        if let Some(u) = &token_usage {
            let pct = u.model_context_window.filter(|&w| w > 0)
                .map(|w| format!(" ({}% of {})", ((u.total_tokens * 100) / w).min(100), w)).unwrap_or_default();
            lines.push(format!("- **Tokens**: total `{}` (in `{}`, out `{}`, cached `{}`){pct}",
                u.total_tokens, u.input_tokens, u.output_tokens, u.cached_input_tokens));
            if let Some(cost) = u.total_cost_usd { lines.push(format!("- **Session cost**: `${cost:.4}`")); }
        } else if usage_only {
            lines.push("- No token usage recorded in this session yet.".into());
        }
        if let Some(rl) = &rate_limit {
            let mut parts = Vec::new();
            if let Some(l) = &rl.window_label { parts.push(l.clone()); }
            if let Some(u) = rl.utilization { parts.push(format!("{:.0}% used", (u * 100.0).min(100.0))); }
            if !rl.status.is_empty() { parts.push(rl.status.clone()); }
            if !parts.is_empty() { lines.push(format!("- **Rate limit**: {}", parts.join(" · "))); }
        }
        lines.join("\n")
    }

    async fn thread_commands(&self, thread: &HarnessThreadSummary) -> Vec<SlashCommandInfo> {
        self.discover_commands_live(thread.provider, thread.cwd.as_deref()).await
    }

    async fn format_help_markdown(&self, thread: &HarnessThreadSummary) -> String {
        const LOCAL_OK: &[&str] = &[
            "side", "btw", "diff", "fork", "branch", "clear", "new", "plan", "status", "help",
            "skills", "usage", "copy", "export", "worktree", "rename", "model", "effort",
        ];
        let entries = self.thread_commands(thread).await;
        let mut lines = vec![format!("## {} Commands", Self::provider_label(thread.provider)), String::new()];
        for e in entries.iter().filter(|e| {
            e.source == "builtin"
                && !(thread.provider == Provider::Codex && e.name == "plan")
                && !(e.execution.as_deref() == Some("local") && !LOCAL_OK.contains(&e.name.as_str()))
        }) {
            let hint = e.argument_hint.as_deref().map(|h| format!(" {h}")).unwrap_or_default();
            let desc = if e.description.is_empty() { String::new() } else { format!(" — {}", e.description) };
            lines.push(format!("- `{}{}{hint}`{desc}", e.trigger, e.name));
        }
        let skills: Vec<_> = entries.iter().filter(|e| e.source != "builtin").collect();
        if !skills.is_empty() {
            lines.push(String::new());
            lines.push(format!("### Skills & Workflows ({})", skills.len()));
            Self::push_skill_lines(&mut lines, &skills, 20, 100);
        }
        lines.join("\n")
    }

    async fn format_skills_markdown(&self, thread: &HarnessThreadSummary) -> String {
        let entries = self.thread_commands(thread).await;
        let skills: Vec<_> = entries.iter().filter(|e| e.source != "builtin").collect();
        if skills.is_empty() { return "No custom skills or workflows found in this workspace.".into(); }
        let mut lines = vec![format!("## Available Skills ({})", skills.len()), String::new()];
        Self::push_skill_lines(&mut lines, &skills, 30, 120);
        lines.join("\n")
    }

    fn push_skill_lines(lines: &mut Vec<String>, skills: &[&SlashCommandInfo], cap: usize, desc_chars: usize) {
        for e in skills.iter().take(cap) {
            let d: String = e.description.chars().take(desc_chars).collect();
            let tail = if d.is_empty() { String::new() } else { format!(" — {d}") };
            lines.push(format!("- `{}{}`{tail}", e.trigger, e.name));
        }
        if skills.len() > cap { lines.push(format!("- … and {} more", skills.len() - cap)); }
    }

    async fn try_handle_inline_slash(&self, id: &str, thread: &HarnessThreadSummary, prompt: &str, has_images: bool, is_steer: bool) -> Result<Option<String>> {
        let trimmed = prompt.trim();
        let Some(slash) = trimmed.strip_prefix('/') else { return Ok(None) };
        let (name, args) = slash.split_once(char::is_whitespace).unwrap_or((slash, ""));
        let cmd = name.to_ascii_lowercase();
        let provider = thread.provider;
        if commands::is_blocked_cloud_slash(provider, &cmd) {
            if has_images { return Err("slash_attachments_unsupported".into()); }
            let reply = format!("`/{cmd}` is blocked by nocap's **Local-Only Privacy Guard** so your local sessions on this Mac are never bridged to a shared provider cloud account. Use **nocap Mobile** (paired directly to this Mac) instead.");
            return Ok(Some(self.publish_local_slash_turn(id, trimmed, reply)));
        }
        if !commands::reserved_slash(provider, &cmd)
            && !(provider == Provider::Claude && cmd == "effort")
            && !(provider == Provider::Antigravity && cmd == "side")
        {
            return Ok(None);
        }
        if has_images { return Err("slash_attachments_unsupported".into()); }
        let rest = args.trim();
        if is_steer && provider == Provider::Codex && matches!(cmd.as_str(), "compact" | "review") {
            return Err("turn_in_progress".into());
        }
        let no_args = matches!(cmd.as_str(), "status" | "help" | "skills" | "hooks" | "usage" | "quota")
            || (provider == Provider::Codex && matches!(cmd.as_str(), "compact" | "mcp"));
        let reply = match (provider, cmd.as_str()) {
            _ if no_args && !rest.is_empty() => format!("Usage: `/{cmd}` (takes no arguments)."),
            (_, "status") => self.format_status_markdown(id, thread, false),
            (_, "help") => self.format_help_markdown(thread).await,
            (_, "usage" | "quota") => self.format_status_markdown(id, thread, true),
            (_, "rename") | (Provider::Claude, "name") => {
                let title = clip(rest.lines().next().unwrap_or_default().trim(), 80);
                if title.is_empty() {
                    format!("Usage: `/{cmd} <title>`.")
                } else {
                    self.modify_summary(id, |t| t.title = title.clone());
                    self.schedule_persist();
                    self.roster_changed(thread.remote_shared);
                    if provider == Provider::Codex
                        && let Ok(pipe) = self.pipe(id)
                    {
                        let native_id = self
                            .native_id(id)
                            .or_else(|| thread.native_resume_id.clone())
                            .unwrap_or_else(|| id.to_owned());
                        codex::set_name(&pipe, &native_id, &title).await;
                    }
                    format!("Renamed conversation to **{title}**.")
                }
            }
            (Provider::Codex, "skills") => match self.thread_command(id, "skills", None).await.ok().and_then(|r| r.text) {
                Some(t) if !t.trim().is_empty() => t,
                _ => self.format_skills_markdown(thread).await,
            },
            (_, "skills") => self.format_skills_markdown(thread).await,
            (Provider::Codex, "compact") => {
                let res = self.thread_command(id, "compact", None).await?;
                let receipt = format!("local:{}", uid());
                self.publish_local_item(id, format!("{receipt}:reply"), ChatRole::Assistant, res.text.unwrap_or_else(|| "Context compaction started.".into()));
                return Ok(Some(receipt));
            }
            (Provider::Codex, "review") => {
                self.thread_command(id, "review", (!rest.is_empty()).then_some(rest)).await?;
                return Ok(Some(self.summary(id)?.active_turn_id.unwrap_or_else(|| format!("review:{}", uid()))));
            }
            (Provider::Codex, "mcp") => self.thread_command(id, "mcp", None).await?.text.unwrap_or_else(|| "No MCP servers configured.".into()),
            (_, "model") if rest.is_empty() => {
                format!("Current model: `{}`.\n\nUse the **Model** selector below the composer to switch models.", thread.model.as_deref().unwrap_or("default"))
            }
            (Provider::Claude, "model") => {
                let ProviderSettings::Claude(cs) = thread.settings.clone() else { return Ok(None) };
                let lower = rest.to_ascii_lowercase();
                let next_model = if matches!(lower.as_str(), "default" | "auto" | "reset") {
                    None
                } else {
                    const FALLBACK: [(&str, &str); 4] = [
                        ("claude-fable-5-2", "Fable 5.2"),
                        ("claude-opus-5-6", "Opus 5.6"),
                        ("claude-sonnet-5-6", "Sonnet 5.6"),
                        ("haiku", "Haiku"),
                    ];
                    let matched = self
                        .cached_capabilities(false)
                        .and_then(|caps| caps.into_iter().find(|c| c.provider == Provider::Claude))
                        .and_then(|cap| {
                            cap.models
                                .into_iter()
                                .find(|m| m.id.eq_ignore_ascii_case(rest) || m.display_name.eq_ignore_ascii_case(rest))
                                .map(|m| m.id)
                        })
                        .or_else(|| {
                            FALLBACK
                                .into_iter()
                                .find(|(id, name)| id.eq_ignore_ascii_case(rest) || name.eq_ignore_ascii_case(rest))
                                .map(|(id, _)| id.to_owned())
                        });
                    match matched {
                        Some(id) => Some(id),
                        None if matches!(lower.as_str(), "opus" | "sonnet" | "haiku" | "fable" | "opusplan") => Some(lower),
                        None if valid_cli_value(rest) => Some(rest.to_owned()),
                        None => {
                            return Ok(Some(self.publish_local_slash_turn(
                                id,
                                trimmed,
                                format!("Invalid model `{rest}`. Use `/model <name>` or `/model default`."),
                            )));
                        }
                    }
                };
                self.apply_settings(id, ProviderSettings::Claude(ClaudeSettings { model: next_model.clone(), ..cs })).await?;
                let updated = self.summary(id)?;
                match &next_model {
                    Some(req) => format!("Switched model to `{}`.", updated.model.as_deref().unwrap_or(req)),
                    None => "Reset model to `default`.".into(),
                }
            }
            (_, "model") => {
                format!("Current model: `{}`.\n\nUse the **Model** selector below the composer to switch models.", thread.model.as_deref().unwrap_or("default"))
            }
            (Provider::Claude, "effort") => {
                let ProviderSettings::Claude(cs) = thread.settings.clone() else { return Ok(None) };
                if rest.is_empty() {
                    let current = cs.effort.as_deref().unwrap_or("default");
                    format!("Current effort: `{current}`.\n\nValid levels: `low`, `medium`, `high`, `xhigh`, `max`, `default`.")
                } else {
                    let lower = rest.to_ascii_lowercase();
                    let next_effort = match lower.as_str() {
                        "default" | "auto" | "reset" => None,
                        "low" | "medium" | "high" | "xhigh" | "max" => Some(lower),
                        _ => {
                            return Ok(Some(self.publish_local_slash_turn(
                                id,
                                trimmed,
                                format!("Invalid effort level `{rest}`. Valid levels: `low`, `medium`, `high`, `xhigh`, `max`, `default`."),
                            )));
                        }
                    };
                    self.apply_settings(id, ProviderSettings::Claude(ClaudeSettings { effort: next_effort.clone(), ..cs })).await?;
                    match next_effort {
                        Some(lvl) => format!("Set reasoning effort to `{lvl}`."),
                        None => "Reset reasoning effort to `default`.".into(),
                    }
                }
            }
            (_, "permissions" | "allowed-tools") => {
                let mode = match &thread.settings {
                    ProviderSettings::Codex(s) => s.approval_policy.as_deref(),
                    ProviderSettings::Claude(s) => s.permission_mode.as_deref(),
                    ProviderSettings::Antigravity(s) => s.mode.as_deref(),
                }.unwrap_or("default");
                format!("Current permission setting: `{mode}`.\n\nUse the **Permissions / Mode** selector below the composer to change it.")
            }
            (Provider::Claude, "hooks" | "tasks" | "bashes" | "config" | "settings" | "rewind" | "undo" | "checkpoint" | "resume" | "export" | "doctor" | "checkup" | "memory") => {
                format!("`/{cmd}` is an interactive terminal-only command in Claude Code. Run `claude --resume` in a terminal to use it.")
            }
            (Provider::Codex, "init" | "goal" | "recap" | "plan" | "ps" | "stop" | "agents" | "subagents" | "plugins" | "apps" | "hooks" | "resume") => {
                format!("Open the Codex terminal interface to use `/{cmd}`.")
            }
            (Provider::Codex | Provider::Antigravity, "fork" | "side") if rest.is_empty() => return Err("use_thread_command".into()),
            (Provider::Antigravity, "mcp" | "plugin" | "plugins" | "codesearch" | "cs" | "search" | "context" | "credits" | "copy" | "hooks" | "rewind" | "resume" | "tasks" | "artifact" | "open") => {
                format!("Open the Antigravity terminal interface to use `/{cmd}`. Use `/help` to list commands here.")
            }
            _ => return Ok(None),
        };
        Ok(Some(self.publish_local_slash_turn(id, trimmed, reply)))
    }

    async fn codex_pipe(&self, id: &str, cwd: Option<&str>, settings: &CodexSettings) -> Result<Arc<Pipe>> {
        if (self.summary(id)?.active_turn_id.is_some() || lock(&self.inner.codex.ephemeral).contains(id)) && let Ok(pipe) = self.pipe(id) {
            return Ok(pipe);
        }
        let pipe = self.inner.codex.connection(self).await?;
        if !self.belongs(id, &pipe) {
            let previous = self.generation(id)?;
            let mut resume = self.native_id(id);
            let running = self.summary(id)?.model;
            let mut restored = codex::open(self, &pipe, cwd, resume.as_deref(), running.as_deref(), settings, false).await;
            // A completed turn in nocap doesn't imply a durable Codex rollout (e.g. a
            // promoted side chat). Only recover an explicit missing rollout, never a
            // timeout. Leave the saved link intact until the replacement opens.
            let missing_rollout = restored.as_ref().is_err_and(|e| e.starts_with("no rollout found for thread id")) && resume.is_some();
            if missing_rollout
                && self.threads().get(id).is_some_and(|r| r.waiting_for_prompt || r.has_no_turn() || r.has_conversation())
            {
                resume = None;
                restored = Ok(codex::open(self, &pipe, cwd, None, running.as_deref(), settings, false).await?);
            }
            if let Err(e) = &restored
                && !matches!(e.as_str(), "rpc_timeout" | "write_timeout" | "transport_closed")
                && let Some(kept) = self.forget_session(id)
            {
                resume = None;
                restored = codex::open(self, &pipe, cwd, None, running.as_deref(), settings, false).await.map_err(|_| e.clone());
                if restored.is_err() { self.recall_session(id, kept); }
            }
            let restored = restored?;
            let native = string(&restored["thread"], "id").ok_or("missing thread.id")?;
            if resume.as_ref().is_some_and(|e| e != &native) { return Err("resume_id_mismatch".into()); }
            if !self.replace_generation(id, &previous, &pipe) { return Err("thread_not_found".into()); }
            if native != id {
                lock(&pipe.codex_aliases).insert(id.into(), native.clone());
                pipe.has_codex_aliases.store(true, Ordering::Release);
            }
            if resume.is_none() {
                // Codex saves a thread with its first turn. Until then there is nothing to resume.
                if let Some(r) = self.threads_mut().get_mut(id) {
                    r.native_unstarted = true;
                    if missing_rollout {
                        r.preamble = continuation_from_snapshot(&r.state.snapshot).or_else(|| r.preamble.take());
                        r.waiting_for_prompt = true;
                        r.codex_applied = None;
                    }
                }
                self.modify_summary(id, |t| {
                    if missing_rollout {
                        t.native_synced_at = None;
                        t.native_synced_message_count = None;
                        t.cli_sessions.retain(|s| s.provider != Provider::Codex);
                    }
                    t.native_resume_id = Some(native);
                    if t.model.is_none() { t.model = string(&restored, "model"); }
                });
            }
        }
        Ok(pipe)
    }

    #[cfg(test)]
    pub async fn run_thread_command(&self, id: &str, command: &str, argument: Option<&str>) -> Result<ThreadCommandResponse> {
        self.run_thread_command_once(id, command, argument, &uid()).await
    }

    pub async fn run_thread_command_once(&self, id: &str, command: &str, argument: Option<&str>, cmd: &str) -> Result<ThreadCommandResponse> {
        self.require_write()?;
        if api_agent::enabled(&self.summary(id)?.settings) { return Err("unsupported_in_api_mode".into()); }
        let command = command.trim().trim_start_matches('/').to_ascii_lowercase();
        if !codex::THREAD_COMMANDS.contains(&command.as_str()) { return Err("unknown_thread_command".into()); }
        let argument = argument.map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned);
        let (m, tid, args) = (self.clone(), id.to_owned(), json!(["command", command, argument]));
        let operation = command.clone();
        let receipt = self.dispatch(id, cmd, args, async move {
            let response = if matches!(command.as_str(), "fork" | "side") {
                let ephemeral = command == "side";
                let child = m.fork(&tid, ephemeral).await?;
                ThreadCommandResponse { ok: true, kind: if ephemeral { "side_forked" } else { "forked" }.into(), thread: Some(child), text: None }
            } else {
                m.thread_command(&tid, &command, argument.as_deref()).await?
            };
            Ok(Receipt::Command(Box::new(response)))
        }).await?;
        // A durable replay has only a child reference or an acknowledgement, never the original arguments.
        let receipt = match (receipt, operation.as_str()) {
            (Receipt::Created(child), name @ ("fork" | "side")) => Receipt::Command(Box::new(ThreadCommandResponse {
                ok: true, kind: if name == "side" { "side_forked" } else { "forked" }.into(), thread: Some(*child), text: None,
            })),
            (Receipt::Done, name @ ("compact" | "review")) => Receipt::Command(Box::new(ThreadCommandResponse {
                ok: true, kind: if name == "compact" { "compacted" } else { "review_started" }.into(), thread: None, text: None,
            })),
            (other, _) => other,
        };
        match receipt {
            Receipt::Command(mut r) => {
                // A replayed child may have changed or stopped being shared since the first request.
                if let Some(child) = &mut r.thread {
                    let current = self.summary(&child.thread_id)?;
                    if current.epoch != child.epoch { return Err("thread_not_found".into()); }
                    *child = self.project_summary(current);
                }
                Ok(*r)
            }
            _ => Err("command_id_conflict".into()),
        }
    }

    fn command_settings<'a>(&self, thread: &'a HarnessThreadSummary) -> Result<&'a CodexSettings> {
        if api_agent::enabled(&thread.settings) { return Err("unsupported_in_api_mode".into()); }
        let ProviderSettings::Codex(settings) = &thread.settings else { return Err("thread_command_unsupported".into()) };
        self.authorize_turn(&thread.settings)?;
        Ok(settings)
    }

    async fn thread_command(&self, id: &str, command: &str, argument: Option<&str>) -> Result<ThreadCommandResponse> {
        let thread = self.summary(id)?;
        let settings = self.command_settings(&thread)?;
        if matches!(command, "compact" | "review") && thread.active_turn_id.is_some() { return Err("turn_in_progress".into()); }
        let said = |k: &str, text: String| ThreadCommandResponse { ok: true, kind: k.into(), thread: None, text: Some(text) };
        let cwd = thread.cwd.as_deref();
        self.inner.codex.retire_if_updated(self).await;
        let _guard = self.inner.codex.lifecycle.read().await;
        // Skills only depend on the folder. Without the chat's thread, Codex leaves out the MCP servers of its project.
        let pipe = if command == "skills" {
            self.inner.codex.connection(self).await?
        } else {
            self.codex_pipe(id, cwd, settings).await?
        };
        if matches!(command, "compact" | "review")
            && let Some(resume) = self.native_id(id)
            && !lock(&self.inner.codex.ephemeral).contains(id)
            && self.threads().get(id).is_some_and(|r| r.codex_applied.as_ref() != Some(settings) && !r.has_no_turn())
        {
            codex::open(self, &pipe, cwd, Some(&resume), thread.model.as_deref(), settings, false).await?;
            if let Some(r) = self.threads_mut().get_mut(id) {
                r.codex_applied = Some(settings.clone());
            }
        }
        match command {
            "compact" => {
                codex::call(&pipe, "thread/compact/start", json!({"threadId":id})).await?;
                Ok(said("compacted", "Context compaction started.".into()))
            }
            "review" => {
                let (target, about) = codex::review_target(argument);
                let reply = codex::call(&pipe, "review/start", json!({"threadId":id,"target":target})).await?;
                if let Some(turn) = reply["turn"]["id"].as_str() && reply["reviewThreadId"].as_str().is_none_or(|t| t == id) {
                    self.publish_event(id, Some(turn), Payload::TurnStarted { turn_id: turn.to_owned(), model: None });
                }
                Ok(said("review_started", format!("Review started for {about}.")))
            }
            "mcp" => Ok(said("info", codex::mcp_summary(&codex::call(&pipe, "mcpServerStatus/list", json!({"threadId":id})).await?))),
            "skills" => Ok(said("info", codex::skills_summary(&codex::call(&pipe, "skills/list", codex::skills_params(cwd)).await?))),
            _ => Err("unknown_thread_command".into()),
        }
    }

    async fn fork(&self, id: &str, ephemeral: bool) -> Result<HarnessThreadSummary> {
        let parent = self.summary(id)?;
        if api_agent::enabled(&parent.settings) { return Err("unsupported_in_api_mode".into()); }
        self.authorize_turn(&parent.settings)?;
        let shared = !ephemeral && parent.remote_shared;
        let title = if ephemeral { parent.title.clone() } else { fork_title(&parent.title) };
        match &parent.settings {
            ProviderSettings::Codex(settings) => {
                // History that was copied, or came from another CLI or API credits, has no Codex rollout to fork.
                // Creation takes its own lifecycle and create locks.
                let unstarted = self.native_id(id).is_none();
                if self.threads().get(id).is_some_and(|r| (unstarted || r.has_no_turn()) && r.has_conversation()) {
                    let req = CreateThreadReq {
                        provider: Provider::Codex, cwd: parent.cwd, settings: Some(parent.settings),
                        continue_from: Some(ContinueFrom { provider: Provider::Codex, session_id: id.into() }),
                        fork: true, wait_for_prompt: true, resume_id: None, initial_prompt: None, create_worktree: false, command_id: None,
                    };
                    return self.create_with_metadata(req, None, shared, ephemeral).await;
                }
                self.inner.codex.retire_if_updated(self).await;
                let _guard = self.inner.codex.lifecycle.read().await;
                let pipe = self.codex_pipe(id, parent.cwd.as_deref(), settings).await?;
                if ephemeral && (pipe.old_login() || pipe.retired.load(Ordering::Acquire)) { return Err("turn_in_progress".into()); }
                let params = codex::fork_params(id, ephemeral, parent.cwd.as_deref(), settings)?;
                let forked = match codex::call(&pipe, "thread/fork", params).await {
                    Ok(f) => f,
                    Err(e) => {
                        let unstarted = self.threads().get(id).is_none_or(|r| r.has_no_turn() && !r.has_conversation());
                        return Err(if unstarted { "side_requires_turn".into() } else { e });
                    }
                };
                let child_id = string(&forked["thread"], "id").ok_or("missing thread.id")?;
                let child = Self::new_summary(
                    child_id.clone(), Some(child_id.clone()), Provider::Codex, title.clone(), parent.cwd.clone(),
                    parent.settings.clone(), string(&forked, "model").or_else(|| parent.model.clone()), shared,
                );
                let child = self.insert_with_source(child, pipe.generation.clone(), Some(&parent))?;
                if ephemeral { self.inner.codex.note_ephemeral(&child_id); }
                self.publish_event(&child_id, None, Payload::ThreadUpdated { thread: child });
                if !ephemeral {
                    codex::restore_forked(self, &child_id, &forked["thread"]["turns"]);
                    if forked["thread"]["name"].as_str() != Some(title.as_str()) {
                        codex::set_name(&pipe, &child_id, &title).await;
                    }
                }
                {
                    let mut threads = self.threads_mut();
                    let untold = threads.get(id).and_then(|r| r.preamble.clone());
                    if let Some(r) = threads.get_mut(&child_id) {
                        r.waiting_for_prompt = untold.is_some();
                        r.preamble = untold;
                        r.ready = true;
                    }
                }
                self.schedule_persist();
                let child = self.summary(&child_id)?;
                self.roster_changed(child.remote_shared);
                Ok(child)
            }
            ProviderSettings::Antigravity(settings) => {
                let (no_turn, has_conv, prior, untold) = {
                    let threads = self.threads();
                    let r = threads.get(id).filter(|r| self.visible(r)).ok_or("thread_not_found")?;
                    (r.has_no_turn(), r.has_conversation(), prior_from_snapshot(&r.state.snapshot), r.preamble.clone())
                };
                let fallback_continue = || {
                    let req = CreateThreadReq {
                        provider: Provider::Antigravity,
                        cwd: parent.cwd.clone(),
                        settings: Some(parent.settings.clone()),
                        continue_from: Some(ContinueFrom { provider: Provider::Antigravity, session_id: id.into() }),
                        fork: true,
                        wait_for_prompt: true,
                        resume_id: None,
                        initial_prompt: None,
                        create_worktree: false,
                        command_id: None,
                    };
                    self.create_with_metadata(req, None, shared, false)
                };
                let Some(parent_sid) = self.native_id(id).filter(|_| !no_turn) else {
                    if !ephemeral {
                        return fallback_continue().await;
                    }
                    return Err(if no_turn && !has_conv { "side_requires_turn".into() } else { "thread_command_unsupported".into() });
                };
                let child_id = uid();
                let child = Self::new_summary(
                    child_id.clone(), None, Provider::Antigravity, title, parent.cwd.clone(),
                    parent.settings.clone(), parent.model.clone(), shared,
                );
                let child_epoch = child.epoch.clone();
                let child = self.insert_with_source(child, uid(), Some(&parent))?;
                self.publish_event(&child_id, None, Payload::ThreadUpdated { thread: child });
                if let Err(e) = self.inner.antigravity.fork_acp(
                    self, id, &parent_sid, &child_id, parent.cwd.as_deref(), settings,
                ).await {
                    let _ = Self::local(self.inner.clone()).discard(&child_id, &child_epoch, false).await;
                    if !ephemeral {
                        return fallback_continue().await;
                    }
                    return Err(e);
                }
                if !ephemeral
                    && !prior.messages.is_empty()
                    && self.threads().get(&child_id).is_some_and(|r| r.state.snapshot.items.is_empty())
                {
                    self.seed_history(&child_id, &prior);
                }
                {
                    let mut threads = self.threads_mut();
                    if let Some(r) = threads.get_mut(&child_id) {
                        r.waiting_for_prompt = untold.is_some();
                        r.preamble = untold;
                        r.native_unstarted = false;
                        r.ready = true;
                    }
                }
                self.schedule_persist();
                let child = self.summary(&child_id)?;
                self.roster_changed(child.remote_shared);
                Ok(child)
            }
            ProviderSettings::Claude(_) => Err("thread_command_unsupported".into()),
        }
    }

    pub async fn side_question_command(&self, id: &str, question: &str, history: &[SideExchange], cmd: &str) -> Result<SideQuestionResponse> {
        self.require_write()?;
        let fingerprint = json!(["side_question", question, history]).to_string();
        let (rx, tx) = {
            let mut threads = self.threads_mut();
            let r = threads.get_mut(id).filter(|r| self.visible(r)).ok_or("thread_not_found")?;
            self.authorize_turn(&r.state.snapshot.thread.settings)?;
            r.commands.reserve(&self.command_key(cmd), fingerprint)?
        };
        // Keep the answer across disconnects without occupying the turn/interrupt queue.
        if let Some(tx) = tx {
            let (m, tid, question, history) = (self.clone(), id.to_owned(), question.to_owned(), history.to_vec());
            tokio::spawn(async move {
                let answer = m.ask_side_question(&tid, &question, &history).await;
                tx.send_replace(Some(answer.map(Receipt::SideAnswer)));
            });
        }
        let answer = receipt(rx).await?;
        self.ensure_visible(id)?;
        match answer {
            Receipt::SideAnswer(response) => Ok(response),
            _ => Err("command_id_conflict".into()),
        }
    }

    pub async fn ask_side_question(&self, id: &str, question: &str, history: &[SideExchange]) -> Result<SideQuestionResponse> {
        self.require_write()?;
        let thread = self.summary(id)?;
        self.authorize_turn(&thread.settings)?;
        if question.trim().is_empty() { return Err("empty_question".into()); }
        let can_relaunch = {
            let mut threads = self.threads_mut();
            let Some(r) = threads.get_mut(id).filter(|r| self.visible(r)) else {
                return Err("thread_not_found".into());
            };
            if r.preamble.is_some() { return Err(claude::SIDE_QUESTION_UNSUPPORTED.into()); }
            r.last_activity = Instant::now();
            r.state.snapshot.thread.native_resume_id.is_some() || (r.last_started.is_none() && !r.has_conversation())
        };
        let pipe = match self.pipe(id) {
            Ok(p) if thread.provider == Provider::Claude && !p.old_login() => p,
            Err(_)
                if thread.provider == Provider::Claude
                    && thread.active_turn_id.is_none()
                    && can_relaunch
                    && !api_agent::enabled(&thread.settings) =>
            {
                match self.turn_pipe(&thread).await {
                    Ok(p) if !p.old_login() => p,
                    _ => return Err(claude::SIDE_QUESTION_UNSUPPORTED.into()),
                }
            }
            _ => return Err(claude::SIDE_QUESTION_UNSUPPORTED.into()),
        };
        claude::side_question(&pipe, question, history).await
    }

    /// `/speckit.plan` can be a command or a file, so a name with a dot has to be in the CLI's list of commands.
    async fn is_command(&self, thread: &HarnessThreadSummary, prompt: &str) -> bool {
        if commands::is_slash_command(prompt) { return true; }
        let Some(name) = prompt.split_whitespace().next().and_then(|w| w.strip_prefix('/')) else { return false };
        name.contains('.') && !name.contains('/') && self.thread_commands(thread).await.iter().any(|e| e.trigger == "/" && e.name == name)
    }

    async fn outgoing(&self, thread: &HarnessThreadSummary, prompt: &str) -> (String, bool) {
        let command = self.is_command(thread, prompt).await;
        // After try_handle_inline_slash, Codex turn/start passes text straight to TurnInput::UserInput
        // (codex-rs/app-server/src/request_processors/turn_processor.rs, turn_start_inner). It parses no slash commands.
        if (!command || thread.provider == Provider::Codex)
            && let Some(r) = self.threads_mut().get_mut(&thread.thread_id) && let Some(preamble) = &r.preamble
        {
            r.sent_preamble = Some(preamble.clone());
            return (format!("{preamble}{prompt}"), true);
        }
        (if command { prompt.trim_start() } else { prompt }.into(), false)
    }

    /// Lets a CLI that came back to the chat start over when its old session cannot be resumed, e.g. because the CLI
    /// has since deleted it: it is then told the whole chat. Returns what [`Self::recall_session`] needs to undo this,
    /// or `None` if the CLI did not just come back.
    fn forget_session(&self, id: &str) -> Option<CliSession> {
        let mut kept = None;
        self.publish(id, None, |r| {
            let mut thread = r.state.snapshot.thread.clone();
            let provider = thread.provider;
            let waiting = thread.cli_sessions.iter_mut().find(|s| s.provider == provider && s.native_resume_id.is_some())?;
            kept = Some(waiting.clone());
            (waiting.native_resume_id, waiting.seen_item_id) = (None, None);
            thread.native_resume_id = None;
            thread.native_synced_at = None;
            thread.native_synced_message_count = None;
            r.preamble = handover(&r.state.snapshot, None);
            Some(Payload::ThreadUpdated { thread })
        });
        kept
    }
    fn recall_session(&self, id: &str, kept: CliSession) {
        self.publish(id, None, |r| {
            let mut thread = r.state.snapshot.thread.clone();
            let waiting = thread.cli_sessions.iter_mut().find(|s| s.provider == kept.provider)?;
            r.preamble = handover(&r.state.snapshot, kept.seen_item_id.as_deref());
            thread.native_resume_id = kept.native_resume_id.clone();
            thread.native_synced_at = kept.last_seen_at.clone();
            thread.native_synced_message_count = kept.last_seen_message_count;
            *waiting = kept;
            Some(Payload::ThreadUpdated { thread })
        });
    }

    /// The CLI in charge has been told what it missed.
    fn handed_over(&self, id: &str) {
        let mut was_waiting = false;
        self.publish(id, None, |r| {
            was_waiting = std::mem::take(&mut r.waiting_for_prompt);
            r.native_unstarted = false;
            r.preamble = None;
            let mut thread = r.state.snapshot.thread.clone();
            let provider = thread.provider;
            thread.cli_sessions.retain(|s| s.provider != provider);
            (thread.cli_sessions.len() != r.state.snapshot.thread.cli_sessions.len()).then_some(Payload::ThreadUpdated { thread })
        });
        if was_waiting { self.schedule_persist(); }
    }

    fn finish(&self, id: &str, turn: &str, status: &str, error: Option<String>) {
        self.publish_event(id, Some(turn), Payload::TurnCompleted { turn_id: turn.into(), status: status.into(), error })
    }

    // A disconnect may already have ended the turn.
    fn finish_failed(&self, id: &str, turn: &str, error: &str) {
        self.publish(id, Some(turn), |r| {
            (r.state.snapshot.thread.active_turn_id.as_deref() == Some(turn)).then(|| Payload::TurnCompleted {
                turn_id: turn.into(), status: "failed".into(), error: Some(error.into()),
            })
        });
    }

    fn steer_item(turn: &str, input: &str) -> Payload {
        Self::steer_item_with_attachments(turn, input, &[])
    }

    fn steer_item_with_attachments(turn: &str, input: &str, images: &[Attachment]) -> Payload {
        let meta = if images.is_empty() { Value::Null } else { attachment_metadata_json(images, false) };
        let mut user = item(uid(), Some(turn), ChatItemKind::Message, meta);
        user.role = ChatRole::User;
        user.text = input.into();
        Payload::ItemUpserted { item: user }
    }

    fn withdraw_steer_approvals(&self, id: &str, turn: &str) -> Result<Vec<Value>> {
        let withdrawn: Vec<_> = {
            let threads = self.threads();
            let r = threads.get(id).ok_or("thread_not_found")?;
            if r.state.snapshot.thread.active_turn_id.as_deref() != Some(turn) { return Err("turn_mismatch".into()); }
            lock(&self.inner.approvals.pending)
                .extract_if(|_, a| a.thread == id)
                .map(|(k, a)| { a.cancelled.store(true, Ordering::Release); drop(a.tx); (k, a.denial) })
                .collect()
        };
        let mut denials = Vec::with_capacity(withdrawn.len());
        for (approval_id, denial) in withdrawn {
            self.publish_event(id, Some(turn), Payload::ApprovalResolved { approval_id, decision: "cancel".into() });
            denials.push(denial);
        }
        Ok(denials)
    }

    pub async fn steer_turn(&self, id: &str, expected: &str, prompt: &str, cmd: &str) -> Result<()> {
        self.steer_turn_with_attachments(id, expected, prompt, &[], cmd).await
    }

    pub async fn steer_turn_with_attachments(
        &self, id: &str, expected: &str, prompt: &str, attachments: &[AttachmentRef], cmd: &str,
    ) -> Result<()> {
        self.require_write()?;
        let args = if attachments.is_empty() {
            json!(["steer", expected, prompt])
        } else {
            json!(["steer", expected, prompt, attachments])
        };
        let (m, tid, turn, input, attachments) = (
            self.clone(),
            id.to_owned(),
            expected.to_owned(),
            prompt.to_owned(),
            attachments.to_vec(),
        );
        self.dispatch(id, cmd, args, async move {
            let thread = m.summary(&tid)?;
            if thread.active_turn_id.as_ref() != Some(&turn) || thread.status == ThreadRunStatus::Stopping {
                return Err("turn_mismatch".into());
            }
            m.authorize_turn(&thread.settings)?;
            if api_agent::enabled(&thread.settings) {
                let images = m.validate_attachments(&attachments)?;
                m.steer_native_turn(&thread, &turn, &input, &images).await?;
                return Ok(Receipt::Done);
            }
            if thread.provider == Provider::Codex && m.lacks_approvals() {
                let applied = m.threads().get(&tid).and_then(|t| t.codex_applied.clone()).ok_or("approval_scope_required")?;
                if applied.approval_policy.is_none() || applied.sandbox_mode.is_none() { return Err("approval_scope_required".into()); }
                m.authorize_turn(&ProviderSettings::Codex(applied))?;
            }
            if m.try_handle_inline_slash(&tid, &thread, &input, !attachments.is_empty(), true).await?.is_some() {
                return Ok(Receipt::Done);
            }
            let images = m.validate_attachments(&attachments)?;
            // As in `outgoing`: a CLI only takes a slash command that comes first.
            let said: &str = if m.is_command(&thread, &input).await { input.trim_start() } else { &input };
            if thread.provider == Provider::Antigravity {
                if !m.inner.antigravity.steer_acp_turn_with_attachments(&m, &tid, said, &images).await? {
                    m.inner.antigravity.steer_stream_turn_with_attachments(&m, &tid, &turn, said, &images).await?;
                }
                return Ok(Receipt::Done);
            }
            let pipe = m.pipe(&tid)?;
            if thread.provider == Provider::Claude {
                let frame = if images.is_empty() {
                    claude_user(said, &[])?
                } else {
                    let (s, imgs) = (said.to_owned(), images.clone());
                    tokio::task::spawn_blocking(move || claude_user(&s, &imgs))
                        .await
                        .map_err(|_| "attachment_not_found")??
                };
                for denial in m.withdraw_steer_approvals(&tid, &turn)? { pipe.send(denial).await?; }
                m.publish_event(&tid, Some(&turn), Self::steer_item_with_attachments(&turn, &input, &images));
                pipe.send(frame).await?;
            } else {
                for denial in m.withdraw_steer_approvals(&tid, &turn)? { pipe.send(denial).await?; }
                let skills = codex::mentioned_skills(&pipe, thread.cwd.as_deref(), &input).await;
                let (wire_input, notes) = codex::input(said, &images, &skills);
                if !images.is_empty()
                    && let Some(t) = m.threads_mut().get_mut(&tid)
                {
                    t.pending_codex_steer_attachments.push_back(PendingCodexAttachments {
                        prompt: input.clone(),
                        turn_id: Some(turn.clone()),
                        item_id: None,
                        metadata: attachment_metadata_json(&images, false),
                        notes,
                    });
                }
                if let Err(e) = codex::call(&pipe, "turn/steer", json!({"threadId":tid,"expectedTurnId":turn,"input":wire_input})).await {
                    if !images.is_empty()
                        && let Some(t) = m.threads_mut().get_mut(&tid)
                        && t.pending_codex_steer_attachments.back().is_some_and(|p| p.item_id.is_none() && p.turn_id.as_ref() == Some(&turn))
                    {
                        t.pending_codex_steer_attachments.pop_back();
                    }
                    return Err(e);
                }
            }
            Ok(Receipt::Done)
        }).await.map(|_| ())
    }

    async fn force_stop_turn(&self, tid: &str, active: &str) {
        let Some((provider, pipe, native_resume_id)) = ({
            let threads = self.threads();
            threads.get(tid).and_then(|r| {
                let t = &r.state.snapshot.thread;
                (t.active_turn_id.as_deref() == Some(active) && t.status == ThreadRunStatus::Stopping)
                    .then(|| (t.provider, lock(&self.inner.children).get(&r.generation).cloned(), t.native_resume_id.clone()))
            })
        }) else {
            return;
        };
        if provider == Provider::Codex {
            if let Some(p) = &pipe {
                self.cancel_approvals(p, tid);
                lock(&p.codex_aliases).remove(tid);
            }
            let detached = {
                let mut threads = self.threads_mut();
                if let Some(r) = threads.get_mut(tid)
                    && r.state.snapshot.thread.active_turn_id.as_deref() == Some(active)
                    && r.state.snapshot.thread.status == ThreadRunStatus::Stopping
                {
                    r.generation = uid();
                    r.codex_settling = None;
                    if !r.codex_settled.iter().any(|t| t == active) {
                        if r.codex_settled.len() >= 8 { r.codex_settled.pop_front(); }
                        r.codex_settled.push_back(active.to_owned());
                    }
                    true
                } else {
                    false
                }
            };
            if !detached {
                return;
            }
            if let Some(p) = pipe {
                let native = native_resume_id.unwrap_or_else(|| tid.to_owned());
                let m = Self::local(self.inner.clone());
                tokio::spawn(async move {
                    m.inner.codex.unsubscribe_thread(&m, &p, &native).await;
                    codex::stop_if_retired(&m, &p);
                });
            }
            self.finish(tid, active, "interrupted", None);
        } else {
            if let Some(p) = pipe {
                p.close().await;
            }
            let still_active = self.threads().get(tid).is_some_and(|r| {
                r.state.snapshot.thread.active_turn_id.as_deref() == Some(active)
            });
            if still_active {
                self.finish(tid, active, "interrupted", None);
            }
        }
    }

    pub async fn interrupt_turn(&self, id: &str, turn: Option<&str>, cmd: &str) -> Result<()> {
        self.require_write()?;
        let (m, tid, expected) = (self.clone(), id.to_owned(), turn.map(str::to_owned));
        self.dispatch(id, cmd, json!(["interrupt", turn]), async move {
            let t = m.summary(&tid)?;
            let active = t.active_turn_id.ok_or("no_active_turn")?;
            if expected.is_some_and(|s| s != active) { return Err("turn_mismatch".into()); }
            if api_agent::enabled(&t.settings) { m.stop_native_turn(&tid).await; return Ok(Receipt::Done); }
            if t.status == ThreadRunStatus::Stopping {
                m.force_stop_turn(&tid, &active).await;
                return Ok(Receipt::Done);
            }
            let p = m.pipe(&tid)?;
            let mut previous = None;
            m.publish(&tid, Some(&active), |r| {
                let mut thread = r.state.snapshot.thread.clone();
                if thread.active_turn_id.as_ref() != Some(&active) { return None; }
                previous = Some(std::mem::replace(&mut thread.status, ThreadRunStatus::Stopping));
                Some(Payload::ThreadUpdated { thread })
            });
            let stopped = match t.provider {
                Provider::Codex => codex::call(&p, "turn/interrupt", json!({"threadId":tid,"turnId":active})).await.map(|_| ()),
                Provider::Claude => match claude::control(&p, json!({"subtype":"interrupt"})).await {
                    Err(e) if e == "rpc_timeout" => { p.close().await; Ok(()) }
                    other => other.map(|_| ()),
                },
                Provider::Antigravity => match m.inner.antigravity.cancel_acp(&p).await {
                    Some(res) => res,
                    None => { p.close().await; Ok(()) }
                },
            };
            if let Err(e) = stopped {
                m.publish(&tid, Some(&active), |r| {
                    let mut thread = r.state.snapshot.thread.clone();
                    if thread.active_turn_id.as_ref() != Some(&active) || thread.status != ThreadRunStatus::Stopping { return None; }
                    thread.status = previous?;
                    Some(Payload::ThreadUpdated { thread })
                });
                return Err(e);
            }
            let (weak, watch_tid, watch_turn) = (Arc::downgrade(&m.inner), tid.clone(), active.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if let Some(inner) = weak.upgrade() && !inner.closed.load(Ordering::Acquire) {
                    HarnessManager::local(inner).force_stop_turn(&watch_tid, &watch_turn).await;
                }
            });
            Ok(Receipt::Done)
        }).await.map(|_| ())
    }

    async fn apply_settings(&self, id: &str, mut settings: ProviderSettings) -> Result<()> {
        let t = self.summary(id)?;
        let mut baseline = t.settings.clone();
        self.pin_remote_defaults(&mut baseline);
        self.pin_remote_defaults(&mut settings);
        validate_settings(&settings)?;
        self.authorize_settings(Some(&baseline), &settings)?;
        let billing_changed = t.settings.api_credit_account_id() != settings.api_credit_account_id();
        if billing_changed && t.active_turn_id.is_some() { return Err("turn_active".into()); }
        if settings.provider() != t.provider { return Err("settings_provider_mismatch".into()); }
        let transport_changed = api_agent::enabled(&t.settings) != api_agent::enabled(&settings);
        if transport_changed && api_agent::enabled(&settings) { api_agent::workspace_async(t.cwd.clone()).await?; }
        let mut resolved = None;
        match (&t.settings, &settings) {
            (ProviderSettings::Claude(o), ProviderSettings::Claude(n)) => resolved = claude::live_settings(self, id, o, n).await?,
            (ProviderSettings::Codex(_), ProviderSettings::Codex(s)) => { codex::sandbox(s)?; }
            (ProviderSettings::Antigravity(o), ProviderSettings::Antigravity(n))
                if o == n || transport_changed || api_agent::enabled(&settings) => {}
            (ProviderSettings::Antigravity(o), ProviderSettings::Antigravity(n)) => {
                if t.active_turn_id.is_some() { return Err("turn_active".into()); }
                if let Ok(pipe) = self.pipe(id) {
                    match self.inner.antigravity.apply_acp_settings(&pipe, o, n).await {
                        Ok(new_model) => {
                            resolved = new_model
                                .or_else(|| (o.model.is_some() && n.model.is_none()).then_some(t.model).flatten());
                        }
                        Err(_) => pipe.close_gracefully().await,
                    }
                }
            }
            _ => return Err("settings_provider_mismatch".into()),
        }
        let leaving_empty = transport_changed && api_agent::enabled(&settings) && self.native_id(id).is_none();
        if billing_changed && (api_agent::enabled(&t.settings) || api_agent::enabled(&settings)) {
            let old = {
                let mut threads = self.threads_mut();
                let r = threads.get_mut(id).ok_or("thread_not_found")?;
                if transport_changed {
                    r.waiting_for_prompt = false;
                    if api_agent::enabled(&settings) {
                        r.native_history.seed(t.provider, snapshot_messages(&r.state.snapshot));
                    } else {
                        r.preamble = continuation_from_snapshot(&r.state.snapshot);
                        r.waiting_for_prompt = r.preamble.is_some();
                        r.native_history = Default::default();
                    }
                    r.native_unstarted = r.waiting_for_prompt && r.state.snapshot.thread.native_resume_id.is_none();
                }
                r.last_started = None;
                r.codex_applied = None;
                std::mem::replace(&mut r.generation, uid())
            };
            let pipe = lock(&self.inner.children).get(&old).cloned();
            if let Some(pipe) = pipe {
                lock(&pipe.codex_aliases).remove(id);
                if t.provider == Provider::Antigravity { pipe.close_gracefully().await; }
            }
        }
        self.modify_summary(id, |t| {
            if billing_changed {
                if leaving_empty { t.native_resume_id = None; }
                t.api_credit_route = None;
                t.model = settings.model().map(str::to_owned);
            }
            if let Some(model) = resolved.or_else(|| settings.model().map(str::to_owned)) {
                t.model = Some(model);
            } else if t.settings.model().is_some() {
                t.model = None;
            }
            t.settings = settings;
        });
        Ok(())
    }

    /// Lets another CLI carry the chat on. Every CLI keeps a session of its own in the chat: one that was here before
    /// resumes it and is told only what it missed, a new one is told the chat so far. `settings` defaults to what that
    /// CLI last ran with here.
    #[allow(dead_code)] // Called by the desktop API.
    pub async fn switch_cli(&self, id: &str, provider: Provider, settings: Option<ProviderSettings>, cmd: &str) -> Result<HarnessThreadSummary> {
        if self.is_remote() { return Err("forbidden".into()); }
        if settings.as_ref().is_some_and(|s| s.provider() != provider) { return Err("settings_provider_mismatch".into()); }
        let (m, tid, args) = (self.clone(), id.to_owned(), json!(["switch", provider, settings]));
        match self.dispatch(id, cmd, args, async move {
            m.hand_to_cli(&tid, provider, settings).await?;
            Ok(Receipt::Created(Box::new(m.summary(&tid)?)))
        }).await? {
            Receipt::Created(t) => Ok(self.project_summary(*t)),
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn hand_to_cli(&self, id: &str, provider: Provider, settings: Option<ProviderSettings>) -> Result<()> {
        let old = self.summary(id)?;
        if old.provider == provider {
            return match settings { Some(settings) => self.apply_settings(id, settings).await, None => Ok(()) };
        }
        let before = old.cli_sessions.iter().find(|s| s.provider == provider);
        // The full name behind an alias such as `sonnet`, unless another model is asked for now.
        let resolved = before.filter(|s| settings.as_ref().is_none_or(|n| n.model() == s.settings.model())).and_then(|s| s.model.clone());
        let settings = settings.or_else(|| before.map(|s| s.settings.clone())).unwrap_or_else(|| ProviderSettings::default_for(provider));
        // API credit billing is turned on by itself, never as part of a switch.
        if settings.api_credit_account_id().is_some() { return Err("unsupported_in_api_mode".into()); }
        validate_settings(&settings)?;
        let busy = || self.threads().get(id).is_none_or(|r| {
            r.closing || r.state.snapshot.thread.active_turn_id.is_some() || !r.state.snapshot.pending_approvals.is_empty()
        });
        if busy() { return Err("turn_active".into()); }
        let native_api = api_agent::enabled(&old.settings);
        if old.provider != Provider::Codex && !native_api && let Ok(pipe) = self.pipe(id) {
            // The CLI may still be writing its last turn to the transcript it will be resumed from.
            let settled = self.threads().get(id).map(|r| r.last_activity + TRANSCRIPT_GRACE);
            if let Some(settled) = settled { tokio::time::sleep_until(settled).await; }
            if busy() { return Err("turn_active".into()); }
            pipe.close_gracefully().await;
            self.revoke_claude_api_session(id);
        }
        let before_snapshot = old.cli_sessions.iter().find(|s| s.provider == provider).cloned();
        let old_disk = if !native_api && !old.detached_from_native && let Some(old_sid) = old.native_resume_id.clone() {
            let p = old.provider;
            timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || host::session_stamp(p, &old_sid)))
                .await.ok().and_then(std::result::Result::ok).flatten()
        } else {
            None
        };
        let target_disk = if let Some(ref b) = before_snapshot
            && !b.detached
            && let Some(target_sid) = b.native_resume_id.clone()
        {
            timeout(Duration::from_secs(2), tokio::task::spawn_blocking(move || host::session_stamp(provider, &target_sid)))
                .await.ok().and_then(std::result::Result::ok).flatten()
        } else {
            None
        };
        let check_now = Utc::now();
        let (mut left, mut marker) = (None, None);
        self.publish(id, None, |r| {
            let snap = &r.state.snapshot;
            if r.closing || snap.thread.active_turn_id.is_some() || !snap.pending_approvals.is_empty() { return None; }
            let mut thread = snap.thread.clone();
            let mut take = |p: Provider| thread.cli_sessions.iter().position(|s| s.provider == p).map(|at| thread.cli_sessions.remove(at));
            let (waiting, returning) = (take(old.provider), take(provider));
            let was_untold = r.preamble.is_some();
            let old_baseline_at = if was_untold {
                waiting.as_ref().and_then(|s| s.last_seen_at.clone())
                    .or_else(|| fallback_cli_session_timestamp(&snap.items, old.provider, waiting.as_ref().and_then(|s| s.seen_item_id.as_deref())))
            } else {
                thread.native_synced_at.clone().or_else(|| fallback_item_timestamp(&snap.items, None))
            };
            let old_baseline_count = if was_untold {
                waiting.as_ref().and_then(|s| s.last_seen_message_count)
            } else {
                thread.native_synced_message_count
            };
            let old_diverged = !thread.detached_from_native
                && !waiting.as_ref().is_some_and(|s| s.detached)
                && old_disk.as_ref().is_some_and(|d| {
                    is_externally_diverged(old_baseline_at.as_deref(), old_baseline_count, d.updated_at, d.message_count, d.active, false, check_now)
                });
            let seen_item_id = if old_diverged || thread.native_resume_id.is_none() || thread.detached_from_native || native_api { None }
                else if was_untold { waiting.as_ref().and_then(|s| s.seen_item_id.clone()) }
                else { snap.items.last().map(|i| i.id.clone()) };
            let mut kept = thread.settings.clone();
            kept.clear_api_credit_account();
            let (raw_native, model) = (thread.native_resume_id.take(), thread.model.take());
            let old_detached = thread.detached_from_native || old_diverged || waiting.as_ref().is_some_and(|s| s.detached);
            // Codex can start a turn and be interrupted before its first echo.
            let native_resume_id = raw_native.filter(|_| !old_detached && !r.native_unstarted && (old.provider == Provider::Codex || !snap.items.is_empty()));
            let (old_last_seen_at, old_last_seen_count) = if native_resume_id.is_none() {
                (None, None)
            } else if was_untold {
                (old_baseline_at, old_baseline_count)
            } else if let Some(ref d) = old_disk && old_baseline_count.is_none() {
                let disk_at = d.updated_at.to_rfc3339();
                let picked = match old_baseline_at.as_deref().and_then(|s| parse_rfc3339_utc(Some(s))) {
                    Some(prev) if prev > d.updated_at => Some(prev.to_rfc3339()),
                    _ => Some(disk_at),
                };
                (picked, Some(d.message_count))
            } else {
                let at = old_baseline_at.or_else(|| seen_item_id.as_deref().and_then(|sid| fallback_item_timestamp(&snap.items, Some(sid)))).or_else(|| (!snap.items.is_empty()).then(now));
                (at, old_baseline_count)
            };
            thread.cli_sessions.push(CliSession {
                provider: old.provider,
                native_resume_id,
                settings: kept,
                model,
                seen_item_id,
                last_seen_at: old_last_seen_at,
                last_seen_message_count: old_last_seen_count,
                detached: old_detached,
            });
            let target_diverged = returning.as_ref().is_some_and(|s| {
                s.detached || (s.native_resume_id.is_some() && target_disk.as_ref().is_some_and(|d| {
                    let base_at = s.last_seen_at.clone().or_else(|| fallback_cli_session_timestamp(&snap.items, provider, s.seen_item_id.as_deref()));
                    is_externally_diverged(base_at.as_deref(), s.last_seen_message_count, d.updated_at, d.message_count, d.active, true, check_now)
                }))
            });
            let (native, model, seen, ret_last_seen_at, ret_last_seen_count) = match returning {
                Some(s) if !target_diverged => (s.native_resume_id, s.model, s.seen_item_id, s.last_seen_at, s.last_seen_message_count),
                Some(s) => (None, s.model, None, None, None),
                None => (None, None, None, None, None),
            };
            let untold = handover(snap, seen.as_deref());
            if untold.is_some() {
                thread.cli_sessions.push(CliSession {
                    provider,
                    native_resume_id: native.clone(),
                    settings: settings.clone(),
                    model,
                    seen_item_id: seen,
                    last_seen_at: ret_last_seen_at.clone(),
                    last_seen_message_count: ret_last_seen_count,
                    detached: false,
                });
            }
            marker = Some(cli_switch_marker(snap, old.provider, provider));
            thread.provider = provider;
            thread.native_resume_id = native;
            thread.native_synced_at = ret_last_seen_at;
            thread.native_synced_message_count = ret_last_seen_count;
            thread.detached_from_native = false;
            thread.model = resolved.or_else(|| settings.model().map(str::to_owned));
            thread.settings = settings;
            thread.status = ThreadRunStatus::Idle;
            (thread.last_error, thread.interrupted_reason, thread.api_credit_route) = (None, None, None);
            thread.updated_at = now();
            left = Some(std::mem::replace(&mut r.generation, uid()));
            r.waiting_for_prompt = false;
            r.native_unstarted = false;
            r.login_turn = None;
            r.preamble = untold;
            r.native_history = Default::default();
            (r.sent_preamble, r.last_started, r.codex_applied, r.pending_codex_attachments) = (None, None, None, None);
            r.pending_codex_steer_attachments.clear();
            (r.codex_settling, r.agy_stream) = (None, Default::default());
            Some(Payload::ThreadUpdated { thread })
        });
        let left = left.ok_or("turn_active")?;
        let pipe = lock(&self.inner.children).get(&left).cloned();
        if let Some(pipe) = pipe {
            lock(&pipe.codex_aliases).remove(id);
            if old.provider == Provider::Codex { codex::stop_if_retired(self, &pipe); }
        }
        if let Some(item) = marker.flatten() { self.publish_event(id, None, Payload::ItemUpserted { item }); }
        Ok(())
    }

    async fn retire_stale_external_thread(&self, id: &str, expected_epoch: &str, expected_seq: u64) -> bool {
        let (pipe, shared, is_codex, native) = {
            let mut threads = self.threads_mut();
            let Some(r) = threads.get_mut(id) else { return false };
            let snap = &r.state.snapshot;
            let t = &snap.thread;
            let still_stale = !r.closing && !r.commands.pending()
                && snap.epoch == expected_epoch
                && snap.seq == expected_seq
                && t.status == ThreadRunStatus::Idle
                && t.active_turn_id.is_none()
                && t.pending_approval_count == 0
                && snap.pending_approvals.is_empty()
                && t.cli_sessions.is_empty()
                && r.preamble.is_none()
                && !r.waiting_for_prompt
                && !t.detached_from_native
                && !api_agent::enabled(&t.settings);
            if !still_stale { return false; }
            r.closing = true;
            let pipe = lock(&self.inner.children).get(&r.generation).cloned();
            if let Some(pipe) = &pipe {
                lock(&pipe.codex_aliases).remove(id);
            }
            if let Some(cancel) = r.native_cancel.take() { cancel.send_replace(true); }
            r.native_history = Default::default();
            (pipe, t.remote_shared, t.provider == Provider::Codex, t.native_resume_id.clone())
        };
        self.roster_changed(shared);
        lock(&self.inner.approvals.pending).retain(|_, a| {
            if a.thread == id { a.cancelled.store(true, Ordering::Release); }
            a.thread != id
        });
        self.revoke_claude_api_session(id);
        if is_codex {
            self.threads_mut().remove(id);
            self.schedule_persist();
            if let Some(pipe) = pipe {
                codex::stop_if_retired(self, &pipe);
                if let Some(native) = &native { self.inner.codex.unsubscribe_thread(self, &pipe, native).await; }
            }
        } else if let Some(pipe) = pipe {
            let (m, tid) = (self.clone(), id.to_owned());
            let _ = tokio::spawn(async move { pipe.close_gracefully().await; m.threads_mut().remove(&tid); }).await;
        } else {
            self.threads_mut().remove(id);
        }
        self.schedule_persist();
        true
    }

    /// Reconciles live harness threads against freshly observed native sessions on disk.
    /// Past or waiting CLI links that moved externally are marked detached so the archive reappears
    /// independently and switching back never resumes over an externally diverged session.
    /// Stale idle single-CLI wrappers are retired so the pane hands back cleanly to the live archive.
    pub async fn reconcile_external_sessions(&self, observed: &[ObservedNativeSession]) -> usize {
        if observed.is_empty() { return 0; }
        let mut by_key: HashMap<(Provider, &str), &ObservedNativeSession> = HashMap::with_capacity(observed.len() * 2);
        for s in observed {
            let id = if s.provider == Provider::Codex { codex_thread_id(&s.id) } else { s.id.as_str() };
            by_key.entry((s.provider, s.id.as_str())).or_insert(s);
            by_key.entry((s.provider, id)).or_insert(s);
            if let Some(rid) = s.resume_id.as_deref() {
                let norm = if s.provider == Provider::Codex { codex_thread_id(rid) } else { rid };
                by_key.entry((s.provider, rid)).or_insert(s);
                by_key.entry((s.provider, norm)).or_insert(s);
            }
        }
        let lookup = |p: Provider, raw: &str| {
            let norm = if p == Provider::Codex { codex_thread_id(raw) } else { raw };
            by_key.get(&(p, raw)).or_else(|| by_key.get(&(p, norm))).copied()
        };
        let now_utc = Utc::now();

        enum Action {
            DetachPast { id: String, providers: Vec<Provider> },
            DetachWaiting { id: String, epoch: String, seq: u64 },
            DetachCurrent { id: String, epoch: String, seq: u64 },
            RetireStale { id: String, epoch: String, seq: u64 },
        }
        let mut actions = Vec::new();
        {
            let threads = self.threads();
            for (id, r) in threads.iter() {
                if r.closing || !r.ready { continue; }
                let snap = &r.state.snapshot;
                let t = &snap.thread;
                let past_diverged: Vec<Provider> = t.cli_sessions.iter().filter_map(|c| {
                    if c.provider == t.provider || c.detached { return None; }
                    let nid = c.native_resume_id.as_deref()?;
                    let disk = lookup(c.provider, nid)?;
                    let base_at = c.last_seen_at.clone()
                        .or_else(|| fallback_cli_session_timestamp(&snap.items, c.provider, c.seen_item_id.as_deref()));
                    is_externally_diverged(base_at.as_deref(), c.last_seen_message_count, disk.updated_at, disk.message_count, disk.active, true, now_utc)
                        .then_some(c.provider)
                }).collect();
                if !past_diverged.is_empty() {
                    actions.push(Action::DetachPast { id: id.clone(), providers: past_diverged });
                }

                // turn/start may already be writing the rollout before the start event arrives.
                if r.commands.pending() { continue; }
                let waiting_diverged = t.active_turn_id.is_none()
                    && t.cli_sessions.iter().any(|c| {
                        if c.provider != t.provider || c.detached { return false; }
                        let Some(nid) = c.native_resume_id.as_deref() else { return false };
                        let Some(disk) = lookup(c.provider, nid) else { return false };
                        let base_at = c.last_seen_at.clone()
                            .or_else(|| fallback_cli_session_timestamp(&snap.items, c.provider, c.seen_item_id.as_deref()));
                        is_externally_diverged(base_at.as_deref(), c.last_seen_message_count, disk.updated_at, disk.message_count, disk.active, true, now_utc)
                    });
                if waiting_diverged {
                    actions.push(Action::DetachWaiting { id: id.clone(), epoch: snap.epoch.clone(), seq: snap.seq });
                    continue;
                }

                if let Some(nid) = t.native_resume_id.as_deref()
                    && !t.detached_from_native
                    && !api_agent::enabled(&t.settings)
                    && let Some(disk) = lookup(t.provider, nid)
                {
                    // The sync baseline advances at completion. Until then our own tool calls,
                    // messages and steers are newer than it, including on a switched CLI whose
                    // native ID differs from the local thread ID. Keep its routing alias intact.
                    if t.active_turn_id.is_some() && (disk.active
                        || lock(&self.inner.children).get(&r.generation).is_some_and(|p| p.alive()))
                    {
                        continue;
                    }
                    let base_at = t.native_synced_at.clone().or_else(|| fallback_item_timestamp(&snap.items, None));
                    if is_externally_diverged(base_at.as_deref(), t.native_synced_message_count, disk.updated_at, disk.message_count, disk.active, false, now_utc) {
                        let is_stale_wrapper = t.status == ThreadRunStatus::Idle
                            && t.active_turn_id.is_none()
                            && t.pending_approval_count == 0
                            && snap.pending_approvals.is_empty()
                            && t.cli_sessions.is_empty()
                            && r.preamble.is_none()
                            && !r.waiting_for_prompt;
                        if is_stale_wrapper {
                            actions.push(Action::RetireStale { id: id.clone(), epoch: snap.epoch.clone(), seq: snap.seq });
                        } else {
                            actions.push(Action::DetachCurrent { id: id.clone(), epoch: snap.epoch.clone(), seq: snap.seq });
                        }
                    }
                }
            }
        }

        let mut changed_count = 0usize;
        let mut any_shared = false;
        for action in actions {
            match action {
                Action::DetachPast { id, providers } => {
                    let mut changed = false;
                    let mut shared = false;
                    self.publish(&id, None, |r| {
                        let mut thread = r.state.snapshot.thread.clone();
                        for c in &mut thread.cli_sessions {
                            if providers.contains(&c.provider) && c.provider != thread.provider && !c.detached && c.native_resume_id.is_some() {
                                c.native_resume_id = None;
                                c.seen_item_id = None;
                                c.last_seen_at = None;
                                c.last_seen_message_count = None;
                                c.detached = true;
                                changed = true;
                            }
                        }
                        shared = thread.remote_shared;
                        changed.then_some(Payload::ThreadUpdated { thread })
                    });
                    if changed { changed_count += 1; any_shared |= shared; }
                }
                Action::DetachWaiting { id, epoch, seq } => {
                    let mut changed = false;
                    let mut shared = false;
                    self.publish(&id, None, |r| {
                        if r.state.snapshot.epoch != epoch || r.state.snapshot.seq != seq || r.commands.pending() { return None; }
                        if r.closing || r.state.snapshot.thread.active_turn_id.is_some() { return None; }
                        let mut thread = r.state.snapshot.thread.clone();
                        let provider = thread.provider;
                        for c in &mut thread.cli_sessions {
                            if c.provider == provider && !c.detached && c.native_resume_id.is_some() {
                                c.native_resume_id = None;
                                c.seen_item_id = None;
                                c.last_seen_at = None;
                                c.last_seen_message_count = None;
                                c.detached = true;
                                changed = true;
                            }
                        }
                        if !changed { return None; }
                        thread.native_resume_id = None;
                        thread.native_synced_at = None;
                        thread.native_synced_message_count = None;
                        r.preamble = handover(&r.state.snapshot, None);
                        shared = thread.remote_shared;
                        Some(Payload::ThreadUpdated { thread })
                    });
                    if changed { changed_count += 1; any_shared |= shared; }
                }
                Action::DetachCurrent { id, epoch, seq } => {
                    let mut changed = false;
                    let mut shared = false;
                    let mut left_gen = None;
                    let mut is_codex = false;
                    self.publish(&id, None, |r| {
                        if r.state.snapshot.epoch != epoch || r.state.snapshot.seq != seq || r.commands.pending() { return None; }
                        if r.closing || r.state.snapshot.thread.detached_from_native || r.state.snapshot.thread.native_resume_id.is_none() {
                            return None;
                        }
                        let mut thread = r.state.snapshot.thread.clone();
                        is_codex = thread.provider == Provider::Codex;
                        thread.native_resume_id = None;
                        thread.detached_from_native = true;
                        thread.native_synced_at = None;
                        thread.native_synced_message_count = None;
                        if thread.active_turn_id.is_none() {
                            left_gen = Some(std::mem::replace(&mut r.generation, uid()));
                            r.preamble = continuation_from_snapshot(&r.state.snapshot);
                            r.waiting_for_prompt = r.preamble.is_some();
                            r.native_unstarted = false;
                            r.codex_applied = None;
                            r.agy_stream = Default::default();
                        }
                        shared = thread.remote_shared;
                        changed = true;
                        Some(Payload::ThreadUpdated { thread })
                    });
                    if let Some(left) = left_gen
                        && let Some(pipe) = lock(&self.inner.children).get(&left).cloned()
                    {
                        lock(&pipe.codex_aliases).remove(&id);
                        if is_codex {
                            codex::stop_if_retired(self, &pipe);
                        } else {
                            tokio::spawn(async move { pipe.close_gracefully().await; });
                        }
                    }
                    if changed { changed_count += 1; any_shared |= shared; }
                }
                Action::RetireStale { id, epoch, seq } => {
                    if self.retire_stale_external_thread(&id, &epoch, seq).await {
                        changed_count += 1;
                    }
                }
            }
        }
        if changed_count > 0 {
            self.roster_changed(any_shared);
            self.schedule_persist();
        }
        changed_count
    }

    /// Manually separates a harness thread from its linked past CLI session or current native session.
    /// Detaching a past CLI session works even while the current CLI is actively running.
    pub async fn detach_native_session(&self, id: &str, provider: Option<Provider>, cmd: &str) -> Result<DetachSessionResp> {
        if self.is_remote() { return Err("forbidden".into()); }
        let (m, tid, args) = (self.clone(), id.to_owned(), json!(["detach", provider]));
        match self.dispatch(id, cmd, args, async move {
            let resp = m.detach_native_session_inner(&tid, provider).await?;
            Ok(Receipt::Detached(Box::new(resp)))
        }).await? {
            Receipt::Detached(mut resp) => {
                resp.thread = self.project_summary(resp.thread);
                Ok(*resp)
            }
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn detach_native_session_inner(&self, id: &str, provider: Option<Provider>) -> Result<DetachSessionResp> {
        let current = self.summary(id)?;
        let past_target = match provider {
            Some(p) if p != current.provider => current.cli_sessions.iter().rev()
                .find(|c| c.provider == p && !c.detached && c.native_resume_id.is_some())
                .map(|c| c.provider),
            None => current.cli_sessions.iter().rev()
                .find(|c| c.provider != current.provider && !c.detached && c.native_resume_id.is_some())
                .map(|c| c.provider),
            _ => None,
        };
        if let Some(target_provider) = past_target {
            let mut detached_id = None;
            let mut shared = false;
            let mut updated = None;
            self.publish(id, None, |r| {
                let mut thread = r.state.snapshot.thread.clone();
                let c = thread.cli_sessions.iter_mut()
                    .find(|c| c.provider == target_provider && c.provider != thread.provider && !c.detached && c.native_resume_id.is_some())?;
                detached_id = c.native_resume_id.take();
                c.seen_item_id = None;
                c.last_seen_at = None;
                c.last_seen_message_count = None;
                c.detached = true;
                shared = thread.remote_shared;
                updated = Some(thread.clone());
                Some(Payload::ThreadUpdated { thread })
            });
            let Some(thread) = updated else { return Err("session_not_linked".into()); };
            self.roster_changed(shared);
            self.schedule_persist();
            return Ok(DetachSessionResp { thread, detached_provider: Some(target_provider), detached_session_id: detached_id });
        }
        if provider.is_some_and(|p| p != current.provider) {
            return Err("session_not_linked".into());
        }
        if current.native_resume_id.is_none() || current.detached_from_native {
            return Err("session_not_linked".into());
        }
        let busy = || self.threads().get(id).is_none_or(|r| {
            r.closing || r.state.snapshot.thread.active_turn_id.is_some() || !r.state.snapshot.pending_approvals.is_empty()
        });
        if busy() { return Err("turn_active".into()); }
        let native_api = api_agent::enabled(&current.settings);
        if current.provider != Provider::Codex && !native_api && let Ok(pipe) = self.pipe(id) {
            let settled = self.threads().get(id).map(|r| r.last_activity + TRANSCRIPT_GRACE);
            if let Some(settled) = settled { tokio::time::sleep_until(settled).await; }
            if busy() { return Err("turn_active".into()); }
            pipe.close_gracefully().await;
            self.revoke_claude_api_session(id);
        }
        let mut detached_id = None;
        let mut left_gen = None;
        let mut shared = false;
        let mut updated = None;
        let mut err_code: Option<&str> = None;
        self.publish(id, None, |r| {
            let snap = &r.state.snapshot;
            if r.closing || snap.thread.active_turn_id.is_some() || !snap.pending_approvals.is_empty() {
                err_code = Some("turn_active");
                return None;
            }
            if snap.thread.native_resume_id.is_none() || snap.thread.detached_from_native {
                err_code = Some("session_not_linked");
                return None;
            }
            let mut thread = snap.thread.clone();
            let cur_provider = thread.provider;
            detached_id = thread.native_resume_id.take();
            thread.detached_from_native = true;
            thread.native_synced_at = None;
            thread.native_synced_message_count = None;
            for c in &mut thread.cli_sessions {
                if c.provider == cur_provider {
                    c.native_resume_id = None;
                    c.seen_item_id = None;
                    c.last_seen_at = None;
                    c.last_seen_message_count = None;
                    c.detached = true;
                }
            }
            left_gen = Some(std::mem::replace(&mut r.generation, uid()));
            r.preamble = continuation_from_snapshot(snap);
            r.waiting_for_prompt = r.preamble.is_some();
            r.native_unstarted = false;
            r.login_turn = None;
            r.native_history = Default::default();
            (r.sent_preamble, r.last_started, r.codex_applied, r.pending_codex_attachments) = (None, None, None, None);
            r.pending_codex_steer_attachments.clear();
            (r.codex_settling, r.agy_stream) = (None, Default::default());
            shared = thread.remote_shared;
            updated = Some(thread.clone());
            Some(Payload::ThreadUpdated { thread })
        });
        if let Some(code) = err_code { return Err(code.into()); }
        let Some(thread) = updated else { return Err("session_not_linked".into()); };
        if let Some(left) = left_gen
            && let Some(pipe) = lock(&self.inner.children).get(&left).cloned()
        {
            lock(&pipe.codex_aliases).remove(id);
            if current.provider == Provider::Codex { codex::stop_if_retired(self, &pipe); }
        }
        self.roster_changed(shared);
        self.schedule_persist();
        Ok(DetachSessionResp { thread, detached_provider: Some(current.provider), detached_session_id: detached_id })
    }

    pub async fn update_settings(&self, id: &str, settings: ProviderSettings) -> Result<HarnessThreadSummary> {
        self.settings_command(id, settings, &uid()).await
    }

    async fn settings_command(&self, id: &str, settings: ProviderSettings, cmd: &str) -> Result<HarnessThreadSummary> {
        self.require_write()?;
        let (m, tid) = (self.clone(), id.to_owned());
        match self.dispatch(id, cmd, json!(["settings", settings]), async move {
            m.apply_settings(&tid, settings).await?;
            Ok(Receipt::Created(Box::new(m.summary(&tid)?)))
        }).await? {
            Receipt::Created(t) => Ok(self.project_summary(*t)),
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn approval_command(&self, id: &str, resolution: ApprovalResolution, cmd: &str) -> Result<()> {
        self.require_approvals()?;
        let args = json!(["resolve", self.is_remote(), id, resolution]).to_string();
        let (rx, tx) = lock(&self.inner.global_commands).reserve(&self.command_key(cmd), args)?;
        if let Some(tx) = tx {
            tx.send_replace(Some(self.resolve_owned_approval(id, resolution).map(Receipt::ApprovalResolved)));
        }
        match receipt(rx).await? {
            Receipt::ApprovalResolved(tid) => self.ensure_visible(&tid),
            _ => Err("command_id_conflict".into()),
        }
    }

    pub fn resolve_approval(&self, id: &str, resolution: ApprovalResolution) -> Result<()> {
        self.resolve_owned_approval(id, resolution).map(|_| ())
    }

    fn resolve_owned_approval(&self, id: &str, resolution: ApprovalResolution) -> Result<String> {
        self.require_approvals()?;
        let pending = {
            let threads = self.threads();
            let mut pending = lock(&self.inner.approvals.pending);
            let a = pending.get(id).ok_or(if self.is_remote() { "thread_not_found" } else { "approval_not_pending" })?;
            let thread = threads.get(&a.thread).filter(|t| self.visible(t)).ok_or("thread_not_found")?;
            if self.is_remote()
                && (a.api_turn.is_some() || thread.state.snapshot.thread.settings.api_credit_account_id().is_some())
                && !matches!(resolution.decision.as_str(), "deny" | "decline" | "cancel")
            {
                return Err("api_credit_mode_desktop_only".into());
            }
            if resolution.revision != Some(a.revision) || !a.options.iter().any(|o| o.id == resolution.decision) {
                return Err("invalid_approval_decision".into());
            }
            if resolution.decision == "accept" && let Some(qs) = &a.claude_questions {
                claude::validate_answers(qs, &resolution)?;
            }
            if let (Some(req), Some(grant)) = (&a.permissions, &resolution.updated_input)
                && (!grant.is_object() || !permission_subset(grant, req))
            {
                return Err("unrequested_permissions".into());
            }
            let live = match &a.api_turn {
                Some(turn) => thread.state.snapshot.thread.active_turn_id.as_ref() == Some(turn)
                    && thread.native_cancel.as_ref().is_some_and(|c| !*c.borrow()),
                None => lock(&self.inner.children).get(&a.generation).is_some_and(|p| p.alive()),
            };
            if thread.generation != a.generation || a.deadline.is_some_and(|d| Instant::now() >= d) || !live {
                return Err("approval_expired".into());
            }
            pending.remove(id).ok_or("approval_not_pending")?
        };
        let payload = Payload::ApprovalResolved { approval_id: id.into(), decision: resolution.decision.clone() };
        self.publish(&pending.thread, pending.api_turn.as_deref(), |r| {
            (r.generation == pending.generation && pending.api_turn.as_ref().is_none_or(|t| r.state.snapshot.thread.active_turn_id.as_ref() == Some(t)))
                .then_some(payload)
        });
        pending.tx.send(Some(resolution)).map_err(|_| "approval_closed")?;
        Ok(pending.thread)
    }

    fn cancel_native(&self, p: &Pipe, native: &Value, thread: Option<&str>) {
        let mut pending = lock(&self.inner.approvals.pending);
        let id = pending.iter()
            .find(|(_, a)| a.generation == p.generation && a.native == *native && thread.is_none_or(|t| a.thread == t))
            .map(|(id, _)| id.clone());
        let Some((id, a)) = id.and_then(|id| pending.remove(&id).map(|a| (id, a))) else { return };
        a.cancelled.store(true, Ordering::Release);
        drop(a.tx);
        drop(pending);
        self.publish_event(&a.thread, None, Payload::ApprovalResolved { approval_id: id, decision: "cancel".into() });
    }

    /// Withdraws every approval `p` still waits on for thread `id`.
    fn cancel_approvals(&self, p: &Pipe, id: &str) {
        let natives: Vec<_> = lock(&self.inner.approvals.pending).values()
            .filter(|a| a.generation == p.generation && a.thread == id)
            .map(|a| a.native.clone())
            .collect();
        for n in natives { self.cancel_native(p, &n, Some(id)); }
    }

    fn disconnected(&self, p: &Pipe) {
        self.inner.antigravity.disconnected(p);
        let threads: Vec<_> = self.threads().iter()
            .filter(|(_, r)| r.generation == p.generation)
            .map(|(id, r)| (id.clone(), r.state.snapshot.thread.active_turn_id.clone()))
            .collect();
        for (id, turn) in threads {
            self.cancel_approvals(p, &id);
            if let Some(turn) = turn {
                self.publish(&id, Some(&turn), |r| {
                    if r.generation != p.generation || r.state.snapshot.thread.active_turn_id.as_ref() != Some(&turn) { return None; }
                    let stopping = r.state.snapshot.thread.status == ThreadRunStatus::Stopping;
                    Some(Payload::TurnCompleted {
                        turn_id: turn.clone(),
                        status: if stopping { "interrupted" } else { "failed" }.into(),
                        error: (!stopping).then(|| "transport_closed".into()),
                    })
                });
            }
        }
    }

    fn approval(
        &self, p: &Arc<Pipe>, native: Value, mut a: ApprovalRequest, lifetime: Duration,
        reply: impl FnOnce(Option<ApprovalResolution>) -> Value + Clone + Send + 'static,
    ) {
        self.cancel_native(p, &native, Some(&a.thread_id));
        a.revision = p.revision.fetch_add(1, Ordering::Relaxed);
        let (id, thread) = (a.approval_id.clone(), a.thread_id.clone());
        let notice = (lifetime >= NOTIFY_APPROVAL_MIN).then(|| {
            (format!("🔐 {} 승인 필요", a.provider.display_name()), approval_summary(&a), format!("open_thread:{thread}"))
        });
        let (tx, mut rx) = oneshot::channel();
        let deadline = (lifetime < Duration::MAX).then(|| Instant::now() + lifetime.min(APPROVAL_TIMEOUT));
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = PendingApproval {
            api_turn: None,
            denial: reply.clone()(None),
            cancelled: cancelled.clone(),
            claude_questions: (a.provider == Provider::Claude && a.kind == ApprovalKind::UserInput).then(|| a.questions.clone()),
            permissions: (a.kind == ApprovalKind::Permissions).then(|| a.tool_input.clone()).flatten(),
            generation: p.generation.clone(),
            thread: thread.clone(),
            native,
            revision: a.revision,
            deadline,
            options: a.options.clone(),
            tx,
        };
        let mut opened = false;
        let mut interrupt = None;
        self.publish(&thread, a.turn_id.clone().as_deref(), |r| {
            if r.generation != p.generation || !p.alive() || (a.turn_id.is_some() && r.state.snapshot.thread.active_turn_id != a.turn_id) {
                return None;
            }
            // These replies only dismiss the request. Capture the turn now, even for an elicitation without a turnId.
            if a.provider == Provider::Codex && matches!(a.kind, ApprovalKind::Permissions | ApprovalKind::UserInput | ApprovalKind::McpElicitation) {
                interrupt = r.state.snapshot.thread.active_turn_id.clone();
            }
            lock(&self.inner.approvals.pending).insert(id.clone(), pending);
            r.codex_settling = None;
            opened = true;
            Some(Payload::ApprovalOpened { approval: a })
        });
        if opened && let Some((title, body, action)) = notice { host::notify(&title, &body, &action); }
        let (owner, p) = (Arc::downgrade(&self.inner), p.clone());
        tokio::spawn(async move {
            let decision = if opened {
                let wait_deadline = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                let received = tokio::select! { biased;
                    r = &mut rx => Some(r),
                    _ = wait_deadline => {
                        let inner = owner.upgrade();
                        let expired = inner.as_ref().is_some_and(|i| lock(&i.approvals.pending).remove(&id).is_some());
                        if expired && let Some(inner) = inner {
                            HarnessManager::local(inner).publish_event(&thread, None, Payload::ApprovalResolved { approval_id: id, decision: TIMEOUT_DECISION.into() });
                            Some(Ok(Some(ApprovalResolution { decision: TIMEOUT_DECISION.into(), answers: None, updated_input: None, revision: None })))
                        } else {
                            Some(rx.await)
                        }
                    }
                };
                match received {
                    Some(Ok(d)) => d,
                    Some(Err(_)) if cancelled.load(Ordering::Acquire) => return,
                    _ => None,
                }
            } else {
                None
            };
            let cancel = decision.as_ref().is_some_and(|d| d.decision == "cancel");
            if p.send(reply(decision)).await.is_ok() && cancel
                && let (Some(turn), Some(inner)) = (interrupt, owner.upgrade())
            {
                let m = HarnessManager::local(inner);
                if m.belongs(&thread, &p) && let Err(e) = m.interrupt_turn(&thread, Some(&turn), &uid()).await
                    && !matches!(e.as_str(), "no_active_turn" | "turn_mismatch")
                {
                    tracing::warn!("Codex turn interrupt failed after cancelling an approval");
                }
            }
            if let Some(inner) = owner.upgrade() { codex::stop_if_retired(&HarnessManager::local(inner), &p); }
        });
    }

    #[cfg(test)]
    pub async fn reset_codex_runtime(&self) {
        let _guard = self.inner.codex.lifecycle.write().await;
        *lock(&self.inner.capability_cache) = None;
        self.inner.codex.retire(self).await;
    }

    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        // Capture real running/stopping/approval state before closing pipes turns it into transport_closed.
        // Late disconnect callbacks and debounced writes must not overwrite this checkpoint.
        if self.flush_persistence().await.is_err() {
            tracing::warn!("Could not checkpoint active sessions before shutdown");
        }
        let api_threads: Vec<_> = self.threads().iter()
            .filter(|(_, r)| api_agent::enabled(&r.state.snapshot.thread.settings))
            .map(|(id, _)| id.clone()).collect();
        let owner = Self::local(self.inner.clone());
        for id in api_threads {
            owner.stop_native_turn(&id).await;
            if let Some(r) = self.threads_mut().get_mut(&id) { r.native_history = Default::default(); }
        }
        let pipes: Vec<_> = lock(&self.inner.children).values().cloned().collect();
        for p in &pipes { p.stop.send_replace(true); }
        for p in pipes { p.close().await; }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_rpc_timeout(&self, patience: Duration) {
        self.inner.patience.store(patience.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn elapse_long_turn(&self, id: &str) {
        self.threads_mut().get_mut(id).unwrap().turn_clock.as_mut().unwrap().1 -= LONG_TURN;
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub async fn reap_idle_thread(&self, id: &str) -> bool {
        if self.summary(id).unwrap().provider == Provider::Codex {
            return self.inner.codex.reap_if_idle(self, Duration::ZERO).await;
        }
        self.threads_mut().get_mut(id).unwrap().last_activity -= BACKGROUND_IDLE_TIMEOUT;
        self.reap_idle(IDLE_TIMEOUT) == 1
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn stderr_bytes(&self, id: &str) -> Result<usize> {
        Ok(lock(&self.pipe(id)?.stderr).len())
    }
}

const CLAUDE_MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
const CLAUDE_MAX_PDF_BYTES: u64 = 20 * 1024 * 1024;
const ACP_MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const ACP_MAX_AUDIO_BYTES: u64 = 15 * 1024 * 1024;

fn encoded_attachment(att: &Attachment, max_bytes: u64) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = std::fs::read(&att.path).map_err(|_| "attachment_not_found")?;
    if bytes.len() as u64 > max_bytes { return Err("attachment_too_large".into()); }
    Ok(STANDARD.encode(bytes))
}

pub(super) fn acp_attachment_blocks(
    text: &str,
    attachments: &[Attachment],
    supports_images: bool,
    supports_audio: bool,
) -> Result<Vec<Value>> {
    let mut content = Vec::with_capacity(attachments.len() + 1);
    let mut notes = Vec::new();
    for att in attachments {
        if att.is_raster_image() && supports_images && att.size <= ACP_MAX_IMAGE_BYTES {
            content.push(json!({"type":"image","data":encoded_attachment(att, ACP_MAX_IMAGE_BYTES)?,"mimeType":att.mime}));
        } else if att.kind == AttachmentKind::Audio && supports_audio && att.size <= ACP_MAX_AUDIO_BYTES {
            content.push(json!({"type":"audio","data":encoded_attachment(att, ACP_MAX_AUDIO_BYTES)?,"mimeType":att.mime}));
        } else {
            notes.push(att.text_note());
        }
    }
    let combined = with_attachment_notes(text, &notes);
    if !combined.is_empty() || content.is_empty() {
        content.push(json!({"type":"text","text":combined}));
    }
    Ok(content)
}

#[cfg(test)]
pub(super) fn acp_image_blocks(text: &str, images: &[Attachment]) -> Result<Vec<Value>> {
    acp_attachment_blocks(text, images, true, false)
}

fn claude_user(text: &str, attachments: &[Attachment]) -> Result<Value> {
    let mut content = Vec::with_capacity(attachments.len() + 1);
    let mut notes = Vec::new();
    for att in attachments {
        if att.is_raster_image() && att.size <= CLAUDE_MAX_IMAGE_BYTES {
            content.push(json!({"type":"image","source":{"type":"base64","media_type":att.mime,"data":encoded_attachment(att, CLAUDE_MAX_IMAGE_BYTES)?}}));
        } else if att.mime == "application/pdf" && att.size <= CLAUDE_MAX_PDF_BYTES {
            content.push(json!({"type":"document","source":{"type":"base64","media_type":"application/pdf","data":encoded_attachment(att, CLAUDE_MAX_PDF_BYTES)?}}));
        } else {
            notes.push(att.text_note());
        }
    }
    content.push(json!({"type":"text","text":with_attachment_notes(text, &notes)}));
    Ok(json!({"type":"user","message":{"role":"user","content":content},"parent_tool_use_id":null}))
}

fn request(thread: &str, turn: Option<String>, provider: Provider, kind: ApprovalKind, title: &str) -> ApprovalRequest {
    let mut decisions = vec!["accept", "decline", "cancel"];
    if provider == Provider::Codex && matches!(kind, ApprovalKind::CommandExecution | ApprovalKind::FileChange | ApprovalKind::Permissions) {
        decisions.insert(1, "accept_session");
    }
    ApprovalRequest {
        approval_id: uid(), thread_id: thread.into(), turn_id: turn, item_id: None, provider, kind, title: title.into(),
        description: None, command: None, cwd: None, diff: None, tool_name: None, tool_input: None, questions: vec![],
        options: decisions.into_iter().map(|s| ApprovalOption {
            id: s.into(), label: s.replace('_', " "), style: if s == "accept" { "primary" } else { "secondary" }.into(),
        }).collect(),
        suppress_always_allow_rule: false, revision: 1, created_at: now(),
    }
}

/// Marks in the chat where another CLI took over. Switches with nothing said in between share one marker.
fn cli_switch_marker(snapshot: &ThreadSnapshot, from: Provider, to: Provider) -> Option<ChatItem> {
    let last = snapshot.items.last()?;
    let shared = (last.title.as_deref() == Some(CLI_SWITCH)).then(|| serde_json::from_value(last.metadata["from"].clone()).ok()).flatten();
    let (id, from): (String, Provider) = shared.map_or_else(|| (uid(), from), |first| (last.id.clone(), first));
    let mut marker = item(id, None, ChatItemKind::Artifact, json!({"type":CLI_SWITCH,"from":from,"to":to}));
    marker.title = Some(CLI_SWITCH.into());
    marker.text = format!("{} → {}", from.display_name(), to.display_name());
    marker.status = Some("completed".into());
    Some(marker)
}

fn permission_subset(chosen: &Value, requested: &Value) -> bool {
    chosen.as_object().is_some_and(|f| f.iter().all(|(k, v)| requested.get(k) == Some(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn phone_bootstrap_can_use_the_last_catalog_while_discovery_is_busy() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let caps = vec![capability(Provider::Claude, HarnessSurface::ClaudeStreamJson)];
        *lock(&m.inner.capability_cache) = Some((Instant::now() - Duration::from_secs(31), caps.clone()));
        let busy = m.inner.probing.lock().await;
        let reply = timeout(Duration::from_secs(5), m.bootstrap_capabilities()).await.unwrap();
        assert_eq!(reply, caps);
        *lock(&m.inner.capability_cache) = Some((Instant::now(), caps));
        drop(busy);
        m.shutdown().await;
    }

    #[test]
    fn disk_completion_watcher_skips_only_the_running_chat_session() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let provider = Provider::Codex;
        let native = uid();
        let file = format!("rollout-2026-01-01-{native}");
        let mut chat = HarnessManager::new_summary("chat".into(), Some(native.clone()), provider, "Work".into(),
            None, ProviderSettings::default_for(provider), None, true);
        chat.cli_sessions.push(CliSession {
            provider: Provider::Claude, native_resume_id: Some("previous".into()), settings: ProviderSettings::default_for(Provider::Claude),
            model: None, seen_item_id: None, last_seen_at: None, last_seen_message_count: None, detached: false,
        });
        m.insert(chat, uid()).unwrap();
        assert!(!m.running_native_session(provider, &file, Some(&native)));
        m.publish_event("chat", Some("t"), Payload::TurnStarted { turn_id: "t".into(), model: None });
        assert!(m.running_native_session(provider, &file, Some(&native)));
        assert!(m.running_native_session(provider, &file, None));
        assert!(!m.running_native_session(Provider::Claude, "previous", None));
        assert!(!m.running_native_session(provider, "other", None));
        m.finish("chat", "t", "completed", None);
        assert!(!m.running_native_session(provider, &file, Some(&native)));
        m.modify_summary("chat", |t| {
            t.settings = ProviderSettings::Codex(CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() });
        });
        m.publish_event("chat", Some("api"), Payload::TurnStarted { turn_id: "api".into(), model: None });
        assert!(m.has_native_session(provider, &file, Some(&native)));
        assert!(!m.running_native_session(provider, &file, Some(&native)));
    }

    #[test]
    fn rollout_stem_matches_compressed_threads_and_their_newest_segment() {
        let root = std::env::temp_dir().join(uid());
        std::fs::create_dir(&root).unwrap();
        let thread = Uuid::new_v4().to_string();
        let first = format!("rollout-2026-01-01-{thread}");
        let second = format!("rollout-2026-01-02-{thread}_{}", Uuid::new_v4());
        std::fs::write(root.join(format!("{first}.jsonl.zst")), []).unwrap();
        assert_eq!(host::rollout_stem(&root, &thread, 4), Some(first));
        std::fs::write(root.join(format!("{second}.jsonl.zst")), []).unwrap();
        assert_eq!(codex_thread_id(&second), thread);
        assert_eq!(host::rollout_stem(&root, &thread, 4), Some(second));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn local_commands_stay_out_of_continuations_and_handovers() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = claude_chat(&m, ProviderSettings::default_for(Provider::Claude), None);
        m.publish_local_slash_turn(&id, "/status", "local usage".into());
        let local = m.get_snapshot(&id).unwrap();
        assert_eq!(local.items.len(), 2);
        assert!(handover(&local, None).is_none());
        assert!(continuation_from_snapshot(&local).is_none());
        m.seed_history(&id, &host::PriorSession {
            title: "Chat".into(), cwd: None, messages: vec![(true, "real request".into(), None)],
            updated_at: None, message_count: None,
        });
        let snap = m.get_snapshot(&id).unwrap();
        assert_eq!(snapshot_messages(&snap).collect::<Vec<_>>(), [(true, "real request")]);
        assert_eq!(prior_from_snapshot(&snap).messages.len(), 1);
    }

    #[test]
    fn continuation_keeps_the_latest_request_before_a_long_run_of_replies() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = claude_chat(&m, ProviderSettings::default_for(Provider::Claude), None);
        let mut messages = vec![(true, "first".into(), None), (true, "latest".into(), None)];
        messages.extend((0..PREAMBLE_TURNS).map(|i| (false, format!("reply {i}"), None)));
        m.seed_history(&id, &host::PriorSession { title: "Chat".into(), cwd: None, messages, updated_at: None, message_count: None });
        let snap = m.get_snapshot(&id).unwrap();
        let text = continuation_from_snapshot(&snap).unwrap();
        assert!(text.contains("[User]\nfirst") && text.contains("[User]\nlatest"));
    }

    #[test]
    fn continuation_keeps_forty_substantive_turns_within_budget() {
        let prior = host::PriorSession {
            title: "Project".into(),
            cwd: None,
            messages: (0..41).map(|n| (true, format!("turn {n}: {}", "abcd ".repeat(200)), None)).collect(),
            updated_at: None,
            message_count: None,
        };
        let prompt = continuation_preamble(Provider::Codex, &prior);
        // The request a chat began with outlasts the turns right after it.
        assert!(prompt.contains("turn 0:") && !prompt.contains("turn 1:"));
        assert!(prompt.contains("[1 earlier messages left out]\n\n[User]\nturn 2:") && prompt.contains("turn 40:"));
        assert!(prompt.len() > 40_000 && prompt.len() < 48 * 1024);
    }

    #[test]
    fn a_handover_puts_the_last_exchange_and_the_first_request_before_the_rest() {
        let long = |n: usize| format!("answer {n} {}", "가나다 ".repeat(1100));
        let answers: Vec<String> = (0..12).map(long).collect();
        let mut said = vec![(false, "greeting"), (true, "build the thing")];
        said.extend(answers.iter().map(|a| (false, a.as_str())));
        said.insert(3, (true, "now fix it"));
        let picked: Vec<usize> = pick_turns(&said).into_iter().map(|(at, _)| at).collect();
        // Both requests stay although far newer answers no longer fit, and the order is that of the chat.
        assert_eq!((picked[..2].to_vec(), *picked.last().unwrap()), (vec![1, 3], said.len() - 1));
        assert!(picked.len() < said.len() && picked[2..].windows(2).all(|w| w[1] == w[0] + 1), "{picked:?}");
        assert_eq!(pick_turns(&[]), []);
        assert_eq!(pick_turns(&[(true, "only"), (false, "  ")]), [(0, "[User]\nonly".to_owned())]);
    }

    #[test]
    fn acp_prompt_orders_images_and_omits_empty_captions() {
        let path = std::env::temp_dir().join(uid());
        std::fs::write(&path, [0, 1, 255]).unwrap();
        let images = [Attachment {
            id: "a.png".into(),
            path: path.to_str().unwrap().into(),
            name: "a.png".into(),
            mime: "image/png",
            size: 3,
            kind: AttachmentKind::Image,
        }];
        let block = json!({"type":"image","data":"AAH/","mimeType":"image/png"});
        assert_eq!(acp_image_blocks("", &images).unwrap(), std::slice::from_ref(&block));
        assert_eq!(acp_image_blocks("caption", &images).unwrap(), [block, json!({"type":"text","text":"caption"})]);
        assert_eq!(acp_image_blocks("", &[]).unwrap(), [json!({"type":"text","text":""})]);
        // Fallback text note when agent doesn't advertise image capability
        let fallback = acp_attachment_blocks("caption", &images, false, false).unwrap();
        assert_eq!(fallback, [json!({"type":"text","text":format!("{}\ncaption", images[0].text_note())})]);
        std::fs::remove_file(path).unwrap();
        assert_eq!(acp_image_blocks("", &images).unwrap_err(), "attachment_not_found");
    }

    #[test]
    fn validate_attachments_supports_all_kinds_and_remote_strips_paths() {
        let dir = std::env::temp_dir().join(ATTACHMENT_DIR);
        {
            use std::os::unix::fs::DirBuilderExt;
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => panic!("{e}"),
                _ => {}
            }
        }
        let id_prefix = uid();
        let files = [
            (format!("{id_prefix}-photo.png"), "image/png", AttachmentKind::Image, b"\x89PNG\r\n\x1a\n".as_slice()),
            (format!("{id_prefix}-memo.m4a"), "audio/mp4", AttachmentKind::Audio, b"\0\0\0\x18ftypM4A ".as_slice()),
            (format!("{id_prefix}-clip.mp4"), "video/mp4", AttachmentKind::Video, b"\0\0\0\x18ftypmp42".as_slice()),
            (format!("{id_prefix}-spec.pdf"), "application/pdf", AttachmentKind::Document, b"%PDF-1.7\n".as_slice()),
            (format!("{id_prefix}-main.rs"), "text/plain", AttachmentKind::File, b"fn main() {}\n".as_slice()),
        ];
        let mut refs = Vec::new();
        for (fname, _, _, bytes) in &files {
            let p = dir.join(fname);
            std::fs::write(&p, bytes).unwrap();
            refs.push(AttachmentRef { path: p.to_string_lossy().into_owned(), mime: None });
        }
        let validated = validate_attachments(&refs).unwrap();
        assert_eq!(validated.len(), files.len());
        for (att, (fname, mime, kind, bytes)) in validated.iter().zip(&files) {
            assert_eq!(&att.id, fname);
            assert_eq!(att.mime, *mime);
            assert_eq!(att.kind, *kind);
            assert_eq!(att.size, bytes.len() as u64);
            assert!(att.name.ends_with(fname.rsplit_once('.').unwrap().1));
        }

        let local_meta = attachment_metadata_json(&validated, false);
        assert!(local_meta["attachments"][0].get("path").is_some());
        let remote_meta = attachment_metadata_json(&validated, true);
        assert!(remote_meta["attachments"][0].get("path").is_none());
        assert_eq!(remote_meta["attachments"][0]["id"], validated[0].id);

        // Sanitize remote snapshot strips path from existing items
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let tid = "att-remote-test".to_owned();
        let mut s = HarnessManager::new_summary(
            tid.clone(), None, Provider::Claude, "Att".into(), None,
            ProviderSettings::default_for(Provider::Claude), None, true,
        );
        s.remote_shared = true;
        m.insert(s, uid()).unwrap();
        m.threads_mut().get_mut(&tid).unwrap().ready = true;
        let mut remote_rx = m.remote_only().subscribe_thread(&tid).unwrap();
        let mut u = item("u1".into(), None, ChatItemKind::Message, local_meta);
        u.role = ChatRole::User;
        m.publish_event(&tid, None, Payload::ItemUpserted { item: u });
        assert!(m.get_snapshot(&tid).unwrap().items[0].metadata["attachments"][0].get("path").is_some());
        assert!(m.remote_only().get_snapshot(&tid).unwrap().items[0].metadata["attachments"][0].get("path").is_none());
        let ReplayResult::Events(replayed) = m.remote_only().replay_since(&tid, None, 0) else { panic!("expected replay") };
        if let Payload::ItemUpserted { item } = &replayed[0].payload {
            assert!(item.metadata["attachments"][0].get("path").is_none());
            assert_eq!(item.metadata["attachments"][0]["id"], validated[0].id);
        } else {
            panic!("expected ItemUpserted");
        }
        let live_ev = remote_rx.try_recv().unwrap();
        if let Payload::ItemUpserted { item } = &live_ev.payload {
            assert!(item.metadata["attachments"][0].get("path").is_none());
        } else {
            panic!("expected ItemUpserted");
        }

        for (fname, _, _, _) in &files {
            let _ = std::fs::remove_file(dir.join(fname));
        }
    }

    #[test]
    fn efforts_resolve_to_the_nearest_level_a_model_offers() {
        let model = |id: &str, is_default: bool, efforts: &[&str]| ModelOption {
            id: id.into(), display_name: id.into(), description: None, default_effort: None,
            supported_efforts: efforts.iter().map(|e| e.to_string()).collect(), service_tiers: vec![], is_default,
        };
        let catalog = [
            model("full", true, &["low", "medium", "high", "xhigh", "max", "ultra", "persistent"]), model("short", false, &["high", "low"]),
            model("high-up", false, &["high", "xhigh"]), model("plain", false, &[]), model("odd", false, &["turbo"]),
        ];
        for (id, wanted, sent) in [
            (Some("full"), "persistent", Some("persistent")), (Some("full"), "minimal", Some("low")), (Some("full"), "xhigh", Some("xhigh")),
            (Some("short"), "persistent", Some("high")), (Some("short"), "ultra", Some("high")), (Some("short"), "medium", Some("low")), (Some("short"), "minimal", Some("low")),
            (Some("high-up"), "max", Some("xhigh")), (Some("high-up"), "low", Some("high")), (Some("short[1m]"), "max", Some("high")),
            (Some("plain"), "high", None), (Some("odd"), "high", None), (Some("short"), "turbo", Some("turbo")),
            (Some("unlisted"), "ultra", Some("ultra")), (None, "ultra", Some("ultra")), (None, "minimal", Some("low")),
        ] {
            assert_eq!(resolve_effort(&catalog, id, Some(wanted)).as_deref(), sent, "{id:?} {wanted}");
        }
        assert_eq!(resolve_effort(&catalog, Some("full"), None), None);
        assert_eq!(resolve_effort(&catalog[3..4], Some("plain"), Some("high")).as_deref(), Some("high"), "a CLI that advertises no efforts at all");
        assert_eq!(resolve_effort(&[], None, Some("high")).as_deref(), Some("high"));
    }

    #[test]
    fn app_data_folders_are_not_workspaces_but_projects_and_cloud_drives_are() {
        let home = std::env::temp_dir().join(format!("nocap-home-{}", uid()));
        let allowed = ["Documents/app", "Documents/샘플 폴더", "code/app/Library", "Library/Mobile Documents/com~apple~CloudDocs/app", "Library/CloudStorage/Dropbox"];
        let blocked = ["Library", "Library/Application Support/other", "Library/Caches", "Library/Mobile Documents", "Library/CloudStorage"];
        for dir in allowed.iter().chain(&blocked) { std::fs::create_dir_all(home.join(dir)).unwrap(); }
        std::os::unix::fs::symlink(home.join("Library/Caches"), home.join("shortcut")).unwrap();
        let locate = |dir: &str, remote: bool, resuming: bool| locate_cwd(Some(home.join(dir).display().to_string()), remote, resuming, Some(&home));
        for dir in allowed {
            assert_eq!(locate(dir, false, false), Ok((Some(home.join(dir).display().to_string()), false)));
            assert_eq!(locate(dir, true, false).is_ok(), !dir.starts_with("Library"), "a remote device gets nothing in ~/Library: {dir}");
        }
        for dir in blocked.into_iter().chain(["shortcut"]) {
            for (remote, resuming) in [(false, false), (false, true), (true, false)] {
                assert_eq!(locate(dir, remote, resuming), Err("remote_cwd_not_allowed".into()), "{dir}");
            }
        }
        assert_eq!(locate_cwd(Some("~/Library/Caches".into()), false, false, Some(&home)), Err("remote_cwd_not_allowed".into()));
        assert!(locate_cwd(Some("~".into()), false, false, Some(&home)).is_ok());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn snooze_requires_write_scope_current_epoch_and_shared_thread() {
        let manager = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = uid();
        let mut thread = HarnessManager::new_summary(id.clone(), None, Provider::Codex, "Test".into(), None,
            ProviderSettings::default_for(Provider::Codex), None, true);
        thread.remote_shared = true;
        let epoch = thread.epoch.clone();
        manager.insert(thread, uid()).unwrap();
        manager.threads_mut().get_mut(&id).unwrap().ready = true;
        let reader = manager.remote_only();
        let writer = manager.with_remote_scope(true, false);
        assert_eq!(reader.thread_snooze(&id, None), Ok(0));
        assert_eq!(reader.thread_snooze(&id, Some((&epoch, 15, 0))), Err("permission_denied".into()));
        assert_eq!(writer.thread_snooze(&id, Some(("stale", 15, 0))), Err("snooze_changed".into()));
        let until = writer.thread_snooze(&id, Some((&epoch, 15, 0))).unwrap();
        assert_eq!(manager.thread_snooze(&id, None), Ok(until));
        manager.set_remote_shared(&id, false).unwrap();
        assert_eq!(reader.thread_snooze(&id, None), Err("thread_not_found".into()));
        assert_eq!(writer.thread_snooze(&id, Some((&epoch, 0, until))), Err("thread_not_found".into()));
    }

    #[test]
    fn snooze_respects_disabled_notifications_and_preserves_existing_reminders() {
        let manager = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = uid();
        let mut thread = HarnessManager::new_summary(id.clone(), None, Provider::Codex, "Test".into(), None,
            ProviderSettings::default_for(Provider::Codex), None, true);
        thread.remote_shared = true;
        let epoch = thread.epoch.clone();
        manager.insert(thread, uid()).unwrap();
        manager.threads_mut().get_mut(&id).unwrap().ready = true;
        let bus = manager.mobile_alerts();
        let mut paired = bus.subscribe();
        let writer = manager.with_remote_scope(true, false);
        let until = writer.thread_snooze(&id, Some((&epoch, 15, 0))).unwrap();
        bus.set_session_done_enabled(false);
        assert_eq!(writer.thread_snooze(&id, Some((&epoch, 60, until))), Err("session_notifications_disabled".into()));
        assert_eq!(writer.thread_snooze(&id, Some((&epoch, 0, until))), Ok(0));
        assert_eq!(manager.thread_snooze(&id, Some((&epoch, 15, 0))), Err("session_notifications_disabled".into()));
        let path = std::env::temp_dir().join(format!("snooze-{}.json", uid()));
        std::fs::write(&path, serde_json::json!({id.clone():1}).to_string()).unwrap();
        bus.snoozes.restore(path.clone());
        manager.deliver_session_reminders_with(|_, _, _| panic!("disabled reminder delivered"));
        assert!(paired.try_recv().is_err());
        assert_eq!(bus.snoozes.until(&id), 1);
        bus.snoozes.restore(path.clone());
        bus.set_session_done_enabled(true);
        let mut desktop = vec![];
        for _ in 0..2 {
            manager.deliver_session_reminders_with(|_, _, action| desktop.push(action.to_owned()));
        }
        assert_eq!(desktop, [format!("open_thread:{id}")]);
        assert!(matches!(paired.try_recv().unwrap().target, MobileAlertTarget::Thread { thread_id, .. } if thread_id == id));
        assert!(paired.try_recv().is_err());
        assert_eq!(bus.snoozes.until(&id), 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn remote_views_never_carry_the_path_of_an_attachment() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let tid = uid();
        let mut s = HarnessManager::new_summary(tid.clone(), None, Provider::Codex, "Paths".into(), None, ProviderSettings::default_for(Provider::Codex), None, true);
        s.remote_shared = true;
        m.insert(s, uid()).unwrap();
        m.threads_mut().get_mut(&tid).unwrap().ready = true;
        let mut live = m.remote_only().subscribe_thread(&tid).unwrap();
        let native = "[Attached audio: /private/up loads/m 1.m4a (m 1.m4a, audio/mp4, 9 bytes)]\n[Attached file: /private/n.txt]\nsee /etc/hosts";
        let mut u = item("u".into(), None, ChatItemKind::Message, json!({"type":"userMessage","content":[
            {"type":"localImage","path":"/private/uploads/shot.png"}, {"type":"text","text":native}, {"type":"skill","name":"s","path":"/private/skills/s/SKILL.md"},
        ]}));
        (u.role, u.text) = (ChatRole::User, native.into());
        m.publish_event(&tid, None, Payload::ItemUpserted { item: u.clone() });
        let shown = "[Attached audio: m 1.m4a (m 1.m4a, audio/mp4, 9 bytes)]\n[Attached file: n.txt]\nsee /etc/hosts";
        let check = |item: &ChatItem| {
            assert_eq!((item.text.as_str(), item.metadata["content"][1]["text"].as_str()), (shown, Some(shown)));
            assert_eq!((&item.metadata["content"][0]["path"], &item.metadata["content"][2]["path"]), (&json!("shot.png"), &json!("SKILL.md")));
        };
        check(&m.remote_only().get_snapshot(&tid).unwrap().items[0]);
        let ReplayResult::Events(replayed) = m.remote_only().replay_since(&tid, None, 0) else { panic!("expected replay") };
        for ev in [replayed[0].clone(), live.try_recv().unwrap()] {
            let Payload::ItemUpserted { item } = &ev.payload else { panic!("expected ItemUpserted") };
            check(item);
        }
        assert_eq!(m.get_snapshot(&tid).unwrap().items[0], u, "this Mac still sees them");
        for untouched in ["[Attached ", "[Attached image: shot.png]", "[Attached file: /", "an [Attached note] about /tmp/x"] {
            let mut text = untouched.to_owned();
            redact_attachment_notes(&mut text);
            assert_eq!(text, untouched.replace(": /", ": "), "{untouched}");
        }
    }

    #[tokio::test]
    async fn persistence_round_trip_restores_and_sanitizes_interrupted_turns() {
        let dir = std::env::temp_dir().join(format!("nocap-harness-persist-{}", uid()));
        let path = dir.join("harness-threads.json");

        // Corrupt file degrades gracefully to empty.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"{not json").unwrap();
        assert!(HarnessManager::with_persistence_path(&path).list_threads().is_empty());

        let m1 = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(&path);
        assert_eq!(m1.active_turn_count(), 0);

        let running_id = "thread-running".to_owned();
        let approval_id = "thread-approval".to_owned();
        for (tid, title) in [(&running_id, "Running Thread"), (&approval_id, "Approval Thread")] {
            let s = HarnessManager::new_summary(
                tid.clone(), None, Provider::Claude, title.into(), None,
                ProviderSettings::default_for(Provider::Claude), Some("claude-sonnet".into()), true,
            );
            m1.insert(s.clone(), uid()).unwrap();
            m1.publish_event(tid, None, Payload::ThreadUpdated { thread: s });
            m1.threads_mut().get_mut(tid).unwrap().ready = true;
        }

        // Thread 1: one completed message + one in-progress turn/item
        let mut done_item = item("done-1".into(), Some("t0"), ChatItemKind::Message, Value::Null);
        done_item.role = ChatRole::User;
        done_item.text = "hello".into();
        done_item.status = Some("completed".into());
        m1.publish_event(&running_id, Some("t0"), Payload::ItemUpserted { item: done_item });
        m1.publish_event(&running_id, Some("t1"), Payload::TurnStarted { turn_id: "t1".into(), model: None });
        let mut live_item = item("live-1".into(), Some("t1"), ChatItemKind::Message, Value::Null);
        live_item.text = "partial output".into();
        live_item.status = Some("in_progress".into());
        m1.publish_event(&running_id, Some("t1"), Payload::ItemUpserted { item: live_item });
        m1.publish_event(&running_id, Some("t1"), Payload::PlanUpdated { explanation: None, steps: vec![
            PlanStep { step: "first".into(), status: "completed".into() },
            PlanStep { step: "second".into(), status: "inProgress".into() },
            PlanStep { step: "last".into(), status: "pending".into() },
        ] });

        // Thread 2: active turn waiting for approval
        m1.publish_event(&approval_id, Some("t2"), Payload::TurnStarted { turn_id: "t2".into(), model: None });
        let req = request(&approval_id, Some("t2".into()), Provider::Claude, ApprovalKind::CommandExecution, "Run cmd");
        m1.publish_event(&approval_id, Some("t2"), Payload::ApprovalOpened { approval: req });

        assert_eq!(m1.active_turn_count(), 2);
        let old_epoch = m1.get_snapshot(&running_id).unwrap().epoch;
        m1.flush_persistence().await.unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Simulate abrupt server restart without calling shutdown()
        let m2 = HarnessManager::with_persistence_path(&path);
        assert_eq!(m2.active_turn_count(), 0);
        assert_eq!(m2.list_threads().len(), 2);

        let r1 = m2.get_snapshot(&running_id).unwrap();
        assert_eq!(r1.thread.status, ThreadRunStatus::Idle);
        assert_eq!(r1.thread.active_turn_id, None);
        assert_eq!(r1.thread.last_error.as_deref(), Some("interrupted_by_restart"));
        assert_eq!(r1.thread.interrupted_reason.as_deref(), Some("interrupted_by_restart"));
        assert_ne!(r1.epoch, old_epoch);
        assert_eq!(r1.items.iter().find(|i| i.id == "done-1").unwrap().status.as_deref(), Some("completed"));
        assert_eq!(r1.items.iter().find(|i| i.id == "live-1").unwrap().status.as_deref(), Some("interrupted"));
        assert_eq!(r1.latest_plan.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), ["completed", "interrupted", "pending"]);
        assert_eq!(r1.items.iter().find(|i| i.kind == ChatItemKind::Plan).unwrap().plan_steps, r1.latest_plan);
        assert!(matches!(m2.replay_since(&running_id, Some(&old_epoch), 0), ReplayResult::HistoryExpired { .. }));
        assert!(matches!(m2.replay_since(&running_id, Some(&r1.epoch), r1.seq), ReplayResult::Events(ev) if ev.is_empty()));

        let r2 = m2.get_snapshot(&approval_id).unwrap();
        assert_eq!(r2.thread.status, ThreadRunStatus::Idle);
        assert_eq!(r2.thread.pending_approval_count, 0);
        assert!(r2.pending_approvals.is_empty());
        assert_eq!(r2.thread.interrupted_reason.as_deref(), Some("interrupted_by_restart"));

        // Dismiss clears interrupted_reason + interrupted last_error and persists.
        assert_eq!(m2.remote_only().dismiss_interrupted(&running_id).unwrap_err(), "permission_denied");
        let dismissed = m2.dismiss_interrupted(&running_id).unwrap();
        assert_eq!(dismissed.interrupted_reason, None);
        assert_eq!(dismissed.last_error, None);
        m2.flush_persistence().await.unwrap();
        let m3 = HarnessManager::with_persistence_path(&path);
        let r1_after = m3.get_snapshot(&running_id).unwrap();
        assert_eq!(r1_after.thread.interrupted_reason, None);
        assert_eq!(r1_after.thread.last_error, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persistence_skips_streaming_deltas_and_the_event_channel_is_lazy() {
        let dir = std::env::temp_dir().join(format!("nocap-harness-delta-{}", uid()));
        let path = dir.join("harness-threads.json");
        std::fs::create_dir_all(&dir).unwrap();
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(&path);
        let tid = "t-delta".to_owned();
        let s = HarnessManager::new_summary(
            tid.clone(), None, Provider::Claude, "Delta".into(), None,
            ProviderSettings::default_for(Provider::Claude), None, true,
        );
        m.insert(s, uid()).unwrap();
        m.threads_mut().get_mut(&tid).unwrap().ready = true;
        // The current-thread runtime never polls the debounce task between these synchronous publishes.
        let scheduled = || m.inner.persistence.get().unwrap().scheduled.load(Ordering::Acquire);

        for payload in [
            Payload::TextDelta { item_id: "msg".into(), delta: "streamed".into() },
            Payload::ReasoningDelta { item_id: "why".into(), delta: "because".into() },
            Payload::CommandOutputDelta { item_id: "cmd".into(), delta: "ok".into() },
        ] {
            m.publish_event(&tid, Some("t1"), payload);
            assert!(!scheduled(), "a streaming delta must not schedule a write");
        }
        assert!(m.threads()[&tid].events.get().is_none(), "no subscriber, no channel");
        let mut rx = m.subscribe_thread(&tid).unwrap();
        m.publish_event(&tid, Some("t1"), Payload::TextDelta { item_id: "msg".into(), delta: "!".into() });
        assert!(matches!(rx.try_recv().unwrap().payload, Payload::TextDelta { delta, .. } if delta == "!"));

        // The flush used by shutdown still writes text that only ever arrived as deltas.
        assert!(!path.exists());
        m.flush_persistence().await.unwrap();
        let restored = HarnessManager::with_persistence_path(&path).get_snapshot(&tid).unwrap();
        assert_eq!(restored.items.iter().find(|i| i.id == "msg").unwrap().text, "streamed!");

        m.publish_event(&tid, Some("t1"), Payload::TurnCompleted { turn_id: "t1".into(), status: "completed".into(), error: None });
        assert!(scheduled(), "a completed turn persists");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persistence_caps_items_and_threads() {
        let dir = std::env::temp_dir().join(format!("nocap-harness-cap-{}", uid()));
        let path = dir.join("harness-threads.json");
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(&path);
        for idx in 0..(PERSIST_MAX_THREADS + 5) {
            let tid = format!("t-{idx:03}");
            let mut s = HarnessManager::new_summary(
                tid.clone(), None, Provider::Codex, format!("Thread {idx}"), None,
                ProviderSettings::default_for(Provider::Codex), None, true,
            );
            s.updated_at = format!("2026-12-10T00:{:02}:{:02}Z", idx / 60, idx % 60);
            m.insert(s.clone(), uid()).unwrap();
            let mut threads = m.threads_mut();
            let r = threads.get_mut(&tid).unwrap();
            r.state.snapshot.thread = s;
            if idx == PERSIST_MAX_THREADS + 4 {
                for n in 0..(PERSIST_MAX_ITEMS + 25) {
                    r.state.snapshot.items.push(item(format!("item-{n}"), None, ChatItemKind::Message, Value::Null));
                }
            }
            r.ready = true;
        }
        m.persist_blocking().unwrap();
        let restored = HarnessManager::with_persistence_path(&path);
        assert_eq!(restored.list_threads().len(), PERSIST_MAX_THREADS);
        let newest = restored.get_snapshot(&format!("t-{:03}", PERSIST_MAX_THREADS + 4)).unwrap();
        assert_eq!(newest.items.len(), PERSIST_MAX_ITEMS);
        assert_eq!(newest.items.first().unwrap().id, "item-25");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persistence_recovers_intact_threads_and_backs_up_the_corrupt_file() {
        let dir = std::env::temp_dir().join(format!("nocap-harness-corrupt-{}", uid()));
        let path = dir.join("harness-threads.json");
        let read = |p: &Path| std::fs::read(p).unwrap();
        // Every backup with its timestamp, oldest first.
        let backups = || {
            let mut found: Vec<(i64, PathBuf)> = std::fs::read_dir(&dir).unwrap()
                .filter_map(|entry| {
                    let path = entry.unwrap().path();
                    let ts = path.file_name()?.to_str()?.strip_prefix("harness-threads.json.corrupt.")?.strip_suffix(".bak")?;
                    Some((ts.parse().unwrap(), path))
                })
                .collect();
            found.sort();
            found
        };
        let restore = || {
            let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(&path);
            let mut ids: Vec<String> = m.list_threads().into_iter().map(|t| t.thread_id).collect();
            ids.sort();
            (m, ids)
        };

        let (m, _) = restore();
        for id in ["first", "second", "third"] {
            let s = HarnessManager::new_summary(
                id.into(), None, Provider::Codex, format!("Thread {id}"), None,
                ProviderSettings::default_for(Provider::Codex), None, true,
            );
            m.insert(s, uid()).unwrap();
            m.threads_mut().get_mut(id).unwrap().ready = true;
        }
        m.flush_persistence().await.unwrap();
        drop(m);
        let (m, ids) = restore();
        assert_eq!(ids, ["first", "second", "third"]);
        assert!(backups().is_empty(), "an intact file needs no backup");
        drop(m);

        // One thread no longer parses, another holds a byte that is not UTF-8, and everyone may read the file.
        let mut damaged = String::from_utf8(read(&path)).unwrap().replacen(r#""title":"Thread second""#, r#""title":7"#, 1).into_bytes();
        let at = damaged.windows(12).position(|w| w == b"Thread third").unwrap();
        damaged[at] = 0xff;
        std::fs::write(&path, &damaged).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let started = Utc::now().timestamp();
        let (m, ids) = restore();
        assert_eq!(ids, ["first", "third"]);
        assert_eq!(m.get_snapshot("third").unwrap().thread.title, "\u{fffd}hread third");
        let kept = backups();
        assert_eq!(kept.len(), 1);
        assert!((started..=Utc::now().timestamp()).contains(&kept[0].0), "stamped in unix seconds");
        assert_eq!(read(&kept[0].1), damaged);
        assert_eq!(std::fs::metadata(&kept[0].1).unwrap().permissions().mode() & 0o777, 0o600);

        // The survivors replace the damaged file unprompted, so later restarts don't back it up again.
        timeout(Duration::from_secs(10), async {
            while read(&path) == damaged { tokio::time::sleep(Duration::from_millis(20)).await; }
        }).await.expect("the damaged file is replaced");
        drop(m);
        let (m, ids) = restore();
        assert_eq!(ids, ["first", "third"]);
        assert_eq!(backups(), kept);
        drop(m);

        // A file cut short partway through the second entry still recovers the intact first entry and backs up torn bytes.
        let repaired = read(&path);
        let cut = repaired.windows(8).rposition(|w| w == b"\"items\":").unwrap();
        let torn = repaired[..cut].to_vec();
        std::fs::write(&path, &torn).unwrap();
        let (_m, ids) = restore();
        assert_eq!(ids.len(), 1);
        let both = backups();
        assert_eq!(both.len(), 2);
        assert_eq!(both[0], kept[0]);
        assert_eq!((read(&both[0].1), read(&both[1].1)), (damaged.clone(), torn));
        assert_eq!(std::fs::metadata(&both[1].1).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn claude_chat(m: &HarnessManager, settings: ProviderSettings, model: Option<&str>) -> String {
        let id = uid();
        let s = HarnessManager::new_summary(id.clone(), None, Provider::Claude, "Chat".into(), None, settings, model.map(str::to_owned), true);
        m.insert(s, uid()).unwrap();
        m.threads_mut().get_mut(&id).unwrap().ready = true;
        id
    }

    #[tokio::test]
    async fn phone_can_close_only_an_untouched_chat_without_confirmation() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let phone = m.with_remote_scope(true, false);
        let chat = || claude_chat(&m, ProviderSettings::default_for(Provider::Claude), None);
        let close = |id: &str| serde_json::from_value::<WsClientMsg>(json!({
            "op":"close_empty_thread", "command_id":uid(), "thread_id":id, "epoch":m.summary(id).unwrap().epoch
        })).unwrap();
        let id = chat();
        assert_eq!(phone.close_command(&id, &uid(), Some("previous")).await.unwrap_err(), "thread_not_found");
        assert!(matches!(ws::command(m.remote_only(), close(&id), None).await,
            WsServerMsg::CommandAck { ok: false, error: Some(e), .. } if e == "permission_denied"));
        assert!(matches!(ws::command(phone.clone(), close(&id), None).await, WsServerMsg::CommandAck { ok: true, .. }));
        assert!(m.get_snapshot(&id).is_none());

        let running = chat();
        let stale = close(&running);
        m.publish_event(&running, None, Payload::TurnStarted { turn_id: "turn".into(), model: None });
        let resumed = chat();
        m.publish_event(&resumed, None, Payload::ItemUpserted { item: item(uid(), None, ChatItemKind::Message, Value::Null) });
        for (id, request) in [(&running, stale), (&resumed, close(&resumed))] {
            assert!(matches!(ws::command(phone.clone(), request, None).await,
                WsServerMsg::CommandAck { ok: false, error: Some(e), thread_id: Some(t), .. }
                    if e == "close_confirmation_required" && &t == id));
            assert!(m.get_snapshot(id).is_some());
        }
        assert_eq!(m.summary(&running).unwrap().active_turn_id.as_deref(), Some("turn"));
        m.shutdown().await;
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }
    async fn torn_down(p: &Pipe) {
        let mut reaped = p.reaped.clone();
        assert!(timeout(Duration::from_secs(3), reaped.wait_for(|done| *done)).await.expect("the pipe never ended").is_ok());
    }

    #[tokio::test]
    async fn a_pipe_ends_when_its_cli_exits_with_stdout_still_open() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let p = Pipe::spawn(sh("sleep 5 & exit 0"), &m, PipeOwner::Codex, |_, _, _| {}).unwrap();
        assert!(m.inner.reaping.load(Ordering::Acquire), "a process starts the reaper");
        torn_down(&p).await;
        assert!(!p.alive() && !lock(&m.inner.children).contains_key(&p.generation));
    }

    #[tokio::test]
    async fn the_reaper_spares_requests_background_work_and_unresumable_chats() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = claude_chat(&m, ProviderSettings::default_for(Provider::Claude), None);
        let p = Pipe::spawn(sh("cat >/dev/null"), &m, PipeOwner::Claude(&id, None), |_, _, _| {}).unwrap();
        let (sender, waiter) = oneshot::channel();
        lock(&p.pending).insert("c1".into(), Reply { sender, starting_thread: None, side_question: false });
        assert_eq!(m.reap_idle(Duration::ZERO), 0, "someone waits for a reply");
        drop(waiter);

        p.background.store(true, Ordering::Relaxed);
        assert_eq!(m.reap_idle(Duration::ZERO), 0, "background work is under way");
        p.background.store(false, Ordering::Relaxed);

        m.threads_mut().get_mut(&id).unwrap().last_started = Some("t1".into());
        assert_eq!(m.reap_idle(Duration::ZERO), 0, "the conversation could not be resumed");
        m.threads_mut().get_mut(&id).unwrap().state.snapshot.thread.native_resume_id = Some("native-1".into());

        assert!(p.alive() && lock(&p.pending).len() == 1);
        assert_eq!(m.reap_idle(Duration::ZERO), 1, "nobody waits for the reply that is left");
        torn_down(&p).await;
        m.shutdown().await;
    }

    #[test]
    fn background_work_is_recognised_by_its_tool_result() {
        let mut work = HashSet::new();
        for id in ["one", "two"] {
            track_background(&mut work, &json!({"type":"user","tool_use_result":{"isAsync":true},"message":{"content":[{"tool_use_id":id}]}}));
        }
        track_background(&mut work, &json!({"type":"system","subtype":"task_notification","task_id":"task","tool_use_id":"one"}));
        assert_eq!(work, HashSet::from(["two".to_owned()]));
        let user = |result: &Value| {
            let mut tasks = HashSet::new();
            track_background(&mut tasks, &json!({"type":"user","tool_use_result":result}));
            !tasks.is_empty()
        };
        for r in [json!({"isAsync":true}), json!({"status":"async_launched"}), json!({"backgroundTaskId":"b1"}), json!({"backgroundOutputPath":"/tmp/b1"})] {
            assert!(user(&r), "{r}");
        }
        for r in [json!({"stdout":"ok","isAsync":false,"status":"completed","backgroundTaskId":null}), json!("async_launched"), json!([]), Value::Null] {
            assert!(!user(&r), "{r}");
        }
        track_background(&mut work, &json!({"type":"assistant","tool_use_result":{"isAsync":true}}));
        assert_eq!(work.len(), 1);
    }

    #[test]
    fn persisted_metadata_strings_are_capped() {
        let thread = HarnessManager::new_summary(
            uid(), None, Provider::Claude, "Big".into(), None, ProviderSettings::default_for(Provider::Claude), None, true,
        );
        let big = "가".repeat(PERSIST_MAX_TEXT_BYTES);
        let capped = &big[..big.floor_char_boundary(PERSIST_MAX_TEXT_BYTES)];
        let meta = |text: &str| json!({"block":{"input":{"content":text,"edits":[text, "short", 7, true, null]}}});
        let live = ThreadSnapshot {
            epoch: thread.epoch.clone(), thread, seq: 0, pending_approvals: vec![],
            items: vec![item("tool".into(), None, ChatItemKind::ToolCall, meta(&big))],
            latest_plan: vec![], latest_diff: None, token_usage: None, rate_limit: None, account_switched: false,
        };
        assert!(snapshot_for_disk(&live).items[0].metadata == meta(capped), "strings are cut and the shape is kept");
        assert!(live.items[0].metadata == meta(&big), "the open chat keeps everything");
    }

    #[tokio::test]
    async fn a_returning_cli_keeps_its_resolved_model() {
        const FULL: &str = "claude-sonnet-5-6";
        let claude = |model: &str| ProviderSettings::Claude(ClaudeSettings { model: Some(model.into()), ..Default::default() });
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = claude_chat(&m, claude("sonnet"), Some(FULL));
        for (n, (settings, shown)) in [(None, FULL), (Some(claude("sonnet")), FULL), (Some(claude("opus")), "opus")].into_iter().enumerate() {
            m.switch_cli(&id, Provider::Codex, None, &format!("away-{n}")).await.unwrap();
            let back = m.switch_cli(&id, Provider::Claude, settings, &format!("back-{n}")).await.unwrap();
            assert_eq!(back.model.as_deref(), Some(shown), "return {n}");
        }
    }

    #[test]
    fn login_shell_env_filter_keeps_mcp_and_toolchain_vars_and_blocks_session_or_injection_vars() {
        for allowed in [
            "PATH", "HOMEBREW_PREFIX", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "MISE_DATA_DIR",
            "ASDF_DIR", "VOLTA_HOME", "FNM_DIR", "UV_CACHE_DIR", "GH_TOKEN",
            "GITHUB_PERSONAL_ACCESS_TOKEN", "BRAVE_API_KEY", "SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS",
            "HTTPS_PROXY", "DOCKER_HOST", "KUBECONFIG", "SSH_AUTH_SOCK",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        ] {
            assert!(allow_login_shell_env_key(allowed), "expected {allowed} to be allowed");
        }
        for blocked in [
            "", "1BAD", "A-B", "_", "PWD", "OLDPWD", "SHLVL", "TERM", "TERM_PROGRAM",
            "TERM_SESSION_ID", "TMPDIR", "LANG", "LC_ALL", "CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_OAUTH_TOKEN", "CODEX_SANDBOX_NETWORK_DISABLED",
            "NOCAP_INTERNAL", "DYLD_INSERT_LIBRARIES", "LD_PRELOAD", "XPC_SERVICE_NAME",
        ] {
            assert!(!allow_login_shell_env_key(blocked), "expected {blocked} to be blocked");
        }
    }

    #[tokio::test]
    async fn close_gracefully_delivers_stdin_eof_before_sigkill_fallback() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let marker = std::env::temp_dir().join(format!("nocap-eof-{}", uid()));
        let script = format!("cat >/dev/null; printf 'clean_eof' > '{}'", marker.display());
        let p = Pipe::spawn(sh(&script), &m, PipeOwner::Codex, |_, _, _| {}).unwrap();
        p.close_gracefully().await;
        assert!(!p.alive());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "clean_eof");
        let _ = std::fs::remove_file(&marker);

        // A child that ignores stdin EOF is still killed after GRACEFUL_CLOSE_TIMEOUT.
        let stubborn = Pipe::spawn(sh("trap '' TERM; sleep 30"), &m, PipeOwner::Codex, |_, _, _| {}).unwrap();
        timeout(Duration::from_secs(3), stubborn.close_gracefully()).await.expect("stubborn child reaped");
        assert!(!stubborn.alive());
        m.shutdown().await;
    }

    #[tokio::test]
    async fn indefinite_approvals_have_no_deadline_while_finite_lifetimes_expire() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let id = claude_chat(&m, ProviderSettings::default_for(Provider::Claude), None);
        let p = Pipe::spawn(sh("cat >/dev/null"), &m, PipeOwner::Claude(&id, None), |_, _, _| {}).unwrap();
        m.publish_event(&id, Some("t1"), Payload::TurnStarted { turn_id: "t1".into(), model: None });

        let infinite_req = request(&id, Some("t1".into()), Provider::Claude, ApprovalKind::CommandExecution, "Interactive");
        let infinite_id = infinite_req.approval_id.clone();
        m.approval(&p, json!("inf"), infinite_req, Duration::MAX, |d| json!({"decision": d.map(|r| r.decision)}));
        assert!(lock(&m.inner.approvals.pending)[&infinite_id].deadline.is_none());

        let finite_req = request(&id, Some("t1".into()), Provider::Codex, ApprovalKind::UserInput, "Timed");
        let finite_id = finite_req.approval_id.clone();
        m.approval(&p, json!("fin"), finite_req, Duration::from_millis(30), |d| json!({"decision": d.map(|r| r.decision)}));
        assert!(lock(&m.inner.approvals.pending)[&finite_id].deadline.is_some());

        timeout(Duration::from_secs(2), async {
            while m.get_snapshot(&id).unwrap().pending_approvals.iter().any(|a| a.approval_id == finite_id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("finite approval expired");

        // The Duration::MAX approval remains pending and resolvable.
        let snap = m.get_snapshot(&id).unwrap();
        let still_open = snap.pending_approvals.iter().find(|a| a.approval_id == infinite_id).expect("infinite approval stays open");
        m.resolve_approval(&infinite_id, ApprovalResolution {
            decision: "accept".into(),
            answers: None,
            updated_input: None,
            revision: Some(still_open.revision),
        }).unwrap();
        assert!(m.get_snapshot(&id).unwrap().pending_approvals.is_empty());
        m.shutdown().await;
    }

    #[tokio::test]
    async fn reconcile_detaches_diverged_past_cli_session_and_preserves_within_grace() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let base_ts = chrono::DateTime::parse_from_rfc3339("2026-12-30T09:00:00Z").unwrap().to_utc();
        let mut chat = HarnessManager::new_summary(
            "t-div".into(), Some("cl-1".into()), Provider::Claude, "Sim".into(),
            None, ProviderSettings::default_for(Provider::Claude), None, true,
        );
        chat.cli_sessions.push(CliSession {
            provider: Provider::Antigravity,
            native_resume_id: Some("ag-orig".into()),
            settings: ProviderSettings::default_for(Provider::Antigravity),
            model: None,
            seen_item_id: Some("hist:0".into()),
            last_seen_at: Some(base_ts.to_rfc3339()),
            last_seen_message_count: Some(10),
            detached: false,
        });
        m.insert(chat, uid()).unwrap();
        m.threads_mut().get_mut("t-div").unwrap().ready = true;
        assert!(m.has_native_session(Provider::Antigravity, "ag-orig", None));

        let within_grace = ObservedNativeSession {
            provider: Provider::Antigravity,
            id: "ag-orig".into(),
            resume_id: Some("ag-orig".into()),
            updated_at: base_ts + chrono::Duration::seconds(10),
            message_count: 10,
            active: false,
        };
        assert_eq!(m.reconcile_external_sessions(&[within_grace]).await, 0);
        assert!(m.has_native_session(Provider::Antigravity, "ag-orig", None));

        let diverged = ObservedNativeSession {
            provider: Provider::Antigravity,
            id: "ag-orig".into(),
            resume_id: Some("ag-orig".into()),
            updated_at: base_ts + chrono::Duration::seconds(120),
            message_count: 12,
            active: false,
        };
        assert_eq!(m.reconcile_external_sessions(&[diverged]).await, 1);
        assert!(!m.has_native_session(Provider::Antigravity, "ag-orig", None));
        let snap = m.get_snapshot("t-div").unwrap();
        let ag = snap.thread.cli_sessions.iter().find(|c| c.provider == Provider::Antigravity).unwrap();
        assert!(ag.detached);
        assert_eq!(ag.native_resume_id, None);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn restore_backfills_missing_last_seen_at_and_detects_external_divergence() {
        let dir = std::env::temp_dir().join(format!("nocap-backfill-{}", uid()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("threads.json");
        let mut chat = HarnessManager::new_summary(
            "t-legacy".into(), Some("cl-legacy".into()), Provider::Claude, "Legacy".into(),
            None, ProviderSettings::default_for(Provider::Claude), None, false,
        );
        chat.cli_sessions.push(CliSession {
            provider: Provider::Antigravity,
            native_resume_id: Some("ag-legacy".into()),
            settings: ProviderSettings::default_for(Provider::Antigravity),
            model: None,
            seen_item_id: Some("hist:80".into()),
            last_seen_at: None,
            last_seen_message_count: None,
            detached: false,
        });
        let mut hist = item("hist:80".into(), None, ChatItemKind::Message, Value::Null);
        hist.timestamp = "2026-12-30T09:16:41Z".into();
        let snap = ThreadSnapshot {
            epoch: chat.epoch.clone(), thread: chat, items: vec![hist], pending_approvals: vec![],
            latest_diff: None, latest_plan: vec![], token_usage: None, rate_limit: None,
            account_switched: false, seq: 1,
        };
        std::fs::write(&path, json!({"version": 1, "threads": [snap]}).to_string()).unwrap();
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy").with_persistence(path);
        let restored = m.get_snapshot("t-legacy").unwrap();
        assert_eq!(restored.thread.cli_sessions[0].last_seen_at.as_deref(), Some("2026-12-30T09:16:41Z"));
        let newer = ObservedNativeSession {
            provider: Provider::Antigravity,
            id: "ag-legacy".into(),
            resume_id: Some("ag-legacy".into()),
            updated_at: chrono::DateTime::parse_from_rfc3339("2026-12-30T11:50:03Z").unwrap().to_utc(),
            message_count: 193,
            active: false,
        };
        assert_eq!(m.reconcile_external_sessions(&[newer]).await, 1);
        assert!(!m.has_native_session(Provider::Antigravity, "ag-legacy", None));
        m.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconcile_retires_stale_idle_single_cli_and_detaches_busy_same_cli() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let base_ts = chrono::DateTime::parse_from_rfc3339("2026-12-30T09:00:00Z").unwrap().to_utc();
        let mut idle_chat = HarnessManager::new_summary(
            "t-idle".into(), Some("ag-1".into()), Provider::Antigravity, "Idle".into(),
            None, ProviderSettings::default_for(Provider::Antigravity), None, false,
        );
        idle_chat.native_synced_at = Some(base_ts.to_rfc3339());
        idle_chat.native_synced_message_count = Some(5);
        m.insert(idle_chat, uid()).unwrap();
        m.threads_mut().get_mut("t-idle").unwrap().ready = true;

        let mut busy_chat = HarnessManager::new_summary(
            "t-busy".into(), Some("ag-2".into()), Provider::Antigravity, "Busy".into(),
            None, ProviderSettings::default_for(Provider::Antigravity), None, false,
        );
        busy_chat.native_synced_at = Some(base_ts.to_rfc3339());
        busy_chat.native_synced_message_count = Some(5);
        m.insert(busy_chat, uid()).unwrap();
        m.threads_mut().get_mut("t-busy").unwrap().ready = true;
        m.publish_event("t-busy", Some("turn-1"), Payload::TurnStarted { turn_id: "turn-1".into(), model: None });

        let moved = |id: &str| ObservedNativeSession {
            provider: Provider::Antigravity,
            id: id.into(),
            resume_id: Some(id.into()),
            updated_at: base_ts + chrono::Duration::seconds(300),
            message_count: 8,
            active: false,
        };
        assert_eq!(m.reconcile_external_sessions(&[moved("ag-1"), moved("ag-2")]).await, 2);
        assert!(m.get_snapshot("t-idle").is_none());
        let busy_snap = m.get_snapshot("t-busy").unwrap();
        assert!(busy_snap.thread.detached_from_native);
        assert_eq!(busy_snap.thread.native_resume_id, None);
        assert!(!m.has_native_session(Provider::Antigravity, "ag-2", None));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn manual_detach_separates_past_cli_while_running_and_refuses_busy_current() {
        let m = HarnessManager::with_binaries("no-codex", "no-claude", "no-agy");
        let mut chat = HarnessManager::new_summary(
            "t-man".into(), Some("cl-live".into()), Provider::Claude, "Manual".into(),
            None, ProviderSettings::default_for(Provider::Claude), None, true,
        );
        chat.cli_sessions.push(CliSession {
            provider: Provider::Antigravity,
            native_resume_id: Some("ag-past".into()),
            settings: ProviderSettings::default_for(Provider::Antigravity),
            model: None,
            seen_item_id: None,
            last_seen_at: None,
            last_seen_message_count: None,
            detached: false,
        });
        m.insert(chat, uid()).unwrap();
        m.threads_mut().get_mut("t-man").unwrap().ready = true;
        m.publish_event("t-man", Some("turn-1"), Payload::TurnStarted { turn_id: "turn-1".into(), model: None });

        // Detaching a past CLI session works even while the current CLI is actively running.
        let past_res = m.detach_native_session("t-man", Some(Provider::Antigravity), &uid()).await.unwrap();
        assert_eq!(past_res.detached_provider, Some(Provider::Antigravity));
        assert_eq!(past_res.detached_session_id.as_deref(), Some("ag-past"));
        assert!(!m.has_native_session(Provider::Antigravity, "ag-past", None));

        // Detaching the current CLI is refused while running, then succeeds once idle.
        assert_eq!(m.detach_native_session("t-man", Some(Provider::Claude), &uid()).await.unwrap_err(), "turn_active");
        m.finish("t-man", "turn-1", "completed", None);
        let cur_res = m.detach_native_session("t-man", None, &uid()).await.unwrap();
        assert_eq!(cur_res.detached_provider, Some(Provider::Claude));
        assert_eq!(cur_res.detached_session_id.as_deref(), Some("cl-live"));
        assert!(cur_res.thread.detached_from_native);
        assert_eq!(cur_res.thread.native_resume_id, None);
        assert!(!m.has_native_session(Provider::Claude, "cl-live", None));
        m.shutdown().await;
    }
}
