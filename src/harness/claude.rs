use super::*;
use std::collections::HashSet;
use std::fmt::Write as _;

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const MANUAL_MODE_SINCE: (u64, u64, u64) = (2, 1, 336);
const DIFF_LINES: usize = 400;
const PERMISSION_MODES: [&str; 6] = ["default", "acceptEdits", "plan", "auto", "dontAsk", "bypassPermissions"];
const SCRUB_ENV: [&str; 7] = [
    "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY",
];
const INTERNAL_OR_TUI: &[&str] = &[
    "agents", "auto-mode-setup", "color", "config", "design-consent", "design-revoke",
    "doctor", "focus", "heapdump", "reload-plugins", "team-onboarding", "workflow-launch-exec",
];
pub(super) const SIDE_QUESTION_UNSUPPORTED: &str = "side_question_unsupported";
const SIDE_QUESTION_TIMEOUT: Duration = Duration::from_secs(120);
const MODELS_CACHE_VERSION: u32 = 1;
/// A successful `initialize` probe is trusted this long before it is refreshed in the background.
const MODELS_REPROBE_AFTER_SECS: u64 = 6 * 3600;
/// After an attempt (successful or not) against the same CLI version, unforced probes wait this long.
const PROBE_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const PROBE_REQUEST: &str = "{\"type\":\"control_request\",\"request_id\":\"c1\",\"request\":{\"subtype\":\"initialize\",\"hooks\":null}}\n";

/// On-disk snapshot of the last model/command catalog the Claude CLI advertised, so the picker is right at startup.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct ClaudeModelsCache {
    version: u32,
    cli_version: String,
    probed_at_unix: u64,
    models: Vec<ModelOption>,
    #[serde(default)]
    commands: Vec<String>,
}

#[derive(Default)]
struct ClaudeProbeState {
    last_attempt: Option<Instant>,
    probed_at_unix: Option<u64>,
    probed_version: Option<String>,
    /// The last `--version` answer and the file that gave it, if [`names_version`] holds for them.
    installed: Option<(BinaryFingerprint, String)>,
}

/// Whether `path` contains the version number `version` starts with, as `…/versions/2.1.358` does. Updating such an
/// install changes the path. Any other file may be a shim that stays the same while the CLI behind it is updated.
fn names_version(path: &Path, version: &str) -> bool {
    version.split_whitespace().next()
        .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()) && path.iter().any(|part| part == n))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn command_names(commands: &Value) -> Vec<String> {
    array(commands)
        .filter_map(|c| c.as_str().map(str::to_owned).or_else(|| string(c, "name")))
        .filter(|name| !commands::is_blocked_cloud_slash(Provider::Claude, name))
        .collect()
}

pub(super) struct ClaudeManager {
    bin: PathBuf,
    commands: Mutex<Vec<String>>,
    models: Mutex<Vec<ModelOption>>,
    cache_path: OnceLock<PathBuf>,
    probe_state: Mutex<ClaudeProbeState>,
    probe_lock: tokio::sync::Mutex<()>,
    /// Serialises snapshot + write in [`Self::save_cache`] so a stale snapshot never overwrites a newer one.
    /// Lock order: `cache_lock` first, then `models` / `commands` / `probe_state` one at a time (never nested).
    cache_lock: Mutex<()>,
}
impl ClaudeManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin, commands: Mutex::default(), models: Mutex::default(),
            cache_path: OnceLock::new(), probe_state: Mutex::default(), probe_lock: tokio::sync::Mutex::default(),
            cache_lock: Mutex::default(),
        }
    }
    pub(super) fn bin(&self) -> &Path { &self.bin }
    fn effort(&self, s: &ClaudeSettings) -> Option<String> {
        let learned = lock(&self.models).clone();
        let catalog = if learned.is_empty() { fallback_models() } else { learned };
        resolve_effort(&catalog, s.model.as_deref(), s.effort.as_deref())
    }
    /// Points the model cache at `path` and loads whatever valid catalog it already holds.
    pub(super) fn configure_cache_path(&self, path: PathBuf) {
        let cached = std::fs::read(&path).ok()
            .and_then(|bytes| serde_json::from_slice::<ClaudeModelsCache>(&bytes).ok())
            .filter(|c| c.version == MODELS_CACHE_VERSION);
        if self.cache_path.set(path).is_err() { return; }
        let Some(cache) = cached else { return };
        let models: Vec<ModelOption> = cache.models.into_iter()
            .filter(|m| valid_cli_value(&m.id) && !m.display_name.trim().is_empty())
            .collect();
        if models.is_empty() { return; }
        let commands: Vec<String> = cache.commands.into_iter()
            .filter(|n| !n.trim().is_empty() && !commands::is_blocked_cloud_slash(Provider::Claude, n))
            .collect();
        {
            let mut known = lock(&self.models);
            if known.is_empty() { *known = models; }
        }
        if !commands.is_empty() {
            let mut known = lock(&self.commands);
            if known.is_empty() { *known = commands; }
        }
        let mut st = lock(&self.probe_state);
        if st.probed_version.is_none() {
            st.probed_version = Some(cache.cli_version);
            st.probed_at_unix = (cache.probed_at_unix > 0).then_some(cache.probed_at_unix);
        }
    }
    pub(super) async fn probe(&self, home: Option<PathBuf>, force: bool) -> ProviderCapabilities {
        self.probe_with_timeout(home, force, CLI_PROBE_TIMEOUT).await
    }
    async fn probe_with_timeout(&self, home: Option<PathBuf>, force: bool, patience: Duration) -> ProviderCapabilities {
        let mut cap = capability(Provider::Claude, HarnessSurface::ClaudeStreamJson);
        let version = self.cli_version(force, patience).await;
        if let Ok(v) = &version && self.wants_probe(Some(v), force) {
            self.probe_initialize(Some(v), force, patience).await;
        }
        (cap.slash_commands, cap.slash_command_entries) =
            command_catalog(Provider::Claude, home, self.live_commands()).await;
        match version {
            Ok(v) => {
                cap.cli_version = Some(v);
                cap.models_stale = lock(&self.probe_state).probed_at_unix.is_none();
            }
            Err("rpc_timeout") => cap.models_stale = true,
            Err(reason) => return unavailable(cap, reason.into()),
        }
        let learned = lock(&self.models).clone();
        cap.models = if learned.is_empty() { fallback_models() } else { learned };
        cap.permission_modes = PERMISSION_MODES.map(String::from).to_vec();
        if manual_supported(cap.cli_version.as_deref()) { cap.permission_modes.insert(1, "manual".into()); }
        cap
    }
    /// The installed CLI's version. An unforced call reuses the last answer while the same file is installed.
    async fn cli_version(&self, force: bool, patience: Duration) -> std::result::Result<String, &'static str> {
        // Read before the spawn: if an update lands meanwhile, the stored file no longer matches and is asked again.
        let binary = binary_fingerprint(&self.bin);
        let known = lock(&self.probe_state).installed.as_ref()
            .filter(|(file, _)| !force && Some(file) == binary.as_ref())
            .map(|(_, v)| v.clone());
        if let Some(v) = known { return Ok(v); }
        let out = timeout(
            patience,
            cli_command(&self.bin).arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).output(),
        ).await;
        let version = match out {
            Ok(Ok(v)) if v.status.success() => Ok(String::from_utf8_lossy(&v.stdout).trim().to_owned()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err("cli_missing"),
            Err(_) => Err("rpc_timeout"),
            _ => Err("version_probe_failed"),
        };
        lock(&self.probe_state).installed = version.as_ref().ok().zip(binary)
            .filter(|(v, file)| names_version(&file.path, v))
            .map(|(v, file)| (file, v.clone()));
        version
    }
    /// Whether the advertised catalog is missing, stale, or from another CLI version — without
    /// re-spawning more than once per [`PROBE_RETRY_BACKOFF`] for the same version.
    fn wants_probe(&self, cli_version: Option<&str>, force: bool) -> bool {
        if force { return true; }
        let no_models = lock(&self.models).is_empty();
        let st = lock(&self.probe_state);
        let same_version = st.probed_version.as_deref() == cli_version;
        // `probed_version` is only unknown here when a live thread's `initialize` (whose CLI version was never
        // read) set `last_attempt`: that reply already reflects the installed binary, so don't spawn a duplicate.
        let comparable = same_version || st.probed_version.is_none();
        if comparable && st.last_attempt.is_some_and(|at| at.elapsed() < PROBE_RETRY_BACKOFF) { return false; }
        no_models || !same_version
            || st.probed_at_unix.is_none_or(|at| unix_now().saturating_sub(at) >= MODELS_REPROBE_AFTER_SECS)
    }
    /// Runs a throwaway `claude -p` just long enough to read its `initialize` reply (models + commands).
    async fn probe_initialize(&self, cli_version: Option<&str>, force: bool, patience: Duration) {
        let _serial = self.probe_lock.lock().await;
        if !force && !self.wants_probe(cli_version, false) { return; }
        let reply = self.initialize_reply(patience).await;
        let parsed = reply.map(|r| (parse_models(&r["models"]), command_names(&r["commands"])));
        let mut st = lock(&self.probe_state);
        st.last_attempt = Some(Instant::now());
        st.probed_version = cli_version.map(str::to_owned);
        match parsed {
            Some((models, commands)) if !models.is_empty() => {
                st.probed_at_unix = Some(unix_now());
                drop(st);
                *lock(&self.models) = models;
                if !commands.is_empty() { *lock(&self.commands) = commands; }
                self.save_cache();
            }
            _ => st.probed_at_unix = None,
        }
    }
    async fn initialize_reply(&self, patience: Duration) -> Option<Value> {
        struct EphemeralProbeDir(std::path::PathBuf);
        impl EphemeralProbeDir {
            fn new() -> std::io::Result<Self> {
                let p = std::env::temp_dir().join(format!("nocap-claude-probe-{}", uuid::Uuid::new_v4()));
                let mut b = std::fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
                b.create(&p)?;
                Ok(Self(p))
            }
        }
        impl Drop for EphemeralProbeDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

        // Declared before `child` and `group` so reverse drop order kills the process group,
        // reaps `child`, and deletes the ephemeral working directory last.
        let probe_dir = EphemeralProbeDir::new().ok()?;
        let mut cmd = cli_command(&self.bin);
        cmd.args([
            "-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json",
            "--permission-prompt-tool", "stdio", "--no-session-persistence",
            r#"--settings={"disableRemoteControl":true,"remoteControlAtStartup":false}"#,
        ]);
        for var in SCRUB_ENV { cmd.env_remove(var); }
        // Own process group, so MCP stdio servers and hooks the CLI spawns die with it on every exit path.
        cmd.process_group(0);
        cmd.current_dir(&probe_dir.0)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
        let mut child = cmd.spawn().ok()?;
        // Declared after `child` so that, if this future is dropped mid-probe, the group is killed first
        // (while the unreaped leader still pins the pgid) and `kill_on_drop` then reaps the leader.
        let Some(group) = child.id().map(|pid| ClaudeProcessGroup(pid as i32)) else {
            let _ = child.kill().await;
            return None;
        };
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let reply = timeout(patience, async move {
            let (mut stdin, stdout) = (stdin?, stdout?);
            stdin.write_all(PROBE_REQUEST.as_bytes()).await.ok()?;
            stdin.flush().await.ok()?;
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                let r = &v["response"];
                if v["type"] != "control_response" || r["request_id"].as_str().is_some_and(|id| id != "c1") { continue; }
                return (r["subtype"] == "success").then(|| r["response"].clone());
            }
            drop(stdin);
            None
        }).await.ok().flatten();
        drop(group);
        let _ = child.kill().await;
        let _ = child.wait().await;
        reply
    }
    fn save_cache(&self) {
        let Some(path) = self.cache_path.get() else { return };
        let _guard = lock(&self.cache_lock);
        let models = lock(&self.models).clone();
        if models.is_empty() { return; }
        let commands = lock(&self.commands).clone();
        let (cli_version, probed_at_unix) = {
            let st = lock(&self.probe_state);
            (st.probed_version.clone().unwrap_or_default(), st.probed_at_unix.unwrap_or(0))
        };
        let cache = ClaudeModelsCache { version: MODELS_CACHE_VERSION, cli_version, probed_at_unix, models, commands };
        if let Ok(bytes) = serde_json::to_vec(&cache) { let _ = write_private_file(path, &bytes); }
    }
    pub(super) fn live_commands(&self) -> Vec<String> { lock(&self.commands).clone() }
    fn learn(&self, m: &HarnessManager, response: &Value) {
        lock(&self.probe_state).last_attempt = Some(Instant::now());
        let models = parse_models(&response["models"]);
        let commands = command_names(&response["commands"]);
        let mut changed = false;
        let fresh_models = !models.is_empty();
        if fresh_models {
            let mut known = lock(&self.models);
            changed = *known != models;
            *known = models;
        }
        if !commands.is_empty() {
            let mut known = lock(&self.commands);
            if known.is_empty() { *known = commands; changed = true; }
        }
        // A live `initialize` reply is as fresh as a probe: stamp it so the cache isn't re-probed as stale.
        if fresh_models { lock(&self.probe_state).probed_at_unix = Some(unix_now()); }
        if changed { *lock(&m.inner.capability_cache) = None; }
        if changed || fresh_models { self.save_cache(); }
    }
    pub(super) async fn launch(
        &self, m: &HarnessManager, id: &str, cwd: Option<&str>, resume: Option<&str>, s: &ClaudeSettings,
    ) -> Result<()> {
        if resume.is_some_and(|r| !valid_resume_id(r)) { return Err("invalid_resume_id".into()); }
        validate_settings(&ProviderSettings::Claude(s.clone()))?;
        let mut cmd = cli_command(&self.bin);
        cmd.args([
            "-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json",
            "--include-partial-messages", "--permission-prompt-tool", "stdio",
            r#"--settings={"disableRemoteControl":true,"remoteControlAtStartup":false}"#,
        ]);
        let mode = s.permission_mode.as_deref().filter(|m| *m != "default");
        let effort = self.effort(s);
        for (flag, val) in [("--model", s.model.as_deref()), ("--effort", effort.as_deref()), ("--permission-mode", mode), ("--resume", resume)] {
            if let Some(val) = val { cmd.arg(format!("{flag}={val}")); }
        }
        if resume.is_some() && s.api_credit_account_id.is_none()
            && supports_version(self.cli_version(false, Duration::from_millis(m.inner.patience.load(Ordering::Relaxed))).await.ok().as_deref(), (2, 1, 341))
        {
            cmd.arg("--allow-account-switch");
        }
        if !s.allowed_tools.is_empty() { cmd.arg(format!("--allowedTools={}", s.allowed_tools.join(","))); }
        for var in SCRUB_ENV { cmd.env_remove(var); }
        let token = if let Some(selector) = s.api_credit_account_id.as_deref() {
            let env = m.resolve_claude_api_key(id, selector).await?;
            cmd.env("ANTHROPIC_API_KEY", &env.api_key_or_token);
            if let Some(url) = env.base_url { cmd.env("ANTHROPIC_BASE_URL", url); }
            m.reset_thread_claude_api_account(id, (!env.tracked_by_proxy).then_some(env.account_id));
            Some(ClaudeApiToken { token: env.api_key_or_token, revoke: lock(&m.inner.claude_token_revoke).clone() })
        } else {
            m.revoke_claude_api_session(id);
            None
        };
        if let Some(cwd) = cwd { cmd.current_dir(cwd); }
        let revoke_on_err = token.as_ref().is_some_and(|t| t.revoke.is_none());
        let res = async {
            let (tid, mut stream) = (id.to_owned(), Stream::default());
            let pipe = Pipe::spawn(cmd, m, PipeOwner::Claude(id, token), move |m, p, msg| stream.frame(m, p, &tid, &msg))?;
            let response = match control(&pipe, json!({"subtype":"initialize","hooks":null})).await {
                Ok(r) => r,
                Err(e) => { pipe.close().await; return Err(launch_error(e, pipe.stderr_tail())); }
            };
            if key_billed(&response["account"]) || m.threads().get(id).is_some_and(|r| r.state.snapshot.thread.api_credit_route.is_some()) {
                pipe.login_disabled.store(true, Ordering::Release);
            }
            self.learn(m, &response);
            let reported = response["current_permission_mode"].as_str();
            if s.permission_mode.as_deref() == Some("default") && reported != Some("default")
                && let Err(e) = control(&pipe, json!({"subtype":"set_permission_mode","mode":"default"})).await
            {
                pipe.close().await;
                return Err(e);
            }
            if let Some(mode) = reported
                && (s.permission_mode.is_none() && valid_cli_value(mode)
                    || matches!(s.permission_mode.as_deref(), Some("auto" | "bypassPermissions" | "dontAsk"))
                        && matches!(mode, "default" | "manual"))
            {
                m.modify_summary(id, |thread| {
                    if let ProviderSettings::Claude(cs) = &mut thread.settings && cs.permission_mode == s.permission_mode {
                        cs.permission_mode = Some(mode.to_owned());
                    }
                });
            }
            Ok(())
        }.await;
        if res.is_err() && revoke_on_err { m.revoke_claude_api_session(id); }
        res
    }
}
fn fallback_models() -> Vec<ModelOption> {
    [
        ("claude-fable-5-2", "Fable 5.2", false), ("claude-opus-5-6", "Opus 5.6", true),
        ("claude-sonnet-5-6", "Sonnet 5.6", false), ("haiku", "Haiku", false),
    ]
        .into_iter()
        .map(|(id, name, is_default)| ModelOption {
            id: id.into(), display_name: name.into(), description: None, default_effort: None,
            supported_efforts: EFFORTS.map(String::from).to_vec(), service_tiers: vec![], is_default,
        })
        .collect()
}
fn parse_models(models: &Value) -> Vec<ModelOption> {
    let mut out: Vec<(String, ModelOption)> = Vec::new();
    for m in array(models) {
        let Some(id) = string(m, "value").or_else(|| string(m, "id")).filter(|id| valid_cli_value(id)) else { continue };
        let resolved = string(m, "resolvedModel").unwrap_or_else(|| id.clone());
        let option = ModelOption {
            display_name: string(m, "displayName").filter(|n| !n.trim().is_empty()).unwrap_or_else(|| id.clone()),
            description: string(m, "description"), default_effort: None, service_tiers: vec![],
            supported_efforts: array(&m["supportedEffortLevels"]).filter_map(|e| e.as_str().map(str::to_owned)).collect(),
            is_default: id == "default" || m["is_default"] == true || m["isDefault"] == true, id,
        };
        if let Some((_, known)) = out.iter_mut().find(|(kr, k)| *kr == resolved || k.id == resolved || *kr == option.id) {
            let is_default = known.is_default || option.is_default;
            if known.id == "default" { *known = option; }
            else if option.id != "default" && known.display_name == known.id { known.display_name = option.display_name; }
            known.is_default = is_default;
        } else {
            out.push((resolved, option));
        }
    }
    out.into_iter().map(|(_, o)| o).collect()
}
fn manual_supported(cli_version: Option<&str>) -> bool {
    supports_version(cli_version, MANUAL_MODE_SINCE)
}
fn supports_version(cli_version: Option<&str>, minimum: (u64, u64, u64)) -> bool {
    let mut p = cli_version.and_then(|v| v.split_whitespace().next()).unwrap_or_default().split('.').map(|s| s.parse::<u64>().ok());
    matches!((p.next(), p.next(), p.next()), (Some(Some(a)), Some(Some(b)), Some(Some(c))) if (a, b, c) >= minimum)
}
fn launch_error(error: String, stderr: Option<String>) -> String {
    if stderr.as_deref().is_some_and(|s| s.contains("No conversation found")) { "session_unavailable".into() } else { error }
}
pub(super) async fn control(p: &Pipe, request: Value) -> Result<Value> { control_within(p, request, p.patience()).await }
async fn control_within(p: &Pipe, request: Value, patience: Duration) -> Result<Value> {
    let id = format!("c{}", p.next.fetch_add(1, Ordering::Relaxed));
    p.rpc_within(id.clone(), json!({"type":"control_request","request_id":id,"request":request}), patience).await
}
fn unsupported(error: &str) -> bool {
    let e = error.to_lowercase();
    ["unsupported", "not supported", "unknown", "unrecognized", "not available"].iter().any(|s| e.contains(s))
}
fn side_answer(reply: &Value) -> Result<SideQuestionResponse> {
    let response = string(reply, "response").filter(|t| !t.trim().is_empty()).ok_or("side_question_failed")?;
    let fallback_notice = match &reply["refusal_fallback"] {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Bool(true) => Some("Answered by a fallback model after a refusal.".into()),
        v @ Value::Object(_) => ["message", "notice", "text"].iter().find_map(|k| string(v, k)).or_else(|| Some(v.to_string())),
        _ => None,
    };
    Ok(SideQuestionResponse { response, synthetic: reply["synthetic"].as_bool().unwrap_or(false), fallback_notice })
}
pub(super) async fn side_question(p: &Pipe, question: &str, history: &[SideExchange]) -> Result<SideQuestionResponse> {
    match control_within(p, json!({"subtype":"side_question","question":question,"history":history}), SIDE_QUESTION_TIMEOUT).await {
        Ok(reply) => side_answer(&reply),
        Err(e) if unsupported(&e) => Err(SIDE_QUESTION_UNSUPPORTED.into()),
        Err(e) => Err(e),
    }
}
pub(super) async fn live_settings(
    m: &HarnessManager, id: &str, old: &ClaudeSettings, new: &ClaudeSettings,
) -> Result<Option<String>> {
    if old.allowed_tools != new.allowed_tools { return Err("restart_required".into()); }
    let idle = {
        let threads = m.threads();
        threads.get(id).filter(|r| m.visible(r)).ok_or("thread_not_found")?.state.snapshot.thread.active_turn_id.is_none()
    };
    if old.api_credit_account_id != new.api_credit_account_id {
        if !idle { return Err("turn_active".into()); }
        m.revoke_claude_api_session(id);
        if let Ok(p) = m.pipe(id) { p.close().await; }
        return Ok(None);
    }
    let p = match m.pipe(id) { Ok(p) => p, Err(_) if idle => return Ok(None), Err(e) => return Err(e) };
    let mut resolved = None;
    if old.model != new.model {
        let reply = control(&p, json!({"subtype":"set_model","model":new.model})).await?;
        resolved = string(&reply, "model").filter(|model| !model.trim().is_empty());
        let running = resolved.clone().or_else(|| new.model.clone());
        m.modify_summary(id, |thread| {
            thread.model = running;
            if let ProviderSettings::Claude(cs) = &mut thread.settings { cs.model = new.model.clone(); }
        });
    }
    // After the model, which decides the levels there are: changing only the model can change the level too.
    let effort = m.inner.claude.effort(new);
    if m.inner.claude.effort(old) != effort
        && control(&p, json!({"subtype":"apply_flag_settings","settings":{"effortLevel":effort}})).await.is_err()
    {
        if idle {
            p.close().await;
            return Ok(resolved);
        }
        // The model has already changed, so only a level the user asked for is worth reporting.
        if old.effort != new.effort { return Err("restart_required".into()); }
    }
    if old.permission_mode != new.permission_mode {
        m.ensure_visible(id)?;
        control(&p, json!({"subtype":"set_permission_mode","mode":new.permission_mode.as_deref().unwrap_or("default")})).await?;
    }
    Ok(resolved)
}

#[derive(Default)]
struct Blocks {
    message: String,
    native: Option<String>,
    ids: HashMap<u64, String>,
    uncommitted: VecDeque<u64>,
    envelopes: HashMap<String, u64>,
}
impl Blocks {
    fn single_index(&mut self, envelope: Option<&str>, block: &Value) -> u64 {
        if let Some(&idx) = envelope.and_then(|u| self.envelopes.get(u)) { return idx; }
        let idx = self.uncommitted.pop_front()
            .or_else(|| block["id"].as_str().and_then(|id| self.ids.iter().find(|(_, k)| k.as_str() == id).map(|(&i, _)| i)))
            .unwrap_or_else(|| self.ids.keys().max().map_or(0, |i| i.saturating_add(1)));
        if let Some(u) = envelope { self.envelopes.insert(u.into(), idx); }
        idx
    }
    fn block_id(&mut self, index: u64, block: &Value) -> String {
        if self.message.is_empty() { self.message = uid(); }
        self.ids.entry(index).or_insert_with(|| string(block, "id").unwrap_or_else(|| format!("{}:{index}", self.message))).clone()
    }
}
fn key_billed(info: &Value) -> bool {
    info["apiKeySource"].as_str().is_some_and(|source| !matches!(source, "none" | "claude.ai" | "oauth"))
}

fn remaining_login_quota(info: &Value) -> Option<f64> {
    let aggregate = matches!(info["rateLimitType"].as_str(), Some("five_hour" | "seven_day"));
    [aggregate.then_some(info), info["unifiedWindows"].get("five_hour"), info["unifiedWindows"].get("seven_day")]
        .into_iter().flatten().filter_map(|v| v["utilization"].as_f64().filter(|u| (0.0..=1.0).contains(u)))
        .max_by(f64::total_cmp).map(|u| 100.0 - 100.0 * u)
}

fn login_limit_reached(kind: &str, v: &Value) -> bool {
    match kind {
        "rate_limit_event" => {
            let info = &v["rate_limit_info"];
            let aggregate = matches!(info["rateLimitType"].as_str(), None | Some("five_hour" | "seven_day" | "seven_day_sonnet" | "seven_day_opus" | "seven_day_haiku" | "seven_day_fable"));
            aggregate && info["status"] == "rejected" || remaining_login_quota(info) == Some(0.0)
        }
        "assistant" => matches!(v["error"].as_str(), Some("rate_limit" | "rate_limit_error" | "usage_limit_exceeded")),
        "result" if v["is_error"] == true || v["subtype"].as_str().is_some_and(|s| s.starts_with("error")) =>
            usage_limit_error(&v["error"]) || array(&v["errors"]).any(usage_limit_error) || usage_limit_error(&v["result"]),
        _ => false,
    }
}

fn parse_rate_limit(info: &Value, previous: Option<&LiveRateLimit>) -> Option<LiveRateLimit> {
    let window_label = string(info, "rateLimitType").filter(|l| !l.trim().is_empty());
    if window_label.is_none() && previous.and_then(|r| r.window_label.as_deref()) == Some("seven_day") { return None; }
    Some(LiveRateLimit {
        status: string(info, "status")?, window_label, utilization: info["utilization"].as_f64(),
        resets_at: string(info, "resetsAt").or_else(|| limit_reset(info).map(|d| d.to_rfc3339())),
    })
}

/// Most subagent (and, separately, helper) streams remembered at once; the one quiet the longest goes first.
const MAX_LANES: usize = 1024;

/// Whose message a frame continues. Helpers have an agent ID but no tool call to nest under.
#[derive(Clone, Copy)]
enum Lane<'a> { Main, Call(&'a str), Helper(&'a str) }
impl<'a> Lane<'a> {
    fn of(parent: Option<&'a str>, agent: &'a Value) -> Self {
        match parent {
            Some(p) => Self::Call(p),
            None if agent.is_null() => Self::Main,
            None => Self::Helper(agent.as_str().unwrap_or_default()),
        }
    }
    fn parent(self) -> Option<&'a str> { if let Self::Call(p) = self { Some(p) } else { None } }
}

#[derive(Default)]
struct Stream {
    main: Blocks,
    /// By tool call, with the `clock` of the last use. Only `MAX_LANES` ends an entry: background agents keep
    /// streaming after their `tool_result` and the turn's `result`, and losing one mid-message splits or overwrites its items.
    sub: HashMap<String, (u64, Blocks)>,
    /// The same, by agent ID.
    helpers: HashMap<String, (u64, Blocks)>,
    clock: u64,
    parent_turns: HashMap<String, String>,
    /// The model `init` last named: the configured one, repeated every turn.
    announced: Option<String>,
    /// The model of the latest top-level answer in this turn.
    answering: Option<String>,
}
type TurnResultContext = (Option<String>, Option<(Option<String>, bool)>);

impl Stream {
    fn blocks(&mut self, lane: Lane<'_>) -> &mut Blocks {
        let (lanes, key) = match lane {
            Lane::Main => return &mut self.main,
            Lane::Call(id) => (&mut self.sub, id),
            Lane::Helper(id) => (&mut self.helpers, id),
        };
        self.clock += 1;
        if !lanes.contains_key(key) {
            if lanes.len() >= MAX_LANES {
                let oldest = lanes.iter().min_by_key(|(_, (used, _))| *used).map(|(k, _)| k.clone());
                if let Some(k) = oldest { lanes.remove(&k); }
            }
            lanes.insert(key.to_owned(), Default::default());
        }
        let (used, blocks) = lanes.get_mut(key).unwrap();
        *used = self.clock;
        blocks
    }
    fn cache_turn(&mut self, id: &str, turn: &str) {
        if self.parent_turns.len() > 1024 { self.parent_turns.clear(); }
        self.parent_turns.insert(id.to_owned(), turn.to_owned());
    }
    fn make_block(&mut self, id: String, turn: Option<&str>, parent: Option<&str>, b: &Value) -> ChatItem {
        let i = block(id, turn, parent.map(str::to_owned), b);
        if matches!(i.kind, ChatItemKind::Subagent | ChatItemKind::ToolCall) && let Some(t) = turn { self.cache_turn(&i.id, t); }
        i
    }
    fn resolve_context(
        &mut self, m: &HarnessManager, id: &str, parent: Option<&str>, need_turn: bool, need_result: bool,
    ) -> Option<TurnResultContext> {
        let cached = need_turn.then(|| parent.and_then(|p| self.parent_turns.get(p).cloned())).flatten();
        let threads = m.threads();
        let r = threads.get(id).filter(|r| m.visible(r))?;
        let turn = if !need_turn { None } else if cached.is_some() { cached } else {
            let found = parent.and_then(|pid| r.state.snapshot.items.iter().rev().find(|i| i.id == pid).and_then(|i| i.turn_id.clone()));
            if let (Some(pid), Some(t)) = (parent, found.as_deref()) { self.cache_turn(pid, t); }
            found.or_else(|| r.state.snapshot.thread.active_turn_id.clone())
        };
        let res = need_result.then(|| (r.state.snapshot.thread.model.clone(), r.state.snapshot.thread.status == ThreadRunStatus::Stopping));
        Some((turn, res))
    }
    #[optimize(speed)]
    fn frame(&mut self, m: &HarnessManager, p: &Arc<Pipe>, id: &str, v: &Value) {
        let Some(kind) = v["type"].as_str() else { return };
        if kind == "stream_event" {
            let e = &v["event"];
            match e["type"].as_str() {
                Some("content_block_delta") if !matches!(e["delta"]["type"].as_str(), Some("text_delta" | "thinking_delta")) => return,
                Some("message_start" | "content_block_start" | "content_block_delta") => {}
                Some("message_delta") if e["delta"]["stop_reason"] == "tool_use" => {}
                _ => return,
            }
        }
        let parent = v["parent_tool_use_id"].as_str();
        let need_turn = !matches!(kind, "control_response" | "control_cancel_request")
            && !(kind == "system" && v["subtype"] == "init")
            && !(kind == "stream_event" && v["event"]["type"] == "message_start");
        let Some((turn, res_meta)) = self.resolve_context(m, id, parent, need_turn, kind == "result") else { return };
        let turn = turn.as_deref();
        if kind == "system" && v["subtype"] == "init" && key_billed(v) { p.login_disabled.store(true, Ordering::Release); }
        if login_limit_reached(kind, v) {
            let model = m.thread_model(id);
            let info = &v["rate_limit_info"];
            let scope = info["rateLimitType"].as_str().and_then(|t| t.strip_prefix("seven_day_"));
            if scope.is_none_or(|s| model.as_ref().is_some_and(|name| name.to_ascii_lowercase().contains(s))) {
                let reset = [info, &info["unifiedWindows"]["five_hour"], &info["unifiedWindows"]["seven_day"]].into_iter()
                    .filter(|w| w["status"] == "rejected" || w["utilization"].as_f64() == Some(1.0)).filter_map(limit_reset).max();
                // Without a model in its name, the limit holds for all of them.
                p.report_login_meter(None, scope.and(model.as_deref()), reset);
            }
        }
        else if kind == "rate_limit_event" && let Some(rem) = remaining_login_quota(&v["rate_limit_info"]) {
            p.report_login_meter(Some(rem), m.thread_model(id).as_deref(), None);
        }
        match kind {
            "control_response" => {
                let r = &v["response"];
                if let Some(key) = r["request_id"].as_str() {
                    let reply = if r["subtype"] == "success" { Ok(r["response"].clone()) }
                        else { Err(string(r, "error").unwrap_or_else(|| "control_error".into())) };
                    p.reply(key, reply, m);
                }
            }
            "system" if v["subtype"] == "init" => {
                if m.bind(id, p, string(v, "session_id")) && let Some(model) = string(v, "model") && self.announced.as_ref() != Some(&model) {
                    record_model(m, p, id, &model, |known| known == model);
                    self.announced = Some(model);
                }
                if let Some(mut cmds) = v["slash_commands"].as_array()
                    .and_then(|a| a.iter().map(|c| c.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
                {
                    let bare = |name: &str| name.trim_start_matches('/').to_lowercase();
                    let terminal: HashSet<String> = array(&v["terminal_slash_commands"]).filter_map(Value::as_str).map(bare).collect();
                    cmds.retain(|name| {
                        let k = bare(name);
                        !k.starts_with("__") && !terminal.contains(&k) && !INTERNAL_OR_TUI.contains(&k.as_str())
                    });
                    let changed = {
                        let mut known = lock(&m.inner.claude.commands);
                        let changed = *known != cmds;
                        if changed { *known = cmds; }
                        changed
                    };
                    if changed {
                        *lock(&m.inner.capability_cache) = None;
                        m.inner.claude.save_cache();
                    }
                }
            }
            "system" if v["subtype"] == "local_command_output" => {
                let Some(text) = tool_result_text(&v["content"]).filter(|t| !t.trim().is_empty()) else { return };
                publish_completed(m, id, turn, v, ChatItemKind::Message, None, text);
            }
            "system" if v["subtype"] == "compact_boundary" => {
                publish_completed(m, id, turn, v, ChatItemKind::Artifact, Some("compact_boundary"), "Conversation compacted".into());
            }
            "stream_event" => {
                let lane = Lane::of(parent, &v["agent_id"]);
                if matches!(lane, Lane::Main) && v["event"]["type"] == "message_start" { self.answered_by(m, p, id, &v["event"]["message"], true); }
                self.partial(m, id, turn, lane, v);
            }
            "assistant" => {
                let lane = Lane::of(parent, &v["agent_id"]);
                if matches!(lane, Lane::Main) { self.answered_by(m, p, id, &v["message"], false); }
                self.assistant(m, id, turn, lane, v);
            }
            "user" => {
                for b in array(&v["message"]["content"]).filter(|b| b["type"] == "tool_result") {
                    let Some(tool) = b["tool_use_id"].as_str() else { continue };
                    let (output, result, detail) = (tool_result_text(&b["content"]), b.clone(), v["tool_use_result"].clone());
                    m.publish(id, turn, |r| {
                        let mut i = r.state.snapshot.items.iter().rev().find(|i| i.id == tool).cloned()
                            .unwrap_or_else(|| item(tool.into(), turn, ChatItemKind::ToolCall, json!({})));
                        i.status = Some(if b["is_error"] == true { "failed" } else { "completed" }.into());
                        // Claude reads what was sent during the turn together with the first results that come after it.
                        i.timestamp = now();
                        if let Some(output) = output { i.text = output; }
                        i.metadata["tool_result"] = result;
                        i.metadata["tool_use_result"] = detail;
                        Some(Payload::ItemUpserted { item: i })
                    });
                }
            }
            "control_request" => tool_request(m, p, id, turn, v),
            "control_cancel_request" => m.cancel_native(p, &v["request_id"], Some(id)),
            "rate_limit_event" if !p.old_login() => m.publish(id, turn, |r| {
                Some(Payload::RateLimitUpdated {
                    rate_limit: parse_rate_limit(&v["rate_limit_info"], r.state.snapshot.rate_limit.as_ref())?,
                })
            }),
            "result" => {
                let answered = self.answering.take();
                if let Some(turn) = turn {
                    let (model, stopping) = res_meta.unwrap_or((None, false));
                    let mut u = usage(&v["usage"]);
                    u.total_cost_usd = v["total_cost_usd"].as_f64();
                    m.record_claude_api_turn_spend(id, answered.or(model).as_deref().unwrap_or("claude"), u.input_tokens, u.output_tokens, u.total_cost_usd);
                    m.publish_event(id, Some(turn), Payload::TokenUsageUpdated { usage: u });
                    let is_err = v["is_error"] == true || v["subtype"].as_str().is_some_and(|s| s.starts_with("error"));
                    let (status, error) = if stopping || v["stop_reason"] == "interrupted" { ("interrupted", None) }
                        else if is_err { ("failed", Some(failure(v))) } else { ("completed", None) };
                    m.finish(id, turn, status, error);
                }
                self.main = Blocks::default();
            }
            _ => {}
        }
    }
    fn answered_by(&mut self, m: &HarnessManager, p: &Pipe, id: &str, message: &Value, starts: bool) {
        // `<synthetic>` marks text the CLI wrote itself, such as an API error.
        let Some(model) = message["model"].as_str().filter(|n| valid_cli_value(n) && *n != "<synthetic>") else { return };
        // `assistant` repeats its `message_start`, and can arrive after the user has picked another model.
        if !starts && self.answering.as_deref() == Some(model) { return; }
        self.answering = Some(model.to_owned());
        // Answers leave out the context tag: `claude-opus-5-6[1m]` answers as `claude-opus-5-6`.
        let same = |known: &str| known.split_once('[').map_or(known, |(base, _)| base) == model;
        let name = self.announced.as_deref().filter(|&a| same(a)).unwrap_or(model);
        record_model(m, p, id, name, same);
    }
    #[optimize(speed)]
    fn partial(&mut self, m: &HarnessManager, id: &str, turn: Option<&str>, lane: Lane<'_>, v: &Value) {
        let (e, b) = (&v["event"], &v["event"]["content_block"]);
        let index = e["index"].as_u64().unwrap_or_default();
        match e["type"].as_str() {
            Some("message_start") => {
                let native = string(&e["message"], "id");
                *self.blocks(lane) = Blocks { message: native.clone().unwrap_or_else(uid), native, ..Default::default() };
            }
            Some("content_block_start") => {
                let (bid, native) = { let s = self.blocks(lane); s.uncommitted.push_back(index); (s.block_id(index, b), s.native.clone()) };
                let mut i = self.make_block(bid, turn, lane.parent(), b);
                // Which response it belongs to, as the finished block says it.
                if let (Some(id), Some(meta)) = (native, i.metadata.as_object_mut()) { meta.insert("message".into(), json!({"id": id})); }
                if let Lane::Helper(agent) = lane && i.kind == ChatItemKind::Message {
                    i.metadata["agent_id"] = json!(agent);
                }
                if !empty_artifact(&i) { m.publish_event(id, turn, Payload::ItemUpserted { item: i }); }
            }
            Some("content_block_delta") => {
                let d = &e["delta"];
                let (is_text, delta) = match d["type"].as_str() {
                    Some("text_delta") => match string(d, "text") { Some(t) => (true, t), None => return },
                    Some("thinking_delta") => match string(d, "thinking") { Some(t) => (false, t), None => return },
                    _ => return,
                };
                let item_id = {
                    let s = self.blocks(lane);
                    if !s.ids.contains_key(&index) {
                        s.uncommitted.push_back(index);
                        // Without a block start the reducer would create a top-level answer from this delta.
                        if !matches!(lane, Lane::Main) {
                            let kind = if is_text { ChatItemKind::Message } else { ChatItemKind::Reasoning };
                            let mut i = item(s.block_id(index, b), turn, kind, Value::Null);
                            if let Lane::Helper(agent) = lane { i.metadata = json!({"agent_id":agent}); }
                            i.parent_tool_use_id = lane.parent().map(str::to_owned);
                            i.status = Some("in_progress".into());
                            i.text = delta;
                            return m.publish_event(id, turn, Payload::ItemUpserted { item: i });
                        }
                    }
                    s.block_id(index, b)
                };
                let ev = if is_text { Payload::TextDelta { item_id, delta } } else { Payload::ReasoningDelta { item_id, delta } };
                m.publish_event(id, turn, ev);
            }
            // Claude runs a call as soon as it is written, so another can follow in the same response when all have their
            // results. What the user sends meanwhile is read only after the last one.
            Some("message_delta") if matches!(lane, Lane::Main) => m.publish(id, turn, |r| {
                let mut i = r.state.snapshot.items.iter().rev().find(|i| self.main.ids.values().any(|k| *k == i.id)).cloned()?;
                i.metadata["response_ended"] = json!(true);
                Some(Payload::ItemUpserted { item: i })
            }),
            _ => {}
        }
    }
    #[optimize(speed)]
    fn assistant(&mut self, m: &HarnessManager, id: &str, turn: Option<&str>, lane: Lane<'_>, v: &Value) {
        let msg = &v["message"];
        let native = string(msg, "id");
        {
            let s = self.blocks(lane);
            if s.ids.is_empty() || s.native.is_some() && s.native != native {
                *s = Blocks { message: native.clone().unwrap_or_else(uid), ..Default::default() };
            }
            s.native = native;
        }
        let Some(blocks) = msg["content"].as_array().filter(|a| !a.is_empty()) else { return };
        let single = blocks.len() == 1;
        let mut header = Some(assistant_header(v));
        for (idx, b) in blocks.iter().enumerate() {
            let bid = {
                let s = self.blocks(lane);
                let index = if single { s.single_index(v["uuid"].as_str(), b) } else { idx as u64 };
                s.block_id(index, b)
            };
            let mut i = self.make_block(bid, turn, lane.parent(), b);
            if empty_artifact(&i) { continue; }
            if msg["model"] == "<synthetic>" && !v["error"].is_null() {
                i.kind = ChatItemKind::Error;
                i.status = Some("failed".into());
            } else { i.status = Some("completed".into()); }
            let mut meta = if single { header.take().unwrap() } else { header.as_ref().unwrap().clone() };
            meta["block"] = std::mem::take(&mut i.metadata);
            i.metadata = meta;
            m.publish_event(id, turn, Payload::ItemUpserted { item: i });
        }
        if !single { self.blocks(lane).uncommitted.clear(); }
    }
}
/// Does nothing if the thread already has the model or has moved on to another process.
fn record_model(m: &HarnessManager, p: &Pipe, id: &str, model: &str, same: impl Fn(&str) -> bool) {
    m.publish(id, None, |r| {
        let thread = &r.state.snapshot.thread;
        if r.generation != p.generation || thread.model.as_deref().is_some_and(same) { return None; }
        let mut thread = thread.clone();
        (thread.model, thread.updated_at) = (Some(model.to_owned()), now());
        Some(Payload::ThreadUpdated { thread })
    });
}
fn publish_completed(m: &HarnessManager, id: &str, turn: Option<&str>, v: &Value, kind: ChatItemKind, title: Option<&str>, text: String) {
    let mut i = item(string(v, "uuid").unwrap_or_else(uid), turn, kind, v.clone());
    (i.title, i.text, i.status) = (title.map(str::to_owned), text, Some("completed".into()));
    m.publish_event(id, turn, Payload::ItemUpserted { item: i });
}
fn assistant_header(v: &Value) -> Value {
    let Some(obj) = v.as_object() else { return v.clone() };
    Value::Object(obj.iter().map(|(k, val)| {
        let val = if k == "message" && let Some(msg) = val.as_object() {
            Value::Object(msg.iter().filter(|(mk, _)| mk.as_str() != "content").map(|(mk, mv)| (mk.clone(), mv.clone())).collect())
        } else { val.clone() };
        (k.clone(), val)
    }).collect())
}
fn failure(result: &Value) -> String {
    let errors: Vec<_> = array(&result["errors"]).map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)).collect();
    if !errors.is_empty() { return errors.join("\n"); }
    string(result, "result").filter(|t| !t.trim().is_empty()).or_else(|| string(result, "subtype")).unwrap_or_else(|| "error".into())
}
fn block(id: String, turn: Option<&str>, parent: Option<String>, b: &Value) -> ChatItem {
    let kind = match b["type"].as_str() {
        Some("text") => ChatItemKind::Message,
        Some("thinking" | "redacted_thinking") => ChatItemKind::Reasoning,
        Some("tool_use") if matches!(b["name"].as_str(), Some("Agent" | "Task")) => ChatItemKind::Subagent,
        Some("tool_use" | "server_tool_use") => ChatItemKind::ToolCall,
        _ => ChatItemKind::Artifact,
    };
    let mut i = item(id, turn, kind, b.clone());
    (i.text, i.tool_name, i.parent_tool_use_id) = (string(b, "text").or_else(|| string(b, "thinking")).unwrap_or_default(), string(b, "name"), parent);
    i
}
fn empty_artifact(i: &ChatItem) -> bool { i.kind == ChatItemKind::Artifact && i.text.trim().is_empty() }
fn tool_result_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() { return Some(text.into()); }
    let parts: Vec<&str> = array(content).filter_map(|b| b["text"].as_str()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}
fn hunk(out: &mut String, old: &str, new: &str) {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let (rem, add) = (old.len().min(DIFF_LINES), new.len().min(DIFF_LINES));
    let _ = write!(out, "\n@@ -{},{rem} +{},{add} @@", usize::from(rem > 0), usize::from(add > 0));
    for (sign, lines) in [('-', &old[..rem]), ('+', &new[..add])] {
        for line in lines { let _ = write!(out, "\n{sign}{line}"); }
    }
    let hidden = old.len() + new.len() - rem - add;
    if hidden > 0 { let _ = write!(out, "\n\\ {hidden} more lines not shown"); }
}
fn describe_tool(a: &mut ApprovalRequest, name: &str, input: &Value) {
    match name {
        "Bash" => { a.command = string(input, "command"); a.description = string(input, "description"); }
        "Edit" | "MultiEdit" | "Write" => {
            let Some(path) = string(input, "file_path") else { return };
            let mut diff = format!("--- {}\n+++ {path}", if name == "Write" { "/dev/null" } else { &path });
            let edit = |d: &mut String, e: &Value| hunk(d, e["old_string"].as_str().unwrap_or_default(), e["new_string"].as_str().unwrap_or_default());
            if name == "Write" { hunk(&mut diff, "", input["content"].as_str().unwrap_or_default()); }
            else if let Some(edits) = input["edits"].as_array() { edits.iter().for_each(|e| edit(&mut diff, e)); }
            else { edit(&mut diff, input); }
            (a.diff, a.description) = (Some(diff), Some(path));
        }
        _ => {}
    }
}
fn questions(input: &Value) -> Vec<UserInputQuestion> {
    array(&input["questions"]).filter_map(|q| {
        let question = string(q, "question")?;
        Some(UserInputQuestion {
            id: question.clone(), question, header: string(q, "header").unwrap_or_default(),
            options: serde_json::from_value(q["options"].clone()).unwrap_or_default(),
            is_secret: false, multi_select: q["multiSelect"].as_bool().unwrap_or(false),
        })
    }).collect()
}
fn session_permissions(suggestions: &Value) -> Vec<Value> {
    array(suggestions).filter(|s| s.is_object()).cloned().map(|mut s| { s["destination"] = json!("session"); s }).collect()
}
fn send_async(p: &Arc<Pipe>, msg: Value) {
    let p = p.clone();
    tokio::spawn(async move { let _ = p.send(msg).await; });
}
fn tool_request(m: &HarnessManager, p: &Arc<Pipe>, id: &str, turn: Option<&str>, v: &Value) {
    let (key, r) = (v["request_id"].clone(), &v["request"]);
    if r["subtype"] != "can_use_tool" {
        return send_async(p, json!({"type":"control_response","response":{"subtype":"error","request_id":key,"error":"Unsupported control request"}}));
    }
    let name = r["tool_name"].as_str().unwrap_or("Tool");
    let is_question = name == "AskUserQuestion";
    let bypass = !is_question && m.threads().get(id).filter(|t| m.visible(t)).is_some_and(|t| {
        matches!(&t.state.snapshot.thread.settings, ProviderSettings::Claude(s) if s.permission_mode.as_deref() == Some("bypassPermissions"))
    });
    if bypass {
        return send_async(p, json!({"type":"control_response","response":{"subtype":"success","request_id":key,"response":{"behavior":"allow","updatedInput":r["input"]}}}));
    }
    let mut a = request(id, turn.map(str::to_owned), Provider::Claude, if is_question { ApprovalKind::UserInput } else { ApprovalKind::ToolUse }, name);
    let input = r["input"].clone();
    (a.tool_name, a.item_id, a.tool_input) = (Some(name.into()), string(r, "tool_use_id"), Some(input.clone()));
    let mut suggestions = vec![];
    if is_question {
        a.questions = questions(&input);
    } else {
        describe_tool(&mut a, name, &input);
        a.suppress_always_allow_rule = r["suppress_always_allow_rule"].as_bool().unwrap_or(false);
        if !a.suppress_always_allow_rule { suggestions = session_permissions(&r["permission_suggestions"]); }
        if !suggestions.is_empty() {
            a.options.insert(1.min(a.options.len()), ApprovalOption { id: "accept_session".into(), label: "accept session".into(), style: "secondary".into() });
        }
    }
    m.approval(p, key.clone(), a, APPROVAL_TIMEOUT, move |decision| {
        let response = match decision {
            Some(d) if matches!(d.decision.as_str(), "accept" | "accept_session") => {
                let (mut input, mut allow) = (input, json!({"behavior":"allow"}));
                if d.decision == "accept_session" && !suggestions.is_empty() { allow["updatedPermissions"] = json!(suggestions); }
                if is_question && let Some(answers) = d.answers {
                    let map: std::collections::BTreeMap<_, _> = answers.into_iter().map(|(q, v)| (q, v.join(", "))).collect();
                    input["answers"] = json!(map);
                }
                allow["updatedInput"] = input;
                allow
            }
            Some(d) if d.decision == "cancel" => json!({"behavior":"deny","message":"User cancelled","interrupt":true}),
            Some(d) if d.decision == TIMEOUT_DECISION => json!({"behavior":"deny","message":"Approval request timed out with no answer from the user","interrupt":true}),
            other => {
                let fb = other.and_then(|d| {
                    d.answers.as_ref().and_then(|m| m.get("feedback")?.iter().map(|s| s.trim()).find(|s| !s.is_empty()))
                        .or_else(|| d.updated_input.as_ref()?.get("feedback")?.as_str().map(str::trim).filter(|s| !s.is_empty()))
                        .map(|s| s.chars().take(4096).collect::<String>())
                });
                json!({"behavior":"deny","message":fb.unwrap_or_else(|| "User declined".into()),"interrupt":false})
            }
        };
        json!({"type":"control_response","response":{"subtype":"success","request_id":key,"response":response}})
    });
}
pub(super) fn validate_answers(questions: &[UserInputQuestion], resolution: &ApprovalResolution) -> Result<()> {
    let answers = resolution.answers.as_ref().ok_or("missing_answers")?;
    if questions.is_empty() || answers.len() != questions.len() || !answers.keys().all(|k| questions.iter().any(|q| &q.id == k)) {
        return Err("invalid_answers".into());
    }
    for q in questions {
        let vals = answers.get(&q.id).ok_or("missing_answers")?;
        // "Other…" is sent as the user's free text, even when the question lists options.
        if vals.is_empty() || (!q.multi_select && vals.len() != 1) || vals.iter().any(|v| v.trim().is_empty()) {
            return Err("invalid_answers".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn script(version: &str, body: &str) -> String {
        format!("#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo asked >> \"$0.versions\"; echo '{version}'; exit 0; fi\n{body}")
    }
    struct Cli(PathBuf);
    impl Cli {
        fn new(version: &str, body: &str) -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let dir = std::env::temp_dir().join(format!("nocap-claude-{}", uid()));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            fs::write(dir.join("claude"), script(version, body)).unwrap();
            fs::set_permissions(dir.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }
        fn manager(&self) -> HarnessManager {
            HarnessManager::with_binaries(self.0.join("codex"), self.0.join("claude"), self.0.join("agy")).with_workspace_home(self.0.clone())
        }
        fn cwd(&self) -> Option<String> { Some(self.0.display().to_string()) }
        async fn create(&self, m: &HarnessManager, prompt: Option<&str>) -> Result<String> {
            m.create_thread(Provider::Claude, self.cwd(), None, None, prompt.map(str::to_owned), "create").await.map(|t| t.thread_id)
        }
        async fn create_with(&self, m: &HarnessManager, s: ClaudeSettings, prompt: Option<&str>, key: &str) -> Result<HarnessThreadSummary> {
            m.create_thread(Provider::Claude, self.cwd(), None, Some(ProviderSettings::Claude(s)), prompt.map(str::to_owned), key).await
        }
    }
    impl Drop for Cli { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn emit(frame: Value) -> String {
        let s = frame.to_string();
        assert!(!s.contains('\''));
        format!("printf '%s\\n' '{s}'\n")
    }
    fn initialized(response: Value) -> String {
        format!("read -r _\n{}", emit(json!({"type":"control_response","response":{"subtype":"success","request_id":"c1","response":response}})))
    }
    fn fixture_tokens(m: &HarnessManager) -> mpsc::UnboundedReceiver<String> {
        m.set_claude_api_hooks(
            Arc::new(|_, sel| Box::pin(async move {
                Ok(ClaudeApiLaunchEnv { api_key_or_token: format!("fixture-{sel}"), account_id: sel, base_url: None, tracked_by_proxy: true })
            })),
            Arc::new(|_, _, _, _, _| {}),
            Arc::new(|_| {}),
        );
        let (tx, revoked) = mpsc::unbounded_channel();
        m.set_claude_token_revoke_hook(Arc::new(move |t| { let _ = tx.send(t); }));
        revoked
    }
    async fn until(m: &HarnessManager, id: &str, done: impl Fn(&ThreadSnapshot) -> bool) -> ThreadSnapshot {
        timeout(Duration::from_secs(5), async {
            loop {
                let s = m.get_snapshot(id).unwrap();
                if done(&s) { return s; }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the thread never reached the expected state")
    }
    fn tool_approval(name: &str, input: Value) -> ApprovalRequest {
        let mut a = request("thread", None, Provider::Claude, ApprovalKind::ToolUse, name);
        describe_tool(&mut a, name, &input);
        a
    }
    fn model_rows(models: &[ModelOption]) -> Vec<(&str, &str, bool)> {
        models.iter().map(|m| (m.id.as_str(), m.display_name.as_str(), m.is_default)).collect()
    }

    #[tokio::test]
    async fn failed_api_launch_revokes_its_token_before_returning() {
        let cli = Cli::new("fixture", "exit 1");
        let m = cli.manager();
        let mut revoked = fixture_tokens(&m);
        for step in ["initialize", "permission", "spawn"] {
            match step {
                "permission" => fs::write(cli.0.join("claude"), format!("#!/bin/sh\n{}read -r _\nexit 1\n", initialized(json!({})))).unwrap(),
                "spawn" => fs::remove_file(cli.0.join("claude")).unwrap(),
                _ => {}
            }
            let s = ClaudeSettings { permission_mode: Some("default".into()), api_credit_account_id: Some(step.into()), ..Default::default() };
            assert!(cli.create_with(&m, s, None, step).await.is_err());
            assert_eq!(revoked.try_recv().unwrap(), format!("fixture-{step}"));
            assert!(revoked.try_recv().is_err());
        }
        m.shutdown().await;
    }

    #[tokio::test]
    async fn old_claude_exit_reaps_inherited_pipes_and_revokes_only_its_token() {
        let cli = Cli::new("fixture", &format!("{}sleep 60 &\nread -r _\n", initialized(json!({}))));
        let m = cli.manager();
        let mut revoked = fixture_tokens(&m);
        let mut s = ClaudeSettings { api_credit_account_id: Some("old".into()), ..Default::default() };
        let id = cli.create_with(&m, s.clone(), None, "create").await.unwrap().thread_id;
        let old = m.pipe(&id).unwrap();
        s.api_credit_account_id = Some("new".into());
        m.inner.claude.launch(&m, &id, cli.0.to_str(), None, &s).await.unwrap();
        old.send(json!({"fixture":"exit"})).await.unwrap();
        assert_eq!(timeout(Duration::from_secs(5), revoked.recv()).await.unwrap().as_deref(), Some("fixture-old"));
        assert!(m.pipe(&id).unwrap().alive());
        m.shutdown().await;
        assert_eq!(revoked.try_recv().unwrap(), "fixture-new");
        assert!(revoked.try_recv().is_err());
    }

    #[tokio::test]
    async fn remote_api_thread_masks_routes_and_allows_declining_tools() {
        let body = [
            initialized(json!({})), "read -r _\n".into(),
            emit(json!({"type":"control_request","request_id":"ask","request":{"subtype":"can_use_tool","tool_name":"Read","input":{}}})),
            "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let _revoked = fixture_tokens(&m);
        let s = ClaudeSettings { api_credit_account_id: Some("account".into()), ..Default::default() };
        let id = cli.create_with(&m, s, Some("hello"), "create").await.unwrap().thread_id;
        m.set_remote_shared(&id, true).unwrap();
        let device = m.with_remote_scope(true, true);
        let snap = until(&m, &id, |s| !s.pending_approvals.is_empty()).await;
        let mut live = device.subscribe_thread(&id).unwrap();
        m.record_claude_api_route(&id, "account".into(), "user@example.invalid".into(), 1);
        let route = m.get_snapshot(&id).unwrap().thread.api_credit_route.unwrap();
        assert_eq!((route.turn_id, route.account_label.as_str()), (snap.thread.active_turn_id.unwrap(), "user@example.invalid"));
        let public = device.get_snapshot(&id).unwrap().thread;
        assert_eq!(public.api_credit_route.as_ref().unwrap().account_label, "us•••");
        assert_eq!(device.list_threads(), [public]);
        let ev = live.try_recv().unwrap();
        let Payload::ThreadUpdated { thread } = &ev.payload else { panic!("expected route update") };
        assert_eq!(thread.api_credit_route.as_ref().unwrap().account_label, "us•••");
        let ReplayResult::Events(events) = device.replay_since(&id, Some(&ev.epoch), ev.seq - 1) else { panic!("expected replay") };
        assert_eq!(events, [ev]);
        let a = &snap.pending_approvals[0];
        let resolve = |d: &str| device.resolve_approval(&a.approval_id, ApprovalResolution { decision: d.into(), revision: Some(a.revision), answers: None, updated_input: None });
        assert_eq!(resolve("accept").unwrap_err(), "api_credit_mode_desktop_only");
        resolve("decline").unwrap();
        m.shutdown().await;
    }

    #[test]
    fn unlabeled_rate_limit_events_preserve_the_known_weekly_window() {
        let week = parse_rate_limit(&json!({"rateLimitType":"seven_day","resetsAt":1_800_000_000,"status":"allowed_warning","utilization":0.9}), None).unwrap();
        assert_eq!((week.window_label.as_deref(), week.resets_at.as_deref()), (Some("seven_day"), Some("2027-01-15T08:00:00+00:00")));
        let unscoped = json!({"status":"allowed","utilization":0.0});
        assert!(parse_rate_limit(&unscoped, Some(&week)).is_none());
        assert!(parse_rate_limit(&unscoped, None).is_some());
        let session = parse_rate_limit(&json!({"rateLimitType":"five_hour","resetsAt":"2026-12-07T15:00:00Z","status":"allowed"}), Some(&week)).unwrap();
        assert_eq!((session.window_label.as_deref(), session.resets_at.as_deref()), (Some("five_hour"), Some("2026-12-07T15:00:00Z")));
    }

    /// A CLI that logs its arguments and frames, accepts every control request and answers each prompt at once, or
    /// after `go` exists if the prompt says hold.
    fn chatty() -> Cli {
        let cli = Cli::new("2.1.500 (Claude Code)", &format!(r#"root=${{0%/*}}
printf '%s\n' "$*" >> "$root/argv"
while read -r frame; do
  printf '%s\n' "$frame" >> "$root/wire"
  id=$(printf '%s' "$frame" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
  case "$frame" in
    *'"initialize"'*) printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":%s}}}}\n' "$id" '{models}' ;;
    *'"control_request"'*) printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{}}}}}}\n' "$id" ;;
    *'"type":"user"'*)
      {init}
      case "$frame" in *'"hold"'*) while [ ! -f "$root/go" ]; do sleep 0.02; done ;; esac
      {result} ;;
  esac
done
"#,
            models = json!({"models":[
                {"value":"big","displayName":"Big","isDefault":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
                {"value":"small","displayName":"Small","supportedEffortLevels":["low","medium"]}, {"value":"tiny","displayName":"Tiny"},
            ]}),
            init = emit(json!({"type":"system","subtype":"init","session_id":"native-1"})).trim(),
            result = emit(json!({"type":"result","subtype":"success","is_error":false,"result":"done"})).trim()));
        fs::create_dir(cli.0.join("project")).unwrap();
        cli
    }
    fn lines(cli: &Cli, file: &str) -> Vec<String> { fs::read_to_string(cli.0.join(file)).unwrap_or_default().lines().map(str::to_owned).collect() }
    async fn gone(p: &Pipe) {
        timeout(Duration::from_secs(5), async { while p.alive() { tokio::time::sleep(Duration::from_millis(5)).await; } }).await.expect("the CLI kept running");
    }

    #[tokio::test]
    async fn login_limit_observes_rejections_only_on_subscription_pipes() {
        let cli = chatty();
        let m = cli.manager();
        let mut signals = watch_login_limits(&m);
        let _revoked = fixture_tokens(&m);
        for api in [false, true] {
            let settings = ClaudeSettings { api_credit_account_id: api.then(|| "auto".into()), ..Default::default() };
            let id = cli.create_with(&m, settings, Some("hold"), if api { "api" } else { "login" }).await.unwrap().thread_id;
            let p = m.pipe(&id).unwrap();
            let mut stream = Stream::default();
            stream.frame(&m, &p, &id, &json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","utilization":0.99}}));
            assert!(signals.try_recv().is_err());
            stream.frame(&m, &p, &id, &json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":1800000000}}));
            assert_eq!(signals.try_recv().ok(), (!api).then_some((Provider::Claude, None, Some(1800000000))));
            stream.frame(&m, &p, &id, &json!({"type":"system","subtype":"init","apiKeySource":"user"}));
            stream.frame(&m, &p, &id, &json!({"type":"assistant","error":"rate_limit"}));
            assert!(signals.try_recv().is_err());
        }
        assert_eq!(remaining_login_quota(&json!({"unifiedWindows":{"five_hour":{"utilization":0.92},"seven_day":{"utilization":0.98}}})), Some(2.0));
        assert_eq!(remaining_login_quota(&json!({"rateLimitType":"overage","utilization":1.0})), None);
        assert!(login_limit_reached("rate_limit_event", &json!({"rate_limit_info":{"unifiedWindows":{"seven_day":{"utilization":1.0}}}})));
        assert!(login_limit_reached("rate_limit_event", &json!({"rate_limit_info":{"status":"rejected","rateLimitType":"seven_day_sonnet"}})));
        assert!(!login_limit_reached("result", &json!({"is_error":true,"api_error_status":429})));
        assert!(login_limit_reached("assistant", &json!({"error":"rate_limit"})));
        assert!(!login_limit_reached("assistant", &json!({"message":{"content":"quota exceeded"}})));
        assert!(login_limit_reached("result", &json!({"is_error":true,"result":"You’ve hit your session limit"})));
        assert!(login_limit_reached("result", &json!({"is_error":true,"errors":["usage limit exceeded"]})));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn switched_login_never_sends_to_an_unresumable_retired_pipe() {
        let cli = chatty();
        let m = cli.manager();
        let id = cli.create(&m, Some("hi")).await.unwrap();
        until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        let mut answer = item(uid(), Some("first"), ChatItemKind::Message, Value::Null);
        answer.text = "a real answer".into();
        m.publish_event(&id, Some("first"), Payload::ItemUpserted { item: answer });
        m.modify_summary(&id, |t| t.native_resume_id = None);
        m.retire_provider_pipes(Provider::Claude).await;
        assert_eq!(m.send_turn(&id, "never send", None, "next").await.unwrap_err(), "switched_session_unavailable");
        assert_eq!(m.ask_side_question(&id, "never send", &[]).await.err().unwrap(), SIDE_QUESTION_UNSUPPORTED);
        assert!(!lines(&cli, "wire").iter().any(|line| line.contains("never send")));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn a_pending_handover_survives_a_login_change_during_launch() {
        let cli = chatty();
        let m = cli.manager();
        let id = cli.create(&m, None).await.unwrap();
        m.switch_cli(&id, Provider::Codex, None, "away").await.unwrap();
        m.publish_event(&id, None, HarnessManager::steer_item("t", "earlier question"));
        m.switch_cli(&id, Provider::Claude, None, "back").await.unwrap();
        m.retire_provider_pipes(Provider::Claude).await;
        let counter = m.inner.logins[Provider::Claude as usize].clone();
        m.set_login_limit_hook(move |_| { let _ = counter.compare_exchange(2, 4, Ordering::AcqRel, Ordering::Acquire); None });
        m.send_turn(&id, "next", None, "send").await.unwrap();
        until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(lines(&cli, "argv").len(), 3);
        assert_eq!(lines(&cli, "wire").iter().filter(|l| l.contains("earlier question") && l.contains("next")).count(), 1);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn retired_or_updated_clis_are_relaunched_with_the_same_conversation() {
        let cli = chatty();
        let m = cli.manager();
        let id = cli.create(&m, Some("hi")).await.unwrap();
        let idle = |s: &ThreadSnapshot| s.thread.active_turn_id.is_none();
        until(&m, &id, idle).await;
        let first = m.pipe(&id).unwrap();
        m.retire_provider_pipes(Provider::Antigravity).await;
        assert!(first.alive() && !first.old_login(), "another provider's login");
        lock(&first.native_work).insert("task".into());
        first.background.store(true, Ordering::Release);
        drop(m.begin_login_change(Provider::Claude).await);
        m.send_turn(&id, "still here", None, "after-failure").await.unwrap();
        until(&m, &id, idle).await;
        assert!(Arc::ptr_eq(&first, &m.pipe(&id).unwrap()) && first.alive());
        m.retire_provider_pipes(Provider::Claude).await;
        tokio::time::sleep(TRANSCRIPT_GRACE * 2).await;
        assert!(first.alive() && !m.running_login_turn(Provider::Claude));
        let kept = m.get_snapshot(&id).unwrap();
        assert_eq!((kept.thread.native_resume_id.as_deref(), kept.thread.status, kept.thread.last_error.as_deref()), (Some("native-1"), ThreadRunStatus::Idle, None));
        assert!(!kept.items.is_empty() && m.list_threads().len() == 1);

        let (sender, _waiter) = oneshot::channel();
        lock(&first.pending).insert("btw".into(), Reply { sender, starting_thread: None, side_question: true });
        let mut send = Box::pin(m.send_turn(&id, "hold", None, "hold"));
        assert!(timeout(TRANSCRIPT_GRACE * 2, &mut send).await.is_err() && first.alive());
        first.reply("btw", Ok(Value::Null), &m);
        send.await.unwrap();
        let second = m.pipe(&id).unwrap();
        let change = m.begin_login_change(Provider::Claude).await;
        assert!(!first.alive() && m.running_login_turn(Provider::Claude));
        m.retire_provider_pipes(Provider::Claude).await;
        change.done();
        assert!(!m.running_login_turn(Provider::Claude));
        tokio::time::sleep(TRANSCRIPT_GRACE * 2).await;
        assert!(second.alive() && m.get_snapshot(&id).unwrap().thread.active_turn_id.is_some());
        fs::write(cli.0.join("go"), "").unwrap();
        gone(&second).await;
        assert_eq!(until(&m, &id, idle).await.thread.last_error, None);

        // A replaced binary is noticed by the next turn, an unchanged one keeps its process.
        m.send_turn(&id, "again", None, "again").await.unwrap();
        until(&m, &id, idle).await;
        let third = m.pipe(&id).unwrap();
        m.send_turn(&id, "same CLI", None, "same").await.unwrap();
        until(&m, &id, idle).await;
        assert!(Arc::ptr_eq(&third, &m.pipe(&id).unwrap()));
        let updated = fs::read_to_string(cli.0.join("claude")).unwrap() + "# updated\n";
        fs::write(cli.0.join("staged"), updated).unwrap();
        fs::set_permissions(cli.0.join("staged"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(cli.0.join("staged"), cli.0.join("claude")).unwrap();
        m.send_turn(&id, "new CLI", None, "new").await.unwrap();
        until(&m, &id, idle).await;
        assert!(!third.alive() && m.pipe(&id).is_ok());
        assert!(!supports_version(Some("2.1.340"), (2, 1, 341)));
        assert!(supports_version(Some("2.1.341"), (2, 1, 341)));
        assert!(lines(&cli, "argv").iter().all(|a| a.contains("--allow-account-switch") == a.contains("--resume=")));
        assert_eq!(lines(&cli, "argv").iter().map(|a| a.contains("--resume=native-1")).collect::<Vec<_>>(), [false, true, true, true]);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn efforts_follow_the_model_and_the_setting_is_kept() {
        let cli = chatty();
        let m = cli.manager();
        let probed = m.probe_capabilities().await;
        assert_eq!(probed[1].models.len(), 3, "the CLI did not answer in time");
        let set = |model: &str, effort: &str| ClaudeSettings { model: Some(model.into()), effort: Some(effort.into()), ..Default::default() };
        let id = cli.create_with(&m, set("small", "max"), Some("hi"), "create").await.unwrap().thread_id;
        until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert!(lines(&cli, "argv").last().unwrap().contains("--model=small --effort=medium"));
        let pipe = m.pipe(&id).unwrap();
        for (to, sent) in [
            (set("big", "max"), vec![json!({"subtype":"set_model","model":"big"}), json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"max"}})]),
            (set("tiny", "max"), vec![json!({"subtype":"set_model","model":"tiny"}), json!({"subtype":"apply_flag_settings","settings":{"effortLevel":null}})]),
            (set("small", "low"), vec![json!({"subtype":"set_model","model":"small"}), json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"low"}})]),
            (set("small", "high"), vec![json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"medium"}})]),
            (set("small", "max"), vec![]),
        ] {
            let before = lines(&cli, "wire").len();
            m.update_settings(&id, ProviderSettings::Claude(to.clone())).await.unwrap();
            let requests: Vec<Value> = lines(&cli, "wire")[before..].iter().map(|l| serde_json::from_str::<Value>(l).unwrap()["request"].clone()).collect();
            assert_eq!(requests, sent, "{to:?}");
            assert_eq!(m.get_snapshot(&id).unwrap().thread.settings, ProviderSettings::Claude(to));
        }
        assert!(Arc::ptr_eq(&pipe, &m.pipe(&id).unwrap()));
        m.shutdown().await;
        let id = cli.create_with(&cli.manager(), set("claude-opus-5-5", "xhigh"), None, "create").await.unwrap().thread_id;
        assert!(!id.is_empty() && lines(&cli, "argv").last().unwrap().contains("--effort=xhigh"), "a model outside the catalog is left alone");
    }

    #[test]
    fn fallback_models_are_unique_and_named() {
        let models = fallback_models();
        assert_eq!(model_rows(&models), [
            ("claude-fable-5-2", "Fable 5.2", false), ("claude-opus-5-6", "Opus 5.6", true),
            ("claude-sonnet-5-6", "Sonnet 5.6", false), ("haiku", "Haiku", false),
        ]);
        assert!(models.iter().all(|m| m.supported_efforts == EFFORTS));
    }

    #[test]
    fn initialize_models_are_deduplicated_and_labelled() {
        let efforts = json!(["low", "high"]);
        let models = parse_models(&json!([
            {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)","description":"Opus 5.5 · Best","supportedEffortLevels":efforts},
            {"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","description":"For complex work","supportedEffortLevels":efforts},
            {"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable 5.2"},
            {"value":"claude-fable-5-2","displayName":"claude-fable-5-2"},
            {"id":"claude-opus-5-5","displayName":"Opus 5.5 (full ID)"},
            {"value":"haiku","resolvedModel":"claude-haiku-5-5"},
            {"value":"--flag","displayName":"Not a model"},
            {"displayName":"No ID"},
        ]));
        assert_eq!(model_rows(&models), [("opus", "Opus 5.5", true), ("fable", "Fable 5.2", false), ("haiku", "haiku", false)]);
        assert_eq!((models[0].description.as_deref(), models[0].supported_efforts.as_slice(), models[1].supported_efforts.is_empty()),
            (Some("For complex work"), ["low".to_string(), "high".to_string()].as_slice(), true));
        let lone = parse_models(&json!([{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","displayName":"Sonnet 5.5"},{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"}]));
        assert_eq!((lone.len(), &*lone[1].id, lone[1].is_default), (2, "default", true));
        let late = parse_models(&json!([{"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5"},{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"}]));
        assert_eq!((late.len(), &*late[0].display_name, late[0].is_default), (1, "Opus 5.5", true));
        assert!(parse_models(&Value::Null).is_empty());
    }

    #[test]
    fn manual_mode_needs_a_cli_known_to_list_it() {
        assert!(manual_supported(Some("2.1.336 (Claude Code)")) && manual_supported(Some("2.2.0")));
        for old in [Some("2.1.335 (Claude Code)"), Some("fixture 1.0"), Some(""), None] {
            assert!(!manual_supported(old), "{old:?}");
        }
    }

    #[test]
    fn array_tool_result_is_joined_text() {
        let blocks = json!([{"type":"text","text":"a.txt"},{"type":"image","source":{"type":"base64","data":"AAAA"}},{"type":"text","text":"b.txt"}]);
        assert_eq!(tool_result_text(&blocks).as_deref(), Some("a.txt\nb.txt"));
        assert_eq!(tool_result_text(&json!("plain")).as_deref(), Some("plain"));
        assert_eq!((tool_result_text(&json!([{"type":"image"}])), tool_result_text(&Value::Null)), (None, None));
    }

    #[test]
    fn bash_and_edit_approvals_are_readable() {
        let bash = tool_approval("Bash", json!({"command":"cargo test","description":"Run the tests"}));
        assert_eq!((bash.command.as_deref(), bash.description.as_deref(), bash.diff.as_deref()), (Some("cargo test"), Some("Run the tests"), None));
        let edit = tool_approval("Edit", json!({"file_path":"/w/src/a.rs","old_string":"let a = 1;\n-- b\n","new_string":"let a = 2;"}));
        assert_eq!((edit.description.as_deref(), edit.command.as_deref()), (Some("/w/src/a.rs"), None));
        assert_eq!(edit.diff.as_deref(), Some("--- /w/src/a.rs\n+++ /w/src/a.rs\n@@ -1,2 +1,1 @@\n-let a = 1;\n--- b\n+let a = 2;"));
        let multi = tool_approval("MultiEdit", json!({"file_path":"a.rs","edits":[{"old_string":"x","new_string":"y"},{"old_string":"","new_string":"z"}]}));
        assert_eq!(multi.diff.as_deref(), Some("--- a.rs\n+++ a.rs\n@@ -1,1 +1,1 @@\n-x\n+y\n@@ -0,0 +1,1 @@\n+z"));
        let write = tool_approval("Write", json!({"file_path":"new.txt","content":"one\ntwo\n"}));
        assert_eq!((write.description.as_deref(), write.diff.as_deref()), (Some("new.txt"), Some("--- /dev/null\n+++ new.txt\n@@ -0,0 +1,2 @@\n+one\n+two")));
        let diff = tool_approval("Write", json!({"file_path":"big.txt","content":"line\n".repeat(DIFF_LINES + 3)})).diff.unwrap();
        assert_eq!(diff.lines().filter(|l| l.starts_with("+line")).count(), DIFF_LINES);
        assert!(diff.ends_with("\n\\ 3 more lines not shown"), "{diff}");
        let other = tool_approval("Read", json!({"file_path":"a.rs"}));
        assert_eq!((other.command, other.diff, other.description), (None, None, None));
    }

    #[test]
    fn option_questions_accept_custom_text_but_still_validate_shape() {
        let mut asked = questions(&json!({"questions":[{"question":"Which?", "options":[{"label":"A"}]}]}));
        let answer = |vals: &[&str]| ApprovalResolution {
            decision: "accept".into(), updated_input: None, revision: None,
            answers: Some([("Which?".into(), vals.iter().map(|s| s.to_string()).collect())].into()),
        };
        assert_eq!(validate_answers(&asked, &answer(&["직접 입력"])), Ok(()));
        for invalid in [answer(&[]), answer(&["  "]), answer(&["A", "B"])] {
            assert_eq!(validate_answers(&asked, &invalid).unwrap_err(), "invalid_answers");
        }
        asked[0].multi_select = true;
        assert_eq!(validate_answers(&asked, &answer(&["A", "직접 입력"])), Ok(()));
        assert!(validate_answers(&asked, &answer(&["A", ""])).is_err());
    }

    #[test]
    fn question_without_options_is_free_text() {
        let asked = questions(&json!({"questions":[
            {"header":"Pick","question":"Which?","multiSelect":true,"options":[{"label":"A","description":"First"},{"label":"B"}]},
            {"header":"Name","question":"What name?"},
            {"header":"Broken","question":"Malformed?","options":[{"description":"no label"}]},
            {"header":"No question text"},
        ]}));
        assert_eq!(asked.iter().map(|q| (q.question.as_str(), q.options.len(), q.multi_select)).collect::<Vec<_>>(),
            [("Which?", 2, true), ("What name?", 0, false), ("Malformed?", 0, false)]);
        let answer = |name: &str| ApprovalResolution {
            decision: "accept".into(),
            answers: Some([("Which?".into(), vec!["A".into()]), ("What name?".into(), vec![name.into()]), ("Malformed?".into(), vec!["anything".into()])].into()),
            updated_input: None, revision: None,
        };
        assert_eq!(validate_answers(&asked, &answer("nocap")), Ok(()));
        assert!(validate_answers(&asked, &answer(" ")).is_err());
    }

    #[test]
    fn session_permissions_never_outlive_the_session() {
        let kept = session_permissions(&json!([
            {"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls:*"}],"behavior":"allow","destination":"localSettings"},
            {"type":"setMode","mode":"acceptEdits","destination":"session"},
            "not a rule",
        ]));
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|r| r["destination"] == "session"));
        assert_eq!(kept[0]["rules"][0]["ruleContent"], "ls:*");
        assert!(session_permissions(&Value::Null).is_empty());
    }

    #[test]
    fn side_answers_are_read_and_an_unknown_request_is_told_apart() {
        assert_eq!(side_answer(&json!({"response":"Because.","synthetic":false,"refusal_fallback":null})),
            Ok(SideQuestionResponse { response: "Because.".into(), synthetic: false, fallback_notice: None }));
        let made_up = side_answer(&json!({"response":"n/a","synthetic":true})).unwrap();
        assert!(made_up.synthetic && made_up.fallback_notice.is_none());
        for (fb, notice) in [
            (json!("Answered by Sonnet"), "Answered by Sonnet"),
            (json!(true), "Answered by a fallback model after a refusal."),
            (json!({"message":"Fell back"}), "Fell back"),
            (json!({"model":"sonnet"}), r#"{"model":"sonnet"}"#),
        ] {
            assert_eq!(side_answer(&json!({"response":"ok","refusal_fallback":fb})).unwrap().fallback_notice.as_deref(), Some(notice));
        }
        for quiet in [json!(false), json!(""), json!(null)] {
            assert_eq!(side_answer(&json!({"response":"ok","refusal_fallback":quiet})).unwrap().fallback_notice, None);
        }
        for empty in [json!({}), json!({"response":"  "}), json!({"response":7})] {
            assert_eq!(side_answer(&empty), Err("side_question_failed".into()));
        }
        for r in ["Unsupported control request subtype: side_question", "side_question is not supported in this context", "Unknown request"] {
            assert!(unsupported(r), "{r}");
        }
        for f in ["rpc_timeout", "transport_closed", "control_error", "model overloaded"] {
            assert!(!unsupported(f), "{f}");
        }
    }

    #[test]
    fn launch_error_explains_and_redacts() {
        assert_eq!(launch_error("transport_closed".into(), None), "transport_closed");
        assert_eq!(launch_error("transport_closed".into(), Some("No conversation found with session ID: 0b1c".into())), "session_unavailable");
        assert_eq!(launch_error("transport_closed".into(), Some("Error: not logged in\n  account someone@example.com\n  key sk-ant-abc123 token 0123456789abcdef0123456789abcdef".into())), "transport_closed");
        assert_eq!(launch_error("rpc_timeout".into(), Some("가".repeat(5000))), "rpc_timeout");
    }

    #[tokio::test]
    async fn turn_has_no_empty_artifacts_and_readable_tools() {
        let stream = |ev: Value| emit(json!({"type":"stream_event","event":ev,"parent_tool_use_id":null}));
        let input = json!({"command":"ls -la","description":"List files"});
        let tool = json!({"type":"tool_use","id":"tool-1","name":"Bash","input":input});
        let body = [
            initialized(json!({
                "current_permission_mode":"auto",
                "commands":[{"name":"help","description":"Get help"}],
                "models":[
                    {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)"},
                    {"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","supportedEffortLevels":["low","max"]},
                    {"value":"haiku","resolvedModel":"claude-haiku-5-5","displayName":"Haiku 5.5"},
                ],
            })),
            "read -r _\n".into(),
            emit(json!({"type":"system","subtype":"init","session_id":"native-1","model":"claude-opus-5-5","slash_commands":["help","fixture-init"]})),
            stream(json!({"type":"message_start","message":{"id":"m1"}})),
            stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
            stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"안녕"}})),
            stream(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tool-1","name":"Bash","input":{}}})),
            "until [ -e \"$0.go\" ]; do sleep 0.02; done\n".into(),
            stream(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls -la\"}"}})),
            stream(json!({"type":"content_block_start","index":2,"content_block":{"type":"block_added_later","data":{}}})),
            emit(json!({"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"안녕하세요"},tool,{"type":"block_added_later","data":{}}]}})),
            emit(json!({"type":"control_request","request_id":"p1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"tool-1","input":input,"permission_suggestions":[{"type":"addRules","behavior":"allow","rules":[{"toolName":"Bash","ruleContent":"ls:*"}],"destination":"localSettings"}]}})),
            "read -r reply\nprintf '%s\\n' \"$reply\" > \"$0.reply\"\n".into(),
            emit(json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-1","content":[{"type":"text","text":"a.txt"},{"type":"text","text":"b.txt"}]}]}})),
            emit(json!({"type":"result","subtype":"success","is_error":false,"result":"done","usage":{"input_tokens":3,"output_tokens":2},"total_cost_usd":0.02})),
            "cat > /dev/null\n".into(),
        ].concat();
        let cli = Cli::new("2.1.336 (Claude Code)", &body);
        let m = cli.manager();
        assert_eq!(model_rows(&m.probe_capabilities().await[1].models), [("opus", "Opus 5.5", true), ("haiku", "Haiku 5.5", false)]);
        let id = cli.create(&m, Some("hi")).await.unwrap();
        let streamed = until(&m, &id, |s| s.items.len() == 3).await;
        assert!(streamed.items[1..].iter().all(|i| i.status.is_none() && i.metadata["message"]["id"] == "m1"), "a streamed block says which response it belongs to");
        fs::write(cli.0.join("claude.go"), "").unwrap();
        let waiting = until(&m, &id, |s| !s.pending_approvals.is_empty()).await;
        let a = &waiting.pending_approvals[0];
        assert_eq!((a.command.as_deref(), a.description.as_deref()), (Some("ls -la"), Some("List files")));
        assert_eq!(a.options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(), ["accept", "accept_session", "decline", "cancel"]);
        let running = waiting.items.iter().find(|i| i.id == "tool-1").unwrap();
        assert_eq!((running.text.as_str(), &running.metadata["block"]["input"]), ("", &input));
        m.resolve_approval(&a.approval_id, ApprovalResolution { decision: "accept_session".into(), answers: None, updated_input: None, revision: Some(a.revision) }).unwrap();
        let done = until(&m, &id, |s| s.token_usage.is_some()).await;
        assert_eq!((done.thread.status, done.token_usage.unwrap().total_cost_usd), (ThreadRunStatus::Idle, Some(0.02)));
        assert_eq!((done.thread.native_resume_id.as_deref(), done.thread.model.as_deref()), (Some("native-1"), Some("claude-opus-5-5")));
        assert_eq!(done.thread.settings, ProviderSettings::Claude(ClaudeSettings { permission_mode: Some("auto".into()), ..Default::default() }));
        assert_eq!(done.items.iter().map(|i| (i.kind, i.text.as_str())).collect::<Vec<_>>(),
            [(ChatItemKind::Message, "hi"), (ChatItemKind::Message, "안녕하세요"), (ChatItemKind::ToolCall, "a.txt\nb.txt")]);
        assert_eq!(done.items[2].status.as_deref(), Some("completed"));
        assert!(done.items[2].timestamp > running.timestamp, "a result moves the time of its call");
        let reply: Value = serde_json::from_str(&fs::read_to_string(cli.0.join("claude.reply")).unwrap()).unwrap();
        assert_eq!(reply["response"]["response"], json!({"behavior":"allow","updatedInput":input,"updatedPermissions":[{"type":"addRules","behavior":"allow","rules":[{"toolName":"Bash","ruleContent":"ls:*"}],"destination":"session"}]}));
        let cap = &m.probe_capabilities().await[1];
        assert_eq!(model_rows(&cap.models), [("opus", "Opus 5.5", true), ("haiku", "Haiku 5.5", false)]);
        assert!(["btw", "help", "fixture-init"].iter().all(|cmd| cap.slash_commands.iter().any(|c| c == cmd)));
        assert_eq!(cap.permission_modes[..2], ["default", "manual"]);
        m.shutdown().await;
    }

    const HAIKU: &str = "claude-haiku-5-5";
    const SONNET: &str = "claude-sonnet-5-6";
    fn init(model: &str) -> String { emit(json!({"type":"system","subtype":"init","session_id":"native-1","model":model})) }
    fn starts(parent: Option<&str>, id: &str, model: &str) -> String {
        emit(json!({"type":"stream_event","parent_tool_use_id":parent,"event":{"type":"message_start","message":{"id":id,"model":model}}}))
    }
    fn says(parent: Option<&str>, id: &str, model: &str) -> String {
        emit(json!({"type":"assistant","parent_tool_use_id":parent,"message":{"id":id,"model":model,"content":[{"type":"text","text":"ok"}]}}))
    }
    fn ends() -> String { emit(json!({"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.02})) }
    /// Every model the thread has shown, in order, without repeats.
    fn models_shown(m: &HarnessManager, id: &str) -> Vec<String> {
        let ReplayResult::Events(events) = m.replay_since(id, None, 0) else { panic!("expected replay") };
        let mut shown: Vec<String> = events.into_iter().filter_map(|e| match e.payload {
            Payload::ThreadUpdated { thread } => thread.model,
            Payload::TurnStarted { model, .. } => model,
            _ => None,
        }).collect();
        shown.dedup();
        shown
    }

    #[tokio::test]
    async fn plan_mode_shows_the_model_that_answers() {
        let turn = |id: &str| ["read -r _\n".into(), init(HAIKU), starts(None, id, SONNET), says(None, id, SONNET), ends()].concat();
        let cli = Cli::new("fixture", &[initialized(json!({})), turn("m1"), turn("m2"), turn("m3"), "cat >/dev/null\n".into()].concat());
        let m = cli.manager();
        let picked = ClaudeSettings { model: Some("haiku".into()), permission_mode: Some("plan".into()), ..Default::default() };
        let id = cli.create_with(&m, picked.clone(), Some("1"), "create").await.unwrap().thread_id;
        let first = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await.thread.last_completed_seq.unwrap();
        for prompt in ["2", "3"] {
            m.send_turn(&id, prompt, None, prompt).await.unwrap();
            until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        }
        assert_eq!(models_shown(&m, &id), ["haiku", HAIKU, SONNET]);
        let ReplayResult::Events(later) = m.replay_since(&id, None, first) else { panic!("expected replay") };
        assert!(!later.iter().any(|e| matches!(e.payload, Payload::ThreadUpdated { .. })), "later turns change nothing");
        assert_eq!(m.get_snapshot(&id).unwrap().thread.settings, ProviderSettings::Claude(picked));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn only_top_level_answers_name_the_model() {
        const OPUS: &str = "claude-opus-5-6";
        const TAGGED: &str = "claude-opus-5-6[1m]";
        let helper = emit(json!({"type":"assistant","parent_tool_use_id":null,"agent_id":"a1","message":{"id":"h1","model":OPUS,"content":[{"type":"text","text":"ok"}]}}));
        for (case, pick, frames, expected) in [
            ("subagents and text of the CLI's own", "haiku", vec![
                init(HAIKU), starts(None, "m1", SONNET), says(None, "m1", SONNET), starts(Some("t1"), "s1", OPUS), says(Some("t1"), "s1", OPUS),
                helper, says(None, "m2", "<synthetic>"), says(None, "m3", ""),
            ], vec!["haiku", HAIKU, SONNET]),
            ("not streamed", "haiku", vec![init(HAIKU), says(None, "m1", SONNET)], vec!["haiku", HAIKU, SONNET]),
            ("two models in one turn", "haiku", vec![
                init(HAIKU), starts(None, "m1", SONNET), says(None, "m1", SONNET), starts(None, "m2", HAIKU), says(None, "m2", HAIKU),
            ], vec!["haiku", HAIKU, SONNET, HAIKU]),
            ("context tag", TAGGED, vec![
                init(TAGGED), starts(None, "m1", OPUS), starts(None, "m2", HAIKU), starts(None, "m3", OPUS),
            ], vec![TAGGED, HAIKU, TAGGED]),
        ] {
            let cli = Cli::new("fixture", &[initialized(json!({})), "read -r _\n".into(), frames.concat(), ends(), "cat >/dev/null\n".into()].concat());
            let m = cli.manager();
            let picked = ClaudeSettings { model: Some(pick.into()), ..Default::default() };
            let id = cli.create_with(&m, picked.clone(), Some("hi"), "create").await.unwrap().thread_id;
            let done = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
            assert_eq!(models_shown(&m, &id), expected, "{case}");
            assert_eq!(done.thread.settings, ProviderSettings::Claude(picked), "{case}");
            m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn a_helper_does_not_disturb_the_answer_in_progress() {
        const OPUS: &str = "claude-opus-5-6";
        let stream = |event: Value| emit(json!({"type":"stream_event","parent_tool_use_id":null,"event":event}));
        let last = |agent: Option<&str>, id: &str, model: &str, block: Value| {
            emit(json!({"type":"assistant","parent_tool_use_id":null,"agent_id":agent,"message":{"id":id,"model":model,"content":[block]}}))
        };
        let body = [
            initialized(json!({})), "read -r _\n".into(), init(HAIKU), starts(None, "m1", SONNET),
            stream(json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}})),
            stream(json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hm"}})),
            last(None, "m1", SONNET, json!({"type":"thinking","thinking":"Hm"})),
            stream(json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}})),
            stream(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hel"}})),
            emit(json!({"type":"stream_event","parent_tool_use_id":null,"agent_id":"a1","event":{"type":"message_start","message":{"id":"h1","model":OPUS}}})),
            last(Some("a1"), "h1", OPUS, json!({"type":"text","text":"ok"})),
            emit(json!({"type":"stream_event","agent_id":"a2","event":{"type":"message_start","message":{"id":"h2"}}})),
            emit(json!({"type":"stream_event","agent_id":"a2","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}})),
            emit(json!({"type":"stream_event","agent_id":"a2","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}})),
            emit(json!({"type":"stream_event","agent_id":"a2","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"unannounced"}}})),
            stream(json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lo"}})),
            last(None, "m1", SONNET, json!({"type":"text","text":"Hello"})),
            ends(), "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let picked = ClaudeSettings { model: Some("haiku".into()), ..Default::default() };
        let id = cli.create_with(&m, picked, Some("hi"), "create").await.unwrap().thread_id;
        let done = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(done.items.iter().filter(|i| i.role != ChatRole::User).map(|i| (i.id.as_str(), i.kind, i.text.as_str())).collect::<Vec<_>>(), [
            ("m1:0", ChatItemKind::Reasoning, "Hm"), ("m1:1", ChatItemKind::Message, "Hello"), ("h1:0", ChatItemKind::Message, "ok"),
            ("h2:0", ChatItemKind::Message, "partial"), ("h2:1", ChatItemKind::Message, "unannounced"),
        ]);
        let copied = handover(&done, None).unwrap();
        assert!(copied.contains("[User]\nhi\n\n[Assistant]\nHello\n--- end"));
        assert_eq!(models_shown(&m, &id), ["haiku", HAIKU, SONNET]);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn the_last_call_of_a_response_says_that_no_other_follows() {
        let stream = |parent: Option<&str>, event: Value| emit(json!({"type":"stream_event","parent_tool_use_id":parent,"event":event}));
        let over = |parent: Option<&str>, why: &str| stream(parent, json!({"type":"message_delta","delta":{"stop_reason":why}}));
        let call = |parent: Option<&str>, index: u32, id: &str| {
            let block = json!({"type":"tool_use","id":id,"name":"Bash","input":{}});
            stream(parent, json!({"type":"content_block_start","index":index,"content_block":block}))
                + &emit(json!({"type":"assistant","parent_tool_use_id":parent,"message":{"id":"m1","model":HAIKU,"content":[block]}}))
        };
        let result = |id: &str| emit(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}}));
        let body = [
            initialized(json!({})), "read -r _\n".into(), init(HAIKU), starts(None, "m1", HAIKU), call(None, 0, "first"), result("first"),
            "read -r _\n".into(), call(None, 1, "last"), starts(Some("first"), "s1", HAIKU), call(Some("first"), 0, "helper"), over(Some("first"), "tool_use"),
            over(None, "tool_use"), result("last"), starts(None, "m2", HAIKU), says(None, "m2", HAIKU), over(None, "end_turn"),
            ends(), "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let id = cli.create(&m, Some("hi")).await.unwrap();
        let ended = |s: &ThreadSnapshot| s.items.iter().filter(|i| i.metadata["response_ended"] == true).map(|i| i.id.clone()).collect::<Vec<_>>();
        let back = |s: &ThreadSnapshot, id: &str| s.items.iter().any(|i| i.id == id && i.metadata["tool_result"].is_object());
        let running = until(&m, &id, |s| back(s, "first")).await;
        assert!(ended(&running).is_empty());
        m.steer_turn(&id, running.thread.active_turn_id.as_deref().unwrap(), "wait", "steer").await.unwrap();
        let done = until(&m, &id, |s| s.thread.active_turn_id.is_none()).await;
        assert!(back(&done, "last"));
        assert_eq!(ended(&done), ["last"]);
        m.shutdown().await;
    }

    #[test]
    fn quiet_subagent_streams_are_dropped_before_live_ones() {
        let mut s = Stream::default();
        s.blocks(Lane::Call("live")).message = "s1".into();
        for n in 0..3 * MAX_LANES {
            s.blocks(Lane::Call(&format!("t{n}")));
            assert_eq!(s.blocks(Lane::Call("live")).message, "s1", "after t{n}");
        }
        assert_eq!(s.sub.len(), MAX_LANES);
        assert!(!s.sub.contains_key("t0") && s.sub.contains_key(&format!("t{}", 3 * MAX_LANES - 1)), "the oldest goes first");
        s.blocks(Lane::Helper("live")).message = "h1".into();
        assert_eq!(s.blocks(Lane::Call("live")).message, "s1");
        assert_eq!(s.blocks(Lane::Helper("live")).message, "h1");
        assert_eq!((s.sub.len(), s.helpers.len(), s.main.message.as_str()), (MAX_LANES, 1, ""));
    }

    #[tokio::test]
    async fn a_subagent_message_cut_by_the_result_stays_one_item() {
        let delta = |text: &str| {
            emit(json!({"type":"stream_event","parent_tool_use_id":"t1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}}))
        };
        let body = [
            initialized(json!({})), "read -r _\n".into(), init(HAIKU),
            emit(json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","model":HAIKU,"content":[{"type":"tool_use","id":"t1","name":"Agent","input":{}}]}})),
            starts(Some("t1"), "s1", HAIKU), delta("o"),
            emit(json!({"type":"stream_event","parent_tool_use_id":"t1","event":{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"partial"}}})),
            emit(json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"in the background"}]}})),
            // The rest comes during the second turn, whose end shows that all of it has been read.
            ends(), "read -r _\n".into(), delta("k"), says(Some("t1"), "s1", HAIKU), ends(), "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let idle = |s: &ThreadSnapshot| s.thread.active_turn_id.is_none();
        let id = cli.create(&m, Some("1")).await.unwrap();
        let cut = until(&m, &id, idle).await;
        let partial = cut.items.iter().find(|i| i.id == "s1:0").unwrap();
        assert_eq!((partial.text.as_str(), partial.parent_tool_use_id.as_deref()), ("o", Some("t1")));
        let thought = cut.items.iter().find(|i| i.id == "s1:1").unwrap();
        assert_eq!((thought.kind, thought.parent_tool_use_id.as_deref()), (ChatItemKind::Reasoning, Some("t1")));
        assert_eq!(snapshot_messages(&cut).collect::<Vec<_>>(), [(true, "1")]);
        let turn = cut.items[0].turn_id.as_deref();
        let second = m.send_turn(&id, "2", None, "2").await.unwrap().turn_id;
        assert_ne!(turn, Some(second.as_str()));
        let done = until(&m, &id, idle).await;
        assert_eq!(done.items.iter().filter(|i| i.role != ChatRole::User)
            .map(|i| (i.id.as_str(), i.turn_id.as_deref(), i.parent_tool_use_id.as_deref(), i.text.as_str())).collect::<Vec<_>>(),
            [("t1", turn, None, "in the background"), ("s1:0", turn, Some("t1"), "ok"), ("s1:1", turn, Some("t1"), "partial")]);
        m.shutdown().await;
    }

    /// Reports the model and cost of every turn `m` bills to API credit.
    fn spending(m: &HarnessManager) -> mpsc::UnboundedReceiver<(String, f64)> {
        let (tx, spent) = mpsc::unbounded_channel();
        m.set_claude_api_hooks(
            Arc::new(|_, account_id| Box::pin(async move {
                Ok(ClaudeApiLaunchEnv { account_id, api_key_or_token: "fixture".into(), base_url: None, tracked_by_proxy: false })
            })),
            Arc::new(move |_, model, _, _, cost| { let _ = tx.send((model, cost)); }),
            Arc::new(|_| {}),
        );
        spent
    }

    #[tokio::test]
    async fn a_late_answer_does_not_undo_a_switch() {
        let body = [
            initialized(json!({})), "read -r _\n".into(), init(HAIKU), starts(None, "m1", HAIKU), "read -r _\n".into(),
            emit(json!({"type":"control_response","response":{"subtype":"success","request_id":"c2","response":{"model":SONNET}}})),
            "while [ ! -f \"${0%/*}/go\" ]; do sleep 0.02; done\n".into(), says(None, "m1", HAIKU), ends(),
            "read -r _\n".into(), says(None, "m2", HAIKU), ends(), "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let mut spent = spending(&m);
        let pick = |model: &str| ClaudeSettings { model: Some(model.into()), api_credit_account_id: Some("account".into()), ..Default::default() };
        let idle = |s: &ThreadSnapshot| s.thread.active_turn_id.is_none();
        let id = cli.create_with(&m, pick("haiku"), Some("hi"), "create").await.unwrap().thread_id;
        m.update_settings(&id, ProviderSettings::Claude(pick("sonnet"))).await.unwrap();
        fs::write(cli.0.join("go"), "").unwrap();
        let done = until(&m, &id, idle).await.thread;
        assert_eq!((done.model.as_deref(), done.settings), (Some(SONNET), ProviderSettings::Claude(pick("sonnet"))));
        assert_eq!(spent.try_recv().unwrap(), (HAIKU.to_owned(), 0.02), "the turn is billed to the model that ran it");
        m.send_turn(&id, "again", None, "again").await.unwrap();
        assert_eq!(until(&m, &id, idle).await.thread.model.as_deref(), Some(HAIKU), "an answer of the next turn is not late");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn api_spend_names_the_model_that_answered() {
        let turn = [init(HAIKU), starts(None, "m1", SONNET), says(None, "m1", SONNET), ends()].concat();
        let cli = Cli::new("fixture", &[initialized(json!({})), "read -r _\n".into(), turn, "cat >/dev/null\n".into()].concat());
        let m = cli.manager();
        let mut spent = spending(&m);
        let picked = ClaudeSettings {
            model: Some("haiku".into()), permission_mode: Some("plan".into()), api_credit_account_id: Some("account".into()), ..Default::default()
        };
        let id = cli.create_with(&m, picked.clone(), Some("hi"), "create").await.unwrap().thread_id;
        assert_eq!(timeout(Duration::from_secs(5), spent.recv()).await.unwrap(), Some((SONNET.to_owned(), 0.02)));
        assert_eq!(m.get_snapshot(&id).unwrap().thread.settings, ProviderSettings::Claude(picked));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn a_replaced_process_no_longer_names_the_model() {
        let cli = Cli::new("fixture", &[initialized(json!({})), "read -r _\n".into(), starts(None, "late", SONNET)].concat());
        let m = cli.manager();
        let picked = ClaudeSettings { model: Some("haiku".into()), ..Default::default() };
        let id = cli.create_with(&m, picked.clone(), None, "create").await.unwrap().thread_id;
        let old = m.pipe(&id).unwrap();
        m.inner.claude.launch(&m, &id, cli.0.to_str(), None, &picked).await.unwrap();
        old.send(json!({"fixture":"exit"})).await.unwrap();
        gone(&old).await;
        let left = m.get_snapshot(&id).unwrap().thread;
        assert_eq!((left.model.as_deref(), left.settings), (Some("haiku"), ProviderSettings::Claude(picked)));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn initialize_fills_commands_and_keeps_an_explicit_mode() {
        let cli = Cli::new("fixture 1.0", &(initialized(json!({"current_permission_mode":"auto","commands":[{"name":"help"},"fixture-command"]})) + "cat > /dev/null\n"));
        let m = cli.manager();
        let s = ClaudeSettings { permission_mode: Some("plan".into()), ..Default::default() };
        let thread = cli.create_with(&m, s.clone(), None, "create").await.unwrap();
        assert_eq!(thread.settings, ProviderSettings::Claude(s));
        let cap = &m.probe_capabilities().await[1];
        assert!(["btw", "help", "fixture-command"].iter().all(|cmd| cap.slash_commands.iter().any(|c| c == cmd)));
        assert_eq!(cap.models, fallback_models());
        assert!(!cap.permission_modes.iter().any(|mode| mode == "manual"));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn initialize_records_a_downgrade_from_auto() {
        for mode in ["default", "manual"] {
            let cli = Cli::new("fixture 1.0", &(initialized(json!({"current_permission_mode":mode})) + "cat > /dev/null\n"));
            let m = cli.manager();
            let thread = cli.create_with(&m, ClaudeSettings { permission_mode: Some("auto".into()), ..Default::default() }, None, "create").await.unwrap();
            assert!(matches!(&thread.settings, ProviderSettings::Claude(c) if c.permission_mode.as_deref() == Some(mode)));
            m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn unattended_desktop_tool_is_allowed_and_user_question_still_waits() {
        let input = json!({"path":"fixture.txt"});
        for mode in ["bypassPermissions"] {
            let body = [
                initialized(json!({"current_permission_mode":mode})), "read -r _\n".into(),
                emit(json!({"type":"control_request","request_id":"mcp","request":{"subtype":"can_use_tool","tool_name":"mcp__desktop__read","input":input}})),
                "IFS= read -r reply\nprintf '%s\\n' \"$reply\" > \"$0.reply\"\n".into(),
                emit(json!({"type":"control_request","request_id":"question","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which file?"}]}}})),
                "cat > /dev/null\n".into(),
            ].concat();
            let cli = Cli::new("fixture 1.0", &body);
            let m = cli.manager();
            let thread = cli.create_with(&m, ClaudeSettings { permission_mode: Some(mode.into()), ..Default::default() }, Some("read"), "create").await.unwrap();
            let waiting = until(&m, &thread.thread_id, |s| !s.pending_approvals.is_empty()).await;
            assert_eq!((waiting.pending_approvals.len(), waiting.pending_approvals[0].tool_name.as_deref()), (1, Some("AskUserQuestion")));
            let reply: Value = serde_json::from_str(&fs::read_to_string(cli.0.join("claude.reply")).unwrap()).unwrap();
            assert_eq!(reply, json!({"type":"control_response","response":{"subtype":"success","request_id":"mcp","response":{"behavior":"allow","updatedInput":input}}}));
            m.shutdown().await;
        }
    }

    const FAILING_INIT: &str = "echo spawned >> \"$0.count\"\nexit 1\n";
    fn spawn_count(cli: &Cli) -> usize { fs::read_to_string(cli.0.join("claude.count")).map_or(0, |s| s.lines().count()) }
    fn version_count(cli: &Cli) -> usize { fs::read_to_string(cli.0.join("claude.versions")).map_or(0, |s| s.lines().count()) }
    /// `claude` as the native installer leaves it: a symlink to `versions/<number>`.
    fn install(cli: &Cli, number: &str) {
        let (file, link) = (cli.0.join("versions").join(number), cli.0.join("claude"));
        fs::create_dir_all(cli.0.join("versions")).unwrap();
        fs::write(&file, script(&format!("{number} (Claude Code)"), FAILING_INIT)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&file, &link).unwrap();
    }

    #[tokio::test]
    async fn probe_proactively_discovers_models_without_launching_thread() {
        let body = format!("printf '%s\\n' \"$@\" > \"$0.args\"\n{}cat > /dev/null\n", initialized(json!({
            "commands":[{"name":"help"},"fixture-command"],
            "models":[
                {"value":"opus","resolvedModel":"claude-opus-6","displayName":"Opus 6","isDefault":true},
                {"value":"fable","resolvedModel":"claude-fable-6","displayName":"Fable 6"},
            ],
        })));
        let cli = Cli::new("2.1.400 (Claude Code)", &body);
        let m = cli.manager();
        let cap = &m.probe_capabilities().await[1];
        assert!(cap.available);
        assert_eq!(model_rows(&cap.models), [("opus", "Opus 6", true), ("fable", "Fable 6", false)]);
        assert!(["help", "fixture-command"].iter().all(|cmd| cap.slash_commands.iter().any(|c| c == cmd)));
        assert!(m.list_threads().is_empty());
        let args = fs::read_to_string(cli.0.join("claude.args")).unwrap();
        for flag in ["-p", "--no-session-persistence", "--permission-prompt-tool", "stream-json"] {
            assert!(args.lines().any(|a| a == flag), "{flag} missing from {args}");
        }
        assert!(!args.contains("--resume") && !args.contains("--model"));
        fs::remove_file(cli.0.join("claude.args")).unwrap();
        *lock(&m.inner.capability_cache) = None;
        assert_eq!(m.probe_capabilities().await[1].models, cap.models);
        assert!(!cli.0.join("claude.args").exists(), "a fresh catalog for the same CLI is reused without spawning");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn slow_version_and_initialize_keep_the_last_catalog_and_retry_soon() {
        let catalog = |name: &str| initialized(json!({"models":[{"value":"opus","displayName":name}]}));
        let cli = Cli::new("2.1.400", &catalog("Original"));
        let m = cli.manager();
        let claude = &m.inner.claude;
        let initial = claude.probe(None, false).await;
        assert_eq!(initial.models[0].display_name, "Original");
        for stalled in ["#!/bin/sh\nexec sleep 60\n".to_owned(), script("2.1.401", "exec sleep 60\n")] {
            fs::write(cli.0.join("claude"), stalled).unwrap();
            let cap = claude.probe_with_timeout(None, true, Duration::from_millis(300)).await;
            assert!(cap.available && cap.models_stale);
            assert_eq!(cap.models, initial.models);
        }
        fs::write(cli.0.join("claude"), script("2.1.401", &catalog("Updated"))).unwrap();
        lock(&claude.probe_state).last_attempt = Instant::now().checked_sub(Duration::from_secs(31));
        let cap = claude.probe(None, false).await;
        assert!(cap.available && !cap.models_stale);
        assert_eq!(cap.models[0].display_name, "Updated");
        m.shutdown().await;
    }

    #[tokio::test]
    async fn probe_falls_back_on_initialize_failure_with_backoff() {
        let cli = Cli::new("2.1.400 (Claude Code)", FAILING_INIT);
        let m = cli.manager();
        let claude = &m.inner.claude;
        let cap = claude.probe(None, false).await;
        assert!(cap.available);
        assert_eq!((cap.models, spawn_count(&cli)), (fallback_models(), 1));
        assert_eq!((claude.probe(None, false).await.models, spawn_count(&cli)), (fallback_models(), 1), "a failed probe is not retried at once");
        lock(&claude.probe_state).last_attempt = Instant::now().checked_sub(PROBE_RETRY_BACKOFF + Duration::from_secs(1));
        claude.probe(None, false).await;
        assert_eq!(spawn_count(&cli), 2, "the backoff expires");
        claude.probe(None, true).await;
        assert_eq!(spawn_count(&cli), 3, "a forced probe ignores the backoff");
        fs::write(cli.0.join("claude"), script("2.1.401 (Claude Code)", FAILING_INIT)).unwrap();
        claude.probe(None, false).await;
        assert_eq!(spawn_count(&cli), 4, "a new CLI version is probed immediately");
        m.shutdown().await;
    }

    #[test]
    fn only_a_versioned_path_names_its_version() {
        let path = Path::new("/Users/me/.local/share/claude/versions/2.1.358");
        assert!(names_version(path, "2.1.358 (Claude Code)"));
        for other in ["2.1.35 (Claude Code)", "claude 2.1.358", ""] { assert!(!names_version(path, other), "{other:?}"); }
    }

    #[tokio::test]
    async fn an_unchanged_cli_is_asked_for_its_version_once() {
        let cli = Cli::new("fixture", "");
        install(&cli, "2.1.400");
        let m = cli.manager();
        for (force, asked) in [(false, 1), (false, 1), (true, 2), (false, 2)] {
            let cap = m.inner.claude.probe(None, force).await;
            assert_eq!((cap.cli_version.as_deref(), version_count(&cli)), (Some("2.1.400 (Claude Code)"), asked), "force: {force}");
        }
        m.shutdown().await;
    }

    #[tokio::test]
    async fn an_updated_or_missing_cli_is_asked_again() {
        let cli = Cli::new("fixture", "");
        install(&cli, "2.1.401");
        install(&cli, "2.1.400");
        let (file, m) = (cli.0.join("versions/2.1.400"), cli.manager());
        let probe = async || {
            let cap = m.inner.claude.probe(None, false).await;
            (cap.cli_version.or(cap.unavailable_reason).unwrap(), version_count(&cli))
        };
        let said = |number: &str, asked: usize| (format!("{number} (Claude Code)"), asked);

        let updating = |how: &str| script("2.1.400 (Claude Code)", FAILING_INIT).replace("echo asked", &format!("{how}; echo asked"));
        fs::write(&file, updating("ln -sf versions/2.1.401 \"$0\"")).unwrap();
        assert_eq!(probe().await, said("2.1.400", 1), "updated while it answers");
        assert_eq!(probe().await, said("2.1.401", 2));
        assert_eq!(probe().await, said("2.1.401", 2));

        install(&cli, "2.1.400");
        assert_eq!(probe().await, said("2.1.400", 3));
        fs::write(&file, script("2.1.402 (Claude Code)", FAILING_INIT)).unwrap();
        assert_eq!(probe().await, said("2.1.402", 4), "overwritten in place");
        fs::remove_file(cli.0.join("claude")).unwrap();
        assert_eq!(probe().await, ("cli_missing".into(), 4));
        install(&cli, "2.1.400");
        assert_eq!(probe().await, said("2.1.400", 5));

        fs::rename(cli.0.join("claude"), cli.0.join("away")).unwrap();
        assert_eq!(probe().await, ("cli_missing".into(), 5));
        fs::rename(cli.0.join("away"), cli.0.join("claude")).unwrap();
        assert_eq!(probe().await, said("2.1.400", 6), "a failure clears the stored answer");
        fs::write(&file, updating("cp \"${0%/*}/versions/2.1.401\" \"$0\"")).unwrap();
        assert_eq!(probe().await, said("2.1.400", 7), "overwritten while it answers");
        assert_eq!(probe().await, said("2.1.401", 8));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn a_wrapper_is_asked_every_time() {
        let cli = Cli::new("fixture", "");
        fs::write(cli.0.join("claude"), "#!/bin/sh\nexec \"${0%/*}/real\" \"$@\"\n").unwrap();
        let (real, m) = (cli.0.join("real"), cli.manager());
        for version in ["2.1.400 (Claude Code)", "2.1.401 (Claude Code)"] {
            fs::write(&real, script(version, FAILING_INIT)).unwrap();
            fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(m.inner.claude.probe(None, false).await.cli_version.as_deref(), Some(version));
        }
        assert_eq!(lines(&cli, "real.versions").len(), 2);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn models_cache_roundtrips_and_reprobes_on_version_change() {
        let v1 = json!([{"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","isDefault":true}]);
        let cli = Cli::new("2.1.336 (Claude Code)", &(initialized(json!({"models":v1,"commands":["help"]})) + "cat > /dev/null\n"));
        let store = cli.0.join("state").join("harness-threads.json");
        let cache_file = cli.0.join("state").join("claude-models-cache.json");
        let read_cache = || serde_json::from_slice::<ClaudeModelsCache>(&fs::read(&cache_file).unwrap()).unwrap();

        let m = cli.manager().with_persistence(store.clone());
        let models = m.probe_capabilities().await[1].models.clone();
        assert_eq!(model_rows(&models), [("opus", "Opus 5.5", true)]);
        let saved = read_cache();
        assert_eq!((saved.version, saved.cli_version.as_str(), saved.commands.as_slice(), &saved.models),
            (MODELS_CACHE_VERSION, "2.1.336 (Claude Code)", ["help".to_string()].as_slice(), &models));
        assert!(saved.probed_at_unix > 0);
        assert_eq!(fs::metadata(&cache_file).unwrap().permissions().mode() & 0o777, 0o600);
        m.shutdown().await;

        fs::write(cli.0.join("claude"), script("2.1.336 (Claude Code)", FAILING_INIT)).unwrap();
        let m = cli.manager().with_persistence(store.clone());
        let cap = &m.probe_capabilities().await[1];
        assert_eq!((model_rows(&cap.models), spawn_count(&cli)), (vec![("opus", "Opus 5.5", true)], 0), "the cache answers at startup");
        assert!(cap.slash_commands.iter().any(|c| c == "help"));
        m.shutdown().await;

        let v2 = json!([
            {"value":"opus","resolvedModel":"claude-opus-6","displayName":"Opus 6","isDefault":true},
            {"value":"haiku","resolvedModel":"claude-haiku-5-5","displayName":"Haiku 5.5"},
        ]);
        fs::write(cli.0.join("claude"), script("2.2.0 (Claude Code)", &(initialized(json!({"models":v2})) + "cat > /dev/null\n"))).unwrap();
        let m = cli.manager().with_persistence(store.clone());
        assert_eq!(model_rows(&m.probe_capabilities().await[1].models), [("opus", "Opus 6", true), ("haiku", "Haiku 5.5", false)]);
        let saved = read_cache();
        assert_eq!((saved.cli_version.as_str(), saved.models.len(), saved.commands.as_slice()), ("2.2.0 (Claude Code)", 2, ["help".to_string()].as_slice()));
        m.shutdown().await;

        for junk in ["{not json".to_string(), json!({"version":99,"cli_version":"x","probed_at_unix":1,"models":v1}).to_string()] {
            fs::write(&cache_file, junk).unwrap();
            let fresh = ClaudeManager::new(cli.0.join("claude"));
            fresh.configure_cache_path(cache_file.clone());
            assert!(lock(&fresh.models).is_empty() && lock(&fresh.probe_state).probed_version.is_none());
        }
    }

    #[tokio::test]
    async fn failed_launch_says_why() {
        for (stderr, expected) in [("No conversation found with session ID: 0b1c", "session_unavailable"), ("Error: not logged in", "transport_closed")] {
            let cli = Cli::new("fixture 1.0", &format!("read -r _\necho '{stderr}' >&2\nexit 1\n"));
            let m = cli.manager();
            assert_eq!(cli.create(&m, None).await.unwrap_err(), expected);
            assert!(m.list_threads().is_empty());
            m.shutdown().await;
        }
    }
}
