use super::*;
use std::collections::HashSet;
use tokio::sync::OnceCell;

// The caller (including a WebSocket hello) may disappear during initialization.
struct Handshake<'a> {
    pipe: &'a Pipe,
    complete: bool,
}
impl Drop for Handshake<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.pipe.stop.send_replace(true);
        }
    }
}

type Connection = Arc<OnceCell<Result<Arc<Pipe>>>>;
pub(super) struct CodexSupervisor {
    bin: PathBuf,
    current: Mutex<Connection>,
    pub(super) lifecycle: tokio::sync::RwLock<()>,
}
impl CodexSupervisor {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            current: Mutex::default(),
            lifecycle: Default::default(),
        }
    }
    pub(super) async fn retire(&self, m: &HarnessManager) {
        let old = std::mem::take(&mut *lock(&self.current));
        if let Some(Ok(p)) = old.get() {
            p.retired.store(true, Ordering::Release);
            if idle(m, p) {
                p.close().await;
            }
        }
    }
    pub(super) async fn connection(&self, m: &HarnessManager) -> Result<Arc<Pipe>> {
        let cell = {
            let mut slot = lock(&self.current);
            if slot
                .get()
                .is_some_and(|r| r.as_ref().is_err() || r.as_ref().is_ok_and(|p| !p.alive()))
            {
                *slot = Arc::default();
            }
            slot.clone()
        };
        cell.get_or_init(|| async {
            let mut cmd = cli_command(&self.bin);
            cmd.args(["app-server", "--listen", "stdio://"]);
            let p = Pipe::spawn(cmd, m, None, frame)?;
            let mut handshake = Handshake {
                pipe: &p,
                complete: false,
            };
            let init = async {
                call(
                    &p,
                    "initialize",
                    json!({"clientInfo":{"name":"nocap","title":"nocap","version":"1.7.0"},
                    "capabilities":{"experimentalApi":true}}),
                )
                .await?;
                p.send(json!({"method":"initialized"})).await
            }
            .await;
            if let Err(e) = init {
                p.close().await;
                return Err(e);
            }
            handshake.complete = true;
            drop(handshake);
            Ok(p)
        })
        .await
        .clone()
    }
    async fn models(&self, m: &HarnessManager) -> Result<Vec<ModelOption>> {
        let p = self.connection(m).await?;
        let mut params = json!({});
        let mut models = vec![];
        let mut seen = HashSet::new();
        loop {
            let page = call(&p, "model/list", params).await?;
            for v in page["data"].as_array().ok_or("invalid model list")? {
                let id = string(v, "model")
                    .filter(|slug| !slug.trim().is_empty())
                    .or_else(|| string(v, "id"))
                    .ok_or("missing model id")?;
                models.push(ModelOption {
                    display_name: string(v, "displayName").unwrap_or_else(|| id.clone()),
                    id,
                    description: string(v, "description"),
                    default_effort: string(v, "defaultReasoningEffort"),
                    supported_efforts: array(&v["supportedReasoningEfforts"])
                        .filter_map(|e| string(e, "reasoningEffort"))
                        .collect(),
                    service_tiers: serde_json::from_value(v["serviceTiers"].clone())
                        .unwrap_or_default(),
                    is_default: v["isDefault"].as_bool() == Some(true),
                });
            }
            let Some(cursor) = string(&page, "nextCursor") else {
                break;
            };
            if !seen.insert(cursor.clone()) {
                return Err("repeated model cursor".into());
            }
            params = json!({"cursor":cursor});
        }
        Ok(models)
    }
    pub(super) async fn probe(&self, m: &HarnessManager) -> ProviderCapabilities {
        let mut cap = capability(Provider::Codex, HarnessSurface::CodexAppServer);
        cap.slash_commands = commands::command_names(Provider::Codex, m.inner.workspace_home.clone(), Vec::new()).await;
        match self.models(m).await {
            Err(e) => unavailable(cap, e),
            Ok(models) => {
                cap.models = models;
                cap.approval_policies = ["untrusted", "on-request", "never"]
                    .map(String::from)
                    .to_vec();
                cap.sandbox_modes = ["read-only", "workspace-write", "danger-full-access"]
                    .map(String::from)
                    .to_vec();
                cap
            }
        }
    }
}
pub(super) async fn call(p: &Pipe, method: &str, params: Value) -> Result<Value> {
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    p.rpc(
        id.to_string(),
        json!({"id":id,"method":method,"params":params}),
    )
    .await
}
pub(super) fn sandbox(s: &CodexSettings) -> Result<Option<&'static str>> {
    match s.sandbox_mode.as_deref() {
        None => Ok(None),
        Some("read-only") => Ok(Some("readOnly")),
        Some("workspace-write") => Ok(Some("workspaceWrite")),
        Some("danger-full-access") => Ok(Some("dangerFullAccess")),
        _ => Err("invalid sandbox mode".into()),
    }
}
fn params(cwd: Option<&str>, s: &CodexSettings) -> Value {
    let mut v = json!({"approvalsReviewer":"user"});
    for (key, value) in [
        ("cwd", cwd),
        ("model", s.model.as_deref()),
        ("serviceTier", s.service_tier.as_deref()),
        ("approvalPolicy", s.approval_policy.as_deref()),
    ] {
        if let Some(value) = value {
            v[key] = json!(value);
        }
    }
    v
}
pub(super) async fn open(
    p: &Pipe,
    cwd: Option<&str>,
    resume: Option<&str>,
    s: &CodexSettings,
) -> Result<Value> {
    sandbox(s)?;
    let mut v = params(cwd, s);
    if let Some(mode) = &s.sandbox_mode {
        v["sandbox"] = json!(mode);
    }
    if let Some(e) = &s.effort {
        v["config"] = json!({"model_reasoning_effort":e});
    }
    let method = if let Some(id) = resume {
        v["threadId"] = json!(id);
        "thread/resume"
    } else {
        "thread/start"
    };
    let mut result = call(p, method, v).await?;
    if resume.is_some() {
        carry_resumed(&mut result);
    }
    Ok(result)
}
/// Key of the entry `open` puts in front of a resumed thread's turns. The caller hands
/// `restore` the turns alone, so what Codex says the thread runs with travels with them.
const RESUMED: &str = "nocapResumed";
/// How a self-retried Codex error is marked in `last_error` until the turn moves again.
const RETRYING: &str = "codex_retry: ";

/// The first of `keys` holding a value. Codex has spelled its fields both ways.
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| v.get(k)).find(|v| !v.is_null())
}
/// The first non-blank line, cut to the length of a prompt title.
fn title(v: Option<&Value>) -> Option<String> {
    let line = v?
        .as_str()?
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    Some(line.chars().take(80).collect())
}
/// `workspaceWrite`, `workspace_write` and `workspace-write` name the same setting.
fn setting(known: &[&'static str], v: Option<&Value>) -> Option<&'static str> {
    let fold = |s: &str| {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    let value = fold(v?.as_str()?);
    known.iter().copied().find(|k| fold(k) == value)
}
/// What a `thread/resume` reply says the thread is running with. A value this client
/// could not send back on the next turn (a granular policy, an external sandbox) is
/// left out.
fn resumed(result: &Value) -> Value {
    let thread = &result["thread"];
    let sandbox = field(result, &["sandbox", "sandboxPolicy", "sandbox_policy"]);
    let sandbox = match sandbox {
        Some(policy) if policy.is_object() => field(policy, &["type", "mode"]),
        mode => mode,
    };
    json!({
        "cwd": field(result, &["cwd"])
            .or_else(|| field(thread, &["cwd"]))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty()),
        "name": title(field(thread, &["name", "threadName", "thread_name"])),
        "preview": title(field(thread, &["preview"])),
        "effort": field(result, &["reasoningEffort", "reasoning_effort"])
            .or_else(|| field(thread, &["reasoningEffort", "reasoning_effort"]))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        "approvalPolicy": setting(
            &["untrusted", "on-request", "on-failure", "never"],
            field(result, &["approvalPolicy", "approval_policy"]),
        ),
        "sandboxMode": setting(
            &["read-only", "workspace-write", "danger-full-access"],
            sandbox,
        ),
    })
}
fn carry_resumed(result: &mut Value) {
    let meta = resumed(result);
    let Some(thread) = result.get_mut("thread").and_then(Value::as_object_mut) else {
        return;
    };
    let turns = thread.entry("turns").or_insert(Value::Null);
    if !turns.is_array() {
        *turns = json!([]);
    }
    if let Some(turns) = turns.as_array_mut() {
        turns.insert(0, json!({ RESUMED: meta }));
    }
}
/// Fill what the caller left unset from what Codex reported. A requested value was
/// sent with the resume and stays as asked.
fn hydrate(m: &HarnessManager, id: &str, meta: &Value) {
    m.publish(id, None, |r| {
        let mut thread = r.state.snapshot.thread.clone();
        let untitled = thread.title == thread.provider.display_name();
        if let Some(title) =
            string(meta, "name").or_else(|| string(meta, "preview").filter(|_| untitled))
        {
            thread.title = title;
        }
        if thread.cwd.is_none() {
            thread.cwd = string(meta, "cwd");
        }
        if let ProviderSettings::Codex(s) = &mut thread.settings {
            // The thread already runs with these, so the next turn must not send them
            // as a change: a bare sandbox policy would drop the configured roots.
            let applied = r.codex_applied.get_or_insert_with(Default::default);
            for (slot, running, key) in [
                (&mut s.effort, &mut applied.effort, "effort"),
                (
                    &mut s.approval_policy,
                    &mut applied.approval_policy,
                    "approvalPolicy",
                ),
                (
                    &mut s.sandbox_mode,
                    &mut applied.sandbox_mode,
                    "sandboxMode",
                ),
            ] {
                if slot.is_none()
                    && let Some(value) = string(meta, key)
                {
                    *running = Some(value.clone());
                    *slot = Some(value);
                }
            }
        }
        if thread == r.state.snapshot.thread {
            return None;
        }
        thread.updated_at = now();
        Some(Payload::ThreadUpdated { thread })
    });
}
pub(super) async fn start(
    manager: &HarnessManager,
    p: &Pipe,
    id: &str,
    prompt: &str,
    cwd: Option<&str>,
    s: &CodexSettings,
    previous: &CodexSettings,
) -> Result<String> {
    let mut v = params(cwd, s);
    v["threadId"] = json!(id);
    v["input"] = json!([{"type":"text","text":prompt}]);
    // A bare policy replaces the writable roots and network access the user configured,
    // so send one only when the mode differs from what the thread already runs with.
    if let Some(mode) = sandbox(s)?
        && s.sandbox_mode != previous.sandbox_mode
    {
        v["sandboxPolicy"] = json!({"type":mode});
    }
    if let Some(e) = &s.effort {
        v["effort"] = json!(e);
    }
    if previous.service_tier.is_some() && s.service_tier.is_none() {
        v["serviceTier"] = Value::Null;
    }
    let reset_sandbox = previous.sandbox_mode.is_some() && s.sandbox_mode.is_none();
    let reset_policy = previous.approval_policy.is_some() && s.approval_policy.is_none();
    let reset_model = previous.model.is_some() && s.model.is_none();
    let reset_effort = previous.effort.is_some() && s.effort.is_none();
    if reset_sandbox || reset_policy || reset_model || reset_effort {
        // Codex resolves workspace trust, managed policy and model defaults at
        // thread start. An ephemeral thread has no inherited turn overrides.
        let mut params = json!({"ephemeral": true, "cwd": cwd});
        if let Some(model) = &s.model {
            params["model"] = json!(model);
        }
        let defaults = call(p, "thread/start", params).await?;
        let temp_id = defaults["thread"]["id"]
            .as_str()
            .ok_or("missing ephemeral thread.id")?;
        if temp_id == id {
            return Err("expected a new ephemeral thread".into());
        }
        call(p, "thread/unsubscribe", json!({"threadId": temp_id})).await?;
        for (reset, source, target) in [
            (reset_sandbox, "sandbox", "sandboxPolicy"),
            (reset_policy, "approvalPolicy", "approvalPolicy"),
            (reset_model, "model", "model"),
        ] {
            if reset {
                v[target] = defaults
                    .get(source)
                    .filter(|value| !value.is_null())
                    .ok_or_else(|| format!("Codex did not resolve {source}"))?
                    .clone();
            }
        }
        if reset_effort {
            let effort = match string(&defaults, "reasoningEffort") {
                Some(effort) => effort,
                None => manager
                    .inner
                    .codex
                    .models(manager)
                    .await?
                    .into_iter()
                    .find(|m| defaults["model"] == m.id)
                    .and_then(|m| m.default_effort)
                    .ok_or("missing Codex default effort")?,
            };
            v["effort"] = json!(effort);
        }
    }
    manager.ensure_visible(id)?;
    string(&call(p, "turn/start", v).await?["turn"], "id").ok_or_else(|| "missing turn.id".into())
}
fn text_parts(v: &Value) -> String {
    array(v)
        .filter_map(|b| b.as_str().or_else(|| b["text"].as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}
/// One patch as diff text. Codex leaves the file out of each per-file diff, so a patch
/// over several files names them. A single-file patch stays exactly as Codex sent it.
fn changes(v: &Value) -> String {
    let several = array(v).filter(|c| c["diff"].is_string()).count() > 1;
    let mut out = String::new();
    for c in array(v) {
        let Some(diff) = c["diff"].as_str() else {
            continue;
        };
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let headed = diff.starts_with("--- ") || diff.starts_with("diff --git ");
        if several
            && !headed
            && let Some(path) = c["path"].as_str().filter(|p| !p.is_empty())
        {
            out.push_str(&format!("--- {path}\n+++ {path}\n"));
        }
        out.push_str(diff);
    }
    out
}
/// Tool arguments and results are arbitrary JSON. Text stays as it is.
fn plain(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => None,
        Value::Object(o) if o.is_empty() => None,
        other => Some(other.to_string()),
    }
    .filter(|s| !s.trim().is_empty())
}
/// What a tool card shows: the search or the arguments, then the result and the error.
fn tool_text(v: &Value) -> String {
    let action = &v["action"];
    let query = plain(&v["query"])
        .or_else(|| plain(&action["query"]))
        .or_else(|| Some(text_parts(&action["queries"])).filter(|s| !s.is_empty()))
        .or_else(|| plain(&action["url"]))
        .or_else(|| plain(&action["pattern"]));
    let result = &v["result"];
    let output = match result {
        // Only the text of an MCP result is shown. Its images stay in `metadata`.
        Value::Object(o) if o.contains_key("content") || o.contains_key("structuredContent") => {
            Some(text_parts(&result["content"]))
                .filter(|s| !s.is_empty())
                .or_else(|| plain(&result["structuredContent"]))
        }
        other => plain(other),
    }
    .or_else(|| Some(text_parts(&v["contentItems"])).filter(|s| !s.is_empty()));
    let error = string(&v["error"], "message").or_else(|| string(v, "error"));
    [query, plain(&v["arguments"]), output, error]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
}
fn tool_name(v: &Value) -> Option<String> {
    let named = |keys: &[&str]| {
        field(v, keys)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    match (named(&["server", "namespace"]), named(&["tool"])) {
        (Some(scope), Some(tool)) => Some(format!("{scope}/{tool}")),
        (_, Some(tool)) => Some(tool.into()),
        _ => (v["type"] == "webSearch").then(|| "web_search".into()),
    }
}
fn native_item(v: &Value, turn: Option<&str>) -> Option<ChatItem> {
    let native = v["type"].as_str()?;
    let kind = match native {
        "agentMessage" | "userMessage" => ChatItemKind::Message,
        "reasoning" => ChatItemKind::Reasoning,
        "commandExecution" => ChatItemKind::Command,
        "fileChange" => ChatItemKind::FileChange,
        "plan" => ChatItemKind::Plan,
        "collabAgentToolCall" => ChatItemKind::Subagent,
        "mcpToolCall" | "dynamicToolCall" | "webSearch" => ChatItemKind::ToolCall,
        _ => ChatItemKind::Artifact,
    };
    let mut i = item(string(v, "id")?, turn, kind, v.clone());
    i.role = match (native, kind) {
        ("userMessage", _) => ChatRole::User,
        (_, ChatItemKind::Command | ChatItemKind::FileChange | ChatItemKind::ToolCall) => {
            ChatRole::Tool
        }
        _ => ChatRole::Assistant,
    };
    i.text = if kind == ChatItemKind::ToolCall {
        tool_text(v)
    } else {
        string(v, "text")
            .or_else(|| string(v, "aggregatedOutput"))
            .unwrap_or_else(|| {
                [text_parts(&v["summary"]), text_parts(&v["content"])]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
    };
    if kind == ChatItemKind::Artifact {
        if i.text.trim().is_empty() {
            i.text = field(v, &["review", "revisedPrompt", "savedPath", "path"])
                .and_then(plain)
                .unwrap_or_default();
        }
        // Bookkeeping such as a context compaction has nothing to show as a card.
        if i.text.trim().is_empty() {
            return None;
        }
    }
    i.command = string(v, "command");
    i.cwd = string(v, "cwd");
    i.tool_name = tool_name(v);
    i.status = string(v, "status");
    if kind == ChatItemKind::FileChange {
        i.diff = Some(changes(&v["changes"]));
    }
    Some(i)
}
pub(super) fn restore(m: &HarnessManager, id: &str, turns: &Value) {
    for t in array(turns) {
        if let Some(meta) = t.get(RESUMED) {
            hydrate(m, id, meta);
            continue;
        }
        let tid = t["id"].as_str();
        for v in array(&t["items"]) {
            if let Some(item) = native_item(v, tid) {
                m.publish_event(id, tid, Payload::ItemUpserted { item });
            }
        }
        if t["status"] == "inProgress"
            && let Some(turn) = tid
        {
            m.publish_event(
                id,
                tid,
                Payload::TurnStarted {
                    turn_id: turn.into(),
                    model: None,
                },
            );
        }
    }
}
fn idle(m: &HarnessManager, p: &Pipe) -> bool {
    !m.threads()
        .values()
        .any(|t| t.generation == p.generation && t.state.snapshot.thread.active_turn_id.is_some())
}

fn frame(m: &HarnessManager, p: &Arc<Pipe>, v: Value) {
    match (v.get("id"), v["method"].as_str()) {
        (Some(id), None) => {
            let result = if let Some(error) = v.get("error") {
                Err(string(error, "message").unwrap_or_else(|| "rpc_error".into()))
            } else {
                v.get("result")
                    .cloned()
                    .ok_or_else(|| "missing rpc result".into())
            };
            p.reply(&id.to_string(), result, m);
        }
        (Some(id), Some(method)) => approval(m, p, id, method, &v["params"]),
        (None, Some(method)) => notify(m, p, method, &v["params"]),
        _ => {}
    }
}
/// What a notification changes. Only `Event` is a harness event of its own.
// One lives at a time, between parsing a line and applying it, and nearly all
// of them are `Event`; boxing it would cost an allocation per streamed delta.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
enum Update {
    Event(Payload),
    Title(String),
    /// An error Codex is retrying by itself. It is a notice, not a failed turn.
    Retrying(String),
}
/// `existing` is the item as the thread snapshot holds it. An upsert replaces the
/// whole item, so a partial update starts from that copy.
fn update(
    method: &str,
    v: &Value,
    turn: Option<&str>,
    existing: impl Fn(&str) -> Option<ChatItem>,
) -> Option<Update> {
    let delta = || Some((string(v, "itemId")?, string(v, "delta")?));
    let running = |id: String, kind: ChatItemKind, native: Value| {
        let mut i = item(id, turn, kind, native);
        i.status = Some("inProgress".into());
        i
    };
    Some(Update::Event(match method {
        "turn/started" => Payload::TurnStarted {
            turn_id: turn?.into(),
            model: string(v, "model"),
        },
        "turn/completed" => Payload::TurnCompleted {
            turn_id: turn?.into(),
            status: string(&v["turn"], "status")?,
            error: string(&v["turn"]["error"], "message").or_else(|| string(&v["turn"], "error")),
        },
        "item/started" | "item/completed" => Payload::ItemUpserted {
            item: native_item(&v["item"], turn)?,
        },
        "item/agentMessage/delta" => {
            let (item_id, delta) = delta()?;
            Payload::TextDelta { item_id, delta }
        }
        "item/plan/delta" => {
            let (item_id, delta) = delta()?;
            if existing(&item_id).is_some() {
                Payload::TextDelta { item_id, delta }
            } else {
                // A text delta for an item nobody announced would open a message.
                let mut i = running(item_id, ChatItemKind::Plan, json!({"type":"plan"}));
                i.text = delta;
                Payload::ItemUpserted { item: i }
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            let (item_id, delta) = delta()?;
            Payload::ReasoningDelta { item_id, delta }
        }
        "item/reasoning/summaryPartAdded" => {
            let item_id = string(v, "itemId")?;
            // The first part has nothing before it to be set apart from.
            existing(&item_id).filter(|i| !i.text.is_empty() && !i.text.ends_with("\n\n"))?;
            Payload::ReasoningDelta {
                item_id,
                delta: "\n\n".into(),
            }
        }
        "item/commandExecution/outputDelta" => {
            let (item_id, delta) = delta()?;
            Payload::CommandOutputDelta { item_id, delta }
        }
        "item/fileChange/patchUpdated" => {
            let item_id = string(v, "itemId")?;
            let mut i = existing(&item_id).unwrap_or_else(|| {
                let native = json!({"type":"fileChange","id":item_id});
                let mut i = running(item_id.clone(), ChatItemKind::FileChange, native);
                i.role = ChatRole::Tool;
                i
            });
            i.diff = Some(changes(&v["changes"]));
            if i.metadata.is_object() {
                i.metadata["changes"] = v["changes"].clone();
            }
            if i.turn_id.is_none() {
                i.turn_id = turn.map(str::to_owned);
            }
            Payload::ItemUpserted { item: i }
        }
        "item/mcpToolCall/progress" => {
            let item_id = string(v, "itemId")?;
            let message = string(v, "message").filter(|s| !s.trim().is_empty())?;
            let mut i = existing(&item_id).unwrap_or_else(|| {
                let native = json!({"type":"mcpToolCall","id":item_id});
                let mut i = running(item_id.clone(), ChatItemKind::ToolCall, native);
                i.role = ChatRole::Tool;
                i
            });
            // The completed item replaces this text with the arguments and the result.
            if !i.text.is_empty() && !i.text.ends_with('\n') {
                i.text.push('\n');
            }
            i.text.push_str(&message);
            Payload::ItemUpserted { item: i }
        }
        "turn/plan/updated" => Payload::PlanUpdated {
            explanation: string(v, "explanation"),
            steps: serde_json::from_value(v["plan"].clone()).ok()?,
        },
        "turn/diff/updated" => Payload::DiffUpdated {
            diff: string(v, "diff")?,
        },
        "thread/tokenUsage/updated" => {
            let u = &v["tokenUsage"];
            let mut usage = usage(u.get("last").unwrap_or(&u["total"]));
            usage.model_context_window = u["modelContextWindow"].as_u64();
            Payload::TokenUsageUpdated { usage }
        }
        "thread/name/updated" => {
            let name = field(v, &["threadName", "thread_name", "name"]);
            return title(name).map(Update::Title);
        }
        "error" => {
            let message = string(&v["error"], "message")
                .or_else(|| string(v, "error"))
                .or_else(|| string(v, "message"))
                .filter(|s| !s.trim().is_empty())?;
            let retry = field(v, &["willRetry", "will_retry"]).and_then(Value::as_bool);
            if retry == Some(true) {
                return Some(Update::Retrying(message));
            }
            Payload::Error {
                code: "codex_error".into(),
                message,
            }
        }
        _ => return None,
    }))
}
fn apply(m: &HarnessManager, id: &str, turn: Option<&str>, update: Update) {
    match update {
        Update::Title(title) => m.publish(id, None, |r| {
            let mut thread = r.state.snapshot.thread.clone();
            if thread.title == title {
                return None;
            }
            thread.title = title;
            thread.updated_at = now();
            Some(Payload::ThreadUpdated { thread })
        }),
        Update::Retrying(message) => {
            m.modify_summary(id, |t| t.last_error = Some(format!("{RETRYING}{message}")))
        }
        Update::Event(payload) => {
            // A turn boundary and an error set `last_error` themselves. Anything else
            // arriving after a retry notice means the retry worked.
            let moved = !matches!(
                payload,
                Payload::TurnStarted { .. } | Payload::TurnCompleted { .. } | Payload::Error { .. }
            );
            let retrying =
                |last: &Option<String>| last.as_deref().is_some_and(|e| e.starts_with(RETRYING));
            if moved
                && m.threads()
                    .get(id)
                    .is_some_and(|r| retrying(&r.state.snapshot.thread.last_error))
            {
                m.modify_summary(id, |t| {
                    if retrying(&t.last_error) {
                        t.last_error = None;
                    }
                });
            }
            m.publish_event(id, turn, payload);
        }
    }
}
fn notify(m: &HarnessManager, p: &Pipe, method: &str, v: &Value) {
    let Some(id) = v["threadId"].as_str() else {
        return;
    };
    if !m.belongs(id, p) {
        return;
    }
    if method == "serverRequest/resolved" {
        m.cancel_native(p, &v["requestId"], Some(id));
        return;
    }
    let turn = v["turnId"].as_str().or_else(|| v["turn"]["id"].as_str());
    let existing = |item: &str| {
        let threads = m.threads();
        let items = &threads.get(id)?.state.snapshot.items;
        items.iter().rev().find(|i| i.id == item).cloned()
    };
    let Some(update) = update(method, v, turn, existing) else {
        return;
    };
    apply(m, id, turn, update);
    if method == "turn/completed" && p.retired.load(Ordering::Acquire) && idle(m, p) {
        p.stop.send_replace(true);
    }
}
fn approval(m: &HarnessManager, p: &Arc<Pipe>, rpc_id: &Value, method: &str, v: &Value) {
    let kind = match method {
        "item/commandExecution/requestApproval" => ApprovalKind::CommandExecution,
        "item/fileChange/requestApproval" => ApprovalKind::FileChange,
        "item/permissions/requestApproval" => ApprovalKind::Permissions,
        "item/tool/requestUserInput" => ApprovalKind::UserInput,
        "mcpServer/elicitation/request" => ApprovalKind::McpElicitation,
        _ => {
            let reply =
                json!({"id":rpc_id,"error":{"code":-32601,"message":"Unsupported request"}});
            let p = p.clone();
            tokio::spawn(async move {
                let _ = p.send(reply).await;
            });
            return;
        }
    };
    let thread = v["threadId"].as_str().unwrap_or_default();
    let mut a = request(thread, string(v, "turnId"), Provider::Codex, kind, method);
    a.description = string(v, "reason");
    a.item_id = string(v, "itemId");
    a.command = string(v, "command");
    a.cwd = string(v, "cwd");
    if kind == ApprovalKind::FileChange {
        a.diff = m.threads().get(thread).and_then(|r| {
            r.state
                .snapshot
                .items
                .iter()
                .find(|i| Some(&i.id) == a.item_id.as_ref())
                .and_then(|i| i.diff.clone())
        });
    }
    if v["kind"] == "humanCommand" {
        a.options.retain(|o| o.id != "accept_session");
    }
    if kind == ApprovalKind::Permissions {
        a.tool_input = v.get("permissions").cloned();
    } else if kind == ApprovalKind::CommandExecution {
        a.tool_input = Some(v.clone());
    }
    a.questions = array(&v["questions"])
        .filter_map(|q| {
            Some(UserInputQuestion {
                id: string(q, "id")?,
                header: string(q, "header")?,
                question: string(q, "question")?,
                multi_select: false,
                is_secret: q["isSecret"].as_bool().unwrap_or(false),
                options: serde_json::from_value(q["options"].clone()).unwrap_or_default(),
            })
        })
        .collect();
    let permissions = v["permissions"].clone();
    let id = rpc_id.clone();
    let auto_resolution = v["autoResolutionMs"].as_u64().map(Duration::from_millis);
    let lifetime = auto_resolution.unwrap_or(APPROVAL_TIMEOUT);
    m.approval(p, id.clone(), a, lifetime, move |d| {
        let decision = match d.as_ref().map(|r| r.decision.as_str()) {
            Some("accept") => "accept",
            Some("accept_session") => "acceptForSession",
            Some("cancel") => "cancel",
            // Nobody refused, so end the turn instead of letting the agent work around
            // a "no". A request Codex resolves on its own schedule keeps its default.
            Some(TIMEOUT_DECISION) if auto_resolution.is_none() => "cancel",
            _ => "decline",
        };
        let accept = matches!(decision, "accept" | "acceptForSession");
        let result = match kind {
            ApprovalKind::Permissions => {
                // A client may narrow the requested profile. The registry validates the subset.
                let grant = if accept && permissions.is_object() {
                    d.and_then(|r| r.updated_input).unwrap_or(permissions)
                } else {
                    json!({})
                };
                let mut result = json!({"permissions":grant});
                if decision == "acceptForSession" {
                    result["scope"] = json!("session");
                }
                result
            }
            ApprovalKind::UserInput => {
                let mut answers = json!({});
                if accept && let Some(map) = d.and_then(|r| r.answers) {
                    for (k, v) in map {
                        answers[k] = json!({"answers":v});
                    }
                }
                json!({"answers":answers})
            }
            ApprovalKind::McpElicitation => {
                let mut v = json!({"action":decision});
                if accept {
                    v["content"] = d.and_then(|r| r.updated_input).unwrap_or(Value::Null);
                }
                v
            }
            _ => json!({"decision":decision}),
        };
        json!({"id":id,"result":result})
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<ChatItem> {
        None
    }
    fn event(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> Payload {
        match update(method, &v, Some("turn"), existing) {
            Some(Update::Event(payload)) => payload,
            other => panic!("{method} gave {other:?}"),
        }
    }
    fn upserted(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> ChatItem {
        match event(method, v, existing) {
            Payload::ItemUpserted { item } => item,
            other => panic!("{method} gave {other:?}"),
        }
    }
    fn open_thread(m: &HarnessManager, settings: CodexSettings) -> String {
        let id = uid();
        let thread = HarnessThreadSummary {
            thread_id: id.clone(),
            native_resume_id: Some(id.clone()),
            provider: Provider::Codex,
            title: Provider::Codex.display_name().into(),
            cwd: None,
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: ProviderSettings::Codex(settings),
            pending_approval_count: 0,
            epoch: m.inner.epoch.clone(),
            last_seq: 0,
            last_completed_seq: None,
            updated_at: now(),
            model: None,
            last_error: None,
            remote_shared: true,
        };
        m.insert(thread, String::new()).unwrap();
        id
    }
    fn manager() -> HarnessManager {
        HarnessManager::with_binaries("no-codex", "no-claude", "no-agy")
    }

    #[test]
    fn native_item_renders_mcp_tool_calls() {
        let started = native_item(
            &json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues",
                "status":"inProgress","arguments":{"q":"한글 검색"},"result":null,"error":null}),
            Some("turn"),
        )
        .unwrap();
        assert_eq!(started.kind, ChatItemKind::ToolCall);
        assert_eq!(started.role, ChatRole::Tool);
        assert_eq!(started.tool_name.as_deref(), Some("github/search_issues"));
        assert_eq!(started.status.as_deref(), Some("inProgress"));
        assert_eq!(started.turn_id.as_deref(), Some("turn"));
        assert_eq!(started.text, r#"{"q":"한글 검색"}"#);

        let done = native_item(
            &json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues",
                "status":"completed","arguments":{"q":"x"},
                "result":{"content":[{"type":"text","text":"3 issues"},{"type":"image","data":"AAAA"}],
                    "structuredContent":{"count":3}}}),
            None,
        )
        .unwrap();
        assert_eq!(done.text, "{\"q\":\"x\"}\n\n3 issues");

        let structured = native_item(
            &json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","arguments":"raw",
                "result":{"content":[],"structuredContent":{"count":3}}}),
            None,
        )
        .unwrap();
        assert_eq!(structured.text, "raw\n\n{\"count\":3}");

        let failed = native_item(
            &json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"failed",
                "arguments":{},"result":null,"error":{"message":"server timed out"}}),
            None,
        )
        .unwrap();
        assert_eq!(failed.text, "server timed out");
        assert_eq!(failed.status.as_deref(), Some("failed"));
    }

    #[test]
    fn native_item_renders_searches_and_dynamic_tools() {
        let search = native_item(
            &json!({"type":"webSearch","id":"ws","query":"rust let chains",
                "action":{"type":"search","query":"rust let chains","queries":null}}),
            None,
        )
        .unwrap();
        assert_eq!(search.kind, ChatItemKind::ToolCall);
        assert_eq!(search.role, ChatRole::Tool);
        assert_eq!(search.text, "rust let chains");
        assert_eq!(search.tool_name.as_deref(), Some("web_search"));

        let queries = native_item(
            &json!({"type":"webSearch","id":"ws","query":"",
                "action":{"type":"search","query":null,"queries":["a","b"]}}),
            None,
        )
        .unwrap();
        assert_eq!(queries.text, "a\nb");
        let page = native_item(
            &json!({"type":"webSearch","id":"ws","query":"",
                "action":{"type":"openPage","url":"https://example.com"}}),
            None,
        )
        .unwrap();
        assert_eq!(page.text, "https://example.com");

        let dynamic = native_item(
            &json!({"type":"dynamicToolCall","id":"dyn","namespace":"ide","tool":"open_file",
                "status":"completed","success":true,"arguments":{"path":"a.rs"},
                "contentItems":[{"type":"inputText","text":"opened"}]}),
            None,
        )
        .unwrap();
        assert_eq!(dynamic.role, ChatRole::Tool);
        assert_eq!(dynamic.tool_name.as_deref(), Some("ide/open_file"));
        assert_eq!(dynamic.text, "{\"path\":\"a.rs\"}\n\nopened");
        let bare = native_item(
            &json!({"type":"dynamicToolCall","id":"dyn","namespace":null,"tool":"ping","arguments":null}),
            None,
        )
        .unwrap();
        assert_eq!(bare.tool_name.as_deref(), Some("ping"));
        assert_eq!(bare.text, "");
    }

    #[test]
    fn native_item_never_emits_an_empty_artifact() {
        for native in [
            json!({"type":"contextCompaction","id":"x"}),
            json!({"type":"sleep","id":"x","durationMs":10}),
            json!({"type":"hookPrompt","id":"x","fragments":[]}),
            json!({"type":"somethingNew","id":"x","text":"  "}),
        ] {
            assert!(native_item(&native, None).is_none(), "{native}");
        }
        let review = native_item(
            &json!({"type":"enteredReviewMode","id":"x","review":"current changes"}),
            None,
        )
        .unwrap();
        assert_eq!(review.kind, ChatItemKind::Artifact);
        assert_eq!(review.text, "current changes");
        let image = native_item(
            &json!({"type":"imageView","id":"x","path":"/tmp/a.png"}),
            None,
        )
        .unwrap();
        assert_eq!(image.text, "/tmp/a.png");

        // The kinds that carry their content elsewhere keep arriving with no text.
        let command = native_item(
            &json!({"type":"commandExecution","id":"c","command":"ls"}),
            None,
        )
        .unwrap();
        assert_eq!((command.role, command.text.as_str()), (ChatRole::Tool, ""));
        assert_eq!(command.command.as_deref(), Some("ls"));
        let user = native_item(
            &json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"안녕"}]}),
            None,
        )
        .unwrap();
        assert_eq!((user.role, user.text.as_str()), (ChatRole::User, "안녕"));
    }

    #[test]
    fn changes_name_each_file_of_a_multi_file_patch() {
        let patch = json!([
            {"path":"src/a.rs","kind":{"type":"update"},"diff":"@@ -1 +1 @@\n-a\n+b\n"},
            {"path":"문서/b.md","kind":{"type":"add"},"diff":"+new"},
            {"path":"c.rs","kind":{"type":"update"},"diff":"--- c.rs\n+++ c.rs\n@@ -1 +1 @@\n-c\n+d"},
            {"path":"d.rs","kind":{"type":"update"},"diff":"diff --git a/d.rs b/d.rs\n--- a/d.rs\n+++ b/d.rs\n+e"},
            {"path":"skipped.rs","kind":{"type":"delete"}},
        ]);
        assert_eq!(
            changes(&patch),
            "--- src/a.rs\n+++ src/a.rs\n@@ -1 +1 @@\n-a\n+b\n\
             --- 문서/b.md\n+++ 문서/b.md\n+new\n\
             --- c.rs\n+++ c.rs\n@@ -1 +1 @@\n-c\n+d\n\
             diff --git a/d.rs b/d.rs\n--- a/d.rs\n+++ b/d.rs\n+e"
        );
        // One file is passed through untouched.
        assert_eq!(changes(&json!([{"path":"f","diff":"+edit"}])), "+edit");
        assert_eq!(changes(&json!([])), "");
        assert_eq!(changes(&Value::Null), "");

        let item = native_item(
            &json!({"type":"fileChange","id":"f","status":"completed","changes":[
                {"path":"a","diff":"+1"},{"path":"b","diff":"+2"}]}),
            None,
        )
        .unwrap();
        assert_eq!(
            item.diff.as_deref(),
            Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2")
        );
        assert_eq!(item.role, ChatRole::Tool);
    }

    #[test]
    fn notifications_that_used_to_be_dropped_are_parsed() {
        // error
        assert_eq!(
            event(
                "error",
                json!({"threadId":"t","turnId":"turn","willRetry":false,
                    "error":{"message":"usage limit reached","codexErrorInfo":null}}),
                none
            ),
            Payload::Error {
                code: "codex_error".into(),
                message: "usage limit reached".into()
            }
        );
        for retry in [
            json!({"willRetry":true,"error":{"message":"Reconnecting... 1/5"}}),
            json!({"will_retry":true,"error":{"message":"Reconnecting... 1/5"}}),
        ] {
            assert_eq!(
                update("error", &retry, None, none),
                Some(Update::Retrying("Reconnecting... 1/5".into()))
            );
        }
        assert_eq!(update("error", &json!({"error":{}}), None, none), None);

        // thread/name/updated
        assert_eq!(
            update(
                "thread/name/updated",
                &json!({"threadId":"t","threadName":" 로그인 버그 수정 \n"}),
                None,
                none
            ),
            Some(Update::Title("로그인 버그 수정".into()))
        );
        assert_eq!(
            update(
                "thread/name/updated",
                &json!({"threadId":"t","threadName":null}),
                None,
                none
            ),
            None
        );

        // item/plan/delta
        let plan = upserted(
            "item/plan/delta",
            json!({"itemId":"plan","delta":"1. Read"}),
            none,
        );
        assert_eq!(
            (plan.kind, plan.text.as_str()),
            (ChatItemKind::Plan, "1. Read")
        );
        assert_eq!(plan.status.as_deref(), Some("inProgress"));
        assert_eq!(plan.turn_id.as_deref(), Some("turn"));
        assert_eq!(
            event(
                "item/plan/delta",
                json!({"itemId":"plan","delta":" files"}),
                |_| Some(plan.clone())
            ),
            Payload::TextDelta {
                item_id: "plan".into(),
                delta: " files".into()
            }
        );

        // item/reasoning/summaryPartAdded
        let mut reasoning = item(
            "r".into(),
            Some("turn"),
            ChatItemKind::Reasoning,
            Value::Null,
        );
        let part = json!({"itemId":"r","summaryIndex":1});
        assert_eq!(
            update("item/reasoning/summaryPartAdded", &part, None, none),
            None
        );
        assert_eq!(
            update("item/reasoning/summaryPartAdded", &part, None, |_| Some(
                reasoning.clone()
            )),
            None
        );
        reasoning.text = "**First**".into();
        assert_eq!(
            event("item/reasoning/summaryPartAdded", part.clone(), |_| Some(
                reasoning.clone()
            )),
            Payload::ReasoningDelta {
                item_id: "r".into(),
                delta: "\n\n".into()
            }
        );
        reasoning.text.push_str("\n\n");
        assert_eq!(
            update("item/reasoning/summaryPartAdded", &part, None, |_| Some(
                reasoning.clone()
            )),
            None
        );

        // item/mcpToolCall/progress
        let call = native_item(
            &json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"inProgress",
                "arguments":{"n":1}}),
            Some("turn"),
        )
        .unwrap();
        let progress = json!({"itemId":"mcp","message":"50%"});
        let shown = upserted("item/mcpToolCall/progress", progress.clone(), |_| {
            Some(call.clone())
        });
        assert_eq!(shown.text, "{\"n\":1}\n50%");
        assert_eq!(shown.tool_name.as_deref(), Some("s/t"));
        assert_eq!(shown.status.as_deref(), Some("inProgress"));
        let orphan = upserted("item/mcpToolCall/progress", progress, none);
        assert_eq!(
            (orphan.kind, orphan.role),
            (ChatItemKind::ToolCall, ChatRole::Tool)
        );
        assert_eq!(orphan.text, "50%");
        assert_eq!(
            update(
                "item/mcpToolCall/progress",
                &json!({"itemId":"mcp","message":""}),
                None,
                none
            ),
            None
        );

        // Unknown and incomplete notifications still produce nothing.
        assert_eq!(
            update("thread/compacted", &json!({"threadId":"t"}), None, none),
            None
        );
        assert_eq!(
            update(
                "item/agentMessage/delta",
                &json!({"itemId":"m"}),
                None,
                none
            ),
            None
        );
        assert_eq!(
            event(
                "item/agentMessage/delta",
                json!({"itemId":"m","delta":"hi"}),
                none
            ),
            Payload::TextDelta {
                item_id: "m".into(),
                delta: "hi".into()
            }
        );
    }

    #[test]
    fn patch_updates_keep_the_file_change_item() {
        let started = native_item(
            &json!({"type":"fileChange","id":"file","status":"inProgress",
                "changes":[{"path":"a","kind":{"type":"update"},"diff":"+old"}]}),
            Some("turn"),
        )
        .unwrap();
        let params = json!({"threadId":"t","turnId":"turn","itemId":"file","changes":[
            {"path":"a","kind":{"type":"update"},"diff":"+1"},
            {"path":"b","kind":{"type":"add"},"diff":"+2"}]});
        let patched = upserted("item/fileChange/patchUpdated", params.clone(), |id| {
            (id == "file").then(|| started.clone())
        });
        assert_eq!(patched.status.as_deref(), Some("inProgress"));
        assert_eq!(patched.role, ChatRole::Tool);
        assert_eq!(patched.kind, ChatItemKind::FileChange);
        assert_eq!(patched.timestamp, started.timestamp);
        assert_eq!(
            patched.diff.as_deref(),
            Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2")
        );
        assert_eq!(patched.metadata["type"], "fileChange");
        assert_eq!(patched.metadata["changes"], params["changes"]);

        // Without an announced item the patch still opens a running file change.
        let fresh = upserted("item/fileChange/patchUpdated", params, none);
        assert_eq!(
            (fresh.kind, fresh.role),
            (ChatItemKind::FileChange, ChatRole::Tool)
        );
        assert_eq!(fresh.status.as_deref(), Some("inProgress"));
        assert_eq!(fresh.turn_id.as_deref(), Some("turn"));
        assert!(fresh.diff.is_some());
    }

    #[test]
    fn resume_reply_metadata_accepts_both_spellings() {
        let camel = resumed(&json!({
            "thread":{"id":"t","name":null,"preview":"\n  로그인 버그를 고쳐줘\n자세히","cwd":"/thread/cwd"},
            "cwd":"/프로젝트/앱","model":"m","reasoningEffort":"high","approvalPolicy":"on-request",
            "sandbox":{"type":"workspaceWrite","writableRoots":["/x"],"networkAccess":true}
        }));
        assert_eq!(
            camel,
            json!({"cwd":"/프로젝트/앱","name":null,"preview":"로그인 버그를 고쳐줘","effort":"high",
                "approvalPolicy":"on-request","sandboxMode":"workspace-write"})
        );
        let snake = resumed(&json!({
            "thread":{"id":"t","name":"Fix login","preview":"p","cwd":"/thread/cwd","reasoning_effort":"low"},
            "approval_policy":"on_request","sandbox_policy":{"mode":"danger_full_access"}
        }));
        assert_eq!(
            snake,
            json!({"cwd":"/thread/cwd","name":"Fix login","preview":"p","effort":"low",
                "approvalPolicy":"on-request","sandboxMode":"danger-full-access"})
        );
        assert_eq!(
            resumed(&json!({"sandbox":"read-only"}))["sandboxMode"],
            "read-only"
        );
        // Values a later turn could not send back are not adopted.
        let foreign = resumed(&json!({
            "thread":{"id":"t"},"reasoningEffort":null,
            "approvalPolicy":{"granular":{"rules":true}},"sandbox":{"type":"externalSandbox"}
        }));
        assert!(
            foreign.as_object().unwrap().values().all(Value::is_null),
            "{foreign}"
        );
        let long = resumed(&json!({"thread":{"name":"가".repeat(200)}}));
        assert_eq!(long["name"].as_str().unwrap().chars().count(), 80);
    }

    #[test]
    fn resume_reply_carries_its_metadata_in_front_of_the_turns() {
        let mut reply = json!({"thread":{"id":"t","name":"Named","turns":[{"id":"turn-1","items":[]}]},
            "cwd":"/work","approvalPolicy":"never"});
        carry_resumed(&mut reply);
        let turns = reply["thread"]["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0][RESUMED]["name"], "Named");
        assert_eq!(turns[0][RESUMED]["cwd"], "/work");
        assert_eq!(turns[0][RESUMED]["approvalPolicy"], "never");
        assert_eq!(turns[1], json!({"id":"turn-1","items":[]}));
        assert_eq!(reply["thread"]["id"], "t");

        // An older reply without turns, and one that is not a thread at all.
        let mut bare = json!({"thread":{"id":"t"},"model":"m"});
        carry_resumed(&mut bare);
        assert_eq!(bare["thread"]["turns"].as_array().unwrap().len(), 1);
        assert_eq!(bare["model"], "m");
        for mut odd in [json!({"thread":"t"}), json!({}), json!(null), json!("x")] {
            let before = odd.clone();
            carry_resumed(&mut odd);
            assert_eq!(odd, before);
        }
    }

    #[tokio::test]
    async fn restore_hydrates_what_the_caller_left_unset() {
        let m = manager();
        let meta = json!({"cwd":"/work","name":null,"preview":"first prompt","effort":"high",
            "approvalPolicy":"on-request","sandboxMode":"workspace-write"});
        let turns = json!([
            { RESUMED: meta },
            {"id":"turn-1","status":"completed","items":[
                {"type":"userMessage","id":"u","content":[{"type":"text","text":"first prompt"}]},
                {"type":"contextCompaction","id":"compact"},
                {"type":"webSearch","id":"ws","query":"q"}]}
        ]);

        let blank = open_thread(&m, CodexSettings::default());
        restore(&m, &blank, &turns);
        let snap = m.get_snapshot(&blank).unwrap();
        assert_eq!(snap.thread.title, "first prompt");
        assert_eq!(snap.thread.cwd.as_deref(), Some("/work"));
        let running = CodexSettings {
            effort: Some("high".into()),
            approval_policy: Some("on-request".into()),
            sandbox_mode: Some("workspace-write".into()),
            ..Default::default()
        };
        assert_eq!(
            snap.thread.settings,
            ProviderSettings::Codex(running.clone())
        );
        // The next turn must see these as already applied, not as a change to send.
        assert_eq!(m.threads()[&blank].codex_applied, Some(running));
        let ids: Vec<_> = snap.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["u", "ws"]);
        assert!(snap.thread.active_turn_id.is_none());

        let asked = CodexSettings {
            effort: Some("low".into()),
            sandbox_mode: Some("read-only".into()),
            ..Default::default()
        };
        let chosen = open_thread(&m, asked.clone());
        m.modify_summary(&chosen, |t| {
            t.title = "my prompt".into();
            t.cwd = Some("/asked".into());
        });
        restore(&m, &chosen, &turns);
        let thread = m.get_snapshot(&chosen).unwrap().thread;
        assert_eq!(thread.title, "my prompt");
        assert_eq!(thread.cwd.as_deref(), Some("/asked"));
        let kept = CodexSettings {
            approval_policy: Some("on-request".into()),
            ..asked
        };
        assert_eq!(thread.settings, ProviderSettings::Codex(kept.clone()));
        assert_eq!(m.threads()[&chosen].codex_applied, Some(kept));

        // A name always wins, and a reply with nothing to add publishes nothing.
        restore(
            &m,
            &chosen,
            &json!([{ RESUMED: {"name":"Named by Codex"} }]),
        );
        assert_eq!(
            m.get_snapshot(&chosen).unwrap().thread.title,
            "Named by Codex"
        );
        let seq = m.get_snapshot(&chosen).unwrap().seq;
        restore(
            &m,
            &chosen,
            &json!([{ RESUMED: resumed(&json!({"thread":{"id":"t"}})) }]),
        );
        assert_eq!(m.get_snapshot(&chosen).unwrap().seq, seq);
    }

    #[tokio::test]
    async fn applied_updates_rename_and_show_retries_until_the_turn_moves() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        let last_error = || m.get_snapshot(&id).unwrap().thread.last_error;

        apply(&m, &id, None, Update::Title("새 제목".into()));
        assert_eq!(m.get_snapshot(&id).unwrap().thread.title, "새 제목");
        let seq = m.get_snapshot(&id).unwrap().seq;
        apply(&m, &id, None, Update::Title("새 제목".into()));
        assert_eq!(m.get_snapshot(&id).unwrap().seq, seq);

        apply(
            &m,
            &id,
            Some("turn"),
            Update::Retrying("Reconnecting... 1/5".into()),
        );
        assert_eq!(
            last_error().as_deref(),
            Some("codex_retry: Reconnecting... 1/5")
        );
        assert!(m.get_snapshot(&id).unwrap().items.is_empty());
        let delta = Payload::TextDelta {
            item_id: "msg".into(),
            delta: "back".into(),
        };
        apply(&m, &id, Some("turn"), Update::Event(delta));
        assert_eq!(last_error(), None);
        assert_eq!(m.get_snapshot(&id).unwrap().items[0].text, "back");

        let failed = Payload::Error {
            code: "codex_error".into(),
            message: "usage limit reached".into(),
        };
        apply(&m, &id, Some("turn"), Update::Event(failed));
        assert_eq!(
            last_error().as_deref(),
            Some("codex_error: usage limit reached")
        );
        let snap = m.get_snapshot(&id).unwrap();
        let card = snap.items.last().unwrap();
        assert_eq!(
            (card.kind, card.text.as_str()),
            (ChatItemKind::Error, "usage limit reached")
        );
        // A real error is not a retry notice and survives later events.
        let more = Payload::TextDelta {
            item_id: "msg".into(),
            delta: "!".into(),
        };
        apply(&m, &id, Some("turn"), Update::Event(more));
        assert_eq!(
            last_error().as_deref(),
            Some("codex_error: usage limit reached")
        );
    }
}
