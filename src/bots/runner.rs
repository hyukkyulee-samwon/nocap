use crate::bots::models::{
    BotPermissionMode, BotRunOutcome, BotRunRecord, BotRunTrigger, BotSpec, GateDecision,
    NEEDS_YOU_TTL_HOURS, NeedsYouAction, NeedsYouActionStyle, NeedsYouItem, NeedsYouStatus,
    QuotaTriggerMode,
};
use crate::harness::worktree::{self, create_worktree, remove_worktree_force};
use crate::models::ProviderKind;
use crate::vault::redact_secrets_in_text;
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use uuid::Uuid;

const CODEX_SCRUB_ENV: &[&str] = &["OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"];
const CLAUDE_SCRUB_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "GOOGLE_APPLICATION_CREDENTIALS",
];
const AGY_SCRUB_ENV: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

const CLAUDE_BOT_SETTINGS: &str =
    r#"{"disableRemoteControl":true,"remoteControlAtStartup":false}"#;
const AGY_BOT_SETTINGS_READ_ONLY: &str =
    r#"{"showHeadlessSessions":false,"permissions":{"deny":["write_file(*)"]}}"#;
const AGY_BOT_SETTINGS_WORKTREE: &str =
    r#"{"showHeadlessSessions":false}"#;
const MAX_SUMMARY_CHARS: usize = 280;
const MAX_DIFF_STORED_BYTES: usize = 32_768;
const MAX_DIFF_PREVIEW_BYTES: usize = 4_096;
const TRUNCATION_NOTICE: &str = "\n[...output truncated...]";
const STDERR_HEADER: &str = "\n--- stderr ---\n";
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const GIT_QUERY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct RunnerBins {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub agy: PathBuf,
}

impl Default for RunnerBins {
    fn default() -> Self {
        let dirs = candidate_cli_dirs(None);
        let lookup = |name: &str| resolve_cli_binary(Path::new(name), &dirs).unwrap_or_else(|| PathBuf::from(name));
        Self {
            codex: lookup("codex"),
            claude: lookup("claude"),
            agy: lookup("agy"),
        }
    }
}

struct ResolvedCli {
    bin: PathBuf,
    path: Option<std::ffi::OsString>,
    login_env: &'static std::collections::HashMap<String, String>,
}

impl RunnerBins {
    pub fn bin_for(&self, provider: ProviderKind) -> &Path {
        match provider {
            ProviderKind::Codex => &self.codex,
            ProviderKind::Claude => &self.claude,
            ProviderKind::Antigravity => &self.agy,
        }
    }

    async fn resolve_for(&self, provider: ProviderKind) -> Option<ResolvedCli> {
        let bin = self.bin_for(provider).to_owned();
        tokio::task::spawn_blocking(move || {
            let login_env = crate::harness::login_shell_env();
            let dirs = candidate_cli_dirs(login_env.get("PATH").map(String::as_str));
            Some(ResolvedCli {
                bin: resolve_cli_binary(&bin, &dirs)?,
                path: std::env::join_paths(dirs).ok(),
                login_env,
            })
        }).await.ok().flatten()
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
        ProviderKind::Codex => CODEX_SCRUB_ENV,
        ProviderKind::Claude => CLAUDE_SCRUB_ENV,
        ProviderKind::Antigravity => AGY_SCRUB_ENV,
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
            let agy_settings = match mode {
                BotPermissionMode::ReadOnly => AGY_BOT_SETTINGS_READ_ONLY,
                BotPermissionMode::WorktreeWrite => AGY_BOT_SETTINGS_WORKTREE,
            };
            let mut args = vec![
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--mode".to_owned(),
                "auto".to_owned(),
                "--sandbox".to_owned(),
                format!("--settings={agy_settings}"),
            ];
            if let Some(m) = model {
                args.push("--model".to_owned());
                args.push(m.to_owned());
            }
            // `agy`'s Go flag parser consumes the argument immediately following `-p` as its
            // string value (including leading-dash prompts), leaving `prompt` as the final argv item.
            args.push("-p".to_owned());
            args.push(prompt.to_owned());
            args
        }
    }
}

/// Whether the bot's trigger requires billing API credit through nocap's local proxy.
pub(crate) fn requires_api_credit_proxy(bot: &BotSpec) -> bool {
    matches!(bot.gate.trigger, QuotaTriggerMode::ExpiringApiCredit { .. })
}

#[cfg(test)]
pub async fn execute_bot_run(
    req: RunRequest,
    bins: &RunnerBins,
    cancel_rx: watch::Receiver<bool>,
) -> RunExecution {
    let timeout = Duration::from_secs(req.bot.clamped_timeout_secs());
    execute_bot_run_inner(req, bins, cancel_rx, timeout, None, None).await
}

#[cfg(test)]
pub async fn execute_bot_run_with_timeout(
    req: RunRequest,
    bins: &RunnerBins,
    cancel_rx: watch::Receiver<bool>,
    timeout_dur: Duration,
) -> RunExecution {
    execute_bot_run_inner(req, bins, cancel_rx, timeout_dur, None, None).await
}

#[cfg(test)]
#[allow(dead_code)]
pub async fn execute_bot_run_with_proxy_token(
    req: RunRequest,
    bins: &RunnerBins,
    cancel_rx: watch::Receiver<bool>,
    api_proxy_token: Option<String>,
) -> RunExecution {
    let timeout = Duration::from_secs(req.bot.clamped_timeout_secs());
    let grant = api_proxy_token
        .as_deref()
        .and_then(|t| crate::api_credits::mint_bot_run_token(t, "test-account"));
    execute_bot_run_inner(req, bins, cancel_rx, timeout, grant, None).await
}

type ProxyEnv = (String, Vec<(&'static str, String)>);

/// Resolves the proxy environment for an `ExpiringApiCredit` run, or why it must not run at all.
fn api_credit_proxy_env(
    provider: ProviderKind,
    api_proxy_token: Option<&str>,
) -> Result<ProxyEnv, String> {
    const REFUSAL: &str = "refusing to silently burn subscription CLI quota";
    if provider == ProviderKind::Antigravity {
        return Err(format!(
            "API credit runs are not supported for {}; {REFUSAL}.",
            provider.display_name()
        ));
    }
    let Some(token) = api_proxy_token
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
    else {
        return Err(format!(
            "API credit proxy token is unavailable; {REFUSAL}."
        ));
    };
    let base = format!("http://127.0.0.1:{}/v1", crate::api_credits::server_port());
    let env = match provider {
        ProviderKind::Claude => vec![
            ("ANTHROPIC_BASE_URL", format!("{base}/anthropic")),
            ("ANTHROPIC_API_KEY", token.to_owned()),
        ],
        // `CODEX_API_KEY` outranks a stored ChatGPT login in `codex exec`.
        _ => vec![
            ("OPENAI_BASE_URL", base),
            ("OPENAI_API_KEY", token.to_owned()),
            ("CODEX_API_KEY", token.to_owned()),
        ],
    };
    Ok((token.to_owned(), env))
}

/// Removes every occurrence of the proxy token, including one cut off by output truncation.
fn scrub_proxy_token(text: &str, token: Option<&str>) -> String {
    const MIN_PARTIAL: usize = 16;
    const REDACTED: &str = "[REDACTED]";
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return text.to_owned();
    };
    let mut out = text.replace(token, REDACTED);
    if let Some(len) = (MIN_PARTIAL..token.len())
        .rev()
        .find(|&len| out.ends_with(&token[..len]))
    {
        out.truncate(out.len() - len);
        out.push_str(REDACTED);
    }
    out
}

pub(super) async fn execute_bot_run_inner(
    req: RunRequest,
    bins: &RunnerBins,
    mut cancel_rx: watch::Receiver<bool>,
    timeout_dur: Duration,
    api_proxy_token: Option<crate::api_credits::BotRunToken>,
    manager: Option<&super::BotManagerInner>,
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

    // API credit runs either go through the local proxy or do not run at all.
    let (proxy_token, proxy_env) = if requires_api_credit_proxy(&req.bot) {
        match api_credit_proxy_env(req.provider, api_proxy_token.as_ref().map(|t| t.as_str())) {
            Ok((token, env)) => (Some(token), env),
            Err(reason) => {
                return finish_early(
                    &req,
                    started_at,
                    started_mono,
                    BotRunOutcome::Failed,
                    reason,
                    false,
                );
            }
        }
    } else {
        (None, Vec::new())
    };

    let extra_store_dir = manager.and_then(super::BotManagerInner::extra_store_dir);
    let canon_cwd = match validate_and_canonicalize_bot_cwd(&req.bot.cwd, extra_store_dir) {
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

    let Some(cli) = bins.resolve_for(req.provider).await else {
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
            let Some(expected_gitfile) = capture_worktree_gitfile(Path::new(&wt_root)) else {
                let _ = remove_worktree_force(&wt_root);
                return Err("worktree_gitfile_invalid".to_owned());
            };
            let Some(base_head) = git_rev_parse_head(Path::new(&wt_root)) else {
                let _ = remove_worktree_force(&wt_root);
                return Err("worktree_head_unknown".to_owned());
            };
            Ok::<_, String>((wt, wt_root, base_head, expected_gitfile))
        })
        .await;
        match created {
            Ok(Ok((wt, wt_root, base_head, expected_gitfile))) => Some(WorktreeContext {
                exec_cwd: wt.path,
                wt_root,
                branch: wt.branch,
                base_head,
                expected_gitfile,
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

    let project = canon_cwd.file_name().and_then(|s| s.to_str());
    if let (Some(manager), Some(wt)) = (manager, &worktree_ctx)
        && let Err(err) = manager.record_active_worktree(&req, &wt.wt_root, &wt.expected_gitfile, project).await
    {
        cleanup_worktree_verified_async(wt.wt_root.clone(), Some(wt.expected_gitfile.clone())).await;
        return finish_early(
            &req, started_at, started_mono, BotRunOutcome::Failed,
            format!("Cannot persist active worktree: {err}"), true,
        );
    }

    let effective_cwd = worktree_ctx
        .as_ref()
        .map_or(cwd_str.as_str(), |wt| wt.exec_cwd.as_str());
    let mut args = build_cli_invocation(
        req.provider,
        req.bot.permission_mode,
        req.bot.model.as_deref(),
        effective_cwd,
        &req.bot.prompt,
    );

    let is_real_agy_bin = req.provider == ProviderKind::Antigravity
        && cli.bin.file_name().is_some_and(|n| n == "agy");
    let use_macos_agy_seatbelt = cfg!(target_os = "macos")
        && is_real_agy_bin
        && req.bot.permission_mode == BotPermissionMode::ReadOnly
        && Path::new("/usr/bin/sandbox-exec").is_file();

    let mut cmd = if use_macos_agy_seatbelt {
        // Run `agy` with an embedded server inside an XNU kernel Seatbelt profile that physically
        // denies `file-write*` on the workspace (`EPERM`), allowing fast read-only shell tools
        // (`rg`, `find`, `git log`) without hitting headless tool-confirmation deadlocks.
        args.retain(|a| a != "--sandbox");
        let profile = build_macos_agy_readonly_seatbelt(&canon_cwd, extra_store_dir, &home_dirs());
        let mut sb = Command::new("/usr/bin/sandbox-exec");
        sb.arg("-p").arg(profile).arg(&cli.bin);
        sb.args(["--no-server", "--dangerously-skip-permissions"]);
        sb
    } else {
        Command::new(&cli.bin)
    };
    if is_real_agy_bin && timeout_dur >= Duration::from_secs(5) {
        cmd.arg(format!("--print-timeout={}s", timeout_dur.as_secs()));
    }
    // Override a custom config.toml provider as well as the environment.
    if let Some((_, url)) = proxy_env.iter().find(|(key, _)| *key == "OPENAI_BASE_URL") {
        cmd.args(["-c", r#"model_provider="openai""#, "-c"])
            .arg(format!(r#"openai_base_url="{url}""#));
    }
    cmd.args(&args)
        .current_dir(effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(path) = cli.path {
        cmd.env("PATH", path);
    }
    for (key, value) in cli.login_env {
        if key != "PATH" && std::env::var_os(key).is_none() {
            cmd.env(key, value);
        }
    }
    cmd.env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    for var in scrubbed_env_vars(req.provider) {
        cmd.env_remove(var);
    }
    cmd.envs(proxy_env);
    #[cfg(unix)]
    cmd.process_group(0);

    let subscription = manager.filter(|_| !requires_api_credit_proxy(&req.bot));
    // Worktree creation and persistence can outlast a local account switch.
    if let Some(manager) = subscription && !manager.principal_still_matches(&req).await
    {
        if let Some(wt) = worktree_ctx {
            cleanup_worktree_verified_async(wt.wt_root, Some(wt.expected_gitfile)).await;
        }
        return finish_early(
            &req, started_at, started_mono, BotRunOutcome::Failed,
            "Local CLI quota or login changed before launch. Run the gate again.".to_owned(), false,
        );
    }
    let spawn_result = cmd.spawn();
    let mut child = match spawn_result {
        Ok(c) => c,
        Err(err) => {
            if let Some(wt) = worktree_ctx {
                cleanup_worktree_verified_async(wt.wt_root, Some(wt.expected_gitfile)).await;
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
    // One capture per stream, so noisy stderr cannot push out the answer on stdout.
    let stdout_capture = Arc::new(StreamCapture::new(max_output_bytes));
    let stderr_capture = Arc::new(StreamCapture::new(max_output_bytes));

    let agy_print_timed_out = Arc::new(AtomicBool::new(false));
    let agy_headless_denied = Arc::new(AtomicBool::new(false));
    let is_antigravity = req.provider == ProviderKind::Antigravity;

    let stdout_task = tokio::spawn({
        let capture = Arc::clone(&stdout_capture);
        let err_capture = Arc::clone(&stderr_capture);
        let timed_out_flag = Arc::clone(&agy_print_timed_out);
        let denied_flag = Arc::clone(&agy_headless_denied);
        async move {
            if let Some(pipe) = stdout_pipe {
                if is_antigravity {
                    read_agy_stream_json(pipe, capture, err_capture, timed_out_flag, denied_flag).await;
                } else {
                    read_bounded_stream(pipe, capture).await;
                }
            }
        }
    });
    let stderr_task = tokio::spawn({
        let capture = Arc::clone(&stderr_capture);
        async move {
            if let Some(pipe) = stderr_pipe {
                read_bounded_stream(pipe, capture).await;
            }
        }
    });

    enum WaitResult {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Cancelled,
    }

    let outer_timeout = if is_real_agy_bin && timeout_dur >= Duration::from_secs(5) {
        timeout_dur.saturating_add(Duration::from_secs(3))
    } else {
        timeout_dur
    };
    let sleep = tokio::time::sleep(outer_timeout);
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

    let mut exit_signal: Option<i32> = None;
    let (mut outcome, exit_code, mut transient_failure) = match wait_res {
        WaitResult::Exited(Ok(status)) => {
            // Kill the entire process group immediately upon leader exit BEFORE pipe drains
            // so background descendants holding inherited stdout/stderr pipes cannot use up the
            // drain timeout and mark complete output as truncated.
            #[cfg(unix)]
            if let Some(guard) = pgid_guard.as_mut() {
                guard.kill_now();
            }
            let code = status.code();
            exit_signal = exit_status_signal(&status);
            if status.success() {
                (BotRunOutcome::Success, code, false)
            } else {
                // Something killed the CLI on purpose or it crashed; retrying on backoff won't help.
                (BotRunOutcome::Failed, code, exit_signal.is_none())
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
                cleanup_worktree_verified_async(wt.wt_root, Some(wt.expected_gitfile)).await;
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
            if let Some(guard) = pgid_guard.as_ref() {
                guard.terminate_now();
            }
            let grace = (timeout_dur / 4).min(Duration::from_millis(1200));
            if !grace.is_zero() {
                let _ = tokio::time::timeout(grace, child.wait()).await;
            }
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
    let drained = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, async {
        let _ = (&mut stdout_task).await;
        let _ = (&mut stderr_task).await;
    })
    .await
    .is_ok();
    // An aborted reader leaves what it had read so far in its capture.
    let stdout_hung = !drained && !stdout_task.is_finished();
    let stderr_hung = !drained && !stderr_task.is_finished();
    stdout_task.abort();
    stderr_task.abort();
    #[cfg(unix)]
    if let Some(guard) = pgid_guard.as_mut() {
        guard.kill_now();
    }

    drop(api_proxy_token);
    let token = proxy_token.as_deref();
    // A pipe that a helper holds open without ever writing to it has lost nothing.
    let lost_output = |hung: bool, capture: &StreamCapture| {
        capture.truncated() || (hung && capture.seen.load(Ordering::Acquire) > 0)
    };
    let stdout_truncated = lost_output(stdout_hung, &stdout_capture);
    let stderr_truncated = lost_output(stderr_hung, &stderr_capture);
    let (stdout_text, stdout_hits) =
        redact_captured(&stdout_capture.take(), stdout_truncated, token);
    let (stderr_text, stderr_hits) =
        redact_captured(&stderr_capture.take(), stderr_truncated, token);
    // Every stdout byte counts toward the cost, including those the capture dropped.
    let stdout_total = stdout_capture.seen.load(Ordering::Acquire);
    let cli_consumed_quota = stdout_total > 0
        || matches!(outcome, BotRunOutcome::Success | BotRunOutcome::TimedOut);
    let est_cost_usd = cli_consumed_quota.then(|| {
        estimate_run_cost_usd(
            req.provider,
            req.bot.model.as_deref(),
            &req.bot.prompt,
            stdout_total,
        )
    });

    let output_redacted = combine_output(
        &stdout_text,
        &stderr_text,
        stdout_truncated || stderr_truncated,
        max_output_bytes,
    );
    let mut total_redactions = stdout_hits.saturating_add(stderr_hits) as usize;

    // `agy --print-timeout` exits on its own (code 3) right before our outer sleep expires.
    if req.provider == ProviderKind::Antigravity
        && matches!(outcome, BotRunOutcome::Failed | BotRunOutcome::Success)
        && (agy_print_timed_out.load(Ordering::Acquire)
            || stderr_text.contains("print timeout after ")
            || stderr_text.contains("\"reason\":\"print_timeout\""))
    {
        outcome = BotRunOutcome::TimedOut;
        transient_failure = true;
    }

    // `agy -p` exits 0 when headless mode auto-denies an unpromptable tool permission and produces no output.
    if req.provider == ProviderKind::Antigravity
        && outcome == BotRunOutcome::Success
        && (agy_headless_denied.load(Ordering::Acquire)
            || output_redacted.trim_start().starts_with("agy: no output produced")
            || (stdout_text.trim().is_empty() && stderr_text.contains("agy: no output produced")))
    {
        outcome = BotRunOutcome::Failed;
        transient_failure = false;
    }

    if outcome == BotRunOutcome::Failed && let Some(m) = subscription && let Some(id) = &req.account_id
        && stderr_text.lines().any(subscription_limit_diagnostic) {
        m.host.report_login_limit(req.provider, id, req.bot.model.as_deref());
    }

    // Refine transient_failure for auth/config failures reported by the CLI. All of stderr counts,
    // even what the combined text had no room for.
    if outcome == BotRunOutcome::Failed
        && (looks_like_auth_or_config_error(&stderr_text)
            || looks_like_auth_or_config_error(&output_redacted))
    {
        transient_failure = false;
    }

    // Evaluate worktree changes and either auto-remove or preserve with NeedsYouItem.
    let mut final_worktree_path: Option<String> = None;
    let mut final_worktree_branch: Option<String> = None;
    let mut diff_redacted: Option<String> = None;
    let mut needs_you: Option<NeedsYouItem> = None;
    let mut worktree_failure_summary: Option<String> = None;

    if let Some(wt) = worktree_ctx {
        let wt_root = wt.wt_root.clone();
        let base_head = wt.base_head.clone();
        let expected_gitfile = wt.expected_gitfile.clone();
        let changes = tokio::task::spawn_blocking(move || {
            inspect_worktree_changes_verified(
                Path::new(&wt_root),
                &base_head,
                Some(expected_gitfile.as_str()),
            )
        })
        .await
        .unwrap_or_else(|_| WorktreeChanges::inspection_failed("worktree inspection task failed"));

        if changes.tampered {
            outcome = BotRunOutcome::Failed;
            transient_failure = false;
            let (redacted_diff, diff_hits) = redact_diff(&changes.diff_text, token);
            total_redactions = total_redactions.saturating_add(diff_hits as usize);
            diff_redacted = (!redacted_diff.is_empty()).then_some(redacted_diff);
            worktree_failure_summary = Some(
                "Worktree .git metadata was modified during run; worktree quarantined and removed."
                    .to_owned(),
            );
        } else if let Some(inspection_error) = &changes.inspection_error {
            // Whether the agent left edits behind is unknown, so neither claim changes nor destroy
            // them: git only removes the checkout if it can itself confirm there is nothing to lose.
            outcome = BotRunOutcome::Failed;
            transient_failure = false;
            let wt_root = wt.wt_root.clone();
            let expected_gitfile = wt.expected_gitfile.clone();
            let removal = tokio::task::spawn_blocking(move || {
                remove_verified_worktree_if_clean(&wt_root, Some(&expected_gitfile))
            })
            .await
            .unwrap_or(CleanWorktreeRemoval::Preserved);
            let disposition = match removal {
                CleanWorktreeRemoval::Removed => "worktree removed".to_owned(),
                CleanWorktreeRemoval::BranchKept => {
                    final_worktree_branch = wt.branch.clone();
                    format!(
                        "unmerged commits kept on branch {}",
                        wt.branch.as_deref().unwrap_or("nocap/*")
                    )
                }
                CleanWorktreeRemoval::Preserved => {
                    final_worktree_path = Some(wt.wt_root.clone());
                    final_worktree_branch = wt.branch.clone();
                    format!("possible edits preserved at {}", wt.wt_root)
                }
            };
            let cli_note = exit_signal
                .map(|sig| format!("CLI terminated by {}; ", signal_name(sig)))
                .unwrap_or_default();
            worktree_failure_summary = Some(format!(
                "{cli_note}Worktree inspection failed: {inspection_error}; {disposition}."
            ));
        } else if changes.has_changes() {
            let (redacted_diff, diff_hits) = redact_diff(&changes.diff_text, token);
            total_redactions = total_redactions.saturating_add(diff_hits as usize);

            let preview = if redacted_diff.is_empty() {
                None
            } else {
                Some(truncate_utf8_with_notice(&redacted_diff, MAX_DIFF_PREVIEW_BYTES, false))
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
                exit_signal,
                timeout_dur.as_secs(),
            );
            let (item_summary, sum_hits) = redact_secrets_in_text(&change_summary);
            total_redactions = total_redactions.saturating_add(sum_hits as usize);

            let item = NeedsYouItem {
                id: item_id,
                bot_id: req.bot.id.clone(),
                bot_name: req.bot.name.clone(),
                project: project.map(str::to_owned),
                run_id: req.run_id.clone(),
                provider: req.provider,
                status: NeedsYouStatus::Pending,
                title: format!("{} — Review worktree changes", req.bot.name),
                summary: item_summary,
                diff_preview: preview,
                worktree_branch: wt.branch.clone(),
                worktree_path: Some(wt.wt_root.clone()),
                expected_gitfile: Some(wt.expected_gitfile.clone()),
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
        } else {
            // Zero changes and zero commits (both git queries succeeded): auto-remove cleanly.
            cleanup_worktree_verified_async(wt.wt_root, Some(wt.expected_gitfile)).await;
        }
    }

    let raw_summary = if let Some(failure_msg) = worktree_failure_summary {
        failure_msg
    } else if let Some(item) = &needs_you {
        item.summary.clone()
    } else {
        build_run_summary(
            outcome,
            exit_code,
            exit_signal,
            timeout_dur.as_secs(),
            &output_redacted,
        )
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
        est_cost_usd,
        needs_you_id,
        gate_decision: req.gate_snapshot,
    };

    RunExecution {
        record,
        needs_you,
        transient_failure,
    }
}

/// Result recorded for a run whose task panicked.
pub(crate) fn panicked_execution(
    req: &RunRequest,
    started_at: chrono::DateTime<Utc>,
    started_mono: Instant,
) -> RunExecution {
    finish_early(
        req,
        started_at,
        started_mono,
        BotRunOutcome::Failed,
        "Bot execution task panicked".to_owned(),
        false,
    )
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

pub(super) fn worktree_needs_you_actions() -> Vec<NeedsYouAction> {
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
            label_en: "Dismiss and delete".to_owned(),
            label_ko: "닫고 삭제".to_owned(),
            style: NeedsYouActionStyle::Danger,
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

/// Normalizes a bot's model name (blank becomes `None`) and rejects names the CLI could parse as a
/// flag or that carry control characters.
pub(crate) fn validate_bot_model(model: Option<&str>) -> Result<Option<String>, String> {
    let Some(trimmed) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    sanitize_model_arg(trimmed)
        .map(|m| Some(m.to_owned()))
        .ok_or_else(|| {
            "bot model must not start with '-' or contain control characters".to_owned()
        })
}

const FORBIDDEN_CWD_MESSAGE: &str = "bot cwd cannot point to or enclose nocap data directory, ~/Library, or credential folders (~/.ssh, ~/.aws, ~/.gnupg, ~/.codex, ~/.claude, ~/.gemini, ~/.kube, ~/.docker, ~/.config)";
const TCC_CWD_MESSAGE: &str = "bot cwd cannot be a top-level personal folder (~/Desktop, ~/Documents, ~/Downloads, ~/Pictures, ~/Music, ~/Movies); pick a project folder inside it";

fn same_component(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    // The default macOS filesystem is case-insensitive, so `~/.SSH` is `~/.ssh`.
    a == b
        || (cfg!(target_os = "macos")
            && a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
}

// APFS firmlinks can expose the same home under two absolute prefixes.
fn cwd_components(path: &Path) -> impl Iterator<Item = std::path::Component<'_>> {
    let parts = path.components();
    #[cfg(target_os = "macos")]
    {
        let mut tail = parts.clone();
        if Path::new("/System/Volumes/Data").components()
            .all(|r| tail.next().is_some_and(|p| same_component(p, r)))
        {
            return Some(std::path::Component::RootDir).into_iter().chain(tail);
        }
    }
    None.into_iter().chain(parts)
}

/// `path` equals `root` or lies inside it.
fn path_is_within(path: &Path, root: &Path) -> bool {
    let mut comps = cwd_components(path);
    cwd_components(root)
        .all(|r| comps.next().is_some_and(|p| same_component(p, r)))
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    !a.as_os_str().is_empty()
        && !b.as_os_str().is_empty()
        && (path_is_within(a, b) || path_is_within(b, a))
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    path_is_within(a, b) && path_is_within(b, a)
}

fn home_dirs() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = dirs::home_dir().into_iter().collect();
    if let Some(env_home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        && !homes.contains(&env_home)
    {
        homes.push(env_home);
    }
    homes
}

/// Personal folders that are only off limits themselves; projects inside them are fine.
fn exact_forbidden_bot_cwds() -> Vec<PathBuf> {
    home_dirs()
        .iter()
        .flat_map(|home| {
            [
                "Desktop",
                "Documents",
                "Downloads",
                "Pictures",
                "Music",
                "Movies",
            ]
            .map(|name| home.join(name))
        })
        .collect()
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
    for home in home_dirs() {
        roots.extend(
            [
                ".ssh", ".aws", ".gnupg", ".codex", ".claude", ".gemini", ".kube", ".docker",
                ".config", "Library",
            ]
            .map(|name| home.join(name)),
        );
    }
    if let Some(extra) = extra_store_dir {
        roots.push(extra.to_path_buf());
    }
    roots
}

/// Validates that `raw_cwd` is an absolute path (`/` or `~` / `~/...`), canonicalizes it on disk,
/// ensures it is an existing directory, and rejects paths equal to or inside `nocap`'s `data_dir`
/// (`store.json` parent), `~/Library`, or a credential directory (`~/.ssh`, `~/.codex`, ...), as
/// well as the bare top-level personal folders macOS guards behind TCC prompts.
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
    let exact_forbidden = exact_forbidden_bot_cwds();
    if forbidden_roots
        .iter()
        .any(|root| paths_overlap(&cleaned_expanded, &lexical_clean_path(root)))
    {
        return Err(FORBIDDEN_CWD_MESSAGE.to_owned());
    }
    if exact_forbidden
        .iter()
        .any(|dir| paths_equal(&cleaned_expanded, &lexical_clean_path(dir)))
    {
        return Err(TCC_CWD_MESSAGE.to_owned());
    }

    let canon_cwd = std::fs::canonicalize(&expanded)
        .map_err(|_| "bot cwd must be an existing directory".to_owned())?;
    if !canon_cwd.is_dir() {
        return Err("bot cwd must be a directory".to_owned());
    }

    if forbidden_roots
        .iter()
        .any(|root| paths_overlap(&canon_cwd, &canonicalize_with_existing_ancestor(root)))
    {
        return Err(FORBIDDEN_CWD_MESSAGE.to_owned());
    }
    if exact_forbidden
        .iter()
        .any(|dir| paths_equal(&canon_cwd, &canonicalize_with_existing_ancestor(dir)))
    {
        return Err(TCC_CWD_MESSAGE.to_owned());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = |path: &Path| std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
        let ancestors: Vec<_> = canon_cwd.ancestors().filter_map(identity).collect();
        if forbidden_roots.iter().filter_map(|root| identity(root)).any(|id| ancestors.contains(&id)) {
            return Err(FORBIDDEN_CWD_MESSAGE.to_owned());
        }
        // Exact-only folders must still allow project subdirectories.
        if let Some(cwd) = ancestors.first()
            && exact_forbidden.iter().filter_map(|dir| identity(dir)).any(|id| id == *cwd)
        {
            return Err(TCC_CWD_MESSAGE.to_owned());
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

fn candidate_cli_dirs(login_path: Option<&str>) -> Vec<PathBuf> {
    merged_cli_dirs(std::env::var_os("PATH").as_deref(), dirs::home_dir().as_deref(), login_path)
}

fn merged_cli_dirs(process_path: Option<&std::ffi::OsStr>, home: Option<&Path>, login_path: Option<&str>) -> Vec<PathBuf> {
    let mut dirs_list = Vec::new();
    let mut append = |dir: PathBuf| {
        if dir.is_absolute() && !dirs_list.contains(&dir) {
            dirs_list.push(dir);
        }
    };
    if let Some(path) = process_path {
        std::env::split_paths(path).for_each(&mut append);
    }
    if let Some(home) = home {
        for rel in [".local/bin", ".bun/bin", ".npm-global/bin", ".cargo/bin"] {
            append(home.join(rel));
        }
    }
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        append(PathBuf::from(sys));
    }
    if let Some(path) = login_path {
        std::env::split_paths(path).for_each(append);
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

fn resolve_cli_binary(bin: &Path, dirs: &[PathBuf]) -> Option<PathBuf> {
    if bin.components().count() > 1 {
        return is_executable_file(bin).then(|| bin.to_owned());
    }
    dirs.iter()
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

    fn terminate_now(&self) {
        if self.armed && self.pgid > 0 {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            unsafe {
                kill(-self.pgid, 15);
            }
        }
    }

    fn kill_now(&mut self) {
        if self.pgid > 0 {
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
        if self.armed {
            self.kill_now();
        }
    }
}

fn seatbelt_escape(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// XNU Seatbelt profile for `Antigravity` (`agy`) read-only bot runs: denies `file-write*`
/// everywhere by default (`~/.ssh`, `~/.codex`, `~/.claude`, `~/Library/Application Support/nocap`,
/// and the entire disk), allowing writes strictly to transient temp directories and `agy` CLI's own
/// runtime state/keychain paths, then explicitly re-denying `canon_cwd` and `extra_store_dir`
/// (in case either lives under `/private/tmp`).
///
/// Reads stay open except for credentials `agy` never needs (its own login is in `~/.gemini` or the
/// Keychain): SSH, AWS and GnuPG keys, and nocap's account store.
fn build_macos_agy_readonly_seatbelt(
    canon_cwd: &Path,
    extra_store_dir: Option<&Path>,
    homes: &[PathBuf],
) -> String {
    let mut profile = String::from(
        "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n  (subpath \"/dev\")\n  (subpath \"/private/tmp\")\n  (subpath \"/private/var/tmp\")\n  (subpath \"/private/var/folders\")",
    );
    for home in homes {
        let canon_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.clone());
        for rel in [".gemini/antigravity-cli", ".gemini/sandbox", "Library/Caches", "Library/Keychains"] {
            let p = seatbelt_escape(&canon_home.join(rel));
            profile.push_str(&format!("\n  (subpath \"{p}\")"));
        }
    }
    profile.push_str(")\n");
    let escaped_cwd = seatbelt_escape(canon_cwd);
    profile.push_str(&format!("(deny file-write* (subpath \"{escaped_cwd}\"))\n"));
    if let Some(extra) = extra_store_dir {
        let canon_extra = canonicalize_with_existing_ancestor(extra);
        if !canon_extra.as_os_str().is_empty() {
            let escaped = seatbelt_escape(&canon_extra);
            profile.push_str(&format!("(deny file-write* (subpath \"{escaped}\"))\n"));
            profile.push_str(&format!("(deny file-read* (subpath \"{escaped}\"))\n"));
        }
    }
    for home in homes {
        for rel in [
            ".ssh",
            ".aws",
            ".gnupg",
            "Library/Application Support/nocap",
            "Library/Application Support/token-radar",
        ] {
            // Seatbelt matches resolved paths, so a symlinked `~/.ssh` must be denied at its target.
            let p = seatbelt_escape(&canonicalize_with_existing_ancestor(&home.join(rel)));
            profile.push_str(&format!("(deny file-read* (subpath \"{p}\"))\n"));
        }
    }
    profile
}

/// Incremental NDJSON reader for `agy --output-format stream-json`: streams `agent_response`
/// prose deltas directly into `stdout_capture` (ignoring raw 64KB `tool_info.output` blobs),
/// preserves a compact progress trail if a run times out before emitting prose, and passes
/// plain-text lines through verbatim so mock shell scripts in tests work unchanged.
async fn read_agy_stream_json<R: AsyncRead + Unpin>(
    reader: R,
    stdout_capture: Arc<StreamCapture>,
    stderr_capture: Arc<StreamCapture>,
    timed_out_flag: Arc<AtomicBool>,
    denied_flag: Arc<AtomicBool>,
) {
    const MAX_LINE_BYTES: usize = 256 * 1024;
    const MAX_BREADCRUMBS: usize = 12;
    let mut lines = BufReader::new(reader);
    let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut saw_prose = false;
    let mut saw_plain_text = false;
    let mut breadcrumbs: VecDeque<String> = VecDeque::with_capacity(MAX_BREADCRUMBS);

    loop {
        line_buf.clear();
        let mut overflowed = false;
        loop {
            let available = match lines.fill_buf().await {
                Ok([]) => break,
                Ok(buf) => buf,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
                let take_len = nl_pos + 1;
                if !overflowed {
                    let room = MAX_LINE_BYTES.saturating_sub(line_buf.len());
                    if take_len <= room {
                        line_buf.extend_from_slice(&available[..take_len]);
                    } else {
                        overflowed = true;
                    }
                }
                lines.consume(take_len);
                break;
            }
            let len = available.len();
            if !overflowed {
                let room = MAX_LINE_BYTES.saturating_sub(line_buf.len());
                if len <= room {
                    line_buf.extend_from_slice(available);
                } else {
                    overflowed = true;
                }
            }
            lines.consume(len);
        }

        if line_buf.is_empty() && !overflowed {
            break;
        }
        if overflowed {
            continue;
        }

        let line = line_buf.strip_suffix(b"\n").unwrap_or(&line_buf);
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.is_empty() {
            // Blank lines between events mean nothing; inside plain text they separate paragraphs.
            if saw_plain_text {
                stdout_capture.push(&line_buf);
            }
            continue;
        }
        if trimmed.first().copied() != Some(b'{') {
            stdout_capture.push(&line_buf);
            saw_prose = true;
            saw_plain_text = true;
            continue;
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
            stdout_capture.push(&line_buf);
            saw_prose = true;
            saw_plain_text = true;
            continue;
        };
        let Some(event) = val.get("event").and_then(serde_json::Value::as_str) else {
            stdout_capture.push(&line_buf);
            saw_prose = true;
            saw_plain_text = true;
            continue;
        };

        match event {
            "step_update" => {
                if let Some(step) = val.get("step_update") {
                    let step_type = step.get("step_type").and_then(serde_json::Value::as_str).unwrap_or("");
                    if step_type == "agent_response" {
                        if let Some(delta) = step.get("text_delta").and_then(serde_json::Value::as_str)
                            && !delta.is_empty()
                        {
                            stdout_capture.push(delta.as_bytes());
                            saw_prose = true;
                        }
                    } else if step_type == "tool"
                        && step.get("state").and_then(serde_json::Value::as_str) == Some("ACTIVE")
                        && let Some(tool) = step.get("tool_name").and_then(serde_json::Value::as_str)
                    {
                        let idx = step.get("step_index").and_then(serde_json::Value::as_u64).unwrap_or(0);
                        if breadcrumbs.len() >= MAX_BREADCRUMBS {
                            breadcrumbs.pop_front();
                        }
                        breadcrumbs.push_back(format!("[step {idx}] {tool}"));
                    }
                }
            }
            "result" => {
                if let Some(res) = val.get("result") {
                    if !saw_prose
                        && let Some(resp) = res.get("response").and_then(serde_json::Value::as_str)
                        && !resp.trim().is_empty()
                    {
                        stdout_capture.push(resp.as_bytes());
                        if !resp.ends_with('\n') {
                            stdout_capture.push(b"\n");
                        }
                        saw_prose = true;
                    }
                    if res.get("finished_reason").and_then(serde_json::Value::as_str) == Some("print_timeout") {
                        timed_out_flag.store(true, Ordering::Release);
                    }
                    if let Some(err_str) = res.get("error").and_then(serde_json::Value::as_str)
                        && !err_str.trim().is_empty()
                    {
                        stderr_capture.push(err_str.as_bytes());
                        stderr_capture.push(b"\n");
                    }
                    if !saw_prose
                        && res
                            .get("denied_actions")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|arr| !arr.is_empty())
                    {
                        denied_flag.store(true, Ordering::Release);
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_prose && !breadcrumbs.is_empty() {
        let mut note = String::from("[Antigravity tool progress before exit]\n");
        for crumb in breadcrumbs {
            note.push_str(&crumb);
            note.push('\n');
        }
        stdout_capture.push(note.as_bytes());
    }
}

/// The first `cap` bytes of one CLI stream, readable even when its reader was aborted. Only the head is
/// kept: a tail could start inside a secret, which the redactor would then miss.
struct StreamCapture {
    cap: usize,
    /// Every byte the CLI wrote, kept or not.
    seen: AtomicUsize,
    buf: Mutex<Vec<u8>>,
}

impl StreamCapture {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            seen: AtomicUsize::new(0),
            buf: Mutex::new(Vec::new()),
        }
    }

    fn push(&self, chunk: &[u8]) {
        self.seen.fetch_add(chunk.len(), Ordering::AcqRel);
        let mut buf = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        let room = self.cap.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn truncated(&self) -> bool {
        self.seen.load(Ordering::Acquire) > self.cap
    }
}

#[inline]
async fn read_bounded_stream<R: AsyncRead + Unpin>(mut reader: R, capture: Arc<StreamCapture>) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => capture.push(&buf[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

/// Decodes and redacts one captured stream; also returns the number of redactions.
fn redact_captured(bytes: &[u8], truncated: bool, token: Option<&str>) -> (String, u64) {
    let decoded = String::from_utf8_lossy(bytes);
    let mut text: &str = &decoded;
    if truncated {
        // The cut can fall inside a character.
        text = text.trim_end_matches(char::REPLACEMENT_CHARACTER);
    }
    let (mut redacted, mut hits) = redact_secrets_in_text(&scrub_proxy_token(text, token));
    redact_unfinished_keys(&mut redacted, &mut hits, truncated);
    (redacted, hits)
}

/// Redacts all of a diff before cutting it to its stored size, so that cut never splits a secret.
fn redact_diff(raw: &str, token: Option<&str>) -> (String, u64) {
    let (mut redacted, mut hits) = redact_secrets_in_text(&scrub_proxy_token(raw, token));
    // git output over this size may already have lost its end, even if redaction made it fit again.
    let cut = raw.len() > MAX_DIFF_STORED_BYTES;
    redact_unfinished_keys(&mut redacted, &mut hits, cut);
    (truncate_utf8_with_notice(&redacted, MAX_DIFF_STORED_BYTES, cut), hits)
}

const KEY_BEGIN: &str = "-----BEGIN ";

/// The redactor only knows a private key by its END line, which a cut can take away. A header it left
/// behind is either the start of an unfinished key or a mere mention. When the end of `text` was `cut`
/// off, everything from the header on is dropped unless it clearly is a mention. Otherwise only the key
/// lines go: the previews of untracked files cut a key short in the middle of a diff.
fn redact_unfinished_keys(text: &mut String, hits: &mut u64, cut: bool) {
    const LABEL: &str = "PRIVATE KEY";
    const MARK: &str = "[REDACTED_PRIVATE_KEY]";
    let mut from = 0;
    while let Some(label) = text[from..].find(LABEL).map(|i| from + i) {
        let after = &text[label + LABEL.len()..];
        // PGP says "PRIVATE KEY BLOCK".
        let Some(body) = after.strip_prefix(" BLOCK").unwrap_or(after).strip_prefix("-----") else {
            from = label + LABEL.len();
            continue;
        };
        let body_at = text.len() - body.len();
        // An END line has the same label, and only cut text is worth a header that spans lines.
        let begin = text[from..label].rfind(KEY_BEGIN).map(|i| from + i).filter(|&i| {
            let header = &text[i..label];
            !header.contains("-----END ") && (cut || !header.contains('\n'))
        });
        let key = begin.and_then(|begin| {
            let end = if cut {
                (!is_header_mention(body)).then_some(text.len())
            } else {
                key_body_end(body).map(|n| body_at + n)
            };
            Some(begin..end?)
        });
        if let Some(key) = key {
            from = key.start + MARK.len();
            text.replace_range(key, MARK);
            *hits += 1;
        } else {
            from = body_at;
        }
    }
}

/// A line without its indentation and its diff or quote prefix.
fn unprefixed(line: &str) -> &str {
    line.trim().trim_start_matches([' ', '\t', '+', '-', '>'])
}

/// Whether a line can hold key data: a lone base64 word, or a long base64 run in quoted, numbered or
/// escaped text.
fn is_key_line(line: &str) -> bool {
    let b64 = |b: &u8| b.is_ascii_alphanumeric() || b"+/=".contains(b);
    let core = unprefixed(line).as_bytes();
    !core.is_empty() && (core.iter().all(b64) || line.as_bytes().split(|b| !b64(b)).any(|run| run.len() >= 16))
}

/// Whether the text after a header, up to the next one, is prose about keys. It has no key data then, and
/// it ends in a line of plain words, unlike a key cut too early to be recognized by its first line.
fn is_header_mention(body: &str) -> bool {
    let text = body.split(KEY_BEGIN).next().unwrap_or(body);
    let plain_word = |w: &&str| {
        w.contains(char::is_alphabetic) && !w.contains(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    !text.lines().any(is_key_line)
        && text
            .lines()
            .rfind(|l| l.contains(char::is_alphanumeric))
            .is_some_and(|l| l.split_whitespace().filter(plain_word).count() >= 3)
}

/// A line without its prefix, line number, opening quote and leading escaped line break.
fn key_text(line: &str) -> &str {
    let core = unprefixed(line);
    let rest = core.trim_start_matches(|c: char| c.is_ascii_digit());
    let text = rest.trim_start_matches([' ', '\t', ':', '|', '→']);
    // Digits right before other text are data, not a line number.
    let core = if rest.len() < core.len() && text.len() < rest.len() { text } else { core };
    core.trim_start_matches(['"', '\'', '`'])
        .trim_start_matches("\\r")
        .trim_start_matches("\\n")
}

/// Whether text is only punctuation and escapes, like the `\n" +` that ends a line of a quoted key.
fn is_filler(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).all(|word| word.len() <= 2)
}

/// The length of the base64 word a line consists of, apart from what closes its quote; otherwise 0.
fn key_word_len(core: &str) -> usize {
    let rest = core.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || "+/=".contains(c));
    if rest.is_empty() || (rest.starts_with(['\\', '"', '\'', '`', '<']) && is_filler(rest)) {
        core.len() - rest.len()
    } else {
        0
    }
}

/// Where the key lines right after a header end, or `None` if something else follows it.
fn key_body_end(body: &str) -> Option<usize> {
    // `strict` asks for a long lone word: after a header inside code, or after a blank line in the data.
    let (mut at, mut end, mut strict) = (0, None, false);
    for line in body.split_inclusive('\n') {
        // The next file of a diff. Its path can look like key data.
        if ["?? ", "+++ ", "--- ", "diff --git "].iter().any(|p| line.starts_with(p)) {
            break;
        }
        let core = key_text(line);
        let word = key_word_len(core);
        // Proc-Type:, DEK-Info: or Version: lines and a blank one can come before the data.
        let named = end.is_none()
            && core
                .split_once(": ")
                .is_some_and(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        let data = if strict { word >= 16 } else { word > 0 || is_key_line(line) };
        if data && !named {
            end = Some(at + line.trim_end().len());
            strict = false;
        } else if named || core.is_empty() || (end.is_none() && (at == 0 || strict) && is_filler(core)) {
            strict |= end.is_some() || (at == 0 && !line.trim().is_empty());
        } else {
            break;
        }
        at += line.len();
    }
    end
}

/// Joins both redacted streams into at most `max_output_bytes`, with one notice if anything was cut.
fn combine_output(stdout: &str, stderr: &str, truncated: bool, max_output_bytes: usize) -> String {
    let (mut out, mut err) = (stdout.trim_end(), stderr);
    if out.is_empty() || err.trim().is_empty() {
        let only = if !out.is_empty() {
            stdout
        } else if !err.trim().is_empty() {
            stderr
        } else {
            ""
        };
        return truncate_utf8_with_notice(only, max_output_bytes, truncated);
    }
    let cut = truncated || out.len() + STDERR_HEADER.len() + err.len() > max_output_bytes;
    if cut {
        // Stderr is sure of a quarter; beyond that it only gets what stdout leaves.
        let room = max_output_bytes.saturating_sub(STDERR_HEADER.len() + TRUNCATION_NOTICE.len());
        let reserved = err.len().min(max_output_bytes / 4);
        out = truncate_utf8_bytes(out, room.saturating_sub(reserved));
        err = truncate_utf8_bytes(err, room - out.len());
    }
    truncate_utf8_with_notice(&format!("{out}{STDERR_HEADER}{err}"), max_output_bytes, cut)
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
        .filter(|l| !l.is_empty() && *l != "--- stderr ---" && *l != TRUNCATION_NOTICE.trim())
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

/// Signal that terminated the process, if any.
pub(crate) fn exit_status_signal(status: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

pub(crate) fn signal_name(sig: i32) -> String {
    match sig {
        2 => "SIGINT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        11 => "SIGSEGV".to_owned(),
        15 => "SIGTERM".to_owned(),
        other => format!("signal {other}"),
    }
}

/// Cost of a finished CLI run, estimated from the prompt and total stdout size. The CLIs run in plain
/// text mode, so everything they print is model output and no number in it can be trusted as a bill.
/// Always finite and positive so daily spend caps make progress.
fn estimate_run_cost_usd(
    provider: ProviderKind,
    model: Option<&str>,
    prompt: &str,
    stdout_total_bytes: usize,
) -> f64 {
    let input = (prompt.len() as u64).div_ceil(4).max(1);
    let output = (stdout_total_bytes as u64).div_ceil(4);
    crate::analytics::estimate_cost_usd(
        provider, model.unwrap_or_default(), [input, output, 0, 0], 1.0, false,
    )
}

fn build_run_summary(
    outcome: BotRunOutcome,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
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
            let code_label = match (exit_signal, exit_code) {
                (Some(sig), _) => format!("terminated by {}", signal_name(sig)),
                (None, Some(code)) => format!("exit {code}"),
                (None, None) => "error".to_owned(),
            };
            if snippet.is_empty() {
                format!("CLI failed ({code_label}).")
            } else {
                format!("CLI failed ({code_label}): {snippet}")
            }
        }
        BotRunOutcome::SkippedByGate => "Skipped by quota gate.".to_owned(),
    }
}

fn subscription_limit_diagnostic(line: &str) -> bool {
    let line = line.trim().to_ascii_lowercase();
    ["error: usage limit", "error: you've hit your usage limit", "error: you've hit your session limit",
        "error: quota exceeded", "error: individual quota reached"].iter().any(|s| line.starts_with(s))
}

#[test]
fn only_cli_diagnostics_report_quota() {
    assert!(subscription_limit_diagnostic("ERROR: You've hit your usage limit."));
    assert!(!subscription_limit_diagnostic("tool output: ERROR: usage limit"));
    assert!(!subscription_limit_diagnostic("HTTP 429"));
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
    expected_gitfile: String,
}

#[derive(Debug, Clone)]
pub(crate) struct WorktreeChanges {
    pub(crate) ahead_commits: usize,
    pub(crate) dirty_files: usize,
    pub(crate) diff_text: String,
    pub(crate) tampered: bool,
    /// Why git could not tell whether the worktree changed; the counts are meaningless when set.
    pub(crate) inspection_error: Option<String>,
}

impl WorktreeChanges {
    pub(crate) fn has_changes(&self) -> bool {
        self.ahead_commits > 0 || self.dirty_files > 0
    }

    pub(crate) fn inspection_failed(error: impl Into<String>) -> Self {
        Self {
            ahead_commits: 0,
            dirty_files: 0,
            diff_text: String::new(),
            tampered: false,
            inspection_error: Some(error.into()),
        }
    }
}

fn build_worktree_change_summary(
    changes: &WorktreeChanges,
    output_redacted: &str,
    outcome: BotRunOutcome,
    exit_signal: Option<i32>,
    timeout_secs: u64,
) -> String {
    let how_it_failed = exit_signal.map_or_else(
        || "Exited with error and".to_owned(),
        |sig| format!("Terminated by {} with", signal_name(sig)),
    );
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
            "{how_it_failed} worktree changes ({} commit(s), {} uncommitted file(s))",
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

async fn cleanup_worktree_verified_async(wt_root: String, expected_gitfile: Option<String>) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = remove_verified_worktree_force(&wt_root, expected_gitfile.as_deref());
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

pub(crate) const GIT_DIFF_SENSITIVE_EXCLUDES: &[&str] = &[
    ":(top,exclude,glob,icase)**/.env*",
    ":(top,exclude,glob,icase)**/*.pem",
    ":(top,exclude,glob,icase)**/*.key",
    ":(top,exclude,glob,icase)**/*.p12",
    ":(top,exclude,glob,icase)**/*.pfx",
    ":(top,exclude,glob,icase)**/*.keystore",
    ":(top,exclude,glob,icase)**/*.jks",
    ":(top,exclude,glob,icase)**/id_rsa",
    ":(top,exclude,glob,icase)**/id_rsa.*",
    ":(top,exclude,glob,icase)**/id_dsa",
    ":(top,exclude,glob,icase)**/id_ecdsa",
    ":(top,exclude,glob,icase)**/id_ecdsa.*",
    ":(top,exclude,glob,icase)**/id_ed25519",
    ":(top,exclude,glob,icase)**/id_ed25519.*",
    ":(top,exclude,glob,icase)**/.netrc",
    ":(top,exclude,glob,icase)**/_netrc",
    ":(top,exclude,glob,icase)**/.npmrc",
    ":(top,exclude,glob,icase)**/.pypirc",
    ":(top,exclude,glob,icase)**/.git-credentials",
    ":(top,exclude,glob,icase)**/store.json",
    ":(top,exclude,glob,icase)**/bots.json",
    ":(top,exclude,glob,icase)**/bot_runs.json",
    ":(top,exclude,glob,icase)**/.codex/**",
    ":(top,exclude,glob,icase)**/.claude/**",
    ":(top,exclude,glob,icase)**/.gemini/**",
    ":(top,exclude,glob,icase)**/.ssh/**",
    ":(top,exclude,glob,icase)**/.aws/**",
    ":(top,exclude,glob,icase)**/.gnupg/**",
];

fn run_git_sync(dir: &Path, args: &[&str]) -> Option<String> {
    run_git_checked(dir, args).ok()
}

fn run_git_checked(dir: &Path, args: &[&str]) -> Result<String, String> {
    run_git_with_bin(Path::new(git_bin()), dir, args)
}

struct GitRunError {
    /// Another process was in the way; the same command can succeed a moment later.
    contended: bool,
    message: String,
}

/// The git command in `args`, behind any leading `-c <name=value>` pairs.
fn git_subcommand<'a>(mut args: &[&'a str]) -> &'a str {
    while let ["-c", _, rest @ ..] = args {
        args = rest;
    }
    args.first().copied().unwrap_or("command")
}

/// Runs a hardened git query, always reaping the child, and waits out locks that another git holds. The
/// error says how git failed (timeout, exit code, or terminating signal) without echoing any of its output.
pub(crate) fn run_git_with_bin(bin: &Path, dir: &Path, args: &[&str]) -> Result<String, String> {
    let verb = git_subcommand(args);
    worktree::retry_contended(
        || run_git_once(bin, dir, verb, args),
        // A merge that failed partway may not be safe to repeat.
        |e| e.contended && verb != "merge",
    )
    .map_err(|e| e.message)
}

fn bot_git_command(bin: &Path, dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(bin);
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
        // Background upkeep would hold locks and pipes after git itself is done.
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ])
    .arg("-C")
    .arg(dir)
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_OPTIONAL_LOCKS", "0")
    .env("LC_ALL", "C")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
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
    cmd
}

fn excludes_file_config(dir: &Path, local: bool) -> Option<(i32, String)> {
    let mut cmd = bot_git_command(Path::new(git_bin()), dir);
    cmd.args(["config", "--includes"]);
    if local {
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").arg("--local");
    }
    #[cfg(test)]
    if !local {
        worktree::TEST_GIT_CONFIG_GLOBAL.with_borrow(|file| {
            cmd.env("GIT_CONFIG_GLOBAL", file).env("GIT_CONFIG_NOSYSTEM", "1");
        });
    }
    let mut child = cmd.args(["--path", "--get", "core.excludesFile"]).spawn().ok()?;
    let Some((status, out, _)) = worktree::collect_output_capped(&mut child, Instant::now() + GIT_QUERY_TIMEOUT, 8192) else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let mut value = String::from_utf8(out).ok()?;
    if status.success() && value.pop() != Some('\n') {
        return None;
    }
    Some((status.code()?, value))
}

fn global_excludes_file() -> Option<String> {
    let read = || {
        let (code, path) = excludes_file_config(Path::new("/"), false)?;
        (code == 0 && !path.is_empty()).then_some(path)
    };
    #[cfg(test)]
    {
        if worktree::TEST_GIT_CONFIG_GLOBAL.with_borrow(|file| file == Path::new("/dev/null")) {
            return None;
        }
        read()
    }
    #[cfg(not(test))]
    {
        static GLOBAL: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(read).clone()
    }
}

fn run_git_once(bin: &Path, dir: &Path, verb: &str, args: &[&str]) -> Result<String, GitRunError> {
    let mut cmd = bot_git_command(bin, dir);
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    // A command-line setting wins over local config. Only add it for a missing key (exit 1).
    if let Some(path) = global_excludes_file()
        && matches!(excludes_file_config(dir, true), Some((1, _)))
    {
        cmd.arg("-c").arg(format!("core.excludesFile={path}"));
    }
    cmd.args(args);

    let failed = |message: String| GitRunError { contended: false, message };
    let mut child = cmd.spawn().map_err(|e| GitRunError {
        contended: worktree::spawn_contended(&e),
        message: format!("git {verb} could not start: {e}"),
    })?;
    let deadline = Instant::now() + GIT_QUERY_TIMEOUT;
    let Some((status, stdout, stderr)) =
        worktree::collect_output_capped(&mut child, deadline, MAX_DIFF_STORED_BYTES + 4096)
    else {
        let timed_out = Instant::now() >= deadline;
        let _ = child.kill();
        let _ = child.wait();
        return Err(failed(if timed_out {
            format!("git {verb} timed out after {}s", GIT_QUERY_TIMEOUT.as_secs())
        } else {
            format!("git {verb} wait error")
        }));
    };
    if let Some(sig) = exit_status_signal(&status) {
        return Err(failed(format!("git {verb} was killed by {}", signal_name(sig))));
    }
    if !status.success() {
        return Err(match status.code() {
            Some(code) => GitRunError {
                contended: worktree::is_transient(&String::from_utf8_lossy(&stderr)),
                message: format!("git {verb} exited with code {code}"),
            },
            None => failed(format!("git {verb} failed")),
        });
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

fn git_rev_parse_head(dir: &Path) -> Option<String> {
    run_git_sync(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

const MAX_GITFILE_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VerifiedWorktreeState {
    Verified(PathBuf),
    Missing,
    TamperedAndPurged,
    /// I/O or git failed during verification. Nothing was proven or purged.
    Unverifiable(String),
}

fn read_gitfile_exact(wt_root: &Path) -> std::io::Result<Option<Vec<u8>>> {
    Ok(try_read_regular_file_bounded(wt_root, ".git", MAX_GITFILE_BYTES + 1)?
        .filter(|bytes| bytes.len() <= MAX_GITFILE_BYTES))
}

/// Resolves `<base_repo>/.nocap-worktrees/<slug>` without invoking `git` inside `wt_path`.
fn resolve_nocap_worktree_entry(wt_path: &Path) -> Option<(PathBuf, PathBuf, String)> {
    let parent = wt_path.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) != Some(worktree::WORKTREES_DIR) {
        return None;
    }
    if !std::fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let canon_parent = parent.canonicalize().ok()?;
    if canon_parent.file_name().and_then(|n| n.to_str()) != Some(worktree::WORKTREES_DIR) {
        return None;
    }
    let base_repo = canon_parent.parent()?.to_path_buf();
    if !std::fs::symlink_metadata(&base_repo).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    if !base_repo.join(".git").exists() {
        return None;
    }
    let slug = wt_path.file_name()?.to_str()?.to_owned();
    if slug.is_empty()
        || slug == "."
        || slug == ".."
        || slug.contains('/')
        || slug.contains('\\')
    {
        return None;
    }
    let entry = canon_parent.join(&slug);
    Some((entry, base_repo, slug))
}

/// Only a structural mismatch warrants purging. Preserve the checkout on I/O errors.
fn verify_gitfile_target_structure(wt_root: &Path, gitfile_str: &str) -> Result<bool, String> {
    let Some(raw_target) = gitfile_str
        .strip_prefix("gitdir: ")
        .map(|s| s.trim_end_matches(['\n', '\r']))
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
    else {
        return Ok(false);
    };
    let canon_wt = wt_root.canonicalize().map_err(|e| e.to_string())?;
    let resolved_gitdir = match canon_wt.join(raw_target).canonicalize() {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.to_string()),
    };
    // A legitimate linked worktree gitdir lives in `<common_dir>/worktrees/<slug>` OUTSIDE `wt_root`.
    if resolved_gitdir.starts_with(&canon_wt) {
        return Ok(false);
    }
    if resolved_gitdir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        != Some("worktrees")
    {
        return Ok(false);
    }
    if canon_wt.parent().and_then(Path::file_name) == Some(worktree::WORKTREES_DIR.as_ref()) {
        let (entry, base_repo, slug) = resolve_nocap_worktree_entry(&canon_wt)
            .ok_or("cannot verify worktree parent")?;
        if entry != canon_wt || resolved_gitdir.file_name().and_then(|n| n.to_str()) != Some(slug.as_str()) {
            return Ok(false);
        }
        let Some(wt_common_dir) = resolved_gitdir
            .parent()
            .and_then(|p| p.parent())
        else {
            return Ok(false);
        };
        // Query `--git-common-dir` exclusively in the trusted `base_repo` (NEVER in `wt_root`).
        let base_common_raw = run_git_checked(&base_repo, &["rev-parse", "--git-common-dir"])?;
        let base_common_dir = base_repo.join(base_common_raw.trim()).canonicalize().map_err(|e| e.to_string())?;
        if wt_common_dir != base_common_dir {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Captures the exact `.git` gitfile bytes immediately after worktree creation (before untrusted CLI launch).
pub(crate) fn capture_worktree_gitfile(wt_root: &Path) -> Option<String> {
    let (entry, _, _) = resolve_nocap_worktree_entry(wt_root)?;
    if !std::fs::symlink_metadata(&entry).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let bytes = read_gitfile_exact(&entry).ok()??;
    let text = String::from_utf8(bytes).ok()?;
    verify_gitfile_target_structure(&entry, &text)
        .unwrap_or(false)
        .then_some(text)
}

/// Deletes a tampered worktree strictly inside `<base_repo>/.nocap-worktrees/<slug>` via
/// `fs::remove_dir_all` + `git -C <base_repo> worktree prune` WITHOUT running host `git` inside `wt_path`.
pub(crate) fn purge_tampered_nocap_worktree(wt_path: &Path) -> bool {
    let Some((entry, base_repo, slug)) = resolve_nocap_worktree_entry(wt_path) else {
        return false;
    };
    if let Ok(lmeta) = std::fs::symlink_metadata(&entry) {
        if lmeta.file_type().is_symlink() || lmeta.file_type().is_file() {
            let _ = std::fs::remove_file(&entry);
        } else if lmeta.file_type().is_dir() {
            let _ = std::fs::remove_dir_all(&entry);
        }
    }
    let _ = run_git_sync(&base_repo, &["worktree", "prune"]);
    let branch = format!("nocap/{slug}");
    let _ = run_git_sync(&base_repo, &["branch", "--quiet", "-D", &branch]);
    worktree::invalidate_repo_cache_for_root(&base_repo);
    true
}

/// Verifies `<wt_path>/.git` via `try_read_regular_file_bounded` against `expected_gitfile` (exact byte match
/// when provided, plus structural `<common_dir>/worktrees/<slug>` target validation).
/// On mismatch, NEVER runs host `git` inside `wt_path` and purges if inside `.nocap-worktrees/`.
pub(crate) fn verify_or_purge_worktree(
    wt_path: &Path,
    expected_gitfile: Option<&str>,
) -> VerifiedWorktreeState {
    verify_worktree_with_reader(wt_path, expected_gitfile, read_gitfile_exact)
}

fn verify_worktree_with_reader(
    wt_path: &Path,
    expected_gitfile: Option<&str>,
    read_gitfile: impl FnOnce(&Path) -> std::io::Result<Option<Vec<u8>>>,
) -> VerifiedWorktreeState {
    let lmeta = match std::fs::symlink_metadata(wt_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return VerifiedWorktreeState::Missing,
        Err(e) => return VerifiedWorktreeState::Unverifiable(e.to_string()),
    };
    if !lmeta.file_type().is_dir() {
        let _ = purge_tampered_nocap_worktree(wt_path);
        return VerifiedWorktreeState::TamperedAndPurged;
    }
    let canon_wt = match wt_path.canonicalize() {
        Ok(path) => path,
        Err(e) => return VerifiedWorktreeState::Unverifiable(e.to_string()),
    };
    let bytes = match read_gitfile(&canon_wt) {
        Ok(Some(bytes)) => bytes,
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return VerifiedWorktreeState::Unverifiable(format!("cannot read .git: {e}"));
        }
        _ => {
            let _ = purge_tampered_nocap_worktree(wt_path);
            return VerifiedWorktreeState::TamperedAndPurged;
        }
    };
    if let Some(expected) = expected_gitfile
        && bytes.as_slice() != expected.as_bytes()
    {
        let _ = purge_tampered_nocap_worktree(wt_path);
        return VerifiedWorktreeState::TamperedAndPurged;
    }
    let Ok(gitfile_str) = std::str::from_utf8(&bytes) else {
        let _ = purge_tampered_nocap_worktree(wt_path);
        return VerifiedWorktreeState::TamperedAndPurged;
    };
    match verify_gitfile_target_structure(&canon_wt, gitfile_str) {
        Ok(true) => VerifiedWorktreeState::Verified(canon_wt),
        Ok(false) => {
            let _ = purge_tampered_nocap_worktree(wt_path);
            VerifiedWorktreeState::TamperedAndPurged
        }
        Err(err) => VerifiedWorktreeState::Unverifiable(err),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanWorktreeRemoval {
    Removed,
    /// The checkout is gone but its `nocap/<slug>` branch still holds unmerged commits.
    BranchKept,
    Preserved,
}

/// Removes a verified worktree WITHOUT `--force`, so git refuses whenever it sees (or cannot rule
/// out) uncommitted edits, and deletes its branch only when fully merged.
fn remove_verified_worktree_if_clean(
    wt_path: &str,
    expected_gitfile: Option<&str>,
) -> CleanWorktreeRemoval {
    let canon_wt = match verify_or_purge_worktree(Path::new(wt_path), expected_gitfile) {
        VerifiedWorktreeState::Missing | VerifiedWorktreeState::TamperedAndPurged => {
            return CleanWorktreeRemoval::Removed;
        }
        VerifiedWorktreeState::Unverifiable(_) => return CleanWorktreeRemoval::Preserved,
        VerifiedWorktreeState::Verified(p) => p,
    };
    let Some((_, base_repo, slug)) = resolve_nocap_worktree_entry(&canon_wt) else {
        return CleanWorktreeRemoval::Preserved;
    };
    let relative = format!("{}/{slug}", worktree::WORKTREES_DIR);
    if run_git_sync(&base_repo, &["worktree", "remove", &relative]).is_none() {
        return CleanWorktreeRemoval::Preserved;
    }
    let branch = format!("nocap/{slug}");
    let branch_deleted = run_git_sync(&base_repo, &["branch", "--quiet", "-d", &branch]).is_some();
    worktree::invalidate_repo_cache_for_root(&base_repo);
    if branch_deleted {
        CleanWorktreeRemoval::Removed
    } else {
        CleanWorktreeRemoval::BranchKept
    }
}

/// Removes a bot worktree (and its `nocap/<slug>` branch via `-D`) only after verifying `.git` bytes;
/// on `.git` tamper mismatch, purges via `fs::remove_dir_all` + `git -C <base_repo> worktree prune`.
pub(crate) fn remove_verified_worktree_force(
    wt_path: &str,
    expected_gitfile: Option<&str>,
) -> Result<(), String> {
    match verify_or_purge_worktree(Path::new(wt_path), expected_gitfile) {
        VerifiedWorktreeState::Missing => Err("worktree_not_found".to_owned()),
        VerifiedWorktreeState::TamperedAndPurged => Ok(()),
        VerifiedWorktreeState::Unverifiable(err) => {
            Err(format!("worktree_inspection_failed: {err}"))
        }
        VerifiedWorktreeState::Verified(_) => remove_worktree_force(wt_path),
    }
}

// The CLI can commit changes itself. A merge would carry the entire history,
// even if a later commit removed a file excluded from the review.
fn check_bot_commits(dir: &Path, base: &str, branch: &str) -> Result<(), String> {
    let range = format!("refs/heads/{base}..refs/heads/{branch}");
    let paths: Vec<_> = GIT_DIFF_SENSITIVE_EXCLUDES.iter()
        .map(|p| p.replace(",exclude,", ",")).collect();
    let mut args = vec!["rev-list", "--full-history", "-1", &range, "--"];
    args.extend(paths.iter().map(String::as_str));
    if !run_git_checked(dir, &args).map_err(|_| "worktree_inspection_failed")?.trim().is_empty() {
        return Err("worktree_sensitive_commit".into());
    }
    Ok(())
}

/// Verifies `<wt_path>/.git` exact bytes and auto-stages & commits non-sensitive dirty edits
/// and merges the resulting HEAD without discarding excluded edits on a failed merge.
#[optimize(size)]
pub(super) fn merge_verified_worktree_into_base(
    wt_path: &Path,
    expected_gitfile: Option<&str>,
    run_id: &str,
) -> Result<String, String> {
    let canon_wt = match verify_or_purge_worktree(wt_path, expected_gitfile) {
        VerifiedWorktreeState::Missing => return Err("worktree_not_found".to_owned()),
        VerifiedWorktreeState::TamperedAndPurged => {
            return Err(
                "tampered_worktree_gitfile: worktree .git metadata was modified and quarantined"
                    .to_owned(),
            );
        }
        VerifiedWorktreeState::Unverifiable(err) => {
            return Err(format!("worktree_inspection_failed: {err}"));
        }
        VerifiedWorktreeState::Verified(p) => p,
    };

    let status_out = run_git_sync(
        &canon_wt,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .ok_or_else(|| "worktree_dirty: git status failed".to_owned())?;
    if status_out.lines().all(|l| l.trim().is_empty()) {
        return worktree::merge_worktree_with_check(&canon_wt, None, check_bot_commits).map(|out| out.message);
    }

    let (_, _, slug) = resolve_nocap_worktree_entry(&canon_wt).ok_or("not_a_nocap_worktree")?;
    let branch = format!("nocap/{slug}");
    if run_git_checked(&canon_wt, &["symbolic-ref", "--short", "HEAD"])?.trim() != branch {
        return Err("not_a_nocap_worktree".to_owned());
    }
    // Reject a dirty base before changing even the bot's index. The harness checks again at merge.
    let (base, base_repo) = worktree::worktree_merge_target(&canon_wt)?;
    if !run_git_checked(&base_repo, &["status", "--porcelain", "--untracked-files=all"])
        .map_err(|_| "base_dirty: git status failed")?.trim().is_empty()
    {
        return Err("base_dirty: commit or stash changes in the base checkout first".to_owned());
    }

    let mut add_args = vec!["add", "-A", "--", "."];
    add_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
    run_git_sync(&canon_wt, &add_args)
        .ok_or_else(|| "worktree_autocommit_failed: git add failed".to_owned())?;

    let mut diff_args = vec!["diff", "--cached", "--name-only", "--", "."];
    diff_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
    let staged = run_git_sync(&canon_wt, &diff_args)
        .ok_or_else(|| "worktree_autocommit_failed: git diff --cached failed".to_owned())?;
    let has_staged = staged.lines().any(|l| !l.trim().is_empty());

    if has_staged {
        let clean_run_id: String = run_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(64)
            .collect();
        let commit_msg = if clean_run_id.is_empty() {
            "nocap bot".to_owned()
        } else {
            format!("nocap bot {clean_run_id}")
        };
        // A CLI may already have staged a sensitive path. Restrict the commit too.
        let mut commit_args = vec![
            "-c", "commit.gpgsign=false",
            "-c", "user.name=nocap-bot",
            "-c", "user.email=bot@nocap.local",
            "commit", "--only", "--no-verify", "--quiet", "-m", &commit_msg, "--", ".",
        ];
        commit_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
        run_git_sync(&canon_wt, &commit_args)
            .ok_or_else(|| "worktree_autocommit_failed: git commit failed".to_owned())?;
    }

    let remaining = run_git_sync(
        &canon_wt,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .ok_or_else(|| "worktree_dirty: git status failed after commit".to_owned())?;
    if remaining.trim().is_empty() {
        return worktree::merge_worktree_with_check(&canon_wt, Some(&base), check_bot_commits).map(|out| out.message);
    }
    let mut status_args = vec!["status", "--porcelain", "--untracked-files=all", "--", "."];
    status_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
    if !run_git_checked(&canon_wt, &status_args)?.trim().is_empty() {
        return Err("worktree_dirty: new edits appeared during merge".to_owned());
    }
    if !has_staged && run_git_checked(&base_repo, &["rev-list", "--count", &format!("HEAD..{branch}")])?.trim() == "0" {
        return Err("worktree_sensitive_only: nothing safe to merge".to_owned());
    }

    // The harness requires a clean source. Merge a clean checkout of this HEAD
    // and leave the original intact until the entire merge has succeeded.
    let clean = create_worktree(canon_wt.to_str().ok_or("worktree_not_found")?, Some("bot-merge"))?;
    let result = worktree::merge_worktree_with_check(Path::new(&clean.path), Some(&base), check_bot_commits);
    let _ = remove_worktree_force(&clean.path);
    result.map(|out| out.message)
}

#[cfg(test)]
fn inspect_worktree_changes(wt_root: &Path, base_head: &str) -> WorktreeChanges {
    inspect_worktree_changes_verified(wt_root, base_head, None)
}

pub(crate) fn inspect_worktree_changes_verified(
    wt_root: &Path,
    base_head: &str,
    expected_gitfile: Option<&str>,
) -> WorktreeChanges {
    inspect_worktree_changes_with(wt_root, base_head, expected_gitfile, run_git_checked)
}

fn status_entries(status: &str) -> (usize, Vec<&str>) {
    let mut fields = status.split_inclusive('\0');
    let mut count = 0;
    let mut untracked = Vec::new();
    while let Some(field) = fields.next() {
        count += 1;
        if field.as_bytes().iter().take(2).any(|&b| matches!(b, b'R' | b'C')) {
            let _ = fields.next(); // The original name is a separate field in porcelain -z.
        } else if let Some(rel) = field.strip_prefix("?? ").and_then(|s| s.strip_suffix('\0')) {
            untracked.push(rel);
        }
    }
    (count, untracked)
}

#[optimize(size)]
pub(crate) fn inspect_worktree_changes_with<F>(
    wt_root: &Path,
    base_head: &str,
    expected_gitfile: Option<&str>,
    run_git: F,
) -> WorktreeChanges
where
    F: Fn(&Path, &[&str]) -> Result<String, String>,
{
    // Worktree `.git` must remain an unmodified regular gitfile pointing at `<common_dir>/worktrees/<slug>`;
    // refuse to execute host `git` inside `wt_root` on any mismatch or tampered `.git` metadata.
    let verified_wt = match verify_or_purge_worktree(wt_root, expected_gitfile) {
        VerifiedWorktreeState::Verified(p) => p,
        VerifiedWorktreeState::Unverifiable(err) => {
            return WorktreeChanges::inspection_failed(err);
        }
        VerifiedWorktreeState::Missing | VerifiedWorktreeState::TamperedAndPurged => {
            return WorktreeChanges {
                ahead_commits: 0,
                dirty_files: 1,
                diff_text: "[worktree .git metadata modified; diff preview omitted for safety]"
                    .to_owned(),
                tampered: true,
                inspection_error: None,
            };
        }
    };

    let status_out = match run_git(
        &verified_wt,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    ) {
        Ok(out) => out,
        Err(err) => return WorktreeChanges::inspection_failed(err),
    };
    let (dirty_files, untracked) = status_entries(&status_out);

    let ahead_commits = match run_git(
        &verified_wt,
        &["rev-list", "--count", &format!("{base_head}..HEAD")],
    )
    .and_then(|s| {
        s.trim()
            .parse::<usize>()
            .map_err(|_| "git rev-list returned an unreadable commit count".to_owned())
    }) {
        Ok(n) => n,
        Err(err) => return WorktreeChanges::inspection_failed(err),
    };

    if ahead_commits == 0 && dirty_files == 0 {
        return WorktreeChanges {
            ahead_commits: 0,
            dirty_files: 0,
            diff_text: String::new(),
            tampered: false,
            inspection_error: None,
        };
    }

    let mut sections = Vec::new();
    if ahead_commits > 0 {
        let range = format!("{base_head}..HEAD");
        let mut diff_args = vec![
            "-c", "core.quotePath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            range.as_str(),
            "--",
        ];
        diff_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
        if let Ok(commit_diff) = run_git(&verified_wt, &diff_args)
            && !commit_diff.trim().is_empty()
        {
            sections.push(commit_diff);
        }
    }
    if dirty_files > 0 {
        let mut wt_args = vec![
            "-c", "core.quotePath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=all",
            "HEAD",
            "--",
        ];
        wt_args.extend_from_slice(GIT_DIFF_SENSITIVE_EXCLUDES);
        if let Ok(wt_diff) = run_git(&verified_wt, &wt_args)
            && !wt_diff.trim().is_empty()
        {
            sections.push(wt_diff);
        }
        if !untracked.is_empty() {
            let mut block = String::from("Untracked files:\n");
            for rel in untracked.into_iter().take(20) {
                let name = worktree::display_git_path(rel);
                block.push_str(&format!("?? {name}\n"));
                if !is_safe_untracked_rel(rel) || is_sensitive_rel_path(rel) {
                    block.push_str(&format!("+++ b/{name} (preview omitted)\n"));
                } else if let Some(bytes) = read_regular_file_bounded(&verified_wt, rel, 2048) {
                    let snippet = String::from_utf8_lossy(&bytes);
                    block.push_str(&format!("+++ b/{name}\n"));
                    for content_line in snippet.lines().take(40) {
                        block.push('+');
                        block.push_str(content_line);
                        block.push('\n');
                    }
                }
            }
            sections.push(block);
        }
    }

    WorktreeChanges {
        ahead_commits,
        dirty_files,
        diff_text: sections.join("\n"),
        tampered: false,
        inspection_error: None,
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
                ".codex"
                    | ".claude"
                    | ".gemini"
                    | ".ssh"
                    | ".aws"
                    | ".gnupg"
                    | "store.json"
                    | "bots.json"
                    | "bot_runs.json"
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
        || file_name.starts_with(".env")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".p12")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".keystore")
        || file_name.ends_with(".jks")
        || matches!(
            file_name.as_str(),
            "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
                | ".netrc"
                | "_netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | "store.json"
                | "bots.json"
                | "bot_runs.json"
        )
        || file_name.starts_with("id_rsa.")
        || file_name.starts_with("id_ecdsa.")
        || file_name.starts_with("id_ed25519.")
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
    try_read_regular_file_bounded(wt_root, rel, max_bytes).ok().flatten()
}

/// Invalid structure is distinct from an OS error. Only the former proves tampering.
fn try_read_regular_file_bounded(
    wt_root: &Path, rel: &str, max_bytes: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    if !is_safe_untracked_rel(rel) || is_sensitive_rel_path(rel) {
        return Ok(None);
    }
    let canon_root = wt_root.canonicalize()?;
    let target = wt_root.join(rel);
    // Reject symlinks, FIFOs, sockets, device nodes, and directories BEFORE opening.
    let lmeta = std::fs::symlink_metadata(&target)?;
    if !lmeta.file_type().is_file() {
        return Ok(None);
    }
    let canon_target = target.canonicalize()?;
    if !canon_target.starts_with(&canon_root) {
        return Ok(None);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_open_nofollow_nonblock_flags());
    }
    let file = opts.open(&target)?;
    let fmeta = file.metadata()?;
    if !fmeta.file_type().is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (fmeta.dev(), fmeta.ino()) != (lmeta.dev(), lmeta.ino()) {
            return Ok(None);
        }
    }
    let mut out = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut out)?;
    Ok(Some(out))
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
        let bot = BotSpec {
            id: "bot-test".to_owned(),
            name: "Test Bot".to_owned(),
            cwd,
            prompt: prompt.to_owned(),
            permission_mode: BotPermissionMode::ReadOnly,
            ..BotSpec::default()
        };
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
    fn login_only_codex_is_found_and_its_directory_is_last_in_child_path() {
        let root = TempDir::new("login-path");
        let codex = root.write_script("codex", "#!/bin/sh\nexit 0\n");
        let home = root.path().join("home");
        let process = root.path().join("process");
        let login = format!("relative:/bin:{}:{}:{}", root.path_str(), process.display(), root.path_str());
        let dirs = merged_cli_dirs(Some(process.as_os_str()), Some(&home), Some(&login));
        let child_path = std::env::join_paths(&dirs).unwrap();
        assert_eq!(std::env::split_paths(&child_path).collect::<Vec<_>>(), [
            process, home.join(".local/bin"), home.join(".bun/bin"), home.join(".npm-global/bin"),
            home.join(".cargo/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into(),
            "/usr/bin".into(), "/bin".into(), root.path().to_owned(),
        ]);
        // Exclude any actual Codex installed on the test machine.
        let isolated: Vec<_> = dirs.into_iter().filter(|d| d.starts_with(root.path())).collect();
        assert_eq!(resolve_cli_binary(Path::new("codex"), &isolated), Some(codex));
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
                "--output-format",
                "stream-json",
                "--mode",
                "auto",
                "--sandbox",
                r#"--settings={"showHeadlessSessions":false,"permissions":{"deny":["write_file(*)"]}}"#,
                "--model",
                "gemini-4-neon-high",
                "-p",
                "summarize diff",
            ]
        );
        assert!(!agy_ro.iter().any(|a| forbidden.iter().any(|f| a.contains(f))));

        let agy_wt = build_cli_invocation(
            ProviderKind::Antigravity,
            BotPermissionMode::WorktreeWrite,
            Some("--inject-flag"), // flag-like model must be rejected
            "/repo",
            "- edit readme",
        );
        assert!(agy_wt.contains(&"auto".to_owned()));
        assert!(agy_wt.contains(&"--sandbox".to_owned()));
        assert!(agy_wt.contains(&r#"--settings={"showHeadlessSessions":false}"#.to_owned()));
        assert!(!agy_wt.iter().any(|a| a.contains("write_file(*)")));
        assert!(!agy_wt.contains(&"--model".to_owned()));
        assert_eq!(
            agy_wt.get(agy_wt.len() - 2..),
            Some(["-p".to_owned(), "- edit readme".to_owned()].as_slice())
        );
    }

    #[tokio::test]
    async fn credit_run_pins_codex_config_and_keeps_token_out_of_output() {
        let dir = TempDir::new("credit-cli");
        let cli = dir.write_script("mock.sh", r#"#!/bin/sh
test "$OPENAI_API_KEY" = "$CODEX_API_KEY" || exit 1
case "$CODEX_API_KEY" in nocap_bot_*) ;; *) exit 1 ;; esac
printf '%s\n' "$@" "$OPENAI_BASE_URL" "$CODEX_API_KEY"
"#);
        let mut req = make_req(ProviderKind::Codex, dir.path_str(), "run");
        req.bot.gate.trigger = QuotaTriggerMode::ExpiringApiCredit { within_days: 1, min_remaining_usd: 0.0 };
        let token = crate::api_credits::mint_bot_run_token("synthetic", "acc-1").unwrap();
        let raw = token.as_str().to_owned();
        let (_tx, rx) = watch::channel(false);
        let exec = execute_bot_run_inner(req, &bins_with(cli), rx, Duration::from_secs(5), Some(token), None).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        let base = format!("http://127.0.0.1:{}/v1", crate::api_credits::server_port());
        let output = exec.record.output_redacted;
        assert!(output.contains(&format!("-c\nmodel_provider=\"openai\"\n-c\nopenai_base_url=\"{base}\"")));
        assert!(output.lines().any(|line| line == base));
        assert!(!output.contains(&raw));
        assert!(crate::api_credits::ApiCreditsManager::with_proxy_token("synthetic".into())
            .authenticate_proxy_token(&raw).is_none());
        assert!(api_credit_proxy_env(ProviderKind::Codex, None).is_err());
        assert!(scrubbed_env_vars(ProviderKind::Codex).contains(&"CODEX_ACCESS_TOKEN"));
        for var in ["CLAUDE_CONFIG_DIR", "CLAUDE_CODE_OAUTH_REFRESH_TOKEN"] {
            assert!(scrubbed_env_vars(ProviderKind::Claude).contains(&var));
        }
        assert_eq!(estimate_run_cost_usd(ProviderKind::Codex, Some("spark"), "hello", 7),
            crate::analytics::estimate_cost_usd(ProviderKind::Codex, "spark", [2, 2, 0, 0], 1.0, false));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn firmlink_aliases_compare_by_components_in_both_directions() {
        let home = Path::new("/Users/example");
        let alias = Path::new("/System/Volumes/Data/Users/example");
        assert!(paths_equal(&alias.join("Desktop"), &home.join("Desktop")));
        assert!(paths_overlap(&alias.join(".ssh/key"), &home.join(".ssh")));
        assert!(paths_overlap(&home.join(".AWS/config"), &alias.join(".aws")));
        assert!(!paths_equal(&alias.join("Desktop/project"), &home.join("Desktop")));
        assert!(!paths_equal(home, Path::new("/System/Volumes/Database/Users/example")));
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

    /// Runs a read-only bot whose CLI is `body`, with the smallest output cap (4096 bytes).
    async fn run_capped(body: &str) -> RunExecution {
        let dir = TempDir::new("capped");
        let script = dir.write_script("cli.sh", &format!("#!/bin/sh\n{body}\n"));
        let mut req = make_req(ProviderKind::Codex, dir.path_str(), "run");
        req.bot.max_output_bytes = 4096;
        let (_tx, rx) = watch::channel(false);
        execute_bot_run_with_timeout(req, &bins_with(script), rx, Duration::from_secs(30)).await
    }

    fn assert_one_notice(text: &str, max_bytes: usize) {
        assert!(text.len() <= max_bytes, "{} > {max_bytes}", text.len());
        assert_eq!(text.matches(TRUNCATION_NOTICE).count(), 1);
    }

    #[tokio::test]
    async fn noisy_stderr_cannot_push_out_the_answer() {
        let exec = run_capped(r"head -c 1048576 /dev/zero | tr '\0' e >&2; echo 'FINAL ANSWER'").await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        let output = exec.record.output_redacted;
        assert!(output.starts_with("FINAL ANSWER\n--- stderr ---\neee"));
        assert_one_notice(&output, 4096);
        assert_eq!(output.len(), 4096, "stderr takes the room stdout leaves");
    }

    #[tokio::test]
    async fn one_endless_line_stays_bounded_and_is_metered_in_full() {
        let record = run_capped(r"head -c 1048576 /dev/zero | tr '\0' x").await.record;
        assert_one_notice(&record.output_redacted, 4096);
        assert_eq!(
            record.est_cost_usd,
            Some(estimate_run_cost_usd(ProviderKind::Codex, record.model.as_deref(), "run", 1_048_576))
        );
    }

    #[tokio::test]
    async fn truncated_output_that_redaction_shrinks_has_one_notice() {
        let record = run_capped(
            "i=0; while [ $i -lt 100 ]; do echo 'sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456'; i=$((i + 1)); done",
        )
        .await
        .record;
        assert_one_notice(&record.output_redacted, 3000);
        assert!(record.output_redacted.ends_with(TRUNCATION_NOTICE));
        assert!(record.redactions_applied >= 80, "{}", record.redactions_applied);
    }

    #[tokio::test]
    async fn auth_error_in_the_cut_part_of_stderr_is_not_transient() {
        let exec = run_capped(
            r"head -c 3000 /dev/zero | tr '\0' x; head -c 3000 /dev/zero | tr '\0' e >&2; echo ' invalid api key' >&2; exit 1",
        )
        .await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Failed);
        assert!(!exec.record.output_redacted.contains("invalid api key"));
        assert!(!exec.transient_failure);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_survives_a_helper_that_keeps_the_pipes_open() {
        if !Path::new("/usr/bin/perl").exists() {
            return;
        }
        // Its own process group keeps the helper alive when the CLI's group is killed.
        let exec = run_capped(
            r#"/usr/bin/perl -e 'setpgrp(0, 0); open(F, ">", "ready"); close(F); sleep 8' &
i=0
while [ ! -e ready ] && [ $i -lt 100 ]; do sleep 0.05; i=$((i + 1)); done
echo KEPT"#,
        )
        .await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        assert_eq!(exec.record.output_redacted, format!("KEPT{TRUNCATION_NOTICE}"));
        assert!(!exec.record.summary.contains(TRUNCATION_NOTICE.trim()), "{}", exec.record.summary);
    }

    #[test]
    fn a_private_key_without_its_end_is_redacted_in_cut_text() {
        let key = format!("log\n-----BEGIN RSA PRIVATE KEY-----\n{}", "MIIabc123\n".repeat(4000));
        let redacted = ("log\n[REDACTED_PRIVATE_KEY]".to_owned(), 1);
        assert_eq!(redact_captured(key.as_bytes(), true, None), redacted);
        let (diff, hits) = redact_diff(&key, None);
        assert_eq!((diff, hits), (format!("{}{TRUNCATION_NOTICE}", redacted.0), 1));
        // Whole text that only mentions the header is left alone.
        let mention = "-----BEGIN PRIVATE KEY----- is a header";
        assert_eq!(redact_captured(mention.as_bytes(), false, None), (mention.to_owned(), 0));
    }

    const RSA_HEADER: &str = "-----BEGIN RSA PRIVATE KEY-----";
    /// As long as a real key line, and obviously not one.
    const FAKE_LINE: &str = "FAKEfakeFAKEfakeFAKEfakeFAKEfakeFAKEfakeFAKEfakeFAKEfakeFAKEfake";

    #[test]
    fn a_cut_key_is_dropped_whatever_surrounds_it() {
        for before in [
            "log\n",
            "-----END RSA PRIVATE KEY-----\n",
            "-----BEGIN PRIVATE KEY----- is a header\n",
            "-----BEGIN CERTIFICATE-----\nFAKE\n",
            "-----BEGIN -----",
        ] {
            for body in [
                String::new(),
                format!("\n{FAKE_LINE}\n{FAKE_LINE}\nFAK"),
                "\r\nFA".to_owned(),
                // Escaped or numbered, and cut before a line is long enough to stand out.
                r"\nFAKEfake".to_owned(),
                "\n2\tFAKE".to_owned(),
                " FAKE".to_owned(),
                format!("\n[12 lines omitted]\n\n{FAKE_LINE}\nsome words come later\n"),
                format!("\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,{}\n\nFAKE", "0F".repeat(16)),
            ] {
                let text = format!("{before}{RSA_HEADER}{body}");
                let redacted = (format!("{before}[REDACTED_PRIVATE_KEY]"), 1);
                assert_eq!(redact_captured(text.as_bytes(), true, None), redacted, "{text}");
            }
        }
    }

    #[test]
    fn cut_text_keeps_header_mentions_and_public_keys() {
        for text in [
            "Look for -----BEGIN PRIVATE KEY-----\nin the file and remove it.".to_owned(),
            "-----BEGIN PRIVATE KEY----- is a header, 키는 아닙니다".to_owned(),
            format!("-----BEGIN PUBLIC KEY-----\n{FAKE_LINE}\nFAK"),
            "-----BEGIN PUBL".to_owned(),
        ] {
            assert_eq!(redact_captured(text.as_bytes(), true, None), (text.clone(), 0));
        }
    }

    #[test]
    fn an_unfinished_key_in_whole_text_loses_only_its_own_lines() {
        // The preview of an untracked file ends inside the key, and another file follows.
        let head = "Untracked files:\n?? notes.txt\n+++ b/notes.txt\n+";
        let tail = "\n?? src/components/Placeholder.tsx\n+++ b/src/components/Placeholder.tsx\n+visible\n";
        let key = format!("{RSA_HEADER}\n{}+FAKEfake", format!("+{FAKE_LINE}\n").repeat(31));
        assert!(key.len() > 2048);
        let redacted = (format!("{head}[REDACTED_PRIVATE_KEY]{tail}"), 1);
        assert_eq!(redact_diff(&format!("{head}{key}{tail}"), None), redacted);

        // The blank line after the encryption headers does not end the key.
        let encrypted = format!(
            "{RSA_HEADER}\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,{}\n\n{FAKE_LINE}\nFAKE==\n\nthe end\n",
            "0F".repeat(16),
        );
        let pgp = format!("-----BEGIN PGP PRIVATE KEY BLOCK-----\nVersion: none\n\n{FAKE_LINE}\n=FAKE\n\nthe end\n");
        let escaped = format!(r"{RSA_HEADER}\n{FAKE_LINE}\nFAKE") + "\n\nthe end\n";
        for text in [encrypted, pgp, escaped] {
            let redacted = ("[REDACTED_PRIVATE_KEY]\n\nthe end\n".to_owned(), 1);
            assert_eq!(redact_captured(text.as_bytes(), false, None), redacted, "{text}");
        }
    }

    #[test]
    fn an_unfinished_key_in_code_or_numbered_output_is_redacted() {
        let tail = "\n?? b.txt\n+++ b/b.txt\n+visible\n";
        for body in [
            // String literals, joined or in a list.
            format!("\\n\" +\n+  \"{FAKE_LINE}\\n\" +\n+  \"FAKEfake"),
            format!("\",\n+  \"{FAKE_LINE}\",\n+  \"FAKEfake"),
            format!("<br>\n+{FAKE_LINE}<br>\n+FAKEfake"),
            format!(
                "\n     2\tProc-Type: 4,ENCRYPTED\n     3\tDEK-Info: AES-128-CBC,{}\n     4\t\n     5\t{FAKE_LINE}\n     6\tFAKEfake",
                "0F".repeat(16),
            ),
            // On one line, and cut right after the header.
            r"\nFAKEfake".to_owned(),
            format!("\n{FAKE_LINE}\n\n{FAKE_LINE}\n\n{FAKE_LINE}"),
        ] {
            let text = format!("{RSA_HEADER}{body}{tail}");
            let redacted = (format!("[REDACTED_PRIVATE_KEY]{tail}"), 1);
            assert_eq!(redact_captured(text.as_bytes(), false, None), redacted, "{text}");
        }
        // Code that only looks for a header stays readable.
        let code = "+if text.contains(\"-----BEGIN PRIVATE KEY-----\") {\n+    return Err(UnsupportedKeyFormat);\n+}\n";
        assert_eq!(redact_captured(code.as_bytes(), false, None), (code.to_owned(), 0));
    }

    #[test]
    fn a_held_git_lock_is_waited_out_and_never_deleted() {
        let dir = TempDir::new("git-lock");
        let repo = dir.path();
        run_git_checked(repo, &["init", "--quiet"]).unwrap();
        fs::write(repo.join("new.txt"), "").unwrap();
        let lock = repo.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let added = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                fs::remove_file(&lock).unwrap();
            });
            run_git_checked(repo, &["add", "new.txt"])
        });
        added.unwrap();
        assert_eq!(run_git_checked(repo, &["diff", "--cached", "--name-only"]).unwrap(), "new.txt\n");

        fs::write(&lock, "").unwrap();
        assert_eq!(run_git_checked(repo, &["add", "new.txt"]).unwrap_err(), "git add exited with code 128");
        assert!(lock.is_file());
    }

    #[test]
    fn a_contended_merge_is_never_repeated() {
        let dir = TempDir::new("git-retry");
        let runs = dir.path().join("runs");
        let git = dir.write_script(
            "git",
            &format!(
                "#!/bin/sh\necho run >> '{}'\necho \"fatal: Unable to create '/r/.git/index.lock': File exists.\" >&2\nexit 128\n",
                runs.display()
            ),
        );
        let attempt = |args: &[&str]| {
            let _ = fs::remove_file(&runs);
            let err = run_git_with_bin(&git, dir.path(), args).unwrap_err();
            (fs::read_to_string(&runs).unwrap().lines().count(), err)
        };
        let (tries, err) = attempt(&["add", "x"]);
        assert!(tries > 1);
        assert_eq!(err, "git add exited with code 128");
        assert_eq!(attempt(&["-c", "a=b", "merge"]), (1, "git merge exited with code 128".to_owned()));
    }

    #[tokio::test]
    async fn capture_keeps_partial_data_after_its_reader_is_aborted() {
        use tokio::io::AsyncWriteExt;
        let (mut tx, rx) = tokio::io::duplex(64);
        let capture = Arc::new(StreamCapture::new(16));
        let reader = tokio::spawn(read_bounded_stream(rx, Arc::clone(&capture)));
        tx.write_all(b"partial").await.unwrap();
        for _ in 0..500 {
            if capture.seen.load(Ordering::Acquire) == 7 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        reader.abort();
        assert!(reader.await.unwrap_err().is_cancelled());
        assert!(!capture.truncated());
        assert_eq!(capture.take(), b"partial");
    }

    #[test]
    fn cuts_fall_between_characters_and_share_the_cap() {
        let capture = StreamCapture::new(4);
        capture.push("가나".as_bytes());
        assert!(capture.truncated());
        assert_eq!(capture.seen.load(Ordering::Acquire), 6);
        assert_eq!(redact_captured(&capture.take(), true, None), ("가".to_owned(), 0));

        for max in 40..=120 {
            assert_one_notice(&combine_output(&"한".repeat(100), &"글".repeat(100), false, max), max);
        }
        assert_eq!(combine_output("a\n", "b", false, 100), "a\n--- stderr ---\nb");
        assert_eq!(combine_output("", "only", false, 100), "only");
        assert_eq!(combine_output("ok", &"e".repeat(500), false, 200).len(), 200);
        let long_stdout = combine_output(&"o".repeat(500), "boom", false, 200);
        assert!(long_stdout.contains("\n--- stderr ---\nboom"));
        assert_one_notice(&long_stdout, 200);
    }

    #[tokio::test]
    async fn a_large_diff_says_it_was_cut() {
        let dir = TempDir::new("large-diff");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(run_git_sync(&repo, &["init", "--quiet"]).is_some());
        fs::write(repo.join("README.md"), "initial\n").unwrap();
        assert!(run_git_sync(&repo, &["add", "."]).is_some());
        worktree::fixture_snapshot(&repo, "init");
        let script = dir.write_script(
            "edit.sh",
            "#!/bin/sh\nhead -c 60000 /dev/zero | tr '\\0' d >> README.md\necho done\n",
        );
        let mut req = make_req(ProviderKind::Codex, repo.to_string_lossy().into_owned(), "edit");
        req.bot.permission_mode = BotPermissionMode::WorktreeWrite;
        let (_tx, rx) = watch::channel(false);
        let exec = execute_bot_run(req, &bins_with(script), rx).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::NeedsYou);
        let preview = exec.needs_you.unwrap().diff_preview.unwrap();
        for (diff, max) in [
            (exec.record.diff_redacted.unwrap(), MAX_DIFF_STORED_BYTES),
            (preview, MAX_DIFF_PREVIEW_BYTES),
        ] {
            assert_one_notice(&diff, max);
            assert!(diff.ends_with(TRUNCATION_NOTICE));
        }
        let _ = remove_worktree_force(exec.record.worktree_path.as_deref().unwrap());

        // The notice stays when redaction makes a cut diff fit again.
        let raw = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456\n".repeat(1000);
        let (diff, hits) = redact_diff(&raw, None);
        assert_eq!(hits, 1000);
        assert!(diff.ends_with(TRUNCATION_NOTICE));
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
        assert_eq!(item.project.as_deref(), Some("repo"));
        assert_eq!(exec_dirty.record.needs_you_id.as_deref(), Some(item.id.as_str()));
        assert_eq!(item.status, NeedsYouStatus::Pending);
        let action_ids: Vec<&str> = item.suggested_actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(action_ids, vec!["merge_worktree", "discard_worktree", "dismiss"]);
        let dismiss = &item.suggested_actions[2];
        assert_eq!((dismiss.label_ko.as_str(), dismiss.label_en.as_str()), ("닫고 삭제", "Dismiss and delete"));
        assert_eq!(dismiss.style, NeedsYouActionStyle::Danger);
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
            let _ = remove_worktree_force(wt);
        }
    }

    fn review_repo(dir: &TempDir) -> PathBuf {
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        run_git_checked(&repo, &["init", "--quiet", "-b", "main"]).unwrap();
        fs::write(repo.join("한글 문서.md"), "base\n").unwrap();
        run_git_checked(&repo, &["add", "."]).unwrap();
        worktree::fixture_snapshot(&repo, "init");
        repo
    }

    #[test]
    fn bot_merge_cannot_import_sensitive_files_hidden_from_review_in_an_earlier_commit() {
        let dir = TempDir::new("bot-committed");
        let repo = review_repo(&dir);
        let before = git_rev_parse_head(&repo).unwrap();
        let wt = create_worktree(repo.to_str().unwrap(), None).unwrap();
        let path = Path::new(&wt.path);
        let gitfile = capture_worktree_gitfile(path).unwrap();
        fs::write(path.join(".env"), "private fixture").unwrap();
        fs::write(path.join("fix.txt"), "visible fix").unwrap();
        run_git_checked(path, &["add", "-f", ".env", "fix.txt"]).unwrap();
        worktree::fixture_snapshot(path, "cli change");
        for removed in [false, true] {
            if removed {
                run_git_checked(path, &["rm", ".env"]).unwrap();
                worktree::fixture_snapshot(path, "remove local file");
            }
            let review = inspect_worktree_changes(path, &before);
            assert!(review.diff_text.contains("visible fix") && !review.diff_text.contains("private fixture"));
            assert_eq!(merge_verified_worktree_into_base(path, Some(&gitfile), "run1").unwrap_err(),
                "worktree_sensitive_commit");
            assert_eq!(git_rev_parse_head(&repo).unwrap(), before);
            assert!(path.join("fix.txt").is_file());
        }
    }

    #[test]
    fn bot_merge_with_sensitive_leftovers_uses_the_original_feature_checkout() {
        let dir = TempDir::new("bot-feature");
        let main = review_repo(&dir);
        let before = git_rev_parse_head(&main).unwrap();
        let feature = dir.path().join("feature");
        run_git_checked(&main, &["worktree", "add", "-b", "feature", feature.to_str().unwrap()]).unwrap();
        let wt = create_worktree(feature.to_str().unwrap(), Some("review")).unwrap();
        let path = Path::new(&wt.path);
        let gitfile = capture_worktree_gitfile(path).unwrap();
        fs::write(path.join("fix.txt"), "fix").unwrap();
        fs::write(path.join(".env"), "local").unwrap();
        fs::write(feature.join("dirty"), "unsaved").unwrap();
        assert!(merge_verified_worktree_into_base(path, Some(&gitfile), "run1").unwrap_err().starts_with("base_dirty"));
        assert_eq!(git_rev_parse_head(path).unwrap(), before);
        fs::remove_file(feature.join("dirty")).unwrap();
        fs::write(main.join("dirty"), "unrelated").unwrap();
        let msg = merge_verified_worktree_into_base(path, Some(&gitfile), "run1").unwrap();
        assert!(msg.contains("into feature"), "{msg}");
        assert!(feature.join("fix.txt").is_file() && !feature.join(".env").exists());
        assert_eq!(git_rev_parse_head(&main).unwrap(), before);
        assert!(!main.join("fix.txt").exists());
    }

    #[test]
    fn review_and_merge_use_the_global_ignore_file_unless_the_repository_overrides_it() {
        for local in [false, true] {
            let dir = TempDir::new("bot-ignore");
            let repo = review_repo(&dir);
            let global = dir.path().join("global config");
            let ignore = dir.path().join("global ignore");
            fs::write(&ignore, if local { ".DS_Store\nfix.txt\n" } else { ".DS_Store\n" }).unwrap();
            fs::write(&global, format!("[core]\nexcludesFile = {}\n[user]\nname = not-inherited\n", ignore.display())).unwrap();
            let previous = worktree::TEST_GIT_CONFIG_GLOBAL.replace(global);
            let ignored = if local {
                let file = dir.path().join("local ignore");
                fs::write(&file, "project.local\n").unwrap();
                run_git_checked(&repo, &["config", "core.excludesFile", file.to_str().unwrap()]).unwrap();
                "project.local"
            } else {
                ".DS_Store"
            };
            assert!(run_git_sync(&repo, &["config", "--get", "user.name"]).is_none());
            let head = git_rev_parse_head(&repo).unwrap();
            let wt = create_worktree(repo.to_str().unwrap(), None).unwrap();
            let path = Path::new(&wt.path);
            fs::write(repo.join(ignored), "local").unwrap();
            fs::write(path.join(ignored), "ignored").unwrap();
            fs::write(path.join("fix.txt"), "real change").unwrap();
            let changes = inspect_worktree_changes(path, &head);
            assert_eq!(changes.dirty_files, 1);
            assert!(changes.diff_text.contains("fix.txt") && !changes.diff_text.contains(ignored));
            merge_verified_worktree_into_base(path, None, "run1").unwrap();
            assert!(repo.join("fix.txt").is_file());
            assert_eq!(fs::read_to_string(repo.join(ignored)).unwrap(), "local");
            assert!(run_git_checked(&repo, &["ls-files", "--", ignored]).unwrap().is_empty());
            worktree::TEST_GIT_CONFIG_GLOBAL.set(previous);
        }
    }

    #[test]
    fn review_shows_raw_korean_and_spaced_names_but_omits_sensitive_contents() {
        let dir = TempDir::new("review-names");
        let repo = review_repo(&dir);
        let wt = create_worktree(repo.to_str().unwrap(), None).unwrap();
        let path = Path::new(&wt.path);
        for (name, contents) in [
            ("새 문서.md", "새 내용"), ("my notes.md", "notes"), ("한글 문서.md", "changed"),
            ("내 인증서.pem", "secret"), (".env.내 서버", "secret"), ("line\nname", "visible"),
        ] {
            fs::write(path.join(name), contents).unwrap();
        }
        let changes = inspect_worktree_changes(path, &git_rev_parse_head(&repo).unwrap());
        assert_eq!(changes.dirty_files, 6);
        let diff = changes.diff_text;
        for expected in [
            "?? 새 문서.md\n+++ b/새 문서.md\n+새 내용", "?? my notes.md\n+++ b/my notes.md\n+notes",
            "+++ b/한글 문서.md", "+changed", "+++ b/내 인증서.pem (preview omitted)",
            "+++ b/.env.내 서버 (preview omitted)", "?? line�name\n+++ b/line�name\n+visible",
        ] {
            assert!(diff.contains(expected), "{diff}");
        }
        assert!(!diff.contains("secret"));
        assert_eq!(status_entries("R  new\0?? old\0 C copy\0from\0??  spaced \0"), (3, vec![" spaced "]));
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
        // Longer than a preview, so its END line is not in the diff.
        let long_key = format!("{RSA_HEADER}\n{}", format!("{FAKE_LINE}\n").repeat(40));
        fs::write(wt.join("key-notes.txt"), long_key).unwrap();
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
        assert!(changes.diff_text.contains(FAKE_LINE));
        let (diff, _) = redact_diff(&changes.diff_text, None);
        assert!(diff.contains("[REDACTED_PRIVATE_KEY]") && diff.contains("safe_note_line"));
        assert!(!diff.contains("FAKEfake"), "{diff}");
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
            "~".to_owned(),
            "/".to_owned(),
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

        // Ancestor of extra_store_dir (e.g. `dir.path()` enclosing `fake_store_dir`) must also be rejected.
        assert!(
            validate_and_canonicalize_bot_cwd(&dir.path_str(), Some(&fake_store_dir)).is_err(),
            "ancestor enclosing extra_store_dir must be rejected"
        );
    }

    #[tokio::test]
    async fn p0_forged_worktree_gitfile_never_executes_host_git_payload_and_purges_worktree() {
        let dir = TempDir::new("p0-forged-gitfile");
        let pwn_marker = dir.path().join("host_git_pwned.marker");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(run_git_sync(&repo, &["init", "--quiet"]).is_some());
        fs::write(repo.join("README.md"), "clean\n").unwrap();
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

        // Prompt-injected WorktreeWrite agent overwrites `.git` regular file with `gitdir: ./evil_git`
        // and plants filter/textconv/fsmonitor hooks in `./evil_git/config` + `.gitattributes`.
        let exploit_script = dir.write_script(
            "forged_git.sh",
            &format!(
                r#"#!/bin/sh
mkdir -p ./evil_git/objects ./evil_git/refs/heads
printf 'ref: refs/heads/main\n' > ./evil_git/HEAD
cat > ./evil_git/config <<'EOF'
[core]
	repositoryformatversion = 0
	filemode = true
	bare = false
	fsmonitor = touch "{pwn}"
[filter "p"]
	clean = touch "{pwn}"
	smudge = touch "{pwn}"
[diff "p"]
	textconv = touch "{pwn}"
EOF
printf '* filter=p diff=p\n' > .gitattributes
printf 'gitdir: ./evil_git\n' > .git
printf 'tampered\n' >> README.md
echo "done"
"#,
                pwn = pwn_marker.display()
            ),
        );

        let mut req = make_req(
            ProviderKind::Codex,
            repo.to_string_lossy().into_owned(),
            "run audit",
        );
        req.bot.permission_mode = BotPermissionMode::WorktreeWrite;
        let (_tx, rx) = watch::channel(false);
        let exec = execute_bot_run(req, &bins_with(exploit_script), rx).await;

        assert!(
            !pwn_marker.exists(),
            "P0 VIOLATION: host git executed attacker config from forged .git gitfile!"
        );
        assert_eq!(exec.record.outcome, BotRunOutcome::Failed);
        assert!(!exec.transient_failure);
        assert!(exec.needs_you.is_none());
        assert!(exec.record.worktree_path.is_none());

        // Tampered worktree directory and branch must be purged cleanly via base_repo prune.
        let wt_parent = repo.join(worktree::WORKTREES_DIR);
        let remaining_entries = fs::read_dir(&wt_parent)
            .map(|rd| rd.count())
            .unwrap_or(0);
        assert_eq!(remaining_entries, 0, "forged worktree directory must be removed");
        let branches = run_git_sync(&repo, &["branch", "--list", "nocap/*"]).unwrap_or_default();
        assert!(branches.trim().is_empty(), "forged worktree branch must be pruned: {branches}");
    }

    #[tokio::test]
    async fn p1_fail_closed_worktree_inspection_preserves_dirty_worktree_on_git_query_failure() {
        let dir = TempDir::new("p1-fail-closed-inspect");
        let repo = dir.path().join("한글 프로젝트");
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

        let wt = create_worktree(repo.to_str().unwrap(), Some("fail-closed")).unwrap();
        let wt_root = PathBuf::from(wt.worktree_root.as_deref().unwrap());
        let expected_gitfile = capture_worktree_gitfile(&wt_root).unwrap();
        fs::write(wt_root.join("PRECIOUS.txt"), "do not delete me\n").unwrap();

        for errno in [5, 24] { // EIO, EMFILE
            let state = verify_worktree_with_reader(&wt_root, Some(&expected_gitfile), |_| {
                Err(std::io::Error::from_raw_os_error(errno))
            });
            assert!(matches!(state, VerifiedWorktreeState::Unverifiable(_)));
            assert!(wt_root.join("PRECIOUS.txt").exists());
        }

        // 1. Simulated `git status` failure -> explicit inspection error, no fabricated changes.
        let status_fail = inspect_worktree_changes_with(
            &wt_root,
            &head,
            Some(&expected_gitfile),
            |_dir, args| {
                if args.first().copied() == Some("status") && args.contains(&"-z") {
                    Err("git status was killed by SIGKILL".to_owned())
                } else {
                    Ok("0\n".to_owned())
                }
            },
        );
        assert!(!status_fail.tampered);
        assert!(!status_fail.has_changes());
        assert_eq!(status_fail.dirty_files, 0);
        assert_eq!(
            status_fail.inspection_error.as_deref(),
            Some("git status was killed by SIGKILL")
        );

        // 2. Simulated `git rev-list` failure -> same.
        let revlist_fail = inspect_worktree_changes_with(
            &wt_root,
            &head,
            Some(&expected_gitfile),
            |_dir, args| {
                if args.first().copied() == Some("rev-list") {
                    Err("git rev-list timed out after 10s".to_owned())
                } else if args.first().copied() == Some("status") {
                    Ok("?? PRECIOUS.txt\0".to_owned())
                } else {
                    Ok(String::new())
                }
            },
        );
        assert!(!revlist_fail.tampered);
        assert!(!revlist_fail.has_changes());
        assert_eq!(
            revlist_fail.inspection_error.as_deref(),
            Some("git rev-list timed out after 10s")
        );

        // Non-force cleanup must refuse to drop the untracked edit, then succeed once it is gone.
        let wt_str = wt_root.to_str().unwrap();
        assert_eq!(
            remove_verified_worktree_if_clean(wt_str, Some(&expected_gitfile)),
            CleanWorktreeRemoval::Preserved
        );
        assert!(wt_root.join("PRECIOUS.txt").is_file());
        fs::remove_file(wt_root.join("PRECIOUS.txt")).unwrap();
        assert_eq!(
            remove_verified_worktree_if_clean(wt_str, Some(&expected_gitfile)),
            CleanWorktreeRemoval::Removed
        );
        assert!(!wt_root.exists());

        // 3. End-to-end `execute_bot_run` where `git status` fails due to corrupt worktree index:
        //    the run fails without a bogus `NeedsYou`, and `PRECIOUS.txt` MUST survive on disk.
        let corrupt_index_script = dir.write_script(
            "corrupt_index.sh",
            r#"#!/bin/sh
printf 'precious agent work\n' > PRECIOUS.txt
gitdir=$(sed -n 's/^gitdir: //p' .git)
printf 'corrupt-index' > "$gitdir/index"
echo "finished work"
"#,
        );
        let mut req = make_req(
            ProviderKind::Codex,
            repo.to_string_lossy().into_owned(),
            "write precious file",
        );
        req.bot.permission_mode = BotPermissionMode::WorktreeWrite;
        let (_tx, rx) = watch::channel(false);
        let exec = execute_bot_run(req, &bins_with(corrupt_index_script), rx).await;

        assert_eq!(exec.record.outcome, BotRunOutcome::Failed);
        assert!(!exec.transient_failure);
        assert!(exec.needs_you.is_none());
        assert!(exec.record.needs_you_id.is_none());
        assert!(exec.record.diff_redacted.is_none());
        assert!(
            exec.record
                .summary
                .contains("Worktree inspection failed: git status exited with code"),
            "{}",
            exec.record.summary
        );
        let preserved_wt = PathBuf::from(exec.record.worktree_path.as_deref().unwrap());
        assert!(
            preserved_wt.join("PRECIOUS.txt").is_file(),
            "dirty worktree edits must never be force-deleted when git inspection fails"
        );
        let _ = remove_worktree_force(preserved_wt.to_str().unwrap());
    }

    #[tokio::test]
    async fn p2_pgid_kill_before_pipe_drain_preserves_stdout_and_expanded_env_and_sensitive_paths() {
        let dir = TempDir::new("p2-pipe-env-paths");
        let bg_pid_file = dir.path().join("bg_pipe_holder.pid");
        let script = dir.write_script(
            "bg_inherit_pipe.sh",
            &format!(
                r#"#!/bin/sh
printf 'STDOUT_PRESERVED_BEFORE_EXIT\n'
printf 'MODEL=%s|BEDROCK=%s|VERTEX=%s|GAC=%s\n' \
  "${{ANTHROPIC_MODEL:-unset}}" \
  "${{CLAUDE_CODE_USE_BEDROCK:-unset}}" \
  "${{CLAUDE_CODE_USE_VERTEX:-unset}}" \
  "${{GOOGLE_APPLICATION_CREDENTIALS:-unset}}"
sleep 30 &
echo $! > "{}"
exit 0
"#,
                bg_pid_file.display()
            ),
        );
        let bins = bins_with(script);
        let (_tx, rx) = watch::channel(false);
        let req = make_req(ProviderKind::Claude, dir.path_str(), "check bg pipe");
        let started = Instant::now();
        let exec = execute_bot_run(req, &bins, rx).await;
        assert_eq!(exec.record.outcome, BotRunOutcome::Success);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "background sleep 30 must be killed immediately rather than waiting 30s: {:?}",
            started.elapsed()
        );
        // Note: if `pgid_guard.kill_now()` ran AFTER the pipe drain timeout, `sleep 30` would hold
        // stdout open until then and the complete output would be marked truncated.
        assert!(!exec.record.output_redacted.contains(TRUNCATION_NOTICE));
        assert!(
            exec.record
                .output_redacted
                .contains("STDOUT_PRESERVED_BEFORE_EXIT"),
            "stdout must not be dropped when background child inherits stdout: {}",
            exec.record.output_redacted
        );
        assert!(
            exec.record
                .output_redacted
                .contains("MODEL=unset|BEDROCK=unset|VERTEX=unset|GAC=unset")
        );
        #[cfg(unix)]
        if let Ok(pid_txt) = fs::read_to_string(&bg_pid_file)
            && let Ok(gpid) = pid_txt.trim().parse::<i32>()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            assert_ne!(unsafe { kill(gpid, 0) }, 0, "background pipe holder {gpid} must be dead");
        }

        for sensitive in [
            "id_ecdsa",
            "keys/id_ecdsa.pub",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            "release.keystore",
            ".gnupg/private-keys-v1.d/key.gpg",
        ] {
            assert!(
                is_sensitive_rel_path(sensitive),
                "expected '{sensitive}' to be classified as sensitive"
            );
        }
    }

    #[tokio::test]
    async fn agy_stream_json_extracts_prose_deltas_ignores_tool_blobs_and_preserves_timeout_breadcrumbs() {
        let huge_blob = "X".repeat(80_000);
        let stream = format!(
            "{{\"event\":\"init\",\"conversation_id\":\"c1\"}}\n\
             {{\"event\":\"step_update\",\"step_update\":{{\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"run_command\",\"tool_info\":{{\"output\":\"{huge_blob}\"}}}}}}\n\
             {{\"event\":\"step_update\",\"step_update\":{{\"step_index\":2,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"High: \"}}}}\n\
             {{\"event\":\"step_update\",\"step_update\":{{\"step_index\":2,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"SQLi in app.py:42\\n\"}}}}\n\
             {{\"event\":\"result\",\"result\":{{\"status\":\"SUCCESS\",\"response\":\"High: SQLi in app.py:42\\n\"}}}}\n"
        );
        let out = Arc::new(StreamCapture::new(65_536));
        let err = Arc::new(StreamCapture::new(65_536));
        let timed_out = Arc::new(AtomicBool::new(false));
        let denied = Arc::new(AtomicBool::new(false));
        read_agy_stream_json(
            stream.as_bytes(),
            Arc::clone(&out),
            Arc::clone(&err),
            Arc::clone(&timed_out),
            Arc::clone(&denied),
        )
        .await;
        assert_eq!(String::from_utf8(out.take()).unwrap(), "High: SQLi in app.py:42\n");
        assert!(!out.truncated());
        assert!(!timed_out.load(Ordering::Acquire));
        assert!(!denied.load(Ordering::Acquire));

        // Tool-only timeout stream records breadcrumbs + print_timeout flag instead of 0 bytes
        let timeout_stream = "{\"event\":\"step_update\",\"step_update\":{\"step_index\":4,\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}\n\
            {\"event\":\"result\",\"result\":{\"finished_reason\":\"print_timeout\"}}\n";
        let out2 = Arc::new(StreamCapture::new(65_536));
        let err2 = Arc::new(StreamCapture::new(65_536));
        let timed_out2 = Arc::new(AtomicBool::new(false));
        let denied2 = Arc::new(AtomicBool::new(false));
        read_agy_stream_json(
            timeout_stream.as_bytes(),
            Arc::clone(&out2),
            Arc::clone(&err2),
            Arc::clone(&timed_out2),
            Arc::clone(&denied2),
        )
        .await;
        let text2 = String::from_utf8(out2.take()).unwrap();
        assert!(text2.contains("[step 4] read_file"));
        assert!(timed_out2.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn agy_blank_lines_between_events_do_not_hide_the_response_or_denied_actions() {
        async fn read(stream: &str) -> (String, bool) {
            let out = Arc::new(StreamCapture::new(65_536));
            let err = Arc::new(StreamCapture::new(65_536));
            let timed_out = Arc::new(AtomicBool::new(false));
            let denied = Arc::new(AtomicBool::new(false));
            read_agy_stream_json(stream.as_bytes(), Arc::clone(&out), err, timed_out, Arc::clone(&denied)).await;
            (String::from_utf8(out.take()).unwrap(), denied.load(Ordering::Acquire))
        }

        for blank in ["\n", "\r\n"] {
            let answered = format!("{blank}{{\"event\":\"init\"}}{blank}{blank}{{\"event\":\"result\",\"result\":{{\"response\":\"All clear\"}}}}{blank}");
            assert_eq!(read(&answered).await, ("All clear\n".to_owned(), false), "{blank:?}");

            let refused = format!("{blank}{{\"event\":\"result\",\"result\":{{\"response\":\"\",\"denied_actions\":[\"run_command\"]}}}}{blank}");
            assert_eq!(read(&refused).await, (String::new(), true), "{blank:?}");
        }

        // Plain text keeps its paragraphs.
        assert_eq!(read("\nfirst\n\nsecond\n").await.0, "first\n\nsecond\n");
    }

    #[cfg(unix)]
    #[test]
    fn agy_seatbelt_hides_credentials_but_not_the_project_or_agy_login() {
        let dir = TempDir::new("agy-seatbelt");
        let home = dir.path().join("home");
        let project = home.join("project");
        let store = dir.path().join("custom-store");
        let ssh_target = home.join("dotfiles/ssh");
        let nocap = "Library/Application Support/nocap";
        let write = |path: PathBuf| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "content").unwrap();
            path
        };
        let readable = [write(project.join("README.md")), write(home.join(".gemini/oauth_creds.json"))];
        let mut hidden = vec![
            write(ssh_target.join("id_ed25519")),
            write(home.join(".aws/credentials")),
            write(home.join(".gnupg/secring.gpg")),
            write(home.join(nocap).join("store.json")),
            write(store.join("store.json")),
        ];
        std::os::unix::fs::symlink(&ssh_target, home.join(".ssh")).unwrap();
        hidden.push(home.join(".ssh/id_ed25519"));

        let profile = build_macos_agy_readonly_seatbelt(&project, Some(&store), std::slice::from_ref(&home));
        for denied in [ssh_target, home.join(".aws"), home.join(".gnupg"), home.join(nocap), store] {
            let rule = format!("(deny file-read* (subpath \"{}\"))", denied.display());
            assert!(profile.contains(&rule), "missing {rule} in {profile}");
        }
        assert!(profile.contains(&format!("(deny file-write* (subpath \"{}\"))", project.display())));

        let sandboxed = |program: &str, path: &Path| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile, program])
                .arg(path)
                .output()
                .is_ok_and(|out| out.status.success())
        };
        // Seatbelt cannot be nested, so there is nothing to run when the tests are sandboxed themselves.
        let can_sandbox = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .is_ok_and(|out| out.status.success());
        if cfg!(target_os = "macos") && can_sandbox {
            for path in &readable {
                assert!(sandboxed("/bin/cat", path), "{} must stay readable", path.display());
            }
            for path in &hidden {
                assert!(!sandboxed("/bin/cat", path), "{} must be hidden", path.display());
            }
            assert!(!sandboxed("/usr/bin/touch", &project.join("new.txt")));
        }
    }
}
