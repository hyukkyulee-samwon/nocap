use crate::sessions::{clean_content_piece, extract_content_text, short_activity_path, unquote_json_str};
use chat_protocol::{ChatItem, ChatItemKind, ChatRole, PlanStep};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;

pub(crate) const NATIVE_RICH_ITEMS_CAP: usize = 300;
pub(crate) const NATIVE_MESSAGE_MAX_CHARS: usize = 64_000;
pub(crate) const NATIVE_TOOL_OUTPUT_MAX_CHARS: usize = 4_000;
pub(crate) const NATIVE_DIFF_MAX_CHARS: usize = 12_000;
pub(crate) const NATIVE_REASONING_MAX_CHARS: usize = 16_000;

/// Longest possible UTF-8 encoding of a diff that still fits `NATIVE_DIFF_MAX_CHARS`;
/// anything longer is guaranteed to be clipped, so building more of it is wasted work.
const NATIVE_DIFF_MAX_BYTES: usize = NATIVE_DIFF_MAX_CHARS * 4;

fn clip_end(text: &str, max_chars: usize) -> Option<usize> {
    if text.len() <= max_chars {
        return None;
    }
    text.char_indices().nth(max_chars).map(|(end, _)| end)
}

pub(crate) fn clip_chars(text: &str, max_chars: usize) -> String {
    match clip_end(text, max_chars) {
        Some(end) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

pub(crate) fn clip_string(text: String, max_chars: usize) -> String {
    match clip_end(&text, max_chars) {
        Some(end) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn is_active_status(status: Option<&str>) -> bool {
    let Some(raw) = status else { return false };
    let raw = raw.trim();
    ["inprogress", "running", "active"].iter().any(|target| {
        raw.bytes()
            .filter(|b| !matches!(b, b'-' | b'_' | b' '))
            .map(|b| b.to_ascii_lowercase())
            .eq(target.bytes())
    })
}

fn normalize_plan_status(raw: Option<&str>) -> String {
    let s = raw.unwrap_or("pending").trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match s.as_str() {
        "done" | "complete" | "completed" | "success" | "succeeded" => "completed".into(),
        "in_progress" | "inprogress" | "running" | "active" | "started" => "in_progress".into(),
        "failed" | "error" | "errored" => "failed".into(),
        "skipped" | "cancelled" | "canceled" => "skipped".into(),
        _ => "pending".into(),
    }
}

/// Finalizes lingering in-progress steps and plan statuses when a native session is no longer live.
pub(crate) fn finalize_items_for_state(
    items: &mut [ChatItem],
    latest_plan: &mut [PlanStep],
    is_live: bool,
    turn_completed: bool,
) {
    if is_live {
        return;
    }
    let item_status = if turn_completed { "completed" } else { "stopped" };
    let plan_status = if turn_completed { "completed" } else { "pending" };
    for item in items.iter_mut() {
        if is_active_status(item.status.as_deref()) {
            item.status = Some(item_status.to_owned());
        }
        for step in &mut item.plan_steps {
            if is_active_status(Some(&step.status)) {
                step.status = plan_status.to_owned();
            }
        }
    }
    for step in latest_plan.iter_mut() {
        if is_active_status(Some(&step.status)) {
            step.status = plan_status.to_owned();
        }
    }
}

fn parse_maybe_json_value(v: &Value) -> Cow<'_, Value> {
    if let Some(raw) = v.as_str() {
        let t = raw.trim();
        if (t.starts_with('[') || t.starts_with('{') || t.starts_with('"'))
            && let Ok(parsed) = serde_json::from_str::<Value>(t)
        {
            return Cow::Owned(parsed);
        }
    }
    Cow::Borrowed(v)
}

fn ag_arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(unquote_json_str)
}

/// Like [`ag_arg_str`] but keeps surrounding whitespace, which is significant in edited file content.
fn ag_arg_content(args: &Value, key: &str) -> Option<String> {
    let raw = args.get(key)?.as_str()?;
    let text = if raw.trim_start().starts_with('"') {
        serde_json::from_str::<String>(raw.trim()).unwrap_or_else(|_| raw.to_owned())
    } else {
        raw.to_owned()
    };
    (!text.is_empty()).then_some(text)
}

/// The (old, new) pairs of an Antigravity edit call: its list of chunks, which can come as JSON text, or else the
/// call's own fields. A chunk without a replacement deletes its target.
fn ag_edits(args: &Value) -> Vec<(String, String)> {
    let edit = |v: &Value| {
        let text = |keys: &[&str]| keys.iter().find_map(|key| ag_arg_content(v, key)).unwrap_or_default();
        (text(&["Target", "TargetContent"]), text(&["Replacement", "ReplacementContent", "Content", "CodeContent"]))
    };
    for key in ["ReplacementChunks", "Edits"] {
        let list = args.get(key).map(parse_maybe_json_value);
        if let Some(chunks) = list.as_deref().and_then(Value::as_array).filter(|c| !c.is_empty()) {
            return chunks.iter().map(|c| edit(&parse_maybe_json_value(c))).collect();
        }
    }
    vec![edit(args)]
}

fn ag_arg_num(args: &Value, key: &str) -> Option<u64> {
    match args.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().trim_matches('"').parse::<u64>().ok(),
        _ => None,
    }
}

fn compact_params(obj: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    let Some(map) = obj.as_object() else { return Value::Object(out) };
    for &k in keys {
        let Some(v) = map.get(k) else { continue };
        if let Some(s) = unquote_json_str(v) {
            out.insert(k.to_owned(), Value::String(clip_string(s, 400)));
        } else if let Some(n) = v.as_u64() {
            out.insert(k.to_owned(), Value::Number(n.into()));
        } else if let Some(b) = v.as_bool() {
            out.insert(k.to_owned(), Value::Bool(b));
        } else if let Some(arr) = v.as_array()
            && k == "command"
        {
            let joined = arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
            if !joined.is_empty() {
                out.insert(k.to_owned(), Value::String(clip_string(joined, 400)));
            }
        }
    }
    Value::Object(out)
}

fn compact_subagent_tool_use_result(tur: &Value) -> Option<Map<String, Value>> {
    let map = tur.as_object()?;
    let mut out = Map::new();
    for key in ["totalToolUseCount", "totalTokens", "totalDurationMs"] {
        if let Some(v) = map.get(key) {
            if v.is_number() {
                out.insert(key.to_owned(), v.clone());
            } else if let Some(n) = v.as_str().and_then(|s| s.trim().parse::<u64>().ok()) {
                out.insert(key.to_owned(), Value::Number(n.into()));
            }
        }
    }
    if let Some(status) = map.get("status").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        out.insert("status".into(), Value::String(clip_chars(status, 120)));
    }
    if !out.is_empty() && let Some(is_async) = map.get("isAsync").and_then(Value::as_bool) {
        out.insert("isAsync".into(), Value::Bool(is_async));
    }
    (!out.is_empty()).then_some(out)
}

#[optimize(speed)]
fn append_hunk(out: &mut String, old: &str, new: &str) {
    fn body(s: &str) -> Option<&str> {
        (!s.is_empty()).then(|| s.trim_suffix('\n'))
    }
    fn line_count(body: Option<&str>) -> usize {
        body.map_or(0, |b| b.bytes().filter(|&c| c == b'\n').count() + 1)
    }
    if old == new {
        return;
    }
    let removed = body(old);
    let added = body(new);
    let from = usize::from(removed.is_some());
    let to = usize::from(added.is_some());
    let _ = write!(out, "\n@@ -{from},{} +{to},{} @@", line_count(removed), line_count(added));
    // Snippet edits usually omit the final newline on both sides, so it only means something when the sides differ.
    let eof_newline_differs = !old.is_empty() && !new.is_empty() && old.ends_with('\n') != new.ends_with('\n');
    for (prefix, raw, body) in [('-', old, removed), ('+', new, added)] {
        let Some(body) = body else { continue };
        for line in body.split('\n') {
            if out.len() > NATIVE_DIFF_MAX_BYTES {
                return;
            }
            out.push('\n');
            out.push(prefix);
            out.push_str(line);
        }
        if eof_newline_differs && !raw.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file");
        }
    }
}

fn build_unified_diff<S: AsRef<str>>(path: &str, edits: impl IntoIterator<Item = (S, S)>) -> Option<String> {
    if path.trim().is_empty() {
        return None;
    }
    let mut out = format!("--- {path}\n+++ {path}");
    let header_len = out.len();
    for (old, new) in edits {
        append_hunk(&mut out, old.as_ref(), new.as_ref());
    }
    (out.len() > header_len).then(|| clip_string(out, NATIVE_DIFF_MAX_CHARS))
}

fn build_claude_structured_patch(result: &Value) -> Option<String> {
    let path = result.get("filePath").and_then(Value::as_str).filter(|s| !s.trim().is_empty())?;
    let hunks = result.get("structuredPatch").and_then(Value::as_array)?;
    let mut out = format!("--- {path}\n+++ {path}");
    let header_len = out.len();
    'hunks: for h in hunks {
        let Some(lines) = h.get("lines").and_then(Value::as_array) else { continue };
        let os = h.get("oldStart").and_then(Value::as_u64).unwrap_or(1);
        let ol = h.get("oldLines").and_then(Value::as_u64).unwrap_or(0);
        let ns = h.get("newStart").and_then(Value::as_u64).unwrap_or(1);
        let nl = h.get("newLines").and_then(Value::as_u64).unwrap_or(0);
        let _ = write!(out, "\n@@ -{os},{ol} +{ns},{nl} @@");
        for s in lines.iter().filter_map(Value::as_str) {
            if out.len() > NATIVE_DIFF_MAX_BYTES {
                break 'hunks;
            }
            out.push('\n');
            out.push_str(s);
        }
    }
    (out.len() > header_len).then(|| clip_string(out, NATIVE_DIFF_MAX_CHARS))
}

#[optimize(speed)]
fn codex_patch_to_unified_diff(raw: &str) -> (Option<String>, Vec<String>) {
    let mut out: Vec<Cow<'_, str>> = Vec::new();
    let mut files = Vec::new();
    let mut saw_header = false;
    for line in raw.lines() {
        if line == "*** Begin Patch" || line == "*** End Patch" || line == "*** End of File" {
            continue;
        }
        if let Some(p) = line.strip_prefix("*** Update File: ") {
            let p = p.trim();
            if !p.is_empty() {
                files.push(p.to_owned());
                out.push(format!("--- {p}").into());
                out.push(format!("+++ {p}").into());
                saw_header = true;
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("*** Add File: ") {
            let p = p.trim();
            if !p.is_empty() {
                files.push(p.to_owned());
                out.push("--- /dev/null".into());
                out.push(format!("+++ {p}").into());
                saw_header = true;
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("*** Delete File: ") {
            let p = p.trim();
            if !p.is_empty() {
                files.push(p.to_owned());
                out.push(format!("--- {p}").into());
                out.push("+++ /dev/null".into());
                saw_header = true;
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("*** Move to: ") {
            let p = p.trim();
            if !p.is_empty() {
                if let Some(last) = out.last_mut().filter(|l| l.starts_with("+++ ")) {
                    *last = format!("+++ {p}").into();
                }
                files.push(p.to_owned());
            }
            continue;
        }
        if line.starts_with("@@") {
            if line.trim() == "@@" || !line.contains("@@ -") {
                out.push("@@".into());
            } else {
                out.push(line.into());
            }
            continue;
        }
        if saw_header || line.starts_with('+') || line.starts_with('-') || line.starts_with(' ') {
            out.push(line.into());
        }
    }
    let diff = (!out.is_empty()).then(|| clip_string(out.join("\n"), NATIVE_DIFF_MAX_CHARS));
    (diff, files)
}

// Keep literals intact so calls in strings or comments aren't mistaken for commands.
fn program_tokens(mut src: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    while !src.is_empty() {
        src = src.trim_start();
        let Some(first) = src.chars().next() else { break };
        if let Some(rest) = src.strip_prefix("//") {
            src = rest.split_once('\n').map_or("", |(_, tail)| tail);
            continue;
        }
        if let Some(rest) = src.strip_prefix("/*") {
            src = rest.split_once("*/").map_or("", |(_, tail)| tail);
            continue;
        }
        let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
        let mut end = first.len_utf8();
        if matches!(first, '"' | '\'' | '`') {
            let mut chars = src.char_indices().skip(1);
            loop {
                let Some((at, ch)) = chars.next() else { return tokens };
                if ch == first { end = at + 1; break; }
                if ch == '\\' { chars.next(); }
            }
        } else if ident(first) {
            end = src.find(|c| !ident(c)).unwrap_or(src.len());
        }
        tokens.push(&src[..end]);
        src = &src[end..];
    }
    tokens
}

fn program_literal(token: &str) -> Option<String> {
    let quote = token.chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') { return None; }
    if quote == '"' { return serde_json::from_str(token).ok(); }
    let inner = token.strip_prefix(quote)?.strip_suffix(quote)?;
    if quote == '`' && inner.contains("${") { return None; }
    let mut json = String::from("\"");
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                c @ ('\'' | '`' | '$') => json.push(c),
                c => { json.push('\\'); json.push(c); }
            },
            '"' => json.push_str("\\\""),
            '\n' if quote == '`' => json.push_str("\\n"),
            '\r' if quote == '`' => json.push_str("\\r"),
            '\t' => json.push_str("\\t"),
            c => json.push(c),
        }
    }
    json.push('"');
    serde_json::from_str(&json).ok()
}

fn command_literal(args: &[&str]) -> Option<String> {
    if *args.first()? != "{" { return None; }
    let mut depth = 0usize;
    let mut cmd = None;
    for (at, &token) in args.iter().enumerate() {
        match token {
            "{" | "(" | "[" => depth += 1,
            "}" if depth == 1 => return cmd,
            "}" | ")" | "]" => depth = depth.checked_sub(1)?,
            "cmd" | "'cmd'" | "\"cmd\"" if depth == 1 && matches!(args.get(at - 1).copied(), Some("{" | ",")) => {
                if cmd.is_some() || args.get(at + 1) != Some(&":") || !matches!(args.get(at + 3).copied(), Some("," | "}")) { return None; }
                cmd = Some(program_literal(args.get(at + 2)?)?);
            }
            "." if depth == 1 && args.get(at + 1) == Some(&".") => return None,
            _ => {}
        }
    }
    None
}

fn exec_program(src: &str) -> (Option<String>, Option<String>) {
    let tokens = program_tokens(src);
    let patches: Vec<_> = tokens.iter().filter(|s| s.contains("*** End Patch"))
        .filter_map(|s| program_literal(s))
        .filter(|s| s.starts_with("*** Begin Patch") && s.trim_end().ends_with("*** End Patch")).collect();
    let patch = (!patches.is_empty()).then(|| patches.join("\n"));
    let mut calls = tokens.windows(4).enumerate().filter(|(_, w)| *w == ["tools", ".", "exec_command", "("]);
    let command = calls.next().map(|(at, _)| {
        if calls.next().is_none() && let Some(cmd) = command_literal(&tokens[at + 4..]) { return cmd; }
        src.to_owned()
    });
    (command, patch)
}

fn value_to_output_text(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return None;
            }
            // Codex often wraps command output inside a JSON string like {"output": "...", "metadata": {"exit_code": 0}}
            if t.starts_with('{')
                && let Ok(obj) = serde_json::from_str::<Value>(t)
                && let Some(inner) = obj.get("output").and_then(Value::as_str)
            {
                let inner_t = inner.trim();
                return (!inner_t.is_empty()).then(|| inner_t.to_owned());
            }
            Some(t.to_owned())
        }
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for item in arr {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    let t = t.trim();
                    if !t.is_empty() {
                        parts.push(t.to_owned());
                    }
                } else if let Some(s) = item.as_str() {
                    let s = s.trim();
                    if !s.is_empty() {
                        parts.push(s.to_owned());
                    }
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(map) => {
            let stdout = map.get("stdout").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let stderr = map.get("stderr").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            if stdout.is_some() || stderr.is_some() {
                let mut parts = Vec::new();
                if let Some(s) = stdout { parts.push(s); }
                if let Some(s) = stderr { parts.push(s); }
                return Some(parts.join("\n"));
            }
            for k in ["output", "content", "text", "result", "error", "message"] {
                if let Some(s) = map.get(k).and_then(value_to_output_text) {
                    return Some(s);
                }
            }
            None
        }
        _ => None,
    }
}

/// Returns whether a Codex tool call failed together with its display text, decoding wrapped JSON output once.
fn codex_output_outcome(val: &Value) -> (bool, Option<String>) {
    let exit_failed = |obj: &Value| obj.pointer("/metadata/exit_code")
        .and_then(Value::as_i64).is_some_and(|code| code != 0);
    let Some(raw) = val.as_str() else { return (exit_failed(val), value_to_output_text(val)) };
    let text = raw.trim();
    if text.starts_with('{') && let Ok(obj) = serde_json::from_str::<Value>(text) {
        let shown = obj.get("output").and_then(Value::as_str).map_or(text, str::trim);
        return (exit_failed(&obj), (!shown.is_empty()).then(|| shown.to_owned()));
    }
    let failed = text.lines().take(3).any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.strip_prefix("process exited with code ")
            .or_else(|| line.strip_prefix("command exited with code "))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|code| code.parse::<i64>().ok())
            .is_some_and(|code| code != 0)
    });
    (failed, (!text.is_empty()).then(|| text.to_owned()))
}

/// Recognizes, from the canonical rollout prefix alone, rows that `observe_codex_line` never renders
/// (token counts, exec events, compacted history, ...). Any other layout falls back to a full parse.
#[inline]
#[optimize(speed)]
fn codex_line_is_unrendered(line: &str) -> bool {
    let Some((kind, rest)) = line
        .strip_prefix("{\"timestamp\":\"")
        .and_then(|rest| rest.split_once('"'))
        .and_then(|(_, rest)| rest.strip_prefix(",\"type\":\""))
        .and_then(|rest| rest.split_once('"'))
    else {
        return false;
    };
    if !matches!(kind, "event_msg" | "response_item") {
        return true;
    }
    let Some((ptype, payload)) = rest
        .strip_prefix(",\"payload\":{\"type\":\"")
        .and_then(|rest| rest.split_once('"'))
    else {
        return false;
    };
    if (kind, ptype) == ("event_msg", "item_completed") {
        return !payload.contains("\"ImageView\"") && !payload.contains("\"imageView\"");
    }
    !matches!(
        (kind, ptype),
        ("event_msg", "user_message" | "agent_message" | "agent_reasoning" | "task_complete" | "turn_aborted")
            | (
                "response_item",
                "message" | "reasoning" | "function_call" | "custom_tool_call" | "local_shell_call"
                    | "web_search_call" | "function_call_output" | "custom_tool_call_output"
            )
    )
}

fn codex_image_tool(name: &str) -> bool {
    matches!(name, "view_image" | "image_view" | "viewImage" | "imageView")
}

pub(crate) fn codex_image_argument(payload: &Value) -> Option<String> {
    if !codex_image_tool(payload["name"].as_str()?.trim()) { return None; }
    let args = parse_maybe_json_value(&payload["arguments"]);
    let raw = args["path"].as_str().or_else(|| args["file_path"].as_str())?;
    Some(codex_image_path(raw)?.into_owned())
}

/// Rollouts may store a local file URL. Decode exactly once, leaving
/// percent sequences in raw filesystem paths alone.
pub(crate) fn codex_image_path(raw: &str) -> Option<Cow<'_, str>> {
    let path = if let Some(url) = raw.strip_prefix("file://") {
        if !url.starts_with('/') || url.len() > 3 * 4096 || url.contains(['?', '#']) { return None; }
        percent_encoding::percent_decode_str(url).decode_utf8().ok()?
    } else { Cow::Borrowed(raw) };
    if !path.starts_with('/') || path.starts_with("//") || path.len() > 4096 || path.chars().any(char::is_control)
        || path.contains('\\') || path.split('/').any(|s| matches!(s, "." | "..")) { return None; }
    Some(path)
}

fn parse_plan_steps(val: &Value) -> Vec<PlanStep> {
    let parsed = parse_maybe_json_value(val);
    let Some(arr) = parsed.as_array() else { return Vec::new() };
    arr.iter()
        .filter_map(|entry| {
            let step = entry
                .get("title")
                .or_else(|| entry.get("step"))
                .or_else(|| entry.get("content"))
                .and_then(unquote_json_str)?;
            let status = normalize_plan_status(
                entry.get("status").and_then(unquote_json_str).as_deref(),
            );
            Some(PlanStep { step: clip_string(step, 240), status })
        })
        .collect()
}

#[derive(Clone)]
enum PendingAgCall {
    /// The cards one call opened. Only a call that starts several subagents has more than one.
    Items(Vec<String>),
    Ignored,
}

pub(crate) struct RichItemAcc {
    session_id: String,
    fallback_ts: String,
    messages_only: bool,
    items: Vec<ChatItem>,
    latest_plan: Vec<PlanStep>,
    next_seq: usize,
    turn_idx: usize,
    pending_ag_calls: VecDeque<PendingAgCall>,
    tool_id_map: HashMap<String, String>,
    last_assistant_text: Option<String>,
}

impl RichItemAcc {
    pub(crate) fn new(session_id: String, fallback_ts: String) -> Self {
        Self {
            session_id,
            fallback_ts,
            messages_only: false,
            items: Vec::with_capacity(64),
            latest_plan: Vec::new(),
            next_seq: 0,
            turn_idx: 0,
            pending_ag_calls: VecDeque::new(),
            tool_id_map: HashMap::new(),
            last_assistant_text: None,
        }
    }

    pub(crate) fn messages_only(mut self, enabled: bool) -> Self {
        self.messages_only = enabled;
        self
    }

    fn next_id(&mut self) -> String {
        let seq = self.next_seq;
        self.next_seq += 1;
        format!("{}-r-{seq}", self.session_id)
    }

    fn current_turn_id(&self) -> String {
        format!("turn-{}", self.turn_idx)
    }

    fn ts_or(&self, raw: Option<&str>) -> String {
        raw.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| self.fallback_ts.clone())
    }

    fn finalize_earlier_in_progress(&mut self) {
        if self.messages_only { return; }
        for item in &mut self.items {
            if is_active_status(item.status.as_deref()) {
                item.status = Some("completed".into());
            }
        }
    }

    fn push_item(&mut self, item: ChatItem) -> String {
        if self.messages_only && item.kind != ChatItemKind::Message { return item.id; }
        let id = item.id.clone();
        self.items.push(item);
        // Keep bounded memory on huge transcripts while retaining plenty of recent context.
        const HARD_LIMIT: usize = NATIVE_RICH_ITEMS_CAP * 2;
        if !self.messages_only && self.items.len() > HARD_LIMIT {
            let drop_count = self.items.len() - NATIVE_RICH_ITEMS_CAP;
            self.items.drain(..drop_count);
        }
        id
    }

    fn find_item_mut(&mut self, id: &str) -> Option<&mut ChatItem> {
        self.items.iter_mut().rev().find(|it| it.id == id)
    }

    fn push_user_message(&mut self, text: String, ts: String) {
        self.last_assistant_text = None;
        self.finalize_earlier_in_progress();
        self.turn_idx += 1;
        let id = self.next_id();
        let turn_id = Some(self.current_turn_id());
        self.push_item(ChatItem {
            id,
            turn_id,
            role: ChatRole::User,
            kind: ChatItemKind::Message,
            text: if self.messages_only { text } else { clip_string(text, NATIVE_MESSAGE_MAX_CHARS) },
            title: None,
            status: None,
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: Vec::new(),
            metadata: Value::Null,
            timestamp: ts,
        });
    }

    fn push_assistant_message(&mut self, text: String, ts: String, dedup: bool) {
        self.push_assistant_message_with_parent(text, ts, dedup, None);
    }

    fn push_assistant_message_with_parent(
        &mut self,
        text: String,
        ts: String,
        dedup: bool,
        parent_tool_use_id: Option<String>,
    ) {
        if parent_tool_use_id.is_none() {
            if dedup && self.last_assistant_text.as_deref() == Some(text.as_str()) {
                return;
            }
            self.last_assistant_text = Some(text.clone());
        }
        let id = self.next_id();
        let turn_id = Some(self.current_turn_id());
        self.push_item(ChatItem {
            id,
            turn_id,
            role: ChatRole::Assistant,
            kind: ChatItemKind::Message,
            text: if self.messages_only { text } else { clip_string(text, NATIVE_MESSAGE_MAX_CHARS) },
            title: None,
            status: Some("completed".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id,
            plan_steps: Vec::new(),
            metadata: Value::Null,
            timestamp: ts,
        });
    }

    fn push_error(
        &mut self,
        text: String,
        title: Option<String>,
        ts: String,
        parent_tool_use_id: Option<String>,
    ) {
        if self.messages_only {
            return;
        }
        let id = self.next_id();
        let turn_id = Some(self.current_turn_id());
        self.push_item(ChatItem {
            id,
            turn_id,
            role: ChatRole::System,
            kind: ChatItemKind::Error,
            text: clip_string(text, NATIVE_TOOL_OUTPUT_MAX_CHARS),
            title,
            status: Some("failed".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id,
            plan_steps: Vec::new(),
            metadata: Value::Null,
            timestamp: ts,
        });
    }

    /// Claude writes a boundary row and then the summary itself, so the second of the two adds nothing.
    fn push_compact_boundary(&mut self, ts: String) {
        if self.messages_only || self.items.last().is_some_and(|it| it.title.as_deref() == Some("compact_boundary")) {
            return;
        }
        let id = self.next_id();
        let turn_id = Some(self.current_turn_id());
        self.push_item(ChatItem {
            id,
            turn_id,
            role: ChatRole::System,
            kind: ChatItemKind::Artifact,
            text: "Conversation compacted".into(),
            title: Some("compact_boundary".into()),
            status: Some("completed".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: Vec::new(),
            metadata: Value::Null,
            timestamp: ts,
        });
    }

    fn push_plan(&mut self, steps: Vec<PlanStep>, ts: String) {
        if steps.is_empty() {
            return;
        }
        self.latest_plan = steps.clone();
        // Update the existing Plan item in the current turn in-place if one exists (avoids 10 duplicate plan cards).
        let turn_id = self.current_turn_id();
        if let Some(existing) = self
            .items
            .iter_mut()
            .rev()
            .take_while(|it| it.turn_id.as_deref() == Some(turn_id.as_str()))
            .find(|it| it.kind == ChatItemKind::Plan)
        {
            existing.plan_steps = steps;
            existing.timestamp = ts;
            return;
        }
        let id = self.next_id();
        self.push_item(ChatItem {
            id,
            turn_id: Some(turn_id),
            role: ChatRole::Assistant,
            kind: ChatItemKind::Plan,
            text: String::new(),
            title: Some("Plan".into()),
            status: Some("completed".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: steps,
            metadata: Value::Null,
            timestamp: ts,
        });
    }

    #[optimize(speed)]
    pub(crate) fn observe_antigravity_line(&mut self, line: &str) {
        let Ok(obj) = serde_json::from_str::<Value>(line) else { return };
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let ts = self.ts_or(obj.get("created_at").or_else(|| obj.get("timestamp")).and_then(Value::as_str));

        match kind {
            "USER_INPUT" => {
                if obj.get("source").and_then(Value::as_str).is_some_and(|s| s != "USER_EXPLICIT") {
                    return;
                }
                if let Some(text) = obj.get("content").and_then(|c| extract_content_text(c, true)) {
                    self.pending_ag_calls.clear();
                    self.push_user_message(text, ts);
                }
            }
            "PLANNER_RESPONSE" => {
                // 1) Reasoning / thinking
                if !self.messages_only && let Some(thought) = obj.get("thinking").and_then(Value::as_str).and_then(|s| clean_content_piece(s, false)) {
                    let id = self.next_id();
                    let turn_id = Some(self.current_turn_id());
                    self.push_item(ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Reasoning,
                        text: clip_string(thought, NATIVE_REASONING_MAX_CHARS),
                        title: Some("Thought".into()),
                        status: Some("completed".into()),
                        tool_name: None,
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: ts.clone(),
                    });
                }

                // 2) Assistant visible prose, which announces the calls that follow it
                if let Some(text) = obj.get("content").and_then(|c| extract_content_text(c, false)) {
                    self.push_assistant_message(text, ts.clone(), true);
                }

                // 3) Tool calls
                if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
                    const AG_PARAM_KEYS: &[&str] = &[
                        "CommandLine", "toolSummary", "Path", "TargetFile", "StartLine", "EndLine",
                        "Query", "Pattern", "query", "Url", "Role", "Action", "TaskId", "SearchPath",
                        "DirectoryPath", "Description",
                    ];
                    for tc in calls {
                        let name = tc.get("name").and_then(Value::as_str).unwrap_or("").trim();
                        if name.is_empty() || (self.messages_only && name != "notify_user") {
                            continue;
                        }
                        let args = tc.get("args").unwrap_or(&Value::Null);
                        match name {
                            "update_focus" => {
                                if let Some(focus) = ag_arg_str(args, "focus") {
                                    let id = self.next_id();
                                    let turn_id = Some(self.current_turn_id());
                                    self.push_item(ChatItem {
                                        id,
                                        turn_id,
                                        role: ChatRole::Assistant,
                                        kind: ChatItemKind::Artifact,
                                        text: clip_string(focus, 200),
                                        title: Some("focus".into()),
                                        status: Some("completed".into()),
                                        tool_name: Some("update_focus".into()),
                                        command: None,
                                        cwd: None,
                                        diff: None,
                                        parent_tool_use_id: None,
                                        plan_steps: Vec::new(),
                                        metadata: json!({ "focus": true }),
                                        timestamp: ts.clone(),
                                    });
                                }
                                self.pending_ag_calls.push_back(PendingAgCall::Ignored);
                            }
                            "update_steps" => {
                                if let Some(steps_val) = args.get("steps") {
                                    let steps = parse_plan_steps(steps_val);
                                    self.push_plan(steps, ts.clone());
                                }
                                self.pending_ag_calls.push_back(PendingAgCall::Ignored);
                            }
                            "notify_user" => {
                                if let Some(msg) = ag_arg_str(args, "Message")
                                    .or_else(|| ag_arg_str(args, "message"))
                                    .and_then(|s| clean_content_piece(&s, false))
                                {
                                    self.push_assistant_message(msg, ts.clone(), true);
                                }
                                self.pending_ag_calls.push_back(PendingAgCall::Ignored);
                            }
                            "run_command" => {
                                let cmd = ag_arg_str(args, "CommandLine");
                                let summary = ag_arg_str(args, "toolSummary");
                                let params = compact_params(args, AG_PARAM_KEYS);
                                let id = self.next_id();
                                let turn_id = Some(self.current_turn_id());
                                let pushed = self.push_item(ChatItem {
                                    id,
                                    turn_id,
                                    role: ChatRole::Assistant,
                                    kind: ChatItemKind::Command,
                                    text: String::new(),
                                    title: summary.or_else(|| Some("run_command".into())),
                                    status: Some("in_progress".into()),
                                    tool_name: Some("run_command".into()),
                                    command: cmd.map(|c| clip_string(c, 2000)),
                                    cwd: ag_arg_str(args, "Cwd"),
                                    diff: None,
                                    parent_tool_use_id: None,
                                    plan_steps: Vec::new(),
                                    metadata: json!({ "tool_info": { "name": "run_command", "parameters": params } }),
                                    timestamp: ts.clone(),
                                });
                                self.pending_ag_calls.push_back(PendingAgCall::Items(vec![pushed]));
                            }
                            "edit_file" | "sed_file" | "notebook_edit" | "write_file" | "write_to_file" | "replace_file_content" | "multi_replace_file_content" => {
                                let path = ag_arg_str(args, "Path")
                                    .or_else(|| ag_arg_str(args, "TargetFile"))
                                    .or_else(|| ag_arg_str(args, "notebook_path"))
                                    .or_else(|| ag_arg_str(args, "file_path"));
                                let diff = path.as_deref().and_then(|p| build_unified_diff(p, ag_edits(args)));
                                let params = compact_params(args, AG_PARAM_KEYS);
                                let changes = path.as_deref().map(|p| vec![json!({ "path": p })]).unwrap_or_default();
                                let id = self.next_id();
                                let turn_id = Some(self.current_turn_id());
                                let pushed = self.push_item(ChatItem {
                                    id,
                                    turn_id,
                                    role: ChatRole::Assistant,
                                    kind: ChatItemKind::FileChange,
                                    text: String::new(),
                                    title: path.as_deref().map(short_activity_path),
                                    status: Some("in_progress".into()),
                                    tool_name: Some(name.to_owned()),
                                    command: None,
                                    cwd: None,
                                    diff,
                                    parent_tool_use_id: None,
                                    plan_steps: Vec::new(),
                                    metadata: json!({
                                        "tool_info": { "name": name, "parameters": params },
                                        "changes": changes,
                                    }),
                                    timestamp: ts.clone(),
                                });
                                self.pending_ag_calls.push_back(PendingAgCall::Items(vec![pushed]));
                            }
                            "invoke_subagent" | "browser_subagent" => {
                                // (title, tool name, prompt, metadata) of each card. A call that lists its subagents
                                // gets one card for each, shaped like the ones of a live chat.
                                let list = args.get("Subagents").or_else(|| args.get("subagents")).map(parse_maybe_json_value);
                                let mut cards: Vec<_> = list
                                    .as_deref()
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .map(|sub| {
                                        let sub = parse_maybe_json_value(sub);
                                        let field = |snake, pascal| ag_arg_str(&sub, snake).or_else(|| ag_arg_str(&sub, pascal));
                                        let kind = field("type_name", "TypeName");
                                        let title = field("role", "Role").or_else(|| kind.clone()).unwrap_or_else(|| name.to_owned());
                                        let prompt = field("initial_prompt", "Prompt").unwrap_or_default();
                                        let meta = compact_params(&sub, &["type_name", "TypeName", "role", "Role", "conversation_id"]);
                                        (title, kind, prompt, meta)
                                    })
                                    .collect();
                                if cards.is_empty() {
                                    let title = ag_arg_str(args, "Role")
                                        .or_else(|| ag_arg_str(args, "TaskName"))
                                        .unwrap_or_else(|| name.to_owned());
                                    let prompt = ag_arg_str(args, "Prompt").or_else(|| ag_arg_str(args, "Task")).unwrap_or_default();
                                    let params = compact_params(args, AG_PARAM_KEYS);
                                    let meta = json!({ "tool_info": { "name": name, "parameters": params } });
                                    cards.push((title, Some(name.to_owned()), prompt, meta));
                                }
                                let mut pushed = Vec::with_capacity(cards.len());
                                for (title, tool_name, prompt, metadata) in cards {
                                    let id = self.next_id();
                                    let turn_id = Some(self.current_turn_id());
                                    pushed.push(self.push_item(ChatItem {
                                        id,
                                        turn_id,
                                        role: ChatRole::Assistant,
                                        kind: ChatItemKind::Subagent,
                                        text: clip_string(prompt, 1600),
                                        title: Some(clip_string(title, 120)),
                                        status: Some("in_progress".into()),
                                        tool_name,
                                        command: None,
                                        cwd: None,
                                        diff: None,
                                        parent_tool_use_id: None,
                                        plan_steps: Vec::new(),
                                        metadata,
                                        timestamp: ts.clone(),
                                    }));
                                }
                                self.pending_ag_calls.push_back(PendingAgCall::Items(pushed));
                            }
                            _ => {
                                let mut params = compact_params(args, AG_PARAM_KEYS);
                                if let Some(m) = params.as_object_mut() {
                                    if let Some(s) = ag_arg_num(args, "StartLine") { m.insert("StartLine".into(), s.into()); }
                                    if let Some(e) = ag_arg_num(args, "EndLine") { m.insert("EndLine".into(), e.into()); }
                                }
                                let id = self.next_id();
                                let turn_id = Some(self.current_turn_id());
                                let pushed = self.push_item(ChatItem {
                                    id,
                                    turn_id,
                                    role: ChatRole::Assistant,
                                    kind: ChatItemKind::ToolCall,
                                    text: String::new(),
                                    title: None,
                                    status: Some("in_progress".into()),
                                    tool_name: Some(name.to_owned()),
                                    command: None,
                                    cwd: None,
                                    diff: None,
                                    parent_tool_use_id: None,
                                    plan_steps: Vec::new(),
                                    metadata: json!({ "tool_info": { "name": name, "parameters": params } }),
                                    timestamp: ts.clone(),
                                });
                                self.pending_ag_calls.push_back(PendingAgCall::Items(vec![pushed]));
                            }
                        }
                    }
                }
            }
            "GENERIC" => {
                let raw_status = obj.get("status").and_then(Value::as_str).unwrap_or("DONE");
                let status = match raw_status.to_ascii_uppercase().as_str() {
                    "ERROR" | "FAILED" => "failed",
                    "DENIED" => "denied",
                    "CANCELLED" | "CANCELED" => "stopped",
                    "RUNNING" | "PENDING" => "in_progress",
                    _ => "completed",
                };
                let call = if status == "in_progress" {
                    self.pending_ag_calls.front().cloned()
                } else {
                    self.pending_ag_calls.pop_front()
                };
                let Some(PendingAgCall::Items(ids)) = call else { return };
                for (at, item_id) in ids.iter().enumerate() {
                    let Some(item) = self.find_item_mut(item_id) else { continue };
                    item.status = Some(status.to_owned());
                    // Keep unified diff clean without cluttering with boilerplate "Edited file" text.
                    let diff_only = item.kind == ChatItemKind::FileChange && item.diff.is_some() && status != "failed";
                    // Subagents started together share one result. Their last card shows it.
                    if at + 1 == ids.len()
                        && !diff_only
                        && let Some(out) = obj
                            .get("content")
                            .and_then(value_to_output_text)
                            .or_else(|| obj.get("tool_result").and_then(value_to_output_text))
                    {
                        let clipped = clip_string(out, NATIVE_TOOL_OUTPUT_MAX_CHARS);
                        if item.kind == ChatItemKind::Subagent && !item.text.is_empty() {
                            item.text = clip_string(format!("{}\n\n---\n{clipped}", item.text), NATIVE_TOOL_OUTPUT_MAX_CHARS);
                        } else {
                            item.text = clipped;
                        }
                    }
                }
            }
            "ERROR_MESSAGE" => {
                if let Some(text) = obj.get("content").and_then(value_to_output_text) {
                    let id = self.next_id();
                    let turn_id = Some(self.current_turn_id());
                    self.push_item(ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::System,
                        kind: ChatItemKind::Error,
                        text: clip_string(text, NATIVE_TOOL_OUTPUT_MAX_CHARS),
                        title: Some("Error".into()),
                        status: Some("failed".into()),
                        tool_name: None,
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: ts,
                    });
                }
            }
            _ => {}
        }
    }

    #[optimize(speed)]
    pub(crate) fn observe_claude_line(&mut self, line: &str) {
        let Ok(obj) = serde_json::from_str::<Value>(line) else { return };
        if obj.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let ts = self.ts_or(obj.get("timestamp").and_then(Value::as_str));

        if kind == "attachment" {
            if let Some(text) = crate::sessions::queued_prompt(&obj) { self.push_user_message(text, ts); }
            return;
        }
        let parent_tool_use_id = ["parent_tool_use_id", "parentToolUseID", "parentToolUseId"]
            .into_iter()
            .find_map(|k| obj.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_owned);
        if kind == "system" {
            let subtype = obj.get("subtype").and_then(Value::as_str);
            if subtype == Some("compact_boundary") {
                self.push_compact_boundary(ts);
            } else if !self.messages_only
                && obj.get("isSidechain").and_then(Value::as_bool) != Some(true)
                && crate::sessions::is_terminal_claude_error_json(&obj)
            {
                let text = ["content", "error", "message", "cause", "reason"]
                    .into_iter()
                    .find_map(|k| obj.get(k).and_then(value_to_output_text))
                    .or_else(|| subtype.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                    .unwrap_or_else(|| "Error".into());
                let title = subtype
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some("Error".into()));
                self.push_error(text, title, ts, parent_tool_use_id);
            }
            return;
        }
        // The summary is written for the model in the user's place. The user never sent it.
        if kind == "user" && obj.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
            self.push_compact_boundary(ts);
            return;
        }

        if !matches!(kind, "user" | "assistant") {
            return;
        }
        let Some(msg) = obj.get("message") else { return };
        let role = msg.get("role").and_then(Value::as_str).unwrap_or(kind);
        let content = msg.get("content").unwrap_or(&Value::Null);

        if role == "user" {
            if !self.messages_only && let Some(arr) = content.as_array() {
                let tool_use_result = obj.get("toolUseResult").or_else(|| obj.get("tool_use_result"));
                let subagent_summary = tool_use_result.and_then(compact_subagent_tool_use_result);
                for block in arr {
                    if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(tuid) = block.get("tool_use_id").and_then(Value::as_str) else { continue };
                    let is_err = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    if let Some(item_id) = self.tool_id_map.get(tuid).cloned()
                        && let Some(item) = self.find_item_mut(&item_id)
                    {
                        item.status = Some(if is_err { "failed" } else { "completed" }.into());
                        if let Some(tur) = tool_use_result
                            && let Some(patch) = build_claude_structured_patch(tur)
                        {
                            item.diff = Some(patch);
                        }
                        if let Some(ref summary) = subagent_summary {
                            if !item.metadata.is_object() {
                                item.metadata = Value::Object(Map::new());
                            }
                            if let Some(meta_obj) = item.metadata.as_object_mut() {
                                let slot = meta_obj
                                    .entry("tool_use_result".to_owned())
                                    .or_insert_with(|| Value::Object(Map::new()));
                                if !slot.is_object() {
                                    *slot = Value::Object(Map::new());
                                }
                                if let Some(dst) = slot.as_object_mut() {
                                    for (k, v) in summary {
                                        dst.insert(k.clone(), v.clone());
                                    }
                                }
                            }
                        }
                        if (item.kind != ChatItemKind::FileChange || item.diff.is_none() || is_err)
                            && let Some(out) = block
                                .get("content")
                                .and_then(value_to_output_text)
                                .or_else(|| tool_use_result.and_then(value_to_output_text))
                        {
                            item.text = clip_string(out, NATIVE_TOOL_OUTPUT_MAX_CHARS);
                        }
                    }
                }
            }
            if let Some(text) = extract_content_text(content, true) && !text.starts_with("[Request interrupted") {
                self.push_user_message(text, ts);
            }
            return;
        }

        // Assistant turn
        let is_api_error = obj.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
            || (msg.get("model").and_then(Value::as_str) == Some("<synthetic>")
                && !obj["error"].is_null());
        if is_api_error && self.messages_only {
            return;
        }
        let error_title = obj.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
        const CLAUDE_INPUT_KEYS: &[&str] = &[
            "file_path", "notebook_path", "path", "command", "pattern", "query", "url",
            "description", "skill", "prompt", "subagent_type",
        ];
        if let Some(s) = content.as_str() {
            if let Some(text) = clean_content_piece(s, false) {
                if is_api_error {
                    self.push_error(text, error_title, ts, parent_tool_use_id);
                } else {
                    self.push_assistant_message_with_parent(text, ts, false, parent_tool_use_id);
                }
            } else if is_api_error && let Some(text) = obj.get("error").and_then(value_to_output_text) {
                self.push_error(text, error_title, ts, parent_tool_use_id);
            }
            return;
        }
        let Some(arr) = content.as_array() else {
            if is_api_error && let Some(text) = obj.get("error").and_then(value_to_output_text) {
                self.push_error(text, error_title, ts, parent_tool_use_id);
            }
            return;
        };
        let mut emitted_error = false;
        for block in arr {
            let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
            if self.messages_only && btype != "text" { continue; }
            match btype {
                "thinking" => {
                    if let Some(thought) = block
                        .get("thinking")
                        .or_else(|| block.get("text"))
                        .and_then(Value::as_str)
                        .and_then(|s| clean_content_piece(s, false))
                    {
                        let id = self.next_id();
                        let turn_id = Some(self.current_turn_id());
                        self.push_item(ChatItem {
                            id,
                            turn_id,
                            role: ChatRole::Assistant,
                            kind: ChatItemKind::Reasoning,
                            text: clip_string(thought, NATIVE_REASONING_MAX_CHARS),
                            title: Some("Thinking".into()),
                            status: Some("completed".into()),
                            tool_name: None,
                            command: None,
                            cwd: None,
                            diff: None,
                            parent_tool_use_id: parent_tool_use_id.clone(),
                            plan_steps: Vec::new(),
                            metadata: Value::Null,
                            timestamp: ts.clone(),
                        });
                    }
                }
                "tool_use" => {
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("").trim();
                    if name.is_empty() {
                        continue;
                    }
                    let tool_use_id = block.get("id").and_then(Value::as_str).map(str::to_owned);
                    let input = block.get("input").unwrap_or(&Value::Null);
                    let plan_key = match name {
                        "TodoWrite" => Some("todos"),
                        "mcp__ccd_turn__update_plan" => Some("items"),
                        _ => None,
                    };
                    if let Some(key) = plan_key {
                        if let Some(steps) = input.get(key) {
                            self.push_plan(parse_plan_steps(steps), ts.clone());
                        }
                        continue;
                    }
                    let compact_in = compact_params(input, CLAUDE_INPUT_KEYS);
                    let meta = json!({
                        "tool_use_id": tool_use_id,
                        "input": compact_in,
                        "tool_input": compact_in,
                    });
                    let id = self.next_id();
                    let turn_id = Some(self.current_turn_id());
                    let item = match name {
                        "Bash" => ChatItem {
                            id,
                            turn_id,
                            role: ChatRole::Assistant,
                            kind: ChatItemKind::Command,
                            text: String::new(),
                            title: input.get("description").and_then(Value::as_str).map(|s| clip_chars(s, 120)),
                            status: Some("in_progress".into()),
                            tool_name: Some("Bash".into()),
                            command: input.get("command").and_then(Value::as_str).map(|s| clip_chars(s, 2000)),
                            cwd: None,
                            diff: None,
                            parent_tool_use_id: parent_tool_use_id.clone(),
                            plan_steps: Vec::new(),
                            metadata: meta,
                            timestamp: ts.clone(),
                        },
                        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
                            let fp = input
                                .get("file_path")
                                .or_else(|| input.get("notebook_path"))
                                .and_then(Value::as_str);
                            let diff = fp.and_then(|p| {
                                if let Some(edits) = input.get("edits").and_then(Value::as_array) {
                                    build_unified_diff(
                                        p,
                                        edits.iter().map(|e| {
                                            (
                                                e.get("old_string").and_then(Value::as_str).unwrap_or(""),
                                                e.get("new_string").and_then(Value::as_str).unwrap_or(""),
                                            )
                                        }),
                                    )
                                } else {
                                    let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
                                    let new = input
                                        .get("new_string")
                                        .or_else(|| input.get("content"))
                                        .or_else(|| input.get("new_source"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    build_unified_diff(p, [(old, new)])
                                }
                            });
                            let changes = fp.map(|p| vec![json!({ "path": p })]).unwrap_or_default();
                            let mut meta = meta;
                            meta["changes"] = Value::Array(changes);
                            ChatItem {
                                id,
                                turn_id,
                                role: ChatRole::Assistant,
                                kind: ChatItemKind::FileChange,
                                text: String::new(),
                                title: fp.map(short_activity_path),
                                status: Some("in_progress".into()),
                                tool_name: Some(name.to_owned()),
                                command: None,
                                cwd: None,
                                diff,
                                parent_tool_use_id: parent_tool_use_id.clone(),
                                plan_steps: Vec::new(),
                                metadata: meta,
                                timestamp: ts.clone(),
                            }
                        }
                        "Task" | "Agent" => ChatItem {
                            id,
                            turn_id,
                            role: ChatRole::Assistant,
                            kind: ChatItemKind::Subagent,
                            text: input.get("prompt").and_then(Value::as_str).map(|s| clip_chars(s, 1600)).unwrap_or_default(),
                            title: input.get("description").and_then(Value::as_str).map(|s| clip_chars(s, 120)),
                            status: Some("in_progress".into()),
                            tool_name: Some(name.to_owned()),
                            command: None,
                            cwd: None,
                            diff: None,
                            parent_tool_use_id: parent_tool_use_id.clone(),
                            plan_steps: Vec::new(),
                            metadata: meta,
                            timestamp: ts.clone(),
                        },
                        _ => ChatItem {
                            id,
                            turn_id,
                            role: ChatRole::Assistant,
                            kind: ChatItemKind::ToolCall,
                            text: String::new(),
                            title: None,
                            status: Some("in_progress".into()),
                            tool_name: Some(name.to_owned()),
                            command: None,
                            cwd: None,
                            diff: None,
                            parent_tool_use_id: parent_tool_use_id.clone(),
                            plan_steps: Vec::new(),
                            metadata: meta,
                            timestamp: ts.clone(),
                        },
                    };
                    let pushed = self.push_item(item);
                    if let Some(tuid) = tool_use_id {
                        self.tool_id_map.insert(tuid, pushed);
                    }
                }
                "text" => {
                    if let Some(text) = block.get("text").and_then(Value::as_str).and_then(|s| clean_content_piece(s, false)) {
                        if is_api_error {
                            self.push_error(text, error_title.clone(), ts.clone(), parent_tool_use_id.clone());
                            emitted_error = true;
                        } else {
                            self.push_assistant_message_with_parent(text, ts.clone(), false, parent_tool_use_id.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        if is_api_error && !emitted_error && let Some(text) = obj.get("error").and_then(value_to_output_text) {
            self.push_error(text, error_title, ts, parent_tool_use_id);
        }
    }

    pub(crate) fn push_codex_message(&mut self, user: bool, text: String, timestamp: Option<&str>) {
        let ts = self.ts_or(timestamp);
        if user { self.push_user_message(text, ts); } else { self.push_assistant_message(text, ts, false); }
    }

    // Some Codex rollouts record only a completed ImageView. Others also contain
    // a function call for the same ID, which should occupy just one transcript row.
    fn codex_image_completed(&mut self, item: &Value, ts: String) {
        if self.messages_only || !matches!(item["type"].as_str(), Some("ImageView" | "imageView")) { return; }
        let Some(call) = item["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 512) else { return };
        let Some(path) = item["path"].as_str().and_then(codex_image_path) else { return };
        let metadata = json!({"type":"imageView", "id":call, "path":path});
        if let Some(id) = self.tool_id_map.get(call).cloned()
            && let Some(existing) = self.find_item_mut(&id)
        {
            if existing.kind != ChatItemKind::ToolCall || !existing.tool_name.as_deref().is_some_and(codex_image_tool)
                || matches!(existing.status.as_deref(), Some("failed" | "stopped")) { return; }
            existing.kind = ChatItemKind::Artifact;
            existing.tool_name = Some("image_view".into());
            existing.title = Some("Viewed image".into());
            existing.status = Some("completed".into());
            existing.text = path.into_owned();
            existing.metadata = metadata;
            return;
        }
        let id = self.next_id();
        let pushed = self.push_item(ChatItem {
            id, turn_id: Some(self.current_turn_id()), role: ChatRole::Assistant, kind: ChatItemKind::Artifact,
            text: path.into_owned(), title: Some("Viewed image".into()), status: Some("completed".into()),
            tool_name: Some("image_view".into()), command: None, cwd: None, diff: None,
            parent_tool_use_id: None, plan_steps: Vec::new(), metadata, timestamp: ts,
        });
        self.tool_id_map.insert(call.into(), pushed);
    }

    #[optimize(speed)]
    pub(crate) fn observe_codex_line(&mut self, line: &str) {
        if codex_line_is_unrendered(line) {
            return;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else { return };
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(p) = obj.get("payload") else { return };
        let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
        let ts = self.ts_or(obj.get("timestamp").and_then(Value::as_str));

        const CODEX_ARG_KEYS: &[&str] = &[
            "cmd", "command", "workdir", "cwd", "path", "file_path", "query", "pattern",
            "description", "toolSummary", "prompt", "message", "agent_type", "url",
        ];

        match (kind, ptype) {
            ("event_msg", "item_completed") => self.codex_image_completed(&p["item"], ts),
            ("event_msg", "user_message") => {
                if let Some(text) = p.get("message").and_then(Value::as_str).and_then(|s| clean_content_piece(s, true)) {
                    self.push_user_message(text, ts);
                }
            }
            ("response_item", "message") => {
                let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                if (role == "user" || role == "assistant")
                    && let Some(text) = p.get("content").and_then(|c| extract_content_text(c, role == "user"))
                {
                    if role == "user" {
                        self.push_user_message(text, ts);
                    } else {
                        self.push_assistant_message(text, ts, false);
                    }
                }
            }
            ("event_msg", "agent_message") => {
                if let Some(text) = p.get("message").and_then(Value::as_str).and_then(|s| clean_content_piece(s, false)) {
                    self.push_assistant_message(text, ts, false);
                }
            }
            ("response_item", "reasoning") | ("event_msg", "agent_reasoning") => {
                let mut parts = Vec::new();
                if let Some(sum) = p.get("summary").and_then(Value::as_array) {
                    for s in sum {
                        if let Some(t) = s.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            parts.push(t.to_owned());
                        }
                    }
                }
                if parts.is_empty()
                    && let Some(t) = p
                        .get("text")
                        .and_then(Value::as_str)
                        .and_then(|s| clean_content_piece(s, false))
                        .or_else(|| p.get("content").and_then(value_to_output_text))
                {
                    parts.push(t);
                }
                if !parts.is_empty() {
                    let id = self.next_id();
                    let turn_id = Some(self.current_turn_id());
                    self.push_item(ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Reasoning,
                        text: clip_string(parts.join("\n\n"), NATIVE_REASONING_MAX_CHARS),
                        title: Some("Thought".into()),
                        status: Some("completed".into()),
                        tool_name: None,
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: Value::Null,
                        timestamp: ts,
                    });
                }
            }
            ("response_item", "function_call" | "custom_tool_call") => {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("").trim();
                // The transcript parser handles question cards. Never attach raw, possibly secret answers to a tool.
                if name.is_empty() || matches!(name, "request_user_input" | "request_user_input_async") {
                    return;
                }
                let call_id = p.get("call_id").and_then(Value::as_str).map(str::to_owned);
                if codex_image_tool(name) && call_id.as_ref().is_some_and(|id| self.tool_id_map.contains_key(id)) {
                    return;
                }
                let raw_args = p.get("arguments").or_else(|| p.get("input")).unwrap_or(&Value::Null);
                let parsed_args = parse_maybe_json_value(raw_args);

                if self.messages_only { return; }
                if name == "update_plan" {
                    if let Some(plan) = parsed_args.get("plan") {
                        let steps = parse_plan_steps(plan);
                        self.push_plan(steps, ts);
                    }
                    return;
                }

                let id = self.next_id();
                let turn_id = Some(self.current_turn_id());
                let program = raw_args.as_str().filter(|_| ptype == "custom_tool_call" && name == "exec" && !parsed_args.is_object());
                let (command, patch) = program.map(exec_program).unwrap_or_default();
                let change = if name == "apply_patch" {
                    let raw_patch = parsed_args.get("input").and_then(Value::as_str)
                        .or_else(|| parsed_args.get("patch").and_then(Value::as_str))
                        .or_else(|| raw_args.as_str())
                        .unwrap_or("");
                    Some(codex_patch_to_unified_diff(raw_patch))
                } else {
                    patch.as_deref().map(codex_patch_to_unified_diff).filter(|(diff, _)| diff.is_some())
                };
                let item = if let Some((diff, files)) = change {
                    let changes: Vec<Value> = files.iter().map(|f| json!({ "path": f })).collect();
                    let title = files.first().map(|f| short_activity_path(f));
                    ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::FileChange,
                        text: String::new(),
                        title,
                        status: Some("in_progress".into()),
                        tool_name: Some(name.to_owned()),
                        command: None,
                        cwd: None,
                        diff,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: json!({ "changes": changes }),
                        timestamp: ts,
                    }
                } else if command.is_some() || matches!(name, "exec_command" | "shell" | "shell_command" | "run_command" | "local_shell") {
                    let cmd = parsed_args
                        .get("cmd")
                        .or_else(|| parsed_args.get("command"))
                        .and_then(|v| match v {
                            Value::String(s) => Some(s.clone()),
                            Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                            _ => None,
                        });
                    let cwd = parsed_args
                        .get("workdir")
                        .or_else(|| parsed_args.get("cwd"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let compact = compact_params(&parsed_args, CODEX_ARG_KEYS);
                    ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Command,
                        text: String::new(),
                        title: parsed_args.get("description").and_then(Value::as_str).map(|s| clip_chars(s, 120)),
                        status: Some("in_progress".into()),
                        tool_name: Some(name.to_owned()),
                        command: command.or(cmd).map(|c| clip_string(c, 2000)),
                        cwd,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: json!({ "arguments": compact }),
                        timestamp: ts,
                    }
                } else if matches!(name, "spawn_agent" | "subagent" | "invoke_subagent") {
                    let prompt = parsed_args
                        .get("message")
                        .or_else(|| parsed_args.get("prompt"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let compact = compact_params(&parsed_args, CODEX_ARG_KEYS);
                    ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::Subagent,
                        text: clip_chars(prompt, 1600),
                        title: parsed_args.get("agent_type").and_then(Value::as_str).map(str::to_owned),
                        status: Some("in_progress".into()),
                        tool_name: Some(name.to_owned()),
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: json!({ "arguments": compact }),
                        timestamp: ts,
                    }
                } else {
                    let compact = program.map_or_else(|| compact_params(&parsed_args, CODEX_ARG_KEYS), |s| json!({"input":clip_chars(s, 2000)}));
                    let mut metadata = json!({ "arguments": compact });
                    if codex_image_tool(name)
                        && let Some(call) = call_id.as_deref().filter(|s| !s.is_empty() && s.len() <= 512) {
                        metadata["call_id"] = json!(call);
                    }
                    ChatItem {
                        id,
                        turn_id,
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::ToolCall,
                        text: String::new(),
                        title: None,
                        status: Some("in_progress".into()),
                        tool_name: Some(name.to_owned()),
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata,
                        timestamp: ts,
                    }
                };
                let pushed = self.push_item(item);
                if let Some(cid) = call_id {
                    self.tool_id_map.insert(cid, pushed);
                }
            }
            ("response_item", "local_shell_call") => {
                let call_id = p.get("call_id").and_then(Value::as_str).map(str::to_owned);
                let cmd = p.pointer("/action/command").and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                    _ => None,
                });
                let cwd = p.pointer("/action/working_directory").and_then(Value::as_str).map(str::to_owned);
                let id = self.next_id();
                let pushed = self.push_item(ChatItem {
                    id,
                    turn_id: Some(self.current_turn_id()),
                    role: ChatRole::Assistant,
                    kind: ChatItemKind::Command,
                    text: String::new(),
                    title: None,
                    status: Some("in_progress".into()),
                    tool_name: Some("local_shell".into()),
                    command: cmd.map(|c| clip_string(c, 2000)),
                    cwd,
                    diff: None,
                    parent_tool_use_id: None,
                    plan_steps: Vec::new(),
                    metadata: Value::Null,
                    timestamp: ts,
                });
                if let Some(cid) = call_id {
                    self.tool_id_map.insert(cid, pushed);
                }
            }
            ("response_item", "web_search_call") => {
                let query = p.pointer("/action/query").and_then(Value::as_str).unwrap_or("");
                if !query.is_empty() {
                    let id = self.next_id();
                    self.push_item(ChatItem {
                        id,
                        turn_id: Some(self.current_turn_id()),
                        role: ChatRole::Assistant,
                        kind: ChatItemKind::ToolCall,
                        text: String::new(),
                        title: None,
                        status: Some("completed".into()),
                        tool_name: Some("web_search".into()),
                        command: None,
                        cwd: None,
                        diff: None,
                        parent_tool_use_id: None,
                        plan_steps: Vec::new(),
                        metadata: json!({ "type": "webSearch", "query": clip_chars(query, 240) }),
                        timestamp: ts,
                    });
                }
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                let Some(cid) = p.get("call_id").and_then(Value::as_str) else { return };
                let out_val = p.get("output").unwrap_or(&Value::Null);
                if let Some(item_id) = self.tool_id_map.get(cid).cloned()
                    && let Some(item) = self.find_item_mut(&item_id)
                {
                    let (failed, output) = codex_output_outcome(out_val);
                    item.status = Some(if failed { "failed" } else { "completed" }.into());
                    if item.kind == ChatItemKind::Artifact && item.tool_name.as_deref() == Some("image_view") { return; }
                    if let Some(out) = output
                        && (item.kind != ChatItemKind::FileChange || item.tool_name.as_deref() == Some("exec") || item.diff.is_none() || failed)
                    {
                        item.text = clip_string(out, NATIVE_TOOL_OUTPUT_MAX_CHARS);
                    }
                }
            }
            ("event_msg", "task_complete") => {
                self.finalize_earlier_in_progress();
            }
            ("event_msg", "turn_aborted") => {
                for item in &mut self.items {
                    if is_active_status(item.status.as_deref()) {
                        item.status = Some("stopped".into());
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish(mut self) -> (Vec<ChatItem>, Vec<PlanStep>) {
        if !self.messages_only && self.items.len() > NATIVE_RICH_ITEMS_CAP {
            let drop_count = self.items.len() - NATIVE_RICH_ITEMS_CAP;
            self.items.drain(..drop_count);
        }
        (self.items, self.latest_plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_image_view_completed_decodes_local_urls_once_and_merges_duplicate_calls() {
        let path = "/project/한글 폴더/output/2027-01-01/.capture/first%20.jpg";
        let event = r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","item":{"type":"ImageView","id":"img","path":"file:///project/%ED%95%9C%EA%B8%80%20%ED%8F%B4%EB%8D%94/output/2027-01-01/.capture/first%2520.jpg"}}}"#;
        let call = json!({"type":"response_item","payload":{"type":"function_call","name":"view_image","call_id":"img","arguments":{"path":path}}}).to_string();
        let output = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"img","output":"ok"}}"#;
        let render = |rows: &[&str]| {
            let mut acc = RichItemAcc::new("s".into(), "now".into());
            for row in rows { acc.observe_codex_line(row); }
            acc.finish().0
        };
        assert_eq!(render(&[&call, output])[0].metadata, json!({"call_id":"img","arguments":{"path":path}}));
        for rows in [&[event][..], &[event, event], &[&call, event, output], &[&call, output, event], &[event, &call, output]] {
            let items = render(rows);
            let [item] = items.as_slice() else { panic!("{items:?}") };
            assert_eq!((item.kind, item.role), (ChatItemKind::Artifact, ChatRole::Assistant));
            assert_eq!((item.title.as_deref(), item.status.as_deref(), item.tool_name.as_deref()),
                (Some("Viewed image"), Some("completed"), Some("image_view")));
            assert_eq!(item.text, path);
            assert_eq!(item.metadata, json!({"type":"imageView", "id":"img", "path":path}));
        }
        let raw = |src| json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"ImageView","id":"img","path":src}}}).to_string();
        assert_eq!(render(&[&raw(path)])[0].text, path);
        for src in ["file://host/unsafe.jpg", "file:////host/unsafe.jpg", "file:///a/%2e%2e/b.jpg",
            "file:///bad%00.jpg", "file:///bad%ff.jpg", "https://host/a.jpg", ""] {
            assert!(render(&[&raw(src)]).is_empty());
        }
        assert!(render(&[&event.replace("ImageView", "ImageGeneration")]).is_empty());
        assert!(render(&[&event.replace("item_completed", "item_started")]).is_empty());
        assert_eq!(render(&[event, &event.replace("\"img\"", "\"img2\"")]).len(), 2);
    }

    #[test]
    fn exec_programs_display_literal_commands_patches_or_the_source() {
        let render = |input: &str| {
            let mut acc = RichItemAcc::new("s".into(), "now".into());
            acc.observe_codex_line(&json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":input}}).to_string());
            acc.finish().0.pop().unwrap()
        };
        for src in [r#"tools.exec_command({cmd:"echo \u0061"})"#, "tools.exec_command({cmd:'echo a'})",
            "tools.exec_command({workdir:'dir',cmd:`echo a`})"] {
            let item = render(src);
            assert_eq!(item.kind, ChatItemKind::Command);
            assert_eq!(item.command.as_deref(), Some("echo a"));
        }
        for src in ["tools.exec_command({cmd:'ls'}); tools.exec_command({cmd:'pwd'})", "tools.exec_command({cmd:value})",
            "tools.exec_command({cmd:'prefix'+arg})", "tools.exec_command({cmd:`echo ${name}`})", "tools.exec_command({cmd:'oops})"] {
            assert_eq!(render(src).command.as_deref(), Some(src));
        }
        for src in ["text('tools.exec_command(')", "tools.apply_patch('*** Begin Patch"] {
            let item = render(src);
            assert_eq!(item.kind, ChatItemKind::ToolCall);
            assert_eq!(item.metadata["arguments"]["input"], src);
        }
        let quoted = r#"tools.apply_patch("*** Begin Patch\n*** Add File: a\n+\"hello\"\n*** End Patch")"#;
        let template = "tools.apply_patch(`*** Begin Patch\n*** Delete File: b\n*** End Patch`)";
        let added = render(quoted);
        assert_eq!(added.kind, ChatItemKind::FileChange);
        assert_eq!(added.diff.as_deref(), Some("--- /dev/null\n+++ a\n+\"hello\""));
        assert_eq!(added.metadata["changes"], json!([{"path":"a"}]));
        let deleted = render(template);
        assert_eq!(deleted.diff.as_deref(), Some("--- b\n+++ /dev/null"));
        assert_eq!(deleted.metadata["changes"], json!([{"path":"b"}]));
        assert_eq!(render(&format!("{quoted};{template}")).metadata["changes"], json!([{"path":"a"},{"path":"b"}]));
        let mut acc = RichItemAcc::new("s".into(), "now".into());
        acc.observe_codex_line(&json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"c","input":"tools.exec_command({cmd:'pwd'})"}}).to_string());
        acc.observe_codex_line(&json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c","output":"here"}}).to_string());
        let item = acc.finish().0.pop().unwrap();
        assert_eq!((item.command.as_deref(), item.status.as_deref(), item.text.as_str()), (Some("pwd"), Some("completed"), "here"));
        let json_call = render(r#"{"cmd":"ls"}"#);
        assert_eq!(json_call.kind, ChatItemKind::ToolCall);
        assert_eq!(json_call.metadata["arguments"]["cmd"], "ls");
    }

    #[test]
    fn codex_patch_in_json_arguments_shows_the_file() {
        let mut acc = RichItemAcc::new("s".into(), "now".into());
        let args = json!({"input":"*** Begin Patch\n*** Add File: notes.txt\n+ok\n*** End Patch"});
        acc.observe_codex_line(&json!({"type":"response_item","payload":{"type":"function_call","name":"apply_patch","arguments":args.to_string()}}).to_string());
        let item = acc.finish().0.pop().unwrap();
        assert_eq!(item.diff.as_deref(), Some("--- /dev/null\n+++ notes.txt\n+ok"));
        assert_eq!(item.metadata["changes"], json!([{"path":"notes.txt"}]));
    }

    #[test]
    fn codex_prefix_check_skips_exactly_the_rows_that_render_nothing() {
        const FIELDS: &str = r#""message":"hi","role":"assistant","content":"hi","text":"hi","name":"exec_command","call_id":"call","arguments":{"cmd":"ls"},"action":{"query":"docs"},"output":"done""#;
        let render = |rows: &[&str]| {
            let mut acc = RichItemAcc::new("s".into(), "now".into());
            for row in rows { acc.observe_codex_line(row); }
            acc.finish()
        };
        // An open tool call, so that rows which only update an earlier item change something too.
        let open_call = format!(r#"{{"type":"response_item","payload":{{"type":"function_call",{FIELDS}}}}}"#);
        let mut rendered = 0;
        for kind in ["event_msg", "response_item", "session_meta", "turn_context", "compacted"] {
            for ptype in [
                "user_message", "agent_message", "agent_reasoning", "task_complete", "turn_aborted",
                "message", "reasoning", "function_call", "custom_tool_call", "local_shell_call", "web_search_call",
                "function_call_output", "custom_tool_call_output", "token_count", "task_started", "ghost_snapshot",
            ] {
                // The layout Codex writes, and one with the same content that the prefix check has to leave to the parser.
                let canonical = format!(r#"{{"timestamp":"t","type":"{kind}","payload":{{"type":"{ptype}",{FIELDS}}}}}"#);
                let reordered = format!(r#"{{"type":"{kind}","timestamp":"t","payload":{{"type":"{ptype}",{FIELDS}}}}}"#);
                assert!(!codex_line_is_unrendered(&reordered));
                let parsed = render(&[&open_call, &reordered]);
                assert_eq!(render(&[&open_call, &canonical]), parsed, "{kind} {ptype}");
                let changes_something = parsed != render(&[&open_call]);
                assert_eq!(codex_line_is_unrendered(&canonical), !changes_something, "{kind} {ptype}");
                rendered += usize::from(changes_something);
            }
        }
        assert_eq!(rendered, 13);
    }

    #[test]
    fn claude_edit_metadata_keeps_inputs_and_changes() {
        let mut acc = RichItemAcc::new("s".into(), "now".into());
        acc.observe_claude_line(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"/a","old_string":"x","new_string":"y"}}]}}).to_string());
        assert_eq!(acc.finish().0[0].metadata, json!({"tool_use_id":"t","input":{"file_path":"/a"},"tool_input":{"file_path":"/a"},"changes":[{"path":"/a"}]}));
    }

    fn antigravity(rows: &[Value]) -> Vec<ChatItem> {
        let mut acc = RichItemAcc::new("s".into(), "now".into());
        for row in rows { acc.observe_antigravity_line(&row.to_string()); }
        acc.finish().0
    }

    fn claude(rows: &[Value], messages_only: bool) -> (Vec<ChatItem>, Vec<PlanStep>) {
        let mut acc = RichItemAcc::new("s".into(), "now".into()).messages_only(messages_only);
        for row in rows { acc.observe_claude_line(&row.to_string()); }
        acc.finish()
    }

    #[test]
    fn antigravity_edit_lists_show_every_hunk() {
        let diff = |name: &str, args: Value| antigravity(&[json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":name,"args":args}]})])[0].diff.clone();
        let edits = json!([{"Target":"a","Replacement":"b"}, {"Target":"gone","Replacement":""}, {"TargetContent":"cut"}]);
        let expected = "--- /f\n+++ /f\n@@ -1,1 +1,1 @@\n-a\n+b\n@@ -1,1 +0,0 @@\n-gone\n@@ -1,1 +0,0 @@\n-cut";
        for name in ["edit_file", "sed_file", "notebook_edit", "replace_file_content", "multi_replace_file_content"] {
            for key in ["Edits", "ReplacementChunks"] {
                for list in [edits.clone(), json!(edits.to_string())] {
                    assert_eq!(diff(name, json!({"Path":"/f", key:list})).as_deref(), Some(expected), "{name} {key}");
                }
            }
            // Without a list, the call's own fields are the edit.
            assert_eq!(diff(name, json!({"TargetFile":"/f","Edits":[],"TargetContent":"a","ReplacementContent":"b"})).as_deref(),
                Some("--- /f\n+++ /f\n@@ -1,1 +1,1 @@\n-a\n+b"));
        }
    }

    #[test]
    fn antigravity_prose_comes_before_the_calls_it_announces() {
        let items = antigravity(&[json!({"type":"PLANNER_RESPONSE","thinking":"Hmm","content":"Running tests","tool_calls":[
            {"name":"run_command","args":{"CommandLine":"cargo test"}},
            {"name":"notify_user","args":{"Message":"Running tests"}},
        ]})]);
        assert_eq!(items.iter().map(|i| i.kind).collect::<Vec<_>>(), [ChatItemKind::Reasoning, ChatItemKind::Message, ChatItemKind::Command]);
    }

    #[test]
    fn antigravity_listed_subagents_get_a_card_each_and_share_one_result() {
        let subs = json!([{"type_name":"research","role":"Researcher","initial_prompt":"Find it"}, {"TypeName":"coder","Prompt":"Patch it"}]);
        for list in [subs.clone(), json!(subs.to_string())] {
            let items = antigravity(&[
                json!({"type":"PLANNER_RESPONSE","tool_calls":[
                    {"name":"invoke_subagent","args":{"subagents":list}}, {"name":"run_command","args":{"CommandLine":"ls"}}]}),
                json!({"type":"GENERIC","status":"DONE","content":"started"}),
                json!({"type":"GENERIC","status":"FAILED","content":"no such file"}),
            ]);
            let seen: Vec<_> = items.iter().map(|i| (i.title.as_deref(), i.tool_name.as_deref(), i.text.as_str(), i.status.as_deref())).collect();
            assert_eq!(seen, [
                (Some("Researcher"), Some("research"), "Find it", Some("completed")),
                (Some("coder"), Some("coder"), "Patch it\n\n---\nstarted", Some("completed")),
                (Some("run_command"), Some("run_command"), "no such file", Some("failed")),
            ]);
        }
    }

    #[test]
    fn claude_compaction_summary_is_one_notice_and_never_a_user_message() {
        let boundary = json!({"type":"system","subtype":"compact_boundary"});
        let summary = json!({"type":"user","isCompactSummary":true,"message":{"role":"user","content":"This session is being continued"}});
        let prompt = json!({"type":"user","message":{"role":"user","content":"Go on"}});
        for rows in [vec![summary.clone(), prompt.clone()], vec![boundary, summary, prompt]] {
            let (items, _) = claude(&rows, false);
            assert_eq!(items.len(), 2);
            assert_eq!((items[0].role, items[0].kind, items[0].title.as_deref(), items[0].text.as_str()),
                (ChatRole::System, ChatItemKind::Artifact, Some("compact_boundary"), "Conversation compacted"));
            assert_eq!((items[1].role, items[1].text.as_str()), (ChatRole::User, "Go on"));
            let (messages, _) = claude(&rows, true);
            assert_eq!(messages.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["Go on"]);
        }
    }

    #[test]
    fn claude_desktop_plan_updates_one_plan_card() {
        let update = |items: Value| json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"p","name":"mcp__ccd_turn__update_plan","input":{"items":items}}]}});
        let (items, plan) = claude(&[
            update(json!([{"step":"Read","status":"in_progress"}, {"content":"Fix","status":"pending"}])),
            update(json!([{"step":"Read","status":"completed"}, {"content":"Fix","status":"in_progress"}])),
        ], false);
        assert_eq!((items.len(), items[0].kind), (1, ChatItemKind::Plan));
        assert_eq!(items[0].plan_steps, plan);
        assert_eq!(plan.iter().map(|s| (s.step.as_str(), s.status.as_str())).collect::<Vec<_>>(), [("Read", "completed"), ("Fix", "in_progress")]);
    }

    #[test]
    fn codex_patch_keeps_unknown_hunk_ranges_out_of_file_boundaries() {
        let cases: [Value; 2] = serde_json::from_str(include_str!("../tests/codex_archive_patches.json")).unwrap();
        let patches = cases.each_ref().map(|c| c["patch"].as_str().unwrap());
        let expected = cases.each_ref().map(|c| c["diff"].as_str().unwrap());
        let (diff, files) = codex_patch_to_unified_diff(&format!("*** Begin Patch\n{}\n*** End Patch", patches.join("\n")));
        assert_eq!(files, ["a.txt", "c.txt"]);
        assert_eq!(diff.unwrap(), expected.join("\n"));
        assert_eq!(patches.map(|p| codex_patch_to_unified_diff(p).0.unwrap()), expected);
        let numbered = "@@ -12,1 +12,0 @@\n-gone";
        assert_eq!(codex_patch_to_unified_diff(numbered).0.as_deref(), Some(numbered));
    }

    #[test]
    fn hunks_drop_only_the_newline_that_ends_the_last_line() {
        for (old, new, hunk) in [
            ("a\n", "b\n", "@@ -1,1 +1,1 @@\n-a\n+b"),
            ("a\n\n", "", "@@ -1,2 +0,0 @@\n-a\n-"),
            ("", "\n", "@@ -0,0 +1,1 @@\n+"),
            ("a", "a\n", "@@ -1,1 +1,1 @@\n-a\n\\ No newline at end of file\n+a"),
        ] {
            assert_eq!(build_unified_diff("f", [(old, new)]).unwrap(), format!("--- f\n+++ f\n{hunk}"));
        }
    }

    #[test]
    fn claude_synthetic_api_errors_and_terminal_system_errors_emit_error_items() {
        let rows = vec![
            json!({"type":"user","message":{"role":"user","content":"Deploy"}}),
            json!({"type":"assistant","error":"rate_limit","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"You've hit your limit · resets 5pm"}]}}),
            json!({"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","model":"claude-sonnet-5-6","content":"API Error: 529 Overloaded"}}),
            json!({"type":"system","subtype":"api_error","level":"error","retryInMs":1000,"retryAttempt":1,"maxRetries":3,"error":"Transient 529"}),
            json!({"type":"system","subtype":"stop_hook_summary","level":"info"}),
            json!({"type":"system","subtype":"api_error","level":"error","retryInMs":1000,"retryAttempt":3,"maxRetries":3,"error":{"error":{"message":"Final 529 Overloaded"}}}),
            json!({"type":"assistant","message":{"role":"assistant","model":"<synthetic>","content":"Local CLI note"}}),
        ];
        let (items, _) = claude(&rows, false);
        let summary: Vec<_> = items.iter().map(|i| (i.role, i.kind, i.title.as_deref(), i.status.as_deref(), i.text.as_str())).collect();
        assert_eq!(summary, [
            (ChatRole::User, ChatItemKind::Message, None, None, "Deploy"),
            (ChatRole::System, ChatItemKind::Error, Some("rate_limit"), Some("failed"), "You've hit your limit · resets 5pm"),
            (ChatRole::System, ChatItemKind::Error, None, Some("failed"), "API Error: 529 Overloaded"),
            (ChatRole::System, ChatItemKind::Error, Some("api_error"), Some("failed"), "Final 529 Overloaded"),
            (ChatRole::Assistant, ChatItemKind::Message, None, Some("completed"), "Local CLI note"),
        ]);
        let (messages_only, _) = claude(&rows, true);
        assert_eq!(messages_only.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["Deploy", "Local CLI note"]);
    }

    #[test]
    fn claude_parent_tool_use_aliases_and_subagent_stats_merge_into_tool_use_result() {
        let rows = vec![
            json!({"type":"user","message":{"role":"user","content":"Audit codebase"}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"ag-1","name":"Agent","input":{"description":"Explore","prompt":"Check auth"}}
            ]}}),
            json!({"type":"assistant","parentToolUseID":"ag-1","message":{"role":"assistant","content":[
                {"type":"thinking","thinking":"Inspecting auth"},
                {"type":"tool_use","id":"b-1","name":"Bash","input":{"command":"ls src"}}
            ]}}),
            json!({"type":"assistant","parentToolUseId":"ag-1","message":{"role":"assistant","content":"Auth looks clean"}}),
            json!({"type":"user","toolUseResult":{
                "status":"completed",
                "agentId":"sub-1",
                "prompt":"huge duplicated prompt",
                "content":[{"type":"text","text":"huge duplicated output"}],
                "totalToolUseCount":7,
                "totalTokens":28450,
                "totalDurationMs":14200
            },"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"ag-1","content":"Summary report"}
            ]}}),
        ];
        let (items, _) = claude(&rows, false);
        let agent = items.iter().find(|i| i.kind == ChatItemKind::Subagent).unwrap();
        assert_eq!(agent.status.as_deref(), Some("completed"));
        assert_eq!(agent.metadata["tool_use_result"], json!({
            "status": "completed",
            "totalToolUseCount": 7,
            "totalTokens": 28450,
            "totalDurationMs": 14200,
        }));
        let nested: Vec<_> = items.iter().filter(|i| i.parent_tool_use_id.as_deref() == Some("ag-1"))
            .map(|i| i.kind).collect();
        assert_eq!(nested, [ChatItemKind::Reasoning, ChatItemKind::Command, ChatItemKind::Message]);
    }
}
