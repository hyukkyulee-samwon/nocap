use crate::bots::models::{
    BotPermissionMode, BotRunOutcome, BotRunRecord, BotRunTrigger, BotSpec, GateDecision,
    NEEDS_YOU_TTL_HOURS, NeedsYouAction, NeedsYouActionStyle, NeedsYouItem, NeedsYouStatus,
};
use crate::harness::worktree::{self, create_worktree, remove_worktree};
use crate::models::ProviderKind;
use crate::vault::redact_secrets_in_text;
use chrono::{Duration as ChronoDuration, Utc};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::watch;
use uuid::Uuid;

const CODEX_SCRUB_ENV: [&str; 3] = ["OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_API_KEY"];
const CLAUDE_SCRUB_ENV: [&str; 7] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];
const AGY_SCRUB_ENV: [&str; 3] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_USE_VERTEXAI",
];

const CLAUDE_BOT_SETTINGS: &str =
    r#"{"disableRemoteControl":true,"remoteControlAtStartup":false}"#;
const MAX_SUMMARY_CHARS: usize = 280;
const MAX_DIFF_STORED_BYTES: usize = 32_768;
const MAX_DIFF_PREVIEW_BYTES: usize = 4_096;
const TRUNCATION_NOTICE: &str = "\n[...output truncated...]";
const GIT_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct RunnerBins {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub agy: PathBuf,
}

impl Default for RunnerBins {
    fn default() -> Self {
        Self {
            codex: resolve_cli_binary(Path::new("codex")).unwrap_or_else(|| PathBuf::from("codex")),
            claude: resolve_cli_binary(Path::new("claude"))
                .unwrap_or_else(|| PathBuf::from("claude")),
            agy: resolve_cli_binary(Path::new("agy")).unwrap_or_else(|| PathBuf::from("agy")),
        }
    }
}

impl RunnerBins {
    pub fn bin_for(&self, provider: ProviderKind) -> &Path {
        match provider {
            ProviderKind::Codex => &self.codex,
            ProviderKind::Claude => &self.claude,
            ProviderKind::Antigravity => &self.agy,
        }
    }

    fn resolve_for(&self, provider: ProviderKind) -> Option<PathBuf> {
        resolve_cli_binary(self.bin_for(provider))
    }
}

#[derive(Debug, Clone)]
pub struct RunRequest {
    pub bot: BotSpec,
    pub run_id: String,
    pub trigger: BotRunTrigger,
    pub provider: ProviderKind,
    pub account_id: Option<String>,
    pub account_label: Option<String>,
    pub gate_snapshot: Option<GateDecision>,
}

#[derive(Debug, Clone)]
pub struct RunExecution {
    pub record: BotRunRecord,
    pub needs_you: Option<NeedsYouItem>,
    pub transient_failure: bool,
}

/// Environment variables scrubbed before launching a provider CLI so the user's
/// native subscription login is used cleanly unless explicitly overridden elsewhere.
pub fn scrubbed_env_vars(provider: ProviderKind) -> &'static [&'static str] {
    match provider {
        ProviderKind::Codex => &CODEX_SCRUB_ENV,
        ProviderKind::Claude => &CLAUDE_SCRUB_ENV,
        ProviderKind::Antigravity => &AGY_SCRUB_ENV,
    }
}

/// Builds the Zero-Injection CLI argv for the target provider.
///
/// Invariants:
/// - Never injects system prompts, skill packs, or config overrides.
/// - Preserves the user's local `config.toml` / `reasoning_effort` / auth state.
/// - Always runs a fresh, ephemeral / non-persisted session so existing native chats are untouched.
pub fn build_cli_invocation(
    provider: ProviderKind,
    mode: BotPermissionMode,
    model: Option<&str>,
    cwd: &str,
    prompt: &str,
) -> Vec<String> {
    let model = model.and_then(sanitize_model_arg);
    match provider {
        ProviderKind::Codex => {
            let sandbox = match mode {
                BotPermissionMode::ReadOnly => "read-only",
                BotPermissionMode::WorktreeWrite => "workspace-write",
            };
            let mut args = vec![
                "exec".to_owned(),
                "--ephemeral".to_owned(),
                "--color".to_owned(),
                "never".to_owned(),
                "--sandbox".to_owned(),
                sandbox.to_owned(),
            ];
            if mode == BotPermissionMode::ReadOnly {
                args.push("--skip-git-repo-check".to_owned());
            }
            args.push("-C".to_owned());
            args.push(cwd.to_owned());
            if let Some(m) = model {
                args.push("-m".to_owned());
                args.push(m.to_owned());
            }
            args.push("--".to_owned());
            args.push(prompt.to_owned());
            args
        }
        ProviderKind::Claude => {
            let perm_mode = match mode {
                BotPermissionMode::ReadOnly => "plan",
                BotPermissionMode::WorktreeWrite => "acceptEdits",
            };
            let mut args = vec![
                "-p".to_owned(),
                "--no-session-persistence".to_owned(),
                "--permission-mode".to_owned(),
                perm_mode.to_owned(),
                format!("--settings={CLAUDE_BOT_SETTINGS}"),
            ];
            if let Some(m) = model {
                args.push(format!("--model={m}"));
            }
            args.push("--".to_owned());
            args.push(prompt.to_owned());
            args
        }
        ProviderKind::Antigravity => {
            let agy_mode = match mode {
                BotPermissionMode::ReadOnly => "plan",
                BotPermissionMode::WorktreeWrite => "accept-edits",
            };
            let mut args = vec![
                "-p".to_owned(),
                "--output-format".to_owned(),
                "text".to_owned(),
                "--mode".to_owned(),
                agy_mode.to_owned(),
            ];
            if mode == BotPermissionMode::ReadOnly {
                args.push("--sandbox".to_owned());
            }
            if let Some(m) = model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            args.push("--".to_owned());
            args.push(prompt.to_owned());
            args
        }
    }
}

pub async fn execute_bot_run(
    req: RunRequest,
    bins: &RunnerBins,
    cancel_rx: watch::Receiver<bool>,
) -> RunExecution {
    let timeout = Duration::from_secs(req.bot.clamped_timeout_secs());
    execute_bot_run_with_timeout(req, bins, cancel_rx, timeout).await
}

async fn execute_bot_run_with_timeout(
    req: RunRequest,
    bins: &RunnerBins,
    mut cancel_rx: watch::Receiver<bool>,
    timeout_dur: Duration,
) -> RunExecution {
    let started_at = Utc::now();
    let started_mono = Instant::now();
    let max_output_bytes = req.bot.clamped_max_output_bytes();

    if *cancel_rx.borrow() {
        return finish_early(
            &req,
            started_at,
            started_mono,
            BotRunOutcome::Cancelled,
            "Cancelled before launch.".to_owned(),
            false,
        );
    }

    let canon_cwd = match validate_and_canonicalize_bot_cwd(&req.bot.cwd, None) {
        Ok(path) => path,
        Err(reason) => {
            return finish_early(
                &req,
                started_at,
                started_mono,
                BotRunOutcome::Failed,
                format!("Working directory rejected: {reason}"),
                false,
            );
        }
    };
    let cwd_str = canon_cwd.to_string_lossy().into_owned();

    let Some(resolved_bin) = bins.resolve_for(req.provider) else {
        return finish_early(
            &req,
            started_at,
            started_mono,
            BotRunOutcome::Failed,
            format!(
                "CLI binary not found for {}: {}",
                req.provider.display_name(),
                bins.bin_for(req.provider).display()
            ),
            false,
        );
    };

    // For WorktreeWrite, isolate edits inside a nocap-managed git worktree before spawning.
    let worktree_ctx = if req.bot.permission_mode == BotPermissionMode::WorktreeWrite {
        let cwd_for_wt = cwd_str.clone();
        let hint = req.bot.name.clone();
        let created = tokio::task::spawn_blocking(move || {
            let wt = create_worktree(&cwd_for_wt, Some(&hint))?;
            let wt_root = wt.worktree_root.clone().unwrap_or_else(|| wt.path.clone());
            let base_head = git_rev_parse_head(Path::new(&wt_root))
                .ok_or_else(|| "worktree_head_unknown".to_owned())?;
            Ok::<_, String>((wt, wt_root, base_head))
        })
        .await;
        match created {
            Ok(Ok((wt, wt_root, base_head))) => Some(WorktreeContext {
                exec_cwd: wt.path,
                wt_root,
                branch: wt.branch,
                base_head,
            }),
            Ok(Err(err)) => {
                return finish_early(
                    &req,
                    started_at,
                    started_mono,
                    BotRunOutcome::Failed,
                    format!("Worktree isolation failed: {err}"),
                    false,
                );
            }
            Err(join_err) => {
                return finish_early(
                    &req,
                    started_at,
                    started_mono,
                    BotRunOutcome::Failed,
                    format!("Worktree task failed: {join_err}"),
                    true,
                );
            }
        }
    } else {
        None
    };

    let effective_cwd = worktree_ctx
        .as_ref()
        .map_or(cwd_str.as_str(), |wt| wt.exec_cwd.as_str());
    let args = build_cli_invocation(
        req.provider,
        req.bot.permission_mode,
        req.bot.model.as_deref(),
        effective_cwd,
        &req.bot.prompt,
    );

    let mut cmd = Command::new(&resolved_bin);
    cmd.args(&args)
        .current_dir(effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Ok(path) = std::env::join_paths(candidate_cli_dirs()) {
        cmd.env("PATH", path);
    }
    cmd.env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    for var in scrubbed_env_vars(req.provider) {
        cmd.env_remove(var);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let spawn_result = cmd.spawn();
    let mut child = match spawn_result {
        Ok(c) => c,
        Err(err) => {
            if let Some(wt) = worktree_ctx {
                cleanup_worktree_async(wt.wt_root).await;
            }
            let transient = err.kind() != std::io::ErrorKind::NotFound;
            return finish_early(
                &req,
                started_at,
                started_mono,
                BotRunOutcome::Failed,
                format!("Failed to launch CLI: {err}"),
                transient,
            );
        }
    };

    // Declared AFTER `child` so that on any early drop/cancellation the process group is
    // killed first while the unreaped leader still pins its pgid, then `kill_on_drop` reaps it.
    #[cfg(unix)]
    let mut pgid_guard = child.id().map(|pid| ProcessGroupGuard::new(pid as i32));

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let budget = Arc::new(OutputBudget::new(max_output_bytes));

    let stdout_task = tokio::spawn({
        let budget = Arc::clone(&budget);
        async move {
            match stdout_pipe {
                Some(pipe) => read_bounded_stream(pipe, budget).await,
                None => Vec::new(),
            }
        }
    });
    let stderr_task = tokio::spawn({
        let budget = Arc::clone(&budget);
        async move {
            match stderr_pipe {
                Some(pipe) => read_bounded_stream(pipe, budget).await,
                None => Vec::new(),
            }
        }
    });

    enum WaitResult {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Cancelled,
    }

    let sleep = tokio::time::sleep(timeout_dur);
    tokio::pin!(sleep);

    let wait_res = tokio::select! {
        biased;
        changed = cancel_rx.wait_for(|v| *v) => {
            let _ = changed;
            WaitResult::Cancelled
        }
        _ = &mut sleep => WaitResult::TimedOut,
        status = child.wait() => WaitResult::Exited(status),
    };

    let (mut outcome, exit_code, mut transient_failure) = match wait_res {
        WaitResult::Exited(Ok(status)) => {
            let code = status.code();
            if status.success() {
                (BotRunOutcome::Success, code, false)
            } else {
                (BotRunOutcome::Failed, code, true)
            }
        }
        WaitResult::Exited(Err(err)) => {
            #[cfg(unix)]
            if let Some(guard) = pgid_guard.as_mut() {
                guard.kill_now();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            if let Some(wt) = worktree_ctx {
                cleanup_worktree_async(wt.wt_root).await;
            }
            return finish_early(
                &req,
                started_at,
                started_mono,
                BotRunOutcome::Failed,
                format!("CLI wait error: {err}"),
                true,
            );
        }
        WaitResult::TimedOut => {
            #[cfg(unix)]
            if let Some(guard) = pgid_guard.as_mut() {
                guard.kill_now();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            (BotRunOutcome::TimedOut, None, true)
        }
        WaitResult::Cancelled => {
            #[cfg(unix)]
            if let Some(guard) = pgid_guard.as_mut() {
                guard.kill_now();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            (BotRunOutcome::Cancelled, None, false)
        }
    };

    // Wait briefly for pipe readers to drain, aborting any hung reader and cleaning up lingering PGID descendants.
    let mut stdout_task = stdout_task;
    let mut stderr_task = stderr_task;
    let stdout_bytes = match tokio::time::timeout(Duration::from_secs(2), &mut stdout_task).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            stdout_task.abort();
            Vec::new()
        }
    };
    let stderr_bytes = match tokio::time::timeout(Duration::from_secs(2), &mut stderr_task).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            stderr_task.abort();
            Vec::new()
        }
    };
    #[cfg(unix)]
    if let Some(guard) = pgid_guard.as_mut() {
        guard.kill_now();
    }

    let combined_raw = combine_output(
        &stdout_bytes,
        &stderr_bytes,
        budget.was_truncated(),
        max_output_bytes,
    );
    let (output_redacted_raw, output_redactions) = redact_secrets_in_text(&combined_raw);
    let output_redacted = truncate_utf8_with_notice(
        &output_redacted_raw,
        max_output_bytes,
        budget.was_truncated(),
    );
    let mut total_redactions = output_redactions as usize;

    // Refine transient_failure for auth/config failures reported by the CLI.
    if outcome == BotRunOutcome::Failed && looks_like_auth_or_config_error(&output_redacted) {
        transient_failure = false;
    }

    // Evaluate worktree changes and either auto-remove or preserve with NeedsYouItem.
    let mut final_worktree_path: Option<String> = None;
    let mut final_worktree_branch: Option<String> = None;
    let mut diff_redacted: Option<String> = None;
    let mut needs_you: Option<NeedsYouItem> = None;

    if let Some(wt) = worktree_ctx {
        let wt_root = wt.wt_root.clone();
        let base_head = wt.base_head.clone();
        let inspection = tokio::task::spawn_blocking(move || {
            inspect_worktree_changes(Path::new(&wt_root), &base_head)
        })
        .await
        .ok();

        match inspection {
            Some(changes) if changes.has_changes() => {
                let raw_diff = truncate_utf8_bytes(&changes.diff_text, MAX_DIFF_STORED_BYTES);
                let (redacted_diff, diff_hits) = redact_secrets_in_text(raw_diff);
                total_redactions = total_redactions.saturating_add(diff_hits as usize);

                let preview = if redacted_diff.is_empty() {
                    None
                } else {
                    Some(truncate_utf8_bytes(&redacted_diff, MAX_DIFF_PREVIEW_BYTES).to_owned())
                };

                if outcome == BotRunOutcome::Success {
                    outcome = BotRunOutcome::NeedsYou;
                }

                let now = Utc::now();
                let item_id = format!("ny-{}", Uuid::new_v4());
                let change_summary = build_worktree_change_summary(
                    &changes,
                    &output_redacted,
                    outcome,
                    timeout_dur.as_secs(),
                );
                let (item_summary, sum_hits) = redact_secrets_in_text(&change_summary);
                total_redactions = total_redactions.saturating_add(sum_hits as usize);

                let item = NeedsYouItem {
                    id: item_id,
                    bot_id: req.bot.id.clone(),
                    bot_name: req.bot.name.clone(),
                    run_id: req.run_id.clone(),
                    provider: req.provider,
                    status: NeedsYouStatus::Pending,
                    title: format!("{} — Review worktree changes", req.bot.name),
                    summary: item_summary,
                    diff_preview: preview,
                    worktree_branch: wt.branch.clone(),
                    worktree_path: Some(wt.wt_root.clone()),
                    suggested_actions: worktree_needs_you_actions(),
                    created_at: now,
                    expires_at: Some(now + ChronoDuration::hours(NEEDS_YOU_TTL_HOURS)),
                    resolved_at: None,
                    resolved_action: None,
                    note: None,
                };
                final_worktree_path = Some(wt.wt_root);
                final_worktree_branch = wt.branch;
                diff_redacted = (!redacted_diff.is_empty()).then_some(redacted_diff);
                needs_you = Some(item);
            }
            _ => {
                // Zero changes and zero commits: auto-remove the isolated worktree cleanly.
                cleanup_worktree_async(wt.wt_root).await;
            }
        }
    }

    let raw_summary = if let Some(item) = &needs_you {
        item.summary.clone()
    } else {
        build_run_summary(outcome, exit_code, timeout_dur.as_secs(), &output_redacted)
    };
    let (summary, summary_hits) = redact_secrets_in_text(&raw_summary);
    total_redactions = total_redactions.saturating_add(summary_hits as usize);

    let finished_at = Utc::now();
    let duration_ms = started_mono.elapsed().as_millis() as u64;
    let needs_you_id = needs_you.as_ref().map(|item| item.id.clone());

    let record = BotRunRecord {
        id: req.run_id,
        bot_id: req.bot.id,
        bot_name: req.bot.name,
        trigger: req.trigger,
        outcome,
        provider: Some(req.provider),
        account_id: req.account_id,
        account_label: req.account_label,
        model: req.bot.model,
        started_at,
        finished_at: Some(finished_at),
        duration_ms: Some(duration_ms),
        exit_code,
        summary,
        output_redacted,
        diff_redacted,
        worktree_path: final_worktree_path,
        worktree_branch: final_worktree_branch,
        redactions_applied: total_redactions,
        est_cost_usd: None,
        needs_you_id,
        gate_decision: req.gate_snapshot,
    };

    RunExecution {
        record,
        needs_you,
        transient_failure,
    }
}

fn finish_early(
    req: &RunRequest,
    started_at: chrono::DateTime<Utc>,
    started_mono: Instant,
    outcome: BotRunOutcome,
    message: String,
    transient_failure: bool,
) -> RunExecution {
    let (summary, hits) = redact_secrets_in_text(&message);
    let finished_at = Utc::now();
    let duration_ms = started_mono.elapsed().as_millis() as u64;
    RunExecution {
        record: BotRunRecord {
            id: req.run_id.clone(),
            bot_id: req.bot.id.clone(),
            bot_name: req.bot.name.clone(),
            trigger: req.trigger,
            outcome,
            provider: Some(req.provider),
            account_id: req.account_id.clone(),
            account_label: req.account_label.clone(),
            model: req.bot.model.clone(),
            started_at,
            finished_at: Some(finished_at),
            duration_ms: Some(duration_ms),
            exit_code: None,
            summary,
            output_redacted: String::new(),
            diff_redacted: None,
            worktree_path: None,
            worktree_branch: None,
            redactions_applied: hits as usize,
            est_cost_usd: None,
            needs_you_id: None,
            gate_decision: req.gate_snapshot.clone(),
        },
        needs_you: None,
        transient_failure,
    }
}

fn worktree_needs_you_actions() -> Vec<NeedsYouAction> {
    vec![
        NeedsYouAction {
            id: "merge_worktree".to_owned(),
            label_en: "Merge worktree".to_owned(),
            label_ko: "워크트리 병합".to_owned(),
            style: NeedsYouActionStyle::Primary,
        },
        NeedsYouAction {
            id: "discard_worktree".to_owned(),
            label_en: "Discard worktree".to_owned(),
            label_ko: "워크트리 폐기".to_owned(),
            style: NeedsYouActionStyle::Danger,
        },
        NeedsYouAction {
            id: "dismiss".to_owned(),
            label_en: "Dismiss".to_owned(),
            label_ko: "닫기".to_owned(),
            style: NeedsYouActionStyle::Secondary,
        },
    ]
}

fn sanitize_model_arg(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    Some(trimmed)
}

fn lexical_clean_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn canonicalize_with_existing_ancestor(path: &Path) -> PathBuf {
    let cleaned = lexical_clean_path(path);
    if let Ok(canon) = std::fs::canonicalize(&cleaned) {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = cleaned.as_path();
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for seg in tail.into_iter().rev() {
                rebuilt.push(seg);
            }
            return rebuilt;
        }
        cursor = parent;
    }
    cleaned
}

fn forbidden_bot_cwd_roots(extra_store_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(env_dir) = std::env::var_os("NOCAP_DATA_DIR").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(env_dir));
    }
    if let Some(cfg) = dirs::config_dir() {
        roots.push(cfg.join("nocap"));
        roots.push(cfg.join("token-radar"));
    }
    let mut homes = Vec::new();
    if let Some(h) = dirs::home_dir() {
        homes.push(h);
    }
    if let Some(env_home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        && !homes.contains(&env_home)
    {
        homes.push(env_home);
    }
    for home in homes {
        roots.push(home.join(".ssh"));
        roots.push(home.join(".aws"));
        roots.push(home.join(".gnupg"));
        roots.push(home.join("Library").join("Application Support").join("nocap"));
        roots.push(home.join("Library").join("Application Support").join("token-radar"));
        roots.push(home.join(".config").join("nocap"));
        roots.push(home.join(".config").join("token-radar"));
    }
    if let Some(extra) = extra_store_dir {
        roots.push(extra.to_path_buf());
    }
    roots
}

/// Validates that `raw_cwd` is an absolute path (`/` or `~` / `~/...`), canonicalizes it on disk,
/// ensures it is an existing directory, and rejects paths equal to or inside `nocap`'s `data_dir`
/// (`store.json` parent) or sensitive credential directories (`~/.ssh`, `~/.aws`, `~/.gnupg`).
pub(crate) fn validate_and_canonicalize_bot_cwd(
    raw_cwd: &str,
    extra_store_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let trimmed = raw_cwd.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("bot cwd must not be empty".to_owned());
    }
    let is_abs_or_tilde =
        trimmed.starts_with('/') || trimmed == "~" || trimmed.starts_with("~/");
    if !is_abs_or_tilde {
        return Err("bot cwd must be an absolute path starting with '/' or '~/'".to_owned());
    }

    let expanded = if trimmed == "~" {
        dirs::home_dir().ok_or_else(|| "cannot resolve '~' without home directory".to_owned())?
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = dirs::home_dir()
            .ok_or_else(|| "cannot resolve '~/' without home directory".to_owned())?;
        home.join(rest)
    } else {
        PathBuf::from(trimmed)
    };

    let cleaned_expanded = lexical_clean_path(&expanded);
    let forbidden_roots = forbidden_bot_cwd_roots(extra_store_dir);
    for root in &forbidden_roots {
        let cleaned_root = lexical_clean_path(root);
        if !cleaned_root.as_os_str().is_empty() && cleaned_expanded.starts_with(&cleaned_root) {
            return Err(
                "bot cwd cannot point to nocap data directory or credential folders (~/.ssh, ~/.aws, ~/.gnupg)"
                    .to_owned(),
            );
        }
    }

    let canon_cwd = std::fs::canonicalize(&expanded)
        .map_err(|_| "bot cwd must be an existing directory".to_owned())?;
    if !canon_cwd.is_dir() {
        return Err("bot cwd must be a directory".to_owned());
    }

    for root in &forbidden_roots {
        let canon_root = canonicalize_with_existing_ancestor(root);
        if !canon_root.as_os_str().is_empty() && canon_cwd.starts_with(&canon_root) {
            return Err(
                "bot cwd cannot point to nocap data directory or credential folders (~/.ssh, ~/.aws, ~/.gnupg)"
                    .to_owned(),
            );
        }
    }

    // Defense in depth: reject any directory (or child of a directory) that houses nocap's store.json + bots.json.
    for anc in canon_cwd.ancestors() {
        if anc.join("store.json").is_file()
            && (anc.join("bots.json").is_file() || anc.join("bot_runs.json").is_file())
        {
            return Err("bot cwd cannot point to nocap store directory".to_owned());
        }
    }

    Ok(canon_cwd)
}

fn candidate_cli_dirs() -> Vec<PathBuf> {
    let mut dirs_list = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() && !dirs_list.contains(&dir) {
                dirs_list.push(dir);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for rel in [".local/bin", ".bun/bin", ".npm-global/bin", ".cargo/bin"] {
            let p = home.join(rel);
            if !dirs_list.contains(&p) {
                dirs_list.push(p);
            }
        }
    }
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let p = PathBuf::from(sys);
        if !dirs_list.contains(&p) {
            dirs_list.push(p);
        }
    }
    dirs_list
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_cli_binary(bin: &Path) -> Option<PathBuf> {
    if bin.components().count() > 1 {
        return is_executable_file(bin).then(|| bin.to_owned());
    }
    candidate_cli_dirs()
        .into_iter()
        .map(|d| d.join(bin))
        .find(|p| is_executable_file(p))
}

#[cfg(unix)]
struct ProcessGroupGuard {
    pgid: i32,
    armed: bool,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(pgid: i32) -> Self {
        Self { pgid, armed: pgid > 0 }
    }

    fn kill_now(&mut self) {
        if self.armed && self.pgid > 0 {
            self.armed = false;
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            unsafe {
                kill(-self.pgid, 9);
            }
        }
    }

    #[allow(dead_code)]
    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

struct OutputBudget {
    remaining: AtomicUsize,
    truncated: AtomicBool,
}

impl OutputBudget {
    fn new(max_bytes: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(max_bytes),
            truncated: AtomicBool::new(false),
        }
    }

    fn claim(&self, wanted: usize) -> usize {
        let mut current = self.remaining.load(Ordering::Acquire);
        loop {
            if current == 0 {
                if wanted > 0 {
                    self.truncated.store(true, Ordering::Release);
                }
                return 0;
            }
            let take = wanted.min(current);
            let next = current - take;
            match self.remaining.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if take < wanted {
                        self.truncated.store(true, Ordering::Release);
                    }
                    return take;
                }
                Err(actual) => current = actual,
            }
        }
    }

    fn was_truncated(&self) -> bool {
        self.truncated.load(Ordering::Acquire)
    }
}

async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    budget: Arc<OutputBudget>,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                let take = budget.claim(n);
                if take > 0 {
                    collected.extend_from_slice(&buf[..take]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    collected
}

fn combine_output(
    stdout: &[u8],
    stderr: &[u8],
    truncated: bool,
    max_output_bytes: usize,
) -> String {
    let out_str = String::from_utf8_lossy(stdout);
    let err_str = String::from_utf8_lossy(stderr);
    let combined = match (out_str.trim().is_empty(), err_str.trim().is_empty()) {
        (false, true) => out_str.into_owned(),
        (true, false) => err_str.into_owned(),
        (true, true) => String::new(),
        (false, false) => format!("{}\n--- stderr ---\n{}", out_str.trim_end(), err_str),
    };
    truncate_utf8_with_notice(&combined, max_output_bytes, truncated)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    &s[..s.floor_char_boundary(max_bytes)]
}

fn truncate_utf8_with_notice(s: &str, max_bytes: usize, already_truncated: bool) -> String {
    let needs_notice = already_truncated || s.len() > max_bytes;
    if !needs_notice {
        return s.to_owned();
    }
    if max_bytes <= TRUNCATION_NOTICE.len() {
        return truncate_utf8_bytes(s, max_bytes).to_owned();
    }
    let body_cap = max_bytes - TRUNCATION_NOTICE.len();
    let prefix = truncate_utf8_bytes(s, body_cap).trim_end_matches('\n');
    format!("{prefix}{TRUNCATION_NOTICE}")
}

fn first_snippet(text: &str, max_chars: usize) -> String {
    let one_line = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "--- stderr ---")
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = one_line.chars();
    let snippet: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{snippet}…")
    } else {
        snippet
    }
}

fn build_run_summary(
    outcome: BotRunOutcome,
    exit_code: Option<i32>,
    timeout_secs: u64,
    output_redacted: &str,
) -> String {
    let snippet = first_snippet(output_redacted, MAX_SUMMARY_CHARS);
    match outcome {
        BotRunOutcome::Success => {
            if snippet.is_empty() {
                "Completed with no output.".to_owned()
            } else {
                snippet
            }
        }
        BotRunOutcome::NeedsYou => {
            if snippet.is_empty() {
                "Worktree changes ready for review.".to_owned()
            } else {
                snippet
            }
        }
        BotRunOutcome::TimedOut => {
            if snippet.is_empty() {
                format!("Timed out after {timeout_secs}s.")
            } else {
                format!("Timed out after {timeout_secs}s — {snippet}")
            }
        }
        BotRunOutcome::Cancelled => "Cancelled before completion.".to_owned(),
        BotRunOutcome::Failed => {
            let code_label = exit_code.map_or_else(|| "error".to_owned(), |c| format!("exit {c}"));
            if snippet.is_empty() {
                format!("CLI failed ({code_label}).")
            } else {
                format!("CLI failed ({code_label}): {snippet}")
            }
        }
        BotRunOutcome::SkippedByGate => "Skipped by quota gate.".to_owned(),
    }
}

fn looks_like_auth_or_config_error(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    [
        "not logged in",
        "login required",
        "please sign in",
        "unauthenticated",
        "unauthorized",
        "invalid api key",
        "unknown option",
        "unrecognized option",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

struct WorktreeContext {
    exec_cwd: String,
    wt_root: String,
    branch: Option<String>,
    base_head: String,
}

struct WorktreeChanges {
    ahead_commits: usize,
    dirty_files: usize,
    diff_text: String,
}

impl WorktreeChanges {
    fn has_changes(&self) -> bool {
        self.ahead_commits > 0 || self.dirty_files > 0
    }
}

fn build_worktree_change_summary(
    changes: &WorktreeChanges,
    output_redacted: &str,
    outcome: BotRunOutcome,
    timeout_secs: u64,
) -> String {
    let prefix = match outcome {
        BotRunOutcome::TimedOut => format!(
            "Timed out after {timeout_secs}s with worktree changes ({} commit(s), {} uncommitted file(s))",
            changes.ahead_commits, changes.dirty_files
        ),
        BotRunOutcome::Cancelled => format!(
            "Cancelled with worktree changes ({} commit(s), {} uncommitted file(s))",
            changes.ahead_commits, changes.dirty_files
        ),
        BotRunOutcome::Failed => format!(
            "Exited with error and worktree changes ({} commit(s), {} uncommitted file(s))",
            changes.ahead_commits, changes.dirty_files
        ),
        _ => format!(
            "Worktree changes ready for review ({} commit(s), {} uncommitted file(s))",
            changes.ahead_commits, changes.dirty_files
        ),
    };
    let snippet = first_snippet(output_redacted, 160);
    if snippet.is_empty() {
        prefix
    } else {
        format!("{prefix}: {snippet}")
    }
}

async fn cleanup_worktree_async(wt_root: String) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = remove_worktree(&wt_root);
    })
    .await;
}

fn git_bin() -> &'static str {
    if Path::new("/usr/bin/git").exists() {
        "/usr/bin/git"
    } else {
        "git"
    }
}

const GIT_DIFF_SENSITIVE_EXCLUDES: &[&str] = &[
    ":(top,exclude,glob)**/.env*",
    ":(top,exclude,glob)**/*.pem",
    ":(top,exclude,glob)**/*.key",
    ":(top,exclude,glob)**/*.p12",
    ":(top,exclude,glob)**/*.pfx",
    ":(top,exclude,glob)**/id_rsa",
    ":(top,exclude,glob)**/id_ed25519",
    ":(top,exclude,glob)**/store.json",
    ":(top,exclude,glob)**/bots.json",
    ":(top,exclude,glob)**/bot_runs.json",
    ":(top,exclude,glob)**/.codex/**",
    ":(top,exclude,glob)**/.claude/**",
    ":(top,exclude,glob)**/.gemini/**",
    ":(top,exclude,glob)**/.ssh/**",
    ":(top,exclude,glob)**/.aws/**",
    ":(top,exclude,glob)**/.gnupg/**",
];

fn run_git_sync(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(git_bin());
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.args([
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "safe.bareRepository=explicit",
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.smudge=cat",
        "-c",
        "filter.lfs.required=false",
    ])
    .arg("-C")
    .arg(dir)
    .args(args)
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("LC_ALL", "C")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_EXEC_PATH",
    ] {
        cmd.env_remove(var);
    }

    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let deadline = Instant::now() + GIT_QUERY_TIMEOUT;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let cap = MAX_DIFF_STORED_BYTES + 4096;
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            if out.len() < cap {
                let take = n.min(cap - out.len());
                out.extend_from_slice(&buf[..take]);
            }
        }
        out
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

fn git_rev_parse_head(dir: &Path) -> Option<String> {
    run_git_sync(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn inspect_worktree_changes(wt_root: &Path, base_head: &str) -> WorktreeChanges {
    // Worktree `.git` must remain a regular gitfile pointing at the parent repository's worktrees dir;
    // refuse to execute host `git` if an untrusted tool replaced `.git` with a standalone directory or symlink.
    if !std::fs::symlink_metadata(wt_root.join(".git")).is_ok_and(|m| m.file_type().is_file()) {
        return WorktreeChanges {
            ahead_commits: 0,
            dirty_files: 1,
            diff_text: "[worktree .git metadata modified; diff preview omitted for safety]".to_owned(),
        };
    }

    let status_out =
        run_git_sync(wt_root, &["status", "--porcelain", "--untracked-files=all"])
            .unwrap_or_default();
    let dirty_lines: Vec<&str> = status_out
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    let dirty_files = dirty_lines.len();

    let ahead_commits = run_git_sync(
        wt_root,
        &["rev-list", "--count", &format!("{base_head}..HEAD")],
    )
    .and_then(|s| s.trim().parse::<usize>().ok())
    .unwrap_or(0);

    if ahead_commits == 0 && dirty_files == 0 {
        return WorktreeChanges {
            ahead_commits: 0,
            dirty_files: 0,
            diff_text: String::new(),
        };
    }

    let mut sections = Vec::new();
    if ahead_commits > 0 {
        let range = format!("{base_head}..HEAD");
        let mut diff_args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            range.as_str(),
            "--",
        ];
        diff_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
        if let Some(commit_diff) = run_git_sync(wt_root, &diff_args)
            && !commit_diff.trim().is_empty()
        {
            sections.push(commit_diff);
        }
    }
    if dirty_files > 0 {
        let mut wt_args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "HEAD",
            "--",
        ];
        wt_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
        if let Some(wt_diff) = run_git_sync(wt_root, &wt_args)
            && !wt_diff.trim().is_empty()
        {
            sections.push(wt_diff);
        }
        let untracked: Vec<&str> = dirty_lines
            .iter()
            .copied()
            .filter(|l| l.starts_with("?? "))
            .collect();
        if !untracked.is_empty() {
            let mut block = String::from("Untracked files:\n");
            for line in untracked.iter().take(20) {
                block.push_str(line);
                block.push('\n');
                if let Some(rel) = line.strip_prefix("?? ").map(str::trim) {
                    if !is_safe_untracked_rel(rel) || is_sensitive_rel_path(rel) {
                        block.push_str(&format!("+++ b/{rel} (preview omitted)\n"));
                    } else if let Some(bytes) = read_regular_file_bounded(wt_root, rel, 2048) {
                        let snippet = String::from_utf8_lossy(&bytes);
                        block.push_str(&format!("+++ b/{rel}\n"));
                        for content_line in snippet.lines().take(40) {
                            block.push('+');
                            block.push_str(content_line);
                            block.push('\n');
                        }
                    }
                }
            }
            sections.push(block);
        }
    }

    // Keep reference to worktree::WORKTREES_DIR used for sanity checks in tests.
    let _ = worktree::WORKTREES_DIR;

    WorktreeChanges {
        ahead_commits,
        dirty_files,
        diff_text: sections.join("\n"),
    }
}

fn is_safe_untracked_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    path.components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn is_sensitive_rel_path(rel: &str) -> bool {
    let path = Path::new(rel);
    for comp in path.components() {
        if let std::path::Component::Normal(seg) = comp {
            let low = seg.to_string_lossy().to_ascii_lowercase();
            if matches!(
                low.as_str(),
                ".codex" | ".claude" | ".gemini" | ".ssh" | ".aws" | ".gnupg" | "store.json"
            ) {
                return true;
            }
        }
    }
    let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else {
        return true;
    };
    file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".pfx")
        || file_name == "id_rsa"
        || file_name == "id_ed25519"
}

#[cfg(unix)]
pub(crate) fn unix_open_nofollow_nonblock_flags() -> i32 {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // O_NOFOLLOW (0x0100) | O_NONBLOCK (0x0004)
        0x0100 | 0x0004
    }
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    {
        // Linux ARM/AArch64/PowerPC: O_NOFOLLOW (0o100000) | O_NONBLOCK (0o4000)
        0o100000 | 0o4000
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    {
        0x20000 | 0x0080
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    {
        0x20000 | 0x4000
    }
    #[cfg(all(
        target_os = "linux",
        not(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        ))
    ))]
    {
        // Linux x86/x86_64/RISC-V/s390x/generic: O_NOFOLLOW (0o400000) | O_NONBLOCK (0o4000)
        0o400000 | 0o4000
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux"
    )))]
    {
        0
    }
}

fn read_regular_file_bounded(wt_root: &Path, rel: &str, max_bytes: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    if !is_safe_untracked_rel(rel) || is_sensitive_rel_path(rel) {
        return None;
    }
    let canon_root = wt_root.canonicalize().ok()?;
    let target = wt_root.join(rel);
    // Reject symlinks, FIFOs, sockets, device nodes, and directories BEFORE opening.
    let lmeta = std::fs::symlink_metadata(&target).ok()?;
    if !lmeta.file_type().is_file() {
        return None;
    }
    let canon_target = target.canonicalize().ok()?;
    if !canon_target.starts_with(&canon_root) {
        return None;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_open_nofollow_nonblock_flags());
    }
    let file = opts.open(&target).ok()?;
    let fmeta = file.metadata().ok()?;
    if !fmeta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (fmeta.dev(), fmeta.ino()) != (lmeta.dev(), lmeta.ino()) {
            return None;
        }
    }
    let mut out = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("nocap-bot-{prefix}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap_or(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn path_str(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }

        fn write_script(&self, name: &str, body: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, body).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
            p
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_req(provider: ProviderKind, cwd: String, prompt: &str) -> RunRequest {
        let mut bot = BotSpec::default();
        bot.id = "bot-test".to_owned();
        bot.name = "Test Bot".to_owned();
        bot.cwd = cwd;
        bot.prompt = prompt.to_owned();
        bot.permission_mode = BotPermissionMode::ReadOnly;
        RunRequest {
            bot,
            run_id: format!("run-{}", Uuid::new_v4()),
            trigger: BotRunTrigger::Manual,
            provider,
            account_id: Some("acc-1".to_owned()),
            account_label: Some("Primary".to_owned()),
            gate_snapshot: None,
        }
    }

    fn bins_with(script: PathBuf) -> RunnerBins {
        RunnerBins {
            codex: script.clone(),
            claude: script.clone(),
            agy: script,
        }
    }

    #[test]
    fn build_cli_invocation_zero_injection_and_modes() {
        let forbidden = [
            "--system-prompt",
            "--append-system-prompt",
            "--system",
            "--resume",
            "--conversation",
            "--dangerously-skip-permissions",
        ];

        // Codex ReadOnly
        let codex_ro = build_cli_invocation(
            ProviderKind::Codex,
            BotPermissionMode::ReadOnly,
            Some("gpt-5.4"),
            "/repo",
            "check tests",
        );
        assert_eq!(
            codex_ro,
            vec![
                "exec",
                "--ephemeral",
                "--color",
                "never",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "-C",
                "/repo",
                "-m",
                "gpt-5.4",
                "--",
                "check tests",
            ]
        );
        assert!(!codex_ro.iter().any(|a| forbidden.iter().any(|f| a.contains(f))));

        // Codex WorktreeWrite (no --skip-git-repo-check, workspace-write)
        let codex_wt = build_cli_invocation(
            ProviderKind::Codex,
            BotPermissionMode::WorktreeWrite,
            None,
            "/repo/.nocap-worktrees/slug",
            "fix lint",
        );
        assert!(codex_wt.contains(&"workspace-write".to_owned()));
        assert!(!codex_wt.contains(&"--skip-git-repo-check".to_owned()));
        assert!(!codex_wt.contains(&"-m".to_owned()));

        // Claude ReadOnly & WorktreeWrite
        let claude_ro = build_cli_invocation(
            ProviderKind::Claude,
            BotPermissionMode::ReadOnly,
            Some("claude-sonnet-4-5"),
            "/repo",
            "audit docs",
        );
        assert_eq!(
            claude_ro,
            vec![
                "-p",
                "--no-session-persistence",
                "--permission-mode",
                "plan",
                r#"--settings={"disableRemoteControl":true,"remoteControlAtStartup":false}"#,
                "--model=claude-sonnet-4-5",
                "--",
                "audit docs",
            ]
        );
        assert!(!claude_ro.iter().any(|a| forbidden.iter().any(|f| a.contains(f))));

        let claude_wt = build_cli_invocation(
            ProviderKind::Claude,
            BotPermissionMode::WorktreeWrite,
            None,
            "/repo",
            "apply patch",
        );
        assert!(claude_wt.contains(&"acceptEdits".to_owned()));
        assert!(!claude_wt.iter().any(|a| a.starts_with("--model=")));

        // Antigravity ReadOnly & WorktreeWrite
        let agy_ro = build_cli_invocation(
            ProviderKind::Antigravity,
            BotPermissionMode::ReadOnly,
            Some("gemini-4-neon-high"),
            "/repo",
            "summarize diff",
        );
        assert_eq!(
            agy_ro,
            vec![
                "-p",
                "--output-format",
                "text",
                "--mode",
                "plan",
                "--sandbox",
                "--model",
                "gemini-4-neon-high",
                "--",
                "summarize diff",
            ]
        );
        assert!(!agy_ro.iter().any(|a| forbidden.iter().any(|f| a.contains(f))));

        let agy_wt = build_cli_invocation(
            ProviderKind::Antigravity,
            BotPermissionMode::WorktreeWrite,
            Some("--inject-flag"), // flag-like model must be rejected
            "/repo",
            "edit readme",
        );
        assert!(agy_wt.contains(&"accept-edits".to_owned()));
        assert!(!agy_wt.contains(&"--sandbox".to_owned()));
        assert!(!agy_wt.contains(&"--model".to_owned()));
    }

    #[tokio::test]
    async fn execute_readonly_verifies_args_and_scrubs_provider_env() {
        let dir = TempDir::new("args-env");
        let script = dir.write_script(
            "mock-cli.sh",
            r#"#!/bin/sh
printf 'ARGS:%s\n' "$*"
printf 'OPENAI=%s|ANTHROPIC=%s|GEMINI=%s\n' "${OPENAI_API_KEY:-unset}" "${ANTHROPIC_API_KEY:-unset}" "${GEMINI_API_KEY:-unset}"
"#,
        );
        let bins = bins_with(script);
        let (_tx, rx) = watch::channel(false);

        let req = make_req(ProviderKind::Codex, dir.path_str(), "hello readonly");
        let exec = execute_bot_run(req, &bins, rx).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        assert_eq!(exec.record.exit_code, Some(0));
        assert!(!exec.transient_failure);
        assert!(exec.needs_you.is_none());
        assert!(exec.record.output_redacted.contains("--ephemeral"));
        assert!(exec.record.output_redacted.contains("--sandbox read-only"));
        assert!(exec.record.output_redacted.contains("hello readonly"));
        assert!(!exec.record.output_redacted.contains("--system-prompt"));
        assert!(exec.record.output_redacted.contains("OPENAI=unset"));
    }

    #[tokio::test]
    async fn execute_timeout_kills_entire_process_group() {
        let dir = TempDir::new("timeout-pgid");
        let child_pid_file = dir.path().join("grandchild.pid");
        let script = dir.write_script(
            "hang.sh",
            &format!(
                r#"#!/bin/sh
sleep 30 &
echo $! > "{}"
wait
"#,
                child_pid_file.display()
            ),
        );
        let bins = bins_with(script);
        let (_tx, rx) = watch::channel(false);

        let req = make_req(ProviderKind::Claude, dir.path_str(), "hang forever");
        let started = Instant::now();
        let exec =
            execute_bot_run_with_timeout(req, &bins, rx, Duration::from_millis(250)).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::TimedOut);
        assert!(exec.transient_failure);
        assert!(started.elapsed() < Duration::from_secs(5));

        #[cfg(unix)]
        if let Ok(pid_txt) = fs::read_to_string(&child_pid_file)
            && let Ok(gpid) = pid_txt.trim().parse::<i32>()
        {
            // Give the kernel a brief moment to reap the killed grandchild.
            tokio::time::sleep(Duration::from_millis(50)).await;
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            let alive = unsafe { kill(gpid, 0) } == 0;
            assert!(!alive, "grandchild process {gpid} survived pgid SIGKILL");
        }
    }

    #[tokio::test]
    async fn execute_cancellation_terminates_promptly() {
        let dir = TempDir::new("cancel");
        let script = dir.write_script("sleep.sh", "#!/bin/sh\nsleep 30\n");
        let bins = bins_with(script);
        let (tx, rx) = watch::channel(false);

        let req = make_req(ProviderKind::Antigravity, dir.path_str(), "slow run");
        let canceller = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = tx.send(true);
        });
        let started = Instant::now();
        let exec = execute_bot_run_with_timeout(req, &bins, rx, Duration::from_secs(10)).await;
        let _ = canceller.await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Cancelled);
        assert!(!exec.transient_failure);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn execute_truncates_output_at_max_output_bytes() {
        let dir = TempDir::new("truncate");
        let script = dir.write_script(
            "noisy.sh",
            r#"#!/bin/sh
i=0
while [ "$i" -lt 400 ]; do
  printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n'
  i=$((i + 1))
done
"#,
        );
        let bins = bins_with(script);
        let (_tx, rx) = watch::channel(false);

        let mut req = make_req(ProviderKind::Codex, dir.path_str(), "spam output");
        req.bot.max_output_bytes = 4096;
        let exec = execute_bot_run(req, &bins, rx).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        assert!(exec.record.output_redacted.len() <= 4096);
        assert!(exec.record.output_redacted.contains("[...output truncated...]"));
    }

    #[tokio::test]
    async fn execute_redacts_secrets_in_output_and_summary() {
        let dir = TempDir::new("redact");
        let script = dir.write_script(
            "secret.sh",
            r#"#!/bin/sh
echo "Leaked Anthropic key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456"
echo "Leaked AWS key: AKIAIOSFODNN7EXAMPLE"
echo "Leaked Bearer: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9_fake_secret_token_99"
"#,
        );
        let bins = bins_with(script);
        let (_tx, rx) = watch::channel(false);

        let req = make_req(ProviderKind::Claude, dir.path_str(), "check env");
        let exec = execute_bot_run(req, &bins, rx).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        assert!(exec.record.redactions_applied >= 3);
        for raw in [
            "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456",
            "AKIAIOSFODNN7EXAMPLE",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9_fake_secret_token_99",
        ] {
            assert!(!exec.record.output_redacted.contains(raw));
            assert!(!exec.record.summary.contains(raw));
        }
        assert!(exec.record.output_redacted.contains("[REDACTED_SECRET]"));
        assert!(exec.record.output_redacted.contains("[REDACTED_AWS_KEY]"));
        assert!(exec.record.output_redacted.contains("[REDACTED_TOKEN]"));
    }

    #[tokio::test]
    async fn execute_worktree_write_auto_removes_clean_and_preserves_dirty_with_needs_you() {
        let dir = TempDir::new("worktree");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(run_git_sync(&repo, &["init", "--quiet"]).is_some());
        fs::write(repo.join("README.md"), "initial\n").unwrap();
        assert!(run_git_sync(&repo, &["add", "."]).is_some());
        assert!(
            run_git_sync(
                &repo,
                &[
                    "-c",
                    "user.name=nocap-test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--quiet",
                    "--no-verify",
                    "-m",
                    "init",
                ],
            )
            .is_some()
        );

        // 1. Clean run -> auto-removes worktree, no NeedsYouItem.
        let noop_script = dir.write_script("noop.sh", "#!/bin/sh\necho 'all clean'\n");
        let mut req_clean = make_req(
            ProviderKind::Codex,
            repo.to_string_lossy().into_owned(),
            "check repo",
        );
        req_clean.bot.permission_mode = BotPermissionMode::WorktreeWrite;
        let (_tx, rx) = watch::channel(false);
        let exec_clean = execute_bot_run(req_clean, &bins_with(noop_script), rx.clone()).await;
        assert_eq!(exec_clean.record.outcome, BotRunOutcome::Success);
        assert!(exec_clean.record.worktree_path.is_none());
        assert!(exec_clean.record.worktree_branch.is_none());
        assert!(exec_clean.needs_you.is_none());

        // 2. Dirty run -> preserves worktree, redacts diff secrets, emits NeedsYouItem (24h TTL).
        let edit_script = dir.write_script(
            "edit.sh",
            r#"#!/bin/sh
echo "updated with sk-proj-abcdefghijklmnopqrstuvwxyz987654321" >> README.md
echo "done editing"
"#,
        );
        let mut req_dirty = make_req(
            ProviderKind::Claude,
            repo.to_string_lossy().into_owned(),
            "edit readme",
        );
        req_dirty.bot.permission_mode = BotPermissionMode::WorktreeWrite;
        let exec_dirty = execute_bot_run(req_dirty, &bins_with(edit_script), rx).await;
        assert_eq!(exec_dirty.record.outcome, BotRunOutcome::NeedsYou);
        assert!(exec_dirty.record.worktree_path.is_some());
        assert!(exec_dirty.record.worktree_branch.is_some());
        let item = exec_dirty.needs_you.expect("expected NeedsYouItem");
        assert_eq!(exec_dirty.record.needs_you_id.as_deref(), Some(item.id.as_str()));
        assert_eq!(item.status, NeedsYouStatus::Pending);
        let action_ids: Vec<&str> = item.suggested_actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(action_ids, vec!["merge_worktree", "discard_worktree", "dismiss"]);
        let ttl_hours = (item.expires_at.unwrap() - item.created_at).num_hours();
        assert_eq!(ttl_hours, NEEDS_YOU_TTL_HOURS);
        let diff = exec_dirty.record.diff_redacted.as_deref().unwrap_or("");
        assert!(!diff.contains("sk-proj-abcdefghijklmnopqrstuvwxyz987654321"));
        assert!(diff.contains("[REDACTED_SECRET]"));
        assert!(item
            .diff_preview
            .as_deref()
            .is_some_and(|d| !d.contains("sk-proj-abcdefghijklmnopqrstuvwxyz987654321")));

        // Primary checkout remained untouched!
        assert_eq!(fs::read_to_string(repo.join("README.md")).unwrap(), "initial\n");

        // Clean up preserved worktree before TempDir drops.
        if let Some(wt) = exec_dirty.record.worktree_path.as_deref() {
            let _ = remove_worktree(wt);
        }
    }

    #[test]
    fn untracked_symlinks_and_sensitive_files_are_never_read_into_diff() {
        let dir = TempDir::new("untracked-safety");
        let outside = dir.path().join("outside_secret.txt");
        fs::write(&outside, "TOP_SECRET_OUTSIDE_CONTENT\n").unwrap();

        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(run_git_sync(&repo, &["init", "--quiet"]).is_some());
        fs::write(repo.join("README.md"), "base\n").unwrap();
        assert!(run_git_sync(&repo, &["add", "."]).is_some());
        assert!(
            run_git_sync(
                &repo,
                &[
                    "-c",
                    "user.name=nocap-test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--quiet",
                    "--no-verify",
                    "-m",
                    "init",
                ],
            )
            .is_some()
        );
        let head = git_rev_parse_head(&repo).unwrap();

        // Passing a standalone `.git/` directory instead of a linked worktree gitfile must trigger the safety sentinel.
        let non_wt_changes = inspect_worktree_changes(&repo, &head);
        assert!(
            non_wt_changes
                .diff_text
                .contains("worktree .git metadata modified"),
            "standalone .git directory must trigger safety sentinel: {}",
            non_wt_changes.diff_text
        );

        // Create a real linked git worktree (where `.git` is a regular gitfile).
        let wt = dir.path().join("wt");
        assert!(
            run_git_sync(
                &repo,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "-b",
                    "nocap/wt-test",
                    wt.to_str().unwrap(),
                ],
            )
            .is_some()
        );

        // Untracked sensitive files, FIFO, & symlink pointing outside worktree
        fs::write(wt.join(".env"), "DB_PASSWORD=super_secret_env\n").unwrap();
        fs::write(wt.join("cert.pem"), "PEM_PRIVATE_DATA\n").unwrap();
        fs::write(wt.join("notes.txt"), "safe_note_line\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, wt.join("escape_link.txt")).unwrap();
            let fifo_path = wt.join("trap_pipe.txt");
            let _ = std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo_path)
                .status();
            if fifo_path.exists() {
                assert!(read_regular_file_bounded(&wt, "trap_pipe.txt", 2048).is_none());
            }
        }

        let changes = inspect_worktree_changes(&wt, &head);
        assert!(changes.has_changes());
        assert!(!changes.diff_text.contains("TOP_SECRET_OUTSIDE_CONTENT"));
        assert!(!changes.diff_text.contains("super_secret_env"));
        assert!(!changes.diff_text.contains("PEM_PRIVATE_DATA"));
        assert!(changes.diff_text.contains("safe_note_line"));
        assert!(read_regular_file_bounded(&wt, "../outside_secret.txt", 2048).is_none());
        assert!(read_regular_file_bounded(&wt, "/etc/passwd", 2048).is_none());
    }

    #[tokio::test]
    async fn execute_rejects_relative_dash_and_sensitive_or_symlinked_cwd_before_spawning_cli() {
        let dir = TempDir::new("cwd-guard");
        let marker = dir.path().join("cli_ran.marker");
        let script = dir.write_script(
            "marker.sh",
            &format!("#!/bin/sh\ntouch \"{}\"\necho ran\n", marker.display()),
        );
        let bins = bins_with(script);

        // Synthetic nocap store directory (never touches real user store.json)
        let fake_store_dir = dir.path().join("fake-nocap-data");
        fs::create_dir_all(&fake_store_dir).unwrap();
        fs::write(fake_store_dir.join("store.json"), "{}").unwrap();
        fs::write(fake_store_dir.join("bots.json"), "{}").unwrap();

        #[cfg(unix)]
        let symlink_to_store = {
            let link = dir.path().join("innocent-repo-link");
            std::os::unix::fs::symlink(&fake_store_dir, &link).unwrap();
            link
        };

        let mut forbidden_cwds = vec![
            "relative/repo".to_owned(),
            ".".to_owned(),
            "..".to_owned(),
            "-o".to_owned(),
            "--help".to_owned(),
            "~/.ssh".to_owned(),
            "~/.ssh/keys".to_owned(),
            "~/.aws".to_owned(),
            "~/.gnupg".to_owned(),
            "~/Library/Application Support/nocap".to_owned(),
            fake_store_dir.to_string_lossy().into_owned(),
        ];
        #[cfg(unix)]
        forbidden_cwds.push(symlink_to_store.to_string_lossy().into_owned());

        for bad_cwd in forbidden_cwds {
            assert!(
                validate_and_canonicalize_bot_cwd(&bad_cwd, None).is_err(),
                "expected cwd '{bad_cwd}' to be rejected by validator"
            );
            let (_tx, rx) = watch::channel(false);
            let req = make_req(ProviderKind::Codex, bad_cwd.clone(), "echo hi");
            let exec = execute_bot_run(req, &bins, rx).await;
            assert_eq!(
                exec.record.outcome,
                BotRunOutcome::Failed,
                "expected Failed outcome for forbidden cwd '{bad_cwd}'"
            );
            assert!(
                !marker.exists(),
                "CLI must never be spawned for forbidden cwd '{bad_cwd}'"
            );
        }
    }
}
