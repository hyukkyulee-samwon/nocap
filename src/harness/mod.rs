//! Local runtime for the three official CLI transports.
mod antigravity;
pub(crate) mod api_agent;
#[allow(unused_imports)] // Public bridge for the embedding binary and standalone harness clients.
pub use api_agent::{NativeApiModelRequest, NativeApiModelResponse, NativeApiRunner, NativeApiStreamChunk, NativeApiToolCall};
mod claude;
mod codex;
pub mod commands;
#[path = "../mobile_alerts.rs"]
pub mod mobile_alerts;
pub mod worktree;
pub mod ws;

use antigravity::AntigravityManager;
use chat_protocol::*;
use chrono::Utc;
use claude::ClaudeManager;
use codex::CodexSupervisor;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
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
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
/// One thread/resume reply carries a whole transcript on a single line.
const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 2048;
const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const REAP_INTERVAL: Duration = Duration::from_secs(60);
/// The decision given to a provider reply when nobody answered in time.
const TIMEOUT_DECISION: &str = "timeout";
const REMOTE_WORKSPACE: &str = "nocap-workspace";
/// Reading a native session back from disk may never hold up opening its thread.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// How much of an earlier conversation a continued chat is told about.
const PREAMBLE_BYTES: usize = 48 * 1024;
const PREAMBLE_TURNS: usize = 40;
const PREAMBLE_TURN_CHARS: usize = 4000;
/// What a continued chat is asked when the user has not typed anything yet.
const CONTINUE_PROMPT: &str = "이전 대화에 이어서 계속 진행해 주세요.";
/// A turn this long is worth telling someone who has looked away that it finished.
const LONG_TURN: Duration = Duration::from_secs(20);
/// An approval open for less than this resolves itself before anyone could answer.
const NOTIFY_APPROVAL_MIN: Duration = Duration::from_secs(10);
/// Where the desktop keeps uploaded images. Nothing outside it is ever attached.
const ATTACHMENT_DIR: &str = "nocap-attachments";
const MAX_ATTACHMENT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 8;
type Result<T> = std::result::Result<T, String>;
type Payload = HarnessEventPayload;

#[cfg(all(unix, not(test)))]
fn login_shell_env() -> &'static HashMap<String, String> {
    const KEYS: &[&str] = &[
        "ANDROID_HOME", "ANDROID_SDK_ROOT", "JAVA_HOME", "CARGO_HOME", "RUSTUP_HOME",
        "NVM_DIR", "PYENV_ROOT", "GOPATH", "PNPM_HOME", "BUN_INSTALL", "DEVELOPER_DIR",
        "SSH_AUTH_SOCK", "PATH",
    ];
    static ENV: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let deadline = Instant::now() + Duration::from_millis(1500);
        let (send, recv) = std::sync::mpsc::channel();
        // cli_command is synchronous and can be called from inside a Tokio runtime.
        let _ = std::thread::Builder::new().spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                return;
            };
            rt.block_on(async {
                // Give env only the requested exports. Discard any login banner before the NUL.
                let script = r#"pairs=()
                    for key in "$@"; do
                        [[ ${(tP)key} == *export* ]] && pairs+=("$key=${(P)key}")
                    done
                    builtin printf '\0'
                    exec /usr/bin/env -i -0 "${pairs[@]}""#;
                let mut cmd = Command::new("/bin/zsh");
                let Ok(child) = cmd.args(["-lic", script, "nocap"]).args(KEYS)
                    .stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped())
                    .kill_on_drop(true).spawn() else {
                    return;
                };
                if let Ok(Ok(out)) = tokio::time::timeout_at(deadline, child.wait_with_output()).await
                    && out.status.success()
                    && let Some(start) = out.stdout.iter().position(|b| *b == 0)
                {
                    let env = out.stdout[start + 1..].split(|b| *b == 0)
                        .filter_map(|pair| std::str::from_utf8(pair).ok()?.split_once('='))
                        .filter(|(key, _)| KEYS.contains(key))
                        .map(|(key, value)| (key.to_owned(), value.to_owned()))
                        .collect();
                    let _ = send.send(env);
                }
            });
        });
        recv.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or_default()
    })
}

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
    #[cfg(all(unix, not(test)))]
    if let Some(path) = login_shell_env().get("PATH") {
        for dir in std::env::split_paths(path) {
            if dir.is_absolute() && !paths.contains(&dir) {
                paths.push(dir);
            }
        }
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
    #[cfg(all(unix, not(test)))]
    for (key, value) in login_shell_env() {
        if key != "PATH" && std::env::var_os(key).is_none() {
            cmd.env(key, value);
        }
    }
    if let Ok(path) = std::env::join_paths(cli_dirs()) {
        cmd.env("PATH", path);
    }
    cmd.env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    cmd
}

/// What the harness needs from the app around it: the native session archive and the
/// notification queue. `main.rs` has both at its root. The integration tests include this
/// module by path, so their crate root may provide its own or have neither.
mod host {
    use chat_protocol::Provider;

    /// A native session as its own app recorded it.
    pub(super) struct PriorSession {
        pub title: String,
        pub cwd: Option<String>,
        /// Oldest first. `true` marks what the user wrote.
        pub messages: Vec<(bool, String)>,
    }

    // Stand-ins for a crate root that has no `sessions` or `notifier` module.
    #[allow(dead_code)]
    mod sessions {
        pub struct Summary {
            pub title: String,
            pub cwd: Option<String>,
        }
        pub struct Message {
            pub role: String,
            pub text: String,
        }
        pub struct Detail {
            pub summary: Summary,
            pub messages: Vec<Message>,
        }
        pub fn get_session_detail(_: chat_protocol::Provider, _: &str) -> Option<Detail> {
            None
        }
    }
    #[allow(dead_code)]
    mod notifier {
        pub fn enqueue_notification(_: &str, _: &str, _: &str) {}
    }

    /// The Codex archive indexes rollout filenames, while a live thread supplies its UUID.
    fn rollout_stem(dir: &std::path::Path, id: &str, depth: usize) -> Option<String> {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let kind = entry.file_type().ok()?;
            let path = entry.path();
            if kind.is_dir() && depth > 1 {
                return rollout_stem(&path, id, depth - 1);
            }
            if !kind.is_file() || path.extension()? != "jsonl" {
                return None;
            }
            let stem = path.file_stem()?.to_str()?;
            (super::codex_thread_id(stem) == id).then(|| stem.to_owned())
        })
    }

    /// Reads the archive from disk. Call it from a blocking task.
    pub(super) fn session(provider: Provider, id: &str) -> Option<PriorSession> {
        // A glob import in a block shadows the stand-ins when the root has the real module.
        #[allow(unused_imports)]
        use crate::*;
        let kind = serde_json::from_value(serde_json::Value::from(provider.as_str())).ok()?;
        let rollout = if provider == Provider::Codex && uuid::Uuid::parse_str(id).is_ok() {
            dirs::home_dir().and_then(|home| rollout_stem(&home.join(".codex/sessions"), id, 4))
        } else {
            None
        };
        let archive_id = rollout.as_deref().unwrap_or(id);
        let detail = sessions::get_session_detail(kind, archive_id).or_else(|| {
            let native = super::codex_thread_id(id);
            if provider == Provider::Codex && native != archive_id {
                sessions::get_session_detail(kind, native)
            } else {
                None
            }
        })?;
        Some(PriorSession {
            title: detail.summary.title,
            cwd: detail.summary.cwd,
            messages: detail
                .messages
                .into_iter()
                .map(|m| (m.role == "user", m.text))
                .collect(),
        })
    }

    pub(super) fn notify(title: &str, body: &str, action: &str) {
        #[allow(unused_imports)]
        use crate::*;
        notifier::enqueue_notification(title, body, action);
    }
}

/// The original repo for a deleted Claude or nocap worktree.
fn worktree_repo(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let end = ["/.claude/worktrees/", "/.nocap-worktrees/"]
        .iter().filter_map(|marker| text.find(marker)).min()?;
    let repo = &text[..end];
    (!repo.is_empty()).then(|| PathBuf::from(repo))
}

/// The folder a paired device's chat runs in when it names none. Never the daemon's
/// own working directory: the app launcher sets that to `nocap.app/Contents/Resources`.
fn remote_workspace(home: &Path) -> Result<PathBuf> {
    let dir = home.join(REMOTE_WORKSPACE);
    std::fs::create_dir_all(&dir).map_err(|_| "cwd_not_found")?;
    Ok(dir)
}

/// The directory a new thread runs in. Every failure is a wire code, never a Mac path.
#[cfg(test)]
#[allow(dead_code)]
pub fn resolve_cwd(cwd: Option<String>, remote: bool) -> Result<Option<String>> {
    locate_cwd(cwd, remote, false, dirs::home_dir().as_deref()).map(|(cwd, _)| cwd)
}

/// `resuming` lets a past chat outlive its folder. The flag in the result says the
/// chat was moved to another one.
fn locate_cwd(
    cwd: Option<String>, remote: bool, resuming: bool, home: Option<&Path>,
) -> Result<(Option<String>, bool)> {
    let home = || home.ok_or("cwd_not_found");
    let mut moved = false;
    let path = match cwd.filter(|s| !s.trim().is_empty()) {
        None if remote => remote_workspace(home()?)?,
        None if std::env::current_dir().is_ok_and(|cwd| {
            cwd.ancestors().any(|dir| dir.ends_with("Contents")
                && dir.parent().and_then(Path::extension).is_some_and(|ext| ext == "app"))
        }) => {
            return Ok((Some(home()?.to_string_lossy().into_owned()), false));
        }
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
                match worktree_repo(&path).filter(|repo| repo.is_dir()) {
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
            if part == ".nocap-worktrees" {
                continue;
            }
            if part == ".claude" && parts.next_if(|name| *name == "worktrees").is_some() {
                continue;
            }
            if part.as_encoded_bytes().starts_with(b".") {
                return Err("remote_cwd_not_allowed".into());
            }
        }
        return path
            .into_os_string()
            .into_string()
            .map(|path| (Some(path), moved))
            .map_err(|_| "remote_cwd_not_allowed".into());
    }
    let path = std::path::absolute(path).map_err(|_| "cwd_not_found")?;
    Ok((Some(path.to_string_lossy().into_owned()), moved))
}

/// A fresh worktree of the repository `cwd` is in, named after what the chat is about.
async fn isolated_cwd(cwd: Option<String>, prompt: Option<String>) -> Result<(String, String)> {
    let cwd = cwd.ok_or("not_a_git_repo")?;
    let made = tokio::task::spawn_blocking(move || {
        worktree::create_worktree(&cwd, prompt.as_deref())
    });
    let info = made.await.map_err(|_| "worktree_create_failed")??;
    let root = info.worktree_root.unwrap_or_else(|| info.path.clone());
    Ok((info.path, root))
}

/// The thread ID inside a `rollout-<timestamp>-<uuid>` file stem, which is how the
/// session archive names a Codex chat. `thread/resume` takes the UUID alone.
fn codex_thread_id(id: &str) -> &str {
    id.len()
        .checked_sub(36)
        .filter(|_| id.starts_with("rollout-"))
        .and_then(|at| id.get(at..))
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

/// Keep the size and identity of long character runs (e.g. padding in CLI output)
/// without copying thousands of identical characters into the continuation prompt.
fn compact_runs(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let mut count = 1;
        while chars.next_if_eq(&c).is_some() {
            count += 1;
        }
        if count >= 1024 {
            out.push_str(&format!("[{c:?} × {count}]"));
        } else {
            out.extend(std::iter::repeat_n(c, count));
        }
    }
    out
}

fn snapshot_messages(snapshot: &ThreadSnapshot) -> impl DoubleEndedIterator<Item = (bool, &str)> {
    snapshot.items.iter()
        .filter(|i| i.kind == ChatItemKind::Message
            && matches!(i.role, ChatRole::User | ChatRole::Assistant)
            && !i.text.trim().is_empty())
        .map(|i| (i.role == ChatRole::User, i.text.as_str()))
}

fn prior_from_snapshot(snapshot: &ThreadSnapshot) -> host::PriorSession {
    let mut messages: Vec<_> = snapshot_messages(snapshot).rev().take(PREAMBLE_TURNS)
        .map(|(user, text)| (user, clip(text, PREAMBLE_TURN_CHARS)))
        .collect();
    messages.reverse();
    host::PriorSession {
        title: snapshot.thread.title.clone(),
        cwd: snapshot.thread.cwd.clone(),
        messages,
    }
}

/// What a fresh CLI chat is told about the native session it carries on from: its
/// title, folder and last turns, newest kept first when the budget runs out.
fn continuation_preamble(provider: Provider, prior: &host::PriorSession) -> String {
    let mut turns = Vec::new();
    let mut budget = PREAMBLE_BYTES;
    for (user, text) in prior.messages.iter().rev().take(PREAMBLE_TURNS) {
        let text = clip(text, PREAMBLE_TURN_CHARS);
        if text.is_empty() {
            continue;
        }
        let turn = format!("[{}]\n{text}", if *user { "User" } else { "Assistant" });
        if turn.len() > budget {
            break;
        }
        budget -= turn.len();
        turns.push(compact_runs(&turn));
    }
    turns.reverse();
    let mut out = format!(
        "This chat continues an earlier {} conversation. Its recent turns follow as context. \
         Do not answer them again.\nTitle: {}\n",
        provider.display_name(),
        clip(&prior.title, 120)
    );
    if let Some(cwd) = prior.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()) {
        out.push_str(&format!("Folder: {}\n", clip(cwd, 240)));
    }
    out.push_str("\n--- earlier conversation ---\n");
    out.push_str(&turns.join("\n\n"));
    out.push_str("\n--- end of earlier conversation ---\n\n");
    out
}

fn completion_title(provider: Provider) -> String {
    format!("✅ {} 응답 완료", provider.display_name())
}

/// Both kinds of harness notification navigate to the same thread.
#[allow(dead_code)]
pub fn is_completion_notice(title: &str) -> bool {
    [Provider::Claude, Provider::Codex, Provider::Antigravity].into_iter()
        .any(|provider| title == completion_title(provider))
}

/// A short line for a notification. Notifications are mirrored off this Mac, so a
/// command is reduced to its program and subcommand: arguments can carry secrets.
fn approval_summary(a: &ApprovalRequest) -> String {
    let command = a.command.as_deref().or_else(|| {
        a.tool_input
            .as_ref()
            .and_then(|input| input["command"].as_str())
    });
    if let Some(command) = command {
        let mut words = command.split_whitespace();
        let program = words.next().unwrap_or_default();
        let program = program.rsplit('/').next().unwrap_or(program);
        let plain = |w: &&str| {
            w.len() <= 24 && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        if plain(&program) && !program.is_empty() {
            return match words.next().filter(|sub| matches!((program, *sub),
                ("git", "status" | "diff" | "commit" | "push" | "pull" | "checkout" | "branch" | "log")
                | ("cargo", "test" | "build" | "check" | "clippy")
                | ("npm" | "bun" | "pnpm", "run" | "test" | "build" | "install")
                | ("docker", "ps" | "build" | "compose")
            )) {
                Some(sub) => format!("{program} {sub}"),
                None => program.into(),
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
    if settings.api_credit_account_id().is_some_and(|id| !valid_resume_id(id)) {
        return Err("invalid_settings".into());
    }
    let (values, tools): (Vec<&Option<String>>, &[String]) = match settings {
        ProviderSettings::Claude(s) => (
            vec![
                &s.model,
                &s.effort,
                &s.permission_mode,
                &s.api_credit_account_id,
            ],
            &s.allowed_tools,
        ),
        ProviderSettings::Antigravity(s) => {
            if s.effort
                .as_deref()
                .is_some_and(|e| !antigravity::EFFORTS.contains(&e))
                || s.mode
                    .as_deref()
                    .is_some_and(|m| {
                        let native_mode = s.api_credit_account_id.is_some()
                            && matches!(m, "ask" | "bypass-permissions");
                        !m.is_empty() && !antigravity::MODES.contains(&m) && !native_mode
                    })
            {
                return Err("invalid_settings".into());
            }
            (vec![&s.model], &[])
        }
        ProviderSettings::Codex(s) => {
            if s.api_credit_account_id.is_some() {
                codex::sandbox(s)?;
                if !matches!(s.approval_policy.as_deref(),
                    None | Some("default" | "never" | "on-request" | "untrusted" | "on-failure"))
                {
                    return Err("invalid_settings".into());
                }
            }
            return Ok(());
        }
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
            matches!(s.mode.as_deref(), Some("auto" | "accept-edits" | "bypass-permissions"))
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

/// An uploaded image that passed `validate_attachments`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Image {
    /// Canonical, so no link stands between this check and the CLI that reads it.
    path: String,
    mime: &'static str,
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    })
}

/// A client names files on this Mac. Each must be a regular image file inside the
/// upload folder: not a link, and not a path that leaves the folder.
fn validate_attachments(attachments: &[AttachmentRef]) -> Result<Vec<Image>> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    if attachments.len() > MAX_ATTACHMENTS {
        return Err("too_many_attachments".into());
    }
    let root = std::env::temp_dir()
        .join(ATTACHMENT_DIR)
        .canonicalize()
        .map_err(|_| "attachment_not_found")?;
    attachments
        .iter()
        .map(|attachment| {
            let given = Path::new(&attachment.path);
            if !given.is_absolute() {
                return Err("attachment_not_allowed".into());
            }
            // Not followed, so a link is refused whatever it points at.
            let meta = given
                .symlink_metadata()
                .map_err(|_| "attachment_not_found")?;
            let path = given.canonicalize().map_err(|_| "attachment_not_found")?;
            if !meta.is_file() || path == root || !path.starts_with(&root) {
                return Err("attachment_not_allowed".into());
            }
            let mime = image_mime(&path).ok_or("unsupported_image_type")?;
            if meta.len() > MAX_ATTACHMENT_BYTES {
                return Err("attachment_too_large".into());
            }
            let path = path.into_os_string().into_string();
            Ok(Image {
                path: path.map_err(|_| "attachment_not_allowed")?,
                mime,
            })
        })
        .collect()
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
        supports_steer: true,
        supports_approvals: true,
        supports_interrupt: true,
        supports_live_settings: provider == Provider::Claude,
        models: vec![],
        permission_modes: vec![],
        approval_policies: vec![],
        sandbox_modes: vec![],
        slash_commands: vec![],
        slash_command_entries: vec![],
        observed_at: now(),
    }
}
/// A provider's commands with their descriptions, respecting `home` so tests stay isolated.
async fn command_catalog(
    provider: Provider,
    home: Option<PathBuf>,
    live: Vec<String>,
) -> (Vec<String>, Vec<SlashCommandInfo>) {
    let entries = commands::command_entries(provider, home, None, live).await;
    let names = entries
        .iter()
        .cloned()
        .map(commands::legacy_command_name)
        .collect();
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
    let input = count(&["input_tokens", "inputTokens"]);
    let output = count(&["output_tokens", "outputTokens"]);
    TurnTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: count(&[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cachedInputTokens",
            "cachedReadTokens",
        ]),
        reasoning_tokens: count(&["thinking_tokens", "reasoningOutputTokens", "thoughtTokens"]),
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
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // The child started its own group. Its shell children may still hold the pipes.
        unsafe { kill(-self.0, 9) };
    }
}

/// Every writer, reader, RPC table and approval belongs to exactly one generation.
struct Pipe {
    // Only API-born Codex threads have a public ID different from the app-server ID.
    codex_aliases: Mutex<HashMap<String, String>>,
    generation: String,
    claude_api_token: Mutex<Option<ClaudeApiToken>>,
    writer: mpsc::Sender<WriteFrame>,
    pending: Mutex<HashMap<String, Reply>>,
    next: AtomicU64,
    revision: AtomicU64,
    retired: AtomicBool,
    stop: watch::Sender<bool>,
    reaped: watch::Receiver<bool>,
    stderr: Mutex<VecDeque<u8>>,
    /// How long a write or a reply may take, in milliseconds. Shared with the manager.
    patience: Arc<AtomicU64>,
}
impl Pipe {
    fn patience(&self) -> Duration {
        Duration::from_millis(self.patience.load(Ordering::Relaxed))
    }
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
        binding: PipeOwner<'_>,
        mut frame: impl FnMut(&HarnessManager, &Arc<Pipe>, Value) + Send + 'static,
    ) -> Result<Arc<Self>> {
        if owner.inner.closed.load(Ordering::Acquire) {
            return Err("shutdown".into());
        }
        let is_claude = matches!(binding, PipeOwner::Claude(..));
        let (thread, claude_api_token) = match binding {
            PipeOwner::Codex => (None, None),
            PipeOwner::Antigravity(id) => (Some(id), None),
            PipeOwner::Claude(id, token) => (Some(id), token),
        };
        let previous = thread.map(|id| owner.generation(id)).transpose()?;
        if is_claude {
            cmd.process_group(0);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let group = if is_claude {
            Some(ClaudeProcessGroup(child.id().ok_or("missing child pid")? as i32))
        } else {
            None
        };
        let mut stdin = child.stdin.take().ok_or("missing stdin")?;
        let stdout = child.stdout.take().ok_or("missing stdout")?;
        let mut stderr = child.stderr.take().ok_or("missing stderr")?;
        let (writer, mut writes) = mpsc::channel::<WriteFrame>(256);
        let (stop, mut stopping) = watch::channel(false);
        let mut stop_child = stop.subscribe();
        let (done, reaped) = watch::channel(false);
        let pipe = Arc::new(Self {
            codex_aliases: Mutex::default(),
            generation: uid(),
            claude_api_token: Mutex::new(claude_api_token),
            writer,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
            revision: AtomicU64::new(1),
            retired: AtomicBool::default(),
            stop,
            reaped,
            stderr: Mutex::new(VecDeque::with_capacity(STDERR_CAP)),
            patience: owner.inner.patience.clone(),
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
        // A descendant can keep stdout open after Claude exits. Watch the process
        // independently so its exit closes the group and the reader can drain to EOF.
        let reap = tokio::spawn(async move {
            tokio::select! {
                _ = stop_child.changed() => {}
                _ = child.wait() => {}
            }
            drop(group);
            let _ = child.start_kill();
            let _ = child.wait().await;
        });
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
                let Ok(mut msg) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                let Some(owner) = weak.upgrade() else {
                    break false;
                };
                for pointer in ["/params/threadId", "/result/reviewThreadId"] {
                    if let Some(value) = msg.pointer_mut(pointer)
                        && let Some(native) = value.as_str()
                        && let Some((public, _)) = lock(&p.codex_aliases).iter().find(|(_, n)| n.as_str() == native)
                    {
                        *value = json!(public);
                    }
                }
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
            drop(lock(&p.claude_api_token).take());
            write_task.abort();
            let _ = reap.await;
            drain.abort();
            done.send_replace(true);
            if let Some(owner) = weak.upgrade() {
                lock(&owner.children).remove(&p.generation);
            }
        });
        if !bound {
            drop(lock(&pipe.claude_api_token).take());
            pipe.stop.send_replace(true);
            return Err("thread_not_found".into());
        }
        Ok(pipe)
    }
    async fn send(&self, msg: Value) -> Result<()> {
        timeout(self.patience(), self.write_frame(msg)).await.map_err(|_| {
            self.stop.send_replace(true);
            "write_timeout"
        })?
    }
    // Enqueue under a synchronous state lock so a racing prompt reply or Stop
    // cannot get ahead of this frame on the wire.
    fn enqueue(&self, msg: Value) -> Result<oneshot::Receiver<Result<()>>> {
        let (tx, rx) = oneshot::channel();
        self.writer.try_send((msg, tx)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "write_queue_full",
            mpsc::error::TrySendError::Closed(_) => "transport_closed",
        })?;
        Ok(rx)
    }
    async fn written(&self, rx: oneshot::Receiver<Result<()>>) -> Result<()> {
        timeout(self.patience(), rx).await.map_err(|_| {
            self.stop.send_replace(true);
            "write_timeout"
        })?.map_err(|_| "transport_closed")?
    }
    async fn write_frame(&self, msg: Value) -> Result<()> {
        if !self.alive() {
            return Err("transport_closed".into());
        }
        let (tx, rx) = oneshot::channel();
        self.writer.send((msg, tx)).await.map_err(|_| "transport_closed")?;
        rx.await.map_err(|_| "transport_closed")?
    }
    async fn rpc(&self, key: String, msg: Value) -> Result<Value> {
        self.rpc_within(key, msg, self.patience()).await
    }
    /// A request the model itself answers may take longer than the usual patience.
    async fn rpc_within(&self, key: String, mut msg: Value, patience: Duration) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        let starting_thread = (msg["method"] == "turn/start")
            .then(|| string(&msg["params"], "threadId"))
            .flatten();
        if let Some(value) = msg.pointer_mut("/params/threadId")
            && let Some(native) = value.as_str().and_then(|id| lock(&self.codex_aliases).get(id).cloned())
        {
            *value = json!(native);
        }
        lock(&self.pending).insert(
            key.clone(),
            Reply {
                sender: tx,
                starting_thread,
            },
        );
        let result = timeout(patience, async {
            self.write_frame(msg).await?;
            rx.await.map_err(|_| "transport_closed")?
        })
        .await
        .unwrap_or_else(|_| Err("rpc_timeout".into()));
        // A slow reply fails this call only. Other threads may share the pipe, and a
        // handshake caller closes the pipe itself. The writer reports actual disconnects.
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
    Command(Box<ThreadCommandResponse>),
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
    native_history: api_agent::NativeThreadHistory,
    native_cancel: Option<watch::Sender<bool>>,
    ready: bool,
    closing: bool,
    state: OrderedThreadState,
    history: VecDeque<HarnessEvent>,
    events: broadcast::Sender<HarnessEvent>,
    remote_events: OnceLock<broadcast::Sender<HarnessEvent>>,
    commands: Commands,
    jobs: mpsc::Sender<Job>,
    generation: String,
    last_started: Option<String>,
    codex_applied: Option<CodexSettings>,
    agy_stream: antigravity::StreamTurn,
    last_activity: Instant,
    /// Context from an earlier conversation that the first turn carries to the CLI.
    preamble: Option<String>,
    /// A preamble that went out. The CLI echoes it inside the user's message.
    sent_preamble: Option<String>,
    /// The running turn and when it started.
    turn_clock: Option<(String, Instant)>,
    alerted_turns: HashSet<String>,
}

fn mask_account_label(thread: &mut HarnessThreadSummary) {
    if let Some(route) = &mut thread.api_credit_route {
        route.account_label = mobile_alerts::public_text(&route.account_label);
    }
}

fn mask_event_account_label(event: &mut HarnessEvent) {
    if let Payload::ThreadUpdated { thread } = &mut event.payload {
        mask_account_label(thread);
    }
}
/// What `create` needs to open a thread.
struct NewThread {
    cwd: Option<String>,
    resume: Option<String>,
    /// The folder the resumed chat ran in is gone, and `cwd` stands in for it.
    moved: bool,
    continue_from: Option<ContinueFrom>,
    settings: ProviderSettings,
    prompt: Option<String>,
}
struct PendingApproval {
    api_turn: Option<String>,
    generation: String,
    thread: String,
    native: Value,
    revision: u64,
    deadline: Instant,
    permissions: Option<Value>,
    claude_questions: Option<Vec<UserInputQuestion>>,
    cancelled: Arc<AtomicBool>,
    options: Vec<ApprovalOption>,
    /// A user steer must deny the tool without interrupting the underlying turn.
    denial: Value,
    tx: oneshot::Sender<Option<ApprovalResolution>>,
}
#[derive(Default)]
struct ApprovalRegistry {
    pending: Mutex<HashMap<String, PendingApproval>>,
}

#[derive(Debug, Clone)]
pub struct ClaudeApiLaunchEnv {
    pub account_id: String,
    pub api_key_or_token: String,
    pub base_url: Option<String>,
    /// When true, `nocap`'s local proxy records spend directly so the harness avoids double counting.
    pub tracked_by_proxy: bool,
}

pub type ClaudeApiKeyResolver = Arc<
    dyn Fn(
            String,
            String,
        )
            -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = std::result::Result<ClaudeApiLaunchEnv, String>,
                        > + Send,
                >,
            >
        + Send
        + Sync,
>;
pub type ClaudeApiSpendHook = Arc<dyn Fn(String, String, u64, u64, f64) + Send + Sync>;
pub type ClaudeApiRevokeHook = Arc<dyn Fn(String) + Send + Sync>;

struct Inner {
    mobile_alerts: Arc<mobile_alerts::MobileAlertBus>,
    workspace_home: Option<PathBuf>,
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
    patience: Arc<AtomicU64>,
    native_api_runner: RwLock<Option<NativeApiRunner>>,
    // Serialize native read/replace transactions on files shared between threads.
    native_file_edits: Mutex<()>,
    claude_api_key_resolver: Mutex<Option<ClaudeApiKeyResolver>>,
    claude_api_spend_hook: Mutex<Option<ClaudeApiSpendHook>>,
    claude_api_revoke_hook: Mutex<Option<ClaudeApiRevokeHook>>,
    claude_token_revoke: Mutex<Option<ClaudeApiRevokeHook>>,
    /// Per-thread `(resolved_account_id, last_cumulative_cost_usd)` for non-proxy direct API mode.
    claude_api_accounts: Mutex<HashMap<String, (String, f64)>>,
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
            mobile_alerts: Arc::default(),
            workspace_home: dirs::home_dir(),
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
            patience: Arc::new(AtomicU64::new(RPC_TIMEOUT.as_millis() as u64)),
            native_api_runner: RwLock::default(),
            native_file_edits: Mutex::default(),
            claude_api_key_resolver: Mutex::default(),
            claude_api_spend_hook: Mutex::default(),
            claude_api_revoke_hook: Mutex::default(),
            claude_token_revoke: Mutex::default(),
            claude_api_accounts: Mutex::default(),
        }))
    }

    #[allow(dead_code)] // Installed by the embedding binary.
    pub fn set_native_api_runner(&self, runner: NativeApiRunner) {
        *self.inner.native_api_runner.write().unwrap_or_else(|e| e.into_inner()) = Some(runner);
    }

    #[allow(dead_code)]
    pub fn set_claude_api_hooks(
        &self,
        resolver: ClaudeApiKeyResolver,
        spend_hook: ClaudeApiSpendHook,
        revoke_hook: ClaudeApiRevokeHook,
    ) {
        *lock(&self.inner.claude_api_key_resolver) = Some(resolver);
        *lock(&self.inner.claude_api_spend_hook) = Some(spend_hook);
        *lock(&self.inner.claude_api_revoke_hook) = Some(revoke_hook);
    }

    #[allow(dead_code)] // Installed by the embedding binary.
    pub fn set_claude_token_revoke_hook(&self, hook: Arc<dyn Fn(String) + Send + Sync>) {
        *lock(&self.inner.claude_token_revoke) = Some(hook);
    }

    #[allow(dead_code)] // Called by the embedding proxy when it selects an account.
    pub fn record_claude_api_route(
        &self,
        thread_id: &str,
        account_id: String,
        account_label: String,
        failovers: usize,
    ) {
        self.modify_summary(thread_id, |thread| {
            thread.api_credit_route = Some(ApiCreditRouteInfo {
                turn_id: thread.active_turn_id.clone().unwrap_or_default(),
                account_id,
                account_label,
                failovers,
            });
        });
    }

    pub(super) async fn resolve_claude_api_key(
        &self,
        thread_id: &str,
        selector: &str,
    ) -> Result<ClaudeApiLaunchEnv> {
        let resolver = lock(&self.inner.claude_api_key_resolver).clone();
        let Some(resolver) = resolver else {
            return Err("claude_api_key_resolver_unconfigured".into());
        };
        resolver(thread_id.to_owned(), selector.to_owned())
            .await
            .map_err(Into::into)
    }

    pub(super) fn revoke_claude_api_session(&self, thread_id: &str) {
        lock(&self.inner.claude_api_accounts).remove(thread_id);
        let hook = lock(&self.inner.claude_api_revoke_hook).clone();
        if let Some(hook) = hook {
            hook(thread_id.to_owned());
        }
    }

    /// Always resets cumulative cost baseline to 0.0 on fresh CLI process launch.
    pub(super) fn reset_thread_claude_api_account(
        &self,
        thread_id: &str,
        account_id: Option<String>,
    ) {
        let mut map = lock(&self.inner.claude_api_accounts);
        match account_id {
            Some(aid) => {
                map.insert(thread_id.to_owned(), (aid, 0.0));
            }
            None => {
                map.remove(thread_id);
            }
        }
    }

    pub(super) fn record_claude_api_turn_spend(
        &self,
        thread_id: &str,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cumulative_cost_usd: Option<f64>,
    ) {
        let hook = lock(&self.inner.claude_api_spend_hook).clone();
        let Some(hook) = hook else {
            return;
        };
        let delta = {
            let mut map = lock(&self.inner.claude_api_accounts);
            let Some((acct_id, prev_total)) = map.get_mut(thread_id) else {
                return;
            };
            let d = match cumulative_cost_usd {
                Some(total) if total >= *prev_total => {
                    let diff = total - *prev_total;
                    *prev_total = total;
                    diff
                }
                Some(total) if total > 0.0 => {
                    *prev_total = total;
                    total
                }
                _ => 0.0,
            };
            (acct_id.clone(), d)
        };
        // If cumulative_cost_usd was reported and delta == 0.0, do not fall back to token estimation (avoids double count).
        if delta.1 > 0.0 || (cumulative_cost_usd.is_none() && (input_tokens > 0 || output_tokens > 0))
        {
            hook(
                delta.0,
                model.to_owned(),
                input_tokens,
                output_tokens,
                delta.1,
            );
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

    pub fn live_commands(&self, provider: Provider) -> Vec<String> {
        if provider == Provider::Claude { self.inner.claude.live_commands() } else { Vec::new() }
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
        if self.is_remote() && current.api_credit_account_id().is_some() {
            return Err("api_credit_mode_desktop_only".into());
        }
        if self.lacks_approvals() && unattended(current) {
            return Err("approval_scope_required".into());
        }
        Ok(())
    }

    /// A device without the approvals scope must not arrange for nobody to be asked:
    /// neither by requesting unattended settings, nor by loosening a thread's own.
    /// Additionally, ANY remote device (regardless of scope) is blocked from enabling or
    /// editing a thread that will still use desktop API credits after the update.
    fn authorize_settings(
        &self,
        current: Option<&ProviderSettings>,
        requested: &ProviderSettings,
    ) -> Result<()> {
        if self.is_remote() && requested.api_credit_account_id().is_some() {
            return Err("api_credit_mode_desktop_only".into());
        }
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
        let threads = self.threads();
        if let Some(thread) = threads.get(native) {
            return thread.state.snapshot.thread.provider == provider && self.visible(thread);
        }
        let native = if provider == Provider::Codex { codex_thread_id(native) } else { native };
        !threads.values().any(|t| {
            t.state.snapshot.thread.provider == provider
                && t.state.snapshot.thread.native_resume_id.as_deref() == Some(native)
                && !self.visible(t)
        })
    }

    pub fn mobile_alerts(&self) -> &Arc<mobile_alerts::MobileAlertBus> {
        &self.inner.mobile_alerts
    }

    pub fn alert_visible(&self, alert: &MobileAlert) -> bool {
        match &alert.target {
            MobileAlertTarget::Thread {
                thread_id,
                thread_epoch,
                ..
            } => self.threads().get(thread_id).is_some_and(|r| {
                r.ready
                    && !r.closing
                    && r.state.snapshot.thread.remote_shared
                    && thread_epoch
                        .as_ref()
                        .is_none_or(|e| *e == r.state.snapshot.epoch)
            }),
            MobileAlertTarget::Inbox | MobileAlertTarget::Quotas => true,
        }
    }

    pub fn has_native_session(
        &self,
        provider: Provider,
        session_id: &str,
        resume: Option<&str>,
    ) -> bool {
        let native = resume.unwrap_or(session_id);
        let native = if provider == Provider::Codex {
            codex_thread_id(native)
        } else {
            native
        };
        self.threads().values().any(|r| {
            let thread = &r.state.snapshot.thread;
            thread.provider == provider
                && (thread.thread_id == session_id
                    || thread.native_resume_id.as_deref() == Some(native))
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
            self.inner.claude.probe(self.inner.workspace_home.clone()),
            self.inner.antigravity.probe(self.inner.workspace_home.clone())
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
            .map(|t| self.project_summary(t.state.snapshot.thread.clone()))
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }
    pub fn get_snapshot(&self, id: &str) -> Option<ThreadSnapshot> {
        self.threads()
            .get(id)
            .filter(|t| self.visible(t))
            .map(|t| {
                let mut snapshot = t.state.snapshot.clone();
                if self.is_remote() {
                    mask_account_label(&mut snapshot.thread);
                }
                snapshot
            })
    }
    fn project_summary(&self, mut thread: HarnessThreadSummary) -> HarnessThreadSummary {
        if self.is_remote() {
            mask_account_label(&mut thread);
        }
        thread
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
        let Some(r) = threads.get_mut(id).filter(|_| native.is_some()) else {
            return true;
        };
        let known = &mut r.state.snapshot.thread.native_resume_id;
        let changed = *known != native;
        *known = native;
        drop(threads);
        if changed {
            // Clients read the native ID from the thread itself, so tell them it is known.
            self.modify_summary(id, |_| {});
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
            .map(|r| {
                if self.is_remote() {
                    r.remote_events.get_or_init(|| broadcast::channel(HISTORY).0).subscribe()
                } else {
                    r.events.subscribe()
                }
            })
    }
    pub fn replay_since(&self, id: &str, epoch: Option<&str>, after_seq: u64) -> ReplayResult {
        let threads = self.threads();
        let Some(r) = threads.get(id).filter(|r| self.visible(r)) else {
            return ReplayResult::NotFound;
        };
        let earliest = r.history.front().map_or(1, |e| e.seq);
        if epoch.is_some_and(|ep| ep != r.state.snapshot.epoch)
            || after_seq.saturating_add(1) < earliest
            || after_seq > r.state.last_seq()
        {
            return ReplayResult::HistoryExpired {
                epoch: r.state.snapshot.epoch.clone(),
                earliest_seq: earliest,
            };
        }
        ReplayResult::Events(
            r.history
                .iter()
                .filter(|e| e.seq > after_seq)
                .cloned()
                .map(|mut event| {
                    if self.is_remote() {
                        mask_event_account_label(&mut event);
                    }
                    event
                })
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
        let mut finished = None;
        let (tx, remote_tx, event) = {
            let mut threads = self.threads_mut();
            let Some(r) = threads.get_mut(id) else { return };
            let Some(mut payload) = make(r) else { return };
            let item_id = match &payload {
                Payload::ItemUpserted { item } => Some(&item.id),
                Payload::TextDelta { item_id, .. }
                | Payload::CommandOutputDelta { item_id, .. }
                | Payload::ReasoningDelta { item_id, .. } => Some(item_id),
                _ => None,
            }
            .cloned();
            if let Payload::ItemUpserted { item } = &mut payload
                && item.role == ChatRole::User
                && let Some(rest) = r
                    .sent_preamble
                    .as_deref()
                    .and_then(|sent| item.text.strip_prefix(sent))
            {
                item.text = rest.to_owned();
            }
            match &payload {
                Payload::TurnStarted { turn_id, .. } => {
                    if r.last_started.as_ref() == Some(turn_id) {
                        return;
                    }
                    r.agy_stream = Default::default();
                    r.last_started = Some(turn_id.clone());
                    r.turn_clock = Some((turn_id.clone(), Instant::now()));
                }
                Payload::TurnCompleted {
                    turn_id, status, ..
                } => {
                    let thread = &r.state.snapshot.thread;
                    if let Some((_, started)) =
                        r.turn_clock.take_if(|(running, _)| running == turn_id)
                        && status == "completed"
                        && started.elapsed() >= LONG_TURN
                    {
                        finished = Some((thread.provider, thread.title.clone()));
                    }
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
                epoch: r.state.snapshot.epoch.clone(),
                seq: r.state.last_seq() + 1,
                thread_id: id.into(),
                provider: r.state.snapshot.thread.provider,
                turn_id: turn.map(str::to_owned),
                item_id,
                timestamp: now(),
                payload,
            };
            if !r.closing {
                self.mobile_alerts().publish_thread_event(
                    &r.state.snapshot.thread,
                    &mut r.alerted_turns,
                    &event.payload,
                );
            }
            r.state.apply_event(event.clone());
            r.last_activity = Instant::now();
            if r.history.len() == HISTORY {
                r.history.pop_front();
            }
            r.history.push_back(event.clone());
            (r.events.clone(), r.remote_events.get().cloned(), event)
        };
        if let Some(remote_tx) = remote_tx.filter(|tx| tx.receiver_count() > 0) {
            let mut remote_event = event.clone();
            mask_event_account_label(&mut remote_event);
            let _ = remote_tx.send(remote_event);
        }
        let _ = tx.send(event);
        drop(_order);
        if let Some((provider, title)) = finished {
            host::notify(
                &completion_title(provider),
                &clip(&title, 120),
                &format!("open_thread:{id}"),
            );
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
    fn insert(&self, thread: HarnessThreadSummary, generation: String) -> Result<()> {
        let mut threads = self.threads_mut();
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("shutdown".into());
        }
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
                native_history: Default::default(),
                native_cancel: None,
                ready: false,
                closing: false,
                state: OrderedThreadState::from_snapshot(ThreadSnapshot {
                    epoch: thread.epoch.clone(),
                    thread,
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
                remote_events: OnceLock::new(),
                commands: Commands::default(),
                jobs,
                generation,
                last_started: None,
                codex_applied,
                agy_stream: Default::default(),
                last_activity: Instant::now(),
                preamble: None,
                sent_preamble: None,
                turn_clock: None,
                alerted_turns: HashSet::new(),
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
                let epoch = r.state.snapshot.epoch.clone();
                let queued = r.jobs.try_send(Box::pin(async move {
                    let result = match manager.summary(&id) {
                        Ok(thread) if thread.epoch == epoch => job.await,
                        Ok(_) => Err("thread_not_found".into()),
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
        self.create_thread_ext(
            provider,
            cwd,
            resume_id,
            None,
            settings,
            initial_prompt,
            command_id,
        )
        .await
    }
    /// `continue_from` starts a new native conversation that is told about an earlier
    /// one. It replaces `resume_id`: a chat is either reopened or carried on elsewhere.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_thread_ext(
        &self,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        continue_from: Option<ContinueFrom>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        self.create_thread_with_worktree(
            provider,
            cwd,
            resume_id,
            continue_from,
            settings,
            initial_prompt,
            false,
            command_id,
        )
        .await
    }
    /// `create_worktree` runs a new chat in a Git worktree of its own, made from the
    /// commit `cwd` is on, so it cannot disturb the user's checkout or a parallel chat.
    /// A resumed chat stays in the folder it was started in.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_thread_with_worktree(
        &self,
        provider: Provider,
        cwd: Option<String>,
        resume_id: Option<String>,
        continue_from: Option<ContinueFrom>,
        settings: Option<ProviderSettings>,
        initial_prompt: Option<String>,
        create_worktree: bool,
        command_id: &str,
    ) -> Result<HarnessThreadSummary> {
        self.require_write()?;
        let mut settings = settings.unwrap_or_else(|| ProviderSettings::default_for(provider));
        self.pin_remote_defaults(&mut settings);
        if settings.provider() != provider {
            return Err("settings_provider_mismatch".into());
        }
        if api_agent::enabled(&settings) && resume_id.is_some() {
            self.authorize_settings(None, &settings)?;
            return Err("native_resume_unsupported_in_api_mode".into());
        }
        let resume_id = resume_id.filter(|_| continue_from.is_none());
        // The ID becomes a CLI argument. It must never parse as a flag.
        let ids = [
            resume_id.as_deref(),
            continue_from.as_ref().map(|from| from.session_id.as_str()),
        ];
        if ids.into_iter().flatten().any(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&settings)?;
        self.authorize_settings(None, &settings)?;
        let past = resume_id.is_some() || continue_from.is_some();
        let native = resume_id.as_deref().map(|id| {
            if provider == Provider::Codex { codex_thread_id(id) } else { id }
        });
        if let Some(native) = native
            && !self.may_resume(provider, native)
        {
            return Err("thread_not_found".into());
        }
        if let Some(from) = &continue_from
            && !self.may_resume(from.provider, &from.session_id)
        {
            return Err("thread_not_found".into());
        }
        // For a resume with no explicit folder, resolve the archive once after reservation.
        let cwd = if api_agent::enabled(&settings) {
            let root = api_agent::workspace(cwd.as_deref())?;
            Some(root.into_os_string().into_string().map_err(|_| "workspace_required")?)
        } else {
            cwd.filter(|dir| !dir.trim().is_empty())
        };
        let (cwd, moved) = if cwd.is_none() && native.is_some() {
            (None, false)
        } else {
            locate_cwd(cwd, self.is_remote(), past, self.inner.workspace_home.as_deref())?
        };
        let isolate = create_worktree && resume_id.is_none();
        let scope = self.remote_scope.map(|s| (s.write, s.approvals));
        let args = json!([
            scope,
            provider,
            cwd,
            native,
            continue_from,
            settings,
            initial_prompt,
            isolate
        ])
        .to_string();
        let (rx, tx) = lock(&self.inner.global_commands).reserve(command_id, args)?;
        if let Some(tx) = tx {
            let m = self.clone();
            let mut new = NewThread {
                cwd,
                resume: resume_id,
                moved,
                continue_from,
                settings,
                prompt: initial_prompt,
            };
            // Past the reservation, so a retried command never makes a second worktree.
            tokio::spawn(async move {
                let mut made = None;
                let res = async {
                    if isolate {
                        let (path, root) = isolated_cwd(new.cwd.take(), new.prompt.clone()).await?;
                        made = Some(root);
                        new.cwd = if m.is_remote() {
                            locate_cwd(Some(path), true, false, m.inner.workspace_home.as_deref())?.0
                        } else {
                            Some(path)
                        };
                    }
                    m.create(new).await
                }.await;
                // A chat that never started leaves no worktree behind.
                if let (Err(_), Some(path)) = (&res, made) {
                    let _ = tokio::task::spawn_blocking(move || worktree::remove_worktree(&path))
                        .await;
                }
                tx.send_replace(Some(res.map(Box::new).map(Receipt::Created)));
            });
        }
        match receipt(rx).await? {
            Receipt::Created(t) => {
                if self.summary(&t.thread_id)?.epoch != t.epoch {
                    return Err("thread_not_found".into());
                }
                Ok(self.project_summary(*t))
            }
            _ => Err("command_id_conflict".into()),
        }
    }
    /// A native session read back from the app's archive. A slow disk is not an error.
    async fn archived(provider: Provider, id: &str) -> Option<host::PriorSession> {
        let id = id.to_owned();
        let read = tokio::task::spawn_blocking(move || host::session(provider, &id));
        timeout(ARCHIVE_TIMEOUT, read).await.ok()?.ok()?
    }
    async fn continuation_source(&self, from: &ContinueFrom) -> Result<host::PriorSession> {
        if let Some(runtime) = self.threads().get(&from.session_id) {
            let snapshot = &runtime.state.snapshot;
            if !self.visible(runtime) || snapshot.thread.provider != from.provider {
                return Err("thread_not_found".into());
            }
            return Ok(prior_from_snapshot(snapshot));
        }
        let prior = Self::archived(from.provider, &from.session_id).await;
        if !self.may_resume(from.provider, &from.session_id) {
            return Err("thread_not_found".into());
        }
        prior.ok_or_else(|| "session_unavailable".into())
    }
    /// Show what was said before this thread existed. `--resume` replays nothing.
    fn seed_history(&self, id: &str, prior: &host::PriorSession) {
        if let Some(runtime) = self.threads_mut().get_mut(id)
            && api_agent::enabled(&runtime.state.snapshot.thread.settings)
        {
            runtime.native_history.seed(runtime.state.snapshot.thread.provider,
                prior.messages.iter().map(|(user, text)| (*user, text.as_str())));
        }
        let said = prior.messages.iter().filter(|(_, text)| !text.trim().is_empty());
        for (n, (user, text)) in said.enumerate() {
            let mut i = item(format!("hist:{n}"), None, ChatItemKind::Message, Value::Null);
            if *user {
                i.role = ChatRole::User;
            }
            i.text = text.clone();
            i.status = Some("completed".into());
            self.publish_event(id, None, Payload::ItemUpserted { item: i });
        }
    }
    async fn create(&self, new: NewThread) -> Result<HarnessThreadSummary> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err("shutdown".into());
        }
        let NewThread {
            mut cwd,
            resume,
            mut moved,
            continue_from,
            mut settings,
            prompt,
        } = new;
        let mut prompt = prompt.filter(|p| !p.trim().is_empty());
        let provider = settings.provider();
        let recover_cwd = cwd.is_none() && resume.is_some();
        let mut reopened = None;
        if let Some(archive_id) = resume.as_deref().filter(|_| recover_cwd) {
            // A Codex rollout filename is the archive key. Only the RPC takes its UUID.
            reopened = Self::archived(provider, archive_id).await;
            (cwd, moved) = locate_cwd(
                reopened.as_ref().and_then(|p| p.cwd.clone()),
                self.is_remote(), true, self.inner.workspace_home.as_deref(),
            )?;
            if !self.may_resume(provider, archive_id) {
                return Err("thread_not_found".into());
            }
        }
        let mut prior = None;
        let mut preamble = None;
        if let Some(from) = &continue_from {
            let earlier = self.continuation_source(from).await?;
            preamble = Some(continuation_preamble(from.provider, &earlier));
            prompt.get_or_insert_with(|| CONTINUE_PROMPT.into());
            prior = Some(earlier);
        }
        let mut id = uid();
        let native_api = api_agent::enabled(&settings);
        let mut generation = uid();
        let mut native = resume.clone();
        let mut model = settings.model().map(str::to_owned);
        let mut history = Value::Null;
        let codex_guard = if provider == Provider::Codex && !native_api {
            Some(self.inner.codex.lifecycle.read().await)
        } else {
            None
        };
        let create_guard = if provider == Provider::Codex && !native_api {
            Some(self.inner.codex_create.lock().await)
        } else {
            None
        };
        if !native_api && let ProviderSettings::Codex(s) = &mut settings {
            let resume = resume.as_deref().map(codex_thread_id);
            if resume.is_some_and(|id| self.threads().contains_key(id)) {
                return Err("thread_already_open".into());
            }
            let p = self.inner.codex.connection(self).await?;
            let result = codex::open(&p, cwd.as_deref(), resume, s).await?;
            if resume.is_none() {
                codex::hydrate_started(&result, s);
            }
            id = string(&result["thread"], "id").ok_or("missing thread.id")?;
            history = result["thread"]["turns"].clone();
            model = string(&result, "model").or(model);
            native = Some(id.clone());
            generation = p.generation.clone();
        }
        // The title of the conversation, never the context that is sent along with it.
        let titled = |prior: Option<&host::PriorSession>| {
            prior
                .map(|p| clip(&p.title, 80))
                .filter(|title| !title.is_empty())
        };
        let thread = HarnessThreadSummary {
            thread_id: id.clone(),
            native_resume_id: native,
            provider,
            title: titled(prior.as_ref())
                .or_else(|| prompt.as_deref().map(|s| s.chars().take(80).collect()))
                .unwrap_or_else(|| provider.display_name().into()),
            cwd: cwd.clone(),
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: settings.clone(),
            pending_approval_count: 0,
            epoch: uid(),
            last_seq: 0,
            last_completed_seq: None,
            updated_at: now(),
            model,
            last_error: None,
            remote_shared: true,
            api_credit_route: None,
        };
        let epoch = thread.epoch.clone();
        self.insert(thread.clone(), generation)?;
        drop(create_guard);
        self.publish_event(&id, None, Payload::ThreadUpdated { thread });
        let cwd = cwd.as_deref();
        let launched = match &settings {
            _ if native_api => Ok(()),
            ProviderSettings::Codex(_) => {
                codex::restore(self, &id, &history);
                Ok(())
            }
            _ => {
                let launch = async |resume: Option<&str>| match &settings {
                    ProviderSettings::Claude(s) => {
                        self.inner.claude.launch(self, &id, cwd, resume, s).await
                    }
                    ProviderSettings::Antigravity(s) => {
                        self.inner.antigravity.launch(self, &id, cwd, resume, s).await
                    }
                    ProviderSettings::Codex(_) => Err("unsupported_provider".into()),
                };
                let reopened = async {
                    match &resume {
                        Some(native) if !recover_cwd => Self::archived(provider, native).await,
                        _ => reopened,
                    }
                };
                let (mut launched, reopened) = tokio::join!(launch(resume.as_deref()), reopened);
                if launched.is_err() && moved && provider == Provider::Claude && reopened.is_some()
                {
                    // Claude keeps a session with the folder it ran in, so it cannot be
                    // reopened from another one. Carry it on in a new session instead.
                    self.modify_summary(&id, |t| t.native_resume_id = None);
                    launched = launch(None).await;
                    preamble = reopened
                        .as_ref()
                        .map(|earlier| continuation_preamble(provider, earlier));
                }
                if prompt.is_none()
                    && let Some(title) = titled(reopened.as_ref())
                {
                    self.modify_summary(&id, |t| t.title = title);
                }
                prior = reopened.or(prior);
                launched
            }
        };
        if let Err(e) = launched {
            let _ = Self::local(self.inner.clone()).discard(&id, &epoch).await;
            return Err(e);
        }
        if let Some(prior) = &prior {
            self.seed_history(&id, prior);
        }
        {
            let mut threads = self.threads_mut();
            let r = threads
                .get_mut(&id)
                .filter(|r| !r.closing)
                .ok_or("thread_not_found")?;
            r.preamble = preamble;
            r.ready = true;
        }
        drop(codex_guard);
        if let Some(prompt) = prompt
            && let Err(e) = self.send_turn(&id, &prompt, None, &uid()).await
        {
            // The caller gets no thread ID with this error and could never reach the thread.
            let _ = Self::local(self.inner.clone()).discard(&id, &epoch).await;
            return Err(e);
        }
        self.summary(&id)
    }

    /// Remove a thread, withdraw its approvals and stop the process only it uses.
    async fn discard(&self, id: &str, epoch: &str) -> Result<()> {
        let current = self.summary(id)?;
        if current.epoch != epoch {
            return Err("thread_not_found".into());
        }
        if api_agent::enabled(&current.settings) {
            self.stop_native_turn(id).await;
        }
        // Keep the native conversation reserved until its dedicated child has exited.
        let pipe = {
            let mut threads = self.threads_mut();
            let thread = threads.get_mut(id)
                .filter(|r| self.visible(r) && r.state.snapshot.epoch == epoch)
                .ok_or("thread_not_found")?;
            thread.closing = true;
            if let Some(pipe) = lock(&self.inner.children).get(&thread.generation) {
                lock(&pipe.codex_aliases).remove(id);
            }
            if let Some(cancel) = thread.native_cancel.take() {
                cancel.send_replace(true);
            }
            thread.native_history = Default::default();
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
        self.revoke_claude_api_session(id);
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
        Ok(())
    }

    /// Close a thread for good and release its CLI process, history and snapshot.
    /// A running turn is stopped first. A paired device needs the write scope and
    /// reaches only the threads shared with it.
    pub async fn close_thread(&self, id: &str) -> Result<()> {
        self.close_command(id, &uid()).await
    }

    async fn close_command(&self, id: &str, cmd: &str) -> Result<()> {
        self.require_write()?;
        // Close receipts must outlive the thread and its command queue.
        let rx = {
            let mut commands = lock(&self.inner.global_commands);
            let (rx, tx) = commands.reserve(cmd, json!(["close", self.is_remote(), id]).to_string())?;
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
                let m = self.clone();
                let id = id.to_owned();
                let epoch = thread.state.snapshot.epoch.clone();
                let queued = thread.jobs.try_send(Box::pin(async move {
                    let result = m.close_runtime(&id, &epoch).await;
                    tx.send_replace(Some(result.map(|()| Receipt::Done)));
                }));
                if queued.is_err() {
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
        if thread.epoch != epoch {
            return Err("thread_not_found".into());
        }
        if !api_agent::enabled(&thread.settings) && thread.provider == Provider::Codex && let Some(turn) = thread.active_turn_id {
            let pipe = self.pipe(id)?;
            codex::call(&pipe, "turn/interrupt", json!({"threadId":id,"turnId":turn})).await?;
        }
        self.discard(id, epoch).await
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
                    m.revoke_claude_api_session(&id);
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
        self.send_turn_with_attachments(id, prompt, settings, &[], cmd)
            .await
    }
    /// `attachments` are images the desktop uploaded. They reach the model with the prompt.
    pub async fn send_turn_with_attachments(
        &self,
        id: &str,
        prompt: &str,
        settings: Option<ProviderSettings>,
        attachments: &[AttachmentRef],
        cmd: &str,
    ) -> Result<TurnDispatchReceipt> {
        self.require_write()?;
        let args = json!(["send", prompt, settings, attachments]);
        let m = self.clone();
        let tid = id.to_owned();
        let prompt = prompt.to_owned();
        let attachments = attachments.to_vec();
        let result = self
            .dispatch(id, cmd, args, async move {
                let turn = m
                    .start_turn(&tid, &prompt, settings, &attachments)
                    .await?;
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
        attachments: &[AttachmentRef],
    ) -> Result<String> {
        let mut thread = self.summary(id)?;
        let next = settings.as_ref().unwrap_or(&thread.settings);
        // Allow a device to leave credit mode without authorizing a billed turn.
        self.authorize_turn(next)?;
        if next != &thread.settings && thread.settings.api_credit_account_id().is_none() {
            self.authorize_turn(&thread.settings)?;
        }
        if thread.active_turn_id.is_some() {
            return Err("turn_active".into());
        }
        if api_agent::enabled(next) {
            api_agent::workspace(thread.cwd.as_deref())?;
            let images = validate_attachments(attachments)?;
            if let Some(settings) = settings {
                self.apply_settings(id, settings).await?;
                thread = self.summary(id)?;
            }
            return self.start_native_turn(thread, prompt, &images);
        }
        // Refused before anything changes, so a bad attachment leaves the thread as it was.
        if !attachments.is_empty() {
            self.try_handle_inline_slash(id, &thread, prompt, true, false)
                .await?;
        }
        let images = validate_attachments(attachments)?;
        if !images.is_empty() && thread.provider == Provider::Antigravity {
            let acp_ready = match self.pipe(id) {
                Ok(p) => self.inner.antigravity.acp_supports_images(&p),
                Err(_) => antigravity::AntigravityManager::uses_acp(
                    self.inner.workspace_home.as_deref(),
                    self.native_id(id).as_deref(),
                ),
            };
            if !acp_ready {
                return Err("attachments_unsupported".into());
            }
        }
        let requested = settings.is_some();
        let mut next = settings.unwrap_or_else(|| thread.settings.clone());
        self.pin_remote_defaults(&mut next);
        let before = (requested || next != thread.settings)
            .then(|| (thread.settings.clone(), thread.model.clone()));
        if before.is_some() {
            self.apply_settings(id, next).await?;
            thread = self.summary(id)?;
        }
        if images.is_empty()
            && let Some(local_turn) = self
                .try_handle_inline_slash(id, &thread, prompt, false, false)
                .await?
        {
            return Ok(local_turn);
        }
        let cwd = thread.cwd.as_deref();
        // The CLI is told about the earlier conversation. The transcript shows the prompt.
        let (said, used_preamble) = self.outgoing(id, prompt);
        if let ProviderSettings::Codex(settings) = &thread.settings {
            let started = async {
                let _guard = self.inner.codex.lifecycle.read().await;
                let pipe = self.codex_pipe(id, cwd, settings).await?;
                let previous = self
                    .threads()
                    .get(id)
                    .and_then(|t| t.codex_applied.clone())
                    .unwrap_or_default();
                // Skills are named by the user, never by the context sent along.
                let skills = codex::mentioned_skills(&pipe, cwd, prompt).await;
                let input = codex::input(&said, &images, &skills);
                codex::start(self, &pipe, id, input, cwd, settings, &previous).await
            };
            return match started.await {
                Ok(turn) => {
                    if let Some(t) = self.threads_mut().get_mut(id) {
                        t.codex_applied = Some(settings.clone());
                        if used_preamble {
                            t.preamble = None;
                        }
                    }
                    Ok(turn)
                }
                Err(e) => {
                    // Codex refused the turn, so the thread still runs with what it had.
                    if let Some((settings, model)) = before
                        && !api_agent::enabled(&settings)
                    {
                        self.modify_summary(id, |t| {
                            t.settings = settings;
                            t.model = model;
                        });
                    }
                    Err(e)
                }
            };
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
                thread = self.summary(id)?;
                self.pipe(id)?
            }
        };
        self.ensure_visible(id)?;
        // Read before the turn is announced. An image that vanished starts nothing.
        enum OutgoingTurn {
            Json(Value),
            AcpBlocks(Vec<Value>),
        }
        let msg = match thread.provider {
            Provider::Claude if images.is_empty() => OutgoingTurn::Json(claude_user(&said, &[])?),
            Provider::Claude => {
                let (said, images) = (said.clone(), images.clone());
                OutgoingTurn::Json(
                    tokio::task::spawn_blocking(move || claude_user(&said, &images))
                        .await
                        .map_err(|_| "attachment_not_found")??,
                )
            }
                    Provider::Antigravity if self.inner.antigravity.acp_supports_images(&pipe) => {
                        let (said, images) = (said.clone(), images.clone());
                        OutgoingTurn::AcpBlocks(
                            tokio::task::spawn_blocking(move || acp_image_blocks(&said, &images))
                                .await
                                .map_err(|_| "attachment_not_found")??,
                        )
                    }
                    Provider::Antigravity if images.is_empty() && self.inner.antigravity.is_acp(&pipe) => {
                        OutgoingTurn::AcpBlocks(acp_image_blocks(&said, &[])?)
                    }
                    Provider::Antigravity if !images.is_empty() => {
                        return Err("attachments_unsupported".into());
                    }
            _ => OutgoingTurn::Json(json!({"event":"user","message":{"content":said}})),
        };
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
        if !images.is_empty() {
            let shown: Vec<_> = images
                .iter()
                .map(|image| json!({"path":image.path,"mime":image.mime}))
                .collect();
            user.metadata = json!({"attachments":shown});
        }
        self.publish_event(id, Some(&turn), Payload::ItemUpserted { item: user });
        let sent = match msg {
            OutgoingTurn::Json(msg) => pipe.send(msg).await,
            OutgoingTurn::AcpBlocks(blocks) => {
                self.inner.antigravity.send_acp_turn_blocks(&pipe, &turn, blocks).await
            }
        };
        if let Err(e) = sent {
            self.finish(id, &turn, "failed", Some(e.clone()));
            return Err(e);
        }
        if used_preamble && let Some(t) = self.threads_mut().get_mut(id) {
            t.preamble = None;
        }
        Ok(turn)
    }

    /// Publish a completed local slash-command exchange into the thread timeline without
    /// spawning or billing a provider CLI. Updates both Mac Web and Android clients live.
    fn publish_local_slash_turn(&self, id: &str, prompt: &str, reply: String) -> String {
        let receipt = format!("local:{}", uid());
        self.publish_local_item(id, format!("{receipt}:user"), ChatRole::User, prompt.into());
        self.publish_local_item(id, format!("{receipt}:reply"), ChatRole::Assistant, reply);
        receipt
    }

    fn publish_local_item(&self, id: &str, item_id: String, role: ChatRole, text: String) {
        let mut message = item(item_id, None, ChatItemKind::Message, Value::Null);
        message.role = role;
        message.text = text;
        message.status = Some("completed".into());
        self.publish_event(id, None, Payload::ItemUpserted { item: message });
    }

    fn format_status_markdown(&self, id: &str, thread: &HarnessThreadSummary, usage_only: bool) -> String {
        let snap = self.get_snapshot(id);
        let provider_name = match thread.provider {
            Provider::Codex => "OpenAI Codex",
            Provider::Claude => "Claude Code",
            Provider::Antigravity => "Google Antigravity",
        };
        let heading = if usage_only {
            format!("## {provider_name} Usage")
        } else {
            format!("## {provider_name} Status")
        };
        let mut lines = vec![heading, String::new()];
        if !usage_only {
            let model = thread
                .model
                .as_deref()
                .or_else(|| match &thread.settings {
                    ProviderSettings::Codex(s) => s.model.as_deref(),
                    ProviderSettings::Claude(s) => s.model.as_deref(),
                    ProviderSettings::Antigravity(s) => s.model.as_deref(),
                })
                .unwrap_or("default");
            lines.push(format!("- **Model**: `{model}`"));
            match &thread.settings {
                ProviderSettings::Codex(s) => {
                    if let Some(e) = &s.effort {
                        lines.push(format!("- **Effort**: `{e}`"));
                    }
                    if let Some(tier) = &s.service_tier {
                        lines.push(format!("- **Speed tier**: `{tier}`"));
                    }
                    if let Some(ap) = &s.approval_policy {
                        lines.push(format!("- **Approval policy**: `{ap}`"));
                    }
                    if let Some(sb) = &s.sandbox_mode {
                        lines.push(format!("- **Sandbox**: `{sb}`"));
                    }
                }
                ProviderSettings::Claude(s) => {
                    if let Some(e) = &s.effort {
                        lines.push(format!("- **Effort**: `{e}`"));
                    }
                    lines.push(format!(
                        "- **Permission mode**: `{}`",
                        s.permission_mode.as_deref().unwrap_or("default")
                    ));
                }
                ProviderSettings::Antigravity(s) => {
                    if let Some(e) = &s.effort {
                        lines.push(format!("- **Effort**: `{e}`"));
                    }
                    lines.push(format!(
                        "- **Mode**: `{}`",
                        s.mode.as_deref().unwrap_or("default")
                    ));
                }
            }
            if let Some(cwd) = &thread.cwd {
                lines.push(format!("- **Workspace**: `{cwd}`"));
            }
            let session_id = thread
                .native_resume_id
                .as_deref()
                .unwrap_or(thread.thread_id.as_str());
            lines.push(format!("- **Session ID**: `{session_id}`"));
        }
        if let Some(u) = snap.as_ref().and_then(|s| s.token_usage.as_ref()) {
            let pct = u
                .model_context_window
                .filter(|&w| w > 0)
                .map(|w| format!(" ({}% of {})", ((u.total_tokens * 100) / w).min(100), w))
                .unwrap_or_default();
            lines.push(format!(
                "- **Tokens**: total `{}` (in `{}`, out `{}`, cached `{}`){pct}",
                u.total_tokens, u.input_tokens, u.output_tokens, u.cached_input_tokens
            ));
            if let Some(cost) = u.total_cost_usd {
                lines.push(format!("- **Session cost**: `${cost:.4}`"));
            }
        } else if usage_only {
            lines.push("- No token usage recorded in this session yet.".into());
        }
        if let Some(rl) = snap.as_ref().and_then(|s| s.rate_limit.as_ref()) {
            let mut parts = Vec::new();
            if let Some(label) = &rl.window_label {
                parts.push(label.clone());
            }
            if let Some(util) = rl.utilization {
                parts.push(format!("{:.0}% used", (util * 100.0).min(100.0)));
            }
            if !rl.status.is_empty() {
                parts.push(rl.status.clone());
            }
            if !parts.is_empty() {
                lines.push(format!("- **Rate limit**: {}", parts.join(" · ")));
            }
        }
        lines.join("\n")
    }

    async fn thread_commands(&self, thread: &HarnessThreadSummary) -> Vec<SlashCommandInfo> {
        let provider = thread.provider;
        let cwd = thread.cwd.as_deref().map(PathBuf::from);
        let live = if provider == Provider::Claude {
            self.inner.claude.live_commands()
        } else {
            Vec::new()
        };
        commands::command_entries(provider, self.inner.workspace_home.clone(), cwd, live).await
    }

    async fn format_help_markdown(&self, thread: &HarnessThreadSummary) -> String {
        let entries = self.thread_commands(thread).await;
        let provider_name = match thread.provider {
            Provider::Codex => "OpenAI Codex",
            Provider::Claude => "Claude Code",
            Provider::Antigravity => "Google Antigravity",
        };
        let mut lines = vec![format!("## {provider_name} Commands"), String::new()];
        let builtins: Vec<_> = entries
            .iter()
            .filter(|e| {
                e.source == "builtin"
                    && !(thread.provider == Provider::Codex && e.name == "plan")
                    && !(e.execution.as_deref() == Some("local")
                        && !matches!(
                            e.name.as_str(),
                            "side"
                                | "btw"
                                | "diff"
                                | "fork"
                                | "branch"
                                | "clear"
                                | "new"
                                | "plan"
                                | "status"
                                | "help"
                                | "skills"
                                | "usage"
                                | "copy"
                                | "export"
                                | "worktree"
                        ))
            })
            .collect();
        let skills: Vec<_> = entries.iter().filter(|e| e.source != "builtin").collect();
        for e in builtins {
            let hint = e
                .argument_hint
                .as_deref()
                .map(|h| format!(" {h}"))
                .unwrap_or_default();
            let desc = if e.description.is_empty() {
                String::new()
            } else {
                format!(" — {}", e.description)
            };
            lines.push(format!("- `{}{}{hint}`{desc}", e.trigger, e.name));
        }
        if !skills.is_empty() {
            lines.push(String::new());
            lines.push(format!("### Skills & Workflows ({})", skills.len()));
            for e in skills.iter().take(20) {
                let desc = e
                    .description
                    .chars()
                    .take(100)
                    .collect::<String>();
                let tail = if desc.is_empty() {
                    String::new()
                } else {
                    format!(" — {desc}")
                };
                lines.push(format!("- `{}{}`{tail}", e.trigger, e.name));
            }
            if skills.len() > 20 {
                lines.push(format!("- … and {} more", skills.len() - 20));
            }
        }
        lines.join("\n")
    }

    async fn format_skills_markdown(&self, thread: &HarnessThreadSummary) -> String {
        let entries = self.thread_commands(thread).await;
        let skills: Vec<_> = entries.into_iter().filter(|e| e.source != "builtin").collect();
        if skills.is_empty() {
            return "No custom skills or workflows found in this workspace.".into();
        }
        let mut lines = vec![format!("## Available Skills ({})", skills.len()), String::new()];
        for e in skills.iter().take(30) {
            let desc = e.description.chars().take(120).collect::<String>();
            let tail = if desc.is_empty() {
                String::new()
            } else {
                format!(" — {desc}")
            };
            lines.push(format!("- `{}{}`{tail}", e.trigger, e.name));
        }
        if skills.len() > 30 {
            lines.push(format!("- … and {} more", skills.len() - 30));
        }
        lines.join("\n")
    }

    /// Intercepts slash commands that work locally in nocap or via provider RPCs,
    /// preventing headless CLI errors like Claude's `"/status isn't available in this environment."`
    /// on both Mac Web and Android Mobile.
    async fn try_handle_inline_slash(
        &self,
        id: &str,
        thread: &HarnessThreadSummary,
        prompt: &str,
        has_images: bool,
        is_steer: bool,
    ) -> Result<Option<String>> {
        let trimmed = prompt.trim();
        let Some(slash) = trimmed.strip_prefix('/') else {
            return Ok(None);
        };
        let (name, args) = slash.split_once(char::is_whitespace).unwrap_or((slash, ""));
        let cmd = name.to_ascii_lowercase();
        let provider = thread.provider;
        if commands::is_blocked_cloud_slash(provider, &cmd) {
            let reply = format!(
                "`/{cmd}` is blocked by nocap's **Local-Only Privacy Guard** so your local sessions on this Mac are never bridged to a shared provider cloud account. Use **nocap Mobile** (paired directly to this Mac) instead."
            );
            return Ok(Some(self.publish_local_slash_turn(id, trimmed, reply)));
        }
        if !commands::reserved_slash(provider, &cmd) {
            return Ok(None);
        }
        if has_images {
            return Err("slash_attachments_unsupported".into());
        }
        let rest = args.trim();
        if is_steer && provider == Provider::Codex && matches!(cmd.as_str(), "compact" | "review") {
            return Err("turn_in_progress".into());
        }
        let no_args = matches!(
            cmd.as_str(),
            "status" | "help" | "skills" | "hooks" | "usage" | "quota"
        ) || (provider == Provider::Codex
            && matches!(cmd.as_str(), "compact" | "mcp"));
        let reply = match (provider, cmd.as_str()) {
            _ if no_args && !rest.is_empty() => format!("Usage: `/{cmd}` (takes no arguments)."),
            (_, "status") => self.format_status_markdown(id, thread, false),
            (_, "help") => self.format_help_markdown(thread).await,
            (_, "usage" | "quota") => self.format_status_markdown(id, thread, true),
            (Provider::Codex, "skills") => {
                match self
                    .thread_command(id, "skills", None)
                    .await
                    .ok()
                    .and_then(|r| r.text)
                {
                    Some(text) if !text.trim().is_empty() => text,
                    _ => self.format_skills_markdown(thread).await,
                }
            }
            (_, "skills") => self.format_skills_markdown(thread).await,
            (Provider::Codex, "compact") => {
                let response = self.thread_command(id, "compact", None).await?;
                let receipt = format!("local:{}", uid());
                self.publish_local_item(
                    id,
                    format!("{receipt}:reply"),
                    ChatRole::Assistant,
                    response
                        .text
                        .unwrap_or_else(|| "Context compaction started.".into()),
                );
                return Ok(Some(receipt));
            }
            (Provider::Codex, "review") => {
                self.thread_command(id, "review", (!rest.is_empty()).then_some(rest))
                    .await?;
                let active = self
                    .summary(id)?
                    .active_turn_id
                    .unwrap_or_else(|| format!("review:{}", uid()));
                return Ok(Some(active));
            }
            (Provider::Codex, "mcp") => self
                .thread_command(id, "mcp", None)
                .await?
                .text
                .unwrap_or_else(|| "No MCP servers configured.".into()),
            (_, "model") => {
                let current = thread.model.as_deref().unwrap_or("default");
                format!(
                    "Current model: `{current}`.\n\nUse the **Model** selector below the composer to switch models."
                )
            }
            (_, "permissions" | "allowed-tools") => {
                let mode = match &thread.settings {
                    ProviderSettings::Codex(s) => s.approval_policy.as_deref(),
                    ProviderSettings::Claude(s) => s.permission_mode.as_deref(),
                    ProviderSettings::Antigravity(s) => s.mode.as_deref(),
                }
                .unwrap_or("default");
                format!(
                    "Current permission setting: `{mode}`.\n\nUse the **Permissions / Mode** selector below the composer to change it."
                )
            }
            (
                Provider::Claude,
                "hooks" | "tasks" | "bashes" | "config" | "settings" | "rewind" | "undo"
                | "checkpoint" | "resume" | "export" | "doctor" | "checkup" | "memory",
            ) => format!(
                "`/{cmd}` is an interactive terminal-only command in Claude Code. Run `claude --resume` in a terminal to use it."
            ),
            (Provider::Codex, "init" | "goal" | "recap") => {
                format!("Open the Codex terminal interface to use `/{cmd}`.")
            }
            (Provider::Codex, "fork" | "side") if rest.is_empty() => {
                return Err("use_thread_command".into());
            }
            (
                Provider::Antigravity,
                "mcp" | "plugin" | "plugins" | "codesearch" | "cs" | "search" | "context"
                | "credits" | "copy" | "hooks",
            ) => format!(
                "Open the Antigravity terminal interface to use `/{cmd}`. Use `/help` to list commands here."
            ),
            _ => return Ok(None),
        };
        Ok(Some(self.publish_local_slash_turn(id, trimmed, reply)))
    }

    /// The app-server connection a Codex thread lives on. A thread opened on a process
    /// that is gone is resumed on the current one. The caller holds the lifecycle lock.
    async fn codex_pipe(
        &self,
        id: &str,
        cwd: Option<&str>,
        settings: &CodexSettings,
    ) -> Result<Arc<Pipe>> {
        let pipe = self.inner.codex.connection(self).await?;
        if !self.belongs(id, &pipe) {
            let previous = self.generation(id)?;
            let resume = self.native_id(id);
            let restored = codex::open(&pipe, cwd, resume.as_deref(), settings).await?;
            let native = string(&restored["thread"], "id").ok_or("missing thread.id")?;
            if resume.as_ref().is_some_and(|expected| expected != &native) {
                return Err("resume_id_mismatch".into());
            }
            if !self.replace_generation(id, &previous, &pipe) {
                return Err("thread_not_found".into());
            }
            if native != id {
                lock(&pipe.codex_aliases).insert(id.into(), native.clone());
            }
            if resume.is_none() {
                self.modify_summary(id, |t| t.native_resume_id = Some(native));
            }
        }
        Ok(pipe)
    }

    /// Run a command the provider executes itself rather than reads as a prompt:
    /// `compact`, `review`, `fork`, `side`, `mcp` or `skills` on a Codex thread.
    pub async fn run_thread_command(
        &self,
        id: &str,
        command: &str,
        argument: Option<&str>,
    ) -> Result<ThreadCommandResponse> {
        self.require_write()?;
        if api_agent::enabled(&self.summary(id)?.settings) {
            return Err("unsupported_in_api_mode".into());
        }
        let command = command.trim().trim_start_matches('/').to_ascii_lowercase();
        if !codex::THREAD_COMMANDS.contains(&command.as_str()) {
            return Err("unknown_thread_command".into());
        }
        let argument = argument
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_owned);
        let m = self.clone();
        let tid = id.to_owned();
        let args = json!(["command", command, argument]);
        let cmd = uid();
        // The thread's own queue orders this against a turn that is about to start.
        let done = self.dispatch(id, &cmd, args, async move {
            let response = m.thread_command(&tid, &command, argument.as_deref()).await?;
            Ok(Receipt::Command(Box::new(response)))
        });
        match done.await? {
            Receipt::Command(mut response) => {
                response.thread = response.thread.map(|thread| self.project_summary(thread));
                Ok(*response)
            }
            _ => Err("command_id_conflict".into()),
        }
    }

    async fn thread_command(
        &self,
        id: &str,
        command: &str,
        argument: Option<&str>,
    ) -> Result<ThreadCommandResponse> {
        let thread = self.summary(id)?;
        if api_agent::enabled(&thread.settings) {
            return Err("unsupported_in_api_mode".into());
        }
        let ProviderSettings::Codex(settings) = &thread.settings else {
            return Err("thread_command_unsupported".into());
        };
        self.authorize_turn(&thread.settings)?;
        // Both run as a turn of their own, and Codex runs one turn at a time.
        if matches!(command, "compact" | "review") && thread.active_turn_id.is_some() {
            return Err("turn_in_progress".into());
        }
        let said = |kind: &str, text: String| ThreadCommandResponse {
            ok: true,
            kind: kind.into(),
            thread: None,
            text: Some(text),
        };
        let cwd = thread.cwd.as_deref();
        let _guard = self.inner.codex.lifecycle.read().await;
        let pipe = self.codex_pipe(id, cwd, settings).await?;
        match command {
            "compact" => {
                codex::call(&pipe, "thread/compact/start", json!({"threadId":id})).await?;
                Ok(said("compacted", "Context compaction started.".into()))
            }
            "review" => {
                let (target, about) = codex::review_target(argument);
                let params = json!({"threadId":id,"target":target});
                let reply = codex::call(&pipe, "review/start", params).await?;
                // An inline review is a turn of this thread, as its reply already says.
                if let Some(turn) = reply["turn"]["id"].as_str()
                    && reply["reviewThreadId"].as_str().is_none_or(|t| t == id)
                {
                    let turn_id = turn.to_owned();
                    let started = Payload::TurnStarted { turn_id, model: None };
                    self.publish_event(id, Some(turn), started);
                }
                Ok(said("review_started", format!("Review started for {about}.")))
            }
            "fork" | "side" => {
                let ephemeral = command == "side";
                let child = self.fork(&pipe, &thread, settings, ephemeral).await?;
                Ok(ThreadCommandResponse {
                    ok: true,
                    kind: if ephemeral { "side_forked" } else { "forked" }.into(),
                    thread: Some(child),
                    text: None,
                })
            }
            "mcp" => {
                let params = json!({"threadId":id});
                let servers = codex::call(&pipe, "mcpServerStatus/list", params).await?;
                Ok(said("info", codex::mcp_summary(&servers)))
            }
            "skills" => {
                let skills = codex::call(&pipe, "skills/list", codex::skills_params(cwd)).await?;
                Ok(said("info", codex::skills_summary(&skills)))
            }
            _ => Err("unknown_thread_command".into()),
        }
    }

    /// Open a copy of a Codex thread as a thread of its own. An ephemeral copy is the
    /// side conversation: Codex never writes it to disk.
    async fn fork(
        &self,
        pipe: &Arc<Pipe>,
        parent: &HarnessThreadSummary,
        settings: &CodexSettings,
        ephemeral: bool,
    ) -> Result<HarnessThreadSummary> {
        let id = &parent.thread_id;
        let params = codex::fork_params(id, ephemeral, parent.cwd.as_deref(), settings)?;
        let forked = match codex::call(pipe, "thread/fork", params).await {
            Ok(forked) => forked,
            Err(e) => {
                // Codex has nothing to copy until a thread has run a turn.
                let unstarted = self.threads().get(id).is_none_or(|r| {
                    r.last_started.is_none() && r.state.snapshot.items.is_empty()
                });
                return Err(if unstarted { "side_requires_turn".into() } else { e });
            }
        };
        let child_id = string(&forked["thread"], "id").ok_or("missing thread.id")?;
        let child = HarnessThreadSummary {
            thread_id: child_id.clone(),
            native_resume_id: Some(child_id.clone()),
            provider: Provider::Codex,
            title: parent.title.clone(),
            cwd: parent.cwd.clone(),
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: parent.settings.clone(),
            pending_approval_count: 0,
            epoch: uid(),
            last_seq: 0,
            last_completed_seq: None,
            updated_at: now(),
            model: string(&forked, "model").or_else(|| parent.model.clone()),
            last_error: None,
            remote_shared: !ephemeral && parent.remote_shared,
            api_credit_route: None,
        };
        self.insert(child.clone(), pipe.generation.clone())?;
        self.publish_event(&child_id, None, Payload::ThreadUpdated { thread: child });
        if !ephemeral {
            codex::restore_forked(self, &child_id, &forked["thread"]["turns"]);
        }
        if let Some(r) = self.threads_mut().get_mut(&child_id) {
            r.ready = true;
        }
        self.summary(&child_id)
    }

    /// Ask the model something beside the conversation. The answer comes back to the
    /// caller alone: the thread's transcript and its running turn are left as they are.
    pub async fn ask_side_question(
        &self,
        id: &str,
        question: &str,
        history: &[SideExchange],
    ) -> Result<SideQuestionResponse> {
        self.require_write()?;
        let thread = self.summary(id)?;
        self.authorize_turn(&thread.settings)?;
        if question.trim().is_empty() {
            return Err("empty_question".into());
        }
        // Only a running Claude CLI answers beside its conversation. Starting one here
        // would race the thread's queue, so the caller falls back to an ordinary turn.
        let pipe = match self.pipe(id) {
            Ok(pipe) if thread.provider == Provider::Claude => pipe,
            _ => return Err(claude::SIDE_QUESTION_UNSUPPORTED.into()),
        };
        claude::side_question(&pipe, question, history).await
    }

    /// The prompt as the CLI gets it: behind the context of the conversation this
    /// thread continues, until one turn has delivered that.
    fn outgoing(&self, id: &str, prompt: &str) -> (String, bool) {
        if prompt.trim_start().starts_with('/') {
            return (prompt.trim_start().into(), false);
        }
        if let Some(r) = self.threads_mut().get_mut(id)
            && let Some(preamble) = &r.preamble
        {
            r.sent_preamble = Some(preamble.clone());
            return (format!("{preamble}{prompt}"), true);
        }
        (prompt.into(), false)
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
    fn steer_item(turn: &str, input: &str) -> Payload {
        let mut user = item(uid(), Some(turn), ChatItemKind::Message, Value::Null);
        user.role = ChatRole::User;
        user.text = input.into();
        Payload::ItemUpserted { item: user }
    }

    fn withdraw_steer_approvals(&self, id: &str, turn: &str) -> Result<Vec<Value>> {
        let withdrawn: Vec<_> = {
            let threads = self.threads();
            let runtime = threads.get(id).ok_or("thread_not_found")?;
            if runtime.state.snapshot.thread.active_turn_id.as_deref() != Some(turn) {
                return Err("turn_mismatch".into());
            }
            let mut pending = lock(&self.inner.approvals.pending);
            pending.extract_if(|_, a| a.thread == id).map(|(key, a)| {
                a.cancelled.store(true, Ordering::Release);
                drop(a.tx);
                (key, a.denial)
            }).collect()
        };
        let mut denials = Vec::with_capacity(withdrawn.len());
        for (approval_id, denial) in withdrawn {
            self.publish_event(id, Some(turn), Payload::ApprovalResolved {
                approval_id, decision: "cancel".into(),
            });
            denials.push(denial);
        }
        Ok(denials)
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
            if api_agent::enabled(&thread.settings) {
                return Err("unsupported_in_api_mode".into());
            }
            if thread.active_turn_id.as_ref() != Some(&turn) {
                return Err("turn_mismatch".into());
            }
            m.authorize_turn(&thread.settings)?;
            if thread.provider == Provider::Codex && m.lacks_approvals() {
                // Settings edits during a turn only affect the next Codex turn.
                let threads = m.threads();
                let applied = threads.get(&tid).and_then(|t| t.codex_applied.as_ref())
                    .ok_or("approval_scope_required")?;
                if applied.approval_policy.is_none() || applied.sandbox_mode.is_none() {
                    return Err("approval_scope_required".into());
                }
                m.authorize_turn(&ProviderSettings::Codex(applied.clone()))?;
            }
            if m.try_handle_inline_slash(&tid, &thread, &input, false, true).await?.is_some() {
                return Ok(Receipt::Done);
            }
            let pipe = m.pipe(&tid)?;
            if let ProviderSettings::Antigravity(settings) = &thread.settings {
                let agy = &m.inner.antigravity;
                if agy.is_acp(&pipe) {
                    agy.steer_acp_turn(&m, &tid, &pipe, &turn, &input).await?;
                } else {
                    agy.steer_stream_turn(&m, &tid, &pipe, &turn, &input, thread.cwd.as_deref(), settings).await?;
                }
                return Ok(Receipt::Done);
            }
            for denial in m.withdraw_steer_approvals(&tid, &turn)? {
                pipe.send(denial).await?;
            }
            if thread.provider == Provider::Claude {
                // Publish before writing: even a CLI that answers immediately keeps
                // the user's message above its response.
                m.publish_event(&tid, Some(&turn), Self::steer_item(&turn, &input));
                pipe.send(claude_user(&input, &[])?).await?;
                return Ok(Receipt::Done);
            }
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
            if api_agent::enabled(&t.settings) {
                m.stop_native_turn(&tid).await;
                return Ok(Receipt::Done);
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
                Provider::Codex => {
                    let params = json!({"threadId":tid,"turnId":active});
                    codex::call(&p, "turn/interrupt", params).await.map(|_| ())
                }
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
                Provider::Antigravity => match m.inner.antigravity.cancel_acp(&p).await {
                    Some(result) => result,
                    None => {
                        p.close().await;
                        Ok(())
                    }
                },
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
        let billing_changed = t.settings.api_credit_account_id() != settings.api_credit_account_id();
        if billing_changed && t.active_turn_id.is_some() {
            return Err("turn_active".into());
        }
        if settings.provider() != t.provider {
            return Err("settings_provider_mismatch".into());
        }
        let transport_changed = api_agent::enabled(&t.settings) != api_agent::enabled(&settings);
        if transport_changed && api_agent::enabled(&settings) {
            api_agent::workspace(t.cwd.as_deref())?;
        }
        let mut resolved = None;
        match (&t.settings, &settings) {
            (ProviderSettings::Claude(old), ProviderSettings::Claude(new)) => {
                resolved = claude::live_settings(self, id, old, new).await?;
            }
            (ProviderSettings::Codex(_), ProviderSettings::Codex(s)) => {
                codex::sandbox(s)?;
            }
            (ProviderSettings::Antigravity(old), ProviderSettings::Antigravity(new))
                if old == new || transport_changed || api_agent::enabled(&settings) => {}
            (ProviderSettings::Antigravity(old), ProviderSettings::Antigravity(new)) => {
                if t.active_turn_id.is_some() {
                    return Err("turn_active".into());
                }
                if let Ok(pipe) = self.pipe(id)
                    && self.inner.antigravity.apply_acp_settings(&pipe, old, new).await.is_err()
                {
                    pipe.close().await;
                }
            }
            _ => return Err("settings_provider_mismatch".into()),
        }
        if billing_changed && (api_agent::enabled(&t.settings) || api_agent::enabled(&settings)) {
            let old = {
                let mut threads = self.threads_mut();
                let r = threads.get_mut(id).ok_or("thread_not_found")?;
                if transport_changed {
                    if api_agent::enabled(&settings) {
                        r.native_history.seed(t.provider, snapshot_messages(&r.state.snapshot));
                    } else {
                        let prior = prior_from_snapshot(&r.state.snapshot);
                        r.preamble = (!prior.messages.is_empty())
                            .then(|| continuation_preamble(t.provider, &prior));
                        r.native_history = Default::default();
                    }
                }
                r.last_started = None;
                r.codex_applied = None;
                std::mem::replace(&mut r.generation, uid())
            };
            let pipe = lock(&self.inner.children).get(&old).cloned();
            if let Some(pipe) = pipe {
                lock(&pipe.codex_aliases).remove(id);
                if t.provider == Provider::Antigravity {
                    pipe.close().await;
                }
            }
        }
        self.modify_summary(id, |t| {
            if billing_changed {
                t.api_credit_route = None;
                t.model = settings.model().map(str::to_owned);
            }
            // The CLI names the model an alias resolved to. An unset model keeps running
            // on the one the CLI reported.
            if let Some(model) = resolved.or_else(|| settings.model().map(str::to_owned)) {
                t.model = Some(model);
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
            Receipt::Created(t) => Ok(self.project_summary(*t)),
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
        let pending = {
            let threads = self.threads();
            let mut pending = lock(&self.inner.approvals.pending);
            let a = pending.get(id).ok_or(if self.is_remote() {
                "thread_not_found"
            } else {
                "approval_not_pending"
            })?;
            let thread = threads.get(&a.thread).filter(|t| self.visible(t)).ok_or("thread_not_found")?;
            if self.is_remote()
                && (a.api_turn.is_some() || thread.state.snapshot.thread.settings.api_credit_account_id().is_some())
                && !matches!(resolution.decision.as_str(), "deny" | "decline" | "cancel")
            {
                return Err("api_credit_mode_desktop_only".into());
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
            let live_transport = match &a.api_turn {
                Some(turn) => thread.state.snapshot.thread.active_turn_id.as_ref() == Some(turn)
                    && thread.native_cancel.as_ref().is_some_and(|c| !*c.borrow()),
                None => lock(&self.inner.children).get(&a.generation).is_some_and(|p| p.alive()),
            };
            if thread.generation != a.generation
                || Instant::now() >= a.deadline
                || !live_transport
            {
                return Err("approval_expired".into());
            }
            pending.remove(id).ok_or("approval_not_pending")?
        };
        let payload = Payload::ApprovalResolved {
            approval_id: id.into(), decision: resolution.decision.clone(),
        };
        self.publish(&pending.thread, pending.api_turn.as_deref(), |r| {
            (r.generation == pending.generation && pending.api_turn.as_ref().is_none_or(
                |turn| r.state.snapshot.thread.active_turn_id.as_ref() == Some(turn)
            )).then_some(payload)
        });
        pending.tx.send(Some(resolution)).map_err(|_| "approval_closed")?;
        Ok(pending.thread)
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
        self.inner.antigravity.disconnected(p);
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
        reply: impl FnOnce(Option<ApprovalResolution>) -> Value + Clone + Send + 'static,
    ) {
        self.cancel_native(p, &native, Some(&a.thread_id));
        a.revision = p.revision.fetch_add(1, Ordering::Relaxed);
        let id = a.approval_id.clone();
        let thread = a.thread_id.clone();
        let notice = (lifetime >= NOTIFY_APPROVAL_MIN).then(|| {
            let title = format!("🔐 {} 승인 필요", a.provider.display_name());
            (title, approval_summary(&a), format!("open_thread:{thread}"))
        });
        let (tx, mut rx) = oneshot::channel();
        let deadline = Instant::now() + lifetime.min(APPROVAL_TIMEOUT);
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = PendingApproval {
            api_turn: None,
            denial: reply.clone()(None),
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
        if opened && let Some((title, body, action)) = notice {
            host::notify(&title, &body, &action);
        }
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
                            Some(Ok(Some(ApprovalResolution{decision:TIMEOUT_DECISION.into(),answers:None,updated_input:None,revision:None})))
                        } else {
                            // Another task claimed the entry first. Honor its terminal decision.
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
        let threads: Vec<_> = self.threads().iter().filter(|(_, r)| api_agent::enabled(&r.state.snapshot.thread.settings))
            .map(|(id, _)| id.clone()).collect();
        let owner = Self::local(self.inner.clone());
        for id in threads {
            owner.stop_native_turn(&id).await;
            if let Some(r) = self.threads_mut().get_mut(&id) {
                r.native_history = Default::default();
            }
        }
        let pipes: Vec<_> = lock(&self.inner.children).values().cloned().collect();
        for p in &pipes {
            p.stop.send_replace(true);
        }
        for p in pipes {
            p.close().await;
        }
    }
    /// How long a provider may take to answer a request before it counts as hung.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_rpc_timeout(&self, patience: Duration) {
        let millis = patience.as_millis() as u64;
        self.inner.patience.store(millis, Ordering::Relaxed);
    }
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn stderr_bytes(&self, id: &str) -> Result<usize> {
        Ok(lock(&self.pipe(id)?.stderr).len())
    }
}
fn encoded_image(image: &Image) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = std::fs::read(&image.path).map_err(|_| "attachment_not_found")?;
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err("attachment_too_large".into());
    }
    Ok(STANDARD.encode(bytes))
}

pub(super) fn acp_image_blocks(text: &str, images: &[Image]) -> Result<Vec<Value>> {
    let mut content = Vec::with_capacity(images.len() + 1);
    for image in images {
        content.push(json!({"type":"image","data":encoded_image(image)?,"mimeType":image.mime}));
    }
    if !text.is_empty() || images.is_empty() {
        content.push(json!({"type":"text","text":text}));
    }
    Ok(content)
}

/// A user message for the Claude CLI: each image as a base64 block, then the text.
fn claude_user(text: &str, images: &[Image]) -> Result<Value> {
    let mut content = Vec::with_capacity(images.len() + 1);
    for image in images {
        content.push(json!({"type":"image","source":
            {"type":"base64","media_type":image.mime,"data":encoded_image(image)?}}));
    }
    content.push(json!({"type":"text","text":text}));
    Ok(json!({"type":"user","message":{"role":"user","content":content},"parent_tool_use_id":null}))
}
fn request(
    thread: &str,
    turn: Option<String>,
    provider: Provider,
    kind: ApprovalKind,
    title: &str,
) -> ApprovalRequest {
    let mut decisions = vec!["accept", "decline", "cancel"];
    let for_session = match provider {
        Provider::Codex => matches!(
            kind,
            ApprovalKind::CommandExecution | ApprovalKind::FileChange | ApprovalKind::Permissions
        ),
        Provider::Claude | Provider::Antigravity => false,
    };
    if for_session {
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
        suppress_always_allow_rule: false,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_keeps_forty_substantive_turns_within_budget() {
        let prior = host::PriorSession {
            title: "Project".into(),
            cwd: None,
            messages: (0..41).map(|n| (true, format!("turn {n}: {}", "abcd ".repeat(200)))).collect(),
        };
        let prompt = continuation_preamble(Provider::Codex, &prior);
        assert!(!prompt.contains("turn 0:"));
        assert!(prompt.contains("turn 1:") && prompt.contains("turn 40:"));
        assert!(prompt.len() > 40_000 && prompt.len() < 48 * 1024);
    }

    #[test]
    fn acp_prompt_orders_images_and_omits_empty_captions() {
        let path = std::env::temp_dir().join(uid());
        std::fs::write(&path, [0, 1, 255]).unwrap();
        let images = [Image { path: path.to_str().unwrap().into(), mime: "image/png" }];
        let block = json!({"type":"image","data":"AAH/","mimeType":"image/png"});
        assert_eq!(acp_image_blocks("", &images).unwrap(), [block.clone()]);
        assert_eq!(acp_image_blocks("caption", &images).unwrap(),
            [block, json!({"type":"text","text":"caption"})]);
        assert_eq!(acp_image_blocks("", &[]).unwrap(), [json!({"type":"text","text":""})]);
        std::fs::remove_file(path).unwrap();
        assert_eq!(acp_image_blocks("", &images).unwrap_err(), "attachment_not_found");
    }
}
