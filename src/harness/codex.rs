use super::*;
use std::collections::HashSet;
use std::fmt::Write as _;
use tokio::sync::OnceCell;

pub(super) const THREAD_COMMANDS: [&str; 6] = ["compact", "review", "fork", "side", "mcp", "skills"];
const SIDE: &str = "side";
const RESUMED: &str = "nocapResumed";
const RETRYING: &str = "codex_retry: ";
const APPROVAL_POLICIES: [&str; 3] = ["untrusted", "on-request", "never"];
const SANDBOX_MODES: [&str; 3] = ["read-only", "workspace-write", "danger-full-access"];

struct Handshake<'a> { pipe: &'a Pipe, complete: bool }
impl Drop for Handshake<'_> {
    fn drop(&mut self) { if !self.complete { self.pipe.stop.send_replace(true); } }
}

type Connection = Arc<OnceCell<Result<Arc<Pipe>>>>;

/// Identifies the on-disk `codex` executable an `app-server` was launched from, so an update can be noticed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryFingerprint {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    len: u64,
}
fn binary_fingerprint(bin: &Path) -> Option<BinaryFingerprint> {
    let resolved = cli_binary(bin)?;
    let path = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let meta = std::fs::metadata(&path).ok()?;
    Some(BinaryFingerprint { modified: meta.modified().ok(), len: meta.len(), path })
}

pub(super) struct CodexSupervisor {
    bin: PathBuf,
    current: Mutex<Connection>,
    spawned_bin: Mutex<Option<BinaryFingerprint>>,
    pub(super) lifecycle: tokio::sync::RwLock<()>,
}
impl CodexSupervisor {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self { bin, current: Mutex::default(), spawned_bin: Mutex::default(), lifecycle: Default::default() }
    }
    /// Whether the on-disk `codex` differs from the one the live `app-server` was spawned from.
    fn binary_updated(&self) -> bool {
        let Some(now) = binary_fingerprint(&self.bin) else { return false };
        lock(&self.spawned_bin).as_ref().is_some_and(|spawned| *spawned != now)
    }
    /// Retires an idle `app-server` whose `codex` binary has since been replaced (e.g. by an upgrade), so the
    /// next request spawns the new binary and its model list without restarting nocap.
    ///
    /// Takes `lifecycle` exclusively: a request that already holds the pipe (under a read guard) but has not yet
    /// marked its turn active would otherwise look idle and be closed mid-flight. Callers must not hold a
    /// `lifecycle` guard themselves.
    pub(super) async fn retire_if_updated(&self, m: &HarnessManager) {
        if !self.binary_updated() { return; }
        let _exclusive = self.lifecycle.write().await;
        if !self.binary_updated() { return; }
        let live = lock(&self.current).get().and_then(|r| r.as_ref().ok().cloned());
        if live.is_some_and(|p| p.alive() && idle(m, &p)) { self.retire(m).await; }
    }
    pub(super) async fn retire(&self, m: &HarnessManager) {
        let old = std::mem::take(&mut *lock(&self.current));
        if let Some(Ok(p)) = old.get() {
            p.retired.store(true, Ordering::Release);
            if idle(m, p) { p.close().await; }
        }
    }
    pub(super) async fn connection(&self, m: &HarnessManager) -> Result<Arc<Pipe>> {
        let cell = {
            let mut slot = lock(&self.current);
            if slot.get().is_some_and(|r| r.as_ref().is_err() || r.as_ref().is_ok_and(|p| !p.alive())) {
                *slot = Arc::default();
            }
            slot.clone()
        };
        cell.get_or_init(|| async {
            let fingerprint = binary_fingerprint(&self.bin);
            let mut cmd = cli_command(&self.bin);
            cmd.args(["app-server", "--listen", "stdio://"])
                .env_remove("OPENAI_BASE_URL").env_remove("OPENAI_API_KEY").env_remove("CODEX_API_KEY");
            let p = Pipe::spawn(cmd, m, PipeOwner::Codex, frame)?;
            let mut hs = Handshake { pipe: &p, complete: false };
            let init = async {
                call(&p, "initialize", json!({"clientInfo":{"name":"nocap","title":"nocap","version":"1.7.0"},"capabilities":{"experimentalApi":true}})).await?;
                p.send(json!({"method":"initialized"})).await
            }.await;
            if let Err(e) = init { p.close().await; return Err(e); }
            hs.complete = true;
            drop(hs);
            *lock(&self.spawned_bin) = fingerprint;
            Ok(p)
        }).await.clone()
    }
    async fn models(&self, m: &HarnessManager) -> Result<Vec<ModelOption>> {
        let p = self.connection(m).await?;
        let (mut params, mut models, mut seen) = (json!({}), vec![], HashSet::new());
        loop {
            let page = call(&p, "model/list", params).await?;
            for v in page["data"].as_array().ok_or("invalid model list")? {
                let id = string(v, "model").filter(|s| !s.trim().is_empty()).or_else(|| string(v, "id")).ok_or("missing model id")?;
                models.push(ModelOption {
                    display_name: string(v, "displayName").unwrap_or_else(|| id.clone()), id,
                    description: string(v, "description"), default_effort: string(v, "defaultReasoningEffort"),
                    supported_efforts: array(&v["supportedReasoningEfforts"]).filter_map(|e| string(e, "reasoningEffort")).collect(),
                    service_tiers: serde_json::from_value(v["serviceTiers"].clone()).unwrap_or_default(),
                    is_default: v["isDefault"].as_bool() == Some(true),
                });
            }
            let Some(cursor) = string(&page, "nextCursor") else { break };
            if !seen.insert(cursor.clone()) { return Err("repeated model cursor".into()); }
            params = json!({"cursor":cursor});
        }
        Ok(models)
    }
    /// Callers hold a `lifecycle` read guard and run [`Self::retire_if_updated`] beforehand (without a guard).
    pub(super) async fn probe(&self, m: &HarnessManager) -> ProviderCapabilities {
        let mut cap = capability(Provider::Codex, HarnessSurface::CodexAppServer);
        (cap.slash_commands, cap.slash_command_entries) =
            command_catalog(Provider::Codex, m.inner.workspace_home.clone(), Vec::new()).await;
        offer_side(&mut cap);
        match self.models(m).await {
            Err(e) => unavailable(cap, e),
            Ok(models) => {
                cap.models = models;
                cap.approval_policies = APPROVAL_POLICIES.map(String::from).to_vec();
                cap.sandbox_modes = SANDBOX_MODES.map(String::from).to_vec();
                cap
            }
        }
    }
}
fn offer_side(cap: &mut ProviderCapabilities) {
    cap.slash_commands.retain(|n| n != "btw");
    if !cap.slash_commands.iter().any(|n| n == SIDE) { cap.slash_commands.insert(0, SIDE.into()); }
    let entries = &mut cap.slash_command_entries;
    entries.retain(|e| e.name != "btw");
    if !entries.iter().any(|e| e.name == SIDE) {
        let at = entries.iter().position(|e| e.source != "builtin" || e.name.as_str() > SIDE).unwrap_or(entries.len());
        entries.insert(at, SlashCommandInfo {
            name: SIDE.into(), description: "Ask a side question in a temporary copy of this thread".into(),
            source: "builtin".into(), trigger: "/".into(), argument_hint: None, aliases: Vec::new(), execution: None,
        });
    }
}
pub(super) async fn call(p: &Pipe, method: &str, params: Value) -> Result<Value> {
    let id = p.next.fetch_add(1, Ordering::Relaxed);
    p.rpc(id.to_string(), json!({"id":id,"method":method,"params":params})).await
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
fn set_opts(v: &mut Value, pairs: &[(&str, Option<&str>)]) {
    for &(k, val) in pairs { if let Some(val) = val { v[k] = json!(val); } }
}
fn params(cwd: Option<&str>, s: &CodexSettings) -> Value {
    let mut v = json!({"approvalsReviewer":"user"});
    set_opts(&mut v, &[("cwd", cwd), ("model", s.model.as_deref()), ("serviceTier", s.service_tier.as_deref()), ("approvalPolicy", s.approval_policy.as_deref())]);
    v
}
pub(super) async fn open(p: &Pipe, cwd: Option<&str>, resume: Option<&str>, s: &CodexSettings) -> Result<Value> {
    sandbox(s)?;
    let mut v = params(cwd, s);
    set_opts(&mut v, &[("sandbox", s.sandbox_mode.as_deref()), ("threadId", resume)]);
    if let Some(e) = &s.effort { v["config"] = json!({"model_reasoning_effort":e}); }
    let mut result = call(p, if resume.is_some() { "thread/resume" } else { "thread/start" }, v).await?;
    if resume.is_some() { carry_resumed(&mut result); }
    Ok(result)
}
fn field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| v.get(k)).find(|v| !v.is_null())
}
fn title(v: Option<&Value>) -> Option<String> {
    Some(v?.as_str()?.lines().map(str::trim).find(|l| !l.is_empty())?.chars().take(80).collect())
}
fn fold_ascii(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase())
}
fn setting(known: &[&'static str], v: Option<&Value>) -> Option<&'static str> {
    let val = v?.as_str()?;
    known.iter().copied().find(|k| fold_ascii(k).eq(fold_ascii(val)))
}
fn reported_effort(r: &Value) -> Option<&str> {
    let keys = &["reasoningEffort", "reasoning_effort"];
    field(r, keys).or_else(|| field(&r["thread"], keys)).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}
fn reported_tier(r: &Value) -> Option<&'static str> {
    let keys = &["serviceTier", "service_tier"];
    setting(&["priority", "fast", "ultrafast", "flex"], field(r, keys).or_else(|| field(&r["thread"], keys)))
}
pub(super) fn hydrate_started(result: &Value, s: &mut CodexSettings) {
    if s.effort.is_none() && let Some(e) = reported_effort(result) { s.effort = Some(e.to_owned()); }
    if s.service_tier.is_none() && let Some(t) = reported_tier(result) { s.service_tier = Some(t.to_owned()); }
}
fn resumed(result: &Value) -> Value {
    let thread = &result["thread"];
    let sb = match field(result, &["sandbox", "sandboxPolicy", "sandbox_policy"]) {
        Some(p) if p.is_object() => field(p, &["type", "mode"]),
        mode => mode,
    };
    json!({
        "cwd": field(result, &["cwd"]).or_else(|| field(thread, &["cwd"])).and_then(Value::as_str).filter(|s| !s.trim().is_empty()),
        "name": title(field(thread, &["name", "threadName", "thread_name"])),
        "preview": title(field(thread, &["preview"])),
        "effort": reported_effort(result),
        "serviceTier": reported_tier(result),
        "approvalPolicy": setting(&["untrusted", "on-request", "on-failure", "never"], field(result, &["approvalPolicy", "approval_policy"])),
        "sandboxMode": setting(&SANDBOX_MODES, sb),
    })
}
fn carry_resumed(result: &mut Value) {
    let meta = resumed(result);
    let Some(thread) = result.get_mut("thread").and_then(Value::as_object_mut) else { return };
    let turns = thread.entry("turns").or_insert(Value::Null);
    if !turns.is_array() { *turns = json!([]); }
    if let Some(turns) = turns.as_array_mut() { turns.insert(0, json!({ RESUMED: meta })); }
}
fn hydrate(m: &HarnessManager, id: &str, meta: &Value) {
    m.publish(id, None, |r| {
        let mut thread = r.state.snapshot.thread.clone();
        let untitled = thread.title == thread.provider.display_name();
        if let Some(t) = string(meta, "name").or_else(|| string(meta, "preview").filter(|_| untitled)) { thread.title = t; }
        if thread.cwd.is_none() { thread.cwd = string(meta, "cwd"); }
        if let ProviderSettings::Codex(s) = &mut thread.settings {
            let applied = r.codex_applied.get_or_insert_with(Default::default);
            for (slot, run, key) in [
                (&mut s.effort, &mut applied.effort, "effort"),
                (&mut s.service_tier, &mut applied.service_tier, "serviceTier"),
                (&mut s.approval_policy, &mut applied.approval_policy, "approvalPolicy"),
                (&mut s.sandbox_mode, &mut applied.sandbox_mode, "sandboxMode"),
            ] {
                if slot.is_none() && let Some(v) = string(meta, key) { *run = Some(v.clone()); *slot = Some(v); }
            }
        }
        if thread == r.state.snapshot.thread { return None; }
        thread.updated_at = now();
        Some(Payload::ThreadUpdated { thread })
    });
}
pub(super) fn skills_params(cwd: Option<&str>) -> Value { cwd.map_or_else(|| json!({}), |c| json!({"cwds":[c]})) }
fn listed_skills(reply: &Value) -> impl Iterator<Item = &Value> {
    array(&reply["data"]).flat_map(|f| array(&f["skills"])).chain(array(&reply["skills"]))
}
fn names_skill(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    text.match_indices('$').any(|(at, _)| {
        let Some(rest) = text[at + 1..].strip_prefix(name) else { return false };
        let mut after = rest.chars();
        let continues = match after.next() {
            Some(':') => after.next().is_some_and(|c| c.is_ascii_alphanumeric()),
            Some(c) => word(c),
            None => false,
        };
        !continues && !text[..at].ends_with(word)
    })
}
fn named_skills(prompt: &str, reply: &Value) -> Vec<(String, String)> {
    let mut named: Vec<(String, String)> = Vec::new();
    for skill in listed_skills(reply) {
        let (Some(name), Some(path)) = (string(skill, "name"), string(skill, "path")) else { continue };
        if skill["enabled"] != false && !name.is_empty() && !named.iter().any(|(k, _)| *k == name) && names_skill(prompt, &name) {
            named.push((name, path));
        }
    }
    named
}
pub(super) async fn mentioned_skills(p: &Pipe, cwd: Option<&str>, prompt: &str) -> Vec<(String, String)> {
    if !prompt.split('$').skip(1).any(|r| r.starts_with(char::is_alphanumeric)) { return Vec::new(); }
    call(p, "skills/list", skills_params(cwd)).await.map(|r| named_skills(prompt, &r)).unwrap_or_default()
}
pub(super) fn input(prompt: &str, attachments: &[Attachment], skills: &[(String, String)]) -> Value {
    let mut out = Vec::with_capacity(attachments.len() + skills.len() + 1);
    let mut notes = Vec::new();
    for a in attachments {
        if a.is_raster_image() {
            out.push(json!({"type":"localImage","path":a.path}));
        } else {
            notes.push(a.text_note());
        }
    }
    out.push(json!({"type":"text","text":with_attachment_notes(prompt, &notes)}));
    out.extend(skills.iter().map(|(n, p)| json!({"type":"skill","name":n,"path":p})));
    Value::Array(out)
}
pub(super) fn review_target(argument: Option<&str>) -> (Value, String) {
    let arg = argument.map(str::trim).filter(|a| !a.is_empty());
    let named = |pfx: &str| arg.and_then(|a| a.strip_prefix(pfx)).map(str::trim).filter(|r| !r.is_empty());
    if let Some(branch) = named("base:") { (json!({"type":"baseBranch","branch":branch}), format!("changes against {branch}")) }
    else if let Some(sha) = named("commit:") { (json!({"type":"commit","sha":sha}), format!("commit {sha}")) }
    else if let Some(instructions) = arg { (json!({"type":"custom","instructions":instructions}), "the given instructions".into()) }
    else { (json!({"type":"uncommittedChanges"}), "uncommitted changes".into()) }
}
pub(super) fn fork_params(id: &str, ephemeral: bool, cwd: Option<&str>, s: &CodexSettings) -> Result<Value> {
    sandbox(s)?;
    let mut v = json!({"threadId":id,"ephemeral":ephemeral});
    set_opts(&mut v, &[
        ("cwd", cwd), ("model", s.model.as_deref()), ("approvalPolicy", s.approval_policy.as_deref()),
        ("sandbox", s.sandbox_mode.as_deref()), ("serviceTier", s.service_tier.as_deref()),
    ]);
    Ok(v)
}
fn count(v: &Value) -> Option<usize> { v.as_array().map(Vec::len).or_else(|| v.as_object().map(serde_json::Map::len)) }
pub(super) fn mcp_summary(reply: &Value) -> String {
    let lines: Vec<String> = array(field(reply, &["data", "servers"]).unwrap_or(reply)).filter_map(|s| {
        let mut line = format!("• {}", string(s, "name")?);
        let mut details = Vec::new();
        if let Some(n) = count(&s["tools"]) { details.push(format!("{n} tool{}", if n == 1 { "" } else { "s" })); }
        if let Some(auth) = field(s, &["authStatus", "auth_status"]).and_then(|a| a.as_str().or_else(|| a["status"].as_str())) {
            details.push(format!("auth: {auth}"));
        }
        if !details.is_empty() { let _ = write!(line, " — {}", details.join(" · ")); }
        Some(line)
    }).collect();
    if lines.is_empty() { "No MCP servers are configured.".into() } else { format!("MCP servers ({})\n{}", lines.len(), lines.join("\n")) }
}
pub(super) fn skills_summary(reply: &Value) -> String {
    let (mut lines, mut seen) = (Vec::new(), HashSet::new());
    for skill in listed_skills(reply) {
        let Some(name) = string(skill, "name").filter(|n| !n.is_empty() && seen.insert(n.clone())) else { continue };
        let mut line = format!("• ${name}");
        if let Some(about) = field(skill, &["shortDescription", "short_description", "description"])
            .and_then(Value::as_str).and_then(|a| a.lines().map(str::trim).find(|l| !l.is_empty()))
        {
            line.push_str(" — ");
            line.extend(about.chars().take(140));
        }
        if skill["enabled"] == false { line.push_str(" (disabled)"); }
        lines.push(line);
    }
    if lines.is_empty() { "No skills are installed.".into() } else { format!("Skills ({})\n{}", lines.len(), lines.join("\n")) }
}
pub(super) async fn start(
    manager: &HarnessManager, p: &Pipe, id: &str, input: Value, cwd: Option<&str>, s: &CodexSettings, previous: &CodexSettings,
) -> Result<String> {
    let mut v = params(cwd, s);
    (v["threadId"], v["input"]) = (json!(id), input);
    if let Some(mode) = sandbox(s)? && s.sandbox_mode != previous.sandbox_mode { v["sandboxPolicy"] = json!({"type":mode}); }
    if let Some(e) = &s.effort { v["effort"] = json!(e); }
    if previous.service_tier.is_some() && s.service_tier.is_none() { v["serviceTier"] = Value::Null; }
    let (r_sb, r_pol, r_mod, r_eff) = (
        previous.sandbox_mode.is_some() && s.sandbox_mode.is_none(),
        previous.approval_policy.is_some() && s.approval_policy.is_none(),
        previous.model.is_some() && s.model.is_none(),
        previous.effort.is_some() && s.effort.is_none(),
    );
    if r_sb || r_pol || r_mod || r_eff {
        let mut ep = json!({"ephemeral": true, "cwd": cwd});
        if let Some(model) = &s.model { ep["model"] = json!(model); }
        let defaults = call(p, "thread/start", ep).await?;
        let temp_id = defaults["thread"]["id"].as_str().ok_or("missing ephemeral thread.id")?;
        if temp_id == id { return Err("expected a new ephemeral thread".into()); }
        call(p, "thread/unsubscribe", json!({"threadId": temp_id})).await?;
        for (reset, src, dst) in [(r_sb, "sandbox", "sandboxPolicy"), (r_pol, "approvalPolicy", "approvalPolicy"), (r_mod, "model", "model")] {
            if reset { v[dst] = defaults.get(src).filter(|val| !val.is_null()).ok_or_else(|| format!("Codex did not resolve {src}"))?.clone(); }
        }
        if r_eff {
            let effort = match string(&defaults, "reasoningEffort") {
                Some(e) => e,
                None => manager.inner.codex.models(manager).await?.into_iter()
                    .find(|m| defaults["model"] == m.id).and_then(|m| m.default_effort).ok_or("missing Codex default effort")?,
            };
            v["effort"] = json!(effort);
        }
    }
    manager.ensure_visible(id)?;
    string(&call(p, "turn/start", v).await?["turn"], "id").ok_or_else(|| "missing turn.id".into())
}
fn text_parts(v: &Value) -> String {
    array(v).filter_map(|b| b.as_str().or_else(|| b["text"].as_str())).collect::<Vec<_>>().join("\n")
}
fn changes(v: &Value) -> String {
    let several = array(v).filter(|c| c["diff"].is_string()).count() > 1;
    let mut out = String::new();
    for c in array(v) {
        let Some(diff) = c["diff"].as_str() else { continue };
        if !out.is_empty() && !out.ends_with('\n') { out.push('\n'); }
        if several && !diff.starts_with("--- ") && !diff.starts_with("diff --git ")
            && let Some(path) = c["path"].as_str().filter(|p| !p.is_empty())
        {
            let _ = write!(out, "--- {path}\n+++ {path}\n");
        }
        out.push_str(diff);
    }
    out
}
fn plain(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) if a.is_empty() => None,
        Value::Object(o) if o.is_empty() => None,
        other => Some(other.to_string()),
    }.filter(|s| !s.trim().is_empty())
}
fn tool_text(v: &Value) -> String {
    let (act, res) = (&v["action"], &v["result"]);
    let non_empty = |s: String| (!s.is_empty()).then_some(s);
    let query = plain(&v["query"]).or_else(|| plain(&act["query"]))
        .or_else(|| non_empty(text_parts(&act["queries"]))).or_else(|| plain(&act["url"])).or_else(|| plain(&act["pattern"]));
    let output = match res {
        Value::Object(o) if o.contains_key("content") || o.contains_key("structuredContent") => {
            non_empty(text_parts(&res["content"])).or_else(|| plain(&res["structuredContent"]))
        }
        other => plain(other),
    }.or_else(|| non_empty(text_parts(&v["contentItems"])));
    let error = string(&v["error"], "message").or_else(|| string(v, "error"));
    [query, plain(&v["arguments"]), output, error].into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}
fn tool_name(v: &Value) -> Option<String> {
    let named = |keys: &[&str]| field(v, keys).and_then(Value::as_str).filter(|s| !s.is_empty());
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
        (_, ChatItemKind::Command | ChatItemKind::FileChange | ChatItemKind::ToolCall) => ChatRole::Tool,
        _ => ChatRole::Assistant,
    };
    i.text = if kind == ChatItemKind::ToolCall { tool_text(v) } else {
        string(v, "text").or_else(|| string(v, "aggregatedOutput")).unwrap_or_else(|| {
            [text_parts(&v["summary"]), text_parts(&v["content"])].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
        })
    };
    if kind == ChatItemKind::Artifact {
        if i.text.trim().is_empty() {
            i.text = field(v, &["review", "revisedPrompt", "savedPath", "path"]).and_then(plain).unwrap_or_default();
        }
        if i.text.trim().is_empty() { return None; }
    }
    (i.command, i.cwd, i.tool_name, i.status) = (string(v, "command"), string(v, "cwd"), tool_name(v), string(v, "status"));
    if kind == ChatItemKind::FileChange { i.diff = Some(changes(&v["changes"])); }
    Some(i)
}
fn restore_turns(m: &HarnessManager, id: &str, turns: &Value, forked: bool) {
    for t in array(turns) {
        if let Some(meta) = t.get(RESUMED) { hydrate(m, id, meta); continue; }
        let tid = t["id"].as_str();
        for v in array(&t["items"]) {
            if let Some(mut item) = native_item(v, tid) {
                if forked && item.status.as_deref() == Some("inProgress") {
                    item.status = Some("interrupted".into());
                    if item.metadata["status"] == "inProgress" { item.metadata["status"] = json!("interrupted"); }
                }
                m.publish_event(id, tid, Payload::ItemUpserted { item });
            }
        }
        if !forked && t["status"] == "inProgress" && let Some(turn) = tid {
            m.publish_event(id, tid, Payload::TurnStarted { turn_id: turn.into(), model: None });
        }
    }
}
pub(super) fn restore(m: &HarnessManager, id: &str, turns: &Value) { restore_turns(m, id, turns, false); }
pub(super) fn restore_forked(m: &HarnessManager, id: &str, turns: &Value) { restore_turns(m, id, turns, true); }
fn idle(m: &HarnessManager, p: &Pipe) -> bool {
    !m.threads().values().any(|t| t.generation == p.generation && t.state.snapshot.thread.active_turn_id.is_some())
}
#[optimize(speed)]
fn frame(m: &HarnessManager, p: &Arc<Pipe>, mut v: Value) {
    if let Some(method) = v["method"].as_str() {
        if let Some(id) = v.get("id") { approval(m, p, id, method, &v["params"]); }
        else { notify(m, p, method, &v["params"]); }
    } else if let Some(obj) = v.as_object_mut() && let Some(id) = obj.remove("id") {
        let res = if let Some(err) = obj.remove("error") {
            Err(string(&err, "message").unwrap_or_else(|| "rpc_error".into()))
        } else {
            obj.remove("result").ok_or_else(|| "missing rpc result".into())
        };
        p.reply(&id.to_string(), res, m);
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
enum Update { Event(Payload), Title(String), Retrying(String), Rerouted(String, ChatItem), SystemError }
fn notice(turn: Option<&str>, title: &str, text: String, native: &Value) -> ChatItem {
    let mut i = item(uid(), turn, ChatItemKind::Artifact, native.clone());
    (i.title, i.text, i.status) = (Some(title.into()), text, Some("completed".into()));
    i
}
trait Lookup { fn with<R>(&self, id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R; }
struct ThreadLookup<'a>(&'a HarnessManager, &'a str);
impl Lookup for ThreadLookup<'_> {
    fn with<R>(&self, item_id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R {
        let threads = self.0.threads();
        f(threads.get(self.1).and_then(|r| r.state.snapshot.items.iter().rev().find(|i| i.id == item_id)))
    }
}
fn warning_text(v: &Value) -> Option<String> {
    let parts: Vec<String> = ["message", "summary", "details"].into_iter().filter_map(|k| string(v, k)).filter(|s| !s.trim().is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}
#[optimize(speed)]
fn update(method: &str, v: &Value, turn: Option<&str>, existing: &impl Lookup) -> Option<Update> {
    let delta = || Some((string(v, "itemId")?, string(v, "delta")?));
    let running = |id: String, kind: ChatItemKind, native: Value| {
        let mut i = item(id, turn, kind, native);
        i.status = Some("inProgress".into());
        i
    };
    let tool_or = |id: &str, kind: ChatItemKind, ty: &str| {
        existing.with(id, |i| i.cloned()).unwrap_or_else(|| {
            let mut i = running(id.into(), kind, json!({"type":ty,"id":id}));
            i.role = ChatRole::Tool;
            i
        })
    };
    Some(Update::Event(match method {
        "turn/started" => Payload::TurnStarted { turn_id: turn?.into(), model: string(v, "model") },
        "turn/completed" => Payload::TurnCompleted {
            turn_id: turn?.into(), status: string(&v["turn"], "status")?,
            error: string(&v["turn"]["error"], "message").or_else(|| string(&v["turn"], "error")),
        },
        "item/started" | "item/completed" => {
            let mut item = native_item(&v["item"], turn)?;
            item.status.get_or_insert_with(|| if method == "item/started" { "inProgress" } else { "completed" }.into());
            Payload::ItemUpserted { item }
        }
        "item/agentMessage/delta" => { let (item_id, delta) = delta()?; Payload::TextDelta { item_id, delta } }
        "item/plan/delta" => {
            let (item_id, delta) = delta()?;
            if existing.with(&item_id, |i| i.is_some()) { Payload::TextDelta { item_id, delta } } else {
                let mut i = running(item_id, ChatItemKind::Plan, json!({"type":"plan"}));
                i.text = delta;
                Payload::ItemUpserted { item: i }
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => { let (item_id, delta) = delta()?; Payload::ReasoningDelta { item_id, delta } }
        "item/reasoning/summaryPartAdded" => {
            let item_id = string(v, "itemId")?;
            if !existing.with(&item_id, |i| i.is_some_and(|i| !i.text.is_empty() && !i.text.ends_with("\n\n"))) { return None; }
            Payload::ReasoningDelta { item_id, delta: "\n\n".into() }
        }
        "item/commandExecution/outputDelta" => { let (item_id, delta) = delta()?; Payload::CommandOutputDelta { item_id, delta } }
        "item/fileChange/patchUpdated" => {
            let mut i = tool_or(&string(v, "itemId")?, ChatItemKind::FileChange, "fileChange");
            i.diff = Some(changes(&v["changes"]));
            if i.metadata.is_object() { i.metadata["changes"] = v["changes"].clone(); }
            if i.turn_id.is_none() { i.turn_id = turn.map(str::to_owned); }
            Payload::ItemUpserted { item: i }
        }
        "item/mcpToolCall/progress" => {
            let msg = string(v, "message").filter(|s| !s.trim().is_empty())?;
            let mut i = tool_or(&string(v, "itemId")?, ChatItemKind::ToolCall, "mcpToolCall");
            if !i.text.is_empty() && !i.text.ends_with('\n') { i.text.push('\n'); }
            i.text.push_str(&msg);
            Payload::ItemUpserted { item: i }
        }
        "turn/plan/updated" => Payload::PlanUpdated { explanation: string(v, "explanation"), steps: serde_json::from_value(v["plan"].clone()).ok()? },
        "turn/diff/updated" => Payload::DiffUpdated { diff: string(v, "diff")? },
        "thread/tokenUsage/updated" => {
            let u = &v["tokenUsage"];
            let mut usage = usage(u.get("last").unwrap_or(&u["total"]));
            usage.model_context_window = u["modelContextWindow"].as_u64();
            Payload::TokenUsageUpdated { usage }
        }
        "thread/name/updated" => return title(field(v, &["threadName", "thread_name", "name"])).map(Update::Title),
        "thread/compacted" => Payload::ItemUpserted { item: notice(turn, "compact_boundary", "Conversation compacted".into(), v) },
        "thread/status/changed" => {
            let s = &v["status"];
            return (s["type"].as_str().or_else(|| s.as_str()) == Some("systemError")).then_some(Update::SystemError);
        }
        "model/rerouted" => {
            let model = |keys: &[&str]| field(v, keys).and_then(Value::as_str).filter(|m| !m.trim().is_empty());
            let to = model(&["toModel", "to_model"])?;
            let mut text = match model(&["fromModel", "from_model"]) {
                Some(from) => format!("Model rerouted from {from} to {to}"),
                None => format!("Model rerouted to {to}"),
            };
            if let Some(reason) = plain(&v["reason"]) { let _ = write!(text, " ({reason})"); }
            return Some(Update::Rerouted(to.into(), notice(turn, "model_rerouted", text, v)));
        }
        "warning" | "configWarning" => Payload::ItemUpserted { item: notice(turn, "warning", warning_text(v)?, v) },
        "error" => {
            let msg = string(&v["error"], "message").or_else(|| string(v, "error")).or_else(|| string(v, "message")).filter(|s| !s.trim().is_empty())?;
            if field(v, &["willRetry", "will_retry"]).and_then(Value::as_bool) == Some(true) { return Some(Update::Retrying(msg)); }
            Payload::Error { code: "codex_error".into(), message: msg }
        }
        _ => return None,
    }))
}
fn is_retrying(last: &Option<String>) -> bool { last.as_deref().is_some_and(|e| e.starts_with(RETRYING)) }
fn updated_thread(r: &ThreadRuntime, edit: impl FnOnce(&mut HarnessThreadSummary)) -> Option<Payload> {
    let mut thread = r.state.snapshot.thread.clone();
    edit(&mut thread);
    thread.updated_at = now();
    Some(Payload::ThreadUpdated { thread })
}
fn apply_inner(m: &HarnessManager, id: &str, turn: Option<&str>, upd: Update, known_retrying: Option<bool>) {
    match upd {
        Update::Title(title) => m.publish(id, None, |r| (r.state.snapshot.thread.title != title).then(|| updated_thread(r, |t| t.title = title)).flatten()),
        Update::Retrying(msg) => m.modify_summary(id, |t| t.last_error = Some(format!("{RETRYING}{msg}"))),
        Update::Rerouted(model, item) => { m.modify_summary(id, |t| t.model = Some(model)); m.publish_event(id, turn, Payload::ItemUpserted { item }); }
        Update::SystemError => m.publish(id, None, |r| r.state.snapshot.thread.last_error.is_none().then(|| updated_thread(r, |t| t.last_error = Some("codex_system_error".into()))).flatten()),
        Update::Event(payload) => {
            let moved = !matches!(payload, Payload::TurnStarted { .. } | Payload::TurnCompleted { .. } | Payload::Error { .. });
            let clear = moved && known_retrying.unwrap_or_else(|| m.threads().get(id).is_some_and(|r| is_retrying(&r.state.snapshot.thread.last_error)));
            if clear { m.modify_summary(id, |t| if is_retrying(&t.last_error) { t.last_error = None; }); }
            m.publish_event(id, turn, payload);
        }
    }
}
fn notify(m: &HarnessManager, p: &Pipe, method: &str, v: &Value) {
    let Some(id) = v["threadId"].as_str() else {
        if matches!(method, "warning" | "configWarning") && let Some(text) = warning_text(v) {
            let served: Vec<String> = m.threads().iter().filter(|(_, r)| r.generation == p.generation).map(|(id, _)| id.clone()).collect();
            for id in served { apply_inner(m, &id, None, Update::Event(Payload::ItemUpserted { item: notice(None, "warning", text.clone(), v) }), None); }
        }
        return;
    };
    let was_retrying = {
        let threads = m.threads();
        let Some(r) = threads.get(id).filter(|r| r.generation == p.generation) else { return };
        is_retrying(&r.state.snapshot.thread.last_error)
    };
    if method == "serverRequest/resolved" { m.cancel_native(p, &v["requestId"], Some(id)); return; }
    let turn = v["turnId"].as_str().or_else(|| v["turn"]["id"].as_str());
    let Some(upd) = update(method, v, turn, &ThreadLookup(m, id)) else { return };
    apply_inner(m, id, turn, upd, Some(was_retrying));
    if method == "turn/completed" && p.retired.load(Ordering::Acquire) && idle(m, p) { p.stop.send_replace(true); }
}
fn approval(m: &HarnessManager, p: &Arc<Pipe>, rpc_id: &Value, method: &str, v: &Value) {
    let kind = match method {
        "item/commandExecution/requestApproval" => ApprovalKind::CommandExecution,
        "item/fileChange/requestApproval" => ApprovalKind::FileChange,
        "item/permissions/requestApproval" => ApprovalKind::Permissions,
        "item/tool/requestUserInput" => ApprovalKind::UserInput,
        "mcpServer/elicitation/request" => ApprovalKind::McpElicitation,
        _ => {
            let (reply, p) = (json!({"id":rpc_id,"error":{"code":-32601,"message":"Unsupported request"}}), p.clone());
            tokio::spawn(async move { let _ = p.send(reply).await; });
            return;
        }
    };
    let thread = v["threadId"].as_str().unwrap_or_default();
    let mut a = request(thread, string(v, "turnId"), Provider::Codex, kind, method);
    (a.description, a.item_id, a.command, a.cwd) = (string(v, "reason"), string(v, "itemId"), string(v, "command"), string(v, "cwd"));
    if kind == ApprovalKind::FileChange {
        a.diff = m.threads().get(thread).and_then(|r| r.state.snapshot.items.iter().rev().find(|i| Some(&i.id) == a.item_id.as_ref()).and_then(|i| i.diff.clone()));
    }
    if v["kind"] == "humanCommand" { a.options.retain(|o| o.id != "accept_session"); }
    match kind {
        ApprovalKind::Permissions => a.tool_input = v.get("permissions").cloned(),
        ApprovalKind::CommandExecution => a.tool_input = Some(v.clone()),
        _ => {}
    }
    a.questions = array(&v["questions"]).filter_map(|q| Some(UserInputQuestion {
        id: string(q, "id")?, header: string(q, "header")?, question: string(q, "question")?,
        multi_select: false, is_secret: q["isSecret"].as_bool().unwrap_or(false),
        options: serde_json::from_value(q["options"].clone()).unwrap_or_default(),
    })).collect();
    let (permissions, id, auto_res) = (v["permissions"].clone(), rpc_id.clone(), v["autoResolutionMs"].as_u64().map(Duration::from_millis));
    m.approval(p, id.clone(), a, auto_res.unwrap_or(APPROVAL_TIMEOUT), move |d| {
        let decision = match d.as_ref().map(|r| r.decision.as_str()) {
            Some("accept") => "accept",
            Some("accept_session") => "acceptForSession",
            Some("cancel") => "cancel",
            Some(TIMEOUT_DECISION) if auto_res.is_none() => "cancel",
            _ => "decline",
        };
        let accept = matches!(decision, "accept" | "acceptForSession");
        let result = match kind {
            ApprovalKind::Permissions => {
                let grant = if accept && permissions.is_object() { d.and_then(|r| r.updated_input).unwrap_or(permissions) } else { json!({}) };
                let mut res = json!({"permissions":grant});
                if decision == "acceptForSession" { res["scope"] = json!("session"); }
                res
            }
            ApprovalKind::UserInput => {
                let mut answers = json!({});
                if accept && let Some(map) = d.and_then(|r| r.answers) {
                    for (k, val) in map { answers[k] = json!({"answers":val}); }
                }
                json!({"answers":answers})
            }
            ApprovalKind::McpElicitation => {
                let mut res = json!({"action":decision});
                if accept { res["content"] = d.and_then(|r| r.updated_input).unwrap_or(Value::Null); }
                res
            }
            _ => json!({"decision":decision}),
        };
        json!({"id":id,"result":result})
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FnLookup<F>(F);
    impl<F: Fn(&str) -> Option<ChatItem>> Lookup for FnLookup<F> {
        fn with<R>(&self, id: &str, f: impl FnOnce(Option<&ChatItem>) -> R) -> R { f((self.0)(id).as_ref()) }
    }
    fn none(_: &str) -> Option<ChatItem> { None }
    fn upd(method: &str, v: &Value, turn: Option<&str>, existing: impl Fn(&str) -> Option<ChatItem>) -> Option<Update> {
        update(method, v, turn, &FnLookup(existing))
    }
    fn event(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> Payload {
        match upd(method, &v, Some("turn"), existing) { Some(Update::Event(p)) => p, other => panic!("{method} gave {other:?}") }
    }
    fn upserted(method: &str, v: Value, existing: impl Fn(&str) -> Option<ChatItem>) -> ChatItem {
        match event(method, v, existing) { Payload::ItemUpserted { item } => item, other => panic!("{method} gave {other:?}") }
    }
    fn apply(m: &HarnessManager, id: &str, turn: Option<&str>, u: Update) { apply_inner(m, id, turn, u, None); }
    fn open_thread(m: &HarnessManager, settings: CodexSettings) -> String {
        let id = uid();
        m.insert(HarnessThreadSummary {
            thread_id: id.clone(), native_resume_id: Some(id.clone()), provider: Provider::Codex,
            title: Provider::Codex.display_name().into(), cwd: None, status: ThreadRunStatus::Idle,
            active_turn_id: None, settings: ProviderSettings::Codex(settings), pending_approval_count: 0,
            epoch: m.inner.epoch.clone(), last_seq: 0, last_completed_seq: None, updated_at: now(),
            model: None, last_error: None, remote_shared: true, api_credit_route: None, parent_thread_id: None,
            interrupted_reason: None,
        }, String::new()).unwrap();
        id
    }
    fn manager() -> HarnessManager { HarnessManager::with_binaries("no-codex", "no-claude", "no-agy") }
    /// Mirrors `refresh_capabilities`: retire a stale app-server exclusively, then probe under a read guard.
    async fn probe(m: &HarnessManager) -> ProviderCapabilities {
        m.inner.codex.retire_if_updated(m).await;
        let _guard = m.inner.codex.lifecycle.read().await;
        m.inner.codex.probe(m).await
    }

    #[tokio::test]
    async fn an_updated_codex_binary_retires_the_idle_app_server_on_probe() {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!("nocap-codex-{}", uid()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let install = |model: &str| {
            let script = format!(r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"model/list"'*) printf '{{"id":%s,"result":{{"data":[{{"id":"{model}","model":"{model}","displayName":"{model}","isDefault":true}}]}}}}\n' "$id" ;;
    *) printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
  esac
done
"#);
            let staged = dir.join(".codex.staged");
            std::fs::write(&staged, script).unwrap();
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::rename(&staged, dir.join("codex")).unwrap();
        };
        let ids = |cap: ProviderCapabilities| cap.models.into_iter().map(|m| m.id).collect::<Vec<_>>();
        install("gpt-fixture-old");
        let m = HarnessManager::with_binaries(dir.join("codex"), dir.join("no-claude"), dir.join("no-agy"));
        let codex = &m.inner.codex;
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-old"]);
        let first = codex.connection(&m).await.unwrap();
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-old"]);
        assert!(Arc::ptr_eq(&first, &codex.connection(&m).await.unwrap()), "an unchanged binary keeps its app-server");
        install("gpt-fixture-new-build");
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-new-build"]);
        assert!(!first.alive(), "the stale app-server was retired");
        let second = codex.connection(&m).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(ids(probe(&m).await), ["gpt-fixture-new-build"]);
        assert!(Arc::ptr_eq(&second, &codex.connection(&m).await.unwrap()));
        m.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn switching_a_home_thread_to_native_api_preserves_subscription_settings() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        m.modify_summary(&id, |t| t.cwd = Some("~".into()));
        m.threads_mut().get_mut(&id).unwrap().ready = true;
        let before = m.get_snapshot(&id).unwrap();
        let api = CodexSettings { api_credit_account_id: Some("auto".into()), ..Default::default() };
        assert_eq!(m.update_settings(&id, ProviderSettings::Codex(api)).await.unwrap_err(), "workspace_required");
        assert_eq!(m.get_snapshot(&id).unwrap(), before);
    }

    #[test]
    fn native_item_status_defaults_follow_the_notification() {
        let mut frame = json!({"item": {"id": "m", "type": "agentMessage", "text": "hi"}});
        for (method, expected) in [("item/started", "inProgress"), ("item/completed", "completed")] {
            assert_eq!(upserted(method, frame.clone(), none).status.as_deref(), Some(expected));
        }
        frame["item"]["status"] = json!("failed");
        assert_eq!(upserted("item/completed", frame, none).status.as_deref(), Some("failed"));
    }

    #[test]
    fn native_item_renders_mcp_tool_calls() {
        let started = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues","status":"inProgress","arguments":{"q":"한글 검색"},"result":null,"error":null}), Some("turn")).unwrap();
        assert_eq!((started.kind, started.role, started.tool_name.as_deref(), started.status.as_deref(), started.turn_id.as_deref(), started.text.as_str()),
            (ChatItemKind::ToolCall, ChatRole::Tool, Some("github/search_issues"), Some("inProgress"), Some("turn"), r#"{"q":"한글 검색"}"#));
        assert_eq!(native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"github","tool":"search_issues","status":"completed","arguments":{"q":"x"},"result":{"content":[{"type":"text","text":"3 issues"},{"type":"image","data":"AAAA"}],"structuredContent":{"count":3}}}), None).unwrap().text, "{\"q\":\"x\"}\n\n3 issues");
        assert_eq!(native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","arguments":"raw","result":{"content":[],"structuredContent":{"count":3}}}), None).unwrap().text, "raw\n\n{\"count\":3}");
        let failed = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"failed","arguments":{},"result":null,"error":{"message":"server timed out"}}), None).unwrap();
        assert_eq!((failed.text.as_str(), failed.status.as_deref()), ("server timed out", Some("failed")));
    }

    #[test]
    fn native_item_renders_searches_and_dynamic_tools() {
        let search = native_item(&json!({"type":"webSearch","id":"ws","query":"rust let chains","action":{"type":"search","query":"rust let chains","queries":null}}), None).unwrap();
        assert_eq!((search.kind, search.role, search.text.as_str(), search.tool_name.as_deref()), (ChatItemKind::ToolCall, ChatRole::Tool, "rust let chains", Some("web_search")));
        assert_eq!(native_item(&json!({"type":"webSearch","id":"ws","query":"","action":{"type":"search","query":null,"queries":["a","b"]}}), None).unwrap().text, "a\nb");
        assert_eq!(native_item(&json!({"type":"webSearch","id":"ws","query":"","action":{"type":"openPage","url":"https://example.com"}}), None).unwrap().text, "https://example.com");
        let dyn_call = native_item(&json!({"type":"dynamicToolCall","id":"dyn","namespace":"ide","tool":"open_file","status":"completed","success":true,"arguments":{"path":"a.rs"},"contentItems":[{"type":"inputText","text":"opened"}]}), None).unwrap();
        assert_eq!((dyn_call.role, dyn_call.tool_name.as_deref(), dyn_call.text.as_str()), (ChatRole::Tool, Some("ide/open_file"), "{\"path\":\"a.rs\"}\n\nopened"));
        let bare = native_item(&json!({"type":"dynamicToolCall","id":"dyn","namespace":null,"tool":"ping","arguments":null}), None).unwrap();
        assert_eq!((bare.tool_name.as_deref(), bare.text.as_str()), (Some("ping"), ""));
    }

    #[test]
    fn native_item_never_emits_an_empty_artifact() {
        for native in [json!({"type":"contextCompaction","id":"x"}), json!({"type":"sleep","id":"x","durationMs":10}), json!({"type":"hookPrompt","id":"x","fragments":[]}), json!({"type":"somethingNew","id":"x","text":"  "})] {
            assert!(native_item(&native, None).is_none(), "{native}");
        }
        let review = native_item(&json!({"type":"enteredReviewMode","id":"x","review":"current changes"}), None).unwrap();
        assert_eq!((review.kind, review.text.as_str()), (ChatItemKind::Artifact, "current changes"));
        assert_eq!(native_item(&json!({"type":"imageView","id":"x","path":"/tmp/a.png"}), None).unwrap().text, "/tmp/a.png");
        let cmd = native_item(&json!({"type":"commandExecution","id":"c","command":"ls"}), None).unwrap();
        assert_eq!((cmd.role, cmd.text.as_str(), cmd.command.as_deref()), (ChatRole::Tool, "", Some("ls")));
        let user = native_item(&json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"안녕"}]}), None).unwrap();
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
        assert_eq!(changes(&patch), "--- src/a.rs\n+++ src/a.rs\n@@ -1 +1 @@\n-a\n+b\n--- 문서/b.md\n+++ 문서/b.md\n+new\n--- c.rs\n+++ c.rs\n@@ -1 +1 @@\n-c\n+d\ndiff --git a/d.rs b/d.rs\n--- a/d.rs\n+++ b/d.rs\n+e");
        assert_eq!((changes(&json!([{"path":"f","diff":"+edit"}])).as_str(), changes(&json!([])).as_str(), changes(&Value::Null).as_str()), ("+edit", "", ""));
        let it = native_item(&json!({"type":"fileChange","id":"f","status":"completed","changes":[{"path":"a","diff":"+1"},{"path":"b","diff":"+2"}]}), None).unwrap();
        assert_eq!((it.diff.as_deref(), it.role), (Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2"), ChatRole::Tool));
    }

    #[test]
    fn notifications_that_used_to_be_dropped_are_parsed() {
        assert_eq!(event("error", json!({"threadId":"t","turnId":"turn","willRetry":false,"error":{"message":"usage limit reached","codexErrorInfo":null}}), none),
            Payload::Error { code: "codex_error".into(), message: "usage limit reached".into() });
        for retry in [json!({"willRetry":true,"error":{"message":"Reconnecting... 1/5"}}), json!({"will_retry":true,"error":{"message":"Reconnecting... 1/5"}})] {
            assert_eq!(upd("error", &retry, None, none), Some(Update::Retrying("Reconnecting... 1/5".into())));
        }
        assert_eq!(upd("error", &json!({"error":{}}), None, none), None);
        assert_eq!(upd("thread/name/updated", &json!({"threadId":"t","threadName":" 로그인 버그 수정 \n"}), None, none), Some(Update::Title("로그인 버그 수정".into())));
        assert_eq!(upd("thread/name/updated", &json!({"threadId":"t","threadName":null}), None, none), None);

        let plan = upserted("item/plan/delta", json!({"itemId":"plan","delta":"1. Read"}), none);
        assert_eq!((plan.kind, plan.text.as_str(), plan.status.as_deref(), plan.turn_id.as_deref()), (ChatItemKind::Plan, "1. Read", Some("inProgress"), Some("turn")));
        assert_eq!(event("item/plan/delta", json!({"itemId":"plan","delta":" files"}), |_| Some(plan.clone())), Payload::TextDelta { item_id: "plan".into(), delta: " files".into() });

        let mut reasoning = item("r".into(), Some("turn"), ChatItemKind::Reasoning, Value::Null);
        let part = json!({"itemId":"r","summaryIndex":1});
        assert_eq!((upd("item/reasoning/summaryPartAdded", &part, None, none), upd("item/reasoning/summaryPartAdded", &part, None, |_| Some(reasoning.clone()))), (None, None));
        reasoning.text = "**First**".into();
        assert_eq!(event("item/reasoning/summaryPartAdded", part.clone(), |_| Some(reasoning.clone())), Payload::ReasoningDelta { item_id: "r".into(), delta: "\n\n".into() });
        reasoning.text.push_str("\n\n");
        assert_eq!(upd("item/reasoning/summaryPartAdded", &part, None, |_| Some(reasoning.clone())), None);

        let call = native_item(&json!({"type":"mcpToolCall","id":"mcp","server":"s","tool":"t","status":"inProgress","arguments":{"n":1}}), Some("turn")).unwrap();
        let progress = json!({"itemId":"mcp","message":"50%"});
        let shown = upserted("item/mcpToolCall/progress", progress.clone(), |_| Some(call.clone()));
        assert_eq!((shown.text.as_str(), shown.tool_name.as_deref(), shown.status.as_deref()), ("{\"n\":1}\n50%", Some("s/t"), Some("inProgress")));
        let orphan = upserted("item/mcpToolCall/progress", progress, none);
        assert_eq!((orphan.kind, orphan.role, orphan.text.as_str()), (ChatItemKind::ToolCall, ChatRole::Tool, "50%"));
        assert_eq!(upd("item/mcpToolCall/progress", &json!({"itemId":"mcp","message":""}), None, none), None);
        assert_eq!((upd("thread/addedLater", &json!({"threadId":"t"}), None, none), upd("item/agentMessage/delta", &json!({"itemId":"m"}), None, none)), (None, None));
        assert_eq!(event("item/agentMessage/delta", json!({"itemId":"m","delta":"hi"}), none), Payload::TextDelta { item_id: "m".into(), delta: "hi".into() });
    }

    #[test]
    fn compaction_reroutes_and_warnings_become_notices() {
        let c = upserted("thread/compacted", json!({"threadId":"t","turnId":"turn"}), none);
        assert_eq!((c.kind, c.title.as_deref(), c.text.as_str(), c.status.as_deref(), c.turn_id.as_deref(), &c.metadata["turnId"]),
            (ChatItemKind::Artifact, Some("compact_boundary"), "Conversation compacted", Some("completed"), Some("turn"), &json!("turn")));
        let Some(Update::Rerouted(model, card)) = upd("model/rerouted", &json!({"threadId":"t","turnId":"turn","fromModel":"m","toModel":"m-safe","reason":"highRiskCyberActivity"}), None, none) else { panic!("expected reroute") };
        assert_eq!((model.as_str(), card.title.as_deref(), card.text.as_str()), ("m-safe", Some("model_rerouted"), "Model rerouted from m to m-safe (highRiskCyberActivity)"));
        assert!(matches!(upd("model/rerouted", &json!({"to_model":"m2"}), None, none), Some(Update::Rerouted(_, card)) if card.text == "Model rerouted to m2"));
        assert_eq!(upd("model/rerouted", &json!({"fromModel":"m"}), None, none), None);
        let warned = upserted("warning", json!({"threadId":"t","message":"Heads up"}), none);
        assert_eq!((warned.title.as_deref(), warned.text.as_str()), (Some("warning"), "Heads up"));
        assert_eq!(upserted("configWarning", json!({"summary":"Bad config","details":"unknown key","path":"/c.toml"}), none).text, "Bad config\nunknown key");
        assert_eq!((upd("warning", &json!({"message":"  "}), None, none), upd("configWarning", &json!({"details":null}), None, none)), (None, None));
        for status in [json!({"type":"systemError"}), json!("systemError")] {
            assert_eq!(upd("thread/status/changed", &json!({"threadId":"t","status":status}), None, none), Some(Update::SystemError));
        }
        for status in [json!({"type":"idle"}), json!({"type":"active","activeFlags":[]}), json!(null)] {
            assert_eq!(upd("thread/status/changed", &json!({"threadId":"t","status":status}), None, none), None);
        }
    }

    #[tokio::test]
    async fn system_errors_and_reroutes_reach_the_summary() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        apply(&m, &id, Some("turn"), Update::Rerouted("m2".into(), notice(Some("turn"), "model_rerouted", "Model rerouted to m2".into(), &Value::Null)));
        let snap = m.get_snapshot(&id).unwrap();
        assert_eq!((snap.thread.model.as_deref(), snap.items[0].text.as_str()), (Some("m2"), "Model rerouted to m2"));
        apply(&m, &id, None, Update::SystemError);
        let last_error = || m.get_snapshot(&id).unwrap().thread.last_error;
        assert_eq!(last_error().as_deref(), Some("codex_system_error"));
        m.modify_summary(&id, |t| t.last_error = Some("codex_error: usage limit".into()));
        let seq = m.get_snapshot(&id).unwrap().seq;
        apply(&m, &id, None, Update::SystemError);
        assert_eq!((last_error().as_deref(), m.get_snapshot(&id).unwrap().seq), (Some("codex_error: usage limit"), seq));
    }

    #[test]
    fn side_replaces_btw_in_what_codex_offers() {
        let entry = |name: &str, source: &str| SlashCommandInfo {
            name: name.into(), description: String::new(), source: source.into(), trigger: "/".into(),
            argument_hint: None, aliases: Vec::new(), execution: None,
        };
        let mut cap = capability(Provider::Codex, HarnessSurface::CodexAppServer);
        cap.slash_commands = ["btw", "compact", "status", "deploy"].map(String::from).to_vec();
        cap.slash_command_entries = vec![entry("btw", "builtin"), entry("compact", "builtin"), entry("status", "builtin"), entry("deploy", "skill")];
        offer_side(&mut cap);
        assert_eq!(cap.slash_commands, ["side", "compact", "status", "deploy"]);
        assert_eq!(cap.slash_command_entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["compact", "side", "status", "deploy"]);
        assert_eq!(cap.slash_command_entries[1].source, "builtin");
        let before = cap.clone();
        offer_side(&mut cap);
        assert_eq!(cap, before);
    }

    #[test]
    fn turn_input_carries_images_text_and_named_skills() {
        assert_eq!(input("hi", &[], &[]), json!([{"type":"text","text":"hi"}]));
        let images = [Attachment {
            id: "a.png".into(),
            path: "/tmp/nocap-attachments/a.png".into(),
            name: "a.png".into(),
            mime: "image/png",
            size: 10,
            kind: AttachmentKind::Image,
        }];
        let skills = [("deploy".to_string(), "/s/deploy/SKILL.md".to_string())];
        assert_eq!(input("ship $deploy", &images, &skills), json!([{"type":"localImage","path":"/tmp/nocap-attachments/a.png"},{"type":"text","text":"ship $deploy"},{"type":"skill","name":"deploy","path":"/s/deploy/SKILL.md"}]));
        let audio = [Attachment {
            id: "m.m4a".into(),
            path: "/tmp/nocap-attachments/m.m4a".into(),
            name: "m.m4a".into(),
            mime: "audio/mp4",
            size: 42,
            kind: AttachmentKind::Audio,
        }];
        assert_eq!(input("transcribe", &audio, &[]), json!([{"type":"text","text":format!("{}\ntranscribe", audio[0].text_note())}]));
        let listed = json!({"data":[
            {"cwd":"/w","skills":[{"name":"deploy","path":"/s/deploy/SKILL.md","enabled":true},{"name":"deploy-prod","path":"/s/deploy-prod/SKILL.md"},{"name":"plugin:lint","path":"/p/lint/SKILL.md"},{"name":"off","path":"/s/off/SKILL.md","enabled":false},{"name":"no-path"}]},
            {"cwd":"/other","skills":[{"name":"deploy","path":"/other/deploy/SKILL.md"}]}]});
        let named = |p: &str| named_skills(p, &listed).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(named_skills("ship with $deploy.", &listed), [("deploy".into(), "/s/deploy/SKILL.md".into())]);
        assert_eq!(named("$deploy-prod then ($plugin:lint)"), ["deploy-prod", "plugin:lint"]);
        assert_eq!(named("$deploy: now, 그리고 $deploy-prod도"), ["deploy", "deploy-prod"]);
        for prose in ["costs $5", "a$deploy", "$deployment", "$off", "$no-path", "deploy", "$plugin"] { assert!(named(prose).is_empty(), "{prose}"); }
        assert!(named_skills("$deploy", &json!({"data":null})).is_empty());
        assert_eq!((skills_params(Some("/w")), skills_params(None)), (json!({"cwds":["/w"]}), json!({})));
    }

    #[test]
    fn review_targets_and_fork_parameters_match_the_app_server_schema() {
        let target = |arg| review_target(arg).0;
        assert_eq!((target(None), target(Some("  "))), (json!({"type":"uncommittedChanges"}), json!({"type":"uncommittedChanges"})));
        assert_eq!(target(Some("base: main")), json!({"type":"baseBranch","branch":"main"}));
        assert_eq!(target(Some("commit:abc123")), json!({"type":"commit","sha":"abc123"}));
        assert_eq!(target(Some("check the error paths")), json!({"type":"custom","instructions":"check the error paths"}));
        assert_eq!(target(Some("base:")), json!({"type":"custom","instructions":"base:"}));
        assert_eq!(review_target(Some("commit:abc123")).1, "commit abc123");
        let s = CodexSettings { model: Some("m".into()), effort: Some("high".into()), service_tier: Some("fast".into()), approval_policy: Some("on-request".into()), sandbox_mode: Some("workspace-write".into()), api_credit_account_id: None };
        assert_eq!(fork_params("t", true, Some("/w"), &s).unwrap(), json!({"threadId":"t","ephemeral":true,"cwd":"/w","model":"m","approvalPolicy":"on-request","sandbox":"workspace-write","serviceTier":"fast"}));
        assert_eq!(fork_params("t", false, None, &CodexSettings::default()).unwrap(), json!({"threadId":"t","ephemeral":false}));
        assert!(fork_params("t", false, None, &CodexSettings { sandbox_mode: Some("--anything".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn server_and_skill_lists_read_as_text() {
        assert_eq!((mcp_summary(&json!({"data":[]})).as_str(), mcp_summary(&Value::Null).as_str()), ("No MCP servers are configured.", "No MCP servers are configured."));
        let servers = json!({"data":[{"name":"github","tools":{"a":{},"b":{}},"authStatus":"oAuth"},{"name":"files","tools":[{"name":"read"}],"auth_status":{"status":"notLoggedIn"}},{"name":"bare"},{"tools":{}}]});
        assert_eq!(mcp_summary(&servers), "MCP servers (3)\n• github — 2 tools · auth: oAuth\n• files — 1 tool · auth: notLoggedIn\n• bare");
        assert_eq!(skills_summary(&json!({"data":[{"skills":[]}]})), "No skills are installed.");
        let skills = json!({"data":[{"cwd":"/w","skills":[{"name":"deploy","description":"long form","shortDescription":"\n Ship it \nmore"},{"name":"off","description":"가".repeat(200),"enabled":false},{"name":"plain"}]},{"cwd":"/other","skills":[{"name":"deploy","description":"listed twice"}]}]});
        assert_eq!(skills_summary(&skills), format!("Skills (3)\n• $deploy — Ship it\n• $off — {} (disabled)\n• $plain", "가".repeat(140)));
    }

    #[tokio::test]
    async fn a_fork_never_inherits_a_running_turn() {
        let m = manager();
        let id = open_thread(&m, CodexSettings::default());
        let turns = json!([
            {"id":"done","status":"completed","items":[{"type":"userMessage","id":"u","content":[{"type":"text","text":"earlier"}]}]},
            {"id":"live","status":"inProgress","items":[{"type":"commandExecution","id":"cmd","command":"sleep 60","status":"inProgress"},{"type":"agentMessage","id":"a","text":"so far","status":"completed"}]}
        ]);
        restore_forked(&m, &id, &turns);
        let snap = m.get_snapshot(&id).unwrap();
        assert_eq!((snap.thread.active_turn_id, snap.thread.status), (None, ThreadRunStatus::Idle));
        assert_eq!(snap.items.iter().map(|i| (i.id.as_str(), i.status.as_deref())).collect::<Vec<_>>(), [("u", None), ("cmd", Some("interrupted")), ("a", Some("completed"))]);
        let resumed = open_thread(&m, CodexSettings::default());
        restore(&m, &resumed, &turns);
        assert_eq!(m.get_snapshot(&resumed).unwrap().thread.active_turn_id.as_deref(), Some("live"));
    }

    #[test]
    fn patch_updates_keep_the_file_change_item() {
        let started = native_item(&json!({"type":"fileChange","id":"file","status":"inProgress","changes":[{"path":"a","kind":{"type":"update"},"diff":"+old"}]}), Some("turn")).unwrap();
        let params = json!({"threadId":"t","turnId":"turn","itemId":"file","changes":[{"path":"a","kind":{"type":"update"},"diff":"+1"},{"path":"b","kind":{"type":"add"},"diff":"+2"}]});
        let patched = upserted("item/fileChange/patchUpdated", params.clone(), |id| (id == "file").then(|| started.clone()));
        assert_eq!((patched.status.as_deref(), patched.role, patched.kind, &patched.timestamp), (Some("inProgress"), ChatRole::Tool, ChatItemKind::FileChange, &started.timestamp));
        assert_eq!((patched.diff.as_deref(), &patched.metadata["type"], &patched.metadata["changes"]), (Some("--- a\n+++ a\n+1\n--- b\n+++ b\n+2"), &json!("fileChange"), &params["changes"]));
        let fresh = upserted("item/fileChange/patchUpdated", params, none);
        assert_eq!((fresh.kind, fresh.role, fresh.status.as_deref(), fresh.turn_id.as_deref(), fresh.diff.is_some()), (ChatItemKind::FileChange, ChatRole::Tool, Some("inProgress"), Some("turn"), true));
    }

    #[test]
    fn started_settings_use_only_reported_values_and_keep_overrides() {
        let mut s = CodexSettings::default();
        hydrate_started(&json!({"thread":{}, "reasoningEffort":null, "serviceTier":null}), &mut s);
        assert_eq!(s, CodexSettings::default());
        hydrate_started(&json!({"reasoning_effort":"ultra", "thread":{"serviceTier":"priority"}}), &mut s);
        assert_eq!((s.effort.as_deref(), s.service_tier.as_deref()), (Some("ultra"), Some("priority")));
        let chosen = s.clone();
        hydrate_started(&json!({"reasoningEffort":"low", "service_tier":"flex"}), &mut s);
        assert_eq!(s, chosen);
    }

    #[test]
    fn resume_reply_metadata_accepts_both_spellings() {
        let camel = resumed(&json!({"thread":{"id":"t","name":null,"preview":"\n  로그인 버그를 고쳐줘\n자세히","cwd":"/thread/cwd"},"cwd":"/프로젝트/앱","model":"m","reasoningEffort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandbox":{"type":"workspaceWrite","writableRoots":["/x"],"networkAccess":true}}));
        assert_eq!(camel, json!({"cwd":"/프로젝트/앱","name":null,"preview":"로그인 버그를 고쳐줘","effort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandboxMode":"workspace-write"}));
        let snake = resumed(&json!({"thread":{"id":"t","name":"Fix login","preview":"p","cwd":"/thread/cwd","reasoning_effort":"low","service_tier":"ultrafast"},"approval_policy":"on_request","sandbox_policy":{"mode":"danger_full_access"}}));
        assert_eq!(snake, json!({"cwd":"/thread/cwd","name":"Fix login","preview":"p","effort":"low","serviceTier":"ultrafast","approvalPolicy":"on-request","sandboxMode":"danger-full-access"}));
        assert_eq!(resumed(&json!({"sandbox":"read-only"}))["sandboxMode"], "read-only");
        let foreign = resumed(&json!({"thread":{"id":"t"},"reasoningEffort":null,"serviceTier":"unknown","approvalPolicy":{"granular":{"rules":true}},"sandbox":{"type":"externalSandbox"}}));
        assert!(foreign.as_object().unwrap().values().all(Value::is_null), "{foreign}");
        assert_eq!(resumed(&json!({"thread":{"name":"가".repeat(200)}}))["name"].as_str().unwrap().chars().count(), 80);
    }

    #[test]
    fn resume_reply_carries_its_metadata_in_front_of_the_turns() {
        let mut reply = json!({"thread":{"id":"t","name":"Named","turns":[{"id":"turn-1","items":[]}]},"cwd":"/work","approvalPolicy":"never"});
        carry_resumed(&mut reply);
        let turns = reply["thread"]["turns"].as_array().unwrap();
        assert_eq!((turns.len(), &turns[0][RESUMED]["name"], &turns[0][RESUMED]["cwd"], &turns[0][RESUMED]["approvalPolicy"]), (2, &json!("Named"), &json!("/work"), &json!("never")));
        assert_eq!((&turns[1], &reply["thread"]["id"]), (&json!({"id":"turn-1","items":[]}), &json!("t")));
        let mut bare = json!({"thread":{"id":"t"},"model":"m"});
        carry_resumed(&mut bare);
        assert_eq!((bare["thread"]["turns"].as_array().unwrap().len(), &bare["model"]), (1, &json!("m")));
        for mut odd in [json!({"thread":"t"}), json!({}), json!(null), json!("x")] {
            let before = odd.clone();
            carry_resumed(&mut odd);
            assert_eq!(odd, before);
        }
    }

    #[tokio::test]
    async fn restore_hydrates_what_the_caller_left_unset() {
        let m = manager();
        let meta = json!({"cwd":"/work","name":null,"preview":"first prompt","effort":"ultra","serviceTier":"priority","approvalPolicy":"on-request","sandboxMode":"workspace-write"});
        let turns = json!([{ RESUMED: meta }, {"id":"turn-1","status":"completed","items":[{"type":"userMessage","id":"u","content":[{"type":"text","text":"first prompt"}]},{"type":"contextCompaction","id":"compact"},{"type":"webSearch","id":"ws","query":"q"}]}]);
        let blank = open_thread(&m, CodexSettings::default());
        restore(&m, &blank, &turns);
        let snap = m.get_snapshot(&blank).unwrap();
        assert_eq!((snap.thread.title.as_str(), snap.thread.cwd.as_deref()), ("first prompt", Some("/work")));
        let running = CodexSettings { effort: Some("ultra".into()), service_tier: Some("priority".into()), approval_policy: Some("on-request".into()), sandbox_mode: Some("workspace-write".into()), ..Default::default() };
        assert_eq!((&snap.thread.settings, &m.threads()[&blank].codex_applied), (&ProviderSettings::Codex(running.clone()), &Some(running)));
        assert_eq!((snap.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), snap.thread.active_turn_id), (vec!["u", "ws"], None));

        let asked = CodexSettings { effort: Some("low".into()), service_tier: Some("ultrafast".into()), sandbox_mode: Some("read-only".into()), ..Default::default() };
        let chosen = open_thread(&m, asked.clone());
        m.modify_summary(&chosen, |t| { t.title = "my prompt".into(); t.cwd = Some("/asked".into()); });
        restore(&m, &chosen, &turns);
        let thread = m.get_snapshot(&chosen).unwrap().thread;
        let kept = CodexSettings { approval_policy: Some("on-request".into()), ..asked };
        assert_eq!((thread.title.as_str(), thread.cwd.as_deref(), &thread.settings, &m.threads()[&chosen].codex_applied),
            ("my prompt", Some("/asked"), &ProviderSettings::Codex(kept.clone()), &Some(kept)));
        restore(&m, &chosen, &json!([{ RESUMED: {"name":"Named by Codex"} }]));
        assert_eq!(m.get_snapshot(&chosen).unwrap().thread.title, "Named by Codex");
        let seq = m.get_snapshot(&chosen).unwrap().seq;
        restore(&m, &chosen, &json!([{ RESUMED: resumed(&json!({"thread":{"id":"t"}})) }]));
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
        apply(&m, &id, Some("turn"), Update::Retrying("Reconnecting... 1/5".into()));
        assert_eq!((last_error().as_deref(), m.get_snapshot(&id).unwrap().items.is_empty()), (Some("codex_retry: Reconnecting... 1/5"), true));
        apply(&m, &id, Some("turn"), Update::Event(Payload::TextDelta { item_id: "msg".into(), delta: "back".into() }));
        assert_eq!((last_error(), m.get_snapshot(&id).unwrap().items[0].text.as_str()), (None, "back"));
        apply(&m, &id, Some("turn"), Update::Event(Payload::Error { code: "codex_error".into(), message: "usage limit reached".into() }));
        assert_eq!(last_error().as_deref(), Some("codex_error: usage limit reached"));
        let snap = m.get_snapshot(&id).unwrap();
        let card = snap.items.last().unwrap();
        assert_eq!((card.kind, card.text.as_str()), (ChatItemKind::Error, "usage limit reached"));
        apply(&m, &id, Some("turn"), Update::Event(Payload::TextDelta { item_id: "msg".into(), delta: "!".into() }));
        assert_eq!(last_error().as_deref(), Some("codex_error: usage limit reached"));
    }
}
