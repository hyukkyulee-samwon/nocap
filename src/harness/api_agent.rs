//! Local tools and conversation state. The host supplies only the provider transport.
use super::*;
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::MetadataExt,
};

const MAX_TOOL_ROUNDS: usize = 24;
const OUTPUT_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug)]
#[allow(dead_code)] // Used by hosts that install a native API transport.
pub struct NativeApiModelRequest {
    pub provider: Provider,
    pub selector: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub payload: Value,
    pub thread_id: String,
    pub turn_id: String,
    pub history_account_id: Option<String>,
}
#[derive(Clone, Debug)]
#[allow(dead_code)] // Used by hosts that install a native API transport.
pub enum NativeApiStreamChunk {
    TextDelta(String),
    ReasoningDelta(String),
}
#[derive(Clone, Debug)]
pub struct NativeApiToolCall {
    /// Stable across retries, unique within the thread (including unsigned Gemini calls).
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
}
#[derive(Clone, Debug)]
pub struct NativeApiModelResponse {
    pub account_id: String,
    pub account_label: String,
    pub model: String,
    /// Failovers for this model request, aggregated by the harness across the turn.
    pub failovers: usize,
    /// Responses output array, or the complete Gemini candidate content object.
    pub raw_output: Value,
    pub tool_calls: Vec<NativeApiToolCall>,
    pub assistant_text: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub reasoning_tokens: u64,
}
pub type NativeApiRunner = Arc<
    dyn Fn(
            NativeApiModelRequest,
            mpsc::UnboundedSender<NativeApiStreamChunk>,
        ) -> Pin<Box<dyn Future<Output = Result<NativeApiModelResponse>> + Send>>
        + Send
        + Sync,
>;

pub(super) fn enabled(settings: &ProviderSettings) -> bool {
    settings.provider() != Provider::Claude && settings.api_credit_account_id().is_some()
}

const CREDENTIAL_HOME_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".codex",
    ".claude",
    ".gemini",
    "Library/Keychains",
    ".gnupg",
    ".kube",
    ".docker",
    ".azure",
    ".password-store",
    ".terraform.d",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".cargo/config",
    ".cargo/config.toml",
    ".local/share/uv/credentials",
];

type FileIdentity = (u64, u64);

fn identity(meta: &fs::Metadata) -> FileIdentity {
    (meta.dev(), meta.ino())
}

fn path_identity(path: &Path) -> Option<FileIdentity> {
    fs::metadata(path).ok().map(|meta| identity(&meta))
}

fn volume_alias(path: &Path) -> bool {
    within(path, Path::new("/System/Volumes/Data")) || within(path, Path::new("/.vol"))
}

/// Validate before any fallback, attachment access, or model request.
pub(super) fn workspace(cwd: Option<&str>) -> Result<PathBuf> {
    let denied = "workspace_required";
    let cwd = Path::new(cwd.filter(|s| !s.trim().is_empty()).ok_or(denied)?);
    let raw_home = dirs::home_dir().ok_or(denied)?;
    let home = raw_home.canonicalize().map_err(|_| denied)?;
    let path = match cwd.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => cwd.to_owned(),
    };
    if volume_alias(&path) {
        return Err(denied.into());
    }
    let root = path.canonicalize().map_err(|_| denied)?;
    if volume_alias(&root) || !root.is_dir() {
        return Err(denied.into());
    }
    let mut forbidden = private_directories();
    for base in [
        dirs::data_dir(),
        dirs::config_dir(),
        Some(home.join("Library/Application Support")),
        Some(home.join(".config")),
        Some(raw_home.join("Library/Application Support")),
        Some(raw_home.join(".config")),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(phys) = base.canonicalize() {
            forbidden.push(phys);
        }
        forbidden.push(base);
    }
    let mut private_ids: HashSet<_> = forbidden.iter().filter_map(|p| path_identity(p)).collect();
    let root_id = path_identity(&root).ok_or(denied)?;
    private_ids.insert(path_identity(&home).ok_or(denied)?);
    if within(&home, &root)
        || protected_with(&path, &forbidden)
        || protected_with(&root, &forbidden)
        // A normal project can live below the account's known home path.
        // An alternate mount of that same home is a forbidden ancestor.
        || root.ancestors().any(|p| p != home && path_identity(p).is_some_and(|id| private_ids.contains(&id)))
        || forbidden
            .iter()
            .map(PathBuf::as_path)
            .chain([home.as_path()])
            .flat_map(Path::ancestors)
            .any(|p| path_identity(p) == Some(root_id))
        || forbidden.iter().any(|dir| within(dir, &path) || within(dir, &root))
    {
        return Err(denied.into());
    }
    Ok(root)
}

#[derive(Default)]
pub(crate) struct NativeThreadHistory {
    responses: Vec<Value>,
    gemini: Vec<Value>,
    last_account_id: Option<String>,
}

impl NativeThreadHistory {
    pub(crate) fn conversation(&mut self, provider: Provider) -> &mut Vec<Value> {
        if provider == Provider::Codex {
            &mut self.responses
        } else {
            &mut self.gemini
        }
    }

    pub(crate) fn seed<'a>(
        &mut self,
        provider: Provider,
        messages: impl DoubleEndedIterator<Item = (bool, &'a str)>,
    ) {
        let conversation = self.conversation(provider);
        if !conversation.is_empty() {
            return;
        }
        let mut remaining = PREAMBLE_BYTES;
        for (user, text) in messages
            .rev()
            .filter(|(_, text)| !text.trim().is_empty())
            .take(PREAMBLE_TURNS)
        {
            let count = text.floor_char_boundary(text.len().min(remaining));
            if count == 0 {
                break;
            }
            conversation.push(message(provider, user, &text[..count]));
            remaining -= count;
            if count < text.len() || remaining == 0 {
                break;
            }
        }
        conversation.reverse();
    }
}

fn message(provider: Provider, user: bool, text: &str) -> Value {
    let role = if user {
        "user"
    } else if provider == Provider::Codex {
        "assistant"
    } else {
        "model"
    };
    if provider == Provider::Codex {
        json!({"role":role,"content":text})
    } else {
        json!({"role":role,"parts":[{"text":text}]})
    }
}

fn user_message(provider: Provider, prompt: &str, images: &[Image]) -> Result<Value> {
    if images.is_empty() {
        return Ok(message(provider, true, prompt));
    }
    let openai = provider == Provider::Codex;
    let mut parts = Vec::new();
    for image in images {
        use base64::{Engine, engine::general_purpose::STANDARD};
        if !openai && image.mime == "image/gif" {
            return Err("gif_unsupported_for_gemini".into());
        }
        let mut bytes = Vec::new();
        anchored::read(Path::new(&image.path))?
            .take(MAX_ATTACHMENT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
            return Err("attachment_too_large".into());
        }
        let data = STANDARD.encode(bytes);
        parts.push(if openai {
            json!({"type":"input_image","image_url":format!("data:{};base64,{data}", image.mime)})
        } else {
            json!({"inlineData":{"mimeType":image.mime,"data":data}})
        });
    }
    if !prompt.is_empty() {
        parts.push(if openai {
            json!({"type":"input_text","text":prompt})
        } else {
            json!({"text":prompt})
        });
    }
    Ok(if openai {
        json!({"role":"user","content":parts})
    } else {
        json!({"role":"user","parts":parts})
    })
}

fn declarations(openai: bool) -> Vec<Value> {
    type Spec = (
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
        &'static [&'static str],
    );
    const SPECS: &[Spec] = &[
        (
            "read_file",
            "Read an inclusive one-based line range, up to 400 lines or 32 KiB. Check truncated and continue at next_line when present. A single oversized line is clipped.",
            &[
                ("path", "string"),
                ("start_line", "integer"),
                ("end_line", "integer"),
            ],
            &["path"],
        ),
        (
            "list_dir",
            "List entries in a workspace directory.",
            &[("path", "string")],
            &[],
        ),
        (
            "search_files",
            "Search for literal text in files matching an optional glob.",
            &[("query", "string"), ("path", "string"), ("glob", "string")],
            &["query"],
        ),
        (
            "write_file",
            "Create or overwrite a UTF-8 workspace file.",
            &[("path", "string"), ("content", "string")],
            &["path", "content"],
        ),
        (
            "edit_file",
            "Replace one unique exact occurrence in a workspace file.",
            &[
                ("path", "string"),
                ("target", "string"),
                ("replacement", "string"),
            ],
            &["path", "target", "replacement"],
        ),
        (
            "run_command",
            "Run a shell command in the workspace.",
            &[("command", "string"), ("timeout_secs", "integer")],
            &["command"],
        ),
    ];
    SPECS.iter().map(|(name, description, fields, required)| {
        let mut properties = serde_json::Map::new();
        for &(key, kind) in *fields {
            let ty = if openai { kind.into() } else { kind.to_uppercase() };
            properties.insert(key.into(), json!({"type":ty}));
        }
        let mut params = json!({"type":if openai {"object"} else {"OBJECT"},"properties":properties,"required":required});
        if openai {
            params["additionalProperties"] = json!(false);
            json!({"type":"function","strict":false,"name":name,"description":description,"parameters":params})
        } else {
            json!({"name":name,"description":description,"parameters":params})
        }
    }).collect()
}

struct Turn {
    manager: HarnessManager,
    thread: HarnessThreadSummary,
    generation: String,
    id: String,
    root: PathBuf,
    approval_timeout: Duration,
}

impl HarnessManager {
    pub(super) fn start_native_turn(
        &self,
        thread: HarnessThreadSummary,
        prompt: &str,
        images: &[Image],
    ) -> Result<String> {
        self.start_native_turn_with_approval_timeout(thread, prompt, images, APPROVAL_TIMEOUT)
    }

    pub(crate) fn start_native_turn_with_approval_timeout(
        &self,
        thread: HarnessThreadSummary,
        prompt: &str,
        images: &[Image],
        approval_timeout: Duration,
    ) -> Result<String> {
        let root = workspace(thread.cwd.as_deref())?;
        let input = user_message(thread.provider, prompt, images)?;
        let generation = self.generation(&thread.thread_id)?;
        let turn = Turn {
            manager: self.clone(),
            thread,
            generation,
            id: uid(),
            root,
            approval_timeout,
        };
        let (cancel, mut stopped) = watch::channel(false);
        let mut history = Vec::new();
        let mut history_owner = None;
        let mut started = false;
        self.publish(&turn.thread.thread_id, Some(&turn.id), |r| {
            if self.inner.closed.load(Ordering::Acquire)
                || r.closing
                || r.generation != turn.generation
                || r.state.snapshot.thread.active_turn_id.is_some()
            {
                return None;
            }
            history_owner.clone_from(&r.native_history.last_account_id);
            history.clone_from(r.native_history.conversation(turn.thread.provider));
            history.push(input);
            r.preamble = None;
            r.sent_preamble = None;
            r.native_cancel = Some(cancel);
            started = true;
            Some(Payload::TurnStarted {
                turn_id: turn.id.clone(),
                model: turn.thread.model.clone(),
            })
        });
        if !started {
            return Err("native_turn_unavailable".into());
        }
        if turn.thread.api_credit_route.is_some() {
            turn.update(|r| {
                let mut thread = r.state.snapshot.thread.clone();
                thread.api_credit_route = None;
                Some(Payload::ThreadUpdated { thread })
            });
        }
        let mut user = item(uid(), Some(&turn.id), ChatItemKind::Message, Value::Null);
        user.role = ChatRole::User;
        user.text = prompt.into();
        if !images.is_empty() {
            user.metadata = json!({"attachments":images.iter().map(|i|json!({"path":i.path,"mime":i.mime})).collect::<Vec<_>>()});
        }
        turn.emit(Payload::ItemUpserted { item: user });
        let id = turn.id.clone();
        tokio::spawn(async move {
            use futures_util::FutureExt;
            let result =
                std::panic::AssertUnwindSafe(turn.run(&mut history, history_owner, &mut stopped))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err("native_runner_panicked".into()));
            turn.update(|r| {
                let interrupted = r.native_cancel.take().is_some_and(|c| *c.borrow());
                let (status, error) = if interrupted {
                    ("interrupted", None)
                } else {
                    match result {
                        Ok(()) => ("completed", None),
                        Err(e) => ("failed", Some(e)),
                    }
                };
                Some(Payload::TurnCompleted {
                    turn_id: turn.id.clone(),
                    status: status.into(),
                    error,
                })
            });
        });
        Ok(id)
    }

    pub(super) async fn stop_native_turn(&self, id: &str) {
        let mut wait = None;
        let Ok(thread) = self.summary(id) else { return };
        let Some(active) = thread.active_turn_id else {
            return;
        };
        self.publish(id, Some(&active), |r| {
            let mut thread = r.state.snapshot.thread.clone();
            if thread.active_turn_id.as_ref() != Some(&active) {
                return None;
            }
            let cancel = r.native_cancel.as_ref()?;
            cancel.send_replace(true);
            wait = Some(cancel.clone());
            thread.status = ThreadRunStatus::Stopping;
            Some(Payload::ThreadUpdated { thread })
        });
        if let Some(cancel) = wait {
            cancel.closed().await;
        }
    }
}

impl Turn {
    fn openai(&self) -> bool {
        self.thread.provider == Provider::Codex
    }
    fn update(&self, make: impl FnOnce(&mut ThreadRuntime) -> Option<Payload>) {
        self.manager
            .publish(&self.thread.thread_id, Some(&self.id), |r| {
                if r.closing
                    || r.generation != self.generation
                    || r.state.snapshot.thread.active_turn_id.as_ref() != Some(&self.id)
                {
                    return None;
                }
                make(r)
            });
    }
    fn emit(&self, payload: Payload) {
        self.update(|_| Some(payload));
    }

    async fn run(
        &self,
        history: &mut Vec<Value>,
        mut history_owner: Option<String>,
        stopped: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        let runner = self
            .manager
            .inner
            .native_api_runner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("native_api_runner_unavailable")?;
        let mut tokens = usage(&Value::Null);
        let mut failovers = 0usize;
        let tools = declarations(self.openai());
        let mut results = HashMap::<String, Value>::new();
        let instructions = format!(
            "You are a coding assistant working in {}. Use list_dir, search_files, read_file, write_file, edit_file and run_command for tasks in this workspace.",
            self.root.display()
        );
        for round in 0..MAX_TOOL_ROUNDS {
            if *stopped.borrow() {
                return Err("interrupted".into());
            }
            let settings = &self.thread.settings;
            let effort = match settings {
                ProviderSettings::Codex(s) => s.effort.clone(),
                ProviderSettings::Antigravity(s) => s.effort.clone(),
                _ => return Err("unsupported_provider".into()),
            };
            let payload = if self.openai() {
                json!({"instructions":instructions,"input":history,"tools":tools,"store":false,"include":["reasoning.encrypted_content"]})
            } else {
                json!({"systemInstruction":{"parts":[{"text":instructions}]},"contents":history,"tools":[{"functionDeclarations":tools}]})
            };
            let request = NativeApiModelRequest {
                provider: self.thread.provider,
                selector: settings
                    .api_credit_account_id()
                    .ok_or("missing_selector")?
                    .into(),
                model: settings.model().map(str::to_owned),
                effort,
                payload,
                thread_id: self.thread.thread_id.clone(),
                turn_id: self.id.clone(),
                history_account_id: history_owner.clone(),
            };
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut response = runner(request, tx);
            let mut streamed = String::new();
            let mut chunk = |chunk| match chunk {
                NativeApiStreamChunk::TextDelta(delta) => {
                    streamed.push_str(&delta);
                    self.emit(Payload::TextDelta {
                        item_id: format!("{}:{round}:text", self.id),
                        delta,
                    });
                }
                NativeApiStreamChunk::ReasoningDelta(delta) => self.emit(Payload::ReasoningDelta {
                    item_id: format!("{}:{round}:reason", self.id),
                    delta,
                }),
            };
            let response = loop {
                tokio::select! {
                    biased;
                    _ = stopped.changed() => return Err("interrupted".into()),
                    result = &mut response => break result,
                    Some(c) = rx.recv() => chunk(c),
                }
            };
            rx.close();
            while let Ok(c) = rx.try_recv() {
                if *stopped.borrow() {
                    return Err("interrupted".into());
                }
                chunk(c);
            }
            let resp = response?;
            let text_id = format!("{}:{round}:text", self.id);
            if let Some(rest) = resp.assistant_text.strip_prefix(&streamed) {
                if !rest.is_empty() {
                    self.emit(Payload::TextDelta {
                        item_id: text_id,
                        delta: rest.into(),
                    });
                }
            } else if !resp.assistant_text.is_empty() {
                // A provider can revise streamed text in its authoritative final message.
                let mut final_item =
                    item(text_id, Some(&self.id), ChatItemKind::Message, Value::Null);
                final_item.text = resp.assistant_text.clone();
                final_item.status = Some("completed".into());
                self.emit(Payload::ItemUpserted { item: final_item });
            }
            failovers = failovers.saturating_add(resp.failovers);
            if self.openai()
                && history_owner
                    .as_deref()
                    .is_some_and(|prev| prev != resp.account_id)
            {
                history.retain(|item| item["type"] != "reasoning");
                for item in history.iter_mut().filter_map(Value::as_object_mut) {
                    item.remove("id");
                }
            }
            history_owner = Some(resp.account_id.clone());
            let route = ApiCreditRouteInfo {
                turn_id: self.id.clone(),
                account_id: resp.account_id,
                account_label: resp.account_label,
                failovers,
            };
            self.update(|r| {
                let mut thread = r.state.snapshot.thread.clone();
                if thread.api_credit_route.as_ref() == Some(&route)
                    && thread.model.as_ref() == Some(&resp.model)
                    && resp.failovers == 0
                {
                    return None;
                }
                thread.model = Some(resp.model);
                thread.api_credit_route = Some(route);
                Some(Payload::ThreadUpdated { thread })
            });
            tokens.input_tokens = tokens.input_tokens.saturating_add(resp.input_tokens);
            tokens.output_tokens = tokens.output_tokens.saturating_add(resp.output_tokens);
            tokens.cached_input_tokens = tokens
                .cached_input_tokens
                .saturating_add(resp.cached_input_tokens);
            tokens.reasoning_tokens = tokens
                .reasoning_tokens
                .saturating_add(resp.reasoning_tokens);
            tokens.total_tokens = tokens.input_tokens.saturating_add(tokens.output_tokens);
            self.emit(Payload::TokenUsageUpdated {
                usage: tokens.clone(),
            });
            if self.openai() && resp.raw_output.as_array().is_some_and(|a| !a.is_empty()) {
                history.extend(array(&resp.raw_output).cloned());
            } else if !self.openai()
                && resp.raw_output["parts"]
                    .as_array()
                    .is_some_and(|p| !p.is_empty())
            {
                history.push(resp.raw_output.clone());
            } else if resp.tool_calls.is_empty() {
                let text = if resp.assistant_text.is_empty() {
                    &streamed
                } else {
                    &resp.assistant_text
                };
                if !text.trim().is_empty() {
                    history.push(message(self.thread.provider, false, text));
                }
            } else {
                return Err("missing_native_tool_history".into());
            }
            let finished = resp.tool_calls.is_empty();
            let mut parts = Vec::new();
            for call in &resp.tool_calls {
                if *stopped.borrow() {
                    return Err("interrupted".into());
                }
                if call.call_id.is_empty() {
                    return Err("missing_native_call_id".into());
                }
                let result = match results.get(&call.call_id) {
                    Some(result) => result.clone(),
                    None => {
                        let result = self.tool(call, stopped).await;
                        if *stopped.borrow() {
                            return Err("interrupted".into());
                        }
                        let result = result.unwrap_or_else(|error| json!({"error":error}));
                        results.insert(call.call_id.clone(), result.clone());
                        result
                    }
                };
                if self.openai() {
                    history.push(json!({"type":"function_call_output","call_id":call.call_id,"output":result.to_string()}));
                } else {
                    let mut reply = json!({"name":call.name,"response":result});
                    if array(&resp.raw_output["parts"])
                        .any(|p| p["functionCall"]["id"].as_str() == Some(&call.call_id))
                    {
                        reply["id"] = json!(call.call_id);
                    }
                    parts.push(json!({"functionResponse":reply}));
                }
            }
            if !parts.is_empty() {
                history.push(json!({"role":"user","parts":parts}));
            }
            // Commit only complete call/result batches, so cancellation leaves replayable input.
            self.update(|r| {
                r.native_history.last_account_id.clone_from(&history_owner);
                r.native_history
                    .conversation(self.thread.provider)
                    .clone_from(history);
                None
            });
            if finished {
                return Ok(());
            }
            tokio::task::yield_now().await;
        }
        Err("native_tool_round_limit".into())
    }

    async fn approval(
        &self,
        call: &NativeApiToolCall,
    ) -> Result<(
        String,
        oneshot::Receiver<Option<ApprovalResolution>>,
        Option<EditBase>,
    )> {
        let kind = if call.name == "run_command" {
            ApprovalKind::CommandExecution
        } else {
            ApprovalKind::FileChange
        };
        let mut a = request(
            &self.thread.thread_id,
            Some(self.id.clone()),
            self.thread.provider,
            kind,
            &call.name,
        );
        a.options.retain(|o| o.id != "accept_session");
        a.tool_name = Some(call.name.clone());
        let mut input = serde_json::Map::new();
        for key in [
            "command",
            "path",
            "content",
            "target",
            "replacement",
            "timeout_secs",
        ] {
            if let Some(value) = call.arguments.get(key) {
                if let Some(text) = value.as_str() {
                    input.insert(key.into(), json!(capped(text, APPROVAL_BYTES)));
                } else if let Some(n) = value.as_u64() {
                    input.insert(key.into(), json!(n));
                }
            }
        }
        let mut expected = None;
        if matches!(call.name.as_str(), "write_file" | "edit_file") {
            let root = self.root.clone();
            let call = call.clone();
            let (base, preview) = tokio::task::spawn_blocking(move || -> Result<_> {
                let path = scoped(
                    &root,
                    required(&call.arguments, "path")?,
                    call.name == "write_file",
                    true,
                )?;
                let edit = prepare_edit(&root, &path, &call)?;
                Ok((edit.base, capped(&edit.diff, APPROVAL_BYTES)))
            })
            .await
            .map_err(|e| e.to_string())??;
            expected = Some(base);
            a.diff = Some(preview.clone());
            input.insert("diff_preview".into(), json!(preview));
        }
        a.tool_input = Some(Value::Object(input));
        a.cwd = Some(self.root.display().to_string());
        a.command = call.arguments["command"]
            .as_str()
            .map(|s| capped(s, APPROVAL_BYTES));
        a.description = call.arguments["path"]
            .as_str()
            .map(|s| capped(s, APPROVAL_BYTES));
        let id = a.approval_id.clone();
        let (tx, rx) = oneshot::channel();
        self.update(|r| {
            if r.native_cancel.as_ref().is_none_or(|c| *c.borrow()) {
                return None;
            }
            let pending = PendingApproval {
                api_turn: Some(self.id.clone()),
                generation: self.generation.clone(),
                thread: self.thread.thread_id.clone(),
                native: Value::Null,
                revision: a.revision,
                deadline: Instant::now() + self.approval_timeout,
                permissions: None,
                claude_questions: None,
                cancelled: Default::default(),
                options: a.options.clone(),
                denial: Value::Null,
                tx,
            };
            lock(&self.manager.inner.approvals.pending).insert(id.clone(), pending);
            Some(Payload::ApprovalOpened { approval: a })
        });
        Ok((id, rx, expected))
    }

    async fn tool(
        &self,
        call: &NativeApiToolCall,
        stopped: &mut watch::Receiver<bool>,
    ) -> Result<Value> {
        let mut expected = None;
        if matches!(
            call.name.as_str(),
            "write_file" | "edit_file" | "run_command"
        ) {
            let (readonly, ask) = match &self.thread.settings {
                ProviderSettings::Codex(s) => (
                    s.sandbox_mode.as_deref() == Some("read-only"),
                    s.approval_policy.as_deref() != Some("never"),
                ),
                ProviderSettings::Antigravity(s) => (
                    s.mode.as_deref() == Some("plan"),
                    match s.mode.as_deref() {
                        Some("auto" | "bypass-permissions") => false,
                        Some("accept-edits") => call.name == "run_command",
                        _ => true,
                    },
                ),
                _ => return Err("unsupported_provider".into()),
            };
            if readonly {
                return Err("read-only workspace: tool denied".into());
            }
            if ask {
                let (id, mut rx, preview_base) = self.approval(call).await?;
                expected = preview_base;
                let answer = tokio::select! {
                    biased;
                    _ = stopped.changed() => return Err("interrupted".into()),
                    answer = timeout(self.approval_timeout, &mut rx) => answer,
                };
                let decision = match answer {
                    Ok(result) => result.ok().flatten(),
                    Err(_) => {
                        let mut expired = false;
                        self.update(|_| {
                            expired = lock(&self.manager.inner.approvals.pending)
                                .remove(&id)
                                .is_some();
                            expired.then(|| Payload::ApprovalResolved {
                                approval_id: id,
                                decision: TIMEOUT_DECISION.into(),
                            })
                        });
                        if expired {
                            None
                        } else {
                            rx.await.ok().flatten()
                        }
                    }
                };
                match decision.as_ref().map(|d| d.decision.as_str()) {
                    Some("accept") => {}
                    Some("cancel" | TIMEOUT_DECISION) | None => {
                        self.update(|r| {
                            if let Some(cancel) = &r.native_cancel {
                                cancel.send_replace(true);
                            }
                            None
                        });
                        return Err("interrupted".into());
                    }
                    _ => return Err("tool execution denied".into()),
                }
            }
        }
        if *stopped.borrow() {
            return Err("interrupted".into());
        }
        if call.name == "run_command" {
            return self.command(call, stopped).await;
        }
        // Await a started filesystem operation through completion. An interrupted
        // write may not be left running after the terminal event.
        let root = self.root.clone();
        let input = call.clone();
        let cancel = stopped.clone();
        let manager = self.manager.clone();
        let (value, change) = tokio::task::spawn_blocking(move || {
            let _edit = matches!(input.name.as_str(), "write_file" | "edit_file")
                .then(|| lock(&manager.inner.native_file_edits));
            if *cancel.borrow() {
                return Err("interrupted".into());
            }
            file_tool(&root, &input, expected.as_ref())
        })
        .await
        .map_err(|e| e.to_string())??;
        if let Some((path, diff)) = change {
            let mut i = item(
                uid(),
                Some(&self.id),
                ChatItemKind::FileChange,
                json!({"path":path,"diff":diff}),
            );
            i.role = ChatRole::Tool;
            i.title = Some(path);
            i.status = Some("completed".into());
            i.tool_name = Some(call.name.clone());
            i.diff = Some(diff);
            self.emit(Payload::ItemUpserted { item: i });
        }
        Ok(value)
    }
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| format!("expected string argument {key}"))
}

fn private_directories() -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/opt/homebrew/var"),
        PathBuf::from("/usr/local/var"),
    ];
    for app in ["nocap", "token-radar"] {
        for base in [dirs::data_dir(), dirs::config_dir()].into_iter().flatten() {
            paths.push(base.join(app));
        }
        if let Some(home) = dirs::home_dir() {
            paths.push(home.join("Library/Application Support").join(app));
            paths.push(home.join(format!(".{app}")));
        }
    }
    if let Some(home) = dirs::home_dir() {
        paths.extend(CREDENTIAL_HOME_DIRS.iter().map(|rel| home.join(rel)));
    }
    paths.sort();
    paths.dedup();
    let physical: Vec<_> = paths.iter().filter_map(|p| p.canonicalize().ok()).collect();
    paths.extend(physical);
    paths.sort();
    paths.dedup();
    paths
}

fn app_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"nocap") || name.eq_ignore_ascii_case(b"token-radar")
}

fn secret_name(name: &[u8]) -> bool {
    name.get(..10)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"store.json"))
        || [
            b"proxy_token".as_slice(),
            b"remote_devices.json",
            b"history.json",
        ]
        .iter()
        .any(|s| name.eq_ignore_ascii_case(s))
}

fn within(path: &Path, directory: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut components = path.iter();
        directory.iter().all(|part| {
            components.next().is_some_and(|p| {
                p.as_encoded_bytes()
                    .eq_ignore_ascii_case(part.as_encoded_bytes())
            })
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        path.starts_with(directory)
    }
}

fn protected_with(path: &Path, private: &[PathBuf]) -> bool {
    if private.iter().any(|dir| within(path, dir)) {
        return true;
    }
    let mut in_app = false;
    for part in path.iter() {
        let name = part.as_encoded_bytes();
        if name.strip_prefix(b".").is_some_and(app_name) || (in_app && secret_name(name)) {
            return true;
        }
        in_app |= app_name(name);
    }
    false
}

fn protected(path: &Path) -> bool {
    protected_with(path, &private_directories())
}

fn git_write_denied(path: &Path) -> bool {
    path.iter()
        .any(|part| part.as_encoded_bytes().eq_ignore_ascii_case(b".git"))
        || path.ancestors().take(2).any(|p| {
            p.file_name().is_some_and(|n| {
                n.as_encoded_bytes()
                    .eq_ignore_ascii_case(b".nocap-worktrees")
            })
        })
}

/// Resolve the longest existing prefix. Missing descendants are opened/created
/// with no-follow directory descriptors only when the approved write commits.
fn scoped(root: &Path, name: &str, create: bool, writing: bool) -> Result<PathBuf> {
    let path = root.join(name);
    let private = private_directories();
    let denied = |p: &Path| {
        volume_alias(p) || protected_with(p, &private) || (writing && git_write_denied(p))
    };
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
        || denied(&path)
    {
        return Err("workspace path denied".into());
    }
    let mut existing = path.as_path();
    loop {
        match existing.symlink_metadata() {
            Ok(_) => break,
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                existing = existing.parent().ok_or("invalid path")?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let mut resolved = existing.canonicalize().map_err(|e| e.to_string())?;
    let missing = path.strip_prefix(existing).map_err(|_| "invalid path")?;
    if !missing.as_os_str().is_empty() {
        resolved.push(missing);
    }
    let private_ids: HashSet<_> = private.iter().filter_map(|p| path_identity(p)).collect();
    if !resolved.starts_with(root)
        || denied(&resolved)
        || resolved
            .ancestors()
            .take_while(|p| p.starts_with(root))
            .any(|p| path_identity(p).is_some_and(|id| private_ids.contains(&id)))
    {
        return Err("workspace path denied".into());
    }
    Ok(resolved)
}

// Keep the directory open across publication of a replacement. Replacing a file
// atomically also avoids writing through an alias to an existing inode.
mod anchored {
    use super::*;
    use std::ffi::{c_char, c_int};
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
    };
    #[cfg(target_os = "macos")]
    type Mode = u16;
    #[cfg(not(target_os = "macos"))]
    type Mode = u32;
    unsafe extern "C" {
        fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(dir: c_int, name: *const c_char, mode: Mode) -> c_int;
        fn renameat(old: c_int, source: *const c_char, new: c_int, dest: *const c_char) -> c_int;
        fn unlinkat(dir: c_int, name: *const c_char, flags: c_int) -> c_int;
    }
    // openat(2) uses the platform fcntl.h constants. All traversals use
    // O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, including the final file.
    #[cfg(target_os = "macos")]
    mod flags {
        pub const SAFE_OPEN: i32 = 0x100 | 0x1000000 | 0x4;
        pub const DIRECTORY: i32 = 0x100000;
        pub const CREATE_EXCLUSIVE: i32 = 0x200 | 0x800;
    }
    #[cfg(not(target_os = "macos"))]
    mod flags {
        #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
        pub const DIRECTORY: i32 = 0o40000;
        #[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
        pub const DIRECTORY: i32 = 0o200000;
        pub const SAFE_OPEN: i32 = (DIRECTORY << 1) | 0o2000000 | 0o4000;
        pub const CREATE_EXCLUSIVE: i32 = 0o100 | 0o200;
    }

    fn open_at(dir: &fs::File, name: &CString, flags: c_int) -> io::Result<fs::File> {
        // name is NUL-terminated and dir stays open throughout the syscall.
        let fd = unsafe {
            openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | flags::SAFE_OPEN,
                0o600 as c_int,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { fs::File::from_raw_fd(fd) })
    }
    fn parent(
        path: &Path,
        create_under: Option<&Path>,
        private_ids: &HashSet<FileIdentity>,
    ) -> Result<(fs::File, CString)> {
        let mut dir = fs::File::open("/").map_err(|e| e.to_string())?;
        let mut parts = path
            .strip_prefix("/")
            .map_err(|_| "invalid path")?
            .iter()
            .peekable();
        let mut prefix = PathBuf::from("/");
        while let Some(part) = parts.next() {
            if private_ids.contains(&identity(&dir.metadata().map_err(|e| e.to_string())?)) {
                return Err("workspace path denied".into());
            }
            let name = CString::new(part.as_bytes()).map_err(|_| "invalid path")?;
            if parts.peek().is_none() {
                return Ok((dir, name));
            }
            prefix.push(part);
            dir = match open_at(&dir, &name, flags::DIRECTORY) {
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        && create_under
                            .is_some_and(|root| prefix != root && prefix.starts_with(root))
                        && !protected(&prefix)
                        && !git_write_denied(&prefix) =>
                {
                    if unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                        let e = io::Error::last_os_error();
                        if e.kind() != io::ErrorKind::AlreadyExists {
                            return Err(e.to_string());
                        }
                    }
                    open_at(&dir, &name, flags::DIRECTORY)
                }
                result => result,
            }
            .map_err(|e| e.to_string())?;
        }
        Err("expected a file".into())
    }
    pub(super) fn read(path: &Path) -> Result<fs::File> {
        let private = private_directories();
        if protected_with(path, &private) || volume_alias(path) {
            return Err("workspace path denied".into());
        }
        let private_ids = private.iter().filter_map(|p| path_identity(p)).collect();
        let (dir, name) = parent(path, None, &private_ids)?;
        let file = open_at(&dir, &name, 0).map_err(|e| e.to_string())?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if private_ids.contains(&identity(&meta)) {
            return Err("workspace path denied".into());
        }
        if !meta.is_file() || meta.nlink() != 1 {
            return Err("expected an unaliased regular file".into());
        }
        Ok(file)
    }
    pub(super) fn replace(
        root: &Path,
        path: &Path,
        content: &str,
        perms: Option<fs::Permissions>,
    ) -> Result<()> {
        let private_ids = private_directories()
            .iter()
            .filter_map(|p| path_identity(p))
            .collect();
        let (dir, name) = parent(path, Some(root), &private_ids)?;
        let temp = CString::new(format!(".nocap-edit-{}", uid())).unwrap();
        let mut f = open_at(&dir, &temp, 1 | flags::CREATE_EXCLUSIVE).map_err(|e| e.to_string())?;
        let result = (|| {
            f.write_all(content.as_bytes())?;
            f.set_permissions(perms.unwrap_or_else(|| fs::Permissions::from_mode(0o644)))?;
            if unsafe {
                renameat(
                    dir.as_raw_fd(),
                    temp.as_ptr(),
                    dir.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() {
            unsafe {
                unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0);
            }
        }
        result.map_err(|e| e.to_string())
    }
}

fn number(args: &Value, name: &str, default: u64) -> Result<u64> {
    match args.get(name) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("expected a positive integer for {name}")),
    }
}

fn read_range(file: fs::File, start: u64, end: u64) -> Result<Value> {
    let mut reader = io::BufReader::new(file);
    for _ in 1..start {
        if reader.skip_until(b'\n').map_err(|e| e.to_string())? == 0 {
            break;
        }
    }
    let mut bytes = Vec::new();
    let mut last = start - 1;
    let mut clipped_line = false;
    while last < end && last - (start - 1) < 400 && bytes.len() < OUTPUT_BYTES {
        let before = bytes.len();
        let room = OUTPUT_BYTES - before;
        let count = (&mut reader)
            .take(room as u64)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        if count == room
            && !bytes.ends_with(b"\n")
            && !reader.fill_buf().map_err(|e| e.to_string())?.is_empty()
        {
            if before != 0 {
                // Return this whole line on the next page.
                bytes.truncate(before);
                let content = String::from_utf8(bytes).map_err(|_| "expected UTF-8 text")?;
                return Ok(
                    json!({"content":content, "start_line":start, "end_line":last,
                    "truncated":true, "next_line":last+1}),
                );
            }
            clipped_line = true;
            reader.skip_until(b'\n').map_err(|e| e.to_string())?;
        }
        last += 1;
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !clipped_line || error.error_len().is_some() {
            return Err("expected UTF-8 text".into());
        }
        bytes.truncate(error.valid_up_to());
    }
    let more = last < end && !reader.fill_buf().map_err(|e| e.to_string())?.is_empty();
    let next = more.then(|| last + 1);
    let content = String::from_utf8(bytes).map_err(|_| "expected UTF-8 text")?;
    Ok(
        json!({"content":content, "start_line":start, "end_line":last,
        "truncated":clipped_line || more, "next_line":next}),
    )
}

fn glob_matches(pattern: &str, rel: &Path) -> bool {
    use std::ffi::{CString, c_char, c_int};
    unsafe extern "C" {
        fn fnmatch(pattern: *const c_char, string: *const c_char, flags: c_int) -> c_int;
    }
    let path = if pattern.contains('/') {
        rel.as_os_str()
    } else {
        rel.file_name().unwrap_or_default()
    };
    let Ok(name) = CString::new(path.as_encoded_bytes()) else {
        return false;
    };
    [Some(pattern), pattern.strip_prefix("**/")]
        .into_iter()
        .flatten()
        .any(|p| {
            CString::new(p).is_ok_and(|p| unsafe { fnmatch(p.as_ptr(), name.as_ptr(), 0) == 0 })
        })
}

fn search(root: &Path, path: PathBuf, query: &str, glob: Option<&str>) -> Result<Value> {
    if query.is_empty() {
        return Err("query must not be empty".into());
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "workspace path denied")?;
    if relative
        .iter()
        .any(|name| name == ".git" || name == "node_modules" || name == "target")
    {
        return Ok(json!({"matches":[]}));
    }
    let private = private_directories();
    let private_ids: HashSet<_> = private.iter().filter_map(|p| path_identity(p)).collect();
    let mut todo = vec![path];
    let mut matches = Vec::new();
    let mut entries = 0;
    let mut bytes_left = 64 * 1024 * 1024u64;
    while let Some(path) = todo.pop() {
        if matches.len() == 80 || bytes_left == 0 {
            break;
        }
        if protected_with(&path, &private) {
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if private_ids.contains(&identity(&meta)) {
            continue;
        }
        if meta.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n == ".git" || n == "node_modules" || n == "target")
            {
                continue;
            }
            let Ok(children) = fs::read_dir(path) else {
                continue;
            };
            for child in children.flatten().take(20_000 - entries) {
                entries += 1;
                todo.push(child.path());
            }
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| "workspace path denied")?;
        if !meta.is_file() || glob.is_some_and(|p| !glob_matches(p, relative)) {
            continue;
        }
        let Ok(file) = anchored::read(&path) else {
            continue;
        };
        let mut buf = Vec::new();
        file.take(bytes_left.min(2 * 1024 * 1024))
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        bytes_left -= buf.len() as u64;
        let Ok(text) = std::str::from_utf8(&buf) else {
            continue;
        };
        for (n, line) in text.lines().enumerate().filter(|(_, l)| l.contains(query)) {
            matches.push(json!({"path":relative,"line":n+1,"text":clip(line,400)}));
            if matches.len() == 80 {
                break;
            }
        }
    }
    Ok(json!({"matches":matches}))
}

const DIFF_BYTES: usize = 64 * 1024;
const APPROVAL_BYTES: usize = 8 * 1024;
const TRUNCATED: &str = "\n... (truncated)";

fn capped(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(limit - TRUNCATED.len());
    format!("{}{TRUNCATED}", &text[..end])
}

fn unified(path: &str, old: &str, new: &str, exists: bool) -> String {
    let before: Vec<_> = old.split_inclusive('\n').collect();
    let after: Vec<_> = new.split_inclusive('\n').collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let first = prefix.saturating_sub(3);
    let context = suffix.min(3);
    let b = before.len() - suffix;
    let a = after.len() - suffix;
    let mut diff = format!(
        "--- {}\n+++ b/{path}\n",
        if exists {
            format!("a/{path}")
        } else {
            "/dev/null".into()
        }
    );
    if old == new {
        return diff;
    }
    let count_old = b + context - first;
    let count_new = a + context - first;
    diff.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        first + usize::from(count_old > 0),
        count_old,
        first + usize::from(count_new > 0),
        count_new
    ));
    for (prefix, lines) in [
        (' ', &before[first..prefix]),
        ('-', &before[prefix..b]),
        ('+', &after[prefix..a]),
        (' ', &after[a..a + context]),
    ] {
        for line in lines {
            diff.push(prefix);
            let end = line.floor_char_boundary(line.len().min(DIFF_BYTES));
            diff.push_str(&line[..end]);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
            if diff.len() > DIFF_BYTES {
                return capped(&diff, DIFF_BYTES);
            }
        }
    }
    diff
}

#[derive(PartialEq)]
struct EditBase {
    relative: String,
    digest: Option<[u8; 32]>,
}

struct FileEdit {
    content: String,
    permissions: Option<fs::Permissions>,
    base: EditBase,
    diff: String,
}

fn prepare_edit(root: &Path, path: &Path, call: &NativeApiToolCall) -> Result<FileEdit> {
    let args = &call.arguments;
    let exists = path.try_exists().map_err(|e| e.to_string())?;
    let mut old = String::new();
    let mut perms = None;
    if exists {
        let f = anchored::read(path)?;
        perms = Some(f.metadata().map_err(|e| e.to_string())?.permissions());
        f.take(8 * 1024 * 1024 + 1)
            .read_to_string(&mut old)
            .map_err(|e| e.to_string())?;
        if old.len() > 8 * 1024 * 1024 {
            return Err("file too large to edit".into());
        }
    }
    let new = if call.name == "write_file" {
        required(args, "content")?.to_owned()
    } else {
        let target = required(args, "target")?;
        if target.is_empty() || old.match_indices(target).take(2).count() != 1 {
            return Err("target must match exactly once".into());
        }
        old.replacen(target, required(args, "replacement")?, 1)
    };
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "workspace path denied")?
        .to_string_lossy()
        .into_owned();
    let diff = unified(&relative, &old, &new, exists);
    Ok(FileEdit {
        content: new,
        permissions: perms,
        base: EditBase {
            relative,
            digest: exists.then(|| <sha2::Sha256 as sha2::Digest>::digest(old.as_bytes()).into()),
        },
        diff,
    })
}

type Change = (String, String);
fn file_tool(
    root: &Path,
    call: &NativeApiToolCall,
    expected: Option<&EditBase>,
) -> Result<(Value, Option<Change>)> {
    let args = &call.arguments;
    let name = call.name.as_str();
    let file = matches!(name, "write_file" | "edit_file" | "read_file");
    let given = if file || args.get("path").is_some() {
        required(args, "path")?
    } else {
        "."
    };
    let path = scoped(
        root,
        given,
        name == "write_file",
        matches!(name, "edit_file" | "write_file"),
    )?;
    let mut change = None;
    let value = match name {
        "read_file" => {
            let start = number(args, "start_line", 1)?;
            let end = number(args, "end_line", u64::MAX)?;
            if end < start {
                return Err("end_line precedes start_line".into());
            }
            read_range(anchored::read(&path)?, start, end)?
        }
        "list_dir" => {
            let mut entries: Vec<_> = fs::read_dir(path)
                .map_err(|e| e.to_string())?
                .flatten()
                .take(201)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            let truncated = entries.len() > 200;
            entries.truncate(200);
            entries.sort();
            json!({"path":given,"entries":entries,"truncated":truncated})
        }
        "search_files" => search(
            root,
            path,
            required(args, "query")?,
            args.get("glob")
                .map(|_| required(args, "glob"))
                .transpose()?,
        )?,
        "write_file" | "edit_file" => {
            let edit = prepare_edit(root, &path, call)?;
            if expected.is_some_and(|base| *base != edit.base) {
                return Err("file changed since approval preview".into());
            }
            anchored::replace(root, &path, &edit.content, edit.permissions)?;
            let result = json!({"path":edit.base.relative,"bytes":edit.content.len()});
            change = Some((edit.base.relative, edit.diff));
            result
        }
        _ => return Err("unknown tool".into()),
    };
    Ok((value, change))
}

pub(crate) struct CommandTemp(pub(crate) PathBuf);

#[cfg(target_os = "macos")]
const SANDBOX_MARKER: &str = ".nocap-sb-marker";
#[cfg(target_os = "macos")]
const SANDBOX_CONTROL: &str = ".nocap-sb-control";

impl CommandTemp {
    pub(crate) fn new(root: &Path) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let mut base = std::env::temp_dir().canonicalize()?;
        if cfg!(not(target_os = "macos")) && base.starts_with(root) {
            base = Path::new("/dev/shm").canonicalize()?;
        }
        let path = base.join(format!("nocap-cmd-{}", uid()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let temp = Self(path);
        #[cfg(target_os = "macos")]
        for name in [SANDBOX_MARKER, SANDBOX_CONTROL] {
            fs::File::create_new(temp.0.join(name))?;
        }
        fs::create_dir(temp.0.join("home"))?;
        fs::create_dir(temp.0.join("tmp"))?;
        Ok(temp)
    }
}

impl Drop for CommandTemp {
    fn drop(&mut self) {
        // Overlay workdirs can have mode 0000. Restore traversal from the top
        // down after the workers exit, without changing symlink targets.
        use std::ffi::{CString, c_char};
        #[cfg(target_os = "macos")]
        type Mode = u16;
        #[cfg(not(target_os = "macos"))]
        type Mode = u32;
        unsafe extern "C" {
            fn fchmodat(dir: i32, path: *const c_char, mode: Mode, flags: i32) -> i32;
        }
        #[cfg(target_os = "macos")]
        let (at_fdcwd, nofollow) = (-2, 0x20);
        #[cfg(not(target_os = "macos"))]
        let (at_fdcwd, nofollow) = (-100, 0x100);
        let mut dirs = vec![self.0.clone()];
        while let Some(dir) = dirs.pop() {
            if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let Ok(name) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
                continue;
            };
            if unsafe { fchmodat(at_fdcwd, name.as_ptr(), 0o700, nofollow) } != 0 {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                dirs.extend(
                    entries
                        .flatten()
                        .filter_map(|e| e.file_type().ok()?.is_dir().then(|| e.path())),
                );
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Apply filesystem restrictions to every program started by the shell.
#[cfg(target_os = "macos")]
pub(crate) fn shell(root: &Path, temp: &Path) -> Result<Command> {
    const BASE: &str = r#"(version 1)
(deny default)
(import "bsd.sb")
(allow process-fork process-exec file-read-metadata)
(allow file-read* file-map-executable
    (subpath (param "WORK")) (subpath (param "TMP"))
    (subpath "/bin") (subpath "/usr/bin") (subpath "/usr/sbin")
    (subpath "/opt/homebrew") (subpath "/Library/Developer")
    (subpath "/Applications/Xcode.app")
    (literal "/Library/Preferences/com.apple.dt.Xcode.plist"))
(allow file-write* (subpath (param "WORK")) (subpath (param "TMP")) (literal "/dev/null"))
"#;
    const DENIES: &str = r#"
(deny file-write* (require-not (require-any (subpath (param "WORK")) (subpath (param "TMP")) (literal "/dev/null"))))
(deny file-link)
(deny syscall-unix (syscall-number SYS_setpgid) (syscall-number SYS_setsid))
(deny file-read* file-write* (regex #"/[.]([Nn][Oo][Cc][Aa][Pp]|[Tt][Oo][Kk][Ee][Nn]-[Rr][Aa][Dd][Aa][Rr])(/|$)"))
(deny file-read* file-write* (regex #"/([Nn][Oo][Cc][Aa][Pp]|[Tt][Oo][Kk][Ee][Nn]-[Rr][Aa][Dd][Aa][Rr])/(.*/)?([Ss][Tt][Oo][Rr][Ee][.][Jj][Ss][Oo][Nn].*|[Pp][Rr][Oo][Xx][Yy]_[Tt][Oo][Kk][Ee][Nn]|[Rr][Ee][Mm][Oo][Tt][Ee]_[Dd][Ee][Vv][Ii][Cc][Ee][Ss][.][Jj][Ss][Oo][Nn]|[Hh][Ii][Ss][Tt][Oo][Rr][Yy][.][Jj][Ss][Oo][Nn])(/|$)"))
(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex #"/[.]?([Nn][Oo][Cc][Aa][Pp]|[Tt][Oo][Kk][Ee][Nn]-[Rr][Aa][Dd][Aa][Rr])$")))
(deny file-write* (regex #"/[.][Gg][Ii][Tt](/|$)"))
(deny file-write-create file-write-unlink (regex #"/[.][Nn][Oo][Cc][Aa][Pp]-[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss](/[^/]+)?$"))
(deny file-read-data file-write* (literal (param "MARKER")))
(deny file-write-unlink (path-ancestors (param "MARKER")))
(deny file-write* (literal (param "CONTROL")))
"#;
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    let mut param = |key: &str, path: &Path| -> Result<()> {
        cmd.arg("-D").arg(format!(
            "{key}={}",
            path.to_str().ok_or("workspace path denied")?
        ));
        Ok(())
    };
    param("WORK", root)?;
    param("TMP", temp)?;
    param("MARKER", &temp.join(SANDBOX_MARKER))?;
    param("CONTROL", &temp.join(SANDBOX_CONTROL))?;
    let home = dirs::home_dir().ok_or("workspace shell unavailable: missing home")?;
    let mut profile = BASE.to_owned();
    let mut tool_denies = String::new();
    let mut tools = vec![PathBuf::from("/usr/local")];
    tools.extend(
        [
            ".cargo",
            ".rustup",
            ".bun",
            ".nvm",
            ".pyenv",
            ".local/bin",
            ".local/share/mise",
            ".local/share/fnm",
            ".local/share/uv",
            ".local/share/pnpm",
        ]
        .map(|dir| home.join(dir)),
    );
    for (i, path) in tools.iter().enumerate() {
        // Never turn an external symlink into a broader toolchain grant.
        if path.is_dir() && path.canonicalize().as_ref().ok() == Some(path) {
            let key = format!("TOOLS{i}");
            param(&key, path)?;
            tool_denies.push_str(&format!("(deny file-write* (subpath (param \"{key}\")))\n"));
            profile.push_str(&format!(
                "(allow file-read* file-map-executable (subpath (param \"{key}\")))\n"
            ));
        }
    }
    profile.push_str(&tool_denies);
    profile.push_str(DENIES);
    let private = private_directories();
    const MAX_SECRET_WALK_ENTRIES: usize = 65_536;
    const MAX_SECRET_PARENT_DIRS: usize = 32;
    let mut secret_files = Vec::new();
    let mut seen_parents = std::collections::HashSet::new();
    let mut visited = 0usize;
    let mut walk_overflow = false;
    let mut walk = vec![root.to_owned()];
    'scan: while let Some(dir) = walk.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_SECRET_WALK_ENTRIES {
                walk_overflow = true;
                break 'scan;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            if name.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                continue;
            }
            let path = entry.path();
            if secret_name(name.as_encoded_bytes()) && protected_with(&path, &private) {
                let parent = path.parent().unwrap_or(root).to_path_buf();
                if seen_parents.insert(parent) {
                    if secret_files.len() >= MAX_SECRET_PARENT_DIRS {
                        walk_overflow = true;
                        break 'scan;
                    }
                    secret_files.push(path);
                }
            } else if ft.is_dir() {
                walk.push(path);
            }
        }
    }
    if walk_overflow {
        // Fail closed on very large trees without exceeding Seatbelt argv limits.
        profile.push_str(
            "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex #\"/([Nn][Oo][Cc][Aa][Pp]|[Tt][Oo][Kk][Ee][Nn]-[Rr][Aa][Dd][Aa][Rr])(/|$)\")))\n",
        );
    } else {
        for (i, path) in secret_files.iter().enumerate() {
            let key = format!("SECRET{i}");
            param(&key, path)?;
            profile.push_str(&format!(
                "(deny file-write-unlink (path-ancestors (param \"{key}\")))\n"
            ));
        }
    }
    for (i, path) in private.iter().enumerate() {
        let key = format!("PRIVATE{i}");
        param(&key, path)?;
        profile.push_str(&format!(
            "(deny file-read* file-write* (subpath (param \"{key}\")))\n"
        ));
        profile.push_str(&format!(
            "(deny file-write-unlink (path-ancestors (param \"{key}\")))\n"
        ));
    }
    cmd.arg("-p").arg(profile);
    Ok(cmd)
}

#[cfg(not(target_os = "macos"))]
fn shell(root: &Path, temp: &Path) -> Result<Command> {
    linux_sandbox::command(root, temp, false)
}

// Mounts can protect existing names, but cannot reserve a name in a future
// directory. Keep shell writes in an overlay until its process namespace exits.
// Only the separate, fixed rsync invocation ever receives the writable checkout.
#[cfg(any(test, not(target_os = "macos")))]
#[cfg_attr(all(test, target_os = "macos"), allow(dead_code))] // Also test the Linux mount plan on macOS.
pub(crate) mod linux_sandbox {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    fn validate_link(root: &Path, upper: &Path, rel: &Path) -> Result<()> {
        use std::path::Component;
        let denied = "workspace symlink target denied";
        let mut resolved = rel.parent().ok_or(denied)?.to_owned();
        let mut pending = fs::read_link(upper.join(rel)).map_err(|e| e.to_string())?;
        let mut links = 1;
        loop {
            let mut parts = pending.components();
            let mut follow = None;
            while let Some(part) = parts.next() {
                match part {
                    Component::CurDir => continue,
                    Component::ParentDir if resolved.pop() => continue,
                    Component::Normal(name) => resolved.push(name),
                    _ => return Err(denied.into()),
                }
                // Resolve each hop in the merged tree. A relative link may
                // cross a pre-existing link in either layer.
                for base in [upper, root] {
                    let path = base.join(&resolved);
                    match path.symlink_metadata() {
                        Ok(meta) => {
                            if meta.is_symlink() {
                                let target = fs::read_link(path).map_err(|e| e.to_string())?;
                                links += 1;
                                if links > 40 || target.is_absolute() {
                                    return Err(denied.into());
                                }
                                resolved.pop();
                                follow = Some(target.join(parts.as_path()));
                            }
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e.to_string()),
                    }
                }
                if follow.is_some() {
                    break;
                }
            }
            match follow {
                Some(path) => pending = path,
                None => return Ok(()),
            }
        }
    }

    pub(crate) fn changed_paths(root: &Path, upper: &Path) -> Result<Vec<u8>> {
        let private = private_directories();
        let mut changed = Vec::new();
        if fs::read_dir(upper)
            .map_err(|e| e.to_string())?
            .next()
            .is_none()
        {
            return Ok(changed);
        }
        // Renaming or replacing a parent must not relocate protected lower
        // data into an ordinary name in the merged view used for publication.
        let mut protected_parents = HashSet::new();
        for (path, _) in masks(root)? {
            protected_parents.extend(
                path.ancestors()
                    .skip(1)
                    .take_while(|p| *p != root)
                    .map(Path::to_owned),
            );
        }
        let mut dirs = vec![(upper.to_owned(), false)];
        while let Some((dir, opaque_parent)) = dirs.pop() {
            for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                let rel = path
                    .strip_prefix(upper)
                    .map_err(|_| "workspace path denied")?;
                let destination = root.join(rel);
                let kind = entry.file_type().map_err(|e| e.to_string())?;
                let directory = kind.is_dir();
                if kind.is_symlink() {
                    validate_link(root, upper, rel)?;
                }
                if git_write_denied(&destination)
                    || protected_with(&destination, &private)
                    || (!directory && protected_parents.contains(&destination))
                {
                    return Err("workspace path denied".into());
                }
                changed.extend_from_slice(rel.as_os_str().as_bytes());
                changed.push(0);
                if directory {
                    #[cfg(target_os = "linux")]
                    if overlay_attr(&path, c"user.overlay.redirect")? {
                        return Err("workspace directory relocation denied".into());
                    }
                    #[cfg(target_os = "linux")]
                    let opaque = opaque_parent || overlay_attr(&path, c"user.overlay.opaque")?;
                    #[cfg(not(target_os = "linux"))]
                    let opaque = opaque_parent;
                    if opaque && destination.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                        if protected_parents.contains(&destination) {
                            return Err("workspace directory relocation denied".into());
                        }
                        // An opaque directory can hide old children without individual
                        // whiteouts. Include only those children in the rsync file list.
                        for old in fs::read_dir(&destination).map_err(|e| e.to_string())? {
                            let name = old.map_err(|e| e.to_string())?.file_name();
                            if path
                                .join(&name)
                                .symlink_metadata()
                                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                            {
                                changed.extend_from_slice(rel.join(name).as_os_str().as_bytes());
                                changed.push(0);
                            }
                        }
                    }
                    dirs.push((path, opaque));
                }
            }
        }
        Ok(changed)
    }

    #[cfg(target_os = "linux")]
    fn overlay_attr(path: &Path, name: &std::ffi::CStr) -> Result<bool> {
        use std::ffi::{CString, c_char, c_void};
        unsafe extern "C" {
            fn lgetxattr(
                path: *const c_char,
                name: *const c_char,
                value: *mut c_void,
                size: usize,
            ) -> isize;
        }
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| "invalid path")?;
        if unsafe { lgetxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) } >= 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(61 | 95) => Ok(false), // Linux ENODATA / EOPNOTSUPP
            _ => Err(error.to_string()),
        }
    }

    pub(crate) enum Mask {
        EmptyDir,
        EmptyFile,
        ReadOnly,
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn mount_points(info: &[u8]) -> Result<HashSet<PathBuf>> {
        let mut points = HashSet::new();
        for line in info.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let mut field = line
                .split(|&b| b == b' ')
                .nth(4)
                .ok_or("invalid mountinfo")?;
            let mut path = Vec::new();
            while let Some((&byte, rest)) = field.split_first() {
                if byte == b'\\' {
                    let escaped = rest.get(..3).ok_or("invalid mountinfo escape")?;
                    path.push(match escaped {
                        b"040" => b' ',
                        b"011" => b'\t',
                        b"012" => b'\n',
                        b"134" => b'\\',
                        _ => return Err("invalid mountinfo escape".into()),
                    });
                    field = &rest[3..];
                } else {
                    path.push(byte);
                    field = rest;
                }
            }
            points.insert(PathBuf::from(std::ffi::OsString::from_vec(path)));
        }
        Ok(points)
    }

    fn masks(root: &Path) -> Result<Vec<(PathBuf, Mask)>> {
        #[cfg(target_os = "linux")]
        let mounts = mount_points(&fs::read("/proc/self/mountinfo").map_err(|e| e.to_string())?)?;
        #[cfg(not(target_os = "linux"))]
        let mounts = HashSet::new();
        masks_with_mounts(root, &mounts)
    }

    pub(crate) fn masks_with_mounts(
        root: &Path,
        mounts: &HashSet<PathBuf>,
    ) -> Result<Vec<(PathBuf, Mask)>> {
        let private = private_directories();
        let mut masks = Vec::new();
        let mut add = |path, mask| -> Result<usize> {
            if masks.len() >= 512 {
                return Err(
                    "workspace shell unavailable: more than 512 sandbox masks required".into(),
                );
            }
            masks.push((path, mask));
            Ok(masks.len() - 1)
        };
        let dev = fs::metadata(root).map_err(|e| e.to_string())?.dev();
        let mut dirs = vec![(root.to_owned(), dev, None)];
        // Track workspace-wide inode link counts so in-tree hardlinks (e.g. Cargo
        // build artifacts or git object peers) need zero masks while any inode with
        // remaining links outside the workspace is masked everywhere it appears.
        let mut link_groups: HashMap<(u64, u64), (u64, Vec<usize>, Vec<PathBuf>)> = HashMap::new();
        while let Some((dir, parent_dev, in_git)) = dirs.pop() {
            let entries = fs::read_dir(&dir)
                .and_then(|it| it.collect::<io::Result<Vec<_>>>())
                .map_err(|e| e.to_string())?;
            if dir != root
                && entries.iter().any(|e| {
                    secret_name(e.file_name().as_encoded_bytes())
                        && protected_with(&e.path(), &private)
                })
            {
                add(dir, Mask::EmptyDir)?;
                continue;
            }
            for entry in entries {
                let path = entry.path();
                let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
                let name = entry.file_name();
                let git = name.as_bytes().eq_ignore_ascii_case(b".git");
                if meta.dev() != parent_dev
                    || mounts.contains(&path)
                    || name.as_bytes().eq_ignore_ascii_case(b".nocap-worktrees")
                    || protected_with(&path, &private)
                {
                    if meta.is_symlink() {
                        return Err("workspace shell unavailable: protected symlink".into());
                    }
                    add(
                        path,
                        if meta.is_dir() {
                            Mask::EmptyDir
                        } else {
                            Mask::EmptyFile
                        },
                    )?;
                } else {
                    let mut git_mask = in_git;
                    if git && meta.is_symlink() {
                        return Err("workspace shell unavailable: git metadata symlink".into());
                    }
                    if git && in_git.is_none() {
                        git_mask = Some(add(path.clone(), Mask::ReadOnly)?);
                    }
                    if meta.is_file() && meta.nlink() > 1 {
                        let entry_group = link_groups
                            .entry(identity(&meta))
                            .or_insert_with(|| (meta.nlink(), Vec::new(), Vec::new()));
                        entry_group.0 = entry_group.0.saturating_sub(1);
                        if let Some(index) = git_mask {
                            if !entry_group.1.contains(&index) {
                                entry_group.1.push(index);
                            }
                        } else {
                            entry_group.2.push(path.clone());
                        }
                    }
                    if meta.is_dir() {
                        dirs.push((path, meta.dev(), git_mask));
                    }
                }
            }
        }
        let mut git_to_hide = HashSet::new();
        for (remaining, git_indices, regular_paths) in link_groups.into_values() {
            if remaining == 0 {
                continue;
            }
            git_to_hide.extend(git_indices);
            for path in regular_paths {
                add(path, Mask::EmptyFile)?;
            }
        }
        drop(add);
        let mut hidden = HashSet::new();
        for index in git_to_hide {
            let (path, mask) = &mut masks[index];
            *mask = if path.symlink_metadata().map_err(|e| e.to_string())?.is_dir() {
                Mask::EmptyDir
            } else {
                Mask::EmptyFile
            };
            hidden.insert(path.clone());
        }
        masks.retain(|(path, _)| !path.ancestors().skip(1).any(|p| hidden.contains(p)));
        Ok(masks)
    }

    pub(crate) fn command(root: &Path, temp: &Path, publishing: bool) -> Result<Command> {
        if workspace(root.to_str())? != root {
            return Err("workspace_required".into());
        }
        if temp.starts_with(root) {
            return Err(
                "workspace shell unavailable: overlay storage must be outside the workspace".into(),
            );
        }
        let upper = temp.join("upper");
        let staging = temp.join(if publishing {
            "publish-work"
        } else {
            "shell-work"
        });
        if !publishing {
            fs::create_dir(&upper).map_err(|e| e.to_string())?;
        }
        fs::create_dir(&staging).map_err(|e| e.to_string())?;
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.args([
            "--die-with-parent",
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--new-session",
            "--cap-drop",
            "ALL",
        ]);
        for dir in ["/usr", "/bin", "/lib", "/lib64"] {
            if Path::new(dir).exists() {
                cmd.args(["--ro-bind", dir, dir]);
            }
        }
        cmd.args(["--dev", "/dev", "--proc", "/proc", "--overlay-src"])
            .arg(root)
            .arg("--overlay")
            .arg(&upper)
            .arg(staging)
            .arg("/work");
        for name in ["home", "tmp"] {
            cmd.arg("--bind")
                .arg(temp.join(name))
                .arg(Path::new("/tmp").join(name));
        }
        if publishing {
            cmd.arg("--bind")
                .arg(root)
                .arg("/dest")
                .arg("--ro-bind")
                .arg(temp.join("changes"))
                .arg("/changes");
        }
        let mut exclusions = Vec::new();
        for (path, mask) in masks(root)? {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| "workspace path denied")?;
            // Only trusted code sees /dest. Do not resolve mount targets
            // through the command's untrusted overlay during publication.
            let dest = Path::new(if publishing { "/dest" } else { "/work" }).join(rel);
            match mask {
                Mask::EmptyDir => {
                    cmd.arg("--tmpfs").arg(&dest).arg("--remount-ro").arg(dest);
                }
                Mask::EmptyFile => {
                    cmd.arg("--ro-bind").arg("/dev/null").arg(dest);
                }
                Mask::ReadOnly => {
                    cmd.arg("--ro-bind").arg(&path).arg(dest);
                }
            }
            if publishing {
                // An anchored rsync pattern. Force wildcard parsing with a
                // character class for each pattern metacharacter in the path.
                let mut pattern = vec![b'/'];
                for &byte in rel.as_os_str().as_bytes() {
                    match byte {
                        b'?' => pattern.extend_from_slice(b"[?]"),
                        b'*' => pattern.extend_from_slice(b"[*]"),
                        b'[' => pattern.extend_from_slice(b"[[]"),
                        b'\\' => pattern.extend_from_slice(b"[\\\\]"),
                        _ => pattern.push(byte),
                    }
                }
                exclusions.push(std::ffi::OsString::from_vec(pattern));
            }
        }
        cmd.args(["--chdir", if publishing { "/" } else { "/work" }, "--"]);
        if publishing {
            cmd.args([
                "/usr/bin/rsync",
                "--dirs",
                "--links",
                "--safe-links",
                "--one-file-system",
                "--perms",
                "--times",
                "--checksum",
                "--force",
                "--delete-missing-args",
                "--from0",
                "--files-from=/changes",
                "--exclude=.[Gg][Ii][Tt]",
            ]);
            for excluded in exclusions {
                cmd.arg("--exclude").arg(excluded);
            }
            cmd.args(["--", "/work/", "/dest/"]);
        }
        Ok(cmd)
    }

    pub(super) async fn publish(root: PathBuf, temp: CommandTemp) -> Result<()> {
        // The publisher owns the overlay through rsync's exit, even if its
        // caller goes away. No cancellation point divides the commit.
        tokio::task::spawn_blocking(move || -> Result<()> {
            let temp = &temp.0;
            let changes = changed_paths(&root, &temp.join("upper"))?;
            if changes.is_empty() {
                return Ok(());
            }
            if !Path::new("/usr/bin/rsync").is_file() {
                return Err("workspace update unavailable: /usr/bin/rsync is required".into());
            }
            fs::write(temp.join("changes"), changes).map_err(|e| e.to_string())?;
            let status = command(&root, temp, true)?
                .into_std()
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("workspace update failed ({status})"));
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

pub(crate) struct ProcessGroup {
    pid: i32,
    parent_reaped: bool,
    #[cfg(target_os = "macos")]
    tag: darwin_processes::SandboxTag,
}

impl ProcessGroup {
    pub(crate) fn new(pid: i32, #[cfg(target_os = "macos")] temp: &Path) -> Self {
        Self {
            pid,
            parent_reaped: false,
            #[cfg(target_os = "macos")]
            tag: darwin_processes::SandboxTag::new(temp),
        }
    }
}

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

#[cfg(target_os = "macos")]
mod darwin_processes {
    use super::*;
    use std::ffi::{CString, c_char, c_void};

    // sys/proc_info.h, PROC_PIDT_SHORTBSDINFO.
    #[repr(C)]
    #[derive(Default)]
    struct ShortBsdInfo {
        pid: u32,
        ppid: u32,
        pgid: u32,
        status: u32,
        comm: [u8; 16],
        flags: u32,
        uid: u32,
        gid: u32,
        ruid: u32,
        rgid: u32,
        svuid: u32,
        svgid: u32,
        reserved: u32,
    }

    unsafe extern "C" {
        fn proc_listallpids(buffer: *mut c_void, buffersize: i32) -> i32;
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
        fn sandbox_check(pid: i32, operation: *const c_char, filter_type: i32, ...) -> i32;
        static SANDBOX_CHECK_NO_REPORT: i32;
        fn getuid() -> u32;
    }

    pub(super) struct SandboxTag {
        marker: CString,
        control: CString,
    }

    impl SandboxTag {
        pub(super) fn new(temp: &Path) -> Self {
            let path = |name| {
                CString::new(temp.join(name).as_os_str().as_encoded_bytes())
                    .expect("existing command temp path")
            };
            Self {
                marker: path(SANDBOX_MARKER),
                control: path(SANDBOX_CONTROL),
            }
        }

        fn matches(&self, pid: i32, uid: u32) -> bool {
            if pid <= 1 || pid as u32 == std::process::id() {
                return false;
            }
            let mut info = ShortBsdInfo::default();
            let size = size_of::<ShortBsdInfo>() as i32;
            unsafe {
                // A positive read on the adjacent control and a denial on this
                // command's reserved marker distinguish independent profiles.
                let path_filter = 1 | SANDBOX_CHECK_NO_REPORT;
                proc_pidinfo(pid, 13, 0, (&raw mut info).cast(), size) == size
                    && info.uid == uid
                    && info.pid == pid as u32
                    && sandbox_check(pid, std::ptr::null(), 0) == 1
                    && sandbox_check(
                        pid,
                        c"file-read-data".as_ptr(),
                        path_filter,
                        self.control.as_ptr(),
                    ) == 0
                    && sandbox_check(
                        pid,
                        c"file-read-data".as_ptr(),
                        path_filter,
                        self.marker.as_ptr(),
                    ) == 1
            }
        }

        pub(super) fn terminate_workers(&self) {
            let uid = unsafe { getuid() };
            let mut pids = vec![0i32; 1024];
            let mut stopped = HashSet::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let count = loop {
                    let bytes = size_of_val(pids.as_slice()) as i32;
                    let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
                    if count < pids.len() as i32 {
                        break count.max(0) as usize;
                    }
                    pids.resize(pids.len() * 2, 0);
                };
                let mut found_new = false;
                for &pid in &pids[..count] {
                    if !stopped.contains(&pid) && self.matches(pid, uid) {
                        found_new = true;
                        unsafe {
                            kill(pid, 17); // SIGSTOP: freeze before it can fork further
                        }
                        stopped.insert(pid);
                    }
                }
                if !found_new || Instant::now() >= deadline {
                    break;
                }
            }
            for pid in stopped {
                unsafe {
                    kill(pid, 9);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn kill_descendants(root: i32) {
    unsafe extern "C" {
        fn proc_listchildpids(ppid: i32, buffer: *mut std::ffi::c_void, buffersize: i32) -> i32;
    }
    // Stop each parent before enumeration so it cannot fork more children
    // or exit and reparent its children between discovery and termination.
    let mut parents = vec![root];
    let mut descendants = Vec::new();
    while let Some(parent) = parents.pop() {
        unsafe { kill(parent, 17) }; // SIGSTOP on Darwin
        let mut children = vec![0i32; 32];
        loop {
            let bytes = (children.len() * size_of::<i32>()) as i32;
            let count = unsafe { proc_listchildpids(parent, children.as_mut_ptr().cast(), bytes) };
            if count < children.len() as i32 {
                children.truncate(count.max(0) as usize);
                break;
            }
            children.resize(children.len() * 2, 0);
        }
        for child in children.into_iter().filter(|pid| *pid > 0) {
            parents.push(child);
            descendants.push(child);
        }
    }
    for pid in descendants.into_iter().rev() {
        unsafe { kill(pid, 9) };
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if !self.parent_reaped {
            #[cfg(target_os = "macos")]
            kill_descendants(self.pid);
        }
        unsafe { kill(-self.pid, 9) };
        #[cfg(target_os = "macos")]
        self.tag.terminate_workers();
    }
}

/// Keep incomplete UTF-8 independently for each pipe, including at EOF.
#[derive(Default)]
pub(crate) struct Utf8Stream(Vec<u8>);

impl Utf8Stream {
    pub(crate) fn decode(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let mut text = String::new();
        let mut rest = self.0.as_slice();
        while let Err(e) = std::str::from_utf8(rest) {
            let (valid, tail) = rest.split_at(e.valid_up_to());
            text.push_str(std::str::from_utf8(valid).unwrap());
            if let Some(n) = e.error_len() {
                text.push(char::REPLACEMENT_CHARACTER);
                rest = &tail[n..];
            } else {
                if bytes.is_empty() {
                    text.push(char::REPLACEMENT_CHARACTER);
                    self.0.clear();
                } else {
                    self.0 = tail.to_vec();
                }
                return text;
            }
        }
        text.push_str(std::str::from_utf8(rest).unwrap());
        self.0.clear();
        text
    }
}

struct CommandItem<'a> {
    turn: &'a Turn,
    item: ChatItem,
}

impl Drop for CommandItem<'_> {
    fn drop(&mut self) {
        if self.item.status.as_deref() == Some("in_progress") {
            self.item.status = Some("failed".into());
        }
        self.turn.emit(Payload::ItemUpserted {
            item: self.item.clone(),
        });
    }
}

impl Turn {
    async fn command(
        &self,
        call: &NativeApiToolCall,
        stopped: &mut watch::Receiver<bool>,
    ) -> Result<Value> {
        let line = required(&call.arguments, "command")?;
        let secs = number(&call.arguments, "timeout_secs", 30)?.min(120);
        let mut i = item(uid(), Some(&self.id), ChatItemKind::Command, Value::Null);
        i.role = ChatRole::Tool;
        i.tool_name = Some(call.name.clone());
        i.command = Some(line.into());
        i.cwd = Some(self.root.display().to_string());
        i.status = Some("in_progress".into());
        self.emit(Payload::ItemUpserted { item: i.clone() });
        let mut record = CommandItem {
            turn: self,
            item: i,
        };
        let i = &mut record.item;
        let status: Result<_> = async {
            let root = self.root.clone();
            let prepare = tokio::task::spawn_blocking(move || -> Result<_> {
                if workspace(root.to_str())? != root {
                    return Err("workspace_required".into());
                }
                let temp = CommandTemp::new(&root).map_err(|e| e.to_string())?;
                let cmd = shell(&root, &temp.0)?;
                Ok((temp, cmd))
            });
            let (temp, mut cmd) = tokio::select! {
                biased;
                _ = stopped.changed() => return Err("interrupted".into()),
                prepared = prepare => prepared.map_err(|e| e.to_string())??,
            };
            let scratch = if cfg!(target_os = "macos") {
                temp.0.as_path()
            } else {
                Path::new("/tmp")
            };
            cmd.args(["/bin/sh", "-c", line])
                .current_dir(&self.root)
                .env_clear()
                .env(
                    "PATH",
                    "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
                )
                .env("HOME", scratch.join("home"))
                .env("TMPDIR", scratch.join("tmp"))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .process_group(0);
            let execute = async {
                let mut child = cmd
                    .spawn()
                    .map_err(|e| format!("workspace shell unavailable: {e}"))?;
                let mut group = ProcessGroup::new(
                    child.id().ok_or("missing child pid")? as i32,
                    #[cfg(target_os = "macos")]
                    &temp.0,
                );
                let mut stdout = child.stdout.take().ok_or("missing stdout")?;
                let mut stderr = child.stderr.take().ok_or("missing stderr")?;
                let (mut out, mut err) = ([0; 4096], [0; 4096]);
                let (mut out_open, mut err_open) = (true, true);
                let (mut out_utf8, mut err_utf8) = (Utf8Stream::default(), Utf8Stream::default());
                while out_open || err_open {
                    let decoded = tokio::select! {
                        n = stdout.read(&mut out), if out_open => {
                            let n = n.map_err(|e| e.to_string())?;
                            out_open = n > 0;
                            out_utf8.decode(&out[..n])
                        }
                        n = stderr.read(&mut err), if err_open => {
                            let n = n.map_err(|e| e.to_string())?;
                            err_open = n > 0;
                            err_utf8.decode(&err[..n])
                        }
                    };
                    let room = OUTPUT_BYTES - i.text.len();
                    if room > 0 && !decoded.is_empty() {
                        let delta =
                            &decoded[..decoded.floor_char_boundary(room.min(decoded.len()))];
                        i.text.push_str(delta);
                        self.emit(Payload::CommandOutputDelta {
                            item_id: i.id.clone(),
                            delta: delta.into(),
                        });
                    }
                }
                let status = child.wait().await.map_err(|e| e.to_string())?;
                group.parent_reaped = true;
                Ok::<_, String>(status)
            };
            let status = tokio::select! {
                biased;
                _ = stopped.changed() => return Err("interrupted".into()),
                result = timeout(Duration::from_secs(secs), execute) =>
                    result.map_err(|_| "command timed out".to_owned())??,
            };
            #[cfg(not(target_os = "macos"))]
            linux_sandbox::publish(self.root.clone(), temp).await?;
            Ok(status)
        }
        .await;
        i.status = Some(
            if status.as_ref().is_ok_and(|s| s.success()) {
                "completed"
            } else {
                "failed"
            }
            .into(),
        );
        let value = match status {
            Ok(s) => json!({"exit_code":s.code(),"output":i.text}),
            Err(e) => json!({"error":e,"output":i.text}),
        };
        Ok(value)
    }
}
