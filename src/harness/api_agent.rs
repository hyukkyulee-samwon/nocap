//! Local tools and conversation state. The host supplies only the provider transport.
use super::*;
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_int},
    fmt::{self, Write as _},
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::fs::MetadataExt,
};

const MAX_TOOL_ROUNDS: usize = 24;
const OUTPUT_BYTES: usize = 32 * 1024;
const DIFF_BYTES: usize = 64 * 1024;
const APPROVAL_BYTES: usize = 8 * 1024;
const TRUNCATED: &str = "\n... (truncated)";
#[cfg(target_os = "macos")]
type Mode = u16;
#[cfg(not(target_os = "macos"))]
type Mode = u32;
type FileIdentity = (u64, u64);

fn err(e: impl std::fmt::Display) -> String { e.to_string() }
fn eq_ci(s: &OsStr, b: &[u8]) -> bool { s.as_encoded_bytes().eq_ignore_ascii_case(b) }
fn identity(meta: &fs::Metadata) -> FileIdentity { (meta.dev(), meta.ino()) }
fn path_identity(path: &Path) -> Option<FileIdentity> { fs::metadata(path).ok().map(|m| identity(&m)) }
fn identities(paths: &[PathBuf]) -> HashSet<FileIdentity> { paths.iter().filter_map(|p| path_identity(p)).collect() }
fn volume_alias(path: &Path) -> bool { within(path, Path::new("/System/Volumes/Data")) || within(path, Path::new("/.vol")) }
fn check_stopped(stopped: &watch::Receiver<bool>) -> Result<()> {
    if *stopped.borrow() { Err("interrupted".into()) } else { Ok(()) }
}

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
#[derive(Debug)]
pub struct NativeApiError {
    pub message: String,
    pub request_refused: bool,
}
impl From<String> for NativeApiError {
    fn from(message: String) -> Self { Self { message, request_refused: false } }
}
impl From<&str> for NativeApiError {
    fn from(message: &str) -> Self { message.to_owned().into() }
}
pub type NativeApiRunner = Arc<
    dyn Fn(
            NativeApiModelRequest,
            mpsc::UnboundedSender<NativeApiStreamChunk>,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<NativeApiModelResponse, NativeApiError>> + Send>>
        + Send
        + Sync,
>;

pub(super) fn enabled(settings: &ProviderSettings) -> bool {
    settings.provider() != Provider::Claude && settings.api_credit_account_id().is_some()
}

const CREDENTIAL_HOME_DIRS: &[&str] = &[
    ".ssh", ".aws", ".codex", ".claude", ".gemini", "Library/Keychains", ".gnupg", ".kube",
    ".docker", ".azure", ".password-store", ".terraform.d", ".cargo/credentials",
    ".cargo/credentials.toml", ".cargo/config", ".cargo/config.toml", ".local/share/uv/credentials",
];

struct PrivateScope {
    dirs: Vec<PathBuf>,
    ids: HashSet<FileIdentity>,
}
impl PrivateScope {
    fn collect() -> Self {
        let dirs = private_directories();
        let ids = identities(&dirs);
        Self { dirs, ids }
    }
    fn protects_path(&self, path: &Path) -> bool { protected_with(path, &self.dirs) }
    fn protects_id(&self, id: FileIdentity) -> bool { self.ids.contains(&id) }
}

/// Validate before any fallback, attachment access, or model request.
pub(super) fn workspace(cwd: Option<&str>) -> Result<PathBuf> {
    let denied = "workspace_required";
    let cwd = Path::new(cwd.filter(|s| !s.trim().is_empty()).ok_or(denied)?);
    let raw_home = dirs::home_dir().ok_or(denied)?;
    let home = raw_home.canonicalize().map_err(|_| denied)?;
    let path = cwd.strip_prefix("~").map_or_else(|_| cwd.to_owned(), |r| home.join(r));
    if volume_alias(&path) { return Err(denied.into()); }
    let root = path.canonicalize().map_err(|_| denied)?;
    if volume_alias(&root) || !root.is_dir() { return Err(denied.into()); }
    let mut forbidden = private_directories();
    let extra = [
        dirs::data_dir(), dirs::config_dir(),
        Some(home.join("Library/Application Support")), Some(home.join(".config")),
        Some(raw_home.join("Library/Application Support")), Some(raw_home.join(".config")),
    ];
    for base in extra.into_iter().flatten() {
        if let Ok(phys) = base.canonicalize() { forbidden.push(phys); }
        forbidden.push(base);
    }
    let mut private_ids = identities(&forbidden);
    let root_id = path_identity(&root).ok_or(denied)?;
    private_ids.insert(path_identity(&home).ok_or(denied)?);
    if within(&home, &root)
        || protected_with(&path, &forbidden)
        || protected_with(&root, &forbidden)
        || in_app_data(&root, &home)
        // Projects may live below home, but an alternate mount of home is a forbidden ancestor.
        || root.ancestors().any(|p| p != home && path_identity(p).is_some_and(|id| private_ids.contains(&id)))
        || forbidden.iter().map(PathBuf::as_path).chain([home.as_path()]).flat_map(Path::ancestors)
            .any(|p| path_identity(p) == Some(root_id))
        || forbidden.iter().any(|dir| within(dir, &path) || within(dir, &root))
    {
        return Err(denied.into());
    }
    Ok(root)
}

pub(super) async fn workspace_async(cwd: Option<String>) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || workspace(cwd.as_deref()))
        .await
        .map_err(|_| "workspace_required")?
}

#[derive(Default)]
pub(crate) struct NativeThreadHistory {
    responses: Vec<Value>,
    gemini: Vec<Value>,
    last_account_id: Option<String>,
    // Keep inputs apart from history until any outstanding tool calls have matching results.
    steering: Option<(watch::Sender<()>, Vec<Value>)>,
}
impl NativeThreadHistory {
    pub(crate) fn conversation(&mut self, provider: Provider) -> &mut Vec<Value> {
        if provider == Provider::Codex { &mut self.responses } else { &mut self.gemini }
    }
    pub(crate) fn seed<'a>(&mut self, provider: Provider, messages: impl DoubleEndedIterator<Item = (bool, &'a str)>) {
        let conversation = self.conversation(provider);
        if !conversation.is_empty() { return; }
        let mut remaining = PREAMBLE_BYTES;
        for (user, text) in messages.rev().filter(|(_, t)| !t.trim().is_empty()).take(PREAMBLE_TURNS) {
            let count = text.floor_char_boundary(text.len().min(remaining));
            if count == 0 { break; }
            conversation.push(message(provider, user, &text[..count]));
            remaining -= count;
            if count < text.len() || remaining == 0 { break; }
        }
        conversation.reverse();
    }
}

fn message(provider: Provider, user: bool, text: &str) -> Value {
    let openai = provider == Provider::Codex;
    let role = if user { "user" } else if openai { "assistant" } else { "model" };
    if openai { json!({"role": role, "content": text}) } else { json!({"role": role, "parts": [{"text": text}]}) }
}

/// A conversation above this size is shortened before its next request.
const HISTORY_BYTES: usize = 180_000;
/// Well below the limit, so that the provider's prompt cache is not lost again on every round.
const HISTORY_TARGET: usize = 120_000;
/// Shorter results, such as errors, are worth more than the room they take.
const SHORT_OUTPUT: usize = 512;
const OMITTED: &str = "Older tool output was removed to save context. Run the tool again if it is needed.";

/// Attached media is not counted: providers do not bill it by its encoded length, and it is never removed.
fn context_bytes(value: &Value) -> usize {
    match value {
        Value::String(s) => s.len(),
        Value::Array(a) => a.iter().map(context_bytes).sum(),
        Value::Object(o) => o.iter()
            .filter(|(k, _)| !matches!(k.as_str(), "inlineData" | "image_url" | "file_data"))
            .map(|(k, v)| k.len() + context_bytes(v)).sum(),
        _ => 4,
    }
}

fn is_tool_output(entry: &Value) -> bool {
    entry["type"] == "function_call_output" || array(&entry["parts"]).any(|p| p.get("functionResponse").is_some())
}

/// Shorten the tool rounds before `fresh`, oldest first. What the user and the model said always stays,
/// and a call is never separated from its result, which both providers refuse.
fn compact_history(history: &mut Vec<Value>, mut fresh: usize) {
    let mut total: usize = history.iter().map(context_bytes).sum();
    if total <= HISTORY_BYTES { return; }
    for entry in history[..fresh].iter_mut().filter(|m| is_tool_output(m)) {
        if total <= HISTORY_TARGET { return; }
        let (before, note) = (context_bytes(entry), json!({"omitted": OMITTED}));
        if let Some(output) = entry.get_mut("output") && context_bytes(output) > SHORT_OUTPUT { *output = json!(note.to_string()); }
        for part in entry.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(output) = part.get_mut("functionResponse").and_then(|r| r.get_mut("response")) && context_bytes(output) > SHORT_OUTPUT {
                *output = note.clone();
            }
        }
        total = total - before + context_bytes(entry);
    }
    // Calls can be large too, e.g. the content of written files. Drop whole rounds only when the older part alone is too big.
    while history[..fresh].iter().map(context_bytes).sum::<usize>() > HISTORY_TARGET {
        let Some(first) = history[..fresh].iter().position(is_tool_output) else { return };
        if history[first].get("parts").is_some() {
            // Gemini keeps a round's calls and its results in two neighbouring messages.
            let start = first.saturating_sub(1);
            fresh -= history.drain(start..=first).count();
            continue;
        }
        // Every call before the first run of results belongs to it.
        let end = first + history[first..fresh].iter().take_while(|m| is_tool_output(m)).count();
        let dropped = history
            .extract_if(..end, |m| matches!(m["type"].as_str(), Some("reasoning" | "function_call" | "function_call_output")))
            .count();
        // A message that still has its id is refused without the reasoning that led to it.
        for m in history[..end - dropped].iter_mut().filter_map(Value::as_object_mut) { m.remove("id"); }
        fresh -= dropped;
    }
}

const API_AGENT_INLINE_MAX_BYTES: u64 = 20 * 1024 * 1024;

fn user_message(provider: Provider, prompt: &str, attachments: &[Attachment]) -> Result<Value> {
    if attachments.is_empty() { return Ok(message(provider, true, prompt)); }
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (openai, scope) = (provider == Provider::Codex, PrivateScope::collect());
    let (mut parts, mut notes, mut bytes) = (Vec::with_capacity(attachments.len() + 1), Vec::new(), Vec::new());
    for att in attachments {
        if att.mime == "image/gif" && !openai { return Err("gif_unsupported_for_gemini".into()); }
        let inline_gemini = !openai
            && att.size <= API_AGENT_INLINE_MAX_BYTES
            && (att.mime.starts_with("image/")
                || att.mime.starts_with("audio/")
                || att.mime.starts_with("video/")
                || att.mime == "application/pdf"
                || att.mime.starts_with("text/"));
        let inline_openai_image = openai && att.is_raster_image() && att.size <= API_AGENT_INLINE_MAX_BYTES;
        let inline_openai_pdf = openai && att.mime == "application/pdf" && att.size <= API_AGENT_INLINE_MAX_BYTES;

        if inline_gemini || inline_openai_image || inline_openai_pdf {
            bytes.clear();
            anchored::read_with(Path::new(&att.path), &scope)?
                .take(API_AGENT_INLINE_MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(err)?;
            if bytes.len() as u64 > API_AGENT_INLINE_MAX_BYTES {
                notes.push(att.text_note());
                continue;
            }
            let data = STANDARD.encode(&bytes);
            if inline_openai_image {
                parts.push(json!({"type": "input_image", "image_url": format!("data:{};base64,{data}", att.mime)}));
            } else if inline_openai_pdf {
                parts.push(json!({"type": "input_file", "filename": att.name, "file_data": format!("data:application/pdf;base64,{data}")}));
            } else {
                parts.push(json!({"inlineData": {"mimeType": att.mime, "data": data}}));
            }
        } else {
            notes.push(att.text_note());
        }
    }
    let combined = with_attachment_notes(prompt, &notes);
    if !combined.is_empty() || parts.is_empty() {
        parts.push(if openai { json!({"type": "input_text", "text": combined}) } else { json!({"text": combined}) });
    }
    Ok(if openai { json!({"role": "user", "content": parts}) } else { json!({"role": "user", "parts": parts}) })
}

#[optimize(size)]
fn declarations(openai: bool) -> Vec<Value> {
    type Spec = (&'static str, &'static str, &'static [(&'static str, &'static str)], &'static [&'static str]);
    const SPECS: &[Spec] = &[
        ("read_file", "Read an inclusive one-based line range, up to 400 lines or 32 KiB. Check truncated and continue at next_line when present. A single oversized line is clipped.", &[("path", "string"), ("start_line", "integer"), ("end_line", "integer")], &["path"]),
        ("list_dir", "List entries in a workspace directory.", &[("path", "string")], &[]),
        ("search_files", "Search for literal text in files matching an optional glob.", &[("query", "string"), ("path", "string"), ("glob", "string")], &["query"]),
        ("write_file", "Create or overwrite a UTF-8 workspace file.", &[("path", "string"), ("content", "string")], &["path", "content"]),
        ("edit_file", "Replace one unique exact occurrence in a workspace file.", &[("path", "string"), ("target", "string"), ("replacement", "string")], &["path", "target", "replacement"]),
        ("run_command", "Run a shell command in the workspace.", &[("command", "string"), ("timeout_secs", "integer")], &["command"]),
    ];
    SPECS.iter().map(|(name, description, fields, required)| {
        let properties: serde_json::Map<_, _> = fields.iter().map(|&(k, kind)| {
            (k.into(), json!({"type": if openai { kind.into() } else { kind.to_uppercase() }}))
        }).collect();
        let mut params = json!({"type": if openai { "object" } else { "OBJECT" }, "properties": properties, "required": required});
        if openai {
            params["additionalProperties"] = json!(false);
            json!({"type": "function", "strict": false, "name": name, "description": description, "parameters": params})
        } else {
            json!({"name": name, "description": description, "parameters": params})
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
    pub(super) async fn start_native_turn(&self, thread: HarnessThreadSummary, prompt: &str, images: &[Attachment]) -> Result<String> {
        let (cwd, provider, prompt_owned, images_owned) = (thread.cwd.clone(), thread.provider, prompt.to_owned(), images.to_vec());
        let (root, input) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, Value)> {
            Ok((workspace(cwd.as_deref())?, user_message(provider, &prompt_owned, &images_owned)?))
        })
        .await
        .map_err(|_| "attachment_not_found")??;
        self.launch_native_turn(thread, root, input, prompt, images, APPROVAL_TIMEOUT)
    }

    #[allow(dead_code)]
    pub(crate) fn start_native_turn_with_approval_timeout(
        &self, thread: HarnessThreadSummary, prompt: &str, images: &[Attachment], approval_timeout: Duration,
    ) -> Result<String> {
        let root = workspace(thread.cwd.as_deref())?;
        let input = user_message(thread.provider, prompt, images)?;
        self.launch_native_turn(thread, root, input, prompt, images, approval_timeout)
    }

    pub(super) async fn steer_native_turn(
        &self, thread: &HarnessThreadSummary, turn: &str, prompt: &str, images: &[Attachment],
    ) -> Result<()> {
        let (provider, text, files) = (thread.provider, prompt.to_owned(), images.to_vec());
        let input = tokio::task::spawn_blocking(move || user_message(provider, &text, &files))
            .await.map_err(|_| "attachment_not_found")??;
        let mut result = Err("turn_mismatch".into());
        self.publish(&thread.thread_id, Some(turn), |r| {
            if r.closing || r.state.snapshot.thread.active_turn_id.as_deref() != Some(turn)
                || r.native_cancel.as_ref().is_none_or(|c| *c.borrow()) { return None; }
            let (wake, pending) = r.native_history.steering.as_mut()?;
            if pending.len() >= 8 { result = Err("command_queue_full".into()); return None; }
            pending.push(input);
            wake.send_replace(());
            result = Ok(());
            Some(Self::steer_item_with_attachments(turn, prompt, images))
        });
        result
    }

    fn launch_native_turn(
        &self, thread: HarnessThreadSummary, root: PathBuf, input: Value, prompt: &str, images: &[Attachment], approval_timeout: Duration,
    ) -> Result<String> {
        let generation = self.generation(&thread.thread_id)?;
        let turn = Turn { manager: self.clone(), thread, generation, id: uid(), root, approval_timeout };
        let (cancel, mut stopped) = watch::channel(false);
        let (wake, mut steering) = watch::channel(());
        let (mut history, mut history_owner, mut started) = (Vec::new(), None, false);
        self.publish(&turn.thread.thread_id, Some(&turn.id), |r| {
            if self.inner.closed.load(Ordering::Acquire) || r.closing || r.generation != turn.generation
                || r.state.snapshot.thread.active_turn_id.is_some()
            {
                return None;
            }
            history_owner.clone_from(&r.native_history.last_account_id);
            let conversation = r.native_history.conversation(turn.thread.provider);
            conversation.push(input);
            history.clone_from(conversation);
            r.preamble = None;
            r.sent_preamble = None;
            r.native_cancel = Some(cancel);
            r.native_history.steering = Some((wake, Vec::new()));
            started = true;
            Some(Payload::TurnStarted { turn_id: turn.id.clone(), model: turn.thread.model.clone() })
        });
        if !started { return Err("native_turn_unavailable".into()); }
        if turn.thread.api_credit_route.is_some() {
            turn.update(|r| {
                let mut thread = r.state.snapshot.thread.clone();
                thread.api_credit_route = None;
                Some(Payload::ThreadUpdated { thread })
            });
        }
        let meta = if images.is_empty() {
            Value::Null
        } else {
            attachment_metadata_json(images, false)
        };
        let mut user = item(uid(), Some(&turn.id), ChatItemKind::Message, Value::Null);
        (user.role, user.text, user.metadata) = (ChatRole::User, prompt.into(), meta);
        turn.emit(Payload::ItemUpserted { item: user });
        let id = turn.id.clone();
        tokio::spawn(async move {
            use futures_util::FutureExt;
            let result = std::panic::AssertUnwindSafe(turn.run(&mut history, history_owner, &mut stopped, &mut steering))
                .catch_unwind().await.unwrap_or_else(|_| Err("native_runner_panicked".into()));
            turn.update(|r| {
                r.native_history.steering = None;
                let (status, error) = match (r.native_cancel.take().is_some_and(|c| *c.borrow()), result) {
                    (true, _) => ("interrupted", None),
                    (false, Ok(())) => ("completed", None),
                    (false, Err(e)) => {
                        if e.request_refused {
                            // An earlier message that was stopped before its answer may be the reason. Left in, it would fail every later turn.
                            let history = r.native_history.conversation(turn.thread.provider);
                            while history.pop_if(|m| m["role"] == "user" && m["parts"].as_array().is_none_or(|p| p.iter().all(|p| p.get("functionResponse").is_none()))).is_some() {}
                        }
                        ("failed", Some(e.message))
                    }
                };
                Some(Payload::TurnCompleted { turn_id: turn.id.clone(), status: status.into(), error })
            });
        });
        Ok(id)
    }

    pub(super) async fn stop_native_turn(&self, id: &str) {
        let mut wait = None;
        let Ok(thread) = self.summary(id) else { return };
        let Some(active) = thread.active_turn_id else { return };
        self.publish(id, Some(&active), |r| {
            let mut thread = r.state.snapshot.thread.clone();
            if thread.active_turn_id.as_ref() != Some(&active) { return None; }
            let cancel = r.native_cancel.as_ref()?;
            cancel.send_replace(true);
            wait = Some(cancel.clone());
            thread.status = ThreadRunStatus::Stopping;
            Some(Payload::ThreadUpdated { thread })
        });
        if let Some(cancel) = wait { cancel.closed().await; }
    }
}

impl Turn {
    fn openai(&self) -> bool { self.thread.provider == Provider::Codex }
    fn emit(&self, payload: Payload) { self.update(|_| Some(payload)); }
    fn update(&self, make: impl FnOnce(&mut ThreadRuntime) -> Option<Payload>) {
        self.manager.publish(&self.thread.thread_id, Some(&self.id), |r| {
            if r.closing || r.generation != self.generation || r.state.snapshot.thread.active_turn_id.as_ref() != Some(&self.id) {
                return None;
            }
            make(r)
        });
    }

    #[inline]
    async fn run(
        &self, history: &mut Vec<Value>, mut history_owner: Option<String>, stopped: &mut watch::Receiver<bool>,
        steering: &mut watch::Receiver<()>,
    ) -> std::result::Result<(), NativeApiError> {
        let runner = self.manager.inner.native_api_runner.read().unwrap_or_else(|e| e.into_inner())
            .clone().ok_or("native_api_runner_unavailable")?;
        let (mut tokens, mut failovers, mut results) = (usage(&Value::Null), 0usize, HashMap::<String, Value>::new());
        let tools = declarations(self.openai());
        let instructions = format!(
            "You are a coding assistant working in {}. Use list_dir, search_files, read_file, write_file, edit_file and run_command for tasks in this workspace.",
            self.root.display()
        );
        // The model has not answered anything from here on yet.
        let mut fresh = history.len().saturating_sub(1);
        'rounds: for round in 0..MAX_TOOL_ROUNDS {
            check_stopped(stopped)?;
            self.update(|r| {
                let (_, pending) = r.native_history.steering.as_mut()?;
                steering.borrow_and_update();
                if !pending.is_empty() {
                    history.append(pending);
                    r.native_history.conversation(self.thread.provider).clone_from(history);
                }
                None
            });
            let unanswered = history.len() - fresh;
            compact_history(history, fresh);
            let settings = self.manager.summary(&self.thread.thread_id)?.settings;
            let effort = match &settings {
                ProviderSettings::Codex(s) => s.effort.clone(),
                ProviderSettings::Antigravity(s) => s.effort.clone(),
                _ => return Err("unsupported_provider".into()),
            };
            let payload = if self.openai() {
                json!({"instructions": instructions, "input": history, "tools": tools, "store": false, "include": ["reasoning.encrypted_content"]})
            } else {
                json!({"systemInstruction": {"parts": [{"text": instructions}]}, "contents": history, "tools": [{"functionDeclarations": tools}]})
            };
            let req = NativeApiModelRequest {
                provider: self.thread.provider, selector: settings.api_credit_account_id().ok_or("missing_selector")?.into(),
                model: settings.model().map(str::to_owned), effort, payload,
                thread_id: self.thread.thread_id.clone(), turn_id: self.id.clone(), history_account_id: history_owner.clone(),
            };
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut response = runner(req, tx);
            let (text_id, reason_id, mut streamed) = (format!("{}:{round}:text", self.id), format!("{}:{round}:reason", self.id), String::new());
            let mut on_chunk = |chunk| match chunk {
                NativeApiStreamChunk::TextDelta(delta) => {
                    streamed.push_str(&delta);
                    self.emit(Payload::TextDelta { item_id: text_id.clone(), delta });
                }
                NativeApiStreamChunk::ReasoningDelta(delta) => self.emit(Payload::ReasoningDelta { item_id: reason_id.clone(), delta }),
            };
            let response = loop {
                tokio::select! {
                    biased;
                    _ = stopped.changed() => return Err("interrupted".into()),
                    // Drop only the in-flight inference. Tools already started run to a safe boundary.
                    _ = steering.changed() => {
                        // Compaction may have removed older rounds before the request was redirected.
                        fresh = history.len() - unanswered;
                        if !streamed.trim().is_empty() { history.push(message(self.thread.provider, false, &streamed)); }
                        continue 'rounds;
                    },
                    result = &mut response => break result,
                    Some(c) = rx.recv() => on_chunk(c),
                }
            };
            rx.close();
            while let Ok(c) = rx.try_recv() { check_stopped(stopped)?; on_chunk(c); }
            let resp = response.map_err(|mut e| {
                // Later rounds already have a complete call/result batch after the user message.
                e.request_refused &= round == 0;
                e
            })?;
            if let Some(rest) = resp.assistant_text.strip_prefix(&streamed) {
                if !rest.is_empty() { self.emit(Payload::TextDelta { item_id: text_id, delta: rest.into() }); }
            } else if !resp.assistant_text.is_empty() {
                // A provider can revise streamed text in its authoritative final message.
                let mut final_item = item(text_id, Some(&self.id), ChatItemKind::Message, Value::Null);
                (final_item.text, final_item.status) = (resp.assistant_text.clone(), Some("completed".into()));
                self.emit(Payload::ItemUpserted { item: final_item });
            }
            failovers = failovers.saturating_add(resp.failovers);
            if self.openai() && history_owner.as_deref().is_some_and(|prev| prev != resp.account_id) {
                history.retain(|item| item["type"] != "reasoning");
                for item in history.iter_mut().filter_map(Value::as_object_mut) { item.remove("id"); }
            }
            history_owner = Some(resp.account_id.clone());
            let route = ApiCreditRouteInfo { turn_id: self.id.clone(), account_id: resp.account_id, account_label: resp.account_label, failovers };
            let (model, round_failovers) = (resp.model, resp.failovers);
            self.update(|r| {
                let mut thread = r.state.snapshot.thread.clone();
                if thread.api_credit_route.as_ref() == Some(&route) && thread.model.as_ref() == Some(&model) && round_failovers == 0 {
                    return None;
                }
                (thread.model, thread.api_credit_route) = (Some(model), Some(route));
                Some(Payload::ThreadUpdated { thread })
            });
            tokens.input_tokens = tokens.input_tokens.saturating_add(resp.input_tokens);
            tokens.output_tokens = tokens.output_tokens.saturating_add(resp.output_tokens);
            tokens.cached_input_tokens = tokens.cached_input_tokens.saturating_add(resp.cached_input_tokens);
            tokens.reasoning_tokens = tokens.reasoning_tokens.saturating_add(resp.reasoning_tokens);
            tokens.total_tokens = tokens.input_tokens.saturating_add(tokens.output_tokens);
            self.emit(Payload::TokenUsageUpdated { usage: tokens.clone() });
            let signed_call_ids: HashSet<String> = if !self.openai() && !resp.tool_calls.is_empty() {
                array(&resp.raw_output["parts"]).filter_map(|p| p["functionCall"]["id"].as_str().map(str::to_owned)).collect()
            } else { HashSet::new() };
            fresh = history.len();
            match (self.openai(), resp.raw_output) {
                (true, Value::Array(items)) if !items.is_empty() => history.extend(items),
                (false, raw) if raw["parts"].as_array().is_some_and(|p| !p.is_empty()) => history.push(raw),
                _ if resp.tool_calls.is_empty() => {
                    let text = if resp.assistant_text.is_empty() { &streamed } else { &resp.assistant_text };
                    if !text.trim().is_empty() { history.push(message(self.thread.provider, false, text)); }
                }
                _ => return Err("missing_native_tool_history".into()),
            }
            let (finished, mut parts) = (resp.tool_calls.is_empty(), Vec::new());
            for call in &resp.tool_calls {
                check_stopped(stopped)?;
                if call.call_id.is_empty() { return Err("missing_native_call_id".into()); }
                let result = if steering.has_changed().unwrap_or(true) {
                    json!({"error": "Tool skipped after a new user message"})
                } else if let Some(cached) = results.get(&call.call_id) {
                    cached.clone()
                } else {
                    let out = self.tool(call, stopped, steering).await;
                    check_stopped(stopped)?;
                    let out = out.unwrap_or_else(|error| json!({"error": error}));
                    results.insert(call.call_id.clone(), out.clone());
                    out
                };
                if self.openai() {
                    history.push(json!({"type": "function_call_output", "call_id": call.call_id, "output": result.to_string()}));
                } else {
                    let mut reply = json!({"name": call.name, "response": result});
                    if signed_call_ids.contains(&call.call_id) { reply["id"] = json!(call.call_id); }
                    parts.push(json!({"functionResponse": reply}));
                }
            }
            if !parts.is_empty() { history.push(json!({"role": "user", "parts": parts})); }
            // Commit only complete call/result batches, so cancellation leaves replayable input.
            let mut done = false;
            let mut committed = if finished { std::mem::take(history) } else { history.clone() };
            self.update(|r| {
                // Seal acceptance under the same lock as the last commit. A racing steer either
                // continues this turn or gets turn_mismatch and stays in the composer.
                done = finished && !steering.has_changed().unwrap_or(true);
                if done { r.native_history.steering = None; }
                r.native_history.last_account_id.clone_from(&history_owner);
                let conversation = r.native_history.conversation(self.thread.provider);
                if finished && !done { history.clone_from(&committed); }
                std::mem::swap(conversation, &mut committed);
                None
            });
            if done { return Ok(()); }
            tokio::task::yield_now().await;
        }
        Err("native_tool_round_limit".into())
    }

    async fn approval(&self, call: &NativeApiToolCall) -> Result<(String, oneshot::Receiver<Option<ApprovalResolution>>, Option<EditBase>)> {
        let kind = if call.name == "run_command" { ApprovalKind::CommandExecution } else { ApprovalKind::FileChange };
        let mut a = request(&self.thread.thread_id, Some(self.id.clone()), self.thread.provider, kind, &call.name);
        a.options.retain(|o| o.id != "accept_session");
        a.tool_name = Some(call.name.clone());
        let mut input = serde_json::Map::new();
        for key in ["command", "path", "content", "target", "replacement", "timeout_secs"] {
            if let Some(v) = call.arguments.get(key) {
                if let Some(text) = v.as_str() { input.insert(key.into(), json!(capped(text, APPROVAL_BYTES))); }
                else if let Some(n) = v.as_u64() { input.insert(key.into(), json!(n)); }
            }
        }
        let mut expected = None;
        if matches!(call.name.as_str(), "write_file" | "edit_file") {
            let (root, call) = (self.root.clone(), call.clone());
            let (base, preview) = tokio::task::spawn_blocking(move || -> Result<_> {
                let scope = PrivateScope::collect();
                let path = scoped_with(&root, required(&call.arguments, "path")?, call.name == "write_file", true, &scope)?;
                let edit = prepare_edit_with(&root, &path, &call, &scope)?;
                Ok((edit.base, capped(&edit.diff, APPROVAL_BYTES)))
            }).await.map_err(err)??;
            expected = Some(base);
            a.diff = Some(preview.clone());
            input.insert("diff_preview".into(), json!(preview));
        }
        a.tool_input = Some(Value::Object(input));
        a.cwd = Some(self.root.display().to_string());
        a.command = call.arguments["command"].as_str().map(|s| capped(s, APPROVAL_BYTES));
        a.description = call.arguments["path"].as_str().map(|s| capped(s, APPROVAL_BYTES));
        let (id, (tx, rx)) = (a.approval_id.clone(), oneshot::channel());
        self.update(|r| {
            if r.native_cancel.as_ref().is_none_or(|c| *c.borrow()) { return None; }
            lock(&self.manager.inner.approvals.pending).insert(id.clone(), PendingApproval {
                api_turn: Some(self.id.clone()), generation: self.generation.clone(),
                thread: self.thread.thread_id.clone(), native: Value::Null, revision: a.revision,
                deadline: Some(Instant::now() + self.approval_timeout), permissions: None,
                claude_questions: None, cancelled: Default::default(), options: a.options.clone(),
                denial: Value::Null, tx,
            });
            Some(Payload::ApprovalOpened { approval: a })
        });
        Ok((id, rx, expected))
    }

    async fn tool(&self, call: &NativeApiToolCall, stopped: &mut watch::Receiver<bool>, steering: &watch::Receiver<()>) -> Result<Value> {
        let mut expected = None;
        if matches!(call.name.as_str(), "write_file" | "edit_file" | "run_command") {
            let (readonly, ask) = match &self.manager.summary(&self.thread.thread_id)?.settings {
                ProviderSettings::Codex(s) => (s.sandbox_mode.as_deref() == Some("read-only"), s.approval_policy.as_deref() != Some("never")),
                ProviderSettings::Antigravity(s) => (s.mode.as_deref() == Some("plan"), match s.mode.as_deref() {
                    Some("auto" | "bypass-permissions") => false,
                    Some("accept-edits") => call.name == "run_command",
                    _ => true,
                }),
                _ => return Err("unsupported_provider".into()),
            };
            if readonly { return Err("read-only workspace: tool denied".into()); }
            if ask {
                let (id, mut rx, preview_base) = self.approval(call).await?;
                expected = preview_base;
                let mut redirect = steering.clone();
                let answer = tokio::select! {
                    biased;
                    _ = stopped.changed() => return Err("interrupted".into()),
                    _ = redirect.changed() => {
                        self.manager.withdraw_steer_approvals(&self.thread.thread_id, &self.id)?;
                        return Err("Tool skipped after a new user message".into());
                    }
                    answer = timeout(self.approval_timeout, &mut rx) => answer,
                };
                let decision = match answer {
                    Ok(result) => result.ok().flatten(),
                    Err(_) => {
                        let mut expired = false;
                        self.update(|_| {
                            expired = lock(&self.manager.inner.approvals.pending).remove(&id).is_some();
                            expired.then(|| Payload::ApprovalResolved { approval_id: id, decision: TIMEOUT_DECISION.into() })
                        });
                        if expired { None } else { rx.await.ok().flatten() }
                    }
                };
                match decision.as_ref().map(|d| d.decision.as_str()) {
                    Some("accept") => {}
                    Some("cancel" | TIMEOUT_DECISION) | None => {
                        self.update(|r| { if let Some(c) = &r.native_cancel { c.send_replace(true); } None });
                        return Err("interrupted".into());
                    }
                    _ => return Err("tool execution denied".into()),
                }
            }
        }
        check_stopped(stopped)?;
        if steering.has_changed().unwrap_or(true) { return Err("Tool skipped after a new user message".into()); }
        if call.name == "run_command" { return self.command(call, stopped).await; }
        // Await a started filesystem operation through completion so no write outlives the turn.
        let (root, input, cancel, manager) = (self.root.clone(), call.clone(), stopped.clone(), self.manager.clone());
        let result = tokio::task::spawn_blocking(move || {
            let _edit = matches!(input.name.as_str(), "write_file" | "edit_file").then(|| lock(&manager.inner.native_file_edits));
            check_stopped(&cancel)?;
            file_tool(&root, &input, expected.as_ref())
        }).await.map_err(err)?;
        if check_stopped(stopped).is_ok()
            && let Some(item) = lookup_item(call, &self.id, result.as_ref().err().map(String::as_str))
        {
            self.emit(Payload::ItemUpserted { item });
        }
        let (value, change) = result?;
        if let Some((path, diff)) = change {
            let mut i = item(uid(), Some(&self.id), ChatItemKind::FileChange, json!({"path": path, "diff": diff}));
            (i.role, i.title, i.status, i.tool_name, i.diff) =
                (ChatRole::Tool, Some(path), Some("completed".into()), Some(call.name.clone()), Some(diff));
            self.emit(Payload::ItemUpserted { item: i });
        }
        Ok(value)
    }
}

/// The card for a tool that only looks at the workspace. It shows the arguments, not the file's content.
fn lookup_item(call: &NativeApiToolCall, turn: &str, error: Option<&str>) -> Option<ChatItem> {
    let args = &call.arguments;
    let subject = match call.name.as_str() {
        "read_file" => args["path"].as_str(),
        "list_dir" => Some(args["path"].as_str().unwrap_or(".")),
        "search_files" => args["query"].as_str(),
        _ => return None,
    };
    let mut i = item(uid(), Some(turn), ChatItemKind::ToolCall, Value::Null);
    (i.role, i.tool_name) = (ChatRole::Tool, Some(call.name.clone()));
    i.title = Some(capped(subject.unwrap_or(&call.name), 1024));
    i.text = capped(&args.to_string(), APPROVAL_BYTES);
    if let Some(error) = error { let _ = write!(i.text, "\n\n{error}"); }
    i.status = Some(if error.is_some() { "failed" } else { "completed" }.into());
    Some(i)
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key].as_str().ok_or_else(|| format!("expected string argument {key}"))
}

fn private_directories() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from("/opt/homebrew/var"), PathBuf::from("/usr/local/var")];
    let home = dirs::home_dir();
    for app in ["nocap", "token-radar"] {
        for base in [dirs::data_dir(), dirs::config_dir()].into_iter().flatten() { paths.push(base.join(app)); }
        if let Some(h) = &home {
            paths.push(h.join("Library/Application Support").join(app));
            paths.push(h.join(format!(".{app}")));
        }
    }
    if let Some(h) = &home { paths.extend(CREDENTIAL_HOME_DIRS.iter().map(|rel| h.join(rel))); }
    paths.sort();
    paths.dedup();
    let physical: Vec<_> = paths.iter().filter_map(|p| p.canonicalize().ok()).collect();
    paths.extend(physical);
    paths.sort();
    paths.dedup();
    paths
}

fn app_name(name: &[u8]) -> bool { name.eq_ignore_ascii_case(b"nocap") || name.eq_ignore_ascii_case(b"token-radar") }
fn secret_name(name: &[u8]) -> bool {
    name.get(..10).is_some_and(|s| s.eq_ignore_ascii_case(b"store.json"))
        || [b"proxy_token".as_slice(), b"remote_devices.json", b"history.json"].iter().any(|s| name.eq_ignore_ascii_case(s))
}
fn within(path: &Path, directory: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut components = path.iter();
        directory.iter().all(|part| components.next().is_some_and(|p| eq_ci(p, part.as_encoded_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    { path.starts_with(directory) }
}
fn protected_with(path: &Path, private: &[PathBuf]) -> bool {
    if private.iter().any(|dir| within(path, dir)) { return true; }
    let mut in_app = false;
    for part in path.iter() {
        let name = part.as_encoded_bytes();
        if name.strip_prefix(b".").is_some_and(app_name) || (in_app && secret_name(name)) { return true; }
        in_app |= app_name(name);
    }
    false
}
fn git_write_denied(path: &Path) -> bool {
    path.iter().any(|part| eq_ci(part, b".git"))
        || path.ancestors().take(2).any(|p| p.file_name().is_some_and(|n| eq_ci(n, b".nocap-worktrees")))
}

/// Resolve the longest existing prefix. Missing descendants are opened/created
/// with no-follow directory descriptors only when the approved write commits.
fn scoped_with(root: &Path, name: &str, create: bool, writing: bool, scope: &PrivateScope) -> Result<PathBuf> {
    let path = root.join(name);
    let denied = |p: &Path| volume_alias(p) || scope.protects_path(p) || (writing && git_write_denied(p));
    if path.components().any(|c| c == std::path::Component::ParentDir) || denied(&path) {
        return Err("workspace path denied".into());
    }
    let mut existing = path.as_path();
    loop {
        match existing.symlink_metadata() {
            Ok(_) => break,
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => existing = existing.parent().ok_or("invalid path")?,
            Err(e) => return Err(err(e)),
        }
    }
    let mut resolved = existing.canonicalize().map_err(err)?;
    let missing = path.strip_prefix(existing).map_err(|_| "invalid path")?;
    if !missing.as_os_str().is_empty() { resolved.push(missing); }
    if !resolved.starts_with(root)
        || denied(&resolved)
        || resolved.ancestors().take_while(|p| p.starts_with(root)).any(|p| path_identity(p).is_some_and(|id| scope.protects_id(id)))
    {
        return Err("workspace path denied".into());
    }
    Ok(resolved)
}

// Keep the directory open across publication of a replacement so writes cannot traverse aliases.
mod anchored {
    use super::*;
    use std::os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt};

    unsafe extern "C" {
        fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(dir: c_int, name: *const c_char, mode: Mode) -> c_int;
        fn renameat(old: c_int, source: *const c_char, new: c_int, dest: *const c_char) -> c_int;
        fn unlinkat(dir: c_int, name: *const c_char, flags: c_int) -> c_int;
    }

    // Platform fcntl.h constants: O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK on all traversals.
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

    fn open_at(dir: &fs::File, name: &CStr, flags: c_int) -> io::Result<fs::File> {
        let fd = unsafe { openat(dir.as_raw_fd(), name.as_ptr(), flags | flags::SAFE_OPEN, 0o600 as c_int) };
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { fs::File::from_raw_fd(fd) }) }
    }

    fn parent(path: &Path, create_under: Option<&Path>, scope: &PrivateScope) -> Result<(fs::File, CString)> {
        let mut dir = fs::File::open("/").map_err(err)?;
        let mut parts = path.strip_prefix("/").map_err(|_| "invalid path")?.iter().peekable();
        let mut prefix = PathBuf::from("/");
        while let Some(part) = parts.next() {
            if scope.protects_id(identity(&dir.metadata().map_err(err)?)) { return Err("workspace path denied".into()); }
            let name = CString::new(part.as_bytes()).map_err(|_| "invalid path")?;
            if parts.peek().is_none() { return Ok((dir, name)); }
            prefix.push(part);
            dir = match open_at(&dir, &name, flags::DIRECTORY) {
                Err(e) if e.kind() == io::ErrorKind::NotFound
                    && create_under.is_some_and(|root| prefix != root && prefix.starts_with(root))
                    && !scope.protects_path(&prefix) && !git_write_denied(&prefix) =>
                {
                    if unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                        let e = io::Error::last_os_error();
                        if e.kind() != io::ErrorKind::AlreadyExists { return Err(err(e)); }
                    }
                    open_at(&dir, &name, flags::DIRECTORY)
                }
                result => result,
            }.map_err(err)?;
        }
        Err("expected a file".into())
    }

    pub(super) fn read_with(path: &Path, scope: &PrivateScope) -> Result<fs::File> {
        if scope.protects_path(path) || volume_alias(path) { return Err("workspace path denied".into()); }
        let (dir, name) = parent(path, None, scope)?;
        let file = open_at(&dir, &name, 0).map_err(err)?;
        let meta = file.metadata().map_err(err)?;
        if scope.protects_id(identity(&meta)) { return Err("workspace path denied".into()); }
        if !meta.is_file() || meta.nlink() != 1 { return Err("expected an unaliased regular file".into()); }
        Ok(file)
    }

    pub(super) fn replace_with(
        root: &Path, path: &Path, content: &str, perms: Option<fs::Permissions>, scope: &PrivateScope,
    ) -> Result<()> {
        let (dir, name) = parent(path, Some(root), scope)?;
        let temp = CString::new(format!(".nocap-edit-{}", uid())).unwrap();
        let mut f = open_at(&dir, &temp, 1 | flags::CREATE_EXCLUSIVE).map_err(err)?;
        let result = (|| {
            f.write_all(content.as_bytes())?;
            f.set_permissions(perms.unwrap_or_else(|| fs::Permissions::from_mode(0o644)))?;
            if unsafe { renameat(dir.as_raw_fd(), temp.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() { unsafe { unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0); } }
        result.map_err(err)
    }
}

fn number(args: &Value, name: &str, default: u64) -> Result<u64> {
    match args.get(name) {
        None => Ok(default),
        Some(v) => v.as_u64().filter(|n| *n > 0).ok_or_else(|| format!("expected a positive integer for {name}")),
    }
}

#[optimize(speed)]
fn read_range(file: fs::File, start: u64, end: u64) -> Result<Value> {
    let mut reader = io::BufReader::new(file);
    for _ in 1..start { if reader.skip_until(b'\n').map_err(err)? == 0 { break; } }
    let (mut bytes, mut last, mut clipped_line, mut deferred) = (Vec::new(), start - 1, false, false);
    while last < end && last - (start - 1) < 400 && bytes.len() < OUTPUT_BYTES {
        let (before, room) = (bytes.len(), OUTPUT_BYTES - bytes.len());
        let count = (&mut reader).take(room as u64).read_until(b'\n', &mut bytes).map_err(err)?;
        if count == 0 { break; }
        if count == room && !bytes.ends_with(b"\n") && !reader.fill_buf().map_err(err)?.is_empty() {
            if before != 0 { bytes.truncate(before); deferred = true; break; }
            clipped_line = true;
            reader.skip_until(b'\n').map_err(err)?;
        }
        last += 1;
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !clipped_line || error.error_len().is_some() { return Err("expected UTF-8 text".into()); }
        bytes.truncate(error.valid_up_to());
    }
    let more = deferred || (last < end && !reader.fill_buf().map_err(err)?.is_empty());
    let content = String::from_utf8(bytes).map_err(|_| "expected UTF-8 text")?;
    Ok(json!({"content": content, "start_line": start, "end_line": last, "truncated": clipped_line || more, "next_line": more.then(|| last + 1)}))
}

struct GlobPattern { has_slash: bool, patterns: [Option<CString>; 2] }
impl fmt::Debug for GlobPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobPattern")
            .field("has_slash", &self.has_slash)
            .field_with("patterns", |f| {
                let mut list = f.debug_list();
                for pat in self.patterns.iter().flatten() {
                    list.entry(&format_args!("{}", pat.as_c_str().display()));
                }
                list.finish()
            })
            .finish()
    }
}
impl GlobPattern {
    fn new(pattern: &str) -> Self {
        Self {
            has_slash: pattern.contains('/'),
            patterns: [CString::new(pattern).ok(), pattern.strip_prefix("**/").and_then(|p| CString::new(p).ok())],
        }
    }
    #[inline]
    #[optimize(speed)]
    fn matches(&self, rel: &Path) -> bool {
        unsafe extern "C" { fn fnmatch(pattern: *const c_char, string: *const c_char, flags: c_int) -> c_int; }
        let target = if self.has_slash { rel.as_os_str() } else { rel.file_name().unwrap_or_default() };
        let Ok(name) = CString::new(target.as_encoded_bytes()) else { return false };
        self.patterns.iter().flatten().any(|p| unsafe { fnmatch(p.as_ptr(), name.as_ptr(), 0) == 0 })
    }
}

#[optimize(speed)]
fn search(root: &Path, path: PathBuf, query: &str, glob: Option<&str>, scope: &PrivateScope) -> Result<Value> {
    if query.is_empty() { return Err("query must not be empty".into()); }
    let skipped = |name: &OsStr| name == ".git" || name == "node_modules" || name == "target";
    if path.strip_prefix(root).map_err(|_| "workspace path denied")?.iter().any(skipped) { return Ok(json!({"matches": []})); }
    let compiled_glob = glob.map(GlobPattern::new);
    let (mut todo, mut matches, mut buf, mut entries, mut bytes_left) = (vec![path], Vec::new(), Vec::new(), 0usize, 64 * 1024 * 1024u64);
    while let Some(path) = todo.pop() {
        if matches.len() == 80 || bytes_left == 0 { break; }
        if scope.protects_path(&path) { continue; }
        let Ok(meta) = path.symlink_metadata() else { continue };
        if scope.protects_id(identity(&meta)) { continue; }
        if meta.is_dir() {
            if path.file_name().is_some_and(skipped) { continue; }
            if let Ok(children) = fs::read_dir(path) {
                for child in children.flatten().take(20_000 - entries) { entries += 1; todo.push(child.path()); }
            }
            continue;
        }
        let relative = path.strip_prefix(root).map_err(|_| "workspace path denied")?;
        if !meta.is_file() || compiled_glob.as_ref().is_some_and(|g| !g.matches(relative)) { continue; }
        let Ok(file) = anchored::read_with(&path, scope) else { continue };
        buf.clear();
        file.take(bytes_left.min(2 * 1024 * 1024)).read_to_end(&mut buf).map_err(err)?;
        bytes_left -= buf.len() as u64;
        let Ok(text) = std::str::from_utf8(&buf) else { continue };
        if !text.contains(query) { continue; }
        for (n, line) in text.lines().enumerate().filter(|(_, l)| l.contains(query)) {
            matches.push(json!({"path": relative, "line": n + 1, "text": clip(line, 400)}));
            if matches.len() == 80 { break; }
        }
    }
    Ok(json!({"matches": matches}))
}

fn capped(text: &str, limit: usize) -> String {
    if text.len() <= limit { text.to_owned() }
    else { format!("{}{TRUNCATED}", &text[..text.floor_char_boundary(limit - TRUNCATED.len())]) }
}

#[optimize(speed)]
fn unified(path: &str, old: &str, new: &str, exists: bool) -> String {
    let (before, after): (Vec<_>, Vec<_>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let prefix = before.iter().zip(&after).take_while(|(a, b)| a == b).count();
    let suffix = before[prefix..].iter().rev().zip(after[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (first, context, b, a) = (prefix.saturating_sub(3), suffix.min(3), before.len() - suffix, after.len() - suffix);
    let mut diff = if exists { format!("--- a/{path}\n+++ b/{path}\n") } else { format!("--- /dev/null\n+++ b/{path}\n") };
    if old == new { return diff; }
    let (count_old, count_new) = (b + context - first, a + context - first);
    let _ = writeln!(diff, "@@ -{},{} +{},{} @@", first + usize::from(count_old > 0), count_old, first + usize::from(count_new > 0), count_new);
    for (sigil, lines) in [(' ', &before[first..prefix]), ('-', &before[prefix..b]), ('+', &after[prefix..a]), (' ', &after[a..a + context])] {
        for line in lines {
            diff.push(sigil);
            diff.push_str(&line[..line.floor_char_boundary(line.len().min(DIFF_BYTES))]);
            if !line.ends_with('\n') { diff.push_str("\n\\ No newline at end of file\n"); }
            if diff.len() > DIFF_BYTES { return capped(&diff, DIFF_BYTES); }
        }
    }
    diff
}

#[derive(PartialEq)]
struct EditBase { relative: String, digest: Option<[u8; 32]> }
struct FileEdit { content: String, permissions: Option<fs::Permissions>, base: EditBase, diff: String }

fn prepare_edit_with(root: &Path, path: &Path, call: &NativeApiToolCall, scope: &PrivateScope) -> Result<FileEdit> {
    let args = &call.arguments;
    let exists = path.try_exists().map_err(err)?;
    let (mut old, mut perms) = (String::new(), None);
    if exists {
        let f = anchored::read_with(path, scope)?;
        perms = Some(f.metadata().map_err(err)?.permissions());
        f.take(8 * 1024 * 1024 + 1).read_to_string(&mut old).map_err(err)?;
        if old.len() > 8 * 1024 * 1024 { return Err("file too large to edit".into()); }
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
    let relative = path.strip_prefix(root).map_err(|_| "workspace path denied")?.to_string_lossy().into_owned();
    let diff = unified(&relative, &old, &new, exists);
    Ok(FileEdit {
        content: new,
        permissions: perms,
        base: EditBase { relative, digest: exists.then(|| <sha2::Sha256 as sha2::Digest>::digest(old.as_bytes()).into()) },
        diff,
    })
}

type Change = (String, String);
fn file_tool(root: &Path, call: &NativeApiToolCall, expected: Option<&EditBase>) -> Result<(Value, Option<Change>)> {
    let (args, name) = (&call.arguments, call.name.as_str());
    let given = if matches!(name, "write_file" | "edit_file" | "read_file") || args.get("path").is_some() {
        required(args, "path")?
    } else { "." };
    let scope = PrivateScope::collect();
    let path = scoped_with(root, given, name == "write_file", matches!(name, "edit_file" | "write_file"), &scope)?;
    let mut change = None;
    let value = match name {
        "read_file" => {
            let (start, end) = (number(args, "start_line", 1)?, number(args, "end_line", u64::MAX)?);
            if end < start { return Err("end_line precedes start_line".into()); }
            read_range(anchored::read_with(&path, &scope)?, start, end)?
        }
        "list_dir" => {
            let mut entries: Vec<_> = fs::read_dir(path).map_err(err)?.flatten().take(201)
                .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            let truncated = entries.len() > 200;
            entries.truncate(200);
            entries.sort();
            json!({"path": given, "entries": entries, "truncated": truncated})
        }
        "search_files" => search(root, path, required(args, "query")?, args.get("glob").map(|_| required(args, "glob")).transpose()?, &scope)?,
        "write_file" | "edit_file" => {
            let edit = prepare_edit_with(root, &path, call, &scope)?;
            if expected.is_some_and(|base| *base != edit.base) { return Err("file changed since approval preview".into()); }
            anchored::replace_with(root, &path, &edit.content, edit.permissions, &scope)?;
            let result = json!({"path": edit.base.relative, "bytes": edit.content.len()});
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
        if cfg!(not(target_os = "macos")) && base.starts_with(root) { base = Path::new("/dev/shm").canonicalize()?; }
        let path = base.join(format!("nocap-cmd-{}", uid()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let temp = Self(path);
        #[cfg(target_os = "macos")]
        for name in [SANDBOX_MARKER, SANDBOX_CONTROL] { fs::File::create_new(temp.0.join(name))?; }
        fs::create_dir(temp.0.join("home"))?;
        fs::create_dir(temp.0.join("tmp"))?;
        Ok(temp)
    }
}

impl Drop for CommandTemp {
    fn drop(&mut self) {
        // Restore traversal from top down on 0000 overlay workdirs without following symlinks.
        unsafe extern "C" { fn fchmodat(dir: i32, path: *const c_char, mode: Mode, flags: i32) -> i32; }
        #[cfg(target_os = "macos")]
        let (at_fdcwd, nofollow) = (-2, 0x20);
        #[cfg(not(target_os = "macos"))]
        let (at_fdcwd, nofollow) = (-100, 0x100);
        let mut dirs = vec![self.0.clone()];
        while let Some(dir) = dirs.pop() {
            if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) { continue; }
            let Ok(name) = CString::new(dir.as_os_str().as_encoded_bytes()) else { continue };
            if unsafe { fchmodat(at_fdcwd, name.as_ptr(), 0o700, nofollow) } != 0 { continue; }
            if let Ok(entries) = fs::read_dir(&dir) {
                dirs.extend(entries.flatten().filter_map(|e| e.file_type().ok()?.is_dir().then(|| e.path())));
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Installed toolchains that sandboxed commands may read but not change.
fn toolchains(home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/usr/local")];
    dirs.extend([
        ".cargo", ".rustup", ".bun", ".nvm", ".pyenv", ".local/bin", ".local/share/mise",
        ".local/share/fnm", ".local/share/uv", ".local/share/pnpm",
    ].map(|d| home.join(d)));
    // Never turn an external symlink into a broader toolchain grant.
    dirs.retain(|d| d.is_dir() && d.canonicalize().is_ok_and(|real| real == *d));
    dirs
}

/// The CLIs' search path without folders the sandbox hides: a program found there first would fail to start
/// instead of being looked for further on.
fn command_path(dirs: Vec<PathBuf>, toolchains: &[PathBuf]) -> std::ffi::OsString {
    const SYSTEM: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
    let readable = dirs.into_iter()
        .filter(|d| d.starts_with("/opt/homebrew") || toolchains.iter().any(|t| d.starts_with(t)));
    let mut path: Vec<PathBuf> = Vec::new();
    for dir in readable.chain(std::env::split_paths(SYSTEM)) {
        if !path.contains(&dir) { path.push(dir); }
    }
    std::env::join_paths(path).unwrap_or_else(|_| SYSTEM.into())
}

// Apply filesystem restrictions to every program started by the shell.
#[cfg(target_os = "macos")]
#[optimize(size)]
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
        cmd.arg("-D").arg(format!("{key}={}", path.to_str().ok_or("workspace path denied")?));
        Ok(())
    };
    for (k, p) in [("WORK", root.to_path_buf()), ("TMP", temp.to_path_buf()), ("MARKER", temp.join(SANDBOX_MARKER)), ("CONTROL", temp.join(SANDBOX_CONTROL))] {
        param(k, &p)?;
    }
    let home = dirs::home_dir().ok_or("workspace shell unavailable: missing home")?;
    let (mut profile, mut tool_denies) = (BASE.to_owned(), String::new());
    for (i, path) in toolchains(&home).iter().enumerate() {
        let key = format!("TOOLS{i}");
        param(&key, path)?;
        let _ = writeln!(tool_denies, "(deny file-write* (subpath (param \"{key}\")))");
        let _ = writeln!(profile, "(allow file-read* file-map-executable (subpath (param \"{key}\")))");
    }
    profile.push_str(&tool_denies);
    profile.push_str(DENIES);
    let private = private_directories();
    let (mut secret_files, mut seen_parents, mut visited, mut walk_overflow) = (Vec::new(), HashSet::new(), 0usize, false);
    let mut walk = vec![root.to_owned()];
    'scan: while let Some(dir) = walk.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 65_536 { walk_overflow = true; break 'scan; }
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name();
            if ft.is_symlink() || eq_ci(&name, b".git") { continue; }
            let path = entry.path();
            if secret_name(name.as_encoded_bytes()) && protected_with(&path, &private) {
                if seen_parents.insert(path.parent().unwrap_or(root).to_path_buf()) {
                    if secret_files.len() >= 32 { walk_overflow = true; break 'scan; }
                    secret_files.push(path);
                }
            } else if ft.is_dir() { walk.push(path); }
        }
    }
    if walk_overflow {
        // Fail closed on very large trees without exceeding Seatbelt argv limits.
        profile.push_str("(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex #\"/([Nn][Oo][Cc][Aa][Pp]|[Tt][Oo][Kk][Ee][Nn]-[Rr][Aa][Dd][Aa][Rr])(/|$)\")))\n");
    } else {
        for (i, path) in secret_files.iter().enumerate() {
            let key = format!("SECRET{i}");
            param(&key, path)?;
            let _ = writeln!(profile, "(deny file-write-unlink (path-ancestors (param \"{key}\")))");
        }
    }
    for (i, path) in private.iter().enumerate() {
        let key = format!("PRIVATE{i}");
        param(&key, path)?;
        let _ = writeln!(profile, "(deny file-read* file-write* (subpath (param \"{key}\")))\n(deny file-write-unlink (path-ancestors (param \"{key}\")))");
    }
    cmd.arg("-p").arg(profile);
    Ok(cmd)
}

#[cfg(not(target_os = "macos"))]
fn shell(root: &Path, temp: &Path) -> Result<Command> {
    linux_sandbox::command(root, temp, false)
}

// Keep shell writes in an overlay until its namespace exits; only fixed rsync touches the checkout.
#[cfg(any(test, not(target_os = "macos")))]
#[cfg_attr(all(test, target_os = "macos"), allow(dead_code))] // Also test the Linux mount plan on macOS.
pub(crate) mod linux_sandbox {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    fn validate_link(root: &Path, upper: &Path, rel: &Path) -> Result<()> {
        use std::path::Component;
        let denied = "workspace symlink target denied";
        let mut resolved = rel.parent().ok_or(denied)?.to_owned();
        let mut pending = fs::read_link(upper.join(rel)).map_err(err)?;
        let mut links = 1;
        loop {
            let (mut parts, mut follow) = (pending.components(), None);
            while let Some(part) = parts.next() {
                match part {
                    Component::CurDir => continue,
                    Component::ParentDir if resolved.pop() => continue,
                    Component::Normal(name) => resolved.push(name),
                    _ => return Err(denied.into()),
                }
                for base in [upper, root] {
                    let path = base.join(&resolved);
                    match path.symlink_metadata() {
                        Ok(meta) => {
                            if meta.is_symlink() {
                                let target = fs::read_link(path).map_err(err)?;
                                links += 1;
                                if links > 40 || target.is_absolute() { return Err(denied.into()); }
                                resolved.pop();
                                follow = Some(target.join(parts.as_path()));
                            }
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(err(e)),
                    }
                }
                if follow.is_some() { break; }
            }
            match follow { Some(path) => pending = path, None => return Ok(()) }
        }
    }

    pub(crate) fn changed_paths(root: &Path, upper: &Path) -> Result<Vec<u8>> {
        let private = private_directories();
        let mut changed = Vec::new();
        if fs::read_dir(upper).map_err(err)?.next().is_none() { return Ok(changed); }
        let mut push_nul = |p: &Path| { changed.extend_from_slice(p.as_os_str().as_bytes()); changed.push(0); };
        let mut protected_parents = HashSet::new();
        for (path, _) in masks_with_private(root, &private)? {
            protected_parents.extend(path.ancestors().skip(1).take_while(|p| *p != root).map(Path::to_owned));
        }
        let mut dirs = vec![(upper.to_owned(), false)];
        while let Some((dir, opaque_parent)) = dirs.pop() {
            for entry in fs::read_dir(&dir).map_err(err)? {
                let entry = entry.map_err(err)?;
                let path = entry.path();
                let rel = path.strip_prefix(upper).map_err(|_| "workspace path denied")?;
                let (destination, kind) = (root.join(rel), entry.file_type().map_err(err)?);
                let directory = kind.is_dir();
                if kind.is_symlink() { validate_link(root, upper, rel)?; }
                if git_write_denied(&destination) || protected_with(&destination, &private) || (!directory && protected_parents.contains(&destination)) {
                    return Err("workspace path denied".into());
                }
                push_nul(rel);
                if directory {
                    #[cfg(target_os = "linux")]
                    if overlay_attr(&path, c"user.overlay.redirect")? { return Err("workspace directory relocation denied".into()); }
                    #[cfg(target_os = "linux")]
                    let opaque = opaque_parent || overlay_attr(&path, c"user.overlay.opaque")?;
                    #[cfg(not(target_os = "linux"))]
                    let opaque = opaque_parent;
                    if opaque && destination.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                        if protected_parents.contains(&destination) { return Err("workspace directory relocation denied".into()); }
                        for old in fs::read_dir(&destination).map_err(err)? {
                            let name = old.map_err(err)?.file_name();
                            if path.join(&name).symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                                push_nul(&rel.join(name));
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
    fn overlay_attr(path: &Path, name: &CStr) -> Result<bool> {
        unsafe extern "C" { fn lgetxattr(path: *const c_char, name: *const c_char, value: *mut std::ffi::c_void, size: usize) -> isize; }
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| "invalid path")?;
        if unsafe { lgetxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) } >= 0 { return Ok(true); }
        let error = io::Error::last_os_error();
        match error.raw_os_error() { Some(61 | 95) => Ok(false), _ => Err(format!("xattr {}: {error}", name.display())) }
    }

    pub(crate) enum Mask { EmptyDir, EmptyFile, ReadOnly }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn mount_points(info: &[u8]) -> Result<HashSet<PathBuf>> {
        let mut points = HashSet::new();
        for line in info.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let mut field = line.split(|&b| b == b' ').nth(4).ok_or("invalid mountinfo")?;
            let mut path = Vec::new();
            while let Some((plain, escaped)) = field.split_once(|&b| b == b'\\') {
                let (code, rest) = escaped.split_first_chunk::<3>().ok_or("invalid mountinfo escape")?;
                path.extend_from_slice(plain);
                path.push(match code {
                    b"040" => b' ', b"011" => b'\t', b"012" => b'\n', b"134" => b'\\',
                    _ => return Err("invalid mountinfo escape".into()),
                });
                field = rest;
            }
            path.extend_from_slice(field);
            points.insert(PathBuf::from(std::ffi::OsString::from_vec(path)));
        }
        Ok(points)
    }

    fn masks_with_private(root: &Path, private: &[PathBuf]) -> Result<Vec<(PathBuf, Mask)>> {
        #[cfg(target_os = "linux")]
        let mounts = mount_points(&fs::read("/proc/self/mountinfo").map_err(err)?)?;
        #[cfg(not(target_os = "linux"))]
        let mounts = HashSet::new();
        masks_inner(root, &mounts, private)
    }
    pub(crate) fn masks_with_mounts(root: &Path, mounts: &HashSet<PathBuf>) -> Result<Vec<(PathBuf, Mask)>> {
        masks_inner(root, mounts, &private_directories())
    }

    fn masks_inner(root: &Path, mounts: &HashSet<PathBuf>, private: &[PathBuf]) -> Result<Vec<(PathBuf, Mask)>> {
        let mut masks = Vec::new();
        let mut add = |path, mask| -> Result<usize> {
            if masks.len() >= 512 { return Err("workspace shell unavailable: more than 512 sandbox masks required".into()); }
            masks.push((path, mask));
            Ok(masks.len() - 1)
        };
        let mut dirs = vec![(root.to_owned(), fs::metadata(root).map_err(err)?.dev(), None)];
        // Track workspace-wide inode link counts: mask only inodes with external links.
        let mut link_groups: HashMap<FileIdentity, (u64, Vec<usize>, Vec<PathBuf>)> = HashMap::new();
        while let Some((dir, parent_dev, in_git)) = dirs.pop() {
            let entries = fs::read_dir(&dir).and_then(|it| it.collect::<io::Result<Vec<_>>>()).map_err(err)?;
            if dir != root && entries.iter().any(|e| secret_name(e.file_name().as_encoded_bytes()) && protected_with(&e.path(), private)) {
                add(dir, Mask::EmptyDir)?;
                continue;
            }
            for entry in entries {
                let (path, name) = (entry.path(), entry.file_name());
                let (meta, git) = (path.symlink_metadata().map_err(err)?, eq_ci(&name, b".git"));
                if meta.dev() != parent_dev || mounts.contains(&path) || eq_ci(&name, b".nocap-worktrees") || protected_with(&path, private) {
                    if meta.is_symlink() { return Err("workspace shell unavailable: protected symlink".into()); }
                    add(path, if meta.is_dir() { Mask::EmptyDir } else { Mask::EmptyFile })?;
                    continue;
                }
                if git && meta.is_symlink() { return Err("workspace shell unavailable: git metadata symlink".into()); }
                let git_mask = if git && in_git.is_none() { Some(add(path.clone(), Mask::ReadOnly)?) } else { in_git };
                if meta.is_file() && meta.nlink() > 1 {
                    let g = link_groups.entry(identity(&meta)).or_insert_with(|| (meta.nlink(), Vec::new(), Vec::new()));
                    g.0 = g.0.saturating_sub(1);
                    if let Some(index) = git_mask { if !g.1.contains(&index) { g.1.push(index); } }
                    else { g.2.push(path.clone()); }
                }
                if meta.is_dir() { dirs.push((path, meta.dev(), git_mask)); }
            }
        }
        let mut git_to_hide = HashSet::new();
        for (remaining, git_indices, regular_paths) in link_groups.into_values() {
            if remaining == 0 { continue; }
            git_to_hide.extend(git_indices);
            for path in regular_paths { add(path, Mask::EmptyFile)?; }
        }
        drop(add);
        let mut hidden = HashSet::new();
        for index in git_to_hide {
            let (path, mask) = &mut masks[index];
            *mask = if path.symlink_metadata().map_err(err)?.is_dir() { Mask::EmptyDir } else { Mask::EmptyFile };
            hidden.insert(path.clone());
        }
        masks.retain(|(path, _)| !path.ancestors().skip(1).any(|p| hidden.contains(p)));
        Ok(masks)
    }

    #[optimize(size)]
    pub(crate) fn command(root: &Path, temp: &Path, publishing: bool) -> Result<Command> {
        if workspace(root.to_str())? != root { return Err("workspace_required".into()); }
        if temp.starts_with(root) { return Err("workspace shell unavailable: overlay storage must be outside the workspace".into()); }
        let (upper, staging) = (temp.join("upper"), temp.join(if publishing { "publish-work" } else { "shell-work" }));
        if !publishing { fs::create_dir(&upper).map_err(err)?; }
        fs::create_dir(&staging).map_err(err)?;
        let mut cmd = Command::new("/usr/bin/bwrap");
        cmd.args(["--die-with-parent", "--unshare-all", "--unshare-user", "--disable-userns", "--new-session", "--cap-drop", "ALL"]);
        for dir in ["/usr", "/bin", "/lib", "/lib64"] {
            if Path::new(dir).exists() { cmd.args(["--ro-bind", dir, dir]); }
        }
        cmd.args(["--dev", "/dev", "--proc", "/proc", "--overlay-src"]).arg(root).arg("--overlay").arg(&upper).arg(staging).arg("/work");
        for name in ["home", "tmp"] { cmd.arg("--bind").arg(temp.join(name)).arg(Path::new("/tmp").join(name)); }
        if publishing { cmd.arg("--bind").arg(root).arg("/dest").arg("--ro-bind").arg(temp.join("changes")).arg("/changes"); }
        let mut exclusions = Vec::new();
        for (path, mask) in masks_with_private(root, &private_directories())? {
            let rel = path.strip_prefix(root).map_err(|_| "workspace path denied")?;
            let dest = Path::new(if publishing { "/dest" } else { "/work" }).join(rel);
            match mask {
                Mask::EmptyDir => { cmd.arg("--tmpfs").arg(&dest).arg("--remount-ro").arg(dest); }
                Mask::EmptyFile => { cmd.arg("--ro-bind").arg("/dev/null").arg(dest); }
                Mask::ReadOnly => { cmd.arg("--ro-bind").arg(&path).arg(dest); }
            }
            if publishing {
                let mut pattern = vec![b'/'];
                for &b in rel.as_os_str().as_bytes() {
                    match b {
                        b'?' => pattern.extend_from_slice(b"[?]"), b'*' => pattern.extend_from_slice(b"[*]"),
                        b'[' => pattern.extend_from_slice(b"[[]"), b'\\' => pattern.extend_from_slice(b"[\\\\]"),
                        _ => pattern.push(b),
                    }
                }
                exclusions.push(std::ffi::OsString::from_vec(pattern));
            }
        }
        cmd.args(["--chdir", if publishing { "/" } else { "/work" }, "--"]);
        if publishing {
            cmd.args([
                "/usr/bin/rsync", "--dirs", "--links", "--safe-links", "--one-file-system", "--perms", "--times",
                "--checksum", "--force", "--delete-missing-args", "--from0", "--files-from=/changes", "--exclude=.[Gg][Ii][Tt]",
            ]);
            for excluded in exclusions { cmd.arg("--exclude").arg(excluded); }
            cmd.args(["--", "/work/", "/dest/"]);
        }
        Ok(cmd)
    }

    pub(super) async fn publish(root: PathBuf, temp: CommandTemp) -> Result<()> {
        tokio::task::spawn_blocking(move || -> Result<()> {
            let temp = &temp.0;
            let changes = changed_paths(&root, &temp.join("upper"))?;
            if changes.is_empty() { return Ok(()); }
            if !Path::new("/usr/bin/rsync").is_file() { return Err("workspace update unavailable: /usr/bin/rsync is required".into()); }
            fs::write(temp.join("changes"), changes).map_err(err)?;
            let status = command(&root, temp, true)?.into_std().env_clear().env("PATH", "/usr/bin:/bin")
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(err)?;
            if !status.success() { return Err(format!("workspace update failed ({status})")); }
            Ok(())
        }).await.map_err(err)?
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
        Self { pid, parent_reaped: false, #[cfg(target_os = "macos")] tag: darwin_processes::SandboxTag::new(temp) }
    }
}

unsafe extern "C" { fn kill(pid: i32, signal: i32) -> i32; }

#[cfg(target_os = "macos")]
mod darwin_processes {
    use super::*;
    use std::ffi::c_void;

    // sys/proc_info.h, PROC_PIDT_SHORTBSDINFO.
    #[repr(C)]
    #[derive(Default)]
    struct ShortBsdInfo {
        pid: u32, ppid: u32, pgid: u32, status: u32, comm: [u8; 16],
        flags: u32, uid: u32, gid: u32, ruid: u32, rgid: u32, svuid: u32, svgid: u32, reserved: u32,
    }
    unsafe extern "C" {
        fn proc_listallpids(buffer: *mut c_void, buffersize: i32) -> i32;
        fn proc_listchildpids(ppid: i32, buffer: *mut c_void, buffersize: i32) -> i32;
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, buffersize: i32) -> i32;
        fn sandbox_check(pid: i32, operation: *const c_char, filter_type: i32, ...) -> i32;
        static SANDBOX_CHECK_NO_REPORT: i32;
        fn getuid() -> u32;
    }

    fn pid_list(pids: &mut Vec<i32>, mut fill: impl FnMut(*mut c_void, i32) -> i32) -> usize {
        loop {
            let count = fill(pids.as_mut_ptr().cast(), size_of_val(pids.as_slice()) as i32);
            if count < pids.len() as i32 { return count.max(0) as usize; }
            pids.resize(pids.len() * 2, 0);
        }
    }

    pub(super) struct SandboxTag { marker: CString, control: CString }
    impl SandboxTag {
        pub(super) fn new(temp: &Path) -> Self {
            let path = |name| CString::new(temp.join(name).as_os_str().as_encoded_bytes()).expect("existing command temp path");
            Self { marker: path(SANDBOX_MARKER), control: path(SANDBOX_CONTROL) }
        }
        fn matches(&self, pid: i32, uid: u32) -> bool {
            if pid <= 1 || pid as u32 == std::process::id() { return false; }
            let (mut info, size) = (ShortBsdInfo::default(), size_of::<ShortBsdInfo>() as i32);
            unsafe {
                let path_filter = 1 | SANDBOX_CHECK_NO_REPORT;
                proc_pidinfo(pid, 13, 0, (&raw mut info).cast(), size) == size
                    && info.uid == uid && info.pid == pid as u32
                    && sandbox_check(pid, std::ptr::null(), 0) == 1
                    && sandbox_check(pid, c"file-read-data".as_ptr(), path_filter, self.control.as_ptr()) == 0
                    && sandbox_check(pid, c"file-read-data".as_ptr(), path_filter, self.marker.as_ptr()) == 1
            }
        }
        pub(super) fn terminate_workers(&self) {
            let uid = unsafe { getuid() };
            let (mut pids, mut stopped, deadline) = (vec![0i32; 1024], HashSet::new(), Instant::now() + Duration::from_secs(2));
            loop {
                let count = pid_list(&mut pids, |b, n| unsafe { proc_listallpids(b, n) });
                let mut found_new = false;
                for &pid in &pids[..count] {
                    if !stopped.contains(&pid) && self.matches(pid, uid) {
                        found_new = true;
                        unsafe { kill(pid, 17); } // SIGSTOP: freeze before it can fork further
                        stopped.insert(pid);
                    }
                }
                if !found_new || Instant::now() >= deadline { break; }
            }
            for pid in stopped { unsafe { kill(pid, 9); } }
        }
    }

    pub(super) fn kill_descendants(root: i32) {
        let (mut parents, mut descendants, mut children) = (vec![root], Vec::new(), vec![0i32; 32]);
        while let Some(parent) = parents.pop() {
            unsafe { kill(parent, 17); } // SIGSTOP before enumerating so parent cannot fork or reparent
            let count = pid_list(&mut children, |b, n| unsafe { proc_listchildpids(parent, b, n) });
            for &child in children[..count].iter().filter(|&&pid| pid > 0) {
                parents.push(child);
                descendants.push(child);
            }
        }
        for pid in descendants.into_iter().rev() { unsafe { kill(pid, 9); } }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if !self.parent_reaped {
            #[cfg(target_os = "macos")]
            darwin_processes::kill_descendants(self.pid);
        }
        unsafe { kill(-self.pid, 9); }
        #[cfg(target_os = "macos")]
        self.tag.terminate_workers();
    }
}

/// Keep incomplete UTF-8 independently for each pipe, including at EOF.
#[derive(Default)]
pub(crate) struct Utf8Stream(Vec<u8>);
impl Utf8Stream {
    #[optimize(speed)]
    pub(crate) fn decode(&mut self, bytes: &[u8]) -> String {
        if self.0.is_empty() {
            if bytes.is_empty() { return String::new(); }
            if let Ok(valid) = std::str::from_utf8(bytes) { return valid.to_owned(); }
        }
        self.0.extend_from_slice(bytes);
        let (mut text, mut rest) = (String::new(), self.0.as_slice());
        while let Err(e) = std::str::from_utf8(rest) {
            let (valid, tail) = rest.split_at(e.valid_up_to());
            text.push_str(std::str::from_utf8(valid).unwrap());
            if let Some(n) = e.error_len() {
                text.push(char::REPLACEMENT_CHARACTER);
                rest = &tail[n..];
            } else {
                if bytes.is_empty() { text.push(char::REPLACEMENT_CHARACTER); self.0.clear(); }
                else { self.0 = tail.to_vec(); }
                return text;
            }
        }
        text.push_str(std::str::from_utf8(rest).unwrap());
        self.0.clear();
        text
    }
}

struct CommandItem<'a> { turn: &'a Turn, item: ChatItem }
impl Drop for CommandItem<'_> {
    fn drop(&mut self) {
        if self.item.status.as_deref() == Some("in_progress") { self.item.status = Some("failed".into()); }
        self.turn.emit(Payload::ItemUpserted { item: self.item.clone() });
    }
}

async fn drop_blocking<T: Send + 'static>(slot: &mut Option<T>) {
    if let Some(v) = slot.take() { let _ = tokio::task::spawn_blocking(move || drop(v)).await; }
}

impl Turn {
    async fn command(&self, call: &NativeApiToolCall, stopped: &mut watch::Receiver<bool>) -> Result<Value> {
        let (line, secs) = (required(&call.arguments, "command")?, number(&call.arguments, "timeout_secs", 30)?.min(120));
        let mut i = item(uid(), Some(&self.id), ChatItemKind::Command, Value::Null);
        (i.role, i.tool_name, i.command, i.cwd, i.status) = (
            ChatRole::Tool, Some(call.name.clone()), Some(line.into()),
            Some(self.root.display().to_string()), Some("in_progress".into()),
        );
        self.emit(Payload::ItemUpserted { item: i.clone() });
        let mut record = CommandItem { turn: self, item: i };
        let i = &mut record.item;
        // Drop order if aborted: group -> child -> temp. Offload blocking drops off Tokio workers.
        let (mut temp_slot, mut child_slot, mut group_slot) = (None, None, None);
        let status: Result<_> = async {
            let root = self.root.clone();
            let prepare = tokio::task::spawn_blocking(move || -> Result<_> {
                if workspace(root.to_str())? != root { return Err("workspace_required".into()); }
                let temp = CommandTemp::new(&root).map_err(err)?;
                let mut cmd = shell(&root, &temp.0)?;
                let home = dirs::home_dir().unwrap_or_default();
                let tools = toolchains(&home);
                cmd.env_clear().env("PATH", command_path(cli_dirs(), &tools));
                // HOME is a scratch folder, where rustup would find no toolchain and cargo no downloaded crates.
                for (key, dir) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
                    let dir = home.join(dir);
                    if cfg!(target_os = "macos") && tools.contains(&dir) { cmd.env(key, dir); }
                }
                Ok((temp, cmd))
            });
            let (temp, mut cmd) = tokio::select! {
                biased;
                _ = stopped.changed() => return Err("interrupted".into()),
                prepared = prepare => prepared.map_err(err)??,
            };
            let scratch = if cfg!(target_os = "macos") { temp.0.as_path() } else { Path::new("/tmp") };
            cmd.args(["/bin/sh", "-c", line]).current_dir(&self.root)
                .env("HOME", scratch.join("home")).env("TMPDIR", scratch.join("tmp"))
                .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .kill_on_drop(true).process_group(0);
            temp_slot = Some(temp);
            let execute = async {
                let spawned = cmd.spawn().map_err(|e| format!("workspace shell unavailable: {e}"))?;
                let pid = spawned.id().ok_or("missing child pid")? as i32;
                let child = child_slot.insert(spawned);
                let group = group_slot.insert(ProcessGroup::new(pid, #[cfg(target_os = "macos")] &temp_slot.as_ref().unwrap().0));
                let (mut stdout, mut stderr) = (child.stdout.take().ok_or("missing stdout")?, child.stderr.take().ok_or("missing stderr")?);
                let (mut out, mut err_buf, mut out_open, mut err_open) = (vec![0u8; OUTPUT_BYTES], vec![0u8; OUTPUT_BYTES], true, true);
                let (mut out_utf8, mut err_utf8) = (Utf8Stream::default(), Utf8Stream::default());
                while out_open || err_open {
                    let room = OUTPUT_BYTES.saturating_sub(i.text.len());
                    let decoded = tokio::select! {
                        n = stdout.read(&mut out), if out_open => {
                            let n = n.map_err(err)?; out_open = n > 0;
                            if room > 0 { out_utf8.decode(&out[..n]) } else { String::new() }
                        }
                        n = stderr.read(&mut err_buf), if err_open => {
                            let n = n.map_err(err)?; err_open = n > 0;
                            if room > 0 { err_utf8.decode(&err_buf[..n]) } else { String::new() }
                        }
                    };
                    if room > 0 && !decoded.is_empty() {
                        let delta = &decoded[..decoded.floor_char_boundary(room.min(decoded.len()))];
                        i.text.push_str(delta);
                        self.emit(Payload::CommandOutputDelta { item_id: i.id.clone(), delta: delta.into() });
                    }
                }
                let status = child.wait().await.map_err(err)?;
                group.parent_reaped = true;
                Ok::<_, String>(status)
            };
            tokio::select! {
                biased;
                _ = stopped.changed() => Err("interrupted".into()),
                result = timeout(Duration::from_secs(secs), execute) =>
                    result.map_err(|_| "command timed out".to_owned()).and_then(|r| r),
            }
        }.await;
        drop_blocking(&mut group_slot).await;
        drop(child_slot.take());
        #[cfg(not(target_os = "macos"))]
        let status = match status {
            Ok(s) => linux_sandbox::publish(self.root.clone(), temp_slot.take().unwrap()).await.map(|()| s),
            Err(e) => Err(e),
        };
        drop_blocking(&mut temp_slot).await;
        i.status = Some(if status.as_ref().is_ok_and(|s| s.success()) { "completed" } else { "failed" }.into());
        Ok(match status {
            Ok(s) => json!({"exit_code": s.code(), "output": i.text}),
            Err(e) => json!({"error": e, "output": i.text}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_pattern_debug_uses_field_with_and_cstr_display() {
        let pat = GlobPattern::new("**/*.rs");
        let dbg = format!("{pat:?}");
        assert!(dbg.contains("GlobPattern"));
        assert!(dbg.contains("has_slash: true"));
        assert!(dbg.contains("**/*.rs"));
        assert!(dbg.contains("*.rs"));
        assert!(pat.matches(Path::new("src/remote/auth.rs")));
        assert!(pat.matches(Path::new("main.rs")));
        assert!(!pat.matches(Path::new("Cargo.toml")));
    }

    #[test]
    fn mount_points_decode_each_escape_once_and_refuse_unknown_ones() {
        let mounted = |path: &str| linux_sandbox::mount_points(format!("42 41 1:1 / {path} rw - ext4 fixture rw\n").as_bytes());
        assert_eq!(mounted("/plain").unwrap(), HashSet::from(["/plain".into()]));
        assert_eq!(mounted(r"/a\040b\011\012c\134040/end").unwrap(), HashSet::from(["/a b\t\nc\\040/end".into()]));
        for path in [r"/unknown\041", r"/short\04", r"/bare\"] { assert!(mounted(path).is_err(), "{path}"); }
    }

    #[test]
    fn command_path_lists_readable_toolchains_once_before_the_system() {
        let tools = ["/home/u/.cargo", "/home/u/.bun", "/usr/local"].map(PathBuf::from);
        let dirs = ["/home/u/.bun/bin", "/home/u/.npm-global/bin", "/home/u/.cargo/bin", "/usr/bin", "/opt/homebrew/bin", "/home/u/.bun/bin", "/home/u/.cargo-other/bin"];
        assert_eq!(
            command_path(dirs.map(PathBuf::from).to_vec(), &tools),
            "/home/u/.bun/bin:/home/u/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn toolchains_skip_missing_and_symlinked_folders() {
        let home = std::env::temp_dir().canonicalize().unwrap().join(format!("nocap-tools-{}", uid()));
        fs::create_dir_all(home.join(".cargo/bin")).unwrap();
        fs::create_dir_all(home.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(home.join("elsewhere"), home.join(".bun")).unwrap();
        let mut found = toolchains(&home);
        found.retain(|d| d.starts_with(&home));
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(found, [home.join(".cargo")]);
    }

    #[test]
    fn lookups_have_a_card_with_their_subject_and_outcome() {
        let card = |name: &str, arguments, error| lookup_item(&NativeApiToolCall { call_id: "c".into(), name: name.into(), arguments }, "turn", error);
        for (name, args, title) in [
            ("read_file", json!({"path": "src/main.rs"}), "src/main.rs"),
            ("list_dir", json!({}), "."),
            ("search_files", json!({"query": "needle", "path": "src"}), "needle"),
        ] {
            let i = card(name, args.clone(), None).unwrap();
            assert_eq!((i.kind, i.role, i.turn_id.as_deref()), (ChatItemKind::ToolCall, ChatRole::Tool, Some("turn")));
            assert_eq!((i.tool_name.as_deref(), i.title.as_deref(), i.status.as_deref()), (Some(name), Some(title), Some("completed")));
            assert_eq!(i.text, args.to_string());
        }
        let denied = card("read_file", json!({"path": "../x"}), Some("workspace path denied")).unwrap();
        assert_eq!((denied.status.as_deref(), denied.text.as_str()), (Some("failed"), "{\"path\":\"../x\"}\n\nworkspace path denied"));
        for name in ["write_file", "edit_file", "run_command"] { assert!(card(name, json!({}), None).is_none()); }
    }

    /// One tool round in each provider's own format.
    fn tool_round(openai: bool, n: usize, args: &str, output: &str) -> Vec<Value> {
        let id = format!("call-{n}");
        if openai {
            vec![
                json!({"type": "reasoning", "id": format!("rs-{n}"), "encrypted_content": "sealed"}),
                json!({"type": "message", "id": format!("msg-{n}"), "role": "assistant", "content": [{"type": "output_text", "text": "looking"}]}),
                json!({"type": "function_call", "call_id": id, "name": "t", "arguments": args}),
                json!({"type": "function_call_output", "call_id": id, "output": json!({"content": output}).to_string()}),
            ]
        } else {
            vec![
                json!({"role": "model", "parts": [{"functionCall": {"id": id, "name": "t", "args": {"content": args}}, "thoughtSignature": "sealed"}]}),
                json!({"role": "user", "parts": [{"functionResponse": {"id": id, "name": "t", "response": {"content": output}}}]}),
            ]
        }
    }
    fn conversation(openai: bool, rounds: usize, args: &str, output: &str) -> (Vec<Value>, usize) {
        let provider = if openai { Provider::Codex } else { Provider::Antigravity };
        let (mut history, mut fresh) = (vec![message(provider, true, "the request")], 0);
        for n in 0..rounds { fresh = history.len(); history.extend(tool_round(openai, n, args, output)); }
        (history, fresh)
    }
    fn total(history: &[Value]) -> usize { history.iter().map(context_bytes).sum() }

    #[test]
    fn a_long_history_loses_its_oldest_tool_output_first() {
        for openai in [true, false] {
            let (small, fresh) = conversation(openai, 5, "{}", &"x".repeat(30_000));
            let mut kept = small.clone();
            compact_history(&mut kept, fresh);
            assert_eq!(kept, small, "below the limit nothing changes");

            let (before, fresh) = conversation(openai, 10, "{}", &"x".repeat(30_000));
            let mut after = before.clone();
            compact_history(&mut after, fresh);
            assert!(total(&after) <= HISTORY_TARGET);
            assert_eq!((after.len(), &after[0], &after[fresh..]), (before.len(), &before[0], &before[fresh..]));
            let shortened: Vec<_> = after.iter().filter(|m| is_tool_output(m)).map(|m| m.to_string().contains(OMITTED)).collect();
            assert!(shortened[0] && shortened.is_sorted_by(|a, b| a >= b), "{shortened:?}");
            for (old, new) in before.iter().zip(&after).filter(|(m, _)| !is_tool_output(m)) { assert_eq!(old, new); }

            // The newest results stay whole even when they alone are over the limit.
            let (mut huge, fresh) = conversation(openai, 2, "{}", &"x".repeat(200_000));
            let newest = huge[fresh..].to_vec();
            compact_history(&mut huge, fresh);
            assert_eq!(huge[fresh..], newest);
        }
    }

    #[test]
    fn large_calls_are_dropped_together_with_their_results() {
        for openai in [true, false] {
            let (before, fresh) = conversation(openai, 10, &"x".repeat(30_000), "ok");
            let mut after = before.clone();
            compact_history(&mut after, fresh);
            assert!(after.len() < before.len() && total(&after) <= HISTORY_BYTES);
            assert_eq!(after[0], before[0]);
            assert!(after.ends_with(&before[fresh..]));
            let ids = |call: &str, result: &str| -> Vec<String> {
                after.iter().flat_map(|m| if openai { vec![m] } else { array(&m["parts"]).collect() }).filter_map(|m| {
                    if openai { (m["type"] == call).then(|| m["call_id"].as_str().unwrap().to_owned()) }
                    else { m.get(result)?["id"].as_str().map(str::to_owned) }
                }).collect()
            };
            assert_eq!(ids("function_call", "functionCall"), ids("function_call_output", "functionResponse"));
            if openai {
                assert_eq!(after.iter().filter(|m| m["type"] == "message").count(), 10, "what the model said stays");
                assert!(after[1]["type"] == "message" && after[1].get("id").is_none());
            }
        }
    }

    #[test]
    fn attached_media_does_not_count_towards_the_history_limit() {
        let data = "A".repeat(HISTORY_BYTES * 2);
        for media in [
            json!({"role": "user", "content": [{"type": "input_image", "image_url": data}, {"type": "input_file", "file_data": data}]}),
            json!({"role": "user", "parts": [{"inlineData": {"mimeType": "image/png", "data": data}}]}),
        ] {
            assert!(context_bytes(&media) < 200);
        }
    }
}
