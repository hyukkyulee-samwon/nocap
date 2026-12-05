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
    call(p, method, v).await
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
fn changes(v: &Value) -> String {
    array(v)
        .filter_map(|c| c["diff"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
fn native_item(v: &Value, turn: Option<&str>) -> Option<ChatItem> {
    let kind = match v["type"].as_str()? {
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
    i.role = match v["type"].as_str() {
        Some("userMessage") => ChatRole::User,
        Some("commandExecution" | "fileChange" | "mcpToolCall") => ChatRole::Tool,
        _ => ChatRole::Assistant,
    };
    i.text = string(v, "text")
        .or_else(|| string(v, "aggregatedOutput"))
        .unwrap_or_else(|| {
            [text_parts(&v["summary"]), text_parts(&v["content"])]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        });
    i.command = string(v, "command");
    i.cwd = string(v, "cwd");
    i.tool_name = string(v, "tool");
    i.status = string(v, "status");
    if kind == ChatItemKind::FileChange {
        i.diff = Some(changes(&v["changes"]));
    }
    Some(i)
}
pub(super) fn restore(m: &HarnessManager, id: &str, turns: &Value) {
    for t in array(turns) {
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
fn notify(m: &HarnessManager, p: &Pipe, method: &str, v: &Value) {
    let Some(id) = v["threadId"].as_str() else {
        return;
    };
    if !m.belongs(id, p) {
        return;
    }
    let turn = v["turnId"].as_str().or_else(|| v["turn"]["id"].as_str());
    let delta = || Some((string(v, "itemId")?, string(v, "delta")?));
    let payload = (|| {
        Some(match method {
            "turn/started" => Payload::TurnStarted {
                turn_id: turn?.into(),
                model: string(v, "model"),
            },
            "turn/completed" => Payload::TurnCompleted {
                turn_id: turn?.into(),
                status: string(&v["turn"], "status")?,
                error: string(&v["turn"]["error"], "message")
                    .or_else(|| string(&v["turn"], "error")),
            },
            "item/started" | "item/completed" => Payload::ItemUpserted {
                item: native_item(&v["item"], turn)?,
            },
            "item/agentMessage/delta" => {
                let (item_id, delta) = delta()?;
                Payload::TextDelta { item_id, delta }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let (item_id, delta) = delta()?;
                Payload::ReasoningDelta { item_id, delta }
            }
            "item/commandExecution/outputDelta" => {
                let (item_id, delta) = delta()?;
                Payload::CommandOutputDelta { item_id, delta }
            }
            "item/fileChange/patchUpdated" => {
                let mut i = item(
                    string(v, "itemId")?,
                    turn,
                    ChatItemKind::FileChange,
                    v.clone(),
                );
                i.diff = Some(changes(&v["changes"]));
                i.role = ChatRole::Tool;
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
            "serverRequest/resolved" => {
                m.cancel_native(p, &v["requestId"], Some(id));
                return None;
            }
            _ => return None,
        })
    })();
    if let Some(ev) = payload {
        m.publish_event(id, turn, ev);
        if method == "turn/completed" && p.retired.load(Ordering::Acquire) && idle(m, p) {
            p.stop.send_replace(true);
        }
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
