use super::*;
use std::borrow::Cow;

const STARTUP_GRACE: Duration = Duration::from_secs(2);
const ACP_CACHE_TTL: Duration = Duration::from_secs(2);
const OUTPUT_CAP: usize = 64 * 1024;
const EFFORT_SUFFIXES: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
const DEFAULT_MODELS: &str = "\
gemini-4-neon-high    Gemini 4 Neon (High)
gemini-4-neon-xhigh    Gemini 4 Neon (XHigh)
gemini-4-carbon-high    Gemini 4 Carbon (High)
gemini-4-hydrogen-high    Gemini 4 Hydrogen (High)";

/// The efforts a thread may be set to. The desktop app's models also offer `minimal`, which `agy --effort` does not take.
pub(super) const EFFORTS: [&str; 6] = EFFORT_SUFFIXES;
const FLAG_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub(super) const MODES: [&str; 4] = ["default", "plan", "accept-edits", "auto"];

fn split_effort(model: &str) -> Option<(&str, &str)> {
    model.rsplit_once('-').filter(|(_, e)| EFFORT_SUFFIXES.contains(e))
}
fn encodes_effort(model: &str) -> bool {
    model.rsplit_once('-').is_some_and(|(_, e)| EFFORT_SUFFIXES.iter().any(|s| e.eq_ignore_ascii_case(s)))
}

fn desktop_only_under(home: &Path, resume_id: &str) -> bool {
    if !valid_resume_id(resume_id) { return false; }
    let db = |root| home.join(root).join("conversations").join(format!("{resume_id}.db"));
    !db(".gemini/antigravity-cli").is_file() && db(".gemini/antigravity").is_file()
}

fn uses_acp_uncached(home: &Path, resume: Option<&str>) -> bool {
    resume.map_or_else(|| home.join(".gemini/antigravity").is_dir(), |sid| desktop_only_under(home, sid))
}

type AcpCacheMap = HashMap<(PathBuf, Option<String>), (bool, std::time::Instant)>;

fn acp_cache() -> &'static Mutex<AcpCacheMap> {
    static CACHE: OnceLock<Mutex<AcpCacheMap>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn acp_cache_get(home: &Path, resume: Option<&str>) -> Option<bool> {
    lock(acp_cache()).get(&(home.to_path_buf(), resume.map(str::to_owned)))
        .filter(|(_, at)| at.elapsed() < ACP_CACHE_TTL).map(|(v, _)| *v)
}

fn acp_cache_put(home: PathBuf, resume: Option<String>, val: bool) {
    let mut c = lock(acp_cache());
    if c.len() >= 64 { c.retain(|_, (_, at)| at.elapsed() < ACP_CACHE_TTL); if c.len() >= 64 { c.clear(); } }
    c.insert((home, resume), (val, std::time::Instant::now()));
}

fn setting_args(s: &AntigravitySettings, resume: Option<&str>) -> Vec<String> {
    let mut args = vec![];
    if let Some(m) = &s.model { args.push(format!("--model={m}")); }
    if let Some(e) = s.effort.as_deref().filter(|_| !s.model.as_deref().is_some_and(encodes_effort))
        .and_then(|e| clamp_effort(FLAG_EFFORTS.into_iter(), e))
    {
        args.push(format!("--effort={e}"));
    }
    if let Some(mode) = s.mode.as_deref().filter(|m| !m.is_empty() && *m != "default") {
        args.push(format!("--mode={mode}"));
        if mode == "auto" { args.push("--dangerously-skip-permissions".into()); }
    }
    if let Some(r) = resume { args.push(format!("--conversation={r}")); }
    args
}

fn login_required(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    ["not logged in", "log in", "logged out", "sign in", "signed out"].iter().any(|p| text.contains(p))
        || text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| matches!(w, "login" | "unauthenticated" | "unauthorized"))
}

fn startup_error(stderr: Option<String>) -> String {
    if stderr.as_deref().is_some_and(login_required) { "agy_login_required" } else { "transport_closed" }.into()
}

fn parse_agy_models(output: &str) -> Vec<ModelOption> {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    output.lines().filter_map(|line| {
        let mut row = line.rsplit('\r').next()?.trim();
        while let Some(csi) = row.strip_prefix("\x1b[") {
            row = csi[csi.find(|c: char| ('@'..='~').contains(&c))? + 1..].trim_start();
        }
        let (id, name) = row.split_once(char::is_whitespace).unwrap_or((row, ""));
        if !id.bytes().next().is_some_and(alnum) || !id.bytes().all(|b| alnum(b) || b"._-".contains(&b)) {
            return None;
        }
        let name = name.trim();
        Some(ModelOption {
            id: id.into(), display_name: if name.is_empty() { id } else { name }.into(),
            description: None, default_effort: None, service_tiers: vec![], is_default: false,
            supported_efforts: if encodes_effort(id) { vec![] } else { FLAG_EFFORTS.map(String::from).into() },
        })
    }).collect()
}

pub(super) struct AntigravityManager {
    bin: PathBuf,
    models: RwLock<Vec<ModelOption>>,
    acp: Mutex<HashMap<String, AcpSession>>,
}

impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self { bin, acp: Mutex::default(), models: RwLock::new(parse_agy_models(DEFAULT_MODELS)) }
    }

    pub(super) fn bin(&self) -> &Path { &self.bin }

    async fn resolve_bin(&self) -> Option<PathBuf> {
        let bin = self.bin.clone();
        tokio::task::spawn_blocking(move || cli_binary(&bin)).await.ok().flatten()
    }

    pub(super) async fn probe(&self, home: Option<PathBuf>) -> ProviderCapabilities {
        let (names, entries) = command_catalog(Provider::Antigravity, home, Vec::new()).await;
        let mut cap = if let Some(bin) = self.resolve_bin().await {
            let mut cmd = cli_command(&bin);
            cmd.arg("models").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
            let mut c = capability(Provider::Antigravity, HarnessSurface::AgyStreamJson);
            c.models_stale = true;
            if let Ok(Ok(out)) = timeout(CLI_PROBE_TIMEOUT, cmd.output()).await && out.status.success() {
                let models = parse_agy_models(&String::from_utf8_lossy(&out.stdout));
                if !models.is_empty() {
                    *self.models.write().unwrap_or_else(|e| e.into_inner()) = models;
                    c.models_stale = false;
                }
            }
            c.models = self.models.read().unwrap_or_else(|e| e.into_inner()).clone();
            c.permission_modes = MODES.map(String::from).into();
            c.supports_live_settings = false;
            c
        } else {
            let mut c = unavailable(capability(Provider::Antigravity, HarnessSurface::NativeFocusOnly), "cli_missing".into());
            c.install_hint = Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.".into());
            c
        };
        cap.slash_command_entries = entries;
        cap.slash_commands = names;
        cap
    }

    async fn command(
        &self, m: &HarnessManager, cwd: Option<&str>, resume: Option<&str>, s: &AntigravitySettings,
    ) -> Result<Command> {
        let mut cmd = cli_command(&self.resolve_bin().await.ok_or("cli_missing")?);
        for k in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GENAI_USE_VERTEXAI"] { cmd.env_remove(k); }
        if resume.is_some_and(|id| !valid_resume_id(id)) { return Err("invalid_resume_id".into()); }
        let settings = ProviderSettings::Antigravity(s.clone());
        validate_settings(&settings)?;
        m.authorize_settings(None, &settings)?;
        if let Some(cwd) = cwd { cmd.current_dir(cwd); }
        Ok(cmd)
    }

    async fn uses_acp_async(home: Option<&Path>, resume: Option<&str>) -> bool {
        let Some(h) = home else { return false };
        if let Some(v) = acp_cache_get(h, resume) { return v; }
        let (hp, rp) = (h.to_path_buf(), resume.map(str::to_owned));
        tokio::task::spawn_blocking(move || {
            let v = uses_acp_uncached(&hp, rp.as_deref());
            acp_cache_put(hp, rp, v);
            v
        }).await.unwrap_or(false)
    }

    pub(super) async fn launch(
        &self, m: &HarnessManager, id: &str, cwd: Option<&str>, resume: Option<&str>, s: &AntigravitySettings,
    ) -> Result<()> {
        let mut cmd = self.command(m, cwd, resume, s).await?;
        let home = m.inner.workspace_home.as_deref();
        if Self::uses_acp_async(home, resume).await {
            cmd.args(["acp", "--stdio", "--app-data-dir", "antigravity"]);
            let (tid, mut stream) = (id.to_owned(), AcpStream::default());
            let pipe = Pipe::spawn(cmd, m, PipeOwner::Antigravity(id), move |m, p, v| {
                acp_frame(m, p, &tid, v, &mut stream)
            })?;
            let cwd = cwd.or_else(|| home.and_then(Path::to_str)).unwrap_or("/");
            if let Err(err) = self.start_or_resume_acp(m, &pipe, id, resume, cwd, s).await {
                self.disconnected(&pipe);
                pipe.close().await;
                return Err(if err == "transport_closed" { startup_error(pipe.stderr_tail()) } else { err });
            }
            return Ok(());
        }
        self.launch_stream(m, id, cmd, resume, s).await
    }

    async fn launch_stream(
        &self, m: &HarnessManager, id: &str, mut cmd: Command, resume: Option<&str>, s: &AntigravitySettings,
    ) -> Result<()> {
        cmd.args(["--input-format", "stream-json", "--output-format", "stream-json"]).args(setting_args(s, resume));
        let (tid, (ready, started)) = (id.to_owned(), oneshot::channel());
        let (mut ready, mut stream) = (Some(ready), StreamState::default());
        let pipe = Pipe::spawn(cmd, m, PipeOwner::Antigravity(id), move |m, p, v| {
            frame(m, p, &tid, &v, &mut stream);
            if v["event"] == "init" && let Some(tx) = ready.take() { let _ = tx.send(()); }
        })?;
        let mut stopped = pipe.stop.subscribe();
        let came_up = timeout(STARTUP_GRACE, async {
            tokio::select! {
                biased;
                _ = stopped.wait_for(|stop| *stop) => false,
                init = started => init.is_ok(),
            }
        }).await;
        if came_up == Ok(false) {
            pipe.close().await;
            return Err(startup_error(pipe.stderr_tail()));
        }
        Ok(())
    }

    async fn start_or_resume_acp(
        &self, m: &HarnessManager, p: &Pipe, id: &str, resume: Option<&str>, cwd: &str,
        settings: &AntigravitySettings,
    ) -> Result<()> {
        let init = acp_rpc(p, "initialize", json!({"protocolVersion":1,"clientCapabilities":{},
            "clientInfo":{"name":"nocap","version":env!("CARGO_PKG_VERSION")}})).await?;
        let mut params = json!({"cwd":cwd,"mcpServers":[]});
        let method = if let Some(sid) = resume { params["sessionId"] = json!(sid); "session/resume" } else { "session/new" };
        let reply = acp_rpc(p, method, params).await?;
        if resume.is_some_and(|want| reply["sessionId"] != want) { return Err("agy_session_mismatch".into()); }
        let sid = reply["sessionId"].as_str().filter(|s| valid_resume_id(s)).ok_or("agy_acp_invalid_response")?;
        {
            let mut sessions = lock(&self.acp);
            if !p.alive() { return Err("transport_closed".into()); }
            sessions.insert(p.generation.clone(), AcpSession {
                sid: sid.into(),
                supports_images: init["agentCapabilities"]["promptCapabilities"]["image"] == true,
                supports_audio: init["agentCapabilities"]["promptCapabilities"]["audio"] == true,
                prompt: None,
                queued_steer: None,
                options: reply["configOptions"].clone(),
            });
        }
        if !m.bind(id, p, Some(sid.into())) { return Err("thread_not_found".into()); }
        let mut model = string(&reply["models"], "currentModelId");
        for (config, value) in acp_values(settings, &reply["configOptions"]) {
            // Read again for each option: a new model can bring other thought levels.
            let options = self.acp_options(p);
            let Some(value) = value.and_then(|v| offered_value(&options, config, v)) else { continue };
            match self.set_acp_option(p, sid, config, value).await {
                Ok(res) if config == "model" => {
                    model = array(&res["configOptions"])
                        .find(|o| o["id"] == "model")
                        .and_then(|o| string(o, "currentValue"))
                        .or_else(|| Some(value.to_owned()));
                }
                Err(e) if config == "mode" => return Err(e),
                _ => {}
            }
        }
        if let Some(model) = model { m.modify_summary(id, |t| t.model = Some(model)); }
        if !p.alive() { return Err("transport_closed".into()); }
        Ok(())
    }

    pub(super) fn disconnected(&self, p: &Pipe) { lock(&self.acp).remove(&p.generation); }
    pub(super) fn is_acp(&self, p: &Pipe) -> bool { lock(&self.acp).contains_key(&p.generation) }
    pub(super) fn acp_capabilities(&self, p: &Pipe) -> (bool, bool) {
        lock(&self.acp)
            .get(&p.generation)
            .map(|s| (s.supports_images, s.supports_audio))
            .unwrap_or((false, false))
    }

    fn acp_options(&self, p: &Pipe) -> Value { lock(&self.acp).get(&p.generation).map(|s| s.options.clone()).unwrap_or_default() }

    async fn set_acp_option(&self, p: &Pipe, sid: &str, key: &str, value: &str) -> Result<Value> {
        let res = acp_rpc(p, "session/set_config_option", json!({"sessionId":sid,"configId":key,"value":value})).await?;
        if res["configOptions"].is_array() && let Some(s) = lock(&self.acp).get_mut(&p.generation) {
            s.options = res["configOptions"].clone();
        }
        Ok(res)
    }

    pub(super) async fn apply_acp_settings(
        &self, p: &Pipe, old: &AntigravitySettings, new: &AntigravitySettings,
    ) -> Result<()> {
        let (sid, options) = lock(&self.acp)
            .get(&p.generation)
            .map(|s| (s.sid.clone(), s.options.clone()))
            .ok_or("not_acp")?;
        for ((key, value), (_, prev)) in acp_values(new, &options).into_iter().zip(acp_values(old, &options)) {
            if value == prev && !(key == "thought_level" && value.is_some() && old.model != new.model) {
                continue;
            }
            let options = self.acp_options(p);
            let value = match value {
                Some(level) if key == "thought_level" => match offered_value(&options, key, level) {
                    Some(level) => level,
                    None => continue,
                },
                Some(value) => value,
                None if key == "mode" => "default",
                None => array(&options).find(|o| o["id"] == key).and_then(|o| o["currentValue"].as_str()).ok_or("agy_acp_default_unknown")?,
            };
            self.set_acp_option(p, &sid, key, value).await?;
        }
        Ok(())
    }

    pub(super) async fn send_acp_turn_blocks(&self, p: &Pipe, turn: &str, blocks: Vec<Value>) -> Result<()> {
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation).ok_or("transport_closed")?;
            if s.prompt.is_some() { return Err("turn_active".into()); }
            s.prompt_blocks(p, turn, blocks)?
        };
        p.written(ack).await
    }

    pub(super) async fn steer_acp_turn(
        &self, m: &HarnessManager, id: &str, p: &Pipe, turn: &str, input: &str,
    ) -> Result<()> {
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation).ok_or("transport_closed")?;
            if !s.prompt.as_ref().is_some_and(|(_, active)| active == turn) { return Err("turn_mismatch".into()); }
            let denials = m.withdraw_steer_approvals(id, turn)?;
            m.publish_event(id, Some(turn), HarnessManager::steer_item(turn, input));
            match &mut s.queued_steer {
                Some(q) => { q.push_str("\n\n"); q.push_str(input); }
                None => s.queued_steer = Some(input.into()),
            }
            denials.into_iter().try_for_each(|d| p.enqueue(d).map(drop)).and_then(|_| p.enqueue(s.cancel()))
        };
        let sent = send_ack(p, ack).await;
        if sent.is_err() { p.close().await; }
        sent
    }

    pub(super) async fn cancel_acp(&self, p: &Pipe) -> Option<Result<()>> {
        let ack = {
            let mut sessions = lock(&self.acp);
            let s = sessions.get_mut(&p.generation)?;
            s.queued_steer = None;
            p.enqueue(s.cancel())
        };
        Some(send_ack(p, ack).await)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn steer_stream_turn(
        &self, m: &HarnessManager, id: &str, p: &Pipe, turn: &str, input: &str,
        cwd: Option<&str>, settings: &AntigravitySettings,
    ) -> Result<()> {
        let (mut accepted, mut resume, mut prompt) = (false, None, input.to_owned());
        m.publish(id, Some(turn), |r| {
            let thread = &r.state.snapshot.thread;
            if r.generation != p.generation || thread.active_turn_id.as_deref() != Some(turn) { return None; }
            accepted = true;
            resume = thread.native_resume_id.clone();
            if resume.is_some() {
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
        if !accepted { return Err("turn_mismatch".into()); }
        let msg = json!({"event":"user","message":{"content":prompt}});
        let sent = async {
            if let Some(native) = resume.as_deref() {
                p.close().await;
                let cmd = self.command(m, cwd, Some(native), settings).await?;
                self.launch_stream(m, id, cmd, Some(native), settings).await?;
                m.pipe(id)?.send(msg).await
            } else {
                p.send(msg).await
            }
        }.await;
        if let Err(e) = &sent { m.finish_failed(id, turn, e); }
        sent
    }
}

#[derive(Default)]
pub(super) struct StreamTurn {
    salt: u64,
    queued: VecDeque<String>,
}

struct AcpSession {
    sid: String,
    supports_images: bool,
    supports_audio: bool,
    prompt: Option<(u64, String)>,
    queued_steer: Option<String>,
    options: Value,
}

impl AcpSession {
    fn prompt(&mut self, p: &Pipe, turn: &str, text: &str) -> Result<oneshot::Receiver<Result<()>>> {
        self.prompt_blocks(p, turn, vec![json!({"type":"text","text":text})])
    }

    fn prompt_blocks(&mut self, p: &Pipe, turn: &str, blocks: Vec<Value>) -> Result<oneshot::Receiver<Result<()>>> {
        if !self.supports_images && blocks.iter().any(|b| b["type"] == "image") {
            return Err("attachments_unsupported".into());
        }
        if !self.supports_audio && blocks.iter().any(|b| b["type"] == "audio") {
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

async fn send_ack(p: &Pipe, ack: Result<oneshot::Receiver<Result<()>>>) -> Result<()> { p.written(ack?).await }

fn spawn_send(p: &Arc<Pipe>, msg: Value) {
    let p = p.clone();
    tokio::spawn(async move { let _ = p.send(msg).await; });
}

async fn acp_rpc(p: &Pipe, method: &str, params: Value) -> Result<Value> {
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    p.rpc(id.to_string(), json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await
}

fn acp_error(error: &Value) -> String {
    let msg = error["message"].as_str().unwrap_or_default();
    let auth = msg.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| matches!(w, "auth" | "oauth" | "authentication" | "authenticate" | "authorization"));
    if error["code"] == -32000 || login_required(msg) || auth {
        "agy_login_required".into()
    } else if msg.is_empty() {
        error["code"].as_i64().map_or_else(|| "agy_acp_error".into(), |n| format!("agy_acp_error_{n}"))
    } else {
        clip(msg, 240)
    }
}

fn offers(options: &Value, key: &str, value: &str) -> bool {
    array(options).filter(|o| o["id"] == key).flat_map(|o| array(&o["options"])).any(|o| o["value"] == value)
}

fn acp_values<'a>(s: &'a AntigravitySettings, options: &Value) -> [(&'static str, Option<&'a str>); 3] {
    let (mut model, mut effort) = (s.model.as_deref(), s.effort.as_deref());
    if let Some((base, suffix)) = model.and_then(split_effort).filter(|(b, _)| offers(options, "model", b)) {
        (model, effort) = (Some(base), Some(suffix));
    }
    [("model", model), ("thought_level", effort), ("mode", s.mode.as_deref().filter(|v| !v.is_empty()))]
}
/// What to set option `key` to for `value`: a model only if offered, a thought level as close to it as the model allows.
fn offered_value<'a>(options: &'a Value, key: &str, value: &'a str) -> Option<&'a str> {
    match key {
        "thought_level" => {
            let levels: Vec<&str> = array(options).filter(|o| o["id"] == key).flat_map(|o| array(&o["options"])).filter_map(|o| o["value"].as_str()).collect();
            clamp_effort(levels.iter().copied(), value)
        }
        "model" => offers(options, key, value).then_some(value),
        _ => Some(value),
    }
}
fn upsert(emit: &mut impl FnMut(Payload), item: ChatItem) { emit(Payload::ItemUpserted { item }); }
fn tool_args(tool: &Value) -> &Value { if tool["args"].is_object() { &tool["args"] } else { &tool["rawInput"] } }
fn cap_str(s: &str, max: usize) -> &str { &s[..s.floor_char_boundary(max)] }
fn param<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a str> { keys.iter().find_map(|k| params[*k].as_str()) }

#[derive(Default)]
struct AcpStream {
    segment: usize,
    message: Option<ChatItem>,
    thought: Option<ChatItem>,
    tools: HashMap<String, Value>,
    context_window: Option<u64>,
}

impl AcpStream {
    fn close_segment(&mut self, emit: &mut impl FnMut(Payload)) {
        for mut i in [self.message.take(), self.thought.take()].into_iter().flatten() {
            i.status = Some("completed".into());
            upsert(emit, i);
        }
        self.segment += 1;
    }

    /// A steer cancels the prompt and with it the tools that still run. The CLI says so late or never.
    fn cut_tools(&mut self, turn: &str, emit: &mut impl FnMut(Payload)) {
        for (call, step) in self.tools.iter_mut().filter(|(_, step)| step["state"] == "in_progress") {
            step["state"] = json!("interrupted");
            let name = string(&step["tool_info"], "name");
            if matches!(name.as_deref(), Some("update_steps" | "update_focus")) { continue; }
            upsert(emit, tool_item(format!("{turn}:acp-tool:{call}"), turn, name, step, &step["tool_info"], Value::Null));
        }
    }

    #[optimize(speed)]
    fn update(&mut self, turn: &str, u: &Value, emit: &mut impl FnMut(Payload)) {
        match u["sessionUpdate"].as_str() {
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let Some(text) = u["content"]["text"].as_str().filter(|s| !s.is_empty()) else { return };
                let thought = kind == "agent_thought_chunk";
                let (slot, kind, suffix) = if thought {
                    (&mut self.thought, ChatItemKind::Reasoning, "thought")
                } else {
                    (&mut self.message, ChatItemKind::Message, "msg")
                };
                let i = slot.get_or_insert_with(|| {
                    let mut i = item(format!("{turn}:acp-{suffix}:{}", self.segment), Some(turn), kind, Value::Null);
                    i.status = Some("in_progress".into());
                    upsert(emit, i.clone());
                    i
                });
                i.text.push_str(text);
                // Closed, it keeps the time of its last words.
                i.timestamp = now();
                emit(if thought {
                    Payload::ReasoningDelta { item_id: i.id.clone(), delta: text.into() }
                } else {
                    Payload::TextDelta { item_id: i.id.clone(), delta: text.into() }
                });
            }
            Some("tool_call" | "tool_call_update") => self.tool_update(turn, u, emit),
            Some("plan") if u["entries"].is_array() => plan_card(
                turn,
                array(&u["entries"]).filter_map(|e| Some(PlanStep { step: string(e, "content")?, status: string(e, "status").unwrap_or_default() })).collect(),
                u, emit,
            ),
            Some("usage_update") => if let Some(total) = u["used"].as_u64() {
                self.context_window = u["size"].as_u64().or(self.context_window);
                let mut c = usage(&Value::Null);
                (c.total_tokens, c.model_context_window) = (total, self.context_window);
                emit(Payload::TokenUsageUpdated { usage: c });
            },
            _ => {}
        }
    }

    fn tool_update(&mut self, turn: &str, u: &Value, emit: &mut impl FnMut(Payload)) {
        let Some(call) = u["toolCallId"].as_str() else { return };
        if !self.tools.contains_key(call) { self.close_segment(emit); }
        let step = self.tools.entry(call.into()).or_insert_with(|| json!({"state":"in_progress","tool_info":{}}));
        if let Some(st) = u["status"].as_str() {
            step["state"] = json!(match st {
                "completed" => "completed",
                "failed" | "error" | "cancelled" if step["state"] == "interrupted" => "interrupted",
                "failed" | "error" | "cancelled" => "failed",
                _ => "in_progress",
            });
        }
        if u["title"].is_string() { step["title"] = u["title"].clone(); }
        let info = &mut step["tool_info"];
        if u["name"].is_string() { info["name"] = u["name"].clone(); }
        if tool_args(u).is_object() { info["parameters"] = tool_args(u).clone(); }
        if let Some(out) = u["rawOutput"]["output"].as_str().or(u["rawOutput"].as_str()) {
            info["output"] = json!(cap_str(out, OUTPUT_CAP));
        } else if let Some(content) = u["content"].as_array() {
            let mut out = String::new();
            for t in content.iter().filter_map(|b| b["content"]["text"].as_str().or(b["text"].as_str())) {
                let rem = OUTPUT_CAP.saturating_sub(out.len());
                if rem == 0 { break; }
                out.push_str(cap_str(t, rem));
            }
            info["output"] = json!(out);
        }
        if matches!(info["name"].as_str(), Some("update_steps" | "update_focus")) { return tool_step(turn, turn, step, emit); }
        let name = string(&step["tool_info"], "name");
        upsert(emit, tool_item(format!("{turn}:acp-tool:{call}"), turn, name, step, &step["tool_info"], Value::Null));
    }
}

#[optimize(speed)]
fn acp_frame(m: &HarnessManager, p: &Arc<Pipe>, id: &str, frame: Value, stream: &mut AcpStream) {
    let sessions = &m.inner.antigravity.acp;
    let Some(method) = frame.get("method") else {
        let Some(rpc_id) = frame["id"].as_u64() else { return };
        let result = if frame["error"].is_object() { Err(acp_error(&frame["error"])) }
            else { frame.get("result").ok_or_else(|| "agy_acp_invalid_response".into()) };
        let response = lock(sessions).get_mut(&p.generation).and_then(|s| {
            let (_, turn) = s.prompt.take_if(|(active, _)| *active == rpc_id)?;
            let next = s.queued_steer.take().filter(|_| result.is_ok()).map(|input| s.prompt(p, &turn, &input));
            Some((turn, next))
        });
        let Some((turn, next)) = response else { return p.reply(&rpc_id.to_string(), result.cloned(), m); };
        if result.is_err() && (usage_limit_error(&frame["error"]) || usage_limit_error(&frame["error"]["data"])) {
            p.report_login_limit();
        }
        stream.close_segment(&mut |ev| m.publish_event(id, Some(&turn), ev));
        if let Ok(value) = result && value["usage"].is_object() {
            let mut c = usage(&value["usage"]);
            c.model_context_window = stream.context_window;
            m.publish_event(id, Some(&turn), Payload::TokenUsageUpdated { usage: c });
        }
        if let Some(ack) = next {
            stream.cut_tools(&turn, &mut |ev| m.publish_event(id, Some(&turn), ev));
            let (m, id, p) = (m.clone(), id.to_owned(), p.clone());
            tokio::spawn(async move {
                if let Err(e) = send_ack(&p, ack).await { m.finish_failed(&id, &turn, &e); p.close().await; }
            });
            return;
        }
        let (status, error) = match result {
            Ok(v) if v["stopReason"] == "cancelled"
                || m.threads().get(id).is_some_and(|r| r.state.snapshot.thread.status == ThreadRunStatus::Stopping) => ("interrupted", None),
            Ok(_) => ("completed", None),
            Err(error) => ("failed", Some(error)),
        };
        *stream = AcpStream::default();
        return m.finish(id, &turn, status, error);
    };
    let params = &frame["params"];
    let sessions = lock(sessions);
    // While a steer waits for the prompt to end, the only news that counts is a tool that got done.
    let ended = params["update"]["status"] == "completed" && params["update"]["toolCallId"].as_str().is_some_and(|call| stream.tools.contains_key(call));
    let turn = sessions.get(&p.generation)
        .filter(|s| params["sessionId"] == s.sid && (s.queued_steer.is_none() || ended))
        .and_then(|s| s.prompt.as_ref().map(|(_, turn)| turn.clone()));
    match (method.as_str(), frame.get("id"), turn) {
        (Some("session/update"), None, Some(turn)) => stream.update(&turn, &params["update"], &mut |ev| m.publish_event(id, Some(&turn), ev)),
        (Some("session/request_permission"), Some(key), Some(turn)) => acp_permission(m, p, id, &turn, key.clone(), params),
        (_, Some(key), _) => spawn_send(p, if method == "session/request_permission" {
            json!({"jsonrpc":"2.0","id":key,"result":{"outcome":{"outcome":"cancelled"}}})
        } else {
            json!({"jsonrpc":"2.0","id":key,"error":{"code":-32601,"message":"Unsupported request"}})
        }),
        _ => {}
    }
}

fn acp_permission(m: &HarnessManager, p: &Arc<Pipe>, id: &str, turn: &str, key: Value, params: &Value) {
    let allow = |k| array(&params["options"]).filter(|o| o["kind"] == k).find_map(|o| string(o, "optionId"));
    let auto = m.threads().get(id).is_some_and(|r| {
        matches!(r.state.snapshot.thread.settings, ProviderSettings::Antigravity(ref s) if s.mode.as_deref() == Some("auto"))
    });
    if auto && let Some(opt) = allow("allow_once").or_else(|| allow("allow_always")) {
        return spawn_send(p, json!({"jsonrpc":"2.0","id":key,"result":{"outcome":{"outcome":"selected","optionId":opt}}}));
    }
    let tool = &params["toolCall"];
    let name = tool["name"].as_str().unwrap_or("Tool");
    let mut a = request(id, Some(turn.into()), Provider::Antigravity, ApprovalKind::ToolUse, tool["title"].as_str().unwrap_or(name));
    let args = tool_args(tool);
    a.item_id = string(tool, "toolCallId").map(|call| format!("{turn}:acp-tool:{call}"));
    (a.tool_name, a.tool_input, a.command, a.cwd) =
        (Some(name.into()), Some(args.clone()), param(args, &["CommandLine", "command"]).map(str::to_owned), string(args, "Cwd"));
    a.options = array(&params["options"]).filter_map(|o| {
        let id = string(o, "optionId")?;
        let label = string(o, "name").unwrap_or_else(|| id.clone());
        let style = match o["kind"].as_str() { Some("allow_once") => "primary", Some(k) if k.starts_with("reject_") => "danger", _ => "secondary" };
        Some(ApprovalOption { id, label, style: style.into() })
    }).collect();
    let options: Vec<_> = a.options.iter().map(|o| o.id.clone()).collect();
    m.approval(p, key.clone(), a, APPROVAL_TIMEOUT, move |decision| {
        let outcome = match decision {
            Some(d) if d.revision.is_some() && options.contains(&d.decision) => json!({"outcome":"selected","optionId":d.decision}),
            _ => json!({"outcome":"cancelled"}),
        };
        json!({"jsonrpc":"2.0","id":key,"result":{"outcome":outcome}})
    });
}

#[derive(Default)]
struct StreamState {
    run: String,
    messages: Vec<(String, String)>,
    asides: HashMap<String, String>,
}

#[optimize(speed)]
fn frame(m: &HarnessManager, p: &Pipe, id: &str, v: &Value, stream: &mut StreamState) {
    if v["event"] == "init" {
        if m.bind(id, p, string(v, "conversation_id")) && let Some(model) = string(&v["init"], "model") {
            m.modify_summary(id, |s| s.model = Some(model));
        }
        return;
    }
    let (turn, salt) = {
        let threads = m.threads();
        let Some(r) = threads.get(id).filter(|r| r.generation == p.generation) else { return };
        let Some(turn) = r.state.snapshot.thread.active_turn_id.as_deref() else { return };
        (turn.to_owned(), r.agy_stream.salt)
    };
    let run: Cow<'_, str> = if salt == 0 { Cow::Borrowed(&turn) } else { Cow::Owned(format!("{turn}:run{salt}")) };
    stream.payloads(&turn, &run, v, &mut |payload| {
        let reached = match &payload {
            Payload::TurnCompleted { status, .. } if status == "failed" =>
                usage_limit_error(&v["result"]["error"]) || usage_limit_error(&v["result"]["finished_reason"]),
            Payload::ItemUpserted { item } if item.kind == ChatItemKind::Error && v["step_update"]["step_type"] == "error_message" =>
                usage_limit_error(&v["step_update"]["error"]) || usage_limit_message(&item.text),
            _ => false,
        };
        if reached { p.report_login_limit(); }
        m.publish(id, Some(&turn), |r| {
            if r.generation != p.generation || r.state.snapshot.thread.active_turn_id.as_deref() != Some(&turn) { return None; }
            if matches!(payload, Payload::TurnCompleted { .. }) && r.agy_stream.queued.pop_front().is_some() {
                r.agy_stream.salt += 1;
                return None;
            }
            Some(payload)
        });
    });
}

fn edit_hunk(diff: &mut String, old: &str, new: &str, line: usize, new_line: usize) {
    use std::fmt::Write;
    let (oc, nc) = (old.lines().count(), new.lines().count());
    let (os, ns) = (if oc == 0 { line.saturating_sub(1) } else { line }, if nc == 0 { new_line.saturating_sub(1) } else { new_line });
    writeln!(diff, "@@ -{os},{oc} +{ns},{nc} @@").unwrap();
    for (prefix, text) in [('-', old), ('+', new)] {
        for row in text.split_inclusive('\n') {
            diff.push(prefix); diff.push_str(row);
            if !row.ends_with('\n') { diff.push_str("\n\\ No newline at end of file\n"); }
        }
    }
}

fn file_diff(path: &str, params: &Value) -> Option<String> {
    let path = path.trim_start_matches('/');
    if let Some(content) = param(params, &["Content", "CodeContent"]) {
        let mut diff = format!("--- /dev/null\n+++ b/{path}\n");
        edit_hunk(&mut diff, "", content, 1, 1);
        return Some(diff);
    }
    let chunks = params["ReplacementChunks"].as_array().map_or(std::slice::from_ref(params), Vec::as_slice);
    let mut edits: Vec<_> = chunks.iter().map(|c| Some((
        c["StartLine"].as_u64().and_then(|n| usize::try_from(n).ok()),
        param(c, &["Target", "TargetContent"])?,
        param(c, &["Replacement", "ReplacementContent"])?,
    ))).collect::<Option<_>>()?;
    if edits.is_empty() { return None; }
    edits.sort_by_key(|(line, _, _)| *line);
    let (mut diff, mut old_end, mut new_end) = (format!("--- a/{path}\n+++ b/{path}\n"), 1usize, 1usize);
    for (line, old, new) in edits {
        let line = line.unwrap_or(old_end).max(old_end);
        let new_line = new_end.saturating_add(line - old_end);
        edit_hunk(&mut diff, old, new, line, new_line);
        (old_end, new_end) = (line.saturating_add(old.lines().count()), new_line.saturating_add(new.lines().count()));
    }
    Some(diff)
}

fn tool_details(i: &mut ChatItem, info: &Value) {
    let params = &info["parameters"];
    i.text = cap_str(info["output"].as_str().unwrap_or_default(), OUTPUT_CAP).to_owned();
    let path = param(params, &["Path", "TargetFile", "path", "AbsolutePath", "DirectoryPath"]);
    match i.tool_name.as_deref() {
        Some("run_command") => {
            (i.kind, i.command, i.title, i.cwd) = (
                ChatItemKind::Command, param(params, &["CommandLine", "command"]).map(str::to_owned),
                string(params, "toolSummary"), string(params, "Cwd"),
            );
        }
        Some("edit_file" | "replace_file_content" | "multi_replace_file_content" | "write_file" | "write_to_file") => {
            (i.kind, i.title, i.diff) = (ChatItemKind::FileChange, path.map(str::to_owned), path.and_then(|p| file_diff(p, params)));
        }
        _ => i.title = path.map(|p| match (params["StartLine"].as_u64(), params["EndLine"].as_u64()) {
            (Some(s), Some(e)) => format!("{p}#L{s}-{e}"),
            (Some(s), None) => format!("{p}#L{s}"),
            _ => p.into(),
        }).or_else(|| param(params, &["query", "Query", "Pattern", "Url", "URL", "toolSummary"]).map(str::to_owned)),
    }
}

fn tool_item(id: String, turn: &str, name: Option<String>, step: &Value, info: &Value, metadata: Value) -> ChatItem {
    let mut i = item(id, Some(turn), ChatItemKind::ToolCall, metadata);
    (i.tool_name, i.status) = (name, string(step, "state"));
    tool_details(&mut i, info);
    if i.title.is_none() { i.title = string(step, "title"); }
    let failed = i.status.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("error") || s == "failed");
    if failed || !info["error"].is_null() {
        (i.diff, i.status) = (None, Some("failed".into()));
        if let Some(msg) = info["error"]["message"].as_str().filter(|m| !m.is_empty()) {
            if !i.text.is_empty() && !i.text.ends_with('\n') { i.text.push('\n'); }
            i.text.push_str(msg);
        }
    }
    i
}

fn plan_card(turn: &str, steps: Vec<PlanStep>, metadata: &Value, emit: &mut impl FnMut(Payload)) {
    emit(Payload::PlanUpdated { explanation: None, steps: steps.clone() });
    let mut i = item(format!("plan:{turn}"), Some(turn), ChatItemKind::Plan, metadata.clone());
    (i.title, i.status, i.plan_steps) = (Some("Plan".into()), Some("in_progress".into()), steps);
    upsert(emit, i);
}

fn tool_step(turn: &str, run: &str, step: &Value, emit: &mut impl FnMut(Payload)) {
    let (info, params) = (&step["tool_info"], &step["tool_info"]["parameters"]);
    let name = string(info, "name").or_else(|| string(step, "tool_name"));
    match name.as_deref() {
        Some("update_steps") => {
            // The list can come as JSON text.
            let parsed = params["steps"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
            let steps = parsed.as_ref().unwrap_or(&params["steps"]);
            if steps.is_array() {
                let steps = array(steps)
                    .filter_map(|s| Some(PlanStep { step: string(s, "title")?, status: string(s, "status").unwrap_or_default() }))
                    .collect();
                plan_card(turn, steps, step, emit);
            }
        }
        Some("update_focus") => if let Some(focus) = string(params, "focus").filter(|f| !f.trim().is_empty()) {
            let mut i = item(format!("{run}:focus"), Some(turn), ChatItemKind::Artifact, json!({"focus": true, "step_update": step}));
            (i.title, i.text, i.status) = (Some("focus".into()), focus, string(step, "state"));
            upsert(emit, i);
        },
        _ if name.is_some() || info.is_object() => {
            upsert(emit, tool_item(format!("{run}:{}:tool_info", step["step_index"]), turn, name, step, info, step.clone()));
        }
        _ => {}
    }
}

fn subagent_step(turn: &str, run: &str, step: &Value, emit: &mut impl FnMut(Payload)) {
    let (info, state) = (&step["subagent_info"], string(step, "state"));
    let text = |v: &Value, k| string(v, k).filter(|s| !s.is_empty());
    if let Some(subs) = info["subagents"].as_array().filter(|s| !s.is_empty()) {
        for (idx, sub) in subs.iter().enumerate() {
            let mut i = item(format!("{run}:{}:subagent:{idx}", step["step_index"]), Some(turn), ChatItemKind::Subagent, sub.clone());
            i.tool_name = text(sub, "type_name");
            i.title = text(sub, "role").or_else(|| i.tool_name.clone());
            i.text = string(sub, "initial_prompt").unwrap_or_default();
            i.status = state.clone();
            upsert(emit, i);
        }
        return;
    }
    let (name, role) = (text(info, "name").or_else(|| text(step, "tool_name")), text(info, "role"));
    if name.is_some() || role.is_some() {
        let mut i = item(format!("{run}:{}:subagent_info", step["step_index"]), Some(turn), ChatItemKind::Subagent, step.clone());
        (i.tool_name, i.title, i.status) = (name, role, state);
        upsert(emit, i);
    }
}

impl StreamState {
    fn aside(&mut self, turn: &str, run: &str, step: &Value, error: bool, delta: Option<&str>, emit: &mut impl FnMut(Payload)) {
        let id = format!("{run}:{}:{}", step["step_index"], if error { "error" } else { "system" });
        let text = match delta {
            Some(d) => match self.asides.get_mut(&id) {
                Some(buf) => { buf.push_str(d); buf.clone() }
                None if !d.trim().is_empty() => { self.asides.insert(id.clone(), d.into()); d.into() }
                None => return,
            },
            None if error => match string(&step["error"], "message").or_else(|| string(step, "error")) {
                Some(t) if !t.trim().is_empty() => t,
                _ => return,
            },
            None => return,
        };
        let mut i = item(id, Some(turn), if error { ChatItemKind::Error } else { ChatItemKind::Artifact }, step.clone());
        i.text = text;
        if error { i.status = Some("failed".into()); } else { (i.role, i.status) = (ChatRole::System, string(step, "state")); }
        upsert(emit, i);
    }

    #[optimize(speed)]
    fn payloads(&mut self, turn: &str, run: &str, v: &Value, emit: &mut impl FnMut(Payload)) {
        if self.run != run {
            self.run.clear(); self.run.push_str(run);
            self.messages.clear(); self.asides.clear();
        }
        match v["event"].as_str() {
            Some("step_update") => {
                let step = &v["step_update"];
                let delta = step["text_delta"].as_str().filter(|d| !d.is_empty());
                let kind = match step["step_type"].as_str() {
                    Some(k @ ("agent_response" | "tool" | "subagent" | "error_message"
                        | "system_message" | "user_input" | "checkpoint" | "finish")) => k,
                    _ if step["tool_info"].is_object() => "tool",
                    _ if step["subagent_info"].is_object() => "subagent",
                    None => "agent_response",
                    Some(_) => "unknown",
                };
                match kind {
                    "agent_response" => if let Some(d) = delta {
                        let id = format!("{run}:{}:message", step["step_index"]);
                        if let Some((_, t)) = self.messages.last_mut().filter(|(k, _)| *k == id) {
                            t.push_str(d);
                        } else if let Some((_, t)) = self.messages.iter_mut().find(|(k, _)| *k == id) {
                            t.push_str(d);
                        } else {
                            self.messages.push((id.clone(), d.to_owned()));
                        }
                        emit(Payload::TextDelta { item_id: id, delta: d.to_owned() });
                    },
                    "tool" => tool_step(turn, run, step, emit),
                    "subagent" => subagent_step(turn, run, step, emit),
                    "error_message" | "system_message" => self.aside(turn, run, step, kind == "error_message", delta, emit),
                    _ => {}
                }
                if step["usage"].is_object() { emit(Payload::TokenUsageUpdated { usage: usage(&step["usage"]) }); }
            }
            Some("result") => {
                let result = &v["result"];
                for (idx, denied) in array(&result["denied_actions"]).enumerate() {
                    let action = string(denied, "action");
                    let mut i = item(format!("{run}:denied:{idx}"), Some(turn), ChatItemKind::ToolCall, denied.clone());
                    i.title = string(denied, "display_name").filter(|n| !n.is_empty()).or_else(|| action.clone());
                    (i.tool_name, i.status) = (action, Some("denied".into()));
                    i.text = "Required approval that headless print mode cannot prompt for (auto-denied).".into();
                    upsert(emit, i);
                }
                if let Some(text) = result["response"].as_str().filter(|s| !s.trim().is_empty()) {
                    let (id, body, meta) = self.messages.iter().rev()
                        .find(|(_, s)| s.trim().ends_with(text.trim()))
                        .map_or_else(
                            || (format!("{run}:final:message"), text.to_owned(), result.clone()),
                            |(id, s)| (id.clone(), s.clone(), Value::Null),
                        );
                    let mut i = item(id, Some(turn), ChatItemKind::Message, meta);
                    (i.text, i.status) = (body, Some("completed".into()));
                    upsert(emit, i);
                }
                if result["usage"].is_object() { emit(Payload::TokenUsageUpdated { usage: usage(&result["usage"]) }); }
                let error = result.get("error").filter(|e| !e.is_null()).map(|e| {
                    e.as_str().or(e["message"].as_str()).map(str::to_owned).unwrap_or_else(|| e.to_string())
                });
                let eq = |k: &str, v: &str| result[k].as_str().is_some_and(|s| s.eq_ignore_ascii_case(v));
                let (status, error) = if eq("finished_reason", "interrupted") { ("interrupted", error) }
                    else if eq("finished_reason", "print_timeout") { ("failed", Some("request_timeout".into())) }
                    else if eq("finished_reason", "error") { ("failed", error) }
                    else if ["success", "ok", "completed"].iter().any(|v| eq("status", v)) { ("completed", error) }
                    else if ["canceled", "cancelled", "interrupted"].iter().any(|v| eq("status", v)) { ("interrupted", error) }
                    else { ("failed", error) };
                emit(Payload::TurnCompleted { turn_id: turn.into(), status: status.into(), error });
                self.messages.clear();
                self.asides.clear();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(fields: Value) -> Value { json!({"event": "step_update", "step_update": fields}) }
    fn result(fields: Value) -> Value { json!({"event": "result", "result": fields}) }

    fn agy_settings(model: Option<&str>, effort: Option<&str>, mode: Option<&str>) -> AntigravitySettings {
        AntigravitySettings {
            model: model.map(String::from), effort: effort.map(String::from),
            mode: mode.map(String::from), api_credit_account_id: None,
        }
    }

    fn one_frame(frame: &Value) -> Vec<Payload> {
        let mut out = vec![];
        StreamState::default().payloads("turn", "turn", frame, &mut |p| out.push(p));
        out
    }

    fn rows(items: &[ChatItem]) -> Vec<(&str, ChatItemKind, &str)> {
        items.iter().map(|i| (i.id.as_str(), i.kind, i.text.as_str())).collect()
    }

    fn replay(frames: &[Value]) -> ThreadSnapshot {
        let snap = json!({
            "thread": {
                "thread_id": "t", "provider": Provider::Antigravity, "title": "",
                "status": ThreadRunStatus::Running, "active_turn_id": "turn",
                "settings": ProviderSettings::Antigravity(Default::default()),
                "epoch": "e", "last_seq": 0, "updated_at": now(),
            },
            "items": [], "pending_approvals": [], "epoch": "e", "seq": 0,
        });
        let mut state = OrderedThreadState::from_snapshot(serde_json::from_value(snap).unwrap());
        let mut stream = StreamState::default();
        for frame in frames {
            stream.payloads("turn", "turn", frame, &mut |payload| {
                let outcome = state.apply_event(HarnessEvent {
                    v: PROTOCOL_VERSION, epoch: "e".into(), seq: state.snapshot.seq + 1,
                    thread_id: "t".into(), provider: Provider::Antigravity, turn_id: Some("turn".into()),
                    item_id: None, timestamp: now(), payload,
                });
                assert_eq!(outcome, ApplyOutcome::Applied(1));
            });
        }
        state.snapshot
    }

    fn turn_frames() -> Vec<Value> {
        vec![
            json!({"event": "init", "conversation_id": "agy-native", "init": {"model": "gemini-4-neon-high"}}),
            step(json!({"state": "DONE", "step_index": 0, "step_type": "user_input"})),
            step(json!({"state": "ACTIVE", "step_index": 1, "step_type": "agent_response", "text_delta": "Looking "})),
            step(json!({"state": "ACTIVE", "step_index": 1, "step_type": "agent_response", "text_delta": "now"})),
            step(json!({"state": "DONE", "step_index": 1, "step_type": "agent_response", "text_delta": ""})),
            step(json!({"state": "DONE", "step_index": 2, "step_type": "tool", "tool_info": {"name": "read_file"}})),
            step(json!({"state": "DONE", "step_index": 3, "step_type": "agent_response", "text_delta": "Done"})),
            step(json!({"state": "DONE", "step_index": 4, "step_type": "finish"})),
            result(json!({"status": "success", "response": "Done"})),
        ]
    }

    #[test]
    fn parse_agy_models_discards_spinner_and_accepts_bare_ids() {
        let models = parse_agy_models(
            "Fetching available models...\r\n\x1b[2K⠏ Fetching...\r\x1b[2Kgemini-4-neon-high     Gemini 4 Neon (High)  \r\nClaude Header\ninvalid/id   Invalid\nclaude-opus-5-5-high  Claude Opus 5.5 (High)\nv1.2_test",
        );
        let got: Vec<_> = models.iter().map(|m| (m.id.as_str(), m.display_name.as_str())).collect();
        assert_eq!(got, [
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
            ("v1.2_test", "v1.2_test"),
        ]);
        assert_eq!(models.iter().map(|m| m.supported_efforts.len()).collect::<Vec<_>>(), [0, 0, FLAG_EFFORTS.len()]);
    }

    #[test]
    fn init_frame_publishes_no_item_and_a_turn_has_no_artifact() {
        let frames = turn_frames();
        assert!(one_frame(&frames[0]).is_empty());
        let items = replay(&frames).items;
        assert!(items.iter().all(|i| i.kind != ChatItemKind::Artifact && !i.id.starts_with("session:")));
        assert!(items.iter().all(|i| !i.text.is_empty() || i.tool_name.is_some()));
    }

    #[test]
    fn steps_route_by_step_type_and_only_agent_responses_reach_the_answer() {
        let snapshot = replay(&turn_frames());
        assert_eq!(rows(&snapshot.items), [
            ("turn:1:message", ChatItemKind::Message, "Looking now"),
            ("turn:2:tool_info", ChatItemKind::ToolCall, ""),
            ("turn:3:message", ChatItemKind::Message, "Done"),
        ]);
        assert_eq!(snapshot.thread.status, ThreadRunStatus::Idle);

        let items = replay(&[
            step(json!({"step_index": 1, "text_delta": "bare"})),
            step(json!({"step_index": 2, "tool_info": {"name": "list_dir"}})),
        ]).items;
        assert_eq!(rows(&items), [
            ("turn:1:message", ChatItemKind::Message, "bare"),
            ("turn:2:tool_info", ChatItemKind::ToolCall, ""),
        ]);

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
            assert!(one_frame(&step(fields.clone())).is_empty(), "{fields}");
        }
        assert_eq!(replay(&[step(json!({"step_type": "checkpoint", "usage": {"input_tokens": 7}}))]).token_usage.unwrap().input_tokens, 7);
    }

    #[test]
    fn error_and_system_messages_are_cards_beside_the_answer() {
        let snapshot = replay(&[
            step(json!({"step_index": 1, "step_type": "agent_response", "text_delta": "Trying"})),
            step(json!({"step_index": 2, "state": "ACTIVE", "step_type": "error_message", "text_delta": "quota "})),
            step(json!({"step_index": 2, "state": "DONE", "step_type": "error_message", "text_delta": "exceeded"})),
            step(json!({"step_index": 3, "state": "DONE", "step_type": "system_message", "text_delta": "Context compacted"})),
            step(json!({"step_index": 4, "step_type": "error_message", "error": {"message": "model overloaded"}})),
            result(json!({"status": "error", "finished_reason": "error", "error": {"message": "quota exceeded"}})),
        ]);
        let items = &snapshot.items;
        assert_eq!(rows(items), [
            ("turn:1:message", ChatItemKind::Message, "Trying"),
            ("turn:2:error", ChatItemKind::Error, "quota exceeded"),
            ("turn:3:system", ChatItemKind::Artifact, "Context compacted"),
            ("turn:4:error", ChatItemKind::Error, "model overloaded"),
        ]);
        assert_eq!((items[1].status.as_deref(), items[2].role, items[3].status.as_deref()), (Some("failed"), ChatRole::System, Some("failed")));
        assert_eq!((snapshot.thread.status, snapshot.thread.last_error.as_deref()), (ThreadRunStatus::Error, Some("quota exceeded")));
    }

    #[test]
    fn failed_edit_replaces_its_pending_diff() {
        let edit = |state: &str, error: Value| step(json!({
            "step_index": 1, "state": state, "step_type": "tool", "tool_info": {
                "name": "edit_file", "parameters": {"Path":"f", "Target":"old", "Replacement":"new"}, "error": error
            }
        }));
        let pending = edit("ACTIVE", Value::Null);
        assert!(replay(std::slice::from_ref(&pending)).items[0].diff.is_some());
        for failed in [edit("ERROR", Value::Null), edit("DONE", json!({"message":"refused"}))] {
            let items = replay(&[pending.clone(), failed]).items;
            assert_eq!((items.len(), items[0].status.as_deref(), items[0].diff.is_none()), (1, Some("failed"), true));
        }
    }

    #[test]
    fn a_failed_tool_says_why() {
        let tool = |index: u8, state: &str, info: Value| step(json!({"step_index": index, "state": state, "step_type": "tool", "tool_info": info}));
        let items = replay(&[
            tool(1, "DONE", json!({"name": "run_command", "parameters": {"CommandLine": "make"}, "output": "cc main.c", "error": {"message": "exit status 2"}})),
            tool(2, "DONE", json!({"name": "read_file", "parameters": {"Path": "gone.rs"}, "error": {"message": "no such file"}})),
            tool(3, "ERROR", json!({"name": "list_dir", "output": "partial\n"})),
            tool(4, "DONE", json!({"name": "list_dir", "output": "fine\n"})),
        ]).items;
        let seen: Vec<_> = items.iter().map(|i| (i.kind, i.status.as_deref(), i.text.as_str())).collect();
        assert_eq!(seen, [
            (ChatItemKind::Command, Some("failed"), "cc main.c\nexit status 2"),
            (ChatItemKind::ToolCall, Some("failed"), "no such file"),
            (ChatItemKind::ToolCall, Some("failed"), "partial\n"),
            (ChatItemKind::ToolCall, Some("DONE"), "fine\n"),
        ]);
        assert_eq!((items[0].command.as_deref(), items[1].title.as_deref()), (Some("make"), Some("gone.rs")));
    }

    #[test]
    fn update_steps_and_update_focus_are_one_live_card_each() {
        let call = |i: u8, state: &str, name: &str, params: Value| step(json!({"step_index": i, "state": state, "step_type": "tool", "tool_info": {"name": name, "parameters": params}}));
        let steps = |a: &str, b: &str| json!({"steps": [{"title": "Read the code", "status": a}, {"title": "Write the fix", "status": b}, {"status": "pending"}]});
        let frames = [
            step(json!({"step_index": 1, "state": "ACTIVE", "step_type": "tool", "tool_info": {"name": "update_steps"}})),
            call(1, "DONE", "update_steps", steps("in_progress", "pending")),
            step(json!({"step_index": 2, "state": "ACTIVE", "step_type": "tool", "tool_info": {"name": "update_focus"}})),
            call(2, "DONE", "update_focus", json!({"focus": "Reading the code"})),
            call(3, "DONE", "read_file", json!({"Path": "foo.rs"})),
            call(4, "DONE", "update_steps", json!({"steps": steps("completed", "in_progress")["steps"].to_string()})),
            call(5, "ACTIVE", "update_focus", json!({"focus": "Writing the fix"})),
        ];
        assert!(one_frame(&frames[0]).is_empty() && one_frame(&frames[2]).is_empty());
        assert!(matches!(&one_frame(&frames[1])[..],
            [Payload::PlanUpdated { explanation: None, steps }, Payload::ItemUpserted { item }]
                if steps.len() == 2 && item.kind == ChatItemKind::Plan && item.plan_steps == *steps));

        let snapshot = replay(&frames);
        let plan = [PlanStep { step: "Read the code".into(), status: "completed".into() }, PlanStep { step: "Write the fix".into(), status: "in_progress".into() }];
        assert_eq!(snapshot.latest_plan, plan);
        let items = &snapshot.items;
        assert_eq!(rows(items), [("plan:turn", ChatItemKind::Plan, ""), ("turn:focus", ChatItemKind::Artifact, "Writing the fix"), ("turn:3:tool_info", ChatItemKind::ToolCall, "")]);
        assert_eq!((&items[0].plan_steps[..], &items[0].metadata), (&plan[..], &frames[5]["step_update"]));
        assert_eq!((items[1].title.as_deref(), items[1].status.as_deref(), &items[1].metadata["focus"], &items[1].metadata["step_update"]),
            (Some("focus"), Some("ACTIVE"), &json!(true), &frames[6]["step_update"]));
    }

    #[test]
    fn a_subagent_step_is_one_card_per_subagent() {
        let subagents = json!([
            {"type_name": "browser_subagent", "role": "Researcher", "initial_prompt": "Find the docs",
                "conversation_id": "c-1", "log_uri": "file:///logs/1", "workspace_uris": ["file:///work"]},
            {"type_name": "code_subagent", "role": "", "initial_prompt": "Patch it", "conversation_id": "c-2"},
        ]);
        let spawn = |state: &str| step(json!({"step_index": 6, "state": state, "step_type": "subagent", "subagent_info": {"subagents": subagents}}));
        let items = replay(&[spawn("ACTIVE"), spawn("DONE"), step(json!({"step_index": 7, "state": "DONE", "subagent_info": {"name": "legacy", "role": "Helper"}}))]).items;
        assert!(items.iter().all(|i| i.kind == ChatItemKind::Subagent));
        let seen: Vec<_> = items.iter().map(|i| (i.id.as_str(), i.title.as_deref(), i.tool_name.as_deref(), i.text.as_str(), i.status.as_deref())).collect();
        assert_eq!(seen, [
            ("turn:6:subagent:0", Some("Researcher"), Some("browser_subagent"), "Find the docs", Some("DONE")),
            ("turn:6:subagent:1", Some("code_subagent"), Some("code_subagent"), "Patch it", Some("DONE")),
            ("turn:7:subagent_info", Some("Helper"), Some("legacy"), "", Some("DONE")),
        ]);
        assert_eq!(items[0].metadata, subagents[0]);
    }

    #[test]
    fn auto_denied_actions_are_visible_and_the_final_answer_is_kept() {
        let denied = json!([{"action": "run_command", "display_name": "Run `rm -rf build`"}, {"action": "write_to_file"}]);
        let snapshot = replay(&[
            step(json!({"step_index": 1, "step_type": "agent_response", "text_delta": "I could not run it."})),
            result(json!({"status": "success", "response": "I could not run it.", "denied_actions": denied})),
        ]);
        let items = &snapshot.items;
        let why = "Required approval that headless print mode cannot prompt for (auto-denied).";
        assert_eq!(rows(items), [("turn:1:message", ChatItemKind::Message, "I could not run it."), ("turn:denied:0", ChatItemKind::ToolCall, why), ("turn:denied:1", ChatItemKind::ToolCall, why)]);
        assert_eq!((items[1].title.as_deref(), items[1].tool_name.as_deref(), items[2].title.as_deref()), (Some("Run `rm -rf build`"), Some("run_command"), Some("write_to_file")));
        assert!(items[1..].iter().all(|i| i.status.as_deref() == Some("denied")) && snapshot.thread.status == ThreadRunStatus::Idle);
    }

    #[test]
    fn finished_reason_outranks_status() {
        for (fields, status, error) in [
            (json!({"status": "success"}), "completed", None),
            (json!({"status": "SUCCESS", "finished_reason": "interrupted"}), "interrupted", None),
            (json!({"status": "success", "finished_reason": "print_timeout"}), "failed", Some("request_timeout")),
            (json!({"status": "error", "finished_reason": "PRINT_TIMEOUT", "error": "deadline"}), "failed", Some("request_timeout")),
            (json!({"status": "success", "finished_reason": "error", "error": {"message": "boom"}}), "failed", Some("boom")),
            (json!({"status": "Cancelled"}), "interrupted", None),
            (json!({"status": "error", "error": "bad flag"}), "failed", Some("bad flag")),
            (json!({}), "failed", None),
        ] {
            let done = one_frame(&result(fields.clone()));
            assert!(matches!(&done[..], [Payload::TurnCompleted { turn_id, status: s, error: e }] if turn_id == "turn" && s == status && e.as_deref() == error), "{fields}: {done:?}");
        }
    }

    #[tokio::test]
    async fn failed_model_listing_retains_the_previous_list_for_retry() {
        let f = FakeAgy::new("echo 'gemini-fixture Test'".into());
        let agy = &f.m.inner.antigravity;
        let initial = agy.probe(None).await;
        assert_eq!(initial.models[0].id, "gemini-fixture");
        std::fs::write(f.home.join("agy"), "#!/bin/sh\nexit 1\n").unwrap();
        let cap = agy.probe(None).await;
        assert!(cap.available && cap.models_stale);
        assert_eq!(cap.models, initial.models);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn probe_lists_slash_commands_with_their_entries() {
        let cap = AntigravityManager::new("/nonexistent/agy".into()).probe(None).await;
        assert!(!cap.available && !cap.slash_commands.is_empty());
        for name in &cap.slash_commands {
            assert!(cap.slash_command_entries.iter().any(|e| &e.name == name && e.source == "builtin" && e.trigger == "/"), "{name}");
        }
    }

    #[test]
    fn rich_tools_and_final_response_keep_their_stream_order() {
        let tool = |i, state, name, params, output: Option<&str>| step(json!({
            "step_index":i, "state":state, "step_type":"tool", "tool_name":name,
            "duration_seconds":0.56, "tool_info":{"name":name,"parameters":params,"output":output}
        }));
        let cmd_p = json!({"CommandLine":"echo hi","Cwd":"/project","toolSummary":"Say hello"});
        let mut frames = vec![
            step(json!({"step_index":0,"step_type":"agent_response","text_delta":"Looking now"})),
            tool(1, "ACTIVE", "run_command", cmd_p.clone(), None),
            tool(1, "DONE", "run_command", cmd_p, Some("hi\n")),
            tool(2, "DONE", "read_file", json!({"Path":"foo.rs","StartLine":1,"EndLine":80}), Some("contents")),
            tool(3, "DONE", "edit_file", json!({"Path":"foo.rs","Target":"old\n","Replacement":"new\nmore\n"}), Some("edited")),
            step(json!({"step_index":4,"step_type":"agent_response","text_delta":"Summary: ","usage":{"input_tokens":42}})),
            step(json!({"step_index":4,"step_type":"agent_response","text_delta":"DONE_OK"})),
        ];
        assert_eq!(replay(&frames).token_usage.unwrap().input_tokens, 42);
        frames.push(result(json!({"status":"SUCCESS","response":"DONE_OK\n"})));
        let items = replay(&frames).items;
        assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["turn:0:message", "turn:1:tool_info", "turn:2:tool_info", "turn:3:tool_info", "turn:4:message"]);
        assert_eq!(items[0].text, "Looking now");
        assert_eq!((items[1].kind, items[1].command.as_deref(), items[1].cwd.as_deref(), items[1].title.as_deref(), items[1].text.as_str(), &items[1].metadata),
            (ChatItemKind::Command, Some("echo hi"), Some("/project"), Some("Say hello"), "hi\n", &frames[2]["step_update"]));
        assert_eq!((items[2].kind, items[2].title.as_deref(), items[2].text.as_str()), (ChatItemKind::ToolCall, Some("foo.rs#L1-80"), "contents"));
        assert_eq!((items[3].kind, items[3].title.as_deref(), items[3].text.as_str(), items[3].diff.as_deref()),
            (ChatItemKind::FileChange, Some("foo.rs"), "edited", Some("--- a/foo.rs\n+++ b/foo.rs\n@@ -1,1 +1,2 @@\n-old\n+new\n+more\n")));
        assert_eq!((items[4].text.as_str(), items[4].status.as_deref()), ("Summary: DONE_OK", Some("completed")));

        *frames.last_mut().unwrap() = result(json!({"status":"SUCCESS","response":"Revised answer\n"}));
        let items = replay(&frames).items;
        assert_eq!((items.len(), items[0].text.as_str(), items[4].text.as_str(), items[5].id.as_str(), items[5].text.as_str()),
            (6, "Looking now", "Summary: DONE_OK", "turn:final:message", "Revised answer\n"));
    }

    #[test]
    fn file_writes_multi_edits_and_large_tool_output() {
        assert_eq!(file_diff("/foo", &json!({"CodeContent":"hello\n"})).unwrap(), "--- /dev/null\n+++ b/foo\n@@ -0,0 +1,1 @@\n+hello\n");
        let diff = file_diff("foo", &json!({"ReplacementChunks":[
            {"StartLine":8,"TargetContent":"after\n","ReplacementContent":""},
            {"StartLine":3,"TargetContent":"old\n","ReplacementContent":"one\ntwo\n"}
        ]})).unwrap();
        assert!(diff.ends_with("@@ -3,1 +3,2 @@\n-old\n+one\n+two\n@@ -8,1 +8,0 @@\n-after\n"));
        let output = format!("{}한글", "a".repeat(65535));
        let items = replay(&[step(json!({"step_index":5, "tool_info":{"name":"grep_search","parameters":{"Pattern":"needle"},"output":output}}))]).items;
        assert_eq!((items[0].title.as_deref(), items[0].text.as_str(), &items[0].metadata["tool_info"]["output"]),
            (Some("needle"), "a".repeat(65535).as_str(), &json!(output)));
    }

    #[test]
    fn a_model_that_encodes_its_effort_gets_no_effort_flag() {
        for m in ["gemini-4-neon-minimal", "gemini-4-neon-low", "gemini-4-neon-medium", "gemini-4-neon-high", "gemini-4-neon-xhigh", "claude-opus-5-5-max"] {
            assert!(encodes_effort(m), "{m}");
        }
        for m in ["gemini-4-neon", "fixture-v2", "highlander", "gemini-4-high-preview"] {
            assert!(!encodes_effort(m), "{m}");
        }
        let args = |m| setting_args(&agy_settings(m, Some("low"), Some("plan")), Some("resume"));
        assert_eq!(args(Some("gemini-4-neon-high")), ["--model=gemini-4-neon-high", "--mode=plan", "--conversation=resume"]);
        assert_eq!(args(Some("gemini-4-neon")), ["--model=gemini-4-neon", "--effort=low", "--mode=plan", "--conversation=resume"]);
        assert_eq!(args(None), ["--effort=low", "--mode=plan", "--conversation=resume"]);
        let lowest = agy_settings(Some("gemini-4-neon"), Some("minimal"), None);
        assert!(validate_settings(&ProviderSettings::Antigravity(lowest.clone())).is_ok());
        assert_eq!(setting_args(&lowest, None), ["--model=gemini-4-neon", "--effort=low"], "`agy --effort` has no minimal");
        assert!(AntigravityManager::new("agy".into()).models.read().unwrap().iter().all(|m| m.supported_efforts.is_empty()));
    }

    #[test]
    fn startup_stderr_about_credentials_maps_to_agy_login_required() {
        for s in ["agy: not logged in, run `agy login`", "Auth: unauthenticated (no credentials; run agy login)",
            "Error: UNAUTHENTICATED (401)", "Please log in to continue", "You are signed out. Sign in with Google first."] {
            assert_eq!(startup_error(Some(s.into())), "agy_login_required");
        }
        for s in ["unknown flag: --effort", "chdir /Users/loginov/blogin: no such file or directory"] {
            assert_eq!(startup_error(Some(s.into())), "transport_closed");
        }
        assert_eq!(startup_error(None), "transport_closed");
    }

    struct FakeAgy {
        home: PathBuf,
        m: HarnessManager,
    }

    impl FakeAgy {
        fn new(body: String) -> Self {
            use std::{fs, os::unix::fs::DirBuilderExt};
            let home = std::env::temp_dir().join(format!("nocap-acp-{}", uid()));
            fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
            fs::create_dir(home.join("project")).unwrap();
            let script = "#!/bin/sh\nroot=${0%/*}\nprintf '%s\\n' \"$@\" > \"$root/argv\"\npwd -P > \"$root/cwd\"\nrecv() {\n    IFS= read -r frame || exit 0\n    printf '%s\\n' \"$frame\" >> \"$root/wire\"\n}\n";
            let bin = home.join("agy");
            fs::write(&bin, format!("{script}{body}\nwhile recv; do :; done\n")).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            let m = HarnessManager::with_binaries(home.join("codex"), home.join("claude"), bin)
                .with_workspace_home(home.clone());
            Self { home, m }
        }

        fn acp(body: String) -> (Self, String) {
            let f = Self::new(body);
            f.db("antigravity");
            let id = f.dormant(Default::default(), None);
            (f, id)
        }

        fn db(&self, store: &str) {
            let root = self.home.join(".gemini").join(store).join("conversations");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("native.db"), []).unwrap();
        }

        fn dormant(&self, settings: AntigravitySettings, cwd: Option<&Path>) -> String {
            let thread = uid();
            self.m.insert(serde_json::from_value(json!({
                "thread_id":thread, "native_resume_id":"native", "provider":"antigravity",
                "title":"Test", "cwd":cwd, "status":"idle", "remote_shared":true,
                "settings":ProviderSettings::Antigravity(settings),
                "epoch":uid(), "last_seq":0, "updated_at":now()
            })).unwrap(), String::new()).unwrap();
            self.m.threads_mut().get_mut(&thread).unwrap().ready = true;
            thread
        }

        fn lines(&self, file: &str) -> Vec<String> {
            let path = self.home.join(file);
            match std::fs::read_to_string(&path) {
                Ok(text) => text.lines().map(String::from).collect(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => panic!("failed to read {}: {e}", path.display()),
            }
        }

        fn wire(&self) -> Vec<Value> { self.lines("wire").iter().map(|s| serde_json::from_str(s).unwrap()).collect() }

        async fn until(&self, id: &str, pred: impl Fn(&ThreadSnapshot) -> bool) -> ThreadSnapshot {
            let mut events = self.m.subscribe_thread(id).unwrap();
            timeout(Duration::from_secs(3), async {
                loop {
                    let snap = self.m.get_snapshot(id).unwrap();
                    if pred(&snap) { return snap; }
                    events.recv().await.unwrap();
                }
            }).await.unwrap()
        }

        async fn wait_idle(&self, id: &str) -> ThreadSnapshot { self.until(id, |s| s.thread.active_turn_id.is_none()).await }

        fn events(&self, id: &str) -> Vec<HarnessEvent> {
            let ReplayResult::Events(events) = self.m.replay_since(id, None, 0) else { panic!() };
            events
        }

        fn terminal(&self, id: &str, turn: &str) -> String {
            self.events(id).into_iter().find_map(|e| match e.payload {
                Payload::TurnCompleted { turn_id, status, .. } if turn_id == turn => Some(status),
                _ => None,
            }).unwrap()
        }
    }

    impl Drop for FakeAgy { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.home); } }

    fn emit(v: Value) -> String {
        let line = v.to_string();
        assert!(!line.contains('\''));
        format!("printf '%s\\n' '{line}'\n")
    }
    fn reply(id: u64, result: Value) -> String { emit(json!({"jsonrpc":"2.0","id":id,"result":result})) }
    fn rpc_err(id: u64, code: i64, msg: &str) -> String { emit(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})) }
    fn recv_reply(id: u64, result: Value) -> String { format!("recv\n{}", reply(id, result)) }

    fn handshake() -> String {
        format!("{}{}", recv_reply(1, json!({"protocolVersion":1})), recv_reply(2, json!({
            "sessionId":"native","models":{"currentModelId":"gemini-4-neon-high"},
            "configOptions":[{"id":"model","options":[{"value":"gemini-4-neon"}]},{"id":"thought_level","options":[{"value":"xhigh"}]}]
        })))
    }

    fn update(kind: &str, mut fields: Value) -> String {
        fields["sessionUpdate"] = json!(kind);
        emit(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"native","update":fields}}))
    }

    #[test]
    fn acp_settings_use_only_offered_model_and_effort_values() {
        let options = json!([
            {"id":"model","options":[{"value":"base"},{"value":"other-high"}]},
            {"id":"thought_level","options":[{"value":"minimal"},{"value":"low"}]}
        ]);
        for (model, effort, sent) in [
            ("base-minimal", "low", vec![("model", "base"), ("thought_level", "minimal")]),
            ("other-high", "low", vec![("model", "other-high"), ("thought_level", "low")]),
            ("unknown", "xhigh", vec![("thought_level", "low")]),
        ] {
            let s = agy_settings(Some(model), Some(effort), Some("plan"));
            let offered = acp_values(&s, &options).into_iter().filter_map(|(k, v)| Some((k, offered_value(&options, k, v?)?))).collect::<Vec<_>>();
            assert_eq!(offered, [sent, vec![("mode", "plan")]].concat(), "{model}");
        }
        assert_eq!(offered_value(&json!([{"id":"thought_level","options":[]}]), "thought_level", "low"), None);
    }

    #[tokio::test]
    async fn thought_level_follows_the_levels_a_new_model_offers() {
        let options = |levels: &[&str]| json!([
            {"id":"model","options":[{"value":"big"},{"value":"small"}]},
            {"id":"thought_level","options":levels.iter().map(|l| json!({"value":l})).collect::<Vec<_>>()},
        ]);
        // Offered at first: up to xhigh. `small` stops at low, `big` has no levels at all.
        let body = recv_reply(1, json!({"protocolVersion":1}))
            + &recv_reply(2, json!({"sessionId":"native","models":{"currentModelId":"other"},"configOptions":options(&["low", "xhigh"])}))
            + &recv_reply(3, json!({"configOptions":options(&["minimal", "low"])})) + &recv_reply(4, json!({})) + &recv_reply(5, json!({"stopReason":"end_turn"}))
            + &recv_reply(6, json!({"configOptions":options(&[])})) + &recv_reply(7, json!({"configOptions":options(&["minimal"])})) + &recv_reply(8, json!({}));
        let f = FakeAgy::new(body);
        f.db("antigravity");
        let mut settings = agy_settings(Some("small"), Some("xhigh"), None);
        let id = f.dormant(settings.clone(), None);
        f.m.send_turn(&id, "hello", None, "send").await.unwrap();
        f.wait_idle(&id).await;
        for model in ["big", "small"] {
            settings.model = Some(model.into());
            f.m.update_settings(&id, ProviderSettings::Antigravity(settings.clone())).await.unwrap();
        }
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.settings, ProviderSettings::Antigravity(settings), "the chosen level is kept");
        let set: Vec<_> = f.wire().into_iter().filter(|v| v["method"] == "session/set_config_option")
            .map(|v| (v["params"]["configId"].as_str().unwrap().to_owned(), v["params"]["value"].as_str().unwrap().to_owned())).collect();
        let pairs: Vec<_> = set.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(pairs, [("model", "small"), ("thought_level", "low"), ("model", "big"), ("model", "small"), ("thought_level", "minimal")]);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn retired_or_updated_agy_is_relaunched_with_the_same_conversation() {
        let turn = |id: u64| recv_reply(id, json!({"stopReason":"end_turn"}));
        let (f, id) = FakeAgy::acp(handshake() + &turn(3) + &turn(4));
        let send = async |key: &str| {
            f.m.send_turn(&id, key, None, key).await.unwrap();
            f.wait_idle(&id).await;
            f.m.pipe(&id).unwrap()
        };
        let first = send("one").await;
        assert!(Arc::ptr_eq(&first, &send("two").await));
        let change = f.m.begin_login_change(Provider::Antigravity).await;
        assert!(first.old_login());
        f.m.retire_provider_pipes(Provider::Antigravity).await;
        change.done();
        timeout(Duration::from_secs(3), async { while first.alive() { tokio::time::sleep(Duration::from_millis(5)).await; } }).await.unwrap();
        assert_eq!(f.m.get_snapshot(&id).unwrap().thread.native_resume_id.as_deref(), Some("native"));
        let second = send("three").await;
        let bin = f.home.join("agy");
        let staged = f.home.join("staged");
        std::fs::write(&staged, std::fs::read_to_string(&bin).unwrap() + "# updated\n").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&staged, &bin).unwrap();
        assert!(!Arc::ptr_eq(&second, &send("four").await) && !second.alive());
        let resumed: Vec<_> = f.wire().into_iter().filter(|v| v["params"]["sessionId"] == "native" && v["method"] != "session/prompt").map(|v| v["method"].clone()).collect();
        assert_eq!(resumed.len(), 3, "each process resumes the conversation: {resumed:?}");
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn new_desktop_chat_binds_acp_session_and_applies_auto() {
        let options = json!([{"id":"model","currentValue":"resolved-model"}]);
        let f = FakeAgy::new(handshake() + &recv_reply(3, json!({"configOptions":options})) + &recv_reply(4, json!({})));
        std::fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
        let cwd = f.home.join("project");
        let thread = f.m.create_thread(
            Provider::Antigravity, Some(cwd.display().to_string()), None,
            Some(ProviderSettings::Antigravity(agy_settings(Some("gemini-4-neon"), None, Some("auto")))), None, "create",
        ).await.unwrap();
        assert_eq!((thread.native_resume_id.as_deref(), thread.model.as_deref()), (Some("native"), Some("resolved-model")));
        assert_eq!(f.lines("argv"), ["acp", "--stdio", "--app-data-dir", "antigravity"]);
        let wire = f.wire();
        assert_eq!((wire.len(), &wire[0]["method"], &wire[1]["method"], &wire[1]["params"]),
            (4, &json!("initialize"), &json!("session/new"), &json!({"cwd":cwd,"mcpServers":[]})));
        assert_eq!((&wire[3]["method"], &wire[3]["params"]),
            (&json!("session/set_config_option"), &json!({"sessionId":"native","configId":"mode","value":"auto"})));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn acp_auto_selects_allow_once_without_opening_an_approval() {
        let req = emit(json!({"jsonrpc":"2.0","id":"ask","method":"session/request_permission",
            "params":{"sessionId":"native","options":[{"kind":"allow_always","optionId":"always"},{"kind":"allow_once","optionId":"once"}]}}));
        let f = FakeAgy::new(handshake() + &recv_reply(3, json!({})) + "recv\n" + &req + &recv_reply(4, json!({"stopReason":"end_turn"})));
        f.db("antigravity");
        let id = f.dormant(agy_settings(None, None, Some("auto")), None);
        let turn = f.m.send_turn(&id, "go", None, "send").await.unwrap().turn_id;
        assert!(f.wait_idle(&id).await.pending_approvals.is_empty());
        assert!(!f.events(&id).iter().any(|e| matches!(e.payload, Payload::ApprovalOpened { .. })));
        assert_eq!(f.terminal(&id, &turn), "completed");
        assert_eq!(f.wire()[4], json!({"jsonrpc":"2.0","id":"ask","result":{"outcome":{"outcome":"selected","optionId":"once"}}}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn acp_prompt_sends_image_and_text_when_images_are_supported() {
        for supports_images in [false, true] {
            let f = FakeAgy::new(format!("{}{}{}",
                recv_reply(1, json!({"agentCapabilities":{"promptCapabilities":{"image":supports_images,"audio":supports_images}}})),
                recv_reply(2, json!({"sessionId":"vision"})), recv_reply(3, json!({"stopReason":"end_turn"}))));
            std::fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
            let id = f.m.create_thread(Provider::Antigravity, None, None, None, None, "new").await.unwrap().thread_id;
            let pipe = f.m.pipe(&id).unwrap();
            assert_eq!(f.m.inner.antigravity.acp_capabilities(&pipe), (supports_images, supports_images));
            let blocks = vec![json!({"type":"image","mimeType":"image/png","data":"AAAA"}), json!({"type":"text","text":"Describe this image"})];
            if supports_images { f.m.publish_event(&id, Some("vision-turn"), Payload::TurnStarted { turn_id: "vision-turn".into(), model: None }); }
            let sent = f.m.inner.antigravity.send_acp_turn_blocks(&pipe, "vision-turn", blocks.clone()).await;
            if supports_images {
                sent.unwrap();
                f.wait_idle(&id).await;
                assert_eq!(f.wire()[2], json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"vision","prompt":blocks}}));
            } else {
                // Direct raw image blocks are still guarded; acp_attachment_blocks falls back to text notes.
                assert_eq!(sent.unwrap_err(), "attachments_unsupported");
                let note_path = std::env::temp_dir().join(uid());
                std::fs::write(&note_path, b"\x89PNG\r\n\x1a\n").unwrap();
                let att = [Attachment {
                    id: "a.png".into(),
                    path: note_path.to_string_lossy().into_owned(),
                    name: "a.png".into(),
                    mime: "image/png",
                    size: 8,
                    kind: AttachmentKind::Image,
                }];
                let fallback = acp_attachment_blocks("Describe", &att, supports_images, supports_images).unwrap();
                f.m.publish_event(&id, Some("fallback-turn"), Payload::TurnStarted { turn_id: "fallback-turn".into(), model: None });
                f.m.inner.antigravity.send_acp_turn_blocks(&pipe, "fallback-turn", fallback.clone()).await.unwrap();
                f.wait_idle(&id).await;
                assert_eq!(f.wire()[2], json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"vision","prompt":fallback}}));
                let _ = std::fs::remove_file(note_path);
            }
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_handshake_streams_tools_segments_plans_and_usage() {
        let mut body = handshake();
        for rpc in 3..=5 { body += &recv_reply(rpc, json!({})); }
        body += "recv\n";
        for (kind, fields) in [
            ("agent_thought_chunk", json!({"content":{"text":"Thinking"}})),
            ("agent_message_chunk", json!({"content":{"text":"Before"}})),
            ("tool_call", json!({"toolCallId":"cmd","name":"run_command","title":"Build","args":{"CommandLine":"make","Cwd":"/project"},"status":"pending"})),
            ("tool_call_update", json!({"toolCallId":"cmd","status":"completed","rawOutput":{"output":"built"}})),
            ("tool_call", json!({"toolCallId":"edit","name":"edit_file","rawInput":{"Path":"f","Target":"old\n","Replacement":"new\n"}})),
            ("tool_call_update", json!({"toolCallId":"edit","status":"completed","content":[{"content":{"text":"file "}},{"text":"edited"}]})),
            ("tool_call", json!({"toolCallId":"steps","name":"update_steps","args":{"steps":[{"title":"Build","status":"pending"}]}})),
            ("tool_call", json!({"toolCallId":"focus","name":"update_focus","args":{"focus":"Testing"}})),
            ("plan", json!({"entries":[{"content":"Test","status":"completed"}]})),
            ("agent_thought_chunk", json!({"content":{"text":"Ready"}})),
            ("agent_message_chunk", json!({"content":{"text":"Af"}})),
            ("agent_message_chunk", json!({"content":{"text":"ter"}})),
            ("usage_update", json!({"used":80,"size":1000})),
        ] { body += &update(kind, fields); }
        body += &reply(6, json!({"stopReason":"end_turn","usage":{"inputTokens":40,"cachedReadTokens":8,"outputTokens":10,"thoughtTokens":3,"totalTokens":50}}));
        let f = FakeAgy::new(body);
        f.db("antigravity");
        let project = f.home.join("project");
        let id = f.dormant(agy_settings(Some("gemini-4-neon-xhigh"), Some("low"), Some("default")), Some(&project));
        let turn = f.m.send_turn(&id, "continue", None, "send").await.unwrap().turn_id;
        let snap = f.wait_idle(&id).await;
        assert_eq!((f.terminal(&id, &turn).as_str(), snap.thread.native_resume_id.as_deref(), snap.thread.model.as_deref()),
            ("completed", Some("native"), Some("gemini-4-neon")));
        assert_eq!(f.lines("argv"), ["acp", "--stdio", "--app-data-dir", "antigravity"]);
        assert_eq!(Path::new(&f.lines("cwd")[0]), project.canonicalize().unwrap());
        let wire = f.wire();
        assert_eq!(wire.len(), 6);
        for (i, v) in wire.iter().enumerate() { assert_eq!((&v["id"], &v["jsonrpc"]), (&json!(i + 1), &json!("2.0"))); }
        assert_eq!((&wire[0]["method"], &wire[0]["params"]), (&json!("initialize"), &json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"nocap","version":env!("CARGO_PKG_VERSION")}})));
        assert_eq!((&wire[1]["method"], &wire[1]["params"]), (&json!("session/resume"), &json!({"sessionId":"native","cwd":project,"mcpServers":[]})));
        for (msg, (k, v)) in wire[2..5].iter().zip([("model", "gemini-4-neon"), ("thought_level", "xhigh"), ("mode", "default")]) {
            assert_eq!((&msg["method"], &msg["params"]), (&json!("session/set_config_option"), &json!({"sessionId":"native","configId":k,"value":v})));
        }
        assert_eq!((&wire[5]["method"], &wire[5]["params"]), (&json!("session/prompt"), &json!({"sessionId":"native","prompt":[{"type":"text","text":"continue"}]})));
        let items = &snap.items[1..];
        assert_eq!(items.iter().map(|i| (i.kind, i.text.as_str())).collect::<Vec<_>>(), [
            (ChatItemKind::Reasoning, "Thinking"), (ChatItemKind::Message, "Before"),
            (ChatItemKind::Command, "built"), (ChatItemKind::FileChange, "file edited"),
            (ChatItemKind::Plan, ""), (ChatItemKind::Artifact, "Testing"),
            (ChatItemKind::Reasoning, "Ready"), (ChatItemKind::Message, "After"),
        ]);
        assert!(items.iter().all(|i| i.status.as_deref() == Some("completed")));
        assert_eq!((items[2].command.as_deref(), items[2].title.as_deref(), items[2].cwd.as_deref()), (Some("make"), Some("Build"), Some("/project")));
        assert_eq!(items[3].diff.as_deref(), Some("--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-old\n+new\n"));
        assert_eq!((items[4].id.as_str(), snap.latest_plan[0].step.as_str(), snap.latest_plan[0].status.as_str()), (format!("plan:{turn}").as_str(), "Test", "completed"));
        let c = snap.token_usage.unwrap();
        assert_eq!((c.input_tokens, c.output_tokens, c.cached_input_tokens, c.reasoning_tokens, c.total_tokens, c.model_context_window), (40, 10, 8, 3, 50, Some(1000)));
        let events = f.events(&id);
        assert!(events.iter().any(|e| matches!(&e.payload, Payload::PlanUpdated { steps, .. } if steps[0].step == "Build")));
        assert!(events.iter().any(|e| matches!(&e.payload, Payload::TokenUsageUpdated { usage } if usage.total_tokens == 80 && usage.model_context_window == Some(1000))));
        let first = events.iter().find(|e| matches!(&e.payload, Payload::TextDelta { delta, .. } if delta == "Af")).unwrap();
        assert!(items[7].timestamp >= first.timestamp, "a closed reply does not go back to when it began");
        f.m.shutdown().await;
        assert!(lock(&f.m.inner.antigravity.acp).is_empty());
    }

    #[tokio::test]
    async fn desktop_acp_permission_preserves_string_and_numeric_request_ids() {
        let mut body = handshake();
        for (rpc, key) in [(3, json!("1")), (4, json!(4))] {
            body += &format!("recv\n{}{}", emit(json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{
                "sessionId":"native","toolCall":{"toolCallId":"t","name":"run_command","args":{"CommandLine":"make"}},
                "options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"always","name":"Always","kind":"allow_always"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]}})),
                recv_reply(rpc, json!({"stopReason":"end_turn"})));
        }
        let (f, id) = FakeAgy::acp(body);
        for (cmd, key) in [("first", json!("1")), ("second", json!(4))] {
            let turn = f.m.send_turn(&id, "go", None, cmd).await.unwrap().turn_id;
            let a = f.until(&id, |s| !s.pending_approvals.is_empty()).await.pending_approvals.remove(0);
            assert_eq!((a.turn_id.as_ref(), a.command.as_deref()), (Some(&turn), Some("make")));
            assert_eq!(a.options.iter().map(|o| (o.id.as_str(), o.label.as_str(), o.style.as_str())).collect::<Vec<_>>(),
                [("allow", "Allow", "primary"), ("always", "Always", "secondary"), ("deny", "Deny", "danger")]);
            let res = ApprovalResolution { decision: "allow".into(), answers: None, updated_input: None, revision: Some(a.revision) };
            assert!(f.m.with_remote_scope(true, false).resolve_approval(&a.approval_id, res.clone()).is_err());
            f.m.resolve_approval(&a.approval_id, res).unwrap();
            assert!(f.wait_idle(&id).await.pending_approvals.is_empty() && f.terminal(&id, &turn) == "completed");
            assert_eq!(f.wire().last().unwrap(), &json!({"jsonrpc":"2.0","id":key,"result":{"outcome":{"outcome":"selected","optionId":"allow"}}}));
        }
        assert_eq!(f.wire()[1]["params"]["cwd"], json!(f.home));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_steer_barges_in_and_preserves_both_prompt_segments() {
        for reason in ["end_turn", "cancelled"] {
            let chunk = |k, t| update(k, json!({"content":{"text":t}}));
            let body = handshake() + "recv\n" + &chunk("agent_thought_chunk", "thinking") + &chunk("agent_message_chunk", "before")
                + &emit(json!({"jsonrpc":"2.0","id":"permission","method":"session/request_permission",
                    "params":{"sessionId":"native","toolCall":{"toolCallId":"tool","name":"run_command"},"options":[{"optionId":"allow","kind":"allow_once"}]}}))
                + "recv\nrecv\nrecv\n" + &reply(3, json!({"stopReason":reason})) + "recv\n"
                + &chunk("agent_thought_chunk", "rethought") + &chunk("agent_message_chunk", "after") + &reply(4, json!({"stopReason":"end_turn"}));
            let (f, id) = FakeAgy::acp(body);
            let turn = f.m.send_turn(&id, "start", None, "send").await.unwrap().turn_id;
            let approval = f.until(&id, |s| s.thread.status == ThreadRunStatus::NeedsApproval).await.pending_approvals[0].approval_id.clone();
            let original = f.m.pipe(&id).unwrap();
            assert_eq!(f.m.steer_turn(&id, "other", "stale", "stale").await.unwrap_err(), "turn_mismatch");
            assert_eq!(f.m.get_snapshot(&id).unwrap().pending_approvals[0].approval_id, approval);
            f.m.steer_turn(&id, &turn, "redirect", "first").await.unwrap();
            let running = f.m.get_snapshot(&id).unwrap();
            assert!(running.pending_approvals.is_empty() && running.thread.status == ThreadRunStatus::Running && running.items.last().unwrap().text == "redirect");
            f.m.steer_turn(&id, &turn, "and explain", "second").await.unwrap();
            let done = f.wait_idle(&id).await;
            assert!(f.terminal(&id, &turn) == "completed" && Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()) && done.items.iter().all(|i| i.turn_id.as_ref() == Some(&turn)));
            assert_eq!(done.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["start", "thinking", "before", "redirect", "and explain", "rethought", "after"]);
            assert_eq!(done.items[3].role, ChatRole::User);
            let wire = f.wire();
            assert_eq!(wire[3], json!({"jsonrpc":"2.0","id":"permission","result":{"outcome":{"outcome":"cancelled"}}}));
            assert!(wire[4..6].iter().all(|v| v["method"] == "session/cancel" && v["params"]["sessionId"] == "native"));
            assert_eq!(wire[6], json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"native","prompt":[{"type":"text","text":"redirect\n\nand explain"}]}}));
            let events = f.events(&id);
            assert!(events.iter().any(|e| matches!(&e.payload, Payload::ApprovalResolved { approval_id, decision } if approval_id == &approval && decision == "cancel")));
            assert_eq!(events.iter().filter(|e| matches!(e.payload, Payload::TurnCompleted { .. })).count(), 1);
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_steer_ends_the_tools_it_cuts_off() {
        let call = |id, status| update("tool_call", json!({"toolCallId":id,"name":"run_command","status":status,"args":{"CommandLine":id}}));
        let later = |id, status| update("tool_call_update", json!({"toolCallId":id,"status":status}));
        let body = handshake() + "recv\n" + &call("ls", "completed") + &call("touch", "in_progress") + &call("sleep", "in_progress") + "recv\n"
            + &later("touch", "completed") + &reply(3, json!({"stopReason":"cancelled"})) + "recv\n"
            + &later("sleep", "failed") + &call("make", "in_progress") + "recv\n" + &reply(4, json!({"stopReason":"cancelled"}));
        let (f, id) = FakeAgy::acp(body);
        let turn = f.m.send_turn(&id, "start", None, "send").await.unwrap().turn_id;
        let status = |s: &ThreadSnapshot, cmd: &str| s.items.iter().find(|i| i.command.as_deref() == Some(cmd)).and_then(|i| i.status.clone()).unwrap_or_default();
        f.until(&id, |s| status(s, "sleep") == "in_progress").await;
        f.m.steer_turn(&id, &turn, "redirect", "steer").await.unwrap();
        let next = f.until(&id, |s| status(s, "make") == "in_progress").await;
        assert_eq!(["ls", "touch", "sleep"].map(|cmd| status(&next, cmd)), ["completed", "completed", "interrupted"]);
        assert!(next.thread.active_turn_id.as_ref() == Some(&turn) && next.items.iter().filter(|i| i.command.is_some()).count() == 4);
        f.m.interrupt_turn(&id, Some(&turn), "stop").await.unwrap();
        f.wait_idle(&id).await;
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_stop_with_a_queued_steer_discards_it() {
        let (f, id) = FakeAgy::acp(handshake() + "recv\nrecv\nrecv\n" + &reply(3, json!({"stopReason":"cancelled"})));
        let turn = f.m.send_turn(&id, "hold", None, "send").await.unwrap().turn_id;
        f.m.steer_turn(&id, &turn, "redirect", "steer").await.unwrap();
        f.m.interrupt_turn(&id, Some(&turn), "stop").await.unwrap();
        f.wait_idle(&id).await;
        assert_eq!(f.terminal(&id, &turn), "interrupted");
        let wire = f.wire();
        assert_eq!((wire.iter().filter(|v| v["method"] == "session/prompt").count(), wire.iter().filter(|v| v["method"] == "session/cancel").count()), (1, 2));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_idle_settings_apply_live_and_close_on_rpc_failure() {
        let options = json!([{"id":"mode","currentValue":"plan"}]);
        let (f, id) = FakeAgy::acp(handshake() + &recv_reply(3, json!({"stopReason":"end_turn"}))
            + &recv_reply(4, json!({})) + &recv_reply(5, json!({}))
            + &recv_reply(6, json!({"configOptions":options})) + "recv\n" + &rpc_err(7, -32602, "unknown model"));
        f.m.send_turn(&id, "hello", None, "send").await.unwrap();
        f.wait_idle(&id).await;
        let original = f.m.pipe(&id).unwrap();
        let mut settings = agy_settings(Some("gemini-4-neon-xhigh"), None, Some("plan"));
        f.m.update_settings(&id, ProviderSettings::Antigravity(settings.clone())).await.unwrap();
        assert!(Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()) && lock(&f.m.inner.antigravity.acp)[&original.generation].options == options);
        settings.model = Some("new-model".into());
        f.m.update_settings(&id, ProviderSettings::Antigravity(settings)).await.unwrap();
        assert!(f.m.pipe(&id).is_err());
        for (frame, (k, v)) in f.wire()[3..].iter().zip([("model", "gemini-4-neon"), ("thought_level", "xhigh"), ("mode", "plan"), ("model", "new-model")]) {
            assert_eq!((&frame["method"], &frame["params"]), (&json!("session/set_config_option"), &json!({"configId":k,"value":v,"sessionId":"native"})));
        }
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_acp_interrupt_keeps_the_same_pipe_for_the_next_prompt() {
        let (f, id) = FakeAgy::acp(format!("{}recv\nrecv\n{}{}", handshake(), reply(3, json!({"stopReason":"cancelled"})), recv_reply(4, json!({"stopReason":"end_turn"}))));
        let turn = f.m.send_turn(&id, "hold", None, "hold").await.unwrap().turn_id;
        let original = f.m.pipe(&id).unwrap();
        f.m.interrupt_turn(&id, Some(&turn), "interrupt").await.unwrap();
        f.wait_idle(&id).await;
        assert_eq!(f.terminal(&id, &turn), "interrupted");
        let turn = f.m.send_turn(&id, "again", None, "next").await.unwrap().turn_id;
        f.wait_idle(&id).await;
        assert!(f.terminal(&id, &turn) == "completed" && Arc::ptr_eq(&original, &f.m.pipe(&id).unwrap()));
        assert_eq!(f.wire()[3], json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"native"}}));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn billing_round_trip_resumes_interrupted_first_acp_turn() {
        for mode in ["live", "restart", "legacy"] {
            let mut f = FakeAgy::new(format!("{}recv\n{}recv\n{}", handshake(),
                update("agent_message_chunk", json!({"content":{"text":"working"}})), reply(3, json!({"stopReason":"cancelled"}))));
            f.db("antigravity");
            let path = f.home.join("threads.json");
            f.m.configure_persistence(path.clone());
            let cwd = f.home.join("project").display().to_string();
            let id = f.m.create_thread(Provider::Antigravity, Some(cwd), None, None, None, "create").await.unwrap().thread_id;
            let prompt = "word ".repeat(960) + "final instruction";
            let turn = f.m.send_turn(&id, &prompt, None, "first").await.unwrap().turn_id;
            f.until(&id, |s| s.items.iter().any(|i| i.text == "working")).await;
            f.m.interrupt_turn(&id, Some(&turn), "stop").await.unwrap();
            assert!(f.wait_idle(&id).await.thread.last_completed_seq.is_none());
            assert_eq!(f.terminal(&id, &turn), "interrupted");
            let paid = AntigravitySettings { api_credit_account_id: Some("auto".into()), ..Default::default() };
            f.m.update_settings(&id, ProviderSettings::Antigravity(paid)).await.unwrap();
            f.m.update_settings(&id, ProviderSettings::default_for(Provider::Antigravity)).await.unwrap();
            if mode != "live" {
                f.m.shutdown().await;
                if mode == "legacy" {
                    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    saved.as_object_mut().unwrap().remove("unstarted_sessions");
                    std::fs::write(&path, saved.to_string()).unwrap();
                }
                f.m = HarnessManager::with_binaries("no-codex", "no-claude", f.home.join("agy"))
                    .with_workspace_home(f.home.clone()).with_persistence(&path);
            }
            f.m.send_turn(&id, "continue", None, "next").await.unwrap();
            f.until(&id, |s| s.items.iter().filter(|i| i.text == "working").count() == 2).await;
            let wire = f.wire();
            assert_eq!(wire[1]["method"], "session/new");
            assert_eq!(wire[2]["params"]["prompt"][0]["text"], prompt);
            assert_eq!(wire[5]["method"], "session/resume");
            assert_eq!(wire[5]["params"]["sessionId"], "native");
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_remote_plan_must_be_acknowledged_before_prompt() {
        for accepted in [false, true] {
            let body = handshake() + "recv\n" + &if accepted { reply(3, json!({})) + &recv_reply(4, json!({"stopReason":"end_turn"})) } else { rpc_err(3, -32602, "mode unavailable") };
            let (f, id) = FakeAgy::acp(body);
            let sent = f.m.with_remote_scope(true, false).send_turn(&id, "go", None, "send").await;
            if accepted {
                let turn = sent.unwrap().turn_id;
                let snap = f.wait_idle(&id).await;
                assert!(matches!(snap.thread.settings, ProviderSettings::Antigravity(s) if s.mode.as_deref() == Some("plan")) && f.terminal(&id, &turn) == "completed");
            } else {
                assert_eq!(sent.unwrap_err(), "mode unavailable");
                assert!(f.m.pipe(&id).is_err() && f.wire().len() == 3);
            }
            assert_eq!((&f.wire()[2]["method"], &f.wire()[2]["params"]), (&json!("session/set_config_option"), &json!({"configId":"mode","value":"plan","sessionId":"native"})));
            f.m.shutdown().await;
        }
    }

    #[tokio::test]
    async fn desktop_acp_handshake_errors_timeout_and_prompt_login_failure() {
        for (body, expected, rpc_timeout) in [
            (format!("recv\n{}", rpc_err(1, -32000, "credentials unavailable")), "agy_login_required", None),
            (format!("{}recv\n{}", recv_reply(1, json!({})), rpc_err(2, -32001, "please log in")), "agy_login_required", None),
            (format!("{}recv\n", recv_reply(1, json!({}))), "rpc_timeout", Some(Duration::from_millis(500))),
        ] {
            let (f, id) = FakeAgy::acp(body);
            if let Some(t) = rpc_timeout { f.m.set_rpc_timeout(t); }
            assert_eq!(f.m.send_turn(&id, "go", None, "send").await.unwrap_err(), expected, "requests: {:?}", f.lines("wire"));
            assert!(f.m.pipe(&id).is_err() && lock(&f.m.inner.antigravity.acp).is_empty());
            f.m.shutdown().await;
        }
        let (f, id) = FakeAgy::acp(handshake() + "recv\n" + &rpc_err(3, -32001, "authentication required"));
        let turn = f.m.send_turn(&id, "go", None, "send").await.unwrap().turn_id;
        let snap = f.wait_idle(&id).await;
        assert_eq!((f.terminal(&id, &turn).as_str(), snap.thread.last_error.as_deref()), ("failed", Some("agy_login_required")));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn steering_a_stream_counts_the_replacement_login() {
        let f = FakeAgy::new(emit(json!({"event":"init","conversation_id":"native"})));
        f.db("antigravity-cli");
        let id = f.dormant(Default::default(), None);
        let turn = f.m.send_turn(&id, "go", None, "send").await.unwrap().turn_id;
        f.m.retire_provider_pipes(Provider::Antigravity).await;
        assert!(!f.m.running_login_turn(Provider::Antigravity));
        f.m.steer_turn(&id, &turn, "change", "steer").await.unwrap();
        assert!(f.m.running_login_turn(Provider::Antigravity));
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn login_limit_handles_acp_and_stream_errors_but_ignores_response_text() {
        assert!(!usage_limit_error(&json!({"status":"RESOURCE_EXHAUSTED","message":"429 Too many requests"})));
        assert!(!usage_limit_error(&json!({"code":429,"message":"Model overloaded"})));
        let (f, id) = FakeAgy::acp(handshake() + "recv\n" + &rpc_err(3, -32001, "quota exceeded"));
        let mut signals = watch_login_limits(&f.m);
        f.m.send_turn(&id, "go", None, "send").await.unwrap();
        f.wait_idle(&id).await;
        assert_eq!(signals.try_recv().unwrap(), (Provider::Antigravity, None, None));
        f.m.shutdown().await;
        let f = FakeAgy::new(emit(json!({"event":"init","conversation_id":"native"}))
            + "recv\n" + &emit(result(json!({"status":"success","response":"quota exceeded"})))
            + "recv\n" + &emit(result(json!({"status":"error","error":{"status":"RESOURCE_EXHAUSTED","message":"Individual quota reached"}}))));
        f.db("antigravity-cli");
        let mut signals = watch_login_limits(&f.m);
        let id = f.dormant(Default::default(), None);
        f.m.send_turn(&id, "quota exceeded", None, "send").await.unwrap();
        f.wait_idle(&id).await;
        assert!(signals.try_recv().is_err());
        f.m.send_turn(&id, "go", None, "next").await.unwrap();
        f.wait_idle(&id).await;
        assert_eq!(signals.try_recv().unwrap(), (Provider::Antigravity, None, None));
        assert_eq!(f.wire().len(), 2);
        f.m.shutdown().await;
    }

    #[tokio::test]
    async fn new_without_desktop_store_and_cli_resumes_use_stream_json() {
        for resume in [false, true] {
            let f = FakeAgy::new(emit(json!({"event":"init","conversation_id":"native"})) + "recv\n" + &emit(result(json!({"status":"success"}))));
            if resume { f.db("antigravity"); }
            f.db("antigravity-cli");
            let id = if resume { f.dormant(Default::default(), None) } else {
                f.m.create_thread(Provider::Antigravity, None, None, None, None, "new").await.unwrap().thread_id
            };
            let turn = f.m.send_turn(&id, "hello", None, "go").await.unwrap().turn_id;
            f.wait_idle(&id).await;
            assert_eq!(f.terminal(&id, &turn), "completed");
            let mut argv = vec!["--input-format", "stream-json", "--output-format", "stream-json"];
            if resume { argv.push("--conversation=native"); }
            assert_eq!((f.lines("argv"), f.wire()), (argv.into_iter().map(String::from).collect(), vec![json!({"event":"user","message":{"content":"hello"}})]));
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
        for (root, id) in [(".gemini/antigravity", "desktop"), (".gemini/antigravity", "both"), (".gemini/antigravity-cli", "both"), (".gemini/antigravity-cli", "cli")] {
            touch(root, id);
        }
        let verdicts = ["desktop", "both", "cli", "unknown", "../desktop"].map(|id| desktop_only_under(&home, id));
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(verdicts, [true, false, false, false, false]);
    }
}
