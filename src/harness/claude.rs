use super::*;

const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// The first CLI whose `--help` was seen to list `manual` under `--permission-mode`.
const MANUAL_MODE_SINCE: (u64, u64, u64) = (2, 1, 336);
/// Changed lines of one side of an edit that an approval card shows.
const DIFF_LINES: usize = 400;

pub(super) struct ClaudeManager {
    bin: PathBuf,
    commands: Mutex<Vec<String>>,
    /// The model list of the last `initialize` reply. Empty until a CLI has answered one.
    models: Mutex<Vec<ModelOption>>,
}
impl ClaudeManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            commands: Mutex::default(),
            models: Mutex::default(),
        }
    }
    pub(super) async fn probe(&self, home: Option<PathBuf>) -> ProviderCapabilities {
        let mut cap = capability(Provider::Claude, HarnessSurface::ClaudeStreamJson);
        let live = self.live_commands();
        let (names, entries) = command_catalog(Provider::Claude, home, live).await;
        cap.slash_commands = names;
        cap.slash_command_entries = entries;
        let result = timeout(
            Duration::from_secs(5),
            cli_command(&self.bin)
                .arg("--version")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await;
        match result {
            Ok(Ok(v)) if v.status.success() => {
                cap.cli_version = Some(String::from_utf8_lossy(&v.stdout).trim().into())
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return unavailable(cap, "cli_missing".into());
            }
            _ => return unavailable(cap, "version_probe_failed".into()),
        }
        let learned = lock(&self.models).clone();
        cap.models = if learned.is_empty() {
            fallback_models()
        } else {
            learned
        };
        cap.permission_modes = [
            "default",
            "acceptEdits",
            "plan",
            "auto",
            "dontAsk",
            "bypassPermissions",
        ]
        .map(String::from)
        .to_vec();
        if manual_supported(cap.cli_version.as_deref()) {
            cap.permission_modes.insert(1, "manual".into());
        }
        cap
    }
    pub(super) fn live_commands(&self) -> Vec<String> {
        lock(&self.commands).clone()
    }
    /// Keep what an `initialize` reply says about the CLI: its models and its commands.
    fn learn(&self, m: &HarnessManager, response: &Value) {
        let models = parse_models(&response["models"]);
        let commands: Vec<String> = array(&response["commands"])
            .filter_map(|c| c.as_str().map(str::to_owned).or_else(|| string(c, "name")))
            .filter(|name| !commands::is_blocked_cloud_slash(Provider::Claude, name))
            .collect();
        let mut changed = false;
        if !models.is_empty() {
            let mut known = lock(&self.models);
            changed = *known != models;
            *known = models;
        }
        // `system/init` carries the authoritative list once a turn has run.
        if !commands.is_empty() {
            let mut known = lock(&self.commands);
            if known.is_empty() {
                *known = commands;
                changed = true;
            }
        }
        if changed {
            *lock(&m.inner.capability_cache) = None;
        }
    }
    pub(super) async fn launch(
        &self,
        m: &HarnessManager,
        id: &str,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &ClaudeSettings,
    ) -> Result<()> {
        let mut cmd = cli_command(&self.bin);
        cmd.args([
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            r#"--settings={"disableRemoteControl":true,"remoteControlAtStartup":false}"#,
        ]);
        if resume.is_some_and(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&ProviderSettings::Claude(s.clone()))?;
        // `default` is not passed as a flag. It is set once the CLI is up, below.
        let default_mode = s.permission_mode.as_deref() == Some("default");
        // One `--flag=value` token each: a value can never be parsed as a flag of its own.
        for (flag, value) in [
            ("--model", s.model.as_deref()),
            ("--effort", s.effort.as_deref()),
            (
                "--permission-mode",
                s.permission_mode.as_deref().filter(|_| !default_mode),
            ),
            ("--resume", resume),
        ] {
            if let Some(value) = value {
                cmd.arg(format!("{flag}={value}"));
            }
        }
        if !s.allowed_tools.is_empty() {
            cmd.arg(format!("--allowedTools={}", s.allowed_tools.join(",")));
        }
        // Always scrub inherited Anthropic auth/proxy/provider overrides in BOTH subscription and
        // API credit modes so `eval "$(nocap api env)"` in the parent shell never pollutes sessions.
        for var in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ] {
            cmd.env_remove(var);
        }
        let token = if let Some(selector) = s.api_credit_account_id.as_deref() {
            let env = m.resolve_claude_api_key(id, selector).await?;
            cmd.env("ANTHROPIC_API_KEY", &env.api_key_or_token);
            if let Some(base_url) = env.base_url {
                cmd.env("ANTHROPIC_BASE_URL", base_url);
            }
            // When routed via nocap's local proxy, the proxy tracks exact spend/tokens directly;
            // skip harness result spend hook to prevent double-counting.
            m.reset_thread_claude_api_account(
                id,
                if env.tracked_by_proxy {
                    None
                } else {
                    Some(env.account_id)
                },
            );
            Some(ClaudeApiToken {
                token: env.api_key_or_token,
                revoke: lock(&m.inner.claude_token_revoke).clone(),
            })
        } else {
            m.revoke_claude_api_session(id);
            None
        };
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let revoke_session_on_error = token.as_ref().is_some_and(|token| token.revoke.is_none());
        let result = self.start(m, id, cmd, s, token).await;
        if result.is_err() && revoke_session_on_error {
            m.revoke_claude_api_session(id);
        }
        result
    }

    async fn start(
        &self,
        m: &HarnessManager,
        id: &str,
        cmd: Command,
        s: &ClaudeSettings,
        token: Option<ClaudeApiToken>,
    ) -> Result<()> {
        let tid = id.to_owned();
        let mut stream = Stream::default();
        let pipe = Pipe::spawn(cmd, m, PipeOwner::Claude(id, token), move |m, p, msg| {
            stream.frame(m, p, &tid, &msg)
        })?;
        let response = match control(&pipe, json!({"subtype":"initialize","hooks":null})).await {
            Ok(response) => response,
            Err(e) => {
                // Closing waits for the CLI to exit, so its last stderr lines are in.
                pipe.close().await;
                return Err(launch_error(e, pipe.stderr_tail()));
            }
        };
        self.learn(m, &response);
        // Without the flag the CLI starts in the mode it is configured for, which may
        // never ask. A thread that asked for `default` must not run a turn in that.
        if s.permission_mode.as_deref() == Some("default")
            && string(&response, "current_permission_mode").as_deref() != Some("default")
            && let Err(e) =
                control(&pipe, json!({"subtype":"set_permission_mode","mode":"default"})).await
        {
            pipe.close().await;
            return Err(e);
        }
        // Sync the CLI's reported mode on unset launch or when policy/model downgrades an unattended mode.
        if let Some(mode) = response["current_permission_mode"].as_str()
            && (s.permission_mode.is_none() && valid_cli_value(mode)
                || matches!(s.permission_mode.as_deref(), Some("auto" | "bypassPermissions" | "dontAsk"))
                    && matches!(mode, "default" | "manual"))
        {
            m.modify_summary(id, |thread| {
                if let ProviderSettings::Claude(settings) = &mut thread.settings
                    && settings.permission_mode == s.permission_mode
                {
                    settings.permission_mode = Some(mode.to_owned());
                }
            });
        }
        Ok(())
    }
}
fn model(id: &str, name: &str, is_default: bool) -> ModelOption {
    ModelOption {
        id: id.into(),
        display_name: name.into(),
        description: None,
        default_effort: None,
        supported_efforts: EFFORTS.map(String::from).to_vec(),
        service_tiers: vec![],
        is_default,
    }
}
/// Shown until a CLI has answered `initialize` with its own list.
fn fallback_models() -> Vec<ModelOption> {
    vec![
        model("claude-fable-5-2", "Fable 5.2", false),
        model("claude-opus-5-5", "Opus 5.5", true),
        model("sonnet", "Sonnet", false),
        model("haiku", "Haiku", false),
    ]
}
/// The `models` of an `initialize` reply, one entry per model. The CLI lists `default`
/// next to the alias it resolves to, and may list an alias next to its full ID.
fn parse_models(models: &Value) -> Vec<ModelOption> {
    // Each kept entry with the model it resolves to.
    let mut out: Vec<(String, ModelOption)> = Vec::new();
    for m in array(models) {
        let Some(id) = string(m, "value")
            .or_else(|| string(m, "id"))
            .filter(|id| valid_cli_value(id))
        else {
            continue;
        };
        let resolved = string(m, "resolvedModel").unwrap_or_else(|| id.clone());
        let option = ModelOption {
            display_name: string(m, "displayName")
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| id.clone()),
            description: string(m, "description"),
            default_effort: None,
            supported_efforts: array(&m["supportedEffortLevels"])
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect(),
            service_tiers: vec![],
            is_default: id == "default" || m["is_default"] == true || m["isDefault"] == true,
            id,
        };
        let same = out.iter_mut().find(|(known_resolved, known)| {
            *known_resolved == resolved || known.id == resolved || *known_resolved == option.id
        });
        let Some((_, known)) = same else {
            out.push((resolved, option));
            continue;
        };
        let is_default = known.is_default || option.is_default;
        if known.id == "default" {
            // Name the model itself and mark it, rather than list "Default" beside it.
            *known = option;
        } else if option.id != "default" && known.display_name == known.id {
            known.display_name = option.display_name;
        }
        known.is_default = is_default;
    }
    out.into_iter().map(|(_, option)| option).collect()
}
fn manual_supported(cli_version: Option<&str>) -> bool {
    let mut parts = cli_version
        .and_then(|v| v.split_whitespace().next())
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse::<u64>().ok());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch))) => {
            (major, minor, patch) >= MANUAL_MODE_SINCE
        }
        _ => false,
    }
}
/// Why the CLI did not come up, from what it wrote to stderr before it exited.
fn launch_error(error: String, stderr: Option<String>) -> String {
    if stderr.as_deref().is_some_and(|s| s.contains("No conversation found")) {
        "session_unavailable".into()
    } else {
        error
    }
}
pub(super) async fn control(p: &Pipe, request: Value) -> Result<Value> {
    control_within(p, request, p.patience()).await
}
async fn control_within(p: &Pipe, request: Value, patience: Duration) -> Result<Value> {
    let id = format!("c{}", p.next.fetch_add(1, Ordering::Relaxed));
    p.rpc_within(
        id.clone(),
        json!({"type":"control_request","request_id":id,"request":request}),
        patience,
    )
    .await
}
/// What a caller is told when the CLI cannot answer beside its conversation.
pub(super) const SIDE_QUESTION_UNSUPPORTED: &str = "side_question_unsupported";
/// The answer is a whole model reply, so it gets longer than a control request does.
const SIDE_QUESTION_TIMEOUT: Duration = Duration::from_secs(120);

/// Whether a refused control request says the CLI does not take it, rather than
/// that it tried and failed.
fn unsupported(error: &str) -> bool {
    let error = error.to_lowercase();
    ["unsupported", "not supported", "unknown", "unrecognized", "not available"]
        .iter()
        .any(|sign| error.contains(sign))
}
/// The reply to a `side_question` request as the wire answer.
fn side_answer(reply: &Value) -> Result<SideQuestionResponse> {
    let response = string(reply, "response")
        .filter(|text| !text.trim().is_empty())
        .ok_or("side_question_failed")?;
    let fallback = &reply["refusal_fallback"];
    // The CLI flags an answer another model gave after the first one refused.
    let fallback_notice = match fallback {
        Value::String(notice) if !notice.trim().is_empty() => Some(notice.clone()),
        Value::Bool(true) => Some("Answered by a fallback model after a refusal.".into()),
        Value::Object(_) => ["message", "notice", "text"]
            .iter()
            .find_map(|key| string(fallback, key))
            .or_else(|| Some(fallback.to_string())),
        _ => None,
    };
    Ok(SideQuestionResponse {
        response,
        synthetic: reply["synthetic"].as_bool().unwrap_or(false),
        fallback_notice,
    })
}
/// Ask the CLI's `/btw`. It answers from the conversation without adding to it, and
/// does so while a turn runs.
pub(super) async fn side_question(
    p: &Pipe,
    question: &str,
    history: &[SideExchange],
) -> Result<SideQuestionResponse> {
    let request = json!({"subtype":"side_question","question":question,"history":history});
    match control_within(p, request, SIDE_QUESTION_TIMEOUT).await {
        Ok(reply) => side_answer(&reply),
        Err(e) if unsupported(&e) => Err(SIDE_QUESTION_UNSUPPORTED.into()),
        Err(e) => Err(e),
    }
}
/// Apply what can change on a running CLI. Returns the model the CLI says it now
/// runs, when a model change told it.
pub(super) async fn live_settings(
    m: &HarnessManager,
    id: &str,
    old: &ClaudeSettings,
    new: &ClaudeSettings,
) -> Result<Option<String>> {
    if old.allowed_tools != new.allowed_tools {
        return Err("restart_required".into());
    }
    let idle = m.summary(id)?.active_turn_id.is_none();
    if old.api_credit_account_id != new.api_credit_account_id {
        if !idle {
            return Err("turn_active".into());
        }
        // Close the idle CLI process & revoke any prior session proxy token so the next turn
        // relaunches cleanly under the newly selected billing mode (Subscription vs API Credits).
        m.revoke_claude_api_session(id);
        if let Ok(p) = m.pipe(id) {
            p.close().await;
        }
        return Ok(None);
    }
    let p = match m.pipe(id) {
        Ok(p) => p,
        Err(_) if idle => return Ok(None), // All settings will be applied on launch.
        Err(e) => return Err(e),
    };
    if old.effort != new.effort {
        let flags =
            json!({"subtype":"apply_flag_settings","settings":{"effortLevel":new.effort}});
        if control(&p, flags).await.is_err() {
            // A CLI that cannot change effort in place takes it as a flag of its next launch.
            if !idle {
                return Err("restart_required".into());
            }
            p.close().await;
            return Ok(None);
        }
    }
    let mut resolved = None;
    if old.model != new.model {
        let reply = control(&p, json!({"subtype":"set_model","model":new.model})).await?;
        resolved = string(&reply, "model").filter(|model| !model.trim().is_empty());
        let running = resolved.clone().or_else(|| new.model.clone());
        m.modify_summary(id, |thread| {
            thread.model = running;
            if let ProviderSettings::Claude(settings) = &mut thread.settings {
                settings.model = new.model.clone();
            }
        });
    }
    if old.permission_mode != new.permission_mode {
        m.ensure_visible(id)?;
        let mode = new.permission_mode.as_deref().unwrap_or("default");
        control(&p, json!({"subtype":"set_permission_mode","mode":mode})).await?;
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
    // The CLI can emit one assistant envelope per completed block of a message.
    // Partial events have an explicit index, while standalone envelopes have a UUID.
    fn single_index(&mut self, envelope: Option<&str>, block: &Value) -> u64 {
        if let Some(index) = envelope.and_then(|uuid| self.envelopes.get(uuid)) {
            return *index;
        }
        let index = self
            .uncommitted
            .pop_front()
            .or_else(|| {
                block["id"].as_str().and_then(|id| {
                    self.ids
                        .iter()
                        .find(|(_, known)| known.as_str() == id)
                        .map(|(idx, _)| *idx)
                })
            })
            .unwrap_or_else(|| self.ids.keys().max().map_or(0, |i| i.saturating_add(1)));
        if let Some(uuid) = envelope {
            self.envelopes.insert(uuid.into(), index);
        }
        index
    }

    fn block_id(&mut self, index: u64, block: &Value) -> String {
        if self.message.is_empty() {
            self.message = uid();
        }
        self.ids
            .entry(index)
            .or_insert_with(|| {
                string(block, "id").unwrap_or_else(|| format!("{}:{index}", self.message))
            })
            .clone()
    }
}
fn parse_rate_limit(info: &Value, previous: Option<&LiveRateLimit>) -> Option<LiveRateLimit> {
    let window_label = string(info, "rateLimitType").filter(|label| !label.trim().is_empty());
    // The snapshot has a single rate limit. An unscoped event cannot update a known weekly limit.
    if window_label.is_none()
        && previous.and_then(|r| r.window_label.as_deref()) == Some("seven_day")
    {
        return None;
    }
    Some(LiveRateLimit {
        status: string(info, "status")?,
        window_label,
        utilization: info["utilization"].as_f64(),
        resets_at: string(info, "resetsAt").or_else(|| {
            chrono::DateTime::from_timestamp(info["resetsAt"].as_i64()?, 0).map(|d| d.to_rfc3339())
        }),
    })
}

#[derive(Default)]
struct Stream {
    streams: HashMap<Option<String>, Blocks>,
}
impl Stream {
    fn frame(&mut self, m: &HarnessManager, p: &Arc<Pipe>, id: &str, v: &Value) {
        let Ok(t) = m.summary(id) else { return };
        let parent_turn = v["parent_tool_use_id"].as_str().and_then(|parent| {
            m.threads()
                .get(id)?
                .state
                .snapshot
                .items
                .iter()
                .find(|i| i.id == parent)?
                .turn_id
                .clone()
        });
        let turn = parent_turn.as_deref().or(t.active_turn_id.as_deref());
        match v["type"].as_str() {
            Some("control_response") => {
                let r = &v["response"];
                if let Some(key) = r["request_id"].as_str() {
                    p.reply(
                        key,
                        if r["subtype"] == "success" {
                            Ok(r["response"].clone())
                        } else {
                            Err(string(r, "error").unwrap_or_else(|| "control_error".into()))
                        },
                        m,
                    );
                }
            }
            Some("system") if v["subtype"] == "init" => {
                // The session ID lives on the summary. It is not a transcript item.
                if m.bind(id, p, string(v, "session_id")) {
                    let model = string(v, "model");
                    // Published even without a model, so clients learn the bound session.
                    m.modify_summary(id, |s| {
                        if model.is_some() {
                            s.model = model;
                        }
                    });
                }
                if let Ok(mut commands) =
                    serde_json::from_value::<Vec<String>>(v["slash_commands"].clone())
                {
                    // A command that needs the interactive terminal cannot run in a chat.
                    let bare = |name: &str| name.trim_start_matches('/').to_lowercase();
                    let terminal: Vec<String> = array(&v["terminal_slash_commands"])
                        .filter_map(Value::as_str)
                        .map(bare)
                        .collect();
                    const INTERNAL_OR_TUI: &[&str] = &[
                        "agents",
                        "auto-mode-setup",
                        "color",
                        "config",
                        "design-consent",
                        "design-revoke",
                        "doctor",
                        "focus",
                        "heapdump",
                        "reload-plugins",
                        "team-onboarding",
                        "workflow-launch-exec",
                    ];
                    commands.retain(|name| {
                        let key = bare(name);
                        !key.starts_with("__")
                            && !terminal.contains(&key)
                            && !INTERNAL_OR_TUI.contains(&key.as_str())
                    });
                    let mut known = lock(&m.inner.claude.commands);
                    if *known != commands {
                        *known = commands;
                        *lock(&m.inner.capability_cache) = None;
                    }
                }
            }
            // What `/usage`, `/cost`, `/context` and the like print instead of a reply.
            Some("system") if v["subtype"] == "local_command_output" => {
                let Some(text) = tool_result_text(&v["content"]).filter(|t| !t.trim().is_empty())
                else {
                    return;
                };
                let id_of = string(v, "uuid").unwrap_or_else(uid);
                let mut i = item(id_of, turn, ChatItemKind::Message, v.clone());
                i.text = text;
                i.status = Some("completed".into());
                m.publish_event(id, turn, Payload::ItemUpserted { item: i });
            }
            Some("system") if v["subtype"] == "compact_boundary" => {
                let id_of = string(v, "uuid").unwrap_or_else(uid);
                let mut i = item(id_of, turn, ChatItemKind::Artifact, v.clone());
                i.title = Some("compact_boundary".into());
                i.text = "Conversation compacted".into();
                i.status = Some("completed".into());
                m.publish_event(id, turn, Payload::ItemUpserted { item: i });
            }
            Some("stream_event") => self.partial(m, id, turn, v),
            Some("assistant") => self.assistant(m, id, turn, v),
            Some("user") => {
                for b in array(&v["message"]["content"]).filter(|b| b["type"] == "tool_result") {
                    let Some(tool) = b["tool_use_id"].as_str() else {
                        continue;
                    };
                    m.publish(id, turn, |r| {
                        let mut i = r
                            .state
                            .snapshot
                            .items
                            .iter()
                            .find(|i| i.id == tool)
                            .cloned()
                            .unwrap_or_else(|| {
                                item(tool.into(), turn, ChatItemKind::ToolCall, json!({}))
                            });
                        i.status = Some(
                            if b["is_error"] == true {
                                "failed"
                            } else {
                                "completed"
                            }
                            .into(),
                        );
                        if let Some(output) = tool_result_text(&b["content"]) {
                            i.text = output;
                        }
                        i.metadata["tool_result"] = b.clone();
                        i.metadata["tool_use_result"] = v["tool_use_result"].clone();
                        Some(Payload::ItemUpserted { item: i })
                    });
                }
            }
            Some("control_request") => tool_request(m, p, id, turn, v),
            Some("control_cancel_request") => m.cancel_native(p, &v["request_id"], Some(id)),
            Some("rate_limit_event") => m.publish(id, turn, |runtime| {
                let previous = runtime.state.snapshot.rate_limit.as_ref();
                let rate_limit = parse_rate_limit(&v["rate_limit_info"], previous)?;
                Some(Payload::RateLimitUpdated { rate_limit })
            }),
            Some("result") => {
                if let Some(turn) = turn {
                    // Usage and cost are the whole of a result. It is not a transcript item.
                    let mut u = usage(&v["usage"]);
                    u.total_cost_usd = v["total_cost_usd"].as_f64();
                    m.record_claude_api_turn_spend(
                        id,
                        t.model.as_deref().unwrap_or("claude"),
                        u.input_tokens,
                        u.output_tokens,
                        u.total_cost_usd,
                    );
                    m.publish_event(id, Some(turn), Payload::TokenUsageUpdated { usage: u });
                    let error = v["is_error"] == true
                        || v["subtype"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("error"));
                    // The CLI may end an interrupted turn with an error subtype.
                    let (status, error) = if t.status == ThreadRunStatus::Stopping
                        || v["stop_reason"] == "interrupted"
                    {
                        ("interrupted", None)
                    } else if error {
                        ("failed", Some(failure(v)))
                    } else {
                        ("completed", None)
                    };
                    m.finish(id, turn, status, error);
                }
                self.streams.remove(&None);
            }
            _ => {}
        }
    }
    fn partial(&mut self, m: &HarnessManager, id: &str, turn: Option<&str>, v: &Value) {
        let parent = string(v, "parent_tool_use_id");
        let stream = self.streams.entry(parent.clone()).or_default();
        let e = &v["event"];
        let index = e["index"].as_u64().unwrap_or_default();
        let b = &e["content_block"];
        match e["type"].as_str() {
            Some("message_start") => {
                let native = string(&e["message"], "id");
                *stream = Blocks {
                    message: native.clone().unwrap_or_else(uid),
                    native,
                    ..Default::default()
                };
            }
            Some("content_block_start") => {
                stream.uncommitted.push_back(index);
                let i = block(stream.block_id(index, b), turn, parent, b);
                if !empty_artifact(&i) {
                    m.publish_event(id, turn, Payload::ItemUpserted { item: i });
                }
            }
            Some("content_block_delta") => {
                if !stream.ids.contains_key(&index) {
                    stream.uncommitted.push_back(index);
                }
                let item_id = stream.block_id(index, b);
                let d = &e["delta"];
                let payload = match d["type"].as_str() {
                    Some("text_delta") => {
                        string(d, "text").map(|delta| Payload::TextDelta { item_id, delta })
                    }
                    Some("thinking_delta") => string(d, "thinking")
                        .map(|delta| Payload::ReasoningDelta { item_id, delta }),
                    // A tool's input arrives whole in the assistant envelope. Its partial
                    // JSON is not the tool's output and must not become the item's text.
                    _ => None,
                };
                if let Some(ev) = payload {
                    m.publish_event(id, turn, ev);
                }
            }
            _ => {}
        }
    }
    fn assistant(&mut self, m: &HarnessManager, id: &str, turn: Option<&str>, v: &Value) {
        let parent = string(v, "parent_tool_use_id");
        let stream = self.streams.entry(parent.clone()).or_default();
        let msg = &v["message"];
        let native = string(msg, "id");
        if stream.ids.is_empty() || stream.native.is_some() && stream.native != native {
            *stream = Blocks {
                message: native.clone().unwrap_or_else(uid),
                ..Default::default()
            };
        }
        stream.native = native;
        let blocks = &msg["content"];
        let mut header = v.clone();
        if let Some(message) = header["message"].as_object_mut() {
            message.remove("content");
        }
        for (index, b) in array(blocks).enumerate() {
            let index = if blocks.as_array().is_some_and(|a| a.len() == 1) {
                stream.single_index(v["uuid"].as_str(), b)
            } else {
                index as u64
            };
            let mut i = block(stream.block_id(index, b), turn, parent.clone(), b);
            if empty_artifact(&i) {
                continue;
            }
            i.status = Some("completed".into());
            let mut metadata = header.clone();
            metadata["block"] = b.clone();
            i.metadata = metadata;
            m.publish_event(id, turn, Payload::ItemUpserted { item: i });
        }
        if blocks.as_array().is_some_and(|a| a.len() > 1) {
            stream.uncommitted.clear();
        }
    }
}
fn failure(result: &Value) -> String {
    let errors: Vec<_> = array(&result["errors"])
        .map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned))
        .collect();
    if !errors.is_empty() {
        return errors.join("\n");
    }
    string(result, "result")
        .filter(|text| !text.trim().is_empty())
        .or_else(|| string(result, "subtype"))
        .unwrap_or_else(|| "error".into())
}
fn block(id: String, turn: Option<&str>, parent: Option<String>, b: &Value) -> ChatItem {
    let kind = match b["type"].as_str() {
        Some("text") => ChatItemKind::Message,
        Some("thinking" | "redacted_thinking") => ChatItemKind::Reasoning,
        Some("tool_use") if matches!(b["name"].as_str(), Some("Agent" | "Task")) => {
            ChatItemKind::Subagent
        }
        Some("tool_use" | "server_tool_use") => ChatItemKind::ToolCall,
        _ => ChatItemKind::Artifact,
    };
    let mut i = item(id, turn, kind, b.clone());
    i.text = string(b, "text")
        .or_else(|| string(b, "thinking"))
        .unwrap_or_default();
    i.tool_name = string(b, "name");
    i.parent_tool_use_id = parent;
    i
}
/// A block type this code does not know, with nothing to show for it.
fn empty_artifact(i: &ChatItem) -> bool {
    i.kind == ChatItemKind::Artifact && i.text.trim().is_empty()
}
/// A tool result is either a string or content blocks, of which only text is shown.
fn tool_result_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.into());
    }
    let parts: Vec<&str> = array(content).filter_map(|b| b["text"].as_str()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}
/// One hunk that replaces `old` with `new`. Line numbers are unknown, so it starts at 1.
fn hunk(out: &mut String, old: &str, new: &str) {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let (removed, added) = (old.len().min(DIFF_LINES), new.len().min(DIFF_LINES));
    let start = |count: usize| usize::from(count > 0);
    out.push_str(&format!(
        "\n@@ -{},{removed} +{},{added} @@",
        start(removed),
        start(added)
    ));
    for (sign, lines) in [('-', &old[..removed]), ('+', &new[..added])] {
        for line in lines {
            out.push('\n');
            out.push(sign);
            out.push_str(line);
        }
    }
    let hidden = old.len() + new.len() - removed - added;
    if hidden > 0 {
        out.push_str(&format!("\n\\ {hidden} more lines not shown"));
    }
}
/// What an approval card shows in place of the raw tool input.
fn describe_tool(a: &mut ApprovalRequest, name: &str, input: &Value) {
    match name {
        "Bash" => {
            a.command = string(input, "command");
            a.description = string(input, "description");
        }
        "Edit" | "MultiEdit" | "Write" => {
            let Some(path) = string(input, "file_path") else {
                return;
            };
            let mut diff = if name == "Write" {
                format!("--- /dev/null\n+++ {path}")
            } else {
                format!("--- {path}\n+++ {path}")
            };
            let edit = |diff: &mut String, e: &Value| {
                hunk(
                    diff,
                    e["old_string"].as_str().unwrap_or_default(),
                    e["new_string"].as_str().unwrap_or_default(),
                )
            };
            if name == "Write" {
                hunk(&mut diff, "", input["content"].as_str().unwrap_or_default());
            } else if let Some(edits) = input["edits"].as_array() {
                edits.iter().for_each(|e| edit(&mut diff, e));
            } else {
                edit(&mut diff, input);
            }
            a.diff = Some(diff);
            a.description = Some(path);
        }
        _ => {}
    }
}
/// A question the CLI sent without options is asked as free text.
fn questions(input: &Value) -> Vec<UserInputQuestion> {
    array(&input["questions"])
        .filter_map(|q| {
            let question = string(q, "question")?;
            Some(UserInputQuestion {
                id: question.clone(),
                question,
                header: string(q, "header").unwrap_or_default(),
                options: serde_json::from_value(q["options"].clone()).unwrap_or_default(),
                is_secret: false,
                multi_select: q["multiSelect"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}
/// The rules the CLI offers for not asking again, kept to this session. An approval
/// must not write lasting rules into the user's settings files.
fn session_permissions(suggestions: &Value) -> Vec<Value> {
    array(suggestions)
        .filter(|s| s.is_object())
        .cloned()
        .map(|mut s| {
            s["destination"] = json!("session");
            s
        })
        .collect()
}
fn tool_request(m: &HarnessManager, p: &Arc<Pipe>, id: &str, turn: Option<&str>, v: &Value) {
    let key = v["request_id"].clone();
    let r = &v["request"];
    if r["subtype"] != "can_use_tool" {
        let msg = json!({"type":"control_response","response":{"subtype":"error","request_id":key,"error":"Unsupported control request"}});
        let p = p.clone();
        tokio::spawn(async move {
            let _ = p.send(msg).await;
        });
        return;
    }
    let name = r["tool_name"].as_str().unwrap_or("Tool");
    let is_question = name == "AskUserQuestion";
    if !is_question && m.summary(id).is_ok_and(|t| {
        matches!(t.settings, ProviderSettings::Claude(ref s)
            if s.permission_mode.as_deref() == Some("bypassPermissions"))
    }) {
        let msg = json!({"type":"control_response","response":{"subtype":"success","request_id":key,
            "response":{"behavior":"allow","updatedInput":r["input"]}}});
        let p = p.clone();
        tokio::spawn(async move {
            let _ = p.send(msg).await;
        });
        return;
    }
    let mut a = request(
        id,
        turn.map(str::to_owned),
        Provider::Claude,
        if is_question {
            ApprovalKind::UserInput
        } else {
            ApprovalKind::ToolUse
        },
        name,
    );
    a.tool_name = Some(name.into());
    a.item_id = string(r, "tool_use_id");
    let input = r["input"].clone();
    a.tool_input = Some(input.clone());
    let mut suggestions = vec![];
    if is_question {
        a.questions = questions(&input);
    } else {
        describe_tool(&mut a, name, &input);
        a.suppress_always_allow_rule = r["suppress_always_allow_rule"].as_bool().unwrap_or(false);
        // The CLI rules out a standing grant for this request, so none is offered.
        if !a.suppress_always_allow_rule {
            suggestions = session_permissions(&r["permission_suggestions"]);
        }
        // Only offered when the CLI named what it would stop asking about.
        if !suggestions.is_empty() {
            let option = ApprovalOption {
                id: "accept_session".into(),
                label: "accept session".into(),
                style: "secondary".into(),
            };
            a.options.insert(1.min(a.options.len()), option);
        }
    }
    m.approval(p, key.clone(), a, APPROVAL_TIMEOUT, move |decision| {
        let response = match decision {
            Some(d) if d.decision == "accept" || d.decision == "accept_session" => {
                let mut input = input;
                let mut allow = json!({"behavior":"allow"});
                if d.decision == "accept_session" && !suggestions.is_empty() {
                    allow["updatedPermissions"] = json!(suggestions);
                }
                if is_question && let Some(answers) = d.answers {
                    let answers: std::collections::BTreeMap<_, _> = answers.into_iter()
                        .map(|(q, values)| (q, values.join(", "))).collect();
                    input["answers"] = json!(answers);
                }
                allow["updatedInput"] = input;
                allow
            }
            Some(d) if d.decision == "cancel" =>
                json!({"behavior":"deny","message":"User cancelled","interrupt":true}),
            // Nobody refused. Stop the turn so the agent does not carry on as if they had.
            Some(d) if d.decision == TIMEOUT_DECISION =>
                json!({"behavior":"deny","message":"Approval request timed out with no answer from the user","interrupt":true}),
            other => {
                let feedback = other.and_then(|d| {
                    let from_answers = d.answers.as_ref().and_then(|map| {
                        map.get("feedback").and_then(|vals| {
                            vals.iter()
                                .map(|s| s.trim())
                                .find(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                    });
                    let from_input = d.updated_input.as_ref().and_then(|v| {
                        v.get("feedback")
                            .and_then(|f| f.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    });
                    from_answers.or(from_input).map(|s| s.chars().take(4096).collect::<String>())
                });
                let message = feedback.unwrap_or_else(|| "User declined".into());
                json!({"behavior":"deny","message":message,"interrupt":false})
            }
        };
        json!({"type":"control_response","response":{"subtype":"success","request_id":key,"response":response}})
    });
}

pub(super) fn validate_answers(
    questions: &[UserInputQuestion],
    resolution: &ApprovalResolution,
) -> Result<()> {
    let answers = resolution.answers.as_ref().ok_or("missing_answers")?;
    if questions.is_empty()
        || answers.len() != questions.len()
        || !answers
            .keys()
            .all(|key| questions.iter().any(|q| &q.id == key))
    {
        return Err("invalid_answers".into());
    }
    for q in questions {
        let values = answers.get(&q.id).ok_or("missing_answers")?;
        if values.is_empty()
            || (!q.multi_select && values.len() != 1)
            || values.iter().any(|v| {
                v.trim().is_empty()
                    || (!q.options.is_empty() && !q.options.iter().any(|o| o.label == *v))
            })
        {
            return Err("invalid_answers".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A stand-in CLI: a shell script that answers `--version` and then plays `body`.
    struct Cli(PathBuf);
    impl Cli {
        fn new(version: &str, body: &str) -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let dir = std::env::temp_dir().join(format!("nocap-claude-{}", uid()));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\n{body}"
            );
            fs::write(dir.join("claude"), script).unwrap();
            fs::set_permissions(dir.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }
        fn manager(&self) -> HarnessManager {
            HarnessManager::with_binaries(
                self.0.join("codex"),
                self.0.join("claude"),
                self.0.join("agy"),
            ).with_workspace_home(self.0.clone())
        }
        async fn create(&self, m: &HarnessManager, prompt: Option<&str>) -> Result<String> {
            let cwd = Some(self.0.display().to_string());
            m.create_thread(
                Provider::Claude,
                cwd,
                None,
                None,
                prompt.map(str::to_owned),
                "create",
            )
            .await
            .map(|thread| thread.thread_id)
        }
    }
    impl Drop for Cli {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    /// A shell line that writes one frame to stdout.
    fn emit(frame: Value) -> String {
        let frame = frame.to_string();
        assert!(!frame.contains('\''));
        format!("printf '%s\\n' '{frame}'\n")
    }
    fn initialized(response: Value) -> String {
        format!(
            "read -r _\n{}",
            emit(json!({"type":"control_response","response":
                {"subtype":"success","request_id":"c1","response":response}}))
        )
    }

    fn fixture_tokens(m: &HarnessManager) -> mpsc::UnboundedReceiver<String> {
        m.set_claude_api_hooks(
            Arc::new(|_, selector| Box::pin(async move {
                Ok(ClaudeApiLaunchEnv {
                    api_key_or_token: format!("fixture-{selector}"),
                    account_id: selector,
                    base_url: None,
                    tracked_by_proxy: true,
                })
            })),
            Arc::new(|_, _, _, _, _| {}),
            Arc::new(|_| {}),
        );
        let (tx, revoked) = mpsc::unbounded_channel();
        m.set_claude_token_revoke_hook(Arc::new(move |token| { let _ = tx.send(token); }));
        revoked
    }

    #[tokio::test]
    async fn failed_api_launch_revokes_its_token_before_returning() {
        let cli = Cli::new("fixture", "exit 1");
        let m = cli.manager();
        let mut revoked = fixture_tokens(&m);
        for step in ["initialize", "permission", "spawn"] {
            match step {
                "permission" => fs::write(cli.0.join("claude"), format!(
                    "#!/bin/sh\n{}read -r _\nexit 1\n", initialized(json!({}))
                )).unwrap(),
                "spawn" => fs::remove_file(cli.0.join("claude")).unwrap(),
                _ => {}
            }
            let settings = ClaudeSettings {
                permission_mode: Some("default".into()),
                api_credit_account_id: Some(step.into()),
                ..Default::default()
            };
            assert!(m.create_thread(
                Provider::Claude, Some(cli.0.display().to_string()), None,
                Some(ProviderSettings::Claude(settings)), None, step,
            ).await.is_err());
            assert_eq!(revoked.try_recv().unwrap(), format!("fixture-{step}"));
            assert!(revoked.try_recv().is_err());
        }
        m.shutdown().await;
    }

    #[tokio::test]
    async fn old_claude_exit_reaps_inherited_pipes_and_revokes_only_its_token() {
        // The background process inherits stdout. EOF requires the group to exit.
        let cli = Cli::new("fixture", &format!("{}sleep 60 &\nread -r _\n", initialized(json!({}))));
        let m = cli.manager();
        let mut revoked = fixture_tokens(&m);
        let mut settings = ClaudeSettings {
            api_credit_account_id: Some("old".into()),
            ..Default::default()
        };
        let cwd = cli.0.to_str().unwrap();
        let thread = m.create_thread(
            Provider::Claude, Some(cwd.into()), None, Some(ProviderSettings::Claude(settings.clone())),
            None, "create",
        ).await.unwrap();
        let id = &thread.thread_id;
        let old = m.pipe(id).unwrap();
        settings.api_credit_account_id = Some("new".into());
        m.inner.claude.launch(&m, id, Some(cwd), None, &settings).await.unwrap();
        old.send(json!({"fixture":"exit"})).await.unwrap();
        assert_eq!(timeout(Duration::from_secs(5), revoked.recv()).await.unwrap().as_deref(), Some("fixture-old"));
        assert!(m.pipe(id).unwrap().alive());
        m.shutdown().await;
        assert_eq!(revoked.try_recv().unwrap(), "fixture-new");
        assert!(revoked.try_recv().is_err());
    }

    #[tokio::test]
    async fn remote_api_thread_masks_routes_and_allows_declining_tools() {
        let body = [
            initialized(json!({})),
            "read -r _\n".into(),
            emit(json!({"type":"control_request","request_id":"ask","request":{
                "subtype":"can_use_tool","tool_name":"Read","input":{}}})),
            "cat >/dev/null\n".into(),
        ].concat();
        let cli = Cli::new("fixture", &body);
        let m = cli.manager();
        let _revoked = fixture_tokens(&m);
        let settings = ClaudeSettings { api_credit_account_id: Some("account".into()), ..Default::default() };
        let thread = m.create_thread(
            Provider::Claude, Some(cli.0.display().to_string()), None,
            Some(ProviderSettings::Claude(settings)), Some("hello".into()), "create",
        ).await.unwrap();
        let id = &thread.thread_id;
        m.set_remote_shared(id, true).unwrap();
        let device = m.with_remote_scope(true, true);
        let snapshot = until(&m, id, |s| !s.pending_approvals.is_empty()).await;
        let mut live = device.subscribe_thread(id).unwrap();
        m.record_claude_api_route(id, "account".into(), "user@example.invalid".into(), 1);
        let route = m.get_snapshot(id).unwrap().thread.api_credit_route.unwrap();
        assert_eq!(route.turn_id, snapshot.thread.active_turn_id.unwrap());
        assert_eq!(route.account_label, "user@example.invalid");
        let public = device.get_snapshot(id).unwrap().thread;
        assert_eq!(public.api_credit_route.as_ref().unwrap().account_label, "us•••");
        assert_eq!(device.list_threads(), [public]);
        let event = live.try_recv().unwrap();
        let Payload::ThreadUpdated { thread } = &event.payload else { panic!("expected route update") };
        assert_eq!(thread.api_credit_route.as_ref().unwrap().account_label, "us•••");
        let ReplayResult::Events(events) = device.replay_since(id, Some(&event.epoch), event.seq - 1)
            else { panic!("expected replay") };
        assert_eq!(events, [event]);

        let approval = &snapshot.pending_approvals[0];
        let resolve = |decision: &str| device.resolve_approval(&approval.approval_id, ApprovalResolution {
            decision: decision.into(), revision: Some(approval.revision), answers: None, updated_input: None,
        });
        assert_eq!(resolve("accept").unwrap_err(), "api_credit_mode_desktop_only");
        resolve("decline").unwrap();
        m.shutdown().await;
    }
    async fn until(
        m: &HarnessManager,
        id: &str,
        done: impl Fn(&ThreadSnapshot) -> bool,
    ) -> ThreadSnapshot {
        timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = m.get_snapshot(id).unwrap();
                if done(&snapshot) {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the thread never reached the expected state")
    }
    fn tool_approval(name: &str, input: Value) -> ApprovalRequest {
        let mut a = request("thread", None, Provider::Claude, ApprovalKind::ToolUse, name);
        describe_tool(&mut a, name, &input);
        a
    }

    #[test]
    fn unlabeled_rate_limit_events_preserve_the_known_weekly_window() {
        let week = parse_rate_limit(
            &json!({
                "rateLimitType": "seven_day", "resetsAt": 1_800_000_000, "status": "allowed_warning",
                "utilization": 0.9
            }),
            None,
        )
        .unwrap();
        assert_eq!(week.window_label.as_deref(), Some("seven_day"));
        assert_eq!(week.resets_at.as_deref(), Some("2027-01-15T08:00:00+00:00"));
        let unscoped = json!({"status": "allowed", "utilization": 0.0});
        assert!(parse_rate_limit(&unscoped, Some(&week)).is_none());
        assert!(parse_rate_limit(&unscoped, None).is_some());
        let session = parse_rate_limit(
            &json!({
                "rateLimitType": "five_hour", "resetsAt": "2026-12-07T15:00:00Z", "status": "allowed"
            }),
            Some(&week),
        )
        .unwrap();
        assert_eq!(session.window_label.as_deref(), Some("five_hour"));
        assert_eq!(session.resets_at.as_deref(), Some("2026-12-07T15:00:00Z"));
    }

    #[test]
    fn fallback_models_are_unique_and_named() {
        let models = fallback_models();
        let rows: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str(), m.is_default))
            .collect();
        assert_eq!(
            rows,
            [
                ("claude-fable-5-2", "Fable 5.2", false),
                ("claude-opus-5-5", "Opus 5.5", true),
                ("sonnet", "Sonnet", false),
                ("haiku", "Haiku", false),
            ]
        );
        assert!(models.iter().all(|m| m.supported_efforts == EFFORTS));
    }

    #[test]
    fn initialize_models_are_deduplicated_and_labelled() {
        let efforts = json!(["low", "high"]);
        let models = parse_models(&json!([
            {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)",
             "description":"Opus 5.5 · Best","supportedEffortLevels":efforts},
            {"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5",
             "description":"For complex work","supportedEffortLevels":efforts},
            {"value":"fable","resolvedModel":"claude-fable-5-2","displayName":"Fable 5.2"},
            {"value":"claude-fable-5-2","displayName":"claude-fable-5-2"},
            {"id":"claude-opus-5-5","displayName":"Opus 5.5 (full ID)"},
            {"value":"haiku","resolvedModel":"claude-haiku-5-5"},
            {"value":"--flag","displayName":"Not a model"},
            {"displayName":"No ID"},
        ]));
        let rows: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str(), m.is_default))
            .collect();
        assert_eq!(
            rows,
            [
                ("opus", "Opus 5.5", true),
                ("fable", "Fable 5.2", false),
                ("haiku", "haiku", false),
            ]
        );
        assert_eq!(models[0].description.as_deref(), Some("For complex work"));
        assert_eq!(models[0].supported_efforts, ["low", "high"]);
        assert!(models[1].supported_efforts.is_empty());

        // `default` stays when nothing else names the model it resolves to, in any order.
        let lone = parse_models(&json!([
            {"value":"sonnet","resolvedModel":"claude-sonnet-5-5","displayName":"Sonnet 5.5"},
            {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"},
        ]));
        assert_eq!((lone.len(), &*lone[1].id, lone[1].is_default), (2, "default", true));
        let late = parse_models(&json!([
            {"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5"},
            {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"},
        ]));
        assert_eq!(late.len(), 1);
        assert_eq!((&*late[0].display_name, late[0].is_default), ("Opus 5.5", true));
        assert!(parse_models(&Value::Null).is_empty());
    }

    #[test]
    fn manual_mode_needs_a_cli_known_to_list_it() {
        assert!(manual_supported(Some("2.1.336 (Claude Code)")));
        assert!(manual_supported(Some("2.2.0")));
        for old in [Some("2.1.335 (Claude Code)"), Some("fixture 1.0"), Some(""), None] {
            assert!(!manual_supported(old), "{old:?}");
        }
    }

    #[test]
    fn array_tool_result_is_joined_text() {
        let blocks = json!([
            {"type":"text","text":"a.txt"},
            {"type":"image","source":{"type":"base64","data":"AAAA"}},
            {"type":"text","text":"b.txt"},
        ]);
        assert_eq!(tool_result_text(&blocks).as_deref(), Some("a.txt\nb.txt"));
        assert_eq!(tool_result_text(&json!("plain")).as_deref(), Some("plain"));
        assert_eq!(tool_result_text(&json!([{"type":"image"}])), None);
        assert_eq!(tool_result_text(&Value::Null), None);
    }

    #[test]
    fn bash_and_edit_approvals_are_readable() {
        let bash = tool_approval(
            "Bash",
            json!({"command":"cargo test","description":"Run the tests"}),
        );
        assert_eq!(bash.command.as_deref(), Some("cargo test"));
        assert_eq!(bash.description.as_deref(), Some("Run the tests"));
        assert_eq!(bash.diff, None);

        let edit = tool_approval(
            "Edit",
            json!({"file_path":"/w/src/a.rs","old_string":"let a = 1;\n-- b\n","new_string":"let a = 2;"}),
        );
        assert_eq!(edit.description.as_deref(), Some("/w/src/a.rs"));
        assert_eq!(
            edit.diff.as_deref(),
            Some("--- /w/src/a.rs\n+++ /w/src/a.rs\n@@ -1,2 +1,1 @@\n-let a = 1;\n--- b\n+let a = 2;")
        );
        assert_eq!(edit.command, None);

        let multi = tool_approval(
            "MultiEdit",
            json!({"file_path":"a.rs","edits":[
                {"old_string":"x","new_string":"y"},{"old_string":"","new_string":"z"}]}),
        );
        assert_eq!(
            multi.diff.as_deref(),
            Some("--- a.rs\n+++ a.rs\n@@ -1,1 +1,1 @@\n-x\n+y\n@@ -0,0 +1,1 @@\n+z")
        );

        let write = tool_approval("Write", json!({"file_path":"new.txt","content":"one\ntwo\n"}));
        assert_eq!(write.description.as_deref(), Some("new.txt"));
        assert_eq!(
            write.diff.as_deref(),
            Some("--- /dev/null\n+++ new.txt\n@@ -0,0 +1,2 @@\n+one\n+two")
        );

        let long = "line\n".repeat(DIFF_LINES + 3);
        let capped = tool_approval("Write", json!({"file_path":"big.txt","content":long}));
        let diff = capped.diff.unwrap();
        assert_eq!(diff.lines().filter(|l| l.starts_with("+line")).count(), DIFF_LINES);
        assert!(diff.ends_with("\n\\ 3 more lines not shown"), "{diff}");

        let other = tool_approval("Read", json!({"file_path":"a.rs"}));
        assert_eq!((other.command, other.diff, other.description), (None, None, None));
    }

    #[test]
    fn question_without_options_is_free_text() {
        let asked = questions(&json!({"questions":[
            {"header":"Pick","question":"Which?","multiSelect":true,
             "options":[{"label":"A","description":"First"},{"label":"B"}]},
            {"header":"Name","question":"What name?"},
            {"header":"Broken","question":"Malformed?","options":[{"description":"no label"}]},
            {"header":"No question text"},
        ]}));
        let rows: Vec<_> = asked
            .iter()
            .map(|q| (q.question.as_str(), q.options.len(), q.multi_select))
            .collect();
        assert_eq!(
            rows,
            [("Which?", 2, true), ("What name?", 0, false), ("Malformed?", 0, false)]
        );
        let answer = |name: &str| ApprovalResolution {
            decision: "accept".into(),
            answers: Some(
                [
                    ("Which?".to_owned(), vec!["A".to_owned()]),
                    ("What name?".to_owned(), vec![name.to_owned()]),
                    ("Malformed?".to_owned(), vec!["anything".to_owned()]),
                ]
                .into(),
            ),
            updated_input: None,
            revision: None,
        };
        assert_eq!(validate_answers(&asked, &answer("nocap")), Ok(()));
        assert!(validate_answers(&asked, &answer(" ")).is_err());
    }

    #[test]
    fn session_permissions_never_outlive_the_session() {
        let kept = session_permissions(&json!([
            {"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls:*"}],
             "behavior":"allow","destination":"localSettings"},
            {"type":"setMode","mode":"acceptEdits","destination":"session"},
            "not a rule",
        ]));
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|rule| rule["destination"] == "session"));
        assert_eq!(kept[0]["rules"][0]["ruleContent"], "ls:*");
        assert!(session_permissions(&Value::Null).is_empty());
    }

    #[test]
    fn side_answers_are_read_and_an_unknown_request_is_told_apart() {
        let plain = side_answer(&json!({"response":"Because.","synthetic":false,"refusal_fallback":null}));
        let expected = SideQuestionResponse {
            response: "Because.".into(),
            synthetic: false,
            fallback_notice: None,
        };
        assert_eq!(plain, Ok(expected));
        let made_up = side_answer(&json!({"response":"n/a","synthetic":true})).unwrap();
        assert!(made_up.synthetic && made_up.fallback_notice.is_none());
        for (fallback, notice) in [
            (json!("Answered by Sonnet"), "Answered by Sonnet"),
            (json!(true), "Answered by a fallback model after a refusal."),
            (json!({"message":"Fell back"}), "Fell back"),
            (json!({"model":"sonnet"}), r#"{"model":"sonnet"}"#),
        ] {
            let answer = side_answer(&json!({"response":"ok","refusal_fallback":fallback})).unwrap();
            assert_eq!(answer.fallback_notice.as_deref(), Some(notice));
        }
        for quiet in [json!(false), json!(""), json!(null)] {
            let answer = side_answer(&json!({"response":"ok","refusal_fallback":quiet})).unwrap();
            assert_eq!(answer.fallback_notice, None);
        }
        for empty in [json!({}), json!({"response":"  "}), json!({"response":7})] {
            assert_eq!(side_answer(&empty), Err("side_question_failed".into()));
        }

        for refusal in [
            "Unsupported control request subtype: side_question",
            "side_question is not supported in this context",
            "Unknown request",
        ] {
            assert!(unsupported(refusal), "{refusal}");
        }
        for failure in ["rpc_timeout", "transport_closed", "control_error", "model overloaded"] {
            assert!(!unsupported(failure), "{failure}");
        }
    }

    #[test]
    fn launch_error_explains_and_redacts() {
        assert_eq!(launch_error("transport_closed".into(), None), "transport_closed");
        assert_eq!(
            launch_error(
                "transport_closed".into(),
                Some("No conversation found with session ID: 0b1c".into())
            ),
            "session_unavailable"
        );
        let error = launch_error(
            "transport_closed".into(),
            Some(
                "Error: not logged in\n  account someone@example.com\n  key sk-ant-abc123 \
                 token 0123456789abcdef0123456789abcdef"
                    .into(),
            ),
        );
        assert_eq!(
            error,
            "transport_closed"
        );
        let long = launch_error("rpc_timeout".into(), Some("가".repeat(5000)));
        assert_eq!(long, "rpc_timeout");
    }

    #[tokio::test]
    async fn turn_has_no_empty_artifacts_and_readable_tools() {
        let stream = |event: Value| {
            emit(json!({"type":"stream_event","event":event,"parent_tool_use_id":null}))
        };
        let input = json!({"command":"ls -la","description":"List files"});
        let tool = json!({"type":"tool_use","id":"tool-1","name":"Bash","input":input});
        let body = [
            initialized(json!({
                "current_permission_mode":"auto",
                "commands":[{"name":"help","description":"Get help"}],
                "models":[
                    {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)"},
                    {"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5",
                     "supportedEffortLevels":["low","max"]},
                    {"value":"haiku","resolvedModel":"claude-haiku-5-5","displayName":"Haiku 5.5"},
                ],
            })),
            "read -r _\n".into(),
            emit(json!({"type":"system","subtype":"init","session_id":"native-1",
                "model":"claude-opus-5-5","slash_commands":["help","fixture-init"]})),
            stream(json!({"type":"message_start","message":{"id":"m1"}})),
            stream(json!({"type":"content_block_start","index":0,
                "content_block":{"type":"text","text":""}})),
            stream(json!({"type":"content_block_delta","index":0,
                "delta":{"type":"text_delta","text":"안녕"}})),
            stream(json!({"type":"content_block_start","index":1,
                "content_block":{"type":"tool_use","id":"tool-1","name":"Bash","input":{}}})),
            stream(json!({"type":"content_block_delta","index":1,
                "delta":{"type":"input_json_delta","partial_json":"{\"command\":\"ls -la\"}"}})),
            stream(json!({"type":"content_block_start","index":2,
                "content_block":{"type":"block_added_later","data":{}}})),
            emit(json!({"type":"assistant","message":{"id":"m1","content":[
                {"type":"text","text":"안녕하세요"},tool,{"type":"block_added_later","data":{}}]}})),
            emit(json!({"type":"control_request","request_id":"p1","request":{
                "subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"tool-1","input":input,
                "permission_suggestions":[{"type":"addRules","behavior":"allow",
                    "rules":[{"toolName":"Bash","ruleContent":"ls:*"}],"destination":"localSettings"}]}})),
            "read -r reply\nprintf '%s\\n' \"$reply\" > \"$0.reply\"\n".into(),
            emit(json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tool-1","content":[
                    {"type":"text","text":"a.txt"},{"type":"text","text":"b.txt"}]}]}})),
            emit(json!({"type":"result","subtype":"success","is_error":false,"result":"done",
                "usage":{"input_tokens":3,"output_tokens":2},"total_cost_usd":0.02})),
            "cat > /dev/null\n".into(),
        ]
        .concat();
        let cli = Cli::new("2.1.336 (Claude Code)", &body);
        let m = cli.manager();
        // Before any CLI has answered `initialize`, the list is the static one.
        assert_eq!(m.probe_capabilities().await[1].models, fallback_models());
        let id = cli.create(&m, Some("hi")).await.unwrap();

        let waiting = until(&m, &id, |s| !s.pending_approvals.is_empty()).await;
        let approval = &waiting.pending_approvals[0];
        assert_eq!(approval.command.as_deref(), Some("ls -la"));
        assert_eq!(approval.description.as_deref(), Some("List files"));
        let options: Vec<_> = approval.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(options, ["accept", "accept_session", "decline", "cancel"]);
        // The running tool card has no output yet. Its input JSON is not output.
        let running = waiting.items.iter().find(|i| i.id == "tool-1").unwrap();
        assert_eq!(running.text, "");
        assert_eq!(running.metadata["block"]["input"], input);
        m.resolve_approval(
            &approval.approval_id,
            ApprovalResolution {
                decision: "accept_session".into(),
                answers: None,
                updated_input: None,
                revision: Some(approval.revision),
            },
        )
        .unwrap();

        let done = until(&m, &id, |s| s.token_usage.is_some()).await;
        assert_eq!(done.thread.status, ThreadRunStatus::Idle);
        assert_eq!(done.token_usage.unwrap().total_cost_usd, Some(0.02));
        assert_eq!(done.thread.native_resume_id.as_deref(), Some("native-1"));
        assert_eq!(done.thread.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            done.thread.settings,
            ProviderSettings::Claude(ClaudeSettings {
                permission_mode: Some("auto".into()),
                ..Default::default()
            })
        );
        let kinds: Vec<_> = done.items.iter().map(|i| (i.kind, i.text.as_str())).collect();
        assert_eq!(
            kinds,
            [
                (ChatItemKind::Message, "hi"),
                (ChatItemKind::Message, "안녕하세요"),
                (ChatItemKind::ToolCall, "a.txt\nb.txt"),
            ]
        );
        assert_eq!(done.items[2].status.as_deref(), Some("completed"));

        let reply: Value =
            serde_json::from_str(&fs::read_to_string(cli.0.join("claude.reply")).unwrap()).unwrap();
        assert_eq!(
            reply["response"]["response"],
            json!({"behavior":"allow","updatedInput":input,"updatedPermissions":[
                {"type":"addRules","behavior":"allow",
                 "rules":[{"toolName":"Bash","ruleContent":"ls:*"}],"destination":"session"}]})
        );

        let cap = &m.probe_capabilities().await[1];
        let models: Vec<_> = cap
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str(), m.is_default))
            .collect();
        assert_eq!(models, [("opus", "Opus 5.5", true), ("haiku", "Haiku 5.5", false)]);
        assert!(["btw", "help", "fixture-init"].iter().all(|cmd| cap.slash_commands.iter().any(|c| c == cmd)));
        assert_eq!(cap.permission_modes[..2], ["default", "manual"]);
        m.shutdown().await;
    }

    #[tokio::test]
    async fn initialize_fills_commands_and_keeps_an_explicit_mode() {
        let body = [
            initialized(json!({"current_permission_mode":"auto","commands":[{"name":"help"},"fixture-command"]})),
            "cat > /dev/null\n".into(),
        ]
        .concat();
        let cli = Cli::new("fixture 1.0", &body);
        let m = cli.manager();
        let settings = ProviderSettings::Claude(ClaudeSettings {
            permission_mode: Some("plan".into()),
            ..Default::default()
        });
        let cwd = Some(cli.0.display().to_string());
        let thread = m
            .create_thread(Provider::Claude, cwd, None, Some(settings.clone()), None, "create")
            .await
            .unwrap();
        assert_eq!(thread.settings, settings);
        let cap = &m.probe_capabilities().await[1];
        assert!(["btw", "help", "fixture-command"].iter().all(|cmd| cap.slash_commands.iter().any(|c| c == cmd)));
        assert_eq!(cap.models, fallback_models());
        assert!(!cap.permission_modes.iter().any(|mode| mode == "manual"));
        m.shutdown().await;
    }

    #[tokio::test]
    async fn initialize_records_a_downgrade_from_auto() {
        for mode in ["default", "manual"] {
            let cli = Cli::new("fixture 1.0", &(initialized(json!({"current_permission_mode":mode}))
                + "cat > /dev/null\n"));
            let m = cli.manager();
            let settings = ClaudeSettings { permission_mode: Some("auto".into()), ..Default::default() };
            let thread = m.create_thread(Provider::Claude, Some(cli.0.display().to_string()), None,
                Some(ProviderSettings::Claude(settings)), None, "create").await.unwrap();
            assert!(matches!(&thread.settings, ProviderSettings::Claude(s)
                if s.permission_mode.as_deref() == Some(mode)));
            m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn unattended_desktop_tool_is_allowed_and_user_question_still_waits() {
        let input = json!({"path":"fixture.txt"});
        for mode in ["bypassPermissions"] {
            let body = [
                initialized(json!({"current_permission_mode":mode})),
                "read -r _\n".into(),
                emit(json!({"type":"control_request","request_id":"mcp","request":{
                    "subtype":"can_use_tool","tool_name":"mcp__desktop__read","input":input}})),
                "IFS= read -r reply\nprintf '%s\\n' \"$reply\" > \"$0.reply\"\n".into(),
                emit(json!({"type":"control_request","request_id":"question","request":{
                    "subtype":"can_use_tool","tool_name":"AskUserQuestion",
                    "input":{"questions":[{"question":"Which file?"}]}}})),
                "cat > /dev/null\n".into(),
            ].concat();
            let cli = Cli::new("fixture 1.0", &body);
            let m = cli.manager();
            let settings = ClaudeSettings { permission_mode: Some(mode.into()), ..Default::default() };
            let thread = m.create_thread(Provider::Claude, Some(cli.0.display().to_string()), None,
                Some(ProviderSettings::Claude(settings)), Some("read".into()), "create").await.unwrap();
            let waiting = until(&m, &thread.thread_id, |s| !s.pending_approvals.is_empty()).await;
            assert_eq!(waiting.pending_approvals.len(), 1);
            assert_eq!(waiting.pending_approvals[0].tool_name.as_deref(), Some("AskUserQuestion"));
            let reply: Value = serde_json::from_str(
                &fs::read_to_string(cli.0.join("claude.reply")).unwrap()).unwrap();
            assert_eq!(reply, json!({"type":"control_response","response":{"subtype":"success",
                "request_id":"mcp","response":{"behavior":"allow","updatedInput":input}}}));
            m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn failed_launch_says_why() {
        for (stderr, expected) in [
            ("No conversation found with session ID: 0b1c", "session_unavailable"),
            ("Error: not logged in", "transport_closed"),
        ] {
            let cli = Cli::new("fixture 1.0", &format!("read -r _\necho '{stderr}' >&2\nexit 1\n"));
            let m = cli.manager();
            assert_eq!(cli.create(&m, None).await.unwrap_err(), expected);
            assert!(m.list_threads().is_empty());
            m.shutdown().await;
        }
    }
}
