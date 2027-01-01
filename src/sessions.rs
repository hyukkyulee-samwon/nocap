pub(crate) use chat_protocol::SessionSearchScope;
use crate::models::ProviderKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::{io::AsyncReadExt, process::{Child, Command}, sync::oneshot};

/// The CLI run each session is showing. Sending again after a stop replaces the entry while the old CLI may still be
/// exiting, so a run changes the entry only while it still carries that run's own generation.
#[derive(Debug, Default)]
struct RunTracker {
    running: HashMap<String, ActiveRun>,
    /// Stopped runs that have not settled yet. However their CLI exits, it is not an error to report.
    stopped: HashSet<u64>,
    last_error: HashMap<String, String>,
    last_generation: u64,
}

/// `pid` is set only while the CLI exists. Once it is reaped, the system may give the number to another process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveRun { generation: u64, pid: Option<u32> }

impl RunTracker {
    fn begin(&mut self, key: &str) -> u64 {
        self.last_generation += 1;
        self.running.insert(key.to_owned(), ActiveRun { generation: self.last_generation, pid: None });
        self.last_error.remove(key);
        self.last_generation
    }

    fn own(&mut self, key: &str, generation: u64) -> Option<&mut ActiveRun> {
        self.running.get_mut(key).filter(|run| run.generation == generation)
    }

    fn set_pid(&mut self, key: &str, generation: u64, pid: Option<u32>) {
        if let Some(run) = self.own(key, generation) { run.pid = pid; }
    }

    fn settle(&mut self, key: &str, generation: u64, error: Option<String>) {
        self.stopped.remove(&generation);
        if self.own(key, generation).is_some() {
            self.running.remove(key);
            self.set_error(key, error);
        }
    }

    fn stop(&mut self, key: &str) -> Option<ActiveRun> {
        self.last_error.remove(key);
        let run = self.running.remove(key)?;
        self.stopped.insert(run.generation);
        Some(run)
    }

    fn set_error(&mut self, key: &str, error: Option<String>) {
        match error { Some(e) => self.last_error.insert(key.to_owned(), e), None => self.last_error.remove(key) };
    }
}

fn tracker_key(provider: ProviderKind, id: &str) -> String { format!("{}:{id}", provider.as_str()) }

fn with_tracker<R>(f: impl FnOnce(&mut RunTracker) -> R) -> R {
    static TRACKER: OnceLock<Mutex<RunTracker>> = OnceLock::new();
    f(&mut TRACKER.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()))
}

#[derive(Default)]
struct TrackerSnapshot { running: HashSet<String>, errors: HashMap<String, String> }

impl TrackerSnapshot {
    /// Every running session, for lists and search, which show no run errors.
    fn capture() -> Self {
        with_tracker(|t| Self { running: t.running.keys().cloned().collect(), errors: HashMap::new() })
    }

    /// One session's run state, with its last error.
    fn capture_one(provider: ProviderKind, id: &str) -> Self {
        let key = tracker_key(provider, id);
        let (running, error) = with_tracker(|t| (t.running.contains_key(&key), t.last_error.get(&key).cloned()));
        Self { running: running.then(|| key.clone()).into_iter().collect(), errors: error.map(|e| (key, e)).into_iter().collect() }
    }

    fn for_session(&self, provider: ProviderKind, id: &str) -> (bool, Option<String>) {
        if self.running.is_empty() && self.errors.is_empty() { return (false, None); }
        let key = tracker_key(provider, id);
        (self.running.contains(&key), self.errors.get(&key).cloned())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub resume_id: Option<String>,
    pub provider: ProviderKind,
    pub provider_name: String,
    pub title: String,
    pub project: Option<String>,
    pub cwd: Option<String>,
    pub last_user_message: Option<String>,
    pub last_assistant_message: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub status: String,
    pub message_count: usize,
    #[serde(default)] pub revision: u64,
    pub model: Option<String>,
    pub native_app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub profile_label: Option<String>,
    #[serde(default)] pub is_background_worker: bool,
    #[serde(default)] pub turn_completed: bool,
    #[serde(default = "default_true")] pub cli_resumable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub live_activity: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionMessage { pub role: String, pub text: String, pub timestamp: Option<String>, pub model: Option<String> }

#[derive(Debug, Clone, Serialize)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub messages: Vec<SessionMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<chat_protocol::ChatItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub latest_plan: Vec<chat_protocol::PlanStep>,
    #[serde(default)]
    pub revision: u64,
    pub active_run: bool,
    pub last_run_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHitMatch {
    pub score: u32,
    pub match_role: &'static str,
    pub match_snippet: String,
    pub match_count: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionSearchHit {
    pub summary: SessionSummary,
    pub score: u32,
    pub match_role: String,
    pub match_snippet: String,
    pub match_count: u32,
}

#[derive(Debug, Deserialize)]
pub struct SendSessionPromptReq {
    pub provider: ProviderKind,
    pub session_id: String,
    #[serde(default)] pub resume_id: Option<String>,
    #[serde(default)] pub cwd: Option<String>,
    pub prompt: String,
    #[allow(dead_code)] #[serde(default = "default_true")] pub auto_send: bool,
}

#[derive(Debug, Serialize)]
pub struct SendSessionPromptResp { pub ok: bool, pub mode: String, pub target: String, pub auto_sent: bool, pub hint: Option<String> }

impl SendSessionPromptResp {
    fn cli_ok(provider: ProviderKind, mode: &str, hint: Option<String>) -> Self {
        Self { ok: true, mode: mode.into(), target: provider.display_name().to_owned(), auto_sent: true, hint }
    }
}

#[derive(Debug, Deserialize)]
pub struct StopSessionRunReq { pub provider: ProviderKind, pub session_id: String }

#[derive(Debug, Serialize)]
pub struct StopSessionRunResp { pub ok: bool, pub stopped: bool }

#[derive(Debug, Deserialize)]
pub struct StartNewSessionReq { pub provider: ProviderKind, #[serde(default)] pub cwd: Option<String>, pub prompt: String }

#[derive(Debug, Serialize)]
pub struct StartNewSessionResp { pub ok: bool, pub provider: ProviderKind, pub cwd: String, pub hint: Option<String> }

#[derive(Debug, Deserialize)]
pub struct OpenNativeAppReq {
    pub provider: ProviderKind,
    #[serde(default)] pub prompt: Option<String>,
    #[serde(default)] pub app_override: Option<String>,
    #[serde(default)] pub resume_id: Option<String>,
    #[serde(default)] pub cwd: Option<String>,
    #[serde(default = "default_true")] pub auto_paste: bool,
    #[serde(default = "default_true")] pub auto_send: bool,
}

fn default_true() -> bool { true }

#[derive(Debug, Serialize)]
pub struct OpenNativeAppResp {
    pub ok: bool,
    pub app_opened: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub target_pid: Option<u32>,
    pub deep_linked: bool,
    pub copied_prompt: bool,
    pub auto_pasted: bool,
    pub auto_sent: bool,
    pub paste_hint: Option<String>,
}

impl OpenNativeAppResp {
    fn simple(app_opened: String, deep_linked: bool, copied_prompt: bool) -> Self {
        Self { ok: true, app_opened, target_pid: None, deep_linked, copied_prompt, auto_pasted: false, auto_sent: false, paste_hint: None }
    }
}

#[cfg(test)]
thread_local! {
    static TRANSCRIPT_OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static CODEX_FIXTURE_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn open_transcript(path: &Path) -> io::Result<File> {
    #[cfg(test)] TRANSCRIPT_OPENS.with(|c| c.set(c.get() + 1));
    File::open(path)
}

fn run_parallel_3<A: Send, B: Send, C: Send>(fa: impl FnOnce() -> A + Send, fb: impl FnOnce() -> B + Send, fc: impl FnOnce() -> C + Send) -> (A, B, C) {
    std::thread::scope(|s| {
        let ha = s.spawn(|| { let r = fa(); #[cfg(test)] let n = TRANSCRIPT_OPENS.get(); #[cfg(not(test))] let n = 0usize; (r, n) });
        let hb = s.spawn(|| { let r = fb(); #[cfg(test)] let n = TRANSCRIPT_OPENS.get(); #[cfg(not(test))] let n = 0usize; (r, n) });
        let rc = fc();
        let ((ra, na), (rb, nb)) = (ha.join().unwrap(), hb.join().unwrap());
        #[cfg(test)] TRANSCRIPT_OPENS.with(|c| c.set(c.get() + na + nb));
        #[cfg(not(test))] let _ = (na, nb);
        (ra, rb, rc)
    })
}

// --- Single-open streaming transcript reader & unified typed serde ---

const TURN_TAIL_BYTES: usize = 1024 * 1024;
const FULL_READ_CAP: u64 = 4 * 1024 * 1024;

fn trim_ne(s: &str) -> Option<&str> { let t = s.trim(); (!t.is_empty()).then_some(t) }
fn val_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> { v.get(k).and_then(Value::as_str).and_then(trim_ne) }
fn system_time_to_utc(t: SystemTime) -> DateTime<Utc> { DateTime::<Utc>::from(t) }
fn parse_rfc3339_utc(raw: Option<&str>, fallback: DateTime<Utc>) -> DateTime<Utc> {
    raw.and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map_or(fallback, |t| t.to_utc())
}
fn event_time(obj: &Value, fallback: DateTime<Utc>) -> DateTime<Utc> {
    parse_rfc3339_utc(obj.get("timestamp").or_else(|| obj.get("created_at")).and_then(Value::as_str), fallback)
}

/// Text of one transcript line. Malformed bytes become replacement characters, so they never cost the whole line.
#[inline]
#[optimize(speed)]
fn lossy_line(raw: &[u8]) -> Cow<'_, str> {
    std::str::from_utf8(raw).map_or_else(|_| String::from_utf8_lossy(raw), Cow::Borrowed)
}

#[optimize(speed)]
fn for_each_lossy_line(bytes: &[u8], skip_first: bool, skip_last: bool, mut on_line: impl FnMut(&str)) {
    let slice = if skip_first {
        let Some((_, rest)) = bytes.split_once(|&b| b == b'\n') else { return }; rest
    } else { bytes };
    let slice = if skip_last {
        let Some((head, _)) = slice.rsplit_once(|&b| b == b'\n') else { return }; head
    } else { slice };
    for raw in slice.split(|&b| b == b'\n') {
        let raw = raw.trim_suffix(b"\r");
        if !raw.is_empty() { on_line(&lossy_line(raw)); }
    }
}

/// Text between each pair of adjacent quotes. A span equals `x` exactly when the line contains `"x"`,
/// so several quoted needles can be tested in one pass.
#[inline]
#[optimize(speed)]
fn quoted_spans(line: &str) -> impl Iterator<Item = &str> {
    let mut spans = line.split('"');
    spans.next();
    spans.next_back();
    spans
}

/// The last `TURN_TAIL_BYTES` of a transcript, minus a first line that the window cuts short.
/// `buf` is the end of the file and `full_len` its whole length.
#[optimize(speed)]
fn slice_turn_tail(buf: &[u8], full_len: u64) -> String {
    let (before, mut tail) = buf.split_at(buf.len().saturating_sub(TURN_TAIL_BYTES));
    // Only the byte before the window tells whether its first line is whole. Without it, assume the line is cut.
    if before.last().map_or(full_len > TURN_TAIL_BYTES as u64, |&b| b != b'\n') {
        tail = tail.split_once(|&b| b == b'\n').map_or(b"", |(_, rest)| rest);
    }
    String::from_utf8_lossy(tail).into_owned()
}

fn read_turn_tail(mut file: File, len: u64) -> io::Result<String> {
    // One byte more than the window, for `slice_turn_tail` to look at.
    let start = len.saturating_sub(TURN_TAIL_BYTES as u64 + 1);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.take(len - start).read_to_end(&mut buf)?;
    Ok(slice_turn_tail(&buf, len))
}

fn compressed(path: &Path) -> bool { path.as_os_str().to_string_lossy().ends_with(".jsonl.zst") }

fn open_lines(path: &Path) -> io::Result<Box<dyn BufRead>> {
    crate::recap::transcript_reader(open_transcript(path)?, compressed(path))
}

fn scan_stream(
    mut reader: impl BufRead, want_tail: bool, mut pred: impl FnMut(&str) -> bool, mut on_line: impl FnMut(&str),
) -> io::Result<Option<String>> {
    let (mut raw, mut tail) = (Vec::new(), VecDeque::new());
    let mut len = 0u64;
    while reader.read_until(b'\n', &mut raw)? > 0 {
        if want_tail {
            len += raw.len() as u64;
            let keep = TURN_TAIL_BYTES + 1;
            let bytes = &raw[raw.len().saturating_sub(keep)..];
            tail.drain(..(tail.len() + bytes.len()).saturating_sub(keep));
            tail.extend(bytes.iter().copied());
        }
        let line = lossy_line(raw.trim_suffix(b"\n").trim_suffix(b"\r"));
        if pred(&line) { on_line(&line); }
        raw.clear();
    }
    Ok(want_tail.then(|| slice_turn_tail(tail.make_contiguous(), len)))
}

#[optimize(speed)]
fn scan_transcript(
    path: &Path, full_scan: bool, head_bytes: usize, tail_bytes: usize, want_tail: bool,
    mut pred: impl FnMut(&str) -> bool, mut on_line: impl FnMut(&str),
) -> io::Result<Option<String>> {
    if compressed(path) {
        let reader = open_lines(path)?;
        if full_scan { return scan_stream(reader, want_tail, pred, on_line); }
        let mut buf = Vec::with_capacity(head_bytes);
        reader.take(head_bytes as u64).read_to_end(&mut buf)?;
        for_each_lossy_line(&buf, false, true, |l| if pred(l) { on_line(l); });
        return Ok(None);
    }
    let mut file = open_transcript(path)?;
    let len = file.metadata()?.len();
    if (!full_scan && len <= (head_bytes + tail_bytes) as u64) || (full_scan && len <= FULL_READ_CAP) {
        let mut buf = Vec::with_capacity(len as usize);
        file.read_to_end(&mut buf)?;
        for_each_lossy_line(&buf, false, false, |l| if pred(l) { on_line(l); });
        return Ok(want_tail.then(|| slice_turn_tail(&buf, len)));
    }
    if full_scan {
        let (mut reader, mut raw) = (BufReader::with_capacity(64 * 1024, file), Vec::new());
        while reader.read_until(b'\n', &mut raw)? > 0 {
            let line = lossy_line(raw.trim_suffix(b"\n").trim_suffix(b"\r"));
            if pred(&line) { on_line(&line); }
            raw.clear();
        }
        return Ok(if want_tail {
            Some(read_turn_tail(reader.into_inner(), len)?)
        } else { None });
    }
    // One byte more than the window, so a line that ends exactly at its edge is still seen to be whole.
    let mut buf = vec![0u8; head_bytes + 1];
    file.read_exact(&mut buf)?;
    for_each_lossy_line(&buf, false, true, |l| if pred(l) { on_line(l); });
    let tail_start = len - tail_bytes as u64;
    let skip_first = if tail_start > 0 {
        file.seek(SeekFrom::Start(tail_start - 1))?;
        let mut prev = [0u8; 1];
        file.read_exact(&mut prev)?;
        prev[0] != b'\n'
    } else {
        false
    };
    buf.clear();
    buf.reserve(tail_bytes);
    file.take(tail_bytes as u64).read_to_end(&mut buf)?;
    for_each_lossy_line(&buf, skip_first, false, |l| if pred(l) { on_line(l); });
    Ok(want_tail.then(|| slice_turn_tail(&buf, len)))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OptStr<'a> { S(#[serde(borrow)] Cow<'a, str>), X(IgnoredAny) }

impl OptStr<'_> {
    fn get(opt: &Option<Self>) -> Option<&str> {
        match opt { Some(Self::S(s)) => Some(s.as_ref()), _ => None }
    }
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(rename = "type", borrow, default)] kind: Option<OptStr<'a>>,
    #[serde(borrow, default)] text: Option<OptStr<'a>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ContentItem<'a> { B(#[serde(borrow)] ContentBlock<'a>), X(IgnoredAny) }

#[derive(Deserialize)]
#[serde(untagged)]
enum ContentField<'a> { S(#[serde(borrow)] Cow<'a, str>), A(#[serde(borrow)] Vec<ContentItem<'a>>), X(IgnoredAny) }

impl ContentField<'_> {
    fn extract_text(&self, is_user: bool) -> Option<String> {
        match self {
            Self::S(s) => clean_content_piece(s, is_user),
            Self::A(items) => {
                let mut out = String::new();
                for item in items {
                    let ContentItem::B(b) = item else { continue };
                    if matches!(OptStr::get(&b.kind), Some("tool_use" | "tool_result" | "thinking")) { continue; }
                    if let Some(c) = OptStr::get(&b.text).and_then(|t| clean_content_piece(t, is_user)) {
                        if !out.is_empty() { out.push('\n'); }
                        out.push_str(&c);
                    }
                }
                (!out.is_empty()).then_some(out)
            }
            Self::X(_) => None,
        }
    }

    /// True when the first text the user "said" is Claude's own `[Request interrupted …]` marker.
    fn starts_with_request_interrupted(&self) -> bool {
        let interrupted = |t: &str| t.trim_start().starts_with("[Request interrupted");
        match self {
            Self::S(s) => interrupted(s),
            Self::A(items) => items.iter().find_map(|item| match item {
                ContentItem::B(b) if OptStr::get(&b.kind).is_none_or(|k| k == "text") => {
                    OptStr::get(&b.text).filter(|t| clean_content_piece(t, true).is_some())
                }
                _ => None,
            }).is_some_and(interrupted),
            Self::X(_) => false,
        }
    }

    fn is_thinking_only(&self) -> bool {
        matches!(self, Self::A(items) if !items.is_empty()
            && items.iter().all(|i| matches!(i, ContentItem::B(b) if OptStr::get(&b.kind) == Some("thinking"))))
    }
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow, default)] kind: Option<OptStr<'a>>,
    #[serde(borrow, default)] phase: Option<OptStr<'a>>,
    #[serde(borrow, default)] cwd: Option<OptStr<'a>>,
    #[serde(borrow, default)] id: Option<OptStr<'a>>,
    #[serde(borrow, default)] session_id: Option<OptStr<'a>>,
    #[serde(borrow, default)] originator: Option<OptStr<'a>>,
    #[serde(borrow, default)] thread_source: Option<OptStr<'a>>,
    #[serde(default)] source: Option<Value>,
    #[serde(borrow, default)] model: Option<OptStr<'a>>,
    #[serde(borrow, default)] role: Option<OptStr<'a>>,
    #[serde(borrow, default)] content: Option<ContentField<'a>>,
    #[serde(borrow, default)] message: Option<OptStr<'a>>,
    #[serde(default, alias = "willRetry")] will_retry: Option<Value>,
}

impl CodexPayload<'_> {
    /// Whether an `error` event announces a transport retry rather than the end of the turn.
    fn error_is_retrying(&self) -> bool {
        self.will_retry.as_ref().and_then(Value::as_bool) == Some(true)
            || OptStr::get(&self.message).map(str::trim_start)
                .is_some_and(|m| m.starts_with("Reconnecting") || m.starts_with("Retrying"))
    }
}

#[derive(Deserialize)]
struct ClaudeMsgBody<'a> {
    #[serde(borrow, default)] role: Option<OptStr<'a>>,
    #[serde(borrow, default)] model: Option<OptStr<'a>>,
    #[serde(borrow, default)] stop_reason: Option<OptStr<'a>>,
    #[serde(borrow, default)] content: Option<ContentField<'a>>,
}

#[derive(Deserialize)]
struct AttachmentEp<'a> { #[serde(borrow, default)] entrypoint: Option<OptStr<'a>> }

#[derive(Deserialize)]
#[serde(untagged)]
enum AttachmentField<'a> { Ep(#[serde(borrow)] AttachmentEp<'a>), X(IgnoredAny) }

impl AttachmentField<'_> {
    fn entrypoint(&self) -> Option<&str> {
        match self { Self::Ep(a) => OptStr::get(&a.entrypoint), Self::X(_) => None }
    }
}

pub(crate) fn is_terminal_claude_error(
    subtype: Option<&str>,
    level: Option<&str>,
    is_error: Option<&Value>,
    retry_in_ms: Option<&Value>,
    retry_attempt: Option<&Value>,
    max_retries: Option<&Value>,
) -> bool {
    let subtype = subtype.unwrap_or("");
    if matches!(subtype, "stop_hook_summary" | "turn_duration") { return false; }
    let err = subtype == "abort" || subtype.starts_with("error") || subtype.ends_with("_error")
        || level == Some("error")
        || is_error.and_then(Value::as_bool) == Some(true);
    let count = |v: Option<&Value>| v.and_then(Value::as_u64);
    let retrying = retry_in_ms.is_some_and(Value::is_number)
        && count(retry_attempt).zip(count(max_retries)).is_none_or(|(attempt, max)| attempt < max);
    err && !retrying
}

pub(crate) fn is_terminal_claude_error_json(obj: &Value) -> bool {
    let field = |camel, snake| obj.get(camel).or_else(|| obj.get(snake));
    is_terminal_claude_error(
        obj.get("subtype").and_then(Value::as_str),
        obj.get("level").and_then(Value::as_str),
        field("isError", "is_error"),
        field("retryInMs", "retry_in_ms"),
        field("retryAttempt", "retry_attempt"),
        field("maxRetries", "max_retries"),
    )
}

#[derive(Deserialize)]
struct AgNotifyArgs<'a> {
    #[serde(rename = "Message", borrow, default)] message_pascal: Option<OptStr<'a>>,
    #[serde(rename = "message", borrow, default)] message_lower: Option<OptStr<'a>>,
    #[serde(rename = "BlockedOnUser", default)] blocked_on_user: Option<Value>,
}

#[derive(Deserialize)]
struct AgToolCallSummary<'a> {
    #[serde(borrow, default)] name: Option<OptStr<'a>>,
    #[serde(borrow, default)] args: Option<AgNotifyArgs<'a>>,
}

/// Unified zero-alloc JSONL envelope shared across Codex, Claude, Antigravity, turn-state, and cron checks.
/// Unknown fields (`blob`, `thinking`, `tool_result`, `arguments`, `output`, `usage`, `instructions`) are skipped in place.
#[derive(Deserialize)]
struct TranscriptRow<'a> {
    #[serde(rename = "type", borrow, default)] kind: Option<OptStr<'a>>,
    #[serde(borrow, default)] subtype: Option<OptStr<'a>>,
    #[serde(borrow, default)] status: Option<OptStr<'a>>,
    #[serde(borrow, default)] timestamp: Option<OptStr<'a>>,
    #[serde(borrow, default)] created_at: Option<OptStr<'a>>,
    #[serde(borrow, default)] source: Option<OptStr<'a>>,
    #[serde(borrow, default)] model: Option<OptStr<'a>>,
    #[serde(borrow, default)] cwd: Option<OptStr<'a>>,
    #[serde(borrow, default)] entrypoint: Option<OptStr<'a>>,
    #[serde(borrow, default)] attachment: Option<AttachmentField<'a>>,
    #[serde(rename = "turnOrigin", borrow, default)] turn_origin: Option<OptStr<'a>>,
    #[serde(rename = "promptSource", borrow, default)] prompt_source: Option<OptStr<'a>>,
    #[serde(rename = "isMeta", default)] is_meta: Option<Value>,
    #[serde(rename = "isSidechain", default)] is_sidechain: Option<Value>,
    #[serde(rename = "isCompactSummary", default)] is_compact_summary: Option<Value>,
    #[serde(default)] error: Option<Value>,
    #[serde(rename = "isApiErrorMessage", default)] is_api_error_message: Option<Value>,
    #[serde(borrow, default)] payload: Option<CodexPayload<'a>>,
    #[serde(borrow, default)] message: Option<ClaudeMsgBody<'a>>,
    #[serde(borrow, default)] content: Option<ContentField<'a>>,
    #[serde(borrow, default)] tool_calls: Option<Vec<AgToolCallSummary<'a>>>,
    #[serde(borrow, default)] level: Option<OptStr<'a>>,
    #[serde(rename = "isError", alias = "is_error", default)] is_error: Option<Value>,
    #[serde(rename = "retryInMs", alias = "retry_in_ms", default)] retry_in_ms: Option<Value>,
    #[serde(rename = "retryAttempt", alias = "retry_attempt", default)] retry_attempt: Option<Value>,
    #[serde(rename = "maxRetries", alias = "max_retries", default)] max_retries: Option<Value>,
}

impl TranscriptRow<'_> {
    fn is_claude_meta_or_sidechain(&self) -> bool {
        [&self.is_meta, &self.is_sidechain].iter().any(|f| f.as_ref().and_then(Value::as_bool) == Some(true))
    }

    fn claude_content(&self) -> Option<&ContentField<'_>> {
        self.message.as_ref().and_then(|m| m.content.as_ref()).or(self.content.as_ref())
    }

    /// A Claude `system` error with no retry left: the turn ended without a completion row.
    fn is_terminal_claude_error(&self) -> bool {
        is_terminal_claude_error(
            OptStr::get(&self.subtype),
            OptStr::get(&self.level),
            self.is_error.as_ref(),
            self.retry_in_ms.as_ref(),
            self.retry_attempt.as_ref(),
            self.max_retries.as_ref(),
        )
    }

    fn is_claude_api_error_message(&self) -> bool {
        self.is_api_error_message.as_ref().and_then(Value::as_bool) == Some(true)
            || (self.message.as_ref().and_then(|m| OptStr::get(&m.model)) == Some("<synthetic>")
                && self.error.as_ref().is_some_and(|e| !e.is_null()))
    }

    /// Rows that end a turn without completing it, so older rows must not be read as current activity.
    fn aborts_turn(&self, provider: ProviderKind) -> bool {
        match (provider, OptStr::get(&self.kind)) {
            (ProviderKind::Claude, _) if self.is_claude_meta_or_sidechain() => false,
            (ProviderKind::Claude, Some("system")) => self.is_terminal_claude_error(),
            (ProviderKind::Claude, Some("user")) => self.claude_content().is_some_and(ContentField::starts_with_request_interrupted),
            (ProviderKind::Codex, Some("event_msg")) => self.payload.as_ref()
                .is_some_and(|p| OptStr::get(&p.kind) == Some("error") && !p.error_is_retrying()),
            (ProviderKind::Antigravity, Some("ERROR_MESSAGE")) => true,
            _ => false,
        }
    }
}

fn unquote_cow(raw: &str) -> Cow<'_, str> {
    let t = raw.trim();
    if t.starts_with('"') && let Ok(parsed) = serde_json::from_str::<String>(t) {
        return Cow::Owned(parsed);
    }
    Cow::Borrowed(t)
}

fn antigravity_notify_message(calls: Option<&[AgToolCallSummary<'_>]>) -> Option<String> {
    let calls = calls?;
    let mut out = String::new();
    for tc in calls {
        if OptStr::get(&tc.name) != Some("notify_user") { continue; }
        let raw = tc.args.as_ref().and_then(|a| OptStr::get(&a.message_pascal).or_else(|| OptStr::get(&a.message_lower)));
        if let Some(msg) = raw.map(unquote_cow).and_then(|s| clean_content_piece(&s, false)) {
            if !out.is_empty() { out.push_str("\n\n"); }
            out.push_str(&msg);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn antigravity_has_non_notify_tool_calls(calls: Option<&[AgToolCallSummary<'_>]>) -> bool {
    calls.is_some_and(|list| list.iter().any(|tc| !matches!(OptStr::get(&tc.name), Some("notify_user" | "update_steps" | "update_focus"))))
}

fn antigravity_is_blocking_notify(calls: Option<&[AgToolCallSummary<'_>]>) -> bool {
    let Some(list) = calls else { return false };
    if antigravity_has_non_notify_tool_calls(Some(list)) { return false; }
    list.iter().any(|tc| {
        if OptStr::get(&tc.name) != Some("notify_user") { return false; }
        let Some(args) = tc.args.as_ref() else { return false };
        let has_msg = OptStr::get(&args.message_pascal).or_else(|| OptStr::get(&args.message_lower))
            .map(unquote_cow).and_then(|s| clean_content_piece(&s, false)).is_some();
        if !has_msg { return false; }
        let explicitly_non_blocking = match &args.blocked_on_user {
            Some(Value::Bool(false)) => true,
            Some(Value::String(s)) => s.trim().trim_matches('"').eq_ignore_ascii_case("false"),
            _ => false,
        };
        !explicitly_non_blocking
    })
}

pub(crate) fn queued_prompt(row: &Value) -> Option<String> {
    let a = row.get("attachment")?;
    if row.get("type")? != "attachment" || a.get("type")? != "queued_command" || a.get("commandMode")? != "prompt"
        || [row.get("isMeta"), a.get("isMeta"), row.get("isSidechain")].into_iter().flatten().any(|v| v.as_bool() == Some(true))
        || a.pointer("/origin/kind").is_some_and(|kind| kind != "human")
    { return None; }
    extract_content_text(a.get("prompt")?, true).filter(|text| !text.starts_with("[Request interrupted"))
}

pub(crate) fn question_answers(block: &str) -> Option<Vec<(String, String)>> {
    let raw = block.trim().strip_prefix("<send_user_message_question_reply>")?.strip_suffix("</send_user_message_question_reply>")?;
    let rows: Vec<Value> = serde_json::from_str(raw).ok()?;
    let mut pairs = Vec::new();
    for row in rows {
        if secret_question(&row) { continue; }
        let Some(answer) = val_str(&row, "answer") else { continue };
        pairs.push((val_str(&row, "question")?.to_owned(), answer.to_owned()));
    }
    (!pairs.is_empty()).then_some(pairs)
}

// Keep only the question IDs and labels needed to quote each outstanding reply.
#[derive(Default)]
pub(crate) struct CodexCards(HashMap<String, Vec<(String, String)>>);

impl CodexCards {
    pub(crate) fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(crate) fn contains(&self, id: Option<&str>) -> bool {
        id.is_some_and(|id| self.0.contains_key(id))
    }

    pub(crate) fn observe_call(&mut self, call: &Value) -> Option<String> {
        let name = val_str(call, "name")?;
        if !matches!(name, "request_user_input_async" | "request_user_input" | "send_message_to_user_async") { return None; }
        let raw = call.get("arguments").or_else(|| call.get("input"))?;
        let parsed = raw.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
        let args = parsed.as_ref().unwrap_or(raw);
        if name == "send_message_to_user_async" { return val_str(args, "message").map(str::to_owned); }
        let mut pending = Vec::new();
        let questions = args.get("questions")?.as_array()?.iter().filter_map(|q| {
            let mut text = val_str(q, "title").or_else(|| val_str(q, "question"))?.to_owned();
            if !secret_question(q) && let Some(id) = val_str(q, "id") {
                pending.push((id.to_owned(), val_str(q, "question").unwrap_or(&text).to_owned()));
            }
            if let Some(options) = q.get("options").and_then(Value::as_array) {
                for option in options {
                    if let Some(label) = option.as_str().and_then(trim_ne).or_else(|| val_str(option, "label")) {
                        text.push_str("\n- ");
                        text.push_str(label);
                    }
                }
            }
            Some(text)
        }).collect::<Vec<_>>();
        if !pending.is_empty() && let Some(id) = val_str(call, "call_id") {
            self.0.insert(id.to_owned(), pending);
        }
        (!questions.is_empty()).then(|| questions.join("\n\n"))
    }

    /// Only answers to non-secret questions from this call belong in the transcript.
    pub(crate) fn reply(&mut self, payload: &Value, quote_questions: bool) -> Option<String> {
        let questions = self.0.remove(val_str(payload, "call_id")?)?;
        let output = payload.get("output")?;
        let parsed = output.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
        let answers = parsed.as_ref().unwrap_or(output).get("answers")?;
        let pairs = questions.into_iter().filter_map(|(id, question)| {
            let given = answers.get(id.as_str())?.get("answers")?.as_array()?;
            let answer = given.iter().filter_map(Value::as_str).filter_map(|a| trim_ne(a.strip_prefix("user_note: ").unwrap_or(a))).collect::<Vec<_>>().join("\n");
            (!answer.is_empty()).then_some((question, answer))
        }).collect::<Vec<_>>();
        if pairs.is_empty() { return None; }
        if quote_questions { return Some(quoted_answers(pairs)); }
        Some(pairs.into_iter().map(|(_, answer)| answer).collect::<Vec<_>>().join("\n\n"))
    }
}

fn quoted_answers(pairs: Vec<(String, String)>) -> String {
    pairs.into_iter().map(|(q, a)| format!("> {}\n{a}", q.lines().collect::<Vec<_>>().join("\n> "))).collect::<Vec<_>>().join("\n\n")
}

fn secret_question(q: &Value) -> bool {
    q["isSecret"].as_bool() == Some(true) || q["is_secret"].as_bool() == Some(true)
}

fn codex_card_message(line: &str, kind: &str, cards: &mut CodexCards) -> Option<(bool, String)> {
    match kind {
        "function_call" if line.contains("request_user_input") || line.contains("send_message_to_user_async") => {
            let row: Value = serde_json::from_str(line).ok()?;
            Some((false, cards.observe_call(row.get("payload")?)?))
        }
        "function_call_output" | "custom_tool_call_output" if !cards.is_empty() && line.contains("answers") => {
            let row: Value = serde_json::from_str(line).ok()?;
            let reply = row.get("payload")?;
            Some((true, cards.reply(reply, true)?))
        }
        _ => None,
    }
}

pub(crate) fn clean_content_piece(raw: &str, is_user: bool) -> Option<String> {
    if is_user && raw.trim_start().starts_with("<send_user_message_question_reply") {
        return Some(quoted_answers(question_answers(raw)?));
    }
    let cleaned = if is_user { strip_user_request_tags(raw) } else { raw.trim().to_owned() };
    (!cleaned.is_empty() && !(is_user && is_boilerplate_user_text(&cleaned))).then_some(cleaned)
}

pub(crate) fn extract_content_text(val: &Value, is_user: bool) -> Option<String> {
    if let Some(s) = val.as_str() { return clean_content_piece(s, is_user); }
    let mut out = String::new();
    for item in val.as_array()? {
        if matches!(item.get("type").and_then(Value::as_str), Some("tool_use" | "tool_result" | "thinking")) { continue; }
        if let Some(c) = item.get("text").and_then(Value::as_str).and_then(|t| clean_content_piece(t, is_user)) {
            if !out.is_empty() { out.push('\n'); }
            out.push_str(&c);
        }
    }
    (!out.is_empty()).then_some(out)
}

// --- Turn state, live activity, and background task detection ---

const LIVE_ACTIVITY_SECS: i64 = 240;
const PENDING_TASK_MAX_SECS: i64 = 1800;
const CHILD_REFERENCE_SECS: i64 = 7200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionTurnState { is_live: bool, turn_completed: bool }
#[derive(Default)]
struct TurnEvent { activity: Option<(DateTime<Utc>, i64)>, completed: bool }
enum PendingWork { Codex, Claude(ClaudeWork), Antigravity(AntigravityWork) }
struct TurnFacts { event: TurnEvent, pending: PendingWork, live_activity: Option<String> }

fn file_modified_within(path: &Path, now: DateTime<Utc>, secs: i64) -> bool {
    fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|mt| (now - system_time_to_utc(mt)).num_seconds() <= secs)
}

fn claude_extract_xml_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let rest = &text[text.find(&open)? + open.len()..];
    trim_ne(&rest[..rest.find(&close)?])
}

fn only_task_notifications(text: &str) -> bool {
    let mut rest = text.trim();
    while let Some(block) = rest.strip_prefix("<task-notification>") {
        let Some((_, after)) = block.split_once("</task-notification>") else { return false };
        rest = after.trim();
        if rest.is_empty() { return true; }
    }
    false
}

fn claude_notification_content(content: &ContentField<'_>) -> bool {
    match content {
        ContentField::S(text) => only_task_notifications(text),
        ContentField::A(items) => !items.is_empty() && items.iter().all(|item| {
            matches!(item, ContentItem::B(b) if OptStr::get(&b.kind).is_none_or(|k| k == "text")
                && OptStr::get(&b.text).is_some_and(only_task_notifications))
        }),
        _ => false,
    }
}

fn claude_observe_task_notifications(value: &Value, work: &mut ClaudeWork) {
    match value {
        Value::String(text) => {
            for block in text.split("<task-notification>").skip(1) {
                let Some((block, _)) = block.split_once("</task-notification>") else { continue };
                if let Some(id) = claude_extract_xml_tag(block, "task-id")
                    && claude_extract_xml_tag(block, "status").is_some_and(|s| {
                        matches!(s.to_ascii_lowercase().as_str(), "completed" | "failed" | "error" | "canceled" | "cancelled" | "killed" | "stopped" | "timed_out")
                    })
                {
                    work.pending.remove(id);
                    work.output_paths.remove(id);
                    work.closed.insert(id.to_owned());
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| claude_observe_task_notifications(v, work)),
        Value::Object(map) => for (k, v) in map {
            if matches!(k.as_str(), "content" | "text" | "message") { claude_observe_task_notifications(v, work); }
        },
        _ => {}
    }
}

fn claude_has_recent_subagent_file(path: &Path, now: DateTime<Utc>, closed: &HashSet<String>) -> bool {
    fs::read_dir(path.with_extension("").join("subagents")).ok().is_some_and(|rd| {
        rd.flatten().any(|e| {
            let p = e.path();
            p.extension().is_some_and(|x| x == "jsonl")
                && !p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("agent-")).is_some_and(|id| closed.contains(id))
                && file_modified_within(&p, now, LIVE_ACTIVITY_SECS)
        })
    })
}

#[derive(Default)]
struct ClaudeWork {
    pending: HashMap<String, DateTime<Utc>>,
    output_paths: HashMap<String, Vec<PathBuf>>,
    unkeyed_paths: Vec<PathBuf>,
    closed: HashSet<String>,
}

impl ClaudeWork {
    fn launch(&mut self, id: Option<&str>, path: Option<&str>, ts: DateTime<Utc>) {
        if let Some(id) = id {
            self.closed.remove(id);
            self.pending.insert(id.to_owned(), ts);
            if let Some(path) = path {
                self.output_paths.entry(id.to_owned()).or_default().push(path.into());
            }
        } else if let Some(path) = path {
            self.unkeyed_paths.push(path.into());
        }
    }
}

fn parse_claude_work(tail: &str, mtime: DateTime<Utc>) -> ClaudeWork {
    let mut work = ClaudeWork::default();
    for line in tail.lines() {
        let launches = line.contains("toolUseResult")
            && quoted_spans(line).any(|s| matches!(s.trim(), "isAsync" | "async_launched" | "backgroundTaskId" | "backgroundOutputPath"));
        if !launches && !line.contains("<task-notification>") { continue; }
        let Ok(obj) = serde_json::from_str::<Value>(line) else { continue };
        if val_str(&obj, "type") == Some("assistant") || obj.pointer("/message/role").and_then(Value::as_str) == Some("assistant") { continue; }
        let ts = event_time(&obj, mtime);
        if let Some(tur) = obj.get("toolUseResult").filter(|v| v.is_object()) {
            let agent_id = val_str(tur, "agentId");
            let task_id = val_str(tur, "backgroundTaskId");
            if tur.get("isAsync").and_then(Value::as_bool) == Some(true) || val_str(tur, "status") == Some("async_launched") {
                work.launch(agent_id.or(task_id), val_str(tur, "outputFile"), ts);
            }
            if task_id.is_some() || tur.get("backgroundOutputPath").is_some() {
                work.launch(task_id.or(agent_id), val_str(tur, "backgroundOutputPath"), ts);
            }
        }
        claude_observe_task_notifications(&obj, &mut work);
    }
    work
}

fn claude_pending_state(work: &ClaudeWork, recent_sub: bool, now: DateTime<Utc>, age: i64) -> (bool, bool) {
    let bg = work.output_paths.values().flatten().chain(&work.unkeyed_paths)
        .any(|p| file_modified_within(p, now, LIVE_ACTIVITY_SECS));
    let pend = work.pending.values().any(|&t| (now - t).num_seconds() <= PENDING_TASK_MAX_SECS);
    (recent_sub || bg || (pend && age <= PENDING_TASK_MAX_SECS), pend || recent_sub || bg)
}

pub(crate) fn unquote_json_str(value: &Value) -> Option<String> {
    let raw = trim_ne(value.as_str()?)?;
    if raw.starts_with('"') && let Ok(parsed) = serde_json::from_str::<String>(raw) {
        return trim_ne(&parsed).map(str::to_owned);
    }
    Some(raw.to_owned())
}

pub(crate) fn short_activity_path(raw: &str) -> String {
    let t = raw.trim().trim_end_matches(['/', '\\']);
    t.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(t).to_owned()
}

fn first_activity_line(raw: &str, max_chars: usize) -> Option<String> {
    Some(clean_snippet(raw.lines().map(str::trim).find(|l| !l.is_empty())?, max_chars))
}

fn codex_command_preview(cmd: &Value) -> Option<String> {
    match cmd {
        Value::String(s) => first_activity_line(s, 72),
        Value::Array(a) => first_activity_line(&a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "), 72),
        _ => None,
    }
}

fn extract_live_activity(provider: ProviderKind, tail: &str) -> Option<String> {
    for line in tail.lines().rev().take(60) {
        let relevant = match provider {
            ProviderKind::Antigravity => line.contains("\"USER_INPUT\"") || line.contains("\"PLANNER_RESPONSE\"") || line.contains("\"ERROR_MESSAGE\""),
            ProviderKind::Claude => line.contains("\"assistant\"") || line.contains("\"user\"") || line.contains("\"system\""),
            ProviderKind::Codex => line.contains("\"payload\""),
        };
        if !relevant { continue; }
        let Ok(obj) = serde_json::from_str::<Value>(line) else { continue };
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let may_abort = match kind {
            "ERROR_MESSAGE" | "system" => true,
            "user" => line.contains("[Request interrupted"),
            "event_msg" => obj.pointer("/payload/type").and_then(Value::as_str) == Some("error"),
            _ => false,
        };
        if may_abort && serde_json::from_str::<TranscriptRow<'_>>(line).is_ok_and(|row| row.aborts_turn(provider)) { break; }
        match provider {
            ProviderKind::Antigravity => {
                if kind == "USER_INPUT" && !obj.get("source").and_then(Value::as_str).is_some_and(|s| s != "USER_EXPLICIT") { break; }
                if kind == "PLANNER_RESPONSE" && let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
                    if let Some(f) = calls.iter().rev().find_map(|tc| (tc.get("name").and_then(Value::as_str) == Some("update_focus")).then(|| tc.pointer("/args/focus").and_then(unquote_json_str).and_then(|s| first_activity_line(&s, 84))).flatten()) { return Some(f); }
                    for tc in calls.iter().rev() {
                        let name = tc.get("name").and_then(Value::as_str).unwrap_or("");
                        if name.is_empty() || name == "update_steps" { continue; }
                        let arg = |k| tc.get("args")?.get(k).and_then(unquote_json_str);
                        let detail = match name {
                            "run_command" => arg("toolSummary").or_else(|| arg("CommandLine")).and_then(|s| first_activity_line(&s, 76)),
                            "edit_file" | "write_file" => arg("Path").map(|p| format!("Edit {}", short_activity_path(&p))),
                            "read_file" => arg("Path").map(|p| format!("Read {}", short_activity_path(&p))),
                            "invoke_subagent" => arg("Role").and_then(|r| first_activity_line(&r, 64)).map(|r| format!("Subagent · {r}")),
                            "search_web" => arg("query").and_then(|q| first_activity_line(&q, 60)).map(|q| format!("Search · {q}")),
                            _ => Some(name.to_owned()),
                        };
                        if detail.is_some() { return detail; }
                    }
                }
            }
            ProviderKind::Claude => {
                if (kind == "system" && matches!(obj.get("subtype").and_then(Value::as_str), Some("stop_hook_summary" | "turn_duration")))
                    || (kind == "assistant" && matches!(obj.pointer("/message/stop_reason").and_then(Value::as_str), Some("end_turn" | "stop_sequence" | "max_tokens")))
                { break; }
                let content = obj.pointer("/message/content").and_then(Value::as_array);
                if kind == "user" && !content.is_some_and(|a| a.iter().any(|i| i.get("type").and_then(Value::as_str) == Some("tool_result"))) { break; }
                if kind == "assistant" && let Some(items) = content {
                    for item in items.iter().rev() {
                        if item.get("type").and_then(Value::as_str) != Some("tool_use") { continue; }
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        let inp = |k| item.get("input")?.get(k).and_then(Value::as_str);
                        if let Some(d) = inp("description").and_then(|s| first_activity_line(s, 84)) { return Some(d); }
                        let file = inp("file_path").or_else(|| inp("notebook_path"));
                        let detail = match name {
                            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => file.map(|p| format!("Edit {}", short_activity_path(p))),
                            "Read" => file.map(|p| format!("Read {}", short_activity_path(p))),
                            "Bash" => inp("command").and_then(|c| first_activity_line(c, 72)),
                            "Grep" | "Glob" => inp("pattern").and_then(|p| first_activity_line(p, 56)).map(|p| format!("{name} · {p}")),
                            "" => None,
                            _ => Some(name.to_owned()),
                        };
                        if detail.is_some() { return detail; }
                    }
                }
            }
            ProviderKind::Codex => {
                let Some(p) = obj.get("payload") else { continue };
                let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(ptype, "task_complete" | "turn_aborted" | "user_message") { break; }
                if matches!(ptype, "function_call" | "custom_tool_call") {
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                    let args = p.get("arguments").and_then(|v| match v { Value::String(s) => serde_json::from_str::<Value>(s).ok(), o if o.is_object() => Some(o.clone()), _ => None });
                    if let Some(a) = args.as_ref() {
                        if let Some(s) = a.get("toolSummary").or_else(|| a.get("description")).and_then(Value::as_str).and_then(|s| first_activity_line(s, 84)) { return Some(s); }
                        if let Some(c) = a.get("cmd").or_else(|| a.get("command")).and_then(codex_command_preview) { return Some(c); }
                        if let Some(fp) = a.get("path").or_else(|| a.get("file_path")).and_then(Value::as_str) { return Some(format!("{name} {}", short_activity_path(fp)).trim().to_owned()); }
                    }
                    if !name.is_empty() { return Some(name.to_owned()); }
                } else if ptype == "local_shell_call" {
                    if let Some(c) = p.pointer("/action/command").and_then(codex_command_preview) { return Some(c); }
                } else if matches!(ptype, "agent_message" | "message") && p.get("phase").and_then(Value::as_str) == Some("commentary") {
                    let msg = p.get("message").and_then(Value::as_str).and_then(|s| first_activity_line(s, 84))
                        .or_else(|| p.get("content").and_then(|c| extract_content_text(c, false)).and_then(|s| first_activity_line(&s, 84)));
                    if msg.is_some() { return msg; }
                }
            }
        }
    }
    None
}

fn latest_turn_event_from_line(provider: ProviderKind, line: &str, mtime: DateTime<Utc>) -> Option<TurnEvent> {
    if provider != ProviderKind::Antigravity && !line.contains("\"type\"") { return None; }
    let row: TranscriptRow<'_> = serde_json::from_str(line).ok()?;
    turn_event_from_row(provider, &row, mtime)
}

fn turn_event_from_row(provider: ProviderKind, row: &TranscriptRow<'_>, mtime: DateTime<Utc>) -> Option<TurnEvent> {
    let kind = OptStr::get(&row.kind).unwrap_or("");
    let ts_raw = OptStr::get(&row.timestamp).or_else(|| OptStr::get(&row.created_at));
    let mut completed = false;
    let window = match provider {
        ProviderKind::Claude if row.is_claude_meta_or_sidechain()
            || (kind == "user" && row.claude_content().is_some_and(claude_notification_content)) => return None,
        // Stops the reverse scan: neither completed nor live, instead of pinning the session "active".
        ProviderKind::Claude | ProviderKind::Codex if row.aborts_turn(provider) => None,
        ProviderKind::Claude => match kind {
            "system" if matches!(OptStr::get(&row.subtype), Some("stop_hook_summary" | "turn_duration")) => { completed = true; None }
            "assistant" => {
                let thinking = row.message.as_ref().and_then(|m| m.content.as_ref()).is_some_and(ContentField::is_thinking_only);
                let stop = row.message.as_ref().and_then(|m| OptStr::get(&m.stop_reason));
                completed = !thinking && matches!(stop, Some("end_turn" | "stop_sequence" | "max_tokens"));
                (!completed).then_some(LIVE_ACTIVITY_SECS)
            }
            "api-request" | "user" | "progress" => Some(LIVE_ACTIVITY_SECS),
            _ => return None,
        },
        ProviderKind::Codex => {
            let ptype = row.payload.as_ref().and_then(|p| OptStr::get(&p.kind)).unwrap_or("");
            let phase = row.payload.as_ref().and_then(|p| OptStr::get(&p.phase));
            match (kind, ptype) {
                ("event_msg", "task_complete" | "final_answer") | ("response_item", "final_answer") => { completed = true; None }
                ("event_msg", "turn_aborted") => None,
                ("response_item", "message") if row.payload.as_ref().and_then(|p| OptStr::get(&p.role))
                    .is_some_and(|role| !matches!(role, "user" | "assistant")) => return None,
                ("response_item", "message") | ("event_msg", "agent_message") => {
                    completed = phase == Some("final_answer");
                    (!completed).then_some(LIVE_ACTIVITY_SECS)
                }
                ("event_msg", "user_message" | "agent_reasoning" | "error")
                | ("response_item", "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" | "reasoning") => Some(LIVE_ACTIVITY_SECS),
                _ => return None,
            }
        }
        ProviderKind::Antigravity => match kind {
            "" => return None,
            "ERROR_MESSAGE" => None,
            "PLANNER_RESPONSE" => {
                let has_tools = antigravity_has_non_notify_tool_calls(row.tool_calls.as_deref());
                let has_text = row.content.as_ref().and_then(|c| c.extract_text(false)).is_some();
                let blocking_notify = antigravity_is_blocking_notify(row.tool_calls.as_deref());
                completed = !antigravity_running(row) && ((!has_tools && has_text) || blocking_notify);
                (!completed).then_some(LIVE_ACTIVITY_SECS)
            }
            "GENERIC" => Some(LIVE_ACTIVITY_SECS),
            _ if antigravity_running(row) => Some(LIVE_ACTIVITY_SECS),
            "USER_INPUT" => Some(20),
            _ => return None,
        },
    };
    Some(TurnEvent { activity: window.map(|w| (parse_rfc3339_utc(ts_raw, mtime), w)), completed })
}

fn antigravity_running(row: &TranscriptRow<'_>) -> bool {
    OptStr::get(&row.status).is_some_and(|s| s.eq_ignore_ascii_case("RUNNING") || s.eq_ignore_ascii_case("PENDING"))
}

impl TurnFacts {
    fn from_tail(provider: ProviderKind, tail: &str, mtime: SystemTime, path: &Path) -> Self {
        let mtime = system_time_to_utc(mtime);
        let (pending, mut event) = if provider == ProviderKind::Antigravity {
            let conv_id = path.ancestors().nth(3).filter(|_| path.ends_with(ANTIGRAVITY_TRANSCRIPT))
                .and_then(Path::file_name).and_then(|s| s.to_str());
            let (work, event) = parse_antigravity_work(tail, mtime, conv_id);
            (PendingWork::Antigravity(work), event)
        } else {
            let pending = if provider == ProviderKind::Claude { PendingWork::Claude(parse_claude_work(tail, mtime)) } else { PendingWork::Codex };
            (pending, tail.lines().rev().find_map(|l| latest_turn_event_from_line(provider, l, mtime)).unwrap_or_default())
        };
        if provider == ProviderKind::Antigravity && event.completed && antigravity_is_cron_turn(tail) { event.completed = false; }
        let live_activity = (!event.completed).then(|| extract_live_activity(provider, tail)).flatten();
        Self { event, pending, live_activity }
    }

    fn evaluate(&self, path: &Path, mtime: SystemTime, now: DateTime<Utc>, active_run: bool) -> SessionTurnState {
        if active_run { return SessionTurnState { is_live: true, turn_completed: false }; }
        let age = (now - system_time_to_utc(mtime)).num_seconds();
        let inactive = SessionTurnState { is_live: false, turn_completed: false };
        let (pending, unclosed) = match &self.pending {
            PendingWork::Codex if age > LIVE_ACTIVITY_SECS => return inactive,
            PendingWork::Codex => (false, false),
            // A task that is still pending settles the answer without scanning the subagent directory.
            PendingWork::Claude(work) if age <= PENDING_TASK_MAX_SECS && work.pending.values().any(|&t| (now - t).num_seconds() <= PENDING_TASK_MAX_SECS) => (true, true),
            PendingWork::Claude(work) => {
                let recent = claude_has_recent_subagent_file(path, now, &work.closed);
                if age > PENDING_TASK_MAX_SECS && !recent { return inactive; }
                claude_pending_state(work, recent, now, age)
            }
            PendingWork::Antigravity(work) => {
                if (!self.event.completed && self.event.activity.is_none())
                    || (age > CHILD_REFERENCE_SECS && !path.parent().and_then(Path::parent).is_some_and(|d| d.join("tasks").is_dir()))
                {
                    return inactive;
                }
                antigravity_pending_state(work, path, now, age, self.event.completed)
            }
        };
        let active_event = self.event.activity.is_some_and(|(ts, w)| age <= w && (now - ts).num_seconds() <= w);
        SessionTurnState { is_live: pending || active_event, turn_completed: self.event.completed && !pending && !unclosed }
    }
}

fn compute_status(updated_at: DateTime<Utc>, is_live: bool, now: DateTime<Utc>) -> String {
    if is_live { "active" } else if (now - updated_at).num_minutes() <= 30 { "recent" } else { "idle" }.into()
}

// --- Text cleanup, Hangul composition, and path/URI helpers ---

fn clean_snippet(raw: &str, max_chars: usize) -> String {
    clean_snippet_with_clip(raw, max_chars).0
}

fn clean_snippet_with_clip(raw: &str, max_chars: usize) -> (String, bool) {
    let (mut out, mut count) = (String::with_capacity(raw.len().min(max_chars.saturating_mul(4).saturating_add(4))), 0);
    for word in raw.split_whitespace() {
        if count > 0 {
            if count == max_chars { out.push('…'); return (out, true); }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count == max_chars { out.push('…'); return (out, true); }
            out.push(ch);
            count += 1;
        }
    }
    (out, false)
}

const BOILERPLATE_PREFIXES: &[&str] = &[
    "# AGENTS.md instructions", "<environment_context>", "<permissions instructions>",
    "<INSTRUCTIONS>", "<CONTEXT_SUMMARY>", "<local-command-caveat>", "<local-command-stdout>",
    "<command-name>", "<command-message>", "<system-reminder>", "<task-notification>",
    "<send_user_message_question_reply>", "<codex_internal_context", "<external_codex_apps_open_page",
    "<recommended_plugins", "Base directory for this skill:", "The following is a <SYSTEM_MESSAGE>",
    "The following is an <EPHEMERAL_MESSAGE>", "<EPHEMERAL_MESSAGE>", "<USER_SETTINGS_CHANGE>", "<message sender=",
];

fn is_boilerplate_user_text(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || BOILERPLATE_PREFIXES.iter().any(|p| t.starts_with(p))
}

const STRIP_TAG_BLOCKS: &[(&str, &str)] = &[
    ("<external_codex_apps_open_page", "</external_codex_apps_open_page>"),
    ("<recommended_plugins", "</recommended_plugins>"),
    ("<system-reminder>", "</system-reminder>"),
    ("<command-message>", "</command-message>"),
    ("<command-name>", "</command-name>"),
    ("The following is an <EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>"),
    ("<EPHEMERAL_MESSAGE>", "</EPHEMERAL_MESSAGE>"),
    ("<USER_SETTINGS_CHANGE>", "</USER_SETTINGS_CHANGE>"),
    ("<message sender=", "</message>"),
];

fn strip_user_request_tags(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains('<') { return trimmed.to_owned(); }
    let mut s = if let Some(start) = trimmed.find("<USER_REQUEST>") {
        let after = &trimmed[start + "<USER_REQUEST>".len()..];
        after.find("</USER_REQUEST>").map_or(after, |end| &after[..end]).trim().to_owned()
    } else { trimmed.to_owned() };
    if let Some(idx) = s.find("<ADDITIONAL_METADATA>") { s.truncate(idx); }
    for &(open, close) in STRIP_TAG_BLOCKS {
        while let Some(start) = s.find(open) {
            if let Some(rel) = s[start..].find(close) { s.replace_range(start..start + rel + close.len(), " "); }
            else { s.truncate(start); break; }
        }
    }
    while let Some(start) = s.find("<pasted_content") {
        let Some(gt) = s[start..].find('>') else { break };
        s.replace_range(start..start + gt + 1, "");
    }
    if s.contains("</pasted_content>") { s = s.replace("</pasted_content>", ""); }
    s.trim().to_owned()
}

pub(crate) fn compose_hangul(s: &str) -> String { compose_hangul_cow(s).into_owned() }

#[optimize(speed)]
fn compose_hangul_cow(s: &str) -> Cow<'_, str> {
    // Only conjoining jamo (U+1100..=U+11FF) can compose, and they all start with byte 0xE1 in UTF-8.
    if !s.as_bytes().contains(&0xE1) { return Cow::Borrowed(s); }
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const V_BASE: u32 = 0x1161;
    const T_BASE: u32 = 0x11A7;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let c = ch as u32;
        let composed = out.chars().next_back().map(|p| p as u32).and_then(|prev| {
            if (L_BASE..L_BASE + 19).contains(&prev) && (V_BASE..V_BASE + V_COUNT).contains(&c) {
                Some(S_BASE + ((prev - L_BASE) * V_COUNT + (c - V_BASE)) * T_COUNT)
            } else if (S_BASE..S_BASE + 19 * V_COUNT * T_COUNT).contains(&prev)
                && (prev - S_BASE).is_multiple_of(T_COUNT) && (T_BASE + 1..T_BASE + T_COUNT).contains(&c)
            { Some(prev + (c - T_BASE)) } else { None }
        });
        match composed.and_then(char::from_u32) { Some(syl) => { out.pop(); out.push(syl); } None => out.push(ch) }
    }
    Cow::Owned(out)
}

fn project_basename(cwd: Option<&str>) -> Option<String> { project_basename_in(cwd, dirs::home_dir().as_deref()) }

fn project_basename_in(cwd: Option<&str>, home: Option<&Path>) -> Option<String> {
    let raw = cwd?.trim();
    let c = match raw.trim_end_matches('/') { "" if raw.starts_with('/') => "/", t => t };
    if c.is_empty() { return None; }
    if c.contains("/scratch-workspaces/") { return Some("Claude Scratch".into()); }
    let base = |p: &str| Path::new(p).file_name().and_then(|n| n.to_str()).map(compose_hangul);
    if let Some((repo, _)) = agent_worktree(c) && let Some(name) = base(repo) { return Some(name); }
    if let Some((_, rest)) = c.split_once("/.codex/worktrees/") && let Some(repo) = rest.split('/').filter(|p| !p.is_empty()).nth(1) {
        return Some(compose_hangul(repo));
    }
    if home.is_some_and(|h| Path::new(c) == h) { return Some("Home".into()); }
    base(c)
}

fn agent_worktree(cwd: &str) -> Option<(&str, &Path)> {
    for root in Path::new(cwd.trim()).ancestors() {
        let parent = root.parent()?;
        let repo = if parent.ends_with(".nocap-worktrees") { parent.parent()? }
        else if parent.ends_with(".claude/worktrees") { parent.parent()?.parent()? }
        else { continue };
        return Some((repo.to_str()?, root));
    }
    None
}

fn deleted_worktree_repo(cwd: &str) -> Option<String> {
    let (repo, wt) = agent_worktree(cwd)?;
    (matches!(wt.try_exists(), Ok(false)) && Path::new(repo).is_dir()).then(|| repo.to_owned())
}

fn percent_decode_path(raw: &str) -> String {
    let (b, mut out, mut i) = (raw.as_bytes(), Vec::with_capacity(raw.len()), 0);
    let hex = |x: u8| (x as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && let (Some(hi), Some(lo)) = (hex(b[i + 1]), hex(b[i + 2])) {
            out.push(hi << 4 | lo); i += 3;
        } else { out.push(b[i]); i += 1; }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_path(path: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') { out.push(b as char); }
        else { let _ = write!(out, "%{b:02X}"); }
    }
    out
}

fn file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) { return None; }
    let dec = percent_decode_path(path);
    if dec.chars().any(char::is_control) { return None; }
    let t = dec.trim_end_matches('/');
    Some(if t.is_empty() { "/" } else { t }.to_owned())
}

fn antigravity_workspace_path(uris: &str) -> Option<String> {
    serde_json::from_str::<Value>(uris.trim()).ok()?.as_array()?.iter().filter_map(Value::as_str).find_map(file_uri_to_path)
}

// --- Message accumulator, file version cache, and path hints ---

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion { modified: SystemTime, len: u64, identity: (u64, u64) }
impl FileVersion {
    fn from_metadata(m: fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (m.dev(), m.ino())
        };
        #[cfg(not(unix))]
        let identity = (0, 0);
        Ok(Self { modified: m.modified()?, len: m.len(), identity })
    }
    fn of(path: &Path) -> Option<Self> { fs::metadata(path).ok().and_then(|m| Self::from_metadata(m).ok()) }
}

struct TranscriptFile { path: PathBuf, version: FileVersion }

#[derive(Clone, Default)]
struct FileFacts {
    head_read: bool,
    history_base: Option<HistoryBase>,
    thread_id: Option<String>,
    archived: bool,
    subagent: bool,
    background: bool,
    sdk_worker: bool,
}

#[derive(Clone, Deserialize)]
struct HistoryBase {
    thread_id: String,
    end_byte_offset: u64,
}

fn history_base(line: &str) -> Option<HistoryBase> {
    if !line.contains("\"history_base\"") { return None; }
    let mut row: Value = serde_json::from_str(line).ok()?;
    if row.get("type")? != "session_meta" { return None; }
    serde_json::from_value(row.get_mut("payload")?.get_mut("history_base")?.take()).ok()
}

type FactsMap = HashMap<PathBuf, (FileVersion, FileFacts)>;

fn file_facts() -> &'static Mutex<FactsMap> {
    static FACTS: OnceLock<Mutex<FactsMap>> = OnceLock::new();
    FACTS.get_or_init(Mutex::default)
}

impl TranscriptFile {
    fn facts(&self) -> Option<FileFacts> {
        let map = file_facts().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&self.path).filter(|(v, _)| *v == self.version).map(|(_, f)| f.clone())
    }

    fn remember_facts(&self, mut facts: FileFacts) {
        let mut map = file_facts().lock().unwrap_or_else(|e| e.into_inner());
        if !facts.head_read && let Some((v, previous)) = map.get(&self.path) && *v == self.version && previous.head_read {
            facts.head_read = true;
            facts.history_base.clone_from(&previous.history_base);
        }
        map.insert(self.path.clone(), (self.version, facts));
    }

    fn claude_candidate(&self, indexes: &SessionIndexes, tracker: &TrackerSnapshot) -> bool {
        let id = file_stem_str(&self.path);
        !indexes.claude_desktop.get(&id).is_some_and(|m| m.is_archived)
            && self.facts().is_none_or(|f| !f.background && (!f.sdk_worker || tracker.for_session(ProviderKind::Claude, &id).0))
    }
}

#[derive(Debug, Clone, Default)]
struct SearchCorpus {
    user_prompts: Vec<String>,
    assistant_chunks: Vec<String>,
    user_evicted: bool,
    assistant_evicted: bool,
}
struct SummaryFacts { base: SessionSummary, sdk_worker: bool, search: SearchCorpus }
struct ParsedTranscript {
    facts: SummaryFacts,
    earlier_requests: Vec<SessionMessage>,
    messages: Vec<SessionMessage>,
    items: Vec<chat_protocol::ChatItem>,
    latest_plan: Vec<chat_protocol::PlanStep>,
    turn_tail: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseMessages { SummaryOnly, SearchFull, DetailCapped, All }

impl ParseMessages {
    fn rich(self, id: &str, mtime: SystemTime) -> Option<crate::session_rich::RichItemAcc> {
        matches!(self, Self::DetailCapped | Self::All).then(|| {
            crate::session_rich::RichItemAcc::new(id.to_owned(), system_time_to_utc(mtime).to_rfc3339()).messages_only(self == Self::All)
        })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum LastRole { None, User, Assistant }
enum MessageStore { None, Capped(VecDeque<SessionMessage>, usize), All(Vec<SessionMessage>) }

const SUMMARY_USER_HEAD_KEEP: usize = 24;
const SUMMARY_USER_TAIL_KEEP: usize = 64;
const SUMMARY_ASSISTANT_TAIL_KEEP: usize = 24;
const FULL_USER_HEAD_KEEP: usize = 64;
const FULL_USER_TAIL_KEEP: usize = 512;
const FULL_ASSISTANT_TAIL_KEEP: usize = 256;
const CORPUS_USER_CHARS: usize = 1200;
const CORPUS_ASSISTANT_CHARS: usize = 420;
const CORPUS_FULL_USER_CHARS: usize = 4000;
const CORPUS_FULL_ASSISTANT_CHARS: usize = 1600;

struct SearchCorpusAcc {
    user_head: Vec<String>,
    user_tail: VecDeque<String>,
    assistant_tail: VecDeque<String>,
    user_head_cap: usize,
    user_tail_cap: usize,
    assistant_tail_cap: usize,
    user_char_cap: usize,
    assistant_char_cap: usize,
    user_evicted: bool,
    assistant_evicted: bool,
}

impl SearchCorpusAcc {
    fn new(full: bool) -> Self {
        let (uh, ut, at, uc, ac) = if full {
            (FULL_USER_HEAD_KEEP, FULL_USER_TAIL_KEEP, FULL_ASSISTANT_TAIL_KEEP, CORPUS_FULL_USER_CHARS, CORPUS_FULL_ASSISTANT_CHARS)
        } else {
            (SUMMARY_USER_HEAD_KEEP, SUMMARY_USER_TAIL_KEEP, SUMMARY_ASSISTANT_TAIL_KEEP, CORPUS_USER_CHARS, CORPUS_ASSISTANT_CHARS)
        };
        Self {
            user_head: Vec::new(),
            user_tail: VecDeque::new(),
            assistant_tail: VecDeque::new(),
            user_head_cap: uh,
            user_tail_cap: ut,
            assistant_tail_cap: at,
            user_char_cap: uc,
            assistant_char_cap: ac,
            user_evicted: false,
            assistant_evicted: false,
        }
    }

    fn push(&mut self, is_user: bool, raw: &str) {
        let max_chars = if is_user { self.user_char_cap } else { self.assistant_char_cap };
        let (snippet, clipped) = clean_snippet_with_clip(&compose_hangul_cow(raw), max_chars);
        if snippet.is_empty() { return; }
        if is_user {
            self.user_evicted |= clipped;
            if self.user_tail.back().is_some_and(|p| p == &snippet)
                || (self.user_tail.is_empty() && self.user_head.last().is_some_and(|p| p == &snippet))
            {
                return;
            }
            if self.user_head.len() < self.user_head_cap {
                self.user_head.push(snippet);
            } else {
                if self.user_tail.len() >= self.user_tail_cap {
                    self.user_tail.pop_front();
                    self.user_evicted = true;
                }
                self.user_tail.push_back(snippet);
            }
        } else {
            self.assistant_evicted |= clipped;
            if self.assistant_tail.back().is_some_and(|p| p == &snippet) { return; }
            if self.assistant_tail.len() >= self.assistant_tail_cap {
                self.assistant_tail.pop_front();
                self.assistant_evicted = true;
            }
            self.assistant_tail.push_back(snippet);
        }
    }

    fn finish(mut self) -> SearchCorpus {
        self.user_head.extend(self.user_tail);
        SearchCorpus {
            user_prompts: self.user_head,
            assistant_chunks: self.assistant_tail.into_iter().collect(),
            user_evicted: self.user_evicted,
            assistant_evicted: self.assistant_evicted,
        }
    }
}

struct MessageAcc {
    store: MessageStore,
    earlier_requests: Vec<SessionMessage>,
    corpus: SearchCorpusAcc,
    first_user_title: Option<String>,
    last_user: Option<String>,
    last_assistant: Option<String>,
    last_assistant_ts: Option<Option<String>>,
    last_ts: Option<DateTime<Utc>>,
    last_role: LastRole,
    count: usize,
}

impl MessageAcc {
    fn new(mode: ParseMessages) -> Self {
        let store = match mode {
            ParseMessages::SummaryOnly | ParseMessages::SearchFull => MessageStore::None,
            ParseMessages::DetailCapped => MessageStore::Capped(VecDeque::with_capacity(80), 80),
            ParseMessages::All => MessageStore::All(Vec::new()),
        };
        let mut corpus = SearchCorpusAcc::new(mode == ParseMessages::DetailCapped);
        if mode == ParseMessages::SearchFull {
            corpus.user_head_cap = usize::MAX;
            corpus.assistant_tail_cap = usize::MAX;
            corpus.user_char_cap = usize::MAX;
            corpus.assistant_char_cap = usize::MAX;
        }
        Self {
            store,
            earlier_requests: Vec::new(),
            corpus,
            first_user_title: None,
            last_user: None,
            last_assistant: None,
            last_assistant_ts: None,
            last_ts: None,
            last_role: LastRole::None,
            count: 0,
        }
    }

    fn push(&mut self, is_user: bool, text: String, ts: Option<String>, model: Option<String>, merge: bool) {
        if is_user {
            if self.first_user_title.is_none() { self.first_user_title = Some(clean_snippet(&text, 72)); }
            self.last_role = LastRole::User;
        } else {
            if merge && self.last_role == LastRole::Assistant && self.last_assistant_ts.as_ref() == Some(&ts) {
                if let Some(p) = self.last_assistant.as_mut() { p.push_str("\n\n"); p.push_str(&text); }
                let tail = match &mut self.store { MessageStore::None => None, MessageStore::Capped(q, _) => q.back_mut(), MessageStore::All(v) => v.last_mut() };
                if let Some(last) = tail { last.text.push_str("\n\n"); last.text.push_str(&text); }
                if let Some(last_chunk) = self.corpus.assistant_tail.back_mut() {
                    // Claude can split one answer into many rows. Don't rescan an uncapped prefix for every row.
                    if self.corpus.assistant_char_cap == usize::MAX {
                        for word in compose_hangul_cow(&text).split_whitespace() {
                            last_chunk.push(' ');
                            last_chunk.push_str(word);
                        }
                        return;
                    }
                    let merged = format!("{last_chunk} {}", compose_hangul_cow(&text));
                    let (snippet, clipped) = clean_snippet_with_clip(&merged, self.corpus.assistant_char_cap);
                    self.corpus.assistant_evicted |= clipped;
                    *last_chunk = snippet;
                }
                return;
            }
            self.last_role = LastRole::Assistant;
            self.last_assistant_ts = Some(ts.clone());
        }
        self.corpus.push(is_user, &text);
        if let Some(dt) = ts.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) { self.last_ts = Some(dt.with_timezone(&Utc)); }
        self.count += 1;
        let slot = if is_user { &mut self.last_user } else { &mut self.last_assistant };
        if matches!(self.store, MessageStore::None) {
            *slot = Some(text);
        } else {
            *slot = Some(text.clone());
            let msg = SessionMessage { role: if is_user { "user" } else { "assistant" }.into(), text, timestamp: ts, model };
            match &mut self.store {
                MessageStore::None => {}
                MessageStore::Capped(q, cap) => {
                    if q.len() == *cap && let Some(old) = q.pop_front().filter(|m| m.role == "user") {
                        // Keep the original goal and latest request for a handover.
                        self.earlier_requests.truncate(1);
                        self.earlier_requests.push(old);
                    }
                    q.push_back(msg);
                }
                MessageStore::All(v) => v.push(msg),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        self, mtime: SystemTime, provider: ProviderKind, id: String, resume_id: Option<String>,
        fallback_title: String, project: Option<String>, cwd: Option<String>, model: Option<String>,
        native_app: &str, is_background_worker: bool, cli_resumable: bool, sdk_worker: bool, turn_tail: Option<String>,
        rich: Option<(Vec<chat_protocol::ChatItem>, Vec<chat_protocol::PlanStep>)>,
    ) -> Option<ParsedTranscript> {
        let last_user = self.last_user?;
        let provider_name = match provider { ProviderKind::Codex => "OpenAI Codex", ProviderKind::Claude => "Claude", ProviderKind::Antigravity => "Antigravity" };
        let title = self.first_user_title.or_else(|| project.clone()).unwrap_or(fallback_title);
        let messages = match self.store { MessageStore::None => Vec::new(), MessageStore::Capped(q, _) => q.into_iter().collect(), MessageStore::All(v) => v };
        let mut earlier_requests = self.earlier_requests;
        if earlier_requests.len() > 1 && messages.iter().any(|m| m.role == "user") { earlier_requests.truncate(1); }
        for request in &mut earlier_requests {
            request.text = crate::session_rich::clip_string(std::mem::take(&mut request.text), crate::session_rich::NATIVE_MESSAGE_MAX_CHARS);
        }
        let (items, latest_plan) = rich.unwrap_or_default();
        let search = self.corpus.finish();
        Some(ParsedTranscript {
            facts: SummaryFacts {
                sdk_worker,
                search,
                base: SessionSummary {
                    id, resume_id, provider, provider_name: provider_name.into(), title, project, cwd,
                    last_user_message: Some(clean_snippet(&last_user, 140)),
                    last_assistant_message: self.last_assistant.map(|t| clean_snippet(&t, 160)),
                    updated_at: self.last_ts.unwrap_or_else(|| system_time_to_utc(mtime)),
                    revision: 0, status: String::new(), message_count: self.count, model, native_app: native_app.into(),
                    profile_label: None, is_background_worker, turn_completed: false, cli_resumable, live_activity: None,
                },
            },
            earlier_requests,
            messages,
            items,
            latest_plan,
            turn_tail,
        })
    }
}

struct CachedDetail {
    facts: SummaryFacts,
    turn: TurnFacts,
    earlier_requests: Vec<SessionMessage>,
    messages: Arc<[SessionMessage]>,
    items: Arc<[chat_protocol::ChatItem]>,
    latest_plan: Arc<[chat_protocol::PlanStep]>,
}

type CachedSummary = (SummaryFacts, Arc<TurnFacts>);

struct CacheEntry {
    version: FileVersion,
    summary: OnceLock<Option<CachedSummary>>,
    full_search: OnceLock<Option<CachedSummary>>,
    detail: Mutex<Option<(FileVersion, Option<Arc<CachedDetail>>)>>,
    loading: Mutex<()>,
}

#[derive(PartialEq, Eq)]
struct RevFingerprint {
    version: FileVersion,
    status: String,
    turn_completed: bool,
    live_activity: Option<String>,
    active_run: bool,
}

type SessionRevMap = HashMap<(ProviderKind, String), (RevFingerprint, u64)>;
type SessionEntryMap = HashMap<PathBuf, (Instant, Arc<CacheEntry>)>;
type TimedHashMapCache<T> = OnceLock<Mutex<(Option<Instant>, Arc<HashMap<String, T>>)>>;

fn next_session_revision(provider: ProviderKind, id: &str, fp: RevFingerprint) -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: OnceLock<AtomicU64> = OnceLock::new();
    static MAP: OnceLock<Mutex<SessionRevMap>> = OnceLock::new();
    let counter = COUNTER.get_or_init(|| {
        let now_ms = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as u64);
        // Fits safely under JS Number.MAX_SAFE_INTEGER (2^53 - 1) while increasing across restarts.
        AtomicU64::new(now_ms.saturating_mul(1_000))
    });
    let mut map = MAP.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    let key = (provider, id.to_owned());
    if let Some((prev, rev)) = map.get(&key)
        && (*prev == fp || (fp.version.modified, fp.version.len) < (prev.version.modified, prev.version.len))
    {
        return *rev;
    }
    let rev = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if map.len() >= SESSION_CACHE_CAP && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, (fp, rev));
    rev
}

const ENTRY_SWEEP_EVERY: Duration = Duration::from_secs(300);

fn session_entries() -> &'static Mutex<SessionEntryMap> {
    static CACHE: OnceLock<Mutex<SessionEntryMap>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// Parses of agent runs, kept apart so that they never push out the user's own chats.
fn worker_entries() -> &'static Mutex<SessionEntryMap> {
    static CACHE: OnceLock<Mutex<SessionEntryMap>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// Frees parses of deleted transcripts not used since `cutoff`. Files are checked without holding the lock.
fn drop_missing_entries(cache: &Mutex<SessionEntryMap>, cutoff: Instant) {
    let idle: Vec<PathBuf> = cache.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(_, (used, _))| *used <= cutoff).map(|(p, _)| p.clone()).collect();
    let missing: Vec<PathBuf> = idle.into_iter().filter(|p| matches!(p.try_exists(), Ok(false))).collect();
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    let freed: Vec<_> = missing.iter().filter_map(|p| if g.get(p).is_some_and(|(used, _)| *used <= cutoff) { g.remove(p) } else { None }).collect();
    drop(g);
    drop(freed); // Large parses are freed after the lock is released.
}

fn sweep_session_entries() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let Ok(mut last) = LAST.try_lock() else { return };
        if last.is_some_and(|t| now.saturating_duration_since(t) < ENTRY_SWEEP_EVERY) { return; }
        *last = Some(now);
    }
    let paths: Vec<_> = file_facts().lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(p, (v, _))| (p.clone(), *v)).collect();
    let missing: Vec<_> = paths.into_iter().filter(|(p, _)| matches!(p.try_exists(), Ok(false))).collect();
    let mut facts = file_facts().lock().unwrap_or_else(|e| e.into_inner());
    for (path, version) in missing {
        if facts.get(&path).is_some_and(|(v, _)| *v == version) { facts.remove(&path); }
    }
    drop(facts);
    if let Some(cutoff) = now.checked_sub(ENTRY_SWEEP_EVERY) {
        for cache in [session_entries(), worker_entries()] { drop_missing_entries(cache, cutoff); }
    }
}

fn insert_entry(entries: &mut SessionEntryMap, path: &Path, entry: Arc<CacheEntry>) {
    if entries.len() >= SESSION_CACHE_CAP && !entries.contains_key(path) {
        // Evict a small batch so a scan past the cap does not search the whole map on every insert.
        let mut ages: Vec<Instant> = entries.values().map(|(used, _)| *used).collect();
        let cutoff = *ages.select_nth_unstable(SESSION_CACHE_CAP / 64).1;
        entries.retain(|_, (used, _)| *used > cutoff);
    }
    entries.insert(path.to_owned(), (Instant::now(), entry));
}

fn cache_entry(file: &TranscriptFile) -> Arc<CacheEntry> {
    let worker = file.facts().is_some_and(|f| f.background || f.sdk_worker);
    let cache = if worker { worker_entries() } else { session_entries() };
    let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((used, entry)) = entries.get_mut(&file.path) && entry.version == file.version {
        *used = Instant::now(); return Arc::clone(entry);
    }
    let entry = Arc::new(CacheEntry { version: file.version, summary: OnceLock::new(), full_search: OnceLock::new(), detail: Mutex::new(None), loading: Mutex::new(()) });
    insert_entry(&mut entries, &file.path, Arc::clone(&entry));
    entry
}

impl CacheEntry {
    fn read<'a, T>(&self, slot: &'a OnceLock<T>, read: impl FnOnce() -> io::Result<T>) -> io::Result<&'a T> {
        if let Some(v) = slot.get() { return Ok(v); }
        let _g = self.loading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = slot.get() { return Ok(v); }
        let v = read()?;
        Ok(slot.get_or_init(|| v))
    }

    fn detail_version(&self) -> Option<FileVersion> {
        self.detail.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(v, _)| *v)
    }

    fn read_detail(
        &self,
        version: FileVersion,
        load: impl FnOnce() -> io::Result<Option<CachedDetail>>,
    ) -> io::Result<Option<Arc<CachedDetail>>> {
        if let Some((v, cached)) = self.detail.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && *v == version
        {
            return Ok(cached.clone());
        }
        let _g = self.loading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((v, cached)) = self.detail.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && *v == version
        {
            return Ok(cached.clone());
        }
        let loaded = load()?.map(Arc::new);
        *self.detail.lock().unwrap_or_else(|e| e.into_inner()) = Some((version, loaded.clone()));
        Ok(loaded)
    }
}

fn path_hints() -> &'static Mutex<HashMap<(ProviderKind, String), PathBuf>> {
    static HINTS: OnceLock<Mutex<HashMap<(ProviderKind, String), PathBuf>>> = OnceLock::new();
    HINTS.get_or_init(Mutex::default)
}

fn remember_path_hint(provider: ProviderKind, id: &str, path: &Path) {
    let key = (provider, id.to_owned());
    if let Ok(mut g) = path_hints().lock() {
        if g.get(&key).is_some_and(|known| known.as_path() == path) { return; }
        if g.len() >= SESSION_CACHE_CAP && !g.contains_key(&key) { g.clear(); }
        g.insert(key, path.to_owned());
    }
}

fn lookup_path_hint(provider: ProviderKind, id: &str) -> Option<TranscriptFile> {
    let path = path_hints().lock().ok()?.get(&(provider, id.to_owned()))?.clone();
    Some(TranscriptFile { version: FileVersion::of(&path)?, path })
}

// --- SQLite, stamped, and per-file caches ---

type FileCache<T> = OnceLock<Mutex<HashMap<PathBuf, (FileVersion, Option<T>)>>>;

fn cached_file<T: Clone>(cache: &'static FileCache<T>, path: &Path, ver: FileVersion, cap: usize, load: impl FnOnce() -> Option<T>) -> Option<T> {
    let lock = cache.get_or_init(Mutex::default);
    if let Ok(g) = lock.lock() && let Some((v, val)) = g.get(path) && *v == ver { return val.clone(); }
    let val = load();
    if let Ok(mut g) = lock.lock() { if g.len() >= cap && !g.contains_key(path) { g.clear(); } g.insert(path.to_owned(), (ver, val.clone())); }
    val
}

#[cfg(test)]
type IndexCache<T> = OnceLock<Mutex<(Option<Instant>, Arc<HashMap<String, T>>)>>;
#[cfg(test)]
fn cached_sqlite_index<T>(cache: &'static IndexCache<T>, load: impl FnOnce() -> Option<HashMap<String, T>>) -> Arc<HashMap<String, T>> {
    let mut c = cache.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if c.0.is_some_and(|u| now < u) { return Arc::clone(&c.1); }
    match load() { Some(m) => *c = (Some(now + Duration::from_secs(15)), Arc::new(m)), None => c.0 = Some(now + Duration::from_secs(2)) }
    Arc::clone(&c.1)
}

type StampedCache<T> = OnceLock<Mutex<(Option<Instant>, Vec<Option<FileVersion>>, Arc<T>)>>;

fn cached_stamped<T: Default>(cache: &'static StampedCache<T>, ttl: Duration, stamp_fn: impl FnOnce() -> Vec<Option<FileVersion>>, load: impl FnOnce() -> Option<T>) -> Arc<T> {
    let mut g = cache.get_or_init(|| Mutex::new((None, Vec::new(), Arc::new(T::default())))).lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if g.0.is_some_and(|u| now < u) { return Arc::clone(&g.2); }
    let stamp = stamp_fn();
    if g.0.is_some() && !stamp.is_empty() && g.1 == stamp { g.0 = Some(now + ttl); return Arc::clone(&g.2); }
    match load() { Some(val) => *g = (Some(now + ttl), stamp, Arc::new(val)), None => g.0 = Some(now + Duration::from_secs(2)) }
    Arc::clone(&g.2)
}

fn sqlite_versions(db: &Path) -> [Option<FileVersion>; 2] {
    [FileVersion::of(db), FileVersion::of(&PathBuf::from(format!("{}-wal", db.display())))]
}

fn query_sqlite_readonly(db: &Path, sql: &str) -> Option<String> {
    if !db.is_file() { return Some(String::new()); }
    let run = |target: &std::ffi::OsStr| {
        let out = std::process::Command::new("/usr/bin/sqlite3").args(["-readonly", "-separator", "\t"]).arg(target).arg(sql).stdin(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    run(db.as_os_str()).or_else(|| run(format!("file:{}?immutable=1", percent_encode_path(db.to_str()?)).as_ref()))
}

fn sql_one_line(col: &str) -> String {
    format!("substr(replace(replace(replace(coalesce({col}, ''), char(13), ' '), char(10), ' '), char(9), ' '), 1, 400)")
}

fn normalize_lookup_path(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty() { if raw.trim().starts_with('/') { "/".into() } else { String::new() } } else { compose_hangul(t) }
}

fn project_name_for_cwd<'a>(roots: &'a HashMap<String, String>, cwd: &str) -> Option<&'a String> {
    agent_worktree(cwd).and_then(|(repo, _)| roots.get(&normalize_lookup_path(repo))).or_else(|| roots.get(&normalize_lookup_path(cwd)))
}

// --- 1. OpenAI Codex ---

fn codex_payload_flags(p: &CodexPayload<'_>) -> (bool, bool) {
    codex_flags(p.source.as_ref(), OptStr::get(&p.thread_source), OptStr::get(&p.originator))
}

fn codex_flags(source: Option<&Value>, thread_source: Option<&str>, originator: Option<&str>) -> (bool, bool) {
    let is_sub = thread_source == Some("subagent")
        || source.and_then(Value::as_object).is_some_and(|m| m.contains_key("subagent"));
    let has_sub = |s: &str| s.to_ascii_lowercase().contains("subagent");
    let headless = source.is_some_and(|src| {
        src.as_str().is_some_and(|s| s.eq_ignore_ascii_case("exec") || has_sub(s))
            || src.as_object().is_some_and(|m| m.contains_key("subagent"))
    }) || originator.is_some_and(|o| o.eq_ignore_ascii_case("codex_exec") || has_sub(o));
    (is_sub, is_sub || headless)
}

fn codex_head_flags(path: &Path) -> io::Result<FileFacts> {
    let mut line = Vec::new();
    open_lines(path)?.read_until(b'\n', &mut line)?;
    Ok(codex_line_facts(&lossy_line(&line)))
}

fn codex_line_facts(line: &str) -> FileFacts {
    if let Ok(row) = serde_json::from_str::<TranscriptRow<'_>>(line)
        && OptStr::get(&row.kind) == Some("session_meta") && let Some(p) = row.payload
    {
        let (subagent, background) = codex_payload_flags(&p);
        let thread_id = OptStr::get(&p.id).or_else(|| OptStr::get(&p.session_id)).map(str::to_owned);
        return FileFacts { head_read: true, thread_id, subagent, background, history_base: history_base(line), ..Default::default() };
    }
    FileFacts { head_read: true, ..Default::default() }
}

fn codex_facts(file: &TranscriptFile, index: &CodexIndex) -> FileFacts {
    let stem = file_stem_str(&file.path);
    let id = index.thread_for_stem(&stem);
    let cached = file.facts();
    let mut facts = if let Some(id) = &id && let Some(meta) = index.threads.get(id)
        && meta.rollout.as_deref() == Some(stem.as_str()) && let Some((subagent, background)) = meta.flags
    {
        FileFacts { thread_id: Some(id.clone()), subagent, background, ..cached.unwrap_or_default() }
    } else if let Some(facts) = cached {
        facts
    } else {
        let Ok(facts) = codex_head_flags(&file.path) else { return FileFacts::default() };
        facts
    };
    facts.thread_id = facts.thread_id.or(id);
    facts.archived = facts.thread_id.as_ref().and_then(|id| index.threads.get(id)).is_some_and(|m| m.archived);
    file.remember_facts(facts.clone());
    facts
}

fn codex_candidate(file: &TranscriptFile, index: &CodexIndex, include_background: bool) -> bool {
    let f = codex_facts(file, index);
    !f.subagent && (include_background || (!f.archived && !f.background))
}

fn jsonl_path(path: &Path, allow_zst: bool) -> bool {
    path.extension().is_some_and(|e| e == "jsonl") || (allow_zst && compressed(path))
}

fn collect_jsonl_recursive(dir: &Path, depth: usize, allow_zst: bool, out: &mut Vec<TranscriptFile>) {
    if depth == 0 { return; }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let (is_dir, meta) = match entry.file_type() {
            Ok(ft) if !ft.is_symlink() => {
                if ft.is_dir() { (true, None) }
                else if ft.is_file() && jsonl_path(&path, allow_zst) { (false, entry.metadata().ok()) }
                else { continue }
            }
            _ => match fs::metadata(&path) { Ok(m) => (m.is_dir(), Some(m)), Err(_) => continue },
        };
        if is_dir {
            if depth > 1 { collect_jsonl_recursive(&path, depth - 1, allow_zst, out); }
        } else if jsonl_path(&path, allow_zst) && let Some(v) = meta.and_then(|m| FileVersion::from_metadata(m).ok()) {
            out.push(TranscriptFile { path, version: v });
        }
    }
}

fn sorted_codex_files(home: &Path, index: &CodexIndex) -> Vec<TranscriptFile> {
    let mut files = Vec::new();
    collect_jsonl_recursive(&home.join(".codex/sessions"), 4, true, &mut files);
    let mut newest = HashMap::<String, TranscriptFile>::new();
    for file in files {
        let stem = file_stem_str(&file.path);
        let thread = index.thread_for_stem(&stem).unwrap_or_else(|| stem.clone());
        let indexed = index.threads.get(&thread).and_then(|m| m.rollout.as_deref());
        if let Some(old) = newest.get_mut(&thread) {
            let prior = file_stem_str(&old.path);
            let priority = |name: &str, path: &Path| (indexed == Some(name), name.to_owned(), !compressed(path));
            if priority(&stem, &file.path) > priority(&prior, &old.path) { *old = file; }
        } else {
            newest.insert(thread, file);
        }
    }
    let mut files: Vec<_> = newest.into_values().collect();
    files.sort_by(|a, b| b.version.modified.cmp(&a.version.modified).then_with(|| b.path.cmp(&a.path)));
    files
}

fn file_stem_str(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
    if compressed(path) { stem.strip_suffix(".jsonl").unwrap_or(stem).to_owned() } else { stem.to_owned() }
}

#[derive(Debug, Clone, Default, PartialEq)]
struct CodexDesktopMeta {
    title: Option<String>, archived: bool, cwd: Option<String>, project_name: Option<String>,
    rollout: Option<String>, flags: Option<(bool, bool)>,
}
#[derive(Default)]
struct CodexIndex {
    threads: HashMap<String, CodexDesktopMeta>,
    roots: HashMap<String, String>,
    by_rollout: HashMap<String, String>,
}

impl CodexIndex {
    fn thread_for_stem(&self, stem: &str) -> Option<String> {
        self.by_rollout.get(stem).cloned().or_else(|| extract_codex_thread_uuid(stem))
    }
}

fn parse_codex_threads(rows: &str) -> HashMap<String, CodexDesktopMeta> {
    rows.lines().filter_map(|line| {
        let mut c = line.split('\t');
        let (id, name, title, archived, cwd) = (c.next()?.trim(), c.next()?, c.next()?, c.next()?, c.next()?.trim());
        if id.is_empty() { return None; }
        let project_name = c.next().and_then(trim_ne).map(compose_hangul);
        let title = Some(clean_snippet(name, 72)).filter(|n| !n.is_empty()).or_else(|| {
            let p = strip_user_request_tags(title);
            (!is_boilerplate_user_text(&p)).then(|| clean_snippet(&p, 72)).filter(|t| !t.is_empty())
        });
        Some((id.to_owned(), CodexDesktopMeta { title, archived: archived.trim().parse::<i64>().is_ok_and(|v| v != 0), cwd: (!cwd.is_empty()).then(|| cwd.to_owned()), project_name, ..Default::default() }))
    }).collect()
}

fn parse_codex_project_roots(rows: &str) -> HashMap<String, String> {
    rows.lines().filter_map(|line| {
        let (path, name) = line.split_once('\t')?;
        let (key, label) = (normalize_lookup_path(path), compose_hangul(name.trim()));
        (!key.is_empty() && !label.is_empty()).then_some((key, label))
    }).collect()
}

fn read_codex_index(db: &Path) -> Option<CodexIndex> {
    let q_proj = format!("SELECT t.id, {}, {}, t.archived, {}, {} FROM threads t LEFT JOIN projects p ON p.id = t.project_id;", sql_one_line("t.name"), sql_one_line("t.title"), sql_one_line("t.cwd"), sql_one_line("p.name"));
    let legacy = |n| format!("SELECT id, {}, {}, archived, {} FROM threads;", sql_one_line(n), sql_one_line("title"), sql_one_line("cwd"));
    let mut threads = query_sqlite_readonly(db, &q_proj).or_else(|| query_sqlite_readonly(db, &legacy("name"))).or_else(|| query_sqlite_readonly(db, &legacy("NULL"))).map(|r| parse_codex_threads(&r))?;
    if let Some(rows) = query_sqlite_readonly(db, "SELECT id, rollout_path, source, thread_source, originator FROM threads;")
        .or_else(|| query_sqlite_readonly(db, "SELECT id, rollout_path FROM threads;"))
    {
        for row in rows.lines() {
            let mut cols = row.split('\t');
            let Some(meta) = cols.next().and_then(|id| threads.get_mut(id)) else { continue };
            let Some(path) = cols.next().and_then(trim_ne) else { continue };
            meta.rollout = Some(file_stem_str(Path::new(path)));
            if let Some(raw) = cols.next() {
                let source = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()));
                meta.flags = Some(codex_flags(Some(&source), cols.next(), cols.next()));
            }
        }
    }
    let roots = query_sqlite_readonly(db, &format!("SELECT {}, {} FROM project_roots r JOIN projects p ON p.id = r.project_id WHERE length(trim(p.name)) > 0;", sql_one_line("r.path"), sql_one_line("p.name")))
        .map(|r| parse_codex_project_roots(&r)).unwrap_or_default();
    if !roots.is_empty() {
        for m in threads.values_mut() {
            if m.project_name.is_none() && let Some(cwd) = m.cwd.as_deref() { m.project_name = project_name_for_cwd(&roots, cwd).cloned(); }
        }
    }
    let by_rollout = threads.iter().filter_map(|(id, m)| Some((m.rollout.clone()?, id.clone()))).collect();
    Some(CodexIndex { threads, roots, by_rollout })
}

fn load_codex_index() -> Arc<CodexIndex> {
    static CACHE: StampedCache<CodexIndex> = OnceLock::new();
    let Some(db) = dirs::home_dir().map(|h| h.join(".codex/state_5.sqlite")) else { return Arc::default() };
    cached_stamped(&CACHE, Duration::from_secs(15), || sqlite_versions(&db).to_vec(), || read_codex_index(&db))
}

fn codex_part_id(stem: &str) -> &str {
    stem.get(stem.len().saturating_sub(36)..).unwrap_or(stem)
}

fn read_codex_bases(file: &TranscriptFile, base: HistoryBase, mut on_line: impl FnMut(&str)) {
    let Some(root) = file.path.ancestors().find(|p| p.ends_with(".codex")) else { return };
    let mut seen = HashSet::from([codex_part_id(&file_stem_str(&file.path)).to_owned()]);
    let mut chain = Vec::new();
    let mut next = Some(base);
    while let Some(base) = next {
        if !seen.insert(base.thread_id.clone()) { break; }
        let Some(parent) = ["sessions", "archived_sessions"].into_iter().find_map(|dir| {
            find_jsonl_recursive(&root.join(dir), 4, true, &|stem| codex_part_id(stem) == base.thread_id)
        }) else { break };
        let facts = parent.facts().filter(|f| f.head_read).or_else(|| {
            let facts = codex_head_flags(&parent.path).ok()?;
            parent.remember_facts(facts.clone());
            Some(facts)
        });
        next = facts.and_then(|f| f.history_base);
        chain.push((parent.path, base.end_byte_offset));
    }
    for (path, offset) in chain.into_iter().rev() {
        // A base that is gone or damaged costs only its own messages.
        if let Ok(reader) = open_lines(&path) { let _ = scan_stream(reader.take(offset), false, |_| true, &mut on_line); }
    }
}

fn parse_codex_file(file: &TranscriptFile, mode: ParseMessages, want_tail: bool, compressed_cap: u64) -> io::Result<Option<ParsedTranscript>> {
    let (path, mtime) = (file.path.as_path(), file.version.modified);
    let head_only = compressed(path) && mode == ParseMessages::SummaryOnly && file.version.len > compressed_cap;
    let (mut cwd, mut resume_id, mut originator, mut model, mut acc) = (None, None, None, None, MessageAcc::new(mode));
    let mut is_bg = file.facts().is_some_and(|f| f.background);
    let file_id = file_stem_str(path);
    let want_rich = matches!(mode, ParseMessages::DetailCapped);
    let mut rich = mode.rich(&file_id, mtime);
    let mut cards = CodexCards::default();
    let mut previous_event = None;
    let separates_messages = |s: &str| matches!(s, "turn_aborted" | "task_complete"
        | "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" | "mcp_tool_call");
    let mut observe = |line: &str, is_base: bool| {
        if want_rich {
            if !quoted_spans(line).any(|s| matches!(s, "session_meta" | "response_item" | "event_msg" | "turn_context")) { return; }
        } else {
            // A repeated message after a tool call is distinct even when the export skips that tool.
            let (mut item, mut role, mut boundary) = (false, false, false);
            let needed = quoted_spans(line).any(|s| match s {
                "session_meta" | "user_message" | "agent_message" | "turn_context" | "error"
                | "request_user_input_async" | "request_user_input" | "send_message_to_user_async" => true,
                "function_call_output" | "custom_tool_call_output" => !cards.is_empty() && line.contains("answers"),
                s if separates_messages(s) => { boundary = true; false }
                "response_item" => { item = true; role }
                "user" | "assistant" => { role = true; item }
                _ => false,
            });
            if !needed {
                if boundary { previous_event = None; }
                return;
            }
        }
        let Ok(row) = serde_json::from_str::<TranscriptRow<'_>>(line) else {
            if let Some(r) = rich.as_mut() { r.observe_codex_line(line); }
            return;
        };
        let Some(p) = row.payload else { return };
        let ts = OptStr::get(&row.timestamp).map(str::to_owned);
        let kind = OptStr::get(&row.kind).unwrap_or("");
        match kind {
            "session_meta" if !is_base => {
                if cwd.is_none() { cwd = OptStr::get(&p.cwd).map(str::to_owned); }
                if resume_id.is_none() { resume_id = OptStr::get(&p.id).or_else(|| OptStr::get(&p.session_id)).map(str::to_owned); }
                if originator.is_none() { originator = OptStr::get(&p.originator).map(str::to_owned); }
                is_bg |= codex_payload_flags(&p).1;
            }
            "turn_context" if !is_base => if let Some(m) = OptStr::get(&p.model).and_then(trim_ne) { model = Some(m.to_owned()); },
            "response_item" | "event_msg" => {
                let event = kind == "event_msg";
                let ptype = OptStr::get(&p.kind).unwrap_or("");
                if separates_messages(ptype) || (event && ptype == "error" && !p.error_is_retrying()) {
                    previous_event = None;
                }
                let message = match (event, ptype) {
                    (true, "user_message" | "agent_message") => {
                        let user = ptype == "user_message";
                        OptStr::get(&p.message).and_then(|s| clean_content_piece(s, user)).map(|text| (user, text))
                    }
                    (false, "message") => OptStr::get(&p.role).filter(|role| matches!(*role, "user" | "assistant")).and_then(|role| {
                        let user = role == "user";
                        Some((user, p.content.as_ref()?.extract_text(user)?))
                    }),
                    (false, _) => codex_card_message(line, ptype, &mut cards),
                    _ => None,
                };
                if let Some((user, text)) = message {
                    if event || ptype == "message" {
                        // Consume one matching pair in either order. A third row starts a new message.
                        let (role, last) = if user { (LastRole::User, &acc.last_user) } else { (LastRole::Assistant, &acc.last_assistant) };
                        if previous_event.take() == Some(!event) && acc.last_role == role && last.as_ref() == Some(&text) { return; }
                        previous_event = Some(event);
                    } else {
                        previous_event = None;
                    }
                    if let Some(r) = rich.as_mut() { r.push_codex_message(user, text.clone(), ts.as_deref()); }
                    acc.push(user, text, ts, if user { None } else { model.clone() }, false);
                    return;
                }
            }
            _ => {}
        }
        if let Some(r) = rich.as_mut() { r.observe_codex_line(line); }
    };
    let mut saw_meta = false;
    let turn_tail = scan_transcript(
        path, mode != ParseMessages::SummaryOnly || (compressed(path) && !head_only), 256 * 1024, 3 * 1024 * 1024, want_tail,
        |_| true,
        |line| {
            if !saw_meta && line.contains("\"session_meta\"") {
                saw_meta = true;
                let cached = file.facts();
                let known = cached.as_ref().is_some_and(|f| f.head_read);
                let mut facts = cached.unwrap_or_else(|| codex_line_facts(line));
                if !facts.head_read {
                    facts.history_base = history_base(line);
                    facts.head_read = true;
                }
                if !known { file.remember_facts(facts.clone()); }
                if mode != ParseMessages::SummaryOnly && let Some(base) = facts.history_base {
                    read_codex_bases(file, base, |l| observe(l, true));
                }
            }
            observe(line, false);
        },
    )?;
    let project = project_basename(cwd.as_deref());
    let native_app = if originator.as_deref().is_some_and(|o| o.to_ascii_lowercase().contains("desktop")) { "Codex / ChatGPT" } else { "Codex CLI / Terminal" };
    let resume_id = resume_id.or_else(|| file.facts()?.thread_id).or_else(|| extract_codex_thread_uuid(&file_id));
    if head_only {
        acc.last_ts = None;
        // Keep a row even when the first prompt is beyond the sampled head.
        acc.last_user = Some(String::new());
        acc.last_assistant = None;
    }
    let mut parsed = acc.build(mtime, ProviderKind::Codex, file_id, resume_id, "Codex Session".into(), project, cwd, model, native_app, is_bg, true, false, turn_tail, rich.map(crate::session_rich::RichItemAcc::finish));
    if head_only && let Some(p) = &mut parsed { p.facts.base.last_user_message = None; }
    Ok(parsed)
}

// --- 2. Claude Code ---

#[derive(Debug, Clone)]
struct ClaudeDesktopMeta {
    desktop_session_id: String, title: Option<String>, is_archived: bool,
    last_activity_at: i64, profile_dir: Option<PathBuf>, profile_owner: Option<String>,
}
impl ClaudeDesktopMeta {
    fn priority(&self) -> impl Ord + '_ {
        (!self.is_archived, self.last_activity_at, &self.profile_dir, &self.desktop_session_id, &self.title, &self.profile_owner)
    }
}

fn real_dir(path: &Path) -> bool { fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) }
fn real_dir_entries(path: &Path) -> impl Iterator<Item = fs::DirEntry> + use<> {
    (if real_dir(path) { fs::read_dir(path).ok() } else { None }).into_iter().flatten().filter_map(Result::ok)
}

fn claude_profile_owner(profile: &Path) -> Option<String> {
    let path = profile.join(".nocap-owner");
    if !fs::symlink_metadata(&path).ok().is_some_and(|m| m.is_file() && m.len() <= 256) { return None; }
    let mut owner = String::new();
    File::open(path).ok()?.take(257).read_to_string(&mut owner).ok()?;
    let trimmed = owner.trim();
    (owner.len() <= 256 && !trimmed.is_empty() && trimmed.chars().all(|c| !c.is_control() && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))).then(|| trimmed.to_owned())
}

#[derive(Clone)]
struct CachedDesktopJson { desktop_id: String, cli_id: Option<String>, title: Option<String>, is_archived: bool, last_activity_at: i64 }

fn scan_claude_desktop_profile(root: &Path, isolated: bool, map: &mut HashMap<String, ClaudeDesktopMeta>) {
    static CACHE: FileCache<CachedDesktopJson> = OnceLock::new();
    if !real_dir(root) { return; }
    let profile_dir = isolated.then(|| root.to_owned());
    let profile_owner = profile_dir.as_deref().and_then(claude_profile_owner);
    for entry in real_dir_entries(&root.join("claude-code-sessions")).flat_map(|o| real_dir_entries(&o.path())).flat_map(|s| real_dir_entries(&s.path())) {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()).filter(|s| s.starts_with("local_")) else { continue };
        if path.extension().is_none_or(|s| s != "json") { continue; }
        let Ok(ver) = fs::symlink_metadata(&path).and_then(|m| if m.is_file() { FileVersion::from_metadata(m) } else { Err(io::Error::other("")) }) else { continue };
        let Some(p) = cached_file(&CACHE, &path, ver, 2048, || {
            let obj: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            Some(CachedDesktopJson {
                desktop_id: val_str(&obj, "sessionId").filter(|s| s.starts_with("local_") && is_valid_session_id(s)).unwrap_or(stem).to_owned(),
                cli_id: val_str(&obj, "cliSessionId").map(str::to_owned),
                title: val_str(&obj, "title").map(|s| clean_snippet(s, 72)),
                is_archived: obj["isArchived"].as_bool().unwrap_or(false),
                last_activity_at: obj["lastActivityAt"].as_i64().unwrap_or(0),
            })
        }) else { continue };
        let meta = ClaudeDesktopMeta { desktop_session_id: p.desktop_id.clone(), title: p.title, is_archived: p.is_archived, last_activity_at: p.last_activity_at, profile_dir: profile_dir.clone(), profile_owner: profile_owner.clone() };
        for id in p.cli_id.as_deref().into_iter().chain(std::iter::once(p.desktop_id.as_str())) {
            if map.get(id).is_none_or(|prev| meta.priority() > prev.priority()) { map.insert(id.to_owned(), meta.clone()); }
        }
    }
}

fn scan_claude_desktop_roots(home: &Path, data_dir: &Path) -> HashMap<String, ClaudeDesktopMeta> {
    let (mut map, mut seen) = (HashMap::new(), HashSet::new());
    let (library, support) = (home.join("Library"), home.join("Library/Application Support"));
    let home_support = real_dir(&library) && real_dir(&support);
    if home_support { scan_claude_desktop_profile(&support.join("Claude"), false, &mut map); }
    for data in [data_dir, &support] {
        if (data == support && !home_support) || !real_dir(data) || !real_dir(&data.join("nocap")) { continue; }
        let profiles = data.join("nocap/claude-profiles");
        if !real_dir(&profiles) || !seen.insert(profiles.canonicalize().unwrap_or_else(|_| profiles.clone())) { continue; }
        for profile in real_dir_entries(&profiles) { scan_claude_desktop_profile(&profile.path(), true, &mut map); }
    }
    map
}

fn load_claude_desktop_index_inner(force: bool) -> Arc<HashMap<String, ClaudeDesktopMeta>> {
    static CACHE: TimedHashMapCache<ClaudeDesktopMeta> = OnceLock::new();
    let mut g = CACHE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    if !force && g.0.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) { return Arc::clone(&g.1); }
    let Some(home) = dirs::home_dir() else { return Arc::default() };
    let data = dirs::data_local_dir().unwrap_or_else(|| home.join("Library/Application Support"));
    let map = Arc::new(scan_claude_desktop_roots(&home, &data));
    *g = (Some(Instant::now()), Arc::clone(&map));
    map
}

fn is_claude_runtime_status_live(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "busy" | "running" | "working" | "streaming" | "thinking")
}

fn read_alive_pids() -> HashSet<u32> {
    std::process::Command::new("/bin/ps").args(["-eo", "pid="]).stdin(Stdio::null()).output().ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse::<u32>().ok()).collect())
        .unwrap_or_default()
}

#[derive(Clone)]
struct ClaudeRuntimeRow { pid: Option<u32>, session_id: String, status: Option<String>, host_session_id: Option<String> }

fn read_claude_runtime_rows(home: &Path) -> Vec<ClaudeRuntimeRow> {
    static CACHE: FileCache<ClaudeRuntimeRow> = OnceLock::new();
    real_dir_entries(&home.join(".claude/sessions")).filter_map(|e| {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") { return None; }
        let ver = FileVersion::from_metadata(fs::symlink_metadata(&p).ok().filter(|m| m.is_file())?).ok()?;
        cached_file(&CACHE, &p, ver, 512, || {
            let val: Value = serde_json::from_slice(&fs::read(&p).ok()?).ok()?;
            Some(ClaudeRuntimeRow {
                session_id: val.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned(),
                pid: val.get("pid").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).or_else(|| p.file_stem()?.to_str()?.parse::<u32>().ok()),
                status: val.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
                host_session_id: val_str(&val, "hostSessionId").filter(|s| s.starts_with("local_") && is_valid_session_id(s)).map(str::to_owned),
            })
        })
    }).collect()
}

fn load_claude_session_statuses() -> Arc<HashMap<String, String>> {
    static CACHE: TimedHashMapCache<String> = OnceLock::new();
    let lock = CACHE.get_or_init(Mutex::default);
    if let Ok(g) = lock.lock() && g.0.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) { return Arc::clone(&g.1); }
    let mut statuses: HashMap<String, String> = HashMap::new();
    if let Some(home) = dirs::home_dir() {
        // Only live statuses affect a session, so idle CLIs never need a process listing.
        let rows: Vec<_> = read_claude_runtime_rows(&home).into_iter()
            .filter_map(|r| Some((r.pid?, r.session_id, r.status?)))
            .filter(|(_, _, status)| is_claude_runtime_status_live(status)).collect();
        if !rows.is_empty() {
            let alive = read_alive_pids();
            for (pid, sid, status) in rows {
                if alive.contains(&pid) { statuses.entry(sid).or_insert(status); }
            }
        }
    }
    let result = Arc::new(statuses);
    if let Ok(mut g) = lock.lock() { *g = (Some(Instant::now()), Arc::clone(&result)); }
    result
}

fn collect_claude_files(home: &Path, limit: usize) -> Vec<TranscriptFile> {
    let mut files = Vec::new();
    collect_jsonl_recursive(&home.join(".claude/projects"), 2, false, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.version.modified));
    files.truncate(limit);
    files
}

const SUBAGENT_FILES: usize = 16;
const SUBAGENT_ITEMS: usize = 60;
const SUBAGENT_HEAD_BYTES: usize = 64 * 1024;
const SUBAGENT_TAIL_BYTES: usize = 512 * 1024;

/// Remembers which call started an agent, as told by that call's result.
fn claude_agent_link(line: &str, links: &mut HashMap<String, String>) {
    if !line.contains("\"toolUseResult\"") || !line.contains("\"agentId\"") { return; }
    let Ok(row) = serde_json::from_str::<Value>(line) else { return };
    let Some(agent) = row.get("toolUseResult").and_then(|r| val_str(r, "agentId")) else { return };
    let call = row.pointer("/message/content").and_then(Value::as_array).into_iter().flatten().find_map(|b| val_str(b, "tool_use_id"));
    if let Some(call) = call { links.entry(agent.to_owned()).or_insert_with(|| call.to_owned()); }
}

fn claude_agent_meta_call(transcript: &Path) -> Option<String> {
    let meta = transcript.with_extension("meta.json");
    if !fs::symlink_metadata(&meta).is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024) { return None; }
    let meta: Value = serde_json::from_slice(&fs::read(meta).ok()?).ok()?;
    val_str(&meta, "toolUseId").map(str::to_owned)
}

/// Puts the steps of each subagent, which Claude saves in files of their own, right after the call that started it.
fn merge_claude_subagents(path: &Path, id: &str, items: &mut Vec<chat_protocol::ChatItem>, links: &mut HashMap<String, String>) {
    let mut files: Vec<_> = real_dir_entries(&path.with_extension("").join("subagents")).filter_map(|entry| {
        let path = entry.path();
        if !jsonl_path(&path, false) || !entry.file_type().ok()?.is_file() { return None; }
        let agent = file_stem_str(&path).strip_prefix("agent-")?.to_owned();
        let modified = entry.metadata().ok()?.modified().ok()?;
        let call = claude_agent_meta_call(&path).or_else(|| links.get(&agent).cloned());
        Some((agent, call, path, modified))
    }).collect();
    files.sort_by_key(|(_, call, _, modified)| (call.is_none(), std::cmp::Reverse(*modified)));
    files.truncate(SUBAGENT_FILES);
    let mut agents = Vec::new();
    for (agent, call, path, modified) in files {
        let mut rich = crate::session_rich::RichItemAcc::new(format!("{id}-agent-{agent}"), system_time_to_utc(modified).to_rfc3339());
        let read = scan_transcript(&path, false, SUBAGENT_HEAD_BYTES, SUBAGENT_TAIL_BYTES, false, |_| true, |line| {
            claude_agent_link(line, links);
            rich.observe_claude_line(line);
        });
        if read.is_err() { continue; }
        let mut steps = rich.finish().0;
        // The "user" of a subagent is the main agent, and its prompt is already on the call.
        steps.retain(|i| i.role == chat_protocol::ChatRole::Assistant && i.kind != chat_protocol::ChatItemKind::Plan);
        agents.push((agent, call, steps));
    }
    // Viewers cut long transcripts from the front, so subagents must not push out much of the chat itself.
    let cap = crate::session_rich::NATIVE_RICH_ITEMS_CAP;
    let mut room = cap.saturating_sub(items.len()).max(cap / 3);
    // A nested agent finds its place only after the agent that started it has one.
    loop {
        let waiting = agents.len();
        agents.retain_mut(|(agent, call, steps)| {
            let Some(call) = call.as_ref().or_else(|| links.get(agent.as_str())) else { return true };
            let Some(at) = items.iter().position(|i| i.metadata.get("tool_use_id").and_then(Value::as_str) == Some(call.as_str())) else { return true };
            let turn = items[at].turn_id.clone();
            let ended = items[at].status.clone().filter(|s| s != "in_progress");
            steps.drain(..steps.len().saturating_sub(SUBAGENT_ITEMS.min(room)));
            room -= steps.len();
            for step in steps.iter_mut() {
                step.turn_id.clone_from(&turn);
                step.parent_tool_use_id = Some(call.clone());
                if ended.is_some() && step.status.as_deref() == Some("in_progress") { step.status.clone_from(&ended); }
            }
            drop(items.splice(at + 1..at + 1, steps.drain(..)));
            false
        });
        if agents.is_empty() || agents.len() == waiting { break; }
    }
}

fn parse_claude_file(file: &TranscriptFile, mode: ParseMessages, want_tail: bool) -> io::Result<Option<ParsedTranscript>> {
    let (path, mtime) = (file.path.as_path(), file.version.modified);
    let (mut custom_title, mut agent_links) = (None, HashMap::new());
    let (mut cwd, mut model, mut sdk_ep, mut saw_sdk, mut saw_human, mut sc_only, mut acc) = (None, None, false, false, false, true, MessageAcc::new(mode));
    let id = file_stem_str(path);
    let want_rich = matches!(mode, ParseMessages::DetailCapped);
    let mut rich = mode.rich(&id, mtime);
    let turn_tail = scan_transcript(
        path, !matches!(mode, ParseMessages::SummaryOnly), 256 * 1024, 3 * 1024 * 1024, want_tail,
        |l| {
            let (mut key, mut sep) = ("", "");
            quoted_spans(l).any(|s| {
                let hit = match s {
                    "entrypoint" | "turnOrigin" | "promptSource" | "isSidechain" | "queued_command" | "custom-title" => true,
                    "user" | "assistant" => key == "type" && matches!(sep, ":" | ": "),
                    "system" => want_rich && key == "type" && matches!(sep, ":" | ": "),
                    "compact_boundary" => want_rich,
                    _ => false,
                };
                (key, sep) = (sep, s);
                hit
            })
        },
        |line| {
            let parsed = serde_json::from_str::<TranscriptRow<'_>>(line);
            // The rich parser ignores every other row, so do not parse those lines twice.
            let may_render = match &parsed {
                Ok(row) => match OptStr::get(&row.kind) {
                    Some("attachment") => line.contains("queued_command"),
                    Some("system") => !row.is_claude_meta_or_sidechain()
                        && (OptStr::get(&row.subtype) == Some("compact_boundary") || row.is_terminal_claude_error()),
                    kind => matches!(kind, Some("user" | "assistant")),
                },
                Err(_) => true,
            };
            if may_render && let Some(r) = rich.as_mut() { r.observe_claude_line(line); }
            if want_rich { claude_agent_link(line, &mut agent_links); }
            let Ok(row) = parsed else { return };
            let kind = OptStr::get(&row.kind).unwrap_or("");
            if kind == "custom-title" {
                // Renaming again appends another row, so the last one counts.
                if let Some(title) = serde_json::from_str::<Value>(line).ok().as_ref().and_then(|v| val_str(v, "customTitle")) {
                    custom_title = Some(clean_snippet(title, 72));
                }
                return;
            }
            let ep = OptStr::get(&row.entrypoint).or_else(|| row.attachment.as_ref().and_then(AttachmentField::entrypoint));
            sdk_ep |= ep == Some("sdk-cli");
            let origin = OptStr::get(&row.turn_origin);
            saw_sdk |= origin == Some("sdk") || OptStr::get(&row.prompt_source) == Some("sdk");
            saw_human |= origin == Some("human") || matches!(ep, Some("cli" | "claude-desktop"));
            let is_msg = matches!(kind, "user" | "assistant");
            if is_msg && cwd.is_none() { cwd = OptStr::get(&row.cwd).map(str::to_owned); }
            if row.is_meta.as_ref().and_then(Value::as_bool) == Some(true) { return; }
            let sc = row.is_sidechain.as_ref().and_then(Value::as_bool);
            if is_msg || sc.is_some() { sc_only &= sc == Some(true); }
            if kind == "attachment" && line.contains("queued_command")
                && let Ok(obj) = serde_json::from_str::<Value>(line) && let Some(text) = queued_prompt(&obj)
            {
                acc.push(true, text, OptStr::get(&row.timestamp).map(str::to_owned), None, false);
            }
            // Claude writes the summary of a compacted chat as a user row, but nobody typed it.
            if !is_msg || row.is_compact_summary.as_ref().and_then(Value::as_bool) == Some(true) { return; }
            let is_api_error = row.is_claude_api_error_message();
            let Some(msg) = row.message else { return };
            let role = OptStr::get(&msg.role).unwrap_or(kind);
            if role != "user" && is_api_error { return; }
            // Error notices carry a placeholder instead of a model.
            let msg_model = OptStr::get(&msg.model).filter(|m| *m != "<synthetic>").map(str::to_owned);
            if msg_model.is_some() { model = msg_model.clone(); }
            if let Some(c) = msg.content.as_ref().and_then(|c| c.extract_text(role == "user")) {
                let ts = OptStr::get(&row.timestamp).map(str::to_owned);
                if role == "user" && c.starts_with("[Request interrupted") { return; }
                acc.push(role == "user", c, ts, if role == "user" { None } else { msg_model }, role != "user");
            }
        },
    )?;
    let project = project_basename(cwd.as_deref()).or_else(|| path.parent()?.file_name()?.to_str().map(|s| s.trim_start_matches('-').to_owned()));
    let is_bg = sc_only || path.to_string_lossy().contains("/subagents/") || cwd.as_deref().is_some_and(|c| c == "/tmp" || c == "/private/tmp");
    let sdk_worker = (sdk_ep || saw_sdk) && !saw_human;
    // A sample with no messages gives no evidence that the whole file is a sidechain.
    let background = is_bg && (!sc_only || acc.count > 0);
    file.remember_facts(FileFacts { background, sdk_worker, ..Default::default() });
    if background || sdk_worker {
        let mut own = session_entries().lock().unwrap_or_else(|e| e.into_inner());
        let moved = if own.get(path).is_some_and(|(_, e)| e.version == file.version) { own.remove(path) } else { None };
        drop(own);
        if let Some((_, entry)) = moved { insert_entry(&mut worker_entries().lock().unwrap_or_else(|e| e.into_inner()), path, entry); }
    }
    let mut rich = rich.map(crate::session_rich::RichItemAcc::finish);
    if want_rich && let Some((items, _)) = rich.as_mut() { merge_claude_subagents(path, &id, items, &mut agent_links); }
    let mut parsed = acc.build(mtime, ProviderKind::Claude, id.clone(), Some(id), "Claude Session".into(), project, cwd, model, "Claude", is_bg, true, sdk_worker, turn_tail, rich);
    if let Some(p) = &mut parsed && let Some(title) = custom_title { p.facts.base.title = title; }
    Ok(parsed)
}

// --- 3. Antigravity ---

const ANTIGRAVITY_STORES: [&str; 2] = ["antigravity-cli", "antigravity"];
const ANTIGRAVITY_TRANSCRIPT: &str = ".system_generated/logs/transcript.jsonl";
const TASK_START: &str = "Tool is running as a background task with task id: ";

#[derive(Debug, Clone, Default, PartialEq)]
struct AntigravityMeta { title: Option<String>, cwd: Option<String>, project_name: Option<String>, is_background: bool }

fn read_antigravity_project_names(dir: &Path) -> (HashMap<String, String>, HashMap<String, String>) {
    let (mut by_id, mut by_path) = (HashMap::new(), HashMap::new());
    let Ok(entries) = fs::read_dir(dir) else { return (by_id, by_path) };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") { continue; }
        let Some(obj) = fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        let Some(name) = val_str(&obj, "name").map(compose_hangul) else { continue };
        if let Some(id) = val_str(&obj, "id") { by_id.insert(id.to_owned(), name.clone()); }
        if let Some(res) = obj.pointer("/projectResources/resources").and_then(Value::as_array) {
            for r in res {
                if let Some(local) = r.get("folderUri").or_else(|| r.pointer("/gitFolder/folderUri")).and_then(Value::as_str).and_then(file_uri_to_path) {
                    let key = normalize_lookup_path(&local);
                    if !key.is_empty() { by_path.insert(key, name.clone()); }
                }
            }
        }
    }
    (by_id, by_path)
}

fn parse_antigravity_summaries_with_projects(rows: &str, by_id: &HashMap<String, String>, by_path: &HashMap<String, String>) -> HashMap<String, AntigravityMeta> {
    rows.lines().filter_map(|line| {
        let mut c = line.split('\t');
        let (id, title, uris, parent, depth, killed) = (c.next()?.trim(), c.next()?, c.next()?, c.next()?, c.next()?, c.next()?.trim());
        if id.is_empty() { return None; }
        let title = clean_snippet(title, 72);
        let cwd = antigravity_workspace_path(uris);
        let project_name = c.next().and_then(trim_ne).and_then(|pid| by_id.get(pid).cloned())
            .or_else(|| cwd.as_deref().and_then(|p| project_name_for_cwd(by_path, p).cloned()));
        Some((id.to_owned(), AntigravityMeta {
            title: (!title.is_empty()).then_some(title), cwd, project_name,
            is_background: depth.trim().parse::<i64>().is_ok_and(|d| d > 0) || !parent.trim().is_empty()
                || killed.parse::<i64>().is_ok_and(|v| v != 0) || killed.eq_ignore_ascii_case("true"),
        }))
    }).collect()
}

fn apply_antigravity_parents(map: &mut HashMap<String, AntigravityMeta>, rows: &str) {
    for (child, parent) in rows.lines().filter_map(|l| l.split_once('\t')) {
        let (child, parent) = (child.trim(), parent.trim());
        if child.is_empty() || parent.is_empty() { continue; }
        let (pcwd, pproj) = map.get(parent).map_or((None, None), |m| (m.cwd.clone(), m.project_name.clone()));
        let meta = map.entry(child.to_owned()).or_default();
        meta.is_background = true;
        if meta.cwd.is_none() { meta.cwd = pcwd; }
        if meta.project_name.is_none() { meta.project_name = pproj; }
    }
}

fn read_antigravity_index_with_maps(db: &Path, by_id: &HashMap<String, String>, by_path: &HashMap<String, String>) -> Option<HashMap<String, AntigravityMeta>> {
    const URIS: &str = "replace(replace(replace(coalesce(workspace_uris, ''), char(13), ''), char(10), ''), char(9), '')";
    let (t, p, pid) = (sql_one_line("title"), sql_one_line("parent_conversation_id"), sql_one_line("project_id"));
    let rows = query_sqlite_readonly(db, &format!("SELECT conversation_id, {t}, {URIS}, {p}, nesting_depth, killed, {pid} FROM conversation_summaries;"))
        .or_else(|| query_sqlite_readonly(db, &format!("SELECT conversation_id, {t}, {URIS}, {p}, nesting_depth, killed FROM conversation_summaries;")))?;
    let mut map = parse_antigravity_summaries_with_projects(&rows, by_id, by_path);
    if map.values().any(|m| m.project_name.is_none())
        && let Some(fts) = query_sqlite_readonly(db, &format!("SELECT DISTINCT conversation_id, {} FROM conversations_fts WHERE project IS NOT NULL AND length(trim(project)) > 0;", sql_one_line("project")))
    {
        for (cid, proj) in fts.lines().filter_map(|l| l.split_once('\t')) {
            let proj = compose_hangul(proj.trim());
            if !proj.is_empty() && let Some(m) = map.get_mut(cid.trim()) && m.project_name.is_none() { m.project_name = Some(proj); }
        }
    }
    if let Some(r) = query_sqlite_readonly(db, "SELECT conversation_id, parent_id FROM conversation_parents;") { apply_antigravity_parents(&mut map, &r); }
    Some(map)
}

/// When a store last wrote to a conversation.
fn antigravity_store_time(home: &Path, store: &str, id: &str) -> Option<SystemTime> {
    if !is_valid_session_id(id) { return None; }
    let root = home.join(".gemini").join(store);
    [root.join("brain").join(id).join(ANTIGRAVITY_TRANSCRIPT), root.join("conversations").join(format!("{id}.db"))]
        .iter().filter_map(|p| fs::metadata(p).ok()?.modified().ok()).max()
}

fn read_antigravity_indexes(home: &Path) -> Option<HashMap<String, AntigravityMeta>> {
    let (by_id, by_path) = read_antigravity_project_names(&home.join(".gemini/config/projects"));
    let read = |s: &str| read_antigravity_index_with_maps(&home.join(".gemini").join(s).join("conversation_summaries.db"), &by_id, &by_path);
    let mut merged = read("antigravity")?;
    for (id, mut meta) in read("antigravity-cli").unwrap_or_default() {
        if let Some(mut other) = merged.remove(&id) {
            // The store used last describes the chat, as in `find_antigravity_transcript`. The CLI wins a tie.
            if antigravity_store_time(home, "antigravity", &id) > antigravity_store_time(home, "antigravity-cli", &id) {
                std::mem::swap(&mut meta, &mut other);
            }
            meta.title = meta.title.or(other.title); meta.cwd = meta.cwd.or(other.cwd);
            meta.project_name = meta.project_name.or(other.project_name); meta.is_background |= other.is_background;
        }
        merged.insert(id, meta);
    }
    Some(merged)
}

fn load_antigravity_index() -> Arc<HashMap<String, AntigravityMeta>> {
    static CACHE: StampedCache<HashMap<String, AntigravityMeta>> = OnceLock::new();
    let Some(home) = dirs::home_dir() else { return Arc::default() };
    cached_stamped(&CACHE, Duration::from_secs(15), || {
        let mut v: Vec<_> = ANTIGRAVITY_STORES.iter().flat_map(|s| sqlite_versions(&home.join(".gemini").join(s).join("conversation_summaries.db"))).collect();
        v.push(FileVersion::of(&home.join(".gemini/config/projects")));
        v
    }, || read_antigravity_indexes(&home))
}

fn antigravity_cli_resumable(transcript: &Path, id: &str) -> bool {
    if !is_valid_session_id(id) { return false; }
    let has_db = |g: &Path| { let db = format!("{id}.db"); ANTIGRAVITY_STORES.iter().any(|s| g.join(s).join("conversations").join(&db).is_file()) };
    match transcript.ancestors().nth(6) {
        Some(g) if g.file_name().is_some_and(|n| n == ".gemini") => has_db(g),
        _ => dirs::home_dir().is_some_and(|h| has_db(&h.join(".gemini"))),
    }
}

fn task_id_delimiter(c: char) -> bool {
    !c.is_ascii_alphanumeric() && !matches!(c, '/' | '-' | '_')
}

fn antigravity_task_id(text: &str) -> Option<&str> {
    let id = text.split(task_id_delimiter).next()?;
    let (conv, num) = id.split_once("/task-")?;
    (is_valid_session_id(conv) && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

const AG_TERMINAL_NOTICES: &[&str] = &[
    "Tool execution was canceled", "Killed task", "killed task", "Task cancelled", "Task canceled", "terminated",
];

#[derive(Default)]
struct AntigravityWork {
    tasks: HashMap<String, (DateTime<Utc>, usize)>,
    turn: usize,
    children: HashMap<uuid::Uuid, DateTime<Utc>>,
}

impl AntigravityWork {
    fn record_child(&mut self, value: &Value, ts: DateTime<Utc>) {
        if let Some(id) = val_str(value, "conversationId").and_then(|s| uuid::Uuid::parse_str(s).ok()) {
            self.children.entry(id).and_modify(|t| *t = (*t).max(ts)).or_insert(ts);
        }
    }

    fn observe(&mut self, row: &Value, kind: &str, ts: DateTime<Utc>, conv_id: Option<&str>) -> bool {
        let generic = kind == "GENERIC";
        if generic && let Some(result) = row.get("tool_result") {
            self.record_child(result, ts);
        }
        let mut launched = false;
        for text in ["content", "tool_result"].iter().filter_map(|key| row.get(key)?.as_str()) {
            let output = text.trim();
            let output = output.strip_prefix("Tool result:").or_else(|| output.strip_prefix("Tool output:"))
                .unwrap_or(output).trim_start();
            if generic {
                if let Some(id) = output.strip_prefix(TASK_START).and_then(antigravity_task_id)
                    && conv_id.filter(|s| !s.is_empty()).is_none_or(|expected| id.split_once('/').is_some_and(|(c, _)| c == expected))
                {
                    self.tasks.insert(id.to_owned(), (ts, self.turn));
                    launched = true;
                }
                if output.starts_with('{') && output.contains("conversationId")
                    && let Ok(result) = serde_json::from_str::<Value>(output)
                {
                    self.record_child(&result, ts);
                }
            }
            for notice in output.split("Task id \"").skip(1) {
                if let Some((id, suffix)) = notice.split_once('"')
                    && [" finished", " was canceled", " was cancelled", " failed", " timed out"].iter().any(|s| suffix.starts_with(s))
                {
                    self.tasks.remove(id);
                }
            }
            if !output.contains("still running") && (output.contains("finished") || output.contains("Command exited") || output.contains("exited with")) {
                for sender in output.split("sender=").skip(1) {
                    if let Some(id) = antigravity_task_id(sender.trim_start_matches(['"', '\''])) { self.tasks.remove(id); }
                }
            }
            if AG_TERMINAL_NOTICES.iter().any(|k| output.contains(k)) {
                for token in output.split(task_id_delimiter) { self.tasks.remove(token); }
            }
        }
        launched
    }
}

fn antigravity_is_cron_turn(tail: &str) -> bool {
    let (mut initiator, mut saw_prior): (Option<String>, bool) = (None, false);
    for line in tail.lines().rev() {
        if !line.contains("\"USER_INPUT\"") && !line.contains("\"SYSTEM_MESSAGE\"") && !line.contains("\"PLANNER_RESPONSE\"") { continue; }
        let Ok(row) = serde_json::from_str::<TranscriptRow<'_>>(line) else { continue };
        let kind = OptStr::get(&row.kind).unwrap_or("");
        let content = match &row.content { Some(ContentField::S(s)) => s.as_ref(), _ => "" };
        if let Some(ref tid) = initiator {
            match kind {
                "SYSTEM_MESSAGE" if content.split(task_id_delimiter).any(|token| token == tid) => return true,
                "PLANNER_RESPONSE" if !row.tool_calls.as_ref().is_some_and(|c| !c.is_empty()) && !content.trim().is_empty() => saw_prior = true,
                "USER_INPUT" => return saw_prior,
                _ => {}
            }
        } else if kind == "USER_INPUT" {
            return false;
        } else if kind == "SYSTEM_MESSAGE" {
            if (content.contains("Task id \"") && content.contains("\" finished")) || content.contains("Command exited") || content.contains("exited with") { return false; }
            let Some(tid) = content.split("sender=").nth(1).and_then(|s| antigravity_task_id(s.trim_start_matches(['"', '\'']))) else { return false };
            initiator = Some(tid.to_owned());
        }
    }
    initiator.is_some() && saw_prior
}

fn parse_antigravity_work(tail: &str, mtime: DateTime<Utc>, conv_id: Option<&str>) -> (AntigravityWork, TurnEvent) {
    let mut work = AntigravityWork::default();
    let mut event = TurnEvent::default();
    let mut notify_slot: Option<usize> = None;
    let mut planner_completed = false;
    for line in tail.lines() {
        let Ok(row) = serde_json::from_str::<TranscriptRow<'_>>(line) else { continue };
        let kind = OptStr::get(&row.kind).unwrap_or("");
        let mut launched = false;
        if matches!(kind, "GENERIC" | "USER_INPUT" | "SYSTEM_MESSAGE")
            && [TASK_START, "Task id ", "sender=", "conversationId"].iter().chain(AG_TERMINAL_NOTICES).any(|s| line.contains(s))
            && let Ok(obj) = serde_json::from_str::<Value>(line)
        {
            launched = work.observe(&obj, kind, event_time(&obj, mtime), conv_id);
        }
        let mut next = match turn_event_from_row(ProviderKind::Antigravity, &row, mtime) {
            Some(event) => event,
            None => continue,
        };
        if kind == "GENERIC" {
            if !antigravity_running(&row) {
                if notify_slot == Some(0) && OptStr::get(&row.status)
                    .is_some_and(|s| matches!(s.to_ascii_uppercase().as_str(), "DENIED" | "ERROR" | "FAILED"))
                {
                    planner_completed = false;
                }
                notify_slot = notify_slot.and_then(|slot| slot.checked_sub(1));
                if planner_completed && !launched { next = TurnEvent { completed: true, activity: None }; }
            }
        } else {
            if kind == "USER_INPUT" && let Some(text) = row.content.as_ref().and_then(|c| c.extract_text(true)) {
                let explicit = match OptStr::get(&row.source) {
                    Some(source) => source == "USER_EXPLICIT",
                    None => !text.starts_with("Task id \"") && !AG_TERMINAL_NOTICES.iter().any(|s| text.starts_with(s)),
                };
                if explicit { work.turn += 1; }
            }
            planner_completed = next.completed;
            notify_slot = row.tool_calls.as_deref().filter(|calls| antigravity_is_blocking_notify(Some(calls)))
                .and_then(|calls| calls.iter().position(|tc| OptStr::get(&tc.name) == Some("notify_user")));
        }
        event = next;
    }
    (work, event)
}

fn antigravity_task_state(work: &AntigravityWork, dir: Option<&Path>, now: DateTime<Utc>, age: i64, completed: bool) -> (bool, bool) {
    let unclosed = work.tasks.values().any(|&(ts, turn)| (!completed || turn == work.turn)
        && (now - ts).num_seconds() <= PENDING_TASK_MAX_SECS);
    if unclosed && age <= PENDING_TASK_MAX_SECS { return (true, true); }
    let recent_log = dir.is_some_and(|dir| work.tasks.keys().any(|id| {
        let Some((_, task)) = id.split_once('/') else { return false };
        file_modified_within(&dir.join(".system_generated/tasks").join(format!("{task}.log")), now, LIVE_ACTIVITY_SECS)
    }));
    (recent_log, unclosed || recent_log)
}

fn antigravity_child_live(dir: &Path, now: DateTime<Utc>) -> bool {
    let path = dir.join(ANTIGRAVITY_TRANSCRIPT);
    let Ok(meta) = fs::symlink_metadata(&path) else { return false };
    let Ok(modified) = meta.modified() else { return false };
    let mtime = system_time_to_utc(modified);
    let age = (now - mtime).num_seconds();
    if !meta.is_file() || age > LIVE_ACTIVITY_SECS { return false; }
    if !path.ancestors().skip(1).take(3).all(real_dir) { return false; }
    if meta.len() == 0 { return true; }
    let Ok(tail) = open_transcript(&path).and_then(|f| read_turn_tail(f, meta.len())) else { return true };
    let (work, event) = parse_antigravity_work(&tail, mtime, dir.file_name().and_then(|s| s.to_str()));
    !event.completed || antigravity_task_state(&work, Some(dir), now, age, true).1
}

fn antigravity_pending_state(work: &AntigravityWork, path: &Path, now: DateTime<Utc>, age: i64, completed: bool) -> (bool, bool) {
    let dir = path.ancestors().nth(3).filter(|_| path.ends_with(ANTIGRAVITY_TRANSCRIPT));
    let (live, unclosed) = antigravity_task_state(work, dir, now, age, completed);
    if live { return (true, true); }
    let child = dir.and_then(Path::parent).is_some_and(|root| work.children.iter().any(|(id, ts)| {
        let sibling = root.join(id.to_string());
        (now - *ts).num_seconds() <= CHILD_REFERENCE_SECS && Some(sibling.as_path()) != dir && antigravity_child_live(&sibling, now)
    }));
    (child, unclosed || child)
}

fn collect_antigravity_files(home: &Path, limit: usize) -> Vec<(String, TranscriptFile)> {
    let mut by_id: HashMap<String, TranscriptFile> = HashMap::new();
    for store in ANTIGRAVITY_STORES {
        let Ok(entries) = fs::read_dir(home.join(".gemini").join(store).join("brain")) else { continue };
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type() && !ft.is_dir() && !ft.is_symlink() { continue; }
            let dir = entry.path();
            let Some(id) = dir.file_name().and_then(|n| n.to_str()) else { continue };
            let transcript = dir.join(ANTIGRAVITY_TRANSCRIPT);
            if let Some(version) = FileVersion::of(&transcript) {
                let candidate = TranscriptFile { path: transcript, version };
                match by_id.get(id) {
                    Some(existing) if existing.version.modified >= candidate.version.modified => {}
                    _ => { by_id.insert(id.to_owned(), candidate); }
                }
            }
        }
    }
    let mut items: Vec<(String, TranscriptFile)> = by_id.into_iter().collect();
    items.sort_by_key(|(_, f)| std::cmp::Reverse(f.version.modified));
    items.truncate(limit);
    items
}

fn find_antigravity_transcript(home: &Path, id: &str) -> Option<TranscriptFile> {
    // Prefer the most recently modified store across CLI & Desktop; tie-break to earlier store (CLI).
    let mut best: Option<TranscriptFile> = None;
    for store in ANTIGRAVITY_STORES {
        let Some(root) = home.join(".gemini").join(store).join("brain").canonicalize().ok() else { continue };
        let Some(canon) = root.join(id).join(ANTIGRAVITY_TRANSCRIPT).canonicalize().ok() else { continue };
        if !canon.starts_with(&root) { continue; }
        let Some(version) = FileVersion::of(&canon) else { continue };
        if best.as_ref().is_none_or(|b| version.modified > b.version.modified) {
            best = Some(TranscriptFile { path: canon, version });
        }
    }
    best
}

fn parse_antigravity_file(id: &str, path: &Path, mtime: SystemTime, mode: ParseMessages, want_tail: bool) -> io::Result<Option<ParsedTranscript>> {
    let (mut model, mut acc) = (None, MessageAcc::new(mode));
    let want_rich = matches!(mode, ParseMessages::DetailCapped);
    let mut rich = mode.rich(id, mtime);
    let turn_tail = scan_transcript(
        path, !matches!(mode, ParseMessages::SummaryOnly), 256 * 1024, 2 * 1024 * 1024, want_tail,
        |l| {
            quoted_spans(l).any(|s| match s {
                "USER_INPUT" | "PLANNER_RESPONSE" => true,
                "GENERIC" | "ERROR_MESSAGE" => want_rich,
                _ => false,
            })
        },
        |line| {
            if let Some(r) = rich.as_mut() { r.observe_antigravity_line(line); }
            let Ok(row) = serde_json::from_str::<TranscriptRow<'_>>(line) else { return };
            let ts = OptStr::get(&row.created_at).map(str::to_owned);
            match OptStr::get(&row.kind).unwrap_or("") {
                "USER_INPUT" => if !OptStr::get(&row.source).is_some_and(|s| s != "USER_EXPLICIT") && let Some(c) = row.content.as_ref().and_then(|c| c.extract_text(true)) {
                    acc.push(true, c, ts, None, false);
                },
                "PLANNER_RESPONSE" => {
                    let m = OptStr::get(&row.model).map(str::to_owned);
                    if m.is_some() { model = m.clone(); }
                    let notify = antigravity_notify_message(row.tool_calls.as_deref());
                    let body = row.content.as_ref().and_then(|c| c.extract_text(false));
                    let text = match (notify, body) {
                        (Some(n), Some(b)) if n != b => Some(format!("{n}\n\n{b}")),
                        (Some(n), _) => Some(n),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    if let Some(c) = text { acc.push(false, c, ts, m, false); }
                }
                _ => {}
            }
        },
    )?;
    let mut rich = rich.map(crate::session_rich::RichItemAcc::finish);
    if want_rich && let Some((items, _)) = rich.as_mut() {
        merge_antigravity_artifacts(path, items);
    }
    let fallback = format!("Antigravity {}", id.chars().take(8).collect::<String>());
    Ok(acc.build(mtime, ProviderKind::Antigravity, id.to_owned(), Some(id.to_owned()), fallback, None, None, model, "Antigravity", false, antigravity_cli_resumable(path, id), false, turn_tail, rich))
}

const AG_ARTIFACT_MAX_FILES: usize = 16;
const AG_ARTIFACT_MAX_CHARS: usize = 32_000;
const AG_ARTIFACT_READ_CAP: u64 = (AG_ARTIFACT_MAX_CHARS * 4 + 4) as u64;

struct AgArtifactFile {
    name: String,
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

fn antigravity_brain_dir(path: &Path) -> Option<&Path> {
    path.ancestors().nth(3).filter(|_| path.ends_with(ANTIGRAVITY_TRANSCRIPT))
}

fn collect_antigravity_artifact_files(transcript_path: &Path) -> Vec<AgArtifactFile> {
    let Some(brain_dir) = antigravity_brain_dir(transcript_path) else { return Vec::new() };
    real_dir_entries(brain_dir)
        .filter_map(|entry| {
            let ft = entry.file_type().ok()?;
            if !ft.is_file() || ft.is_symlink() { return None; }
            let file_name = entry.file_name();
            let name = file_name.to_str()?;
            if name.starts_with('.') || !name.ends_with(".md") { return None; }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok().filter(|m| m.is_file())?;
            Some(AgArtifactFile {
                name: name.to_owned(),
                path,
                modified: meta.modified().ok()?,
                len: meta.len(),
            })
        })
        .collect()
}

fn system_time_ns(t: SystemTime) -> u128 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_nanos(),
        Err(e) => u128::MAX - e.duration().as_nanos(),
    }
}

fn antigravity_artifacts_stamp(transcript_path: &Path) -> (u64, u128, u64) {
    let files = collect_antigravity_artifact_files(transcript_path);
    if files.is_empty() {
        return (0, 0, 0);
    }
    let count = files.len() as u64;
    let max_mtime_ns = files.iter().map(|f| system_time_ns(f.modified)).max().unwrap_or(0);
    let total_bytes = files.iter().fold(0u64, |acc, f| acc.saturating_add(f.len));
    (count, max_mtime_ns, total_bytes)
}

fn fold_artifact_stamp(mut ver: FileVersion, (count, max_mtime_ns, total_bytes): (u64, u128, u64)) -> FileVersion {
    if count == 0 {
        return ver;
    }
    let lo = max_mtime_ns as u64;
    let hi = (max_mtime_ns >> 64) as u64;
    let h1 = count.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ total_bytes.rotate_left(17)
        ^ lo.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let h2 = hi.wrapping_mul(0x94D0_49BB_1331_11EB)
        ^ total_bytes.wrapping_mul(0xD6E8_FEB8_6659_FD93)
        ^ count.rotate_left(31);
    ver.identity.0 ^= h1 | 1;
    ver.identity.1 ^= h2 | 1;
    ver
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok().filter(|m| m.is_file())?;
    let cap = meta.len().min(max_bytes) as usize;
    let mut buf = Vec::with_capacity(cap);
    File::open(path).ok()?.take(max_bytes).read_to_end(&mut buf).ok()?;
    if let Err(e) = std::str::from_utf8(&buf)
        && e.error_len().is_none()
    {
        buf.truncate(e.valid_up_to());
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn merge_antigravity_artifacts(transcript_path: &Path, items: &mut Vec<chat_protocol::ChatItem>) {
    if items.is_empty() {
        return;
    }
    let mut files = collect_antigravity_artifact_files(transcript_path);
    if files.is_empty() {
        return;
    }
    files.sort_by(|a, b| (a.modified, &a.name).cmp(&(b.modified, &b.name)));
    files.truncate(AG_ARTIFACT_MAX_FILES);

    let item_time = |ts: &str| DateTime::parse_from_rfc3339(ts).ok().map(|dt| dt.with_timezone(&Utc));
    for file in files {
        let Some(raw) = read_bounded_utf8(&file.path, AG_ARTIFACT_READ_CAP) else { continue };
        if raw.trim().is_empty() {
            continue;
        }
        let text = crate::session_rich::clip_chars(&raw, AG_ARTIFACT_MAX_CHARS);
        let art_dt = system_time_to_utc(file.modified);
        let timestamp = art_dt.to_rfc3339();

        let mut turns: Vec<(usize, usize, Option<DateTime<Utc>>)> = Vec::new();
        for (idx, it) in items.iter().enumerate() {
            let starts_new = idx == 0
                || (it.kind == chat_protocol::ChatItemKind::Message && it.role == chat_protocol::ChatRole::User)
                || (it.turn_id.is_some() && it.turn_id != items[idx - 1].turn_id);
            if starts_new {
                if let Some(last) = turns.last_mut() {
                    last.1 = idx;
                }
                turns.push((idx, items.len(), item_time(&it.timestamp)));
            }
        }
        let distinct_turn_times = turns.first().and_then(|t| t.2) < turns.last().and_then(|t| t.2);
        let &(turn_start, turn_end, _) = turns
            .iter()
            .rfind(|(_, _, start_dt)| distinct_turn_times && start_dt.is_some_and(|t| t <= art_dt))
            .or_else(|| {
                if distinct_turn_times && turns.first().and_then(|t| t.2).is_some_and(|first| art_dt < first) {
                    turns.first()
                } else {
                    turns.last()
                }
            })
            .expect("non-empty items");

        let turn_id = items[turn_start..turn_end].iter().find_map(|it| it.turn_id.clone());
        let first_slot = if items[turn_start].kind == chat_protocol::ChatItemKind::Message
            && items[turn_start].role == chat_protocol::ChatRole::User
        {
            turn_start + 1
        } else {
            turn_start
        };
        let mut scan = turn_end;
        while scan > first_slot
            && items[scan - 1].kind == chat_protocol::ChatItemKind::Artifact
            && items[scan - 1].tool_name.as_deref() == Some("update_focus")
        {
            scan -= 1;
        }
        let insert_cap = if scan > first_slot
            && items[scan - 1].kind == chat_protocol::ChatItemKind::Message
            && items[scan - 1].role == chat_protocol::ChatRole::Assistant
        {
            scan - 1
        } else {
            turn_end
        };
        let insert_at = items[first_slot..insert_cap]
            .iter()
            .rposition(|it| item_time(&it.timestamp).is_some_and(|t| t <= art_dt))
            .map_or(first_slot, |rel| first_slot + rel + 1);

        let artifact_path = file.path.to_string_lossy().into_owned();
        items.insert(
            insert_at,
            chat_protocol::ChatItem {
                id: format!("agy-artifact:{}", file.name),
                turn_id,
                role: chat_protocol::ChatRole::Assistant,
                kind: chat_protocol::ChatItemKind::Artifact,
                text,
                title: Some(file.name),
                status: Some("completed".into()),
                tool_name: None,
                command: None,
                cwd: None,
                diff: None,
                parent_tool_use_id: None,
                plan_steps: Vec::new(),
                metadata: serde_json::json!({ "artifact_path": artifact_path }),
                timestamp,
            },
        );
    }
}

// --- Public listing & detail APIs ---

#[derive(Default)]
struct SessionIndexes {
    codex: Arc<CodexIndex>,
    claude_desktop: Arc<HashMap<String, ClaudeDesktopMeta>>,
    claude_runtime: Arc<HashMap<String, String>>,
    antigravity: Arc<HashMap<String, AntigravityMeta>>,
}

impl SessionIndexes {
    fn load() -> Self {
        let (codex, (claude_desktop, claude_runtime), antigravity) = run_parallel_3(
            load_codex_index,
            || (load_claude_desktop_index_inner(false), load_claude_session_statuses()),
            load_antigravity_index,
        );
        Self { codex, claude_desktop, claude_runtime, antigravity }
    }
    fn codex_meta(&self, s: &SessionSummary) -> Option<&CodexDesktopMeta> { self.codex.threads.get(s.resume_id.as_deref()?) }
    fn is_archived(&self, s: &SessionSummary) -> bool {
        match s.provider {
            ProviderKind::Codex => self.codex_meta(s).is_some_and(|m| m.archived),
            ProviderKind::Claude => self.claude_desktop.get(&s.id).is_some_and(|m| m.is_archived),
            ProviderKind::Antigravity => false,
        }
    }
}

impl TranscriptFile {
    fn antigravity_detail_version(&self) -> FileVersion {
        fold_artifact_stamp(self.version, antigravity_artifacts_stamp(&self.path))
    }

    fn watch_stamp(&self, active_run: bool) -> crate::harness::ws::SessionStamp {
        let ver = self.antigravity_detail_version();
        crate::harness::ws::SessionStamp {
            path: self.path.clone(), modified: ver.modified, len: ver.len,
            identity: ver.identity, active_run,
        }
    }

    fn parse(&self, provider: ProviderKind, id: &str, mode: ParseMessages, want_tail: bool) -> io::Result<Option<ParsedTranscript>> {
        match provider {
            ProviderKind::Codex => parse_codex_file(self, mode, want_tail, FULL_READ_CAP),
            ProviderKind::Claude => parse_claude_file(self, mode, want_tail),
            ProviderKind::Antigravity => parse_antigravity_file(id, &self.path, self.version.modified, mode, want_tail),
        }
    }

    fn cached_summary<'a>(
        &self, entry: &'a CacheEntry, provider: ProviderKind, id: &str, mode: ParseMessages,
    ) -> Option<&'a CachedSummary> {
        let slot = if mode == ParseMessages::SearchFull { &entry.full_search } else { &entry.summary };
        entry.read(slot, || {
            // Reuse the parsed tail. A truncated summary can be empty if every prompt
            // was in the gap, in which case the full pass also supplies the metadata.
            let turn = entry.summary.get().and_then(Option::as_ref)
                .filter(|_| !compressed(&self.path) || !self.summary_truncated_for_search(provider))
                .map(|(_, turn)| Arc::clone(turn));
            let Some(p) = self.parse(provider, id, mode, turn.is_none())? else { return Ok(None) };
            let turn = turn.unwrap_or_else(|| Arc::new(TurnFacts::from_tail(
                provider, p.turn_tail.as_deref().unwrap_or(""), self.version.modified, &self.path,
            )));
            Ok(Some((p.facts, turn)))
        }).ok()?.as_ref()
    }

    fn summary(&self, provider: ProviderKind, id: &str, indexes: &SessionIndexes, tracker: &TrackerSnapshot, now: DateTime<Utc>) -> Option<SessionSummary> {
        let entry = cache_entry(self);
        let (facts, turn) = self.cached_summary(&entry, provider, id, ParseMessages::SummaryOnly).or_else(|| {
            if !self.summary_truncated_for_search(provider) { return None; }
            let worker = match provider {
                ProviderKind::Claude => !self.claude_candidate(indexes, tracker),
                ProviderKind::Codex => self.facts().is_some_and(|f| f.background || f.archived),
                ProviderKind::Antigravity => indexes.antigravity.get(id).is_some_and(|m| m.is_background),
            };
            if worker { return None; }
            self.cached_summary(&entry, provider, id, ParseMessages::SearchFull)
        })?;
        let rev_version = entry.detail_version().unwrap_or(self.version);
        let s = self.present(facts, turn, indexes, tracker, now, rev_version).0;
        remember_path_hint(provider, &s.id, &self.path);
        Some(s)
    }

    fn summary_truncated_for_search(&self, provider: ProviderKind) -> bool {
        if provider == ProviderKind::Codex && self.facts().is_some_and(|f| f.history_base.is_some()) { return true; }
        let cap = match provider {
            ProviderKind::Antigravity => (256 * 1024 + 2 * 1024 * 1024) as u64,
            ProviderKind::Codex if compressed(&self.path) => FULL_READ_CAP,
            ProviderKind::Codex | ProviderKind::Claude => (256 * 1024 + 3 * 1024 * 1024) as u64,
        };
        self.version.len > cap
    }

    fn full_detail(&self, provider: ProviderKind, id: &str, indexes: &SessionIndexes) -> Option<SessionDetail> {
        let detail_ver = if provider == ProviderKind::Antigravity { self.antigravity_detail_version() } else { self.version };
        let p = self.parse(provider, id, ParseMessages::All, true).ok()??;
        let turn = TurnFacts::from_tail(provider, p.turn_tail.as_deref().unwrap_or(""), self.version.modified, &self.path);
        let tracker = TrackerSnapshot::capture_one(provider, &p.facts.base.id);
        let (summary, active_run, last_run_error) = self.present(&p.facts, &turn, indexes, &tracker, Utc::now(), detail_ver);
        let revision = summary.revision;
        Some(SessionDetail { summary, messages: p.messages, items: p.items, latest_plan: p.latest_plan, revision, active_run, last_run_error })
    }

    fn detail(&self, provider: ProviderKind, id: &str, indexes: &SessionIndexes) -> Option<SessionDetail> {
        self.detail_with_requests(provider, id, indexes, false)
    }

    fn detail_with_requests(&self, provider: ProviderKind, id: &str, indexes: &SessionIndexes, include_earlier: bool) -> Option<SessionDetail> {
        let detail_ver = if provider == ProviderKind::Antigravity { self.antigravity_detail_version() } else { self.version };
        let entry = cache_entry(self);
        let cached = entry.read_detail(detail_ver, || {
            let Some(p) = self.parse(provider, id, ParseMessages::DetailCapped, true)? else { return Ok(None) };
            let turn = TurnFacts::from_tail(provider, p.turn_tail.as_deref().unwrap_or(""), self.version.modified, &self.path);
            Ok(Some(CachedDetail {
                facts: p.facts,
                turn,
                earlier_requests: p.earlier_requests,
                messages: Arc::from(p.messages),
                items: Arc::from(p.items),
                latest_plan: Arc::from(p.latest_plan),
            }))
        }).ok()??;
        let (summary, active_run, last_run_error) = self.present(&cached.facts, &cached.turn, indexes, &TrackerSnapshot::capture_one(provider, &cached.facts.base.id), Utc::now(), detail_ver);
        let is_live = summary.status == "active";
        let mut items = cached.items.to_vec();
        // A handover is about the main chat, not the steps of its subagents.
        if include_earlier { items.retain(|i| i.parent_tool_use_id.is_none()); }
        let mut latest_plan = cached.latest_plan.to_vec();
        crate::session_rich::finalize_items_for_state(&mut items, &mut latest_plan, is_live, summary.turn_completed);
        let revision = summary.revision;
        let messages = if include_earlier && !cached.earlier_requests.is_empty() {
            [cached.earlier_requests.as_slice(), cached.messages.as_ref()].concat()
        } else {
            cached.messages.to_vec()
        };
        Some(SessionDetail { summary, messages, items, latest_plan, revision, active_run, last_run_error })
    }

    fn present(&self, facts: &SummaryFacts, turn: &TurnFacts, indexes: &SessionIndexes, tracker: &TrackerSnapshot, now: DateTime<Utc>, rev_version: FileVersion) -> (SessionSummary, bool, Option<String>) {
        let mut s = facts.base.clone();
        let (active_run, last_error) = tracker.for_session(s.provider, &s.id);
        let state = turn.evaluate(&self.path, self.version.modified, now, active_run);
        let mut live = state.is_live;
        let title = match s.provider {
            ProviderKind::Codex => {
                let meta = indexes.codex_meta(&s);
                if s.cwd.is_none() && let Some(cwd) = meta.and_then(|m| m.cwd.as_ref()) { s.project = project_basename(Some(cwd)); s.cwd = Some(cwd.clone()); }
                if let Some(r) = meta.and_then(|m| m.project_name.as_ref()).or_else(|| s.cwd.as_deref().and_then(|c| project_name_for_cwd(&indexes.codex.roots, c))) { s.project = Some(r.clone()); }
                meta.and_then(|m| m.title.as_ref())
            }
            ProviderKind::Claude => {
                if let Some(st) = indexes.claude_runtime.get(&s.id) { live |= is_claude_runtime_status_live(st); }
                s.is_background_worker |= facts.sdk_worker && !active_run;
                let desk = indexes.claude_desktop.get(&s.id);
                s.profile_label = desk.and_then(|m| m.profile_owner.clone());
                desk.and_then(|m| m.title.as_ref())
            }
            ProviderKind::Antigravity => {
                let meta = indexes.antigravity.get(&s.id);
                if let Some(m) = meta {
                    s.is_background_worker |= m.is_background;
                    if let Some(cwd) = &m.cwd { s.cwd = Some(cwd.clone()); }
                    s.project = m.project_name.clone().or_else(|| m.cwd.as_deref().and_then(|c| project_basename(Some(c))));
                }
                s.cli_resumable = antigravity_cli_resumable(&self.path, &s.id);
                meta.and_then(|m| m.title.as_ref())
            }
        };
        if let Some(t) = title { s.title.clone_from(t); }
        if let Some(repo) = s.cwd.as_deref().and_then(deleted_worktree_repo) { s.cwd = Some(repo); }
        if live { s.updated_at = s.updated_at.max(self.version.modified.into()); }
        s.status = compute_status(s.updated_at, live, now);
        s.live_activity = live.then(|| turn.live_activity.clone()).flatten();
        s.turn_completed = state.turn_completed && !(s.provider == ProviderKind::Claude && live);
        s.revision = next_session_revision(s.provider, &s.id, RevFingerprint {
            version: rev_version,
            status: s.status.clone(),
            turn_completed: s.turn_completed,
            live_activity: s.live_activity.clone(),
            active_run,
        });
        (s, active_run, last_error)
    }
}

pub fn list_unified_sessions(limit: usize) -> Vec<SessionSummary> { list_unified_sessions_with_options(limit, true) }

pub fn list_unified_sessions_with_options(limit: usize, include_background: bool) -> Vec<SessionSummary> {
    sweep_session_entries();
    dirs::home_dir().map_or_else(Vec::new, |h| list_sessions_in(&h, limit, include_background, &SessionIndexes::load(), Utc::now()))
}

fn sort_live_then_recent(sessions: &mut [SessionSummary]) {
    sessions.sort_by(|a, b| (b.status == "active").cmp(&(a.status == "active")).then_with(|| b.updated_at.cmp(&a.updated_at)));
}

const MAX_SCAN_FILES: usize = 6000;

fn list_sessions_in(home: &Path, limit: usize, include_background: bool, indexes: &SessionIndexes, now: DateTime<Utc>) -> Vec<SessionSummary> {
    let tracker = TrackerSnapshot::capture();
    if !include_background { return list_foreground_sessions_in(home, limit, indexes, &tracker, now); }
    let (per, cap) = ((limit / 2).max(12), (limit / 2).max(36));
    let scan_with_workers = |provider: ProviderKind, files: Vec<TranscriptFile>, keep_live: bool| {
        let (mut out, mut kept) = (Vec::new(), 0usize);
        for f in files {
            let Some(s) = f.summary(provider, "", indexes, &tracker, now) else { continue };
            let (fg, live) = (!s.is_background_worker, keep_live && s.status == "active");
            if fg || live || kept < per {
                out.push(s);
                if fg { kept += 1; if kept >= per && !live { break; } }
            }
        }
        out
    };
    let (codex, claude, ag) = run_parallel_3(
        || scan_with_workers(ProviderKind::Codex, sorted_codex_files(home, &indexes.codex).into_iter().filter(|f| codex_candidate(f, &indexes.codex, true)).take(cap).collect(), false),
        || scan_with_workers(ProviderKind::Claude, collect_claude_files(home, cap), true),
        || collect_antigravity_files(home, per).into_iter().filter_map(|(id, f)| f.summary(ProviderKind::Antigravity, &id, indexes, &tracker, now)).collect::<Vec<_>>(),
    );
    let mut all = codex;
    all.extend(claude);
    all.extend(ag);
    sort_live_then_recent(&mut all);
    all.truncate(limit);
    all
}

fn list_foreground_sessions_in(home: &Path, limit: usize, indexes: &SessionIndexes, tracker: &TrackerSnapshot, now: DateTime<Utc>) -> Vec<SessionSummary> {
    let visible = |s: &SessionSummary| !s.is_background_worker && !indexes.is_archived(s);
    let (ag, claude, codex) = run_parallel_3(
        || collect_antigravity_files(home, MAX_SCAN_FILES).into_iter()
            .filter(|(id, _)| !indexes.antigravity.get(id).is_some_and(|m| m.is_background))
            .filter_map(|(id, f)| f.summary(ProviderKind::Antigravity, &id, indexes, tracker, now).filter(visible))
            .take(limit).collect::<Vec<_>>(),
        || collect_claude_files(home, MAX_SCAN_FILES).into_iter()
            .filter(|f| f.claude_candidate(indexes, tracker))
            .filter_map(|f| f.summary(ProviderKind::Claude, "", indexes, tracker, now).filter(visible))
            .take(limit).collect::<Vec<_>>(),
        || sorted_codex_files(home, &indexes.codex).into_iter().take(MAX_SCAN_FILES)
            .filter(|f| codex_candidate(f, &indexes.codex, false))
            .filter_map(|f| f.summary(ProviderKind::Codex, "", indexes, tracker, now).filter(visible))
            .take(limit).collect::<Vec<_>>(),
    );
    let mut providers = [ag, claude, codex];
    let share = limit / providers.len();
    let (mut selected, mut leftovers) = (Vec::with_capacity(limit), Vec::new());
    for sessions in &mut providers {
        sort_live_then_recent(sessions);
        leftovers.extend(sessions.split_off(share.min(sessions.len())));
        selected.append(sessions);
    }
    sort_live_then_recent(&mut leftovers);
    leftovers.truncate(limit.saturating_sub(selected.len()));
    selected.append(&mut leftovers);
    sort_live_then_recent(&mut selected);
    selected
}

fn normalize_search_text(raw: &str) -> String {
    let mut out = String::new();
    normalize_search_text_into(raw, &mut out);
    out
}

#[optimize(speed)]
fn normalize_search_text_into(raw: &str, out: &mut String) {
    out.clear();
    out.reserve(raw.len());
    // Cached prompts are already collapsed, so their ASCII prefix can be copied and lowercased in bulk.
    let mut prev = b' ';
    let clean = raw.bytes().take_while(|&b| {
        let keep = (b.is_ascii() && b > b' ') || (b == b' ' && prev != b' ');
        if keep { prev = b; }
        keep
    }).count();
    out.push_str(&raw[..clean]);
    out.make_ascii_lowercase();
    let mut prev_space = prev == b' ';
    let mut has_jamo = false;
    for ch in raw[clean..].chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            if ch.is_ascii() {
                out.push(ch.to_ascii_lowercase());
            } else {
                has_jamo |= ('\u{1100}'..='\u{11ff}').contains(&ch);
                out.extend(ch.to_lowercase());
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') { out.pop(); }
    // Cached prompts are already composed. Only decomposed input needs a second pass.
    if has_jamo { *out = compose_hangul(out); }
}

fn collapse_composed_display(raw: &str) -> String {
    let composed = compose_hangul_cow(raw);
    let mut out = String::with_capacity(composed.len());
    let mut prev_space = true;
    for ch in composed.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') { out.pop(); }
    out
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum PhraseMatch { #[default] None, Compact, Exact }

#[derive(Clone, Copy, Default)]
struct TextMatch {
    phrase: PhraseMatch,
    // One bit per query term, so coverage can be combined across prompts and fields.
    terms: u16,
}

impl TextMatch {
    fn rank(self) -> (PhraseMatch, u32) { (self.phrase, self.terms.count_ones()) }
}

#[derive(Default)]
struct MessageMatches<'a> {
    best: Option<(TextMatch, &'a str)>,
    covered: u16,
    hits: u32,
}

struct SearchQuery<'a> {
    scope: SessionSearchScope,
    phrase: &'a str,
    compact: Option<String>,
    terms: Vec<&'a str>,
    all_terms: u16,
}

impl<'a> SearchQuery<'a> {
    fn new(normalized: &'a str, scope: SessionSearchScope) -> Option<Self> {
        if normalized.is_empty() { return None; }
        let terms: Vec<_> = normalized.split_whitespace().take(12).collect();
        let compact = normalized.replace(' ', "");
        let compact = (compact.chars().nth(1).is_some()).then_some(compact);
        Some(Self { scope, phrase: normalized, compact, all_terms: (1 << terms.len()) - 1, terms })
    }

    #[optimize(speed)]
    fn match_text(&self, raw: &str, norm: &mut String) -> TextMatch {
        if raw.is_empty() { return TextMatch::default(); }
        normalize_search_text_into(raw, norm);
        if norm.contains(self.phrase) {
            return TextMatch { phrase: PhraseMatch::Exact, terms: self.all_terms };
        }
        let mut terms = 0;
        for (i, &term) in self.terms.iter().enumerate() {
            if term != self.phrase && norm.contains(term) { terms |= 1 << i; }
        }
        // Normalization has already converted all Unicode whitespace to ASCII spaces.
        if let Some(compact) = &self.compact
            && norm.len() >= compact.len()
            && (self.phrase != compact || norm.contains(' '))
        {
            norm.retain(|ch| ch != ' ');
            if norm.contains(compact) {
                return TextMatch { phrase: PhraseMatch::Compact, terms: self.all_terms };
            }
        }
        TextMatch { phrase: PhraseMatch::None, terms }
    }

    fn match_messages<'m>(&self, messages: &'m [String], norm: &mut String) -> MessageMatches<'m> {
        let mut result = MessageMatches::default();
        for message in messages.iter().rev() {
            let m = self.match_text(message, norm);
            if m.terms == 0 { continue; }
            result.covered |= m.terms;
            result.hits = result.hits.saturating_add(1);
            if result.best.is_none_or(|(best, _)| m.rank() > best.rank()) {
                result.best = Some((m, message));
            }
        }
        result
    }

    fn match_corpus(
        &self, title: &str, project: Option<&str>, cwd: Option<&str>,
        user_prompts: &[String], assistant_chunks: &[String],
    ) -> Option<SearchHitMatch> {
        let mut norm = String::new();
        // Restrict the corpus before ranking. A prompt must not hide a project
        // match or help a title-only query cover the rest of its terms.
        use SessionSearchScope::*;
        let title = if matches!(self.scope, All | Overview | Title) { title } else { "" };
        let (project, cwd) = if matches!(self.scope, All | Overview | Project) { (project, cwd) } else { (None, None) };
        let user_prompts = if matches!(self.scope, All | User) { user_prompts } else { &[] };
        let assistant_chunks = if matches!(self.scope, All | Assistant) { assistant_chunks } else { &[] };
        let users = self.match_messages(user_prompts, &mut norm);
        let assistants = self.match_messages(assistant_chunks, &mut norm);
        let total_hits = users.hits.saturating_add(assistants.hits).max(1);
        let bonus = total_hits.min(10);
        let hit = |score, match_role, m: TextMatch, raw: &str| Some(SearchHitMatch {
            score, match_role, match_count: total_hits,
            match_snippet: extract_search_snippet(raw, self, m.phrase, 140),
        });

        if let Some((m, raw)) = users.best && users.covered == self.all_terms {
            let score = match m.phrase {
                PhraseMatch::Exact => 130,
                PhraseMatch::Compact => 122,
                PhraseMatch::None if m.terms == self.all_terms => 110,
                PhraseMatch::None => 95,
            };
            return hit(score + bonus, "user", m, raw);
        }
        let title_match = self.match_text(title, &mut norm);
        if title_match.terms == self.all_terms {
            let score = match title_match.phrase {
                PhraseMatch::Exact => 85, PhraseMatch::Compact => 82, PhraseMatch::None => 78,
            };
            return hit(score + bonus, "title", title_match, title);
        }
        if let Some((m, raw)) = assistants.best && m.terms == self.all_terms {
            let score = match m.phrase {
                PhraseMatch::Exact => 70, PhraseMatch::Compact => 66, PhraseMatch::None => 62,
            };
            return hit(score + bonus, "assistant", m, raw);
        }

        let project = project.or_else(|| cwd.and_then(|c| Path::new(c).file_name()?.to_str())).unwrap_or("");
        let cwd = cwd.unwrap_or("");
        let project_match = self.match_text(project, &mut norm);
        let cwd_match = self.match_text(cwd, &mut norm);
        let covered_all = users.covered | assistants.covered | title_match.terms | project_match.terms | cwd_match.terms;
        if covered_all != self.all_terms { return None; }
        if let Some((m, raw)) = users.best { return hit(58 + bonus, "user", m, raw); }
        if let Some((m, raw)) = assistants.best { return hit(50 + bonus, "assistant", m, raw); }
        let (m, raw) = if cwd_match.rank() > project_match.rank() { (cwd_match, cwd) } else { (project_match, project) };
        let score = match m.phrase {
            PhraseMatch::Exact => 44, PhraseMatch::Compact => 42, PhraseMatch::None => 38,
        };
        hit(score, "project", m, raw)
    }

    fn match_session(&self, summary: &SessionSummary, corpus: &SearchCorpus) -> Option<SearchHitMatch> {
        self.match_corpus(&summary.title, summary.project.as_deref(), summary.cwd.as_deref(),
            &corpus.user_prompts, &corpus.assistant_chunks)
    }
}

impl SessionSearchHit {
    fn new(summary: SessionSummary, m: SearchHitMatch) -> Self {
        Self {
            summary, score: m.score, match_role: m.match_role.into(),
            match_snippet: m.match_snippet, match_count: m.match_count,
        }
    }
}

fn extract_search_snippet(raw: &str, query: &SearchQuery<'_>, phrase: PhraseMatch, max_chars: usize) -> String {
    let display = collapse_composed_display(raw);
    let chars: Vec<char> = display.chars().collect();
    if chars.len() <= max_chars { return display; }
    // Build only the representation that won the match. A partial term earlier in the
    // prompt must not steal the snippet from a compact phrase further down.
    let compact = phrase == PhraseMatch::Compact;
    let mut lower = String::with_capacity(display.len());
    let mut byte_to_char = Vec::with_capacity(display.len());
    for (ci, &ch) in chars.iter().enumerate() {
        if compact && ch.is_whitespace() { continue; }
        lower.extend(ch.to_lowercase());
        // All bytes of an expanded lowercase character (e.g. İ) map to the same display index.
        byte_to_char.resize(lower.len(), ci);
    }
    let needle = if compact { query.compact.as_deref().unwrap_or(query.phrase) } else { query.phrase };
    let (offset, len) = lower.find(needle).map(|pos| (pos, needle.len()))
        .or_else(|| query.terms.iter().filter_map(|t| lower.find(t).map(|pos| (pos, t.len()))).min())
        .unwrap_or((0, 1));
    let first = byte_to_char[offset];
    let span = byte_to_char[offset + len - 1] - first + 1;
    let start = first.saturating_sub(max_chars.saturating_sub(span) / 2).min(chars.len() - max_chars);
    let end = start + max_chars;
    let mut out = String::with_capacity(max_chars + 4);
    if start > 0 { out.push('…'); }
    out.extend(&chars[start..end]);
    if end < chars.len() { out.push('…'); }
    out
}

/// Scores a session's user prompts, title, assistant replies, and project/cwd against a search query.
pub(crate) fn match_search_corpus(
    scope: SessionSearchScope,
    query: &str,
    title: &str,
    project: Option<&str>,
    cwd: Option<&str>,
    user_prompts: &[String],
    assistant_chunks: &[String],
) -> Option<SearchHitMatch> {
    SearchQuery::new(&normalize_search_text(query), scope)?.match_corpus(title, project, cwd, user_prompts, assistant_chunks)
}

const ANTIGRAVITY_SEARCH_DIRS: usize = 600;
const CLAUDE_SEARCH_FILES: usize = 800;
const CODEX_SEARCH_FILES: usize = 1000;
const MAX_FULL_SCANS_PER_PROVIDER: usize = 64;
// A full search must not evict the first provider's cached parses while scanning the last.
const SESSION_CACHE_CAP: usize = ANTIGRAVITY_SEARCH_DIRS + CLAUDE_SEARCH_FILES + CODEX_SEARCH_FILES + 256;

fn sort_search_hits(hits: &mut [SessionSearchHit]) {
    hits.sort_by(|a, b| {
        b.score.cmp(&a.score)
            .then_with(|| b.summary.updated_at.cmp(&a.summary.updated_at))
            .then_with(|| b.match_count.cmp(&a.match_count))
            .then_with(|| a.summary.id.cmp(&b.summary.id))
    });
}

pub(crate) struct SessionSearchOptions<'a> {
    pub scope: SessionSearchScope,
    pub provider: Option<ProviderKind>,
    pub limit: usize,
    pub include_background: bool,
    pub visible: &'a (dyn Fn(&SessionSummary) -> bool + Sync),
}

struct SessionSearch<'a> {
    query: SearchQuery<'a>,
    indexes: &'a SessionIndexes,
    tracker: TrackerSnapshot,
    now: DateTime<Utc>,
    options: SessionSearchOptions<'a>,
    deadline: Instant,
}

impl SessionSearch<'_> {
    fn visible_summary(&self, file: &TranscriptFile, facts: &SummaryFacts, turn: &TurnFacts) -> Option<SessionSummary> {
        let summary = file.present(facts, turn, self.indexes, &self.tracker, self.now, file.version).0;
        if !self.options.include_background && (summary.is_background_worker || self.indexes.is_archived(&summary)) {
            return None;
        }
        if !(self.options.visible)(&summary) { return None; }
        remember_path_hint(summary.provider, &summary.id, &file.path);
        Some(summary)
    }

    /// Asks `visible` with the ids that the index knows, so that no hidden chat is unpacked.
    fn may_show(&self, file: &TranscriptFile) -> bool {
        let mut known = MessageAcc::new(ParseMessages::SummaryOnly);
        known.last_user = Some(String::new());
        known.build(
            file.version.modified, ProviderKind::Codex, file_stem_str(&file.path), file.facts().and_then(|f| f.thread_id),
            String::new(), None, None, None, "", false, true, false, None, None,
        ).is_some_and(|p| (self.options.visible)(&p.facts.base))
    }

    fn codex_provider(&self, files: impl Iterator<Item = TranscriptFile>) -> Vec<SessionSearchHit> {
        let (packed, plain): (Vec<_>, Vec<_>) = files.filter(|f| self.may_show(f)).take(CODEX_SEARCH_FILES).partition(|f| compressed(&f.path));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let worker = || {
            let mut hits = Vec::new();
            while let Some(file) = packed.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                let entry = cache_entry(file);
                let sample = entry.summary.get().and_then(Option::as_ref);
                let complete = sample.is_some_and(|(facts, _)| !file.summary_truncated_for_search(ProviderKind::Codex)
                    && !facts.search.user_evicted && !facts.search.assistant_evicted);
                let parsed = if !self.query.scope.messages() {
                    file.cached_summary(&entry, ProviderKind::Codex, "", ParseMessages::SummaryOnly)
                } else if complete || (entry.full_search.get().is_none() && Instant::now() >= self.deadline) {
                    sample
                } else {
                    file.cached_summary(&entry, ProviderKind::Codex, "", ParseMessages::SearchFull)
                };
                if let Some((facts, turn)) = parsed
                    && let Some(summary) = self.visible_summary(file, facts, turn)
                    && let Some(m) = self.query.match_session(&summary, &facts.search)
                {
                    hits.push(SessionSearchHit::new(summary, m));
                }
            }
            #[cfg(test)] let opens = TRANSCRIPT_OPENS.get();
            #[cfg(not(test))] let opens = 0usize;
            (hits, opens)
        };
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..packed.len().min(4)).map(|_| scope.spawn(worker)).collect();
            let mut hits = self.provider(ProviderKind::Codex, plain.into_iter().map(|f| (String::new(), f)));
            for handle in workers {
                let (found, opens) = handle.join().unwrap();
                #[cfg(test)] TRANSCRIPT_OPENS.with(|c| c.set(c.get() + opens));
                #[cfg(not(test))] let _ = opens;
                hits.extend(found);
            }
            sort_search_hits(&mut hits);
            hits.truncate(self.options.limit);
            hits
        })
    }

    fn provider(
        &self, provider: ProviderKind, files: impl IntoIterator<Item = (String, TranscriptFile)>,
    ) -> Vec<SessionSearchHit> {
        let mut hits = Vec::new();
        let mut user_scans = Vec::new();
        let mut assistant_scans = Vec::new();

        // Pass 1. Match every visible candidate before spending any full-file reads.
        let mut remaining = match provider {
            ProviderKind::Claude => CLAUDE_SEARCH_FILES,
            ProviderKind::Codex => CODEX_SEARCH_FILES,
            ProviderKind::Antigravity => ANTIGRAVITY_SEARCH_DIRS,
        };
        for (id, file) in files {
            if remaining == 0 { break; }
            let entry = cache_entry(&file);
            let summary = file.cached_summary(&entry, provider, &id, ParseMessages::SummaryOnly);
            if !self.options.include_background && provider == ProviderKind::Claude && !file.claude_candidate(self.indexes, &self.tracker) { continue; }
            let truncated = file.summary_truncated_for_search(provider);
            let detail_slot = entry.detail.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, d)| d.clone());
            let full_slot = entry.full_search.get();
            let detail = detail_slot.as_ref().and_then(Option::as_ref);
            let can_scan = self.query.scope.messages() && full_slot.is_none() && (detail_slot.is_none()
                || detail.is_some_and(|d| d.facts.search.user_evicted || d.facts.search.assistant_evicted));
            let loaded = full_slot.and_then(Option::as_ref).map(|(f, t)| (f, t.as_ref()))
                .or_else(|| detail.map(|d| (&d.facts, &d.turn)));
            let best = loaded.or_else(|| summary.map(|(f, t)| (f, t.as_ref())));
            let Some((facts, turn)) = best else {
                // A skipped middle can contain the only user message in the file.
                if can_scan && truncated && entry.summary.get().is_some() {
                    remaining -= 1;
                    user_scans.push((id, file, entry, None));
                }
                continue;
            };
            remaining -= 1;
            let Some(visible) = self.visible_summary(&file, facts, turn) else { continue };
            let mut matched = self.query.match_session(&visible, &facts.search);
            // Cache enrichment must be monotonic: opening detail/full_search must never lose a prompt
            // that was present in the sampled summary corpus.
            if loaded.is_some()
                && let Some((sum_facts, _)) = summary
                && let Some(sum_match) = self.query.match_session(&visible, &sum_facts.search)
                && matched.as_ref().is_none_or(|cur| sum_match.score > cur.score)
            {
                matched = Some(sum_match);
            }
            let hit = matched.map(|m| SessionSearchHit::new(visible, m));
            let strong_user_hit = hit.as_ref().is_some_and(|m| m.match_role == "user" && m.score >= 120);
            if can_scan && !strong_user_hit && (truncated || facts.search.user_evicted) {
                user_scans.push((id, file, entry, hit));
            } else if can_scan && !strong_user_hit && facts.search.assistant_evicted {
                assistant_scans.push((id, file, entry, hit));
            } else {
                hits.extend(hit);
            }
        }

        // Pass 2. Preserve recency within each tier and retain summary hits past the budget.
        for (i, (id, file, entry, mut hit)) in user_scans.into_iter().chain(assistant_scans).enumerate() {
            if i < MAX_FULL_SCANS_PER_PROVIDER
                && let Some((facts, turn)) = file.cached_summary(&entry, provider, &id, ParseMessages::SearchFull)
            {
                let Some(summary) = self.visible_summary(&file, facts, turn) else { continue };
                if let Some(deep) = self.query.match_session(&summary, &facts.search)
                    && hit.as_ref().is_none_or(|old| deep.score > old.score)
                {
                    hit = Some(SessionSearchHit::new(summary, deep));
                }
            }
            hits.extend(hit);
        }
        sort_search_hits(&mut hits);
        hits.truncate(self.options.limit);
        hits
    }
}

/// Returns up to `limit` candidates per provider for the final live/disk merge.
pub(crate) fn search_unified_sessions(query: &str, options: SessionSearchOptions<'_>) -> Vec<SessionSearchHit> {
    if query.trim().is_empty() || options.limit == 0 { return Vec::new(); }
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    sweep_session_entries();
    search_sessions_in(&home, query, options, &SessionIndexes::load(), Utc::now())
}

#[cfg(test)]
pub(crate) fn search_fixture_sessions(home: &Path, query: &str, options: SessionSearchOptions<'_>) -> Vec<SessionSearchHit> {
    search_sessions_in(home, query, options, &SessionIndexes::default(), Utc::now())
}

fn search_sessions_in(
    home: &Path,
    query: &str,
    options: SessionSearchOptions<'_>,
    indexes: &SessionIndexes,
    now: DateTime<Utc>,
) -> Vec<SessionSearchHit> {
    if options.limit == 0 { return Vec::new(); }
    let provider = options.provider;
    let include_background = options.include_background;
    let normalized = normalize_search_text(query);
    let Some(query) = SearchQuery::new(&normalized, options.scope) else { return Vec::new() };
    let search = SessionSearch { query, indexes, tracker: TrackerSnapshot::capture(), now, options, deadline: Instant::now() + Duration::from_secs(12) };
    let (ag, claude, codex) = run_parallel_3(
        || {
            if provider.is_some_and(|p| p != ProviderKind::Antigravity) { return Vec::new(); }
            let files = collect_antigravity_files(home, if include_background { ANTIGRAVITY_SEARCH_DIRS } else { MAX_SCAN_FILES }).into_iter()
                .filter(|(id, _)| include_background || !indexes.antigravity.get(id).is_some_and(|m| m.is_background));
            search.provider(ProviderKind::Antigravity, files)
        },
        || {
            if provider.is_some_and(|p| p != ProviderKind::Claude) { return Vec::new(); }
            let files = collect_claude_files(home, if include_background { CLAUDE_SEARCH_FILES } else { MAX_SCAN_FILES }).into_iter()
                .filter(|f| include_background || f.claude_candidate(indexes, &search.tracker))
                .map(|f| (String::new(), f));
            search.provider(ProviderKind::Claude, files)
        },
        || {
            if provider.is_some_and(|p| p != ProviderKind::Codex) { return Vec::new(); }
            let files = sorted_codex_files(home, &indexes.codex).into_iter().take(if include_background { CODEX_SEARCH_FILES } else { MAX_SCAN_FILES })
                .filter(|f| codex_candidate(f, &indexes.codex, include_background));
            search.codex_provider(files)
        },
    );
    let mut hits: Vec<_> = ag.into_iter().chain(claude).chain(codex).collect();
    sort_search_hits(&mut hits);
    hits
}

fn is_valid_session_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.starts_with('-') && s != "." && s != ".."
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Only stat matching files. For a Codex thread the newest matching stem wins.
fn find_jsonl_recursive(dir: &Path, depth: usize, allow_zst: bool, matches: &impl Fn(&str) -> bool) -> Option<TranscriptFile> {
    if depth == 0 { return None; }
    let mut best: Option<TranscriptFile> = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let wanted = jsonl_path(&path, allow_zst) && matches(&file_stem_str(&path));
        let (is_dir, meta) = match entry.file_type() {
            Ok(ft) if !ft.is_symlink() => {
                if ft.is_dir() { (true, None) }
                else if ft.is_file() && wanted { (false, entry.metadata().ok()) }
                else { continue }
            }
            _ => match fs::metadata(&path) { Ok(m) => (m.is_dir(), Some(m)), Err(_) => continue },
        };
        let candidate = if is_dir {
            find_jsonl_recursive(&path, depth - 1, allow_zst, matches)
        } else if wanted && let Some(version) = meta.and_then(|m| FileVersion::from_metadata(m).ok()) {
            Some(prefer_plain(TranscriptFile { path, version }))
        } else { None };
        if let Some(file) = candidate {
            if !allow_zst { return Some(file); }
            if best.as_ref().is_none_or(|old| file_stem_str(&old.path) < file_stem_str(&file.path)) { best = Some(file); }
        }
    }
    best
}

fn prefer_plain(file: TranscriptFile) -> TranscriptFile {
    if compressed(&file.path) {
        let path = file.path.with_extension("");
        if let Some(version) = FileVersion::of(&path) { return TranscriptFile { path, version }; }
    }
    file
}

fn find_jsonl_by_id(provider: ProviderKind, root: PathBuf, depth: usize, id: &str, accept: impl Fn(&TranscriptFile) -> bool) -> Option<TranscriptFile> {
    let file = lookup_path_hint(provider, id).map(prefer_plain)
        .filter(|f| f.path.starts_with(&root) && file_stem_str(&f.path) == id && accept(f))
        .or_else(|| find_jsonl_recursive(&root, depth, provider == ProviderKind::Codex, &|stem| stem == id).filter(|f| accept(f)))?;
    remember_path_hint(provider, id, &file.path);
    Some(file)
}

fn find_codex_file(home: &Path, id: &str, index: &CodexIndex) -> Option<TranscriptFile> {
    // Archiving a chat in Codex moves its file to the second folder.
    let roots = ["sessions", "archived_sessions"].map(|dir| home.join(".codex").join(dir));
    let thread = index.thread_for_stem(id);
    let indexed = thread.as_ref().and_then(|t| index.threads.get(t)).and_then(|m| m.rollout.as_deref());
    let exact = |id: &str| roots.iter().find_map(|root| find_jsonl_by_id(ProviderKind::Codex, root.clone(), 4, id, |_| true));
    let file = indexed.and_then(exact).or_else(|| {
        if let Some(t) = &thread && uuid::Uuid::parse_str(t).is_ok() {
            roots.iter().find_map(|root| find_jsonl_recursive(root, 4, true, &|stem| extract_codex_thread_uuid(stem).as_ref() == Some(t)))
        } else { exact(id) }
    })?;
    codex_candidate(&file, index, true).then_some(file)
}

/// Fast `stat()`-based stamp for WebSocket session watchers: changes whenever the transcript file
/// grows, its mtime changes, or an active local CLI run starts/stops.
pub fn session_watch_stamp(provider: ProviderKind, id: &str) -> Option<crate::harness::ws::SessionStamp> {
    if id.is_empty() || id == "." || id == ".." || id.contains('/') || id.contains('\\') || id.contains("..") { return None; }
    let file = match provider {
        ProviderKind::Antigravity => {
            // Re-check both stores so a switch from CLI <-> Desktop is detected immediately.
            let home = dirs::home_dir()?;
            find_antigravity_transcript(&home, id)?
        }
        ProviderKind::Codex => {
            let home = dirs::home_dir()?;
            find_codex_file(&home, id, &load_codex_index())?
        }
        ProviderKind::Claude => {
            let home = dirs::home_dir()?;
            find_jsonl_by_id(provider, home.join(".claude/projects"), 2, id, |_| true)?
        }
    };
    let key = if provider == ProviderKind::Codex { tracker_key(provider, &file_stem_str(&file.path)) } else { tracker_key(provider, id) };
    let active_run = with_tracker(|t| t.running.contains_key(&key));
    Some(file.watch_stamp(active_run))
}

pub fn get_session_detail(provider: ProviderKind, id: &str) -> Option<SessionDetail> {
    get_session_detail_with_options(provider, id, false)
}

pub(crate) fn get_session_summary(provider: ProviderKind, id: &str) -> Option<SessionSummary> {
    let (file, indexes) = session_file(provider, id)?;
    let tracker = TrackerSnapshot::capture_one(provider, id);
    file.summary(provider, id, &indexes, &tracker, Utc::now())
}

pub(crate) fn get_session_for_continuation(provider: ProviderKind, id: &str) -> Option<SessionDetail> {
    let (file, indexes) = session_file(provider, id)?;
    file.detail_with_requests(provider, id, &indexes, true)
}

pub(crate) fn get_session_detail_with_options(provider: ProviderKind, id: &str, full: bool) -> Option<SessionDetail> {
    let (file, indexes) = session_file(provider, id)?;
    if full { file.full_detail(provider, id, &indexes) } else { file.detail(provider, id, &indexes) }
}

/// Only the preview endpoint needs these bytes. Never attach them to session
/// details or the message cache, and never open the path supplied by a caller.
pub(crate) fn codex_viewed_image(id: &str, path: &str, view_id: Option<&str>) -> Option<(String, Vec<u8>)> {
    const WINDOW: u64 = 64 * 1024 * 1024;
    if !crate::harness::valid_resume_id(id) || !path.starts_with('/') { return None; }
    let target = crate::session_rich::codex_image_path(path)?;
    let (file, _) = session_file(ProviderKind::Codex, id)?;
    let mut input = open_transcript(&file.path).ok()?;
    let zst = compressed(&file.path);
    let len = input.metadata().ok()?.len();
    if zst && len > WINDOW { return None; }
    let skip = len.saturating_sub(WINDOW);
    if skip > 0 { input.seek(SeekFrom::Start(skip - 1)).ok()?; }
    // Plain files can seek to their last 64 MiB. A compressed transcript must
    // fit within the decoded budget too; a prefix may contain a stale capture.
    let mut reader = crate::recap::transcript_reader(input, zst).ok()?.take(WINDOW + 1);
    if skip > 0 { reader.skip_until(b'\n').ok()?; }
    let found = scan_viewed_image(&mut reader, &target, view_id)?;
    (!zst || reader.limit() > 0).then_some(found)
}

const VIEWED_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const VIEWED_IMAGE_BASE64: usize = VIEWED_IMAGE_BYTES.div_ceil(3) * 4;

fn decode_viewed_image(output: &Value) -> Option<(String, Vec<u8>)> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut images = output.as_array()?.iter().filter(|part| part["type"] == "input_image");
    let data = images.next()?["image_url"].as_str()?.strip_prefix("data:")?;
    if images.next().is_some() { return None; }
    let (mime, encoded) = data.split_once(";base64,")?;
    if !matches!(mime, "image/jpeg" | "image/png" | "image/gif" | "image/webp")
        || encoded.is_empty() || encoded.len() > VIEWED_IMAGE_BASE64 { return None; }
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() <= VIEWED_IMAGE_BYTES).then(|| (mime.to_owned(), bytes))
}

fn scan_viewed_image(mut reader: impl BufRead, path: &str, view_id: Option<&str>) -> Option<(String, Vec<u8>)> {
    // An exec wrapper needs an ImageView to identify the path and view ID.
    // A direct view_image call supplies both itself and may repeat them in an event.
    enum Call { Exec, ExecViewed, Direct }
    const LINE: u64 = (VIEWED_IMAGE_BASE64 + 256 * 1024) as u64;
    let nfc = icu_normalizer::ComposingNormalizer::new_nfc();
    let target = nfc.normalize(path);
    let matches_id = |id: &str| !id.is_empty() && id.len() <= 512 && view_id.is_none_or(|wanted| wanted == id);
    let mut found = None;
    let mut event_id: Option<String> = None;
    let mut direct_id: Option<String> = None;
    let mut pending: Option<(String, Call)> = None;
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let count = reader.by_ref().take(LINE + 1).read_until(b'\n', &mut raw).ok()?;
        if count == 0 { break; }
        if count as u64 > LINE {
            pending = None;
            if raw.last() != Some(&b'\n') { reader.skip_until(b'\n').ok()?; }
            continue;
        }
        let Ok(line) = std::str::from_utf8(&raw) else { pending = None; continue };
        if !line.contains("\"custom_tool_call\"") && !line.contains("\"function_call\"")
            && !(pending.is_some() && line.contains("_call_output\"")) && !line.contains("item_completed")
            && !line.contains("task_") && !line.contains("turn_aborted") && !line.contains("user_message") { continue; }
        let Ok(row) = serde_json::from_str::<Value>(line) else { pending = None; continue };
        let p = &row["payload"];
        match (row["type"].as_str(), p["type"].as_str()) {
            (Some("response_item"), Some("custom_tool_call" | "function_call")) => {
                let overlaps = pending.take().is_some();
                let Some(call) = p["call_id"].as_str().filter(|s| !s.is_empty() && s.len() <= 512) else { continue };
                if p["type"] == "function_call" {
                    if matches_id(call) && crate::session_rich::codex_image_argument(p).is_some_and(|s| nfc.normalize(&s) == target) {
                        // The matching completion event may precede the call or
                        // follow its output. Both still identify the same view.
                        if direct_id.is_some() || found.is_some() || event_id.as_deref().is_some_and(|id| id != call) { return None; }
                        direct_id = Some(call.to_owned());
                        if !overlaps { pending = Some((call.to_owned(), Call::Direct)); }
                    }
                } else if !overlaps && p["name"] == "exec" && p["input"].as_str().is_some_and(|s| s.contains("view_image")) {
                    pending = Some((call.to_owned(), Call::Exec));
                }
            }
            (Some("event_msg"), Some("item_completed"))
                if matches!(p["item"]["type"].as_str(), Some("ImageView" | "imageView")) => {
                let item = &p["item"];
                let Some(id) = item["id"].as_str().filter(|id| matches_id(id))
                    .filter(|_| item["path"].as_str().and_then(crate::session_rich::codex_image_path)
                        .is_some_and(|actual| nfc.normalize(&actual) == target)) else {
                    pending = None;
                    continue;
                };
                // With no view ID a reused path is ambiguous. A duplicate ID
                // cannot uniquely identify a recording either.
                if event_id.is_some() || direct_id.as_deref().is_some_and(|call| call != id) { return None; }
                event_id = Some(id.to_owned());
                if direct_id.is_some() {
                    if matches!(pending, Some((_, Call::Exec))) { return None; }
                    continue;
                }
                if let Some((_, state @ Call::Exec)) = &mut pending { *state = Call::ExecViewed; }
                else { pending = None; }
            }
            (Some("response_item"), Some(output @ ("custom_tool_call_output" | "function_call_output"))) => {
                if let Some((call, state)) = pending.take() && p["call_id"].as_str() == Some(&call)
                    && matches!((output, state), ("custom_tool_call_output", Call::ExecViewed)
                        | ("function_call_output", Call::Direct)) {
                    found = decode_viewed_image(&p["output"]);
                }
            }
            (Some("event_msg"), Some("task_started" | "task_complete" | "turn_aborted" | "user_message")) => pending = None,
            _ => {}
        }
    }
    found
}

fn session_file(provider: ProviderKind, id: &str) -> Option<(TranscriptFile, SessionIndexes)> {
    if id.is_empty() || id == "." || id == ".." || id.contains('/') || id.contains('\\') || id.contains("..") { return None; }
    let home = dirs::home_dir()?;
    Some(match provider {
        ProviderKind::Codex => {
            #[cfg(test)]
            let fixture = CODEX_FIXTURE_HOME.with_borrow(Clone::clone);
            #[cfg(test)]
            let (home, codex) = fixture.map_or_else(|| (home, load_codex_index()), |h| (h, Arc::default()));
            #[cfg(not(test))]
            let codex = load_codex_index();
            (find_codex_file(&home, id, &codex)?, SessionIndexes { codex, ..Default::default() })
        }
        ProviderKind::Claude => (find_jsonl_by_id(provider, home.join(".claude/projects"), 2, id, |_| true)?,
            SessionIndexes { claude_desktop: load_claude_desktop_index_inner(false), claude_runtime: load_claude_session_statuses(), ..Default::default() }),
        ProviderKind::Antigravity => (find_antigravity_transcript(&home, id)?,
            SessionIndexes { antigravity: load_antigravity_index(), ..Default::default() }),
    })
}

// --- Native app launch, deep links, and CLI session control ---

const ALLOWED_GUI_AI_APPS: &[&str] = &["Codex", "ChatGPT", "Claude", "Antigravity", "Cursor"];

fn is_allowed_gui_ai_app(app: &str) -> bool { ALLOWED_GUI_AI_APPS.iter().any(|a| a.eq_ignore_ascii_case(app)) }

fn resolve_native_app_candidates(provider: ProviderKind, app_override: Option<&str>) -> Vec<String> {
    if let Some(ov) = app_override.and_then(trim_ne) {
        return ALLOWED_GUI_AI_APPS.iter().find(|a| a.eq_ignore_ascii_case(ov)).map(|&c| vec![c.to_owned()]).unwrap_or_default();
    }
    match provider {
        ProviderKind::Antigravity => vec!["Antigravity".into()],
        ProviderKind::Claude => vec!["Claude".into(), "Terminal".into()],
        ProviderKind::Codex => vec!["Codex".into(), "ChatGPT".into(), "Terminal".into()],
    }
}

fn extract_codex_thread_uuid(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let t = raw.rsplit_once('_').filter(|(_, segment)| segment.len() == 36 && uuid::Uuid::parse_str(segment).is_ok())
        .map_or(raw, |(stem, _)| stem);
    if let Ok(u) = uuid::Uuid::parse_str(t) { return Some(u.to_string()); }
    if t.len() > 37 && t.as_bytes()[t.len() - 37] == b'-' && let Some(tail) = t.get(t.len() - 36..) && let Ok(u) = uuid::Uuid::parse_str(tail) {
        return Some(u.to_string());
    }
    (is_valid_session_id(t) && !t.starts_with("rollout-")).then(|| t.to_owned())
}

fn find_live_claude_host_session_id(cli_session_id: &str) -> Option<String> {
    let cands: Vec<_> = read_claude_runtime_rows(&dirs::home_dir()?).into_iter()
        .filter(|r| r.session_id == cli_session_id).filter_map(|r| Some((r.pid?, r.host_session_id?))).collect();
    if cands.is_empty() { return None; }
    let alive = read_alive_pids();
    cands.into_iter().find(|(pid, _)| alive.contains(pid)).map(|(_, id)| id)
}

#[derive(Default)]
struct ClaudeDesktopTarget { local_id: Option<String>, meta: Option<ClaudeDesktopMeta> }

fn resolve_claude_desktop_target(rid: &str) -> ClaudeDesktopTarget {
    resolve_claude_desktop_target_with(rid, load_claude_desktop_index_inner, find_live_claude_host_session_id)
}

fn resolve_claude_desktop_target_with(rid: &str, load: impl Fn(bool) -> Arc<HashMap<String, ClaudeDesktopMeta>>, live_host: impl FnOnce(&str) -> Option<String>) -> ClaudeDesktopTarget {
    let direct = rid.starts_with("local_");
    let mut index = load(false);
    let host = if direct { None } else { live_host(rid) };
    let stale = match host.as_deref() { Some(id) => !index.contains_key(id), None => !index.get(rid).is_some_and(|m| direct || !m.is_archived) };
    if stale { index = load(true); }
    if let Some(id) = host { return ClaudeDesktopTarget { meta: index.get(&id).cloned(), local_id: Some(id) }; }
    let meta = index.get(rid).cloned();
    let local_id = if direct { Some(rid.to_owned()) } else { meta.as_ref().filter(|m| !m.is_archived).map(|m| m.desktop_session_id.clone()) };
    ClaudeDesktopTarget { local_id, meta }
}

fn claude_deep_url(rid: &str, cwd: Option<&str>, local_id: Option<&str>) -> String {
    if let Some(id) = local_id {
        let mut url = url::Url::parse("claude://code/continue").unwrap();
        url.query_pairs_mut().append_pair("session", id).append_pair("source", "desktop_action");
        url.into()
    } else {
        let mut url = url::Url::parse("claude://resume").unwrap();
        url.query_pairs_mut().append_pair("session", rid);
        if let Some(dir) = cwd.and_then(trim_ne) { url.query_pairs_mut().append_pair("cwd", dir); }
        url.into()
    }
}

fn build_session_deep_link(provider: ProviderKind, resume_id: Option<&str>, cwd: Option<&str>) -> Option<(String, String)> {
    let rid = resume_id.map(str::trim).filter(|s| is_valid_session_id(s))?;
    match provider {
        ProviderKind::Codex => Some((format!("codex://threads/{}", extract_codex_thread_uuid(rid)?), "Codex".into())),
        ProviderKind::Claude => {
            let target = if rid.starts_with("local_") { Some(rid.to_owned()) } else { resolve_claude_desktop_target(rid).local_id };
            Some((claude_deep_url(rid, cwd, target.as_deref()), "Claude".into()))
        }
        ProviderKind::Antigravity => None,
    }
}

pub fn resolve_notification_launch_info(provider: ProviderKind, session_id: &str, resume_id: Option<&str>, cwd: Option<&str>) -> (String, Option<String>) {
    let rid = resume_id.and_then(trim_ne).or_else(|| trim_ne(session_id));
    let bundle = match provider { ProviderKind::Codex => "com.openai.codex", ProviderKind::Claude => "com.anthropic.claudefordesktop", ProviderKind::Antigravity => "com.google.antigravity" };
    (bundle.to_owned(), build_session_deep_link(provider, rid, cwd).map(|(u, _)| u))
}

pub fn resolve_notification_claude_profile(provider: ProviderKind, session_id: &str, resume_id: Option<&str>) -> Option<String> {
    notification_claude_profile_with(provider, session_id, resume_id, resolve_claude_desktop_target)
}

fn notification_claude_profile_with(provider: ProviderKind, session_id: &str, resume_id: Option<&str>, resolve: impl Fn(&str) -> ClaudeDesktopTarget) -> Option<String> {
    if provider != ProviderKind::Claude { return None; }
    let sid = session_id.trim();
    resume_id.map(str::trim).filter(|r| *r != sid).into_iter().chain([sid]).filter(|id| is_valid_session_id(id))
        .find_map(|id| resolve(id).meta)?.profile_dir.map(|d| d.to_string_lossy().into_owned())
}

async fn run_open(args: &[&str]) -> bool { Command::new("/usr/bin/open").args(args).status().await.is_ok_and(|s| s.success()) }

pub async fn open_native_app(req: OpenNativeAppReq) -> Result<OpenNativeAppResp, String> {
    let mut copied_prompt = false;
    if let Some(prompt) = req.prompt.as_deref().and_then(trim_ne) {
        let mut child = Command::new("/usr/bin/pbcopy").env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::piped()).spawn().map_err(|e| format!("pbcopy failed: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() { use tokio::io::AsyncWriteExt; let _ = stdin.write_all(prompt.as_bytes()).await; }
        copied_prompt = child.wait().await.map_err(|e| e.to_string())?.success();
    }
    let ov = req.app_override.as_deref().and_then(trim_ne);
    if req.provider == ProviderKind::Claude && ov.is_none_or(|a| a.eq_ignore_ascii_case("Claude")) {
        let rid = req.resume_id.as_deref().map(str::trim).filter(|id| is_valid_session_id(id));
        let target = rid.map(resolve_claude_desktop_target).unwrap_or_default();
        let deep_url = rid.map(|id| claude_deep_url(id, req.cwd.as_deref(), target.local_id.as_deref()));
        let window = crate::providers::claude::open_claude_profile_window(target.meta.as_ref().and_then(|m| m.profile_dir.as_deref()), deep_url.as_deref()).await?;
        return Ok(OpenNativeAppResp {
            ok: true,
            app_opened: target.meta.and_then(|m| m.profile_owner).map_or_else(|| "Claude".into(), |o| format!("Claude ({o})")),
            target_pid: window.pid, deep_linked: window.deep_linked, copied_prompt, auto_pasted: false, auto_sent: false,
            paste_hint: window.paste_hint.or_else(|| (copied_prompt && deep_url.is_none()).then(|| "Prompt copied — press ⌘V to paste.".into())),
        });
    }
    if req.provider == ProviderKind::Codex && req.app_override.is_none()
        && let Some((url, label)) = build_session_deep_link(req.provider, req.resume_id.as_deref(), req.cwd.as_deref())
        && (run_open(&["-b", "com.openai.codex", &url]).await || run_open(&[&url]).await)
    { return Ok(OpenNativeAppResp::simple(label, true, copied_prompt)); }
    if req.app_override.is_none() && req.provider == ProviderKind::Antigravity && run_open(&["-b", "com.google.antigravity"]).await {
        return Ok(OpenNativeAppResp::simple("Antigravity".into(), false, copied_prompt));
    }
    let candidates = resolve_native_app_candidates(req.provider, req.app_override.as_deref());
    for app in &candidates {
        if !run_open(&["-a", app]).await { continue; }
        let (mut auto_pasted, mut auto_sent, mut paste_hint) = (false, false, None);
        if copied_prompt && req.auto_paste && req.provider != ProviderKind::Antigravity && is_allowed_gui_ai_app(app) {
            let enter = if req.auto_send { "\n    delay 0.22\n    key code 36" } else { "" };
            let script = format!("on run argv\n  tell application (item 1 of argv) to activate\n  delay 0.55\n  tell application \"System Events\"\n    key code 9 using command down{enter}\n  end tell\nend run");
            match Command::new("/usr/bin/osascript").args(["-e", &script, "--", app]).output().await {
                Ok(out) if out.status.success() => { auto_pasted = true; auto_sent = req.auto_send; }
                Ok(out) => {
                    let e = String::from_utf8_lossy(&out.stderr);
                    paste_hint = Some(if e.contains("-1743") || e.contains("Not authorized to send Apple events") {
                        "Automation permission required (System Settings → Privacy & Security → Automation → allow nocap → System Events), or press ⌘V now."
                    } else if e.contains("not allowed") || e.contains("1002") || e.contains("assistive") {
                        "Accessibility permission required for auto-paste. Open Setup → Accessibility to enable nocap, or press ⌘V now."
                    } else { "Prompt copied — press ⌘V to paste." }.into());
                }
                Err(_) => paste_hint = Some("Prompt copied — press ⌘V to paste.".into()),
            }
        }
        return Ok(OpenNativeAppResp { ok: true, app_opened: app.clone(), target_pid: None, deep_linked: false, copied_prompt, auto_pasted, auto_sent, paste_hint });
    }
    Err(format!("Could not open any app from {:?}", candidates))
}

fn provider_cli_name(p: ProviderKind) -> Option<&'static str> {
    match p { ProviderKind::Codex => Some("codex"), ProviderKind::Claude => Some("claude"), ProviderKind::Antigravity => None }
}

fn find_cli_binary(name: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = dirs::home_dir().map(|h| [".local/bin", ".bun/bin", ".npm-global/bin", ".cargo/bin"].into_iter().map(|s| h.join(s)).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].into_iter().map(PathBuf::from));
    dirs.iter().chain(extra_dirs).map(|d| d.join(name)).find(|p| p.is_file())
}

fn enriched_path(extra_dirs: &[PathBuf]) -> String {
    let mut parts: Vec<String> = dirs::home_dir().map(|h| [".local/bin", ".bun/bin", ".cargo/bin"].into_iter().map(|s| h.join(s).display().to_string()).collect()).unwrap_or_default();
    parts.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].into_iter().map(str::to_owned));
    if let Ok(existing) = std::env::var("PATH") && !existing.is_empty() { parts.extend(existing.split(':').map(str::to_owned)); }
    for dir in extra_dirs {
        let path = dir.display().to_string();
        if !parts.contains(&path) { parts.push(path); }
    }
    parts.join(":")
}

fn cli_command(bin: &Path, path_env: &str, cwd: Option<&str>) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env("PATH", path_env).env("LANG", "en_US.UTF-8").env("LC_ALL", "en_US.UTF-8");
    if let Some(dir) = cwd.filter(|c| Path::new(c).is_dir()) { cmd.current_dir(dir); }
    cmd
}

fn is_codex_writer_conflict(stderr: &str) -> bool {
    let l = stderr.to_ascii_lowercase();
    l.contains("already has an active writer") || l.contains("thread-store conflict")
}

fn format_cli_error(provider: ProviderKind, bin: &str, status: std::process::ExitStatus, stderr: &str) -> String {
    if provider == ProviderKind::Codex && is_codex_writer_conflict(stderr) {
        return "CODEX_ACTIVE_WRITER: This Codex thread is currently open in Codex Desktop (or another CLI), so direct CLI resume conflicted with the active writer.".into();
    }
    let t = stderr.trim();
    if t.is_empty() { return format!("{bin} exited with status {status}"); }
    t.lines().rev().find(|l| l.trim_start().starts_with("Error:") || l.contains("error:")).map(|l| l.trim().to_owned())
        .unwrap_or_else(|| t.lines().take(3).collect::<Vec<_>>().join(" "))
}

struct CliRunCtx {
    provider: ProviderKind, bin_name: &'static str, bin: PathBuf, path_env: String,
    cwd: Option<String>, resume_id: String, prompt: String, key: String,
}

async fn queue_codex_prompt(ctx: &CliRunCtx, ok_hint: &str, err_prefix: &str) -> Result<SendSessionPromptResp, String> {
    match run_codex_queue(&ctx.bin, &ctx.path_env, ctx.cwd.as_deref(), &ctx.resume_id, &ctx.prompt).await {
        Ok(()) => Ok(SendSessionPromptResp::cli_ok(ctx.provider, "native_cli_queued", Some(ok_hint.into()))),
        Err(e) => Err(format!("{err_prefix} ({e}).")),
    }
}

async fn run_codex_queue(bin: &Path, path_env: &str, cwd: Option<&str>, resume_id: &str, prompt: &str) -> Result<(), String> {
    if !is_valid_session_id(resume_id) { return Err("Invalid session ID".into()); }
    let mut cmd = cli_command(bin, path_env, cwd);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true)
        .args(["queue", &format!("--thread={resume_id}"), &format!("--message={prompt}")]);
    match tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => Ok(()),
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Err(if err.is_empty() { format!("codex queue exited with status {}", out.status) } else { err.lines().take(2).collect::<Vec<_>>().join(" ") })
        }
        Ok(Err(e)) => Err(format!("codex queue spawn failed: {e}")),
        Err(_) => Err("codex queue timed out".into()),
    }
}

/// Queues a follow-up prompt directly into an active Codex Desktop/CLI thread without taking its writer lock.
pub async fn queue_codex_prompt_for_session(resume_id: &str, cwd: Option<&str>, prompt: &str, extra_dirs: &[PathBuf]) -> Result<String, String> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() { return Err("empty_prompt".into()); }
    let bin = find_cli_binary("codex", extra_dirs).ok_or_else(|| "codex CLI is not installed on this Mac".to_owned())?;
    run_codex_queue(&bin, &enriched_path(extra_dirs), cwd.filter(|c| Path::new(c).is_dir()), resume_id.trim(), trimmed).await?;
    Ok("queued".into())
}

/// How long a send waits for its CLI to exit, so that a prompt which fails right away is reported in the reply.
const CLI_REPLY_WAIT: Duration = Duration::from_millis(900);
/// How long to wait for the rest of an exited CLI's stderr. A process it left behind can hold the pipe open for good.
const CLI_STDERR_GRACE: Duration = Duration::from_secs(1);

/// Sees one run through to its end and clears it from the tracker, whether or not anyone still waits for the result.
async fn reap_cli_run(ctx: CliRunCtx, generation: u64, mut child: Child, exited: oneshot::Sender<()>) -> Result<SendSessionPromptResp, String> {
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let reader = child.stderr.take().map(|mut pipe| {
        let stderr = Arc::clone(&stderr);
        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                let mut kept = stderr.lock().unwrap_or_else(|e| e.into_inner());
                let room = (64usize * 1024).saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
            }
        })
    });
    let status = child.wait().await;
    with_tracker(|t| t.set_pid(&ctx.key, generation, None));
    let _ = exited.send(());
    // On a timeout the reader keeps going by itself, so whatever still writes to the pipe is not cut off.
    if let Some(reader) = reader { let _ = tokio::time::timeout(CLI_STDERR_GRACE, reader).await; }
    let stderr = String::from_utf8_lossy(&stderr.lock().unwrap_or_else(|e| e.into_inner())).trim().to_owned();
    let ok = || Ok(SendSessionPromptResp::cli_ok(ctx.provider, "native_cli", None));
    let outcome = match status {
        _ if with_tracker(|t| t.stopped.contains(&generation)) => ok(),
        Ok(st) if st.success() => ok(),
        Ok(_) if ctx.provider == ProviderKind::Codex && is_codex_writer_conflict(&stderr) => {
            queue_codex_prompt(&ctx, "Thread is currently open in Codex Desktop — queued your prompt directly into that live thread.", "CODEX_ACTIVE_WRITER: This Codex thread is currently open in Codex Desktop — queue fallback failed").await
        }
        Ok(st) => Err(format_cli_error(ctx.provider, ctx.bin_name, st, &stderr)),
        Err(e) => Err(format!("wait failed: {e}")),
    };
    with_tracker(|t| t.settle(&ctx.key, generation, outcome.as_ref().err().cloned()));
    outcome
}

async fn run_cli_prompt(ctx: CliRunCtx, reply_wait: Duration) -> Result<SendSessionPromptResp, String> {
    // Checked and listed under one lock, so that two sends cannot both start a run on the same Codex thread.
    let generation = with_tracker(|t| (ctx.provider != ProviderKind::Codex || !t.running.contains_key(&ctx.key)).then(|| t.begin(&ctx.key)));
    let Some(generation) = generation else {
        let queued = queue_codex_prompt(&ctx, "Thread already has an active run — queued your prompt directly into this Codex thread.", "CODEX_ACTIVE_WRITER: This Codex thread already has an active run and queueing failed").await;
        with_tracker(|t| t.set_error(&ctx.key, queued.as_ref().err().cloned()));
        return queued;
    };
    let mut cmd = cli_command(&ctx.bin, &ctx.path_env, ctx.cwd.as_deref());
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    match ctx.provider {
        ProviderKind::Codex => { cmd.args(["exec", "resume", "--skip-git-repo-check", "--", &ctx.resume_id, &ctx.prompt]); }
        ProviderKind::Claude => { cmd.args([&format!("--resume={}", ctx.resume_id), "-p", "--", &ctx.prompt]); }
        ProviderKind::Antigravity => unreachable!(),
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            let msg = format!("spawn failed: {e}");
            with_tracker(|t| t.settle(&ctx.key, generation, Some(msg.clone())));
            return Err(msg);
        }
    };
    let stopped = with_tracker(|t| { t.set_pid(&ctx.key, generation, child.id()); t.stopped.contains(&generation) });
    // A stop that came in while the CLI was starting found no pid to signal.
    if stopped { let _ = child.start_kill(); }
    // The reaper owns the child from here on. This future is dropped if the caller disconnects, and the cleanup must not go with it.
    let (provider, (exited_tx, exited)) = (ctx.provider, oneshot::channel());
    let reaper = tokio::spawn(reap_cli_run(ctx, generation, child, exited_tx));
    if tokio::time::timeout(reply_wait, exited).await.is_err() { return Ok(SendSessionPromptResp::cli_ok(provider, "native_cli", None)); }
    reaper.await.unwrap_or_else(|e| Err(format!("wait failed: {e}")))
}

pub async fn send_prompt_to_session(req: SendSessionPromptReq) -> Result<SendSessionPromptResp, String> {
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() { return Err("Prompt is empty".into()); }
    if let Some(bin_name) = provider_cli_name(req.provider)
        && let (Some(bin), Some(rid)) = (find_cli_binary(bin_name, &[]), req.resume_id.as_deref().map(str::trim).filter(|s| is_valid_session_id(s)))
    {
        return run_cli_prompt(CliRunCtx {
            provider: req.provider, bin_name, bin, path_env: enriched_path(&[]),
            cwd: req.cwd.filter(|c| Path::new(c).is_dir()),
            resume_id: rid.to_owned(), prompt, key: tracker_key(req.provider, &req.session_id),
        }, CLI_REPLY_WAIT).await;
    }
    let resp = open_native_app(OpenNativeAppReq { provider: req.provider, prompt: Some(prompt), app_override: None, resume_id: req.resume_id, cwd: req.cwd, auto_paste: false, auto_send: false }).await?;
    Ok(SendSessionPromptResp { ok: resp.ok, mode: "native_app".into(), target: resp.app_opened, auto_sent: false, hint: Some("Copied safely to clipboard — select the matching conversation in Antigravity, then press ⌘V.".into()) })
}

pub async fn stop_session_run(req: StopSessionRunReq) -> StopSessionRunResp {
    let pid = with_tracker(|t| t.stop(&tracker_key(req.provider, &req.session_id))).and_then(|run| run.pid);
    if let Some(p) = pid { let _ = Command::new("/bin/kill").args(["-TERM", &p.to_string()]).status().await; }
    StopSessionRunResp { ok: true, stopped: pid.is_some() }
}

fn expand_user_dir(raw: Option<&str>) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let Some(s) = raw.and_then(trim_ne).filter(|&s| s != "~") else { return home };
    if let Some(rest) = s.strip_prefix("~/") { let p = home.join(rest); if p.is_dir() { return p; } }
    let p = PathBuf::from(s);
    if p.is_dir() { p } else { home }
}

pub async fn start_new_session(req: StartNewSessionReq) -> Result<StartNewSessionResp, String> {
    let prompt = req.prompt.trim().to_owned();
    if prompt.is_empty() { return Err("Prompt is empty".into()); }
    let bin_name = provider_cli_name(req.provider).ok_or_else(|| "New CLI chat is supported for Codex and Claude".to_owned())?;
    let bin = find_cli_binary(bin_name, &[]).ok_or_else(|| format!("'{bin_name}' CLI binary not found on this Mac"))?;
    let dir = expand_user_dir(req.cwd.as_deref());
    let (dir_str, provider, path_env) = (dir.display().to_string(), req.provider, enriched_path(&[]));
    tokio::spawn(async move {
        let mut cmd = cli_command(&bin, &path_env, dir.to_str());
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        match provider {
            ProviderKind::Codex => { cmd.args(["exec", "--skip-git-repo-check", "--", &prompt]); }
            ProviderKind::Claude => { cmd.args(["-p", "--", &prompt]); }
            ProviderKind::Antigravity => unreachable!(),
        }
        if let Ok(mut child) = cmd.spawn() { let _ = child.wait().await; }
    });
    Ok(StartNewSessionResp { ok: true, provider: req.provider, cwd: dir_str, hint: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PARENT: &str = "brain/conv/.system_generated/logs/transcript.jsonl";
    const KOREAN_DIR: &str = "\u{1109}\u{1162}\u{11B7}\u{1111}\u{1173}\u{11AF} \u{1111}\u{1169}\u{11AF}\u{1103}\u{1165}";
    const KOREAN_DIR_ESCAPED: &str = "%E1%84%89%E1%85%A2%E1%86%B7%E1%84%91%E1%85%B3%E1%86%AF%20%E1%84%91%E1%85%A9%E1%86%AF%E1%84%83%E1%85%A5";
    const EPHEMERAL: &str = "The following is an <EPHEMERAL_MESSAGE> not actually sent by the user. Do not acknowledge it.\n<EPHEMERAL_MESSAGE>\nRemember the active plan.\n</EPHEMERAL_MESSAGE>";

    struct Fixture { root: PathBuf, now: DateTime<Utc> }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("nocap-sessions-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            Self { root, now: DateTime::from_timestamp(1_800_000_000, 0).unwrap() }
        }
        fn time(&self, age_secs: i64) -> DateTime<Utc> { self.now - chrono::Duration::seconds(age_secs) }
        fn search(&self, query: &str, provider: Option<ProviderKind>, limit: usize) -> Vec<SessionSearchHit> {
            let options = SessionSearchOptions { scope: SessionSearchScope::All, provider, limit, include_background: false, visible: &|_| true };
            search_sessions_in(&self.root, query, options, &SessionIndexes::default(), self.now)
        }
        fn write(&self, rel: &str, rows: &[Value], age: i64) -> PathBuf {
            use std::io::Write;
            let p = self.root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let mut f = File::create(&p).unwrap();
            for r in rows { writeln!(f, "{r}").unwrap(); }
            f.set_modified(self.time(age).into()).unwrap();
            p
        }
        fn turn_state(&self, provider: ProviderKind, path: &Path) -> SessionTurnState {
            let meta = fs::metadata(path).unwrap();
            let (mtime, tail) = (meta.modified().unwrap(), read_turn_tail(open_transcript(path).unwrap(), meta.len()).unwrap());
            TurnFacts::from_tail(provider, &tail, mtime, path).evaluate(path, mtime, self.now, false)
        }
        fn is_live(&self, p: ProviderKind, path: &Path) -> bool { self.turn_state(p, path).is_live }
        fn sqlite(&self, rel: &str, sql: &str) -> PathBuf {
            let db = self.root.join(rel);
            fs::create_dir_all(db.parent().unwrap()).unwrap();
            let out = std::process::Command::new("/usr/bin/sqlite3").arg(&db).arg(sql).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            db
        }
        fn file(&self, path: PathBuf) -> TranscriptFile {
            TranscriptFile { version: FileVersion::from_metadata(fs::metadata(&path).unwrap()).unwrap(), path }
        }
        fn codex(&self, name: &str, payload: Value, prompt: &str, age: i64) {
            self.write(&format!(".codex/sessions/2026/12/05/{name}.jsonl"), &[
                json!({"type":"session_meta","payload":payload}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":prompt}}),
            ], age);
        }
        fn claude(&self, name: &str, ep: &str, cwd: &str, prompt: &str, age: i64) {
            let origin = if ep == "sdk-cli" { "sdk" } else { "human" };
            self.write(&format!(".claude/projects/demo/{name}.jsonl"), &[
                json!({"type":"attachment","entrypoint":ep}),
                json!({"type":"user","cwd":cwd,"turnOrigin":origin,"message":{"role":"user","content":prompt}}),
                json!({"type":"assistant","message":{"role":"assistant","content":"OK","stop_reason":"end_turn"}}),
            ], age);
        }
        fn ag(&self, id: &str, prompt: &str, age: i64) {
            self.write(&format!(".gemini/antigravity/brain/{id}/.system_generated/logs/transcript.jsonl"), &[
                json!({"type":"USER_INPUT","content":prompt}), json!({"type":"PLANNER_RESPONSE","content":"Done"}),
            ], age);
        }
        fn ag_cli(&self, id: &str, prompt: &str, age: i64) {
            self.write(&format!(".gemini/antigravity-cli/brain/{id}/.system_generated/logs/transcript.jsonl"), &[
                json!({"type":"USER_INPUT","content":prompt,"source":"USER_EXPLICIT","step_index":0}),
                json!({"type":"PLANNER_RESPONSE","content":"Done in the CLI","model":"gemini-cli-model","step_index":1}),
            ], age);
            self.write(&format!(".gemini/antigravity-cli/conversations/{id}.db"), &[], age);
        }
    }

    impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

    fn write_desktop(profile: &Path, local: &str, cli: &str, title: &str, archived: bool, activity: i64) -> PathBuf {
        let dir = profile.join("claude-code-sessions/org/space");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{local}.json"));
        fs::write(&path, json!({"cliSessionId": cli, "title": title, "isArchived": archived, "lastActivityAt": activity}).to_string()).unwrap();
        path
    }

    fn ids(s: &[SessionSummary]) -> Vec<&str> { let mut v: Vec<_> = s.iter().map(|x| x.id.as_str()).collect(); v.sort(); v }
    fn parse_ag(rows: &str) -> HashMap<String, AntigravityMeta> { parse_antigravity_summaries_with_projects(rows, &HashMap::new(), &HashMap::new()) }
    fn read_ag(db: &Path, pdir: Option<&Path>) -> Option<HashMap<String, AntigravityMeta>> {
        let (by_id, by_path) = pdir.map(read_antigravity_project_names).unwrap_or_default();
        read_antigravity_index_with_maps(db, &by_id, &by_path)
    }

    fn ag_rows(uri: &str) -> String {
        [
            format!("ag-real\tPlan  the migration\t[\"{uri}\"]\t\t0\t0"),
            "ag-untitled\t\t[\"file:///work/shop/.claude/worktrees/tidy-fox\"]\t\t0\t0".into(),
            "ag-sub\tReview worker\t[\"file:///work/shop\"]\tag-real\t1\t0".into(),
            "ag-parent-only\t\t[]\tag-real\t0\t0".into(),
            "ag-killed\t\t[\"file:///work/shop\"]\t\t0\t1".into(),
            "\tno id\t[]\t\t0\t0".into(), "short\trow".into(),
        ].join("\n")
    }

    fn swarm_fixture() -> (Fixture, SessionIndexes) {
        let f = Fixture::new();
        let exec = json!({"id":"w","source":"exec","originator":"codex_exec","thread_source":"user","cwd":"/work/shop"});
        let spawned = json!({"id":"s","source":{"subagent":{"thread_spawn":{"depth":1}}},"originator":"Codex Desktop","thread_source":"subagent","cwd":"/work/shop"});
        for i in 0..45 {
            f.codex(&format!("exec-{i}"), exec.clone(), "Run the audit", 10_000 + i);
            f.claude(&format!("worker-{i}"), "sdk-cli", "/work/shop", "Reply with just OK", 10_000 + i);
        }
        f.codex("spawned", spawned, "Review as a subagent", 10_050);
        let desk = |id: &str, cwd: Option<&str>| {
            let mut p = json!({"id":id,"source":"vscode","originator":"Codex Desktop","thread_source":"user"});
            if let Some(c) = cwd { p["cwd"] = json!(c); }
            p
        };
        f.codex("cx-real", desk("thr-real", Some("/work/shop")), "please fix the checkout flow", 20_000);
        f.codex("cx-nocwd", desk("thr-nocwd", None), "tidy the api", 20_100);
        f.codex("cx-archived", desk("thr-archived", Some("/work/old")), "an old idea", 20_200);
        f.codex("cx-unindexed", json!({"id":"thr-tui","source":"cli","originator":"codex-tui","cwd":"/work/cli"}), "terminal chat", 20_300);
        f.claude("cl-real", "claude-desktop", "/work/shop/.claude/worktrees/sample-worktree", "Refactor billing", 21_000);
        f.claude("cl-archived", "claude-desktop", "/work/shop", "Archived idea", 21_100);
        f.claude("cl-cli", "cli", "/work/cli", "Terminal session", 21_200);
        f.claude("cl-tmp", "cli", "/private/tmp", "Scratch run", 21_300);
        for (id, p, age) in [
            ("ag-sub", "You are a review worker", 10_000), ("ag-parent-only", "You are another worker", 10_001),
            ("ag-killed", "Internal conversation", 10_002), ("ag-orphan", "Spawned without a summary", 10_003),
            ("ag-real", "first prompt that is not the title", 22_000), ("ag-untitled", "Draw the architecture", 22_100),
            ("ag-unindexed", "Not known to the index", 22_200),
        ] { f.ag(id, p, age); }
        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let mut ag = parse_ag(&ag_rows(&uri));
        apply_antigravity_parents(&mut ag, "ag-orphan\tag-real\n");
        let cl = |id: &str, is_archived| (id.to_owned(), ClaudeDesktopMeta {
            desktop_session_id: format!("local_{id}"), title: Some(format!("Desktop {id}")),
            is_archived, last_activity_at: 1, profile_dir: None, profile_owner: None,
        });
        let indexes = SessionIndexes {
            codex: Arc::new(CodexIndex {
                threads: parse_codex_threads("thr-real\tFix checkout flow\tplease fix the checkout flow\t0\t/work/shop\nthr-nocwd\t\ttidy the api\t0\t/work/api/.claude/worktrees/tidy-fox\nthr-archived\tOld idea\tan old idea\t1\t/work/old\n"),
                ..Default::default()
            }),
            claude_desktop: Arc::new(HashMap::from([cl("cl-real", false), cl("cl-archived", true)])),
            antigravity: Arc::new(ag),
            ..Default::default()
        };
        (f, indexes)
    }

    #[test]
    fn indexes_default_and_isolated_profiles_with_deterministic_conflicts() {
        let f = Fixture::new();
        let (data, support) = (f.root.join("data"), f.root.join("Library/Application Support"));
        let (default, a, b) = (support.join("Claude"), data.join("nocap/claude-profiles/a"), support.join("nocap/claude-profiles/b"));
        let profiles = [&default, &a, &b];
        for (cli, order) in [("forward", [0, 1, 2]), ("reverse", [2, 1, 0])] {
            for i in order { write_desktop(profiles[i], &format!("local_{cli}_{i}"), cli, " Tied ", false, 6); }
        }
        write_desktop(&default, "local_default", "default", " Default title ", false, 5);
        write_desktop(&a, "local_old", "activity", "Older", false, 4);
        write_desktop(&b, "local_new", "activity", "Newer", false, 8);
        write_desktop(&a, "local_archived", "activity", "Archived", true, 99);
        write_desktop(&b, "local_only_archive", "archived", "Archive", true, 10);
        fs::write(default.join(".nocap-owner"), "ignored").unwrap();
        fs::write(a.join(".nocap-owner"), "  alice@example.test\n").unwrap();
        fs::write(b.join(".nocap-owner"), " bob@example.test ").unwrap();
        let index = scan_claude_desktop_roots(&f.root, &data);
        assert_eq!(index["default"].title.as_deref(), Some("Default title"));
        assert!(index["default"].profile_dir.is_none() && index["default"].profile_owner.is_none());
        assert_eq!((index["activity"].desktop_session_id.as_str(), index["activity"].profile_dir.as_ref(), index["activity"].is_archived), ("local_new", Some(&b), false));
        assert_eq!((index["archived"].profile_owner.as_deref(), index["archived"].is_archived), (Some("bob@example.test"), true));
        assert_eq!(index["local_archived"].profile_owner.as_deref(), Some("alice@example.test"));
        for cli in ["forward", "reverse"] { assert_eq!((index[cli].profile_dir.as_ref(), index[cli].title.as_deref()), (Some((&a).max(&b)), Some("Tied"))); }
        assert_eq!(scan_claude_desktop_roots(&f.root, &support)["forward"].profile_dir.as_ref(), Some(&b));
    }

    #[cfg(unix)]
    #[test]
    fn scan_rejects_links_at_every_desktop_session_level() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let support = f.root.join("Library/Application Support");
        let base = support.join("nocap/claude-profiles");
        let (good, outside) = (base.join("good"), f.root.join("outside"));
        let secret = write_desktop(&outside, "local_external", "external", "External", false, 1);
        let valid = write_desktop(&good, "local_good", "good", "Good", false, 1);
        let (sessions, ext) = (good.join("claude-code-sessions"), outside.join("claude-code-sessions"));
        symlink(&outside, support.join("Claude")).unwrap();
        symlink(&outside, base.join("linked-profile")).unwrap();
        let linked = base.join("linked-sessions"); fs::create_dir(&linked).unwrap();
        symlink(&ext, linked.join("claude-code-sessions")).unwrap();
        symlink(ext.join("org"), sessions.join("other-org")).unwrap();
        symlink(ext.join("org/space"), sessions.join("org/other-space")).unwrap();
        symlink(secret, valid.with_file_name("local_link.json")).unwrap();
        fs::write(outside.join(".nocap-owner"), "external-owner").unwrap();
        symlink(outside.join(".nocap-owner"), good.join(".nocap-owner")).unwrap();
        write_desktop(&base.join("outer/inner"), "local_nested", "nested", "Nested", false, 1);
        let index = scan_claude_desktop_roots(&f.root, &support);
        assert!(!index.contains_key("external") && !index.contains_key("nested") && index["good"].profile_owner.is_none());
        let data = f.root.join("elsewhere"); fs::create_dir_all(data.join("nocap")).unwrap();
        symlink(&base, data.join("nocap/claude-profiles")).unwrap();
        assert!(scan_claude_desktop_roots(&f.root.join("empty"), &data).is_empty());
    }

    #[test]
    fn profile_owner_is_trimmed_and_bounded_in_bytes() {
        let f = Fixture::new();
        let marker = f.root.join(".nocap-owner");
        assert!(claude_profile_owner(&f.root).is_none());
        for bad in [vec![], b" \n".to_vec(), b"a@b.com\nspoof".to_vec(), b"a@b.com\x07".to_vec(), "a@b.com\u{202E}evil".as_bytes().to_vec(), vec![0xff], vec![b'x'; 257]] {
            fs::write(&marker, bad).unwrap(); assert!(claude_profile_owner(&f.root).is_none());
        }
        let exact = "é".repeat(128); fs::write(&marker, &exact).unwrap();
        assert_eq!(claude_profile_owner(&f.root).as_deref(), Some(exact.as_str()));
        fs::remove_file(&marker).unwrap(); fs::create_dir(&marker).unwrap();
        assert!(claude_profile_owner(&f.root).is_none());
    }

    #[test]
    fn summaries_and_details_present_current_desktop_owner() {
        let f = Fixture::new();
        let profile = f.root.join("nocap/claude-profiles/p");
        write_desktop(&profile, "local_thread", "thread", "Desktop title", false, 1);
        fs::write(profile.join(".nocap-owner"), "owner@example.test").unwrap();
        let file = f.file(f.write(".claude/projects/demo/thread.jsonl", &[json!({"type":"user","message":{"content":"Review changes"}})], 0));
        let mut indexes = SessionIndexes { claude_desktop: Arc::new(scan_claude_desktop_roots(&f.root, &f.root)), ..Default::default() };
        let tr = TrackerSnapshot::default();
        for s in [file.summary(ProviderKind::Claude, "thread", &indexes, &tr, f.now).unwrap(), file.detail(ProviderKind::Claude, "thread", &indexes).unwrap().summary] {
            assert_eq!((s.title.as_str(), s.profile_label.as_deref()), ("Desktop title", Some("owner@example.test")));
            assert_eq!(serde_json::to_value(s).unwrap()["profile_label"], "owner@example.test");
        }
        indexes.claude_desktop = Arc::default();
        assert!(serde_json::to_value(file.summary(ProviderKind::Claude, "thread", &indexes, &tr, f.now).unwrap()).unwrap().get("profile_label").is_none());
    }

    #[test]
    fn notification_and_native_targets_resolve_cached_fresh_archived_and_live_ids() {
        let f = Fixture::new();
        let (profile, default) = (f.root.join("nocap/claude-profiles/p"), f.root.join("Library/Application Support/Claude"));
        write_desktop(&default, "local_default", "default", "Default", false, 1);
        let cached = Arc::new(scan_claude_desktop_roots(&f.root, &f.root));
        write_desktop(&profile, "local_thread", "thread", "Isolated", false, 1);
        write_desktop(&profile, "local_old", "old", "Archived", true, 1);
        let fresh = Arc::new(scan_claude_desktop_roots(&f.root, &f.root));
        let load = |force| if force { Arc::clone(&fresh) } else { Arc::clone(&cached) };
        let resolve = |id: &str| resolve_claude_desktop_target_with(id, load, |id| (id == "live-cli").then(|| "local_thread".into()));
        let notify = |s, r| notification_claude_profile_with(ProviderKind::Claude, s, r, resolve);
        for id in ["thread", "local_thread", "live-cli", "old"] { assert_eq!(notify("default", Some(id)).as_deref(), profile.to_str()); }
        assert_eq!(notify("thread", Some("unknown")).as_deref(), profile.to_str());
        assert!(notify("thread", Some("default")).is_none() && notify("missing", None).is_none());
        assert!(resolve_notification_claude_profile(ProviderKind::Codex, "thread", None).is_none() && resolve_notification_claude_profile(ProviderKind::Claude, "../invalid", None).is_none());
        assert_eq!((resolve("live-cli").local_id.as_deref(), resolve("local_unindexed").local_id.as_deref()), (Some("local_thread"), Some("local_unindexed")));
        let old = resolve("old");
        assert!(old.local_id.is_none() && old.meta.unwrap().profile_dir == Some(profile.clone()));
        assert_eq!(claude_deep_url("old", Some("/two words"), None), "claude://resume?session=old&cwd=%2Ftwo+words");
        let ul = resolve_claude_desktop_target_with("old", load, |_| Some("local_brand_new".into()));
        assert_eq!((ul.local_id.as_deref(), ul.meta.is_none()), (Some("local_brand_new"), true));
        let lo = resolve_claude_desktop_target_with("default", load, |_| Some("local_thread".into()));
        assert_eq!((lo.local_id.as_deref(), lo.meta.unwrap().profile_dir), (Some("local_thread"), Some(profile.clone())));
        fs::write(profile.join("claude-code-sessions/org/space/local_only.json"), r#"{"sessionId":"local_only","title":"Local Only","isArchived":false,"lastActivityAt":5}"#).unwrap();
        let rs = scan_claude_desktop_roots(&f.root, &f.root);
        assert_eq!((rs["local_only"].title.as_deref(), rs["local_only"].profile_dir.as_ref()), (Some("Local Only"), Some(&profile)));
    }

    #[test]
    fn unchanged_unified_scans_reuse_summaries_and_skip_every_transcript_open() {
        let f = Fixture::new();
        let pad = json!({"type":"attachment","data":"x".repeat(256 * 1024)});
        for i in 0..40 {
            f.write(&format!(".codex/sessions/day/{i}.jsonl"), &[json!({"type":"session_meta","payload":{"id":format!("thread-{i}"),"thread_source":if i % 3 == 0 { "subagent" } else { "user" }}}), pad.clone(), json!({"type":"event_msg","payload":{"type":"user_message","message":"Review changes"}})], i);
            f.write(&format!(".claude/projects/demo/{i}.jsonl"), &[pad.clone(), json!({"type":"user","message":{"content":"Review changes"}})], i);
            f.write(&format!(".gemini/antigravity/brain/{i}/.system_generated/logs/transcript.jsonl"), &[pad.clone(), json!({"type":"USER_INPUT","content":"Review changes"}), json!({"type":"GENERIC","tool_result":{"conversationId":"00000000-0000-4000-8000-000000000005"}})], i);
        }
        let idx = SessionIndexes::default();
        let scan = || list_sessions_in(&f.root, 40, true, &idx, f.now);
        let t0 = Instant::now();
        let first = scan();
        let cold = t0.elapsed();
        assert_eq!(first.len(), 40);
        for p in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] { assert!(first.iter().any(|s| s.provider == p)); }
        let expected = serde_json::to_value(first).unwrap();
        let opens = TRANSCRIPT_OPENS.get(); assert!(opens > 0);
        let mut times: Vec<_> = (0..9).map(|_| { let s = Instant::now(); let w = scan(); let d = s.elapsed(); assert_eq!(serde_json::to_value(w).unwrap(), expected); d }).collect();
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
        times.sort();
        let median = times[times.len() / 2];
        eprintln!("120 synthetic transcripts, limit 40: cold {cold:?}, warm median {median:?}, {:.1}x", cold.as_secs_f64() / median.as_secs_f64());
        assert!(median < cold);
    }

    #[test]
    fn detail_cache_reuses_parsed_messages_with_zero_reopens() {
        let f = Fixture::new();
        let file = f.file(f.write(".claude/projects/demo/cached-detail.jsonl", &[json!({"type":"user","message":{"content":"Hello"}}), json!({"type":"assistant","message":{"content":"World","stop_reason":"end_turn"}})], 30));
        let idx = SessionIndexes::default();
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!((file.detail(ProviderKind::Claude, "cached-detail", &idx).unwrap().messages.len(), TRANSCRIPT_OPENS.get() - before), (2, 1));
        assert_eq!((file.detail(ProviderKind::Claude, "cached-detail", &idx).unwrap().messages.len(), TRANSCRIPT_OPENS.get() - before), (2, 1));
    }

    #[test]
    fn sweep_frees_only_idle_entries_of_deleted_transcripts() {
        let (f, now) = (Fixture::new(), Instant::now());
        let (kept, gone) = (f.write("kept.jsonl", &[], 0), f.write("gone.jsonl", &[], 0));
        let later = now + Duration::from_secs(1);
        let cache = Mutex::new(SessionEntryMap::from([&kept, &gone].map(|p| (p.clone(), (later, cache_entry(&f.file(p.clone())))))));
        fs::remove_file(&gone).unwrap();
        for (cutoff, left) in [(now, 2), (later, 1)] { drop_missing_entries(&cache, cutoff); assert_eq!(cache.lock().unwrap().len(), left); }
        assert!(cache.lock().unwrap().contains_key(&kept));
    }

    #[test]
    fn refreshing_a_file_at_the_cap_keeps_the_other_entries() {
        static CACHE: FileCache<u8> = OnceLock::new();
        let f = Fixture::new();
        let ver = |len: u64| FileVersion { modified: f.now.into(), len, identity: (0, 0) };
        let get = |name: &str, len: u64, v: u8| cached_file(&CACHE, Path::new(name), ver(len), 2, || Some(v));
        assert_eq!((get("a", 1, 1), get("b", 1, 2), get("a", 2, 3), get("b", 1, 9)), (Some(1), Some(2), Some(3), Some(2)));
    }

    #[test]
    fn only_the_single_session_snapshot_carries_its_error() {
        let (p, id) = (ProviderKind::Claude, uuid::Uuid::new_v4().to_string());
        let key = tracker_key(p, &id);
        with_tracker(|t| { let run = t.begin(&key); t.settle(&key, run, Some("boom".into())); });
        assert_eq!(TrackerSnapshot::capture_one(p, &id).for_session(p, &id), (false, Some("boom".into())));
        assert_eq!(TrackerSnapshot::capture().for_session(p, &id), (false, None));
        let run = with_tracker(|t| t.begin(&key));
        for s in [TrackerSnapshot::capture(), TrackerSnapshot::capture_one(p, &id)] { assert_eq!(s.for_session(p, &id), (true, None)); }
        with_tracker(|t| t.settle(&key, run, None));
    }

    #[test]
    fn same_mtime_append_immediately_refreshes_summary_and_turn() {
        use std::io::Write;
        let f = Fixture::new();
        let path = f.write(".claude/projects/demo/chat.jsonl", &[json!({"type":"user","message":{"content":"Review changes"}}), json!({"type":"assistant","message":{"content":"Working","stop_reason":"tool_use"}})], 0);
        let scan = || list_sessions_in(&f.root, 40, true, &SessionIndexes::default(), f.now).pop().unwrap();
        let before = scan();
        assert_eq!((before.status.as_str(), before.turn_completed), ("active", false));
        let mut file = File::options().append(true).open(path).unwrap();
        let orig = file.metadata().unwrap().modified().unwrap();
        writeln!(file, "{}", json!({"type":"assistant","timestamp":f.now,"message":{"content":"Finished review","stop_reason":"end_turn"}})).unwrap();
        file.set_modified(orig).unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), orig);
        let after = scan();
        assert_eq!((after.message_count, after.last_assistant_message.as_deref(), after.status.as_str(), after.turn_completed), (before.message_count + 1, Some("Finished review"), "recent", true));
    }

    #[test]
    fn cached_tool_activity_expires_and_status_keeps_aging() {
        let f = Fixture::new();
        f.write(".codex/sessions/day/chat.jsonl", &[json!({"type":"event_msg","payload":{"type":"user_message","message":"Review changes"}}), json!({"type":"response_item","payload":{"type":"function_call"}})], 0);
        let scan = |dt| list_sessions_in(&f.root, 40, true, &SessionIndexes::default(), f.now + chrono::Duration::seconds(dt)).pop().unwrap();
        assert_eq!(scan(0).status, "active");
        let opens = TRANSCRIPT_OPENS.get();
        assert_eq!(scan(LIVE_ACTIVITY_SECS).status, "active");
        let exp = scan(LIVE_ACTIVITY_SECS + 1);
        assert_eq!((exp.status.as_str(), exp.turn_completed, scan(1860).status.as_str(), TRANSCRIPT_OPENS.get()), ("recent", false, "idle", opens));
    }

    #[test]
    fn cached_parent_tracks_external_work_and_runtime_without_reopening() {
        let f = Fixture::new();
        let id = "00000000-0000-4000-8000-000000000005";
        f.write(".gemini/antigravity/brain/parent/.system_generated/logs/transcript.jsonl", &[json!({"type":"USER_INPUT","content":"Run review"}), json!({"type":"GENERIC","tool_result":{"conversationId":id}}), json!({"type":"PLANNER_RESPONSE","content":"Waiting for results"})], 2000);
        let sid = uuid::Uuid::new_v4().to_string();
        f.write(&format!(".claude/projects/demo/{sid}.jsonl"), &[json!({"type":"user","message":{"content":"Run review"}})], 2000);
        let mut idx = SessionIndexes::default();
        let scan = |i: &SessionIndexes| list_sessions_in(&f.root, 40, true, i, f.now);
        assert!(scan(&idx).iter().all(|s| s.status == "idle"));
        let opens = TRANSCRIPT_OPENS.get();
        f.write(&format!(".gemini/antigravity/brain/{id}/.system_generated/logs/transcript.jsonl"), &[], 10);
        let sub = f.write(&format!(".claude/projects/demo/{sid}/subagents/agent-worker.jsonl"), &[], 10);
        let rows = scan(&idx);
        assert_eq!((rows.len(), rows.iter().all(|s| s.status == "active"), TRANSCRIPT_OPENS.get()), (2, true, opens + 1));
        fs::remove_file(sub).unwrap();
        Arc::make_mut(&mut idx.claude_runtime).insert(sid.clone(), "busy".into());
        assert!(scan(&idx).iter().all(|s| s.status == "active"));
        Arc::make_mut(&mut idx.claude_runtime).insert(sid.clone(), "idle".into());
        assert_eq!(scan(&idx).into_iter().find(|s| s.provider == ProviderKind::Claude).unwrap().status, "idle");
        let tk = tracker_key(ProviderKind::Claude, &sid);
        let run = with_tracker(|t| t.begin(&tk));
        let tracked = scan(&idx);
        with_tracker(|t| t.settle(&tk, run, None));
        assert!(tracked.iter().all(|s| s.status == "active") && TRANSCRIPT_OPENS.get() == opens + 1);
    }

    #[test]
    fn claude_classifies_headless_and_interactive_transcripts() {
        let f = Fixture::new();
        for (ep, origin, src, later, exp) in [("sdk-cli","sdk","",false,true),("claude-desktop","human","",false,false),("sdk-cli","","",false,true),("","sdk","",false,true),("","","sdk",false,true),("cli","sdk","",true,false)] {
            let mut rows = vec![json!({"type":"attachment","entrypoint":ep}), json!({"type":"user","cwd":"/projects/demo","turnOrigin":origin,"promptSource":src,"message":{"role":"user","content":"Run tests"}})];
            if later { rows.push(json!({"type":"user","turnOrigin":"human","message":{"content":"Continue"}})); }
            let d = f.file(f.write("claude.jsonl", &rows, 0)).detail(ProviderKind::Claude, "", &SessionIndexes::default()).unwrap();
            assert_eq!(d.summary.is_background_worker, exp);
        }
    }

    #[test]
    fn claude_distinguishes_sidechain_only_and_mixed_transcripts() {
        let f = Fixture::new();
        let mut rows = vec![json!({"type":"user","isMeta":true,"isSidechain":false}), json!({"type":"user","isSidechain":true,"cwd":"/projects/demo","message":{"content":"Review"}})];
        for exp in [true, false] {
            let d = f.file(f.write("sc.jsonl", &rows, 0)).detail(ProviderKind::Claude, "", &SessionIndexes::default()).unwrap();
            assert_eq!(d.summary.is_background_worker, exp);
            rows.push(json!({"type":"assistant","isSidechain":false,"message":{"content":"Done"}}));
        }
    }

    #[cfg(unix)]
    #[test]
    fn replacement_refreshes_watch_stamp_cached_detail_and_shared_revision() {
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4().to_string();
        let rows = |text: &str| [json!({"type":"USER_INPUT","content":"Hello"}), json!({"type":"PLANNER_RESPONSE","content":text})];
        let rel = format!(".gemini/antigravity/brain/{id}/{ANTIGRAVITY_TRANSCRIPT}");
        let original = f.file(f.write(&rel, &rows("one"), 0));
        let idx = SessionIndexes::default();
        let provider = ProviderKind::Antigravity;
        let detail = |file: &TranscriptFile| file.detail(provider, &id, &idx).unwrap();
        let initial = detail(&original);
        let tmp = f.write("replacement", &rows("two"), 0);
        fs::rename(tmp, &original.path).unwrap();
        let replacement = f.file(original.path.clone());
        assert_eq!(original.version.modified, replacement.version.modified);
        assert_eq!(original.version.len, replacement.version.len);
        assert_ne!(original.watch_stamp(false), replacement.watch_stamp(false));
        let updated = detail(&replacement);
        assert_eq!(updated.messages.last().unwrap().text, "two");
        assert!(updated.revision > initial.revision);
        let summary = replacement.summary(provider, &id, &idx, &TrackerSnapshot::default(), Utc::now()).unwrap();
        assert_eq!(summary.revision, updated.revision);
        assert_eq!(updated.summary.revision, updated.revision);
        f.write(&rel.replace("/antigravity/", "/antigravity-cli/"), &rows("cli"), 0);
        let switched = find_antigravity_transcript(&f.root, &id).unwrap();
        assert_ne!(switched.watch_stamp(false), replacement.watch_stamp(false));
    }

    #[test]
    fn older_reads_cannot_advance_or_replace_newer_revisions() {
        let f = Fixture::new();
        let file = f.file(f.write("inversion", &[], 0));
        let id = uuid::Uuid::new_v4().to_string();
        let revision = |age, len| next_session_revision(ProviderKind::Claude, &id, RevFingerprint {
            version: FileVersion { modified: f.time(age).into(), len, ..file.version },
            status: "recent".into(), turn_completed: true, live_activity: None, active_run: false,
        });
        let current = revision(0, 100);
        for (age, len) in [(1, 200), (0, 99), (0, 100)] { assert_eq!(revision(age, len), current); }
        assert!(revision(0, 101) > current);
    }

    #[test]
    fn antigravity_launches_only_from_local_tool_results() {
        let f = Fixture::new();
        let launch = format!("{TASK_START}conv/task-4854");
        let reply = json!({"type":"PLANNER_RESPONSE","content":"Done"});
        for source in [
            json!(format!("const ROW: &str = \"{launch}\";")),
            json!(format!("Tool result:\n```text\n{launch}\n```")),
            json!(json!({"content":launch}).to_string()),
            json!(format!("{TASK_START}other/task-4854")),
            json!({"file_contents":launch}),
        ] {
            let output = json!({"type":"GENERIC","tool_result":source});
            for rows in [[output.clone(), reply.clone()], [reply.clone(), output]] {
                let state = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &rows, 0));
                assert!(state.turn_completed && !state.is_live, "{source}");
            }
        }
        let real = json!({"type":"GENERIC","tool_result":format!("Tool result:\n  {launch}")});
        let prose = json!({"type":"PLANNER_RESPONSE","content":"Task id \"conv/task-4854\" finished"});
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &[real, prose], 0)));
    }

    #[test]
    fn antigravity_terminal_notices_close_only_the_named_task() {
        let f = Fixture::new();
        let launch = |n| json!({"type":"GENERIC","content":format!("{TASK_START}conv/task-{n}")});
        let mut notices = ["finished", "was canceled", "was cancelled", "failed", "timed out"].map(|status| {
            format!("Task id \"conv/task-70\" {status} with result:")
        }).to_vec();
        notices.extend(AG_TERMINAL_NOTICES.iter().map(|status| format!("{status}: conv/task-70.")));
        for notice in notices {
            for kind in ["SYSTEM_MESSAGE", "GENERIC", "USER_INPUT"] {
                let result = json!({"type":kind,"content":notice});
                let reply = json!({"type":"PLANNER_RESPONSE","content":"Done"});
                let state = |rows: &[Value]| f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, rows, 0));
                assert!(state(&[launch(70), result.clone(), reply.clone()]).turn_completed, "{notice}");
                assert!(state(&[launch(7), launch(70), result, reply]).is_live, "{notice}");
            }
        }
    }

    #[test]
    fn antigravity_new_turn_checks_prior_task_log_before_reporting_work() {
        let f = Fixture::new();
        let parent = f.write(PARENT, &[
            json!({"type":"GENERIC","created_at":f.time(600),"content":format!("{TASK_START}conv/task-7")}),
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"One more question"}),
            json!({"type":"PLANNER_RESPONSE","content":"Answered"}),
        ], 0);
        let log = "brain/conv/.system_generated/tasks/task-7.log";
        f.write(log, &[], LIVE_ACTIVITY_SECS + 1);
        assert!(f.turn_state(ProviderKind::Antigravity, &parent).turn_completed);
        f.write(log, &[], LIVE_ACTIVITY_SECS);
        assert!(f.is_live(ProviderKind::Antigravity, &parent));
    }

    #[test]
    fn antigravity_children_require_a_direct_result_and_unfinished_transcript() {
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4().to_string();
        let child = format!("brain/{id}/{ANTIGRAVITY_TRANSCRIPT}");
        let result = json!({"conversationId":id});
        let reply = json!({"type":"PLANNER_RESPONSE","content":"Done"});
        let state = |reference: Value| f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &[reference, reply.clone()], 0));
        f.write(&child, &[], 0);
        for reference in [
            json!({"type":"PLANNER_RESPONSE","content":result.to_string()}),
            json!({"type":"USER_INPUT","content":result.to_string()}),
            json!({"type":"GENERIC","tool_result":{"file":result}}),
            json!({"type":"GENERIC","content":format!("Tool result:\nfn fixture() {{\n{result}\n}}")}),
        ] { assert!(state(reference).turn_completed); }
        let reference = json!({"type":"GENERIC","content":result.to_string()});
        f.write(&child, &[json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command"}]})], 0);
        assert!(state(reference.clone()).is_live);
        f.write(&child, &[reply.clone(), json!({"type":"GENERIC","status":"DONE"})], 0);
        assert!(state(reference).turn_completed);
    }

    #[test]
    fn antigravity_planner_status_and_trailing_acknowledgements() {
        let f = Fixture::new();
        let reply = json!({"type":"PLANNER_RESPONSE","content":"Done","tool_calls":[{"name":"update_steps"},{"name":"update_focus"}]});
        let state = |rows: &[Value]| f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, rows, 0));
        assert!(state(&[reply.clone(), json!({"type":"GENERIC","status":"DONE"}),
            json!({"type":"GENERIC","content":"Task id \"conv/task-7\" was canceled with result:"})]).turn_completed);
        for status in ["RUNNING", "PENDING"] {
            let mut running = reply.clone();
            running["status"] = json!(status);
            assert!(state(&[running]).is_live);
            let progress = json!({"type":"GENERIC","status":status});
            assert!(state(&[reply.clone(), progress.clone()]).is_live);
            assert!(state(&[reply.clone(), progress, json!({"type":"GENERIC","status":"DONE"})]).turn_completed);
        }
        let notify = json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"update_steps"},
            {"name":"notify_user","args":{"Message":"Ready for review","BlockedOnUser":true}}]});
        for status in ["DENIED", "ERROR", "FAILED"] {
            let denied = state(&[notify.clone(), json!({"type":"GENERIC","status":"DONE"}), json!({"type":"GENERIC","status":status})]);
            assert!(!denied.turn_completed);
        }
    }

    #[test]
    fn claude_only_terminal_notifications_retire_tasks_and_their_output_files() {
        let f = Fixture::new();
        let path = f.write("task-output", &[], 0);
        let launch = json!({"type":"user","toolUseResult":{"backgroundTaskId":"job","backgroundOutputPath":path}});
        let end = json!({"type":"assistant","message":{"content":"Done","stop_reason":"end_turn"}});
        let state = |rows: &[Value]| f.turn_state(ProviderKind::Claude, &f.write("claude.jsonl", rows, 0));
        let notice = |status: &str| format!("<task-notification><task-id>job</task-id>{status}</task-notification>");
        for status in ["", "<status>running</status>", "<status>unknown</status>"] {
            let msg = json!({"type":"user","message":{"content":notice(status)}});
            assert!(state(&[launch.clone(), end.clone(), msg]).is_live);
        }
        let spoof = json!({"type":"assistant","message":{"content":notice("<status>completed</status>"),"stop_reason":"end_turn"}});
        assert!(state(&[launch.clone(), spoof]).is_live);
        for status in ["completed", "failed", "error", "canceled", "cancelled", "killed", "stopped", "timed_out"] {
            let text = notice(&format!("<status>{status}</status>"));
            for content in [json!(text), json!([{"type":"text","text":text}])] {
                let notification = json!({"type":"user","message":{"content":content}});
                let settled = state(&[launch.clone(), end.clone(), notification,
                    json!({"type":"progress","isSidechain":true}), json!({"type":"user","isMeta":true})]);
                assert!(settled.turn_completed && !settled.is_live, "{status}");
            }
            assert!(state(&[end.clone(), json!({"type":"user","message":{"content":format!("{text}\nContinue")}})]).is_live);
        }
        let subagent_path = f.write("claude/subagents/agent-job.jsonl", &[], 0);
        let agent = json!({"type":"user","toolUseResult":{"agentId":"job","isAsync":true,"outputFile":subagent_path}});
        let closed = json!({"type":"user","message":{"content":notice("<status>completed</status>")}});
        assert!(state(&[agent, end.clone(), closed]).turn_completed);
        fs::remove_file(subagent_path).unwrap();
        let unkeyed = json!({"type":"user","toolUseResult":{"backgroundOutputPath":path}});
        assert!(state(&[unkeyed, end]).is_live);
    }

    #[test]
    fn codex_bookkeeping_preserves_completion_and_repeated_prompts_keep_their_turns() {
        let f = Fixture::new();
        let prompt = json!({"type":"event_msg","payload":{"type":"user_message","message":"again"}});
        let echoed = json!({"type":"response_item","payload":{"type":"message","role":"user","content":"again"}});
        let answer = json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"OK"}});
        let mut rows = vec![prompt.clone(), echoed.clone(), answer.clone(), prompt, echoed, answer];
        for terminal in [json!({"type":"event_msg","payload":{"type":"task_complete"}}),
            json!({"type":"response_item","payload":{"type":"message","phase":"final_answer"}})] {
            rows.push(terminal);
            rows.extend([json!({"type":"compacted"}), json!({"type":"event_msg","payload":{"type":"bookkeeping"}}),
                json!({"type":"unknown","payload":{"type":"function_call"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"developer"}})]);
            let file = f.file(f.write("again.jsonl", &rows, 0));
            let det = file.detail(ProviderKind::Codex, "again", &SessionIndexes::default()).unwrap();
            assert!(det.summary.turn_completed && det.summary.status != "active");
            assert_message_texts(&det, &["again", "OK", "again", "OK"]);
            assert_eq!(det.summary.message_count, 4);
            let export = file.full_detail(ProviderKind::Codex, "again", &SessionIndexes::default()).unwrap();
            assert_message_texts(&export, &["again", "OK", "again", "OK"]);
            let timeline: Vec<_> = det.items.iter().map(|i| (i.turn_id.as_deref().unwrap(), i.text.as_str())).collect();
            assert_eq!(timeline, [("turn-1", "again"), ("turn-1", "OK"), ("turn-2", "again"), ("turn-2", "OK")]);
        }
    }

    #[test]
    fn codex_pairs_mirrors_once_in_either_order_and_keeps_standalone_messages() {
        let f = Fixture::new();
        let user = json!({"type":"response_item","payload":{"type":"message","role":"user","content":"more"}});
        let prompt = json!({"type":"event_msg","payload":{"type":"user_message","message":"more"}});
        let reply = json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":"OK"}});
        let answer = json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"OK"}});
        let file = f.file(f.write(".codex/sessions/pairs.jsonl", &[
            user.clone(), json!({"type":"turn_context","payload":{"model":"m"}}), prompt.clone(), answer.clone(), reply.clone(),
            prompt.clone(), user.clone(), user.clone(), user, reply, answer,
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"commentary","message":"checking next"}}),
            prompt.clone(), json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":"more"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}"}}), prompt,
        ], 1));
        let idx = SessionIndexes::default();
        let cx = ProviderKind::Codex;
        assert_eq!(f.search("checking next", Some(cx), 1).len(), 1);
        for d in [file.detail(cx, "", &idx), file.full_detail(cx, "", &idx)] {
            assert_message_texts(&d.unwrap(), &["more", "OK", "more", "more", "more", "OK", "checking next", "more", "more", "more"]);
        }
    }

    #[test]
    fn codex_repeated_requests_survive_terminal_errors_and_mcp_calls() {
        let cx = ProviderKind::Codex;
        let idx = SessionIndexes::default();
        for (between, count) in [
            (json!({"type":"event_msg","payload":{"type":"error","message":"limit reached"}}), 2),
            (json!({"type":"response_item","payload":{"type":"mcp_tool_call","name":"lookup"}}), 2),
            (json!({"type":"event_msg","payload":{"type":"error","willRetry":true}}), 1),
        ] {
            let f = Fixture::new();
            let file = f.file(f.write(".codex/sessions/retry.jsonl", &[
                json!({"type":"event_msg","payload":{"type":"user_message","message":"retry"}}),
                between,
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":"retry"}}),
            ], 1));
            assert_eq!(f.search("retry", Some(cx), 1)[0].summary.message_count, count);
            for detail in [file.detail(cx, "", &idx), file.full_detail(cx, "", &idx)] {
                assert_message_texts(&detail.unwrap(), &["retry", "retry"][..count]);
            }
        }
    }

    #[test]
    fn codex_tool_exit_codes_preserve_failures_in_both_output_formats() {
        let mut rich = crate::session_rich::RichItemAcc::new("fixture".into(), "now".into());
        let failure = json!({"metadata":{"exit_code":2}});
        let outputs = [failure.clone(), json!(failure.to_string()), json!("Process exited with code 01"),
            json!("Command exited with code -1"), json!("Process exited with code 00")];
        for (i, output) in outputs.into_iter().enumerate() {
            let id = i.to_string();
            for row in [
                json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":id}}),
                json!({"type":"response_item","payload":{"type":"function_call_output","call_id":id,"output":output}}),
            ] { rich.observe_codex_line(&row.to_string()); }
        }
        let (items, _) = rich.finish();
        assert_eq!(items.iter().map(|i| i.status.as_deref().unwrap()).collect::<Vec<_>>(),
            ["failed", "failed", "failed", "failed", "completed"]);
    }

    #[test]
    fn antigravity_progress_preserves_fifo_and_finalization_preserves_pending_steps() {
        let f = Fixture::new();
        let file = f.file(f.write(PARENT, &[
            json!({"type":"USER_INPUT","content":"Run checks"}),
            json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"update_steps","args":{"steps":[
                {"title":"Build","status":"running"},{"title":"Publish","status":"pending"}]}},
                {"name":"run_command","args":{"CommandLine":"first"}},{"name":"run_command","args":{"CommandLine":"second"}}]}),
            json!({"type":"GENERIC","status":"DONE"}),
            json!({"type":"GENERIC","status":"RUNNING","content":"first progress"}),
            json!({"type":"GENERIC","status":"PENDING","content":"first progress again"}),
            json!({"type":"GENERIC","status":"FAILED","content":"first failed"}),
            json!({"type":"GENERIC","status":"DONE","content":"second done"}),
            json!({"type":"PLANNER_RESPONSE","content":"Checked"}),
        ], 0));
        let det = file.detail(ProviderKind::Antigravity, "conv", &SessionIndexes::default()).unwrap();
        let commands: Vec<_> = det.items.iter().filter(|i| i.command.is_some())
            .map(|i| (i.status.as_deref().unwrap(), i.text.as_str())).collect();
        assert_eq!(commands, [("failed", "first failed"), ("completed", "second done")]);
        let plan = det.items.iter().find(|i| !i.plan_steps.is_empty()).unwrap();
        assert_eq!(plan.plan_steps, det.latest_plan);
        assert_eq!(det.latest_plan.iter().map(|s| s.status.as_str()).collect::<Vec<_>>(), ["completed", "pending"]);
    }

    #[test]
    fn antigravity_text_response_waits_for_each_launched_task() {
        let f = Fixture::new();
        let launch = |id: &str| json!({"type":"GENERIC","created_at":f.time(80),"content":format!("Tool is running as a background task with task id: conv/{id}")});
        let resp = json!({"type":"PLANNER_RESPONSE","created_at":f.time(40),"content":"Waiting for results."});
        let fin = json!({"type":"GENERIC","created_at":f.time(50),"content":"Task id \"conv/task-4854\" finished"});
        let hb = json!({"type":"USER_INPUT","created_at":f.time(46),"content":"<message sender=conv/task-48540>Background command is still running</message>"});
        let done = json!({"type":"USER_INPUT","created_at":f.time(45),"content":"<message sender=conv/task-48540>Command exited with code 0</message>"});
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &[launch("task-4854"), resp.clone()], 40)));
        assert!(!f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &[launch("task-4854"), fin.clone(), resp.clone()], 40)));
        let mut rows = vec![launch("task-4854"), launch("task-48540"), fin, resp];
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
        rows.insert(rows.len() - 1, hb); assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
        rows.insert(rows.len() - 1, done); assert!(!f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &rows, 40)));
    }

    #[test]
    fn antigravity_pending_task_needs_a_recent_parent_write_or_its_own_recent_log() {
        let f = Fixture::new();
        let recent = [json!({"type":"GENERIC","created_at":f.time(1750),"content":"Tool is running as a background task with task id: conv/task-4854"}), json!({"type":"PLANNER_RESPONSE","created_at":f.time(1740),"content":"Building"})];
        assert!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &recent, 1800)));
        let t = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &recent, 1801)); assert!(!t.is_live && !t.turn_completed);
        let stale = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &[json!({"type":"GENERIC","created_at":f.time(86_400),"content":"Tool is running as a background task with task id: conv/task-4854"}), json!({"type":"USER_INPUT","created_at":f.time(60),"content":"Quick check"}), json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"Done"})], 45));
        assert!(!stale.is_live && stale.turn_completed);
        let path = f.write(PARENT, &[json!({"type":"GENERIC","created_at":f.time(2100),"content":"Tool is running as a background task with task id: conv/task-4854"}), json!({"type":"PLANNER_RESPONSE","created_at":f.time(2000),"content":"Building"})], 2000);
        f.write("brain/conv/.system_generated/tasks/task-99.log", &[], 1);
        let log = "brain/conv/.system_generated/tasks/task-4854.log";
        f.write(log, &[], 241); assert!(!f.is_live(ProviderKind::Antigravity, &path));
        f.write(log, &[], 240); assert!(f.is_live(ProviderKind::Antigravity, &path));
        let mut err = recent.to_vec(); err.push(json!({"type":"ERROR_MESSAGE","created_at":f.now,"content":"Cancelled"}));
        let e = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &err, 0)); assert!(!e.is_live && !e.turn_completed);
    }

    #[test]
    fn claude_live_activity_stays_within_the_current_turn() {
        let bash = json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"tool1","name":"Bash","input":{"command":"pwd"}}]}});
        let after = |r: Value| extract_live_activity(ProviderKind::Claude, &format!("{bash}\n{r}"));
        for p in [json!("Next task"), json!([{"type":"text","text":"Next task"}])] { assert_eq!(after(json!({"type":"user","message":{"content":p}})), None); }
        for r in ["end_turn", "stop_sequence", "max_tokens"] { assert_eq!(after(json!({"type":"assistant","message":{"stop_reason":r}})), None); }
        assert_eq!(after(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool1","content":"/project"}]}})).as_deref(), Some("pwd"));
    }

    #[test]
    fn claude_pending_async_subagents_and_bg_bash_stay_live_across_stop_hook() {
        let f = Fixture::new();
        let mut rows = vec![
            json!({"type":"user","timestamp":f.time(120),"message":{"role":"user","content":"Score all 433 applicants"}}),
            json!({"type":"user","timestamp":f.time(110),"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a3767b45bf3acb268"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"Launched"}]}}),
            json!({"type":"user","timestamp":f.time(100),"toolUseResult":{"backgroundTaskId":"b2yqponh0"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu2","content":"Running"}]}}),
            json!({"type":"assistant","timestamp":f.time(60),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Waiting."}]}}),
            json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(60)}),
        ];
        let st = f.turn_state(ProviderKind::Claude, &f.write("proj/sess.jsonl", &rows, 60)); assert!(st.is_live && !st.turn_completed);
        rows.extend([json!({"type":"user","timestamp":f.time(40),"message":{"role":"user","content":"<task-notification>\n<task-id>a3767b45bf3acb268</task-id>\n<status>completed</status>\n</task-notification>"}}), json!({"type":"assistant","timestamp":f.time(38),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"1 left"}]}}), json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(38)})]);
        let st2 = f.turn_state(ProviderKind::Claude, &f.write("proj/sess.jsonl", &rows, 38)); assert!(st2.is_live && !st2.turn_completed);
        rows.extend([json!({"type":"queue-operation","operation":"enqueue","timestamp":f.time(20),"content":"<task-notification>\n<task-id>b2yqponh0</task-id>\n<status>completed</status>\n</task-notification>"}), json!({"type":"assistant","timestamp":f.time(10),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"All done!"}]}}), json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(10)})]);
        let st3 = f.turn_state(ProviderKind::Claude, &f.write("proj/sess.jsonl", &rows, 10)); assert!(!st3.is_live && st3.turn_completed);
    }

    #[test]
    fn claude_pending_task_keeps_parent_live_until_either_is_too_old() {
        let f = Fixture::new();
        let old = PENDING_TASK_MAX_SECS + 1;
        for (launched, written, expected) in [(old - 1, old - 1, (true, false)), (old, old - 1, (false, true)), (old - 1, old, (false, false))] {
            let st = f.turn_state(ProviderKind::Claude, &f.write("proj/bg.jsonl", &[
                json!({"type":"user","timestamp":f.time(launched),"toolUseResult":{"backgroundTaskId":"job"}}),
                json!({"type":"assistant","message":{"stop_reason":"end_turn","content":"Waiting."}}),
            ], written));
            assert_eq!((st.is_live, st.turn_completed), expected, "{launched} {written}");
        }
    }

    #[test]
    fn claude_active_subagent_jsonl_keeps_parent_live_even_when_launch_is_outside_tail() {
        let f = Fixture::new();
        let path = f.write("proj/sess.jsonl", &[json!({"type":"assistant","timestamp":f.time(400),"message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Running"}]}}), json!({"type":"system","subtype":"stop_hook_summary","timestamp":f.time(400)})], 400);
        f.write("proj/sess/subagents/agent-abc123.jsonl", &[], 30);
        let st = f.turn_state(ProviderKind::Claude, &path); assert!(st.is_live && !st.turn_completed);
        f.write("proj/sess/subagents/agent-abc123.jsonl", &[], 241);
        let st2 = f.turn_state(ProviderKind::Claude, &path); assert!(!st2.is_live && st2.turn_completed);
    }

    #[test]
    fn antigravity_recurring_cron_turn_never_marks_turn_completed() {
        let f = Fixture::new();
        let st = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &[
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(7200),"content":"<SYSTEM_MESSAGE> [Message] sender=conv/task-2174 content=Check"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(7180),"content":"*(07:10 KST)* OK"}),
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(60),"content":"<SYSTEM_MESSAGE> [Message] sender=conv/task-2174 content=Check"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"*(09:10 KST)* OK"}),
        ], 45));
        assert!(!st.is_live && !st.turn_completed);
        let real = f.turn_state(ProviderKind::Antigravity, &f.write(PARENT, &[
            json!({"type":"USER_INPUT","created_at":f.time(300),"content":"Run the scan"}),
            json!({"type":"GENERIC","created_at":f.time(280),"content":"Tool is running as a background task with task id: conv/task-2114"}),
            json!({"type":"SYSTEM_MESSAGE","created_at":f.time(60),"content":"Task id \"conv/task-2114\" finished with result: Command exited with code 0."}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(45),"content":"Scan complete!"}),
        ], 45));
        assert!(!real.is_live && real.turn_completed);
    }

    #[test]
    fn timed_out_tool_call_never_marks_turn_completed() {
        let f = Fixture::new();
        for (p, name, row, age) in [
            (ProviderKind::Codex, "c1.jsonl", json!({"type":"response_item","timestamp":f.time(260),"payload":{"type":"function_call","name":"exec_command"}}), 260),
            (ProviderKind::Codex, "c2.jsonl", json!({"type":"event_msg","timestamp":f.time(20),"payload":{"type":"turn_aborted"}}), 20),
            (ProviderKind::Claude, "cl.jsonl", json!({"type":"assistant","timestamp":f.time(260),"message":{"stop_reason":"tool_use","content":[{"type":"tool_use","name":"Bash"}]}}), 260),
            (ProviderKind::Antigravity, PARENT, json!({"type":"PLANNER_RESPONSE","created_at":f.time(260),"tool_calls":[{"name":"run_command"}]}), 260),
        ] { let st = f.turn_state(p, &f.write(name, &[row], age)); assert!(!st.is_live && !st.turn_completed); }
    }

    #[test]
    fn antigravity_waits_only_for_a_recent_child_reference_and_sibling_write() {
        let f = Fixture::new();
        let id = "00000000-0000-4000-8000-000000000005";
        let child = format!("brain/{id}/.system_generated/logs/transcript.jsonl");
        for (ra, ca, exp) in [(7200, 240, true), (7201, 240, false), (7200, 241, false)] {
            f.write(&child, &[], ca);
            for res in [json!({"conversationId":id}), json!(format!("Tool result: {{\"conversationId\": \"{id}\"}}"))] {
                assert_eq!(f.is_live(ProviderKind::Antigravity, &f.write(PARENT, &[json!({"type":"GENERIC","created_at":f.time(ra),"tool_result":res}), json!({"type":"PLANNER_RESPONSE","created_at":f.time(320),"content":"Waiting"})], 320)), exp);
            }
        }
    }

    #[test]
    fn claude_and_antigravity_tool_activity_expires_at_four_minutes() {
        let f = Fixture::new();
        for (p, ev) in [(ProviderKind::Claude, json!({"type":"assistant","message":{"stop_reason":"tool_use"}})), (ProviderKind::Antigravity, json!({"type":"GENERIC","status":"DONE"})), (ProviderKind::Antigravity, json!({"type":"PLANNER_RESPONSE","content":"Building","tool_calls":[{"name":"build"}]}))] {
            for (ea, wa, exp) in [(240, 240, true), (241, 240, false), (240, 241, false)] {
                let mut r = ev.clone(); r["timestamp"] = json!(f.time(ea));
                assert_eq!(f.is_live(p, &f.write("t.jsonl", &[r], wa)), exp);
            }
        }
    }

    #[test]
    fn codex_tool_call_remains_live_until_terminal_event_or_timeout() {
        let f = Fixture::new();
        let tool = |a| json!({"type":"response_item","timestamp":f.time(a),"payload":{"type":"function_call","name":"build"}});
        for (a, exp) in [(150, true), (240, true), (241, false)] { assert_eq!(f.is_live(ProviderKind::Codex, &f.write("cx.jsonl", &[tool(a)], a)), exp); }
        for term in [json!({"type":"event_msg","payload":{"type":"task_complete"}}), json!({"type":"event_msg","payload":{"type":"turn_aborted"}}), json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer"}}), json!({"type":"response_item","payload":{"type":"message","phase":"final_answer"}})] {
            assert!(!f.is_live(ProviderKind::Codex, &f.write("cx.jsonl", &[tool(150), term], 0)));
        }
    }

    #[test]
    fn detects_codex_active_writer_conflict() {
        assert!(is_codex_writer_conflict("thread-store conflict: thread 019fc000 already has an active writer") && !is_codex_writer_conflict("Error: network timeout"));
    }

    #[test]
    fn a_run_settles_only_its_own_generation() {
        let mut t = RunTracker::default();
        let old = t.begin("claude:s");
        t.set_pid("claude:s", old, Some(10));
        assert_eq!(t.stop("claude:s"), Some(ActiveRun { generation: old, pid: Some(10) }));
        assert!(t.stop("claude:s").is_none() && t.stopped.contains(&old));

        let (new, other) = (t.begin("claude:s"), t.begin("claude:other"));
        t.set_pid("claude:s", new, Some(20));
        t.set_pid("claude:s", old, None);
        t.settle("claude:s", old, Some("terminated".into()));
        assert_eq!(t.running["claude:s"], ActiveRun { generation: new, pid: Some(20) });
        assert!(t.last_error.is_empty() && t.stopped.is_empty());

        t.settle("claude:s", new, Some("boom".into()));
        assert!(t.own("claude:s", new).is_none() && t.own("claude:other", other).is_some() && t.last_error["claude:s"] == "boom");
        t.begin("claude:s");
        assert!(t.last_error.is_empty());
    }

    #[cfg(unix)]
    mod cli_runs {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// Long enough for a loaded machine. Nothing here waits this long unless it is broken.
        const PATIENT: Duration = Duration::from_secs(30);
        /// Reports `PROMPT.up`, then ignores being stopped until the test writes `PROMPT.go` or ends.
        const HOLD: &str = r#"trap '' TERM; : > "$prompt.up"; while [ -e "$0" ] && [ ! -e "$prompt.go" ]; do sleep 0.02; done"#;
        const FAIL: &str = r#"echo "Error: $prompt failed" >&2; exit 1"#;
        /// Starts a process that outlives the CLI and keeps its stderr open until the test ends.
        const LEFTOVER: &str = r#"(while [ -e "$0" ]; do sleep 0.05; done) &"#;

        /// A session whose provider CLI is a shell script, which gets the prompt as `$prompt` and runs next to its signal files.
        struct CliSession { f: Fixture, provider: ProviderKind, id: String }

        impl CliSession {
            fn new(provider: ProviderKind, script: &str) -> Self {
                let f = Fixture::new();
                let bin = f.root.join("cli");
                fs::write(&bin, format!("#!/bin/sh\nfor prompt; do :; done\ncd \"${{0%/*}}\" || exit\n{script}\n")).unwrap();
                fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
                Self { f, provider, id: uuid::Uuid::new_v4().to_string() }
            }
            fn key(&self) -> String { tracker_key(self.provider, &self.id) }
            fn ctx(&self, prompt: &str) -> CliRunCtx {
                CliRunCtx {
                    provider: self.provider, bin_name: "cli", bin: self.f.root.join("cli"), path_env: enriched_path(&[]),
                    cwd: None, resume_id: self.id.clone(), prompt: prompt.into(), key: self.key(),
                }
            }
            fn run(&self) -> Option<ActiveRun> { with_tracker(|t| t.running.get(&self.key()).copied()) }
            fn error(&self) -> Option<String> { with_tracker(|t| t.last_error.get(&self.key()).cloned()) }
            fn release(&self, prompt: &str) { fs::write(self.f.root.join(format!("{prompt}.go")), "").unwrap(); }
            async fn stop(&self) -> bool { stop_session_run(StopSessionRunReq { provider: self.provider, session_id: self.id.clone() }).await.stopped }
            async fn until(&self, what: &str, ready: impl Fn() -> bool) {
                let deadline = Instant::now() + PATIENT;
                while !ready() {
                    assert!(Instant::now() < deadline, "{what} never happened");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            async fn up(&self, prompt: &str) { let up = self.f.root.join(format!("{prompt}.up")); self.until("start of the CLI", || up.exists()).await; }
            async fn settled(&self) { self.until("end of the run", || self.run().is_none()).await; }
        }

        #[tokio::test]
        async fn a_stopped_run_never_touches_the_one_sent_right_after_it() {
            let s = CliSession::new(ProviderKind::Claude, &format!("{HOLD}; {FAIL}"));
            let stopped = tokio::spawn(run_cli_prompt(s.ctx("old"), PATIENT));
            s.up("old").await;
            let old = s.run().unwrap();
            assert!(s.stop().await && s.run().is_none());

            // The next prompt goes out while the stopped CLI is still shutting down.
            assert_eq!(run_cli_prompt(s.ctx("new"), Duration::ZERO).await.unwrap().mode, "native_cli");
            let new = s.run().unwrap();
            assert!(new.generation > old.generation && new.pid.is_some() && new.pid != old.pid);
            s.release("old");
            assert_eq!(stopped.await.unwrap().unwrap().mode, "native_cli");
            assert_eq!((s.run(), s.error()), (Some(new), None));

            s.release("new");
            s.settled().await;
            assert_eq!(s.error().as_deref(), Some("Error: new failed"));
        }

        #[tokio::test]
        async fn a_run_is_still_settled_after_its_caller_disconnects() {
            let s = CliSession::new(ProviderKind::Claude, &format!("{HOLD}; {FAIL}"));
            // The server drops a request's future when the client goes away, as the losing branch is dropped here.
            tokio::select! {
                reply = run_cli_prompt(s.ctx("hi"), PATIENT) => panic!("replied while the CLI was running: {reply:?}"),
                () = s.up("hi") => {}
            }
            assert!(s.run().is_some_and(|run| run.pid.is_some()));
            s.release("hi");
            s.settled().await;
            assert_eq!(s.error().as_deref(), Some("Error: hi failed"));
        }

        #[tokio::test]
        async fn a_run_stopped_while_its_cli_is_starting_does_not_outlive_the_stop() {
            let s = CliSession::new(ProviderKind::Claude, HOLD);
            let key = s.key();
            // Stops the run the moment it is listed, normally before the CLI has a pid. Nothing ever releases that CLI.
            let stopper = std::thread::spawn(move || {
                let run = loop {
                    if let Some(run) = with_tracker(|t| t.stop(&key)) { break run; }
                    std::thread::yield_now();
                };
                if let Some(pid) = run.pid { let _ = std::process::Command::new("/bin/kill").args(["-KILL", &pid.to_string()]).status(); }
            });
            let sent = Instant::now();
            assert_eq!(run_cli_prompt(s.ctx("hi"), PATIENT).await.unwrap().mode, "native_cli");
            assert!(sent.elapsed() < PATIENT, "the CLI was still running");
            assert_eq!((s.run(), s.error()), (None, None));
            stopper.join().unwrap();
        }

        #[tokio::test]
        async fn stopping_a_run_whose_cli_already_exited_signals_no_one() {
            let s = CliSession::new(ProviderKind::Claude, &format!("{LEFTOVER} {FAIL}"));
            let reply = tokio::spawn(run_cli_prompt(s.ctx("hi"), PATIENT));
            s.until("exit of the CLI", || s.run().is_some_and(|run| run.pid.is_none())).await;
            assert!(!s.stop().await && s.run().is_none());
            assert_eq!(reply.await.unwrap().unwrap().mode, "native_cli");
            assert_eq!((s.run(), s.error()), (None, None));
        }

        #[tokio::test]
        async fn a_reply_reports_how_a_quick_run_ended() {
            let s = CliSession::new(ProviderKind::Claude, &format!("case $prompt in ok) exit 0;; leftover) {LEFTOVER} esac; {FAIL}"));
            let failed = |prompt: &str| Some(format!("Error: {prompt} failed"));
            for (prompt, error) in [("bad", failed("bad")), ("ok", None), ("leftover", failed("leftover"))] {
                assert_eq!(run_cli_prompt(s.ctx(prompt), PATIENT).await.err(), error);
                assert_eq!((s.run(), s.error()), (None, error));
            }
            let missing = CliRunCtx { bin: s.f.root.join("missing"), ..s.ctx("hi") };
            let error = run_cli_prompt(missing, PATIENT).await.unwrap_err();
            assert!(error.starts_with("spawn failed: "));
            assert_eq!((s.run(), s.error()), (None, Some(error)));
        }

        #[tokio::test]
        async fn codex_prompts_queue_behind_an_active_writer() {
            let s = CliSession::new(ProviderKind::Codex, &format!(
                "if [ \"$1\" = queue ]; then echo \"$prompt\" >> queued; exit 0; fi; {HOLD}; echo 'thread already has an active writer' >&2; exit 1"
            ));
            let first = tokio::spawn(run_cli_prompt(s.ctx("first"), PATIENT));
            s.up("first").await;
            let run = s.run();
            assert!(run.is_some());
            // A second prompt joins the active run. The first one falls back to the queue once its CLI meets another writer.
            assert_eq!(run_cli_prompt(s.ctx("second"), PATIENT).await.unwrap().mode, "native_cli_queued");
            assert_eq!(s.run(), run);
            s.release("first");
            assert_eq!(first.await.unwrap().unwrap().mode, "native_cli_queued");
            assert_eq!((s.run(), s.error()), (None, None));
            assert_eq!(fs::read_to_string(s.f.root.join("queued")).unwrap(), "--message=second\n--message=first\n");
        }
    }

    #[test]
    fn antigravity_long_tool_loop_stays_live_even_when_last_chat_bubble_is_old() {
        let f = Fixture::new();
        assert!(f.is_live(ProviderKind::Antigravity, &f.write("l.jsonl", &[json!({"type":"USER_INPUT","created_at":f.time(1200),"content":"run"}), json!({"type":"GENERIC","status":"DONE","created_at":f.now})], 0)));
    }

    #[test]
    fn claude_old_session_touched_by_metadata_is_not_live() {
        let f = Fixture::new();
        assert!(!f.is_live(ProviderKind::Claude, &f.write("m.jsonl", &[json!({"type":"assistant","timestamp":f.time(5*86400),"message":{"stop_reason":"end_turn"}}), json!({"type":"cost-state","timestamp":f.now})], 0)));
    }

    #[test]
    fn claude_thinking_only_end_turn_and_giant_attachment_stay_live() {
        let f = Fixture::new();
        assert!(f.is_live(ProviderKind::Claude, &f.write("t.jsonl", &[json!({"type":"assistant","timestamp":f.now,"message":{"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"working"}]}}), json!({"type":"attachment","blob":"x".repeat(200_000)})], 0)));
    }

    #[test]
    fn claude_runtime_status_is_strictly_busy_only() {
        assert!(is_claude_runtime_status_live("busy") && is_claude_runtime_status_live("running") && !is_claude_runtime_status_live("idle") && !is_claude_runtime_status_live("ready") && !is_claude_runtime_status_live(""));
    }

    #[test]
    fn antigravity_undone_stale_user_input_is_not_live() {
        let f = Fixture::new();
        assert!(!f.is_live(ProviderKind::Antigravity, &f.write("u.jsonl", &[json!({"type":"USER_INPUT","status":"DONE","created_at":f.time(35),"content":"undone"})], 0)));
    }

    #[test]
    fn notification_launch_info_extracts_codex_uuid_and_bundle_ids() {
        assert_eq!(resolve_notification_launch_info(ProviderKind::Codex, "rollout-2026-12-03T14-05-22-01a23000-0000-7000-8000-000000000002", None, Some("/tmp/wt")), ("com.openai.codex".into(), Some("codex://threads/01a23000-0000-7000-8000-000000000002".into())));
        assert_eq!(resolve_notification_launch_info(ProviderKind::Antigravity, "00000000-0000-4000-8000-000000000004", Some("00000000-0000-4000-8000-000000000004"), None), ("com.google.antigravity".into(), None));
        assert_eq!(resolve_notification_launch_info(ProviderKind::Claude, "local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8", Some("local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8"), None), ("com.anthropic.claudefordesktop".into(), Some("claude://code/continue?session=local_b38a32db-0fa4-48a9-af86-3a77e2a4e7a8&source=desktop_action".into())));
    }

    #[test]
    fn percent_decode_path_handles_utf8_spaces_and_malformed_escapes() {
        for (r, e) in [("/plain/path","/plain/path"),("/My%20Repo/a%2Fb","/My Repo/a/b"),("%ed%86%a0%ED%81%B0","토큰"),("/c++/a+b","/c++/a+b"),("100%","100%"),("%2","%2"),("%zz%4","%zz%4"),("%%41","%A"),("%FF%FE","\u{FFFD}\u{FFFD}"),("","")] { assert_eq!(percent_decode_path(r), e); }
        assert_eq!(percent_decode_path(&format!("/Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}")), format!("/Users/example/Documents/sample/{KOREAN_DIR}"));
        for p in ["/Users/me/My Repo", "/a/100%/x?y#z", "/샘플 폴더/~-._"] { let enc = percent_encode_path(p); assert!(enc.is_ascii() && !enc.contains([' ', '?', '#']) && percent_decode_path(&enc) == p); }
    }

    #[test]
    fn antigravity_workspace_uris_resolve_to_the_first_local_folder() {
        assert_eq!(antigravity_workspace_path(&format!(r#"["file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}"]"#)), Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}")));
        assert_eq!(antigravity_workspace_path(r#"["file:///Users/me/My%20Repo/"]"#).as_deref(), Some("/Users/me/My Repo"));
        assert_eq!(antigravity_workspace_path(r#"["vscode-remote://ssh/x", 7, "file://server/share", "file://localhost/a/b", "file:///c"]"#).as_deref(), Some("/a/b"));
        assert_eq!(antigravity_workspace_path(r#"["file:///"]"#).as_deref(), Some("/"));
        for none in ["", "[]", "not json", r#"{"a":1}"#, r#"["file:///a%0Ab"]"#, r#"["/no/scheme"]"#] { assert_eq!(antigravity_workspace_path(none), None); }
    }

    #[test]
    fn project_basename_attributes_worktrees_to_their_repository() {
        let home = Path::new("/Users/example");
        let p = |cwd: &str| project_basename_in(Some(cwd), Some(home));
        for (cwd, exp) in [
            ("/Users/example/Projects/sample-project", Some("sample-project")), ("/Users/example/Projects/sample-project/", Some("sample-project")),
            ("/Users/example/Projects/sample-project/.claude/worktrees/sample-worktree", Some("sample-project")),
            ("/Users/example/Projects/sample-project/.claude/worktrees/sample-worktree/web/src", Some("sample-project")),
            ("/Users/example/.codex/worktrees/1a2b/shop", Some("shop")), ("/Users/example/.codex/worktrees/1a2b/shop/packages/api", Some("shop")),
            ("/Users/example/.codex/worktrees/1a2b", Some("1a2b")), ("/Users/example/x/scratch-workspaces/abc", Some("Claude Scratch")),
            ("/Users/example/Documents/My Repo", Some("My Repo")), ("/Users/example", Some("Home")), ("/Users/example/", Some("Home")),
            ("/Users/other", Some("other")), ("/", None), ("", None),
        ] { assert_eq!(p(cwd).as_deref(), exp, "{cwd}"); }
        assert_eq!((project_basename_in(None, Some(home)), project_basename_in(Some("/Users/example"), None).as_deref(), project_basename(Some("/srv/repo/.claude/worktrees/wt")).as_deref()), (None, Some("example"), Some("repo")));
        assert_ne!(KOREAN_DIR, "샘플 폴더");
        for cwd in [format!("/Users/example/Documents/sample/{KOREAN_DIR}"), "/Users/example/Documents/sample/샘플 폴더".into(), format!("/Users/example/Documents/sample/{KOREAN_DIR}/.claude/worktrees/wt"), format!("/Users/example/.codex/worktrees/1a2b/{KOREAN_DIR}")] { assert_eq!(p(&cwd).as_deref(), Some("샘플 폴더")); }
    }

    #[test]
    fn compose_hangul_matches_nfc_for_jamo_and_leaves_other_text_alone() {
        assert_eq!((compose_hangul(KOREAN_DIR).as_str(), compose_hangul("\u{1100}\u{1161}").as_str(), compose_hangul("\u{1112}\u{1175}\u{11C2}").as_str(), compose_hangul("가\u{11A8}").as_str(), compose_hangul("각\u{11A8}").as_str()), ("샘플 폴더", "가", "힣", "각", "각\u{11A8}"));
        for same in ["\u{1100}", "\u{1161}\u{1100}", "\u{11A8}\u{1161}", "a\u{1161}", "", "plain-repo_1.2", "샘플 폴더", "日本語 café", "e\u{301}"] { assert_eq!(compose_hangul(same), same); }
    }

    #[test]
    fn codex_background_peek_adds_exec_workers_without_changing_the_subagent_peek() {
        let f = Fixture::new();
        let flags = |path: &Path| codex_head_flags(path).map(|f| (f.subagent, f.background));
        for (name, payload, sub, bg) in [
            ("desktop", json!({"source":"vscode","originator":"Codex Desktop","thread_source":"user"}), false, false),
            ("tui", json!({"source":"cli","originator":"codex-tui"}), false, false),
            ("exec", json!({"source":"exec","originator":"codex_exec","thread_source":"user"}), false, true),
            ("exec-source", json!({"source":"EXEC"}), false, true), ("exec-originator", json!({"originator":"codex_exec"}), false, true),
            ("spawned", json!({"source":{"subagent":{"thread_spawn":{"depth":1}}},"originator":"Codex Desktop"}), true, true),
            ("thread-source", json!({"thread_source":"subagent"}), true, true), ("labelled", json!({"source":"subagent_review"}), false, true),
        ] { assert_eq!(flags(&f.write(&format!("{name}.jsonl"), &[json!({"type":"session_meta","payload":payload})], 0)).unwrap(), (sub, bg), "{name}"); }
        let other = f.write("other.jsonl", &[json!({"type":"event_msg","payload":{"source":"exec","thread_source":"subagent"}})], 0);
        let garbage = f.root.join("garbage.jsonl"); fs::write(&garbage, "not json\n").unwrap();
        assert_eq!((flags(&other).unwrap(), flags(&garbage).unwrap()), ((false, false), (false, false)));
        let damaged = f.root.join("damaged.jsonl"); fs::write(&damaged, b"{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"\xff\",\"thread_source\":\"subagent\"}}\n").unwrap();
        assert_eq!(flags(&damaged).unwrap(), (true, true));
        assert!(flags(&f.root.join("missing.jsonl")).is_err());
        let file = f.file(f.write("once.jsonl", &[json!({"type":"session_meta","payload":{"source":"exec"}})], 0));
        let before = TRANSCRIPT_OPENS.get();
        for _ in 0..2 { assert!(codex_facts(&file, &CodexIndex::default()).background); }
        assert_eq!(TRANSCRIPT_OPENS.get() - before, 1);
        let direct = f.file(f.write("direct.jsonl", &[json!({"type":"session_meta","payload":{"thread_source":"subagent"}})], 0));
        assert!(direct.parse(ProviderKind::Codex, "", ParseMessages::DetailCapped, true).unwrap().is_none());
        assert!(!codex_candidate(&direct, &CodexIndex::default(), true));
    }

    #[test]
    fn codex_thread_rows_prefer_the_official_name_and_keep_archive_and_cwd() {
        let idx = parse_codex_threads("named\t  Fix   checkout \tfirst prompt\t0\t/work/shop\nunnamed\t\tPlease review the diff\t0\t/work/api\narchived\tOld chat\told\t1\t\nboilerplate\t\t<environment_context>cwd</environment_context>\t0\t/work/x\nwrapped\t\t<USER_REQUEST>Ship it</USER_REQUEST><ADDITIONAL_METADATA>x\t0\t/work/y\n\tno id\tx\t0\t/work/z\nshort\trow\n");
        assert_eq!(idx.len(), 5);
        assert_eq!(idx["named"], CodexDesktopMeta { title: Some("Fix checkout".into()), archived: false, cwd: Some("/work/shop".into()), project_name: None, ..Default::default() });
        assert_eq!((idx["unnamed"].title.as_deref(), idx["archived"].archived, idx["archived"].cwd.is_none(), idx["boilerplate"].title.is_none(), idx["wrapped"].title.as_deref()), (Some("Please review the diff"), true, true, true, Some("Ship it")));
        let title = parse_codex_threads(&format!("long\t{}\t\t0\t/w\n", "가".repeat(100)))["long"].title.clone().unwrap();
        assert!(title.chars().count() == 73 && title.ends_with('…'));
    }

    #[test]
    fn antigravity_rows_carry_title_workspace_and_subagent_flags() {
        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let mut ag = parse_ag(&ag_rows(&uri));
        assert_eq!(ag.len(), 5);
        assert_eq!(ag["ag-real"], AntigravityMeta { title: Some("Plan the migration".into()), cwd: Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}")), project_name: None, is_background: false });
        assert!(ag["ag-untitled"].title.is_none() && !ag["ag-untitled"].is_background && ag["ag-parent-only"].cwd.is_none());
        for id in ["ag-sub", "ag-parent-only", "ag-killed"] { assert!(ag[id].is_background); }
        apply_antigravity_parents(&mut ag, "ag-orphan\tag-real\nag-untitled\t\n\tag-real\nmalformed\nag-parent-only\tag-untitled\n");
        assert_eq!((ag.len(), ag["ag-orphan"].is_background, ag["ag-orphan"].cwd == ag["ag-real"].cwd, !ag["ag-untitled"].is_background, ag["ag-parent-only"].cwd.as_deref()), (6, true, true, true, Some("/work/shop/.claude/worktrees/tidy-fox")));
    }

    #[test]
    fn sqlite_indexes_read_real_databases_even_after_the_owner_closed_them() {
        if !Path::new("/usr/bin/sqlite3").is_file() { return; }
        let f = Fixture::new();
        let rel = "샘플 폴더 #1?";
        let dir = f.root.join(rel);
        let mk = |n: &str, sql: &str| f.sqlite(&format!("{rel}/{n}"), &format!("PRAGMA journal_mode=WAL; {sql} PRAGMA wal_checkpoint(TRUNCATE);"));
        let sidecars = || -> Vec<PathBuf> {
            let mut v: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| { let s = p.to_string_lossy(); s.ends_with("-wal") || s.ends_with("-shm") || s.ends_with("-journal") }).collect();
            v.sort(); v
        };
        let uri = format!("file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}");
        let ag = mk("conversation_summaries.db", &format!("CREATE TABLE conversation_summaries (conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '', workspace_uris text NOT NULL, parent_conversation_id text NOT NULL DEFAULT '', nesting_depth integer NOT NULL DEFAULT 0, killed numeric NOT NULL DEFAULT false); CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL); INSERT INTO conversation_summaries VALUES ('real', 'Plan'||char(10)||'the'||char(9)||'migration', '[\"{uri}\"]', '', 0, 0), ('sub', '', '[\"file:///work/shop\"]', 'real', 1, 0), ('killed', '', '[]', '', 0, 1); INSERT INTO conversation_parents VALUES ('orphan', 'real');"));
        let leg = mk("legacy_summaries.db", "CREATE TABLE conversation_summaries (conversation_id text, title text, workspace_uris text, parent_conversation_id text, nesting_depth integer, killed numeric); INSERT INTO conversation_summaries VALUES ('only', NULL, NULL, NULL, 0, 0);");
        let cx = mk("state_5.sqlite", "CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0, name TEXT); INSERT INTO threads VALUES ('named', '/work/shop', 'first prompt', 0, ' Fix checkout '), ('unnamed', '/work/api', 'Review'||char(10)||'the diff', 0, NULL), ('archived', '/work/old', 'old', 1, '');");
        let old = mk("state_old.sqlite", "CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0); INSERT INTO threads VALUES ('t', '/work/shop', 'Auto title', 1);");
        let check = || {
            let idx = read_ag(&ag, None).unwrap();
            assert_eq!((idx.len(), idx["real"].title.as_deref(), idx["real"].is_background, idx["orphan"].cwd == idx["real"].cwd), (4, Some("Plan the migration"), false, true));
            assert_eq!(idx["real"].cwd, Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}")));
            for id in ["sub", "killed", "orphan"] { assert!(idx[id].is_background); }
            assert_eq!(read_ag(&leg, None).unwrap()["only"], AntigravityMeta::default());
            let c = read_codex_index(&cx).unwrap().threads;
            assert_eq!((c.len(), c["named"].title.as_deref(), c["named"].cwd.as_deref(), c["unnamed"].title.as_deref(), c["archived"].archived, !c["named"].archived), (3, Some("Fix checkout"), Some("/work/shop"), Some("Review the diff"), true, true));
            let o = read_codex_index(&old).unwrap().threads;
            assert_eq!((o["t"].title.as_deref(), o["t"].archived), (Some("Auto title"), true));
        };
        check(); for p in sidecars() { fs::remove_file(p).unwrap(); } check();
        assert!(sidecars().is_empty() && read_ag(&dir.join("missing.db"), None) == Some(HashMap::new()) && read_codex_index(&dir.join("missing.db")).unwrap().threads.is_empty());
        let corrupt = dir.join("corrupt.db"); fs::write(&corrupt, "not a db").unwrap();
        assert!(read_ag(&corrupt, None).is_none() && read_codex_index(&corrupt).is_none());
    }

    #[test]
    fn sqlite_index_cache_reuses_a_snapshot_and_survives_failed_reloads() {
        static CACHE: IndexCache<u8> = OnceLock::new();
        let loads = std::cell::Cell::new(0);
        let load = |v: Option<u8>| cached_sqlite_index(&CACHE, || { loads.set(loads.get() + 1); v.map(|x| HashMap::from([("k".into(), x)])) });
        assert_eq!((load(Some(1))["k"], load(Some(2))["k"], loads.get()), (1, 1, 1));
        CACHE.get().unwrap().lock().unwrap().0 = Some(Instant::now());
        assert_eq!((load(None)["k"], load(Some(3))["k"], loads.get()), (1, 1, 2));
        CACHE.get().unwrap().lock().unwrap().0 = Some(Instant::now());
        assert_eq!((load(Some(4))["k"], loads.get()), (4, 3));
    }

    #[test]
    fn foreground_listing_digs_past_workers_and_hides_archived_and_subagents() {
        let (f, indexes) = swarm_fixture();
        let sessions = list_sessions_in(&f.root, 120, false, &indexes, f.now);
        assert_eq!(ids(&sessions), ["ag-real", "ag-unindexed", "ag-untitled", "cl-cli", "cl-real", "cx-nocwd", "cx-real", "cx-unindexed"]);
        assert!(sessions.iter().all(|s| !s.is_background_worker));
        let g = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!((g("cx-real").title.as_str(), g("cx-real").project.as_deref()), ("Fix checkout flow", Some("shop")));
        assert_eq!((g("cx-nocwd").title.as_str(), g("cx-nocwd").cwd.as_deref(), g("cx-nocwd").project.as_deref()), ("tidy the api", Some("/work/api/.claude/worktrees/tidy-fox"), Some("api")));
        assert_eq!((g("cx-unindexed").title.as_str(), g("cx-unindexed").project.as_deref()), ("terminal chat", Some("cli")));
        assert_eq!((g("cl-real").title.as_str(), g("cl-real").project.as_deref()), ("Desktop cl-real", Some("shop")));
        assert_eq!((g("ag-real").title.as_str(), g("ag-real").project.as_deref(), g("ag-real").cwd.as_deref()), ("Plan the migration", Some("샘플 폴더"), Some(format!("/Users/example/Documents/sample/{KOREAN_DIR}").as_str())));
        assert_eq!((g("ag-untitled").title.as_str(), g("ag-untitled").project.as_deref()), ("Draw the architecture", Some("shop")));
        assert_eq!((g("ag-unindexed").title.as_str(), g("ag-unindexed").project.is_none(), g("ag-unindexed").cwd.is_none()), ("Not known to the index", true, true));
        assert_eq!(ids(&list_sessions_in(&f.root, 6, false, &indexes, f.now)), ["ag-real", "ag-untitled", "cl-cli", "cl-real", "cx-nocwd", "cx-real"]);
        let opens = TRANSCRIPT_OPENS.get();
        assert_eq!((ids(&list_sessions_in(&f.root, 120, false, &indexes, f.now)), TRANSCRIPT_OPENS.get()), (ids(&sessions), opens));
    }

    #[test]
    fn session_detail_header_uses_the_provider_indexes() {
        let (f, indexes) = swarm_fixture();
        let d = |p, id: &str, rel: &str| f.file(f.root.join(rel)).detail(p, id, &indexes).unwrap();
        let ag = d(ProviderKind::Antigravity, "ag-real", ".gemini/antigravity/brain/ag-real/.system_generated/logs/transcript.jsonl");
        assert_eq!((ag.summary.title.as_str(), ag.summary.project.as_deref(), ag.summary.is_background_worker, ag.messages.len()), ("Plan the migration", Some("샘플 폴더"), false, 2));
        let sub = d(ProviderKind::Antigravity, "ag-sub", ".gemini/antigravity/brain/ag-sub/.system_generated/logs/transcript.jsonl");
        assert!(sub.summary.is_background_worker && sub.summary.project.as_deref() == Some("shop"));
        let cx = d(ProviderKind::Codex, "cx-nocwd", ".codex/sessions/2026/12/05/cx-nocwd.jsonl");
        assert_eq!((cx.summary.project.as_deref(), cx.summary.title.as_str()), (Some("api"), "tidy the api"));
    }

    #[test]
    fn foreground_listing_never_opens_indexed_antigravity_subagents() {
        let (f, indexes) = swarm_fixture();
        fs::remove_dir_all(f.root.join(".codex")).unwrap(); fs::remove_dir_all(f.root.join(".claude")).unwrap();
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(ids(&list_sessions_in(&f.root, 120, false, &indexes, f.now)), ["ag-real", "ag-unindexed", "ag-untitled"]);
        assert_eq!(TRANSCRIPT_OPENS.get() - before, 3);
    }

    #[test]
    fn background_search_keeps_codex_workers_but_excludes_spawned_threads() {
        let (f, indexes) = swarm_fixture();
        let search = |query, include_background| {
            let options = SessionSearchOptions { scope: SessionSearchScope::All, provider: Some(ProviderKind::Codex), limit: 10, include_background, visible: &|_| true };
            search_sessions_in(&f.root, query, options, &indexes, f.now)
        };
        assert!(search("Review as a subagent", true).is_empty());
        assert!(search("Run the audit", false).is_empty());
        assert!(!search("Run the audit", true).is_empty());
    }

    #[test]
    fn background_listing_still_reports_workers_flagged_for_the_watcher() {
        let (f, indexes) = swarm_fixture();
        let s = list_sessions_in(&f.root, 200, true, &indexes, f.now);
        let g = |id: &str| s.iter().find(|x| x.id == id).unwrap();
        let c = |p, b| s.iter().filter(|x| x.provider == p && x.is_background_worker == b).count();
        assert_eq!((c(ProviderKind::Codex, true), c(ProviderKind::Codex, false), s.iter().all(|x| x.id != "spawned")), (45, 4, true));
        assert_eq!((c(ProviderKind::Claude, true), c(ProviderKind::Claude, false)), (46, 3));
        assert!(g("worker-0").is_background_worker && g("worker-0").message_count <= 2 && g("cl-tmp").is_background_worker);
        for id in ["ag-sub", "ag-parent-only", "ag-killed", "ag-orphan"] { assert!(g(id).is_background_worker); }
        for id in ["ag-real", "ag-untitled", "ag-unindexed"] { assert!(!g(id).is_background_worker); }
        assert_eq!((g("ag-orphan").project.as_deref(), !g("cx-archived").is_background_worker, g("cx-archived").title.as_str(), g("cl-archived").title.as_str()), (Some("샘플 폴더"), true, "Old idea", "Desktop cl-archived"));
    }

    #[test]
    fn foreground_listing_balances_providers_and_reassigns_unused_slots() {
        let f = Fixture::new();
        let desk = json!({"source":"vscode","originator":"Codex Desktop","cwd":"/work/shop"});
        for i in 0..30 { f.codex(&format!("cx-{i:02}"), desk.clone(), "Codex chat", 10_000 + i); f.claude(&format!("cl-{i:02}"), "cli", "/work/shop", "Claude chat", 20_000 + i); }
        for i in 0..4 { f.ag(&format!("ag-{i:02}"), "Antigravity chat", 30_000 + i); }
        let idx = SessionIndexes::default();
        let list = |n| list_sessions_in(&f.root, n, false, &idx, f.now);
        let cnt = |s: &[SessionSummary], p| s.iter().filter(|x| x.provider == p).count();
        let sorted = |s: &[SessionSummary]| s.windows(2).all(|w| w[0].updated_at >= w[1].updated_at);
        let nine = list(9);
        assert!(nine.len() == 9 && nine.iter().all(|s| s.status != "active") && sorted(&nine));
        assert_eq!(ids(&nine), ["ag-00", "ag-01", "ag-02", "cl-00", "cl-01", "cl-02", "cx-00", "cx-01", "cx-02"]);
        let thirty = list(30);
        assert_eq!((thirty.len(), cnt(&thirty, ProviderKind::Antigravity), cnt(&thirty, ProviderKind::Claude), cnt(&thirty, ProviderKind::Codex), sorted(&thirty)), (30, 4, 10, 16, true));
        let ten = list(10);
        assert_eq!((cnt(&ten, ProviderKind::Codex), cnt(&ten, ProviderKind::Claude), cnt(&ten, ProviderKind::Antigravity)), (4, 3, 3));
        assert_eq!((ids(&list(1)), ids(&list(2)), list(0).is_empty()), (vec!["cx-00"], vec!["cx-00", "cx-01"], true));
        let all = list(200);
        assert!(all.len() == 64 && ids(&all).windows(2).all(|w| w[0] != w[1]) && sorted(&all));
    }

    #[test]
    fn live_sessions_lead_their_provider_share_and_the_merged_list() {
        let f = Fixture::new();
        let desk = json!({"source":"vscode","originator":"Codex Desktop","cwd":"/work/shop"});
        for i in 0..6 { f.codex(&format!("cx-{i}"), desk.clone(), "Codex chat", 10_000 + i); f.claude(&format!("cl-{i}"), "cli", "/work/shop", "Claude chat", 20_000 + i); }
        let mut idx = SessionIndexes::default();
        Arc::make_mut(&mut idx.claude_runtime).insert("cl-5".into(), "busy".into());
        let s = list_sessions_in(&f.root, 6, false, &idx, f.now);
        assert_eq!((s.len(), s[0].id.as_str(), s[0].status.as_str(), ids(&s)), (6, "cl-5", "active", vec!["cl-0", "cl-5", "cx-0", "cx-1", "cx-2", "cx-3"]));
    }

    #[test]
    fn renamed_projects_from_antigravity_and_codex_override_raw_folder_names() {
        let f = Fixture::new();
        let pdir = f.root.join("ag-projects"); fs::create_dir_all(&pdir).unwrap();
        fs::write(pdir.join("proj-nocap.json"), format!(r#"{{"id":"proj-nocap","name":"nocap","projectResources":{{"resources":[{{"gitFolder":{{"folderUri":"file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}"}}}}]}}}}"#)).unwrap();
        fs::write(pdir.join("proj-p2.json"), r#"{"id":"proj-p2","name":"SampleHost2","projectResources":{"resources":[{"folderUri":"file:///Users/example/Documents/sample/SampleHost"}]}}"#).unwrap();
        let ag_db = f.sqlite("ag.db", &format!("CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', workspace_uris TEXT NOT NULL DEFAULT '[]', project_id TEXT NOT NULL DEFAULT '', parent_conversation_id TEXT NOT NULL DEFAULT '', nesting_depth INTEGER NOT NULL DEFAULT 0, killed INTEGER NOT NULL DEFAULT 0); INSERT INTO conversation_summaries VALUES ('c-nocap', 'Sidebar polish', '[\"file:///Users/example/Documents/sample/{KOREAN_DIR_ESCAPED}\"]', 'proj-nocap', '', 0, 0), ('c-p2', 'Cluster check', '[\"file:///Users/example/Documents/sample/SampleHost\"]', '', '', 0, 0);"));
        let ag = read_ag(&ag_db, Some(&pdir)).unwrap();
        assert_eq!((ag["c-nocap"].project_name.as_deref(), ag["c-p2"].project_name.as_deref()), (Some("nocap"), Some("SampleHost2")));
        let cx_db = f.sqlite("cx.db", "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL); CREATE TABLE project_roots (project_id TEXT NOT NULL, position INTEGER NOT NULL, path TEXT NOT NULL); CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, title TEXT NOT NULL DEFAULT '', archived INTEGER NOT NULL DEFAULT 0, cwd TEXT NOT NULL DEFAULT '', project_id TEXT); INSERT INTO projects VALUES ('p1', 'Sample GPU'), ('p2', '샘플 사원, 1호기 노트북'); INSERT INTO project_roots VALUES ('p1', 0, '/Users/example/Documents/sample/SampleGPU'), ('p2', 0, '/Users/example/Documents/sample/샘플 사원 노트북'); INSERT INTO threads VALUES ('t1', 'GPU build', '', 0, '/Users/example/Documents/sample/SampleGPU', 'p1'), ('t2', 'Laptop setup', '', 0, '/Users/example/Documents/sample/샘플 사원 노트북', NULL);");
        let cx = read_codex_index(&cx_db).unwrap().threads;
        assert_eq!((cx["t1"].project_name.as_deref(), cx["t2"].project_name.as_deref()), (Some("Sample GPU"), Some("샘플 사원, 1호기 노트북")));
    }

    #[test]
    fn antigravity_cli_and_desktop_chats_resume_when_the_native_database_exists() {
        let f = Fixture::new();
        f.ag("ag-desktop", "Desktop prompt", 300); f.ag_cli("ag-cli", "CLI prompt", 200);
        f.ag_cli("ag-both", "CLI copy", 500); f.ag("ag-both", "Desktop copy", 100); f.ag("ag-transcript", "Transcript only", 400);
        f.ag_cli("ag-cli-newer", "CLI newer copy", 50); f.ag("ag-cli-newer", "Desktop older copy", 250);
        f.write(".gemini/antigravity/conversations/ag-desktop.db", &[], 300);
        fs::create_dir_all(f.root.join(".gemini/antigravity-cli/brain/ag-desktop")).unwrap();
        for inc in [false, true] {
            let s = list_sessions_in(&f.root, 40, inc, &SessionIndexes::default(), f.now);
            assert_eq!(ids(&s), ["ag-both", "ag-cli", "ag-cli-newer", "ag-desktop", "ag-transcript"]);
            let g = |id: &str| s.iter().find(|x| x.id == id).unwrap();
            assert_eq!((g("ag-cli").cli_resumable, g("ag-cli").resume_id.as_deref(), g("ag-cli").model.as_deref()), (true, Some("ag-cli"), Some("gemini-cli-model")));
            assert_eq!((g("ag-desktop").cli_resumable, g("ag-transcript").cli_resumable, g("ag-both").cli_resumable, g("ag-both").title.as_str(), g("ag-both").updated_at), (true, false, true, "Desktop copy", f.time(100)));
            assert_eq!((g("ag-cli-newer").title.as_str(), g("ag-cli-newer").updated_at), ("CLI newer copy", f.time(50)));
        }
        let d = |id: &str| find_antigravity_transcript(&f.root, id)?.detail(ProviderKind::Antigravity, id, &SessionIndexes::default());
        assert_eq!(d("ag-cli").unwrap().messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["CLI prompt", "Done in the CLI"]);
        assert_eq!((d("ag-both").unwrap().messages[0].text.as_str(), d("ag-cli-newer").unwrap().messages[0].text.as_str(), d("ag-desktop").unwrap().summary.cli_resumable, d("ag-transcript").unwrap().summary.cli_resumable, d("ag-missing").is_none()), ("Desktop copy", "CLI newer copy", true, false, true));
        f.write("outside/.system_generated/logs/transcript.jsonl", &[json!({"type":"USER_INPUT","content":"elsewhere"})], 10);
        for store in ANTIGRAVITY_STORES { std::os::unix::fs::symlink(f.root.join("outside"), f.root.join(".gemini").join(store).join("brain/ag-link")).unwrap(); }
        assert!(find_antigravity_transcript(&f.root, "ag-link").is_none());
        f.write(".gemini/antigravity/conversations/ag-transcript.db", &[], 400);
        assert!(list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now).iter().find(|s| s.id == "ag-transcript").unwrap().cli_resumable);
    }

    #[test]
    fn antigravity_index_merges_the_cli_summaries_over_desktop() {
        let f = Fixture::new();
        assert_eq!(read_antigravity_indexes(&f.root), Some(HashMap::new()));
        let mk = |store: &str, vals: &str| f.sqlite(&format!(".gemini/{store}/conversation_summaries.db"), &format!("CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', workspace_uris TEXT NOT NULL DEFAULT '[]', project_id TEXT NOT NULL DEFAULT '', parent_conversation_id TEXT NOT NULL DEFAULT '', nesting_depth INTEGER NOT NULL DEFAULT 0, killed INTEGER NOT NULL DEFAULT 0); INSERT INTO conversation_summaries VALUES {vals};"));
        mk("antigravity", "('ag-desktop', 'Desktop title', '[\"file:///work/desk\"]', '', '', 0, 0), ('ag-both', 'Stale desktop title', '[\"file:///work/both\"]', '', '', 0, 0), ('ag-fill', 'Only desktop knows', '[\"file:///work/fill\"]', '', '', 0, 1)");
        assert_eq!(read_antigravity_indexes(&f.root).unwrap().len(), 3);
        mk("antigravity-cli", "('ag-cli', 'CLI title', '[\"file:///work/cli\"]', '', '', 0, 0), ('ag-both', 'CLI title wins', '[\"file:///work/both-cli\"]', '', '', 0, 0), ('ag-fill', '', '[]', '', '', 0, 0)");
        let idx = read_antigravity_indexes(&f.root).unwrap();
        assert_eq!((idx.len(), idx["ag-desktop"].title.as_deref(), idx["ag-cli"].title.as_deref(), idx["ag-cli"].cwd.as_deref()), (4, Some("Desktop title"), Some("CLI title"), Some("/work/cli")));
        assert_eq!((idx["ag-both"].title.as_deref(), idx["ag-both"].cwd.as_deref(), idx["ag-fill"].title.as_deref(), idx["ag-fill"].cwd.as_deref(), idx["ag-fill"].is_background), (Some("CLI title wins"), Some("/work/both-cli"), Some("Only desktop knows"), Some("/work/fill"), true));
        f.ag_cli("ag-cli", "first prompt, not the title", 100);
        let s = list_sessions_in(&f.root, 40, false, &SessionIndexes { antigravity: Arc::new(idx), ..Default::default() }, f.now);
        assert_eq!((s.len(), s[0].title.as_str(), s[0].project.as_deref()), (1, "CLI title", Some("cli")));
        let both = || { let m = read_antigravity_indexes(&f.root).unwrap().remove("ag-both").unwrap(); (m.title.unwrap(), m.cwd.unwrap()) };
        f.ag_cli("ag-both", "prompt", 80); f.ag("ag-both", "prompt", 50);
        assert_eq!(both(), ("Stale desktop title".into(), "/work/both".into()), "Desktop wrote last");
        f.write(".gemini/antigravity-cli/conversations/ag-both.db", &[], 20);
        assert_eq!(both(), ("CLI title wins".into(), "/work/both-cli".into()), "the CLI wrote last");
        fs::write(f.root.join(".gemini/antigravity-cli/conversation_summaries.db"), "not a database").unwrap();
        let deg = read_antigravity_indexes(&f.root).unwrap();
        assert_eq!((deg.len(), deg["ag-both"].title.as_deref()), (3, Some("Stale desktop title")));
    }

    fn assert_message_texts(detail: &SessionDetail, expected: &[&str]) {
        let messages = detail.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>();
        let items = detail.items.iter().filter(|i| i.kind == chat_protocol::ChatItemKind::Message).map(|i| i.text.as_str()).collect::<Vec<_>>();
        assert_eq!(messages, expected);
        assert_eq!(items, expected);
    }

    #[test]
    fn claude_queued_human_prompts_survive_tools_but_interruptions_do_not() {
        let f = Fixture::new();
        let queued = json!({"type":"attachment","timestamp":f.time(5),"isSidechain":false,"attachment":{
            "type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":[{"type":"text","text":"queued tulip"}]}});
        let mut peer = queued.clone();
        peer["attachment"]["origin"]["kind"] = json!("peer");
        assert!(queued_prompt(&peer).is_none());
        peer["isMeta"] = json!(true);
        let mut side = queued.clone();
        side["isSidechain"] = json!(true);
        let path = f.write(".claude/projects/demo/queued.jsonl", &[
            json!({"type":"user","message":{"content":"first"}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","id":"x","input":{"command":"pwd"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"x","content":"result"}]}}),
            queued, peer, side,
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"task"}}),
            json!({"type":"user","message":{"content":"[Request interrupted by user for tool use]"}}),
            json!({"type":"assistant","message":{"content":"last"}}),
        ], 1);
        let detail = f.file(path).detail(ProviderKind::Claude, "", &SessionIndexes::default()).unwrap();
        assert_message_texts(&detail, &["first", "queued tulip", "last"]);
        assert_eq!(f.search("tulip", None, 10).len(), 1);
    }

    #[test]
    fn codex_question_cards_and_replies_are_messages_in_both_transcripts() {
        let f = Fixture::new();
        let call = |name: &str, args: Value| json!({"type":"response_item","payload":{"type":"function_call","name":name,"arguments":args.to_string()}});
        let reply = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"user","content":text}});
        let path = f.write(".codex/sessions/cards.jsonl", &[
            call("request_user_input_async", json!({"questions":[{"title":"Color?","options":["red","blue"]}]})),
            reply(&format!("<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
                json!([{"question":"Color?","answer":"magenta"},{"question":"Why?\nExplain.","answer":"I like it"},{"question":"skip"}]))),
            reply("<send_user_message_question_reply>broken</send_user_message_question_reply>"),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"card","arguments":
                json!({"questions":[{"id":"next","question":"Next?","options":[{"label":"Go"}]},{"id":"left","question":"Else?"}]}).to_string()}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"other","output":"{\"answers\":{\"next\":{\"answers\":[\"no card\"]}}}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"card","output":
                json!({"answers":{"next":{"answers":["Go","user_note: turquoise"]},"left":{"answers":[]}}}).to_string()}}),
            call("send_message_to_user_async", json!({"message":"Received"})),
        ], 1);
        let detail = f.file(path).detail(ProviderKind::Codex, "", &SessionIndexes::default()).unwrap();
        assert_message_texts(&detail, &["Color?\n- red\n- blue", "> Color?\nmagenta\n\n> Why?\n> Explain.\nI like it",
            "Next?\n- Go\n\nElse?", "> Next?\nGo\nturquoise", "Received"]);
        assert_eq!(detail.items.len(), 5);
        assert_eq!(f.search("magenta", None, 10).len(), 1);
        assert_eq!(f.search("turquoise", None, 10).len(), 1);
    }

    #[test]
    fn secret_card_answers_stay_out_of_saved_messages_and_search() {
        let f = Fixture::new();
        let reply = format!("<send_user_message_question_reply>{}</send_user_message_question_reply>",
            json!([{"question":"Private?","answer":"hiddenvalue","is_secret":true}]));
        let file = f.file(f.write(".codex/sessions/secret.jsonl", &[
            json!({"type":"event_msg","payload":{"type":"user_message","message":"start"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c",
                "arguments":json!({"questions":[{"id":"a","question":"Private?","isSecret":true},{"id":"b","question":"Color?"}]}).to_string()}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c",
                "output":json!({"answers":{"a":{"answers":["hiddenvalue"]},"b":{"answers":["blue"]}}}).to_string()}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"d",
                "arguments":{"questions":[{"id":"a","isSecret":true}]}}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"d",
                "output":{"answers":{"a":{"answers":["hiddenvalue"]}}}}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":reply}}),
        ], 1));
        let cx = ProviderKind::Codex;
        let idx = SessionIndexes::default();
        assert!(f.search("hiddenvalue", Some(cx), 1).is_empty());
        for d in [file.detail(cx, "", &idx), file.full_detail(cx, "", &idx)] {
            let detail = d.unwrap();
            assert_message_texts(&detail, &["start", "Private?\n\nColor?", "> Color?\nblue"]);
            assert!(!serde_json::to_string(&detail).unwrap().contains("hiddenvalue"));
        }
        assert!(f.search("hiddenvalue", Some(cx), 1).is_empty());
        assert_eq!(f.search("blue", Some(cx), 1).len(), 1);
    }

    #[test]
    fn codex_matches_each_card_output_before_opening_and_in_export() {
        let f = Fixture::new();
        let card = |id: &str, question: &str| json!({"type":"response_item","payload":{"type":"function_call",
            "name":"request_user_input","call_id":id,"arguments":{"questions":[{"id":"choice","question":question}]}}});
        let output = |id: &str, answer: Value| json!({"type":"response_item","payload":{"type":"function_call_output","call_id":id,"output":answer}});
        let file = f.file(f.write(".codex/sessions/choices.jsonl", &[
            card("color", "Color?"), card("size", "Size?"),
            output("size", json!({"answers":{"choice":{"answers":["medium"]}}})),
            output("color", json!(r#"{ "answers": { "choice": {"answers":["indigo"]} } }"#)),
        ], 1));
        let idx = SessionIndexes::default();
        let cx = ProviderKind::Codex;
        for query in ["medium", "indigo"] { assert_eq!(f.search(query, Some(cx), 1)[0].match_role, "user"); }
        for d in [file.detail(cx, "", &idx), file.full_detail(cx, "", &idx)] {
            assert_message_texts(&d.unwrap(), &["Color?", "Size?", "> Size?\nmedium", "> Color?\nindigo"]);
        }
    }

    fn pack_rollout(path: &Path) -> PathBuf {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let packed = path.with_extension("jsonl.zst");
        let data = fs::read(path).unwrap();
        fs::write(&packed, compress_to_vec(data.as_slice(), CompressionLevel::Fastest)).unwrap();
        packed
    }

    #[test]
    fn compressed_rollouts_share_links_and_search_beyond_the_head() {
        let f = Fixture::new();
        let id = format!("rollout-2026-12-05T10-00-00-{}", uuid::Uuid::new_v4());
        let thread = extract_codex_thread_uuid(&id).unwrap();
        let plain = f.write(&format!(".codex/sessions/{id}.jsonl"), &[
            json!({"type":"session_meta","payload":{"id":thread}}),
            json!({"type":"event_msg","timestamp":f.time(900),"payload":{"type":"user_message","message":"opening"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"old answer"}}),
            json!({"padding":"x".repeat(270_000)}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":format!("{} hidden acorn", "a".repeat(4200))}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"ending"}}),
        ], 80);
        let data = fs::read(&plain).unwrap();
        let packed = pack_rollout(&plain);
        fs::remove_file(&plain).unwrap();
        let idx = SessionIndexes::default();
        let check = |path: &Path| {
            assert_eq!(ids(&list_sessions_in(&f.root, 10, false, &idx, f.now)), [id.as_str()]);
            let file = find_codex_file(&f.root, &id, &idx.codex).unwrap();
            assert_eq!(file.path, path);
            let d = file.detail(ProviderKind::Codex, &id, &idx).unwrap();
            assert_eq!(d.summary.id, id);
            assert_eq!(d.messages.len(), 4);
            let hits = f.search("hidden acorn", Some(ProviderKind::Codex), 10);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].summary.id, id);
        };
        let hidden = SessionSearchOptions { scope: SessionSearchScope::All, provider: Some(ProviderKind::Codex), limit: 10, include_background: false, visible: &|_| false };
        let opens = TRANSCRIPT_OPENS.get();
        assert!(search_sessions_in(&f.root, "hidden acorn", hidden, &idx, f.now).is_empty());
        assert_eq!(TRANSCRIPT_OPENS.get() - opens, 1, "only the first line, for the facts");
        let mut file = f.file(packed.clone());
        let sample = parse_codex_file(&file, ParseMessages::SummaryOnly, false, 1).unwrap().unwrap().facts.base;
        assert_eq!(sample.updated_at, system_time_to_utc(file.version.modified));
        assert!(sample.last_user_message.is_none() && sample.last_assistant_message.is_none());
        file.version.len = FULL_READ_CAP + 1;
        assert!(file.summary_truncated_for_search(ProviderKind::Codex));
        let search = SessionSearch {
            query: SearchQuery::new("hidden acorn", SessionSearchScope::All).unwrap(), indexes: &idx, tracker: TrackerSnapshot::default(), now: f.now,
            options: SessionSearchOptions { scope: SessionSearchScope::All, provider: Some(ProviderKind::Codex), limit: 10, include_background: false, visible: &|_| true },
            deadline: Instant::now() + Duration::from_secs(12),
        };
        assert_eq!(search.codex_provider(std::iter::once(file)).len(), 1);
        check(&packed);
        let opens = TRANSCRIPT_OPENS.get();
        check(&packed);
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
        fs::write(&plain, data).unwrap();
        check(&plain);
        fs::remove_file(&packed).unwrap();
        check(&plain);
        pack_rollout(&plain);
        fs::remove_file(&plain).unwrap();
        check(&packed);
    }

    #[test]
    fn codex_index_skips_compressed_worker_without_reading_its_head() {
        if !Path::new("/usr/bin/sqlite3").is_file() { return; }
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4();
        let name = format!("rollout-2026-01-01-{id}");
        f.codex(&name, json!({"id":id,"source":"exec"}), "agent", 1);
        let path = f.root.join(format!(".codex/sessions/2026/12/05/{name}.jsonl"));
        pack_rollout(&path);
        fs::remove_file(&path).unwrap();
        let db = f.sqlite("index.db", &format!("CREATE TABLE threads(id, title, archived, cwd, rollout_path, source, thread_source, originator);
            INSERT INTO threads VALUES ('{id}', '', 0, '', '{}', 'exec', 'user', 'codex_exec');", path.display()));
        let idx = SessionIndexes { codex: Arc::new(read_codex_index(&db).unwrap()), ..Default::default() };
        let opens = TRANSCRIPT_OPENS.get();
        assert!(list_sessions_in(&f.root, 5, false, &idx, f.now).is_empty());
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
    }

    #[test]
    fn edited_and_forked_rollouts_join_only_the_retained_prefix() {
        for packed in [false, true] {
            let f = Fixture::new();
            let thread = uuid::Uuid::new_v4().to_string();
            let segment = uuid::Uuid::new_v4();
            let first = format!("rollout-2026-01-01-{thread}");
            let second = format!("rollout-2026-01-02-{thread}_{segment}");
            let user = |s| json!({"type":"event_msg","payload":{"type":"user_message","message":s}});
            let reply = |s| json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":s}});
            let mut rows = vec![json!({"type":"session_meta","payload":{"id":thread,"cwd":"/old"}}),
                user("first pine"), reply("1"), user("두 번째"), reply("2")];
            let offset: usize = rows.iter().map(|v| v.to_string().len() + 1).sum();
            rows.extend([user("replaced"), reply("old")]);
            let plain = f.write(&format!(".codex/sessions/{first}.jsonl"), &rows, 20);
            if packed { pack_rollout(&plain); fs::remove_file(&plain).unwrap(); }
            let meta = |id: &str, parent: &str| json!({"type":"session_meta","payload":{"id":id,"cwd":"/new",
                "history_base":{"thread_id":parent,"end_byte_offset":offset}}});
            f.write(&format!(".codex/sessions/{second}.jsonl"), &[meta(&thread, &thread), user("third"), reply("3")], 10);
            let idx = SessionIndexes::default();
            assert_eq!(ids(&list_sessions_in(&f.root, 10, false, &idx, f.now)), [second.as_str()]);
            let hits = f.search("first pine", None, 10);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].summary.id, second);
            assert!(f.search("replaced", None, 10).is_empty());
            let detail = |id: &str| find_codex_file(&f.root, id, &idx.codex).unwrap().detail(ProviderKind::Codex, id, &idx).unwrap();
            for id in [&first, &second, &thread] {
                let d = detail(id);
                assert_eq!(d.summary.id, second);
                assert_eq!(d.summary.cwd.as_deref(), Some("/new"));
                assert_eq!(d.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["first pine", "1", "두 번째", "2", "third", "3"]);
                assert_eq!(d.items.len(), 6);
            }
            let fork_id = uuid::Uuid::new_v4().to_string();
            let fork = format!("rollout-2026-01-03-{fork_id}");
            f.write(&format!(".codex/sessions/{fork}.jsonl"), &[meta(&fork_id, &thread), user("forked")], 5);
            assert_eq!(detail(&fork).messages.len(), 5);
            let cycle = uuid::Uuid::new_v4().to_string();
            f.write(&format!(".codex/sessions/rollout-2026-01-04-{cycle}.jsonl"), &[meta(&cycle, &cycle), user("self")], 2);
            assert_eq!(detail(&cycle).messages.len(), 1);
            if packed {
                fs::write(f.root.join(format!(".codex/sessions/{first}.jsonl.zst")), "damaged").unwrap();
                let late = uuid::Uuid::new_v4().to_string();
                f.write(&format!(".codex/sessions/rollout-2026-01-05-{late}.jsonl"), &[meta(&late, &thread), user("own")], 1);
                assert_eq!(detail(&late).messages.len(), 1);
            }
        }
    }

    #[test]
    fn fork_reads_an_indexed_segment_and_its_archived_compressed_base() {
        let f = Fixture::new();
        let thread = uuid::Uuid::new_v4().to_string();
        let segment = uuid::Uuid::new_v4().to_string();
        let fork = uuid::Uuid::new_v4().to_string();
        let user = |text: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
        let base = f.write(&format!(".codex/archived_sessions/rollout-1-{thread}.jsonl"), &[
            json!({"type":"session_meta","payload":{"id":thread,"cwd":"/old","source":"exec"}}), user("root"),
        ], 30);
        let len = fs::metadata(&base).unwrap().len();
        pack_rollout(&base);
        fs::remove_file(&base).unwrap();
        let stem = format!("rollout-2-{thread}_{segment}");
        let part = f.file(f.write(&format!(".codex/sessions/{stem}.jsonl"), &[
            json!({"type":"session_meta","payload":{"id":thread,"history_base":{"thread_id":thread,"end_byte_offset":len}}}), user("middle"),
        ], 20));
        let mut index = CodexIndex::default();
        index.threads.insert(thread.clone(), CodexDesktopMeta { rollout: Some(stem), flags: Some((false, false)), ..Default::default() });
        f.write(&format!(".codex/sessions/rollout-9-{thread}_{}.jsonl", uuid::Uuid::new_v4()), &[user("superseded")], 5);
        let files = sorted_codex_files(&f.root, &index);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, part.path);
        assert_eq!(find_codex_file(&f.root, &thread, &index).unwrap().path, part.path);
        let child = f.file(f.write(&format!(".codex/sessions/rollout-3-{fork}.jsonl"), &[
            json!({"type":"session_meta","payload":{"id":fork,"history_base":{"thread_id":segment,"end_byte_offset":part.version.len}}}), user("fork"),
        ], 10));
        let idx = SessionIndexes::default();
        let d = child.full_detail(ProviderKind::Codex, &fork, &idx).unwrap();
        assert_message_texts(&d, &["root", "middle", "fork"]);
        assert!(!d.summary.is_background_worker && d.summary.cwd.is_none());
    }

    #[test]
    fn codex_rollout_reports_its_latest_model_and_resumes_by_file_name() {
        const UUID: &str = "019b2f6e-1111-7222-8333-444455556666";
        let f = Fixture::new();
        let rows = [
            json!({"type":"turn_context","payload":{"cwd":"/work/shop","model":"gpt-5.1-codex","effort":"high"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"first question"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"first answer"}]}}),
            json!({"type":"turn_context","payload":{"cwd":"/work/shop","model":"gpt-5.2-codex","effort":"high"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"second question"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second answer"}]}}),
            json!({"type":"turn_context","payload":{"model":" "}}),
        ];
        let orphan = f.write(&format!(".codex/sessions/2026/12/05/rollout-2026-12-05T10-00-00-{UUID}.jsonl"), &rows, 100);
        let p = parse_codex_file(&f.file(orphan), ParseMessages::DetailCapped, false, FULL_READ_CAP).unwrap().unwrap();
        assert_eq!((p.facts.base.resume_id.as_deref(), p.facts.base.model.as_deref()), (Some(UUID), Some("gpt-5.2-codex")));
        assert_eq!(p.messages.iter().map(|m| m.model.as_deref()).collect::<Vec<_>>(), [None, Some("gpt-5.1-codex"), None, Some("gpt-5.2-codex")]);
        let mut with_meta = vec![json!({"type":"session_meta","payload":{"id":"thr-meta","cwd":"/work/shop"}})];
        with_meta.extend(rows);
        let named = f.write(".codex/sessions/2026/12/05/rollout-2026-12-05T11-00-00-019b2f6e-aaaa-7bbb-8ccc-ddddeeeeffff.jsonl", &with_meta, 50);
        let p2 = parse_codex_file(&f.file(named), ParseMessages::SummaryOnly, false, FULL_READ_CAP).unwrap().unwrap();
        assert_eq!((p2.facts.base.resume_id.as_deref(), p2.facts.base.model.as_deref()), (Some("thr-meta"), Some("gpt-5.2-codex")));
        f.codex("cx-plain", json!({"id":"thr-plain"}), "hello", 10);
        let listed = list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now);
        let g = |id: &str| listed.iter().find(|s| s.resume_id.as_deref() == Some(id)).unwrap();
        assert_eq!((g(UUID).model.as_deref(), g("thr-plain").model.as_deref()), (Some("gpt-5.2-codex"), None));
        assert_eq!((extract_codex_thread_uuid(&format!("rollout-2026-12-05T10-00-00-{UUID}")).as_deref(), extract_codex_thread_uuid(UUID).as_deref(), extract_codex_thread_uuid("rollout-2026-12-05T10-00-00"), extract_codex_thread_uuid(&format!("{}x", "한".repeat(13)))), (Some(UUID), Some(UUID), None, None));
    }

    #[test]
    fn deleted_claude_worktree_cwd_falls_back_to_its_repository() {
        let f = Fixture::new();
        let repo = f.root.join("shop"); fs::create_dir_all(repo.join(".claude/worktrees/alive/src")).unwrap();
        let repo_s = repo.to_str().unwrap();
        let (gone, alive, no_repo) = (format!("{repo_s}/.claude/worktrees/gone"), format!("{repo_s}/.claude/worktrees/alive"), format!("{}/vanished/.claude/worktrees/gone", f.root.display()));
        assert_eq!((deleted_worktree_repo(&gone).as_deref(), deleted_worktree_repo(&format!("{gone}/src/lib/")).as_deref()), (Some(repo_s), Some(repo_s)));
        for n in [&alive, &format!("{alive}/removed"), &no_repo, &repo_s.to_owned(), &format!("{repo_s}/.claude/worktrees/")] { assert_eq!(deleted_worktree_repo(n), None); }
        f.claude("cl-gone", "cli", &gone, "Finished branch", 100); f.claude("cl-alive", "cli", &alive, "Ongoing branch", 200); f.claude("cl-norepo", "cli", &no_repo, "Lost repository", 300);
        let list = || list_sessions_in(&f.root, 40, false, &SessionIndexes::default(), f.now);
        let s = list(); let g = |id: &str| s.iter().find(|x| x.id == id).unwrap();
        assert_eq!((g("cl-gone").cwd.as_deref(), g("cl-gone").project.as_deref(), g("cl-alive").cwd.as_deref(), g("cl-norepo").cwd.as_deref()), (Some(repo_s), Some("shop"), Some(alive.as_str()), Some(no_repo.as_str())));
        fs::remove_dir_all(&alive).unwrap();
        assert_eq!(list().iter().find(|x| x.id == "cl-alive").unwrap().cwd.as_deref(), Some(repo_s));
    }

    #[test]
    fn nocap_worktree_sessions_retain_the_renamed_project_after_deletion() {
        let f = Fixture::new();
        let repo = f.root.join(KOREAN_DIR);
        let checkout = repo.join(".nocap-worktrees/topic");
        let nested = checkout.join("src"); fs::create_dir_all(&nested).unwrap();
        let idx = SessionIndexes { codex: Arc::new(CodexIndex { by_rollout: HashMap::new(), threads: HashMap::new(), roots: parse_codex_project_roots(&format!("{}\tRenamed project", compose_hangul(repo.to_str().unwrap()))) }), ..Default::default() };
        for (id, cwd) in [("checkout", &checkout), ("nested", &nested)] { f.codex(id, json!({"id":id,"cwd":cwd}), "Work on topic", 100); assert_eq!(deleted_worktree_repo(cwd.to_str().unwrap()), None); }
        let s = list_sessions_in(&f.root, 10, false, &idx, f.now);
        assert!(s.len() == 2 && s.iter().all(|x| x.project.as_deref() == Some("Renamed project") && Path::new(x.cwd.as_deref().unwrap()).starts_with(&checkout)));
        fs::remove_dir(&nested).unwrap(); assert_eq!(deleted_worktree_repo(nested.to_str().unwrap()), None);
        fs::remove_dir(&checkout).unwrap();
        let rec = list_sessions_in(&f.root, 10, false, &idx, f.now);
        assert!(rec.len() == 2 && rec.iter().all(|x| x.cwd.as_deref() == repo.to_str() && x.project.as_deref() == Some("Renamed project")));
    }

    #[test]
    fn foreground_listing_survives_fifty_newer_workers_per_provider() {
        let f = Fixture::new();
        let exec = json!({"id":"w","source":"exec","originator":"codex_exec","thread_source":"user","cwd":"/work/shop"});
        let desk = json!({"source":"vscode","originator":"Codex Desktop","thread_source":"user","cwd":"/work/shop"});
        let mut ag = HashMap::new();
        for i in 0..50 {
            f.codex(&format!("exec-{i}"), exec.clone(), "Run the audit", 100 + i);
            f.claude(&format!("worker-{i}"), "sdk-cli", "/work/shop", "Reply with just OK", 100 + i);
            let id = format!("ag-sub-{i}");
            if i % 2 == 0 { f.ag(&id, "You are a review worker", 100 + i); } else { f.ag_cli(&id, "You are a review worker", 100 + i); }
            ag.insert(id, AntigravityMeta { is_background: true, ..Default::default() });
        }
        for i in 0..2 { f.codex(&format!("cx-chat-{i}"), desk.clone(), "Codex chat", 50_000 + i); f.claude(&format!("cl-chat-{i}"), "cli", "/work/shop", "Claude chat", 60_000 + i); }
        f.ag("ag-chat-0", "Antigravity Desktop chat", 70_000); f.ag_cli("ag-chat-1", "Antigravity CLI chat", 70_001);
        let idx = SessionIndexes { antigravity: Arc::new(ag), ..Default::default() };
        let s = list_sessions_in(&f.root, 40, false, &idx, f.now);
        assert_eq!(ids(&s), ["ag-chat-0", "ag-chat-1", "cl-chat-0", "cl-chat-1", "cx-chat-0", "cx-chat-1"]);
        assert!(s.iter().all(|x| !x.is_background_worker));
        for p in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] { assert_eq!(s.iter().filter(|x| x.provider == p).count(), 2); }
        let g = |id: &str| s.iter().find(|x| x.id == id).unwrap();
        assert!(g("ag-chat-1").cli_resumable && !g("ag-chat-0").cli_resumable);
        let mut small_p: Vec<_> = list_sessions_in(&f.root, 3, false, &idx, f.now).iter().map(|x| x.provider.as_str()).collect();
        small_p.sort(); assert_eq!(small_p, ["antigravity", "claude", "codex"]);
        assert!(list_sessions_in(&f.root, 40, true, &idx, f.now).iter().all(|x| x.provider == ProviderKind::Antigravity || x.is_background_worker));
    }

    #[test]
    fn antigravity_system_xml_is_boilerplate_and_stripped_mid_text() {
        for inj in [EPHEMERAL, "<EPHEMERAL_MESSAGE>\nRemember.\n</EPHEMERAL_MESSAGE>", "<USER_SETTINGS_CHANGE>\nmodel: g\n</USER_SETTINGS_CHANGE>", "<message sender=conv/task-7>Command exited with code 0</message>", "<message sender=\"0b6c1f0e\">Subagent finished</message>", "  <EPHEMERAL_MESSAGE>unterminated"] {
            assert!(is_boilerplate_user_text(inj) && strip_user_request_tags(inj).is_empty() && extract_content_text(&json!(inj), true).is_none());
            assert_eq!(extract_content_text(&json!(inj), false).as_deref(), Some(inj.trim()));
        }
        let cleaned = strip_user_request_tags(&format!("Ship it\n{EPHEMERAL}\nafter the tests pass\n<USER_SETTINGS_CHANGE>mode: plan</USER_SETTINGS_CHANGE>\n<message sender=conv/task-7>still running</message> today"));
        assert_eq!((clean_snippet(&cleaned, 80).as_str(), is_boilerplate_user_text(&cleaned)), ("Ship it after the tests pass today", false));
        assert_eq!(strip_user_request_tags(&format!("{EPHEMERAL}\n<USER_REQUEST>\nReal prompt\n</USER_REQUEST>")), "Real prompt");
        assert_eq!(extract_content_text(&json!([{"type":"text","text":EPHEMERAL},{"type":"text","text":"Real prompt"}]), true).as_deref(), Some("Real prompt"));
        for kept in ["message sender=me", "<message>hi</message>", "a < b"] { assert!(!is_boilerplate_user_text(kept) && strip_user_request_tags(kept) == kept); }
    }

    #[test]
    fn full_export_contains_every_message_and_leaves_the_detail_cache_capped() {
        let f = Fixture::new();
        let mut rows = Vec::new();
        for i in 0..100 {
            rows.push(json!({"type":"user","message":{"content":format!("question {i}")}}));
            for j in 0..4 {
                rows.push(json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":format!("{i}-{j}"),"name":"Bash","input":{"command":"pwd"}}]}}));
            }
        }
        let file = f.file(f.write(".claude/projects/demo/export.jsonl", &rows, 20));
        let idx = SessionIndexes::default();
        let normal = || file.detail(ProviderKind::Claude, "export", &idx).unwrap();
        assert_eq!(normal().messages.len(), 80);
        let export = file.full_detail(ProviderKind::Claude, "export", &idx).unwrap();
        assert_eq!((export.messages.len(), export.items.len()), (100, 100));
        assert_eq!(export.messages[0].text, "question 0");
        assert!(export.items.iter().all(|i| i.kind == chat_protocol::ChatItemKind::Message));
        assert_eq!(normal().messages.len(), 80);
        assert_eq!(normal().items.len(), 300);
        let prompt = [json!({"type":"response_item","payload":{"type":"message","role":"user","content":"go on"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"go on"}})];
        let tool = [json!({"type":"response_item","payload":{"type":"function_call","name":"shell","call_id":"c","arguments":"{}"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"ok"}})];
        let repeated = f.file(f.write(".codex/sessions/repeated.jsonl", &[prompt.clone(), tool, prompt].concat(), 20));
        assert_message_texts(&repeated.full_detail(ProviderKind::Codex, "", &idx).unwrap(), &["go on", "go on"]);
    }

    #[test]
    fn codex_viewed_image_resolves_only_the_matching_rollout_and_does_not_publish_bytes() {
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4().to_string();
        let rows = [
            json!({"type":"session_meta","payload":{"id":id,"cwd":"/project"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"Inspect the preview"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"tools-1",
                "input":"image((await tools.view_image({path})).image_url)"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"ImageView","id":"different",
                "path":"file:///project/%ED%95%9C%20folder/.capture/first%2520.jpg"}}}),
            json!({"type":"event_msg","payload":{"type":"token_count"}}),
            json!({"type":"turn_context","payload":{"cwd":"/project"}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"tools-1",
                "output":[{"type":"input_text","text":"preview"},{"type":"input_image","image_url":"data:image/jpeg;base64,/9j/AA=="}]}}),
        ];
        f.write(&format!(".codex/sessions/rollout-1-{id}.jsonl"), &rows, 1);
        let requested = "/project/\u{1112}\u{1161}\u{11ab} folder/.capture/first%20.jpg";
        CODEX_FIXTURE_HOME.set(Some(f.root.clone()));
        let valid = codex_viewed_image(&id, requested, Some("different"));
        let legacy = codex_viewed_image(&id, requested, None);
        let other = codex_viewed_image(&id, "/project/한 folder/.capture/first .jpg", None);
        let wrong_session = codex_viewed_image(&uuid::Uuid::new_v4().to_string(), requested, None);
        let detail = get_session_detail(ProviderKind::Codex, &id);
        CODEX_FIXTURE_HOME.set(None);
        assert_eq!(valid, Some(("image/jpeg".into(), vec![0xff, 0xd8, 0xff, 0])));
        assert_eq!(legacy, valid);
        assert_eq!((other, wrong_session), (None, None));
        let serialized = serde_json::to_string(&detail.unwrap()).unwrap();
        assert!(!serialized.contains("/9j/AA=="));
    }

    #[test]
    fn codex_viewed_image_rejects_unpaired_or_ambiguous_results() {
        let call = json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec",
            "input":"tools.view_image({path})","call_id":"call"}});
        let view = json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"ImageView","path":"file:///tmp/first.jpg","id":"view"}}});
        let output = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call",
            "output":[{"type":"input_image","image_url":"data:image/jpeg;base64,/9j/AA=="}]}});
        let scan = |rows: &[&Value]| {
            let data = rows.iter().map(|row| format!("{row}\n")).collect::<String>();
            scan_viewed_image(data.as_bytes(), "/tmp/first.jpg", None)
        };
        assert!(scan(&[&call, &view, &output]).is_some());
        assert!(scan(&[&view, &output]).is_none());
        assert!(scan(&[&call, &output]).is_none());
        assert!(scan(&[&call, &view, &view, &output]).is_none());
        assert!(scan(&[&call, &view, &output, &call, &view]).is_none());
        let boundary = json!({"type":"event_msg","payload":{"type":"task_complete"}});
        assert!(scan(&[&call, &view, &boundary, &output]).is_none());
        let mut unrelated = call.clone();
        unrelated["payload"]["input"] = json!("text('something else')");
        assert!(scan(&[&unrelated, &view, &output]).is_none());
        let mut changed = output.clone();
        changed["payload"]["call_id"] = json!("different");
        assert!(scan(&[&call, &view, &changed]).is_none());
        let mut multiple = output.clone();
        multiple["payload"]["output"].as_array_mut().unwrap().push(output["payload"]["output"][0].clone());
        assert!(scan(&[&call, &view, &multiple]).is_none());
        let mut invalid = output.clone();
        for url in ["data:image/jpeg;base64,***", "data:image/svg+xml;base64,QQ==", "https://example.org/first.jpg"] {
            invalid["payload"]["output"][0]["image_url"] = json!(url);
            assert!(scan(&[&call, &view, &invalid]).is_none());
        }
    }

    #[test]
    fn codex_viewed_image_matches_the_recorded_view_when_the_filename_is_reused() {
        let rows = |view: &str, call: &str, image: &str| [
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"tools.view_image({path})","call_id":call}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"ImageView","id":view,"path":"/tmp/shot.jpg"}}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":call,
                "output":[{"type":"input_image","image_url":format!("data:image/jpeg;base64,{image}")}]}}),
        ];
        let data = [rows("a", "first", "/9j/AA=="), rows("b", "second", "/9j/AQ==")].concat()
            .iter().map(|row| format!("{row}\n")).collect::<String>();
        let scan = |id| scan_viewed_image(data.as_bytes(), "/tmp/shot.jpg", id).map(|(_, bytes)| bytes);
        assert_eq!(scan(Some("a")), Some(vec![255, 216, 255, 0]));
        assert_eq!(scan(Some("b")), Some(vec![255, 216, 255, 1]));
        assert_eq!(scan(Some("first")), None);
        assert_eq!(scan(None), None);
    }

    #[test]
    fn codex_viewed_image_pairs_direct_calls_by_path_and_id_with_or_without_completion() {
        let call = json!({"type":"response_item","payload":{"type":"function_call","name":"view_image",
            "arguments":json!({"file_path":"file:///tmp/one%20two.jpg"}).to_string(),"call_id":"a"}});
        let view = json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"ImageView","path":"/tmp/one two.jpg","id":"a"}}});
        let output = json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"a",
            "output":[{"type":"input_image","image_url":"data:image/jpeg;base64,/9j/AA=="}]}});
        let scan = |rows: &[&Value]| {
            let data = rows.iter().map(|row| format!("{row}\n")).collect::<String>();
            scan_viewed_image(data.as_bytes(), "/tmp/one two.jpg", Some("a")).map(|(_, bytes)| bytes)
        };
        assert_eq!(scan(&[&call, &view, &output]), Some(vec![255, 216, 255, 0]));
        assert_eq!(scan(&[&call, &output]), Some(vec![255, 216, 255, 0]));
        assert_eq!(scan(&[&call, &output, &view]), Some(vec![255, 216, 255, 0]));
        assert_eq!(scan(&[&view, &call, &output]), Some(vec![255, 216, 255, 0]));
        let mut changed = call.clone();
        changed["payload"]["arguments"] = json!({"path":"/tmp/wrong.jpg"});
        assert!(scan(&[&changed, &view, &output]).is_none());
        let mut other = view.clone();
        other["payload"]["item"]["id"] = json!("b");
        assert!(scan(&[&call, &other, &output]).is_none());
        let mut wrong = output.clone();
        wrong["payload"]["call_id"] = json!("b");
        assert!(scan(&[&call, &view, &wrong]).is_none());
        wrong["payload"]["call_id"] = json!("a");
        wrong["payload"]["type"] = json!("custom_tool_call_output");
        assert!(scan(&[&call, &view, &wrong]).is_none());
    }

    #[test]
    fn saved_continuation_keeps_the_goal_and_latest_request_outside_the_detail_tail() {
        for replies in [79, 81] {
            let f = Fixture::new();
            let id = uuid::Uuid::new_v4().to_string();
            let user = |s: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":s}});
            let mut rows = vec![user("goal"), user("intermediate"), user("latest")];
            rows.extend((0..replies).map(|n| json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":format!("reply {n}")}})));
            f.write(&format!(".codex/sessions/rollout-1-{id}.jsonl"), &rows, 5);
            CODEX_FIXTURE_HOME.set(Some(f.root.clone()));
            let view = get_session_detail(ProviderKind::Codex, &id).unwrap();
            let prior = get_session_for_continuation(ProviderKind::Codex, &id).unwrap();
            CODEX_FIXTURE_HOME.set(None);
            assert_eq!(view.messages.len(), 80);
            assert_eq!(prior.messages.iter().filter(|m| m.role == "user").map(|m| m.text.as_str()).collect::<Vec<_>>(), ["goal", "latest"]);
        }
    }

    #[test]
    fn detail_cap_preserves_summary_from_earlier_turns() {
        let f = Fixture::new();
        let mut rows = vec![json!({"type":"USER_INPUT","content":"First question"}), json!({"type":"USER_INPUT","content":"Follow-up","created_at":f.time(90)})];
        for i in 0..81 { rows.push(json!({"type":"PLANNER_RESPONSE","content":format!("Reply {i}")})); }
        let path = f.write(PARENT, &rows, 10);
        for (mode, len, first) in [(ParseMessages::All, 83, "First question"), (ParseMessages::DetailCapped, 80, "Reply 1")] {
            let p = parse_antigravity_file("conv", &path, f.time(10).into(), mode, false).unwrap().unwrap();
            let s = &p.facts.base;
            assert_eq!((s.title.as_str(), s.last_user_message.as_deref(), s.last_assistant_message.as_deref(), s.updated_at, s.message_count, p.messages.len(), p.messages[0].text.as_str()), ("First question", Some("Follow-up"), Some("Reply 80"), f.time(90), 83, len, first));
        }
    }

    #[test]
    fn antigravity_archive_keeps_only_explicit_or_untagged_user_input() {
        let f = Fixture::new();
        let input = |src: Option<&str>, content: &str| { let mut r = json!({"type":"USER_INPUT","created_at":f.time(60),"content":content}); if let Some(s) = src { r["source"] = json!(s); } r };
        let path = f.write(PARENT, &[
            input(Some("SYSTEM_INJECTED"), "Background command finished"), input(Some("USER_EXPLICIT"), "Fix the build"),
            input(Some("USER_IMPLICIT"), "Auto-continue"), input(None, "Legacy prompt"), input(Some(""), "Empty source"),
            input(Some("USER_EXPLICIT"), "<message sender=conv/task-7>Command exited with code 0</message>"),
            input(None, EPHEMERAL), input(None, "<USER_SETTINGS_CHANGE>mode: plan</USER_SETTINGS_CHANGE>"),
            input(Some("USER_EXPLICIT"), &format!("Ship it\n{EPHEMERAL}")),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(30),"model":"gemini-4-neon-high","content":"Done. <EPHEMERAL_MESSAGE> stays in my own reply."}),
        ], 30);
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        for mode in [ParseMessages::All, ParseMessages::DetailCapped] {
            let p = parse_antigravity_file("conv", &path, mtime, mode, false).unwrap().unwrap();
            let bubbles: Vec<_> = p.messages.iter().map(|m| (m.role.as_str(), m.text.as_str())).collect();
            assert_eq!(bubbles, [("user", "Fix the build"), ("user", "Legacy prompt"), ("user", "Ship it"), ("assistant", "Done. <EPHEMERAL_MESSAGE> stays in my own reply.")]);
            assert_eq!((p.facts.base.title.as_str(), p.facts.base.last_user_message.as_deref(), p.facts.base.message_count), ("Fix the build", Some("Ship it"), 4));
        }
        let auto = f.write("brain/auto/.system_generated/logs/transcript.jsonl", &[input(Some("SYSTEM_INJECTED"), "Scheduled wakeup"), input(None, EPHEMERAL), json!({"type":"PLANNER_RESPONSE","created_at":f.time(30),"content":"Nothing to do."})], 30);
        assert!(parse_antigravity_file("auto", &auto, fs::metadata(&auto).unwrap().modified().unwrap(), ParseMessages::DetailCapped, false).unwrap().is_none());
    }

    #[test]
    fn antigravity_completed_response_and_notify_user_settle_immediately_with_rich_items() {
        let f = Fixture::new();
        // 1) Normal completed PLANNER_RESPONSE at age=0 settles immediately (no 15s active lag).
        let normal = f.write(PARENT, &[
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":f.time(10),"content":"Fix the bug"}),
            json!({
                "type":"PLANNER_RESPONSE","created_at":f.time(5),"thinking":"Inspecting file first",
                "tool_calls":[
                    {"name":"update_focus","args":{"focus":"Checking src/main.rs"}},
                    {"name":"update_steps","args":{"steps":[{"title":"Inspect","status":"done"},{"title":"Fix","status":"in_progress"}]}},
                    {"name":"run_command","args":{"CommandLine":"cargo test","toolSummary":"Run unit tests"}},
                    {"name":"edit_file","args":{"Path":"/repo/src/main.rs","Target":"let a = 1;","Replacement":"let a = 2;"}}
                ]
            }),
            json!({"type":"GENERIC","created_at":f.time(4),"status":"DONE","content":"ok"}),
            json!({"type":"GENERIC","created_at":f.time(4),"status":"DONE","content":"ok"}),
            json!({"type":"GENERIC","created_at":f.time(3),"status":"DONE","content":"test result: ok. 1 passed"}),
            json!({"type":"GENERIC","created_at":f.time(2),"status":"DONE","content":"Edited"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.now,"content":"Fixed! Please check."}),
        ], 0);
        let st = f.turn_state(ProviderKind::Antigravity, &normal);
        assert!(!st.is_live && st.turn_completed);
        let det = f.file(normal).detail(ProviderKind::Antigravity, "conv", &SessionIndexes::default()).unwrap();
        assert_eq!(det.summary.status, "recent");
        assert!(det.summary.turn_completed);
        assert!(det.revision > 0);
        assert_eq!(det.latest_plan.len(), 2);
        assert!(det.latest_plan.iter().all(|s| s.status == "completed"));
        assert!(det.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Reasoning && i.text.contains("Inspecting file")));
        assert!(det.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Command && i.command.as_deref() == Some("cargo test") && i.text.contains("1 passed")));
        assert!(det.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::FileChange && i.diff.as_deref().is_some_and(|d| d.contains("+let a = 2;"))));
        assert!(det.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Message && i.role == chat_protocol::ChatRole::Assistant && i.text == "Fixed! Please check."));

        // 2) Blocking notify_user + trailing GENERIC ack also extracts message and settles immediately.
        let notify = f.write("brain/notify/.system_generated/logs/transcript.jsonl", &[
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":f.time(5),"content":"Check status"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(1),"tool_calls":[{"name":"notify_user","args":{"BlockedOnUser":true,"Message":"확인해 보세요!"}}]}),
            json!({"type":"GENERIC","created_at":f.now,"status":"DONE","content":"User notified"}),
        ], 0);
        let nst = f.turn_state(ProviderKind::Antigravity, &notify);
        assert!(!nst.is_live && nst.turn_completed);
        let ndet = f.file(notify).detail(ProviderKind::Antigravity, "notify", &SessionIndexes::default()).unwrap();
        assert_eq!(ndet.messages.last().map(|m| m.text.as_str()), Some("확인해 보세요!"));
        assert!(ndet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Message && i.text == "확인해 보세요!"));
    }

    #[test]
    fn claude_detail_renders_boundaries_and_untyped_rows_among_bookkeeping() {
        let f = Fixture::new();
        let file = f.file(f.write(".claude/projects/demo/mixed.jsonl", &[
            json!({"type":"attachment","entrypoint":"cli"}),
            json!({"type":"user","message":{"content":"Fix it"}}),
            json!({"type":"progress","isSidechain":false}),
            json!({"type":"system","subtype":"compact_boundary"}),
            json!({"type":"user","attachment":"not an object","message":{"content":"Odd row"}}), // Non-object `attachment` still parses cleanly.
            json!({"type":"assistant","message":{"content":"Done","stop_reason":"end_turn"}}),
        ], 0));
        let det = file.detail(ProviderKind::Claude, "mixed", &SessionIndexes::default()).unwrap();
        let shown: Vec<_> = det.items.iter().map(|i| i.title.as_deref().unwrap_or(i.text.as_str())).collect();
        assert_eq!(shown, ["Fix it", "compact_boundary", "Odd row", "Done"]);
        assert_eq!(det.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["Fix it", "Odd row", "Done"]);
    }

    #[test]
    fn claude_ignores_synthetic_models_and_compact_summaries_and_honors_custom_titles() {
        let f = Fixture::new();
        let file = f.file(f.write(".claude/projects/demo/renamed.jsonl", &[
            json!({"type":"user","timestamp":f.time(90),"message":{"role":"user","content":"Ship the parser"}}),
            json!({"type":"assistant","timestamp":f.time(80),"message":{"role":"assistant","model":"claude-opus-5-5","content":"Working"}}),
            json!({"type":"custom-title","customTitle":"First name","sessionId":"renamed"}),
            json!({"type":"user","timestamp":f.time(70),"isCompactSummary":true,"message":{"role":"user","content":"This session is being continued from a previous conversation."}}),
            json!({"type":"assistant","timestamp":f.time(60),"message":{"role":"assistant","model":"<synthetic>","content":"API Error: 529"}}),
            json!({"type":"custom-title","customTitle":"  Parser   work ","sessionId":"renamed"}),
            json!({"type":"custom-title","customTitle":" "}),
        ], 60));
        for mode in [ParseMessages::SummaryOnly, ParseMessages::DetailCapped, ParseMessages::All] {
            let p = parse_claude_file(&file, mode, false).unwrap().unwrap();
            let s = &p.facts.base;
            assert_eq!((s.model.as_deref(), s.last_user_message.as_deref(), s.message_count, s.title.as_str()),
                (Some("claude-opus-5-5"), Some("Ship the parser"), 3, "Parser work"));
            assert!(p.messages.iter().all(|m| !m.text.contains("being continued") && m.model.as_deref() != Some("<synthetic>")));
        }
        let desktop = ClaudeDesktopMeta { desktop_session_id: "local_renamed".into(), title: Some("Desktop name".into()), is_archived: false, last_activity_at: 1, profile_dir: None, profile_owner: None };
        let idx = SessionIndexes { claude_desktop: Arc::new(HashMap::from([("renamed".to_owned(), desktop)])), ..Default::default() };
        assert_eq!(file.detail(ProviderKind::Claude, "renamed", &idx).unwrap().summary.title, "Desktop name");
        assert_eq!(file.detail(ProviderKind::Claude, "renamed", &SessionIndexes::default()).unwrap().summary.title, "Parser work");
    }

    #[test]
    fn claude_detail_nests_subagent_files_under_the_calls_that_started_them() {
        let f = Fixture::new();
        let call = |id: &str| json!({"type":"tool_use","id":id,"name":"Agent","input":{"description":id,"prompt":"Look around"}});
        let sub = |name: &str, content: Value| f.write(&format!(".claude/projects/demo/lead/subagents/agent-{name}.jsonl"), &[
            json!({"type":"user","isSidechain":true,"message":{"role":"user","content":"Look around"}}),
            json!({"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":content}}),
        ], 30);
        let meta = |name: &str, id: &str| f.write(&format!(".claude/projects/demo/lead/subagents/agent-{name}.meta.json"), &[json!({"agentType":"Explore","toolUseId":id})], 30);
        let file = f.file(f.write(".claude/projects/demo/lead.jsonl", &[
            json!({"type":"user","message":{"role":"user","content":"Go"}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[call("t1"), call("t2")]}}),
            json!({"type":"user","toolUseResult":{"agentId":"linked"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}),
            json!({"type":"assistant","message":{"role":"assistant","content":"All done","stop_reason":"end_turn"}}),
        ], 20));
        sub("linked", json!([{"type":"text","text":"Found it"}, {"type":"tool_use","id":"b1","name":"Bash","input":{"command":"pwd"}}]));
        sub("named", json!([call("n1")]));
        meta("named", "t2");
        sub("nested", json!("Deeper"));
        meta("nested", "n1");
        sub("stray", json!("Nobody started me"));
        let idx = SessionIndexes::default();
        let d = file.detail(ProviderKind::Claude, "lead", &idx).unwrap();
        let shown: Vec<_> = d.items.iter().map(|i| (i.parent_tool_use_id.as_deref(), i.tool_name.as_deref().unwrap_or(&i.text))).collect();
        assert_eq!(shown, [(None, "Go"), (None, "Agent"), (Some("t1"), "Found it"), (Some("t1"), "Bash"),
            (None, "Agent"), (Some("t2"), "Agent"), (Some("n1"), "Deeper"), (None, "All done")]);
        assert!(d.items.iter().all(|i| i.turn_id.as_deref() == Some("turn-1")));
        assert_eq!(d.items[3].status.as_deref(), Some("completed"), "a step does not outlive its agent");
        assert_eq!(d.items.iter().map(|i| &i.id).collect::<HashSet<_>>().len(), d.items.len());
        assert_eq!(d.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["Go", "All done"]);
        let handover = file.detail_with_requests(ProviderKind::Claude, "lead", &idx, true).unwrap();
        assert_eq!(handover.items.len(), 4);
    }

    #[test]
    fn archived_codex_chats_open_by_thread_or_file_name_after_active_ones() {
        let f = Fixture::new();
        let thread = uuid::Uuid::new_v4().to_string();
        let stem = format!("rollout-1-{thread}");
        let rows = [json!({"type":"session_meta","payload":{"id":thread,"source":"vscode"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"An old idea"}})];
        let archived = f.write(&format!(".codex/archived_sessions/{stem}.jsonl"), &rows, 50);
        let mut index = CodexIndex::default();
        let find = |id: &str, index: &CodexIndex| find_codex_file(&f.root, id, index).unwrap().path;
        for id in [&thread, &stem] { assert_eq!(find(id, &index), archived); }
        index.threads.insert(thread.clone(), CodexDesktopMeta { archived: true, rollout: Some(stem.clone()), ..Default::default() });
        assert_eq!(find(&thread, &index), archived);
        let active = f.write(&format!(".codex/sessions/2026/12/05/{stem}.jsonl"), &rows, 10);
        for id in [&thread, &stem] { assert_eq!(find(id, &index), active); }
        assert!(find_codex_file(&f.root, &uuid::Uuid::new_v4().to_string(), &index).is_none());
    }

    #[test]
    fn claude_and_codex_detail_extract_rich_steps_diffs_plans_and_agent_messages() {
        let f = Fixture::new();
        let cl = f.write(".claude/projects/demo/rich-cl.jsonl", &[
            json!({"type":"user","timestamp":f.time(10),"message":{"role":"user","content":"Patch main.rs"}}),
            json!({"type":"assistant","timestamp":f.time(8),"message":{"role":"assistant","stop_reason":"tool_use","content":[
                {"type":"thinking","thinking":"Checking diff"},
                {"type":"tool_use","id":"tu1","name":"TodoWrite","input":{"todos":[{"content":"Edit file","status":"in_progress"}]}},
                {"type":"tool_use","id":"tu2","name":"Bash","input":{"command":"cargo check","description":"Check build"}},
                {"type":"tool_use","id":"tu3","name":"Edit","input":{"file_path":"/repo/main.rs","old_string":"old","new_string":"new"}}
            ]}}),
            json!({"type":"user","timestamp":f.time(5),"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tu2","content":"Finished dev"},
                {"type":"tool_result","tool_use_id":"tu3","content":"Updated"}
            ]}}),
            json!({"type":"assistant","timestamp":f.time(2),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"All done."}]}}),
        ], 2);
        let cdet = f.file(cl).detail(ProviderKind::Claude, "rich-cl", &SessionIndexes::default()).unwrap();
        assert!(cdet.summary.turn_completed && cdet.summary.status != "active");
        assert!(cdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Reasoning && i.text == "Checking diff"));
        assert!(cdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Command && i.command.as_deref() == Some("cargo check") && i.text == "Finished dev"));
        assert!(cdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::FileChange && i.diff.as_deref().is_some_and(|d| d.contains("+new"))));
        assert_eq!(cdet.latest_plan.first().map(|s| s.status.as_str()), Some("completed"));

        let cx = f.write(".codex/sessions/2026/12/11/rich-cx.jsonl", &[
            json!({"type":"session_meta","payload":{"id":"cx-1","cwd":"/repo"}}),
            json!({"type":"event_msg","timestamp":f.time(10),"payload":{"type":"user_message","message":"Apply patch"}}),
            json!({"type":"response_item","timestamp":f.time(8),"payload":{"type":"reasoning","summary":[{"text":"Planning patch"}]}}),
            json!({"type":"response_item","timestamp":f.time(7),"payload":{"type":"custom_tool_call","call_id":"c1","name":"apply_patch","input":"*** Begin Patch\n*** Update File: src/app.rs\n@@\n-before\n+after\n*** End Patch"}}),
            json!({"type":"response_item","timestamp":f.time(6),"payload":{"type":"custom_tool_call_output","call_id":"c1","output":"Success"}}),
            json!({"type":"event_msg","timestamp":f.time(2),"payload":{"type":"agent_message","phase":"final_answer","message":"Patched src/app.rs."}}),
        ], 2);
        let xdet = f.file(cx).detail(ProviderKind::Codex, "rich-cx", &SessionIndexes::default()).unwrap();
        assert!(xdet.summary.turn_completed && xdet.summary.status != "active");
        assert_eq!(xdet.messages.last().map(|m| m.text.as_str()), Some("Patched src/app.rs."));
        assert!(xdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Reasoning && i.text == "Planning patch"));
        assert!(xdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::FileChange && i.diff.as_deref().is_some_and(|d| d.contains("+++ src/app.rs") && d.contains("+after"))));
        assert!(xdet.items.iter().any(|i| i.kind == chat_protocol::ChatItemKind::Message && i.text == "Patched src/app.rs."));
    }

    #[test]
    fn search_scope_limits_fields_before_scoring() {
        use SessionSearchScope::*;
        let hit = |scope, q| match_search_corpus(scope, q, "alpha title", Some("alpha project"),
            Some("/work/alpha"), &["alpha prompt".into()], &["alpha response".into()]);
        for (scope, role) in [(All, "user"), (Overview, "title"), (Title, "title"), (Project, "project"),
            (User, "user"), (Assistant, "assistant")] {
            assert_eq!(hit(scope, "alpha").unwrap().match_role, role);
        }
        assert!(hit(Overview, "prompt").is_none());
        assert!(hit(Title, "project").is_none());
        assert!(hit(Project, "title").is_none());
        assert!(hit(Project, "/work").is_some());
        assert!(hit(User, "response").is_none());
        assert!(hit(Assistant, "prompt").is_none());
    }

    #[test]
    fn search_corpus_ranks_user_prompts_first_handles_hangul_and_snippets() {
        // NFD Hangul "프롬프트" vs NFC "프롬프트" + multi-term across turns + UTF-8 snippet safety
        let nfd_prompt = "이거 무선 디버깅 열어놓았는데 그건 안돼 해봐";
        let m = match_search_corpus(SessionSearchScope::All,
            "무선 디버깅",
            "Unrelated Title",
            Some("nocap"),
            Some("/repo/nocap"),
            &[nfd_prompt.to_owned()],
            &["assistant text".to_owned()],
        ).expect("should match NFD Hangul user prompt");
        assert_eq!(m.match_role, "user");
        assert!(m.score >= 130);
        assert!(m.match_snippet.contains("무선 디버깅"));

        // User prompt outranks assistant-only match on the same query
        let user_hit = match_search_corpus(SessionSearchScope::All,
            "세로 바",
            "Chat A",
            None,
            None,
            &["쿼터를 세로 바로 바꿔줘".to_owned()],
            &["완료했습니다.".to_owned()],
        ).unwrap();
        let asst_hit = match_search_corpus(SessionSearchScope::All,
            "세로 바",
            "Chat B",
            None,
            None,
            &["디자인 고쳐줘".to_owned()],
            &["세로 바 레이아웃으로 바꿨습니다.".to_owned()],
        ).unwrap();
        assert_eq!(user_hit.match_role, "user");
        assert_eq!(asst_hit.match_role, "assistant");
        assert!(user_hit.score > asst_hit.score);

        // Long Korean + emoji snippet never panics on char boundaries
        let long = format!("{} 핵심키워드 {}", "가나다라마바사🔥".repeat(20), "아자차카타파하".repeat(20));
        let clipped = match_search_corpus(SessionSearchScope::All, "핵심키워드", "Long", None, None, &[long], &[]).unwrap();
        assert!(clipped.match_snippet.contains("핵심키워드"));
        assert!(clipped.match_snippet.starts_with('…'));
        assert!(clipped.match_snippet.ends_with('…'));
    }

    #[test]
    fn search_compact_phrases_handle_spacing_in_both_directions_and_single_chars() {
        for (query, prompt) in [
            ("세로바", "가로로 바가 아니라 세로 바를"),
            ("세로 바", "세로바"),
            ("무선디버깅", "무선 디버깅"),
            ("샘플폴더", KOREAN_DIR),
            ("샘플 폴더", "샘플폴더"),
            ("DebugMode", "debug\u{2003}\tMODE"),
            ("a b", "AB"),
        ] {
            let m = match_search_corpus(SessionSearchScope::All, query, "", None, None, &[prompt.into()], &[])
                .unwrap_or_else(|| panic!("missed {query} in {prompt}"));
            assert_eq!((m.match_role, m.score, m.match_count), ("user", 123, 1));
        }
        for query in ["봇", "바", "a"] {
            let m = match_search_corpus(SessionSearchScope::All, query, "", None, None, &["봇 세로 바 A".into()], &[]).unwrap();
            assert_eq!((m.match_role, m.score), ("user", 131));
        }
        assert!(match_search_corpus(SessionSearchScope::All, " \t ", "test", None, None, &[], &[]).is_none());
        assert!(match_search_corpus(SessionSearchScope::All, "x", "", None, None, &["a b".into()], &[]).is_none());
    }

    #[test]
    fn search_compact_snippets_follow_the_phrase_after_lowercase_expansion() {
        let prefix = format!("바 {}", "İ 🔥".repeat(100));
        for (query, target) in [("세로바", "세로 바"), ("세로 바", "세로바"), ("İ🔥", "İ 🔥")] {
            let prefix = if query == "İ🔥" { "İ💡 ".repeat(100) } else { prefix.clone() };
            let prompt = format!("{prefix}{target}{}", "끝".repeat(250));
            let m = match_search_corpus(SessionSearchScope::All, query, "", None, None, &[prompt], &[]).unwrap();
            let snippet = m.match_snippet;
            assert!(snippet.starts_with('…') && snippet.ends_with('…'));
            assert_eq!(snippet.chars().count(), 142);
            let before = snippet.split_once(target).unwrap().0.chars().count();
            assert!((65..=72).contains(&before), "match at {before}");
        }
    }

    #[test]
    fn search_compact_scoring_keeps_phrase_and_term_precedence() {
        let user = |prompts: &[&str]| {
            let prompts = prompts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
            match_search_corpus(SessionSearchScope::All, "세로 바", "", None, None, &prompts, &[]).unwrap()
        };
        assert_eq!(user(&["세로 바", "세로바"]).score, 132);
        assert_eq!(user(&["세로바", "바 또는 세로"]).score, 124);
        assert_eq!(user(&["바 또는 세로"]).score, 111);
        assert_eq!(user(&["세로", "바"]).score, 97);
        let title = match_search_corpus(SessionSearchScope::All, "세로바", "세로 바", None, None, &[], &[]).unwrap();
        assert_eq!((title.match_role, title.score), ("title", 83));
        let assistant = match_search_corpus(SessionSearchScope::All, "세로바", "", None, None, &[], &["세로 바".into()]).unwrap();
        assert_eq!((assistant.match_role, assistant.score), ("assistant", 67));
        for (project, cwd) in [(Some("세로 바"), None), (Some("other"), Some("/세로 바/app"))] {
            let m = match_search_corpus(SessionSearchScope::All, "세로바", "", project, cwd, &[], &[]).unwrap();
            assert_eq!((m.match_role, m.score), ("project", 42));
            assert!(m.match_snippet.contains("세로 바"));
        }
        let mixed = match_search_corpus(SessionSearchScope::All, "alpha beta", "beta", None, None, &["alpha".into()], &[]).unwrap();
        assert_eq!((mixed.match_role, mixed.score), ("user", 59));
        assert!(match_search_corpus(SessionSearchScope::All, "alpha beta", "", None, None, &["alpha".into()], &[]).is_none());
    }

    #[test]
    fn search_evictions_track_actual_clipping_and_drops_by_role() {
        let mut acc = SearchCorpusAcc::new(false);
        acc.push(true, &"한".repeat(1200));
        acc.push(true, &format!("a{}b", " ".repeat(1300)));
        acc.push(false, &"a".repeat(500));
        let corpus = acc.finish();
        assert!(!corpus.user_evicted && corpus.assistant_evicted);
        assert_eq!(corpus.user_prompts[0].chars().count(), 1200);
        assert_eq!(corpus.user_prompts[1], "a b");

        let mut merged = MessageAcc::new(ParseMessages::SummaryOnly);
        for _ in 0..2 { merged.push(false, "a".repeat(250), None, None, true); }
        let corpus = merged.corpus.finish();
        assert!(!corpus.user_evicted && corpus.assistant_evicted);

        let mut acc = SearchCorpusAcc::new(false);
        for i in 0..88 { acc.push(true, &format!("prompt {i}")); }
        assert!(!acc.user_evicted);
        acc.push(true, "prompt 88");
        let corpus = acc.finish();
        assert!(corpus.user_evicted && !corpus.assistant_evicted);
        assert_eq!(corpus.user_prompts.len(), 88);
        assert_eq!(corpus.user_prompts[23], "prompt 23");
        assert_eq!(corpus.user_prompts[24], "prompt 25");

        let mut acc = SearchCorpusAcc::new(false);
        for i in 0..=SUMMARY_ASSISTANT_TAIL_KEEP { acc.push(false, &format!("reply {i}")); }
        assert!(acc.assistant_evicted && !acc.user_evicted);
        acc.push(true, &"x".repeat(1201));
        assert!(acc.user_evicted);
    }

    #[test]
    fn search_skips_deep_reads_for_strong_hits_and_reuses_only_the_current_file_version() {
        let f = Fixture::new();
        let provider = Some(ProviderKind::Claude);
        let path = ".claude/projects/demo/cache-search.jsonl";
        let write = |target: &str| f.file(f.write(path, &[
            json!({"type":"user","message":{"content":"무선 디버깅"}}),
            json!({"type":"assistant","message":{"content":format!("{} {target}", "a".repeat(500))}}),
        ], 100));
        let file = write("deep target");
        for q in ["무선 디버깅", "무선디버깅"] {
            assert_eq!(f.search(q, provider, 10)[0].match_role, "user");
            assert!(cache_entry(&file).full_search.get().is_none());
        }
        assert_eq!(f.search("deeptarget", provider, 10)[0].match_role, "assistant");
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(f.search("deep target", provider, 10).len(), 1);
        assert_eq!(TRANSCRIPT_OPENS.get(), before);
        let replacement = write("a new keyword");
        assert!(f.search("deep target", provider, 10).is_empty());
        assert_eq!(f.search("newkeyword", provider, 10).len(), 1);
        assert!(cache_entry(&replacement).full_search.get().is_some());
        let detailed = write("detail already loaded");
        detailed.detail(ProviderKind::Claude, "cache-search", &SessionIndexes::default()).unwrap();
        assert_eq!(f.search("alreadyloaded", provider, 10)[0].match_role, "assistant");
        assert!(cache_entry(&detailed).full_search.get().is_none());
    }

    #[test]
    fn deep_search_keeps_long_and_middle_messages_even_after_opening_detail() {
        for (provider, path) in [
            (ProviderKind::Claude, ".claude/projects/demo/deep.jsonl"),
            (ProviderKind::Antigravity, ".gemini/antigravity/brain/deep/.system_generated/logs/transcript.jsonl"),
        ] {
            for opened in [false, true] {
                let f = Fixture::new();
                let mut rows = Vec::new();
                for i in 0..FULL_USER_HEAD_KEEP + FULL_USER_TAIL_KEEP + 1 {
                    let prompt = if i == FULL_USER_HEAD_KEEP { "가운데 질문".to_owned() } else { format!("turn {i}") };
                    rows.push(if provider == ProviderKind::Claude {
                        json!({"type":"user","message":{"content":prompt}})
                    } else {
                        json!({"type":"USER_INPUT","content":prompt})
                    });
                }
                let reply = "x".repeat(CORPUS_FULL_ASSISTANT_CHARS);
                if provider == ProviderKind::Claude {
                    rows.push(json!({"type":"assistant","message":{"content":reply}}));
                    rows.push(json!({"type":"assistant","message":{"content":"긴  답변끝"}}));
                } else {
                    rows.push(json!({"type":"PLANNER_RESPONSE","content":format!("{reply} 긴답변끝")}));
                }
                let file = f.file(f.write(path, &rows, 1));
                if opened { file.detail(provider, "deep", &SessionIndexes::default()).unwrap(); }
                assert_eq!(f.search("가운데질문", Some(provider), 1)[0].match_role, "user");
                assert_eq!(f.search("긴답변끝", Some(provider), 1)[0].match_role, "assistant");
            }
        }
    }

    #[test]
    fn search_prioritizes_missing_user_prompts_over_newer_clipped_replies() {
        let f = Fixture::new();
        let cx = ProviderKind::Codex;
        let user = |s: &str| json!({"type":"event_msg","payload":{"type":"user_message","message":s}});
        let reply = |s: &str| json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":s}});
        let noise = [user("Regular question"), reply(&format!("{} 세로 바", "a".repeat(550)))];
        for i in 0..70 {
            f.write(&format!(".codex/sessions/noise-{i}.jsonl"), &noise, 2 * i);
        }
        // 25 newer sessions precede this file. The target lies outside both summary slices.
        let large = f.file(f.write(".codex/sessions/large.jsonl", &[
            user("Opening question"), json!({"padding":"x".repeat(270_000)}),
            user("세로 바"), json!({"padding":"y".repeat(3 * 1024 * 1024)}), user("Last question"),
        ], 49));
        assert!(large.summary_truncated_for_search(cx));
        let clipped = f.file(f.write(".codex/sessions/clipped.jsonl", &[
            user(&format!("{} 세로 바", "x".repeat(1300))),
        ], 150));
        let search = || f.search("세로바", Some(cx), 100);
        let hits = search();
        assert_eq!(hits.iter().filter(|h| h.match_role == "user").map(|h| h.summary.id.as_str()).collect::<Vec<_>>(),
            ["large", "clipped"]);
        assert_eq!(hits.len(), 64);
        assert_eq!(hits.iter().filter(|h| h.match_role == "assistant").count(), 62);
        for file in [&large, &clipped] {
            assert!(cache_entry(file).full_search.get().is_some());
        }
        // Only the remaining assistant-only candidates need to be opened on the next search.
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(search().len(), 72);
        assert_eq!(TRANSCRIPT_OPENS.get() - before, 8);
        assert_eq!(search().len(), 72);
        assert_eq!(TRANSCRIPT_OPENS.get() - before, 8);
    }

    #[test]
    fn search_finds_a_truncated_transcript_with_its_only_prompt_in_the_middle() {
        let f = Fixture::new();
        f.write(".claude/projects/demo/middle.jsonl", &[
            json!({"padding":"x".repeat(270_000)}),
            json!({"type":"user","message":{"content":"봇 설정"}}),
            json!({"padding":"y".repeat(3 * 1024 * 1024)}),
        ], 100);
        let list = || list_sessions_in(&f.root, 10, false, &SessionIndexes::default(), f.now);
        assert_eq!(ids(&list()), ["middle"]);
        let opens = TRANSCRIPT_OPENS.get();
        assert_eq!(ids(&list()), ["middle"]);
        assert_eq!(TRANSCRIPT_OPENS.get(), opens);
        let search = || f.search("봇", Some(ProviderKind::Claude), 5);
        let hits = search();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].summary.id.as_str(), hits[0].match_role.as_str()), ("middle", "user"));
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(search().len(), 1);
        assert_eq!(TRANSCRIPT_OPENS.get(), before);
    }

    #[test]
    fn workers_do_not_consume_foreground_slots_or_reopen_on_the_second_list() {
        let f = Fixture::new();
        for i in 0..700 {
            f.codex(&format!("exec-{i}"), json!({"source":"exec"}), "agent", i);
            f.claude(&format!("sdk-{i}"), "sdk-cli", "/fixture", "agent", i);
        }
        f.codex("mine-cx", json!({"id":"mine"}), "blue tulips", 800);
        f.claude("mine-cl", "cli", "/fixture", "blue tulips", 801);
        let list = |agents| list_sessions_in(&f.root, 12, agents, &SessionIndexes::default(), f.now);
        assert_eq!(ids(&list(false)), ["mine-cl", "mine-cx"]);
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(ids(&list(false)), ["mine-cl", "mine-cx"]);
        assert_eq!(TRANSCRIPT_OPENS.get(), before);
        let agents = list(true);
        assert_eq!(agents.len(), 12);
        assert!(agents.iter().all(|s| s.is_background_worker));
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(ids(&list(true)), ids(&agents));
        assert_eq!(TRANSCRIPT_OPENS.get(), before);
        // Exceed both of the old search limits as well.
        for i in 700..1001 {
            f.codex(&format!("exec-{i}"), json!({"source":"exec"}), "agent", 1);
            f.claude(&format!("sdk-{i}"), "sdk-cli", "/fixture", "agent", 1);
        }
        assert_eq!(f.search("blue tulips", None, 10).len(), 2);
    }

    #[test]
    fn cached_sdk_fact_does_not_hide_a_run_started_by_nocap() {
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4().to_string();
        f.claude(&id, "sdk-cli", "/fixture", "tracked", 100);
        let list = || list_sessions_in(&f.root, 10, false, &SessionIndexes::default(), f.now);
        assert!(list().is_empty());
        let key = tracker_key(ProviderKind::Claude, &id);
        let run = with_tracker(|t| t.begin(&key));
        let active = list();
        with_tracker(|t| t.settle(&key, run, None));
        assert_eq!(ids(&active), [id.as_str()]);
        assert!(list().is_empty());
    }

    #[test]
    fn search_reaches_older_sessions_beyond_all_three_listing_limits() {
        let f = Fixture::new();
        for i in 0..600usize {
            f.codex(&format!("worker-{i}"), json!({"source":"exec"}), "noise", i as i64);
        }
        for i in 0..400usize {
            f.claude(&format!("recent-{i}"), "cli", "/fixture", "noise", i as i64);
        }
        for i in 0..200usize {
            f.ag(&format!("recent-{i}"), "noise", i as i64);
        }
        f.codex("older-cx", json!({"id":"cx"}), "샘플 폴더", 1001);
        f.claude("older-cl", "cli", "/fixture", "샘플폴더", 1002);
        f.ag("older-ag", KOREAN_DIR, 1003);
        let search = || f.search("샘플폴더", None, 10).into_iter().map(|h| h.summary.id).collect::<Vec<_>>();
        assert_eq!(search(), ["older-cl", "older-cx", "older-ag"]);
        let before = TRANSCRIPT_OPENS.get();
        assert_eq!(search(), ["older-cl", "older-cx", "older-ag"]);
        assert_eq!(TRANSCRIPT_OPENS.get(), before);
    }

    #[test]
    fn search_keeps_ranked_candidates_per_provider_before_the_live_merge() {
        let f = Fixture::new();
        for i in 0..181 {
            f.claude(&format!("claude-{i}"), "cli", "/fixture", "봇", i);
        }
        f.ag("ag-older", "봇", 200);
        f.codex("cx-older", json!({"id":"cx-older"}), "봇", 201);
        let hits = f.search("봇", None, 180);
        assert_eq!(hits.len(), 182);
        assert_eq!(hits[0].summary.id, "claude-0");
        assert_eq!(hits[179].summary.id, "claude-179");
        assert_eq!(hits[180].summary.id, "ag-older");
        assert_eq!(hits[181].summary.id, "cx-older");
    }

    #[test]
    fn search_sessions_in_finds_follow_up_user_prompts_not_in_title_or_last_message() {
        let f = Fixture::new();
        f.write(".codex/sessions/2026/12/12/search-cx.jsonl", &[
            json!({"type":"session_meta","payload":{"id":"cx-search-1","cwd":"/repo/app"}}),
            json!({"type":"event_msg","timestamp":f.time(30),"payload":{"type":"user_message","message":"First title prompt about build"}}),
            json!({"type":"event_msg","timestamp":f.time(25),"payload":{"type":"agent_message","phase":"final_answer","message":"Build fixed."}}),
            json!({"type":"event_msg","timestamp":f.time(20),"payload":{"type":"user_message","message":"중간에 물어본 텔레그램 봇 페어링 오류 고쳐줘"}}),
            json!({"type":"event_msg","timestamp":f.time(15),"payload":{"type":"agent_message","phase":"final_answer","message":"Fixed telegram webhook."}}),
            json!({"type":"event_msg","timestamp":f.time(10),"payload":{"type":"user_message","message":"고마워 끝"}}),
            json!({"type":"event_msg","timestamp":f.time(5),"payload":{"type":"agent_message","phase":"final_answer","message":"언제든지요!"}}),
        ], 5);

        let hits = f.search("텔레그램 페어링", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].summary.id, "search-cx");
        assert_eq!(hits[0].match_role, "user");
        assert!(hits[0].match_snippet.contains("텔레그램 봇 페어링"));

        // Assistant content is also searchable
        let asst = f.search("telegram webhook", None, 10);
        assert_eq!(asst.len(), 1);
        assert_eq!(asst[0].match_role, "assistant");

        // Prompt #25 falls just beyond the summary head and out of its rolling tail.
        let mut many_rows = vec![json!({"type":"session_meta","payload":{"id":"cx-many-1","cwd":"/repo/app"}})];
        for i in 1..=100 {
            let msg = if i == 25 { "스물다섯번째 비밀키워드 프롬프트".to_owned() } else { format!("prompt turn number {i}") };
            many_rows.push(json!({"type":"event_msg","timestamp":f.time((100 - i) as i64),"payload":{"type":"user_message","message":msg}}));
        }
        f.write(".codex/sessions/2026/12/12/many-cx.jsonl", &many_rows, 2);
        let evicted_hit = f.search("스물다섯번째 비밀키워드", None, 10);
        assert_eq!(evicted_hit.len(), 1);
        assert_eq!(evicted_hit[0].summary.id, "many-cx");
        assert_eq!(evicted_hit[0].match_role, "user");

        // Regression: non-ASCII Antigravity folder ID never panics on UTF-8 byte boundary
        f.write(".gemini/antigravity/brain/가나다라마/.system_generated/logs/transcript.jsonl", &[
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":f.time(5),"content":"한글폴더 검색테스트"}),
        ], 5);
        let ag_hit = f.search("한글폴더", Some(ProviderKind::Antigravity), 10);
        assert_eq!(ag_hit.len(), 1);
        assert_eq!(ag_hit[0].match_role, "user");
    }

    #[test]
    fn lossy_line_scanner_and_turn_tail_handle_crlf_skip_bounds_and_invalid_utf8() {
        let mut lines = Vec::new();
        for_each_lossy_line(b"partial-head\r\nfirst\r\n\r\nsecond\n\xffbad\npartial-tail", true, true, |l| {
            lines.push(l.to_owned());
        });
        assert_eq!(lines, vec!["first", "second", "\u{fffd}bad"]);

        let mut no_nl = Vec::new();
        for_each_lossy_line(b"single_without_newline", true, false, |l| no_nl.push(l.to_owned()));
        assert!(no_nl.is_empty());

        assert_eq!(slice_turn_tail(b"partial\nkept-1\nkept-2\n", TURN_TAIL_BYTES as u64 + 64), "kept-1\nkept-2\n");
        assert_eq!(slice_turn_tail(b"no-newline-anywhere", TURN_TAIL_BYTES as u64 + 64), "");
    }

    #[test]
    fn turn_tail_keeps_a_first_record_that_starts_exactly_at_the_window() {
        let f = Fixture::new();
        let path = f.root.join("edges.jsonl");
        // The first size is read in one go. The second takes the summary's two windows and the streaming full scan.
        for len in [2 * TURN_TAIL_BYTES, 5 * TURN_TAIL_BYTES] {
            // Where the record starts, counted from the first byte of the window.
            for (offset, kept) in [(1, true), (0, true), (-1, false)] {
                let start = (len - TURN_TAIL_BYTES).checked_add_signed(offset).unwrap();
                let mut text = vec![b'x'; len];
                text[0] = 0xff;
                text[start - 1..start + 6].copy_from_slice(b"\nfirst\n");
                text[len - 6..].copy_from_slice(b"\nlast\n");
                fs::write(&path, &text).unwrap();
                let expected = &text[if kept { start } else { start + 6 }..];
                let scan = |full| {
                    let mut initials = String::new();
                    let tail = scan_transcript(&path, full, 1024, 2 * TURN_TAIL_BYTES, true, |_| true, |l| initials.extend(l.chars().next())).unwrap().unwrap();
                    (initials, tail)
                };
                let (all, full) = scan(true);
                assert_eq!(all, "\u{fffd}fxl", "every line of {len} bytes");
                for (reader, tail) in [("tail", read_turn_tail(open_transcript(&path).unwrap(), len as u64).unwrap()), ("summary", scan(false).1), ("full", full)] {
                    assert!(tail.as_bytes() == expected, "{reader} read of {len} bytes, record at {offset}");
                }
            }
        }
    }

    #[test]
    fn summary_windows_deliver_every_line_they_hold_whole_exactly_once() {
        let f = Fixture::new();
        let path = f.root.join("windows.jsonl");
        fs::write(&path, b"a1\nb\xff\nc3\nd4\ne5\nf6\n").unwrap();
        for (head, tail) in (0..18).flat_map(|head| (0..18 - head).map(move |tail| (head, tail))) {
            let mut lines = Vec::new();
            scan_transcript(&path, false, head, tail, false, |_| true, |l| lines.push(l.to_owned())).unwrap();
            // Line `i` spans bytes `3i..3i + 2`, with its newline after that.
            let expected: Vec<_> = ["a1", "b\u{fffd}", "c3", "d4", "e5", "f6"].into_iter().enumerate()
                .filter(|(i, _)| 3 * i + 2 <= head || 3 * i >= 18 - tail).map(|(_, l)| l).collect();
            assert_eq!(lines, expected, "head {head}, tail {tail}");
        }
    }

    #[test]
    fn claude_detail_skips_synthetic_api_errors_in_messages_and_renders_terminal_system_errors() {
        let f = Fixture::new();
        let file = f.file(f.write(".claude/projects/demo/err-banner.jsonl", &[
            json!({"type":"user","timestamp":f.time(60),"message":{"role":"user","content":"Summarize changes"}}),
            json!({"type":"assistant","timestamp":f.time(50),"message":{"role":"assistant","model":"claude-sonnet-5-6","content":"Real summary reply."}}),
            json!({"type":"assistant","timestamp":f.time(40),"isApiErrorMessage":true,"error":"rate_limit","message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"You've hit your limit"}]}}),
            json!({"type":"system","timestamp":f.time(35),"subtype":"api_error","level":"error","retryInMs":500,"retryAttempt":1,"maxRetries":2,"error":"Retrying 529"}),
            json!({"type":"system","timestamp":f.time(30),"subtype":"api_error","level":"error","error":"Overloaded 529"}),
        ], 30));
        let det = file.detail(ProviderKind::Claude, "err-banner", &SessionIndexes::default()).unwrap();
        assert_eq!(det.summary.last_assistant_message.as_deref(), Some("Real summary reply."));
        assert_eq!(det.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["Summarize changes", "Real summary reply."]);
        let errors: Vec<_> = det.items.iter()
            .filter(|i| i.kind == chat_protocol::ChatItemKind::Error)
            .map(|i| (i.role, i.title.as_deref(), i.status.as_deref(), i.text.as_str()))
            .collect();
        assert_eq!(errors, [
            (chat_protocol::ChatRole::System, Some("rate_limit"), Some("failed"), "You've hit your limit"),
            (chat_protocol::ChatRole::System, Some("api_error"), Some("failed"), "Overloaded 529"),
        ]);
    }

    #[test]
    fn antigravity_top_level_brain_markdown_artifacts_render_chronologically_and_invalidate_detail() {
        let f = Fixture::new();
        let id = uuid::Uuid::new_v4().to_string();
        let rel = format!(".gemini/antigravity/brain/{id}/{ANTIGRAVITY_TRANSCRIPT}");
        let path = f.write(&rel, &[
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":f.time(90),"content":"Plan the feature"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(70),"content":"Drafted the plan."}),
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":f.time(50),"content":"Implement and verify"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(40),"tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test"}}]}),
            json!({"type":"GENERIC","created_at":f.time(35),"status":"DONE","content":"ok"}),
            json!({"type":"PLANNER_RESPONSE","created_at":f.time(10),"content":"All green!"}),
        ], 10);
        let brain = path.ancestors().nth(3).unwrap();
        let write_md = |sub: &str, body: &str, age: i64| {
            use std::io::Write;
            let p = brain.join(sub);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let mut mf = File::create(&p).unwrap();
            mf.write_all(body.as_bytes()).unwrap();
            mf.set_modified(f.time(age).into()).unwrap();
            p
        };
        let plan_path = write_md("implementation_plan.md", "# Plan\nStep 1", 75);
        let task_path = write_md("task.md", "- [x] Ship v1", 30);
        let walk_path = write_md("walkthrough.md", &format!("# Walkthrough\n{}", "가".repeat(32_050)), 30);
        // Excluded entries: dotfiles, metadata/resolved sidecars, subdirectories.
        write_md(".hidden.md", "secret", 25);
        write_md("task.md.metadata.json", "{\"summary\":\"meta\"}", 25);
        write_md("task.md.resolved", "old", 25);
        write_md("task.md.resolved.0", "older", 25);
        write_md("scratch/notes.md", "scratch", 25);
        write_md(".system_generated/internal.md", "internal", 25);
        #[cfg(unix)]
        {
            let outside = f.root.join("outside.md");
            fs::write(&outside, "outside").unwrap();
            std::os::unix::fs::symlink(&outside, brain.join("linked.md")).unwrap();
        }

        // SummaryOnly performs zero artifact assembly.
        let sum_only = parse_antigravity_file(&id, &path, f.time(10).into(), ParseMessages::SummaryOnly, false).unwrap().unwrap();
        assert!(sum_only.items.is_empty());

        let file = f.file(path.clone());
        let idx = SessionIndexes::default();
        let stamp_before = file.watch_stamp(false);
        let det = file.detail(ProviderKind::Antigravity, &id, &idx).unwrap();
        let layout: Vec<_> = det.items.iter()
            .map(|i| (i.turn_id.as_deref(), i.kind, i.title.as_deref()))
            .collect();
        assert_eq!(layout, [
            (Some("turn-1"), chat_protocol::ChatItemKind::Message, None),
            (Some("turn-1"), chat_protocol::ChatItemKind::Artifact, Some("implementation_plan.md")),
            (Some("turn-1"), chat_protocol::ChatItemKind::Message, None),
            (Some("turn-2"), chat_protocol::ChatItemKind::Message, None),
            (Some("turn-2"), chat_protocol::ChatItemKind::Command, Some("run_command")),
            (Some("turn-2"), chat_protocol::ChatItemKind::Artifact, Some("task.md")),
            (Some("turn-2"), chat_protocol::ChatItemKind::Artifact, Some("walkthrough.md")),
            (Some("turn-2"), chat_protocol::ChatItemKind::Message, None),
        ]);
        let plan_item = det.items.iter().find(|i| i.id == "agy-artifact:implementation_plan.md").unwrap();
        assert_eq!(plan_item.metadata["artifact_path"], plan_path.to_string_lossy().as_ref());
        let walk_item = det.items.iter().find(|i| i.id == "agy-artifact:walkthrough.md").unwrap();
        assert!(walk_item.text.ends_with('…') && walk_item.text.chars().count() == 32_001);
        let _ = walk_path;

        // Live edit to `task.md` updates `watch_stamp`, invalidates cached `detail`, and advances `revision`.
        write_md("task.md", "- [x] Ship v2", 5);
        let stamp_after = file.watch_stamp(false);
        assert_ne!(stamp_before, stamp_after);
        let det2 = file.detail(ProviderKind::Antigravity, &id, &idx).unwrap();
        assert!(det2.revision > det.revision);
        let updated_task = det2.items.iter().find(|i| i.id == "agy-artifact:task.md").unwrap();
        assert_eq!(updated_task.text, "- [x] Ship v2");
        let _ = task_path;

        // More than 16 top-level `.md` files are capped deterministically at 16 by `(mtime, filename)`.
        for n in 0..18 {
            write_md(&format!("extra-{n:02}.md"), "doc", 20);
        }
        let det3 = file.detail(ProviderKind::Antigravity, &id, &idx).unwrap();
        let art_count = det3.items.iter().filter(|i| i.id.starts_with("agy-artifact:")).count();
        assert_eq!(art_count, 16);
    }
}
