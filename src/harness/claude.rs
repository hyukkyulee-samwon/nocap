use super::*;

pub(super) struct ClaudeManager {
    bin: PathBuf,
    commands: Mutex<Vec<String>>,
}
impl ClaudeManager {
    pub(super) fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            commands: Mutex::default(),
        }
    }
    pub(super) async fn probe(&self) -> ProviderCapabilities {
        let mut cap = capability(Provider::Claude, HarnessSurface::ClaudeStreamJson);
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
        cap.models = [
            "fable",
            "opus",
            "sonnet",
            "claude-fable-5-2",
            "claude-opus-5-5",
        ]
        .into_iter()
        .map(|name| ModelOption {
            id: name.into(),
            display_name: name.into(),
            description: None,
            default_effort: None,
            supported_efforts: ["low", "medium", "high", "xhigh", "max"]
                .map(String::from)
                .to_vec(),
            service_tiers: vec![],
            is_default: false,
        })
        .collect();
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
        cap.slash_commands = lock(&self.commands).clone();
        cap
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
        ]);
        if resume.is_some_and(|id| !valid_resume_id(id)) {
            return Err("invalid_resume_id".into());
        }
        validate_settings(&ProviderSettings::Claude(s.clone()))?;
        // One `--flag=value` token each: a value can never be parsed as a flag of its own.
        for (flag, value) in [
            ("--model", s.model.as_deref()),
            ("--effort", s.effort.as_deref()),
            ("--permission-mode", s.permission_mode.as_deref()),
            ("--resume", resume),
        ] {
            if let Some(value) = value {
                cmd.arg(format!("{flag}={value}"));
            }
        }
        if !s.allowed_tools.is_empty() {
            cmd.arg(format!("--allowedTools={}", s.allowed_tools.join(",")));
        }
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let tid = id.to_owned();
        let mut stream = Stream::default();
        let pipe = Pipe::spawn(cmd, m, Some(id), move |m, p, msg| {
            stream.frame(m, p, &tid, &msg)
        })?;
        if let Err(e) = control(&pipe, json!({"subtype":"initialize","hooks":null})).await {
            pipe.close().await;
            return Err(e);
        }
        Ok(())
    }
}
pub(super) async fn control(p: &Pipe, request: Value) -> Result<Value> {
    let id = format!("c{}", p.next.fetch_add(1, Ordering::Relaxed));
    p.rpc(
        id.clone(),
        json!({"type":"control_request","request_id":id,"request":request}),
    )
    .await
}
pub(super) async fn live_settings(
    m: &HarnessManager,
    id: &str,
    old: &ClaudeSettings,
    new: &ClaudeSettings,
) -> Result<()> {
    if old.allowed_tools != new.allowed_tools {
        return Err("restart_required".into());
    }
    let idle = m.summary(id)?.active_turn_id.is_none();
    if old.effort != new.effort {
        if !idle {
            return Err("restart_required".into());
        }
        if let Ok(p) = m.pipe(id) {
            p.close().await;
        }
        return Ok(());
    }
    let p = match m.pipe(id) {
        Ok(p) => p,
        Err(_) if idle => return Ok(()), // All settings will be applied on launch.
        Err(e) => return Err(e),
    };
    if old.model != new.model {
        control(&p, json!({"subtype":"set_model","model":new.model})).await?;
        m.modify_summary(id, |thread| {
            thread.model = new.model.clone();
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
    Ok(())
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
                m.bind(id, p, string(v, "session_id"));
                if let Some(model) = string(v, "model") {
                    m.modify_summary(id, |s| s.model = Some(model));
                }
                if let Ok(commands) = serde_json::from_value(v["slash_commands"].clone()) {
                    *lock(&m.inner.claude.commands) = commands;
                }
                let mut i = item(
                    format!("session:{id}"),
                    None,
                    ChatItemKind::Artifact,
                    v.clone(),
                );
                i.role = ChatRole::System;
                m.publish_event(id, None, Payload::ItemUpserted { item: i });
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
                        if let Some(output) = b["content"].as_str() {
                            i.text = output.into();
                        }
                        i.metadata["tool_result"] = b.clone();
                        i.metadata["tool_use_result"] = v["tool_use_result"].clone();
                        Some(Payload::ItemUpserted { item: i })
                    });
                }
            }
            Some("control_request") => tool_request(m, p, id, turn, v),
            Some("control_cancel_request") => m.cancel_native(p, &v["request_id"], Some(id)),
            Some("rate_limit_event") => {
                let r = &v["rate_limit_info"];
                if let Some(status) = string(r, "status") {
                    m.publish_event(
                        id,
                        turn,
                        Payload::RateLimitUpdated {
                            rate_limit: LiveRateLimit {
                                status,
                                window_label: string(r, "rateLimitType"),
                                utilization: r["utilization"].as_f64(),
                                resets_at: string(r, "resetsAt").or_else(|| {
                                    r["resetsAt"]
                                        .as_i64()
                                        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                                        .map(|d| d.to_rfc3339())
                                }),
                            },
                        },
                    );
                }
            }
            Some("result") => {
                if let Some(turn) = turn {
                    let mut result = item(
                        format!("result:{turn}"),
                        Some(turn),
                        ChatItemKind::Artifact,
                        v.clone(),
                    );
                    result.role = ChatRole::System;
                    m.publish_event(id, Some(turn), Payload::ItemUpserted { item: result });
                    let mut u = usage(&v["usage"]);
                    u.total_cost_usd = v["total_cost_usd"].as_f64();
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
                m.publish_event(id, turn, Payload::ItemUpserted { item: i });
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
                    Some("input_json_delta") => {
                        string(d, "partial_json").map(|delta| Payload::TextDelta { item_id, delta })
                    }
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
    if is_question {
        a.questions = array(&input["questions"])
            .map(|q| {
                let question = string(q, "question")?;
                Some(UserInputQuestion {
                    id: question.clone(),
                    question,
                    header: string(q, "header").unwrap_or_default(),
                    options: serde_json::from_value(q["options"].clone()).ok()?,
                    is_secret: false,
                    multi_select: q["multiSelect"].as_bool().unwrap_or(false),
                })
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
    }
    m.approval(p, key.clone(), a, APPROVAL_TIMEOUT, move |decision| {
        let response = match decision {
            Some(d) if d.decision == "accept" => {
                let mut input = input;
                if is_question && let Some(answers) = d.answers {
                    let answers: std::collections::BTreeMap<_, _> = answers.into_iter()
                        .map(|(q, values)| (q, values.join(", "))).collect();
                    input["answers"] = json!(answers);
                }
                json!({"behavior":"allow","updatedInput":input})
            }
            Some(d) if d.decision == "cancel" =>
                json!({"behavior":"deny","message":"User cancelled","interrupt":true}),
            // Nobody refused. Stop the turn so the agent does not carry on as if they had.
            Some(d) if d.decision == TIMEOUT_DECISION =>
                json!({"behavior":"deny","message":"Approval request timed out with no answer from the user","interrupt":true}),
            _ => json!({"behavior":"deny","message":"User declined","interrupt":false}),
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
