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
    ["-minimal", "-low", "-medium", "-high", "-xhigh", "-max"]
        .iter()
        .any(|suffix| model.ends_with(suffix))
}

/// A conversation the Antigravity desktop app owns and `agy --conversation` cannot open.
pub(crate) fn is_desktop_only_conversation(resume_id: &str) -> bool {
    dirs::home_dir().is_some_and(|home| desktop_only_under(&home, resume_id))
}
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
}
impl AntigravityManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            models: RwLock::new(parse_agy_models(
                "gemini-4-neon-high    Gemini 4 Neon (High)\ngemini-4-neon-xhigh    Gemini 4 Neon (XHigh)\ngemini-4-carbon-high    Gemini 4 Carbon (High)\ngemini-4-hydrogen-high    Gemini 4 Hydrogen (High)",
            )),
        }
    }
    pub(super) async fn probe(&self, home: Option<PathBuf>) -> ProviderCapabilities {
        let names = commands::command_names(Provider::Antigravity, home, Vec::new()).await;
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
            cap.slash_commands = names;
            cap.models = self.models.read().unwrap().clone();
            cap.permission_modes = MODES.map(String::from).into();
            cap.supports_live_settings = true;
            return cap;
        }
        let mut c = unavailable(
            capability(Provider::Antigravity, HarnessSurface::NativeFocusOnly),
            "cli_missing".into(),
        );
        c.slash_commands = names;
        c.install_hint =
            Some("Install Antigravity CLI (`agy`) or use Focus Antigravity App.".into());
        c
    }
    pub(super) async fn launch(
        &self,
        m: &HarnessManager,
        id: &str,
        cwd: Option<&str>,
        resume: Option<&str>,
        s: &AntigravitySettings,
    ) -> Result<()> {
        let mut cmd = cli_command(&cli_binary(&self.bin).ok_or("cli_missing")?);
        cmd.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if let Some(resume) = resume {
            if !valid_resume_id(resume) {
                return Err("invalid_resume_id".into());
            }
            if is_desktop_only_conversation(resume) {
                return Err("antigravity_desktop_only".into());
            }
        }
        let settings = ProviderSettings::Antigravity(s.clone());
        validate_settings(&settings)?;
        m.authorize_settings(None, &settings)?;
        cmd.args(setting_args(s, resume));
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let tid = id.to_owned();
        let (ready, started) = oneshot::channel();
        let mut ready = Some(ready);
        let pipe = Pipe::spawn(cmd, m, Some(id), move |m, p, v| {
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
fn frame(m: &HarnessManager, p: &Pipe, id: &str, v: &Value) {
    let Ok(t) = m.summary(id) else { return };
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
    let Some(turn) = t.active_turn_id.as_deref() else {
        return;
    };
    let events = {
        let threads = m.threads();
        let Some(thread) = threads.get(id) else {
            return;
        };
        payloads(turn, v, &thread.state.snapshot.items)
    };
    for payload in events {
        m.publish_event(id, Some(turn), payload);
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

/// What one stream-json frame adds to the turn it arrived in, in publication order.
fn payloads(turn: &str, v: &Value, items: &[ChatItem]) -> Vec<Payload> {
    let mut out = vec![];
    match v["event"].as_str() {
        Some("step_update") => {
            let step = &v["step_update"];
            let thinking = format!("{turn}:{}:thinking", step["step_index"]);
            let delta = |key| string(step, key).filter(|delta| !delta.is_empty());
            if let Some(delta) = delta("thinking_delta") {
                out.push(Payload::ReasoningDelta {
                    item_id: thinking.clone(),
                    delta,
                });
            }
            if let Some(delta) = delta("text_delta") {
                // Text of a thinking step is reasoning too, not part of the answer.
                let reasoning = step["step_type"].as_str().is_some_and(|kind| {
                    let kind = kind.to_ascii_lowercase();
                    kind.contains("thinking") || kind.contains("reasoning")
                });
                out.push(if reasoning {
                    Payload::ReasoningDelta {
                        item_id: thinking,
                        delta,
                    }
                } else {
                    Payload::TextDelta {
                        item_id: format!("{turn}:{}:message", step["step_index"]),
                        delta,
                    }
                });
            }
            for (key, kind) in [
                ("tool_info", ChatItemKind::ToolCall),
                ("subagent_info", ChatItemKind::Subagent),
            ] {
                if step[key].is_object() {
                    let mut i = item(
                        format!("{turn}:{}:{key}", step["step_index"]),
                        Some(turn),
                        kind,
                        step.clone(),
                    );
                    i.tool_name = string(&step[key], "name").or_else(|| string(step, "tool_name"));
                    i.status = string(step, "state");
                    if key == "tool_info" {
                        tool_details(&mut i, &step[key]);
                    }
                    out.push(Payload::ItemUpserted { item: i });
                }
            }
            if step["usage"].is_object() {
                out.push(Payload::TokenUsageUpdated {
                    usage: usage(&step["usage"]),
                });
            }
        }
        Some("result") => {
            let result = &v["result"];
            if let Some(text) = result["response"].as_str().filter(|s| !s.trim().is_empty()) {
                let streamed = items.iter().rev().find(|i| {
                    i.turn_id.as_deref() == Some(turn)
                        && i.kind == ChatItemKind::Message
                        && i.role == ChatRole::Assistant
                        && i.text.trim().ends_with(text.trim())
                });
                let mut i = streamed.cloned().unwrap_or_else(|| {
                    let mut i = item(
                        format!("{turn}:final:message"),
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
            let status = match result["status"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "success" | "ok" | "completed" => "completed",
                "canceled" | "cancelled" | "interrupted" => "interrupted",
                _ => "failed",
            };
            out.push(Payload::TurnCompleted {
                turn_id: turn.into(),
                status: status.into(),
                error: result.get("error").filter(|e| !e.is_null()).map(|e| {
                    e.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                }),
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
        let step = |fields: Value| json!({"event": "step_update", "step_update": fields});
        vec![
            json!({"event": "init", "conversation_id": "agy-native", "init": {"model": "gemini-4-neon-high"}}),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": "Weighing "})),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": "options"})),
            step(json!({"state": "ACTIVE", "step_index": 1, "thinking_delta": ""})),
            step(
                json!({"state": "ACTIVE", "step_index": 2, "step_type": "THINKING", "text_delta": "Plan first"}),
            ),
            step(
                json!({"state": "ACTIVE", "step_index": 3, "step_type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE", "text_delta": "Done"}),
            ),
            step(json!({"state": "DONE", "step_index": 4, "tool_info": {"name": "Read"}})),
            json!({"event": "result", "result": {"status": "success", "response": "Done"}}),
        ]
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
            for payload in payloads("turn", frame, &state.snapshot.items) {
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
        assert!(payloads("turn", &frames[0], &[]).is_empty());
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

    #[test]
    fn thinking_frames_stream_as_reasoning_and_stay_out_of_the_answer() {
        let items = replay(&turn_frames()).items;
        let rows: Vec<_> = items
            .iter()
            .map(|i| (i.id.as_str(), i.kind, i.text.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "turn:1:thinking",
                    ChatItemKind::Reasoning,
                    "Weighing options"
                ),
                ("turn:2:thinking", ChatItemKind::Reasoning, "Plan first"),
                ("turn:3:message", ChatItemKind::Message, "Done"),
                ("turn:4:tool_info", ChatItemKind::ToolCall, ""),
            ]
        );
        // An empty delta opens no card of its own.
        let empty = json!({"event": "step_update", "step_update": {"step_index": 9, "thinking_delta": "", "text_delta": ""}});
        assert!(payloads("turn", &empty, &[]).is_empty());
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
