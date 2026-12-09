use super::*;

/// How long a launch waits to learn whether the CLI came up. A healthy start ends
/// the wait with its `init` frame, a failed one by exiting.
const STARTUP_GRACE: Duration = Duration::from_secs(2);

pub(super) const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub(super) const MODES: [&str; 4] = ["default", "plan", "accept-edits", "auto"];

/// Model IDs such as `gemini-4-neon-high` already fix their effort. Offering or
/// passing a second one would let "Neon (High)" run with "low".
fn encodes_effort(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    split_effort(&model).is_some()
}

fn split_effort(model: &str) -> Option<(&str, &str)> {
    let (base, effort) = model.rsplit_once('-')?;
    matches!(effort, "minimal" | "low" | "medium" | "high" | "xhigh" | "max")
        .then_some((base, effort))
}

/// A conversation the Antigravity desktop app owns and `agy --conversation` cannot open.
fn desktop_only_under(home: &Path, resume_id: &str) -> bool {
    // The ID becomes a file name, so it must not be able to leave the directory.
    if !valid_resume_id(resume_id) {
        return false;
    }
    let db = |root: &str| {
        home.join(root)
            .join("conversations")
            .join(format!("{resume_id}.db"))
    };
    !db(".gemini/antigravity-cli").is_file() && db(".gemini/antigravity").is_file()
}

/// Everything after the stream-json pair. One `--flag=value` token each: a value can
/// never be parsed as a flag of its own.
fn setting_args(s: &AntigravitySettings, resume: Option<&str>) -> Vec<String> {
    let mut args = vec![];
    if let Some(model) = &s.model {
        args.push(format!("--model={model}"));
    }
    let fixed = s.model.as_deref().is_some_and(encodes_effort);
    if let Some(effort) = s.effort.as_deref().filter(|_| !fixed) {
        args.push(format!("--effort={effort}"));
    }
    if let Some(mode) = s
        .mode
        .as_deref()
        .filter(|m| !m.is_empty() && *m != "default")
    {
        args.push(format!("--mode={mode}"));
        if mode == "auto" {
            args.push("--dangerously-skip-permissions".into());
        }
    }
    if let Some(resume) = resume {
        args.push(format!("--conversation={resume}"));
    }
    args
}

/// Whether what the CLI printed before exiting says it has no usable credentials.
/// agy 1.5 prints `Auth: unauthenticated (...; run agy login)`.
fn login_required(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    [
        "not logged in",
        "log in",
        "logged out",
        "sign in",
        "signed out",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| matches!(word, "login" | "unauthenticated" | "unauthorized"))
}

/// A stable code for the one startup failure the user can fix, so clients can
/// localize it without exposing CLI diagnostics.
fn startup_error(stderr: Option<String>) -> String {
    match stderr {
        Some(tail) if login_required(&tail) => "agy_login_required".into(),
        _ => "transport_closed".into(),
    }
}

fn parse_agy_models(output: &str) -> Vec<ModelOption> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.rsplit('\r').next()?.trim();
            // The spinner can leave CSI cursor/erase sequences in front of the first ID.
            let mut row = line;
            while let Some(csi) = row.strip_prefix("\x1b[") {
                let end = csi.find(|c: char| ('@'..='~').contains(&c))?;
                row = csi[end + 1..].trim_start();
            }
            let (id, name) = row.split_once(char::is_whitespace).unwrap_or((row, ""));
            let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
            if !id.bytes().next().is_some_and(alnum)
                || !id.bytes().all(|b| alnum(b) || b"._-".contains(&b))
            {
                return None;
            }
            let name = name.trim();
            Some(ModelOption {
                id: id.into(),
                display_name: if name.is_empty() { id } else { name }.into(),
                description: None,
                default_effort: None,
                supported_efforts: if encodes_effort(id) {
                    vec![]
                } else {
                    EFFORTS.map(String::from).into()
                },
                service_tiers: vec![],
                is_default: false,
            })
        })
        .collect()
}

pub(super) struct AntigravityManager {
    bin: PathBuf,
    models: RwLock<Vec<ModelOption>>,
    acp: Mutex<HashMap<String, AcpSession>>,
}
impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            acp: Mutex::default(),
            models: RwLock::new(parse_agy_models(
                "gemini-4-neon-high    Gemini 4 Neon (High)\ngemini-4-neon-xhigh    Gemini 4 Neon (XHigh)\ngemini-4-carbon-high    Gemini 4 Carbon (High)\ngemini-4-hydrogen-high    Gemini 4 Hydrogen (High)",
            )),
        }
    }
    pub(super) async fn probe(&self, home: Option<PathBuf>) -> ProviderCapabilities {
        let (names, entries) = command_catalog(Provider::Antigravity, home, Vec::new()).await;
        if let Some(bin) = cli_binary(&self.bin) {
            let mut cmd = cli_command(&bin);
            cmd.arg("models")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Ok(Ok(out)) = timeout(Duration::from_secs(5), cmd.output()).await
                && out.status.success()
            {
                let models = parse_agy_models(&String::from_utf8_lossy(&out.stdout));
                if !models.is_empty() {
                    *self.models.write().unwrap() = models;
                }
            }
            let mut cap = capability(Provider::Antigravity, HarnessSurface::AgyStreamJson);
            cap.slash_command_entries = entries;
            cap.slash_commands = names;
            cap.models = self.models.read().unwrap().clone();
            cap.permission_modes = MODES.map(String::from).into();
            cap.supports_live_settings = false;
            return cap;
        }
        let mut c = unavailable(
            capability(Provider::Antigravity, HarnessSurface::NativeFocusOnly),
            "cli_missing".into(),
        );
        c.slash_command_entries = entries;
        c.slash_commands = names;
        c.install_hint =
            Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.".into());
        c
    }
    fn command(
        &self,
        m: &HarnessManager,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<Command> {
        let mut cmd = cli_command(&cli_binary(&self.bin).ok_or("cli_missing")?);
        cmd.env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("GOOGLE_GENAI_USE_VERTEXAI");
        if resume.is_some_and(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        let settings = ProviderSettings::Antigravity(s.clone());
        validate_settings(&settings)?;
        m.authorize_settings(None, &settings)?;
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        Ok(cmd)
    }
    pub(super) fn uses_acp(home: Option<&Path>, resume: Option<&str>) -> bool {
        home.is_some_and(|h| match resume {
            Some(sid) => desktop_only_under(h, sid),
            None => h.join(".gemini/antigravity").is_dir(),
        })
    }

    pub(super) async fn launch(
        &self,
        m: &HarnessManager,
        id: &str,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<()> {
        let mut cmd = self.command(m, cwd, resume, s)?;
        let home = m.inner.workspace_home.as_deref();
        if Self::uses_acp(home, resume) {
            cmd.args(["acp", "--stdio", "--app-data-dir", "antigravity"]);
            let tid = id.to_owned();
            let mut stream = AcpStream::default();
            let pipe = Pipe::spawn(cmd, m, PipeOwner::Antigravity(id), move |m, p, v| {
                acp_frame(m, p, &tid, v, &mut stream)
            })?;
            let cwd = cwd.or_else(|| home.and_then(Path::to_str)).unwrap_or("/");
            if let Err(error) = self.start_or_resume_acp(m, &pipe, id, resume, cwd, s).await {
                pipe.close().await;
                return Err(if error == "transport_closed" {
                    startup_error(pipe.stderr_tail())
                } else {
                    error
                });
            }
            return Ok(());
        }
        self.launch_stream(m, id, cmd, resume, s).await
    }

    async fn launch_stream(
        &self,
        m: &HarnessManager,
        id: &str,
        mut cmd: Command,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<()> {
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        cmd.args(setting_args(s, resume));
        let tid = id.to_owned();
        let (ready, started) = oneshot::channel();
        let mut ready = Some(ready);
        let pipe = Pipe::spawn(cmd, m, PipeOwner::Antigravity(id), move |m, p, v| {
            frame(m, p, &tid, &v);
            if v["event"] == "init"
                && let Some(ready) = ready.take()
            {
                let _ = ready.send(());
            }
        })?;
        // agy has no handshake. A process that exits at once (not logged in, unknown
        // flag) would otherwise look like a healthy thread until its first turn.
        let mut stopped = pipe.stop.subscribe();
        let came_up = timeout(STARTUP_GRACE, async {
            tokio::select! {
                biased;
                _ = stopped.wait_for(|stop| *stop) => false,
                init = started => init.is_ok(),
            }
        })
        .await;
        if came_up == Ok(false) {
            pipe.close().await;
            return Err(startup_error(pipe.stderr_tail()));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct StreamTurn {
    salt: u64,
    /// Inputs written before init, awaiting the previous sub-run's result.
    queued: VecDeque<String>,
}

/// At most one prompt is outstanding on a dedicated ACP pipe. Its response can arrive
/// minutes after the write, while handshake and settings RPCs have ordinary deadlines.
struct AcpSession {
    sid: String,
    supports_images: bool,
    prompt: Option<(u64, String)>,
    queued_steer: Option<String>,
    options: Value,
}

async fn acp_rpc(p: &Pipe, method: &str, params: Value) -> Result<Value> {
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    p.rpc(
        id.to_string(),
        json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
    )
    .await
}

fn acp_error(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or_default();
    let mentions_auth = message
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "auth" | "oauth" | "authentication" | "authenticate" | "authorization"
            )
        });
    if error["code"] == -32000 || login_required(message) || mentions_auth {
        "agy_login_required".into()
    } else if message.is_empty() {
        error["code"]
            .as_i64()
            .map_or_else(|| "agy_acp_error".into(), |n| format!("agy_acp_error_{n}"))
    } else {
        clip(message, 240)
    }
}

fn offers(options: &Value, key: &str, value: &str) -> bool {
    array(options)
        .filter(|o| o["id"] == key)
        .flat_map(|o| array(&o["options"]))
        .any(|o| o["value"] == value)
}

fn acp_values<'a>(
    settings: &'a AntigravitySettings, options: &Value,
) -> [(&'static str, Option<&'a str>); 3] {
    let mut model = settings.model.as_deref();
    let mut effort = settings.effort.as_deref();
    if let Some((base, suffix)) = model.and_then(split_effort)
        .filter(|(base, _)| offers(options, "model", base))
    {
        model = Some(base);
        effort = Some(suffix);
    }
    [("model", model), ("thought_level", effort),
     ("mode", settings.mode.as_deref().filter(|v| !v.is_empty()))]
}

fn config_values<'a>(
    settings: &'a AntigravitySettings, options: &Value,
) -> Vec<(&'static str, &'a str)> {
    acp_values(settings, options).into_iter().filter_map(|(key, value)| {
        let value = value?;
        (key == "mode" || offers(options, key, value)).then_some((key, value))
    }).collect()
}

impl AntigravityManager {
    async fn start_or_resume_acp(
        &self,
        m: &HarnessManager,
        p: &Pipe,
        id: &str,
        resume: Option<&str>,
        cwd: &str,
        settings: &AntigravitySettings,
    ) -> Result<()> {
        let initialized = acp_rpc(
            p,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"nocap","version":env!("CARGO_PKG_VERSION")}}),
        )
        .await?;
        let mut params = json!({"cwd":cwd,"mcpServers":[]});
        let method = if let Some(sid) = resume {
            params["sessionId"] = json!(sid);
            "session/resume"
        } else {
            "session/new"
        };
        let reply = acp_rpc(p, method, params).await?;
        if resume.is_some_and(|expected| reply["sessionId"] != expected) {
            return Err("agy_session_mismatch".into());
        }
        let sid = reply["sessionId"].as_str().filter(|s| valid_resume_id(s))
            .ok_or("agy_acp_invalid_response")?;
        {
            let mut sessions = lock(&self.acp);
            if !p.alive() {
                return Err("transport_closed".into());
            }
            sessions.insert(
                p.generation.clone(),
                AcpSession {
                    sid: sid.into(),
                    supports_images: initialized["agentCapabilities"]["promptCapabilities"]["image"] == true,
                    prompt: None,
                    queued_steer: None,
                    options: reply["configOptions"].clone(),
                },
            );
        }
        if !m.bind(id, p, Some(sid.into())) {
            lock(&self.acp).remove(&p.generation);
            return Err("thread_not_found".into());
        }
        let mut model = string(&reply["models"], "currentModelId");
        for (config, value) in config_values(settings, &reply["configOptions"]) {
            match self.set_acp_option(p, sid, config, value).await {
                Ok(res) if config == "model" => {
                    model = array(&res["configOptions"])
                        .find(|option| option["id"] == "model")
                        .and_then(|option| string(option, "currentValue"))
                        .or_else(|| Some(value.to_owned()));
                }
                // A later device can reuse this pipe based on its recorded permission mode.
                Err(e) if config == "mode" => {
                    lock(&self.acp).remove(&p.generation);
                    return Err(e);
                }
                _ => {}
            }
        }
        if let Some(model) = model {
            m.modify_summary(id, |t| t.model = Some(model));
        }
        if !p.alive() {
            lock(&self.acp).remove(&p.generation);
            return Err("transport_closed".into());
        }
        Ok(())
    }

    pub(super) fn disconnected(&self, p: &Pipe) {
        lock(&self.acp).remove(&p.generation);
    }

    pub(super) fn is_acp(&self, p: &Pipe) -> bool {
        lock(&self.acp).contains_key(&p.generation)
    }

    pub(super) fn acp_supports_images(&self, p: &Pipe) -> bool {
        lock(&self.acp).get(&p.generation).is_some_and(|s| s.supports_images)
    }

    async fn set_acp_option(&self, p: &Pipe, sid: &str, key: &str, value: &str) -> Result<Value> {
        let res = acp_rpc(p, "session/set_config_option",
            json!({"sessionId":sid,"configId":key,"value":value})).await?;
        if res["configOptions"].is_array()
            && let Some(s) = lock(&self.acp).get_mut(&p.generation)
        {
            s.options = res["configOptions"].clone();
        }
        Ok(res)
    }

    pub(super) async fn apply_acp_settings(
        &self, p: &Pipe, old: &AntigravitySettings, new: &AntigravitySettings,
    ) -> Result<()> {
        let (sid, options) = lock(&self.acp).get(&p.generation)
            .map(|s| (s.sid.clone(), s.options.clone())).ok_or("not_acp")?;
        let before = acp_values(old, &options);
        for ((key, value), (_, previous)) in acp_values(new, &options).into_iter().zip(before) {
            if value == previous && !(key == "thought_level" && value.is_some() && old.model != new.model) {
                continue;
            }
            let value = value.or_else(|| {
                if key == "mode" {
                    Some("default")
                } else {
                    array(&options).find(|o| o["id"] == key)?.get("currentValue")?.as_str()
                }
            }).ok_or("agy_acp_default_unknown")?;
            self.set_acp_option(p, &sid, key, value).await?;
        }
        Ok(())
    }

    pub(super) async fn send_acp_turn_blocks(
        &self, p: &Pipe, turn: &str, blocks: Vec<Value>,
    ) -> Result<()> {
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation).ok_or("transport_closed")?;
            if s.prompt.is_some() {
                return Err("turn_active".into());
            }
            s.prompt_blocks(p, turn, blocks)?
        };
        p.written(ack).await
    }

    pub(super) async fn steer_acp_turn(
        &self, m: &HarnessManager, id: &str, p: &Pipe, turn: &str, input: &str,
    ) -> Result<()> {
        // Register the replacement and enqueue the writes under the same lock the
        // reader uses. A prompt can end in response to either a denial or a cancel.
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation).ok_or("transport_closed")?;
            if !s.prompt.as_ref().is_some_and(|(_, active)| active == turn) {
                return Err("turn_mismatch".into());
            }
            let denials = m.withdraw_steer_approvals(id, turn)?;
            m.publish_event(id, Some(turn), HarnessManager::steer_item(turn, input));
            match &mut s.queued_steer {
                Some(queued) => {
                    queued.push_str("\n\n");
                    queued.push_str(input);
                }
                None => s.queued_steer = Some(input.into()),
            }
            denials.into_iter().try_for_each(|denial| p.enqueue(denial).map(drop))
                .and_then(|_| p.enqueue(s.cancel()))
        };
        let sent = match ack {
            Ok(rx) => p.written(rx).await,
            Err(e) => Err(e),
        };
        if sent.is_err() {
            p.close().await;
        }
        sent
    }

    pub(super) async fn cancel_acp(&self, p: &Pipe) -> Option<Result<()>> {
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation)?;
            s.queued_steer = None;
            p.enqueue(s.cancel())
        };
        Some(match ack {
            Ok(rx) => p.written(rx).await,
            Err(e) => Err(e),
        })
    }

    pub(super) async fn steer_stream_turn(
        &self, m: &HarnessManager, id: &str, p: &Pipe, turn: &str, input: &str,
        cwd: Option<&str>, settings: &AntigravitySettings,
    ) -> Result<()> {
        let mut accepted = false;
        let mut resume = None;
        let mut prompt = input.to_owned();
        m.publish(id, Some(turn), |r| {
            let thread = &r.state.snapshot.thread;
            if r.generation != p.generation || thread.active_turn_id.as_deref() != Some(turn) {
                return None;
            }
            accepted = true;
            resume = thread.native_resume_id.clone();
            if resume.is_some() {
                // Detach before closing: old frames and EOF no longer own this turn.
                r.generation.clear();
                r.agy_stream.salt += 1;
                if !r.agy_stream.queued.is_empty() {
                    r.agy_stream.queued.push_back(prompt.clone());
                    prompt = r.agy_stream.queued.drain(..).collect::<Vec<_>>().join("\n\n");
                }
            } else {
                r.agy_stream.queued.push_back(prompt.clone());
            }
            Some(HarnessManager::steer_item(turn, input))
        });
        if !accepted {
            return Err("turn_mismatch".into());
        }
        let msg = json!({"event":"user","message":{"content":prompt}});
        let sent = async {
            if let Some(native) = resume.as_deref() {
                p.close().await;
                let cmd = self.command(m, cwd, Some(native), settings)?;
                self.launch_stream(m, id, cmd, Some(native), settings).await?;
                m.pipe(id)?.send(msg).await
            } else {
                p.send(msg).await
            }
        }.await;
        if let Err(e) = &sent {
            finish_failed(m, id, turn, e);
        }
        sent
    }
}

fn finish_failed(m: &HarnessManager, id: &str, turn: &str, error: &str) {
    m.publish(id, Some(turn), |r| {
        (r.state.snapshot.thread.active_turn_id.as_deref() == Some(turn)).then(|| Payload::TurnCompleted {
            turn_id: turn.into(), status: "failed".into(), error: Some(error.into()),
        })
    });
}

impl AcpSession {
    fn prompt(&mut self, p: &Pipe, turn: &str, text: &str) -> Result<oneshot::Receiver<Result<()>>> {
        self.prompt_blocks(p, turn, vec![json!({"type":"text","text":text})])
    }

    fn prompt_blocks(
        &mut self, p: &Pipe, turn: &str, blocks: Vec<Value>,
    ) -> Result<oneshot::Receiver<Result<()>>> {
        if !self.supports_images && blocks.iter().any(|block| block["type"] == "image") {
            return Err("attachments_unsupported".into());
        }
        let id = p.next.fetch_add(1, Ordering::Relaxed);
        let ack = p.enqueue(json!({"jsonrpc":"2.0","id":id,"method":"session/prompt",
            "params":{"sessionId":self.sid,"prompt":blocks}}))?;
        self.prompt = Some((id, turn.into()));
        Ok(ack)
    }

    fn cancel(&self) -> Value {
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":self.sid}})
    }
}

/// Updates for one prompt, owned exclusively by the stdout reader. Tool updates are
/// partial: a status-only completion must retain the original command or edit.
#[derive(Default)]
struct AcpStream {
    segment: usize,
    message: Option<ChatItem>,
    thought: Option<ChatItem>,
    tools: HashMap<String, Value>,
    context_window: Option<u64>,
}

impl AcpStream {
    fn close_segment(&mut self, out: &mut Vec<Payload>) {
        for mut i in [self.message.take(), self.thought.take()]
            .into_iter()
            .flatten()
        {
            i.status = Some("completed".into());
            upsert(out, i);
        }
        self.segment += 1;
    }

    fn update(&mut self, turn: &str, u: &Value) -> Vec<Payload> {
        let mut out = vec![];
        match u["sessionUpdate"].as_str() {
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let Some(text) = u["content"]["text"].as_str().filter(|s| !s.is_empty()) else {
                    return out;
                };
                let thought = kind == "agent_thought_chunk";
                let (slot, kind, suffix) = if thought {
                    (&mut self.thought, ChatItemKind::Reasoning, "thought")
                } else {
                    (&mut self.message, ChatItemKind::Message, "msg")
                };
                let i = slot.get_or_insert_with(|| {
                    let mut i = item(
                        format!("{turn}:acp-{suffix}:{}", self.segment),
                        Some(turn),
                        kind,
                        Value::Null,
                    );
                    i.status = Some("in_progress".into());
                    upsert(&mut out, i.clone());
                    i
                });
                i.text.push_str(text);
                out.push(if thought {
                    Payload::ReasoningDelta {
                        item_id: i.id.clone(),
                        delta: text.into(),
                    }
                } else {
                    Payload::TextDelta {
                        item_id: i.id.clone(),
                        delta: text.into(),
                    }
                });
            }
            Some("tool_call" | "tool_call_update") => self.tool_update(turn, u, &mut out),
            Some("plan") if u["entries"].is_array() => {
                let steps = array(&u["entries"])
                    .filter_map(|e| {
                        Some(PlanStep {
                            step: string(e, "content")?,
                            status: string(e, "status").unwrap_or_default(),
                        })
                    })
                    .collect();
                plan_card(turn, steps, u, &mut out);
            }
            Some("usage_update") => {
                if let Some(total_tokens) = u["used"].as_u64() {
                    self.context_window = u["size"].as_u64().or(self.context_window);
                    let mut counts = usage(&Value::Null);
                    counts.total_tokens = total_tokens;
                    counts.model_context_window = self.context_window;
                    out.push(Payload::TokenUsageUpdated { usage: counts });
                }
            }
            _ => {}
        }
        out
    }

    fn tool_update(&mut self, turn: &str, u: &Value, out: &mut Vec<Payload>) {
        let Some(call) = u["toolCallId"].as_str() else {
            return;
        };
        if !self.tools.contains_key(call) {
            self.close_segment(out);
        }
        let step = self
            .tools
            .entry(call.into())
            .or_insert_with(|| json!({"state":"in_progress","tool_info":{}}));
        if let Some(status) = u["status"].as_str() {
            step["state"] = json!(match status {
                "completed" => "completed",
                "failed" | "error" | "cancelled" => "failed",
                _ => "in_progress",
            });
        }
        if let Some(title) = u.get("title").filter(|v| v.is_string()) {
            step["title"] = title.clone();
        }
        let info = &mut step["tool_info"];
        if let Some(name) = u.get("name").filter(|v| v.is_string()) {
            info["name"] = name.clone();
        }
        let args = tool_args(u);
        if args.is_object() {
            info["parameters"] = args.clone();
        }
        if let Some(output) = u["rawOutput"]["output"]
            .as_str()
            .or(u["rawOutput"].as_str())
        {
            info["output"] = json!(output);
        } else if let Some(content) = u["content"].as_array() {
            let output: String = content
                .iter()
                .filter_map(|block| block["content"]["text"].as_str().or(block["text"].as_str()))
                .collect();
            info["output"] = json!(output);
        }
        if matches!(info["name"].as_str(), Some("update_steps" | "update_focus")) {
            tool_step(turn, turn, step, out);
            return;
        }
        let mut i = item(
            format!("{turn}:acp-tool:{call}"),
            Some(turn),
            ChatItemKind::ToolCall,
            Value::Null,
        );
        i.tool_name = string(info, "name");
        tool_details(&mut i, info);
        i.status = string(step, "state");
        i.title = i.title.or_else(|| string(step, "title"));
        if i.status.as_deref() == Some("failed") {
            i.diff = None;
        }
        upsert(out, i);
    }
}

fn tool_args(tool: &Value) -> &Value {
    if tool["args"].is_object() {
        &tool["args"]
    } else {
        &tool["rawInput"]
    }
}

fn acp_frame(m: &HarnessManager, p: &Arc<Pipe>, id: &str, frame: Value, stream: &mut AcpStream) {
    let sessions = &m.inner.antigravity.acp;
    let Some(method) = frame.get("method") else {
        let Some(rpc_id) = frame["id"].as_u64() else {
            return;
        };
        let result = if frame["error"].is_object() {
            Err(acp_error(&frame["error"]))
        } else {
            frame
                .get("result")
                .ok_or_else(|| "agy_acp_invalid_response".into())
        };
        let response = lock(sessions).get_mut(&p.generation).and_then(|s| {
            let (_, turn) = s.prompt.take_if(|(active, _)| *active == rpc_id)?;
            let next = s.queued_steer.take().filter(|_| result.is_ok())
                .map(|input| s.prompt(p, &turn, &input));
            Some((turn, next))
        });
        let Some((turn, next)) = response else {
            p.reply(&rpc_id.to_string(), result.cloned(), m);
            return;
        };
        let mut out = vec![];
        stream.close_segment(&mut out);
        let (status, error) = match result {
            Ok(value) => {
                if value["usage"].is_object() {
                    let mut counts = usage(&value["usage"]);
                    counts.model_context_window = stream.context_window;
                    out.push(Payload::TokenUsageUpdated { usage: counts });
                }
                if value["stopReason"] == "cancelled" || m.summary(id).is_ok_and(|t| t.status == ThreadRunStatus::Stopping) {
                    ("interrupted", None)
                } else {
                    ("completed", None)
                }
            }
            Err(error) => ("failed", Some(error)),
        };
        for event in out {
            m.publish_event(id, Some(&turn), event);
        }
        if let Some(ack) = next {
            let (m, id, p) = (m.clone(), id.to_owned(), p.clone());
            tokio::spawn(async move {
                let sent = match ack {
                    Ok(rx) => p.written(rx).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = sent {
                    finish_failed(&m, &id, &turn, &e);
                    p.close().await;
                }
            });
            return;
        }
        *stream = AcpStream::default();
        m.finish(id, &turn, status, error);
        return;
    };
    let params = &frame["params"];
    // Order updates and permission registration against steering this prompt.
    // Once cancelled, its remaining updates are obsolete and its requests are denied.
    let sessions = lock(sessions);
    let turn = sessions.get(&p.generation)
        .filter(|s| params["sessionId"] == s.sid && s.queued_steer.is_none())
        .and_then(|s| s.prompt.as_ref().map(|(_, turn)| turn.clone()));
    match (method.as_str(), frame.get("id"), turn) {
        (Some("session/update"), None, Some(turn)) => {
            for event in stream.update(&turn, &params["update"]) {
                m.publish_event(id, Some(&turn), event);
            }
        }
        (Some("session/request_permission"), Some(key), Some(turn)) => {
            acp_permission(m, p, id, &turn, key.clone(), params);
        }
        (_, Some(key), _) => {
            let response = if method == "session/request_permission" {
                json!({"jsonrpc":"2.0","id":key,"result":{"outcome":{"outcome":"cancelled"}}})
            } else {
                json!({"jsonrpc":"2.0","id":key,"error":{"code":-32601,"message":"Unsupported request"}})
            };
            let p = p.clone();
            tokio::spawn(async move {
                let _ = p.send(response).await;
            });
        }
        _ => {}
    }
}

fn acp_permission(
    m: &HarnessManager,
    p: &Arc<Pipe>,
    id: &str,
    turn: &str,
    key: Value,
    params: &Value,
) {
    // In `auto` ("자동 실행") mode, match Antigravity.app's "Always Proceed" behavior by
    // auto-selecting the allow option immediately instead of stalling on unsandboxed commands.
    let allow_option = |kind: &str| array(&params["options"])
        .filter(|o| o["kind"] == kind)
        .find_map(|o| string(o, "optionId"));
    if m.summary(id).is_ok_and(|t| {
        matches!(t.settings, ProviderSettings::Antigravity(ref s) if s.mode.as_deref() == Some("auto"))
    }) && let Some(allow_id) = allow_option("allow_once").or_else(|| allow_option("allow_always"))
    {
        let response = json!({
            "jsonrpc": "2.0",
            "id": key,
            "result": { "outcome": { "outcome": "selected", "optionId": allow_id } }
        });
        let p = p.clone();
        tokio::spawn(async move {
            let _ = p.send(response).await;
        });
        return;
    }
    let tool = &params["toolCall"];
    let name = tool["name"].as_str().unwrap_or("Tool");
    let mut a = request(
        id,
        Some(turn.into()),
        Provider::Antigravity,
        ApprovalKind::ToolUse,
        tool["title"].as_str().unwrap_or(name),
    );
    a.item_id = string(tool, "toolCallId").map(|call| format!("{turn}:acp-tool:{call}"));
    a.tool_name = Some(name.into());
    let args = tool_args(tool);
    a.tool_input = Some(args.clone());
    a.command = param(args, &["CommandLine", "command"]).map(str::to_owned);
    a.cwd = string(args, "Cwd");
    a.options = array(&params["options"])
        .filter_map(|o| {
            let id = string(o, "optionId")?;
            let label = string(o, "name").unwrap_or_else(|| id.clone());
            let style = match o["kind"].as_str() {
                Some("allow_once") => "primary",
                Some(kind) if kind.starts_with("reject_") => "danger",
                _ => "secondary",
            };
            Some(ApprovalOption {
                id,
                label,
                style: style.into(),
            })
        })
        .collect();
    let options: Vec<_> = a.options.iter().map(|o| o.id.clone()).collect();
    m.approval(p, key.clone(), a, APPROVAL_TIMEOUT, move |decision| {
        let outcome = match decision {
            Some(d) if d.revision.is_some() && options.contains(&d.decision) => {
                json!({"outcome":"selected","optionId":d.decision})
            }
            _ => json!({"outcome":"cancelled"}),
        };
        json!({"jsonrpc":"2.0","id":key,"result":{"outcome":outcome}})
    });
}

fn frame(m: &HarnessManager, p: &Pipe, id: &str, v: &Value) {
    if v["event"] == "init" {
        // The frame is bookkeeping, not chat content: `bind` keeps the conversation ID
        // on the thread summary as `native_resume_id`, so nothing is published here.
        if m.bind(id, p, string(v, "conversation_id"))
            && let Some(model) = string(&v["init"], "model")
        {
            m.modify_summary(id, |s| s.model = Some(model));
        }
        return;
    }
    let (turn, events) = {
        let threads = m.threads();
        let Some(r) = threads.get(id).filter(|r| r.generation == p.generation) else { return };
        let Some(turn) = r.state.snapshot.thread.active_turn_id.as_deref() else { return };
        let run = if r.agy_stream.salt == 0 {
            turn.to_owned()
        } else {
            format!("{turn}:run{}", r.agy_stream.salt)
        };
        (turn.to_owned(), payloads(turn, &run, v, &r.state.snapshot.items))
    };
    for payload in events {
        m.publish(id, Some(&turn), |r| {
            if r.generation != p.generation || r.state.snapshot.thread.active_turn_id.as_ref() != Some(&turn) {
                return None;
            }
            if matches!(payload, Payload::TurnCompleted { .. }) && r.agy_stream.queued.pop_front().is_some() {
                r.agy_stream.salt += 1;
                return None;
            }
            Some(payload)
        });
    }
}

fn param<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| params[*key].as_str())
}

/// A zero-context hunk. For snippets without a line number, anchor at line one.
fn edit_hunk(diff: &mut String, old: &str, new: &str, line: usize, new_line: usize) {
    use std::fmt::Write;
    let old_count = old.lines().count();
    let new_count = new.lines().count();
    let old_start = if old_count == 0 { line - 1 } else { line };
    let new_start = if new_count == 0 {
        new_line - 1
    } else {
        new_line
    };
    writeln!(
        diff,
        "@@ -{old_start},{old_count} +{new_start},{new_count} @@"
    )
    .unwrap();
    for (prefix, text) in [('-', old), ('+', new)] {
        for row in text.split_inclusive('\n') {
            diff.push(prefix);
            diff.push_str(row);
            if !row.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
}

fn file_diff(path: &str, params: &Value) -> Option<String> {
    let path = path.trim_start_matches('/');
    let mut diff = format!("--- a/{path}\n+++ b/{path}\n");
    if let Some(content) = param(params, &["Content", "CodeContent"]) {
        diff = format!("--- /dev/null\n+++ b/{path}\n");
        edit_hunk(&mut diff, "", content, 1, 1);
    } else {
        let chunks = params["ReplacementChunks"]
            .as_array()
            .map_or(std::slice::from_ref(params), Vec::as_slice);
        let mut edits: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                Some((
                    chunk["StartLine"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok()),
                    param(chunk, &["Target", "TargetContent"])?,
                    param(chunk, &["Replacement", "ReplacementContent"])?,
                ))
            })
            .collect::<Option<_>>()?;
        if edits.is_empty() {
            return None;
        }
        edits.sort_by_key(|(line, _, _)| *line);
        let (mut old_end, mut new_end) = (1usize, 1usize);
        for (line, old, new) in edits {
            let line = line.unwrap_or(old_end).max(old_end);
            let new_line = new_end.saturating_add(line - old_end);
            edit_hunk(&mut diff, old, new, line, new_line);
            old_end = line.saturating_add(old.lines().count());
            new_end = new_line.saturating_add(new.lines().count());
        }
    }
    Some(diff)
}

fn tool_details(i: &mut ChatItem, info: &Value) {
    let params = &info["parameters"];
    let output = info["output"].as_str().unwrap_or_default();
    i.text = output[..output.floor_char_boundary(64 * 1024)].to_owned();
    let path = param(
        params,
        &[
            "Path",
            "TargetFile",
            "path",
            "AbsolutePath",
            "DirectoryPath",
        ],
    );
    match i.tool_name.as_deref() {
        Some("run_command") => {
            i.kind = ChatItemKind::Command;
            i.command = param(params, &["CommandLine", "command"]).map(str::to_owned);
            i.title = string(params, "toolSummary");
            i.cwd = string(params, "Cwd");
        }
        Some(
            "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "write_file"
            | "write_to_file",
        ) => {
            i.kind = ChatItemKind::FileChange;
            i.title = path.map(str::to_owned);
            i.diff = path.and_then(|path| file_diff(path, params));
        }
        _ => {
            i.title = path
                .map(
                    |path| match (params["StartLine"].as_u64(), params["EndLine"].as_u64()) {
                        (Some(start), Some(end)) => format!("{path}#L{start}-{end}"),
                        (Some(start), None) => format!("{path}#L{start}"),
                        _ => path.into(),
                    },
                )
                .or_else(|| {
                    param(
                        params,
                        &["query", "Query", "Pattern", "Url", "URL", "toolSummary"],
                    )
                    .map(str::to_owned)
                });
        }
    }
}

fn upsert(out: &mut Vec<Payload>, item: ChatItem) {
    out.push(Payload::ItemUpserted { item });
}

fn plan_card(turn: &str, steps: Vec<PlanStep>, metadata: &Value, out: &mut Vec<Payload>) {
    out.push(Payload::PlanUpdated {
        explanation: None,
        steps: steps.clone(),
    });
    // The reducers materialize this same card upon PlanUpdated.
    let mut i = item(
        format!("plan:{turn}"),
        Some(turn),
        ChatItemKind::Plan,
        metadata.clone(),
    );
    i.title = Some("Plan".into());
    i.status = Some("in_progress".into());
    i.plan_steps = steps;
    upsert(out, i);
}

/// A `tool` step. The plan and the focus are each one card per turn that later calls
/// rewrite; every other call is a card of its own.
fn tool_step(turn: &str, run: &str, step: &Value, out: &mut Vec<Payload>) {
    let info = &step["tool_info"];
    let params = &info["parameters"];
    let name = string(info, "name").or_else(|| string(step, "tool_name"));
    let state = string(step, "state");
    match name.as_deref() {
        Some("update_steps") => {
            // A frame that precedes its parameters must not blank the plan.
            if !params["steps"].is_array() {
                return;
            }
            let steps: Vec<_> = array(&params["steps"])
                .filter_map(|s| {
                    Some(PlanStep {
                        step: string(s, "title")?,
                        status: string(s, "status").unwrap_or_default(),
                    })
                })
                .collect();
            plan_card(turn, steps, step, out);
        }
        Some("update_focus") => {
            let Some(focus) = string(params, "focus").filter(|f| !f.trim().is_empty()) else {
                return;
            };
            let mut i = item(
                format!("{run}:focus"),
                Some(turn),
                ChatItemKind::Artifact,
                json!({"focus": true, "step_update": step}),
            );
            i.title = Some("focus".into());
            i.text = focus;
            i.status = state;
            upsert(out, i);
        }
        _ if name.is_some() || info.is_object() => {
            let mut i = item(
                format!("{run}:{}:tool_info", step["step_index"]),
                Some(turn),
                ChatItemKind::ToolCall,
                step.clone(),
            );
            i.tool_name = name;
            i.status = state;
            tool_details(&mut i, info);
            let failed = i
                .status
                .as_deref()
                .is_some_and(|state| state.eq_ignore_ascii_case("error"));
            if failed || !info["error"].is_null() {
                i.diff = None;
                i.status = Some("failed".into());
                if let Some(message) = info["error"]["message"].as_str().filter(|m| !m.is_empty())
                {
                    if !i.text.is_empty() && !i.text.ends_with('\n') {
                        i.text.push('\n');
                    }
                    i.text.push_str(message);
                }
            }
            upsert(out, i);
        }
        _ => {}
    }
}

/// A `subagent` step is one card per spawned subagent.
fn subagent_step(turn: &str, run: &str, step: &Value, out: &mut Vec<Payload>) {
    let info = &step["subagent_info"];
    let state = string(step, "state");
    let text = |v: &Value, key| string(v, key).filter(|s| !s.is_empty());
    let subagents = info["subagents"].as_array().filter(|s| !s.is_empty());
    if let Some(subagents) = subagents {
        for (idx, subagent) in subagents.iter().enumerate() {
            let mut i = item(
                format!("{run}:{}:subagent:{idx}", step["step_index"]),
                Some(turn),
                ChatItemKind::Subagent,
                subagent.clone(),
            );
            i.tool_name = text(subagent, "type_name");
            i.title = text(subagent, "role").or_else(|| i.tool_name.clone());
            i.text = string(subagent, "initial_prompt").unwrap_or_default();
            i.status = state.clone();
            upsert(out, i);
        }
        return;
    }
    // Older builds describe a single subagent flat on `subagent_info`.
    let name = text(info, "name").or_else(|| text(step, "tool_name"));
    let role = text(info, "role");
    if name.is_some() || role.is_some() {
        let mut i = item(
            format!("{run}:{}:subagent_info", step["step_index"]),
            Some(turn),
            ChatItemKind::Subagent,
            step.clone(),
        );
        i.tool_name = name;
        i.title = role;
        i.status = state;
        upsert(out, i);
    }
}

/// An `error_message` or `system_message` step: a card beside the answer, never part of
/// it. Deltas of one step extend one card, which `items` still holds from the last frame.
fn aside(
    turn: &str,
    run: &str,
    step: &Value,
    items: &[ChatItem],
    error: bool,
    delta: Option<String>,
) -> Option<Payload> {
    let suffix = if error { "error" } else { "system" };
    let id = format!("{run}:{}:{suffix}", step["step_index"]);
    let text = match delta {
        Some(delta) => {
            let streamed = items.iter().find(|i| i.id == id);
            streamed.map_or_else(String::new, |i| i.text.clone()) + &delta
        }
        None if error => string(&step["error"], "message").or_else(|| string(step, "error"))?,
        None => return None,
    };
    if text.trim().is_empty() {
        return None;
    }
    let kind = if error {
        ChatItemKind::Error
    } else {
        ChatItemKind::Artifact
    };
    let mut i = item(id, Some(turn), kind, step.clone());
    i.text = text;
    if error {
        i.status = Some("failed".into());
    } else {
        i.role = ChatRole::System;
        i.status = string(step, "state");
    }
    Some(Payload::ItemUpserted { item: i })
}

/// What one stream-json frame adds to the turn it arrived in, in publication order.
fn payloads(turn: &str, run: &str, v: &Value, items: &[ChatItem]) -> Vec<Payload> {
    let mut out = vec![];
    match v["event"].as_str() {
        Some("step_update") => {
            let step = &v["step_update"];
            let delta = string(step, "text_delta").filter(|delta| !delta.is_empty());
            // A step type agy 1.5.25 names decides the route. The payload shape only
            // speaks for a frame without one, and text of an unnamed type is not an answer.
            let kind = match step["step_type"].as_str() {
                Some(
                    kind @ ("agent_response" | "tool" | "subagent" | "error_message"
                    | "system_message" | "user_input" | "checkpoint" | "finish"),
                ) => kind,
                _ if step["tool_info"].is_object() => "tool",
                _ if step["subagent_info"].is_object() => "subagent",
                None => "agent_response",
                Some(_) => "unknown",
            };
            match kind {
                "agent_response" => {
                    if let Some(delta) = delta {
                        out.push(Payload::TextDelta {
                            item_id: format!("{run}:{}:message", step["step_index"]),
                            delta,
                        });
                    }
                }
                "tool" => tool_step(turn, run, step, &mut out),
                "subagent" => subagent_step(turn, run, step, &mut out),
                "error_message" | "system_message" => {
                    out.extend(aside(turn, run, step, items, kind == "error_message", delta));
                }
                // `user_input`, `checkpoint`, `finish` and `unknown` are bookkeeping.
                _ => {}
            }
            if step["usage"].is_object() {
                out.push(Payload::TokenUsageUpdated {
                    usage: usage(&step["usage"]),
                });
            }
        }
        Some("result") => {
            let result = &v["result"];
            // Print mode cannot prompt, so agy denies these on its own and only says so here.
            for (idx, denied) in array(&result["denied_actions"]).enumerate() {
                let action = string(denied, "action");
                let mut i = item(
                    format!("{run}:denied:{idx}"),
                    Some(turn),
                    ChatItemKind::ToolCall,
                    denied.clone(),
                );
                i.title = string(denied, "display_name")
                    .filter(|name| !name.is_empty())
                    .or_else(|| action.clone());
                i.tool_name = action;
                i.status = Some("denied".into());
                i.text =
                    "Required approval that headless print mode cannot prompt for (auto-denied)."
                        .into();
                upsert(&mut out, i);
            }
            if let Some(text) = result["response"].as_str().filter(|s| !s.trim().is_empty()) {
                let streamed = items.iter().rev().find(|i| {
                    i.turn_id.as_deref() == Some(turn)
                        && i.id.strip_prefix(run).is_some_and(|rest| rest.starts_with(':'))
                        && i.kind == ChatItemKind::Message
                        && i.role == ChatRole::Assistant
                        && i.text.trim().ends_with(text.trim())
                });
                let mut i = streamed.cloned().unwrap_or_else(|| {
                    let mut i = item(
                        format!("{run}:final:message"),
                        Some(turn),
                        ChatItemKind::Message,
                        result.clone(),
                    );
                    i.text = text.to_owned();
                    i
                });
                i.status = Some("completed".into());
                out.push(Payload::ItemUpserted { item: i });
            }
            if result["usage"].is_object() {
                out.push(Payload::TokenUsageUpdated {
                    usage: usage(&result["usage"]),
                });
            }
            let lower = |key: &str| {
                result[key]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            };
            let error = result.get("error").filter(|e| !e.is_null()).map(|e| {
                e.as_str()
                    .or(e["message"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| e.to_string())
            });
            // Why the turn stopped outranks the coarser `status`.
            let (status, error) = match lower("finished_reason").as_str() {
                "interrupted" => ("interrupted", error),
                "print_timeout" => ("failed", Some("request_timeout".into())),
                "error" => ("failed", error),
                _ => match lower("status").as_str() {
                    "success" | "ok" | "completed" => ("completed", error),
                    "canceled" | "cancelled" | "interrupted" => ("interrupted", error),
                    _ => ("failed", error),
                },
            };
            out.push(Payload::TurnCompleted {
                turn_id: turn.into(),
                status: status.into(),
                error,
            });
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_models_discards_spinner_and_accepts_bare_ids() {
        let models = parse_agy_models(
            "Fetching available models...\r\n\x1b[2K⠏ Fetching...\r\x1b[2Kgemini-4-neon-high     Gemini 4 Neon (High)  \r\nClaude Header\ninvalid/id   Invalid\nclaude-opus-5-5-high  Claude Opus 5.5 (High)\nv1.2_test",
        );
        let rows: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
                ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
                ("v1.2_test", "v1.2_test"),
            ]
        );
        // Only the bare ID leaves the effort open.
        let efforts: Vec<_> = models.iter().map(|m| m.supported_efforts.len()).collect();
        assert_eq!(efforts, [0, 0, EFFORTS.len()]);
    }

    fn turn_frames() -> Vec<Value> {
        vec![
            json!({"event": "init", "conversation_id": "agy-native", "init": {"model": "gemini-4-neon-high"}}),
            step(json!({"state": "DONE", "step_index": 0, "step_type": "user_input"})),
            step(
                json!({"state": "ACTIVE", "step_index": 1, "step_type": "agent_response", "text_delta": "Looking "}),
            ),
            step(
                json!({"state": "ACTIVE", "step_index": 1, "step_type": "agent_response", "text_delta": "now"}),
            ),
            step(
                json!({"state": "DONE", "step_index": 1, "step_type": "agent_response", "text_delta": ""}),
            ),
            step(
                json!({"state": "DONE", "step_index": 2, "step_type": "tool", "tool_info": {"name": "read_file"}}),
            ),
            step(
                json!({"state": "DONE", "step_index": 3, "step_type": "agent_response", "text_delta": "Done"}),
            ),
            step(json!({"state": "DONE", "step_index": 4, "step_type": "finish"})),
            json!({"event": "result", "result": {"status": "success", "response": "Done"}}),
        ]
    }

    fn step(fields: Value) -> Value {
        json!({"event": "step_update", "step_update": fields})
    }

    fn result(fields: Value) -> Value {
        json!({"event": "result", "result": fields})
    }

    /// Reduces a turn's payloads the way the daemon and both clients do.
    fn replay(frames: &[Value]) -> ThreadSnapshot {
        let snapshot = json!({
            "thread": {
                "thread_id": "t",
                "provider": Provider::Antigravity,
                "title": "",
                "status": ThreadRunStatus::Running,
                "active_turn_id": "turn",
                "settings": ProviderSettings::Antigravity(Default::default()),
                "epoch": "e",
                "last_seq": 0,
                "updated_at": now(),
            },
            "items": [],
            "pending_approvals": [],
            "epoch": "e",
            "seq": 0,
        });
        let mut state =
            OrderedThreadState::from_snapshot(serde_json::from_value(snapshot).unwrap());
        for frame in frames {
            for payload in payloads("turn", "turn", frame, &state.snapshot.items) {
                let outcome = state.apply_event(HarnessEvent {
                    v: PROTOCOL_VERSION,
                    epoch: "e".into(),
                    seq: state.snapshot.seq + 1,
                    thread_id: "t".into(),
                    provider: Provider::Antigravity,
                    turn_id: Some("turn".into()),
                    item_id: None,
                    timestamp: now(),
                    payload,
                });
                assert_eq!(outcome, ApplyOutcome::Applied(1));
            }
        }
        state.snapshot
    }

    #[test]
    fn init_frame_publishes_no_item_and_a_turn_has_no_artifact() {
        let frames = turn_frames();
        assert!(payloads("turn", "turn", &frames[0], &[]).is_empty());
        let items = replay(&frames).items;
        assert!(items.iter().all(|i| i.kind != ChatItemKind::Artifact));
        assert!(items.iter().all(|i| !i.id.starts_with("session:")));
        // Every card has something to show.
        assert!(
            items
                .iter()
                .all(|i| !i.text.is_empty() || i.tool_name.is_some())
        );
    }

    fn rows(items: &[ChatItem]) -> Vec<(&str, ChatItemKind, &str)> {
        items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.text.as_str()))
            .collect()
    }

    #[test]
    fn steps_route_by_step_type_and_only_agent_responses_reach_the_answer() {
        let snapshot = replay(&turn_frames());
        assert_eq!(
            rows(&snapshot.items),
            [
                ("turn:1:message", ChatItemKind::Message, "Looking now"),
                ("turn:2:tool_info", ChatItemKind::ToolCall, ""),
                ("turn:3:message", ChatItemKind::Message, "Done"),
            ]
        );
        assert_eq!(snapshot.thread.status, ThreadRunStatus::Idle);

        // A frame without a step type is an answer; one with only a payload is that payload.
        let items = replay(&[
            step(json!({"step_index": 1, "text_delta": "bare"})),
            step(json!({"step_index": 2, "tool_info": {"name": "list_dir"}})),
        ])
        .items;
        assert_eq!(
            rows(&items),
            [
                ("turn:1:message", ChatItemKind::Message, "bare"),
                ("turn:2:tool_info", ChatItemKind::ToolCall, ""),
            ]
        );

        // Bookkeeping steps, an empty delta, and vocabulary agy 1.5.25 never sends
        // publish nothing, whatever text they carry.
        for fields in [
            json!({"step_type": "user_input", "text_delta": "the prompt"}),
            json!({"step_type": "checkpoint", "text_delta": "saved"}),
            json!({"step_type": "finish", "text_delta": "bye"}),
            json!({"step_type": "unknown", "text_delta": "?"}),
            json!({"step_type": "THINKING", "text_delta": "Plan first"}),
            json!({"thinking_delta": "Weighing options"}),
            json!({"step_type": "agent_response", "text_delta": ""}),
            json!({"step_type": "tool"}),
            json!({"step_type": "subagent", "subagent_info": {}}),
            json!({"step_type": "system_message", "text_delta": " \n"}),
            json!({"step_type": "error_message"}),
        ] {
            assert!(payloads("turn", "turn", &step(fields.clone()), &[]).is_empty(), "{fields}");
        }
        // Usage is forwarded even from a step that shows nothing.
        let usage = step(json!({"step_type": "checkpoint", "usage": {"input_tokens": 7}}));
        assert_eq!(replay(&[usage]).token_usage.unwrap().input_tokens, 7);
    }

    #[test]
    fn error_and_system_messages_are_cards_beside_the_answer() {
        let snapshot = replay(&[
            step(json!({"step_index": 1, "step_type": "agent_response", "text_delta": "Trying"})),
            step(
                json!({"step_index": 2, "state": "ACTIVE", "step_type": "error_message", "text_delta": "quota "}),
            ),
            step(
                json!({"step_index": 2, "state": "DONE", "step_type": "error_message", "text_delta": "exceeded"}),
            ),
            step(
                json!({"step_index": 3, "state": "DONE", "step_type": "system_message", "text_delta": "Context compacted"}),
            ),
            step(
                json!({"step_index": 4, "step_type": "error_message", "error": {"message": "model overloaded"}}),
            ),
            result(json!({"status": "error", "finished_reason": "error", "error": {"message": "quota exceeded"}})),
        ]);
        let items = &snapshot.items;
        assert_eq!(
            rows(items),
            [
                ("turn:1:message", ChatItemKind::Message, "Trying"),
                ("turn:2:error", ChatItemKind::Error, "quota exceeded"),
                ("turn:3:system", ChatItemKind::Artifact, "Context compacted"),
                ("turn:4:error", ChatItemKind::Error, "model overloaded"),
            ]
        );
        assert_eq!(items[1].status.as_deref(), Some("failed"));
        assert_eq!(items[2].role, ChatRole::System);
        assert_eq!(items[3].status.as_deref(), Some("failed"));
        assert_eq!(snapshot.thread.status, ThreadRunStatus::Error);
        assert_eq!(snapshot.thread.last_error.as_deref(), Some("quota exceeded"));
    }

    #[test]
    fn failed_edit_replaces_its_pending_diff() {
        let edit = |state: &str, error: Value| step(json!({
            "step_index": 1, "state": state, "step_type": "tool", "tool_info": {
                "name": "edit_file", "parameters": {"Path":"f", "Target":"old", "Replacement":"new"},
                "error": error
            }
        }));
        let pending = edit("ACTIVE", Value::Null);
        assert!(replay(std::slice::from_ref(&pending)).items[0].diff.is_some());
        for failed in [edit("ERROR", Value::Null), edit("DONE", json!({"message":"refused"}))] {
            let items = replay(&[pending.clone(), failed]).items;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].status.as_deref(), Some("failed"));
            assert!(items[0].diff.is_none());
        }
    }

    #[test]
    fn a_failed_tool_says_why() {
        let tool = |index: u8, state: &str, info: Value| {
            step(json!({"step_index": index, "state": state, "step_type": "tool", "tool_info": info}))
        };
        let run = json!({"CommandLine": "make"});
        let items = replay(&[
            tool(
                1,
                "DONE",
                json!({"name": "run_command", "parameters": run, "output": "cc main.c",
                    "error": {"message": "exit status 2"}}),
            ),
            tool(
                2,
                "DONE",
                json!({"name": "read_file", "parameters": {"Path": "gone.rs"},
                    "error": {"message": "no such file"}}),
            ),
            tool(3, "ERROR", json!({"name": "list_dir", "output": "partial\n"})),
            tool(4, "DONE", json!({"name": "list_dir", "output": "fine\n"})),
        ])
        .items;
        let seen: Vec<_> = items
            .iter()
            .map(|i| (i.kind, i.status.as_deref(), i.text.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (ChatItemKind::Command, Some("failed"), "cc main.c\nexit status 2"),
                (ChatItemKind::ToolCall, Some("failed"), "no such file"),
                (ChatItemKind::ToolCall, Some("failed"), "partial\n"),
                (ChatItemKind::ToolCall, Some("DONE"), "fine\n"),
            ]
        );
        assert_eq!(items[0].command.as_deref(), Some("make"));
        assert_eq!(items[1].title.as_deref(), Some("gone.rs"));
    }

    #[test]
    fn update_steps_and_update_focus_are_one_live_card_each() {
        let call = |index: u8, state: &str, name: &str, params: Value| {
            step(json!({"step_index": index, "state": state, "step_type": "tool",
                "tool_info": {"name": name, "parameters": params}}))
        };
        let steps = |first: &str, second: &str| {
            json!({"steps": [
                {"title": "Read the code", "status": first},
                {"title": "Write the fix", "status": second},
                {"status": "pending"},
            ]})
        };
        let frames = [
            // The call is announced before its parameters arrive.
            step(json!({"step_index": 1, "state": "ACTIVE", "step_type": "tool", "tool_info": {"name": "update_steps"}})),
            call(1, "DONE", "update_steps", steps("in_progress", "pending")),
            step(json!({"step_index": 2, "state": "ACTIVE", "step_type": "tool", "tool_info": {"name": "update_focus"}})),
            call(2, "DONE", "update_focus", json!({"focus": "Reading the code"})),
            call(3, "DONE", "read_file", json!({"Path": "foo.rs"})),
            call(4, "DONE", "update_steps", steps("completed", "in_progress")),
            call(5, "ACTIVE", "update_focus", json!({"focus": "Writing the fix"})),
        ];
        assert!(payloads("turn", "turn", &frames[0], &[]).is_empty());
        assert!(payloads("turn", "turn", &frames[2], &[]).is_empty());
        let update = payloads("turn", "turn", &frames[1], &[]);
        assert!(matches!(
            &update[..],
            [Payload::PlanUpdated { explanation: None, steps }, Payload::ItemUpserted { item }]
                if steps.len() == 2 && item.kind == ChatItemKind::Plan && item.plan_steps == *steps
        ));

        let snapshot = replay(&frames);
        let plan = [
            PlanStep {
                step: "Read the code".into(),
                status: "completed".into(),
            },
            PlanStep {
                step: "Write the fix".into(),
                status: "in_progress".into(),
            },
        ];
        assert_eq!(snapshot.latest_plan, plan);
        let items = &snapshot.items;
        assert_eq!(
            rows(items),
            [
                ("plan:turn", ChatItemKind::Plan, ""),
                ("turn:focus", ChatItemKind::Artifact, "Writing the fix"),
                ("turn:3:tool_info", ChatItemKind::ToolCall, ""),
            ]
        );
        assert_eq!(items[0].plan_steps, plan);
        assert_eq!(items[0].metadata, frames[5]["step_update"]);
        let focus = &items[1];
        assert_eq!(focus.title.as_deref(), Some("focus"));
        assert_eq!(focus.status.as_deref(), Some("ACTIVE"));
        assert_eq!(focus.metadata["focus"], true);
        assert_eq!(focus.metadata["step_update"], frames[6]["step_update"]);
    }

    #[test]
    fn a_subagent_step_is_one_card_per_subagent() {
        let subagents = json!([
            {"type_name": "browser_subagent", "role": "Researcher", "initial_prompt": "Find the docs",
                "conversation_id": "c-1", "log_uri": "file:///logs/1", "workspace_uris": ["file:///work"]},
            {"type_name": "code_subagent", "role": "", "initial_prompt": "Patch it", "conversation_id": "c-2"},
        ]);
        let spawn = |state: &str| {
            step(json!({"step_index": 6, "state": state, "step_type": "subagent",
                "subagent_info": {"subagents": subagents}}))
        };
        let items = replay(&[
            spawn("ACTIVE"),
            spawn("DONE"),
            step(json!({"step_index": 7, "state": "DONE", "subagent_info": {"name": "legacy", "role": "Helper"}})),
        ])
        .items;
        assert!(items.iter().all(|i| i.kind == ChatItemKind::Subagent));
        let seen: Vec<_> = items
            .iter()
            .map(|i| {
                (
                    i.id.as_str(),
                    i.title.as_deref(),
                    i.tool_name.as_deref(),
                    i.text.as_str(),
                    i.status.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "turn:6:subagent:0",
                    Some("Researcher"),
                    Some("browser_subagent"),
                    "Find the docs",
                    Some("DONE")
                ),
                (
                    "turn:6:subagent:1",
                    Some("code_subagent"),
                    Some("code_subagent"),
                    "Patch it",
                    Some("DONE")
                ),
                (
                    "turn:7:subagent_info",
                    Some("Helper"),
                    Some("legacy"),
                    "",
                    Some("DONE")
                ),
            ]
        );
        assert_eq!(items[0].metadata, subagents[0]);
    }

    #[test]
    fn auto_denied_actions_are_visible_and_the_final_answer_is_kept() {
        let denied = json!([
            {"action": "run_command", "display_name": "Run `rm -rf build`"},
            {"action": "write_to_file"},
        ]);
        let snapshot = replay(&[
            step(json!({"step_index": 1, "step_type": "agent_response", "text_delta": "I could not run it."})),
            result(json!({"status": "success", "response": "I could not run it.", "denied_actions": denied})),
        ]);
        let items = &snapshot.items;
        let why = "Required approval that headless print mode cannot prompt for (auto-denied).";
        assert_eq!(
            rows(items),
            [
                ("turn:1:message", ChatItemKind::Message, "I could not run it."),
                ("turn:denied:0", ChatItemKind::ToolCall, why),
                ("turn:denied:1", ChatItemKind::ToolCall, why),
            ]
        );
        assert_eq!(items[1].title.as_deref(), Some("Run `rm -rf build`"));
        assert_eq!(items[1].tool_name.as_deref(), Some("run_command"));
        assert_eq!(items[2].title.as_deref(), Some("write_to_file"));
        // Completing the turn leaves the denial standing.
        assert!(items[1..].iter().all(|i| i.status.as_deref() == Some("denied")));
        assert_eq!(snapshot.thread.status, ThreadRunStatus::Idle);
    }

    #[test]
    fn finished_reason_outranks_status() {
        for (fields, status, error) in [
            (json!({"status": "success"}), "completed", None),
            (json!({"status": "SUCCESS", "finished_reason": "interrupted"}), "interrupted", None),
            (
                json!({"status": "success", "finished_reason": "print_timeout"}),
                "failed",
                Some("request_timeout"),
            ),
            (
                json!({"status": "error", "finished_reason": "PRINT_TIMEOUT", "error": "deadline"}),
                "failed",
                Some("request_timeout"),
            ),
            (
                json!({"status": "success", "finished_reason": "error", "error": {"message": "boom"}}),
                "failed",
                Some("boom"),
            ),
            (json!({"status": "Cancelled"}), "interrupted", None),
            (json!({"status": "error", "error": "bad flag"}), "failed", Some("bad flag")),
            (json!({}), "failed", None),
        ] {
            let done = payloads("turn", "turn", &result(fields.clone()), &[]);
            assert!(
                matches!(
                    &done[..],
                    [Payload::TurnCompleted { turn_id, status: s, error: e }]
                        if turn_id == "turn" && s == status && e.as_deref() == error
                ),
                "{fields}: {done:?}"
            );
        }
    }

    #[tokio::test]
    async fn probe_lists_slash_commands_with_their_entries() {
        let cap = AntigravityManager::new("/nonexistent/agy".into())
            .probe(None)
            .await;
        assert!(!cap.available);
        assert!(!cap.slash_commands.is_empty());
        for name in &cap.slash_commands {
            let entry = cap.slash_command_entries.iter().find(|e| &e.name == name);
            assert!(entry.is_some_and(|e| e.source == "builtin" && e.trigger == "/"), "{name}");
        }
    }

    #[test]
    fn rich_tools_and_final_response_keep_their_stream_order() {
        let step = |value| json!({"event":"step_update", "step_update":value});
        let tool = |index, state, name, params, output: Option<&str>| {
            step(json!({
                "step_index":index, "state":state, "step_type":"tool", "tool_name":name,
                "duration_seconds":0.56, "tool_info":{"name":name,"parameters":params,"output":output}
            }))
        };
        let command = json!({"CommandLine":"echo hi","Cwd":"/project","toolSummary":"Say hello"});
        let mut frames = vec![
            step(json!({"step_index":0,"step_type":"agent_response","text_delta":"Looking now"})),
            tool(1, "ACTIVE", "run_command", command.clone(), None),
            tool(1, "DONE", "run_command", command, Some("hi\n")),
            tool(
                2,
                "DONE",
                "read_file",
                json!({"Path":"foo.rs","StartLine":1,"EndLine":80}),
                Some("contents"),
            ),
            tool(
                3,
                "DONE",
                "edit_file",
                json!({"Path":"foo.rs","Target":"old\n","Replacement":"new\nmore\n"}),
                Some("edited"),
            ),
            step(
                json!({"step_index":4,"step_type":"agent_response","text_delta":"Summary: ","usage":{"input_tokens":42}}),
            ),
            step(json!({"step_index":4,"step_type":"agent_response","text_delta":"DONE_OK"})),
        ];
        assert_eq!(replay(&frames).token_usage.unwrap().input_tokens, 42);
        frames.push(json!({"event":"result","result":{"status":"SUCCESS","response":"DONE_OK\n"}}));
        let items = replay(&frames).items;
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            [
                "turn:0:message",
                "turn:1:tool_info",
                "turn:2:tool_info",
                "turn:3:tool_info",
                "turn:4:message"
            ]
        );
        assert_eq!(items[0].text, "Looking now");
        let cmd = &items[1];
        assert_eq!(cmd.kind, ChatItemKind::Command);
        assert_eq!(cmd.command.as_deref(), Some("echo hi"));
        assert_eq!(cmd.cwd.as_deref(), Some("/project"));
        assert_eq!(cmd.title.as_deref(), Some("Say hello"));
        assert_eq!(cmd.text, "hi\n");
        assert_eq!(cmd.metadata, frames[2]["step_update"]);
        assert_eq!(items[2].kind, ChatItemKind::ToolCall);
        assert_eq!(items[2].title.as_deref(), Some("foo.rs#L1-80"));
        assert_eq!(items[2].text, "contents");
        assert_eq!(items[3].kind, ChatItemKind::FileChange);
        assert_eq!(items[3].title.as_deref(), Some("foo.rs"));
        assert_eq!(
            items[3].diff.as_deref(),
            Some("--- a/foo.rs\n+++ b/foo.rs\n@@ -1,1 +1,2 @@\n-old\n+new\n+more\n")
        );
        assert_eq!(items[3].text, "edited");
        assert_eq!(items[4].text, "Summary: DONE_OK");
        assert_eq!(items[4].status.as_deref(), Some("completed"));

        *frames.last_mut().unwrap() =
            json!({"event":"result","result":{"status":"SUCCESS","response":"Revised answer\n"}});
        let items = replay(&frames).items;
        assert_eq!(items.len(), 6);
        assert_eq!(items[0].text, "Looking now");
        assert_eq!(items[4].text, "Summary: DONE_OK");
        assert_eq!(items[5].id, "turn:final:message");
        assert_eq!(items[5].text, "Revised answer\n");
    }

    #[test]
    fn file_writes_multi_edits_and_large_tool_output() {
        let diff = file_diff("/foo", &json!({"CodeContent":"hello\n"})).unwrap();
        assert_eq!(diff, "--- /dev/null\n+++ b/foo\n@@ -0,0 +1,1 @@\n+hello\n");
        let diff = file_diff(
            "foo",
            &json!({"ReplacementChunks":[
                {"StartLine":8,"TargetContent":"after\n","ReplacementContent":""},
                {"StartLine":3,"TargetContent":"old\n","ReplacementContent":"one\ntwo\n"}
            ]}),
        )
        .unwrap();
        assert!(diff.ends_with("@@ -3,1 +3,2 @@\n-old\n+one\n+two\n@@ -8,1 +8,0 @@\n-after\n"));
        let output = format!("{}한글", "a".repeat(65535));
        let items = replay(&[json!({"event":"step_update","step_update":{"step_index":5,
            "tool_info":{"name":"grep_search","parameters":{"Pattern":"needle"},"output":output}}})]).items;
        assert_eq!(items[0].title.as_deref(), Some("needle"));
        assert_eq!(items[0].text, "a".repeat(65535));
        assert_eq!(items[0].metadata["tool_info"]["output"], output);
    }

    #[test]
    fn a_model_that_encodes_its_effort_gets_no_effort_flag() {
        for model in [
            "gemini-4-neon-minimal",
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "claude-opus-5-5-max",
        ] {
            assert!(encodes_effort(model), "{model}");
        }
        for model in [
            "gemini-4-neon",
            "fixture-v2",
            "highlander",
            "gemini-4-high-preview",
        ] {
            assert!(!encodes_effort(model), "{model}");
        }
        let args = |model: Option<&str>| {
            setting_args(
                &AntigravitySettings {
                    model: model.map(String::from),
                    effort: Some("low".into()),
                    mode: Some("plan".into()),
                    api_credit_account_id: None,
                },
                Some("resume"),
            )
        };
        assert_eq!(
            args(Some("gemini-4-neon-high")),
            [
                "--model=gemini-4-neon-high",
                "--mode=plan",
                "--conversation=resume"
            ]
        );
        assert_eq!(
            args(Some("gemini-4-neon")),
            [
                "--model=gemini-4-neon",
                "--effort=low",
                "--mode=plan",
                "--conversation=resume"
            ]
        );
        // The default model is not known here, so the chosen effort still applies.
        assert_eq!(
            args(None),
            ["--effort=low", "--mode=plan", "--conversation=resume"]
        );
        // The built-in list is all suffixed models.
        let fallback = AntigravityManager::new("agy".into());
        assert!(
            fallback
                .models
                .read()
                .unwrap()
                .iter()
                .all(|m| m.supported_efforts.is_empty())
        );
    }

    #[test]
    fn startup_stderr_about_credentials_maps_to_agy_login_required() {
        for stderr in [
            "agy: not logged in, run `agy login`",
            "Auth: unauthenticated (no credentials; run agy login)",
            "Error: UNAUTHENTICATED (401)",
            "Please log in to continue",
            "You are signed out. Sign in with Google first.",
        ] {
            assert_eq!(startup_error(Some(stderr.into())), "agy_login_required");
        }
        // A path is not a login prompt and must not leave the host.
        for stderr in [
            "unknown flag: --effort",
            "chdir /Users/loginov/blogin: no such file or directory",
        ] {
            assert_eq!(
                startup_error(Some(stderr.into())),
                "transport_closed"
            );
        }
        assert_eq!(startup_error(None), "transport_closed");
    }

    /// Script exchanges are gated by actual stdin writes. No timer stands in for a
    /// prompt reply, permission decision, or cancellation.
    struct FakeAgy {
        home: PathBuf,
        m: HarnessManager,
    }

    impl FakeAgy {
        fn new(body: String) -> Self {
            use std::fs;
            use std::os::unix::fs::DirBuilderExt;
            let home = std::env::temp_dir().join(format!("nocap-acp-{}", uid()));
            fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
            fs::create_dir(home.join("project")).unwrap();
            let script = r#"#!/bin/sh
root=${0%/*}
printf '%s\n' "$@" > "$root/argv"
pwd -P > "$root/cwd"
recv() {
    IFS= read -r frame || exit 0
    printf '%s\n' "$frame" >> "$root/wire"
}
"#;
            let bin = home.join("agy");
            fs::write(&bin, format!("{script}{body}\nwhile recv; do :; done\n")).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            let m = HarnessManager::with_binaries(home.join("codex"), home.join("claude"), bin)
                .with_workspace_home(home.clone());
            Self { home, m }
        }

        fn db(&self, store: &str) {
            let root = self.home.join(".gemini").join(store).join("conversations");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("native.db"), []).unwrap();
        }

        /// A ready thread whose previous pipe has been reaped. send_turn must reopen it
        /// through the ordinary launch path, without consulting the host archive.
        fn dormant(&self, settings: AntigravitySettings, cwd: Option<&Path>) -> String {
            let thread = uid();
            self.m
                .insert(
                    serde_json::from_value(json!({
                        "thread_id":thread, "native_resume_id":"native", "provider":"antigravity",
                        "title":"Test", "cwd":cwd, "status":"idle", "remote_shared":true,
                        "settings":ProviderSettings::Antigravity(settings),
                        "epoch":uid(), "last_seq":0, "updated_at":now()
                    }))
                    .unwrap(),
                    String::new(),
                )
                .unwrap();
            self.m.threads_mut().get_mut(&thread).unwrap().ready = true;
            thread
        }

        fn lines(&self, file: &str) -> Vec<String> {
            let path = self.home.join(file);
            match std::fs::read_to_string(&path) {
                Ok(text) => text.lines().map(String::from).collect(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(err) => panic!("failed to read {}: {err}", path.display()),
            }
        }

        fn wire(&self) -> Vec<Value> {
            self.lines("wire")
                .iter()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect()
        }

        async fn until(
            &self,
            id: &str,
            predicate: impl Fn(&ThreadSnapshot) -> bool,
        ) -> ThreadSnapshot {
            let mut events = self.m.subscribe_thread(id).unwrap();
            timeout(Duration::from_secs(3), async {
                loop {
                    let snapshot = self.m.get_snapshot(id).unwrap();
                    if predicate(&snapshot) {
                        return snapshot;
                    }
                    events.recv().await.unwrap();
                }
            })
            .await
            .unwrap()
        }

        fn terminal(&self, id: &str, turn: &str) -> String {
            let ReplayResult::Events(events) = self.m.replay_since(id, None, 0) else {
                panic!()
            };
            events
                .into_iter()
                .find_map(|e| match e.payload {
                    Payload::TurnCompleted {
                        turn_id, status, ..
                    } if turn_id == turn => Some(status),
                    _ => None,
                })
                .unwrap()
        }
    }

    impl Drop for FakeAgy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    fn emit(v: Value) -> String {
        let line = v.to_string();
        assert!(!line.contains('\''));
        format!("printf '%s\\n' '{line}'\n")
    }

    fn reply(id: u64, result: Value) -> String {
        emit(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn handshake() -> String {
        let initialized = reply(1, json!({"protocolVersion":1}));
        let resumed = reply(
            2,
            json!({"sessionId":"native","models":{"currentModelId":"gemini-4-neon-high"},
            "configOptions":[{"id":"model","options":[{"value":"gemini-4-neon"}]},
                {"id":"thought_level","options":[{"value":"xhigh"}]}]}),
        );
        format!("recv\n{initialized}recv\n{resumed}")
    }

    fn update(kind: &str, mut fields: Value) -> String {
        fields["sessionUpdate"] = json!(kind);
        emit(
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"native","update":fields}}),
        )
    }

    #[test]
    fn acp_settings_use_only_offered_model_and_effort_values() {
        let settings = |model: &str, effort: &str| AntigravitySettings {
            model: Some(model.into()),
            effort: Some(effort.into()),
            mode: Some("plan".into()),
            api_credit_account_id: None,
        };
        let options = json!([{"id":"model","options":[{"value":"base"},{"value":"other-high"}]},
            {"id":"thought_level","options":[{"value":"minimal"},{"value":"low"}]}]);
        assert_eq!(
            config_values(&settings("base-minimal", "low"), &options),
            [
                ("model", "base"),
                ("thought_level", "minimal"),
                ("mode", "plan")
            ]
        );
        assert_eq!(
            config_values(&settings("other-high", "low"), &options),
            [
                ("model", "other-high"),
                ("thought_level", "low"),
                ("mode", "plan")
            ]
        );
        assert_eq!(
            config_values(&settings("unknown", "xhigh"), &options),
            [("mode", "plan")]
        );
    }

    #[tokio::test]
    async fn new_desktop_chat_binds_acp_session_and_applies_auto() {
        let options = json!([{"id":"model","currentValue":"resolved-model"}]);
        let f = FakeAgy::new(handshake() + "recv\n" + &reply(3, json!({"configOptions":options}))
            + "recv\n" + &reply(4, json!({})));
        std::fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
        let cwd = f.home.join("project");
        let settings = AntigravitySettings {
            model: Some("gemini-4-neon".into()),
            mode: Some("auto".into()),
            ..Default::default()
        };
        let thread = f.m.create_thread(
            Provider::Antigravity, Some(cwd.display().to_string()), None,
            Some(ProviderSettings::Antigravity(settings)), None, "create",
        ).await.unwrap();
        assert_eq!(thread.native_resume_id.as_deref(), Some("native"));
        assert_eq!(thread.model.as_deref(), Some("resolved-model"));
        assert_eq!(f.lines("argv"), ["acp", "--stdio", "--app-data-dir", "antigravity"]);
        let wire = f.wire();
        assert_eq!(wire.len(), 4);
        assert_eq!(wire[0]["method"], "initialize");
        assert_eq!(wire[1]["method"], "session/new");
        assert_eq!(wire[1]["params"], json!({"cwd":cwd,"mcpServers":[]}));
        assert_eq!(wire[3]["method"], "session/set_config_option");
        assert_eq!(wire[3]["params"], json!({"sessionId":"native","configId":"mode","value":"auto"}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn acp_auto_selects_allow_once_without_opening_an_approval() {
        let request = emit(json!({"jsonrpc":"2.0","id":"ask","method":"session/request_permission",
            "params":{"sessionId":"native","options":[
                {"kind":"allow_always","optionId":"always"},{"kind":"allow_once","optionId":"once"}]}}));
        let f = FakeAgy::new(handshake() + "recv\n" + &reply(3, json!({}))
            + "recv\n" + &request + "recv\n" + &reply(4, json!({"stopReason":"end_turn"})));
        f.db("antigravity");
        let id = f.dormant(AntigravitySettings { mode: Some("auto".into()), ..Default::default() }, None);
        let turn = f.m.send_turn(&id, "go", None, "send").await.unwrap().turn_id;
        let done = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert!(done.pending_approvals.is_empty());
        let ReplayResult::Events(events) = f.m.replay_since(&id, None, 0) else { panic!() };
        assert!(!events.iter().any(|e| matches!(e.payload, Payload::ApprovalOpened { .. })));
        assert_eq!(f.terminal(&id, &turn), "completed");
        assert_eq!(f.wire()[4], json!({"jsonrpc":"2.0","id":"ask",
            "result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn acp_prompt_sends_image_and_text_when_images_are_supported() {
        for supports_images in [false, true] {
            let f = FakeAgy::new(format!("recv\n{}recv\n{}recv\n{}",
                reply(1, json!({"agentCapabilities":{"promptCapabilities":{"image":supports_images}}})),
                reply(2, json!({"sessionId":"vision"})),
                reply(3, json!({"stopReason":"end_turn"}))));
            std::fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
            let thread = f.m.create_thread(Provider::Antigravity, None, None, None, None, "new")
                .await.unwrap();
            let id = &thread.thread_id;
            let pipe = f.m.pipe(id).unwrap();
            let blocks = vec![
                json!({"type":"image","mimeType":"image/png","data":"AAAA"}),
                json!({"type":"text","text":"Describe this image"}),
            ];
            let turn = "vision-turn";
            if supports_images {
                f.m.publish_event(id, Some(turn), Payload::TurnStarted { turn_id: turn.into(), model: None });
            }
            let sent = f.m.inner.antigravity.send_acp_turn_blocks(&pipe, turn, blocks.clone()).await;
            if supports_images {
                sent.unwrap();
                f.until(id, |s| s.thread.active_turn_id.is_none()).await;
                assert_eq!(f.wire()[2], json!({"jsonrpc":"2.0","id":3,"method":"session/prompt",
                    "params":{"sessionId":"vision","prompt":blocks}}));
            } else {
                assert_eq!(sent.unwrap_err(), "attachments_unsupported");
                assert!(lock(&f.m.inner.antigravity.acp)[&pipe.generation].prompt.is_none());
            }
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_handshake_streams_tools_segments_plans_and_usage() {
        let mut body = handshake();
        for rpc in 3..=5 {
            body += "recv\n";
            body += &reply(rpc, json!({}));
        }
        body += "recv\n";
        for (kind, fields) in [
            (
                "agent_thought_chunk",
                json!({"content":{"text":"Thinking"}}),
            ),
            ("agent_message_chunk", json!({"content":{"text":"Before"}})),
            (
                "tool_call",
                json!({"toolCallId":"cmd","name":"run_command","title":"Build",
                "args":{"CommandLine":"make","Cwd":"/project"},"status":"pending"}),
            ),
            (
                "tool_call_update",
                json!({"toolCallId":"cmd","status":"completed","rawOutput":{"output":"built"}}),
            ),
            (
                "tool_call",
                json!({"toolCallId":"edit","name":"edit_file",
                "rawInput":{"Path":"f","Target":"old\n","Replacement":"new\n"}}),
            ),
            (
                "tool_call_update",
                json!({"toolCallId":"edit","status":"completed",
                "content":[{"content":{"text":"file "}},{"text":"edited"}]}),
            ),
            (
                "tool_call",
                json!({"toolCallId":"steps","name":"update_steps",
                "args":{"steps":[{"title":"Build","status":"pending"}]}}),
            ),
            (
                "tool_call",
                json!({"toolCallId":"focus","name":"update_focus","args":{"focus":"Testing"}}),
            ),
            (
                "plan",
                json!({"entries":[{"content":"Test","status":"completed"}]}),
            ),
            ("agent_thought_chunk", json!({"content":{"text":"Ready"}})),
            ("agent_message_chunk", json!({"content":{"text":"Af"}})),
            ("agent_message_chunk", json!({"content":{"text":"ter"}})),
            ("usage_update", json!({"used":80,"size":1000})),
        ] {
            body += &update(kind, fields);
        }
        body += &reply(
            6,
            json!({"stopReason":"end_turn","usage":{"inputTokens":40,"cachedReadTokens":8,
            "outputTokens":10,"thoughtTokens":3,"totalTokens":50}}),
        );
        let f = FakeAgy::new(body);
        f.db("antigravity");
        let project = f.home.join("project");
        let settings = AntigravitySettings {
            model: Some("gemini-4-neon-xhigh".into()),
            effort: Some("low".into()),
            mode: Some("default".into()),
            api_credit_account_id: None,
        };
        let id = f.dormant(settings, Some(&project));
        let turn =
            f.m.send_turn(&id, "continue", None, "send")
                .await
                .unwrap()
                .turn_id;
        let snap = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(f.terminal(&id, &turn), "completed");
        assert_eq!(snap.thread.native_resume_id.as_deref(), Some("native"));
        assert_eq!(snap.thread.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(
            f.lines("argv"),
            ["acp", "--stdio", "--app-data-dir", "antigravity"]
        );
        assert_eq!(
            Path::new(&f.lines("cwd")[0]),
            project.canonicalize().unwrap()
        );
        let wire = f.wire();
        assert_eq!(wire.len(), 6);
        for (i, v) in wire.iter().enumerate() {
            assert_eq!(v["id"], i + 1);
            assert_eq!(v["jsonrpc"], "2.0");
        }
        assert_eq!(wire[0]["method"], "initialize");
        assert_eq!(
            wire[0]["params"],
            json!({"protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"nocap","version":env!("CARGO_PKG_VERSION")}})
        );
        assert_eq!(wire[1]["method"], "session/resume");
        assert_eq!(
            wire[1]["params"],
            json!({"sessionId":"native","cwd":project,"mcpServers":[]})
        );
        for (msg, (config, val)) in wire[2..5].iter().zip([
            ("model", "gemini-4-neon"),
            ("thought_level", "xhigh"),
            ("mode", "default"),
        ]) {
            assert_eq!(msg["method"], "session/set_config_option");
            assert_eq!(
                msg["params"],
                json!({"sessionId":"native","configId":config,"value":val})
            );
        }
        assert_eq!(wire[5]["method"], "session/prompt");
        assert_eq!(
            wire[5]["params"],
            json!({"sessionId":"native","prompt":[{"type":"text","text":"continue"}]})
        );
        let items = &snap.items[1..];
        let texts: Vec<_> = items.iter().map(|i| (i.kind, i.text.as_str())).collect();
        assert_eq!(
            texts,
            [
                (ChatItemKind::Reasoning, "Thinking"),
                (ChatItemKind::Message, "Before"),
                (ChatItemKind::Command, "built"),
                (ChatItemKind::FileChange, "file edited"),
                (ChatItemKind::Plan, ""),
                (ChatItemKind::Artifact, "Testing"),
                (ChatItemKind::Reasoning, "Ready"),
                (ChatItemKind::Message, "After")
            ]
        );
        assert!(
            items
                .iter()
                .all(|i| i.status.as_deref() == Some("completed"))
        );
        assert_eq!(items[2].command.as_deref(), Some("make"));
        assert_eq!(items[2].title.as_deref(), Some("Build"));
        assert_eq!(items[2].cwd.as_deref(), Some("/project"));
        assert_eq!(
            items[3].diff.as_deref(),
            Some("--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-old\n+new\n")
        );
        assert_eq!(items[4].id, format!("plan:{turn}"));
        assert_eq!(snap.latest_plan[0].step, "Test");
        assert_eq!(snap.latest_plan[0].status, "completed");
        let counts = snap.token_usage.unwrap();
        assert_eq!(
            (
                counts.input_tokens,
                counts.output_tokens,
                counts.cached_input_tokens,
                counts.reasoning_tokens,
                counts.total_tokens,
                counts.model_context_window
            ),
            (40, 10, 8, 3, 50, Some(1000))
        );
        let ReplayResult::Events(events) = f.m.replay_since(&id, None, 0) else {
            panic!()
        };
        assert!(events.iter().any(
            |e| matches!(&e.payload, Payload::PlanUpdated {steps,..} if steps[0].step == "Build")
        ));
        assert!(events.iter().any(|e| matches!(&e.payload, Payload::TokenUsageUpdated {usage} if usage.total_tokens == 80 && usage.model_context_window == Some(1000))));
        f.m.shutdown().await;
        assert!(lock(&f.m.inner.antigravity.acp).is_empty());
    }

    #[tokio::test]
    async fn desktop_acp_permission_preserves_string_and_numeric_request_ids() {
        let mut body = handshake();
        // The second server request even shares the outstanding client prompt's ID.
        for (rpc, key) in [(3, json!("1")), (4, json!(4))] {
            body += "recv\n";
            body += &emit(
                json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{
                "sessionId":"native","toolCall":{"toolCallId":"t","name":"run_command","args":{"CommandLine":"make"}},
                "options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},
                    {"optionId":"always","name":"Always","kind":"allow_always"},
                    {"optionId":"deny","name":"Deny","kind":"reject_once"}]}}),
            );
            body += "recv\n";
            body += &reply(rpc, json!({"stopReason":"end_turn"}));
        }
        let f = FakeAgy::new(body);
        f.db("antigravity");
        let id = f.dormant(Default::default(), None);
        for (cmd, key) in [("first", json!("1")), ("second", json!(4))] {
            let turn = f.m.send_turn(&id, "go", None, cmd).await.unwrap().turn_id;
            let snap = f.until(&id, |s| !s.pending_approvals.is_empty()).await;
            let a = &snap.pending_approvals[0];
            assert_eq!(a.turn_id.as_ref(), Some(&turn));
            assert_eq!(a.command.as_deref(), Some("make"));
            assert_eq!(
                a.options
                    .iter()
                    .map(|o| (o.id.as_str(), o.label.as_str(), o.style.as_str()))
                    .collect::<Vec<_>>(),
                [
                    ("allow", "Allow", "primary"),
                    ("always", "Always", "secondary"),
                    ("deny", "Deny", "danger")
                ]
            );
            let resolution = ApprovalResolution {
                decision: "allow".into(),
                answers: None,
                updated_input: None,
                revision: Some(a.revision),
            };
            assert!(
                f.m.with_remote_scope(true, false)
                    .resolve_approval(&a.approval_id, resolution.clone())
                    .is_err()
            );
            f.m.resolve_approval(&a.approval_id, resolution).unwrap();
            let idle = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
            assert!(idle.pending_approvals.is_empty());
            assert_eq!(f.terminal(&id, &turn), "completed");
            assert_eq!(
                f.wire().last().unwrap(),
                &json!({"jsonrpc":"2.0","id":key,"result":{"outcome":{"outcome":"selected","optionId":"allow"}}})
            );
        }
        assert_eq!(f.wire()[1]["params"]["cwd"], json!(f.home));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_steer_barges_in_and_preserves_both_prompt_segments() {
        for reason in ["end_turn", "cancelled"] {
            let chunk = |kind, text| update(kind, json!({"content":{"text":text}}));
            let mut body = handshake() + "recv\n";
            body += &chunk("agent_thought_chunk", "thinking");
            body += &chunk("agent_message_chunk", "before");
            body += &emit(json!({"jsonrpc":"2.0","id":"permission","method":"session/request_permission",
                "params":{"sessionId":"native","toolCall":{"toolCallId":"tool","name":"run_command"},
                    "options":[{"optionId":"allow","kind":"allow_once"}]}}));
            // Wait for the denial and two steers before replying to the obsolete prompt.
            body += "recv\nrecv\nrecv\n";
            body += &reply(3, json!({"stopReason":reason}));
            body += "recv\n";
            body += &chunk("agent_thought_chunk", "rethought");
            body += &chunk("agent_message_chunk", "after");
            body += &reply(4, json!({"stopReason":"end_turn"}));
            let f = FakeAgy::new(body);
            f.db("antigravity");
            let id = f.dormant(Default::default(), None);
            let turn = f.m.send_turn(&id, "start", None, "send").await.unwrap().turn_id;
            let paused = f.until(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval).await;
            let approval = &paused.pending_approvals[0].approval_id;
            let original = f.m.pipe(&id).unwrap();
            assert_eq!(f.m.steer_turn(&id, "other", "stale", "stale").await.unwrap_err(), "turn_mismatch");
            assert_eq!(&f.m.get_snapshot(&id).unwrap().pending_approvals[0].approval_id, approval);
            f.m.steer_turn(&id, &turn, "redirect", "first").await.unwrap();
            let running = f.m.get_snapshot(&id).unwrap();
            assert!(running.pending_approvals.is_empty());
            assert_eq!(running.thread.status, ThreadRunStatus::Running);
            assert_eq!(running.items.last().unwrap().text, "redirect");
            f.m.steer_turn(&id, &turn, "and explain", "second").await.unwrap();
            let done = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
            assert_eq!(f.terminal(&id, &turn), "completed");
            assert!(Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()));
            assert!(done.items.iter().all(|i| i.turn_id.as_ref() == Some(&turn)));
            assert_eq!(done.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
                ["start", "thinking", "before", "redirect", "and explain", "rethought", "after"]);
            assert_eq!(done.items[3].role, ChatRole::User);
            let wire = f.wire();
            assert_eq!(wire[3], json!({"jsonrpc":"2.0","id":"permission","result":{"outcome":{"outcome":"cancelled"}}}));
            assert!(wire[4..6].iter().all(|v| v["method"] == "session/cancel" && v["params"]["sessionId"] == "native"));
            assert_eq!(wire[6], json!({"jsonrpc":"2.0","id":4,"method":"session/prompt",
                "params":{"sessionId":"native","prompt":[{"type":"text","text":"redirect\n\nand explain"}]}}));
            let ReplayResult::Events(events) = f.m.replay_since(&id, None, 0) else { panic!() };
            assert!(events.iter().any(|e| matches!(&e.payload, Payload::ApprovalResolved { approval_id, decision }
                if approval_id == approval && decision == "cancel")));
            assert_eq!(events.iter().filter(|e| matches!(e.payload, Payload::TurnCompleted { .. })).count(), 1);
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_stop_with_a_queued_steer_discards_it() {
        let f = FakeAgy::new(handshake() + "recv\nrecv\nrecv\n" + &reply(3, json!({"stopReason":"cancelled"})));
        f.db("antigravity");
        let id = f.dormant(Default::default(), None);
        let turn = f.m.send_turn(&id, "hold", None, "send").await.unwrap().turn_id;
        f.m.steer_turn(&id, &turn, "redirect", "steer").await.unwrap();
        f.m.interrupt_turn(&id, Some(&turn), "stop").await.unwrap();
        f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(f.terminal(&id, &turn), "interrupted");
        let wire = f.wire();
        assert_eq!(wire.iter().filter(|v| v["method"] == "session/prompt").count(), 1);
        assert_eq!(wire.iter().filter(|v| v["method"] == "session/cancel").count(), 2);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_idle_settings_apply_live_and_close_on_rpc_failure() {
        let mut body = handshake() + "recv\n" + &reply(3, json!({"stopReason":"end_turn"}));
        let options = json!([{"id":"mode","currentValue":"plan"}]);
        for rpc in 4..=6 {
            body += "recv\n";
            body += &reply(rpc, if rpc == 6 { json!({"configOptions":options}) } else { json!({}) });
        }
        body += "recv\n";
        body += &emit(json!({"jsonrpc":"2.0","id":7,"error":{"code":-32602,"message":"unknown model"}}));
        let f = FakeAgy::new(body);
        f.db("antigravity");
        let id = f.dormant(Default::default(), None);
        f.m.send_turn(&id, "hello", None, "send").await.unwrap();
        f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        let original = f.m.pipe(&id).unwrap();
        let mut settings = AntigravitySettings {
            model: Some("gemini-4-neon-xhigh".into()), mode: Some("plan".into()), ..Default::default()
        };
        f.m.update_settings(&id, ProviderSettings::Antigravity(settings.clone())).await.unwrap();
        assert!(Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()));
        assert_eq!(lock(&f.m.inner.antigravity.acp)[&original.generation].options, options);
        settings.model = Some("new-model".into());
        f.m.update_settings(&id, ProviderSettings::Antigravity(settings)).await.unwrap();
        assert!(f.m.pipe(&id).is_err());
        let wire = f.wire();
        for (frame, (key, value)) in wire[3..].iter().zip([
            ("model", "gemini-4-neon"), ("thought_level", "xhigh"), ("mode", "plan"), ("model", "new-model")
        ]) {
            assert_eq!(frame["method"], "session/set_config_option");
            assert_eq!(frame["params"], json!({"configId":key,"value":value,"sessionId":"native"}));
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_interrupt_keeps_the_same_pipe_for_the_next_prompt() {
        let f = FakeAgy::new(format!(
            "{}recv\nrecv\n{}recv\n{}",
            handshake(),
            reply(3, json!({"stopReason":"cancelled"})),
            reply(4, json!({"stopReason":"end_turn"}))
        ));
        f.db("antigravity");
        let id = f.dormant(Default::default(), None);
        let turn =
            f.m.send_turn(&id, "hold", None, "hold")
                .await
                .unwrap()
                .turn_id;
        let original = f.m.pipe(&id).unwrap();
        f.m.interrupt_turn(&id, Some(&turn), "interrupt")
            .await
            .unwrap();
        f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(f.terminal(&id, &turn), "interrupted");
        let turn =
            f.m.send_turn(&id, "again", None, "next")
                .await
                .unwrap()
                .turn_id;
        f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(f.terminal(&id, &turn), "completed");
        assert!(Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()));
        assert_eq!(
            f.wire()[3],
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"native"}})
        );
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_remote_plan_must_be_acknowledged_before_prompt() {
        for accepted in [false, true] {
            let mut body = handshake() + "recv\n";
            if accepted {
                body += &reply(3, json!({}));
                body += "recv\n";
                body += &reply(4, json!({"stopReason":"end_turn"}));
            } else {
                body += &emit(
                    json!({"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"mode unavailable"}}),
                );
            }
            let f = FakeAgy::new(body);
            f.db("antigravity");
            let id = f.dormant(Default::default(), None);
            let remote = f.m.with_remote_scope(true, false);
            let sent = remote.send_turn(&id, "go", None, "send").await;
            if accepted {
                let turn = sent.unwrap().turn_id;
                let snap = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
                assert!(
                    matches!(snap.thread.settings, ProviderSettings::Antigravity(s) if s.mode.as_deref() == Some("plan"))
                );
                assert_eq!(f.terminal(&id, &turn), "completed");
            } else {
                assert_eq!(sent.unwrap_err(), "mode unavailable");
                assert!(f.m.pipe(&id).is_err());
                assert_eq!(f.wire().len(), 3);
            }
            assert_eq!(f.wire()[2]["method"], "session/set_config_option");
            assert_eq!(
                f.wire()[2]["params"],
                json!({"configId":"mode","value":"plan","sessionId":"native"})
            );
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_handshake_errors_timeout_and_prompt_login_failure() {
        let error = |rpc, code, message| {
            emit(json!({"jsonrpc":"2.0","id":rpc,"error":{"code":code,"message":message}}))
        };
        for (body, expected, rpc_timeout) in [
            (
                format!("recv\n{}", error(1, -32000, "credentials unavailable")),
                "agy_login_required",
                None,
            ),
            (
                format!(
                    "recv\n{}recv\n{}",
                    reply(1, json!({})),
                    error(2, -32001, "please log in")
                ),
                "agy_login_required",
                None,
            ),
            (
                format!("recv\n{}recv\n", reply(1, json!({}))),
                "rpc_timeout",
                Some(Duration::from_millis(500)),
            ),
        ] {
            let f = FakeAgy::new(body);
            f.db("antigravity");
            if let Some(timeout) = rpc_timeout {
                f.m.set_rpc_timeout(timeout);
            }
            let id = f.dormant(Default::default(), None);
            assert_eq!(
                f.m.send_turn(&id, "go", None, "send").await.unwrap_err(),
                expected,
                "requests: {:?}",
                f.lines("wire")
            );
            assert!(f.m.pipe(&id).is_err());
            assert!(lock(&f.m.inner.antigravity.acp).is_empty());
            f.m.shutdown().await;
        }
        let f = FakeAgy::new(handshake() + "recv\n" + &error(3, -32001, "authentication required"));
        f.db("antigravity");
        let id = f.dormant(Default::default(), None);
        let turn =
            f.m.send_turn(&id, "go", None, "send")
                .await
                .unwrap()
                .turn_id;
        let snap = f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
        assert_eq!(f.terminal(&id, &turn), "failed");
        assert_eq!(
            snap.thread.last_error.as_deref(),
            Some("agy_login_required")
        );
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn new_without_desktop_store_and_cli_resumes_use_stream_json() {
        for resume in [false, true] {
            let f = FakeAgy::new(
                emit(json!({"event":"init","conversation_id":"native"}))
                    + "recv\n"
                    + &emit(json!({"event":"result","result":{"status":"success"}})),
            );
            if resume {
                f.db("antigravity");
            }
            f.db("antigravity-cli");
            let id = if resume {
                f.dormant(Default::default(), None)
            } else {
                f.m.create_thread(Provider::Antigravity, None, None, None, None, "new")
                    .await
                    .unwrap()
                    .thread_id
            };
            let turn =
                f.m.send_turn(&id, "hello", None, "go")
                    .await
                    .unwrap()
                    .turn_id;
            f.until(&id, |s| s.thread.active_turn_id.is_none()).await;
            assert_eq!(f.terminal(&id, &turn), "completed");
            let mut argv = vec![
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ];
            if resume {
                argv.push("--conversation=native");
            }
            assert_eq!(f.lines("argv"), argv);
            assert_eq!(
                f.wire(),
                [json!({"event":"user","message":{"content":"hello"}})]
            );
            f.m.shutdown().await;
        }
    }

    #[test]
    fn desktop_only_means_a_desktop_db_without_a_cli_db() {
        let home = std::env::temp_dir().join(format!("nocap-agy-home-{}", uid()));
        let touch = |root: &str, id: &str| {
            let dir = home.join(root).join("conversations");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{id}.db")), []).unwrap();
        };
        touch(".gemini/antigravity", "desktop");
        touch(".gemini/antigravity", "both");
        touch(".gemini/antigravity-cli", "both");
        touch(".gemini/antigravity-cli", "cli");
        let verdicts = ["desktop", "both", "cli", "unknown", "../desktop"]
            .map(|id| desktop_only_under(&home, id));
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(verdicts, [true, false, false, false, false]);
    }
}
