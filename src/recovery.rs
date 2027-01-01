//! Session recovery. The owning server may continue a turn that was running at shutdown once.
//! Reconnects, UI mounts and ordinary CLI disconnects never trigger a send. Never replay the
//! original prompt, slash commands or stale approvals. Manual recovery requires a command ID.
//! Both paths use the same per-thread gate, settings and native CLI session.

use crate::{
    harness::{HarnessManager, mobile_alerts::public_text},
    vault::redact_secrets_in_text,
};
use chat_protocol::{
    ChatRole, HarnessThreadSummary, ThreadRecoverReply, ThreadRecoverReq,
    ThreadRecoveryContext, ThreadRecoveryWorkspace,
};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex as AsyncMutex, time::timeout};

pub const SUGGESTED_RESUME_PROMPT: &str =
    "Previous turn was interrupted. Inspect current workspace/git state first, keep valid edits, and continue from where we stopped.";

pub const MAX_RECOVERY_PROMPT_CHARS: usize = 16_384;
const MAX_PROMPT_PREVIEW_CHARS: usize = 600;
const MAX_STATUS_LINES: usize = 48;
const MAX_STATUS_LINE_BYTES: usize = 256;
const MAX_STATUS_BYTES: usize = 64 * 1024;
const MAX_DIFF_STAT_BYTES: usize = 4 * 1024;
const REDACTION_LOOKAHEAD: usize = 512;
/// A busy test machine can need longer for a `git status`.
const GIT_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 2 });
const RECOVERY_RECEIPT_CAP: usize = 256;
const RECOVERY_RECEIPT_TTL: Duration = Duration::from_secs(15 * 60);

const GIT_EXCLUDE_PATHSPECS: &[&str] = &[
    "--",
    ":(top,exclude,glob,icase)**/.env*",
    ":(top,exclude,glob,icase)**/*.pem",
    ":(top,exclude,glob,icase)**/*.key",
    ":(top,exclude,glob,icase)**/*.p12",
    ":(top,exclude,glob,icase)**/*.pfx",
    ":(top,exclude,glob,icase)**/*.keystore",
    ":(top,exclude,glob,icase)**/id_rsa",
    ":(top,exclude,glob,icase)**/id_ecdsa",
    ":(top,exclude,glob,icase)**/id_ed25519",
    ":(top,exclude,glob,icase)**/.netrc",
    ":(top,exclude,glob,icase)**/.npmrc",
    ":(top,exclude,glob,icase)**/.pypirc",
    ":(top,exclude,glob,icase)**/.git-credentials",
    ":(top,exclude,glob,icase)**/store.json",
    ":(top,exclude,glob,icase)**/.codex/**",
    ":(top,exclude,glob,icase)**/.claude/**",
    ":(top,exclude,glob,icase)**/.gemini/**",
    ":(top,exclude,glob,icase)**/.ssh/**",
    ":(top,exclude,glob,icase)**/.aws/**",
    ":(top,exclude,glob,icase)**/.gnupg/**",
];

pub fn interrupted_reason_for(thread: &HarnessThreadSummary) -> Option<String> {
    if let Some(reason) = thread.interrupted_reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(reason.to_owned());
    }
    match thread.last_error.as_deref() {
        Some(reason @ ("interrupted_by_restart" | "transport_closed")) => Some(reason.to_owned()),
        _ => None,
    }
}

fn scrub_secrets(raw: &str) -> String {
    let (mut out, _) = redact_secrets_in_text(raw);
    if let Some(start) = out.find("-----BEGIN ")
        && out[start..].contains("PRIVATE KEY-----")
    {
        out.truncate(start);
        out.push_str("[REDACTED_PRIVATE_KEY]");
    }
    public_text(&out)
}

fn scrub_chars(text: &str, max_chars: usize) -> String {
    let sample_chars = max_chars.saturating_add(REDACTION_LOOKAHEAD);
    let sampled = match text.char_indices().nth(sample_chars) {
        Some((end, _)) => &text[..end],
        None => text,
    };
    let mut out = scrub_secrets(sampled);
    if let Some((end, _)) = out.char_indices().nth(max_chars) {
        let trim_at = out[..end].char_indices().next_back().map_or(0, |(idx, _)| idx);
        out.truncate(trim_at);
        out.push('…');
    }
    out
}

fn scrub_bytes(text: &str, max_bytes: usize) -> String {
    let sample_end = text.floor_char_boundary(max_bytes.saturating_add(REDACTION_LOOKAHEAD));
    let mut out = scrub_secrets(&text[..sample_end]);
    if out.len() > max_bytes {
        let ellipsis = '…'.len_utf8();
        out.truncate(out.floor_char_boundary(max_bytes.saturating_sub(ellipsis)));
        out.push('…');
    }
    out
}

fn is_sensitive_path(path: &str) -> bool {
    let cleaned = path.trim().trim_matches('"').trim();
    if cleaned.is_empty() || cleaned == "/dev/null" {
        return false;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".keystore")
    {
        return true;
    }
    for segment in lower.split(['/', '\\']) {
        if segment.starts_with(".env")
            || matches!(
                segment,
                ".codex"
                    | ".claude"
                    | ".gemini"
                    | ".ssh"
                    | ".aws"
                    | ".gnupg"
                    | "store.json"
                    | "id_rsa"
                    | "id_ecdsa"
                    | "id_ed25519"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".git-credentials"
            )
        {
            return true;
        }
    }
    false
}

fn status_line_is_sensitive(line: &str) -> bool {
    // `git status --short` lines start with a 2-char status code + space (`XY path` or `XY old -> new`).
    let path_part = line.get(3..).unwrap_or(line).trim();
    path_part.split(" -> ").any(is_sensitive_path)
}

async fn git_cmd(
    cwd: &str,
    ceiling_dir: Option<&std::path::Path>,
    args: &[&str],
    with_excludes: bool,
    limit: usize,
) -> Option<String> {
    timeout(GIT_TIMEOUT, async {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1");
        if let Some(home) = ceiling_dir {
            cmd.env("GIT_CEILING_DIRECTORIES", home);
        }
        cmd.args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.quotePath=false",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.smudge=cat",
            "-c",
            "filter.lfs.required=false",
        ])
        .args(args);
        if with_excludes {
            cmd.args(GIT_EXCLUDE_PATHSPECS);
        }
        collect_git_output(cmd, limit).await
    })
    .await
    .ok()
    .flatten()
}

fn killed_by_signal(status: &std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            tracing::warn!(signal, "git was killed by a signal; ignoring its output");
            return true;
        }
    }
    let _ = status;
    false
}

/// Runs a prepared git command, keeping at most `limit` bytes of whole lines. The child is always
/// reaped, and output from a failed or signal-killed git is discarded.
pub(crate) async fn collect_git_output(mut cmd: Command, limit: usize) -> Option<String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child.stdout.take()?.take(limit as u64).read_to_end(&mut bytes).await.ok()?;
    if bytes.len() == limit {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let keep = bytes.rsplit_once(|&b| b == b'\n').map_or(0, |(head, _)| head.len() + 1);
        bytes.truncate(keep);
    } else {
        let status = child.wait().await.ok()?;
        if killed_by_signal(&status) || !status.success() {
            return None;
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[inline]
async fn inspect_git_workspace(
    cwd: &str,
    ceiling_dir: Option<&std::path::Path>,
) -> Option<ThreadRecoveryWorkspace> {
    let status = git_cmd(
        cwd,
        ceiling_dir,
        &["status", "--short", "--untracked-files=normal", "--ignore-submodules=all"],
        true,
        MAX_STATUS_BYTES,
    )
    .await?;

    let mut dirty_files: u32 = 0;
    let mut git_status_short = Vec::new();
    for raw_line in status.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() || status_line_is_sensitive(line) {
            continue;
        }
        dirty_files = dirty_files.saturating_add(1);
        if git_status_short.len() < MAX_STATUS_LINES {
            git_status_short.push(scrub_bytes(line, MAX_STATUS_LINE_BYTES));
        }
    }

    let (branch, revision) = tokio::join!(
        git_cmd(cwd, ceiling_dir, &["symbolic-ref", "--quiet", "--short", "HEAD"], false, 512),
        git_cmd(cwd, ceiling_dir, &["rev-parse", "--short=12", "HEAD"], false, 64),
    );
    let git_branch = branch
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "HEAD")
        .map(|s| scrub_bytes(&s, 256));
    let git_revision = revision
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()));

    let diff_args: &[&str] = if git_revision.is_some() {
        &[
            "diff",
            "--stat",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--ignore-submodules=all",
            "HEAD",
        ]
    } else {
        &[
            "diff",
            "--cached",
            "--stat",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--ignore-submodules=all",
        ]
    };
    let git_diff_stat = git_cmd(
        cwd,
        ceiling_dir,
        diff_args,
        true,
        MAX_DIFF_STAT_BYTES + REDACTION_LOOKAHEAD,
    )
    .await
    .map(|s| s.trim_end().to_owned())
    .filter(|s| !s.trim().is_empty())
    .map(|s| scrub_bytes(&s, MAX_DIFF_STAT_BYTES));

    Some(ThreadRecoveryWorkspace {
        git_branch,
        git_revision,
        git_status_short,
        git_diff_stat,
        dirty_files,
    })
}

#[optimize(size)]
pub async fn build_recovery_context(
    harness: &HarnessManager,
    thread_id: &str,
) -> Result<ThreadRecoveryContext, String> {
    let snap = harness.get_snapshot(thread_id).ok_or_else(|| "thread_not_found".to_owned())?;
    let thread = &snap.thread;
    if thread.active_turn_id.is_some() {
        return Err("not_interrupted".into());
    }
    let _initial_reason = interrupted_reason_for(thread).ok_or_else(|| "not_interrupted".to_owned())?;

    let last_prompt_preview = crate::harness::message_items(&snap.items).rev()
        .find(|i| i.role == ChatRole::User && i.text.trim() != SUGGESTED_RESUME_PROMPT
            && i.text.split_whitespace().next() != Some("/rename"))
        .map(|i| scrub_chars(i.text.trim(), MAX_PROMPT_PREVIEW_CHARS));

    let last_turn_id = snap
        .items
        .iter()
        .rev()
        .find_map(|i| i.turn_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned));

    let workspace_cwd = thread.cwd.as_deref().and_then(|cwd| harness.relay_workspace(cwd));
    drop(snap);
    let workspace = match workspace_cwd {
        Some(cwd) => inspect_git_workspace(&cwd, harness.workspace_home()).await,
        None => None,
    };

    // Re-check visibility and live interrupted state after async git I/O in case the thread
    // was unshared, closed, dismissed, or resumed while git inspection was running.
    harness.ensure_visible(thread_id)?;
    let fresh = harness.get_snapshot(thread_id).ok_or_else(|| "thread_not_found".to_owned())?;
    if fresh.thread.active_turn_id.is_some() {
        return Err("not_interrupted".into());
    }
    let reason = interrupted_reason_for(&fresh.thread).ok_or_else(|| "not_interrupted".to_owned())?;
    let stale_approvals_cleared =
        fresh.pending_approvals.is_empty() && fresh.thread.pending_approval_count == 0;
    let can_resume_native = fresh.thread.native_resume_id.as_deref().is_some_and(|s| !s.trim().is_empty());
    Ok(ThreadRecoveryContext {
        thread_id: fresh.thread.thread_id,
        provider: fresh.thread.provider,
        reason,
        interrupted_at: fresh.thread.updated_at,
        last_prompt_preview,
        last_turn_id,
        native_resume_id: fresh.thread.native_resume_id,
        cwd: fresh.thread.cwd,
        workspace,
        suggested_resume_prompt: SUGGESTED_RESUME_PROMPT.to_owned(),
        stale_approvals_cleared,
        can_resume_native,
    })
}

#[derive(Clone)]
struct CachedRecoveryReceipt {
    prompt: String,
    reply: ThreadRecoverReply,
    created_at: Instant,
}

type ThreadGateKey = (usize, String);
type ReceiptKey = (usize, String, String);

fn recovery_thread_gates() -> &'static StdMutex<HashMap<ThreadGateKey, Arc<AsyncMutex<()>>>> {
    static GATES: OnceLock<StdMutex<HashMap<ThreadGateKey, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    GATES.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn recovery_receipts() -> &'static StdMutex<HashMap<ReceiptKey, CachedRecoveryReceipt>> {
    static RECEIPTS: OnceLock<StdMutex<HashMap<ReceiptKey, CachedRecoveryReceipt>>> = OnceLock::new();
    RECEIPTS.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn thread_recovery_gate(manager_id: usize, thread_id: &str) -> Arc<AsyncMutex<()>> {
    let mut guard = recovery_thread_gates().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > RECOVERY_RECEIPT_CAP {
        guard.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    Arc::clone(
        guard
            .entry((manager_id, thread_id.to_owned()))
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

/// Called only by the server after it owns its port and has configured the providers.
/// A failed launch leaves the existing recovery card available for a manual retry.
pub(crate) async fn resume_after_restart(harness: HarnessManager) {
    let Ok(candidates) = harness.take_restart_candidates().await else {
        tracing::warn!("Unable to claim interrupted sessions; leaving them for manual recovery");
        return;
    };
    let mut jobs = tokio::task::JoinSet::new();
    for (id, epoch) in candidates {
        if jobs.len() >= 4 { let _ = jobs.join_next().await; }
        let manager = harness.clone();
        jobs.spawn(async move {
            let gate = thread_recovery_gate(Arc::as_ptr(manager.mobile_alerts()) as usize, &id);
            let _serial = gate.lock().await;
            if let Err(err) = manager.resume_restart_turn(&id, epoch, SUGGESTED_RESUME_PROMPT).await
                && err != "not_interrupted" && err != "thread_not_found"
            {
                tracing::warn!("Automatic session continuation failed; manual recovery remains available");
            }
        });
    }
    while jobs.join_next().await.is_some() {}
}

#[optimize(size)]
pub async fn recover_thread(
    harness: &HarnessManager,
    thread_id: &str,
    req: &ThreadRecoverReq,
) -> Result<ThreadRecoverReply, String> {
    harness.require_write()?;
    let command_id = req.command_id.trim();
    if command_id.is_empty() {
        return Err("command_id_required".into());
    }
    if let Some(raw) = req.prompt.as_deref()
        && raw.trim().chars().count() > MAX_RECOVERY_PROMPT_CHARS
    {
        return Err("prompt_too_long".into());
    }
    let prompt = req
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(SUGGESTED_RESUME_PROMPT)
        .to_owned();

    let manager_id = Arc::as_ptr(harness.mobile_alerts()) as usize;
    let gate = thread_recovery_gate(manager_id, thread_id);
    let _serial = gate.lock().await;

    harness.ensure_visible(thread_id)?;
    let receipt_key = (manager_id, thread_id.to_owned(), command_id.to_owned());
    {
        let now = Instant::now();
        let mut guard = recovery_receipts().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| now.duration_since(v.created_at) < RECOVERY_RECEIPT_TTL);
        if let Some(existing) = guard.get(&receipt_key) {
            return if existing.prompt == prompt {
                Ok(existing.reply.clone())
            } else {
                Err("command_id_conflict".into())
            };
        }
    }

    let thread = harness.get_snapshot(thread_id).ok_or_else(|| "thread_not_found".to_owned())?.thread;
    if thread.active_turn_id.is_some() {
        return Err("turn_active".into());
    }
    if interrupted_reason_for(&thread).is_none() {
        return Err("not_interrupted".into());
    }

    let receipt = harness.send_turn(thread_id, &prompt, None, command_id).await?;
    let reply = ThreadRecoverReply {
        ok: true,
        thread_id: receipt.thread_id,
        turn_id: Some(receipt.turn_id),
        message: Some("Session recovery started.".into()),
    };
    {
        let now = Instant::now();
        let mut guard = recovery_receipts().lock().unwrap_or_else(|e| e.into_inner());
        while guard.len() >= RECOVERY_RECEIPT_CAP {
            let Some(oldest) = guard.iter().min_by_key(|(_, v)| v.created_at).map(|(k, _)| k.clone()) else {
                break;
            };
            guard.remove(&oldest);
        }
        guard.insert(
            receipt_key,
            CachedRecoveryReceipt {
                prompt,
                reply: reply.clone(),
                created_at: now,
            },
        );
    }
    Ok(reply)
}

pub fn dismiss_recovery(
    harness: &HarnessManager,
    thread_id: &str,
) -> Result<HarnessThreadSummary, String> {
    harness.dismiss_interrupted(thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{self, AuthenticatedDevice, BridgeFuture, RemoteAuthStore, RemoteBridge};
    use axum::{
        body::{Body, to_bytes},
        extract::{Path, Request},
        http::StatusCode,
        routing::{get, post},
        Router,
    };
    use chat_protocol::{
        ApprovalKind, ApprovalOption, ApprovalRequest, ApprovalResolution, ChatItem, ChatItemKind, CookOrderProjection,
        HarnessThreadSummary, Provider, ProviderCapabilities, ProviderSettings, ThreadRunStatus,
        ThreadSnapshot,
    };
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command as StdCommand, sync::Arc};
    use tokio::sync::broadcast;

    async fn dispatch<S: axum::ServiceExt<Request>>(mut svc: S, req: Request) -> S::Response
    where
        S::Error: std::fmt::Debug,
    {
        svc.call(req).await.unwrap()
    }

    const SECRET_KEY: &str = "sk-ant-syntheticabcdefghijklmnopqrstuvwxyz";
    const OPENAI_KEY: &str = "sk-synthetic0123456789abcdefghijklmnop";

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn harness_with_snapshots(&self, snaps: Vec<ThreadSnapshot>, with_fake_claude: bool) -> HarnessManager {
            let path = self.0.join("harness-threads.json");
            fs::write(&path, json!({"version": 1, "threads": snaps}).to_string()).unwrap();
            let claude_bin = self.0.join("claude");
            if with_fake_claude {
                let args_log = self.0.join("claude-args.log");
                let script = format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nwhile IFS= read -r line; do\n  case \"$line\" in\n    *initialize*)\n      echo '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"c1\",\"response\":{{\"current_permission_mode\":\"default\"}}}}}}'\n      ;;\n  esac\ndone\n",
                    args_log.display()
                );
                fs::write(&claude_bin, script).unwrap();
                fs::set_permissions(&claude_bin, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let mgr = HarnessManager::with_binaries(self.0.join("codex"), claude_bin, self.0.join("agy"))
                .with_workspace_home(self.0.clone())
                .with_persistence(path);
            mgr.set_rpc_timeout(Duration::from_secs(30));
            mgr
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn base_snapshot(id: &str, shared: bool, cwd: Option<String>) -> ThreadSnapshot {
        let thread = HarnessThreadSummary {
            thread_id: id.into(),
            native_resume_id: Some(format!("native-{id}")),
            provider: Provider::Claude,
            title: "Interrupted session".into(),
            cwd,
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: ProviderSettings::default_for(Provider::Claude),
            pending_approval_count: 0,
            epoch: "ep-1".into(),
            last_seq: 4,
            last_completed_seq: None, last_completed_turn_id: None,
            updated_at: "2026-12-19T12:00:00Z".into(),
            model: Some("claude-sonnet".into()),
            last_error: None,
            remote_shared: shared,
            api_credit_route: None,
            parent_thread_id: None,
            interrupted_reason: None,
            native_synced_at: None,
            native_synced_message_count: None,
            detached_from_native: false,
            cli_sessions: vec![], checkout_root: None,
        };
        ThreadSnapshot {
            epoch: thread.epoch.clone(),
            thread,
            items: vec![],
            pending_approvals: vec![],
            latest_diff: None,
            latest_plan: vec![],
            token_usage: None,
            rate_limit: None, account_switched: false,
            seq: 4,
        }
    }

    fn user_item(id: &str, turn_id: &str, text: &str) -> ChatItem {
        ChatItem {
            id: id.into(),
            turn_id: Some(turn_id.into()),
            role: ChatRole::User,
            kind: ChatItemKind::Message,
            text: text.into(),
            title: None,
            status: Some("completed".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: vec![],
            metadata: serde_json::Value::Null,
            timestamp: "2026-12-19T11:59:00Z".into(),
        }
    }

    fn run_git(cwd: &std::path::Path, args: &[&str]) {
        let out = StdCommand::new("/usr/bin/git")
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn detects_interrupted_threads_and_rejects_idle_or_active_threads() {
        let tmp = TempDir::new("nocap-rec-detect");

        // 1. Restart-interrupted (active turn persisted -> sanitize_restored_snapshot marks interrupted_by_restart)
        let mut restart_snap = base_snapshot("t-restart", true, None);
        restart_snap.thread.status = ThreadRunStatus::Running;
        restart_snap.thread.active_turn_id = Some("turn-old".into());
        restart_snap.items.push(user_item("u1", "turn-old", "Fix parser bug"));

        // 2. Legacy transport_closed via last_error only (no interrupted_reason field set)
        let mut legacy_snap = base_snapshot("t-legacy", true, None);
        legacy_snap.thread.last_error = Some("transport_closed".into());
        legacy_snap.items.push(user_item("u2", "turn-2", "Run tests"));

        // 3. Normal idle thread (not interrupted)
        let idle_snap = base_snapshot("t-idle", true, None);

        let mgr = tmp.harness_with_snapshots(vec![restart_snap, legacy_snap, idle_snap], false);

        let ctx1 = build_recovery_context(&mgr, "t-restart").await.unwrap();
        assert_eq!(ctx1.reason, "interrupted_by_restart");
        assert_eq!(ctx1.last_prompt_preview.as_deref(), Some("Fix parser bug"));
        assert_eq!(ctx1.last_turn_id.as_deref(), Some("turn-old"));
        assert!(ctx1.can_resume_native);
        assert!(ctx1.stale_approvals_cleared);
        assert_eq!(ctx1.suggested_resume_prompt, SUGGESTED_RESUME_PROMPT);

        let ctx2 = build_recovery_context(&mgr, "t-legacy").await.unwrap();
        assert_eq!(ctx2.reason, "transport_closed");
        assert_eq!(ctx2.last_prompt_preview.as_deref(), Some("Run tests"));

        assert_eq!(build_recovery_context(&mgr, "t-idle").await.unwrap_err(), "not_interrupted");
        assert_eq!(build_recovery_context(&mgr, "missing").await.unwrap_err(), "thread_not_found");
    }

    #[tokio::test]
    async fn scrubs_secrets_and_bounds_prompt_preview_to_600_chars() {
        let tmp = TempDir::new("nocap-rec-redact");
        let mut snap = base_snapshot("t-secret", true, None);
        snap.thread.interrupted_reason = Some("transport_closed".into());
        let long_prompt = format!(
            "Deploy with {SECRET_KEY} and email dev@example.invalid and {} and {OPENAI_KEY}",
            "a".repeat(800)
        );
        snap.items.push(user_item("u1", "t1", &long_prompt));

        let mut pem_snap = base_snapshot("t-pem", true, None);
        pem_snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        pem_snap.items.push(user_item(
            "u2",
            "t2",
            "Use key -----BEGIN RSA PRIVATE KEY-----\nMIIE...\n-----END RSA PRIVATE KEY-----",
        ));

        let mgr = tmp.harness_with_snapshots(vec![snap, pem_snap], false);

        let ctx = build_recovery_context(&mgr, "t-secret").await.unwrap();
        let preview = ctx.last_prompt_preview.unwrap();
        assert!(!preview.contains(SECRET_KEY));
        assert!(!preview.contains(OPENAI_KEY));
        assert!(!preview.contains("dev@example.invalid"));
        assert!(preview.chars().count() <= MAX_PROMPT_PREVIEW_CHARS);

        let pem_ctx = build_recovery_context(&mgr, "t-pem").await.unwrap();
        let pem_preview = pem_ctx.last_prompt_preview.unwrap();
        assert!(!pem_preview.contains("BEGIN RSA PRIVATE KEY"));
        assert!(pem_preview.contains("[REDACTED_PRIVATE_KEY]"));
    }

    #[tokio::test]
    async fn git_workspace_excludes_sensitive_files_scrubs_output_and_caps_lines_and_diff() {
        let tmp = TempDir::new("nocap-rec-git");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("tracked.rs"), "fn main() {}\n").unwrap();
        run_git(&repo, &["add", "tracked.rs"]);
        run_git(&repo, &["commit", "-m", "initial"]);

        // Modify tracked file + add sensitive files + add 60 regular untracked files
        fs::write(repo.join("tracked.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
        fs::write(repo.join(".env"), format!("API_KEY={SECRET_KEY}\n")).unwrap();
        fs::write(repo.join(".env.local"), "SECRET=1\n").unwrap();
        fs::write(repo.join("cert.pem"), "pem").unwrap();
        fs::write(repo.join("private.key"), "key").unwrap();
        fs::create_dir_all(repo.join(".codex")).unwrap();
        fs::write(repo.join(".codex/auth.json"), "{}").unwrap();
        fs::create_dir_all(repo.join(".claude")).unwrap();
        fs::write(repo.join(".claude/settings.json"), "{}").unwrap();
        fs::create_dir_all(repo.join(".gemini")).unwrap();
        fs::write(repo.join(".gemini/creds.json"), "{}").unwrap();

        for i in 0..60 {
            fs::write(repo.join(format!("file_{i:02}.txt")), "x").unwrap();
        }
        // Also test a filename embedding an API key gets scrubbed
        fs::write(repo.join(format!("note_{OPENAI_KEY}.txt")), "x").unwrap();

        let mut snap = base_snapshot("t-git", true, Some(repo.to_string_lossy().into_owned()));
        snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        let mgr = tmp.harness_with_snapshots(vec![snap], false);

        let ctx = build_recovery_context(&mgr, "t-git").await.unwrap();
        let ws = ctx.workspace.expect("git workspace");
        assert_eq!(ws.git_branch.as_deref(), Some("main"));
        assert!(ws.git_revision.as_deref().is_some_and(|r| r.len() >= 7));
        assert_eq!(ws.git_status_short.len(), MAX_STATUS_LINES);
        assert!(ws.dirty_files >= 61);
        for line in &ws.git_status_short {
            assert!(!line.contains(".env"), "leaked .env: {line}");
            assert!(!line.contains(".pem"), "leaked .pem: {line}");
            assert!(!line.contains(".key"), "leaked .key: {line}");
            assert!(!line.contains(".codex"), "leaked .codex: {line}");
            assert!(!line.contains(".claude"), "leaked .claude: {line}");
            assert!(!line.contains(".gemini"), "leaked .gemini: {line}");
            assert!(!line.contains(OPENAI_KEY), "leaked secret: {line}");
        }
        let diff_stat = ws.git_diff_stat.expect("diff stat");
        assert!(diff_stat.contains("tracked.rs"));
        assert!(diff_stat.len() <= MAX_DIFF_STAT_BYTES);
    }

    #[tokio::test]
    async fn recover_rejects_empty_command_id_not_interrupted_and_turn_active() {
        let tmp = TempDir::new("nocap-rec-reject");
        let mut interrupted = base_snapshot("t-int", true, None);
        interrupted.thread.interrupted_reason = Some("transport_closed".into());

        let idle = base_snapshot("t-idle", true, None);

        let mgr = tmp.harness_with_snapshots(vec![interrupted, idle], false);

        // Empty / whitespace command_id rejected
        for blank in ["", "   "] {
            let err = recover_thread(
                &mgr,
                "t-int",
                &ThreadRecoverReq { prompt: None, command_id: blank.into() },
            )
            .await
            .unwrap_err();
            assert_eq!(err, "command_id_required");
        }

        // Non-interrupted thread rejected
        let err = recover_thread(
            &mgr,
            "t-idle",
            &ThreadRecoverReq { prompt: None, command_id: "cmd-1".into() },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "not_interrupted");

        // Active turn rejected with turn_active
        mgr.publish_event(
            "t-idle",
            Some("turn-live"),
            chat_protocol::HarnessEventPayload::TurnStarted { turn_id: "turn-live".into(), model: None },
        );
        let err = recover_thread(
            &mgr,
            "t-idle",
            &ThreadRecoverReq { prompt: None, command_id: "cmd-2".into() },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "turn_active");
        assert_eq!(build_recovery_context(&mgr, "t-idle").await.unwrap_err(), "not_interrupted");
    }

    #[tokio::test]
    async fn dismiss_clears_interrupted_reason_and_blocks_subsequent_recovery() {
        let tmp = TempDir::new("nocap-rec-dismiss");
        let mut snap = base_snapshot("t-dis", true, None);
        snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        snap.thread.last_error = Some("interrupted_by_restart".into());

        let mgr = tmp.harness_with_snapshots(vec![snap], false);
        assert!(build_recovery_context(&mgr, "t-dis").await.is_ok());

        let updated = dismiss_recovery(&mgr, "t-dis").unwrap();
        assert_eq!(updated.interrupted_reason, None);
        assert_eq!(updated.last_error, None);

        assert_eq!(build_recovery_context(&mgr, "t-dis").await.unwrap_err(), "not_interrupted");
        assert_eq!(
            recover_thread(&mgr, "t-dis", &ThreadRecoverReq { prompt: None, command_id: "cmd-1".into() })
                .await
                .unwrap_err(),
            "not_interrupted"
        );
    }

    #[tokio::test]
    async fn restart_only_continues_unattended_running_turns_once_and_skips_rename() {
        let tmp = TempDir::new("nocap-rec-startup");
        let mut running = base_snapshot("active", true, None);
        running.thread.status = ThreadRunStatus::Running;
        running.thread.active_turn_id = Some("first".into());
        running.items.push(user_item("question", "first", "Keep working"));
        running.items.push(user_item("local:command", "first", "/rename new name"));
        running.items.push(user_item("legacy", "first", "/rename old name"));
        let mut stopped = running.clone();
        stopped.thread.thread_id = "stopping".into();
        stopped.thread.status = ThreadRunStatus::Stopping;
        let mut dismissed = running.clone();
        dismissed.thread.thread_id = "dismissed".into();
        let mut closed = base_snapshot("pipe", true, None);
        closed.thread.last_error = Some("transport_closed".into());
        let mut old = base_snapshot("old", true, None);
        old.thread.interrupted_reason = Some("interrupted_by_restart".into());
        let mgr = tmp.harness_with_snapshots(vec![running, stopped, dismissed, closed, old], true);
        let ctx = build_recovery_context(&mgr, "active").await.unwrap();
        assert_eq!(ctx.last_prompt_preview.as_deref(), Some("Keep working"));
        mgr.dismiss_interrupted("dismissed").unwrap();
        tokio::join!(resume_after_restart(mgr.clone()), resume_after_restart(mgr.clone()));
        let snap = mgr.get_snapshot("active").unwrap();
        assert!(snap.thread.active_turn_id.is_some());
        assert!(snap.thread.interrupted_reason.is_none());
        assert_eq!(snap.items.iter().filter(|i| i.text == SUGGESTED_RESUME_PROMPT).count(), 1);
        for id in ["stopping", "dismissed", "pipe", "old"] {
            assert!(mgr.get_snapshot(id).unwrap().thread.active_turn_id.is_none());
        }
        let cli_args = fs::read_to_string(tmp.0.join("claude-args.log")).unwrap();
        assert_eq!(cli_args.lines().filter(|line| line.contains("--resume=native-active")).count(), 1);
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn restart_failure_is_manual_on_the_next_boot() {
        let tmp = TempDir::new("nocap-rec-startup-failure");
        let mut running = base_snapshot("failure", true, None);
        running.thread.status = ThreadRunStatus::Running;
        running.thread.active_turn_id = Some("t".into());
        let mgr = tmp.harness_with_snapshots(vec![running], false);
        resume_after_restart(mgr.clone()).await;
        assert!(build_recovery_context(&mgr, "failure").await.is_ok());
        let next = HarnessManager::with_binaries("none", "none", "none")
            .with_persistence(tmp.0.join("harness-threads.json"));
        assert!(next.take_restart_candidates().await.unwrap().is_empty());
        assert!(build_recovery_context(&next, "failure").await.is_ok());
        mgr.shutdown().await;
        next.shutdown().await;
    }

    #[tokio::test]
    async fn one_click_recover_resumes_native_session_clears_interrupted_reason_and_keeps_approvals_cleared() {
        let tmp = TempDir::new("nocap-rec-resume");
        let mut snap = base_snapshot("t-resume", true, None);
        snap.thread.status = ThreadRunStatus::NeedsApproval;
        snap.thread.active_turn_id = Some("turn-prev".into());
        snap.thread.pending_approval_count = 1;
        snap.pending_approvals.push(ApprovalRequest {
            approval_id: "stale-approval-1".into(),
            thread_id: "t-resume".into(),
            turn_id: Some("turn-prev".into()),
            item_id: None,
            provider: Provider::Claude,
            kind: ApprovalKind::CommandExecution,
            title: "Run rm".into(),
            description: None,
            command: Some("echo stale".into()),
            cwd: None,
            diff: None,
            tool_name: None,
            tool_input: None,
            questions: vec![],
            options: vec![ApprovalOption { id: "accept".into(), label: "Accept".into(), style: "primary".into() }],
            suppress_always_allow_rule: false,
            revision: 1,
            created_at: "2026-12-19T11:59:00Z".into(),
        });
        snap.items.push(user_item("u1", "turn-prev", "Continue refactor"));

        // Restart must clear stale approvals and leave the decision to the user.
        let mgr = tmp.harness_with_snapshots(vec![snap], true);
        resume_after_restart(mgr.clone()).await;
        let restored = mgr.get_snapshot("t-resume").unwrap();
        assert_eq!(restored.thread.interrupted_reason.as_deref(), Some("interrupted_by_restart"));
        assert_eq!(restored.thread.active_turn_id, None);
        assert!(restored.pending_approvals.is_empty());
        assert_eq!(restored.thread.pending_approval_count, 0);
        assert!(!tmp.0.join("claude-args.log").exists(), "must never auto-resend on restart");

        // Explicit 1-click recover with command_id
        let reply = recover_thread(
            &mgr,
            "t-resume",
            &ThreadRecoverReq { prompt: None, command_id: "user-click-1".into() },
        )
        .await
        .unwrap();
        assert!(reply.ok);
        assert_eq!(reply.thread_id, "t-resume");
        assert!(reply.turn_id.is_some());

        let after = mgr.get_snapshot("t-resume").unwrap();
        assert_eq!(after.thread.interrupted_reason, None);
        assert_eq!(after.thread.active_turn_id, reply.turn_id);
        assert!(after.pending_approvals.is_empty());

        let cli_args = fs::read_to_string(tmp.0.join("claude-args.log")).unwrap();
        assert!(cli_args.contains("--resume=native-t-resume"), "expected native resume, got: {cli_args}");

        // Idempotent retry with the exact same command_id returns the cached receipt instead of turn_active.
        let retry_same_cmd = recover_thread(
            &mgr,
            "t-resume",
            &ThreadRecoverReq { prompt: None, command_id: "user-click-1".into() },
        )
        .await
        .unwrap();
        assert_eq!(retry_same_cmd.turn_id, reply.turn_id);

        // Same command_id with a different prompt fails with command_id_conflict.
        let conflict = recover_thread(
            &mgr,
            "t-resume",
            &ThreadRecoverReq {
                prompt: Some("Different prompt".into()),
                command_id: "user-click-1".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(conflict, "command_id_conflict");

        // Oversized prompt (> 16,384 chars) is rejected with prompt_too_long.
        let too_long = recover_thread(
            &mgr,
            "t-resume",
            &ThreadRecoverReq {
                prompt: Some("x".repeat(MAX_RECOVERY_PROMPT_CHARS + 1)),
                command_id: "user-click-oversized".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(too_long, "prompt_too_long");

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn remote_scope_enforces_remote_shared_and_view_only_cannot_recover_or_dismiss() {
        let tmp = TempDir::new("nocap-rec-remote");
        let mut shared_snap = base_snapshot("t-shared", true, None);
        shared_snap.thread.interrupted_reason = Some("transport_closed".into());
        let mut private_snap = base_snapshot("t-private", false, None);
        private_snap.thread.interrupted_reason = Some("transport_closed".into());

        let mgr = tmp.harness_with_snapshots(vec![shared_snap, private_snap], false);

        let view_only = mgr.with_remote_scope(false, false);
        let writer = mgr.with_remote_scope(true, false);

        // Private thread is invisible to all remote scopes
        assert_eq!(build_recovery_context(&view_only, "t-private").await.unwrap_err(), "thread_not_found");
        assert_eq!(build_recovery_context(&writer, "t-private").await.unwrap_err(), "thread_not_found");
        assert_eq!(
            recover_thread(&writer, "t-private", &ThreadRecoverReq { prompt: None, command_id: "c1".into() })
                .await
                .unwrap_err(),
            "thread_not_found"
        );
        assert_eq!(dismiss_recovery(&writer, "t-private").unwrap_err(), "thread_not_found");

        // View-only can inspect shared recovery context, but cannot recover or dismiss
        assert_eq!(build_recovery_context(&view_only, "t-shared").await.unwrap().reason, "transport_closed");
        assert_eq!(
            recover_thread(&view_only, "t-shared", &ThreadRecoverReq { prompt: None, command_id: "c2".into() })
                .await
                .unwrap_err(),
            "permission_denied"
        );
        assert_eq!(dismiss_recovery(&view_only, "t-shared").unwrap_err(), "permission_denied");

        // Router-level enforcement with RemoteAuthStore (View only vs Write) + P0a/P1 HTTP status mapping
        struct Bridge {
            harness: HarnessManager,
            relay_err: Option<&'static str>,
        }
        impl RemoteBridge for Bridge {
            fn capabilities(&self) -> BridgeFuture<'_, Vec<ProviderCapabilities>> { Box::pin(async { vec![] }) }
            fn cook_order(&self) -> BridgeFuture<'_, Vec<CookOrderProjection>> { Box::pin(async { vec![] }) }
            fn list_threads(&self) -> BridgeFuture<'_, Vec<HarnessThreadSummary>> { Box::pin(async { self.harness.remote_only().list_threads() }) }
            fn get_snapshot(&self, id: String) -> BridgeFuture<'_, Option<ThreadSnapshot>> { Box::pin(async move { self.harness.remote_only().get_snapshot(&id) }) }
            fn create_thread(&self, _: AuthenticatedDevice, _: Provider, _: Option<String>, _: Option<String>, _: Option<ProviderSettings>, _: Option<String>, _: String) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn send_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: Option<ProviderSettings>, _: String) -> BridgeFuture<'_, Result<Option<String>, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn steer_turn(&self, _: AuthenticatedDevice, _: String, _: String, _: String, _: String) -> BridgeFuture<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn interrupt_turn(&self, _: AuthenticatedDevice, _: String, _: Option<String>, _: String) -> BridgeFuture<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn resolve_approval(&self, _: AuthenticatedDevice, _: String, _: ApprovalResolution) -> BridgeFuture<'_, Result<(), String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn activate_codex_account(&self, _: String) -> BridgeFuture<'_, Result<String, String>> { Box::pin(async { Err("unsupported".into()) }) }
            fn handle_ws(&self, _: axum::extract::ws::WebSocket, _: AuthenticatedDevice, _: broadcast::Receiver<String>) -> BridgeFuture<'_, ()> { Box::pin(async {}) }
            fn thread_recovery(&self, id: String) -> BridgeFuture<'_, Result<ThreadRecoveryContext, String>> {
                Box::pin(async move { build_recovery_context(&self.harness.remote_only(), &id).await })
            }
            fn recover_thread(&self, dev: AuthenticatedDevice, id: String, req: ThreadRecoverReq) -> BridgeFuture<'_, Result<ThreadRecoverReply, String>> {
                Box::pin(async move { recover_thread(&self.harness.with_remote_scope(dev.allow_write, dev.allow_approvals), &id, &req).await })
            }
            fn dismiss_thread_recovery(&self, dev: AuthenticatedDevice, id: String) -> BridgeFuture<'_, Result<HarnessThreadSummary, String>> {
                Box::pin(async move { dismiss_recovery(&self.harness.with_remote_scope(dev.allow_write, dev.allow_approvals), &id) })
            }
            fn relay_execute(&self, _: AuthenticatedDevice, _: chat_protocol::RemoteRelayExecuteReq) -> BridgeFuture<'_, Result<chat_protocol::RemoteRelayExecuteReply, String>> {
                let err = self.relay_err.unwrap_or("preview_required");
                Box::pin(async move { Err(err.into()) })
            }
        }

        let auth = RemoteAuthStore::new();
        let ro_dev = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, false, false).code, "RO").unwrap();
        let rw_dev = auth.redeem_invite(&auth.create_invite("https://fixture.invalid", 60, true, false).code, "RW").unwrap();
        let router = remote::build_remote_router(auth.clone(), Arc::new(Bridge { harness: mgr.clone(), relay_err: None }));

        // View only: GET /recovery allowed (200), POST /recover & /dismiss forbidden (403)
        let res = dispatch(router.clone(),
            Request::get("/api/remote/threads/t-shared/recovery")
                .header("authorization", format!("Bearer {}", ro_dev.bearer_token))
                .body(Body::empty()).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::OK);

        let res = dispatch(router.clone(),
            Request::post("/api/remote/threads/t-shared/recover")
                .header("authorization", format!("Bearer {}", ro_dev.bearer_token))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"command_id":"c1"}"#)).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        let res = dispatch(router.clone(),
            Request::post("/api/remote/threads/t-shared/recovery/dismiss")
                .header("authorization", format!("Bearer {}", ro_dev.bearer_token))
                .body(Body::empty()).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Write device: empty command_id -> 400 command_id_required; dismiss -> 200; subsequent GET -> 409 not_interrupted
        let res = dispatch(router.clone(),
            Request::post("/api/remote/threads/t-shared/recover")
                .header("authorization", format!("Bearer {}", rw_dev.bearer_token))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"command_id":""}"#)).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["error"], "command_id_required");

        let res = dispatch(router.clone(),
            Request::post("/api/remote/threads/t-shared/recovery/dismiss")
                .header("authorization", format!("Bearer {}", rw_dev.bearer_token))
                .body(Body::empty()).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::OK);

        let res = dispatch(router.clone(),
            Request::get("/api/remote/threads/t-shared/recovery")
                .header("authorization", format!("Bearer {}", rw_dev.bearer_token))
                .body(Body::empty()).unwrap()
        ).await;
        assert_eq!(res.status(), StatusCode::CONFLICT);
        let body: serde_json::Value = serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["error"], "not_interrupted");

        // P0a relay HTTP status passthrough verification on remote router
        for (code, expected_status) in [
            ("preview_required", StatusCode::BAD_REQUEST),
            ("preview_expired", StatusCode::BAD_REQUEST),
            ("preview_mismatch", StatusCode::BAD_REQUEST),
            ("same_provider", StatusCode::BAD_REQUEST),
            ("target_protected_capacity", StatusCode::CONFLICT),
            ("target_banked_reset_required", StatusCode::CONFLICT),
            ("target_not_ready", StatusCode::CONFLICT),
            ("relay_dispatch_failed", StatusCode::BAD_GATEWAY),
        ] {
            let r = remote::build_remote_router(auth.clone(), Arc::new(Bridge { harness: mgr.clone(), relay_err: Some(code) }));
            let req_body = json!({"target_provider": "claude", "included_section_ids": []}).to_string();
            let res = dispatch(r,
                Request::post("/api/remote/relay/execute")
                    .header("authorization", format!("Bearer {}", rw_dev.bearer_token))
                    .header("content-type", "application/json")
                    .body(Body::from(req_body)).unwrap()
            ).await;
            assert_eq!(res.status(), expected_status, "wrong status for {code}");
            let body: serde_json::Value = serde_json::from_slice(&to_bytes(res.into_body(), 1024).await.unwrap()).unwrap();
            assert_eq!(body["error"], code);
        }
    }

    #[tokio::test]
    async fn session_recovery_alias_routes_coexist_with_provider_session_route() {
        async fn recovery_alias(Path(id): Path<String>) -> String { format!("recovery:{id}") }
        async fn recover_alias(Path(id): Path<String>) -> String { format!("recover:{id}") }
        async fn detail_route(Path((p, id)): Path<(String, String)>) -> String { format!("detail:{p}:{id}") }

        let app = Router::new()
            .route("/sessions/{provider}/recovery", get(recovery_alias))
            .route("/sessions/{provider}/recover", post(recover_alias))
            .route("/sessions/{provider}/{id}", get(detail_route));

        let r1 = dispatch(app.clone(), Request::get("/sessions/thread-9/recovery").body(Body::empty()).unwrap()).await;
        assert_eq!(to_bytes(r1.into_body(), 1024).await.unwrap(), "recovery:thread-9");

        let r2 = dispatch(app.clone(), Request::post("/sessions/thread-9/recover").body(Body::empty()).unwrap()).await;
        assert_eq!(to_bytes(r2.into_body(), 1024).await.unwrap(), "recover:thread-9");

        let r3 = dispatch(app, Request::get("/sessions/claude/sess-1").body(Body::empty()).unwrap()).await;
        assert_eq!(to_bytes(r3.into_body(), 1024).await.unwrap(), "detail:claude:sess-1");
    }

    #[tokio::test]
    async fn git_icase_excludes_uppercase_and_expanded_secrets_and_preserves_utf8_korean_paths() {
        // Quoted paths with trailing spaces inside quotes still match sensitive suffixes/names.
        assert!(is_sensitive_path("\"secret.pem \""));
        assert!(is_sensitive_path("\"dir/CERT.PEM \""));
        assert!(is_sensitive_path("\"dir/store.json \""));
        assert!(is_sensitive_path("\"dir/id_rsa \""));
        assert!(is_sensitive_path("\"dir/id_ed25519 \""));
        assert!(is_sensitive_path("\"dir/bundle.P12 \""));
        assert!(is_sensitive_path("\"dir/cert.PFX \""));
        assert!(is_sensitive_path("\".ssh/authorized_keys \""));
        assert!(is_sensitive_path("\".aws/credentials \""));
        assert!(is_sensitive_path("\"id_ecdsa \""));
        assert!(is_sensitive_path("\".netrc\""));
        assert!(is_sensitive_path("\".npmrc\""));
        assert!(is_sensitive_path("\".pypirc\""));
        assert!(is_sensitive_path("\".git-credentials\""));
        assert!(is_sensitive_path("\"android/app.KEYSTORE\""));
        assert!(is_sensitive_path("\".gnupg/secring.gpg\""));
        assert!(!is_sensitive_path("src/토큰.rs"));

        let tmp = TempDir::new("nocap-rec-icase-ko");
        let repo = tmp.0.join("repo");
        fs::create_dir_all(repo.join(".SSH")).unwrap();
        fs::create_dir_all(repo.join(".AWS")).unwrap();
        run_git(&repo, &["init", "-b", "main"]);

        // Commit tracked uppercase/expanded sensitive files + Korean UTF-8 file, then modify all of them
        // so `git diff --stat HEAD` would emit them unless `icase` pathspecs exclude every sensitive one.
        let tracked_files = [
            ("토큰.rs", "fn init() {}\n", "fn init() { let x = 1; }\n"),
            (".ENV", "A=1\n", "A=2\n"),
            ("CERT.PEM", "old\n", "new\n"),
            ("PRIVATE.KEY", "old\n", "new\n"),
            ("BUNDLE.P12", "old\n", "new\n"),
            ("CERT.PFX", "old\n", "new\n"),
            ("store.json", "{}\n", "{\"tok\":\"secret\"}\n"),
            ("id_rsa", "k1\n", "k2\n"),
            ("id_ed25519", "k1\n", "k2\n"),
            (".SSH/config", "Host a\n", "Host b\n"),
            (".AWS/credentials", "[a]\n", "[b]\n"),
        ];
        for (rel, before, _) in tracked_files {
            fs::write(repo.join(rel), before).unwrap();
        }
        run_git(&repo, &["add", "-f", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);

        for (rel, _, after) in tracked_files {
            fs::write(repo.join(rel), after).unwrap();
        }
        fs::write(repo.join("복구_노트.md"), "# 복구\n").unwrap();

        let mut snap = base_snapshot("t-ko", true, Some(repo.to_string_lossy().into_owned()));
        snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        let mgr = tmp.harness_with_snapshots(vec![snap], false);

        let ctx = build_recovery_context(&mgr, "t-ko").await.unwrap();
        let ws = ctx.workspace.expect("git workspace");
        assert_eq!(ws.git_branch.as_deref(), Some("main"));
        assert_eq!(ws.dirty_files, 2, "expected only 2 non-sensitive files, got {:?}", ws.git_status_short);
        assert!(ws.git_status_short.iter().any(|l| l.contains("토큰.rs") && !l.contains("\\355")));
        assert!(ws.git_status_short.iter().any(|l| l.contains("복구_노트.md") && !l.contains("\\353")));

        let stat = ws.git_diff_stat.expect("diff stat");
        assert!(stat.contains("토큰.rs") && !stat.contains("\\355"), "expected unescaped UTF-8 in stat: {stat}");
        for forbidden in [
            ".ENV",
            ".env",
            "CERT.PEM",
            "PRIVATE.KEY",
            "BUNDLE.P12",
            "CERT.PFX",
            "store.json",
            "id_rsa",
            "id_ed25519",
            ".SSH",
            ".AWS",
        ] {
            assert!(!stat.contains(forbidden), "diff stat leaked {forbidden}: {stat}");
            assert!(
                ws.git_status_short.iter().all(|l| !l.contains(forbidden)),
                "status leaked {forbidden}: {:?}",
                ws.git_status_short
            );
        }
    }

    #[tokio::test]
    async fn home_git_ceiling_prevents_climbing_into_home_dotfiles_repo_for_non_git_cwd() {
        let tmp = TempDir::new("nocap-rec-ceiling");
        // Initialize a dotfiles repo at $HOME (`tmp.0/.git`) with dirty sensitive/home files.
        run_git(&tmp.0, &["init", "-b", "dotfiles"]);
        fs::write(tmp.0.join("zshrc_note.txt"), "home dirty\n").unwrap();

        // Non-git scratch workspace inside $HOME
        let scratch = tmp.0.join("projects").join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join("scratch.txt"), "not a repo\n").unwrap();

        // Real git repository nested inside $HOME/projects/real_repo/sub
        let real_repo = tmp.0.join("projects").join("real_repo");
        let real_sub = real_repo.join("sub");
        fs::create_dir_all(&real_sub).unwrap();
        run_git(&real_repo, &["init", "-b", "feat/ceiling"]);
        fs::write(real_sub.join("tracked.rs"), "pub fn base() {}\n").unwrap();
        run_git(&real_repo, &["add", "sub/tracked.rs"]);
        run_git(&real_repo, &["commit", "-m", "base"]);
        fs::write(real_sub.join("lib.rs"), "pub fn ok() {}\n").unwrap();

        let mut snap_scratch = base_snapshot("t-scratch", true, Some(scratch.to_string_lossy().into_owned()));
        snap_scratch.thread.interrupted_reason = Some("transport_closed".into());
        let mut snap_real = base_snapshot("t-real", true, Some(real_sub.to_string_lossy().into_owned()));
        snap_real.thread.interrupted_reason = Some("transport_closed".into());

        let mgr = tmp.harness_with_snapshots(vec![snap_scratch, snap_real], false);
        let remote = mgr.remote_only();

        let scratch_ctx = build_recovery_context(&remote, "t-scratch").await.unwrap();
        assert!(
            scratch_ctx.workspace.is_none(),
            "non-git cwd under $HOME/.git must not climb into $HOME: {:?}",
            scratch_ctx.workspace
        );

        let real_ctx = build_recovery_context(&remote, "t-real").await.unwrap();
        let ws = real_ctx.workspace.expect("nested real git repo should resolve");
        assert_eq!(ws.git_branch.as_deref(), Some("feat/ceiling"));
        assert!(ws.git_status_short.iter().any(|l| l.contains("lib.rs")));
        assert!(ws.git_status_short.iter().all(|l| !l.contains("zshrc_note.txt")));
    }

    #[tokio::test]
    async fn unborn_head_reports_branch_and_staged_diff_stat_and_midline_limit_truncates_cleanly() {
        let tmp = TempDir::new("nocap-rec-unborn");
        let repo = tmp.0.join("unborn");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("staged_토큰.rs"), "pub fn token() {}\n").unwrap();
        fs::write(repo.join(".ENV"), "DB_PASSWORD=topsecret\n").unwrap();
        run_git(&repo, &["add", "-f", "staged_토큰.rs", ".ENV"]);

        let mut snap = base_snapshot("t-unborn", true, Some(repo.to_string_lossy().into_owned()));
        snap.thread.interrupted_reason = Some("interrupted_by_restart".into());
        let mgr = tmp.harness_with_snapshots(vec![snap], false);

        let ctx = build_recovery_context(&mgr, "t-unborn").await.unwrap();
        let ws = ctx.workspace.expect("unborn workspace");
        assert_eq!(ws.git_branch.as_deref(), Some("main"));
        assert_eq!(ws.git_revision, None);
        let stat = ws.git_diff_stat.expect("staged diff stat on unborn HEAD");
        assert!(stat.contains("staged_토큰.rs"), "expected staged Korean file in stat: {stat}");
        assert!(!stat.contains(".ENV"), "must exclude staged .ENV on unborn HEAD: {stat}");

        // Detached HEAD returns git_branch == None while keeping git_revision.
        run_git(&repo, &["commit", "-m", "first"]);
        run_git(&repo, &["checkout", "--detach", "HEAD"]);
        let det_ws = inspect_git_workspace(repo.to_str().unwrap(), Some(&tmp.0)).await.unwrap();
        assert_eq!(det_ws.git_branch, None);
        assert!(det_ws.git_revision.is_some());

        // Mid-line output cap (`bytes.len() == limit`) truncates back to the last `\n` so a half-cut
        // sensitive path like `?? z_private.ke` (from `z_private.key`) is never emitted.
        fs::write(repo.join("a_safe.txt"), "ok\n").unwrap();
        fs::write(repo.join("z_private.key"), "secret\n").unwrap();
        // Without excludes (`with_excludes = false`), `"?? a_safe.txt\n?? z_private.ke"` is 29 bytes.
        let truncated = git_cmd(
            repo.to_str().unwrap(),
            Some(&tmp.0),
            &["status", "--short", "--untracked-files=normal"],
            false,
            29,
        )
        .await
        .unwrap();
        assert_eq!(truncated, "?? a_safe.txt\n");
        assert!(!truncated.contains("z_private"));
    }
}
